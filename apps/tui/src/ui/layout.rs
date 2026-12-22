//! Window layout geometry: tile the text area into per-pane rectangles (F-007 MVP flat layout), and the
//! screen's bottom rows below it: the bar and the `'cmdheight'` message rows (RFC-0027 §1.1).

use ruse_core::SplitDir;

/// A window's on-screen sub-rectangle in cells: origin `(x, y)` and size `w × h` (F-007 layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) w: u16,
    pub(crate) h: u16,
}

/// The windows' sizes along the split, kept from frame to frame (#2567): rows for `Horizontal`, columns for
/// `Vertical`, in tile order, and the window list's shape they are of. Frontend state (layout is never in
/// the Document): the session keeps one and [`window_rects`] is the only reader and writer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tiling {
    /// `(Workspace::layout_serial, count, split)` of the list the sizes were tiled for.
    shape: Option<(u64, usize, SplitDir)>,
    sizes: Vec<u16>,
}

impl Tiling {
    /// Tile `n` windows evenly over `avail` cells: the remainder to the earliest windows, each at least 1.
    fn even(&mut self, avail: u16, n: u16) {
        let avail = avail.max(n);
        let (base, extra) = (avail / n, avail % n);
        self.sizes = (0..n).map(|i| base + u16::from(i < extra)).collect();
    }

    /// Give the windows `avail` cells as nvim's `frame_new_width` / `frame_new_height` do when the screen
    /// changes size (`shell_new_columns` / `shell_new_rows`): the earlier windows keep their sizes and the
    /// last one takes the change; a shrink it cannot take above `'winminwidth'` / `'winminheight'` (1 in
    /// ruse) is taken from the one before it, and so on back to the first. Past every window's minimum the
    /// sizes stay at it and the layout runs past the area (#2118).
    fn fit(&mut self, avail: u16) {
        let sum: u16 = self.sizes.iter().fold(0, |a, &s| a.saturating_add(s));
        if avail > sum {
            if let Some(last) = self.sizes.last_mut() {
                *last += avail - sum;
            }
            return;
        }
        let mut need = sum - avail;
        for s in self.sizes.iter_mut().rev() {
            let take = need.min(s.saturating_sub(1));
            *s -= take;
            need -= take;
        }
    }
}

/// Tile `count` windows into the text area (`cols` × `text_rows`) as bands/columns separated by a one-cell
/// divider (F-007 MVP flat layout — no recursive tree). `Horizontal` stacks panes top to bottom, `Vertical`
/// places them side by side. Always returns `count.max(1)` rects.
///
/// The sizes along the split are `tiling`'s (#2567). When the window list changed shape since they were
/// tiled (`serial` is [`ruse_core::Workspace::layout_serial`]: a split, a close, `:only`) the `count - 1`
/// dividers are subtracted and the rest split evenly with any remainder handed to the earliest panes, as
/// nvim's `'equalalways'` re-tiles after a split or a close. Otherwise the windows keep their sizes and a
/// change of the area (a terminal resize, `'cmdheight'`) goes to the last window ([`Tiling::fit`]).
///
/// A window is never less than one row tall and one column wide (nvim's 'winminheight' and
/// 'winminwidth' at 1, #2118): when the area is too small for that (a terminal that shrank under the
/// splits), every window gets one row (column) and the layout runs past the area. The paint clips it to
/// the text area ([`clip_to`]), as the terminal clips nvim's screen.
pub(crate) fn window_rects(
    cols: u16,
    text_rows: u16,
    count: usize,
    split: SplitDir,
    serial: u64,
    tiling: &mut Tiling,
) -> Vec<Rect> {
    let n = count.max(1) as u16;
    let seps = n.saturating_sub(1);
    let len = match split {
        SplitDir::Horizontal => text_rows,
        SplitDir::Vertical => cols,
    };
    let avail = len.saturating_sub(seps);
    let shape = Some((serial, usize::from(n), split));
    if tiling.shape != shape || tiling.sizes.len() != usize::from(n) {
        tiling.shape = shape;
        tiling.even(avail, n);
    } else {
        tiling.fit(avail);
    }
    let mut rects = Vec::with_capacity(usize::from(n));
    let mut at = 0u16;
    for &size in &tiling.sizes {
        rects.push(match split {
            SplitDir::Horizontal => Rect {
                x: 0,
                y: at,
                w: cols,
                h: size,
            },
            SplitDir::Vertical => Rect {
                x: at,
                y: 0,
                w: size,
                h: text_rows,
            },
        });
        at = at.saturating_add(size + 1); // + the divider
    }
    rects
}

