//! The proptests that gate the PR (RFC-0030 Tests, "Slice 1"): any split of the input, then `expire()`, gives
//! the events and replies of the whole input, then `expire()`; nothing panics; the held bytes stay bounded; and
//! `expire()` always leaves nothing held.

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
    (any::<bool>(), 0u8..3).prop_map(|(emacs, q)| {
        let reader = if emacs {
            Reader::EmacsEditing
        } else {
            Reader::Other
        };
        let queries = Queries {
            any: q > 0,
            cursor_position: q > 1,
        };
        (reader, queries)
    })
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
        mut cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..6),
        setting in arb_setting(),
    ) {
        let whole = run(&[&input], setting);
        let mut at: Vec<usize> = cuts.drain(..).map(|i| i.index(input.len() + 1)).collect();
        at.sort_unstable();
        let mut chunks = Vec::new();
        let mut from = 0;
        for &i in &at {
            chunks.push(&input[from..i]);
            from = i;
        }
        chunks.push(&input[from..]);
        prop_assert_eq!(run(&chunks, setting), whole);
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
