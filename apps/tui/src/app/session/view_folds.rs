//! Folds keyed by View (RFC-0037 slice 1, D-078): the split copy, the copy a fresh View takes from a
//! window on its buffer, and the retire pass. Each View's manual folds are pinned to its buffer by line
//! anchors, so an edit through any window moves them, also while the View is hidden (RFC-0037 Q2: an
//! intentional divergence, nvim leaves a hidden window's folds on their old line numbers).

use std::collections::HashMap;

use ruse_core::{DocumentId, Revision, SplitDir, ViewId, Workspace};

use crate::app::dispatch::Files;
use crate::folds::{Anchored, Fold};

/// A split that leaves a window no row or column (nvim's message; #837).
pub(super) const E36: &str = "E36: Not enough room";

/// The per-View fold maps of the session, borrowed for one operation.
pub(super) struct ViewFolds<'a> {
    pub(super) folds: &'a mut HashMap<ViewId, Vec<Fold>>,
    pub(super) anchors: &'a mut HashMap<ViewId, (DocumentId, Anchored)>,
    pub(super) rev: &'a mut HashMap<ViewId, (DocumentId, Revision)>,
}

impl ViewFolds<'_> {
    /// Split the focused window (`:split`, `:vsplit`, `C-w s`, `C-w v`, `:sfind`): the new View starts
    /// with a copy of the source's folds, each open or closed as it was (nvim). Returns the new View, or
    /// `None` when the flat layout, re-tiled in `dir`, could not give every window a row and a column of
    /// the text area `area` (`(cols, text_rows)` of the last frame): the caller reports [`E36`] and no
    /// window is made (#837).
    pub(super) fn split(
        &mut self,
        ws: &mut Workspace,
        dir: SplitDir,
        area: (u16, u16),
    ) -> Option<ViewId> {
        if !crate::ui::layout::fits(area.0, area.1, ws.window_count() + 1, dir) {
            return None;
        }
        let from = ws.focused_view();
        let to = ws.split(dir);
        self.copy(ws, from, to);
        Some(to)
    }

    /// The copy rule (RFC-0037): bring `from`'s folds up to its buffer's current revision first (an
    /// unfocused source's anchors moved with the edits, its ranges did not), then clone them under `to`
    /// and anchor the clone at once, so an edit later in the same command (`:split | 1d`) moves both.
    /// The line index is built here, for the buffer's current revision: the frame's may be older. Both
    /// Views show the focused buffer.
    pub(super) fn copy(&mut self, ws: &mut Workspace, from: ViewId, to: ViewId) {
        let doc = ws.focused_buffer();
        let Some(fv) = self.folds.get(&from).cloned() else {
            return;
        };
        let Some(document) = ws.document_mut(doc) else {
            return;
        };
        let mut idx = crate::line_index::LineIndex::default();
        idx.refresh_for(doc, document.revision(), document.bytes());
        let mut fv = fv;
        if let Some((_, a)) = self.anchors.get_mut(&from) {
            a.follow(document, &mut fv, |o| idx.line_of(o));
            a.anchor(document, &fv, |l| idx.nth_line_start(l));
            if let Some(src) = self.folds.get_mut(&from) {
                src.clone_from(&fv);
            }
            let mut clone = Anchored::default();
            clone.anchor(document, &fv, |l| idx.nth_line_start(l));
            self.anchors.insert(to, (doc, clone));
        }
        if let Some(&r) = self.rev.get(&from) {
            self.rev.insert(to, r);
        }
        self.folds.insert(to, fv);
    }

    /// A View that shows its buffer for the first time (a fresh View on `:b`/`:e` while every View of the
    /// buffer is on screen) copies the first window in layout order that shows the buffer and has folds
    /// (RFC-0037: until slice 4 picks nvim's most recent `wininfo` entry), else starts with none. The
    /// focused window must show `vid`.
    pub(super) fn adopt(&mut self, ws: &mut Workspace, vid: ViewId) {
        if self.folds.contains_key(&vid) {
            return;
        }
        let doc = ws.focused_buffer();
        let source = (0..ws.window_count())
            .filter(|&i| ws.pane(i).view.doc() == doc)
            .map(|i| ws.window_view(i))
            .find(|&v| v != vid && self.folds.contains_key(&v));
        match source {
            Some(from) => self.copy(ws, from, vid),
            None => {
                self.folds.insert(vid, Vec::new());
            }
        }
    }

    /// Run `edit`, a command that may re-read the focused buffer's file (`:e`, `:e!`, `:e %`, `:find`,
    /// `:drop`), and when it did, drop the folds of every View on that buffer, shown or hidden: nvim
    /// 0.12.7 clears every window's folds on a re-read, whatever the new text (#2077). The re-read put a
    /// new Document with a new anchor store under the same id, so the old anchors are forgotten, not
    /// released; an indent View recomputes at the next reconcile.
    pub(super) fn edit_reloading<T>(
        &mut self,
        ws: &mut Workspace,
        files: &mut Files,
        edit: impl FnOnce(&mut Workspace, &mut Files) -> T,
    ) -> T {
        let doc = ws.focused_buffer();
        let reloads = |files: &Files| files.get(&doc).map(|bf| bf.reloads);
        let before = reloads(files);
        let out = edit(ws, files);
        if before.is_some() && reloads(files) != before {
            self.forget_doc(ws, doc);
        }
        out
    }

    /// Forget the fold state of every View on `doc` (see [`ViewFolds::edit_reloading`]): the shown ones,
    /// and the hidden ones its anchors or computed folds name (every View with folds is reconciled, so
    /// keyed by its buffer, while shown).
    fn forget_doc(&mut self, ws: &Workspace, doc: DocumentId) {
        let views: Vec<ViewId> = (0..ws.window_count())
            .filter(|&i| ws.pane(i).view.doc() == doc)
            .map(|i| ws.window_view(i))
            .chain(
                self.anchors
                    .iter()
                    .filter(|(_, (d, _))| *d == doc)
                    .map(|(v, _)| *v),
            )
            .chain(
                self.rev
                    .iter()
                    .filter(|(_, (d, _))| *d == doc)
                    .map(|(v, _)| *v),
            )
            .collect();
        for v in views {
            self.anchors.remove(&v);
            self.rev.remove(&v);
            self.folds.remove(&v);
        }
    }

    /// Drop the folds of every View the workspace retired (`:close`, `:only`, `:bwipeout`) and release
    /// their anchors when the buffer is still loaded. Hidden Views keep theirs.
    pub(super) fn retire(&mut self, ws: &mut Workspace) {
        self.folds.retain(|v, _| ws.view_is_live(*v));
        self.rev.retain(|v, _| ws.view_is_live(*v));
        let dead: Vec<ViewId> = self
            .anchors
            .keys()
            .copied()
            .filter(|v| !ws.view_is_live(*v))
            .collect();
        for v in dead {
            if let Some((doc, mut a)) = self.anchors.remove(&v) {
                if let Some(d) = ws.document_mut(doc) {
                    a.release(d);
                }
            }
        }
    }
}
