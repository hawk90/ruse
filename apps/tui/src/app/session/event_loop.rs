//! The event loop `run` drives (#1355): the start-up (journal offer, recovery prompt, config, the
//! session), one frame per pass (pre-frame, paint, post-render) and the key read.

use super::{
    ct_terminal, event, graphics, highlight, io, line_index, persist, render, term_buffer,
    DocumentId, Event, FrameCtx, HashMap, HashSet, KeyEvent, KeyEventKind, PathBuf, Rect, Session,
    SessionInit, TermGuard, TermInfo, Workspace,
};
use crate::ui::render::Shown;

/// `read_only_mode` is `ruse -R` (#1211).
pub(crate) fn run(
    path: Option<PathBuf>,
    raw: Vec<u8>,
    read_only_mode: bool,
    safe_mode: bool,
    binary: bool,
) -> io::Result<()> {
    let (fmt, disk, offer) = open_offer(path.as_deref(), &raw, binary, safe_mode);
    let guard = TermGuard::enter()?;
    let mut out = io::stdout();
    // Create crossterm's event source now, so its SIGWINCH registration exists before a fatal signal can
    // arrive: the signal handler wakes a blocked read through it (#857). Installed before the recovery
    // prompt, so a signal there also unwinds through the guard (#897).
    let _ = event::poll(std::time::Duration::ZERO);
    crate::signals::install();

    let Some(Opening {
        recovered,
        read_only,
        status,
        fmt,
    }) = ask_recovery(&mut out, offer, path.as_deref(), &disk, fmt)?
    else {
        // The journal stays for the next start.
        return Ok(());
    };
    let initial = disk;

    let Startup {
        cwd,
        config,
        config_paths,
        boot_record,
        mut boot_armed,
        status,
        profile,
        trusted,
    } = load_startup(safe_mode, status);
    let mut s = Session::new(SessionInit {
        path,
        fmt,
        initial,
        status,
        profile,
        term: TermInfo {
            sgr_mouse: guard.sgr_mouse(),
            sync_output: guard.sync_output(),
            bracketed_paste: guard.bracketed_paste(),
            focus_events: guard.focus_events(),
        },
        cwd,
        trusted,
        rescue: true,
    });
    // What the start buffer's file held as ruse read it, for `[disk changed]` (RFC-0023 §8).
    if let Some(p) =
        s.ed.files
            .get(&s.ed.ws.focused_buffer())
            .map(|bf| bf.path.clone())
    {
        persist::disk::saw(&p, &raw);
    }
    s.lsp.set_trusted_roots(user_trusted_roots(&config));
    let (policy, acknowledged) = lsp_env_policy(&config);
    s.lsp.set_env_policy(policy, acknowledged);
    s.config = config;
    s.config_stamp = crate::config::Stamp::of(&config_paths);
    s.config_paths = Some(config_paths);
    s.boot_record = boot_record;
    s.apply_config(true);
    if let Some(rec) = recovered {
        s.apply_recovered(rec);
    }
    s.start_read_only(read_only, read_only_mode);
    s.shorten_startup_line(&raw);
    s.ed.files.write.binary_mode = binary;
    // `"+`/`"*` (`:help quoteplus`): inject the real OS-clipboard provider (shell-out to pbcopy/wl-copy/
    // xclip/clip, resolved once). Degrades to a no-op when no clipboard tool is on PATH, so a headless run
    // still works — `"+p` just pastes nothing.
    // With no tool, or over SSH, a write also goes to the terminal as OSC 52 (#625): its sequence waits in
    // `osc52` and is written between frames below.
    let clipboard = crate::clipboard::SystemClipboard::detect();
    let osc52 = clipboard.osc52();
    s.ed.ws.set_clipboard(Box::new(clipboard));
    // CTRL-C (`C-g` in Emacs) interrupts a long command: the core's checkpoints poll the terminal (#898).
    crate::breakcheck::install(profile == "emacs");

    let mut painter = Painter::new(&guard);
    s.image_rows = painter.image_rows;
    // A start that crashes after loading the config and before its first frame, on demand: the crash
    // loop safe mode detects, for the end-to-end test (`tests/pty_config_safe.rs`).
    if std::env::var_os("RUSE_TEST_CRASH_BEFORE_FIRST_FRAME").is_some() {
        std::process::abort();
    }

    while !s.ed.quit {
        // SIGTERM / SIGHUP (#857): end the session; the caller journals every modified buffer and the
        // guard restores the terminal. The handler's wake-up lands here via a resize event.
        if crate::signals::pending().is_some() {
            break;
        }
        // `:suspend`, CTRL-Z, Emacs `C-z` (#988), or an external SIGTSTP (#1793, Vim 9.1's `:stop!`: no
        // `'autowrite'`, not even under `'autowriteall'`, #1908; its handler wakes the loop with a resize event; `|` takes both): stopped until the
        // shell's `fg`, then a full repaint at the current size. As in nvim, files are not checked on resume.
        if std::mem::take(&mut s.suspend) | crate::signals::take_stop_request() {
            painter.suspend(&mut out, &guard)?;
            // nvim's resume redraws an empty message line; an error stays.
            if !s.ed.status.is_error() {
                s.ed.status.clear();
            }
        }
        // A clipboard write since the last pass goes out before the frame, never inside it (#625).
        if let Some(q) = &osc52 {
            q.flush_to(&mut out);
        }
        let (cols, term_rows) = ct_terminal::size().unwrap_or((80, 24));
        s.idle_disk_check();
        s.idle_auto_save_visited();
        s.expire_message();
        let paints = painter.due(s.replaying());
        let frame = s.pre_frame_for(cols, term_rows, paints);
        if paints {
            painter.paint(&mut out, &mut s, &frame)?;
        }
        s.post_render(&frame);
        // The first frame is drawn: the config booted, so this start is no crash (`config::boot`).
        if let Some(b) = boot_armed.take() {
            b.clear();
        }
        #[cfg(debug_assertions)]
        crate::log::debug_panic_if_requested();
        let Some((raw_key, from_replay)) = next_key(&mut s, &frame)? else {
            continue;
        };
        if raw_key.kind != KeyEventKind::Release && s.answer_prompt(raw_key) {
            continue;
        }
        s.on_key(raw_key, from_replay, &frame);
    }
    // A normal quit lets every buffer's unsaved changes go (#862): `:q` only gets here with none, and
    // `:q!` / `:qa!` / `:cq` discard them on purpose. nvim deletes its swap files on each of these exits, so
    // the next start offers nothing. A signal ends the loop without `quit`, and its journals are kept.
    if s.ed.quit && crate::signals::pending().is_none() {
        s.discard_journals();
    }
    // A copy made by the key that quit (`"+yy:q` in one mapping) still reaches the terminal.
    if let Some(q) = &osc52 {
        q.flush_to(&mut out);
    }
    painter.clear_images(&mut out);
    Ok(())
}

