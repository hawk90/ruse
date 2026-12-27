//! The proptests that gate the PR (RFC-0030 Tests, "Slice 1"): any split of the input, then `expire()`, gives
//! the events and replies of the whole input, then `expire()`; nothing panics; the held bytes stay bounded; and
//! `expire()` always leaves nothing held. Then the semantic properties: paste text never comes out as keys, and
//! an `ESC` before an escape is never lost.

use super::*;
use proptest::prelude::*;

/// Inputs built from the pieces terminals send (and their prefixes and junk), so splits land inside sequences.
fn arb_input() -> impl Strategy<Value = Vec<u8>> {
    let pieces: Vec<&'static [u8]> = vec![
        b"\x1b",
        b"\x1b[",
        b"\x1bO",
        b"[",
        b"O",
        b"A",
        b"x",
        b"\r",
        b"\x7f",
        b"\x1b[A",
        b"\x1b[1;5C",
        b"\x1b[3~",
        b"\x1b[200~",
        b"\x1b[201~",
        b"\x1b[27;5;105~",
        b"\x1b[27;6;65~",
        b"\x1b[27;2;97~",
        b"\x1b[27;4;65~",
        b"\x1b[27;5;65~",
        b"\x1b[105;5u",
        b"\x1b[48;24;80;480;800t",
        b"\x1b[1;5R",
        b"\x1b[12;40R",
        b"\x1b[?62;4c",
        b"\x1b[?1u",
        b"\x1b[?2004;2$y",
        b"\x1bP1+r544e\x1b\\",
        b"\x1b]11;rgb:0/0/0\x07",
        b"\x1b_Gi=1;OK\x1b\\",
        b"\x1bP",
        b"\x1b]",
        b"\x1b\\",
        b"\x1b[<0;10;5M",
        b"\x1b[M #!",
        // An X10 prefix alone: it holds the next three bytes raw, escapes included (#2703).
        b"\x1b[M",
        b"\x1b[32;10;5M",
        b"\x1b[97;1:2u",
        b"\x1b[97;1:3u",
        b"\x1b[<0;10x",
        b"\x1b[I",
        "한".as_bytes(),
        b"\xed\x95",
        b"\xff",
    ];
    let piece = prop_oneof![
        3 => proptest::sample::select(pieces).prop_map(<[u8]>::to_vec),
        1 => proptest::collection::vec(any::<u8>(), 0..4),
        1 => proptest::collection::vec(0x20u8..0x7f, 0..4),
    ];
    proptest::collection::vec(piece, 0..16).prop_map(|v| v.concat())
}

fn arb_setting() -> impl Strategy<Value = (Reader, Queries)> {
    (any::<bool>(), 0u8..3, 0u8..8).prop_map(|(emacs, q, strings)| {
        let reader = if emacs {
            Reader::EmacsEditing
        } else {
            Reader::Other
        };
        let queries = Queries {
            any: q > 0,
            cursor_position: q > 1,
            dcs: strings & 1 != 0,
            osc: strings & 2 != 0,
            apc: strings & 4 != 0,
        };
        (reader, queries)
    })
}

/// Cut `input` at `cuts` (indices, any order).
fn cut<'a>(input: &'a [u8], cuts: &[prop::sample::Index]) -> Vec<&'a [u8]> {
    let mut at: Vec<usize> = cuts.iter().map(|i| i.index(input.len() + 1)).collect();
    at.sort_unstable();
    let mut chunks = Vec::new();
    let mut from = 0;
    for &i in &at {
        chunks.push(&input[from..i]);
        from = i;
    }
    chunks.push(&input[from..]);
    chunks
}

/// Complete keys only, so the decoder holds nothing after each: the context around a semantic case.
fn arb_keys() -> impl Strategy<Value = Vec<u8>> {
    let keys: Vec<&'static [u8]> = vec![
        b"a",
        b"Z",
        b"\r",
        b"\x1b[A",
        b"\x1bx",
        b"\x1b[1;5C",
        b"\x1b[97;5u",
        b"\x1b[3~",
        "한".as_bytes(),
    ];
    proptest::collection::vec(proptest::sample::select(keys), 0..4).prop_map(|v| v.concat())
}

