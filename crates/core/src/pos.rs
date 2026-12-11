//! Typed positions and the document revision stamp.
//!
//! Enforces **INV-POS-TYPED**: byte / char / grapheme / screen-cell coordinates are distinct types
//! and are never interchanged as bare `usize`. The **canonical** unit is the byte (RFC-0008); the
//! other units are *resolutions* of a byte position via the coordinate layer. All four axes resolve
//! here: byte↔char, byte↔**grapheme** (UAX#29 clusters, `unicode-segmentation`), and byte→**cell**
//! (wcwidth via `unicode-width`, tab-aware). The four are distinct types and never interchanged as bare
//! `usize`, per F-002 ("distinct types, not interchanged").

use crate::cells::Tabs;

/// A strictly-monotonic per-Document version stamp (**INV-TXN**, RFC-0007 §2).
///
/// Opaque and comparable; it is **not** a wall clock and **not** a tree position. *Every* apply —
/// including an undo's inverse — increases it (persistence-and-recovery §1), so "is the buffer
/// modified?" is answered by undo-node identity, never by comparing revision magnitudes.
///
/// **Scope: one [`DocumentId`](crate::DocumentId)**: never reused, and it continues across
/// `Document::replacing`, so `(id, revision)` names one text for the whole session (RFC-0040 R1). It
/// appears in RJ01 records, scoped there to one journal (D-064).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Revision(pub u64);

impl Revision {
    /// The revision of a freshly-created, unedited document.
    pub const ZERO: Revision = Revision(0);

    /// The successor revision. Applying a transaction moves `r -> r.next()`.
    #[must_use]
    pub fn next(self) -> Revision {
        Revision(self.0 + 1)
    }
}

/// A gap position measured in **bytes** — the canonical unit (RFC-0008; anchor-store "Offset").
///
/// Half-open over an `N`-byte document: `0` is the gap before the first byte, `N` the gap after the
/// last. A position sits *between* two bytes, which is what lets an anchor cling to one side (bias).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct BytePos(pub usize);

/// A position measured in Unicode scalar values (`char`s). Distinct from [`BytePos`] (INV-POS-TYPED).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct CharPos(pub usize);

/// A position measured in grapheme clusters (user-perceived characters), resolved via UAX#29
/// ([`byte_to_grapheme`]). Distinct from bytes/chars (INV-POS-TYPED, F-002): `👨‍👩‍👧` is many bytes and
/// several `char`s but one grapheme.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct GraphemePos(pub usize);

/// A terminal screen column (display cell), resolved wcwidth-style via [`byte_to_cell`]. Distinct
/// again: a wide CJK glyph is one grapheme but two cells; a combining mark is zero.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct CellCol(pub usize);

/// Convert a byte position to a char position over UTF-8 `text` — counts `char`s in `text[..b]`.
///
/// `b` must be a char boundary and within `text` (a caller-side INV-POS-TYPED discipline); this
/// asserts both in debug builds rather than returning a silently wrong count.
#[must_use]
pub fn byte_to_char(text: &str, b: BytePos) -> CharPos {
    debug_assert!(
        b.0 <= text.len() && text.is_char_boundary(b.0),
        "byte pos not on a char boundary"
    );
    CharPos(text[..b.0].chars().count())
}

/// Convert a char position to a byte position over UTF-8 `text`. Clamps to `text.len()` if `c` is past
/// the end (an empty tail), matching how an end-of-document coordinate resolves.
#[must_use]
pub fn char_to_byte(text: &str, c: CharPos) -> BytePos {
    match text.char_indices().nth(c.0) {
        Some((byte, _)) => BytePos(byte),
        None => BytePos(text.len()),
    }
}

/// Resolve a byte position to a **grapheme-cluster** position — the count of UAX#29 extended grapheme
/// clusters in `text[..b]` (F-002). This is what "column 3" means to a user: three user-perceived
/// characters, however many bytes or `char`s each took. `b` must be on a char boundary.
#[must_use]
pub fn byte_to_grapheme(text: &str, b: BytePos) -> GraphemePos {
    use unicode_segmentation::UnicodeSegmentation;
    debug_assert!(
        b.0 <= text.len() && text.is_char_boundary(b.0),
        "byte pos not on a char boundary"
    );
    GraphemePos(text[..b.0].graphemes(true).count())
}

/// Resolve a grapheme-cluster position back to a byte position; clamps to `text.len()` past the end.
#[must_use]
pub fn grapheme_to_byte(text: &str, g: GraphemePos) -> BytePos {
    use unicode_segmentation::UnicodeSegmentation;
    match text.grapheme_indices(true).nth(g.0) {
        Some((byte, _)) => BytePos(byte),
        None => BytePos(text.len()),
    }
}

