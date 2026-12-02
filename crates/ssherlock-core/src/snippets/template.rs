//! Variables in a snippet's script, asked for each time it runs (SNIP-03).
//!
//! A variable is written in double braces:
//!
//! | Written                  | Asks for                                      |
//! |--------------------------|-----------------------------------------------|
//! | `{{name}}`               | a value for `name`                            |
//! | `{{name:default}}`       | a value for `name`, starting from `default`   |
//! | `{{secret:name}}`        | a value for `name`, typed into a masked field |
//!
//! A name starts with a letter or `_` and goes on with letters, digits, `_` and `-`, at most
//! [`MAX_NAME_LEN`] characters; spaces around the name and default are ignored. Braces holding
//! anything else are left as they are, so Go templates and the like pass through:
//! `docker inspect -f '{{.State.Running}}'` has no variables. Where braces would read as a
//! variable but are meant literally (`{{end}}` in a Go template), a backslash in front keeps
//! them: `\{{end}}` becomes `{{end}}`.
//!
//! A name used more than once is asked for once. It's secret if any use says so, and its
//! default is the first one given.

use crate::secret::{ExposeSecret as _, SecretString};

/// The longest a variable name may be, in characters.
pub const MAX_NAME_LEN: usize = 64;

/// The text that marks a variable as secret.
const SECRET_PREFIX: &str = "secret:";

/// A variable found in a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variable {
    name: String,
    default: Option<String>,
    is_secret: bool,
}

impl Variable {
    /// Its name, as written.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value it starts from, if the script gives one.
    pub fn default(&self) -> Option<&str> {
        self.default.as_deref()
    }

    /// Whether its value is secret: typed into a masked field and never kept.
    pub fn is_secret(&self) -> bool {
        self.is_secret
    }
}

/// One piece of a parsed script.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// Text kept as it is.
    Text(String),
    /// The value of the variable at this index of [`Template::variables`].
    Variable(usize),
}

impl Part {
    /// The text this piece stands for, given the variables' `values`.
    fn text<'a>(&'a self, values: &'a [SecretString]) -> &'a str {
        match self {
            Self::Text(text) => text,
            Self::Variable(index) => values.get(*index).map_or("", |v| v.expose_secret()),
        }
    }
}

/// A script split into text and variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    parts: Vec<Part>,
    variables: Vec<Variable>,
}

/// Why a [`Template`] couldn't be filled in.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// Not one value per variable (a bug in the caller).
    #[error("the script has {expected} variables but {got} values were given")]
    ValueCount {
        /// Variables in the script.
        expected: usize,
        /// Values given.
        got: usize,
    },
}

impl Template {
    /// Splits `script` into text and variables. Never fails: anything that isn't a variable is
    /// text.
    pub fn parse(script: &str) -> Self {
        let mut template = Self::default();
        let mut text = String::new();
        let mut rest = script;
        while let Some(start) = rest.find("{{") {
            let (before, from_braces) = rest.split_at(start);
            let inside = from_braces.strip_prefix("{{").unwrap_or(from_braces);
            if let Some(before) = before.strip_suffix('\\') {
                text.push_str(before);
                text.push_str("{{");
                rest = inside;
                continue;
            }
            text.push_str(before);
            if let Some((variable, length)) = placeholder(inside) {
                template.push_text(&mut text);
                let index = template.merge(variable);
                template.parts.push(Part::Variable(index));
                rest = inside.get(length..).unwrap_or_default();
            } else {
                text.push_str("{{");
                rest = inside;
            }
        }
        text.push_str(rest);
        template.push_text(&mut text);
        template
    }

    /// The variables, in the order they first appear.
    pub fn variables(&self) -> &[Variable] {
        &self.variables
    }

    /// Whether the script has no variables, so it can run without asking anything.
    pub fn is_plain(&self) -> bool {
        self.variables.is_empty()
    }

