use crossterm::style::Color;
pub(super) mod markdown;
use ruse_core::Revision;

use super::*;

/// A normalized, order-independent key for comparing two span sets.
fn key(spans: &[Span]) -> Vec<(usize, usize, Color)> {
    let mut v: Vec<_> = spans.iter().map(|s| (s.start, s.end, s.style.fg)).collect();
    v.sort();
    v
}

/// The whole-document range, for tests that want unrestricted spans.
pub(super) fn all(src: &[u8]) -> std::ops::Range<usize> {
    0..src.len()
}

#[test]
fn highlights_rust() {
    let mut h = CachedHighlight::for_ext("rs").expect("rust grammar loads");
    let src = b"fn main() { let x = 1; }";
    let spans = h.spans(Revision(0), src, all(src));
    assert!(!spans.is_empty(), "produces highlight spans for real Rust");
    // `fn` (bytes 0..2) is a keyword → Magenta.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && s.style.fg == Color::Magenta && s.style.bold),
        "the `fn` keyword is colored",
    );
}

#[test]
fn cache_recomputes_only_on_revision_change() {
    let mut h = CachedHighlight::for_ext("rs").expect("rust grammar loads");
    let r0 = Revision(0);
    let r1 = Revision(1);

    let a = b"fn main() {}";
    let n0 = h.spans(r0, a, all(a)).len();
    assert!(n0 > 0, "first call at r0 parses");

    // Same revision AND viewport but *different* bytes: a cache hit returns the stale spans.
    let n0b = b"this is not rust at all !!!";
    let stale = h.spans(r0, n0b, all(a)).len();
    assert_eq!(
        stale, n0,
        "same key reuses the cached spans, ignoring new bytes"
    );

    // A new revision forces a recompute against the bytes actually supplied (empty → no spans).
    let n1 = h.spans(r1, b"", 0..0).len();
    assert_eq!(
        n1, 0,
        "a changed revision reparses; empty source yields no spans"
    );
}

#[test]
fn query_is_bounded_to_the_visible_range() {
    // The viewport win: a capture entirely OUTSIDE the visible range is not returned. Two functions;
    // ask only for the second line's bytes → only its `fn` keyword shows.
    let mut h = CachedHighlight::for_ext("rs").expect("rust grammar loads");
    let src = b"fn a() {}\nfn b() {}\n";
    let line2 = 10..src.len(); // from the start of `fn b`
    let spans = h.spans(Revision(0), src, line2);
    assert!(
        spans.iter().all(|s| s.end > 10),
        "no span from the hidden first line: {spans:?}"
    );
    assert!(
        spans
            .iter()
            .any(|s| s.start == 10 && s.style.fg == Color::Magenta),
        "the visible line's `fn` keyword is colored"
    );
}

