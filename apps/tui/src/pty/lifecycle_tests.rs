//! PTY child-lifecycle and leak checks for the `:terminal` PTY (#915): after `UnixPty` is dropped, its
//! file descriptors, reader thread and child process are all gone, whether the child was still running,
//! exited on its own, or failed to exec (the reaper thread reaps the child shortly after `Drop` returns,
//! #1775); spawning under fd exhaustion fails cleanly, and so does a failure after the fork (#1754); resize
//! reaches the child; at exit `finish_reaping` ends a child that ignores SIGHUP within about 2 s and leaves
//! one that exits on SIGHUP alone (#1910); the master is close-on-exec, so a later child holds none (#1926). The `Drop`-timing and backpressure cases live in `pty.rs`'s own
//! `tests` module (#770, #771, #1775, #1788). The one reaper thread is started by each probe's warm-up spawn, so the thread baseline
//! already counts it.
//!
//! Counting the process's fds and threads is only exact with nothing else running, but the unit-test
//! binary runs many tests in parallel threads. So each counting probe re-runs this test binary with only
//! that probe selected (`--exact`, one test thread) and the [`PROBE_ENV`] variable set; without the
//! variable the probe returns at once. The exit probes are isolated the same way: `finish_reaping` cuts
//! short the hangup grace of every child the process-wide reaper holds, which would skew the `Drop`-timing
//! tests running beside them.

use std::io::Write as _;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use super::{finish_reaping, inject_fault, FaultPoint, Pty, UnixPty};

/// Set (to the probe's name) in the isolated child test process that runs one counting probe.
const PROBE_ENV: &str = "RUSE_PTY_LEAK_PROBE";
/// A liveness bound: how long a wait for something that must happen goes on before the test calls it hung.
/// Generous enough that no load reaches it, so a failure means "never", not "slow"; a wait that succeeds
/// returns at once (#2297). The LSP lifecycle probes share it through [`settles_to`].
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Run `probe` (a test fn in this module) alone in a fresh copy of this test binary and require it passed.
fn run_isolated(probe: &str) {
    run_probe("pty::lifecycle_tests", PROBE_ENV, probe);
}

/// Run `probe` (a test fn in `module`, a path from the crate root) alone in a fresh copy of this test
/// binary with `env` set to the probe's name, and require it passed. The LSP lifecycle probes share it
/// (#1753).
pub(crate) fn run_probe(module: &str, env: &str, probe: &str) {
    let name = format!("{module}::{probe}");
    let exe = std::env::current_exe().expect("test binary path");
    // Tethered: a killed run does not leave the copy (and so its children) running (#2552).
    let out = crate::output_tethered(
        std::process::Command::new(exe)
            .args([name.as_str(), "--exact", "--test-threads=1", "--nocapture"])
            .env(env, probe),
    )
    .expect("re-run the test binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "isolated probe {name} failed\n--- stdout\n{stdout}\n--- stderr\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "isolated probe {name} did not run\n--- stdout\n{stdout}"
    );
}

/// Whether this process is the isolated copy that should run `probe`.
fn probing(probe: &str) -> bool {
    std::env::var(PROBE_ENV).is_ok_and(|v| v == probe)
}

/// The fds open in this process, by number (`/dev/fd` lists them on both macOS and Linux). The directory
/// handle that lists them is closed before the list is returned, and filtered out by re-checking each fd.
pub(crate) fn open_fds() -> Vec<i32> {
    let names: Vec<i32> = std::fs::read_dir("/dev/fd")
        .expect("list /dev/fd")
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    names
        .into_iter()
        // SAFETY: F_GETFD only reads the descriptor flags of `fd`; it fails with EBADF once it is closed.
        .filter(|&fd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1)
        .collect()
}

/// This process's thread count, where the platform exposes it cheaply.
#[cfg(target_os = "linux")]
pub(crate) fn thread_count() -> Option<usize> {
    Some(std::fs::read_dir("/proc/self/task").ok()?.count())
}

