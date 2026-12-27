//! The shared runner behind every Ex shell-out, in its phases: spawn the shell, feed its stdin, drain its
//! output through the [`super::pump`], and either collect what it wrote once it exits or, on CTRL-C, stop
//! its group and keep what it wrote before that.

#[cfg(unix)]
use super::pump::{Pipe, Pump};
use super::{Shell, ShellError, ShellOutput};
#[cfg(unix)]
use std::io::Write;

/// Whether an interrupted command's output is kept (a filter, `:r !`) or only reported as interrupted
/// (`:!`, `:w !`), which takes none of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Partial {
    Keep,
    Discard,
}

/// The shared unix runner: spawn `sh`'s argv for `cmd`, the command line [`Shell::ex_line`] built
/// ([`Shell::argv`]), in its own session (so its own process group, with no controlling terminal) with
/// stdout and stderr on ONE pipe, optionally feed `input` to stdin from a writer thread (dropping it to send
/// EOF), drain the output from a reader thread, and wait, polling the interrupt checkpoint all along: CTRL-C
/// ends the group (`SIGTERM`, then `SIGKILL`) and returns what it wrote so far, marked interrupted (the
/// interrupt stays raised): with [`Partial::Keep`] exactly what it wrote before it was stopped
/// ([`Pump::take_rest`]), with [`Partial::Discard`] nothing. Output past `limit` bytes ends the group too
/// and comes back cut to `limit`, marked truncated. A non-zero exit is still `Ok` — Vim inserts / filters
/// whatever the command produced and only reports `shell returned {n}` — unless the shell could not be
/// spawned. stderr must not be inherited: it would land on the editor's own terminal, under the TUI.
#[cfg(unix)]
pub(super) fn run(
    sh: &Shell,
    cmd: &str,
    input: Option<&[u8]>,
    limit: usize,
    partial: Partial,
) -> Result<ShellOutput, ShellError> {
    let (pipe, writer) = Pipe::new().map_err(ShellError::Spawn)?;
    let mut child = spawn(sh, cmd, input.is_some(), writer)?;
    let feeder = feed(input, &mut child);
    let mut pump = pipe.start();
    let mut out = Vec::new();
    let truncated = match drain(&mut pump, &mut out, limit) {
        Drained::Closed => false,
        Drained::Truncated => true,
        Drained::Failed(e) => {
            stop(child);
            return Err(ShellError::Wait(e));
        }
        Drained::Interrupted => return Ok(cancel(child, pump, out, limit, partial)),
    };
    collect(child, feeder, out, truncated)
}

/// Spawn the shell for `cmd` with `writer` as its stdout and stderr, and a stdin piped when there is
/// input to feed, else `/dev/null`.
#[cfg(unix)]
fn spawn(
    sh: &Shell,
    cmd: &str,
    piped: bool,
    writer: std::io::PipeWriter,
) -> Result<crate::platform::child::ChildHandle, ShellError> {
    let writer_err = writer.try_clone().map_err(ShellError::Spawn)?;
    let argv = sh.argv(Some(cmd))?;
    let mut spec = crate::platform::child::Spec::new(&argv[0]);
    spec.args(&argv[1..])
        .stdin(if piped {
            crate::platform::child::Io::Piped
        } else {
            crate::platform::child::Io::Null
        })
        .stdout(writer)
        .stderr(writer_err);
    // `ChildClass::Shell`: its own session, so no controlling terminal: `/dev/tty` fails at once, as in
    // nvim (#1837). That is its own process group too, so an interrupt also kills what the shell started
    // (`a | b`, `x &`). Default signal dispositions (#1819), and the editor's environment (#1934). `spec`
    // still owns the parent's copies of the write end; `spawn` drops them, so the reader sees EOF once
    // the shell (and anything it started) has closed its output.
    spec.spawn(crate::platform::child::ChildClass::Shell)
        .map_err(ShellError::Spawn)
}

/// Feed stdin from a thread while the output is drained: writing all of it first deadlocks once the input
/// outgrows the pipe buffers, because a command like `cat` blocks writing output nobody reads (#854).
#[cfg(unix)]
fn feed(
    input: Option<&[u8]>,
    child: &mut crate::platform::child::ChildHandle,
) -> Option<std::thread::JoinHandle<()>> {
    match (input, child.take_stdin()) {
        (Some(text), Some(mut stdin)) => {
            let bytes = text.to_vec();
            Some(std::thread::spawn(move || {
                // A broken pipe (the command exited before reading all input, e.g. `head`) is not an error.
                let _ = stdin.write_all(&bytes);
                // Dropping `stdin` closes it, sending EOF so the command can finish.
            }))
        }
        _ => None,
    }
}

