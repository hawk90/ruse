//! The one way to start a child process from a program and its arguments (INV-CHILD, RFC-0049 slice 1c):
//! [`Spec`] says what to run, [`Spec::spawn`] applies the whole spawn policy of its [`ChildClass`], and
//! the [`ChildHandle`] it returns carries every operation on the running child. A `Spec` never hands out
//! its [`std::process::Command`], and a `ChildHandle` never hands out its [`std::process::Child`] or a pid
//! to signal or reap by, so no other code can start, signal or reap a child (clippy bans the calls,
//! `clippy.toml`; `reap`'s pid functions are private to `child/`).
//!
//! | Class | Sites | Signals | Session or group | Environment | Stdio | Registry |
//! | --- | --- | --- | --- | --- | --- | --- |
//! | [`ChildClass::Shell`] | `:!`, `:r !`, `:w !`, the filters (`shell.rs`) | reset | own session (`setsid`, #1837) | inherited | stderr: the runner's output pipe | no |
//! | [`ChildClass::Helper`] | the clipboard tools and their `PATH` probe (`clipboard.rs`) | reset | own group | inherited | stderr: null | no |
//! | [`ChildClass::Transport`] | `ruse agent`, `ssh … ruse agent` (`remote/`) | reset | own group | inherited | stderr: a pipe its client drains | no |
//! | Workspace ([`Spec::spawn_workspace`], with a [`Trusted`]) | language servers (`lsp/client.rs`) | reset | own group | `lsp.env.*` policy | stderr: null | yes ([`super::groups`]) |
//! | Terminal ([`super::pty::spawn`]) | `:terminal` (`pty.rs`) | reset | own session, the PTY its terminal | `TERM`, … (`env.rs`) | the PTY | no |
//!
//! Stdio is by class (#2474): a stdin or stdout the caller does not set is null, never the editor's
//! terminal, and stderr is the class's unless the caller gives a sink for it ([`Spec::stderr`]). What a
//! caller may name is typed ([`Io`], [`Source`], [`Sink`]: null, a pipe to the editor, or a pipe end or
//! file it owns), so [`Stdio::inherit`], std's default and a [`Stdio`] made from the editor's own streams
//! cannot be named here. A deliberately duplicated terminal fd (a `File` from a dup of fd 0-2, or
//! `/dev/tty` opened) is not prevented by type (#2597); no site does that. No class inherits stderr. `Transport`'s is a pipe its
//! client drains ([`ChildHandle::take_stderr`]): headless `ruse ssh` copies it to the editor's stderr, so
//! ssh's authentication and host-key errors reach the user (RFC-0049 § Whole-project check; under a TUI it
//! would go to the log). Inherited, it would be a background process group's write to the terminal, which
//! `stty tostop` stops with `SIGTTOU`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use super::env::{EnvPolicy, EnvReport};
use crate::trust::Trusted;

/// Who a child is started for, which decides its spawn policy (the module table). A language server is
/// started through [`Spec::spawn_workspace`] (its environment comes from the user's policy, and it joins
/// the group registry); a `:terminal` job is forked on its PTY ([`super::pty::spawn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildClass {
    /// A shell command the user runs (`:!`, filters, `formatprg`/`equalprg`).
    Shell,
    /// A tool ruse picks for the user's own action (the clipboard tools and their probe).
    Helper,
    /// The remote agent's launch command.
    Transport,
}

/// What to run: a program, its arguments, its directory, extra environment and stdio. A newtype over
/// [`Command`] that never hands it out: only [`Spec::spawn`] and [`Spec::spawn_workspace`] run it.
#[derive(Debug)]
pub struct Spec {
    cmd: Command,
    /// The caller set stdin: unset, it is null at spawn (std would inherit the editor's terminal).
    stdin: bool,
    /// The caller set stdout: unset, it is null at spawn.
    stdout: bool,
    /// The sink the caller gave for stderr; `None`: the class's ([`class_stderr`]).
    stderr: Option<Stdio>,
}

