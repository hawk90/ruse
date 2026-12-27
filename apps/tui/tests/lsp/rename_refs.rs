//! End-to-end checks of `:references`' source-preview rows and `:rename`'s name prompt (#1019) against the
//! scripted language server (`tests/fixtures/lsp/scripted_server.py`, installed as `rust-analyzer` on the
//! child's `PATH`), through the real binary on a PTY.
//!
//! As in `pty_lsp_completion.rs`, keys go out with [`Editor::send`] and the test synchronizes on screen
//! text, never on quiet output.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// Start ruse on `a.rs` (holding `text`, `b.rs` holding `sibling`) in a trusted scratch workspace whose
/// `rust-analyzer` is the scripted server.
fn start(text: &str, sibling: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", text.as_bytes());
    dir.file("b.rs", sibling.as_bytes());
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let bin = dir.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("rust-analyzer");
    std::fs::write(
        &shim,
        format!("#!/bin/sh\nexec python3 '{}'\n", server.display()),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = std::fs::canonicalize(dir.path("")).unwrap();
    let path_env = format!("PATH={}:/usr/bin:/bin", bin.display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path_env, &trust_env]);
    (dir, ed)
}

/// Send `keys`, then wait until a screen row shows `text`; return the rows.
fn type_until(ed: &mut Editor, keys: &str, text: &str) -> Vec<String> {
    ed.send(keys.as_bytes());
    ed.wait_for_row(text)
}

/// Wait until the server has answered `initialize`: a hover shows its text only then. Without the wait,
/// an Insert edit typed while the server was still starting sometimes left the `:references` after it
/// dropped as stale (`references discarded: …`), so the tests start from a running server.
fn wait_ready(ed: &mut Editor) {
    type_until(ed, "K", "HOVERMARK");
}

/// #1019: each references row shows the source line after the position, as nvim's quickfix entry
/// carries it: from the open buffer (with an unsaved edit) and from a file on disk that is not open.
#[test]
fn references_rows_show_the_source_line() {
    let (_dir, mut ed) = start("fn foo() {}\n    foo();\n", "use a::foo;\n");
    wait_ready(&mut ed);
    // An unsaved edit on line 1 shows in its row: the buffer is the source, not the file.
    type_until(&mut ed, "Aedited", "INSERT");
    type_until(&mut ed, ESC, "NORMAL");
    let rows = type_until(&mut ed, ":references\r", "a.rs:2:5: foo();").join("\n");
    assert!(rows.contains("a.rs:1:4: fn foo() {}edited"), "{rows}");
    assert!(rows.contains("b.rs:1:8: use a::foo;"), "{rows}");
    ed.send(format!("{ESC}:qa!\r").as_bytes());
    assert_eq!(ed.exit_status(), 0);
}

/// #1019: `:rename` with no name asks `New Name: ` with the word under the cursor as the default, as
/// nvim's `vim.lsp.buf.rename()` does; the answer is the new name. `<Esc>` at the prompt renames nothing.
#[test]
fn rename_without_a_name_prompts_with_the_word_under_the_cursor() {
    let (dir, mut ed) = start("fn foo() {}\nfoo();\n", "");
    wait_ready(&mut ed);
    // The cursor on `foo` of line 2.
    type_until(&mut ed, "j:rename\r", "New Name: foo");
    // The caret follows the prompt's text: after `foo` on the last row (placed at the end of the frame
    // that drew the row).
    assert!(
        wait_until(HANG_GUARD, || ed.cursor() == (23, 13)),
        "caret at {:?}",
        ed.cursor()
    );
    // An answer abandoned with `<Esc>` renames nothing: no report, and `fooX` never reaches the file.
    type_until(&mut ed, "X", "New Name: fooX");
    let rows = type_until(&mut ed, ESC, "NORMAL").join("\n");
    assert!(!rows.contains("renamed:"), "{rows}");
    type_until(&mut ed, ":rename\r", "New Name: foo");
    // The default is edited like any command line: append to it.
    type_until(&mut ed, "_2\r", "renamed: 2 edit(s) across 1 file(s)");
    ed.send(b":w\r:qa!\r");
    assert_eq!(ed.exit_status(), 0, "ruse kept running");
    let text = String::from_utf8(std::fs::read(dir.path("a.rs")).unwrap()).unwrap();
    assert_eq!(text, "fn foo_2() {}\nfoo_2();\n");
}
