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

use crossterm::style::Color;
use unicode_segmentation::UnicodeSegmentation;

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
/// occupies at least one cell. The core's [`ruse_core::cells::cluster_width`], which its virtual columns
/// count with too (#1251).
#[must_use]
pub fn cluster_width(g: &str) -> u16 {
    u16::try_from(ruse_core::cells::cluster_width(g)).unwrap_or(u16::MAX)
}

// How nvim shows what it does not print (`^X`, `<xx>`, `<xxxx>`, #1181) is the core's width model, so the
// cells painted and the virtual columns counted are one rule (#1251).
pub use ruse_core::cells::{is_control, transcribe, unprintable};

/// A `cols × rows` grid of cells, row-major. Repainted each frame, then diffed against the prior one.
pub struct Screen {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
}

impl Screen {
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Screen {
        Screen {
            cols,
            rows,
            cells: vec![Cell::blank(); cols as usize * rows as usize],
        }
    }

    /// The grid's width in cells.
    #[must_use]
    pub fn cols(&self) -> u16 {
        self.cols
    }

    fn idx(&self, row: u16, col: u16) -> Option<usize> {
        (row < self.rows && col < self.cols)
            .then(|| row as usize * self.cols as usize + col as usize)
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

    /// [`Screen::put_styled`] of a cluster known to hold no control char.
    fn put_clean(&mut self, row: u16, col: u16, g: &str, style: &CellStyle) -> u16 {
        let w = cluster_width(g);
        if w == 0 {
            return col;
        }
        let Some(i) = self.idx(row, col) else {
            return col.saturating_add(w);
        };
        // A wide glyph that loses one half to this cluster loses the other half too (#2054).
        self.unpair(row, col);
        if w == 2 {
            self.unpair(row, col + 1);
        }
        if w == 2 && col + 1 >= self.cols {
            self.cells[i] = Cell {
                content: Content::Blank,
                style: *style,
            };
            return self.cols;
        }
        self.cells[i] = Cell {
            content: Content::Cluster(g.into()),
            style: *style,
        };
        if w == 2 {
            if let Some(j) = self.idx(row, col + 1) {
                self.cells[j] = Cell {
                    content: Content::Continuation,
                    style: *style,
                };
            }
        }
        col + w
    }

    /// Before the cell at `(row, col)` is overwritten: if it is one half of a wide glyph, blank the other
    /// half, keeping its style (#2054). Left alone, the other half would be a wide glyph without its
    /// continuation (the flush would print it two cells wide over the new cell) or a continuation without
    /// its glyph (the flush would skip it and print the rest of its run one cell early). nvim's compositor
    /// does the same for a float cut across a double-width char (`ui_compositor.c` `compose_line`, "replace
    /// the visible half with a space"), which is the case of ruse's popups and pickers painted over text.
    /// (Within one grid, `grid_put_linebuf` also blanks an orphaned right half, but shows an orphaned left
    /// half as `>`.)
    fn unpair(&mut self, row: u16, col: u16) {
        let Some(i) = self.idx(row, col) else {
            return;
        };
        let partner = match &self.cells[i].content {
            Content::Continuation if col > 0 => i - 1,
            Content::Cluster(g) if cluster_width(g) == 2 => match self.idx(row, col + 1) {
                Some(j) if self.cells[j].content == Content::Continuation => j,
                _ => return,
            },
            _ => return,
        };
        self.cells[partner].content = Content::Blank;
    }

    /// Give the cell at `(row, col)` the background `bg`, keeping what it shows (`'cursorline'`,
    /// `'cursorcolumn'`, `'colorcolumn'`, #616). A wide glyph's two cells both take it.
    pub fn set_bg(&mut self, row: u16, col: u16, bg: Color) {
        let Some(i) = self.idx(row, col) else {
            return;
        };
        self.cells[i].style.bg = bg;
        let wide = |c: &Cell| matches!(&c.content, Content::Cluster(g) if cluster_width(g) == 2);
        if self.cells[i].content == Content::Continuation && col > 0 {
            self.cells[i - 1].style.bg = bg;
        } else if wide(&self.cells[i]) {
            if let Some(j) = self.idx(row, col + 1) {
                self.cells[j].style.bg = bg;
            }
        }
    }

    /// Make the cell at `(row, col)` bold (`CursorLineNr`, #616).
    pub fn set_bold(&mut self, row: u16, col: u16) {
        if let Some(i) = self.idx(row, col) {
            self.cells[i].style.bold = true;
        }
    }

    /// Paint a plain ASCII/short string left-to-right from `col`, one cluster per call. Convenience
    /// for the status line. Stops at the right edge.
    pub fn put_str(&mut self, row: u16, mut col: u16, s: &str, fg: Color, reverse: bool) -> u16 {
        for g in s.graphemes(true) {
            if col >= self.cols {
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
        let same_size = self.cols == prev.cols && self.rows == prev.rows;
        for row in 0..self.rows {
            let mut col = 0;
            while col < self.cols {
                if same_size && self.cell(row, col) == prev.cell(row, col) {
                    col += 1;
                    continue;
                }
                let mut start = col;
                if start > 0 && self.cell(row, start).content == Content::Continuation {
                    start -= 1;
                }
                let mut end = col + 1;
                while end < self.cols && !(same_size && self.cell(row, end) == prev.cell(row, end))
                {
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
        self.idx(row, col)
            .map(|i| self.cells[i].clone())
            .unwrap_or_else(Cell::blank)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cluster(cell: &Cell) -> Option<&str> {
        match &cell.content {
            Content::Cluster(s) => Some(s),
            _ => None,
        }
    }

    #[test]
    fn a_zwj_emoji_is_one_cell_pair_not_three_glyphs() {
        let fam = "👨\u{200D}👩\u{200D}👧";
        let mut s = Screen::new(6, 1);
        let next = s.put(0, 0, fam, Color::Reset, false);
        assert_eq!(
            next, 2,
            "the whole family emoji is ONE width-2 cluster, not 3 wide glyphs"
        );
        assert_eq!(
            cluster(&s.cell(0, 0)),
            Some(fam),
            "the cell holds the entire cluster"
        );
        assert_eq!(s.cell(0, 1).content, Content::Continuation);
    }

    #[test]
    fn a_combining_sequence_stays_in_one_cell_with_its_accent() {
        let mut s = Screen::new(4, 1);
        let next = s.put(0, 0, "e\u{0301}", Color::Reset, false);
        assert_eq!(next, 1, "base + combining acute is one 1-wide cluster");
        assert_eq!(
            cluster(&s.cell(0, 0)),
            Some("e\u{0301}"),
            "the accent is kept, not dropped"
        );
    }

    #[test]
    fn wide_cjk_takes_two_cells() {
        let mut s = Screen::new(6, 1);
        assert_eq!(s.put(0, 0, "宽", Color::Reset, false), 2);
        assert_eq!(s.cell(0, 1).content, Content::Continuation);
    }

    #[test]
    fn diff_emits_only_changed_runs_and_nothing_when_equal() {
        let prev = Screen::new(10, 1);
        let mut cur = Screen::new(10, 1);
        cur.put(0, 3, "X", Color::Reset, false);
        let d = cur.diff(&prev);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].0, d[0].1), (0, 3));
        assert_eq!(cluster(&d[0].2[0]), Some("X"));
        // Repainting the same frame yields no output — no full redraw.
        let mut same = Screen::new(10, 1);
        same.put(0, 3, "X", Color::Reset, false);
        assert!(same.diff(&cur).is_empty());
    }

    #[test]
    fn a_changed_wide_glyph_run_never_starts_on_the_continuation() {
        let mut prev = Screen::new(6, 1);
        prev.put(0, 0, "a", Color::Reset, false);
        prev.put(0, 1, "宽", Color::Reset, false);
        let mut cur = Screen::new(6, 1);
        cur.put(0, 0, "a", Color::Reset, false);
        cur.put(0, 1, "广", Color::Reset, false);
        let d = cur.diff(&prev);
        assert_eq!(
            d[0].1, 1,
            "run starts at the glyph, not its continuation at col 2"
        );
        assert_eq!(cluster(&d[0].2[0]), Some("广"));
    }

    #[test]
    fn put_styled_carries_bg_and_attributes_and_diff_flags_a_bg_change() {
        let mut s = Screen::new(4, 1);
        let style = CellStyle {
            fg: Color::AnsiValue(1),
            bg: Color::AnsiValue(4),
            bold: true,
            underline: true,
            ..CellStyle::default()
        };
        s.put_styled(0, 0, "X", &style);
        assert_eq!(
            s.cell(0, 0).style,
            style,
            "the full style is stored on the cell"
        );
        // A background-only change must show up in the diff (so flush_diff re-emits it).
        let mut prev = Screen::new(4, 1);
        prev.put_styled(
            0,
            0,
            "X",
            &CellStyle {
                bg: Color::Reset,
                ..style
            },
        );
        assert_eq!(
            s.diff(&prev).len(),
            1,
            "a bg-only difference is a changed run"
        );
    }

    /// #2054: a narrow cluster over a wide glyph's left half blanks its right half, so no continuation
    /// is left without its glyph (the flush skipped it and printed the rest of the run one cell early).
    #[test]
    fn overwriting_a_wide_glyphs_left_half_blanks_its_right_half() {
        let mut s = Screen::new(4, 1);
        let bg = Color::AnsiValue(4);
        s.put(0, 0, "宽", Color::Reset, false);
        s.set_bg(0, 0, bg);
        s.put(0, 0, "x", Color::Reset, false);
        assert_eq!(cluster(&s.cell(0, 0)), Some("x"));
        assert_eq!(s.cell(0, 1).content, Content::Blank);
        assert_eq!(
            s.cell(0, 1).style.bg,
            bg,
            "the blanked half keeps its style"
        );
    }

    /// #2054: a narrow cluster over a wide glyph's right half blanks its left half, so no wide glyph is
    /// left without its continuation (the flush printed it two cells wide over the new cell).
    #[test]
    fn overwriting_a_wide_glyphs_right_half_blanks_its_left_half() {
        let mut s = Screen::new(4, 1);
        s.put(0, 0, "宽", Color::Reset, false);
        s.put(0, 1, "x", Color::Reset, false);
        assert_eq!(s.cell(0, 0).content, Content::Blank);
        assert_eq!(cluster(&s.cell(0, 1)), Some("x"));
    }

    /// #2054: a wide glyph that straddles two others blanks the outer half of each.
    #[test]
    fn a_wide_glyph_across_two_wide_glyphs_blanks_both_outer_halves() {
        let mut s = Screen::new(6, 1);
        s.put(0, 0, "宽", Color::Reset, false);
        s.put(0, 2, "广", Color::Reset, false);
        s.put(0, 1, "中", Color::Reset, false);
        let row: Vec<Content> = (0..4).map(|c| s.cell(0, c).content).collect();
        assert_eq!(
            row,
            [
                Content::Blank,
                Content::Cluster("中".into()),
                Content::Continuation,
                Content::Blank
            ]
        );
    }

    #[test]
    fn a_size_change_repaints_everything() {
        let prev = Screen::new(4, 1);
        let mut cur = Screen::new(6, 1);
        cur.put(0, 0, "h", Color::Reset, false);
        assert!(
            !cur.diff(&prev).is_empty(),
            "a resize forces a full repaint"
        );
    }
}
