//! The passes `Session::pre_frame` runs before each render (#1355): fold reconcile, the crash-rescue
//! journals, the `:s///c` follow and the per-window scroll. Each borrows the `Session` fields it uses.
//! The frame entry points themselves live here too (#1496): [`Session::pre_frame`],
//! [`Session::post_render`], the poll timeout, the status-line flags and the fold invariant check.

// INV-REPAINT (RFC-0049 slice 2): a post-paint step's `Repaint` is matched or passed on, never dropped.
#![deny(clippy::let_underscore_must_use)]
pub(super) mod gather;

use super::{
    action_picker, confirm_prompt, journal_outcome, line_index, persist, recover, ref_picker,
    run_ex, scrolloff_for, viewport, window_rects, DocumentId, Editing, FrameCtx, Mode, Overlay,
    PaneFrame, PaneLines, PaneText, Rect, ScrollValid, Session, WinView,
};
use crate::app::repaint::Repaint;
use std::time::Duration;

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
                pane_idx.refresh(p.doc);
            }
        }
        pane_idx.retain(|d| {
            d != focus_buf && (0..ws.window_count()).any(|i| ws.pane(i).view.doc() == d)
        });
    }

    /// Fold reconcile (per frame), for every View a window shows (RFC-0037: folds are per View, and every
    /// pane paints and scrolls with its own): (0) give the focused View, when it shows its buffer for the
    /// first time, a copy of another window's on it (a retired View's folds left with the lifecycle drain,
    /// RFC-0040 R3); (a) carry each shown View's manual folds through the edits since it was last
    /// reconciled by their line anchors (#819), edits made through any window included, or recompute its
    /// indent folds when its buffer changed; (b) in Insert and Replace mode open the folds holding the focused cursor line, as nvim does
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
            fold_rev,
            fold_counts,
            ..
        } = self;
        let mut vf = super::view_folds::ViewFolds {
            folds,
            anchors: fold_anchors,
            rev: fold_rev,
        };
        let focused = ws.focused_view();
        vf.adopt(ws, focused);
        let focus_buf = ws.focused_buffer();
        for i in 0..ws.window_count() {
            let vid = ws.window_view(i);
            let (buf, revision, tabs, sw, method, fdl) = {
                let p = ws.pane(i);
                let o = p.view.window_options();
                (
                    p.view.doc(),
                    p.doc.revision(),
                    p.view.tabs(),
                    p.view.shift_width(),
                    crate::ui::window::folds::method(o),
                    crate::ui::window::folds::close_level(o),
                )
            };
            // The buffer's line index at its current revision: refreshed for the focused buffer and, by
            // `refresh_pane_indexes`, for the others.
            let Some(idx) = pane_idx.known((focus_buf, &*line_idx), buf, revision) else {
                continue;
            };
            if method == crate::input::FoldMethod::Indent {
                // Indent folds are DERIVED: recompute from indentation whenever the buffer content changed
                // (revision bump), and apply the View's own foldlevel/foldenable rule to the folds the edit
                // made. A fold that continues one from before keeps its open/closed state (#2081, nvim's
                // fold structures follow the edit): the old set follows the edit by its line anchors
                // first. Right after `:set fdm=indent` (no derived set yet) every fold takes the level.
                // The key names every input of the computation (RFC-0039 R3): an option change
                // recomputes without an edit, as nvim does (#2159).
                let key = crate::ui::window::folds::IndentKey {
                    doc: buf,
                    rev: revision,
                    tabs,
                    sw,
                };
                if fold_rev.get(&vid) == Some(&key) {
                    fold_counts.hit();
                } else {
                    let Some(doc) = ws.document(buf) else {
                        continue;
                    };
                    fold_counts.miss();
                    fold_counts.rebuild();
                    let mut computed =
                        crate::ui::window::folds::compute_indent_folds(doc.bytes(), tabs, sw);
                    crate::ui::window::folds::apply_foldlevel(&mut computed, fdl);
                    let derived = fold_rev.get(&vid).is_some_and(|k| k.doc == buf);
                    if let (true, Some(old), Some((_, a))) =
                        (derived, folds.get_mut(&vid), fold_anchors.get(&vid))
                    {
                        a.follow(doc, old, |o| idx.line_of(o));
                        crate::ui::window::folds::carry_closed(old, &mut computed);
                    }
                    folds.insert(vid, computed);
                    fold_rev.insert(vid, key);
                }
                // Anchor the derived set at this revision, so the next edit can carry its state.
                if let Some(fv) = folds.get(&vid) {
                    let (_, a) = fold_anchors
                        .entry(vid)
                        .or_insert_with(|| (buf, Default::default()));
                    if !a.current(revision, fv) {
                        if let Some(mut doc) = ws.document_mut(buf) {
                            a.anchor(&mut doc, fv, |l| idx.nth_line_start(l));
                        }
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
                    if let Some(mut doc) = ws.document_mut(buf) {
                        a.anchor(&mut doc, fv, |l| idx.nth_line_start(l));
                    }
                }
            }
        }
        if matches!(
            ws.focused().view.mode(),
            Mode::Insert | Mode::Replace | Mode::VirtualReplace
        ) {
            if let Some(fv) = folds.get_mut(&focused) {
                crate::ui::window::folds::open_at(
                    fv,
                    line_idx.line_of(ws.focused().view.cursor().0),
                );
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
                    fold_index: crate::ui::window::folds::FoldIndex::new(
                        crate::ui::window::folds::for_view(&self.folds, view),
                    ),
                    virt_rows: Vec::new(),
                    conceal: Vec::new(),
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
            sched,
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
                let Some(mut doc) = ws.document_mut(*id) else {
                    continue;
                };
                // Only a `Normal` buffer is journaled: a terminal's lines are no edit (INV-BUFFER-KIND).
                if doc.kind() != ruse_core::BufferKind::Normal {
                    continue;
                }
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
                w.absorb(&mut doc, bf.fmt, now);
                // A large clean text's base hash runs on the worker pool (RFC-0038 slice 3).
                w.submit_hash(sched, &doc);
                if w.due_every(now, files.write.updatecount) {
                    let r = w.flush(&doc);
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
            // A buffer that lost its file (`:0file`) lets its changes go with its journal; a wiped one's
            // went with the lifecycle drain (RFC-0040 R3).
            journal_writers.retain(|id, w| {
                let keep = files.contains_key(id);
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
            tiling,
            ..
        } = self;
        let text_rows =
            crate::ui::layout::BottomLayout::new(term_rows, ui_opts.cmdheight).text_rows;
        let rects = window_rects(
            cols,
            text_rows,
            ws.window_count(),
            ws.split_dir(),
            ws.layout_serial(),
            tiling,
        );
        let focus_buf = ws.focused_buffer();
        let mut wins = Vec::with_capacity(rects.len());
        for (i, rect) in rects.iter().enumerate() {
            // Each window scrolls over its own View's folds (RFC-0037 slice 2).
            let pane = &panes[i];
            let pane_folds = crate::ui::window::folds::for_view(folds, pane.view);
            let (win, top, leftcol, skipcol) = place_window(
                ws.pane(i),
                Window {
                    index: i,
                    rect,
                    // Each window's sign column from its own buffer's diagnostics (#1003).
                    signs: lsp.has_signs(ws.pane(i).view.doc()),
                    folds: pane_folds,
                    fold_index: &pane.fold_index,
                    virt: &pane.virt_rows,
                    conceal: &pane.conceal,
                    focused: i == ws.focus(),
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
    folds: &'a [crate::ui::window::folds::Fold],
    /// The index of `folds`' closed folds, built once for the frame.
    fold_index: &'a crate::ui::window::folds::FoldIndex,
    /// `(after_line, rows)` of the image blocks the window shows.
    virt: &'a [(usize, usize)],
    /// The concealed ranges it shows, sorted by start (#2087).
    conceal: &'a [(usize, usize, Option<&'static str>)],
    /// The focused window reveals its cursor line's concealed markup.
    focused: bool,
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
    let idx = pane_idx
        .known((focus_buf, line_idx), p.view.doc(), p.doc.revision())
        .unwrap_or(line_idx);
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
        conceal: w.conceal,
        reveal: w.focused.then_some(cline),
        height,
    };
    let so = scrolloff_for(p.view, w.global_so);
    // The cursor's line laid out up to the cursor (a huge line costs no more), once: the
    // scroll rules below read the same column.
    let line_byte = cursor - text.start(cline);
    let (start, end, vcol) = crate::ui::window::view::cursor_place(
        &win,
        text,
        cline,
        line_byte,
        win.tab_end(p.view.mode()),
    );
    let sc = crate::ui::window::scroll::Scroll {
        lines: &lines,
        height,
        so,
        sms: win.smoothscroll,
        tab_end: win.tab_end(p.view.mode()),
        memo: std::cell::Cell::new(Some((cline, line_byte, vcol))),
    };
    // The top line's skipped columns (#615): the cursor moved into them shows them again,
    // and a new top line starts unskipped.
    let mut pos = crate::ui::window::scroll::ViewPos {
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
    let skipped = crate::ui::window::scroll::TopSkipped {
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
    let sms = (win.smoothscroll && win.wrap).then_some(win.widths());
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
        crate::ui::window::view::follow_leftcol(&win, start, end, vcol)
    };
    win.skip = skip;
    win.leftcol = leftcol;
    win.cursor = Some((cursor, vcol));
    (win, top, leftcol, skipcol)
}

impl Session {
    /// Panic unless every shown View's folds are well formed over its buffer (in range; a manual set flat,
    /// an indent set nested), every fold-state key names a live View (the lifecycle drain, RFC-0040 R3), and every
    /// manual fold anchor is live in its document — the fold part of the invariant walker (#906). The shown
    /// Views are reconciled each frame; a hidden View's folds are checked against their text once shown.
    pub(crate) fn assert_fold_invariants(&self) {
        let ws = &self.ed.ws;
        for i in 0..ws.window_count() {
            let p = ws.pane(i);
            if let Some(fv) = self.folds.get(&ws.window_view(i)) {
                let lines = crate::app::dispatch::line_count(p.doc.bytes());
                let manual = crate::ui::window::folds::method(p.view.window_options())
                    != crate::input::FoldMethod::Indent;
                crate::ui::window::folds::assert_invariants(fv, lines, manual);
            }
        }
        for vid in self.folds.keys().chain(self.fold_anchors.keys()) {
            assert!(
                self.ed.ws.view_is_live(*vid),
                "the folds of retired View {vid:?} were kept"
            );
        }
        let mut held: std::collections::HashMap<DocumentId, usize> = Default::default();
        for (vid, (id, a)) in &self.fold_anchors {
            if let Some(doc) = self.ed.ws.document(*id) {
                for anchor in a.anchor_ids() {
                    assert!(
                        doc.resolve_anchor(anchor).is_some(),
                        "a fold anchor of View {vid:?} on buffer {id:?} is not live"
                    );
                    *held.entry(*id).or_default() += 1;
                }
            }
        }
        // The leak check (RFC-0040 R5): each buffer's fold namespace holds exactly the anchors the Views'
        // folds hold, and no `:g` anchor outlives its `:g`.
        for id in self.ed.ws.buffers().into_iter().map(|b| b.id) {
            let doc = self.ed.ws.document(id).expect("a listed buffer is live");
            assert_eq!(
                doc.anchor_count_in(crate::ui::window::anchor_ns::FOLDS),
                held.get(&id).copied().unwrap_or(0),
                "buffer {id:?} holds fold anchors no View's folds hold"
            );
            assert_eq!(
                doc.anchor_count_in(crate::ui::window::anchor_ns::SNIPPET),
                self.snippet
                    .as_ref()
                    .filter(|s| s.doc() == id)
                    .map_or(0, |s| s.anchor_count()),
                "buffer {id:?} holds snippet anchors no active snippet holds"
            );
            if !self.global_busy {
                assert_eq!(
                    doc.anchor_count_in(crate::ui::window::anchor_ns::GLOBAL),
                    0,
                    "buffer {id:?} holds `:g` anchors after its `:g`"
                );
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
        // The cause chain (RFC-0040 R6): the changes of the inputs before this pass are logged, then the
        // pass is an input of its own: what the lanes bring (PTY output, a server's messages and the edits
        // they defer to `post_render`) and the frame's own upkeep, logged only once it changes something.
        self.log_changes();
        self.begin_pass();
        // A plain `:terminal` whose shell exited 0 closes before the frame is laid out (#1818).
        #[cfg(unix)]
        self.close_exited_terminals();
        // Terminal-Normal's lines follow the grid; Terminal mode drops them (#1007).
        #[cfg(unix)]
        self.refresh_terminal_lines();
        // Every buffer wiped, View retired and Document replaced since the last pass leaves the session's
        // maps here, once (RFC-0040 R3).
        self.drain_lifecycle();
        #[cfg(debug_assertions)]
        self.assert_no_retired_ids();
        // Snapshot the FOCUSED buffer once for the frame (line index, folds, highlight parse): a few Arc
        // refcount bumps (not an O(buffer) copy); a committed edit builds a fresh text Arc, so the snapshot
        // keeps reading the bytes captured here even after the later `&mut ws` borrows edit the doc (D-080).
        let doc = self.ed.ws.focused().doc.snapshot();
        // Refresh the line index (a new core snapshot only on a revision change, its line starts carried
        // through the edit, D-080) so the per-frame row/viewport lookups below are O(log n).
        self.line_idx.refresh(self.ed.ws.focused().doc);
        self.refresh_pane_indexes();
        self.reconcile_folds();
        let mut panes = self.pane_frames();
        self.publish_rescue();
        self.follow_confirm();
        // Where each window stood before this frame scrolled it, for the second pass below.
        let before: Vec<(usize, usize, usize)> = (0..self.ed.ws.window_count())
            .map(|i| {
                let v = self.ed.ws.pane(i).view;
                (v.top(), v.leftcol(), v.skipcol())
            })
            .collect();
        let (text_rows, rects, mut wins) = self.scroll_windows(cols, term_rows, &panes);
        // Image blocks push the lines below them down, and conceal pulls a wrapped line's rows up (#2087),
        // but the highlighter finds them only within a viewport, which the scroll above just chose (#820).
        // Scroll again counting the blocks and the conceal found there, once. A language without blocks
        // asks nothing; a Markdown or Org buffer with none in view asks the query the paint makes anyway,
        // for the same range, so the paint's is a cache hit.
        // Every window counts its own buffer's blocks (#1003).
        let tops: Vec<usize> = before.iter().map(|b| b.0).collect();
        if paints && self.pane_virt_rows(&doc, &rects, &mut panes, &tops) {
            // From where the windows stood: the first pass may have scrolled one too far (#2087).
            for (i, &(top, leftcol, skipcol)) in before.iter().enumerate() {
                self.ed.ws.set_top(i, top);
                self.ed.ws.set_leftcol(i, leftcol);
                self.ed.ws.set_skipcol(i, skipcol);
            }
            wins = self.scroll_windows(cols, term_rows, &panes).2;
        }
        FrameCtx {
            doc,
            rects,
            wins,
            panes,
            cols,
            text_rows,
            rows: term_rows,
        }
    }

    /// The per-frame work after the render: report a layout the gather's ingest left behind, apply the LSP
    /// coordinator's deferred results (opening a buffer
    /// mutates `highlighters`, which the frame's highlight spans borrowed until render ended), finish an
    /// accept held for its item's resolve (#1018), then open the references / code-action pickers it
    /// collected. INV-REPAINT: each step says whether it changed the screen after the paint, and
    /// [`Repaint::Now`] from any makes the loop run a fresh pass before a key (#2446): nothing else would
    /// paint it until the next key or timer.
    pub(crate) fn post_render(&mut self, frame: &FrameCtx) -> Repaint {
        let ingested = self.take_ingest_repaint();
        let applied = self.apply_deferred(frame);
        let accepted = self.finish_held_accept();
        let picked = self.open_lsp_pickers();
        ingested.or(applied).or(accepted).or(picked)
    }

    /// Whether the last gather's ingest left the painted layout behind ([`Session::ingest_pass`]); it is
    /// reported once.
    fn take_ingest_repaint(&mut self) -> Repaint {
        std::mem::replace(&mut self.ingest_repaint, Repaint::Settled)
    }

    /// The deferred LSP results: a goto jump, format edits, a rename, a server's `workspace/applyEdit`.
    fn apply_deferred(&mut self, frame: &FrameCtx) -> Repaint {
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
            &mut self.readonly,
            frame.doc.bytes(),
            &mut self.ed.status,
            &mut |ws, ex| run_ex(ex, ws, recorded),
        )
    }

    /// An accept that waited for its item's resolve goes ahead once it came, or its wait ran out (#1018).
    fn finish_held_accept(&mut self) -> Repaint {
        let recorded = &mut self.ed.recorded;
        let now = std::time::Instant::now();
        let warns = crate::app::lsp_coordinator::Warns {
            files: &self.ed.files,
            read_only: &mut self.readonly,
        };
        let accepted = self.lsp.finish_held_accept(
            now,
            false,
            &mut self.ed.ws,
            warns,
            &mut self.ed.status,
            &mut |ws, ex| run_ex(ex, ws, recorded),
        );
        if accepted {
            if let Some(snippet) = self.lsp.take_accepted_snippet() {
                self.start_snippet(snippet);
            }
        }
        Repaint::when(accepted)
    }

    /// The references and code-action lists a reply brought, each opened as its picker.
    fn open_lsp_pickers(&mut self) -> Repaint {
        let mut repaint = Repaint::Settled;
        if let Some(locs) = self.lsp.take_refs() {
            // A row's source line comes from the buffer holding its file, when one is open (#1019): only
            // the lines asked for are taken from its bytes, which are not copied.
            let (ws, files) = (&self.ed.ws, &self.ed.files);
            let buffer_lines = |path: &std::path::Path, lines: &[u32]| {
                crate::app::dispatch::buffer_for_path(files, path)
                    .and_then(|id| ws.document(id))
                    .map(|doc| ref_picker::pick_lines(doc.bytes(), lines))
            };
            self.overlay = Some(Overlay::Refs(ref_picker::open(
                locs,
                self.lsp.cwd(),
                buffer_lines,
            )));
            repaint = Repaint::Now;
        }
        if let Some(actions) = self.lsp.take_actions() {
            self.overlay = Some(Overlay::Actions(action_picker::open(actions)));
            repaint = Repaint::Now;
        }
        repaint
    }

    /// How long the loop may wait for a key, in ms (`None`: block). Async output must render without a
    /// keypress: a terminal's PTY reader and a language server's reader wake the loop when they queue
    /// output (RFC-0038, Unix), so their lanes add a zero wait only while the last pass's shared budget left
    /// output queued, and nothing otherwise (the `RUSE_SCHED=tick` kill-switch and non-Unix targets poll
    /// every `sched::TICK` with a terminal, `sched::LSP_TICK` with only a language server). The timers: a
    /// journal sync that falls due while no key arrives (RFC-0023 §4's idle trigger), the idle look at the
    /// files on disk (§8), `'autowriteall'`'s idle save, the `'messagesopt'` `wait:` expiry, the exit
    /// grace of a language server whose stdout is still open (#2213), a pending LSP request's deadline
    /// (#2010), the look for the exit of a language server whose stdout reached EOF while its exit is
    /// unseen, so a crash is reported with no key typed: 20 ms first, then backing off, for up to 2 s after
    /// that EOF, once per server (#773), and a held partial escape sequence's deadline (RFC-0030 R3).
    pub(crate) fn poll_ms(&self) -> Option<u64> {
        let timers = [
            self.journal_wake_ms(),
            self.disk_wake_ms(),
            self.auto_save_wake_ms(),
            self.message_wake_ms(),
            self.lsp.wake_ms(std::time::Instant::now()),
            escape_wake_ms(),
        ];
        self.sched
            .wait_hint(timers.into_iter().flatten().map(Duration::from_millis))
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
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

#[cfg(all(test, unix))]
mod tests {
    use super::super::{SessionInit, TermInfo};
    use super::*;

    /// #1740, RFC-0038: while a pass's shared budget leaves a terminal's output queued, the loop polls with
    /// a zero timeout; once the lane runs dry it blocks (no tick: the PTY reader wakes it).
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
            trusted: None,
            rescue: false,
        });
        s.sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let pump = s.sched.pump();
        let Ok(mut term) =
            crate::vterm::buffer::Terminal::spawn(&["/bin/sh"], 24, 80, pump.clone())
        else {
            return; // no PTY available (sandbox) — nothing to assert
        };
        term.send(b"yes ruse_backlog | head -n 50000; exit\n");
        let id = s.ed.ws.focused_buffer();
        s.terminals.insert(id, term);
        s.sched.register_pty(id, &pump);
        assert_eq!(s.poll_ms(), None, "an idle lane adds no wait");

        // A spent budget stops each pass after one slice, so any queued flood leaves a backlog.
        s.sched.set_budget(Duration::ZERO);
        let start = std::time::Instant::now();
        // A hang guard: the backlog must build; only "never" fails (#2297).
        while s.poll_ms() != Some(0) && start.elapsed() < Duration::from_secs(60) {
            crate::app::session::frame::gather::ingest_lanes(
                &mut s.sched,
                &mut s.terminals,
                None,
                crate::sched::Cut::default(),
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(s.poll_ms(), Some(0), "a flood never outran one pass");

        // Drain the flood out: the child exits and the backlog ends.
        s.sched.set_budget(crate::sched::BUDGET);
        let start = std::time::Instant::now();
        while (s.terminals[&id].is_running() || s.poll_ms() == Some(0))
            && start.elapsed() < Duration::from_secs(60)
        {
            crate::app::session::frame::gather::ingest_lanes(
                &mut s.sched,
                &mut s.terminals,
                None,
                crate::sched::Cut::default(),
            );
        }
        assert_ne!(s.poll_ms(), Some(0));
        assert_eq!(s.sched.wait_hint([]), None, "a dry lane blocks: no tick");
    }

    /// RFC-0038 (D-079): wiping a terminal's buffer trips its lanes' token in the lifecycle drain, so its
    /// reader stops waking the loop, and its lanes leave the inventory with the terminal.
    #[test]
    fn a_terminal_buffer_wipe_trips_its_lanes() {
        let dir = crate::TestDir::new("lane-wipe");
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
        let pump = s.sched.pump();
        let Ok(term) = crate::vterm::buffer::Terminal::spawn(&["/bin/sh"], 24, 80, pump.clone())
        else {
            return; // no PTY available (sandbox) — nothing to assert
        };
        let id = s.ed.ws.add_buffer(Vec::new(), Some("term".into()));
        s.terminals.insert(id, term);
        s.sched.register_pty(id, &pump);
        assert_eq!(s.sched.lanes().len(), 2);
        s.ed.ws.remove_buffer(id);
        s.drain_lifecycle();
        s.assert_no_retired_ids();
        assert!(pump.cancelled(), "the wipe tripped the lane token");
        assert!(s.sched.lanes().is_empty());
        assert!(!s.terminals.contains_key(&id));
    }
}

fn escape_wake_ms() -> Option<u64> {
    crate::platform::terminal::events::escape_wake()
        .map(|left| u64::try_from(left.as_micros().div_ceil(1000)).unwrap_or(u64::MAX))
}
