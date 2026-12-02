//! Snippets on screen: the **view** layer of the snippets feature (SNIP-01…08).
//!
//! [`SnippetList`] is the Snippets page on the hosts page, where snippets and their packages
//! are added, changed and removed. [`SnippetEditor`] is the form for one snippet. [`item`]
//! orders and draws them. [`SnippetLauncher`] chooses a snippet to run and asks for its
//! variables ([`VariablesForm`]); the pane runs it in a terminal, or on many hosts at once as a
//! [`SnippetRun`] tab. Saving goes through [`HostsModel`](crate::hosts::HostsModel).

pub mod actions;
pub mod editor;
pub mod item;
pub mod launcher;
pub mod list;
pub mod output;
pub mod run;
#[cfg(test)]
pub(crate) mod test_support;
pub mod variables;

pub use editor::{SnippetEditor, SnippetEditorEvent, SnippetEditorMode};
use gpui::App;
pub use launcher::{SnippetLauncher, SnippetLauncherEvent};
pub use list::SnippetList;
pub use run::{SnippetRun, SnippetRunRequest};
pub use variables::{VariablesEvent, VariablesForm};

/// Sets up the snippets feature. Its actions are handled by the views that show snippets and
/// bound in `keymap/default.json`, so there's no app-wide state to install.
pub fn init(_cx: &mut App) {}
