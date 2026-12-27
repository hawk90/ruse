//! The terminal's input events: the one place the editor asks for them (INV-WAKE, RFC-0049 slice 3, #2288).
//! `clippy.toml` bans `crossterm::event::{poll, read}` everywhere else.
//!
//! Ruse's reader on Unix by default; `RUSE_INPUT=crossterm` is the rollback switch (RFC-0030 R1, C8).
//! That fallback is crossterm built with `use-dev-tty`: level-triggered; its mio default lost the tty (#2288).

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crossterm::event::{self, Event};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InputSource {
    Ruse,
    Crossterm,
}

static SOURCE: OnceLock<(InputSource, &'static str)> = OnceLock::new();

/// The rollback switch (C8): `RUSE_INPUT=crossterm` brings back crossterm's reader for one session.
const SWITCH: &str = "RUSE_INPUT";

pub(crate) fn input_source() -> Option<(InputSource, &'static str)> {
    SOURCE.get().copied()
}

fn ruse() -> bool {
    matches!(SOURCE.get(), Some((InputSource::Ruse, _)))
}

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

/// Decide the loop's reader and open ruse's (RFC-0030 R1), once. [`TermGuard::enter`] calls it before the probe,
/// so the modifyOtherKeys request follows the reader that is actually open (R6): a reader that fails to open
/// leaves crossterm's, whose parser drops the bytes of each `CSI 27 ; m ; c ~` key, and no request is sent.
///
/// [`TermGuard::enter`]: crate::platform::terminal::guard::TermGuard::enter
pub(crate) fn open_reader() -> InputSource {
    SOURCE
        .get_or_init(|| {
            let chosen = choose(std::env::var(SWITCH).ok().as_deref());
            match chosen {
                #[cfg(unix)]
                (InputSource::Ruse, why) => match open_ruse() {
                    Ok(()) => (InputSource::Ruse, why),
                    Err(e) => {
                        crate::observe::log::degrade("terminal", "input_reader", &e.to_string());
                        (InputSource::Crossterm, "ruse's reader could not open")
                    }
                },
                other => other,
            }
        })
        .0
}

/// Whether the loop reads with ruse's reader: [`open_reader`] has run and opened it.
pub(crate) fn ruse_reads() -> bool {
    ruse()
}

#[cfg(unix)]
fn open_ruse() -> io::Result<()> {
    // A debug build's hook for the fallback test (`RUSE_DEBUG_READER_FAIL`): the reader fails to open.
    #[cfg(debug_assertions)]
    if std::env::var_os("RUSE_DEBUG_READER_FAIL").is_some() {
        return Err(io::Error::other("RUSE_DEBUG_READER_FAIL"));
    }
    crate::platform::terminal::reader::open()
}

/// #857: open before any doorbell can ring: ruse's reader, if [`open_reader`] has not run yet, else
/// crossterm's event source.
pub(crate) fn open() {
    if open_reader() == InputSource::Crossterm {
        ct_open();
    }
}

fn choose(switch: Option<&str>) -> (InputSource, &'static str) {
    if !cfg!(unix) {
        (InputSource::Crossterm, "not Unix")
    } else if switch == Some("crossterm") {
        (
            InputSource::Crossterm,
            "RUSE_INPUT=crossterm (the rollback switch)",
        )
    } else {
        (InputSource::Ruse, "default")
    }
}

/// #857: crossterm's `SIGWINCH` handler exists before anything signals it.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point; a zero timeout here only creates the source"
)]
fn ct_open() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "INV-REPAINT: no Repaint; only the event source is wanted, not whether an event is ready"
    )]
    let _ = event::poll(Duration::ZERO);
}

/// The recovery prompt has no session timer: a held partial waits `Profile::default()` (50 ms), the config
/// not loaded yet.
pub(crate) fn read() -> io::Result<Option<Event>> {
    #[cfg(unix)]
    if ruse() {
        use crate::platform::terminal::reader::{self, Got};
        loop {
            let now = std::time::Instant::now();
            reader::expire_due(now);
            match reader::next(reader::escape_wake(now))? {
                Got::Event(ev) => {
                    #[cfg(debug_assertions)]
                    debug_note_event(&ev);
                    return Ok(Some(ev));
                }
                Got::Held => {
                    #[cfg(debug_assertions)]
                    debug_note_held();
                }
                Got::Woke if crate::platform::signals::pending().is_some() => return Ok(None),
                Got::Woke | Got::TimedOut => {}
            }
        }
    }
    ct_read().map(Some)
}

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point"
)]
fn ct_read() -> io::Result<Event> {
    let ev = event::read()?;
    MAYBE_HELD.store(true, Ordering::Relaxed);
    #[cfg(debug_assertions)]
    debug_note_read(Note::Event(&ev));
    Ok(ev)
}

