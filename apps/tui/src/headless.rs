//! A terminal-free session that drives the real key path (#895).
//!
//! [`Headless`] owns the same `Session` the `ruse` binary runs and feeds it keys through
//! `Session::on_key`: the macro layer, the session prefixes and chords, pickers, `H`/`M`/`L`, the input
//! engine and the Ex dispatch. Before every key it runs the frame work the event loop runs
//! (`pre_frame`, then `post_render`), so the one-frame values a handler reads (snapshot, line index, pane
//! geometry, folds) are as fresh as in the binary, and each macro-replayed key gets its own frame.
//! Nothing is rendered between keys; [`Headless::screen`] paints the current frame into a cell grid on
//! demand, as the binary's render would (#905).
//!
//! Differences from the binary, all deliberate:
//! - The buffer has no file. `:w` declines (`E32`); read the result with [`Headless::text`].
//!   [`Headless::vim_named`] names one, for its file type (highlighting, tree-aware indent), but never
//!   reads or writes it.
//! - The crash-rescue store and the recovery journal are not touched (they are process-global).
//! - The system clipboard is not installed; `"+`/`"*` stay a no-op.
//! - Language servers never start: the workspace is untrusted.
//! - The working directory is the process's, which every other test of the binary (or the fuzzer's
//!   process) shares: `:cd` moves nothing and reports an error (`Session::cwd_pinned`). A test that types
//!   one panics after the key, since `:cd` is tested on the PTY `Editor` (`tests/support`), a process of
//!   its own; a driver of arbitrary keys (the fuzzer, the parity replay) says so with
//!   [`Headless::arbitrary_keys`] and gets the error only.
//!
//! Keys are written in Vim notation ([`parse_keys`]) and decoded the way crossterm decodes a legacy
//! terminal's bytes, so a test sees the key events a real terminal delivers (`<C-\>` arrives as
//! `CTRL-4`, an uppercase letter carries `SHIFT`, `<M-x>` is `ESC x` read as `ALT-x`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ruse_core::{Mode, RegKind, Workspace};

use crate::app::repaint::Repaint;
use crate::app::session::{Flow, FrameCtx, Session, SessionInit, TermInfo};
use crate::input::InputEngine;

/// The key profile a headless session runs (`RUSE_PROFILE`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Vim,
    Emacs,
    Native,
}

/// Why [`Headless::set_options`] did not apply a `:set` line.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SetRefused {
    /// An option nvim knows and ruse does not implement: the argument as written.
    Unimplemented(String),
    /// The message the `:set` gave: an error, or a notice that ruse does not support a value.
    Message(String),
    /// Arguments with a `|`, which the caller splits into commands: the arguments as given.
    Bar(String),
}

impl std::fmt::Display for SetRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetRefused::Unimplemented(arg) => write!(f, "ruse does not implement `{arg}`"),
            SetRefused::Message(msg) => f.write_str(msg),
            SetRefused::Bar(args) => write!(f, "`{args}` holds a `|`: split it into commands"),
        }
    }
}

/// One editor session driven without a terminal. See the module docs.
pub struct Headless {
    s: Session,
    frame: FrameCtx,
    /// The workspace was changed outside a key (`workspace_mut`), so `frame` must be rebuilt first.
    stale: bool,
    cols: u16,
    rows: u16,
    /// The E-number of the last error message a key put on the status line (`"E486"`), or empty.
    emsg: String,
    /// A refused `:cd` panics after its key (a test's mistake); off for a driver of arbitrary keys.
    loud_cd: bool,
    /// The macro-replay keys fed so far ([`Headless::replayed_keys`]).
    replayed: u64,
}

impl Headless {
    /// A session over `text` in `profile`, on an 80x24 terminal, with ruse's shipped defaults.
    #[must_use]
    pub fn new(profile: Profile, text: &str) -> Headless {
        Headless::with_size(profile, text, 80, 24)
    }

    /// A Vim-profile session over `text`.
    #[must_use]
    pub fn vim(text: &str) -> Headless {
        Headless::new(Profile::Vim, text)
    }

    /// A Vim-profile session over `text` in a buffer named `file` (`fixture.py`): the file's type picks the
    /// highlighter and the tree-aware indent, as for an opened file. The file is not read, and the session
    /// writes it only on an explicit `:w`.
    #[must_use]
    pub fn vim_named(text: &str, file: &str) -> Headless {
        Headless::vim_named_sized(text, file, 80, 24)
    }

    /// [`Headless::vim_named`] on a `cols`x`rows` terminal.
    #[must_use]
    pub fn vim_named_sized(text: &str, file: &str, cols: u16, rows: u16) -> Headless {
        Headless::build(
            Profile::Vim,
            text.as_bytes(),
            cols,
            rows,
            Some(file.into()),
            crate::persist::encoding::FileFormat::default(),
        )
    }

    /// A Vim-profile session over raw `bytes`, which need not be UTF-8 (the oracle's `bytes` fixtures,
    /// #1232).
    #[must_use]
    pub fn vim_bytes(bytes: &[u8]) -> Headless {
        Headless::build(
            Profile::Vim,
            bytes,
            80,
            24,
            None,
            crate::persist::encoding::FileFormat::default(),
        )
    }

    /// An Emacs-profile session over `text`.
    #[must_use]
    pub fn emacs(text: &str) -> Headless {
        Headless::new(Profile::Emacs, text)
    }

    /// A session on a `cols`x`rows` terminal (the status line takes the last row).
    #[must_use]
    pub fn with_size(profile: Profile, text: &str, cols: u16, rows: u16) -> Headless {
        Headless::build(
            profile,
            text.as_bytes(),
            cols,
            rows,
            None,
            crate::persist::encoding::FileFormat::default(),
        )
    }

    /// A session in `profile` visiting the file at `path`, read from disk as `ruse {path}` opens it: writes,
    /// reverts and the changed-on-disk checks reach the real file.
    #[must_use]
    pub fn visiting(profile: Profile, path: &std::path::Path) -> Headless {
        Headless::visiting_sized(profile, path, 80, 24)
    }

