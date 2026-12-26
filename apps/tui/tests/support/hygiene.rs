//! What a test leaves behind: nothing (#2023, #2311, #2552, #2553). The one owner of four rules, shared by
//! the lib's unit tests (`crate::TestDir`), the integration tests (`support::TestDir`, or this file alone by
//! `#[path]`) and the benches:
//!
//! - **Every test scratch directory is a [`TestDir`].** Its path is fresh, short and removed on drop; a dir
//!   a killed run left (drop never ran) is swept by the next run's first [`TestDir::new`] once its process
//!   is gone ([`sweep_stale`]). The guard `apps/tui/tests/no_stray_scratch_dirs.rs` fails a test file that
//!   builds one by hand.
//! - **Every test child ends when its test process ends**, however it ends (SIGKILL, a fail-fast abort, a
//!   step timeout). A child on a PTY dies with the hangup the test's death gives it; a child on pipes gets
//!   no hangup, and one that waits on anything but its stdin's EOF (a long `sleep`, a poll for a file that
//!   may never come, a script that ignores SIGHUP) waits with [`UNTIL_ORPHANED`] or checks [`ALIVE`] in its
//!   poll. A copy of the test binary a test re-runs is started [`spawn_tethered`]; it is built by [`test_copy`],
//!   which derives the test names from `module_path!()`, and checked by [`assert_copy_ran`]. The same guard fails a script
//!   that waits without one.
//! - **A grandchild watches the test too**: the PTY harness gives the editor [`TEST_PID_ENV`], which the
//!   editor's children (language servers, `:!` shells) inherit, so [`ALIVE`] ends them with the test even
//!   if the editor between them lingered.
//! - **No test child reaches the runner's terminal** (#2794): the binary under test is started
//!   [`detached`] (`support::ruse`) or forked on a pty of its own (`support::Editor`), so a pty a test
//!   gives it is its whole world and a test that gives it none leaves it no `/dev/tty`. The same guard
//!   fails a test that names the binary anywhere else.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The tests' liveness bound and process probes, loaded here so that every includer of this file has them
/// once (the sweep uses [`proc_probe::gone_now`]).
#[path = "proc_probe.rs"]
pub mod proc_probe;

/// The variable that names the test process to a grandchild (set by the PTY harness on the editor, which
/// passes it on to its own children). [`ALIVE`] watches it as well as the parent.
pub const TEST_PID_ENV: &str = "RUSE_TEST_PID";

/// A shell condition that holds while the process that started the shell lives and, where
/// [`TEST_PID_ENV`] is set, while the test process lives: the lifeline a test script's poll loop checks on
/// each round (`until [ -e go ]; do ALIVE || exit 0; sleep 0.01; done`). `$PPID` is fixed when the shell
/// starts, also in a `( … ) &` subshell, so it names the process that ran the script: the test for a unit
/// test's child, the editor for a language server in a PTY test. `kill -0` is a builtin.
pub const ALIVE: &str = "{ kill -0 $PPID && kill -0 ${RUSE_TEST_PID:-$PPID}; } 2>/dev/null";

/// A shell loop that runs while [`ALIVE`] holds, and ends at once (within one 50 ms nap) when the process
/// that started the shell, or the test it serves, dies however it died (#2311, #2552). `sleep` is
/// `/bin/sleep`: each 50 ms round forks once, and only while the test runs.
///
/// The wait of a test child that would otherwise wait longer than its test: in place of a long `sleep`, or
/// where a script that ignores SIGHUP waits (the hangup of a dead test's PTY would end any other script).
pub const UNTIL_ORPHANED: &str =
    "while { kill -0 $PPID && kill -0 ${RUSE_TEST_PID:-$PPID}; } 2>/dev/null; do sleep 0.05; done";

