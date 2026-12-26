//! The editable Document — atomic transaction apply, undo/redo, and the anchor store, tied together
//! (INV-TXN, INV-UNDO, INV-ANCHOR).
//!
//! Every mutation goes through [`Document::apply`], which enforces INV-TXN (a stale `base_revision` is
//! refused; a successful apply strictly increases the revision) and F-001 atomicity (bounds are checked
//! *before* any byte moves, so a rejected transaction leaves the document untouched). Undo/redo
//! *navigate* the undo tree, re-applying stored inverse/forward edits as new revisions without creating
//! new undo nodes (persistence §7).

use std::num::NonZeroU64;
use std::sync::Arc;

use std::collections::HashMap;

use crate::text::anchor::{
    AnchorId, AnchorNs, AnchorPolicy, AnchorStore, Bias, LineGravity, LineMap, Resolved, Tracked,
};
use crate::text::cause::{Cause, ChangeMeta, ChangeMetaLog};
use crate::text::change_log::{ChangeDrain, ChangeEntry, ChangeKind, ChangeLog, ChangeLogCap};
use crate::text::edit::{Edit, EditError, EditList};
use crate::text::line_undo::LineUndo;
use crate::text::pos::{BytePos, Revision};
use crate::text::revision_log::{EditsSince, RevisionLog};
use crate::text::snapshot::{AnchorIndex, DocumentSnapshot};
use crate::text::transaction::{GroupHint, Transaction, TransactionOrigin};
use crate::text::undo::{MonotonicSeq, UndoHistory, UndoLimits, UndoStep};
use crate::text::undo_cursor::{self, UndoCursor};

/// A buffer handle (INV-HANDLE, D-081). **Scope: session.** Ids count from 1 and are never reused within
/// a process (nvim's buffer numbers, B1), so a retired id resolves to `None`, never to another buffer;
/// no generation is needed. The number is what the user sees and types (`:ls`, `:b N`, E86): read it
/// with [`DocumentId::number`], look a typed one up with [`Workspace::buffer`](crate::Workspace::buffer).
/// The field is private: only the workspace issues ids. **Never persisted or sent** (ID-003): the
/// journal, trace, LSP and remote protocols name a buffer by its path (the `no_process_ids` scan).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DocumentId(NonZeroU64);

impl DocumentId {
    /// The id of a workspace's first buffer, and of an [`EditorState`](crate::EditorState)'s or any
    /// stand-alone Document's. Every session issues it, so naming it forges nothing.
    pub const FIRST: DocumentId = DocumentId(NonZeroU64::MIN);

    /// The buffer number the user sees and types (`:ls`, `:b N`): 1 for the first buffer.
    #[must_use]
    pub fn number(self) -> u64 {
        self.0.get()
    }

    /// Buffer number `n` as an id, whether or not it was issued: for the core's tests (a stale or
    /// never-issued id). Outside the core a typed number goes through `Workspace::buffer`.
    #[cfg(test)]
    pub(crate) fn numbered(n: u64) -> DocumentId {
        DocumentId(NonZeroU64::new(n).expect("buffer numbers start at 1"))
    }

    /// The live buffer number `n` might name: `None` for 0, which no buffer has.
    pub(crate) fn from_number(n: u64) -> Option<DocumentId> {
        NonZeroU64::new(n).map(DocumentId)
    }

    /// The id the workspace issues after this one (ids only grow, so the arena stays sorted by a push).
    pub(crate) fn next(self) -> DocumentId {
        DocumentId(
            self.0
                .checked_add(1)
                .expect("2^64 buffers are never issued"),
        )
    }
}

/// What kind of buffer a Document is (RFC-0040 R4, D-081, INV-BUFFER-KIND), by nvim's `'buftype'` names.
/// More variants (`NoWrite`, `AcWrite`, `Help`, `Prompt`, `Quickfix`) come with their consumers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum BufferKind {
    /// A buffer that may have a file (`'buftype'` empty): written, journaled and given to a language server.
    #[default]
    Normal,
    /// A buffer that never has a file (`'buftype'` `nofile`): RFC-0034's command-line window.
    NoFile,
    /// A terminal's lines (`'buftype'` `terminal`, F-011): replaced by snapshot with no undo
    /// ([`crate::Workspace::replace_snapshot`]), never written, journaled or given to a server.
    Terminal,
}

/// Why a transaction could not be applied — a typed, expected failure (INV-ERR-CLASS), never a panic.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TxnError {
    /// The edit set was computed against a revision the document has already moved past (INV-TXN).
    StaleBaseRevision { base: Revision, current: Revision },
    /// An edit reaches past the end of the document; the document is left untouched (F-001 atomicity).
    OutOfRange { pos: usize, del: usize, len: usize },
}

/// An in-memory editable document: bytes + revision + anchors + undo history.
pub struct Document {
    id: DocumentId,
    // `Arc<Vec<u8>>` (not `Arc<[u8]>`) so a committed edit MOVES the freshly-built buffer into the Arc
    // (`Arc::new`) instead of copying it a second time (`Arc::from(vec)` reallocates + memcpy). Reads still
    // yield `&[u8]` via deref; clones for snapshots stay a refcount bump. Saves one O(n) copy per edit.
    text: Arc<Vec<u8>>,
    /// The revision and the edit lists that advanced it (RFC-0051): only [`RevisionLog::advance`] moves it.
    log: RevisionLog,
    anchors: AnchorStore,
    undo: UndoHistory,
    anchor_index: std::sync::OnceLock<Arc<AnchorIndex>>,
    /// Where every line starts ([`Document::line_starts`]), made on first use after each change. Behind an
    /// `Arc` (not `Arc<[usize]>`, whose `From<Vec>` copies) so a [`DocumentSnapshot`] shares it (D-080).
    line_starts: std::sync::OnceLock<Arc<Vec<usize>>>,
    /// The line starts as they were made before the latest changes, and the revision they were made at:
    /// the next [`Document::line_starts`] carries them through the edit lists the revision log kept since
    /// then instead of scanning the text. The lists are the log's, read in place, not copies (#2568). A
    /// snapshot still holding the starts does not block the carry: it reads them, it does not take them.
    line_starts_before: Option<(Arc<Vec<usize>>, Revision)>,
    saved_node: Option<MonotonicSeq>,
    /// How many times [`Document::mark_saved`] ran: a reader notices a save by its change (RFC-0044 R7).
    saves: u64,
    /// The line Vim's `U` restores ([`Document::line_undo_tracked`]).
    line_undo: LineUndo,
    /// Which text-entry changes make an undo entry of their own (#1631).
    insert_save: undo_cursor::InsertSave,
    /// An open undo block ([`Document::begin_undo_block`]): `Some(joining)`, where `joining` turns true once
    /// the block's first change is recorded and every later change then joins its undo group.
    undo_block: Option<bool>,
    /// INV-TEXT-TERMINATED is kept (RFC-0024 §4): the editor turns it on for each command of Vim's line
    /// model, and off for the Emacs profile, whose buffer is bytes and whose final newline is text a command
    /// may delete. Off for a Document edited directly (a reload, a recovery, its own tests).
    keep_final_newline: bool,
    /// Per undo group, the restorable [`Tracked`] positions as they were when the group began (Vim's
    /// `uh_namedm`/`uh_visual`): undoing the group puts them back, and keeps the ones it replaced for the
    /// redo (#686).
    mark_undo: HashMap<u64, Vec<Option<(usize, usize)>>>,
    /// Positions carried for Views at rest ([`Document::pin_tracked`]).
    pinned: Vec<Tracked>,
    /// The applied changes a recovery journal drains ([`Document::drain_changes`], RFC-0023 §1).
    changes: ChangeLog,
    /// Vim's `'modifiable'` (#619): when off, the editor refuses every command that would change the text
    /// (`E21`, [`crate::editor`]). A reload from the file is not such a command.
    modifiable: bool,
    /// The buffer's kind ([`BufferKind`]); a replace keeps it.
    kind: BufferKind,
    /// The input the next changes are stamped with ([`Document::set_cause`], RFC-0040 R6); a replace
    /// keeps it.
    cause: Option<Cause>,
    /// The change-metadata record the diagnostic log drains ([`Document::drain_change_meta`]); a replace
    /// keeps it, with what it holds.
    meta: ChangeMetaLog,
}

mod canary;
mod guard;

pub use guard::DocumentMut;

/// nvim's message for a change to a buffer with `'nomodifiable'`.
pub const E21: &str = "E21: Cannot make changes, 'modifiable' is off";

impl Document {
    /// Open a document with `initial` bytes at [`Revision::ZERO`]. It starts *unsaved*
    /// ([`Document::is_modified`] is true until [`Document::mark_saved`]); a document loaded from disk
    /// marks itself saved at open.
    pub fn new(id: DocumentId, initial: impl Into<Vec<u8>>) -> Document {
        Document::starting_at(id, initial, RevisionLog::new(), AnchorStore::new())
    }

    /// A document that REPLACES `prev` under its id (a reload from disk, `:e!`; a terminal snapshot):
    /// its revisions continue past `prev`'s, so one id never shows a revision twice (F-001 monotonic; a
    /// cache keyed on `(id, revision)` cannot mistake the new text for the old, #687), and its anchor store
    /// succeeds `prev`'s with every anchor gone and every generation bumped, so no anchor id issued before
    /// resolves, aliases a new anchor or removes one (RFC-0040 R2, D-081, #2074). It keeps `prev`'s
    /// [`BufferKind`]: a terminal's snapshot is still a terminal. `origin` is who replaced it, which the change
    /// record names the replace by (INV-ORIGIN, #2476): [`TransactionOrigin::Reload`] for a re-read.
    pub fn replacing(
        prev: Document,
        initial: impl Into<Vec<u8>>,
        origin: TransactionOrigin,
    ) -> Document {
        let (kind, cause, base) = (prev.kind, prev.cause, prev.log.revision());
        let log = prev.log.successor();
        let mut d = Document::starting_at(prev.id, initial, log, prev.anchors.successor());
        d.kind = kind;
        d.cause = cause;
        d.meta = prev.meta;
        // The replace is a change the log names too, by the origin of whoever replaced the text.
        d.note_change(base, origin);
        d
    }

