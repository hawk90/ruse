//! The passes `Session::pre_frame` runs before each render (#1355): fold reconcile, the crash-rescue
//! journals, the `:s///c` follow and the per-window scroll. Each borrows the `Session` fields it uses.
//! The frame entry points themselves live here too (#1496): [`Session::pre_frame`],
//! [`Session::post_render`], the poll timeout, the status-line flags and the fold invariant check.

use super::{
    action_picker, confirm_prompt, journal_outcome, line_index, persist, recover, ref_picker,
    run_ex, scrolloff_for, viewport, window_rects, DocumentId, Editing, FrameCtx, Mode, Overlay,
    PaneFrame, PaneLines, PaneText, Rect, ScrollValid, Session, WinView,
};

impl Session {
    /// The line index of each buffer a window shows besides the focused one (#1182), rebuilt only on its
    /// own edits, and dropped once no window shows it. Before the fold reconcile, which reads every shown
    /// View's buffer through it (RFC-0037 slice 2).
    pub(super) fn refresh_pane_indexes(&mut self) {
        let Session {
            ed: Editing { ws, .. },
            pane_idx,
            ..
        } = self;
        let focus_buf = ws.focused_buffer();
        for i in 0..ws.window_count() {
            let p = ws.pane(i);
            if p.view.doc() != focus_buf {
                pane_idx.refresh(p.view.doc(), p.doc.revision(), p.doc.bytes());
            }
        }
        pane_idx.retain(|d| {
            d != focus_buf && (0..ws.window_count()).any(|i| ws.pane(i).view.doc() == d)
        });
    }

    /// Fold reconcile (per frame), for every View a window shows (RFC-0037: folds are per View, and every
    /// pane paints and scrolls with its own): (0) drop the folds of retired Views, and give the focused
    /// View, when it shows its buffer for the first time, a copy of another window's on it; (a) carry each
    /// shown View's manual folds through the edits since it was last reconciled by their line anchors
    /// (#819), edits made through any window included, or recompute its indent folds when its buffer
    /// changed; (b) in Insert and Replace mode open the folds holding the focused cursor line, as nvim does
    /// when Insert starts ("the cursor line is never folded"). The cursor may rest inside a closed fold
    /// otherwise; it paints on the fold's summary row. A hidden View is brought up to date when it is
    /// shown again, or copied.
    pub(super) fn reconcile_folds(&mut self) {
        let Session {
            ed: Editing { ws, .. },
            line_idx,
            pane_idx,
            folds,
            fold_anchors,
            fold_method,
            foldlevel,
            foldenable,
            fold_rev,
            ..
        } = self;
        let mut vf = super::view_folds::ViewFolds {
            folds,
            anchors: fold_anchors,
            rev: fold_rev,
        };
        vf.retire(ws);
        let focused = ws.focused_view();
        vf.adopt(ws, focused);
        let focus_buf = ws.focused_buffer();
        for i in 0..ws.window_count() {
            let vid = ws.window_view(i);
            let (buf, revision, tabs, sw) = {
                let p = ws.pane(i);
                (
                    p.view.doc(),
                    p.doc.revision(),
                    p.view.tabs(),
                    p.view.shift_width(),
                )
            };
            // The buffer's line index at its current revision: refreshed for the focused buffer and, by
            // `refresh_pane_indexes`, for the others.
            let idx = if buf == focus_buf {
                &*line_idx
            } else if let Some(ix) = pane_idx.get(buf, revision) {
                ix
            } else {
                continue;
            };
            let indent = fold_method.get(&buf).copied() == Some(crate::input::FoldMethod::Indent);
            if indent {
                // Indent folds are DERIVED: recompute from indentation whenever the buffer content changed
                // (revision bump), then apply the foldlevel/foldenable rule. This resets any per-fold
                // za/zo/zc toggle on edit — an honest first slice; foldlevel drives closed state between
                // edits (zr/zm/zR/zM and :set foldlevel re-apply immediately, below).
                if fold_rev.get(&vid) != Some(&(buf, revision)) {
                    let Some(doc) = ws.document(buf) else {
                        continue;
                    };
                    let mut computed = crate::folds::compute_indent_folds(doc.bytes(), tabs, sw);
                    let en = foldenable.get(&buf).copied().unwrap_or(true);
                    let fdl = if en {
                        foldlevel.get(&buf).copied().unwrap_or(0)
                    } else {
                        usize::MAX // foldenable off ⇒ nothing closed
                    };
                    crate::folds::apply_foldlevel(&mut computed, fdl);
                    folds.insert(vid, computed);
                    fold_rev.insert(vid, (buf, revision));
                }
                // Derived folds need no anchors; manual ones made before `:set fdm=indent` lose theirs.
                if let Some((_, mut a)) = fold_anchors.remove(&vid) {
                    if let Some(doc) = ws.document_mut(buf) {
                        a.release(doc);
                    }
                }
            } else if let Some(fv) = folds.get_mut(&vid) {
                // Manual folds are NOT recomputed: their anchors carry them through the edits.
                let (_, a) = fold_anchors
                    .entry(vid)
                    .or_insert_with(|| (buf, Default::default()));
                let Some(doc) = ws.document(buf) else {
                    continue;
                };
                a.follow(doc, fv, |o| idx.line_of(o));
                if !a.current(revision, fv) {
                    if let Some(doc) = ws.document_mut(buf) {
                        a.anchor(doc, fv, |l| idx.nth_line_start(l));
                    }
                }
            }
        }
        if matches!(
            ws.focused().view.mode(),
            Mode::Insert | Mode::Replace | Mode::VirtualReplace
        ) {
            if let Some(fv) = folds.get_mut(&focused) {
                crate::folds::open_at(fv, line_idx.line_of(ws.focused().view.cursor().0));
            }
        }
    }

