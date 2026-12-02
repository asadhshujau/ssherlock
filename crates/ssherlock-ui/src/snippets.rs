//! Snippets on screen: the **view** layer of the snippets feature (SNIP-01…08).
//!
//! [`SnippetList`] is the Snippets page on the hosts page, where snippets and their packages
//! are added, changed and removed. [`SnippetEditor`] is the form for one snippet. [`item`]
//! orders and draws them. Saving goes through [`HostsModel`](crate::hosts::HostsModel).

pub mod actions;
pub mod editor;
pub mod item;
pub mod list;

pub use editor::{SnippetEditor, SnippetEditorEvent, SnippetEditorMode};
use gpui::App;
pub use list::SnippetList;

/// Sets up the snippets feature. Its actions are handled by the views that show snippets and
/// bound in `keymap/default.json`, so there's no app-wide state to install.
pub fn init(_cx: &mut App) {}
