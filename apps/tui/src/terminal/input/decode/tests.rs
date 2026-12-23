//! The decoder's tests (RFC-0030 Tests, "Slice 1"). crossterm 0.29's own parser tests are the test modules of
//! `vendored.rs` and of [`pristine`].

mod differential_tests;
mod patches_tests;
mod pristine;
mod props_tests;
mod smoke_tests;
mod typeahead_tests;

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