    /// Each window's [`PaneFrame`] for this frame: its View and the index of its closed folds, built once
    /// after the reconcile, which the scroll passes, the highlight range and the paint all read.
    pub(super) fn pane_frames(&self) -> Vec<PaneFrame> {
        (0..self.ed.ws.window_count())
            .map(|i| {
                let view = self.ed.ws.window_view(i);
                PaneFrame {
                    view,
                    fold_index: crate::folds::FoldIndex::new(crate::folds::for_view(
                        &self.folds,
                        view,
                    )),
                    virt_rows: Vec::new(),
                }
            })
            .collect()
    }

    /// Crash-rescue store + recovery journal cover EVERY recoverable buffer, not just the focused one
    /// (#856): each file-backed buffer (keyed by its own path, F-007; incl. `:e`-opened ones) and the
    /// pathless start buffer. A scratch buffer (`:enew`) is skipped so its bytes never land in some
    /// file's recovery. `save()` clears a buffer's journal by path, so this stays consistent.
    pub(super) fn publish_rescue(&mut self) {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            journals,
            journal_writers,
            journal_failed,
            readonly,
            unnamed_start,
            rescue,
            ..
        } = self;
        readonly.follow(files);
        if *rescue {
            let now = std::time::Instant::now();
            let mut entries = Vec::with_capacity(files.len() + 1);
            // `'noswapfile'`, `'updatecount'` 0 or Emacs's `auto-save-default` nil: no journal (#619).
            let journaling = |bf: &crate::app::dispatch::BufferFile| {
                bf.swapfile
                    && files.write.updatecount > 0
                    && files
                        .write
                        .emacs
                        .as_ref()
                        .is_none_or(|e| e.auto_save_default)
            };
            for (id, bf) in files.iter() {
                let Some(doc) = ws.document_mut(*id) else {
                    continue;
                };
                if !journaling(bf) {
                    if let Some(mut w) = journal_writers.remove(id) {
                        w.discard();
                    }
                    continue;
                }
                let Some(j) = *journals else {
                    // No state directory: journaling is off, and the first modified buffer says so once.
                    if doc.is_modified() && journal_failed.insert(*id) {
                        status.error(format!(
                            "E303: unable to write the recovery journal for \"{}\": no state directory \
                             (set XDG_STATE_HOME or HOME)",
                            bf.path.display()
                        ));
                    }
                    continue;
                };
                let w = journal_writers
                    .entry(*id)
                    .or_insert_with(|| persist::journal::Writer::new(j, &bf.path, bf.fmt));
                w.follow(j, &bf.path);
                // Drain the change log (and drop the journal of a buffer that became clean: undone back to
                // the saved text, saved, or re-read with `:e!`, #862), then sync if the policy says so.
                w.absorb(doc, bf.fmt, now);
                if w.due_every(now, files.write.updatecount) {
                    let r = w.flush(doc);
                    journal_outcome(r, *id, &bf.path, w.journal(), journal_failed, status);
                }
                entries.push(recover::Entry {
                    path: Some(bf.path.clone()),
                    journal: w.journal().to_path_buf(),
                    canonical: Some(w.doc().to_path_buf()),
                    format: bf.fmt,
                    bytes: doc.text_arc(),
                    modified: doc.is_modified(),
                    revision: doc.revision().0,
                    node: doc.history().current_seq().0,
                });
            }
            if let (Some(doc), Some(j)) = (unnamed_start.and_then(|id| ws.document(id)), *journals)
            {
                entries.push(recover::Entry {
                    path: None,
                    journal: j.unnamed(),
                    canonical: None,
                    format: persist::encoding::FileFormat::default(),
                    bytes: doc.text_arc(),
                    modified: doc.is_modified(),
                    revision: doc.revision().0,
                    node: doc.history().current_seq().0,
                });
            }
            // A buffer that is gone or lost its file (`:bd!`) lets its changes go with its journal.
            journal_writers.retain(|id, w| {
                let keep = files.contains_key(id) && ws.doc_is_live(*id);
                if !keep {
                    w.discard();
                }
                keep
            });
            recover::sync(entries);
        }
    }

    /// During a `:s///c` confirm, follow the current match so the viewport scrolls it into view.
    pub(super) fn follow_confirm(&mut self) {
        let Session {
            ed: Editing { ws, status, .. },
            confirm,
            ..
        } = self;
        if let Some(c) = &confirm {
            if let Some(s) = c.subs.get(c.idx) {
                ws.place_focused_cursor(s.start);
                status.echo(confirm_prompt(c));
            }
        }
    }

    /// Per-window viewport pass: scroll each pane so ITS cursor stays visible in ITS rectangle
    /// (F-007 acceptance #1 — independent scroll), counting the screen rows its wrapped lines take
    /// (nvim's update_topline, #615), and sideways when it does not wrap. Geometry is shared with
    /// render below.
    pub(super) fn scroll_windows(
        &mut self,
        cols: u16,
        term_rows: u16,
        panes: &[PaneFrame],
    ) -> (u16, Vec<Rect>, Vec<WinView>) {
        let global_so = self.scrolloff;
        let Session {
            ed: Editing { ws, .. },
            line_idx,
            pane_idx,
            folds,
            lsp,
            ui_opts,
            scroll_valid,
            ..
        } = self;
        let text_rows =
            crate::ui::layout::BottomLayout::new(term_rows, ui_opts.cmdheight).text_rows;
        let rects = window_rects(cols, text_rows, ws.window_count(), ws.split_dir());
        let focus_buf = ws.focused_buffer();
        let mut wins = Vec::with_capacity(rects.len());
        for (i, rect) in rects.iter().enumerate() {
            // Each window scrolls over its own View's folds (RFC-0037 slice 2).
            let pane = &panes[i];
            let pane_folds = crate::folds::for_view(folds, pane.view);
            let (win, top, leftcol, skipcol) = place_window(
                ws.pane(i),
                Window {
                    index: i,
                    rect,
                    // Each window's sign column from its own buffer's diagnostics (#1003).
                    signs: !lsp.diagnostics_for(ws.pane(i).view.doc()).is_empty(),
                    folds: pane_folds,
                    fold_index: &pane.fold_index,
                    virt: &pane.virt_rows,
                    global_so,
                    scroll_valid: *scroll_valid,
                },
                focus_buf,
                line_idx,
                pane_idx,
                ui_opts,
            );
            ws.set_top(i, top);
            ws.set_leftcol(i, leftcol);
            ws.set_skipcol(i, skipcol);
            // The window's text columns: 'wrapmargin' counts from its right edge, after the gutter.
            ws.set_text_cols(i, win.width);
            wins.push(win);
        }
        (text_rows, rects, wins)
    }
}

