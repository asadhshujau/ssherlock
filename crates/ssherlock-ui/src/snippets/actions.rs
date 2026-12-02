//! Actions of the snippets views. The Snippets page's are bound under the key context
//! `SnippetList`, the snippet form's under `SnippetEditor`.

use gpui::actions;

actions!(
    snippets,
    [
        /// Opens the form for a new snippet, in the package under the cursor.
        NewSnippet,
        /// Asks for the name of a new package.
        NewPackage,
        /// Edits the snippet under the cursor, or renames the package under it.
        EditSnippet,
        /// Copies the snippet under the cursor.
        DuplicateSnippet,
        /// Deletes the snippet under the cursor, or the package under it (its snippets stay).
        DeleteSnippet,
        /// Saves the snippet form.
        SaveSnippetEditor,
        /// Closes the snippet form without saving.
        CancelSnippetEditor,
    ]
);
