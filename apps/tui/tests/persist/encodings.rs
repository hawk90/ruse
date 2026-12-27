//! File encodings, the Vim surface (RFC-0025 slice 2, #1673): `'fileencoding'`, `'fileencodings'`, `++enc`,
//! `++bad`, `:w ++enc`, E513, E474, E21, the read and write messages and the `[{fenc}]` status flag. The
//! expectations are nvim v0.12.6's (`nvim --clean --headless`, `:set shm=`, the written bytes read back),
//! probed for #1673, except where RFC-0025 records a divergence (named at each test).

use crate::support::hygiene;
use hygiene::TestFile;
use std::path::Path;

use ruse_tui::headless::{Headless, Profile};

/// `name` holding `bytes`, alone in a fresh scratch directory that goes with it.
fn scratch(name: &str, bytes: &[u8]) -> TestFile {
    TestFile::new("fenc", name, bytes)
}

/// A session visiting `f`, with `'shortmess'` `-=F` so `:e` gives its file message (nvim's default `F`
/// gives none; the tags were probed with `:set shm=`).
fn vim(f: &Path) -> Headless {
    let mut h = Headless::visiting(Profile::Vim, f);
    h.keys(":set shm-=F<CR>");
    h
}

fn read(f: &Path) -> Vec<u8> {
    std::fs::read(f).unwrap()
}

fn fenc(h: &mut Headless) -> String {
    h.keys(":set fenc?<CR>").status().to_string()
}

/// The default `'fileencodings'` (`ucs-bom,utf-8`): UTF-8 is `utf-8`, a BOM names its encoding, and a file
/// that is neither reads as UTF-8 with its bytes kept and `'fenc'` empty (RFC-0025 §3; nvim's default would
/// read it as Latin-1, a recorded divergence).
#[test]
fn the_default_list_detects_utf8_and_boms() {
    let utf8 = scratch("u.txt", "café\n".as_bytes());
    let mut h = vim(&utf8);
    assert_eq!(fenc(&mut h), "  fileencoding=utf-8");
    assert_eq!(h.status_flags(), "");
    assert_eq!(
        vim(&utf8).keys(":set fencs?<CR>").status(),
        "  fileencodings=ucs-bom,utf-8"
    );
    // UTF-16LE with its BOM opens as text and writes back byte for byte (RFC-0025 evidence 8).
    let raw = b"\xFF\xFEh\x00i\x00\n\x00";
    let f = scratch("w.txt", raw);
    let mut h = vim(&f);
    assert_eq!(h.text(), "hi\n");
    assert_eq!(fenc(&mut h), "  fileencoding=utf-16le");
    assert_eq!(h.keys(":set bomb?<CR>").status(), "  bomb");
    assert_eq!(h.status_flags(), "[utf-16le]");
    h.keys(":w!<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 1L, 3B written", f.display())
    );
    assert_eq!(read(&f), raw);
    // Latin-1 bytes: every entry fails, so the bytes are kept and `'fenc'` is empty.
    let latin1 = scratch("l.txt", b"caf\xe9\n");
    let mut h = vim(&latin1);
    assert_eq!(h.bytes(), b"caf\xe9\n");
    assert_eq!(fenc(&mut h), "  fileencoding=");
    assert_eq!(h.status_flags(), "");
}

