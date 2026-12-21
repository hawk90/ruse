//! Synchronous shell-out helpers for the `:r !{cmd}` read, the `:{range}!{cmd}` filter, the `:w !{cmd}` pipe
//! and the `:!{cmd}` run. These ex commands BLOCK in Vim too, so the editor thread waits for the shell (spawn
//! `'shell' 'shellcmdflag' "cmd"`, optionally feed stdin, capture output). LOCAL process only: no network, no
//! long-lived task. [`Shell`] holds the shell options (#628, #1815) and builds the argv, for the `:terminal`
//! PTY too.
//!
//! With `'noshelltemp'` (nvim's default) stdout and stderr share one pipe, so a failing command's message
//! reaches the buffer or status line instead of vanishing (#861); nvim reads both streams there too and
//! ignores `'shellredir'`. With `'shelltemp'` the `:r !` read and the filters send their output to a temp
//! file through `'shellredir'`, and a filter and `:w !` read their input from one (nvim's
//! `make_filter_cmd`, #1815); what the command still writes to the pipe is shown, not read.
//!
//! The wait can be cancelled (#855, scheduler.md §8): while the shell runs, the editor thread polls the
//! user-interrupt checkpoint ([`ruse_core::interrupt::breakcheck`], CTRL-C in the TUI). On an interrupt the
//! shell's whole process group (it runs in its own session, so its own group with no controlling terminal:
//! a read of `/dev/tty` fails at once, as in nvim, #1837) gets `SIGTERM`, then `SIGKILL` if it is still there
//! after 2 s, as in nvim (#1748), and is reaped ([`crate::child::reap::SHELL`]). Unlike nvim, a group member
//! that outlives the shell (one that ignores `SIGTERM`) is SIGKILLed when the grace runs out, without the
//! cancel waiting for it ([`crate::child::reap::end_group`], #1787). A cancelled filter or `:r !` read keeps what
//! the command wrote before it was stopped, as nvim's `do_filter` does (#1747): through a pipe, exactly the
//! bytes in it once the shell is gone (plus one reap poll of at most 2 ms), taken at once, whatever the
//! reader thread has got to, and nothing a surviving group member writes after that (#2507), as nvim: what
//! such a member writes before the shell exits (up to the 2 s grace if the shell traps `SIGTERM`) is
//! kept; under `'shelltemp'`, the output file as it is then. A filter's lines are replaced by that
//! partial output (removed when there was none), one undo step brings them back, and the interrupt is
//! taken, as `do_filter` resets `got_int`, so a macro or `:g` running the filter goes on.
//! `:!` and `:w !` return [`ShellError::Interrupted`] and leave the interrupt raised. The captured
//! output is bounded too: past [`MAX_OUTPUT`] the command is killed and its output kept up to the cap,
//! reported as truncated; a filter, whose output replaces lines, refuses a truncated result instead.
//!
//! Unix-only for now. On other platforms the helpers return an error so the caller can surface
//! it on the status line rather than silently doing nothing (Windows `cmd /C` is a documented follow-up).

use std::fmt;
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::process::{Command, Stdio};

/// The most output a shell command may hand back to `:!`, `:r !` or `:w !`: past it the command is killed
/// and what it wrote up to the cap is kept, marked [`ShellOutput::truncated`].
pub const MAX_OUTPUT: usize = 4 << 20;

/// A filter may write this many times its input (when that is more than [`MAX_OUTPUT`]): its output
/// replaces the lines, so a large buffer through `sort` or `xxd` must still fit.
const FILTER_GROWTH: usize = 8;

/// Why a shell-out failed (D-041: a typed error, never `Result<_, String>`). Its [`fmt::Display`] renders the
/// status-line message the ex commands show (Vim's `E485` for a spawn failure).
#[derive(Debug)]
pub enum ShellError {
    /// The shell (`sh`) process could not be spawned.
    Spawn(std::io::Error),
    /// Waiting for the shell to finish / capturing its output failed.
    Wait(std::io::Error),
    /// The user interrupted a `:!` or `:w !` command (CTRL-C); it was killed.
    Interrupted,
    /// A filter wrote more than its output limit (bytes); it was killed and the lines were left alone.
    TooLarge(usize),
    /// Shell commands are not supported on this (non-unix) platform yet.
    Unsupported,
    /// `'shell'` is empty (nvim's E91), so there is no program to run.
    NoShell,
    /// `'shelltemp'`: the temp directory or the input file could not be made (nvim's E482).
    TempFile(std::io::Error),
    /// `'shelltemp'`: the command left no output file to read (nvim's E485, e.g. a `'shellredir'` that
    /// does not write to it); nothing was changed.
    NoOutputFile(std::path::PathBuf),
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShellError::Spawn(e) => write!(f, "E485: cannot run shell: {e}"),
            ShellError::Wait(e) => write!(f, "E485: shell wait failed: {e}"),
            ShellError::Interrupted => f.write_str("Interrupted"),
            ShellError::TooLarge(limit) => write!(
                f,
                "E485: filter output over {} MiB, buffer unchanged",
                limit >> 20
            ),
            ShellError::Unsupported => {
                write!(f, "shell commands are not supported on this platform")
            }
            ShellError::NoShell => f.write_str("E91: 'shell' option is empty"),
            ShellError::TempFile(e) => write!(f, "E482: Can't create temp file: {e}"),
            ShellError::NoOutputFile(p) => write!(f, "E485: Can't read file {}", p.display()),
        }
    }
}