/// A pipe to the editor or nothing, for a child's stdin, stdout or stderr: the two [`Stdio`] values a
/// caller may name, so no caller can name [`Stdio::inherit`] (or a [`Stdio`] made from the editor's own
/// stdin, stdout or stderr) to hand a child the editor's terminal (#2474; a duplicated terminal fd in a
/// `File` is not prevented by type, #2597).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Io {
    /// `/dev/null` (what an unset stream is anyway).
    Null,
    /// A pipe to the editor ([`ChildHandle::take_stdin`], `take_stdout`, `take_stderr`).
    Piped,
}

impl From<Io> for Stdio {
    fn from(io: Io) -> Stdio {
        match io {
            Io::Null => Stdio::null(),
            Io::Piped => Stdio::piped(),
        }
    }
}

/// Where a child's stdin may come from when the caller names it: [`Io`], or an input it owns (a pipe's
/// read end, a file), never the editor's own stdin. Sealed: the type rules out [`Stdio`] itself; a `File`
/// that is a dup of fd 0 or `/dev/tty` still passes (#2597).
pub trait Source: Into<Stdio> + sealed::Sealed {}

/// Where a child's stdout or stderr may go when the caller names it: [`Io`], or an output it owns (a
/// pipe's write end, a file), never the editor's own stdout or stderr. Sealed: the type rules out
/// [`Stdio`] itself; a `File` or `PipeWriter` that is a dup of fd 1-2 or `/dev/tty` still passes (#2597).
pub trait Sink: Into<Stdio> + sealed::Sealed {}

impl Source for Io {}
impl Source for std::io::PipeReader {}
impl Source for std::fs::File {}
impl Sink for Io {}
impl Sink for std::io::PipeWriter {}
impl Sink for std::fs::File {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Io {}
    impl Sealed for std::io::PipeReader {}
    impl Sealed for std::io::PipeWriter {}
    impl Sealed for std::fs::File {}
}

impl Spec {
    /// Run `program` (looked up on `PATH` when it has no `/`).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: the one place a Command is built"
    )]
    pub fn new(program: impl AsRef<OsStr>) -> Spec {
        Spec {
            cmd: Command::new(program),
            stdin: false,
            stdout: false,
            stderr: None,
        }
    }

    /// Add one argument.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Spec {
        self.cmd.arg(arg);
        self
    }

    /// Add arguments.
    pub fn args<I, S>(&mut self, args: I) -> &mut Spec
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.cmd.args(args);
        self
    }

    /// Set one environment variable on top of what the class gives (a test points `PATH` at a mock).
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Spec {
        self.cmd.env(key, value);
        self
    }

    /// Run in `dir`.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Spec {
        self.cmd.current_dir(dir);
        self
    }

    /// The child's stdin (unset: null): [`Io`] or an input the caller owns, never the editor's.
    pub fn stdin(&mut self, source: impl Source) -> &mut Spec {
        self.cmd.stdin(source.into());
        self.stdin = true;
        self
    }

    /// The child's stdout (unset: null): [`Io`] or an output the caller owns, never the editor's.
    pub fn stdout(&mut self, sink: impl Sink) -> &mut Spec {
        self.cmd.stdout(sink.into());
        self.stdout = true;
        self
    }

    /// Send the child's stderr to `sink`, an output the caller owns (a `:!` command's output pipe), in
    /// place of its class's ([`class_stderr`]).
    pub fn stderr(&mut self, sink: impl Sink) -> &mut Spec {
        self.stderr = Some(sink.into());
        self
    }

    /// The stdio the spawn policy gives `class` (`None`: the workspace class, #2474): a stdin or stdout
    /// left unset is null, and stderr is the caller's sink or the class's ([`class_stderr`]).
    fn stdio(&mut self, class: Option<ChildClass>) {
        if !self.stdin {
            self.cmd.stdin(Stdio::null());
        }
        if !self.stdout {
            self.cmd.stdout(Stdio::null());
        }
        let stderr = self.stderr.take().unwrap_or_else(|| class_stderr(class));
        self.cmd.stderr(stderr);
    }

    /// The program, as given.
    pub fn get_program(&self) -> &OsStr {
        self.cmd.get_program()
    }

    /// The arguments, as given.
    pub fn get_args(&self) -> impl Iterator<Item = &OsStr> {
        self.cmd.get_args()
    }

    /// Start the child as `class`: every signal at its default action and none blocked (#1819), its own
    /// session (`Shell`) or process group (the rest), and the class's environment (#1934).
    pub(crate) fn spawn(mut self, class: ChildClass) -> io::Result<ChildHandle> {
        self.stdio(Some(class));
        let mut cmd = self.cmd;
        super::signals::reset_in_child(&mut cmd);
        let env = match class {
            ChildClass::Shell => {
                super::signals::new_session(&mut cmd);
                super::env::ChildClass::Shell
            }
            ChildClass::Helper => {
                own_group(&mut cmd);
                super::env::ChildClass::Helper
            }
            ChildClass::Transport => {
                own_group(&mut cmd);
                super::env::ChildClass::Transport
            }
        };
        super::env::apply(&mut cmd, env);
        launch(cmd, false)
    }

    /// Start a program on the workspace's behalf (a language server, D-077): the signal reset, its own
    /// process group, the environment `policy` builds from `outer`, and a place in the group registry, so
    /// suspend and the watchdog reach its group ([`super::groups`]). The report names (never values) what
    /// it received and what was held back; it is made whether or not the child starts. Only with the
    /// user's trust in the workspace: a language server runs the workspace's code (INV-TRUST-1, #2477).
    pub(crate) fn spawn_workspace(
        self,
        _trusted: &Trusted,
        policy: &EnvPolicy,
        outer: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> (io::Result<ChildHandle>, EnvReport) {
        let mut this = self;
        this.stdio(None);
        let mut cmd = this.cmd;
        super::signals::reset_in_child(&mut cmd);
        own_group(&mut cmd);
        let report = super::env::apply_workspace(&mut cmd, policy, outer);
        (launch(cmd, true), report)
    }
}

