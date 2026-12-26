//! Lists duplicate logic in library code, or with `--tests` in test helpers, for the milestone hygiene audit
//! (RFC-0047, D-089, #2400, #2803).
//!
//! Vendored from revue (<https://github.com/hawk90/revue>, MIT), `tools/dupfind` at commit
//! d5f13f7af8aade2a7d519e9c6dffa9dac4073a48 (revue #1833, #1883), "Copyright (c) 2024 hawk", MIT License (the
//! full text in `LICENSE` beside `Cargo.toml`). Changes from that copy: the crate name, this header, files
//! marked `@generated` in their leading comments are skipped, `--paths FILE` keeps only the candidates
//! that touch a listed file and reports listed paths that match no scanned file, and `--tests` scans test
//! helpers instead of library code.
//!
//! Every function body is parsed with `syn` and turned into a token list in
//! which identifiers and literals are each one token, and keywords and
//! punctuation are kept. Renamed copies therefore match. Test code
//! (`#[test]`, `#[cfg(test)]`, `tests.rs`, `*_tests.rs`, `tests/`) is left
//! out: test functions look alike by design.
//!
//! `--tests` turns this around: only test code is scanned (files under a
//! `tests/` directory, `tests.rs`, `*_tests.rs`, and `#[cfg(test)]` items in
//! other files), and of it only the helpers. Test cases (`#[test]`,
//! `#[tokio::test]`, `#[proptest]`, `#[rstest]`, `#[test_case]`, `#[bench]`)
//! and the bodies of `proptest!` and other macros are left out: their
//! look-alike shape is intended. A copied helper is the duplication that
//! counts there (#2803). The default `--block` is 80 instead of 60.
//!
//! Three kinds of candidates are printed:
//! - whole functions with the same token list;
//! - near-miss functions: the Jaccard similarity of their token 8-grams;
//! - shared blocks: a run of tokens found in two functions, or twice in one.
//!
//! Bodies with no `let`, `if`, loop, `?` or method call are tagged `data`
//! (tables, presets, `match` arms to literals); the rest are `logic`.
//!
//! Generated files (`@generated` in a `//` or `//!` line of the leading comment
//! block) are left out: their tables repeat by construction and are fixed in
//! the generator, not here.
//!
//! `--paths FILE` reads one repository-relative path per line (the audit's
//! scope) and prints only the groups and pairs with at least one copy in a
//! listed file. Every function is still compared, so a copy outside the scope
//! of a function inside it is found. Listed paths that match no scanned file
//! are reported on stderr: a typo would otherwise silently drop candidates.
//!
//! ```text
//! cargo run --release --manifest-path tools/dupfind/Cargo.toml -- crates/core/src apps/tui/src
//!     [--whole 40] [--near-tokens 60] [--near 0.7] [--block 60] [--paths FILE] [--tests]
//! ```
//! The milestone audit uses `--block 80` (RFC-0047 §1), and runs again with
//! `--tests` on `apps/tui/tests crates apps/tui/src`.
//! These are candidates for a reader, not findings.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use syn::visit::Visit;

/// One function body.
struct Func {
    file: String,
    name: String,
    start: usize,
    end: usize,
    tokens: Vec<&'static str>,
    /// The source line of each token
    lines: Vec<usize>,
}

impl Func {
    fn at(&self) -> String {
        format!("{}:{}-{} {}", self.file, self.start, self.end, self.name)
    }

    fn block_at(&self, from: usize, len: usize) -> String {
        let (a, b) = (self.lines[from], self.lines[from + len - 1]);
        format!("{}:{}-{} {}", self.file, a, b, self.name)
    }
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "false",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe",
    "use", "where", "while", "Some", "None", "Ok", "Err",
];
const PUNCT: &[&str] = &[
    "!", "#", "$", "%", "&", "'", "*", "+", ",", "-", ".", "/", ":", ";", "<", "=", ">", "?", "@",
    "^", "|", "~",
];

fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        if a.path().is_ident("test") {
            return true;
        }
        a.path().is_ident("cfg")
            && a.meta
                .to_token_stream()
                .into_iter()
                .any(|t| mentions_test(&t))
    })
}

/// `#[cfg(test)]` or a `cfg` that names `test` (`cfg(all(test, unix))`).
fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.meta
                .to_token_stream()
                .into_iter()
                .any(|t| mentions_test(&t))
    })
}

/// A test case (`#[test]`, `#[tokio::test]`, `#[proptest]`, `#[rstest]`, ...), not a helper.
fn is_test_case(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().segments.last().is_some_and(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "test" | "proptest" | "property_test" | "rstest" | "test_case" | "bench"
            )
        })
    })
}

fn mentions_test(t: &TokenTree) -> bool {
    match t {
        TokenTree::Ident(i) => i == "test",
        TokenTree::Group(g) => g.stream().into_iter().any(|t| mentions_test(&t)),
        _ => false,
    }
}

fn normalize(ts: TokenStream, tokens: &mut Vec<&'static str>, lines: &mut Vec<usize>) {
    for t in ts {
        let line = t.span().start().line;
        match t {
            TokenTree::Ident(i) => {
                let s = i.to_string();
                tokens.push(KEYWORDS.iter().find(|k| **k == s).copied().unwrap_or("I"));
            }
            TokenTree::Literal(_) => tokens.push("L"),
            TokenTree::Punct(p) => {
                let c = p.as_char().to_string();
                tokens.push(PUNCT.iter().find(|k| **k == c).copied().unwrap_or("P"));
            }
            TokenTree::Group(g) => {
                let (open, close) = match g.delimiter() {
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::None => ("", ""),
                };
                tokens.push(open);
                lines.push(line);
                normalize(g.stream(), tokens, lines);
                tokens.push(close);
                lines.push(g.span_close().start().line);
                continue;
            }
        }
        lines.push(line);
    }
}

struct Collect<'a> {
    file: &'a str,
    funcs: &'a mut Vec<Func>,
    self_ty: String,
    /// `--tests`: collect test helpers instead of library code.
    tests: bool,
    /// Under `--tests`, whether the item being visited is test code (a test file or a `#[cfg(test)]` item).
    in_test: bool,
}

impl Collect<'_> {
    /// Whether a function with these attributes is collected.
    fn wants(&self, attrs: &[syn::Attribute]) -> bool {
        match self.tests {
            false => !is_test(attrs),
            true => (self.in_test || is_cfg_test(attrs)) && !is_test_case(attrs),
        }
    }

    /// Runs `visit` with `in_test` set when the item is `#[cfg(test)]`.
    fn scoped(&mut self, attrs: &[syn::Attribute], visit: impl FnOnce(&mut Self)) {
        let outer = self.in_test;
        self.in_test |= is_cfg_test(attrs);
        visit(self);
        self.in_test = outer;
    }

    fn push(&mut self, name: String, sig: &syn::Signature, block: &syn::Block) {
        let (mut tokens, mut lines) = (Vec::new(), Vec::new());
        normalize(block.to_token_stream(), &mut tokens, &mut lines);
        self.funcs.push(Func {
            file: self.file.to_string(),
            name,
            start: sig.fn_token.span.start().line,
            end: block.brace_token.span.close().end().line,
            tokens,
            lines,
        });
    }
}

