//! The terminal grid's cell store and its one put (INV-CELL, RFC-0049 slice 4, #2478).
//!
//! A wide glyph's two halves exist only as a pair: a left half whose text is two columns wide in the core's
//! width model (INV-WIDTH, [`ruse_core::chars::cells`]) is followed by its continuation, and a continuation follows
//! such a left half. The one exception is a 1-column screen, which holds a wide glyph alone.
//!
//! The storage is private to this module, so the compiler refuses a write anywhere else: `GridCell` and
//! `Row` are private types, so no signature outside the module can name them (`private_interfaces`, an error
//! under `-D warnings`), and every field is private. `tests/term_grid_cell_store.rs` keeps it that way: no
//! `pub` field, no `&mut`, `*mut` or `…Mut` type in a non-private signature, no `…Mut` trait impl, no
//! `Clone`/`Copy`/`Default` on a store type. Every write here goes through one of two primitives that keep
//! the pair:
//!
//! - [`Cells::put`], the one put of a glyph: the glyph's width is measured from its text ([`Glyph`]), never
//!   taken from the caller; the halves it overwrites lose their partners first; a wide glyph is written
//!   with its continuation, and one with no room for it is refused;
//! - `blank_span`, which blanks a span after cutting a pair either edge splits.
//!
//! The bulk operations (erase, ICH/DCH, scroll, resize, the scrollback's departing rows) are built on
//! those or move whole rows, which carry their pairs with them.

use crate::screen::CellStyle;
use ruse_core::chars::cells::{char_cells, cluster_width};

/// Combining marks kept per cell; further marks are dropped (#780). xterm keeps 2 by default (up to 10 with
/// `combiningChars`); 8 covers stacked diacritics and Hebrew points with cantillation and still bounds a cell.
pub(super) const COMBINING_MAX: usize = 8;

/// One grid cell: the (usually single-char) text, its style, and whether it is the right half of a wide glyph
/// to the left (the painter skips continuations — the wide glyph already covered two columns). Private to this
/// module, with no `Clone` or `Default`: no code outside it can name, build or copy a cell.
#[derive(Debug)]
struct GridCell {
    text: String,
    style: CellStyle,
    continuation: bool,
}

impl GridCell {
    fn blank(style: CellStyle) -> GridCell {
        GridCell {
            text: String::new(),
            style,
            continuation: false,
        }
    }

    /// A copy, for the resize's fresh screen.
    fn dup(&self) -> GridCell {
        GridCell {
            text: self.text.clone(),
            style: self.style,
            continuation: self.continuation,
        }
    }

    /// A blank in the default pen: a fresh screen's cell, and what a scrollback row is padded with past its
    /// stored cells (#1853).
    fn empty() -> GridCell {
        GridCell::blank(DEFAULT_PEN)
    }

    /// The right half of a wide glyph.
    fn is_continuation(&self) -> bool {
        self.continuation
    }

    /// The cell as the painter sees it: `None` for the right half of a wide glyph.
    fn visible(&self) -> Option<(&str, &CellStyle)> {
        (!self.continuation).then_some((self.text.as_str(), &self.style))
    }

    /// A left half: text two columns wide in the core's model.
    fn wide(&self) -> bool {
        !self.continuation && glyph_cols(&self.text) == 2
    }
}

/// One screen row of `cols` cells.
type Row = Vec<GridCell>;

/// The columns a glyph (a char with the marks and chars that joined it) takes: its cluster's cells in the
/// core's one width model ([`ruse_core::chars::cells::cluster_width`], INV-WIDTH), as nvim v0.13.0's vterm measures
/// a cluster (`utf_ClusterInfo_len().cells`): `🏳`, a lone `🇰`, `🇰🇷` and `❤️` two, `1️⃣` and `é` one, a
/// lone mark one. The screen paints it with the same model, so the two agree on every glyph.
fn glyph_cols(text: &str) -> u16 {
    if cluster_width(text) >= 2 {
        2
    } else {
        1
    }
}

/// The columns a lone char takes as a glyph: [`glyph_cols`] of the one-char cluster, which for one char is its
/// [`ruse_core::chars::cells::char_cells`] (a mark alone is one column, as libvterm counts it).
fn char_cols(c: char) -> u16 {
    if char_cells(c) >= 2 {
        2
    } else {
        1
    }
}

