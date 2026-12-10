//! The per-command cost of hidden Views (RFC-0040 P16, M1): `Workspace::apply` pins every other View of
//! the buffer it edits through (`lend`), so a View left behind by each `:bd` made every later command
//! slower (after 1,000 `:bd`, a motion took 278-427 µs instead of 0.8 µs). `remove_buffer` now takes the
//! replacement's hidden View back, so the number should match a fresh workspace's.
//!
//! `apply_after_bd_1000`: one `w` or `b` motion on a 100-line buffer, after 1,000 `add_buffer` +
//! `focus_buffer` + `remove_buffer` cycles.

use criterion::{criterion_group, criterion_main, Criterion};
use ruse_core::{Command, Motion, Workspace};

fn bench_apply_after_bd(c: &mut Criterion) {
    let text: Vec<u8> = (0..100)
        .flat_map(|i| format!("word{i} other{i} third{i}\n").into_bytes())
        .collect();
    let mut w = Workspace::new(text);
    for _ in 0..1_000 {
        let b = w.add_buffer(b"b\n".to_vec(), None);
        w.focus_buffer(b);
        w.remove_buffer(b);
    }
    let _ = w.take_lifecycle();
    let mut fwd = true;
    let mut g = c.benchmark_group("workspace");
    g.bench_function("apply_after_bd_1000", |b| {
        b.iter(|| {
            let m = if fwd {
                Motion::WordFwd
            } else {
                Motion::WordBack
            };
            fwd = !fwd;
            w.apply(&Command::Move(1, m))
        });
    });
    g.finish();
}

criterion_group!(benches, bench_apply_after_bd);
criterion_main!(benches);
