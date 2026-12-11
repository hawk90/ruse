//! One edit key on a large buffer through the real key path (RFC-0042 slice 1, #2183): `Headless` runs
//! the event loop's frame work before every key. The buffer is 80-byte lines, the cursor on the middle
//! line, a 100x30 terminal, no highlighting (`.txt`). `x_u` is `x` then `u` (an edit, then its undo);
//! `type_bs` is a char typed in Insert mode, then `<BS>`. Each pair is two changes and two frames, and
//! leaves the text as it was.
//!
//! Before the slice each of those keys counted the newlines over the buffer several times (the frame's
//! line index, the fold follower, the line report, the change list, `U`, the undo replay); now a key costs
//! the flat buffer's one copy per change plus carrying the core's line index through it.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use ruse_tui::headless::Headless;

fn text(mb: usize) -> String {
    let lines = (mb << 20) / 80;
    (0..lines)
        .map(|i| {
            format!("{i:08} alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo\n")
        })
        .collect()
}

fn session(mb: usize) -> Headless {
    let mut h = Headless::vim_named_sized(&text(mb), "big.txt", 100, 30);
    h.keys(&format!("{}G", ((mb << 20) / 80) / 2));
    h
}

fn bench_large_edit(c: &mut Criterion) {
    let mut g = c.benchmark_group("large_edit");
    g.sample_size(20);
    for mb in [1usize, 10] {
        let mut h = session(mb);
        g.bench_function(BenchmarkId::new("x_u", format!("{mb}mb")), |b| {
            b.iter(|| h.keys("xu").cursor());
        });
        let mut h = session(mb);
        h.keys("i");
        g.bench_function(BenchmarkId::new("type_bs", format!("{mb}mb")), |b| {
            b.iter(|| h.keys("a<BS>").cursor());
        });
    }
    g.finish();
}

criterion_group!(benches, bench_large_edit);
criterion_main!(benches);
