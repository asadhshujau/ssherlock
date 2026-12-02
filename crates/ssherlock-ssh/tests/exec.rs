//! Running a command without a shell (CONN-26), against an in-process russh server (runs
//! everywhere) and the Docker OpenSSH server (skipped without Docker).
#![forbid(unsafe_code)]
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code: failing loudly is the point"
)]

#[path = "docker/harness.rs"]
mod harness;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use harness::{TestServer, fixture};
use russh::server::{self, Auth, Msg, Session as ServerSession};
use russh::{Channel, ChannelId, Sig};
use ssherlock_core::SecretString;
use ssherlock_ssh::connection::ConnectionState;
use ssherlock_ssh::known_hosts::HostHashing;
use ssherlock_ssh::session::HostKeyDecision;
use ssherlock_ssh::{
    AuthMethod, CommandEvent, ConnectConfig, HostKeys, RemoteShellConfig, SessionEvent, SshError,
    spawn_command,
};
use ssherlock_terminal::PtyExit;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

// ── An in-process SSH server that runs pretend commands ───────────────────────────────────

/// An SSH server in this process that lets anyone in and understands a few commands:
///
/// - `echo TEXT` prints `TEXT` and a newline, and exits 0
/// - `fail N` prints `failed` on stderr and exits `N`
/// - `kill` is killed by `TERM`
/// - `cat` prints what it reads until its input ends, then exits 0
/// - `hang` never finishes
/// - `refuse` is refused
struct InProcessServer {
    addr: SocketAddr,
    /// Connections still open.
    live: Arc<AtomicUsize>,
    _accept: JoinHandle<()>,
}

impl InProcessServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = Arc::new(server::Config {
            keys: vec![russh::keys::load_secret_key(fixture("id_ed25519"), None).unwrap()],
            auth_rejection_time: Duration::ZERO,
            ..server::Config::default()
        });
        let live = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&live);
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let handler = Commands {
                    channels: Vec::new(),
                    command: String::new(),
                    input: Vec::new(),
                    live: Arc::clone(&counter),
                };
                if let Ok(running) = server::run_stream(Arc::clone(&config), stream, handler).await
                {
                    tokio::spawn(running);
                }
            }
        });
        Self {
            addr,
            live,
            _accept: accept,
        }
    }
}

struct Commands {
    /// Open session channels, kept so they aren't closed by being dropped.
    channels: Vec<Channel<Msg>>,
    /// The command running, by name.
    command: String,
    /// What `cat` has read so far.
    input: Vec<u8>,
    live: Arc<AtomicUsize>,
}

impl Drop for Commands {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

fn finish(session: &mut ServerSession, channel: ChannelId, status: u32) {
    session.exit_status_request(channel, status).unwrap();
    session.eof(channel).unwrap();
    session.close(channel).unwrap();
}

impl server::Handler for Commands {
    type Error = russh::Error;

    fn auth_none(&mut self, _user: &str) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(Auth::Accept))
    }

    fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.channels.push(channel);
        tokio::spawn(async move { reply.accept().await });
        std::future::ready(Ok(()))
    }

    fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(self.exec(channel, data, session))
    }

    fn data(
        &mut self,
        _channel: ChannelId,
        data: &[u8],
        _session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.input.extend_from_slice(data);
        std::future::ready(Ok(()))
    }

    fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(self.input_ended(channel, session))
    }
}

impl Commands {
    fn exec(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut ServerSession,
    ) -> Result<(), russh::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        let (name, argument) = command.split_once(' ').unwrap_or((&command, ""));
        if name == "refuse" {
            return session.channel_failure(channel);
        }
        session.channel_success(channel)?;
        name.clone_into(&mut self.command);
        match name {
            "echo" => {
                session.data(channel, format!("{argument}\n").into_bytes())?;
                finish(session, channel, 0);
            }
            "fail" => {
                session.extended_data(channel, 1, b"failed\n".to_vec())?;
                finish(session, channel, argument.parse().unwrap());
            }
            "kill" => {
                session.exit_signal_request(channel, Sig::TERM, false, "", "")?;
                session.close(channel)?;
            }
            // `cat` answers when its input ends; `hang` never does.
            _ => {}
        }
        Ok(())
    }

    fn input_ended(
        &mut self,
        channel: ChannelId,
        session: &mut ServerSession,
    ) -> Result<(), russh::Error> {
        if self.command == "cat" {
            let input = std::mem::take(&mut self.input);
            if !input.is_empty() {
                session.data(channel, input)?;
            }
            finish(session, channel, 0);
        }
        Ok(())
    }
}

// ── Helpers ────────────────────────────────────────────────────────────────────────────────

/// What a run printed and how it ended, with the states it went through.
#[derive(Debug)]
struct Outcome {
    stdout: String,
    stderr: String,
    result: Result<PtyExit, SshError>,
    states: Vec<ConnectionState>,
}

