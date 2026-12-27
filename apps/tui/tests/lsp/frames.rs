//! A language server that writes malformed frames (#911), through the real binary on a PTY against the
//! scripted server (`tests/fixtures/lsp/scripted_server.py --fault …`, installed as `rust-analyzer` on the
//! child's `PATH`). The server damages its reply to the first hover; the test then checks what the user
//! sees and what `RUSE_LOG` records:
//!
//! - a body that is not JSON, and a body over the 64 MiB frame limit, are skipped without losing the
//!   stream: the real reply written right after them is shown;
//! - a `Content-Length` that is not a number cannot be resynchronised past: the server is reported as having
//!   sent a malformed message (#2367), with the hover it failed, ended at once and started again, and a
//!   hover works against the new one.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

/// nvim's hit-enter prompt.
const HIT_ENTER: &str = "Press ENTER or type command to continue";

/// Install `shim` as `rust-analyzer` and start ruse on `a.rs` in a trusted scratch workspace, logging to
/// `ruse.log` there.
fn start(dir: &Scratch, shim: &str) -> Editor {
    dir.file("a.rs", b"fn main() {}\n");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let server = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    Editor::start_env(
        dir,
        &[Path::new("a.rs")],
        &[&path, &trusted, "RUSE_LOG=ruse.log"],
    )
}

/// The scripted server's path, quoted for `sh`.
fn scripted() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    format!("'{}'", path.display())
}

/// Wait until the scripted server created `ready` (it got `didOpen`, so the handshake is done).
fn wait_ready(dir: &Scratch, ed: &Editor, ready: &str) {
    assert!(
        wait_until(HANG_GUARD, || dir.path(ready).exists()),
        "the server never got didOpen ({ready}):\n{}",
        ed.rows().join("\n")
    );
}

/// Quit, then return the log.
fn quit(dir: &Scratch, mut ed: Editor) -> String {
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
    std::fs::read_to_string(dir.path("ruse.log")).expect("ruse.log")
}

/// A hover whose reply follows a frame that `fault` damages, but keeps the stream in sync, is shown.
fn reply_after_a_skipped_frame_is_shown(fault: &str) -> String {
    let dir = Scratch::new();
    let shim = format!(
        "#!/bin/sh\nexec python3 {} --fault {fault} --ready-file opened\n",
        scripted()
    );
    let mut ed = start(&dir, &shim);
    wait_ready(&dir, &ed, "opened");
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    assert!(ed.is_running());
    let log = quit(&dir, ed);
    assert!(
        !log.contains("lsp.frame_error"),
        "the stream was kept:\n{log}"
    );
    log
}

/// A frame whose body is not JSON is dropped and logged (#2367); the reply after it is read.
#[test]
fn a_body_that_is_not_json_is_skipped_and_the_next_reply_shown() {
    let log = reply_after_a_skipped_frame_is_shown("garbage");
    assert!(log.contains("lsp.frame_unparsed"), "{log}");
}

/// A frame over the 64 MiB limit is drained unread and logged; the reply after it is read.
#[test]
fn an_oversized_frame_is_skipped_logged_and_the_next_reply_shown() {
    let log = reply_after_a_skipped_frame_is_shown("oversized");
    assert!(log.contains("lsp.frame_dropped"), "{log}");
}

/// A `Content-Length` that is not a number ends the server's reader: the server, still running, is reported
/// as having sent a malformed message, one row with no hit-enter prompt, and the hover it failed is kept
/// behind it in `:messages` (#2367, #2326), without waiting out the exit grace; it is ended and started
/// again, and a hover then works.
#[test]
fn an_unparsable_content_length_restarts_the_server() {
    let dir = Scratch::new();
    let shim = format!(
        r#"#!/bin/sh
if [ -e faulted ]; then
    exec python3 {s} --ready-file opened2
fi
touch faulted
exec python3 {s} --fault bad-length --ready-file opened1
"#,
        s = scripted()
    );
    let mut ed = start(&dir, &shim);
    wait_ready(&dir, &ed, "opened1");
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(
        mark,
        "language server rust-analyzer sent a malformed message",
        HANG_GUARD,
    );
    // One row, given with the hover's failure in one frame: no prompt waits for a key.
    let rows = ed.rows();
    assert!(
        !rows
            .iter()
            .any(|r| r.contains(HIT_ENTER) || r.contains("hover failed")),
        "{rows:#?}"
    );
    assert!(ed.is_running());
    ed.keys(":messages\r");
    let rows = ed.wait_for_row(HIT_ENTER);
    let at = |text: &str| rows.iter().position(|r| r.contains(text));
    let (cause, hover) = (
        at("language server rust-analyzer sent a malformed message"),
        at("hover failed: language server sent a malformed message"),
    );
    assert!(
        cause.is_some() && hover.is_some() && cause < hover,
        "{rows:#?}"
    );
    ed.keys("\r");
    wait_ready(&dir, &ed, "opened2");
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    let log = quit(&dir, ed);
    let frame_error = log
        .lines()
        .find(|l| l.contains("lsp.frame_error"))
        .unwrap_or_else(|| panic!("no lsp.frame_error:\n{log}"));
    assert!(
        frame_error.contains("rust-analyzer")
            && frame_error.contains("error_code=\"lsp.frame_error\""),
        "{frame_error}"
    );
    assert!(
        !log.contains("closed its output"),
        "not a silent end:\n{log}"
    );
}