impl<'ast> Visit<'ast> for Collect<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if self.tests {
            self.scoped(&m.attrs, |c| syn::visit::visit_item_mod(c, m));
        } else if !is_test(&m.attrs) {
            syn::visit::visit_item_mod(self, m);
        }
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if self.wants(&f.attrs) {
            self.push(f.sig.ident.to_string(), &f.sig, &f.block);
        }
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if !self.tests && is_test(&i.attrs) {
            return;
        }
        let ty = i.self_ty.to_token_stream().to_string().replace(' ', "");
        let outer = std::mem::replace(&mut self.self_ty, ty);
        self.scoped(&i.attrs, |c| syn::visit::visit_item_impl(c, i));
        self.self_ty = outer;
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if self.wants(&f.attrs) {
            let name = format!("{}::{}", self.self_ty, f.sig.ident);
            self.push(name, &f.sig, &f.block);
        }
    }

    fn visit_trait_item_fn(&mut self, f: &'ast syn::TraitItemFn) {
        if let (Some(block), true) = (&f.default, self.wants(&f.attrs)) {
            self.push(f.sig.ident.to_string(), &f.sig, block);
        }
    }

    fn visit_item_trait(&mut self, t: &'ast syn::ItemTrait) {
        self.scoped(&t.attrs, |c| syn::visit::visit_item_trait(c, t));
    }
}

fn kind(tokens: &[&str]) -> &'static str {
    let control = tokens
        .iter()
        .any(|t| matches!(*t, "let" | "if" | "for" | "while" | "loop" | "?"));
    let method_call = tokens.windows(3).any(|w| w == [".", "I", "("]);
    if control || method_call {
        "logic"
    } else {
        "data"
    }
}

fn hash<T: Hash + ?Sized>(t: &T) -> u64 {
    let mut h = DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// The files `--paths` lists; `None` keeps every candidate.
struct Scope(Option<HashSet<String>>);

impl Scope {
    fn parse(text: &str) -> Self {
        let files = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| relative(l).to_string())
            .collect();
        Scope(Some(files))
    }

    /// The listed files that are not among the scanned ones, sorted.
    fn unmatched(&self, scanned: &HashSet<String>) -> Vec<&str> {
        let mut missing: Vec<&str> = match &self.0 {
            None => Vec::new(),
            Some(set) => set
                .iter()
                .filter(|f| !scanned.contains(*f))
                .map(String::as_str)
                .collect(),
        };
        missing.sort_unstable();
        missing
    }

    /// Whether a candidate with copies in these files is printed.
    fn touches<'a>(&self, mut files: impl Iterator<Item = &'a str>) -> bool {
        match &self.0 {
            None => true,
            Some(set) => files.any(|f| set.contains(f)),
        }
    }
}

/// A path without a leading `./`, so `./apps/x.rs` and `apps/x.rs` match.
fn relative(path: &str) -> &str {
    path.strip_prefix("./").unwrap_or(path)
}

/// Whether the file's leading comment block (`//` or `//!` lines before the
/// first other line) says `@generated`, as ruse's generators write it.
fn is_generated(source: &str) -> bool {
    source
        .lines()
        .map(str::trim_start)
        .take_while(|l| l.is_empty() || l.starts_with("//"))
        .any(|l| l.starts_with("//") && l.contains("@generated"))
}

struct Options {
    roots: Vec<String>,
    whole: usize,
    near_tokens: usize,
    near: f64,
    block: usize,
    scope: Scope,
    tests: bool,
}

fn options() -> Options {
    let tests = std::env::args().any(|a| a == "--tests");
    let mut o = Options {
        roots: Vec::new(),
        whole: 40,
        near_tokens: 60,
        near: 0.7,
        block: if tests { 80 } else { 60 },
        scope: Scope(None),
        tests,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().expect("a value after the option");
        match a.as_str() {
            "--whole" => o.whole = value().parse().expect("--whole N"),
            "--near-tokens" => o.near_tokens = value().parse().expect("--near-tokens N"),
            "--near" => o.near = value().parse().expect("--near 0.0..1.0"),
            "--block" => o.block = value().parse().expect("--block N"),
            "--tests" => {}
            "--paths" => {
                let file = value();
                let text = std::fs::read_to_string(&file)
                    .unwrap_or_else(|e| panic!("--paths {file}: {e}"));
                o.scope = Scope::parse(&text);
            }
            _ => o.roots.push(a),
        }
    }
    if o.roots.is_empty() {
        o.roots.push("src".into());
    }
    o
}

