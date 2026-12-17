//! A spawned child's signals (#1796, #1819): every child ruse starts, the terminal's PTY child and each
//! [`std::process::Command`] (`:!`, the filters, the clipboard tools, a language server, the remote agent),
//! begins with every signal at its default action and nothing blocked, as libuv does for an nvim job
//! (`uv__process_child_init`).
//!
//! An ignored disposition and the signal mask survive `execve`. The Rust runtime ignores SIGPIPE, and a
//! signal ignored when ruse started (SIGHUP under `nohup`, SIGINT from a parent shell's background job)
//! stays ignored in every child unless it is reset. `std::process::Command` resets SIGPIPE and the mask
//! but nothing else; `forkpty` + `execvp` reset neither. Handled signals (SIGTERM/SIGHUP/SIGINT in
//! `signals.rs`, crossterm's SIGWINCH) go back to default at exec anyway; SIGKILL and SIGSTOP cannot be
//! changed, and those calls fail harmlessly.

use std::process::Command;

/// Make `command`'s child start with default signal dispositions and an empty signal mask. A no-op off unix.
#[cfg_attr(
    unix,
    expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: the spawn policy's signal reset (`pre_exec`); moves into child/ (#2470)"
    )
)]
pub(crate) fn reset_in_child(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let empty = empty_sigset();
        // SAFETY: the hook runs in the forked child before exec and makes only async-signal-safe calls
        // (`reset`), on a set built here in the parent; it allocates nothing and touches no lock.
        unsafe {
            command.pre_exec(move || {
                reset(&empty);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Start `command`'s child in a new session with no controlling terminal (`setsid`, #1837), as nvim starts
/// a `:!` shell: a read of `/dev/tty` then fails at once with `ENXIO` instead of stopping the child with
/// SIGTTIN. A new session is a new process group too, led by the child, so its pid names the group for
/// `killpg` as with `process_group(0)` (do not combine the two: `setsid` fails in a group leader). A
/// no-op off unix.
#[cfg_attr(
    unix,
    expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: the spawn policy's own session (`pre_exec`, `setsid`); moves into child/ (#2470)"
    )
)]
pub(crate) fn new_session(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the hook runs in the forked child before exec and makes one async-signal-safe call
        // (`setsid`); building the error from errno allocates nothing.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// The highest signal number [`reset`] resets: past every platform's last one (Linux real-time signals end
/// at 64, macOS at 31). Numbers a platform lacks or reserves just fail with `EINVAL`.
#[cfg(unix)]
const LAST_SIGNAL: libc::c_int = 64;

/// An empty signal set, built in the parent so the child does not have to.
#[cfg(unix)]
pub(crate) fn empty_sigset() -> libc::sigset_t {
    // SAFETY: a zeroed sigset_t is a valid value to hand sigemptyset, which then initialises it.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        set
    }
}

/// In the forked child, before exec: put every signal back to its default action and unblock them all.
///
/// # Safety
/// Call only in the child between fork and exec: `signal` and `sigprocmask` are async-signal-safe, and
/// nothing here allocates.
#[cfg(unix)]
pub(crate) unsafe fn reset(empty: &libc::sigset_t) {
    for sig in 1..=LAST_SIGNAL {
        // SAFETY: per this function's contract; an invalid or fixed signal number returns an error.
        unsafe { libc::signal(sig, libc::SIG_DFL) };
    }
    // SAFETY: `empty` is an initialised set; per this function's contract.
    unsafe { libc::sigprocmask(libc::SIG_SETMASK, empty, std::ptr::null_mut()) };
}

/// Test support: prints the signals (1..=31) the process ignores and the ones it blocks, as
/// `ign=[..] blk=[..]`. Perl reads both from the kernel on Linux and macOS alike.
#[cfg(all(test, unix))]
pub(crate) const DISPOSITIONS_PL: &str = r#"use Config; use POSIX ();
my @n = split ' ', $Config{sig_name};
my $m = POSIX::SigSet->new; POSIX::sigprocmask(POSIX::SIG_BLOCK(), undef, $m);
my (@i, @b);
for my $k (1..31) { my $s = $n[$k]; next unless defined $s;
  push @i, $s if ($SIG{$s} // '') eq 'IGNORE';
  push @b, $s if $m->ismember($k); }
print "ign=[@i] blk=[@b]\n";"#;

/// Test support: whether `perl` runs, to report a child's dispositions.
#[cfg(all(test, unix))]
pub(crate) fn has_perl() -> bool {
    std::process::Command::new("perl")
        .args(["-e", "1"])
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Test support: the signal names in the `ign=[..]` part of a [`DISPOSITIONS_PL`] report.
#[cfg(all(test, unix))]
pub(crate) fn ignored_in(report: &str) -> Vec<&str> {
    report
        .split_once("ign=[")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(names, _)| names.split_whitespace().collect())
        .unwrap_or_default()
}

/// Test support: run `spawn` with SIGUSR2 ignored (standing in for a signal ignored when ruse started) and
/// SIGUSR1 blocked on this thread, then put both back. A lock serialises the callers, since the
/// disposition is process-wide.
#[cfg(all(test, unix))]
pub(crate) fn with_usr2_ignored_and_usr1_blocked<T>(spawn: impl FnOnce() -> T) -> T {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: plain libc calls with valid arguments; SIGUSR2 is not used by the test binary, and the mask
    // change is on this thread only and undone below.
    let old_mask = unsafe {
        libc::signal(libc::SIGUSR2, libc::SIG_IGN);
        let mut block: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut block);
        libc::sigaddset(&mut block, libc::SIGUSR1);
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::pthread_sigmask(libc::SIG_BLOCK, &block, &mut old);
        old
    };
    let out = spawn();
    // SAFETY: restores SIGUSR2 and this thread's mask from the value saved above.
    unsafe {
        libc::signal(libc::SIGUSR2, libc::SIG_DFL);
        libc::pthread_sigmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut());
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// #1819: a `Command` child no longer inherits a signal ignored in ruse (std resets only SIGPIPE).
    #[test]
    fn a_command_child_starts_with_default_dispositions() {
        if !has_perl() {
            return;
        }
        let out = with_usr2_ignored_and_usr1_blocked(|| {
            let mut c = Command::new("perl");
            c.args(["-e", DISPOSITIONS_PL]).stdin(Stdio::null());
            reset_in_child(&mut c);
            c.output()
        })
        .expect("perl runs");
        let report = String::from_utf8_lossy(&out.stdout);
        let ignored = ignored_in(&report);
        assert!(!ignored.contains(&"USR2"), "SIGUSR2 ignored: {report}");
        assert!(!ignored.contains(&"PIPE"), "SIGPIPE ignored: {report}");
        assert!(
            report.contains("blk=[]"),
            "a signal stayed blocked: {report}"
        );
    }

    /// The premise: without the hook, std passes the ignored SIGUSR2 on.
    #[test]
    fn without_the_reset_an_ignored_signal_reaches_the_child() {
        if !has_perl() {
            return;
        }
        let out = with_usr2_ignored_and_usr1_blocked(|| {
            Command::new("perl")
                .args(["-e", DISPOSITIONS_PL])
                .stdin(Stdio::null())
                .output()
        })
        .expect("perl runs");
        let report = String::from_utf8_lossy(&out.stdout);
        assert!(ignored_in(&report).contains(&"USR2"), "{report}");
    }
}
