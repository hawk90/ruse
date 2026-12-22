//! INV-CELL's gate (RFC-0049 slice 4, #2478): the terminal grid's cells are written only by the store in
//! `src/term_grid/cells.rs`, whose one put keeps a wide glyph's halves a pair. The compiler holds that
//! while the store's storage stays private: a write anywhere else (`self.cells.rows[r][c] = …`, a
//! `GridCell { … }` literal, `cell.continuation = …`) does not compile. This scan keeps it private: no
//! field of the store's types is declared `pub` in any form, and no `pub` function hands out a `&mut`
//! into it. Comments, literals and test code are blanked first.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses only its literal and test blanking"
)]
mod source_scan;

use std::path::Path;

const STORE: &str = "src/term_grid/cells.rs";

/// The keywords a `pub` item starts with; any other word followed by `:` is a field.
const ITEMS: &[&str] = &[
    "fn", "const", "static", "struct", "enum", "type", "use", "mod", "trait", "impl", "unsafe",
    "async", "extern", "union", "macro",
];

/// Each line (1-based) of `src` that makes the store's storage reachable from outside its module: a `pub`
/// field, or a `pub` function whose return type holds a `&mut`.
fn leaks(src: &str) -> Vec<(usize, String)> {
    let code = source_scan::blank_tests(&source_scan::blank_literals(src));
    let lines: Vec<&str> = code.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(rest) = line.trim_start().strip_prefix("pub") else {
            continue;
        };
        let rest = match rest.trim_start().strip_prefix('(') {
            Some(scoped) => scoped.split_once(')').map_or("", |(_, r)| r),
            None if rest.starts_with(char::is_whitespace) => rest,
            None => continue, // `pubx`: not the keyword
        }
        .trim_start();
        let word: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if word == "fn" {
            let sig: String = lines[i..]
                .iter()
                .flat_map(|l| l.chars().chain(['\n']))
                .take_while(|&c| c != '{' && c != ';')
                .collect();
            let ret = sig.split_once("->").map_or("", |(_, r)| r);
            if ret.replace(char::is_whitespace, "").contains("&mut") {
                found.push((i + 1, line.trim().to_string()));
            }
        } else if !word.is_empty()
            && !ITEMS.contains(&word.as_str())
            && rest[word.len()..].trim_start().starts_with(':')
            && !rest[word.len()..].trim_start().starts_with("::")
        {
            found.push((i + 1, line.trim().to_string()));
        }
    }
    found
}

#[test]
fn the_cell_store_keeps_its_storage_private() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(STORE);
    let src = std::fs::read_to_string(&path).expect("the cell store exists");
    assert!(
        src.contains("pub(super) fn put("),
        "the store's one put is not where this gate looks: update STORE"
    );
    let found = leaks(&src);
    assert!(
        found.is_empty(),
        "INV-CELL: {STORE} exposes its storage, so a write outside the one put would compile. Keep the \
         fields private and hand out no `&mut` (add an operation that keeps the pairs instead):\n{found:#?}"
    );
}

/// The planted violations: each form of a leak is found, and what the store legitimately declares is not.
#[test]
fn the_scan_finds_planted_leaks() {
    let planted = [
        "pub(super) struct Cells {\n    pub(super) rows: Vec<Row>,\n}",
        "pub struct GridCell {\n    pub text: String,\n}",
        "pub(crate) struct GridCell {\n    pub(crate) continuation: bool,\n}",
        "struct S {\n    pub(in crate::term_grid) style: CellStyle,\n}",
        "impl Cells {\n    pub(super) fn row_mut(&mut self, r: u16) -> &mut Row {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn cell_mut(\n        &mut self,\n    ) -> Option<&mut GridCell> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub fn rows(&mut self) -> & mut [Row] {\n        todo!()\n    }\n}",
    ];
    for src in planted {
        assert_eq!(leaks(src).len(), 1, "missed:\n{src}");
    }
    let allowed = [
        "pub(super) const COMBINING_MAX: usize = 8;",
        "pub(super) fn put(&mut self, row: u16, col: u16, glyph: &Glyph<'_>, style: CellStyle) -> u16 {}",
        "pub(super) fn get(&self, row: u16, col: u16) -> Option<&GridCell> {}",
        "pub(super) fn of_char(c: char, buf: &'a mut [u8; 4]) -> Glyph<'a> {}",
        "pub(super) struct Cells {\n    rows: Vec<Row>,\n}",
        "pub(super) use std::fmt::Debug;",
        "// pub text: String,",
        "#[cfg(test)]\nmod tests {\n    pub struct T {\n        pub x: u8,\n    }\n}",
    ];
    for src in allowed {
        assert!(leaks(src).is_empty(), "flagged:\n{src}");
    }
}