    fn starting_at(
        id: DocumentId,
        initial: impl Into<Vec<u8>>,
        log: RevisionLog,
        anchors: AnchorStore,
    ) -> Document {
        let text: Arc<Vec<u8>> = Arc::new(initial.into());
        let mut d = Document {
            id,
            text,
            undo: UndoHistory::new(log.revision()),
            log,
            anchors,
            anchor_index: std::sync::OnceLock::new(),
            line_starts: std::sync::OnceLock::new(),
            line_starts_before: None,
            saved_node: None,
            saves: 0,
            line_undo: LineUndo::default(),
            insert_save: undo_cursor::InsertSave::default(),
            undo_block: None,
            keep_final_newline: false,
            mark_undo: HashMap::new(),
            pinned: Vec::new(),
            changes: ChangeLog::default(),
            modifiable: true,
            kind: BufferKind::Normal,
            cause: None,
            meta: ChangeMetaLog::default(),
        };
        d.rebuild_index();
        d
    }

    /// This document's handle.
    #[must_use]
    pub fn id(&self) -> DocumentId {
        self.id
    }

    /// What kind of buffer this is (`'buftype'`, RFC-0040 R4).
    #[must_use]
    pub fn kind(&self) -> BufferKind {
        self.kind
    }

    /// Make this a buffer of kind `kind` (`'buftype'`, RFC-0040 R4).
    pub fn set_kind(&mut self, kind: BufferKind) {
        self.kind = kind;
    }

