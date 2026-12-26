//! Library face of the `ruse-tui` crate — it owns the **entire** terminal frontend.
//!
//! The `ruse` binary (`main.rs`) is a one-line shim over [`run`]; all the real code (input engine, UI,
//! terminal lifecycle, persistence, recovery, the event loop) lives here. Keeping it in the library —
//! rather than under `main.rs` — means the parity harnesses (`tests/parity_compare.rs`,
//! `tests/emacs_parity_compare.rs`) and the criterion benches drive the *same* compiled modules the binary
//! runs, instead of a separately re-compiled copy. The load-bearing flow is unchanged:
//! `KeyEvent → input::InputEngine → ruse_core::Command → plan/commit → Effect → this frontend performs it`.

// D-041: diagnostics go through `tracing`, never the terminal. The only sanctioned stdout/stderr is the
// headless CLI (`app::cli`), which carries a scoped `allow` on each such function. A non-test `.unwrap()`
// is an unjustified panic (use `.expect("<why>")` or a `Result`); tests exempt via clippy.toml.
#![deny(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::disallowed_methods
)]
// INV-CHILD and INV-TXN (RFC-0049 R3): unit tests spawn, signal and reap their own children directly, and
// edit, undo and redo a bare `Document` directly; the lib pass still flags production code, where each
// sanctioned site carries its own `#[expect]`.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "INV-CHILD: unit tests spawn, signal and reap their own test children; INV-TXN: and edit a bare Document"
    )
)]

// Public surface: the binary entry (`run`) plus the modules the integration tests and benches import
// directly. Everything else is crate-internal.
// RFC-0039 R3: what each cache reports (`highlight`, `line_index` and the session's caches use it).
pub mod cache;
pub mod caps;
pub mod clipboard;
pub mod folds;
// #920: the crate-internal parsers' entry points for the `fuzz/` targets, built only by `cargo fuzz`.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzz_entry;
pub mod graphics;
// #895: a terminal-free session over the real key path, for tests (`Headless`).
pub mod headless;
pub mod highlight;
pub mod input;
pub mod keys;
pub mod line_index;
pub mod org;
pub mod persist;
pub mod screen;
// nvim's scroll commands over screen rows (#615).
pub(crate) mod scroll;
pub mod shell;

pub(crate) mod app;
// The anchor namespaces this frontend allocates (RFC-0040 R5, #942).
pub(crate) mod anchor_ns;
// CTRL-C during a long command: the terminal side of `ruse_core::interrupt` (#682, #898).
pub(crate) mod breakcheck;
// INV-CHILD's sanctioned child path (RFC-0049): the spawn policy (environment, signals), the teardown
// (`reap`) and the clippy gate's canaries (#2468, #2470).
pub mod child;
// Stable error codes: the TUI table (D-082).
pub(crate) mod codes;
pub(crate) mod config;
// The debug build's `RUSE_DEBUG_*_MS` duration overrides (#2405).
pub(crate) mod debug_env;
pub(crate) mod health;
// The image files a document names, read only when regular and once per change (F-031, #1920).
pub(crate) mod image_files;
pub(crate) mod image_format;
pub(crate) mod indent;
pub(crate) mod log;
// One `publishDiagnostics`: its dispatch on the loop and its conversion on the worker pool, for the
// `lsp_dispatch` bench only (RFC-0038 slice 2, #2246).
#[doc(hidden)]
pub use lsp::client::convert_diagnostics as lsp_convert_diagnostics;
#[doc(hidden)]
pub use lsp::client::dispatch_diagnostics as lsp_dispatch_diagnostics;
// One reply's dispatch on the loop and a completion reply's parse, for the same bench (#2252).
#[doc(hidden)]
pub use app::lsp_coordinator::open_menu_for_bench as lsp_open_completion_menu;
#[doc(hidden)]
pub use lsp::client::dispatch_reply as lsp_dispatch_reply;
#[doc(hidden)]
pub use lsp::protocol::parse_completion as lsp_parse_completion;
// F-014 built-in LSP client + normalized diagnostics model (slice 1) — cross-platform (stdio pipes).
pub(crate) mod lsp;
// F-011 PTY-backed terminal buffer (slice 1) — unix-only (a PTY via `libc`); other targets stub `:terminal`.
#[cfg(unix)]
pub(crate) mod pty;
pub(crate) mod recover;
// F-017 remote runtime (slice 1): client↔agent transport foundation — a versioned, capability-negotiated
// framed protocol over a `ruse agent` subprocess (local pipe today; SSH later). Structurally mirrors `lsp/`.
pub mod remote;
// C-SCHEDULER (D-079, RFC-0038): lanes, the wake-up and the shared per-pass ingest budget.
pub(crate) mod sched;
// SIGTERM / SIGHUP: journal unsaved work, restore the terminal, exit with the signal's status (#857).
pub(crate) mod signals;
#[cfg(unix)]
pub(crate) mod term_buffer;
// The Terminal-Normal snapshot's text, for the `term_snapshot` bench only (#1898).
#[cfg(unix)]
#[doc(hidden)]
pub use term_buffer::snapshot_text as term_snapshot_text;
// Public for the PTY harness, which reads the editor's own screen through it (#1222).
#[cfg(unix)]
pub mod term_grid;
pub(crate) mod terminal;
// Workspace trust (INV-TRUST-1, D-058): gates language-server spawning until the user trusts the workspace.
pub(crate) mod trust;
pub(crate) mod ui;
pub(crate) mod viewport;