/// What the start buffer opens with once the recovery prompt is answered.
struct Opening {
    /// The recovered text to apply over the disk text, if the user took it.
    recovered: Option<Vec<u8>>,
    read_only: bool,
    /// The start-up status line.
    status: String,
    /// The buffer's format: the journal's for a recovered buffer, else the disk file's.
    fmt: persist::encoding::FileFormat,
}

/// Open-time crash recovery (F-008 #3/#4, RFC-0023 §7): the user picks; the original file is never
/// touched. The buffer always starts as the disk text, which is also the trace's starting text; a
/// recovery is applied over it once the session exists, as an edit (#863). `None` when the user quits.
fn ask_recovery(
    out: &mut io::Stdout,
    offer: persist::Recovery,
    path: Option<&std::path::Path>,
    disk: &[u8],
    fmt: persist::encoding::FileFormat,
) -> io::Result<Option<Opening>> {
    let shown = path.map_or_else(
        || "the unnamed buffer".to_string(),
        |p| p.display().to_string(),
    );
    let (recovered, read_only, status, recovered_format) =
        match crate::ui::recovery::resolve(out, offer, &shown, path, disk, fmt, "quit")? {
            crate::ui::recovery::Resolved::Open {
                recovered,
                read_only,
                note,
                format,
            } => (
                recovered,
                read_only,
                note.map_or_else(|| String::from(STARTUP_LINE), |n| format!("ruse — {n}")),
                format,
            ),
            // The journal stays for the next start.
            crate::ui::recovery::Resolved::Quit { .. } => return Ok(None),
        };
    // A recovered buffer takes the format its journal recorded over the disk file's (#1286).
    let fmt = recovered_format.unwrap_or(fmt);
    Ok(Some(Opening {
        recovered,
        read_only,
        status,
        fmt,
    }))
}

