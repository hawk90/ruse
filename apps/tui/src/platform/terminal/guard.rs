//! The terminal guard: enters raw mode + the alternate screen (pushing the capability-appropriate
//! mode set) and restores everything on drop, even on panic (F-010 acceptance #3). A suspend (`:suspend`,
//! CTRL-Z, #988) restores the terminal the same way, stops the process, and enters it again on SIGCONT.
//!
//! INV-TERM-RESTORE: the guard is the one owner of the terminal's modes. It arms one precomputed restore,
//! and every exit path takes it by one atomic swap: the drop, a suspend, a failed enter, the panic hook, the
//! signal watchdog ([`restore_now`]) and the crash-signal handler (`signals::install_crash_restore`, #2527),
//! which an `abort()` reaches through its SIGABRT although it runs no hook and no `Drop`. Only SIGKILL
//! escapes it.

use std::io::{self, Write};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::ThreadId;

use crossterm::{queue, terminal};

use crate::platform::terminal::caps;
use crate::platform::terminal::caps::detect::detect_capabilities;

/// Restores the terminal on drop, even on panic. Owns the capability ledger so the exact set of
/// modes pushed on enter is the exact set reset on exit (F-010 acceptance #3 — no shell corruption).
pub(crate) struct TermGuard {
    ledger: caps::ledger::Ledger,
}
impl TermGuard {
    /// Whether the terminal confirmed DEC synchronized output (mode 2026) at startup — read once
    /// and held (INV-RENDER-PROFILE: the profile is pinned, never re-probed on frame noise). The
    /// render diff fences a repaint in `?2026h`/`l` when this is true so the frame lands atomically.
    pub(crate) fn sync_output(&self) -> bool {
        self.ledger
            .enabled(caps::ledger::Capability::SynchronizedOutput)
    }

    /// Health-check readouts of the pinned ledger (F-030): whether these capabilities were detected.
    pub(crate) fn bracketed_paste(&self) -> bool {
        self.ledger
            .enabled(caps::ledger::Capability::BracketedPaste)
    }

    pub(crate) fn sgr_mouse(&self) -> bool {
        self.ledger.enabled(caps::ledger::Capability::SgrMouse)
    }

    pub(crate) fn focus_events(&self) -> bool {
        self.ledger.enabled(caps::ledger::Capability::FocusEvents)
    }

    /// The inline-graphics protocol detected at startup, pinned like [`Self::sync_output`] (F-031 slice
    /// 3b-2b / D-053). The render loop lowers image blocks to real pixels on a capable terminal, else the
    /// placeholder (INV-CAP-DEGRADE).
    pub(crate) fn graphics(&self) -> caps::ledger::GraphicsProtocol {
        self.ledger.graphics()
    }

    #[cfg(unix)]
    pub(crate) fn input_modes(&self) -> crate::platform::terminal::deadline::Modes {
        use caps::ledger::{Capability, KeyEncoding};
        let mouse = self.ledger.enabled(Capability::SgrMouse);
        crate::platform::terminal::deadline::Modes {
            kitty: self.ledger.key_encoding() == KeyEncoding::Kitty,
            paste: self.ledger.enabled(Capability::BracketedPaste),
            // ruse turns on 1002/1003 with 1006 or not at all (`caps::sequences::enter`).
            mouse,
            sgr_mouse: mouse,
            inband_resize: self.ledger.enabled(Capability::ResizeEvents),
        }
    }

    pub(crate) fn enter() -> io::Result<TermGuard> {
        // Before raw mode: from here every crash signal hands the terminal back (#2527).
        crate::platform::signals::install_crash_restore();
        // Before raw mode and the probe: from here fd 0 is the editor's own non-blocking open of the
        // terminal, so no read of it blocks the loop (#2525), and the shell's open is never changed.
        #[cfg(unix)]
        crate::platform::terminal::tty::open_private();
        // Before the probe: the modifyOtherKeys request follows the reader that is open (RFC-0030 R6).
        crate::platform::terminal::events::open_reader();
        let paste_early = !caps::override_set(&std::env::var("RUSE_NO_PASTE").unwrap_or_default());
        let ledger = enter_with(&mut LiveTerminal, paste_early)?;
        Ok(TermGuard { ledger })
    }