    /// The current revision.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.log.revision()
    }

    /// The edit lists applied since `base`, oldest first (RFC-0051): applying them in order to the text at
    /// `base` gives the current text. `Some` with no lists at the current revision; `None` when a bump since
    /// `base` is not kept (past the bound of [`crate::MAX_KEPT_LISTS`] lists or [`crate::MAX_KEPT_BYTES`],
    /// across a [`Document::replacing`] or a [`Document::reread_undoable`]) or for a future `base`.
    #[must_use]
    pub fn edits_since(&self, base: Revision) -> Option<EditsSince> {
        self.log.since(base)
    }

    /// The current document bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.text
    }

    /// A cheap, owned handle to the current buffer: an `Arc` clone (refcount bump, no copy). Since a
    /// committed edit MOVES a freshly-built `Vec` into a new `Arc` (see [`Document::text`]), a held snapshot
    /// keeps pointing at the bytes it captured — so callers that need the buffer to outlive a later
    /// `&mut Document` borrow (e.g. the per-frame render snapshot) can hold this instead of copying with
    /// `bytes().to_vec()`. Deref-coerces to `&[u8]` at every use site.
    #[must_use]
    pub fn text_arc(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.text)
    }

    /// The byte offset where each line starts: `0`, then one past every `\n` (so a final newline is
    /// followed by the start of an empty last line). Built in one pass on the first call after a change
    /// and kept until the next, so a command that looks lines up many times scans the text once (#1257).
    #[must_use]
    pub fn line_starts(&self) -> &[usize] {
        self.line_starts_arc()
    }

    /// [`Document::line_starts`] as the shared handle a [`DocumentSnapshot`] keeps.
    fn line_starts_arc(&self) -> &Arc<Vec<usize>> {
        self.line_starts.get_or_init(|| {
            let carried = self.line_starts_before.as_ref().and_then(|(starts, base)| {
                // The log no longer holds every list since the base (its bound evicted one, a list over its
                // byte cap cleared it, `:e!` restarted it): scan instead.
                let mut lists = self.log.lists_since(*base)?;
                if lists.len() > MAX_CARRIED {
                    return None;
                }
                let Some(first) = lists.next() else {
                    return Some(Vec::clone(starts));
                };
                Some(lists.fold(carried_line_starts(starts, first), |c, edits| {
                    carried_line_starts(&c, edits)
                }))
            });
            Arc::new(carried.unwrap_or_else(|| line_starts_of(&self.text)))
        })
    }

    /// The text is about to change by the next list the revision log keeps: keep the line starts made
    /// before it, if any, with the revision they hold at, for the next [`Document::line_starts`] to carry
    /// through the log's lists since then (`O(lines)` per change, with no text scan). Changes with no
    /// lookup between them compose: the starts last made stay, the lists queue in the log, so a key that
    /// makes several transactions before a frame reads (`xP`, a mapping) still carries (RFC-0042 R1). A
    /// run longer than [`MAX_CARRIED`] drops them instead, where one scan costs less than the carries.
    /// Called before the log advances.
    fn carry_line_starts(&mut self) {
        let now = self.revision();
        if let Some(starts) = std::mem::take(&mut self.line_starts).into_inner() {
            self.line_starts_before = Some((starts, now));
        } else if let Some((_, base)) = &self.line_starts_before {
            if now.0 - base.0 >= MAX_CARRIED as u64 {
                self.line_starts_before = None;
            }
        }
    }

    /// Vim's line count: the lines of the text, a final `\n` ending the last one rather than starting
    /// another; an empty text is one empty line. From the line index, in `O(1)` once it is made.
    #[must_use]
    pub fn buffer_lines(&self) -> usize {
        self.line_starts().len() - usize::from(self.text.last() == Some(&b'\n'))
    }

    /// The 0-based row of `at` — the number of `\n` before it ([`crate::text::pos::line_of`]), in `O(log n)`.
    #[must_use]
    pub fn line_of(&self, at: BytePos) -> usize {
        let at = at.0.min(self.text.len());
        self.line_starts().partition_point(|&s| s <= at) - 1
    }

    /// Where the 0-based `line`-th line starts, clamped to the end ([`crate::text::pos::nth_line_start`]).
    #[must_use]
    pub fn nth_line_start(&self, line: usize) -> BytePos {
        BytePos(
            self.line_starts()
                .get(line)
                .copied()
                .unwrap_or(self.text.len()),
        )
    }

    /// The document as UTF-8 text, or `None` if not valid UTF-8.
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

    /// Create a LINE anchor at `offset` that follows line inserts and deletes as a Vim mark does
    /// (anchor-store §3.1), in [`AnchorNs::UNOWNED`].
    pub fn create_line_anchor(&mut self, offset: BytePos, gravity: LineGravity) -> AnchorId {
        self.create_line_anchor_in(AnchorNs::UNOWNED, offset, gravity)
    }

    /// [`Document::create_line_anchor`] in the namespace `ns` (RFC-0040 R5).
    pub fn create_line_anchor_in(
        &mut self,
        ns: AnchorNs,
        offset: BytePos,
        gravity: LineGravity,
    ) -> AnchorId {
        let id = self.anchors.insert_line_in(ns, offset, gravity);
        self.rebuild_index();
        id
    }

    /// Create a long-lived anchor at `offset` with the given [`Bias`] and span-delete [`AnchorPolicy`],
    /// in [`AnchorNs::UNOWNED`].
    pub fn create_anchor(&mut self, offset: BytePos, bias: Bias, policy: AnchorPolicy) -> AnchorId {
        self.create_anchor_in(AnchorNs::UNOWNED, offset, bias, policy)
    }

    /// [`Document::create_anchor`] in the namespace `ns` (RFC-0040 R5).
    pub fn create_anchor_in(
        &mut self,
        ns: AnchorNs,
        offset: BytePos,
        bias: Bias,
        policy: AnchorPolicy,
    ) -> AnchorId {
        let id = self.anchors.insert_in(ns, offset, bias, policy);
        self.rebuild_index();
        id
    }

    /// Create many anchors at once, rebuilding the anchor index once instead of once per anchor (a `:g`
    /// over many lines marks two per line; one by one that was quadratic), in [`AnchorNs::UNOWNED`].
    pub fn create_anchors(
        &mut self,
        specs: impl IntoIterator<Item = (BytePos, Bias, AnchorPolicy)>,
    ) -> Vec<AnchorId> {
        self.create_anchors_in(AnchorNs::UNOWNED, specs)
    }

    /// [`Document::create_anchors`] in the namespace `ns` (RFC-0040 R5).
    pub fn create_anchors_in(
        &mut self,
        ns: AnchorNs,
        specs: impl IntoIterator<Item = (BytePos, Bias, AnchorPolicy)>,
    ) -> Vec<AnchorId> {
        let ids = specs
            .into_iter()
            .map(|(offset, bias, policy)| self.anchors.insert_in(ns, offset, bias, policy))
            .collect();
        self.rebuild_index();
        ids
    }

    /// Remove many anchors at once (see [`Document::create_anchors`]). Returns how many were live.
    pub fn remove_anchors(&mut self, ids: impl IntoIterator<Item = AnchorId>) -> usize {
        let removed = ids
            .into_iter()
            .filter(|&id| self.anchors.remove(id))
            .count();
        if removed > 0 {
            self.rebuild_index();
        }
        removed
    }

    /// Remove an anchor. Returns whether it was live.
    pub fn remove_anchor(&mut self, id: AnchorId) -> bool {
        let removed = self.anchors.remove(id);
        if removed {
            self.rebuild_index();
        }
        removed
    }

    /// Remove every anchor in `ns` in one call (`nvim_buf_clear_namespace`, RFC-0040 R5). Returns how
    /// many there were.
    pub fn clear_anchors(&mut self, ns: AnchorNs) -> usize {
        let removed = self.anchors.clear(ns);
        if removed > 0 {
            self.rebuild_index();
        }
        removed
    }

    /// Resolve an anchor to its current position, or `None` if it is not live.
    #[must_use]
    pub fn resolve_anchor(&self, id: AnchorId) -> Option<Resolved> {
        self.anchors.try_resolve(id)
    }

    /// Number of live anchors, in every namespace.
    #[must_use]
    pub fn anchor_count(&self) -> usize {
        self.anchors.len()
    }

    /// The namespace the live anchor `id` was made in, or `None` if it is not live (RFC-0040 R5).
    #[must_use]
    pub fn anchor_namespace(&self, id: AnchorId) -> Option<AnchorNs> {
        self.anchors.namespace(id)
    }

    /// Number of live anchors in `ns` (RFC-0040 R5): what the leak check compares with what the
    /// namespace's owner holds. `O(1)`.
    #[must_use]
    pub fn anchor_count_in(&self, ns: AnchorNs) -> usize {
        self.anchors.count(ns)
    }

    /// Apply a transaction. Fails (leaving the document untouched) if `base_revision` is stale or an
    /// edit is out of range; on success the revision strictly increases and the change is recorded as a
    /// new undo node (INV-TXN, INV-UNDO, F-001).
    pub fn apply(&mut self, txn: Transaction) -> Result<Revision, TxnError> {
        self.apply_inner(txn, true, &mut [])
    }

    /// [`Document::apply`] that also carries `tracked` — positions the caller keeps outside the store —
    /// through the change by the anchor rules (#686). When the change begins a new undo group, the
    /// restorable ones are saved for its undo.
    pub fn apply_tracked(
        &mut self,
        txn: Transaction,
        tracked: &mut [Tracked],
    ) -> Result<Revision, TxnError> {
        self.apply_inner(txn, true, tracked)
    }

    /// Carry `tracked` with every change from now until [`Document::take_pinned`] — the marks and cursor
    /// of a View at rest while another View edits this document (#686). Returns where they start in
    /// the pinned list. Undo does not restore pinned positions. They stay out of the anchor store, so
    /// pinning costs nothing until an edit, which moves each by the same rules in `O(log E)`.
    pub fn pin_tracked(&mut self, tracked: &[Tracked]) -> usize {
        let at = self.pinned.len();
        self.pinned.extend(tracked.iter().map(|t| Tracked {
            restore: false,
            ..*t
        }));
        at
    }

    /// Whether no position is pinned ([`Document::pin_tracked`]) — the state between commands.
    pub(crate) fn pinned_is_empty(&self) -> bool {
        self.pinned.is_empty()
    }

    /// Take back every position [`Document::pin_tracked`] holds, as the changes since left them.
    pub fn take_pinned(&mut self) -> Vec<Tracked> {
        std::mem::take(&mut self.pinned)
    }

    /// Carry the caller's `tracked` and the pinned positions through one change from `old` to the
    /// current text.
    fn track_change(&mut self, old: &[u8], edits: &EditList, tracked: &mut [Tracked]) {
        if tracked.is_empty() && self.pinned.is_empty() {
            return;
        }
        let map = LineMap::new(old, &self.text, edits);
        for t in tracked.iter_mut().chain(self.pinned.iter_mut()) {
            t.apply(edits, &map);
        }
    }

    fn apply_inner(
        &mut self,
        txn: Transaction,
        track: bool,
        tracked: &mut [Tracked],
    ) -> Result<Revision, TxnError> {
        if txn.base_revision != self.revision() {
            return Err(TxnError::StaleBaseRevision {
                base: txn.base_revision,
                current: self.revision(),
            });
        }
        match txn.edits.check_bounds(self.text.len()) {
            Ok(()) => {}
            Err(EditError::OutOfRange { pos, del, len }) => {
                return Err(TxnError::OutOfRange { pos, del, len });
            }
            Err(EditError::Overlap { .. }) => {
                unreachable!("EditList is validated disjoint at construction");
            }
        }
        // An empty edit list changes nothing, so it is no undo step and leaves the modified state alone
        // (INV-UNDO, #765); the revision still advances (INV-TXN).
        // A re-read's step is recorded even when it changes nothing (`UndoEntry::Whole`, #2187), and so is
        // an operator's that saved its lines and changed nothing (`UndoEntry::Unchanged`, #2515).
        debug_assert!(
            !matches!(txn.undo_entry, undo_cursor::UndoEntry::Unchanged { .. })
                || txn.edits.is_empty(),
            "an unchanged step carries no edits (#2515)"
        );
        if txn.edits.is_empty() && !txn.undo_entry.steps_without_edits() {
            let base = self.revision();
            self.log.advance(Arc::default());
            self.note_change(base, txn.origin);
            if self.changes.wants() {
                self.changes.push(ChangeEntry {
                    base_revision: base,
                    result_revision: self.revision(),
                    origin: txn.origin,
                    group_hint: txn.group_hint,
                    forward: Arc::default(),
                    inverse: Arc::default(),
                    kind: ChangeKind::Navigate {
                        to_node: self.undo.current_seq(),
                    },
                    cause: self.cause,
                });
            }
            return Ok(self.revision());
        }
        // INV-TEXT-TERMINATED (RFC-0024 §4): text that was line-terminated stays so. A change that would
        // leave it without its final newline (typing into the emptied buffer, deleting the last newline)
        // keeps one, in the same transaction, so undo is exact. Text that was not terminated (a document
        // made from raw bytes) is left as the edits make it.
        let txn = self.keep_final_newline(txn);
        // One owner for the list as applied and its inverse (#2569): the revision log, the undo node and
        // the change log share them, none copies them.
        let edits = Arc::new(txn.edits);
        // Committed path — nothing above mutated state, so failure above is atomic-no-op.
        let inverse = Arc::new(edits.inverse(&self.text));
        let new_text = edits.apply_to(&self.text);
        if track {
            let fresh = txn.group_hint == GroupHint::BreakBefore;
            let mut line_undo = std::mem::take(&mut self.line_undo);
            match txn.undo_entry {
                // An operator that saved one line and changed nothing still saves it for `U` (#2515).
                undo_cursor::UndoEntry::Unchanged { top, size: 1 } if edits.is_empty() => {
                    line_undo.on_save(&self.text, &*self, top, fresh);
                }
                _ => line_undo.on_edit(&self.text, &*self, &edits, fresh),
            }
            self.line_undo = line_undo;
        }
        let saved: Vec<Option<(usize, usize)>> = tracked
            .iter()
            .filter(|t| t.restore)
            .map(|t| t.pos.map(|p| (p.0, t.past)))
            .collect();
        let old = std::mem::replace(&mut self.text, Arc::new(new_text));
        self.carry_line_starts();
        self.track_change(&old, &edits, tracked);
        let prev = self.revision();
        // INV-TXN §1: the one revision writer strictly advances it and keeps the list as applied, after
        // `keep_final_newline` (RFC-0051).
        self.log.advance(Arc::clone(&edits));
        self.anchors.apply_change(&old, &self.text, &edits);
        let (origin, mut hint) = (txn.origin, txn.group_hint);
        match self.undo_block {
            Some(true) => hint = GroupHint::JoinPrev,
            Some(false) => self.undo_block = Some(true),
            None => {}
        }
        // Without an explicit start cursor, the change began at the start of its first edited line.
        let cursor = txn.cursor.unwrap_or_else(|| {
            edits.edits().first().map_or(BytePos(0), |e| {
                crate::text::pos::line_start(&self.text, e.pos)
            })
        });
        let joins = undo_cursor::joins_lines(&old, &edits);
        let group_before = self.undo.current_group();
        let parent = self.undo.current_seq();
        let logged = self
            .changes
            .wants()
            .then(|| (Arc::clone(&edits), Arc::clone(&inverse)));
        let node = self
            .undo
            .record(edits, inverse, origin, hint, self.revision(), cursor);
        self.note_change(prev, origin);
        let new_group = self.undo.current_group() != group_before;
        let shape = self.insert_save.shape(joins, new_group, txn.undo_entry);
        self.undo.set_undo_entry(node, shape);
        if let Some((forward, inverse)) = logged {
            self.changes.push(ChangeEntry {
                base_revision: prev,
                result_revision: self.revision(),
                origin,
                group_hint: txn.group_hint,
                forward,
                inverse,
                kind: ChangeKind::Fresh {
                    node: self.undo.current_seq(),
                    parent,
                },
                cause: self.cause,
            });
        }
        let group = self.undo.current_group();
        if group != group_before && !saved.is_empty() {
            // A new undo step: remember the marks as they were before it (Vim's `u_savecommon`).
            self.mark_undo.insert(group, saved);
        }
        // The undo bound (RFC-0026 §1): the oldest groups past it leave the tree, with their saved marks.
        for g in self.undo.trim() {
            self.mark_undo.remove(&g);
        }
        self.rebuild_index();
        Ok(self.revision())
    }

    /// Whether a transaction keeps the final newline (INV-TEXT-TERMINATED): Vim's line model keeps it, the
    /// Emacs profile's bytes do not (RFC-0024 §4).
    pub(crate) fn set_keep_final_newline(&mut self, on: bool) {
        self.keep_final_newline = on;
    }

    /// `txn` with its edits extended so the result keeps the final newline, when the text has one now and
    /// the edits would leave non-empty text without it (RFC-0024 §4).
    fn keep_final_newline(&self, mut txn: Transaction) -> Transaction {
        let old = &self.text;
        // The emptied buffer is no text here: a Vim command that adds to it makes its line first
        // (`EditorState::on_the_emptied_line`), and an edit that is not a command gives its text as it is.
        if !self.keep_final_newline || old.last() != Some(&b'\n') {
            return txn;
        }
        let edits = txn.edits.edits();
        // The result's last byte: the last edit's last inserted byte when that edit reaches the end, else
        // the old text's last byte (which is a newline here).
        let len = old.len();
        let reaches_end = edits.last().is_some_and(|e| e.pos.0 + e.del == len);
        let result_empty_or_terminated = if reaches_end {
            let e = edits.last().expect("reaches_end has a last edit");
            match e.ins.last() {
                Some(&last) => last == b'\n',
                // The tail is deleted: the result ends where the text before this edit ends.
                None => {
                    let before = txn.edits.apply_to(&old[..e.pos.0 + e.del]);
                    before.is_empty() || before.last() == Some(&b'\n')
                }
            }
        } else {
            true
        };
        if result_empty_or_terminated {
            return txn;
        }
        let mut v = edits.to_vec();
        let last = v.last_mut().expect("reaches_end has a last edit");
        last.ins.push(b'\n');
        if let Ok(list) = EditList::new(v) {
            txn.edits = list;
        }
        txn
    }

    /// Open an undo block: every change recorded until [`Document::end_undo_block`] joins the group of the
    /// block's first change, so one `u` undoes them all (INV-UNDO). This is how Vim treats keys that were
    /// not typed (`:normal`, `:g/pat/normal`): no undo sync happens between them. A block already open is
    /// left as it is, so nested blocks fold into the outermost.
    pub fn begin_undo_block(&mut self) {
        self.undo_block.get_or_insert(false);
    }

    /// Close the undo block [`Document::begin_undo_block`] opened; the next change starts a group as usual.
    pub fn end_undo_block(&mut self) {
        self.undo_block = None;
    }

    /// Whether an undo block is open.
    #[must_use]
    pub fn in_undo_block(&self) -> bool {
        self.undo_block.is_some()
    }

    /// Undo the last change **group** on the current lineage, returning the new revision, or `None` at the
    /// root. Re-applies each node's inverse (a whole insert session / operator undoes in one step) and moves
    /// `current` to the node below the group — the revision advances (INV-TXN §2) but no new node is created.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `undo_from`, an undo move of the document's own history"
    )]
    pub fn undo(&mut self) -> Option<Revision> {
        self.undo_from(BytePos(0)).map(|_| self.revision())
    }

    /// Redo the next change **group** along the newest branch, or `None` if there is nothing to redo.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `redo_from`, a redo move of the document's own history"
    )]
    pub fn redo(&mut self) -> Option<Revision> {
        self.redo_from(BytePos(0)).map(|_| self.revision())
    }

    /// [`Document::undo_from`] carrying `tracked` (see [`Document::apply_tracked`]): the restorable ones go
    /// back to where they were when the undone change began.
    pub fn undo_tracked(&mut self, cursor: BytePos, tracked: &mut [Tracked]) -> Option<UndoCursor> {
        let step = self.undo.undo()?;
        Some(self.replay(step, cursor.0, tracked))
    }

    /// Take back the change just applied as though it was never made ([`UndoHistory::retract`]): its
    /// inverse is applied, and it leaves no undo step, no redo branch and no modified state. Whether there
    /// was such a change to take back.
    pub(crate) fn retract_tracked(&mut self, tracked: &mut [Tracked]) -> bool {
        let Some((inverse, origin, own_group)) = self.undo.retract() else {
            return false;
        };
        if let Some(g) = own_group {
            self.mark_undo.remove(&g);
            // The change opened the block's group: the block's next change opens it again.
            if self.undo_block.is_some() {
                self.undo_block = Some(false);
            }
        }
        // Recorded with the origin of the change it takes back, as an undo of it is.
        let to = (self.undo.current_seq(), origin);
        self.reapply(&inverse, to, tracked);
        true
    }

    /// [`Document::redo_from`] carrying `tracked`.
    pub fn redo_tracked(&mut self, cursor: BytePos, tracked: &mut [Tracked]) -> Option<UndoCursor> {
        let step = self.undo.redo()?;
        Some(self.replay(step, cursor.0, tracked))
    }

    /// [`Document::chronological_from`] carrying `tracked`.
    pub fn chronological_tracked(
        &mut self,
        older: bool,
        cursor: BytePos,
        tracked: &mut [Tracked],
    ) -> Option<UndoCursor> {
        let step = self.undo.to_chronological(older)?;
        Some(self.replay(step, cursor.0, tracked))
    }

    /// Move one logical change along CHRONOLOGICAL creation order — `g-` (`older = true`) to the
    /// previously-created state, `g+` (`older = false`) to the next — crossing branches so a state
    /// abandoned by a new edit is still reachable (Vim `g-`/`g+`). Returns the new revision, or
    /// `None` at either end. Re-applies the transforming edits; no new node is created.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `chronological_from`, a `g-`/`g+` move of the document's own history"
    )]
    pub fn undo_chronological(&mut self, older: bool) -> Option<Revision> {
        self.chronological_from(older, BytePos(0))
            .map(|_| self.revision())
    }

    /// [`Document::undo`] that also says where Vim leaves the cursor; `cursor` is the caret before it.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `undo_tracked` with nothing tracked"
    )]
    pub fn undo_from(&mut self, cursor: BytePos) -> Option<UndoCursor> {
        self.undo_tracked(cursor, &mut [])
    }

    /// [`Document::redo`] that also says where Vim leaves the cursor; `cursor` is the caret before it.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `redo_tracked` with nothing tracked"
    )]
    pub fn redo_from(&mut self, cursor: BytePos) -> Option<UndoCursor> {
        self.redo_tracked(cursor, &mut [])
    }

    /// [`Document::undo_chronological`] that also says where Vim leaves the cursor.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: delegates to `chronological_tracked` with nothing tracked"
    )]
    pub fn chronological_from(&mut self, older: bool, cursor: BytePos) -> Option<UndoCursor> {
        self.chronological_tracked(older, cursor, &mut [])
    }

    /// Apply an undo step and place the cursor from its last group, as Vim's `u_undoredo` does (#1063).
    /// After each group's last list, the restorable `tracked` positions take the values that group saved,
    /// and the group keeps the ones they replace for the way back (Vim swaps `uh_namedm`, #686).
    fn replay(&mut self, step: UndoStep, cursor: usize, tracked: &mut [Tracked]) -> UndoCursor {
        // The line math reads the line index, carried through each list (RFC-0042 R1): nothing here
        // counts lines from byte 0.
        let cur_line = self.line_of(BytePos(cursor));
        let mut entries = undo_cursor::Entries::new(step.forward);
        let mut uh = (0, 0);
        let mut lines_before = self.buffer_lines();
        let mut before: Vec<Option<(usize, usize)>> = Vec::new();
        for (i, edits) in step.edits.iter().enumerate() {
            let group = step.groups.get(i).copied();
            if i == 0 || step.groups.get(i - 1).copied() != group {
                before = tracked
                    .iter()
                    .filter(|t| t.restore)
                    .map(|t| t.pos.map(|p| (p.0, t.past)))
                    .collect();
            }
            if i == step.tail {
                lines_before = self.buffer_lines();
                if step.forward {
                    // A redo's `uh_cursor` is in the text before the change, which is the text right now.
                    uh = self.lined().line_col(step.cursor.0);
                }
            }
            let old = (i >= step.tail)
                .then(|| (Arc::clone(&self.text), Arc::clone(self.line_starts_arc())));
            self.reapply(edits, step.nodes[i], tracked);
            if let Some((old, old_starts)) = old {
                let shape = step.undo_entry.get(i).copied().unwrap_or_default();
                let old = undo_cursor::Lined {
                    text: &old,
                    starts: &old_starts,
                };
                entries.push(old, self.lined(), edits, shape);
            }
            if let Some(g) = group {
                if step.groups.get(i + 1).copied() != Some(g) {
                    self.restore_marks(g, std::mem::take(&mut before), tracked);
                }
            }
        }
        if !step.forward {
            // An undo's `uh_cursor` is in the text the undo restores.
            uh = self.lined().line_col(step.cursor.0);
        }
        let lines = self.buffer_lines();
        let mut placed = undo_cursor::place(&entries.list, uh, cur_line, lines);
        placed.marks = entries.marks(lines_before, lines);
        placed
    }

    /// The text with its line starts, for an undo step's line math.
    fn lined(&self) -> undo_cursor::Lined<'_> {
        undo_cursor::Lined {
            text: &self.text,
            starts: self.line_starts(),
        }
    }

    /// Put the restorable `tracked` positions back as undo group `group` saved them, keeping `before` (the
    /// values they had before this undo/redo) for the way back. A position the group saw unset is left
    /// as it is, and one that is unset now is saved unset (Vim's `u_undoredo`).
    fn restore_marks(
        &mut self,
        group: u64,
        before: Vec<Option<(usize, usize)>>,
        tracked: &mut [Tracked],
    ) {
        let Some(saved) = self.mark_undo.get_mut(&group) else {
            return;
        };
        let len = self.text.len();
        for (t, s) in tracked.iter_mut().filter(|t| t.restore).zip(saved.iter()) {
            if let Some((p, past)) = *s {
                t.pos = Some(BytePos(crate::motion::snap(&self.text, p.min(len))));
                t.past = past;
            }
        }
        *saved = before;
    }

    /// Before a change: the caret it starts from (the column `U` returns to) and whether it begins a new
    /// command, which lets it save its line for `U` (see [`crate::text::line_undo`]); a change that does not is
    /// typed in a text-entry session, which saves its lines for `u` only once (#1631).
    ///
    /// `saves_line` is whether the change saves its line for `U` as nvim's `u_save` does (`=` does not,
    /// #2516).
    pub(crate) fn prime_line_undo(&mut self, cursor: usize, new_command: bool, saves_line: bool) {
        self.line_undo.prime(cursor, new_command, saves_line);
        self.insert_save.prime(!new_command);
    }

    /// Drop the line `U` would restore (`o`, `O`, `<CR>`); `disarm` keeps the rest of the command from
    /// saving another.
    pub(crate) fn clear_line_undo(&mut self, disarm: bool) {
        self.line_undo.clear(disarm);
    }

    /// Whether `U` has a line to restore.
    #[must_use]
    pub fn can_line_undo(&self) -> bool {
        self.line_undo.available(self)
    }

    /// Vim `U` made by `origin`, carrying `tracked` through the change: put back the latest changed line as
    /// it was before its run of changes, as one undoable change (so `u` undoes it), keeping the current text
    /// so the next `U` redoes. Returns the caret (the column the line was saved with), or `None` when there
    /// is nothing to restore.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: `U` builds its own transaction, which `apply_inner` applies"
    )]
    pub fn line_undo_tracked(
        &mut self,
        cursor: BytePos,
        origin: TransactionOrigin,
        tracked: &mut [Tracked],
    ) -> Option<BytePos> {
        let cursor = cursor.0;
        let mut line_undo = std::mem::take(&mut self.line_undo);
        let swapped = line_undo.swap(&self.text, &*self, cursor);
        self.line_undo = line_undo;
        let (s, e, text, col) = swapped?;
        let len = text.len();
        let list = EditList::new(vec![Edit::replace(BytePos(s), e - s, text)])
            .expect("one edit is disjoint");
        let txn = Transaction::new(self.revision(), list, origin)
            .with_hint(GroupHint::BreakBefore)
            .with_cursor(BytePos(cursor));
        self.apply_inner(txn, false, tracked)
            .expect("the saved line's span is in range");
        Some(BytePos(s + col.min(len)))
    }

    /// Whether undo/redo can move.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    /// Whether redo can move.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    /// Whether the buffer differs from what is on disk — compared by undo-node **identity**, not
    /// revision magnitude (persistence §1): undoing back to the saved node makes this false again even
    /// though the revision counter has climbed.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.saved_node != Some(self.undo.text_seq())
    }

    /// Mark the current state as the one on disk (called after a save, or at open for a loaded file). It
    /// also closes the undo group, so a change after the save is a step of its own and undoing it lands
    /// back on the saved state (#766).
    pub fn mark_saved(&mut self) {
        self.saved_node = Some(self.undo.text_seq());
        self.saves += 1;
        self.undo.sync();
    }

    /// How many times the buffer was marked saved ([`Document::mark_saved`]): it changes on every save, also
    /// of an unmodified buffer, so a reader that remembers it notices a save (the LSP sync's heal, RFC-0044
    /// R7).
    #[must_use]
    pub fn saves(&self) -> u64 {
        self.saves
    }

    /// Re-read the text as `bytes` in ONE undo step of its own (the changed lines only), carrying `tracked`
    /// through it, then mark the result saved: an `'autoread'` reload that `u` takes back (#619). Returns
    /// whether it applied.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: an 'autoread' reload builds its re-read's transaction"
    )]
    pub fn reload_tracked(&mut self, bytes: Vec<u8>, tracked: &mut [Tracked]) -> bool {
        let edit = Edit::lines_changed(self.bytes(), bytes);
        let Ok(edits) = EditList::new(vec![edit]) else {
            return false;
        };
        let txn = Transaction::new(self.revision(), edits, TransactionOrigin::Reload);
        self.reread_step(txn, tracked)
    }

    /// Re-read the text as `bytes` for `:e!` under `'undoreload'` (#2187): ONE undo step of its own,
    /// carrying `tracked` through it, then mark the result saved and retire every anchor, as
    /// [`Document::replacing`] does (RFC-0040 R2, D-081: no anchor outlives a re-read).
    ///
    /// nvim's `do_ecmd` saves the whole buffer for undo before it reads, so the step is one entry over the
    /// whole buffer (`u` and `CTRL-R` bracket it with `'[`/`']`), recorded even when the text read is the
    /// same (an empty step: `u` brings back the same text, unsaved). The edit itself holds the changed lines
    /// only. Where `u` and `CTRL-R` put the cursor is nvim's `u_find_first_changed`: the first of the new
    /// text's lines but its last that differs from the old one, at column 0; else, when the line count
    /// changed, the line after the shorter text's lines; else `cursor`, where the cursor stood. Returns
    /// whether the step was recorded.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: `:e!` under 'undoreload' builds its re-read's transaction"
    )]
    pub fn reread_undoable(
        &mut self,
        bytes: Vec<u8>,
        cursor: BytePos,
        tracked: &mut [Tracked],
    ) -> bool {
        let uh = self.first_changed(&bytes).unwrap_or(cursor);
        let uh = BytePos(uh.0.min(self.text.len()));
        let edit = Edit::lines_changed(self.bytes(), bytes);
        let ok = match EditList::new(vec![edit]) {
            Ok(edits) => {
                let txn = Transaction::new(self.revision(), edits, TransactionOrigin::Reload)
                    .with_cursor(uh)
                    .with_undo_entry(undo_cursor::UndoEntry::Whole);
                self.reread_step(txn, tracked)
            }
            Err(_) => {
                self.mark_saved();
                false
            }
        };
        let anchors = std::mem::replace(&mut self.anchors, AnchorStore::new());
        self.anchors = anchors.successor();
        // No edit list spans a re-read either, as no anchor does (RFC-0051 Q6).
        self.log.restart();
        self.rebuild_index();
        ok
    }

    /// nvim's `u_find_first_changed` for a re-read to `new`: the start of the first line, of the new text's
    /// lines but its last, that differs from the old text's; else, when the line counts differ, the start of
    /// line `min(new lines, old lines + 1)` (1-based) in the old text, clamped to its end; else `None`.
    fn first_changed(&self, new: &[u8]) -> Option<BytePos> {
        let lines = |t: &[u8]| {
            let n = t.iter().filter(|&&b| b == b'\n').count() + 1;
            n - usize::from(t.last() == Some(&b'\n'))
        };
        let line_end = crate::text::pos::raw::line_end;
        let old = self.bytes();
        let (n_old, n_new) = (lines(old), lines(new));
        let (mut a, mut b) = (0, 0);
        for _ in 0..n_new.saturating_sub(1).min(n_old) {
            let (ae, be) = (line_end(old, a), line_end(new, b));
            if old[a..ae] != new[b..be] {
                return Some(BytePos(a));
            }
            (a, b) = ((ae + 1).min(old.len()), (be + 1).min(new.len()));
        }
        (n_new != n_old).then(|| self.nth_line_start(n_new.min(n_old + 1) - 1))
    }

    /// Record `txn`, a re-read, as an undo step of its own, then mark the result saved.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: a re-read's own transaction, applied for `reload_tracked` and `reread_undoable`"
    )]
    fn reread_step(&mut self, txn: Transaction, tracked: &mut [Tracked]) -> bool {
        self.sync_undo();
        let ok = self.apply_tracked(txn, tracked).is_ok();
        self.sync_undo();
        self.mark_saved();
        ok
    }

    /// Vim's `'modifiable'`: whether commands may change the text.
    #[must_use]
    pub fn is_modifiable(&self) -> bool {
        self.modifiable
    }

    /// Set `'modifiable'`.
    pub fn set_modifiable(&mut self, on: bool) {
        self.modifiable = on;
    }

    /// Mark the buffer as differing from the file (nvim's `:set modified`, or a change to how it is written
    /// such as `:set bomb`): it stays modified until the next save, even if undo returns to the text read.
    pub fn mark_unsaved(&mut self) {
        self.saved_node = None;
    }

    /// Close the current undo group (Vim's `u_sync`): the next change starts a new undo step even when its
    /// transaction asks to continue the group. The frontend syncs before every typed command outside text
    /// entry, so each Normal or Ex command undoes on its own while an Insert session stays one step (#678).
    pub fn sync_undo(&mut self) {
        self.undo.sync();
    }

    /// Turn the change log on or off (RFC-0023 §1). Off by default, so a frontend that does not journal
    /// pays nothing. Turning it on makes the next [`Document::drain_changes`] a
    /// [`ChangeDrain::Checkpoint`] (the base the following entries apply to); turning it off drops what
    /// was recorded.
    pub fn record_changes(&mut self, on: bool) {
        self.changes.set_recording(on);
    }

    /// Whether the change log is on ([`Document::record_changes`]).
    #[must_use]
    pub fn is_recording_changes(&self) -> bool {
        self.changes.is_recording()
    }

    /// Set the change log's bound (default [`ChangeLogCap::default`]: 4096 entries or 8 MiB of edits).
    pub fn set_change_log_cap(&mut self, cap: ChangeLogCap) {
        self.changes.set_cap(cap);
    }

    /// Stamp the changes made from now on with `cause` (RFC-0040 R6): on the journal's
    /// [`ChangeEntry::cause`] and the [`ChangeMeta`] record. Pure data; the workspace sets it on every
    /// buffer ([`crate::Workspace::set_cause`]).
    pub fn set_cause(&mut self, cause: Option<Cause>) {
        self.cause = cause;
    }

    /// The cause the next change is stamped with ([`Document::set_cause`]).
    #[must_use]
    pub fn cause(&self) -> Option<Cause> {
        self.cause
    }

    /// Turn the change-metadata record on or off (RFC-0040 R6, D-081's #949 amendment): one
    /// [`ChangeMeta`] per revision bump, for the diagnostic log. Off by default, when a change costs one
    /// branch; off drops what it held. Bounded by [`crate::CHANGE_META_CAP`] between drains.
    pub fn record_change_meta(&mut self, on: bool) {
        self.meta.set(on);
    }

    /// Whether the change-metadata record is on ([`Document::record_change_meta`]).
    #[must_use]
    pub fn is_recording_change_meta(&self) -> bool {
        self.meta.is_on()
    }

    /// Move every [`ChangeMeta`] recorded since the last drain onto `out`, oldest first; each one's
    /// `base_revision` is the previous one's `result_revision` unless changes were dropped past the cap.
    /// Returns how many were dropped.
    pub fn drain_change_meta(&mut self, out: &mut Vec<ChangeMeta>) -> u64 {
        self.meta.drain_into(out)
    }

    /// Record the change from `base` to the current revision in the metadata record (one branch when off):
    /// the one place a [`ChangeMeta`] is built, so every change it names carries `origin` (INV-ORIGIN).
    #[inline]
    fn note_change(&mut self, base: Revision, origin: TransactionOrigin) {
        if self.meta.is_on() {
            self.meta.push(ChangeMeta {
                cause: self.cause,
                base_revision: base,
                result_revision: self.revision(),
                origin,
            });
        }
    }

    /// Hand the journal writer every change applied since the last drain, and clear the log: one
    /// [`ChangeEntry`] per revision bump, oldest first. When the log is off, was just turned on, or
    /// overflowed its cap since the last drain, the answer is [`ChangeDrain::Checkpoint`] with the current
    /// text instead, and the writer must write that whole text as its new base.
    pub fn drain_changes(&mut self) -> ChangeDrain {
        self.changes
            .drain(&self.text, self.revision(), self.undo.current_seq())
    }

    /// Access to the undo history (for chronological inspection / navigation state).
    #[must_use]
    pub fn history(&self) -> &UndoHistory {
        &self.undo
    }

    /// Bound the undo history (`'undolevels'` and the byte budget, RFC-0026 §1). The oldest states past it
    /// are dropped at the next change, not now, as nvim does.
    pub fn set_undo_limits(&mut self, limits: UndoLimits) {
        self.undo.set_limits(limits);
    }

    /// Take an immutable, revision-stamped snapshot (INV-QUERY-SNAPSHOT, query-and-snapshot §2): the id,
    /// the revision and three shared `Arc`s, the text, the line starts and the frozen anchor index. The line
    /// starts and the anchor index are made on the first snapshot (or read) after a change, not on every
    /// change, so a run of edits with no reader between pays for none; the line starts are carried through
    /// the last change's edits when they were made before it ([`Document::line_starts`]). A second snapshot
    /// at the same revision is O(1).
    #[must_use]
    pub fn snapshot(&self) -> DocumentSnapshot {
        DocumentSnapshot::new(
            self.id,
            self.revision(),
            self.kind,
            Arc::clone(&self.text),
            Arc::clone(self.line_starts_arc()),
            Arc::clone(
                self.anchor_index
                    .get_or_init(|| Arc::new(AnchorIndex::from_entries(self.anchors.resolved()))),
            ),
        )
    }

    /// Re-apply an edit list as a navigation step (undo/redo): advances the revision and moves anchors,
    /// but records no new undo node.
    /// `node` is the undo node current after it and the origin of the node whose edits these are, which the
    /// change log and the change record carry (INV-ORIGIN).
    fn reapply(
        &mut self,
        edits: &Arc<EditList>,
        (to_node, origin): (MonotonicSeq, TransactionOrigin),
        tracked: &mut [Tracked],
    ) {
        let new_text = edits.apply_to(&self.text);
        let mut line_undo = std::mem::take(&mut self.line_undo);
        line_undo.on_reapply(&self.text, &*self, edits);
        self.line_undo = line_undo;
        if self.changes.wants() {
            self.changes.push(ChangeEntry {
                base_revision: self.revision(),
                result_revision: self.revision().next(),
                origin,
                group_hint: GroupHint::Continue,
                forward: Arc::clone(edits),
                inverse: Arc::new(edits.inverse(&self.text)),
                kind: ChangeKind::Navigate { to_node },
                cause: self.cause,
            });
        }
        let old = std::mem::replace(&mut self.text, Arc::new(new_text));
        self.carry_line_starts();
        let base = self.revision();
        self.log.advance(Arc::clone(edits));
        self.note_change(base, origin);
        self.anchors.apply_change(&old, &self.text, edits);
        self.track_change(&old, edits, tracked);
        self.rebuild_index();
    }

    /// The invariant walker for one buffer (#906): the undo tree's structure, the anchor store against
    /// the text, the saved state naming a node the tree made (the undo bound may have dropped it since:
    /// the buffer then stays modified, as in nvim), the mark groups naming issued groups, and
    /// a frozen anchor index (if any) agreeing with the store. Panics on the first broken rule; property
    /// and fuzz tests call it after every step, so an inconsistency is caught where it starts rather than
    /// when a later read trips over it.
    pub fn assert_invariants(&self) {
        let len = self.text.len();
        self.undo.assert_invariants();
        self.anchors.assert_invariants(len);
        if let Some(seq) = self.saved_node {
            assert!(
                self.undo.issued_seq(seq),
                "the saved state {seq:?} is no undo node"
            );
        }
        for g in self.mark_undo.keys() {
            assert!(
                self.undo.issued_group(*g),
                "marks saved for unissued undo group {g}"
            );
        }
        for t in &self.pinned {
            if let Some(BytePos(p)) = t.pos {
                assert!(p <= len, "pinned position {p} past the end {len}");
            }
        }
        if let Some(ix) = self.anchor_index.get() {
            let frozen: HashMap<_, _> = ix.all().iter().copied().collect();
            let live: HashMap<_, _> = self.anchors.resolved().into_iter().collect();
            assert_eq!(frozen, live, "the frozen anchor index is stale");
        }
    }

    /// Drop the frozen anchor index after any change; the next snapshot freezes a fresh one.
    fn rebuild_index(&mut self) {
        self.anchor_index = std::sync::OnceLock::new();
    }
}

