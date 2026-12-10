//! `no-process-ids` (RFC-0040 R1, D-081): the evidence for ID-003, "no process-local id crosses a
//! protocol or persisted format". It scans the code that writes the journal and the trace or speaks to
//! a language server or a remote peer, and fails if any of it names a process-local id type:
//! [`PROCESS_IDS`]. Those ids are session- or document-scoped (never reused, or generation-checked, but
//! only within this process), so the journal, the trace, LSP and the remote protocol name a buffer by its
//! path instead.
//!
//! Comments and string or char literals are blanked first (prose that names a type is not a use), and
//! test code is skipped: files named `tests.rs` or `*_tests.rs`, files under a `tests/` directory, and
//! every `#[cfg(test)]` item. A type used through another module (an alias, a re-export) is not followed.

use std::path::{Path, PathBuf};

/// The process-local id types (RFC-0040 R1's scope table). `AnchorNs` and `Cause` arrive with RFC-0040
/// slices 6 and 7; they are listed now so they are born outside the scanned code.
const PROCESS_IDS: &[&str] = &["DocumentId", "ViewId", "AnchorId", "AnchorNs", "Cause"];

/// The scanned sources, relative to the repository root: a directory is scanned recursively.
const SCANNED: &[&str] = &[
    "apps/tui/src/persist",
    "apps/tui/src/lsp",
    "apps/tui/src/remote",
    "crates/core/src/trace.rs",
];

/// `src` with comments and string/char literals replaced by spaces (newlines kept, so line numbers
/// still match).
fn blank_prose(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = b[i..]
                    .iter()
                    .position(|&c| c == b'\n')
                    .map_or(b.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 0;
                let mut j = i;
                while j < b.len() {
                    if b[j..].starts_with(b"/*") {
                        depth += 1;
                        j += 2;
                    } else if b[j..].starts_with(b"*/") {
                        depth -= 1;
                        j += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        j += 1;
                    }
                }
                blank(&mut out, i, j);
                i = j;
            }
            b'r' if matches!(b.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !is_ident(b[i - 1])) =>
            {
                // A raw string: `r"…"`, `r#"…"#`.
                let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
                let open = i + 1 + hashes;
                if b.get(open) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let close: Vec<u8> = std::iter::once(b'"')
                    .chain(std::iter::repeat_n(b'#', hashes))
                    .collect();
                let end = b[open + 1..]
                    .windows(close.len())
                    .position(|w| w == close.as_slice())
                    .map_or(b.len(), |n| open + 1 + n + close.len());
                blank(&mut out, i, end);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < b.len() && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(b.len());
                blank(&mut out, i, end);
                i = end;
            }
            b'\'' => {
                // A char literal (`'x'`, `'\n'`, `'"'`); a lifetime (`'a`) is left alone.
                let end = if b.get(i + 1) == Some(&b'\\') {
                    b[i + 2..]
                        .iter()
                        .position(|&c| c == b'\'')
                        .map(|n| i + 2 + n + 1)
                } else if b.get(i + 2) == Some(&b'\'') {
                    Some(i + 3)
                } else if b.get(i + 1).is_some_and(|&c| c >= 0x80) {
                    // A multi-byte char (`'é'`): its closing quote is within the next four bytes.
                    (3..=5)
                        .find(|&k| b.get(i + k) == Some(&b'\''))
                        .map(|k| i + k + 1)
                } else {
                    None
                };
                match end {
                    Some(end) => {
                        blank(&mut out, i, end);
                        i = end;
                    }
                    None => i += 1,
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).expect("blanking keeps UTF-8 (only ASCII and whole literals change)")
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// `src` (already blanked) with every `#[cfg(test)]` item blanked: a braced item to its matching `}`,
/// or a `mod x;` / `use …;` to its `;`.
fn blank_test_items(src: &str) -> String {
    let mut out = src.as_bytes().to_vec();
    let b = src.as_bytes();
    for (at, _) in src.match_indices("#[cfg(test)]") {
        let after = at + "#[cfg(test)]".len();
        let open = src[after..].find('{').map(|n| after + n);
        let semi = src[after..].find(';').map(|n| after + n);
        let end = match (open, semi) {
            (Some(o), Some(s)) if s < o => s + 1,
            (Some(o), _) => {
                let mut depth = 0usize;
                let mut j = o;
                loop {
                    match b.get(j) {
                        Some(b'{') => depth += 1,
                        Some(b'}') => {
                            depth -= 1;
                            if depth == 0 {
                                break j + 1;
                            }
                        }
                        None => break b.len(),
                        _ => {}
                    }
                    j += 1;
                }
            }
            (None, Some(s)) => s + 1,
            (None, None) => b.len(),
        };
        for c in &mut out[at..end] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    }
    String::from_utf8(out).expect("blanking keeps UTF-8")
}

/// Every `(line, id type)` that names a process-local id in `src`, outside prose and test items.
fn scan(src: &str) -> Vec<(usize, &'static str)> {
    let code = blank_test_items(&blank_prose(src));
    let mut found = Vec::new();
    for (n, line) in code.lines().enumerate() {
        let b = line.as_bytes();
        for id in PROCESS_IDS {
            let named = line.match_indices(id).any(|(at, _)| {
                let before = at.checked_sub(1).map(|p| b[p]);
                let after = b.get(at + id.len()).copied();
                !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
            });
            if named {
                found.push((n + 1, *id));
            }
        }
    }
    found
}

fn is_test_file(p: &Path) -> bool {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || p.components().any(|c| c.as_os_str() == "tests")
}

fn rust_files(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(p)
            .expect("a scanned directory is readable")
            .map(|e| e.expect("dir entry").path())
            .collect();
        entries.sort();
        for e in entries {
            rust_files(&e, out);
        }
    } else if p.extension().is_some_and(|e| e == "rs") {
        out.push(p.to_path_buf());
    }
}

#[test]
fn no_protocol_or_persisted_format_code_names_a_process_local_id() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut problems = Vec::new();
    for rel in SCANNED {
        let at = root.join(rel);
        assert!(at.exists(), "scanned path {rel} is gone: update SCANNED");
        let mut files = Vec::new();
        rust_files(&at, &mut files);
        for f in files {
            let label = f.strip_prefix(&root).unwrap_or(&f).display().to_string();
            if is_test_file(f.strip_prefix(&root).unwrap_or(&f)) {
                continue;
            }
            let src = std::fs::read_to_string(&f).expect("readable source");
            for (line, id) in scan(&src) {
                problems.push(format!(
                    "{label}:{line}: names `{id}`, a process-local id (ID-003): name the buffer by its \
                     path, or keep the id on the caller's side (RFC-0040 R1)"
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_scan_catches_a_planted_id_and_skips_prose_and_tests() {
    let src = "\
use ruse_core::DocumentId;
// a DocumentId in a comment
/* ViewId in a block comment */
fn f(v: ViewId) -> &'static str { \"AnchorId in a string\" }
fn g() -> char { '\"' }
fn h(c: Cause, x: DocumentIdx, y: MyViewId) {}
#[cfg(test)]
mod tests {
    fn helper(a: AnchorId) {}
}
fn after(n: AnchorNs) {}
";
    assert_eq!(
        scan(src),
        [
            (1, "DocumentId"),
            (4, "ViewId"),
            (6, "Cause"),
            (11, "AnchorNs")
        ]
    );
}