/// A test builds a [`Spec`] from the command it already had (test code may spawn directly).
#[cfg(test)]
impl From<Command> for Spec {
    fn from(cmd: Command) -> Spec {
        // Its stdin and stdout as the test set them; stderr is still the class's.
        Spec {
            cmd,
            stdin: true,
            stdout: true,
            stderr: None,
        }
    }
}

/// A class's stderr when the caller gives no sink (#2474): the agent's (`Transport`) is a pipe its client
/// drains, so headless `ruse ssh` shows ssh's own errors; every other class's is null. None inherits the
/// editor's: under the TUI it would draw over the screen, and a child in its own process group that
/// writes to the terminal is stopped by `SIGTTOU` under `stty tostop`. `None`: the workspace class.
fn class_stderr(class: Option<ChildClass>) -> Stdio {
    match class {
        Some(ChildClass::Transport) => Stdio::piped(),
        Some(ChildClass::Shell | ChildClass::Helper) | None => Stdio::null(),
    }
}

/// Make `cmd`'s child lead its own process group, so it is signalled with everything it starts.
fn own_group(cmd: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Spawn `cmd` (its policy already applied) and own the child. `register`: it joins the group registry
/// before anything else can see it. `cmd` is dropped before this returns, so the parent's copies of any
/// pipe ends it held are closed.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the one std spawn, behind Spec::spawn and Spec::spawn_workspace"
)]
fn launch(mut cmd: Command, register: bool) -> io::Result<ChildHandle> {
    let child = cmd.spawn()?;
    drop(cmd);
    ChildHandle::own(child, register)
}

/// A running child, owned. Every operation on it goes through here: its pipes, whether it exited, a
/// cancellable wait, and each way to end it. The ending operations take the handle, so a child once
/// reaped (or handed to the reaper thread) is never signalled through it again; [`ChildHandle::wait`]
/// keeps it and marks it reaped once it returns a status, after which nothing looks at the pid. Dropping a
/// handle does nothing to the child (as with [`Child`]): every site ends its child explicitly.
#[derive(Debug)]
pub(crate) struct ChildHandle {
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    /// The process id; on Unix it also names the child's group, which it leads.
    id: u32,
    #[cfg(unix)]
    pid: libc::pid_t,
    /// Reaped, or handed to the reaper thread: the pid is no longer this handle's to look at or signal.
    #[cfg(unix)]
    done: bool,
    /// Off Unix the operations go through std's handle.
    #[cfg(not(unix))]
    child: Child,
}