/// One window of the frame: where it is and what its gutter and folds show.
struct Window<'a> {
    index: usize,
    rect: &'a Rect,
    signs: bool,
    folds: &'a [crate::folds::Fold],
    /// The index of `folds`' closed folds, built once for the frame.
    fold_index: &'a crate::folds::FoldIndex,
    /// `(after_line, rows)` of the image blocks the window shows.
    virt: &'a [(usize, usize)],
    /// The global `'scrolloff'` (a window-local value overrides it).
    global_so: i64,
    /// What the last scroll command left valid, if it still holds.
    scroll_valid: Option<ScrollValid>,
}

/// Lay out one window for the frame and scroll it to its cursor: its `WinView` and the top line, left
/// column and skipped columns to store on its view.
fn place_window(
    p: ruse_core::workspace::Pane<'_>,
    w: Window<'_>,
    focus_buf: DocumentId,
    line_idx: &line_index::LineIndex,
    pane_idx: &line_index::PaneIndexes,
    ui_opts: &crate::app::set_exec::UiOptions,
) -> (WinView, usize, usize, usize) {
    let idx = if p.view.doc() == focus_buf {
        line_idx
    } else {
        pane_idx
            .get(p.view.doc(), p.doc.revision())
            .unwrap_or(line_idx)
    };
    let text = PaneText {
        bytes: p.doc.bytes(),
        idx,
    };
    let height = w.rect.h as usize;
    let mut win = WinView::resolve(
        p.view,
        &ui_opts.display,
        w.rect.w as usize,
        height,
        text.line_count(),
        w.signs,
    )
    .with_folds(w.folds);
    let cursor = p.view.cursor().0.min(text.bytes.len());
    let cline = idx.line_of(cursor);
    let lines = PaneLines {
        text,
        win: &win,
        folds: w.folds,
        fold_index: w.fold_index,
        virt: w.virt,
        height,
    };
    let so = scrolloff_for(p.view, w.global_so);
    // The cursor's line laid out up to the cursor (a huge line costs no more), once: the
    // scroll rules below read the same column.
    let line_byte = cursor - text.start(cline);
    let (start, end, vcol) = crate::ui::window_view::cursor_place(
        &win,
        text,
        cline,
        line_byte,
        win.tab_end(p.view.mode()),
    );
    let sc = crate::scroll::Scroll {
        lines: &lines,
        height,
        so,
        sms: win.smoothscroll,
        tab_end: win.tab_end(p.view.mode()),
        memo: std::cell::Cell::new(Some((cline, line_byte, vcol))),
    };
    // The top line's skipped columns (#615): the cursor moved into them shows them again,
    // and a new top line starts unskipped.
    let mut pos = crate::scroll::ViewPos {
        top: p.view.top(),
        skipcol: if win.wrap { p.view.skipcol() } else { 0 },
        line: cline,
        byte: cursor - text.start(cline),
        curswant: 0,
    };
    pos.skipcol = sc.uncover_cursor(&pos);
    if !win.smoothscroll && pos.skipcol > 0 {
        // Without 'smoothscroll' a scroll's leftover skipped columns are gone once the
        // cursor has moved (nvim's `curs_columns` runs before the top line is checked).
        pos.skipcol = sc.frame_skipcol(&pos);
    }
    let skipped = crate::scroll::TopSkipped {
        lines: &lines,
        top: pos.top,
        rows: sc.skipped_rows(pos.skipcol),
    };
    let kept = w.scroll_valid
        == Some(ScrollValid {
            window: w.index,
            cursor,
            top: pos.top,
            revision: p.doc.revision(),
        });
    let sj = viewport::scrolljump_rows(ui_opts.display.scrolljump, height);
    let sms = (win.smoothscroll && win.wrap).then_some(win.width);
    let (top, sms_skip) = if kept {
        (pos.top, None)
    } else {
        let (top, skip) =
            viewport::update_topline_sms(&skipped, pos.top, cline, height, so, sj, sms);
        if top == pos.top || skip.is_some_and(|s| s > 0) {
            (top, skip)
        } else {
            // nvim validates the top line again before it draws: a far jump centred
            // without 'scrolloff' (`scroll_cursor_halfway`) then gets its context rows.
            (
                viewport::update_topline(&lines, top, cline, height, so, sj),
                skip,
            )
        }
    };
    if top != pos.top || sms_skip.is_some() {
        pos.top = top;
        pos.skipcol = sms_skip.unwrap_or(0);
    }
    // A cursor line taller than the window shows the rows around the cursor (nvim's
    // `curs_columns`); 'smoothscroll' keeps what the scroll commands left.
    pos.skipcol = sc.frame_skipcol(&pos);
    let skip = sc.skipped_rows(pos.skipcol);
    let skipcol = pos.skipcol;
    let leftcol = if win.wrap {
        0
    } else {
        crate::ui::window_view::follow_leftcol(&win, start, end, vcol)
    };
    win.skip = skip;
    win.leftcol = leftcol;
    win.cursor = Some((cursor, vcol));
    (win, top, leftcol, skipcol)
}