/// The `ESC`s an event stands for: Esc is one, Alt-Esc two (Alt does not stack, P7), a mouse event with Alt one.
fn escs_in(events: &[Event]) -> usize {
    events
        .iter()
        .map(|e| match e {
            Event::Key(k) if k.code == KeyCode::Esc => {
                1 + usize::from(k.modifiers.contains(KeyModifiers::ALT))
            }
            Event::Mouse(m) if m.modifiers.contains(KeyModifiers::ALT) => 1,
            _ => 0,
        })
        .sum()
}

/// Feed `chunks` to a decoder with `setting`, then `expire()`: its events and replies.
fn run(chunks: &[&[u8]], (reader, queries): (Reader, Queries)) -> (Vec<Event>, Vec<Reply>) {
    let mut d = Decoder::new();
    d.set_reader(reader);
    d.set_queries(queries);
    for c in chunks {
        d.feed(c);
    }
    d.expire();
    assert_eq!(d.pending(), Pending::None, "expire leaves nothing held");
    (
        drain(&mut d),
        std::iter::from_fn(|| d.pop_reply()).collect(),
    )
}

proptest! {
    #![proptest_config(crate::test_cases(1024))]

    /// The PR gate: a split never changes what is decoded (the decoder holds no clock and no read boundary).
    #[test]
    fn any_split_then_expire_decodes_as_the_whole(
        input in arb_input(),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..6),
        setting in arb_setting(),
    ) {
        let whole = run(&[&input], setting);
        prop_assert_eq!(run(&cut(&input, &cuts), setting), whole);
    }

    /// Every byte on its own, the worst split, with the decoder's state checked after each.
    #[test]
    fn byte_at_a_time_decodes_as_the_whole_and_stays_bounded(
        input in arb_input(),
        setting in arb_setting(),
    ) {
        let whole = run(&[&input], setting);
        let bytes: Vec<&[u8]> = input.chunks(1).collect();
        prop_assert_eq!(run(&bytes, setting), whole);
        let mut d = Decoder::with_limits(12, 16);
        d.set_reader(setting.0);
        d.set_queries(setting.1);
        for b in &bytes {
            d.feed(b);
            prop_assert!(d.held_len() <= 12.max(PASTE_START.len() + 16), "held {}", d.held_len());
        }
    }

    /// Arbitrary bytes, never a panic, and the bound holds (the fuzz target's contract, as a proptest).
    #[test]
    fn arbitrary_bytes_never_panic_and_stay_bounded(
        input in proptest::collection::vec(any::<u8>(), 0..512),
        setting in arb_setting(),
    ) {
        let mut d = Decoder::with_limits(8, 8);
        d.set_reader(setting.0);
        d.set_queries(setting.1);
        for b in input.chunks(7) {
            d.feed(b);
            prop_assert!(d.held_len() <= PASTE_START.len() + 8);
            while d.pop().is_some() {}
            while d.pop_reply().is_some() {}
        }
        d.expire();
        prop_assert_eq!(d.pending(), Pending::None);
    }
}

