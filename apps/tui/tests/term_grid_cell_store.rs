//! INV-CELL's gate (RFC-0049 slice 4, #2478): a wide glyph's halves are written only as a pair, by the one
//! put of each cell store. The terminal grid's store is `src/term_grid/cells.rs` (`Cells::put`); the
//! painter's is `src/screen.rs` (`Screen::put_clean`).
//!
//! The rule: no `&mut` to a store's storage is reachable from outside its module. The compiler holds most of
//! it. The cell types (`GridCell`, `Row`) are private to `cells.rs`, so a signature or trait impl that hands
//! one out is refused (E0446, and `private_interfaces` under `-D warnings`), and every field is private, so a
//! direct write, a cell literal or an in-place push does not compile. What the compiler cannot see is a
//! handout of a public type that reaches into the storage (a `&mut String` into a cell's text, a closure
//! given a row) or a field made `pub`. This scan refuses, in each store file:
//!
//! - a `pub` field of a store struct, named or in a tuple struct's parentheses;
//! - in any non-private fn's signature (whatever `const`, `unsafe`, `async` or `extern` precedes `fn`),
//!   parameters included: `&mut` or `&'a mut` (except the receiver), `*mut`, or a type named `…Mut`
//!   (`IterMut`, `RefMut`, `FnMut`);
//! - an `impl` header naming a `…Mut` trait (`DerefMut`, `IndexMut`, `AsMut`, `BorrowMut`), a `&mut` or
//!   `*mut` type, or `Clone`, `Copy` or `Default` for a store type, and those three derived on one;
//! - a `trait`, `macro_rules!` or non-test `mod` item (each a way to declare public signatures this scan
//!   does not read).
//!
//! Comments, literals and test code are blanked first.

#[allow(
    dead_code,
    reason = "a shared module: this scan uses only its literal and test blanking"
)]
mod source_scan;

use std::path::Path;

/// One cell store: its file, the text of its one put (so a move of the store fails here, not silently), the
/// structs whose fields are checked (`None`: every struct in the file) and the store types (no `Clone`,
/// `Copy` or `Default`).
struct Store {
    file: &'static str,
    put: &'static str,
    fields_of: Option<&'static [&'static str]>,
    types: &'static [&'static str],
}

const STORES: &[Store] = &[
    Store {
        file: "src/term_grid/cells.rs",
        put: "pub(super) fn put(",
        fields_of: None,
        types: &["Cells", "GridCell", "ScrollRow"],
    },
    Store {
        file: "src/screen.rs",
        put: "fn put_clean(",
        fields_of: Some(&["Screen"]),
        types: &["Screen"],
    },
];

/// The traits a store type must not have: each copies or makes a cell outside the put.
const COPYING: &[&str] = &["Clone", "Copy", "Default"];

/// The words that may stand between `pub(…)` and `fn`.
const QUALIFIERS: &[&str] = &["const", "unsafe", "async", "extern", "default"];

