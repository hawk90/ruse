use super::*;
use proptest::prelude::*;
use ruse_core::{Document, DocumentId};

fn snapshot(bytes: &[u8]) -> DocumentSnapshot {
    Document::new(DocumentId::FIRST, bytes).snapshot()
}

/// A ranged change: start, end, text, and the span it came from.
type Ranged = ((u32, u32), (u32, u32), String, Span);

/// The ranged change for `old` → `new` as the coordinator builds it, `None` when the views are equal.
fn ranged(old: &[u8], new: &[u8]) -> Option<Ranged> {
    let s = span(old, new)?;
    let snap = snapshot(old);
    Some((
        lsp_pos(&snap, s.a),
        lsp_pos(&snap, s.old_end),
        String::from_utf8_lossy(&new[s.a..s.new_end]).into_owned(),
        s,
    ))
}

/// An LSP server's reading of a position, written apart from the code under test: the line starts of the
/// decoded text (`\n`, `\r\n` and `\r` each end a line), then UTF-16 units along the line.
fn decode(text: &str, (line, character): (u32, u32)) -> usize {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut starts = vec![0];
    let mut i = 0;
    while i < chars.len() {
        let (at, ch) = chars[i];
        if ch == '\r' && chars.get(i + 1).is_some_and(|&(_, c)| c == '\n') {
            starts.push(at + 2);
            i += 2;
            continue;
        }
        if ch == '\n' || ch == '\r' {
            starts.push(at + 1);
        }
        i += 1;
    }
    let start = *starts.get(line as usize).expect("line in range");
    let mut units = 0u32;
    for (off, ch) in text[start..].char_indices() {
        if units == character {
            return start + off;
        }
        assert!(ch != '\n' && ch != '\r', "column past the line end");
        units += ch.len_utf16() as u32;
        assert!(units <= character, "column inside a character");
    }
    assert_eq!(units, character, "column past the end");
    text.len()
}

/// `lossy(old)` with the change applied by [`decode`].
fn apply(old: &[u8], start: (u32, u32), end: (u32, u32), text: &str) -> String {
    apply_to(&String::from_utf8_lossy(old), start, end, text)
}

/// The text a server holds as `held` after it applies the change, read by [`decode`] (the coordinator's
/// tests track a recording server's copy with it).
pub(crate) fn apply_to(held: &str, start: (u32, u32), end: (u32, u32), text: &str) -> String {
    let mut held = held.to_string();
    let (i, j) = (decode(&held, start), decode(&held, end));
    held.replace_range(i..j, text);
    held
}

/// The change for `old` → `new` reproduces `new` on the server's side.
fn round_trips(old: &[u8], new: &[u8]) {
    let Some((start, end, text, _)) = ranged(old, new) else {
        assert_eq!(old, new);
        return;
    };
    assert_eq!(
        apply(old, start, end, &text),
        String::from_utf8_lossy(new),
        "{old:?} -> {new:?}: {start:?}..{end:?} {text:?}"
    );
    #[cfg(debug_assertions)]
    assert!(self_check(old, new, start, end, &text));
}

#[test]
fn sync_kind_reads_both_forms() {
    let caps = |v: Value| serde_json::json!({ "textDocumentSync": v });
    assert_eq!(
        SyncKind::from_capabilities(&caps(2.into())),
        SyncKind::Incremental
    );
    assert_eq!(SyncKind::from_capabilities(&caps(1.into())), SyncKind::Full);
    assert_eq!(SyncKind::from_capabilities(&caps(0.into())), SyncKind::None);
    assert_eq!(
        SyncKind::from_capabilities(&caps(serde_json::json!({"openClose": true, "change": 2}))),
        SyncKind::Incremental
    );
    assert_eq!(
        SyncKind::from_capabilities(&caps(serde_json::json!({"openClose": true}))),
        SyncKind::None
    );
    assert_eq!(
        SyncKind::from_capabilities(&serde_json::json!({})),
        SyncKind::None
    );
}

