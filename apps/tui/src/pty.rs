//! Unix pseudo-terminal (F-011 slice 1). `UnixPty::spawn` forks a program attached to a PTY and streams its
//! output over a bounded `mpsc` channel from a dedicated reader thread — the async seam that lets the editor
//! render shell output without blocking on a keypress. The bound is the backpressure (#770): when the editor
//! falls behind, the reader stops reading, the PTY fills, and the child blocks in `write`. The reader and
//! the writer are the terminal's two scheduler lanes (`crate::sched`, RFC-0038): each gets a [`Pump`], the
//! reader wakes the event loop after it queues output, and both stop when the lane's token is tripped (the
//! terminal's buffer was wiped) or `Drop` wakes them. Unix-only (via
//! the `libc` we already depend on, like the F-010 capability probe); Windows ConPTY is a later slice behind
//! the same [`Pty`] boundary (`DEP-PTY`).
//!
//! `unsafe` is confined to this module. The parent opens the master and the slave close-on-exec before the
//! fork ([`open_pty`], #2007), so no other child ever inherits either; the child only makes the slave its
//! controlling terminal on fds 0/1/2 (`login_tty`, as `forkpty` does) and calls `execve`; the argv,
//! environment and program-path `CString`s ([`execve`], #1804) are built in the PARENT before the fork so
//! that nothing between fork and exec allocates (async-signal-safety: the editor may already be
//! multi-threaded).

#![cfg(unix)]

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::ptr;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::sched::Pump;
use crate::term_grid::KeyModes;

pub mod execve;

/// Encode a key event as the bytes xterm sends on the child's stdin (F-011): printable chars (UTF-8),
/// Enter/Tab/Backspace/Esc, `Ctrl-<key>` control codes, `Alt` as an ESC prefix (xterm `metaSendsEscape`),
/// and the cursor/editing/function keys as their CSI / SS3 sequences, with the xterm modifier parameter
/// (`CSI 1;<mod> A`, `CSI 5;<mod> ~`) when Shift/Alt/Ctrl is held (#784). The child's key modes (#1743):
/// DECCKM sends the unmodified cursor keys and Home/End as `SS3 A`; modifyOtherKeys sends a chord as
/// `CSI 27;<mod>;<code>~`: at level 1 only one with no distinct legacy form, at level 2 every modified
/// char, Enter, Tab, Backspace and Esc. `None` for keys with no terminal encoding.
pub fn encode_key(key: KeyEvent, modes: KeyModes) -> Option<Vec<u8>> {
    let mods = key.modifiers;
    let shift = mods.contains(KeyModifiers::SHIFT);
    let alt = mods.contains(KeyModifiers::ALT);
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    // xterm's modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4); 1 means "no modifier".
    let param = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    // `<intro><final>` unmodified (`CSI A`, `SS3 P`), `CSI 1;<mod><final>` modified.
    let letter = |intro: &[u8], fin: u8| {
        if param == 1 {
            [intro, &[fin]].concat()
        } else {
            format!("\x1b[1;{param}{}", fin as char).into_bytes()
        }
    };
    // DECCKM: the cursor keys and Home/End are `SS3 <final>` unmodified; modified, `CSI 1;<mod>` still.
    let cursor: &[u8] = if modes.app_cursor { b"\x1bO" } else { b"\x1b[" };
    // `CSI <n>~` unmodified, `CSI <n>;<mod>~` modified.
    let tilde = |n: u8| {
        if param == 1 {
            format!("\x1b[{n}~").into_bytes()
        } else {
            format!("\x1b[{n};{param}~").into_bytes()
        }
    };
    // modifyOtherKeys: `CSI 27;<mod>;<code>~`.
    let other = |code: u32| Some(format!("\x1b[27;{param};{code}~").into_bytes());
    let level = modes.modify_other;
    // The keys below whose Alt form is the plain form behind an ESC; Shift is already in a char's case.
    let base = match key.code {
        // xterm sends the shifted keysym: `C-S-a` is code 65.
        KeyCode::Char(c) if modify_other_char(level, c, shift, alt, ctrl) => {
            return other(u32::from(if shift { c.to_ascii_uppercase() } else { c }));
        }
        // A chord with no control byte (`C-1`, `C-.`) sends the plain char, as xterm does by default.
        KeyCode::Char(c) if ctrl => ctrl_byte(c).map_or_else(|| utf8(c), |b| vec![b]),
        KeyCode::Char(c) => utf8(c),
        // xterm modifies Enter and Tab (not Shift-Tab, `CSI Z` below) at level 1 too, Backspace and Esc
        // only at level 2.
        KeyCode::Enter if level >= 1 && param > 1 => return other(13),
        KeyCode::Tab if level >= 1 && (alt || ctrl) => return other(9),
        KeyCode::Backspace if level >= 2 && param > 1 => return other(127),
        KeyCode::Esc if level >= 2 && param > 1 => return other(27),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Tab if shift => return Some(b"\x1b[Z".to_vec()),
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Esc => vec![0x1b],
        KeyCode::BackTab => return Some(b"\x1b[Z".to_vec()),
        KeyCode::Up => return Some(letter(cursor, b'A')),
        KeyCode::Down => return Some(letter(cursor, b'B')),
        KeyCode::Right => return Some(letter(cursor, b'C')),
        KeyCode::Left => return Some(letter(cursor, b'D')),
        KeyCode::Home => return Some(letter(cursor, b'H')),
        KeyCode::End => return Some(letter(cursor, b'F')),
        KeyCode::F(n @ 1..=4) => return Some(letter(b"\x1bO", b'P' + (n - 1))),
        KeyCode::Insert => return Some(tilde(2)),
        KeyCode::Delete => return Some(tilde(3)),
        KeyCode::PageUp => return Some(tilde(5)),
        KeyCode::PageDown => return Some(tilde(6)),
        KeyCode::F(n @ 5..=12) => {
            return Some(tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]))
        }
        _ => return None,
    };
    Some(if alt {
        [&[0x1b], &base[..]].concat()
    } else {
        base
    })
}

/// Whether modifyOtherKeys at `level` sends char `c` with these modifiers as `CSI 27;<mod>;<code>~`.
/// Shift alone is already in the char. Level 2 takes every other chord; level 1 (xterm's "except keys
/// with well-known behavior") only a Ctrl chord the legacy form cannot tell apart: one with no control
/// byte (`C-1`), or one that also holds Shift or Alt (`C-S-a`, `C-M-a`). Alt alone keeps the ESC prefix.
fn modify_other_char(level: u8, c: char, shift: bool, alt: bool, ctrl: bool) -> bool {
    match level {
        0 => false,
        _ if !alt && !ctrl => false,
        1 => ctrl && (ctrl_byte(c).is_none() || shift || alt),
        _ => true,
    }
}

fn utf8(c: char) -> Vec<u8> {
    let mut b = [0u8; 4];
    c.encode_utf8(&mut b).as_bytes().to_vec()
}

