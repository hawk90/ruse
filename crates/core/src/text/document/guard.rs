//! [`DocumentMut`]: a live buffer's document, lent mutably without a way to replace it (INV-TXN, #2588).
//!
//! A `&mut Document` lets its holder put a whole new `Document` in its place (`*d = …`, `mem::swap`,
//! `mem::replace`): the text changes with no transaction, the revision starts again at 0 (F-001, the
//! `(id, rev)` caches) and the old document's anchors are dropped without retirement (D-081). So the
//! [`crate::Workspace`] and the [`crate::EditorState`] lend a buffer's document only through this guard. It
//! reads as a `&Document` ([`Deref`]); there is no `DerefMut`, so none of those forms compiles. It forwards
//! the mutators that change no text: anchors, the undo grouping, the saved and modified state, the kind and
//! `'modifiable'`, and the change and metadata records. The text changes only on the transaction path
//! (`EditorState::apply_txn` and its siblings, `Workspace::apply_edits`).
//!
//! A test that drives a document directly reaches the `&mut Document` through [`DocumentMut::unguarded`],
//! which is in `clippy.toml`'s INV-TXN `disallowed-methods` list beside `Document::apply`.
//!
//! The planted violations, each refused by the compiler with the error it names (E0594: assignment through a
//! `Deref`-only value; E0596: a `&mut` borrow of one; E0616: a private field). Stable rustdoc checks only
//! that each fails to compile; nightly rustdoc also checks the codes (`cargo +nightly test -p ruse-core --doc`):
//!
//! ```compile_fail,E0594
//! # use ruse_core::{Document, DocumentId, EditorState, Workspace};
//! let mut ws = Workspace::new("a\n");
//! *ws.focused_doc_mut() = Document::new(DocumentId::FIRST, "x"); // assignment: no `DerefMut`
//! ```
//!
//! ```compile_fail,E0596
//! # use ruse_core::{Document, DocumentId, EditorState, Workspace};
//! let mut ws = Workspace::new("a\n");
//! let mut other = Document::new(DocumentId::FIRST, "x");
//! std::mem::swap(&mut *ws.focused_doc_mut(), &mut other); // swap: no `DerefMut`
//! ```
//!
//! ```compile_fail,E0596
//! # use ruse_core::{Document, DocumentId, EditorState, Workspace};
//! let mut ws = Workspace::new("a\n");
//! let id = ws.focused_buffer();
//! let mut d = ws.document_mut(id).expect("live");
//! let _old = std::mem::replace(&mut *d, Document::new(DocumentId::FIRST, "x")); // replace
//! ```
//!
//! ```compile_fail,E0594
//! # use ruse_core::{Document, DocumentId, EditorState};
//! let mut st = EditorState::new("a\n");
//! *st.doc_mut() = Document::new(DocumentId::FIRST, "x"); // an editor's own document
//! ```
//!
//! ```compile_fail,E0616
//! # use ruse_core::{Document, DocumentId, EditorState};
//! let mut st = EditorState::new("a\n");
//! st.doc = Document::new(DocumentId::FIRST, "x"); // the field is private
//! ```
//!
//! ```compile_fail,E0616
//! # use ruse_core::{EditorState, Workspace};
//! let mut ws = Workspace::new("a\n");
//! *ws.focused_doc_mut() = EditorState::new("x").doc; // #2588's form
//! ```
//!
//! The same code with the guard used as it is meant to compiles (the control for the cases above):
//!
//! ```
//! # use ruse_core::{Document, DocumentId, EditorState, Workspace};
//! let mut ws = Workspace::new("a\n");
//! let other = Document::new(DocumentId::FIRST, "x");
//! let mut d = ws.focused_doc_mut();
//! d.mark_saved();
//! assert_eq!(d.bytes(), b"a\n");
//! assert_eq!(other.bytes(), b"x");
//! let mut st = EditorState::new("a\n");
//! st.doc_mut().set_modifiable(false);
//! assert!(!st.doc().is_modifiable());
//! drop(d);
//! let id = ws.focused_buffer();
//! let mut d = ws.document_mut(id).expect("live");
//! d.mark_unsaved();
//! assert_eq!(d.bytes(), b"a\n");
//! ```

use std::ops::Deref;

use super::{BufferKind, Document};
use crate::text::anchor::{AnchorId, AnchorNs, AnchorPolicy, Bias, LineGravity, Tracked};
use crate::text::cause::{Cause, ChangeMeta};
use crate::text::change_log::{ChangeDrain, ChangeLogCap};
use crate::text::pos::BytePos;
use crate::text::undo::UndoLimits;

/// A live document lent mutably for everything but its text (module docs).
pub struct DocumentMut<'a>(&'a mut Document);