    /// The script with each variable replaced by its value from `values`, given in the order of
    /// [`variables`](Self::variables). Secret because a secret variable's value may be in it.
    ///
    /// # Errors
    ///
    /// [`TemplateError::ValueCount`] unless there's exactly one value per variable.
    pub fn render(&self, values: &[SecretString]) -> Result<SecretString, TemplateError> {
        if values.len() != self.variables.len() {
            return Err(TemplateError::ValueCount {
                expected: self.variables.len(),
                got: values.len(),
            });
        }
        // Sized up front, so the text never moves and leaves an unzeroed copy behind.
        let length = self.parts.iter().map(|part| part.text(values).len()).sum();
        let mut script = String::with_capacity(length);
        for part in &self.parts {
            script.push_str(part.text(values));
        }
        Ok(SecretString::from(script))
    }

    /// Ends the text piece being built, if there is one.
    fn push_text(&mut self, text: &mut String) {
        if !text.is_empty() {
            self.parts.push(Part::Text(std::mem::take(text)));
        }
    }

    /// Adds `found` to the variables, or folds it into the one with its name. Returns its index.
    fn merge(&mut self, found: Variable) -> usize {
        let Some(index) = self.variables.iter().position(|v| v.name == found.name) else {
            self.variables.push(found);
            return self.variables.len() - 1;
        };
        if let Some(known) = self.variables.get_mut(index) {
            known.is_secret |= found.is_secret;
            if known.default.is_none() {
                known.default = found.default;
            }
        }
        index
    }
}

/// Reads the variable at the start of `inside` (the text after `{{`), returning it and how many
/// bytes it takes up, closing braces included. `None` if it isn't one.
fn placeholder(inside: &str) -> Option<(Variable, usize)> {
    let end = inside.find("}}")?;
    let body = inside.get(..end)?;
    if body.contains(['\n', '\r']) {
        return None;
    }
    let body = body.trim();
    let secret = body
        .strip_prefix(SECRET_PREFIX)
        .and_then(|rest| name_and_default(rest, true));
    let variable = secret.or_else(|| name_and_default(body, false))?;
    Some((variable, end + "}}".len()))
}

/// `name` or `name:default`, with spaces around either ignored.
fn name_and_default(text: &str, is_secret: bool) -> Option<Variable> {
    let (name, default) = match text.split_once(':') {
        Some((name, default)) => (name, Some(default.trim().to_owned())),
        None => (text, None),
    };
    let name = name.trim();
    is_name(name).then(|| Variable {
        name: name.to_owned(),
        default,
        is_secret,
    })
}

