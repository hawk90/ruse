//! The host terminal's fd: stdin when it is a terminal, else `/dev/tty`, the same device crossterm's
//! `tty_fd` picks for its event source. One choice for every reader of it: the input check
//! (`events::input_waiting`) and the guard's raw mode (`guard`), so the mode ruse sets is the mode of the
//! device crossterm reads.

/// The terminal's fd, open for the process's life: stdin when it is a terminal, else `/dev/tty`, opened once
/// and kept. `None` with no terminal at all.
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
