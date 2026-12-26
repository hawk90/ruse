//! The host terminal's fd: stdin when it is a terminal, else `/dev/tty`, the same device crossterm's
//! `tty_fd` picks for its event source. One choice for every reader of it: the input check
//! (`events::input_waiting`), the startup probe (`capabilities`) and the guard's raw mode (`guard`), so the
//! mode ruse sets is the mode of the device crossterm reads.
//!
//! **A private, non-blocking open (RFC-0030 slice 0, #2525, INV-WAKE).** Before raw mode the guard calls
//! [`open_private`] once: it opens the terminal device again, `O_NONBLOCK`, and puts that open on fd 0, as
//! libuv's `uv_tty_init` does. crossterm keeps reading fd 0, but its inner read then returns `EAGAIN`
//! (which its `read_complete` takes as "nothing more") instead of blocking on the byte that would complete a
//! partial escape sequence, so it goes back to its `poll` and the loop serves a wake or a resize. The
//! shell's open of the terminal, which fd 1 and 2 and the parent shell share, is never modified: nothing has
//! to be restored on any exit, SIGKILL included (INV-TERM-RESTORE), and a frame written to fd 1 never meets
//! `EAGAIN`. `fcntl(0, F_SETFL, O_NONBLOCK)` (nvim's way on Unix) would set the flag on that shared open.
//! `RUSE_TTY_REOPEN=0` turns the reopen off (read once): fd 0 stays the shell's open, blocking, as before.

/// The terminal's fd, open for the process's life: stdin when it is a terminal, else `/dev/tty`, opened once
/// and kept. `None` with no terminal at all. After [`open_private`] fd 0 is the editor's own open of the
/// same device.
#[cfg(unix)]
pub(crate) fn fd() -> Option<std::os::unix::io::RawFd> {
    use std::os::unix::io::AsRawFd;
    static DEV_TTY: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    // SAFETY: `isatty` takes any fd number.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
        return Some(libc::STDIN_FILENO);
    }
    DEV_TTY
        .get_or_init(|| std::fs::File::open("/dev/tty").ok())
        .as_ref()
        .map(AsRawFd::as_raw_fd)
}

/// Whether stdin is a terminal: `isatty` only, nothing read. The one sanctioned use of `std::io::stdin` in
/// the editor besides `ruse agent`'s stdio (`clippy.toml`, INV-WAKE): the terminal's input is read only
/// through [`fd`] (#2525, #2633).
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WAKE: asks isatty of stdin and reads nothing; the terminal is read only through tty::fd()"
)]
pub(crate) fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// The run-time off switch of [`open_private`]: `RUSE_TTY_REOPEN=0` (RFC-0030 § Rollback).
const OFF_SWITCH: &str = "RUSE_TTY_REOPEN";

/// Put a private, non-blocking open of the terminal on fd 0 (RFC-0030 R0), once, before raw mode. Only when
/// fd 0 is a terminal whose name resolves and is a pty slave or a plain terminal, not a pty master
/// ([`is_slave`]), and `RUSE_TTY_REOPEN` is not `0`. Any failure leaves fd 0 as it is, the shell's open,
/// blocking as before #2525's fix, and logs `degrade terminal tty_reopen <why>` once.
#[cfg(unix)]
pub(crate) fn open_private() {
    let switch = std::env::var_os(OFF_SWITCH);
    if let Err(why) = reopen(libc::STDIN_FILENO, switch.as_deref()) {
        crate::observe::log::degrade("terminal", "tty_reopen", why);
    }
}

/// [`open_private`] on `fd`, with the switch's value as read: `Err` with a fixed word for why `fd` was left
/// as it is.
#[cfg(unix)]
fn reopen(fd: libc::c_int, switch: Option<&std::ffi::OsStr>) -> Result<(), &'static str> {
    if switch.is_some_and(|v| v == "0") {
        return Err("off");
    }
    // SAFETY: `isatty` takes any fd number.
    if unsafe { libc::isatty(fd) } != 1 {
        return Err("not_tty");
    }
    if !is_slave(fd) {
        return Err("pty_master");
    }
    let path = tty_name(fd).ok_or("ttyname")?;
    reopen_path(fd, &path)
}

/// Open `path` read-write, `O_NOCTTY | O_NONBLOCK | O_CLOEXEC`, check that it is `fd`'s device (`st_rdev`:
/// the name may name another device by now), and put it on `fd` (`dup2`, which closes `fd`'s old open
/// here only: the other fds that share that open keep it, unchanged). On any failure `fd` is untouched.
#[cfg(unix)]
fn reopen_path(fd: libc::c_int, path: &std::ffi::CStr) -> Result<(), &'static str> {
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `path` is a valid NUL-terminated string; `open` returns a fresh fd or -1.
    let new = unsafe { libc::open(path.as_ptr(), flags) };
    if new < 0 {
        return Err("open");
    }
    let done = match (rdev(new), rdev(fd)) {
        (Some(got), Some(want)) if got == want => {
            // SAFETY: both fds are open; `dup2` replaces `fd` with a duplicate of `new` atomically.
            if unsafe { libc::dup2(new, fd) } < 0 {
                Err("dup2")
            } else {
                Ok(())
            }
        }
        _ => Err("rdev"),
    };
    // SAFETY: `new` is this function's own fd, closed once; `fd` (when the dup2 succeeded) holds its open.
    unsafe {
        libc::close(new);
    }
    done
}