/// A glyph's text with its width, measured here from the text and nowhere else, so a write never takes a
/// width its text does not have (#2609).
#[derive(Clone, Copy)]
pub(super) struct Glyph<'a> {
    text: GlyphText<'a>,
    cols: u16,
}

/// What a [`Glyph`] writes: one char (the print path), or a cluster.
#[derive(Clone, Copy)]
enum GlyphText<'a> {
    Char(char),
    Cluster(&'a str),
}

impl Glyph<'static> {
    /// One char: the print path, which measures it once.
    pub(super) fn of_char(c: char) -> Glyph<'static> {
        Glyph {
            text: GlyphText::Char(c),
            cols: char_cols(c),
        }
    }
}

impl<'a> Glyph<'a> {
    /// A cluster: a char with the marks and chars joined to it (a join, REP).
    pub(super) fn of_cluster(text: &'a str) -> Glyph<'a> {
        Glyph {
            text: GlyphText::Cluster(text),
            cols: glyph_cols(text),
        }
    }

    /// The columns the glyph takes: 1 or 2.
    pub(super) fn cols(&self) -> u16 {
        self.cols
    }
}

/// A screen of `rows × cols` cells: one [`Row`] per screen row, so a scroll moves row handles, not cells
/// (#1739).
pub(super) struct Cells {
    rows: Vec<Row>,
    cols: u16,
}

impl Cells {
    /// A blank screen: `rows` rows of `cols` default cells.
    pub(super) fn blank(rows: u16, cols: u16) -> Cells {
        Cells {
            rows: (0..rows)
                .map(|_| (0..cols).map(|_| GridCell::empty()).collect())
                .collect(),
            cols,
        }
    }

    fn get(&self, row: u16, col: u16) -> Option<&GridCell> {
        self.rows.get(usize::from(row))?.get(usize::from(col))
    }

    /// The cell at `(row, col)` as the painter sees it: `(text, style)`, an empty text for a blank, `None` for
    /// a continuation or out of bounds.
    pub(super) fn visible(&self, row: u16, col: u16) -> Option<(&str, &CellStyle)> {
        self.get(row, col).and_then(GridCell::visible)
    }

    /// The glyph written at `(row, col)`, as `(text, style)`: `None` for a blank, a continuation or out of
    /// bounds.
    pub(super) fn glyph_at(&self, row: u16, col: u16) -> Option<(&str, CellStyle)> {
        self.get(row, col)
            .filter(|c| !c.continuation && !c.text.is_empty())
            .map(|c| (c.text.as_str(), c.style))
    }

    /// The columns the glyph at `(row, col)` covers: 2 for the left half of a pair, else 1.
    pub(super) fn cols_at(&self, row: u16, col: u16) -> u16 {
        let next = self.get(row, col.saturating_add(1));
        if next.is_some_and(GridCell::is_continuation) {
            2
        } else {
            1
        }
    }

    /// THE put (INV-CELL): write `glyph` in `style` at `(row, col)` and return the columns written. The
    /// halves it overwrites lose their partners first (#782). A wide glyph is written with its continuation;
    /// at the last column of a screen wider than one column it has no room, and nothing is written (0: the
    /// caller wraps first). A 1-column screen holds a wide glyph alone (1). Out of bounds writes nothing.
    pub(super) fn put(&mut self, row: u16, col: u16, glyph: &Glyph<'_>, style: CellStyle) -> u16 {
        let (r, i, cols) = (usize::from(row), usize::from(col), usize::from(self.cols));
        if r >= self.rows.len() || i >= cols {
            return 0;
        }
        let wide = glyph.cols == 2 && cols > 1;
        if wide && i + 1 >= cols {
            return 0;
        }
        let line = &mut self.rows[r];
        unpair(line, i);
        if wide {
            unpair(line, i + 1);
        }
        let cell = &mut line[i];
        cell.text.clear();
        match glyph.text {
            GlyphText::Char(c) => cell.text.push(c),
            GlyphText::Cluster(text) => cell.text.push_str(text),
        }
        cell.style = style;
        cell.continuation = false;
        if wide {
            line[i + 1] = GridCell {
                text: String::new(),
                style,
                continuation: true,
            };
            2
        } else {
            1
        }
    }

