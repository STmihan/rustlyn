//! UTF-16 line/column index and incremental LSP `didChange` buffer edits.

use lsp_types::{Position, Range, TextDocumentContentChangeEvent};

/// Fast bidirectional mapping between LSP UTF-16 `Position`, document-wide
/// UTF-16 offsets (used by `rustlyn_ide::Session`), and UTF-8 byte offsets.
#[derive(Clone, Debug)]
pub struct LineIndex {
    /// UTF-8 byte offset where each 0-based line begins.
    byte_starts: Vec<usize>,
    /// Cumulative UTF-16 code unit offset where each 0-based line begins.
    utf16_starts: Vec<u32>,
    /// UTF-16 code unit length of each line's content (excluding `\r` and `\n`).
    line_utf16_lens: Vec<u32>,
    /// Total UTF-8 byte length of the document.
    byte_len: usize,
    /// Total UTF-16 code unit length of the document.
    utf16_len: u32,
}

impl LineIndex {
    /// Builds a line index for `text` in a single pass.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let mut byte_starts = vec![0usize];
        let mut utf16_starts = vec![0u32];
        let mut line_utf16_lens = Vec::new();
        let mut utf16 = 0u32;
        let mut line_start_utf16 = 0u32;
        let mut prev_was_cr = false;

        for (byte_idx, ch) in text.char_indices() {
            let units = ch.len_utf16() as u32;
            utf16 += units;
            if ch == '\n' {
                let terminator_units = if prev_was_cr { 2 } else { 1 };
                line_utf16_lens.push((utf16 - line_start_utf16).saturating_sub(terminator_units));
                byte_starts.push(byte_idx + 1);
                utf16_starts.push(utf16);
                line_start_utf16 = utf16;
                prev_was_cr = false;
            } else {
                prev_was_cr = ch == '\r';
            }
        }
        line_utf16_lens.push(utf16 - line_start_utf16);

        Self {
            byte_starts,
            utf16_starts,
            line_utf16_lens,
            byte_len: text.len(),
            utf16_len: utf16,
        }
    }

    /// Total UTF-16 code unit length of the indexed document.
    #[must_use]
    pub const fn utf16_len(&self) -> u32 {
        self.utf16_len
    }

    /// Number of lines in the document (always >= 1).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.byte_starts.len()
    }

    /// Document-wide UTF-16 offset where `line` starts, or `None` if out of range.
    #[must_use]
    pub fn line_utf16_start(&self, line: usize) -> Option<u32> {
        self.utf16_starts.get(line).copied()
    }

    /// UTF-16 content length of `line` (excluding `\r` and `\n`), or `None` if out of range.
    #[must_use]
    pub fn line_content_utf16_len(&self, line: usize) -> Option<u32> {
        self.line_utf16_lens.get(line).copied()
    }

    /// Converts an LSP UTF-16 `Position` to a UTF-8 byte offset in `text`.
    #[must_use]
    pub fn position_to_byte(&self, text: &str, pos: Position) -> usize {
        let line = pos.line as usize;
        if line >= self.byte_starts.len() {
            return self.byte_len;
        }
        let line_start = self.byte_starts[line];
        let line_end = self.line_content_end(text, line);
        let mut utf16 = 0u32;
        for (rel_byte, ch) in text[line_start..line_end].char_indices() {
            if utf16 >= pos.character {
                return line_start + rel_byte;
            }
            utf16 += ch.len_utf16() as u32;
        }
        line_end
    }

    /// Converts an LSP UTF-16 `Position` to a document-wide UTF-16 offset.
    #[must_use]
    pub fn position_to_utf16(&self, text: &str, pos: Position) -> u32 {
        let line = pos.line as usize;
        if line >= self.utf16_starts.len() {
            return self.utf16_len;
        }
        let line_start = self.byte_starts[line];
        let line_end = self.line_content_end(text, line);
        let max_col = text[line_start..line_end].encode_utf16().count() as u32;
        self.utf16_starts[line] + pos.character.min(max_col)
    }

    /// Converts a document-wide UTF-16 offset into an LSP `Position`.
    ///
    /// Columns are clamped to the line's content length (excluding `\r`/`\n`) so
    /// spans touching `\r` in a CRLF-adapted session buffer never exceed an LF
    /// client's line length.
    #[must_use]
    pub fn utf16_to_position(&self, offset: u32) -> Position {
        let clamped = offset.min(self.utf16_len);
        let line = self
            .utf16_starts
            .partition_point(|&start| start <= clamped)
            .saturating_sub(1);
        let raw_col = clamped - self.utf16_starts[line];
        let character = raw_col.min(self.line_utf16_lens[line]);
        Position::new(line as u32, character)
    }

    /// Converts a document-wide UTF-16 `(start, length)` span into an LSP `Range`.
    #[must_use]
    pub fn utf16_span_to_range(&self, start: u32, length: u32) -> Range {
        Range::new(
            self.utf16_to_position(start),
            self.utf16_to_position(start.saturating_add(length)),
        )
    }

    /// Converts a UTF-8 byte offset into an LSP UTF-16 `Position`.
    #[must_use]
    pub fn byte_to_position(&self, text: &str, byte: usize) -> Position {
        let mut clamped = byte.min(self.byte_len);
        while clamped > 0 && !text.is_char_boundary(clamped) {
            clamped -= 1;
        }
        let line = self
            .byte_starts
            .partition_point(|&start| start <= clamped)
            .saturating_sub(1);
        let line_start = self.byte_starts[line];
        let raw_col = text
            .get(line_start..clamped)
            .map_or(0, |slice| slice.encode_utf16().count() as u32);
        let character = raw_col.min(self.line_utf16_lens[line]);
        Position::new(line as u32, character)
    }

    /// Converts a UTF-8 byte range `[start..end)` into an LSP `Range`.
    #[must_use]
    pub fn byte_span_to_range(&self, text: &str, start: u32, end: u32) -> Range {
        Range::new(
            self.byte_to_position(text, start as usize),
            self.byte_to_position(text, end as usize),
        )
    }

    /// Byte offset just before the line terminator (`\r\n` or `\n`) of `line`.
    fn line_content_end(&self, text: &str, line: usize) -> usize {
        let raw_end = self
            .byte_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.byte_len);
        let mut end = raw_end;
        if end > self.byte_starts[line] && text.as_bytes().get(end - 1) == Some(&b'\n') {
            end -= 1;
            if end > self.byte_starts[line] && text.as_bytes().get(end - 1) == Some(&b'\r') {
                end -= 1;
            }
        }
        end
    }
}