impl<'a> DocumentMut<'a> {
    /// Lend `doc`. Only the owners of live documents (the workspace and the editor) lend one.
    pub(crate) fn new(doc: &'a mut Document) -> DocumentMut<'a> {
        DocumentMut(doc)
    }

    /// The `&mut Document` behind the guard, for a test that drives the document directly (it can then
    /// replace it). Banned under INV-TXN in `clippy.toml`; nothing outside tests calls it.
    pub fn unguarded(&mut self) -> &mut Document {
        self.0
    }

    /// [`Document::set_kind`].
    pub fn set_kind(&mut self, kind: BufferKind) {
        self.0.set_kind(kind);
    }

    /// [`Document::create_line_anchor`].
    pub fn create_line_anchor(&mut self, offset: BytePos, gravity: LineGravity) -> AnchorId {
        self.0.create_line_anchor(offset, gravity)
    }

    /// [`Document::create_line_anchor_in`].
    pub fn create_line_anchor_in(
        &mut self,
        ns: AnchorNs,
        offset: BytePos,
        gravity: LineGravity,
    ) -> AnchorId {
        self.0.create_line_anchor_in(ns, offset, gravity)
    }

    /// [`Document::create_anchor`].
    pub fn create_anchor(&mut self, offset: BytePos, bias: Bias, policy: AnchorPolicy) -> AnchorId {
        self.0.create_anchor(offset, bias, policy)
    }

    /// [`Document::create_anchor_in`].
    pub fn create_anchor_in(
        &mut self,
        ns: AnchorNs,
        offset: BytePos,
        bias: Bias,
        policy: AnchorPolicy,
    ) -> AnchorId {
        self.0.create_anchor_in(ns, offset, bias, policy)
    }

    /// [`Document::create_anchors`].
    pub fn create_anchors(
        &mut self,
        specs: impl IntoIterator<Item = (BytePos, Bias, AnchorPolicy)>,
    ) -> Vec<AnchorId> {
        self.0.create_anchors(specs)
    }

    /// [`Document::create_anchors_in`].
    pub fn create_anchors_in(
        &mut self,
        ns: AnchorNs,
        specs: impl IntoIterator<Item = (BytePos, Bias, AnchorPolicy)>,
    ) -> Vec<AnchorId> {
        self.0.create_anchors_in(ns, specs)
    }

    /// [`Document::remove_anchors`].
    pub fn remove_anchors(&mut self, ids: impl IntoIterator<Item = AnchorId>) -> usize {
        self.0.remove_anchors(ids)
    }

    /// [`Document::remove_anchor`].
    pub fn remove_anchor(&mut self, id: AnchorId) -> bool {
        self.0.remove_anchor(id)
    }

    /// [`Document::clear_anchors`].
    pub fn clear_anchors(&mut self, ns: AnchorNs) -> usize {
        self.0.clear_anchors(ns)
    }

    /// [`Document::pin_tracked`].
    pub fn pin_tracked(&mut self, tracked: &[Tracked]) -> usize {
        self.0.pin_tracked(tracked)
    }

    /// [`Document::take_pinned`].
    pub fn take_pinned(&mut self) -> Vec<Tracked> {
        self.0.take_pinned()
    }

    /// [`Document::begin_undo_block`].
    pub fn begin_undo_block(&mut self) {
        self.0.begin_undo_block();
    }

    /// [`Document::end_undo_block`].
    pub fn end_undo_block(&mut self) {
        self.0.end_undo_block();
    }

    /// [`Document::mark_saved`].
    pub fn mark_saved(&mut self) {
        self.0.mark_saved();
    }

    /// [`Document::set_modifiable`].
    pub fn set_modifiable(&mut self, on: bool) {
        self.0.set_modifiable(on);
    }

    /// [`Document::mark_unsaved`].
    pub fn mark_unsaved(&mut self) {
        self.0.mark_unsaved();
    }

    /// [`Document::sync_undo`].
    pub fn sync_undo(&mut self) {
        self.0.sync_undo();
    }

    /// [`Document::record_changes`].
    pub fn record_changes(&mut self, on: bool) {
        self.0.record_changes(on);
    }

    /// [`Document::set_change_log_cap`].
    pub fn set_change_log_cap(&mut self, cap: ChangeLogCap) {
        self.0.set_change_log_cap(cap);
    }

    /// [`Document::set_cause`].
    pub fn set_cause(&mut self, cause: Option<Cause>) {
        self.0.set_cause(cause);
    }

    /// [`Document::record_change_meta`].
    pub fn record_change_meta(&mut self, on: bool) {
        self.0.record_change_meta(on);
    }

    /// [`Document::drain_change_meta`].
    pub fn drain_change_meta(&mut self, out: &mut Vec<ChangeMeta>) -> u64 {
        self.0.drain_change_meta(out)
    }

    /// [`Document::drain_changes`].
    pub fn drain_changes(&mut self) -> ChangeDrain {
        self.0.drain_changes()
    }

    /// [`Document::set_undo_limits`].
    pub fn set_undo_limits(&mut self, limits: UndoLimits) {
        self.0.set_undo_limits(limits);
    }
}

/// A `&mut Document` already held (a test's bare document) lends the same guard: it adds nothing the holder
/// could not already do.
impl<'a> From<&'a mut Document> for DocumentMut<'a> {
    fn from(doc: &'a mut Document) -> DocumentMut<'a> {
        DocumentMut(doc)
    }
}

impl Deref for DocumentMut<'_> {
    type Target = Document;

