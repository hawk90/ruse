//! The frame gather (#2109): what a frame paints, assembled from the session for the renderer
//! ([`crate::ui::render::FrameInput`]): each shown buffer's highlights, blocks and diagnostics
//! (`DocDecor`), each window's folds (`PaneDecor`), the focused buffer's search matches, the overlay and
//! command line, the terminal grids and the image sizes, and the per-window block rows the scroll pass
//! counts (`PaneFrame::virt_rows`).

use crate::app::repaint::Repaint;
use crate::app::session::event_loop::message_room;
use crate::app::session::{
    highlight, line_index, term_buffer, DocumentId, FrameCtx, HashMap, PaneFrame, Rect, Session,
    Workspace,
};

impl Session {
    /// Gather what the frame paints ([`crate::ui::render::FrameInput`]) for a `size` terminal and hand it,
    /// with the message pager, to `paint`: the highlights and diagnostics of each buffer on screen over
    /// the ranges its windows show, the focused buffer's search matches, the overlay and command line, the terminal grids (pulled and resized to their
    /// windows), the language servers' state and the image sizes. The event loop renders it; the headless
    /// session paints it into a cell grid (#905).
    pub(crate) fn with_frame_input<R>(
        &mut self,
        frame: &FrameCtx,
        state: PaintState<'_>,
        size: (u16, u16),
        paint: impl FnOnce(&crate::ui::render::FrameInput<'_>, &mut crate::ui::message::Pager) -> R,
    ) -> R {
        let (revision, snapshot, rects) = (frame.doc.revision(), frame.doc.bytes(), &frame.rects);
        // INV-REPAINT: the ingest comes before every read below, so the frame paints what it took in (a
        // hover's panel was read before it and waited for the next key or timer, #2469). Only the layout
        // (`frame`, built by `pre_frame`) comes first; what the ingest changes of it, the ingest reports.
        self.ingest_pass(&frame.doc, rects);
        // The search matches are found over the focused buffer's visible bytes.
        let visible = visible_byte_range(
            &self.ed.ws,
            rects,
            &self.line_idx,
            snapshot.len(),
            &frame.panes,
        );
        let flags = self.status_flags();
        let focus_hl =
            self.focus_highlights(state.cached_search, revision, snapshot, visible.clone());
        let overlay_rows = self.overlay_rows();
        let (shown, slots) = self.shown_slots(rects.len());
        let plain_spans = self.refresh_doc_highlights(frame, &shown, state.image_rows);
        let search_spans = self.hlsearch_spans(frame, &shown, state.doc_search);
        // Every change made so far is logged before the frame that shows it (RFC-0040 R6).
        self.log_changes();
        self.log_frame();
        // The Native leader (which-key) hint owns the command line while armed (F-013 NAT-2).
        let leader_hint = self.engine.leader_hint();
        let (cmd_line, cmd_caret) =
            cmd_line(self.overlay.as_ref(), &self.engine, leader_hint.as_ref());
        // `term_views` lends each grid to the renderer. On non-unix this is always empty.
        #[cfg(unix)]
        let term_views = term_views(&mut self.terminals, &mut self.ed.status);
        #[cfg(not(unix))]
        let term_views = crate::ui::render::TermViews::new();
        let focus_diags = self.lsp.diagnostics_for(self.ed.ws.focused_buffer());
        // A relative image path names a file beside the document, not under the process cwd (#829): each
        // shown buffer's blocks with their paths resolved against its file's directory, when any needs it.
        let resolved: Vec<Option<Vec<highlight::VirtLine>>> = shown
            .iter()
            .map(|id| {
                let blocks = self.highlighters.get(id)?.current().1;
                let file = self.ed.files.get(id).map(|bf| bf.path.as_path());
                resolve_image_paths(blocks, file)
            })
            .collect();
        // Each shown buffer's spans and blocks (read now: the refresh above needed the highlighters
        // mutably) and diagnostics.
        // The active snippet's tabstops (#2359), painted in every window on its buffer as nvim's extmark
        // highlights are.
        let snippet_hl = self.snippet.as_ref().and_then(|s| {
            let doc = self.ed.ws.document(s.doc())?;
            Some((s.doc(), s.highlights(doc)))
        });
        let docs: Vec<crate::ui::render::DocDecor<'_>> = shown
            .iter()
            .zip(plain_spans.iter().zip(&search_spans))
            .zip(&resolved)
            .map(|((&id, (plain, search_hl)), resolved)| {
                let (spans, virt_lines) = match self.highlighters.get(&id) {
                    Some(h) => h.current(),
                    None => (plain.as_slice(), &[][..]),
                };
                let virt_lines = resolved.as_deref().unwrap_or(virt_lines);
                crate::ui::render::DocDecor {
                    doc: id,
                    spans,
                    virt_lines,
                    diagnostics: self.lsp.diagnostics_for(id),
                    search_hl,
                    snippet_hl: snippet_hl
                        .as_ref()
                        .filter(|(doc, _)| *doc == id)
                        .map_or(&[], |(_, hl)| hl.as_slice()),
                }
            })
            .collect();
        // F-031 3b-2c: each image's format and pixel size, so render can size it to its natural aspect and
        // centre it in every window (#1003), or say on its placeholder what it is or why it shows nothing
        // (#839, #1005). On every terminal; only regular files, read once while unchanged.
        let graphics_on = state.graphics_on;
        let image_info = read_image_info(docs.iter().flat_map(|d| d.virt_lines), state.image_files);
        // The wildmenu and `c_CTRL-D` listing belong to the engine's own `:` line (#613).
        let cmd_menu = if cmd_caret.is_some() {
            crate::ui::render::CmdMenu {
                pum: self.engine.cmdline_wild(),
                listing: self.engine.cmdline_listing(),
            }
        } else {
            crate::ui::render::CmdMenu::default()
        };
        // How the pager lays the message out (RFC-0027 §4.1): from its end for shell output and `g<`, and
        // whether `'more'` pages it.
        self.pager.from_end = self.ed.status.shown_from_end();
        self.pager.nomore = !self.ui_opts.more;
        self.pager.wait = self.ui_opts.message_wait().is_some();
        // Every window paints its own View's folds (RFC-0037 slice 2), indexed once in `pre_frame`.
        let panes: Vec<crate::ui::render::PaneDecor<'_>> = frame
            .panes
            .iter()
            .enumerate()
            .map(|(i, pf)| crate::ui::render::PaneDecor {
                folds: crate::ui::window::folds::for_view(&self.folds, pf.view),
                fold_index: &pf.fold_index,
                doc: slots.get(i).copied().flatten(),
            })
            .collect();
        let input = crate::ui::render::FrameInput {
            ws: &self.ed.ws,
            cmd_line: cmd_line.map(|(pfx, t)| (pfx, t, cmd_caret)),
            cmd_menu: &cmd_menu,
            status: self
                .ed
                .status
                .row_text(message_room(self.ui_opts.cmdheight, size)),
            docs: &docs,
            rects,
            wins: &frame.wins,
            focus_hl: &focus_hl,
            palette_rows: &overlay_rows,
            palette_top: self
                .overlay
                .as_ref()
                .map(crate::ui::overlay::Overlay::kept_top),
            terminals: &term_views,
            diagnostics: focus_diags,
            completion: self.lsp.completion_view(),
            graphics_on,
            image_info: &image_info,
            panes: &panes,
            line_idx: &self.line_idx,
            pane_idx: &self.pane_idx,
            showmode: self.ui_opts.showmode,
            one_shot: one_shot(&self.engine),
            conceal_on: self.ui_opts.conceal,
            flags: &flags,
            status_serial: self.ed.status.serial(),
            question: self.emacs_prompt.is_some() || self.changed_prompt.is_some(),
            cmdheight: self.ui_opts.cmdheight,
            // `t` cuts a file message at its start first; `T` cuts what is left of a message given in
            // place in its middle (nvim's `msg_trunc`, #2579).
            shorten: crate::ui::message::Shorten {
                start: self.ed.files.shortmess.has('t'),
                middle: self.ed.files.shortmess.has('T') && self.ed.status.in_place(),
            },
        };
        paint(&input, &mut self.pager)
    }

    /// Which buffers the frame paints and which slot each window paints from: every buffer on screen
    /// paints its own syntax in every window on it (#1003), each distinct buffer once, in the order its
    /// first window comes. A terminal grid paints itself and gets no slot. Over the first `n_rects`
    /// windows.
    fn shown_slots(&self, n_rects: usize) -> (Vec<DocumentId>, Vec<Option<usize>>) {
        let ws = &self.ed.ws;
        let mut shown: Vec<ruse_core::DocumentId> = Vec::new();
        let mut slots: Vec<Option<usize>> = Vec::with_capacity(ws.window_count());
        for i in 0..ws.window_count().min(n_rects) {
            let p = ws.pane(i);
            let id = p.view.doc();
            #[cfg(unix)]
            if self.terminals.contains_key(&id)
                && (p.view.mode() == ruse_core::Mode::Terminal || p.doc.is_empty())
            {
                slots.push(None);
                continue;
            }
            let k = shown.iter().position(|&d| d == id).unwrap_or_else(|| {
                shown.push(id);
                shown.len() - 1
            });
            slots.push(Some(k));
        }
        (shown, slots)
    }

    /// Each `shown` buffer's hlsearch matches over the bytes its windows show, which every window on it
    /// paints (#2086; nvim v0.12.7 paints `'hlsearch'` in every window): the last search's pattern while
    /// `'hlsearch'` is on, with the focused view's `'ignorecase'` / `'smartcase'` (global options in nvim).
    /// Cached per buffer (`caches`) on its revision, range and pattern; the cache of a buffer no longer
    /// shown is dropped. The focused window paints [`Session::focus_highlights`] instead, which adds the
    /// `:s///c` match and the incsearch pattern being typed.
    fn hlsearch_spans(
        &self,
        frame: &FrameCtx,
        shown: &[DocumentId],
        caches: &mut HashMap<DocumentId, highlight::CachedSearch>,
    ) -> Vec<Vec<(usize, usize)>> {
        caches.retain(|id, _| shown.contains(id));
        let pattern = match (&self.search_hl, self.hlsearch_on) {
            (Some(p), true) => p,
            _ => return vec![Vec::new(); shown.len()],
        };
        let ws = &self.ed.ws;
        let focused_id = ws.focused_buffer();
        let opts = ws.focused().view.search_options();
        shown
            .iter()
            .map(|&id| {
                let Some(pdoc) = (0..ws.window_count())
                    .map(|i| ws.pane(i))
                    .find(|p| p.view.doc() == id)
                    .map(|p| p.doc)
                else {
                    return Vec::new();
                };
                let (rev, bytes): (_, &[u8]) = if id == focused_id {
                    (frame.doc.revision(), frame.doc.bytes())
                } else {
                    (pdoc.revision(), pdoc.bytes())
                };
                let idx = self
                    .pane_idx
                    .or_build((focused_id, &self.line_idx), id, rev, pdoc);
                let ranges = visible_ranges(ws, &frame.rects, &idx, &frame.panes, id);
                let visible = match (ranges.first(), ranges.last()) {
                    (Some(first), Some(last)) => first.start..last.end,
                    _ => return Vec::new(),
                };
                caches
                    .entry(id)
                    .or_default()
                    .spans_in(id, rev, bytes, visible, pattern, opts)
                    .to_vec()
            })
            .collect()
    }

    /// Refresh each `shown` buffer's highlighter over the ranges its windows show, at the painter's
    /// `image_rows` block height, and return the plain spans of each (empty but for a terminal's).
    fn refresh_doc_highlights(
        &mut self,
        frame: &FrameCtx,
        shown: &[DocumentId],
        image_rows: u16,
    ) -> Vec<Vec<highlight::Span>> {
        let (revision, rects) = (frame.doc.revision(), &frame.rects);
        let focused_id = self.ed.ws.focused_buffer();
        let ws = &self.ed.ws;
        // Highlight only the VISIBLE byte ranges of each buffer (F-015 #3): the viewports of the windows
        // showing it, merged where they meet. Its tree is reparsed incrementally on edit (keyed on
        // revision); the viewport-bounded query keeps the per-keystroke cost O(viewport), not O(buffer).
        // A buffer with no highlighter (a scratch buffer) paints plain, but a terminal's lines in
        // Terminal-Normal keep the child's colours (#1007): its visible styled runs, copied out, as the
        // grid lends itself mutably to the render below.
        let mut plain_spans: Vec<Vec<highlight::Span>> = Vec::with_capacity(shown.len());
        for &id in shown {
            let Some(pdoc) = (0..ws.window_count())
                .map(|i| ws.pane(i))
                .find(|p| p.view.doc() == id)
                .map(|p| p.doc)
            else {
                plain_spans.push(Vec::new());
                continue;
            };
            let (rev, text) = if id == focused_id {
                (revision, frame.doc.text_arc())
            } else {
                (pdoc.revision(), pdoc.text_arc())
            };
            let idx = self
                .pane_idx
                .or_build((focused_id, &self.line_idx), id, rev, pdoc);
            let ranges = visible_ranges(ws, rects, &idx, &frame.panes, id);
            if let Some(h) = self.highlighters.get_mut(&id) {
                // F-031 3b-2b: reserve taller image blocks on a graphics-capable terminal.
                h.set_image_rows(image_rows);
                h.refresh(rev, &text, &ranges);
                plain_spans.push(Vec::new());
                continue;
            }
            #[cfg(unix)]
            let term: Vec<highlight::Span> = self
                .terminals
                .get(&id)
                .map(|t| {
                    t.snapshot_spans()
                        .iter()
                        .filter(|sp| ranges.iter().any(|r| sp.end > r.start && sp.start < r.end))
                        .copied()
                        .collect()
                })
                .unwrap_or_default();
            #[cfg(not(unix))]
            let term: Vec<highlight::Span> = Vec::new();
            plain_spans.push(term);
        }
        plain_spans
    }
}

/// The command line the frame shows and the caret the engine's own line places (F-026 line editor):
/// an open picker's prompt (its caret stays at the end of its query), else the Native leader hint with a
/// Space prefix (F-013 NAT-2), else the command-line window's hint, else the engine's `:`/`/` line — none
/// can co-occur.
fn cmd_line<'a>(
    overlay: Option<&'a crate::ui::overlay::Overlay>,
    engine: &'a crate::input::InputEngine,
    leader_hint: Option<&'a String>,
) -> (Option<(&'a str, &'a str)>, Option<usize>) {
    // stays at the end of its query.
    let mut cmd_caret = None;
    let cmd_line: Option<(&str, &str)> = if let Some(o) = overlay {
        Some(o.prompt())
    } else if let Some(h) = leader_hint {
        Some((" ", h.as_str()))
    } else if let Some(kind) = engine.cmdwin() {
        // The command-line window's prompt glyph (`:`/`/`/`?`) with a short hint that `<CR>` runs the line.
        let glyph = match kind {
            '/' => "/",
            '?' => "?",
            _ => ":",
        };
        Some((glyph, "[cmdwin] <CR> run  <Esc> close"))
    } else {
        // The prompt is the prefix glyph, or an `input()` prompt's text (#1019).
        engine
            .cmdline()
            .zip(engine.cmdline_prompt())
            .map(|((_, t, caret), prompt)| {
                cmd_caret = Some(caret);
                (prompt, t)
            })
    };
    (cmd_line, cmd_caret)
}

