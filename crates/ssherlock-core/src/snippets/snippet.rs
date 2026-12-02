//! A saved snippet (SNIP-01).

use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{SnippetPackage, Template};
use crate::hosts::{MAX_NAME_LEN, Tag};
use crate::id::Id;

/// The longest a script may be, in bytes: far more than anyone types, small enough to send in
/// one go over an exec channel or into a terminal.
pub const MAX_SCRIPT_LEN: usize = 64 * 1024;
/// The longest a description may be, in characters.
pub const MAX_DESCRIPTION_LEN: usize = 1000;

/// A named script, such as "Restart nginx" holding `sudo systemctl restart nginx`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// Unique id.
    pub id: Id<Snippet>,
    /// The name shown in lists and the snippet picker.
    pub label: String,
    /// What runs: one command or many lines, possibly with `{{variables}}` (see [`Template`]).
    pub script: String,
    /// What it's for, shown under the name. May span lines.
    #[serde(default)]
    pub description: String,
    /// Tags for finding it. A set, so a tag can't be added twice.
    #[serde(default)]
    pub tags: BTreeSet<Tag>,
    /// The package it's in, if any.
    #[serde(default)]
    pub package: Option<Id<SnippetPackage>>,
    /// When the snippet was created.
    pub created_at: Timestamp,
    /// When the snippet was last edited.
    pub updated_at: Timestamp,
}

/// Why a [`Snippet`] can't be saved.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SnippetError {
    /// The name is empty or only spaces.
    #[error("the snippet needs a name")]
    LabelEmpty,
    /// The name is longer than 120 characters.
    #[error("the snippet name is longer than 120 characters")]
    LabelTooLong,
    /// The name has a newline or other control character.
    #[error("the snippet name cannot contain line breaks or control characters")]
    LabelControl,
    /// The script is empty or only white space.
    #[error("the script is empty")]
    ScriptEmpty,
    /// The script is longer than [`MAX_SCRIPT_LEN`].
    #[error("the script is longer than 64 KiB")]
    ScriptTooLong,
    /// The script holds a NUL character, which neither a terminal nor a shell passes on.
    #[error("the script cannot contain NUL characters")]
    ScriptNul,
    /// The description is longer than [`MAX_DESCRIPTION_LEN`].
    #[error("the description is longer than 1000 characters")]
    DescriptionTooLong,
}

