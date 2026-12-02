//! Actions of the snippets views. The Snippets page's are bound under the key context
//! `SnippetList`, the snippet form's under `SnippetEditor`, the variables form's under
//! `SnippetVariables`. Running a snippet in a terminal, and saving its selection as one, are
//! bound under `Pane` and `Terminal`.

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
        /// Chooses a snippet and runs it in the active terminal tab.
        RunSnippet,
        /// Runs the snippet with the values typed into its variables form.
        RunWithValues,
        /// Closes the variables form without running anything.
        CancelRun,
        /// Opens the form for a new snippet holding the terminal's selection (SNIP-08).
        SaveSelectionAsSnippet,
    ]
);