/// `U` finds its line through the line index ([`Document::line_starts`]).
impl crate::text::line_undo::Lines for Document {
    fn line_of(&self, pos: usize) -> usize {
        Document::line_of(self, BytePos(pos))
    }

    fn line_start(&self, n: usize) -> Option<usize> {
        self.line_starts().get(n).copied()
    }
}

/// How many queued changes [`Document::line_starts`] carries its starts through before it rescans
/// instead: a carry is `O(lines)` and a scan `O(bytes)`, about 65 times dearer on 80-byte lines (0.23 against
/// 15 ms at 100 MB, RFC-0042 §1), so half of that keeps a long run of edits from costing more than a scan.
const MAX_CARRIED: usize = 32;

/// [`Document::line_starts`] of `text`: 64 bytes at a time, a mask of the newlines (which the compiler
/// vectorises) and then one push per set bit. Reserved for the newline density of the first 64 KiB plus an
/// eighth: a fixed `len / 32` reserved 2.5 times the 1.25 M starts of 100 MB of 80-byte lines (RFC-0042 R1).
fn line_starts_of(text: &[u8]) -> Vec<usize> {
    crate::text::pos::scan_meter::line_list();
    let head = &text[..text.len().min(64 << 10)];
    let estimate = if head.is_empty() {
        0
    } else {
        let lines = crate::text::pos::count_newlines(head).saturating_mul(text.len()) / head.len();
        lines + lines / 8
    };
    let mut starts = Vec::with_capacity(estimate.min(text.len()) + 1);
    starts.push(0);
    for (k, chunk) in text.chunks(64).enumerate() {
        let mut mask = chunk
            .iter()
            .enumerate()
            .fold(0u64, |m, (i, &c)| m | (u64::from(c == b'\n') << i));
        while mask != 0 {
            starts.push(k * 64 + mask.trailing_zeros() as usize + 1);
            mask &= mask - 1;
        }
    }
    starts
}

