//! INV-SCHED-1's v0 gate (RFC-0038 § Side effects, D-079, #2204): no unregistered thread. Background work
//! the session starts is owned by the scheduler (`apps/tui/src/sched.rs`, `apps/tui/src/sched/`), so a
//! `thread::spawn` or `thread::Builder` anywhere else in the production sources of `apps/tui` and
//! `crates/core` fails this test unless [`ALLOWED`] names its file, with how many sites it may hold and
//! why. D-079 puts out of scope the process infrastructure (the signal watchdog, the child reaper),
//! command-scoped helpers joined or abandoned before their command returns, and `ruse ssh`'s probe; the
//! producers RFC-0038 has not moved yet are listed with the slice that moves them.
//!
//! Test code is not scanned: files named `tests.rs` or `*_tests.rs`, and the item after a test-only `cfg`
//! (a `mod tests { ... }` or a test-only fn). Comments and string literals are blanked first, so a mention
//! in prose or a message does not count.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses its literal and test-code blanking and file listing"
)]
#[path = "../../../crates/core/tests/support/source_scan.rs"]
mod source_scan;

use std::path::Path;

use source_scan::{blank_literals, blank_tests, is_test_file, rust_files};

/// The files allowed to start threads outside the scheduler: (path from the repo root, the most sites the
/// file may hold, why). A file holding more fails; one holding fewer passes, and its entry should shrink
/// or go with the change that removed the site.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "apps/tui/src/platform/pty.rs",
        2,
        "a terminal's PTY reader and writer: lane pumps, each handed a `sched::Pump` and registered \
         through `Scheduler::register_pty` (RFC-0038 slice 1)",
    ),
    (
        "apps/tui/src/platform/signals.rs",
        1,
        "the signal watchdog: process infrastructure, out of INV-SCHED-1's v0 scope (D-079)",
    ),
    (
        "apps/tui/src/platform/child/reap.rs",
        1,
        "the child reaper: process infrastructure, out of INV-SCHED-1's v0 scope (D-079)",
    ),
    (
        "apps/tui/src/platform/shell/run.rs",
        1,
        "the shell filter's stdin feeder: command-scoped, ended before `:!`/`:{range}!` returns (D-079)",
    ),
    (
        "apps/tui/src/platform/shell/pump.rs",
        1,
        "the shell-out's output reader: command-scoped, ended before `:!`/`:{range}!` returns (D-079)",
    ),
    (
        "apps/tui/src/platform/clipboard.rs",
        1,
        "the non-Unix clipboard tool reader: command-scoped, abandoned at its deadline (D-079)",
    ),
    (
        "apps/tui/src/remote/client.rs",
        3,
        "the agent client's reader, writer and stderr drain (#2474), used by `ruse ssh`'s probe: out of \
         INV-SCHED-1's v0 scope (D-079)",
    ),
];

/// The scheduler's own sources, where threads are registered by construction.
const SCHED: &[&str] = &["apps/tui/src/sched.rs", "apps/tui/src/sched/"];

/// The source trees scanned.
const ROOTS: &[&str] = &["apps/tui/src", "crates/core/src"];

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
        files
            .iter()
            .any(|(rel, _)| rel == "apps/tui/src/platform/pty.rs"),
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
#[cfg(all(test, unix))]
fn unix_test_only() { thread::spawn(|| {}); }
#[cfg(any(test, unix))]
fn not_test_only() { thread::spawn(|| {}); }
    #[cfg(all(unix, any(test)))]
    fn nested_test_only() { thread::spawn(|| {}); }
#[cfg(not(test))]
fn not_test() { thread::spawn(|| {}); }
struct S {
    #[cfg(test)]
    probe: u8,
    kept: u8,
}
impl S {
    fn go() { thread::spawn(|| {}); }
}
enum E {
    #[cfg(test)]
    V(u8),
    W,
}
fn lit() -> S {
    S {
        #[cfg(test)]
        probe: thread::spawn(|| {}),
        kept: { thread::spawn(|| {}); 0 },
    }
}
#[cfg(all(
    test,
    unix
))]
fn split_cfg() { thread::spawn(|| {}); }
mod inner_test {
    #![cfg(test)]
    fn t() { thread::spawn(|| {}); }
}
#[cfg_attr(unix, cfg(test))]
fn compiled_where_not_unix() { thread::spawn(|| {}); }
fn stmt() {
    #[cfg(test)]
    let _x = thread::spawn(|| {});
    thread::spawn(|| {});
    #[cfg(test)]
    if true { thread::spawn(|| {}); }
    thread::spawn(|| {});
}
#[cfg(test)]
fn generic<A, B>() { thread::spawn(|| {}); }
struct L {
    kept: u8,
    #[cfg(test)]
    probe: u8
}
impl L {
    fn go() { thread::spawn(|| {}); }
}
fn branch() {
    #[cfg(test)]
    if true { } else { thread::spawn(|| {}); }
    thread::spawn(|| {});
}
fn ctx() -> U {
    U {
        #[cfg(test)]
        union: 0,
        b: thread::spawn(|| {}),
    }
}
"##;
    // RFC-0049 slice 0b: `all(test, …)` is test code; `any(test, unix)` and `not(test)` are not. A test-only
    // field, variant, struct-literal field or statement covers only itself, not the next braced block
    // (#2467 review); a `cfg` split over lines and an inner `#![cfg(test)]` count; `cfg_attr(P, cfg(test))`
    // does not (the item is compiled wherever `P` fails). A field named by a contextual keyword
    // (`union`) is a field, not an item.
    assert_eq!(
        thread_sites(planted),
        vec![9, 16, 23, 27, 34, 45, 58, 62, 65, 75, 80, 86]
    );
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
    assert!(violations(&[file("apps/tui/src/platform/pty/lifecycle_tests.rs", one)]).is_empty());
    // An allowed file may hold its count, not one more.
    assert!(violations(&[file("apps/tui/src/platform/child/reap.rs", one)]).is_empty());
    let over = violations(&[file("apps/tui/src/platform/child/reap.rs", two)]);
    assert_eq!(over.len(), 1);
    assert!(
        over[0].contains("apps/tui/src/platform/child/reap.rs:2"),
        "{over:?}"
    );
}
