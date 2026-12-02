//! Test helpers for the snippets views: in-process SSH servers that run pretend commands.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use russh::server::{Auth, ChannelOpenHandle, Handler, Msg, Session};
use russh::{ChannelId, Pty};

/// What's been typed into a [`command_server`]'s shells.
pub type Typed = Arc<Mutex<String>>;

/// An SSH server in this process that lets anyone in and runs two commands: `echo TEXT`
/// prints `NAME: TEXT` (NAME being the server's), and `fail N` prints `failed` on stderr and
/// exits `N`. Its shell prints a prompt and records what's typed.
struct Commands {
    name: String,
    channels: Vec<russh::Channel<Msg>>,
    typed: Typed,
}

impl Commands {
    fn exec(
        &self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        let (name, argument) = command.split_once(' ').unwrap_or((&command, ""));
        session.channel_success(channel)?;
        let status = match name {
            "echo" => {
                session.data(channel, format!("{}: {argument}\n", self.name).into_bytes())?;
                0
            }
            "fail" => {
                session.extended_data(channel, 1, b"failed\n".to_vec())?;
                argument.parse().unwrap_or(1)
            }
            _ => 127,
        };
        session.exit_status_request(channel, status)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

impl Handler for Commands {
    type Error = russh::Error;

    fn auth_none(&mut self, _: &str) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        std::future::ready(Ok(Auth::Accept))
    }

    fn channel_open_session(
        &mut self,
        channel: russh::Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        // Kept, so the channel isn't closed by being dropped.
        self.channels.push(channel);
        tokio::spawn(async move { reply.accept().await });
        std::future::ready(Ok(()))
    }

    fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(self.exec(channel, data, session))
    }

    #[allow(clippy::too_many_arguments, reason = "russh's callback signature")]
    fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(session.channel_success(channel))
    }

    fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let prompt = format!("{}$ ", self.name).into_bytes();
        std::future::ready(
            session
                .channel_success(channel)
                .and_then(|()| session.data(channel, prompt)),
        )
    }

    fn data(
        &mut self,
        _: ChannelId,
        data: &[u8],
        _: &mut Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.typed
            .lock()
            .unwrap()
            .push_str(&String::from_utf8_lossy(data));
        std::future::ready(Ok(()))
    }
}

/// Starts a server called `name` on a free localhost port; returns the port.
pub async fn command_server(name: &str) -> u16 {
    shell_server(name).await.0
}

/// Starts a server called `name` on a free localhost port; returns the port and what gets
/// typed into its shells.
pub async fn shell_server(name: &str) -> (u16, Typed) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // A generated test key (see that folder's README), never used against a real server.
    let key = russh::keys::load_secret_key(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ssherlock-ssh/tests/fixtures/id_ed25519"
        ),
        None,
    )
    .unwrap();
    let config = std::sync::Arc::new(russh::server::Config {
        keys: vec![key],
        ..russh::server::Config::default()
    });
    let name = name.to_owned();
    let typed = Typed::default();
    let shared = Arc::clone(&typed);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let handler = Commands {
                name: name.clone(),
                channels: Vec::new(),
                typed: Arc::clone(&shared),
            };
            if let Ok(running) = russh::server::run_stream(config.clone(), stream, handler).await {
                tokio::spawn(running);
            }
        }
    });
    (port, typed)
}