    /// [`Headless::visiting`] on a `cols`x`rows` terminal.
    #[must_use]
    pub fn visiting_sized(
        profile: Profile,
        path: &std::path::Path,
        cols: u16,
        rows: u16,
    ) -> Headless {
        let raw = std::fs::read(path).unwrap_or_default();
        // The default `'fileencodings'` decodes it, as `ruse {path}` does without a config (RFC-0025 §3).
        let fmt = crate::app::write_opts::WriteOptions::default().read_format(&raw);
        crate::persist::disk::saw(path, &raw);
        Headless::build(
            profile,
            &fmt.to_buffer(&raw),
            cols,
            rows,
            Some(path.to_path_buf()),
            fmt,
        )
    }

    fn build(
        profile: Profile,
        text: &[u8],
        cols: u16,
        rows: u16,
        path: Option<std::path::PathBuf>,
        fmt: crate::persist::encoding::FileFormat,
    ) -> Headless {
        let profile = match profile {
            Profile::Vim => "vim",
            Profile::Emacs => "emacs",
            Profile::Native => "native",
        };
        let mut s = Session::new(SessionInit {
            path,
            fmt,
            initial: text.to_vec(),
            status: String::new(),
            profile,
            term: TermInfo::default(),
            cwd: std::env::current_dir().unwrap_or_default(),
            trusted: None,
            rescue: false,
        });
        s.cwd_pinned = true;
        let frame = Headless::settle(&mut s, cols, rows);
        Headless {
            s,
            frame,
            stale: false,
            cols,
            rows,
            emsg: String::new(),
            loud_cd: true,
            replayed: 0,
        }
    }

    /// This session is driven by arbitrary keys: a `:cd` is the error it reports, not a mistake of the
    /// caller's. The process's working directory stays put either way.
    ///
    /// The policy: a driver whose keys no one wrote for ruse calls this. That covers the fuzzer
    /// (`fuzz/fuzz_targets/key_session.rs`), `session_fuzz`'s proptest keys, and `parity_compare`, whose one
    /// driver (`drive_ruse`) also replays the #2505 generated sessions. A driver of hand-picked fixtures
    /// stays loud: `screen_parity` and `emacs_parity_compare` run on the default, because a `:cd` in one of
    /// their fixtures is the fixture author's mistake (it would test the process's directory, not the
    /// session's), and it should fail there.
    #[must_use]
    pub fn arbitrary_keys(mut self) -> Headless {
        self.loud_cd = false;
        self
    }

    /// After a key: a `:cd` the pinned session refused is a test's mistake unless the keys are arbitrary.
    fn judge_cd(&mut self) {
        if let Some(target) = self.s.refused_cd.take() {
            assert!(
                !self.loud_cd,
                "a headless session refused `:cd {}`: the working directory is the test process's, \
                 which the other tests share; test `:cd` on the PTY `Editor` (tests/support), a process \
                 of its own (#2551)",
                target.display()
            );
        }
    }

    /// Use Vim's factory search case (`noignorecase`, `nosmartcase`) instead of ruse's shipped smartcase,
    /// for comparing against an oracle run with `-u NONE`. Applies to every buffer.
    #[must_use]
    pub fn vanilla_search_case(mut self) -> Headless {
        self.s.ed.ws.set_default_search_case(false, false);
        // Set before any key, so it is part of where a saved trace starts.
        if self.s.ed.recorded.is_empty() {
            self.s.start_options = self.s.ed.ws.focused().view.editing_options();
            self.s.start_registers = self.s.ed.ws.registers().filled();
        }
        self
    }

    /// Lay the screen out with `'cmdheight'` `rows` (RFC-0027 §1.1) before any key: 0 gives the windows
    /// nvim's `'laststatus'` 0 rows (all but the last), for an oracle captured that way.
    #[must_use]
    pub fn with_cmdheight(mut self, rows: i64) -> Headless {
        self.s.ui_opts.cmdheight = rows;
        self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
        self
    }

    /// Run `:set {args}` through ruse's own `:set` (the grammar of `input/set_cmd.rs` and its executor)
    /// before any key, for a parity fixture whose oracle ran the same options (#2165). Nothing reaches the
    /// command-line history or `":`. `Err` says what ruse does not apply ([`SetRefused`]). `args` is one
    /// `:set` line: a `|` in it is refused, not split. A `|` or an option ruse does not implement is refused
    /// before any option is set; on an error or a not-supported notice ([`SetRefused::Message`]) the
    /// arguments before it are already applied, as `:set` leaves them.
    pub fn set_options(&mut self, args: &str) -> Result<(), SetRefused> {
        if args.contains('|') {
            return Err(SetRefused::Bar(args.to_string()));
        }
        let line = crate::input::options::set::parse_set_command(&format!("set {args}"))
            .expect("`set` is the `:set` command");
        if let Some((_, text)) = line
            .args
            .iter()
            .find(|(a, _)| matches!(a, crate::input::options::set::SetArg::Unsupported(_)))
        {
            return Err(SetRefused::Unimplemented(text.trim_end().to_string()));
        }
        if self.stale {
            self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
            self.stale = false;
        }
        let serial = self.s.ed.status.serial();
        self.s.ex_set(line, &self.frame);
        // A bare `:set` of supported values gives no message: any message is an error or a notice that a
        // value was not applied.
        if self.s.ed.status.serial() != serial {
            return Err(SetRefused::Message(self.s.ed.status.text().to_string()));
        }
        self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
        Ok(())
    }

