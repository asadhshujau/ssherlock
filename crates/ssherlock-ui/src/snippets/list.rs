//! [`SnippetList`]: the Snippets page (SNIP-01, SNIP-02). Every snippet, grouped by package,
//! with a search field, the details of the one under the cursor, and the ways to add, change
//! and remove snippets and packages.
//!
//! It holds view state only. Snippets come from the shared [`HostsModel`], and every change
//! goes back through it. Its dialogs are drawn by the hosts page over the whole page; see
//! [`SnippetList::overlay`].

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use ssherlock_core::snippets::{Snippet, SnippetPackage};
use ssherlock_core::{Id, Timestamp};

use super::actions::{DeleteSnippet, DuplicateSnippet, EditSnippet, NewPackage, NewSnippet};
use super::editor::{SnippetEditor, SnippetEditorEvent, SnippetEditorMode};
use super::item::{self, Row, SnippetButtons};
use crate::components::{
    Button, ButtonStyle, InputKind, Modal, ModalEvent, TextInput, TextInputEvent,
};
use crate::hosts::HostsModel;
use crate::hosts::actions::{
    ClearSearch, FocusList, FocusSearch, SelectFirst, SelectLast, SelectNext, SelectPrevious,
};
use crate::notify;
use crate::terminal::mono_family;
use crate::theme::{ActiveTheme as _, Theme};

/// A dialog open over the page.
enum Dialog {
    Editor(Entity<SnippetEditor>),
    /// Naming a new package (`None`) or renaming one.
    Package {
        modal: Entity<Modal>,
        input: Entity<TextInput>,
        package: Option<Id<SnippetPackage>>,
    },
    Delete(Entity<Modal>),
}

