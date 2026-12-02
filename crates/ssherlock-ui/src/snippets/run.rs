//! [`SnippetRun`]: a snippet running on many hosts at once, each in its own connection, with
//! every host's output and exit status (SNIP-05, CONN-26). The pane shows it as a tab.
//!
//! Each host's run is [`spawn_command`]: connect, log in, run the script without a shell,
//! disconnect. They all start together. The questions their connections ask (host keys,
//! passwords) are shown one at a time, as Port forwarding does. Closing the tab drops the
//! receivers, which cancels whatever is still running.

use std::collections::VecDeque;
use std::error::Error as _;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use ssherlock_core::hosts::Host;
use ssherlock_core::{Id, SecretString};
use ssherlock_ssh::{CommandEvent, ConnectionState, SessionEvent, SshError, spawn_command};
use ssherlock_terminal::PtyExit;
use tokio::sync::mpsc;

use super::output::{OutputLog, Stream};
use crate::hosts::{ConnectRequest, HostsModel};
use crate::ssh::status::{Tone, capitalise, dot};
use crate::ssh::{EVENT_CAPACITY, SessionPrompts, SessionPromptsEvent, prepare_connection};
use crate::terminal::mono_family;
use crate::theme::{ActiveTheme as _, Theme};

/// The most lines shown per host; the log keeps more, and a note says how many are hidden.
const SHOWN_LINES: usize = 200;

/// A snippet to run on hosts, with its variables filled in.
#[derive(Clone, Debug)]
pub struct SnippetRunRequest {
    /// The snippet's title.
    pub title: SharedString,
    /// The script to run, variables filled in.
    pub script: SecretString,
    /// The hosts to run it on, resolved against their groups.
    pub hosts: Vec<ConnectRequest>,
}

/// Where one host's run is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// Opening the connection and checking the host key.
    Connecting,
    /// Logging in.
    LoggingIn,
    /// The script is running.
    Running,
    /// The script ended.
    Exited(PtyExit),
    /// It never ran, or the connection failed; the message says why.
    Failed(String),
}

impl RunStatus {
    /// Whether nothing more will happen.
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Exited(_) | Self::Failed(_))
    }

    /// Whether the script ran and exited with status 0.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Exited(exit) if exit.is_success())
    }

    /// The colour of its dot and what it says.
    pub fn describe(&self) -> (Tone, String) {
        match self {
            Self::Connecting => (Tone::Busy, "Connecting\u{2026}".to_owned()),
            Self::LoggingIn => (Tone::Busy, "Logging in\u{2026}".to_owned()),
            Self::Running => (Tone::Busy, "Running\u{2026}".to_owned()),
            Self::Exited(PtyExit::Code(0)) => (Tone::Good, "Exit 0".to_owned()),
            Self::Exited(PtyExit::Code(code)) => (Tone::Bad, format!("Exit {code}")),
            Self::Exited(PtyExit::Signal(signal)) => (Tone::Bad, format!("Killed by {signal}")),
            Self::Exited(PtyExit::Unknown) => (Tone::Bad, "Ended, status unknown".to_owned()),
            Self::Failed(reason) => (Tone::Bad, capitalise(reason)),
        }
    }
}