/// The keywords a `pub` item starts with; any other word followed by `:` is a field.
const ITEMS: &[&str] = &[
    "fn", "const", "static", "struct", "enum", "type", "use", "mod", "trait", "impl", "unsafe",
    "async", "extern", "union", "macro",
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

/// Why the tokens of a signature or impl header reach for a mutable handle: a `&` (with or without a
/// lifetime) followed by `mut` that is not the `self` receiver, a `*mut`, or a type named `…Mut`.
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

/// The text from line `i` up to the first `{` or `;` (a signature, an impl header, a struct head).
fn head(lines: &[&str], i: usize) -> String {
    lines[i..]
        .iter()
        .flat_map(|l| l.chars().chain(['\n']))
        .take_while(|&c| c != '{' && c != ';')
        .collect()
}

/// What follows `pub` and its scope on `line`; `None` when the line declares nothing `pub`, or only
/// `pub(self)`, which is private.
fn after_pub(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("pub")?;
    let rest = match rest.trim_start().strip_prefix('(') {
        Some(scoped) => {
            let (scope, r) = scoped.split_once(')')?;
            if matches!(scope.trim(), "self" | "in self") {
                return None;
            }
            r
        }
        None if rest.starts_with(char::is_whitespace) => rest,
        None => return None, // `pubx`: not the keyword
    };
    Some(rest.trim_start())
}

/// The struct a line opens (`struct Name {`, `struct Name<…> {` or `struct Name(…)`), if any.
fn opens_struct(line: &str) -> Option<&str> {
    let (before, rest) = line.split_once("struct ")?;
    if !before.trim().is_empty() && !before.trim().starts_with("pub") {
        return None;
    }
    rest.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .filter(|n| !n.is_empty())
}

/// Each line (1-based) of a store file's source that makes its storage reachable from outside its module,
/// with the reason.
fn leaks(src: &str, fields_of: Option<&[&str]>, types: &[&str]) -> Vec<(usize, String)> {
    let code = source_scan::blank_tests(&source_scan::blank_literals(src));
    let lines: Vec<&str> = code.lines().collect();
    let checked = |n: &str| fields_of.is_none_or(|s| s.contains(&n));
    let mut found = Vec::new();
    let mut flag =
        |i: usize, why: String| found.push((i + 1, format!("{why}: {}", lines[i].trim())));
    // The brace depth inside a checked struct's body, 0 outside one.
    let mut depth = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let toks = tokens(line);
        let first = |w: &str| toks.iter().take_while(|t| *t != "{").any(|t| t == w);
        // Items this scan does not read: refuse them in a store file.
        if toks.first().is_some_and(|t| t == "macro_rules") {
            flag(i, "a macro in a store file".into());
        }
        if first("trait") && !first("impl") {
            flag(i, "a trait in a store file".into());
        }
        if first("mod") {
            flag(i, "a module in a store file".into());
        }
        // A derive of a copying trait on a store type: the next struct line names it.
        if line.trim_start().starts_with("#[derive(") {
            let derived: Vec<&str> = COPYING
                .iter()
                .copied()
                .filter(|t| toks.iter().any(|x| x == t))
                .collect();
            let target = lines[i + 1..]
                .iter()
                .find(|l| !l.trim_start().starts_with("#[") && !l.trim().is_empty())
                .and_then(|l| opens_struct(l));
            if let (false, Some(name)) = (derived.is_empty(), target) {
                if types.contains(&name) {
                    flag(i, format!("{derived:?} derived on the store type {name}"));
                }
            }
        }
        // An impl header: no `…Mut` trait or mutable type, and no copying trait for a store type.
        if toks.first().is_some_and(|t| t == "impl") {
            let header = tokens(&head(&lines, i));
            if let Some(why) = mutable_reach(&header) {
                flag(i, format!("an impl naming {why}"));
            }
            if let Some(pos) = header.iter().position(|t| t == "for") {
                let trait_part = &header[..pos];
                let ty = header.get(pos + 1).map(String::as_str).unwrap_or("");
                if types.contains(&ty) && trait_part.iter().any(|t| COPYING.contains(&t.as_str())) {
                    flag(
                        i,
                        format!("a copying trait implemented for the store type {ty}"),
                    );
                }
            }
        }
        // A struct's fields: named ones inside its body, a tuple struct's in its parentheses.
        let opened = (depth == 0).then(|| opens_struct(line)).flatten();
        if let Some(name) = opened.filter(|n| checked(n)) {
            let h = head(&lines, i);
            let tail = h.split_once(name).map_or("", |(_, t)| t).trim_start();
            if tail.starts_with('(') || tail.starts_with('<') && tail.contains('(') {
                let inner = tail.split_once('(').map_or("", |(_, r)| r);
                if inner
                    .split(',')
                    .any(|f| after_pub(f).is_some_and(|r| !r.is_empty()))
                {
                    flag(i, format!("a pub field in the tuple struct {name}"));
                }
            }
        }
        let inside = depth > 0;
        if opened.is_some_and(|n| checked(n)) || inside {
            let opens = line.matches('{').count();
            let closes = line.matches('}').count();
            depth = (depth + opens).saturating_sub(closes);
        }
        let Some(rest) = after_pub(line) else {
            continue;
        };
        let rtoks = tokens(rest);
        let word = rtoks
            .iter()
            .find(|t| !QUALIFIERS.contains(&t.as_str()))
            .map_or("", String::as_str);
        if word == "fn" {
            if let Some(why) = mutable_reach(&tokens(&head(&lines, i))) {
                flag(i, format!("a non-private fn with {why} in its signature"));
            }
        } else if inside
            && rtoks.first().is_some_and(|w| !ITEMS.contains(&w.as_str()))
            && rtoks.get(1).is_some_and(|t| t == ":")
            && rtoks.get(2).is_none_or(|t| t != ":")
        {
            flag(i, "a pub field".into());
        }
    }
    found
}