/// The line starts of the text `edits` made, from the `starts` of the text before them: a start whose
/// newline the edits deleted goes, one per inserted newline comes, and every other moves by the edits
/// before it.
fn carried_line_starts(starts: &[usize], edits: &EditList) -> Vec<usize> {
    let mut out = Vec::with_capacity(starts.len() + 16);
    out.push(0);
    let mut delta: isize = 0;
    let mut i = 1;
    let shifted = |s: usize, d: isize| s.wrapping_add_signed(d);
    for e in edits.edits() {
        let (pos, end) = (e.pos.0, e.pos.0 + e.del);
        // A newline before the edit (start `<= pos`) stays; one inside the deleted span goes.
        let keep = i + starts[i..].partition_point(|&s| s <= pos);
        out.extend(starts[i..keep].iter().map(|&s| shifted(s, delta)));
        i = keep + starts[keep..].partition_point(|&s| s <= end);
        let at = shifted(pos, delta);
        out.extend(
            e.ins
                .iter()
                .enumerate()
                .filter(|&(_, &c)| c == b'\n')
                .map(|(j, _)| at + j + 1),
        );
        delta += e.delta();
    }
    out.extend(starts[i..].iter().map(|&s| shifted(s, delta)));
    out
}

#[cfg(test)]
mod text_arc_tests {
    use super::*;
    use crate::text::edit::{Edit, EditList};
    use crate::text::transaction::{Transaction, TransactionOrigin};