/// The C0 byte xterm sends for `Ctrl-<c>`, also in the `Ctrl-2`..`Ctrl-8` form crossterm decodes from a
/// legacy terminal (#603); `None` for a char with no control byte.
fn ctrl_byte(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        lc @ 'a'..='z' => lc as u8 - b'a' + 1, // C-a = 0x01 … C-z = 0x1a
        ' ' | '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// The platform PTY boundary (`DEP-PTY` exit strategy). Slice 1 ships only [`UnixPty`]; a future ConPTY impl
/// slots in behind this trait without touching the session.
pub trait Pty {
    /// Queue raw bytes for the child's stdin (keys, pastes, grid replies) without blocking (#1805): all of
    /// them or none. [`io::ErrorKind::WouldBlock`] when the outgoing queue is full because the child is
    /// not reading, so the caller decides what a dropped write means; [`io::ErrorKind::BrokenPipe`] once
    /// the child can no longer be written to.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Tell the child its window is now `rows × cols` (so it reflows / re-renders). F-011 slice 2.
    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()>;
}

/// Output chunks (each at most [`READ_CHUNK`] bytes) the channel holds before the reader blocks (#770): a
/// flooding child can queue at most 256 KiB here ahead of the editor, plus the kernel's own PTY buffer.
pub const CHANNEL_CHUNKS: usize = 64;
/// The reader's read size, and so the largest chunk on the channel.
pub const READ_CHUNK: usize = 4096;
/// How often a reader blocked on a full channel re-checks whether `Drop` asked it to stop.
const FULL_RETRY: Duration = Duration::from_millis(10);
/// The outgoing queue's bound (#1805): bytes queued for a child that has not read them yet, past the
/// kernel's own tty buffer. A write that would take the queue past it is refused, unless the queue is
/// empty, so one paste of any size still goes through.
pub const WRITE_QUEUE: usize = 64 * 1024;
/// The writer's largest single `write`.
const WRITE_CHUNK: usize = 4096;

/// The outgoing side shared by [`UnixPty::write`] and the writer thread (#1805).
#[derive(Default)]
struct Outgoing {
    queue: Mutex<OutQueue>,
    /// Signalled when bytes are queued or `Drop` closes the queue.
    ready: Condvar,
}

#[derive(Default)]
struct OutQueue {
    bytes: VecDeque<u8>,
    /// Set by `Drop`: the writer exits.
    closed: bool,
    /// Set by the writer when the master fails (the child is gone): writes are refused from then on.
    broken: bool,
}

impl Outgoing {
    fn lock(&self) -> std::sync::MutexGuard<'_, OutQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How a closed terminal's child is ended (#771, #1788): `SIGHUP` (after the master closes, as when a
/// terminal emulator window closes), then `SIGTERM` after 2 s, then `SIGKILL` after 2 s more; given up on
/// 2 s after that. This is nvim's `proc_stop` / `children_kill_cb` schedule for a PTY job
/// (`KILL_TIMEOUT_MS`), so a child that handles SIGTERM but not SIGHUP (a server saving its state) gets to
/// clean up.
const HANGUP: &crate::child::reap::Escalation = &[
    crate::child::reap::Step {
        signal: libc::SIGHUP,
        grace: Duration::from_secs(2),
    },
    crate::child::reap::Step {
        signal: libc::SIGTERM,
        grace: Duration::from_secs(2),
    },
    crate::child::reap::Step {
        signal: libc::SIGKILL,
        grace: crate::child::reap::KILL_GRACE,
    },
];

/// A shell running on a Unix PTY. Owns the master fd (as a [`File`]), the reader thread, and the write end
/// of the reader's wake pipe; `Drop` stops the reader, closes the master, hangs up the child, and hands it
/// to the reaper thread, which kills it if it must and reaps it, so a child that ignores SIGHUP cannot
/// freeze the editor (#771, #1775).
pub struct UnixPty {
    /// `None` only inside `Drop`, which closes it before hanging up the child.
    master: Option<File>,
    child_pid: libc::pid_t,
    reader: Option<JoinHandle<()>>,
    /// The writer thread, which drains [`Self::out`] into the master as it becomes writable (#1805).
    writer: Option<JoinHandle<()>>,
    out: Arc<Outgoing>,
    /// Closing this wakes the reader's and the writer's `poll` (POLLHUP on the read end), so both exit
    /// even while a process that outlives the child still holds the slave open and no EOF ever comes.
    wake: Option<File>,
}

impl UnixPty {
    /// The child's pid.
    pub fn pid(&self) -> u32 {
        self.child_pid.unsigned_abs()
    }

    /// The child's exit status as nvim reports it (#1818): its exit code, or 128 plus the signal that
    /// killed it. `None` while it runs. Like [`UnixPty::has_exited`] it does not reap the child.
    pub fn exit_code(&self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        let status = crate::child::reap::peek(self.child_pid).ok()??;
        status.code().or_else(|| status.signal().map(|s| 128 + s))
    }

    /// Whether the child has exited (#1738), whatever output it left queued. It is not reaped here: its
    /// zombie stays for `Drop` to hand to the reaper, so the pid cannot be reused while this handle lives.
    pub fn has_exited(&self) -> bool {
        !matches!(crate::child::reap::peek(self.child_pid), Ok(None))
    }

    /// Fork `argv` (`argv[0]` looked up on `PATH`; `:terminal` builds it from `'shell'`, #628) on a fresh
    /// PTY sized `rows × cols`, returning the handle and the receiver its reader thread streams output
    /// chunks into. The channel disconnects (reader thread ends) once the child has closed the tty (EOF)
    /// and exited. The reader and writer threads run on `pump` (`crate::sched`, RFC-0038).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: the `:terminal` fork and exec; moves into child::pty (#2471)"
    )]
    pub fn spawn(
        argv: &[&str],
        rows: u16,
        cols: u16,
        pump: Pump,
    ) -> io::Result<(UnixPty, Receiver<Vec<u8>>)> {
        // Build argv in the PARENT: no allocation may happen between fork and exec.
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
        let env = crate::child::env::build(
            crate::child::env::ChildClass::Terminal {
                pid: std::process::id(),
            },
            std::env::vars_os(),
        );
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_os_str());
        let c_progs = execve::exec_candidates(std::ffi::OsStr::new(prog), path);
        let c_env = execve::envp(&env);
        let c_envp: Vec<*const libc::c_char> = c_env
            .iter()
            .map(|e| e.as_ptr())
            .chain(std::iter::once(ptr::null()))
            .collect();
        // The reader's wake pipe (close-on-exec), made before the fork like everything else that allocates.
        let (wake_rx, wake_tx) = wake_pipe()?;
        let empty_mask = crate::child::signals::empty_sigset();

        let (master, slave) = open_pty(rows, cols)?;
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
            // on success execve never returns. `child::signals::reset` makes only async-signal-safe calls on a
            // mask built before the fork.
            unsafe {
                crate::child::signals::reset(&empty_mask);
                if libc::login_tty(slave_fd) != 0 {
                    libc::_exit(1); // as forkpty's child does
                }
                for c_prog in &c_progs {
                    libc::execve(c_prog.as_ptr(), c_argv.as_ptr(), c_envp.as_ptr());
                }
                libc::_exit(127); // exec failed (e.g. no such shell)
            }
        }
        // PARENT: only the child holds the slave now.
        drop(slave);
        // Own the child BEFORE anything else can fail (#1754): from here every early return drops `pty`,
        // whose `Drop` hangs the child up, kills it if it must, and reaps it. `reader` stays `None` until
        // the reader thread exists, which `Drop` handles.
        let mut pty = UnixPty {
            master: Some(master),
            child_pid: pid,
            reader: None,
            writer: None,
            out: Arc::default(),
            wake: Some(wake_tx),
        };
        let (tx, rx) = mpsc::sync_channel(CHANNEL_CHUNKS);
        let (reader_fd, writer_fd) = match pty.master.as_ref() {
            Some(m) => (
                fault(FaultPoint::CloneMaster).and_then(|()| m.try_clone())?,
                m.try_clone()?,
            ),
            None => return Err(io::ErrorKind::BrokenPipe.into()),
        };
        // Writes never block (#1805): the writer thread waits for POLLOUT and writes what fits. The flag is
        // on the open file description, so the reader's dup is non-blocking too; it reads only after its
        // `poll` and treats a spurious EAGAIN as nothing to read.
        set_nonblocking(&writer_fd)?;
        let writer_wake = wake_rx.try_clone()?;
        pty.reader = Some(spawn_reader(reader_fd, wake_rx, tx, pid, pump.clone())?);
        pty.writer = Some(spawn_writer(
            writer_fd,
            writer_wake,
            Arc::clone(&pty.out),
            pump,
        )?);
        Ok((pty, rx))
    }

    /// [`UnixPty::spawn`] on a pump no scheduler reads (tests).
    #[cfg(test)]
    pub fn spawn_detached(
        argv: &[&str],
        rows: u16,
        cols: u16,
    ) -> io::Result<(UnixPty, Receiver<Vec<u8>>)> {
        Self::spawn(argv, rows, cols, Pump::detached())
    }
}