fn is_test_file(path: &str) -> bool {
    path.ends_with("/tests.rs") || path.ends_with("_tests.rs") || path.contains("/tests/")
}

/// The functions of every scanned file, and the scanned files. With `tests`, a file
/// outside the test paths is still scanned for its `#[cfg(test)]` helpers.
fn collect(roots: &[String], tests: bool) -> (Vec<Func>, HashSet<String>) {
    let (mut funcs, mut files) = (Vec::new(), HashSet::new());
    for root in roots {
        for entry in walkdir::WalkDir::new(root).sort_by_file_name() {
            let entry = entry.expect("a readable directory");
            let path = entry.path().to_string_lossy().replace('\\', "/");
            let path = relative(&path).to_string();
            if !path.ends_with(".rs") || (!tests && is_test_file(&path)) {
                continue;
            }
            let source = std::fs::read_to_string(entry.path()).expect("a readable file");
            if is_generated(&source) {
                continue;
            }
            collect_source(&path, &source, tests, &mut funcs);
            files.insert(path);
        }
    }
    (funcs, files)
}

fn collect_source(path: &str, source: &str, tests: bool, funcs: &mut Vec<Func>) {
    let file = syn::parse_file(source).unwrap_or_else(|e| panic!("{path}: {e}"));
    Collect {
        file: path,
        funcs,
        self_ty: String::new(),
        tests,
        in_test: tests && is_test_file(path),
    }
    .visit_file(&file);
}

/// Groups of functions with the same token list. Returns the pairs they cover.
fn whole(funcs: &[Func], min: usize, scope: &Scope) -> HashSet<(usize, usize)> {
    let mut groups: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.tokens.len() >= min)
    {
        groups.entry(hash(&f.tokens)).or_default().push(i);
    }
    let mut groups: Vec<_> = groups.into_values().filter(|g| g.len() > 1).collect();
    groups.sort_by_key(|g| (std::cmp::Reverse(funcs[g[0]].tokens.len() * g.len()), g[0]));
    // Every group's pairs are skipped below, printed or not
    let mut pairs = HashSet::new();
    for g in &groups {
        for (x, &a) in g.iter().enumerate() {
            for &b in &g[x + 1..] {
                pairs.insert((a, b));
            }
        }
    }
    groups.retain(|g| scope.touches(g.iter().map(|&i| funcs[i].file.as_str())));
    println!(
        "# WHOLE: same normalized body, at least {min} tokens: {} groups",
        groups.len()
    );
    for g in &groups {
        let f = &funcs[g[0]];
        println!(
            "## [{}] {} copies, {} tokens",
            kind(&f.tokens),
            g.len(),
            f.tokens.len()
        );
        for &i in g {
            println!("- {}", funcs[i].at());
        }
    }
    pairs
}

fn near(funcs: &[Func], min: usize, threshold: f64, skip: &HashSet<(usize, usize)>, scope: &Scope) {
    const K: usize = 8;
    let grams: Vec<HashSet<u64>> = funcs
        .iter()
        .map(|f| match f.tokens.len() >= min {
            true => f.tokens.windows(K).map(hash).collect(),
            false => HashSet::new(),
        })
        .collect();
    let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, set) in grams.iter().enumerate() {
        for &g in set {
            index.entry(g).or_default().push(i);
        }
    }
    let mut shared: HashMap<(usize, usize), usize> = HashMap::new();
    // An 8-gram in very many functions is boilerplate and says nothing
    for ids in index.values().filter(|ids| ids.len() <= 60) {
        for (x, &a) in ids.iter().enumerate() {
            for &b in &ids[x + 1..] {
                *shared.entry((a, b)).or_default() += 1;
            }
        }
    }
    let mut found: Vec<_> = shared
        .into_iter()
        .filter(|(pair, _)| !skip.contains(pair))
        .filter(|((a, b), _)| {
            scope.touches(
                [&funcs[*a].file, &funcs[*b].file]
                    .map(String::as_str)
                    .into_iter(),
            )
        })
        .map(|((a, b), n)| {
            (
                n as f64 / (grams[a].len() + grams[b].len() - n) as f64,
                a,
                b,
            )
        })
        .filter(|(j, _, _)| *j >= threshold)
        .collect();
    found.sort_by(|x, y| y.0.total_cmp(&x.0).then((x.1, x.2).cmp(&(y.1, y.2))));
    println!();
    println!(
        "# NEAR: token {K}-gram Jaccard at least {threshold}, at least {min} tokens: {} pairs",
        found.len()
    );
    for (j, a, b) in found {
        let (x, y) = (&funcs[a], &funcs[b]);
        println!("- [{}] {j:.2} {} <> {}", kind(&x.tokens), x.at(), y.at());
    }
}

