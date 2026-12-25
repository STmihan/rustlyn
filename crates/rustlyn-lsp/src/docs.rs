//! Open document buffer map maintained synchronously on Lane 0.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use lsp_types::TextDocumentContentChangeEvent;

use crate::position::{LineIndex, apply_content_changes};
use crate::uri::{file_uri_to_path, path_lookup_key};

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

/// Thread-safe map of open LSP documents keyed by normalized filesystem path
/// lookup key (falling back to raw URI string for virtual/non-file URIs).
///
/// Client URIs (such as `file:///c%3A/...` from VS Code / Monaco) are kept
/// verbatim in [`DocSnapshot::uri`].
#[derive(Debug, Default)]
pub struct OpenDocs {
    docs: RwLock<HashMap<String, DocSnapshot>>,
}

fn doc_key_for_uri(uri: &str) -> String {
    file_uri_to_path(uri).map_or_else(|| uri.to_owned(), |path| path_lookup_key(&path))
}

impl OpenDocs {
    /// Opens (or replaces) a document buffer.
    pub fn open(&self, uri: String, path: PathBuf, version: i32, text: String) -> DocSnapshot {
        let client_uses_lf = !text.contains("\r\n");
        let line_index = Arc::new(LineIndex::new(&text));
        let key = path_lookup_key(&path);
        let snapshot = DocSnapshot {
            uri,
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
            .insert(key, snapshot.clone());
        snapshot
    }

    /// Applies incremental or full LSP `didChange` updates and bumps the version.
    pub fn apply_changes(
        &self,
        uri: &str,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Option<DocSnapshot> {
        let key = doc_key_for_uri(uri);
        let mut guard = self
            .docs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing = guard.get(&key)?;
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
        guard.insert(key, updated.clone());
        Some(updated)
    }

    /// Closes a document and returns its last snapshot if it was open.
    pub fn close(&self, uri: &str) -> Option<DocSnapshot> {
        let key = doc_key_for_uri(uri);
        self.docs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key)
    }

    /// Returns a cheap cloned snapshot of an open document by URI.
    #[must_use]
    pub fn get(&self, uri: &str) -> Option<DocSnapshot> {
        let key = doc_key_for_uri(uri);
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
    }

    /// Returns a cheap cloned snapshot of an open document by filesystem path.
    #[must_use]
    pub fn get_by_path(&self, path: &Path) -> Option<DocSnapshot> {
        let key = path_lookup_key(path);
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
    }

    /// Returns the current document version if the document is still open.
    #[must_use]
    pub fn version(&self, uri: &str) -> Option<i32> {
        let key = doc_key_for_uri(uri);
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .map(|doc| doc.version)
    }

    /// Returns the current document version for `path` if it is still open.
    #[must_use]
    pub fn version_by_path(&self, path: &Path) -> Option<i32> {
        let key = path_lookup_key(path);
        self.docs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_encoded_and_canonical_file_uris_while_preserving_client_uri() {
        let docs = OpenDocs::default();
        let (client_uri, alt_uri, path) = if cfg!(windows) {
            (
                "file:///c%3A/Repo/Foo.cs",
                "file:///C:/Repo/foo.cs",
                PathBuf::from(r"C:\Repo\Foo.cs"),
            )
        } else {
            (
                "file:///tmp/Repo/Foo%20Bar.cs",
                "file:///tmp/Repo/Foo Bar.cs",
                PathBuf::from("/tmp/Repo/Foo Bar.cs"),
            )
        };

        docs.open(client_uri.to_owned(), path.clone(), 1, "class A {}".into());
        let by_alt = docs.get(alt_uri).expect("found via alternate URI form");
        assert_eq!(by_alt.uri, client_uri);
        assert_eq!(by_alt.version, 1);

        let by_path = docs.get_by_path(&path).expect("found via path");
        assert_eq!(by_path.uri, client_uri);
        assert_eq!(docs.version_by_path(&path), Some(1));

        let updated = docs
            .apply_changes(
                alt_uri,
                2,
                vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "class B {}".into(),
                }],
            )
            .expect("apply_changes via alternate URI");
        assert_eq!(updated.uri, client_uri);
        assert_eq!(updated.version, 2);
        assert_eq!(
            docs.get_by_path(&path).expect("updated").text.as_ref(),
            "class B {}"
        );

        let closed = docs.close(alt_uri).expect("close via alternate URI");
        assert_eq!(closed.uri, client_uri);
        assert!(docs.get_by_path(&path).is_none());
    }
}
