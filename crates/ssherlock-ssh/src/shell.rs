//! An interactive shell on the server, bridged to a terminal as a [`PtyIo`].
//!
//! **Service** layer. [`Session::open_shell`] opens a session channel, asks for a pty and a
//! shell, then hands the channel to a bridge task that copies bytes both ways (the reconnecting
//! version is [`spawn_shell`](crate::connection::spawn_shell)). The terminal sees
//! exactly what it sees for a local shell (ADR 0005); it never learns the bytes come over SSH.

use std::time::Duration;

use russh::client::Msg;
use russh::{Channel, ChannelMsg, Sig};
use ssherlock_core::{ExposeSecret as _, SecretString};
use ssherlock_terminal::{
    PtyExit, PtyInput, PtyIo, PtyOutput, PtyPeer, TerminalModes, TerminalSize, encode_run,
};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::SshError;
use crate::session::Session;

/// The terminal type announced to the server; matches what local shells get.
const TERM: &str = "xterm-256color";

/// How long a new shell's output must pause before its startup script is typed (CONN-16): long
/// enough for the prompt to follow the login message, short enough to go unnoticed.
pub(crate) const STARTUP_QUIET: Duration = Duration::from_millis(400);
/// The longest wait for that pause; a shell that prints nothing gets its script after this.
pub(crate) const STARTUP_LONGEST: Duration = Duration::from_secs(3);

/// When to type a new shell's startup script: once its output has paused for
/// [`STARTUP_QUIET`], taken as the prompt waiting for input, or after [`STARTUP_LONGEST`].
/// Without shell integration (Phase 9) the pause is the best sign of a prompt there is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StartupWait {
    started: Instant,
    last_output: Option<Instant>,
}

impl StartupWait {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            started: now,
            last_output: None,
        }
    }

    /// Notes output from the shell at `now`.
    pub(crate) fn output(&mut self, now: Instant) {
        self.last_output = Some(now);
    }

    /// When the script is due.
    pub(crate) fn due(&self) -> Instant {
        let longest = self.started + STARTUP_LONGEST;
        self.last_output
            .map_or(longest, |last| (last + STARTUP_QUIET).min(longest))
    }
}

/// A shell channel that has been granted its pty and shell, plus any output that arrived while
/// waiting for the server's confirmations.
pub(crate) struct OpenShell {
    channel: Channel<Msg>,
    early: Vec<Vec<u8>>,
}

/// How a bridged shell ended.
#[derive(Debug)]
pub(crate) enum ShellEnd {
    /// The channel closed. `exit` is set if the server reported how the shell ended; if not,
    /// the connection probably dropped.
    ChannelClosed { exit: Option<PtyExit> },
    /// The terminal went away (tab closed); the channel has been closed.
    TerminalClosed,
}

impl Session {
    /// Opens a login shell with a pty of `size`, as `ssh host` does.
    ///
    /// The returned [`PtyIo`] is fed by a background task that ends when the shell exits (after
    /// sending [`PtyOutput::Exited`]) or when the `PtyIo` is dropped (closing the channel). It
    /// doesn't reconnect; [`spawn_shell`](crate::connection::spawn_shell) does.
    ///
    /// # Errors
    ///
    /// [`SshError::ChannelRequestRefused`] if the server refuses the pty or the shell,
    /// [`SshError::ChannelClosed`] if the channel closes before the shell starts,
    /// [`SshError::Protocol`] if the connection fails.
    pub async fn open_shell(&self, size: TerminalSize) -> Result<PtyIo, SshError> {
        let shell = self.open_shell_channel(size).await?;
        let (io, mut peer) = PtyIo::pair();
        let span = tracing::info_span!("shell", host = %self.config().host());
        tokio::spawn(tracing::Instrument::instrument(
            async move {
                let mut size = size;
                if let ShellEnd::ChannelClosed { exit } =
                    bridge(shell, &mut peer, &mut size, None).await
                {
                    // The terminal may already be gone; then there's nobody to tell.
                    let _ = peer
                        .output
                        .send(PtyOutput::Exited(exit.unwrap_or(PtyExit::Unknown)))
                        .await;
                }
            },
            span,
        ));
        Ok(io)
    }

    /// Opens a session channel and starts a login shell on a pty of `size`.
    pub(crate) async fn open_shell_channel(
        &self,
        size: TerminalSize,
    ) -> Result<OpenShell, SshError> {
        let mut channel = self.handle().channel_open_session().await?;
        let (pixel_width, pixel_height) = pixels(size);
        channel
            .request_pty(
                true,
                TERM,
                size.columns().into(),
                size.rows().into(),
                pixel_width,
                pixel_height,
                &[],
            )
            .await?;
        let mut early = expect_success(&mut channel, "pty").await?;
        channel.request_shell(true).await?;
        early.extend(expect_success(&mut channel, "shell").await?);
        Ok(OpenShell { channel, early })
    }
}

/// Waits for the reply to a `want_reply` request, keeping any output that arrives first.
pub(crate) async fn expect_success(
    channel: &mut Channel<Msg>,
    request: &'static str,
) -> Result<Vec<Vec<u8>>, SshError> {
    let mut early = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(early),
            Some(ChannelMsg::Failure) => return Err(SshError::ChannelRequestRefused { request }),
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                early.push(data.to_vec());
            }
            Some(ChannelMsg::Close | ChannelMsg::Eof) | None => {
                return Err(SshError::ChannelClosed);
            }
            Some(_) => {}
        }
    }
}

