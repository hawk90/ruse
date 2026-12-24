//! Fatal-signal handling (#857). SIGTERM, SIGHUP (a closed terminal window) and an external SIGINT must not
//! leave the terminal raw or lose unsaved work. Ctrl-C never raises SIGINT here: raw mode turns it into a
//! key (#897; nvim also treats an external SIGINT to its TUI as deadly). The handler does only
//! async-signal-safe work: it records the signal in an atomic, rings the event loop's doorbell
//! ([`ring_loop`]), and wakes the watchdog thread through a pipe. The doorbell ends a blocked wait for input,
//! and the session loop then sees [`pending`] and ends. The caller journals every modified buffer
//! (`crate::recover::rescue_on_exit`), the terminal guard restores the terminal on the way out, and [`reraise`]
//! exits with the conventional killed-by-signal status.
//!
//! **The doorbell (RFC-0030 R4).** On Unix ruse reads the terminal itself (`terminal::input::reader`): its
//! wait covers the tty, a wake pipe and a signal pipe, and [`ring_loop`] writes one byte to the wake pipe, so a
//! wake is never a resize and needs no event source to exist first. ruse's SIGWINCH handler ([`on_winch`])
//! writes the signal pipe, which the reader turns into a resize. Under `RUSE_INPUT=crossterm` (the rollback
//! switch) no pipe is set and the doorbell is the self-sent SIGWINCH it was, which crossterm's source reports as
//! a resize.
//!
//! The watchdog (#897) covers a main thread that does not get back to the loop: a long-running command can
//! hold the loop. If the exit path has not started [`GRACE`] after the signal, the watchdog journals every
//! modified buffer itself, restores what it can of the terminal and re-raises. A hang-up that brings no SIGHUP
//! (the tty's other side gone, EOF or EIO on read) ends the session through the reader's `UnexpectedEof`
//! instead (`input_eof`, RFC-0030 R4).
//!
//! Every other signal whose default action ends the process (an `abort()`'s SIGABRT, a fault, `kill -QUIT`)
//! runs no hook and no `Drop`: its handler ([`install_crash_restore`], #2527) hands the terminal back with
//! async-signal-safe calls only and ends the process the way the signal would have.
//!
//! An external SIGTSTP (#1793) is not fatal: its handler sets a flag and rings the doorbell the same way, and
//! the loop suspends through the terminal guard ([`take_stop_request`]).

#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(unix)]
static PENDING: AtomicI32 = AtomicI32::new(0);

/// The write end of the watchdog's wake-up pipe, or -1 before [`install`].
#[cfg(unix)]
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

/// Held by whichever of the normal exit path and the watchdog ends the process, so only one does.
static EXIT: Mutex<()> = Mutex::new(());

/// How long the watchdog waits for the session loop to notice a signal before ending the process itself.
#[cfg(unix)]
const GRACE: std::time::Duration = std::time::Duration::from_millis(1000);

#[cfg(unix)]
extern "C" fn on_signal(sig: libc::c_int) {
    // Async-signal-safe only: atomics and write. The first signal wins.
    let _ = PENDING.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
    ring_loop();
    // SAFETY: write is async-signal-safe; the buffer is a valid one-byte local.
    unsafe {
        let fd = WAKE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            let byte = 1u8;
            libc::write(fd, std::ptr::addr_of!(byte).cast(), 1);
        }
    }
}

/// The write end of the event loop's wake pipe (RFC-0030 R4), or -1: no ruse reader (before it opens, or under
/// `RUSE_INPUT=crossterm`), when the doorbell is the self-sent SIGWINCH.
#[cfg(unix)]
static LOOP_WAKE_FD: AtomicI32 = AtomicI32::new(-1);

/// The write end of the reader's signal pipe, which [`on_winch`] writes, or -1.
#[cfg(unix)]
static WINCH_FD: AtomicI32 = AtomicI32::new(-1);