impl Pty for UnixPty {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut q = self.out.lock();
        if q.broken || q.closed || self.master.is_none() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if !q.bytes.is_empty() && q.bytes.len() + bytes.len() > WRITE_QUEUE {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        q.bytes.extend(bytes);
        drop(q);
        self.out.ready.notify_one();
        Ok(())
    }

    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        let mut winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // Raw pointer (not `&mut`) to dodge the cross-platform `unnecessary_mut_passed` clippy lint, per the
        // slice-1 forkpty hazard. SAFETY: `master` is a live PTY master fd; `winp` points at an init winsize.
        let winp: *mut libc::winsize = &mut winsize;
        let Some(master) = self.master.as_ref() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        let r = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, winp) };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for UnixPty {
    /// Bounded teardown that never waits on the child (#771, #1775): it runs on the main thread when a
    /// terminal buffer closes (`:bd!`) as well as at exit, so the grace periods run on the reaper thread.
    fn drop(&mut self) {
        // 1. Stop the reader. Closing the wake pipe's write end wakes its `poll`, so it exits even while a
        //    background process still holds the slave (on Linux a master read only fails with EIO once EVERY
        //    slave fd is closed, so EOF alone may never come). The reader blocks nowhere else, so this join
        //    returns promptly.
        //    The writer waits either on the queue's condvar (closed here) or in the same `poll`.
        self.out.lock().closed = true;
        self.out.ready.notify_all();
        drop(self.wake.take());
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        if let Some(h) = self.writer.take() {
            let _ = h.join();
        }
        // 2. Close the master (the reader's dup is already closed): the slave side sees a hangup, as when a
        //    terminal emulator window closes.
        drop(self.master.take());
        // 3. Hang up the child's process group (`login_tty` made the child a session leader, so its pgid is
        //    its pid) and hand it to the reaper, which sends the group SIGTERM and then SIGKILL as each grace
        //    runs out, and reaps it (#1774, #1788). `trap '' HUP` does not survive this.
        #[cfg(test)]
        let escalation = TEST_HANGUP.with(std::cell::Cell::get).unwrap_or(HANGUP);
        #[cfg(not(test))]
        let escalation = HANGUP;
        crate::child::reap::end_in_background(self.child_pid, escalation);
    }
}

#[cfg(test)]
thread_local! {
    /// The escalation a PTY dropped on this thread is ended by, in place of [`HANGUP`]: a test seam
    /// (#2297), so a probe can give the hangup a grace no load outlasts and cut it once `Drop` returned.
    static TEST_HANGUP: std::cell::Cell<Option<&'static crate::child::reap::Escalation>> =
        const { std::cell::Cell::new(None) };
}

/// At exit, how long a child hung up by [`HANGUP`]'s first step still gets before `SIGTERM` (#1910): just
/// long enough for one that exits on `SIGHUP`, as shells do, to act on it and never see `SIGTERM`.
const EXIT_HANGUP_GRACE: Duration = Duration::from_millis(100);

/// Wait for every child handed to the reaper to be reaped or given up on. Called once at exit, after the
/// terminals are dropped, so a child that ignores SIGHUP and SIGTERM is still SIGKILLed before the editor
/// exits, as when `Drop` did it inline (#1775). A child still in its hangup grace gets `SIGTERM` within
/// [`EXIT_HANGUP_GRACE`] instead of after the full 2 s (#1910), so the wait is bounded by nvim's own for a
/// non-PTY job: about 2 s for a child that ignores both signals, 2 s more at most for one that SIGKILL
/// cannot end. Closing a terminal before exit keeps the full [`HANGUP`] schedule.
pub fn finish_reaping() {
    crate::child::reap::hurry_background(libc::SIGHUP, EXIT_HANGUP_GRACE);
    crate::child::reap::finish_background(exit_wait_limit());
}

/// The longest [`finish_reaping`] waits: the cut hangup grace, the rest of [`HANGUP`], and slack.
fn exit_wait_limit() -> Duration {
    let rest: Duration = HANGUP[1..].iter().map(|s| s.grace).sum();
    EXIT_HANGUP_GRACE + rest + Duration::from_millis(100)
}

