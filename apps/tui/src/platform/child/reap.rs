//! Ending a child process (#1774): the one place that waits for a child, then signals, kills and reaps it.
//! The terminal's PTY child, the `:!` shell and the clipboard tools all go through it, each with its own
//! [`Escalation`].
//!
//! An escalation is a list of steps: send a signal, then give the child a grace period to exit. When the
//! last grace runs out the child is given up on (a process stuck in an uninterruptible sleep cannot be
//! reaped; leaking that zombie beats freezing the editor). Every signal goes to the child's process group
//! and to the child itself, so the child must lead its own group (`login_tty`, `process_group(0)`), and only
//! while the child is still unreaped ([`signal`]): a child already reaped is never signalled by its old pid.
//! The kernel holds a zombie for us to reap only while SIGCHLD is not ignored, so ruse puts SIGCHLD back to
//! its default action at startup (`crate::platform::signals::reset_child_reaping`).
//!
//! [`end`] runs an escalation on the calling thread; [`end_in_background`] sends the first signal and hands
//! the rest to one process-wide reaper thread, so closing a terminal never waits on its child (#1775).
//! [`finish_background`] waits for that thread at exit, and [`hurry_background`] first cuts short the
//! graces that only wait on a hangup (#1910). [`end_group`] (a cancelled `:!`, #1787) returns
//! once the group leader exits and leaves the SIGKILL of what is left of its group, at the end of the grace,
//! to that thread. [`end_server`] hands that thread a language server's whole end (RFC-0050, #2528): it
//! watches for the leader's exit to an absolute deadline, then sends its group `SIGTERM` and `SIGKILL`, and
//! reaps it, whatever the event loop is doing meanwhile.
//!
//! The waits poll `waitpid(pid, WNOHANG)` on the raw pid. Only `child::ChildHandle` calls them, and it
//! marks itself reaped once one of them reaps its child, so nothing waits on or signals that pid again.

#![cfg(unix)]

use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::sched::Pump;

/// One escalation step: send `signal`, then wait up to `grace` for the child to exit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    pub(crate) signal: libc::c_int,
    pub(crate) grace: Duration,
}

/// How a child is ended: the steps in order. The last step should send `SIGKILL`.
pub(crate) type Escalation = [Step];

/// How long a child may take to exit after `SIGKILL` before it is given up on.
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(2);

/// A cancelled shell command (`:!`, `:r !`, a filter): `SIGTERM`, then `SIGKILL` after 2 s, as nvim's
/// `proc_stop` does on CTRL-C (`KILL_TIMEOUT_MS`), so the command can clean up its temp files and locks
/// (#1748).
pub(crate) const SHELL: &Escalation = &[
    Step {
        signal: libc::SIGTERM,
        grace: Duration::from_secs(2),
    },
    Step {
        signal: libc::SIGKILL,
        grace: KILL_GRACE,
    },
];

/// The remote agent (`ruse agent`, or `ssh … ruse agent` and what ssh started, #2474): `SIGTERM` to its
/// group, so ssh can close its connection and the agent its files, then `SIGKILL` after 1 s, then the reap
/// within [`KILL_GRACE`], else it is given up on. Before it the client closes the agent's stdin and gives
/// it a grace to exit by itself (`ChildHandle::end_agent`).
pub(crate) const TRANSPORT: &Escalation = &[
    Step {
        signal: libc::SIGTERM,
        grace: Duration::from_secs(1),
    },
    Step {
        signal: libc::SIGKILL,
        grace: KILL_GRACE,
    },
];

/// How often a blocking wait polls `waitpid`.
const POLL: Duration = Duration::from_millis(2);

/// Send `sig` to `pid`'s process group and to `pid` itself (in case it left its group), but only while
/// `pid` is still our unreaped child ([`held`]): running, or exited and not yet waited for. Its pid and
/// group id stay reserved for it until it is reaped, so neither id can then name anyone else's process.
/// A pid that is no longer ours (already reaped, here or by the kernel) is left alone. The child must lead
/// its own group. Returns the instant after the send: a grace that follows the signal runs from it
/// (#2849), never from an earlier `now`.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: reap's pid functions, the sanctioned teardown in child/"
)]
fn signal(pid: libc::pid_t, sig: libc::c_int) -> Instant {
    let held = held(pid);
    #[cfg(test)]
    trace::record(pid, trace::Event::Signal { sig, sent: held });
    if held {
        // SAFETY: `pid` is our own unreaped child and leads its own process group; kill touches no memory.
        unsafe {
            libc::kill(-pid, sig);
            libc::kill(pid, sig);
        }
    }
    Instant::now()
}

/// Signal a registry member: only under the registry's lock (`live`) and only while it is listed, so its
/// reap (which leaves first) cannot have run.
pub(super) fn signal_member(
    live: &std::sync::MutexGuard<'_, Vec<libc::pid_t>>,
    pid: libc::pid_t,
    sig: libc::c_int,
) {
    if live.contains(&pid) {
        signal(pid, sig);
    }
}

/// Whether `pid` is still our child and unreaped, so its pid and group id are still its own: [`peek`]
/// answers (running or a zombie) instead of failing with `ECHILD`. Nothing is reaped.
fn held(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return false;
    }
    match peek(pid) {
        Ok(_) => true,
        Err(_e) => {
            #[cfg(test)]
            trace::record(pid, trace::Event::PeekFailed(_e.raw_os_error()));
            false
        }
    }
}