/// F-008: read the file's format, then the recovery journal's offer for it: the format, the buffer text,
/// and what the journal offers. `safe_mode` is `ruse --safe`, which decides the config layers read.
fn open_offer(
    path: Option<&std::path::Path>,
    raw: &[u8],
    binary: bool,
    safe_mode: bool,
) -> (persist::encoding::FileFormat, Vec<u8>, persist::Recovery) {
    // Detect the original encoding/line-ending once, edit in clean LF, restore it on save. `-b` reads
    // the bytes as they are (#619). The encoding is the first of `'fileencodings'` that reads the file
    // exactly (RFC-0025 §3); a start without a file, or a new one, has the empty one.
    let fmt = if binary {
        persist::encoding::FileFormat::binary(raw)
    } else if path.is_some_and(|p| p.exists()) {
        let enc = persist::fenc::detect(raw, &startup_fileencodings(safe_mode));
        persist::encoding::FileFormat::detect_in(raw, "unix,dos", persist::encoding::Eol::Lf, enc)
    } else {
        persist::encoding::FileFormat::detect(raw)
    };
    let disk = fmt.to_buffer(raw);
    // A crash may have left a journal of unsaved work; offer it, never auto-apply it. A journal that exists
    // but cannot be read or replayed is reported on the status line, never silently skipped (#897). The
    // owner (and the unnamed buffer's journal name) is fixed now, at startup (#1192).
    let _ = persist::journal::owner();
    // RFC-0023 §9 (#934): at most once a day, old archives go; live journals are never touched.
    if let Some(j) = persist::journal::current() {
        let _ = persist::retention::sweep_if_due(j, persist::journal::now_ms());
    }
    let offer =
        persist::journal::current().map_or(persist::Recovery::None, |j| j.offer(path, &disk));
    (fmt, disk, offer)
}

/// The `'fileencodings'` the start file is read with: the config's `files.fileencodings`, which must be
/// known before the file is read, so before [`load_startup`] (after the recovery prompt) loads the config for
/// the session. Reading the layers twice changes nothing: loading has no side effect.
fn startup_fileencodings(safe_mode: bool) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let paths = crate::config::ConfigPaths::from_env(&cwd);
    let failed = crate::config::boot::BootRecord::from_env()
        .as_ref()
        .map_or(0, crate::config::boot::BootRecord::failed);
    let safe = crate::config::boot::decide(safe_mode, failed);
    let config = crate::config::load_mode(&paths, safe);
    match config.get("files.fileencodings").map(|e| &e.value) {
        Some(crate::config::Value::Str(s)) => s.clone(),
        _ => persist::fenc::DEFAULT_FENCS.into(),
    }
}

/// What the start-up reads before the session exists: the config layers and what they decide.
struct Startup {
    cwd: PathBuf,
    config: crate::config::Config,
    config_paths: crate::config::ConfigPaths,
    boot_record: Option<crate::config::boot::BootRecord>,
    boot_armed: Option<crate::config::boot::BootRecord>,
    /// The start-up status line, with the config notice.
    status: String,
    profile: &'static str,
    trusted: bool,
}

/// Load the config layers and decide safe mode, the profile and workspace trust. `status` is the start-up
/// status line so far.
fn load_startup(safe_mode: bool, status: String) -> Startup {
    // The config layers (#614): machine, user, and the workspace's `.ruse/config.toml` when its trust record
    // matches. Loading never fails; the problems are diagnostics, shown once on the status line.
    let cwd = std::env::current_dir().unwrap_or_default();
    let config_paths = crate::config::ConfigPaths::from_env(&cwd);
    // Safe mode (CFG-SAFE-001): asked for, or after a crash loop the boot record counted. A start that
    // reads user config counts itself until its first frame clears the record (`config::boot`).
    let boot_record = crate::config::boot::BootRecord::from_env();
    let safe = crate::config::boot::decide(
        safe_mode,
        boot_record
            .as_ref()
            .map_or(0, crate::config::boot::BootRecord::failed),
    );
    let config = crate::config::load_mode(&config_paths, safe);
    // Safe mode is a degrade: the user and workspace layers are not read (#966).
    if let Some(mode) = safe {
        crate::log::degrade(
            "config",
            match mode {
                crate::config::SafeMode::Asked => "safe_mode_asked",
                crate::config::SafeMode::CrashLoop { .. } => "safe_mode_crash_loop",
            },
            "",
        );
    }
    let boot_armed = crate::config::boot::arm(
        boot_record.clone(),
        safe,
        crate::config::reads_user_layers(&config),
    );
    for d in &config.diagnostics {
        crate::log::config_diagnostic(d.code);
    }
    let status = match crate::config::startup_notice(&config) {
        Some(note) if status == STARTUP_LINE => note,
        Some(note) => format!("{status} · {note}"),
        None => status,
    };
    let profile = startup_profile(std::env::var("RUSE_PROFILE").ok(), &config);
    // INV-TRUST-1 / D-058: language servers execute workspace code (build scripts, proc-macros), so they
    // start only once the user trusts the workspace: the user config's `workspace.trusted_roots` or
    // `RUSE_TRUSTED_WORKSPACES` at startup, or `:trust`.
    let trusted = crate::trust::workspace_trusted(&cwd)
        || crate::trust::is_trusted(&cwd, configured_roots(&config));
    Startup {
        cwd,
        config,
        config_paths,
        boot_record,
        boot_armed,
        status,
        profile,
        trusted,
    }
}

