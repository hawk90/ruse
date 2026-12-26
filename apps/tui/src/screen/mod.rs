//! The screen cell grid and its render diff (F-006 #1/#4).
//!
//! Rendering paints the frame into a [`Screen`] — a `cols × rows` grid of [`Cell`]s — instead of
//! writing escape sequences straight to the terminal. [`Screen::diff`] compares the new frame
//! against the previous one and yields only the CHANGED runs, so the frontend emits only changed
//! cells, never a full-screen redraw (acceptance #1).
//!
//! A cell holds a whole **grapheme cluster**, not a `char` (acceptance #4): a base letter plus its
//! combining marks, or a ZWJ emoji sequence, is ONE user-perceived character occupying `1` or `2`
//! display columns — the same unit the cursor moves by (F-002). Painting per-cluster is what keeps
//! the rendered columns aligned with the logical cursor; painting per-`char` would split `👨‍👩‍👧`
//! into three wide glyphs and drop combining accents. A cluster's width is taken from its base
//! (first) char, which is how terminals actually advance for these sequences.
//!
//! Pure and terminal-free: painting and diffing are just data, unit-tested without a tty. The thin
//! flush that turns a diff into `MoveTo`+`Print` bytes lives in `ui/render/flush.rs`.

// INV-CELL: no `unsafe` reaches around the cell store's private storage.
#![forbid(unsafe_code)]

use crossterm::style::Color;
use unicode_segmentation::UnicodeSegmentation;

mod cells;

/// What occupies one display cell.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Content {
    /// A blank cell (a space).
    Blank,
    /// The right half of a wide glyph in the cell to the left — printed by that glyph, not here.
    Continuation,
    /// A grapheme cluster (base + combining marks, or a ZWJ emoji): printed verbatim.
    Cluster(Box<str>),
}

/// The drawing attributes of a cell: colours + text styles. `reverse` swaps fg/bg at draw time. The
/// terminal grid (F-011 slice 2) sets the full set; the editor text path only ever uses `fg`+`reverse`
/// (via [`Screen::put`]), leaving the rest at their defaults. `dim`, `blink` and `conceal` (SGR 2, 5 and
/// 8, #1844) are only set by the terminal grid; the flush passes them to the host terminal as nvim's
/// `:terminal` does, so the host draws them (or not) as it draws them for nvim.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CellStyle {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub underline: bool,
    pub italic: bool,
    pub reverse: bool,
    pub dim: bool,
    pub blink: bool,
    pub conceal: bool,
}

impl Default for CellStyle {
    fn default() -> CellStyle {
        CellStyle {
            fg: Color::Reset,
            bg: Color::Reset,
            bold: false,
            underline: false,
            italic: false,
            reverse: false,
            dim: false,
            blink: false,
            conceal: false,
        }
    }
}

/// One display cell: its content plus the style to draw it with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cell {
    pub content: Content,
    pub style: CellStyle,
}

impl Cell {
    fn blank() -> Cell {
        Cell {
            content: Content::Blank,
            style: CellStyle::default(),
        }
    }
}

/// The display width, in terminal columns, of the grapheme cluster `g`: its base char's width
/// (1 for normal, 2 for wide/CJK/emoji), floored at 1 for any non-empty cluster so a cluster always
/// occupies at least one cell. The core's [`ruse_core::chars::cells::cluster_width`], which its virtual columns
/// count with too (#1251).
#[must_use]
pub fn cluster_width(g: &str) -> u16 {
    u16::try_from(ruse_core::chars::cells::cluster_width(g)).unwrap_or(u16::MAX)
}

// How nvim shows what it does not print (`^X`, `<xx>`, `<xxxx>`, #1181) is the core's width model, so the
// cells painted and the virtual columns counted are one rule (#1251).
pub use ruse_core::chars::cells::{is_control, transcribe, unprintable};

/// A `cols × rows` grid of cells, row-major. Repainted each frame, then diffed against the prior one. Its
/// cells live in a store private to `screen/cells.rs`, whose one put keeps a wide glyph's pair (INV-CELL).
pub struct Screen {
    cells: cells::Cells,
}

impl Screen {
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Screen {
        Screen {
            cells: cells::Cells::new(cols, rows),
        }
    }

    /// The grid's width in cells.
    #[must_use]
    pub fn cols(&self) -> u16 {
        self.cells.cols()
    }

