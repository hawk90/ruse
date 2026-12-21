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
                } => {
                    vf.replaced(&mut self.ed.ws, doc, view_folds::Replace::Reread);
                    // Its diagnostics come back against the new text (#778), as nvim's `BufRead` does.
                    self.lsp.reread_diagnostics(&mut self.ed.ws, doc);
                }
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
        {
            self.terminals.remove(&id);
            self.terminals_stale.remove(&id);
        }
    }

    /// The lifecycle walker (RFC-0040 R3; RFC-0034's "no `Files` key without a live buffer"): panic if a
    /// session map still names a wiped buffer or a retired View. Holds after each drain.
    ///
    /// Every set or map of buffer or View ids is here (#2500). Left out, by design: the visibility caches
    /// (module doc); and single transient ids that are checked against the workspace each time they are
    /// read and never accumulate: `macro_undo` (`document_mut`), `alt_file` (compared with the live focus;
    /// ids only grow, so a wiped id never matches one), the snippet session, the trace watch, and the
    /// modal prompts (`emacs_prompt`, `changed_prompt`, the buffer picker), which end on their next key.
    /// In the LSP coordinator (whose `buffer_ids` this chains, the supervisor's reopen lists included):
    /// `diag_store`'s `released`, the buffers whose diagnostic sets were dropped, a queue the next
    /// `DiagStore::follow` drains (it may name a wiped buffer until then); and a pending `workspace/executeCommand`,
    /// which acts on the whole workspace and outlives the buffer it was run from (#2249).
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
            .chain(self.sched.tasks().running().map(|t| t.doc))
            .chain(self.sched.requeued_docs());
        #[cfg(unix)]
        let docs = docs
            .chain(self.terminals.keys().copied())
            .chain(self.terminals_stale.iter().copied());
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

#[cfg(test)]
mod tests {
    use super::super::{SessionInit, TermInfo};
    use super::*;
    use crate::sched::{Output, TaskKind};

    fn session() -> (crate::TestDir, Session) {
        let dir = crate::TestDir::new("lifecycle");
        let s = Session::new(SessionInit {
            path: None,
            fmt: crate::persist::encoding::FileFormat::default(),
            initial: Vec::new(),
            status: String::new(),
            profile: "vim",
            term: TermInfo::default(),
            cwd: dir.to_path_buf(),
            trusted: false,
            rescue: false,
        });
        (dir, s)
    }

    /// #2500: a hidden terminal marked stale and then wiped leaves no mark behind; the drain prunes it, as
    /// it prunes the terminal itself.
    #[cfg(unix)]
    #[test]
    fn a_wiped_buffer_leaves_no_stale_terminal_mark() {
        let (_dir, mut s) = session();
        let id = s.ed.ws.add_buffer(&b"out\n"[..], None);
        s.terminals_stale.insert(id);
        s.assert_no_retired_ids();
        assert!(s.ed.ws.remove_buffer(id));
        s.drain_lifecycle();
        assert!(s.terminals_stale.is_empty());
        s.assert_no_retired_ids();
    }

    /// #2500: the walker sees a stale-terminal mark of a wiped buffer, so a path that forgets it fails.
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "a session map holds wiped buffer")]
    fn the_walker_checks_stale_terminal_marks() {
        let (_dir, mut s) = session();
        let id = s.ed.ws.add_buffer(&b"out\n"[..], None);
        assert!(s.ed.ws.remove_buffer(id));
        s.drain_lifecycle();
        s.terminals_stale.insert(id);
        s.assert_no_retired_ids();
    }

    /// #2246: a buffer wiped while its diagnostics are converted on the worker pool. The conversion is a
    /// pool task of the buffer (the walker checks it), the wipe cancels it and forgets it in the
    /// coordinator, and its result never reaches the wiped buffer.
    #[test]
    fn a_buffer_wiped_mid_conversion_leaves_nothing_behind() {
        let dir = crate::TestDir::new("diag-wipe");
        let mut s = Session::new(SessionInit {
            path: None,
            fmt: crate::persist::encoding::FileFormat::default(),
            initial: Vec::new(),
            status: String::new(),
            profile: "vim",
            term: TermInfo::default(),
            cwd: dir.to_path_buf(),
            trusted: None,
            rescue: false,
        });
        let keep = s.ed.ws.focused_buffer();
        let id = s.ed.ws.add_buffer(&b"aa\nbb\n"[..], Some("a.rs".into()));
        // Hold the worker, so the conversion is still queued when its buffer goes.
        let (open, gate) = std::sync::mpsc::channel::<()>();
        let block = Box::new(move || {
            let _ = gate.recv();
            Output::JournalHash([0; 32])
        });
        let rev = s.ed.ws.focused().doc.revision();
        let blocker = s.sched.submit(TaskKind::JournalHash, keep, rev, block);
        let params = serde_json::json!({"uri": "file:///a.rs", "diagnostics": [{
            "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}},
            "message": "b"
        }]});
        s.lsp.submit_publishes(
            &mut s.ed.ws,
            vec![(id, params.into())],
            Vec::new(),
            &mut s.sched,
        );
        let docs: Vec<DocumentId> = s.sched.tasks().running().map(|t| t.doc).collect();
        assert_eq!(docs, [keep, id], "the conversion is a task of its buffer");
        s.assert_no_retired_ids();

        assert!(s.ed.ws.remove_buffer(id));
        s.drain_lifecycle();
        s.assert_no_retired_ids();
        assert_eq!(s.sched.tasks().ended().1, 1, "its task was cancelled");
        assert!(s.lsp.buffer_ids().all(|d| d != id));

        open.send(()).unwrap();
        let done = s.sched.wait(blocker.expect("the pool takes it"));
        s.sched.requeue(done);
        s.apply_pool_results();
        // A hang guard: the job must come back; only "never" fails (#2297).
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while s.sched.pool_stats().1 > 0 {
            assert!(
                std::time::Instant::now() < until,
                "the skipped job never came back"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
            s.apply_pool_results();
        }
        assert!(s.lsp.diagnostics_for(id).is_empty());
        s.assert_no_retired_ids();
    }
}
