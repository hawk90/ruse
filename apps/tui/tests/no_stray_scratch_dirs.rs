//! The gate of two test-hygiene rules (#2023, #2202, #1589, #2000, #2311), whose one owner is
//! `tests/support/hygiene.rs`:
//!
//! 1. **Every test scratch directory is a `TestDir`** (fresh, short, removed on drop). No Rust source in
//!    the repository names a temp base by hand ([`TEMP_BASES`]: `temp_dir`, `CARGO_TARGET_TMPDIR`, the
//!    `"TMPDIR"`, `"TMP"` and `"TEMP"` variables, a `"/tmp…"`, `"/private/tmp…"` or `"/var/tmp…"` literal),
//!    unless [`ALLOWED`] names the file, with how many such sites it holds and why (the helper itself,
//!    product code, a path string never touched on disk). Test code is scanned too: it is where the
//!    hand-rolled dirs were.
//! 2. **No test child outlives a killed run.** A script that ignores SIGHUP (`trap '' … HUP …`, by name or
//!    number, `nohup`) is not ended by the hangup a dead test's PTY gives it, and an endless loop
//!    (`while :`, `while true`, over lines too) on pipes gets no hangup at all, so such a statement names
//!    `UNTIL_ORPHANED`, the wait that ends when the process that started the script dies.
//!
//! Every `.rs` file under the repository root is scanned, except `target/` and hidden directories (a
//! worktree under `.claude/`), so a new crate is covered without a list; the trees this gate was written
//! for must exist ([`REQUIRED`]). Comment lines (`//`, `//!`, `///`) are skipped, so prose may name what
//! it forbids; string literals are not, since the forbidden names are literals.
//!
//! **Blind spots** (the scan reads text, it does not resolve names): an alias (`use std::env::temp_dir as
//! t;` is caught at the `use`, but not a re-export from another crate), a path assembled from parts
//! (`["/", "tmp"].concat()`), a signal list built at run time, and a statement split so that its
//! `UNTIL_ORPHANED` lands in a later one. clippy's `disallowed-methods` cannot carry rule 1: the crate
//! root allows that lint in unit tests and the integration tests that spawn children allow it file-wide
//! (RFC-0049 R3), so it would miss exactly the test code this rule is about.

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
        9,
        "product: nvim's `'backupskip'` default (`/tmp`, `/private/tmp`, `$TMPDIR`, `$TMP`, `$TEMP`); its \
         tests' glob patterns are strings",
    ),
    (
        "apps/tui/src/shell/tests.rs",
        1,
        "checks that the product's shelltemp dir is under the user's temp dir",
    ),
    (
        "apps/tui/src/app/session/config_defaults_tests.rs",
        2,
        "the `/tmp` (`/private/tmp` on macOS) of the expected `'backupskip'` default",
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

/// Trees that must exist and hold Rust files: a moved tree fails here instead of going unscanned.
const REQUIRED: &[&str] = &[
    "apps/tui/src",
    "apps/tui/tests",
    "apps/tui/benches",
    "crates/core/src",
    "crates/core/tests",
    "fuzz/fuzz_targets",
    "tools/dupfind/src",
];

/// This file: it names what it forbids.
const SELF: &str = "apps/tui/tests/no_stray_scratch_dirs.rs";

/// What names a temp base by hand. An identifier must end there (`temp_dirs` is another name).
const TEMP_BASES: &[&str] = &[
    "temp_dir",
    "CARGO_TARGET_TMPDIR",
    "\"TMPDIR\"",
    "\"TMP\"",
    "\"TEMP\"",
    "\"/tmp",
    "\"/private/tmp",
    "\"/var/tmp",
];

/// The wait a script that would outlive a killed run must use (`hygiene::UNTIL_ORPHANED`).
const UNTIL_ORPHANED: &str = "UNTIL_ORPHANED";

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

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

/// How many times `pat` occurs in `line` as a whole name: an identifier pattern must not run on into one.
fn occurrences(line: &str, pat: &str) -> usize {
    line.match_indices(pat)
        .filter(|(i, _)| {
            let after = line[i + pat.len()..].chars().next();
            let before = line[..*i].chars().next_back();
            let word = pat.chars().next().is_some_and(is_ident);
            !word || (!after.is_some_and(is_ident) && !before.is_some_and(is_ident))
        })
        .count()
}

/// The temp-base sites in `src`: (line, the line).
fn temp_bases(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (n, line) in code_lines(src).into_iter().enumerate() {
        for pat in TEMP_BASES {
            for _ in 0..occurrences(line, pat) {
                out.push((n + 1, line.trim().to_string()));
            }
        }
    }
    out
}

/// `src`'s statements: (first line, the text). A statement ends at a line that ends in `;`, `{` or `}`;
/// a line inside a string that does is a false split, which can only make the gate stricter.
fn statements(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start = 1;
    for (n, line) in code_lines(src).into_iter().enumerate() {
        if cur.is_empty() {
            start = n + 1;
        }
        cur.push_str(line);
        cur.push('\n');
        if line.trim_end().ends_with([';', '{', '}']) {
            out.push((start, std::mem::take(&mut cur)));
        }
    }
    if !cur.trim().is_empty() {
        out.push((start, cur));
    }
    out
}

/// The shell words of a statement's text: string escapes, raw-string fences and `\` line continuations
/// undone, split at blanks and at `;`, `&`, `|`, `(`, `)`, quotes kept in a word (`''` stays a word).
fn shell_words(stmt: &str) -> Vec<String> {
    let text = stmt
        .replace("\\\n", " ")
        .replace("\\n", " ")
        .replace("\\\"", "\"")
        .replace("\\t", " ")
        .replace("r#\"", " \"")
        .replace("\"#", "\" ");
    let mut words = Vec::new();
    let mut w = String::new();
    for c in text.chars() {
        if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')') {
            if !w.is_empty() {
                words.push(std::mem::take(&mut w));
            }
            if !c.is_whitespace() {
                words.push(c.to_string());
            }
        } else {
            w.push(c);
        }
    }
    if !w.is_empty() {
        words.push(w);
    }
    words
}

