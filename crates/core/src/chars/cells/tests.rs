use super::*;

fn tabs(s: &str) -> Tabs {
    Tabs::new(8, VarStops::parse(s).expect("valid"))
}

/// #2067: nvim v0.12.7 `strdisplaywidth()`: `1️⃣` 1, `❤️` 2, `가나` 4, `a^A` 3, `🇰🇷` 2.
#[test]
fn str_cells_follows_strdisplaywidth() {
    assert_eq!(str_cells("1\u{fe0f}\u{20e3}", false), 1);
    assert_eq!(str_cells("\u{2764}\u{fe0f}", false), 2);
    assert_eq!(str_cells("가나", false), 4);
    assert_eq!(str_cells("a\u{1}", false), 3);
    assert_eq!(str_cells("a\u{1}", true), 5, "uhex: <01>");
    assert_eq!(str_cells("\u{1f1f0}\u{1f1f7}", false), 2);
    assert_eq!(str_cells("", false), 0);
}

/// #1163: nvim's `tabstop_padding`, `tabstop_at`, `tabstop_start`, `tabstop_fromto`.
#[test]
fn var_tab_stops_follow_nvim() {
    let t = tabs("4,8");
    assert_eq!(
        (t.padding(0), t.padding(3), t.padding(4), t.padding(12)),
        (4, 1, 8, 8)
    );
    assert_eq!((t.padding(13), t.padding(20)), (7, 8));
    assert_eq!(
        (
            t.interval_width(0, false),
            t.interval_width(4, false),
            t.interval_width(30, false)
        ),
        (4, 8, 8)
    );
    assert_eq!(
        (t.interval_width(4, true), t.interval_width(2, true)),
        (4, 2)
    );
    assert_eq!(
        (t.start_col(3), t.start_col(5), t.start_col(13)),
        (0, 4, 12)
    );
    assert_eq!(t.fromto(0, 8), (1, 4));
    assert_eq!(t.fromto(0, 12), (2, 0));
    assert_eq!(t.fromto(5, 21), (2, 1));
    assert_eq!(tabs("3,8").fill(12), b"\t\t ".to_vec());
    assert_eq!(Tabs::uniform(4).fromto(2, 9), (2, 1));
    let v = VarStops::parse("2,6").expect("valid");
    assert_eq!((v.sum(0), v.sum(2), v.sum(4)), (0, 8, 20));
    assert_eq!(VarStops::parse(""), Some(VarStops::NONE));
    assert_eq!(VarStops::parse("0"), Some(VarStops::NONE));
    for bad in ["4,0", "a", "4,", ",4", "4,,8", "-1", "10000"] {
        assert_eq!(VarStops::parse(bad), None, "{bad}");
    }
}

#[test]
fn widths_match_nvim() {
    // Probed in nvim 0.12.6 with `virtcol()` on each byte.
    assert_eq!(glyph_cells(Glyph::Byte(0xff), false, false), 4);
    assert_eq!(text_cells("\u{1}", false, false), 2, "^A");
    assert_eq!(text_cells("\u{1}", false, true), 4, "<01> under uhex");
    assert_eq!(text_cells("\u{7f}", false, false), 2, "^?");
    assert_eq!(text_cells("\u{85}", false, false), 4, "<85>");
    assert_eq!(text_cells("\u{feff}", false, false), 6, "<feff>");
    assert_eq!(text_cells("\u{a0}", false, false), 1);
    assert_eq!(text_cells("中", false, false), 2);
    assert_eq!(
        text_cells("\u{301}", false, false),
        1,
        "a lone mark shows on a cell"
    );
    assert_eq!(
        text_cells("\u{301}", true, false),
        0,
        "a mark after <ff> composes onto it"
    );
    assert_eq!(text_cells("e\u{301}", true, false), 1);
}

/// #830: emoji clusters, probed in nvim v0.12.7 with `strdisplaywidth()` (and `virtcol()` of the char
/// after each, which agrees).
#[test]
fn emoji_widths_match_nvim() {
    let cases: &[(&str, &str, usize)] = &[
        ("heart", "\u{2764}", 1),
        ("heart VS16", "\u{2764}\u{fe0f}", 2),
        ("heart VS15", "\u{2764}\u{fe0e}", 1),
        ("grin", "\u{1f600}", 2),
        ("grin VS15", "\u{1f600}\u{fe0e}", 2),
        ("grin VS16", "\u{1f600}\u{fe0f}", 2),
        ("flag KR", "\u{1f1f0}\u{1f1f7}", 2),
        ("lone regional indicator", "\u{1f1f0}", 2),
        ("keycap 1", "1\u{fe0f}\u{20e3}", 1),
        ("keycap # without VS16", "#\u{20e3}", 1),
        ("digit VS16", "1\u{fe0f}", 1),
        ("ascii VS16", "a\u{fe0f}", 1),
        (
            "ZWJ family",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            2,
        ),
        ("thumbs up, skin tone", "\u{1f44d}\u{1f3fd}", 2),
        ("lone skin tone", "\u{1f3fd}", 2),
        ("rainbow flag", "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}", 2),
        ("white flag", "\u{1f3f3}", 2),
        ("copyright", "\u{a9}", 1),
        ("copyright VS16", "\u{a9}\u{fe0f}", 2),
        ("trade mark VS16", "\u{2122}\u{fe0f}", 2),
        ("umbrella VS15", "\u{2614}\u{fe0e}", 2),
        ("arrow VS16", "\u{2194}\u{fe0f}", 2),
        ("sun VS16", "\u{2600}\u{fe0f}", 2),
        ("CJK VS16", "\u{4e00}\u{fe0f}", 2),
        (
            "eye in speech bubble",
            "\u{1f441}\u{fe0f}\u{200d}\u{1f5e8}\u{fe0f}",
            2,
        ),
        ("thermometer", "\u{1f321}", 2),
        ("not emoji-like", "\u{1f322}", 1),
        ("ambiguous A button", "\u{1f170}", 1),
        ("ambiguous A button VS16", "\u{1f170}\u{fe0f}", 2),
        ("reserved", "\u{1fc00}", 1),
    ];
    for &(name, g, cells) in cases {
        assert_eq!(g.graphemes(true).count(), 1, "{name} is one cluster");
        assert_eq!(cluster_width(g), cells, "{name}");
        assert_eq!(text_cells(g, false, false), cells, "{name}");
    }
    // Three regional indicators are a flag and a lone half: 4 cells.
    let three = "\u{1f1f0}\u{1f1f7}\u{1f1fa}";
    assert_eq!(three.graphemes(true).map(cluster_width).sum::<usize>(), 4);
}

#[test]
fn ext_pict_is_sorted_and_disjoint() {
    assert!(EXT_PICT.windows(2).all(|w| w[0].1 < w[1].0));
    assert!(EXT_PICT.iter().all(|&(a, b)| a <= b));
}

#[test]
fn glyphs_split_invalid_bytes_and_keep_clusters() {
    let line = b"e\xcc\x81\xff\xea\xb0a";
    let got: Vec<_> = glyphs(line).collect();
    assert_eq!(
        got,
        vec![
            (0, Glyph::Text("e\u{301}")),
            (3, Glyph::Byte(0xff)),
            (4, Glyph::Byte(0xea)),
            (5, Glyph::Byte(0xb0)),
            (6, Glyph::Text("a")),
        ]
    );
    assert_eq!(invalid_byte_text(0xff), "<ff>");
}
