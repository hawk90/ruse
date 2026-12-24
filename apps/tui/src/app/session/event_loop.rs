//! The event loop `run` drives (#1355): the start-up (journal offer, recovery prompt, config, the
//! session), one frame per pass (pre-frame, paint, post-render) and the key read.

// INV-REPAINT (RFC-0049 slice 2): the post-render's `Repaint` is matched, never dropped.
#![deny(clippy::let_underscore_must_use)]

use super::{
    ct_terminal, graphics, highlight, io, persist, render, DocumentId, Event, FrameCtx, HashMap,
    KeyEvent, KeyEventKind, PaintState, PathBuf, Session, SessionInit, TermGuard, TermInfo,
};
use crate::app::exit::Exit;
use crate::app::repaint::Repaint;
use crate::ui::render::Shown;

/// `read_only_mode` is `ruse -R` (#1211). A session that drew its frames decides the exit into `exit` when
/// its loop ends (#2421); a run that returns before that leaves it `None` for the caller to decide.
pub(crate) fn run(
    path: Option<PathBuf>,
    raw: Vec<u8>,
    read_only_mode: bool,
    safe_mode: bool,
    binary: bool,
    exit: &mut Option<Exit>,
) -> io::Result<()> {
    let (fmt, disk, offer) = open_offer(path.as_deref(), &raw, binary, safe_mode);
    let guard = TermGuard::enter()?;
    let mut out = io::stdout();
    // Open the loop's input source now (ruse's tty reader, or crossterm's under `RUSE_INPUT=crossterm`), so
    // its doorbell exists before a fatal signal can ring it: the signal handler ends a blocked read through it
    // (#857). Installed before the recovery prompt, so a signal there also unwinds through the guard (#897).
    crate::terminal::events::open();
    #[cfg(unix)]
    crate::terminal::events::set_modes(guard.input_modes());
    crate::signals::install();

    let Some(opening) = ask_recovery(&mut out, offer, path.as_deref(), &disk, fmt)? else {
        // The journal stays for the next start.
        return Ok(());
    };
    let Started {
        mut s,
        osc52,
        mut painter,
        boot_armed,
    } = start_session(
        &guard,
        StartArgs {
            path,
            raw,
            disk,
            opening,
            read_only_mode,
            safe_mode,
            binary,
        },
    );
    let ran = run_frames(
        &mut s,
        &mut out,
        &guard,
        &mut painter,
        osc52.as_ref(),
        boot_armed,
    );
    // The exit is decided now, as the loop ended: a signal that arrives during the teardown changes it no
    // more (#2421).
    let exit = exit.insert(Exit::decide());
    if ran.is_ok() {
        // A normal quit lets every buffer's unsaved changes go (#862): `:q` only gets here with none, and
        // `:q!` / `:qa!` / `:cq` discard them on purpose. nvim deletes its swap files on each of these
        // exits, so the next start offers nothing. A signal ends the loop without `quit`, and its journals
        // are kept.
        if s.ed.quit && exit.signal().is_none() {
            s.discard_journals();
        }
        // A copy made by the key that quit (`"+yy:q` in one mapping) still reaches the terminal.
        if let Some(q) = &osc52 {
            q.flush_to(&mut out);
        }
        painter.clear_images(&mut out);
    }
    teardown(guard, s, exit, ran.as_ref().err());
    ran
}

/// The end of a session that drew its frames, whatever ended the loop (a quit, a fatal signal, a hang-up
/// (`input_eof`), an I/O error (`io_error`)), with its `exit` already decided, in this order, never by the
/// drop order of `run`'s locals (#2421):
/// 1. the terminal is restored (the pushed modes popped, the alternate screen left, raw mode off), so no
///    wait below runs on a frozen editor screen;
/// 2. a signal, a hang-up or an I/O error journals every modified buffer (`Exit::rescue`), before any wait;
/// 3. the language servers are stopped: `shutdown`, its grace, `exit` and the end of each group (#1016),
///    up to a few seconds for a server that ignores `shutdown`;
/// 4. the rest of the session drops: its terminals hand their children to the reaper, which `cli::run`
///    awaits (`pty::finish_reaping`).
///
/// A panic never gets here: the panic hook restores the terminal before the unwind drops the session
/// (#866). A suspend restores the terminal before it stops the process (`TermGuard::suspend`).
fn teardown(guard: TermGuard, mut s: Session, exit: &mut Exit, error: Option<&io::Error>) {
    drop(guard);
    exit.rescue(error);
    s.lsp.stop_servers();
    drop(s);
}

/// What [`start_session`] starts from: `run`'s arguments, the start file's bytes on disk and how the
/// recovery prompt was answered.
struct StartArgs {
    path: Option<PathBuf>,
    raw: Vec<u8>,
    disk: Vec<u8>,
    opening: Opening,
    read_only_mode: bool,
    safe_mode: bool,
    binary: bool,
}