/// `rect` cut to the text area (`cols` × `text_rows`): what of a window the screen shows when the layout
/// runs past the area ([`window_rects`], #2118). A window wholly outside it is empty (0 × 0) and paints
/// nothing.
pub(crate) fn clip_to(rect: Rect, cols: u16, text_rows: u16) -> Rect {
    let w = rect.w.min(cols.saturating_sub(rect.x));
    let h = rect.h.min(text_rows.saturating_sub(rect.y));
    if w == 0 || h == 0 {
        return Rect { w: 0, h: 0, ..rect };
    }
    Rect { w, h, ..rect }
}

/// Whether [`window_rects`] can tile `count` windows in direction `split` over the text area (`cols` ×
/// `text_rows`) with every window at least one row tall and one column wide (nvim's 'winminheight' and
/// 'winminwidth' at 1), the `count - 1` dividers included. A split that would not fit is nvim's `E36: Not
/// enough room` (#837); nvim 0.12.7 in a PTY allows 2 windows at 6 lines and 3 at 8, and 6 vertical
/// ones at 12 columns and 10 at 20, as this rule does (its status lines take the divider's place). An
/// unknown area (0, before the first frame) fits.
pub(crate) fn fits(cols: u16, text_rows: u16, count: usize, split: SplitDir) -> bool {
    let room = match split {
        SplitDir::Horizontal => text_rows,
        SplitDir::Vertical => cols,
    };
    room == 0 || count.saturating_mul(2).saturating_sub(1) <= usize::from(room)
}

/// The bottom of the screen (RFC-0027 §1.1): the windows' rows, the bar (ruse's one status line) and the
/// `'cmdheight'` message rows below it. At `'cmdheight'` 0 the bar is the last row and also shows the
/// message, and the command line opens over it. At N ≥ 1 the bar has its own row and the last N rows hold
/// the messages and the command line, which opens on the first of them (nvim v0.12.6 with
/// `'laststatus'` 2, probed in a PTY at 80x24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BottomLayout {
    /// The windows' rows, from the top of the screen.
    pub(crate) text_rows: u16,
    /// The bar's row.
    pub(crate) bar_row: u16,
    /// The message rows below the bar: `'cmdheight'` as the screen allows it.
    pub(crate) msg_rows: u16,
}

impl BottomLayout {
    /// The layout of a screen `rows` tall for `cmdheight`. A height that would leave the windows no row is
    /// clamped to `rows − 2`, as nvim clamps `:set ch=30` (to 22 at 24 rows); a screen of fewer than 3
    /// rows has no room for a message row and falls back to 0.
    pub(crate) fn new(rows: u16, cmdheight: i64) -> BottomLayout {
        let room = i64::from(rows.saturating_sub(2));
        let msg_rows = if rows < 3 {
            0
        } else {
            u16::try_from(cmdheight.clamp(0, room)).unwrap_or(0)
        };
        let bar_row = rows.saturating_sub(1 + msg_rows);
        BottomLayout {
            text_rows: bar_row,
            bar_row,
            msg_rows,
        }
    }