#[test]
fn each_cell_store_keeps_its_storage_private() {
    for store in STORES {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(store.file);
        let src = std::fs::read_to_string(&path).expect("the cell store exists");
        assert!(
            src.contains(store.put),
            "{}: the store's one put ({}) is not where this gate looks: update STORES",
            store.file,
            store.put
        );
        let found = leaks(&src, store.fields_of, store.types);
        assert!(
            found.is_empty(),
            "INV-CELL: {} lets a write reach its cells outside the one put. Keep the fields private, hand \
             out no `&mut`, and add an operation that keeps the pairs instead:\n{found:#?}",
            store.file
        );
    }
}

const TYPES: &[&str] = &["Cells", "GridCell", "ScrollRow"];

/// The planted violations, one per form: each is found exactly once.
#[test]
fn the_scan_finds_planted_leaks() {
    let planted = [
        // Fields.
        "pub(super) struct Cells {\n    pub(super) rows: Vec<Row>,\n}",
        "pub struct GridCell {\n    pub text: String,\n}",
        "pub(crate) struct GridCell {\n    pub(crate) continuation: bool,\n}",
        "struct S {\n    pub(in crate::term_grid) style: CellStyle,\n}",
        "pub(super) struct Cells(pub(super) Vec<Row>);",
        "pub(super) struct Cells(u16, pub Vec<Row>);",
        // Non-private signatures.
        "impl Cells {\n    pub(super) fn row_mut(&mut self, r: u16) -> &mut Row {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(crate) fn rows_mut(&mut self) -> &mut Vec<Row> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn row<'a>(&'a mut self, r: u16) -> Option<&'a mut Row> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn cell_mut(\n        &mut self,\n    ) -> Option<&mut GridCell> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub fn rows(&mut self) -> & mut [Row] {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn text_mut(&mut self, r: u16, c: u16) -> &mut String {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn rows(&mut self) -> std::slice::IterMut<'_, Row> {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn with_row(&mut self, f: impl FnOnce(&mut Row)) {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) fn rows_ptr(&mut self) -> *mut Row {\n        todo!()\n    }\n}",
        "impl Cells {\n    pub(super) const fn rows_mut(&mut self) -> &mut Vec<Row> {\n        &mut self.rows\n    }\n}",
        "impl Cells {\n    pub(super) unsafe fn rows_mut(&mut self) -> &mut Vec<Row> {\n        &mut self.rows\n    }\n}",
        "impl Cells {\n    pub(super) async fn rows_mut(&mut self) -> &mut Vec<Row> {\n        &mut self.rows\n    }\n}",
        "impl Cells {\n    pub(super) extern \"C\" fn rows_mut(&mut self) -> &mut Vec<Row> {\n        &mut self.rows\n    }\n}",
        "impl Cells {\n    pub(super) fn cell(&self) -> std::cell::RefMut<'_, Row> {\n        todo!()\n    }\n}",
        // Trait impls.
        "impl std::ops::DerefMut for Cells {\n    fn deref_mut(&mut self) -> &mut Vec<Row> {\n        &mut self.rows\n    }\n}",
        "impl std::ops::IndexMut<usize> for Cells {\n    fn index_mut(&mut self, r: usize) -> &mut Row {\n        &mut self.rows[r]\n    }\n}",
        "impl AsMut<[Row]> for Cells {\n    fn as_mut(&mut self) -> &mut [Row] {\n        &mut self.rows\n    }\n}",
        "impl std::borrow::BorrowMut<[Row]> for Cells {\n    fn borrow_mut(&mut self) -> &mut [Row] {\n        &mut self.rows\n    }\n}",
        "impl<'a> IntoIterator for &'a mut Cells {\n    type Item = u8;\n}",
        "impl Clone for GridCell {\n    fn clone(&self) -> GridCell {\n        todo!()\n    }\n}",
        "impl Default for Cells {\n    fn default() -> Cells {\n        todo!()\n    }\n}",
        // Copying derives on a store type.
        "#[derive(Debug, Default, Clone)]\nstruct GridCell {\n    text: String,\n}",
        "#[derive(Clone, Copy)]\npub(super) struct ScrollRow {\n    width: u16,\n}",
        // Items the scan does not read.
        "pub(super) trait RowsMut {\n    fn rows(&self) -> u8;\n}",
        "macro_rules! leak {\n    () => {};\n}",
        "pub(super) mod raw {\n    fn x() {}\n}",
    ];
    for src in planted {
        let found = leaks(src, None, TYPES);
        assert_eq!(found.len(), 1, "planted:\n{src}\nfound: {found:#?}");
    }
    let screen = "pub struct Screen {\n    cols: u16,\n    pub(crate) cells: Vec<Cell>,\n}";
    assert_eq!(
        leaks(screen, Some(&["Screen"]), &["Screen"]).len(),
        1,
        "{screen}"
    );
}

