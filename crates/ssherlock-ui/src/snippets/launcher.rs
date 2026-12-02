//! [`SnippetLauncher`]: choosing a snippet to run and filling in its variables (SNIP-03,
//! SNIP-07). A searchable list of every snippet, then, if the chosen one has variables, the
//! form for them. Whoever opened it runs the filled-in script: in a terminal, or on hosts.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, Render, SharedString, Subscription, Window,
};
use ssherlock_core::snippets::{Snippet, SnippetPackage};
use ssherlock_core::{Id, SecretString};

use super::item::{script_preview, sorted};
use super::variables::{VariablesEvent, VariablesForm};
use crate::components::{Picker, PickerEvent, PickerItem};
use crate::hosts::HostsModel;

/// How long a script preview in the list may be, in characters.
const PREVIEW_LEN: usize = 40;

/// What the launcher tells its owner. It's done after either.
#[derive(Clone, Debug)]
pub enum SnippetLauncherEvent {
    /// Run this snippet's script, filled in.
    Run {
        /// The snippet chosen.
        snippet: Id<Snippet>,
        /// Its title, for messages.
        title: SharedString,
        /// The script with its variables filled in.
        script: SecretString,
    },
    /// Closed without running anything.
    Dismissed,
}

/// Where the launcher is.
enum Stage {
    /// Choosing a snippet; the ids are in the picker's order.
    Picking(Entity<Picker>, Vec<Id<Snippet>>),
    /// Filling in the chosen snippet's variables.
    Filling(Entity<VariablesForm>),
}

/// The snippet list, then the variables form.
pub struct SnippetLauncher {
    model: Entity<HostsModel>,
    stage: Stage,
    /// The variables form's confirm button.
    action: SharedString,
    /// Events of the stage showing; replaced with it. Never read, only held.
    subscription: Subscription,
}

impl EventEmitter<SnippetLauncherEvent> for SnippetLauncher {}

impl Focusable for SnippetLauncher {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.stage {
            Stage::Picking(picker, _) => picker.focus_handle(cx),
            Stage::Filling(form) => form.focus_handle(cx),
        }
    }
}

/// The list's line for `snippet`: its title, with its package or the start of its script.
fn item(snippet: &Snippet, packages: &[SnippetPackage]) -> PickerItem {
    let package = snippet
        .package
        .and_then(|id| packages.iter().find(|p| p.id == id));
    let detail = package.map_or_else(
        || {
            let preview = script_preview(&snippet.script);
            if preview.chars().count() > PREVIEW_LEN {
                let start: String = preview.chars().take(PREVIEW_LEN).collect();
                format!("{start}\u{2026}")
            } else {
                preview
            }
        },
        |package| package.title().to_owned(),
    );
    PickerItem::new(snippet.title().to_owned()).detail(detail)
}

impl SnippetLauncher {
    /// A launcher over `model`'s snippets, its list saying `placeholder` ("Run a snippet in
    /// this terminal") and its form's button `action`. Check there are snippets first: with
    /// none, the list only says so.
    pub fn new(
        model: Entity<HostsModel>,
        placeholder: impl Into<SharedString>,
        action: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (items, ids): (Vec<PickerItem>, Vec<Id<Snippet>>) = {
            let model = model.read(cx);
            sorted(model.snippets())
                .into_iter()
                .map(|s| (item(s, model.snippet_packages()), s.id))
                .unzip()
        };
        let placeholder = placeholder.into();
        let picker = cx.new(|cx| Picker::new(placeholder, items, window, cx));
        let subscription = cx.subscribe_in(&picker, window, Self::picked);
        Self {
            model,
            stage: Stage::Picking(picker, ids),
            action: action.into(),
            subscription,
        }
    }

    fn picked(
        &mut self,
        _: &Entity<Picker>,
        event: &PickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Stage::Picking(_, ids) = &self.stage else {
            return;
        };
        let chosen = match event {
            PickerEvent::Picked(index) => ids.get(*index).copied(),
            PickerEvent::Create(_) | PickerEvent::Dismissed => None,
        };
        let Some(snippet) = chosen.and_then(|id| self.model.read(cx).snippet(id).cloned()) else {
            cx.emit(SnippetLauncherEvent::Dismissed);
            return;
        };
        self.choose(&snippet, window, cx);
    }

    /// Runs `snippet` straight away if it asks for nothing, else asks for its values.
    fn choose(&mut self, snippet: &Snippet, window: &mut Window, cx: &mut Context<Self>) {
        let template = snippet.template();
        if template.is_plain() {
            match template.render(&[]) {
                Ok(script) => cx.emit(SnippetLauncherEvent::Run {
                    snippet: snippet.id,
                    title: snippet.title().to_owned().into(),
                    script,
                }),
                // A script without variables always renders; this would be a bug.
                Err(error) => tracing::warn!(%error, "could not fill in the snippet"),
            }
            return;
        }
        let action = self.action.clone();
        let form = cx.new(|cx| VariablesForm::new(snippet, action, window, cx));
        let id = snippet.id;
        let title: SharedString = snippet.title().to_owned().into();
        self.subscription = cx.subscribe(&form, move |_, _, event: &VariablesEvent, cx| {
            let VariablesEvent::Done(script) = event;
            cx.emit(match script {
                Some(script) => SnippetLauncherEvent::Run {
                    snippet: id,
                    title: title.clone(),
                    script: script.clone(),
                },
                None => SnippetLauncherEvent::Dismissed,
            });
        });
        self.stage = Stage::Filling(form);
        cx.notify();
    }

    /// Whether the variables form is showing; for tests.
    pub fn is_filling(&self) -> bool {
        matches!(self.stage, Stage::Filling(_))
    }
}

impl Render for SnippetLauncher {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The stage's own root, so it floats over the launcher's owner as a picker or form
        // drawn there directly would.
        let stage: AnyElement = match &self.stage {
            Stage::Picking(picker, _) => picker.clone().into_any_element(),
            Stage::Filling(form) => form.clone().into_any_element(),
        };
        stage
    }
}