/// How the drain of a command's output ended.
#[cfg(unix)]
enum Drained {
    /// The output is closed.
    Closed,
    /// It reached the limit, cut there.
    Truncated,
    /// Reading it failed.
    Failed(std::io::Error),
    /// The user interrupted the command.
    Interrupted,
}

/// Add the command's output to `out` until it closes, reaches `limit`, fails or is interrupted.
#[cfg(unix)]
fn drain(pump: &mut Pump, out: &mut Vec<u8>, limit: usize) -> Drained {
    use std::sync::mpsc::RecvTimeoutError;
    loop {
        match pump.recv() {
            Ok(Ok(chunk)) => {
                let room = limit - out.len();
                if chunk.len() > room {
                    out.extend_from_slice(&chunk[..room]);
                    return Drained::Truncated;
                }
                out.extend_from_slice(&chunk);
            }
            Ok(Err(e)) => return Drained::Failed(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Drained::Closed,
        }
        if ruse_core::interrupt::breakcheck() {
            return Drained::Interrupted;
        }
    }
}

/// An interrupted command: stop it, and with [`Partial::Keep`] keep what it wrote before that.
#[cfg(unix)]
fn cancel(
    child: crate::platform::child::ChildHandle,
    pump: Pump,
    mut out: Vec<u8>,
    limit: usize,
    partial: Partial,
) -> ShellOutput {
    stop(child);
    if partial == Partial::Discard {
        // `:!` and `:w !` report the interrupt and show none of the output.
        return interrupted(Vec::new(), false);
    }
    // The shell is gone; keep what it wrote before it was stopped (#1747), all of it and no more (#2507),
    // without waiting on the reader thread or on a group member still holding the pipe.
    let truncated = pump.take_rest(&mut out, limit);
    drop(pump);
    interrupted(out, truncated)
}

/// A command whose output closed or was cut at the limit: wait for it, or end it past the cap, and hand
/// back its output and exit code.
#[cfg(unix)]
fn collect(
    mut child: crate::platform::child::ChildHandle,
    feeder: Option<std::thread::JoinHandle<()>>,
    out: Vec<u8>,
    truncated: bool,
) -> Result<ShellOutput, ShellError> {
    // The output is closed, but the shell may still run (`exec >&-; sleep 9`), so the wait polls too.
    let code = if truncated {
        // Past the cap: end the command; its status is whatever the signal left (`None` if killed).
        stop(child).and_then(|s| s.code())
    } else {
        let waited = child
            .wait(None, ruse_core::interrupt::breakcheck)
            .map_err(ShellError::Wait)?;
        let Some(status) = waited else {
            stop(child);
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

#[cfg(all(test, unix))]
thread_local! {
    /// The escalation [`stop`] ends a command with on this thread, in place of [`crate::platform::child::SHELL`]: a
    /// test seam (#2507), so a group member that ignores `SIGTERM` outlives any load until the test is done.
    pub(super) static STOP_ESCALATION: std::cell::Cell<Option<&'static crate::platform::child::Escalation>> =
        const { std::cell::Cell::new(None) };
}

/// End the shell's process group (the shell leads it) and reap the shell, so no zombie stays behind:
/// `SIGTERM` first, so the command can clean up, then `SIGKILL` after the grace, as nvim does (#1748).
/// Returns as soon as the shell exits; whatever is left of its group is SIGKILLed when the grace runs out
/// (#1787). Returns the shell's exit status, `None` when it was given up on.
#[cfg(unix)]
fn stop(child: crate::platform::child::ChildHandle) -> Option<std::process::ExitStatus> {
    #[cfg(test)]
    if let Some(escalation) = STOP_ESCALATION.with(std::cell::Cell::get) {
        return child.end_group(escalation);
    }
    child.end_group(crate::platform::child::SHELL)
}

#[cfg(not(unix))]
pub(super) fn run(
    _sh: &Shell,
    _cmd: &str,
    _input: Option<&[u8]>,
    _limit: usize,
    _partial: Partial,
) -> Result<ShellOutput, ShellError> {
    Err(ShellError::Unsupported)
}