/// Ring the event loop's doorbell, so its wait for input ends (async-signal-safe: an atomic load and one
/// `write`, or one `kill`): a scheduler wake (`sched::Pump::wake`), a fatal signal ([`on_signal`]) or an
/// external SIGTSTP ([`on_stop`]). With ruse's reader open, one byte on its wake pipe (non-blocking: a full
/// pipe already rings); else a SIGWINCH at this process only, which crossterm's source reports as a resize
/// (a child learns of a size through `TIOCSWINSZ`, never through ruse's own signal). `errno` is kept.
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: self-signal, SIGWINCH to this process only (the crossterm fallback's doorbell); signals no child"
)]
pub(crate) fn ring_loop() {
    let saved = errno::get();
    let fd = LOOP_WAKE_FD.load(Ordering::SeqCst);
    // SAFETY: write, getpid and kill are async-signal-safe; the buffer is a valid one-byte local.
    unsafe {
        if fd >= 0 {
            let byte = 1u8;
            libc::write(fd, std::ptr::addr_of!(byte).cast(), 1);
        } else {
            libc::kill(libc::getpid(), libc::SIGWINCH);
        }
    }
    errno::set(saved);
}

/// SIGWINCH under ruse's reader: one byte on its signal pipe, which the reader turns into a resize (RFC-0030
/// R4). Async-signal-safe: an atomic load and one `write`; `errno` is kept.
#[cfg(unix)]
extern "C" fn on_winch(_: libc::c_int) {
    let saved = errno::get();
    let fd = WINCH_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write is async-signal-safe; the buffer is a valid one-byte local.
        unsafe {
            libc::write(fd, std::ptr::addr_of!(byte).cast(), 1);
        }
    }
    errno::set(saved);
}

/// ruse's reader is open (RFC-0030 R4): from now the doorbell writes `wake` and a SIGWINCH writes `winch`
/// (both non-blocking pipe write ends the reader owns for the process's life). Installs the SIGWINCH handler,
/// which crossterm's event source installed before; ruse never creates that source on this path.
#[cfg(unix)]
pub(crate) fn set_loop_pipes(wake: libc::c_int, winch: libc::c_int) {
    WINCH_FD.store(winch, Ordering::SeqCst);
    set_handler(libc::SIGWINCH, on_winch);
    LOOP_WAKE_FD.store(wake, Ordering::SeqCst);
}

/// Install the SIGTERM / SIGHUP / SIGINT handler and its watchdog (once per process). Call after the loop's
/// input source is open (`terminal::events::open`), so the doorbell ([`ring_loop`]) ends its wait.
pub fn install() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            start_watchdog();
            for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                set_handler(sig, on_signal);
            }
            install_stop();
        });
    }
}

/// Put SIGCHLD back to its default action, with no flags (#1905). Call first thing at startup, before any
/// child is spawned or any thread started. An ignored SIGCHLD survives `execve`, so a parent can hand it
/// down; on Linux the kernel then reaps every child by itself (macOS keeps the ignored disposition but
/// drops that at exec), `waitpid`/`waitid` fail with `ECHILD`, and an exited child keeps neither its exit
/// status nor its pid and group id for ruse (`crate::child::reap` relies on both). A no-op off unix.
pub fn reset_child_reaping() {
    #[cfg(unix)]
    // SAFETY: a zeroed sigaction is a valid starting value on every unix libc; SIG_DFL with no flags and
    // an empty mask, and every pointer is valid.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = libc::SIG_DFL;
        sa.sa_flags = 0;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
    }
}

/// Point `sig` at `handler`, restarting interrupted system calls.
#[cfg(unix)]
fn set_handler(sig: libc::c_int, handler: extern "C" fn(libc::c_int)) {
    // SAFETY: a zeroed sigaction is a valid starting value on every unix libc; the handler is an
    // `extern "C" fn(c_int)` that does only async-signal-safe work, and every pointer is valid.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handler as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(sig, &sa, std::ptr::null_mut());
    }
}

/// An external SIGTSTP (`kill -TSTP`) asked for a suspend that the session loop has not run yet (#1793).
#[cfg(unix)]
static STOP_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`on_stop`] handles SIGTSTP: false when it was ignored at start, which is then kept (Vim's
/// `ignore_sigtstp`).
#[cfg(unix)]
static STOP_HANDLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_stop(_: libc::c_int) {
    // Async-signal-safe only: an atomic and the doorbell, as in `on_signal`.
    STOP_ASKED.store(true, Ordering::SeqCst);
    ring_loop();
}

/// Catch SIGTSTP (#1793) unless it was ignored when ruse started. A raw terminal never sends it (no
/// `ISIG`), so it only comes from outside, `kill -TSTP` or a job-control tool. Vim 9.1 then suspends as for
/// CTRL-Z, the terminal restored first; nvim 0.12.6 ignores it. ruse follows Vim: the default action
/// would stop ruse with the terminal left raw.
#[cfg(unix)]
fn install_stop() {
    // SAFETY: reads the current disposition into a valid out-struct; nothing is changed.
    let ignored = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGTSTP, std::ptr::null(), &mut old) == 0
            && old.sa_sigaction == libc::SIG_IGN
    };
    if !ignored {
        set_handler(libc::SIGTSTP, on_stop);
        STOP_HANDLED.store(true, Ordering::SeqCst);
    }
}

