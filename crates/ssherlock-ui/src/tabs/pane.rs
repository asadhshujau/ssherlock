//! [`Pane`]: a tab bar over the active tab's terminal.

use std::collections::VecDeque;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use ssherlock_core::hosts::{Colour, Host};
use ssherlock_core::keychain::Key;
use ssherlock_core::snippets::Snippet;
use ssherlock_core::{ConnectTarget, Id, SecretString};

use super::actions::{
    CloseTab, MoveTabLeft, MoveTabRight, NewTab, NextTab, PinTab, PreviousTab, RenameTab, ShowHosts,
};
use super::list::{Step, TabList};
use crate::components::{InputKind, Tab, TabBar, TextInput, TextInputEvent};
use crate::forwarding::ForwardsModel;
use crate::hosts::{ConnectRequest, HostList, HostListEvent, HostsModel};
use crate::notify;
use crate::snippets::actions::{RunSnippet, SaveSelectionAsSnippet};
use crate::snippets::{
    SnippetEditor, SnippetEditorEvent, SnippetEditorMode, SnippetLauncher, SnippetLauncherEvent,
    SnippetRun, SnippetRunRequest, VariablesEvent, VariablesForm,
};
use crate::ssh::actions::QuickConnect;
use crate::ssh::{ConnectOptions, QuickConnectBar, QuickConnectEvent, RemoteTerminal};
use crate::terminal::{TerminalView, TerminalViewEvent};
use crate::theme::ActiveTheme as _;

/// Shown for a tab whose program hasn't set a title.
const DEFAULT_TITLE: &str = "Terminal";
/// The title of the hosts page's tab, and of the window while it's shown.
const HOSTS_TITLE: &str = "Hosts";

/// What a tab shows: a shell on this machine or on a server, or a snippet running on hosts.
enum TabView {
    Local(Entity<TerminalView>),
    Remote(Entity<RemoteTerminal>),
    Run(Entity<SnippetRun>),
}

impl TabView {
    fn entity_id(&self) -> EntityId {
        match self {
            Self::Local(view) => view.entity_id(),
            Self::Remote(view) => view.entity_id(),
            Self::Run(view) => view.entity_id(),
        }
    }

    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        match self {
            Self::Local(view) => view.focus_handle(cx),
            Self::Remote(view) => view.focus_handle(cx),
            Self::Run(view) => view.focus_handle(cx),
        }
    }

    /// The program's title, else (for a remote tab) `user@host`.
    fn title(&self, cx: &gpui::App) -> Option<SharedString> {
        match self {
            Self::Local(view) => view.read(cx).title().cloned(),
            Self::Remote(view) => {
                let view = view.read(cx);
                view.title(cx).or_else(|| Some(view.label().clone()))
            }
            Self::Run(view) => Some(view.read(cx).title().clone()),
        }
    }

    /// The terminal the tab shows, if it shows one.
    fn terminal(&self, cx: &gpui::App) -> Option<Entity<TerminalView>> {
        match self {
            Self::Local(view) => Some(view.clone()),
            Self::Remote(view) => Some(view.read(cx).terminal().clone()),
            Self::Run(_) => None,
        }
    }

    fn element(&self) -> AnyElement {
        match self {
            Self::Local(view) => view.clone().into_any_element(),
            Self::Remote(view) => view.clone().into_any_element(),
            Self::Run(view) => view.clone().into_any_element(),
        }
    }
}

/// One tab: a terminal and the name the user gave it, if any.
struct PaneTab {
    view: TabView,
    /// Chosen by the user; wins over the program's title.
    name: Option<SharedString>,
    /// The bell rang while the tab was in the background.
    has_bell: bool,
    /// The saved host it's connected to, if it was opened from one.
    host: Option<Id<Host>>,
    /// The host's colour, marked on the tab (TERM-05).
    colour: Option<Colour>,
    _subscription: Subscription,
}

/// A saved host waiting for its startup snippet's values before its tab opens (SNIP-06).
struct WaitingConnect {
    request: ConnectRequest,
    snippet: Snippet,
    /// A key to add to the host's `authorized_keys` once connected (KEY-07).
    key: Option<Key>,
}

/// An in-progress rename.
struct Rename {
    tab: EntityId,
    input: Entity<TextInput>,
    _subscription: Subscription,
}

/// A tab being dragged to a new place.
#[derive(Clone, Debug)]
struct DraggedTab {
    tab: EntityId,
    label: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .rounded(theme.radius.sm)
            .bg(theme.colors.tab_active)
            .border(theme.metrics.border_width)
            .border_color(theme.colors.accent)
            .text_size(theme.text.small_size)
            .text_color(theme.colors.text)
            .child(self.label.clone())
    }
}

/// A tab bar over the active tab's terminal, with the hosts page pinned in front.
pub struct Pane {
    tabs: TabList<PaneTab>,
    rename: Option<Rename>,
    quick_connect: Option<(Entity<QuickConnectBar>, Subscription)>,
    /// Choosing a snippet to run in a tab (SNIP-04, SNIP-07), and the tab it runs in.
    snippet_launcher: Option<(Entity<SnippetLauncher>, EntityId, Subscription)>,
    /// Asking for a startup snippet's values, for the connection it's for.
    startup_form: Option<(Entity<VariablesForm>, WaitingConnect, Subscription)>,
    /// Further connections waiting to ask, oldest first.
    waiting: VecDeque<WaitingConnect>,
    /// The form saving a terminal's selection as a snippet (SNIP-08).
    snippet_editor: Option<(Entity<SnippetEditor>, Subscription)>,
    /// The hosts page, if saved hosts are set up (`HostsModel` installed).
    hosts: Option<(Entity<HostList>, Subscription)>,
    /// Whether the hosts page is in front rather than the active tab.
    is_showing_hosts: bool,
    focus_handle: FocusHandle,
}

impl Focusable for Pane {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        if let Some((bar, _)) = &self.quick_connect {
            return bar.focus_handle(cx);
        }
        if let Some((launcher, _, _)) = &self.snippet_launcher {
            return launcher.focus_handle(cx);
        }
        if let Some((form, _, _)) = &self.startup_form {
            return form.focus_handle(cx);
        }
        if let Some((editor, _)) = &self.snippet_editor {
            return editor.focus_handle(cx);
        }
        if let Some(hosts) = self.visible_hosts() {
            return hosts.focus_handle(cx);
        }
        self.tabs.active().map_or_else(
            || self.focus_handle.clone(),
            |tab| tab.view.focus_handle(cx),
        )
    }
}

