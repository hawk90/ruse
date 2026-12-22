//! The terminal's input events: the one place ruse asks crossterm for them (INV-WAKE, RFC-0049 slice 3,
//! #2288). `clippy.toml` bans `crossterm::event::{poll, read}` everywhere else.
//!
//! **The source is level-triggered.** On Unix ruse builds crossterm with `use-dev-tty`: its event source
//! waits in `poll(2)` (macOS: `select(2)`, through `filedescriptor`) on the tty and on the pipe its
//! `SIGWINCH` handler writes, and asks again on every wait. An fd it did not read is reported by the next
//! wait. crossterm's default source (mio) registers both edge-triggered (kqueue `EV_CLEAR`, epoll
//! `EPOLLET`) and returns from the middle of a poll's batch: a `SIGWINCH` reported first (a scheduler wake,
//! RFC-0038 § Waking, a fatal-signal wake, or a real resize) returned `Resize` and dropped the tty's
//! readiness, so a key that had arrived sat unread until another byte came (#2288); a key reported first
//! dropped the signal's, so a wake waited for the next one. Neither happens now: the wake and the key are
//! each seen at a wait, one after the other.
//!
//! **No zero timeout.** That source looks at the tty only while time is left (`while leftover != 0`), so a
//! zero-timeout `event::poll` would never see input, nor the events it already decoded and holds. A check
//! that must not block asks with [`NOW`] instead.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event};

/// The timeout of a check that must not block. Long enough that the source's loop runs (it checks for
/// time left before it decodes or polls), short enough to cost little when nothing is ready: macOS waits in
/// `select(2)` for at most this, Linux rounds a `poll(2)` timeout below 1 ms down to 0 and asks again until
/// it is spent. Only a thread stalled for longer than this inside crossterm skips the look; the caller then
/// sees "nothing ready" once and finds the input at its next check or wait, which is level-triggered.
///
/// On Linux `filedescriptor` passes `poll(2)` the timeout in whole milliseconds, rounded down, so a NOW check
/// that finds nothing busy-polls for the whole 50 µs (about one syscall a microsecond); macOS's `select(2)`
/// sleeps it instead. How often one runs: the CTRL-C check, once per `ruse_core::interrupt::POLL_INTERVAL`
/// (20 ms) of a long command (≤ 0.25 %); the loop's non-blocking read, at most once per pass that does not
/// block (a flood's pass ingests 8 ms, so ≤ ~0.6 %); [`input_waiting`], at most once per event read (the
/// empty answer clears its mark). An idle loop blocks and runs none.
pub(crate) const NOW: Duration = Duration::from_micros(50);

/// Create crossterm's event source, so its `SIGWINCH` handler exists before the scheduler or a fatal-signal
/// handler signals it (`event_loop::run`, #857). Reads nothing.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point; a zero timeout here only creates the source"
)]
pub(crate) fn open() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "INV-REPAINT: no Repaint; only the event source is wanted, not whether an event is ready"
    )]
    let _ = event::poll(Duration::ZERO);
}

/// The next event, waiting for it.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point"
)]
pub(crate) fn read() -> io::Result<Event> {
    let ev = event::read()?;
    MAYBE_HELD.store(true, Ordering::Relaxed);
    #[cfg(debug_assertions)]
    debug_note_read(&ev);
    Ok(ev)
}

/// The next event, waiting at most `timeout` (`None`: until one comes). A zero timeout does not block
/// ([`NOW`]). `Ok(None)` when the wait ended with no event.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point, never a zero timeout"
)]
pub(crate) fn next(timeout: Option<Duration>) -> io::Result<Option<Event>> {
    let ready = match timeout {
        None => true,
        Some(t) => event::poll(t.max(NOW))?,
    };
    if !ready {
        return Ok(None);
    }
    let ev = event::read()?;
    MAYBE_HELD.store(true, Ordering::Relaxed);
    #[cfg(debug_assertions)]
    debug_note_read(&ev);
    Ok(Some(ev))
}