#[test]
fn a_two_site_edit_is_one_span() {
    let old = b"let a = 1;\nlet b = 2;\nlet c = 3;\n";
    let new = b"let x = 1;\nlet b = 2;\nlet x = 3;\n";
    let (start, end, text, _) = ranged(old, new).unwrap();
    assert_eq!((start, end), ((0, 4), (2, 5)));
    assert_eq!(text, "x = 1;\nlet b = 2;\nlet x");
    round_trips(old, new);
}

#[test]
fn columns_count_utf16_units() {
    let old = "é🦀 = 1;\n".as_bytes();
    let new = "é🦀 = 12;\n".as_bytes();
    let (start, end, text, _) = ranged(old, new).unwrap();
    // é is one unit, 🦀 two: the inserted `2` follows the `1` at column 7.
    assert_eq!((start, end, text.as_str()), ((0, 7), (0, 7), "2"));
    round_trips(old, new);
    // An edit inside an astral character's bytes is snapped to the whole character.
    round_trips("a🦀b".as_bytes(), "a🦁b".as_bytes());
    round_trips("aéb".as_bytes(), "aèb".as_bytes());
}

#[test]
fn a_crlf_pair_is_never_split() {
    // Deleting the `\n` of a `\r\n` leaves a lone `\r`: the check that sends full text sees it.
    let (old, new) = (b"ab\r\ncd".as_slice(), b"ab\rcd".as_slice());
    let s = span(old, new).unwrap();
    assert!(span_lone_cr(old, new, s));
    // Inserting a `\n` after a `\r` that was lone: the old text holds a lone `\r`, so the change goes as
    // full text (the server reads that `\r` as a line break, ruse's positions do not); the span still
    // never splits the new pair.
    let (old, new) = (b"ab\rcd".as_slice(), b"ab\r\ncd".as_slice());
    assert!(has_lone_cr(old) && !has_lone_cr(new));
    let s = span(old, new).unwrap();
    assert!(!splits_crlf(new, s.a) && !splits_crlf(new, s.new_end));
    // Inserting a `\r` before a `\n`: the span takes the `\n`, so no end splits the new pair.
    let (old, new) = (b"ab\ncd".as_slice(), b"ab\r\ncd".as_slice());
    let s = span(old, new).unwrap();
    assert_eq!(
        s,
        Span {
            a: 2,
            old_end: 3,
            new_end: 4
        }
    );
    assert!(!span_lone_cr(old, new, s));
    round_trips(old, new);
    // Editing on the line after a `\r\n`.
    round_trips(b"ab\r\ncd\r\n", b"ab\r\nxcd\r\n");
}

#[test]
fn an_ill_formed_subpart_next_to_the_edit_sends_its_line_whole() {
    // `\xE2` alone is one U+FFFD; inserting `\x82\xAC` after it makes it `€`.
    let old = b"x\ny\xE2z\nw";
    let new = b"x\ny\xE2\x82\xACz\nw";
    let (start, end, text, s) = ranged(old, new).unwrap();
    assert_eq!((s.a, s.old_end), (2, 5), "the whole line");
    assert_eq!((start, end, text.as_str()), ((1, 0), (1, 3), "y€z"));
    round_trips(old, new);
    // And the other way.
    round_trips(new, old);
    round_trips(b"a\xFFb\nc", b"a\xFFb\ncd");
}

#[test]
fn an_endofline_flip_is_an_edit_at_the_end() {
    let bytes = b"fn main() {}\n";
    let (on, off) = (view(bytes, true), view(bytes, false));
    let (start, end, text, _) = ranged(off, on).unwrap();
    assert_eq!((start, end, text.as_str()), ((0, 12), (0, 12), "\n"));
    let (start, end, text, _) = ranged(on, off).unwrap();
    assert_eq!((start, end, text.as_str()), ((0, 12), (1, 0), ""));
    round_trips(on, off);
}

