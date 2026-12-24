//! The terminal's input events: the one place the editor asks for them (INV-WAKE, RFC-0049 slice 3, #2288).
//! `clippy.toml` bans `crossterm::event::{poll, read}` everywhere else.
//!
//! **Two sources, one chosen at [`open`] (RFC-0030 R1).** On Unix the default is ruse's own reader
//! (`terminal::input::reader`, D-071): one level-triggered `poll(2)`/`select(2)` on the tty, the wake pipe and the
//! signal pipe, one read per readiness, decoded by the vendored decoder, the escape deadline a session timer
//! ([`set_profile`], [`escape_wake`], [`expire_due`]). `RUSE_INPUT=crossterm` (read once) is the rollback switch,
//! never a mode (C8; removed in v0.2.19, RFC-0030 slice 4): crossterm's reader, as before, with no escape
//! deadline (the keys are inert) and the self-sent SIGWINCH as the doorbell. Off Unix, and if the reader cannot
//! open (logged `degrade terminal input_reader`), crossterm's.
//!
//! **crossterm's source is level-triggered too.** ruse builds crossterm with `use-dev-tty`: its event source
//! waits in `poll(2)` (macOS: `select(2)`, through `filedescriptor`) on the tty and on the pipe its `SIGWINCH`
//! handler writes, and asks again on every wait. Its default (mio) source was edge-triggered and lost the
//! tty's readiness behind a SIGWINCH (#2288).
//!
//! **No zero timeout to crossterm.** Its source looks at the tty only while time is left (`while leftover !=
//! 0`), so a zero-timeout `event::poll` would never see input, nor the events it already decoded and holds. A
//! check that must not block asks it with [`NOW`] instead. ruse's reader takes a zero timeout as "look once".

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crossterm::event::{self, Event};

/// The input source the loop reads (RFC-0030 R1), decided once at [`open`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InputSource {
    /// ruse's own Unix reader and decoder: the default on Unix.
    Ruse,
    /// crossterm's reader: off Unix, under `RUSE_INPUT=crossterm`, or when ruse's could not open.
    Crossterm,
}

