//! Baseline bench #1 (D-042): the per-keystroke buffer cost — `EditList::apply_to` (a full `Vec` copy) +
//! `Arc::from` (a second copy) + `rebuild_index` — across document sizes. Pairs with `highlight_parse` (#2)
//! to test the hypothesis that at daily-driver sizes the re-parse (#2), not the buffer copy (#1), dominates.
//!
//! `iter_batched` rebuilds a fresh `Document` per iteration (setup is untimed) because `apply` mutates the
//! document and consumes a revision, so a batch cannot be reused.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the bench measures `Document::apply` itself"
)]

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use ruse_core::{Document, DocumentId, Edit, EditList, Transaction, TransactionOrigin};

fn source(lines: usize) -> Vec<u8> {
    // A representative code-ish line, repeated. Content is irrelevant to #1 (byte copy + newline scan).
    let line = b"    let value = compute(x, y) + offset;\n";
    let mut v = Vec::with_capacity(lines * line.len());
    for _ in 0..lines {
        v.extend_from_slice(line);
    }
    v
}

fn bench_apply(c: &mut Criterion) {
    let mut g = c.benchmark_group("edit_apply");
    for &n in &[100usize, 1_000, 10_000, 100_000] {
        let bytes = source(n);
        let mid = bytes.len() / 2;
        g.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, _| {
            b.iter_batched(
                || Document::new(DocumentId::FIRST, bytes.clone()),
                |mut doc| {
                    let txn = Transaction::new(
                        doc.revision(),
                        EditList::new(vec![Edit::insert(ruse_core::BytePos(mid), b"x".to_vec())])
                            .expect("single insert is valid"),
                        TransactionOrigin::UserInput,
                    );
                    doc.apply(txn).expect("in-range insert applies");
                    doc
                },
                BatchSize::SmallInput,
            );
        });
    }
    g.finish();
}

/// One typed byte per iteration (`r`: one byte replaced, so the size stays put) on a document that lives
/// across iterations, so every apply after the first 256 runs with a full revision ring (RFC-0051): the
/// steady per-keystroke cost, at the sizes RFC-0051 measured (40-byte lines: 108 KB, 1.4 MB, 14.5 MB).
fn bench_apply_steady(c: &mut Criterion) {
    let mut g = c.benchmark_group("edit_apply_steady");
    g.sample_size(30);
    for &(label, n) in &[
        ("108KB", 2_700usize),
        ("1.4MB", 35_000),
        ("14.5MB", 362_500),
    ] {
        let bytes = source(n);
        let mid = bytes.len() / 2;
        let mut doc = Document::new(DocumentId::FIRST, bytes);
        g.bench_function(BenchmarkId::from_parameter(label), |b| {
            b.iter(|| {
                let txn = Transaction::new(
                    doc.revision(),
                    EditList::new(vec![Edit::replace(
                        ruse_core::BytePos(mid),
                        1,
                        b"x".to_vec(),
                    )])
                    .expect("single replace is valid"),
                    TransactionOrigin::UserInput,
                );
                doc.apply(txn).expect("in-range replace applies")
            });
        });
    }
    g.finish();
}

/// One list of many edits per iteration (`:s///g` over every 34th line of a 1.4 MB text: 1,000 one-byte
/// replaces, plus a 4 KiB insert and its delete on alternate rounds so the size stays put) on a document that
/// lives across iterations: the cost a committed list's copies add to an apply (#2568, #2569), which a
/// one-byte list hides in the noise.
fn bench_apply_many(c: &mut Criterion) {
    let mut g = c.benchmark_group("edit_apply_many");
    g.sample_size(30);
    let bytes = source(35_000);
    let line = 40;
    let mut doc = Document::new(DocumentId::FIRST, bytes);
    let _ = doc.line_starts();
    let mut round = 0usize;
    g.bench_function("1000_edits", |b| {
        b.iter(|| {
            round += 1;
            let ch = if round.is_multiple_of(2) { b"x" } else { b"y" };
            let mut edits: Vec<Edit> = (0..1_000)
                .map(|i| Edit::replace(ruse_core::BytePos(i * 34 * line + 4), 1, ch.to_vec()))
                .collect();
            let end = 1_000 * 34 * line + 4;
            edits.push(if round.is_multiple_of(2) {
                Edit::insert(ruse_core::BytePos(end), vec![b'z'; 4096])
            } else {
                Edit::delete(ruse_core::BytePos(end), 4096.min(doc.len() - end))
            });
            let txn = Transaction::new(
                doc.revision(),
                EditList::new(edits).expect("disjoint replaces"),
                TransactionOrigin::UserInput,
            );
            doc.apply(txn).expect("in-range edits apply");
            // A frame reads the line index between keys.
            doc.line_starts().len()
        });
    });
    g.finish();
}

/// `u` then `CTRL-R` of one 1,000-edit change (as [`bench_apply_many`]) per iteration, on a document that
/// lives across iterations: an undo step hands its node's lists to the apply (#2569).
fn bench_undo_redo(c: &mut Criterion) {
    let mut g = c.benchmark_group("edit_undo_redo");
    g.sample_size(30);
    let bytes = source(35_000);
    let line = 40;
    let mut doc = Document::new(DocumentId::FIRST, bytes);
    let edits: Vec<Edit> = (0..1_000)
        .map(|i| Edit::replace(ruse_core::BytePos(i * 34 * line + 4), 1, b"x".to_vec()))
        .collect();
    let txn = Transaction::new(
        doc.revision(),
        EditList::new(edits).expect("disjoint replaces"),
        TransactionOrigin::UserInput,
    );
    doc.apply(txn).expect("in-range edits apply");
    g.bench_function("1000_edits", |b| {
        b.iter(|| {
            doc.undo().expect("one change to undo");
            let _ = doc.line_starts().len();
            doc.redo().expect("one change to redo");
            doc.line_starts().len()
        });
    });
    g.finish();
}

criterion_group!(
    benches,
    bench_apply,
    bench_apply_steady,
    bench_apply_many,
    bench_undo_redo
);
criterion_main!(benches);
