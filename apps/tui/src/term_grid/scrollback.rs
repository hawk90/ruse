//! The scrollback's bound, `'scrollback'` (#1847), and the count of rows that left its top, by which a
//! reader of the scrollback and screen tells how far its lines moved up since an earlier read.

use super::Grid;

/// Off-screen rows a new grid keeps above the visible screen: nvim's `'scrollback'` for a new terminal.
/// [`Grid::set_scrollback_max`] changes it.
pub const SCROLLBACK_DEFAULT: usize = 10_000;

/// The most rows `'scrollback'` may keep (nvim 0.12.6's `SB_MAX`). Memory: a scrollback row holds its
/// cells up to its last written one (`cells::ScrollRow`): 40 bytes each (asserted in `cells.rs`) plus a written cell's
/// text on the heap (16-32 bytes as the allocator rounds it), and 32 bytes of handle. So a row costs its
/// text, whatever the screen's width: 10000 rows of 10-cell lines take 4.7 MB counted
/// (`tests/term_grid_scrollback_heap.rs`), and a row written to its last column at 80 columns 4.5-5.8 KB.
/// Rows are allocated only as output scrolls them off.
pub const SCROLLBACK_LIMIT: usize = 1_000_000;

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
