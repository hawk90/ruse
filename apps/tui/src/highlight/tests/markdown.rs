use crossterm::style::Color;
use ruse_core::Revision;

use crate::highlight::tests::all;
use crate::highlight::*;

#[test]
fn markdown_conceals_heading_prefix_and_faces_content() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"# Title\n\nbody\n";
    let spans = h.spans(Revision(0), src, all(src));
    // The `# ` prefix (marker + space, bytes 0..2) is concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && s.end == 2 && s.conceal),
        "the `# ` heading prefix is concealed; got {spans:?}",
    );
    // The heading content "Title" (bytes 2..7) is a bold title face, not concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 2 && !s.conceal && s.style.bold),
        "heading content is faced bold; got {spans:?}",
    );
    // Body text carries no decoration (nothing concealed off the heading).
    assert!(
        !spans.iter().any(|s| s.conceal && s.start >= 9),
        "no conceal leaks into the body; got {spans:?}",
    );
}

#[test]
fn markdown_conceals_strong_markers_and_faces_content_bold() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"a **bold** z\n";
    let spans = h.spans(Revision(0), src, all(src));
    // The two `**` runs (bytes 2..4 and 8..10) are concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 2 && s.end == 4 && s.conceal),
        "opening `**` concealed; got {spans:?}",
    );
    assert!(
        spans
            .iter()
            .any(|s| s.start == 8 && s.end == 10 && s.conceal),
        "closing `**` concealed; got {spans:?}",
    );
    // `bold` (bytes 4..8) is faced bold and NOT concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 4 && s.end == 8 && s.style.bold && !s.conceal),
        "`bold` content faced bold, visible; got {spans:?}",
    );
}

#[test]
fn markdown_conceals_code_backticks_and_faces_span() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"a `code` z\n";
    let spans = h.spans(Revision(0), src, all(src));
    // Backticks at bytes 2 and 7 are single-char delimiters, concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 2 && s.end == 3 && s.conceal),
        "opening backtick concealed; got {spans:?}",
    );
    assert!(
        spans
            .iter()
            .any(|s| s.start == 7 && s.end == 8 && s.conceal),
        "closing backtick concealed; got {spans:?}",
    );
    // `code` (bytes 3..7) is faced (distinct green) and not concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 3 && s.end == 7 && s.style.fg == Color::Green && !s.conceal),
        "`code` content faced, visible; got {spans:?}",
    );
}

#[test]
fn markdown_conceals_emphasis_markers_and_faces_italic() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"a *x* z\n";
    let spans = h.spans(Revision(0), src, all(src));
    // Single `*` markers at bytes 2 and 4 are concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 2 && s.end == 3 && s.conceal),
        "opening `*` concealed; got {spans:?}",
    );
    assert!(
        spans
            .iter()
            .any(|s| s.start == 4 && s.end == 5 && s.conceal),
        "closing `*` concealed; got {spans:?}",
    );
    // `x` (byte 3..4) is faced italic and visible.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 3 && s.end == 4 && s.style.italic && !s.conceal),
        "`x` faced italic, visible; got {spans:?}",
    );
}

#[test]
fn markdown_shows_link_label_and_conceals_url() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    // `[lab](http://x)` — label at bytes 1..4, the `[` at 0, and `](http://x)` at 4..15.
    let src = b"[lab](http://x)\n";
    let spans = h.spans(Revision(0), src, all(src));
    // The label is faced as a link (blue underline) and visible.
    assert!(
        spans.iter().any(|s| s.start == 1
            && s.end == 4
            && s.style.fg == Color::Blue
            && s.style.underline
            && !s.conceal),
        "link label faced + visible; got {spans:?}",
    );
    // The opening `[` (0..1) is concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && s.end == 1 && s.conceal),
        "opening `[` concealed; got {spans:?}",
    );
    // The `](url)` tail (4..15) is concealed, so the URL never shows.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 4 && s.end == 15 && s.conceal),
        "the `](url)` tail concealed; got {spans:?}",
    );
}

