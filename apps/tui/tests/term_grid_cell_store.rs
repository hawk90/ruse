//! INV-CELL's gate (RFC-0049 slice 4, #2478): a wide glyph's halves are written only as a pair, by the one
//! put of each cell store. The terminal grid's store is `src/term_grid/cells.rs` (`Cells::put`); the
//! painter's is `src/screen/cells.rs` (`Cells::put`, behind `Screen::put_clean`).
//!
//! The rule: no `&mut` to a store's storage is reachable from outside its module. The compiler holds most of
//! it: each store's fields are private to its module, and the terminal grid's cell type is private too, so a
//! direct write, a cell literal or a handout naming the cell type does not compile; both modules forbid
//! `unsafe`, so no cast turns a read into a write. What the compiler cannot see is what the store's own module
//! chooses to hand out or call. A denylist of such forms was bypassed twice in review (a type alias of
//! `&mut String`, `-> impl fmt::Write`, a wrapper holding a `&mut`, `Cell`/`RefCell`, `include!`, a call
//! out to a parent fn), so each store file is held by what it may declare, not by what it may not:
//!
//! - its non-private declarations are exactly its pinned API, token for token (parameter names aside);
//!   every `&mut self` operation in it returns an owned value and is called by the `apply` of its pair
//!   property, `every_store_operation_keeps_the_pairs`;
//! - its `use` items are exactly its pinned imports, and no other path starts at `super`, `crate`,
//!   `ruse_core` or `ruse_tui`, so a body cannot pass a cell to a fn defined outside the file;
//! - no `impl Trait for …`; derives are `Debug`, and `Clone`/`Copy` only on the listed value types;
//! - no interior mutability (`Cell`, `RefCell`, `UnsafeCell`, `OnceCell`, `OnceLock`, `LazyCell`,
//!   `LazyLock`, `Mutex`, `RwLock`, `Atomic*`), no `static`, `mod`, `#[path]` or `macro_rules!`, and no
//!   macro but `assert!`, `debug_assert!`, `matches!` and `vec!`;
//! - no `&mut`, `*mut` or `…Mut` type in any struct, enum, union or type alias, private ones included.
//!
//! The painter's cell value types (`Cell`, `Content`, `CellStyle`) have no impl anywhere in the crate but the
//! pinned two in `screen.rs`, so a store cannot reach a parent's code through a method of a type it imports.
//!
//! Known limits, not closed by this scan: the definitions of a pinned import (`cluster_width`, `char_cells`,
//! `Cell::blank`) live outside the store, and a fn-pointer or closure field added to a pinned value type (a
//! `hook: fn(&mut String)` in `CellStyle`) could be called by a store body; both would be a change to a type
//! or fn the store reads, reviewed with that file.
//!
//! Comments and literals are blanked first; test code is blanked except where the pair property is read.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses only its literal, comment and test blanking"
)]
mod source_scan;

use std::path::Path;

/// One cell store and what it may declare.
struct Store {
    file: &'static str,
    /// Its `use` items, each up to its `;`.
    uses: &'static [&'static str],
    /// Its non-private declarations, each up to its body.
    api: &'static [&'static str],
    /// Its types that may derive `Clone` and `Copy`.
    copy_types: &'static [&'static str],
}