    /// Install `clipboard` as the system clipboard behind `"+`/`"*` (the binary installs the OS one).
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: ruse_core::MemClipboard) -> Headless {
        self.s.ed.ws.set_clipboard(Box::new(clipboard));
        self
    }

    /// Start the trace over from here, as a session that began with this document and these registers
    /// would: the document as it is now becomes the trace's starting one, the cursor goes to its start, and
    /// the options and the registers that hold a value are what a saved trace starts by writing (RFC-0020
    /// R4, R6). For checking the start of a trace that begins with registers already filled.
    pub fn restart_trace(&mut self) {
        self.stale = true;
        self.s.ed.ws.place_focused_cursor(ruse_core::BytePos(0));
        self.s.initial = self.s.ed.ws.focused().doc.text_arc();
        self.s.ed.recorded.clear();
        self.s.start_options = self.s.ed.ws.focused().view.editing_options();
        self.s.start_registers = self.s.ed.ws.registers().filled();
        self.s.trace_watch =
            crate::app::trace_check::TraceWatch::new(&self.s.ed.ws, &self.s.ed.files);
    }

    /// Apply `edits` (`(start, end, text)` byte edits) to the focused buffer the way a language server's
    /// formatting, rename, code action or completion edits are applied, through the same session path that
    /// records them in the trace (RFC-0020 R6), checked then applied as a server's are (D-093). No server
    /// runs headless, so this stands in for its response. Returns whether the batch applied.
    pub fn lsp_edits(&mut self, edits: &[(usize, usize, &str)]) -> bool {
        self.stale = true;
        let edits = edits
            .iter()
            .map(|&(s, e, t)| (ruse_core::BytePos(s), ruse_core::BytePos(e), t.to_string()))
            .collect();
        let ed = &mut self.s.ed;
        let recorded = &mut ed.recorded;
        let warns = crate::app::lsp_coordinator::Warns {
            files: &ed.files,
            read_only: &mut self.s.readonly,
        };
        crate::app::lsp_coordinator::apply_server_edits(
            edits,
            &mut ed.ws,
            warns,
            &mut ed.status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, recorded),
        )
    }

    /// Resize the terminal to `cols`x`rows`, as the binary sees a SIGWINCH: the next frame (a key or
    /// [`Headless::screen`]) lays the windows out at the new size (#2118).
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
        self.stale = true;
    }

    /// Run the frame work the event loop runs between keys (the render itself is skipped): a pass, and
    /// another while the post-render changed what the screen shows (INV-REPAINT), as the loop runs.
    /// The post-render's `Repaint` is matched, never dropped (the module's `let _ = writeln!` into a
    /// `String` keeps the lint to this function).
    #[deny(clippy::let_underscore_must_use)]
    fn settle(s: &mut Session, cols: u16, rows: u16) -> FrameCtx {
        loop {
            let frame = s.pre_frame(cols, rows);
            // The paint reparses the focused buffer's syntax tree, which the tree-aware indent reads
            // (#1142): over the ranges the paint queries, so a frame painted after it finds them cached.
            s.refresh_focused_syntax(&frame);
            match s.post_render(&frame) {
                Repaint::Now | Repaint::Soon => {}
                Repaint::Settled => return frame,
            }
        }
    }

    /// Feed one key event, then drain the keys it queued (a split Alt chord's tail, a macro replay), a
    /// painted frame's work before each: a pre-frame laid out as painted, the syntax refresh and the
    /// post-render. The binary's replay passes lay out unpainted and skip the refresh, painting only now
    /// and then (#2798).
    /// Keys after the session quit are ignored. Returns whether the session is still running.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if self.s.ed.quit {
            return false;
        }
        if self.stale {
            self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
            self.stale = false;
        }
        let mut flow = self.s.on_key(key, false, &self.frame);
        self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
        self.note_emsg();
        self.judge_cd();
        while flow == Flow::Continue {
            let Some((k, from_replay)) = self.s.next_queued() else {
                break;
            };
            self.replayed += u64::from(from_replay);
            flow = self.s.on_key(k, from_replay, &self.frame);
            self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
            self.note_emsg();
            self.judge_cd();
        }
        flow == Flow::Continue
    }

    /// Deliver a bracketed paste of `text`, as the binary does for a terminal's `CSI 200 ~ … CSI 201 ~`.
    /// Returns whether the session is still running.
    pub fn paste(&mut self, text: &str) -> bool {
        if self.s.ed.quit {
            return false;
        }
        if self.stale {
            self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
            self.stale = false;
        }
        let flow = self.s.on_paste(text, &self.frame);
        self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
        flow == Flow::Continue
    }

    /// Feed keys written in Vim notation (see [`parse_keys`]).
    pub fn keys(&mut self, notation: &str) -> &mut Headless {
        for k in parse_keys(notation) {
            self.key(k);
        }
        self
    }

    /// How many keys a macro replay (`@{reg}`, `@:`, `Q`) has fed through the session's queue, as the
    /// binary's loop reads them: the work a replay did, in keys. A `:normal`'s keys run inside its command
    /// and are not counted, though they spend the cap's budget ([`crate::input::keys::MACRO_KEY_CAP`]).
    #[must_use]
    pub fn replayed_keys(&self) -> u64 {
        self.replayed
    }

    /// The focused buffer's text (lossy UTF-8).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(self.s.ed.ws.focused().doc.bytes()).into_owned()
    }

    /// The focused buffer's bytes, as they are (not necessarily UTF-8).
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        self.s.ed.ws.focused().doc.bytes().to_vec()
    }

    /// The byte spans the focused pane paints as search matches (hlsearch / incsearch, or the `:s///c`
    /// match), over the whole buffer.
    #[must_use]
    pub fn search_highlights(&self) -> Vec<(usize, usize)> {
        let doc = &self.s.ed.ws.focused().doc;
        let bytes = doc.bytes();
        self.s.focus_highlights(
            &mut crate::syntax::highlight::CachedSearch::default(),
            doc.revision(),
            bytes,
            0..bytes.len(),
        )
    }

    /// The focused view's cursor, a byte offset.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.s.ed.ws.focused().view.cursor().0
    }

    /// The focused view's cursor as Neovim reports it: 1-based row, 0-based byte column.
    #[must_use]
    pub fn cursor_row_col(&self) -> (usize, usize) {
        let bytes = self.s.ed.ws.focused().doc.bytes();
        let off = self.cursor().min(bytes.len());
        let line_start = ruse_core::text::pos::line_start(bytes, ruse_core::BytePos(off)).0;
        let row = bytes[..off].iter().filter(|&&b| b == b'\n').count() + 1;
        (row, off - line_start)
    }

    /// The focused View's folds per line, as nvim's `foldclosed()`, `foldclosedend()` and `foldlevel()`
    /// report them: `[first, last, level]` with 1-based lines, `-1` for a line in no closed fold. The
    /// parity oracle records the same for a fixture that observes folds (#903).
    #[must_use]
    pub fn fold_lines(&self) -> Vec<[i64; 3]> {
        let bytes = self.s.ed.ws.focused().doc.bytes();
        let lines = crate::app::dispatch::line_count(bytes);
        let folds = self.folds();
        (0..lines)
            .map(|l| {
                let level = folds.iter().filter(|f| f.contains(l)).count() as i64;
                match crate::ui::window::folds::closed_range(folds, l) {
                    Some((s, e)) => [s as i64 + 1, e as i64 + 1, level],
                    None => [-1, -1, level],
                }
            })
            .collect()
    }

    /// The frame the binary would paint now, as a cell-grid golden (#905): the same gathering and
    /// painting as the event loop's ([`Session::with_frame_input`], [`crate::ui::render::paint_frame`]) at
    /// this session's size, on a terminal without graphics, with nothing written anywhere. See
    /// [`golden`] for the format. Painting lays out the message rows as the binary does, so it may page a
    /// long message as a frame would.
    #[deny(clippy::let_underscore_must_use)]
    pub fn screen(&mut self) -> String {
        loop {
            if self.stale {
                self.frame = Headless::settle(&mut self.s, self.cols, self.rows);
                self.stale = false;
            }
            let size = (self.cols, self.rows);
            let mut search = crate::syntax::highlight::CachedSearch::default();
            let mut doc_search = std::collections::HashMap::new();
            let mut image_files = crate::ui::image::files::ImageFiles::default();
            let state = crate::app::session::PaintState {
                cached_search: &mut search,
                doc_search: &mut doc_search,
                image_rows: 2,
                image_files: &mut image_files,
                graphics_on: false,
            };
            let painted = self
                .s
                .with_frame_input(&self.frame, state, size, |input, pager| {
                    crate::ui::render::paint_frame(input, pager, size)
                });
            // INV-REPAINT: the post-render after the paint, as the loop runs it; when it (or the gather's
            // ingest) changed what the screen shows, lay out and paint again, as the loop's next pass does.
            match self.s.post_render(&self.frame) {
                Repaint::Now | Repaint::Soon => self.stale = true,
                Repaint::Settled => return golden(&painted.screen, painted.caret, size),
            }
        }
    }

    /// Open the completion pum on one snippet item labelled `label` with the body `body`, as a server's
    /// completion reply would (#1017); `<CR>` then accepts it.
    #[cfg(test)]
    pub(crate) fn offer_snippet(&mut self, label: &str, body: &str) {
        self.offer(vec![crate::lsp::protocol::CompletionItem {
            label: label.to_string(),
            insert: body.to_string(),
            detail: None,
            snippet: true,
            documentation: None,
            additional: Some(Vec::new()),
            raw: serde_json::json!({"label": label}).into(),
            resolved: false,
        }]);
    }

    /// Open the completion pum on plain items `labels`, a complete list, as a server's reply would.
    #[cfg(test)]
    pub(crate) fn offer_words(&mut self, labels: &[&str]) {
        let item = |label: &&str| crate::lsp::protocol::CompletionItem {
            label: label.to_string(),
            insert: label.to_string(),
            detail: None,
            snippet: false,
            documentation: None,
            additional: Some(Vec::new()),
            raw: serde_json::json!({ "label": label }).into(),
            resolved: false,
        };
        self.offer(labels.iter().map(item).collect());
    }

    #[cfg(test)]
    fn offer(&mut self, items: Vec<crate::lsp::protocol::CompletionItem>) {
        let doc = self.s.ed.ws.focused_buffer();
        self.s.lsp.offer_for_test(items, doc);
    }

    /// Whether a snippet's tabstop session is active (#1017).
    #[cfg(test)]
    pub(crate) fn snippet_active(&self) -> bool {
        self.s.snippet_active()
    }

    /// The session itself, for a test that reads its caches (RFC-0039 R3's differential test).
    #[cfg(test)]
    pub(crate) fn session(&self) -> &Session {
        &self.s
    }

    /// The session itself, for a test that sets what only a config file sets (the Emacs variables).
    #[cfg(test)]
    pub(crate) fn session_mut(&mut self) -> &mut Session {
        self.stale = true;
        &mut self.s
    }

    /// The focused window's first line (0-based).
    #[must_use]
    pub fn topline(&self) -> usize {
        self.s.ed.ws.focused().view.top()
    }

    /// The focused View's folds (RFC-0037: each window has its own).
    #[must_use]
    pub fn folds(&self) -> &[crate::ui::window::folds::Fold] {
        crate::ui::window::folds::for_view(&self.s.folds, self.s.ed.ws.focused_view())
    }

    /// The folds of window `i` (tile order), focused or not (RFC-0037: each window has its own, and every
    /// shown window's are brought up to date each frame).
    #[must_use]
    pub fn window_folds(&self, i: usize) -> &[crate::ui::window::folds::Fold] {
        crate::ui::window::folds::for_view(&self.s.folds, self.s.ed.ws.window_view(i))
    }

    /// The whole-state invariant walker (#906): the workspace's, the session's folds — every fold set
    /// well formed over its buffer, and every fold anchor live in its document — and no session map
    /// naming a wiped buffer or a retired View (RFC-0040 R3).
    pub fn assert_invariants(&self) {
        self.s.ed.ws.assert_invariants();
        self.s.assert_fold_invariants();
        self.s.assert_no_retired_ids();
    }

    /// The editor-global register store.
    #[must_use]
    pub fn registers(&self) -> &ruse_core::RegisterStore {
        self.s.ed.ws.registers()
    }

    /// The focused view's Emacs mark, a byte offset.
    #[must_use]
    pub fn mark(&self) -> Option<usize> {
        self.s.ed.ws.focused().view.mark().map(|p| p.0)
    }

    /// The focused view's mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.s.ed.ws.focused().view.mode()
    }

    /// The status line's message.
    #[must_use]
    pub fn status(&self) -> &str {
        self.s.ed.status.text()
    }

    /// Whether the status line's message is an error (drawn as one; nvim's `v:errmsg` messages).
    #[must_use]
    pub fn status_is_error(&self) -> bool {
        self.s.ed.status.is_error()
    }

    /// The status line's flags after `[+]` (`[RO]`, `[latin1]`, `[large]`, …).
    #[must_use]
    pub fn status_flags(&self) -> String {
        self.s.status_flags()
    }

    /// The `:messages` history, oldest first (#1235).
    #[must_use]
    pub fn messages(&self) -> Vec<String> {
        self.s
            .ed
            .status
            .history()
            .last(None)
            .map(str::to_string)
            .collect()
    }

    /// The E-number of the last error message any key so far raised (`"E486"`), or `""` — Vim's
    /// `v:errmsg` reduced to its number, which is what the parity oracle records (#901).
    #[must_use]
    pub fn emsg(&self) -> &str {
        &self.emsg
    }

    /// Remember the E-number the status line's message carries (D-082), if it shows a numbered error.
    fn note_emsg(&mut self) {
        let vim_error = |code: Option<ruse_core::ErrorCode>| code.filter(|c| c.is_vim_error());
        // An error `:silent!` kept off the status line still counts (Vim's `v:errmsg`).
        if let Some(hidden) = self.s.silenced_error.take() {
            if let Some(code) = vim_error(hidden.code) {
                self.emsg = code.as_str().to_string();
            }
        }
        if let Some(code) = vim_error(self.s.ed.status.code()) {
            if code.as_str() != self.emsg {
                self.emsg = code.as_str().to_string();
            }
        }
    }

    /// Whether the session has quit (`:q`, `C-w q` on the last window, …).
    #[must_use]
    pub fn quit(&self) -> bool {
        self.s.ed.quit
    }

    /// Whether a key asked to suspend (`:suspend`, CTRL-Z, Emacs `C-z`; #988), clearing the request: there
    /// is no terminal here for the event loop to suspend.
    pub fn take_suspend(&mut self) -> bool {
        std::mem::take(&mut self.s.suspend)
    }

    /// The register `name` (`'"'` is the unnamed one) as `(text, kind)`; `kind` is `"charwise"`,
    /// `"linewise"` or `"blockwise"`, and an empty register is `("", "")`.
    #[must_use]
    pub fn register(&mut self, name: char) -> (String, &'static str) {
        let (bytes, kind) = self.register_bytes(name);
        (String::from_utf8_lossy(&bytes).into_owned(), kind)
    }

    /// [`Headless::register`] with the text's bytes as they are (not necessarily UTF-8).
    #[must_use]
    pub fn register_bytes(&mut self, name: char) -> (Vec<u8>, &'static str) {
        self.s
            .ed
            .ws
            .register_snapshot()
            .into_iter()
            .find(|(n, _, _)| *n == name)
            .map_or((Vec::new(), ""), |(_, kind, bytes)| {
                let kind = match kind {
                    RegKind::Charwise => "charwise",
                    RegKind::Linewise => "linewise",
                    RegKind::Blockwise => "blockwise",
                };
                (bytes, kind)
            })
    }

    /// Place the cursor at byte offset `pos` (clamped, snapped, sticky column seeded) — for homing a
    /// fixture's start point. The next key sees a fresh frame.
    pub fn set_cursor(&mut self, pos: usize) {
        self.s.ed.ws.set_focused_cursor(ruse_core::BytePos(pos));
        self.stale = true;
    }

    /// The workspace, for observations the accessors above do not cover.
    #[must_use]
    pub fn workspace(&self) -> &Workspace {
        &self.s.ed.ws
    }

    /// The workspace, mutably — for checks that act on the core directly after the keys (a full undo).
    /// The next key sees a fresh frame.
    pub fn workspace_mut(&mut self) -> &mut Workspace {
        self.stale = true;
        &mut self.s.ed.ws
    }

    /// The trace `:trace save` would write now: the starting options, then every recorded command
    /// (RFC-0020).
    #[must_use]
    pub fn trace(&self) -> ruse_core::Trace {
        ruse_core::Trace::record_with_options(
            &self.s.initial,
            &self.s.start_options,
            &self.s.start_registers,
            self.s.ed.recorded.clone(),
        )
    }

    /// The input engine, for observations the accessors above do not cover.
    #[must_use]
    pub fn engine(&self) -> &InputEngine {
        &self.s.engine
    }
}

