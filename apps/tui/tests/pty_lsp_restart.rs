//! A language server that crashes once (RFC-0046 test 14), through the real binary on a PTY: the crash is
//! reported with no key typed, the server is started again, and a hover works against the new one.

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

#[test]
fn a_server_that_crashes_once_is_restarted_and_answers_a_hover() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    // The first start answers `initialize` and exits with code 3; the second is the scripted server,
    // which answers a hover with `HOVERMARK`.
    let shim = format!(
        r#"#!/bin/sh
if [ -e crashed ]; then
    echo $$ > second.pid
    exec python3 '{}'
fi
touch crashed
reply='{{"jsonrpc":"2.0","id":1,"result":{{"capabilities":{{}}}}}}'
printf 'Content-Length: %s\r\n\r\n%s' "${{#reply}}" "$reply"
exit 3
"#,
        scripted.display()
    );
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let server = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let mut ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path, &trusted]);

    // No key is typed: the crash shows by itself.
    ed.wait_for_after_within(0, "quit with exit code 3", HANG_GUARD);
    assert!(
        wait_until(HANG_GUARD, || dir.path("second.pid").exists()),
        "the server was started again"
    );
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