impl Session {
    /// Fill each window's `virt_rows`: the `(after_line, rows)` of the image blocks its buffer's
    /// highlighter finds in the ranges its windows show as they now stand, at the painter's block height
    /// (#820, every window since #1003). Each buffer is queried once, over the ranges the paint queries,
    /// so the paint finds them cached. Returns whether any window has a block. A buffer whose language
    /// has no blocks asks nothing.
    fn pane_virt_rows(
        &mut self,
        revision: ruse_core::Revision,
        snapshot: &[u8],
        rects: &[Rect],
        panes: &mut [PaneFrame],
    ) -> bool {
        let ws = &self.ed.ws;
        let focused = ws.focused_buffer();
        let mut any = false;
        let mut done: Vec<DocumentId> = Vec::new();
        for i in 0..ws.window_count().min(panes.len()) {
            let p = ws.pane(i);
            let id = p.view.doc();
            if done.contains(&id) {
                continue;
            }
            done.push(id);
            let Some(h) = self.highlighters.get_mut(&id).filter(|h| h.has_blocks()) else {
                continue;
            };
            let (rev, bytes): (_, &[u8]) = if id == focused {
                (revision, snapshot)
            } else {
                (p.doc.revision(), p.doc.bytes())
            };
            let mut own_idx = line_index::LineIndex::default();
            let idx = if id == focused {
                &self.line_idx
            } else if let Some(ix) = self.pane_idx.get(id, rev) {
                ix
            } else {
                own_idx.refresh_for(id, rev, bytes);
                &own_idx
            };
            let ranges = super::event_loop::visible_ranges(ws, rects, idx, panes, id);
            h.set_image_rows(self.image_rows);
            h.refresh(rev, bytes, &ranges);
            let rows: Vec<(usize, usize)> = h
                .current()
                .1
                .iter()
                .map(|v| (v.after_line, usize::from(v.height)))
                .collect();
            if rows.is_empty() {
                continue;
            }
            any = true;
            for (j, pf) in panes.iter_mut().enumerate().take(ws.window_count()) {
                if ws.pane(j).view.doc() == id {
                    pf.virt_rows.clone_from(&rows);
                }
            }
        }
        any
    }

