//! Source scanning shared by the tests that gate what production code may name (#2204, #1015): comments,
//! string and char literals blanked, test-only `cfg` items blanked, test files told apart, and the Rust
//! files of a tree listed.

use std::path::{Path, PathBuf};

/// `src` with comments, string literals and char literals blanked (newlines kept, so line numbers hold).
pub fn blank_literals(src: &str) -> String {
    blank(src, false)
}

/// `src` with its comments blanked and its literals kept (#2391: a scan for a name that appears only in
/// strings, such as an environment variable's).
pub fn blank_comments(src: &str) -> String {
    blank(src, true)
}

/// `src` with comments blanked, and literals too unless `literals` keeps them (newlines kept).
fn blank(src: &str, literals: bool) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let keep = |out: &mut String, c: u8| out.push(if c == b'\n' { '\n' } else { ' ' });
    // A literal's bytes `from..to`: blanked, or as they are.
    let literal = |out: &mut String, from: usize, to: usize| {
        if literals {
            out.push_str(&src[from..to]);
        } else {
            for &x in &b[from..to] {
                keep(out, x);
            }
        }
    };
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
            literal(&mut out, i, end);
            i = end;
        } else if c == b'"' {
            let mut end = i + 1;
            while end < b.len() && b[end] != b'"' {
                if b[end] == b'\\' {
                    end += 1;
                }
                end += 1;
            }
            let end = (end + 1).min(b.len());
            literal(&mut out, i, end);
            i = end;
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
                    literal(&mut out, i, end);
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

/// Whether a `cfg` predicate (whitespace removed) holds only under `atom` (RFC-0049 slice 0b; `test`,
/// `debug_assertions`): `atom`, an `all(…)` with such a conjunct, or an `any(…)` whose every alternative
/// is one. `not(…)` never is.
fn implies(pred: &str, atom: &str) -> bool {
    let list = |name: &str| {
        pred.strip_prefix(name)
            .and_then(|s| s.strip_prefix('('))
            .and_then(|s| s.strip_suffix(')'))
            .map(split_top)
    };
    if pred == atom {
        true
    } else if let Some(args) = list("all") {
        args.into_iter().any(|a| implies(a, atom))
    } else if let Some(args) = list("any") {
        !args.is_empty() && args.into_iter().all(|a| implies(a, atom))
    } else {
        false
    }
}

/// `s` split at the commas outside any parentheses, empty parts dropped.
fn split_top(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (j, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&s[start..j]);
                start = j + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts.retain(|p| !p.is_empty());
    parts
}

/// What an attribute covers when one of these follows it (after a visibility); anything else is a field,
/// a variant, a struct-literal field, a statement or a match arm.
const ITEM_KEYWORDS: &[&str] = &[
    "mod",
    "fn",
    "impl",
    "struct",
    "enum",
    "use",
    "const",
    "static",
    "trait",
    "type",
    "macro_rules",
    "union",
    "extern",
    "async",
    "unsafe",
    "default",
];

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// The offset of the bracket closing the one at `open`, if any (none when `open` holds no opener and a
/// closer comes first, as after a `#` that starts no attribute).
fn matching(b: &[u8], open: usize, opener: u8, closer: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (k, &c) in b.iter().enumerate().skip(open) {
        if c == opener {
            depth += 1;
        } else if c == closer {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(k);
            }
        }
    }
    None
}

/// The end (exclusive) of the braced group opened at `open`, or the end of the text.
fn block_end(b: &[u8], open: usize) -> usize {
    matching(b, open, b'{', b'}').map_or(b.len(), |c| c + 1)
}

/// Past whitespace and further outer attributes from `i`.
fn item_start(b: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws(b, i);
        if b.get(i) != Some(&b'#') {
            return i;
        }
        let open = skip_ws(b, i + 1);
        match (b.get(open), matching(b, open, b'[', b']')) {
            (Some(b'['), Some(close)) => i = close + 1,
            _ => return i,
        }
    }
}

/// Whether an item keyword (after a visibility) starts at `i`. A macro invocation needs none: its `;` or
/// braced body ends it either way.
fn is_item(b: &[u8], mut i: usize) -> bool {
    let word = |i: usize| {
        let end = (i..b.len())
            .find(|&k| !(b[k].is_ascii_alphanumeric() || b[k] == b'_'))
            .unwrap_or(b.len());
        (std::str::from_utf8(&b[i..end]).unwrap_or(""), end)
    };
    if word(i).0 == "pub" {
        i = skip_ws(b, i + 3);
        if b.get(i) == Some(&b'(') {
            i = skip_ws(b, matching(b, i, b'(', b')').map_or(b.len(), |c| c + 1));
        }
    }
    let (w, end) = word(i);
    // `default`, `union` and `macro_rules` are contextual: a field may be named so (`union: u8`).
    let contextual = matches!(w, "default" | "union" | "macro_rules");
    ITEM_KEYWORDS.contains(&w) && !(contextual && b.get(skip_ws(b, end)) == Some(&b':'))
}

