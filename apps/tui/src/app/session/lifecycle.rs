//! The lifecycle drain (RFC-0040 R3, D-081, #945): the workspace records every buffer it wipes, View it
//! retires and Document it replaces, whichever path did it (`:bd`, `:close`, `:only`, an exited terminal,
//! `:e!`), and the session drains the list once per pass, before the frame (and after each Ex command, so
//! a `+cmd` or a `|` command sees the result). Every map the session keys by a [`DocumentId`] or a
//! [`ViewId`] is pruned here, in one place, and [`Session::assert_no_retired_ids`] checks that none is
//! missed. The visibility caches (`pane_idx`, the painter's per-buffer search cache) are kept to the
//! buffers the windows show each frame instead, so a wiped buffer leaves them there.

use ruse_core::{DocumentId, Lifecycle, Replace, ViewId};

use super::view_folds::{self, ViewFolds};
use super::{persist, Session};

impl Session {
    /// Take the workspace's lifecycle events and prune the session's state by them.
    pub(crate) fn drain_lifecycle(&mut self) {
        for event in self.ed.ws.take_lifecycle() {
            let mut vf = ViewFolds {
                folds: &mut self.folds,
                anchors: &mut self.fold_anchors,
                rev: &mut self.fold_rev,
            };
            match event {
                Lifecycle::ViewRetired(v) => vf.retire(&mut self.ed.ws, v),
                Lifecycle::BufferWiped(id) => self.forget_buffer(id),
                // A re-read drops the shown windows' folds and keeps a hidden View's that fit (RFC-0040
                // R2 steps 2-4); step 1 ran before the replace (`ViewFolds::edit_reloading`).
                Lifecycle::Replaced {
                    doc,
                    reason: Replace::Reload,
                } => vf.replaced(&mut self.ed.ws, doc, view_folds::Replace::Reread),
                // A terminal snapshot carries the folds at its call site, which knows the lines the
                // scrollback dropped (`Session::replace_terminal_lines`).
                Lifecycle::Replaced {
                    reason: Replace::Snapshot,
                    ..
                } => {}
            }
        }
    }

    /// Drop everything the session keyed by wiped buffer `id`. Its file entry goes with its recovery
    /// journal (`:bd!` lets its changes go, as nvim deletes the swap file, #862); a terminal's lanes are
    /// cancelled (RFC-0038: its job ends with its buffer, not its window) and its child is hung up as the
    /// terminal drops.
    fn forget_buffer(&mut self, id: DocumentId) {
        if let Some(bf) = self.ed.files.forget(id) {
            persist::journal::discard(Some(bf.path.as_path()));
        }
        if let Some(mut w) = self.journal_writers.remove(&id) {
            w.discard();
        }
        self.journal_failed.remove(&id);
        self.disk_changed.remove(&id);
        self.disk_warned.remove(&id);
        self.highlighters.remove(&id);
        self.view_mode.remove(&id);
        self.buffer_used.remove(&id);
        self.readonly.forget(id);
        self.lsp.forget_buffer(id);
        if self.unnamed_start == Some(id) {
            self.unnamed_start = None;
        }
        self.sched.close_owner(id);
        #[cfg(unix)]
        self.terminals.remove(&id);
    }

    /// The lifecycle walker (RFC-0040 R3; RFC-0034's "no `Files` key without a live buffer"): panic if a
    /// session map still names a wiped buffer or a retired View. Holds after each drain.
    pub(crate) fn assert_no_retired_ids(&self) {
        let ws = &self.ed.ws;
        let docs = self
            .ed
            .files
            .buffer_ids()
            .chain(self.journal_writers.keys().copied())
            .chain(self.journal_failed.iter().copied())
            .chain(self.disk_changed.iter().copied())
            .chain(self.disk_warned.keys().copied())
            .chain(self.highlighters.keys().copied())
            .chain(self.view_mode.keys().copied())
            .chain(self.buffer_used.keys().copied())
            .chain(self.readonly.buffer_ids())
            .chain(self.lsp.buffer_ids())
            .chain(self.unnamed_start)
            .chain(self.fold_anchors.values().map(|(d, _)| *d))
            .chain(self.fold_rev.values().map(|k| k.doc))
            .chain(self.sched.lanes().iter().filter_map(|l| l.key.owner()))
            .chain(self.lsp.tasks().running().map(|t| t.doc))
            .chain(self.sched.tasks().running().map(|t| t.doc));
        #[cfg(unix)]
        let docs = docs.chain(self.terminals.keys().copied());
        for id in docs {
            assert!(
                ws.doc_is_live(id),
                "a session map holds wiped buffer {id:?}"
            );
        }
        let views: Vec<ViewId> = self
            .folds
            .keys()
            .chain(self.fold_anchors.keys())
            .chain(self.fold_rev.keys())
            .copied()
            .collect();
        for v in views {
            assert!(ws.view_is_live(v), "a session map holds retired View {v:?}");
        }
    }
}
