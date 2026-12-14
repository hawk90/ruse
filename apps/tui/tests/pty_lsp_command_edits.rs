//! A server edit that answers a code action's command is judged per file (#2256 in #2321): an unversioned
//! edit to a buffer the user changed after the command was sent is declined whole, through the real binary
//! on a PTY (#2412). The unit tests drive the coordinator's passes by hand (and split the edit from the
//! reply across passes, which only the ingest budget does); this one picks the action in the picker, types
//! between the command and its edit, and reads what the server was answered.
//!
//! The scripted server (`tests/fixtures/lsp/scripted_server.py`, `--command-edit`) holds the command until
//! the next hover and then sends its `workspace/applyEdit` (id `s1`) before the command's reply, so nothing
//! is timed by sleeps. The picker and the edit's report paint when the server's message wakes the loop, not
//! at the next timer (#2446): see [`wake_paint_bound`]. Every other wait is a hang guard ([`HANG_GUARD`]).

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// Moves the idle disk check (debug builds only, #2289) past [`HANG_GUARD`], so only the server's wake can
/// paint what its message brought.
const NO_IDLE_CHECK: &str = "RUSE_DEBUG_DISK_IDLE_MS=600000";

/// How long a paint driven by a server's message may take after the key that asked for it (#2446). In a
/// debug build [`NO_IDLE_CHECK`] removes the idle check, so nothing but the wake can paint and the bound is
/// only a hang guard. A release build ignores that variable and runs the disk check 4 s
/// (`persist::journal::IDLE`) after the last key, which would paint too: there the bound is the assertion,
/// a paint before that timer (as `pty_sched.rs` bounds a terminal's and a server's wake).
fn wake_paint_bound() -> Duration {
    if cfg!(debug_assertions) {
        HANG_GUARD
    } else {
        Duration::from_millis(3500)
    }
}

/// Every message the server read, in order (a line it is still writing is skipped).
fn log(dir: &Scratch) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.path("log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Run the code action's command, type `between` (Normal-mode keys, and a line they show) while it is in
/// flight, let the server send its edit, wait for the editor's `report` of it, and save. The client's
/// answer to the edit and the file written.
fn run_command(between: Option<(&str, &str)>, report: &str) -> (serde_json::Value, String) {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = format!(
        "#!/bin/sh\nexec python3 '{}' --message-log log --command-edit\n",
        server.display()
    );
    let shim_path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let mut ed = Editor::start_env(
        &dir,
        &[Path::new("a.rs")],
        &[&path, &trusted, NO_IDLE_CHECK],
    );
    let has = |method: &str| log(&dir).iter().any(|m| m["method"] == method);
    assert!(
        wait_until(HANG_GUARD, || has("textDocument/didOpen")),
        "the server never got didOpen"
    );

    // The picker opens after the frame that took the reply in: that frame asks for the next (#2446).
    let mark = ed.mark();
    let asked = Instant::now();
    ed.send(b":codeaction\r");
    ed.wait_for_after_within(mark, "FIXMARK", wake_paint_bound());
    let took = asked.elapsed();
    assert!(
        took < wake_paint_bound(),
        "the picker painted after {took:?}"
    );
    ed.send(b"\r");
    assert!(
        wait_until(HANG_GUARD, || has("workspace/executeCommand")),
        "the command was not sent: {:?}",
        log(&dir)
    );
    if let Some((keys, shown)) = between {
        ed.send(keys.as_bytes());
        let typed = wait_until(HANG_GUARD, || {
            let rows = ed.rows();
            rows.iter().any(|r| r.starts_with(shown))
                && rows.iter().any(|r| r.starts_with("NORMAL"))
        });
        assert!(typed, "{keys:?} was not typed:\n{}", ed.rows().join("\n"));
    }
    // The hover releases the edit; what the editor says of it is shown in the hover's place, as soon as
    // the edit is judged (#2446).
    let asked = Instant::now();
    ed.send(b"K");
    let answer = || log(&dir).into_iter().find(|m| m["id"] == "s1");
    assert!(
        wait_until(HANG_GUARD, || answer().is_some()),
        "the edit was not answered: {:?}",
        log(&dir)
    );
    let told = wait_until(wake_paint_bound(), || {
        ed.rows().iter().any(|r| r.contains(report))
    });
    let took = asked.elapsed();
    assert!(told, "no {report:?}:\n{}", ed.rows().join("\n"));
    assert!(
        took < wake_paint_bound(),
        "{report:?} painted after {took:?}"
    );
    // Past a hit-enter prompt, if the report needed one.
    ed.send(b"\r");
    let mark = ed.mark();
    ed.send(b":w\r");
    ed.wait_for_after_within(mark, "written", HANG_GUARD);
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
    let file = std::fs::read_to_string(dir.path("a.rs")).expect("a.rs");
    (answer().expect("answered")["result"].clone(), file)
}

/// The buffer is unchanged since the command was sent: the edit applies and the server is told so.
#[test]
fn a_commands_edit_applies_to_an_unchanged_buffer() {
    let (result, file) = run_command(None, "applied server edit");
    assert_eq!(result, serde_json::json!({"applied": true}));
    assert_eq!(file, "// fixed\nfn main() {}\n");
}

/// #2256: the user typed after the command was sent, so the edit (which names no version) is declined
/// whole, `applied: false` with a reason, and the buffer keeps only what the user typed.
#[test]
fn a_commands_unversioned_edit_to_a_buffer_changed_since_is_declined() {
    let (result, file) = run_command(
        Some((&format!("Otyped{ESC}"), "typed")),
        "declined a server edit: the buffer changed since the command",
    );
    assert_eq!(result["applied"], false, "{result}");
    assert!(
        result["failureReason"]
            .as_str()
            .is_some_and(|r| !r.is_empty()),
        "{result}"
    );
    assert_eq!(file, "typed\nfn main() {}\n");
}
