//! REP (`CSI Ps b`, ECMA-48 8.3.103, #1844): repeat the last graphic char printed. As in libvterm (nvim
//! 0.12.6 `:terminal`) the char is the last one printed whatever came between (a CR, a cursor move, another
//! control), with its combining marks and as the charset mapped it; the copies take the current pen, write
//! over the line without IRM's insert, and stop at the right margin instead of wrapping, arming the pending
//! wrap there as a printable would. A combining mark after REP joins the glyph REP copied, not a copy
//! (libvterm keeps its combine position), so it joins only while the cursor is still on that glyph.
//!
//! Two deliberate differences from libvterm: `Ps` counts glyphs, as ECMA-48 and xterm count them (libvterm
//! counts columns, so a wide glyph is repeated half as often), and REP before anything was printed does
//! nothing (libvterm loops forever there, hanging nvim 0.12.6).

use unicode_width::UnicodeWidthChar;

use super::{Grid, COMBINING_MAX};

/// The glyph REP repeats: the last char printed and its combining marks; empty before the first print.
#[derive(Default)]
pub(super) struct RepGlyph {
    text: String,
}

impl RepGlyph {
    /// A printable was written: it becomes the glyph to repeat. Reuses the buffer, so printing allocates
    /// nothing here.
    pub(super) fn set(&mut self, c: char) {
        self.text.clear();
        self.text.push(c);
    }

    /// A combining mark joined the last glyph; bounded as a cell's marks are.
    pub(super) fn push_mark(&mut self, c: char) {
        if !self.text.is_empty() && self.text.chars().count() <= COMBINING_MAX {
            self.text.push(c);
        }
    }
}

impl Grid {
    /// REP: write the last printed glyph `n` more times from the cursor, stopping at the right margin.
    pub(super) fn repeat_last(&mut self, n: u16) {
        let Some(base) = self.rep.text.chars().next() else {
            return; // nothing printed yet
        };
        // A lone mark printed one column wide, as `print` counts it.
        let w = (UnicodeWidthChar::width(base).unwrap_or(0) as u16).max(1);
        let text = std::mem::take(&mut self.rep.text);
        for _ in 0..n {
            let col = self.cx;
            if self.wrap_next || (w == 2 && col + 1 >= self.cols) {
                break; // at the right margin: REP does not wrap
            }
            self.write_glyph(&text, w);
            self.wrote(usize::from(w) * super::TEXT_CELL);
            self.advance_past(col, w);
            if self.cx == col {
                break; // DECAWM reset: the cursor stays on the last column, so further copies change nothing
            }
        }
        self.rep.text = text;
    }
}