/// What the frame gathering needs from the painter: its search-match cache, the image block height, the
/// image files it reads formats and sizes from, and whether the terminal shows images.
pub(crate) struct PaintState<'a> {
    pub(crate) cached_search: &'a mut highlight::CachedSearch,
    /// Each shown buffer's hlsearch match cache (#2086).
    pub(crate) doc_search: &'a mut HashMap<DocumentId, highlight::CachedSearch>,
    pub(crate) image_rows: u16,
    pub(crate) image_files: &'a mut crate::ui::image::files::ImageFiles,
    pub(crate) graphics_on: bool,
}

impl Session {
    /// The focused pane's extra reverse-video highlights: a `:s///c` confirm match, else the
    /// incsearch pattern being typed in `/`…`?`, else the last search (hlsearch) — F-009 #1. The
    /// search matches are viewport-cached (CachedSearch), not a per-frame full-buffer regex.
    pub(crate) fn focus_highlights(
        &self,
        cache: &mut highlight::CachedSearch,
        revision: ruse_core::Revision,
        snapshot: &[u8],
        visible: std::ops::Range<usize>,
    ) -> Vec<(usize, usize)> {
        if let Some(c) = &self.confirm {
            c.subs
                .get(c.idx)
                .map(|s| vec![(s.start.0, s.end.0)])
                .unwrap_or_default()
        } else {
            let active = match self.engine.cmdline() {
                // Incsearch: the pattern being typed, only when `incsearch` is on.
                Some(('/', buf, _)) | Some(('?', buf, _))
                    if self.incsearch_on && !buf.is_empty() =>
                {
                    Some(buf.to_string())
                }
                // Hlsearch: the last completed search, only when `hlsearch` is on.
                _ if self.hlsearch_on => self.search_hl.clone(),
                _ => None,
            };
            // The view's `'ignorecase'` / `'smartcase'`, as the search compiles with (#824).
            let opts = self.ed.ws.focused().view.search_options();
            active
                .map(|p| {
                    cache
                        .spans_in(
                            self.ed.ws.focused_buffer(),
                            revision,
                            snapshot,
                            visible.clone(),
                            &p,
                            opts,
                        )
                        .to_vec()
                })
                .unwrap_or_default()
        }
    }