/// Profile selection (F-012 / F-013): `RUSE_PROFILE` for this run (`env`), else the config's
/// `input.profile`. `emacs` = Emacs, `native` = Native, else Vim.
pub(super) fn startup_profile(env: Option<String>, config: &crate::config::Config) -> &'static str {
    let configured = config.get("input.profile").and_then(|e| match &e.value {
        crate::config::Value::Str(s) => Some(s.clone()),
        _ => None,
    });
    match env.or(configured).as_deref() {
        Some("emacs") => "emacs",
        Some("native") => "native",
        _ => "vim",
    }
}

/// The user's trusted roots besides the working directory, from the same sources as the startup trust
/// decision (`RUSE_TRUSTED_WORKSPACES`, `workspace.trusted_roots`): a buffer's file must lie in a trusted
/// root before a language server is given it (#1933).
fn user_trusted_roots(config: &crate::config::Config) -> Vec<PathBuf> {
    let mut roots = crate::trust::env_trusted_roots();
    roots.extend(configured_roots(config));
    roots
}

/// The language-server environment policy (`lsp.env.drop` / `lsp.env.pass`, D-077) and whether the user or
/// machine config set either key (a workspace value for these locked keys never loads).
pub(super) fn lsp_env_policy(
    config: &crate::config::Config,
) -> (crate::child_env::EnvPolicy, bool) {
    let list = |key: &str| match config.get(key) {
        Some(crate::config::Effective {
            value: crate::config::Value::List(items),
            ..
        }) => Some(items.clone()),
        _ => None,
    };
    let (drop, pass) = (list("lsp.env.drop"), list("lsp.env.pass"));
    let acknowledged = drop.is_some() || pass.is_some();
    let policy = crate::child_env::EnvPolicy {
        drop: drop.unwrap_or_default(),
        pass: pass.unwrap_or_default(),
    };
    (policy, acknowledged)
}

