//! The Ex commands that run a shell or read from outside the buffer (#1500): `:r`, `:{range}!`,
//! `:!` and `:terminal`.

#[cfg(unix)]
use ruse_core::{ExCmd, LineAddr, SubRange};

#[cfg(unix)]
use crate::app::dispatch::{lines_outcome, run_ex};
use crate::app::session::{read_text, with_shell_failure, Editing, FrameCtx, Session, Step};
use crate::input::ReadSource;
use crate::persist;
#[cfg(unix)]
use crate::vterm::buffer as term_buffer;

impl Session {
    /// `:[addr]r {file}` / `:[addr]r !{cmd}` — read a file's contents (pure IO) or a shell
    /// command's stdout below the addressed line. The read is IMPURE (fs / process) and stays in
    /// the frontend; core only splices the resulting bytes. The cursor lands on the
    /// FIRST inserted line for a file read, the LAST for a command read (nvim v0.12.4 quirk).
    pub(in crate::app::session) fn ex_read(&mut self, addr: LineAddr, source: ReadSource) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            ..
        } = self;
        match source {
            ReadSource::File(path) => match persist::read_file(std::path::Path::new(&path)) {
                Ok(raw) => {
                    // Strip the read file's own BOM / CRLF as opening it would; the target
                    // buffer's format is applied on save (#860).
                    let clean = persist::encoding::FileFormat::normalize(&raw);
                    let n = read_text(ws, recorded, addr, clean.to_vec(), false);
                    let size = files.shortmess.lines_bytes(n, raw.len());
                    // nvim's `readfile` gives it in place: `t` cuts it first, `T` what is left (#2579).
                    status.give(
                        crate::app::messages::Msg::echo(format!("\"{path}\" {size}")).in_place(),
                    );
                }
                Err(e) => {
                    crate::observe::log::open_failed("read", std::path::Path::new(&path), &e);
                    status.error(format!("E484: can't open {path}: {e}"));
                }
            },
            ReadSource::Command(cmd) => match crate::platform::shell::read(&files.shell, &cmd) {
                Ok(out) => {
                    let n = read_text(ws, recorded, addr, out.text.clone().into_bytes(), true);
                    let lines = if n == 1 {
                        "1 more line".to_string()
                    } else {
                        format!("{n} more lines")
                    };
                    status.info(with_shell_failure(&out, lines));
                }
                Err(e) => status.error(e.to_string()),
            },
        }
    }

    /// `:{range}!{cmd}` — FILTER: pipe the range's lines through the shell command and replace
    /// them with its output. Pull the range text out FIRST (read-only), shell out, then splice.
    /// As in nvim the output (stdout + stderr) replaces the range even when the command fails,
    /// and the status line says `shell returned {n}` (#861).
    pub(in crate::app::session) fn ex_filter(&mut self, range: SubRange, cmd: String) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            ..
        } = self;
        match ws.range_text(range) {
            Some(input) => match crate::platform::shell::filter(&files.shell, &cmd, {
                // The range's last line goes out as the file ends it (nvim: `:%!od -c` of `a\nb`
                // without `'eol'` reads three bytes, RFC-0024 §3).
                if crate::app::file_cmds::reaches_last_line(ws, range) {
                    let fmt = crate::app::file_cmds::buffer_format(files, ws.focused_buffer());
                    files.write.lines_out(&input, fmt)
                } else {
                    &input
                }
            }) {
                Ok(out) => {
                    // Recorded with the filter's output as data: replay never runs the command.
                    let (first, last) = ws.resolve_range(range);
                    let ex = ExCmd::FilterReplace {
                        first,
                        last,
                        bytes: out.raw.clone(),
                    };
                    let n = lines_outcome(&run_ex(ex, ws, recorded));
                    let lines = if n <= 1 {
                        String::new()
                    } else {
                        format!("{n} lines filtered")
                    };
                    status.info(with_shell_failure(&out, lines));
                }
                Err(e) => status.error(e.to_string()),
            },
            None => status.error("E749: empty buffer"),
        }
    }

    /// `:terminal [{cmd}]` (F-011): spawn `{cmd}` through `'shell'` `'shellcmdflag'`, or `'shell'` alone
    /// (#628), in a new PTY-backed buffer named as nvim names it, sized to the focused window, and enter
    /// Terminal mode. Unix-only.
    pub(in crate::app::session) fn ex_terminal(&mut self, cmd: Option<String>, frame: &FrameCtx) {
        let Session {
            ed,
            terminals,
            sched,
            ..
        } = self;
        let cols = frame.cols;
        let text_rows = frame.text_rows;
        let rects = &frame.rects;
        #[cfg(unix)]
        {
            let argv = match ed.files.shell.argv(cmd.as_deref()) {
                Ok(argv) => argv,
                Err(e) => return ed.status.error(e.to_string()),
            };
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            let rect = rects.get(ed.ws.focus());
            let cols = rect.map_or(cols, |r| r.w).max(1);
            let rows = rect.map_or(text_rows, |r| r.h).max(1);
            // The PTY reader and writer run as this terminal's scheduler lanes (RFC-0038), registered once
            // the buffer that owns them exists; its wipe trips their token.
            let pump = sched.pump();
            match term_buffer::Terminal::spawn(&argv, rows, cols, pump.clone()) {
                Ok(mut term) => {
                    // A new terminal's 'scrollback' is the global value (-1: 10000), as nvim's (#1847).
                    term.set_scrollback(ed.files.scrollback.for_new_terminal());
                    if cmd.is_none() {
                        term.set_plain_shell(exec_argv_line(&argv));
                    }
                    // nvim names a plain `:terminal` by the program exec ran alone, not by the whole
                    // `'shell'` (#1832); with a command, by the command as typed.
                    let shown = cmd
                        .clone()
                        .unwrap_or_else(|| exec_argv_line(&argv[..argv.len().min(1)]));
                    let name = term_name(term.pid(), &shown);
                    let id = ed.ws.add_buffer_of(
                        ruse_core::BufferKind::Terminal,
                        Vec::new(),
                        Some(name),
                    );
                    // nvim's terminal buffer is `'nomodifiable'`: Terminal-Normal reads it only (#1007).
                    if let Some(mut doc) = ed.ws.document_mut(id) {
                        doc.set_modifiable(false);
                    }
                    ed.ws.focus_buffer(id);
                    terminals.insert(id, term);
                    sched.register_pty(id, &pump);
                    ed.step(Step::Terminal);
                    ed.status.echo("terminal started (CTRL-\\ CTRL-N to leave)");
                }
                Err(e) => ed.status.error(format!("E: cannot start terminal: {e}")),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = cmd;
            ed.status
                .error("terminal is not supported on this platform");
        }
    }

    /// Close each terminal whose shell exited cleanly (#1818), as nvim's default `TermClose` handler does
    /// for a `:terminal` started without a command (`nvim --clean`, v0.12.6): the windows showing it
    /// close, except the last one, which shows the alternate buffer (or the next one, or a new empty
    /// one) instead, and the buffer goes. A non-zero exit, a terminal started with a command, or a
    /// `'shell'` changed since keeps the buffer with its `[Process exited N]` notice.
    #[cfg(unix)]
    pub(in crate::app::session) fn close_exited_terminals(&mut self) {
        let shell = &self.ed.files.shell.program;
        let done: Vec<_> = self
            .terminals
            .iter()
            .filter(|(_, t)| t.closes_on_exit(shell))
            .map(|(id, _)| *id)
            .collect();
        // The terminals and their highlighters go with the lifecycle drain (RFC-0040 R3).
        for id in done {
            self.ed.ws.close_windows_showing(id);
            self.ed.ws.remove_buffer(id);
        }
    }

    /// `:!{cmd}` — run the command and show its output below the typed command line, from its end, as
    /// nvim shows it (RFC-0027 §3, §4.1); NO buffer change.
    pub(in crate::app::session) fn ex_shell(&mut self, cmd: String) {
        let Session {
            ed: Editing { files, status, .. },
            ..
        } = self;
        match crate::platform::shell::capture(&files.shell, &cmd) {
            Ok(out) => status.shell_output(out.rows()),
            Err(e) => status.error(e.to_string()),
        }
    }
}