    /// Place grapheme cluster `g` at `(row, col)` with foreground `fg` and `reverse` (the editor text
    /// path; background + text attributes stay default). Returns the column AFTER it. See [`Self::put_styled`].
    pub fn put(&mut self, row: u16, col: u16, g: &str, fg: Color, reverse: bool) -> u16 {
        self.put_styled(
            row,
            col,
            g,
            &CellStyle {
                fg,
                reverse,
                ..CellStyle::default()
            },
        )
    }

    /// Place grapheme cluster `g` at `(row, col)` with the full `style` (F-011 terminal grid) and return the
    /// column AFTER it. A width-2 cluster also marks the next cell as a continuation; a width-1 cluster fills
    /// one cell. A wide cluster with no room for its second half is drawn as a blank so nothing is clipped
    /// mid-glyph.
    ///
    /// No control byte ever reaches a cell (#1181): a cluster holding one paints its transcription
    /// ([`transcribe`], `^[` for ESC) across as many cells, so text from a buffer, a file name or a
    /// message can never move the terminal's cursor or change its state.
    pub fn put_styled(&mut self, row: u16, col: u16, g: &str, style: &CellStyle) -> u16 {
        if let Some(shown) = transcribe(g, false) {
            let mut c = col;
            for sg in shown.graphemes(true) {
                c = self.put_clean(row, c, sg, style);
            }
            return c;
        }
        self.put_clean(row, col, g, style)
    }

    /// [`Screen::put_styled`] of a cluster known to hold no control char: the store's one put.
    fn put_clean(&mut self, row: u16, col: u16, g: &str, style: &CellStyle) -> u16 {
        self.cells.put(row, col, g, style)
    }

    /// Give the cell at `(row, col)` the background `bg`, keeping what it shows (`'cursorline'`,
    /// `'cursorcolumn'`, `'colorcolumn'`, #616). A wide glyph's two cells both take it.
    pub fn set_bg(&mut self, row: u16, col: u16, bg: Color) {
        self.cells.set_bg(row, col, bg);
    }

    /// Make the cell at `(row, col)` bold (`CursorLineNr`, #616).
    pub fn set_bold(&mut self, row: u16, col: u16) {
        self.cells.set_bold(row, col);
    }

    /// Paint a plain ASCII/short string left-to-right from `col`, one cluster per call. Convenience
    /// for the status line. Stops at the right edge.
    pub fn put_str(&mut self, row: u16, mut col: u16, s: &str, fg: Color, reverse: bool) -> u16 {
        for g in s.graphemes(true) {
            if col >= self.cols() {
                break;
            }
            col = self.put(row, col, g, fg, reverse);
        }
        col
    }

    /// The changed runs versus `prev`, as `(row, start_col, cells)` — the minimal set the flush must
    /// repaint. A run that would begin on a wide glyph's continuation is extended left to that glyph
    /// so the flush never starts mid-glyph.
    #[must_use]
    pub fn diff(&self, prev: &Screen) -> Vec<(u16, u16, Vec<Cell>)> {
        let mut out = Vec::new();
        let (cols, rows) = (self.cells.cols(), self.cells.rows());
        let same_size = cols == prev.cells.cols() && rows == prev.cells.rows();
        for row in 0..rows {
            let mut col = 0;
            while col < cols {
                if same_size && self.cell(row, col) == prev.cell(row, col) {
                    col += 1;
                    continue;
                }
                let mut start = col;
                if start > 0 && self.cell(row, start).content == Content::Continuation {
                    start -= 1;
                }
                let mut end = col + 1;
                while end < cols && !(same_size && self.cell(row, end) == prev.cell(row, end)) {
                    end += 1;
                }
                let run: Vec<Cell> = (start..end).map(|c| self.cell(row, c)).collect();
                out.push((row, start, run));
                col = end;
            }
        }
        out
    }

    /// The cell at `(row, col)` (a blank if out of bounds). A read-only inspection accessor — the render
    /// diff and cross-module render tests read painted cells through it.
    pub(crate) fn cell(&self, row: u16, col: u16) -> Cell {
        self.cells
            .get(row, col)
            .cloned()
            .unwrap_or_else(Cell::blank)
    }
}

#[cfg(test)]
mod tests;