    /// Overlay match rows painted above the status line — at most one picker is open at a time, so all
    /// share the same uniform `rows()` paint slot (F-004 / F-013 NAT-3).
    fn overlay_rows(&self) -> Vec<(String, bool)> {
        if let Some(o) = self.overlay.as_ref() {
            o.rows()
        } else if self.engine.cmdwin().is_some() {
            // The command-line window (`q:`/`q/`/`q?`) lists the history ring in the same overlay slot.
            self.engine.cmdwin_rows()
        } else {
            // F-014: an LSP hover result shares the overlay slot (no picker can be open here).
            self.lsp.hover_overlay().unwrap_or_default()
        }
    }
}

/// The one-shot command in flight, for the bar's `(insert)` / `(terminal)` mode word (#1782).
fn one_shot(engine: &crate::input::InputEngine) -> Option<crate::ui::render::OneShot> {
    if engine.in_terminal_one_shot() {
        Some(crate::ui::render::OneShot::Terminal)
    } else if engine.in_one_shot() {
        Some(crate::ui::render::OneShot::Insert)
    } else {
        None
    }
}

/// F-011: resize each terminal to its window rect (a terminal whose buffer was wiped was reaped by the
/// lifecycle drain, RFC-0040 R3; Drop hangs up the child) so the child reflows.
#[cfg(unix)]
fn resize_terminals(
    terminals: &mut HashMap<DocumentId, term_buffer::Terminal>,
    ws: &Workspace,
    rects: &[Rect],
) {
    // A terminal shown in several windows takes one size per pass, the largest height and the largest
    // width among them, as nvim's `terminal_check_size` does (probed on nvim 0.13.0 in tmux: windows of
    // 5x80 and 16x80 give the child 16x80, and of 5x80, 16x20 and 16x59 still 16x80). Resizing it to each
    // window in turn changed its size twice a pass, sent the child a SIGWINCH each time and, in
    // Terminal-Normal, marked its lines changed every pass (#2469).
    let mut sizes: HashMap<DocumentId, (u16, u16)> = HashMap::new();
    for (i, rect) in rects.iter().enumerate().take(ws.window_count()) {
        let doc = ws.pane(i).view.doc();
        if terminals.contains_key(&doc) {
            let size = sizes.entry(doc).or_insert((1, 1));
            *size = (size.0.max(rect.h), size.1.max(rect.w));
        }
    }
    for (doc, (rows, cols)) in sizes {
        if let Some(t) = terminals.get_mut(&doc) {
            t.resize(rows, cols);
        }
    }
}

