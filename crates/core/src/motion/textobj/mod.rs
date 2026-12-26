//! Vim's character-wise text objects — `iw`/`aw`/`iW`/`aW`, `is`/`as`, the bracket blocks `i(`/`a(` (and
//! `{`/`[`/`<`), and the quotes `i"`/`a"` (and `'`/`` ` ``) — for both operator-pending and Visual mode.
//!
//! Each object is a port of the corresponding Neovim v0.12 routine (`current_word`, `current_sent`,
//! `current_block`, `current_quote` in `textobject.c`) onto ruse's flat byte buffer. The port keeps Vim's
//! cursor model rather than re-deriving the geometry, because the corner cases (#740, #751, #752, #753,
//! #703) all live in how Vim's position primitives step over a line break:
//!
//! - A position is a byte offset. A line's `NUL` slot (Vim's `col == STRLEN`) is the offset of its `\n`,
//!   or the buffer's content end for the last line. The terminating `\n` of a newline-ended buffer is the
//!   last line's terminator, not a phantom empty line (see [`motion::content_end`]).
//! - [`Buf::inc`] / [`Buf::dec`] / [`Buf::incl`] / [`Buf::decl`] are Vim's `inc`/`dec`/`incl`/`decl`,
//!   with the same return codes (`0` moved within the line, `2` landed on the `NUL`, `1` crossed a line,
//!   `-1` at a buffer edge).
//! - Character classes are Vim's (`cls()` over [`crate::chars::charclass::vim_class`], #1136), the same ones the
//!   `w`/`b`/`e` motions use, and a step crosses one grapheme cluster, as nvim's `inc()`/`dec()` do.
//!
//! An operator result is Vim's `(oap->start, cursor, oap->inclusive)`; [`op_span`] turns it into a byte
//! range and applies the exclusive-linewise rule. A Visual result is the new `(VIsual, cursor)` pair.
//! Bracket matching ignores quotes, as Vim's text objects do (`cpo` is forced to `%` there), but skips a
//! bracket escaped by an odd number of backslashes. Quote objects honour the default `quoteescape` (`\`).

use crate::motion::{self, Motion};

mod block;
mod quote;
mod sentence;
mod word;

use block::current_block;
use quote::current_quote;
use sentence::current_sent;
pub(crate) use sentence::{sentence_motion, sentence_motion_fails};
use word::{current_word, current_word_at};
/// The buffer seen through Vim's position primitives. `last` is the `NUL` slot of the last line.
/// Steps go through one [`motion::Steps`], so a walk finds and validates each line once, not once per
/// cluster (#1224).
struct Buf<'a> {
    b: &'a [u8],
    last: usize,
    steps: motion::Steps<'a>,
}

impl<'a> Buf<'a> {
    fn new(b: &'a [u8]) -> Self {
        Buf {
            b,
            last: motion::content_end(b),
            steps: motion::Steps::new(b),
        }
    }

    /// Whether `p` is a line's `NUL` slot (its newline, or the end of the last line).
    fn is_nul(&self, p: usize) -> bool {
        p >= self.last || self.b[p] == b'\n'
    }

    /// The byte under `p`, `0` on a `NUL` slot. Non-ASCII chars report their lead byte (`>= 0x80`), which is
    /// never one of the ASCII delimiters or blanks the objects test for.
    fn gchar(&self, p: usize) -> u8 {
        if self.is_nul(p) {
            0
        } else {
            self.b[p]
        }
    }

    fn col0(&self, p: usize) -> bool {
        p == 0 || self.b[p - 1] == b'\n'
    }

    fn line_start(&self, p: usize) -> usize {
        self.steps.line_start(p)
    }

    /// `p` sits at column 0 of an empty line.
    fn line_empty(&self, p: usize) -> bool {
        self.col0(p) && self.is_nul(p)
    }

    /// Whether the line holding `p` is an empty line (Vim `LINEEMPTY(lnum)`).
    fn line_of_is_empty(&self, p: usize) -> bool {
        self.line_empty(self.line_start(p))
    }

    fn is_last_line(&self, p: usize) -> bool {
        self.steps.line_end(p) >= self.last
    }

    /// Vim `inc`: one char forward; `2` when that lands on the `NUL`, `1` when it crosses into the next
    /// line, `-1` (no move) on the last line's `NUL`.
    fn inc(&self, p: &mut usize) -> i32 {
        if !self.is_nul(*p) {
            let q = self.steps.next(*p);
            *p = q;
            return if self.is_nul(q) { 2 } else { 0 };
        }
        if *p >= self.last {
            return -1;
        }
        *p += 1;
        1
    }

