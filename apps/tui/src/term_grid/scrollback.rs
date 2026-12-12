//! The scrollback's bound, `'scrollback'` (#1847), and the count of rows that left its top, by which a
//! reader of the scrollback and screen tells how far its lines moved up since an earlier read.

use super::{Grid, GridCell, Row, RowView};
use crate::screen::CellStyle;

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

/// One scrollback row: its cells up to the last one that is not a blank in the default pen, and the width
/// the screen had when it scrolled off, so a full scrollback of short lines costs its text (#1853).
pub(super) struct ScrollRow {
    cells: Vec<GridCell>,
    width: u16,
}

impl ScrollRow {
    /// Move the kept cells of the departing screen `row`, `width` wide, into a row of their own. `row`
    /// keeps its buffer, the blanks left in it and the width, for the screen to blank and reuse.
    pub(super) fn take_written(row: &mut Row, width: u16) -> ScrollRow {
        let keep = row
            .iter()
            .rposition(|c| !c.text.is_empty() || c.continuation || c.style != DEFAULT_PEN)
            .map_or(0, |i| i + 1);
        let cells: Vec<GridCell> = row.drain(..keep).collect();
        row.resize(usize::from(width), GridCell::default());
        ScrollRow { cells, width }
    }

    pub(super) fn view(&self) -> RowView<'_> {
        RowView {
            cells: &self.cells,
            width: self.width,
        }
    }
}

/// Off-screen rows a new grid keeps above the visible screen: nvim's `'scrollback'` for a new terminal.
/// [`Grid::set_scrollback_max`] changes it.
pub const SCROLLBACK_DEFAULT: usize = 10_000;

/// The most rows `'scrollback'` may keep (nvim 0.12.6's `SB_MAX`). Memory: a scrollback row holds its
/// cells up to its last written one ([`ScrollRow`]): 40 bytes each (asserted below) plus a written cell's
/// text on the heap (16-32 bytes as the allocator rounds it), and 32 bytes of handle. So a row costs its
/// text, whatever the screen's width: 10000 rows of 10-cell lines take 4.7 MB counted
/// (`tests/term_grid_scrollback_heap.rs`), and a row written to its last column at 80 columns 4.5-5.8 KB.
/// Rows are allocated only as output scrolls them off.
pub const SCROLLBACK_LIMIT: usize = 1_000_000;

const _: () = assert!(std::mem::size_of::<GridCell>() <= 40);

impl Grid {
    /// The most rows the scrollback keeps.
    pub fn scrollback_max(&self) -> usize {
        self.scrollback_max
    }

    /// Keep at most `max` scrollback rows (1..=[`SCROLLBACK_LIMIT`]), dropping the oldest past it at
    /// once, as nvim does when `'scrollback'` is lowered on a live terminal.
    pub fn set_scrollback_max(&mut self, max: usize) {
        self.scrollback_max = max.clamp(1, SCROLLBACK_LIMIT);
        let over = self.scrollback.len().saturating_sub(self.scrollback_max);
        if over > 0 {
            self.scrollback.drain(..over);
            self.scrollback.shrink_to_fit();
            self.dropped += over as u64;
        }
    }

    /// Rows dropped off the top of the scrollback since the grid began (a full scrollback, a lower
    /// bound, `CSI 3 J`): line `n` of one read of the scrollback and screen is line
    /// `n - (later - earlier)` of a later read, while it is kept.
    pub fn dropped_rows(&self) -> u64 {
        self.dropped
    }

    /// `CSI 3 J`, xterm's "erase saved lines": the scrollback goes, the screen stays (#781). It counts a
    /// screen-width row per dropped row in [`Grid::written`], so the rest of its slice ends (#2205); its own
    /// cost is bounded by `'scrollback'`, not by a screen (making it cheap is #2345).
    pub(super) fn erase_scrollback(&mut self) {
        self.wrote(self.scrollback.len() * usize::from(self.cols));
        self.dropped += self.scrollback.len() as u64;
        self.scrollback.clear();
    }
}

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

    proptest! {
        /// #1853: a stored row reads cell for cell as the untrimmed row it came from, over its width and
        /// past it, so the snapshot and every other reader (which read only `width` and `cell`) see the
        /// same row; it keeps no default-pen blank at its end, and the screen row keeps its width.
        #[test]
        fn a_trimmed_row_reads_as_the_untrimmed_one(
            mut row in proptest::collection::vec(cell(), 0..24),
            blanks in 0usize..24,
        ) {
            row.extend(std::iter::repeat_with(GridCell::default).take(blanks));
            let width = row.len() as u16;
            let reference = row.clone();
            let kept = ScrollRow::take_written(&mut row, width);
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
}
