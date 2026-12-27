use super::*;

fn cluster(cell: &Cell) -> Option<&str> {
    match &cell.content {
        Content::Cluster(s) => Some(s),
        _ => None,
    }
}

#[test]
fn a_zwj_emoji_is_one_cell_pair_not_three_glyphs() {
    let fam = "👨\u{200D}👩\u{200D}👧";
    let mut s = Screen::new(6, 1);
    let next = s.put(0, 0, fam, Color::Reset, false);
    assert_eq!(
        next, 2,
        "the whole family emoji is ONE width-2 cluster, not 3 wide glyphs"
    );
    assert_eq!(
        cluster(&s.cell(0, 0)),
        Some(fam),
        "the cell holds the entire cluster"
    );
    assert_eq!(s.cell(0, 1).content, Content::Continuation);
}

#[test]
fn a_combining_sequence_stays_in_one_cell_with_its_accent() {
    let mut s = Screen::new(4, 1);
    let next = s.put(0, 0, "e\u{0301}", Color::Reset, false);
    assert_eq!(next, 1, "base + combining acute is one 1-wide cluster");
    assert_eq!(
        cluster(&s.cell(0, 0)),
        Some("e\u{0301}"),
        "the accent is kept, not dropped"
    );
}

#[test]
fn wide_cjk_takes_two_cells() {
    let mut s = Screen::new(6, 1);
    assert_eq!(s.put(0, 0, "宽", Color::Reset, false), 2);
    assert_eq!(s.cell(0, 1).content, Content::Continuation);
}

#[test]
fn diff_emits_only_changed_runs_and_nothing_when_equal() {
    let prev = Screen::new(10, 1);
    let mut cur = Screen::new(10, 1);
    cur.put(0, 3, "X", Color::Reset, false);
    let d = cur.diff(&prev);
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].0, d[0].1), (0, 3));
    assert_eq!(cluster(&d[0].2[0]), Some("X"));
    // Repainting the same frame yields no output — no full redraw.
    let mut same = Screen::new(10, 1);
    same.put(0, 3, "X", Color::Reset, false);
    assert!(same.diff(&cur).is_empty());
}

#[test]
fn a_changed_wide_glyph_run_never_starts_on_the_continuation() {
    let mut prev = Screen::new(6, 1);
    prev.put(0, 0, "a", Color::Reset, false);
    prev.put(0, 1, "宽", Color::Reset, false);
    let mut cur = Screen::new(6, 1);
    cur.put(0, 0, "a", Color::Reset, false);
    cur.put(0, 1, "广", Color::Reset, false);
    let d = cur.diff(&prev);
    assert_eq!(
        d[0].1, 1,
        "run starts at the glyph, not its continuation at col 2"
    );
    assert_eq!(cluster(&d[0].2[0]), Some("广"));
}

#[test]
fn put_styled_carries_bg_and_attributes_and_diff_flags_a_bg_change() {
    let mut s = Screen::new(4, 1);
    let style = CellStyle {
        fg: Color::AnsiValue(1),
        bg: Color::AnsiValue(4),
        bold: true,
        underline: true,
        ..CellStyle::default()
    };
    s.put_styled(0, 0, "X", &style);
    assert_eq!(
        s.cell(0, 0).style,
        style,
        "the full style is stored on the cell"
    );
    // A background-only change must show up in the diff (so flush_diff re-emits it).
    let mut prev = Screen::new(4, 1);
    prev.put_styled(
        0,
        0,
        "X",
        &CellStyle {
            bg: Color::Reset,
            ..style
        },
    );
    assert_eq!(
        s.diff(&prev).len(),
        1,
        "a bg-only difference is a changed run"
    );
}

/// #2054: a narrow cluster over a wide glyph's left half blanks its right half, so no continuation
/// is left without its glyph (the flush skipped it and printed the rest of the run one cell early).
#[test]
fn overwriting_a_wide_glyphs_left_half_blanks_its_right_half() {
    let mut s = Screen::new(4, 1);
    let bg = Color::AnsiValue(4);
    s.put(0, 0, "宽", Color::Reset, false);
    s.set_bg(0, 0, bg);
    s.put(0, 0, "x", Color::Reset, false);
    assert_eq!(cluster(&s.cell(0, 0)), Some("x"));
    assert_eq!(s.cell(0, 1).content, Content::Blank);
    assert_eq!(
        s.cell(0, 1).style.bg,
        bg,
        "the blanked half keeps its style"
    );
}

/// #2054: a narrow cluster over a wide glyph's right half blanks its left half, so no wide glyph is
/// left without its continuation (the flush printed it two cells wide over the new cell).
#[test]
fn overwriting_a_wide_glyphs_right_half_blanks_its_left_half() {
    let mut s = Screen::new(4, 1);
    s.put(0, 0, "宽", Color::Reset, false);
    s.put(0, 1, "x", Color::Reset, false);
    assert_eq!(s.cell(0, 0).content, Content::Blank);
    assert_eq!(cluster(&s.cell(0, 1)), Some("x"));
}

/// #2054: a wide glyph that straddles two others blanks the outer half of each.
#[test]
fn a_wide_glyph_across_two_wide_glyphs_blanks_both_outer_halves() {
    let mut s = Screen::new(6, 1);
    s.put(0, 0, "宽", Color::Reset, false);
    s.put(0, 2, "广", Color::Reset, false);
    s.put(0, 1, "中", Color::Reset, false);
    let row: Vec<Content> = (0..4).map(|c| s.cell(0, c).content).collect();
    assert_eq!(
        row,
        [
            Content::Blank,
            Content::Cluster("中".into()),
            Content::Continuation,
            Content::Blank
        ]
    );
}

#[test]
fn a_size_change_repaints_everything() {
    let prev = Screen::new(4, 1);
    let mut cur = Screen::new(6, 1);
    cur.put(0, 0, "h", Color::Reset, false);
    assert!(
        !cur.diff(&prev).is_empty(),
        "a resize forces a full repaint"
    );
}
