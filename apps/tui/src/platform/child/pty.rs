//! A `:terminal` job's fork and exec on its PTY (RFC-0049 slice 1c): the one place a child is forked
//! without [`std::process::Command`]. The PTY itself (the master, the reader and writer threads) stays in
//! `crate::platform::pty`; only the fork and what the child runs before `execve` live here, with the spawn policy
//! they apply: every signal at its default action and none blocked (#1819), a new session with the PTY as
//! its controlling terminal (`login_tty`), and the `Terminal` class's environment (#1804, #1934).
//!
//! `forkpty` is not used: it opens its own PTY, and ruse sizes the PTY and makes the master close-on-exec
//! before the fork (`crate::platform::pty::open_pty`). `login_tty` does in the child what `forkpty`'s child does, on
//! Linux and macOS alike.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::unix::io::AsRawFd;
use std::ptr;

use super::ChildHandle;

/// Fork `argv` (`argv[0]` looked up on the child's `PATH`) with `slave` as its controlling terminal and
/// fds 0/1/2. Everything the child needs is built here, in the parent, before the fork: no allocation may
/// happen between fork and exec. The parent's `slave` is the caller's to close once this returns.
///
/// # Errors
/// An empty `argv`, an argument with a NUL, or a failed `fork`. A failed `execve` is the child's exit
/// status 127, as a shell reports it.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the `:terminal` fork and exec, the one fork outside std"
)]
pub(crate) fn spawn(argv: &[&str], slave: &File) -> io::Result<ChildHandle> {
    let c_args = argv
        .iter()
        .map(|a| CString::new(*a))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "argv has an interior NUL"))?;
    let Some(prog) = argv.first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty argv"));
    };
    let c_argv: Vec<*const libc::c_char> = c_args
        .iter()
        .map(|a| a.as_ptr())
        .chain(std::iter::once(ptr::null()))
        .collect();
    // The child's own TERM, COLORTERM and nested marker (#1804), and the paths `execvp` would try for
    // `argv[0]` on the child's PATH: `execve` takes an explicit environment but searches no PATH.
    let env = super::env::build(
        super::env::ChildClass::Terminal {
            pid: std::process::id(),
        },
        std::env::vars_os(),
    );
    let path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_os_str());
    let c_progs = crate::platform::pty::execve::exec_candidates(std::ffi::OsStr::new(prog), path);
    let c_env = crate::platform::pty::execve::envp(&env);
    let c_envp: Vec<*const libc::c_char> = c_env
        .iter()
        .map(|e| e.as_ptr())
        .chain(std::iter::once(ptr::null()))
        .collect();
    let empty_mask = super::signals::empty_sigset();
    let slave_fd = slave.as_raw_fd();
    // SAFETY: fork has no preconditions; the child below makes only async-signal-safe calls.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // CHILD: only async-signal-safe calls here. `login_tty` starts a session, makes the slave its
        // controlling terminal and moves it to fds 0/1/2 (dup2 clears close-on-exec there), as
        // `forkpty` does in its child; the master and the wake pipe are close-on-exec, so the exec'd
        // program holds neither. `c_args`/`c_argv` live at the same COW addresses as the parent.
        // SAFETY: c_argv and c_envp are NULL-terminated and point at valid CStrings, as do the c_progs;
        // on success execve never returns. `signals::reset` makes only async-signal-safe calls on a mask
        // built before the fork.
        unsafe {
            super::signals::reset(&empty_mask);
            if libc::login_tty(slave_fd) != 0 {
                libc::_exit(1); // as forkpty's child does
            }
            for c_prog in &c_progs {
                libc::execve(c_prog.as_ptr(), c_argv.as_ptr(), c_envp.as_ptr());
            }
            libc::_exit(127); // exec failed (e.g. no such shell)
        }
    }
    Ok(ChildHandle::forked(pid))
}
