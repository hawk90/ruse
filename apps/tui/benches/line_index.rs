//! The line index the frame reads (D-042 win D; RFC-0039 slice 1, D-080) vs the O(buffer) `pos` scan it
//! replaces on the per-frame hot path. `line_math` measured that scan at 0.6–2.1 ms on a 100k-line buffer;
//! the cached lookups are O(log n)/O(1). A `LineIndex` holds the core's `DocumentSnapshot`, so its refresh
//! after an edit is the core carrying its line starts through the edit (`refresh`), not a rescan (`scan`,
//! paid only when no line starts were built before the change). `snapshot` is a second
//! `Document::snapshot()` at one revision: flat across sizes (a few `Arc` clones).

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the bench edits a bare Document to measure the line index after an edit"
)]

// The line index lives in the `ruse-tui` library, so this bench imports it rather than re-compiling the
// module via `#[path]` — the frontend-lib split made `ruse_tui::ui::window::line_index` reachable.
use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use ruse_core::{BytePos, Document, DocumentId, Edit, EditList, Transaction, TransactionOrigin};
use ruse_tui::ui::window::line_index::LineIndex;

fn source(lines: usize) -> Vec<u8> {
    "    let value = compute(x, y) + offset;\n"
        .repeat(lines)
        .into_bytes()
}

/// `n` lines whose line starts were built, then one 1-byte insert mid-file: the next read carries them.
fn edited(n: usize) -> Document {
    let mut d = Document::new(DocumentId::FIRST, source(n));
    let _ = d.line_starts();
    let list = EditList::new(vec![Edit::insert(BytePos(d.len() / 2), "x")]).expect("one edit");
    d.apply(Transaction::new(
        d.revision(),
        list,
        TransactionOrigin::UserInput,
    ))
    .expect("in range");
    d
}

fn bench_line_index(c: &mut Criterion) {
    let mut g = c.benchmark_group("line_index");
    for &n in &[1_000usize, 10_000, 100_000] {
        let doc = Document::new(DocumentId::FIRST, source(n));
        let idx = LineIndex::of(&doc);
        let end = doc.len();

        // Per-frame lookups against a warm index (revision unchanged): O(log n) / O(1).
        g.bench_with_input(BenchmarkId::new("line_of_end", n), &n, |b, _| {
            b.iter(|| idx.line_of(end))
        });
        g.bench_with_input(BenchmarkId::new("nth_line_start_last", n), &n, |b, &n| {
            b.iter(|| idx.nth_line_start(n))
        });
        // The cost paid ONCE per edit (a new revision), not per frame: the core carries the line starts
        // through a 1-byte insert.
        g.bench_with_input(BenchmarkId::new("refresh", n), &n, |b, &n| {
            b.iter_batched_ref(|| edited(n), |d| LineIndex::of(d), BatchSize::LargeInput)
        });
        // With no line starts built before the change (two transactions between frames): a full scan.
        g.bench_with_input(BenchmarkId::new("scan", n), &n, |b, &n| {
            b.iter_batched_ref(
                || Document::new(DocumentId::FIRST, source(n)),
                |d| LineIndex::of(d),
                BatchSize::LargeInput,
            )
        });
    }
    // A second snapshot at one revision, from 1 KB to 4 MB: flat.
    for (name, lines) in [("1kb", 25usize), ("64kb", 1_600), ("4mb", 100_000)] {
        let doc = Document::new(DocumentId::FIRST, source(lines));
        let _ = doc.snapshot();
        g.bench_function(BenchmarkId::new("snapshot", name), |b| {
            b.iter(|| doc.snapshot())
        });
    }
    g.finish();
}

criterion_group!(benches, bench_line_index);
criterion_main!(benches);
