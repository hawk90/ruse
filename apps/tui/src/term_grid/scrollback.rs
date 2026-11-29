//! The scrollback's bound, `'scrollback'` (#1847), and the count of rows that left its top, by which a
//! reader of the scrollback and screen tells how far its lines moved up since an earlier read.

use super::{Grid, GridCell};

/// Off-screen rows a new grid keeps above the visible screen: nvim's `'scrollback'` for a new terminal.
/// [`Grid::set_scrollback_max`] changes it.
pub const SCROLLBACK_DEFAULT: usize = 10_000;

/// The most rows `'scrollback'` may keep (nvim 0.12.6's `SB_MAX`). Memory: a scrollback row holds as many
/// [`GridCell`]s as the screen was wide (40 bytes each, asserted below, plus a written cell's text on the
/// heap, 16-32 bytes as the allocator rounds it), so 10000 rows of 80 columns take about 32-58 MB and
/// this maximum 100 times that. Rows are allocated only as output scrolls them off.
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

    /// `CSI 3 J`, xterm's "erase saved lines": the scrollback goes, the screen stays (#781).
    pub(super) fn erase_scrollback(&mut self) {
        self.dropped += self.scrollback.len() as u64;
        self.scrollback.clear();
    }
}