/// The `sh -c` script of [`tether`], run as `sh -c WATCHER sh <test pid> <copy pid>`: a watcher, started in
/// the background so the shell that starts it exits at once (printing the watcher's pid), waits while the
/// test (`$1`) and the copy (`$2`) live; once one is gone, if the test is gone and the copy still lives, it
/// SIGKILLs the copy. A copy that ended first is not killed (a pid reused since is someone else's), and the
/// watcher exits with it. The watcher is no child of the copy (a probe that counts its children sees none)
/// and holds none of its pipes (its stdio is closed).
const WATCHER: &str =
    "( while { kill -0 \"$1\" && kill -0 \"$2\"; } 2>/dev/null; do sleep 0.05; done; \
     kill -0 \"$1\" 2>/dev/null || { kill -0 \"$2\" 2>/dev/null && kill -KILL \"$2\"; } ) \
     </dev/null >/dev/null 2>&1 & echo $!";

/// The shell [`tether`] runs its watcher with: `/bin/sh`, or the one this names (a test that checks the
/// watcher under `dash` on a host whose `sh` is another).
pub const TETHER_SH_ENV: &str = "RUSE_TETHER_SH";

/// Start the watcher of `copy`: its pid, or why it did not start.
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a watcher of a test's own copy of the test binary"
)]
fn start_watcher(copy: u32) -> Result<u32, String> {
    let sh = std::env::var_os(TETHER_SH_ENV).unwrap_or_else(|| "/bin/sh".into());
    let out = std::process::Command::new(&sh)
        .args(["-c", WATCHER, "sh"])
        .arg(std::process::id().to_string())
        .arg(copy.to_string())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", sh.to_string_lossy()))?;
    let pid = String::from_utf8_lossy(&out.stdout).trim().parse().ok();
    match pid {
        Some(pid) if out.status.success() => Ok(pid),
        _ => Err(format!(
            "{}: {} ({:?})",
            sh.to_string_lossy(),
            out.status,
            String::from_utf8_lossy(&out.stdout)
        )),
    }
}

/// Start a watcher that SIGKILLs the process `copy` (a copy of the test binary a test re-runs: a Rust
/// process cannot watch its parent without its own code) when this test process dies (#2552), and return
/// the watcher's pid. The copy is spawned directly, not through a shell, so it keeps what its `Command`
/// gave it: a `pre_exec`'s signal dispositions survive (a shell that execs it may reset them: dash catches
/// SIGCHLD, so its `exec` gives the copy SIG_DFL). The copy's own children follow the same rule, so they
/// end with it.
#[cfg(unix)]
pub fn tether(copy: u32) -> u32 {
    start_watcher(copy).unwrap_or_else(|e| panic!("the tether's watcher did not start: {e}"))
}

/// Spawn `cmd` (a copy of the test binary) and [`tether`] it. If the watcher does not start, the copy is
/// killed and reaped before the panic, so it is not left running untethered.
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a test's own copy of the test binary, tethered to the test"
)]
pub fn spawn_tethered(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    let mut child = cmd.spawn()?;
    if let Err(e) = start_watcher(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("the tether's watcher did not start (the copy was ended): {e}");
    }
    Ok(child)
}

/// Start `cmd`'s child in a session of its own with no controlling terminal (`setsid`, #2794), so it never
/// reaches the test runner's terminal: `/dev/tty` fails to open (`ENXIO`), and a pty a test gives it as
/// stdio is the only terminal it has. `process_group` is not enough, since the group stays in the runner's
/// session. No `TIOCSCTTY` follows: a pty given this way is not the child's controlling terminal, so its
/// hang-up sends no SIGHUP. A child that opens a terminal without `O_NOCTTY` acquires it on Linux (not on
/// macOS); the editor opens its terminal `O_NOCTTY` (`terminal/tty.rs`).
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a test's child leaves the runner's session (`pre_exec`, `setsid`)"
)]
pub fn detached(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: the hook runs in the forked child before exec and makes one async-signal-safe call
    // (`setsid`); building the error from errno allocates nothing.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

/// [`spawn_tethered`] `cmd` with its stdin null and its stdout and stderr captured, as `output` does, and
/// wait for its output.
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a test's own copy of the test binary, tethered to the test"
)]
pub fn output_tethered(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn_tethered(cmd)?.wait_with_output()
}

