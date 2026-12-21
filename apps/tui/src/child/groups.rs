//! The live process groups the editor signals as a whole (RFC-0049 slice 1d, #2472; replaces
//! `lsp/process.rs`'s `LIVE`, #1923). Membership is by class, at spawn: a `Workspace` child (a language
//! server, [`super::Spec::spawn_workspace`]) leads its own group and joins here. A `:terminal` job and a
//! `:!` shell keep running while the editor is suspended, as in nvim, and are not members; a terminal job
//! is hung up by its PTY master closing, a `:!` shell within its command.
//!
//! - **Suspend** ([`stop_all`], [`continue_all`]): a server in its own group no longer stops with ruse's
//!   foreground job, so `signals::stop_process_group` sends `SIGTSTP` to every member group before it
//!   stops its own, and `SIGCONT` once continued (#988).
//! - **Watchdog** ([`hang_up_all`]): when the signal watchdog ends a stuck process, the member groups are
//!   sent `SIGHUP`, as the terminal's hangup reaches a foreground job.
//!
//! **Ordering.** A leader leaves the registry, under its lock, before any reap of it: `reap::try_reap`, the
//! one place a child is reaped, calls [`leave`] once the leader has exited and before its `waitpid`. The
//! signalling side holds the lock across both its check that the leader is still ours (`reap::signal`
//! peeks it) and the `kill`. So a member is never signalled after its reap could have freed its pid for
//! reuse.
//!
//! **Contention.** [`hang_up_all`] runs on the watchdog thread while the stuck main thread may hold the lock:
//! a failed `try_lock` skips the signal. Suspend ([`stop_all`], [`continue_all`]) waits for the lock
//! instead: a skipped `SIGTSTP` or `SIGCONT` would break #988, and every holder keeps the lock for a bounded
//! time (a `push`, a `retain`, or one pass of signals). This is the registry `LIVE` was, rule for rule
//! (RFC-0049 § 1d says `try_lock` for all three; `LIVE` used it for the hang-up only, and so does this).
//!
//! **No allocation** on the signalling path: one pass over the members under the lock. It is not for use
//! from a signal handler (a lock is not async-signal-safe); the watchdog is a thread.

#![cfg(unix)]

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The member group leaders. Written by the spawning thread ([`register`]) and by whichever thread reaps a
/// member ([`leave`]).
static LIVE: Mutex<Vec<libc::pid_t>> = Mutex::new(Vec::new());

/// Record a just-spawned `Workspace` child's group leader as a member.
pub(super) fn register(pid: libc::pid_t) {
    LIVE.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(pid);
}

/// Take `pid` out of the registry if it is a member: `reap::try_reap` calls it before every reap. The lock
/// is held for the `retain` alone, never across a signal or a reap.
pub(super) fn leave(pid: libc::pid_t) {
    let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = live.len();
    live.retain(|&p| p != pid);
    let left = live.len() != before;
    drop(live);
    #[cfg(test)]
    if left {
        super::reap::trace::record(pid, super::reap::trace::Event::Unregistered);
    }
    #[cfg(not(test))]
    let _ = left;
}

/// Send `sig` to each member group in `leaders`, only while its leader is unreaped (`reap::signal`). Takes
/// the registry's guard, so a pass cannot signal with the lock let go: a leader's [`leave`] and its reap
/// wait until the pass is over (the ordering rule, by type rather than by review).
fn signal_each(
    _held: &MutexGuard<'_, Vec<libc::pid_t>>,
    leaders: &[libc::pid_t],
    sig: libc::c_int,
) {
    for &pid in leaders {
        super::reap::signal_member(_held, pid, sig);
    }
}

/// Stop every member group (`SIGTSTP`), ahead of the editor's own suspend.
pub(crate) fn stop_all() {
    let live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    signal_each(&live, &live, libc::SIGTSTP);
}

/// Continue every member group (`SIGCONT`), once the editor is continued.
pub(crate) fn continue_all() {
    let live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    signal_each(&live, &live, libc::SIGCONT);
}

