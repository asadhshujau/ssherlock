//! Saved snippets: scripts to type into a terminal or run on many hosts, organised in packages
//! (SNIP-01…03).
//!
//! **Model** layer of the snippets feature. A [`Snippet`] is a named script; a
//! [`SnippetPackage`] is a folder of them. A script may hold variables (`{{name}}`,
//! `{{name:default}}`, `{{secret:name}}`) that are asked for each time it runs; [`Template`]
//! finds them and fills them in. Running a script is the terminal's or `ssherlock-ssh`'s job;
//! everything here is pure.

mod package;
mod snippet;
pub mod template;

pub use package::{SnippetPackage, SnippetPackageError};
pub use snippet::{MAX_DESCRIPTION_LEN, MAX_SCRIPT_LEN, Snippet, SnippetError};
pub use template::{Template, TemplateError, Variable};