    /// The line index answers what the scanning [`crate::text::pos`] helpers answer, before and after an edit
    /// and an undo.
    #[test]
    fn line_index_matches_the_scans() {
        let check = |d: &Document| {
            let b = d.bytes();
            for at in 0..=b.len() + 1 {
                assert_eq!(
                    d.line_of(BytePos(at)),
                    crate::text::pos::line_of(b, BytePos(at))
                );
            }
            for line in 0..=crate::text::pos::count_newlines(b) + 2 {
                assert_eq!(
                    d.nth_line_start(line),
                    crate::text::pos::nth_line_start(b, line)
                );
            }
        };
        let long: Vec<u8> = (0..300u32)
            .flat_map(|i| {
                let mut l = vec![b'x'; (i % 70) as usize];
                l.push(b'\n');
                l
            })
            .collect();
        for text in [&b""[..], b"\n", b"a", b"a\n", b"\n\nb", &long] {
            let mut d = Document::new(DocumentId::FIRST, text.to_vec());
            check(&d);
            let edit = EditList::new(vec![Edit::insert(BytePos(0), "x\ny\n")]).unwrap();
            d.apply(Transaction::new(
                d.revision(),
                edit,
                TransactionOrigin::UserInput,
            ))
            .unwrap();
            check(&d);
            d.undo();
            check(&d);
        }
        // Carried through edits that delete and insert newlines, against a scan of the result.
        for len in [0usize, 1, 2, 3, 7, 40, 200] {
            let text: Vec<u8> = (0..len)
                .map(|i| if i % 3 == 1 { b'\n' } else { b'a' })
                .collect();
            for a in 0..=len {
                for b in a..=len {
                    let mut d = Document::new(DocumentId::FIRST, text.clone());
                    let _ = d.line_starts();
                    let mut es = vec![Edit::replace(BytePos(a), b - a, "\nq\n")];
                    if b + 2 <= len {
                        es.push(Edit::delete(BytePos(b + 1), 1));
                    }
                    let list = EditList::new(es).unwrap();
                    d.apply(Transaction::new(
                        d.revision(),
                        list,
                        TransactionOrigin::UserInput,
                    ))
                    .unwrap();
                    assert_eq!(d.line_starts(), line_starts_of(d.bytes()), "{len} {a} {b}");
                    d.undo();
                    assert_eq!(
                        d.line_starts(),
                        line_starts_of(d.bytes()),
                        "{len} {a} {b} u"
                    );
                }
            }
        }
    }

