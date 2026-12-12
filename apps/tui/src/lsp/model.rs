//! The normalized Language Service model (F-014) — what the UI reads INSTEAD of raw LSP protocol
//! (acceptance: "Client UI never consumes raw LSP protocol"). A [`Diag`] is a byte-range diagnostic; the
//! protocol layer (`super::protocol`) converts LSP `publishDiagnostics` into these via [`lsp_pos_to_byte`].

/// Diagnostic severity, normalized from the LSP 1..=4 scale.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

impl Severity {
    /// Map the LSP `severity` field (1=Error … 4=Hint; absent defaults to Error, as most servers intend).
    pub fn from_lsp(n: Option<u8>) -> Severity {
        match n {
            Some(2) => Severity::Warning,
            Some(3) => Severity::Info,
            Some(4) => Severity::Hint,
            _ => Severity::Error,
        }
    }

    /// The LSP numeric severity (1=Error … 4=Hint) — the inverse of [`from_lsp`], for round-tripping a
    /// diagnostic back into a `codeAction` request's `context.diagnostics` (F-014).
    pub fn to_lsp(self) -> u8 {
        match self {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Info => 3,
            Severity::Hint => 4,
        }
    }
}

/// One diagnostic as a byte range in the buffer plus its severity and message — the UI-facing shape.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diag {
    pub start: usize,
    pub end: usize,
    pub severity: Severity,
    pub message: std::sync::Arc<str>,
}

/// `(errors, warnings)` counts for the status line.
pub fn counts(diags: &[Diag]) -> (usize, usize) {
    let errors = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = diags
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    (errors, warnings)
}

/// Convert an LSP `(line, character)` position to a byte offset in `bytes`. LSP positions are **UTF-16**:
/// `line` is 0-based; `character` counts UTF-16 code units from the line start (an astral-plane char like an
/// emoji is 2 units). Clamps to the line end when `character` runs past it, and to EOF for a missing line.
///
/// Only the target line is decoded, and an ill-formed UTF-8 sequence counts as the one U+FFFD that
/// `String::from_utf8_lossy` puts in the text the server receives, so bytes on other lines never change
/// the result. One call scans to the line start; to map many positions against one buffer, index it once
/// with [`LineStarts`].
pub fn lsp_pos_to_byte(bytes: &[u8], line: u32, character: u32) -> usize {
    // Walk to the start of `line`.
    let mut idx = 0usize;
    for _ in 0..line {
        match bytes[idx..].iter().position(|&b| b == b'\n') {
            Some(p) => idx += p + 1,
            None => return bytes.len(), // the requested line is past EOF
        }
    }
    column_to_byte(bytes, idx, character)
}

/// One buffer's positions mapped through the line starts its core snapshot carries (D-080), so each LSP
/// position maps in O(line) with no scan of the buffer: a server reply carrying N positions (diagnostics, a
/// format or workspace edit) costs O(N x line) rather than O(N x file).
pub struct LineStarts<'a> {
    snap: &'a ruse_core::DocumentSnapshot,
}

impl<'a> LineStarts<'a> {
    /// Map positions against `snap`, the text the reply applies to.
    pub fn new(snap: &'a ruse_core::DocumentSnapshot) -> Self {
        LineStarts { snap }
    }

    /// [`lsp_pos_to_byte`] against the snapshot.
    pub fn lsp_pos_to_byte(&self, line: u32, character: u32) -> usize {
        let line = line as usize;
        if line < self.snap.line_count() {
            column_to_byte(
                self.snap.bytes(),
                self.snap.nth_line_start(line).0,
                character,
            )
        } else {
            self.snap.len()
        }
    }
}

/// The byte offset `character` UTF-16 units into the line starting at `start`, clamped to the line end.
/// Decodes only that line; each ill-formed UTF-8 sequence counts as one unit (its U+FFFD in the lossy
/// text) and a column at it maps to its first byte.
fn column_to_byte(bytes: &[u8], start: usize, character: u32) -> usize {
    let end = bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |p| start + p);
    let mut units = 0u32;
    let mut at = start;
    for chunk in bytes[start..end].utf8_chunks() {
        for (off, ch) in chunk.valid().char_indices() {
            if units >= character {
                return at + off;
            }
            units += ch.len_utf16() as u32;
        }
        at += chunk.valid().len();
        if !chunk.invalid().is_empty() {
            if units >= character {
                return at;
            }
            units += 1;
            at += chunk.invalid().len();
        }
    }
    end
}