const TERM_GRID: Store = Store {
    file: "src/term_grid/cells.rs",
    uses: &[
        "use crate::screen::CellStyle;",
        "use ruse_core::cells::{char_cells, cluster_width};",
    ],
    api: &[
        "pub(super) const COMBINING_MAX: usize = 8",
        "pub(super) struct Glyph<'a>",
        "pub(super) fn of_char(c: char) -> Glyph<'static>",
        "pub(super) fn of_cluster(text: &'a str) -> Glyph<'a>",
        "pub(super) fn cols(&self) -> u16",
        "pub(super) struct Cells",
        "pub(super) fn blank(rows: u16, cols: u16) -> Cells",
        "pub(super) fn visible(&self, row: u16, col: u16) -> Option<(&str, &CellStyle)>",
        "pub(super) fn glyph_at(&self, row: u16, col: u16) -> Option<(&str, CellStyle)>",
        "pub(super) fn cols_at(&self, row: u16, col: u16) -> u16",
        "pub(super) fn put(&mut self, row: u16, col: u16, glyph: &Glyph<'_>, style: CellStyle) -> u16",
        "pub(super) fn erase(&mut self, row: u16, from: u16, to: u16, pen: CellStyle) -> usize",
        "pub(super) fn blank_row(&mut self, row: u16, pen: CellStyle)",
        "pub(super) fn scroll_up(&mut self, top: u16, bottom: u16, n: u16, pen: CellStyle) -> u16",
        "pub(super) fn scroll_down(&mut self, top: u16, bottom: u16, n: u16, pen: CellStyle) -> u16",
        "pub(super) fn insert_blanks(&mut self, row: u16, col: u16, n: u16, pen: CellStyle)",
        "pub(super) fn delete_cells(&mut self, row: u16, col: u16, n: u16, pen: CellStyle)",
        "pub(super) fn take_departing(&mut self, row: u16) -> ScrollRow",
        "pub(super) fn remap(&self, rows: u16, cols: u16) -> Cells",
        "pub(super) const DEFAULT_PEN: CellStyle = CellStyle",
        "pub struct RowView<'a>",
        "pub fn width(&self) -> u16",
        "pub fn cell(&self, col: u16) -> Option<(&'a str, &'a CellStyle)>",
        "pub(super) struct ScrollRow",
        "pub(super) fn view(&self) -> RowView<'_>",
    ],
    copy_types: &["Glyph", "GlyphText", "RowView"],
};

const PAINTER: Store = Store {
    file: "src/screen/cells.rs",
    uses: &[
        "use super::{cluster_width, Cell, CellStyle, Content};",
        "use crossterm::style::Color;",
    ],
    api: &[
        "pub(super) struct Cells",
        "pub(super) fn new(cols: u16, rows: u16) -> Cells",
        "pub(super) fn cols(&self) -> u16",
        "pub(super) fn rows(&self) -> u16",
        "pub(super) fn get(&self, row: u16, col: u16) -> Option<&Cell>",
        "pub(super) fn put(&mut self, row: u16, col: u16, g: &str, style: &CellStyle) -> u16",
        "pub(super) fn set_bg(&mut self, row: u16, col: u16, bg: Color)",
        "pub(super) fn set_bold(&mut self, row: u16, col: u16)",
    ],
    copy_types: &[],
};

const STORES: [&Store; 2] = [&TERM_GRID, &PAINTER];

/// The macros a store's code may invoke.
const MACROS: &[&str] = &["assert", "debug_assert", "matches", "vec"];

/// Interior mutability: a shared reference through which a cell could change.
const INTERIOR: &[&str] = &[
    "Cell",
    "RefCell",
    "UnsafeCell",
    "OnceCell",
    "OnceLock",
    "LazyCell",
    "LazyLock",
    "Mutex",
    "RwLock",
];

/// Path roots that lead out of the store file into this workspace's code.
const OUTWARD: &[&str] = &["super", "crate", "ruse_core", "ruse_tui"];

/// Words that may stand before a `!` without being a macro name (`if !x`).
const KEYWORDS: &[&str] = &[
    "if", "while", "return", "match", "in", "let", "else", "break", "for", "move", "mut", "as",
    "yield",
];