/// Reap `pid` if it has exited, without blocking. `Ok(None)` while it runs; `Err` when it is not (or no
/// longer) our child. The one place a child is reaped: once it has exited (seen without reaping it), it
/// leaves the group registry under the registry's lock, and only then is it reaped, so a suspend or a
/// watchdog pass that holds the lock never signals a pid this reap could have freed (INV-CHILD, #2472).
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: reap's pid functions, the sanctioned teardown in child/"
)]
fn try_reap(pid: libc::pid_t) -> io::Result<Option<ExitStatus>> {
    if peek(pid)?.is_none() {
        return Ok(None);
    }
    super::groups::leave(pid);
    loop {
        let mut status = 0;
        // SAFETY: `status` is a valid out-pointer; WNOHANG never blocks.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            #[cfg(test)]
            trace::record(pid, trace::Event::Waited);
            return Ok(Some(ExitStatus::from_raw(status)));
        }
        if r == 0 {
            return Ok(None);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Wait for `pid` to exit and reap it, giving up at `deadline` (`None`: no deadline) or as soon as `stop`
/// says so. `Ok(Some(status))` once reaped; `Ok(None)` when the wait ended first and the child still runs.
///
/// # Errors
/// When `pid` is not (or no longer) our child.
pub(crate) fn wait(
    pid: libc::pid_t,
    deadline: Option<Instant>,
    mut stop: impl FnMut() -> bool,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = try_reap(pid)? {
            return Ok(Some(status));
        }
        if deadline.is_some_and(|d| Instant::now() >= d) || stop() {
            return Ok(None);
        }
        std::thread::sleep(POLL);
    }
}

/// Run `escalation` on `pid` on this thread: each step signals it and waits out its grace. Returns the
/// exit status once it is reaped, or `None` when it outlived every step (or was not our child) and was
/// given up on.
pub(crate) fn end(pid: libc::pid_t, escalation: &Escalation) -> Option<ExitStatus> {
    for step in escalation {
        signal(pid, step.signal);
        match wait(pid, Some(Instant::now() + step.grace), || false) {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
    }
    None
}

/// Whether `pid` has exited, WITHOUT reaping it (`waitid` with `WNOWAIT`, on Linux and macOS alike). The
/// unreaped zombie keeps both its pid and its process group id from being reused, so the group can still be
/// signalled safely afterwards. `Ok(None)` while it runs; `Err` when it is not (or no longer) our child.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: reap's pid functions, the sanctioned teardown in child/"
)]
pub(crate) fn peek(pid: libc::pid_t) -> io::Result<Option<ExitStatus>> {
    let id = libc::id_t::try_from(pid).map_err(|_| io::Error::from_raw_os_error(libc::ECHILD))?;
    loop {
        // SAFETY: a zeroed siginfo_t is a valid out-value; waitid only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid out-pointer; WNOHANG never blocks and WNOWAIT leaves the child waitable.
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if r == 0 {
            // SAFETY: waitid filled a SIGCHLD siginfo (or left it zeroed); these read its child fields.
            let (got, status) = unsafe { (info.si_pid(), info.si_status()) };
            if got != pid {
                return Ok(None); // still running (POSIX leaves si_pid zero)
            }
            // Rebuild the wait(2) status word `ExitStatus` wraps from the siginfo's code. macOS also reports
            // a stop or a continue here despite `WEXITED` alone (#1923): the child still runs.
            let raw = match info.si_code {
                libc::CLD_EXITED => (status & 0xff) << 8,
                libc::CLD_DUMPED => status | 0x80,
                libc::CLD_KILLED => status, // the signal number
                _ => return Ok(None),       // CLD_STOPPED / CLD_CONTINUED / CLD_TRAPPED
            };
            return Ok(Some(ExitStatus::from_raw(raw)));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// How a command's whole process group is ended (#1787): `escalation` as in [`end`], but each grace watches
/// the leader without reaping it ([`peek`]). Once the leader exits, its status is returned at once (the
/// caller does not wait out the grace), and the reaper thread SIGKILLs whatever is left of its group when
/// that step's grace runs out, then reaps the leader. So a grandchild that ignores `SIGTERM` (`trap ''
/// TERM`, a daemon-like helper) does not outlive the cancel, while one that handles it still gets the whole
/// grace to clean up. nvim stops at the leader (`children_kill_cb` skips a job that has exited); this is a
/// deliberate improvement over it. The leader's unreaped zombie holds the group id until the SIGKILL, so
/// that signal cannot reach a stranger's group. `None` when the leader outlived every step (given up on) or
/// was not our child.
pub(crate) fn end_group(pid: libc::pid_t, escalation: &Escalation) -> Option<ExitStatus> {
    for step in escalation {
        signal(pid, step.signal);
        let deadline = Instant::now() + step.grace;
        loop {
            match peek(pid) {
                Ok(Some(status)) => {
                    if step.signal == libc::SIGKILL || !reaper::hand_off_exited(pid, deadline) {
                        // The group was already SIGKILLed, or there is no reaper thread: end what is left
                        // of the group now and reap the leader here.
                        signal(pid, libc::SIGKILL);
                        let _ = try_reap(pid);
                    }
                    return Some(status);
                }
                Ok(None) if Instant::now() >= deadline => break,
                Ok(None) => std::thread::sleep(POLL),
                Err(_) => return None,
            }
        }
    }
    None
}

/// Wait up to `timeout` for `pid` to exit; if it has not, run `escalation` on it. Either way it is reaped
/// (or given up on) before this returns. The exit status when it exited by itself in time; `None` when it
/// had to be ended (or was not our child). A leader that exits by itself leaves its group alone: a
/// clipboard tool (`Helper`) may exit once it has forked the process that serves the selection, which
/// must outlive it. A child whose group must end with it uses [`wait_or_end_group`].
pub(crate) fn wait_or_end(
    pid: libc::pid_t,
    timeout: Duration,
    escalation: &Escalation,
) -> Option<ExitStatus> {
    match wait(pid, Some(Instant::now() + timeout), || false) {
        Ok(Some(status)) => Some(status),
        Ok(None) => {
            let _ = end(pid, escalation);
            None
        }
        Err(_) => None,
    }
}

/// End `pid`'s whole process group on this thread, after a first grace of `timeout` for the leader to exit
/// by itself (the remote agent, #2474): then `escalation`, a step at a time, each grace watching the leader
/// without reaping it ([`peek`]). Whenever the leader is seen exited, by itself or on a signal, whatever is
/// left of its group is SIGKILLed (unless that step already sent SIGKILL) while the leader's zombie still
/// holds the group id, and only then is the leader reaped: no member outlives its leader's end, the rule
/// [`end_group`] keeps (there the reaper thread sends that SIGKILL when the step's grace runs out; here it
/// is sent at once, so the caller is done when this returns). The leader's exit status; `None` when it
/// outlived every step (given up on) or was not our child.
pub(crate) fn wait_or_end_group(
    pid: libc::pid_t,
    timeout: Duration,
    escalation: &Escalation,
) -> Option<ExitStatus> {
    let first = std::iter::once((None, timeout));
    let steps = escalation.iter().map(|s| (Some(s.signal), s.grace));
    for (sent, grace) in first.chain(steps) {
        if let Some(sig) = sent {
            signal(pid, sig);
        }
        let deadline = Instant::now() + grace;
        loop {
            match peek(pid) {
                Ok(Some(status)) => {
                    if sent != Some(libc::SIGKILL) {
                        signal(pid, libc::SIGKILL);
                    }
                    let _ = try_reap(pid);
                    return Some(status);
                }
                Ok(None) if Instant::now() >= deadline => break,
                Ok(None) => std::thread::sleep(POLL),
                Err(_) => return None,
            }
        }
    }
    None
}

/// Send `escalation`'s first signal to `pid` now and leave the rest to the reaper thread, so the caller
/// never waits on the child (#1775). Falls back to [`end`] on this thread when no reaper thread can be
/// started.
pub(crate) fn end_in_background(pid: libc::pid_t, escalation: &'static Escalation) {
    let Some(first) = escalation.first() else {
        return;
    };
    signal(pid, first.signal);
    if !reaper::hand_off(pid, escalation) {
        // No reaper thread: run the rest here, bounded.
        if let Ok(None) = wait(pid, Some(Instant::now() + first.grace), || false) {
            let _ = end(pid, &escalation[1..]);
        }
    }
}

/// At exit (#1910): every child handed to the reaper whose running step sent `signal` (and every child
/// handed off later) has that step's grace cut to at most `floor` from now, so the reaper moves it to its
/// next step then instead of when the full grace runs out. A grace is never lengthened, steps that sent
/// another signal keep theirs, and a child that exits in the meantime is reaped without being signalled
/// again ([`signal`] only reaches an unreaped child). Stays in force for the rest of the process.
pub(crate) fn hurry_background(signal: libc::c_int, floor: Duration) {
    reaper::hurry(signal, floor);
}

/// End now the grace running for `pid` on the reaper thread: a held group leader's group is SIGKILLed, a
/// child in its escalation moves to its next step, as if that grace had run out. A test seam (#2508): a
/// test hands a child off with a grace no load outlasts ([`super::Step`] of `HANG_GUARD`), checks what was
/// done to it before the grace ended (an event: the trace), then ends the grace itself. A pid the reaper
/// does not hold is ignored.
#[cfg(test)]
pub(crate) fn release(pid: libc::pid_t) {
    reaper::release(pid);
}

/// Wait (at most `limit`) for every child handed to the reaper to be reaped or given up on. Called once
/// at exit, so no child outlives the editor (#1775).
pub(crate) fn finish_background(limit: Duration) {
    reaper::wait_idle(limit);
}

/// A language server's end handed to the reaper thread ([`end_server`], RFC-0050): the caller's handle on it.
/// The job owns every signal and the reap of its pid; the caller only reads [`ServerJob::is_done`] and may
/// cut the watch short ([`ServerJob::hurry`]).
pub(crate) struct ServerJob {
    /// Which job a hurry is for (a pid could be reused once the job reaped it).
    id: u64,
    /// Set once the server is reaped or given up on.
    done: Arc<AtomicBool>,
    /// No reaper thread could be started: the job is run on the caller's thread by
    /// [`ServerJob::run_here`], bounded by the same schedule.
    here: Option<ServerEnd>,
}

impl ServerJob {
    /// The server was reaped or given up on.
    pub(crate) fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Cut the watch for the leader's exit to end no later than `until` (`exit` was written, or the flush
    /// is over): a cut never lengthens it, and one after the watch ended does nothing. Sent to the reaper
    /// as a message that is not a job, so it never counts as pending ([`finish_background`]).
    pub(crate) fn hurry(&mut self, until: Instant) {
        if self.is_done() {
            return;
        }
        match &mut self.here {
            Some(end) => end.cut(until),
            None => reaper::hurry_server(self.id, until),
        }
    }

    /// With no reaper thread, run the job to its end on this thread (bounded by its schedule); otherwise
    /// nothing. The caller runs it once `exit` was written and flushed, so the watch is the server's own.
    pub(crate) fn run_here(&mut self) {
        let Some(mut end) = self.here.take() else {
            return;
        };
        while !end.step(Instant::now()) {
            std::thread::sleep(POLL);
        }
    }
}

/// The next [`ServerJob`]'s id.
static NEXT_SERVER: AtomicU64 = AtomicU64::new(1);

/// Hand language server `pid`'s end to the reaper thread (RFC-0050): until `watch_until` it watches for
/// the leader's exit without signalling, and on that exit SIGKILLs what is left of its group and reaps it;
/// when the watch runs out it sends the group `SIGTERM`, then after `lsp::process::TERM_GRACE` (or at the
/// leader's exit) `SIGKILL`, and reaps the leader within [`KILL_GRACE`], else gives up on it (the zombie
/// leaks). Just before the `SIGKILL`'s reap the pid leaves the group registry (`child::groups`), so suspend and the
/// watchdog never signal a reaped pid. When it ends, the job sets its done flag and wakes the loop through
/// `wake`, a pump no lane owns (`None`: a blocking driver, which looks at the flag). When no reaper thread
/// can be started the job runs on the caller's thread instead ([`ServerJob::run_here`]), and that is
/// logged.
pub(crate) fn end_server(pid: libc::pid_t, watch_until: Instant, wake: Option<Pump>) -> ServerJob {
    let done = Arc::new(AtomicBool::new(false));
    let id = NEXT_SERVER.fetch_add(1, Ordering::Relaxed);
    let end = ServerEnd {
        id,
        pid,
        phase: EndPhase::Watch(watch_until),
        done: Arc::clone(&done),
        wake,
    };
    let here = if reaper::hand_off_server(&end) {
        None
    } else {
        crate::observe::log::degrade("lsp", "no_reaper_thread", "");
        Some(end)
    };
    ServerJob { id, done, here }
}

/// Where a language server's end stands, on the reaper thread.
#[derive(Clone)]
struct ServerEnd {
    id: u64,
    pid: libc::pid_t,
    phase: EndPhase,
    done: Arc<AtomicBool>,
    wake: Option<Pump>,
}

/// A [`ServerEnd`]'s step and when it runs out.
#[derive(Clone, Copy, Debug)]
enum EndPhase {
    /// Watching for the leader's exit, no signal sent yet.
    Watch(Instant),
    /// The group was sent `SIGTERM`.
    Term(Instant),
    /// The group was sent `SIGKILL`: reaping the leader.
    Kill(Instant),
}

impl ServerEnd {
    /// Cut the watch to end no later than `until`.
    fn cut(&mut self, until: Instant) {
        if let EndPhase::Watch(w) = &mut self.phase {
            *w = (*w).min(until);
        }
    }

    /// One look at the server at `now`. Whether its end is over (reaped or given up on): its done flag is
    /// then set and the loop woken.
    fn step(&mut self, now: Instant) -> bool {
        if let EndPhase::Watch(until) | EndPhase::Term(until) = self.phase {
            match peek(self.pid) {
                // Exited: what is left of its group goes now (`end_all`'s rule before RFC-0050).
                Ok(Some(_)) => self.kill(),
                Ok(None) if now < until => return false,
                Ok(None) => {
                    if let EndPhase::Watch(_) = self.phase {
                        let sent = signal(self.pid, libc::SIGTERM);
                        self.phase = EndPhase::Term(sent + crate::lsp::process::TERM_GRACE);
                        return false;
                    }
                    self.kill();
                }
                // Not (or no longer) our child: nothing to signal or reap.
                Err(_) => {
                    super::groups::leave(self.pid);
                    #[cfg(test)]
                    trace::record(self.pid, trace::Event::Reaped(None));
                    return self.finish();
                }
            }
        }
        let EndPhase::Kill(until) = self.phase else {
            return false;
        };
        let reaped = try_reap(self.pid);
        if matches!(reaped, Ok(None)) && now < until {
            return false;
        }
        #[cfg(test)]
        trace::record(
            self.pid,
            match reaped {
                Ok(None) => trace::Event::GaveUp, // the zombie leaks
                // `Err` is ECHILD: nothing left to reap.
                done => trace::Event::Reaped(done.ok().flatten()),
            },
        );
        self.finish()
    }

    /// `SIGKILL` the group and start the reap's grace. The pid leaves the group registry just before its
    /// reap (`try_reap`).
    fn kill(&mut self) {
        let sent = signal(self.pid, libc::SIGKILL);
        self.phase = EndPhase::Kill(sent + KILL_GRACE);
    }

    /// The end is over: set the done flag, then wake the loop. Always `true`.
    fn finish(&mut self) -> bool {
        self.done.store(true, Ordering::Release);
        if let Some(wake) = &self.wake {
            wake.wake();
        }
        true
    }
}

/// Test-only record of what was done to each child (#2143): every [`signal`] (sent, or skipped because
/// [`peek`] no longer held the pid, with its error), and the reaper thread's reap or give-up. A test waits
/// on the end event itself instead of polling the pid against wall time, and prints the trace when the
/// event does not come.
#[cfg(test)]
pub(crate) mod trace {
    use std::process::ExitStatus;
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    /// One thing done to a child. The fields are read only through `Debug`, in a failure message.
    #[derive(Clone, Copy, Debug)]
    #[allow(dead_code)]
    pub(crate) enum Event {
        /// [`super::signal`] ran: `sent` is false when it skipped the child as no longer held.
        Signal { sig: libc::c_int, sent: bool },
        /// [`super::peek`] failed (the raw OS error), so [`super::signal`] skipped the child.
        PeekFailed(Option<i32>),
        /// The reaper thread reaped it (`None`: it was already gone, ECHILD).
        Reaped(Option<ExitStatus>),
        /// The reaper thread outlived the last step and gave up on it.
        GaveUp,
        /// `waitpid` reaped it, at that moment (the `Reaped` that ends a reaper's job comes after).
        Waited,
        /// The pid left the group registry (`child::groups::leave`, just before its reap).
        Unregistered,
        /// The loop looked at the server pid's exit (`ChildHandle::exited`).
        Peeked,
    }

    /// The events for one child, each with how long after the wait's `since` it happened.
    pub(crate) type Trace = Vec<(Duration, Event)>;

    /// Every event so far, with its pid and when it happened. Grows for the life of the test binary.
    static LOG: Mutex<Vec<(libc::pid_t, Instant, Event)>> = Mutex::new(Vec::new());
    /// Signalled on every new event.
    static CHANGED: Condvar = Condvar::new();

    pub(crate) fn record(pid: libc::pid_t, event: Event) {
        LOG.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((pid, Instant::now(), event));
        CHANGED.notify_all();
    }

    /// Wait (at most `limit`) for the reaper thread to reap or give up on `pid`, counting only events at or
    /// after `since`. Returns when the end event came (`None` when `limit` ran out first) and every event
    /// for `pid` since `since`, for a failure message.
    pub(crate) fn wait_end(
        pid: libc::pid_t,
        since: Instant,
        limit: Duration,
    ) -> (Option<(Instant, Event)>, Trace) {
        wait_for(pid, since, limit, |e| {
            matches!(e, Event::Reaped(_) | Event::GaveUp)
        })
    }

    /// Whether `trace` holds a sent `sig`.
    pub(crate) fn sent(trace: &Trace, sig: libc::c_int) -> bool {
        trace
            .iter()
            .any(|&(_, e)| matches!(e, Event::Signal { sig: s, sent: true } if s == sig))
    }

    /// The events for `pid` so far, at or after `since` (no wait).
    pub(crate) fn so_far(pid: libc::pid_t, since: Instant) -> Trace {
        wait_for(pid, since, Duration::ZERO, |_| false).1
    }

    /// Wait (at most `limit`) for the first event for `pid` at or after `since` that `want` picks (#2508:
    /// a sent signal, say). Returns it (`None` when `limit` ran out first) and every event for `pid` since
    /// `since`.
    pub(crate) fn wait_for(
        pid: libc::pid_t,
        since: Instant,
        limit: Duration,
        want: impl Fn(&Event) -> bool,
    ) -> (Option<(Instant, Event)>, Trace) {
        let deadline = Instant::now() + limit;
        let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let mine: Vec<(Instant, Event)> = log
                .iter()
                .filter(|(p, at, _)| *p == pid && *at >= since)
                .map(|&(_, at, e)| (at, e))
                .collect();
            let end = mine.iter().copied().find(|(_, e)| want(e));
            let left = deadline.saturating_duration_since(Instant::now());
            if end.is_some() || left.is_zero() {
                let trace = mine.into_iter().map(|(at, e)| (at - since, e)).collect();
                return (end, trace);
            }
            log = CHANGED
                .wait_timeout(log, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// The one reaper thread (#1775): [`end_in_background`] hands it each signalled child, and it runs the rest
/// of each escalation for all of them at once; [`end_server`] hands it a language server's whole end.
/// Started on the first hand-off and kept for the life of the process, so ending any number of children
/// costs one thread.
mod reaper {
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use super::{signal, try_reap, Escalation, ServerEnd};

    /// How often the reaper polls `waitpid` while it has children in hand.
    const POLL: Duration = Duration::from_millis(5);

    /// A child handed off: already sent its escalation's first signal, or (`hold` set) an exited group
    /// leader whose zombie is kept until `hold`, when what is left of its group is SIGKILLed (#1787).
    struct Job {
        pid: libc::pid_t,
        escalation: &'static Escalation,
        hold: Option<Instant>,
    }

    /// What a held leader's job runs once its group was SIGKILLed: only the reap.
    const KILLED: &Escalation = &[super::Step {
        signal: libc::SIGKILL,
        grace: super::KILL_GRACE,
    }];

    /// What the reaper's inbox carries.
    enum Msg {
        /// A child to end (counted in `PENDING`).
        Child(Job),
        /// A language server to end (counted in `PENDING`).
        Server(ServerEnd),
        /// Cut server job `id`'s watch to end no later than this (not a job: never counted).
        Hurry(u64, Instant),
        /// End the running grace of child `pid` now (`super::release`; not a job: never counted).
        #[cfg(test)]
        Release(libc::pid_t),
    }

    /// The reaper's inbox, or `None` when its thread could not be started.
    static INBOX: OnceLock<Option<Sender<Msg>>> = OnceLock::new();
    /// Children and servers handed off and not yet reaped or given up on.
    static PENDING: Mutex<usize> = Mutex::new(0);
    /// Signalled whenever `PENDING` drops.
    static IDLE: Condvar = Condvar::new();
    /// Set by [`hurry`] at exit: a step that sent this signal waits at most this long from now (#1910).
    static HURRY: Mutex<Option<(libc::c_int, Duration)>> = Mutex::new(None);

    /// Cut short every grace that follows `signal` to at most `floor` from now (see `hurry_background`).
    pub(super) fn hurry(signal: libc::c_int, floor: Duration) {
        *HURRY.lock().unwrap_or_else(PoisonError::into_inner) = Some((signal, floor));
    }

    /// Give `pid` to the reaper. `false` when there is no reaper thread, so the caller must end it itself.
    pub(super) fn hand_off(pid: libc::pid_t, escalation: &'static Escalation) -> bool {
        send(Job {
            pid,
            escalation,
            hold: None,
        })
    }

    /// Give the reaper `pid`, an exited but unreaped group leader: at `until` it SIGKILLs what is left of
    /// the group, then reaps the leader (#1787). `false` when there is no reaper thread.
    pub(super) fn hand_off_exited(pid: libc::pid_t, until: Instant) -> bool {
        send(Job {
            pid,
            escalation: KILLED,
            hold: Some(until),
        })
    }

    /// Give the reaper language server `end` (a copy: the caller keeps `end` to run it itself when this
    /// is `false`, there is no reaper thread).
    pub(super) fn hand_off_server(end: &ServerEnd) -> bool {
        counted(Msg::Server(end.clone()))
    }

    /// Cut server job `id`'s watch (see `ServerJob::hurry`). Not a job: `PENDING` is untouched, so
    /// `wait_idle` never waits for a message that ends nothing.
    pub(super) fn hurry_server(id: u64, until: Instant) {
        if let Some(Some(tx)) = INBOX.get() {
            let _ = tx.send(Msg::Hurry(id, until));
        }
    }

    /// End child `pid`'s running grace (see `super::release`). Not a job: `PENDING` is untouched.
    #[cfg(test)]
    pub(super) fn release(pid: libc::pid_t) {
        if let Some(Some(tx)) = INBOX.get() {
            let _ = tx.send(Msg::Release(pid));
        }
    }

    /// Queue `job` for the reaper thread, starting it on first use.
    fn send(job: Job) -> bool {
        counted(Msg::Child(job))
    }

    /// Queue `msg`, a job, for the reaper thread (starting it on first use) and count it pending.
    fn counted(msg: Msg) -> bool {
        let inbox = INBOX.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("reaper".into())
                .spawn(move || run(&rx))
                .ok()
                .map(|_| tx)
        });
        let Some(tx) = inbox else {
            return false;
        };
        *PENDING.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        if tx.send(msg).is_ok() {
            return true;
        }
        done(); // the reaper is gone (it never exits, but never leak the count)
        false
    }

    /// Block until no handed-off child is pending, or `limit` passes.
    pub(super) fn wait_idle(limit: Duration) {
        let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = IDLE
            .wait_timeout_while(pending, limit, |n| *n > 0)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// How many children and servers are pending (a test).
    #[cfg(test)]
    pub(super) fn pending() -> usize {
        *PENDING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One child handed off: reaped, or given up on.
    fn done() {
        let mut n = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        *n = n.saturating_sub(1);
        IDLE.notify_all();
    }

    /// Where one child stands in its escalation.
    struct Child {
        pid: libc::pid_t,
        escalation: &'static Escalation,
        /// The step whose grace is running (its signal was sent).
        step: usize,
        /// When that grace ends.
        deadline: Instant,
        /// An exited leader kept unreaped until `deadline`, when its group is SIGKILLed (#1787).
        held: bool,
    }

    /// The reaper loop: take new children, SIGKILL the groups of held leaders whose hold ran out, reap the
    /// ones that exited, move the ones whose grace ran out to their next step, and give up on the ones that
    /// outlast the last step; and step each language server's end.
    fn run(inbox: &Receiver<Msg>) {
        let mut children: Vec<Child> = Vec::new();
        let mut servers: Vec<ServerEnd> = Vec::new();
        loop {
            let idle = children.is_empty() && servers.is_empty();
            let next = if idle {
                inbox.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                inbox.recv_timeout(POLL)
            };
            match next {
                Ok(Msg::Server(end)) => servers.push(end),
                Ok(Msg::Hurry(id, until)) => {
                    servers
                        .iter_mut()
                        .filter(|s| s.id == id)
                        .for_each(|s| s.cut(until));
                }
                #[cfg(test)]
                Ok(Msg::Release(pid)) => {
                    let now = Instant::now();
                    children
                        .iter_mut()
                        .filter(|c| c.pid == pid)
                        .for_each(|c| c.deadline = c.deadline.min(now));
                }
                Ok(Msg::Child(job)) => children.push(Child {
                    pid: job.pid,
                    escalation: job.escalation,
                    step: 0,
                    deadline: job.hold.unwrap_or_else(|| {
                        Instant::now() + job.escalation.first().map_or(Duration::ZERO, |s| s.grace)
                    }),
                    held: job.hold.is_some(),
                }),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) if idle => return,
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
            }
            // HURRY before `now` (#2849): a cut set after some instant is then never applied from a `now` before it.
            let hurry = *HURRY.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            children.retain_mut(|c| {
                if c.held {
                    if now < c.deadline {
                        return true; // the zombie holds the group id until then
                    }
                    let sent = signal(c.pid, libc::SIGKILL); // what is left of the group
                    c.held = false;
                    c.deadline = sent + c.escalation.first().map_or(Duration::ZERO, |s| s.grace);
                }
                // `Err` is ECHILD: nothing left to reap.
                let reaped = try_reap(c.pid);
                if !matches!(reaped, Ok(None)) {
                    #[cfg(test)]
                    super::trace::record(c.pid, super::trace::Event::Reaped(reaped.ok().flatten()));
                    done();
                    return false;
                }
                if let Some((sig, floor)) = hurry {
                    if c.escalation.get(c.step).is_some_and(|s| s.signal == sig) {
                        // The earliest cut wins: `now` only grows, so a later pass never extends it.
                        c.deadline = c.deadline.min(now + floor);
                    }
                }
                if now < c.deadline {
                    return true;
                }
                c.step += 1;
                let Some(step) = c.escalation.get(c.step) else {
                    #[cfg(test)]
                    super::trace::record(c.pid, super::trace::Event::GaveUp);
                    done(); // give up: the zombie leaks
                    return false;
                };
                c.deadline = signal(c.pid, step.signal) + step.grace;
                true
            });
            servers.retain_mut(|s| {
                if s.step(now) {
                    done();
                    return false;
                }
                true
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    /// A short escalation for the tests: `SIGTERM`, then `SIGKILL` after 300 ms.
    const QUICK: &Escalation = &[
        Step {
            signal: libc::SIGTERM,
            grace: Duration::from_millis(300),
        },
        Step {
            signal: libc::SIGKILL,
            grace: KILL_GRACE,
        },
    ];

    use crate::{gone_now, gone_within, HANG_GUARD};

    /// [`QUICK`] with a [`HANG_GUARD`]-long SIGTERM grace, for a test whose point is that a trap runs
    /// within the grace: a short grace is a race the trap loses under load, while a trap that never runs
    /// still ends in a SIGKILL that the test sees (#2290).
    const PATIENT: &Escalation = &[
        Step {
            signal: libc::SIGTERM,
            grace: HANG_GUARD,
        },
        Step {
            signal: libc::SIGKILL,
            grace: KILL_GRACE,
        },
    ];

    /// Spawn `sh -c script` leading its own group, and wait until it prints `READY` (its traps are set).
    fn spawn_ready(script: &str) -> (Child, libc::pid_t) {
        let (child, pid, lines) = spawn_lines(script, 1);
        assert_eq!(lines[0].trim(), "READY");
        (child, pid)
    }

    /// Spawn `sh -c script` leading its own group, and return the first `n` lines it prints.
    fn spawn_lines(script: &str, n: usize) -> (Child, libc::pid_t, Vec<String>) {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("sh spawns");
        let mut out = BufReader::new(child.stdout.take().expect("piped stdout"));
        let lines = (0..n)
            .map(|_| {
                let mut line = String::new();
                out.read_line(&mut line).expect("a line");
                line
            })
            .collect();
        let pid = libc::pid_t::try_from(child.id()).expect("pid fits");
        (child, pid, lines)
    }

    /// `script` with `{UNTIL_ORPHANED}` replaced by that wait: a child that never ends by itself waits only
    /// while this test runs, past [`HANG_GUARD`] but not past a killed run (#2297, #2552).
    fn nap(script: &str) -> String {
        script.replace("{UNTIL_ORPHANED}", crate::UNTIL_ORPHANED)
    }

    /// Spawn a wait in process group `group` (0: a new group it leads). It reads its stdin, a pipe the
    /// returned [`Child`] holds, so it cannot end by itself while a test still counts on it running (#2297),
    /// and it ends with this test process, whose death closes the pipe (#2552); each test kills it.
    ///
    /// The wait is a loop of shell builtins: it never forks or execs, so a stop signal stops it at once. A
    /// wait that forked its naps ([`crate::UNTIL_ORPHANED`]) could miss the stop: dash runs each `sleep`
    /// through `vfork`, and a group stop that caught the vfork child before its exec left the shell in `D`
    /// (waiting for that child) until the SIGCONT, never `T` (Linux CI, 2026-12-22).
    fn spawn_sleep(group: libc::pid_t) -> (Child, libc::pid_t) {
        let child = Command::new("sh")
            .args(["-c", "while read -r _; do :; done"])
            .stdin(Stdio::piped())
            .process_group(group)
            .spawn()
            .expect("sleep spawns");
        let pid = libc::pid_t::try_from(child.id()).expect("pid fits");
        (child, pid)
    }

    /// Wait (at most [`HANG_GUARD`]) until `ps` shows `pid` stopped (`stopped`) or no longer stopped. A
    /// stop takes effect only once the child is scheduled, so a fixed sleep could look too early and find
    /// it still running, which `peek` rightly calls running too (#2297).
    fn await_stopped(pid: libc::pid_t, stopped: bool) {
        let until = Instant::now() + HANG_GUARD;
        loop {
            let out = Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .expect("ps runs");
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if stat.starts_with('T') == stopped {
                return;
            }
            assert!(
                Instant::now() < until,
                "{pid} never got to stopped = {stopped}: {stat:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// #1923: a stopped (then continued) child is still running: `peek` does not report the stop as an exit.
    #[test]
    fn a_stopped_child_has_not_exited() {
        let (mut child, pid) = spawn_sleep(0);
        signal(pid, libc::SIGSTOP);
        await_stopped(pid, true);
        let stopped = peek(pid);
        signal(pid, libc::SIGCONT);
        await_stopped(pid, false);
        let continued = peek(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(matches!(stopped, Ok(None)), "stopped: {stopped:?}");
        assert!(matches!(continued, Ok(None)), "continued: {continued:?}");
    }

    /// #1748: a child that traps SIGTERM gets to clean up and exit within the grace; it is not SIGKILLed.
    #[test]
    fn a_child_that_traps_sigterm_cleans_up_and_exits_in_the_grace() {
        // #2311: it loops only while the test runs, so a killed run does not leave it behind.
        let (_child, pid) = spawn_ready(&format!(
            "trap 'exit 7' TERM; echo READY; {}",
            crate::UNTIL_ORPHANED
        ));
        let status = end(pid, PATIENT).expect("reaped");
        assert_eq!(
            status.code(),
            Some(7),
            "the trap did not end it: {status:?}"
        );
        assert!(gone_now(pid));
    }

    /// #1774: a child that ignores SIGTERM is SIGKILLed once the grace runs out, and reaped.
    #[test]
    fn a_child_that_ignores_sigterm_is_killed_after_the_grace() {
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let t0 = Instant::now();
        let status = end(pid, QUICK).expect("reaped");
        let took = t0.elapsed();
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        // The grace is the contract: load can only lengthen it, so the lower bound is strict. The upper
        // bound is only a hang guard (load stretches the kill and the reap); the child sleeps past it.
        assert!(took >= QUICK[0].grace, "killed before the grace: {took:?}");
        assert!(took < HANG_GUARD, "never killed: {took:?}");
        assert!(gone_now(pid));
    }

    /// #1774: a child that never exits is ended when the wait times out, within the timeout and the grace.
    #[test]
    fn a_child_that_never_exits_is_ended_at_the_timeout() {
        let (_child, pid) = spawn_ready(&nap("echo READY; {UNTIL_ORPHANED}"));
        let timeout = Duration::from_millis(100);
        let t0 = Instant::now();
        let got = wait_or_end(pid, timeout, QUICK);
        let took = t0.elapsed();
        assert!(got.is_none(), "{got:?}");
        // As above: the timeout is a strict lower bound, the upper bound a hang guard (#2290).
        assert!(took >= timeout, "ended before the timeout: {took:?}");
        assert!(took < HANG_GUARD, "never ended: {took:?}");
        assert!(gone_now(pid));
    }

    /// A child that exits in time hands back its own status.
    #[test]
    fn a_child_that_exits_in_time_keeps_its_status() {
        let (_child, pid) = spawn_ready("echo READY; exit 3");
        // The child exits by itself, so the wait is bounded by the hang guard, not a timeout load can
        // outlast and end it by (#2297).
        let got = wait_or_end(pid, HANG_GUARD, QUICK);
        assert_eq!(got.and_then(|s| s.code()), Some(3));
    }

    /// #1787: ending a group returns once its leader exits, with the leader's own status; a member that
    /// ignores SIGTERM keeps running through the grace and is SIGKILLed when it runs out; the leader is
    /// reaped after that.
    ///
    /// #2290: the member says `READY` once its trap is set, and the leader keeps SIGTERM's default action,
    /// so the kernel ends it without it having to be scheduled. #2508: the grace is [`PATIENT`]'s (the hang
    /// guard), so no load runs it out: when the cancel returns, the trace shows no SIGKILL and the member
    /// runs (the cancel did not wait out the grace, and the reaper holds the group until the grace ends);
    /// the test then ends the grace itself ([`release`]), and the group's SIGKILL follows.
    #[test]
    fn ending_a_group_kills_a_member_that_ignores_sigterm_after_the_grace() {
        let (_child, pid, lines) = spawn_lines(
            &nap("(trap '' TERM; echo READY; {UNTIL_ORPHANED}) & echo $!; wait"),
            2,
        );
        // The member's pid and its READY come in either order.
        assert!(lines.iter().any(|l| l.trim() == "READY"), "{lines:?}");
        let member: libc::pid_t = lines
            .iter()
            .find(|l| l.trim() != "READY")
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or_else(|| panic!("the member's pid: {lines:?}"));
        let since = Instant::now();
        let status = end_group(pid, PATIENT).expect("the leader exited");
        let at_return = crate::platform::child::reap::trace::so_far(pid, since);
        let ran = !gone_now(member);
        release(pid);
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        // Killed, the member is a zombie until its new parent (init) reaps it.
        let alive = !gone_within(member, HANG_GUARD);
        if alive {
            // SAFETY: `member` is the test's own grandchild; do not leak it past a failure.
            unsafe { libc::kill(member, libc::SIGKILL) };
        }
        // The leader's own status (its SIGTERM), not the group's SIGKILL.
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
        assert!(
            !crate::platform::child::reap::trace::sent(&at_return, libc::SIGKILL),
            "the group was SIGKILLed before the grace ended: {at_return:?}"
        );
        assert!(ran, "the member did not run through the grace");
        assert!(end.is_some(), "the leader was never reaped: {events:?}");
        assert!(
            signal_at(&events, libc::SIGTERM) < signal_at(&events, libc::SIGKILL),
            "{events:?}"
        );
        assert!(!alive, "the member that ignores SIGTERM survived");
    }

    /// #1787: a leader that ignores SIGTERM is SIGKILLed with its group, and its status says so.
    #[test]
    fn ending_a_group_whose_leader_ignores_sigterm_reports_the_kill() {
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let status = end_group(pid, QUICK).expect("reaped");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(gone_now(pid));
    }

    /// #1905: once a child is reaped, `signal` leaves its old pid and group id alone. Here the group id
    /// still names a live process (a second child that joined the group), so a signal sent without the
    /// check would reach it.
    #[test]
    fn a_reaped_child_is_not_signalled() {
        let (mut leader, pid) = spawn_sleep(0);
        let (mut member, _) = spawn_sleep(pid);
        let _ = leader.kill();
        let status = wait(pid, Some(Instant::now() + HANG_GUARD), || false);
        assert!(matches!(status, Ok(Some(_))), "{status:?}");
        // SAFETY: signal 0 only probes whether the group has a member.
        let group_alive = unsafe { libc::kill(-pid, 0) } == 0;
        assert!(group_alive, "the group id no longer names a process");
        let since = Instant::now();
        signal(pid, libc::SIGTERM);
        // #2297: judged by what `signal` recorded as it ran, and by how the member ended, not by whether a
        // member that was sent SIGTERM had died by the end of a sleep.
        let (_, events) = crate::platform::child::reap::trace::wait_end(pid, since, Duration::ZERO);
        let _ = member.kill();
        let ended = member.wait();
        assert!(
            events.iter().any(|&(_, e)| matches!(
                e,
                crate::platform::child::reap::trace::Event::Signal {
                    sig: libc::SIGTERM,
                    sent: false
                }
            )),
            "the signal was not skipped: {events:?}"
        );
        assert!(
            !events.iter().any(|&(_, e)| matches!(
                e,
                crate::platform::child::reap::trace::Event::Signal { sent: true, .. }
            )),
            "the reaped leader's pid was still signalled: {events:?}"
        );
        // Only the test's own SIGKILL ended the member (a SIGTERM sent first would show here on Linux).
        let ended = ended.expect("the member was reaped");
        assert_eq!(
            ended.signal(),
            Some(libc::SIGKILL),
            "the member was signalled: {ended:?}"
        );
    }

    /// Set (to the probe's name) in the isolated copy of the test binary that runs one probe of this module.
    const PROBE_ENV: &str = "RUSE_REAP_PROBE";

    /// Whether this process is the isolated copy that should run `probe`.
    fn probing(probe: &str) -> bool {
        std::env::var(PROBE_ENV).is_ok_and(|v| v == probe)
    }

    /// Outer half of [`a_background_end_returns_at_once_and_the_reaper_kills_probe`].
    #[test]
    fn a_background_end_returns_at_once_and_the_reaper_kills() {
        if std::env::var_os(PROBE_ENV).is_some() {
            return; // this copy runs only its probe
        }
        crate::platform::pty::tests::lifecycle::run_probe(
            module_path!(),
            PROBE_ENV,
            "a_background_end_returns_at_once_and_the_reaper_kills_probe",
        );
    }

    /// #1775: a background end returns at once and the reaper still runs the escalation to the end.
    ///
    /// #2297: the child is handed off with a [`HANG_GUARD`]-long SIGTERM grace, and only once the call
    /// returned is that grace cut short ([`hurry_background`]), so a call that waited for the child would
    /// return after the reaper's SIGKILL whatever the load, and one that did not returns before it however
    /// late the test thread runs. The cut is process-wide and stays in force, so this runs alone in a
    /// fresh copy of the test binary (as the PTY exit probes do), where it reaches no other test's child.
    #[test]
    fn a_background_end_returns_at_once_and_the_reaper_kills_probe() {
        if !probing("a_background_end_returns_at_once_and_the_reaper_kills_probe") {
            return;
        }
        // An inherited ignored SIGCHLD would make Linux reap the child by itself (#1905).
        crate::platform::signals::reset_child_reaping();
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let since = Instant::now();
        end_in_background(pid, PATIENT);
        let returned = Instant::now();
        let floor = QUICK[0].grace;
        let hurried = Instant::now();
        hurry_background(libc::SIGTERM, floor);
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        assert!(
            matches!(end, Some((_, crate::platform::child::reap::trace::Event::Reaped(Some(s)))) if s.signal() == Some(libc::SIGKILL)),
            "the reaper never killed and reaped the child: {events:?}"
        );
        let (term, kill) = (
            signal_at(&events, libc::SIGTERM),
            signal_at(&events, libc::SIGKILL),
        );
        assert!(term < kill, "SIGKILL before SIGTERM: {events:?}");
        assert!(returned < since + kill, "blocked on the child: {events:?}");
        // The cut grace is still a grace: load can only lengthen it, so the lower bound is strict.
        assert!(
            since + kill >= hurried + floor,
            "killed before the cut grace ran out: {events:?}"
        );
        assert!(gone_now(pid), "the reaper never ended the child");
    }

    /// Outer half of [`a_server_hurry_never_counts_as_pending_probe`].
    #[test]
    fn a_server_hurry_never_counts_as_pending() {
        if std::env::var_os(PROBE_ENV).is_some() {
            return;
        }
        crate::platform::pty::tests::lifecycle::run_probe(
            module_path!(),
            PROBE_ENV,
            "a_server_hurry_never_counts_as_pending_probe",
        );
    }

    /// RFC-0050: a hurry is a message, not a job, so it never raises `PENDING` and `finish_background`
    /// never waits for it. Run alone in a fresh copy of the test binary, where no other test's job counts.
    #[test]
    fn a_server_hurry_never_counts_as_pending_probe() {
        if !probing("a_server_hurry_never_counts_as_pending_probe") {
            return;
        }
        crate::platform::signals::reset_child_reaping();
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let since = Instant::now();
        let mut job = end_server(pid, since + 2 * HANG_GUARD, None);
        job.hurry(since + 2 * HANG_GUARD); // a cut that changes nothing: still a message
        job.hurry(Instant::now());
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        assert!(
            matches!(
                end,
                Some((
                    _,
                    crate::platform::child::reap::trace::Event::Reaped(Some(_))
                ))
            ),
            "{events:?}"
        );
        // A hurry after the end is a message to a job that is gone.
        while !job.done.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        job.done.store(false, Ordering::Release); // force the send path
        job.hurry(Instant::now());
        let t = Instant::now();
        finish_background(Duration::from_secs(5));
        assert!(
            crate::platform::child::reap::reaper::pending() == 0,
            "a hurry counted as pending (waited {:?})",
            t.elapsed()
        );
    }

    /// Whether the trace holds a sent `sig`.
    fn sent(events: &crate::platform::child::reap::trace::Trace, sig: libc::c_int) -> bool {
        events
            .iter()
            .any(|&(_, e)| matches!(e, crate::platform::child::reap::trace::Event::Signal { sig: s, sent: true } if s == sig))
    }

    /// RFC-0050 T2: a language server whose leader exits during the watch has what is left of its group
    /// SIGKILLed (a member that ignores SIGTERM does not survive it) and is reaped, with no SIGTERM; the pid
    /// leaves the server registry. The watch is a hang guard, so only the exit can end it.
    #[test]
    fn a_server_that_exits_in_the_watch_has_its_group_killed_and_no_sigterm() {
        let (_child, pid, lines) = spawn_lines(
            &nap("(trap '' TERM; echo READY; {UNTIL_ORPHANED}) & echo $!; exit 0"),
            2,
        );
        assert!(lines.iter().any(|l| l.trim() == "READY"), "{lines:?}");
        let member: libc::pid_t = lines
            .iter()
            .find(|l| l.trim() != "READY")
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or_else(|| panic!("the member's pid: {lines:?}"));
        super::super::groups::register(pid);
        let since = Instant::now();
        let job = end_server(pid, since + HANG_GUARD, None);
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        let alive = !gone_within(member, HANG_GUARD);
        if alive {
            // SAFETY: `member` is the test's own grandchild; do not leak it past a failure.
            unsafe { libc::kill(member, libc::SIGKILL) };
        }
        assert!(
            matches!(
                end,
                Some((
                    _,
                    crate::platform::child::reap::trace::Event::Reaped(Some(_))
                ))
            ),
            "never reaped: {events:?}"
        );
        assert!(
            sent(&events, libc::SIGKILL),
            "the group was not killed: {events:?}"
        );
        assert!(
            !sent(&events, libc::SIGTERM),
            "SIGTERM in the watch: {events:?}"
        );
        assert!(
            !alive,
            "the member that ignores SIGTERM survived the group's SIGKILL"
        );
        let at = |want: fn(&crate::platform::child::reap::trace::Event) -> bool| {
            events.iter().position(|(_, e)| want(e))
        };
        let unregistered =
            at(|e| matches!(e, crate::platform::child::reap::trace::Event::Unregistered));
        let reaped = at(|e| matches!(e, crate::platform::child::reap::trace::Event::Waited));
        assert!(
            unregistered.is_some() && reaped.is_some() && unregistered < reaped,
            "the pid left the registry after its reap: {events:?}"
        );
        assert!(
            !super::super::groups::is_live(pid),
            "the reaped pid is still registered"
        );
        drop(job);
    }

    /// #2849: the SIGTERM grace runs from the signal, not from the `now` the step was handed, so a step
    /// that runs late still leaves the whole grace.
    #[test]
    fn a_late_step_still_gives_the_whole_sigterm_grace() {
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let stale = Instant::now();
        std::thread::sleep(Duration::from_millis(50));
        let mut end = ServerEnd {
            id: u64::MAX,
            pid,
            phase: EndPhase::Watch(stale),
            done: Arc::new(AtomicBool::new(false)),
            wake: None,
        };
        let before = Instant::now();
        assert!(!end.step(stale), "a running leader ended on its first step");
        let EndPhase::Term(until) = end.phase else {
            panic!("no SIGTERM after the watch: {:?}", end.phase);
        };
        assert!(
            until >= before + crate::lsp::process::TERM_GRACE,
            "the grace started at the stale `now`"
        );
        end.phase = EndPhase::Term(stale);
        let before = Instant::now();
        let done = end.step(stale);
        assert!(
            matches!(end.phase, EndPhase::Kill(u) if u >= before + KILL_GRACE),
            "the reap's grace started at the stale `now`: {:?}",
            end.phase
        );
        while !done && !end.step(Instant::now()) {
            std::thread::sleep(POLL);
        }
        assert!(gone_now(pid));
    }

    /// RFC-0050 T2: a leader that outlives the watch (here already over) and ignores SIGTERM gets SIGTERM
    /// to its group, then SIGKILL, and is reaped.
    #[test]
    fn a_server_that_outlives_the_watch_gets_sigterm_then_sigkill() {
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let since = Instant::now();
        let job = end_server(pid, since, None);
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        assert!(
            matches!(end, Some((_, crate::platform::child::reap::trace::Event::Reaped(Some(s)))) if s.signal() == Some(libc::SIGKILL)),
            "never killed and reaped: {events:?}"
        );
        let (term, kill) = (
            signal_at(&events, libc::SIGTERM),
            signal_at(&events, libc::SIGKILL),
        );
        assert!(term < kill, "SIGKILL before SIGTERM: {events:?}");
        // The SIGTERM grace is the contract: load can only lengthen it, so the lower bound is strict.
        assert!(
            kill - term >= crate::lsp::process::TERM_GRACE,
            "killed before the SIGTERM grace ran out: {events:?}"
        );
        assert!(gone_now(pid));
        drop(job);
    }

    /// RFC-0050 T2: a hurry moves the first signal up: with a watch past the hang guard, only the cut can
    /// bring the SIGTERM (then the SIGKILL and the reap) within it.
    #[test]
    fn a_hurry_moves_the_servers_first_signal_up() {
        let (_child, pid) = spawn_ready(&nap("trap '' TERM; echo READY; {UNTIL_ORPHANED}"));
        let since = Instant::now();
        let mut job = end_server(pid, since + 2 * HANG_GUARD, None);
        job.hurry(Instant::now());
        let (end, events) = crate::platform::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        assert!(
            matches!(
                end,
                Some((
                    _,
                    crate::platform::child::reap::trace::Event::Reaped(Some(_))
                ))
            ),
            "the hurry did not end the watch: {events:?}"
        );
        assert!(sent(&events, libc::SIGTERM), "{events:?}");
        assert!(gone_now(pid));
    }

    /// When the trace's first sent `sig` came, after its wait's `since`.
    fn signal_at(
        events: &crate::platform::child::reap::trace::Trace,
        sig: libc::c_int,
    ) -> Duration {
        events
            .iter()
            .find_map(|&(at, e)| {
                matches!(e, crate::platform::child::reap::trace::Event::Signal { sig: s, sent: true } if s == sig).then_some(at)
            })
            .unwrap_or_else(|| panic!("no signal {sig}: {events:?}"))
    }
}