/// F-011: lend each terminal's grid (fed this pass by [`ingest_lanes`]) to the renderer. A terminal that
/// dropped keys because its child stopped reading says so on the status line (#1805).
#[cfg(unix)]
fn term_views<'a>(
    terminals: &'a mut HashMap<DocumentId, term_buffer::Terminal>,
    status: &mut crate::app::messages::Status,
) -> crate::ui::render::TermViews<'a> {
    for t in terminals.values_mut() {
        if t.take_dropped_input() {
            status.warn(DROPPED_INPUT);
        }
    }
    terminals.iter().map(|(id, t)| (*id, t.grid())).collect()
}

/// What a pass's ingest hands a language server's lane (RFC-0038 slice 2): the coordinator, its pass, the
/// workspace its replies are judged against (D-080), and the status line. Diagnostics are mapped on the
/// worker pool after the ingest (#2246).
pub(in crate::app::session) struct LspIngest<'a> {
    pub(in crate::app::session) lsp: &'a mut crate::app::lsp_coordinator::LspCoordinator,
    pub(in crate::app::session) ws: &'a Workspace,
    pub(in crate::app::session) pass: &'a mut crate::app::lsp_coordinator::LspPass,
    pub(in crate::app::session) status: &'a mut crate::app::messages::Status,
}