/// The config's `workspace.trusted_roots` (none when unset).
pub(super) fn configured_roots(config: &crate::config::Config) -> Vec<PathBuf> {
    match config.get("workspace.trusted_roots") {
        Some(crate::config::Effective {
            value: crate::config::Value::List(roots),
            ..
        }) => roots.iter().map(PathBuf::from).collect(),
        _ => Vec::new(),
    }
}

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
        let (revision, snapshot, rects) = (frame.revision, &frame.snapshot, &frame.rects);
        // The search matches are found over the focused buffer's visible bytes.
        let visible = visible_byte_range(
            &self.ed.ws,
            rects,
            &self.line_idx,
            snapshot.len(),
            &frame.panes,
        );
        let focused_id = self.ed.ws.focused_buffer();
        let flags = self.status_flags();
        let focus_hl =
            self.focus_highlights(state.cached_search, revision, snapshot, visible.clone());
        let overlay_rows = self.overlay_rows();
        // Every buffer on screen paints its own syntax in every window on it (#1003): each distinct buffer
        // once, in the order its first window comes. A terminal grid paints itself and gets no slot.
        let ws = &self.ed.ws;
        let mut shown: Vec<ruse_core::DocumentId> = Vec::new();
        let mut slots: Vec<Option<usize>> = Vec::with_capacity(ws.window_count());
        for i in 0..ws.window_count().min(rects.len()) {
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
        // Highlight only the VISIBLE byte ranges of each buffer (F-015 #3): the viewports of the windows
        // showing it, merged where they meet. Its tree is reparsed incrementally on edit (keyed on
        // revision); the viewport-bounded query keeps the per-keystroke cost O(viewport), not O(buffer).
        // A buffer with no highlighter (a scratch buffer) paints plain, but a terminal's lines in
        // Terminal-Normal keep the child's colours (#1007): its visible styled runs, copied out, as the
        // grid lends itself mutably to the render below.
        let mut plain_spans: Vec<Vec<highlight::Span>> = Vec::with_capacity(shown.len());
        for &id in &shown {
            let Some(pdoc) = (0..ws.window_count())
                .map(|i| ws.pane(i))
                .find(|p| p.view.doc() == id)
                .map(|p| p.doc)
            else {
                plain_spans.push(Vec::new());
                continue;
            };
            let (rev, bytes): (_, &[u8]) = if id == focused_id {
                (revision, snapshot)
            } else {
                (pdoc.revision(), pdoc.bytes())
            };
            let mut own_idx = line_index::LineIndex::default();
            let idx = if id == focused_id {
                &self.line_idx
            } else if let Some(ix) = self.pane_idx.get(id, rev) {
                ix
            } else {
                own_idx.refresh_for(id, rev, bytes);
                &own_idx
            };
            let ranges = visible_ranges(ws, rects, idx, &frame.panes, id);
            if let Some(h) = self.highlighters.get_mut(&id) {
                // F-031 3b-2b: reserve taller image blocks on a graphics-capable terminal.
                h.set_image_rows(state.image_rows);
                h.refresh(rev, bytes, &ranges);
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
        // The Native leader (which-key) hint owns the command line while armed (F-013 NAT-2), shown with a
        // Space prefix — below the overlay, above the ordinary `:`/`/` line (none can co-occur).
        let leader_hint = self.engine.leader_hint();
        // The engine's command line also places the terminal caret (F-026 line editor); a picker's caret
        // stays at the end of its query.
        let mut cmd_caret = None;
        let cmd_line: Option<(char, &str)> = if let Some(o) = self.overlay.as_ref() {
            Some(o.prompt())
        } else if let Some(h) = leader_hint.as_ref() {
            Some((' ', h.as_str()))
        } else if let Some(kind) = self.engine.cmdwin() {
            // The command-line window's prompt glyph (`:`/`/`/`?`) with a short hint that `<CR>` runs the line.
            Some((kind, "[cmdwin] <CR> run  <Esc> close"))
        } else {
            self.engine.cmdline().map(|(pfx, t, caret)| {
                cmd_caret = Some(caret);
                (pfx, t)
            })
        };
        // F-011: reap terminals whose buffer was closed (Drop hangs up the child), resize each to its window
        // rect (so the child reflows), then pull pending PTY output into its VT grid so it paints this frame.
        // `term_views` lends each grid to the renderer. On non-unix this is always empty.
        #[cfg(unix)]
        let term_views = term_views(&mut self.terminals, &self.ed.ws, &mut self.ed.status, rects);
        #[cfg(not(unix))]
        let term_views = crate::ui::render::TermViews::new();
        // F-014: sync the focused buffer with its server + poll all clients (diagnostics + response
        // dispatch) — the coordinator owns all of it; deferred edits/refs are applied after render.
        self.lsp.sync_and_poll(
            &self.ed.ws,
            &self.ed.files,
            revision,
            snapshot,
            &mut self.ed.status,
        );
        let focus_diags = self.lsp.diagnostics_for(self.ed.ws.focused_buffer());
        // Each shown buffer's spans and blocks (read now: the refresh above needed the highlighters
        // mutably) and diagnostics.
        let docs: Vec<crate::ui::render::DocDecor<'_>> = shown
            .iter()
            .zip(&plain_spans)
            .map(|(&id, plain)| {
                let (spans, virt_lines) = match self.highlighters.get(&id) {
                    Some(h) => h.current(),
                    None => (plain.as_slice(), &[][..]),
                };
                crate::ui::render::DocDecor {
                    doc: id,
                    spans,
                    virt_lines,
                    diagnostics: self.lsp.diagnostics_for(id),
                }
            })
            .collect();
        // F-031 3b-2c: each visible image's pixel dimensions so render can size it to its natural aspect
        // and centre it, in every window (#1003). Only when graphics are on, and only regular files, read
        // once while unchanged.
        let graphics_on = state.graphics.is_some();
        let image_dims = match state.graphics {
            Some(files) => read_image_dims(true, docs.iter().flat_map(|d| d.virt_lines), files),
            None => HashMap::new(),
        };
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
                folds: crate::folds::for_view(&self.folds, pf.view),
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
            terminals: &term_views,
            diagnostics: focus_diags,
            completion: self.lsp.completion_view(),
            graphics_on,
            image_dims: &image_dims,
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
            cut_file: self.ed.files.shortmess.has('t'),
        };
        paint(&input, &mut self.pager)
    }
}

/// What the frame gathering needs from the painter: its search-match cache, the image block height and,
/// on a graphics terminal, the image files it reads sizes from.
pub(crate) struct PaintState<'a> {
    pub(crate) cached_search: &'a mut highlight::CachedSearch,
    pub(crate) image_rows: u16,
    pub(crate) graphics: Option<&'a mut crate::image_files::ImageFiles>,
}