impl std::error::Error for ShellError {}

/// `'shellcmdflag'`'s default (nvim's on Unix).
pub const DEFAULT_CMDFLAG: &str = "-c";

/// The shell options (#628, #1815): `'shell'`, the program every shell-out and `:terminal` runs, and
/// `'shellcmdflag'`, the flag that hands it a command, both split into words the way nvim's
/// `shell_build_argv` splits them (so `'shell'` may carry arguments, `:set shell=bash\ -l`); the quoting
/// that wraps the command (`'shellquote'`, `'shellxquote'`, `'shellxescape'`); and whether the `:r !` read,
/// `:w !` and the filters go through temp files (`'shelltemp'`), the output one written through
/// `'shellredir'`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// `'shell'` as set.
    pub program: String,
    /// `'shellcmdflag'` as set.
    pub cmdflag: String,
    /// `'shellquote'`: put on both sides of an Ex shell-out's command, inside the temp-file redirection.
    pub quote: String,
    /// `'shellxquote'`: put around the whole command line every argv hands the shell, the redirection and
    /// `:terminal {cmd}` included; `(` closes with `)`, `"(` with `)"`.
    pub xquote: String,
    /// `'shellxescape'`: with `'shellxquote'` `(`, each of these characters gets a `^` before it.
    pub xescape: String,
    /// `'shellredir'`: how the output reaches the temp file under `'shelltemp'` (`%s` is the file name).
    pub redir: String,
    /// What `:set srr&` restores: the value `'shellredir'` was given from `'shell'` at startup.
    pub redir_default: String,
    /// `'shelltemp'`: temp files instead of pipes for the `:r !` read, `:w !` and the filters.
    pub temp: bool,
}

impl Default for Shell {
    /// nvim's defaults: `$SHELL`, or `sh` when it is unset or empty, and `-c`, with `'shellredir'`
    /// following from that `'shell'`.
    fn default() -> Shell {
        Shell::new(default_program(), DEFAULT_CMDFLAG)
    }
}

/// `'shell'`'s default: `$SHELL`, or `sh` when it is unset or empty (nvim).
#[must_use]
pub fn default_program() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "sh".to_string())
}

/// The shell's name as nvim's `invocation_path_tail` reads it from `'shell'`: up to the first space, after
/// the last `/`.
fn shell_name(program: &str) -> &str {
    let word = program.split(' ').next().unwrap_or_default();
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether the shell name `name` is `want`, compared as nvim's `path_fnamecmp` compares file names:
/// without case on macOS and Windows, where `'fileignorecase'` is on by default.
fn names_match(name: &str, want: &str) -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        name.eq_ignore_ascii_case(want)
    } else {
        name == want
    }
}

/// `'shellredir'`'s default for `'shell'` `program`, as nvim gives it at startup (probed with v0.12.6):
/// `>&` for csh and tcsh, `>%s 2>&1` (stderr too) for the Bourne-like shells and fish, else `>`.
#[must_use]
pub fn default_redir(program: &str) -> &'static str {
    const BOURNE: [&str; 10] = [
        "sh", "ksh", "mksh", "pdksh", "zsh", "zsh-beta", "bash", "fish", "ash", "dash",
    ];
    let name = shell_name(program);
    if ["csh", "tcsh"].iter().any(|n| names_match(name, n)) {
        ">&"
    } else if BOURNE.iter().any(|n| names_match(name, n)) {
        ">%s 2>&1"
    } else {
        ">"
    }
}

/// The redirection nvim's `append_redir` appends for the output file `file`, after a space: `'shellredir'`
/// as a format, `%s` the file name and `%%` a `%`, when it holds `%s`; else `'shellredir'`, a space and
/// the name.
fn redirect(redir: &str, file: &str) -> String {
    let mut out = String::from(" ");
    let mut has_item = false;
    let mut chars = redir.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('%', Some('s')) => {
                chars.next();
                out.push_str(file);
                has_item = true;
            }
            ('%', Some('%')) => {
                chars.next();
                out.push('%');
            }
            _ => out.push(c),
        }
    }
    if has_item {
        out
    } else {
        format!(" {redir} {file}")
    }
}