#[test]
fn undo_and_redo_round_trip() {
    let mut doc = Document::new(DocumentId::FIRST, "one\ntwo\n");
    let v0 = doc.bytes().to_vec();
    doc.apply(ruse_core::Transaction::new(
        doc.revision(),
        ruse_core::EditList::new(vec![ruse_core::Edit::insert(BytePos(4), "middle\n")]).unwrap(),
        ruse_core::TransactionOrigin::UserInput,
    ))
    .unwrap();
    let v1 = doc.bytes().to_vec();
    doc.undo();
    let v2 = doc.bytes().to_vec();
    doc.redo();
    let v3 = doc.bytes().to_vec();
    round_trips(&v0, &v1);
    round_trips(&v1, &v2);
    round_trips(&v2, &v3);
}

#[test]
fn a_whole_buffer_replace_is_wide_and_delete_all_is_not() {
    // `:e!` after the file changed on disk: the inserted bytes are most of the new text.
    let old = "a\n".repeat(100).into_bytes();
    let new = "b\n".repeat(100).into_bytes();
    let s = span(&old, &new).unwrap();
    assert!(2 * s.inserted() >= new.len());
    // Deleting everything inserts nothing: it goes ranged.
    let s = span(&old, b"").unwrap();
    assert_eq!(s.inserted(), 0);
    round_trips(&old, b"");
}

#[test]
fn lone_cr_scans() {
    assert!(has_lone_cr(b"a\rb"));
    assert!(has_lone_cr(b"a\r"));
    assert!(!has_lone_cr(b"a\r\nb\n"));
    let (old, new) = (b"ab\ncd".as_slice(), b"ab\n\rcd".as_slice());
    assert!(span_lone_cr(old, new, span(old, new).unwrap()));
}

/// R7: the self-check catches a span that is off by one.
#[cfg(debug_assertions)]
#[test]
fn the_self_check_catches_a_wrong_span() {
    let (old, new) = (b"let a = 1;\n".as_slice(), b"let ab = 1;\n".as_slice());
    assert!(self_check(old, new, (0, 5), (0, 5), "b"));
    assert!(!self_check(old, new, (0, 4), (0, 4), "b"));
    assert!(!self_check(old, new, (0, 5), (0, 6), "b"));
}

/// `raw_span`'s expected span for `old` → `new`, as `(a, old_end, new_end)`.
fn raw(old: &[u8], new: &[u8]) -> Option<(usize, usize, usize)> {
    raw_span(old, new).map(|s| (s.a, s.old_end, s.new_end))
}

#[test]
fn raw_span_is_none_for_equal_texts() {
    assert_eq!(raw(b"", b""), None);
    assert_eq!(raw(b"abc", b"abc"), None);
}

#[test]
fn raw_span_is_the_common_prefix_and_suffix() {
    assert_eq!(raw(b"ab", b"aXb"), Some((1, 1, 2)), "a pure insert");
    assert_eq!(raw(b"aXb", b"ab"), Some((1, 2, 1)), "a pure delete");
    assert_eq!(
        raw(b"xbc", b"ybc"),
        Some((0, 1, 1)),
        "a change at the start"
    );
    assert_eq!(raw(b"abx", b"aby"), Some((2, 3, 3)), "a change at the end");
    assert_eq!(raw(b"", b"ab"), Some((0, 0, 2)), "into an empty text");
    assert_eq!(raw(b"ab", b""), Some((0, 2, 0)), "down to an empty text");
}

#[test]
fn raw_span_widens_to_unit_boundaries_of_both_texts() {
    // `é` (C3 A9) and `ã` (C3 A3) share their leading byte: the start moves back over it.
    assert_eq!(raw("aé".as_bytes(), "aã".as_bytes()), Some((1, 3, 3)));
    assert_eq!(raw("éb".as_bytes(), "ãb".as_bytes()), Some((0, 2, 2)));
    // `é` (C3 A9) and `˩` (CB A9) share their trailing byte: both ends move right together.
    assert_eq!(raw("aé".as_bytes(), "a˩".as_bytes()), Some((1, 3, 3)));
}

#[test]
fn raw_span_takes_an_invalid_byte_as_a_unit_of_its_own() {
    assert_eq!(raw(b"a\xFFb", b"a\xFEb"), Some((1, 2, 2)));
    assert_eq!(
        raw(b"a\x80b", b"a\x81b"),
        Some((1, 2, 2)),
        "a stray continuation byte"
    );
}

