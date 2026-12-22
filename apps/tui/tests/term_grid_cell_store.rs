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
        if opened.is_some_and(&checked) || inside {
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

// --- The terminal grid's store: an allowlist (review round 2) ---
//
// A denylist of handout forms cannot be complete (a type alias of `&mut String`, `-> impl fmt::Write`, a
// wrapper struct holding a `&mut`, interior mutability, an included file all wrote a cell with a green
// denylist). So `cells.rs` is held by what it may declare, not by what it may not:
//
// - its non-private declarations are exactly [`STORE_API`], signature for signature; a new or changed one
//   fails here until it is added, and a mutating one (`&mut self`) must also be driven by
//   `every_store_operation_keeps_the_pairs` (its `apply`), so every write the store offers is checked by the
//   pair property;
// - no `impl Trait for …`; derives are `Debug`, and `Clone`/`Copy` only on [`COPY_TYPES`];
// - no interior mutability (`Cell`, `RefCell`, `UnsafeCell`, `OnceCell`, `OnceLock`, `Mutex`, `RwLock`,
//   `Atomic*`), no `static`, no macro invocation but [`MACROS`], no `macro_rules!`, `mod` or `#[path]`;
// - no `&mut`, `*mut` or `…Mut` type in any struct, enum, union or type alias, private ones included.
//
// `unsafe` is forbidden on the whole `term_grid` module (`#![forbid(unsafe_code)]`), so a read handout
// cannot be cast into a write.

/// The store's whole non-private API, each declaration up to its body (compared token for token).
const STORE_API: &[&str] = &[
    "pub ( super ) const COMBINING_MAX : usize = 8",
    "pub ( super ) struct Glyph < 'a >",
    "pub ( super ) fn of_char ( c : char ) -> Glyph < 'static >",
    "pub ( super ) fn of_cluster ( text : & 'a str ) -> Glyph < 'a >",
    "pub ( super ) fn cols ( & self ) -> u16",
    "pub ( super ) struct Cells",
    "pub ( super ) fn blank ( rows : u16 , cols : u16 ) -> Cells",
    "pub ( super ) fn visible ( & self , row : u16 , col : u16 ) -> Option < ( & str , & CellStyle ) >",
    "pub ( super ) fn glyph_at ( & self , row : u16 , col : u16 ) -> Option < ( & str , CellStyle ) >",
    "pub ( super ) fn cols_at ( & self , row : u16 , col : u16 ) -> u16",
    "pub ( super ) fn put ( & mut self , row : u16 , col : u16 , glyph : & Glyph < '_ > , style : CellStyle ) -> u16",
    "pub ( super ) fn erase ( & mut self , row : u16 , from : u16 , to : u16 , pen : CellStyle ) -> usize",
    "pub ( super ) fn blank_row ( & mut self , row : u16 , pen : CellStyle )",
    "pub ( super ) fn scroll_up ( & mut self , top : u16 , bottom : u16 , n : u16 , pen : CellStyle ) -> u16",
    "pub ( super ) fn scroll_down ( & mut self , top : u16 , bottom : u16 , n : u16 , pen : CellStyle ) -> u16",
    "pub ( super ) fn insert_blanks ( & mut self , row : u16 , col : u16 , n : u16 , pen : CellStyle )",
    "pub ( super ) fn delete_cells ( & mut self , row : u16 , col : u16 , n : u16 , pen : CellStyle )",
    "pub ( super ) fn take_departing ( & mut self , row : u16 ) -> ScrollRow",
    "pub ( super ) fn remap ( & self , rows : u16 , cols : u16 ) -> Cells",
    "pub ( super ) const DEFAULT_PEN : CellStyle = CellStyle",
    "pub struct RowView < 'a >",
    "pub fn width ( & self ) -> u16",
    "pub fn cell ( & self , col : u16 ) -> Option < ( & 'a str , & 'a CellStyle ) >",
    "pub ( super ) struct ScrollRow",
    "pub ( super ) fn view ( & self ) -> RowView < '_ >",
];

/// The store's types that may be `Clone` and `Copy`: a glyph to write and a read-only row view.
const COPY_TYPES: &[&str] = &["Glyph", "GlyphText", "RowView"];

/// The macros the store's code may invoke.
const MACROS: &[&str] = &["assert", "debug_assert", "matches"];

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

/// Words that may stand before a `!` without being a macro name (`if !x`).
const KEYWORDS: &[&str] = &[
    "if", "while", "return", "match", "in", "let", "else", "break", "for", "move", "mut", "as",
    "yield",
];

/// The non-private declarations in `toks`: from each `pub` to its body, `;`, `=` body or a `,` outside
/// brackets (a field), as tokens joined by spaces.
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
            decl.push(t.as_str());
        }
        out.push(decl.join(" "));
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

