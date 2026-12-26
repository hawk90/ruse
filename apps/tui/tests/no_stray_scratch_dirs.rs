//! The gate of the test-hygiene rules (#2023, #2202, #1589, #2000, #2311, #2794), whose one owner is
//! `tests/support/hygiene.rs`:
//!
//! 1. **Every test scratch directory is a `TestDir`** (fresh, short, removed on drop). No Rust source in
//!    the repository names a temp base by hand ([`TEMP_BASES`]: `temp_dir`, `CARGO_TARGET_TMPDIR`, the
//!    `"TMPDIR"`, `"TMP"` and `"TEMP"` variables, `$TMPDIR` and `${TMPDIR` in a script, `mktemp`; and
//!    [`TEMP_PATHS`]: `/tmp`, `/private/tmp` or `/var/tmp` in a string literal, not inside another path
//!    or name and not the start of a longer one, as in `"mkdir -p /tmp/x"` or `">/tmp/err"`, not in
//!    `"/a/tmp"` or `"/tmpfs"`), unless [`ALLOWED`] names the file, with how
//!    many such sites it holds and why (the helper itself, product code, a path string never touched on
//!    disk). Test code is scanned too: it is where the hand-rolled dirs were.
//! 2. **No test child outlives a killed run** (#2311, #2552). A script that ignores SIGHUP (`trap '' …
//!    HUP …`, also `trap -- ''`, by name in any case or number, `nohup`) is not ended by the hangup a dead test's PTY
//!    gives it, and a script on pipes gets no hangup at all, so a statement that would wait past its test
//!    names a lifeline ([`LIFELINES`]: `UNTIL_ORPHANED`, the wait that ends when the process that started
//!    the script or the test dies; `ALIVE`, the check a poll loop makes each round; or a `kill -0` of its
//!    own). Such a statement holds an endless loop (`while :`, `while true`, `until false`, also in a
//!    subshell, `while (true)`, its `do` on the same line or the next, in a multi-line string too), a poll loop (a `while`/`until` loop that sleeps: its condition, a file or a
//!    log line, may never come), or a long sleep (`sleep N`, `N` of [`LONG_SLEEP`] seconds or more).
//! 3. **One builder writes the fake language servers' frames** (#2547, #2529): a string that holds both
//!    `printf` and `Content-Length` (a frame an `sh` script writes) is in `tests/support/fake_lsp.rs`
//!    only, which writes a reply only after its request is read and runs the same under dash, unless
//!    [`FRAME_WRITERS`] names the file with how many and why.
//! 4. **No test moves its process's working directory** (#2551 merge gate): the working directory is the
//!    process's, and every other test of the binary shares it, so one that spawns a shell or reads a
//!    relative path meanwhile runs in the wrong (or a removed) directory. `set_current_dir` and `chdir(`
//!    appear only where [`CWD_CHANGERS`] names the file with how many and why (the product's `:cd`, a
//!    forked child before its `execve`); a `use` that names `chdir` or `fchdir` (an alias) counts too. A
//!    headless session refuses `:cd` (`Session::cwd_pinned`, the error `CD_PINNED`) and moves nothing; a
//!    test's refused `:cd` panics after the key. `:cd` is tested on the PTY `Editor`, a process of its own.
//! 5. **No test child reaches the runner's terminal** (#2794): a string literal that names the binary under
//!    test (`CARGO_BIN_EXE_…`) is in `tests/support/mod.rs` only, whose `support::ruse` starts it
//!    `hygiene::detached` (its own session, no controlling terminal) and whose `Editor` forks it on a pty
//!    of its own, unless [`BIN_NAMERS`] names the file with how many and why. A `Command` built from the
//!    path elsewhere would keep the runner's session, and its `/dev/tty` would be the developer's terminal.
//!
//! Every `.rs` file under the repository root is scanned, except `target/` and hidden directories (a
//! worktree under `.claude/`), so a new crate is covered without a list; the trees this gate was written
//! for must exist ([`REQUIRED`]). A small lexer ([`lex`]) blanks comments first (`//` to the line end, also
//! after code, and `/* */`), so prose may name what it forbids; string literals are kept, since the
//! forbidden names are literals.
//!
//! **Blind spots** (the scan reads text, it does not resolve names or run shell):
//! - an alias (`use std::env::temp_dir as t;` is caught at the `use`, but not a re-export from another
//!   crate), and a path assembled from parts (`["/", "tmp"].concat()`);
//! - a doc comment: comments are blanked, doc comments too, so a doctest that names a temp base or runs a
//!   script is not scanned (none of the crates here runs doctests that spawn children; #2559);
//! - a busy loop that never sleeps and whose condition never changes but is not `:`, `true` or `false`
//!   (`while [ 1 ]; do :; done`): whether a condition changes is the script's meaning, not its text;
//! - a wait with no loop (`read x <fifo`, `: <fifo`: a FIFO nobody opens), and a sleep whose length is a
//!   variable;
//! - a lifeline that is named but does not guard the wait (`kill -0` elsewhere in the statement);
//! - a script in another file (`tests/fixtures/lsp/scripted_server.py` watches its parent and the test
//!   itself, `watch_test`, #2599);
//! - a signal list built at run time, and a statement split so that its lifeline lands in a later one.
//!
//! A statement that runs on a PTY needs no lifeline: the dead test's master hangs it up. [`HUNG_UP`] names
//! those files with their counts.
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
#[path = "../../../crates/core/tests/support/source_scan.rs"]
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
        "apps/tui/src/platform/shell/temp.rs",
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
        8,
        "product: nvim's `'backupskip'` default (`/tmp`, `/private/tmp`, `$TMPDIR`, `$TMP`, `$TEMP`); its \
         tests' glob patterns are strings",
    ),
    (
        "apps/tui/src/platform/shell/tests.rs",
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
        "apps/tui/src/syntax/highlight/org.rs",
        3,
        "link target strings, never touched on disk",
    ),
    (
        "apps/tui/src/remote/transport.rs",
        1,
        "an SSH argument string the transport refuses, never run",
    ),
    (
        "apps/tui/src/app/ex/more.rs",
        1,
        "a `:cd -` target string, never touched on disk",
    ),
    (
        "apps/tui/src/platform/child/env/tests.rs",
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

/// What a statement that would outlive a killed run names: the wait `hygiene::UNTIL_ORPHANED`, the poll
/// check `hygiene::ALIVE` (also as the builder's `{ALIVE}`), or a `kill -0` of its own.
const LIFELINES: &[&str] = &["UNTIL_ORPHANED", "ALIVE", "kill -0"];

/// The files whose flagged statements run on a PTY (a `:terminal`, `UnixPty`), with how many and why: a
/// dead test closes the master, and the hangup ends the session's shell and its group, so these need no
/// lifeline (#2552's class P). A count that changes fails, so a new site is judged, not waved through.
const HUNG_UP: &[(&str, usize, &str)] = &[
    (
        "apps/tui/src/app/session/ex/exec/shell.rs",
        1,
        "the `:terminal` name test: `sleep 30` is the terminal's shell, on a PTY",
    ),
    (
        "apps/tui/src/platform/pty/lifecycle_tests.rs",
        6,
        "`UnixPty::spawn_detached` children, hung up when the test's master closes",
    ),
    (
        "apps/tui/src/platform/pty.rs",
        1,
        "a `UnixPty::spawn` child and its background `sleep`, in the PTY's group",
    ),
    (
        "apps/tui/src/vterm/buffer.rs",
        2,
        "`Terminal::spawn_detached` children on a PTY, hung up when the test's master closes",
    ),
    (
        "apps/tui/tests/pty_intercepts.rs",
        2,
        "a `:terminal` command typed into the editor, on its PTY, and the assert on its name",
    ),
    (
        "apps/tui/tests/pty_sched.rs",
        1,
        "a line typed into the editor's `:terminal`",
    ),
    (
        "apps/tui/tests/pty_terminal_keys.rs",
        2,
        "lines typed into the editor's `:terminal`",
    ),
];

/// The shortest `sleep` that counts as long: a killed run's child would outlive it by that much.
const LONG_SLEEP: f64 = 10.0;

/// The files that may change a process's working directory (rule 4), with how many sites and why.
const CWD_CHANGERS: &[(&str, usize, &str)] = &[
    (
        "apps/tui/src/app/ex/more.rs",
        1,
        "product: `:cd` (`change_dir`); a headless session refuses it (`Session::cwd_pinned`, `CD_PINNED`)",
    ),
    (
        "apps/tui/tests/support/mod.rs",
        2,
        "in the forked child before its `execve`: the PTY `Editor`'s own process",
    ),
    (
        "apps/tui/benches/sched_latency.rs",
        1,
        "in the forked child before its `execve`",
    ),
];

/// The file that starts the binary under test (rule 5): `support::ruse` and `Editor::spawn`.
const BIN_SPAWNER: &str = "apps/tui/tests/support/mod.rs";

/// The files besides [`BIN_SPAWNER`] that may name the binary under test (rule 5): (path, how many such
/// strings, why).
const BIN_NAMERS: &[(&str, usize, &str)] = &[
    (
        "apps/tui/benches/sched_latency.rs",
        1,
        "forkpty: the editor in a session of its own, the pty its controlling terminal",
    ),
    (
        "apps/tui/tests/agent_client.rs",
        2,
        "`ruse agent` through the product's `Spec` (`ChildClass::Transport`), the spawn policy under test",
    ),
    (
        "apps/tui/tests/agent_mock_ssh.rs",
        1,
        "the `ruse` the mock ssh runs, started by `support::ruse` (`ruse ssh`) or the product's `Spec`",
    ),
];

/// The fake-server builder: the one file that writes frames from `sh`.
const FRAME_BUILDER: &str = "apps/tui/tests/support/fake_lsp.rs";

/// The files besides [`FRAME_BUILDER`] that may hold a frame-writing script: (path, how many such
/// strings, why).
const FRAME_WRITERS: &[(&str, usize, &str)] = &[(
    "apps/tui/src/lsp/client.rs",
    1,
    "the lane-bound flood: a loop of computed, unsolicited frames (no reply among them)",
)];

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `src` lexed: its text with every comment blanked (`//` to the line end and nested `/* */`, newlines
/// kept so line numbers hold; a `//` inside a string is no comment), and its string literals, plain and
/// raw: (line, content with escapes undone). A char literal (`'"'`) opens no string.
fn lex(src: &str) -> (String, Vec<(usize, String)>) {
    let (code, strings, _) = lex_lines(src);
    (code, strings)
}

/// [`lex`], with the lines whose end lies inside a string literal (a script's line in a multi-line string).
fn lex_lines(
    src: &str,
) -> (
    String,
    Vec<(usize, String)>,
    std::collections::BTreeSet<usize>,
) {
    let s: Vec<char> = src.chars().collect();
    let mut code = String::with_capacity(src.len());
    let mut strings = Vec::new();
    let mut open = std::collections::BTreeSet::new();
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
                    open.insert(line);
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
                            open.insert(line);
                            line += 1;
                            content.push(' ');
                            while i < s.len() && s[i].is_whitespace() {
                                if s[i] == '\n' {
                                    open.insert(line);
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
                    open.insert(line);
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
    (code, strings, open)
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

/// How many times `pat` names a temp base in `s` (#2559): not inside another path or name (the char before
/// is none of a letter, a digit, `_`, `/` or `.`: `/a/tmp`, `x.tmp` and `http://x/tmp` are not, `>/tmp/x`,
/// `2>/tmp/err` and `${TMPDIR:-/tmp}` are), and not the start of a longer name (the char after is none of a
/// letter, a digit, `_`, `-` or `.`: `/tmpfs` is not).
fn path_occurrences(s: &str, pat: &str) -> usize {
    let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    s.match_indices(pat)
        .filter(|(i, _)| {
            let before = s[..*i].chars().next_back();
            let after = s[i + pat.len()..].chars().next();
            !before.is_some_and(|c| name(c) || matches!(c, '/' | '.'))
                && !after.is_some_and(|c| name(c) || matches!(c, '-' | '.'))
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

/// `src`'s statements: (first line, the text). A statement ends at a line that ends in `;`, `{` or `}`,
/// unless that line's end lies inside a string literal: a script's `while true;` line, its `do` on the
/// next, is one statement (#2559).
fn statements(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start = 1;
    let (code, _, open) = lex_lines(src);
    for (n, line) in code.lines().enumerate() {
        if cur.is_empty() {
            start = n + 1;
        }
        cur.push_str(line);
        cur.push('\n');
        if line.trim_end().ends_with([';', '{', '}']) && !open.contains(&(n + 1)) {
            out.push((start, std::mem::take(&mut cur)));
        }
    }
    if !cur.trim().is_empty() {
        out.push((start, cur));
    }
    out
}

/// The shell words of a statement's text: string escapes, raw-string fences and `\` line continuations
/// undone, split at blanks and at `;`, `&`, `|`, `(`, `)` (each a word of its own) and at `[`, `]`, `{`,
/// `}`, `,` (dropped: the Rust around a script, `.args(["-c", "sleep 600"])`, and a shell group's braces),
/// quotes kept in a word (`''` stays a word).
fn shell_words(stmt: &str) -> Vec<String> {
    let text = stmt
        .replace("\\\n", " ")
        .replace("\\n", " ")
        .replace("\\r", " ")
        .replace("\\\"", "\"")
        .replace("\\t", " ")
        .replace("r#\"", " \"")
        .replace("\"#", "\" ");
    let mut words = Vec::new();
    let mut w = String::new();
    for c in text.chars() {
        if c.is_whitespace()
            || matches!(c, ';' | '&' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | ',')
        {
            if !w.is_empty() {
                words.push(std::mem::take(&mut w));
            }
            if matches!(c, ';' | '&' | '|' | '(' | ')') {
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

/// The seconds a `sleep` argument names: a number, with an optional `s`, `m`, `h` or `d` unit.
fn seconds(arg: &str) -> Option<f64> {
    let (num, unit) = match arg.char_indices().last()? {
        (i, 's') => (&arg[..i], 1.0),
        (i, 'm') => (&arg[..i], 60.0),
        (i, 'h') => (&arg[..i], 3600.0),
        (i, 'd') => (&arg[..i], 86400.0),
        _ => (arg, 1.0),
    };
    num.parse::<f64>().ok().map(|n| n * unit)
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
                    let hup = words[a + 1..].iter().take_while(|s| !ends(s)).any(|s| {
                        // sh and bash take a signal name in any case (`trap '' hup`, #2559).
                        let sig = bare(s).to_ascii_uppercase();
                        matches!(sig.as_str(), "HUP" | "SIGHUP" | "1")
                    });
                    if hup {
                        return true;
                    }
                }
            }
            "nohup" => return true,
            "while" | "until" => {
                let next = |k: usize| words.get(i + k).map(|s| bare(s));
                // A condition in a subshell (`while (true); do`, #2559) is the word inside its parens.
                let (cond, after) =
                    if next(1).as_deref() == Some("(") && next(3).as_deref() == Some(")") {
                        (next(2), 4)
                    } else {
                        (next(1), 2)
                    };
                let forever = matches!(
                    (w.as_str(), cond.as_deref()),
                    ("while", Some(":" | "true")) | ("until", Some("false"))
                );
                // The loop's `do` follows (after a `;` or a line end), or the statement ends: prose
                // in a message (`"retry while true; then give up"`) has no `do`.
                let is_loop = match next(after).as_deref() {
                    None | Some("do") => true,
                    Some(";") => next(after + 1).as_deref() == Some("do"),
                    _ => false,
                };
                if forever && is_loop {
                    return true;
                }
                // A poll: a loop of this statement that sleeps (in its condition or its body), whatever
                // its condition.
                let polls = words[i + 1..]
                    .iter()
                    .take_while(|s| bare(s) != "done")
                    .any(|s| bare(s) == "sleep");
                if polls {
                    return true;
                }
            }
            "sleep" => {
                // Its length is the next word, past the parens and the `.arg` of a Rust
                // `Command::new("sleep").arg("600")`.
                let secs = words[i + 1..]
                    .iter()
                    .find(|s| !matches!(s.as_str(), "(" | ")" | ".arg" | ".args"))
                    .and_then(|s| seconds(&bare(s)));
                if secs.is_some_and(|n| n >= LONG_SLEEP) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// The statements in `src` that make a script outlive a killed run and name none of the [`LIFELINES`]:
/// (first line, the statement's first line).
fn unbounded_hup_ignorers(src: &str) -> Vec<(usize, String)> {
    statements(src)
        .into_iter()
        .filter(|(_, stmt)| {
            !LIFELINES.iter().any(|l| stmt.contains(l)) && outlives(&shell_words(stmt))
        })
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
    let mut seen = std::collections::BTreeSet::new();
    for (rel, text) in sources() {
        let sites = unbounded_hup_ignorers(&text);
        if let Some((_, n, _)) = HUNG_UP.iter().find(|(p, ..)| *p == rel) {
            seen.insert(rel.clone());
            if sites.len() == *n {
                continue;
            }
            problems.push(format!(
                "{rel}: {} flagged statements, HUNG_UP says {n}: {sites:?}",
                sites.len()
            ));
            continue;
        }
        for (line, text) in sites {
            problems.push(format!(
                "{rel}:{line}: a script that ignores SIGHUP, loops, polls or sleeps long, without \
                 `UNTIL_ORPHANED` or `ALIVE`, outlives a killed test run (#2311, #2552): `{text}`"
            ));
        }
    }
    for (p, n, _) in HUNG_UP {
        if !seen.contains(*p) {
            problems.push(format!(
                "{p}: HUNG_UP says {n}, the file is gone: drop the entry"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The lines of `src` (comments blanked) that change the process's working directory, one entry a site:
/// each `set_current_dir`, each call `chdir(` (also `fchdir(`, any crate's: `libc`, `nix`, `rustix`), and
/// each `chdir` or `fchdir` a `use` names (`use libc::chdir as cd;` hides the call `cd(p)`), a `use` that
/// spans lines included.
fn cwd_changers(src: &str) -> Vec<usize> {
    let (code, _) = lex(src);
    let mut in_use = false;
    code.lines()
        .enumerate()
        .flat_map(|(i, line)| {
            let t = line.trim_start();
            let t = t.strip_prefix("pub").map_or(t, |r| {
                r.strip_prefix(|c: char| c == '(')
                    .and_then(|r| r.split_once(')'))
                    .map_or(r, |(_, r)| r)
                    .trim_start()
            });
            in_use |= t.starts_with("use ");
            let mut n = occurrences(line, "set_current_dir") + line.matches("chdir(").count();
            if in_use {
                n += occurrences(line, "chdir") + occurrences(line, "fchdir");
                in_use = !line.contains(';');
            }
            std::iter::repeat_n(i + 1, n)
        })
        .collect()
}

#[test]
fn no_test_moves_its_process_working_directory() {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (rel, text) in sources() {
        let sites = cwd_changers(&text);
        if sites.is_empty() {
            continue;
        }
        seen.insert(rel.clone());
        match CWD_CHANGERS.iter().find(|(p, ..)| *p == rel) {
            Some((_, n, _)) if *n == sites.len() => {}
            _ => problems.push(format!(
                "{rel}:{sites:?}: moves the process's working directory, which every test of the binary \
                 shares: test `:cd` on the PTY `Editor` (tests/support), or name the file in CWD_CHANGERS \
                 with why (#2551)"
            )),
        }
    }
    for (p, n, _) in CWD_CHANGERS {
        if !seen.contains(*p) {
            problems.push(format!(
                "{p}: CWD_CHANGERS says {n}, it has none: drop the entry"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Rule 4 finds a planted change of the working directory, and not one in a comment.
#[test]
fn the_cwd_scan_finds_planted_changes() {
    for (src, want) in [
        ("std::env::set_current_dir(&d).unwrap();", vec![1]),
        (
            "use std::env::set_current_dir;\nset_current_dir(d);",
            vec![1, 2],
        ),
        ("unsafe { libc::chdir(p) };", vec![1]),
        ("unsafe { libc::fchdir(fd) };", vec![1]),
        ("nix::unistd::chdir(p).unwrap();", vec![1]),
        ("rustix::process::fchdir(fd).unwrap();", vec![1]),
        ("use libc::chdir as cd;\nunsafe { cd(p) };", vec![1]),
        (
            "pub(crate) use nix::unistd::{\n    chdir as go,\n};\ngo(p);",
            vec![2],
        ),
        ("use libc::fchdir;", vec![1]),
        ("use std::env;\nlet chdir_count = 0;", vec![]),
        ("// std::env::set_current_dir(d)", vec![]),
        ("let s = my_set_current_dir_name();", vec![]),
    ] {
        assert_eq!(cwd_changers(src), want, "{src}");
    }
}

/// The lines of the string literals in `src` that name a binary Cargo built (`CARGO_BIN_EXE_…`).
fn bin_names(src: &str) -> Vec<usize> {
    let (_, strings) = lex(src);
    strings
        .into_iter()
        .filter(|(_, s)| s.contains("CARGO_BIN_EXE_"))
        .map(|(line, _)| line)
        .collect()
}

#[test]
fn every_test_spawn_of_the_binary_leaves_the_runners_terminal() {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (rel, text) in sources() {
        let sites = bin_names(&text);
        if sites.is_empty() || rel == BIN_SPAWNER {
            continue;
        }
        seen.insert(rel.clone());
        match BIN_NAMERS.iter().find(|(p, ..)| *p == rel) {
            Some((_, n, _)) if *n == sites.len() => {}
            Some((_, n, _)) => problems.push(format!(
                "{rel}:{sites:?}: has {}, BIN_NAMERS says {n}",
                sites.len()
            )),
            None => problems.push(format!(
                "{rel}:{sites:?}: names the binary under test outside `tests/support/mod.rs`; a child \
                 spawned from it keeps the runner's controlling terminal: start it with `support::ruse()` \
                 (#2794), or name the file in BIN_NAMERS with why"
            )),
        }
    }
    for (p, n, _) in BIN_NAMERS {
        if !seen.contains(*p) {
            problems.push(format!(
                "{p}: BIN_NAMERS says {n}, it has none: drop the entry"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Rule 5 finds a planted name of the binary, and not one in a comment.
#[test]
fn the_binary_scan_finds_planted_names() {
    for (src, want) in [
        (
            "let c = Command::new(env!(\"CARGO_BIN_EXE_ruse\"));",
            vec![1],
        ),
        (
            "let p =\n    option_env!(\"CARGO_BIN_EXE_other\");",
            vec![2],
        ),
        ("// Command::new(env!(\"CARGO_BIN_EXE_ruse\"))", vec![]),
        ("let c = support::ruse();", vec![]),
    ] {
        assert_eq!(bin_names(src), want, "{src}");
    }
}

/// The string literals in `src` that write a frame from `sh` (`printf` and `Content-Length` both).
fn frame_writers(src: &str) -> Vec<usize> {
    let (_, strings) = lex(src);
    strings
        .into_iter()
        .filter(|(_, s)| s.contains("printf") && s.contains("Content-Length"))
        .map(|(n, _)| n)
        .collect()
}

#[test]
fn every_fake_server_frame_comes_from_the_builder() {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeMap::new();
    let mut builder = 0;
    for (rel, text) in sources() {
        let sites = frame_writers(&text);
        if rel == FRAME_BUILDER {
            builder = sites.len();
            continue;
        }
        if sites.is_empty() {
            continue;
        }
        seen.insert(rel.clone(), sites.len());
        match FRAME_WRITERS.iter().find(|(p, ..)| *p == rel) {
            Some((_, n, _)) if *n == sites.len() => {}
            _ => problems.push(format!(
                "{rel}:{sites:?}: an `sh` script writes a frame by hand: build the fake server with \
                 `FakeServer` ({FRAME_BUILDER}), which writes a reply only after its request is read and \
                 runs the same under dash (#2547, #2529)"
            )),
        }
    }
    for (p, n, _) in FRAME_WRITERS {
        if !seen.contains_key(*p) {
            problems.push(format!(
                "{p}: FRAME_WRITERS says {n}, it has none: drop the entry"
            ));
        }
    }
    assert!(
        builder > 0,
        "{FRAME_BUILDER} writes no frame: update FRAME_BUILDER"
    );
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
        // #2559: a redirection, a default after `:-`, a list item; not a longer name or a file's suffix.
        ("sh(\"echo x >/tmp/x\");", 1),
        ("sh(\"cmd 2>/tmp/err\");", 1),
        ("sh(\"cd ${D:-/tmp}\");", 1),
        ("let v = \"a,/tmp\";", 1),
        ("let f = \"/tmpfs\";", 0),
        ("let f = \"/tmp-x/y\";", 0),
        ("let f = \"a.tmp\";", 0),
        ("let f = \"/var/tmp2\";", 0),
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
        // #2552: a long sleep on pipes, a poll for a file or a log line, a sleep in a subshell.
        "    sh(\"echo $$; exec sleep 300\");\n",
        "    sh(\"printf x; sleep 30\");\n",
        "    sh(\"(sleep 300) & exit 0\");\n",
        "    sh(\"while [ ! -e go ]; do sleep 0.01; done; exit 3\");\n",
        "    sh(\"until grep -q x log; do sleep 0.01; done\");\n",
        "    sh(\"while sleep 1; do :; done\");\n",
        // Round 1 review: the forms the tokenizer missed.
        "    cmd.args([\"-c\", \"sleep 600\"]);\n",
        "    let s = [\"/bin/sh\", \"-c\", \"echo READY; sleep 100\"];\n",
        "    Command::new(\"sleep\").arg(\"600\").spawn();\n",
        // Round 2 review: a unit suffix, and a line typed with `\r`.
        "    sh(\"sleep 5m\");\n",
        "    ed.keys(\"exec sleep 600\\r\");\n",
        "    let c = Command::new(\"sleep\")\n        .args([\"30\"])\n        .spawn();\n",
        // #2559: a signal name in lower case, a condition in a subshell, a raw string's `do` on the line
        // after a `;`.
        "    let s = \"trap '' hup; exec cat\";\n",
        "    sh(\"while (true); do sleep 1; done\");\n",
        "const S: &str = r#\"while true;\ndo\n  : ;\ndone\n\"#;\n",
        "    let s = \"until (false)\n do :; done\";\n",
    ] {
        assert_eq!(unbounded_hup_ignorers(script).len(), 1, "{script}");
    }
    for script in [
        "    let s = format!(\n        \"trap '' HUP; echo READY; {}\",\n        crate::UNTIL_ORPHANED\n    );\n",
        "    let s = \"trap 'exit 0' HUP; trap '' TERM; sleep 3\";\n",
        "    let s = \"trap '' TERM; sleep 3\";\n",
        "    sh(\"until [ -f go ]; do kill -0 $PPID || exit 0; sleep 0.05; done\");\n",
        "    let s = format!(\"until [ -e go ]; do {ALIVE} || exit 0; sleep 0.01; done\");\n",
        "    sh(\"sleep 9; exec yes\");\n",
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
        "    sh(\"while [ 1 ]; do :; done\");\n",
        "    sh(\"read x <fifo\");\n",
    ] {
        assert!(unbounded_hup_ignorers(script).is_empty(), "{script}");
    }
    // Rule 3: a frame written by hand is found; the builder's own and prose are not.
    for (src, n) in [
        (
            "let s = \"printf 'Content-Length: 2\\\\r\\\\n\\\\r\\\\n{}'\";",
            1,
        ),
        (
            "let s = format!(\"echo; printf 'Content-Length: {}' x\", n);",
            1,
        ),
        ("// printf 'Content-Length: 2'", 0),
        ("let s = \"Content-Length: 2\";", 0),
    ] {
        assert_eq!(frame_writers(src).len(), n, "{src}");
    }
}