/// The device number `fd` names (`fstat`'s `st_rdev`), `None` when `fstat` fails.
#[cfg(unix)]
fn rdev(fd: libc::c_int) -> Option<libc::dev_t> {
    // SAFETY: a zeroed `stat` is a valid out-struct; `fstat` takes any fd number.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        (libc::fstat(fd, &mut st) == 0).then_some(st.st_rdev)
    }
}

/// The terminal's path (`ttyname_r`), `None` when it does not resolve.
#[cfg(unix)]
fn tty_name(fd: libc::c_int) -> Option<std::ffi::CString> {
    let mut buf = [0 as libc::c_char; 256];
    // SAFETY: `buf` is a writable buffer of the length given; `ttyname_r` NUL-terminates on success.
    if unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) } != 0 {
        return None;
    }
    // SAFETY: on success `buf` holds a NUL-terminated string.
    Some(unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_owned())
}

/// Whether `fd` is not a pty master, libuv's `uv__tty_is_slave` (`src/unix/tty.c`): reopening a master by
/// its name opens the slave (BSD) or a new pair (Linux), so only a slave, or a terminal that is no pty, is
/// reopened. Linux and FreeBSD: `TIOCGPTN` answers only on a master; macOS: `TIOCPTYGNAME` likewise;
/// elsewhere `ptsname` names a slave only for a master.
#[cfg(unix)]
fn is_slave(fd: libc::c_int) -> bool {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let mut n: libc::c_uint = 0;
        // SAFETY: `n` is a valid out-pointer for `TIOCGPTN`'s `unsigned int`.
        unsafe { libc::ioctl(fd, libc::TIOCGPTN as _, &mut n) != 0 }
    }
    #[cfg(target_vendor = "apple")]
    {
        let mut name = [0 as libc::c_char; 128];
        // SAFETY: `name` is the 128-byte buffer `TIOCPTYGNAME` writes (its `_IOC` length).
        unsafe { libc::ioctl(fd, libc::TIOCPTYGNAME.into(), name.as_mut_ptr()) != 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_vendor = "apple")))]
    {
        // SAFETY: `ptsname` takes any fd number; only its null-ness is read.
        unsafe { libc::ptsname(fd).is_null() }
    }
}

/// The canary of the `std::io::stdin` ban (`clippy.toml`, RFC-0049 R3): it names the banned path under an
/// `#[expect]`, so the build fails once the path stops resolving and the ban would silently stop.
mod canary {
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-WAKE: canary for `std::io::stdin`"
    )]
    const _: () = {
        let _ = std::io::stdin;
    };
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    /// A fresh pty, as (master, slave).
    fn pty() -> (OwnedFd, OwnedFd) {
        let (mut m, mut s) = (-1, -1);
        // SAFETY: both out-pointers are valid; name, termios and winsize may be NULL.
        let rc = unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: openpty returned two fresh fds that nothing else owns.
        unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) }
    }

    fn nonblocking(fd: libc::c_int) -> bool {
        // SAFETY: `fcntl(F_GETFL)` takes any fd number.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0, "F_GETFL");
        flags & libc::O_NONBLOCK != 0
    }

    /// A duplicate of `fd`: a second fd on the same open, as the shell's fd 1 shares fd 0's.
    fn dup(fd: &OwnedFd) -> OwnedFd {
        fd.try_clone().expect("dup")
    }

    #[test]
    fn the_reopen_is_private_and_non_blocking() {
        let (_m, slave) = pty();
        let shared = dup(&slave);
        assert_eq!(reopen(slave.as_raw_fd(), None), Ok(()));
        assert!(nonblocking(slave.as_raw_fd()), "the reopened fd");
        assert!(!nonblocking(shared.as_raw_fd()), "the shell's open, shared");
        assert_eq!(
            rdev(slave.as_raw_fd()),
            rdev(shared.as_raw_fd()),
            "one device"
        );
    }

    #[test]
    fn a_name_that_names_another_device_is_refused() {
        let (_m, slave) = pty();
        let (_m2, other) = pty();
        let other_name = tty_name(other.as_raw_fd()).expect("ttyname");
        let shared = dup(&slave);
        assert_eq!(reopen_path(slave.as_raw_fd(), &other_name), Err("rdev"));
        assert_eq!(
            rdev(slave.as_raw_fd()),
            rdev(shared.as_raw_fd()),
            "fd still names its own device"
        );
        assert!(!nonblocking(slave.as_raw_fd()), "fd left as it was");
        // The same refusal for a name that is no terminal at all.
        assert_eq!(reopen_path(slave.as_raw_fd(), c"/dev/null"), Err("rdev"));
        assert!(!nonblocking(slave.as_raw_fd()), "fd left as it was");
    }

    #[test]
    fn the_off_switch_leaves_fd_as_it_is() {
        let (_m, slave) = pty();
        assert_eq!(
            reopen(slave.as_raw_fd(), Some(std::ffi::OsStr::new("0"))),
            Err("off")
        );
        assert!(!nonblocking(slave.as_raw_fd()), "fd left blocking");
        // Any other value reopens.
        assert_eq!(
            reopen(slave.as_raw_fd(), Some(std::ffi::OsStr::new("1"))),
            Ok(())
        );
        assert!(nonblocking(slave.as_raw_fd()));
    }

    #[test]
    fn a_pty_master_or_a_non_terminal_is_left_as_it_is() {
        let (master, _s) = pty();
        assert_eq!(reopen(master.as_raw_fd(), None), Err("pty_master"));
        assert!(!nonblocking(master.as_raw_fd()));
        let null = std::fs::File::open("/dev/null").expect("/dev/null");
        assert_eq!(reopen(null.as_raw_fd(), None), Err("not_tty"));
    }
}