/// The session [`start_session`] made, ready for its first frame.
struct Started {
    s: Session,
    /// The OSC 52 sequence a clipboard write leaves for the terminal (#625), when the clipboard has one.
    osc52: Option<crate::clipboard::Osc52Out>,
    painter: Painter,
    /// The config boot record, cleared once the first frame is drawn (`config::boot`).
    boot_armed: Option<crate::config::boot::BootRecord>,
}

/// The start-up after the recovery prompt: the config, the session over the start buffer, the clipboard,
/// the interrupt check and the painter.
fn start_session(guard: &TermGuard, args: StartArgs) -> Started {
    let StartArgs {
        path,
        raw,
        disk,
        opening:
            Opening {
                recovered,
                read_only,
                status,
                fmt,
            },
        read_only_mode,
        safe_mode,
        binary,
    } = args;
    let initial = disk;

    let Startup {
        cwd,
        config,
        config_paths,
        config_stamp,
        boot_record,
        boot_armed,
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
    s.config_stamp = config_stamp;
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

    let painter = Painter::new(guard);
    s.image_rows = painter.image_rows;
    // A start that crashes after loading the config and before its first frame, on demand: the crash
    // loop safe mode detects, for the end-to-end test (`tests/pty_config_safe.rs`).
    if std::env::var_os("RUSE_TEST_CRASH_BEFORE_FIRST_FRAME").is_some() {
        std::process::abort();
    }
    Started {
        s,
        osc52,
        painter,
        boot_armed,
    }
}

/// The frames until the session quits or a signal ends it: one pass per key, each a pre-frame, a paint
/// when one is due (not on every pass of a macro replay or of typed keys already waiting, [`Hold`]), the
/// post-render and the key read.
fn run_frames(
    s: &mut Session,
    out: &mut io::Stdout,
    guard: &TermGuard,
    painter: &mut Painter,
    osc52: Option<&crate::clipboard::Osc52Out>,
    mut boot_armed: Option<crate::config::boot::BootRecord>,
) -> io::Result<()> {
    // The input source is open (`run` opened it first), so a scheduler wake now rings its doorbell and ends
    // a blocked key read (RFC-0038, RFC-0030 R4), and ready input ends an ingest (#2237).
    s.arm_scheduler(crate::breakcheck::tty_ready);
    while !s.ed.quit {
        // SIGTERM / SIGHUP (#857): end the session; the caller journals every modified buffer and the
        // guard restores the terminal. The handler's doorbell ends the wait, so this check runs.
        if crate::signals::pending().is_some() {
            break;
        }
        // `:suspend`, CTRL-Z, Emacs `C-z` (#988), or an external SIGTSTP (#1793, Vim 9.1's `:stop!`: no
        // `'autowrite'`, not even under `'autowriteall'`, #1908; its handler wakes the loop with a resize event; `|` takes both): stopped until the
        // shell's `fg`, then a full repaint at the current size. As in nvim, files are not checked on resume.
        if std::mem::take(&mut s.suspend) | crate::signals::take_stop_request() {
            painter.suspend(out, guard)?;
            // nvim's resume redraws an empty message line; an error stays.
            if !s.ed.status.is_error() {
                s.ed.status.clear();
            }
        }
        // A clipboard write since the last pass goes out before the frame, never inside it (#625).
        if let Some(q) = osc52 {
            q.flush_to(out);
        }
        let (cols, term_rows) = ct_terminal::size().unwrap_or((80, 24));
        // The timers step (D-079): a held partial escape sequence whose deadline passed is resolved as keys,
        // read below like any other (RFC-0030 R3).
        crate::terminal::events::expire_due();
        s.idle_disk_check();
        s.idle_auto_save_visited();
        s.expire_message();
        let now = std::time::Instant::now();
        let hold = hold_for(
            s,
            painter.painted,
            now.saturating_duration_since(painter.last_paint),
            typeahead_paint(),
            crate::breakcheck::tty_ready,
        );
        let paints = painter.due(hold, now);
        // A pass held for typeahead lays the windows out as a painted one does (image blocks and conceal
        // counted), so a key that reads the screen (`H`, `M`, `L`, `zt`, a wrapped scroll) sees what it
        // would have seen painted (#2184).
        let frame = s.pre_frame_for(cols, term_rows, paints || hold == Hold::Typeahead);
        if paints {
            painter.paint(out, s, &frame)?;
        } else if hold == Hold::Typeahead {
            // The paint is what reparses the focused buffer's syntax tree, which the tree-aware indent
            // reads (#1142): a held pass reparses it here, as the headless key path does (#2184).
            s.refresh_focused_syntax(&frame);
        }
        let repaint = s.post_render(&frame);
        // The first frame is drawn: the config booted, so this start is no crash (`config::boot`).
        if let Some(b) = boot_armed.take() {
            b.clear();
        }
        // INV-REPAINT: what changed after the paint (a deferred LSP result, #2446, a picker it opened, or
        // an accept held for its item's resolve, #1018) is painted now, and a fresh frame built before the
        // input held meanwhile runs against the changed buffer.
        // What the gather's ingest left the layout behind on (`Soon`) is painted by the next pass too, but
        // after the input already waiting: the read does not block.
        let may_block = match repaint {
            Repaint::Now => continue,
            Repaint::Soon => false,
            Repaint::Settled => true,
        };
        #[cfg(debug_assertions)]
        crate::log::debug_panic_if_requested();
        #[cfg(debug_assertions)]
        crate::log::debug_count_pass();
        let Some((raw_key, from_replay)) = next_key(s, &frame, may_block)? else {
            continue;
        };
        if raw_key.kind != KeyEventKind::Release && s.answer_prompt(raw_key) {
            continue;
        }
        s.on_key(raw_key, from_replay, &frame);
    }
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
    /// The layer files as they were before `config` read them (#2542).
    config_stamp: crate::config::Stamp,
    boot_record: Option<crate::config::boot::BootRecord>,
    boot_armed: Option<crate::config::boot::BootRecord>,
    /// The start-up status line, with the config notice.
    status: String,
    profile: &'static str,
    trusted: Option<crate::trust::Trusted>,
}

/// Load the config layers and decide safe mode, the profile and workspace trust. `status` is the start-up
/// status line so far. One of the two places a [`crate::trust::Trusted`] is built (INV-TRUST-1, #2477).
#[expect(
    clippy::disallowed_methods,
    reason = "INV-TRUST-1: the startup trust decision"
)]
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
    let (config_stamp, config) = crate::config::stamp_and_load(&config_paths, safe);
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
    let trusted = crate::trust::Trusted::at_startup(&cwd, configured_roots(&config));
    Startup {
        cwd,
        config,
        config_paths,
        config_stamp,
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
) -> (crate::child::env::EnvPolicy, bool) {
    let list = |key: &str| match config.get(key) {
        Some(crate::config::Effective {
            value: crate::config::Value::List(items),
            ..
        }) => Some(items.clone()),
        _ => None,
    };
    let (drop, pass) = (list("lsp.env.drop"), list("lsp.env.pass"));
    let acknowledged = drop.is_some() || pass.is_some();
    let policy = crate::child::env::EnvPolicy {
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

/// The paint side of the loop: the last frame's cells, the search-match cache, the terminal's graphics
/// support and the images it holds.
struct Painter {
    /// hlsearch/incsearch match spans, cached on (revision, viewport, pattern) like the syntax highlighter
    /// — no full-buffer regex per frame (F-009 #1).
    cached_search: highlight::CachedSearch,
    /// Each shown buffer's hlsearch matches, cached the same way, for every window on it (#2086).
    doc_search: HashMap<DocumentId, highlight::CachedSearch>,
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
    /// The images transmitted to the terminal, freed past a cap once off screen (#838, #2101).
    resident: graphics::Resident,
    /// The image files read so far, cached per path while unchanged (#1920).
    image_files: crate::image_files::ImageFiles,
    last_paint: std::time::Instant,
    /// What the last painted frame laid out, for [`hold_for`]: `None` before the first paint.
    painted: Option<Painted>,
}

/// What a painted frame laid out that a held pass must not leave behind ([`hold_for`], #2184).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Painted {
    /// The status message ([`crate::app::messages::Status::serial`]) the frame showed.
    serial: u64,
    /// The frame showed the hit-enter or `-- More --` prompt ([`crate::ui::message::Pager::prompt`]): a
    /// key that keeps it up (`<Space>`, `j`, `b` at `-- More --`) changes no message, and the next key must
    /// still find the prompt.
    prompt: bool,
}

impl Painter {
    fn new(guard: &TermGuard) -> Painter {
        let has_graphics = guard.graphics() == crate::caps::ledger::GraphicsProtocol::Kitty;
        Painter {
            cached_search: highlight::CachedSearch::default(),
            doc_search: HashMap::new(),
            // Starts empty so the first frame paints in full.
            prev_frame: Shown::new(),
            sync_output: guard.sync_output(),
            has_graphics,
            image_rows: if has_graphics { 12 } else { 2 },
            in_tmux: std::env::var_os("TMUX").is_some(),
            resident: graphics::Resident::default(),
            image_files: crate::image_files::ImageFiles::default(),
            last_paint: std::time::Instant::now(),
            painted: None,
        }
    }

    /// Whether this pass paints, `now`. A macro replay repaints at most every `REPLAY_PAINT`, not once
    /// per replayed key: nvim does not redraw while it executes typeahead, and a frame per key made a
    /// 100,000-key replay take half a minute (#787). Typed keys already waiting ([`Hold::Typeahead`])
    /// hold the paint for at most [`typeahead_paint`] after the last one (#2184). Else every pass paints.
    fn due(&mut self, hold: Hold, now: std::time::Instant) -> bool {
        paint_due(&mut self.last_paint, hold, typeahead_paint(), now)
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
            doc_search,
            prev_frame,
            sync_output,
            has_graphics,
            image_rows,
            image_files,
            ..
        } = self;
        let state = PaintState {
            cached_search,
            doc_search,
            image_rows: *image_rows,
            image_files,
            graphics_on: *has_graphics,
        };
        let size = ct_terminal::size().unwrap_or((80, 24));
        let images = s.with_frame_input(frame, state, size, |input, pager| {
            render(out, input, pager, prev_frame, *sync_output)
        })?;
        // Read after the gather, whose ingest may have set a message: the one this frame laid out.
        self.painted = Some(Painted {
            serial: s.ed.status.serial(),
            prompt: s.pager.prompt != crate::ui::message::Prompt::None,
        });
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
            let read_png = |b: &graphics::ImageBlock| files.take_png(&b.path, b.generation);
            let sent =
                graphics::graphics_pass(out, &images, &mut self.resident, self.in_tmux, read_png);
            // Bytes no transmit took (a resident image's) are not kept past the frame.
            self.image_files.release();
            sent?;
        }
        s.log_caches(self.cache_report());
        Ok(())
    }

    /// The stats of the caches the painter keeps (RFC-0039 R3): the search spans of the focused pane and
    /// of each other shown buffer (C2), and the image files (C5).
    fn cache_report(&self) -> crate::cache::Report {
        let mut search = self.cached_search.stats();
        search.add(crate::cache::CacheStats::sum(
            self.doc_search.values().map(highlight::CachedSearch::stats),
        ));
        vec![
            ("search", search),
            ("image_files", self.image_files.stats()),
        ]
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
            // Best effort at exit: a failed write has no screen left to be told on.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "INV-REPAINT: no Repaint; a failed write at exit has no one to tell"
            )]
            let _ = out.write_all(&del);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "INV-REPAINT: no Repaint; a failed flush at exit has no one to tell"
            )]
            let _ = out.flush();
        }
    }
}

