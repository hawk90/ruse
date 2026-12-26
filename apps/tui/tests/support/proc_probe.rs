//! The one definition of the tests' liveness bound and process probes (#2807), shared by the lib's unit
//! tests (`crate::HANG_GUARD`, `crate::gone_within`, …), the integration tests (`support::…`) and the
//! benches. `hygiene.rs` loads it, so each includer of hygiene has it once (`hygiene::proc_probe`).
//! Self-contained: std and libc only, the libc items `cfg(unix)`.
//!
//! "A process is gone" means one thing here: `kill(pid, 0)` fails with `ESRCH`. A zombie still answers
//! signal 0, so a gone process was also reaped; `EPERM` is a live process of another user (a pid reused
//! since), never a gone one.

use std::time::{Duration, Instant};

/// A liveness bound: how long a test waits for something that must happen before it calls the run hung.
/// A hang guard, not a latency check: generous enough that no load makes a healthy run reach it, so a
/// failure means "never", not "slow" (#2290, #2297), and it is never scaled by load. What a tight budget
/// used to guard (work that costs too much) is checked on CPU time instead ([`thread_cpu`]).
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// Wait (bounded by `limit`) until `cond` holds; whether it did. `cond` is checked once more at the
/// deadline, so a wait that ends there still sees a state reached in its last nap.
pub fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The CPU time the calling thread has used so far: what a test bounds to check work is cheap, since a
/// loaded machine stretches wall time but barely this (#2297). For in-process work (a `Headless` session
/// runs on the test's own thread), where the process total would count the tests running beside it.
#[cfg(unix)]
pub fn thread_cpu() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(ts.tv_nsec).unwrap_or(0);
    Duration::new(secs, nanos)
}

/// How many threads process `pid` runs (Linux: `/proc/<pid>/task`), or `None` where it cannot be read.
#[cfg(target_os = "linux")]
pub fn threads(pid: libc::pid_t) -> Option<usize> {
    Some(std::fs::read_dir(format!("/proc/{pid}/task")).ok()?.count())
}

/// How many threads process `pid` runs (macOS: `proc_pidinfo`), or `None` where it cannot be read.
#[cfg(target_os = "macos")]
pub fn threads(pid: libc::pid_t) -> Option<usize> {
    // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes for the PROC_PIDTASKINFO flavor.
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    (n == size)
        .then(|| usize::try_from(info.pti_threadnum).ok())
        .flatten()
}

/// How many threads process `pid` runs: unknown on this platform.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn threads(_: libc::pid_t) -> Option<usize> {
    None
}

/// Whether no process has `pid` now: `kill(pid, 0)` fails with `ESRCH`. A zombie answers signal 0, so
/// `true` also means it was reaped; `EPERM` (another user's live process) is not gone.
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: `kill(pid, 0)` only asks whether a pid is gone; it signals no process"
)]
pub fn gone_now(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes whether `pid` exists.
    let failed = unsafe { libc::kill(pid, 0) } == -1;
    failed && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Whether `pid` is gone ([`gone_now`]) within `bound`: an event a test waits for, such as a killed
/// grandchild reaped by init, however late.
#[cfg(unix)]
pub fn gone_within(pid: libc::pid_t, bound: Duration) -> bool {
    wait_until(bound, || gone_now(pid))
}

/// What a language server's method log guarantees whatever the load, once the client stopped it:
/// `shutdown` arrived, and `exit`, if it was read before the server was killed, came after it, last.
#[track_caller]
pub fn assert_shutdown_then_exit(got: &[String]) {
    let shutdown = got.iter().position(|m| m == "shutdown");
    assert!(shutdown.is_some(), "no shutdown: {got:?}");
    if let Some(exit) = got.iter().position(|m| m == "exit") {
        assert!(
            exit > shutdown.unwrap_or(0) && exit + 1 == got.len(),
            "{got:?}"
        );
    }
}