    /// Suspend the editor (#988), as nvim's `tui_suspend`: pop the pushed modes, leave the alternate screen
    /// and raw mode, stop the process group with SIGTSTP, and once continued (SIGCONT, the shell's `fg`)
    /// enter raw mode and the alternate screen again and push the same modes. The ledger is not probed
    /// again (INV-RENDER-PROFILE). The caller repaints the whole screen at the terminal's size now. An
    /// error re-entering leaves the terminal restored and the guard disarmed.
    pub(crate) fn suspend(&self) -> io::Result<()> {
        suspend_with(&mut LiveTerminal, &self.ledger)
    }
}

/// The steps of [`TermGuard::enter`], as a seam so the unwind order unit-tests without a terminal (#786).
trait Setup {
    fn raw_mode_on(&mut self) -> io::Result<()>;
    /// Arm [`restore`] with the mode pops `exit`.
    fn arm(&mut self, exit: Vec<u8>);
    fn alt_screen_on(&mut self) -> io::Result<()>;
    /// Probe the terminal (never fails: a failed probe leaves the env/default belief).
    fn probe(&mut self) -> caps::ledger::Ledger;
    /// Push the modes the ledger enables.
    fn push(&mut self, enter: &[u8]) -> io::Result<()>;
    /// Undo whatever is armed — pop the pushed modes, leave the alternate screen, show the cursor, leave
    /// raw mode — and disarm.
    fn restore(&mut self);
    /// Stop the process until it is continued (a suspend, #988).
    fn stop(&mut self);
}

/// Bracketed paste on and off (mode 2004).
const PASTE_ON: &[u8] = b"\x1b[?2004h";
const PASTE_OFF: &[u8] = b"\x1b[?2004l";

/// Enter raw mode and the alternate screen, probe, and push the ledger's modes. On an error after raw
/// mode is on, every step already taken is undone and the restore disarmed before the error returns: no
/// guard exists yet, so nothing else would leave the terminal raw-free (#786). `paste_early` turns
/// bracketed paste on for the probe (#1745); false when the user forced it off (`$RUSE_NO_PASTE`).
fn enter_with(t: &mut impl Setup, paste_early: bool) -> io::Result<caps::ledger::Ledger> {
    t.raw_mode_on()?;
    // Armed at once, so a signal or panic from here on (the probe included) still leaves the alternate
    // screen and raw mode; the modes the ledger pushes are added once they are known.
    t.arm(Vec::new());
    let entered = enter_after_raw(t, paste_early);
    if entered.is_err() {
        t.restore();
    }
    entered
}

fn enter_after_raw(t: &mut impl Setup, paste_early: bool) -> io::Result<caps::ledger::Ledger> {
    t.alt_screen_on()?;
    // Bracketed paste goes on BEFORE the probe (#1745), as nvim sets it at startup unasked: a paste made
    // while the probe reads the terminal then arrives in `CSI 200 ~ … CSI 201 ~`, and its typeahead
    // replays as one paste instead of as typed keys. An unknown DEC private mode is a no-op to set.
    if paste_early {
        t.arm(PASTE_OFF.to_vec());
        t.push(PASTE_ON)?;
    }
    // Probe AFTER raw mode (so replies arrive as raw bytes) and inside the alt screen (so query echoes, if
    // any, never touch the parent scrollback).
    let ledger = t.probe();
    let mut enter = Vec::new();
    let mut exit = caps::sequences::exit(&ledger);
    if paste_early && !ledger.enabled(caps::ledger::Capability::BracketedPaste) {
        // The ledger does not keep it: off again, and popped on exit in case this write fails part way.
        enter.extend_from_slice(PASTE_OFF);
        exit.extend_from_slice(PASTE_OFF);
    }
    enter.extend_from_slice(&caps::sequences::enter(&ledger));
    // Armed before the push: a mode the terminal took is popped even if the write fails part way.
    t.arm(exit);
    t.push(&enter)?;
    Ok(ledger)
}

/// A suspend (#988): restore the terminal, stop, and on SIGCONT enter it again with the ledger's modes.
fn suspend_with(t: &mut impl Setup, ledger: &caps::ledger::Ledger) -> io::Result<()> {
    t.restore();
    t.stop();
    resume_with(t, ledger)
}

