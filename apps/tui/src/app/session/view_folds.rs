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

/// How a buffer's Document was replaced ([`ViewFolds::replaced`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Replace {
    /// A re-read of its file (`:e`, `:e!`, `:find`).
    Reread,
    /// A terminal snapshot (Terminal-Normal) after `dropped` lines left the top of the scrollback.
    Snapshot { dropped: usize },
}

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
    /// `:drop`), as RFC-0040 R2 orders a replace (#2074): every View on the buffer first follows its
    /// folds to the current text and re-anchors them there ([`ViewFolds::settle`]), which changes nothing
    /// a later reconcile would not when the command does not re-read (`:e other.txt`); then, when it did
    /// re-read, [`ViewFolds::replaced`] drops the folds of the windows showing the buffer, as nvim 0.12.7
    /// clears a window's folds on a re-read (#2077, #2137), and hidden Views keep the ones that fit.
    pub(super) fn edit_reloading<T>(
        &mut self,
        ws: &mut Workspace,
        files: &mut Files,
        edit: impl FnOnce(&mut Workspace, &mut Files) -> T,
    ) -> T {
        let doc = ws.focused_buffer();
        let reloads = |files: &Files| files.get(&doc).map(|bf| bf.reloads);
        let before = reloads(files);
        if before.is_some() {
            self.settle(ws, doc);
        }
        let out = edit(ws, files);
        if before.is_some() && reloads(files) != before {
            self.replaced(ws, doc, Replace::Reread);
        }
        out
    }

    /// The Views whose fold state is on `doc`: the windows showing it, and the hidden Views its anchors or
    /// computed folds name (every View with folds is reconciled, so keyed by its buffer, while shown).
    fn views_on(&self, ws: &Workspace, doc: DocumentId) -> Vec<ViewId> {
        let mut views: Vec<ViewId> = (0..ws.window_count())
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
        let mut seen = std::collections::HashSet::new();
        views.retain(|v| seen.insert(*v));
        views
    }

    /// RFC-0040 R2 step 1, before `doc`'s Document is replaced: every View on it follows its folds through
    /// the edits made since it was last reconciled (a hidden View's ranges lag its anchors) and re-anchors
    /// them at the current revision, so the ranges and the anchor keys agree and a second follow is a
    /// no-op. The replace then works from the followed ranges.
    pub(super) fn settle(&mut self, ws: &mut Workspace, doc: DocumentId) {
        let views: Vec<ViewId> = self
            .anchors
            .iter()
            .filter(|(v, (d, _))| *d == doc && self.folds.contains_key(v))
            .map(|(v, _)| *v)
            .collect();
        if views.is_empty() {
            return;
        }
        let Some(document) = ws.document_mut(doc) else {
            return;
        };
        let mut idx = crate::line_index::LineIndex::default();
        idx.refresh_for(doc, document.revision(), document.bytes());
        for v in views {
            if let (Some(fv), Some((_, a))) = (self.folds.get_mut(&v), self.anchors.get_mut(&v)) {
                a.follow(document, fv, |o| idx.line_of(o));
                a.anchor(document, fv, |l| idx.nth_line_start(l));
            }
        }
    }

    /// RFC-0040 R2 steps 2-4, after `doc`'s Document was replaced ([`ViewFolds::settle`] ran before): the
    /// replace retired every anchor (#2074), so each View on `doc` forgets its fold anchors (they are dead,
    /// not released). On a re-read the windows showing `doc` drop their folds (#2137) and a hidden View
    /// keeps the ones that still fit the new text, as nvim keeps an away window's (RFC-0040 F1, F2); on a
    /// terminal snapshot every View keeps its folds shifted up by the `dropped` lines, as its cursor moves,
    /// less the ones whose text is gone. The kept folds are re-anchored at once, so a hidden View's keep
    /// following edits made through other windows (RFC-0037 Q2).
    pub(super) fn replaced(&mut self, ws: &mut Workspace, doc: DocumentId, how: Replace) {
        let views = self.views_on(ws, doc);
        let shown: Vec<ViewId> = (0..ws.window_count())
            .filter(|&i| ws.pane(i).view.doc() == doc)
            .map(|i| ws.window_view(i))
            .collect();
        let Some(document) = ws.document_mut(doc) else {
            return;
        };
        let lines = crate::app::dispatch::line_count(document.bytes());
        let mut idx = None;
        for v in views {
            self.anchors.remove(&v);
            if how == Replace::Reread && shown.contains(&v) {
                self.rev.remove(&v);
                self.folds.remove(&v);
                continue;
            }
            let Some(fv) = self.folds.get_mut(&v) else {
                continue;
            };
            let dropped = match how {
                Replace::Reread => 0,
                Replace::Snapshot { dropped } => dropped,
            };
            fv.retain_mut(|f| {
                if f.start < dropped || f.end - dropped >= lines {
                    return false;
                }
                f.start -= dropped;
                f.end -= dropped;
                true
            });
            crate::folds::renest(fv);
            let idx = idx.get_or_insert_with(|| {
                let mut idx = crate::line_index::LineIndex::default();
                idx.refresh_for(doc, document.revision(), document.bytes());
                idx
            });
            let mut a = Anchored::default();
            a.anchor(document, fv, |l| idx.nth_line_start(l));
            self.anchors.insert(v, (doc, a));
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