/// This process's thread count, where the platform exposes it cheaply.
#[cfg(target_os = "macos")]
pub(crate) fn thread_count() -> Option<usize> {
    // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes for the PROC_PIDTASKINFO flavor.
    let n = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    usize::try_from(info.pti_threadnum).ok()
}

/// This process's thread count, where the platform exposes it cheaply.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn thread_count() -> Option<usize> {
    None
}

/// Poll `read` until it returns `want` or [`HANG_GUARD`] passes; the last value read.
pub(crate) fn settles_to<T: PartialEq + Copy>(want: T, read: impl Fn() -> T) -> T {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let got = read();
        if got == want || Instant::now() >= deadline {
            return got;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `true` once this process has no child at all, zombie or running: `waitpid(-1, WNOHANG)` fails with
/// ECHILD. Only meaningful in an isolated probe, where the PTY children are the only children.
pub(crate) fn no_children_left() -> bool {
    let mut status = 0;
    // SAFETY: `status` is a valid out-pointer; WNOHANG never blocks.
    let r = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
    r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
}

/// `true` once `pid` no longer exists, not even as a zombie: `kill(pid, 0)` fails with ESRCH.
pub(crate) fn gone(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes whether `pid` exists.
    let r = unsafe { libc::kill(pid, 0) };
    r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Read `rx` until the output contains `needle` or [`HANG_GUARD`] passes; whether it was seen.
fn saw(rx: &Receiver<Vec<u8>>, needle: &str) -> bool {
    let deadline = Instant::now() + HANG_GUARD;
    let mut out = Vec::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                out.extend_from_slice(&chunk);
                if String::from_utf8_lossy(&out).contains(needle) {
                    return true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
    false
}

/// Drain `rx` until the reader thread hangs up (it drops its sender as it ends) or [`HANG_GUARD`] passes;
/// whether it hung up.
fn disconnects(rx: &Receiver<Vec<u8>>) -> bool {
    let deadline = Instant::now() + HANG_GUARD;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
    false
}

/// After `Drop` the reader thread has ended (it was joined, so its sender is gone): whatever it queued
/// drains, then the channel reports a hangup at once, never "empty, still connected".
fn reader_ended(rx: &Receiver<Vec<u8>>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(_) => {}
            Err(TryRecvError::Disconnected) => return true,
            Err(TryRecvError::Empty) => return false,
        }
    }
}

/// How the child stands when its `UnixPty` is dropped, one per teardown path.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// Still running (`sleep`): `Drop` hangs it up and reaps it.
    Running,
    /// Exited on its own; the reader saw EOF first and the child waits as a zombie until `Drop` reaps it.
    Exited,
    /// `execvp` failed (no such program), so the forked child `_exit`ed with 127: the spawn-failure path.
    ExecFailed,
    /// The user's interactive shell (`'shell'`'s default), dropped at once (maybe before it even exec'd).
    ShellAtOnce,
}

/// Spawn a PTY child that ends as `how`, drop the PTY, and check that the child and the reader are gone.
fn spawn_and_drop(how: Ending) {
    let spawned = match how {
        Ending::Running => {
            UnixPty::spawn_detached(&["/bin/sh", "-c", "echo READY; sleep 30"], 24, 80)
        }
        Ending::Exited => UnixPty::spawn_detached(&["/bin/sh", "-c", "echo BYE"], 24, 80),
        Ending::ExecFailed => {
            UnixPty::spawn_detached(&["/nonexistent/ruse-no-such-program"], 24, 80)
        }
        Ending::ShellAtOnce => {
            UnixPty::spawn_detached(&[crate::shell::default_program().as_str()], 24, 80)
        }
    };
    let (pty, rx) = spawned.expect("spawn a PTY");
    let pid = pty.child_pid();
    match how {
        Ending::Running => assert!(saw(&rx, "READY"), "{how:?}: child never got ready"),
        Ending::Exited | Ending::ExecFailed => {
            assert!(
                disconnects(&rx),
                "{how:?}: reader never saw the child's EOF"
            );
        }
        Ending::ShellAtOnce => {}
    }
    drop(pty);
    assert!(
        reader_ended(&rx),
        "{how:?}: reader thread still connected after Drop"
    );
    // The reaper thread reaps it shortly after `Drop` returns (#1775).
    assert!(
        settles_to(true, || gone(pid)),
        "{how:?}: child {pid} left behind (running or zombie)"
    );
}

/// Outer half of [`fds_threads_and_children_return_to_baseline_probe`].
#[test]
fn fds_threads_and_children_return_to_baseline() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_isolated("fds_threads_and_children_return_to_baseline_probe");
}

