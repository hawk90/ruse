//! A counted insert (`{N}ix<Esc>`, #1123) on the real key path. Each edit copies the buffer, so applying
//! the repetitions one character at a time was quadratic in N; they are now spliced in doubling chunks
//! (capped at 64 KiB, see `run_repeat`), so the cost grows linearly up to the cap.
//!
//! `nonliteral` (#2058): a body that is not plain text (`<C-r>` of an empty register) replays key by key
//! on one growing line. Each key once scanned that line a few times over (the insert's line bookkeeping,
//! the marks carried through the edit), so N repeats cost O(N^2); now a key costs its edit plus the
//! buffer copy.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use ruse_tui::headless::Headless;

fn bench_count_insert(c: &mut Criterion) {
    let mut g = c.benchmark_group("count_insert");
    g.sample_size(10);
    for n in [10_000u32, 100_000, 1_000_000] {
        let keys = format!("{n}ix<Esc>");
        g.bench_with_input(BenchmarkId::from_parameter(n), &keys, |b, keys| {
            b.iter(|| {
                let mut h = Headless::vim("a\n");
                h.keys(keys);
                h.cursor()
            })
        });
    }
    g.finish();
}

fn bench_count_insert_nonliteral(c: &mut Criterion) {
    let mut g = c.benchmark_group("count_insert_nonliteral");
    g.sample_size(10);
    for n in [1_000u32, 10_000] {
        let keys = format!("{n}ia<C-r>9b<Esc>");
        g.bench_with_input(BenchmarkId::from_parameter(n), &keys, |b, keys| {
            b.iter(|| {
                let mut h = Headless::vim("a\n");
                h.keys(keys);
                h.cursor()
            })
        });
    }
    g.finish();
}

criterion_group!(benches, bench_count_insert, bench_count_insert_nonliteral);
criterion_main!(benches);