impl Shell {
    /// `program` and `cmdflag`, with the other options at nvim's defaults for that `'shell'`.
    #[must_use]
    pub fn new(program: impl Into<String>, cmdflag: impl Into<String>) -> Shell {
        let program = program.into();
        let redir = default_redir(&program).to_string();
        Shell {
            program,
            cmdflag: cmdflag.into(),
            quote: String::new(),
            xquote: String::new(),
            xescape: String::new(),
            redir_default: redir.clone(),
            redir,
            temp: false,
        }
    }

    /// Give `'shellredir'`, and what `:set srr&` restores, the default of the current `'shell'`, as nvim
    /// does once its startup files have run (unless they set `'shellredir'` themselves).
    pub fn derive_redir(&mut self) {
        let redir = default_redir(&self.program);
        redir.clone_into(&mut self.redir_default);
        redir.clone_into(&mut self.redir);
    }

    /// The argv that runs `cmd`, as nvim's `shell_build_argv`: the words of `'shell'`, then, with a
    /// command, the words of `'shellcmdflag'` and the command as ONE argument, in `'shellxquote'`
    /// ([`Shell::xquoted`]). `None` runs the shell alone (`:terminal` with no command).
    ///
    /// # Errors
    /// [`ShellError::NoShell`] when `'shell'` holds no word (nvim's E91).
    pub fn argv(&self, cmd: Option<&str>) -> Result<Vec<String>, ShellError> {
        let mut argv = split_words(&self.program);
        if argv.is_empty() {
            return Err(ShellError::NoShell);
        }
        if let Some(cmd) = cmd {
            argv.extend(split_words(&self.cmdflag));
            argv.push(self.xquoted(cmd));
        }
        Ok(argv)
    }

    /// `line` in `'shellxquote'`, as nvim's `shell_xescape_xquote`: `(` puts `(` `)` around it and a `^`
    /// before each character of `'shellxescape'`; `"(` puts `"(` `)"` around it; any other value goes on
    /// both sides as it is.
    fn xquoted(&self, line: &str) -> String {
        match self.xquote.as_str() {
            "" => line.to_string(),
            "(" => {
                let mut out = String::with_capacity(line.len() + 2);
                out.push('(');
                for c in line.chars() {
                    if self.xescape.contains(c) {
                        out.push('^');
                    }
                    out.push(c);
                }
                out.push(')');
                out
            }
            "\"(" => format!("\"({line})\""),
            q => format!("{q}{line}{q}"),
        }
    }

    /// The command an Ex shell-out (`:!`, `:r !`, `:w !`, a filter) hands [`Shell::argv`]: `cmd` in
    /// `'shellquote'`, and when it reads the temp file `input` or writes the temp file `output`
    /// (`'shelltemp'`), nvim's `make_filter_cmd`: the quoted command in `(` `)` (fish: `begin; ` `; end`),
    /// then ` < {input}` and the `'shellredir'` redirection to `output`.
    #[must_use]
    pub fn ex_line(&self, cmd: &str, input: Option<&str>, output: Option<&str>) -> String {
        let quoted = format!("{q}{cmd}{q}", q = self.quote);
        if input.is_none() && output.is_none() {
            return quoted;
        }
        let mut line = if names_match(shell_name(&self.program), "fish") {
            format!("begin; {quoted}; end")
        } else {
            format!("({quoted})")
        };
        if let Some(input) = input {
            line.push_str(" < ");
            line.push_str(input);
        }
        if let Some(output) = output {
            line.push_str(&redirect(&self.redir, output));
        }
        line
    }
}

/// Split an option value into words as nvim's `tokenize` does: words end at a space or tab outside
/// double quotes; the quotes themselves are dropped, and inside them a backslash escapes `\` or `"`.
fn split_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = value.chars().peekable();
    loop {
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
        if chars.peek().is_none() {
            return words;
        }
        let mut word = String::new();
        let mut quoted = false;
        while let Some(c) = chars.next_if(|c| quoted || !matches!(c, ' ' | '\t')) {
            match c {
                '"' => quoted = !quoted,
                '\\' if quoted => match chars.next_if(|n| matches!(n, '\\' | '"')) {
                    Some(n) => word.push(n),
                    None => word.push(c),
                },
                c => word.push(c),
            }
        }
        words.push(word);
    }
}