/// ruse's startup line, its stand-in for nvim's intro screen (`'shortmess'` `I` drops it).
const STARTUP_LINE: &str = "ruse — :q to quit";

/// The cells the `'cmdheight'` message rows hold on a `cols`x`rows` screen (0 at `'cmdheight'` 0).
pub(super) fn message_room(cmdheight: i64, (cols, rows): (u16, u16)) -> usize {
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
}

/// Keys the session queued come before the terminal: the key half of a split Alt chord (#896), then
/// macro replay (D-055), so `@{reg}`'s decoded keys flow through the same dispatch as if re-typed. A
/// key from the replay queue is `from_replay`.
/// `None` when the event was no key (it is handled here) or the poll timed out. Unless `may_block`, the
/// poll does not wait ([`Repaint::Soon`]).
fn next_key(
    s: &mut Session,
    frame: &FrameCtx,
    may_block: bool,
) -> io::Result<Option<(KeyEvent, bool)>> {
    // An accept waiting for its item's resolve (#1018): the input read meanwhile is queued as read-ahead
    // input, in order behind any already there, and the loop runs a pass for each event (the resolve's
    // reply wakes it), until the accept is done.
    if s.lsp.accept_held() {
        // A resize needs no queueing: every pass reads the size afresh. A wake, or a read that left a partial
        // escape sequence held, is no event.
        if let Some(ev) = wait_event(s, may_block)?.filter(|ev| !matches!(ev, Event::Resize(..))) {
            crate::breakcheck::push(ev);
        }
        return Ok(None);
    }
    let key = match s.next_queued() {
        Some(queued) => queued,
        None => {
            // Input read ahead while a long command polled for CTRL-C, or while an accept waited for its
            // item's resolve (#1018), comes first, in order.
            let ev = if let Some(ev) = crate::breakcheck::pop() {
                ev
            } else {
                match wait_event(s, may_block)? {
                    Some(ev) => ev,
                    // Timed out (a timer fell due, the escape deadline among them; queued lane output), woken,
                    // or a read left a partial held, whose deadline the next wait's timeout now covers.
                    None => return Ok(None),
                }
            };
            match ev {
                Event::Key(k) => (k, false),
                // A bracketed paste (mode 2004) arrives as one event and never as keys (#600).
                Event::Paste(text) => {
                    s.mark_typed(None);
                    s.on_paste(&text, frame);
                    return Ok(None);
                }
                // Focus gain looks at the files on disk again (RFC-0023 §8), as nvim's `:checktime`
                // on FocusGained. The guard asks for focus reports (mode 1004, #1220) where the
                // capability ledger has them.
                Event::FocusGained => {
                    s.begin_input("disk");
                    s.check_disk(true);
                    return Ok(None);
                }
                // A resize (or, under `RUSE_INPUT=crossterm`, a scheduler wake: a self-sent SIGWINCH,
                // RFC-0038): one more pass, which reads the size afresh and ingests the lanes.
                _ => return Ok(None),
            }
        }
    };
    // A typed key (the split Alt chord's tail included) makes the next pass ingest one step (#2237).
    if !key.1 {
        s.mark_typed(Some(key.0));
    }
    Ok(Some(key))
}

