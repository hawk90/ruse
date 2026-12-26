//! Immutable, revision-stamped document snapshots (C-QUERY, INV-QUERY-SNAPSHOT).
//!
//! A [`DocumentSnapshot`] is an immutable view of one document at one revision. It exposes only `&self`
//! readers and hands out no `&mut` and no owned inner buffer, so INV-QUERY-SNAPSHOT is *structural*: a
//! holder can, at worst, read a slightly old document. Cloning is O(1) — a handful of `Arc` bumps — and
//! so is a second [`crate::Document::snapshot`] at the same revision: the text is shared, and the line
//! starts and the frozen anchor index are made lazily, on the first snapshot (or read) after a change, then
//! shared, never copied per snapshot (query-and-snapshot §2, D-080).

use std::sync::Arc;

use crate::text::anchor::{AnchorId, Resolved};
use crate::text::document::{BufferKind, DocumentId};
use crate::text::pos::{BytePos, Revision};

/// Anchor positions frozen at one revision (query-and-snapshot §2 `AnchorIndex`). Frozen on the first
/// snapshot after a change and shared by `Arc`; a snapshot borrows it rather than re-resolving the store.
#[derive(Debug, Default)]
pub struct AnchorIndex {
    entries: Vec<(AnchorId, Resolved)>,
}

impl AnchorIndex {
    pub(crate) fn from_entries(entries: Vec<(AnchorId, Resolved)>) -> AnchorIndex {
        AnchorIndex { entries }
    }

    /// Resolve `id` as of this index's revision, or `None` if it was not live then.
    #[must_use]
    pub fn resolve(&self, id: AnchorId) -> Option<Resolved> {
        self.entries.iter().find(|(k, _)| *k == id).map(|(_, r)| *r)
    }

    /// Every frozen anchor, ascending by offset.
    #[must_use]
    pub fn all(&self) -> &[(AnchorId, Resolved)] {
        &self.entries
    }
}

/// An immutable view of a document at a single revision: its id, revision, buffer kind, text, line starts
/// and frozen anchors (D-080). Holds no View state (INV-DOC-VIEW). Holding one pins its text and its line starts
/// (8 bytes a line).
#[derive(Clone)]
pub struct DocumentSnapshot {
    id: DocumentId,
    revision: Revision,
    /// The buffer's kind when the snapshot was taken (RFC-0039 slice 6, D-081): a holder asks the snapshot,
    /// not the live Document, whether it may write, journal or hand the text to a server.
    kind: BufferKind,
    text: Arc<Vec<u8>>,
    /// [`crate::Document::line_starts`] at this revision. Interim (D-080, D-083): readers go through
    /// [`DocumentSnapshot::line_of`], [`DocumentSnapshot::nth_line_start`] and
    /// [`DocumentSnapshot::line_count`], so a later text store replaces this field, not its callers.
    lines: Arc<Vec<usize>>,
    anchors: Arc<AnchorIndex>,
}

impl DocumentSnapshot {
    pub(crate) fn new(
        id: DocumentId,
        revision: Revision,
        kind: BufferKind,
        text: Arc<Vec<u8>>,
        lines: Arc<Vec<usize>>,
        anchors: Arc<AnchorIndex>,
    ) -> DocumentSnapshot {
        DocumentSnapshot {
            id,
            revision,
            kind,
            text,
            lines,
            anchors,
        }
    }

    /// The document this snapshot is a view of.
    #[must_use]
    pub fn id(&self) -> DocumentId {
        self.id
    }

    /// The revision this snapshot is a view of.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// The buffer's kind when this snapshot was taken ([`crate::Document::kind`]): a later
    /// [`crate::Document::set_kind`] does not change it (INV-QUERY-SNAPSHOT).
    #[must_use]
    pub fn kind(&self) -> BufferKind {
        self.kind
    }