/// Enter the terminal again after a suspend: raw mode, the alternate screen, and the modes the ledger
/// enables (bracketed paste among them when it keeps it), armed as [`enter_with`] arms them. On an error
/// after raw mode is on, every step taken is undone before the error returns.
fn resume_with(t: &mut impl Setup, ledger: &caps::ledger::Ledger) -> io::Result<()> {
    t.raw_mode_on()?;
    t.arm(Vec::new());
    let resumed = resume_after_raw(t, ledger);
    if resumed.is_err() {
        t.restore();
    }
    resumed
}

fn resume_after_raw(t: &mut impl Setup, ledger: &caps::ledger::Ledger) -> io::Result<()> {
    t.alt_screen_on()?;
    t.arm(caps::sequences::exit(ledger));
    t.push(&caps::sequences::enter(ledger))
}

/// The real terminal behind [`Setup`].
struct LiveTerminal;

/// Raw mode on, the cooked mode kept for the restore (INV-TERM-RESTORE). The cooked mode is read here
/// ([`crate::platform::terminal::tty::fd`], the device crossterm uses) so a signal handler can put it back with one
/// `tcsetattr`; raw mode itself is crossterm's `enable_raw_mode` (`cfmakeraw`), because crossterm's decoder
/// reads its own raw-mode flag: with the flag off it decodes a `\n` byte as Enter instead of Ctrl-J
/// (`event/sys/unix/parse.rs`, its issue #371), so raw mode set behind its back turned `<C-j>` into `<CR>`.
/// The guard keeps that flag in step: on here, off in [`restore`] (`raw_mode_off`). Only a crash or the
/// watchdog, which end the process, put the mode back without clearing it.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-TERM-RESTORE: the guard is the one owner of raw mode"
)]
fn raw_mode_on() -> io::Result<()> {
    #[cfg(unix)]
    {
        let fd = crate::platform::terminal::tty::fd()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no terminal"))?;
        // SAFETY: a zeroed termios is a valid out-struct; `fd` is the terminal, open for the process's life.
        let cooked = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return Err(io::Error::last_os_error());
            }
            t
        };
        terminal::enable_raw_mode()?;
        *COOKED.lock().unwrap_or_else(PoisonError::into_inner) = Some((fd, cooked));
        Ok(())
    }
    #[cfg(not(unix))]
    terminal::enable_raw_mode()
}

/// Raw mode off through crossterm, so its raw-mode flag (which its decoder reads, [`raw_mode_on`]) is cleared
/// and a resume can set it again. On unix the cooked mode is already back ([`hand_back`]); crossterm puts back
/// the same mode it read.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-TERM-RESTORE: the guard is the one owner of raw mode"
)]
fn raw_mode_off() {
    let _ = terminal::disable_raw_mode();
}

impl Setup for LiveTerminal {
    fn raw_mode_on(&mut self) -> io::Result<()> {
        raw_mode_on()
    }

    fn arm(&mut self, exit: Vec<u8>) {
        arm(exit);
    }

    fn alt_screen_on(&mut self) -> io::Result<()> {
        queue!(io::stdout(), terminal::EnterAlternateScreen)?;
        io::stdout().flush()
    }

    fn probe(&mut self) -> caps::ledger::Ledger {
        let (ledger, typed) = detect_capabilities();
        // Input typed while the probe read the terminal are read first, before any new input (#1013).
        // A paste made meanwhile is one paste event (#1745).
        for ev in caps::typeahead::decode(&typed) {
            crate::platform::terminal::breakcheck::push(ev);
        }
        ledger
    }

    fn push(&mut self, enter: &[u8]) -> io::Result<()> {
        let mut out = io::stdout();
        out.write_all(enter)?;
        out.flush()
    }

    fn restore(&mut self) {
        restore(false);
    }

    fn stop(&mut self) {
        crate::platform::signals::stop_process_group();
    }
}

/// What every exit path writes to hand the terminal back (INV-TERM-RESTORE), armed by [`TermGuard::enter`]
/// and taken by the first restore, so the terminal is restored exactly once: leaving the alternate screen a
/// second time would restore the cursor saved on entry and put the shell prompt over a panic message printed
/// after the first restore. Built ahead of time, so a signal handler can hand the terminal back with
/// async-signal-safe calls only (`write(2)` and `tcsetattr(3)`, #2527): an `abort()` runs no hook and no
/// `Drop`, but it raises SIGABRT, whose handler (`signals::install_crash_restore`) takes it.
struct Armed {
    /// The pushed modes popped, then the alternate screen left and the cursor shown.
    bytes: Vec<u8>,
    /// The terminal's fd and its mode before raw mode, put back after the bytes.
    #[cfg(unix)]
    cooked: Option<(libc::c_int, libc::termios)>,
}