/// Open and close many PTYs through every teardown path; afterwards the process holds exactly the fds and
/// threads it had before and has no child left, so neither the master, its reader dup, the wake pipe, the
/// reader thread nor the child (as a zombie) leaks.
#[test]
fn fds_threads_and_children_return_to_baseline_probe() {
    if !probing("fds_threads_and_children_return_to_baseline_probe") {
        return;
    }
    // An inherited ignored SIGCHLD would make Linux reap every child by itself (#1905).
    crate::signals::reset_child_reaping();
    if UnixPty::spawn_detached(&["/bin/sh", "-c", "exit 0"], 24, 80).is_err() {
        // No PTY available (sandbox): nothing to probe.
        return;
    }
    // The probe above warmed up whatever the first spawn initialises lazily; let its teardown settle.
    assert!(
        settles_to(true, no_children_left),
        "warm-up child not reaped"
    );
    let fds = open_fds().len();
    let threads = thread_count();

    let endings = [
        Ending::Running,
        Ending::Exited,
        Ending::ExecFailed,
        Ending::ShellAtOnce,
    ];
    for round in 0..5 {
        for how in endings {
            spawn_and_drop(how);
            assert!(
                settles_to(true, no_children_left),
                "round {round}, {how:?}: a child is left unreaped"
            );
        }
    }

    let after = settles_to(fds, || open_fds().len());
    assert_eq!(after, fds, "fds leaked: {fds} open before, {after} after");
    if let Some(before) = threads {
        let after = settles_to(threads, thread_count);
        assert_eq!(
            after, threads,
            "threads leaked: {before} before, {after:?} after"
        );
        scheduler_pool_starts_lazily(before);
    }
}

/// RFC-0038 slice 3 (B6): a scheduler starts no thread of its own; its pool's one worker starts with the
/// first job and runs every later one (no thread per job, as the journal hash had), and it ends with the
/// scheduler. So an idle session keeps its threads, and a large open adds one.
fn scheduler_pool_starts_lazily(baseline: usize) {
    use crate::sched::{Mode, Output, Scheduler, TaskKind};
    let mut s = Scheduler::new(Mode::Wake);
    let _pump = s.pump();
    assert_eq!(
        thread_count(),
        Some(baseline),
        "an idle scheduler adds no thread"
    );
    for n in 0..3u64 {
        let job = Box::new(|| Output::JournalHash([0; 32]));
        let task = s.submit(
            TaskKind::JournalHash,
            ruse_core::DocumentId::FIRST,
            ruse_core::Revision::ZERO,
            job,
        );
        assert_eq!(s.wait(task.expect("the pool takes it")).len(), 1);
        assert_eq!(thread_count(), Some(baseline + 1), "job {n}: one worker");
    }
    drop(s);
    let after = settles_to(Some(baseline), thread_count);
    assert_eq!(after, Some(baseline), "the worker ends with its scheduler");
}

/// Outer half of [`spawn_under_fd_exhaustion_fails_cleanly_probe`].
#[test]
fn spawn_under_fd_exhaustion_fails_cleanly() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_isolated("spawn_under_fd_exhaustion_fails_cleanly_probe");
}