/// The paint side of the loop: the last frame's cells, the search-match cache, the terminal's graphics
/// support and the images it holds.
struct Painter {
    /// hlsearch/incsearch match spans, cached on (revision, viewport, pattern) like the syntax highlighter
    /// — no full-buffer regex per frame (F-009 #1).
    cached_search: highlight::CachedSearch,
    /// What the terminal shows: the previous frame's cell grid and cursor. The render diff emits only
    /// what changes against it (F-006), and nothing when nothing does (#1997).
    prev_frame: Shown,
    /// Pinned once from the F-010 ledger (INV-RENDER-PROFILE).
    sync_output: bool,
    /// F-031: the terminal speaks the Kitty graphics protocol; only Kitty is lowered, so a Sixel/iTerm2
    /// terminal falls to the placeholder.
    has_graphics: bool,
    /// A graphics-capable terminal reserves taller image blocks (room for pixels).
    image_rows: u16,
    /// Inside tmux the graphics escapes are wrapped so tmux forwards them (needs `allow-passthrough on`).
    in_tmux: bool,
    resident: HashSet<graphics::ImageId>,
    /// The image files read so far, cached per path while unchanged (#1920).
    image_files: crate::image_files::ImageFiles,
    last_paint: std::time::Instant,
}

impl Painter {
    fn new(guard: &TermGuard) -> Painter {
        let has_graphics = guard.graphics() == crate::caps::ledger::GraphicsProtocol::Kitty;
        Painter {
            cached_search: highlight::CachedSearch::default(),
            // Starts empty so the first frame paints in full.
            prev_frame: Shown::new(),
            sync_output: guard.sync_output(),
            has_graphics,
            image_rows: if has_graphics { 12 } else { 2 },
            in_tmux: std::env::var_os("TMUX").is_some(),
            resident: HashSet::new(),
            image_files: crate::image_files::ImageFiles::default(),
            last_paint: std::time::Instant::now(),
        }
    }

    /// Whether this pass paints. A macro replay repaints at most every `REPLAY_PAINT`, not once per
    /// replayed key: nvim does not redraw while it executes typeahead, and a frame per key made a
    /// 100,000-key replay take half a minute (#787). A typed key is always painted.
    fn due(&mut self, replaying: bool) -> bool {
        let paint = !replaying || self.last_paint.elapsed() >= REPLAY_PAINT;
        if paint {
            self.last_paint = std::time::Instant::now();
        }
        paint
    }

    /// Paint the frame: gather what it shows ([`Session::with_frame_input`]), then the render and, on a
    /// graphics terminal, the image pass.
    fn paint(&mut self, out: &mut io::Stdout, s: &mut Session, frame: &FrameCtx) -> io::Result<()> {
        // A mid-session recovery prompt (#859) cleared the terminal: repaint every cell this frame.
        if crate::ui::prompts::take_screen_clobbered() {
            self.prev_frame = Shown::new();
        }
        let Painter {
            cached_search,
            prev_frame,
            sync_output,
            has_graphics,
            image_rows,
            image_files,
            ..
        } = self;
        let state = PaintState {
            cached_search,
            image_rows: *image_rows,
            graphics: has_graphics.then_some(image_files),
        };
        let size = ct_terminal::size().unwrap_or((80, 24));
        let images = s.with_frame_input(frame, state, size, |input, pager| {
            render(out, input, pager, prev_frame, *sync_output)
        })?;
        // A message shown with no prompt under `wait:` is cleared once its time is up (RFC-0027 §5).
        if let (Some(serial), Some(wait)) = (s.pager.waiting, s.ui_opts.message_wait()) {
            if s.message_until.is_none_or(|(shown, _)| shown != serial) {
                s.message_until = Some((serial, std::time::Instant::now() + wait));
            }
        }
        // F-031 slice 3b-2b: the graphics pass — after the cell flush, draw real pixels for the focused
        // pane's image blocks on a graphics-capable terminal (else the placeholder painted above stands).
        if self.has_graphics {
            let files = &mut self.image_files;
            let read_png = |path: &str| files.take_png(path);
            let sent =
                graphics::graphics_pass(out, &images, &mut self.resident, self.in_tmux, read_png);
            // Bytes no transmit took (a resident image's) are not kept past the frame.
            self.image_files.release();
            sent?;
        }
        Ok(())
    }

    /// Suspend through the guard (#988). The inline images go first, so none is left over the shell, and
    /// are sent again after; the next frame paints every cell.
    fn suspend(&mut self, out: &mut io::Stdout, guard: &TermGuard) -> io::Result<()> {
        self.clear_images(out);
        self.resident.clear();
        guard.suspend()?;
        self.prev_frame = Shown::new();
        Ok(())
    }

    /// F-031 3b-2b: clear any inline images on exit so none is left drawn after the editor quits.
    fn clear_images(&self, out: &mut io::Stdout) {
        if self.has_graphics {
            use std::io::Write;
            let del = graphics::delete_all();
            let del = if self.in_tmux {
                graphics::wrap_tmux(&del)
            } else {
                del
            };
            let _ = out.write_all(&del);
            let _ = out.flush();
        }
    }
}