    /// Bring the focused buffer's highlighter up to date over the ranges its windows show, as the paint
    /// does: its tree is reparsed on a new revision (the tree-aware indent reads it, #1142). For a session
    /// that skips the paint (headless).
    pub(crate) fn refresh_focused_syntax(&mut self, frame: &FrameCtx) {
        let focused = self.ed.ws.focused_buffer();
        let ranges = super::event_loop::visible_ranges(
            &self.ed.ws,
            &frame.rects,
            &self.line_idx,
            &frame.panes,
            focused,
        );
        if let Some(h) = self.highlighters.get_mut(&focused) {
            h.refresh(frame.revision, &frame.snapshot, &ranges);
        }
    }

    /// Panic unless every shown View's folds are well formed over its buffer (in range; a manual set flat,
    /// an indent set nested), every fold-state key names a live View (RFC-0037: the retire pass), and every
    /// manual fold anchor is live in its document — the fold part of the invariant walker (#906). The shown
    /// Views are reconciled each frame; a hidden View's folds are checked against their text once shown.
    pub(crate) fn assert_fold_invariants(&self) {
        let ws = &self.ed.ws;
        for i in 0..ws.window_count() {
            let p = ws.pane(i);
            if let Some(fv) = self.folds.get(&ws.window_view(i)) {
                let lines = crate::app::dispatch::line_count(p.doc.bytes());
                let manual =
                    self.fold_method.get(&p.view.doc()) != Some(&crate::input::FoldMethod::Indent);
                crate::folds::assert_invariants(fv, lines, manual);
            }
        }
        for vid in self.folds.keys().chain(self.fold_anchors.keys()) {
            assert!(
                self.ed.ws.view_is_live(*vid),
                "the folds of retired View {vid:?} were kept"
            );
        }
        for (vid, (id, a)) in &self.fold_anchors {
            if let Some(doc) = self.ed.ws.document(*id) {
                for anchor in a.anchor_ids() {
                    assert!(
                        doc.resolve_anchor(anchor).is_some(),
                        "a fold anchor of View {vid:?} on buffer {id:?} is not live"
                    );
                }
            }
        }
    }

