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
// INV-CHILD (RFC-0049 R3): unit tests spawn, signal and reap their own children directly; the lib pass
// still flags production code, where each sanctioned site carries its own `#[expect]`.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "INV-CHILD: unit tests spawn, signal and reap their own test children"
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
// INV-CHILD's sanctioned child path (RFC-0049): today the clippy gate's canaries (#2468).
pub(crate) mod child;
// The environment every spawned child starts with, by child class, built in one place (#1934).
pub(crate) mod child_env;
// Every spawned child starts with default signal dispositions and an empty mask (#1796, #1819).
pub(crate) mod child_signals;
// Stable error codes: the TUI table (D-082).
pub(crate) mod codes;
pub(crate) mod config;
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
// Ending a child process: wait, signal, kill and reap, on the caller's thread or the reaper's (#1774).
#[cfg(unix)]
pub(crate) mod reap;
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

/// The CPU time the calling thread has used so far: what a test bounds to check work is cheap, since a
/// loaded machine stretches wall time but barely this (#2297).
#[cfg(test)]
pub(crate) fn thread_cpu() -> std::time::Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(ts.tv_nsec).unwrap_or(0);
    std::time::Duration::new(secs, nanos)
}

/// A temp dir of one test: empty when made and removed when dropped, so no later run, even one whose
/// process gets the same pid, sees its files (#1366). It derefs to its [`Path`](std::path::Path).
#[cfg(test)]
pub(crate) struct TestDir(std::path::PathBuf);

#[cfg(test)]
impl TestDir {
    /// A fresh `ruse-{tag}-{pid}-{n}` under the OS temp dir.
    pub(crate) fn new(tag: &str) -> TestDir {
        Self::new_in(&std::env::temp_dir(), tag)
    }

    /// A fresh `/tmp/ruse-{tag}-{pid}-{n}`: for a path whose length is bounded, such as a UNIX socket's
    /// (`sun_path`: 104 bytes on macOS, 108 on Linux), which a dir under TMPDIR, as long as the environment
    /// makes it, can exceed (#2498). The pid and a per-process counter make the name unique across the
    /// test threads of one process and across processes, so parallel tests never share it.
    #[cfg(unix)]
    pub(crate) fn short(tag: &str) -> TestDir {
        Self::new_in(std::path::Path::new("/tmp"), tag)
    }

    fn new_in(base: &std::path::Path, tag: &str) -> TestDir {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = base.join(format!(
            "ruse-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("create the test dir");
        TestDir(d)
    }
}

#[cfg(test)]
impl std::ops::Deref for TestDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TestDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `n` proptest cases, scaled by `RUSE_PROPTEST_SCALE` for the scheduled deep tier (#920), with the reject
/// budget scaled alike so a filtering test does not abort a long run.
#[cfg(test)]
pub(crate) fn test_cases(n: u32) -> proptest::prelude::ProptestConfig {
    let scale = std::env::var("RUSE_PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let base = proptest::prelude::ProptestConfig::default();
    proptest::prelude::ProptestConfig {
        cases: n.saturating_mul(scale),
        max_global_rejects: base.max_global_rejects.saturating_mul(scale),
        ..base
    }
}
