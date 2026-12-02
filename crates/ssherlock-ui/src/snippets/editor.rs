//! [`SnippetEditor`]: the form for one snippet (SNIP-01…03): its name, package, script,
//! description and tags. It saves through the [`HostsModel`] and says what the script will ask
//! for as it's typed.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Subscription,
    Window, div,
};
use ssherlock_core::hosts::Tag;
use ssherlock_core::snippets::{Snippet, SnippetError, SnippetPackage, Template};
use ssherlock_core::{Id, Timestamp};

use super::actions::{CancelSnippetEditor, SaveSnippetEditor};
use super::item::variables_text;
use crate::components::{
    Button, Form, FormField, FormSection, Picker, PickerEvent, PickerItem, TextInput,
    TextInputEvent, sheet,
};
use crate::hosts::HostsModel;
use crate::ssh::status::capitalise;
use crate::theme::ActiveTheme as _;

/// What the form is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetEditorMode {
    /// A new snippet in `package`, its script starting as `script` (empty, or text the user
    /// chose to save).
    New {
        /// The package it goes in.
        package: Option<Id<SnippetPackage>>,
        /// The script to start from.
        script: String,
    },
    /// Changing a saved snippet.
    Edit(Snippet),
}

/// What the form tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnippetEditorEvent {
    /// Closed: with the id of the snippet saved, or `None` if cancelled.
    Done(Option<Id<Snippet>>),
}

/// The fields that can show an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnippetField {
    /// The name.
    Label,
    /// The package.
    Package,
    /// The script.
    Script,
    /// The description.
    Description,
    /// The tags.
    Tags,
}

/// How the script field explains variables while the script has none.
const VARIABLES_HINT: &str = "{{name}} asks for a value when the snippet runs; {{name:default}} \
                              starts from a default; {{secret:name}} is typed hidden";