pub(crate) fn next(timeout: Option<Duration>) -> io::Result<Option<Event>> {
    #[cfg(unix)]
    if ruse() {
        use crate::platform::terminal::reader::{self, Got};
        return Ok(match reader::next(timeout)? {
            Got::Event(ev) => {
                #[cfg(debug_assertions)]
                debug_note_event(&ev);
                Some(ev)
            }
            Got::Held => {
                #[cfg(debug_assertions)]
                debug_note_held();
                None
            }
            Got::Woke | Got::TimedOut => None,
        });
    }
    ct_next(timeout)
}

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point, never a zero timeout"
)]
fn ct_next(timeout: Option<Duration>) -> io::Result<Option<Event>> {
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
    debug_note_read(Note::Event(&ev));
    Ok(Some(ev))
}

#[cfg(unix)]
pub(crate) fn set_profile(profile: crate::platform::terminal::deadline::Profile) {
    if ruse() {
        crate::platform::terminal::reader::set_profile(profile, std::time::Instant::now());
    }
}

#[cfg(unix)]
pub(crate) fn set_modes(modes: crate::platform::terminal::deadline::Modes) {
    crate::platform::terminal::reader::set_modes(modes);
}

pub(crate) fn escape_wake() -> Option<Duration> {
    #[cfg(unix)]
    if ruse() {
        return crate::platform::terminal::reader::escape_wake(std::time::Instant::now());
    }
    None
}

pub(crate) fn expire_due() -> bool {
    #[cfg(unix)]
    if ruse() {
        return crate::platform::terminal::reader::expire_due(std::time::Instant::now());
    }
    false
}

#[cfg(all(unix, debug_assertions))]
fn debug_note_event(ev: &Event) {
    debug_note_read(Note::Event(ev));
    if crate::platform::terminal::reader::holds() {
        debug_note_held();
    }
}

#[cfg(all(unix, debug_assertions))]
fn debug_note_held() {
    let deadline =
        crate::platform::terminal::reader::escape_wake(std::time::Instant::now()).is_some();
    debug_note_read(Note::Held { deadline });
}

#[cfg(debug_assertions)]
enum Note<'a> {
    Event(&'a Event),
    Held { deadline: bool },
}

/// #2510: with `RUSE_DEBUG_INPUT_LOG` set, each event read appends ESC (the Esc key) or `.`, and a read that
/// leaves a partial held appends `p` (a deadline will resolve it) or `h` (none will).
#[cfg(debug_assertions)]
fn debug_note_read(note: Note<'_>) {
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
    let note: &[u8] = match note {
        Note::Held { deadline: true } => b"p",
        Note::Held { deadline: false } => b"h",
        Note::Event(Event::Key(k))
            if k.code == event::KeyCode::Esc && k.kind == event::KeyEventKind::Press =>
        {
            b"\x1b"
        }
        Note::Event(_) => b".",
    };
    let mut file = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A failed note only leaves the test waiting for it, under its hang guard.
    let _ = file.write_all(note);
}

/// Whether an event may be held decoded inside crossterm: set when a read returned one (the rest of that
/// read's bytes are decoded and kept for the next reads), cleared when a [`NOW`] poll finds none.
static MAYBE_HELD: AtomicBool = AtomicBool::new(false);

/// Whether input waits for the loop, without blocking and without reading it. A held partial is not input
/// waiting. A failed check counts as ready.
pub(crate) fn input_waiting() -> bool {
    if tty_has_input() {
        return true;
    }
    #[cfg(unix)]
    if ruse() {
        return crate::platform::terminal::reader::has_event();
    }
    ct_input_waiting()
}

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: the terminal-event choke point, never a zero timeout"
)]
fn ct_input_waiting() -> bool {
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

/// A failed check counts as input.
#[cfg(unix)]
fn tty_has_input() -> bool {
    let Some(fd) = crate::platform::terminal::tty::fd() else {
        return true;
    };
    let mut n: libc::c_int = 0;
    // SAFETY: `fd` is open for the process's life (`tty::fd`); `n` is a valid out-pointer.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rollback_switch_is_the_only_way_back_to_crossterm() {
        let want = if cfg!(unix) {
            InputSource::Ruse
        } else {
            InputSource::Crossterm
        };
        for v in [None, Some(""), Some("ruse"), Some("1"), Some("Crossterm")] {
            assert_eq!(choose(v).0, want, "{v:?}");
        }
        assert_eq!(choose(Some("crossterm")).0, InputSource::Crossterm);
    }
}
