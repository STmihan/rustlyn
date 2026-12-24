//! Open document buffer map maintained synchronously on Lane 0.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use lsp_types::TextDocumentContentChangeEvent;

use crate::position::{LineIndex, apply_content_changes};

/// Immutable snapshot of an open document handed to worker threads.
#[derive(Clone, Debug)]
pub struct DocSnapshot {
    pub uri: String,
    pub path: PathBuf,
    pub version: i32,
    pub text: Arc<str>,
    pub line_index: Arc<LineIndex>,
    /// Whether the client's editor buffer uses LF (`\n` without `\r\n`).
    pub client_uses_lf: bool,
    /// Whether `text` matches `Semantic::text(&path)` byte-for-byte, allowing
    /// handlers to pass `None` to `Session` and bypass `Speculation`.
    pub matches_compiled: bool,
}

impl DocSnapshot {
    /// Returns `None` when the buffer matches the compiled `Semantic` text, or
    /// `Some(Arc<str>)` when edited and `Speculation` is needed.
    #[must_use]
    pub fn text_override(&self) -> Option<Arc<str>> {
        (!self.matches_compiled).then(|| self.text.clone())
    }
}

/// Thread-safe map of open LSP documents keyed by URI string.
#[derive(Debug, Default)]
pub struct OpenDocs {
    docs: RwLock<HashMap<String, DocSnapshot>>,
}

impl OpenDocs {
    /// Opens (or replaces) a document buffer.
    pub fn open(&self, uri: String, path: PathBuf, version: i32, text: String) -> DocSnapshot {
        let client_uses_lf = !text.contains("\r\n");
        let line_index = Arc::new(LineIndex::new(&text));
        let snapshot = DocSnapshot {
            uri: uri.clone(),
            path,
            version,
            text: Arc::from(text),
            line_index,
            client_uses_lf,
            matches_compiled: false,
        };
        self.docs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(uri, snapshot.clone());
        snapshot
    }

    /// Applies incremental or full LSP `didChange` updates and bumps the version.
    pub fn apply_changes(
        &self,
        uri: &str,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Option<DocSnapshot> {
        let mut guard = self
            .docs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing = guard.get(uri)?;
        let mut text = existing.text.to_string();
        apply_content_changes(&mut text, changes);
        let client_uses_lf = !text.contains("\r\n");
        let line_index = Arc::new(LineIndex::new(&text));
        let updated = DocSnapshot {
            uri: existing.uri.clone(),
            path: existing.path.clone(),
            version,
            text: Arc::from(text),
            line_index,
            client_uses_lf,
            matches_compiled: false,
        };
        guard.insert(uri.to_owned(), updated.clone());
        Some(updated)
    }

    /// Closes a document and returns its last snapshot if it was open.
    pub fn close(&self, uri: &str) -> Option<DocSnapshot> {
        self.docs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(uri)
    }

    /// Returns a cheap cloned snapshot of an open document.
    #[must_use]
    pub fn get(&self, uri: &str) -> Option<DocSnapshot> {
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(uri)
            .cloned()
    }

    /// Returns the current document version if the document is still open.
    #[must_use]
    pub fn version(&self, uri: &str) -> Option<i32> {
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(uri)
            .map(|doc| doc.version)
    }

    /// Lists snapshots of all currently open documents.
    #[must_use]
    pub fn all(&self) -> Vec<DocSnapshot> {
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }
}
