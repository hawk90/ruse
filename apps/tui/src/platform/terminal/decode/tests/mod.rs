//! The decoder's tests (RFC-0030 Tests, "Slice 1"). crossterm 0.29's own parser tests are the test modules of
//! `vendored.rs` and of [`pristine`].

mod differential;
mod patches;
mod pristine;
mod props;
mod smoke;
mod typeahead;

use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub(super) fn key(code: KeyCode, m: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, m))
}

pub(super) fn ch(c: char) -> Event {
    let m = if c.is_uppercase() {
        KeyModifiers::SHIFT
    } else {
        KeyModifiers::NONE
    };
    key(KeyCode::Char(c), m)
}

pub(super) fn alt(code: KeyCode) -> Event {
    key(code, KeyModifiers::ALT)
}

pub(super) fn plain(code: KeyCode) -> Event {
    key(code, KeyModifiers::NONE)
}

/// With `out`, every kind of query is out (a `CSI ?` report and each control string); else none.
pub(super) fn all_queries(out: bool) -> Queries {
    Queries {
        any: out,
        cursor_position: false,
        dcs: out,
        osc: out,
        apc: out,
    }
}

/// Everything `d` has decoded so far.
pub(super) fn drain(d: &mut Decoder) -> Vec<Event> {
    std::iter::from_fn(|| d.pop()).collect()
}

/// The events of `chunks` fed in turn, then `expire()`.
pub(super) fn decode_chunks(chunks: &[&[u8]]) -> Vec<Event> {
    let mut d = Decoder::new();
    for c in chunks {
        d.feed(c);
    }
    d.expire();
    drain(&mut d)
}

/// The events of `bytes` fed whole, then `expire()`.
pub(super) fn decode(bytes: &[u8]) -> Vec<Event> {
    decode_chunks(&[bytes])
}

#[test]
fn a_sequence_split_anywhere_is_one_key_and_a_partial_waits_for_expire() {
    let mut d = Decoder::new();
    d.feed(b"\x1b");
    assert_eq!(
        d.pending(),
        Pending::Escape,
        "a lone ESC is held, whatever the read"
    );
    assert_eq!(d.pop(), None);
    d.feed(b"[");
    assert_eq!(d.pending(), Pending::Escape);
    d.feed(b"A");
    assert_eq!(drain(&mut d), vec![plain(KeyCode::Up)]);
    assert_eq!(d.pending(), Pending::None);
    d.feed(b"\x1b");
    d.expire();
    assert_eq!(drain(&mut d), vec![plain(KeyCode::Esc)]);
    assert_eq!(d.pending(), Pending::None);
}

#[test]
fn pending_names_what_is_held() {
    let cases: &[(&[u8], Pending)] = &[
        (b"", Pending::None),
        (b"a", Pending::None),
        (b"\x1b", Pending::Escape),
        (b"\x1bO", Pending::Escape),
        (b"\x1b[1;5", Pending::Escape),
        (b"\xed\x95", Pending::Utf8),
        (b"\x1b[200~abc", Pending::Paste),
        (b"\x1b[?2004;2$", Pending::Reply),
    ];
    for (bytes, want) in cases {
        let mut d = Decoder::new();
        d.feed(bytes);
        assert_eq!(d.pending(), *want, "{bytes:?}");
        d.expire();
        assert_eq!(d.pending(), Pending::None, "{bytes:?} after expire");
    }
}

#[test]
fn a_paste_split_across_reads_is_one_paste() {
    assert_eq!(
        decode_chunks(&[b"\x1b[20", b"0~dd:q!", b"\r\x1b[2", b"01", b"~x"]),
        vec![Event::Paste("dd:q!\r".into()), ch('x')]
    );
}

/// The bound on anything but a paste: a sequence that never completes is dropped at [`MAX_HELD`].
#[test]
fn a_sequence_that_never_ends_is_dropped_at_the_bound() {
    let mut d = Decoder::with_limits(16, 64);
    d.feed(b"\x1b[1");
    for _ in 0..100 {
        d.feed(b"1");
        assert!(d.held_len() <= 16);
    }
    d.feed(b"\rx");
    assert!(d.held_len() <= 16);
}

/// The bound on a paste: past it the text is dropped, but the end code still closes the one paste.
#[test]
fn a_paste_past_its_bound_is_still_one_paste_and_closed() {
    let mut d = Decoder::with_limits(16, 8);
    d.feed(b"\x1b[200~0123456789abcdef");
    assert!(d.held_len() <= PASTE_START.len() + 8);
    assert_eq!(d.pending(), Pending::Paste);
    d.feed(b"\x1b[201~x");
    assert_eq!(
        drain(&mut d),
        vec![Event::Paste("01234567".into()), ch('x')]
    );
    // The end code cut by the bound: its first bytes are kept text, then dropped as text.
    let mut d = Decoder::with_limits(16, 8);
    d.feed(b"\x1b[200~012345\x1b[201~y");
    assert_eq!(drain(&mut d), vec![Event::Paste("012345".into()), ch('y')]);
}

