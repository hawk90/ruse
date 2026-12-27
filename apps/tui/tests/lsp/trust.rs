//! `:untrust` stops the language servers and `:trust` starts them again (#2005 in #2321, INV-TRUST-1),
//! through the real binary on a PTY (#2412). The unit tests drive `revoke_trust` and `grant_trust` on the
//! coordinator; this one types the commands and reads what the scripted server
//! (`tests/fixtures/lsp/scripted_server.py`) received, each start under its own number.
//!
//! Every wait is a hang guard ([`HANG_GUARD`]) on a file the server writes or on screen text.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// The methods start `n` of the server read, in order.
fn methods(dir: &Scratch, n: u32) -> Vec<String> {
    std::fs::read_to_string(dir.path(&format!("methods{n}")))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The text of each `didOpen` start `n` of the server read.
fn opened_texts(dir: &Scratch, n: u32) -> Vec<String> {
    std::fs::read_to_string(dir.path(&format!("log{n}")))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["method"] == "textDocument/didOpen")
        .filter_map(|m| {
            m["params"]["textDocument"]["text"]
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

/// #2005: `:untrust` sends the running server `shutdown` (it is stopped, not only gated), and the editor
/// says the workspace is untrusted. An edit made meanwhile starts no server; it is what `:trust` opens on
/// the server it starts again, and a hover works against it.
#[test]
fn untrust_stops_the_server_and_trust_starts_it_with_the_current_text() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let shim = format!(
        r#"#!/bin/sh
echo $$ >> spawns
n=$(wc -l < spawns)
n=$((n))
exec python3 '{}' --ready-file "opened$n" --method-log "methods$n" --message-log "log$n"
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
        "the server never got didOpen"
    );

    ed.send(b":untrust\r");
    assert!(
        wait_until(HANG_GUARD, || methods(&dir, 1)
            .iter()
            .any(|m| m == "shutdown")),
        "untrust did not stop the server: {:?}",
        methods(&dir, 1)
    );
    let told = wait_until(HANG_GUARD, || {
        ed.rows()
            .iter()
            .any(|r| r.contains("no language server: workspace untrusted"))
    });
    assert!(told, "no untrusted notice:\n{}", ed.rows().join("\n"));
    // Past the hit-enter prompt.
    ed.send(b"\r");
    ed.send(format!("Ountrusted_edit{ESC}").as_bytes());
    let typed = wait_until(HANG_GUARD, || {
        let rows = ed.rows();
        rows[0] == "untrusted_edit" && rows.iter().any(|r| r.starts_with("NORMAL"))
    });
    assert!(typed, "the edit was not made:\n{}", ed.rows().join("\n"));
    assert!(!dir.path("opened2").exists(), "a server started untrusted");

    ed.send(b":trust\r");
    assert!(
        wait_until(HANG_GUARD, || opened_texts(&dir, 2)
            .iter()
            .any(|t| t.starts_with("untrusted_edit\nfn main() {}"))),
        "trust did not open the current text on a new server: {:?}",
        opened_texts(&dir, 2)
    );
    let mark = ed.mark();
    ed.send(b"K");
    ed.wait_for_after_within(mark, "HOVERMARK", HANG_GUARD);
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