/// Wait for the terminal's next event, as long as the session's timers allow: `None` when the wait timed
/// out (a timer fell due, or lane output is queued). Unless `may_block`, it does not wait.
fn wait_event(s: &mut Session, may_block: bool) -> io::Result<Option<Event>> {
    // The reader that takes the next key and its profile's escape deadline, before the timers are read
    // (RFC-0030 R3): a picker opened since the partial came changes it.
    #[cfg(unix)]
    crate::terminal::events::set_profile(s.input_profile());
    // A scheduler wake signals only while the loop waits here (RFC-0038 § Waking, #2220); with lane
    // output already pending the wait is zero.
    let wait = if may_block { s.poll_ms() } else { Some(0) };
    let wait = if wait != Some(0) && !s.sched.sleep() {
        Some(0)
    } else {
        wait
    };
    #[cfg(all(unix, debug_assertions))]
    if wait != Some(0) {
        debug_collide(s);
    }
    let ev = crate::terminal::events::next(wait.map(std::time::Duration::from_millis));
    s.sched.woke();
    ev
}

/// A debug build's forced collision of a scheduler wake and a typed key in one wait, for the INV-WAKE test
/// (#2288): when `RUSE_DEBUG_COLLIDE_DIR` is set and the file `arm` exists in it at a blocking wait, the
/// loop removes `arm`, wakes itself as a pump does ([`crate::sched::Pump::wake`]: it holds the sleep
/// [`crate::sched::Scheduler::sleep`] just marked, so it signals), raises `SIGWINCH` on this thread too,
/// writes `woke`, and waits until input is queued on the terminal (a level-triggered `poll(2)` of stdin, at
/// most 10 s) before it enters the wait. The wake's `kill` may run its handler on another thread, later;
/// `raise` returns only after the handler ran, so the signal is ready before the test sends the key, and
/// when the event source next polls both are ready, the signal first. Not compiled into a release build.
#[cfg(all(unix, debug_assertions))]
fn debug_collide(s: &Session) {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("RUSE_DEBUG_COLLIDE_DIR").map(Into::into))
    else {
        return;
    };
    if std::fs::remove_file(dir.join("arm")).is_err() {
        return;
    }
    s.sched.pump().wake();
    // SAFETY: `raise` with a valid signal number; the input source's handler for it is installed (`run`).
    unsafe {
        libc::raise(libc::SIGWINCH);
    }
    if std::fs::write(dir.join("woke"), b"").is_err() {
        return;
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut pfd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // A signal can end a wait early (EINTR): wait again for what is left.
    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
        let ms = libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `pfd` is one valid, initialised `pollfd`; `poll` reads and writes only it.
        if unsafe { libc::poll(&mut pfd, 1, ms) } != -1 {
            return;
        }
    }
}