/// Whether `name` is a valid variable name.
fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    let starts_well = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    starts_well
        && name.chars().count() <= MAX_NAME_LEN
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;
    use proptest::prelude::*;

    use super::*;

    fn var(name: &str, default: Option<&str>, is_secret: bool) -> Variable {
        Variable {
            name: name.into(),
            default: default.map(str::to_owned),
            is_secret,
        }
    }

    fn values(texts: &[&str]) -> Vec<SecretString> {
        texts.iter().map(|t| SecretString::from(*t)).collect()
    }

    #[test]
    fn variables_are_found() {
        let too_long = format!("{{{{{}}}}}", "n".repeat(MAX_NAME_LEN + 1));
        let cases: Vec<(&str, Vec<Variable>)> = vec![
            ("uptime", vec![]),
            ("echo {{who}}", vec![var("who", None, false)]),
            ("echo {{ who }}", vec![var("who", None, false)]),
            (
                "systemctl restart {{unit:nginx}}",
                vec![var("unit", Some("nginx"), false)],
            ),
            (
                "curl {{ url : https://example.com/a:b }}",
                vec![var("url", Some("https://example.com/a:b"), false)],
            ),
            ("{{port:}}", vec![var("port", Some(""), false)]),
            (
                "mysql -p{{secret:password}}",
                vec![var("password", None, true)],
            ),
            ("{{ secret: token }}", vec![var("token", None, true)]),
            ("{{secret}}", vec![var("secret", None, false)]),
            (
                "{{secret:pw:hunter2}}",
                vec![var("pw", Some("hunter2"), true)],
            ),
            (
                "{{_a-1}} {{B_2}}",
                vec![var("_a-1", None, false), var("B_2", None, false)],
            ),
            // Not variables: kept as text.
            ("docker inspect -f '{{.State.Running}}'", vec![]),
            ("{{ json . }}", vec![]),
            ("{{1st}}", vec![]),
            ("{{}}", vec![]),
            ("{{ }}", vec![]),
            ("{{unclosed", vec![]),
            ("{{two\nlines}}", vec![]),
            ("{{a b}}", vec![]),
            ("\\{{escaped}}", vec![]),
            (&too_long, vec![]),
        ];
        for (script, expected) in cases {
            assert_eq!(Template::parse(script).variables(), expected, "{script:?}");
        }
        let longest = format!("{{{{{}}}}}", "n".repeat(MAX_NAME_LEN));
        assert_eq!(Template::parse(&longest).variables().len(), 1);
    }

    #[test]
    fn a_name_used_twice_is_asked_once() {
        let template = Template::parse("{{host}} {{user:root}} {{host:db}} {{secret:user}}");
        assert_eq!(
            template.variables(),
            [
                var("host", Some("db"), false),
                var("user", Some("root"), true)
            ]
        );
        let script = template.render(&values(&["web", "me"])).unwrap();
        assert_eq!(script.expose_secret(), "web me web me");
    }

    #[test]
    fn rendering() {
        let cases = [
            ("uptime", vec![], "uptime"),
            ("echo {{who}}!", vec!["world"], "echo world!"),
            ("{{a}}{{b}}", vec!["1", "2"], "12"),
            ("ssh {{ user:root }}@{{host}}", vec!["", "db"], "ssh @db"),
            (
                "kubectl get pods -o go-template='\\{{range .items}}{{.metadata.name}}\\{{end}}'",
                vec![],
                "kubectl get pods -o go-template='{{range .items}}{{.metadata.name}}{{end}}'",
            ),
            ("{{{who}}}", vec![], "{{{who}}}"),
            ("${{who}}", vec!["x"], "$x"),
            ("{{x}}}", vec!["1"], "1}"),
            ("{{x:a}b}}", vec!["2"], "2"),
            ("{{unclosed {{x}}", vec!["3"], "{{unclosed 3"),
            (
                "echo {{who}}\necho done\n",
                vec!["é"],
                "echo é\necho done\n",
            ),
        ];
        for (script, given, expected) in cases {
            let rendered = Template::parse(script).render(&values(&given)).unwrap();
            assert_eq!(rendered.expose_secret(), expected, "{script:?}");
        }
    }

    #[test]
    fn rendering_needs_one_value_per_variable() {
        let template = Template::parse("{{a}} {{b}}");
        assert_eq!(
            template.render(&values(&["1"])).map(|_| ()),
            Err(TemplateError::ValueCount {
                expected: 2,
                got: 1
            })
        );
        assert!(Template::parse("ls").is_plain());
        assert!(!template.is_plain());
    }

    proptest! {
        /// Text without double braces is never changed.
        #[test]
        fn text_without_braces_is_kept(script in "[^{]*") {
            let template = Template::parse(&script);
            prop_assert!(template.is_plain());
            let rendered = template.render(&[]).unwrap();
            prop_assert_eq!(rendered.expose_secret(), script.as_str());
        }

        /// Anything parses, and fills in with one value per variable.
        #[test]
        fn anything_parses(script in "\\PC*") {
            let template = Template::parse(&script);
            let filled = vec![SecretString::from("v"); template.variables().len()];
            prop_assert!(template.render(&filled).is_ok());
        }
    }
}
