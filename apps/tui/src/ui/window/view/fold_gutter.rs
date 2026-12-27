//! The fold gutter: the deepest fold nesting, a line's fold info and its `'foldcolumn'` cells. Split from `window_view.rs` (#2153).

use super::FillChars;
use crate::ui::window::folds::Fold;

/// The deepest fold nesting in `folds` (nvim's `getDeepestNesting`), for `'foldcolumn'` `auto`.
pub(crate) fn deepest_fold(folds: &[Fold]) -> usize {
    folds
        .iter()
        .map(|f| {
            folds
                .iter()
                .filter(|o| o.start <= f.start && f.end <= o.end)
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// What the fold column shows for line `l` (nvim's `fold_info`): its fold level, the first line of the
/// fold it is in, the lowest level of a fold starting on it, and the lines of the closed fold it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FoldInfo {
    pub level: usize,
    pub first: usize,
    pub low_level: usize,
    pub closed: bool,
}

/// nvim's `fold_info` over ruse's fold list: walk the folds holding `l` from the outermost; the first
/// closed one ends the walk. A closed one-line fold does not (#2117): it never shows closed, so nvim's
/// `check_closed` reads it as open. Folds on the same lines (an indent that skips a level) walk outer first.
pub(crate) fn fold_info(folds: &[Fold], l: usize) -> FoldInfo {
    let mut holding: Vec<&Fold> = folds.iter().filter(|f| f.contains(l)).collect();
    holding.sort_by(|a, b| (a.start, b.end, a.level).cmp(&(b.start, a.end, b.level)));
    let (mut level, mut low, mut first) = (0, 0, l);
    for f in holding {
        if f.start == l && low == 0 {
            low = level + 1;
        }
        if crate::ui::window::folds::shows_closed(f) {
            return FoldInfo {
                level: level + 1,
                first: f.start,
                low_level: if low == 0 { level + 1 } else { low },
                closed: true,
            };
        }
        first = f.start;
        level += 1;
    }
    FoldInfo {
        level,
        first,
        low_level: if low == 0 { level } else { low },
        closed: false,
    }
}

/// nvim's `fill_foldcolumn`: the `fdc` cells of the fold column for line `l`.
pub(crate) fn fold_column(folds: &[Fold], l: usize, fdc: usize, fill: &FillChars) -> Vec<char> {
    let fi = fold_info(folds, l);
    let closed = usize::from(fi.closed);
    let first_level = (fi.level as isize - fdc as isize - closed as isize + 1).max(1) as usize;
    let closedcol = fdc.min(fi.level);
    (0..fdc)
        .map(|i| {
            if i >= fi.level {
                ' '
            } else if fi.closed && i + 1 == closedcol {
                fill.foldclose
            } else if fi.first == l && first_level + i >= fi.low_level {
                fill.foldopen
            } else if first_level == 1 {
                fill.foldsep
            } else if let Some(c) = fill.foldinner {
                c
            } else if first_level + i <= 9 {
                char::from(b'0' + (first_level + i) as u8)
            } else {
                '>'
            }
        })
        .collect()
}
