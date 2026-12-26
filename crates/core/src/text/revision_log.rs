//! A document's revision and the edit lists that advanced it (RFC-0051, D-094).
//!
//! [`RevisionLog`] is the one place a [`crate::Document`]'s revision moves: [`RevisionLog::advance`] bumps it
//! by one and keeps the edit list that bump applied, in a ring bounded by [`MAX_KEPT_LISTS`] entries and
//! [`MAX_KEPT_BYTES`] of [`EditList::payload_bytes`]. [`crate::Document::edits_since`] reads it as an
//! [`EditsSince`]: applying its lists in order to the text at its base gives the current text.
//!
//! The rule is a clause of INV-TXN at rung C (D-091): the fields are private here, no constructor takes an
//! arbitrary revision (`new` starts at [`Revision::ZERO`], `successor` consumes the log it follows), the
//! type is neither `Clone` nor `Default`, and the source-scan test `crates/core/tests/guards/revision_log_sites.rs`
//! allows a new log only in `Document::new` and `Document::replacing`.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::text::anchor::Bias;
use crate::text::edit::EditList;
use crate::text::pos::{BytePos, Revision};

/// How many revision bumps a document keeps the edit lists of (RFC-0051 Q2: a constant, not an option).
pub const MAX_KEPT_LISTS: usize = 256;

/// How much edit payload ([`EditList::payload_bytes`]) a document keeps; a single list over it clears the
/// ring (RFC-0051 Q2).
pub const MAX_KEPT_BYTES: usize = 1 << 20;

/// A document's revision and the edit lists that advanced it, oldest first. Only [`RevisionLog::advance`]
/// moves it; it derives neither `Clone` nor `Default`, so no copy or default can step a revision back.
pub(crate) struct RevisionLog {
    revision: Revision,
    /// The oldest base the ring answers from: the start revision, the last clear, or past the lists the
    /// bound evicted. Always `revision - lists.len()`.
    floor: Revision,
    lists: VecDeque<Arc<EditList>>,
    /// The sum of the kept lists' [`EditList::payload_bytes`].
    bytes: usize,
    /// The bound: [`MAX_KEPT_LISTS`] and [`MAX_KEPT_BYTES`]; the unit tests lower it.
    cap: (usize, usize),
}

impl RevisionLog {
    /// A log at [`Revision::ZERO`] with nothing kept (`Document::new`).
    pub(crate) fn new() -> RevisionLog {
        RevisionLog::empty_at(Revision::ZERO, (MAX_KEPT_LISTS, MAX_KEPT_BYTES))
    }

    /// An empty log one revision past this one, its floor at its start (`Document::replacing`), as
    /// `AnchorStore::successor` is for the anchors. It consumes the old log, so no stale copy remains.
    pub(crate) fn successor(self) -> RevisionLog {
        RevisionLog::empty_at(self.revision.next(), self.cap)
    }

    fn empty_at(revision: Revision, cap: (usize, usize)) -> RevisionLog {
        RevisionLog {
            revision,
            floor: revision,
            lists: VecDeque::new(),
            bytes: 0,
            cap,
        }
    }

    /// Lower the bound, for tests that reach it with small lists.
    #[cfg(test)]
    pub(crate) fn set_cap(&mut self, lists: usize, bytes: usize) {
        self.cap = (lists, bytes);
    }

    /// The current revision.
    pub(crate) fn revision(&self) -> Revision {
        self.revision
    }

    /// Bump the revision by one and keep `applied`, the list as applied (empty for an empty transaction).
    /// The ring shares the list with its other holders (the undo node, the change log, #2569): it is never
    /// copied here. A list over the byte cap alone is not kept, and clears the ring with its floor at the
    /// new revision. Past the cap, the oldest lists leave.
    pub(crate) fn advance(&mut self, applied: Arc<EditList>) -> Revision {
        let prev = self.revision;
        self.revision = prev.next();
        // INV-TXN §1: a bump strictly advances the revision.
        debug_assert!(self.revision > prev, "a revision bump must advance");
        let size = applied.payload_bytes();
        let (max_lists, max_bytes) = self.cap;
        if size > max_bytes || max_lists == 0 {
            self.restart();
            return self.revision;
        }
        while self.lists.len() >= max_lists || self.bytes + size > max_bytes {
            let old = self
                .lists
                .pop_front()
                .expect("a list that fits the cap alone fits an empty ring");
            self.bytes -= old.payload_bytes();
            self.floor = self.floor.next();
        }
        self.lists.push_back(applied);
        self.bytes += size;
        self.assert_contiguous();
        self.revision
    }