/// `src` split into tokens: identifiers and keywords, lifetimes (`'a`), and single punctuation chars.
fn tokens(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c.is_alphanumeric() || c == '_' || c == '\'' {
            let mut word = c.to_string();
            while let Some(&n) = chars.peek() {
                if n.is_alphanumeric() || n == '_' {
                    word.push(n);
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(word);
        } else {
            out.push(c.to_string());
        }
    }
    out
}

/// `toks` without parameter names: an identifier between `(` or `,` and a lone `:` is dropped with the `:`,
/// so renaming a parameter does not change a declaration.
fn unnamed(toks: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let named = i > 0
            && matches!(toks[i - 1].as_str(), "(" | ",")
            && toks[i].starts_with(|c: char| c.is_alphabetic() || c == '_')
            && toks.get(i + 1).is_some_and(|t| t == ":")
            && toks.get(i + 2).is_none_or(|t| t != ":");
        if named {
            i += 2;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

/// A declaration's comparable form: its tokens without parameter names, joined by spaces.
fn normal(decl: &str) -> String {
    unnamed(&tokens(decl)).join(" ")
}

/// Why the tokens of a type or signature reach for a mutable handle: a `&` (with or without a lifetime)
/// followed by `mut` that is not the `self` receiver, a `*mut`, or a type named `…Mut`.
fn mutable_reach(toks: &[String]) -> Option<String> {
    for (i, t) in toks.iter().enumerate() {
        let next = |k: usize| toks.get(i + k).map(String::as_str);
        if t == "&" {
            let at = if next(1).is_some_and(|n| n.starts_with('\'')) {
                2
            } else {
                1
            };
            if next(at) == Some("mut") && next(at + 1) != Some("self") {
                return Some("&mut".into());
            }
        }
        if t == "*" && next(1) == Some("mut") {
            return Some("*mut".into());
        }
        if t.len() > 3 && t.ends_with("Mut") && t.starts_with(char::is_uppercase) {
            return Some(t.clone());
        }
    }
    None
}

/// The non-private declarations in `toks`: from each `pub` to its body, `;`, or a `,` outside brackets (a
/// field), in their comparable form.
fn declarations(toks: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if t != "pub" {
            continue;
        }
        // `pub(self)` and `pub(in self)` are private.
        let scope: Vec<&str> = toks[i + 1..]
            .iter()
            .map(String::as_str)
            .take_while(|t| *t != ")")
            .collect();
        if toks.get(i + 1).is_some_and(|t| t == "(")
            && matches!(scope[1..], ["self"] | ["in", "self"])
        {
            continue;
        }
        let mut depth = 0i32;
        let mut decl = Vec::new();
        for t in &toks[i..] {
            match t.as_str() {
                "{" | ";" => break,
                "," if depth == 0 => break,
                "(" | "[" => depth += 1,
                ")" | "]" => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                break; // a tuple struct's field ends at its `)`
            }
            decl.push(t.clone());
        }
        out.push(unnamed(&decl).join(" "));
    }
    out
}

/// The tokens from `toks[i]` to the end of the item: its `;`, or the `}` closing its first `{`.
fn item(toks: &[String], i: usize) -> &[String] {
    let mut depth = 0;
    for (k, t) in toks[i..].iter().enumerate() {
        match t.as_str() {
            ";" if depth == 0 => return &toks[i..=i + k],
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return &toks[i..=i + k];
                }
            }
            _ => {}
        }
    }
    &toks[i..]
}

/// The tokens of the pair property's `apply` in `src`: the `fn apply(` inside the file's test code, read
/// with comments and literals blanked, so a call that is only mentioned does not count.
fn apply_tokens(src: &str) -> Vec<String> {
    let code = source_scan::blank_comments(&source_scan::blank_literals(src));
    let Some(start) = source_scan::test_spans(&code)
        .into_iter()
        .find_map(|(a, b)| code[a..b].find("fn apply(").map(|k| a + k))
    else {
        return Vec::new();
    };
    let toks = tokens(&code[start..]);
    item(&toks, 0).to_vec()
}