/// Copies shell output to the terminal and terminal input to the shell until either side ends.
/// `size` follows the terminal's resizes, so a reconnect can open the next shell at the right
/// size. The peer is borrowed, not consumed, so one terminal can outlive many channels.
///
/// `startup` is typed into the shell, followed by Enter, once it looks ready ([`StartupWait`]).
pub(crate) async fn bridge(
    shell: OpenShell,
    peer: &mut PtyPeer,
    size: &mut TerminalSize,
    startup: Option<&SecretString>,
) -> ShellEnd {
    let OpenShell { channel, early } = shell;
    let (mut read, write) = channel.split();
    let mut exit = None;
    let mut early = early.into_iter();
    // Typed as plain lines: bracketed paste is the terminal's to know about, not ours.
    let mut startup = startup
        .map(|script| Zeroizing::new(encode_run(script.expose_secret(), TerminalModes::default())));
    let mut wait = StartupWait::new(Instant::now());
    let end = loop {
        // Output that arrived before the shell was confirmed goes first.
        if let Some(data) = early.next() {
            wait.output(Instant::now());
            if peer.output.send(PtyOutput::Data(data)).await.is_err() {
                break ShellEnd::TerminalClosed;
            }
            continue;
        }
        tokio::select! {
            message = read.wait() => match message {
                // Both stdout and stderr go to the terminal, as with a local pty.
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    wait.output(Instant::now());
                    if peer.output.send(PtyOutput::Data(data.to_vec())).await.is_err() {
                        break ShellEnd::TerminalClosed;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(PtyExit::Code(exit_status)),
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    exit = Some(PtyExit::Signal(signal(&signal_name)));
                }
                Some(ChannelMsg::Close) | None => {
                    tracing::info!(?exit, "shell channel closed");
                    return ShellEnd::ChannelClosed { exit };
                }
                Some(_) => {}
            },
            command = peer.input.recv() => match command {
                Some(PtyInput::Write(bytes)) => {
                    if let Err(e) = write.data_bytes(bytes).await {
                        // The connection is failing; the caller learns why from the session.
                        tracing::warn!(error = %e, "could not send input to the shell");
                        return ShellEnd::ChannelClosed { exit };
                    }
                }
                Some(PtyInput::Resize(new_size)) => {
                    *size = new_size;
                    let (pixel_width, pixel_height) = pixels(new_size);
                    if let Err(e) = write
                        .window_change(new_size.columns().into(), new_size.rows().into(), pixel_width, pixel_height)
                        .await
                    {
                        // A missed resize only leaves the remote side with the old size.
                        tracing::warn!(error = %e, "could not send the new terminal size");
                    }
                }
                None => break ShellEnd::TerminalClosed,
            },
            () = tokio::time::sleep_until(wait.due()), if startup.is_some() => {
                if let Some(script) = startup.take() {
                    tracing::debug!("typing the startup snippet");
                    // russh takes a plain buffer, dropped once sent.
                    if let Err(e) = write.data_bytes(script.to_vec()).await {
                        tracing::warn!(error = %e, "could not type the startup snippet");
                        return ShellEnd::ChannelClosed { exit };
                    }
                }
            }
        }
    };
    tracing::debug!("terminal closed; closing the shell channel");
    if let Err(e) = write.close().await {
        // The connection is already gone, which closes the channel anyway.
        tracing::debug!(error = %e, "shell channel was already closed");
    }
    end
}

/// The terminal's size in pixels, or zeros when the cell size isn't known.
fn pixels(size: TerminalSize) -> (u32, u32) {
    (
        u32::from(size.columns()) * u32::from(size.cell_width()),
        u32::from(size.rows()) * u32::from(size.cell_height()),
    )
}

pub(crate) fn signal(sig: &Sig) -> String {
    match sig {
        Sig::Custom(name) => name.clone(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn pixel_size() {
        assert_eq!(pixels(TerminalSize::new(80, 24)), (0, 0));
        assert_eq!(
            pixels(TerminalSize::new(80, 24).with_cell_size(9, 18)),
            (720, 432)
        );
    }

    #[test]
    fn the_startup_script_waits_for_a_pause_but_not_for_ever() {
        let start = Instant::now();
        let ms = |n| Duration::from_millis(n);
        let mut wait = StartupWait::new(start);
        assert_eq!(
            wait.due(),
            start + STARTUP_LONGEST,
            "silence: the longest wait"
        );
        wait.output(start + ms(100));
        assert_eq!(wait.due(), start + ms(100) + STARTUP_QUIET);
        wait.output(start + ms(900));
        assert_eq!(
            wait.due(),
            start + ms(900) + STARTUP_QUIET,
            "more output, later"
        );
        wait.output(start + ms(2900));
        assert_eq!(
            wait.due(),
            start + STARTUP_LONGEST,
            "a chatty shell still gets it in time"
        );
    }

    #[test]
    fn signal_names() {
        assert_eq!(signal(&Sig::INT), "INT");
        assert_eq!(signal(&Sig::Custom("XCPU".to_owned())), "XCPU");
    }
}
