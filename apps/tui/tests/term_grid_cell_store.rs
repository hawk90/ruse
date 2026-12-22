//! INV-CELL's gate (RFC-0049 slice 4, #2478): a wide glyph's halves are written only as a pair, by the one
//! put of each cell store. The terminal grid's store is `src/term_grid/cells.rs` (`Cells::put`); the
//! painter's is `src/screen.rs` (`Screen::put_clean`). The compiler holds the rule while each store's
//! storage stays private to its module: a write anywhere else (`self.cells.rows[r][c] = …`, a
//! `GridCell { … }` literal, `cell.continuation = …`) does not compile. This scan keeps the storage private:
//! no field of a store type is declared `pub` in any form, and no `pub` function of the store's module hands
//! out a `&mut` (into it or anything else). Comments, literals and test code are blanked first.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses only its literal and test blanking"
)]
mod source_scan;

use std::path::Path;

/// Each store: its file, the text of its one put (so a move of the store fails here, not silently), and
/// the structs whose fields hold or reach the cells (`None`: every struct in the file).
const STORES: &[(&str, &str, Option<&[&str]>)] = &[
    ("src/term_grid/cells.rs", "pub(super) fn put(", None),
    ("src/screen.rs", "fn put_clean(", Some(&["Screen"])),
];

/// The keywords a `pub` item starts with; any other word followed by `:` is a field.
const ITEMS: &[&str] = &[
    "fn", "const", "static", "struct", "enum", "type", "use", "mod", "trait", "impl", "unsafe",
    "async", "extern", "union", "macro",
];

/// What follows `pub` and its scope on `line`, or `None` when the line declares nothing `pub`.
fn after_pub(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("pub")?;
    let rest = match rest.trim_start().strip_prefix('(') {
        Some(scoped) => scoped.split_once(')').map_or("", |(_, r)| r),
        None if rest.starts_with(char::is_whitespace) => rest,
        None => return None, // `pubx`: not the keyword
    };
    Some(rest.trim_start())
}

/// The struct a line opens (`struct Name {` or `struct Name<…> {`), if any.
fn opens_struct(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("struct ")?;
    let name = rest
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()?;
    line.contains('{').then_some(name)
}

/// Each line (1-based) of `src` that makes a store's storage reachable from outside its module: a `pub`
/// field of one of `structs` (every struct for `None`), or a `pub` function whose return type holds a
/// `&mut`.
fn leaks(src: &str, structs: Option<&[&str]>) -> Vec<(usize, String)> {
    let code = source_scan::blank_tests(&source_scan::blank_literals(src));
    let lines: Vec<&str> = code.lines().collect();
    let mut found = Vec::new();
    // The brace depth inside a checked struct's body, 0 outside one.
    let mut depth = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let opened = depth == 0
            && opens_struct(line).is_some_and(|n| structs.is_none_or(|s| s.contains(&n)));
        let inside = depth > 0;
        if opened || inside {
            let opens = line.matches('{').count();
            let closes = line.matches('}').count();
            depth = (depth + opens).saturating_sub(closes);
        }
        let Some(rest) = after_pub(line) else {
            continue;
        };
        let word: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let after = rest[word.len()..].trim_start();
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
        } else if inside
            && !word.is_empty()
            && !ITEMS.contains(&word.as_str())
            && after.starts_with(':')
            && !after.starts_with("::")
        {
            found.push((i + 1, line.trim().to_string()));
        }
    }
    found
}

#[test]
fn each_cell_store_keeps_its_storage_private() {
    for &(file, put, structs) in STORES {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
        let src = std::fs::read_to_string(&path).expect("the cell store exists");
        assert!(
            src.contains(put),
            "{file}: the store's one put ({put}) is not where this gate looks: update STORES"
        );
        let found = leaks(&src, structs);
        assert!(
            found.is_empty(),
            "INV-CELL: {file} exposes its cell storage, so a write outside the one put would compile. \
             Keep the fields private and hand out no `&mut` (add an operation that keeps the pairs \
             instead):\n{found:#?}"
        );
    }
}

/// The planted violations: each form of a leak is found, and what a store legitimately declares is not.
#[test]
fn the_scan_finds_planted_leaks() {
    let planted = [
        "pub(super) struct Cells {\n    pub(super) rows: Vec<Row>,\n}",
        "pub struct GridCell {\n    pub text: String,\n}",
        "pub(crate) struct GridCell {\n    pub(crate) continuation: bool,\n}",
        "struct S {\n    pub(in crate::term_grid) style: CellStyle,\n}",
        "pub struct Generic<'a> {\n    pub cells: &'a mut [u8],\n}",
        "impl Cells {\n    pub(super) fn row_mut(&mut self, r: u16) -> &mut Row {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn cell_mut(\n        &mut self,\n    ) -> Option<&mut GridCell> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub fn rows(&mut self) -> & mut [Row] {\n        todo!()\n    }\n}",
    ];
    for src in planted {
        assert_eq!(leaks(src, None).len(), 1, "missed:\n{src}");
    }
    let screen = "pub struct Screen {\n    cols: u16,\n    pub(crate) cells: Vec<Cell>,\n}";
    assert_eq!(
        leaks(screen, Some(&["Screen"])).len(),
        1,
        "missed:\n{screen}"
    );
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
        assert!(leaks(src, None).is_empty(), "flagged:\n{src}");
    }
    // A struct that only copies cells out (the painter's `Cell`) is not a store type.
    let copy = "pub struct Cell {\n    pub content: Content,\n}\npub struct Screen {\n    cells: Vec<Cell>,\n}";
    assert!(
        leaks(copy, Some(&["Screen"])).is_empty(),
        "flagged:\n{copy}"
    );
}