/// The **display cell column** just before byte position `b` (F-002): the summed terminal width of
/// `text[..b]`, where a wide/CJK glyph is 2 cells, a zero-width combining mark 0, and a tab advances
/// to its next stop (`'tabstop'`/`'vartabstop'`). This is the coordinate the renderer places the cursor at — distinct
/// from the grapheme count (`宽` is one grapheme but two cells).
#[must_use]
pub fn byte_to_cell(text: &str, b: BytePos, tab_width: impl Into<Tabs>) -> CellCol {
    let tab_width: Tabs = tab_width.into();
    use unicode_width::UnicodeWidthChar;
    debug_assert!(
        b.0 <= text.len() && text.is_char_boundary(b.0),
        "byte pos not on a char boundary"
    );
    let mut col = 0usize;
    for ch in text[..b.0].chars() {
        col += match ch {
            '\t' => tab_width.padding(col),
            c => c.width().unwrap_or(0),
        };
    }
    CellCol(col)
}

// --- Line math over raw bytes ------------------------------------------------------------------------
// The single home for "where do lines start / which row is this byte on". These are byte-oriented (line
// breaks are `\n`, columns are the caller's business — byte vs char vs cell) so both the core and the
// frontend share ONE implementation instead of each re-scanning for newlines.

/// The number of `\n` in `bytes` — the one home for the newline count the core and frontend share.
/// Written as a WRAPPING fold rather than `filter(..).count()`: under `overflow-checks` (#899 measured
/// release with them on) `count()`'s checked running sum blocks vectorisation and made
/// `line_math/line_of_end` ~2.7x slower. The total is bounded by `bytes.len()`, so the wrapping add can
/// never actually wrap — the same count in every profile, minus the impossible-overflow branch.
#[must_use]
pub fn count_newlines(bytes: &[u8]) -> usize {
    scan_meter::scanned(bytes.len());
    bytes
        .iter()
        .fold(0usize, |n, &b| n.wrapping_add(usize::from(b == b'\n')))
}

/// A debug-build tally of the whole-text work behind a key, so a test can hold a key path to the line
/// index (RFC-0042 R1, #2183): the bytes the newline scans read ([`count_newlines`], which every line
/// helper here goes through), the line-start lists built from the text rather than carried
/// ([`crate::Document::line_starts`]), and the texts an edit built ([`crate::EditList::apply_to`], one
/// per applied change in a flat buffer). Kept per thread, so parallel tests do not mix; a release build
/// counts nothing and [`scan_meter::take`] reads zero.
pub mod scan_meter {
    /// What [`take`] read.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Tally {
        /// Bytes read by newline scans.
        pub scanned: usize,
        /// Line-start lists built by scanning the whole text.
        pub line_lists: usize,
        /// Whole texts built by applying an edit list.
        pub texts: usize,
    }

    #[cfg(debug_assertions)]
    thread_local! {
        static TALLY: std::cell::Cell<Tally> = const {
            std::cell::Cell::new(Tally {
                scanned: 0,
                line_lists: 0,
                texts: 0,
            })
        };
    }

    #[cfg(debug_assertions)]
    fn add(f: impl FnOnce(&mut Tally)) {
        TALLY.with(|t| {
            let mut v = t.get();
            f(&mut v);
            t.set(v);
        });
    }

    #[cfg(not(debug_assertions))]
    fn add(_: impl FnOnce(&mut Tally)) {}

    /// The tally since the last call on this thread, which starts a new one.
    #[must_use]
    pub fn take() -> Tally {
        #[cfg(debug_assertions)]
        return TALLY.with(std::cell::Cell::take);
        #[cfg(not(debug_assertions))]
        Tally::default()
    }

    pub(crate) fn scanned(n: usize) {
        add(|t| t.scanned = t.scanned.saturating_add(n));
    }

    pub(crate) fn line_list() {
        add(|t| t.line_lists += 1);
    }

    pub(crate) fn text() {
        add(|t| t.texts += 1);
    }
}

/// The 0-based row of `at` — the number of `\n` before it.
#[must_use]
pub fn line_of(bytes: &[u8], at: BytePos) -> usize {
    raw::line_of(bytes, at.0)
}

/// Where the line CONTAINING `at` starts (just after the previous `\n`, or 0).
#[must_use]
pub fn line_start(bytes: &[u8], at: BytePos) -> BytePos {
    BytePos(raw::line_start(bytes, at.0))
}

/// Where the line CONTAINING `at` ends (at the next `\n`, or the buffer end).
#[must_use]
pub fn line_end(bytes: &[u8], at: BytePos) -> BytePos {
    BytePos(raw::line_end(bytes, at.0))
}