/// Applies LSP `didChange` content changes sequentially to `text`.
///
/// Supports both incremental UTF-16 range edits and full-document replacements.
pub fn apply_content_changes(text: &mut String, changes: Vec<TextDocumentContentChangeEvent>) {
    for change in changes {
        match change.range {
            None => {
                *text = change.text;
            }
            Some(range) => {
                let index = LineIndex::new(text);
                let start = index.position_to_byte(text, range.start);
                let end = index.position_to_byte(text, range.end).max(start);
                text.replace_range(start..end, &change.text);
            }
        }
    }
}

/// Converts a single-line `(line, character, length)` UTF-16 triple to an LSP `Range`.
#[must_use]
pub fn single_line_range(line: u32, character: u32, length: u32) -> Range {
    Range::new(
        Position::new(line, character),
        Position::new(line, character.saturating_add(length)),
    )
}

/// Converts lone `\n` line endings to `\r\n` without doubling existing `\r\n`.
#[must_use]
pub fn lf_to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

/// Converts `\r\n` line endings to `\n`.
#[must_use]
pub fn crlf_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Peeks the first 8 KiB of a file on disk to detect whether it uses CRLF.
#[must_use]
pub fn file_uses_crlf_on_disk(path: &std::path::Path) -> Option<bool> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 8192];
    let n = file.read(&mut buf).ok()?;
    let slice = &buf[..n];
    for (idx, &byte) in slice.iter().enumerate() {
        if byte == b'\n' {
            return Some(idx > 0 && slice[idx - 1] == b'\r');
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_positions_across_unicode_and_crlf() {
        // Line 0: "// привет 🚀\r\n" -> UTF-16 len before \r\n is 3 + 6 + 1 + 2 = 12, with \r\n = 14.
        // Line 1: "class A { }"
        let text = "// привет 🚀\r\nclass A { }";
        let index = LineIndex::new(text);
        assert_eq!(index.line_count(), 2);

        let pos = Position::new(1, 6); // 'A'
        let utf16 = index.position_to_utf16(text, pos);
        assert_eq!(utf16, 14 + 6);
        assert_eq!(index.utf16_to_position(utf16), pos);

        let byte = index.position_to_byte(text, pos);
        assert_eq!(&text[byte..byte + 1], "A");
        assert_eq!(index.byte_to_position(text, byte), pos);
    }

    #[test]
    fn applies_incremental_utf16_edits_in_order() {
        let mut text = "// 🚀\r\nclass Foo {\r\n    int x = 1;\r\n}\r\n".to_owned();
        let changes = vec![
            // Replace "Foo" with "BarBaz"
            TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(1, 6), Position::new(1, 9))),
                range_length: None,
                text: "BarBaz".to_owned(),
            },
            // Replace emoji (2 UTF-16 code units at col 3..5) with "ok"
            TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(0, 3), Position::new(0, 5))),
                range_length: None,
                text: "ok".to_owned(),
            },
            // Insert a new line before closing brace
            TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(2, 14), Position::new(2, 14))),
                range_length: None,
                text: "\r\n    int y = 2;".to_owned(),
            },
        ];
        apply_content_changes(&mut text, changes);
        assert_eq!(
            text,
            "// ok\r\nclass BarBaz {\r\n    int x = 1;\r\n    int y = 2;\r\n}\r\n"
        );
    }

    #[test]
    fn full_sync_replacement_works() {
        let mut text = "class Old {}".to_owned();
        apply_content_changes(
            &mut text,
            vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "class New {}".to_owned(),
            }],
        );
        assert_eq!(text, "class New {}");
    }

    #[test]
    fn crlf_line_end_clamping_never_exceeds_content_length() {
        // Line 0: "int x;" (len 6), "\r" at 6, "\n" at 7; Line 1 starts at 8.
        let text = "int x;\r\nint y;\r\n";
        let index = LineIndex::new(text);
        assert_eq!(index.utf16_to_position(6), Position::new(0, 6));
        // Offset 7 is between \r and \n — must clamp to (0, 6), never (0, 7).
        assert_eq!(index.utf16_to_position(7), Position::new(0, 6));
        // Offset 8 is start of line 1 — full-line delete 0..8 spans (0, 0)..(1, 0).
        assert_eq!(index.utf16_to_position(8), Position::new(1, 0));
        assert_eq!(
            index.utf16_span_to_range(0, 8),
            Range::new(Position::new(0, 0), Position::new(1, 0))
        );

        assert_eq!(lf_to_crlf("a\nb\r\nc\n"), "a\r\nb\r\nc\r\n");
        assert_eq!(crlf_to_lf("a\r\nb\r\nc\n"), "a\nb\nc\n");
    }
}