/// Open a PTY sized `rows × cols` as `(master, slave)`, both close-on-exec from the start (#2007): the
/// master by `posix_openpt(O_CLOEXEC)`, the slave by `open(O_CLOEXEC)` on its name. `forkpty` returns an
/// inheritable master, which a thread forking and exec'ing before the parent's `fcntl` could still leak
/// into another child (#1926). Neither is the caller's controlling terminal (`O_NOCTTY`).
fn open_pty(rows: u16, cols: u16) -> io::Result<(File, File)> {
    // SAFETY: posix_openpt only opens a fresh fd.
    let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh fd owned from here on.
    let master = unsafe { File::from_raw_fd(fd) };
    // SAFETY: grantpt/unlockpt act on the live master fd only.
    if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let name = slave_name(&master)?;
    // SAFETY: `name` is a NUL-terminated path; open only creates a fresh fd.
    let sfd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if sfd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `sfd` is a fresh fd owned from here on.
    let slave = unsafe { File::from_raw_fd(sfd) };
    let mut winsize = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let winp: *mut libc::winsize = &mut winsize;
    // SAFETY: `sfd` is a live tty fd; `winp` points at an initialised winsize.
    if unsafe { libc::ioctl(sfd, libc::TIOCSWINSZ, winp) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

/// The path of `master`'s slave. `ptsname_r`, since `ptsname`'s static buffer is not thread-safe.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn slave_name(master: &File) -> io::Result<CString> {
    let mut buf = [0 as libc::c_char; 128];
    // SAFETY: `buf` is a writable buffer of `buf.len()` bytes; ptsname_r NUL-terminates what it writes.
    let r = unsafe { libc::ptsname_r(master.as_raw_fd(), buf.as_mut_ptr(), buf.len()) };
    if r != 0 {
        return Err(io::Error::from_raw_os_error(r));
    }
    // SAFETY: on success `buf` holds a NUL-terminated string.
    Ok(unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_owned())
}

/// The path of `master`'s slave: `TIOCPTYGNAME`, which macOS's own `ptsname` wraps around a static buffer
/// (not thread-safe), into a buffer of its documented 128 bytes.
#[cfg(target_vendor = "apple")]
fn slave_name(master: &File) -> io::Result<CString> {
    let mut buf = [0 as libc::c_char; 128];
    // SAFETY: TIOCPTYGNAME writes a NUL-terminated name of at most 128 bytes into `buf`.
    let r = unsafe {
        libc::ioctl(
            master.as_raw_fd(),
            libc::c_ulong::from(libc::TIOCPTYGNAME),
            buf.as_mut_ptr(),
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success `buf` holds a NUL-terminated string.
    Ok(unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_owned())
}

/// The path of `master`'s slave: `ptsname`, whose static buffer is only read under a lock here.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn slave_name(master: &File) -> io::Result<CString> {
    static PTSNAME: Mutex<()> = Mutex::new(());
    let _guard = PTSNAME.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the lock serialises ruse's callers; the result is copied before it is released.
    let p = unsafe { libc::ptsname(master.as_raw_fd()) };
    if p.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a non-null ptsname result is a NUL-terminated string.
    Ok(unsafe { std::ffi::CStr::from_ptr(p) }.to_owned())
}

/// A close-on-exec pipe `(read end, write end)` that wakes the reader thread when the write end closes.
fn wake_pipe() -> io::Result<(File, File)> {
    let mut fds: [RawFd; 2] = [-1; 2];
    // SAFETY: `fds` is a valid two-element out-array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both fds are fresh and owned here; each File closes its own.
    let (r, w) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    for f in [&r, &w] {
        // SAFETY: a live fd we own; F_SETFD only sets its descriptor flags.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((r, w))
}

/// Whether `wake` fires (the write end closed) within `limit`: the reader's sleep while the channel is full.
fn woken_within(wake: RawFd, limit: Duration) -> bool {
    let mut fd = libc::pollfd {
        fd: wake,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = libc::c_int::try_from(limit.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `fd` is one initialised pollfd. An EINTR just ends this sleep early; the caller retries.
    let r = unsafe { libc::poll(&mut fd, 1, ms) };
    r > 0 && fd.revents != 0
}

/// Queue `chunk` on the bounded channel, blocking while it is full (the backpressure, #770) but never past
/// a wake from `Drop` or a tripped lane token. `false` when the reader should stop: woken, cancelled, or the
/// receiver is gone.
/// `pid` is the child's, for a test's [`reader_probe`].
fn send_chunk(
    tx: &SyncSender<Vec<u8>>,
    mut chunk: Vec<u8>,
    wake: RawFd,
    pump: &Pump,
    pid: libc::pid_t,
) -> bool {
    #[cfg(not(test))]
    let _ = pid;
    loop {
        match tx.try_send(chunk) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(c)) => {
                #[cfg(test)]
                reader_probe::full(pid);
                if woken_within(wake, FULL_RETRY) || pump.cancelled() {
                    return false;
                }
                chunk = c;
            }
        }
    }
}

/// What a [`wait_for`] saw.
enum Woke {
    /// The fd is ready (or hung up, or failed).
    Ready,
    /// The wake pipe fired: `Drop` asked the thread to stop.
    Stop,
    /// The timeout ran out first.
    Timeout,
}

/// Block until `fd` has one of `events` (or an error or hangup), `wake` fires, or `timeout` runs out
/// (`None`: no timeout). With no `fd`, only `wake` and the timeout are watched. An `EINTR` (the waker's
/// `SIGWINCH` lands on any thread) restarts the wait.
fn wait_for(
    fd: Option<RawFd>,
    events: libc::c_short,
    wake: RawFd,
    timeout: Option<Duration>,
) -> io::Result<Woke> {
    let mut fds = [
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: fd.unwrap_or(-1),
            events,
            revents: 0,
        },
    ];
    let n: libc::nfds_t = if fd.is_some() { 2 } else { 1 };
    let ms = timeout.map_or(-1, |t| {
        libc::c_int::try_from(t.as_millis()).unwrap_or(libc::c_int::MAX)
    });
    loop {
        // SAFETY: `fds` holds `n` (at most two) initialised pollfds.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), n, ms) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[0].revents != 0 {
            return Ok(Woke::Stop);
        }
        if fd.is_some() && fds[1].revents != 0 {
            return Ok(Woke::Ready);
        }
        if r == 0 {
            return Ok(Woke::Timeout);
        }
    }
}

/// Block until `fd` has one of `events` (or an error or hangup) or `wake` fires. `Ok(true)` when `fd` is
/// ready, `Ok(false)` when woken to stop.
fn wait_ready(fd: RawFd, events: libc::c_short, wake: RawFd) -> io::Result<bool> {
    match wait_for(Some(fd), events, wake, None)? {
        Woke::Ready => Ok(true),
        Woke::Stop | Woke::Timeout => Ok(false),
    }
}

/// How long the reader waits on the master before it looks whether the child exited, until it has. A
/// child can exit while a process it left behind still holds the slave (on Linux a PTY is not hung up
/// when its session leader exits), so no EOF comes; this bounds how late the loop hears of the exit
/// (a `:terminal` that closes on exit, #1818) without a tick on the loop (RFC-0038). A reader wake-up, not
/// a pass: the loop is woken only when the child has exited.
const EXIT_WATCH: Duration = Duration::from_millis(250);

/// After EOF, the first wait for the child to exit; it doubles up to [`EXIT_WATCH`]. The zombie usually
/// appears within microseconds of the EOF.
const EXIT_RETRY: Duration = Duration::from_millis(2);

/// Whether child `pid` has exited (not reaped: `Drop` hands it to the reaper).
fn child_exited(pid: libc::pid_t) -> bool {
    !matches!(crate::child::reap::peek(pid), Ok(None))
}

/// Read the PTY master in a dedicated thread (the terminal's ingest lane, RFC-0038): forward output chunks
/// to the bounded `tx`, then wake the loop through `pump`; while the channel is full it stops reading, so
/// the child blocks on a full PTY (#770). On EOF (or a read error: Linux's EIO once the slave is gone) it
/// waits for child `pid` to exit, then drops `tx`, which disconnects the channel, and wakes the loop once
/// more, so the loop sees the end and the exit status together (`[Process exited N]`). A child that exits
/// with its output still held open by another process wakes the loop too. Ends early, without a wake, on a
/// wake from `Drop` (the wake pipe's write end closed), a tripped lane token, or once the receiver is
/// dropped.
/// A failed thread spawn is an error (never a panic, unlike `thread::spawn`), so the caller can reap the
/// child (#1754).
fn spawn_reader(
    mut fd: File,
    wake: File,
    tx: SyncSender<Vec<u8>>,
    pid: libc::pid_t,
    pump: Pump,
) -> io::Result<JoinHandle<()>> {
    fault(FaultPoint::SpawnReader)?;
    // A new child: drop what an earlier child with the same pid left in the probe.
    #[cfg(test)]
    reader_probe::reset(pid);
    std::thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            let mut buf = [0u8; READ_CHUNK];
            let (mut eof, mut exited) = (false, false);
            let mut retry = EXIT_RETRY;
            loop {
                if pump.cancelled() {
                    return;
                }
                let master = (!eof).then(|| fd.as_raw_fd());
                let timeout = match (exited, eof) {
                    (true, _) => None,
                    (false, true) => Some(retry),
                    (false, false) => Some(EXIT_WATCH),
                };
                match wait_for(master, libc::POLLIN, wake.as_raw_fd(), timeout) {
                    Ok(Woke::Ready) => match fd.read(&mut buf) {
                        Ok(0) => eof = true, // the child closed the tty
                        Ok(n) => {
                            #[cfg(test)]
                            reader_probe::read(pid, n);
                            if !send_chunk(&tx, buf[..n].to_vec(), wake.as_raw_fd(), &pump, pid) {
                                return; // woken by Drop, cancelled, or the receiver is gone
                            }
                            pump.wake();
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                            ) => {}
                        Err(_) => eof = true, // master closed / I/O error (Linux: EIO once the slave is gone)
                    },
                    Ok(Woke::Timeout) => {
                        if eof {
                            retry = (retry * 2).min(EXIT_WATCH);
                        }
                    }
                    Ok(Woke::Stop) => return,
                    Err(_) => break, // poll itself failed: end the lane
                }
                if !exited && child_exited(pid) {
                    exited = true;
                    if !eof {
                        pump.wake();
                    }
                }
                if eof && exited {
                    break;
                }
            }
            drop(tx);
            pump.wake();
        })
}