    /// The row the command line opens on: over the bar at 0, else the first message row.
    pub(crate) fn cmd_row(&self) -> u16 {
        if self.msg_rows == 0 {
            self.bar_row
        } else {
            self.bar_row + 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BottomLayout;

    /// The sizes along the split of `count` windows tiled at `first`, then at each of `then` in turn, the
    /// window list unchanged (a terminal resize): the sizes after each step.
    fn resized(
        split: ruse_core::SplitDir,
        count: usize,
        first: u16,
        then: &[u16],
    ) -> Vec<Vec<u16>> {
        use ruse_core::SplitDir::Horizontal;
        let mut t = super::Tiling::default();
        let sizes = |len: u16, t: &mut super::Tiling| {
            let (cols, rows) = if split == Horizontal {
                (80, len)
            } else {
                (len, 20)
            };
            super::window_rects(cols, rows, count, split, 7, t)
                .iter()
                .map(|r| if split == Horizontal { r.h } else { r.w })
                .collect::<Vec<u16>>()
        };
        let mut out = vec![sizes(first, &mut t)];
        for &len in then {
            out.push(sizes(len, &mut t));
        }
        out
    }

    /// #2567, nvim v0.13.0 (`'laststatus'` 3, `'winwidth'` 1 so the focused window takes no columns; sizes
    /// from `nvim_win_get_width`/`_height` after setting `'columns'`/`'lines'`): a terminal resize keeps the
    /// earlier windows' sizes and the last window takes the change, down to 1, then the one before it.
    #[test]
    fn a_resize_goes_to_the_last_window_then_the_ones_before_it() {
        use ruse_core::SplitDir::{Horizontal, Vertical};
        // 30|30 at 61 columns, 41 → 30|10, back to 61 → 30|30, 81 → 30|50.
        assert_eq!(
            resized(Vertical, 2, 61, &[41, 61, 81]),
            vec![vec![30, 30], vec![30, 10], vec![30, 30], vec![30, 50]]
        );
        // 20|20 at 41, 61 → 20|40.
        assert_eq!(
            resized(Vertical, 2, 41, &[61]),
            vec![vec![20, 20], vec![20, 40]]
        );
        // Four columns of 7 at 31; 14 → 7,2,1,1; 12 → 6,1,1,1; 31 → 6,1,1,20.
        assert_eq!(
            resized(Vertical, 4, 31, &[14, 12, 31]),
            vec![
                vec![7; 4],
                vec![7, 2, 1, 1],
                vec![6, 1, 1, 1],
                vec![6, 1, 1, 20]
            ]
        );
        // Six columns at 12 (each at its minimum but the first) and back to 31: the last one grows.
        assert_eq!(resized(Vertical, 6, 12, &[31])[1], vec![2, 1, 1, 1, 1, 20]);
        // Three rows of 3 at 13 lines (11 rows here), 9 lines (7) → 3,1,1; 13 → 3,1,5.
        assert_eq!(
            resized(Horizontal, 3, 11, &[7, 11]),
            vec![vec![3, 3, 3], vec![3, 1, 1], vec![3, 1, 5]]
        );
        // Four rows of 3 at 17 lines (15), 10 lines (8) → 2,1,1,1; 17 → 2,1,1,8.
        assert_eq!(
            resized(Horizontal, 4, 15, &[8, 15]),
            vec![vec![3; 4], vec![2, 1, 1, 1], vec![2, 1, 1, 8]]
        );
    }

    /// #2567: past every window's minimum the sizes stay at 1 and the layout runs past the area (#2118);
    /// the next growth goes to the last window.
    #[test]
    fn a_shrink_past_every_minimum_keeps_one_cell_each() {
        use ruse_core::SplitDir::Vertical;
        assert_eq!(
            resized(Vertical, 3, 30, &[3, 20]),
            vec![vec![10, 9, 9], vec![1, 1, 1], vec![1, 1, 16]]
        );
    }

    /// #2567: nvim's `'equalalways'` (on, ruse's only value) re-tiles evenly after a split or a close, also
    /// after a resize left the sizes uneven (nvim: 30|10 at 41, `:vsplit` → 13,13,13; `:close` → 20|20);
    /// showing another buffer keeps them (`:enew` → 30|10). A new serial is a changed window list.
    #[test]
    fn a_split_or_a_close_re_tiles_evenly() {
        use ruse_core::SplitDir::Vertical;
        let mut t = super::Tiling::default();
        let widths = |r: Vec<super::Rect>| r.iter().map(|r| r.w).collect::<Vec<u16>>();
        assert_eq!(
            widths(super::window_rects(61, 8, 2, Vertical, 1, &mut t)),
            [30, 30]
        );
        assert_eq!(
            widths(super::window_rects(41, 8, 2, Vertical, 1, &mut t)),
            [30, 10]
        );
        assert_eq!(
            widths(super::window_rects(41, 8, 3, Vertical, 2, &mut t)),
            [13, 13, 13]
        );
        assert_eq!(
            widths(super::window_rects(41, 8, 2, Vertical, 3, &mut t)),
            [20, 20]
        );
        // A close and a split in one input: the count is back, the serial is not.
        assert_eq!(
            widths(super::window_rects(61, 8, 2, Vertical, 3, &mut t)),
            [20, 40]
        );
        assert_eq!(
            widths(super::window_rects(61, 8, 2, Vertical, 5, &mut t)),
            [30, 30]
        );
    }

    /// #837: nvim 0.12.7 in a PTY makes 2 windows at 6 lines (4 text rows here) and 3 at 8 (6), and 6
    /// vertical ones at 12 columns and 10 at 20; every window keeps a row and a column.
    #[test]
    fn a_split_fits_while_every_window_keeps_a_row_and_a_column() {
        use super::fits;
        use ruse_core::SplitDir::{Horizontal, Vertical};
        assert!(fits(40, 4, 2, Horizontal));
        assert!(!fits(40, 4, 3, Horizontal));
        assert!(fits(40, 6, 3, Horizontal));
        assert!(!fits(40, 6, 4, Horizontal));
        assert!(fits(12, 4, 6, Vertical));
        assert!(!fits(12, 4, 7, Vertical));
        assert!(fits(20, 1, 10, Vertical));
        assert!(!fits(20, 40, 11, Vertical));
        // Before the first frame the area is unknown: no refusal.
        assert!(fits(0, 0, 50, Horizontal));
    }

    fn layout(rows: u16, ch: i64) -> (u16, u16, u16, u16) {
        let l = BottomLayout::new(rows, ch);
        (l.text_rows, l.bar_row, l.msg_rows, l.cmd_row())
    }

    /// nvim v0.12.6 at 80x24: `winheight(0)` is 23 at ch=0, 22 at ch=1, 21 at ch=2, 20 at ch=3; the status
    /// line is just above the message rows, and `:` opens on the first of them.
    #[test]
    fn every_height_leaves_the_windows_what_nvim_leaves_them() {
        assert_eq!(layout(24, 0), (23, 23, 0, 23));
        assert_eq!(layout(24, 1), (22, 22, 1, 23));
        assert_eq!(layout(24, 2), (21, 21, 2, 22));
        assert_eq!(layout(24, 3), (20, 20, 3, 21));
    }

    /// `:set ch=30` at 24 rows leaves one window row (nvim's clamp to `rows − 2`); a smaller screen narrows
    /// only the layout, and one too small for a message row falls back to 0.
    #[test]
    fn a_height_too_tall_for_the_screen_is_clamped() {
        assert_eq!(layout(24, 30), (1, 1, 22, 2));
        assert_eq!(layout(24, 22), (1, 1, 22, 2));
        assert_eq!(layout(10, 3), (6, 6, 3, 7));
        assert_eq!(layout(3, 5), (1, 1, 1, 2));
        assert_eq!(layout(2, 1), (1, 1, 0, 1));
        assert_eq!(layout(1, 1), (0, 0, 0, 0));
        assert_eq!(layout(0, 1), (0, 0, 0, 0));
        assert_eq!(layout(24, -1), (23, 23, 0, 23));
    }
}
