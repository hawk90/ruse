use super::*;

#[test]
fn linewise_normalizes_trailing_newline() {
    // A last-line yank with no trailing newline is still stored as a whole line.
    let r = Register::linewise(b"fn main() {}".to_vec());
    assert!(r.is_linewise());
    assert_eq!(r.text(), b"fn main() {}\n");
}

#[test]
fn linewise_keeps_existing_newline() {
    let r = Register::linewise(b"let x = 1;\n".to_vec());
    assert_eq!(r.text(), b"let x = 1;\n", "does not double the newline");
}

#[test]
fn charwise_is_verbatim() {
    let r = Register::charwise(b"value".to_vec());
    assert!(!r.is_linewise());
    assert_eq!(r.text(), b"value");
}

#[test]
fn default_is_empty() {
    assert!(Register::default().is_empty());
}

#[test]
fn store_named_write_mirrors_unnamed() {
    // A write into `"a` fills the named slot AND the unnamed slot (Vim's last-write mirror).
    let mut s = RegisterStore::new();
    s.write(Some('a'), Register::charwise(b"foo".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"foo");
    assert_eq!(s.unnamed().text(), b"foo");
    // A plain (unregistered) write touches unnamed only, leaving `"a` intact.
    s.write(None, Register::charwise(b"bar".to_vec()));
    assert_eq!(s.unnamed().text(), b"bar");
    assert_eq!(
        s.get(Some('a')).text(),
        b"foo",
        "named slot survives a plain write"
    );
}

#[test]
fn store_uppercase_appends_charwise() {
    // `"Ayiw` twice concatenates directly (matches the nvim oracle: "foo"+"bar" -> "foobar").
    let mut s = RegisterStore::new();
    s.write(Some('A'), Register::charwise(b"foo".to_vec()));
    s.write(Some('A'), Register::charwise(b"bar".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"foobar");
    assert!(!s.get(Some('a')).is_linewise());
    assert_eq!(
        s.unnamed().text(),
        b"foobar",
        "unnamed mirrors the full appended content"
    );
}

#[test]
fn store_uppercase_appends_linewise() {
    // `"Ayy` twice accumulates whole lines (oracle: "alpha\n"+"beta\n").
    let mut s = RegisterStore::new();
    s.write(Some('A'), Register::linewise(b"alpha".to_vec()));
    s.write(Some('A'), Register::linewise(b"beta".to_vec()));
    assert!(s.get(Some('a')).is_linewise());
    assert_eq!(s.get(Some('a')).text(), b"alpha\nbeta\n");
}

#[test]
fn yank0_holds_last_unregistered_yank_and_survives_a_delete() {
    let mut s = RegisterStore::new();
    // An unregistered yank seeds "0 and mirrors unnamed.
    s.yank(None, Register::charwise(b"foo".to_vec()));
    assert_eq!(s.yank0().text(), b"foo");
    assert_eq!(s.get(Some('0')).text(), b"foo");
    assert_eq!(s.unnamed().text(), b"foo");
    // A later delete overwrites unnamed but NOT "0 (Vim quote0: "0 survives deletes).
    s.write(None, Register::charwise(b"bar".to_vec()));
    assert_eq!(s.unnamed().text(), b"bar");
    assert_eq!(s.yank0().text(), b"foo", "\"0 is untouched by a delete");
}

#[test]
fn yank_into_a_named_register_leaves_yank0_empty() {
    let mut s = RegisterStore::new();
    // `"ayiw`: a yank naming another register must NOT set "0 (:help quote0).
    s.yank(Some('a'), Register::charwise(b"foo".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"foo");
    assert!(s.yank0().is_empty(), "a named yank does not touch \"0");
}

#[test]
fn store_read_case_insensitive_and_fallback() {
    let mut s = RegisterStore::new();
    s.write(Some('a'), Register::charwise(b"z".to_vec()));
    assert_eq!(
        s.get(Some('A')).text(),
        b"z",
        "uppercase reads the same slot"
    );
    assert!(s.get(Some('q')).is_empty(), "an untouched slot is empty");
}

#[test]
fn set_macro_appends_uppercase_and_never_mirrors_unnamed() {
    let mut s = RegisterStore::new();
    // Lowercase overwrites, and (unlike write) does NOT touch the unnamed slot (D-055).
    s.set_macro(Some('a'), Register::charwise(b"iZ".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"iZ");
    assert!(
        s.unnamed().is_empty(),
        "recording a macro must not clobber the paste register"
    );
    // Uppercase appends onto the same slot (`qA`), still without mirroring.
    s.set_macro(Some('A'), Register::charwise(b"jj".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"iZjj", "uppercase name appends");
    assert!(s.unnamed().is_empty(), "still no unnamed mirror");
}

#[test]
fn numbered_ring_shifts_on_whole_line_deletes() {
    let mut s = RegisterStore::new();
    // Three linewise deletes: each shifts the ring so "1 is the newest, "3 the oldest.
    s.delete(None, Register::linewise(b"one".to_vec()));
    s.delete(None, Register::linewise(b"two".to_vec()));
    s.delete(None, Register::linewise(b"three".to_vec()));
    assert_eq!(
        s.get(Some('1')).text(),
        b"three\n",
        "\"1 is the newest delete"
    );
    assert_eq!(s.get(Some('2')).text(), b"two\n");
    assert_eq!(s.get(Some('3')).text(), b"one\n", "\"3 is the oldest");
    assert_eq!(
        s.unnamed().text(),
        b"three\n",
        "unnamed mirrors the last delete"
    );
}

#[test]
fn numbered_ring_drops_the_ninth_and_wraps_cleanly() {
    let mut s = RegisterStore::new();
    // Push 10 linewise deletes numbered 0..=9; the ring holds the last 9 (9 down to 1 in "1.."9).
    for i in 0..10 {
        s.delete(None, Register::linewise(vec![b'0' + i]));
    }
    assert_eq!(s.get(Some('1')).text(), b"9\n", "\"1 = most recent");
    assert_eq!(
        s.get(Some('9')).text(),
        b"1\n",
        "\"9 = 9th most recent (0 fell off)"
    );
    assert!(s.numbered(1).is_some() && s.numbered(9).is_some());
    assert!(s.numbered(0).is_none() && s.numbered(10).is_none());
}

#[test]
fn small_delete_takes_sub_line_deletes_and_spares_the_ring() {
    let mut s = RegisterStore::new();
    s.delete(None, Register::linewise(b"line".to_vec())); // seeds "1
    s.delete(None, Register::charwise(b"word".to_vec())); // sub-line → "-, not the ring
    assert_eq!(s.small_delete().text(), b"word");
    assert_eq!(s.get(Some('-')).text(), b"word");
    assert_eq!(
        s.get(Some('1')).text(),
        b"line\n",
        "the ring is untouched by a small delete"
    );
    assert_eq!(
        s.unnamed().text(),
        b"word",
        "unnamed still mirrors the last delete"
    );
}

#[test]
fn multiline_charwise_delete_uses_the_ring_not_small_delete() {
    let mut s = RegisterStore::new();
    // A charwise span that crosses a newline (e.g. `d}`) is a whole-line-or-more delete → the ring.
    s.delete(None, Register::charwise(b"a\nb".to_vec()));
    assert_eq!(s.get(Some('1')).text(), b"a\nb");
    assert!(
        s.small_delete().is_empty(),
        "a multi-line delete does not go to \"-"
    );
}

#[test]
fn blackhole_discards_and_reads_empty() {
    let mut s = RegisterStore::new();
    s.yank(None, Register::charwise(b"keep".to_vec())); // seed unnamed + "0
                                                        // A delete/yank into "_ is swallowed: unnamed, "0, the ring, and "- are all untouched.
    s.delete(Some('_'), Register::linewise(b"gone".to_vec()));
    s.yank(Some('_'), Register::charwise(b"also gone".to_vec()));
    assert_eq!(s.unnamed().text(), b"keep", "\"_ never touches unnamed");
    assert_eq!(s.get(Some('0')).text(), b"keep", "\"_ never touches \"0");
    assert!(s.get(Some('1')).is_empty(), "\"_ never shifts the ring");
    assert!(s.small_delete().is_empty());
    assert!(
        s.get(Some('_')).is_empty(),
        "the blackhole always reads empty"
    );
}

#[test]
fn clipboard_register_routes_plus_and_star_to_one_slot() {
    // `"+`/`"*` share ONE slot (v0), and — like any named write — also mirror the unnamed register.
    let mut s = RegisterStore::new();
    s.yank(Some('+'), Register::charwise(b"clip".to_vec()));
    assert_eq!(s.get(Some('+')).text(), b"clip");
    assert_eq!(
        s.get(Some('*')).text(),
        b"clip",
        "* reads the same slot as +"
    );
    assert_eq!(
        s.unnamed().text(),
        b"clip",
        "a clipboard yank mirrors unnamed"
    );
    assert!(s.yank0().is_empty(), "a yank naming + does not touch \"0");
}

#[test]
fn clipboard_delete_feeds_the_numbered_ring() {
    // `"+dd` fills the clipboard slot and, being a whole line, `"1` too (nvim v0.12.6, #749); a
    // charwise `"+dw` is named, so it spares `"-`.
    let mut s = RegisterStore::new();
    s.delete(Some('+'), Register::linewise(b"gone".to_vec()));
    assert_eq!(s.get(Some('+')).text(), b"gone\n");
    assert_eq!(s.get(Some('1')).text(), b"gone\n");
    s.delete(Some('+'), Register::charwise(b"w".to_vec()));
    assert!(s.small_delete().is_empty());
    assert_eq!(s.get(Some('1')).text(), b"gone\n");
}

#[test]
fn explicit_ring_names_are_written_and_unknown_names_read_empty() {
    // `"0yy`, `"1dw`, `"-dw` write those slots (#749); `"#yy` writes `"0` as nvim does.
    let mut s = RegisterStore::new();
    s.yank(Some('0'), Register::charwise(b"z".to_vec()));
    assert_eq!(s.yank0().text(), b"z");
    s.delete(Some('1'), Register::charwise(b"one".to_vec()));
    assert_eq!(s.get(Some('1')).text(), b"one");
    s.delete(Some('-'), Register::charwise(b"dash".to_vec()));
    assert_eq!(s.small_delete().text(), b"dash");
    assert_eq!(s.unnamed().text(), b"dash");
    s.yank(Some('#'), Register::charwise(b"h".to_vec()));
    assert_eq!(s.yank0().text(), b"h");
    // The ring-one motions shift "1 even within a line, and an unnamed one fills "- too.
    s.delete_ring(None, Register::charwise(b"(x)".to_vec()), true);
    assert_eq!(s.get(Some('1')).text(), b"(x)");
    assert_eq!(s.get(Some('2')).text(), b"one");
    assert_eq!(s.small_delete().text(), b"(x)");
    // `"~`, `"!` and `"#` with no alternate file read as empty, never as the unnamed register (#1022).
    for c in ['~', '!', '?', '#'] {
        assert!(s.get(Some(c)).is_empty() && !s.get(Some(c)).is_set(), "{c}");
    }
    s.set_alternate(Some("other.txt".into()));
    assert_eq!(s.get(Some('#')).text(), b"other.txt");
    // A write naming a read-only or unknown register touches nothing.
    let before = s.unnamed().clone();
    for c in ['/', ':', '.', '%', '=', '~', '!'] {
        assert!(!RegisterStore::is_writable(Some(c)), "{c}");
        s.delete(Some(c), Register::linewise(b"no".to_vec()));
    }
    assert_eq!(s.unnamed(), &before);
    assert_eq!(s.get(Some('1')).text(), b"(x)");
}

#[test]
fn named_delete_then_shift_points_unnamed_at_reg1_unless_appending() {
    // `"addqaq` still puts the deleted line: the unnamed register names "1, not "a (nvim).
    let mut s = RegisterStore::new();
    s.delete(Some('a'), Register::linewise(b"a".to_vec()));
    s.set_macro(Some('a'), Register::charwise(Vec::new()));
    assert_eq!(s.unnamed().text(), b"a\n");
    // `"ayy` then `"Add`: the unnamed register holds the whole appended "a.
    let mut s = RegisterStore::new();
    s.yank(Some('a'), Register::linewise(b"a".to_vec()));
    s.delete(Some('A'), Register::linewise(b"b".to_vec()));
    assert_eq!(s.unnamed().text(), b"a\nb\n");
    assert_eq!(s.get(Some('1')).text(), b"b\n");
}

#[test]
fn expr_result_ending_in_newline_is_linewise() {
    let mut s = RegisterStore::new();
    s.set_expr(b"x\n".to_vec());
    assert!(s.expr().is_linewise());
    s.set_expr(b"x".to_vec());
    assert!(!s.expr().is_linewise());
}

#[test]
fn clipboard_external_sync_infers_kind_but_preserves_in_session() {
    let mut s = RegisterStore::new();
    // An in-session linewise yank tags the slot linewise.
    s.yank(Some('+'), Register::linewise(b"line".to_vec()));
    assert!(s.get(Some('+')).is_linewise());
    // Re-pulling the byte-identical OS content preserves that linewise flag (Vim in-session geometry).
    s.set_clipboard_from_external(b"line\n".to_vec());
    assert!(
        s.get(Some('+')).is_linewise(),
        "unchanged bytes keep the kind"
    );
    // A DIFFERENT external value with no trailing newline reads back charwise.
    s.set_clipboard_from_external(b"external".to_vec());
    assert!(!s.get(Some('+')).is_linewise());
    assert_eq!(s.get(Some('+')).text(), b"external");
    // A trailing newline from outside reads back linewise.
    s.set_clipboard_from_external(b"whole\n".to_vec());
    assert!(s.get(Some('+')).is_linewise());
}

#[test]
fn special_registers_resolve_from_set_special() {
    // `"/ ": ". "%` read the frontend-synced values, always charwise (`:help quote_/`).
    let mut s = RegisterStore::new();
    s.set_special(
        Some("pat".into()),
        Some("wq".into()),
        Some("typed".into()),
        Some("src/main.rs".into()),
    );
    assert_eq!(s.get(Some('/')).text(), b"pat");
    assert_eq!(s.get(Some(':')).text(), b"wq");
    assert_eq!(s.get(Some('.')).text(), b"typed");
    assert_eq!(s.get(Some('%')).text(), b"src/main.rs");
    for c in ['/', ':', '.', '%'] {
        assert!(!s.get(Some(c)).is_linewise(), "special regs are charwise");
    }
}

#[test]
fn special_registers_default_empty_and_none_clears() {
    let mut s = RegisterStore::new();
    // Untouched: every special slot is empty (an unnamed buffer / no search yet).
    for c in ['/', ':', '.', '%'] {
        assert!(s.get(Some(c)).is_empty());
    }
    // A `None` field clears its slot (e.g. focusing an unnamed buffer empties `"%`).
    s.set_special(Some("x".into()), None, None, None);
    assert_eq!(s.get(Some('/')).text(), b"x");
    assert!(s.get(Some('%')).is_empty(), "None clears `\"%`");
}

#[test]
fn special_registers_are_read_only_from_the_edit_path() {
    let mut s = RegisterStore::new();
    s.set_special(Some("pat".into()), None, None, None);
    s.yank(None, Register::charwise(b"keep".to_vec())); // seed unnamed + "0
                                                        // A yank/delete NAMING a special register is swallowed: the slot, unnamed, "0 and the
                                                        // rings are all untouched (`"/ ": ". "%` are read-only, `:help quote_/`).
    s.yank(Some('/'), Register::charwise(b"clobber".to_vec()));
    s.delete(Some('%'), Register::linewise(b"line".to_vec()));
    assert_eq!(
        s.get(Some('/')).text(),
        b"pat",
        "\"/ unchanged by a yank into it"
    );
    assert!(
        s.get(Some('%')).is_empty(),
        "\"% unchanged by a delete into it"
    );
    assert_eq!(
        s.unnamed().text(),
        b"keep",
        "a special-reg write never touches unnamed"
    );
    assert_eq!(s.get(Some('0')).text(), b"keep", "nor \"0");
    assert!(s.get(Some('1')).is_empty(), "nor the numbered ring");
    assert!(s.small_delete().is_empty(), "nor the small-delete register");
    for name in ['/', ':', '.', '%'] {
        assert!(
            !RegisterStore::is_writable(Some(name)),
            "\"{name} is read-only"
        );
    }
    assert!(RegisterStore::is_writable(Some('a')));
}

#[test]
fn named_delete_shifts_the_ring_but_spares_small_delete() {
    let mut s = RegisterStore::new();
    // `"add` also lands in "1 (nvim `op_delete`, #1091); a named small delete never fills "-.
    s.delete(None, Register::linewise(b"old".to_vec()));
    s.delete(Some('a'), Register::linewise(b"kept".to_vec()));
    assert_eq!(s.get(Some('a')).text(), b"kept\n");
    assert_eq!(s.get(Some('1')).text(), b"kept\n");
    assert_eq!(s.get(Some('2')).text(), b"old\n");
    s.delete(Some('b'), Register::charwise(b"w".to_vec()));
    assert!(s.small_delete().is_empty());
    assert_eq!(
        s.get(Some('1')).text(),
        b"kept\n",
        "a small named delete spares the ring"
    );
}

#[test]
fn an_empty_recording_empties_the_register_the_unnamed_one_names() {
    let mut s = RegisterStore::new();
    // `"ayy` then `qaq`: the unnamed register still names `a`, now empty but set (#1091).
    s.yank(Some('a'), Register::linewise(b"abc".to_vec()));
    s.set_macro(Some('a'), Register::charwise(Vec::new()));
    assert!(s.get(Some('a')).is_empty() && s.get(Some('a')).is_set());
    assert!(s.unnamed().is_empty() && s.unnamed().is_set());
    // After an unnamed yank the unnamed register no longer follows `a`.
    s.yank(None, Register::charwise(b"x".to_vec()));
    s.set_macro(Some('a'), Register::charwise(b"q".to_vec()));
    assert_eq!(s.unnamed().text(), b"x");
    assert!(!Register::default().is_set());
}
