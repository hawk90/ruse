//! The line index the frame reads (D-042 win D, D-080): the byte offset of each line start, so the
//! per-frame line math is O(log n) lookups, not O(buffer) scans.
//!
//! `render` asks "what row is the cursor on" and "where does line N start" once per pane per frame; the
//! shared `ruse_core::text::pos` helpers answer each by scanning newlines from byte 0, which the `line_math`
//! bench measured at 0.6–2.1 ms on a 100k-line buffer. A [`LineIndex`] holds the core's
//! [`DocumentSnapshot`] instead (RFC-0039 slice 1): the core carries its line starts through each edit
//! (≈18 µs at 100,000 lines, against a 1.38 ms rescan), so a refresh is an `Arc` clone plus that carry,
//! keyed on `(buffer, revision)` (sound per INV-TXN). Idle frames (cursor motion, scroll) reuse it.

use ruse_core::{BytePos, Document, DocumentId, DocumentSnapshot, Revision};

use crate::observe::cache::{CacheStats, Counters};

/// A buffer's line starts at one revision: its [`DocumentSnapshot`], read through `line_of`,
/// `nth_line_start` and the line count only (the snapshot's raw starts are interim, D-080). With no
/// snapshot yet it answers as for an empty buffer.
#[derive(Default, Clone)]
pub struct LineIndex {
    snap: Option<DocumentSnapshot>,
    /// Hits: a refresh at the held `(buffer, revision)`. Misses and rebuilds: a new snapshot taken (the
    /// core carries or rescans its line starts; the #1182 regression test counts them).
    counts: Counters,
}

impl LineIndex {
    /// The index of `doc` as it is now.
    #[must_use]
    pub fn of(doc: &Document) -> LineIndex {
        let mut idx = LineIndex::default();
        idx.refresh(doc);
        idx
    }

    /// The index of a one-off document holding `bytes`, for the tests.
    #[cfg(test)]
    pub(crate) fn of_text(bytes: &[u8]) -> LineIndex {
        LineIndex::of(&Document::new(DocumentId::FIRST, bytes))
    }

    /// Take `doc`'s snapshot unless the index already holds that buffer at its revision.
    pub fn refresh(&mut self, doc: &Document) {
        if self.is_at(doc.id(), doc.revision()) {
            self.counts.hit();
            return;
        }
        self.snap = Some(doc.snapshot());
        self.counts.miss();
        self.counts.rebuild();
    }

    /// Whether the index holds buffer `doc` at revision `rev`.
    fn is_at(&self, doc: DocumentId, rev: Revision) -> bool {
        self.snap
            .as_ref()
            .is_some_and(|s| s.id() == doc && s.revision() == rev)
    }

    /// How many times [`LineIndex::refresh`] took a new snapshot.
    #[must_use]
    pub fn builds(&self) -> u64 {
        self.counts.rebuilds
    }

    /// What this index holds and how its refreshes went (inventory rows L1 and C3): one entry, the line
    /// starts it reads (8 bytes a line, shared with the core's document while current).
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let bytes = self
            .snap
            .as_ref()
            .map_or(0, |s| s.line_count() * std::mem::size_of::<usize>());
        CacheStats::one(bytes, self.counts)
    }

    /// The 0-based row of `byte` (the line containing it; past the end, the last line) — O(log n).
    #[must_use]
    pub fn line_of(&self, byte: usize) -> usize {
        self.snap.as_ref().map_or(0, |s| s.line_of(BytePos(byte)))
    }

    /// The byte offset where 0-based `line` starts, clamped to the buffer end past the last line — O(1).
    #[must_use]
    pub fn nth_line_start(&self, line: usize) -> usize {
        self.snap.as_ref().map_or(0, |s| s.nth_line_start(line).0)
    }

    /// How many line starts the buffer has: its `\n` count plus one.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.snap.as_ref().map_or(1, DocumentSnapshot::line_count)
    }
}

