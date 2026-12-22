//! #1670 (RFC-0026 slice 2): `/`, `?` and `3n` on a 100 MB buffer, to a match near the cursor and to one
//! at the other end of the buffer. Before #1670 every search ran the pattern over the whole buffer and collected every match
//! (`search_spans`), so `/alpha` cost the same 100 MB scan whether the match was one line away or at the
//! end. Now a search scans from the cursor line and stops at its first landing, so `near` costs a few
//! lines and `far` the distance to the other end.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: the test drives a bare EditorState with the core's apply_command"
)]

use criterion::{criterion_group, criterion_main, Criterion};
use ruse_core::{apply_command, BytePos, Command, EditorState, SearchOffset, SearchOp};

/// About 100 MB of 100-column lines (a `second` word on each) with `alpha` on lines 3, 5 and 7 and `omega` on the third line from
/// the end.
fn buffer() -> Vec<u8> {
    let mut line = "let value = compute(first, second) + other_thing; // a comment here ".repeat(2);
    line.truncate(99);
    line.push('\n');
    let lines = 100_000_000 / line.len();
    let mut b = Vec::with_capacity(lines * line.len() + 64);
    for i in 0..lines {
        match i {
            2 | 4 | 6 => b.extend_from_slice(b"an alpha line\n"),
            _ if i == lines - 3 => b.extend_from_slice(b"an omega line\n"),
            _ => b.extend_from_slice(line.as_bytes()),
        }
    }
    b
}

fn search(pattern: &str, count: u32, backward: bool) -> Command {
    Command::Search {
        op: SearchOp::Move,
        count,
        pattern: pattern.into(),
        backward,
        offset: SearchOffset::None,
    }
}

fn bench_search_large(c: &mut Criterion) {
    let mut g = c.benchmark_group("search_large");
    g.sample_size(10);
    let mut st = EditorState::new(buffer());
    let len = st.bytes().len();
    let mut case = |name: &str, from: usize, cmd: Command| {
        g.bench_function(name, |b| {
            b.iter(|| {
                st.set_cursor(BytePos(from));
                apply_command(&mut st, &cmd);
                st.cursor()
            })
        });
    };
    case("fwd_near", 0, search("alpha", 1, false));
    case("fwd_far", 0, search("omega", 1, false));
    case("count3_near", 0, search("alpha", 3, false));
    case("bwd_near", len - 1, search("omega", 1, true));
    case("bwd_far", len - 1, search("alpha", 1, true));
    // A pattern on every line: the whole-buffer scan also collected a million matches.
    case("dense_fwd", 0, search(r"\<second\>", 1, false));
    case("dense_bwd", len - 1, search(r"\<second\>", 1, true));
    g.finish();
}

criterion_group!(benches, bench_search_large);
criterion_main!(benches);