/// One pass's ingest (RFC-0038 slices 1-2): the scheduler visits every ingest lane round-robin, a slice at
/// a time (256 bytes of a terminal's output, one language server message), within one budget shared by all
/// of them (B2, B5). Under the `RUSE_SCHED=tick` kill-switch (and on every non-Unix target) each terminal
/// drains within its own budget and every server's queued messages are taken in at once, as before. `cut`
/// says what else ends the pass's ingest in wake mode (RFC-0038's #2237 amendment); tick mode ignores it.
pub(in crate::app::session) fn ingest_lanes(
    sched: &mut crate::sched::Scheduler,
    #[cfg(unix)] terminals: &mut HashMap<DocumentId, term_buffer::Terminal>,
    mut lsp: Option<LspIngest<'_>>,
    cut: crate::sched::Cut,
) {
    use crate::sched::{LaneKey, Mode, Step};
    match sched.mode() {
        Mode::Wake => {
            let start = std::time::Instant::now();
            sched.ingest_cut(cut, &mut || start.elapsed(), &mut |key| match key {
                #[cfg(unix)]
                LaneKey::Pty(id) => terminals
                    .get_mut(&id)
                    .map_or(Step::Dry, term_buffer::Terminal::feed_slice),
                #[cfg(not(unix))]
                LaneKey::Pty(_) => Step::Dry,
                LaneKey::Lsp(server) => lsp.as_mut().map_or(Step::Dry, |l| {
                    l.lsp.take_one(l.ws, server, l.pass, l.status)
                }),
            });
        }
        Mode::Tick => {
            #[cfg(unix)]
            {
                for t in terminals.values_mut() {
                    t.drain();
                }
                sched.set_backlog(terminals.values().any(term_buffer::Terminal::has_backlog));
            }
            if let Some(l) = lsp {
                l.lsp.take_all(l.ws, l.pass, l.status);
            }
        }
    }
}

/// The notice for keys a terminal dropped (#1805).
#[cfg(unix)]
pub(crate) const DROPPED_INPUT: &str = "terminal input dropped: the program is not reading it";

impl Session {
    /// F-011: resize each terminal to its window rect (so the child reflows). F-014: sync the focused buffer
    /// with its server (the coordinator owns it). Then one pass's ingest (RFC-0038, [`ingest_lanes`]):
    /// pending PTY output into the VT grids and the servers' messages (diagnostics + response dispatch),
    /// within the shared budget, so they paint this frame; deferred edits/refs are applied after render.
    /// Last, the worker pool's results (slice 3), in `seq` order.
    ///
    /// INV-REPAINT: the gather reads everything it paints after this, but the frame's layout comes before
    /// it (`pre_frame`, whose window rects resize the terminals here). What the ingest changes of that
    /// layout's inputs ([`LayoutInputs`]) makes the pass ask for another, after any input already waiting
    /// ([`Repaint::Soon`], which [`Session::post_render`] reports), and that pass lays out again.
    pub(in crate::app::session) fn ingest_pass(
        &mut self,
        doc: &ruse_core::DocumentSnapshot,
        rects: &[Rect],
    ) {
        let before = self.layout_inputs();
        #[cfg(unix)]
        resize_terminals(&mut self.terminals, &self.ed.ws, rects);
        #[cfg(not(unix))]
        let _ = rects;
        let cut = self.take_cut();
        // The stored diagnostics follow the edits made since the last frame (#778).
        self.lsp.follow_diagnostics(&mut self.ed.ws);
        let mut pass = self.lsp.begin_pass(
            &self.ed.ws,
            &self.ed.files,
            doc,
            std::time::Instant::now(),
            &mut self.ed.status,
            &mut self.sched,
        );
        let lsp = LspIngest {
            lsp: &mut self.lsp,
            ws: &self.ed.ws,
            pass: &mut pass,
            status: &mut self.ed.status,
        };
        #[cfg(unix)]
        ingest_lanes(&mut self.sched, &mut self.terminals, Some(lsp), cut);
        #[cfg(not(unix))]
        ingest_lanes(&mut self.sched, Some(lsp), cut);
        self.lsp.end_pass(
            &mut self.ed.ws,
            &self.ed.files,
            doc,
            pass,
            &mut self.ed.status,
            &mut self.sched,
        );
        // After the lanes: the wake flag was cleared before them, so a result queued since wakes the loop
        // again.
        self.apply_pool_results();
        if self.layout_inputs() != before {
            self.ingest_repaint = Repaint::Soon;
        }
    }

