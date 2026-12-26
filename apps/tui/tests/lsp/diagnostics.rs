//! Diagnostics are kept for every buffer and follow edits (#778 in #2330, RFC-0039 slice 4), through the
//! real binary on a PTY (#2412). The unit tests feed publishes and edits to the coordinator and its anchor
//! store; this one has a server publish for a buffer the editor does not show, then switches to it, edits
//! above the diagnostic and deletes its text, reading the `[E:n W:n]` count and `:diagnostics`.
//!
//! The scripted server (`tests/fixtures/lsp/scripted_server.py`, `--diagnose`) publishes only at a hover,
//! so the publish is timed by a key. Every wait is a hang guard ([`HANG_GUARD`]) on the screen or the
//! server's log.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// Every method the server read, in order (a line it is still writing is skipped).
fn methods(dir: &Scratch) -> Vec<String> {
    std::fs::read_to_string(dir.path("log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|m| m["method"].as_str().map(str::to_string))
        .collect()
}

/// Wait (a hang guard) until the screen satisfies `cond`; the screen.
fn screen_until(ed: &mut Editor, what: &str, cond: impl Fn(&str) -> bool) -> String {
    let ok = wait_until(HANG_GUARD, || cond(&ed.rows().join("\n")));
    let rows = ed.rows().join("\n");
    assert!(ok, "{what}:\n{rows}");
    rows
}

/// #778: a publish for `b.rs` while `a.rs` is shown is kept, so `b.rs` shows its error once focused with no
/// publish since; the diagnostic follows a line opened above it, and goes when its text is deleted.
#[test]
fn a_publish_for_a_hidden_buffer_is_kept_and_follows_its_edits() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    dir.file("b.rs", b"fn b() {}\n");
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = format!(
        "#!/bin/sh\nexec python3 '{}' --message-log log --diagnose\n",
        server.display()
    );
    let shim_path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let mut ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path, &trusted]);
    let opens = |dir: &Scratch| {
        methods(dir)
            .iter()
            .filter(|m| *m == "textDocument/didOpen")
            .count()
    };
    assert!(
        wait_until(HANG_GUARD, || opens(&dir) == 1),
        "a.rs was not opened"
    );
    ed.send(b":e b.rs\r");
    assert!(
        wait_until(HANG_GUARD, || opens(&dir) == 2),
        "b.rs was not opened"
    );
    ed.send(b":e a.rs\r");
    screen_until(&mut ed, "a.rs is shown", |s| {
        s.contains("a.rs") && !s.contains("b.rs")
    });

    // The hover's publishes (a.rs and b.rs) are read before its reply.
    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    ed.send(ESC.as_bytes());
    screen_until(&mut ed, "a.rs counts its error, the hover closed", |s| {
        s.contains("[E:1 W:0]") && !s.contains("HOVERMARK")
    });
    let published = methods(&dir).len();

    ed.send(b":e b.rs\r");
    screen_until(&mut ed, "b.rs keeps the publish made while hidden", |s| {
        s.contains("b.rs") && s.contains("[E:1 W:0]")
    });

    // A line opened above moves it to line 2.
    ed.send(format!("Oabove{ESC}").as_bytes());
    screen_until(&mut ed, "a line opened above", |s| {
        // The sign column marks the diagnostic's line.
        s.contains("above\nE fn b()") && s.contains("NORMAL")
    });
    let mark = ed.mark();
    ed.send(b":diagnostics\r");
    ed.wait_for_after_within(mark, "DIAGMARK", HANG_GUARD);
    screen_until(&mut ed, "the diagnostic moved to line 2", |s| {
        s.contains("2:1 [")
    });
    ed.send(ESC.as_bytes());
    screen_until(&mut ed, "the list closed", |s| !s.contains("DIAGMARK"));

    // Deleting its text drops it, with no publish since.
    ed.send(b"jdd");
    screen_until(&mut ed, "the diagnostic went with its text", |s| {
        !s.contains("[E:")
    });
    assert!(
        !methods(&dir)[published..]
            .iter()
            .any(|m| m == "textDocument/hover"),
        "no hover (so no publish) since: {:?}",
        methods(&dir)
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
