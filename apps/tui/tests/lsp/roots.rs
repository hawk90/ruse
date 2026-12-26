//! Where a language server is rooted and which files it is given, through the real binary on a PTY
//! (#2412): the workspace folders `initialize` announces and the crate roots added before a `didOpen`
//! (#2334, RFC-0045 slice 1), and dependency sources served by the running server (#2385, RFC-0045 slice
//! 2). The unit tests run the walk on a fake probe and the coordinator with injected `Libraries`; these run
//! the binary's own startup: its working directory, its environment (`CARGO_HOME`) and its trusted roots.
//!
//! The scripted server (`tests/fixtures/lsp/scripted_server.py`) logs every message it reads
//! (`--message-log`). Every wait is a hang guard ([`HANG_GUARD`]) on that log or on screen text.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use support::{wait_until, Editor, Scratch, HANG_GUARD};

/// Install the scripted server, run with `server_args` and `--message-log log`, as `rust-analyzer` in
/// `dir/bin`; each start appends a line to `dir/spawns`. The child's `PATH`, and its trust of `dir`.
fn install(dir: &Scratch, server_args: &str) -> (String, String) {
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = format!(
        "#!/bin/sh\necho $$ >> spawns\nexec python3 '{}' --message-log log {server_args}\n",
        server.display()
    );
    let shim_path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    (
        format!("PATH={}:/usr/bin:/bin", dir.path("bin").display()),
        format!("RUSE_TRUSTED_WORKSPACES={}", root.display()),
    )
}

/// Every message the server read, in order (a line it is still writing is skipped).
fn log(dir: &Scratch) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.path("log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The messages of `method` the server read.
fn of(dir: &Scratch, method: &str) -> Vec<serde_json::Value> {
    log(dir)
        .into_iter()
        .filter(|m| m["method"] == method)
        .collect()
}

/// The `file://` URI of `path` (no character in the scratch paths needs escaping).
fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Write a crate `name` with `src/lib.rs` under `dir`.
fn krate(dir: &Scratch, name: &str) {
    std::fs::create_dir_all(dir.path(&format!("{name}/src"))).expect("crate dir");
    dir.file(
        &format!("{name}/Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n").as_bytes(),
    );
    dir.file(&format!("{name}/src/lib.rs"), b"pub fn f() {}\n");
}

/// #2334: `initialize` roots rust-analyzer at the canonical working directory and also announces the
/// crate of the file that started it; a file of another crate gets its crate added as a folder before
/// its `didOpen`, and the working directory is never added twice.
#[test]
fn initialize_announces_the_cwd_and_a_crate_and_a_second_crate_is_added_before_its_didopen() {
    let dir = Scratch::new();
    krate(&dir, "one");
    krate(&dir, "two");
    let (path, trusted) = install(&dir, "--folders");
    let mut ed = Editor::start_env(&dir, &[Path::new("one/src/lib.rs")], &[&path, &trusted]);
    assert!(
        wait_until(HANG_GUARD, || of(&dir, "textDocument/didOpen").len() == 1),
        "the server never got didOpen: {:?}",
        log(&dir)
    );
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let init = &of(&dir, "initialize")[0]["params"];
    assert_eq!(init["rootUri"], uri(&root), "{init}");
    let folders: Vec<&str> = init["workspaceFolders"]
        .as_array()
        .expect("workspaceFolders")
        .iter()
        .filter_map(|f| f["uri"].as_str())
        .collect();
    assert_eq!(folders, [uri(&root), uri(&root.join("one"))], "{init}");

    ed.send(b":e two/src/lib.rs\r");
    assert!(
        wait_until(HANG_GUARD, || of(&dir, "textDocument/didOpen").len() == 2),
        "the second file was not opened: {:?}",
        log(&dir)
    );
    let order: Vec<String> = log(&dir)
        .iter()
        .filter_map(|m| m["method"].as_str().map(str::to_string))
        .filter(|m| m == "workspace/didChangeWorkspaceFolders" || m == "textDocument/didOpen")
        .collect();
    assert_eq!(
        order,
        [
            "textDocument/didOpen",
            "workspace/didChangeWorkspaceFolders",
            "textDocument/didOpen"
        ]
    );
    let change = &of(&dir, "workspace/didChangeWorkspaceFolders")[0]["params"]["event"];
    assert_eq!(
        change["added"][0]["uri"],
        uri(&root.join("two")),
        "{change}"
    );
    assert_eq!(change["removed"], serde_json::json!([]), "{change}");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// A dependency source in a Cargo registry outside the workspace: `CARGO_HOME` is a scratch directory of
/// its own, holding `registry/src/index/dep-1.0.0/src/lib.rs`. The editor's environment for it, and the
/// file's canonical path.
fn registry(cache: &Scratch) -> (String, PathBuf) {
    std::fs::create_dir_all(cache.path("registry/src/index/dep-1.0.0/src")).expect("registry");
    let file = cache.file(
        "registry/src/index/dep-1.0.0/src/lib.rs",
        b"pub fn dep() {}\n",
    );
    let home = std::fs::canonicalize(cache.path("")).expect("canonical");
    (
        format!("CARGO_HOME={}", home.display()),
        std::fs::canonicalize(file).expect("canonical"),
    )
}

/// #2329: a file under `$CARGO_HOME/registry`, outside every trusted root, is given to the rust-analyzer
/// already running (one `didOpen`, no second start) and a hover on it is answered; the trust filter would
/// refuse it as outside the workspace without the library locations ruse reads from its environment.
#[test]
fn a_registry_file_goes_to_the_running_server() {
    let dir = Scratch::new();
    let cache = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let (path, trusted) = install(&dir, "");
    let (cargo_home, dep) = registry(&cache);
    let mut ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path, &trusted, &cargo_home]);
    assert!(
        wait_until(HANG_GUARD, || of(&dir, "textDocument/didOpen").len() == 1),
        "the server never got didOpen: {:?}",
        log(&dir)
    );

    ed.send(format!(":e {}\r", dep.display()).as_bytes());
    assert!(
        wait_until(HANG_GUARD, || of(&dir, "textDocument/didOpen").len() == 2),
        "the registry file was not given to the running server: {:?}",
        log(&dir)
    );
    let opened = &of(&dir, "textDocument/didOpen")[1]["params"]["textDocument"];
    assert_eq!(opened["uri"], uri(&dep), "{opened}");
    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    let spawns = std::fs::read_to_string(dir.path("spawns")).unwrap_or_default();
    assert_eq!(spawns.lines().count(), 1, "a second server started");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// #2329: a registry file alone starts no server, and an LSP command on it (`:references`) says why.
#[test]
fn a_registry_file_alone_starts_no_server() {
    let dir = Scratch::new();
    let cache = Scratch::new();
    let (path, trusted) = install(&dir, "");
    let (cargo_home, dep) = registry(&cache);
    let mut ed = Editor::start_env(&dir, &[dep.as_path()], &[&path, &trusted, &cargo_home]);
    let mark = ed.mark();
    ed.send(b":references\r");
    ed.wait_for_after_within(mark, "a library file is served only by", HANG_GUARD);
    assert!(
        !dir.path("spawns").exists(),
        "a library file started a server"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
