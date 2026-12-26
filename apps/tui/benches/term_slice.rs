//! The worst 256-byte PTY slices (RFC-0038 slice 1, #1870): the scheduler feeds a terminal one
//! `DRAIN_SLICE` of 256 bytes at a time and checks its 8 ms per-pass budget between slices, so a pass
//! overshoots the budget by at most one slice. Since #1807 a scroll copies no cell (`term_scroll`), so the
//! costly bytes are the ones that write many cells per byte: ED and EL fills, IL/DL inside a scroll region,
//! and SU/SD, and the whole-screen ones (DECALN, RIS, the alternate screen). Each case is one 256-byte slice
//! of one sequence repeated, fed to a full screen of text on a 50x200 and a 100x400 grid; the comment on
//! each says how many cells the bytes write. Since #2205 a slice also ends once its sequences wrote
//! `SLICE_CELLS` cells (`ChunkParser::advance_slice`, as the scheduler feeds it), so a case measures the
//! slice the scheduler takes from those bytes, not all 256 of them. `sgr_text` (colored text, an escape
//! sequence every few bytes, nothing bulk-written) measures what splitting a slice at each ESC costs.

#[cfg(unix)]
mod unix {
    use criterion::{criterion_group, BatchSize, Criterion};
    use ruse_tui::vterm::grid::{ChunkParser, Grid, SLICE_CELLS};

    /// The scheduler's slice (`term_buffer::DRAIN_SLICE`).
    const SLICE: usize = 256;

    /// `seq` repeated to fill one slice (whole sequences only).
    fn slice(seq: &[u8]) -> Vec<u8> {
        seq.repeat(SLICE / seq.len())
    }

    /// A `rows x cols` grid whose screen is full of text, then `setup` (a region, the cursor).
    fn full_grid(rows: u16, cols: u16, setup: &[u8]) -> (Grid, ChunkParser) {
        let mut g = Grid::new(rows, cols);
        let mut p = ChunkParser::new();
        let line = vec![b'x'; usize::from(cols)];
        for _ in 0..rows {
            p.advance(&mut g, &line);
        }
        p.advance(&mut g, setup);
        (g, p)
    }

    fn bench_slices(c: &mut Criterion) {
        let mut g = c.benchmark_group("term_slice");
        g.sample_size(20);
        for (rows, cols) in [(50u16, 200u16), (100, 400)] {
            // The region is rows 2..rows-1 (DECSTBM, which homes the cursor), the cursor on its top row,
            // so IL/DL move only the region.
            let region = format!("\x1b[2;{}r\x1b[2;1H", rows - 1).into_bytes();
            // (name, setup, the sequence a slice repeats).
            let cases: [(&str, &[u8], &[u8]); 12] = [
                // `y\n` on the last row: 128 scrolls a slice, the baseline from `term_scroll`.
                ("scroll", b"\x1b[999;1H", b"y\n"),
                // ED 2: the whole screen erased, 64 times a slice (64 x rows x cols cells).
                ("ed_all", b"\x1b[H", b"\x1b[2J"),
                // EL 2: the cursor's whole line erased, 64 times (64 x cols cells).
                ("el_line", b"\x1b[H", b"\x1b[2K"),
                // IL 99 at the region's top: every region row blank-filled, 51 times.
                ("il_region", &region, b"\x1b[99L"),
                // DL 99 at the region's top: as IL, pulling blank rows up.
                ("dl_region", &region, b"\x1b[99M"),
                // SU 99: the screen scrolled up by a screenful (into scrollback), 51 times.
                ("su", b"\x1b[H", b"\x1b[99S"),
                // SD 99: the screen scrolled down by a screenful (no scrollback), 51 times.
                ("sd", b"\x1b[H", b"\x1b[99T"),
                // DECALN: the screen filled with `E`, 85 times (a `String` allocated per cell).
                // REP: 400 copies of `y` (to the right margin), 36 times (a `String` per copy).
                ("decaln", b"", b"\x1b#8"),
                ("rep", b"\x1b[Hy", b"\r\x1b[400b"),
                // RIS: a fresh blank screen, 128 times.
                ("ris", b"", b"\x1bc"),
                // The alternate screen entered (a blank screen) and left (dropped), 16 times each.
                ("alt_screen", b"", b"\x1b[?1049h\x1b[?1049l"),
                // Colored text: 21 times `ESC[31m` `ab` `ESC[0m`, no bulk write.
                ("sgr_text", b"\x1b[H", b"\x1b[31mab\x1b[0m"),
            ];
            for (name, setup, seq) in cases {
                let bytes = slice(seq);
                g.bench_function(format!("{name}/{rows}x{cols}"), |b| {
                    b.iter_batched(
                        || full_grid(rows, cols, setup),
                        |(mut grid, mut p)| {
                            p.advance_slice(&mut grid, &bytes, SLICE_CELLS);
                            grid
                        },
                        BatchSize::LargeInput,
                    )
                });
            }
        }
        g.finish();
    }

    criterion_group!(benches, bench_slices);
}

#[cfg(unix)]
criterion::criterion_main!(unix::benches);

#[cfg(not(unix))]
fn main() {}