/// What a finished shell command produced: its output, and how it exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    /// The output, lossily decoded as UTF-8: stdout and stderr interleaved in the order the command wrote
    /// them, or under `'shelltemp'` for the `:r !` read and a filter, what `'shellredir'` put in the temp
    /// file.
    pub text: String,
    /// The same output as it came, byte for byte: what a filter puts back into the buffer.
    pub raw: Vec<u8>,
    /// Under `'shelltemp'`, what a `:r !` read or a filter wrote to the pipe instead of the temp file (its
    /// stderr, with `'shellredir'` `>`): nvim shows it and does not read it. Empty otherwise.
    pub shown: String,
    /// The exit code; `None` when the shell was killed by a signal.
    pub code: Option<i32>,
    /// The command wrote more than its output limit: it was killed, and `text` / `raw` hold what it wrote
    /// up to the limit.
    pub truncated: bool,
    /// The user interrupted the command (CTRL-C): it was killed, and `text` / `raw` hold what it wrote
    /// before that (#1747). `code` is then `None`.
    pub interrupted: bool,
}

impl ShellOutput {
    /// Vim's `shell returned {n}` message for a failed command, or the note that the output was cut off at
    /// [`MAX_OUTPUT`]; `None` when it exited 0, or when it was interrupted: nvim's `shell returned -2` then
    /// goes to the screen only, overdrawn at once, and is not kept in `:messages` (#1747).
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        if self.interrupted {
            return None;
        }
        if self.truncated {
            return Some(format!(
                "output truncated at {} MiB, shell killed",
                MAX_OUTPUT >> 20
            ));
        }
        match self.code {
            Some(0) => None,
            Some(n) => Some(format!("shell returned {n}")),
            None => Some("shell killed by a signal".to_string()),
        }
    }

    /// The rows `:!{cmd}` and `:w !{cmd}` show below the typed command line, as nvim v0.12.6 shows them
    /// (RFC-0027 §3, probed at 80x24): one per output line, a trailing newline leaving one blank row and no
    /// output one blank row (`:!true`); then [`ShellOutput::failure`] on a row of its own (`:!false` is a
    /// blank row and `shell returned 1`).
    #[must_use]
    pub fn rows(&self) -> Vec<String> {
        let mut rows: Vec<String> = self.text.split('\n').map(str::to_string).collect();
        rows.extend(self.failure());
        rows
    }

    /// [`ShellOutput::shown`] on one status line (lines joined with ` | `); `None` when there is none.
    #[must_use]
    pub fn shown_line(&self) -> Option<String> {
        let joined = self.shown.trim_end_matches('\n').replace('\n', " | ");
        (!joined.is_empty()).then_some(joined)
    }
}

/// Run `cmd` through `sh` and CAPTURE its output for display (`:!{cmd}`). stdin is `/dev/null`. nvim runs
/// `:!` through pipes whatever `'shelltemp'` says.
///
/// # Errors
/// Returns [`ShellError`] when the shell cannot be spawned/awaited, is interrupted, or on a non-unix
/// platform.
pub fn capture(sh: &Shell, cmd: &str) -> Result<ShellOutput, ShellError> {
    refuse_interrupted(run(
        sh,
        &sh.ex_line(cmd, None, None),
        None,
        MAX_OUTPUT,
        Partial::Discard,
    )?)
}

/// `:!` and `:w !`: an interrupted command is an error the caller reports, with the interrupt left raised.
fn refuse_interrupted(out: ShellOutput) -> Result<ShellOutput, ShellError> {
    if out.interrupted {
        return Err(ShellError::Interrupted);
    }
    Ok(out)
}

/// A filter or `:r !` read: an interrupted command's partial output is kept, and the interrupt taken, as
/// nvim's `do_filter` resets `got_int` after the shell (#1747): what runs the filter (a macro, `:g`) goes
/// on, as in nvim.
fn keep_interrupted(out: ShellOutput) -> ShellOutput {
    if out.interrupted {
        ruse_core::interrupt::take();
    }
    out
}

/// Run `cmd` through `sh` and READ its output into the buffer (`:r !{cmd}`): as [`capture`], or under
/// `'shelltemp'` the output `'shellredir'` writes to a temp file. Output past [`MAX_OUTPUT`] is cut off
/// and marked truncated. Interrupted, it returns what the command wrote so far, marked
/// [`ShellOutput::interrupted`], and takes the interrupt (#1747).
///
/// # Errors
/// As [`capture`] (but not [`ShellError::Interrupted`]), and under `'shelltemp'` [`ShellError::TempFile`]
/// or [`ShellError::NoOutputFile`].
pub fn read(sh: &Shell, cmd: &str) -> Result<ShellOutput, ShellError> {
    let out = if sh.temp {
        through_temp(sh, cmd, None, true, MAX_OUTPUT)?
    } else {
        run(
            sh,
            &sh.ex_line(cmd, None, None),
            None,
            MAX_OUTPUT,
            Partial::Keep,
        )?
    };
    Ok(keep_interrupted(out))
}

