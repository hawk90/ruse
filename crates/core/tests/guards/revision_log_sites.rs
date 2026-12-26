//! `revision-log-sites` (RFC-0051, D-094; rung C on D-091's ladder): the gate on where a document's
//! `RevisionLog` is made. `RevisionLog::advance` is the only way a log moves (its fields are private to
//! `crates/core/src/text/revision_log.rs`), so the hole left is a whole log made, replaced, moved or copied
//! inside the crate. The crate forbids `unsafe` code outside tests (`lib.rs`), which closes raw reads and
//! writes. This scan reads `crates/core/src` (comments, literals and test-only code blanked; whitespace
//! normalised) and fails on:
//!
//! - `RevisionLog::new` (a call or a path, `Self::new` in its impl) outside `Document::new`;
//! - `log.successor`, `RevisionLog::successor` or `Self::successor` outside `Document::replacing`;
//! - `empty_at` outside `RevisionLog::new` and `RevisionLog::successor`, and a `RevisionLog { … }` literal
//!   outside `RevisionLog::empty_at`;
//! - an assignment to a `.log` field, an explicit `&mut <expr>.log` (`mem::swap`, `mem::replace`), and
//!   `<expr>.log` used as a value (a move, `addr_of_mut!`, `&raw`);
//! - `log` bound or initialised in a `Self { … }` / `Document { … }` literal or pattern outside
//!   `Document::starting_at`;
//! - in `revision_log.rs`, a write of `.revision` or `.floor` outside `advance` and `restart`: an
//!   assignment or a compound one (`+=`, …), through `.0` too, or a `&mut` to it; and a method call on either
//!   (through `.0` too) that is not on [`READ_METHODS`], since a `&mut self` method writes it
//!   (`clone_from`, `add_assign`, #2577);
//! - `#[path`, a `path =` inside a `cfg_attr(` (#2577) and `include!(`, which would bring in source the scan
//!   does not read;
//! - a `Clone`, `Copy` or `Default` on `RevisionLog`, derived or implemented (any path to either);
//! - an inherent `impl RevisionLog` outside its module, `<RevisionLog>`, a `type` alias of it, the type
//!   handed to a macro, and `RevisionLog as`, each of which would hide a call from the patterns above.
//!
//! The scan is lexical, not a parser: it closes the forms reviewed so far (the plants in
//! `every_reviewed_way_around_the_gate_is_flagged`), and novel syntax around them rests on review, which is
//! why INV-TXN stays PARTLY ENFORCED. Raw identifiers are read as plain ones (`r#new` is `new`). A skipped `tests.rs` must be declared under a
//! test-only `cfg` by its parent. The module's other writes (its lists and byte count) rest on review and on the debug assertion that the
//! kept lists end at the revision. [`ALLOWED`] holds the allowed sites. It can only shrink: each entry must
//! match exactly one finding.

use std::path::Path;

use crate::support::source_scan::{blank_literals, blank_tests, rust_files};

/// The allowed sites, as the finding's key (`<file>: <context>: <what>`), each with its reason.
const ALLOWED: &[(&str, &str)] = &[
    (
        "text/document/mod.rs: Document::new: RevisionLog::new",
        "a new document's log starts at Revision::ZERO",
    ),
    (
        "text/document/mod.rs: Document::replacing: log.successor",
        "a replacing document's log continues one past the one it consumes",
    ),
    (
        "text/document/mod.rs: Document::starting_at: log in a Document literal or pattern",
        "the one Document literal takes the log its two public constructors made",
    ),
    (
        "text/revision_log.rs: RevisionLog::new: empty_at",
        "new is an empty log at Revision::ZERO",
    ),
    (
        "text/revision_log.rs: RevisionLog::successor: empty_at",
        "successor is an empty log one past the one it consumes",
    ),
    (
        "text/revision_log.rs: RevisionLog::empty_at: RevisionLog literal",
        "the one RevisionLog literal, an empty log at a revision only new and successor name",
    ),
    (
        "text/revision_log.rs: RevisionLog::advance: assignment to .revision",
        "the one revision write: a bump by one",
    ),
    (
        "text/revision_log.rs: RevisionLog::advance: assignment to .floor",
        "an evicted list moves the floor past it",
    ),
    (
        "text/revision_log.rs: RevisionLog::restart: assignment to .floor",
        "a clear puts the floor at the revision",
    ),
];

