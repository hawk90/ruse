//! The per-command cost of hidden Views (RFC-0040 P16, M1): `Workspace::apply` pins every other View of
//! the buffer it edits through (`lend`), so a View left behind by each `:bd` made every later command
//! slower (after 1,000 `:bd`, a motion took 278-427 µs instead of 0.8 µs). `remove_buffer` now takes the
//! replacement's hidden View back, so the number should match a fresh workspace's.
//!
//! `apply_after_bd_1000`: one `w` or `b` motion on a 100-line buffer, after 1,000 `add_buffer` +
//! `focus_buffer` + `remove_buffer` cycles.
//!
//! `apply_after_split_close_10000` (RFC-0040 M1s, slice 5): the same motion after 10,000 `split` +
//! `close_focused` cycles. The arenas kept a `None` hole per retired View and `lend` scanned them all
//! (8.5 µs instead of 0.8); the live-only arenas hold the one live View, so it should match a fresh
//! workspace's.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: the bench measures `Workspace::apply` itself, below the frontend's command path"
)]

use criterion::{criterion_group, criterion_main, Criterion};
use ruse_core::{Command, Motion, SplitDir, Workspace};

fn text() -> Vec<u8> {
    (0..100)
        .flat_map(|i| format!("word{i} other{i} third{i}\n").into_bytes())
        .collect()
}

/// Time one `w` or `b` motion (alternating) through `w` as `name`.
fn bench_motion(c: &mut Criterion, name: &str, mut w: Workspace) {
    let _ = w.take_lifecycle();
    let mut fwd = true;
    let mut g = c.benchmark_group("workspace");
    g.bench_function(name, |b| {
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

fn bench_apply_after_bd(c: &mut Criterion) {
    let mut w = Workspace::new(text());
    for _ in 0..1_000 {
        let b = w.add_buffer(b"b\n".to_vec(), None);
        w.focus_buffer(b);
        w.remove_buffer(b);
    }
    bench_motion(c, "apply_after_bd_1000", w);
}

fn bench_apply_after_split_close(c: &mut Criterion) {
    let mut w = Workspace::new(text());
    for _ in 0..10_000 {
        w.split(SplitDir::Horizontal);
        w.close_focused();
    }
    bench_motion(c, "apply_after_split_close_10000", w);
}

criterion_group!(benches, bench_apply_after_bd, bench_apply_after_split_close);
criterion_main!(benches);