#[test]
fn markdown_heading_content_is_not_inline_reparsed() {
    // Heading behavior is unchanged by slice 1b: `# *hi*` still conceals only the `# ` prefix and
    // faces the whole content as a heading — the `*` markers are NOT concealed as emphasis.
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"# *hi*\n";
    let spans = h.spans(Revision(0), src, all(src));
    // `# ` prefix concealed.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && s.end == 2 && s.conceal),
        "`# ` prefix concealed; got {spans:?}",
    );
    // No emphasis-marker conceal inside the heading content (the `*` at byte 2 stays visible).
    assert!(
        !spans
            .iter()
            .any(|s| s.start == 2 && s.end == 3 && s.conceal),
        "heading content is not inline-reparsed; got {spans:?}",
    );
}

/// RFC-0039 R3 (C1's key): the image-block height is an input of the blocks, so a new height at the same
/// revision and range re-emits them at it, as a fresh highlighter would; the same height again is a hit.
#[test]
fn the_image_height_is_part_of_the_key() {
    let src = std::sync::Arc::new(b"text\n\n![a cat](cat.png)\n\nmore\n".to_vec());
    let whole = all(&src);
    let range = std::slice::from_ref(&whole);
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    h.set_image_rows(2);
    h.refresh(Revision(0), &src, range);
    assert_eq!(h.current().1[0].height, 2);
    h.set_image_rows(12);
    h.refresh(Revision(0), &src, range);
    let mut fresh = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    fresh.set_image_rows(12);
    fresh.refresh(Revision(0), &src, range);
    assert_eq!(h.current(), fresh.current());
    assert_eq!(h.current().1[0].height, 12);
    h.refresh(Revision(0), &src, range);
    let c = h.stats().counts;
    assert_eq!(
        (c.hits, c.misses, c.rebuilds),
        (1, 2, 1),
        "one parse, two queries, one hit"
    );
}

#[test]
fn markdown_image_makes_a_virtline_placeholder() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"text\n\n![a cat](cat.png)\n\nmore\n";
    let (spans, virt) = h.spans_and_virt(Revision(0), src, all(src));
    assert_eq!(
        virt.len(),
        1,
        "one image -> one placeholder block; got {virt:?}"
    );
    assert_eq!(virt[0].label, "a cat", "the alt text is the block label");
    assert_eq!(
        virt[0].after_line, 2,
        "block sits on the image's buffer line (0-based)"
    );
    assert!(virt[0].height >= 1);
    assert!(
        spans.iter().any(|s| s.conceal),
        "the raw image markup is concealed; got {spans:?}",
    );
}

#[test]
fn markdown_list_markers_become_bullets_and_checkboxes() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"- a\n\n- [ ] b\n\n- [x] c\n";
    let spans = h.spans(Revision(0), src, all(src));
    assert!(
        spans
            .iter()
            .any(|s| s.conceal && s.virt == Some("\u{2022} ")),
        "unordered `- ` -> bullet virt; got {spans:?}",
    );
    assert!(
        spans
            .iter()
            .any(|s| s.conceal && s.virt == Some("\u{2610} ")),
        "task `[ ]` -> unchecked box virt; got {spans:?}",
    );
    assert!(
        spans
            .iter()
            .any(|s| s.conceal && s.virt == Some("\u{2611} ")),
        "task `[x]` -> checked box virt; got {spans:?}",
    );
}

#[test]
fn markdown_table_header_bold_and_delimiter_dim() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"| a | b |\n|---|---|\n| 1 | 2 |\n";
    let spans = h.spans(Revision(0), src, all(src));
    // The header row (bytes 0..9) carries a bold face.
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && !s.conceal && s.style.bold),
        "header row is bold; got {spans:?}",
    );
    // The delimiter row (starts at byte 10) is dimmed (DarkGrey).
    let delim = "| a | b |\n".len();
    assert!(
        spans
            .iter()
            .any(|s| s.start == delim && !s.conceal && s.style.fg == Color::DarkGrey),
        "delimiter row is dimmed; got {spans:?}",
    );
    // The header row's leading `|` (byte 0) is dimmed as a length-1 span (wins over the bold).
    assert!(
        spans
            .iter()
            .any(|s| s.start == 0 && s.end == 1 && s.style.fg == Color::DarkGrey),
        "header pipe delimiter is dimmed; got {spans:?}",
    );
}

