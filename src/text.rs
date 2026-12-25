//! Exact text coordinates: one file's bytes at one moment, and the conversions between them and LSP positions.
//!
//! Every position that does not name an exact place in the text is refused, never clamped or rounded: a range that is
//! wrong here later overwrites the wrong bytes of a source file.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use lspctl::PositionEncoding;

/// `sha256:` and 64 lowercase hex digits, as the backend writes them.
pub fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// Zero-based, in the encoding the server negotiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspRange {
    pub start: Position,
    pub end: Position,
}

/// The exact bytes of one file at one moment; every range is checked against these bytes.
#[derive(Debug, Clone)]
pub struct Snapshot {
    text: String,
    digest: String,
    line_starts: Vec<usize>,
}

#[derive(Debug)]
pub enum SnapshotError {
    Read(std::io::Error),
    TooLarge { limit: u64 },
    NotUtf8,
    NotAFile,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "cannot read the file: {error}"),
            Self::TooLarge { limit } => write!(f, "the file is larger than {limit} bytes"),
            Self::NotUtf8 => f.write_str("the file is not valid UTF-8"),
            Self::NotAFile => f.write_str("the path is not a regular file"),
        }
    }
}

impl std::error::Error for SnapshotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::TooLarge { .. } | Self::NotUtf8 | Self::NotAFile => None,
        }
    }
}

impl Snapshot {
    /// Reads at most `max_bytes`; a longer file is `TooLarge`, never cut.
    pub fn read(path: &Path, max_bytes: u64) -> Result<Self, SnapshotError> {
        // Checked before opening: opening a FIFO blocks until it has a writer.
        let metadata = std::fs::metadata(path).map_err(SnapshotError::Read)?;
        if !metadata.is_file() {
            return Err(SnapshotError::NotAFile);
        }
        let file = File::open(path).map_err(SnapshotError::Read)?;
        let mut bytes = Vec::new();
        // The limit holds for the bytes read, not for the reported size: the file may grow meanwhile.
        let read = file
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(SnapshotError::Read)?;
        if read as u64 > max_bytes {
            return Err(SnapshotError::TooLarge { limit: max_bytes });
        }
        let text = String::from_utf8(bytes).map_err(|_| SnapshotError::NotUtf8)?;
        Ok(Self::from_text(text))
    }

