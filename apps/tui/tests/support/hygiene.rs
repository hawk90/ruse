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
/// builtin, so a wait costs no fork per round.
///
/// For a script that ignores SIGHUP: the hangup of a dead test's PTY would end any other script, and a long
/// `sleep` it is waiting in would outlive the run. Put it where the script waits: `{UNTIL_ORPHANED}`.
pub const UNTIL_ORPHANED: &str = "while kill -0 $PPID 2>/dev/null; do sleep 0.05; done";

/// The longest tag [`TestDir::new`] takes: the path is then at most 61 bytes (`/tmp/ruse-`, the tag, a
/// 7-digit pid, a 10-digit counter), so a socket a test binds in it fits `sun_path` (104 bytes on macOS,
/// 108 on Linux) with 43 bytes to spare.
const MAX_TAG: usize = 32;

/// A test's scratch directory: fresh when made and removed (also a read-only tree) when dropped. It derefs
/// to its [`Path`].
///
/// - **Fresh.** `ruse-{tag}-{pid}-{n}`, `n` a per-process counter, made by `create_dir`, which fails on a
///   leftover of an earlier run whose process had the same pid (#2199, #2000); the next `n` is tried then.
///   So two tests, two threads or two processes never share one, and none starts with another's files.
/// - **Short.** Under `/tmp` on Unix, not under `$TMPDIR`, whose length is the environment's (#2498): the
///   path fits `sun_path`, and a prompt or `:ls` line that shows it is as wide in every environment.
/// - **Owner-only** (`0700`) on Unix, as the base is shared.
pub struct TestDir(PathBuf);

impl TestDir {
    /// A fresh `/tmp/ruse-{tag}-{pid}-{n}` (the OS temp dir off Unix). `tag` names the test, at most
    /// [`MAX_TAG`] bytes.
    pub fn new(tag: &str) -> TestDir {
        assert!(
            tag.len() <= MAX_TAG && !tag.contains('/'),
            "a TestDir tag is a short name: {tag:?}"
        );
        static N: AtomicU32 = AtomicU32::new(0);
        let base = Self::base();
        let pid = std::process::id();
        for _ in 0..1000 {
            let dir = base.join(format!(
                "ruse-{tag}-{pid}-{}",
                N.fetch_add(1, Ordering::Relaxed)
            ));
            match Self::create(&dir) {
                Ok(()) => return TestDir(dir),
                // A leftover of an earlier process with this pid: never reuse it, take the next name.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create the test dir {}: {e}", dir.display()),
            }
        }
        panic!("no fresh test dir under {} for {tag:?}", base.display());
    }

    /// The same as [`TestDir::new`]: every test dir is short since #2023. Kept for callers in files another
    /// open change owns (`persist/atomic/tests.rs`).
    pub fn short(tag: &str) -> TestDir {
        Self::new(tag)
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
    fn base() -> PathBuf {
        PathBuf::from("/tmp")
    }

    #[cfg(not(unix))]
    fn base() -> PathBuf {
        std::env::temp_dir()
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
        if std::fs::remove_dir_all(&self.0).is_err() && self.0.exists() {
            Self::make_writable(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
