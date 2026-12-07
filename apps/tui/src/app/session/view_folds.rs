//! Folds keyed by View (RFC-0037 slice 1, D-078): the split copy, the copy a fresh View takes from a
//! window on its buffer, and the retire pass. Each View's manual folds are pinned to its buffer by line
//! anchors, so an edit through any window moves them, also while the View is hidden (RFC-0037 Q2: an
//! intentional divergence, nvim leaves a hidden window's folds on their old line numbers).

use std::collections::HashMap;

use ruse_core::{DocumentId, Revision, SplitDir, ViewId, Workspace};

use crate::folds::{Anchored, Fold};

/// The per-View fold maps of the session, borrowed for one operation.
pub(super) struct ViewFolds<'a> {
    pub(super) folds: &'a mut HashMap<ViewId, Vec<Fold>>,
    pub(super) anchors: &'a mut HashMap<ViewId, (DocumentId, Anchored)>,
    pub(super) rev: &'a mut HashMap<ViewId, (DocumentId, Revision)>,
}

impl ViewFolds<'_> {
    /// Split the focused window (`:split`, `:vsplit`, `C-w s`, `C-w v`, `:sfind`): the new View starts
    /// with a copy of the source's folds, each open or closed as it was (nvim). Returns the new View.
    pub(super) fn split(&mut self, ws: &mut Workspace, dir: SplitDir) -> ViewId {
        let from = ws.focused_view();
        let to = ws.split(dir);
        self.copy(ws, from, to);
        to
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