pub use app::cli::run;

/// Two lowercase hex digits per byte (an empty input is empty): the hashes in the trust records and the
/// journal names. The twin of `ruse_core`'s crate-private `command::hex_lower` (#1511).
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// A test's scratch directory (#1366, #2023), and the wait a test script that ignores SIGHUP uses so it
/// dies with a killed test run (#2311): one helper for the unit tests, the integration tests and the
/// benches (`tests/support/hygiene.rs`).
#[cfg(test)]
#[allow(
    dead_code,
    reason = "the shared test hygiene module: unit tests use some of it (not TestFile)"
)]
#[path = "../tests/support/hygiene.rs"]
mod hygiene;
#[cfg(all(test, unix))]
pub(crate) use hygiene::{detached, output_tethered, spawn_tethered};
#[cfg(test)]
pub(crate) use hygiene::{TestDir, ALIVE, UNTIL_ORPHANED};
// The tests' liveness bound and process probes (`tests/support/proc_probe.rs`, #2807), which hygiene loads.
#[cfg(all(test, unix))]
pub(crate) use hygiene::proc_probe::{
    assert_copy_ran, gone_now, gone_within, test_copy, thread_cpu, threads,
};
#[cfg(test)]
pub(crate) use hygiene::proc_probe::{assert_shutdown_then_exit, wait_until, HANG_GUARD};

/// The one builder of `sh`-scripted fake language servers (#2547, #2529): read before reply, the same under
/// dash and bash, no wait past the test (`tests/support/fake_lsp.rs`).
#[cfg(all(test, unix))]
#[allow(
    dead_code,
    reason = "the shared fake-server module: `file` is for the PTY tests' server files"
)]
#[path = "../tests/support/fake_lsp.rs"]
mod fake_lsp;
#[cfg(all(test, unix))]
pub(crate) use fake_lsp::FakeServer;

/// `n` proptest cases, scaled by `RUSE_PROPTEST_SCALE` (`crates/core/tests/common/proptest_cases.rs`).
#[cfg(test)]
#[allow(
    dead_code,
    reason = "shared test support: unit tests use `cases`, integration tests `beside`"
)]
#[path = "../../../crates/core/tests/common/proptest_cases.rs"]
mod proptest_cases;
#[cfg(test)]
pub(crate) use proptest_cases::cases as test_cases;

