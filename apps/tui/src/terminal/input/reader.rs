//! ruse's Unix tty reader (RFC-0030 R1, R4): the one thing that turns the terminal's bytes into events on Unix,
//! through the slice-1 [`Decoder`] (D-071). `terminal::events` stays the one entry (INV-WAKE, rung C) and
//! dispatches here unless `RUSE_INPUT=crossterm` (the rollback switch, C8).
//!
//! - **One wait.** One `poll(2)` (macOS: `select(2)`, as crossterm's `use-dev-tty` source, since macOS `poll`
//!   does not take every tty fd) on the tty ([`crate::terminal::tty::fd`], slice 0's private non-blocking
//!   open), the wake pipe and the signal pipe, with the caller's timeout. Level-triggered: what one wait does
//!   not take, the next reports.
//! - **Once per readiness.** One `read` of at most [`READ_MAX`] bytes: `EAGAIN` ends it, `EINTR` retries. A
//!   partial left held is the decoder's, never a blocked read (INV-WAKE).
//! - **The escape deadline is the session's timer (R3).** The reader records when the last read left a partial
//!   held ([`State::partial_since`], restarted on every such read, as nvim restarts its timer per read,
//!   `tui/input.c:897-904`) and when the deadline changed while it was held; the session reads the time left
//!   ([`escape_wake`], in `Session::poll_ms`) and at the timers step resolves it ([`expire_due`]). How long is
//!   [`super::deadline::wait`]'s rule; the session sets the profile's part before each wait ([`set_profile`]).
//! - **Hang-up.** `read` gives 0, `EIO` or `ENXIO`: [`io::ErrorKind::UnexpectedEof`], which ends the session
//!   through the normal exit path (reason `input_eof`), never a spin (D7).
//! - **Resize.** ruse's SIGWINCH handler writes the signal pipe (`signals::set_loop_pipes`); the reader returns
//!   `Resize` at the size `crossterm::terminal::size` reads. While mode 2048 is on, SIGWINCH is ignored and the
//!   in-band report (`CSI 48 ; … t`, P2) is the source, as nvim (`tui.c:822-830`).
//! - **Wakes.** The doorbell (`signals::ring_loop`) writes the wake pipe: the wait ends with no event.

use std::io;
use std::os::unix::io::RawFd;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::Event;

use super::deadline::{self, Modes, Profile};
use super::decode::{Decoder, Pending};

/// The most bytes one read takes.
pub(crate) const READ_MAX: usize = 4096;

/// What one call of [`next`] got.
#[derive(Debug)]
pub(crate) enum Got {
    /// A decoded event.
    Event(Event),
    /// A read left a partial held and decoded no event: the session arms its escape timer from it.
    Held,
    /// The doorbell rang (a scheduler wake, a fatal signal, an external SIGTSTP).
    Woke,
    /// The timeout passed.
    TimedOut,
}

/// The reader's state: one per process, the loop's thread its only user (the `Mutex` only makes the static
/// sound; it is never contended).
struct State {
    tty: RawFd,
    decoder: Decoder,
    /// The read ends of the wake and the signal pipes (their write ends are the doorbell's and
    /// `signals::on_winch`'s).
    wake: RawFd,
    winch: RawFd,
    profile: Profile,
    modes: Modes,
    /// The last read that left a partial held.
    partial_since: Option<Instant>,
    /// When the profile's deadline changed while a partial was held: the timer then runs from the later of
    /// this and the last byte (R3), so the held partial is resolved the new deadline after the change, never
    /// at once and never unbounded.
    changed_at: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Open the reader: its pipes, the doorbell and the SIGWINCH handler (once; a second call is a no-op). `Err`
/// when a pipe cannot be made or there is no terminal: the caller falls back to crossterm's reader.
pub(crate) fn open() -> io::Result<()> {
    let mut st = state();
    if st.is_some() {
        return Ok(());
    }
    let tty = crate::terminal::tty::fd()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no terminal"))?;
    let (wake_r, wake_w) = pipe()?;
    let (winch_r, winch_w) = match pipe() {
        Ok(p) => p,
        Err(e) => {
            close(wake_r);
            close(wake_w);
            return Err(e);
        }
    };
    *st = Some(State::new(tty, wake_r, winch_r));
    crate::signals::set_loop_pipes(wake_w, winch_w);
    Ok(())
}

/// The next event, or why the wait ended, waiting at most `timeout` (`None`: until something comes). A zero
/// timeout looks once and does not block. Decoded events already queued come first.
pub(crate) fn next(timeout: Option<Duration>) -> io::Result<Got> {
    match state().as_mut() {
        Some(st) => st.next(timeout),
        None => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "the tty reader is not open",
        )),
    }
}

