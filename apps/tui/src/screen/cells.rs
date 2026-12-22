//! The painter's cell store (INV-CELL, RFC-0049 slice 4, #2478): the frame's cells, private to this module,
//! and the one put that writes a glyph into them. A wide glyph's two cells exist only as a pair: the put
//! blanks the other half of each half it overwrites (#2054) and writes a wide glyph with its continuation,
//! or as a blank where its second half has no room. `set_bg` and `set_bold` change a style, never what a
//! cell shows. Everything else reads.
//!
//! Its declarations are held by an allowlist (`tests/term_grid_cell_store.rs`), as the terminal grid's
//! store is.

use super::{cluster_width, Cell, CellStyle, Content};
use crossterm::style::Color;

/// A `cols × rows` grid of cells, row-major.
pub(super) struct Cells {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
}

impl Cells {
    pub(super) fn new(cols: u16, rows: u16) -> Cells {
        Cells {
            cols,
            rows,
            cells: vec![Cell::blank(); usize::from(cols) * usize::from(rows)],
        }
    }

    pub(super) fn cols(&self) -> u16 {
        self.cols
    }

    pub(super) fn rows(&self) -> u16 {
        self.rows
    }

    fn idx(&self, row: u16, col: u16) -> Option<usize> {
        (row < self.rows && col < self.cols)
            .then(|| usize::from(row) * usize::from(self.cols) + usize::from(col))
    }

    /// The cell at `(row, col)`, if it is on the grid.
    pub(super) fn get(&self, row: u16, col: u16) -> Option<&Cell> {
        self.idx(row, col).map(|i| &self.cells[i])
    }

    /// Place grapheme cluster `g`, which holds no control char, at `(row, col)` in `style`, and return the
    /// column after it. A width-2 cluster also marks the next cell as its continuation; a wide cluster with
    /// no room for its second half is drawn as a blank, so nothing is clipped mid-glyph.
    pub(super) fn put(&mut self, row: u16, col: u16, g: &str, style: &CellStyle) -> u16 {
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

    /// Give the cell at `(row, col)` the background `bg`, keeping what it shows. A wide glyph's two cells
    /// both take it.
    pub(super) fn set_bg(&mut self, row: u16, col: u16, bg: Color) {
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

    /// Make the cell at `(row, col)` bold.
    pub(super) fn set_bold(&mut self, row: u16, col: u16) {
        if let Some(i) = self.idx(row, col) {
            self.cells[i].style.bold = true;
        }
    }

    /// The first cell that breaks a pair, as `(row, col, why)`: a wide glyph not followed by its
    /// continuation, or a continuation not preceded by a wide glyph.
    #[cfg(test)]
    fn lone_half(&self) -> Option<(u16, u16, &'static str)> {
        for row in 0..self.rows {
            for col in 0..self.cols {
                let here = &self.get(row, col)?.content;
                let next = self.get(row, col + 1).map(|c| &c.content);
                let prev = col
                    .checked_sub(1)
                    .and_then(|c| self.get(row, c))
                    .map(|c| &c.content);
                let wide = |c: Option<&Content>| matches!(c, Some(Content::Cluster(g)) if cluster_width(g) == 2);
                if wide(Some(here)) && next != Some(&Content::Continuation) {
                    return Some((row, col, "lone left half"));
                }
                if *here == Content::Continuation && !wide(prev) {
                    return Some((row, col, "lone right half"));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug)]
    enum Op {
        Put(u16, u16, &'static str),
        Bg(u16, u16),
        Bold(u16, u16),
    }

    fn op() -> impl Strategy<Value = Op> {
        let text = proptest::sample::select(vec![
            "a",
            " ",
            "\u{4e2d}",
            "e\u{301}",
            "\u{1f468}\u{200d}\u{1f469}",
            "\u{2764}",
            "\u{2764}\u{fe0f}",
            "\u{1f1f0}\u{1f1f7}",
            "\u{301}",
        ]);
        prop_oneof![
            4 => (0u16..4, 0u16..7, text).prop_map(|(r, c, t)| Op::Put(r, c, t)),
            1 => (0u16..4, 0u16..7).prop_map(|(r, c)| Op::Bg(r, c)),
            1 => (0u16..4, 0u16..7).prop_map(|(r, c)| Op::Bold(r, c)),
        ]
    }

    /// Drives every operation of the store that writes (the gate checks each is here).
    fn apply(cells: &mut Cells, op: &Op) {
        match *op {
            Op::Put(r, c, g) => {
                cells.put(r, c, g, &CellStyle::default());
            }
            Op::Bg(r, c) => cells.set_bg(r, c, Color::AnsiValue(4)),
            Op::Bold(r, c) => cells.set_bold(r, c),
        }
    }

    proptest! {
        #![proptest_config(crate::test_cases(512))]

        /// INV-CELL on the painter's grid: whatever is painted where, every wide glyph keeps its pair.
        #[test]
        fn every_store_operation_keeps_the_pairs(
            cols in 1u16..7,
            rows in 1u16..4,
            ops in proptest::collection::vec(op(), 0..40),
        ) {
            let mut cells = Cells::new(cols, rows);
            for op in &ops {
                apply(&mut cells, op);
                prop_assert_eq!(cells.lone_half(), None, "after {:?}", op);
            }
        }
    }
}