#[test]
fn highlights_other_languages_by_extension() {
    // JSON and Python load + produce spans (multi-language, F-015). An unknown extension is None.
    let mut j = CachedHighlight::for_ext("json").expect("json grammar loads");
    assert!(
        !j.spans(Revision(0), br#"{"k": 1}"#, 0..8).is_empty(),
        "json produces highlight spans"
    );
    let src = b"def f():\n    return 1\n";
    let mut p = CachedHighlight::for_ext("py").expect("python grammar loads");
    assert!(
        !p.spans(Revision(0), src, all(src)).is_empty(),
        "python produces highlight spans"
    );
    assert!(
        CachedHighlight::for_ext("xyz").is_none(),
        "an unsupported extension has no highlighter"
    );
}

#[test]
fn each_supported_language_loads_and_highlights() {
    // Every dispatched extension must build a highlighter and produce at least one span for a small
    // real snippet — this pins that the per-crate query-const name (HIGHLIGHT_QUERY vs
    // HIGHLIGHTS_QUERY) and the grammar are wired correctly. Alias extensions map to the same grammar.
    let cases: &[(&str, &[u8])] = &[
        ("rs", b"fn main() { let x = 1; }"),
        ("json", br#"{"k": 1}"#),
        ("py", b"def f():\n    return 1\n"),
        ("sh", b"echo \"$HOME\"\n"),
        ("bash", b"for i in 1 2; do echo $i; done\n"),
        ("c", b"int main(void) { return 0; }"),
        ("h", b"#define N 1\n"),
        ("go", b"package main\nfunc main() {}\n"),
        ("js", b"const x = () => 42;"),
        ("jsx", b"const el = <div/>;"),
        ("css", b"a { color: red; }"),
    ];
    for (ext, src) in cases {
        let mut h = CachedHighlight::for_ext(ext).unwrap_or_else(|| panic!("{ext} grammar loads"));
        assert!(
            !h.spans(Revision(0), src, 0..src.len()).is_empty(),
            "{ext} produces highlight spans",
        );
    }
}

#[test]
fn injections_highlight_rust_macro_bodies() {
    // A macro body is a flat `token_tree` to the outer grammar: individual keyword TOKENS still
    // highlight, but STRUCTURE does not — a call `work()` is just an identifier token, never a
    // `call_expression`, so the outer query cannot color `work` as a function. The rust->rust
    // injection re-parses the body as Rust, recovering that structure. `work` at the same offset is
    // Reset without injection and @function (Blue) with it.
    let mut h = Highlight::for_ext("rs").expect("rust grammar");
    let src = b"macro_rules! m { () => { work() }; }";
    let tree = h.parser.parse(src, None).expect("parse");
    let at = src
        .windows(4)
        .position(|w| w == b"work")
        .expect("source has `work`");
    let fn_color_at = |spans: &[Span]| {
        spans
            .iter()
            .find(|s| s.start == at && s.end == at + 4)
            .map(|s| s.style.fg)
    };
    let base = h.spans_from(&tree, src, 0..src.len());
    let full = h.spans_with_injections(&tree, src, 0..src.len());
    assert_ne!(
        fn_color_at(&base),
        Some(Color::Blue),
        "outer grammar sees the call target as a flat token, not a function: {base:?}"
    );
    assert_eq!(
        fn_color_at(&full),
        Some(Color::Blue),
        "injection re-parses the macro body, coloring the call target as a function: {full:?}"
    );
}

#[test]
fn injected_spans_are_bounded_to_the_viewport() {
    // Injected highlights obey the same viewport bound as base highlights: a macro body entirely
    // above the visible range contributes nothing.
    let mut h = Highlight::for_ext("rs").expect("rust grammar");
    let src = b"macro_rules! m { () => { let x = 1; }; }\nfn tail() {}\n";
    let tree = h.parser.parse(src, None).expect("parse");
    let tail = src
        .windows(2)
        .position(|w| w == b"fn")
        .expect("has a tail fn");
    let full = h.spans_with_injections(&tree, src, tail..src.len());
    assert!(
        full.iter().all(|s| s.end > tail),
        "no injected span leaks from the hidden macro line: {full:?}"
    );
}

#[test]
fn non_injecting_grammars_are_unaffected() {
    // JSON ships no injections query, so its spans are exactly the base highlights (no panic, no
    // change). This pins that the injection path is a no-op when `injections` is None.
    let mut j = CachedHighlight::for_ext("json").expect("json grammar loads");
    assert!(
        !j.spans(Revision(0), br#"{"k": [1, 2, 3]}"#, 0..16)
            .is_empty(),
        "json still highlights with the injection path in place"
    );
}

#[test]
fn incremental_matches_full_parse_across_edits() {
    // The correctness contract for incremental parsing: reusing the previous tree must yield the
    // SAME spans as parsing each state from scratch, across a realistic edit sequence (append,
    // insert-in-middle, delete, replace). tree-sitter guarantees an incremental parse equals a
    // fresh one; this pins that our InputEdit diff feeds it correctly.
    let states: &[&[u8]] = &[
        b"fn main() {}",
        b"fn main() { let x = 1; }",
        b"fn main() {\n    let x = 1;\n}",
        b"fn main() {\n    let x = 42;\n}",
        b"fn main() {\n    let x = 42;\n    // done\n}",
        b"fn add(a: u32) -> u32 {\n    a + 1\n}",
        b"",
        b"struct S { field: String }",
    ];
    let mut inc = CachedHighlight::for_ext("rs").expect("grammar");
    for (i, s) in states.iter().enumerate() {
        let inc_spans = inc.spans(Revision(i as u64), s, all(s)).to_vec();
        let mut fresh = CachedHighlight::for_ext("rs").expect("grammar");
        let fresh_spans = fresh.spans(Revision(0), s, all(s)).to_vec();
        assert_eq!(
            key(&inc_spans),
            key(&fresh_spans),
            "incremental spans diverged from a full parse at state {i}: {:?}",
            std::str::from_utf8(s)
        );
    }
}

/// #1650: whether nvim's `cindent_on()` holds is read per grammar (each entry must say), and found from
/// the parsed language even for a grammar without a name (JSON). nvim v0.12.6's runtime/indent has an
/// `'indentexpr'` or `'cindent'` for every bundled filetype but Markdown (and Org, parsed as Markdown).
#[test]
fn nvim_has_an_indenter_for_every_bundled_filetype_but_markdown() {
    for (ext, want) in [
        ("rs", true),
        ("json", true),
        ("py", true),
        ("sh", true),
        ("c", true),
        ("go", true),
        ("js", true),
        ("css", true),
        ("md", false),
    ] {
        let (lang, _) = grammar_for(ext).expect("bundled");
        assert_eq!(nvim_has_indenter(&lang), want, "{ext}");
    }
    let mut parser = Parser::new();
    parser
        .set_language(&grammar_for("json").expect("json").0)
        .expect("language");
    let tree = parser.parse("{}", None).expect("parse");
    assert!(nvim_has_indenter(&tree.language()));
}

/// D1 (#1003): two panes' ranges are queried apart and each range's spans clipped to it, so a long span
/// the second range's query returns (a block comment opening above it) cannot repaint the first range's
/// specific faces in the last-wins flatten.
#[test]
fn a_long_span_of_one_range_keeps_out_of_another() {
    let red = CellStyle {
        fg: Color::Red,
        ..CellStyle::default()
    };
    let green = CellStyle {
        fg: Color::Green,
        ..CellStyle::default()
    };
    let span = |start, end, style| Span {
        start,
        end,
        style,
        conceal: false,
        virt: None,
    };
    let mut out = Vec::new();
    cache::push_clipped(&mut out, vec![span(0, 2, red)], &(0..10));
    cache::push_clipped(&mut out, vec![span(0, 20, green)], &(10..20));
    assert_eq!(
        out.iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(),
        [(0, 2), (10, 20)]
    );
    // An empty span (a virtual-text anchor) stays when it sits in the range, and goes when it does not.
    let mut out = Vec::new();
    cache::push_clipped(
        &mut out,
        vec![span(5, 5, red), span(25, 25, red), span(30, 40, red)],
        &(0..10),
    );
    assert_eq!(out.len(), 1);
}

/// Several ranges of one buffer (two panes on it, #1003): each is queried, its spans stay inside it, and
/// the cache holds for the same revision and ranges.
#[test]
fn several_ranges_query_each_and_cache_on_the_set() {
    let mut h = CachedHighlight::for_ext("rs").expect("rust grammar loads");
    let src = b"fn a() {}\n/* one\ntwo */\nfn b() {}\n";
    let ranges = [0..17, 17..src.len()];
    h.refresh(Revision(0), &std::sync::Arc::new(src.to_vec()), &ranges);
    let spans = h.current().0.to_vec();
    assert!(
        spans
            .iter()
            .all(|s| ranges.iter().any(|r| r.start <= s.start && s.end <= r.end)),
        "every span inside one range: {spans:?}"
    );
    assert!(spans.iter().any(|s| s.start == 0), "`fn a` is faced");
    assert!(spans.iter().any(|s| s.start == 24), "`fn b` is faced");
    // The comment, from both ranges, clipped to each.
    assert!(spans.iter().any(|s| (s.start, s.end) == (10, 17)));
    assert!(spans.iter().any(|s| (s.start, s.end) == (17, 23)));
    // Same revision and ranges: a cache hit, even over other bytes.
    h.refresh(Revision(0), &std::sync::Arc::default(), &ranges);
    assert_eq!(h.current().0, spans.as_slice());
}
