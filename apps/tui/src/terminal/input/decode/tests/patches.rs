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

/// P1: `CSI 27 ; m ; c ~` is the key of `CSI c ; m u` (N1: a shifted letter folded to lowercase).
#[test]
fn p1_modify_other_keys_is_the_csi_u_key() {
    let ctrl = KeyModifiers::CONTROL;
    let cases: &[(&[u8], &[u8], Event)] = &[
        // xterm and tmux: C-i, C-m and C-[ apart from Tab, Enter and Esc (#1118).
        (
            b"\x1b[27;5;105~",
            b"\x1b[105;5u",
            key(KeyCode::Char('i'), ctrl),
        ),
        (
            b"\x1b[27;5;109~",
            b"\x1b[109;5u",
            key(KeyCode::Char('m'), ctrl),
        ),
        (
            b"\x1b[27;5;91~",
            b"\x1b[91;5u",
            key(KeyCode::Char('['), ctrl),
        ),
        (b"\x1b[27;5;13~", b"\x1b[13;5u", key(KeyCode::Enter, ctrl)),
        (b"\x1b[27;3;120~", b"\x1b[120;3u", alt(KeyCode::Char('x'))),
        (
            b"\x1b[27;5;32~",
            b"\x1b[32;5u",
            key(KeyCode::Char(' '), ctrl),
        ),
        (
            b"\x1b[27;2;9~",
            b"\x1b[9;2u",
            key(KeyCode::BackTab, KeyModifiers::SHIFT),
        ),
        // N1: xterm sends C-S-a as 65 (probed, XTerm(407)), tmux as 97; both are the kitty path's shape.
        (
            b"\x1b[27;6;65~",
            b"\x1b[97;6u",
            key(KeyCode::Char('a'), ctrl | KeyModifiers::SHIFT),
        ),
        (
            b"\x1b[27;6;97~",
            b"\x1b[97;6u",
            key(KeyCode::Char('a'), ctrl | KeyModifiers::SHIFT),
        ),
        // Not shifted: an uppercase codepoint stays as it is.
        (
            b"\x1b[27;5;65~",
            b"\x1b[65;5u",
            key(KeyCode::Char('A'), ctrl),
        ),
    ];
    for (input, csi_u, want) in cases {
        assert_eq!(decode(input), vec![want.clone()], "{input:?}");
        if *input != b"\x1b[27;6;65~" {
            assert_eq!(decode(csi_u), vec![want.clone()], "{csi_u:?}");
        }
        assert_eq!(pristine_events(input), vec![], "pristine drops {input:?}");
    }
    // Malformed: dropped alone, the next key kept.
    for bad in [
        &b"\x1b[27;5~x"[..],
        b"\x1b[27;5;105;1~x",
        b"\x1b[27~x",
        b"\x1b[27;5;;~x",
    ] {
        assert_eq!(decode(bad), vec![ch('x')], "{bad:?}");
    }
}

/// P2: `CSI 48 ; rows ; cols ; ph ; pw t` is `Resize(cols, rows)`; another `CSI … t` is dropped alone.
#[test]
fn p2_in_band_resize_is_a_resize() {
    let cases: &[(&[u8], Vec<Event>)] = &[
        (b"\x1b[48;24;80;480;800t", vec![Event::Resize(80, 24)]),
        (b"\x1b[48;50;132t", vec![Event::Resize(132, 50)]),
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
    d.set_queries(Queries {
        any: true,
        cursor_position: true,
    });
    d.feed(b"\x1b[1;5Rx");
    assert_eq!(
        drain(&mut d),
        vec![ch('x')],
        "a report while the query is out"
    );
    // Any other query out does not make it a report.
    d.set_queries(Queries {
        any: true,
        cursor_position: false,
    });
    d.feed(b"\x1b[1;5R");
    assert_eq!(drain(&mut d), vec![f3(KeyModifiers::CONTROL)]);
}