/// Whether an external SIGTSTP asked for a suspend since the last call (#1793). The session loop then
/// suspends as `:stop!` does, through the terminal guard.
pub fn take_stop_request() -> bool {
    #[cfg(unix)]
    {
        STOP_ASKED.swap(false, Ordering::SeqCst)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Spawn the watchdog thread on a fresh close-on-exec pipe. Without a pipe there is no watchdog, and the
/// handler still works as before.
#[cfg(unix)]
fn start_watchdog() {
    let mut fds = [-1; 2];
    // SAFETY: `fds` is a valid two-element out-array; fcntl only sets flags on the fds just created.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); // never leak into spawned children
        }
    }
    let [read_fd, write_fd] = fds;
    let spawned = std::thread::Builder::new()
        .name("ruse-signal-watchdog".into())
        .spawn(move || {
            let mut byte = 0u8;
            // SAFETY: a blocking one-byte read into a valid local from the pipe this thread owns.
            while unsafe { libc::read(read_fd, std::ptr::addr_of_mut!(byte).cast(), 1) } != 1 {}
            std::thread::sleep(GRACE);
            let Some(sig) = pending() else { return };
            // The exit path holds EXIT once it has started; then it finishes the job.
            let Ok(_exit) = EXIT.try_lock() else { return };
            crate::recover::rescue_on_exit("signal_watchdog");
            // The stuck main thread will not drop the language servers; their groups get the hangup the
            // terminal would have sent a foreground job (#1923).
            crate::child::groups::hang_up_all();
            restore_terminal();
            reraise(sig);
        });
    if spawned.is_ok() {
        WAKE_FD.store(write_fd, Ordering::SeqCst);
    }
}

/// Best-effort terminal teardown from outside the session (the guard lives on the stuck main thread): pop the
/// modes the guard pushed, leave the alt screen, show the cursor, leave raw mode, with a raw write since the
/// stuck thread may hold the stdout lock. After a hang-up there is no terminal to restore.
#[cfg(unix)]
fn restore_terminal() {
    crate::terminal::guard::restore_now();
}

/// The signals whose default action ends the process and that ruse does not end gracefully itself
/// (INV-TERM-RESTORE, #2527): an `abort()` (a panic while panicking, a failed allocation, a stack overflow's
/// report) raises SIGABRT; a fault raises SIGSEGV, SIGBUS, SIGILL, SIGFPE or SIGTRAP; the rest come from
/// outside (`kill -QUIT`, `kill -USR1`, a CPU or file-size limit). None runs a hook or a `Drop`, so each
/// would leave the terminal raw, on the alternate screen, with its modes pushed. SIGTERM, SIGHUP and SIGINT
/// end the session gracefully ([`install`]); SIGKILL and SIGSTOP cannot be caught.
#[cfg(unix)]
const CRASH_SIGNALS: &[libc::c_int] = &[
    libc::SIGABRT,
    libc::SIGQUIT,
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
    libc::SIGSYS,
    libc::SIGXCPU,
    libc::SIGXFSZ,
    libc::SIGALRM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGVTALRM,
    libc::SIGPROF,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    libc::SIGSTKFLT,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    libc::SIGPWR,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    libc::SIGIO,
    #[cfg(target_vendor = "apple")]
    libc::SIGEMT,
];

/// Each crash signal's action before [`install_crash_restore`], which [`on_crash`] puts back and runs. Set
/// once, before any handler is installed, and only read after.
#[cfg(unix)]
static CRASH_PREVIOUS: std::sync::OnceLock<Vec<(libc::c_int, libc::sigaction)>> =
    std::sync::OnceLock::new();