/// How often the event loop repaints while a macro replay runs (see `run`).
const REPLAY_PAINT: std::time::Duration = std::time::Duration::from_millis(100);

/// The longest typed keys already waiting hold the paint after the last one (#2184): B2's per-pass ingest
/// budget (`sched::BUDGET`). A burst paints at least every 8 ms plus one key, and so feeds the lanes at
/// least one step that often (the ingest runs inside the paint); a burst that comes after a quiet moment
/// paints its first key at once.
const TYPEAHEAD_PAINT: std::time::Duration = crate::sched::BUDGET;

/// [`TYPEAHEAD_PAINT`]. A debug build reads `RUSE_DEBUG_TYPEAHEAD_PAINT_MS` instead when it is set, so an
/// end-to-end test counts the frames a burst paints free of how long its keys take on a loaded machine.
/// Not in a release build.
fn typeahead_paint() -> std::time::Duration {
    crate::debug_env::duration("RUSE_DEBUG_TYPEAHEAD_PAINT_MS", TYPEAHEAD_PAINT)
}

/// [`Painter::due`] with the time of the last paint (`last_paint`, moved to `now` when this pass paints) and
/// the typeahead hold (`typeahead`) given, for a test.
fn paint_due(
    last_paint: &mut std::time::Instant,
    hold: Hold,
    typeahead: std::time::Duration,
    now: std::time::Instant,
) -> bool {
    let since = now.saturating_duration_since(*last_paint);
    let paint = match hold {
        Hold::None => true,
        Hold::Replay => since >= REPLAY_PAINT,
        Hold::Typeahead => since >= typeahead,
    };
    if paint {
        *last_paint = now;
    }
    paint
}

