//! The gate of two test-hygiene rules (#2023, #2202, #1589, #2000, #2311), whose one owner is
//! `tests/support/hygiene.rs`:
//!
//! 1. **Every test scratch directory is a `TestDir`** (fresh, short, removed on drop). No Rust source in
//!    the repository names a temp base by hand ([`TEMP_BASES`]: `temp_dir`, `CARGO_TARGET_TMPDIR`, the
//!    `"TMPDIR"`, `"TMP"` and `"TEMP"` variables, `$TMPDIR` and `${TMPDIR` in a script, `mktemp`; and
//!    [`TEMP_PATHS`]: `/tmp`, `/private/tmp` or `/var/tmp` in a string literal, at its start or after a
//!    blank, `=`, a quote or `:`, as in `"mkdir -p /tmp/x"`), unless [`ALLOWED`] names the file, with how
//!    many such sites it holds and why (the helper itself, product code, a path string never touched on
//!    disk). Test code is scanned too: it is where the hand-rolled dirs were.
//! 2. **No test child outlives a killed run.** A script that ignores SIGHUP (`trap '' … HUP …`, also
//!    `trap -- ''`, by name or number, `nohup`) is not ended by the hangup a dead test's PTY gives it, and
//!    an endless loop (`while :`, `while true`, `until false`, its `do` on the same line or the next) on
//!    pipes gets no hangup at all, so such a statement names `UNTIL_ORPHANED`, the wait that ends when the
//!    process that started the script dies.
//!
//! Every `.rs` file under the repository root is scanned, except `target/` and hidden directories (a
//! worktree under `.claude/`), so a new crate is covered without a list; the trees this gate was written
//! for must exist ([`REQUIRED`]). A small lexer ([`lex`]) blanks comments first (`//` to the line end, also
//! after code, and `/* */`), so prose may name what it forbids; string literals are kept, since the
//! forbidden names are literals.
//!
//! **Blind spots** (the scan reads text, it does not resolve names or run shell):
//! - an alias (`use std::env::temp_dir as t;` is caught at the `use`, but not a re-export from another
//!   crate), and a path assembled from parts (`["/", "tmp"].concat()`) or after another character
//!   (`${TMPDIR:-/tmp}` is caught by its `${TMPDIR`, a bare `-/tmp` or `,/tmp` is not);
//! - a loop whose condition never changes but is not `:`, `true` or `false` (`while sleep 1; do`,
//!   `while [ 1 ]; do`): whether a condition changes is the script's meaning, not its text;
//! - a signal list built at run time, and a statement split so that its `UNTIL_ORPHANED` lands in a later
//!   one.
//!
//! **Accepted false positives:** a string literal is read as a script whatever it is, so a message whose
//! prose reads as one (`"then nohup it"`, `"trap '' HUP"`) is flagged; reword it. Prose with a loop word is
//! not, since a loop needs its `do` (`"retry while true; then give up"` passes).
//!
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
        3,
        "link target strings, never touched on disk",
    ),
    (
        "apps/tui/src/remote/transport.rs",
        1,
        "an SSH argument string the transport refuses, never run",
    ),
    (
        "apps/tui/src/app/ex_more.rs",
        1,
        "a `:cd -` target string, never touched on disk",
    ),
    (
        "apps/tui/src/child/env/tests.rs",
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

/// What names a temp base by hand anywhere in code, strings included. An identifier pattern must end
/// there (`temp_dirs` is another name).
const TEMP_BASES: &[&str] = &[
    "temp_dir",
    "CARGO_TARGET_TMPDIR",
    "\"TMPDIR\"",
    "\"TMP\"",
    "\"TEMP\"",
    "$TMPDIR",
    "${TMPDIR",
    "mktemp",
];

/// The temp dirs a string literal names by path: at its start or after a blank, `=`, a quote or `:`
/// (`"mkdir -p /tmp/x"`, `"TMPDIR=/tmp"`, `"file:/tmp/x"`), not inside another path (`/a/tmp`).
const TEMP_PATHS: &[&str] = &["/tmp", "/private/tmp", "/var/tmp"];

/// The wait a script that would outlive a killed run must use (`hygiene::UNTIL_ORPHANED`).
const UNTIL_ORPHANED: &str = "UNTIL_ORPHANED";

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `src` lexed: its text with every comment blanked (`//` to the line end and nested `/* */`, newlines
/// kept so line numbers hold; a `//` inside a string is no comment), and its string literals, plain and
/// raw: (line, content with escapes undone). A char literal (`'"'`) opens no string.
fn lex(src: &str) -> (String, Vec<(usize, String)>) {
    let s: Vec<char> = src.chars().collect();
    let mut code = String::with_capacity(src.len());
    let mut strings = Vec::new();
    let mut line = 1;
    let mut i = 0;
    let at = |i: usize| s.get(i).copied();
    // An `r` opens a raw string unless it ends a name; `br` does too.
    let raw_prefix = |i: usize| {
        let before = |k: usize| k > 0 && is_ident(s[k - 1]);
        !before(i) || (s[i - 1] == 'b' && !before(i - 1))
    };
    while i < s.len() {
        let c = s[i];
        if c == '/' && at(i + 1) == Some('/') {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == Some('*') {
            let mut depth = 0;
            while i < s.len() {
                if s[i] == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if s[i] == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if s[i] == '\n' {
                        code.push('\n');
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if c == '"' {
            let start = line;
            let mut content = String::new();
            code.push(c);
            i += 1;
            while i < s.len() && s[i] != '"' {
                code.push(s[i]);
                if s[i] == '\n' {
                    line += 1;
                }
                if s[i] == '\\' && i + 1 < s.len() {
                    let e = s[i + 1];
                    code.push(e);
                    i += 2;
                    match e {
                        'n' => content.push('\n'),
                        't' => content.push('\t'),
                        '\n' => {
                            line += 1;
                            content.push(' ');
                            while i < s.len() && s[i].is_whitespace() {
                                if s[i] == '\n' {
                                    line += 1;
                                }
                                code.push(s[i]);
                                i += 1;
                            }
                        }
                        e => content.push(e),
                    }
                } else {
                    content.push(s[i]);
                    i += 1;
                }
            }
            code.push('"');
            i += 1;
            strings.push((start, content));
        } else if c == 'r' && raw_prefix(i) && {
            let mut j = i + 1;
            while at(j) == Some('#') {
                j += 1;
            }
            at(j) == Some('"')
        } {
            let start = line;
            let mut j = i + 1;
            while s[j] == '#' {
                j += 1;
            }
            let hashes = j - i - 1;
            code.extend(&s[i..=j]);
            i = j + 1;
            let closes = |k: usize| s[k] == '"' && (1..=hashes).all(|h| at(k + h) == Some('#'));
            let mut content = String::new();
            while i < s.len() && !closes(i) {
                if s[i] == '\n' {
                    line += 1;
                }
                content.push(s[i]);
                code.push(s[i]);
                i += 1;
            }
            let end = (i + 1 + hashes).min(s.len());
            code.extend(&s[i.min(s.len())..end]);
            i = end;
            strings.push((start, content));
        } else if c == '\'' && (at(i + 1) == Some('\\') || at(i + 2) == Some('\'')) {
            // A char literal, not a lifetime: copied whole, so its quote opens nothing.
            code.push(c);
            i += 1;
            if at(i) == Some('\\') {
                code.extend(&s[i..(i + 2).min(s.len())]);
                i += 2;
            }
            while i < s.len() {
                code.push(s[i]);
                i += 1;
                if s[i - 1] == '\'' {
                    break;
                }
            }
        } else {
            if c == '\n' {
                line += 1;
            }
            code.push(c);
            i += 1;
        }
    }
    (code, strings)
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

/// How many times `pat` starts a path in `s`: at its start or after a blank, `=`, a quote or `:`.
fn path_occurrences(s: &str, pat: &str) -> usize {
    s.match_indices(pat)
        .filter(|(i, _)| {
            s[..*i]
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | ':'))
        })
        .count()
}

/// The temp-base sites in `src`: (line, the line).
fn temp_bases(src: &str) -> Vec<(usize, String)> {
    let (code, strings) = lex(src);
    let lines: Vec<&str> = code.lines().collect();
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        for pat in TEMP_BASES {
            for _ in 0..occurrences(line, pat) {
                out.push((n + 1, line.trim().to_string()));
            }
        }
    }
    for (n, s) in strings {
        for pat in TEMP_PATHS {
            for _ in 0..path_occurrences(&s, pat) {
                let line = lines.get(n - 1).map_or("", |l| l.trim());
                out.push((n, line.to_string()));
            }
        }
    }
    out.sort();
    out
}

/// `src`'s statements: (first line, the text). A statement ends at a line that ends in `;`, `{` or `}`;
/// a line inside a string that does is a false split, which can only make the gate stricter.
fn statements(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start = 1;
    let (code, _) = lex(src);
    for (n, line) in code.lines().enumerate() {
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

/// Whether a statement's words make a script that outlives a killed run: `trap [--] '' <signals>` whose
/// signals name SIGHUP (`HUP`, `SIGHUP`, `1`), `nohup`, or a `while`/`until` loop (its `do` follows) with
/// a condition that never changes (`while :`, `while true`, `until false`).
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
                // `trap -- '' HUP`: `--` only ends the options.
                let a = i + 1 + usize::from(words.get(i + 1).is_some_and(|s| s == "--"));
                let action = words.get(a).map(String::as_str);
                if matches!(action, Some("''" | "\"\"")) {
                    let hup = words[a + 1..]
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
                // The loop's `do` follows (after a `;` or a line end), or the statement ends: prose
                // in a message (`"retry while true; then give up"`) has no `do`.
                let next = |k: usize| words.get(i + k).map(|s| bare(s));
                let is_loop = match next(2).as_deref() {
                    None | Some("do") => true,
                    Some(";") => next(3).as_deref() == Some("do"),
                    _ => false,
                };
                if forever && is_loop {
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
        // Round 2: a temp path inside a script, `mktemp`, `$TMPDIR`.
        ("sh(\"mkdir -p /tmp/x && cd /tmp/x\");", 2),
        ("let s = \"TMPDIR=/tmp sh -c true\";", 1),
        ("let u = \"file:/tmp/pic.png\";", 1),
        ("sh(\"cp a '/tmp/b'\");", 1),
        ("sh(\"echo a\\n/tmp/b\");", 1),
        ("const S: &str = r#\"cd /tmp\"#;", 1),
        ("sh(\"d=$(mktemp -d)\");", 1),
        ("sh(\"cd $TMPDIR\");", 1),
        ("sh(\"cd ${TMPDIR}/x\");", 1),
        ("let p = \"/a/tmp/b\";", 0),
        ("let u = \"http://x/tmp\";", 0),
        // Comments go first, wherever they are; a `//` or quote inside a literal is no comment.
        ("let c = '\"'; // std::env::temp_dir()", 0),
        (
            "let x = 1; /* std::env::temp_dir()\n \"/tmp\" /* nested */ */ let y = 2;",
            0,
        ),
        // A site between the inner and the outer close is still inside the comment.
        ("/* a /* b */ std::env::temp_dir() */ let y = 2;", 0),
        ("let u = \"http://a\"; let t = std::env::temp_dir();", 1),
        ("let q = '\\''; let t = std::env::temp_dir();", 1),
        ("fn f<'a>(s: &'a str) { std::env::temp_dir(); }", 1),
    ] {
        assert_eq!(temp_bases(line).len(), sites, "{line}");
    }
    // The lexer keeps line numbers across a block comment and a raw string.
    let src = "/* a\nb */ let s = r#\"x\ny\"#;\nlet d = std::env::temp_dir();\n";
    assert_eq!(
        temp_bases(src),
        [(4, "let d = std::env::temp_dir();".to_string())]
    );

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
        "    let s = \"trap -- '' HUP; echo READY; sleep 300\";\n",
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
        // Round 2: a comment after code, a block comment, prose with a loop word.
        "    let s = \"echo hi\"; // trap '' HUP; sleep 300\n",
        "    /* trap '' HUP;\n       nohup sleep 300 */\n",
        "    bail!(\"retry while true; then give up\");\n",
    ] {
        assert!(unbounded_hup_ignorers(script).is_empty(), "{script}");
    }
    // The blind spots the module doc names: a fix that catches one updates the doc and moves it up.
    for script in [
        "    sh(\"while sleep 1; do :; done\");\n",
        "    sh(\"while [ 1 ]; do sleep 1; done\");\n",
    ] {
        assert!(unbounded_hup_ignorers(script).is_empty(), "{script}");
    }
}