impl Snippet {
    /// A new snippet called `label` running `script`, in no package, created at `now`.
    pub fn new(label: impl Into<String>, script: impl Into<String>, now: Timestamp) -> Self {
        Self {
            id: Id::generate(),
            label: label.into(),
            script: script.into(),
            description: String::new(),
            tags: BTreeSet::new(),
            package: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// The name to show, without surrounding spaces.
    pub fn title(&self) -> &str {
        self.label.trim()
    }

    /// The script's variables and how to fill them in.
    pub fn template(&self) -> Template {
        Template::parse(&self.script)
    }

    /// Checks the snippet can be saved. Pure and total.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn validate(&self) -> Result<(), SnippetError> {
        if self.label.trim().is_empty() {
            return Err(SnippetError::LabelEmpty);
        }
        if self.label.chars().count() > MAX_NAME_LEN {
            return Err(SnippetError::LabelTooLong);
        }
        if self.label.chars().any(char::is_control) {
            return Err(SnippetError::LabelControl);
        }
        if self.script.trim().is_empty() {
            return Err(SnippetError::ScriptEmpty);
        }
        if self.script.len() > MAX_SCRIPT_LEN {
            return Err(SnippetError::ScriptTooLong);
        }
        if self.script.contains('\0') {
            return Err(SnippetError::ScriptNul);
        }
        if self.description.chars().count() > MAX_DESCRIPTION_LEN {
            return Err(SnippetError::DescriptionTooLong);
        }
        Ok(())
    }

    /// A copy with a new id, saved at `now`. The label gets " (copy)" so the two can be told
    /// apart, unless that would make it too long.
    #[must_use]
    pub fn duplicate(&self, now: Timestamp) -> Self {
        let label = format!("{} (copy)", self.title());
        let label = if label.chars().count() > MAX_NAME_LEN {
            self.label.clone()
        } else {
            label
        };
        Self {
            id: Id::generate(),
            label,
            created_at: now,
            updated_at: now,
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    fn snippet(label: &str, script: &str) -> Snippet {
        Snippet::new(label, script, Timestamp::UNIX_EPOCH)
    }

    #[test]
    fn validation() {
        let described = |description: &str| Snippet {
            description: description.into(),
            ..snippet("ok", "true")
        };
        let cases = [
            (snippet("Uptime", "uptime"), Ok(())),
            (snippet("Two lines", "cd /srv\n\tls -la\n"), Ok(())),
            (snippet(&"é".repeat(120), "x"), Ok(())),
            (snippet("", "x"), Err(SnippetError::LabelEmpty)),
            (snippet("  ", "x"), Err(SnippetError::LabelEmpty)),
            (
                snippet(&"é".repeat(121), "x"),
                Err(SnippetError::LabelTooLong),
            ),
            (snippet("a\tb", "x"), Err(SnippetError::LabelControl)),
            (snippet("x", ""), Err(SnippetError::ScriptEmpty)),
            (snippet("x", " \n\t"), Err(SnippetError::ScriptEmpty)),
            (snippet("x", &"a".repeat(MAX_SCRIPT_LEN)), Ok(())),
            (
                snippet("x", &"a".repeat(MAX_SCRIPT_LEN + 1)),
                Err(SnippetError::ScriptTooLong),
            ),
            (snippet("x", "echo \0"), Err(SnippetError::ScriptNul)),
            (described("Line one\nline two"), Ok(())),
            (described(&"d".repeat(MAX_DESCRIPTION_LEN)), Ok(())),
            (
                described(&"d".repeat(MAX_DESCRIPTION_LEN + 1)),
                Err(SnippetError::DescriptionTooLong),
            ),
        ];
        for (s, expected) in cases {
            assert_eq!(s.validate(), expected, "{:?} / {:?}", s.label, s.script);
        }
    }

    #[test]
    fn title_and_template() {
        let s = snippet(" Restart ", "systemctl restart {{unit:nginx}}");
        assert_eq!(s.title(), "Restart");
        let template = s.template();
        let names: Vec<&str> = template
            .variables()
            .iter()
            .map(crate::snippets::Variable::name)
            .collect();
        assert_eq!(names, ["unit"]);
    }

    #[test]
    fn duplicate_gets_a_new_identity_and_keeps_the_rest() {
        let mut original = snippet("Deploy", "make deploy");
        original.description = "Ships it".into();
        original.tags = Tag::parse_list("prod").unwrap();
        original.package = Some(Id::generate());
        let now = Timestamp::from_second(9).unwrap();
        let copy = original.duplicate(now);
        assert_ne!(copy.id, original.id);
        assert_eq!(copy.label, "Deploy (copy)");
        assert_eq!((copy.created_at, copy.updated_at), (now, now));
        assert_eq!(
            (&copy.script, &copy.description, &copy.tags, copy.package),
            (
                &original.script,
                &original.description,
                &original.tags,
                original.package
            )
        );
        original.label = "x".repeat(MAX_NAME_LEN);
        assert!(original.duplicate(now).validate().is_ok());
    }

    #[test]
    fn missing_optional_fields_load_with_defaults() {
        let json = r#"{
            "id": "01936f4e-7a2b-7c3d-8e4f-5a6b7c8d9e0f",
            "label": "Uptime",
            "script": "uptime",
            "created_at": "2026-01-02T03:04:05Z",
            "updated_at": "2026-01-02T03:04:05Z"
        }"#;
        let s: Snippet = serde_json::from_str(json).unwrap();
        assert!(s.description.is_empty() && s.tags.is_empty() && s.package.is_none());
        let back: Snippet = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
