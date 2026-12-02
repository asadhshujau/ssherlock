//! [`VariablesForm`]: asks for the values of a snippet's variables before it runs (SNIP-03),
//! then fills them into the script.
//!
//! Each variable gets a field, starting from its default. A secret variable's field is masked,
//! and its value only ever lives in the filled-in script, which is a [`SecretString`]: it's
//! never saved, shown or logged.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, div,
};
use ssherlock_core::SecretString;
use ssherlock_core::snippets::{Snippet, Template};

use super::actions::{CancelRun, RunWithValues};
use crate::components::{Form, FormField, FormSection, TextInput, sheet};
use crate::terminal::mono_family;
use crate::theme::ActiveTheme as _;

/// What the form tells its owner.
#[derive(Clone, Debug)]
pub enum VariablesEvent {
    /// Closed: with the script filled in, or `None` if cancelled.
    Done(Option<SecretString>),
}

/// The form asking for one snippet's values.
pub struct VariablesForm {
    title: SharedString,
    action: SharedString,
    script: String,
    template: Template,
    /// The dialog's title; `Run <snippet>` unless [`titled`](Self::titled).
    heading: Option<SharedString>,
    /// One field per variable, in the template's order.
    inputs: Vec<Entity<TextInput>>,
    focus_handle: FocusHandle,
}

impl EventEmitter<VariablesEvent> for VariablesForm {}

impl Focusable for VariablesForm {
    /// The first field, where typing starts.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.inputs
            .first()
            .map_or_else(|| self.focus_handle.clone(), |input| input.focus_handle(cx))
    }
}

impl VariablesForm {
    /// The form for `snippet`, whose confirm button reads `action` ("Run", "Run on 5 hosts"),
    /// with the first field focused.
    pub fn new(
        snippet: &Snippet,
        action: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let template = snippet.template();
        let inputs: Vec<Entity<TextInput>> = template
            .variables()
            .iter()
            .map(|variable| {
                let default = variable.default().unwrap_or_default().to_owned();
                cx.new(|cx| {
                    let field = TextInput::field(default, cx);
                    if variable.is_secret() {
                        field.secret()
                    } else {
                        field
                    }
                })
            })
            .collect();
        if let Some(first) = inputs.first() {
            first.update(cx, TextInput::select_all);
            first.focus_handle(cx).focus(window);
        }
        Self {
            title: snippet.title().to_owned().into(),
            heading: None,
            action: action.into(),
            script: snippet.script.clone(),
            template,
            inputs,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Titles the dialog `heading` instead of `Run <snippet>`.
    #[must_use]
    pub fn titled(mut self, heading: impl Into<SharedString>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    /// The values typed so far, in the template's order.
    fn values(&self, cx: &App) -> Vec<SecretString> {
        self.template
            .variables()
            .iter()
            .zip(&self.inputs)
            .map(|(variable, input)| {
                let input = input.read(cx);
                if variable.is_secret() {
                    input.secret_text()
                } else {
                    SecretString::from(input.text())
                }
            })
            .collect()
    }

    fn confirm(&mut self, _: &RunWithValues, _: &mut Window, cx: &mut Context<Self>) {
        match self.template.render(&self.values(cx)) {
            Ok(script) => cx.emit(VariablesEvent::Done(Some(script))),
            // One field per variable is built above, so this is a bug if it ever happens.
            Err(error) => tracing::warn!(%error, "could not fill in the snippet"),
        }
    }

    #[allow(clippy::unused_self, reason = "gpui action listeners take `&mut self`")]
    fn cancel(&mut self, _: &CancelRun, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(VariablesEvent::Done(None));
    }
}

impl Render for VariablesForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = mono_family(&theme, window, cx);
        let fields = self
            .template
            .variables()
            .iter()
            .zip(&self.inputs)
            .map(|(variable, input)| {
                let name = format!("variable-{}", variable.name());
                let control = div()
                    .debug_selector(move || name.clone())
                    .child(input.clone());
                let field = FormField::new(variable.name().to_owned(), control);
                if variable.is_secret() {
                    field.hint("Secret: typed hidden, and never saved")
                } else {
                    field
                }
            });
        let script = div()
            .p(theme.spacing.md)
            .rounded(theme.radius.sm)
            .bg(theme.colors.background)
            .border(theme.metrics.border_width)
            .border_color(theme.colors.border)
            .font_family(mono)
            .text_size(theme.text.small_size)
            .text_color(theme.colors.text_muted)
            .children(self.script.lines().map(|line| {
                let line = if line.is_empty() { " " } else { line };
                div().whitespace_nowrap().child(line.to_owned())
            }));
        let form = Form::new()
            .child(FormSection::new("Values").children(fields))
            .child(FormSection::new("Script").child(script));
        sheet(
            &theme,
            self.heading
                .clone()
                .unwrap_or_else(|| format!("Run {}", self.title).into()),
            self.action.clone(),
            div().child(form).into_any_element(),
            cx.listener(|form, _, window, cx| form.cancel(&CancelRun, window, cx)),
            cx.listener(|form, _, window, cx| form.confirm(&RunWithValues, window, cx)),
        )
        .key_context("SnippetVariables")
        .track_focus(&self.focus_handle)
        .on_action(cx.listener(Self::confirm))
        .on_action(cx.listener(Self::cancel))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::TestAppContext;
    use pretty_assertions::assert_eq;
    use ssherlock_core::{ExposeSecret as _, Timestamp};

    use super::*;

    #[gpui::test]
    fn values_fill_the_script_and_secrets_stay_out_of_view(cx: &mut TestAppContext) {
        cx.update(crate::keymap::init);
        let snippet = Snippet::new(
            "Deploy",
            "git checkout {{branch:main}} && TOKEN={{secret:token}} make {{target}}",
            Timestamp::UNIX_EPOCH,
        );
        let (form, cx) =
            cx.add_window_view(|window, cx| VariablesForm::new(&snippet, "Run", window, cx));
        let done = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&done);
        cx.update(|_, cx| {
            cx.subscribe(&form, move |_, event: &VariablesEvent, _| {
                let VariablesEvent::Done(script) = event;
                sink.borrow_mut()
                    .push(script.as_ref().map(|s| s.expose_secret().to_owned()));
            })
            .detach();
        });

        // The default is selected, so typing replaces it.
        cx.simulate_input("release");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("s3cret");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("ship");
        form.read_with(cx, |form, cx| {
            assert_eq!(
                form.inputs.get(1).unwrap().read(cx).text(),
                "",
                "a secret field doesn't give its text away"
            );
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *done.borrow(),
            [Some(
                "git checkout release && TOKEN=s3cret make ship".to_owned()
            )]
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(done.borrow().last(), Some(&None));
    }

    /// Regression: an empty secret field (no placeholder) shrank to its border.
    #[gpui::test]
    fn an_empty_secret_field_is_as_tall_as_the_others(cx: &mut TestAppContext) {
        cx.update(crate::keymap::init);
        let snippet = Snippet::new(
            "Login",
            "login {{user:root}} {{secret:password}}",
            Timestamp::UNIX_EPOCH,
        );
        let (_form, cx) =
            cx.add_window_view(|window, cx| VariablesForm::new(&snippet, "Run", window, cx));
        cx.run_until_parked();
        let height = |name: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(name)
                .expect("the field is drawn")
                .size
                .height
        };
        let user = height("variable-user", cx);
        let password = height("variable-password", cx);
        // Within a pixel: the fonts' own metrics differ by a fraction.
        assert!(
            (password - user).abs() < gpui::px(1.),
            "the secret field is {password:?} tall, the other {user:?}"
        );
    }
}
