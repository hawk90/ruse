//! The word or keyword under or before the cursor: `*` / `#`, `<cword>` / `<cWORD>`, the completion base.

use super::boundary::{at_bol, at_nul, snap, Steps};
use super::word::cluster_class;

/// The keyword span under (or, failing that, forward on the current line from) the cursor — Vim `*`/`#`/
/// `gd` (nvim's `find_ident_at_pos`). A keyword is a run of characters of one Vim class of 2 or more
/// ([`crate::chars::charclass::vim_class`]), so "API를" holds two keywords, "API" and "를", as for nvim (#745).
/// The text is walked by grapheme cluster, each of the class of its base char (nvim's `mb_get_class` on a
/// char with its composing chars, #2494): a combining mark after `.` is punctuation with it, not a keyword
/// of its own. Returns `None` when the current line has no keyword at or after the cursor.
pub(crate) fn word_under_cursor(b: &[u8], cur: usize) -> Option<(usize, usize)> {
    use crate::chars::charclass::WORD;
    if b.is_empty() {
        return None;
    }
    // The cells of the line, a byte that is not UTF-8 one cell with its Latin-1 class (#1243).
    let class = |p: usize| cluster_class(b, p);
    let steps = Steps::new(b);
    // 1. The first keyword cell at or after the cursor, on its line.
    let mut at = snap(b, cur.min(b.len() - 1));
    while class(at) < WORD {
        if at_nul(b, at) {
            return None;
        }
        at = steps.next(at);
    }
    let this = class(at);
    // 2. Back to the start of the run of that class, 3. on to its end.
    let mut start = at;
    while !at_bol(b, start) && class(steps.prev(start)) == this {
        start = steps.prev(start);
    }
    let mut end = at;
    while !at_nul(b, end) && class(end) == this {
        end = steps.next(end);
    }
    Some((start, end))
}

/// The `<cword>` (`big == false`) or `<cWORD>` (`big == true`) span under the cursor — the buffer text
/// Vim's command-line `c_CTRL-R_CTRL-W` / `c_CTRL-R_CTRL-A` splice at the cmdline caret, and `:rename`'s
/// default (`:help c_CTRL-R_CTRL-W`, `:help expand()` `<cword>`/`<cWORD>`): nvim's `find_ident_at_pos`
/// with `FIND_IDENT|FIND_STRING` and with `FIND_STRING`. A cell's class is Vim's class of its base char
/// ([`crate::chars::charclass::vim_class`], a byte that is not UTF-8 its Latin-1 char's), the one rule `*` reads
/// (#2494): "API를" holds the keywords "API" and "를".
///
/// `<cword>`: the keyword under or forward on the line from the cursor ([`word_under_cursor`], Vim `*`);
/// when the rest of the line has none, the non-blank run from the first non-blank at or after the cursor,
/// back to where the class changes and on to a blank — so `C-r C-w` on `foo ...` at the first `.` yields
/// `...`, where `*` bells.
///
/// `<cWORD>`: from the first non-blank at or after the cursor, the run of non-blank cells.
///
/// A blank is a cell of class 0: a space, a tab, U+00A0, U+3000 (nvim 0.13.0 skips them all before the
/// run: `"　..."` gives `...`). Returns `None` when the rest of the line (from the cursor) is blank.
/// Verified against nvim v0.13.0 (`tools/parity/fixtures/nvim/i2494.jsonl`).
pub(crate) fn cword_under_cursor(b: &[u8], cur: usize, big: bool) -> Option<(usize, usize)> {
    if b.is_empty() {
        return None;
    }
    if !big {
        if let Some(span) = word_under_cursor(b, cur) {
            return Some(span);
        }
    }
    let class = |p: usize| cluster_class(b, p);
    let steps = Steps::new(b);
    // 1. The first cell at or after the cursor that is not blank.
    let mut at = snap(b, cur.min(b.len() - 1));
    while !at_nul(b, at) && class(at) == 0 {
        at = steps.next(at);
    }
    let this = class(at);
    if this == 0 {
        return None;
    }
    // 2. Back to a blank; with `FIND_IDENT` (`<cword>`) also to a change of class.
    let mut start = at;
    while !at_bol(b, start) {
        let c = class(steps.prev(start));
        if c == 0 || (!big && c != this) {
            break;
        }
        start = steps.prev(start);
    }
    // 3. On to a blank.
    let mut end = at;
    while class(end) != 0 {
        end = steps.next(end);
    }
    Some((start, end))
}

/// [`cword_under_cursor`] for a frontend that cuts its own text (snippet `TM_CURRENT_WORD`, #2494): the
/// `<cword>` (`big == false`) or `<cWORD>` span of `b` at `cur`, as byte positions.
#[must_use]
pub fn cword_span(
    b: &[u8],
    cur: crate::BytePos,
    big: bool,
) -> Option<std::ops::Range<crate::BytePos>> {
    cword_under_cursor(b, cur.0, big).map(|(s, e)| crate::BytePos(s)..crate::BytePos(e))
}