impl ChildHandle {
    /// Own a just-spawned `child`; `register` puts its group in the registry ([`super::groups`]) before
    /// anything else can see it.
    #[cfg(unix)]
    fn own(mut child: Child, register: bool) -> io::Result<ChildHandle> {
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let id = child.id();
        let Ok(pid) = libc::pid_t::try_from(id) else {
            // Never on Linux or macOS, where a pid fits `pid_t`.
            end_unowned(child);
            return Err(io::Error::other("pid out of range"));
        };
        if register {
            super::groups::register(pid);
        }
        // Dropping std's `Child` does nothing to the process: from here it is known by its pid alone.
        Ok(ChildHandle {
            stdin,
            stdout,
            stderr,
            id,
            pid,
            done: false,
        })
    }

    #[cfg(not(unix))]
    fn own(mut child: Child, _register: bool) -> io::Result<ChildHandle> {
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        Ok(ChildHandle {
            stdin,
            stdout,
            stderr,
            id: child.id(),
            child,
        })
    }

    /// A child forked on a PTY ([`super::pty::spawn`]): no pipes, its terminal is the PTY.
    #[cfg(unix)]
    pub(super) fn forked(pid: libc::pid_t) -> ChildHandle {
        ChildHandle {
            stdin: None,
            stdout: None,
            stderr: None,
            id: pid.unsigned_abs(),
            pid,
            done: false,
        }
    }