/// Parse Vim key notation into the key events a legacy terminal delivers through crossterm.
///
/// Literal characters stand for themselves (an uppercase letter carries `SHIFT`, as crossterm reports
/// it). Bracketed names, case-insensitive: `<Esc>`, `<CR>`/`<Enter>`/`<Return>`, `<BS>`, `<Tab>`,
/// `<Space>`, `<lt>`, `<Del>`, `<Up>`/`<Down>`/`<Left>`/`<Right>`, `<Home>`/`<End>`, `<PageUp>`/`<PageDown>`, `<Insert>`, `<C-x>` (control),
/// `<M-x>`/`<A-x>` (meta, i.e. `ESC x`), `<S-Right>` (shift on a special key, as crossterm reports a
/// shifted arrow/`<Home>`/`<End>`), and combinations such as `<M-C-x>` or `<M-BS>`. Control keys
/// fold as the terminal folds them: `<C-Space>`/`<C-@>` is `CTRL-Space`, `<C-\>`/`<C-]>`/`<C-^>`/`<C-_>`
/// arrive as `CTRL-4`…`CTRL-7`, `<C-[>` is `Esc`, `<C-i>` is `Tab` and `<C-m>` is `Enter`. A `<` that does
/// not open a known name is a literal `<`.
///
/// # Panics
/// On a `<C-…>` or `<M-…>` name whose key has no legacy encoding.
#[must_use]
pub fn parse_keys(notation: &str) -> Vec<KeyEvent> {
    let chars: Vec<char> = notation.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            if let Some(len) = chars[i + 1..].iter().position(|&c| c == '>') {
                // `<C->>`-style names never occur; a name is at least one char.
                let name: String = chars[i + 1..i + 1 + len].iter().collect();
                if let Some(k) = named_key(&name) {
                    out.push(k);
                    i += len + 2;
                    continue;
                }
                // `<M->>`: the first `>` is the key itself, the second closes the name.
                if name.ends_with('-') && chars.get(i + len + 2) == Some(&'>') {
                    if let Some(k) = named_key(&format!("{name}>")) {
                        out.push(k);
                        i += len + 3;
                        continue;
                    }
                }
            }
        }
        out.push(plain(KeyCode::Char(chars[i])));
        i += 1;
    }
    out
}