#[test]
fn raw_span_widens_where_only_one_text_is_mid_character() {
    // At the start: only `new` (or only `old`) has a continuation byte at the first difference.
    assert_eq!(raw(b"a\xC3A", "aé".as_bytes()), Some((1, 3, 3)));
    assert_eq!(raw("aé".as_bytes(), b"a\xC3A"), Some((1, 3, 3)));
    // At the end: only `new` (or only `old`) is mid-character after the last difference.
    assert_eq!(raw(b"A\xA9", "é".as_bytes()), Some((0, 2, 2)));
    assert_eq!(raw("é".as_bytes(), b"A\xA9"), Some((0, 2, 2)));
}

#[test]
fn raw_span_takes_stray_continuation_bytes_before_the_start_as_units() {
    assert_eq!(raw(b"\x80\x81", b"\x80\x82"), Some((1, 2, 2)));
}

#[test]
fn raw_span_suffix_never_overlaps_the_prefix() {
    assert_eq!(raw(b"aa", b"aaa"), Some((2, 2, 3)));
    assert_eq!(raw(b"aaa", b"aa"), Some((2, 3, 2)));
}

#[test]
fn raw_span_keeps_no_line_rules() {
    // `span` never splits a `\r\n` (Decision 4b); `raw_span` stops at the bytes that differ.
    let (old, new) = (b"a\r\nb".as_slice(), b"a\rb".as_slice());
    assert_eq!(raw(old, new), Some((2, 3, 2)));
    assert!(span(old, new).unwrap().a < 2);
}

/// The pieces texts are drawn from: ASCII, `é`, `🦀`, `\r\n`, a lone `\r`, `\n` and lone invalid bytes.
fn piece() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(b"a".to_vec()),
        Just(b"z ".to_vec()),
        Just("é".as_bytes().to_vec()),
        Just("🦀".as_bytes().to_vec()),
        Just(b"\r\n".to_vec()),
        Just(b"\r".to_vec()),
        Just(b"\n".to_vec()),
        Just(b"\xE2".to_vec()),
        Just(b"\x82\xAC".to_vec()),
        Just(b"\xFF".to_vec()),
    ]
}

#[derive(Clone, Debug)]
enum Step {
    /// Replace `len` bytes at `at` (fractions of the length) by the pieces.
    Edit(u16, u16, Vec<Vec<u8>>),
    /// Back to an earlier text.
    Undo(u8),
    /// Toggle `'endofline'`.
    Eol,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (any::<u16>(), 0u16..64, prop::collection::vec(piece(), 0..4))
            .prop_map(|(at, len, p)| Step::Edit(at, len, p)),
        1 => any::<u8>().prop_map(Step::Undo),
        1 => Just(Step::Eol),
    ]
}

proptest! {
    /// Every ranged change, applied to the old text by an independent LSP decoder, gives the new text —
    /// over random edits (byte offsets, so splits inside characters too), undos and `'endofline'` flips.
    /// Texts with a lone `\r` go as full text, so their changes are not checked.
    #[test]
    fn ranged_changes_reproduce_the_new_text(
        init in prop::collection::vec(piece(), 0..24),
        steps in prop::collection::vec(step(), 1..24),
    ) {
        let mut text: Vec<u8> = init.concat();
        let mut eol = true;
        let mut history = vec![text.clone()];
        for st in steps {
            let (before, before_eol) = (text.clone(), eol);
            match st {
                Step::Edit(at, len, pieces) => {
                    let at = usize::from(at) % (text.len() + 1);
                    let end = (at + usize::from(len)).min(text.len());
                    text.splice(at..end, pieces.concat());
                    history.push(text.clone());
                }
                Step::Undo(back) => {
                    text = history[usize::from(back) % history.len()].clone();
                }
                Step::Eol => eol = !eol,
            }
            let (old, new) = (view(&before, before_eol), view(&text, eol));
            if has_lone_cr(old) {
                continue;
            }
            let Some(s) = span(old, new) else { continue };
            if span_lone_cr(old, new, s) {
                continue;
            }
            round_trips(old, new);
        }
    }
}