    /// Erase the cells `[from, to)` of `row` (clamped to the row) to blanks in `pen`; a wide glyph cut by
    /// either edge is erased whole (#1734). Returns the cells in the span.
    pub(super) fn erase(&mut self, row: u16, from: u16, to: u16, pen: CellStyle) -> usize {
        let to = to.min(self.cols);
        if from >= to {
            return 0;
        }
        self.blank_span(usize::from(row), usize::from(from), usize::from(to), pen);
        usize::from(to - from)
    }

    /// Every cell of `row` to a blank in `pen`.
    pub(super) fn blank_row(&mut self, row: u16, pen: CellStyle) {
        self.rows[usize::from(row)].fill_with(|| GridCell::blank(pen));
    }

    /// Move rows `top..=bottom` up by `n` (at most the span) and blank the `n` rows freed at the bottom in
    /// `pen`. Whole rows move, with their pairs. Returns the rows blanked.
    pub(super) fn scroll_up(&mut self, top: u16, bottom: u16, n: u16, pen: CellStyle) -> u16 {
        let n = n.min(bottom - top + 1);
        self.rows[usize::from(top)..=usize::from(bottom)].rotate_left(usize::from(n));
        for r in bottom + 1 - n..=bottom {
            self.blank_row(r, pen);
        }
        n
    }

    /// Move rows `top..=bottom` down by `n` (at most the span) and blank the `n` rows freed at the top.
    pub(super) fn scroll_down(&mut self, top: u16, bottom: u16, n: u16, pen: CellStyle) -> u16 {
        let n = n.min(bottom - top + 1);
        self.rows[usize::from(top)..=usize::from(bottom)].rotate_right(usize::from(n));
        for r in top..top + n {
            self.blank_row(r, pen);
        }
        n
    }

    /// ICH: insert `n` blanks in `pen` at `(row, col)`, shifting the rest of the row right (cells past the
    /// right edge are lost). A wide glyph split at `col`, or pushed half off the edge, is blanked whole.
    pub(super) fn insert_blanks(&mut self, row: u16, col: u16, n: u16, pen: CellStyle) {
        let (r, i, cols) = (usize::from(row), usize::from(col), usize::from(self.cols));
        let n = usize::from(n).min(cols - i);
        cut(&mut self.rows[r], i, pen);
        cut(&mut self.rows[r], cols - n, pen);
        let line = &mut self.rows[r][i..];
        line.rotate_right(n); // the cells pushed past the right edge come round to the cursor, then blank
        line[..n].fill_with(|| GridCell::blank(pen));
    }

    /// DCH: delete `n` cells at `(row, col)`, shifting the rest of the row left; blanks in `pen` fill the
    /// right edge. A wide glyph only partly deleted is blanked whole.
    pub(super) fn delete_cells(&mut self, row: u16, col: u16, n: u16, pen: CellStyle) {
        let (r, i, cols) = (usize::from(row), usize::from(col), usize::from(self.cols));
        let n = usize::from(n).min(cols - i);
        cut(&mut self.rows[r], i, pen);
        cut(&mut self.rows[r], i + n, pen);
        let line = &mut self.rows[r][i..];
        line.rotate_left(n); // the deleted cells come round to the right edge, then blank
        let len = line.len();
        line[len - n..].fill_with(|| GridCell::blank(pen));
    }

    /// Move the kept cells of the departing screen `row` into a scrollback row of its own ([`take_written`]).
    /// The screen row keeps its width in default blanks, for the scroll to blank and reuse.
    pub(super) fn take_departing(&mut self, row: u16) -> ScrollRow {
        take_written(&mut self.rows[usize::from(row)], self.cols)
    }

