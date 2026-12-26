//! INV-REPAINT (RFC-0049 slice 2, #2469): what a step after the paint changes reaches the screen at once,
//! with no key, wake or timer after the one that brought it. Through the real binary on a PTY, against the
//! scripted language server (`tests/fixtures/lsp/scripted_server.py`, installed as `rust-analyzer`).
//!
//! A server's message wakes the loop; the pass that ingests it paints, and only then does `post_render`
//! apply what was left for after render (a server's edit, the references picker). Unless the loop runs
//! another pass on the `Repaint` it returns, that change waits for the next key or timer (#2446).
//!
//! [`NO_IDLE_CHECK`] moves the only idle timer away, so without the repaint nothing paints at all and the
//! bound is only a hang guard. A release build ignores that variable and runs its idle disk check 4 s after
//! the last key, which paints too; a wall-clock race against that timer is no proof (#2297), so these tests
//! run in debug builds only.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

/// Moves the idle disk check (debug builds only, #2289) past [`HANG_GUARD`], so only the repaint can paint
/// what the post-render changed.
const NO_IDLE_CHECK: &str = "RUSE_DEBUG_DISK_IDLE_MS=600000";

/// Start ruse on `a.rs` (`text`) in a trusted scratch workspace whose `rust-analyzer` is the scripted
/// server run with `args`, logging every message it reads to `log`; returned once the server has the
/// `didOpen` (the client sends it only after it read the `initialize` reply).
fn start(text: &str, args: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", text.as_bytes());
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = format!(
        "#!/bin/sh\nexec python3 '{}' --message-log log {args}\n",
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
    let opened = wait_until(HANG_GUARD, || {
        std::fs::read(dir.path("log"))
            .is_ok_and(|b| support::contains(&b, b"\"textDocument/didOpen\""))
    });
    assert!(
        opened,
        "the server never got didOpen:\n{}",
        ed.rows().join("\n")
    );
    ed.settle();
    (dir, ed)
}

/// A server's unsolicited `workspace/applyEdit`, sent with no key typed and no request in flight, is
/// declined after the paint of the pass that took it in; the status saying so is painted by the next pass
/// at once.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn a_server_edit_declined_after_the_paint_is_painted_without_a_key() {
    let (dir, mut ed) = start("fn main() {}\n", "--push-edit-on go");
    let mark = ed.mark();
    dir.file("go", b"");
    ed.wait_for_after_within(
        mark,
        "declined a server edit: no command you ran is pending",
        HANG_GUARD,
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// `:references`' picker opens after the paint of the pass that ingested the reply; it is painted by the
/// next pass at once, with no other key. Not a deterministic gate for the picker step: another wake (the
/// server reader's, landing after the ingest took its message) can run that pass too, and an independent
/// review saw the mutant that drops the step's `Now` pass 2 runs of 4. The gate is the unit test
/// `a_picker_opened_after_the_paint_asks_for_another_pass` (`app/session.rs`).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn the_references_picker_is_painted_without_another_key() {
    let (_dir, mut ed) = start("fn foo() {}\n    foo();\n", "");
    let mark = ed.mark();
    ed.send(b":references\r");
    ed.wait_for_after_within(mark, "a.rs:2:5: foo();", HANG_GUARD);
    ed.send(b"\x1b");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// A hover's reply is taken in by the ingest inside the frame's gather. The gather reads what it paints
/// after that ingest, so the pass the reply wakes paints the panel, with no further key (the panel was read
/// before the ingest and waited for the next key or timer).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn a_hover_is_painted_by_the_pass_that_takes_it_in() {
    let (_dir, mut ed) = start("fn foo() {}\n", "");
    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    ed.send(b"\x1b");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// Diagnostics a server publishes while it answers a hover arrive through the ingest of a later pass
/// (the worker pool converts them), after that pass laid its windows out: the window's sign column was
/// not counted, and the `E` sign waited for the next key. The ingest reports the stale layout, and the next
/// pass paints the sign. Under the hover panel the status line is hidden, so the sign is what shows.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn a_sign_column_the_ingest_brings_is_painted_without_a_key() {
    let (_dir, mut ed) = start("fn foo() {}\n", "--diagnose");
    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    let signed = wait_until(HANG_GUARD, || {
        ed.rows().iter().any(|r| r.starts_with("E fn foo() {}"))
    });
    assert!(signed, "no sign:\n{}", ed.rows().join("\n"));
    ed.send(b"\x1b");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// Output that reaches a terminal in Terminal-Normal is taken into its lines before the layout
/// (`refresh_terminal_lines`), but the output arrives in the gather's ingest, after it. The ingest reports
/// the shown terminal whose grid changed, and the next pass takes the output in and paints it, with no key.
/// The output waits for a file the test creates once Terminal-Normal shows, so it arrives there by order,
/// not because a `sleep 2` outlasted the mode switch (#2297).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn terminal_normal_output_is_painted_without_a_key() {
    let dir = Scratch::new();
    let mut ed = Editor::start_env(&dir, &[], &[NO_IDLE_CHECK]);
    ed.keys_then_wait_for(":terminal\r", "$");
    // The typed line echoes `ruse_$((6*7))`; only the shell's output reads `ruse_42`. CTRL-\ CTRL-N right
    // behind it: Terminal-Normal, its lines taken from the grid while the shell waits for `go`.
    ed.send(b"until [ -e go ]; do sleep 0.05; done; echo ruse_$((6*7))\r\x1c\x0e");
    let typed = wait_until(HANG_GUARD, || {
        ed.rows().iter().any(|r| r.contains("echo ruse_$((6*7))"))
    });
    assert!(typed, "the line was not typed:\n{}", ed.rows().join("\n"));
    let normal = wait_until(HANG_GUARD, || {
        ed.rows().iter().any(|r| r.starts_with("T-NORMAL  "))
    });
    assert!(normal, "no Terminal-Normal:\n{}", ed.rows().join("\n"));
    dir.file("go", b"");
    let shown = wait_until(HANG_GUARD, || {
        ed.rows().iter().any(|r| r.contains("ruse_42"))
    });
    assert!(shown, "not painted:\n{}", ed.rows().join("\n"));
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