    /// The child's process id, for logs and for telling children apart. Nothing outside `child/` can
    /// signal or reap by it: clippy bans `kill`, `waitpid` and the rest there, and `reap`'s pid functions
    /// are private to `child/`.
    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    /// Take the child's stdin pipe (set with [`Spec::stdin`]).
    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Take the child's stdout pipe.
    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// Take the child's stderr pipe: only the `Transport` class pipes it, for its client to drain.
    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.stderr.take()
    }

    /// The child's exit status once it has exited, `None` while it runs (or once it was reaped or handed
    /// off). On Unix it is NOT reaped (`waitid` with `WNOWAIT`): its zombie keeps the pid and the group id
    /// this handle's until it is ended through the handle.
    #[cfg(unix)]
    pub(crate) fn exited(&self) -> Option<ExitStatus> {
        if self.done {
            return None;
        }
        #[cfg(test)]
        super::reap::trace::record(self.pid, super::reap::trace::Event::Peeked);
        super::reap::peek(self.pid).ok().flatten()
    }

    /// Off Unix: the exit status once it has exited (reaped by std).
    #[cfg(not(unix))]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: ChildHandle's non-Unix exit check"
    )]
    pub(crate) fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Whether the child has exited (or is no longer ours to look at), without reaping it.
    #[cfg(unix)]
    pub(crate) fn has_exited(&self) -> bool {
        self.done || !matches!(super::reap::peek(self.pid), Ok(None))
    }

    /// A watch on this child's exit for another thread (a PTY's reader): it can only look, never signal
    /// or reap. The owner ends the watching thread before it ends the child, so the pid is still this
    /// child's whenever the watch looks.
    #[cfg(unix)]
    pub(crate) fn watch(&self) -> ExitWatch {
        ExitWatch(self.pid)
    }

    /// Wait for the child to exit and reap it, giving up at `deadline` (`None`: none) or as soon as `stop`
    /// says so (a CTRL-C, `breakcheck`). `Ok(Some(status))` once reaped (the handle is then done: ending it
    /// signals nothing); `Ok(None)` when the wait ended first and the child still runs.
    ///
    /// # Errors
    /// When it is not (or no longer) our child.
    #[cfg(unix)]
    pub(crate) fn wait(
        &mut self,
        deadline: Option<Instant>,
        stop: impl FnMut() -> bool,
    ) -> io::Result<Option<ExitStatus>> {
        if self.done {
            return Err(io::Error::from_raw_os_error(libc::ECHILD));
        }
        let got = super::reap::wait(self.pid, deadline, stop);
        if !matches!(got, Ok(None)) {
            self.done = true;
        }
        got
    }

    /// Run `escalation` on this thread: each step signals the child's group and waits out its grace. The
    /// exit status once reaped; `None` when it outlived every step and was given up on.
    #[cfg(unix)]
    pub(crate) fn end(self, escalation: &super::Escalation) -> Option<ExitStatus> {
        if self.done {
            return None;
        }
        super::reap::end(self.pid, escalation)
    }

    /// Wait up to `timeout` for the child to exit; if it has not, run `escalation` on it. Either way it is
    /// reaped (or given up on) before this returns. The status when it exited by itself in time.
    #[cfg(unix)]
    pub(crate) fn wait_or_end(
        self,
        timeout: Duration,
        escalation: &super::Escalation,
    ) -> Option<ExitStatus> {
        if self.done {
            return None;
        }
        super::reap::wait_or_end(self.pid, timeout, escalation)
    }

    /// End the child's whole process group (`reap::end_group`, #1787): returns once the leader exits, and
    /// the reaper thread SIGKILLs what is left of the group when that step's grace runs out.
    #[cfg(unix)]
    pub(crate) fn end_group(self, escalation: &super::Escalation) -> Option<ExitStatus> {
        if self.done {
            return None;
        }
        super::reap::end_group(self.pid, escalation)
    }

    /// End the remote agent and its whole process group (#2474, `reap::wait_or_end_group`): wait up to
    /// `exit_grace` for it to exit by itself (its stdin closed), then [`super::TRANSPORT`]: `SIGTERM` to its
    /// group (ssh and what it started), `SIGKILL`, and a reap bounded by [`super::KILL_GRACE`]. However the
    /// agent exits, what is left of its group is SIGKILLed before it is reaped, and it is reaped or given up
    /// on before this returns. Its exit status, `None` when it was given up on.
    #[cfg(unix)]
    pub(crate) fn end_agent(self, exit_grace: Duration) -> Option<ExitStatus> {
        if self.done {
            return None;
        }
        super::reap::wait_or_end_group(self.pid, exit_grace, super::TRANSPORT)
    }

    /// Off Unix: wait up to `exit_grace` for the agent to exit by itself, then kill and reap it.
    #[cfg(not(unix))]
    pub(crate) fn end_agent(self, exit_grace: Duration) -> Option<ExitStatus> {
        self.wait_or_kill(std::time::Instant::now() + exit_grace)
    }

    /// Send `escalation`'s first signal now and leave the rest to the reaper thread (#1775).
    #[cfg(unix)]
    pub(crate) fn end_in_background(self, escalation: &'static super::Escalation) {
        if !self.done {
            super::reap::end_in_background(self.pid, escalation);
        }
    }

    /// Hand a language server's whole end to the reaper thread (RFC-0050, `reap::end_server`). From here
    /// the job owns the pid: the handle is done, and [`ChildHandle::exited`] answers `None`.
    #[cfg(unix)]
    pub(crate) fn end_server(
        &mut self,
        watch_until: Instant,
        wake: Option<crate::sched::Pump>,
    ) -> super::ServerJob {
        let job = super::reap::end_server(self.pid, watch_until, wake);
        self.done = true;
        job
    }

    /// Off Unix: kill the child and wait for it.
    #[cfg(not(unix))]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: ChildHandle's non-Unix teardown"
    )]
    pub(crate) fn kill_and_wait(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Off Unix: kill the child once; its exit is then seen by [`ChildHandle::exited`].
    #[cfg(not(unix))]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: ChildHandle's non-Unix kill"
    )]
    pub(crate) fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// Off Unix: wait for the child until `deadline`; past it, kill and reap it and return `None`.
    #[cfg(not(unix))]
    pub(crate) fn wait_or_kill(mut self, deadline: std::time::Instant) -> Option<ExitStatus> {
        loop {
            match self.exited() {
                Some(status) => return Some(status),
                None if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                None => {
                    self.kill_and_wait();
                    return None;
                }
            }
        }
    }
}