/// The name libtest gives the test fn `test` of the module whose `module_path!()` is `module`: that path
/// without its first segment, the crate (#2820). Derived, never spelled, so a moved file or module still
/// names its own test.
pub fn test_name(module: &str, test: &str) -> String {
    match module.split_once("::") {
        Some((_, path)) => format!("{path}::{test}"),
        None => test.to_owned(),
    }
}

/// A copy of this test binary that runs exactly the tests `tests` of `module` (the caller's
/// `module_path!()`, [`test_name`]) on one thread, their output uncaptured. Start it [`spawn_tethered`] and
/// check it with [`assert_copy_ran`].
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a test's own copy of the test binary, which the caller tethers"
)]
pub fn test_copy(module: &str, tests: &[&str]) -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    cmd.args(tests.iter().map(|t| test_name(module, t))).args([
        "--exact",
        "--test-threads=1",
        "--nocapture",
    ]);
    cmd
}

/// How many tests libtest's summary in `stdout` says passed, if it printed one.
pub fn passed(stdout: &str) -> Option<usize> {
    let (_, summary) = stdout.rsplit_once("test result: ")?;
    let (_, rest) = summary.split_once(". ")?;
    rest.split_once(" passed")?.0.parse().ok()
}

/// Require that a [`test_copy`] passed and ran exactly `n` tests. A copy whose name matches no test runs 0
/// and exits 0, so its success alone proves nothing.
#[track_caller]
pub fn assert_copy_ran(out: &std::process::Output, n: usize, what: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{what}: the copy failed ({})\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
        out.status
    );
    let ran = passed(&stdout);
    assert_eq!(
        ran,
        Some(n),
        "{what}: the copy ran {ran:?} tests, not {n}: a name no test has?\n--- stdout\n{stdout}"
    );
}

/// The longest tag [`TestDir::new`] takes: under `/tmp` the path is then at most 61 bytes (`/tmp/ruse-`, the
/// tag, a 7-digit pid, a 10-digit counter).
const MAX_TAG: usize = 32;

/// The longest path [`TestDir::new`] returns, whatever its base: a socket a test binds in it fits `sun_path`
/// (104 bytes with its NUL on macOS, 108 on Linux) with a 23-byte name.
pub const MAX_PATH: usize = 80;

/// The first base [`TestDir::new`] tries on Unix.
pub const UNIX_BASE: &str = "/tmp";

/// How many rounds [`TestDir::remove`] tries before it leaves the dir: at most about 0.2 s.
const REMOVE_TRIES: usize = 20;

/// Names the base of every [`TestDir`], overriding `/tmp`: for a host whose `/tmp` is noexec (a test
/// running a script from its dir fails there) or not writable. It must be short: see [`MAX_PATH`].
pub const BASE_ENV: &str = "RUSE_TEST_TMP";

/// A test's scratch directory: fresh when made and removed (also a read-only tree) when dropped. It derefs
/// to its [`Path`].
///
/// - **Fresh.** `ruse-{tag}-{pid}-{n}`, `n` a per-process counter, made by `create_dir`, which fails on a
///   leftover of an earlier run whose process had the same pid (#2199, #2000); the next `n` is tried then.
///   So two tests, two threads or two processes never share one, and none starts with another's files.
/// - **Short.** Under `/tmp` on Unix, not under `$TMPDIR`, whose length is the environment's (#2498): the
///   path fits `sun_path`, and a prompt or `:ls` line that shows it is as wide in every environment. Where
///   `/tmp` is no writable dir the OS temp dir is the fallback, and [`BASE_ENV`] (an absolute path)
///   overrides both; any base must keep the path within [`MAX_PATH`].
/// - **Owner-only** (`0700`) on Unix, as the base is shared.
pub struct TestDir(PathBuf);