/// `:e ++enc=` forces one read (`[converted]`), `'fenc'` follows it, the status line flags it, and the next
/// `:e` detects again (RFC-0025 evidence 30).
#[test]
fn enc_forces_one_read() {
    let f = scratch("l.txt", b"caf\xe9\nna\xefve\n");
    let mut h = vim(&f);
    h.keys(":e! ++enc=latin1<CR>");
    assert_eq!(h.text(), "café\nnaïve\n");
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 2L, 13B", f.display())
    );
    assert_eq!(fenc(&mut h), "  fileencoding=latin1");
    assert_eq!(h.status_flags(), "[latin1]");
    // An unmodified Latin-1 buffer writes Latin-1 back (`[converted]`, as nvim's write message).
    h.keys(":w!<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 2L, 13B written", f.display())
    );
    assert_eq!(read(&f), b"caf\xe9\nna\xefve\n");
    h.keys(":e!<CR>");
    assert_eq!(h.bytes(), b"caf\xe9\nna\xefve\n");
    assert_eq!(fenc(&mut h), "  fileencoding=");
    // Another file, opened with `:e ++enc`.
    let g = scratch("g.txt", b"\xe9\n");
    h.keys(&format!(":e ++enc=latin1 {}<CR>", g.display()));
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 1L, 3B", g.display())
    );
    assert_eq!(h.text(), "é\n");
    // An unknown name is E474 and nothing is read (nvim reads `[NOT converted]`; RFC-0025 §2.2).
    h.keys(":e! ++enc=bogus<CR>");
    assert_eq!(h.status(), "E474: Invalid argument: fenc=bogus");
    assert_eq!(h.text(), "é\n");
}

/// The encoding tags sit where nvim v0.12.6 puts them (`:set shm=`, a read-only Latin-1 DOS file without a
/// final newline gives `"a.txt" [readonly][noeol][converted][dos] 2 lines, 8 bytes`): after `[readonly]`
/// and `[noeol]`, before the fileformat. `'shortmess'` `l` shortens the count, never the encoding tags.
#[test]
fn the_encoding_tags_sit_where_nvim_puts_them() {
    let f = scratch("a.txt", b"caf\xe9\r\nx");
    let mut h = vim(&f);
    h.keys(":set shm=<CR>:e! ++enc=latin1<CR>");
    assert_eq!(
        h.status(),
        format!(
            "\"{}\" [noeol][converted][dos] 2 lines, 8 bytes",
            f.display()
        )
    );
    h.keys(":set shm=lr<CR>:e! ++enc=latin1<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [noeol][converted][dos] 2L, 8B", f.display())
    );
    // Under the default `F` there is no message at all.
    h.keys(":set shm&<CR>:e! ++enc=latin1<CR>");
    assert_eq!(h.status(), "");
}

/// `'fileencodings'` lists the encodings a read tries; an unknown one is skipped with a notice (RFC-0025
/// §2.2; nvim keeps the value as given).
#[test]
fn fileencodings_lists_the_encodings_a_read_tries() {
    let f = scratch("k.txt", b"\xc7\xd1\xb1\xb9\xbe\xee\n");
    let mut h = vim(&f);
    assert_eq!(fenc(&mut h), "  fileencoding=");
    h.keys(":set fencs=ucs-bom,utf-8,cp949<CR>:e!<CR>");
    assert_eq!(h.text(), "한국어\n");
    assert_eq!(fenc(&mut h), "  fileencoding=cp949");
    assert_eq!(
        h.keys(":set fencs=ucs-bom,bogus,latin1<CR>").status(),
        "fileencodings: unknown encoding skipped: bogus"
    );
    assert_eq!(
        h.keys(":set fencs?<CR>").status(),
        "  fileencodings=ucs-bom,bogus,latin1"
    );
    h.keys(":e!<CR>");
    assert_eq!(fenc(&mut h), "  fileencoding=latin1");
}

/// The read messages (nvim's tags, probed): `[ILLEGAL BYTE in line N]` for UTF-8 and
/// `[converted][CONVERSION ERROR in line N]` for another encoding, the first such line; the byte is kept
/// unless `++bad` says otherwise (RFC-0025 §3.1; nvim's default `?` is a recorded divergence).
#[test]
fn the_read_message_names_the_first_bad_line() {
    let f = scratch("b.txt", b"ok\nfine\nbad \xe9\nbad \xff\n");
    let mut h = vim(&f);
    h.keys(":e!<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [ILLEGAL BYTE in line 3] 4L, 20B", f.display())
    );
    assert_eq!(h.bytes(), b"ok\nfine\nbad \xe9\nbad \xff\n");
    let s = scratch("s.txt", b"ok\nok \x81\x20 x\n");
    let mut h = vim(&s);
    h.keys(":e! ++enc=sjis<CR>");
    assert_eq!(
        h.status(),
        format!(
            "\"{}\" [converted][CONVERSION ERROR in line 2] 2L, 11B",
            s.display()
        )
    );
    assert_eq!(h.bytes(), b"ok\nok \x81\x20 x\n");
    h.keys(":w!<CR>");
    assert_eq!(read(&s), b"ok\nok \x81\x20 x\n");
    // `++bad=drop` and `++bad=X` (nvim evidence 16).
    let d = scratch("d.txt", b"a\xe9\xe9b\n");
    let mut h = vim(&d);
    h.keys(":e! ++enc=utf-8 ++bad=drop<CR>");
    assert_eq!(h.bytes(), b"ab\n");
    h.keys(":e! ++bad=X<CR>");
    assert_eq!(h.bytes(), b"aXXb\n");
    h.keys(":e! ++bad=keep<CR>");
    assert_eq!(h.bytes(), b"a\xe9\xe9b\n");
}