    /// The per-frame work that precedes the render and the key read: snapshot the focused buffer, refresh
    /// the line index, reconcile folds, publish the crash-rescue state, follow a `:s///c` match, and scroll
    /// each pane to its cursor. `cols`×`term_rows` is the terminal size.
    pub(crate) fn pre_frame(&mut self, cols: u16, term_rows: u16) -> FrameCtx {
        self.pre_frame_for(cols, term_rows, true)
    }

    /// [`Self::pre_frame`] for a frame that is painted or not (`paints`): a frame that is not (a macro
    /// replay paints every `REPLAY_PAINT`) does not ask the highlighter for image blocks, so its scroll
    /// counts none (#820); the next painted frame does.
    pub(crate) fn pre_frame_for(&mut self, cols: u16, term_rows: u16, paints: bool) -> FrameCtx {
        // A plain `:terminal` whose shell exited 0 closes before the frame is laid out (#1818).
        #[cfg(unix)]
        self.close_exited_terminals();
        // Terminal-Normal's lines follow the grid; Terminal mode drops them (#1007).
        #[cfg(unix)]
        self.refresh_terminal_lines();
        // Snapshot the FOCUSED buffer once for the frame (line index, folds, highlight parse). `text_arc()`
        // is an Arc refcount bump (not an O(buffer) copy): a committed edit builds a fresh Arc, so this handle
        // keeps pointing at the bytes captured here even after the later `&mut ws` borrows edit the doc.
        let (revision, snapshot) = {
            let f = self.ed.ws.focused();
            (f.doc.revision(), f.doc.text_arc())
        };
        // Refresh the line index (rebuilds only on a revision change) so the per-frame row/viewport
        // lookups below are O(log n), not an O(buffer) newline scan. MVP splits share this one buffer.
        self.line_idx
            .refresh_for(self.ed.ws.focused_buffer(), revision, &snapshot);
        self.refresh_pane_indexes();
        self.reconcile_folds();
        let mut panes = self.pane_frames();
        self.publish_rescue();
        self.follow_confirm();
        let (text_rows, rects, mut wins) = self.scroll_windows(cols, term_rows, &panes);
        // Image blocks push the lines below them down, but the highlighter finds them only within a
        // viewport, which the scroll above just chose (#820). Scroll again counting the blocks found there,
        // once. A language without blocks asks nothing; a Markdown or Org buffer with none in view asks the
        // query the paint makes anyway, for the same range, so the paint's is a cache hit.
        // Every window counts its own buffer's blocks (#1003).
        if paints && self.pane_virt_rows(revision, &snapshot, &rects, &mut panes) {
            wins = self.scroll_windows(cols, term_rows, &panes).2;
        }
        FrameCtx {
            revision,
            snapshot,
            rects,
            wins,
            panes,
            cols,
            text_rows,
            rows: term_rows,
        }
    }