    /// What `pre_frame` read before the ingest that the ingest can change ([`LayoutInputs`]).
    fn layout_inputs(&self) -> LayoutInputs {
        let ws = &self.ed.ws;
        let signs = (0..ws.window_count())
            .map(|i| self.lsp.has_signs(ws.pane(i).view.doc()))
            .collect();
        #[cfg(unix)]
        let terminal_lines = {
            let shown = ws.window_buffers();
            let mut lines: Vec<DocumentId> = self
                .terminals
                .iter()
                .filter(|(id, t)| {
                    shown.contains(id)
                        && ws.document(**id).is_some_and(|d| !d.is_empty())
                        && t.changed_since_snapshot()
                })
                .map(|(id, _)| *id)
                .collect();
            lines.sort_unstable();
            lines
        };
        #[cfg(not(unix))]
        let terminal_lines = Vec::new();
        LayoutInputs {
            signs,
            terminal_lines,
        }
    }

    /// The worker pool's results, in `seq` order (RFC-0038 slice 3): a journal's base hash goes to its
    /// writer, a completion read (#2353) and a diagnostics conversion (#2246) to the LSP coordinator.
    pub(in crate::app::session) fn apply_pool_results(&mut self) {
        let done = self.sched.completions();
        let rest =
            crate::app::session::disk_watch::apply_completions(done, &mut self.journal_writers);
        let rest =
            self.lsp
                .apply_completion_jobs(rest, &self.ed.ws, &self.ed.files, &mut self.sched);
        self.lsp
            .apply_diagnostics(rest, &mut self.ed.ws, &mut self.sched);
    }