proptest! {
    #![proptest_config(crate::test_cases(1024))]

    /// P1 (N1): with Shift held, xterm sends a letter's codepoint shifted (65) and tmux unshifted (97); under
    /// any other modifiers both are one key, the same key, and with Ctrl the kitty path's `CSI 97 ; m u`.
    #[test]
    fn a_shifted_letter_is_one_key_whichever_case_the_terminal_sends(
        bits in 0u8..16,
        letter in b'a'..=b'z',
    ) {
        let mask = (bits | 1) + 1;
        let exact = |events: Vec<Event>| format!("{events:?}");
        let lower = decode(format!("\x1b[27;{mask};{letter}~").as_bytes());
        let upper = decode(format!("\x1b[27;{mask};{}~", letter.to_ascii_uppercase()).as_bytes());
        prop_assert_eq!(lower.len(), 1);
        prop_assert_eq!(exact(lower.clone()), exact(upper));
        if bits & 4 != 0 {
            let kitty = decode(format!("\x1b[{letter};{mask}u").as_bytes());
            prop_assert_eq!(exact(lower), exact(kitty));
        }
    }

    /// The reader and the queries change between reads (the session sets them before each wait): a split inside
    /// a segment still never changes what is decoded.
    #[test]
    fn a_split_with_settings_changing_between_segments_decodes_as_the_whole(
        segments in proptest::collection::vec((arb_input(), arb_setting()), 1..4),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..4),
    ) {
        let decode = |split: bool| {
            let mut d = Decoder::new();
            for (bytes, (reader, queries)) in &segments {
                d.set_reader(*reader);
                d.set_queries(*queries);
                let chunks = if split { cut(bytes, &cuts) } else { vec![&bytes[..]] };
                for c in chunks {
                    d.feed(c);
                }
            }
            d.expire();
            let events = drain(&mut d);
            let replies: Vec<Reply> = std::iter::from_fn(|| d.pop_reply()).collect();
            (format!("{events:?}"), replies)
        };
        prop_assert_eq!(decode(true), decode(false));
    }

    /// #1789 and P7: a bracketed paste, after any keys and any run of `ESC`s, split anywhere, under any reader and
    /// query state, is one paste of its exact text: none of it comes out as keys, and every `ESC` before it is
    /// still there (as Esc or Alt-Esc), complete or cut by the deadline.
    #[test]
    fn paste_text_never_runs_as_keys_and_no_esc_is_lost(
        before in arb_keys(),
        escs in 0usize..5,
        text in proptest::collection::vec(any::<u8>().prop_filter("no ESC", |b| *b != 0x1b), 0..48),
        closed in any::<bool>(),
        after in arb_keys(),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..5),
        setting in arb_setting(),
    ) {
        let mut input = before.clone();
        input.extend(std::iter::repeat_n(0x1b, escs));
        input.extend_from_slice(PASTE_START);
        input.extend_from_slice(&text);
        if closed {
            input.extend_from_slice(PASTE_END);
            input.extend_from_slice(&after);
        }
        let (events, _) = run(&cut(&input, &cuts), setting);
        let (lead, _) = run(&[&before], setting);
        let pastes: Vec<usize> =
            (0..events.len()).filter(|&i| matches!(events[i], Event::Paste(_))).collect();
        prop_assert_eq!(pastes.len(), 1, "{:?}", events);
        let at = pastes[0];
        prop_assert_eq!(&events[at], &Event::Paste(String::from_utf8_lossy(&text).into_owned()));
        prop_assert_eq!(format!("{:?}", &events[..lead.len()]), format!("{lead:?}"));
        let between = &events[lead.len()..at];
        prop_assert!(between.iter().all(|e| matches!(e, Event::Key(k) if k.code == KeyCode::Esc)), "{:?}", between);
        prop_assert_eq!(escs_in(between), escs, "{:?}", events);
        if closed {
            let (tail, _) = run(&[&after], setting);
            prop_assert_eq!(format!("{:?}", &events[at + 1..]), format!("{tail:?}"));
        }
    }

    /// P7: a run of `ESC`s before a mouse report, focus or a resize: the event itself, and every `ESC` kept.
    #[test]
    fn no_esc_before_an_event_that_is_no_key_is_lost(
        escs in 0usize..5,
        which in 0usize..4,
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..4),
        setting in arb_setting(),
    ) {
        let seqs: [&[u8]; 4] =
            [b"\x1b[<0;10;5M", b"\x1b[I", b"\x1b[48;24;80;480;800t", b"\x1b[M #!"];
        let mut input = vec![0x1b; escs];
        input.extend_from_slice(seqs[which]);
        let (events, _) = run(&cut(&input, &cuts), setting);
        prop_assert_eq!(escs_in(&events), escs, "{:?}", events);
        let last = events.last().expect("the event");
        let ok = match which {
            0 | 3 => matches!(last, Event::Mouse(_)),
            1 => *last == Event::FocusGained,
            _ => *last == Event::Resize(80, 24),
        };
        prop_assert!(ok, "{:?}", events);
        prop_assert!(events[..events.len() - 1].iter().all(|e| matches!(e, Event::Key(k) if k.code == KeyCode::Esc)));
    }
}

/// A lone paste end code is no paste and no key text: it is dropped alone, and the key after it kept.
#[test]
fn a_lone_paste_end_is_dropped_alone() {
    assert_eq!(decode(b"\x1b[201~x"), vec![ch('x')]);
}

/// A sequence of thousands of `ESC`s is held without recursion (P7's merge is iterative) and stays bounded.
#[test]
fn a_long_run_of_escs_does_not_recurse() {
    for reader in [Reader::Other, Reader::EmacsEditing] {
        let mut d = Decoder::new();
        d.set_reader(reader);
        d.feed(&vec![0x1b; 200_000]);
        assert!(d.held_len() <= MAX_HELD);
        d.feed(b"[A");
        d.expire();
        assert_eq!(d.pending(), Pending::None);
    }
}