/// Whether a statement's words make a script that outlives a killed run: `trap '' <signals>` whose
/// signals name SIGHUP (`HUP`, `SIGHUP`, `1`), `nohup`, or `while`/`until` with a condition that never
/// changes (`while :`, `while true`, `until false`).
fn outlives(words: &[String]) -> bool {
    let bare = |w: &str| {
        w.trim_matches(|c| c == '"' || c == '\'' || c == '`')
            .to_string()
    };
    let ends = |w: &str| matches!(w, ";" | "&" | "|" | ")" | "(");
    for (i, w) in words.iter().enumerate() {
        let w = bare(w);
        match w.as_str() {
            "trap" => {
                let action = words.get(i + 1).map(String::as_str);
                if matches!(action, Some("''" | "\"\"")) {
                    let hup = words[i + 2..]
                        .iter()
                        .take_while(|s| !ends(s))
                        .any(|s| matches!(bare(s).as_str(), "HUP" | "SIGHUP" | "1"));
                    if hup {
                        return true;
                    }
                }
            }
            "nohup" => return true,
            "while" | "until" => {
                let cond = words.get(i + 1).map(|s| bare(s));
                let forever = matches!(
                    (w.as_str(), cond.as_deref()),
                    ("while", Some(":" | "true")) | ("until", Some("false"))
                );
                if forever && words.get(i + 2).is_none_or(|s| ends(s) || bare(s) == "do") {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// The statements in `src` that make a script outlive a killed run and do not name [`UNTIL_ORPHANED`]:
/// (first line, the statement's first line).
fn unbounded_hup_ignorers(src: &str) -> Vec<(usize, String)> {
    statements(src)
        .into_iter()
        .filter(|(_, stmt)| !stmt.contains(UNTIL_ORPHANED) && outlives(&shell_words(stmt)))
        .map(|(n, stmt)| (n, stmt.trim().lines().next().unwrap_or("").to_string()))
        .collect()
}

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The `.rs` files under `dir`, skipping `target/` and hidden directories.
fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry"))
        .collect();
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let kind = e.file_type().expect("file type");
        if kind.is_dir() {
            if name != "target" && !name.starts_with('.') {
                walk(&e.path(), out);
            }
        } else if kind.is_file() && name.ends_with(".rs") {
            out.push(e.path());
        }
    }
}

/// Every scanned file, from the repository root, with its text.
fn sources() -> Vec<(String, String)> {
    let root = root();
    for tree in REQUIRED {
        let mut files = Vec::new();
        let dir = root.join(tree);
        assert!(dir.is_dir(), "{tree} is gone: update REQUIRED");
        rust_files(&dir, &mut files);
        assert!(
            !files.is_empty(),
            "{tree} holds no Rust file: update REQUIRED"
        );
    }
    let mut files = Vec::new();
    walk(&root, &mut files);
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

/// The gate rejects what it is for (RFC-0049 R2): planted violations of both rules, in every form the
/// round-1 review planted, are found, and their fixed forms are not.
#[test]
fn the_scan_finds_planted_violations() {
    for (line, sites) in [
        ("let d = std::env::temp_dir().join(\"x\");", 1),
        ("let f: fn() -> PathBuf = std::env::temp_dir;", 1),
        ("use std::env::temp_dir as t;", 1),
        ("let e = std::env::var(\"TMPDIR\");", 1),
        (
            "let e = std::env::var(\"TMP\").or(std::env::var(\"TEMP\"));",
            2,
        ),
        ("let t = env!(\"CARGO_TARGET_TMPDIR\");", 1),
        ("let f = Path::new(\"/tmp/x\");", 1),
        ("let f = Path::new(\"/private/tmp\");", 1),
        ("let f = Path::new(\"/var/tmp/x\");", 1),
        ("let d = TestDir::new(\"x\");", 0),
        ("e.temp_dirs = vec![];", 0),
        ("let t = my_temp_dir_name();", 0),
        ("    // std::env::temp_dir() in prose", 0),
    ] {
        assert_eq!(temp_bases(line).len(), sites, "{line}");
    }

    for script in [
        "    let s = \"trap '' HUP; echo READY; sleep 300\";\n",
        "    let s = \"trap '' TERM HUP; echo READY; sleep 300\";\n",
        "    let s = \"trap '' 1; echo READY; sleep 300\";\n",
        "    let s = \"trap \\\"\\\" SIGHUP; sleep 300\";\n",
        "    let s = format!(\n        \"trap '' HUP TERM; echo READY; \\\n         sleep 30\",\n    );\n",
        "    sh(\"nohup sleep 300 &\");\n",
        "    sh(\"echo READY; while :; do sleep 1; done\");\n",
        "const S: &str = r#\"echo READY\nwhile :\ndo\n  sleep 1\ndone\n\"#;\n",
        "const S: &str = r#\"while true\ndo sleep 1; done\n\"#;\n",
        "    sh(\"until false; do sleep 1; done\");\n",
    ] {
        assert_eq!(unbounded_hup_ignorers(script).len(), 1, "{script}");
    }
    for script in [
        "    let s = format!(\n        \"trap '' HUP; echo READY; {}\",\n        crate::UNTIL_ORPHANED\n    );\n",
        "    let s = \"trap 'exit 0' HUP; trap '' TERM; sleep 3\";\n",
        "    let s = \"trap '' TERM; sleep 3\";\n",
        "    sh(\"while [ ! -f go ]; do sleep 1; done\");\n",
        "    while let Some(x) = it.next() {\n",
        "    while true_flag {\n",
    ] {
        assert!(unbounded_hup_ignorers(script).is_empty(), "{script}");
    }
}