/// A crash signal: hand the terminal back (`guard::restore_now`, async-signal-safe) only once the process is
/// sure to end, then end it the way the signal would have.
///
/// - The previous action was the default: restore, put the default back and raise the signal again (blocked
///   while this handler runs, so it is delivered as it returns, and a shell sees the signal's own status and
///   core dump).
/// - The previous action was a handler (std's stack-overflow handler on SIGSEGV and SIGBUS, or one a
///   preloaded library installed): it is put back and run first, as the kernel would have run it. Only if it
///   leaves the default action in place is the terminal restored and the signal raised again. If it returns
///   with a handler still installed, the process goes on: the terminal stays the editor's, the restore stays
///   armed for the real exit, and this handler is installed again (#2527 review).
///
/// std's stack-overflow handler prints "has overflowed its stack" on the alternate screen and aborts; the
/// SIGABRT's `on_crash` then restores, and leaving the alternate screen clears that message (the panic log
/// keeps no record of it either). A fault returns into the faulting instruction, which faults again under the
/// default action. `errno` is saved on entry and put back on every return, so the interrupted code never sees
/// a value this handler left.
#[cfg(unix)]
extern "C" fn on_crash(sig: libc::c_int, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    let saved = errno::get();
    let previous = CRASH_PREVIOUS
        .get()
        .and_then(|all| all.iter().find(|(s, _)| *s == sig))
        .map(|(_, a)| *a);
    // SAFETY: `sigaction` and `raise` are async-signal-safe and take valid arguments; a previous handler is
    // called with the arguments the kernel gave this one, as the kernel would have called it, through the
    // signature its `SA_SIGINFO` flag names.
    unsafe {
        match previous {
            None => {
                crate::terminal::guard::restore_now();
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            Some(previous) if previous.sa_sigaction == libc::SIG_DFL => {
                crate::terminal::guard::restore_now();
                libc::sigaction(sig, &previous, std::ptr::null_mut());
                libc::raise(sig);
            }
            Some(previous) => {
                libc::sigaction(sig, &previous, std::ptr::null_mut());
                let handler = previous.sa_sigaction;
                if previous.sa_flags & libc::SA_SIGINFO != 0 {
                    let f: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                        std::mem::transmute(handler);
                    f(sig, info, ctx);
                } else {
                    let f: extern "C" fn(libc::c_int) = std::mem::transmute(handler);
                    f(sig);
                }
                let mut now: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &mut now) == 0
                    && now.sa_sigaction == libc::SIG_DFL
                {
                    crate::terminal::guard::restore_now();
                    libc::raise(sig);
                } else {
                    set_crash_handler(sig);
                }
            }
        }
    }
    errno::set(saved);
}

/// The calling thread's `errno`, read and written in place (async-signal-safe), for [`on_crash`].
#[cfg(unix)]
mod errno {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn location() -> *mut libc::c_int {
        // SAFETY: returns the calling thread's errno slot, valid for the thread's life.
        unsafe { libc::__errno_location() }
    }

    #[cfg(target_vendor = "apple")]
    fn location() -> *mut libc::c_int {
        // SAFETY: returns the calling thread's errno slot, valid for the thread's life.
        unsafe { libc::__error() }
    }

    pub(super) fn get() -> libc::c_int {
        // SAFETY: the calling thread's errno slot ([`location`]).
        unsafe { *location() }
    }

    pub(super) fn set(v: libc::c_int) {
        // SAFETY: the calling thread's errno slot ([`location`]).
        unsafe { *location() = v }
    }
}

/// Point `sig` at [`on_crash`] (async-signal-safe: one `sigaction`).
#[cfg(unix)]
fn set_crash_handler(sig: libc::c_int) {
    // SAFETY: a zeroed sigaction is a valid starting value; the handler has the `SA_SIGINFO` signature and
    // does only async-signal-safe work; every pointer is valid.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_crash
            as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
            as libc::sighandler_t;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(sig, &sa, std::ptr::null_mut());
    }
}