/// #2703: `expire()` feeds bytes again, and they may open a new string (`ESC ]` while a query is out). That
/// opener is resolved in the loop like any other partial, so the loop ends: an X10 mouse prefix holds raw bytes,
/// and expired it is Alt-`[`, `M`, then `ESC ]` fed again, which is Alt-`]` as with no query out.
#[test]
fn expire_resolves_an_opener_its_own_refeed_opens() {
    for reader in [Reader::Other, Reader::EmacsEditing] {
        for any in [false, true] {
            let mut d = Decoder::new();
            d.set_reader(reader);
            d.set_queries(all_queries(any));
            d.feed(b"\x1b[M\x1b]");
            d.expire();
            assert_eq!(d.pending(), Pending::None, "{reader:?} any={any}");
            assert_eq!(
                drain(&mut d),
                vec![alt(KeyCode::Char('[')), ch('M'), alt(KeyCode::Char(']'))],
                "{reader:?} any={any}"
            );
        }
    }
    // The fuzz input that ran out of memory (flags 0x1b: the Emacs reader, a query out), now decided.
    let oom = b"\x1b\x1b[\x1b[M\x06\x96R\x1bP1+r5\xb04e~A\x1b\xba\xba[\x1b[M\x1b]";
    let mut d = Decoder::new();
    d.set_reader(Reader::EmacsEditing);
    d.set_queries(all_queries(true));
    d.feed(oom);
    d.expire();
    assert_eq!(d.pending(), Pending::None);
    assert!(
        drain(&mut d).len() <= oom.len(),
        "an event per byte at most"
    );
}

/// #2703, the capacity rule: the room `held` reserves never passes the bound, and a sequence or a paste once
/// decided leaves no room of its size behind; a drained queue keeps [`KEEP`] entries at most.
#[test]
fn the_room_reserved_stays_within_the_bytes_held() {
    let (max_held, max_paste) = (1000, 5000);
    let most = PASTE_START.len() + max_paste;
    // A paste that fills its bound: the room stops at the bound, and the paste emitted gives it back.
    let mut d = Decoder::with_limits(max_held, max_paste);
    d.feed(PASTE_START);
    for _ in 0..max_paste + 100 {
        d.feed(b"p");
        assert!(d.held.capacity() <= most, "room {}", d.held.capacity());
    }
    d.feed(PASTE_END);
    assert!(matches!(drain(&mut d).as_slice(), [Event::Paste(t)] if t.len() == max_paste));
    assert!(
        d.held.capacity() <= KEEP,
        "room {} after a paste",
        d.held.capacity()
    );
    // A paste cut short, resolved by expire.
    let mut d = Decoder::with_limits(max_held, max_paste);
    d.feed(PASTE_START);
    d.feed(&[b'p'; 3000]);
    d.expire();
    assert_eq!(drain(&mut d).len(), 1);
    assert!(
        d.held.capacity() <= KEEP,
        "room {} after expire",
        d.held.capacity()
    );
    // A sequence dropped at its bound, a string dropped past it, then a long run of mixed input.
    let mut d = Decoder::with_limits(max_held, max_paste);
    d.set_queries(all_queries(true));
    d.feed(b"\x1b[1");
    d.feed(&[b'1'; 2000]);
    d.feed(b"\x1b]1");
    d.feed(&[b'x'; 2000]);
    d.feed(b"\x1b\\");
    assert!(
        d.held.capacity() <= KEEP,
        "room {} after a dropped sequence",
        d.held.capacity()
    );
    let mixed: Vec<u8> = (0..20_000u32)
        .flat_map(|i| match i % 4 {
            0 => b"a".to_vec(),
            1 => b"\x1b[A".to_vec(),
            2 => b"\x1b[200~x\x1b[201~".to_vec(),
            _ => b"\x1b[?62c".to_vec(),
        })
        .collect();
    d.feed(&mixed);
    d.expire();
    assert!(drain(&mut d).len() >= 10_000);
    assert!(std::iter::from_fn(|| d.pop_reply()).count() >= 5_000);
    assert!(
        d.events.capacity() <= KEEP,
        "events room {}",
        d.events.capacity()
    );
    assert!(
        d.replies.capacity() <= KEEP,
        "replies room {}",
        d.replies.capacity()
    );
    assert!(d.held.capacity() <= KEEP, "room {}", d.held.capacity());
}

/// #2703 round 1: a string opener held when `expire()` comes is refused, so its bytes decode exactly as with
/// no query out (the `resolve_opener` rule). Under the Emacs editing keymap `ESC ESC ]` is Esc, Esc, `]` (Emacs
/// 31.1 reads `[27 27 93]`); under any other reader `ESC` before an escaped key adds Alt, which does not stack
/// (P7): Alt-`]`, Alt-`P`.
#[test]
fn an_opener_held_at_expire_decodes_as_with_no_query_out() {
    let cases: &[(Reader, &[u8], Vec<Event>)] = &[
        (
            Reader::EmacsEditing,
            b"\x1b\x1b]",
            vec![plain(KeyCode::Esc), plain(KeyCode::Esc), ch(']')],
        ),
        (
            Reader::EmacsEditing,
            b"\x1b\x1bP",
            vec![plain(KeyCode::Esc), plain(KeyCode::Esc), ch('P')],
        ),
        (Reader::Other, b"\x1b\x1b]", vec![alt(KeyCode::Char(']'))]),
        (
            Reader::Other,
            b"\x1b\x1bP",
            vec![key(
                KeyCode::Char('P'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            )],
        ),
    ];
    for (reader, bytes, want) in cases {
        let mut got = Vec::new();
        for any in [false, true] {
            let mut d = Decoder::new();
            d.set_reader(*reader);
            d.set_queries(all_queries(any));
            d.feed(bytes);
            d.expire();
            assert_eq!(d.pending(), Pending::None, "{reader:?} {bytes:?} any={any}");
            got.push(drain(&mut d));
        }
        assert_eq!(
            got[1], got[0],
            "{reader:?} {bytes:?}: a query out changed the keys"
        );
        assert_eq!(&got[1], want, "{reader:?} {bytes:?}");
    }
}