/// The one armed restore, or null. Taken by an atomic swap, so whichever exit path takes it (the guard's
/// drop, the panic hook, a suspend, the signal watchdog or a crash handler) is its only holder.
static ARMED: AtomicPtr<Armed> = AtomicPtr::new(std::ptr::null_mut());

/// The thread that entered the terminal, whose panic ends the session.
static OWNER: Mutex<Option<ThreadId>> = Mutex::new(None);

/// The terminal's fd and mode before [`LiveTerminal::raw_mode_on`] made it raw, copied into each arm.
#[cfg(unix)]
static COOKED: Mutex<Option<(libc::c_int, libc::termios)>> = Mutex::new(None);

/// What leaving the editor's screen writes after the mode pops: the alternate screen left, the cursor shown.
const LEAVE: &[u8] = b"\x1b[?1049l\x1b[?25h";

/// Arm (or re-arm) the restore with the mode pops `exit`, for the calling thread.
fn arm(exit: Vec<u8>) {
    let mut bytes = exit;
    bytes.extend_from_slice(LEAVE);
    let armed = Box::new(Armed {
        bytes,
        #[cfg(unix)]
        cooked: *COOKED.lock().unwrap_or_else(PoisonError::into_inner),
    });
    *OWNER.lock().unwrap_or_else(PoisonError::into_inner) = Some(std::thread::current().id());
    let old = ARMED.swap(Box::into_raw(armed), Ordering::SeqCst);
    if !old.is_null() {
        // SAFETY: the swap made this thread the only holder of `old`, a `Box` leaked by an earlier arm.
        drop(unsafe { Box::from_raw(old) });
    }
}

/// Take the armed restore, if any: the caller is then its only holder.
fn take() -> Option<*mut Armed> {
    let p = ARMED.swap(std::ptr::null_mut(), Ordering::SeqCst);
    (!p.is_null()).then_some(p)
}