/// A key with the modifiers crossterm reports for it unmodified: `SHIFT` on an uppercase letter.
fn plain(code: KeyCode) -> KeyEvent {
    let mods = match code {
        KeyCode::Char(c) if c.is_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::NONE,
    };
    KeyEvent::new(code, mods)
}

/// The base key of a bracketed name (`Esc`, `CR`, …), unmodified. A single char is a base key only
/// under a modifier (`<C-w>`): a bare `<a>` is not a key name, so it stays literal text.
fn base_key(name: &str, modified: bool) -> Option<KeyEvent> {
    let mut it = name.chars();
    if let (Some(c), None) = (it.next(), it.next()) {
        return modified.then(|| plain(KeyCode::Char(c)));
    }
    let code = match name.to_ascii_lowercase().as_str() {
        "esc" => KeyCode::Esc,
        "cr" | "enter" | "return" => KeyCode::Enter,
        "bs" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Char(' '),
        "lt" => KeyCode::Char('<'),
        "del" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "insert" => KeyCode::Insert,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        _ => return None,
    };
    Some(plain(code))
}

/// A bracketed name, with any `C-`/`M-`/`A-`/`S-` prefixes applied as a legacy terminal encodes them
/// (`S-` only on the special keys, which xterm reports with a modifier parameter: `<S-Up>`, `<S-CR>`).
fn named_key(name: &str) -> Option<KeyEvent> {
    let (mut ctrl, mut meta, mut shift, mut rest) = (false, false, false, name);
    loop {
        let lower = rest.get(..2).map(str::to_ascii_lowercase);
        match lower.as_deref() {
            Some("c-") if rest.len() > 2 => ctrl = true,
            Some("m-" | "a-") if rest.len() > 2 => meta = true,
            // Only a special key carries SHIFT this way; `<S-a>` stays unknown (a literal `<`).
            Some("s-") if rest.len() > 3 => shift = true,
            _ => break,
        }
        rest = &rest[2..];
    }
    let base = base_key(rest, ctrl || meta)?;
    let base = if shift && base.code == KeyCode::Tab {
        // A terminal sends `<S-Tab>` as `CSI Z`, which crossterm reports as BackTab.
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)
    } else if shift {
        KeyEvent::new(base.code, base.modifiers | KeyModifiers::SHIFT)
    } else {
        base
    };
    let key = if ctrl { control(base, name) } else { base };
    Some(if meta {
        KeyEvent::new(key.code, key.modifiers | KeyModifiers::ALT)
    } else {
        key
    })
}

