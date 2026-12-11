//! INV-SCHED-1's v0 gate (RFC-0038 § Side effects, D-079, #2204): no unregistered thread. Background work
//! the session starts is owned by the scheduler (`apps/tui/src/sched.rs`, `apps/tui/src/sched/`), so a
//! `thread::spawn` or `thread::Builder` anywhere else in the production sources of `apps/tui` and
//! `crates/core` fails this test unless [`ALLOWED`] names its file, with how many sites it may hold and
//! why. D-079 puts out of scope the process infrastructure (the signal watchdog, the child reaper),
//! command-scoped helpers joined or abandoned before their command returns, and `ruse ssh`'s probe; the
//! producers RFC-0038 has not moved yet are listed with the slice that moves them.
//!
//! Test code is not scanned: files named `tests.rs` or `*_tests.rs`, and the item after a `#[cfg(test)]`
//! (a `mod tests { ... }` or a test-only fn). Comments and string literals are blanked first, so a mention
//! in prose or a message does not count.

use std::path::{Path, PathBuf};

/// The files allowed to start threads outside the scheduler: (path from the repo root, the most sites the
/// file may hold, why). A file holding more fails; one holding fewer passes, and its entry should shrink
/// or go with the change that removed the site.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "apps/tui/src/pty.rs",
        2,
        "a terminal's PTY reader and writer: lane pumps, each handed a `sched::Pump` and registered \
         through `Scheduler::register_pty` (RFC-0038 slice 1)",
    ),
    (
        "apps/tui/src/signals.rs",
        1,
        "the signal watchdog: process infrastructure, out of INV-SCHED-1's v0 scope (D-079)",
    ),
    (
        "apps/tui/src/reap.rs",
        1,
        "the child reaper: process infrastructure, out of INV-SCHED-1's v0 scope (D-079)",
    ),
    (
        "apps/tui/src/shell.rs",
        2,
        "the shell filter's stdin feeder and output reader: command-scoped, ended before `:!`/`:{range}!` \
         returns (D-079)",
    ),
    (
        "apps/tui/src/clipboard.rs",
        1,
        "the non-Unix clipboard tool reader: command-scoped, abandoned at its deadline (D-079)",
    ),
    (
        "apps/tui/src/remote/client.rs",
        2,
        "the agent client's reader and writer, used by `ruse ssh`'s probe: out of INV-SCHED-1's v0 scope \
         (D-079)",
    ),
    (
        "apps/tui/src/lsp/codec.rs",
        1,
        "the LSP reader: the bounded `LspIn` lane of RFC-0038 slice 2 (#968), still started with a \
         bare `thread::spawn`; a follow-up moves the spawn under `sched/`",
    ),
    (
        "apps/tui/src/lsp/writer.rs",
        1,
        "the LSP writer: a lane of RFC-0038 slice 2 (#968), still started with a bare \
         `thread::spawn`; a follow-up moves the spawn under `sched/`",
    ),
    (
        "apps/tui/src/persist/journal/writer.rs",
        1,
        "the journal base hash: becomes the worker pool's first job in RFC-0038 slice 3 (#968), \
         which drops this entry",
    ),
];

/// The scheduler's own sources, where threads are registered by construction.
const SCHED: &[&str] = &["apps/tui/src/sched.rs", "apps/tui/src/sched/"];

/// The source trees scanned.
const ROOTS: &[&str] = &["apps/tui/src", "crates/core/src"];

