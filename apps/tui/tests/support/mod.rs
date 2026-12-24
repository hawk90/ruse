//! PTY end-to-end harness (#896): run the real `ruse` binary on a real pseudo-terminal, type raw bytes, and
//! observe what only a process boundary can show: disk contents, exit status, and terminal teardown.
//!
//! Isolation: the child gets an explicit environment with a scratch `HOME` and no inherited `TMUX` or
//! `COLORTERM`. Safety: every wait is bounded, and `Drop` kills and reaps only this harness's own child.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the PTY harness forks, signals and reaps the `ruse` binary under test, its own child"
)]
#![cfg(unix)]
#![allow(dead_code)] // Each test binary uses a subset.

pub mod fake_lsp;
pub mod hygiene;
pub use hygiene::TestDir;

use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::FromRawFd;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(200);
/// How long a screen, exit or input wait goes before the harness calls the run hung: [`HANG_GUARD`]. Every
/// such wait is for something that must happen, so its bound is a liveness guard, not a latency check; a
/// 10 s bound failed whole PTY files at load ~235 (#2285).
const MAX_WAIT: Duration = HANG_GUARD;
/// The first frame waits longer than a redraw: a debug binary starting while other suites build or run
/// is slow to load, and a wait that ends early only turns "slow" into a false failure.
const FIRST_FRAME_WAIT: Duration = HANG_GUARD;

/// Whether `hay` holds `needle`.
pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// The screen `bytes` leave on the PTY's 24x80 through a VT grid, one string per row, its trailing blanks
/// trimmed.
fn grid_rows(bytes: &[u8]) -> Vec<String> {
    screen_of(bytes).rows
}

/// The screen as one parse of one output prefix shows it: its rows and where its cursor is.
///
/// A check that asserts rows and the cursor together reads them from one [`Screen`] (#2532): two reads
/// ([`Editor::rows`] then [`Editor::cursor`]) lock and parse the output twice, so the rows can be of one
/// frame and the cursor of a later one, and a condition no frame ever met can pass. It derefs to the rows,
/// so `screen[0]` and `screen.iter()` read them.
pub struct Screen {
    /// One string per row, trailing blanks trimmed.
    pub rows: Vec<String>,
    /// `(row, col)`, 0-based.
    pub cursor: (u16, u16),
}

impl std::ops::Deref for Screen {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.rows
    }
}

/// `bytes` through a VT grid of the PTY's 24x80: the rows (trailing blanks trimmed) and the cursor of that
/// one parse.
fn screen_of(bytes: &[u8]) -> Screen {
    let (rows, cursor) = parse_grid(bytes);
    Screen {
        rows: rows.into_iter().map(|r| r.trim_end().to_string()).collect(),
        cursor,
    }
}

/// As [`grid_rows`], every row its whole 80 cells, blanks included.
fn full_rows(bytes: &[u8]) -> Vec<String> {
    parse_grid(bytes).0
}

/// One parse of `bytes` through a VT grid of the PTY's 24x80: every row's whole 80 cells, and the cursor.
fn parse_grid(bytes: &[u8]) -> (Vec<String>, (u16, u16)) {
    let mut grid = ruse_tui::term_grid::Grid::new(24, 80);
    vte::Parser::new().advance(&mut grid, bytes);
    let rows = (0..24)
        .map(|r| {
            (0..80)
                .filter_map(|c| grid.cell(r, c))
                .map(|(t, _)| if t.is_empty() { " " } else { t })
                .collect::<String>()
        })
        .collect();
    (rows, grid.cursor())
}

/// Terminal output as rough text for a failure message: CSI and OSC sequences dropped, cursor
/// positioning turned into line breaks, other control bytes dropped.
fn screen_text(bytes: &[u8]) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b if bytes.get(i + 1) == Some(&b'[') => {
                let mut j = i + 2;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'H') && out.last() != Some(&b'\n') {
                    out.push(b'\n');
                }
                i = j + 1;
            }
            0x1b if bytes.get(i + 1) == Some(&b']') => {
                let mut j = i + 2;
                while j < bytes.len() && bytes[j] != 0x07 && bytes[j] != 0x1b {
                    j += 1;
                }
                // BEL ends it, or ST (`ESC \`).
                i = j + if bytes.get(j) == Some(&0x1b) { 2 } else { 1 };
            }
            0x1b => i += 2,
            b'\n' => {
                out.push(b'\n');
                i += 1;
            }
            b if b < 0x20 || b == 0x7f => i += 1,
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A PTY test's scratch directory: a [`TestDir`] (fresh, short, removed on drop) with a `home` in it for the
/// child's config and state. `.0` is its path.
pub struct Scratch(pub PathBuf, TestDir);

impl Scratch {
    pub fn new() -> Self {
        let dir = TestDir::new("pty");
        std::fs::create_dir(dir.join("home")).expect("create scratch home");
        Scratch(dir.to_path_buf(), dir)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path(name);
        std::fs::write(&p, bytes).expect("write scratch file");
        p
    }

    /// The journal directory the editor uses here: the child's `XDG_STATE_HOME` is the scratch `home`.
    pub fn journals(&self) -> ruse_tui::persist::journal::Journals {
        ruse_tui::persist::journal::Journals::in_state_home(&self.0.join("home"))
    }
}

/// `HOME=` the scratch directory itself (its canonical path, as the child's `getcwd` reports it), for
/// [`Editor::start_env`]: a prompt that shows the cwd then shows `~/`, as Emacs abbreviates it. The full
/// cwd lies under TMPDIR, so its length is the environment's: past 79 cells the Emacs profile's
/// minibuffer cuts its start (`<…`) and Emacs's grows and wraps it, so a wait on text around it holds for
/// some TMPDIRs only (#2498). With this a test waits for the whole prompt, the same in every environment.
/// The config and state stay in the scratch `home` (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`).
pub fn home_at_cwd(scratch: &Scratch) -> String {
    let cwd = std::fs::canonicalize(&scratch.0).expect("canonical scratch");
    format!("HOME={}", cwd.display())
}

/// The Emacs profile's `C-x C-f` prompt in a scratch started with [`home_at_cwd`]: whole, and fixed.
pub const FIND_FILE_PROMPT: &str = "Find file: ~/";

/// A liveness bound: how long a test waits for something that must happen before it calls the run hung.
/// A hang guard, not a latency check: generous enough that no load makes a healthy run reach it, so a
/// failure means "never", not "slow". What a tight budget used to guard (work that costs too much) is
/// checked on the child's CPU time instead ([`Editor::cpu_time`]), which load barely inflates.
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// The CPU time (user + system) live process `pid` has used so far: the task's totals from `proc_pidinfo`
/// (`PROC_PIDTASKINFO`, which keeps the time of threads that ended), in Mach absolute-time units that are
/// not nanoseconds on arm64, so converted with `mach_timebase_info`.
#[cfg(target_os = "macos")]
fn process_cpu(pid: libc::pid_t) -> Option<Duration> {
    /// `mach_timebase_info_data_t`; libc's binding is deprecated in favour of the `mach2` crate.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    let mut base = Timebase { numer: 0, denom: 0 };
    // SAFETY: `base` is a valid, writable `mach_timebase_info_data_t`.
    if unsafe { mach_timebase_info(&mut base) } != 0 || base.denom == 0 {
        return None;
    }
    // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes for the PROC_PIDTASKINFO flavor.
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    if n != size {
        return None;
    }
    let ticks = u128::from(info.pti_total_user) + u128::from(info.pti_total_system);
    let nanos = ticks * u128::from(base.numer) / u128::from(base.denom);
    Some(Duration::from_nanos(u64::try_from(nanos).ok()?))
}

