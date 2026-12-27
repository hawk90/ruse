//! A table test per patch of RFC-0030 R2 (P1-P7): each input, the patched decoder's events, and what the
//! pristine copy gives for it (the difference the patch declares).

use super::*;

/// The pristine copy's events for `bytes` fed whole as one read, filtered as crossterm's `event::read`
/// filters them (internal events dropped).
fn pristine_events(bytes: &[u8]) -> Vec<Event> {
    let mut p = pristine::Parser::default();
    p.advance(bytes, false);
    p.filter_map(|ie| match ie {
        pristine::InternalEvent::Event(e) => Some(e),
        _ => None,
    })
    .collect()
}

/// P1: `CSI 27 ; m ; c ~` is the key of `CSI c ; m u`, normalised as nvim 0.13.0 reads it (N1). The middle
/// column is the key nvim reads, probed through its TUI after `CSI > 4 ; 2 m` (#1118).
#[test]
fn p1_modify_other_keys_is_the_key_nvim_reads() {
    let ctrl = KeyModifiers::CONTROL;
    let shift = KeyModifiers::SHIFT;
    let alt_m = KeyModifiers::ALT;
    let cases: &[(&[u8], &str, Event)] = &[
        // C-i, C-m and C-[ apart from Tab, Enter and Esc.
        (b"\x1b[27;5;105~", "<C-I>", key(KeyCode::Char('i'), ctrl)),
        (b"\x1b[27;5;109~", "<C-M>", key(KeyCode::Char('m'), ctrl)),
        (b"\x1b[27;5;91~", "<C-[>", key(KeyCode::Char('['), ctrl)),
        (b"\x1b[27;5;117~", "<C-U>", key(KeyCode::Char('u'), ctrl)),
        (b"\x1b[27;5;59~", "<C-;>", key(KeyCode::Char(';'), ctrl)),
        (b"\x1b[27;5;49~", "<C-1>", key(KeyCode::Char('1'), ctrl)),
        (b"\x1b[27;5;32~", "<C-Space>", key(KeyCode::Char(' '), ctrl)),
        (b"\x1b[27;3;120~", "<M-x>", alt(KeyCode::Char('x'))),
        (
            b"\x1b[27;7;97~",
            "<M-C-A>",
            key(KeyCode::Char('a'), ctrl | alt_m),
        ),
        // The special keys keep their modifiers.
        (b"\x1b[27;5;13~", "<C-CR>", key(KeyCode::Enter, ctrl)),
        (b"\x1b[27;2;13~", "<S-CR>", key(KeyCode::Enter, shift)),
        (b"\x1b[27;5;9~", "<C-Tab>", key(KeyCode::Tab, ctrl)),
        (b"\x1b[27;2;9~", "<S-Tab>", key(KeyCode::BackTab, shift)),
        (b"\x1b[27;5;27~", "<C-Esc>", key(KeyCode::Esc, ctrl)),
        (b"\x1b[27;5;127~", "<C-BS>", key(KeyCode::Backspace, ctrl)),
        // C-S-a: xterm sends 65, tmux 97, and Ctrl on an uppercase letter is C-S as well.
        (
            b"\x1b[27;6;65~",
            "<C-S-A>",
            key(KeyCode::Char('a'), ctrl | shift),
        ),
        (
            b"\x1b[27;6;97~",
            "<C-S-A>",
            key(KeyCode::Char('a'), ctrl | shift),
        ),
        (
            b"\x1b[27;5;65~",
            "<C-S-A>",
            key(KeyCode::Char('a'), ctrl | shift),
        ),
        (
            b"\x1b[27;6;33~",
            "<C-S-!>",
            key(KeyCode::Char('!'), ctrl | shift),
        ),
        (
            b"\x1b[27;6;196~",
            "<C-S-Ä>",
            key(KeyCode::Char('Ä'), ctrl | shift),
        ),
        // Without Ctrl, a shifted ASCII letter is uppercase (`extract_modifiers`); any other key keeps Shift.
        (b"\x1b[27;2;97~", "A", ch('A')),
        (b"\x1b[27;2;65~", "A", ch('A')),
        (
            b"\x1b[27;4;97~",
            "<M-A>",
            key(KeyCode::Char('A'), alt_m | shift),
        ),
        (
            b"\x1b[27;3;65~",
            "<M-A>",
            key(KeyCode::Char('A'), alt_m | shift),
        ),
        (b"\x1b[27;2;33~", "<S-!>", key(KeyCode::Char('!'), shift)),
        (b"\x1b[27;2;58~", "<S-:>", key(KeyCode::Char(':'), shift)),
        (
            b"\x1b[27;4;33~",
            "<M-S-!>",
            key(KeyCode::Char('!'), alt_m | shift),
        ),
        (
            b"\x1b[27;4;49~",
            "<M-S-1>",
            key(KeyCode::Char('1'), alt_m | shift),
        ),
        (
            b"\x1b[27;4;228~",
            "<M-S-ä>",
            key(KeyCode::Char('ä'), alt_m | shift),
        ),
        (
            b"\x1b[27;6;228~",
            "<C-S-ä>",
            key(KeyCode::Char('ä'), ctrl | shift),
        ),
        (b"\x1b[27;2;196~", "<S-Ä>", ch('Ä')),
        (b"\x1b[27;1;97~", "a", ch('a')),
    ];
    // crossterm's `KeyEvent` equality folds case under Shift (`normalize_case`), so `Char('A')` with Shift
    // equals `Char('a')` with Shift: compare the fields as they are (N1 is about the code itself).
    let exact = |events: Vec<Event>| format!("{events:?}");
    for (input, nvim, want) in cases {
        assert_eq!(
            exact(decode(input)),
            exact(vec![want.clone()]),
            "{input:?} ({nvim})"
        );
        assert_eq!(pristine_events(input), vec![], "pristine drops {input:?}");
    }
    // The `CSI u` form (tmux `extended-keys-format csi-u`, formatOtherKeys=1) of the keys tmux sends.
    for (csi_u, want) in [
        (&b"\x1b[105;5u"[..], key(KeyCode::Char('i'), ctrl)),
        (b"\x1b[109;5u", key(KeyCode::Char('m'), ctrl)),
        (b"\x1b[91;5u", key(KeyCode::Char('['), ctrl)),
        (b"\x1b[120;3u", alt(KeyCode::Char('x'))),
        (b"\x1b[97;6u", key(KeyCode::Char('a'), ctrl | shift)),
        (b"\x1b[13;5u", key(KeyCode::Enter, ctrl)),
        (b"\x1b[9;2u", key(KeyCode::BackTab, shift)),
        // N1 holds in this form too: tmux sends `S-a` as `CSI 97 ; 2 u`.
        (b"\x1b[97;2u", ch('A')),
        (b"\x1b[97;4u", key(KeyCode::Char('A'), alt_m | shift)),
        (b"\x1b[65;5u", key(KeyCode::Char('a'), ctrl | shift)),
        (b"\x1b[33;2u", key(KeyCode::Char('!'), shift)),
        // kitty sends the unshifted base key: Shift is kept on any key but an ASCII letter (nvim 0.13.0).
        (b"\x1b[49;4u", key(KeyCode::Char('1'), alt_m | shift)),
        (b"\x1b[49;2u", key(KeyCode::Char('1'), shift)),
        (b"\x1b[228;4u", key(KeyCode::Char('ä'), alt_m | shift)),
        (b"\x1b[228;6u", key(KeyCode::Char('ä'), ctrl | shift)),
    ] {
        assert_eq!(exact(decode(csi_u)), exact(vec![want]), "{csi_u:?}");
    }
    // A kitty alternate codepoint or a functional key (a keypad key, a modifier) keeps crossterm's reading.
    for kept in [
        &b"\x1b[97:65;2u"[..],
        b"\x1b[49;4u",
        b"\x1b[228;4u",
        b"\x1b[33;2u",
        b"\x1b[57399;2u",
        b"\x1b[57399;6u",
        b"\x1b[57441;2u",
    ] {
        assert_eq!(
            exact(decode(kept)),
            exact(pristine_events(kept)),
            "{kept:?}"
        );
    }
    // Malformed: dropped alone, the next key kept.
    for bad in [
        &b"\x1b[27;5~x"[..],
        b"\x1b[27;5;105;1~x",
        b"\x1b[27~x",
        b"\x1b[27;5;;~x",
        b"\x1b[27;5;1114112~x",
    ] {
        assert_eq!(decode(bad), vec![ch('x')], "{bad:?}");
    }
}