/// Runs of at least `min` tokens found in two functions, or twice in one.
/// Only the longest run of each pair of functions is printed.
fn blocks(funcs: &[Func], min: usize, skip: &HashSet<(usize, usize)>, scope: &Scope) {
    let mut index: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    for (i, f) in funcs.iter().enumerate() {
        for (at, window) in f.tokens.windows(min).enumerate() {
            index.entry(hash(window)).or_default().push((i, at));
        }
    }
    let mut hits: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();
    for occ in index.values().filter(|o| (2..=12).contains(&o.len())) {
        for (x, &a) in occ.iter().enumerate() {
            for &b in &occ[x + 1..] {
                let (a, b) = if a <= b { (a, b) } else { (b, a) };
                // Inside one function, the two copies must not overlap
                if a.0 == b.0 && b.1 < a.1 + min {
                    continue;
                }
                hits.entry((a.0, b.0)).or_default().push((a.1, b.1));
            }
        }
    }
    let mut found = Vec::new();
    for ((a, b), mut at) in hits {
        let files = [&funcs[a].file, &funcs[b].file].map(String::as_str);
        if skip.contains(&(a, b)) || !scope.touches(files.into_iter()) {
            continue;
        }
        at.sort_unstable();
        // Consecutive windows on the same diagonal make one run
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        for (x, y) in at {
            match runs.last_mut() {
                Some(r) if x == r.0 + r.2 && y == r.1 + r.2 => r.2 += 1,
                _ => runs.push((x, y, 1)),
            }
        }
        let (x, y, n) = runs
            .into_iter()
            .max_by_key(|r| (r.2, std::cmp::Reverse((r.0, r.1))))
            .unwrap();
        let len = n + min - 1;
        let (fa, fb) = (&funcs[a], &funcs[b]);
        found.push((
            len,
            kind(&fa.tokens[x..x + len]),
            fa.block_at(x, len),
            fb.block_at(y, len),
        ));
    }
    found.sort_by(|p, q| {
        q.0.cmp(&p.0)
            .then_with(|| p.2.cmp(&q.2))
            .then_with(|| p.3.cmp(&q.3))
    });
    println!();
    println!(
        "# BLOCK: a run of at least {min} tokens in two functions or twice in one: {} pairs",
        found.len()
    );
    for (len, kind, a, b) in found {
        println!("- [{kind}] {len} tokens: {a} <> {b}");
    }
}

