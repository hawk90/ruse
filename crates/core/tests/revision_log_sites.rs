//! `revision-log-sites` (RFC-0051, D-094; rung C on D-091's ladder): the gate on where a document's
//! `RevisionLog` is made. `RevisionLog::advance` is the only way a log moves (its fields are private to
//! `crates/core/src/revision_log.rs`), so the one hole left is a whole log replaced inside `Document`. This
//! scan reads `crates/core/src` (comments, literals and test-only code blanked; whitespace ignored) and
//! fails on:
//!
//! - `RevisionLog::new` (a call or a path) outside `Document::new`;
//! - `log.successor` or `RevisionLog::successor` outside `Document::replacing`;
//! - an assignment to a `.log` field, or an explicit `&mut <expr>.log` (`mem::swap`, `mem::replace`);
//! - a `Clone`, `Copy` or `Default` on `RevisionLog`, derived or implemented;
//! - `RevisionLog` renamed by `as`, which would hide a call from the patterns above.
//!
//! [`ALLOWED`] holds the two allowed sites. It can only shrink: each entry must match exactly one finding.

#[allow(
    dead_code,
    reason = "the TUI's shared scan module: this scan uses its blanking and file walk"
)]
#[path = "../../../apps/tui/tests/source_scan/mod.rs"]
mod source_scan;

use std::path::Path;

use source_scan::{blank_literals, blank_tests, rust_files};

/// The allowed sites, as the finding's key (`<file>: <context>: <what>`), each with its reason.
const ALLOWED: &[(&str, &str)] = &[
    (
        "document.rs: Document::new: RevisionLog::new",
        "a new document's log starts at Revision::ZERO",
    ),
    (
        "document.rs: Document::replacing: log.successor",
        "a replacing document's log continues one past the one it consumes",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    file: String,
    line: usize,
    /// `<context>: <what>`, the context being `Type::fn`, `fn` or `<top>`.
    item: String,
}

impl Finding {
    fn key(&self) -> String {
        format!("{}: {}", self.file, self.item)
    }
}

/// `code` with each run of whitespace removed, or made one space between two identifier characters
/// (`RevisionLog :: new ()` is `RevisionLog::new()`, `impl Clone  for` is `impl Clone for`), and for each
/// kept byte its offset in `code`.
fn squeeze(code: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(code.len());
    let mut at = Vec::with_capacity(code.len());
    let mut gap: Option<usize> = None;
    for (i, c) in code.char_indices() {
        if c.is_whitespace() {
            gap.get_or_insert(i);
            continue;
        }
        if let Some(g) = gap.take() {
            let after_ident = out.as_bytes().last().is_some_and(|&b| is_ident(b));
            if after_ident && c.is_ascii() && is_ident(c as u8) {
                out.push(' ');
                at.push(g);
            }
        }
        out.push(c);
        at.extend(std::iter::repeat_n(i, c.len_utf8()));
    }
    (out, at)
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Every start of `pat` in `s` that does not continue an identifier on the left (when `pat` starts with
/// one) nor on the right (when it ends with one).
fn find_word(s: &str, pat: &str) -> Vec<usize> {
    let b = s.as_bytes();
    let (first, last) = (pat.as_bytes()[0], pat.as_bytes()[pat.len() - 1]);
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = s[from..].find(pat) {
        let at = from + i;
        from = at + 1;
        let left = at > 0 && is_ident(first) && is_ident(b[at - 1]);
        let end = at + pat.len();
        let right = end < b.len() && is_ident(last) && is_ident(b[end]);
        if !left && !right {
            out.push(at);
        }
    }
    out
}

/// The end (exclusive) of the braced group opened at `open`, or the end of the text.
fn block_end(b: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    for (j, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    b.len()
}

/// The leading identifier of `s`.
fn ident(s: &str) -> &str {
    let n = s.bytes().take_while(|&c| is_ident(c)).count();
    &s[..n]
}

/// The spans of every `fn` body (`name`, start, end) and every `impl` block (self type, start, end) in
/// `code` (literals and tests blanked).
#[allow(
    clippy::type_complexity,
    reason = "two lists of (name, start, end) spans, read once"
)]
fn spans(code: &str) -> (Vec<(String, usize, usize)>, Vec<(String, usize, usize)>) {
    let b = code.as_bytes();
    let mut fns = Vec::new();
    for at in find_word(code, "fn") {
        let name = ident(code[at + 2..].trim_start());
        if name.is_empty() {
            continue; // `fn(` pointer types
        }
        let Some(k) = code[at..].find(['{', ';']) else {
            continue;
        };
        if b[at + k] == b'{' {
            fns.push((name.to_string(), at, block_end(b, at + k)));
        }
    }
    let mut impls = Vec::new();
    for at in find_word(code, "impl") {
        // An item, not `impl Trait` in a parameter or return type: what precedes it ends an item or
        // opens a block (an attribute's `]`, `unsafe impl`).
        let before = code[..at].trim_end();
        let item = before.is_empty()
            || before.ends_with(['}', ';', '{', ']'])
            || find_word(before, "unsafe")
                .last()
                .is_some_and(|&u| u + 6 == before.len());
        if !item {
            continue;
        }
        let Some(k) = code[at..].find(['{', ';']) else {
            continue;
        };
        if b[at + k] != b'{' {
            continue;
        }
        let header = &code[at + 4..at + k];
        let ty = match find_word(header, "for").last() {
            Some(&f) => &header[f + 3..],
            None => skip_generics(header),
        };
        let path = ident_path(ty.trim_start());
        let name = path.rsplit("::").next().unwrap_or("").to_string();
        impls.push((name, at, block_end(b, at + k)));
    }
    (fns, impls)
}

/// `s` past a leading `<…>` generics list.
fn skip_generics(s: &str) -> &str {
    let t = s.trim_start();
    if !t.starts_with('<') {
        return t;
    }
    let mut depth = 0;
    for (i, c) in t.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return &t[i + 1..];
                }
            }
            _ => {}
        }
    }
    ""
}

