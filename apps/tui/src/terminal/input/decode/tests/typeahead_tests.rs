//! `caps/typeahead.rs`'s tests, ported to the decoder (RFC-0030 Tests, "Slice 1"; slice 2b deletes
//! `typeahead.rs` and the probe reads through this decoder, R5). Each input is the original's; where the decoder
//! decides differently, the expectation says so and why.

use super::*;

#[test]
fn text_controls_and_cursor_keys_decode_as_crossterm_reads_them() {
    let none = KeyModifiers::NONE;
    assert_eq!(
        decode(b"iH\x1b\r\t\x7f\x17\x1d\x00"),
        vec![
            ch('i'),
            ch('H'),
            // `ESC CR` is Alt-Enter.
            key(KeyCode::Enter, KeyModifiers::ALT),
            key(KeyCode::Tab, none),
            key(KeyCode::Backspace, none),
            key(KeyCode::Char('w'), KeyModifiers::CONTROL),
            key(KeyCode::Char('5'), KeyModifiers::CONTROL),
            key(KeyCode::Char(' '), KeyModifiers::CONTROL),
        ]
    );
    assert_eq!(
        decode(b"\x1b[A\x1b[1;5C\x1b[3~\x1b[15;2~\x1bOP\x1b[Z"),
        vec![
            key(KeyCode::Up, none),
            key(KeyCode::Right, KeyModifiers::CONTROL),
            key(KeyCode::Delete, none),
            key(KeyCode::F(5), KeyModifiers::SHIFT),
            key(KeyCode::F(1), none),
            key(KeyCode::BackTab, KeyModifiers::SHIFT),
        ]
    );
    assert_eq!(
        decode("한\x1bx\x1b".as_bytes()),
        vec![ch('한'), alt(KeyCode::Char('x')), plain(KeyCode::Esc)]
    );
}

#[test]
fn unknown_or_cut_sequences_never_panic() {
    assert_eq!(decode(b"\x1b[201~a"), vec![ch('a')]);
    // typeahead.rs skipped a cut sequence. The decoder resolves it as keys when the deadline passes (P5, as
    // nvim's forced getkey): Alt-`[`, then the rest as typed.
    assert_eq!(
        decode(b"\x1b[1;5"),
        vec![alt(KeyCode::Char('[')), ch('1'), ch(';'), ch('5')]
    );
    assert_eq!(decode(b"\xff\xc3"), vec![]);
}

/// #1745: a bracketed paste is one paste event, its bytes never keys, between the keys around it.
#[test]
fn a_bracketed_paste_is_one_paste_event() {
    let paste = |s: &str| Event::Paste(s.to_owned());
    assert_eq!(
        decode(b"i\x1b[200~dd:q!\r\x1b\x1b[201~x"),
        vec![ch('i'), paste("dd:q!\r\u{1b}"), ch('x')]
    );
    assert_eq!(
        decode("\x1b[200~\x1b[201~\x1b[200~한\u{ff}\x1b[201~".as_bytes()),
        vec![paste(""), paste("한\u{ff}")]
    );
    assert_eq!(decode(b"\x1b[200~d\xffd"), vec![paste("d\u{fffd}d")]);
    // An end code cut short: on expire the rest is the paste, never keys (#1789).
    assert_eq!(
        decode(b"a\x1b[200~dd\x1b[20"),
        vec![ch('a'), paste("dd\u{1b}[20")]
    );
}

/// #1745: a paste typed during the probe, among its replies and cut across reads (inside both codes and the
/// payload), is one paste, and the replies go to the probe's sink (P6), not to the keys.
#[test]
fn a_paste_among_probe_replies_split_across_reads_is_one_paste() {
    let mut d = Decoder::new();
    d.set_queries(Queries {
        any: true,
        cursor_position: false,
    });
    let reads: &[&[u8]] = &[
        b"\x1b[?2004;2$y\x1b[2",
        b"00~dd",
        b":q!\x1b[?1006;0$",
        b"y\r\x1b[20",
        b"1~x\x1b[?62c",
    ];
    for r in reads {
        d.feed(r);
    }
    d.expire();
    // ProbeParser took the DECRQM reply out of the paste's middle. The decoder reads a paste as crossterm does:
    // everything between its codes is text, so a reply written inside a paste is paste text. A terminal writes
    // a paste whole, so a reply cannot land inside one (slice 2b keeps this rule for the probe).
    assert_eq!(
        drain(&mut d),
        vec![Event::Paste("dd:q!\x1b[?1006;0$y\r".into()), ch('x')]
    );
    assert_eq!(
        std::iter::from_fn(|| d.pop_reply()).collect::<Vec<_>>(),
        vec![
            Reply::Mode {
                mode: 2004,
                state: 2
            },
            Reply::PrimaryDeviceAttributes(vec![62]),
        ]
    );
}