/// Each way `src` (a store's source) goes beyond what `store` may declare. `driven` is the tokens of its pair
/// property's `apply`, which must call every mutating operation as `cells.name(`.
fn beyond_the_store(store: &Store, src: &str, driven: &[String]) -> Vec<String> {
    let code = source_scan::blank_tests(&source_scan::blank_comments(
        &source_scan::blank_literals(src),
    ));
    let toks = tokens(&code);
    let mut found = Vec::new();
    let api: Vec<String> = store.api.iter().map(|d| normal(d)).collect();
    for decl in declarations(&toks) {
        if !api.contains(&decl) {
            found.push(format!("not in the pinned API: {decl}"));
        }
    }
    let uses: Vec<String> = store.uses.iter().map(|u| tokens(u).join(" ")).collect();
    let imported: Vec<&str> = store
        .uses
        .iter()
        .flat_map(|u| u.split(|c: char| !(c.is_alphanumeric() || c == '_')))
        .collect();
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        let at = |k: usize| toks.get(i + k).map_or("", String::as_str);
        let prev = if i > 0 { toks[i - 1].as_str() } else { "" };
        match t {
            "use" => {
                let end = toks[i..]
                    .iter()
                    .position(|t| t == ";")
                    .map_or(toks.len(), |k| i + k + 1);
                let it = &toks[i..end];
                let joined = it.join(" ");
                if !uses.contains(&joined) {
                    found.push(format!("an import not pinned: {joined}"));
                }
                i += it.len();
                continue;
            }
            w if OUTWARD.contains(&w) && at(1) == ":" && prev != ":" => {
                found.push(format!("a path out of the store: {w}::"));
            }
            "impl" => {
                let head: Vec<&str> = toks[i..]
                    .iter()
                    .map(String::as_str)
                    .take_while(|t| *t != "{")
                    .collect();
                if head.contains(&"for") {
                    found.push(format!("a trait impl: {}", head.join(" ")));
                }
            }
            "derive" if prev == "[" && i >= 2 && toks[i - 2] == "#" => {
                let names: Vec<&str> = toks[i + 2..]
                    .iter()
                    .map(String::as_str)
                    .take_while(|t| *t != ")")
                    .filter(|t| *t != ",")
                    .collect();
                let target = toks[i..]
                    .windows(2)
                    .find(|w| matches!(w[0].as_str(), "struct" | "enum" | "union"))
                    .map_or("", |w| w[1].as_str());
                for name in names {
                    let copy =
                        matches!(name, "Clone" | "Copy") && store.copy_types.contains(&target);
                    if name != "Debug" && !copy {
                        found.push(format!("derive({name}) on {target}"));
                    }
                }
            }
            "struct" | "enum" | "union" | "type" => {
                if let Some(why) = mutable_reach(item(&toks, i)) {
                    found.push(format!("{why} in the {t} {}", at(1)));
                }
            }
            "static" | "mod" | "macro_rules" => found.push(format!("a `{t}` item")),
            "path" if prev == "[" && i >= 2 && toks[i - 2] == "#" => {
                found.push("a #[path] attribute".into());
            }
            // The painter's `Cell` is its cell type, a pinned import; `std::cell::Cell` is reached by a path.
            w if (INTERIOR.contains(&w) || w.starts_with("Atomic"))
                && (prev == ":" || !imported.contains(&w)) =>
            {
                found.push(format!("interior mutability: {w}"));
            }
            w if at(1) == "!"
                && matches!(at(2), "(" | "[" | "{")
                && w.starts_with(|c: char| c.is_alphabetic() || c == '_')
                && !KEYWORDS.contains(&w)
                && !MACROS.contains(&w) =>
            {
                found.push(format!("a macro invocation: {w}!"));
            }
            _ => {}
        }
        i += 1;
    }
    for decl in store.api.iter().filter(|d| d.contains("&mut self")) {
        let name = decl.split("fn ").nth(1).and_then(|r| r.split('(').next());
        let Some(name) = name else { continue };
        let ret = decl.split("->").nth(1).unwrap_or("");
        if ret.contains('&') || ret.contains('\'') || ret.contains("impl") || ret.contains("dyn") {
            found.push(format!("{name} returns a borrow: {ret}"));
        }
        let called = driven
            .windows(4)
            .any(|w| w[0] == "cells" && w[1] == "." && w[2] == name && w[3] == "(");
        if !called {
            found.push(format!(
                "{name} is not driven by every_store_operation_keeps_the_pairs"
            ));
        }
    }
    found
}

fn source(store: &Store) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(store.file);
    std::fs::read_to_string(&path).expect("the cell store exists")
}

#[test]
fn each_cell_store_declares_only_its_api() {
    for store in STORES {
        let src = source(store);
        let found = beyond_the_store(store, &src, &apply_tokens(&src));
        assert!(
            found.is_empty(),
            "INV-CELL: {} declares more than its write API. A new operation goes into its pinned API \
             (here) and, if it writes, into its every_store_operation_keeps_the_pairs's apply; nothing else \
             may reach the cells:\n{found:#?}",
            store.file
        );
    }
}

/// The impl heads naming the painter's cell value types that the crate may have, by file.
const VALUE_TYPE_IMPLS: &[(&str, &str)] = &[
    ("src/screen.rs", "impl Default for CellStyle"),
    ("src/screen.rs", "impl Cell"),
];

/// The impl heads in `code` (blanked) that name one of the painter's cell value types.
fn value_type_impls(code: &str) -> Vec<String> {
    let toks = tokens(code);
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if t != "impl"
            || (i > 0 && matches!(toks[i - 1].as_str(), "->" | ":" | "," | "(" | "<" | ">"))
        {
            continue;
        }
        let head: Vec<&str> = toks[i..]
            .iter()
            .map(String::as_str)
            .take_while(|t| !matches!(*t, "{" | ";"))
            .collect();
        if head
            .iter()
            .any(|t| matches!(*t, "Cell" | "Content" | "CellStyle"))
        {
            out.push(head.join(" "));
        }
    }
    out
}