/// Set `O_NONBLOCK` on `f`'s open file description.
fn set_nonblocking(f: &File) -> io::Result<()> {
    let fd = f.as_raw_fd();
    // SAFETY: a live fd we own; F_GETFL/F_SETFL only read and set its status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Drain the outgoing queue into the (non-blocking) master in a dedicated thread (#1805): wait for bytes,
/// then for the master to be writable, and write what fits, so a child that never reads its input fills
/// the queue instead of blocking the event loop. Ends when `Drop` closes the queue or wakes it, or once a
/// write fails (the child is gone), after which [`UnixPty::write`] refuses bytes. It is the terminal's
/// egress lane (RFC-0038): a tripped lane token stops it too, at its next wake-up.
fn spawn_writer(
    mut fd: File,
    wake: File,
    out: Arc<Outgoing>,
    pump: Pump,
) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            let mut chunk = Vec::with_capacity(WRITE_CHUNK);
            loop {
                {
                    let mut q = out.lock();
                    while q.bytes.is_empty() && !q.closed {
                        q = out.ready.wait(q).unwrap_or_else(PoisonError::into_inner);
                    }
                    if q.closed || pump.cancelled() {
                        return;
                    }
                    let n = q.bytes.len().min(WRITE_CHUNK);
                    chunk.clear();
                    chunk.extend(q.bytes.range(..n));
                }
                match wait_ready(fd.as_raw_fd(), libc::POLLOUT, wake.as_raw_fd()) {
                    Ok(true) => {}
                    _ => return, // woken by Drop, or poll failed
                }
                match fd.write(&chunk) {
                    Ok(n) => {
                        out.lock().bytes.drain(..n);
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(_) => {
                        // The master failed (Linux: EIO once the child is gone): nothing will be read.
                        let mut q = out.lock();
                        q.broken = true;
                        q.bytes.clear();
                        return;
                    }
                }
            }
        })
}

/// The steps after the fork that can fail, so a test can make each fail on demand (#1754): the fd limit
/// cannot reach them, because [`open_pty`] itself needs at least as many fds as the clone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultPoint {
    /// `try_clone` of the master for the reader.
    CloneMaster,
    /// Spawning the reader thread.
    SpawnReader,
}

#[cfg(test)]
thread_local! {
    /// The step that fails on this thread's next spawn, consumed when it fires.
    static FAULT: std::cell::Cell<Option<FaultPoint>> = const { std::cell::Cell::new(None) };
}

/// Make `point` fail on this thread's next spawn (test-only fault injection, #1754).
#[cfg(test)]
fn inject_fault(point: FaultPoint) {
    FAULT.with(|f| f.set(Some(point)));
}

/// `Err` when a test injected a fault at `point`; always `Ok` outside tests.
#[cfg(test)]
fn fault(point: FaultPoint) -> io::Result<()> {
    if FAULT.with(|f| f.get()) == Some(point) {
        FAULT.with(|f| f.set(None));
        return Err(io::Error::other(format!("injected fault at {point:?}")));
    }
    Ok(())
}

/// `Err` when a test injected a fault at `point`; always `Ok` outside tests.
#[cfg(not(test))]
#[inline]
fn fault(_point: FaultPoint) -> io::Result<()> {
    Ok(())
}

/// What each PTY's reader thread did, by child pid (a test seam, #1894): the bytes it read so far, and how
/// many it had read each time it found the channel full. A reader that holds to the bound reads nothing
/// between two of those, so a test sees the bound as a count, with no wait standing in for it.
#[cfg(test)]
mod reader_probe {
    use std::sync::{Mutex, PoisonError};

    /// One reader: its child, the bytes it read, and the bytes read at each full channel (the first few).
    type Entry = (libc::pid_t, usize, Vec<usize>);

    static READERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

    /// The full channels kept per reader: a parked reader finds it full every retry, for as long as it waits.
    const KEPT: usize = 8;

    fn with(pid: libc::pid_t, f: impl FnOnce(&mut Entry)) {
        let mut all = READERS.lock().unwrap_or_else(PoisonError::into_inner);
        let i = match all.iter().position(|e| e.0 == pid) {
            Some(i) => i,
            None => {
                all.push((pid, 0, Vec::new()));
                all.len() - 1
            }
        };
        f(&mut all[i]);
    }

    /// Forget the reader of an earlier child that had `pid` (a reused pid starts from nothing).
    pub(super) fn reset(pid: libc::pid_t) {
        READERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|e| e.0 != pid);
    }

    /// The reader of `pid`'s PTY read `n` bytes.
    pub(super) fn read(pid: libc::pid_t, n: usize) {
        with(pid, |e| e.1 += n);
    }

    /// The reader of `pid`'s PTY found the channel full.
    pub(super) fn full(pid: libc::pid_t) {
        with(pid, |e| {
            if e.2.len() < KEPT {
                e.2.push(e.1);
            }
        });
    }

    /// The bytes read at each full channel the reader of `pid`'s PTY found so far.
    pub(super) fn fulls(pid: libc::pid_t) -> Vec<usize> {
        let mut out = Vec::new();
        with(pid, |e| out.clone_from(&e.2));
        out
    }
}