/// The Snippets page.
pub struct SnippetList {
    model: Entity<HostsModel>,
    search: Entity<TextInput>,
    cursor: Option<Row>,
    dialog: Option<(Dialog, Vec<Subscription>)>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SnippetList {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.dialog {
            Some((Dialog::Editor(editor), _)) => editor.focus_handle(cx),
            Some((Dialog::Package { input, .. }, _)) => input.focus_handle(cx),
            Some((Dialog::Delete(modal), _)) => modal.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl SnippetList {
    /// The page over `model`.
    pub fn new(model: Entity<HostsModel>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::field("", cx).placeholder("Search snippets"));
        let subscriptions = vec![
            cx.observe(&model, |list, _, cx| list.keep_cursor(cx)),
            cx.subscribe(&search, |list, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Changed(_) = event {
                    list.keep_cursor(cx);
                }
            }),
        ];
        let mut list = Self {
            model,
            search,
            cursor: None,
            dialog: None,
            focus_handle: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        list.keep_cursor(cx);
        list
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> Option<Row> {
        self.cursor
    }

    /// The rows in the order shown.
    pub fn rows(&self, cx: &App) -> Vec<Row> {
        let model = self.model.read(cx);
        item::rows(
            model.snippets(),
            model.snippet_packages(),
            self.search.read(cx).text(),
        )
    }

    /// The dialog over the page, for the hosts page to draw above everything.
    pub fn overlay(&self) -> Option<AnyElement> {
        self.dialog.as_ref().map(|(dialog, _)| match dialog {
            Dialog::Editor(editor) => editor.clone().into_any_element(),
            Dialog::Package { modal, .. } | Dialog::Delete(modal) => {
                modal.clone().into_any_element()
            }
        })
    }

    /// The snippet form, if it's open; for tests.
    pub fn editor(&self) -> Option<&Entity<SnippetEditor>> {
        match &self.dialog {
            Some((Dialog::Editor(editor), _)) => Some(editor),
            _ => None,
        }
    }

    /// Keeps the cursor on a row that's still shown.
    fn keep_cursor(&mut self, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if self.cursor.is_none_or(|c| !rows.contains(&c)) {
            self.cursor = rows.first().copied();
        }
        cx.notify();
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        self.focus_handle.focus(window);
        cx.notify();
    }

    fn cursor_snippet(&self, cx: &App) -> Option<Snippet> {
        match self.cursor? {
            Row::Snippet(id) => self.model.read(cx).snippet(id).cloned(),
            Row::Package(_) => None,
        }
    }

    fn cursor_package(&self, cx: &App) -> Option<SnippetPackage> {
        match self.cursor? {
            Row::Package(id) => self.model.read(cx).snippet_package(id).cloned(),
            Row::Snippet(_) => None,
        }
    }

    // ── cursor ─────────────────────────────────────────────────────────────────────────

    fn move_to(&mut self, position: usize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if let Some(row) = rows.get(position.min(rows.len().saturating_sub(1))) {
            self.cursor = Some(*row);
            self.scroll.scroll_to_item(position);
        }
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        let at = self
            .cursor
            .and_then(|c| rows.iter().position(|r| *r == c))
            .unwrap_or(0);
        self.move_to(at.saturating_add_signed(delta), cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step(1, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(usize::MAX, cx);
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search.focus_handle(cx).focus(window);
    }

    fn clear_search(&mut self, _: &ClearSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_text("", cx));
        self.focus_handle.focus(window);
    }

    fn focus_list(&mut self, _: &FocusList, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
        cx.notify();
    }

    // ── snippets ───────────────────────────────────────────────────────────────────────

    fn open_editor(
        &mut self,
        mode: SnippetEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.model.clone();
        let editor = cx.new(|cx| SnippetEditor::new(model, mode, window, cx));
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |list, _, event: &SnippetEditorEvent, window, cx| {
                let SnippetEditorEvent::Done(saved) = event;
                if let Some(id) = saved {
                    list.cursor = Some(Row::Snippet(*id));
                }
                list.close_dialog(window, cx);
            },
        );
        self.dialog = Some((Dialog::Editor(editor), vec![subscription]));
        cx.notify();
    }

    /// The package new snippets go in: the one under the cursor, or the cursor snippet's.
    fn cursor_package_id(&self, cx: &App) -> Option<Id<SnippetPackage>> {
        match self.cursor? {
            Row::Package(id) => Some(id),
            Row::Snippet(id) => self.model.read(cx).snippet(id).and_then(|s| s.package),
        }
    }

    fn new_snippet(&mut self, _: &NewSnippet, window: &mut Window, cx: &mut Context<Self>) {
        let package = self.cursor_package_id(cx);
        self.open_editor(
            SnippetEditorMode::New {
                package,
                script: String::new(),
            },
            window,
            cx,
        );
    }

    fn edit(&mut self, _: &EditSnippet, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(snippet) = self.cursor_snippet(cx) {
            self.open_editor(SnippetEditorMode::Edit(snippet), window, cx);
        } else if let Some(package) = self.cursor_package(cx) {
            self.ask_package_name(Some(&package), window, cx);
        }
    }

    fn duplicate(&mut self, _: &DuplicateSnippet, _: &mut Window, cx: &mut Context<Self>) {
        let Some(snippet) = self.cursor_snippet(cx) else {
            return;
        };
        let copy = snippet.duplicate(Timestamp::now());
        self.cursor = Some(Row::Snippet(copy.id));
        self.model
            .update(cx, |model, cx| model.save_snippet(copy, cx));
    }

    fn delete(&mut self, _: &DeleteSnippet, window: &mut Window, cx: &mut Context<Self>) {
        let (title, message, confirm, is_danger, row) =
            if let Some(snippet) = self.cursor_snippet(cx) {
                (
                    format!("Delete {}?", snippet.title()),
                    "This can't be undone.".to_owned(),
                    "Delete",
                    true,
                    Row::Snippet(snippet.id),
                )
            } else if let Some(package) = self.cursor_package(cx) {
                let count = self
                    .model
                    .read(cx)
                    .snippets()
                    .iter()
                    .filter(|s| s.package == Some(package.id))
                    .count();
                let message = match count {
                    0 => "It has no snippets.".to_owned(),
                    1 => "Its snippet stays, outside any package.".to_owned(),
                    n => format!("Its {n} snippets stay, outside any package."),
                };
                (
                    format!("Delete the package {}?", package.title()),
                    message,
                    "Delete package",
                    false,
                    Row::Package(package.id),
                )
            } else {
                return;
            };
        let modal = cx.new(|cx| {
            let modal = Modal::new(title, message, confirm, window, cx);
            if is_danger { modal.danger() } else { modal }
        });
        let subscription = cx.subscribe_in(
            &modal,
            window,
            move |list, _, event: &ModalEvent, window, cx| {
                list.close_dialog(window, cx);
                if *event != ModalEvent::Confirmed {
                    return;
                }
                list.model.update(cx, |model, cx| match row {
                    Row::Snippet(id) => model.delete_snippet(id, cx),
                    Row::Package(id) => model.delete_snippet_package(id, cx),
                });
            },
        );
        self.dialog = Some((Dialog::Delete(modal), vec![subscription]));
        cx.notify();
    }

    // ── packages ───────────────────────────────────────────────────────────────────────

    fn new_package(&mut self, _: &NewPackage, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_package_name(None, window, cx);
    }

    /// Asks for a new package's name, or a new name for `package`.
    fn ask_package_name(
        &mut self,
        package: Option<&SnippetPackage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = package.map_or_else(String::new, |p| p.title().to_owned());
        let input = cx.new(|cx| TextInput::new(current, InputKind::Persistent, window, cx));
        let field = input.clone();
        let (title, confirm) = match package {
            Some(p) => (format!("Rename {}", p.title()), "Rename"),
            None => ("New package".to_owned(), "Create"),
        };
        let modal = cx.new(|cx| {
            Modal::new(
                title,
                "Snippets in a package are listed under its name.",
                confirm,
                window,
                cx,
            )
            .detail(move |_, _| field.clone().into_any_element())
        });
        input.focus_handle(cx).focus(window);
        let id = package.map(|p| p.id);
        let subscriptions = vec![
            cx.subscribe_in(
                &modal,
                window,
                move |list, _, event: &ModalEvent, window, cx| {
                    list.package_named(*event == ModalEvent::Confirmed, window, cx);
                },
            ),
            cx.subscribe_in(
                &input,
                window,
                move |list, _, event: &TextInputEvent, window, cx| match event {
                    TextInputEvent::Changed(_) => {}
                    TextInputEvent::Confirmed(_) => list.package_named(true, window, cx),
                    TextInputEvent::Cancelled => list.package_named(false, window, cx),
                },
            ),
        ];
        self.dialog = Some((
            Dialog::Package {
                modal,
                input,
                package: id,
            },
            subscriptions,
        ));
        cx.notify();
    }

    /// The package name dialog closed; saves the package if it was confirmed with a valid name.
    fn package_named(&mut self, is_confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((Dialog::Package { input, package, .. }, _)) = &self.dialog else {
            return;
        };
        let name = input.read(cx).text().trim().to_owned();
        let existing = package.and_then(|id| self.model.read(cx).snippet_package(id).cloned());
        if !is_confirmed {
            self.close_dialog(window, cx);
            return;
        }
        let now = Timestamp::now();
        let package = match existing {
            Some(existing) => SnippetPackage {
                name,
                updated_at: now,
                ..existing
            },
            None => SnippetPackage::new(name, now),
        };
        if let Err(error) = package.validate() {
            // The dialog stays open so the name can be fixed.
            notify::info(crate::ssh::status::capitalise(&error.to_string()), cx);
            return;
        }
        self.cursor = Some(Row::Package(package.id));
        self.model
            .update(cx, |model, cx| model.save_snippet_package(package, cx));
        self.close_dialog(window, cx);
    }
}

impl Render for SnippetList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let now = Timestamp::now();
        let mono = mono_family(&theme, window, cx);
        let is_focused = self.focus_handle.contains_focused(window, cx);
        let rows = self.rows(cx);
        let model = self.model.read(cx);
        let snippet_count = model.snippets().len();
        let is_searching = !self.search.read(cx).text().trim().is_empty();

        let toolbar = div()
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(theme.spacing.md)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Snippets"))
                    .child(
                        div()
                            .text_size(theme.text.small_size)
                            .text_color(theme.colors.text_muted)
                            .child(snippet_count.to_string()),
                    ),
            )
            .child(
                div()
                    .key_context("SnippetSearch")
                    .flex_1()
                    .max_w(theme.metrics.search_field_width)
                    .child(self.search.clone()),
            )
            .child(div().flex_1())
            .child(
                Button::new("new-snippet", "New snippet")
                    .style(ButtonStyle::Primary)
                    .on_click(cx.listener(|list, _, window, cx| {
                        list.new_snippet(&NewSnippet, window, cx);
                    })),
            )
            .child(Button::new("new-package", "New package").on_click(
                cx.listener(|list, _, window, cx| list.new_package(&NewPackage, window, cx)),
            ));

        let row_elements = rows.iter().enumerate().filter_map(|(index, row)| {
            let is_cursor = self.cursor == Some(*row);
            let element = match row {
                Row::Package(id) => {
                    let package = model.snippet_package(*id)?;
                    let count = model
                        .snippets()
                        .iter()
                        .filter(|s| s.package == Some(*id))
                        .count();
                    item::package_row(index, package, count, is_cursor, is_focused, &theme)
                }
                Row::Snippet(id) => {
                    let snippet = model.snippet(*id)?;
                    item::snippet_row(index, snippet, is_cursor, is_focused, &mono, &theme)
                }
            };
            let row = *row;
            Some(
                element.on_click(cx.listener(move |list, event: &ClickEvent, window, cx| {
                    list.cursor = Some(row);
                    list.focus_handle.focus(window);
                    if event.click_count() == 2 {
                        list.edit(&EditSnippet, window, cx);
                    }
                    cx.notify();
                })),
            )
        });

        let list = div()
            .id("snippet-list")
            .key_context("SnippetList")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::new_snippet))
            .on_action(cx.listener(Self::new_package))
            .on_action(cx.listener(Self::edit))
            .on_action(cx.listener(Self::duplicate))
            .on_action(cx.listener(Self::delete))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .gap(theme.spacing.xs)
            .when(rows.is_empty(), |d| {
                d.child(empty_state(&theme, is_searching))
            })
            .children(row_elements);

        let panel = self.cursor_snippet(cx).map(|snippet| {
            let package = snippet
                .package
                .and_then(|id| self.model.read(cx).snippet_package(id).cloned());
            item::snippet_panel(
                &snippet,
                package.as_ref(),
                &theme,
                &mono,
                now,
                SnippetButtons {
                    on_edit: cx.listener(|list, _, window, cx| list.edit(&EditSnippet, window, cx)),
                    on_duplicate: cx.listener(|list, _, window, cx| {
                        list.duplicate(&DuplicateSnippet, window, cx);
                    }),
                    on_delete: cx.listener(|list, _, window, cx| {
                        list.delete(&DeleteSnippet, window, cx);
                    }),
                },
            )
        });

        div()
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::clear_search))
            .on_action(cx.listener(Self::focus_list))
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(theme.spacing.lg)
                    .p(theme.spacing.xl)
                    .child(toolbar)
                    .child(list),
            )
            .children(panel)
    }
}