    fn deref(&self) -> &Document {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::DocumentMut;
    use crate::text::anchor::{AnchorNs, AnchorPolicy, Bias, LineGravity};
    use crate::text::cause::CauseSeq;
    use crate::text::change_log::ChangeLogCap;
    use crate::text::document::{BufferKind, Document, DocumentId};
    use crate::text::edit::{Edit, EditList};
    use crate::text::pos::BytePos;
    use crate::text::transaction::{Transaction, TransactionOrigin};
    use crate::text::undo::UndoLimits;

    /// Every forwarder changes no text and no revision: the guard lends only what INV-TXN leaves outside the
    /// transaction path (#2588). Each call is checked on its own against the text and revision before it.
    #[test]
    fn no_forwarder_changes_the_text_or_the_revision() {
        let mut doc = Document::new(DocumentId::FIRST, "one\ntwo\n");
        let edit = EditList::new(vec![Edit::insert(BytePos(0), "zero\n")]).unwrap();
        doc.apply(Transaction::new(
            doc.revision(),
            edit,
            TransactionOrigin::UserInput,
        ))
        .unwrap();
        let mut g = DocumentMut::from(&mut doc);
        let (bytes, rev) = (g.bytes().to_vec(), g.revision());
        let check = |name: &str, g: &DocumentMut<'_>| {
            assert_eq!(g.bytes(), &bytes[..], "{name} changed the text");
            assert_eq!(g.revision(), rev, "{name} changed the revision");
        };
        let ns = AnchorNs::new(7);
        g.set_kind(BufferKind::NoFile);
        check("set_kind", &g);
        let a = g.create_line_anchor(BytePos(5), LineGravity::Keep);
        check("create_line_anchor", &g);
        g.create_line_anchor_in(ns, BytePos(5), LineGravity::Drop);
        check("create_line_anchor_in", &g);
        let b = g.create_anchor(BytePos(1), Bias::Before, AnchorPolicy::Clamp);
        check("create_anchor", &g);
        g.create_anchor_in(ns, BytePos(2), Bias::After, AnchorPolicy::Invalidate);
        check("create_anchor_in", &g);
        let many = g.create_anchors([(BytePos(3), Bias::After, AnchorPolicy::Clamp)]);
        check("create_anchors", &g);
        g.create_anchors_in(ns, [(BytePos(4), Bias::Before, AnchorPolicy::Clamp)]);
        check("create_anchors_in", &g);
        g.remove_anchors(many);
        check("remove_anchors", &g);
        g.remove_anchor(a);
        check("remove_anchor", &g);
        g.clear_anchors(ns);
        check("clear_anchors", &g);
        g.pin_tracked(&[]);
        check("pin_tracked", &g);
        g.take_pinned();
        check("take_pinned", &g);
        g.begin_undo_block();
        check("begin_undo_block", &g);
        g.end_undo_block();
        check("end_undo_block", &g);
        g.mark_saved();
        check("mark_saved", &g);
        g.set_modifiable(false);
        check("set_modifiable", &g);
        g.mark_unsaved();
        check("mark_unsaved", &g);
        g.sync_undo();
        check("sync_undo", &g);
        g.record_changes(true);
        check("record_changes", &g);
        g.set_change_log_cap(ChangeLogCap::default());
        check("set_change_log_cap", &g);
        g.set_cause(Some(CauseSeq::new().next_cause()));
        check("set_cause", &g);
        g.record_change_meta(true);
        check("record_change_meta", &g);
        g.drain_change_meta(&mut Vec::new());
        check("drain_change_meta", &g);
        let _ = g.drain_changes();
        check("drain_changes", &g);
        g.set_undo_limits(UndoLimits::default());
        check("set_undo_limits", &g);
        g.remove_anchor(b);
        check("remove_anchor (second)", &g);
    }
}