/// The form for one snippet, new or existing.
pub struct SnippetEditor {
    model: Entity<HostsModel>,
    /// The snippet being edited; a new one is a placeholder until saved.
    snippet: Snippet,
    is_new: bool,
    label: Entity<TextInput>,
    script: Entity<TextInput>,
    description: Entity<TextInput>,
    tags: Entity<TextInput>,
    package: Option<Id<SnippetPackage>>,
    /// Packages created from the package picker, until the model has reloaded with them.
    created: Vec<SnippetPackage>,
    package_focus: FocusHandle,
    picker: Option<(Entity<Picker>, Subscription)>,
    errors: HashMap<SnippetField, SharedString>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SnippetEditorEvent> for SnippetEditor {}

impl Focusable for SnippetEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.picker {
            Some((picker, _)) => picker.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl SnippetEditor {
    /// The form for `mode`, with the name focused.
    pub fn new(
        model: Entity<HostsModel>,
        mode: SnippetEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (snippet, is_new) = match mode {
            SnippetEditorMode::New { package, script } => {
                let mut snippet = Snippet::new("", script, Timestamp::now());
                snippet.package = package;
                (snippet, true)
            }
            SnippetEditorMode::Edit(snippet) => (snippet, false),
        };
        let label = cx.new(|cx| {
            TextInput::field(snippet.label.clone(), cx).placeholder("e.g. Restart nginx")
        });
        let script = cx.new(|cx| {
            TextInput::field(snippet.script.clone(), cx)
                .multiline()
                .placeholder("e.g. sudo systemctl restart {{unit:nginx}}")
        });
        let description = cx.new(|cx| {
            TextInput::field(snippet.description.clone(), cx)
                .multiline()
                .placeholder("Optional")
        });
        let tags = cx.new(|cx| {
            TextInput::field(Tag::format_list(&snippet.tags), cx).placeholder("e.g. web, ops")
        });
        // The variables hint follows the script as it's typed.
        let subscriptions = vec![cx.subscribe(&script, |_, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Changed(_) = event {
                cx.notify();
            }
        })];
        label.focus_handle(cx).focus(window);
        Self {
            model,
            package: snippet.package,
            snippet,
            is_new,
            label,
            script,
            description,
            tags,
            created: Vec::new(),
            package_focus: cx.focus_handle().tab_stop(true),
            picker: None,
            errors: HashMap::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The error shown for `field`, if any.
    pub fn error(&self, field: SnippetField) -> Option<&str> {
        self.errors.get(&field).map(SharedString::as_ref)
    }

    fn fail(&mut self, field: SnippetField, message: &str) {
        self.errors
            .entry(field)
            .or_insert_with(|| capitalise(message).into());
    }

    fn save(&mut self, _: &SaveSnippetEditor, _: &mut Window, cx: &mut Context<Self>) {
        self.errors.clear();
        let tags = match Tag::parse_list(self.tags.read(cx).text()) {
            Ok(tags) => tags,
            Err(error) => {
                self.fail(SnippetField::Tags, &error.to_string());
                cx.notify();
                return;
            }
        };
        let snippet = Snippet {
            label: self.label.read(cx).text().trim().to_owned(),
            script: self.script.read(cx).text().to_owned(),
            description: self.description.read(cx).text().trim().to_owned(),
            tags,
            package: self.package,
            updated_at: Timestamp::now(),
            ..self.snippet.clone()
        };
        if let Err(error) = snippet.validate() {
            let field = match error {
                SnippetError::LabelEmpty
                | SnippetError::LabelTooLong
                | SnippetError::LabelControl => SnippetField::Label,
                SnippetError::ScriptEmpty
                | SnippetError::ScriptTooLong
                | SnippetError::ScriptNul => SnippetField::Script,
                SnippetError::DescriptionTooLong => SnippetField::Description,
            };
            self.fail(field, &error.to_string());
            cx.notify();
            return;
        }
        let id = snippet.id;
        self.model
            .update(cx, |model, cx| model.save_snippet(snippet, cx));
        cx.emit(SnippetEditorEvent::Done(Some(id)));
    }

    #[allow(clippy::unused_self, reason = "gpui action listeners take `&mut self`")]
    fn cancel(&mut self, _: &CancelSnippetEditor, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SnippetEditorEvent::Done(None));
    }

    // ── package picker ─────────────────────────────────────────────────────────────────

    /// The packages to choose from, by name: the saved ones and any created here that the model
    /// hasn't loaded yet.
    fn known_packages(&self, cx: &App) -> Vec<SnippetPackage> {
        let mut packages = self.model.read(cx).snippet_packages().to_vec();
        for package in &self.created {
            if !packages.iter().any(|p| p.id == package.id) {
                packages.push(package.clone());
            }
        }
        packages.sort_by_cached_key(|p| p.title().to_lowercase());
        packages
    }

    fn package_label(&self, cx: &App) -> String {
        self.package
            .and_then(|id| {
                self.known_packages(cx)
                    .into_iter()
                    .find(|p| p.id == id)
                    .map(|p| p.title().to_owned())
            })
            .unwrap_or_else(|| "No package".to_owned())
    }

    fn open_package_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choices: Vec<Option<Id<SnippetPackage>>> = std::iter::once(None)
            .chain(self.known_packages(cx).iter().map(|p| Some(p.id)))
            .collect();
        let items = std::iter::once(PickerItem::new("No package"))
            .chain(
                self.known_packages(cx)
                    .iter()
                    .map(|p| PickerItem::new(p.title().to_owned())),
            )
            .collect();
        let current = choices.iter().position(|c| *c == self.package).unwrap_or(0);
        let picker = cx.new(|cx| {
            Picker::new("Package, or a new package's name", items, window, cx)
                .with_selected(current)
                .creating("package")
        });
        let subscription = cx.subscribe_in(&picker, window, move |editor, _, event, window, cx| {
            match event {
                PickerEvent::Picked(index) => {
                    if let Some(choice) = choices.get(*index) {
                        editor.package = *choice;
                        editor.errors.remove(&SnippetField::Package);
                    }
                }
                PickerEvent::Create(name) => editor.create_package(name, cx),
                PickerEvent::Dismissed => {}
            }
            editor.picker = None;
            editor.package_focus.focus(window);
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    /// Creates a package called `name` and chooses it. It's saved straight away, so the snippet
    /// can be saved into it even if the form is then cancelled.
    fn create_package(&mut self, name: &str, cx: &mut Context<Self>) {
        let package = SnippetPackage::new(name.trim(), Timestamp::now());
        if let Err(error) = package.validate() {
            self.fail(SnippetField::Package, &error.to_string());
            return;
        }
        self.package = Some(package.id);
        self.created.push(package.clone());
        self.model
            .update(cx, |model, cx| model.save_snippet_package(package, cx));
    }
}

impl Render for SnippetEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let error = |field: SnippetField| self.errors.get(&field).cloned();
        let title = if self.is_new {
            "New snippet".to_owned()
        } else {
            format!("Edit {}", self.snippet.title())
        };
        let script_hint = variables_text(&Template::parse(self.script.read(cx).text()))
            .unwrap_or_else(|| VARIABLES_HINT.to_owned());
        let package_button = Button::new("snippet-package", self.package_label(cx))
            .dropdown()
            .focus_handle(&self.package_focus)
            .on_click(cx.listener(|editor, _, window, cx| {
                editor.open_package_picker(window, cx);
            }));
        let form = Form::new()
            .child(
                FormSection::new("Snippet")
                    .child(
                        FormField::new("Name", self.label.clone())
                            .error(error(SnippetField::Label)),
                    )
                    .child(
                        FormField::new("Package", package_button)
                            .error(error(SnippetField::Package)),
                    )
                    .child(
                        FormField::new("Script", self.script.clone())
                            .hint(script_hint)
                            .error(error(SnippetField::Script)),
                    ),
            )
            .child(
                FormSection::new("Finding it")
                    .child(
                        FormField::new("Description", self.description.clone())
                            .error(error(SnippetField::Description)),
                    )
                    .child(
                        FormField::new("Tags", self.tags.clone())
                            .hint("Separated by commas or spaces")
                            .error(error(SnippetField::Tags)),
                    ),
            );
        sheet(
            &theme,
            title,
            "Save",
            div().child(form).into_any_element(),
            cx.listener(|editor, _, window, cx| editor.cancel(&CancelSnippetEditor, window, cx)),
            cx.listener(|editor, _, window, cx| editor.save(&SaveSnippetEditor, window, cx)),
        )
        .key_context("SnippetEditor")
        .track_focus(&self.focus_handle)
        .on_action(cx.listener(Self::save))
        .on_action(cx.listener(Self::cancel))
        .when_some(self.picker.as_ref(), |d, (picker, _)| {
            d.child(picker.clone())
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};
    use pretty_assertions::assert_eq;
    use ssherlock_store::Store;

    use super::*;

    fn model(cx: &mut TestAppContext) -> Entity<HostsModel> {
        cx.update(|cx| {
            crate::keymap::init(cx);
            crate::notify::init(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let model = cx.update(|cx| HostsModel::install(store, cx));
        cx.run_until_parked();
        model
    }

    fn open<'a>(
        model: &Entity<HostsModel>,
        mode: SnippetEditorMode,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<SnippetEditor>,
        Rc<RefCell<Vec<SnippetEditorEvent>>>,
        &'a mut VisualTestContext,
    ) {
        let model = model.clone();
        let (editor, cx) =
            cx.add_window_view(move |window, cx| SnippetEditor::new(model, mode, window, cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        cx.update(|_, cx| {
            cx.subscribe(&editor, move |_, event: &SnippetEditorEvent, _| {
                sink.borrow_mut().push(*event);
            })
            .detach();
        });
        (editor, events, cx)
    }

    #[gpui::test]
    fn a_new_snippet_is_saved_from_the_keyboard(cx: &mut TestAppContext) {
        let model = model(cx);
        let (editor, events, cx) = open(
            &model,
            SnippetEditorMode::New {
                package: None,
                script: String::new(),
            },
            cx,
        );
        // Saving with nothing typed names the two missing fields one at a time.
        cx.simulate_keystrokes("enter");
        assert_eq!(
            editor.read_with(cx, |e, _| e.error(SnippetField::Label).map(str::to_owned)),
            Some("The snippet needs a name".to_owned())
        );
        cx.simulate_input("Restart");
        cx.simulate_keystrokes("tab tab");
        cx.simulate_input("systemctl restart {{unit:nginx}}");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("echo done");
        editor.read_with(cx, |e, cx| {
            assert_eq!(
                e.script.read(cx).text(),
                "systemctl restart {{unit:nginx}}\necho done",
                "Enter starts a new line in the script"
            );
        });
        cx.simulate_keystrokes("tab");
        cx.simulate_input("Restarts it");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("web, OPS");
        cx.simulate_keystrokes("secondary-enter");
        cx.run_until_parked();

        let saved = model
            .read_with(cx, |m, _| m.snippets().first().cloned())
            .unwrap();
        assert_eq!(*events.borrow(), [SnippetEditorEvent::Done(Some(saved.id))]);
        assert_eq!(
            (saved.label.as_str(), saved.script.as_str()),
            ("Restart", "systemctl restart {{unit:nginx}}\necho done")
        );
        assert_eq!(saved.description, "Restarts it");
        assert_eq!(Tag::format_list(&saved.tags), "ops, web");
    }

    #[gpui::test]
    fn a_package_made_in_the_picker_is_saved_and_chosen(cx: &mut TestAppContext) {
        let model = model(cx);
        let snippet = Snippet::new("Ps", "docker ps", Timestamp::UNIX_EPOCH);
        model.update(cx, |m, cx| m.save_snippet(snippet.clone(), cx));
        cx.run_until_parked();
        let (editor, events, cx) = open(&model, SnippetEditorMode::Edit(snippet.clone()), cx);
        editor.update_in(cx, SnippetEditor::open_package_picker);
        cx.simulate_input("Docker");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(editor.read_with(cx, SnippetEditor::package_label), "Docker");
        // Bad tags are refused before anything is saved.
        editor.update_in(cx, |e, window, cx| {
            e.tags.update(cx, |t, cx| t.set_text("b@d", cx));
            e.save(&SaveSnippetEditor, window, cx);
        });
        assert!(editor.read_with(cx, |e, _| e.error(SnippetField::Tags).is_some()));
        editor.update_in(cx, |e, window, cx| {
            e.tags.update(cx, |t, cx| t.set_text("", cx));
            e.save(&SaveSnippetEditor, window, cx);
        });
        cx.run_until_parked();
        let package = model.read_with(cx, |m, _| m.snippet_packages().first().cloned());
        let saved = model
            .read_with(cx, |m, _| m.snippet(snippet.id).cloned())
            .unwrap();
        assert_eq!(saved.package, package.map(|p| p.id));
        assert!(saved.package.is_some());
        assert_eq!(
            *events.borrow(),
            [SnippetEditorEvent::Done(Some(snippet.id))]
        );
    }
}