fn main() {
    let o = options();
    let (funcs, files) = collect(&o.roots, o.tests);
    eprintln!("{} functions", funcs.len());
    if let Some(set) = &o.scope.0 {
        // A path that matches no scanned file filters out everything it was meant to keep
        let missing = o.scope.unmatched(&files);
        eprintln!(
            "--paths: {} of {} entries matched a scanned file",
            set.len() - missing.len(),
            set.len()
        );
        for f in missing {
            eprintln!("  no scanned file: {f}");
        }
    }
    let same = whole(&funcs, o.whole, &o.scope);
    near(&funcs, o.near_tokens, o.near, &same, &o.scope);
    blocks(&funcs, o.block, &same, &o.scope);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_marker_counts_only_near_the_top() {
        assert!(is_generated("// @generated by tools/x.py\nfn f() {}\n"));
        assert!(is_generated(
            "//! A table (RFC-0033). @generated by\n//! gen.py\n\nuse x;\n"
        ));
        assert!(!is_generated("fn f() {}\n"));
        // Prose or a string after the leading comments is not the marker
        assert!(!is_generated("//! Docs.\nfn f() {}\n// @generated\n"));
        assert!(!is_generated("const M: &str = \"@generated\";\n"));
    }

    #[test]
    fn unmatched_lists_the_paths_no_scanned_file_has() {
        let scope = Scope::parse("apps/tui/src/a.rs\n./crates/core/src/gone.rs\nb.rs\n");
        let scanned: HashSet<String> = ["apps/tui/src/a.rs", "b.rs", "c.rs"]
            .map(String::from)
            .into();
        assert_eq!(scope.unmatched(&scanned), ["crates/core/src/gone.rs"]);
        assert!(Scope(None).unmatched(&scanned).is_empty());
    }

    #[test]
    fn scope_matches_listed_files_with_or_without_dot_slash() {
        let scope = Scope::parse("./apps/tui/src/a.rs\n\n# a comment\ncrates/core/src/b.rs\n");
        assert!(scope.touches(["x.rs", "apps/tui/src/a.rs"].into_iter()));
        assert!(scope.touches(["crates/core/src/b.rs"].into_iter()));
        assert!(!scope.touches(["x.rs", "y.rs"].into_iter()));
        assert!(Scope(None).touches(["x.rs"].into_iter()));
    }

    fn names(path: &str, source: &str, tests: bool) -> Vec<String> {
        let mut funcs = Vec::new();
        collect_source(path, source, tests, &mut funcs);
        funcs.into_iter().map(|f| f.name).collect()
    }

    const TEST_FILE: &str = "
        fn helper() {}
        #[test]
        fn case() {}
        #[tokio::test]
        async fn async_case() {}
        #[proptest]
        fn prop_case(x: u8) {}
        proptest! {
            #[test]
            fn in_macro(x: u8) {}
        }
        struct Rig;
        impl Rig {
            fn step(&self) {}
        }
    ";

    #[test]
    fn tests_mode_keeps_the_helpers_of_a_tests_dir_file_and_drops_the_cases() {
        assert_eq!(
            names("apps/tui/tests/a.rs", TEST_FILE, true),
            ["helper", "Rig::step"]
        );
        assert_eq!(
            names("src/a_tests.rs", TEST_FILE, true),
            ["helper", "Rig::step"]
        );
    }

    const LIB_FILE: &str = "
        fn library() {}
        #[cfg(test)]
        fn top_helper() {}
        #[cfg(test)]
        mod tests {
            fn helper() {}
            #[test]
            fn case() {}
            mod nested {
                fn deep() {}
            }
        }
        #[cfg(all(test, unix))]
        impl Lib {
            fn unix_helper() {}
        }
    ";

    #[test]
    fn tests_mode_keeps_cfg_test_helpers_of_a_library_file() {
        assert_eq!(
            names("apps/tui/src/a.rs", LIB_FILE, true),
            ["top_helper", "helper", "deep", "Lib::unix_helper"]
        );
    }

    #[test]
    fn default_mode_keeps_only_library_code() {
        assert_eq!(names("apps/tui/src/a.rs", LIB_FILE, false), ["library"]);
    }

    #[test]
    fn renamed_copies_normalize_to_the_same_tokens() {
        let body = |src: &str| {
            let f: syn::ItemFn = syn::parse_str(src).unwrap();
            let (mut tokens, mut lines) = (Vec::new(), Vec::new());
            normalize(f.block.to_token_stream(), &mut tokens, &mut lines);
            tokens
        };
        let a = body("fn a(x: u32) -> u32 { let y = x + 1; y * 2 }");
        let b = body("fn b(n: u32) -> u32 { let m = n + 7; m * 3 }");
        assert_eq!(a, b);
        assert_eq!(kind(&a), "logic");
    }
}
