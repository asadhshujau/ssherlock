//! How snippets are listed and drawn: the order of the Snippets page's rows, worked out without
//! gpui, and the stateless row and details panel.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, Div, FontWeight, InteractiveElement as _, ParentElement as _, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use ssherlock_core::hosts::Tag;
use ssherlock_core::snippets::{Snippet, SnippetPackage, Template};
use ssherlock_core::{Id, Timestamp, fuzzy, time};

use crate::components::{Button, ButtonStyle};
use crate::theme::Theme;

/// One line of the Snippets page: a package's heading, or a snippet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// A package, above its snippets.
    Package(Id<SnippetPackage>),
    /// A snippet.
    Snippet(Id<Snippet>),
}

/// `snippets` by title, ignoring case, then by age.
pub fn sorted(snippets: &[Snippet]) -> Vec<&Snippet> {
    let mut sorted: Vec<&Snippet> = snippets.iter().collect();
    sorted.sort_by(|a, b| {
        a.title()
            .to_lowercase()
            .cmp(&b.title().to_lowercase())
            .then(a.created_at.cmp(&b.created_at))
    });
    sorted
}

/// The text a snippet is found by: its name, package, tags and description.
pub fn search_text(snippet: &Snippet, packages: &[SnippetPackage]) -> String {
    let package = snippet
        .package
        .and_then(|id| packages.iter().find(|p| p.id == id))
        .map_or("", SnippetPackage::title);
    format!(
        "{} {package} {} {}",
        snippet.title(),
        Tag::format_list(&snippet.tags),
        snippet.description
    )
}

/// The page's rows. With no search, snippets outside any package come first, then each package
/// by name with its snippets under it, every list by title. A search lists only the snippets
/// that match it, best first, without headings.
pub fn rows(snippets: &[Snippet], packages: &[SnippetPackage], query: &str) -> Vec<Row> {
    if !query.trim().is_empty() {
        return fuzzy::filter(sorted(snippets), query, |s| search_text(s, packages))
            .into_iter()
            .map(|s| Row::Snippet(s.id))
            .collect();
    }
    let sorted = sorted(snippets);
    let is_known = |id: Id<SnippetPackage>| packages.iter().any(|p| p.id == id);
    let mut rows: Vec<Row> = sorted
        .iter()
        .filter(|s| s.package.is_none_or(|p| !is_known(p)))
        .map(|s| Row::Snippet(s.id))
        .collect();
    let mut packages: Vec<&SnippetPackage> = packages.iter().collect();
    packages.sort_by_cached_key(|p| p.title().to_lowercase());
    for package in packages {
        rows.push(Row::Package(package.id));
        rows.extend(
            sorted
                .iter()
                .filter(|s| s.package == Some(package.id))
                .map(|s| Row::Snippet(s.id)),
        );
    }
    rows
}

/// What a script asks for when it runs, e.g. `Asks for unit (nginx), password (secret)`;
/// `None` for a script with no variables.
pub fn variables_text(template: &Template) -> Option<String> {
    if template.is_plain() {
        return None;
    }
    let names: Vec<String> = template
        .variables()
        .iter()
        .map(|v| match (v.is_secret(), v.default()) {
            (true, _) => format!("{} (secret)", v.name()),
            (false, Some(default)) if !default.is_empty() => format!("{} ({default})", v.name()),
            (false, _) => v.name().to_owned(),
        })
        .collect();
    Some(format!("Asks for {}", names.join(", ")))
}

/// The script's first line that isn't blank, noting how many more lines follow.
pub fn script_preview(script: &str) -> String {
    let mut lines = script.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().map_or("", str::trim);
    match lines.count() {
        0 => first.to_owned(),
        1 => format!("{first}  \u{00b7} 1 more line"),
        more => format!("{first}  \u{00b7} {more} more lines"),
    }
}