/// What a store legitimately declares is not flagged.
#[test]
fn the_scan_passes_what_a_store_may_declare() {
    let allowed = [
        "pub(super) const COMBINING_MAX: usize = 8;",
        "pub(super) fn put(&mut self, row: u16, col: u16, glyph: &Glyph<'_>, style: CellStyle) -> u16 {}",
        "pub(super) fn grow<'a>(&'a mut self) -> u16 {}",
        "pub(super) fn get(&self, row: u16, col: u16) -> Option<&GridCell> {}",
        "pub(super) fn of_char(c: char) -> Glyph<'static> {}",
        "pub(super) struct Cells {\n    rows: Vec<Row>,\n}",
        "pub(super) struct Cells(Vec<Row>);",
        "pub(super) use std::fmt::Debug;",
        "fn private_mut(&mut self) -> &mut Row {}",
        "pub(self) fn private_too(&mut self) -> &mut Row {}",
        "// pub text: String,",
        "#[derive(Debug)]\nstruct GridCell {\n    text: String,\n}",
        "#[derive(Clone, Copy)]\npub(super) struct Glyph<'a> {\n    text: &'a str,\n}",
        "impl std::ops::Deref for Glyph {\n    type Target = str;\n}",
        "impl Clone for Glyph {}",
        "#[cfg(test)]\nmod tests {\n    pub struct T {\n        pub x: u8,\n    }\n}",
        // The painter's `Cell` is a copy handed out by value; only `Screen` is checked there.
        "#[derive(Clone)]\npub struct Cell {\n    pub content: Content,\n}\npub struct Screen {\n    cells: Vec<Cell>,\n}",
    ];
    for src in allowed {
        let found = if src.contains("Screen") {
            leaks(src, Some(&["Screen"]), &["Screen"])
        } else {
            leaks(src, None, TYPES)
        };
        assert!(found.is_empty(), "flagged:\n{src}\n{found:#?}");
    }
}
