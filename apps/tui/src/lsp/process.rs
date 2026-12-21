//! A language server's process group (#1923). On Unix each server starts as the leader of its own process
//! group (`process_group(0)`), so everything it starts (a wrapper script's real server, helpers that inherit
//! its stdout) can be signalled together:
//!
//! - **Teardown** (`reap::end_server`, RFC-0050): the reaper thread watches for the leader's exit until an
//!   absolute deadline (the shutdown grace, the flush and [`EXIT_GRACE`] after the stop began, cut to
//!   [`EXIT_GRACE`] after `exit` is written and flushed); then the group is sent `SIGTERM`, given
//!   [`TERM_GRACE`], and sent `SIGKILL`, and the leader is reaped. A leader that exits during the watch has
//!   what is left of its group `SIGKILL`ed and is reaped at once. Quit is bounded whatever the server
//!   spawned, and no helper outlives the editor holding the server's stdout open. Servers stopped together
//!   share each grace, so N servers cost one of each, not N (#1016).
//! - **Suspend** ([`stop_all`] / [`continue_all`]): a server in its own group no longer stops with ruse's
//!   foreground job, so `signals::stop_process_group` forwards `SIGTSTP` to every live server group before
//!   stopping its own group and `SIGCONT` once continued, keeping #988's rule that CTRL-Z stops the servers
//!   with the editor (as nvim's servers, which share its group, do). macOS undoes any stop signal (SIGSTOP
//!   too) that reaches a process inside `execve` once the exec completes, so a server process caught
//!   mid-exec (a wrapper exec'ing the real server, a helper being started) keeps running.
//! - **Fatal signal** ([`hang_up_all`]): when the signal watchdog ends a stuck process, the server groups are
//!   sent `SIGHUP`, as the terminal's hangup reaches a foreground job.
//!
//! A server's group is signalled only while its leader is unreaped (`reap::signal`), so the editor never
//! signals a recycled id: `LspClient::poll` watches for the leader's exit without reaping it, and the
//! reaper's job takes the pid out of [`LIVE`] ([`unregister`]) just before it reaps it. Off Unix the server
//! is killed and polled for its exit directly.

#[cfg(unix)]
use std::sync::{Mutex, PoisonError};
#[cfg(unix)]
use std::time::Duration;

/// How long a server whose stdin was closed (after `exit` was written) gets to exit on its own.
#[cfg(unix)]
pub(crate) const EXIT_GRACE: Duration = Duration::from_millis(100);

/// How long the group gets after `SIGTERM` before `SIGKILL`.
#[cfg(unix)]
pub(crate) const TERM_GRACE: Duration = Duration::from_millis(100);

/// The live server group leaders, for suspend and fatal-signal forwarding. Written by the loop's thread
/// ([`register`]) and the reaper thread ([`unregister`]), which holds it only for the `retain`.
#[cfg(unix)]
static LIVE: Mutex<Vec<libc::pid_t>> = Mutex::new(Vec::new());

/// Make `command`'s child lead its own process group, and so be signalled with everything it starts.
pub(crate) fn own_group(command: &mut std::process::Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(not(unix))]
    let _ = command;
}

/// Record a spawned server's group leader as live.
#[cfg(unix)]
pub(crate) fn register(pid: libc::pid_t) {
    LIVE.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(pid);
}

/// Take `pid` out of the live servers: the reaper's server job calls it just before it reaps the leader, so
/// suspend and the watchdog never signal a reaped (and perhaps reused) pid. The guard is held for the
/// `retain` alone, never across a signal or a reap, which bounds [`stop_all`]'s and [`continue_all`]'s
/// wait for it.
#[cfg(unix)]
pub(crate) fn unregister(pid: libc::pid_t) {
    LIVE.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|&p| p != pid);
    #[cfg(test)]
    crate::child::reap::trace::record(pid, crate::child::reap::trace::Event::Unregistered);
}

/// Send `sig` to every live server group, waiting for the registry: the reaper thread holds it only for a
/// `retain`, and a suspend that skipped its `SIGTSTP` (or its `SIGCONT`) would break #988.
#[cfg(unix)]
fn signal_all(sig: libc::c_int) {
    let live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    signal_each(&live, sig);
}

/// [`signal_all`] that never blocks on the registry: the fatal-signal watchdog calls it while the main
/// thread may be stuck holding it.
#[cfg(unix)]
fn signal_all_now(sig: libc::c_int) {
    let Ok(live) = LIVE.try_lock() else { return };
    signal_each(&live, sig);
}

/// Send `sig` to each server group in `leaders` (only while its leader is unreaped).
#[cfg(unix)]
pub(crate) fn signal_each(leaders: &[libc::pid_t], sig: libc::c_int) {
    for &pid in leaders {
        crate::child::reap::signal(pid, sig);
    }
}

/// Whether `pid` is registered as a live server group leader.
#[cfg(all(test, unix))]
pub(crate) fn is_live(pid: libc::pid_t) -> bool {
    LIVE.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&pid)
}

/// Stop every live server group (`SIGTSTP`), ahead of the editor's own suspend.
pub(crate) fn stop_all() {
    #[cfg(unix)]
    signal_all(libc::SIGTSTP);
}

/// Continue every live server group (`SIGCONT`), once the editor is continued.
pub(crate) fn continue_all() {
    #[cfg(unix)]
    signal_all(libc::SIGCONT);
}

/// Hang up every live server group (`SIGHUP`): the process is ending on a fatal signal without its normal
/// teardown.
pub(crate) fn hang_up_all() {
    #[cfg(unix)]
    signal_all_now(libc::SIGHUP);
}

/// Whether the server `pid` has exited, without reaping it (its zombie keeps the group id ours).
#[cfg(unix)]
pub(crate) fn exited(pid: libc::pid_t) -> Option<std::process::ExitStatus> {
    #[cfg(test)]
    crate::child::reap::trace::record(pid, crate::child::reap::trace::Event::Peeked);
    crate::child::reap::peek(pid).ok().flatten()
}