/// Hand the terminal back: write the bytes to fd 1, then put the cooked mode back. Async-signal-safe on
/// unix: `write(2)` and `tcsetattr(3)` only, no lock, no allocation.
fn hand_back(a: &Armed) {
    #[cfg(unix)]
    {
        let mut rest: &[u8] = &a.bytes;
        while !rest.is_empty() {
            // SAFETY: writes a valid buffer to fd 1; a failure (no terminal after a hang-up) ends the write.
            let n = unsafe { libc::write(1, rest.as_ptr().cast(), rest.len()) };
            match usize::try_from(n) {
                Ok(n) if n > 0 => rest = &rest[n.min(rest.len())..],
                _ if n < 0 && errno() == libc::EINTR => {}
                _ => break,
            }
        }
        if let Some((fd, t)) = &a.cooked {
            // SAFETY: `fd` is the terminal, open for the process's life (`tty::fd`); `t` is the termios read
            // from it before raw mode.
            unsafe {
                libc::tcsetattr(*fd, libc::TCSANOW, t);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let mut out = io::stdout();
        let _ = out.write_all(&a.bytes);
        let _ = out.flush();
    }
}

/// The calling thread's `errno`, read the way `std::io::Error::last_os_error` reads it (async-signal-safe).
#[cfg(unix)]
fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Restore the terminal from a signal handler or the signal watchdog (#897, #2527), whose main thread may be
/// stuck holding the stdout lock or may never run again: the armed bytes (the pushed modes popped, then the
/// alternate screen left and the cursor shown) as raw `write(2)`s to fd 1, then the cooked mode back. Pops
/// focus reports, mouse and bracketed paste too, so the parent shell is not sent `CSI I` / `CSI O` or mouse
/// reports after a fatal signal (#1220). Async-signal-safe: an atomic swap, `write(2)` and `tcsetattr(3)`; the
/// taken record is never freed (a handler may not call `free`, and the process is ending). Does nothing once
/// restored.
pub(crate) fn restore_now() {
    if let Some(p) = take() {
        // SAFETY: `take` made this the only holder; the record stays allocated (leaked).
        hand_back(unsafe { &*p });
    }
}

/// Restore the terminal if it is still in the editor's modes: reset the pushed modes, leave the alternate
/// screen, show the cursor, leave raw mode. Called by the guard's drop, a suspend, a failed enter and the panic
/// hook BEFORE the panic message prints (#866), since a message printed on the alternate screen is wiped when
/// it is left. `only_from_owner`: do nothing unless called on the thread that entered the terminal (a panic on
/// a worker thread does not end the session, so the editor's screen must stay). The frames written so far are
/// flushed first, so the restore comes after them. Never blocks on the restore record.
pub(crate) fn restore(only_from_owner: bool) {
    if only_from_owner {
        let owner = match OWNER.try_lock() {
            Ok(g) => *g,
            Err(std::sync::TryLockError::Poisoned(p)) => *p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if owner.is_some_and(|t| t != std::thread::current().id()) {
            return;
        }
    }
    let _ = io::stdout().flush();
    if let Some(p) = take() {
        // SAFETY: `take` made this the only holder of a `Box` leaked by `arm`.
        let armed = unsafe { Box::from_raw(p) };
        hand_back(&armed);
        raw_mode_off();
    }
}

/// Arm the restore with no pushed modes and no terminal mode, for a test that drives an exit path without a
/// terminal (`signals` tests).
#[cfg(test)]
pub(crate) fn arm_for_test() {
    arm(Vec::new());
}

/// Whether a restore is armed and not yet taken.
#[cfg(test)]
pub(crate) fn armed() -> bool {
    !ARMED.load(Ordering::SeqCst).is_null()
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        restore(false);
    }
}

/// One canary per INV-TERM-RESTORE path banned in `clippy.toml`: a banned path that stops resolving is only
/// a warning to clippy and the ban would silently stop; each canary names exactly its path under an
/// `#[expect]`, so the build fails once it no longer resolves. Nothing here is ever used.
mod canary {
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TERM-RESTORE: canary for `crossterm::terminal::enable_raw_mode`"
    )]
    const _: () = {
        let _ = crossterm::terminal::enable_raw_mode;
    };

    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TERM-RESTORE: canary for `crossterm::terminal::disable_raw_mode`"
    )]
    const _: () = {
        let _ = crossterm::terminal::disable_raw_mode;
    };
}

#[cfg(test)]
mod tests {
    //! The unwind of [`enter_with`] as a pure sequence (#786): each step can be made to fail, and the
    //! steps taken are recorded in order.

    use super::*;

    #[derive(Default)]
    struct Script {
        fail: Option<&'static str>,
        log: Vec<&'static str>,
        armed: bool,
        /// The bytes of each push, and the pops last armed.
        pushed: Vec<Vec<u8>>,
        exit: Vec<u8>,
        /// The probe's ledger enables bracketed paste.
        paste: bool,
    }

    impl Script {
        fn failing(step: &'static str) -> Script {
            Script {
                fail: Some(step),
                ..Script::default()
            }
        }

        fn step(&mut self, name: &'static str) -> io::Result<()> {
            self.log.push(name);
            if self.fail == Some(name) {
                Err(io::Error::other(name))
            } else {
                Ok(())
            }
        }
    }

