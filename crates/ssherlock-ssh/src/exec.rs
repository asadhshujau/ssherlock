//! Running one command on the server without a shell or a terminal (CONN-26), as
//! `ssh host 'command'` does.
//!
//! **Service** layer. [`Session::exec`] runs a command over an exec channel of a logged-in
//! session and streams what it prints. [`spawn_command`] does the whole job for a host that
//! isn't connected yet: connect, log in, run, disconnect. It reports progress as
//! [`SessionEvent::State`] and asks its questions (host key, password) as a terminal tab does.
//! That's how a snippet runs on many hosts at once (SNIP-05).
//!
//! The command gets no pty: its output and errors arrive apart, nothing is echoed, and its
//! standard input is closed at once, so a command that waits for input ends instead of
//! hanging. A command that insists on a terminal (`sudo` asking for a password) fails, as it
//! does under `ssh host 'command'`.

use russh::ChannelMsg;
use ssherlock_core::{ExposeSecret as _, SecretString};
use ssherlock_terminal::PtyExit;
use tokio::sync::mpsc;
use tracing::Instrument as _;

use crate::SshError;
use crate::connection::{ConnectionState, RemoteShellConfig};
use crate::host_keys::HostKeys;
use crate::session::{Session, SessionEvent};
use crate::shell::signal;

/// Command events in flight to a view. Bounded, so a command that prints a lot waits for the
/// view rather than filling memory: at most 64 chunks, each no bigger than an SSH packet
/// (32 KiB), is a couple of MiB.
pub const OUTPUT_CAPACITY: usize = 64;

/// What a running command reports.
#[derive(Debug)]
pub enum CommandEvent {
    /// Some of its standard output.
    Stdout(Vec<u8>),
    /// Some of its standard error.
    Stderr(Vec<u8>),
    /// It ended, or never ran. The last event: the channel closes after it.
    Finished(Result<PtyExit, SshError>),
}

impl Session {
    /// Runs `command` on the server and sends its output to `output` as
    /// [`CommandEvent::Stdout`] and [`CommandEvent::Stderr`] while it runs. Returns how it
    /// ended. If `output`'s receiver goes away, the command is abandoned: its channel is closed
    /// and the result is [`PtyExit::Unknown`].
    ///
    /// `command` is secret because a snippet's secret variables may be in it; it's read only
    /// to send it.
    ///
    /// # Errors
    ///
    /// [`SshError::ChannelRequestRefused`] if the server won't run commands,
    /// [`SshError::ChannelClosed`] if the channel closes before the command starts,
    /// [`SshError::Protocol`] if the connection fails.
    pub async fn exec(
        &self,
        command: &SecretString,
        output: &mpsc::Sender<CommandEvent>,
    ) -> Result<PtyExit, SshError> {
        let mut channel = self.handle().channel_open_session().await?;
        // russh takes the command as a plain `Vec`, which it drops once the request is sent.
        channel
            .exec(true, command.expose_secret().as_bytes())
            .await?;
        let mut is_started = false;
        let mut exit = None;
        while let Some(message) = channel.wait().await {
            let event = match message {
                ChannelMsg::Success if !is_started => {
                    is_started = true;
                    // Nothing will be typed in; a command reading its input sees the end.
                    channel.eof().await?;
                    continue;
                }
                ChannelMsg::Failure if !is_started => {
                    return Err(SshError::ChannelRequestRefused { request: "command" });
                }
                ChannelMsg::Data { data } => CommandEvent::Stdout(data.to_vec()),
                // Extended data type 1 is stderr, the only type servers send.
                ChannelMsg::ExtendedData { data, .. } => CommandEvent::Stderr(data.to_vec()),
                ChannelMsg::ExitStatus { exit_status } => {
                    exit = Some(PtyExit::Code(exit_status));
                    continue;
                }
                ChannelMsg::ExitSignal { signal_name, .. } => {
                    exit = Some(PtyExit::Signal(signal(&signal_name)));
                    continue;
                }
                ChannelMsg::Close => break,
                _ => continue,
            };
            if output.send(event).await.is_err() {
                tracing::debug!("nobody is reading the command's output; abandoning it");
                if let Err(e) = channel.close().await {
                    tracing::debug!(error = %e, "the command's channel was already closed");
                }
                return Ok(PtyExit::Unknown);
            }
        }
        if !is_started {
            return Err(SshError::ChannelClosed);
        }
        Ok(exit.unwrap_or(PtyExit::Unknown))
    }
}

/// Connects to the server in `config`, logs in, runs `command`, and disconnects. Returns the
/// receiver of its output, which ends with [`CommandEvent::Finished`].
///
/// Progress (connecting, logging in, running as `Connected`) and questions arrive on
/// `events`, as for a terminal tab. Nothing is retried: a run that fails says why. Dropping
/// the receiver cancels the run at whatever stage it's at and closes the connection.
pub fn spawn_command(
    config: RemoteShellConfig,
    host_keys: HostKeys,
    command: SecretString,
    events: mpsc::Sender<SessionEvent>,
    runtime: &tokio::runtime::Handle,
) -> mpsc::Receiver<CommandEvent> {
    let (output, receiver) = mpsc::channel(OUTPUT_CAPACITY);
    let span =
        tracing::info_span!("command", host = %config.connect.host(), port = config.connect.port());
    runtime.spawn(
        async move {
            let result = tokio::select! {
                result = run(&config, host_keys, &command, &events, &output) => result,
                () = output.closed() => {
                    tracing::info!("command run cancelled");
                    return;
                }
            };
            match &result {
                Ok(exit) => tracing::info!(%exit, "command finished"),
                Err(e) => tracing::info!(error = %crate::error::describe(e), "command failed"),
            }
            // The receiver may be gone by now; then nobody needs to know.
            let _ = output.send(CommandEvent::Finished(result)).await;
        }
        .instrument(span),
    );
    receiver
}

/// One run, start to finish.
async fn run(
    config: &RemoteShellConfig,
    host_keys: HostKeys,
    command: &SecretString,
    events: &mpsc::Sender<SessionEvent>,
    output: &mpsc::Sender<CommandEvent>,
) -> Result<PtyExit, SshError> {
    let state = async |state| {
        if events.send(SessionEvent::State(state)).await.is_err() {
            tracing::debug!("command state not delivered: no listener");
        }
    };
    state(ConnectionState::Connecting { attempt: 0 }).await;
    let mut session = Session::connect(config.connect.clone(), host_keys, events.clone()).await?;
    state(ConnectionState::Authenticating).await;
    if let Some(cache) = &config.passphrases {
        session.use_passphrase_cache(cache.clone());
    }
    session.authenticate(&config.methods).await?;
    state(ConnectionState::Connected { latency: None }).await;
    let exit = session.exec(command, output).await;
    if let Err(e) = session.disconnect().await {
        // Already gone, which is what we wanted.
        tracing::debug!(error = %e, "connection was already closed");
    }
    exit
}
