use super::*;
use proptest::prelude::*;

fn enc(name: &str) -> FileEncoding {
    FileEncoding::from_name(name).unwrap()
}

fn opts(fencs: &str) -> ReadOpts<'_> {
    ReadOpts {
        ffs: "unix,dos",
        ff: Eol::Lf,
        fencs,
        binary: false,
        enc: None,
        bad: Bad::Keep,
    }
}

fn read_as(raw: &[u8], o: &ReadOpts<'_>) -> Read {
    read(raw, o, |f| f)
}

/// RFC-0025 §3 with the default list (evidence 7–12, 14, 42): a BOM names its encoding, valid UTF-8 is
/// `utf-8`, and anything else reads as UTF-8 with its bytes kept and `'fenc'` empty.
#[test]
fn the_default_list_reads_boms_and_utf8() {
    for (raw, name) in [
        (&b"abc\n"[..], "utf-8"),
        (b"", "utf-8"),
        ("café\n".as_bytes(), "utf-8"),
        (b"\xEF\xBB\xBFa\n", "utf-8"),
        (b"\xFF\xFEa\x00\n\x00", "utf-16le"),
        (b"\xFE\xFF\x00a\x00\n", "utf-16"),
        (b"\xFF\xFE\x00\x00a\x00\x00\x00", "ucs-4le"),
        (b"caf\xe9\n", ""),
        (b"\x81\x20\n", ""),
    ] {
        assert_eq!(detect(raw, DEFAULT_FENCS).name(), name, "{raw:?}");
    }
}

/// A listed encoding takes a file it reads exactly; one that does not come back falls through (evidence 6,
/// 38, and #1673's samples), and an unknown name is skipped.
#[test]
fn a_listed_encoding_takes_what_it_reads_exactly() {
    let euc_kr = b"\xc7\xd1\xb1\xb9\xbe\xee\n";
    assert_eq!(detect(euc_kr, "ucs-bom,utf-8,cp949").name(), "cp949");
    assert_eq!(
        detect(b"caf\xe9\n", "ucs-bom,utf-8,latin1").name(),
        "latin1"
    );
    assert_eq!(detect(b"caf\xe9\n", "bogus,LATIN1").name(), "latin1");
    assert_eq!(detect(b"a\x87\x90b\n", "cp932").name(), "");
    assert_eq!(detect(b"a\x87\x90b\n", "cp932,latin1").name(), "latin1");
    assert_eq!(detect(b"abc\n", "default").name(), "utf-8");
    assert_eq!(detect(b"abc\n", "").name(), "");
    assert_eq!(unknown("ucs-bom,UTF8,bogus,,latin1,x"), ["bogus", "x"]);
}

/// The read messages, as nvim v0.12.6's (probed for #1673): `[converted]`, `[ILLEGAL BYTE in line N]` for
/// UTF-8, `[converted][CONVERSION ERROR in line N]` for another encoding, the line counted in the text.
#[test]
fn the_read_note_names_the_first_bad_line() {
    let r = read_as(b"ok\nfine\nbad \xe9\nbad \xff\n", &opts(DEFAULT_FENCS));
    assert_eq!(r.note.tag(), "[ILLEGAL BYTE in line 3]");
    assert_eq!(r.text, b"ok\nfine\nbad \xe9\nbad \xff\n");
    let latin1 = ReadOpts {
        enc: Some(enc("latin1")),
        ..opts(DEFAULT_FENCS)
    };
    assert_eq!(read_as(b"caf\xe9\n", &latin1).note.tag(), "[converted]");
    assert_eq!(read_as(b"caf\xe9\n", &latin1).text, "café\n".as_bytes());
    let sjis = ReadOpts {
        enc: Some(enc("sjis")),
        ..opts(DEFAULT_FENCS)
    };
    let r = read_as(b"ok\nok \x81\x20 x\n", &sjis);
    assert_eq!(r.note.tag(), "[converted][CONVERSION ERROR in line 2]");
    assert_eq!(r.text, b"ok\nok \x81\x20 x\n");
    assert_eq!(r.fmt.encoding.name(), "sjis");
    // UTF-16: the line is counted after decoding; an odd last byte is kept.
    let utf16 = ReadOpts {
        enc: Some(enc("utf-16le")),
        ..opts(DEFAULT_FENCS)
    };
    let r = read_as(b"a\x00\n\x00b\x00\xFF", &utf16);
    assert_eq!(r.note.tag(), "[converted][CONVERSION ERROR in line 2]");
    assert_eq!(r.text, b"a\nb\xFF\n");
    // A lone surrogate's kept `00` would write as `00 00`: the read is not converted (F-008).
    let r = read_as(b"a\x00\x00\xD8", &utf16);
    assert_eq!(
        (r.note.tag(), r.fmt.encoding.name()),
        ("[NOT converted]".into(), "")
    );
    // The default list does not take a UTF-16 file with a bad sequence: it reads as UTF-8.
    let raw = b"\xFF\xFEa\x00\n\x00\x00\xD8\n\x00";
    assert_eq!(
        read_as(raw, &opts(DEFAULT_FENCS)).note.tag(),
        "[ILLEGAL BYTE in line 1]"
    );
    assert_eq!(
        read_as(b"plain\n", &opts(DEFAULT_FENCS)).note,
        ReadNote::Plain
    );
}