/// A debug build's record of the events the loop read, for an end-to-end test that must know the editor
/// has read what it wrote before it writes more (#2510): when `RUSE_DEBUG_INPUT_LOG` names a file, each
/// event read appends one byte to it, ESC for the Esc key, `.` for any other event. A lone ESC decodes as
/// the Esc key only when the read that took it held nothing after it, so a harness that writes an ESC and
/// then waits for the next ESC byte here knows the editor read the ESC alone; Linux's PTY can hand a
/// master write to the slave after `write` returned (its flip buffer), so the slave's queue alone cannot
/// show that. Not compiled into a release build.
#[cfg(debug_assertions)]
fn debug_note_read(ev: &Event) {
    use std::io::Write as _;
    static LOG: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    let Some(log) = LOG.get_or_init(|| {
        let path = std::env::var_os("RUSE_DEBUG_INPUT_LOG")?;
        let mut open = std::fs::OpenOptions::new();
        open.create(true).append(true);
        // Readable by this user only, like the editor's other state files.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let file = open.open(path).ok()?;
        Some(std::sync::Mutex::new(file))
    }) else {
        return;
    };
    let esc = matches!(
        ev,
        Event::Key(k) if k.code == event::KeyCode::Esc && k.kind == event::KeyEventKind::Press
    );
    let mut file = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A failed note only leaves the test waiting for it, under its hang guard.
    let _ = file.write_all(if esc { b"\x1b" } else { b"." });
}

/// Whether an event may be held decoded inside crossterm: set when a read returned one (the rest of that
/// read's bytes are decoded and kept for the next reads), cleared when a [`NOW`] poll finds none.
static MAYBE_HELD: AtomicBool = AtomicBool::new(false);

/// Whether input waits for the loop, without blocking and without reading it: unread bytes on the tty
/// ([`tty_has_input`], one `ioctl`), else, only after a read returned an event, an event crossterm already
/// decoded (a [`NOW`] poll; one that finds none clears the mark, so a session that is not typing never pays
/// the wait). The paint hold for typeahead (#2184) and the ingest's input check (rule 1 of RFC-0038's #2237
/// amendment, every `sched::INPUT_CHECK`) ask it. Asking loses, reorders and duplicates nothing: crossterm
/// keeps an event a poll found for the next read. A failed check counts as ready, so the caller meets the
/// error at its read.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point, never a zero timeout"
)]
pub(crate) fn input_waiting() -> bool {
    if tty_has_input() {
        return true;
    }
    if !MAYBE_HELD.load(Ordering::Relaxed) {
        return false;
    }
    match event::poll(NOW) {
        Ok(false) => {
            MAYBE_HELD.store(false, Ordering::Relaxed);
            false
        }
        _ => true,
    }
}

/// Whether the tty holds bytes not read yet: `FIONREAD` on the fd crossterm reads (stdin when it is a
/// terminal, else `/dev/tty`, as crossterm's `tty_fd` picks), a level check that asks crossterm nothing. A
/// failed check counts as input.
#[cfg(unix)]
fn tty_has_input() -> bool {
    use std::os::unix::io::AsRawFd;
    static DEV_TTY: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    // SAFETY: `isatty` takes any fd number.
    let fd = if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
        libc::STDIN_FILENO
    } else {
        match DEV_TTY.get_or_init(|| std::fs::File::open("/dev/tty").ok()) {
            Some(tty) => tty.as_raw_fd(),
            None => return true,
        }
    };
    let mut n: libc::c_int = 0;
    // SAFETY: `fd` is open for the process's life (stdin, or the `File` above); `n` is a valid out-pointer.
    let got = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) };
    got != 0 || n > 0
}

/// Off Unix no level check of the tty is made: [`input_waiting`] then asks crossterm after every read, and
/// the scheduler is never armed there, so only the paint hold asks.
#[cfg(not(unix))]
fn tty_has_input() -> bool {
    MAYBE_HELD.store(true, Ordering::Relaxed);
    false
}

/// One canary per INV-WAKE path banned in `clippy.toml` (RFC-0049 R3): a banned path that stops resolving is
/// only a warning to clippy and the ban would silently stop; each canary names exactly its path under an
/// `#[expect]`, so the build fails once it no longer resolves. Nothing here is ever called.
mod canary {
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-WAKE: canary for `crossterm::event::poll`"
    )]
    const _: () = {
        let _ = crossterm::event::poll;
    };

    #[expect(
        clippy::disallowed_methods,
        reason = "INV-WAKE: canary for `crossterm::event::read`"
    )]
    const _: () = {
        let _ = crossterm::event::read;
    };
}