/// Hang up every member group (`SIGHUP`): the process is ending on a fatal signal without its normal
/// teardown. Never blocks: when the lock is held (by a stuck main thread), nothing is sent.
pub(crate) fn hang_up_all() {
    let Ok(live) = LIVE.try_lock() else { return };
    signal_each(&live, &live, libc::SIGHUP);
}

/// Whether `pid` is a member (a test).
#[cfg(test)]
pub(crate) fn is_live(pid: libc::pid_t) -> bool {
    LIVE.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&pid)
}

/// Send `sig` to `leaders` exactly as the registry's passes do, without touching the other members (the
/// servers of tests running alongside): a test.
#[cfg(test)]
pub(crate) fn signal_members(leaders: &[libc::pid_t], sig: libc::c_int) {
    let live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    signal_each(&live, leaders, sig);
}

/// Hold the registry's lock (a test of the hang-up's contention).
#[cfg(test)]
pub(crate) fn hold() -> MutexGuard<'static, Vec<libc::pid_t>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::super::env::EnvPolicy;
    use super::super::reap::trace::{self, Event};
    use super::super::{ChildClass, ChildHandle, Spec};
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// A liveness bound only: what must happen happens at once; past this it never will.
    const HANG_GUARD: Duration = Duration::from_secs(60);
    /// Names the one probe a fresh copy of this test binary runs: the passes below signal every member
    /// of this process's registry, so they run where no other test's server is a member.
    const PROBE_ENV: &str = "RUSE_GROUPS_PROBE";

    fn probing(probe: &str) -> bool {
        std::env::var(PROBE_ENV).is_ok_and(|v| v == probe)
    }

    fn outer(probe: &str) {
        if std::env::var_os(PROBE_ENV).is_none() {
            crate::pty::lifecycle_tests::run_probe("child::groups::tests", PROBE_ENV, probe);
        }
    }

    fn pid(child: &ChildHandle) -> libc::pid_t {
        libc::pid_t::try_from(child.id()).expect("a pid")
    }

    /// A `Workspace` child (a member) running `script`, once it printed `READY`.
    fn member(script: &str) -> ChildHandle {
        let mut spec = Spec::new("sh");
        spec.args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (child, _) = spec.spawn_workspace(&EnvPolicy::default(), std::env::vars_os());
        let mut child = child.expect("sh starts");
        let mut line = String::new();
        BufReader::new(child.take_stdout().expect("stdout"))
            .read_line(&mut line)
            .expect("READY");
        assert_eq!(line.trim(), "READY");
        child
    }

    /// The signals the passes sent `pid` since `since` (`sent: false`: skipped as no longer held).
    fn signals(pid: libc::pid_t, since: Instant) -> Vec<(libc::c_int, bool)> {
        let (_, events) = trace::wait_end(pid, since, Duration::ZERO);
        events
            .iter()
            .filter_map(|&(_, e)| match e {
                Event::Signal { sig, sent } => Some((sig, sent)),
                _ => None,
            })
            .collect()
    }

    /// Block until `pid` is stopped (`WSTOPPED`) or continued (`WCONTINUED`), without reaping it.
    fn await_state(pid: libc::pid_t, flag: libc::c_int) {
        let id = libc::id_t::try_from(pid).expect("a pid");
        // SAFETY: a zeroed siginfo_t is a valid out-value; waitid only writes it, and WNOWAIT leaves the
        // child waitable.
        let r = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, id, &mut info, flag | libc::WNOWAIT)
        };
        assert_eq!(r, 0, "waitid: {}", std::io::Error::last_os_error());
    }

    #[test]
    fn suspend_stops_and_continues_the_members_only() {
        outer("suspend_stops_and_continues_the_members_only_probe");
    }

    /// RFC-0049 1d, membership by class: suspend's `SIGTSTP` and `SIGCONT` reach a `Workspace` child's
    /// group and no other class's child (a `:!` shell, a clipboard tool and the agent keep running, as in
    /// nvim). Read from the reap trace and the kernel's stop and continue reports, not from time.
    #[test]
    fn suspend_stops_and_continues_the_members_only_probe() {
        if !probing("suspend_stops_and_continues_the_members_only_probe") {
            return;
        }
        crate::signals::reset_child_reaping();
        // A shell that stays the leader (no exec), so a stop never lands mid-exec (macOS undoes those), and
        // ends with this probe whatever happens to it (#2311).
        let server = member(&format!("echo READY; {}", crate::UNTIL_ORPHANED));
        let others: Vec<ChildHandle> =
            [ChildClass::Shell, ChildClass::Helper, ChildClass::Transport]
                .into_iter()
                .map(|c| {
                    let mut s = Spec::new("sleep");
                    s.arg("300")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    s.spawn(c).expect("sleep starts")
                })
                .collect();
        let since = Instant::now();
        stop_all();
        assert_eq!(signals(pid(&server), since), [(libc::SIGTSTP, true)]);
        await_state(pid(&server), libc::WSTOPPED);
        continue_all();
        await_state(pid(&server), libc::WCONTINUED);
        assert_eq!(
            signals(pid(&server), since),
            [(libc::SIGTSTP, true), (libc::SIGCONT, true)]
        );
        for o in &others {
            assert_eq!(signals(pid(o), since), [], "a non-member was signalled");
        }
        for o in others {
            let _ = o.end(super::super::SHELL);
        }
        let _ = server.end(super::super::SHELL);
    }

    #[test]
    fn the_watchdog_hangs_up_the_members_and_never_waits_for_the_lock() {
        outer("the_watchdog_hangs_up_the_members_and_never_waits_for_the_lock_probe");
    }

    /// RFC-0049 1d, the watchdog: `hang_up_all` sends each member group `SIGHUP`; while the lock is held
    /// (a stuck main thread) it returns at once and sends nothing.
    #[test]
    fn the_watchdog_hangs_up_the_members_and_never_waits_for_the_lock_probe() {
        if !probing("the_watchdog_hangs_up_the_members_and_never_waits_for_the_lock_probe") {
            return;
        }
        crate::signals::reset_child_reaping();
        let mut server = member("echo READY; exec sleep 300");
        let pid = pid(&server);
        let since = Instant::now();
        let held = hold();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            hang_up_all();
            let _ = tx.send(());
        });
        rx.recv_timeout(HANG_GUARD)
            .expect("the hang-up waited for a held lock");
        drop(held);
        assert_eq!(signals(pid, since), [], "a skipped pass signalled");
        hang_up_all();
        assert_eq!(signals(pid, since), [(libc::SIGHUP, true)]);
        let status = server.wait(None, || false).expect("our child");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status.expect("reaped")),
            Some(libc::SIGHUP)
        );
    }

    #[test]
    fn a_reaped_leader_is_never_signalled_by_the_registry() {
        outer("a_reaped_leader_is_never_signalled_by_the_registry_probe");
    }

    /// RFC-0049 1d, the ordering rule: a member leaves the registry before its reap (the trace shows the
    /// leave before the `waitpid`), so no later pass signals its pid, which the reap freed for reuse.
    #[test]
    fn a_reaped_leader_is_never_signalled_by_the_registry_probe() {
        if !probing("a_reaped_leader_is_never_signalled_by_the_registry_probe") {
            return;
        }
        crate::signals::reset_child_reaping();
        let mut server = member("echo READY; exit 0");
        let pid = pid(&server);
        let since = Instant::now();
        assert!(is_live(pid), "a Workspace child is a member from its spawn");
        let status = server.wait(None, || false).expect("our child");
        assert_eq!(status.and_then(|s| s.code()), Some(0));
        assert!(!is_live(pid), "the reaped leader is still a member");
        stop_all();
        continue_all();
        hang_up_all();
        assert_eq!(signals(pid, since), [], "a reaped leader was signalled");
        let (_, events) = trace::wait_end(pid, since, Duration::ZERO);
        let at = |want: fn(&Event) -> bool| events.iter().position(|(_, e)| want(e));
        let left = at(|e| matches!(e, Event::Unregistered));
        let reaped = at(|e| matches!(e, Event::Waited));
        assert!(
            left.is_some() && left < reaped,
            "the leader left the registry after its reap: {events:?}"
        );
    }
}