    /// The document bytes at this revision.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.text
    }

    /// A shared handle on the bytes at this revision (an `Arc` clone, no copy), as
    /// [`crate::Document::text_arc`] gives: for a cache that keeps the text it last derived from (the
    /// highlighter's incremental reparse, RFC-0039 R3).
    #[must_use]
    pub fn text_arc(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.text)
    }

    /// The document as UTF-8 text, or `None` if the bytes are not valid UTF-8.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.text).ok()
    }

    /// Length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Whether the document is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The 0-based row of `at` (clamped to the end), the number of `\n` before it, in `O(log n)`
    /// ([`crate::Document::line_of`]).
    #[must_use]
    pub fn line_of(&self, at: BytePos) -> usize {
        let at = at.0.min(self.text.len());
        self.lines.partition_point(|&s| s <= at) - 1
    }

    /// Where the 0-based `line`-th line starts, clamped to the end, in `O(1)`
    /// ([`crate::Document::nth_line_start`]).
    #[must_use]
    pub fn nth_line_start(&self, line: usize) -> BytePos {
        BytePos(self.lines.get(line).copied().unwrap_or(self.text.len()))
    }

    /// How many line starts the text has: one more than its `\n` count, so a final newline is followed by
    /// an empty last line here ([`crate::Document::line_starts`]'s length).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Every line start ([`crate::Document::line_starts`]). Interim (D-080): new callers use
    /// [`DocumentSnapshot::line_of`], [`DocumentSnapshot::nth_line_start`] and
    /// [`DocumentSnapshot::line_count`], which a later text store (D-083) keeps.
    #[must_use]
    pub fn line_starts(&self) -> &[usize] {
        &self.lines
    }

    /// Resolve an anchor as of this snapshot's revision (INV-QUERY-SNAPSHOT: a stable, frozen answer,
    /// unaffected by edits made after the snapshot was taken).
    #[must_use]
    pub fn resolve(&self, id: AnchorId) -> Option<Resolved> {
        self.anchors.resolve(id)
    }

    /// Every anchor frozen in this snapshot, ascending by offset.
    #[must_use]
    pub fn anchors(&self) -> &[(AnchorId, Resolved)] {
        self.anchors.all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snapshot crosses threads (a background job reads one, D-080): checked at compile time.
    #[test]
    fn a_snapshot_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DocumentSnapshot>();
    }

    /// RFC-0039 slice 6 (#971): a snapshot keeps the kind it was taken with; a later `set_kind` or edit
    /// changes the next snapshot only (INV-QUERY-SNAPSHOT).
    #[test]
    fn a_snapshot_keeps_the_kind_it_was_taken_with() {
        let mut doc = crate::Document::new(DocumentId::FIRST, "a\n");
        let normal = doc.snapshot();
        assert_eq!(normal.kind(), BufferKind::Normal);
        doc.set_kind(BufferKind::NoFile);
        let nofile = doc.snapshot();
        assert_eq!(
            normal.kind(),
            BufferKind::Normal,
            "the held snapshot keeps its kind"
        );
        assert_eq!(nofile.kind(), BufferKind::NoFile);
        assert_eq!(normal.revision(), nofile.revision(), "set_kind is no edit");
        assert_eq!(nofile.clone().kind(), BufferKind::NoFile);
    }

    /// A terminal buffer's snapshot is `Terminal`, before and after Terminal-Normal replaces its text
    /// (`Workspace::replace_snapshot`, RFC-0040 R4).
    #[test]
    fn a_terminal_snapshot_is_terminal() {
        let mut w = crate::Workspace::new(b"a\n".to_vec());
        let t = w.add_buffer_of(BufferKind::Terminal, Vec::new(), Some("term".into()));
        let before = w.document(t).expect("live").snapshot();
        assert!(w.replace_snapshot(t, b"$ ls\n".to_vec(), true, 0));
        let after = w.document(t).expect("live").snapshot();
        assert_eq!(before.kind(), BufferKind::Terminal);
        assert_eq!(after.kind(), BufferKind::Terminal);
        assert_eq!(after.bytes(), b"$ ls\n");
        assert_eq!(w.focused().doc.snapshot().kind(), BufferKind::Normal);
    }
}