/// `CTRL-` applied to `base` the way a legacy terminal encodes it and crossterm decodes the byte.
fn control(base: KeyEvent, name: &str) -> KeyEvent {
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    match base.code {
        KeyCode::Char(c) if c.is_ascii_alphabetic() => match c.to_ascii_lowercase() {
            'i' => plain(KeyCode::Tab),
            'm' => plain(KeyCode::Enter),
            l => ctrl(l),
        },
        KeyCode::Char(' ' | '@') => ctrl(' '),
        KeyCode::Char('[') => plain(KeyCode::Esc),
        KeyCode::Char('\\') => ctrl('4'),
        KeyCode::Char(']') => ctrl('5'),
        KeyCode::Char('^') => ctrl('6'),
        KeyCode::Char('_') => ctrl('7'),
        // xterm reports the modified cursor / editing keys with a modifier parameter (`CSI 1;5H`).
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageUp
        | KeyCode::PageDown => KeyEvent::new(base.code, base.modifiers | KeyModifiers::CONTROL),
        _ => panic!("<{name}> has no legacy terminal encoding"),
    }
}

/// A painted frame as reviewable text (#905): one line per screen row (`NN|` then its cells, a wide
/// glyph's right half left out, trailing blanks trimmed), the cursor (`caret row,col` or `caret hidden`),
/// then the styles: a legend of the non-default styles, each named by a letter in order of first use, and
/// for every row that has one, the row's cells as letters (`.` for the default style), one per character
/// of its text line.
fn golden(
    scr: &crate::screen::Screen,
    caret: crate::ui::render::Caret,
    (cols, rows): (u16, u16),
) -> String {
    use crate::screen::{CellStyle, Content};
    use std::fmt::Write;
    let mut out = String::new();
    let mut legend: Vec<CellStyle> = Vec::new();
    let mut style_rows: Vec<(u16, String)> = Vec::new();
    for r in 0..rows {
        let (mut text, mut marks) = (String::new(), String::new());
        for c in 0..cols {
            let cell = scr.cell(r, c);
            match &cell.content {
                Content::Continuation => continue,
                Content::Blank => text.push(' '),
                Content::Cluster(g) => text.push_str(g),
            }
            marks.push(if cell.style == CellStyle::default() {
                '.'
            } else {
                let i = legend
                    .iter()
                    .position(|s| *s == cell.style)
                    .unwrap_or_else(|| {
                        legend.push(cell.style);
                        legend.len() - 1
                    });
                char::from(b'a' + u8::try_from(i % 26).unwrap_or(0))
            });
        }
        let _ = writeln!(out, "{r:02}|{}", text.trim_end());
        let marks = marks.trim_end_matches('.').to_string();
        if !marks.is_empty() {
            style_rows.push((r, marks));
        }
    }
    match caret {
        crate::ui::render::Caret::At(r, c) => {
            let _ = writeln!(out, "caret {r},{c}");
        }
        crate::ui::render::Caret::Hidden => out.push_str("caret hidden\n"),
    }
    out.push_str("styles\n");
    for (i, s) in legend.iter().enumerate() {
        let mut parts = Vec::new();
        if s.fg != crossterm::style::Color::Reset {
            parts.push(format!("fg={:?}", s.fg));
        }
        if s.bg != crossterm::style::Color::Reset {
            parts.push(format!("bg={:?}", s.bg));
        }
        for (on, name) in [
            (s.bold, "bold"),
            (s.underline, "underline"),
            (s.italic, "italic"),
            (s.reverse, "reverse"),
            (s.dim, "dim"),
            (s.blink, "blink"),
            (s.conceal, "conceal"),
        ] {
            if on {
                parts.push(name.to_string());
            }
        }
        let letter = char::from(b'a' + u8::try_from(i % 26).unwrap_or(0));
        let _ = writeln!(out, "  {letter}: {}", parts.join(" "));
    }
    for (r, marks) in style_rows {
        let _ = writeln!(out, "{r:02}|{marks}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    /// #2551 merge gate: a headless `:cd` to a directory that exists never moves the process's working
    /// directory. Driven by arbitrary keys (the fuzzer's case) it is an error and no panic; in a test it
    /// panics after the key, the directory still unmoved. `:cd -` with no previous directory is E186.
    #[test]
    fn a_headless_cd_never_moves_the_process() {
        let here = std::env::current_dir().expect("the working directory");
        let there = here.parent().unwrap_or(&here).display().to_string();
        let mut h = Headless::vim("a\n").arbitrary_keys();
        assert_eq!(h.keys(":cd -<CR>").status(), "E186: No previous directory");
        h.keys(&format!(":cd {there}<CR>"));
        assert_eq!(h.status(), crate::app::session::CD_PINNED);
        assert_eq!(std::env::current_dir().ok(), Some(here.clone()));
        let loud = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Headless::vim("a\n").keys(&format!(":cd {there}<CR>"));
        }));
        assert!(loud.is_err(), "a test's headless `:cd` fails loudly");
        assert_eq!(std::env::current_dir().ok(), Some(here));
    }

    /// #778: `:diagnostics` lists where the stored diagnostics stand after the edits made since the
    /// publish, not where the server put them.
    #[test]
    fn the_diagnostics_list_shows_positions_that_followed_edits() {
        let mut h = Headless::with_size(Profile::Vim, "one\ntwo\n", 40, 10);
        let doc = h.workspace().focused_buffer();
        let params = serde_json::json!({"uri": "file:///a.rs", "diagnostics": [{
            "range": {"start": {"line": 1, "character": 1}, "end": {"line": 1, "character": 3}},
            "severity": 1, "message": "bad"
        }]});
        let s = &mut h.s;
        s.lsp.submit_publishes(
            &mut s.ed.ws,
            vec![(doc, params.into())],
            Vec::new(),
            &mut s.sched,
        );
        s.lsp.settle_diagnostics(&mut s.ed.ws, &mut s.sched);
        h.keys("ggOzero<Esc>:diagnostics<CR>");
        let screen = h.screen();
        assert!(
            screen.contains("3:2 [E] bad"),
            "the moved position:\n{screen}"
        );
        assert!(!screen.contains("2:2 [E] bad"), "{screen}");
    }

    /// #2428 (RFC-0051): both profiles' edits reach the carry the same way. A publish converts while the
    /// worker is held, "//" is typed above the first line and "X" at the start of the last, and the set
    /// lands where nvim 0.13.0 puts it (the RFC's P2): "aa" on line 1, "cc" on line 3, "ee" after "X".
    #[test]
    fn both_profiles_carry_a_set_through_each_edit_typed_during_its_conversion() {
        use crate::sched::{Output, TaskKind};
        for (profile, keys) in [
            (Profile::Vim, "O//<Esc>GIX<Esc>"),
            (Profile::Emacs, "//<CR><C-n><C-n><C-n><C-n>X"),
        ] {
            let mut h = Headless::with_size(profile, "aa\nbb\ncc\ndd\nee\n", 40, 10);
            let doc = h.workspace().focused_buffer();
            let (open, gate) = std::sync::mpsc::channel::<()>();
            let block = Box::new(move || {
                let _ = gate.recv();
                Output::JournalHash([0; 32])
            });
            let rev = h.workspace().focused().doc.revision();
            let s = &mut h.s;
            assert!(s
                .sched
                .submit(TaskKind::JournalHash, doc, rev, block)
                .is_some());
            let at = |l: u32| serde_json::json!({"start": {"line": l, "character": 0}, "end": {"line": l, "character": 2}});
            let params = serde_json::json!({"uri": "file:///a.rs", "diagnostics": [
                {"range": at(0), "severity": 1, "message": "L0"},
                {"range": at(2), "severity": 1, "message": "L2"},
                {"range": at(4), "severity": 1, "message": "L4"},
            ]});
            s.lsp.submit_publishes(
                &mut s.ed.ws,
                vec![(doc, params.into())],
                Vec::new(),
                &mut s.sched,
            );
            h.keys(keys);
            assert_eq!(h.text(), "//\naa\nbb\ncc\ndd\nXee\n", "{profile:?}");
            open.send(()).expect("the worker waits");
            let s = &mut h.s;
            s.lsp.settle_diagnostics(&mut s.ed.ws, &mut s.sched);
            let got: Vec<(usize, usize)> = s
                .lsp
                .diagnostics_for(doc)
                .iter()
                .map(|d| (d.start, d.end))
                .collect();
            assert_eq!(got, [(3, 5), (9, 11), (16, 18)], "{profile:?}");
        }
    }

    /// #1003: a window on a buffer with diagnostics shows its sign column, sign and underline when
    /// another buffer has the focus, as nvim's does (`'signcolumn'` auto).
    #[test]
    fn an_unfocused_window_shows_its_buffers_signs_and_underline() {
        let mut h = Headless::with_size(Profile::Vim, "one\ntwo\n", 20, 10);
        let doc = h.workspace().focused_buffer();
        h.keys(":split<CR>:enew<CR>");
        assert_ne!(h.workspace().focused_buffer(), doc);
        h.s.lsp.set_diagnostics(
            doc,
            vec![crate::lsp::Diag {
                start: 4,
                end: 7,
                severity: crate::lsp::model::Severity::Error,
                message: "bad".into(),
            }],
        );
        h.stale = true;
        let screen = h.screen();
        assert!(
            screen.contains("|  one\n") && screen.contains("|E two\n"),
            "the sign column and the sign:\n{screen}"
        );
        // Only that window shows the buffer, so an underlined cell is its diagnostic's.
        assert!(
            screen.lines().any(|l| l.contains("underline")),
            "an underlined style:\n{screen}"
        );
    }

    /// D-082: `emsg` is the E-number the message carries, also of one `:silent!` hid; a warning, an
    /// uncoded error and a report whose text starts with a number leave it as it was.
    #[test]
    fn emsg_reads_the_stored_code() {
        let mut h = Headless::vim("abc\n");
        h.keys(":silent! nosuchcmd<CR>");
        assert_eq!((h.status(), h.emsg()), ("", "E492"));
        h.keys(":set ro<CR>x");
        assert!(h.status().starts_with("W10:"), "{}", h.status());
        assert_eq!(h.emsg(), "E492");
        h.keys("/nomatch<CR>");
        assert_eq!(h.emsg(), "E486");
        h.s.ed.status.error("Interrupted");
        h.note_emsg();
        h.s.ed.status.info("E492: Not an editor command: x");
        h.note_emsg();
        assert_eq!(h.emsg(), "E486");
    }

    /// A macro replay's edits are recorded as `Macro`, typed ones, `.` and `:normal` as `UserInput`
    /// (INV-ORIGIN, #880), and the origin goes back to `UserInput` after the replay.
    #[test]
    fn macro_replay_edits_carry_the_macro_origin() {
        use ruse_core::TransactionOrigin::{Macro, UserInput};
        let mut h = Headless::vim("abcdefgh\n");
        h.keys("qaxq@a.:normal x<CR>2@a");
        assert_eq!(h.text(), "gh\n");
        let origins: Vec<_> = h
            .workspace()
            .focused()
            .doc
            .history()
            .creation_order()
            .into_iter()
            .filter_map(|(_, o, _)| o)
            .collect();
        assert_eq!(
            origins,
            [UserInput, Macro, UserInput, UserInput, Macro, Macro]
        );
        assert_eq!(h.workspace().origin(), UserInput);
    }

    /// #1182: a window on another, unchanged buffer keeps that buffer's line index across frames: one
    /// newline scan, not one per frame (it used to rebuild it in every viewport pass and every render).
    #[test]
    fn an_unfocused_pane_reuses_its_buffers_line_index() {
        let big: String = (0..200_000).map(|i| format!("line {i}\n")).collect();
        let mut h = Headless::vim(&big);
        h.keys(":vsplit<CR>:enew<CR>");
        let ws = h.workspace();
        let pane = (0..ws.window_count())
            .find(|&i| ws.pane(i).view.doc() != ws.focused_buffer())
            .expect("two buffers shown");
        let other = ws.pane(pane).view.doc();
        let builds = |h: &Headless| {
            let rev = h.s.ed.ws.pane(pane).doc.revision();
            h.s.pane_idx.get(other, rev).map(|ix| ix.builds())
        };
        assert_eq!(builds(&h), Some(1));
        h.keys("ihello<Esc>").keys(&"hl".repeat(100));
        assert_eq!(builds(&h), Some(1), "no rebuild over 206 frames");
        // An edit there, made from the other window, is one rebuild when it is shown unfocused again.
        h.keys("<C-w>wx<C-w>w").keys("hlhl");
        assert_eq!(builds(&h), Some(1));
    }

    #[test]
    fn notation_decodes_like_a_legacy_terminal() {
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(
            parse_keys("aZ<Esc><cr><C-w><C-\\><M-x><M-<><M->><lt><BS><C-Space>"),
            vec![
                k(KeyCode::Char('a'), none),
                k(KeyCode::Char('Z'), KeyModifiers::SHIFT),
                k(KeyCode::Esc, none),
                k(KeyCode::Enter, none),
                k(KeyCode::Char('w'), ctrl),
                k(KeyCode::Char('4'), ctrl),
                k(KeyCode::Char('x'), KeyModifiers::ALT),
                k(KeyCode::Char('<'), KeyModifiers::ALT),
                k(KeyCode::Char('>'), KeyModifiers::ALT),
                k(KeyCode::Char('<'), none),
                k(KeyCode::Backspace, none),
                k(KeyCode::Char(' '), ctrl),
            ]
        );
        assert_eq!(
            parse_keys("<M-BS><C-i><x<a>"),
            vec![
                k(KeyCode::Backspace, KeyModifiers::ALT),
                k(KeyCode::Tab, none),
                k(KeyCode::Char('<'), none),
                k(KeyCode::Char('x'), none),
                k(KeyCode::Char('<'), none),
                k(KeyCode::Char('a'), none),
                k(KeyCode::Char('>'), none),
            ]
        );
    }

    #[test]
    fn a_key_reaches_the_buffer_through_the_session() {
        let mut h = Headless::vim("one\ntwo\nthree\n");
        h.keys("jdd");
        assert_eq!(h.text(), "one\nthree\n");
        assert_eq!(h.mode(), Mode::Normal);
        h.keys("ix<Esc>");
        assert_eq!(h.text(), "one\nxthree\n");
        assert_eq!(h.cursor_row_col(), (2, 0));
    }

    #[test]
    fn a_macro_replays_through_the_session_a_frame_per_key() {
        let mut h = Headless::vim("a\nb\nc\n");
        h.keys("qqA!<Esc>jq2@q");
        assert_eq!(h.text(), "a!\nb!\nc!\n");
    }

    #[test]
    fn quit_stops_the_session() {
        let mut h = Headless::vim("x\n");
        h.keys(":q<CR>");
        assert!(h.quit());
        h.keys("dd");
        assert_eq!(h.text(), "x\n", "keys after quit are ignored");
    }

    /// #1536: Visual `1gj` moves one screen row down a wrapped line and leaves no count pending, as
    /// nvim v0.12.6 does: (2,3) to (2,83), still in Visual, and the following `2x` deletes two chars
    /// (a leaked `1` would make it `12x`).
    #[test]
    fn visual_count_gj_leaves_no_pending_count() {
        let words: Vec<String> = (0..30).map(|i| format!("word{i:02}")).collect();
        let long = words.join(" ");
        let mut h = Headless::vim(&format!("first\n{long}\nlast line\n"));
        h.keys("j3lv1gj");
        assert_eq!(
            h.mode(),
            Mode::Visual {
                kind: ruse_core::SelectKind::Charwise
            }
        );
        assert_eq!(h.cursor_row_col(), (2, 83));
        assert_eq!(
            (h.engine().screen_count(), h.engine().pending()),
            (0, crate::input::Pending::Base)
        );
        h.keys("<Esc>2x");
        let want = format!("{}{}", &long[..83], &long[85..]);
        assert_eq!(h.text(), format!("first\n{want}\nlast line\n"));
    }
}