    /// Fill each window's `virt_rows` and `conceal`: the `(after_line, rows)` of the image blocks its
    /// buffer's highlighter finds in the ranges its windows show as they now stand, at the painter's block
    /// height (#820, every window since #1003), and the ranges it conceals there while conceal is on
    /// (#2087). Each buffer is queried once, over the ranges the paint queries, so the paint finds them
    /// cached. Returns whether any window has a block or a concealed range. A buffer whose language has no
    /// blocks (and so no conceal) asks nothing. The ranges also cover what each window showed from
    /// `before`, its top line before this frame's first scroll pass, which the second pass starts from
    /// again: conceal can make the first pass scroll further than the window needs (#2087).
    pub(in crate::app::session) fn pane_virt_rows(
        &mut self,
        doc: &ruse_core::DocumentSnapshot,
        rects: &[Rect],
        panes: &mut [PaneFrame],
        before: &[usize],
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
            let (rev, text) = if id == focused {
                (doc.revision(), doc.text_arc())
            } else {
                (p.doc.revision(), p.doc.text_arc())
            };
            let idx = self
                .pane_idx
                .or_build((focused, &self.line_idx), id, rev, p.doc);
            let mut ranges = Vec::new();
            push_visible_ranges(&mut ranges, ws, rects, &idx, panes, id, None);
            push_visible_ranges(&mut ranges, ws, rects, &idx, panes, id, Some(before));
            let ranges = merge_ranges(ranges);
            h.set_image_rows(self.image_rows);
            h.refresh(rev, &text, &ranges);
            let (rows, conceal) = row_decor(h, self.ui_opts.conceal);
            if rows.is_empty() && conceal.is_empty() {
                continue;
            }
            any = true;
            for (j, pf) in panes.iter_mut().enumerate().take(ws.window_count()) {
                if ws.pane(j).view.doc() == id {
                    pf.virt_rows.clone_from(&rows);
                    pf.conceal.clone_from(&conceal);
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
        let ranges = visible_ranges(
            &self.ed.ws,
            &frame.rects,
            &self.line_idx,
            &frame.panes,
            focused,
        );
        if let Some(h) = self.highlighters.get_mut(&focused) {
            h.refresh(frame.doc.revision(), &frame.doc.text_arc(), &ranges);
        }
    }
}

/// What a highlighter's last refresh found that changes the rows lines take: the `(after_line, rows)` of
/// its image blocks, and its concealed ranges sorted by start while conceal is on (`conceal_on`, the
/// paint's own rule, [`crate::ui::render::concealed`]).
pub(in crate::app::session) fn row_decor(
    h: &highlight::CachedHighlight,
    conceal_on: bool,
) -> (
    Vec<(usize, usize)>,
    Vec<crate::ui::window::view::ConcealRange>,
) {
    let (spans, virt) = h.current();
    let rows = virt
        .iter()
        .map(|v| (v.after_line, usize::from(v.height)))
        .collect();
    let mut conceal = crate::ui::render::concealed(spans, conceal_on);
    conceal.sort_by_key(|c| c.0);
    (rows, conceal)
}

/// The byte ranges of `doc` its panes show, merged where they overlap or touch and sorted (#1003): what
/// that buffer's syntax highlighting is bounded to, so a per-keystroke query stays O(viewport) and two
/// panes far apart in one file query two viewports, not everything between them. Empty when no pane shows
/// `doc`. `idx` is `doc`'s line index. Each pane's closed folds are one row each (its own View's,
/// RFC-0037 slice 2), so its range reaches past the lines they hide (#820).
pub(in crate::app::session) fn visible_ranges(
    ws: &Workspace,
    rects: &[Rect],
    idx: &line_index::LineIndex,
    panes: &[crate::app::session::PaneFrame],
    doc: ruse_core::DocumentId,
) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    push_visible_ranges(&mut ranges, ws, rects, idx, panes, doc, None);
    merge_ranges(ranges)
}

/// Push the byte range each pane on `doc` shows from its top line, or from `tops[i]` when given.
fn push_visible_ranges(
    ranges: &mut Vec<std::ops::Range<usize>>,
    ws: &Workspace,
    rects: &[Rect],
    idx: &line_index::LineIndex,
    panes: &[crate::app::session::PaneFrame],
    doc: ruse_core::DocumentId,
    tops: Option<&[usize]>,
) {
    for (i, rect) in rects.iter().enumerate().take(ws.window_count()) {
        let p = ws.pane(i);
        if p.view.doc() != doc {
            continue;
        }
        let top = tops.and_then(|t| t.get(i).copied()).unwrap_or(p.view.top());
        // One row per shown line (a wrapped line only shortens what shows), a closed fold one row.
        let rows = rect.h as usize + 1;
        let index = panes
            .get(i)
            .map_or(crate::ui::window::folds::FoldIndex::empty(), |p| {
                &p.fold_index
            });
        let end = if index.any_closed() {
            (0..rows).fold(top, |l, _| index.closed_range(l).map_or(l, |r| r.1) + 1)
        } else {
            top + rows
        };
        ranges.push(idx.nth_line_start(top)..idx.nth_line_start(end));
    }
}

/// `ranges` sorted and merged where they overlap or touch.
fn merge_ranges(mut ranges: Vec<std::ops::Range<usize>>) -> Vec<std::ops::Range<usize>> {
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// The bytes from the first to the last range the panes on the FOCUSED doc show ([`visible_ranges`]),
/// the window the search matches are found in; the whole buffer when no pane shows it.
pub(in crate::app::session) fn visible_byte_range(
    ws: &Workspace,
    rects: &[Rect],
    line_idx: &line_index::LineIndex,
    buf_len: usize,
    panes: &[crate::app::session::PaneFrame],
) -> std::ops::Range<usize> {
    let ranges = visible_ranges(ws, rects, line_idx, panes, ws.focused_buffer());
    match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) => first.start..last.end,
        _ => 0..buf_len,
    }
}

/// `blocks` with each relative image path joined to the directory of `file`, the document's file (#829), or
/// `None` when nothing changes: no block has a relative path, or the buffer has no file or its file sits in
/// the working directory. The file's own path is relative to the working directory or absolute (`:cd`
/// rewrites it, #610), so the joined path is too. An absolute path stays as written.
fn resolve_image_paths(
    blocks: &[highlight::VirtLine],
    file: Option<&std::path::Path>,
) -> Option<Vec<highlight::VirtLine>> {
    let dir = file?.parent().filter(|d| !d.as_os_str().is_empty())?;
    let relative = |p: &str| !std::path::Path::new(p).is_absolute();
    if !blocks
        .iter()
        .any(|b| b.path.as_deref().is_some_and(relative))
    {
        return None;
    }
    Some(
        blocks
            .iter()
            .map(|b| match b.path.as_deref() {
                Some(p) if relative(p) => highlight::VirtLine {
                    path: Some(dir.join(p).to_string_lossy().into_owned()),
                    written: Some(p.to_string()),
                    ..b.clone()
                },
                _ => b.clone(),
            })
            .collect(),
    )
}

/// Each image block's file read: its format and header pixel size, so the renderer can size it to its
/// natural aspect, and the file's version, which names it to the terminal (#838); or why it is no image
/// (#839). `files` reads each path once while it is unchanged (#1920).
fn read_image_info<'a>(
    virt_lines: impl IntoIterator<Item = &'a highlight::VirtLine>,
    files: &mut crate::ui::image::files::ImageFiles,
) -> HashMap<String, crate::ui::image::files::ImageProbe> {
    virt_lines
        .into_iter()
        .filter_map(|v| {
            let p = v.path.as_ref()?;
            Some((p.clone(), files.probe(p)))
        })
        .collect()
}