impl State {
    fn new(tty: RawFd, wake: RawFd, winch: RawFd) -> State {
        State {
            tty,
            decoder: Decoder::new(),
            wake,
            winch,
            profile: Profile::default(),
            modes: Modes::default(),
            partial_since: None,
            changed_at: None,
        }
    }

    fn next(&mut self, timeout: Option<Duration>) -> io::Result<Got> {
        if let Some(ev) = self.decoder.pop() {
            return Ok(Got::Event(ev));
        }
        let end = timeout.map(|t| Instant::now() + t);
        loop {
            let left = end.map(|e| e.saturating_duration_since(Instant::now()));
            let [tty, wake, winch] = wait_ready([self.tty, self.wake, self.winch], left)?;
            if tty && self.read_once()? {
                if let Some(ev) = self.decoder.pop() {
                    return Ok(Got::Event(ev));
                }
                if self.decoder.pending() != Pending::None {
                    return Ok(Got::Held);
                }
            }
            if wake {
                drain(self.wake);
                return Ok(Got::Woke);
            }
            if winch {
                drain(self.winch);
                if !self.modes.inband_resize {
                    let (cols, rows) = crossterm::terminal::size()?;
                    return Ok(Got::Event(Event::Resize(cols, rows)));
                }
            }
            if left.is_some_and(|l| l.is_zero()) {
                return Ok(Got::TimedOut);
            }
        }
    }

    fn set_profile(&mut self, profile: Profile, now: Instant) {
        if self.profile != profile {
            self.profile = profile;
            self.decoder.set_reader(profile.reader());
            if self.decoder.pending() != Pending::None {
                self.changed_at = Some(now);
            }
        }
    }

    fn expire_due(&mut self, now: Instant) -> bool {
        if self.escape_wake(now) != Some(Duration::ZERO) {
            return false;
        }
        self.decoder.expire();
        self.partial_since = None;
        self.changed_at = None;
        true
    }

    /// One read of the tty, fed to the decoder: true when it got bytes. `EAGAIN` (nothing after all) is false;
    /// `EINTR` retries; EOF, `EIO` and `ENXIO` are the hang-up.
    fn read_once(&mut self) -> io::Result<bool> {
        let mut buf = [0u8; READ_MAX];
        loop {
            // SAFETY: `buf` is a writable buffer of the length given; `tty` is open for the process's life.
            let n = unsafe { libc::read(self.tty, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let n = usize::try_from(n).unwrap_or(0);
                self.decoder.feed(&buf[..n]);
                if self.decoder.pending() == Pending::None {
                    self.partial_since = None;
                } else {
                    self.partial_since = Some(Instant::now());
                }
                self.changed_at = None;
                return Ok(true);
            }
            if n == 0 {
                return Err(hang_up());
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EIO | libc::ENXIO) => return Err(hang_up()),
                _ if err.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                _ => return Err(err),
            }
        }
    }

    /// The time left before the held partial resolves, `None` without a deadline.
    fn escape_wake(&self, now: Instant) -> Option<Duration> {
        let wait = deadline::wait(
            self.profile,
            self.decoder.pending(),
            self.decoder.held(),
            self.modes,
        )?;
        let Some(since) = self.partial_since else {
            return Some(Duration::ZERO);
        };
        let start = self.changed_at.map_or(since, |c| c.max(since));
        Some((start + wait).saturating_duration_since(now))
    }
}

/// The hang-up error: the terminal's other side is gone (RFC-0030 R4).
fn hang_up() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "input_eof: the terminal hung up",
    )
}

/// Whether the decoder holds a partial (a debug build's input log, `terminal::events`).
#[cfg(debug_assertions)]
pub(crate) fn holds() -> bool {
    state()
        .as_ref()
        .is_some_and(|st| st.decoder.pending() != Pending::None)
}

/// Whether a decoded event waits to be read.
pub(crate) fn has_event() -> bool {
    state().as_ref().is_some_and(|st| st.decoder.has_event())
}

/// The reader that takes the next key and its profile's deadline (R3), set by the session before each wait.
/// A change while a partial is held restarts the timer from now (or from the last byte, if later).
pub(crate) fn set_profile(profile: Profile, now: Instant) {
    if let Some(st) = state().as_mut() {
        st.set_profile(profile, now);
    }
}