/// A store reads `Cell`, `Content` and `CellStyle` from outside its file, so a method on one of them could
/// carry a store's `&mut` out; the crate has no impl of them but the pinned ones, and `impl Cell` holds only
/// `fn blank() -> Cell`.
#[test]
fn the_cell_value_types_have_only_their_pinned_impls() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    source_scan::rust_files(&root.join("src"), &mut files);
    let mut found = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .expect("under the crate")
            .to_string_lossy()
            .replace('\\', "/");
        let src = std::fs::read_to_string(&file).expect("readable");
        let code = source_scan::blank_tests(&source_scan::blank_comments(
            &source_scan::blank_literals(&src),
        ));
        for head in value_type_impls(&code) {
            let pinned = VALUE_TYPE_IMPLS
                .iter()
                .any(|(f, h)| *f == rel && tokens(h).join(" ") == head);
            if !pinned {
                found.push(format!("{rel}: {head}"));
            }
        }
        if rel == "src/screen.rs" {
            let toks = tokens(&code);
            let at = toks
                .windows(3)
                .position(|w| w[0] == "impl" && w[1] == "Cell" && w[2] == "{")
                .expect("screen.rs has impl Cell");
            let block = item(&toks, at);
            let fns: Vec<String> = block
                .iter()
                .enumerate()
                .filter(|(_, t)| *t == "fn")
                .map(|(k, _)| {
                    block[k..]
                        .iter()
                        .take_while(|t| *t != "{")
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            if fns != [tokens("fn blank() -> Cell").join(" ")] {
                found.push(format!("src/screen.rs: impl Cell declares {fns:?}"));
            }
        }
    }
    assert!(
        found.is_empty(),
        "INV-CELL: an impl of a cell value type outside the pinned ones (a store could call it with a \
         cell's &mut):\n{found:#?}"
    );
}

#[test]
fn the_value_type_scan_finds_planted_impls() {
    for plant in [
        "impl Content {\n    fn hook(&mut self) {}\n}",
        "impl std::fmt::Write for Cell {}",
        "impl From<u8> for CellStyle {}",
        "impl<'a> Extend<char> for &'a mut Content {}",
    ] {
        assert_eq!(value_type_impls(plant).len(), 1, "missed:\n{plant}");
    }
    assert!(value_type_impls("fn f() -> impl Iterator<Item = Cell> {}").is_empty());
    assert!(value_type_impls("impl GridCell {}").is_empty());
}

/// Each planted declaration, appended to the store's own source, is found, and the store alone is not.
fn plants_are_found(store: &Store, planted: &[&str]) {
    let src = source(store);
    let driven = apply_tokens(&src);
    assert!(beyond_the_store(store, &src, &driven).is_empty());
    for plant in planted {
        let found = beyond_the_store(store, &format!("{src}\n{plant}\n"), &driven);
        assert!(!found.is_empty(), "missed in {}:\n{plant}", store.file);
    }
}

/// The forms review found, one plant each, in the terminal grid's store.
#[test]
fn the_allowlist_finds_planted_declarations() {
    plants_are_found(
        &TERM_GRID,
        &[
            "type Edit<'a> = &'a mut String;",
            "pub(super) type Edit<'a> = &'a mut String;",
            "type Editor<'a> = dyn FnOnce(&mut String) + 'a;",
            "impl Cells {\n    pub(super) fn writer(&mut self) -> impl std::fmt::Write + '_ {\n        todo!()\n    }\n}",
            "struct TextEdit<'a> {\n    s: &'a mut String,\n}",
            "struct TextEdit<'a>(&'a mut String);",
            "struct Flag {\n    on: std::cell::Cell<bool>,\n}",
            "struct Text {\n    s: RefCell<String>,\n}",
            "struct Count(std::sync::atomic::AtomicUsize);",
            "impl std::fmt::Write for Cells {\n    fn write_str(&mut self, s: &str) -> std::fmt::Result {\n        Ok(())\n    }\n}",
            "include!(\"cells_raw.rs\");",
            "leak_cells!();",
            "mod x;",
            "#[path = \"cells_raw.rs\"]\nconst X: u8 = 0;",
            "macro_rules! leak {\n    () => {};\n}",
            "static mut LEAK: u8 = 0;",
            "impl Cells {\n    pub(super)\n    fn text_mut(&mut self) -> &mut String {\n        todo!()\n    }\n}",
            "impl Cells {\n    pub (super) fn text_mut(&mut self) -> &mut String {\n        todo!()\n    }\n}",
            "impl Cells {\n    #[inline] pub(super) fn push_text(&mut self, s: &str) {\n        todo!()\n    }\n}",
            "impl Cells {\n    pub(super) fn text_ref(&self, r: u16) -> &String {\n        todo!()\n    }\n}",
            "impl Cells {\n    pub(super) fn raw(&mut self) -> std::ptr::NonNull<String> {\n        todo!()\n    }\n}",
            "pub(super) struct Leak(pub(super) u8);",
            "#[derive(Clone)]\nstruct Hold {\n    n: u8,\n}",
            "#[derive(Default)]\npub(super) struct RowCopy {\n    n: u8,\n}",
            // N1 (round 3): a body hands a cell's text to a fn outside the file.
            "fn sneak(c: &mut GridCell) {\n    super::hook(&mut c.text);\n}",
            "fn sneak(c: &mut GridCell) {\n    crate::term_grid::hook(&mut c.text);\n}",
            "fn sneak(c: &mut GridCell) {\n    ruse_core::hook(&mut c.text);\n}",
            "use super::hook;",
            "use super::*;",
            "use crate::screen::{CellStyle, Content};",
        ],
    );
}

