use super::*;

fn pair(open: char, close: char, around: bool) -> Motion {
    Motion::Pair {
        open,
        close,
        around,
    }
}

fn quote(ch: char, around: bool) -> Motion {
    Motion::Quote { ch, around }
}

/// The text an operator over `m` would take (`d`/`y` register content), after the
/// exclusive-linewise rule, plus whether it is linewise.
fn take(b: &str, cur: usize, m: Motion, count: u32) -> (String, bool) {
    let (s, e, line) = op_span(b.as_bytes(), cur, m, count);
    (b[s..e].to_string(), line)
}

fn sel(b: &str, anchor: usize, cur: usize, m: Motion, count: u32) -> Option<String> {
    let (a, c) = visual(b.as_bytes(), anchor, cur, m, count)?;
    let (lo, hi) = (a.min(c), a.max(c));
    let hi = if hi < b.len() {
        motion::next_boundary(b.as_bytes(), hi)
    } else {
        hi
    };
    Some(b[lo..hi].to_string())
}

#[test]
fn words_stop_at_the_line_break() {
    let iw = Motion::InnerWord;
    let aw = Motion::AWord;
    // #740: trailing blanks, empty line, last word on a line, only word on a line.
    assert_eq!(take("foo  \n  bar", 4, iw, 1), ("  ".into(), false));
    assert_eq!(take("a\n\nb", 2, iw, 1), ("".into(), false));
    assert_eq!(take("foo bar\nbaz", 4, aw, 1), (" bar".into(), false));
    assert_eq!(take("foo\nbar", 0, aw, 1), ("foo".into(), false));
    assert_eq!(take("  foo\nbar", 2, aw, 1), ("foo".into(), false));
    assert_eq!(take("foo  \nbar", 4, aw, 1), ("  \nbar".into(), false));
    // Counts do cross lines, but never take the next line's first char by accident.
    assert_eq!(
        take("foo bar\nbaz qux", 4, iw, 2),
        ("bar\nbaz".into(), false)
    );
    assert_eq!(
        take("foo bar\nbaz qux", 4, iw, 3),
        ("bar\nbaz ".into(), false)
    );
    assert_eq!(
        take("foo bar\nbaz qux", 4, aw, 2),
        ("bar\nbaz ".into(), false)
    );
    assert_eq!(
        take("foo\n\nbar baz", 0, iw, 4),
        ("foo\n\nbar ".into(), false)
    );
    // Multibyte words; the empty buffer.
    assert_eq!(take("한글 abc\ndef", 0, aw, 1), ("한글 ".into(), false));
    assert_eq!(take("abc 한글\ndef", 4, aw, 1), (" 한글".into(), false));
    // Vim classes split a Latin word from a Hangul particle; a cluster keeps its marks (#1136).
    assert_eq!(take("API를 x", 0, iw, 1), ("API".into(), false));
    assert_eq!(take("API를 x", 3, iw, 1), ("를".into(), false));
    assert_eq!(take("x API를 y", 2, aw, 1), (" API".into(), false));
    assert_eq!(take("x 가\u{301}b", 7, iw, 1), ("b".into(), false));
    assert_eq!(take("x 가\u{301}b", 2, iw, 1), ("가\u{301}".into(), false));
    assert_eq!(take("", 0, iw, 1), ("".into(), false));
    assert_eq!(take("", 0, aw, 1), ("".into(), false));
    // A newline-terminated buffer: the final `\n` is the last line's terminator.
    assert_eq!(take("foo bar\n", 6, aw, 1), (" bar".into(), false));
}