fn empty_state(theme: &Theme, is_searching: bool) -> impl IntoElement {
    let (title, text) = if is_searching {
        ("No snippets match.", "Try fewer letters, or a tag.")
    } else {
        (
            "No snippets yet.",
            "Save commands you run often, then run them in a terminal or on many hosts at once. \
             A script can ask for values each time, e.g. {{branch:main}}.",
        )
    };
    div()
        .flex()
        .flex_col()
        .gap(theme.spacing.sm)
        .py(theme.spacing.xl)
        .text_color(theme.colors.text_muted)
        .child(div().text_color(theme.colors.text).child(title))
        .child(text)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};
    use pretty_assertions::assert_eq;
    use ssherlock_store::{Repository as _, Store};

    use super::*;

    /// The page over a database holding `snippets` and `packages`, focused. It's shown inside
    /// the hosts page, which draws its dialogs.
    fn page<'a>(
        snippets: &[Snippet],
        packages: &[SnippetPackage],
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<SnippetList>,
        Entity<HostsModel>,
        &'a mut VisualTestContext,
    ) {
        cx.update(|cx| {
            crate::keymap::init(cx);
            crate::notify::init(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.upsert_all(packages).unwrap();
        store.upsert_all(snippets).unwrap();
        let model = cx.update(|cx| HostsModel::install(store, cx));
        cx.run_until_parked();
        let hosts_model = model.clone();
        let (hosts, cx) = cx.add_window_view(move |window, cx| {
            let mut hosts = crate::hosts::HostList::new(hosts_model, window, cx);
            hosts.show(crate::hosts::nav::Section::Snippets, cx);
            hosts
        });
        let page = hosts.read_with(cx, |h, _| h.snippets.clone());
        cx.update(|window, cx| page.focus_handle(cx).focus(window));
        cx.run_until_parked();
        (page, model, cx)
    }

    #[gpui::test]
    fn the_cursor_walks_packages_and_snippets(cx: &mut TestAppContext) {
        let docker = SnippetPackage::new("Docker", Timestamp::UNIX_EPOCH);
        let mut ps = Snippet::new("Ps", "docker ps", Timestamp::UNIX_EPOCH);
        ps.package = Some(docker.id);
        let uptime = Snippet::new("Uptime", "uptime", Timestamp::UNIX_EPOCH);
        let (page, _, cx) = page(
            &[ps.clone(), uptime.clone()],
            std::slice::from_ref(&docker),
            cx,
        );
        let cursor = |cx: &mut VisualTestContext| page.read_with(cx, |p, _| p.cursor());
        assert_eq!(cursor(cx), Some(Row::Snippet(uptime.id)));
        cx.simulate_keystrokes("down");
        assert_eq!(cursor(cx), Some(Row::Package(docker.id)));
        cx.simulate_keystrokes("down down");
        assert_eq!(cursor(cx), Some(Row::Snippet(ps.id)), "the last row stays");
        cx.simulate_keystrokes("home");
        assert_eq!(cursor(cx), Some(Row::Snippet(uptime.id)));
        cx.simulate_keystrokes("end");
        assert_eq!(cursor(cx), Some(Row::Snippet(ps.id)));

        // Searching narrows the rows, and the cursor follows.
        cx.simulate_keystrokes("/");
        cx.simulate_input("upt");
        assert_eq!(
            page.read_with(cx, SnippetList::rows),
            [Row::Snippet(uptime.id)]
        );
        assert_eq!(cursor(cx), Some(Row::Snippet(uptime.id)));
        cx.simulate_keystrokes("escape");
        assert_eq!(page.read_with(cx, |p, cx| p.rows(cx).len()), 3);
    }

    #[gpui::test]
    fn snippets_are_added_duplicated_and_deleted(cx: &mut TestAppContext) {
        let docker = SnippetPackage::new("Docker", Timestamp::UNIX_EPOCH);
        let (page, model, cx) = page(&[], std::slice::from_ref(&docker), cx);
        assert_eq!(
            page.read_with(cx, |p, _| p.cursor()),
            Some(Row::Package(docker.id))
        );

        // A new snippet goes in the package under the cursor.
        cx.simulate_keystrokes("n");
        assert!(page.read_with(cx, |p, _| p.editor().is_some()));
        cx.simulate_input("Ps");
        cx.simulate_keystrokes("tab tab");
        cx.simulate_input("docker ps");
        cx.simulate_keystrokes("secondary-enter");
        cx.run_until_parked();
        let saved = model
            .read_with(cx, |m, _| m.snippets().first().cloned())
            .unwrap();
        assert_eq!(saved.package, Some(docker.id));
        assert_eq!(
            page.read_with(cx, |p, _| p.cursor()),
            Some(Row::Snippet(saved.id))
        );

        cx.simulate_keystrokes("secondary-d");
        cx.run_until_parked();
        let titles = |cx: &mut VisualTestContext| {
            let mut titles: Vec<String> = model.read_with(cx, |m, _| {
                m.snippets().iter().map(|s| s.title().to_owned()).collect()
            });
            titles.sort();
            titles
        };
        assert_eq!(titles(cx), ["Ps", "Ps (copy)"]);

        // Deleting a snippet takes a deliberate click on the red button.
        cx.simulate_keystrokes("delete");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(titles(cx).len(), 2, "Enter doesn't confirm a delete");
        cx.simulate_keystrokes("escape");
        assert!(page.read_with(cx, |p, _| p.dialog.is_none()));
    }

    #[gpui::test]
    fn packages_are_created_renamed_and_deleted_keeping_their_snippets(cx: &mut TestAppContext) {
        let (page, model, cx) = page(&[], &[], cx);
        cx.simulate_keystrokes("shift-n");
        cx.simulate_input("Deploys");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let package = model
            .read_with(cx, |m, _| m.snippet_packages().first().cloned())
            .expect("the package");
        assert_eq!(package.name, "Deploys");
        assert_eq!(
            page.read_with(cx, |p, _| p.cursor()),
            Some(Row::Package(package.id))
        );

        // Editing a package renames it.
        cx.simulate_keystrokes("e");
        cx.simulate_input("Releases");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            model.read_with(cx, |m, _| m
                .snippet_package(package.id)
                .map(|p| p.name.clone())),
            Some("Releases".to_owned())
        );

        let mut ship = Snippet::new("Ship", "make ship", Timestamp::UNIX_EPOCH);
        ship.package = Some(package.id);
        model.update(cx, |m, cx| m.save_snippet(ship.clone(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("home delete enter");
        cx.run_until_parked();
        model.read_with(cx, |m, _| {
            assert_eq!(m.snippet_packages().len(), 0);
            assert_eq!(m.snippet(ship.id).and_then(|s| s.package), None);
        });
    }
}
