//! The closed folds of one view as a sorted index, built once per frame (#841): what hides a line, the
//! closed fold a row starts, and how many lines folds hide between two lines, each found by bisection. The
//! painter, the caret and the viewport ask these per line, so a walk over the slice ([`super::hidden`],
//! [`super::closed_range`]) made a frame cost the lines on screen times the folds.

use super::{shows_closed, Fold};

/// The outermost closed folds that hide lines, sorted by start and disjoint (folds are disjoint or nested,
/// so a closed fold inside another closed fold adds nothing).
#[derive(Clone, Debug, Default)]
pub struct FoldIndex {
    outer: Vec<Fold>,
    any_closed: bool,
}

/// An index over no folds.
static EMPTY: FoldIndex = FoldIndex {
    outer: Vec::new(),
    any_closed: false,
};

impl FoldIndex {
    /// The index over no folds (a pane whose folds are not shown).
    #[must_use]
    pub fn empty() -> &'static FoldIndex {
        &EMPTY
    }

    /// Index `folds`: O(F log F).
    #[must_use]
    pub fn new(folds: &[Fold]) -> FoldIndex {
        let mut closed: Vec<Fold> = folds.iter().copied().filter(shows_closed).collect();
        // Outermost first among folds that share a start (the widest range).
        closed.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
        let mut outer: Vec<Fold> = Vec::with_capacity(closed.len());
        for f in closed {
            match outer.last_mut() {
                Some(last) if f.start <= last.end => {
                    // Inside the last one (or, in a malformed set, overlapping it: keep the union, as
                    // `closed_range` does).
                    last.end = last.end.max(f.end);
                }
                _ => outer.push(f),
            }
        }
        FoldIndex {
            outer,
            any_closed: folds.iter().any(|f| f.closed),
        }
    }

    /// The outermost closed fold holding `line`, if any.
    fn holding(&self, line: usize) -> Option<&Fold> {
        let i = self.outer.partition_point(|f| f.start <= line);
        let f = self.outer.get(i.checked_sub(1)?)?;
        (line <= f.end).then_some(f)
    }

    /// [`super::closed_range`]: the line range of the outermost closed fold holding `line`.
    #[must_use]
    pub fn closed_range(&self, line: usize) -> Option<(usize, usize)> {
        self.holding(line).map(|f| (f.start, f.end))
    }

    /// [`super::hidden`]: `line` is inside a closed fold and not its first line.
    #[must_use]
    pub fn hidden(&self, line: usize) -> bool {
        self.holding(line).is_some_and(|f| line > f.start)
    }

    /// [`super::closed_starting_at`] for a line that is not [`hidden`](Self::hidden): the outermost closed
    /// fold whose summary row `line` is. (For a hidden line it is `None`: nothing paints there.)
    #[must_use]
    pub fn closed_starting_at(&self, line: usize) -> Option<&Fold> {
        self.holding(line).filter(|f| f.start == line)
    }

    /// [`super::snap_out`]: the first line of the closed fold holding `line`, else `line`.
    #[must_use]
    pub fn snap_out(&self, line: usize) -> usize {
        self.closed_range(line).map_or(line, |r| r.0)
    }

    /// [`super::hidden_between`]: the lines in `[a, b)` that closed folds hide, nested folds counted once.
    #[must_use]
    pub fn hidden_between(&self, a: usize, b: usize) -> usize {
        // The folds whose hidden lines `start+1..=end` reach `a`; they are sorted, so stop at `b`.
        let first = self.outer.partition_point(|f| f.end < a);
        self.outer[first..]
            .iter()
            .take_while(|f| f.start + 1 < b)
            .map(|f| (f.end + 1).min(b).saturating_sub((f.start + 1).max(a)))
            .sum()
    }

    /// Whether any fold is closed (a one-line one included): the viewport's fast path.
    #[must_use]
    pub fn any_closed(&self) -> bool {
        self.any_closed
    }
}