/// How the runs are going, e.g. `3 succeeded · 1 failed · 1 running`.
pub fn summary<'a>(statuses: impl IntoIterator<Item = &'a RunStatus>) -> String {
    let (mut succeeded, mut failed, mut running) = (0, 0, 0);
    for status in statuses {
        match status {
            s if s.is_success() => succeeded += 1,
            s if s.is_finished() => failed += 1,
            _ => running += 1,
        }
    }
    let parts: Vec<String> = [
        (succeeded, "succeeded"),
        (failed, "failed"),
        (running, "running"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect();
    parts.join(" \u{00b7} ")
}

/// An error and its causes as one line, as the user sees it.
fn error_text(error: &SshError) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// One host's run.
struct HostRun {
    label: SharedString,
    /// `user@host[:port]`.
    target: SharedString,
    status: RunStatus,
    output: OutputLog,
    /// Following its connection and its output; dropping them cancels the run.
    _tasks: Vec<Task<()>>,
}

/// A snippet running on several hosts.
pub struct SnippetRun {
    title: SharedString,
    hosts: Vec<HostRun>,
    /// Questions waiting to be asked, oldest first.
    questions: VecDeque<SessionEvent>,
    prompts: Entity<SessionPrompts>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SnippetRun {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        let prompts = self.prompts.read(cx);
        if prompts.is_open() {
            prompts.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl SnippetRun {
    /// Starts `request` on every host at once.
    pub fn new(request: SnippetRunRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prompts = cx.new(SessionPrompts::new);
        let subscriptions = vec![cx.subscribe_in(
            &prompts,
            window,
            |run, _, event: &SessionPromptsEvent, window, cx| {
                let SessionPromptsEvent::Closed { had_focus } = event;
                if *had_focus {
                    run.focus_handle.focus(window);
                }
                run.ask_next(window, cx);
                cx.notify();
            },
        )];
        let mut run = Self {
            title: request.title,
            hosts: Vec::new(),
            questions: VecDeque::new(),
            prompts,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        for host in &request.hosts {
            let started = run.start(host, &request.script, window, cx);
            run.hosts.push(started);
        }
        run
    }

    /// Starts the run on one host.
    fn start(
        &self,
        request: &ConnectRequest,
        script: &SecretString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HostRun {
        let index = self.hosts.len();
        let label = title_of(request.host, cx);
        let prepared = prepare_connection(&request.target, &request.options, cx);
        let setup = match prepared.setup {
            Ok(setup) => setup,
            Err(reason) => {
                return HostRun {
                    label,
                    target: prepared.label,
                    status: RunStatus::Failed(reason.to_owned()),
                    output: OutputLog::default(),
                    _tasks: Vec::new(),
                };
            }
        };
        let (events_tx, mut events) = mpsc::channel(EVENT_CAPACITY);
        let mut output = spawn_command(
            setup.config,
            setup.host_keys,
            script.clone(),
            events_tx,
            &setup.runtime,
        );
        let follow_events = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.recv().await {
                let delivered = this.update_in(cx, |run, window, cx| {
                    run.session_event(index, event, window, cx);
                });
                if delivered.is_err() {
                    break;
                }
            }
        });
        let follow_output = cx.spawn(async move |this, cx| {
            while let Some(event) = output.recv().await {
                if this
                    .update(cx, |run, cx| run.command_event(index, event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        if let Some(model) = HostsModel::global(cx) {
            model.update(cx, |model, cx| model.record_connection(request.host, cx));
        }
        HostRun {
            label,
            target: prepared.label,
            status: RunStatus::Connecting,
            output: OutputLog::default(),
            _tasks: vec![follow_events, follow_output],
        }
    }

    /// The snippet's title.
    pub fn title(&self) -> &SharedString {
        &self.title
    }

    /// Each host's status, in the order the hosts were given.
    pub fn statuses(&self) -> Vec<RunStatus> {
        self.hosts.iter().map(|h| h.status.clone()).collect()
    }

    /// The lines host `index` printed so far.
    pub fn output(&self, index: usize) -> Vec<String> {
        self.hosts
            .get(index)
            .map(|h| h.output.lines().map(|l| l.text).collect())
            .unwrap_or_default()
    }

    /// Whether a question is showing; for tests.
    pub fn is_asking(&self, cx: &App) -> bool {
        self.prompts.read(cx).is_open()
    }

    fn session_event(
        &mut self,
        index: usize,
        event: SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::State(state) => {
                let status = match state {
                    ConnectionState::Connecting { .. } | ConnectionState::Reconnecting { .. } => {
                        RunStatus::Connecting
                    }
                    ConnectionState::Authenticating => RunStatus::LoggingIn,
                    ConnectionState::Connected { .. } => RunStatus::Running,
                    // A run reports how it ended on its output channel.
                    ConnectionState::Disconnected(_) => return,
                };
                if let Some(host) = self.hosts.get_mut(index)
                    && !host.status.is_finished()
                {
                    host.status = status;
                }
            }
            SessionEvent::Banner(banner) => {
                tracing::info!(banner = banner.trim(), "server banner");
            }
            question @ (SessionEvent::HostKey(_) | SessionEvent::Prompt(_)) => {
                self.questions.push_back(question);
                self.ask_next(window, cx);
            }
        }
        cx.notify();
    }

    fn command_event(&mut self, index: usize, event: CommandEvent, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get_mut(index) else {
            return;
        };
        match event {
            CommandEvent::Stdout(bytes) => host.output.push(Stream::Out, &bytes),
            CommandEvent::Stderr(bytes) => host.output.push(Stream::Err, &bytes),
            CommandEvent::Finished(result) => {
                host.output.finish();
                host.status = match result {
                    Ok(exit) => RunStatus::Exited(exit),
                    Err(error) => RunStatus::Failed(error_text(&error)),
                };
            }
        }
        cx.notify();
    }

    /// Shows the next waiting question, if no dialog is up.
    fn ask_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompts.read(cx).is_open() {
            return;
        }
        let Some(question) = self.questions.pop_front() else {
            return;
        };
        // A run in a background tab mustn't take focus from where the user is.
        let elsewhere = window
            .focused(cx)
            .filter(|_| !self.focus_handle.contains_focused(window, cx));
        self.prompts.update(cx, |prompts, cx| {
            // Only questions are queued, so nothing comes back.
            let _ = prompts.ask(question, window, cx);
        });
        if let Some(previous) = elsewhere {
            previous.focus(window);
        }
    }
}

/// The saved host's title, or a placeholder if it's gone.
fn title_of(host: Id<Host>, cx: &App) -> SharedString {
    HostsModel::global(cx)
        .and_then(|model| model.read(cx).host(host).map(|h| h.title().into_owned()))
        .unwrap_or_else(|| "Deleted host".to_owned())
        .into()
}

impl Render for SnippetRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = mono_family(&theme, window, cx);
        let count = self.hosts.len();
        let header = div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xs)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(theme.spacing.md)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme.text.small_size)
                            .text_color(theme.colors.text_muted)
                            .child(match count {
                                1 => "on 1 host".to_owned(),
                                n => format!("on {n} hosts"),
                            }),
                    ),
            )
            .child(
                div()
                    .text_size(theme.text.small_size)
                    .text_color(theme.colors.text_muted)
                    .child(summary(self.hosts.iter().map(|h| &h.status))),
            );
        let cards = self
            .hosts
            .iter()
            .enumerate()
            .map(|(index, host)| host_card(index, host, &mono, &theme));
        div()
            .key_context("SnippetRun")
            .track_focus(&self.focus_handle)
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .bg(theme.colors.background)
            .text_size(theme.text.ui_size)
            .text_color(theme.colors.text)
            .child(
                div()
                    .id("snippet-run")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .gap(theme.spacing.lg)
                    .p(theme.spacing.xl)
                    .child(header)
                    .children(cards),
            )
            .when(self.prompts.read(cx).is_open(), |d| {
                d.child(self.prompts.clone())
            })
    }
}

/// One host: its name and status over what it printed.
fn host_card(index: usize, host: &HostRun, mono: &SharedString, theme: &Theme) -> impl IntoElement {
    let (tone, status) = host.status.describe();
    let shown = host.output.len().min(SHOWN_LINES);
    let hidden = host.output.dropped() + host.output.len() - shown;
    let lines = host.output.lines().skip(host.output.len() - shown);
    let output = (!host.output.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .p(theme.spacing.md)
            .rounded(theme.radius.sm)
            .bg(theme.colors.surface)
            .border(theme.metrics.border_width)
            .border_color(theme.colors.border)
            .font_family(mono.clone())
            .text_size(theme.text.small_size)
            .when(hidden > 0, |d| {
                d.child(
                    div()
                        .text_color(theme.colors.text_muted)
                        .child(format!("\u{2026} {hidden} earlier lines not shown")),
                )
            })
            .children(lines.map(|line| {
                // An empty line would collapse to nothing.
                let text = if line.text.is_empty() {
                    " ".to_owned()
                } else {
                    line.text
                };
                div()
                    .whitespace_nowrap()
                    .when(line.stream == Stream::Err, |d| {
                        d.text_color(theme.colors.danger)
                    })
                    .child(text)
            }))
    });
    div()
        .id(("run-host", index))
        .flex()
        .flex_col()
        .gap(theme.spacing.sm)
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .child(dot(Some(tone), theme))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .child(host.label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(theme.text.small_size)
                        .text_color(theme.colors.text_muted)
                        .child(host.target.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(theme.text.small_size)
                        .text_color(if tone == Tone::Bad {
                            theme.colors.danger
                        } else {
                            theme.colors.text
                        })
                        .child(status),
                ),
        )
        .children(output)
        .when(host.output.is_empty() && host.status.is_finished(), |d| {
            d.child(
                div()
                    .text_size(theme.text.small_size)
                    .text_color(theme.colors.text_muted)
                    .child("No output"),
            )
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn statuses_read_naturally() {
        let cases = [
            (RunStatus::Connecting, Tone::Busy, "Connecting\u{2026}"),
            (RunStatus::LoggingIn, Tone::Busy, "Logging in\u{2026}"),
            (RunStatus::Running, Tone::Busy, "Running\u{2026}"),
            (RunStatus::Exited(PtyExit::Code(0)), Tone::Good, "Exit 0"),
            (RunStatus::Exited(PtyExit::Code(3)), Tone::Bad, "Exit 3"),
            (
                RunStatus::Exited(PtyExit::Signal("TERM".into())),
                Tone::Bad,
                "Killed by TERM",
            ),
            (
                RunStatus::Failed("could not connect to db:22".into()),
                Tone::Bad,
                "Could not connect to db:22",
            ),
        ];
        for (status, tone, text) in cases {
            assert_eq!(status.describe(), (tone, text.to_owned()), "{status:?}");
        }
    }

    #[test]
    fn the_summary_counts_outcomes() {
        let statuses = [
            RunStatus::Exited(PtyExit::Code(0)),
            RunStatus::Exited(PtyExit::Code(0)),
            RunStatus::Exited(PtyExit::Code(1)),
            RunStatus::Failed("refused".into()),
            RunStatus::Running,
        ];
        assert_eq!(
            summary(&statuses),
            "2 succeeded \u{00b7} 2 failed \u{00b7} 1 running"
        );
        assert_eq!(summary(&[RunStatus::Connecting]), "1 running");
        assert_eq!(summary(&[]), "");
    }

    /// A host that can't be reached fails on its own; the others carry on, and a failing
    /// command's exit status and stderr show.
    #[gpui::test]
    fn each_host_ends_its_own_way(cx: &mut gpui::TestAppContext) {
        use ssherlock_core::Timestamp;
        use ssherlock_core::hosts::Host;

        use crate::forwarding::test_support::wait_until;
        use crate::snippets::test_support::command_server;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let port = runtime.block_on(command_server("lab"));
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = std::env::temp_dir().join(format!("ssherlock-run-{}", Id::<()>::generate()));
        // The server's key is trusted already, so nothing is asked.
        let key = include_str!("../../../ssherlock-ssh/tests/fixtures/id_ed25519.pub");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("known_hosts"),
            format!("[127.0.0.1]:{port} {}", key.trim()),
        )
        .unwrap();
        cx.update(|cx| {
            crate::keymap::init(cx);
            crate::notify::init(cx);
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
            cx.set_global(crate::ssh::SshEnvironment::new(
                dir.join("known_hosts"),
                Vec::new(),
                None,
                Some("tester".into()),
            ));
        });
        let request = |port: u16| {
            let mut host = Host::new("127.0.0.1".parse().unwrap(), Timestamp::UNIX_EPOCH);
            host.settings.port = ssherlock_core::Port::new(port);
            ConnectRequest::new(&host, &[], &[])
        };
        let run_request = SnippetRunRequest {
            title: "Check".into(),
            script: SecretString::from("fail 3"),
            hosts: vec![request(port), request(closed)],
        };
        let (run, cx) =
            cx.add_window_view(move |window, cx| SnippetRun::new(run_request, window, cx));
        wait_until(cx, "both hosts to finish", |cx| {
            run.read_with(cx, |run, _| {
                run.statuses().iter().all(RunStatus::is_finished)
            })
        });
        run.read_with(cx, |run, cx| {
            let statuses = run.statuses();
            assert_eq!(statuses.first(), Some(&RunStatus::Exited(PtyExit::Code(3))));
            assert!(
                matches!(statuses.get(1), Some(RunStatus::Failed(reason)) if reason.starts_with("could not connect")),
                "{statuses:?}"
            );
            assert_eq!(run.output(0), ["failed"]);
            assert_eq!(run.output(1), Vec::<String>::new());
            assert!(!run.is_asking(cx));
        });
        let _ = std::fs::remove_dir_all(&dir);
        drop(runtime);
    }
}