#[cfg(all(test, unix))]
mod tests {
    //! The shared test hygiene helper (`tests/support/hygiene.rs`, #2023, #2311): a `TestDir` is fresh, short
    //! and removed whatever a test left in it, and `UNTIL_ORPHANED` ends when the process that started it dies.

    use std::os::unix::fs::PermissionsExt;

    use crate::{TestDir, HANG_GUARD, UNTIL_ORPHANED};

    /// #2199, #2000: a leftover of an earlier run whose process had this pid is never reused, whatever it
    /// holds: the next free name is taken. Leftovers are planted at the names this process's next dirs would
    /// take (the counter is per process, so an earlier dir's name shows where it stands).
    #[test]
    fn a_leftover_with_the_same_name_is_never_reused() {
        let probe = TestDir::new("fresh");
        let name = probe.file_name().unwrap().to_string_lossy().into_owned();
        let (stem, n) = name.rsplit_once('-').expect("ruse-fresh-{pid}-{n}");
        let n: u64 = n.parse().expect("a counter");
        let base = probe.parent().unwrap().to_path_buf();
        // Other tests of this binary take names too: plant leftovers past where they reach, fewer than the
        // names `TestDir::new` tries. A name a parallel test took first is skipped: only what this test made
        // is a leftover, and it goes when `Planted` drops, also on a failure.
        struct Planted(Vec<std::path::PathBuf>);
        impl Drop for Planted {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = std::fs::remove_dir_all(p);
                }
            }
        }
        let planted = Planted(
            (n + 1..n + 500)
                .map(|k| base.join(format!("{stem}-{k}")))
                .filter(|p| std::fs::create_dir(p).is_ok())
                .collect(),
        );
        for p in &planted.0 {
            std::fs::write(p.join("stale"), b"an earlier run's file").expect("plant a file");
        }
        let dir = TestDir::new("fresh");
        assert!(
            !planted.0.iter().any(|p| p == &dir.to_path_buf()),
            "{} is a leftover",
            dir.display()
        );
        assert_eq!(
            std::fs::read_dir(&*dir).expect("list").count(),
            0,
            "{} holds an earlier run's files",
            dir.display()
        );
    }

    /// #2000: a tree a test left read-only goes with its `TestDir` all the same.
    #[test]
    fn a_read_only_tree_is_removed_on_drop() {
        let dir = TestDir::new("read-only");
        let sub = dir.path("sub");
        std::fs::create_dir(&sub).expect("sub");
        std::fs::write(sub.join("f"), b"x").expect("file");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let path = dir.to_path_buf();
        drop(dir);
        assert!(!path.exists(), "{} stayed", path.display());
    }

    /// A symlink in a tree whose removal needs the read-only retry is not followed: the retry makes only
    /// the tree's own dirs writable, never what a link points at outside it (review round 1, #2023).
    #[test]
    fn the_read_only_retry_never_follows_a_link_out() {
        let outside = TestDir::new("outside");
        let kept = outside.file("kept", b"keep");
        std::fs::set_permissions(&*outside, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let dir = TestDir::new("link-out");
        let sub = dir.path("sub");
        std::fs::create_dir(&sub).expect("sub");
        std::os::unix::fs::symlink(&*outside, sub.join("link")).expect("symlink");
        // Read-only, so the first removal fails and the retry walks the tree.
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let path = dir.to_path_buf();
        drop(dir);
        assert!(!path.exists(), "{} stayed", path.display());
        let mode = std::fs::metadata(&*outside)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o500,
            "the retry changed a linked dir outside the tree: {mode:o}"
        );
        assert_eq!(std::fs::read(&kept).expect("read"), b"keep");
    }

    /// #2498: with the longest tag the path leaves room in `sun_path` (104 bytes on macOS) for a socket name,
    /// whatever `$TMPDIR` the environment sets, and it is owner-only. Under `/tmp` it is at most 61 bytes;
    /// under the fallback or an override, [`super::hygiene::MAX_PATH`] (review round 2).
    #[test]
    fn a_test_dir_is_short_and_owner_only() {
        let dir = TestDir::new(&"t".repeat(32));
        let len = dir.as_os_str().len();
        assert!(len <= super::hygiene::MAX_PATH, "{}", dir.display());
        if dir.parent() == Some(std::path::Path::new(super::hygiene::UNIX_BASE)) {
            assert!(len <= 61, "{}", dir.display());
        }
        let mode = std::fs::metadata(&*dir).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{mode:o}");
    }

    /// A relative `RUSE_TEST_TMP` is refused, not taken against whatever the working directory is
    /// (review round 2); an absolute one is the base.
    #[test]
    #[should_panic(expected = "is not an absolute path")]
    fn a_relative_base_override_is_refused() {
        super::hygiene::TestDir::override_base("scratch".into());
    }

    #[test]
    fn an_absolute_base_override_is_the_base() {
        assert_eq!(
            super::hygiene::TestDir::override_base("/var/t".into()),
            std::path::Path::new("/var/t")
        );
    }

    /// #2311: a script waiting with `UNTIL_ORPHANED` ends once the process that started it is gone, as a
    /// test's child does when the test is killed. Its parent here is a shell that starts it and exits at
    /// once; the end is waited for by its event (the pid is gone), never slept for.
    #[test]
    fn until_orphaned_ends_when_its_parent_dies() {
        let inner = format!("trap '' HUP; {UNTIL_ORPHANED}");
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "sh -c \"$1\" </dev/null >/dev/null 2>&1 & echo $!",
                "sh",
                &inner,
            ])
            .output()
            .expect("run the parent shell");
        let pid: libc::pid_t = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("the waiter's pid");
        let alive = !crate::gone_within(pid, HANG_GUARD);
        if alive {
            // SAFETY: `pid` is this test's own grandchild; do not leak it past a failure.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "the waiter outlived its parent");
    }

    /// #2807: a pid is gone only when `kill(pid, 0)` fails with ESRCH. Pid 1 runs (another user's process
    /// answers EPERM to a test that is not root), a zombie still has its pid, and a reaped child is gone.
    #[test]
    fn a_pid_is_gone_only_when_no_process_has_it() {
        assert!(!crate::gone_now(1), "pid 1 is alive, whoever owns it");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn sh");
        let pid = libc::pid_t::try_from(child.id()).expect("the pid fits");
        // SAFETY: an all-zero siginfo_t is a valid out-value; WNOWAIT leaves the exited child unreaped.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid, writable siginfo_t; `pid` is this test's own child.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::id_t::try_from(pid).expect("a positive pid"),
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(rc, 0, "waitid");
        assert!(!crate::gone_now(pid), "a zombie still has its pid");
        child.wait().expect("reap sh");
        assert!(crate::gone_now(pid), "a reaped child is gone");
    }

    /// #2820: a copy of this binary runs the test its `module_path!()`-derived name gives, and a name no
    /// test has runs 0 tests and still exits 0, which only the count catches.
    #[test]
    fn a_test_copy_runs_its_named_test_and_counts_it() {
        assert_eq!(
            super::hygiene::proc_probe::test_name("ruse_tui::a::b", "t"),
            "a::b::t"
        );
        assert_eq!(
            super::hygiene::proc_probe::test_name("pty_tty_reader", "t"),
            "t"
        );
        let probe = "a_pid_is_gone_only_when_no_process_has_it";
        let out = crate::output_tethered(&mut crate::test_copy(module_path!(), &[probe]))
            .expect("the copy");
        crate::assert_copy_ran(&out, 1, "the derived name");
        let stale =
            crate::output_tethered(&mut crate::test_copy("ruse_tui::tests", &["no_such_test"]))
                .expect("the copy");
        assert!(stale.status.success(), "a copy that ran nothing exits 0");
        assert_eq!(
            super::hygiene::proc_probe::passed(&String::from_utf8_lossy(&stale.stdout)),
            Some(0)
        );
    }
}
