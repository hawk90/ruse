//! What a test leaves behind: nothing (#2023, #2311). The one owner of two rules, shared by the lib's unit
//! tests (`crate::TestDir`), the integration tests (`support::TestDir`, or this file alone by `#[path]`) and
//! the benches:
//!
//! - **Every test scratch directory is a [`TestDir`].** Its path is fresh, short and removed on drop. The
//!   guard `apps/tui/tests/no_stray_scratch_dirs.rs` fails a test file that builds one by hand.
//! - **No test child outlives a killed test run.** A script that ignores SIGHUP (`trap '' HUP`) is not ended
//!   by the hangup a dead test's PTY gives it, and one on pipes gets no hangup at all, so a script that
//!   ignores SIGHUP or would loop forever waits with [`UNTIL_ORPHANED`] instead. The same guard fails one
//!   that does not.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A shell loop that runs while the process that started the shell lives, and ends at once (within one
/// 50 ms nap) when it dies, however it died: SIGKILL, a fail-fast abort, a step timeout (#2311). `$PPID` is
/// fixed when the shell starts, also in a `( … ) &` subshell, so it names the test process. `kill -0` is a
/// builtin, but `sleep` is `/bin/sleep`: each 50 ms round forks once, and only while the test runs.
///
/// For a script that ignores SIGHUP: the hangup of a dead test's PTY would end any other script, and a long
/// `sleep` it is waiting in would outlive the run. Put it where the script waits: `{UNTIL_ORPHANED}`.
pub const UNTIL_ORPHANED: &str = "while kill -0 $PPID 2>/dev/null; do sleep 0.05; done";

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

    /// The bases to try in turn: [`BASE_ENV`] alone when set, else `/tmp` then the OS temp dir.
    fn bases() -> Vec<PathBuf> {
        if let Some(b) = std::env::var_os(BASE_ENV) {
            return vec![Self::override_base(b)];
        }
        let mut out = Vec::new();
        if cfg!(unix) {
            out.push(PathBuf::from(UNIX_BASE));
        }
        out.push(std::env::temp_dir());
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