/// The CPU time (user + system) live process `pid` has used so far: `utime` + `stime` from
/// `/proc/<pid>/stat`, in clock ticks (`_SC_CLK_TCK`).
#[cfg(target_os = "linux")]
fn process_cpu(pid: libc::pid_t) -> Option<Duration> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) is in parentheses and may hold spaces: count fields after its `)`.
    // There the first is `state` (field 3), so `utime` (14) and `stime` (15) are the 12th and 13th.
    let mut rest = stat.rsplit_once(')')?.1.split_whitespace();
    let utime: u64 = rest.nth(11)?.parse().ok()?;
    let stime: u64 = rest.next()?.parse().ok()?;
    // SAFETY: sysconf only reads a configuration value.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    if hz == 0 {
        return None;
    }
    Some(Duration::from_secs_f64((utime + stime) as f64 / hz as f64))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cpu(_: libc::pid_t) -> Option<Duration> {
    None
}

/// The CPU time (user + system) the calling thread has used so far: for in-process work (a [`Headless`]
/// session runs on the test's own thread), where the process total would count the tests running beside
/// it. Like [`Editor::cpu_time`] it barely grows with the machine's load, so a test can bound the work a
/// step costs without failing on a busy machine (#2297).
///
/// [`Headless`]: ruse_tui::headless::Headless
pub fn thread_cpu() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(ts.tv_nsec).unwrap_or(0);
    Duration::new(secs, nanos)
}

/// A `timeval` from `rusage` as a [`Duration`] (the field types differ between macOS and Linux).
fn timeval(t: libc::timeval) -> Duration {
    let secs = u64::try_from(t.tv_sec).unwrap_or(0);
    let micros = u32::try_from(t.tv_usec).unwrap_or(0);
    Duration::from_secs(secs) + Duration::from_micros(u64::from(micros))
}