    pub fn from_text(text: String) -> Self {
        let digest = digest(text.as_bytes());
        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        Self {
            text,
            digest,
            line_starts,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Over the raw bytes, a BOM included.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// `None` when the line does not exist, the column is past the end of the line, or it falls inside a character.
    pub fn byte_offset(&self, at: Position, encoding: PositionEncoding) -> Option<usize> {
        let line = usize::try_from(at.line).ok()?;
        let column = usize::try_from(at.character).ok()?;
        let start = *self.line_starts.get(line)?;
        let content = self.line_content(line)?;
        let within = match encoding {
            PositionEncoding::Utf8 => content.is_char_boundary(column).then_some(column),
            PositionEncoding::Utf16 => utf16_to_byte(content, column),
        }?;
        Some(start + within)
    }

    /// Where a range ends, for reading only: past the end of a line LSP means the end of that line. tsserver ends a file
    /// it was shown twice there.
    pub fn end_offset(&self, at: Position, encoding: PositionEncoding) -> Option<usize> {
        let exact = self.byte_offset(at, encoding);
        exact.or_else(|| {
            let line = usize::try_from(at.line).ok()?;
            let content = self.line_content(line)?;
            let length = match encoding {
                PositionEncoding::Utf8 => content.len(),
                PositionEncoding::Utf16 => content.encode_utf16().count(),
            };
            let past = usize::try_from(at.character).ok()? > length;
            past.then(|| self.line_starts[line] + content.len())
        })
    }

    /// Half-open byte range; `None` when either end is invalid or start > end.
    pub fn byte_range(&self, range: LspRange, encoding: PositionEncoding) -> Option<Range<usize>> {
        let start = self.byte_offset(range.start, encoding)?;
        let end = self.byte_offset(range.end, encoding)?;
        (start <= end).then_some(start..end)
    }

    /// The inverse of `byte_offset`. `None` when the offset is outside the text, inside a character or between \r and
    /// \n.
    pub fn position(&self, byte: usize, encoding: PositionEncoding) -> Option<Position> {
        let (line, before) = self.locate(byte)?;
        let column = match encoding {
            PositionEncoding::Utf8 => before.len(),
            PositionEncoding::Utf16 => before.chars().map(char::len_utf16).sum(),
        };
        Some(Position {
            line,
            character: u32::try_from(column).ok()?,
        })
    }

    /// Zero-based line and Unicode-scalar column, the coordinates the backend takes.
    pub fn scalar_position(&self, byte: usize) -> Option<(u32, u32)> {
        let (line, before) = self.locate(byte)?;
        Some((line, u32::try_from(before.chars().count()).ok()?))
    }

    /// One-based first and last line for display. A half-open range that ends at column 0 ends on the line before.
    pub fn display_lines(&self, range: &Range<usize>) -> Option<(u32, u32)> {
        let (first, _) = self.locate(range.start)?;
        let (last, before_end) = self.locate(range.end)?;
        if range.start > range.end {
            return None;
        }
        let ends_on_line_before = before_end.is_empty() && range.start < range.end;
        let last = if ends_on_line_before {
            last
        } else {
            last.checked_add(1)?
        };
        Some((first.checked_add(1)?, last))
    }

    pub fn slice(&self, range: &Range<usize>) -> Option<&str> {
        self.text.get(range.clone())
    }

    /// The line's text without its terminator. A `\r` that no `\n` follows is content.
    fn line_content(&self, line: usize) -> Option<&str> {
        let start = *self.line_starts.get(line)?;
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.text.len());
        let full = self.text.get(start..end)?;
        Some(match full.strip_suffix('\n') {
            Some(content) => content.strip_suffix('\r').unwrap_or(content),
            None => full,
        })
    }

    /// The zero-based line holding `byte`, and that line's text before it.
    fn locate(&self, byte: usize) -> Option<(u32, &str)> {
        let line = self
            .line_starts
            .partition_point(|start| *start <= byte)
            .checked_sub(1)?;
        let start = *self.line_starts.get(line)?;
        let before = self.line_content(line)?.get(..byte - start)?;
        Some((u32::try_from(line).ok()?, before))
    }
}

fn utf16_to_byte(content: &str, column: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, character) in content.char_indices() {
        if units >= column {
            return (units == column).then_some(byte);
        }
        units += character.len_utf16();
    }
    (units == column).then_some(content.len())
}

#[cfg(test)]
mod tests {
    use super::PositionEncoding::{Utf8, Utf16};
    use super::*;

    fn snapshot(text: &str) -> Snapshot {
        Snapshot::from_text(text.to_owned())
    }

    fn at(line: u32, character: u32) -> Position {
        Position { line, character }
    }

    #[test]
    fn columns_after_wide_characters_count_in_the_negotiated_encoding() {
        // `я` is 2 bytes and 1 unit, the crab 4 bytes and 2 units, so `x` is 6 bytes into its line.
        let file = snapshot("\nя🦀x");
        assert_eq!(file.byte_offset(at(1, 3), Utf16), Some(7));
        assert_eq!(file.byte_offset(at(1, 6), Utf8), Some(7));
        assert_eq!(file.scalar_position(7), Some((1, 2)));
    }

    #[test]
    fn a_column_inside_a_character_is_refused() {
        let file = snapshot("🦀x");
        assert_eq!(file.byte_offset(at(0, 1), Utf16), None);
        assert_eq!(file.byte_offset(at(0, 2), Utf8), None);
        assert_eq!(snapshot("🦀").byte_offset(at(0, 1), Utf16), None);
    }

    #[test]
    fn a_crlf_line_ends_before_its_carriage_return() {
        let file = snapshot("ab\r\ncd");
        for encoding in [Utf8, Utf16] {
            assert_eq!(file.byte_offset(at(0, 2), encoding), Some(2));
            assert_eq!(file.byte_offset(at(0, 3), encoding), None);
            assert_eq!(file.position(3, encoding), None);
            assert_eq!(file.byte_offset(at(1, 0), encoding), Some(4));
        }
    }