#[cfg(test)]
pub(crate) mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// #603: a C0 punctuation chord reaches the child as its control byte, also in the `CTRL-4`..`CTRL-7`
    /// form crossterm decodes from a legacy terminal, never as the bare digit.
    #[test]
    fn ctrl_chords_forward_as_control_bytes() {
        let ctrl = |c| {
            encode_key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                KeyModes::default(),
            )
        };
        assert_eq!(ctrl('a'), Some(vec![0x01]));
        assert_eq!(ctrl(' '), Some(vec![0x00]));
        assert_eq!(ctrl('4'), Some(vec![0x1c]));
        assert_eq!(ctrl('\\'), Some(vec![0x1c]));
        assert_eq!(ctrl('5'), Some(vec![0x1d]));
        assert_eq!(ctrl(']'), Some(vec![0x1d]));
        assert_eq!(ctrl('7'), Some(vec![0x1f]));
    }

    /// #784: each chord reaches the child as xterm (normal cursor-key mode) sends it — Alt as an ESC
    /// prefix, modified cursor keys in the `CSI 1;<mod>` form, and the editing/function keys that used to
    /// be dropped.
    #[test]
    fn key_chords_forward_as_xterm_sequences() {
        let (n, s, a, c) = (
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        );
        let cases: &[(KeyCode, KeyModifiers, &[u8])] = &[
            (KeyCode::Char('b'), n, b"b"),
            (KeyCode::Char('B'), s, b"B"),
            (KeyCode::Char('b'), a, b"\x1bb"),
            (KeyCode::Char('B'), a | s, b"\x1bB"),
            (KeyCode::Char('.'), a, b"\x1b."),
            (KeyCode::Char('b'), a | c, b"\x1b\x02"),
            (KeyCode::Char('1'), c, b"1"), // no control byte: never the macro register's 0x80 tag
            (KeyCode::Char('/'), c, b"\x1f"),
            (KeyCode::Enter, a, b"\x1b\r"),
            (KeyCode::Backspace, a, b"\x1b\x7f"),
            (KeyCode::Up, n, b"\x1b[A"),
            (KeyCode::Up, s, b"\x1b[1;2A"),
            (KeyCode::Left, c, b"\x1b[1;5D"),
            (KeyCode::Right, a, b"\x1b[1;3C"),
            (KeyCode::Down, c | s, b"\x1b[1;6B"),
            (KeyCode::Home, n, b"\x1b[H"),
            (KeyCode::End, s, b"\x1b[1;2F"),
            (KeyCode::BackTab, s, b"\x1b[Z"),
            (KeyCode::Tab, s, b"\x1b[Z"),
            (KeyCode::Insert, n, b"\x1b[2~"),
            (KeyCode::Delete, n, b"\x1b[3~"),
            (KeyCode::Delete, c, b"\x1b[3;5~"),
            (KeyCode::PageUp, n, b"\x1b[5~"),
            (KeyCode::PageDown, s, b"\x1b[6;2~"),
            (KeyCode::F(1), n, b"\x1bOP"),
            (KeyCode::F(4), n, b"\x1bOS"),
            (KeyCode::F(1), s, b"\x1b[1;2P"),
            (KeyCode::F(5), n, b"\x1b[15~"),
            (KeyCode::F(10), n, b"\x1b[21~"),
            (KeyCode::F(11), n, b"\x1b[23~"),
            (KeyCode::F(12), c, b"\x1b[24;5~"),
        ];
        for &(code, mods, want) in cases {
            let got = encode_key(KeyEvent::new(code, mods), KeyModes::default());
            assert_eq!(got.as_deref(), Some(want), "{code:?} + {mods:?}");
        }
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::F(13), n), KeyModes::default()),
            None
        );
    }

    /// The bytes `key` + `mods` sends after the child wrote `setup` to a fresh grid.
    fn sent_after(setup: &[u8], code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
        let mut grid = crate::term_grid::Grid::new(4, 10);
        vte::Parser::new().advance(&mut grid, setup);
        encode_key(KeyEvent::new(code, mods), grid.key_modes()).expect("an encodable key")
    }

    /// #1743: DECCKM sends the unmodified cursor keys and Home/End as SS3, a modified one keeps the
    /// `CSI 1;<mod>` form, and DECRST or RIS restores CSI; checked against nvim 0.12.6 `:terminal`.
    /// Combined DECSETs count, and the function keys do not change.
    #[test]
    fn decckm_sends_the_cursor_keys_as_ss3() {
        let (n, s, c) = (
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
        );
        let cases: &[(&[u8], KeyCode, KeyModifiers, &[u8])] = &[
            (b"\x1b[?1h", KeyCode::Up, n, b"\x1bOA"),
            (b"\x1b[?1h", KeyCode::Left, n, b"\x1bOD"),
            (b"\x1b[?1h", KeyCode::Home, n, b"\x1bOH"),
            (b"\x1b[?1h", KeyCode::End, n, b"\x1bOF"),
            (b"\x1b[?1049;1h", KeyCode::Down, n, b"\x1bOB"),
            (b"\x1b[?1h", KeyCode::Up, s, b"\x1b[1;2A"),
            (b"\x1b[?1h", KeyCode::Up, c, b"\x1b[1;5A"),
            (b"\x1b[?1h", KeyCode::Home, s, b"\x1b[1;2H"),
            (b"\x1b[?1h", KeyCode::PageUp, n, b"\x1b[5~"),
            (b"\x1b[?1h", KeyCode::F(1), n, b"\x1bOP"),
            (b"\x1b[?1h\x1b[?1l", KeyCode::Up, n, b"\x1b[A"),
            (b"\x1b[?1h\x1bc", KeyCode::Up, n, b"\x1b[A"),
            (b"\x1b=", KeyCode::Up, n, b"\x1b[A"), // DECKPAM alone leaves the cursor keys
            (b"\x1b=", KeyCode::Char('1'), n, b"1"),
        ];
        for &(setup, code, mods, want) in cases {
            let got = sent_after(setup, code, mods);
            assert_eq!(got, want, "{code:?} + {mods:?} after {setup:?}");
        }
    }

    /// #1743: modifyOtherKeys (`CSI > 4 ; n m`) as xterm sends it, `CSI 27;<mod>;<code>~`. Level 1
    /// modifies only a chord the legacy form cannot tell apart, level 2 every modified key; `CSI > 4 m`,
    /// `CSI > 4 n` and RIS turn it off. nvim's `:terminal` ignores the mode (it sends `1` for `C-1`).
    #[test]
    fn modify_other_keys_sends_chords_as_csi_27() {
        let (n, s, a, c) = (
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        );
        let (one, two): (&[u8], &[u8]) = (b"\x1b[>4;1m", b"\x1b[>4;2m");
        let cases: &[(&[u8], KeyCode, KeyModifiers, &[u8])] = &[
            (b"", KeyCode::Char('1'), c, b"1"),
            (one, KeyCode::Char('1'), c, b"\x1b[27;5;49~"),
            (one, KeyCode::Char('.'), c, b"\x1b[27;5;46~"),
            (one, KeyCode::Char('a'), c, b"\x01"),
            (one, KeyCode::Char('A'), c | s, b"\x1b[27;6;65~"),
            (one, KeyCode::Char('a'), c | s, b"\x1b[27;6;65~"),
            (one, KeyCode::Char('a'), c | a, b"\x1b[27;7;97~"),
            (one, KeyCode::Char('a'), a, b"\x1ba"),
            (one, KeyCode::Char('A'), s, b"A"),
            (one, KeyCode::Enter, c, b"\x1b[27;5;13~"),
            (one, KeyCode::Enter, s, b"\x1b[27;2;13~"),
            (one, KeyCode::Enter, n, b"\r"),
            (one, KeyCode::Tab, c, b"\x1b[27;5;9~"),
            (one, KeyCode::Tab, s, b"\x1b[Z"),
            (one, KeyCode::Backspace, c, b"\x7f"),
            (one, KeyCode::Up, c, b"\x1b[1;5A"),
            (two, KeyCode::Char('a'), c, b"\x1b[27;5;97~"),
            (two, KeyCode::Char('a'), a, b"\x1b[27;3;97~"),
            (two, KeyCode::Char('1'), c, b"\x1b[27;5;49~"),
            (two, KeyCode::Char('A'), s, b"A"),
            (two, KeyCode::Char('a'), n, b"a"),
            (two, KeyCode::Backspace, c, b"\x1b[27;5;127~"),
            (two, KeyCode::Esc, a, b"\x1b[27;3;27~"),
            (two, KeyCode::Esc, n, b"\x1b"),
            (two, KeyCode::Up, s, b"\x1b[1;2A"),
            (two, KeyCode::F(5), c, b"\x1b[15;5~"),
            (b"\x1b[>4;2m\x1b[>4m", KeyCode::Char('1'), c, b"1"),
            (b"\x1b[>4;2m\x1b[>4n", KeyCode::Char('1'), c, b"1"),
            (b"\x1b[>4;2m\x1bc", KeyCode::Char('1'), c, b"1"),
            (
                b"\x1b[>4;2m\x1b[>1;0m",
                KeyCode::Char('1'),
                c,
                b"\x1b[27;5;49~",
            ),
            (
                b"\x1b[>4;2m\x1b[>4;9m",
                KeyCode::Char('1'),
                c,
                b"\x1b[27;5;49~",
            ),
        ];
        for &(setup, code, mods, want) in cases {
            let got = sent_after(setup, code, mods);
            assert_eq!(got, want, "{code:?} + {mods:?} after {setup:?}");
        }
    }

    /// A liveness bound: how long a test waits for something that must happen before it calls the run
    /// hung. Generous enough that no load reaches it, so a failure means "never", not "slow" (#2297).
    const HANG_GUARD: Duration = Duration::from_secs(60);

    /// Wait (bounded by `limit`) until `cond` holds; whether it did.
    fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if cond() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Read `rx` until the output contains `needle` or `limit` passes; whether it was seen.
    fn wait_for(rx: &Receiver<Vec<u8>>, needle: &str, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut out = Vec::new();
        while Instant::now() < deadline {
            if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(50)) {
                out.extend_from_slice(&chunk);
                if String::from_utf8_lossy(&out).contains(needle) {
                    return true;
                }
            }
        }
        false
    }

    /// RFC-0038: the reader wakes the loop when the child exits, also while a process the child left
    /// behind still holds the PTY open, so no EOF comes (Linux; macOS revokes the tty when the session
    /// leader exits). There is no tick left to notice the exit (`closes_on_exit`, #1818).
    ///
    /// #2297: the shell exits when the test says so, not after a sleep the test thread could outlast, and
    /// the output's wake is waited for, not slept for: a wake landing after the clear would pass the test
    /// with no exit wake at all. The echo is off, so the go line itself is no output to wake the loop. The
    /// background `sleep` outlives every wait here and is hung up with the shell's group on `Drop`.
    #[test]
    fn a_child_exit_wakes_the_loop_without_eof() {
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let script = "stty -echo; sleep 300 & echo ruse_up; read go; exit 0";
        let Ok((mut pty, rx)) = UnixPty::spawn(&["/bin/sh", "-c", script], 24, 80, sched.pump())
        else {
            return; // no PTY available (sandbox)
        };
        assert!(
            wait_for(&rx, "ruse_up\r\n", HANG_GUARD),
            "the shell never started"
        );
        // The reader wakes the loop after it queues the output: wait for that wake, then clear it, so only
        // the exit may wake the loop from here on.
        assert!(
            wait_until(HANG_GUARD, || sched.woken()),
            "the output never woke the loop"
        );
        sched.ingest(&mut || Duration::ZERO, &mut |_| crate::sched::Step::Dry);
        pty.write(b"go\n").expect("the go line queues");
        assert!(
            wait_until(HANG_GUARD, || pty.has_exited()),
            "the shell never exited"
        );
        assert!(
            wait_until(HANG_GUARD, || sched.woken()),
            "the exit never woke the loop"
        );
    }

    /// #770: a child that floods output while nobody drains fills the bounded channel and then blocks,
    /// and `Drop` still returns while the reader is parked on the full channel.
    ///
    /// The flood is finite: twice what the channel holds in full chunks, more than the channel and a
    /// kernel PTY buffer (tens of KiB) can take in, and the child marks a file once all of it is written.
    /// The bound is checked by count, never by a wait (#1894, #2297): the reader's [`reader_probe`] shows it
    /// found the channel full, then found it full again with nothing read in between (it waits on the
    /// channel rather than reading on), and that by then it had read no more than the channel holds plus
    /// the chunk in its hand. With nobody draining, it stays parked, so the child can never finish. Counting
    /// the chunks by draining them could not measure the bound: every chunk taken frees a slot the reader
    /// refills on its next retry, as often as the draining thread is preempted.
    #[test]
    fn a_flood_fills_the_bounded_channel_and_then_blocks() {
        let flood = 2 * CHANNEL_CHUNKS * READ_CHUNK;
        let dir = crate::TestDir::new("2094");
        let marker = dir.path("done");
        let script = format!("yes | head -c {flood}; touch '{}'", marker.display());
        let Ok((pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", &script], 24, 80) else {
            return; // no PTY available (sandbox)
        };
        let pid = pty.child_pid;
        let mut fulls = Vec::new();
        let parked = wait_until(HANG_GUARD, || {
            fulls = reader_probe::fulls(pid);
            fulls.len() >= 2
        });
        assert!(
            parked,
            "the reader never found the channel full twice: {fulls:?}"
        );
        assert!(
            fulls.iter().all(|&n| n == fulls[0]),
            "the reader read on while the channel was full: {fulls:?}"
        );
        let bound = (CHANNEL_CHUNKS + 1) * READ_CHUNK;
        assert!(
            fulls[0] <= bound,
            "{} bytes read with the channel full, against {bound}",
            fulls[0]
        );
        let finished = marker.exists();
        assert!(
            !finished,
            "the child wrote all {flood} bytes with nobody draining: the reader read past the bound"
        );
        // Drop with the receiver still alive and the reader parked on the full channel: a liveness bound.
        let start = Instant::now();
        drop(pty);
        assert!(start.elapsed() < HANG_GUARD, "Drop hung on a full channel");
        drop(rx);
    }

    /// How the drop of one PTY went: how long `Drop` itself took, when (after `Drop` began) the reaper
    /// thread reaped the child, if it did, with what status, and what was done to the child, for a failure
    /// message (#2143).
    struct Teardown {
        took: Duration,
        gone_after: Option<Duration>,
        status: Option<std::process::ExitStatus>,
        trace: String,
    }

    impl Teardown {
        /// When the child was reaped; panics with the trace (and `context`) when it was not.
        fn gone(&self, context: &str) -> Duration {
            self.gone_after.unwrap_or_else(|| {
                panic!("the reaper never reaped the child{context}\n{}", self.trace)
            })
        }
    }

    /// The longest a test waits for the reaper to reap a dropped child: [`HANGUP`] gives up 6 s after
    /// `Drop`, so this only bounds a hang, never a slow but healthy reap (#2143).
    const REAP_CEILING: Duration = Duration::from_secs(60);

    /// Spawn `script` under `sh -c`, wait for it to print `READY`, drop the PTY, and wait for the reaper
    /// thread's own reap event for the child (#2143), not a wall-clock poll of its pid. `None` when the
    /// environment denies a PTY.
    fn drop_after_ready(script: &str) -> Option<Teardown> {
        let (pty, rx) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80).ok()?;
        assert!(wait_for(&rx, "READY", HANG_GUARD), "child never got ready");
        let pid = pty.child_pid;
        let start = Instant::now();
        drop(pty);
        let took = start.elapsed();
        let (end, events) = crate::child::reap::trace::wait_end(pid, start, REAP_CEILING);
        let (gone_after, status) = match end {
            Some((at, crate::child::reap::trace::Event::Reaped(status))) => {
                (Some(at - start), status)
            }
            _ => (None, None),
        };
        let mut trace = format!(
            "pid {pid}, Drop took {took:?}, waited {:?}; events since Drop:",
            start.elapsed()
        );
        for (after, event) in &events {
            trace.push_str(&format!("\n  +{after:?} {event:?}"));
        }
        if gone_after.is_none() {
            // Whether the child still runs, is an unreaped zombie, or is no longer ours.
            trace.push_str(&format!(
                "\n  now: peek = {:?}",
                crate::child::reap::peek(pid)
            ));
        }
        Some(Teardown {
            took,
            gone_after,
            status,
            trace,
        })
    }

    /// #771: a child that ignores SIGHUP no longer hangs `Drop` in a blocking `waitpid`: it is ended after
    /// the grace period (SIGTERM since #1788) and reaped.
    ///
    /// The bound on `Drop` is a hang guard, and the child waits past it (as long as the test runs, #2311), so
    /// a `Drop` that waited for the child could not return in time by the child's own exit (#2297).
    #[test]
    fn drop_kills_a_child_that_ignores_sighup() {
        let Some(t) = drop_after_ready(&format!(
            "trap '' HUP; echo READY; {}",
            crate::UNTIL_ORPHANED
        )) else {
            return; // no PTY available (sandbox)
        };
        assert!(t.took < HANG_GUARD, "Drop took {:?}", t.took);
        t.gone("");
    }

    /// Set (to the probe's name) in the isolated copy of the test binary that runs one probe of this module.
    const PROBE_ENV: &str = "RUSE_PTY_DROP_PROBE";

    /// Outer half of [`drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup_probe`].
    #[test]
    fn drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup() {
        if std::env::var_os(PROBE_ENV).is_some() {
            return; // this copy runs only its probe
        }
        lifecycle_tests::run_probe(
            "pty::tests",
            PROBE_ENV,
            "drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup_probe",
        );
    }

    /// #1775: closing a terminal whose child ignores SIGHUP returns at once; the hangup grace and the
    /// SIGKILL run on the reaper thread, which still ends and reaps the child.
    ///
    /// #2297: the PTY is dropped with a [`HANG_GUARD`]-long hangup grace ([`TEST_HANGUP`]), so a `Drop` that
    /// waited out the grace takes at least that long, whatever the load, and one that hands the child off
    /// returns long before. Only once `Drop` returned is the grace cut ([`crate::child::reap::hurry_background`]),
    /// and the reaper's SIGTERM comes no sooner than the cut's floor after it. The cut is process-wide, so
    /// this runs alone in a fresh copy of the test binary.
    #[test]
    fn drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup_probe() {
        if !std::env::var(PROBE_ENV).is_ok_and(|v| {
            v == "drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup_probe"
        }) {
            return;
        }
        const PATIENT_HANGUP: &crate::child::reap::Escalation = &[
            crate::child::reap::Step {
                signal: libc::SIGHUP,
                grace: HANG_GUARD,
            },
            crate::child::reap::Step {
                signal: libc::SIGTERM,
                grace: Duration::from_secs(2),
            },
            crate::child::reap::Step {
                signal: libc::SIGKILL,
                grace: Duration::from_secs(2),
            },
        ];
        // An inherited ignored SIGCHLD would make Linux reap the child by itself (#1905).
        crate::signals::reset_child_reaping();
        let script = format!("trap '' HUP; echo READY; {}", crate::UNTIL_ORPHANED);
        let Ok((pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", &script], 24, 80) else {
            return; // no PTY available (sandbox)
        };
        assert!(wait_for(&rx, "READY", HANG_GUARD), "child never got ready");
        let pid = pty.child_pid;
        TEST_HANGUP.with(|t| t.set(Some(PATIENT_HANGUP)));
        let start = Instant::now();
        drop(pty);
        let took = start.elapsed();
        TEST_HANGUP.with(|t| t.set(None));
        assert!(
            took < HANG_GUARD,
            "Drop took {took:?}: it waited out the hangup grace"
        );
        let floor = Duration::from_millis(100);
        let hurried = start.elapsed();
        crate::child::reap::hurry_background(libc::SIGHUP, floor);
        let (end, events) = crate::child::reap::trace::wait_end(pid, start, REAP_CEILING);
        let trace = format!("Drop took {took:?}, hurried at {hurried:?}; events: {events:?}");
        assert!(
            matches!(end, Some((_, crate::child::reap::trace::Event::Reaped(_)))),
            "the reaper never reaped the child: {trace}"
        );
        let term = events.iter().find_map(|(at, e)| {
            matches!(
                e,
                crate::child::reap::trace::Event::Signal {
                    sig: libc::SIGTERM,
                    sent: true,
                    ..
                }
            )
            .then_some(*at)
        });
        let term = term.unwrap_or_else(|| panic!("no SIGTERM was sent: {trace}"));
        assert!(
            term >= hurried + floor,
            "the SIGTERM came before the cut grace ran out: {trace}"
        );
        drop(rx);
    }

    /// #1788: as in nvim, a closed terminal's child that ignores SIGHUP gets SIGTERM after the hangup grace,
    /// not SIGKILL, so its TERM handler runs and it cleans up. Outside exit the full 2 s hangup grace still
    /// runs: only `finish_reaping` cuts it short (#1910).
    ///
    /// "Not SIGKILLed" is judged by the child's own exit status (its trap's `exit 0`), not by a wall-clock
    /// upper bound on when it went (#2297).
    #[test]
    fn a_child_that_ignores_sighup_gets_sigterm_and_cleans_up() {
        assert_eq!(HANGUP[0].signal, libc::SIGHUP);
        assert_eq!(HANGUP[1].signal, libc::SIGTERM);
        assert_eq!(HANGUP[2].signal, libc::SIGKILL);
        assert_eq!(HANGUP[0].grace, Duration::from_secs(2), "KILL_TIMEOUT_MS");
        assert_eq!(HANGUP[1].grace, Duration::from_secs(2), "KILL_TIMEOUT_MS");
        let dir = crate::TestDir::new("1788");
        let marker = dir.path("cleaned");
        // #2311: the child waits only while the test runs, so a killed run does not leave it behind.
        let script = format!(
            "trap '' HUP; trap 'echo cleaned > {}; exit 0' TERM; echo READY; {}",
            marker.display(),
            crate::UNTIL_ORPHANED
        );
        let Some(t) = drop_after_ready(&script) else {
            return; // no PTY available (sandbox)
        };
        let cleaned = std::fs::read_to_string(&marker).unwrap_or_default();
        let gone = t.gone(&format!(" (TERM handler marker: {:?})", cleaned.trim()));
        assert_eq!(cleaned.trim(), "cleaned", "the TERM handler never ran");
        assert!(
            gone >= HANGUP[0].grace - Duration::from_millis(50),
            "the child went after {gone:?}, before the hangup grace"
        );
        assert_eq!(
            t.status.and_then(|s| s.code()),
            Some(0),
            "the child ended as {:?}, not by its trap: SIGKILLed, not let to clean up\n{}",
            t.status,
            t.trace
        );
    }

    /// #771: a background job in its own process group that ignores SIGHUP keeps the slave open after the
    /// shell dies, so the master never reaches EOF (on Linux a read only fails once every slave fd is
    /// closed). The reader is woken by `Drop` instead, so the join cannot hang.
    ///
    /// The job waits past the hang guard that bounds `Drop` (as long as the test runs, #2311), so a join
    /// that waited for the job's EOF could not end in time by the job's own exit (#2297). The job is in its
    /// own group, out of the hangup's reach, so the test kills it by the pid it wrote.
    #[test]
    fn drop_returns_while_a_background_job_holds_the_slave() {
        let dir = crate::TestDir::new("771");
        let pidfile = dir.path("job");
        let script = format!(
            "set -m; (trap '' HUP; {}) & echo $! > '{}'; trap '' HUP; echo READY; wait",
            crate::UNTIL_ORPHANED,
            pidfile.display()
        );
        let Some(t) = drop_after_ready(&script) else {
            return; // no PTY available (sandbox)
        };
        let job: Option<libc::pid_t> = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|p| p.trim().parse().ok());
        if let Some(job) = job {
            // SAFETY: `job` is the test's own grandchild, leading its own group; do not leak it.
            unsafe { libc::kill(-job, libc::SIGKILL) };
        }
        assert!(job.is_some(), "the shell never wrote its job's pid");
        assert!(t.took < HANG_GUARD, "Drop took {:?}", t.took);
        t.gone("");
    }

    /// Everything `rx` delivers until the child closes the PTY, or `limit` passes.
    fn read_all(rx: &Receiver<Vec<u8>>, limit: Duration) -> String {
        let deadline = Instant::now() + limit;
        let mut out = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(chunk) => out.extend_from_slice(&chunk),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// #1796: the Rust runtime ignores SIGPIPE, and an ignored signal survives exec, so in a terminal the
    /// producer of `yes | head -n1` got EPIPE instead of being killed: a producer that ignores write
    /// errors spins forever, and `yes` itself exits 1 rather than 141 (128 + SIGPIPE). The child now
    /// starts with SIGPIPE at its default, so the pipeline ends promptly with `yes` killed by SIGPIPE.
    #[test]
    fn a_pipeline_ends_when_its_reader_exits() {
        let script = "(yes; echo \"yes=$?\" >&2) | head -n1; echo DONE";
        let Ok((_pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
            return; // no PTY available (sandbox)
        };
        // `read_all` returns at the hangup, so the bound is only a hang guard (#2297).
        let out = read_all(&rx, HANG_GUARD);
        assert!(out.contains("DONE"), "yes | head -n1 did not end: {out:?}");
        let status = 128 + libc::SIGPIPE;
        assert!(
            out.contains(&format!("yes={status}")),
            "yes was not killed by SIGPIPE: {out:?}"
        );
    }

    /// #1796: whatever ruse ignores (SIGPIPE, from the Rust runtime; SIGUSR2 here stands in for a signal
    /// ignored when ruse started) or blocks on the spawning thread (SIGUSR1) reaches the child at its
    /// default and unblocked, as in nvim.
    #[test]
    fn the_child_starts_with_default_dispositions_and_no_blocked_signals() {
        use crate::child::signals::{
            has_perl, ignored_in, with_usr2_ignored_and_usr1_blocked, DISPOSITIONS_PL,
        };
        if !has_perl() {
            return; // no perl to report the child's dispositions
        }
        let spawned = with_usr2_ignored_and_usr1_blocked(|| {
            UnixPty::spawn_detached(&["perl", "-e", DISPOSITIONS_PL], 24, 80)
        });
        let Ok((_pty, rx)) = spawned else {
            return; // no PTY available (sandbox)
        };
        let out = read_all(&rx, HANG_GUARD);
        let line = out
            .lines()
            .find(|l| l.starts_with("ign="))
            .unwrap_or_else(|| panic!("no report from the child: {out:?}"));
        let ignored = ignored_in(line);
        for sig in ["PIPE", "USR2"] {
            assert!(
                !ignored.contains(&sig),
                "SIG{sig} is ignored in the child: {line}"
            );
        }
        assert!(
            line.contains("blk=[]"),
            "the child inherited a blocked signal: {line}"
        );
    }
}
