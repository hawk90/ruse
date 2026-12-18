//! The gate of two test-hygiene rules (#2023, #2202, #1589, #2000, #2311), whose one owner is
//! `tests/support/hygiene.rs`:
//!
//! 1. **Every test scratch directory is a `TestDir`** (fresh, short, removed on drop). No Rust source in
//!    the workspace names a temp base by hand: `temp_dir()`, the `"TMPDIR"` variable, or a `"/tmp…"`
//!    literal, unless [`ALLOWED`] names the file, with how many such sites it holds and why (the helper
//!    itself, product code, a path string never touched on disk). Test code is scanned too: it is where
//!    the hand-rolled dirs were.
//! 2. **No test child outlives a killed run.** A script that ignores SIGHUP (`trap '' HUP`, `nohup`) is not
//!    ended by the hangup a dead test's PTY gives it, and an endless loop (`while :;`, `while true;`) on
//!    pipes gets no hangup at all, so such a statement names `UNTIL_ORPHANED`, the wait that ends when the
//!    process that started the script dies.
//!
//! Comment lines (`//`, `//!`, `///`) are skipped, so prose may name what it forbids; string literals are
//! not, since the forbidden names are literals. A temp base reached another way (an alias of
//! `std::env::temp_dir`, a path assembled from parts) is not followed: the scan sees the text only.
//! clippy's `disallowed-methods` cannot carry rule 1: the crate root allows that lint in unit tests and
//! the integration tests that spawn children allow it file-wide (RFC-0049 R3), so it would miss exactly
//! the test code this rule is about.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses only its file listing"
)]
mod source_scan;

use std::path::Path;

use source_scan::rust_files;

/// The files that may name a temp base: (path from the repository root, how many sites it holds, why).
/// The count is exact, so a new site fails and a removed one shrinks the entry.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "apps/tui/tests/support/hygiene.rs",
        2,
        "the one helper: `TestDir`'s base (`/tmp` on Unix, the OS temp dir elsewhere)",
    ),
    (
        "apps/tui/src/shell.rs",
        1,
        "product: `'shelltemp'`'s own unique, owner-only temp dir under the user's temp dir",
    ),
    (
        "apps/tui/src/app/write_opts.rs",
        1,
        "product: Emacs's `temporary-file-directory` default",
    ),
    (
        "apps/tui/src/persist/backup.rs",
        6,
        "product: nvim's `'backupskip'` default (`/tmp`, `$TMPDIR`); its tests' glob patterns are strings",
    ),
    (
        "apps/tui/src/shell/tests.rs",
        1,
        "checks that the product's shelltemp dir is under the user's temp dir",
    ),
    (
        "apps/tui/src/app/session/config_defaults_tests.rs",
        1,
        "the `/tmp` of the expected `'backupskip'` default",
    ),
    (
        "apps/tui/src/persist/journal.rs",
        1,
        "the `cfg!(test)` journal state dir, never removed: moves to `TestDir` after #2549/#2541, which \
         own `persist/` now (#2023)",
    ),
    (
        "apps/tui/src/lsp/mod.rs",
        6,
        "path strings for the URI conversion, never touched on disk",
    ),
    (
        "apps/tui/src/persist/rj01.rs",
        1,
        "a path string in a record, never touched on disk",
    ),
    (
        "apps/tui/src/org.rs",
        1,
        "a link target string, never touched on disk",
    ),
    (
        "apps/tui/src/app/ex_more.rs",
        1,
        "a `:cd -` target string, never touched on disk",
    ),
    (
        "apps/tui/src/child_env/tests.rs",
        1,
        "an environment value string, never touched on disk",
    ),
];

/// The Rust trees scanned, from the repository root.
const SCANNED: &[&str] = &[
    "apps/tui/src",
    "apps/tui/tests",
    "apps/tui/benches",
    "crates/core/src",
    "crates/core/tests",
    "crates/core/benches",
    "fuzz/fuzz_targets",
    "tools/dupfind/src",
];

/// This file: it names what it forbids.
const SELF: &str = "apps/tui/tests/no_stray_scratch_dirs.rs";

/// What names a temp base by hand.
const TEMP_BASES: &[&str] = &["temp_dir()", "\"TMPDIR\"", "\"/tmp"];

/// What makes a script outlive a killed run: it ignores SIGHUP, or it loops with no end of its own.
const OUTLIVERS: &[&str] = &[
    "trap '' HUP",
    "trap \\\"\\\" HUP",
    "nohup ",
    "while :;",
    "while true;",
];

/// The wait a SIGHUP-ignoring script must use (`hygiene::UNTIL_ORPHANED`).
const UNTIL_ORPHANED: &str = "UNTIL_ORPHANED";