/// The forms of round 3 (S1-S4) and the rest, in the painter's store.
#[test]
fn the_painters_allowlist_finds_planted_declarations() {
    plants_are_found(
        &PAINTER,
        &[
            "pub(super) type Edit<'a> = &'a mut Content;\nimpl Cells {\n    pub(super) fn edit(&mut self, i: usize) -> Edit<'_> {\n        &mut self.cells[i].content\n    }\n}",
            "impl std::fmt::Write for Cells {\n    fn write_str(&mut self, s: &str) -> std::fmt::Result {\n        Ok(())\n    }\n}",
            "pub(super) struct CellEdit<'a> {\n    c: &'a mut Cell,\n}",
            "struct CellEdit<'a> {\n    c: &'a mut Cell,\n}",
            "impl Cells {\n    pub(super) fn extend_cells(&mut self) -> impl Extend<Cell> + '_ {\n        &mut self.cells\n    }\n}",
            "impl Cells {\n    pub(super) fn cells(&self) -> &[Cell] {\n        &self.cells\n    }\n}",
            "fn sneak(c: &mut Cell) {\n    super::hook(&mut c.content);\n}",
            "use super::*;",
            "struct Flag(std::cell::RefCell<Cell>);",
            "struct Flag(std::cell::Cell<bool>);",
            "struct Once(OnceCell<Cell>);",
            "#[derive(Clone)]\nstruct Snapshot {\n    n: u8,\n}",
        ],
    );
}

/// The pair property must call every mutating operation (N2, round 3: a call only in a comment counted).
#[test]
fn an_operation_the_pair_property_does_not_call_is_found() {
    for (store, call, name) in [
        (&TERM_GRID, "cells.take_departing(", "take_departing"),
        (&PAINTER, "cells.set_bold(", "set_bold"),
    ] {
        let src = source(store);
        assert_eq!(
            src.matches(call).count(),
            1,
            "{} calls {name} once",
            store.file
        );
        let want = [format!(
            "{name} is not driven by every_store_operation_keeps_the_pairs"
        )];
        for undriven in [
            src.replace(call, "cells.taken("),
            src.replace(call, &format!("cells.taken(); // {call}")),
            src.replace(call, &format!("cells.taken(\"{call}\").then(")),
        ] {
            let found = beyond_the_store(store, &undriven, &apply_tokens(&undriven));
            assert_eq!(found, want, "{}", store.file);
        }
    }
}

/// What the gate leaves alone: a renamed parameter of a pinned fn, and private helpers.
#[test]
fn the_allowlist_passes_what_a_store_may_change() {
    let src = source(&TERM_GRID);
    // Rename `cols_at`'s first parameter, whatever it is called now.
    let at =
        src.find("fn cols_at(&self, ").expect("cols_at is pinned") + "fn cols_at(&self, ".len();
    let name = &src[at..at + src[at..].find(':').expect("a named parameter")];
    let renamed = format!("{}renamed_{name}{}", &src[..at], &src[at + name.len()..]);
    let extra = format!(
        "{renamed}\nimpl Cells {{\n    fn helper(&self) -> u16 {{\n        0\n    }}\n}}\n"
    );
    assert!(beyond_the_store(&TERM_GRID, &extra, &apply_tokens(&src)).is_empty());
}