/// The lowest fd limit that leaves exactly `free` fd numbers unused below it, given the `open` fds.
fn limit_leaving(open: &[i32], free: usize) -> libc::rlim_t {
    let mut limit: i32 = 0;
    loop {
        let used = open.iter().filter(|&&fd| fd < limit).count();
        if usize::try_from(limit).is_ok_and(|l| l - used == free) {
            return libc::rlim_t::try_from(limit).expect("limit fits rlim_t");
        }
        limit += 1;
    }
}

/// With only 0..=6 fds left to open, spawning either fails with an error (never a panic) or yields a
/// working PTY; either way nothing leaks: no fd, no child. Too few fds for even the wake pipe must fail.
#[test]
fn spawn_under_fd_exhaustion_fails_cleanly_probe() {
    if !probing("spawn_under_fd_exhaustion_fails_cleanly_probe") {
        return;
    }
    if UnixPty::spawn_detached(&["/bin/sh", "-c", "exit 0"], 24, 80).is_err() {
        // No PTY available (sandbox): nothing to probe.
        return;
    }
    assert!(
        settles_to(true, no_children_left),
        "warm-up child not reaped"
    );
    let mut saved = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `saved` is a valid out-pointer for getrlimit.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut saved) },
        0
    );
    let open = open_fds();
    let fds = open.len();

    let mut outcomes = Vec::new();
    for free in 0..=6 {
        let tight = libc::rlimit {
            rlim_cur: limit_leaving(&open, free).min(saved.rlim_cur),
            rlim_max: saved.rlim_max,
        };
        // SAFETY: lowering only the soft limit, below the unchanged hard limit, is always permitted.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &tight) }, 0);
        let spawned = UnixPty::spawn_detached(&["/bin/sh", "-c", "exit 0"], 24, 80);
        // Restore before anything else can need an fd (or panic while the limit is tight).
        // SAFETY: restoring the limits read above.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &saved) }, 0);
        outcomes.push((free, spawned.is_ok()));
        if let Ok((pty, rx)) = spawned {
            let pid = pty.child_pid();
            drop(pty);
            assert!(
                reader_ended(&rx),
                "free={free}: reader still connected after Drop"
            );
            assert!(
                settles_to(true, || gone(pid)),
                "free={free}: child {pid} left behind"
            );
        }
        assert!(
            settles_to(true, no_children_left),
            "free={free}: a child is left unreaped after a failed spawn"
        );
        let after = settles_to(fds, || open_fds().len());
        assert_eq!(
            after, fds,
            "free={free}: fds leaked ({fds} before, {after} after)"
        );
    }
    assert!(
        outcomes.iter().take(2).all(|&(_, ok)| !ok),
        "spawn succeeded with fewer than 2 free fds: {outcomes:?}"
    );
}

/// Outer half of [`a_failure_after_fork_reaps_the_child_probe`].
#[test]
fn a_failure_after_fork_reaps_the_child() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_isolated("a_failure_after_fork_reaps_the_child_probe");
}

/// #1754: when a step after the fork fails (the master clone, or the reader thread spawn), `spawn`
/// returns the error and the forked child is gone, not left running or as a zombie, and no fd leaks. The
/// child ignores SIGHUP and SIGTERM, so this also covers the SIGKILL escalation on the error path (#1788).
#[test]
fn a_failure_after_fork_reaps_the_child_probe() {
    if !probing("a_failure_after_fork_reaps_the_child_probe") {
        return;
    }
    if UnixPty::spawn_detached(&["/bin/sh", "-c", "exit 0"], 24, 80).is_err() {
        // No PTY available (sandbox): nothing to probe.
        return;
    }
    assert!(
        settles_to(true, no_children_left),
        "warm-up child not reaped"
    );
    let fds = open_fds().len();
    for point in [FaultPoint::CloneMaster, FaultPoint::SpawnReader] {
        inject_fault(point);
        let script = format!("trap '' HUP TERM; {}", crate::UNTIL_ORPHANED);
        let spawned = UnixPty::spawn_detached(&["/bin/sh", "-c", &script], 24, 80);
        let err = spawned.err().expect("the injected fault fails the spawn");
        assert!(
            err.to_string().contains("injected fault"),
            "{point:?}: unexpected error {err}"
        );
        assert!(
            settles_to(true, no_children_left),
            "{point:?}: the forked child is left behind"
        );
        let after = settles_to(fds, || open_fds().len());
        assert_eq!(
            after, fds,
            "{point:?}: fds leaked ({fds} before, {after} after)"
        );
    }
}

