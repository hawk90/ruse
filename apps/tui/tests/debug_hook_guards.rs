//! The gate of the release-profile guard rule (#2391): a test that needs a debug-only hook is reported
//! ignored by the release-profile suite (`rust-release`), or not built there, never run there to pass or
//! fail by accident.
//!
//! A **hook** is what a release build reads as nothing: a `RUSE_DEBUG_*` environment variable (read under
//! `#[cfg(debug_assertions)]`, so a release build ignores it) and `ruse_core::text::pos::scan_meter` (it counts
//! nothing in a release build). A test **uses** a hook when its body names one, or names a helper (a `fn`,
//! `const` or `static` of the test code: an integration-test file, `tests/support/`, a `tests.rs` or
//! `*_tests.rs` file, or a `cfg(test)` item) whose body does, transitively. Such a test needs a guard:
//!
//! - `#[cfg_attr(not(debug_assertions), ignore = "…")]` on it (the release suite lists it as ignored, with
//!   why), or
//! - a `cfg` that holds only under `debug_assertions` on it or on a module around it (not built there).
//!
//! A test body that skips itself in a release build (`if !cfg!(debug_assertions) { return; }`) passes
//! there silently, and is refused whatever it uses: guard it instead.
//!
//! [`ALLOWED`] names the tests that use a hook only to make a debug run stricter and hold without it, each
//! with why; an entry that is no longer needed fails too. Production code that reads a hook is its
//! definition, not a use: only test code is scanned for helpers and tests. Comments are blanked first;
//! string literals are kept, since an environment variable is named in one.
//!
//! **Blind spots:** a helper reached through another crate or a macro, a `cfg(test)` helper in one file of a
//! crate's `src/` that a test in another file of the same `src/` calls (only helpers in a test's own file and
//! in the shared support modules are followed), a hook named by a string built at run time
//! (`format!("RUSE_DEBUG_{x}")` is caught by its literal prefix, `["RUSE", "_DEBUG_"].concat()` is not), and
//! a name shared by an unrelated item (an accepted false positive: rename it).

#[allow(
    dead_code,
    reason = "a shared module: this scan uses its blanking, cfg spans and file listing"
)]
#[path = "../../../crates/core/tests/support/source_scan.rs"]
mod source_scan;

use std::collections::BTreeSet;
use std::path::Path;

use source_scan::{blank_comments, blank_literals, cfg_spans, is_test_file, rust_files};

/// What names a debug-only hook.
const HOOKS: &[&str] = &["RUSE_DEBUG_", "scan_meter"];

/// A release build's silent skip inside a test body.
const SILENT_SKIP: &str = "!cfg!(debug_assertions)";

/// The trees scanned, from the repository root; each must exist and hold Rust files.
const TREES: &[&str] = &[
    "apps/tui/tests",
    "apps/tui/src",
    "crates/core/tests",
    "crates/core/src",
];

/// The integration-test helpers every test file of its crate reaches (`mod support;`).
const SUPPORT: &str = "apps/tui/tests/support";

/// This file: it plants what it refuses.
const SELF: &str = "apps/tui/tests/debug_hook_guards.rs";