    /// Changes with no line lookup between them compose (RFC-0042 R1): the next lookup carries the starts
    /// through all of them, scanning no text, up to [`MAX_CARRIED`] changes; past that it scans once.
    #[test]
    fn line_starts_carry_through_several_changes() {
        let text: Vec<u8> = (0..400)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .collect();
        for changes in [1, 2, 5, MAX_CARRIED, MAX_CARRIED + 1, MAX_CARRIED + 7] {
            let mut d = Document::new(DocumentId::FIRST, text.clone());
            let _ = d.line_starts();
            for i in 0..changes {
                let at = (i * 37) % d.len();
                let edit = if i % 2 == 0 {
                    Edit::insert(BytePos(at), "a\nb")
                } else {
                    Edit::delete(BytePos(at), 3.min(d.len() - at))
                };
                d.apply(Transaction::new(
                    d.revision(),
                    EditList::new(vec![edit]).unwrap(),
                    TransactionOrigin::UserInput,
                ))
                .unwrap();
            }
            let _ = crate::text::pos::scan_meter::take();
            assert_eq!(d.line_starts(), line_starts_of(d.bytes()), "{changes}");
            let built = crate::text::pos::scan_meter::take().line_lists;
            // The assertion's own scan is one; the lookup adds one only past the bound.
            let scanned = usize::from(changes > MAX_CARRIED);
            if cfg!(debug_assertions) {
                assert_eq!(built, 1 + scanned, "{changes}");
            }
        }
    }