impl TestDir {
    /// A fresh `/tmp/ruse-{tag}-{pid}-{n}` (see [`TestDir`] for the base). `tag` names the test, at most
    /// [`MAX_TAG`] bytes.
    pub fn new(tag: &str) -> TestDir {
        assert!(
            tag.len() <= MAX_TAG && !tag.contains('/'),
            "a TestDir tag is a short name: {tag:?}"
        );
        let mut failed = Vec::new();
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| {
            for base in Self::bases() {
                sweep_stale(&base);
            }
        });
        for base in Self::bases() {
            match Self::fresh_in(&base, tag) {
                Ok(dir) => {
                    assert!(
                        dir.as_os_str().len() <= MAX_PATH,
                        "{} is longer than {MAX_PATH} bytes: a socket in it may not fit `sun_path`; \
                         set {BASE_ENV} to a short dir",
                        dir.display()
                    );
                    return TestDir(dir);
                }
                Err(e) => failed.push(format!("{}: {e}", base.display())),
            }
        }
        panic!("no test dir for {tag:?}: {}", failed.join("; "));
    }

    /// The bases to try in turn: [`BASE_ENV`] alone when set, else `/tmp` then the OS temp dir, when that is
    /// absolute ([`fallback_base`]).
    fn bases() -> Vec<PathBuf> {
        if let Some(b) = std::env::var_os(BASE_ENV) {
            return vec![Self::override_base(b)];
        }
        let mut out = Vec::new();
        if cfg!(unix) {
            out.push(PathBuf::from(UNIX_BASE));
        }
        out.extend(fallback_base(std::env::temp_dir()));
        out
    }

    /// The base [`BASE_ENV`] names, which must be absolute: a relative one would name a different dir
    /// in a test that changes its working directory, and its drop would remove the wrong one.
    pub fn override_base(b: std::ffi::OsString) -> PathBuf {
        let b = PathBuf::from(b);
        assert!(
            b.is_absolute(),
            "{BASE_ENV}={:?} is not an absolute path: name the base dir from `/`",
            b.display()
        );
        b
    }

    /// Remove this dir and everything in it, also a tree a test left read-only, and also while a thread
    /// the test started still writes into it (`remove_dir_all` then fails with `ENOTEMPTY`): each failed
    /// round makes the tree writable and tries again, at most [`REMOVE_TRIES`] rounds 10 ms apart. What
    /// [`Drop`] does; for a dir that is never dropped (a `static`) at exit.
    pub fn remove(&self) {
        for round in 0..REMOVE_TRIES {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            Self::make_writable(&self.0);
            if round > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    /// A fresh dir for `tag` in `base`, or why `base` takes none.
    fn fresh_in(base: &Path, tag: &str) -> std::io::Result<PathBuf> {
        static N: AtomicU32 = AtomicU32::new(0);
        let pid = std::process::id();
        for _ in 0..1000 {
            let dir = base.join(format!(
                "ruse-{tag}-{pid}-{}",
                N.fetch_add(1, Ordering::Relaxed)
            ));
            match Self::create(&dir) {
                Ok(()) => return Ok(dir),
                // A leftover of an earlier process with this pid: never reuse it, take the next name.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("1000 names taken"))
    }

    /// `name` in this dir.
    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// `name` in this dir, written with `bytes`: its path.
    pub fn file(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let p = self.path(name);
        std::fs::write(&p, bytes).expect("write a test file");
        p
    }

    #[cfg(unix)]
    fn create(dir: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    }

    #[cfg(not(unix))]
    fn create(dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir(dir)
    }

    /// Make every directory under `dir` writable again, so a test that left one read-only (`chmod -w`)
    /// does not leave its tree behind.
    #[cfg(unix)]
    fn make_writable(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    Self::make_writable(&e.path());
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn make_writable(_: &Path) {}
}

/// The OS temp dir `dir` (`std::env::temp_dir()`) as a base, only when it is absolute (#2559):
/// `temp_dir` returns `TMPDIR` as it is, and a relative one names a different dir in a test that changes
/// its working directory, and its drop and the sweep would remove the wrong one ([`TestDir::override_base`]
/// refuses one for the same reason; here it is skipped, as `/tmp` comes first).
pub fn fallback_base(dir: PathBuf) -> Option<PathBuf> {
    dir.is_absolute().then_some(dir)
}

/// The pid in a [`TestDir`]'s name `ruse-{tag}-{pid}-{n}`, if `name` is one (`tag` non-empty; `pid` and
/// `n` decimal). The product's `'shelltemp'` dir, `ruse-shell-{pid}-{seq}-{hex}` (`shell/temp.rs`), can
/// read as one when its hex has no letter; its shape (`shell-` and digits before two more fields) is no
/// `TestDir`'s, so it is never taken for one: a live editor's dir in a shared `/tmp` is not swept.
pub fn test_dir_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("ruse-")?;
    let (rest, n) = rest.rsplit_once('-')?;
    let (tag, pid) = rest.rsplit_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let shelltemp = tag.strip_prefix("shell-").is_some_and(digits);
    if tag.is_empty() || shelltemp || !digits(n) || !digits(pid) {
        return None;
    }
    pid.parse().ok()
}

/// Remove the [`TestDir`]s in `base` that a killed run left (#2553): `TestDir`'s drop never runs on
/// SIGKILL, and a later run never reuses such a name, so the dir would stay on disk. A dir is removed only
/// when all hold: its name is a `TestDir`'s ([`test_dir_pid`]); it is a directory, not a link (its own
/// entry is not followed, and `remove_dir_all` follows no link inside it); this user owns it; its pid is
/// not this process's; and no process has that pid ([`proc_probe::gone_now`]: `EPERM` is another user's
/// live process). A pid reused since is a live process, and its dir stays until a later sweep.
/// The dirs removed, for the test that checks this.
#[cfg(unix)]
pub fn sweep_stale(base: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let mut removed = Vec::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return removed;
    };
    // SAFETY: getuid has no preconditions and cannot fail.
    let me = unsafe { libc::getuid() };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(test_dir_pid) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.uid() != me || pid == std::process::id() {
            continue;
        }
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            continue;
        };
        if proc_probe::gone_now(pid) {
            let dir = TestDir(e.path());
            dir.remove();
            if !dir.0.exists() {
                removed.push(dir.0.clone());
            }
            // Removed (or tried): its drop must not try again.
            std::mem::forget(dir);
        }
    }
    removed
}

/// No sweep where a dir's owner and pid cannot be checked.
#[cfg(not(unix))]
pub fn sweep_stale(_: &Path) -> Vec<PathBuf> {
    Vec::new()
}

/// A file of one test, alone in its own [`TestDir`]: it derefs to the file's path, and the directory goes
/// when it drops. For a test that needs one file, not a directory.
pub struct TestFile {
    path: PathBuf,
    _dir: TestDir,
}

impl TestFile {
    /// `name` in a fresh [`TestDir`] `tag`, written with `bytes`.
    pub fn new(tag: &str, name: &str, bytes: impl AsRef<[u8]>) -> TestFile {
        let dir = TestDir::new(tag);
        TestFile {
            path: dir.file(name, bytes),
            _dir: dir,
        }
    }

    /// `name` in a fresh [`TestDir`] `tag`, not created: for a file the test makes (a saved trace).
    pub fn unwritten(tag: &str, name: &str) -> TestFile {
        let dir = TestDir::new(tag);
        TestFile {
            path: dir.path(name),
            _dir: dir,
        }
    }
}

impl std::ops::Deref for TestFile {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TestFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<std::ffi::OsStr> for TestFile {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        self.remove();
    }
}
