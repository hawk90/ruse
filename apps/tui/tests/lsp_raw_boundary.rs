//! F-014 acceptance 2's gate (docs/design/lsp.md § The layers, #1015): raw protocol never leaves `lsp/`. The
//! production sources of `apps/tui` outside `apps/tui/src/lsp/` do not name `serde_json`, so they neither
//! build nor read LSP JSON: requests' params are built by `lsp::protocol`, replies are parsed there.
//!
//! The check is by name: it finds the crate path `serde_json` (an import or a qualified path), not a
//! `Value` reached another way. The type boundary itself is held by visibility, not by this test: what
//! crosses `lsp/` unread is a `lsp::Opaque`, whose field only `lsp/` can see, and the `lsp/` functions that
//! take or return a raw `Value` are `pub(in crate::lsp)`. [`ALLOWED`] names the files that speak other
//! JSON, with why.
//!
//! Test code is not scanned (tests script a server's replies as JSON): files named `tests.rs` or
//! `*_tests.rs`, and the item after a test-only `cfg`. Comments and string literals are blanked first.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses its literal and test-code blanking and file listing"
)]
#[path = "../../../crates/core/tests/support/source_scan.rs"]
mod source_scan;

use std::path::Path;

use source_scan::{blank_literals, blank_tests, is_test_file, rust_files};

/// The LSP layer: the one place raw protocol lives.
const LSP: &str = "apps/tui/src/lsp/";

/// Files and trees outside `lsp/` allowed to name `serde_json`, and why: none of them is LSP.
const ALLOWED: &[(&str, &str)] = &[
    (
        "apps/tui/src/remote/protocol.rs",
        "the remote agent's own wire protocol (F-017, RFC-0006): its framing and messages, not LSP",
    ),
    (
        "apps/tui/src/remote/client.rs",
        "the remote agent's client (`ruse ssh`): calls and reads the agent's `fs/*` methods, not LSP",
    ),
    (
        "apps/tui/src/remote/agent.rs",
        "the remote agent itself: answers the client's `fs/*` methods, not LSP",
    ),
    (
        "apps/tui/src/config/trust.rs",
        "the workspace-trust store's on-disk record, not LSP",
    ),
];

/// The 1-based lines of `src` that name `serde_json` outside a test.
fn json_sites(src: &str) -> Vec<usize> {
    let code = blank_tests(&blank_literals(src));
    code.lines()
        .enumerate()
        .filter(|(_, line)| line.contains("serde_json"))
        .map(|(n, _)| n + 1)
        .collect()
}

fn under(rel: &str, prefix: &str) -> bool {
    rel == prefix || (prefix.ends_with('/') && rel.starts_with(prefix))
}

/// Every violation in `files` (repo-relative path, source): a `serde_json` site outside `lsp/`, a test, and
/// [`ALLOWED`].
fn violations(files: &[(String, String)]) -> Vec<String> {
    let mut bad = Vec::new();
    for (rel, src) in files {
        if under(rel, LSP)
            || is_test_file(Path::new(rel))
            || ALLOWED.iter().any(|(p, _)| under(rel, p))
        {
            continue;
        }
        bad.extend(json_sites(src).iter().map(|l| format!("{rel}:{l}")));
    }
    bad
}

#[test]
fn no_raw_protocol_outside_lsp() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut paths = Vec::new();
    rust_files(&root.join("apps/tui/src"), &mut paths);
    let files: Vec<(String, String)> = paths
        .iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .expect("under the root")
                .to_string_lossy()
                .replace('\\', "/");
            (rel, std::fs::read_to_string(p).expect("read source"))
        })
        .collect();
    assert!(
        files
            .iter()
            .any(|(rel, _)| rel == "apps/tui/src/app/lsp_coordinator.rs"),
        "the scan found the sources"
    );
    let bad = violations(&files);
    assert!(
        bad.is_empty(),
        "F-014: raw protocol named outside `lsp/` (docs/design/lsp.md, #1015). Build the params or parse the \
         reply in `lsp::protocol` and carry a `lsp::Opaque` or a typed value instead, or, if the JSON is not \
         LSP, add the file to ALLOWED in this file with why:\n{}",
        bad.join("\n")
    );
    for (path, why) in ALLOWED {
        assert!(
            root.join(path).exists(),
            "ALLOWED names {path} ({why}), which is gone"
        );
    }
}

/// The scanner itself: a planted site is found; `lsp/`, tests, comments, strings and allowed files are not.
#[test]
fn the_scanner_finds_planted_json_and_skips_lsp_tests_and_prose() {
    let planted = r##"
use serde_json::Value;
// serde_json in a comment
fn msg() -> &'static str { "serde_json in a string" }
fn build() -> String { serde_json::json!({}).to_string() }
#[cfg(test)]
mod tests {
    use serde_json::json;
}
"##;
    assert_eq!(json_sites(planted), vec![2, 5]);
    let file = |rel: &str| (rel.to_string(), planted.to_string());
    assert_eq!(violations(&[file("apps/tui/src/app/new.rs")]).len(), 2);
    assert!(violations(&[file("apps/tui/src/lsp/protocol.rs")]).is_empty());
    assert!(violations(&[file("apps/tui/src/app/new_tests.rs")]).is_empty());
    assert!(violations(&[file("apps/tui/src/remote/agent.rs")]).is_empty());
    assert_eq!(violations(&[file("apps/tui/src/remote/new.rs")]).len(), 2);
    assert!(violations(&[file("apps/tui/src/config/trust.rs")]).is_empty());
    assert_eq!(violations(&[file("apps/tui/src/trust/other.rs")]).len(), 2);
}