/// Starts `command` on the server at `addr`, logging in as `user` with `methods` and
/// trusting its host key.
fn start(
    addr: SocketAddr,
    user: &str,
    methods: Vec<AuthMethod>,
    command: &str,
) -> (
    mpsc::Receiver<CommandEvent>,
    mpsc::UnboundedReceiver<ConnectionState>,
) {
    let dir = std::env::temp_dir().join(format!(
        "ssherlock-exec-{}-{}",
        std::process::id(),
        addr.port()
    ));
    let host_keys = HostKeys::new(dir.join("known_hosts"), vec![], HostHashing::Plain);
    let connect = ConnectConfig::new(addr.ip().to_string(), user)
        .with_port(addr.port())
        .with_connect_timeout(Duration::from_secs(2));
    let config = RemoteShellConfig::new(connect, methods);
    let (events_tx, mut events) = mpsc::channel(16);
    let (states_tx, states) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::HostKey(prompt) => prompt.answer(HostKeyDecision::Trust),
                SessionEvent::State(state) => {
                    let _ = states_tx.send(state);
                }
                SessionEvent::Prompt(prompt) => panic!("unexpected prompt {:?}", prompt.kind()),
                SessionEvent::Banner(_) => {}
            }
        }
    });
    let output = spawn_command(
        config,
        host_keys,
        SecretString::from(command),
        events_tx,
        &tokio::runtime::Handle::current(),
    );
    (output, states)
}

/// Runs `command` to the end.
async fn run(addr: SocketAddr, user: &str, methods: Vec<AuthMethod>, command: &str) -> Outcome {
    let (mut output, mut states) = start(addr, user, methods, command);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let result = timeout(LIMIT, async {
        loop {
            match output.recv().await.expect("a Finished event") {
                CommandEvent::Stdout(data) => stdout.extend(data),
                CommandEvent::Stderr(data) => stderr.extend(data),
                CommandEvent::Finished(result) => return result,
            }
        }
    })
    .await
    .expect("the command to finish");
    assert!(
        output.recv().await.is_none(),
        "nothing comes after Finished"
    );
    let mut seen = Vec::new();
    while let Ok(state) = states.try_recv() {
        seen.push(state);
    }
    Outcome {
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        result,
        states: seen,
    }
}

async fn run_in_process(server: &InProcessServer, command: &str) -> Outcome {
    run(server.addr, "tester", vec![AuthMethod::Password], command).await
}

// ── In-process tests ───────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn output_and_exit_status_come_back() {
    let server = InProcessServer::start().await;

    let echoed = run_in_process(&server, "echo hello there").await;
    assert_eq!(echoed.stdout, "hello there\n");
    assert_eq!(echoed.stderr, "");
    assert_eq!(echoed.result.unwrap(), PtyExit::Code(0));
    assert_eq!(
        echoed.states,
        [
            ConnectionState::Connecting { attempt: 0 },
            ConnectionState::Authenticating,
            ConnectionState::Connected { latency: None },
        ]
    );

    let failed = run_in_process(&server, "fail 3").await;
    assert_eq!(
        (failed.stdout.as_str(), failed.stderr.as_str()),
        ("", "failed\n")
    );
    assert_eq!(failed.result.unwrap(), PtyExit::Code(3));

    let killed = run_in_process(&server, "kill").await;
    assert_eq!(killed.result.unwrap(), PtyExit::Signal("TERM".into()));
}

#[tokio::test]
async fn standard_input_is_closed_at_once() {
    let server = InProcessServer::start().await;
    // `cat` would wait for ever if nothing said its input had ended.
    let cat = run_in_process(&server, "cat").await;
    assert_eq!(cat.stdout, "");
    assert_eq!(cat.result.unwrap(), PtyExit::Code(0));
}

#[tokio::test]
async fn a_refused_command_is_an_error() {
    let server = InProcessServer::start().await;
    let refused = run_in_process(&server, "refuse").await;
    assert!(
        matches!(
            refused.result,
            Err(SshError::ChannelRequestRefused { request: "command" })
        ),
        "{:?}",
        refused.result
    );
}

#[tokio::test]
async fn an_unreachable_server_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let outcome = run(addr, "tester", vec![AuthMethod::Password], "echo hi").await;
    assert!(
        matches!(outcome.result, Err(SshError::Connect { .. })),
        "{:?}",
        outcome.result
    );
}

#[tokio::test]
async fn dropping_the_output_cancels_the_run_and_disconnects() {
    let server = InProcessServer::start().await;
    let (mut output, mut states) = start(server.addr, "tester", vec![AuthMethod::Password], "hang");
    timeout(LIMIT, async {
        while states.recv().await != Some(ConnectionState::Connected { latency: None }) {}
    })
    .await
    .expect("the command to start");
    assert!(
        timeout(Duration::from_millis(300), output.recv())
            .await
            .is_err(),
        "a hanging command reports nothing"
    );
    assert_eq!(server.live.load(Ordering::SeqCst), 1);

    drop(output);
    timeout(LIMIT, async {
        while server.live.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the connection to close");
}

// ── Docker OpenSSH ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn openssh_runs_a_command_with_its_output_apart() {
    let Some(server) = TestServer::start("openssh_runs_a_command_with_its_output_apart") else {
        return;
    };
    let key = vec![AuthMethod::KeyFile(fixture("id_ed25519"))];
    let outcome = run(
        server.addr(),
        harness::USER,
        key.clone(),
        "echo out; echo err >&2; test -t 0 || echo no-tty; exit 7",
    )
    .await;
    assert_eq!(outcome.stdout, "out\nno-tty\n");
    assert_eq!(outcome.stderr, "err\n");
    assert_eq!(outcome.result.unwrap(), PtyExit::Code(7));

    // Input is closed, so `cat` ends at once.
    let cat = run(server.addr(), harness::USER, key, "cat; echo done").await;
    assert_eq!(cat.stdout, "done\n");
    assert_eq!(cat.result.unwrap(), PtyExit::Code(0));
}
