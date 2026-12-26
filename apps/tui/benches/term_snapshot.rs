//! Terminal-Normal snapshot under output (#1898): while a terminal is shown outside Terminal mode, every
//! frame in which the grid changed takes a full snapshot of its scrollback and screen
//! (`Terminal::take_snapshot`) and replaces the read-only document with it (`Workspace::replace_snapshot`,
//! which rebuilds the document and its line index and moves the views). The grid is 24x80 with N styled
//! lines of output behind it (1,000, and 10,000, the default 'scrollback'). `snapshot/*` is the snapshot
//! alone; `refresh/*` is a whole refresh: the snapshot and the document replace on top of it.

#[cfg(unix)]
mod unix {
    use criterion::{criterion_group, BenchmarkId, Criterion};
    use ruse_core::Workspace;
    use ruse_tui::term_snapshot_text;
    use ruse_tui::vterm::grid::{ChunkParser, Grid};

    const ROWS: u16 = 24;
    const COLS: u16 = 80;

    /// A 24x80 grid fed `lines` lines of styled output, as a build log or `ls --color` would leave.
    fn grid(lines: usize) -> Grid {
        let mut g = Grid::new(ROWS, COLS);
        let mut p = ChunkParser::new();
        let mut out = Vec::new();
        for i in 0..lines {
            out.extend_from_slice(
                format!("\x1b[32m{i:>6}\x1b[0m compiling crate-{i} \x1b[1;34m(target/debug)\x1b[0m ok\r\n")
                    .as_bytes(),
            );
        }
        p.advance(&mut g, &out);
        g
    }

    fn bench_snapshot(c: &mut Criterion) {
        let mut g = c.benchmark_group("term_snapshot");
        g.sample_size(20);
        for lines in [1_000usize, 10_000] {
            let grid = grid(lines);
            g.bench_with_input(BenchmarkId::new("snapshot", lines), &grid, |b, grid| {
                b.iter(|| term_snapshot_text(grid));
            });
            let mut ws = Workspace::new(term_snapshot_text(&grid));
            ws.focused_doc_mut().set_modifiable(false);
            let id = ws.focused_buffer();
            g.bench_with_input(BenchmarkId::new("refresh", lines), &grid, |b, grid| {
                b.iter(|| ws.replace_snapshot(id, term_snapshot_text(grid), true, 0));
            });
        }
        g.finish();
    }

    criterion_group!(benches, bench_snapshot);
}

#[cfg(unix)]
criterion::criterion_main!(unix::benches);

#[cfg(not(unix))]
fn main() {}