    /// The top-left overlap of this screen in a fresh `rows × cols` one (blanks fill the rest). No reflow.
    /// A wide glyph left without its right half becomes a blank with the glyph's pen, as xterm and VTE do, so
    /// no lone left half survives (#1785): one whose right half falls past the new right edge, and one a
    /// 1-column screen held alone once the screen widens. A 1-column screen keeps it.
    pub(super) fn remap(&self, rows: u16, cols: u16) -> Cells {
        let mut out = Cells::blank(rows, cols);
        for (dst, src) in out.rows.iter_mut().zip(&self.rows) {
            for (d, s) in dst.iter_mut().zip(src) {
                *d = s.dup();
            }
            if cols == 1 {
                continue;
            }
            for c in 0..dst.len() {
                if dst[c].wide() && !dst.get(c + 1).is_some_and(GridCell::is_continuation) {
                    dst[c] = GridCell::blank(dst[c].style);
                }
            }
        }
        out
    }

    /// The first cell that breaks a pair, as `(row, col, what)`: a continuation not right after a left half,
    /// or a left half without its continuation (allowed only on a 1-column screen). For the tests.
    #[cfg(test)]
    pub(super) fn lone_half(&self) -> Option<(usize, usize, &'static str)> {
        for (r, row) in self.rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let left = c.checked_sub(1).map(|p| &row[p]);
                if cell.continuation && !left.is_some_and(GridCell::wide) {
                    return Some((r, c, "orphan continuation"));
                }
                let next_cont = row.get(c + 1).is_some_and(GridCell::is_continuation);
                if cell.wide() && !next_cont && row.len() != 1 {
                    return Some((r, c, "lone left half"));
                }
            }
        }
        None
    }
}

/// Before cell `i` of `line` is overwritten: if it is one half of a wide glyph, blank the other half in its
/// own pen, so the glyph does not survive as a stray half (#782).
fn unpair(line: &mut [GridCell], i: usize) {
    if line[i].continuation && i > 0 {
        line[i - 1] = GridCell::blank(line[i - 1].style);
    }
    if line.get(i + 1).is_some_and(GridCell::is_continuation) {
        line[i + 1] = GridCell::blank(line[i + 1].style);
    }
}

/// Before an erase or shift whose edge falls between cells `i - 1` and `i`: if that edge cuts a wide glyph
/// (`i` is its continuation), blank both halves in `pen`, as xterm's `ClearCells` / `DamagedCells` do, so no
/// lone half survives the operation (#1734).
fn cut(line: &mut [GridCell], i: usize, pen: CellStyle) {
    if i == 0 || i >= line.len() {
        return;
    }
    if line[i].continuation {
        line[i - 1] = GridCell::blank(pen);
        line[i] = GridCell::blank(pen);
    }
}

impl Cells {
    /// Blank `[from, to)` of row `r` in `pen` after cutting the pairs either edge splits.
    fn blank_span(&mut self, r: usize, from: usize, to: usize, pen: CellStyle) {
        let line = &mut self.rows[r];
        cut(line, from, pen);
        cut(line, to, pen);
        line[from..to].fill_with(|| GridCell::blank(pen));
    }
}

/// The default pen: a stored scrollback row ends before its trailing blanks in it.
pub(super) const DEFAULT_PEN: CellStyle = CellStyle {
    fg: crossterm::style::Color::Reset,
    bg: crossterm::style::Color::Reset,
    bold: false,
    underline: false,
    italic: false,
    reverse: false,
    dim: false,
    blink: false,
    conceal: false,
};

/// A read-only view of one grid row, for readers outside the grid (the scrollback, #1751). A scrollback
/// row stores its cells up to the last one that is not a default-pen blank (#1853); the view pads it
/// back to its width with such blanks.
#[derive(Clone, Copy)]
pub struct RowView<'a> {
    cells: &'a [GridCell],
    width: u16,
}

impl<'a> RowView<'a> {
    /// The row's width in cells. A scrollback row keeps the width the screen had when it scrolled off.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// The cell at `col` as `(text, style)`, with `Grid::cell`'s meaning: `None` for a continuation cell
    /// or past the row's end, an empty string for a blank.
    pub fn cell(&self, col: u16) -> Option<(&'a str, &'a CellStyle)> {
        match self.cells.get(col as usize) {
            Some(c) => c.visible(),
            None => (col < self.width).then_some(("", &DEFAULT_PEN)),
        }
    }
}

/// One scrollback row: its cells up to the last one that is not a blank in the default pen, and the width
/// the screen had when it scrolled off, so a full scrollback of short lines costs its text (#1853). Read
/// only once stored.
pub(super) struct ScrollRow {
    cells: Vec<GridCell>,
    width: u16,
}