/// The keyword (Word-class run) ending exactly AT the caret — the "base" Vim's insert-mode keyword
/// completion (`i_CTRL-N` / `i_CTRL-P`) matches against. Returns `(start, base)`: `start` is the byte
/// offset where the run begins, `base` its text (empty, with `start == cur`, when the char before the
/// caret is not keyword-class or the caret is at a line/buffer start). A keyword is a run of grapheme
/// clusters of one Vim class of 2 or more ([`crate::chars::charclass::vim_class`]), as nvim's
/// `get_normal_compl_info` reads it, so the base of "API를" is "를" (#1136).
pub(crate) fn keyword_before_cursor(b: &[u8], cur: usize) -> (usize, &[u8]) {
    let cur = cur.min(b.len());
    let steps = Steps::new(b);
    let mut start = cur;
    let mut class = None;
    while !at_bol(b, start) {
        let p = steps.prev(start);
        let k = cluster_class(b, p);
        if k < crate::chars::charclass::WORD || class.is_some_and(|c| c != k) {
            break;
        }
        class = Some(k);
        start = p;
    }
    (start, &b[start..cur])
}

/// Where the run of keyword chars ending AT the caret starts: nvim's `match(line_to_cursor, '\k*$')`, the
/// word boundary `vim.lsp.completion` filters and replaces by when an item has no `textEdit` (#2338). A
/// keyword char is one of Vim class 2 or more ([`crate::chars::charclass::vim_class`]), read per grapheme
/// cluster (a composing char goes with its base) and, for a byte that is not UTF-8, by its Latin-1 char
/// (#1243). Unlike [`keyword_before_cursor`] (`i_CTRL-N`'s base) the run does not stop where the class
/// changes: `\k` matches the whole of "API를". `cur` when the char before the caret is not a keyword
/// char or the caret is at a line start. The result is a char boundary.
#[must_use]
pub fn keyword_run_start(b: &[u8], cur: crate::BytePos) -> crate::BytePos {
    let cur = cur.0.min(b.len());
    let steps = Steps::new(b);
    let mut start = cur;
    while !at_bol(b, start) {
        let p = steps.prev(start);
        if cluster_class(b, p) < crate::chars::charclass::WORD {
            break;
        }
        start = p;
    }
    crate::BytePos(start)
}

#[cfg(test)]
mod keyword_run_tests {
    use super::keyword_run_start;
    use crate::BytePos;

    /// Ground truth, nvim 0.13.0 (`nvim --clean --headless -l`, `vim.fn.match(s, '\k*$')`, the boundary
    /// `vim.lsp.completion` reads, #2338): the byte where the keyword run before the end of `s` starts.
    #[test]
    fn keyword_run_start_matches_nvim() {
        for (s, want) in [
            ("foo.한글".as_bytes(), 4),
            ("let x = 변수".as_bytes(), 8),
            ("API를".as_bytes(), 0),
            ("x = café".as_bytes(), 4),
            ("ab×".as_bytes(), 0),
            ("a÷b".as_bytes(), 0),
            ("日本語テキスト".as_bytes(), 0),
            ("x = foo_bar1".as_bytes(), 4),
            ("x =  ".as_bytes(), 5),
            ("a.µs".as_bytes(), 2),
            ("x 😀a".as_bytes(), 2),
            ("x=αβγ".as_bytes(), 2),
            ("a·b".as_bytes(), 3),
            ("a\u{a0}b".as_bytes(), 3),
            ("x e\u{301}".as_bytes(), 2),
            ("x \u{301}a".as_bytes(), 4),
            (b"x a\xffb".as_slice(), 2),
            (b"x \xffb".as_slice(), 2),
            ("x \u{200b}b".as_bytes(), 5),
            ("x a\u{fe0f}".as_bytes(), 2),
            ("x 👍🏽".as_bytes(), 2),
        ] {
            assert_eq!(
                keyword_run_start(s, BytePos(s.len())).0,
                want,
                "{:?}",
                String::from_utf8_lossy(s)
            );
        }
        // A line start ends the run; the caret inside the text reads only what is before it.
        assert_eq!(keyword_run_start(b"ab\ncd", BytePos(5)), BytePos(3));
        assert_eq!(keyword_run_start(b"ab\ncd", BytePos(3)), BytePos(3));
        assert_eq!(keyword_run_start(b"abc def", BytePos(2)), BytePos(0));
        assert_eq!(keyword_run_start(b"", BytePos(0)), BytePos(0));
    }
}