/// The source [`open`] chose, and why (for `:checkhealth`).
static SOURCE: OnceLock<(InputSource, &'static str)> = OnceLock::new();

/// The rollback switch (C8): `RUSE_INPUT=crossterm` brings back crossterm's reader for one session.
const SWITCH: &str = "RUSE_INPUT";

/// The source the loop reads, and why: `None` before [`open`].
pub(crate) fn input_source() -> Option<(InputSource, &'static str)> {
    SOURCE.get().copied()
}

/// Whether ruse's own reader serves the loop. Before [`open`], crossterm's path is taken.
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
/// empty answer clears its mark). An idle loop blocks and runs none. crossterm's path only.
pub(crate) const NOW: Duration = Duration::from_micros(50);

/// Open the loop's input source, so the doorbell (a scheduler wake, a fatal signal) ends its wait before any
/// of them can ring (`event_loop::run`, #857). Reads nothing. On Unix, ruse's reader unless `RUSE_INPUT` is
/// `crossterm`; crossterm's event source (and its `SIGWINCH` handler) otherwise.
pub(crate) fn open() {
    let chosen = choose(std::env::var(SWITCH).ok().as_deref());
    let chosen = match chosen {
        #[cfg(unix)]
        (InputSource::Ruse, why) => match crate::terminal::input::reader::open() {
            Ok(()) => (InputSource::Ruse, why),
            Err(e) => {
                crate::log::degrade("terminal", "input_reader", &e.to_string());
                (InputSource::Crossterm, "ruse's reader could not open")
            }
        },
        other => other,
    };
    let (source, _) = *SOURCE.get_or_init(|| chosen);
    if source == InputSource::Crossterm {
        ct_open();
    }
}

/// The source `RUSE_INPUT`'s value asks for, and why.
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

/// Create crossterm's event source, so its `SIGWINCH` handler exists before the scheduler or a fatal-signal
/// handler signals it (#857). Reads nothing.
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

/// The next event, waiting for it, for a reader with no session timer (the recovery prompt). `Ok(None)` when
/// the doorbell rang for a fatal signal ([`crate::signals::pending`]): the caller ends. Under ruse's reader the
/// held partial's deadline is run here ([`crate::terminal::input::deadline::Profile::default`]: nvim's 50 ms).
pub(crate) fn read() -> io::Result<Option<Event>> {
    #[cfg(unix)]
    if ruse() {
        use crate::terminal::input::reader::{self, Got};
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
                Got::Woke if crate::signals::pending().is_some() => return Ok(None),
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

/// The next event, waiting at most `timeout` (`None`: until one comes). A zero timeout does not block.
/// `Ok(None)` when the wait ended with no event: it timed out, the doorbell rang (a scheduler wake, a signal),
/// or (ruse's reader) a read left a partial held, for which the session arms its escape timer.
pub(crate) fn next(timeout: Option<Duration>) -> io::Result<Option<Event>> {
    #[cfg(unix)]
    if ruse() {
        use crate::terminal::input::reader::{self, Got};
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

/// The reader that takes the next key and its profile's escape deadline (RFC-0030 R3), told by the session
/// before each wait. Inert under crossterm's reader, which has no deadline.
#[cfg(unix)]
pub(crate) fn set_profile(profile: crate::terminal::input::deadline::Profile) {
    if ruse() {
        crate::terminal::input::reader::set_profile(profile, std::time::Instant::now());
    }
}

/// The input modes the guard turned on, for the deadline's floors and SIGWINCH under mode 2048.
#[cfg(unix)]
pub(crate) fn set_modes(modes: crate::terminal::input::deadline::Modes) {
    crate::terminal::input::reader::set_modes(modes);
}

/// How long until a held partial escape sequence is due to resolve (the session's escape timer, R3): `None`
/// when nothing waits for a deadline, and always under crossterm's reader.
pub(crate) fn escape_wake() -> Option<Duration> {
    #[cfg(unix)]
    if ruse() {
        return crate::terminal::input::reader::escape_wake(std::time::Instant::now());
    }
    None
}

/// Resolve a held partial whose deadline passed (the timers step of the pass, R3): its keys are then read like
/// any other. Whether one was resolved.
pub(crate) fn expire_due() -> bool {
    #[cfg(unix)]
    if ruse() {
        return crate::terminal::input::reader::expire_due(std::time::Instant::now());
    }
    false
}

/// [`debug_note_read`] for an event of ruse's reader, and for the partial its read left held behind it (`x
/// ESC` in one read: the `x`, then the held `ESC`).
#[cfg(all(unix, debug_assertions))]
fn debug_note_event(ev: &Event) {
    debug_note_read(Note::Event(ev));
    if crate::terminal::input::reader::holds() {
        debug_note_held();
    }
}

/// [`debug_note_read`] for a read that left a partial held.
#[cfg(all(unix, debug_assertions))]
fn debug_note_held() {
    let deadline = crate::terminal::input::reader::escape_wake(std::time::Instant::now()).is_some();
    debug_note_read(Note::Held { deadline });
}

/// What one read gave, for [`debug_note_read`].
#[cfg(debug_assertions)]
enum Note<'a> {
    Event(&'a Event),
    /// A read left a partial held (ruse's reader); `deadline` says whether a deadline will resolve it.
    Held {
        deadline: bool,
    },
}

/// A debug build's record of the events the loop read, for an end-to-end test that must know the editor
/// has read what it wrote before it writes more (#2510): when `RUSE_DEBUG_INPUT_LOG` names a file, each
/// event read appends one byte to it, ESC for the Esc key, `.` for any other event; and, under ruse's
/// reader, a read that left a partial escape sequence held appends `p` when a deadline will resolve it and
/// `h` when none will (the Emacs editing keymap's nil: it waits for its next byte; RFC-0030 Side effects). A
/// lone ESC decodes as the Esc key once its deadline passed with nothing after it, so a harness that writes
/// an ESC and then waits for the next ESC byte here (or an `h`) knows the editor took the ESC alone, and one
/// that waits for the next `p` knows the editor holds a partial. Linux's PTY can hand a master write to the
/// slave after `write` returned (its flip buffer), so the slave's queue alone cannot show either. Not
/// compiled into a release build.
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

/// Whether input waits for the loop, without blocking and without reading it: unread bytes on the tty
/// ([`tty_has_input`], one `ioctl`), else an event already decoded: ruse's decoder's queue, or, only after a
/// crossterm read returned an event, one crossterm holds (a [`NOW`] poll; one that finds none clears the
/// mark, so a session that is not typing never pays the wait). A partial escape sequence held is not input
/// waiting: it is a key only once its deadline passes. The paint hold for typeahead (#2184) and the ingest's
/// input check (rule 1 of RFC-0038's #2237 amendment, every `sched::INPUT_CHECK`) ask it. Asking loses,
/// reorders and duplicates nothing. A failed check counts as ready, so the caller meets the error at its read.
pub(crate) fn input_waiting() -> bool {
    if tty_has_input() {
        return true;
    }
    #[cfg(unix)]
    if ruse() {
        return crate::terminal::input::reader::has_event();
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

/// Whether the tty holds bytes not read yet: `FIONREAD` on the fd both readers read (stdin when it is a
/// terminal, else `/dev/tty`, as crossterm's `tty_fd` picks), a level check that asks no reader anything. A
/// failed check counts as input.
#[cfg(unix)]
fn tty_has_input() -> bool {
    let Some(fd) = crate::terminal::tty::fd() else {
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

    /// RFC-0030 C8: ruse's reader by default on Unix; `RUSE_INPUT=crossterm` and only that brings crossterm's
    /// back (a rollback switch, not a mode: no other value picks anything).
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