/// ruse's startup line, its stand-in for nvim's intro screen (`'shortmess'` `I` drops it).
const STARTUP_LINE: &str = "ruse — :q to quit";

/// The cells the `'cmdheight'` message rows hold on a `cols`x`rows` screen (0 at `'cmdheight'` 0).
fn message_room(cmdheight: i64, (cols, rows): (u16, u16)) -> usize {
    let msg_rows = crate::ui::layout::BottomLayout::new(rows, cmdheight).msg_rows;
    usize::from(cols) * usize::from(msg_rows)
}

impl Session {
    /// `'readonly'` at the start: on the start buffer when the recovery prompt opened it read-only, and
    /// `ruse -R`'s mode for the files opened later (#1211).
    fn start_read_only(&mut self, read_only: bool, read_only_mode: bool) {
        if read_only {
            for bf in self.ed.files.values_mut() {
                bf.read_only = true; // the start buffer is the only one with a file yet
            }
        }
        self.readonly.mode = read_only_mode;
    }

    /// The startup line as `'shortmess'` says (RFC-0027 §2), once the config has set it. Without `F`, the
    /// start file's edit message takes its place, as nvim gives it for `nvim f.txt`. Else `I` drops it.
    /// A recovery note or a config notice is never dropped. `raw` is the start file's bytes.
    fn shorten_startup_line(&mut self, raw: &[u8]) {
        if self.ed.status.text() != STARTUP_LINE {
            return;
        }
        let id = self.ed.ws.focused_buffer();
        let shm = &self.ed.files.shortmess;
        if let (false, Some(bf)) = (shm.has('F'), self.ed.files.get(&id)) {
            let buffer = self.ed.ws.focused().doc.bytes();
            let new = raw.is_empty() && std::fs::symlink_metadata(&bf.path).is_err();
            let read_only = self.readonly.get(&self.ed.files, id);
            let name = self.ed.ws.buffer_name(id).unwrap_or_default();
            // The start file's encoding tags (`[converted]`, …), as its read gives them (RFC-0025 §5).
            let note = persist::fenc::note(bf.fmt, raw);
            let msg = crate::app::file_cmds::edit_message(
                name, raw, buffer, bf.fmt, new, read_only, note, shm,
            );
            self.ed.status.restore(msg);
        } else if shm.has('I') {
            self.ed.status.clear();
        }
    }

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

/// F-011: reap terminals whose buffer was closed (Drop hangs up the child), resize each to its window
/// rect (so the child reflows), then pull pending PTY output into its VT grid so it paints this frame.
/// `term_views` lends each grid to the renderer. On non-unix this is always empty. A terminal that dropped
/// keys because its child stopped reading says so on the status line (#1805).
#[cfg(unix)]
fn term_views<'a>(
    terminals: &'a mut HashMap<DocumentId, term_buffer::Terminal>,
    ws: &Workspace,
    status: &mut crate::app::messages::Status,
    rects: &[Rect],
) -> crate::ui::render::TermViews<'a> {
    let live: std::collections::HashSet<DocumentId> = ws.buffers().iter().map(|b| b.id).collect();
    terminals.retain(|id, _| live.contains(id));
    for (i, rect) in rects.iter().enumerate().take(ws.window_count()) {
        let doc = ws.pane(i).view.doc();
        if let Some(t) = terminals.get_mut(&doc) {
            t.resize(rect.h.max(1), rect.w.max(1));
        }
    }
    for t in terminals.values_mut() {
        t.drain();
        if t.take_dropped_input() {
            status.warn(DROPPED_INPUT);
        }
    }
    terminals.iter().map(|(id, t)| (*id, t.grid())).collect()
}

/// The notice for keys a terminal dropped (#1805).
#[cfg(unix)]
pub(crate) const DROPPED_INPUT: &str = "terminal input dropped: the program is not reading it";