    /// #2568: the carry reads the revision log's lists, so when the log no longer holds every list since
    /// the starts were made (a list over its byte cap cleared it; an undo of it re-applies a list as big),
    /// the lookup scans instead, and is right either way.
    #[test]
    #[cfg_attr(
        not(debug_assertions),
        ignore = "the scan meter exists only in debug builds"
    )]
    fn line_starts_scan_when_the_log_lost_the_lists() {
        let text: Vec<u8> = (0..400)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .collect();
        let big = "x\n".repeat(crate::text::revision_log::MAX_KEPT_BYTES);
        let mut d = Document::new(DocumentId::FIRST, text);
        let _ = d.line_starts();
        let commit = |d: &mut Document, e: Edit| {
            let txn = Transaction::new(
                d.revision(),
                EditList::new(vec![e]).unwrap(),
                TransactionOrigin::UserInput,
            );
            d.apply(txn).unwrap();
        };
        commit(&mut d, Edit::insert(BytePos(3), "a\nb"));
        commit(&mut d, Edit::insert(BytePos(0), big.as_str()));
        commit(&mut d, Edit::delete(BytePos(1), 2));
        let _ = crate::text::pos::scan_meter::take();
        assert_eq!(d.line_starts(), line_starts_of(d.bytes()));
        if cfg!(debug_assertions) {
            assert_eq!(
                crate::text::pos::scan_meter::take().line_lists,
                2,
                "the lookup scanned"
            );
        }
        // Lists the log holds again carry: no scan.
        commit(&mut d, Edit::insert(BytePos(5), "\n"));
        let _ = crate::text::pos::scan_meter::take();
        assert_eq!(d.line_starts(), line_starts_of(d.bytes()));
        if cfg!(debug_assertions) {
            assert_eq!(
                crate::text::pos::scan_meter::take().line_lists,
                1,
                "carried"
            );
        }
    }

    /// #2569: a committed change's list has one owner: the revision log, the undo node and the change log
    /// share it (and its inverse), and an undo step re-applies the node's own list.
    #[test]
    fn a_committed_list_is_shared_not_copied() {
        let mut d = Document::new(DocumentId::FIRST, b"abc\n".to_vec());
        d.record_changes(true);
        let _ = d.drain_changes();
        let base = d.revision();
        d.apply(Transaction::new(
            base,
            EditList::new(vec![Edit::insert(BytePos(1), "XY")]).unwrap(),
            TransactionOrigin::UserInput,
        ))
        .unwrap();
        let ring = Arc::clone(d.log.lists_since(base).unwrap().next().unwrap());
        let (forward, inverse) = d.undo.current_change().expect("a node");
        assert!(
            Arc::ptr_eq(&ring, forward),
            "the ring shares the node's list"
        );
        let inverse = Arc::clone(inverse);
        let ChangeDrain::Changes(entries) = d.drain_changes() else {
            panic!("entries");
        };
        assert!(Arc::ptr_eq(&entries[0].forward, &ring));
        assert!(Arc::ptr_eq(&entries[0].inverse, &inverse));
        let step = d.undo.undo().expect("an undo step");
        assert!(
            Arc::ptr_eq(&step.edits[0], &inverse),
            "undo applies the node's inverse"
        );
    }

    /// The line starts reserve near what the text needs, not a fixed `len / 32` (RFC-0042 R1).
    #[test]
    fn line_starts_reserve_by_the_texts_density() {
        let lines: Vec<u8> = (0..20_000)
            .flat_map(|i| format!("{i:079}\n").into_bytes())
            .collect();
        let starts = line_starts_of(&lines);
        assert_eq!(starts.len(), 20_001);
        assert!(
            starts.capacity() <= starts.len() * 5 / 4,
            "{}",
            starts.capacity()
        );
        for text in [&b""[..], b"\n", b"abc", &[b'\n'; 70_000]] {
            assert_eq!(
                line_starts_of(text).len(),
                crate::text::pos::count_newlines(text) + 1
            );
        }
    }

    /// [`Document::buffer_lines`] is Vim's line count.
    #[test]
    fn buffer_lines_is_vims_line_count() {
        for (text, n) in [
            ("", 1),
            ("a", 1),
            ("a\n", 1),
            ("a\nb", 2),
            ("\n", 1),
            ("\n\n", 2),
        ] {
            assert_eq!(
                Document::new(DocumentId::FIRST, text).buffer_lines(),
                n,
                "{text:?}"
            );
        }
    }

    #[test]
    fn text_arc_is_a_cheap_shared_handle() {
        let d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        // Two handles point at the SAME allocation (a refcount bump, not a copy).
        let a = d.text_arc();
        let b = d.text_arc();
        assert!(Arc::ptr_eq(&a, &b), "text_arc clones share the buffer");
        assert_eq!(&**a, b"abc");
    }

    #[test]
    fn a_held_snapshot_survives_a_later_edit() {
        // The whole point: a snapshot taken before an edit keeps the OLD bytes, because a committed edit
        // builds a fresh Arc rather than mutating the shared one in place.
        let mut d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        let snapshot = d.text_arc();
        d.apply(Transaction::new(
            d.revision(),
            EditList::new(vec![Edit::insert(BytePos(3), b"d".to_vec())]).unwrap(),
            TransactionOrigin::UserInput,
        ))
        .unwrap();
        assert_eq!(&**snapshot, b"abc", "the held snapshot is unchanged");
        assert_eq!(d.bytes(), b"abcd", "the live document advanced");
    }

    /// #852: every change inside an undo block undoes as one step, even ones that ask for a fresh group;
    /// after the block the next change starts its own group again.
    #[test]
    fn an_undo_block_undoes_as_one_step() {
        let mut d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        let put = |d: &mut Document, at: usize, s: &[u8]| {
            let list = EditList::new(vec![Edit::insert(BytePos(at), s.to_vec())]).unwrap();
            let txn = Transaction::new(d.revision(), list, TransactionOrigin::UserInput)
                .with_hint(GroupHint::BreakBefore);
            d.apply(txn).unwrap();
        };
        d.begin_undo_block();
        d.begin_undo_block(); // nested: folds into the outer block
        put(&mut d, 0, b"1");
        put(&mut d, 0, b"2");
        d.end_undo_block();
        assert!(!d.in_undo_block());
        put(&mut d, 0, b"3");
        assert_eq!(d.bytes(), b"321abc");
        d.undo();
        assert_eq!(
            d.bytes(),
            b"21abc",
            "the change after the block is its own step"
        );
        d.undo();
        assert_eq!(d.bytes(), b"abc", "the block's changes undo together");
    }

    fn put_continue(d: &mut Document, at: usize, s: &[u8]) {
        let list = EditList::new(vec![Edit::insert(BytePos(at), s.to_vec())]).unwrap();
        d.apply(Transaction::new(
            d.revision(),
            list,
            TransactionOrigin::UserInput,
        ))
        .unwrap();
    }

    /// #765: an empty edit list is no undo step and does not make the buffer modified.
    #[test]
    fn an_empty_transaction_is_no_undo_step() {
        let mut d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        d.mark_saved();
        let rev = d.revision();
        let empty = EditList::new(Vec::new()).unwrap();
        let after = d
            .apply(Transaction::new(rev, empty, TransactionOrigin::UserInput))
            .unwrap();
        assert!(after > rev, "the revision still advances (INV-TXN)");
        assert!(!d.is_modified());
        assert!(!d.can_undo());
        assert_eq!(d.history().node_count(), 1);
    }

    /// #766: a save closes the undo group, so undoing the change made after it lands on the saved state.
    #[test]
    fn a_save_breaks_the_undo_group() {
        let mut d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        put_continue(&mut d, 0, b"1");
        d.mark_saved();
        put_continue(&mut d, 0, b"2");
        assert!(d.is_modified());
        d.undo();
        assert_eq!(d.bytes(), b"1abc");
        assert!(!d.is_modified(), "back on the saved state");
    }

    /// #678: an undo sync makes the next change its own step even when it asks to continue the group.
    #[test]
    fn an_undo_sync_starts_a_new_step() {
        let mut d = Document::new(DocumentId::FIRST, b"abc".to_vec());
        put_continue(&mut d, 0, b"1");
        put_continue(&mut d, 0, b"2");
        d.sync_undo();
        put_continue(&mut d, 0, b"3");
        d.undo();
        assert_eq!(d.bytes(), b"21abc");
        d.undo();
        assert_eq!(
            d.bytes(),
            b"abc",
            "the changes before the sync stay one step"
        );
    }

    /// The text at `base` carried through `edits_since(base)` (RFC-0051): applying the kept lists in order.
    fn composed(base_text: &[u8], d: &Document, base: Revision) -> Option<Vec<u8>> {
        let es = d.edits_since(base)?;
        assert_eq!((es.base(), es.result()), (base, d.revision()));
        Some(
            es.lists()
                .iter()
                .fold(base_text.to_vec(), |t, l| l.apply_to(&t)),
        )
    }

    /// INV-ORIGIN (#2476): taking a change back (`retract_tracked`, the emptied line a command left
    /// unused) records the origin of the change it takes back, in the change record and the journal's log.
    #[test]
    fn a_retract_records_the_origin_of_the_change_it_takes_back() {
        let mut d = Document::new(DocumentId::FIRST, b"a\n".to_vec());
        d.record_change_meta(true);
        d.record_changes(true);
        let _ = d.drain_changes();
        let list = EditList::new(vec![Edit::insert(BytePos(0), b"\n".to_vec())]).unwrap();
        d.apply(Transaction::new(
            d.revision(),
            list,
            TransactionOrigin::Macro,
        ))
        .unwrap();
        assert!(d.retract_tracked(&mut []));
        assert_eq!(d.bytes(), b"a\n");
        let mut out = Vec::new();
        d.drain_change_meta(&mut out);
        let origins: Vec<_> = out.iter().map(|m| m.origin).collect();
        assert_eq!(origins, [TransactionOrigin::Macro; 2]);
        let ChangeDrain::Changes(entries) = d.drain_changes() else {
            panic!("the journal's log keeps both");
        };
        let origins: Vec<_> = entries.iter().map(|e| e.origin).collect();
        assert_eq!(origins, [TransactionOrigin::Macro; 2]);
    }

    fn put(d: &mut Document, at: usize, del: usize, s: &[u8]) {
        let list = EditList::new(vec![Edit::replace(BytePos(at), del, s.to_vec())]).unwrap();
        d.apply(Transaction::new(
            d.revision(),
            list,
            TransactionOrigin::UserInput,
        ))
        .unwrap();
    }

    /// RFC-0051: the 257th kept list evicts the oldest; every base still kept composes.
    #[test]
    fn the_entry_past_the_cap_evicts_the_oldest_list() {
        let mut d = Document::new(DocumentId::FIRST, b"".to_vec());
        let mut texts = vec![d.bytes().to_vec()];
        for i in 0..crate::MAX_KEPT_LISTS {
            put(&mut d, 0, 0, &[b'a' + (i % 26) as u8]);
            texts.push(d.bytes().to_vec());
        }
        assert_eq!(
            composed(&texts[0], &d, Revision::ZERO).as_deref(),
            Some(d.bytes())
        );
        put(&mut d, 0, 0, b"!");
        assert!(
            d.edits_since(Revision::ZERO).is_none(),
            "the oldest list left"
        );
        assert_eq!(
            composed(&texts[1], &d, Revision(1)).as_deref(),
            Some(d.bytes())
        );
        assert_eq!(
            d.edits_since(Revision(1)).map(|e| e.lists().len()),
            Some(crate::MAX_KEPT_LISTS)
        );
    }

    /// RFC-0051: one list over 1 MiB of payload clears the ring; the floor is the revision it made.
    #[test]
    fn a_list_over_the_byte_cap_clears_the_ring() {
        let mut d = Document::new(DocumentId::FIRST, b"ab\n".to_vec());
        put(&mut d, 0, 0, b"x");
        put(&mut d, 0, 0, &vec![b'y'; crate::MAX_KEPT_BYTES]);
        assert_eq!(d.revision(), Revision(2));
        assert!(d.edits_since(Revision::ZERO).is_none());
        assert!(
            d.edits_since(Revision(1)).is_none(),
            "no answer spans the big list"
        );
        assert!(d.edits_since(Revision(2)).unwrap().lists().is_empty());
        let at2 = d.bytes().to_vec();
        put(&mut d, 1, 2, b"z");
        assert_eq!(composed(&at2, &d, Revision(2)).as_deref(), Some(d.bytes()));
    }

    /// RFC-0051: the kept list is the one applied, after `keep_final_newline` extended it; an empty
    /// transaction keeps an empty list, so the revisions stay contiguous.
    #[test]
    fn the_kept_list_is_the_list_as_applied() {
        let mut d = Document::new(DocumentId::FIRST, b"ab\n".to_vec());
        d.set_keep_final_newline(true);
        put(&mut d, 2, 1, b"");
        assert_eq!(d.bytes(), b"ab\n", "the final newline is kept");
        assert_eq!(
            composed(b"ab\n", &d, Revision::ZERO).as_deref(),
            Some(&b"ab\n"[..])
        );
        d.apply(Transaction::new(
            d.revision(),
            EditList::default(),
            TransactionOrigin::UserInput,
        ))
        .unwrap();
        let es = d.edits_since(Revision(1)).unwrap();
        assert_eq!(es.lists().len(), 1);
        assert!(es.lists()[0].is_empty());
    }

    /// RFC-0051: a replacing document's log starts one past the one it consumed, so no answer spans the
    /// replace; `:e!` under `'undoreload'` restarts it (Q6), while an `'autoread'` reload keeps it.
    #[test]
    fn the_floor_follows_a_replace_and_a_reread() {
        let mut d = Document::new(DocumentId::FIRST, b"one\n".to_vec());
        put(&mut d, 0, 0, b"x");
        let d = Document::replacing(d, b"two\n".to_vec(), TransactionOrigin::Reload);
        assert_eq!(d.revision(), Revision(2));
        assert!(d.edits_since(Revision(1)).is_none());
        assert!(d.edits_since(Revision(2)).unwrap().lists().is_empty());

        let mut d = Document::new(DocumentId::FIRST, b"one\n".to_vec());
        assert!(d.reload_tracked(b"two\n".to_vec(), &mut []));
        assert_eq!(
            composed(b"one\n", &d, Revision::ZERO).as_deref(),
            Some(&b"two\n"[..])
        );
        let before = d.revision();
        assert!(d.reread_undoable(b"three\n".to_vec(), BytePos(0), &mut []));
        assert!(d.revision() > before);
        assert!(d.edits_since(before).is_none(), "no list spans a re-read");
        assert!(d.edits_since(Revision::ZERO).is_none());
        assert!(d.edits_since(d.revision()).unwrap().lists().is_empty());
        // Its undo is one more list, kept as any other.
        let at = d.revision();
        d.undo().unwrap();
        assert_eq!(composed(b"three\n", &d, at).as_deref(), Some(&b"two\n"[..]));
    }

    use proptest::strategy::Strategy as _;

    #[derive(Debug, Clone)]
    enum CapOp {
        Put(usize, usize, Vec<u8>),
        Empty,
        Undo,
        Redo,
        Chrono(bool),
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// RFC-0051 with the bound lowered, so eviction and over-cap clears happen in a short run (review
        /// round 1): every answer composes; answers are monotone (a base that answers, every later one
        /// does); the current revision always answers; and what one answer holds is within the bound.
        #[test]
        fn a_lowered_bound_still_composes(
            lists in 1usize..5,
            bytes in 41usize..160,
            init in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..12),
            ops in proptest::collection::vec(proptest::prop_oneof![
                6 => (0usize..16, 0usize..4, proptest::collection::vec(proptest::prelude::any::<u8>(), 0..60))
                    .prop_map(|(p, d, b)| CapOp::Put(p, d, b)),
                1 => proptest::strategy::Just(CapOp::Empty),
                2 => proptest::strategy::Just(CapOp::Undo),
                1 => proptest::strategy::Just(CapOp::Redo),
                1 => proptest::prelude::any::<bool>().prop_map(CapOp::Chrono),
            ], 0..40),
        ) {
            let mut d = Document::new(DocumentId::FIRST, init);
            d.log.set_cap(lists, bytes);
            let mut texts = vec![(d.revision(), d.bytes().to_vec())];
            for op in ops {
                match op {
                    CapOp::Put(p, del, ins) => {
                        let p = p.min(d.len());
                        let del = del.min(d.len() - p);
                        let list = EditList::new(vec![Edit::replace(BytePos(p), del, ins)]).unwrap();
                        d.sync_undo();
                        d.apply(Transaction::new(d.revision(), list, TransactionOrigin::UserInput))
                            .unwrap();
                    }
                    CapOp::Empty => {
                        d.apply(Transaction::new(d.revision(), EditList::default(), TransactionOrigin::UserInput))
                            .unwrap();
                    }
                    CapOp::Undo => { d.undo(); }
                    CapOp::Redo => { d.redo(); }
                    CapOp::Chrono(older) => { d.undo_chronological(older); }
                }
                let now = d.revision();
                if texts.last().map(|t| t.0) != Some(now) {
                    texts.push((now, d.bytes().to_vec()));
                }
                proptest::prop_assert!(d.edits_since(now).is_some_and(|e| e.lists().is_empty()));
                let mut answered = false;
                for (base, text) in &texts {
                    match d.edits_since(*base) {
                        Some(es) => {
                            answered = true;
                            proptest::prop_assert!(es.lists().len() <= lists);
                            let kept: usize = es.lists().iter().map(|l| l.payload_bytes()).sum();
                            proptest::prop_assert!(kept <= bytes, "{} bytes kept past {}", kept, bytes);
                            let carried = es.lists().iter().fold(text.clone(), |t, l| l.apply_to(&t));
                            proptest::prop_assert_eq!(carried.as_slice(), d.bytes(), "from {:?}", base);
                        }
                        None => {
                            proptest::prop_assert!(!answered, "{:?} answers None after an earlier base answered", base);
                        }
                    }
                }
            }
        }
    }
}