    /// The per-frame work after the render: apply the LSP coordinator's deferred results (opening a buffer
    /// mutates `highlighters`, which the frame's highlight spans borrowed until render ended), then open the
    /// references / code-action pickers it collected.
    pub(crate) fn post_render(&mut self, frame: &FrameCtx) {
        // An LSP edit batch (format, rename, a server's `workspace/applyEdit`) is a risky operation: the
        // typing before it reaches the journal first (RFC-0023 §4, #1202).
        if self.lsp.has_edit_batch() {
            self.sync_journals();
        }
        let recorded = &mut self.ed.recorded;
        self.lsp.apply_pending(
            &mut self.ed.ws,
            &mut self.ed.files,
            &mut self.highlighters,
            &frame.snapshot,
            &mut self.ed.status,
            &mut |ws, ex| run_ex(ex, ws, recorded),
        );
        if let Some(locs) = self.lsp.take_refs() {
            self.overlay = Some(Overlay::Refs(ref_picker::open(locs, self.lsp.cwd())));
        }
        if let Some(actions) = self.lsp.take_actions() {
            self.overlay = Some(Overlay::Actions(action_picker::open(actions)));
        }
    }

    /// Async output (PTY, F-011; LSP diagnostics, F-014) must render without a keypress, so the loop polls
    /// with a timeout while either is live. With neither it keeps the pure blocking read (no spin) — a
    /// terminal ticks fast, an LSP-only session more slowly. A terminal whose last drain stopped on its
    /// budget with output still queued polls with a zero timeout (#1740): the next pass drains again at
    /// once instead of a tick later. That stays fair to input, as every pass still reads a ready key
    /// before the next drain, and a drain is bounded by `term_buffer::DRAIN_BUDGET`.
    pub(crate) fn poll_ms(&self) -> Option<u64> {
        let mut poll_ms: Option<u64> = None;
        #[cfg(unix)]
        if !self.terminals.is_empty() {
            let backlog = self
                .terminals
                .values()
                .any(crate::term_buffer::Terminal::has_backlog);
            poll_ms = Some(if backlog { 0 } else { TERM_TICK_MS });
        }
        if poll_ms.is_none() && self.lsp.has_live_client() {
            poll_ms = Some(LSP_TICK_MS);
        }
        // Wake for a journal sync that falls due while no key arrives (RFC-0023 §4's idle trigger), and
        // for the idle look at the files on disk (§8).
        for ms in [
            self.journal_wake_ms(),
            self.disk_wake_ms(),
            self.auto_save_wake_ms(),
            self.message_wake_ms(),
        ]
        .into_iter()
        .flatten()
        {
            poll_ms = Some(poll_ms.map_or(ms, |p| p.min(ms)));
        }
        poll_ms
    }

    /// How long until the message shown under `'messagesopt'` `wait:` is cleared, for the poll timeout.
    fn message_wake_ms(&self) -> Option<u64> {
        let (_, until) = self.message_until?;
        let left = until.saturating_duration_since(std::time::Instant::now());
        Some((left.as_millis() as u64).max(1))
    }