/// Keys the session queued come before the terminal: the key half of a split Alt chord (#896), then
/// macro replay (D-055), so `@{reg}`'s decoded keys flow through the same dispatch as if re-typed. A
/// key from the replay queue is `from_replay`.
/// `None` when the event was no key (it is handled here) or the poll timed out.
fn next_key(s: &mut Session, frame: &FrameCtx) -> io::Result<Option<(KeyEvent, bool)>> {
    let key = match s.next_queued() {
        Some(queued) => queued,
        None => {
            // Input read ahead while a long command polled for CTRL-C comes first, in order.
            let ev = if let Some(ev) = crate::breakcheck::pop() {
                ev
            } else if let Some(ms) = s.poll_ms() {
                if event::poll(std::time::Duration::from_millis(ms))? {
                    event::read()?
                } else {
                    return Ok(None); // timed out: re-render freshly-drained async output
                }
            } else {
                event::read()?
            };
            match ev {
                Event::Key(k) => (k, false),
                // A bracketed paste (mode 2004) arrives as one event and never as keys (#600).
                Event::Paste(text) => {
                    s.on_paste(&text, frame);
                    return Ok(None);
                }
                // Focus gain looks at the files on disk again (RFC-0023 §8), as nvim's `:checktime`
                // on FocusGained. The guard asks for focus reports (mode 1004, #1220) where the
                // capability ledger has them.
                Event::FocusGained => {
                    s.check_disk(true);
                    return Ok(None);
                }
                _ => return Ok(None),
            }
        }
    };
    Ok(Some(key))
}

/// How often the event loop repaints while a macro replay runs (see `run`).
const REPLAY_PAINT: std::time::Duration = std::time::Duration::from_millis(100);

/// The byte ranges of `doc` its panes show, merged where they overlap or touch and sorted (#1003): what
/// that buffer's syntax highlighting is bounded to, so a per-keystroke query stays O(viewport) and two
/// panes far apart in one file query two viewports, not everything between them. Empty when no pane shows
/// `doc`. `idx` is `doc`'s line index. Each pane's closed folds are one row each (its own View's,
/// RFC-0037 slice 2), so its range reaches past the lines they hide (#820).
pub(super) fn visible_ranges(
    ws: &Workspace,
    rects: &[Rect],
    idx: &line_index::LineIndex,
    panes: &[super::PaneFrame],
    doc: ruse_core::DocumentId,
) -> Vec<std::ops::Range<usize>> {
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, rect) in rects.iter().enumerate().take(ws.window_count()) {
        let p = ws.pane(i);
        if p.view.doc() != doc {
            continue;
        }
        let top = p.view.top();
        // One row per shown line (a wrapped line only shortens what shows), a closed fold one row.
        let rows = rect.h as usize + 1;
        let index = panes
            .get(i)
            .map_or(crate::folds::FoldIndex::empty(), |p| &p.fold_index);
        let end = if index.any_closed() {
            (0..rows).fold(top, |l, _| index.closed_range(l).map_or(l, |r| r.1) + 1)
        } else {
            top + rows
        };
        ranges.push(idx.nth_line_start(top)..idx.nth_line_start(end));
    }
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
pub(super) fn visible_byte_range(
    ws: &Workspace,
    rects: &[Rect],
    line_idx: &line_index::LineIndex,
    buf_len: usize,
    panes: &[super::PaneFrame],
) -> std::ops::Range<usize> {
    let ranges = visible_ranges(ws, rects, line_idx, panes, ws.focused_buffer());
    match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) => first.start..last.end,
        _ => 0..buf_len,
    }
}

/// Each on-screen virtual image's pixel dimensions from its PNG IHDR, so the renderer can size it to its
/// natural aspect. Only when the terminal is graphics-capable; a missing, non-regular or invalid file is
/// skipped and keeps its placeholder. `files` reads each path once while it is unchanged (#1920).
fn read_image_dims<'a>(
    has_graphics: bool,
    virt_lines: impl IntoIterator<Item = &'a highlight::VirtLine>,
    files: &mut crate::image_files::ImageFiles,
) -> HashMap<String, (u32, u32)> {
    if !has_graphics {
        return HashMap::new();
    }
    virt_lines
        .into_iter()
        .filter_map(|v| {
            let p = v.path.as_ref()?;
            files.dims(p).map(|d| (p.clone(), d))
        })
        .collect()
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
        let mut idx = line_index::LineIndex::default();
        idx.refresh(ruse_core::Revision(0), text.as_bytes());
        let rects = [Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 5,
        }];
        let line = |l: usize| idx.nth_line_start(l);
        let pane = |folds: &[crate::folds::Fold]| super::super::PaneFrame {
            view: ws.focused_view(),
            fold_index: crate::folds::FoldIndex::new(folds),
            virt_rows: Vec::new(),
        };
        let open = visible_byte_range(&ws, &rects, &idx, text.len(), &[pane(&[])]);
        assert_eq!(open, 0..line(6), "five rows and one more line");
        // Lines 1-20 closed: rows show 0, the fold, 21, 22, 23, then one more line (24).
        let fold = crate::folds::Fold {
            start: 1,
            end: 20,
            closed: true,
            level: 1,
        };
        let folded = visible_byte_range(&ws, &rects, &idx, text.len(), &[pane(&[fold])]);
        assert_eq!(folded, 0..line(25));
    }
}