/// P1 in both formats, cut at every point between two reads: one key, the same as fed whole, with the key
/// before and after it kept.
#[test]
fn p1_both_formats_cut_at_every_point_are_one_key() {
    let ctrl = KeyModifiers::CONTROL;
    for (seq, want) in [
        (&b"\x1b[27;5;105~"[..], key(KeyCode::Char('i'), ctrl)),
        (b"\x1b[105;5u", key(KeyCode::Char('i'), ctrl)),
        (
            b"\x1b[27;6;65~",
            key(KeyCode::Char('a'), ctrl | KeyModifiers::SHIFT),
        ),
        (
            b"\x1b[97;6u",
            key(KeyCode::Char('a'), ctrl | KeyModifiers::SHIFT),
        ),
        (b"\x1b[27;2;97~", ch('A')),
        (b"\x1b[97;2u", ch('A')),
    ] {
        let input = [&b"x"[..], seq, b"y"].concat();
        let whole = vec![ch('x'), want, ch('y')];
        let exact = |events: Vec<Event>| format!("{events:?}");
        assert_eq!(exact(decode(&input)), exact(whole.clone()), "{seq:?}");
        for at in 1..input.len() {
            let got = decode_chunks(&[&input[..at], &input[at..]]);
            assert_eq!(exact(got), exact(whole.clone()), "{seq:?} cut at {at}");
            // Before the expire, the cut sequence is held whole: nothing of it comes out early.
            let mut d = Decoder::new();
            d.feed(&input[..at]);
            let early = drain(&mut d);
            assert!(
                exact(whole[..early.len()].to_vec()) == exact(early.clone()),
                "{seq:?} cut at {at}: {early:?}"
            );
            d.feed(&input[at..]);
            let mut all = early;
            all.extend(drain(&mut d));
            assert_eq!(
                exact(all),
                exact(whole.clone()),
                "{seq:?} cut at {at}, no expire"
            );
        }
    }
}

