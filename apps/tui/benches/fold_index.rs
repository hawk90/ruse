//! A frame's fold questions over many closed folds (#841): the painter, the caret and the viewport ask per
//! line whether a closed fold hides it or starts on it. Walking the fold slice per line made a frame cost
//! the lines it spans times the folds; the per-frame [`FoldIndex`] answers each by bisection.
//!
//! The buffer is 20,000 lines of nested indented blocks (`foldmethod=indent`, about 5,000 folds), all
//! closed (`zM`). The frame steps through every line from the top, as the painter does when the folds
//! hide most of them. The index is built inside the measured loop, as render builds it once per frame.
//!
//! Measured on a dev laptop (bench profile): ~0.34 ms here, against ~62 ms for the same walk over the
//! fold slice (`folds::hidden` + `folds::closed_starting_at` per line), the cost before #841.

use criterion::{criterion_group, criterion_main, Criterion};
use ruse_tui::ui::window::folds::{self, FoldIndex};

const BLOCKS: usize = 2_500;

/// `BLOCKS` blocks of eight lines, nested three deep: about 20,000 lines and 5,000 indent folds.
fn source() -> Vec<u8> {
    "fn f() {\n    if a {\n        b();\n        c();\n    }\n    d();\n    e();\n}\n"
        .repeat(BLOCKS)
        .into_bytes()
}

fn bench_fold_index(c: &mut Criterion) {
    let mut fv = folds::compute_indent_folds(&source(), 4usize, 4);
    folds::apply_foldlevel(&mut fv, 0);
    let lines = BLOCKS * 8;
    let mut g = c.benchmark_group("fold_index");
    g.bench_function("frame_walk_20k_lines_closed_folds", |b| {
        b.iter(|| {
            let index = FoldIndex::new(&fv);
            (0..lines)
                .filter(|&l| !index.hidden(l) && index.closed_starting_at(l).is_some())
                .count()
        })
    });
    g.finish();
}

criterion_group!(benches, bench_fold_index);
criterion_main!(benches);