/// Tests that use a hook and need no guard: (file, test, why). Exact: a new unguarded use fails, and an
/// entry whose test no longer uses a hook unguarded fails too.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "apps/tui/tests/pty_tty_reader.rs",
        "the_inband_resize_report_is_the_source_under_mode_2048",
        "`RUSE_DEBUG_INPUT_LOG` makes the debug run strict (the report is the one event read); release checks \
         the paint only, which holds either way",
    ),
    (
        "apps/tui/tests/pty_tty_reader.rs",
        "a_sigwinch_is_the_resize_without_mode_2048",
        "`RUSE_DEBUG_INPUT_LOG` makes the debug run strict: the resize was read as an event (the signal pipe), \
         not met by a later pass that reads the size anyway; in release the test checks only that the new \
         size is painted, which holds either way",
    ),
    (
        "apps/tui/tests/pty_tty_reopen.rs",
        "a_partial_escape_sequence_does_not_block_a_resize",
        "`RUSE_DEBUG_DISK_IDLE_MS` keeps the idle look's reads out of the Linux `rchar` proof that the partial \
         was read (#2525); in release that proof holds for the first 4 s idle, and a read it misses can only \
         make the test pass without exercising the bug, never fail",
    ),
    (
        "apps/tui/tests/pty_config_safe.rs",
        "a_changed_user_config_reloads_and_a_broken_one_keeps_the_last",
        "`RUSE_DEBUG_DISK_IDLE_MS` only keeps the idle look from finding the change first; in release the \
         idle look (4 s) may report the reload instead, which the test accepts",
    ),
    (
        "apps/tui/tests/pty_config_safe.rs",
        "render_conceal_reloads_live",
        "as above: the idle look's reload is the same reload",
    ),
    (
        "apps/tui/tests/pty_lsp_command_edits.rs",
        "a_commands_edit_applies_to_an_unchanged_buffer",
        "`RUSE_DEBUG_DISK_IDLE_MS` makes the #2446 paint check strict in debug; release paints by its timer \
         and asserts no timing (the module's doc)",
    ),
    (
        "apps/tui/tests/pty_lsp_command_edits.rs",
        "a_commands_unversioned_edit_to_a_buffer_changed_since_is_declined",
        "as above",
    ),
    (
        "apps/tui/tests/pty_lsp_stop.rs",
        "a_silent_crash_restarts_once_its_leader_is_killed_with_no_key",
        "`RUSE_DEBUG_DISK_IDLE_MS` keeps the idle look from bringing the pass in debug; in release it may, \
         and the restart with no key typed holds either way",
    ),
    (
        "crates/core/src/text/document.rs",
        "line_starts_carry_through_several_changes",
        "only the meter's count is under `if cfg!(debug_assertions)`; the line starts it checks hold in \
         release",
    ),
];

/// One finding: (file, test, what is wrong).
type Finding = (String, String, &'static str);

/// An item of test code: its name, whether it is a `#[test]`, its attributes (whitespace removed) and
/// where its body is in the file.
struct Item {
    name: String,
    test: bool,
    attrs: String,
    at: usize,
    body: (usize, usize),
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Whether `word` occurs in `text` as a whole identifier.
fn names(text: &str, word: &str) -> bool {
    let b = text.as_bytes();
    text.match_indices(word).any(|(i, _)| {
        let end = i + word.len();
        (i == 0 || !is_ident(b[i - 1])) && (end >= b.len() || !is_ident(b[end]))
    })
}

/// Whether the span `at` names a hook (in `text`, literals kept) or calls one of `carriers` (in `code`,
/// literals blanked, so `":terminal"` is no call of a helper `terminal`).
fn uses(text: &str, code: &str, at: (usize, usize), carriers: &BTreeSet<String>) -> bool {
    let (text, code) = (&text[at.0..at.1], &code[at.0..at.1]);
    HOOKS.iter().any(|h| text.contains(h)) || carriers.iter().any(|c| names(code, c))
}

/// The offset of the bracket closing the one at `open`.
fn closing(b: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    for (k, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return k + 1;
                }
            }
            _ => {}
        }
    }
    b.len()
}