/// The modes the guard turned on (the pinned ledger's kitty encoding, 2004, 1002/1003, 1006, 2048).
pub(crate) fn set_modes(modes: Modes) {
    if let Some(st) = state().as_mut() {
        st.modes = modes;
    }
}

/// How long until the held partial's deadline (`Some(0)`: due), `None` when nothing waits for one.
pub(crate) fn escape_wake(now: Instant) -> Option<Duration> {
    state().as_ref().and_then(|st| st.escape_wake(now))
}

/// Resolve the held partial as keys when its deadline has passed (P5, R3); whether it did.
pub(crate) fn expire_due(now: Instant) -> bool {
    state().as_mut().is_some_and(|st| st.expire_due(now))
}

/// A pipe, both ends non-blocking and close-on-exec, as (read, write).
fn pipe() -> io::Result<(RawFd, RawFd)> {
    let mut fds = [-1; 2];
    // SAFETY: `fds` is a valid two-element out-array; fcntl only sets flags on the fds just created.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); // never leak into spawned children
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    Ok((fds[0], fds[1]))
}

fn close(fd: RawFd) {
    // SAFETY: closes an fd this module made and nothing else holds.
    unsafe {
        libc::close(fd);
    }
}

/// Read a pipe until it is empty (non-blocking).
fn drain(fd: RawFd) {
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is a writable buffer of the length given; `fd` is this module's non-blocking read end.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

/// Wait until one of `fds` is readable (or hung up), at most `timeout`: which ones. A signal ending the wait
/// (`EINTR`) reports none; the caller waits again for what is left.
#[cfg(not(target_vendor = "apple"))]
fn wait_ready(fds: [RawFd; 3], timeout: Option<Duration>) -> io::Result<[bool; 3]> {
    let mut pfds = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = timeout.map_or(-1, |t| {
        // Rounded up, so a wait never ends before its time (a deadline is never early).
        libc::c_int::try_from(t.as_micros().div_ceil(1000)).unwrap_or(libc::c_int::MAX)
    });
    // SAFETY: `pfds` is an array of three valid, initialised `pollfd`s; `poll` reads and writes only them.
    let n = unsafe { libc::poll(pfds.as_mut_ptr(), 3, ms) };
    if n < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::EINTR) {
            Ok([false; 3])
        } else {
            Err(err)
        };
    }
    let ready = libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
    Ok(pfds.map(|p| p.revents & ready != 0))
}

/// [`wait_ready`] with `select(2)`: macOS `poll(2)` does not work on every tty fd (crossterm's `use-dev-tty`
/// source and termina use `select` there too). The fds are the process's first few (fd 0 and two pipes made
/// at startup), far below `FD_SETSIZE`.
#[cfg(target_vendor = "apple")]
fn wait_ready(fds: [RawFd; 3], timeout: Option<Duration>) -> io::Result<[bool; 3]> {
    let fits = |fd: RawFd| usize::try_from(fd).is_ok_and(|fd| fd < libc::FD_SETSIZE);
    if !fds.iter().copied().all(fits) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a tty reader fd is past FD_SETSIZE",
        ));
    }
    // SAFETY: a zeroed `fd_set` is a valid empty set; FD_SET and FD_ISSET take fds below FD_SETSIZE (checked);
    // `select` reads and writes only the set and the timeval given.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        for fd in fds {
            libc::FD_SET(fd, &mut set);
        }
        let mut tv = timeout.map(|t| {
            // Rounded up to the microsecond: a wait never ends before its time.
            let us = t.as_nanos().div_ceil(1000);
            libc::timeval {
                tv_sec: libc::time_t::try_from(us / 1_000_000).unwrap_or(libc::time_t::MAX),
                tv_usec: libc::suseconds_t::try_from(us % 1_000_000).unwrap_or(0),
            }
        });
        let tvp = tv.as_mut().map_or(std::ptr::null_mut(), std::ptr::from_mut);
        let nfds = fds.iter().copied().max().unwrap_or(0) + 1;
        let n = libc::select(
            nfds,
            &mut set,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            tvp,
        );
        if n < 0 {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(libc::EINTR) {
                Ok([false; 3])
            } else {
                Err(err)
            };
        }
        Ok(fds.map(|fd| libc::FD_ISSET(fd, &set)))
    }
}

#[cfg(test)]
mod tests;