    impl Setup for Script {
        fn raw_mode_on(&mut self) -> io::Result<()> {
            self.step("raw")
        }
        fn arm(&mut self, exit: Vec<u8>) {
            self.log.push("arm");
            self.armed = true;
            self.exit = exit;
        }
        fn alt_screen_on(&mut self) -> io::Result<()> {
            self.step("alt")
        }
        fn probe(&mut self) -> caps::ledger::Ledger {
            self.log.push("probe");
            let mut l = caps::ledger::Ledger::with_defaults();
            if self.paste {
                l.set_override(
                    caps::ledger::Capability::BracketedPaste,
                    caps::ledger::CapValue::Bool(true),
                );
            }
            l
        }
        fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.pushed.push(bytes.to_vec());
            self.step("push")
        }
        fn restore(&mut self) {
            self.log.push("restore");
            self.armed = false;
        }
        fn stop(&mut self) {
            self.log.push("stop");
        }
    }

    /// #988: a suspend restores the terminal before it stops, and enters it again after: raw mode, the
    /// alternate screen, then the ledger's modes, armed before they are pushed. No probe.
    #[test]
    fn a_suspend_restores_stops_and_enters_again() {
        let mut t = Script::default();
        let mut ledger = caps::ledger::Ledger::with_defaults();
        ledger.set_override(
            caps::ledger::Capability::BracketedPaste,
            caps::ledger::CapValue::Bool(true),
        );
        assert!(suspend_with(&mut t, &ledger).is_ok());
        assert_eq!(
            t.log,
            ["restore", "stop", "raw", "arm", "alt", "arm", "push"]
        );
        assert!(t.armed);
        assert_eq!(t.pushed, [caps::sequences::enter(&ledger)]);
        assert_eq!(t.exit, caps::sequences::exit(&ledger));
        assert!(t.pushed[0].windows(PASTE_ON.len()).any(|w| w == PASTE_ON));
    }

    #[test]
    fn a_failed_resume_leaves_the_terminal_restored() {
        let ledger = caps::ledger::Ledger::with_defaults();
        let mut t = Script::failing("alt");
        assert!(suspend_with(&mut t, &ledger).is_err());
        assert_eq!(t.log, ["restore", "stop", "raw", "arm", "alt", "restore"]);
        assert!(!t.armed);

        let mut t = Script::failing("raw");
        assert!(suspend_with(&mut t, &ledger).is_err());
        assert_eq!(t.log, ["restore", "stop", "raw"]);
        assert!(!t.armed);
    }

    #[test]
    fn a_clean_enter_stays_armed_and_never_restores() {
        let mut t = Script::default();
        assert!(enter_with(&mut t, false).is_ok());
        assert_eq!(t.log, ["raw", "arm", "alt", "probe", "arm", "push"]);
        assert!(t.armed);
    }

    /// #1745: bracketed paste is on before the probe reads the terminal, so a paste made meanwhile is
    /// marked. A ledger that keeps it pushes it again (a no-op) and pops it on exit; one that does not
    /// turns it off at once.
    #[test]
    fn bracketed_paste_is_on_while_the_probe_reads() {
        let mut t = Script::default();
        assert!(enter_with(&mut t, true).is_ok());
        assert_eq!(
            t.log,
            ["raw", "arm", "alt", "arm", "push", "probe", "arm", "push"]
        );
        assert_eq!(t.pushed, [PASTE_ON.to_vec(), PASTE_OFF.to_vec()]);
        assert_eq!(
            t.exit, PASTE_OFF,
            "popped on exit if the switch-off write fails"
        );

        let mut t = Script {
            paste: true,
            ..Script::default()
        };
        assert!(enter_with(&mut t, true).is_ok());
        assert_eq!(t.pushed, [PASTE_ON.to_vec(), PASTE_ON.to_vec()]);
        assert_eq!(t.exit, PASTE_OFF);
    }

    #[test]
    fn a_failed_early_paste_push_leaves_the_screen_before_probing() {
        let mut t = Script::failing("push");
        assert!(enter_with(&mut t, true).is_err());
        assert_eq!(t.log, ["raw", "arm", "alt", "arm", "push", "restore"]);
        assert!(!t.armed, "the restore is disarmed");
    }

    #[test]
    fn a_failed_raw_mode_leaves_nothing_to_undo() {
        let mut t = Script::failing("raw");
        assert!(enter_with(&mut t, false).is_err());
        assert_eq!(t.log, ["raw"]);
        assert!(!t.armed);
    }

    #[test]
    fn a_failed_alternate_screen_leaves_raw_mode() {
        let mut t = Script::failing("alt");
        assert!(enter_with(&mut t, false).is_err());
        assert_eq!(t.log, ["raw", "arm", "alt", "restore"]);
        assert!(!t.armed, "the restore is disarmed");
    }

    #[test]
    fn a_failed_mode_push_pops_the_modes_and_leaves_the_screen() {
        let mut t = Script::failing("push");
        let err = enter_with(&mut t, false).unwrap_err();
        assert_eq!(err.to_string(), "push");
        assert_eq!(
            t.log,
            ["raw", "arm", "alt", "probe", "arm", "push", "restore"]
        );
        assert!(!t.armed, "the restore is disarmed");
    }
}