/// Hand the terminal back on every crash signal (INV-TERM-RESTORE, #2527), once per process, before the
/// terminal is entered. A signal ignored when ruse started stays ignored. Runs on the alternate signal stack
/// std sets up for each thread (`SA_ONSTACK`), so a stack overflow's SIGSEGV still reaches it. A no-op off
/// unix.
pub fn install_crash_restore() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let mut previous = Vec::new();
            for &sig in CRASH_SIGNALS {
                // SAFETY: reads the current action into a valid out-struct; nothing is changed.
                let old = unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    (libc::sigaction(sig, std::ptr::null(), &mut old) == 0).then_some(old)
                };
                if let Some(old) = old.filter(|o| o.sa_sigaction != libc::SIG_IGN) {
                    previous.push((sig, old));
                }
            }
            let previous = CRASH_PREVIOUS.get_or_init(|| previous);
            for (sig, _) in previous {
                set_crash_handler(*sig);
            }
        });
    }
}

/// Mark the process as exiting through the normal path, so the watchdog stands down. Hold the guard until
/// the process ends.
pub fn begin_exit() -> MutexGuard<'static, ()> {
    EXIT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The exit is decided (#2421, `app::exit::Exit`): the terminal is restored, so cooked, while the language
/// servers stop, and `CTRL-\` now raises SIGQUIT at the editor, whose default action would end it with
/// a core dump in the middle of the teardown. Ignored from here; a late SIGINT, SIGTERM or SIGHUP is only
/// recorded by its handler, and the decided exit no longer reads it.
pub fn ignore_late_quit() {
    #[cfg(unix)]
    // SAFETY: sets this process's SIGQUIT disposition to a valid constant.
    unsafe {
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
    }
}

/// The fatal signal received, if any.
pub fn pending() -> Option<i32> {
    #[cfg(unix)]
    {
        match PENDING.load(Ordering::SeqCst) {
            0 => None,
            sig => Some(sig),
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Stop this process's group with SIGTSTP, as the terminal's suspend character would (#988), and return once
/// it is continued. nvim's `tui_suspend` does the same `kill(0, SIGTSTP)`: the whole foreground job stops,
/// and the shell's `fg` continues it. The language servers ruse started lead their own process groups
/// (#1923), so they are not part of that job: each live server group is sent SIGTSTP first and SIGCONT once
/// ruse is continued, so they still stop and continue with the editor as nvim's servers (which share its
/// group) do. A group the kernel does not let stop (an orphaned one, such as a session leader's) returns at
/// once, and the servers are continued at once too. The caller has restored the terminal first: raw mode
/// keeps the terminal from sending the signal itself. While ruse handles SIGTSTP itself (#1793), it goes
/// back to its default action for the stop and is handled again once continued.
#[cfg_attr(
    unix,
    expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: own-group stop, `kill(0, SIGTSTP)`: the editor's own job; every child ruse starts leads its own session or group (#2471)"
    )
)]
pub fn stop_process_group() {
    #[cfg(unix)]
    {
        crate::child::groups::stop_all();
        let handled = STOP_HANDLED.load(Ordering::SeqCst);
        // SAFETY: `signal` with a valid number and the default action, then a plain kill to this process's
        // own group. POSIX delivers a signal sent to the calling process before `kill` returns, so the
        // process has stopped and been continued before the handler is set again.
        unsafe {
            if handled {
                libc::signal(libc::SIGTSTP, libc::SIG_DFL);
            }
            libc::kill(0, libc::SIGTSTP);
        }
        if handled {
            set_handler(libc::SIGTSTP, on_stop);
        }
        crate::child::groups::continue_all();
    }
}

/// End the process the way signal `sig` would have: restore its default action and raise it, so the
/// parent sees a killed-by-signal status (a shell reports 128 + `sig`). Falls back to exiting 128 + `sig`.
pub fn reraise(sig: i32) -> ! {
    #[cfg(unix)]
    // SAFETY: plain libc calls on this process with valid arguments; the default action terminates it.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, sig);
        libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        libc::raise(sig);
    }
    std::process::exit(128 + sig)
}

/// #1905: SIGCHLD inherited as ignored. Each probe re-runs this test binary with only that probe selected
/// and SIGCHLD ignored from the start, as a parent would hand it down through `execve`; the disposition is
/// process-wide, so it cannot be changed inside the shared test process. Without [`PROBE_ENV`] a probe
/// returns at once.
#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// Set (to the probe's name) in the re-run test process that runs one probe.
    const PROBE_ENV: &str = "RUSE_SIGCHLD_PROBE";

    /// Run `probe` alone in a fresh copy of this test binary started with SIGCHLD ignored, and require it
    /// passed.
    fn run_with_sigchld_ignored(probe: &str) {
        run_probe(probe, true);
    }

    /// Run `probe` alone in a fresh copy of this test binary, with SIGCHLD ignored from the start when
    /// `ignore_sigchld`, and require it passed: signal dispositions are process-wide, so a probe that changes
    /// them runs in a process of its own.
    fn run_probe(probe: &str, ignore_sigchld: bool) {
        let name = format!("signals::tests::{probe}");
        // Tethered (#2552): spawned directly, so the ignored SIGCHLD of the hook below survives (a shell
        // that execs the copy may reset it: dash does).
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test binary path"));
        command
            .args([name.as_str(), "--exact", "--test-threads=1", "--nocapture"])
            .env(PROBE_ENV, probe)
            .stdin(Stdio::null());
        if ignore_sigchld {
            // SAFETY: the hook runs in the forked child before exec and makes one async-signal-safe call.
            unsafe {
                command.pre_exec(|| {
                    libc::signal(libc::SIGCHLD, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        let out = crate::output_tethered(&mut command).expect("re-run the test binary");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "probe {name} failed\n--- stdout\n{stdout}\n--- stderr\n{stderr}"
        );
        assert!(
            stdout.contains("1 passed"),
            "probe {name} did not run\n--- stdout\n{stdout}"
        );
    }

    /// Whether this process is the re-run copy that should run `probe`.
    fn probing(probe: &str) -> bool {
        std::env::var(PROBE_ENV).is_ok_and(|v| v == probe)
    }

    /// Check that SIGCHLD came in ignored, then ignore it again in-process. Linux keeps the kernel's
    /// auto-reaping of an ignored SIGCHLD across `execve`; macOS keeps the ignored disposition but drops the
    /// auto-reaping at exec, so setting it again gives both platforms the state Linux inherits.
    fn start_ignored() {
        assert!(
            sigchld_ignored(),
            "the probe did not start with SIGCHLD ignored"
        );
        // SAFETY: a plain disposition change in this single-test process.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    }

    /// Whether SIGCHLD is ignored in this process right now.
    fn sigchld_ignored() -> bool {
        // SAFETY: reads the current disposition into a valid out-struct; nothing is changed.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old) == 0
                && old.sa_sigaction == libc::SIG_IGN
        }
    }

    /// Spawn `sh -c script` leading its own group. The `Child` is never waited on: `crate::child::reap` waits by pid.
    fn spawn_sh(script: &str) -> (Child, libc::pid_t) {
        let child = Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("sh spawns");
        let pid = libc::pid_t::try_from(child.id()).expect("pid fits");
        (child, pid)
    }

    /// The premise: started with SIGCHLD ignored and not reset, an exited child is reaped by the kernel, so
    /// waiting for it fails with ECHILD and its exit status is lost.
    #[test]
    fn an_inherited_ignored_sigchld_loses_the_child() {
        if !probing("an_inherited_ignored_sigchld_loses_the_child") {
            return run_with_sigchld_ignored("an_inherited_ignored_sigchld_loses_the_child");
        }
        start_ignored();
        let (_child, pid) = spawn_sh("exit 3");
        // A hang guard on the child's exit, which must come (#2297).
        let got =
            crate::child::reap::wait(pid, Some(Instant::now() + Duration::from_secs(60)), || {
                false
            });
        assert_eq!(
            got.as_ref().map_err(std::io::Error::raw_os_error).err(),
            Some(Some(libc::ECHILD)),
            "{got:?}"
        );
    }

    /// #1905: the startup reset puts SIGCHLD back to its default action, so a child is ours again: its exit
    /// status is waited for and reaped, and a running child is signalled and reaped by `reap::end`.
    #[test]
    fn the_startup_reset_restores_reaping() {
        if !probing("the_startup_reset_restores_reaping") {
            return run_with_sigchld_ignored("the_startup_reset_restores_reaping");
        }
        start_ignored();
        super::reset_child_reaping();
        assert!(!sigchld_ignored());
        let (_child, pid) = spawn_sh("exit 3");
        // A hang guard on the child's exit, which must come (#2297).
        let got =
            crate::child::reap::wait(pid, Some(Instant::now() + Duration::from_secs(60)), || {
                false
            });
        assert_eq!(
            got.as_ref().ok().copied().flatten().and_then(|s| s.code()),
            Some(3),
            "{got:?}"
        );
        // It outlives any stall, so only the SIGTERM can end it (#2297).
        let (_child, pid) = spawn_sh(crate::UNTIL_ORPHANED);
        let status =
            crate::child::reap::end(pid, crate::child::reap::SHELL).expect("signalled and reaped");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGTERM),
            "{status:?}"
        );
    }

    /// The handler [`super::on_crash`] as a `sighandler_t`, to compare with what `sigaction` reports.
    fn on_crash_handler() -> libc::sighandler_t {
        super::on_crash as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
            as libc::sighandler_t
    }

    /// The action `sig` has now.
    fn action(sig: libc::c_int) -> libc::sigaction {
        // SAFETY: reads the current action into a valid out-struct; nothing is changed.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(sig, std::ptr::null(), &mut now), 0);
            now
        }
    }

    /// #2527: every signal whose default action ends the process and that ruse does not end gracefully gets the
    /// restore handler, on the alternate signal stack. The list is written out here, apart from
    /// `CRASH_SIGNALS`, so a signal dropped from that list fails.
    #[test]
    fn every_crash_signal_gets_the_restore_handler() {
        if !probing("every_crash_signal_gets_the_restore_handler") {
            return run_probe("every_crash_signal_gets_the_restore_handler", false);
        }
        super::install_crash_restore();
        let mut want = vec![
            libc::SIGABRT,
            libc::SIGQUIT,
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGTRAP,
            libc::SIGSYS,
            libc::SIGXCPU,
            libc::SIGXFSZ,
            libc::SIGALRM,
            libc::SIGUSR1,
            libc::SIGUSR2,
            libc::SIGVTALRM,
            libc::SIGPROF,
        ];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        want.extend([libc::SIGSTKFLT, libc::SIGPWR, libc::SIGIO]);
        #[cfg(target_vendor = "apple")]
        want.push(libc::SIGEMT);
        for sig in want {
            let now = action(sig);
            assert_eq!(now.sa_sigaction, on_crash_handler(), "signal {sig}");
            assert_ne!(
                now.sa_flags & libc::SA_ONSTACK,
                0,
                "signal {sig} on the alternate stack"
            );
        }
        // The graceful ones are not the crash handler's.
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGTSTP] {
            assert_ne!(action(sig).sa_sigaction, on_crash_handler(), "signal {sig}");
        }
    }

    /// Calls of [`returning_handler`].
    static RETURNING_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// A handler that returns, as one a preloaded library installs: it leaves its own action in place and
    /// sets `errno`.
    extern "C" fn returning_handler(_: libc::c_int) {
        RETURNING_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::errno::set(libc::EBADF);
    }

    /// #2527 review: a crash signal whose previous handler returns does not end the process, so the terminal
    /// stays the editor's: the previous handler runs, the restore stays armed for the real exit, the crash
    /// handler is installed again, and the interrupted code's `errno` is unchanged. The real exit then
    /// restores.
    #[test]
    fn a_returning_previous_handler_keeps_the_restore_armed() {
        if !probing("a_returning_previous_handler_keeps_the_restore_armed") {
            return run_probe(
                "a_returning_previous_handler_keeps_the_restore_armed",
                false,
            );
        }
        // SAFETY: installs a plain handler that does only async-signal-safe work.
        unsafe {
            libc::signal(
                libc::SIGUSR2,
                returning_handler as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
        super::install_crash_restore();
        crate::terminal::guard::arm_for_test();
        for n in 1..=2 {
            super::errno::set(libc::EAGAIN);
            // SAFETY: raises a signal at this thread; its handler is installed above.
            unsafe {
                libc::raise(libc::SIGUSR2);
            }
            assert_eq!(super::errno::get(), libc::EAGAIN, "errno kept ({n})");
            assert_eq!(
                RETURNING_CALLS.load(std::sync::atomic::Ordering::SeqCst),
                n,
                "the previous handler ran ({n})"
            );
            assert!(crate::terminal::guard::armed(), "still armed ({n})");
            assert_eq!(
                action(libc::SIGUSR2).sa_sigaction,
                on_crash_handler(),
                "the crash handler is installed again ({n})"
            );
        }
        crate::terminal::guard::restore(false);
        assert!(!crate::terminal::guard::armed(), "the real exit restores");
    }
}