/// One [`LineIndex`] per buffer that a window shows besides the focused one (#1182): each takes a new
/// snapshot only when its own buffer's revision moves.
#[derive(Default)]
pub struct PaneIndexes {
    map: std::collections::HashMap<DocumentId, LineIndex>,
}

impl PaneIndexes {
    /// Bring `doc`'s index to its current revision (a no-op when it already is).
    pub fn refresh(&mut self, doc: &Document) {
        self.map.entry(doc.id()).or_default().refresh(doc);
    }

    /// `doc`'s index at revision `rev`, if [`PaneIndexes::refresh`] took that one.
    #[must_use]
    pub fn get(&self, doc: DocumentId, rev: Revision) -> Option<&LineIndex> {
        self.map.get(&doc).filter(|ix| ix.is_at(doc, rev))
    }

    /// The line index a frame holds for buffer `doc` at revision `rev` (#2409): the focused buffer's own
    /// (`focused`: its id and index), else the one [`PaneIndexes::refresh`] took at `rev`. `None` when
    /// neither: the caller builds one ([`PaneIndexes::or_build`]) or does without, and says which.
    #[must_use]
    pub fn known<'a>(
        &'a self,
        focused: (DocumentId, &'a LineIndex),
        doc: DocumentId,
        rev: Revision,
    ) -> Option<&'a LineIndex> {
        if doc == focused.0 {
            Some(focused.1)
        } else {
            self.get(doc, rev)
        }
    }

    /// [`PaneIndexes::known`], else an index built now from `text`, buffer `doc`'s Document.
    #[must_use]
    pub fn or_build<'a>(
        &'a self,
        focused: (DocumentId, &'a LineIndex),
        doc: DocumentId,
        rev: Revision,
        text: &Document,
    ) -> std::borrow::Cow<'a, LineIndex> {
        self.known(focused, doc, rev).map_or_else(
            || std::borrow::Cow::Owned(LineIndex::of(text)),
            std::borrow::Cow::Borrowed,
        )
    }

    /// Drop the indexes of the buffers no longer shown.
    pub fn retain(&mut self, mut shown: impl FnMut(DocumentId) -> bool) {
        self.map.retain(|d, _| shown(*d));
    }

    /// The sum of every held index's [`LineIndex::stats`].
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        CacheStats::sum(self.map.values().map(LineIndex::stats))
    }

    /// Every held index, by buffer, for the differential test.
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (DocumentId, &LineIndex)> {
        self.map.iter().map(|(d, ix)| (*d, ix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruse_core::text::pos;

    #[test]
    fn matches_the_shared_pos_helpers() {
        // The index must agree with the O(n) `pos` primitives at every byte / line — it is a cache of the
        // same facts, so a differential check over a multi-line buffer pins the equivalence.
        let bytes = b"fn a() {}\n\nlet x = 1;\nend\n";
        let idx = LineIndex::of_text(bytes);
        for byte in 0..=bytes.len() {
            assert_eq!(
                idx.line_of(byte),
                pos::line_of(bytes, ruse_core::BytePos(byte)),
                "line_of @ {byte}"
            );
        }
        let lines = bytes.iter().filter(|&&b| b == b'\n').count();
        for line in 0..=lines + 2 {
            assert_eq!(
                idx.nth_line_start(line),
                pos::nth_line_start(bytes, line).0,
                "nth_line_start @ {line}"
            );
        }
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// A shadow consumer (#906): the index, refreshed by `(buffer, revision)` only, equals the `pos`
        /// scan of the current text after any run of edits, undos and redos — the revision key is never
        /// reused for other text.
        #[test]
        fn the_index_follows_any_edit_undo_redo_sequence(
            init in proptest::collection::vec(
                proptest::sample::select(b"ab\n".to_vec()), 0..16),
            ops in proptest::collection::vec(
                (0u8..4, proptest::prelude::any::<usize>(), 0usize..4,
                 proptest::collection::vec(proptest::sample::select(b"x\n".to_vec()), 0..3)),
                0..30),
        ) {
            use ruse_core::{Document, Edit, EditList, Transaction, TransactionOrigin};
            let mut doc = Document::new(DocumentId::FIRST, init);
            let mut idx = LineIndex::default();
            for (kind, p, d, ins) in ops {
                match kind {
                    0 => { doc.undo(); }
                    1 => { doc.redo(); }
                    _ => {
                        let len = doc.len();
                        let p = p % (len + 1);
                        let list = EditList::new(vec![Edit::replace(ruse_core::BytePos(p), d.min(len - p), ins)])
                            .expect("one edit");
                        doc.sync_undo();
                        doc.apply(Transaction::new(doc.revision(), list, TransactionOrigin::UserInput))
                            .expect("in range");
                    }
                }
                let bytes = doc.bytes();
                idx.refresh(&doc);
                proptest::prop_assert_eq!(idx.line_count(), pos::count_newlines(bytes) + 1);
                for b in 0..=bytes.len() {
                    proptest::prop_assert_eq!(idx.line_of(b), pos::line_of(bytes, ruse_core::BytePos(b)));
                }
                let lines = bytes.iter().filter(|&&b| b == b'\n').count();
                for l in 0..=lines + 1 {
                    proptest::prop_assert_eq!(idx.nth_line_start(l), pos::nth_line_start(bytes, l).0);
                }
            }
        }
    }

    #[test]
    fn reuses_the_snapshot_on_unchanged_revision() {
        let mut idx = LineIndex::default();
        assert_eq!((idx.line_of(5), idx.nth_line_start(3)), (0, 0), "empty");
        idx.refresh(&Document::new(DocumentId::FIRST, "a\nb\nc"));
        // Same buffer and revision, different bytes → the held snapshot is kept (proves no rebuild).
        let other = Document::new(DocumentId::FIRST, "totally different and much longer\n\n\n");
        idx.refresh(&other);
        assert_eq!(
            (idx.nth_line_start(1), idx.builds()),
            (2, 1),
            "unchanged revision keeps the old index"
        );
        // Another buffer at the same revision is another index.
        let second = ruse_core::Workspace::new("").add_buffer("x\n", None);
        idx.refresh(&Document::new(second, "x\n"));
        assert_eq!((idx.line_count(), idx.builds()), (2, 2));
    }

    /// #2409: the one choice of a pane's index. The focused buffer reads the focused index whatever the
    /// revision; another buffer reads its pane index only at the revision that index took; otherwise
    /// `known` has none and `or_build` builds one from the Document.
    #[test]
    fn a_pane_reads_the_focused_then_the_cached_index_else_builds() {
        let focused_id = DocumentId::FIRST;
        let focused = LineIndex::of_text(b"f\n");
        let other = ruse_core::Workspace::new("").add_buffer("a\nb\nc\n", None);
        let doc = Document::new(other, "a\nb\nc\n");
        let mut panes = PaneIndexes::default();
        let f = (focused_id, &focused);
        // Nothing cached: none known, one built from the Document.
        assert!(panes.known(f, other, doc.revision()).is_none());
        let built = panes.or_build(f, other, doc.revision(), &doc);
        assert!(matches!(built, std::borrow::Cow::Owned(_)));
        assert_eq!(built.line_count(), 4);
        // Cached at its revision: that one, borrowed.
        panes.refresh(&doc);
        let cached = panes.known(f, other, doc.revision()).expect("cached");
        assert!(std::ptr::eq(
            cached,
            panes.get(other, doc.revision()).unwrap()
        ));
        assert!(matches!(
            panes.or_build(f, other, doc.revision(), &doc),
            std::borrow::Cow::Borrowed(_)
        ));
        // At another revision the cache does not answer.
        let later = Revision(doc.revision().0 + 1);
        assert!(panes.known(f, other, later).is_none());
        // The focused buffer: the focused index, at any revision, even with a pane index held for it.
        panes.refresh(&Document::new(focused_id, "g\nh\n"));
        for rev in [Revision(0), later] {
            assert!(std::ptr::eq(
                panes.known(f, focused_id, rev).unwrap(),
                &focused
            ));
        }
    }
}