/// A package heading.
pub fn package_row(
    index: usize,
    package: &SnippetPackage,
    count: usize,
    is_cursor: bool,
    is_focused: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.colors.control_hover;
    div()
        .id(("snippet-package", index))
        .flex()
        .items_center()
        .gap(theme.spacing.sm)
        .mt(theme.spacing.md)
        .px(theme.spacing.md)
        .py(theme.spacing.sm)
        .rounded(theme.radius.sm)
        .cursor_pointer()
        .text_size(theme.text.small_size)
        .text_color(theme.colors.text_muted)
        .when(is_cursor, |d| d.bg(selected(is_focused, theme)))
        .when(!is_cursor, |d| d.hover(move |s| s.bg(hover)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_weight(FontWeight::SEMIBOLD)
                .child(package.title().to_uppercase()),
        )
        .child(count.to_string())
}

/// A snippet: its name over a preview of its script.
pub fn snippet_row(
    index: usize,
    snippet: &Snippet,
    is_cursor: bool,
    is_focused: bool,
    mono: &SharedString,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.colors.control_hover;
    let tags = (!snippet.tags.is_empty()).then(|| {
        snippet
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ")
    });
    div()
        .id(("snippet", index))
        .flex()
        .items_center()
        .gap(theme.spacing.md)
        .px(theme.spacing.md)
        .py(theme.spacing.sm)
        .rounded(theme.radius.sm)
        .cursor_pointer()
        .when(is_cursor, |d| d.bg(selected(is_focused, theme)))
        .when(!is_cursor, |d| d.hover(move |s| s.bg(hover)))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .child(snippet.title().to_owned()),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(mono.clone())
                        .text_size(theme.text.small_size)
                        .text_color(theme.colors.text_muted)
                        .child(script_preview(&snippet.script)),
                ),
        )
        .when_some(tags, |d, tags| {
            d.child(
                div()
                    .flex_none()
                    .max_w(theme.metrics.card_width)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(theme.text.small_size)
                    .text_color(theme.colors.text_muted)
                    .child(tags),
            )
        })
}

fn selected(is_focused: bool, theme: &Theme) -> gpui::Hsla {
    if is_focused {
        theme.colors.row_selected
    } else {
        theme.colors.control_hover
    }
}

/// Handlers for the details panel's buttons.
pub struct SnippetButtons<E, D, X> {
    /// Edit.
    pub on_edit: E,
    /// Duplicate.
    pub on_duplicate: D,
    /// Delete.
    pub on_delete: X,
}