/// `src`'s lines, a comment line blanked (line numbers kept).
fn code_lines(src: &str) -> Vec<&str> {
    src.lines()
        .map(|l| {
            if l.trim_start().starts_with("//") {
                ""
            } else {
                l
            }
        })
        .collect()
}

/// The temp-base sites in `src`: (line, the line).
fn temp_bases(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (n, line) in code_lines(src).into_iter().enumerate() {
        for pat in TEMP_BASES {
            for _ in line.matches(pat) {
                out.push((n + 1, line.trim().to_string()));
            }
        }
    }
    out
}

/// The scripts in `src` that ignore SIGHUP or loop forever and whose statement does not name [`UNTIL_ORPHANED`]: (line, the
/// line). A statement runs from the script to the next `;` that ends a source line (a script's own `;`
/// is followed by more of the script, or by a `\` line continuation).
fn unbounded_hup_ignorers(src: &str) -> Vec<(usize, String)> {
    let lines = code_lines(src);
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if !OUTLIVERS.iter().any(|p| line.contains(p)) {
            continue;
        }
        let mut stmt = String::new();
        for l in &lines[n..] {
            stmt.push_str(l);
            stmt.push('\n');
            if l.trim_end().ends_with(';') {
                break;
            }
        }
        if !stmt.contains(UNTIL_ORPHANED) {
            out.push((n + 1, line.trim().to_string()));
        }
    }
    out
}

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every scanned file, from the repository root, with its text.
fn sources() -> Vec<(String, String)> {
    let root = root();
    let mut files = Vec::new();
    for tree in SCANNED {
        let dir = root.join(tree);
        if dir.is_dir() {
            rust_files(&dir, &mut files);
        }
    }
    files
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .expect("under the root")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&p).expect("readable source");
            (rel, text)
        })
        .filter(|(rel, _)| rel != SELF)
        .collect()
}

#[test]
fn every_test_scratch_dir_comes_from_test_dir() {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeMap::new();
    for (rel, text) in sources() {
        let sites = temp_bases(&text);
        if sites.is_empty() {
            continue;
        }
        seen.insert(rel.clone(), sites.len());
        match ALLOWED.iter().find(|(p, ..)| *p == rel) {
            Some((_, n, _)) if *n == sites.len() => {}
            Some((_, n, _)) => problems.push(format!(
                "{rel}: {} temp-base sites, ALLOWED says {n}: {sites:?}",
                sites.len()
            )),
            None => {
                for (line, text) in sites {
                    problems.push(format!(
                        "{rel}:{line}: a temp base by hand (`{text}`): use `TestDir` \
                         (tests/support/hygiene.rs)"
                    ));
                }
            }
        }
    }
    for (p, n, _) in ALLOWED {
        if !seen.contains_key(*p) {
            problems.push(format!(
                "{p}: ALLOWED says {n} sites, it has none: drop the entry"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_test_child_outlives_a_killed_run() {
    let mut problems = Vec::new();
    for (rel, text) in sources() {
        for (line, text) in unbounded_hup_ignorers(&text) {
            problems.push(format!(
                "{rel}:{line}: a script that ignores SIGHUP or loops forever, without `UNTIL_ORPHANED`, \
                 outlives a killed test run (#2311): `{text}`"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The gate rejects what it is for (RFC-0049 R2): planted violations of both rules are found, and their
/// fixed forms are not.
#[test]
fn the_scan_finds_planted_violations() {
    let planted = "fn t() {\n    let d = std::env::temp_dir().join(\"x\");\n    let e = std::env::var(\"TMPDIR\");\n    let f = Path::new(\"/tmp/x\");\n}\n";
    assert_eq!(
        temp_bases(planted).iter().map(|s| s.0).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert!(temp_bases("    // std::env::temp_dir() in prose\n").is_empty());
    assert!(temp_bases("let d = TestDir::new(\"x\");\n").is_empty());

    let script = "    let s = \"trap '' HUP; echo READY; sleep 300\";\n";
    assert_eq!(unbounded_hup_ignorers(script).len(), 1);
    let split = "    let s = format!(\n        \"trap '' HUP TERM; echo READY; \\\n         sleep 30\",\n    );\n";
    assert_eq!(unbounded_hup_ignorers(split).len(), 1);
    let bounded =
        "    let s = format!(\n        \"trap '' HUP; echo READY; {}\",\n        crate::UNTIL_ORPHANED\n    );\n";
    assert!(unbounded_hup_ignorers(bounded).is_empty());
    assert_eq!(
        unbounded_hup_ignorers("    sh(\"nohup sleep 300 &\");\n").len(),
        1
    );
    assert_eq!(
        unbounded_hup_ignorers("    sh(\"echo READY; while :; do sleep 1; done\");\n").len(),
        1
    );
}