impl ScrollRow {
    pub(super) fn view(&self) -> RowView<'_> {
        RowView {
            cells: &self.cells,
            width: self.width,
        }
    }
}

/// Move the kept cells of `row`, `width` wide, into a row of their own. A continuation counts as written,
/// so the kept prefix never ends between a pair's halves. `row` keeps its buffer, the blanks left in it and
/// the width.
fn take_written(row: &mut Row, width: u16) -> ScrollRow {
    let keep = row
        .iter()
        .rposition(|c| !c.text.is_empty() || c.continuation || c.style != DEFAULT_PEN)
        .map_or(0, |i| i + 1);
    let cells: Vec<GridCell> = row.drain(..keep).collect();
    row.resize_with(usize::from(width), GridCell::empty);
    ScrollRow { cells, width }
}

const _: () = assert!(std::mem::size_of::<GridCell>() <= 40);

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::style::Color;
    use proptest::prelude::*;

    fn cell() -> impl Strategy<Value = GridCell> {
        let text = prop_oneof![Just(""), Just(" "), Just("a"), Just("가"), Just("e\u{301}")];
        let style = prop_oneof![
            3 => Just(DEFAULT_PEN),
            1 => Just(CellStyle { fg: Color::Red, ..DEFAULT_PEN }),
            1 => Just(CellStyle { bg: Color::Blue, ..DEFAULT_PEN }),
            1 => Just(CellStyle { reverse: true, ..DEFAULT_PEN }),
        ];
        (text, style, proptest::bool::weighted(0.1)).prop_map(|(t, style, continuation)| GridCell {
            text: t.to_string(),
            style,
            continuation,
        })
    }

    /// One store operation, with its arguments drawn wider than the screen so the clamps are reached.
    #[derive(Debug, Clone)]
    enum Op {
        Put(u16, u16, &'static str),
        Erase(u16, u16, u16),
        Insert(u16, u16, u16),
        Delete(u16, u16, u16),
        ScrollUp(u16, u16, u16),
        ScrollDown(u16, u16, u16),
        Depart(u16),
        Remap(u16, u16),
    }

    fn op() -> impl Strategy<Value = Op> {
        let text = proptest::sample::select(vec![
            "a",
            "\u{4e2d}",
            "\u{2764}",
            "\u{2764}\u{fe0f}",
            "\u{1f1f0}",
            "\u{1f1f0}\u{1f1f7}",
            "e\u{301}",
            "\u{301}",
            "\u{1f600}",
        ]);
        let p = 0u16..10;
        prop_oneof![
            4 => (p.clone(), p.clone(), text).prop_map(|(r, c, t)| Op::Put(r, c, t)),
            1 => (p.clone(), p.clone(), p.clone()).prop_map(|(r, a, b)| Op::Erase(r, a, b)),
            1 => (p.clone(), p.clone(), p.clone()).prop_map(|(r, c, n)| Op::Insert(r, c, n)),
            1 => (p.clone(), p.clone(), p.clone()).prop_map(|(r, c, n)| Op::Delete(r, c, n)),
            1 => (p.clone(), p.clone(), p.clone()).prop_map(|(a, b, n)| Op::ScrollUp(a, b, n)),
            1 => (p.clone(), p.clone(), p.clone()).prop_map(|(a, b, n)| Op::ScrollDown(a, b, n)),
            1 => p.clone().prop_map(Op::Depart),
            1 => (1u16..10, 1u16..10).prop_map(|(r, c)| Op::Remap(r, c)),
        ]
    }

    /// Apply `op` to `cells`, `rows` high, as the grid calls the store (rows and columns inside the screen).
    fn apply(cells: &mut Cells, rows: &mut u16, op: &Op) -> Option<ScrollRow> {
        let (h, w) = (*rows, cells.cols);
        let pen = CellStyle {
            bg: Color::Blue,
            ..DEFAULT_PEN
        };
        match *op {
            Op::Put(r, c, t) => {
                cells.put(r % h, c % w, &Glyph::of_cluster(t), pen);
            }
            Op::Erase(r, a, b) => {
                cells.erase(r % h, a % w, b, pen);
            }
            Op::Insert(r, c, n) => cells.insert_blanks(r % h, c % w, n, pen),
            Op::Delete(r, c, n) => cells.delete_cells(r % h, c % w, n, pen),
            Op::ScrollUp(a, b, n) | Op::ScrollDown(a, b, n) => {
                let (top, bottom) = ((a % h).min(b % h), (a % h).max(b % h));
                if matches!(op, Op::ScrollUp(..)) {
                    cells.scroll_up(top, bottom, n.max(1), pen);
                } else {
                    cells.scroll_down(top, bottom, n.max(1), pen);
                }
            }
            Op::Depart(r) => {
                let gone = cells.take_departing(r % h);
                cells.blank_row(r % h, pen);
                return Some(gone);
            }
            Op::Remap(r, c) => {
                *cells = cells.remap(r, c);
                *rows = r;
            }
        }
        None
    }

    proptest! {
        #![proptest_config(crate::test_cases(512))]

        /// INV-CELL on the store: whatever its operations do, in any order and at any size, no lone half
        /// of a wide glyph is left on the screen or in a departing scrollback row.
        #[test]
        fn every_store_operation_keeps_the_pairs(
            size in (1u16..8, 1u16..8),
            ops in proptest::collection::vec(op(), 0..40),
        ) {
            let mut cells = Cells::blank(size.0, size.1);
            let mut rows = size.0;
            for op in &ops {
                let gone = apply(&mut cells, &mut rows, op);
                prop_assert_eq!(cells.lone_half(), None, "after {:?}", op);
                if let Some(gone) = gone {
                    let kept = Cells { rows: vec![gone.cells], cols: gone.width };
                    prop_assert_eq!(kept.lone_half(), None, "departing row after {:?}", op);
                }
            }
        }

        /// #1853: a stored row reads cell for cell as the untrimmed row it came from, over its width and
        /// past it, so the snapshot and every other reader (which read only `width` and `cell`) see the
        /// same row; it keeps no default-pen blank at its end, and the screen row keeps its width.
        #[test]
        fn a_trimmed_row_reads_as_the_untrimmed_one(
            mut row in proptest::collection::vec(cell(), 0..24),
            blanks in 0usize..24,
        ) {
            row.extend(std::iter::repeat_with(GridCell::empty).take(blanks));
            let width = row.len() as u16;
            let reference: Row = row.iter().map(GridCell::dup).collect();
            let kept = take_written(&mut row, width);
            let (got, want) = (kept.view(), RowView { cells: &reference, width });
            prop_assert_eq!(got.width(), want.width());
            for c in 0..width + 2 {
                prop_assert_eq!(got.cell(c), want.cell(c), "column {}", c);
            }
            let last = kept.cells.last();
            prop_assert!(last.is_none_or(|c| !c.text.is_empty() || c.continuation || c.style != DEFAULT_PEN));
            prop_assert_eq!(row.len(), usize::from(width));
        }
    }

    /// The put measures the glyph from its text and writes a pair whole: a cluster that is wide by the
    /// core's model gets its continuation, a wide glyph at the last column is refused, and a 1-column
    /// screen holds it alone.
    #[test]
    fn the_put_writes_a_wide_glyph_as_a_pair() {
        let pen = DEFAULT_PEN;
        let mut cells = Cells::blank(1, 3);
        assert_eq!(
            cells.put(0, 0, &Glyph::of_cluster("\u{2764}\u{fe0f}"), pen),
            2
        );
        assert!(cells.get(0, 1).is_some_and(GridCell::is_continuation));
        assert_eq!(cells.put(0, 2, &Glyph::of_cluster("\u{4e2d}"), pen), 0);
        assert_eq!(cells.get(0, 2).map(|c| c.text.as_str()), Some(""));
        assert_eq!(
            cells.put(0, 1, &Glyph::of_cluster("a"), pen),
            1,
            "onto the right half"
        );
        assert_eq!(cells.lone_half(), None);
        assert_eq!(
            cells.get(0, 0).map(|c| c.text.as_str()),
            Some(""),
            "the left half went too"
        );
        let mut one = Cells::blank(1, 1);
        assert_eq!(one.put(0, 0, &Glyph::of_cluster("\u{4e2d}"), pen), 1);
        assert_eq!(one.lone_half(), None);
    }
}