/// Convert a byte offset to an LSP `(line, character)` position — the inverse of [`lsp_pos_to_byte`]. `line`
/// is 0-based; `character` counts UTF-16 code units from the line start, with each ill-formed UTF-8
/// sequence counted as one unit (its U+FFFD in the lossy text the server holds). Used to send the cursor
/// position on hover / goto requests.
pub fn byte_to_lsp_pos(bytes: &[u8], byte: usize) -> (u32, u32) {
    let byte = byte.min(bytes.len());
    let line = ruse_core::pos::count_newlines(&bytes[..byte]) as u32;
    let line_start = bytes[..byte]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let character = bytes[line_start..byte]
        .utf8_chunks()
        .map(|chunk| {
            let valid: u32 = chunk.valid().chars().map(|c| c.len_utf16() as u32).sum();
            valid + u32::from(!chunk.invalid().is_empty())
        })
        .sum();
    (line, character)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_pos_round_trips_with_lsp_pos() {
        // Round-trip byte → (line,char) → byte at char boundaries across ASCII / multibyte / astral.
        let b = "let x = é;\n한 z\n😀!".as_bytes();
        for &byte in &[0usize, 3, 8, 10, 11, 15] {
            // Only check byte offsets that sit on a char boundary.
            if b.get(byte).is_none_or(|&c| c & 0xC0 != 0x80) {
                let (l, c) = byte_to_lsp_pos(b, byte);
                assert_eq!(lsp_pos_to_byte(b, l, c), byte, "round-trip at byte {byte}");
            }
        }
    }

    #[test]
    fn pos_maps_ascii_and_multibyte_and_astral() {
        // "let x = é;\n😀 next" — line 0 has a 2-byte é; line 1 starts with a 4-byte / 2-utf16-unit emoji.
        let b = "let x = é;\n😀 next".as_bytes();
        assert_eq!(lsp_pos_to_byte(b, 0, 0), 0); // start
        assert_eq!(lsp_pos_to_byte(b, 0, 8), 8); // the é is at utf16 col 8 (byte 8)
                                                 // After é (1 utf16 unit): col 9 → the ';' just after é. é is 2 bytes, so byte 10.
        assert_eq!(lsp_pos_to_byte(b, 0, 9), 10);
        // Line 1 col 0 = the emoji's first byte (right after the '\n').
        let nl = b.iter().position(|&c| c == b'\n').unwrap();
        assert_eq!(lsp_pos_to_byte(b, 1, 0), nl + 1);
        // The emoji is 2 UTF-16 units → col 2 lands just after it (the space), byte nl+1+4.
        assert_eq!(lsp_pos_to_byte(b, 1, 2), nl + 1 + 4);
    }

    #[test]
    fn pos_clamps_past_line_end_and_eof() {
        let b = b"ab\ncd";
        assert_eq!(lsp_pos_to_byte(b, 0, 99), 2); // clamp to end of line 0 (the '\n')
        assert_eq!(lsp_pos_to_byte(b, 5, 0), b.len()); // line past EOF → buffer end
    }

    /// Every byte offset where the lossy decode of `b` has a boundary: each valid char's first byte, each
    /// ill-formed sequence's first byte, and the buffer end.
    fn unit_boundaries(b: &[u8]) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = 0;
        for chunk in b.utf8_chunks() {
            out.extend(chunk.valid().char_indices().map(|(i, _)| at + i));
            at += chunk.valid().len();
            if !chunk.invalid().is_empty() {
                out.push(at);
                at += chunk.invalid().len();
            }
        }
        out.push(b.len());
        out
    }

    #[test]
    fn invalid_byte_on_a_later_line_leaves_earlier_lines_alone() {
        // #1935: one ill-formed byte later in the file used to make every earlier position map to its
        // line start, turning a format edit (0,2)-(0,4) into a zero-width insert at column 0.
        let b = b"abcdef\nxyz\n\xff\n";
        assert_eq!(lsp_pos_to_byte(b, 0, 2), 2);
        assert_eq!(lsp_pos_to_byte(b, 0, 4), 4);
        assert_eq!(lsp_pos_to_byte(b, 1, 3), 10);
        assert_eq!(byte_to_lsp_pos(b, 4), (0, 4));
    }

    #[test]
    fn invalid_byte_before_the_target_line_is_ignored() {
        let b = b"\xff\xfe\nab\xc3\xa9c";
        assert_eq!(lsp_pos_to_byte(b, 1, 3), 7); // after `é`, at `c`
        assert_eq!(byte_to_lsp_pos(b, 7), (1, 3));
    }

    #[test]
    fn invalid_sequence_on_the_target_line_counts_as_one_unit() {
        // `a`, the truncated sequence E2 82 (one U+FFFD in the lossy text), a lone FF (another), then `b`.
        let b = b"a\xe2\x82\xffb\n";
        let lossy = String::from_utf8_lossy(b);
        assert_eq!(lossy, "a\u{FFFD}\u{FFFD}b\n");
        assert_eq!(lsp_pos_to_byte(b, 0, 1), 1); // the first U+FFFD starts at E2
        assert_eq!(lsp_pos_to_byte(b, 0, 2), 3); // the second at FF
        assert_eq!(lsp_pos_to_byte(b, 0, 3), 4); // `b`
        assert_eq!(lsp_pos_to_byte(b, 0, 9), 5); // clamp to the line end
        assert_eq!(byte_to_lsp_pos(b, 3), (0, 2));
        assert_eq!(byte_to_lsp_pos(b, 4), (0, 3));
    }

    #[test]
    fn line_starts_maps_like_the_single_call() {
        let b = &[b"x\xff\n".as_slice(), "😀 y\n\nlast".as_bytes()].concat();
        let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, b.clone()).snapshot();
        let idx = LineStarts::new(&snap);
        for line in 0..6 {
            for ch in 0..8 {
                assert_eq!(
                    idx.lsp_pos_to_byte(line, ch),
                    lsp_pos_to_byte(b, line, ch),
                    "({line},{ch})"
                );
            }
        }
    }

    proptest::proptest! {
        /// Over arbitrary bytes: at every boundary of the lossy decode, `byte_to_lsp_pos` agrees with the
        /// UTF-16 position in the lossy text the server receives, and `lsp_pos_to_byte` (single call and
        /// indexed) maps it back to the same byte.
        #[test]
        fn positions_round_trip_and_match_the_lossy_text(
            b in proptest::collection::vec(
                proptest::prop_oneof![
                    proptest::prelude::Just(b'\n'),
                    proptest::prelude::Just(b'a'),
                    0x80u8..=0xff,
                    proptest::prelude::any::<u8>(),
                ],
                0..48,
            )
        ) {
            let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, b.clone()).snapshot();
            let idx = LineStarts::new(&snap);
            for at in unit_boundaries(&b) {
                let lossy = String::from_utf8_lossy(&b[..at]);
                let line = lossy.matches('\n').count() as u32;
                let tail = lossy.rsplit('\n').next().unwrap_or("");
                let ch = tail.encode_utf16().count() as u32;
                proptest::prop_assert_eq!(byte_to_lsp_pos(&b, at), (line, ch), "byte {}", at);
                proptest::prop_assert_eq!(lsp_pos_to_byte(&b, line, ch), at, "byte {}", at);
                proptest::prop_assert_eq!(idx.lsp_pos_to_byte(line, ch), at, "byte {}", at);
            }
        }
    }

    #[test]
    fn counts_split_by_severity() {
        let d = |sev| Diag {
            start: 0,
            end: 1,
            severity: sev,
            message: "".into(),
        };
        let v = vec![d(Severity::Error), d(Severity::Warning), d(Severity::Error)];
        assert_eq!(counts(&v), (2, 1));
    }
}