/// Where the 0-based `line`-th line starts (clamped to `bytes.len()`).
#[must_use]
pub fn nth_line_start(bytes: &[u8], line: usize) -> BytePos {
    BytePos(raw::nth_line_start(bytes, line))
}

/// The line math over bare byte offsets, for the core's own single-unit arithmetic (motions, operators,
/// the undo cursor, the anchor sweep). It is inside the crate boundary, so it stays untyped (RFC-0022
/// rule 1); the `pub` functions above are the typed face a frontend calls.
pub(crate) mod raw {
    use super::count_newlines;

    /// The 0-based row of `byte` — the number of `\n` before it.
    #[must_use]
    pub(crate) fn line_of(bytes: &[u8], byte: usize) -> usize {
        count_newlines(&bytes[..byte.min(bytes.len())])
    }

    /// The byte offset where the line CONTAINING `byte` starts (just after the previous `\n`, or 0).
    #[must_use]
    pub(crate) fn line_start(bytes: &[u8], byte: usize) -> usize {
        bytes[..byte.min(bytes.len())]
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |i| i + 1)
    }

    /// The byte offset where the line CONTAINING `byte` ends (at the next `\n`, or the buffer end).
    #[must_use]
    pub(crate) fn line_end(bytes: &[u8], byte: usize) -> usize {
        let p = byte.min(bytes.len());
        bytes[p..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(bytes.len(), |i| p + i)
    }

    /// The byte offset where the 0-based `line`-th line starts (clamped to `bytes.len()`).
    #[must_use]
    pub(crate) fn nth_line_start(bytes: &[u8], line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        // Whole chunks are skipped by the vectorised [`count_newlines`]; only the chunk holding the
        // `line`-th newline is walked byte by byte (#1257: an Ex line command looks lines up per call).
        const CHUNK: usize = 512;
        let mut seen = 0;
        for (k, chunk) in bytes.chunks(CHUNK).enumerate() {
            let n = count_newlines(chunk);
            if seen + n < line {
                seen += n;
                continue;
            }
            for (i, &b) in chunk.iter().enumerate() {
                if b == b'\n' {
                    seen += 1;
                    if seen == line {
                        return k * CHUNK + i + 1;
                    }
                }
            }
        }
        bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_count_treats_a_zwj_emoji_as_one() {
        // A family emoji is 4 scalar values joined by ZWJ — many chars, ONE user-perceived character.
        let fam = "👨\u{200D}👩\u{200D}👧";
        assert!(fam.chars().count() > 1);
        assert_eq!(byte_to_grapheme(fam, BytePos(fam.len())), GraphemePos(1));
        // And a base letter + combining acute is one grapheme too.
        let combining = "e\u{0301}"; // é as e + U+0301
        assert_eq!(
            byte_to_grapheme(combining, BytePos(combining.len())),
            GraphemePos(1)
        );
    }

    #[test]
    fn grapheme_and_byte_round_trip_across_clusters() {
        let s = "a👨\u{200D}👩b"; // 'a', a ZWJ pair, 'b' = 3 graphemes
        assert_eq!(byte_to_grapheme(s, BytePos(s.len())), GraphemePos(3));
        // The 2nd grapheme (index 1) starts right after 'a'.
        assert_eq!(grapheme_to_byte(s, GraphemePos(1)), BytePos(1));
        // Round-trip: grapheme 2 -> byte -> grapheme.
        let b = grapheme_to_byte(s, GraphemePos(2));
        assert_eq!(byte_to_grapheme(s, b), GraphemePos(2));
    }

    #[test]
    fn cell_width_is_wide_for_cjk_zero_for_combining_and_expands_tabs() {
        // Wide CJK glyph = 2 cells (one grapheme).
        assert_eq!(byte_to_cell("宽", BytePos("宽".len()), 4), CellCol(2));
        // Base + combining mark = 1 cell (the mark is zero-width).
        let combining = "e\u{0301}";
        assert_eq!(
            byte_to_cell(combining, BytePos(combining.len()), 4),
            CellCol(1)
        );
        // Tab advances to the next stop: after "ab" (col 2) a tab jumps to col 4 (width 2).
        assert_eq!(byte_to_cell("ab\t", BytePos(3), 4), CellCol(4));
        // A tab at col 0 fills a whole stop.
        assert_eq!(byte_to_cell("\t", BytePos(1), 4), CellCol(4));
    }

    #[test]
    fn ascii_coords_are_unchanged() {
        let s = "hello";
        assert_eq!(byte_to_grapheme(s, BytePos(3)), GraphemePos(3));
        assert_eq!(byte_to_cell(s, BytePos(3), 4), CellCol(3));
    }
}