/// #1673's decision: a forced multi-byte read of a sequence that does not encode back to its bytes keeps the
/// bytes (a conversion error), so a `:w` without `++enc` gives the file back. nvim 0.12.6 cp932 reads `87 90`
/// as `≒` and silently writes `81 E0`; its sjis, cp950, cp936 and euc-jp report a conversion error and turn
/// the byte into `?`; its big5 and gb18030 read a private-use character that does come back. ruse keeps the
/// bytes in every case.
#[test]
fn a_forced_read_never_changes_the_bytes_a_write_gives_back() {
    for (name, raw) in [
        ("cp932", &b"a\x87\x90b\n"[..]),
        ("sjis", b"a\x87\x90b\n"),
        ("big5", b"a\x87\x40b\n"),
        ("cp950", b"a\x87\x40b\n"),
        ("gb18030", b"a\xa3\xa0b\n"),
        ("cp936", b"a\xa3\xa0b\n"),
        ("euc-jp", b"a\xad\xf0b\n"),
    ] {
        let f = scratch("m.txt", raw);
        let mut h = vim(&f);
        h.keys(&format!(":e! ++enc={name}<CR>"));
        assert_eq!(
            h.status(),
            format!(
                "\"{}\" [converted][CONVERSION ERROR in line 1] 1L, 5B",
                f.display()
            ),
            "{name}"
        );
        assert_eq!(h.bytes(), raw, "{name}");
        assert_eq!(fenc(&mut h), format!("  fileencoding={name}"), "{name}");
        h.keys(":w!<CR>");
        assert_eq!(read(&f), raw, "{name}");
    }
}

/// `:set fenc=` folds the name as nvim does, modifies the buffer, and writes in that encoding; an unknown
/// name is E474 (nvim takes any name; ruse has no iconv, RFC-0025 §2.2), and a `'nomodifiable'` buffer is E21
/// (nvim, probed: this settles RFC-0025's open question).
#[test]
fn setting_fileencoding_converts_the_file_on_write() {
    let f = scratch("u.txt", "café\n".as_bytes());
    let mut h = vim(&f);
    h.keys(":set fenc=LATIN1<CR>");
    assert_eq!(fenc(&mut h), "  fileencoding=latin1");
    assert_eq!(h.keys(":set mod?<CR>").status(), "  modified");
    h.keys(":w<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 1L, 6B written", f.display())
    );
    assert_eq!(read(&f), b"caf\xe9\n");
    h.keys(":set fenc=shift_jis<CR>");
    assert_eq!(fenc(&mut h), "  fileencoding=sjis");
    assert_eq!(
        h.keys(":set fenc=foo<CR>").status(),
        "E474: Invalid argument: fenc=foo"
    );
    assert_eq!(fenc(&mut h), "  fileencoding=sjis");
    h.keys(":set fenc=utf-8<CR>:setl noma<CR>");
    assert_eq!(
        h.keys(":set fenc=latin1<CR>").status(),
        "E21: Cannot make changes, 'modifiable' is off: fenc=latin1"
    );
    assert_eq!(fenc(&mut h), "  fileencoding=utf-8");
    // `:setglobal` is the encoding of new buffers, and does not touch this one.
    h.keys(":setglobal fenc=latin1<CR>");
    assert_eq!(fenc(&mut h), "  fileencoding=utf-8");
    assert_eq!(
        h.keys(":setglobal fenc?<CR>").status(),
        "  fileencoding=latin1"
    );
}

