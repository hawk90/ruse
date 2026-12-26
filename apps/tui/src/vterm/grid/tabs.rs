//! Tab stops (#1751): HT / CHT / CBT move between them, HTS sets one and TBC clears them. One set for both
//! screens, as in xterm; RIS restores the default stops.

use super::Grid;

/// xterm's initial tab stops (`TabReset`): every 8 columns.
pub(super) fn default_tab_stop(col: usize) -> bool {
    col.is_multiple_of(8)
}

impl Grid {
    /// HT / CHT: move to the `n`th next tab stop; with no stop left, to the right margin (xterm).
    pub(super) fn tab_forward(&mut self, n: u16) {
        for _ in 0..n {
            let from = self.cx as usize + 1;
            match self
                .tabs
                .get(from..)
                .and_then(|t| t.iter().position(|&s| s))
            {
                Some(i) => self.cx = (from + i) as u16,
                None => {
                    self.cx = self.cols - 1;
                    return;
                }
            }
        }
    }

    /// CBT: move to the `n`th previous tab stop; with no stop left, to column 0.
    pub(super) fn tab_backward(&mut self, n: u16) {
        for _ in 0..n {
            match self.tabs[..self.cx as usize].iter().rposition(|&s| s) {
                Some(c) => self.cx = c as u16,
                None => {
                    self.cx = 0;
                    return;
                }
            }
        }
    }

    /// TBC: `0` clears the stop at the cursor column, `3` clears every stop; other values do nothing.
    pub(super) fn clear_tab_stops(&mut self, mode: u16) {
        match mode {
            0 => self.tabs[self.cx as usize] = false,
            3 => self.tabs.fill(false),
            _ => {}
        }
    }
}
