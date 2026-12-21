//! LSP position mapping on a large buffer (#1935): a `publishDiagnostics` with many entries maps two
//! positions per diagnostic on the main thread. Through the line starts the core snapshot carries
//! ([`LineStarts`], D-080) each position costs O(line), so 20,000 diagnostics on a ~1.6 MB file stay far
//! from the O(N x file) cost of decoding to the end of the file per position.
//!
//! Measured on a dev laptop: ~1.6 ms here, against ~5.7 s for the same positions through the one-shot
//! `lsp_pos_to_byte` (a scan to the line start per call), which is why reply handlers index first.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the bench snapshots a bare Document it makes; nothing replaces a buffer's text"
)]

use criterion::{criterion_group, criterion_main, Criterion};

// The LSP model is crate-private in `ruse-tui`; the module is self-contained, so the bench compiles it in
// (its unit tests are not built here, hence the unused test import).
#[allow(dead_code, unused_imports)]
#[path = "../src/lsp/model.rs"]
mod model;

use model::LineStarts;

const LINES: usize = 40_000;
const DIAGS: usize = 20_000;

/// ~1.6 MB: `LINES` lines of 40 bytes.
fn source() -> Vec<u8> {
    "    let value = compute(x, y) + offset;\n"
        .repeat(LINES)
        .into_bytes()
}

/// `DIAGS` `(line, character)` positions spread over the whole buffer.
fn positions() -> Vec<(u32, u32)> {
    (0..DIAGS)
        .map(|i| (((i * 7919) % LINES) as u32, (i % 40) as u32))
        .collect()
}

fn bench_lsp_pos(c: &mut Criterion) {
    let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, source()).snapshot();
    let pos = positions();
    let mut g = c.benchmark_group("lsp_pos");
    g.bench_function("indexed_20k_on_1_6mb", |b| {
        b.iter(|| {
            let lines = LineStarts::new(&snap);
            pos.iter()
                .map(|&(l, ch)| lines.lsp_pos_to_byte(l, ch))
                .sum::<usize>()
        })
    });
    g.finish();
}

criterion_group!(benches, bench_lsp_pos);
criterion_main!(benches);