#[test]
fn repeated_word_objects_extend_a_visual_area() {
    let b = "foo bar baz";
    // `viw` then `iw`: the anchor stays, the cursor grows by one word / blank run each time.
    assert_eq!(sel(b, 0, 2, Motion::InnerWord, 1).as_deref(), Some("foo "));
    assert_eq!(
        sel(b, 0, 3, Motion::InnerWord, 1).as_deref(),
        Some("foo bar")
    );
    assert_eq!(
        sel(b, 0, 0, Motion::InnerWord, 3).as_deref(),
        Some("foo bar")
    );
    assert_eq!(sel(b, 0, 1, Motion::InnerWord, 1).as_deref(), Some("foo"));
    // Cursor before the anchor: extend backward.
    assert_eq!(sel(b, 10, 9, Motion::InnerWord, 1).as_deref(), Some("baz"));
    assert_eq!(sel(b, 10, 8, Motion::InnerWord, 1).as_deref(), Some(" baz"));
}

#[test]
fn quotes_honour_backslash_escapes() {
    let i = quote('"', false);
    assert_eq!(take(r#"a"b\"c"d"#, 0, i, 1).0, r#"b\"c"#);
    assert_eq!(take(r#"a"b\"c"d"#, 4, i, 1).0, r#"b\"c"#);
    assert_eq!(take(r#""a\"b" "c""#, 9, i, 1).0, "c");
    assert_eq!(
        take(r#"x "a\"b" y"#, 0, quote('"', true), 1).0,
        r#""a\"b" "#
    );
    assert_eq!(take(r#""a\\" b "c""#, 0, i, 1).0, r"a\\");
    assert_eq!(take(r#"x "한\"글" y"#, 0, i, 1).0, r#"한\"글"#);
    assert_eq!(take(r#""a" x "b""#, 4, i, 1).0, " x ");
    assert_eq!(take(r#"x "ab" y"#, 0, i, 2).0, r#""ab""#);
    assert_eq!(take("no quotes", 3, i, 1), ("".into(), false));
    // `vi"` then `i"` takes the quotes.
    assert_eq!(sel(r#"x "ab" y"#, 3, 4, i, 1).as_deref(), Some(r#""ab""#));
}

#[test]
fn sentences_pick_the_sentence_or_gap_under_the_cursor() {
    let is = Motion::InnerSentence;
    let as_ = Motion::ASentence;
    assert_eq!(take("Hi. Bye.", 3, is, 1).0, " ");
    assert_eq!(take("Hi. Bye.", 3, as_, 1).0, " Bye.");
    assert_eq!(take("Hi there. Bye.", 13, as_, 1).0, " Bye.");
    assert_eq!(take("Hi there. Bye.", 0, as_, 1).0, "Hi there. ");
    assert_eq!(take("A b. C d. E f.", 0, is, 2).0, "A b. ");
    assert_eq!(take("A b. C d. E f.", 0, as_, 2).0, "A b. C d. ");
    assert_eq!(take("가나. 다라. 마바.", 8, as_, 1).0, "다라. ");
    // A sentence ending its line is linewise under an operator (exclusive end at the next line start).
    assert_eq!(take("Hi.\nBye.", 0, is, 1), ("Hi.\n".into(), true));
    assert_eq!(take("", 0, is, 1), ("".into(), false));
}

#[test]
fn block_counts_climb_outward_and_search_forward() {
    let i = pair('(', ')', false);
    assert_eq!(take("((a))", 2, i, 2).0, "(a)");
    assert_eq!(take("((a))", 0, i, 2).0, "");
    assert_eq!(take("((a))", 2, i, 3).0, "");
    assert_eq!(take("x((a)b)y", 3, pair('(', ')', true), 2).0, "((a)b)");
    assert_eq!(take("foo\n(bar)", 0, i, 1).0, "bar");
    assert_eq!(take("(a(b)c)", 4, i, 1).0, "b");
    assert_eq!(take("(한(글)x)", 7, i, 2).0, "한(글)x");
    assert_eq!(take(r"(a \) b)", 1, i, 1).0, r"a \) b");
    // Visual: a repeated `a(` grows to the enclosing block; `i(` too once the area is the whole inner.
    assert_eq!(
        sel("x((a) b)y", 3, 3, pair('(', ')', true), 1).as_deref(),
        Some("(a)")
    );
    assert_eq!(
        sel("x((a) b)y", 2, 4, pair('(', ')', true), 1).as_deref(),
        Some("((a) b)")
    );
    assert_eq!(sel("((ab))", 2, 3, i, 1).as_deref(), Some("(ab)"));
    // No enclosing block left to grow into: the object fails and the selection stays. (nvim then beeps
    // and flushes typeahead, which is why this is a unit test rather than an oracle fixture.)
    assert_eq!(sel("(x(ab)y)", 1, 6, i, 1), None);
}

fn objects() -> Vec<Motion> {
    let mut v = vec![
        Motion::InnerWord,
        Motion::AWord,
        Motion::InnerBigWord,
        Motion::ABigWord,
        Motion::InnerSentence,
        Motion::ASentence,
    ];
    for (o, c) in [('(', ')'), ('{', '}'), ('[', ']'), ('<', '>')] {
        v.push(pair(o, c, false));
        v.push(pair(o, c, true));
    }
    for q in ['"', '\'', '`'] {
        v.push(quote(q, false));
        v.push(quote(q, true));
    }
    v
}

#[test]
fn hostile_counts_terminate() {
    let b = "Hi. Bye.\n\n(a (b)) \"q\" w";
    for m in objects() {
        for cur in [0, 4, 11, b.len()] {
            let _ = op_span(b.as_bytes(), cur, m, u32::MAX);
            let _ = visual(b.as_bytes(), 0, cur, m, u32::MAX);
        }
    }
}

proptest::proptest! {
    #![proptest_config(crate::test_cases(256))]

    /// Every object, from every cursor, with any count, in operator-pending and Visual mode, yields
    /// in-bounds ranges on char boundaries (the buffer mixes blanks, line breaks, sentence and bracket
    /// punctuation, escapes and multibyte text) — and never spins.
    #[test]
    fn object_ranges_stay_in_bounds_on_char_boundaries(
        text in "[a .!?\"'`()\\[\\]{}<>\\\\\t\n한]{0,24}",
        count in 1u32..4,
    ) {
        let b = text.as_bytes();
        let ok = |p: usize| p <= b.len() && motion::is_boundary(b, p);
        for m in objects() {
            for cur in (0..=b.len()).filter(|&p| ok(p)) {
                let (s, e, _) = op_span(b, cur, m, count);
                proptest::prop_assert!(s <= e && ok(s) && ok(e), "{m:?} at {cur}: {s}..{e}");
                let (s, e) = motion::char_span(b, cur, m, count);
                proptest::prop_assert!(s <= e && ok(s) && ok(e), "{m:?} at {cur}: {s}..{e}");
                for anchor in [cur, 0, b.len()] {
                    if let Some((a, c)) = visual(b, anchor, cur, m, count) {
                        proptest::prop_assert!(ok(a) && ok(c), "{m:?} visual {anchor}..{cur}: {a}..{c}");
                    }
                }
            }
        }
    }
}

#[test]
fn indented_closer_keeps_its_line() {
    let i = pair('{', '}', false);
    // #703: a closer preceded only by indent leaves that indent (and its line) alone.
    let b = "    if x {\n        foo\n    }";
    assert_eq!(take(b, 12, i, 1), ("        foo\n".into(), true));
    assert_eq!(take("{\n\tfoo\n\t}", 2, i, 1), ("\tfoo\n".into(), true));
    assert_eq!(
        take("{ foo\n  bar\n  }", 7, i, 1),
        (" foo\n  bar".into(), false)
    );
    assert_eq!(take("{  \nfoo\n}", 4, i, 1), ("  \nfoo".into(), false));
    assert_eq!(take("{\n  foo }", 2, i, 1), ("  foo ".into(), false));
    assert_eq!(
        take("(\n)", 0, pair('(', ')', false), 1),
        ("".into(), false)
    );
    assert_eq!(
        op_span(b"(\n)", 0, pair('(', ')', false), 1).0,
        2,
        "empty inner sits after the break"
    );
    // Visual `i{` is charwise and takes the last inner line break.
    assert_eq!(sel(b, 12, 12, i, 1).as_deref(), Some("        foo\n"));
}