    /// Clear the message shown under `'messagesopt'` `wait:` once its time is up, unless another has
    /// replaced it (RFC-0027 §5, E27).
    pub(crate) fn expire_message(&mut self) {
        if let Some((serial, until)) = self.message_until {
            if std::time::Instant::now() >= until {
                self.message_until = None;
                if self.ed.status.serial() == serial {
                    self.ed.status.clear();
                }
            }
        }
    }

    /// The status-line flags after the focused buffer's `[+]` (RFC-0023 §8): `[RO]` for a `'readonly'` buffer (nvim's `%r`, #1211), `[{fenc}]` for one not in UTF-8 (RFC-0025 §5), `[journal!]` when the last
    /// write or sync of its modified buffer's journal failed (#938).
    pub(crate) fn status_flags(&self) -> String {
        let mut flags = String::new();
        let id = self.ed.ws.focused_buffer();
        if self.readonly.get(&self.ed.files, id) {
            flags.push_str("[RO]");
        }
        // RFC-0025 §5: the encoding a save writes, when it is not UTF-8 (`[latin1]`, `[utf-16le]`).
        let fmt = crate::app::file_cmds::buffer_format(&self.ed.files, id);
        if !fmt.binary && !fmt.encoding.is_utf8() {
            flags.push_str(&format!("[{}]", fmt.encoding.name()));
        }
        if self.journal_failed.contains(&id) && self.ed.ws.focused().doc.is_modified() {
            flags.push_str("[journal!]");
        }
        if self.disk_changed.contains(&id) {
            flags.push_str("[disk changed]");
        }
        if self.ed.files.get(&id).is_some_and(|bf| bf.large) {
            flags.push_str("[large]");
        }
        if self.config.safe_mode.is_some() {
            flags.push_str("[Config: safe-mode]");
        }
        flags
    }
}

/// F-011: when a terminal is live the event loop polls for a key with this timeout (≈30fps) instead of
/// blocking, so asynchronous PTY output renders within one tick. Only the terminal-active path polls.
#[cfg(unix)]
const TERM_TICK_MS: u64 = 33;

/// F-014: with only a language server live (no terminal), poll more slowly — diagnostics arrive infrequently,
/// so a ~10fps tick keeps them prompt without spinning.
const LSP_TICK_MS: u64 = 100;

#[cfg(all(test, unix))]
mod tests {
    use super::super::{SessionInit, TermInfo};
    use super::*;

    /// #1740: while a terminal's drain leaves output queued, the loop polls with a zero timeout; once it
    /// runs dry, the full tick is back.
    #[test]
    fn a_terminal_backlog_polls_without_waiting_a_tick() {
        let dir = crate::TestDir::new("poll-backlog");
        let mut s = Session::new(SessionInit {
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
        let Ok(mut term) = crate::term_buffer::Terminal::spawn(&["/bin/sh"], 24, 80) else {
            return; // no PTY available (sandbox) — nothing to assert
        };
        term.send(b"yes ruse_backlog | head -n 50000; exit\n");
        let start = std::time::Instant::now();
        // A spent time budget stops each drain after one slice, so any queued flood leaves a backlog.
        let tight = crate::term_buffer::DrainBudget {
            time: std::time::Duration::ZERO,
            ..crate::term_buffer::DRAIN_BUDGET
        };
        while !term.has_backlog() && start.elapsed() < std::time::Duration::from_secs(5) {
            term.drain_within(tight);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(term.has_backlog(), "a flood never outran one drain");
        let id = s.ed.ws.focused_buffer();
        s.terminals.insert(id, term);
        assert_eq!(s.poll_ms(), Some(0));

        // Drain the flood out: the child exits and the backlog ends.
        let term = s.terminals.get_mut(&id).unwrap();
        let start = std::time::Instant::now();
        while (term.is_running() || term.has_backlog())
            && start.elapsed() < std::time::Duration::from_secs(60)
        {
            term.drain();
        }
        assert!(!term.has_backlog());
        assert!(s.poll_ms().is_some_and(|ms| ms > 0 && ms <= TERM_TICK_MS));
    }
}