/// End a child no handle owns yet (its pid did not fit `pid_t`): through std, which knows it.
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a child spawned but not yet owned, ended through std"
)]
fn end_unowned(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// A look-only watch on a child's exit ([`ChildHandle::watch`]). Neither `Clone` nor `Copy`: it is a raw
/// pid, moved into the one thread that looks, so no copy outlives the handle's reap and peeks a reused pid.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct ExitWatch(libc::pid_t);

#[cfg(unix)]
impl ExitWatch {
    /// Whether the child has exited, without reaping it.
    pub(crate) fn exited(&self) -> bool {
        !matches!(super::reap::peek(self.0), Ok(None))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A liveness bound only: a wait that must end does so at once; past this it never will.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    fn sleeper(class: ChildClass) -> ChildHandle {
        let mut spec = Spec::new("sleep");
        spec.arg("300").stdin(Io::Null).stdout(Io::Null);
        spec.spawn(class).expect("sleep starts")
    }

    fn pid(child: &ChildHandle) -> libc::pid_t {
        libc::pid_t::try_from(child.id()).expect("a pid")
    }

    /// A cancellable wait returns as soon as `stop` says so, with the child still running and unreaped;
    /// counted by the calls to `stop`, not by time. The `:!` runner waits like this on CTRL-C.
    #[test]
    fn a_cancellable_wait_honours_breakcheck() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut child = sleeper(ChildClass::Shell);
            let mut calls = 0;
            let got = child.wait(None, || {
                calls += 1;
                calls == 3
            });
            let running = !child.has_exited();
            let _ = child.end(super::super::SHELL);
            let _ = tx.send((got.ok(), calls, running));
        });
        let (got, calls, running) = rx
            .recv_timeout(HANG_GUARD)
            .expect("the wait never honoured its stop");
        assert_eq!(
            got,
            Some(None),
            "the wait reports the child as still running"
        );
        assert_eq!(calls, 3, "it stopped at the first `true`");
        assert!(running, "the child was not reaped");
    }

    /// Once a wait has reaped the child, ending its handle signals nothing: the pid may already name
    /// another process (INV-CHILD). Read from the reap trace, not from time.
    #[test]
    fn a_reaped_child_is_never_signalled_through_its_handle() {
        let mut spec = Spec::new("sh");
        spec.args(["-c", "exit 3"]).stdin(Io::Null);
        let mut child = spec.spawn(ChildClass::Helper).expect("sh starts");
        let pid = pid(&child);
        let since = Instant::now();
        let status = child.wait(None, || false).expect("our child");
        assert_eq!(status.and_then(|s| s.code()), Some(3));
        assert_eq!(child.end(super::super::SHELL), None);
        let (_, events) = super::super::reap::trace::wait_end(pid, since, Duration::ZERO);
        assert!(
            !events
                .iter()
                .any(|(_, e)| matches!(e, super::super::reap::trace::Event::Signal { .. })),
            "a reaped child was signalled: {events:?}"
        );
    }

    /// Each class gets its own session (`Shell`, `setsid`) or its own process group (`Helper`,
    /// `Transport`; #1837, #1923, #2471).
    #[test]
    fn each_class_leads_its_own_session_or_group() {
        for class in [ChildClass::Shell, ChildClass::Helper, ChildClass::Transport] {
            let child = sleeper(class);
            let pid = pid(&child);
            // SAFETY: plain queries on our own running child.
            let (pgid, sid) = unsafe { (libc::getpgid(pid), libc::getsid(pid)) };
            let _ = child.end(super::super::SHELL);
            assert_eq!(pgid, pid, "{class:?} does not lead its own group");
            assert_eq!(
                sid == pid,
                class == ChildClass::Shell,
                "{class:?}: session {sid}, pid {pid}"
            );
        }
    }

    /// What a child's stdin, stdout and stderr are, as the child itself sees them: `N` for `/dev/null`
    /// (`-ef` compares the device and inode), `P` for a pipe, `?` for anything else (a terminal, a file).
    /// Told by its exit code, two bits a descriptor, as its stdout is one of the things looked at.
    fn stdio_of(spawn: impl FnOnce(Spec) -> io::Result<ChildHandle>) -> String {
        let script = "n=0; for f in 0 1 2; do k=0; if [ /dev/fd/$f -ef /dev/null ]; then k=1; \
                      elif [ -p /dev/fd/$f ]; then k=2; fi; n=$((n + (k << (2 * f)))); done; exit $n";
        let mut spec = Spec::new("sh");
        spec.args(["-c", script]);
        let mut child = spawn(spec).expect("sh starts");
        let code = child
            .wait(Some(Instant::now() + HANG_GUARD), || false)
            .expect("our child")
            .and_then(|s| s.code())
            .expect("sh exits");
        (0..3)
            .map(|f| match (code >> (2 * f)) & 3 {
                1 => 'N',
                2 => 'P',
                _ => '?',
            })
            .collect()
    }

    /// Set in the copy of this test binary that [`unset_stdio_is_null_and_stderr_is_the_classs`] runs.
    const STDIO_PROBE: &str = "RUSE_STDIO_PROBE";

    /// Stdio by class (#2474): a stdin or stdout the caller leaves unset is null, never the editor's
    /// terminal; stderr is null for every class but `Transport`, whose stderr is a pipe its client drains
    /// (never the terminal: a write there from the child's own process group stops it under `stty tostop`).
    /// A caller's sink replaces the class's. The checks run in a copy of this test binary whose stdin,
    /// stdout and stderr are pipes, so a stream a child inherited would read `P`, never `N`, however the
    /// test run itself was started (`</dev/null` included).
    #[test]
    fn unset_stdio_is_null_and_stderr_is_the_classs() {
        let name = "child::spec::tests::unset_stdio_is_null_and_stderr_is_the_classs";
        if std::env::var_os(STDIO_PROBE).is_some() {
            return stdio_by_class();
        }
        let mut run = Command::new(std::env::current_exe().expect("test binary path"));
        run.args([name, "--exact", "--test-threads=1", "--nocapture"])
            .env(STDIO_PROBE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut copy = crate::spawn_tethered(&mut run).expect("re-run the test binary");
        let stdin = copy.stdin.take(); // held open, not written, until the copy is done
        let out = copy.wait_with_output().expect("the copy ends");
        drop(stdin);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "the stdio checks failed\n--- stdout\n{stdout}\n--- stderr\n{stderr}"
        );
    }

    /// The checks of [`unset_stdio_is_null_and_stderr_is_the_classs`], in the copy with piped stdio.
    fn stdio_by_class() {
        for (fd, what) in [(0, "stdin"), (1, "stdout"), (2, "stderr")] {
            // SAFETY: an fstat into a zeroed struct; `fd` is one of this process's standard streams.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0, "{what}");
            assert_eq!(
                st.st_mode & libc::S_IFMT,
                libc::S_IFIFO,
                "the copy's {what} is a pipe"
            );
        }
        for class in [ChildClass::Shell, ChildClass::Helper] {
            assert_eq!(stdio_of(|s| s.spawn(class)), "NNN", "{class:?}");
        }
        let workspace = |s: Spec| {
            let trusted = Trusted::test(true).expect("a test token");
            s.spawn_workspace(&trusted, &EnvPolicy::default(), std::env::vars_os())
                .0
        };
        assert_eq!(stdio_of(workspace), "NNN", "the workspace class");
        assert_eq!(
            stdio_of(|s| s.spawn(ChildClass::Transport)),
            "NNP",
            "Transport"
        );
        // That pipe is the client's to drain, not the editor's own stderr passed on.
        let mut agent = Spec::new("true")
            .spawn(ChildClass::Transport)
            .expect("true starts");
        assert!(
            agent.take_stderr().is_some(),
            "Transport's stderr is piped to its client"
        );
        let _ = agent.wait(Some(Instant::now() + HANG_GUARD), || false);
        let (read, write) = io::pipe().expect("a pipe");
        let sink = stdio_of(|mut s| {
            s.stderr(write);
            s.spawn(ChildClass::Helper)
        });
        drop(read);
        assert_eq!(sink, "NNP", "a sink replaces the class's stderr");
    }
}