/// The descriptor number of `pty`'s master.
fn master_fd(pty: &UnixPty) -> i32 {
    use std::os::unix::io::AsRawFd;
    pty.master.as_ref().expect("a live master").as_raw_fd()
}

/// #1926: the master is close-on-exec once `spawn` returns.
#[test]
fn the_master_is_close_on_exec() {
    let Ok((pty, _rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", "sleep 30"], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    // SAFETY: F_GETFD only reads the descriptor flags of a live fd.
    let flags = unsafe { libc::fcntl(master_fd(&pty), libc::F_GETFD) };
    assert!(flags >= 0, "F_GETFD failed");
    assert_ne!(flags & libc::FD_CLOEXEC, 0, "the master is inheritable");
}

/// Whether `f` is marked close-on-exec.
fn is_cloexec(f: &std::fs::File) -> bool {
    use std::os::unix::io::AsRawFd;
    // SAFETY: F_GETFD only reads the descriptor flags of a live fd.
    let flags = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "F_GETFD failed");
    flags & libc::FD_CLOEXEC != 0
}

/// #2007: the master and the slave are close-on-exec as soon as they are opened, before any fork, so no
/// thread that forks and execs meanwhile can leak them into another child.
#[test]
fn the_pty_is_close_on_exec_from_the_open() {
    let Ok((master, slave)) = super::open_pty(24, 80) else {
        return; // no PTY available (sandbox)
    };
    assert!(is_cloexec(&master), "the master is inheritable after open");
    assert!(is_cloexec(&slave), "the slave is inheritable after open");
}

/// The identity `dev:ino:rdev` of what `fd` refers to in this process, or `None` when it is closed.
fn fd_identity(fd: i32) -> Option<String> {
    // SAFETY: an all-zero `stat` is a valid value of this plain C struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is a valid out-pointer; fstat fails with EBADF on a closed fd.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return None;
    }
    Some(format!("{}:{}:{}", st.st_dev, st.st_ino, st.st_rdev))
}

/// Set in [`a_later_child_inherits_no_master_probe`]'s process: `label=fd=identity` entries, `;`-separated.
const MASTERS_ENV: &str = "RUSE_PTY_MASTERS";

/// Start a fresh copy of this test binary and return the labels of the `(label, fd)` masters it holds:
/// an fd open at that number that refers to the same device as the master here.
fn masters_held_by_a_later_child(masters: &[(&str, i32)]) -> String {
    let masters = masters
        .iter()
        .map(|&(label, fd)| format!("{label}={fd}={}", fd_identity(fd).expect("a live master")))
        .collect::<Vec<_>>()
        .join(";");
    let probe = "pty::lifecycle_tests::a_later_child_inherits_no_master_probe";
    let out = crate::output_tethered(
        std::process::Command::new(std::env::current_exe().expect("test binary path"))
            .args([probe, "--exact", "--test-threads=1", "--nocapture"])
            .env(PROBE_ENV, "a_later_child_inherits_no_master_probe")
            .env(MASTERS_ENV, &masters),
    )
    .expect("re-run the test binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the probe did not run\n{stdout}\n{stderr}"
    );
    // On stderr, each on its own line: the harness's `test … ` prefix shares stdout's line.
    stderr
        .lines()
        .filter_map(|l| l.strip_prefix("HELD "))
        .collect::<Vec<_>>()
        .join(" ")
}