/// The `fn`, `const` and `static` items in `code` (literals blanked) whose keyword lies in one of `spans`.
fn items(code: &str, spans: &[(usize, usize)]) -> Vec<Item> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    for kw in ["fn", "const", "static"] {
        for (at, _) in code.match_indices(kw) {
            let end = at + kw.len();
            // At an item's start: not inside a name, a lifetime (`'static`) or a type (`&static`).
            if (at > 0 && !matches!(b[at - 1], b' ' | b'\t' | b'\n' | b'{' | b'}' | b';'))
                || !b.get(end).is_some_and(u8::is_ascii_whitespace)
                || !spans.iter().any(|&(s, e)| s <= at && at < e)
            {
                continue;
            }
            let start = (end..b.len())
                .find(|&k| !b[k].is_ascii_whitespace())
                .unwrap_or(b.len());
            let stop = (start..b.len())
                .find(|&k| !is_ident(b[k]))
                .unwrap_or(b.len());
            let name = &code[start..stop];
            if name.is_empty() || name == "fn" || name == "mut" {
                continue; // `const fn`, `static mut` are found by their own keyword
            }
            // The body: a `fn`'s braces, or a `const`/`static` up to its `;` at depth 0.
            let mut depth = 0i32;
            let mut k = stop;
            let body = loop {
                match b.get(k) {
                    None => break (stop, b.len()),
                    Some(b'(' | b'[') => depth += 1,
                    Some(b')' | b']') => depth -= 1,
                    Some(b'{') if depth == 0 && kw == "fn" => break (k, closing(b, k)),
                    Some(b'{') => depth += 1,
                    Some(b'}') => depth -= 1,
                    Some(b';') if depth == 0 => break (stop, k + 1),
                    _ => {}
                }
                k += 1;
            };
            // The attributes: back to the end of what came before.
            let from = code[..at].rfind([';', '{', '}']).map_or(0, |p| p + 1);
            let attrs: String = code[from..at]
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let test = attrs.contains("#[test]");
            out.push(Item {
                name: name.to_string(),
                test,
                attrs,
                at,
                body,
            });
        }
    }
    out
}

/// The spans of `src` that are test code: the whole file for an integration test, a `tests.rs` or a
/// `*_tests.rs` file; else its `cfg(test)` items.
fn test_code(path: &str, code: &str) -> Vec<(usize, usize)> {
    if path.contains("/tests/") || is_test_file(Path::new(path)) {
        vec![(0, code.len())]
    } else {
        cfg_spans(code, "test")
    }
}

/// The helpers of `src` that use a hook, given those already known (`carriers`), to a fixpoint.
fn carriers_of(path: &str, src: &str, carriers: &mut BTreeSet<String>) {
    let code = blank_literals(src);
    let text = blank_comments(src);
    let helpers: Vec<Item> = items(&code, &test_code(path, &code))
        .into_iter()
        .filter(|i| !i.test)
        .collect();
    loop {
        let before = carriers.len();
        for h in &helpers {
            if !carriers.contains(&h.name) && uses(&text, &code, h.body, carriers) {
                carriers.insert(h.name.clone());
            }
        }
        if carriers.len() == before {
            return;
        }
    }
}