/// E513 for every encoding (RFC-0025 §4.1, a recorded divergence: nvim writes `\xBF` for latin1 and gives
/// E513 only for its iconv encodings): nothing is written, the buffer stays modified, and `:set fenc=` lets
/// the write go through.
#[test]
fn a_character_the_encoding_cannot_hold_fails_the_write() {
    for name in ["latin1", "sjis", "ucs-2"] {
        let f = scratch("e.txt", b"abc\nx\n");
        let mut h = vim(&f);
        h.keys(&format!(":set fenc={name}<CR>"));
        h.keys("jr🙂");
        h.keys(":w<CR>");
        assert_eq!(
            h.status(),
            "E513: Write error, conversion failed in line 2 (make 'fenc' empty to override)",
            "{name}"
        );
        assert_eq!(read(&f), b"abc\nx\n", "{name}");
        assert_eq!(h.keys(":set mod?<CR>").status(), "  modified", "{name}");
        h.keys(":w!<CR>");
        assert!(
            h.status().starts_with("E513"),
            "{name}: :w! does not override"
        );
        h.keys(":set fenc=<CR>:w<CR>");
        assert_eq!(read(&f), "abc\n🙂\n".as_bytes(), "{name}");
    }
}

/// `:w ++enc=` writes one file in that encoding and leaves `'fenc'` as it was, to another file or the
/// buffer's own (RFC-0025 evidence 26, 27; nvim's `"f" [converted][New][dos]` tag order, probed).
#[test]
fn write_enc_writes_one_file() {
    let f = scratch("u.txt", b"abc");
    let mut h = vim(&f);
    let out = f.with_file_name("out.txt");
    h.keys(&format!(
        ":set ff=dos nofixeol<CR>:w ++enc=utf-16le {}<CR>",
        out.display()
    ));
    assert_eq!(
        h.status(),
        format!(
            "\"{}\" [converted][New][noeol][dos] 1L, 3B written",
            out.display()
        )
    );
    assert_eq!(read(&out), b"a\x00b\x00c\x00");
    assert_eq!(fenc(&mut h), "  fileencoding=utf-8");
    let g = scratch("g.txt", "é\n".as_bytes());
    let mut h = vim(&g);
    h.keys(":w ++enc=latin1<CR>");
    assert_eq!(read(&g), b"\xe9\n");
    assert_eq!(fenc(&mut h), "  fileencoding=utf-8");
    assert_eq!(h.keys(":set mod?<CR>").status(), "nomodified");
    // An unknown name is refused before anything is written.
    assert_eq!(
        h.keys(":w ++enc=bogus x.txt<CR>").status(),
        "E474: Invalid argument: fenc=bogus"
    );
    // E513 on `:w ++enc`, too.
    h.keys(":w ++enc=latin1 ++bad=keep<CR>");
    h.keys("r한:w ++enc=latin1<CR>");
    assert_eq!(
        h.status(),
        "E513: Write error, conversion failed in line 1 (make 'fenc' empty to override)"
    );
}

