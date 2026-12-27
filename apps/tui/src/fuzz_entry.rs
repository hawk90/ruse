//! Entry points for the coverage-guided fuzz targets in `fuzz/` (#920). Compiled only under `cargo fuzz`,
//! which builds every crate with `--cfg fuzzing`, so the crate-internal parsers (the terminal grid, the
//! LSP framing) can be fuzzed without widening the public surface of a normal build. Each function runs one
//! input and panics only on a real defect: the never-panic proptests in those modules state the same
//! contracts over generated input.

/// Child-process output into the terminal grid, with a resize taken from the first two bytes; the cursor
/// stays on the screen (`term_grid::tests::hostile_output_never_panics`).
#[cfg(unix)]
pub fn term_grid(data: &[u8]) {
    let (size, rest) = data.split_at(data.len().min(2));
    let rows = u16::from(size.first().copied().unwrap_or(24) % 40) + 1;
    let cols = u16::from(size.get(1).copied().unwrap_or(80) % 120) + 1;
    let mut g = crate::vterm::grid::Grid::new(rows, cols);
    let mut parser = crate::vterm::grid::ChunkParser::new();
    for chunk in rest.split(|&b| b == 0xFF) {
        parser.advance(&mut g, chunk);
        let (r, c) = g.size();
        let (cy, cx) = g.cursor();
        assert!(cy < r && cx < c, "cursor ({cy},{cx}) outside {r}x{c}");
        if chunk.len() == 1 {
            // A one-byte chunk resizes, so resizes meet every parser state.
            g.resize(
                u16::from(chunk[0] % 30) + 1,
                u16::from(chunk[0] / 2 % 90) + 1,
            );
        }
    }
}

/// A hostile language server's byte stream through the LSP frame reader: every read ends or makes
/// progress (`lsp::codec::tests::read_frame_never_panics_and_terminates`).
pub fn lsp_frames(data: &[u8]) {
    let mut cur = std::io::Cursor::new(data);
    for _ in 0..=data.len() + 1 {
        let before = cur.position();
        match crate::lsp::codec::read_frame(&mut cur) {
            Ok(Some(_)) => assert!(cur.position() > before, "a frame read made no progress"),
            Ok(None) | Err(_) => return,
        }
    }
    panic!("the frame reader did not reach EOF");
}

/// Terminal input bytes through ruse's decoder (RFC-0030 R2, #2667): the first byte picks the reader and the
/// queries out (bit 1 the Emacs editing reader, 2 any, 4 a cursor-position query, 8 dcs, 16 osc, 32 apc; a seed
/// holding a string reply sets its kind, `tools/tests/test_fuzz_corpus.py`), the second the read size; the rest is fed in reads of that size. Nothing panics, the held
/// bytes stay bounded, `expire()` leaves nothing held, and the split gives what the whole input gives
/// (`terminal::input::decode` proptests state the same).
#[cfg(unix)]
pub fn tty_decode(data: &[u8]) {
    use crate::platform::terminal::decode::{
        Decoder, Pending, Queries, Reader, MAX_HELD, MAX_PASTE,
    };
    let (head, rest) = data.split_at(data.len().min(2));
    let flags = head.first().copied().unwrap_or(0);
    let read = usize::from(head.get(1).copied().unwrap_or(0)) + 1;
    let decoder = || {
        let mut d = Decoder::new();
        d.set_reader(if flags & 1 == 0 {
            Reader::Other
        } else {
            Reader::EmacsEditing
        });
        d.set_queries(Queries {
            any: flags & 2 != 0,
            cursor_position: flags & 4 != 0,
            dcs: flags & 8 != 0,
            osc: flags & 16 != 0,
            apc: flags & 32 != 0,
        });
        d
    };
    let drain = |d: &mut Decoder| {
        let events: Vec<_> = std::iter::from_fn(|| d.pop()).collect();
        let replies: Vec<_> = std::iter::from_fn(|| d.pop_reply()).collect();
        (events, replies)
    };
    let mut split = decoder();
    let mut got = (Vec::new(), Vec::new());
    for chunk in rest.chunks(read) {
        split.feed(chunk);
        assert!(split.held_len() <= MAX_HELD.max(6 + MAX_PASTE), "unbounded");
        let (e, r) = drain(&mut split);
        got.0.extend(e);
        got.1.extend(r);
    }
    split.expire();
    assert_eq!(split.pending(), Pending::None, "expire left a partial");
    let (e, r) = drain(&mut split);
    got.0.extend(e);
    got.1.extend(r);
    let mut whole = decoder();
    whole.feed(rest);
    whole.expire();
    assert_eq!(got, drain(&mut whole), "a split changed the decoding");
}