/// #1926: a process started after two terminals holds neither master. A fresh copy of this test binary
/// looks for each master by number and identity; as a control, it does find an inheritable duplicate.
///
/// Not by whether the number is open in a shell: `/bin/sh -c 'true <&10'` succeeds with fd 10 closed
/// under bash (macOS's `/bin/sh`), which first saves stdin with `F_DUPFD` at 10, so a master that landed
/// on fd 10 read as inherited.
#[test]
fn a_later_child_inherits_no_master() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    let Ok((first, _rx1)) = UnixPty::spawn_detached(&["/bin/sh", "-c", "sleep 30"], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    let (second, _rx2) =
        UnixPty::spawn_detached(&["/bin/sh", "-c", "sleep 30"], 24, 80).expect("a second terminal");
    // SAFETY: `dup` of a live fd; the copy is inheritable (dup clears FD_CLOEXEC) and closed below.
    let control = unsafe { libc::dup(master_fd(&first)) };
    assert!(control >= 0, "dup the master");
    let held = masters_held_by_a_later_child(&[
        ("control", control),
        ("first", master_fd(&first)),
        ("second", master_fd(&second)),
    ]);
    // SAFETY: closing the duplicate made above, which nothing else owns.
    unsafe { libc::close(control) };
    assert_eq!(held, "control", "the masters a later child holds");
}

/// Inner half of [`a_later_child_inherits_no_master`]: print `HELD <label>` to stderr for each master it holds.
#[test]
fn a_later_child_inherits_no_master_probe() {
    if !probing("a_later_child_inherits_no_master_probe") {
        return;
    }
    let masters = std::env::var(MASTERS_ENV).expect("the masters to look for");
    for m in masters.split(';') {
        let mut parts = m.splitn(3, '=');
        let (Some(label), Some(fd), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            panic!("malformed entry {m:?}");
        };
        let fd: i32 = fd.parse().expect("an fd number");
        if fd_identity(fd).as_deref() == Some(id) {
            let _ = writeln!(std::io::stderr(), "HELD {label}");
        }
    }
}