/// The unguarded tests of `src` (at `path`): those that use a hook (or one of `shared`, the helpers
/// every file reaches) with no guard, and those that skip themselves in a release build.
fn findings(path: &str, src: &str, shared: &BTreeSet<String>) -> Vec<Finding> {
    let code = blank_literals(src);
    let text = blank_comments(src);
    let mut carriers = shared.clone();
    carriers_of(path, src, &mut carriers);
    let debug_only = cfg_spans(&code, "debug_assertions");
    let mut out = Vec::new();
    for t in items(&code, &test_code(path, &code))
        .into_iter()
        .filter(|i| i.test)
    {
        let skips = code[t.body.0..t.body.1]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .contains(SILENT_SKIP);
        let guarded = t.attrs.contains("cfg_attr(not(debug_assertions),ignore")
            || debug_only.iter().any(|&(s, e)| s <= t.at && t.at < e);
        if skips {
            out.push((path.to_string(), t.name, "skips itself in a release build"));
        } else if !guarded && uses(&text, &code, t.body, &carriers) {
            out.push((path.to_string(), t.name, "uses a debug-only hook unguarded"));
        }
    }
    out
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the repository root")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn relative(path: &Path) -> String {
    path.strip_prefix(root())
        .expect("under the root")
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn every_test_that_needs_a_debug_hook_is_guarded() {
    let mut shared = BTreeSet::new();
    let mut support = Vec::new();
    rust_files(&root().join(SUPPORT), &mut support);
    for p in &support {
        carriers_of(&relative(p), &read(p), &mut shared);
    }
    let mut found = Vec::new();
    for tree in TREES {
        let mut files = Vec::new();
        rust_files(&root().join(tree), &mut files);
        assert!(!files.is_empty(), "{tree} holds no Rust files");
        for p in files {
            let rel = relative(&p);
            if rel != SELF {
                found.extend(findings(&rel, &read(&p), &shared));
            }
        }
    }
    let allowed = |f: &Finding| {
        ALLOWED
            .iter()
            .any(|(file, test, _)| f.0 == *file && f.1 == *test && f.2.starts_with("uses"))
    };
    let unguarded: Vec<&Finding> = found.iter().filter(|f| !allowed(f)).collect();
    assert!(
        unguarded.is_empty(),
        "tests that need a debug-only hook, unguarded: add \
         `#[cfg_attr(not(debug_assertions), ignore = \"<the hook> exists only in debug builds\")]` \
         (#2391):\n{unguarded:#?}"
    );
    let stale: Vec<_> = ALLOWED
        .iter()
        .filter(|(file, test, _)| !found.iter().any(|f| f.0 == *file && f.1 == *test))
        .collect();
    assert!(
        stale.is_empty(),
        "ALLOWED entries no longer needed: {stale:#?}"
    );
}

/// The scan's planted cases: each kind of use is found, each guard is honoured.
#[test]
fn the_scan_finds_planted_unguarded_uses() {
    let src = r#"
const IDLE: &str = "RUSE_DEBUG_DISK_IDLE_MS=1";
fn start() -> Vec<&'static str> { vec![IDLE] }
fn meter() { let _ = ruse_core::pos::scan_meter::take(); }
fn plain() {}

#[test]
fn direct() { let _ = "RUSE_DEBUG_PASS_FILE=x"; }
#[test]
fn through_a_const() { let _ = IDLE; }
#[test]
fn through_a_helper_of_a_helper() { start(); }
#[test]
fn through_the_meter() { meter(); }
#[test]
fn skips() { if !cfg!(debug_assertions) { return; } plain(); }
#[test]
fn through_shared() { shared_helper(); }

#[test]
fn clean() { plain(); let _ = ":start the meter"; }
#[test]
// RUSE_DEBUG_PASS_FILE named in a comment only
fn commented() { plain(); }
#[test]
#[cfg_attr(not(debug_assertions), ignore = "debug only")]
fn guarded() { start(); }
#[cfg(debug_assertions)]
#[test]
fn built_in_debug_only() { start(); }
#[cfg(all(unix, debug_assertions))]
mod debug_mod {
    #[test]
    fn inside() { super::start(); }
}
"#;
    let shared = BTreeSet::from(["shared_helper".to_string()]);
    let got: Vec<(String, &str)> = findings("apps/tui/tests/planted.rs", src, &shared)
        .into_iter()
        .map(|(_, t, why)| (t, why))
        .collect();
    let uses = "uses a debug-only hook unguarded";
    assert_eq!(
        got,
        [
            ("direct".to_string(), uses),
            ("through_a_const".to_string(), uses),
            ("through_a_helper_of_a_helper".to_string(), uses),
            ("through_the_meter".to_string(), uses),
            ("skips".to_string(), "skips itself in a release build"),
            ("through_shared".to_string(), uses),
        ]
    );
    // In production code, a hook read outside test code is the hook itself, not a use.
    let prod = r#"
fn wait() -> u64 { std::env::var("RUSE_DEBUG_RESOLVE_WAIT_MS").map_or(500, |_| 1) }
#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_default() { assert_eq!(super::wait(), 500); }
}
"#;
    assert!(findings("apps/tui/src/planted.rs", prod, &BTreeSet::new()).is_empty());
}