/// Why a pass may hold its paint ([`Painter::due`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// Every pass paints.
    None,
    /// A macro replay is pending: a paint every [`REPLAY_PAINT`].
    Replay,
    /// Typed input is already waiting (#2184, RFC-0038 Q8): a paint every [`typeahead_paint`].
    Typeahead,
}

/// Whether this pass may hold its paint, and why (#2184). Typed input already waiting is drained before a
/// paint, as nvim does: its main loop reads the next key without flushing the screen while one is
/// available (`state_enter`'s `vpeekc()` before `ui_flush()`). `since` is the time since the last paint
/// and `hold` the longest a pass may hold it ([`typeahead_paint`]): past it the pass paints anyway, so input
/// is not even asked for, and keys typed one at a time pay no poll. Else a pass holds only while the last
/// painted frame (`painted`) still stands for what the next key reads: its message is still the one to
/// show (a new one may need the hit-enter or `-- More --` prompt that the paint decides,
/// [`crate::ui::message::Pager`], and the next key answers), and it laid out no prompt (a key that keeps
/// the prompt up changes no message). Ready input is what ends an ingest (rule 1 of RFC-0038's #2237
/// amendment): the split Alt chord's key half, an event the CTRL-C check read ahead, or `tty`
/// (`terminal::events::input_waiting`: unread bytes on the tty, or an event crossterm already decoded).
fn hold_for(
    s: &Session,
    painted: Option<Painted>,
    since: std::time::Duration,
    hold: std::time::Duration,
    tty: fn() -> bool,
) -> Hold {
    if s.replaying() {
        return Hold::Replay;
    }
    let current = painted.is_some_and(|p| p.serial == s.ed.status.serial() && !p.prompt);
    if since < hold && current && (s.meta_tail.is_some() || crate::breakcheck::input_ready(tty)) {
        Hold::Typeahead
    } else {
        Hold::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sched::Cut;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::time::Duration;

    fn session(dir: &crate::TestDir) -> Session {
        Session::new(SessionInit {
            path: None,
            fmt: persist::encoding::FileFormat::default(),
            initial: b"one\ntwo\nthree\n".to_vec(),
            status: String::new(),
            profile: "vim",
            term: TermInfo::default(),
            cwd: dir.to_path_buf(),
            trusted: None,
            rescue: false,
        })
    }

    fn key(c: char, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, kind)
    }

    /// A key the event loop reads typed: marked, then routed.
    fn type_key(s: &mut Session, c: char) {
        let frame = s.pre_frame(80, 24);
        s.meta_tail = Some(key(c, KeyEventKind::Press));
        let (k, from_replay) = next_key(s, &frame, true).unwrap().expect("the queued key");
        assert!(!from_replay);
        s.on_key(k, from_replay, &frame);
    }

    /// A pass with no typed key before it and no replay pending.
    const FULL: Cut = Cut {
        one_step: false,
        on_input: true,
    };

    /// #2237 rule 2 (RFC-0038 § Amendments, Tests): a typed key makes the next ingest feed one step, once;
    /// a key Release and a replayed key set no mark.
    #[test]
    fn a_typed_key_marks_one_step_and_a_release_or_replayed_key_does_not() {
        let dir = crate::TestDir::new("typed-pass");
        let mut s = session(&dir);
        assert!(!s.sched.polls_input(), "a headless session is never armed");
        let frame = s.pre_frame(80, 24);
        assert_eq!(s.take_cut(), FULL, "no key yet");

        s.meta_tail = Some(key('l', KeyEventKind::Press));
        let (_, from_replay) = next_key(&mut s, &frame, true)
            .unwrap()
            .expect("the queued key");
        assert!(!from_replay);
        assert_eq!(
            s.take_cut(),
            Cut {
                one_step: true,
                on_input: true
            }
        );
        assert_eq!(s.take_cut(), FULL, "the ingest took the mark");

        s.meta_tail = Some(key('l', KeyEventKind::Release));
        next_key(&mut s, &frame, true)
            .unwrap()
            .expect("the queued key");
        assert_eq!(s.take_cut(), FULL, "a Release sets no mark");

        for c in "qalq@a".chars() {
            type_key(&mut s, c);
        }
        assert!(s.replaying());
        let (_, from_replay) = next_key(&mut s, &frame, true)
            .unwrap()
            .expect("the replayed key");
        assert!(from_replay);
        assert!(!s.replaying());
        assert_eq!(
            s.take_cut(),
            FULL,
            "the replay that started cleared the typed `a`'s mark, and a replayed key sets none"
        );

        crate::breakcheck::push(Event::Paste("pasted".into()));
        assert!(
            next_key(&mut s, &frame, true).unwrap().is_none(),
            "a paste is no key"
        );
        assert!(s.take_cut().one_step, "a bracketed paste marks too");
    }

    /// #2237: a typed `@a` starts a replay, which clears its mark; the replay's painted pass keeps the full
    /// budget (neither rule applies), even with input the CTRL-C check read ahead.
    #[test]
    fn a_replay_clears_the_mark_and_keeps_the_full_budget() {
        let dir = crate::TestDir::new("typed-replay");
        let mut s = session(&dir);
        for c in "qajjq".chars() {
            type_key(&mut s, c);
        }
        assert!(s.take_cut().one_step, "the last typed key marked");
        type_key(&mut s, '@');
        type_key(&mut s, 'a');
        assert!(s.replaying(), "the replay is queued");
        crate::breakcheck::push(Event::Key(key('x', KeyEventKind::Press)));
        assert_eq!(
            s.take_cut(),
            Cut::default(),
            "the replay's pass: no cut but the budget"
        );
        assert!(crate::breakcheck::pop().is_some());
    }

    /// #2237, wired end to end: the session's own ingest pass (`ingest_pass`), on a terminal lane holding
    /// one 1 MiB chunk, armed as the loop arms it with the terminal stubbed out. The budget is lifted, so
    /// only the rules end a pass; the counts are of fed bytes, never of time.
    #[cfg(unix)]
    #[test]
    fn the_session_ingest_feeds_one_step_after_a_typed_key_and_stops_on_ready_input() {
        use crate::term_buffer::DRAIN_SLICE;
        const CHUNK: usize = 1 << 20;
        let dir = crate::TestDir::new("typed-ingest");
        let mut s = session(&dir);
        s.sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let pump = s.sched.pump();
        let Ok(mut term) = crate::term_buffer::Terminal::spawn(&["/bin/cat"], 24, 80, pump.clone())
        else {
            return; // no PTY available (sandbox) — nothing to assert
        };
        let tx = term.feed_from_test();
        let id = s.ed.ws.focused_buffer();
        s.terminals.insert(id, term);
        s.sched.register_pty(id, &pump);
        s.sched.set_budget(std::time::Duration::MAX);
        s.arm_scheduler(|| false);
        tx.send(vec![b'y'; CHUNK]).unwrap();
        let frame = s.pre_frame(80, 24);
        let fed = |s: &Session| s.terminals[&id].fed_of_chunk();

        // A typed key: the next pass feeds one step.
        s.meta_tail = Some(key('l', KeyEventKind::Press));
        next_key(&mut s, &frame, true)
            .unwrap()
            .expect("the queued key");
        s.ingest_pass(&frame.doc, &[]);
        assert_eq!(fed(&s), DRAIN_SLICE, "one step after a typed key");

        // Input the CTRL-C check read ahead ends the next pass after at least one step, long before the chunk
        // ends. The first check comes 250 µs into the pass (real time here), so a descheduled first step may
        // already be past it: at least one step, not more than one. The 250 µs spacing is pinned with an
        // injected clock in `sched/tests.rs`.
        crate::breakcheck::push(Event::Key(key('x', KeyEventKind::Press)));
        s.ingest_pass(&frame.doc, &[]);
        let cut = fed(&s);
        assert!(
            (DRAIN_SLICE..CHUNK).contains(&cut),
            "ready input cut the pass at {cut}"
        );
        assert!(crate::breakcheck::pop().is_some());

        // No input and no typed key: the pass feeds the rest.
        s.ingest_pass(&frame.doc, &[]);
        assert_eq!(fed(&s), CHUNK, "nothing cut this pass");
    }

    /// The passes that paint for a burst of `keys` typed keys already waiting, each pass `cost` after the
    /// one before, with a typeahead hold of `hold`, after a quiet second: every pass but the last finds
    /// the next key waiting. The times of the passes that paint, from the first.
    fn burst_paints(keys: u32, cost: Duration, hold: Duration) -> Vec<Duration> {
        let t0 = std::time::Instant::now() + Duration::from_secs(1);
        let mut last_paint = t0 - Duration::from_secs(1);
        (0..=keys)
            .map(|k| t0 + cost * k)
            .zip((0..=keys).map(|k| {
                if k < keys {
                    Hold::Typeahead
                } else {
                    Hold::None
                }
            }))
            .filter(|&(now, h)| paint_due(&mut last_paint, h, hold, now))
            .map(|(now, _)| now - t0)
            .collect()
    }

    /// #2184: a burst of ready typed keys paints its first key at once, then at most once per hold, and
    /// its last key always (the pass that finds no key waiting); counts, not times: the clock is given.
    #[test]
    fn a_burst_of_ready_keys_paints_once_per_hold_and_its_last_key() {
        let hold = TYPEAHEAD_PAINT;
        // 200 keys of 0.1 ms each: 20 ms of keys, so the first, two holds, and the last.
        let at = burst_paints(200, Duration::from_micros(100), hold);
        assert_eq!(
            at,
            [
                Duration::ZERO,
                Duration::from_millis(8),
                Duration::from_millis(16),
                Duration::from_millis(20)
            ]
        );
        // Keys that cost nothing: the first and the last.
        assert_eq!(burst_paints(200, Duration::ZERO, hold).len(), 2);
        // The bound: no two paints further apart than the hold and one key.
        for cost in [1, 7, 50, 300, 9_000] {
            let cost = Duration::from_micros(cost);
            let at = burst_paints(500, cost, hold);
            assert!(
                at.windows(2).all(|w| w[1] - w[0] <= hold + cost),
                "{cost:?}"
            );
        }
        // Keys slower than the hold paint each one, as before.
        assert_eq!(burst_paints(10, Duration::from_millis(9), hold).len(), 11);
    }

    /// A pass with no hold always paints; a replay paints every `REPLAY_PAINT`.
    #[test]
    fn only_a_held_pass_skips_its_paint() {
        let now = std::time::Instant::now();
        let mut last = now;
        assert!(paint_due(&mut last, Hold::None, TYPEAHEAD_PAINT, now));
        assert!(!paint_due(
            &mut last,
            Hold::Replay,
            TYPEAHEAD_PAINT,
            now + Duration::from_millis(99)
        ));
        assert!(paint_due(
            &mut last,
            Hold::Replay,
            TYPEAHEAD_PAINT,
            now + REPLAY_PAINT
        ));
        assert_eq!(last, now + REPLAY_PAINT, "a paint moves the clock");
    }

    /// #2184: a pass holds its paint for typeahead only when a typed key is waiting, the last paint is less
    /// than the hold ago, and the last painted frame's message is still the one to show with no prompt
    /// laid out; a replay holds as before.
    #[test]
    fn a_pass_holds_for_waiting_typed_keys_while_the_painted_frame_stands() {
        let dir = crate::TestDir::new("typeahead-hold");
        let mut s = session(&dir);
        while crate::breakcheck::pop().is_some() {}
        let ready: fn() -> bool = || true;
        let idle: fn() -> bool = || false;
        // A tty that must not be asked: past the hold the pass paints anyway.
        let unasked: fn() -> bool = || panic!("asked for input past the hold");
        let (soon, late, hold) = (Duration::ZERO, TYPEAHEAD_PAINT, TYPEAHEAD_PAINT);
        let painted = |s: &Session, prompt| {
            Some(Painted {
                serial: s.ed.status.serial(),
                prompt,
            })
        };
        let shown = painted(&s, false);
        assert_eq!(
            hold_for(&s, None, soon, hold, ready),
            Hold::None,
            "nothing painted yet"
        );
        assert_eq!(
            hold_for(&s, shown, soon, hold, idle),
            Hold::None,
            "no key waits"
        );
        assert_eq!(hold_for(&s, shown, soon, hold, ready), Hold::Typeahead);
        assert_eq!(hold_for(&s, shown, late, hold, unasked), Hold::None);

        // The frame laid out a hit-enter or `-- More --` prompt: the next key answers it, and one that
        // keeps it up (`<Space>` at `-- More --`) changes no message, so the key after it needs it too.
        let prompted = painted(&s, true);
        assert_eq!(hold_for(&s, prompted, soon, hold, ready), Hold::None);

        // The split Alt chord's key half, and input the CTRL-C check read ahead, wait too.
        s.meta_tail = Some(key('x', KeyEventKind::Press));
        assert_eq!(hold_for(&s, shown, soon, hold, idle), Hold::Typeahead);
        s.meta_tail = None;
        crate::breakcheck::push(Event::Key(key('x', KeyEventKind::Press)));
        assert_eq!(hold_for(&s, shown, soon, hold, idle), Hold::Typeahead);
        assert!(crate::breakcheck::pop().is_some());

        // A new message paints first: its prompt, if it needs one, is what the next key answers.
        s.ed.status.info("new");
        assert_eq!(hold_for(&s, shown, soon, hold, ready), Hold::None);

        // A replay keeps its own hold.
        let shown = painted(&s, false);
        for c in "qajq@a".chars() {
            type_key(&mut s, c);
        }
        assert!(s.replaying());
        assert_eq!(hold_for(&s, shown, soon, hold, idle), Hold::Replay);
    }
}
