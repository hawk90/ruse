//! A language server that stops reading its stdin (#1930), through the real binary on a PTY: editing a
//! file far larger than the pipe buffer and `:q!` still work, and the editor exits promptly.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: `kill(pid, 0)` checks whether the editor's language server is gone"
)]
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use support::{wait_until, Editor, Scratch, HANG_GUARD};

/// A fake `rust-analyzer`: records its pid, answers `initialize` (id 1, the client's first request), then
/// never reads stdin again.
const FAKE_SERVER: &str = r#"#!/bin/sh
echo $$ > server.pid
reply='{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
printf 'Content-Length: %s\r\n\r\n%s' "${#reply}" "$reply"
exec sleep 300
"#;

#[test]
fn a_server_that_stops_reading_does_not_block_editing_or_quit() {
    let dir = Scratch::new();
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let server = dir.file("bin/rust-analyzer", FAKE_SERVER.as_bytes());
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    // 2 MiB: every didOpen/didChange is far larger than a pipe buffer.
    let line = "// the quick brown fox jumps over the lazy dog\n";
    dir.file(
        "main.rs",
        line.repeat(2 * 1024 * 1024 / line.len()).as_bytes(),
    );

    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", dir.path("").display());
    let mut ed = Editor::start_env(&dir, &[Path::new("main.rs")], &[&path, &trusted]);
    assert!(
        wait_until(HANG_GUARD, || dir.path("server.pid").exists()),
        "the fake server started"
    );
    ed.keys("ihello\u{1b}");
    ed.keys("oworld\u{1b}");
    ed.keys("xu");
    // Every key is handled and the session still runs: the reply to a later `:set ts?` shows (an ordered
    // event, not a quiet period; #2297). The Esc poke is the one the quit below uses (#2288).
    ed.keys(":set ts?\r");
    let start = Instant::now();
    let replied = |ed: &Editor| ed.rows().iter().any(|r| r.contains("tabstop="));
    while !wait_until(Duration::from_secs(2), || replied(&ed)) {
        assert!(
            ed.is_running() && start.elapsed() < HANG_GUARD,
            "the keys are handled while the server stops reading"
        );
        ed.send(b"\x1b");
    }
    ed.keys(":q!\r");
    // A writer blocked on the full pipe would hang the editor for good, so a hang guard is the check. How
    // fast it gets there is not this test's contract: under load each key's full 2 MiB didChange (#1020)
    // made the exit 0.6-16 s late without ever hanging (#2070).
    //
    // A typed key can also sit unread until the next byte arrives (#2288, a lost tty wake with its own
    // test). An Esc every 2 s wakes such a reader and does nothing once `:q!` has run, so only a writer
    // blocked behind the server can still reach the guard.
    let start = Instant::now();
    let status = loop {
        if let Some(status) = ed.exit_within(Duration::from_secs(2)) {
            break Some(status);
        }
        if start.elapsed() >= HANG_GUARD {
            break None;
        }
        ed.send(b"\x1b");
    };
    assert_eq!(status, Some(0), ":q! exits (no hang behind the server)");

    let pid: libc::pid_t = std::fs::read_to_string(dir.path("server.pid"))
        .expect("server.pid")
        .trim()
        .parse()
        .expect("a pid");
    // The server sleeps longer than the guard, so it is gone only if the editor ended it.
    // SAFETY: signal 0 only probes whether the pid exists.
    let gone = wait_until(HANG_GUARD, || unsafe { libc::kill(pid, 0) != 0 });
    assert!(gone, "the server was ended with the editor");
}