    /// Vim `dec`: one char back; at column 0 it moves to the previous line's `NUL` (`1`), `-1` at offset 0.
    fn dec(&self, p: &mut usize) -> i32 {
        if !self.col0(*p) {
            *p = self.steps.prev(*p);
            return 0;
        }
        if *p == 0 {
            return -1;
        }
        *p -= 1;
        1
    }

    /// Vim `incl`: [`Buf::inc`], skipping over a `NUL` it lands on.
    fn incl(&self, p: &mut usize) -> i32 {
        let r = self.inc(p);
        if r >= 1 && !self.col0(*p) {
            return self.inc(p);
        }
        r
    }

    /// Vim `decl`: [`Buf::dec`], skipping over the `NUL` of the line it crosses back into.
    fn decl(&self, p: &mut usize) -> i32 {
        let r = self.dec(p);
        if r == 1 && !self.col0(*p) {
            return self.dec(p);
        }
        r
    }

    /// Vim `oneleft`: one char left within the line; `false` at column 0.
    fn oneleft(&self, p: &mut usize) -> bool {
        if self.col0(*p) {
            return false;
        }
        *p = self.steps.prev(*p);
        true
    }

    /// Vim `inindent(extra)`: the line's leading blanks reach at least `col(p) + extra`.
    fn inindent(&self, p: usize, extra: usize) -> bool {
        let ls = self.line_start(p);
        let mut i = ls;
        while i < self.b.len() && is_white(self.b[i]) {
            i += 1;
        }
        i - ls >= p - ls + extra
    }

    /// Vim `cls()`: `0` for a blank or `NUL`, else the char's Vim class; for WORD objects (`big`) every
    /// non-blank is class `1`.
    fn cls(&self, p: usize, big: bool) -> u32 {
        if self.is_nul(p) {
            0
        } else {
            motion::char_cls(self.b, p, big)
        }
    }
}