/// P4: an SGR mouse report ends at any final byte (ECMA-48), not only at `m` or `M`: one that ends at another is
/// dropped alone, and the keys after it are kept.
#[test]
fn p4_an_sgr_mouse_report_ends_at_any_final_byte() {
    let enter = plain(KeyCode::Enter);
    assert_eq!(
        decode(b"\x1b[<0;10xAB\r"),
        vec![ch('A'), ch('B'), enter.clone()]
    );
    assert_eq!(decode(b"\x1b[<xA"), vec![ch('A')]);
    assert_eq!(decode(b"\x1b[<0;10;5MA").len(), 2);
    // crossterm holds `x`, `A` and `B` waiting for an `m` or `M`; nothing comes out.
    assert_eq!(pristine_events(b"\x1b[<0;10xAB"), vec![]);
}

/// P2: `CSI 48 ; rows ; cols ; ph ; pw t` is `Resize(cols, rows)`; another `CSI … t` is dropped alone.
#[test]
fn p2_in_band_resize_is_a_resize() {
    let cases: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b[48;24;80;480;800t", vec![Event::Resize(80, 24)]),
        // Exactly 5 parameters, as nvim (`tui/input.c:722`).
        (b"\x1b[48;50;132tx", vec![ch('x')]),
        (b"\x1b[48;50;132;0tx", vec![ch('x')]),
        (b"\x1b[48;24;80;480;800;1tx", vec![ch('x')]),
        (b"\x1b[48;24tx", vec![ch('x')]),
        (b"\x1b[8;24;80tx", vec![ch('x')]),
        (b"\x1b[48;24;99999tx", vec![ch('x')]),
    ];
    for (input, want) in cases {
        assert_eq!(&decode(input), want, "{input:?}");
    }
    assert_eq!(pristine_events(b"\x1b[48;24;80;480;800t"), vec![]);
}

/// P3: `CSI 1 ; m R` is modified F3 unless a cursor-position query is out; a real report is never a key.
#[test]
fn p3_modified_f3_unless_a_cursor_query_is_out() {
    let f3 = |m| key(KeyCode::F(3), m);
    let cases: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b[1;5R", vec![f3(KeyModifiers::CONTROL)]),
        (b"\x1b[1;2R", vec![f3(KeyModifiers::SHIFT)]),
        (b"\x1b[1;3R", vec![f3(KeyModifiers::ALT)]),
        // Unmodified F3 is `ESC O R`, never this form.
        (b"\x1bOR", vec![f3(KeyModifiers::NONE)]),
        // A cursor report at another row is no key, query or not.
        (b"\x1b[12;40Rx", vec![ch('x')]),
        (b"\x1b[1;5;1Rx", vec![ch('x')]),
    ];
    for (input, want) in cases {
        assert_eq!(&decode(input), want, "{input:?}");
    }
    assert_eq!(
        pristine_events(b"\x1b[1;5R"),
        vec![],
        "crossterm reads a report"
    );
    let mut d = Decoder::new();
    d.set_queries(CPR_QUERY);
    d.feed(b"\x1b[1;5Rx");
    assert_eq!(
        drain(&mut d),
        vec![ch('x')],
        "a report while the query is out"
    );
    // Any other query out does not make it a report.
    d.set_queries(A_QUERY);
    d.feed(b"\x1b[1;5R");
    assert_eq!(drain(&mut d), vec![f3(KeyModifiers::CONTROL)]);
}