/// The end (exclusive) of what the outer attribute ending at `i` covers (#2467 review). An item runs to its
/// `;` or its braced body, commas included (`fn f<A, B>`). Anything else stops at the first `,` or `;` outside brackets, before a closer it
/// did not open, or after a braced group that nothing continues (`else`, `.`, `?`, `as`).
fn item_end(b: &[u8], i: usize) -> usize {
    let start = item_start(b, i);
    let item = is_item(b, start);
    if !item && b.get(start) == Some(&b'{') {
        return block_end(b, start);
    }
    let mut depth = 0usize;
    let mut k = start;
    while k < b.len() {
        match b[k] {
            b'{' if depth == 0 => {
                let end = block_end(b, k);
                let next = skip_ws(b, end);
                let continued = b[next..].starts_with(b"else")
                    || b[next..].starts_with(b"as ")
                    || matches!(b.get(next), Some(b'.' | b'?'));
                if item || !continued {
                    return end;
                }
                k = end;
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return k;
                }
                depth -= 1;
            }
            b';' if depth == 0 => return k + 1,
            b',' if depth == 0 && !item => return k + 1,
            _ => {}
        }
        k += 1;
    }
    b.len()
}

/// The end of the block enclosing `i` (an inner attribute's scope): its unmatched `}`, or the end.
fn scope_end(b: &[u8], i: usize) -> usize {
    let mut depth = 0usize;
    for (k, &c) in b.iter().enumerate().skip(i) {
        match c {
            b'{' => depth += 1,
            b'}' if depth == 0 => return k,
            b'}' => depth -= 1,
            _ => {}
        }
    }
    b.len()
}

/// The byte spans of test-only code in `code` (literals blanked): each item, field, variant or statement
/// under a test-only `cfg` (`#[cfg(test)]`, `#[cfg(all(test, unix))]`, split over lines or not), its
/// attribute included, and the scope of an inner `#![cfg(test)]`. `cfg_attr(P, cfg(test))` is not
/// test-only: the item is compiled wherever `P` fails.
pub fn test_spans(code: &str) -> Vec<(usize, usize)> {
    cfg_spans(code, "test")
}

/// The byte spans of the code in `code` (literals blanked) under a `cfg` that holds only under `atom`, as
/// [`test_spans`] finds them for `test`.
pub fn cfg_spans(code: &str, atom: &str) -> Vec<(usize, usize)> {
    let b = code.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'#' {
            i += 1;
            continue;
        }
        let mut open = skip_ws(b, i + 1);
        let inner = b.get(open) == Some(&b'!');
        if inner {
            open = skip_ws(b, open + 1);
        }
        let close = match (b.get(open), matching(b, open, b'[', b']')) {
            (Some(b'['), Some(close)) => close,
            _ => {
                i += 1;
                continue;
            }
        };
        let attr: String = code[open + 1..close]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let test = attr
            .strip_prefix("cfg(")
            .and_then(|s| s.strip_suffix(')'))
            .is_some_and(|p| implies(p, atom));
        if test {
            let end = if inner {
                scope_end(b, close + 1)
            } else {
                item_end(b, close + 1)
            };
            spans.push((i, end));
        }
        i = close + 1;
    }
    spans
}

/// `code` (literals blanked) with its test-only code ([`test_spans`]) blanked too, newlines kept.
pub fn blank_tests(code: &str) -> String {
    let mut out = code.as_bytes().to_vec();
    for (start, end) in test_spans(code) {
        for c in &mut out[start..end.min(code.len())] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    }
    String::from_utf8(out).expect("only whole ASCII-delimited spans are blanked")
}

/// Whether `path` is a test file: one with a `tests` directory among its ancestors (a `src/**/tests/` hub,
/// RFC-0054 U4), or one named `tests.rs` or `*_tests.rs`.
pub fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let in_tests = path
        .parent()
        .is_some_and(|p| p.components().any(|c| c.as_os_str() == "tests"));
    in_tests || name == "tests.rs" || name.ends_with("_tests.rs")
}

/// Every `.rs` file under `dir`, in path order, appended to `out`.
pub fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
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