/// #2843: every write message counts the text before the encoding conversion, in the file's line endings,
/// without a BOM or CTRL-Z (nvim v0.13.0, probed): `:w ++enc`, `'fenc'`, `'bomb'`, `:sav`, `:up`, `:w >>`.
#[test]
fn the_write_message_counts_the_text_before_conversion() {
    let f = scratch("u.txt", b"abc");
    let mut h = vim(&f);
    let out = f.with_file_name("out.txt");
    h.keys(&format!(
        ":set ff=dos<CR>:w ++enc=utf-16le {}<CR>",
        out.display()
    ));
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted][New][dos] 1L, 5B written", out.display())
    );
    assert_eq!(read(&out).len(), 10);
    let f = scratch("b.txt", "abc\n".as_bytes());
    let mut h = vim(&f);
    h.keys(":set bomb<CR>:w<CR>");
    assert_eq!(h.status(), format!("\"{}\" 1L, 4B written", f.display()));
    assert_eq!(read(&f), b"\xef\xbb\xbfabc\n");
    let f = scratch("c.txt", "café\n".as_bytes());
    let mut h = vim(&f);
    let saved = f.with_file_name("saved.txt");
    h.keys(&format!(":set fenc=latin1<CR>:sav {}<CR>", saved.display()));
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted][New] 1L, 6B written", saved.display())
    );
    assert_eq!(read(&saved), b"caf\xe9\n");
    h.keys("A!<Esc>:up<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 1L, 7B written", saved.display())
    );
    h.keys(&format!(":w >> {}<CR>", saved.display()));
    assert_eq!(
        h.status(),
        format!("\"{}\" [converted] 1L, 7B appended", saved.display())
    );
    assert_eq!(read(&saved), b"caf\xe9!\ncaf\xe9!\n");
}

/// `++bad=drop` / `++bad={c}` that changed bytes make the buffer `'readonly'`, as nvim does, so a later `:w`
/// is E45 and the file keeps its bytes. With #1673's rule this matters for a valid cp932 sequence too: it is
/// kept as bytes, so `++bad=drop` would drop it.
#[test]
fn bad_that_changed_bytes_makes_the_buffer_readonly() {
    let f = scratch("c.txt", b"a\x87\x90b\n");
    let mut h = vim(&f);
    h.keys(":e! ++enc=cp932 ++bad=drop<CR>");
    assert_eq!(h.bytes(), b"ab\n");
    assert_eq!(
        h.status(),
        format!(
            "\"{}\" [readonly][converted][CONVERSION ERROR in line 1] 1L, 5B",
            f.display()
        )
    );
    assert_eq!(h.keys(":set ro?<CR>").status(), "  readonly");
    assert_eq!(h.status_flags(), "[RO][cp932]");
    h.keys(":w<CR>");
    assert!(h.status().starts_with("E45"), "{}", h.status());
    assert_eq!(read(&f), b"a\x87\x90b\n");
    // `++bad=keep` changes nothing and leaves the buffer writable.
    let g = scratch("k.txt", b"a\x87\x90b\n");
    let mut h = vim(&g);
    h.keys(":e! ++enc=cp932 ++bad=keep<CR>");
    assert_eq!(h.keys(":set ro?<CR>").status(), "noreadonly");
}

/// `++bad` applies only to what a conversion could not decode: not under `++bin`, and not to a file that was
/// not converted (nvim keeps the bytes in both).
#[test]
fn bad_is_ignored_without_a_conversion() {
    let raw = b"a\xff\xfeb\n";
    let f = scratch("b.txt", raw);
    let mut h = vim(&f);
    h.keys(":e! ++bin ++bad=drop<CR>");
    assert_eq!(h.bytes(), raw);
    assert_eq!(h.keys(":set ro?<CR>").status(), "noreadonly");
    // A forced ISO-2022-JP read that does not come back is not converted: its bytes stay.
    let raw = b"\x1b(Ja\xffb\x1b(B\n";
    let g = scratch("j.txt", raw);
    let mut h = vim(&g);
    h.keys(":e! ++enc=iso-2022-jp ++bad=drop<CR>");
    assert_eq!(
        h.status(),
        format!("\"{}\" [NOT converted] 1L, 10B", g.display())
    );
    assert_eq!(h.bytes(), raw);
    assert_eq!(h.keys(":set ro?<CR>").status(), "noreadonly");
}

/// `++bin` reads with no conversion and an empty `'fenc'` (nvim, RFC-0025 evidence 32).
#[test]
fn bin_converts_nothing() {
    let raw = b"\xFF\xFEh\x00i\x00\n\x00";
    let f = scratch("w.txt", raw);
    let mut h = vim(&f);
    h.keys(":e! ++bin<CR>");
    assert_eq!(h.bytes(), b"\xFF\xFEh\x00i\x00\n\x00\n");
    assert_eq!(fenc(&mut h), "  fileencoding=");
    assert_eq!(h.status_flags(), "");
}