/// Wait (bounded) until `cond` holds; whether it did.
pub fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Read `path` until it holds `want` or a bounded deadline passes, then return what it holds. On a loaded CI
/// runner a write can land after the editor's output went quiet, so a single read right after `:w` races.
pub fn wait_for_file(path: &Path, want: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let on_disk = std::fs::read(path).unwrap_or_default();
        if on_disk == want || Instant::now() >= deadline {
            return on_disk;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether [`Editor::raw_chunks`] and [`Editor::keys`] prove each split (the editor read one part before
/// the next was written) by the slave's queue alone: on macOS, where a master write is in the slave's
/// queue when it returns. On Linux the flip buffer can hold it outside `FIONREAD`, so a split there is
/// likely, not proven (#2297); an editor started by [`Editor::start_proving_splits`] proves a split after
/// an ESC on both, by the editor's own read ([`Editor::splits_proven`], #2510).
pub const SPLIT_IS_PROVEN: bool = !cfg!(target_os = "linux");

/// On Linux, the pause after the slave's queue reads empty, for the flip buffer's workqueue to deliver
/// what it still holds: a best effort, not a proof (the 40 ms the harness used before #2297).
const LINUX_SPLIT_GAP: Duration = Duration::from_millis(40);

/// Moves the idle disk check, the one reader an idle editor runs by itself, past [`HANG_GUARD`] (debug
/// builds only, `debug_env::duration`), for [`Editor::send_read`]'s `rchar` proof on Linux.
pub const NO_IDLE_READ: &str = "RUSE_DEBUG_DISK_IDLE_MS=3600000";

/// `ptsname` returns a static buffer: one caller at a time.
static PTSNAME: Mutex<()> = Mutex::new(());

/// The real binary, running on a PTY.
pub struct Editor {
    master: File,
    pid: libc::pid_t,
    output: Arc<Mutex<Vec<u8>>>,
    status: Option<i32>,
    /// The child's CPU time (user + system), from the `wait4` that reaped it.
    cpu: Option<Duration>,
    /// Asks the reader thread to stop and drop its duplicate of the master, so [`Editor::hang_up`] can close
    /// every master handle.
    reader_stop: Arc<std::sync::atomic::AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// The file a debug build's editor notes each event it reads in ([`Editor::start_proving_splits`]):
    /// one byte each, ESC for the Esc key.
    input_log: Option<PathBuf>,
}

fn cstring(bytes: &[u8]) -> CString {
    CString::new(bytes).expect("no interior NUL")
}

/// `ruse` running as a job under [`Editor::start_job`]'s session leader: its pid (and process group) and
/// the leader's report of each stop `waitpid(WUNTRACED)` saw.
pub struct Job {
    report: File,
    /// `ruse`'s pid, also its process group.
    pub pid: libc::pid_t,
}

impl Job {
    /// The next report within `limit`: `b'S'`, the job stopped; `None` on a timeout or once the leader has
    /// exited. A continue is not reported (on macOS `waitpid(WCONTINUED)` returned none here): the output
    /// after a SIGCONT shows it.
    pub fn next_report(&mut self, limit: Duration) -> Option<u8> {
        use std::os::unix::io::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.report.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = i32::try_from(limit.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: `pfd` is a valid pollfd for an fd this harness owns.
        if unsafe { libc::poll(&mut pfd, 1, ms) } <= 0 {
            return None;
        }
        let mut byte = [0u8; 1];
        matches!(self.report.read(&mut byte), Ok(1)).then_some(byte[0])
    }

    /// Whether the shell's fd 0 is still blocking once `ruse` has ended, as the leader sees it on its own fd 0
    /// (the open of the terminal it shares with `ruse`'s fd 1 and 2, as a login shell does): the leader's
    /// last report, `b'B'` blocking or `b'N'` `O_NONBLOCK`, after any stop reports. `None` on a timeout of
    /// `limit` per report.
    pub fn shell_fd0_blocking(&mut self, limit: Duration) -> Option<bool> {
        loop {
            match self.next_report(limit)? {
                b'S' => continue,
                b'B' => return Some(true),
                b'N' => return Some(false),
                other => panic!("unexpected job report {other:?}"),
            }
        }
    }

    /// Send `sig` to the job's process group, as a shell's `fg` sends SIGCONT. Only while the leader has
    /// not reported the job's end, so the group cannot have been reused.
    pub fn signal_group(&self, sig: libc::c_int) {
        // SAFETY: a plain kill to the job's own process group.
        unsafe {
            libc::kill(-self.pid, sig);
        }
    }
}

/// The forkpty child of [`Editor::start_job`]: a minimal job-control shell. It forks `ruse` into its own
/// process group, makes that the terminal's foreground group, writes `ruse`'s pid to `report`, then reports
/// `S` for each stop and, once `ruse` has ended, `B` or `N` for whether its own fd 0 is blocking or
/// `O_NONBLOCK` ([`Job::shell_fd0_blocking`], #2525), and exits with `ruse`'s status (128 + the signal if it
/// was killed).
///
/// # Safety
///
/// Called only in a fresh child of `fork`, with pointers built before the fork: it makes only
/// async-signal-safe calls.
unsafe fn job_shell(
    report: libc::c_int,
    cwd: &CString,
    exe: &CString,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
) -> ! {
    let child = libc::fork();
    if child == 0 {
        libc::setpgid(0, 0);
        // A background group may not take the terminal while SIGTTOU stops it.
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(0, libc::getpid());
        libc::signal(libc::SIGTTOU, libc::SIG_DFL);
        libc::chdir(cwd.as_ptr());
        libc::execve(exe.as_ptr(), argv.as_ptr() as _, envp.as_ptr() as _);
        libc::_exit(127);
    }
    if child < 0 {
        libc::_exit(126);
    }
    libc::setpgid(child, child);
    let pid = child.to_ne_bytes();
    libc::write(report, pid.as_ptr().cast(), pid.len());
    loop {
        let mut st = 0;
        if libc::waitpid(child, &mut st, libc::WUNTRACED) != child {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            libc::_exit(125);
        }
        if libc::WIFSTOPPED(st) {
            libc::write(report, b"S".as_ptr().cast(), 1);
            continue;
        }
        let blocking = libc::fcntl(0, libc::F_GETFL) & libc::O_NONBLOCK == 0;
        libc::write(
            report,
            if blocking { b"B" } else { b"N" }.as_ptr().cast(),
            1,
        );
        if libc::WIFEXITED(st) {
            libc::_exit(libc::WEXITSTATUS(st));
        } else {
            libc::_exit(128 + libc::WTERMSIG(st));
        }
    }
}

impl Editor {
    /// Start `ruse <args>` in `scratch` with `env` (`NAME=value`) ahead of the defaults, so it can override
    /// them, and wait until its first frame has been drawn.
    pub fn start_env(scratch: &Scratch, args: &[&Path], env: &[&str]) -> Self {
        Self::spawn(scratch, args, env, b"", None)
    }

    /// [`Editor::start_env`], with the editor noting each event it reads (`RUSE_DEBUG_INPUT_LOG`, a debug
    /// build's hook, #2510), so that a chunk ending in ESC is followed only once the editor read that ESC
    /// as the Esc key: alone, whatever the platform holds back. A release build has no such hook and the
    /// harness falls back to the slave's queue ([`Editor::splits_proven`] says which).
    pub fn start_proving_splits(scratch: &Scratch, args: &[&Path], env: &[&str]) -> Self {
        let log = scratch.path("input.log");
        let hook = format!("RUSE_DEBUG_INPUT_LOG={}", log.display());
        let env: Vec<&str> = env.iter().copied().chain([hook.as_str()]).collect();
        let mut editor = Self::spawn(scratch, args, &env, b"", None);
        editor.input_log = Some(log);
        editor
    }

    /// Whether a split after an ESC ([`Editor::raw_chunks`], [`Editor::keys`]) is proven, not just likely:
    /// the editor notes its reads (a debug build started by [`Editor::start_proving_splits`]), or the
    /// slave's queue shows them ([`SPLIT_IS_PROVEN`]).
    pub fn splits_proven(&self) -> bool {
        self.reads_noted() || SPLIT_IS_PROVEN
    }

    /// Whether the editor notes the events it reads: started by [`Editor::start_proving_splits`] and built
    /// with debug assertions (the hook is not in a release build; the harness is built as the binary is).
    fn reads_noted(&self) -> bool {
        self.input_log.is_some() && cfg!(debug_assertions)
    }

    /// How many of `note` the editor's input log holds so far ([`Editor::start_proving_splits`]): `0x1b` an
    /// Esc key read, `p` a read that left a partial escape sequence held with a deadline running, `h` one
    /// held with no deadline (the Emacs editing keymap's nil, RFC-0030 R3).
    pub fn notes(&self, note: u8) -> usize {
        self.input_log
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .map_or(0, |b| b.iter().filter(|&&c| c == note).count())
    }

    /// Wait (bounded by [`HANG_GUARD`]) until the editor has taken the ESC just written alone (#2510): it read
    /// it as the Esc key (the note count passed `before.0`), or it holds it with no deadline, waiting for its
    /// next byte (the Emacs editing keymap; `h` passed `before.1`). Under ruse's reader the Esc key comes
    /// once the deadline passed. Returns at once when the child is gone.
    fn wait_esc_read(&mut self, before: (usize, usize)) {
        let start = Instant::now();
        while self.notes(0x1b) <= before.0 && self.notes(b'h') <= before.1 {
            if !self.is_running() {
                return;
            }
            if start.elapsed() >= HANG_GUARD {
                panic!("{}", self.report("ruse never read the ESC alone", start));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Wait (bounded by [`HANG_GUARD`]) until the editor's input log holds more of `note` than `before`
    /// ([`Editor::notes`]). Returns at once when the child is gone.
    pub fn wait_note(&mut self, note: u8, before: usize) {
        let start = Instant::now();
        while self.notes(note) <= before {
            if !self.is_running() {
                return;
            }
            if start.elapsed() >= HANG_GUARD {
                panic!(
                    "{}",
                    self.report(&format!("ruse never noted {:?}", note as char), start)
                );
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Write `bytes` as one chunk and wait until the editor noted `note` for it ([`Editor::notes`]): `p`,
    /// it holds a partial with a deadline running; `h`, with none; `0x1b`, it read an Esc key.
    pub fn send_noted(&mut self, bytes: &[u8], note: u8) {
        assert!(
            self.reads_noted(),
            "start the editor with start_proving_splits"
        );
        let before = self.notes(note);
        self.write_bounded(bytes);
        self.wait_note(note, before);
    }

    /// Write `chunk` as [`Editor::keys`] and [`Editor::raw_chunks`] do: when it ends in ESC and the
    /// editor notes its reads, wait until it read that ESC as the Esc key, so whatever comes next reaches
    /// it in a read of its own (#2510); `then` says whether more follows, for the slave-queue wait
    /// otherwise.
    fn write_chunk(&mut self, chunk: &[u8], then: bool, bounded: bool) {
        let esc = self.reads_noted() && chunk.last() == Some(&0x1b);
        let before = if esc {
            (self.notes(0x1b), self.notes(b'h'))
        } else {
            (0, 0)
        };
        if bounded {
            self.write_bounded(chunk);
        } else {
            // A write error means the child already exited; `exit_status` reports that outcome.
            let _ = self.master.write_all(chunk);
            let _ = self.master.flush();
        }
        if esc {
            self.wait_esc_read(before);
        } else if then {
            self.wait_input_taken();
        }
    }

    /// Start `ruse <args>` with `early` already typed: written to the terminal right after the fork, so
    /// it is waiting in the input queue when the editor starts and its startup probe reads the terminal.
    pub fn start_typed(scratch: &Scratch, args: &[&Path], early: &[u8]) -> Self {
        Self::spawn(scratch, args, &[], early, None)
    }

    /// Start `ruse <args>` as a job of a minimal job-control shell (#988), so it can stop: the PTY's
    /// session leader forks `ruse` into its own foreground process group and reports, through the returned
    /// [`Job`], each stop `waitpid(WUNTRACED)` sees. A process the harness starts
    /// directly leads its own session, and the kernel does not let such an orphaned group stop on SIGTSTP.
    /// The [`Editor`]'s pid is the session leader, which exits with `ruse`'s status.
    pub fn start_job(scratch: &Scratch, args: &[&Path]) -> (Self, Job) {
        let mut fds = [-1; 2];
        // SAFETY: `fds` is a valid two-element out-array; fcntl only sets flags on the fds just created.
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0, "pipe");
            for fd in fds {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); // closed in `ruse` by its exec
            }
        }
        let editor = Self::spawn(scratch, args, &[], b"", Some(fds[1]));
        // SAFETY: the read end is this harness's own; the write end lives on in the session leader only.
        let mut report = unsafe {
            libc::close(fds[1]);
            File::from_raw_fd(fds[0])
        };
        let mut pid = [0u8; 4];
        report.read_exact(&mut pid).expect("the job's pid");
        let job = Job {
            report,
            pid: libc::pid_t::from_ne_bytes(pid),
        };
        (editor, job)
    }

    /// The bytes written to the editor's terminal that it has not read yet (`FIONREAD` on the slave side),
    /// or `None` when the slave cannot be opened (the child is gone and the terminal revoked).
    fn input_pending(&self) -> Option<libc::c_int> {
        use std::os::unix::io::AsRawFd;
        let _one = PTSNAME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: a valid master fd; the name is copied before the lock is released; the slave fd is
        // opened without becoming a controlling terminal, queried and closed here; `n` is a valid
        // out-pointer.
        unsafe {
            let name = libc::ptsname(self.master.as_raw_fd());
            if name.is_null() {
                return None;
            }
            let name = std::ffi::CStr::from_ptr(name).to_owned();
            let fd = libc::open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK,
            );
            if fd < 0 {
                return None;
            }
            let mut n: libc::c_int = 0;
            let got = libc::ioctl(fd, libc::FIONREAD, &mut n);
            libc::close(fd);
            (got == 0).then_some(n)
        }
    }

    /// Wait (bounded by [`HANG_GUARD`]) until the editor has read every byte written to its terminal, so
    /// the next write reaches it in a read of its own (#2297). Returns at once when the child is gone. In
    /// canonical mode (before the editor sets raw mode) the count can read 0 early; every split that
    /// matters is typed in raw mode.
    ///
    /// On macOS a write to the master reaches the slave's queue before it returns, so an empty queue
    /// proves the read: the split is proven, not timed. On Linux it does not: `pty_write` leaves the bytes
    /// in the flip buffer for a workqueue to hand to the line discipline, outside `FIONREAD`, so an empty
    /// queue can come before the bytes do. There [`LINUX_SPLIT_GAP`] follows as well, a best effort only:
    /// a test whose outcome depends on the split accepts the merged outcome on Linux (see
    /// [`SPLIT_IS_PROVEN`]).
    fn wait_input_taken(&mut self) {
        let start = Instant::now();
        while start.elapsed() < HANG_GUARD {
            match self.input_pending() {
                Some(0) | None => {
                    if !SPLIT_IS_PROVEN {
                        std::thread::sleep(LINUX_SPLIT_GAP);
                    }
                    return;
                }
                Some(_) if !self.is_running() => return,
                Some(_) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        panic!("{}", self.report("ruse stopped reading its input", start));
    }

    /// The termios of the editor's terminal, read from the slave side.
    pub fn slave_termios(&self) -> libc::termios {
        use std::os::unix::io::AsRawFd;
        let _one = PTSNAME.lock().unwrap();
        // SAFETY: a valid master fd; the name is copied before the lock is released; the slave fd is
        // opened without becoming a controlling terminal, read and closed here; `t` is a valid out-pointer.
        unsafe {
            let name = libc::ptsname(self.master.as_raw_fd());
            assert!(!name.is_null(), "ptsname");
            let name = std::ffi::CStr::from_ptr(name).to_owned();
            let fd = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0, "open the slave");
            let mut t: libc::termios = std::mem::zeroed();
            let got = libc::tcgetattr(fd, &mut t);
            libc::close(fd);
            assert_eq!(got, 0, "tcgetattr");
            t
        }
    }

    /// The terminal teardown is the last thing the editor wrote (INV-TERM-RESTORE): it left the alternate
    /// screen and showed the cursor, every DEC private mode it set is reset after it was last set, and the
    /// terminal is cooked again (canonical input, echo and signal keys all on, as the PTY started). Only after
    /// the editor exited: the reader thread is drained to the end of the stream first.
    pub fn assert_restored(&mut self, what: &str) {
        const LEAVE_ALT: &str = "\u{1b}[?1049l";
        const SHOW_CURSOR: &str = "\u{1b}[?25h";
        self.drain_after_exit();
        let screen = self.screen_bytes();
        let leave = screen.rfind(LEAVE_ALT);
        assert!(leave.is_some(), "{what}: leaves the alt screen");
        assert!(
            screen[leave.unwrap()..].contains(SHOW_CURSOR),
            "{what}: shows the cursor after leaving the alt screen"
        );
        let mut modes: Vec<String> = Vec::new();
        for part in screen.split("\u{1b}[?").skip(1) {
            let n: String = part.chars().take_while(char::is_ascii_digit).collect();
            if !n.is_empty()
                && part[n.len()..].starts_with('h')
                && n != "1049"
                && n != "25"
                && !modes.contains(&n)
            {
                modes.push(n);
            }
        }
        for mode in modes {
            let set = screen.rfind(&format!("\u{1b}[?{mode}h")).unwrap();
            assert!(
                screen[set..].contains(&format!("\u{1b}[?{mode}l")),
                "{what}: mode {mode} is reset after it was last set"
            );
        }
        let cooked = libc::ICANON | libc::ECHO | libc::ISIG;
        assert_eq!(
            self.left_termios().c_lflag & cooked,
            cooked,
            "{what}: the terminal is cooked again"
        );
    }

    /// The termios the editor left on its terminal, read through the master: unlike [`Editor::slave_termios`]
    /// it opens no slave, which macOS resets to the default (cooked) mode on its first open after the
    /// editor's last close, so it still shows the mode after the editor exited. Linux and macOS both answer
    /// `tcgetattr` on the master with the slave's termios.
    pub fn left_termios(&self) -> libc::termios {
        use std::os::unix::io::AsRawFd;
        // SAFETY: a valid master fd; `t` is a valid out-pointer.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            let got = libc::tcgetattr(self.master.as_raw_fd(), &mut t);
            assert_eq!(got, 0, "tcgetattr on the master");
            t
        }
    }

    fn spawn(
        scratch: &Scratch,
        args: &[&Path],
        env: &[&str],
        early: &[u8],
        job: Option<libc::c_int>,
    ) -> Self {
        // Build everything in the PARENT: nothing may allocate between fork and exec.
        let exe = cstring(env!("CARGO_BIN_EXE_ruse").as_bytes());
        let mut arg_store = vec![exe.clone()];
        arg_store.extend(args.iter().map(|a| cstring(a.as_os_str().as_bytes())));
        let mut argv: Vec<*const libc::c_char> = arg_store.iter().map(|a| a.as_ptr()).collect();
        argv.push(ptr::null());
        let home = scratch.0.join("home");
        let env_store: Vec<CString> = env
            .iter()
            .map(|e| e.as_bytes().to_vec())
            .chain([
                b"TERM=xterm-256color".to_vec(),
                b"LANG=C.UTF-8".to_vec(),
                [b"HOME=".as_slice(), home.as_os_str().as_bytes()].concat(),
                [b"XDG_STATE_HOME=".as_slice(), home.as_os_str().as_bytes()].concat(),
                [b"XDG_CONFIG_HOME=".as_slice(), home.as_os_str().as_bytes()].concat(),
                // The editor's children (language servers, `:!` shells) inherit it: their waits end with
                // this test even if the editor lingered (`hygiene::ALIVE`, #2552).
                format!("{}={}", hygiene::TEST_PID_ENV, std::process::id()).into_bytes(),
            ])
            .map(|e| cstring(&e))
            .collect();
        let mut envp: Vec<*const libc::c_char> = env_store.iter().map(|e| e.as_ptr()).collect();
        envp.push(ptr::null());
        let cwd = cstring(scratch.0.as_os_str().as_bytes());

        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let size_ptr: *mut libc::winsize = &mut size; // Fits both the apple and linux signatures.
        let mut fd = -1;
        // Pseudo-terminals are a system-wide pool (macOS allows 511 by default): suites running side by
        // side can drain it for a moment, so a failed forkpty is retried (bounded) before it fails the test.
        let started = Instant::now();
        let pid = loop {
            // SAFETY: `fd` is a valid out-pointer, name and termios are NULL (defaults), winsize is
            // initialised.
            let pid = unsafe { libc::forkpty(&mut fd, ptr::null_mut(), ptr::null_mut(), size_ptr) };
            if pid >= 0 {
                break pid;
            }
            let err = std::io::Error::last_os_error();
            assert!(
                started.elapsed() < FIRST_FRAME_WAIT,
                "forkpty failed for {:.2?}: {err}",
                started.elapsed()
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        if pid == 0 {
            if let Some(report) = job {
                // SAFETY: only async-signal-safe calls; all pointers were built before the fork.
                unsafe { job_shell(report, &cwd, &exe, &argv, &envp) }
            }
            // SAFETY: only async-signal-safe calls; all pointers were built before the fork.
            unsafe {
                libc::chdir(cwd.as_ptr());
                libc::execve(exe.as_ptr(), argv.as_ptr() as _, envp.as_ptr() as _);
                libc::_exit(127);
            }
        }
        // SAFETY: forkpty returned a fresh master fd that nothing else owns.
        let mut master = unsafe { File::from_raw_fd(fd) };
        if !early.is_empty() {
            // Small enough to fit the input queue at once, so this cannot block.
            let _ = master.write_all(early);
            let _ = master.flush();
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reader = master.try_clone().expect("clone master fd");
        // Every real terminal answers DA1 (`CSI c`), and the startup probe reads until that answer (or a
        // one-second liveness deadline, #777), so the harness answers it as a terminal would: a bare VT220
        // reply that confirms no mode, so the env belief stands, as it did when the probe went unanswered.
        let mut answer = master.try_clone().expect("clone master fd");
        let sink = Arc::clone(&output);
        let reader_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = Arc::clone(&reader_stop);
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut pfd = libc::pollfd {
                fd: std::os::unix::io::AsRawFd::as_raw_fd(&reader),
                events: libc::POLLIN,
                revents: 0,
            };
            // Where the next DA1 request is looked for: past the last one answered, and early enough to
            // catch a request split across reads.
            let mut scanned = 0;
            const DA1: &[u8] = b"\x1b[c";
            // Poll with a timeout rather than block in read, so a stop request is seen (`hang_up`).
            while !stop.load(Ordering::SeqCst) {
                // SAFETY: `pfd` is a valid pollfd for an fd this thread owns.
                if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
                    continue; // timeout or EINTR
                }
                // Linux reports EIO, not EOF, after the child exits; both end the stream.
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut out = sink.lock().unwrap();
                        out.extend_from_slice(&buf[..n]);
                        while let Some(at) =
                            out[scanned..].windows(DA1.len()).position(|w| w == DA1)
                        {
                            scanned += at + DA1.len();
                            let _ = answer.write_all(b"\x1b[?62c");
                            let _ = answer.flush();
                        }
                        scanned = scanned.max(out.len().saturating_sub(DA1.len() - 1));
                    }
                }
            }
        });
        let mut editor = Editor {
            master,
            pid,
            output,
            status: None,
            cpu: None,
            reader_stop,
            reader: Some(reader),
            input_log: None,
        };
        // The terminal echoes keys typed before raw mode, so with `early` input the first output is that
        // echo: wait for the editor's own screen instead.
        let drawn: &[u8] = if early.is_empty() {
            b""
        } else {
            b"\x1b[?1049h"
        };
        editor.wait_for_first_frame(drawn);
        editor
    }

    fn wait_for_first_frame(&mut self, drawn: &[u8]) {
        let start = Instant::now();
        let seen = |out: &[u8]| !out.is_empty() && (drawn.is_empty() || contains(out, drawn));
        while !seen(&self.output.lock().unwrap()) {
            if self.try_status().is_some() {
                // An editor that refuses to start exits after printing why; the caller checks that. Let
                // the reader drain what the child wrote before it exited.
                self.drain_after_exit();
                if self.output_len() > 0 {
                    return;
                }
                panic!("{}", self.report("ruse exited without output", start));
            }
            if start.elapsed() >= FIRST_FRAME_WAIT {
                panic!("{}", self.report("ruse drew no first frame", start));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.settle();
    }

    /// After the child exited: wait (bounded) for the reader thread to reach the end of the stream, so
    /// everything the child wrote is in `output`. Use this, not [`Editor::settle`], before reading the
    /// last bytes of an exited child: a quiet period does not show the reader has them (#2297).
    pub fn drain_after_exit(&mut self) {
        let start = Instant::now();
        while start.elapsed() < HANG_GUARD && self.reader.as_ref().is_some_and(|r| !r.is_finished())
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn output_len(&self) -> usize {
        self.output.lock().unwrap().len()
    }

    /// Wait (bounded by [`MAX_WAIT`]) until the output holds `text`, then return all of it, as
    /// [`Editor::screen_bytes`] does. Fails with a [`Editor::report`] if `text` never appears or the child
    /// exits first. Use this, not a bare [`Editor::settle`], before asserting on a redraw: on a loaded
    /// machine the editor can go quiet for longer than the settle window before it draws.
    pub fn wait_for(&mut self, text: &str) -> String {
        self.wait_for_after(0, text)
    }

    /// Type `keys` (as [`Editor::keys`] does), then wait until the output written AFTER them holds `text`,
    /// and return all the output. Text already on the screen before the keys does not count, so this cannot
    /// pass on a stale frame; when the keys may leave an identical message that the renderer need not
    /// redraw, use [`Editor::wait_for`].
    pub fn keys_then_wait_for(&mut self, keys: &str, text: &str) -> String {
        let mark = self.mark();
        self.keys(keys);
        self.wait_for_after(mark, text)
    }

    /// A position in the output, for [`Editor::wait_for_after`]: how many bytes have arrived so far.
    pub fn mark(&self) -> usize {
        self.output_len()
    }

    /// Type `:set ts?<CR>` and wait for its reply. Keys are handled in order, so once it shows, every
    /// key typed before it has been applied: for a check that reads no screen text (a signal, a journal,
    /// the file on disk). Only from Normal mode, and only with a short (relative) file name, or the
    /// reply is pushed off the status line (#831); it leaves the reply there.
    pub fn sync(&mut self) {
        self.keys_then_wait_for(":set ts?\r", "tabstop=");
    }

    /// As [`Editor::wait_for`], but only output after `mark` counts: `text` is in it, or a row the output
    /// after `mark` changed holds it. The renderer repaints only the cells that changed, so a message whose
    /// cells partly match what the row held before (`  endofline` over `:set eol?`) is not contiguous in
    /// the raw output.
    pub fn wait_for_after(&mut self, mark: usize, text: &str) -> String {
        self.wait_for_after_within(mark, text, MAX_WAIT)
    }

    /// As [`Editor::wait_for_after`], bounded by `limit` instead of [`MAX_WAIT`]: for a wait whose bound
    /// is a hang guard ([`HANG_GUARD`]), not a latency check.
    pub fn wait_for_after_within(&mut self, mark: usize, text: &str, limit: Duration) -> String {
        let start = Instant::now();
        let before = {
            let out = self.output.lock().unwrap();
            grid_rows(&out[..mark.min(out.len())])
        };
        loop {
            {
                let out = self.output.lock().unwrap();
                if contains(&out[mark.min(out.len())..], text.as_bytes()) {
                    return String::from_utf8_lossy(&out).into_owned();
                }
                if out.len() > mark {
                    let now = grid_rows(&out);
                    let changed = now
                        .iter()
                        .zip(&before)
                        .any(|(row, was)| row != was && row.contains(text));
                    if changed {
                        return String::from_utf8_lossy(&out).into_owned();
                    }
                }
            }
            // A child that exited cannot draw any more; say so at once instead of waiting out the limit.
            // The reader may still hold its last bytes, so look once more after it drained them.
            let exited = self.try_status().is_some();
            if exited || start.elapsed() >= limit {
                if exited {
                    self.drain_after_exit();
                    let out = self.output.lock().unwrap();
                    if contains(&out[mark.min(out.len())..], text.as_bytes()) {
                        return String::from_utf8_lossy(&out).into_owned();
                    }
                }
                panic!("{}", self.report(&format!("no {text:?} on screen"), start));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A failure message that tells "slow" from "never": how long the wait ran, how many bytes the child
    /// wrote, whether it is still running (or its exit status), and the end of the screen as text.
    pub fn report(&mut self, what: &str, since: Instant) -> String {
        let status = match self.try_status() {
            None => "still running".to_string(),
            Some(s) if s < 0 => format!("killed by signal {}", -s),
            Some(s) => format!("exited with status {s}"),
        };
        let out = self.output.lock().unwrap().clone();
        let tail = &out[out.len().saturating_sub(4096)..];
        format!(
            "{what}: after {:.2?}, {} bytes received, child {status}\n--- screen rows ---\n{}\n--- screen text (tail) ---\n{}\n--- raw tail ---\n{:?}",
            since.elapsed(),
            out.len(),
            grid_rows(&out).join("\n"),
            screen_text(tail),
            String::from_utf8_lossy(&out[out.len().saturating_sub(1024)..]),
        )
    }

    /// The screen as the terminal shows it now: every byte so far through a VT grid of the PTY's 24x80, one
    /// string per row. The renderer repaints only the cells that changed, so a row's text need not be
    /// contiguous in the raw output.
    pub fn rows(&self) -> Vec<String> {
        grid_rows(&self.output.lock().unwrap())
    }

    /// The screen as one string: every row's whole 80 cells, in order. A line the terminal wrapped reads
    /// back whole, wherever its wrap fell: joining [`Editor::rows`] instead loses a blank that lands on a
    /// row's last cell, and where a wrap falls depends on the width of what precedes it, such as a path
    /// under TMPDIR (#2498). Narrow text only: a wide glyph pushed off a row's last column leaves a padding
    /// cell there, which reads back as a blank.
    pub fn screen_joined(&self) -> String {
        full_rows(&self.output.lock().unwrap()).concat()
    }

    /// Where the terminal's cursor is now, `(row, col)`, 0-based, through the same VT grid as [`Editor::rows`].
    /// Alone only: a check that also reads rows takes both from one [`Editor::screen`] (#2532).
    pub fn cursor(&self) -> (u16, u16) {
        self.screen().cursor
    }

    /// The rows and the cursor now, from one lock and one parse of the output ([`Screen`], #2532).
    pub fn screen(&self) -> Screen {
        screen_of(&self.output.lock().unwrap())
    }

    /// Wait (bounded by [`MAX_WAIT`]) until the screen ([`Editor::rows`]) has a row holding `text`; return
    /// the rows.
    pub fn wait_for_row(&mut self, text: &str) -> Vec<String> {
        let start = Instant::now();
        loop {
            let rows = self.rows();
            if rows.iter().any(|r| r.contains(text)) {
                return rows;
            }
            if start.elapsed() >= MAX_WAIT || self.try_status().is_some() {
                panic!(
                    "{}\n--- rows ---\n{}",
                    self.report(&format!("no row with {text:?}"), start),
                    rows.join("\n")
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything the child has written to the terminal so far, lossily decoded.
    pub fn screen_bytes(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Wait until output has been quiet for a moment, or the child has exited.
    pub fn settle(&mut self) {
        let start = Instant::now();
        let mut last = self.output_len();
        let mut changed = Instant::now();
        while start.elapsed() < MAX_WAIT && changed.elapsed() < QUIET {
            std::thread::sleep(Duration::from_millis(10));
            let now = self.output_len();
            if now != last {
                last = now;
                changed = Instant::now();
            }
        }
    }

    /// Type `keys`, then settle. A lone ESC followed at once by another byte would decode as Alt, so the
    /// input is split after each ESC the way a person's typing is: the next chunk is written only once the
    /// editor has read the ESC ([`Editor::wait_input_taken`]; an editor started by
    /// [`Editor::start_proving_splits`] says so itself, #2510), never after a quiet period alone (#2297).
    /// The settle after the last chunk proves nothing: a caller that reads state waits for it.
    pub fn keys(&mut self, keys: &str) {
        let mut chunks = keys.split_inclusive('\u{1b}').peekable();
        while let Some(chunk) = chunks.next() {
            let then = chunks.peek().is_some();
            self.write_chunk(chunk.as_bytes(), then, false);
            self.settle();
        }
    }

    /// The editor's pid (to count its threads).
    pub fn pid(&self) -> libc::pid_t {
        self.pid
    }

    /// The exit status if the child has exited, without waiting. Reaps with `wait4`, keeping the child's
    /// CPU time for [`Editor::cpu_time`].
    pub fn try_status(&mut self) -> Option<i32> {
        if self.status.is_none() {
            let mut raw = 0;
            // SAFETY: an all-zero rusage is a valid value of this plain C struct.
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            // SAFETY: `pid` is this harness's own child; `raw` and `usage` are valid out-pointers.
            if unsafe { libc::wait4(self.pid, &mut raw, libc::WNOHANG, &mut usage) } == self.pid {
                self.status = Some(if libc::WIFEXITED(raw) {
                    libc::WEXITSTATUS(raw)
                } else {
                    -libc::WTERMSIG(raw)
                });
                self.cpu = Some(timeval(usage.ru_utime) + timeval(usage.ru_stime));
            }
        }
        self.status
    }

    /// The CPU time (user + system) the child used over its whole life, once it has exited and been reaped
    /// (by [`Editor::try_status`], [`Editor::exit_status`] or [`Editor::exit_within`]); `None` before. Unlike
    /// a wall-clock time it barely grows with the machine's load, so a test can bound the work a command
    /// costs without failing on a busy machine (#2287). The reaped total also counts the child processes the
    /// editor waited for (shells, filters); [`Editor::cpu_now`] does not, which adds milliseconds at most.
    pub fn cpu_time(&self) -> Option<Duration> {
        self.cpu
    }

    /// The CPU time (user + system) the running child has used so far, all its threads; `None` once it has
    /// exited or where the platform gives no reading. With [`Editor::cpu_time`] after its exit, a test
    /// tells the CPU one step cost: `cpu_time() - cpu_now()` read when the step was sent.
    pub fn cpu_now(&mut self) -> Option<Duration> {
        if self.try_status().is_some() {
            return None;
        }
        process_cpu(self.pid)
    }

    /// Wait for the child to exit and return its status; a signal `n` is reported as `-n`.
    pub fn exit_status(&mut self) -> i32 {
        let start = Instant::now();
        loop {
            if let Some(status) = self.try_status() {
                return status;
            }
            if start.elapsed() >= MAX_WAIT {
                panic!("{}", self.report("ruse did not exit", start));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Send `sig` to this harness's own child (only while it is unreaped, so the pid cannot be reused).
    pub fn signal(&mut self, sig: libc::c_int) {
        if self.try_status().is_none() {
            // SAFETY: `pid` is this harness's own child, not yet reaped.
            unsafe {
                libc::kill(self.pid, sig);
            }
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.try_status().is_none()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        if self.try_status().is_none() {
            // SAFETY: signals and reaps only this harness's own unreaped child.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, ptr::null_mut(), 0);
            }
        }
    }
}

impl Editor {
    /// Start `ruse <args>` in `scratch` with the default environment.
    pub fn start(scratch: &Scratch, args: &[&Path]) -> Self {
        Self::start_env(scratch, args, &[])
    }

    /// Write each chunk as its own read for the child, then settle: the next chunk is written only once
    /// the editor has read the one before ([`Editor::wait_input_taken`]; after an ESC, with
    /// [`Editor::start_proving_splits`], the editor's own read of it, #2510), so a sequence split across
    /// chunks reaches the decoder split whatever the load (#2297; a 40 ms gap used to stand in for it).
    /// Unlike [`Editor::keys`], nothing is split at ESC: the bytes arrive exactly as chunked here.
    pub fn raw_chunks(&mut self, chunks: &[&[u8]]) {
        for (i, chunk) in chunks.iter().enumerate() {
            self.write_chunk(chunk, i + 1 < chunks.len(), true);
        }
        self.settle();
    }

    /// Write `bytes` as one chunk and wait until the editor has read it, without settling: for a partial
    /// escape sequence that must be in the editor's hands before what the test does next (#2525), which
    /// decodes to no event, so the debug input log cannot show it. On macOS the empty slave queue proves the
    /// read ([`Editor::wait_input_taken`]). On Linux it does not (the flip buffer, [`SPLIT_IS_PROVEN`]), so
    /// the harness also waits until the editor's `rchar` (`/proc/<pid>/io`: bytes its `read` calls returned)
    /// has grown by `bytes.len()`: an event. `rchar` counts every read of the whole process, so it is exact
    /// only while the editor reads nothing else. The caller must pin that: no language server, no
    /// `:terminal`, an unmodified buffer (no journal write, no auto-save), and the idle disk check (which
    /// re-reads the files and the config after `journal::IDLE`, 4 s without input) moved past the test with
    /// `RUSE_DEBUG_DISK_IDLE_MS` ([`NO_IDLE_READ`]; a debug build's override: the release-profile suite
    /// ignores it, and there the proof holds for the first 4 s idle). The message timer and the paint read
    /// nothing. Should anything else read first, the
    /// test can only pass without exercising what it tests, never fail falsely.
    pub fn send_read(&mut self, bytes: &[u8]) {
        let before = self.rchar();
        assert!(
            before.is_some() || !cfg!(target_os = "linux"),
            "/proc/{}/io is unreadable: the read cannot be proven",
            self.pid
        );
        self.write_chunk(bytes, true, true);
        if let Some(before) = before {
            let want = before + bytes.len() as u64;
            let start = Instant::now();
            while self.rchar().is_some_and(|now| now < want) {
                if !self.is_running() {
                    return;
                }
                if start.elapsed() >= HANG_GUARD {
                    panic!(
                        "{}",
                        self.report("ruse never read the chunk (rchar)", start)
                    );
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// The editor's `rchar` on Linux (`/proc/<pid>/io`); `None` elsewhere or when it cannot be read.
    fn rchar(&self) -> Option<u64> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let io = std::fs::read_to_string(format!("/proc/{}/io", self.pid)).ok()?;
        io.lines()
            .find_map(|l| l.strip_prefix("rchar:"))
            .and_then(|v| v.trim().parse().ok())
    }

    /// Resize the terminal from the outside, as a terminal window does: `TIOCSWINSZ` on the master, which
    /// sends `SIGWINCH` to the editor's foreground process group.
    pub fn resize(&self, rows: u16, cols: u16) {
        use std::os::unix::io::AsRawFd;
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: a valid master fd; `size` is an initialised winsize the call only reads.
        let got = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        assert_eq!(got, 0, "TIOCSWINSZ: {}", std::io::Error::last_os_error());
    }

    /// Write `bytes` to the child's terminal and return at once, without settling: for input that must
    /// arrive while the child is busy (CTRL-C during a long command).
    pub fn send(&mut self, bytes: &[u8]) {
        self.write_bounded(bytes);
    }

    /// Wait for the child to exit within `limit` and return its status, or `None` if it is still running
    /// then.
    pub fn exit_within(&mut self, limit: Duration) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Some(status) = self.try_status() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.try_status()
    }

    /// Write `bytes` to the child's terminal, failing the test instead of blocking forever when the child
    /// stops reading. Small writes go in one piece (so a short sequence lands in one read); large ones in
    /// `PIECE`-byte pieces, each after a bounded wait for room in the PTY input queue.
    fn write_bounded(&mut self, bytes: &[u8]) {
        use std::os::unix::io::AsRawFd;
        const PIECE: usize = 256;
        let start = Instant::now();
        for piece in bytes.chunks(PIECE) {
            let mut pfd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            loop {
                // SAFETY: `pfd` is a valid, initialised pollfd; poll touches only that one struct.
                let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
                if ready > 0 {
                    break;
                }
                if !self.is_running() {
                    return; // `exit_status` reports the outcome.
                }
                if start.elapsed() >= MAX_WAIT {
                    panic!("{}", self.report("ruse stopped reading its input", start));
                }
            }
            // A write error means the child already exited; `exit_status` reports that outcome.
            if self.master.write_all(piece).is_err() {
                return;
            }
        }
        let _ = self.master.flush();
    }
}

/// The outcome of a run of the binary with no terminal: exit status and stderr.
pub struct Detached {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Run `ruse <args>` with `stdin` and `stdout` as given, bounded in time (killed after `MAX_WAIT`).
/// Nothing is drawn, so this suits the paths that exit before entering the terminal.
pub fn run_detached(
    args: &[&str],
    stdin: std::process::Stdio,
    stdout: std::process::Stdio,
) -> Detached {
    run_detached_env(args, &[], stdin, stdout)
}

/// [`run_detached`] with extra `KEY=value` environment entries (relative paths resolve in its scratch).
pub fn run_detached_env(
    args: &[&str],
    env: &[(&str, &str)],
    stdin: std::process::Stdio,
    stdout: std::process::Stdio,
) -> Detached {
    use std::process::{Command, Stdio};
    let scratch = Scratch::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ruse"))
        .args(args)
        .current_dir(&scratch.0)
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("HOME", scratch.0.join("home"))
        .env("XDG_STATE_HOME", scratch.0.join("home"))
        .envs(env.iter().copied())
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ruse");
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().expect("wait ruse") {
            break s;
        }
        if start.elapsed() > MAX_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ruse {args:?} did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut stdout = Vec::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_end(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut stderr);
    }
    Detached {
        status: status.code().unwrap_or(-1),
        stdout,
        stderr,
    }
}

/// A fresh pseudo-terminal, as (master, slave). The slave can stand in as a child's stdin or stdout, so a
/// test can give the binary a terminal on one side only.
pub fn open_pty() -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    let started = Instant::now();
    loop {
        // SAFETY: both out-pointers are valid; name, termios and winsize may be NULL.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc == 0 {
            break;
        }
        // Retried for the same reason as `forkpty` in `Editor::spawn`: the pool can be drained briefly.
        let err = std::io::Error::last_os_error();
        assert!(
            started.elapsed() < FIRST_FRAME_WAIT,
            "openpty failed for {:.2?}: {err}",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: openpty returned two fresh fds that nothing else owns.
    unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
}

impl Editor {
    /// Close the terminal from the outside, as closing a terminal window does (#897): every master handle
    /// goes, so the kernel hangs up the child's session with SIGHUP. Keys can no longer be sent afterwards;
    /// the output read so far stays readable.
    pub fn hang_up(&mut self) {
        use std::os::unix::io::AsRawFd;
        self.reader_stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join(); // drops the reader's duplicate of the master
        }
        let null = File::open("/dev/null").expect("open /dev/null");
        // SAFETY: the master fd is this harness's own and nothing else uses it now; dup2 closes the master
        // and leaves the fd pointing at /dev/null, so later writes and the final drop stay harmless.
        unsafe {
            libc::dup2(null.as_raw_fd(), self.master.as_raw_fd());
        }
    }
}

/// `ruse <args>` with a fresh pseudo-terminal's slave as its stdin, stdout and stderr, but not as its
/// controlling terminal (it stays in the test's session, and the slave was opened by the test), so dropping
/// the master hangs the terminal up with no SIGHUP to anyone: the editor's read sees EOF (macOS) or EIO
/// (Linux). The harness answers DA1 as [`Editor`] does, after confirming the DEC private modes it was given
/// (`CSI ? n ; 2 $ y`: known, reset). Killed and reaped on drop.
pub struct OnSlave {
    master: Option<File>,
    child: std::process::Child,
    output: Vec<u8>,
    confirm: Vec<u16>,
}

impl OnSlave {
    /// Start in `scratch` with `env` (`NAME=value`) ahead of the defaults, and wait for the first frame.
    pub fn start(
        scratch: &Scratch,
        args: &[&Path],
        env: &[(&str, &str)],
        confirm: &[u16],
    ) -> OnSlave {
        use std::os::unix::io::AsRawFd;
        use std::process::{Command, Stdio};
        let (master, slave) = open_pty();
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: a valid master fd; `size` is an initialised winsize the call only reads. The master is
        // close-on-exec, so the editor holds no copy of it: dropping the harness's is the hang-up.
        unsafe {
            assert_eq!(libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size), 0);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let home = scratch.0.join("home");
        let child = Command::new(env!("CARGO_BIN_EXE_ruse"))
            .args(args)
            .current_dir(&scratch.0)
            .env_clear()
            .env("TERM", "xterm-256color")
            .env("LANG", "C.UTF-8")
            .env("HOME", &home)
            .env("XDG_STATE_HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env(hygiene::TEST_PID_ENV, std::process::id().to_string())
            .envs(env.iter().copied())
            .stdin(Stdio::from(slave.try_clone().expect("dup slave")))
            .stdout(Stdio::from(slave.try_clone().expect("dup slave")))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("spawn ruse");
        let mut s = OnSlave {
            master: Some(master),
            child,
            output: Vec::new(),
            confirm: confirm.to_vec(),
        };
        s.wait_for(b"\x1b[?1049h");
        s
    }

    /// Read the master (answering DA1) until `want` was seen, bounded by [`HANG_GUARD`].
    pub fn wait_for(&mut self, want: &[u8]) {
        use std::os::unix::io::AsRawFd;
        let start = Instant::now();
        let mut answered = 0;
        while !contains(&self.output, want) {
            assert!(
                start.elapsed() < HANG_GUARD,
                "never saw {:?} in {:?}",
                String::from_utf8_lossy(want),
                String::from_utf8_lossy(&self.output[self.output.len().saturating_sub(800)..])
            );
            let master = self.master.as_mut().expect("the master is open");
            let mut pfd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is one valid pollfd for an fd this harness owns.
            if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
                continue;
            }
            let mut buf = [0u8; 4096];
            match master.read(&mut buf) {
                Ok(0) | Err(_) => panic!("the terminal closed before {want:?}"),
                Ok(n) => self.output.extend_from_slice(&buf[..n]),
            }
            let da1 = self.output.windows(3).filter(|w| *w == b"\x1b[c").count();
            for _ in answered..da1 {
                for mode in &self.confirm {
                    let _ = master.write_all(format!("\x1b[?{mode};2$y").as_bytes());
                }
                let _ = master.write_all(b"\x1b[?62c");
            }
            answered = da1;
        }
    }

    /// Type `bytes`.
    pub fn send(&mut self, bytes: &[u8]) {
        let master = self.master.as_mut().expect("the master is open");
        master.write_all(bytes).expect("write the master");
    }

    /// What the editor wrote so far.
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Read what comes for `limit` (answering nothing): for a check that something did not come.
    pub fn read_for(&mut self, limit: Duration) {
        use std::os::unix::io::AsRawFd;
        let start = Instant::now();
        while start.elapsed() < limit {
            let master = self.master.as_mut().expect("the master is open");
            let mut pfd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is one valid pollfd for an fd this harness owns.
            if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
                continue;
            }
            let mut buf = [0u8; 4096];
            match master.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => self.output.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// Set the terminal's size from the outside (`TIOCSWINSZ` on the master), and send the editor the
    /// SIGWINCH a controlling terminal would (it has none).
    pub fn resize_and_signal(&mut self, rows: u16, cols: u16) {
        use std::os::unix::io::AsRawFd;
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let master = self.master.as_ref().expect("the master is open");
        // SAFETY: a valid master fd; `size` is an initialised winsize the call only reads.
        assert_eq!(
            unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        let pid = libc::pid_t::try_from(self.child.id()).expect("a pid");
        // SAFETY: signals this harness's own child, which has not been reaped (Drop reaps it).
        assert_eq!(unsafe { libc::kill(pid, libc::SIGWINCH) }, 0);
    }

    /// Close the master: the terminal hangs up, with no SIGHUP (not the child's controlling terminal).
    pub fn hang_up(&mut self) {
        self.master = None;
    }

    /// The exit status within [`HANG_GUARD`] (`128 + n` for a signal death), or `None` if still running.
    pub fn exit_within(&mut self, limit: Duration) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Some(st) = self.child.try_wait().expect("wait ruse") {
                return Some(st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for OnSlave {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