/// The leading `a::b::C` path of `s` (no generics).
fn ident_path(s: &str) -> &str {
    let n = s.bytes().take_while(|&c| is_ident(c) || c == b':').count();
    &s[..n]
}

/// The context of offset `at`: the innermost `fn` around it, with the innermost `impl` around that.
fn context(at: usize, fns: &[(String, usize, usize)], impls: &[(String, usize, usize)]) -> String {
    let inner = |v: &[(String, usize, usize)]| {
        v.iter()
            .filter(|(_, s, e)| *s <= at && at < *e)
            .max_by_key(|(_, s, _)| *s)
            .cloned()
    };
    match (inner(fns), inner(impls)) {
        (Some((f, fs, _)), Some((t, is, _))) if is < fs => format!("{t}::{f}"),
        (Some((f, _, _)), _) => f,
        (None, _) => "<top>".to_string(),
    }
}

/// Every finding in one file's source. `file` is the label findings carry.
fn scan(file: &str, src: &str) -> Vec<Finding> {
    let code = blank_tests(&blank_literals(src));
    let (fns, impls) = spans(&code);
    let (sq, at) = squeeze(&code);
    let sb = sq.as_bytes();
    let line_of = |i: usize| code[..at[i]].matches('\n').count() + 1;
    let mut found = Vec::new();
    let mut push = |i: usize, what: &str| {
        found.push(Finding {
            file: file.to_string(),
            line: line_of(i),
            item: format!("{}: {what}", context(at[i], &fns, &impls)),
        });
    };
    for i in find_word(&sq, "RevisionLog::new") {
        push(i, "RevisionLog::new");
    }
    for i in find_word(&sq, "log.successor") {
        push(i, "log.successor");
    }
    for i in find_word(&sq, "RevisionLog::successor") {
        push(i, "log.successor");
    }
    for i in find_word(&sq, "RevisionLog as") {
        push(i, "RevisionLog renamed");
    }
    // An assignment to a `.log` field: `.log=` that is not `.log==` (nor `=>`, which never follows).
    for i in find_word(&sq, ".log") {
        let rest = &sb[i + 4..];
        if rest.first() == Some(&b'=') && rest.get(1) != Some(&b'=') {
            push(i, "assignment to .log");
        }
    }
    // `&mut <expr>.log`: the expression after `&mut` ends in `.log`.
    for i in find_word(&sq, "&mut") {
        let from = i + 4 + usize::from(sb.get(i + 4) == Some(&b' '));
        let n = sb[from..]
            .iter()
            .take_while(|&&c| is_ident(c) || matches!(c, b'.' | b':' | b'(' | b')' | b'[' | b']'))
            .count();
        let expr = &sq[from..from + n];
        if expr.ends_with(".log") || expr.ends_with(".log)") {
            push(i, "&mut <expr>.log");
        }
    }
    // A `Clone`, `Copy` or `Default` derived on the struct: the attributes right before it.
    for i in find_word(&sq, "struct RevisionLog") {
        let head = &sq[..i];
        let start = head.rfind([';', '}']).map_or(0, |k| k + 1);
        let attrs = &head[start..];
        for d in find_word(attrs, "derive(") {
            let list = &attrs[d + 7..];
            let list = &list[..list.find(')').unwrap_or(list.len())];
            for t in list.split(',') {
                let t = t.rsplit("::").next().unwrap_or("");
                if matches!(t, "Clone" | "Copy" | "Default") {
                    push(i, &format!("RevisionLog derives {t}"));
                }
            }
        }
    }
    // An `impl Clone for RevisionLog` (any path to the trait).
    for i in find_word(&sq, "for RevisionLog") {
        let head = &sq[..i];
        let Some(k) = find_word(head, "impl").last().copied() else {
            continue;
        };
        let tr = skip_generics(&head[k + 4..]).trim();
        let tr = tr.rsplit("::").next().unwrap_or("");
        if matches!(tr, "Clone" | "Copy" | "Default") {
            push(i, &format!("impl {tr} for RevisionLog"));
        }
    }
    found
}