/// The methods a `.revision` or `.floor` (or its `.0`) may be called with in `revision_log.rs`: each takes
/// `self` (both types are `Copy`) or `&self`, so none writes the field. Any other method might take
/// `&mut self` (`clone_from`, `add_assign`) and is flagged (#2577).
const READ_METHODS: &[&str] = &[
    "next",
    "cmp",
    "partial_cmp",
    "eq",
    "ne",
    "lt",
    "le",
    "gt",
    "ge",
    "max",
    "min",
    "checked_add",
    "checked_sub",
    "saturating_add",
    "saturating_sub",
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
        // A raw identifier names the same item: `r#new` is `new`.
        let n = out.len();
        if n >= 3 && out.ends_with("r#") {
            let before = out.as_bytes()[n - 3];
            if !is_ident(before)
                && code[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            {
                out.truncate(n - 2);
                at.truncate(n - 2);
            }
        }
    }
    (out, at)
}

/// Whether `rest`, the text right after a place, assigns to it: `=` (not `==` or `=>`), or a compound
/// assignment (`+=`, `-=`, `<<=`, …).
fn is_assignment(rest: &str) -> bool {
    let b = rest.as_bytes();
    match b.first() {
        Some(b'=') => !matches!(b.get(1), Some(b'=' | b'>')),
        Some(b'+' | b'-' | b'*' | b'/' | b'%' | b'^' | b'&' | b'|') => b.get(1) == Some(&b'='),
        Some(b'<') => rest.starts_with("<<="),
        Some(b'>') => rest.starts_with(">>="),
        _ => false,
    }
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

/// How many `(` group the place expression that ends `head` (`self.floor` in `((self.floor`): the run of
/// `(` right before the expression, less one when an identifier or a closing bracket precedes the run, since
/// that one opens a call's arguments (`f((self.floor` groups once).
fn grouping_parens(head: &str) -> usize {
    let expr = head.trim_end_matches(|c: char| is_ident(c as u8) || c == '.' || c == ':');
    let before = expr.trim_end_matches('(');
    let run = expr.len() - before.len();
    // A keyword or a match arm's `=>` before the run starts an expression, not a call (round 2):
    // `return (self.revision).clone_from(…)`.
    let word = before
        .rsplit(|c: char| !is_ident(c as u8))
        .next()
        .unwrap_or("");
    let expression_head = before.ends_with("=>") || EXPRESSION_KEYWORDS.contains(&word);
    let call = !expression_head
        && before
            .as_bytes()
            .last()
            .is_some_and(|&c| is_ident(c) || matches!(c, b')' | b']' | b'>' | b'!'));
    run.saturating_sub(usize::from(call))
}

/// The keywords an expression may follow directly, so a `(` after one groups rather than calls.
const EXPRESSION_KEYWORDS: &[&str] = &[
    "return", "match", "if", "while", "in", "break", "else", "let", "yield", "move", "unsafe",
];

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

/// Whether the squeezed text `head` ends in a word that makes the following `Name {` an item or a type,
/// not a literal or a pattern: `struct`, `impl`, `for`, `enum`, `union`, `trait`, or a return type `->`.
fn follows_item_word(head: &str) -> bool {
    let mut h = head.trim_end();
    // `impl Clone for crate::revision_log_sites::revision_log::RevisionLog {`: look past the path to the word before it.
    if h.ends_with("::") {
        h = h
            .trim_end_matches(|c: char| is_ident(c as u8) || c == ':')
            .trim_end();
    }
    if h.ends_with("->") {
        return true;
    }
    let word = h.rsplit(|c: char| !is_ident(c as u8)).next().unwrap_or("");
    matches!(
        word,
        "struct" | "impl" | "for" | "enum" | "union" | "trait" | "where"
    )
}

/// Whether the inside of a braced literal or pattern names the `log` field at its top level: `log`,
/// `log:` or `ref mut log` (not `log.x`, `f(log)` or `log::`).
fn names_log_field(inner: &str) -> bool {
    let b = inner.as_bytes();
    let mut depth = 0i32;
    for (j, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        if depth != 0 || !inner[j..].starts_with("log") {
            continue;
        }
        if j > 0 && (is_ident(b[j - 1]) || b[j - 1] == b'.') {
            continue;
        }
        let next = b.get(j + 3).copied();
        let ends = match next {
            None | Some(b',' | b'}') => true,
            Some(b':') => b.get(j + 4) != Some(&b':'),
            _ => false,
        };
        if ends {
            return true;
        }
    }
    false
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
    // Source the scan cannot see: a module read from another path, or text included from a file.
    for pat in ["#[path", "include!("] {
        for i in find_word(&sq, pat) {
            push(i, &format!("{pat} in core"));
        }
    }
    // `#[cfg_attr(<pred>, path = "…")]` sets the path as `#[path` does (#2577).
    for i in find_word(&sq, "cfg_attr(") {
        let open = i + "cfg_attr".len();
        let mut depth = 0usize;
        let mut end = sq.len();
        for (j, &c) in sb.iter().enumerate().skip(open) {
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = j;
                        break;
                    }
                }
                _ => {}
            }
        }
        let args = &sq[open..end];
        if find_word(args, "path")
            .iter()
            .any(|&k| args[k + 4..].starts_with('='))
        {
            push(i, "path= in cfg_attr in core");
        }
    }
    // Inside `impl RevisionLog`, `Self` is the type.
    let in_log_impl = |i: usize| context(at[i], &fns, &impls).starts_with("RevisionLog::");
    for (pat, what) in [
        ("RevisionLog::new", "RevisionLog::new"),
        ("RevisionLog::successor", "log.successor"),
        ("RevisionLog::empty_at", "empty_at"),
        ("log.successor", "log.successor"),
        ("<RevisionLog>", "<RevisionLog> path"),
        ("RevisionLog as", "RevisionLog renamed"),
    ] {
        for i in find_word(&sq, pat) {
            push(i, what);
        }
    }
    for (pat, what) in [
        ("Self::new", "RevisionLog::new"),
        ("Self::successor", "log.successor"),
        ("Self::empty_at", "empty_at"),
        ("Self{", "RevisionLog literal"),
    ] {
        for i in find_word(&sq, pat) {
            if in_log_impl(i) && !follows_item_word(&sq[..i]) {
                push(i, what);
            }
        }
    }
    // A `RevisionLog { … }` literal (not the struct, an impl or a return type).
    for i in find_word(&sq, "RevisionLog{") {
        if !follows_item_word(&sq[..i]) {
            push(i, "RevisionLog literal");
        }
    }
    // The type handed to a macro or named by an alias hides a call from the patterns above.
    for i in find_word(&sq, "RevisionLog") {
        let before = sq[..i].trim_end_matches(|c: char| is_ident(c as u8) || c == ':');
        if before.ends_with("!(") || before.ends_with("![") || before.ends_with("!{") {
            push(i, "RevisionLog passed to a macro");
        }
    }
    for i in find_word(&sq, "type") {
        let end = sq[i..].find(';').map_or(sq.len(), |k| i + k);
        if let Some(eq) = sq[i..end].find('=') {
            if !find_word(&sq[i + eq..end], "RevisionLog").is_empty() {
                push(i, "type alias of RevisionLog");
            }
        }
    }
    // An assignment to a log field: `.log =` anywhere, and the log's own `.revision` / `.floor` in its
    // module (`==` is a comparison; `-=`, `+=` do not match).
    let fields: &[&str] = if file == "text/revision_log.rs" {
        &[".log", ".revision", ".floor"]
    } else {
        &[".log"]
    };
    for &field in fields {
        for i in find_word(&sq, field) {
            // `.revision.0` is a write of the revision too (`Revision`'s field is `pub`).
            let mut rest = &sq[i + field.len()..];
            // A parenthesised place is the same place: `(self.revision).clone_from(…)`,
            // `(self.floor.0).add_assign(1)` (review round 1). Only the parentheses that group the place
            // are looked past, as many as open right before it; a call's own `)` (`f(self.floor.0).ok()`)
            // is not.
            if field != ".log" {
                let mut groups = grouping_parens(&sq[..i]);
                loop {
                    let mut next = rest.strip_prefix(".0").unwrap_or(rest);
                    if groups > 0 {
                        if let Some(n) = next.strip_prefix(')') {
                            next = n;
                            groups -= 1;
                        }
                    }
                    if next.len() == rest.len() {
                        break;
                    }
                    rest = next;
                }
            }
            if is_assignment(rest) {
                push(i, &format!("assignment to {field}"));
            }
            // A method on the field: anything but a read may take `&mut self` and write it (#2577).
            if field != ".log" {
                if let Some(call) = rest.strip_prefix('.') {
                    let name = ident(call);
                    let after = &call[name.len()..];
                    let called = after.starts_with('(') || after.starts_with("::<");
                    if called && !READ_METHODS.contains(&name) {
                        push(i, &format!("method {name} on {field}"));
                    }
                }
            }
        }
    }
    // `&mut <expr>.log`: the expression after `&mut` ends in `.log`.
    for i in find_word(&sq, "&mut") {
        let from = i + 4 + usize::from(sb.get(i + 4) == Some(&b' '));
        let n = sb[from..]
            .iter()
            .take_while(|&&c| is_ident(c) || matches!(c, b'.' | b':' | b'(' | b')' | b'[' | b']'))
            .count();
        let expr = sq[from..from + n].trim_end_matches(')');
        if expr.ends_with(".log") {
            push(i, "&mut <expr>.log");
        }
        if file == "text/revision_log.rs" {
            for field in [".revision", ".floor"] {
                if expr.ends_with(field) || expr.ends_with(&format!("{field}.0")) {
                    push(i, &format!("&mut <expr>{field}"));
                }
            }
        }
    }
    // `<expr>.log` used as a value: moved out (`let l = self.log;`, `f(self.log)`). A method call on it
    // (`.log.advance(`), an assignment (above), `&mut` (above) and a shared `&` are not moves.
    for i in find_word(&sq, ".log") {
        let next = sb.get(i + 4).copied();
        if matches!(next, Some(b'.' | b'=')) {
            continue;
        }
        let start = sq[..i]
            .rfind(|c: char| !(is_ident(c as u8) || c == '.' || c == ':'))
            .map_or(0, |k| k + 1);
        let before = sq[..start].trim_end_matches('(');
        if before.ends_with('&') || before.ends_with("&mut ") || before.ends_with("&mut") {
            continue;
        }
        push(i, "log moved out");
    }
    // `log` bound or initialised in a `Self { … }` / `Document { … }` literal or pattern: a second
    // constructor, or a destructuring that writes the log through the binding.
    for pat in ["Self{", "Document{"] {
        for i in find_word(&sq, pat) {
            if follows_item_word(&sq[..i]) || in_log_impl(i) {
                continue;
            }
            let open = i + pat.len() - 1;
            let end = block_end(sb, open);
            if names_log_field(&sq[open + 1..end.saturating_sub(1)]) {
                push(i, "log in a Document literal or pattern");
            }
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
    // Every `impl` whose self type is `RevisionLog`, by any path: a `Clone`, `Copy` or `Default` impl
    // anywhere, and an inherent impl outside its module (a second constructor).
    for i in find_word(&sq, "impl") {
        let Some(k) = sq[i..].find(['{', ';']) else {
            continue;
        };
        let header = skip_generics(&sq[i + 4..i + k]).trim();
        let (tr, ty) = match find_word(header, "for").last() {
            Some(&f) => (Some(header[..f].trim()), header[f + 3..].trim()),
            None => (None, header),
        };
        let ty = ident_path(ty.trim_start_matches("::"));
        if ty.rsplit("::").next() != Some("RevisionLog") {
            continue;
        }
        match tr {
            Some(tr) => {
                let tr = ident_path(tr.trim_start_matches("::"));
                let tr = tr.rsplit("::").next().unwrap_or("");
                if matches!(tr, "Clone" | "Copy" | "Default") {
                    push(i, &format!("impl {tr} for RevisionLog"));
                }
            }
            None if file != "text/revision_log.rs" => {
                push(i, "impl RevisionLog outside its module")
            }
            None => {}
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
        let label = p
            .strip_prefix(&root)
            .expect("under src")
            .to_string_lossy()
            .replace('\\', "/");
        if p.file_name().is_some_and(|n| n == "tests.rs") {
            // A `tests.rs` is skipped only when its parent declares it under `cfg(test)`.
            if !declared_under_test(&p) {
                found.push(Finding {
                    file: label,
                    line: 1,
                    item: "<top>: tests.rs not declared under cfg(test)".to_string(),
                });
            }
            continue;
        }
        let src = std::fs::read_to_string(&p).expect("readable source");
        found.extend(scan(&label, &src));
    }
    found
}

/// Whether the module file `dir/tests.rs` is declared by its parent (`dir/mod.rs` or `dir.rs`) as
/// `mod tests;` and only under a test-only `cfg`.
fn declared_under_test(tests_rs: &Path) -> bool {
    let dir = tests_rs.parent().expect("a file has a parent");
    let parents = [dir.join("mod.rs"), dir.with_extension("rs")];
    parents.iter().any(|parent| {
        let Ok(src) = std::fs::read_to_string(parent) else {
            return false;
        };
        let code = blank_literals(&src);
        let declared = squeeze(&code).0.contains("mod tests;");
        let outside_tests = squeeze(&blank_tests(&code)).0.contains("mod tests;");
        declared && !outside_tests
    })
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
            // `other.log` read by value (in `==`): a log is never compared, so any value use is flagged.
            "Document::reset: log moved out",
            "<top>: RevisionLog derives Clone",
            "<top>: impl Default for RevisionLog",
        ]
    );
    // Against the real allow-list, the extra log in `Document::reset` and `elsewhere` fails.
    let found = scan("text/document.rs", src);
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
        "text/document.rs",
        "impl Document { fn new() { RevisionLog::new(); } }\n",
    );
    let allowed = &[(
        "text/document.rs: Document::new: RevisionLog::new",
        "reason",
    )];
    assert!(check(&one, allowed).is_empty());
    assert_eq!(check(&one, &[]).len(), 1, "an unlisted finding fails");
    let stale = check(&[], allowed);
    assert!(stale[0].starts_with("stale allow-list entry"), "{stale:?}");
    let two = scan(
        "text/document.rs",
        "impl Document { fn new() { RevisionLog::new(); RevisionLog::new(); } }\n",
    );
    assert_eq!(check(&two, allowed).len(), 1, "two logs at one site fail");
}

