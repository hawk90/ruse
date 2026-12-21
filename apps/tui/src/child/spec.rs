//! The one way to start a child process from a program and its arguments (INV-CHILD, RFC-0049 slice 1c):
//! [`Spec`] says what to run, [`Spec::spawn`] applies the whole spawn policy of its [`ChildClass`], and
//! the [`ChildHandle`] it returns carries every operation on the running child. A `Spec` never hands out
//! its [`std::process::Command`], and a `ChildHandle` never hands out its [`std::process::Child`] or a pid
//! to signal or reap by, so no other code can start, signal or reap a child (clippy bans the calls,
//! `clippy.toml`; `reap`'s pid functions are private to `child/`).
//!
//! | Class | Sites | Signals | Session or group | Environment | Registry |
//! | --- | --- | --- | --- | --- | --- |
//! | [`ChildClass::Shell`] | `:!`, `:r !`, `:w !`, the filters (`shell.rs`) | reset | own session (`setsid`, #1837) | inherited | no |
//! | [`ChildClass::Helper`] | the clipboard tools and their `PATH` probe (`clipboard.rs`) | reset | own group | inherited | no |
//! | [`ChildClass::Transport`] | `ruse agent`, `ssh … ruse agent` (`remote/`) | reset | own group | inherited | no |
//! | Workspace ([`Spec::spawn_workspace`]) | language servers (`lsp/client.rs`) | reset | own group | `lsp.env.*` policy | yes ([`super::groups`]) |
//! | Terminal ([`super::pty::spawn`]) | `:terminal` (`pty.rs`) | reset | own session, the PTY its terminal | `TERM`, … (`env.rs`) | no |
//!
//! Stdio stays the caller's to set ([`Spec::stdin`], [`Spec::stdout`], [`Spec::stderr`]); stdio by class
//! is #2474.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

use super::env::{EnvPolicy, EnvReport};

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
pub struct Spec(Command);

impl Spec {
    /// Run `program` (looked up on `PATH` when it has no `/`).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: the one place a Command is built"
    )]
    pub fn new(program: impl AsRef<OsStr>) -> Spec {
        Spec(Command::new(program))
    }

    /// Add one argument.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Spec {
        self.0.arg(arg);
        self
    }

    /// Add arguments.
    pub fn args<I, S>(&mut self, args: I) -> &mut Spec
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.0.args(args);
        self
    }

    /// Set one environment variable on top of what the class gives (a test points `PATH` at a mock).
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Spec {
        self.0.env(key, value);
        self
    }

    /// Run in `dir`.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Spec {
        self.0.current_dir(dir);
        self
    }

    /// The child's stdin.
    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Spec {
        self.0.stdin(cfg);
        self
    }

    /// The child's stdout.
    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Spec {
        self.0.stdout(cfg);
        self
    }

    /// The child's stderr.
    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Spec {
        self.0.stderr(cfg);
        self
    }

    /// The program, as given.
    pub fn get_program(&self) -> &OsStr {
        self.0.get_program()
    }

    /// The arguments, as given.
    pub fn get_args(&self) -> impl Iterator<Item = &OsStr> {
        self.0.get_args()
    }

    /// Start the child as `class`: every signal at its default action and none blocked (#1819), its own
    /// session (`Shell`) or process group (the rest), and the class's environment (#1934).
    pub(crate) fn spawn(self, class: ChildClass) -> io::Result<ChildHandle> {
        let mut cmd = self.0;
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
    /// it received and what was held back; it is made whether or not the child starts.
    pub(crate) fn spawn_workspace(
        self,
        policy: &EnvPolicy,
        outer: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> (io::Result<ChildHandle>, EnvReport) {
        let mut cmd = self.0;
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
        Spec(cmd)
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

    /// Take the child's stderr pipe.
    #[allow(
        dead_code,
        reason = "stderr by class is #2474; no site reads a child's stderr yet"
    )]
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

    /// `SIGKILL` the child's group and wait for the child, with no deadline. The remote agent's teardown
    /// as it stands; its SIGTERM-first escalation and bounded reap are #2474.
    #[cfg(unix)]
    pub(crate) fn kill_and_wait(mut self) {
        if self.done {
            return;
        }
        super::reap::signal(self.pid, libc::SIGKILL);
        let _ = self.wait(None, || false);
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
        spec.arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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
        spec.args(["-c", "exit 3"]).stdin(Stdio::null());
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
}