/// nvim's terminal buffer name, `term://{cwd}//{pid}:{cmd}`, the working directory with the home directory
/// written `~` (`:help terminal-start`). `{cmd}` is the command as typed, or without one the shell's
/// program as exec found it on `PATH` (nvim 0.12.6: `'shell'` `sh -l` names it `:/bin/sh`, #1832).
#[cfg(unix)]
fn term_name(pid: u32, cmd: &str) -> String {
    let cwd = std::env::current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    let cwd = crate::input::home_relative(&cwd).unwrap_or(cwd);
    format!("term://{cwd}//{pid}:{cmd}")
}

/// `argv` as nvim records a job's argv (#1818): `argv[0]` looked up on `PATH` as `execvp` finds it (left
/// as is when it holds a `/` or is not found), the words joined with spaces. nvim's `TermClose` default
/// compares this with `'shell'`, so `'shell'` names the program by the path exec ran.
#[cfg(unix)]
fn exec_argv_line(argv: &[&str]) -> String {
    use std::os::unix::fs::PermissionsExt;
    let Some((&prog, rest)) = argv.split_first() else {
        return String::new();
    };
    let found = (!prog.contains('/') && !prog.is_empty())
        .then(|| std::env::var_os("PATH"))
        .flatten()
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(prog))
                .find(|p| {
                    std::fs::metadata(p)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        });
    let first = found.map_or_else(|| prog.to_owned(), |p| p.to_string_lossy().into_owned());
    std::iter::once(first.as_str())
        .chain(rest.iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// #1818: a plain `:terminal` whose shell exits 0 closes, as in nvim 0.12.6 (`nvim --clean`, probed with
/// `'shell'` set to `true`'s path): its windows close but the last, which shows the alternate buffer, and
/// the buffer goes. A failed shell, a command, or a `'shell'` that does not name the path exec ran keeps it.
#[cfg(all(test, unix))]
mod terminal_close_tests {
    use super::exec_argv_line;
    use crate::headless::Headless;
    use std::time::{Duration, Instant};

    /// `true`'s and `false`'s paths, as exec finds them on `PATH`.
    fn path_of(prog: &str) -> Option<String> {
        let line = exec_argv_line(&[prog]);
        line.starts_with('/').then_some(line)
    }

    /// Start `:terminal{arg}` under `'shell'` `shell`, from a buffer `a` with a split if `split`, then wait
    /// for the child to exit and run a frame after it. The buffers each window shows, and
    /// whether the terminal buffer is still there.
    fn run(shell: &str, arg: &str, split: bool) -> (Vec<String>, bool) {
        let mut h = Headless::vim("a\n");
        h.keys(&format!(":set shell={shell}<CR>"));
        if split {
            h.keys(":split<CR>");
        }
        let start_doc = h.workspace().focused_buffer();
        h.keys(&format!(":terminal{arg}<CR>"));
        assert!(h.status().contains("terminal started"), "{}", h.status());
        // The frame after the key may already have closed it: a terminal then has the next buffer id.
        let term = h
            .workspace()
            .buffers()
            .iter()
            .map(|b| b.id)
            .find(|&id| id != start_doc);
        let live =
            |h: &Headless| term.is_some_and(|t| h.workspace().buffers().iter().any(|b| b.id == t));
        if live(&h) {
            h.keys("<C-\\><C-n>");
        }
        // Wait for the child's exit itself (bounded by a hang guard), then run one more frame, which is
        // where an exited terminal closes or stays. A 3 s window stood in for the exit: under load it made a
        // kept terminal pass without its exit seen (#2297).
        let exited = |h: &Headless| {
            term.and_then(|t| h.session().terminals.get(&t))
                .is_none_or(|x| !x.is_running())
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !exited(&h) {
            assert!(
                Instant::now() < deadline,
                "the terminal's child never exited"
            );
            std::thread::sleep(Duration::from_millis(20));
            h.keys("<Esc>");
        }
        h.keys("<Esc>");
        let ws = h.workspace();
        let shown = ws
            .window_buffers()
            .iter()
            .map(|&d| {
                if d == start_doc {
                    "a"
                } else if Some(d) == term {
                    "term"
                } else {
                    "other"
                }
                .to_owned()
            })
            .collect();
        (shown, live(&h))
    }

    #[test]
    fn a_clean_exit_closes_a_plain_terminal_and_shows_the_alternate() {
        let Some(t) = path_of("true") else { return };
        let (shown, kept) = run(&t, "", false);
        assert!(!kept, "the terminal buffer stayed");
        assert_eq!(shown, vec!["a"], "the window shows the alternate buffer");
    }

    #[test]
    fn a_clean_exit_closes_the_terminals_split() {
        let Some(t) = path_of("true") else { return };
        let (shown, kept) = run(&t, "", true);
        assert!(!kept);
        assert_eq!(shown, vec!["a"], "the terminal's window closed");
    }

    /// RFC-0040 R4 (#945): `:terminal` makes a `Terminal` buffer, and Terminal-Normal's snapshot of its
    /// lines keeps the kind; the buffer it started from stays `Normal`.
    #[test]
    fn a_terminal_buffer_is_of_kind_terminal() {
        use ruse_core::BufferKind;
        let Some(sh) = path_of("sh") else { return };
        let mut h = Headless::vim("a\n");
        let start = h.workspace().focused_buffer();
        h.keys(&format!(":set shell={sh}<CR>:terminal<CR>"));
        assert!(h.status().contains("terminal started"), "{}", h.status());
        let ws = h.workspace();
        assert_ne!(ws.focused_buffer(), start);
        assert_eq!(ws.focused().doc.kind(), BufferKind::Terminal);
        h.keys("<C-\\><C-n>");
        assert_eq!(h.workspace().focused().doc.kind(), BufferKind::Terminal);
        assert_eq!(
            h.workspace().document(start).map(ruse_core::Document::kind),
            Some(BufferKind::Normal)
        );
    }

    #[test]
    fn a_failed_shell_keeps_its_terminal() {
        let Some(f) = path_of("false") else { return };
        let (shown, kept) = run(&f, "", false);
        assert!(kept, "exit 1 closed the terminal");
        assert_eq!(shown, vec!["term"]);
    }

    #[test]
    fn a_terminal_with_a_command_stays_after_a_clean_exit() {
        let Some(sh) = path_of("sh") else { return };
        let (shown, kept) = run(&sh, " true", false);
        assert!(kept, ":terminal true closed");
        assert_eq!(shown, vec!["term"]);
    }

    /// nvim compares `'shell'` with the argv exec ran, whose `argv[0]` it looked up on `PATH`: `true` as
    /// `'shell'` keeps the terminal, `/usr/bin/true` closes it.
    #[test]
    fn a_shell_named_without_its_path_keeps_its_terminal() {
        if path_of("true").is_none() {
            return;
        }
        let (shown, kept) = run("true", "", false);
        assert!(kept);
        assert_eq!(shown, vec!["term"]);
    }

    /// The name of the terminal `:terminal{arg}` opens under `'shell'` `shell` (escaped for `:set`).
    fn name_of(shell: &str, arg: &str) -> String {
        let mut h = Headless::vim("a\n");
        h.keys(&format!(":set shell={shell}<CR>"));
        h.keys(&format!(":terminal{arg}<CR>"));
        let ws = h.workspace();
        ws.buffer_name(ws.focused_buffer())
            .unwrap_or_default()
            .to_owned()
    }

    /// #1832, nvim 0.12.6 (`nvim --clean`, `:echo bufname()`): a plain `:terminal` is named by the
    /// shell's program as exec found it, without its arguments: `'shell'` `sleep 30` and `/bin/sleep 30`
    /// both give `:/bin/sleep` (on macOS). A command keeps the command as typed.
    #[test]
    fn a_plain_terminal_is_named_by_the_resolved_program_alone() {
        let Some(sleep) = path_of("sleep") else {
            return;
        };
        for shell in ["sleep\\ 30".to_owned(), format!("{sleep}\\ 30")] {
            let name = name_of(&shell, "");
            assert!(name.ends_with(&format!(":{sleep}")), "{shell}: {name}");
        }
        let name = name_of(&format!("{sleep}\\ 30"), " sleep 30");
        assert!(name.ends_with(":sleep 30"), "{name}");
    }
}