/// Independent review round 1's plants (#2428): each is a way to make, replace, copy or rewind a log, and
/// each must give at least one finding the real allow-list does not allow.
#[test]
fn every_reviewed_way_around_the_gate_is_flagged() {
    let plants: &[(&str, &str)] = &[
        ("swap", "impl Document { fn f(&mut self, o: &mut Document) { std::mem::swap(&mut self.log, &mut o.log); } }"),
        ("swap_fields_split", "impl Document { fn f(&mut self, o: &mut Document) { let Document { log, .. } = self; std::mem::swap(log, &mut x); } }"),
        ("replace", "impl Document { fn f(&mut self, l: RevisionLog) { let _ = std::mem::replace(&mut self.log, l); } }"),
        ("replace_ws", "impl Document { fn f(&mut self, l: RevisionLog) { let _ = std::mem::replace(& mut self . log, l); } }"),
        ("ptr_write_rawmut", "impl Document { fn f(&mut self, l: RevisionLog) { unsafe { std::ptr::write(&raw mut self.log, l) } } }"),
        ("ptr_write_addr_of", "impl Document { fn f(&mut self, l: RevisionLog) { unsafe { std::ptr::write(std::ptr::addr_of_mut!(self.log), l) } } }"),
        ("ptr_read_dup_raw", "impl Document { fn f(&self) -> RevisionLog { unsafe { std::ptr::read(&raw const self.log) } } }"),
        ("impl_clone", "impl Clone for RevisionLog { fn clone(&self) -> Self { todo!() } }"),
        ("impl_clone_generic_path", "impl ::core::clone::Clone for crate::revision_log::RevisionLog { fn clone(&self) -> Self { todo!() } }"),
        ("impl_clone_path_self_type", "impl Clone for crate::revision_log::RevisionLog { fn clone(&self) -> Self { todo!() } }"),
        ("impl_default_generic", "impl<T> Default for RevisionLog<T> { fn default() -> Self { todo!() } }"),
        ("derive_cfg_attr", "#[cfg_attr(all(), derive(Clone))]\npub(crate) struct RevisionLog { r: u8 }"),
        ("derive_multi_attr", "#[derive(Debug)]\n#[derive(Clone)]\npub(crate) struct RevisionLog { r: u8 }"),
        ("macro_body_new", "macro_rules! mk { () => { RevisionLog::new() } }"),
        ("macro_dollar", "macro_rules! mk { ($t:ident) => { $t::new() } }\nimpl Document { fn f(&mut self) { self.log = mk!(RevisionLog); } }"),
        ("macro_dollar_noassign", "macro_rules! mk { ($t:ident) => { $t::new() } }\nimpl Document { fn f(&mut self) { let l = mk!(RevisionLog); } }"),
        ("second_ctor_self_literal", "impl Document { fn other(id: DocumentId) -> Self { Self { log: RevisionLog::new(), id } } }"),
        ("second_ctor_moved_log", "impl Document { fn other(prev: Document) -> Self { Self { log: prev.log, id: prev.id } } }"),
        ("second_ctor_shorthand", "impl Document { fn other(prev: Document) -> Document { let log = prev.log; Document { id, log } } }"),
        ("other_module_new", "fn build() -> RevisionLog { RevisionLog::new() }"),
        ("qualified_new", "fn build() -> RevisionLog { crate::revision_log::RevisionLog::new() }"),
        ("angle_new", "fn build() -> RevisionLog { <RevisionLog>::new() }"),
        ("type_alias", "type L = RevisionLog;\nfn build() -> L { L::new() }"),
        ("type_alias_path", "pub(crate) type L = crate::revision_log::RevisionLog;"),
        ("self_new_in_impl", "impl RevisionLog { pub(crate) fn fresh() -> Self { Self::new() } }"),
        ("destructure_assign", "impl Document { fn f(&mut self, l: RevisionLog) { let Self { log, .. } = self; *log = l; } }"),
        ("destructure_ref_mut", "impl Document { fn f(&mut self, l: RevisionLog) { let Document { ref mut log, .. } = *self; *log = l; } }"),
        ("ref_then_assign", "impl Document { fn f(&mut self, l: RevisionLog) { let r = &mut self.log; *r = l; } }"),
        ("method_mut", "impl Document { fn log_mut(&mut self) -> &mut RevisionLog { &mut self.log } }"),
        ("successor_ufcs", "impl Document { fn f(self) -> RevisionLog { RevisionLog::successor(self.log) } }"),
        ("successor_ws", "impl Document { fn f(self) -> RevisionLog { self.log . successor() } }"),
        ("successor_other_name", "impl Document { fn f(self) -> RevisionLog { let l = self.log; l.successor() } }"),
        ("use_glob_fn", "use RevisionLog::new as mk;\nfn f() { mk(); }"),
        // Review round 2: a raw identifier, and source the scan cannot read.
        ("raw_ident_new", "fn f() { let _ = RevisionLog::r#new(); }"),
        ("path_attr", "#[path = \"elsewhere.rs\"]\nmod elsewhere;"),
        ("include", "include!(\"elsewhere.rs\");"),
        // #2577: a path set through `cfg_attr`.
        ("cfg_attr_path", "#[cfg_attr(all(), path = \"../../x.rs\")]\nmod x;"),
        ("cfg_attr_path_among_others", "#[cfg_attr(unix, allow(dead_code), path = \"x.rs\")]\nmod x;"),
        ("cfg_attr_path_inner", "#![cfg_attr(all(), path = \"x.rs\")]"),
    ];
    let mut missed = Vec::new();
    for (name, src) in plants {
        let found = scan("text/document.rs", src);
        if check(&found, &[]).is_empty()
            || found
                .iter()
                .all(|f| ALLOWED.iter().any(|(k, _)| *k == f.key()))
        {
            missed.push(*name);
        }
    }
    assert!(missed.is_empty(), "not flagged: {missed:?}");
    // In the log's own module: a second writer of its revision or floor, a second empty_at caller and a
    // second literal are flagged; an inherent impl there is not by itself.
    let inner: &[(&str, &str)] = &[
        ("inner_write_revision", "impl RevisionLog { pub(crate) fn rewind(&mut self, r: Revision) { self.revision = r; } }"),
        ("inner_write_floor", "impl RevisionLog { pub(crate) fn lower(&mut self) { self.floor = Revision::ZERO; } }"),
        ("inner_empty_at", "impl RevisionLog { pub(crate) fn at(r: Revision) -> Self { RevisionLog::empty_at(r, (1,1)) } }"),
        ("inner_self_empty_at", "impl RevisionLog { pub(crate) fn at(r: Revision) -> Self { Self::empty_at(r, (1,1)) } }"),
        // Review round 2: `Revision`'s field is `pub`, and a `&mut` to a field writes it too.
        ("inner_revision_0_add", "impl RevisionLog { pub(crate) fn f(&mut self) { self.revision.0 += 1; } }"),
        ("inner_revision_0_set", "impl RevisionLog { pub(crate) fn f(&mut self) { self.revision.0 = 0; } }"),
        ("inner_replace_revision", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { let _ = std::mem::replace(&mut self.revision, r); } }"),
        ("inner_ref_floor", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { let p = &mut self.floor; *p = r; } }"),
        ("inner_floor_sub", "impl RevisionLog { pub(crate) fn f(&mut self) { self.floor.0 -= 1; } }"),
        ("inner_literal", "impl RevisionLog { pub(crate) fn at(r: Revision) -> Self { Self { revision: r, floor: r } } }"),
        // #2577: a write through a `&mut self` method of the field or its `.0`.
        ("inner_revision_clone_from", "impl RevisionLog { pub(crate) fn f(&mut self) { self.revision.clone_from(&Revision::ZERO); } }"),
        ("inner_revision_0_add_assign", "impl RevisionLog { pub(crate) fn f(&mut self) { self.revision.0.add_assign(1); } }"),
        ("inner_floor_clone_from", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { self.floor.clone_from(&r); } }"),
        ("inner_floor_0_sub_assign_ws", "impl RevisionLog { pub(crate) fn f(&mut self) { self . floor . 0 . sub_assign (1); } }"),
        ("inner_revision_turbofish", "impl RevisionLog { pub(crate) fn f(&mut self) { self.revision.set::<u8>(0); } }"),
        // Review round 1 (#2476): a parenthesised receiver or place.
        ("inner_paren_clone_from", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { (self.revision).clone_from(&r); } }"),
        ("inner_paren_0_add_assign", "impl RevisionLog { pub(crate) fn f(&mut self) { (self.floor.0).add_assign(1); } }"),
        ("inner_double_paren_0", "impl RevisionLog { pub(crate) fn f(&mut self) { ((self.floor).0).add_assign(1); } }"),
        ("inner_paren_assign", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { (self.revision) = r; } }"),
        // Review round 2 (#2476): a keyword before the `(` starts an expression, not a call.
        ("inner_return_paren", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { return (self.revision).clone_from(&r); } }"),
        ("inner_match_paren", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { match (self.revision).clone_from(&r) { _ => {} } } }"),
        ("inner_for_in_paren", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { for _ in (self.revision).clone_from(&r) {} } }"),
        ("inner_arm_paren", "impl RevisionLog { pub(crate) fn f(&mut self, r: Revision) { match x { _ => (self.floor.0).add_assign(1) } } }"),
        ("inner_call_then_paren", "impl RevisionLog { pub(crate) fn f(&mut self) { g((self.floor)).h(); (self.floor).clone_from(&r); } }"),
    ];
    for (name, src) in inner {
        let found = scan("text/revision_log.rs", src);
        assert!(
            found
                .iter()
                .any(|f| !ALLOWED.iter().any(|(k, _)| *k == f.key())),
            "{name} not flagged: {found:?}"
        );
    }
    // Reads through a method stay unflagged (#2577), as do a `cfg_attr` without a path and a `path` word
    // that sets nothing.
    let reads = "impl RevisionLog { pub(crate) fn f(&self) -> bool { \
        self.revision.next() > self.floor.max(Revision::ZERO) \
        && self.floor.0.checked_sub(1).is_some() && self.revision.0 > 0 \
        && usize::try_from(base.0 - self.floor.0).ok().is_some() && f(self.revision).is_ok() } }\n\
        #[cfg_attr(test, allow(dead_code))]\nfn path() {}";
    let found = scan("text/revision_log.rs", reads);
    assert!(found.is_empty(), "reads flagged: {found:?}");
}
