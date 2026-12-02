//! A package: a named folder of snippets (SNIP-02).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::hosts::MAX_NAME_LEN;
use crate::id::Id;

/// A folder of snippets, such as "Docker" or "Deploys". Packages don't nest: one level is
/// enough to keep a long list in order, and the list shows each package as a heading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetPackage {
    /// Unique id.
    pub id: Id<SnippetPackage>,
    /// The name shown as the package's heading.
    pub name: String,
    /// When the package was created.
    pub created_at: Timestamp,
    /// When the package was last renamed.
    pub updated_at: Timestamp,
}

/// Why a [`SnippetPackage`] can't be saved.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SnippetPackageError {
    /// The name is empty or only spaces.
    #[error("the package needs a name")]
    NameEmpty,
    /// The name is longer than 120 characters.
    #[error("the package name is longer than 120 characters")]
    NameTooLong,
    /// The name has a newline or other control character.
    #[error("the package name cannot contain line breaks or control characters")]
    NameControl,
}

impl SnippetPackage {
    /// A new package called `name`, created at `now`.
    pub fn new(name: impl Into<String>, now: Timestamp) -> Self {
        Self {
            id: Id::generate(),
            name: name.into(),
            created_at: now,
            updated_at: now,
        }
    }

    /// The name to show, without surrounding spaces.
    pub fn title(&self) -> &str {
        self.name.trim()
    }

    /// Checks the package can be saved. Pure and total.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn validate(&self) -> Result<(), SnippetPackageError> {
        if self.name.trim().is_empty() {
            return Err(SnippetPackageError::NameEmpty);
        }
        if self.name.chars().count() > MAX_NAME_LEN {
            return Err(SnippetPackageError::NameTooLong);
        }
        if self.name.chars().any(char::is_control) {
            return Err(SnippetPackageError::NameControl);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn validation() {
        let named = |name: &str| SnippetPackage::new(name, Timestamp::UNIX_EPOCH);
        let cases = [
            (named("Docker"), Ok(())),
            (named(&"é".repeat(120)), Ok(())),
            (named(""), Err(SnippetPackageError::NameEmpty)),
            (named("  "), Err(SnippetPackageError::NameEmpty)),
            (
                named(&"é".repeat(121)),
                Err(SnippetPackageError::NameTooLong),
            ),
            (named("a\nb"), Err(SnippetPackageError::NameControl)),
        ];
        for (package, expected) in cases {
            assert_eq!(package.validate(), expected, "{:?}", package.name);
        }
        assert_eq!(named(" Docker ").title(), "Docker");
    }

    #[test]
    fn json_round_trip() {
        let package = SnippetPackage::new("Deploys", Timestamp::UNIX_EPOCH);
        let json = serde_json::to_string(&package).unwrap();
        assert_eq!(
            serde_json::from_str::<SnippetPackage>(&json).unwrap(),
            package
        );
    }
}