#[test]
fn markdown_fenced_code_language_label_is_faced() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"```rust\nfn main() {}\n```\n";
    let spans = h.spans(Revision(0), src, all(src));
    // "rust" (bytes 3..7) is faced as a label (DarkYellow), not concealed.
    let label_fg = face_for("label").fg;
    assert!(
        spans
            .iter()
            .any(|s| s.start == 3 && s.end == 7 && !s.conceal && s.style.fg == label_fg),
        "the ```rust language label is faced; got {spans:?}",
    );
}

#[test]
fn markdown_block_quote_is_faced_dim_and_inner_markup_wins() {
    let mut h = CachedHighlight::for_ext("md").expect("markdown grammar loads");
    let src = b"> quoted **bold** text\n";
    let spans = h.spans(Revision(0), src, all(src));
    // The block quote carries a dim (DarkGrey) italic face over its whole span.
    assert!(
        spans
            .iter()
            .any(|s| !s.conceal && s.style.fg == Color::DarkGrey && s.style.italic),
        "block quote is faced dim italic; got {spans:?}",
    );
    // The inner `**bold**` still emits a bold face (a shorter span that wins over the quote base).
    assert!(
        spans.iter().any(|s| !s.conceal && s.style.bold),
        "inner strong markup survives inside the quote; got {spans:?}",
    );
}

/// #2097: the walk enters only the nodes that meet the range, and still emits exactly the spans a walk of
/// the whole tree emits that meet it, in the same order (the last-wins faces of equal lengths depend on
/// it). Over a mixed document (headings, task and plain lists, tables, fences, quotes with markup, links,
/// images) and ranges that start and end inside a list, a table, a fence and a quote. An image block is
/// reported when its paragraph meets the range, and only from the whole walk's set.
#[test]
fn markdown_decorations_of_a_range_match_the_whole_walk_clipped() {
    use crate::highlight::markdown::markdown_decorations;
    let block = "# Head *one*\n\n- [ ] task `code`\n- plain **item**\n  - nested [link](u)\n\n\
                 | a | **b** |\n|---|---|\n| 1 | `2` |\n\n```rust\nfn f() {}\n```\n\n\
                 > quoted **bold**\n> more _it_\n\n![alt text](pic.png)\n\npara with [l](x) end\n\n";
    let doc = block.repeat(40);
    let src = doc.as_bytes();
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_md::LANGUAGE.into())
        .expect("block grammar");
    let tree = parser.parse(src, None).expect("parse");
    let mut inline = tree_sitter::Parser::new();
    inline
        .set_language(&tree_sitter_md::INLINE_LANGUAGE.into())
        .expect("inline grammar");
    let mut whole_virt = Vec::new();
    let whole = markdown_decorations(&tree, src, Some(&mut inline), &all(src), &mut whole_virt, 3);
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(
            src.iter()
                .enumerate()
                .filter(|(_, &b)| b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect();
    let lines_per_block = block.matches('\n').count();
    // (first line, line count): inside a list, a table, a fence, a quote; a whole block; deep; one line.
    let cases = [
        (3, 10),
        (8, 3),
        (12, 9),
        (16, 7),
        (0, lines_per_block),
        (500, 40),
        (17, 1),
    ];
    for (first, n) in cases {
        let range = line_starts[first]..line_starts[(first + n).min(line_starts.len() - 1)];
        let mut virt = Vec::new();
        let got = markdown_decorations(&tree, src, Some(&mut inline), &range, &mut virt, 3);
        let want: Vec<Span> = whole
            .iter()
            .filter(|s| s.start < range.end && s.end > range.start)
            .copied()
            .collect();
        assert_eq!(got, want, "lines {first}..{}", first + n);
        assert!(virt.iter().all(|v| whole_virt.contains(v)), "{virt:?}");
        for v in whole_virt
            .iter()
            .filter(|v| (first..first + n).contains(&v.after_line))
        {
            assert!(
                virt.contains(v),
                "lines {first}..{}: missing {v:?}",
                first + n
            );
        }
    }
}