#[cfg(test)]
mod image_path_tests {
    use super::*;
    use std::path::Path;

    fn block(path: Option<&str>) -> highlight::VirtLine {
        highlight::VirtLine {
            after_line: 0,
            height: 2,
            label: "alt".into(),
            path: path.map(str::to_string),
            written: None,
        }
    }

    fn resolved(file: Option<&str>, path: &str) -> Option<String> {
        resolve_image_paths(&[block(Some(path))], file.map(Path::new))
            .map(|v| v[0].path.clone().unwrap())
    }

    /// #829: a relative image path is joined to the document's directory; an absolute one, a document in
    /// the working directory and a buffer with no file keep the path as written.
    #[test]
    fn image_paths_resolve_against_the_documents_directory() {
        assert_eq!(
            resolved(Some("sub/i.md"), "x.png").as_deref(),
            Some("sub/x.png")
        );
        assert_eq!(
            resolved(Some("sub/i.md"), "./img/x.png").as_deref(),
            Some("sub/./img/x.png")
        );
        assert_eq!(
            resolved(Some("sub/i.md"), "../x.png").as_deref(),
            Some("sub/../x.png")
        );
        assert_eq!(
            resolved(Some("/doc/i.md"), "x.png").as_deref(),
            Some("/doc/x.png")
        );
        assert_eq!(
            resolved(Some("sub/i.md"), "/abs/x.png"),
            None,
            "absolute stays"
        );
        assert_eq!(
            resolved(Some("i.md"), "x.png"),
            None,
            "the document is in the cwd"
        );
        assert_eq!(resolved(None, "x.png"), None, "no file: the cwd");
        // A block without a path is kept as it is next to one that resolves.
        let out = resolve_image_paths(
            &[block(None), block(Some("x.png"))],
            Some(Path::new("d/i.md")),
        )
        .unwrap();
        assert_eq!(out[0], block(None));
        assert_eq!(out[1].path.as_deref(), Some("d/x.png"));
        // The path as written is kept for the placeholder's label (#2121).
        assert_eq!(out[1].written.as_deref(), Some("x.png"));
        assert_eq!(out[0].written, None);
    }
}

#[cfg(test)]
mod visible_range_tests {
    use super::*;

    /// #820: a closed fold is one row, so the highlighted range reaches past the lines it hides; without
    /// folds it is the window's rows from the top.
    #[test]
    fn the_visible_range_reaches_past_a_closed_fold() {
        let text: String = (0..40).map(|i| format!("l{i:02}\n")).collect();
        let ws = Workspace::new(text.as_str());
        let idx = line_index::LineIndex::of(ws.focused().doc);
        let rects = [Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 5,
        }];
        let line = |l: usize| idx.nth_line_start(l);
        let pane = |folds: &[crate::ui::window::folds::Fold]| crate::app::session::PaneFrame {
            view: ws.focused_view(),
            fold_index: crate::ui::window::folds::FoldIndex::new(folds),
            virt_rows: Vec::new(),
            conceal: Vec::new(),
        };
        let open = visible_byte_range(&ws, &rects, &idx, text.len(), &[pane(&[])]);
        assert_eq!(open, 0..line(6), "five rows and one more line");
        // Lines 1-20 closed: rows show 0, the fold, 21, 22, 23, then one more line (24).
        let fold = crate::ui::window::folds::Fold {
            start: 1,
            end: 20,
            closed: true,
            level: 1,
        };
        let folded = visible_byte_range(&ws, &rects, &idx, text.len(), &[pane(&[fold])]);
        assert_eq!(folded, 0..line(25));
    }
}

/// INV-REPAINT: every input of a frame's layout (`pre_frame`) that the gather's ingest, which runs after
/// it, can change. The ingest compares them before and after ([`Session::ingest_pass`]) and asks for another
/// pass when they differ, so the frame is laid out again before the loop blocks. An input the ingest comes
/// to change joins here; nothing else checks that it does.
#[derive(Debug, PartialEq, Eq)]
struct LayoutInputs {
    /// Each window's sign column: diagnostics arrive with the ingest's pool results (#2469).
    signs: Vec<bool>,
    /// The shown terminals in Terminal-Normal (lines in their document) whose grid changed since those
    /// lines were taken: output or a resize in the ingest, which `refresh_terminal_lines` takes in before
    /// the next layout (#2469). A resize to the size a terminal has is a no-op
    /// ([`term_buffer::Terminal::resize`]), and [`resize_terminals`] gives each terminal one size per
    /// pass, so the ingest cannot mark it changed on every pass by itself.
    ///
    /// Not here: a `:terminal` that closes when its shell exits 0 (`close_exited_terminals`, #1818). Its
    /// reader's end of output wakes the loop, whose next pass closes it.
    terminal_lines: Vec<DocumentId>,
}