    /// Forget every kept list: the floor becomes the current revision (`:e!` under `'undoreload'`, Q6;
    /// a list over the byte cap).
    pub(crate) fn restart(&mut self) {
        self.lists.clear();
        self.bytes = 0;
        self.floor = self.revision;
        self.assert_contiguous();
    }

    /// The lists since `base`: `Some(empty)` at the current revision, `None` below the floor or for a
    /// future base (an invariant violation: a debug assertion first, as `freshness` treats one).
    pub(crate) fn since(&self, base: Revision) -> Option<EditsSince> {
        Some(EditsSince {
            base,
            lists: self.lists_since(base)?.cloned().collect(),
        })
    }

    /// [`RevisionLog::since`] borrowed: the kept lists since `base`, oldest first, for a reader in the
    /// document itself (the line starts, #2568).
    pub(crate) fn lists_since(
        &self,
        base: Revision,
    ) -> Option<std::collections::vec_deque::Iter<'_, Arc<EditList>>> {
        if base > self.revision {
            debug_assert!(
                false,
                "edits since {base:?}, ahead of the revision {:?}",
                self.revision
            );
            return None;
        }
        if base < self.floor {
            return None;
        }
        let skip = usize::try_from(base.0 - self.floor.0).ok()?;
        Some(self.lists.range(skip..))
    }

    /// Entries are contiguous: the `i`-th kept list took `floor + i` to `floor + i + 1`.
    fn assert_contiguous(&self) {
        debug_assert_eq!(
            self.floor.0 + self.lists.len() as u64,
            self.revision.0,
            "the kept lists end at the revision"
        );
    }
}

/// The edit lists a document applied after [`EditsSince::base`], oldest first, up to
/// [`EditsSince::result`]: applying them in order to the text at `base()` gives the text at `result()`.
/// Immutable and shared by `Arc`, so it can travel with a snapshot to another thread.
#[derive(Clone, Debug)]
pub struct EditsSince {
    base: Revision,
    lists: Vec<Arc<EditList>>,
}

impl EditsSince {
    /// The revision the lists start from.
    #[must_use]
    pub fn base(&self) -> Revision {
        self.base
    }

    /// The revision the lists end at: one bump per list.
    #[must_use]
    pub fn result(&self) -> Revision {
        Revision(self.base.0 + self.lists.len() as u64)
    }

    /// The lists, oldest first: one per revision bump, an empty one for an empty transaction.
    #[must_use]
    pub fn lists(&self) -> &[Arc<EditList>] {
        &self.lists
    }