/// The findings over the real `crates/core/src`.
fn scan_core() -> Vec<Finding> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut found = Vec::new();
    for p in files {
        if p.file_name().is_some_and(|n| n == "tests.rs") {
            continue; // `editor/tests.rs` is `#[cfg(test)] mod tests;`
        }
        let label = p
            .strip_prefix(&root)
            .expect("under src")
            .to_string_lossy()
            .replace('\\', "/");
        let src = std::fs::read_to_string(&p).expect("readable source");
        found.extend(scan(&label, &src));
    }
    found
}

/// Check `found` against `allowed`: every finding must be allowed, and every allowed entry must match
/// exactly one finding (the list only shrinks, and an allowed site makes one log). Returns the problems.
fn check(found: &[Finding], allowed: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    for f in found {
        if !allowed.iter().any(|(k, _)| *k == f.key()) {
            problems.push(format!(
                "{}:{}: `{}` — a document's RevisionLog is made only in Document::new and \
                 Document::replacing, and moves only by advance (RFC-0051, D-094)",
                f.file, f.line, f.item
            ));
        }
    }
    for (k, why) in allowed {
        assert!(
            !why.trim().is_empty(),
            "allow-list entry `{k}` has no reason"
        );
        match found.iter().filter(|f| f.key() == *k).count() {
            1 => {}
            0 => problems.push(format!(
                "stale allow-list entry `{k}`: nothing matches it any more — delete the line"
            )),
            n => problems.push(format!("allow-list entry `{k}` matches {n} sites, not one")),
        }
    }
    problems
}

#[test]
fn a_revision_log_is_made_only_at_the_allowed_sites() {
    let found = scan_core();
    let problems = check(&found, ALLOWED);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_scan_catches_a_planted_violation() {
    let src = "\
/// RevisionLog::new() in a doc comment is not code.
#[derive(Debug, Clone)]
pub(crate) struct RevisionLog {
    revision: Revision,
}
impl std::default::Default for RevisionLog {
    fn default() -> Self { todo!() }
}
impl Document {
    pub fn new(id: DocumentId, initial: impl Into<Vec<u8>>) -> Document {
        Document::starting_at(id, RevisionLog::new())
    }
    pub fn replacing(prev: Document) -> Document {
        let s = \"RevisionLog::new()\";
        Document::starting_at(prev.id, prev.log.successor())
    }
    fn reset(&mut self) {
        self.log = RevisionLog :: new ();
        std::mem::swap(&mut self.log, &mut other.log);
        let l = std::mem::replace(&mut (self.log), log);
        if self.log == other.log {}
        let _ = self.anchors.successor();
    }
}
impl DocumentId {
    fn new() -> DocumentId {
        let _ = RevisionLog::new();
    }
}
fn elsewhere(prev: Document) {
    let _ = prev.log.successor();
    let f = RevisionLog::new;
}
use crate::revision_log::RevisionLog as Log;
#[cfg(test)]
mod tests {
    fn fresh() { let _ = RevisionLog::new(); }
}
";
    let items: Vec<String> = scan("planted.rs", src)
        .into_iter()
        .map(|f| f.item)
        .collect();
    assert_eq!(
        items,
        [
            "Document::new: RevisionLog::new",
            "Document::reset: RevisionLog::new",
            // A `new` of another type is not `Document::new`.
            "DocumentId::new: RevisionLog::new",
            "elsewhere: RevisionLog::new",
            "Document::replacing: log.successor",
            "elsewhere: log.successor",
            "<top>: RevisionLog renamed",
            "Document::reset: assignment to .log",
            "Document::reset: &mut <expr>.log",
            "Document::reset: &mut <expr>.log",
            "Document::reset: &mut <expr>.log",
            "<top>: RevisionLog derives Clone",
            "<top>: impl Default for RevisionLog",
        ]
    );
    // Against the real allow-list, the extra log in `Document::reset` and `elsewhere` fails.
    let found = scan("document.rs", src);
    let problems = check(&found, ALLOWED);
    for site in [
        "Document::reset: RevisionLog::new",
        "DocumentId::new: RevisionLog::new",
    ] {
        assert!(
            problems.iter().any(|p| p.contains(site)),
            "{site}: {problems:?}"
        );
    }
}

#[test]
fn an_allow_list_entry_must_match_exactly_one_site() {
    let one = scan(
        "document.rs",
        "impl Document { fn new() { RevisionLog::new(); } }\n",
    );
    let allowed = &[("document.rs: Document::new: RevisionLog::new", "reason")];
    assert!(check(&one, allowed).is_empty());
    assert_eq!(check(&one, &[]).len(), 1, "an unlisted finding fails");
    let stale = check(&[], allowed);
    assert!(stale[0].starts_with("stale allow-list entry"), "{stale:?}");
    let two = scan(
        "document.rs",
        "impl Document { fn new() { RevisionLog::new(); RevisionLog::new(); } }\n",
    );
    assert_eq!(check(&two, allowed).len(), 1, "two logs at one site fail");
}