/// P4: an error drops the bad sequence's bytes only, never a following byte that starts a new one.
#[test]
fn p4_a_bad_sequence_drops_only_itself() {
    let none = KeyModifiers::NONE;
    // (input, decoder, pristine)
    let cases: &[(&[u8], Vec<Event>, Vec<Event>)] = &[
        // A CSI cut by a new one: crossterm swallows the second (`ESC [ 1 ESC [` is one bad sequence).
        (b"\x1b[1\x1b[A", vec![plain(KeyCode::Up)], vec![ch('A')]),
        // Cut by a key: the Enter is kept.
        (b"\x1b[1\r", vec![plain(KeyCode::Enter)], vec![]),
        (
            b"\x1b[1;5\x7fx",
            vec![plain(KeyCode::Backspace), ch('x')],
            vec![],
        ),
        (
            b"\x1bO\x1b[B",
            vec![plain(KeyCode::Down)],
            vec![ch('['), ch('B')],
        ),
        (b"\x1b[1\xed\x95\x9c", vec![ch('한')], vec![]),
        // Half a UTF-8 character, then a key.
        (b"\xc3x", vec![ch('x')], vec![]),
        (b"\x1b\xc3x", vec![ch('x')], vec![]),
        (
            b"\xed\x95\x1b[A",
            vec![plain(KeyCode::Up)],
            vec![ch('['), ch('A')],
        ),
        // A CSI crossterm gives up on early is dropped through its final byte: no reply tail as keys.
        (b"\x1b[>0;276;0cx", vec![ch('x')], {
            let mut v: Vec<Event> = "0;276;0".chars().map(ch).collect();
            v.extend([ch('c'), ch('x')]);
            v
        }),
        (
            b"\x1b[=1\r",
            vec![plain(KeyCode::Enter)],
            vec![ch('1'), plain(KeyCode::Enter)],
        ),
        // A complete unknown sequence: its final byte is part of it, on both.
        (b"\x1b[xy", vec![ch('y')], vec![ch('y')]),
        (b"\x1bOxy", vec![ch('y')], vec![ch('y')]),
        // X10 mouse reports carry raw bytes: never cut.
        (
            b"\x1b[M\x20\xff\x21",
            vec![Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: 222,
                row: 0,
                modifiers: none,
            })],
            vec![],
        ),
    ];
    let mut wrong = Vec::new();
    for (input, want, before) in cases {
        if &decode(input) != want {
            wrong.push(format!("{input:?}: decoder {:?}", decode(input)));
        }
        if *input != b"\x1b[M\x20\xff\x21" && &pristine_events(input) != before {
            wrong.push(format!("{input:?}: pristine {:?}", pristine_events(input)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// P5: `expire()` resolves a held partial as keys, so the key after it is never lost (D2, #2627).
#[test]
fn p5_expire_resolves_a_partial_as_keys() {
    let alt_shift = |c| key(KeyCode::Char(c), KeyModifiers::ALT | KeyModifiers::SHIFT);
    let cases: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b", vec![plain(KeyCode::Esc)]),
        (b"\x1b[", vec![alt(KeyCode::Char('['))]),
        (b"\x1bO", vec![alt_shift('O')]),
        (
            b"\x1b[1;5",
            vec![alt(KeyCode::Char('[')), ch('1'), ch(';'), ch('5')],
        ),
        (
            b"\x1b[?62;",
            vec![alt(KeyCode::Char('[')), ch('?'), ch('6'), ch('2'), ch(';')],
        ),
        // The rest fed again can hold a partial of its own: it is resolved too.
        (b"\x1b[1\x1b", vec![plain(KeyCode::Esc)]),
        (b"\x1b\xc3", vec![plain(KeyCode::Esc)]),
        (b"\xc3", vec![]),
        (b"\x1b[200~ab", vec![Event::Paste("ab".into())]),
        (b"\x1b[>1", vec![]),
    ];
    for (input, want) in cases {
        let mut d = Decoder::new();
        d.feed(input);
        assert_ne!(d.pending(), Pending::None, "{input:?} is held");
        assert!(
            drain(&mut d).is_empty(),
            "{input:?} gives nothing before expire"
        );
        d.expire();
        assert_eq!(&drain(&mut d), want, "{input:?}");
        assert_eq!(d.pending(), Pending::None);
    }
    // D2: `A`, `ESC [`, the deadline, then `x`: crossterm loses the x (`ESC [ x` is one bad sequence).
    let mut d = Decoder::new();
    d.feed(b"A\x1b[");
    d.expire();
    d.feed(b"x");
    assert_eq!(
        drain(&mut d),
        vec![ch('A'), alt(KeyCode::Char('[')), ch('x')]
    );
    assert_eq!(pristine_events(b"A\x1b[x"), vec![ch('A')]);
    // After an expire, the tail of the old sequence is typed text, not joined to it.
    let mut d = Decoder::new();
    d.feed(b"\x1b");
    d.expire();
    d.feed(b"[A");
    assert_eq!(drain(&mut d), vec![plain(KeyCode::Esc), ch('['), ch('A')]);
}

/// The events and replies of `bytes` fed whole with `queries` out, then `expire()`.
fn with_queries(bytes: &[u8], queries: Queries) -> (Vec<Event>, Vec<Reply>) {
    let mut d = Decoder::new();
    d.set_queries(queries);
    d.feed(bytes);
    d.expire();
    (
        drain(&mut d),
        std::iter::from_fn(|| d.pop_reply()).collect(),
    )
}

const NO_QUERY: Queries = Queries {
    any: false,
    cursor_position: false,
    dcs: false,
    osc: false,
    apc: false,
};
/// A query whose reply is a `CSI ?` report, as every query of the probe's batch.
const A_QUERY: Queries = Queries {
    any: true,
    ..NO_QUERY
};
const CPR_QUERY: Queries = Queries {
    cursor_position: true,
    ..A_QUERY
};
/// Queries out whose replies are control strings of each kind.
const STRING_QUERY: Queries = Queries {
    dcs: true,
    osc: true,
    apc: true,
    ..A_QUERY
};
const OSC_QUERY: Queries = Queries {
    osc: true,
    ..A_QUERY
};
const DCS_QUERY: Queries = Queries {
    dcs: true,
    ..A_QUERY
};

/// P6: replies go to the sink while a query is out and are dropped otherwise; never keys.
#[test]
fn p6_replies_are_routed_while_a_query_is_out() {
    use crossterm::event::KeyboardEnhancementFlags as Flags;
    let x = || vec![ch('x')];
    let string = |kind, body: &[u8]| Reply::String {
        kind,
        body: body.to_vec(),
    };
    // (input, queries, events, replies)
    type Case = (&'static [u8], Queries, Vec<Event>, Vec<Reply>);
    let cases: Vec<Case> = vec![
        (
            b"\x1b[?2004;2$yx",
            A_QUERY,
            x(),
            vec![Reply::Mode {
                mode: 2004,
                state: 2,
            }],
        ),
        (
            b"\x1b[?62;4;22cx",
            A_QUERY,
            x(),
            vec![Reply::PrimaryDeviceAttributes(vec![62, 4, 22])],
        ),
        (
            b"\x1b[?1ux",
            A_QUERY,
            x(),
            vec![Reply::KeyboardEnhancementFlags(
                Flags::DISAMBIGUATE_ESCAPE_CODES,
            )],
        ),
        (b"\x1b[?997;1nx", A_QUERY, x(), vec![]),
        (
            b"\x1b[12;40Rx",
            CPR_QUERY,
            x(),
            vec![Reply::CursorPosition { col: 39, row: 11 }],
        ),
        (
            b"\x1bP1+r544e\x1b\\x",
            STRING_QUERY,
            x(),
            vec![string(StringKind::Dcs, b"1+r544e")],
        ),
        (
            b"\x1b]11;rgb:0/0/0\x07x",
            STRING_QUERY,
            x(),
            vec![string(StringKind::Osc, b"11;rgb:0/0/0")],
        ),
        (
            b"\x1b]11;rgb:0/0/0\x1b\\x",
            STRING_QUERY,
            x(),
            vec![string(StringKind::Osc, b"11;rgb:0/0/0")],
        ),
        (
            b"\x1b_Gi=1;OK\x1b\\x",
            STRING_QUERY,
            x(),
            vec![string(StringKind::Apc, b"Gi=1;OK")],
        ),
        // A string cut by a new sequence was no reply: its bytes are keys, as expire() makes them, then the
        // sequence.
        (
            b"\x1bP1a\x1b[A",
            STRING_QUERY,
            vec![
                key(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                ch('1'),
                ch('a'),
                plain(KeyCode::Up),
            ],
            vec![],
        ),
        (
            b"\x1b]11;x\x1bx",
            STRING_QUERY,
            vec![
                alt(KeyCode::Char(']')),
                ch('1'),
                ch('1'),
                ch(';'),
                ch('x'),
                alt(KeyCode::Char('x')),
            ],
            vec![],
        ),
        // Only a reply's first byte opens a string: a user's Alt-] then letters stay keys, ESC x and C-g too.
        (
            b"\x1b]ab\x1bx",
            STRING_QUERY,
            vec![
                alt(KeyCode::Char(']')),
                ch('a'),
                ch('b'),
                alt(KeyCode::Char('x')),
            ],
            vec![],
        ),
        (
            b"\x1b]ab\x07",
            STRING_QUERY,
            vec![
                alt(KeyCode::Char(']')),
                ch('a'),
                ch('b'),
                key(KeyCode::Char('g'), KeyModifiers::CONTROL),
            ],
            vec![],
        ),
        (
            b"\x1bPab\x1b[A",
            STRING_QUERY,
            vec![
                key(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                ch('a'),
                ch('b'),
                plain(KeyCode::Up),
            ],
            vec![],
        ),
        // A reply behind a held ESC: the ESC is a plain Esc, the reply a reply (any reader but Emacs editing;
        // that one is in p7).
        (
            b"\x1b\x1b]11;x\x07y",
            STRING_QUERY,
            vec![plain(KeyCode::Esc), ch('y')],
            vec![string(StringKind::Osc, b"11;x")],
        ),
        // A string the deadline cuts is keys, as nvim forces it.
        (
            b"\x1bP1b",
            STRING_QUERY,
            vec![
                key(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                ch('1'),
                ch('b'),
            ],
            vec![],
        ),
        // An opener the deadline cuts is keys.
        (
            b"\x1b]",
            STRING_QUERY,
            vec![alt(KeyCode::Char(']'))],
            vec![],
        ),
        // No query out: replies are dropped and never swallow the keys after them; strings are Alt keys.
        (b"\x1b[?2004;2$yx", NO_QUERY, x(), vec![]),
        (b"\x1b[?62cx", NO_QUERY, x(), vec![]),
        (
            b"\x1bPx",
            NO_QUERY,
            vec![
                key(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                ch('x'),
            ],
            vec![],
        ),
        (
            b"\x1b]x",
            NO_QUERY,
            vec![alt(KeyCode::Char(']')), ch('x')],
            vec![],
        ),
        (b"\x1b[12;40Rx", A_QUERY, x(), vec![]),
    ];
    let mut wrong = Vec::new();
    for (input, q, events, replies) in &cases {
        let got = with_queries(input, *q);
        if got != (events.clone(), replies.clone()) {
            wrong.push(format!("{input:?} {q:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // crossterm waits on after a DECRQM report for a `u` or a `c`, swallowing the keys typed after it.
    assert_eq!(pristine_events(b"\x1b[?2004;2$yxyz"), vec![]);
}

/// P6, #2680: a string opens on its first byte alone (`opens_reply`), and only while a query of its kind is out.
/// XTVERSION and DA3 replies come out as keys (ruse sends neither query); a user's `Alt-] 1 a b C-g` is keys
/// unless an OSC query is out (the declared window, `Queries`): while only the probe's `CSI` queries or a DCS
/// query are out it is keys.
#[test]
fn p6_a_string_reply_opens_only_on_its_first_byte_and_its_kind() {
    let alt_p = || key(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT);
    let st = || alt(KeyCode::Char('\\'));
    let osc = |body: &[u8]| Reply::String {
        kind: StringKind::Osc,
        body: body.to_vec(),
    };
    let typed = || {
        vec![
            alt(KeyCode::Char(']')),
            ch('1'),
            ch('a'),
            ch('b'),
            key(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ]
    };
    type Case = (&'static [u8], Queries, Vec<Event>, Vec<Reply>);
    let cases: Vec<Case> = vec![
        (
            b"\x1bP>|x\x1b\\",
            STRING_QUERY,
            vec![alt_p(), ch('>'), ch('|'), ch('x'), st()],
            vec![],
        ),
        (
            b"\x1bP!|00\x1b\\",
            STRING_QUERY,
            vec![alt_p(), ch('!'), ch('|'), ch('0'), ch('0'), st()],
            vec![],
        ),
        (b"\x1b]1ab\x07", OSC_QUERY, vec![], vec![osc(b"1ab")]),
        (b"\x1b]1ab\x07", A_QUERY, typed(), vec![]),
        (b"\x1b]1ab\x07", CPR_QUERY, typed(), vec![]),
        (b"\x1b]1ab\x07", DCS_QUERY, typed(), vec![]),
        (b"\x1b]1ab\x07", NO_QUERY, typed(), vec![]),
        (
            b"\x1bP1+r\x1b\\",
            OSC_QUERY,
            vec![alt_p(), ch('1'), ch('+'), ch('r'), st()],
            vec![],
        ),
    ];
    let mut wrong = Vec::new();
    for (input, q, events, replies) in &cases {
        let got = with_queries(input, *q);
        if got != (events.clone(), replies.clone()) {
            wrong.push(format!("{input:?} {q:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// P6, #2680: a string whose kind's query is cleared before it ends is dropped at its end: no reply, and no keys.
#[test]
fn p6_a_string_ended_after_its_query_cleared_is_no_reply() {
    let mut d = Decoder::new();
    d.set_queries(DCS_QUERY);
    d.feed(b"\x1bP1+r");
    d.set_queries(A_QUERY);
    d.feed(b"\x1b\\");
    d.expire();
    assert_eq!(drain(&mut d), vec![]);
    assert_eq!(d.pop_reply(), None);
}

/// P6, #2680: every query ruse sends (`caps::probe::queries`, the probe's batch) draws a reply the decoder reads as
/// a reply under that query's window, however the reads cut it, and never as keys. A query added there whose
/// reply `opens_reply` refuses (XTVERSION's `DCS > |`), or whose window misses its reply's kind, fails here.
#[test]
fn p6_every_query_ruse_sends_draws_a_reply() {
    let mut wrong = Vec::new();
    for q in crate::platform::terminal::caps::probe::queries() {
        for at in 0..=q.reply.len() {
            let mut d = Decoder::new();
            d.set_queries(q.window);
            d.feed(&q.reply[..at]);
            d.feed(&q.reply[at..]);
            let events = drain(&mut d);
            let replies: Vec<Reply> = std::iter::from_fn(|| d.pop_reply()).collect();
            if !events.is_empty() || replies.len() != 1 || d.pending() != Pending::None {
                wrong.push(format!(
                    "{:?} cut at {at}: {events:?} {replies:?} {:?}",
                    String::from_utf8_lossy(&q.reply),
                    d.pending()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The events of `bytes` fed whole to a decoder for `reader`, then `expire()`.
fn as_reader(bytes: &[u8], reader: Reader) -> Vec<Event> {
    let mut d = Decoder::new();
    d.set_reader(reader);
    d.feed(bytes);
    d.expire();
    drain(&mut d)
}

/// P7: `ESC` before an escaped key. Any reader but the Emacs editing keymap: Alt plus that key (termkey). The
/// Emacs editing keymap: plain Escs, so `feed_emacs`'s meta prefix builds what Emacs builds from the bytes.
#[test]
fn p7_esc_before_an_escaped_key_depends_on_the_reader() {
    let esc = || plain(KeyCode::Esc);
    let alt_esc = || alt(KeyCode::Esc);
    let other: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b\x1b", vec![alt_esc()]),
        (b"\x1b\x1b[A", vec![alt(KeyCode::Up)]),
        (b"\x1b\x1bOA", vec![alt(KeyCode::Up)]),
        (b"\x1b\x1b:", vec![alt(KeyCode::Char(':'))]),
        // A third ESC releases the first two: the run held is two bytes.
        (b"\x1b\x1b\x1bx", vec![alt_esc(), alt(KeyCode::Char('x'))]),
        (b"\x1b\x1b\x1b", vec![alt_esc(), esc()]),
        (b"\x1bx", vec![alt(KeyCode::Char('x'))]),
    ];
    let emacs: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b\x1b", vec![esc(), esc()]),
        // meta, then M-ESC, then `:` (Emacs: `M-ESC :`), not one `M-:`.
        (b"\x1b\x1b:", vec![esc(), esc(), ch(':')]),
        // meta and Up: M-Up.
        (b"\x1b\x1b[A", vec![esc(), plain(KeyCode::Up)]),
        (b"\x1b\x1bOA", vec![esc(), plain(KeyCode::Up)]),
        // Three Escs, then `x`: Emacs 31.1 reads `[27 27 27]` (keyboard-escape-quit), then a plain `x`.
        (b"\x1b\x1b\x1bx", vec![esc(), esc(), esc(), ch('x')]),
        // A single ESC before a key is unchanged: Alt-x, which feed_emacs reads as M-x too.
        (b"\x1bx", vec![alt(KeyCode::Char('x'))]),
        (b"\x1b[A", vec![plain(KeyCode::Up)]),
    ];
    let mut wrong = Vec::new();
    for (reader, cases) in [(Reader::Other, other), (Reader::EmacsEditing, emacs)] {
        for (input, want) in cases {
            let got = as_reader(input, reader);
            if &got != want {
                wrong.push(format!("{reader:?} {input:?}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // crossterm: one Esc, the second ESC dropped, the rest as typed.
    assert_eq!(
        pristine_events(b"\x1b\x1b[A"),
        vec![esc(), ch('['), ch('A')]
    );
}

/// The events and replies of `bytes` for `reader` and `queries`, fed whole, then `expire()`.
fn as_set(bytes: &[u8], reader: Reader, queries: Queries) -> (Vec<Event>, Vec<Reply>) {
    let mut d = Decoder::new();
    d.set_reader(reader);
    d.set_queries(queries);
    d.feed(bytes);
    d.expire();
    (
        drain(&mut d),
        std::iter::from_fn(|| d.pop_reply()).collect(),
    )
}

/// P7 and #1789: `ESC` before an escape that is no pressed key. The `ESC` is never lost and a paste never runs as
/// keys: a mouse event takes Alt (termkey, `<M-LeftMouse>`); a paste, focus, a resize, a key release or a reply
/// comes after a plain Esc (termkey, `termkey.c:930-939`).
#[test]
fn p7_esc_before_an_event_that_is_no_key_is_kept() {
    use crossterm::event::{KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
    let esc = || plain(KeyCode::Esc);
    let alt_mouse = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 9,
        row: 4,
        modifiers: KeyModifiers::ALT,
    });
    let release = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('a'),
        KeyModifiers::empty(),
        KeyEventKind::Release,
    ));
    let paste = |t: &str| Event::Paste(t.to_owned());
    let other: Vec<(&[u8], Vec<Event>)> = vec![
        (b"\x1b\x1b[200~dd\x1b[201~", vec![esc(), paste("dd")]),
        // A paste whose end never comes is still a paste, after the Esc: none of it runs as keys.
        (b"\x1b\x1b[200~dd:q!\r", vec![esc(), paste("dd:q!\r")]),
        (
            b"\x1b\x1b\x1b[200~x\x1b[201~",
            vec![alt(KeyCode::Esc), paste("x")],
        ),
        (b"\x1b\x1b[<0;10;5M", vec![alt_mouse.clone()]),
        (b"\x1b\x1b[I", vec![esc(), Event::FocusGained]),
        (
            b"\x1b\x1b[48;24;80;0;0t",
            vec![esc(), Event::Resize(80, 24)],
        ),
        (b"\x1b\x1b[97;1:3u", vec![esc(), release]),
        (
            b"\x1b\x1b[1;5R",
            vec![key(
                KeyCode::F(3),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            )],
        ),
    ];
    let mut wrong = Vec::new();
    for (input, want) in &other {
        let got = as_set(input, Reader::Other, NO_QUERY).0;
        if format!("{got:?}") != format!("{want:?}") {
            wrong.push(format!("Other {input:?}: {got:?}"));
        }
    }
    let emacs: Vec<(&[u8], Vec<Event>)> = vec![
        (b"\x1b\x1b[200~dd\x1b[201~", vec![esc(), paste("dd")]),
        (b"\x1b\x1b[I", vec![esc(), Event::FocusGained]),
    ];
    for (input, want) in &emacs {
        let got = as_set(input, Reader::EmacsEditing, NO_QUERY).0;
        if format!("{got:?}") != format!("{want:?}") {
            wrong.push(format!("Emacs {input:?}: {got:?}"));
        }
    }
    // A reply behind a held ESC, both readers: the Esc, then the reply.
    for reader in [Reader::Other, Reader::EmacsEditing] {
        for (input, reply) in [
            (
                &b"\x1b\x1bP1+r\x1b\\"[..],
                Reply::String {
                    kind: StringKind::Dcs,
                    body: b"1+r".to_vec(),
                },
            ),
            (
                b"\x1b\x1b[?2004;2$y",
                Reply::Mode {
                    mode: 2004,
                    state: 2,
                },
            ),
        ] {
            let got = as_set(input, reader, STRING_QUERY);
            if got != (vec![esc()], vec![reply.clone()]) {
                wrong.push(format!("{reader:?} {input:?}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // crossterm: the second ESC is dropped and the paste runs as keys.
    assert_eq!(
        pristine_events(b"\x1b\x1b[200~dd\x1b[201~"),
        vec![
            esc(),
            ch('['),
            ch('2'),
            ch('0'),
            ch('0'),
            ch('~'),
            ch('d'),
            ch('d')
        ]
    );
}