/// Run `cmd` through `sh`, feeding `input` on stdin (under `'shelltemp'`, from a temp file), and CAPTURE
/// its output for display (`:w !{cmd}`): as with [`capture`], output past [`MAX_OUTPUT`] is cut off and
/// marked truncated.
///
/// # Errors
/// Returns [`ShellError`] when the shell cannot be spawned/awaited, is interrupted, or on a non-unix
/// platform, and under `'shelltemp'` [`ShellError::TempFile`].
pub fn pipe(sh: &Shell, cmd: &str, input: &[u8]) -> Result<ShellOutput, ShellError> {
    refuse_interrupted(if sh.temp {
        through_temp(sh, cmd, Some(input), false, MAX_OUTPUT)?
    } else {
        run(
            sh,
            &sh.ex_line(cmd, None, None),
            Some(input),
            MAX_OUTPUT,
            Partial::Discard,
        )?
    })
}

/// Run `cmd` through `sh`, feeding `input` on stdin and CAPTURING its output (`:{range}!{cmd}` filter),
/// both through temp files under `'shelltemp'`. As in Vim the returned text REPLACES the piped lines
/// whatever the exit status (#861), and when the command was interrupted too: then it is what the
/// command wrote before CTRL-C, marked [`ShellOutput::interrupted`], and the interrupt is taken (nvim's
/// `do_filter`, #1747).
///
/// # Errors
/// Returns [`ShellError`] when the shell cannot be spawned/awaited, writes more than
/// [`MAX_OUTPUT`] and [`FILTER_GROWTH`] times its input ([`ShellError::TooLarge`]: replacing the lines
/// with a cut-off output would lose text), or on a non-unix platform; under `'shelltemp'` also
/// [`ShellError::TempFile`] or [`ShellError::NoOutputFile`].
pub fn filter(sh: &Shell, cmd: &str, input: &[u8]) -> Result<ShellOutput, ShellError> {
    let limit = MAX_OUTPUT.max(input.len().saturating_mul(FILTER_GROWTH));
    let out = if sh.temp {
        through_temp(sh, cmd, Some(input), true, limit)?
    } else {
        keep_interrupted(run(
            sh,
            &sh.ex_line(cmd, None, None),
            Some(input),
            limit,
            Partial::Keep,
        )?)
    };
    if out.truncated {
        return Err(ShellError::TooLarge(limit));
    }
    Ok(keep_interrupted(out))
}

/// `'shelltemp'` (#1815): run `cmd` as nvim's `do_filter` does with temp files. `input` goes to a temp
/// file the command reads with `<`; with `read_output`, the command's output goes through `'shellredir'`
/// to another, which is then read (at most `limit` bytes; past it the result is marked truncated), and
/// what it still wrote to the pipe is [`ShellOutput::shown`]. Without `read_output` the pipe output is
/// the result, as for `:w !`. An interrupted command's output file is read all the same: it holds what
/// the command wrote before it was stopped (nvim reads it, #1747). The files live in a fresh owner-only
/// directory, removed afterwards.
fn through_temp(
    sh: &Shell,
    cmd: &str,
    input: Option<&[u8]>,
    read_output: bool,
    limit: usize,
) -> Result<ShellOutput, ShellError> {
    let dir = TempDir::new().map_err(ShellError::TempFile)?;
    let mut next = 0;
    let mut file = || {
        let path = dir.0.join(next.to_string());
        next += 1;
        path
    };
    let in_path = match input {
        Some(bytes) => {
            let path = file();
            write_new(&path, bytes).map_err(ShellError::TempFile)?;
            Some(path)
        }
        None => None,
    };
    let out_path = read_output.then(&mut file);
    let shown = |p: &Option<std::path::PathBuf>| p.as_ref().map(|p| p.display().to_string());
    let line = sh.ex_line(cmd, shown(&in_path).as_deref(), shown(&out_path).as_deref());
    let partial = if read_output {
        Partial::Keep
    } else {
        Partial::Discard
    };
    let piped = run(sh, &line, None, limit, partial)?;
    let Some(out_path) = out_path else {
        return Ok(piped);
    };
    // A filter or read takes the interrupt before its output file is read, as `do_filter` resets
    // `got_int` right after the shell: a file the interrupted shell never made is an error, and the
    // interrupt is still taken (#2201).
    let piped = keep_interrupted(piped);
    let Ok(raw) = read_capped(&out_path, limit) else {
        return Err(ShellError::NoOutputFile(out_path));
    };
    let truncated = piped.truncated || raw.len() > limit;
    let mut raw = raw;
    raw.truncate(limit);
    Ok(ShellOutput {
        text: String::from_utf8_lossy(&raw).into_owned(),
        raw,
        shown: piped.text,
        code: piped.code,
        truncated,
        interrupted: piped.interrupted,
    })
}

/// A fresh, owner-only (`0700`) directory under the system temp directory for one `'shelltemp'` command,
/// removed with what is in it when dropped. Made with `mkdir`, which fails rather than reuse a name.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> std::io::Result<TempDir> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let mut last = None;
        for _ in 0..16 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("ruse-shell-{}-{seq}-{nanos:x}", std::process::id()));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(TempDir(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("no free temp directory name")))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write `bytes` to a new owner-only file at `path` (never an existing one).
