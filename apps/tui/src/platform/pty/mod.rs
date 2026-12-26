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
//! The parent opens the master and the slave close-on-exec before the fork ([`open_pty`], #2007), so no
//! other child ever inherits either. The fork itself is `crate::platform::child::pty::spawn` (INV-CHILD, #2471): the
//! child only makes the slave its controlling terminal on fds 0/1/2 (`login_tty`, as `forkpty` does) and
//! calls `execve`; the argv, environment and program-path `CString`s ([`execve`], #1804) are built in the
//! PARENT before the fork so that nothing between fork and exec allocates (async-signal-safety: the editor
//! may already be multi-threaded).

#![cfg(unix)]

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::sched::Pump;
use crate::vterm::grid::KeyModes;

pub mod execve;
#[cfg(test)]
pub(crate) mod tests;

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
const HANGUP: &crate::platform::child::Escalation = &[
    crate::platform::child::Step {
        signal: libc::SIGHUP,
        grace: Duration::from_secs(2),
    },
    crate::platform::child::Step {
        signal: libc::SIGTERM,
        grace: Duration::from_secs(2),
    },
    crate::platform::child::Step {
        signal: libc::SIGKILL,
        grace: crate::platform::child::KILL_GRACE,
    },
];

/// A shell running on a Unix PTY. Owns the master fd (as a [`File`]), the reader thread, and the write end
/// of the reader's wake pipe; `Drop` stops the reader, closes the master, hangs up the child, and hands it
/// to the reaper thread, which kills it if it must and reaps it, so a child that ignores SIGHUP cannot
/// freeze the editor (#771, #1775).
pub struct UnixPty {
    /// `None` only inside `Drop`, which closes it before hanging up the child.
    master: Option<File>,
    /// `None` only inside `Drop`, which hands it to the reaper.
    child: Option<crate::platform::child::ChildHandle>,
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
        self.child
            .as_ref()
            .map_or(0, crate::platform::child::ChildHandle::id)
    }

    /// The child's pid as a `pid_t` (a test reads the reaper's trace by it).
    #[cfg(test)]
    pub(crate) fn child_pid(&self) -> libc::pid_t {
        libc::pid_t::try_from(self.pid()).unwrap_or(-1)
    }

    /// The child's exit status as nvim reports it (#1818): its exit code, or 128 plus the signal that
    /// killed it. `None` while it runs. Like [`UnixPty::has_exited`] it does not reap the child.
    pub fn exit_code(&self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        let status = self.child.as_ref()?.exited()?;
        status.code().or_else(|| status.signal().map(|s| 128 + s))
    }

    /// Whether the child has exited (#1738), whatever output it left queued. It is not reaped here: its
    /// zombie stays for `Drop` to hand to the reaper, so the pid cannot be reused while this handle lives.
    pub fn has_exited(&self) -> bool {
        self.child
            .as_ref()
            .is_none_or(crate::platform::child::ChildHandle::has_exited)
    }

    /// Fork `argv` (`argv[0]` looked up on `PATH`; `:terminal` builds it from `'shell'`, #628) on a fresh
    /// PTY sized `rows × cols`, returning the handle and the receiver its reader thread streams output
    /// chunks into. The channel disconnects (reader thread ends) once the child has closed the tty (EOF)
    /// and exited. The reader and writer threads run on `pump` (`crate::sched`, RFC-0038).
    pub fn spawn(
        argv: &[&str],
        rows: u16,
        cols: u16,
        pump: Pump,
    ) -> io::Result<(UnixPty, Receiver<Vec<u8>>)> {
        // The reader's wake pipe (close-on-exec), made before the fork like everything else that allocates.
        let (wake_rx, wake_tx) = wake_pipe()?;
        let (master, slave) = open_pty(rows, cols)?;
        // The fork, the exec and the child's whole spawn policy (signals, session, environment) are
        // `child::pty`'s (INV-CHILD, #2471).
        let child = crate::platform::child::pty::spawn(argv, &slave)?;
        // PARENT: only the child holds the slave now.
        drop(slave);
        // Own the child BEFORE anything else can fail (#1754): from here every early return drops `pty`,
        // whose `Drop` hangs the child up, kills it if it must, and reaps it. `reader` stays `None` until
        // the reader thread exists, which `Drop` handles.
        let watch = child.watch();
        let pid = libc::pid_t::try_from(child.id()).unwrap_or(-1);
        let mut pty = UnixPty {
            master: Some(master),
            child: Some(child),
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
        pty.reader = Some(spawn_reader(
            reader_fd,
            wake_rx,
            tx,
            (watch, pid),
            pump.clone(),
        )?);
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
        let (escalation, _) = exit_schedule();
        if let Some(child) = self.child.take() {
            child.end_in_background(escalation);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The escalation a PTY dropped on this thread is ended by, in place of [`HANGUP`]: a test seam
    /// (#2297), so a probe can give the hangup a grace no load outlasts and cut it once `Drop` returned.
    static TEST_HANGUP: std::cell::Cell<Option<&'static crate::platform::child::Escalation>> =
        const { std::cell::Cell::new(None) };
    /// The cut [`finish_reaping`] on this thread gives the hangup grace, in place of
    /// [`EXIT_HANGUP_GRACE`]: a test seam (#2508), so a probe can leave a child that exits on SIGHUP no
    /// way to see SIGTERM but its own failure to exit, however late it runs.
    static TEST_EXIT_HANGUP_GRACE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The hangup schedule a PTY dropped on this thread is ended by, and the cut at exit [`finish_reaping`]
/// gives its grace: [`HANGUP`] and [`EXIT_HANGUP_GRACE`]. One path for the product and the tests: a test
/// sees the product's values unless it overrides one ([`TEST_HANGUP`], [`TEST_EXIT_HANGUP_GRACE`]).
fn exit_schedule() -> (&'static crate::platform::child::Escalation, Duration) {
    let (hangup, cut) = (HANGUP, EXIT_HANGUP_GRACE);
    #[cfg(test)]
    let (hangup, cut) = (
        TEST_HANGUP.with(std::cell::Cell::get).unwrap_or(hangup),
        TEST_EXIT_HANGUP_GRACE
            .with(std::cell::Cell::get)
            .unwrap_or(cut),
    );
    (hangup, cut)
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
    let (hangup, cut) = exit_schedule();
    crate::platform::child::hurry_background(libc::SIGHUP, cut);
    crate::platform::child::finish_background(exit_wait_limit(hangup, cut));
}

/// The longest [`finish_reaping`] waits: the cut hangup grace `cut`, the rest of `hangup` ([`HANGUP`]),
/// and slack.
fn exit_wait_limit(hangup: &crate::platform::child::Escalation, cut: Duration) -> Duration {
    let rest: Duration = hangup[1..].iter().map(|s| s.grace).sum();
    cut + rest + Duration::from_millis(100)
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

/// Read the PTY master in a dedicated thread (the terminal's ingest lane, RFC-0038): forward output chunks
/// to the bounded `tx`, then wake the loop through `pump`; while the channel is full it stops reading, so
/// the child blocks on a full PTY (#770). On EOF (or a read error: Linux's EIO once the slave is gone) it
/// waits for the child to exit (`watch`, which only looks: `Drop` joins this thread before it hands the
/// child to the reaper), then drops `tx`, which disconnects the channel, and wakes the loop once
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
    (watch, pid): (crate::platform::child::ExitWatch, libc::pid_t),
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
                if !exited && watch.exited() {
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