/// #1673's decision: a forced read of a multi-byte file that does not come back keeps the bytes of the
/// sequence (a conversion error), so a write without `++enc` gives the file back. nvim's cp932 reads `≒`
/// and writes `81 E0`.
#[test]
fn a_forced_read_keeps_what_does_not_come_back() {
    for (name, raw) in [
        ("cp932", &b"a\x87\x90b\n"[..]),
        ("sjis", b"a\x87\x90b\n"),
        ("big5", b"a\x87\x40b\n"),
        ("cp950", b"a\x87\x40b\n"),
        ("gb18030", b"a\xa3\xa0b\n"),
        ("cp936", b"a\xa3\xa0b\n"),
        ("euc-jp", b"a\xad\xf0b\n"),
    ] {
        let o = ReadOpts {
            enc: Some(enc(name)),
            ..opts(DEFAULT_FENCS)
        };
        let r = read_as(raw, &o);
        assert_eq!(r.text, raw, "{name}");
        assert_eq!(
            r.note.tag(),
            "[converted][CONVERSION ERROR in line 1]",
            "{name}"
        );
        assert_eq!(r.fmt.encoding.name(), name, "{name}");
        assert_eq!(r.fmt.to_disk(&r.text).unwrap(), raw, "{name}");
    }
}

/// ISO-2022-JP cannot keep one sequence: a forced read that does not come back is not converted.
#[test]
fn a_stateful_forced_read_is_not_converted() {
    let o = ReadOpts {
        enc: Some(enc("iso-2022-jp")),
        ..opts(DEFAULT_FENCS)
    };
    let raw = b"\x1b(Jab\x1b(B\n";
    let r = read_as(raw, &o);
    assert_eq!(r.note.tag(), "[NOT converted]");
    assert_eq!(r.fmt.encoding.name(), "");
    assert_eq!(r.text, raw);
    let good = b"\x1b$B$\"\x1b(B\n";
    assert_eq!(read_as(good, &o).note.tag(), "[converted]");
    assert_eq!(read_as(good, &o).text, "あ\n".as_bytes());
}

/// `++bad=drop` / `++bad=X` change the buffer's text (nvim evidence 16); the note still names the line.
#[test]
fn bad_applies_to_the_buffer_text() {
    let drop = ReadOpts {
        bad: Bad::Drop,
        ..opts(DEFAULT_FENCS)
    };
    let r = read_as(b"a\xe9b\n", &drop);
    assert_eq!(
        (r.text, r.note.tag()),
        (b"ab\n".to_vec(), "[ILLEGAL BYTE in line 1]".into())
    );
    let x = ReadOpts {
        bad: Bad::Char(b'X'),
        ..opts(DEFAULT_FENCS)
    };
    let r = read_as(b"a\xe9\xe9b\n", &x);
    assert_eq!((r.text, r.bad_changed), (b"aXXb\n".to_vec(), true));
    // Nothing to change: not reported.
    assert!(!read_as(b"ab\n", &x).bad_changed);
    // A file that was not converted keeps its bytes (nvim).
    let iso = ReadOpts {
        enc: Some(enc("iso-2022-jp")),
        bad: Bad::Drop,
        ..opts(DEFAULT_FENCS)
    };
    let raw = b"\x1b(Ja\xffb\x1b(B\n";
    let r = read_as(raw, &iso);
    assert_eq!((r.text, r.bad_changed), (raw.to_vec(), false));
}

/// `'binary'` and `++bin` convert nothing and say nothing.
#[test]
fn binary_is_not_converted() {
    // `++bad` does not apply under `'binary'` (nvim keeps the bytes).
    let o = ReadOpts {
        binary: true,
        bad: Bad::Drop,
        ..opts(DEFAULT_FENCS)
    };
    let raw = b"\xFF\xFEa\x00";
    let r = read_as(raw, &o);
    assert_eq!((r.note, r.fmt.encoding.name()), (ReadNote::Plain, ""));
    assert_eq!(r.text, b"\xFF\xFEa\x00\n");
}

#[test]
fn e513_names_the_line() {
    let u = enc("latin1").encode("a\nह".as_bytes()).unwrap_err();
    assert_eq!(
        e513(u),
        "E513: Write error, conversion failed in line 2 (make 'fenc' empty to override)"
    );
}

proptest! {
    #![proptest_config(crate::test_cases(512))]

    /// F-008 byte-preserve with the encodings (RFC-0025 Reference Invariants): whatever `'fileencodings'`
    /// lists, an unmodified buffer writes back the exact bytes it was read from, and so does a forced read
    /// with `++bad=keep`.
    #[test]
    fn an_unmodified_buffer_writes_back_its_bytes_in_any_encoding(
        raw in proptest::collection::vec(
            prop_oneof![
                Just(b'a'), Just(b'\n'), Just(b'\r'), Just(0u8), Just(0x80u8), Just(0x81), Just(0x87),
                Just(0x90), Just(0xA3), Just(0xA0), Just(0xAD), Just(0xE9), Just(0xF0), Just(0xFE),
                Just(0xFF), Just(0xEF), Just(0xBB), Just(0xBF), Just(0x1B), Just(b'('), Just(b'$'),
                Just(b'@'), any::<u8>(),
            ],
            0..48,
        ),
        list in prop::sample::select(vec![
            "ucs-bom,utf-8", "ucs-bom,utf-8,latin1", "ucs-bom,utf-8,cp949", "cp932,utf-8", "big5",
            "gb18030", "euc-jp", "utf-16le", "ucs-2", "ucs-4", "iso-2022-jp", "cp1252",
        ]),
        forced in prop::option::of(prop::sample::select(vec![
            "latin1", "cp932", "big5", "gb18030", "euc-jp", "utf-16le", "ucs-2", "ucs-4le",
            "iso-2022-jp", "utf-8", "cp949", "cp936",
        ])),
    ) {
        let o = ReadOpts { enc: forced.map(enc), ..opts(list) };
        let r = read_as(&raw, &o);
        prop_assert_eq!(r.fmt.to_disk(&r.text).unwrap(), raw);
    }
}
