//! The language server supervisor through the real binary on a PTY: a server that crashes once (RFC-0046
//! test 14) is reported with no key typed, started again, and a hover works against the new one; and
//! `:lsp stop`, `disable` and `enable` (#2395) stop a server with `shutdown` and `exit`, keep it from
//! starting, and start it again. A hover in flight when its server crashes (#1021, #2300, #2412) is
//! forgotten with that server: the new one is never sent a `$/cancelRequest` for it, and `:checkhealth`
//! lists no request left running.

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::fake_lsp::FakeServer;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

#[test]
fn a_server_that_crashes_once_is_restarted_and_answers_a_hover() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    // The first start answers `initialize` once it read it and exits with code 3; the second is the
    // scripted server, which answers a hover with `HOVERMARK`.
    let shim = support::fake_lsp::file(
        &FakeServer::new()
            .when("[ -e crashed ]", |s| {
                s.run("echo $$ > second.pid")
                    .run(&format!("exec python3 '{}'", scripted.display()))
            })
            .run("touch crashed")
            .log_to("first.log")
            .after("initialize")
            .reply(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#)
            .exit(3),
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

/// #1021 / #2300 (#2412): the first server exits at the first hover without answering it, so the hover is
/// in flight when the server ends. The ended server's requests fail and their tasks are cancelled with it,
/// so the restarted server is never sent a `$/cancelRequest` for an id it never saw (a supersede of a
/// stale pending hover would send one), a hover works against it, and `:checkhealth` lists nothing
/// running.
#[test]
fn a_hover_in_flight_when_its_server_crashes_is_forgotten_with_it() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let shim = format!(
        r#"#!/bin/sh
if [ -e crashed ]; then
    exec python3 '{0}' --ready-file opened2 --message-log log2
fi
touch crashed
exec python3 '{0}' --ready-file opened1 --exit-on-hover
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
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened1").exists()),
        "the first server never got didOpen"
    );

    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "quit with exit code 3", HANG_GUARD);
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the server was not started again"
    );
    for i in 0..2 {
        // The first hover's panel is painted as soon as its reply is taken in (INV-REPAINT, #2469), so
        // it is closed first: the second panel then draws anew rather than over an unchanged screen.
        if i > 0 {
            ed.send(b"\x1b");
            let closed = wait_until(HANG_GUARD, || {
                !ed.rows().iter().any(|r| r.contains("HOVERMARK"))
            });
            assert!(closed, "the hover panel stayed:\n{}", ed.rows().join("\n"));
        }
        let mark = ed.mark();
        ed.send(b"K");
        ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    }
    let methods: Vec<String> = std::fs::read_to_string(dir.path("log2"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|m| m["method"].as_str().map(str::to_string))
        .collect();
    assert!(
        !methods.iter().any(|m| m == "$/cancelRequest"),
        "the new server was sent a cancel for the old one's request: {methods:?}"
    );
    assert_eq!(
        methods
            .iter()
            .filter(|m| *m == "textDocument/hover")
            .count(),
        2,
        "{methods:?}"
    );

    let mark = ed.mark();
    // The report opens in the message pager; its scheduler section is at the end (`G`).
    ed.send(b":checkhealth\r");
    ed.wait_for_after_within(mark, "-- More --", HANG_GUARD);
    let mark = ed.mark();
    ed.send(b"G");
    ed.wait_for_after_within(mark, "tasks: none running", HANG_GUARD);
    ed.keys("\u{1b}:qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// #2395: `:lsp stop` sends the focused buffer's server `shutdown` then `exit` and says nothing; once that
/// stop is done, a second `:lsp stop` has no server left (E5805). `:lsp disable rust-analyzer` keeps `:e`
/// from starting it, so a hover says how to enable it; `:lsp enable` starts it again for the buffer and a
/// hover works.
#[test]
fn lsp_stop_disable_and_enable_stop_gate_and_start_the_server() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    // Each start is numbered: its ready file and its method log carry the number.
    let shim = format!(
        r#"#!/bin/sh
echo $$ >> spawns
n=$(wc -l < spawns)
n=$((n))
exec python3 '{}' --ready-file "opened$n" --method-log "methods$n"
"#,
        scripted.display()
    );
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let server = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let mut ed = Editor::start_env(
        &dir,
        &[Path::new("a.rs")],
        &[&path, &trusted, "RUSE_LOG=ruse.log"],
    );
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened1").exists()),
        "the server never got didOpen"
    );

    ed.keys(":lsp stop\r");
    let methods1 = || -> Vec<String> {
        std::fs::read_to_string(dir.path("methods1"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };
    assert!(
        wait_until(HANG_GUARD, || methods1().iter().any(|m| m == "shutdown")),
        "the server was not sent shutdown"
    );
    // The stop runs on after the command (RFC-0050); its lanes close once it is done, and only then has
    // the kind no server left (a second stop during it would hurry it, Q3).
    let closed = || {
        std::fs::read_to_string(dir.path("ruse.log"))
            .unwrap_or_default()
            .contains("reason=\"server_gone\"")
    };
    assert!(wait_until(HANG_GUARD, closed), "the stop never ended");
    let mark = ed.mark();
    ed.keys(":lsp stop\r");
    ed.wait_for_after_within(
        mark,
        "E5805: No clients attached to current buffer",
        HANG_GUARD,
    );
    // The first stop is over (the second found no server), so the server's log is final.
    assert_shutdown_then_exit(&methods1());

    ed.keys(":lsp disable rust-analyzer\r:e\r");
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(
        mark,
        "language server disabled; :lsp enable rust-analyzer",
        HANG_GUARD,
    );
    assert!(!dir.path("opened2").exists(), "a disabled server started");

    ed.keys(":lsp enable\r");
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the server was not started again"
    );
    let mark = ed.mark();
    ed.keys("K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// What a server's log guarantees whatever the load: `shutdown` arrived, and `exit`, if it was read before
/// the server was killed, came after it, last (as `pty_lsp_faults.rs` checks it).
fn assert_shutdown_then_exit(got: &[String]) {
    let shutdown = got.iter().position(|m| m == "shutdown");
    assert!(shutdown.is_some(), "no shutdown: {got:?}");
    if let Some(exit) = got.iter().position(|m| m == "exit") {
        assert!(
            exit > shutdown.unwrap_or(0) && exit + 1 == got.len(),
            "{got:?}"
        );
    }
}