/// The details of `snippet`: its script in full, what it asks for, its package, tags and
/// description.
pub fn snippet_panel(
    snippet: &Snippet,
    package: Option<&SnippetPackage>,
    theme: &Theme,
    mono: &SharedString,
    now: Timestamp,
    buttons: SnippetButtons<
        impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    >,
) -> Stateful<Div> {
    let label = |text: &'static str| {
        div()
            .text_size(theme.text.small_size)
            .text_color(theme.colors.text_muted)
            .child(text)
    };
    let row = |title: &'static str, value: String| {
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xs)
            .child(label(title))
            .child(div().child(value))
    };
    let asks = variables_text(&snippet.template());
    let column = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .gap(theme.spacing.lg)
        .p(theme.spacing.xl)
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_weight(FontWeight::SEMIBOLD)
                .child(snippet.title().to_owned()),
        )
        .when(!snippet.description.trim().is_empty(), |d| {
            d.child(
                div().text_color(theme.colors.text_muted).children(
                    snippet
                        .description
                        .lines()
                        .map(|l| div().child(l.to_owned())),
                ),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.xs)
                .child(label("Script"))
                .child(
                    div()
                        .p(theme.spacing.md)
                        .rounded(theme.radius.sm)
                        .bg(theme.colors.background)
                        .border(theme.metrics.border_width)
                        .border_color(theme.colors.border)
                        .font_family(mono.clone())
                        .text_size(theme.text.small_size)
                        .children(snippet.script.lines().map(|line| {
                            // An empty line would collapse to nothing.
                            let line = if line.is_empty() { " " } else { line };
                            div().whitespace_nowrap().child(line.to_owned())
                        })),
                ),
        )
        .when_some(asks, |d, asks| d.child(row("Variables", asks)))
        .child(row(
            "Package",
            package.map_or_else(|| "None".to_owned(), |p| p.title().to_owned()),
        ))
        .when(!snippet.tags.is_empty(), |d| {
            d.child(row("Tags", Tag::format_list(&snippet.tags)))
        })
        .child(row("Changed", time::ago(snippet.updated_at, now)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(theme.spacing.md)
                .child(
                    Button::new("snippet-edit", "Edit")
                        .style(ButtonStyle::Primary)
                        .on_click(buttons.on_edit),
                )
                .child(Button::new("snippet-duplicate", "Duplicate").on_click(buttons.on_duplicate))
                .child(
                    Button::new("snippet-delete", "Delete")
                        .style(ButtonStyle::Danger)
                        .on_click(buttons.on_delete),
                ),
        );
    div()
        .id("snippet-panel")
        .flex_none()
        .w(theme.metrics.detail_width)
        .h_full()
        .overflow_y_scroll()
        .border_l(theme.metrics.border_width)
        .border_color(theme.colors.border)
        .bg(theme.colors.surface)
        .text_size(theme.text.ui_size)
        .text_color(theme.colors.text)
        .child(column)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    fn snippet(label: &str, package: Option<&SnippetPackage>) -> Snippet {
        let mut s = Snippet::new(label, "true", Timestamp::UNIX_EPOCH);
        s.package = package.map(|p| p.id);
        s
    }

    /// Rows as text: packages in capitals, snippets as they're titled.
    fn names(rows: &[Row], snippets: &[Snippet], packages: &[SnippetPackage]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Package(id) => packages
                    .iter()
                    .find(|p| p.id == *id)
                    .unwrap()
                    .title()
                    .to_uppercase(),
                Row::Snippet(id) => snippets
                    .iter()
                    .find(|s| s.id == *id)
                    .unwrap()
                    .title()
                    .to_owned(),
            })
            .collect()
    }

    #[test]
    fn rows_group_snippets_under_their_packages() {
        let docker = SnippetPackage::new("docker", Timestamp::UNIX_EPOCH);
        let deploys = SnippetPackage::new("Deploys", Timestamp::UNIX_EPOCH);
        let empty = SnippetPackage::new("Empty", Timestamp::UNIX_EPOCH);
        let mut tagged = snippet("Logs", Some(&docker));
        tagged.tags = Tag::parse_list("tail").unwrap();
        let snippets = vec![
            snippet("uptime", None),
            snippet("Ps", Some(&docker)),
            tagged,
            snippet("Ship", Some(&deploys)),
            snippet("Disk", None),
        ];
        let packages = vec![docker, deploys, empty];
        let all = rows(&snippets, &packages, "");
        assert_eq!(
            names(&all, &snippets, &packages),
            [
                "Disk", "uptime", "DEPLOYS", "Ship", "DOCKER", "Logs", "Ps", "EMPTY"
            ]
        );

        // A search lists matches only, flat; a package's name and tags count.
        let found = rows(&snippets, &packages, "docker");
        assert_eq!(names(&found, &snippets, &packages), ["Logs", "Ps"]);
        let by_tag = rows(&snippets, &packages, "tail");
        assert_eq!(names(&by_tag, &snippets, &packages), ["Logs"]);
        assert_eq!(rows(&snippets, &packages, "nothing like it").len(), 0);
    }

    #[test]
    fn a_snippet_in_a_missing_package_is_still_listed() {
        let gone = SnippetPackage::new("Gone", Timestamp::UNIX_EPOCH);
        let snippets = vec![snippet("Orphan", Some(&gone))];
        assert_eq!(
            rows(&snippets, &[], ""),
            [Row::Snippet(snippets.first().unwrap().id)]
        );
    }

    #[test]
    fn variables_and_previews() {
        let asks = |script: &str| variables_text(&Template::parse(script));
        assert_eq!(asks("uptime"), None);
        assert_eq!(
            asks("systemctl restart {{unit:nginx}} {{secret:pw}} {{who}} {{x:}}"),
            Some("Asks for unit (nginx), pw (secret), who, x".to_owned())
        );
        assert_eq!(script_preview("uptime"), "uptime");
        assert_eq!(
            script_preview("\n  cd /srv  \n\nls\n"),
            "cd /srv  \u{00b7} 1 more line"
        );
        assert_eq!(script_preview("a\nb\nc"), "a  \u{00b7} 2 more lines");
        assert_eq!(script_preview(""), "");
    }
}