impl Pane {
    /// A pane that starts on the hosts page if saved hosts are set up, else with one local
    /// terminal tab.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hosts = HostsModel::global(cx).map(|model| {
            let list = cx.new(|cx| HostList::new(model, window, cx));
            let subscription = cx.subscribe_in(&list, window, Self::hosts_event);
            (list, subscription)
        });
        let mut pane = Self {
            tabs: TabList::default(),
            rename: None,
            quick_connect: None,
            snippet_launcher: None,
            startup_form: None,
            waiting: VecDeque::new(),
            snippet_editor: None,
            hosts,
            is_showing_hosts: false,
            focus_handle: cx.focus_handle(),
        };
        if pane.hosts.is_none() {
            pane.open_tab(window, cx);
        } else {
            pane.focus_active(window, cx);
        }
        pane
    }

    /// The active tab's label, or "Hosts" while the hosts page is in front; for the window
    /// title.
    pub fn title(&self, cx: &gpui::App) -> SharedString {
        if self.visible_hosts().is_some() {
            return SharedString::new_static(HOSTS_TITLE);
        }
        self.tabs.active().map_or_else(
            || SharedString::new_static(DEFAULT_TITLE),
            |tab| label(tab, cx),
        )
    }

    /// The hosts page, if it's what the pane shows: chosen, or because no tab is open.
    fn visible_hosts(&self) -> Option<&Entity<HostList>> {
        self.hosts
            .as_ref()
            .filter(|_| self.is_showing_hosts || self.tabs.is_empty())
            .map(|(list, _)| list)
    }

    /// Whether the hosts page is in front.
    pub fn is_showing_hosts(&self) -> bool {
        self.visible_hosts().is_some()
    }

    fn show_hosts(&mut self, _: &ShowHosts, window: &mut Window, cx: &mut Context<Self>) {
        if self.hosts.is_none() {
            return;
        }
        // A second press goes back to the terminal.
        self.is_showing_hosts = !self.is_showing_hosts || self.tabs.is_empty();
        self.focus_active(window, cx);
    }

    fn hosts_event(
        &mut self,
        _: &Entity<HostList>,
        event: &HostListEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HostListEvent::Connect(requests) => {
                for request in requests {
                    self.open_saved_host(request, window, cx);
                }
            }
            HostListEvent::RunSnippet(request) => self.open_run(request, window, cx),
            HostListEvent::ExportKey { request, key } => {
                let key = HostsModel::global(cx).and_then(|m| m.read(cx).key(*key).cloned());
                self.connect_saved(request.as_ref().clone(), key, window, cx);
            }
        }
    }

    /// Opens a tab connected to a saved host. If its startup snippet asks for values, they're
    /// asked for first, and the tab opens once they're given (or the snippet is skipped).
    pub fn open_saved_host(
        &mut self,
        request: &ConnectRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connect_saved(request.clone(), None, window, cx);
    }

    /// [`open_saved_host`](Self::open_saved_host), then adds `key` to the host's
    /// `authorized_keys` over the new connection.
    fn connect_saved(
        &mut self,
        request: ConnectRequest,
        key: Option<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snippet = request
            .startup_snippet
            .and_then(|id| HostsModel::global(cx)?.read(cx).snippet(id).cloned());
        let Some(snippet) = snippet else {
            self.open_saved_tab(&request, None, key.as_ref(), window, cx);
            return;
        };
        let template = snippet.template();
        if template.is_plain() {
            let script = template.render(&[]).ok();
            self.open_saved_tab(&request, script, key.as_ref(), window, cx);
            return;
        }
        self.waiting.push_back(WaitingConnect {
            request,
            snippet,
            key,
        });
        self.ask_startup(window, cx);
    }

    /// Asks for the next waiting connection's startup snippet values, if no form is up.
    fn ask_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup_form.is_some() {
            return;
        }
        let Some(waiting) = self.waiting.pop_front() else {
            return;
        };
        let host = HostsModel::global(cx)
            .and_then(|m| {
                m.read(cx)
                    .host(waiting.request.host)
                    .map(|h| h.title().into_owned())
            })
            .unwrap_or_default();
        let heading = format!("Connect to {host}: {}", waiting.snippet.title());
        let form = cx
            .new(|cx| VariablesForm::new(&waiting.snippet, "Connect", window, cx).titled(heading));
        let subscription = cx.subscribe_in(
            &form,
            window,
            |pane, _, event: &VariablesEvent, window, cx| {
                let Some((_, waiting, _)) = pane.startup_form.take() else {
                    return;
                };
                // Cancelling skips the snippet, not the connection.
                let VariablesEvent::Done(script) = event;
                pane.open_saved_tab(
                    &waiting.request,
                    script.clone(),
                    waiting.key.as_ref(),
                    window,
                    cx,
                );
                pane.ask_startup(window, cx);
            },
        );
        form.focus_handle(cx).focus(window);
        self.startup_form = Some((form, waiting, subscription));
        cx.notify();
    }

    /// Whether a startup snippet's values are being asked for.
    pub fn is_asking_startup(&self) -> bool {
        self.startup_form.is_some()
    }

    /// Opens a tab connected to a saved host, marked with its colour, typing `startup` into its
    /// shell; notes the connection for Recents and the host's open sessions, starts the host's
    /// rules that start on connect, and adds `key` to its `authorized_keys` if given.
    fn open_saved_tab(
        &mut self,
        request: &ConnectRequest,
        startup: Option<SecretString>,
        key: Option<&Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.open_remote(
            &request.target,
            &request.options,
            startup,
            Some(request),
            window,
            cx,
        );
        if let Some(model) = HostsModel::global(cx) {
            model.update(cx, |model, cx| {
                model.record_connection(request.host, cx);
                model.session_opened(request.host, cx);
            });
        }
        // Rules set to start on connect ride on the tab's own connection (FWD-05).
        if let (Some(forwards), Some(connection)) = (
            ForwardsModel::global(cx),
            view.read(cx).connection().cloned(),
        ) {
            forwards.update(cx, |forwards, cx| {
                forwards.start_auto(request.host, &connection, cx);
            });
        }
        if let Some(key) = key {
            view.update(cx, |view, cx| view.install_key(key, cx));
        }
    }

    /// Opens a tab running `request`'s snippet on its hosts (SNIP-05).
    pub fn open_run(
        &mut self,
        request: &SnippetRunRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = cx.new(|cx| SnippetRun::new(request.clone(), window, cx));
        // A run has no shell to exit or bell to ring; it only needs redrawing as it goes.
        let subscription = cx.observe(&run, |_, _, cx| cx.notify());
        self.add_tab(TabView::Run(run), subscription, None, window, cx);
    }

    /// Number of open tabs.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Index of the active tab.
    pub fn active_index(&self) -> Option<usize> {
        self.tabs.active_index()
    }

    fn open_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| TerminalView::local(window, cx));
        let subscription = cx.subscribe_in(&view, window, |pane, view, event, window, cx| {
            pane.terminal_event(view.entity_id(), event, window, cx);
        });
        self.add_tab(TabView::Local(view), subscription, None, window, cx);
    }

    /// Opens a tab connected to `target` over SSH with default options, after the active one.
    pub fn open_remote_tab(
        &mut self,
        target: &ConnectTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_remote(target, &ConnectOptions::default(), None, None, window, cx);
    }

    fn open_remote(
        &mut self,
        target: &ConnectTarget,
        options: &ConnectOptions,
        startup: Option<SecretString>,
        saved: Option<&ConnectRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RemoteTerminal> {
        let view = cx.new(|cx| RemoteTerminal::new(target, options, startup, window, cx));
        let subscription = cx.subscribe_in(&view, window, |pane, view, event, window, cx| {
            pane.terminal_event(view.entity_id(), event, window, cx);
        });
        self.add_tab(
            TabView::Remote(view.clone()),
            subscription,
            saved,
            window,
            cx,
        );
        view
    }

    fn add_tab(
        &mut self,
        view: TabView,
        subscription: Subscription,
        saved: Option<&ConnectRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tabs.open(PaneTab {
            view,
            name: None,
            has_bell: false,
            host: saved.map(|request| request.host),
            colour: saved.and_then(|request| request.colour),
            _subscription: subscription,
        });
        self.is_showing_hosts = false;
        self.focus_active(window, cx);
    }

    fn quick_connect(&mut self, _: &QuickConnect, window: &mut Window, cx: &mut Context<Self>) {
        let bar = cx.new(|cx| QuickConnectBar::new(window, cx));
        let subscription = cx.subscribe_in(&bar, window, |pane, _, event, window, cx| {
            pane.quick_connect = None;
            match event {
                QuickConnectEvent::Connect(target) => pane.open_remote_tab(target, window, cx),
                QuickConnectEvent::ConnectSaved(request) => {
                    pane.open_saved_host(request, window, cx);
                }
                QuickConnectEvent::Dismissed => pane.focus_active(window, cx),
            }
        });
        bar.focus_handle(cx).focus(window);
        self.quick_connect = Some((bar, subscription));
        cx.notify();
    }

    /// Opens the snippet list over the active tab; the snippet chosen runs in it.
    fn run_snippet(&mut self, _: &RunSnippet, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = HostsModel::global(cx) else {
            return;
        };
        let target = match self.tabs.active() {
            Some(tab) if self.visible_hosts().is_none() && tab.view.terminal(cx).is_some() => {
                tab.view.entity_id()
            }
            _ => {
                notify::info("Open a terminal tab to run a snippet in it", cx);
                return;
            }
        };
        if model.read(cx).snippets().is_empty() {
            notify::info(
                "There are no snippets yet; add them on the Snippets page",
                cx,
            );
            return;
        }
        let launcher = cx.new(|cx| {
            SnippetLauncher::new(model, "Run a snippet in this terminal", "Run", window, cx)
        });
        let subscription = cx.subscribe_in(&launcher, window, Self::launcher_event);
        launcher.focus_handle(cx).focus(window);
        self.snippet_launcher = Some((launcher, target, subscription));
        cx.notify();
    }

    fn launcher_event(
        &mut self,
        _: &Entity<SnippetLauncher>,
        event: &SnippetLauncherEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, target, _)) = self.snippet_launcher.take() else {
            return;
        };
        if let SnippetLauncherEvent::Run { title, script, .. } = event {
            let terminal = self
                .tabs
                .position(|tab| tab.view.entity_id() == target)
                .and_then(|index| self.tabs.get(index))
                .and_then(|tab| tab.view.terminal(cx));
            let ran = terminal.is_some_and(|terminal| {
                terminal.update(cx, |terminal, cx| terminal.run_script(script, cx))
            });
            if !ran {
                notify::info(
                    format!("{title} didn't run: its tab is no longer running"),
                    cx,
                );
            }
        }
        self.focus_active(window, cx);
    }

    /// Opens the snippet form holding the active terminal's selection.
    fn save_selection(
        &mut self,
        _: &SaveSelectionAsSnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.visible_hosts().is_some() {
            return;
        }
        let Some(request) = self
            .tabs
            .active()
            .and_then(|tab| tab.view.terminal(cx))
            .and_then(|terminal| terminal.read(cx).selected_text())
        else {
            return;
        };
        // Resolves as soon as the terminal's task answers, or with `None` if it stops.
        cx.spawn_in(window, async move |this, cx| {
            let text = request.await;
            let opened = this.update_in(cx, |pane, window, cx| {
                match text.filter(|text| !text.trim().is_empty()) {
                    Some(text) => pane.open_snippet_editor(text, window, cx),
                    None => notify::info("Select the commands to save first", cx),
                }
            });
            if opened.is_err() {
                tracing::debug!("pane closed before the selection was read");
            }
        })
        .detach();
    }

    /// Opens the form for a new snippet whose script starts as `script`.
    pub fn open_snippet_editor(
        &mut self,
        script: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = HostsModel::global(cx) else {
            return;
        };
        let editor = cx.new(|cx| {
            SnippetEditor::new(
                model,
                SnippetEditorMode::New {
                    package: None,
                    script,
                },
                window,
                cx,
            )
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |pane, _, event: &SnippetEditorEvent, window, cx| {
                pane.snippet_editor = None;
                if let SnippetEditorEvent::Done(Some(_)) = event {
                    notify::info("Saved to your snippets", cx);
                }
                pane.focus_active(window, cx);
            },
        );
        self.snippet_editor = Some((editor, subscription));
        cx.notify();
    }

    /// Whether the snippet form is open over the pane.
    pub fn is_snippet_editor_open(&self) -> bool {
        self.snippet_editor.is_some()
    }

    /// Whether the snippet list (or a snippet's variables form) is open over a tab.
    pub fn is_snippet_launcher_open(&self) -> bool {
        self.snippet_launcher.is_some()
    }

    /// Whether the quick connect bar is open.
    pub fn is_quick_connect_open(&self) -> bool {
        self.quick_connect.is_some()
    }

    fn terminal_event(
        &mut self,
        id: EntityId,
        event: &TerminalViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == TerminalViewEvent::Bell {
            let active = self.tabs.active().map(|tab| tab.view.entity_id());
            if active != Some(id)
                && let Some(index) = self.tabs.position(|tab| tab.view.entity_id() == id)
                && let Some(tab) = self.tabs.get_mut(index)
            {
                tab.has_bell = true;
                cx.notify();
            }
            return;
        }
        // A shell that ended normally (`exit`, Ctrl+D) closes its tab. A new title, or a shell
        // that failed, only needs a redraw: the failed one stays open so its last output and
        // status can be read.
        if !is_clean_exit(event) {
            cx.notify();
            return;
        }
        if let Some(index) = self.tabs.position(|tab| tab.view.entity_id() == id) {
            self.close_tab_at(index, window, cx);
        }
    }

    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.close(index) else {
            return;
        };
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| rename.tab == tab.view.entity_id())
        {
            self.rename = None;
        }
        if let Some(host) = tab.host
            && let Some(model) = HostsModel::global(cx)
        {
            model.update(cx, |model, cx| model.session_closed(host, cx));
        }
        // Dropping the tab drops its view, which stops the terminal and hangs up the shell.
        drop(tab);
        self.focus_active(window, cx);
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hosts) = self.visible_hosts() {
            hosts.focus_handle(cx).focus(window);
            cx.notify();
            return;
        }
        if let Some(index) = self.tabs.active_index()
            && let Some(tab) = self.tabs.get_mut(index)
        {
            tab.has_bell = false;
        }
        match self.tabs.active() {
            Some(tab) => tab.view.focus_handle(cx).focus(window),
            None => self.focus_handle.focus(window),
        }
        cx.notify();
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tab(window, cx);
    }

    /// Closes the active tab, unless it's pinned (or the hosts page is in front).
    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible_hosts().is_some() {
            return;
        }
        if let Some(index) = self.tabs.active_index()
            && !self.tabs.is_pinned(index)
        {
            self.close_tab_at(index, window, cx);
        }
    }

    fn pin_tab(&mut self, _: &PinTab, _: &mut Window, cx: &mut Context<Self>) {
        if self.visible_hosts().is_none()
            && let Some(index) = self.tabs.active_index()
        {
            self.tabs.toggle_pin(index);
            cx.notify();
        }
    }

    /// Whether the active tab is pinned.
    pub fn is_active_pinned(&self) -> bool {
        self.tabs
            .active_index()
            .is_some_and(|index| self.tabs.is_pinned(index))
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        // From the hosts page, the next tab is the one that was active.
        if !std::mem::take(&mut self.is_showing_hosts) {
            self.tabs.activate_next();
        }
        self.focus_active(window, cx);
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.is_showing_hosts) {
            self.tabs.activate_previous();
        }
        self.focus_active(window, cx);
    }

    fn move_tab_left(&mut self, _: &MoveTabLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.tabs.move_active(Step::Left);
        cx.notify();
    }

    fn move_tab_right(&mut self, _: &MoveTabRight, _: &mut Window, cx: &mut Context<Self>) {
        self.tabs.move_active(Step::Right);
        cx.notify();
    }

    fn rename_tab(&mut self, _: &RenameTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.active_index() {
            self.start_rename(index, window, cx);
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.activate(index);
        self.is_showing_hosts = false;
        self.focus_active(window, cx);
    }

    /// Replaces the label of the tab at `index` with a text field.
    fn start_rename(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let id = tab.view.entity_id();
        let current = label(tab, cx);
        let input = cx.new(|cx| TextInput::new(current, InputKind::SingleEdit, window, cx));
        let subscription = cx.subscribe_in(&input, window, move |pane, _, event, window, cx| {
            pane.finish_rename(id, event, window, cx);
        });
        self.rename = Some(Rename {
            tab: id,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn finish_rename(
        &mut self,
        id: EntityId,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let TextInputEvent::Changed(_) = event {
            return;
        }
        if let TextInputEvent::Confirmed(text) = event
            && let Some(index) = self.tabs.position(|tab| tab.view.entity_id() == id)
            && let Some(tab) = self.tabs.get_mut(index)
        {
            // Clearing the name goes back to the program's title.
            let name = text.trim();
            tab.name = (!name.is_empty()).then(|| SharedString::from(name.to_owned()));
        }
        self.rename = None;
        self.focus_active(window, cx);
    }

    /// Moves the dragged tab to `to`.
    fn drop_tab(&mut self, dragged: &DraggedTab, to: usize, cx: &mut Context<Self>) {
        if let Some(from) = self
            .tabs
            .position(|tab| tab.view.entity_id() == dragged.tab)
        {
            self.tabs.move_tab(from, to);
            cx.notify();
        }
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> TabBar {
        let last = self.tabs.len().saturating_sub(1);
        let hosts_in_front = self.visible_hosts().is_some();
        let hosts_tab = self.hosts.as_ref().map(|_| {
            Tab::new("hosts-tab", SharedString::new_static(HOSTS_TITLE))
                .active(hosts_in_front)
                .on_click(cx.listener(|pane, _, window, cx| {
                    pane.is_showing_hosts = true;
                    pane.focus_active(window, cx);
                }))
        });
        let tabs = self.tabs.iter().enumerate().map(|(index, tab)| {
            let id = tab.view.entity_id();
            let text = label(tab, cx);
            let label = match &self.rename {
                Some(rename) if rename.tab == id => rename.input.clone().into_any_element(),
                _ => text.clone().into_any_element(),
            };
            let dragged = DraggedTab {
                tab: id,
                label: text,
            };
            Tab::new(("tab", id.as_u64()), label)
                .active(!hosts_in_front && self.tabs.active_index() == Some(index))
                .indicator(tab.has_bell)
                .pinned(self.tabs.is_pinned(index))
                .mark(tab.colour.map(|colour| cx.theme().colors.marks.get(colour)))
                .on_click(
                    cx.listener(move |pane, event: &gpui::ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            pane.start_rename(index, window, cx);
                        } else {
                            pane.activate(index, window, cx);
                        }
                    }),
                )
                .when(!self.tabs.is_pinned(index), |tab| {
                    tab.on_close({
                        let pane = cx.weak_entity();
                        move |window, cx| {
                            let closed =
                                pane.update(cx, |pane, cx| pane.close_tab_at(index, window, cx));
                            if closed.is_err() {
                                tracing::debug!(
                                    "pane closed before its tab's close button was handled"
                                );
                            }
                        }
                    })
                })
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedTab>(move |style, _, _, cx| {
                    style
                        .border_l(cx.theme().metrics.tab_indicator)
                        .border_color(cx.theme().colors.accent)
                })
                .on_drop(cx.listener(move |pane, dragged: &DraggedTab, _, cx| {
                    pane.drop_tab(dragged, index, cx);
                }))
        });
        TabBar::new("tabs")
            .tabs(hosts_tab.into_iter().chain(tabs).collect::<Vec<_>>())
            .end_button(
                "+",
                cx.listener(|pane, _, window, cx| pane.open_tab(window, cx)),
            )
            .on_drop(cx.listener(move |pane, dragged: &DraggedTab, _, cx| {
                pane.drop_tab(dragged, last, cx);
            }))
    }
}

/// A shell that ended normally (`exit`, Ctrl+D).
fn is_clean_exit(event: &TerminalViewEvent) -> bool {
    matches!(event, TerminalViewEvent::Exited(exit) if exit.is_success())
}

/// What a tab shows: the user's name, else the program's title, else a default.
fn label(tab: &PaneTab, cx: &gpui::App) -> SharedString {
    tab.name
        .clone()
        .or_else(|| tab.view.title(cx))
        .unwrap_or_else(|| SharedString::new_static(DEFAULT_TITLE))
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = match self.visible_hosts() {
            Some(hosts) => Some(hosts.clone().into_any_element()),
            None => self.tabs.active().map(|tab| tab.view.element()),
        };
        let is_empty = active.is_none();
        div()
            .key_context("Pane")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::move_tab_left))
            .on_action(cx.listener(Self::move_tab_right))
            .on_action(cx.listener(Self::rename_tab))
            .on_action(cx.listener(Self::quick_connect))
            .on_action(cx.listener(Self::run_snippet))
            .on_action(cx.listener(Self::save_selection))
            .on_action(cx.listener(Self::show_hosts))
            .on_action(cx.listener(Self::pin_tab))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .size_full()
            .child(self.tab_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .children(active)
                    .when(is_empty, |d| {
                        d.items_center()
                            .justify_center()
                            .bg(theme.colors.background)
                            .text_color(theme.colors.text_muted)
                            .child(
                                div()
                                    .id("empty-new-tab")
                                    .px(theme.spacing.lg)
                                    .py(theme.spacing.sm)
                                    .rounded(theme.radius.sm)
                                    .border(theme.metrics.border_width)
                                    .border_color(theme.colors.border)
                                    .hover(|style| style.text_color(theme.colors.text))
                                    .on_click(cx.listener(|pane, _, window, cx| {
                                        pane.open_tab(window, cx);
                                    }))
                                    .child("New tab"),
                            )
                            .child(
                                div()
                                    .id("empty-quick-connect")
                                    .ml(theme.spacing.md)
                                    .px(theme.spacing.lg)
                                    .py(theme.spacing.sm)
                                    .rounded(theme.radius.sm)
                                    .border(theme.metrics.border_width)
                                    .border_color(theme.colors.border)
                                    .hover(|style| style.text_color(theme.colors.text))
                                    .on_click(cx.listener(|pane, _, window, cx| {
                                        pane.quick_connect(&QuickConnect, window, cx);
                                    }))
                                    .child("Quick connect"),
                            )
                    }),
            )
            .when_some(self.quick_connect.as_ref(), |d, (bar, _)| {
                d.child(bar.clone())
            })
            .when_some(self.snippet_launcher.as_ref(), |d, (launcher, _, _)| {
                d.child(launcher.clone())
            })
            .when_some(self.startup_form.as_ref(), |d, (form, _, _)| {
                d.child(form.clone())
            })
            .when_some(self.snippet_editor.as_ref(), |d, (editor, _)| {
                d.child(editor.clone())
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use gpui::{TestAppContext, VisualTestContext};
    use ssherlock_terminal::{ShellConfig, ShellProgram};

    use super::*;
    use crate::terminal::DefaultShell;

    /// A pane in a test window. Its terminals are pointed at a program that doesn't exist, so
    /// no real shell is started.
    fn pane(cx: &mut TestAppContext) -> (Entity<Pane>, &mut VisualTestContext) {
        cx.update(|cx| {
            crate::keymap::init(cx);
            cx.set_global(DefaultShell(ShellConfig {
                program: ShellProgram::Command {
                    program: "/nonexistent/ssherlock-test-shell".into(),
                    args: Vec::new(),
                },
                ..ShellConfig::default()
            }));
        });
        cx.add_window_view(Pane::new)
    }

    #[gpui::test]
    fn actions_open_switch_move_and_close_tabs(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        let state = |cx: &mut VisualTestContext| {
            pane.read_with(cx, |pane, _| (pane.tab_count(), pane.active_index()))
        };
        assert_eq!(state(cx), (1, Some(0)));

        cx.dispatch_action(NewTab);
        cx.dispatch_action(NewTab);
        assert_eq!(state(cx), (3, Some(2)));

        cx.dispatch_action(NextTab);
        assert_eq!(state(cx), (3, Some(0)));
        cx.dispatch_action(PreviousTab);
        assert_eq!(state(cx), (3, Some(2)));
        cx.dispatch_action(MoveTabLeft);
        assert_eq!(state(cx), (3, Some(1)));
        cx.dispatch_action(MoveTabRight);
        assert_eq!(state(cx), (3, Some(2)));

        cx.dispatch_action(CloseTab);
        assert_eq!(state(cx), (2, Some(1)));
        cx.dispatch_action(CloseTab);
        cx.dispatch_action(CloseTab);
        assert_eq!(state(cx), (0, None));
        // Actions still reach an empty pane.
        cx.dispatch_action(NewTab);
        assert_eq!(state(cx), (1, Some(0)));
    }

    #[gpui::test]
    fn quick_connect_opens_and_dismisses(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        cx.dispatch_action(QuickConnect);
        assert!(pane.read_with(cx, |pane, _| pane.is_quick_connect_open()));
        cx.simulate_keystrokes("escape");
        assert!(!pane.read_with(cx, |pane, _| pane.is_quick_connect_open()));
        assert_eq!(pane.read_with(cx, |pane, _| pane.tab_count()), 1);
    }

    /// Regression: the bar didn't block the mouse, so the terminal under it saw every click
    /// on it and took focus back. Once focus had left the bar, clicking it couldn't return it.
    #[gpui::test]
    fn clicking_the_quick_connect_bar_over_a_terminal_focuses_it(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        cx.dispatch_action(QuickConnect);
        cx.run_until_parked();
        let bar_has_focus = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let pane = pane.read(cx);
                let (bar, _) = pane.quick_connect.as_ref().expect("bar is open");
                bar.focus_handle(cx).contains_focused(window, cx)
            })
        };
        assert!(bar_has_focus(cx), "the bar takes focus as it opens");

        let size = cx.update(|window, _| window.viewport_size());
        let on_terminal = gpui::point(size.width / 2., size.height * 0.75);
        cx.simulate_mouse_move(on_terminal, None, gpui::Modifiers::none());
        cx.simulate_click(on_terminal, gpui::Modifiers::none());
        assert!(!bar_has_focus(cx), "clicking the terminal focuses it");

        let field = cx
            .debug_bounds("quick-connect-input")
            .expect("bar is drawn");
        cx.simulate_mouse_move(field.center(), None, gpui::Modifiers::none());
        cx.simulate_click(field.center(), gpui::Modifiers::none());
        assert!(
            bar_has_focus(cx),
            "clicking the bar's field focuses it again"
        );
        assert!(pane.read_with(cx, |pane, _| pane.is_quick_connect_open()));
    }

    /// Regression: the terminal's find bar didn't block the mouse either, so clicking its
    /// field from the terminal left focus in the terminal.
    #[gpui::test]
    fn clicking_the_find_bar_focuses_it(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        let size = cx.update(|window, _| window.viewport_size());
        let on_terminal = gpui::point(size.width / 2., size.height * 0.75);
        let click = |at: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext| {
            cx.simulate_mouse_move(at, None, gpui::Modifiers::none());
            cx.simulate_click(at, gpui::Modifiers::none());
        };
        click(on_terminal, cx);
        cx.dispatch_action(crate::terminal::actions::Find);
        cx.run_until_parked();
        let field = cx
            .debug_bounds("terminal-search-input")
            .expect("find bar is open");
        let field_has_focus = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let terminal = match pane.read(cx).tabs.active().map(|tab| &tab.view) {
                    Some(TabView::Local(terminal)) => Some(terminal),
                    _ => None,
                }
                .expect("the pane has a local terminal tab");
                let field = terminal.read(cx).search_focus_handle(cx);
                field.expect("find bar is open").is_focused(window)
            })
        };
        assert!(field_has_focus(cx), "Find focuses the field");

        click(on_terminal, cx);
        assert!(!field_has_focus(cx), "clicking the terminal focuses it");
        click(field.center(), cx);
        assert!(field_has_focus(cx), "clicking the field focuses it again");
    }

    #[gpui::test]
    fn quick_connect_opens_a_remote_tab(cx: &mut TestAppContext) {
        // A real runtime: the connection attempt runs on it. Port 9 on localhost has nothing
        // listening, so the attempt fails at once and never leaves this machine.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("ssherlock-ui-qc-{}", std::process::id()));
        cx.update(|cx| {
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
            cx.set_global(crate::ssh::SshEnvironment::new(
                dir.join("known_hosts"),
                Vec::new(),
                None,
                Some("tester".into()),
            ));
        });
        let (pane, cx) = pane(cx);
        cx.dispatch_action(QuickConnect);
        cx.simulate_input("127.0.0.1:not-a-port");
        cx.simulate_keystrokes("enter");
        assert!(
            pane.read_with(cx, |pane, _| pane.is_quick_connect_open()),
            "invalid text keeps the bar open"
        );
        cx.simulate_keystrokes("escape");

        cx.dispatch_action(QuickConnect);
        cx.simulate_input("127.0.0.1:9");
        cx.simulate_keystrokes("enter");
        let (count, active, title) = pane.read_with(cx, |pane, cx| {
            (pane.tab_count(), pane.active_index(), pane.title(cx))
        });
        assert_eq!((count, active), (2, Some(1)));
        assert_eq!(
            title, "tester@127.0.0.1:9",
            "the user comes from the environment"
        );
        drop(runtime);
    }

    #[gpui::test]
    fn renaming_sets_and_clears_the_label(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        let title = |cx: &mut VisualTestContext| pane.read_with(cx, Pane::title);
        assert_eq!(title(cx), DEFAULT_TITLE);

        cx.dispatch_action(RenameTab);
        cx.simulate_input("prod db");
        cx.simulate_keystrokes("enter");
        assert_eq!(title(cx), "prod db");

        cx.dispatch_action(RenameTab);
        cx.simulate_keystrokes("x escape");
        assert_eq!(title(cx), "prod db", "escape keeps the old name");

        cx.dispatch_action(RenameTab);
        cx.simulate_keystrokes("backspace enter");
        assert_eq!(
            title(cx),
            DEFAULT_TITLE,
            "an empty name goes back to the default"
        );
    }

    /// A pane with saved hosts set up over an in-memory database holding `hosts`.
    fn pane_with_hosts<'a>(
        hosts: &[ssherlock_core::hosts::Host],
        cx: &'a mut TestAppContext,
    ) -> (Entity<Pane>, Entity<HostsModel>, &'a mut VisualTestContext) {
        use ssherlock_store::Repository as _;

        cx.update(crate::notify::init);
        let store = std::sync::Arc::new(ssherlock_store::Store::open_in_memory().unwrap());
        store.upsert_all(hosts).unwrap();
        let model = cx.update(|cx| HostsModel::install(store, cx));
        cx.run_until_parked();
        let (pane, cx) = pane(cx);
        cx.run_until_parked();
        (pane, model, cx)
    }

    #[gpui::test]
    fn the_hosts_page_toggles_and_fills_an_empty_pane(cx: &mut TestAppContext) {
        let (pane, _, cx) = pane_with_hosts(&[], cx);
        let state = |cx: &mut VisualTestContext| {
            pane.read_with(cx, |pane, cx| {
                (pane.is_showing_hosts(), pane.title(cx).to_string())
            })
        };
        assert_eq!(
            state(cx),
            (true, HOSTS_TITLE.to_owned()),
            "it starts on the hosts page, with no tab open"
        );
        assert_eq!(pane.read_with(cx, |pane, _| pane.tab_count()), 0);
        cx.dispatch_action(NewTab);
        assert_eq!(state(cx), (false, DEFAULT_TITLE.to_owned()));
        cx.dispatch_action(ShowHosts);
        assert_eq!(state(cx), (true, HOSTS_TITLE.to_owned()));
        cx.dispatch_action(ShowHosts);
        assert!(!state(cx).0, "a second press goes back");
        cx.dispatch_action(ShowHosts);
        cx.dispatch_action(NextTab);
        assert!(!state(cx).0, "the next tab leaves the hosts page");

        cx.dispatch_action(CloseTab);
        assert!(state(cx).0, "with no tabs left, the hosts page shows");
        cx.dispatch_action(ShowHosts);
        assert!(state(cx).0, "and stays, as there's nothing to go back to");
        cx.dispatch_action(NewTab);
        assert!(!state(cx).0, "a new tab comes to the front");
    }

    #[gpui::test]
    fn connecting_to_a_saved_host_from_the_keyboard(cx: &mut TestAppContext) {
        // Port 9 on localhost has nothing listening, so the attempt fails at once and never
        // leaves this machine.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("ssherlock-ui-hosts-{}", std::process::id()));
        cx.update(|cx| {
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
            cx.set_global(crate::ssh::SshEnvironment::new(
                dir.join("known_hosts"),
                Vec::new(),
                None,
                Some("tester".into()),
            ));
        });
        let mut host = ssherlock_core::hosts::Host::new(
            "127.0.0.1".parse().unwrap(),
            ssherlock_core::Timestamp::UNIX_EPOCH,
        );
        host.label = "local test".into();
        host.settings.port = ssherlock_core::Port::new(9);
        host.settings.username = Some("saved-user".into());
        host.settings.colour = Some(ssherlock_core::hosts::Colour::Teal);
        let id = host.id;
        let (pane, model, cx) = pane_with_hosts(&[host], cx);

        // The pane starts on the hosts page with the cursor on the first host.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let (count, showing, title) = pane.read_with(cx, |pane, cx| {
            (pane.tab_count(), pane.is_showing_hosts(), pane.title(cx))
        });
        assert_eq!((count, showing), (1, false));
        assert_eq!(
            title, "saved-user@127.0.0.1:9",
            "the saved user and port are used"
        );
        let last_connected =
            model.read_with(cx, |m, _| m.host(id).and_then(|h| h.last_connected_at));
        assert!(
            last_connected.is_some(),
            "the connection is recorded for Recents"
        );
        let colour = pane.read_with(cx, |pane, _| pane.tabs.active().and_then(|tab| tab.colour));
        assert_eq!(
            colour,
            Some(ssherlock_core::hosts::Colour::Teal),
            "the tab carries the host's colour"
        );
        assert_eq!(model.read_with(cx, |m, _| m.open_sessions(id)), 1);
        cx.dispatch_action(CloseTab);
        assert_eq!(
            model.read_with(cx, |m, _| m.open_sessions(id)),
            0,
            "closing the tab ends the session"
        );
        drop(runtime);
    }

    /// SNIP-04: a snippet chosen from the list is typed into the active tab and run, after its
    /// variables are asked for.
    #[gpui::test]
    fn a_snippet_runs_in_the_active_tab(cx: &mut TestAppContext) {
        use ssherlock_core::snippets::Snippet;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let typed = std::env::temp_dir().join(format!(
            "ssherlock-snippet-run-{}",
            ssherlock_core::Id::<()>::generate()
        ));
        cx.update(|cx| {
            crate::keymap::init(cx);
            crate::notify::init(cx);
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
        });
        let store = std::sync::Arc::new(ssherlock_store::Store::open_in_memory().unwrap());
        let model = cx.update(|cx| HostsModel::install(store, cx));
        let now = ssherlock_core::Timestamp::UNIX_EPOCH;
        model.update(cx, |m, cx| {
            m.save_snippet(Snippet::new("Uptime", "uptime\n", now), cx);
            m.save_snippet(Snippet::new("Greet", "echo hello {{who:world}}", now), cx);
        });
        cx.run_until_parked();
        // The tab's program writes what's typed into it to a file, standing in for a shell.
        let script = format!("cat > '{}'", typed.display());
        cx.update(|cx| {
            cx.set_global(DefaultShell(ShellConfig {
                program: ShellProgram::Command {
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), script.into()],
                },
                ..ShellConfig::default()
            }));
        });
        let (pane, cx) = cx.add_window_view(Pane::new);
        cx.run_until_parked();

        // From the hosts page there's no terminal to run in.
        cx.dispatch_action(RunSnippet);
        assert!(!pane.read_with(cx, |p, _| p.is_snippet_launcher_open()));

        cx.dispatch_action(NewTab);
        cx.run_until_parked();
        cx.dispatch_action(RunSnippet);
        assert!(pane.read_with(cx, |p, _| p.is_snippet_launcher_open()));
        cx.simulate_input("upt");
        cx.simulate_keystrokes("enter");
        assert!(
            !pane.read_with(cx, |p, _| p.is_snippet_launcher_open()),
            "a snippet without variables runs straight away"
        );

        cx.dispatch_action(RunSnippet);
        cx.simulate_input("greet");
        cx.simulate_keystrokes("enter");
        let filling = pane.read_with(cx, |p, cx| {
            p.snippet_launcher
                .as_ref()
                .is_some_and(|(l, _, _)| l.read(cx).is_filling())
        });
        assert!(filling, "a snippet with variables asks for them first");
        cx.simulate_input("there");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        let wanted = "uptime\necho hello there\n";
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut got = String::new();
        while std::time::Instant::now() < deadline {
            got = std::fs::read_to_string(&typed).unwrap_or_default();
            if got == wanted {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            cx.run_until_parked();
        }
        let _ = std::fs::remove_file(&typed);
        assert_eq!(got, wanted);
        drop(runtime);
    }

    /// Phase 6's exit check (SNIP-05, CONN-26): a snippet with two variables runs on five
    /// hosts at once, and each shows its own output and exit status.
    #[gpui::test]
    fn a_snippet_with_two_variables_runs_on_five_hosts(cx: &mut TestAppContext) {
        use ssherlock_core::snippets::Snippet;
        use ssherlock_terminal::PtyExit;

        use crate::forwarding::test_support::wait_until;
        use crate::snippets::run::RunStatus;
        use crate::snippets::test_support::command_server;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let names = ["lab-1", "lab-2", "lab-3", "lab-4", "lab-5"];
        let ports: Vec<u16> = runtime.block_on(async {
            let mut ports = Vec::new();
            for name in names {
                ports.push(command_server(name).await);
            }
            ports
        });
        let dir = std::env::temp_dir().join(format!(
            "ssherlock-snippet-hosts-{}",
            ssherlock_core::Id::<()>::generate()
        ));
        cx.update(|cx| {
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
            cx.set_global(crate::ssh::SshEnvironment::new(
                dir.join("known_hosts"),
                Vec::new(),
                None,
                Some("tester".into()),
            ));
        });
        let now = ssherlock_core::Timestamp::UNIX_EPOCH;
        let hosts: Vec<ssherlock_core::hosts::Host> = names
            .iter()
            .zip(&ports)
            .map(|(name, port)| {
                let mut host = ssherlock_core::hosts::Host::new("127.0.0.1".parse().unwrap(), now);
                (*name).clone_into(&mut host.label);
                host.settings.port = ssherlock_core::Port::new(*port);
                host
            })
            .collect();
        let (pane, model, cx) = pane_with_hosts(&hosts, cx);
        model.update(cx, |m, cx| {
            let greet = Snippet::new("Greet", "echo {{greeting}} from {{place:the lab}}", now);
            m.save_snippet(greet, cx);
        });
        cx.run_until_parked();

        // Every host selected, R, the snippet, then its two variables: one typed, one default.
        cx.simulate_keystrokes("secondary-a r");
        cx.simulate_input("greet");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let run = pane.read_with(cx, |pane, _| match pane.tabs.active().map(|t| &t.view) {
            Some(TabView::Run(run)) => run.clone(),
            _ => panic!("a run tab opens"),
        });
        assert_eq!(pane.read_with(cx, Pane::title), "Greet");

        // Each new server's host key is asked about, one at a time.
        for _ in &names {
            wait_until(cx, "a host key question", |cx| {
                run.read_with(cx, SnippetRun::is_asking)
            });
            cx.simulate_keystrokes("enter");
        }
        wait_until(cx, "every host to finish", |cx| {
            run.read_with(cx, |run, _| {
                run.statuses().iter().all(RunStatus::is_finished)
            })
        });
        run.read_with(cx, |run, _| {
            assert_eq!(
                run.statuses(),
                vec![RunStatus::Exited(PtyExit::Code(0)); names.len()]
            );
            for (index, name) in names.iter().enumerate() {
                assert_eq!(
                    run.output(index),
                    [format!("{name}: hello from the lab")],
                    "{name}"
                );
            }
        });

        // Closing the tab is all it takes to be done with it.
        cx.dispatch_action(CloseTab);
        assert!(pane.read_with(cx, |p, _| p.tab_count() == 0));
        let _ = std::fs::remove_dir_all(&dir);
        drop(runtime);
    }

    /// SNIP-06, CONN-16: a host's startup snippet asks for its values before the tab
    /// connects, then is typed into the shell once it's ready.
    #[gpui::test]
    fn a_startup_snippet_is_asked_for_then_typed(cx: &mut TestAppContext) {
        use ssherlock_core::snippets::Snippet;

        use crate::forwarding::test_support::wait_until;
        use crate::snippets::test_support::shell_server;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (port, typed) = runtime.block_on(shell_server("lab"));
        let dir = std::env::temp_dir().join(format!(
            "ssherlock-startup-{}",
            ssherlock_core::Id::<()>::generate()
        ));
        // The server's key is trusted already, so nothing else is asked.
        let key = include_str!("../../../ssherlock-ssh/tests/fixtures/id_ed25519.pub");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("known_hosts"),
            format!("[127.0.0.1]:{port} {}", key.trim()),
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
            cx.set_global(crate::ssh::SshEnvironment::new(
                dir.join("known_hosts"),
                Vec::new(),
                None,
                Some("tester".into()),
            ));
        });
        let now = ssherlock_core::Timestamp::UNIX_EPOCH;
        let snippet = Snippet::new("Go to the app", "cd {{dir:/srv}}", now);
        let mut host = ssherlock_core::hosts::Host::new("127.0.0.1".parse().unwrap(), now);
        host.label = "lab".into();
        host.settings.port = ssherlock_core::Port::new(port);
        host.settings.startup_snippet = Some(snippet.id);
        let (pane, model, cx) = pane_with_hosts(&[host], cx);
        model.update(cx, |m, cx| m.save_snippet(snippet, cx));
        cx.run_until_parked();

        cx.simulate_keystrokes("enter");
        let state = |cx: &mut VisualTestContext| {
            pane.read_with(cx, |p, _| (p.is_asking_startup(), p.tab_count()))
        };
        assert_eq!(state(cx), (true, 0), "the values come first");
        cx.simulate_input("/var/www");
        cx.simulate_keystrokes("enter");
        assert_eq!(state(cx), (false, 1), "then the tab opens");

        wait_until(cx, "the startup snippet to be typed", |_| {
            typed.lock().unwrap().contains("cd /var/www\r")
        });
        assert_eq!(*typed.lock().unwrap(), "cd /var/www\r");
        let _ = std::fs::remove_dir_all(&dir);
        drop(runtime);
    }

    /// SNIP-08: text selected in a terminal opens the snippet form as its script.
    #[gpui::test]
    fn the_selection_is_saved_as_a_snippet(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        cx.update(|cx| {
            crate::keymap::init(cx);
            cx.set_global(crate::runtime::TokioHandle::new(runtime.handle().clone()));
        });
        let (pane, model, cx) = pane_with_hosts(&[], cx);
        // The tab's program prints a command, then waits.
        cx.update(|_, cx| {
            cx.set_global(DefaultShell(ShellConfig {
                program: ShellProgram::Command {
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "printf 'uptime -p'; exec cat".into()],
                },
                ..ShellConfig::default()
            }));
        });
        cx.dispatch_action(NewTab);
        let terminal = pane.read_with(cx, |p, cx| {
            p.tabs.active().and_then(|t| t.view.terminal(cx)).unwrap()
        });
        let grid = |cx: &mut VisualTestContext| terminal.read_with(cx, |t, _| t.grid_bounds());
        crate::forwarding::test_support::wait_until(cx, "the grid", |cx| grid(cx).is_some());
        // Time for the program's output to reach the screen.
        std::thread::sleep(std::time::Duration::from_millis(300));
        cx.run_until_parked();

        // Nothing selected: nothing to save.
        cx.dispatch_action(SaveSelectionAsSnippet);
        cx.run_until_parked();
        assert!(!pane.read_with(cx, |p, _| p.is_snippet_editor_open()));

        // A drag across the first row selects the command.
        let bounds = grid(cx).unwrap();
        let row = bounds.origin.y + gpui::px(4.);
        let start = gpui::point(bounds.origin.x + gpui::px(1.), row);
        let end = gpui::point(bounds.origin.x + gpui::px(400.), row);
        cx.simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(end, Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        cx.simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.dispatch_action(SaveSelectionAsSnippet);
        crate::forwarding::test_support::wait_until(cx, "the snippet form", |cx| {
            pane.read_with(cx, |p, _| p.is_snippet_editor_open())
        });
        cx.simulate_input("Uptime");
        cx.simulate_keystrokes("secondary-enter");
        cx.run_until_parked();
        assert!(!pane.read_with(cx, |p, _| p.is_snippet_editor_open()));
        let saved = model
            .read_with(cx, |m, _| m.snippets().first().cloned())
            .unwrap();
        assert_eq!(
            (saved.title(), saved.script.as_str()),
            ("Uptime", "uptime -p")
        );
        drop(runtime);
    }

    #[gpui::test]
    fn a_pinned_tab_stays_open_until_unpinned(cx: &mut TestAppContext) {
        let (pane, cx) = pane(cx);
        cx.dispatch_action(NewTab);
        cx.dispatch_action(PinTab);
        let state = |cx: &mut VisualTestContext| {
            pane.read_with(cx, |pane, _| {
                (
                    pane.tab_count(),
                    pane.active_index(),
                    pane.is_active_pinned(),
                )
            })
        };
        assert_eq!(
            state(cx),
            (2, Some(0), true),
            "pinning moves the tab to the front"
        );
        cx.dispatch_action(CloseTab);
        assert_eq!(
            state(cx),
            (2, Some(0), true),
            "Close does nothing to a pinned tab"
        );
        cx.dispatch_action(PinTab);
        cx.dispatch_action(CloseTab);
        assert_eq!(state(cx).0, 1, "once unpinned it closes");
    }
}