    #[test]
    fn a_range_may_end_behind_its_line_but_not_inside_a_character() {
        let file = snapshot("a🦀\r\nb");
        for (character, end) in [(3, Some(5)), (4, Some(5)), (99, Some(5)), (2, None)] {
            assert_eq!(file.end_offset(at(0, character), Utf16), end, "{character}");
        }
        assert_eq!(file.end_offset(at(1, 2), Utf8), Some(8));
        assert_eq!(file.end_offset(at(2, 0), Utf8), None);
    }

    #[test]
    fn a_carriage_return_without_a_newline_is_content() {
        assert_eq!(snapshot("a\rb\r").byte_offset(at(0, 4), Utf16), Some(4));
    }

    #[test]
    fn the_end_of_file_is_on_a_new_line_only_after_a_final_newline() {
        let open = snapshot("ab");
        assert_eq!(open.position(2, Utf16), Some(at(0, 2)));
        assert_eq!(open.byte_offset(at(1, 0), Utf16), None);
        let closed = snapshot("ab\n");
        assert_eq!(closed.position(3, Utf16), Some(at(1, 0)));
        assert_eq!(closed.byte_offset(at(1, 0), Utf16), Some(3));
        assert_eq!(closed.byte_offset(at(2, 0), Utf16), None);
        assert_eq!(closed.position(4, Utf16), None);
    }

    #[test]
    fn position_inverts_byte_offset_at_every_boundary() {
        let text = "\u{feff}fn я() {}\r\n\r\n\"🦀é\u{301}\" x\n\nконец";
        let file = snapshot(text);
        for encoding in [Utf8, Utf16] {
            for byte in 0..=text.len() {
                let addressable = text
                    .get(..byte)
                    .is_some_and(|before| !before.ends_with('\r'));
                let position = file.position(byte, encoding);
                assert_eq!(position.is_some(), addressable, "byte {byte}");
                if let Some(position) = position {
                    assert_eq!(file.byte_offset(position, encoding), Some(byte));
                }
            }
        }
    }

    #[test]
    fn a_reversed_range_is_refused() {
        let file = snapshot("abc");
        let reversed = LspRange {
            start: at(0, 2),
            end: at(0, 1),
        };
        assert_eq!(file.byte_range(reversed, Utf8), None);
        let empty = LspRange {
            start: at(0, 2),
            end: at(0, 2),
        };
        assert_eq!(file.byte_range(empty, Utf8), Some(2..2));
    }

    #[test]
    fn display_lines_leave_out_a_line_the_range_only_touches() {
        let file = snapshot("a\nb\nc");
        assert_eq!(file.display_lines(&(0..4)), Some((1, 2)));
        assert_eq!(file.display_lines(&(0..5)), Some((1, 3)));
        // An empty range at column 0 covers no earlier line.
        assert_eq!(file.display_lines(&(2..2)), Some((2, 2)));
        assert_eq!(file.display_lines(&(0..6)), None);
    }

    #[test]
    fn a_bom_counts_in_offsets_and_digest() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bom.rs");
        std::fs::write(&path, b"\xEF\xBB\xBFabc").unwrap();
        let file = Snapshot::read(&path, 6).unwrap();
        assert_eq!(file.text().len(), 6);
        assert_eq!(file.byte_offset(at(0, 1), Utf16), Some(3));
        assert_ne!(file.digest(), snapshot("abc").digest());
        // The published SHA-256 test vector for "abc".
        assert_eq!(
            snapshot("abc").digest(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_file_one_byte_over_the_limit_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file.rs");
        std::fs::write(&path, "abcd").unwrap();
        assert_eq!(Snapshot::read(&path, 4).unwrap().text(), "abcd");
        assert!(matches!(
            Snapshot::read(&path, 3),
            Err(SnapshotError::TooLarge { limit: 3 })
        ));
    }

    #[test]
    fn what_is_not_a_text_file_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        assert!(matches!(
            Snapshot::read(directory.path(), 10),
            Err(SnapshotError::NotAFile)
        ));
        let path = directory.path().join("binary");
        std::fs::write(&path, b"a\xFF").unwrap();
        assert!(matches!(
            Snapshot::read(&path, 10),
            Err(SnapshotError::NotUtf8)
        ));
    }
}