/// Each way `src` (the store's source) goes beyond what the store may declare. `driven` is the text of the
/// pair property's `apply`, which must call every mutating operation.
fn beyond_the_store(src: &str, driven: &str) -> Vec<String> {
    let code = source_scan::blank_tests(&source_scan::blank_literals(src));
    let toks = tokens(&code);
    let mut found = Vec::new();
    let api: Vec<String> = STORE_API.iter().map(|d| tokens(d).join(" ")).collect();
    for decl in declarations(&toks) {
        if !api.contains(&decl) {
            found.push(format!("not in STORE_API: {decl}"));
        }
    }
    for (i, t) in toks.iter().enumerate() {
        let at = |k: usize| toks.get(i + k).map_or("", String::as_str);
        match t.as_str() {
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
            "derive" if i >= 2 && toks[i - 1] == "[" && toks[i - 2] == "#" => {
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
                    let copy = matches!(name, "Clone" | "Copy") && COPY_TYPES.contains(&target);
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
            "path" if i >= 2 && toks[i - 1] == "[" && toks[i - 2] == "#" => {
                found.push("a #[path] attribute".into());
            }
            w if INTERIOR.contains(&w) || w.starts_with("Atomic") => {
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
    }
    for decl in STORE_API.iter().filter(|d| d.contains("& mut self")) {
        let name = decl.split(" fn ").nth(1).and_then(|r| r.split(' ').next());
        if let Some(name) = name.filter(|n| !driven.contains(&format!(".{n}("))) {
            found.push(format!(
                "{name} is not driven by every_store_operation_keeps_the_pairs"
            ));
        }
    }
    found
}

/// The body of the pair property's `apply` in the store's source.
fn apply_body(src: &str) -> &str {
    let start = src
        .find("fn apply(")
        .expect("every_store_operation_keeps_the_pairs has an apply");
    let end = src[start..]
        .find("\n    }\n")
        .map_or(src.len(), |e| start + e);
    &src[start..end]
}

#[test]
fn the_cell_store_declares_only_its_api() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/term_grid/cells.rs");
    let src = std::fs::read_to_string(&path).expect("the cell store exists");
    let found = beyond_the_store(&src, apply_body(&src));
    assert!(
        found.is_empty(),
        "INV-CELL: src/term_grid/cells.rs declares more than its write API. A new operation goes into \
         STORE_API (here) and, if it writes, into every_store_operation_keeps_the_pairs's apply; nothing \
         else may reach the cells:\n{found:#?}"
    );
}

/// The store's own source with `plant` added: each plant is found, and the store alone is not.
#[test]
fn the_allowlist_finds_planted_declarations() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/term_grid/cells.rs");
    let src = std::fs::read_to_string(&path).expect("the cell store exists");
    let driven = apply_body(&src).to_string();
    assert!(beyond_the_store(&src, &driven).is_empty());
    let planted = [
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
    ];
    for plant in planted {
        let found = beyond_the_store(&format!("{src}\n{plant}\n"), &driven);
        assert!(!found.is_empty(), "missed:\n{plant}");
    }
    // A mutating operation the pair property does not drive.
    let undriven = driven.replace(".take_departing(", ".taken(");
    let found = beyond_the_store(&src, &undriven);
    assert_eq!(
        found,
        ["take_departing is not driven by every_store_operation_keeps_the_pairs"]
    );
}
