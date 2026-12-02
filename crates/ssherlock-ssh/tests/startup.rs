//! A remote shell's startup snippet (CONN-16): typed once the shell has gone quiet after its
//! prompt, and again in each shell a reconnect opens. Against an in-process russh server.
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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harness::fixture;
use russh::server::{self, Auth, Msg, Session as ServerSession};
use russh::{Channel, ChannelId, Pty};
use ssherlock_core::SecretString;
use ssherlock_ssh::connection::{KeepAlive, ReconnectPolicy};
use ssherlock_ssh::known_hosts::HostHashing;
use ssherlock_ssh::session::HostKeyDecision;
use ssherlock_ssh::{
    AuthMethod, ConnectConfig, HostKeys, RemoteShellConfig, SessionEvent, spawn_shell,
};
use ssherlock_terminal::{PtyIo, TerminalSize};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
/// How long after the shell starts the pretend prompt is printed.
const PROMPT_AFTER: Duration = Duration::from_millis(200);

/// What the server saw: when each shell printed its prompt, and each piece of input.
#[derive(Default)]
struct Seen {
    prompts: Vec<Instant>,
    input: Vec<(Instant, String)>,
}

/// An SSH server in this process whose shell prints a login message, then a prompt a moment
/// later, and records what's typed. With `drop_after_input`, it ends the whole session as soon
/// as anything is typed, as a dropped network would.
struct ShellServer {
    addr: SocketAddr,
    seen: Arc<Mutex<Seen>>,
}

impl ShellServer {
    async fn start(drop_after_input: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = Arc::new(server::Config {
            keys: vec![russh::keys::load_secret_key(fixture("id_ed25519"), None).unwrap()],
            auth_rejection_time: Duration::ZERO,
            ..server::Config::default()
        });
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let handler = Shell {
                    seen: Arc::clone(&shared),
                    channels: Vec::new(),
                    drop_after_input,
                };
                if let Ok(running) = server::run_stream(Arc::clone(&config), stream, handler).await
                {
                    tokio::spawn(running);
                }
            }
        });
        Self { addr, seen }
    }
}

struct Shell {
    seen: Arc<Mutex<Seen>>,
    channels: Vec<Channel<Msg>>,
    drop_after_input: bool,
}

impl server::Handler for Shell {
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

    #[allow(clippy::too_many_arguments, reason = "russh's callback signature")]
    fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(session.channel_success(channel))
    }

    fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let started = session
            .channel_success(channel)
            .and_then(|()| session.data(channel, b"Welcome to the lab\r\n".to_vec()));
        let handle = session.handle();
        let seen = Arc::clone(&self.seen);
        tokio::spawn(async move {
            tokio::time::sleep(PROMPT_AFTER).await;
            seen.lock().unwrap().prompts.push(Instant::now());
            let _ = handle.data(channel, b"$ ".to_vec()).await;
        });
        std::future::ready(started)
    }

    fn data(
        &mut self,
        _channel: ChannelId,
        data: &[u8],
        session: &mut ServerSession,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let text = String::from_utf8_lossy(data).into_owned();
        self.seen.lock().unwrap().input.push((Instant::now(), text));
        if self.drop_after_input {
            let handle = session.handle();
            tokio::spawn(async move {
                let _ = handle
                    .disconnect(
                        russh::Disconnect::ByApplication,
                        String::new(),
                        String::new(),
                    )
                    .await;
            });
        }
        std::future::ready(Ok(()))
    }
}

/// A shell on `server` with `startup`, retrying quickly after a drop.
fn start(server: &ShellServer, startup: &str) -> PtyIo {
    let dir = std::env::temp_dir().join(format!(
        "ssherlock-startup-{}-{}",
        std::process::id(),
        server.addr.port()
    ));
    let host_keys = HostKeys::new(dir.join("known_hosts"), vec![], HostHashing::Plain);
    let connect = ConnectConfig::new("127.0.0.1", "tester").with_port(server.addr.port());
    let mut config = RemoteShellConfig::new(connect, vec![AuthMethod::Password]);
    config.startup = Some(SecretString::from(startup));
    config.keep_alive = KeepAlive {
        interval: Duration::from_millis(300),
        max_missed: 2,
    };
    config.reconnect = ReconnectPolicy {
        max_attempts: 10,
        initial_delay: Duration::from_millis(100),
        max_delay: Duration::from_millis(300),
    };
    let (events_tx, mut events) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::HostKey(prompt) => prompt.answer(HostKeyDecision::Trust),
                SessionEvent::Prompt(prompt) => panic!("unexpected prompt {:?}", prompt.kind()),
                SessionEvent::State(_) | SessionEvent::Banner(_) => {}
            }
        }
    });
    let (io, _connection) = spawn_shell(
        config,
        host_keys,
        TerminalSize::new(80, 24),
        events_tx,
        &tokio::runtime::Handle::current(),
    );
    io
}

/// Waits until the server has seen `count` pieces of input.
async fn wait_for_input(server: &ShellServer, count: usize) {
    timeout(LIMIT, async {
        while server.seen.lock().unwrap().input.len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the startup snippet to be typed");
}

#[tokio::test]
async fn the_startup_snippet_is_typed_once_the_prompt_is_quiet() {
    let server = ShellServer::start(false).await;
    let io = start(&server, "cd /srv\nls -la\n");
    wait_for_input(&server, 1).await;
    // Nothing more comes.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = server.seen.lock().unwrap();
    let typed: Vec<&str> = seen.input.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(typed, ["cd /srv\rls -la\r"], "each line, then Enter, once");
    let (typed_at, _) = seen.input.first().unwrap();
    let prompt_at = seen.prompts.first().unwrap();
    assert!(
        *typed_at >= *prompt_at + Duration::from_millis(300),
        "typed {:?} after the prompt; it should wait for the shell to go quiet",
        typed_at.duration_since(*prompt_at)
    );
    drop(io);
}

#[tokio::test]
async fn each_reconnect_types_it_again() {
    let server = ShellServer::start(true).await;
    let io = start(&server, "tmux attach");
    wait_for_input(&server, 2).await;
    let seen = server.seen.lock().unwrap();
    assert!(seen.prompts.len() >= 2, "a second shell was opened");
    let typed: Vec<&str> = seen.input.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(
        typed.get(..2),
        Some(&["tmux attach\r", "tmux attach\r"][..])
    );
    drop(io);
}