fn write_new(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(bytes)
}

/// The first `limit + 1` bytes of the file at `path`: one past the limit tells a cut-off output.
fn read_capped(path: &std::path::Path, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut raw = Vec::new();
    std::fs::File::open(path)?
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut raw)?;
    Ok(raw)
}

/// The shared unix runner: spawn `sh`'s argv for `cmd`, the command line [`Shell::ex_line`] built
/// ([`Shell::argv`]), in its own session (so its own process group, with no controlling terminal) with
/// stdout and stderr on ONE
/// pipe, optionally feed `input` to stdin from a writer thread (dropping it to send EOF), drain the output
/// from a reader thread, and wait, polling the interrupt checkpoint all along: CTRL-C ends the group
/// (`SIGTERM`, then `SIGKILL`) and returns what it wrote so far, marked interrupted (the interrupt stays
/// raised): with [`Partial::Keep`] exactly what it wrote before it was stopped ([`take_rest`]), with
/// [`Partial::Discard`] nothing. Output past `limit` bytes ends the group too and comes back cut to `limit`, marked truncated. A non-zero exit is still `Ok` — Vim inserts / filters whatever the command
/// produced and only reports `shell returned {n}` — unless the shell could not be spawned. stderr must not
/// be inherited: it would land on the editor's own terminal, under the TUI.
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: `:!` shell spawn site; moves onto child::Spec (#2471)"
)]
fn run(
    sh: &Shell,
    cmd: &str,
    input: Option<&[u8]>,
    limit: usize,
    partial: Partial,
) -> Result<ShellOutput, ShellError> {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let (reader, writer) = std::io::pipe().map_err(ShellError::Spawn)?;
    // Read without blocking, so the reader thread can watch its wake-up too and an interrupt can take the
    // rest of the pipe at once ([`take_rest`]).
    set_nonblocking(reader.as_raw_fd()).map_err(ShellError::Spawn)?;
    let (wake_rx, wake_tx) = std::io::pipe().map_err(ShellError::Spawn)?;
    let writer_err = writer.try_clone().map_err(ShellError::Spawn)?;
    let argv = sh.argv(Some(cmd))?;
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(writer)
        .stderr(writer_err);
    // Its own session, so no controlling terminal: `/dev/tty` fails at once, as in nvim (#1837). That is
    // its own process group too, so an interrupt also kills what the shell started (`a | b`, `x &`).
    crate::child::signals::new_session(&mut command);
    // Default signal dispositions, not the ones ruse ignores (#1819).
    crate::child::signals::reset_in_child(&mut command);
    // The user's own command: the editor's environment (#1934).
    crate::child::env::apply(&mut command, crate::child::env::ChildClass::Shell);
    let spawned = command.spawn();
    // `command` still owns the parent's copies of the write end; drop them so the reader sees EOF once
    // the shell (and anything it started) has closed its output.
    drop(command);
    let mut child = spawned.map_err(ShellError::Spawn)?;
    // The shell leads its own group, so its pid names the group too. From here the helpers in
    // `crate::child::reap` wait on and reap it by pid; `child` is never waited on.
    let Ok(pid) = libc::pid_t::try_from(child.id()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ShellError::Spawn(std::io::Error::other("pid out of range")));
    };
    // Feed stdin from a thread while the output is drained: writing all of it first deadlocks once the
    // input outgrows the pipe buffers, because a command like `cat` blocks writing output nobody reads (#854).
    let feeder = match (input, child.stdin.take()) {
        (Some(text), Some(mut stdin)) => {
            let bytes = text.to_vec();
            Some(std::thread::spawn(move || {
                // A broken pipe (the command exited before reading all input, e.g. `head`) is not an error.
                let _ = stdin.write_all(&bytes);
                // Dropping `stdin` closes it, sending EOF so the command can finish.
            }))
        }
        _ => None,
    };
    // The reader hands chunks over so this thread stays free to poll for CTRL-C. It ends at EOF, on a read
    // error, once this side stops listening (after an interrupt or at the cap), or when `wake_tx` is
    // dropped as this returns. Each read happens under `output.taken`'s lock, so an interrupt that takes
    // the lock knows every byte read before is in the channel and every byte after is still in the pipe.
    let output = std::sync::Arc::new(Output {
        pipe: reader,
        taken: std::sync::Mutex::new(false),
    });
    let shared = std::sync::Arc::clone(&output);
    let (tx, rx) = mpsc::channel::<std::io::Result<Vec<u8>>>();
    #[cfg(test)]
    let gate = READER_GATE.with(std::cell::RefCell::take);
    #[cfg(test)]
    let sent_to_test = CHUNK_SENT.with(std::cell::RefCell::take);
    std::thread::spawn(move || {
        #[cfg(test)]
        if let Some(gate) = gate {
            gate();
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match wait_readable(shared.pipe.as_raw_fd(), wake_rx.as_raw_fd()) {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
            let taken = shared
                .taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The lock, held by `take_rest` for the whole take, is what keeps the take exact; this flag only
            // ends the thread early once the take is done (without it the next read would go to a channel
            // nobody drains, and the thread would end at the wake).
            if *taken {
                return; // the interrupt took the rest
            }
            let sent = match (&shared.pipe).read(&mut buf) {
                Ok(0) => return,
                Ok(n) => tx.send(Ok(buf[..n].to_vec())),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(e) => tx.send(Err(e)),
            };
            if sent.is_err() {
                return;
            }
            #[cfg(test)]
            if let Some(to_test) = &sent_to_test {
                let _ = to_test.send(());
            }
        }
    });
    let mut out = Vec::new();
    let mut truncated = false;
    #[cfg(test)]
    let mut hold = HOLD_CHUNKS.with(std::cell::RefCell::take);
    loop {
        #[cfg(test)]
        let held = hold.as_mut().is_some_and(|hold| hold());
        #[cfg(not(test))]
        let held = false;
        let got = if held {
            Err(RecvTimeoutError::Timeout)
        } else {
            rx.recv_timeout(ruse_core::interrupt::POLL_INTERVAL)
        };
        match got {
            Ok(Ok(chunk)) => {
                let room = limit - out.len();
                if chunk.len() > room {
                    out.extend_from_slice(&chunk[..room]);
                    truncated = true;
                    break;
                }
                out.extend_from_slice(&chunk);
            }
            Ok(Err(e)) => {
                stop(pid);
                return Err(ShellError::Wait(e));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if ruse_core::interrupt::breakcheck() {
            stop(pid);
            if partial == Partial::Discard {
                // `:!` and `:w !` report the interrupt and show none of the output.
                return Ok(interrupted(Vec::new(), false));
            }
            // The shell is gone; keep what it wrote before it was stopped (#1747), all of it and no more
            // (#2507), without waiting on the reader thread or on a group member still holding the pipe.
            truncated = take_rest(&output, &rx, &mut out, limit);
            drop(wake_tx);
            return Ok(interrupted(out, truncated));
        }
    }
    // The output is closed, but the shell may still run (`exec >&-; sleep 9`), so the wait polls too.
    let code = if truncated {
        // Past the cap: end the command; its status is whatever the signal left (`None` if killed).
        stop(pid).and_then(|s| s.code())
    } else {
        let waited = crate::child::reap::wait(pid, None, ruse_core::interrupt::breakcheck)
            .map_err(ShellError::Wait)?;
        let Some(status) = waited else {
            stop(pid);
            return Ok(interrupted(out, false));
        };
        status.code()
    };
    if let (Some(handle), false) = (feeder, truncated) {
        // The writer returns once its input is written or the pipe is closed; it holds no result.
        let _ = handle.join();
    }
    Ok(ShellOutput {
        text: String::from_utf8_lossy(&out).into_owned(),
        raw: out,
        shown: String::new(),
        code,
        truncated,
        interrupted: false,
    })
}

/// Whether an interrupted command's output is kept (a filter, `:r !`) or only reported as interrupted
/// (`:!`, `:w !`), which takes none of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Partial {
    Keep,
    Discard,
}

/// A command's output pipe, shared by the reader thread and an interrupt ([`take_rest`]).
#[cfg(unix)]
struct Output {
    /// The read end, non-blocking.
    pipe: std::io::PipeReader,
    /// Held across each read; set once an interrupt has taken the rest, after which nothing reads.
    taken: std::sync::Mutex<bool>,
}

#[cfg(all(test, unix))]
thread_local! {
    /// Run by the next [`run`]'s reader thread before it reads anything: a test seam (#2507) that holds
    /// the reader back (a stand-in for a starved thread) until an event.
    static READER_GATE: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> =
        const { std::cell::RefCell::new(None) };
    /// Run on this thread by an interrupted [`run`]'s [`take_rest`] once it has counted what the pipe holds
    /// and before it reads that: a test seam (#2507), so a test can have the command write more right
    /// then, as an event, and see that it is not kept.
    static COUNTED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Told by the next [`run`]'s reader thread each time it has handed a chunk over: a test seam (#2507).
    static CHUNK_SENT: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> =
        const { std::cell::RefCell::new(None) };
    /// Asked by the next [`run`]'s wait loop before each receive; `true` skips it, leaving what the reader
    /// handed over in the channel: a test seam (#2507), so an interrupt finds chunks still there.
    static HOLD_CHUNKS: std::cell::RefCell<Option<Box<dyn FnMut() -> bool>>> =
        const { std::cell::RefCell::new(None) };
    /// The escalation [`stop`] ends a command with on this thread, in place of [`crate::child::reap::SHELL`]: a
    /// test seam (#2507), so a group member that ignores `SIGTERM` outlives any load until the test is done.
    static STOP_ESCALATION: std::cell::Cell<Option<&'static crate::child::reap::Escalation>> =
        const { std::cell::Cell::new(None) };
}

/// Put `fd` in non-blocking mode.
#[cfg(unix)]
fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is a live pipe end the caller owns; F_GETFL / F_SETFL only touch its status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Block until `pipe` is readable (data, EOF or an error to read): `true`; or until `wake` is (its write
/// end was dropped): `false`.
#[cfg(unix)]
fn wait_readable(pipe: std::os::fd::RawFd, wake: std::os::fd::RawFd) -> std::io::Result<bool> {
    let mut fds = [
        libc::pollfd {
            fd: pipe,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: `fds` is a live array of two pollfds; poll only writes their `revents`.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n >= 0 {
            return Ok(fds[1].revents == 0);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// How many bytes `fd`'s pipe holds now (`FIONREAD`).
#[cfg(unix)]
fn pending(fd: std::os::fd::RawFd) -> std::io::Result<usize> {
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD writes one `int` through the pointer, which points at `n`.
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &raw mut n) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Add `chunk` to `out`, up to `limit` bytes; whether any was cut.
#[cfg(unix)]
fn keep(out: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    let room = limit - out.len();
    out.extend_from_slice(&chunk[..chunk.len().min(room)]);
    chunk.len() > room
}

/// Take the rest of an interrupted command's output into `out`, up to `limit` bytes, once its shell is
/// gone (#2507): stop the reader thread at a read boundary, add what it already handed over, then read
/// exactly the bytes the pipe holds now, without waiting. That is every byte the command wrote before it
/// was stopped, however far behind the reader thread was, and nothing that a group member still running
/// (one that ignores `SIGTERM`) writes after the count: it is not waited for, neither by a quiet window
/// nor until EOF. What such a member writes before the shell's exit (plus one reap poll of at most 2 ms;
/// up to the 2 s grace when the shell traps `SIGTERM`) is kept, as in nvim. Whether the output was cut at
/// `limit`.
#[cfg(unix)]
fn take_rest(
    output: &Output,
    rx: &std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    out: &mut Vec<u8>,
    limit: usize,
) -> bool {
    let mut taken = output
        .taken
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *taken = true;
    // Under the lock the reader is between reads: what it read is in the channel, the rest in the pipe.
    while let Ok(chunk) = rx.try_recv() {
        // A read error ended the reader; what it read before is kept, and the pipe holds the rest.
        if let Ok(chunk) = chunk {
            if keep(out, &chunk, limit) {
                return true;
            }
        }
    }
    let fd = output.pipe.as_raw_fd();
    let mut left = pending(fd).unwrap_or(0);
    #[cfg(test)]
    if let Some(counted) = COUNTED.with(std::cell::RefCell::take) {
        counted();
    }
    let mut buf = vec![0u8; 64 * 1024];
    while left > 0 {
        let want = left.min(buf.len());
        match (&output.pipe).read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                left -= n;
                if keep(out, &buf[..n], limit) {
                    return true;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    false
}

/// What an interrupted command wrote before it was stopped (#1747).
#[cfg(unix)]
fn interrupted(out: Vec<u8>, truncated: bool) -> ShellOutput {
    ShellOutput {
        text: String::from_utf8_lossy(&out).into_owned(),
        raw: out,
        shown: String::new(),
        code: None,
        truncated,
        interrupted: true,
    }
}

/// End the shell's process group (the shell leads it) and reap the shell, so no zombie stays behind:
/// `SIGTERM` first, so the command can clean up, then `SIGKILL` after the grace, as nvim does (#1748).
/// Returns as soon as the shell exits; whatever is left of its group is SIGKILLed when the grace runs out
/// (#1787). Returns the shell's exit status, `None` when it was given up on.
#[cfg(unix)]
fn stop(pid: libc::pid_t) -> Option<std::process::ExitStatus> {
    #[cfg(test)]
    if let Some(escalation) = STOP_ESCALATION.with(std::cell::Cell::get) {
        return crate::child::reap::end_group(pid, escalation);
    }
    crate::child::reap::end_group(pid, crate::child::reap::SHELL)
}

#[cfg(not(unix))]
fn run(
    _sh: &Shell,
    _cmd: &str,
    _input: Option<&[u8]>,
    _limit: usize,
    _partial: Partial,
) -> Result<ShellOutput, ShellError> {
    Err(ShellError::Unsupported)
}

#[cfg(all(test, unix))]
mod tests;