/// `resize` reaches the child: `stty size` reports the new window after `TIOCSWINSZ`.
#[test]
fn resize_reaches_the_child() {
    let script = "stty size; echo READY; read x; stty size; sleep 30";
    let Ok((mut pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    assert!(saw(&rx, "24 80\r\nREADY"), "child did not start at 24x80");
    pty.resize(30, 100).expect("resize");
    pty.write(b"\n").expect("write");
    assert!(saw(&rx, "30 100"), "child did not see the 30x100 resize");
}

/// #1805: writing to a child that never reads its input used to block in `write_all` once the tty's
/// input buffer filled, and with it the event loop. Now each write returns at once: the bytes queue up to
/// [`super::WRITE_QUEUE`], and past that the write is refused with `WouldBlock`. The child is in raw mode,
/// so the kernel throttles the master instead of discarding input as a canonical-mode line can.
///
/// #2297: no write is timed on the wall clock: the `WouldBlock` refusal shows the bytes queued, and a write
/// that blocked would hold the writing thread past the hang guard (the child sleeps past it, so it cannot
/// unblock the write by exiting).
#[test]
fn a_child_that_never_reads_does_not_block_writes() {
    let script = "stty raw -echo; echo READY; sleep 300";
    let Ok((pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    assert!(saw(&rx, "READY"), "child did not start");
    // On a thread, so a write that blocks fails the test instead of hanging it.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pty = pty;
        let chunk = [b'x'; 1024];
        let mut refused = None;
        for i in 0..(16 * 1024) {
            if let Err(e) = pty.write(&chunk) {
                refused = Some((i, e.kind()));
                break;
            }
        }
        let _ = done_tx.send(refused);
        drop(pty); // a full queue and a child that never reads must not hold Drop up either
    });
    let refused = done_rx
        .recv_timeout(HANG_GUARD)
        .expect("a write to a child that never reads blocked");
    let (at, kind) = refused.expect("16 MiB went to a child that never reads");
    assert_eq!(
        kind,
        std::io::ErrorKind::WouldBlock,
        "refused after {at} KiB"
    );
}

/// #1805: queued bytes still reach a child that reads, in order, after the queue backed up.
#[test]
fn queued_writes_reach_a_child_that_reads_later() {
    let script = "stty raw -echo; echo READY; sleep 1; head -c 200000 | cksum";
    let Ok((mut pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    assert!(saw(&rx, "READY"), "child did not start");
    let payload: Vec<u8> = (0..200_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let mut sent = 0;
    // The child reads everything in the end, so the drain is bounded by the hang guard only (#2297).
    let deadline = std::time::Instant::now() + HANG_GUARD;
    while sent < payload.len() && std::time::Instant::now() < deadline {
        let end = (sent + 1000).min(payload.len());
        match pty.write(&payload[sent..end]) {
            Ok(()) => sent = end,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => panic!("write failed: {e}"),
        }
    }
    assert_eq!(sent, payload.len(), "the queue never drained");
    let want = std::process::Command::new("cksum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write as _;
            c.stdin.take().expect("stdin").write_all(&payload)?;
            c.wait_with_output()
        })
        .expect("cksum runs");
    let want = String::from_utf8_lossy(&want.stdout).trim().to_owned();
    assert!(saw(&rx, &want), "the child did not read the bytes in order");
}

/// Spawn `script` on a PTY and wait until it prints `READY` (its traps are set). `None` with no PTY
/// available (sandbox).
fn spawn_ready(script: &str) -> Option<(UnixPty, libc::pid_t)> {
    let (pty, rx) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80).ok()?;
    assert!(saw(&rx, "READY"), "the child never got ready");
    let pid = pty.child_pid();
    Some((pty, pid))
}

/// Outer half of [`exit_ends_a_child_that_ignores_hup_and_term_within_2_s_probe`].
#[test]
fn exit_ends_a_child_that_ignores_hup_and_term_within_2_s() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_isolated("exit_ends_a_child_that_ignores_hup_and_term_within_2_s_probe");
}

/// A hangup whose graces no load outlasts (#2508): twice the hang guard each, so a SIGTERM can come only
/// from `finish_reaping`'s cut, and a SIGKILL only once the test ends the SIGTERM grace
/// ([`crate::child::reap::release`]).
const PATIENT_HANGUP: &crate::child::Escalation = &[
    crate::child::Step {
        signal: libc::SIGHUP,
        grace: Duration::from_secs(120),
    },
    crate::child::Step {
        signal: libc::SIGTERM,
        grace: Duration::from_secs(120),
    },
    crate::child::Step {
        signal: libc::SIGKILL,
        grace: crate::child::KILL_GRACE,
    },
];

/// #1910: at exit a child that ignores SIGHUP and SIGTERM gets SIGTERM at once instead of after the 2 s
/// hangup grace, then SIGKILL once the SIGTERM grace ends, as nvim bounds a non-PTY job, and the child is
/// gone when `finish_reaping` returns.
///
/// #2508: judged by events, not by how long the quit took. The hangup's graces are [`PATIENT_HANGUP`]'s
/// ([`super::TEST_HANGUP`]), so the SIGTERM comes only from the exit's cut; a watcher waits for that
/// SIGTERM in the reaper's trace, sees no SIGKILL before it and the child still running, and only then ends
/// the SIGTERM grace. `finish_reaping` waits as long as the injected schedule asks, so it returns on the
/// reap, not on its time limit.
#[test]
fn exit_ends_a_child_that_ignores_hup_and_term_within_2_s_probe() {
    if !probing("exit_ends_a_child_that_ignores_hup_and_term_within_2_s_probe") {
        return;
    }
    let script = format!("trap '' HUP TERM; echo READY; {}", crate::UNTIL_ORPHANED);
    let Some((pty, pid)) = spawn_ready(&script) else {
        return; // no PTY available (sandbox)
    };
    let start = Instant::now();
    let term_seen = |e: &crate::child::reap::trace::Event| {
        matches!(
            e,
            crate::child::reap::trace::Event::Signal {
                sig: libc::SIGTERM,
                sent: true
            }
        )
    };
    let watcher = std::thread::spawn(move || {
        let (term, before) = crate::child::reap::trace::wait_for(pid, start, HANG_GUARD, term_seen);
        let running = crate::child::reap::peek(pid);
        crate::child::reap::release(pid);
        (term.is_some(), before, running)
    });
    super::TEST_HANGUP.with(|t| t.set(Some(PATIENT_HANGUP)));
    drop(pty);
    finish_reaping();
    super::TEST_HANGUP.with(|t| t.set(None));
    let gone_at_return = gone(pid);
    let (term, before, running) = watcher.join().expect("the watcher");
    let (end, events) = crate::child::reap::trace::wait_end(pid, start, HANG_GUARD);
    assert!(
        term,
        "no SIGTERM: the hangup grace was not cut ({events:?})"
    );
    assert!(
        !crate::child::reap::trace::sent(&before, libc::SIGKILL),
        "SIGKILLed before the SIGTERM grace ended: {before:?}"
    );
    assert!(
        matches!(running, Ok(None)),
        "the child that ignores SIGTERM was not running at its SIGTERM ({running:?}): {events:?}"
    );
    assert!(end.is_some(), "the child was never reaped: {events:?}");
    assert!(
        crate::child::reap::trace::sent(&events, libc::SIGKILL),
        "{events:?}"
    );
    assert!(gone_at_return, "the child outlived finish_reaping");
}

/// Outer half of [`exit_leaves_a_child_that_exits_on_sighup_to_sighup_probe`].
#[test]
fn exit_leaves_a_child_that_exits_on_sighup_to_sighup() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_isolated("exit_leaves_a_child_that_exits_on_sighup_to_sighup_probe");
}

/// #1910: at exit a child that exits on SIGHUP, as shells do, still ends on the hangup alone: it never
/// sees SIGTERM, and the quit does not wait for a SIGTERM grace.
///
/// #2508: the exit's cut of the hangup grace is the hang guard ([`super::TEST_EXIT_HANGUP_GRACE`]) and the
/// hangup's graces are [`PATIENT_HANGUP`]'s, so nothing but the child's own exit on SIGHUP can end it before
/// the guard; that no SIGTERM was sent is read from the reaper's trace, not from how long the quit took.
#[test]
fn exit_leaves_a_child_that_exits_on_sighup_to_sighup_probe() {
    if !probing("exit_leaves_a_child_that_exits_on_sighup_to_sighup_probe") {
        return;
    }
    assert_eq!(super::EXIT_HANGUP_GRACE, Duration::from_millis(100));
    let dir = crate::TestDir::new("1910");
    let marker = dir.path("signals");
    let script = format!(
        "trap 'echo hup >> {m}; exit 0' HUP; trap 'echo term >> {m}' TERM; echo READY; {w}",
        m = marker.display(),
        w = crate::UNTIL_ORPHANED
    );
    let Some((pty, pid)) = spawn_ready(&script) else {
        return; // no PTY available (sandbox)
    };
    let start = Instant::now();
    super::TEST_HANGUP.with(|t| t.set(Some(PATIENT_HANGUP)));
    super::TEST_EXIT_HANGUP_GRACE.with(|t| t.set(Some(HANG_GUARD)));
    drop(pty);
    finish_reaping();
    super::TEST_EXIT_HANGUP_GRACE.with(|t| t.set(None));
    super::TEST_HANGUP.with(|t| t.set(None));
    let gone_at_return = gone(pid);
    let (end, events) = crate::child::reap::trace::wait_end(pid, start, HANG_GUARD);
    let seen = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        gone_at_return,
        "the child outlived finish_reaping: {events:?}"
    );
    assert!(
        matches!(end, Some((_, crate::child::reap::trace::Event::Reaped(_)))),
        "{events:?}"
    );
    assert!(seen.contains("hup"), "the child never saw SIGHUP: {seen:?}");
    assert!(
        !seen.contains("term") && !crate::child::reap::trace::sent(&events, libc::SIGTERM),
        "the child was sent SIGTERM: {seen:?} {events:?}"
    );
}
