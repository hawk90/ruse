//! `$/cancelRequest` for superseded, dismissed and wiped LSP requests (#1021, RFC-0038 slice 4) through the
//! real binary on a PTY (#2412). The unit tests in `lsp_coordinator/cancel_tests.rs` drive the coordinator
//! by hand; these type the keys that trigger each cancel (`<C-x><C-o>` again, Esc, `:bd!`) and read what
//! the scripted server (`tests/fixtures/lsp/scripted_server.py`, `--message-log`) received, in order.
//!
//! The server holds the replies the tests need in flight (`--defer-first`, `--hold-hover`), so nothing is
//! timed by sleeps: every wait is a hang guard ([`HANG_GUARD`]) on the server's log or on screen text.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";
const CTRL_X: &str = "\u{18}";
const CTRL_O: &str = "\u{f}";

/// Start ruse on `a.rs` (holding `text`) in a trusted scratch workspace whose `rust-analyzer` is the
/// scripted server, run with `server_args` and `--message-log log`.
fn start(text: &str, server_args: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", text.as_bytes());
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = format!(
        "#!/bin/sh\nexec python3 '{}' --message-log log {server_args}\n",
        server.display()
    );
    let shim_path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path_env = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path_env, &trust_env]);
    (dir, ed)
}

/// What the server read, in order, as `(method, id)`: a request's own id, a `$/cancelRequest`'s target id,
/// and -1 for any other notification. A line the server is still writing is skipped.
fn trail(dir: &Scratch) -> Vec<(String, i64)> {
    std::fs::read_to_string(dir.path("log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .map(|m| {
            let method = m["method"].as_str().unwrap_or_default().to_string();
            let id = if method == "$/cancelRequest" {
                m["params"]["id"].as_i64()
            } else {
                m["id"].as_i64()
            };
            (method, id.unwrap_or(-1))
        })
        .collect()
}

/// How many messages of `method` the server read.
fn count(dir: &Scratch, method: &str) -> usize {
    trail(dir).iter().filter(|(m, _)| m == method).count()
}

/// Type `keys`, then wait (a hang guard) until the output written after them shows `text`.
fn type_until(ed: &mut Editor, keys: &str, text: &str) {
    let mark = ed.mark();
    ed.send(keys.as_bytes());
    ed.wait_for_after_within(mark, text, HANG_GUARD);
}

/// #1021: a completion superseded by the next `<C-x><C-o>` is sent `$/cancelRequest` with its id before the
/// request that replaced it, and the one Esc dismissed is cancelled too. Both replies, released by the
/// server just before it answers a hover, open no menu.
#[test]
fn superseded_and_dismissed_completions_are_cancelled_and_their_replies_dropped() {
    let (dir, mut ed) = start("\n\n", "--defer-first");
    type_until(&mut ed, &format!("iwi{CTRL_X}{CTRL_O}"), "completing");
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "textDocument/completion") == 1),
        "the first completion was not sent: {:?}",
        trail(&dir)
    );
    ed.send(format!("{CTRL_X}{CTRL_O}").as_bytes());
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "textDocument/completion") == 2),
        "the second completion was not sent: {:?}",
        trail(&dir)
    );
    type_until(&mut ed, ESC, "NORMAL");
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "$/cancelRequest") >= 2),
        "Esc did not cancel the second completion: {:?}",
        trail(&dir)
    );
    // The held completion replies are written just before the hover's, so both were read by now.
    type_until(&mut ed, "K", "HOVERMARK");
    let rows = ed.rows().join("\n");
    assert!(
        !rows.contains("window"),
        "a cancelled reply opened a menu:\n{rows}"
    );

    let got: Vec<(String, i64)> = trail(&dir)
        .into_iter()
        .filter(|(m, _)| m == "textDocument/completion" || m == "$/cancelRequest")
        .collect();
    assert!(got.len() >= 3, "too few completion messages: {got:?}");
    let first = got[0].1;
    let second = got[2].1;
    assert_eq!(
        got,
        [
            ("textDocument/completion".to_string(), first),
            ("$/cancelRequest".to_string(), first),
            ("textDocument/completion".to_string(), second),
            ("$/cancelRequest".to_string(), second),
        ],
        "superseded, then dismissed"
    );
    ed.send(b":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// #1021: `:bd!` cancels the hover still in flight for the buffer it removes (in ruse a wipe, `owner_gone`),
/// and the `$/cancelRequest` reaches the server before the buffer's `didClose`.
#[test]
fn a_wiped_buffers_hover_in_flight_is_cancelled_before_its_didclose() {
    let (dir, mut ed) = start("fn main() {}\n", "--hold-hover");
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "textDocument/didOpen") == 1),
        "the server never got didOpen: {:?}",
        trail(&dir)
    );
    ed.send(b"K");
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "textDocument/hover") == 1),
        "the hover was not sent: {:?}",
        trail(&dir)
    );
    ed.send(b":bd!\r");
    assert!(
        wait_until(HANG_GUARD, || count(&dir, "textDocument/didClose") == 1),
        "the wipe sent no didClose: {:?}\n{}",
        trail(&dir),
        ed.rows().join("\n")
    );
    let got: Vec<(String, i64)> = trail(&dir)
        .into_iter()
        .filter(|(m, _)| {
            matches!(
                m.as_str(),
                "textDocument/hover" | "$/cancelRequest" | "textDocument/didClose"
            )
        })
        .collect();
    assert!(!got.is_empty(), "no hover reached the server: {got:?}");
    let hover = got[0].1;
    assert_eq!(
        got,
        [
            ("textDocument/hover".to_string(), hover),
            ("$/cancelRequest".to_string(), hover),
            ("textDocument/didClose".to_string(), -1),
        ],
    );
    ed.send(b":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