fn is_white(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

// --- entry points --------------------------------------------------------------------------------------

fn delim(c: char) -> bool {
    c.is_ascii_graphic()
}

/// Dispatch a text-object motion to its Vim routine. `None` for a motion this module does not own
/// (paragraphs and tags live in `motion`) or an object that fails (Vim beeps and does nothing).
fn object(
    buf: &Buf,
    cursor: usize,
    visual: Option<usize>,
    m: Motion,
    count: u32,
) -> Option<(usize, usize, bool)> {
    match m {
        Motion::InnerWord => current_word(buf, cursor, visual, count, false, false),
        Motion::AWord => current_word(buf, cursor, visual, count, true, false),
        Motion::InnerBigWord => current_word(buf, cursor, visual, count, false, true),
        Motion::ABigWord => current_word(buf, cursor, visual, count, true, true),
        Motion::InnerSentence => current_sent(buf, cursor, visual, count, false),
        Motion::ASentence => current_sent(buf, cursor, visual, count, true),
        // Delimiters are printable ASCII (the input engine only produces those); a non-ASCII, NUL or
        // newline delimiter is no object — it would alias the `NUL` slot or a line break.
        Motion::Pair {
            open,
            close,
            around,
        } if delim(open) && delim(close) => {
            current_block(buf, cursor, visual, count, around, open as u8, close as u8)
        }
        Motion::Quote { ch, around } if delim(ch) => {
            current_quote(buf, cursor, visual, count, around, ch as u8)
        }
        _ => None,
    }
}

/// Where a failed word object (`aw`/`iw`/`aW`/`iW` under an operator, or in Visual with the anchor
/// `visual`) leaves the cursor, or `None` when it does not fail (#1089). In Visual the selection then
/// reaches that spot, as Vim keeps the moved cursor: `vaw` on a blank line selects to its end (#1111).
pub(crate) fn word_object_fails(
    b: &[u8],
    cursor: usize,
    visual: Option<usize>,
    m: Motion,
    count: u32,
) -> Option<usize> {
    let (include, big) = match m {
        Motion::InnerWord => (false, false),
        Motion::AWord => (true, false),
        Motion::InnerBigWord => (false, true),
        Motion::ABigWord => (true, true),
        _ => return None,
    };
    let buf = Buf::new(b);
    let cur = cursor.min(b.len()).min(buf.last);
    let visual = visual.map(|v| v.min(buf.last));
    current_word_at(&buf, cur, visual, count, include, big).err()
}

/// Whether a block, quote or sentence object (`i(`, `a"`, `is`) finds nothing to select from `cursor` under
/// an operator, where Vim beeps and cancels the operator (#1179). Word objects fail through
/// [`word_object_fails`], which also places the cursor.
pub(crate) fn object_fails(b: &[u8], cursor: usize, m: Motion, count: u32) -> bool {
    if !matches!(
        m,
        Motion::Pair { .. } | Motion::Quote { .. } | Motion::InnerSentence | Motion::ASentence
    ) {
        return false;
    }
    let buf = Buf::new(b);
    let cur = cursor.min(b.len()).min(buf.last);
    object(&buf, cur, None, m, count).is_none()
}

/// Whether `m` is one of the objects this module computes.
pub(crate) fn owns(m: Motion) -> bool {
    matches!(
        m,
        Motion::InnerWord
            | Motion::AWord
            | Motion::InnerBigWord
            | Motion::ABigWord
            | Motion::InnerSentence
            | Motion::ASentence
            | Motion::Pair { .. }
            | Motion::Quote { .. }
    )
}

/// The operator-pending object as Vim leaves it: a byte range `[s, e)` and whether it is EXCLUSIVE with
/// its end at a line start (the case Vim's exclusive-linewise rule reshapes). A failed object is the empty
/// range at the cursor; an object that selects nothing (`di(` on `()`) is the empty range at its start.
pub(crate) fn op_range(b: &[u8], cursor: usize, m: Motion, count: u32) -> (usize, usize, bool) {
    let cur = cursor.min(b.len());
    let buf = Buf::new(b);
    let cur = cur.min(buf.last);
    let Some((start, end, inclusive)) = object(&buf, cur, None, m, count) else {
        return (cur, cur, false);
    };
    let e = if inclusive && !buf.is_nul(end) {
        motion::next_grapheme(b, end)
    } else {
        end
    };
    if e <= start {
        return (start, start, false);
    }
    (start, e, !inclusive && buf.col0(e))
}

/// The operator span of an object: [`op_range`] reduced by the exclusive-linewise rule (an exclusive span
/// ending at a line start drops that line break, and goes linewise when it starts in the indent). Returns
/// `(s, e, linewise)`. The editor's operator path computes the same through `editor::op_span_full`.
#[cfg(test)]
pub(crate) fn op_span(b: &[u8], cursor: usize, m: Motion, count: u32) -> (usize, usize, bool) {
    let (s, e, exclusive_at_col0) = op_range(b, cursor, m, count);
    if exclusive_at_col0 {
        crate::editor::exclusive_linewise(b, s, e)
    } else {
        (s, e, false)
    }
}

/// Vi's `d` quirk (nvim `op_delete`): a charwise delete `[s, e)` spanning several lines, that starts in its
/// line's indent and leaves only blanks after its end, deletes whole lines instead. Returns `(s, e,
/// linewise)`; not applied to Visual deletes, `c` or `y`.
pub(crate) fn delete_reshape(b: &[u8], s: usize, e: usize) -> (usize, usize, bool) {
    let buf = Buf::new(b);
    if s >= e || e > buf.last || buf.line_start(e) == buf.line_start(s) {
        return (s, e, false);
    }
    let mut i = e;
    while !buf.is_nul(i) && is_white(b[i]) {
        i += 1;
    }
    if !buf.is_nul(i) || !buf.inindent(s, 0) {
        return (s, e, false);
    }
    let le = motion::line_end(b, e);
    (
        buf.line_start(s),
        if le < b.len() { le + 1 } else { le },
        true,
    )
}

/// The object applied to an active Visual selection (`anchor`..`cursor`): the new `(anchor, cursor)`, the
/// cursor on the last selected char. A repeated object extends the area (`viwiw`, `va(a(`, `visis`).
/// `None` when the object fails (the selection is left alone).
pub(crate) fn visual(
    b: &[u8],
    anchor: usize,
    cursor: usize,
    m: Motion,
    count: u32,
) -> Option<(usize, usize)> {
    let buf = Buf::new(b);
    let anchor = anchor.min(buf.last);
    let cursor = cursor.min(buf.last);
    let (a, c, _) = object(&buf, cursor, Some(anchor), m, count)?;
    Some((a, c))
}

#[cfg(test)]
mod tests;
