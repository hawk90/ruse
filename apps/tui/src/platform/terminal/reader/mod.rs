//! ruse's Unix tty reader (RFC-0030 R1, R4; D-071).

use std::io;
use std::os::unix::io::RawFd;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::Event;

use super::deadline::{self, Modes, Profile};
use super::decode::{Decoder, Pending};

pub(crate) const READ_MAX: usize = 4096;

#[derive(Debug)]
pub(crate) enum Got {
    Event(Event),
    Held,
    Woke,
    TimedOut,
}

/// The reader's state: one per process, the loop's thread its only user (the `Mutex` only makes the static
/// sound; it is never contended).
struct State {
    tty: RawFd,
    decoder: Decoder,
    wake: RawFd,
    winch: RawFd,
    profile: Profile,
    modes: Modes,
    partial_since: Option<Instant>,
    /// R3: the timer runs from the later of this and the last byte.
    changed_at: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn open() -> io::Result<()> {
    let mut st = state();
    if st.is_some() {
        return Ok(());
    }
    let tty = crate::platform::terminal::tty::fd()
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
    crate::platform::signals::set_loop_pipes(wake_w, winch_w);
    Ok(())
}

/// A zero timeout looks once and never blocks (`breakcheck::poll` relies on it).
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

    fn read_once(&mut self) -> io::Result<bool> {
        let mut buf = [0u8; READ_MAX];
        loop {
            // SAFETY: `buf` is a writable buffer of the length given; `tty` is open for the process's life.
            let n = unsafe { libc::read(self.tty, buf.as_mut_ptr().cast(), buf.len()) };
            let err = (n < 0).then(io::Error::last_os_error);
            match classify(n, err.as_ref().and_then(io::Error::raw_os_error)) {
                Read::Bytes(n) => {
                    self.decoder.feed(&buf[..n]);
                    if self.decoder.pending() == Pending::None {
                        self.partial_since = None;
                    } else {
                        self.partial_since = Some(Instant::now());
                    }
                    self.changed_at = None;
                    return Ok(true);
                }
                Read::Retry => {}
                Read::Nothing => return Ok(false),
                Read::HangUp => return Err(hang_up()),
                Read::Failed => return Err(err.unwrap_or_else(io::Error::last_os_error)),
            }
        }
    }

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

#[derive(Debug, PartialEq, Eq)]
enum Read {
    Bytes(usize),
    Retry,
    Nothing,
    /// RFC-0030 R4: EOF (macOS), `EIO` (Linux) or `ENXIO`: the other side is gone.
    HangUp,
    Failed,
}

fn classify(n: isize, errno: Option<i32>) -> Read {
    if n > 0 {
        return Read::Bytes(usize::try_from(n).unwrap_or(0));
    }
    if n == 0 {
        return Read::HangUp;
    }
    match errno {
        Some(libc::EINTR) => Read::Retry,
        Some(libc::EIO | libc::ENXIO) => Read::HangUp,
        Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => Read::Nothing,
        _ => Read::Failed,
    }
}

fn hang_up() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "input_eof: the terminal hung up",
    )
}

#[cfg(debug_assertions)]
pub(crate) fn holds() -> bool {
    state()
        .as_ref()
        .is_some_and(|st| st.decoder.pending() != Pending::None)
}

pub(crate) fn has_event() -> bool {
    state().as_ref().is_some_and(|st| st.decoder.has_event())
}

pub(crate) fn set_profile(profile: Profile, now: Instant) {
    if let Some(st) = state().as_mut() {
        st.set_profile(profile, now);
    }
}

pub(crate) fn set_modes(modes: Modes) {
    if let Some(st) = state().as_mut() {
        st.modes = modes;
    }
}

pub(crate) fn escape_wake(now: Instant) -> Option<Duration> {
    state().as_ref().and_then(|st| st.escape_wake(now))
}

pub(crate) fn expire_due(now: Instant) -> bool {
    state().as_mut().is_some_and(|st| st.expire_due(now))
}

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

fn drain(fd: RawFd) {
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is a writable buffer of the length given; `fd` is this module's non-blocking read end.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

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