    /// Where a byte anchor at `o` in the text at `base()` is in the text at `result()`, and whether some list
    /// deleted a span it lay strictly inside: the anchor store's per-edit rule (INV-ANCHOR), list after
    /// list, with the flag an `AnchorPolicy::Invalidate` anchor keeps.
    #[must_use]
    pub fn map(&self, o: BytePos, bias: Bias) -> (BytePos, bool) {
        let (mut at, mut inside) = (o.0, false);
        for list in &self.lists {
            let (p, gone) = crate::text::anchor::map_byte_inside(list.edits(), at, bias);
            at = p;
            inside |= gone;
        }
        (BytePos(at), inside)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::edit::Edit;

    fn ins(at: usize, s: &[u8]) -> EditList {
        EditList::new(vec![Edit::insert(BytePos(at), s.to_vec())]).expect("one edit")
    }

    fn lowered(lists: usize, bytes: usize) -> RevisionLog {
        let mut log = RevisionLog::new();
        log.cap = (lists, bytes);
        log
    }

    #[test]
    fn a_new_log_answers_empty_at_its_revision_only() {
        let log = RevisionLog::new();
        assert_eq!(log.revision(), Revision::ZERO);
        let es = log.since(Revision::ZERO).expect("the current revision");
        assert!(es.lists().is_empty());
        assert_eq!(es.result(), Revision::ZERO);
    }

    #[test]
    fn the_entry_past_the_cap_evicts_the_oldest() {
        let mut log = lowered(3, usize::MAX);
        for i in 0..3 {
            log.advance(Arc::new(ins(0, &[b'a' + i])));
        }
        assert_eq!(log.since(Revision::ZERO).map(|e| e.lists().len()), Some(3));
        log.advance(Arc::new(ins(0, b"d")));
        assert!(log.since(Revision::ZERO).is_none(), "the oldest left");
        let es = log.since(Revision(1)).expect("the rest is kept");
        assert_eq!(es.lists().len(), 3);
        assert_eq!(es.lists()[0].edits()[0].ins, b"b");
        assert_eq!(es.result(), Revision(4));
    }

    #[test]
    fn the_byte_cap_evicts_the_oldest_until_the_new_list_fits() {
        let each = ins(0, b"xy").payload_bytes();
        let mut log = lowered(usize::MAX, 2 * each);
        log.advance(Arc::new(ins(0, b"ab")));
        log.advance(Arc::new(ins(0, b"cd")));
        log.advance(Arc::new(ins(0, b"ef")));
        assert!(log.since(Revision(0)).is_none());
        assert_eq!(log.since(Revision(1)).map(|e| e.lists().len()), Some(2));
        assert_eq!(log.bytes, 2 * each);
    }

    #[test]
    fn a_list_over_the_byte_cap_clears_the_ring_unkept_and_sets_the_floor() {
        let small = ins(0, b"a");
        let big = ins(0, &[b'x'; 64]);
        let mut log = lowered(usize::MAX, big.payload_bytes() - 1);
        log.advance(Arc::new(small.clone()));
        log.advance(Arc::new(small.clone()));
        let big = Arc::new(big);
        assert_eq!(log.advance(Arc::clone(&big)), Revision(3));
        assert_eq!(Arc::strong_count(&big), 1, "the over-cap list was not kept");
        assert!(log.lists.is_empty());
        assert_eq!(log.bytes, 0);
        for b in 0..3 {
            assert!(log.since(Revision(b)).is_none(), "no answer spans it: {b}");
        }
        assert!(log.since(Revision(3)).expect("floor").lists().is_empty());
        log.advance(Arc::new(small.clone()));
        assert_eq!(log.since(Revision(3)).map(|e| e.lists().len()), Some(1));
    }

    /// A list whose payload equals the byte cap fits: it is kept, alone (the cap is inclusive).
    #[test]
    fn a_list_at_the_byte_cap_is_kept() {
        let list = ins(0, &[b'x'; 16]);
        let mut log = lowered(usize::MAX, list.payload_bytes());
        log.advance(Arc::new(ins(0, b"a")));
        log.advance(Arc::new(list.clone()));
        assert!(log.since(Revision(0)).is_none(), "the older list made room");
        let es = log.since(Revision(1)).expect("the list at the cap is kept");
        assert_eq!(es.lists().len(), 1);
        assert_eq!(log.bytes, list.payload_bytes());
    }

    #[test]
    fn a_zero_entry_cap_answers_nothing_but_the_current_revision() {
        let mut log = lowered(0, MAX_KEPT_BYTES);
        log.advance(Arc::new(ins(0, b"a")));
        assert!(log.since(Revision::ZERO).is_none());
        assert!(log.since(Revision(1)).is_some());
    }

    #[test]
    fn restart_and_successor_put_the_floor_at_the_revision() {
        let mut log = RevisionLog::new();
        log.advance(Arc::new(ins(0, b"a")));
        log.advance(Arc::new(EditList::default()));
        assert_eq!(log.since(Revision::ZERO).map(|e| e.lists().len()), Some(2));
        log.restart();
        assert!(log.since(Revision(1)).is_none());
        assert!(log.since(Revision(2)).expect("floor").lists().is_empty());
        log.advance(Arc::new(ins(0, b"b")));
        let next = log.successor();
        assert_eq!(next.revision(), Revision(4));
        assert!(next.since(Revision(3)).is_none());
        assert!(next.since(Revision(4)).expect("floor").lists().is_empty());
    }

    /// A future base is an invariant violation: a debug assertion, and `None` in release.
    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "ahead of the revision"))]
    fn a_future_base_is_none_after_a_debug_assertion() {
        assert!(RevisionLog::new().since(Revision(1)).is_none());
    }

    #[test]
    fn map_keeps_the_inside_flag_across_lists() {
        let mut log = RevisionLog::new();
        // "abcdef": delete "bcd" (an anchor at 2 lies strictly inside), then insert at the start.
        log.advance(Arc::new(
            EditList::new(vec![Edit::delete(BytePos(1), 3)]).expect("one edit"),
        ));
        log.advance(Arc::new(ins(0, b"zz")));
        let es = log.since(Revision::ZERO).expect("kept");
        assert_eq!(es.map(BytePos(2), Bias::After), (BytePos(3), true));
        assert_eq!(es.map(BytePos(5), Bias::Before), (BytePos(4), false));
        // At an insertion point, the bias decides the side.
        let es = log.since(Revision(1)).expect("kept");
        assert_eq!(es.map(BytePos(0), Bias::After), (BytePos(2), false));
        assert_eq!(es.map(BytePos(0), Bias::Before), (BytePos(0), false));
    }
}