/// `src` with comments, string literals and char literals blanked (newlines kept, so line numbers hold).
fn blank_literals(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let keep = |out: &mut String, c: u8| out.push(if c == b'\n' { '\n' } else { ' ' });
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
                out.push(' ');
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 0;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    keep(&mut out, b[i]);
                    i += 1;
                }
            }
        } else if c == b'r'
            && matches!(b.get(i + 1), Some(b'"' | b'#'))
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
        {
            // A raw string: r"..." or r#"..."#.
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&b'"') {
                out.push(c as char);
                i += 1;
                continue;
            }
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let end = b[j + 1..]
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .map_or(b.len(), |p| j + 1 + p + close.len());
            for &x in &b[i..end] {
                keep(&mut out, x);
            }
            i = end;
        } else if c == b'"' {
            keep(&mut out, c);
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' {
                    keep(&mut out, b[i]);
                    i += 1;
                }
                if i < b.len() {
                    keep(&mut out, b[i]);
                    i += 1;
                }
            }
            if i < b.len() {
                keep(&mut out, b[i]);
                i += 1;
            }
        } else if c == b'\'' {
            // A char literal ('x', '\n', '\u{..}'), not a lifetime ('a).
            let lit = if b.get(i + 1) == Some(&b'\\') {
                b[i + 2..]
                    .iter()
                    .position(|&x| x == b'\'')
                    .map(|p| i + 3 + p)
            } else {
                let ch = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                (b.get(i + 1 + ch) == Some(&b'\'')).then_some(i + 2 + ch)
            };
            match lit {
                Some(end) => {
                    for &x in &b[i..end] {
                        keep(&mut out, x);
                    }
                    i = end;
                }
                None => {
                    out.push('\'');
                    i += 1;
                }
            }
        } else {
            let ch = src[i..].chars().next().expect("a char");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// `code` (literals blanked) with the item after each `#[cfg(test)]` blanked too: a braced item up to its
/// closing brace, else up to its `;`.
fn blank_tests(code: &str) -> String {
    let mut out: Vec<String> = code.lines().map(str::to_string).collect();
    let mut i = 0;
    while i < out.len() {
        if out[i].trim() != "#[cfg(test)]" {
            i += 1;
            continue;
        }
        let mut depth = 0i32;
        let mut opened = false;
        let mut j = i;
        while j < out.len() {
            let line = out[j].clone();
            out[j] = " ".repeat(line.len());
            for c in line.chars() {
                match c {
                    '{' => {
                        depth += 1;
                        opened = true;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            let ended =
                (opened && depth <= 0) || (!opened && j > i && line.trim_end().ends_with(';'));
            j += 1;
            if ended {
                break;
            }
        }
        i = j;
    }
    out.join("\n")
}

/// The 1-based lines of `src` that start a thread outside a test.
fn thread_sites(src: &str) -> Vec<usize> {
    let code = blank_tests(&blank_literals(src));
    code.lines()
        .enumerate()
        .filter(|(_, line)| {
            let squeezed: String = line.split_whitespace().collect();
            squeezed.contains("thread::spawn")
                || squeezed.contains("thread::Builder")
                || imports_spawn(&squeezed)
        })
        .map(|(n, _)| n + 1)
        .collect()
}

/// `use std::thread::{spawn, Builder}`: an import that lets a later `spawn(` or `Builder::new()` read
/// without `thread::`.
fn imports_spawn(squeezed: &str) -> bool {
    squeezed.find("thread::{").is_some_and(|at| {
        let list = &squeezed[at + "thread::{".len()..];
        let list = &list[..list.find('}').unwrap_or(list.len())];
        list.split(',')
            .any(|name| matches!(name.split("as").next(), Some("spawn" | "Builder")))
    })
}

fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "tests.rs" || name.ends_with("_tests.rs")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Every violation in `files` (repo-relative path, source): a site in a file the scheduler does not own
/// and [`ALLOWED`] does not name, or more sites than its entry allows.
fn violations(files: &[(String, String)]) -> Vec<String> {
    let mut bad = Vec::new();
    for (rel, src) in files {
        if SCHED
            .iter()
            .any(|s| rel == s || (s.ends_with('/') && rel.starts_with(s)))
            || is_test_file(Path::new(rel))
        {
            continue;
        }
        let sites = thread_sites(src);
        if sites.is_empty() {
            continue;
        }
        let allowed = ALLOWED
            .iter()
            .find(|(p, _, _)| p == rel)
            .map_or(0, |(_, n, _)| *n);
        if sites.len() > allowed {
            let lines: Vec<String> = sites.iter().map(|l| format!("{rel}:{l}")).collect();
            bad.push(format!(
                "{} thread site(s) where {allowed} allowed: {}",
                sites.len(),
                lines.join(", ")
            ));
        }
    }
    bad
}

#[test]
fn no_thread_starts_outside_the_scheduler_and_the_allowed_sites() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut paths = Vec::new();
    for r in ROOTS {
        rust_files(&root.join(r), &mut paths);
    }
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
        files.iter().any(|(rel, _)| rel == "apps/tui/src/pty.rs"),
        "the scan found the sources"
    );
    let bad = violations(&files);
    assert!(
        bad.is_empty(),
        "INV-SCHED-1: a thread started outside `sched/` (RFC-0038, D-079). Spawn it through the scheduler \
         (a lane's `Pump`, or the worker pool), or, if D-079 puts it out of scope, add it to ALLOWED in \
         this file with why:\n{}",
        bad.join("\n")
    );
    // Every allowed file exists, so a moved file does not leave an entry that guards nothing.
    for (path, _, why) in ALLOWED {
        assert!(
            root.join(path).is_file(),
            "ALLOWED names {path} ({why}), which is gone"
        );
    }
}

/// The scanner itself: planted violations are found, and the forms that are not threads are not.
#[test]
fn the_scanner_finds_planted_threads_and_skips_tests_comments_and_strings() {
    let planted = r##"
use std::thread;
// thread::spawn in a comment
/* thread::Builder in a block comment */
fn msg() -> &'static str { "thread::spawn in a string" }
fn raw() -> &'static str { r#"thread::Builder "in" a raw string"# }
fn ch() -> char { '{' }
fn start() {
    thread::spawn(|| {});
}
#[cfg(test)]
mod tests {
    fn helper() { std::thread::spawn(|| {}); }
}
fn later() {
    let _ = std::thread::Builder::new().spawn(|| {});
}
#[cfg(test)]
fn test_only() { thread::spawn(|| {}); }
"##;
    assert_eq!(thread_sites(planted), vec![9, 16]);
    assert_eq!(thread_sites("use std::thread::{sleep, spawn};"), vec![1]);
    assert_eq!(
        thread_sites("use std::thread::{self, Builder as B};"),
        vec![1]
    );
    assert_eq!(
        thread_sites("use std::thread::{self, sleep};"),
        Vec::<usize>::new()
    );
    // A lifetime is not a char literal: the rest of the line is still code.
    assert_eq!(
        thread_sites("fn f<'a>(x: &'a str) { thread::spawn(g); }"),
        vec![1]
    );

    let file = |rel: &str, src: &str| (rel.to_string(), src.to_string());
    let one = "fn f() { std::thread::spawn(|| {}); }\n";
    let two = "fn f() { std::thread::spawn(|| {}); }\nfn g() { std::thread::spawn(|| {}); }\n";
    // A new file with a thread fails; the scheduler's own files and test files do not.
    assert_eq!(violations(&[file("apps/tui/src/new.rs", one)]).len(), 1);
    assert!(violations(&[file("apps/tui/src/sched.rs", one)]).is_empty());
    assert!(violations(&[file("apps/tui/src/sched/pool.rs", one)]).is_empty());
    assert!(violations(&[file("apps/tui/src/pty/lifecycle_tests.rs", one)]).is_empty());
    // An allowed file may hold its count, not one more.
    assert!(violations(&[file("apps/tui/src/reap.rs", one)]).is_empty());
    let over = violations(&[file("apps/tui/src/reap.rs", two)]);
    assert_eq!(over.len(), 1);
    assert!(over[0].contains("apps/tui/src/reap.rs:2"), "{over:?}");
}
