//! One large `publishDiagnostics` (RFC-0038 slice 2, #968): the scheduler takes a language server's lane one
//! message per slice and checks its 8 ms per-pass budget between slices, so one message's dispatch on the
//! loop is what a pass overshoots the budget by. Past ~2 ms a message's conversion moves to the worker pool
//! (RFC-0038 § The latency bound; #2246). The message: 10,000 diagnostics on a 10,000-line buffer, one per
//! line. `dispatch` is the loop's part (classify the parsed message, map every range to bytes);
//! `decode` is the reader thread's part (parse the frame's JSON), off the loop, for scale.

use criterion::{criterion_group, criterion_main, Criterion};
use serde_json::Value;

const LINES: usize = 10_000;
const DIAGS: usize = 10_000;

/// ~400 KB: `LINES` lines of 40 bytes.
fn source() -> Vec<u8> {
    "    let value = compute(x, y) + offset;\n"
        .repeat(LINES)
        .into_bytes()
}

/// The frame body: one error per line, over a word of it.
fn frame() -> String {
    let diags: Vec<String> = (0..DIAGS)
        .map(|i| {
            let line = i % LINES;
            format!(
                r#"{{"range":{{"start":{{"line":{line},"character":4}},"end":{{"line":{line},"character":7}}}},"severity":1,"source":"rustc","code":"E0308","message":"mismatched types: expected `i32`, found `&str` ({i})"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"file:///src/main.rs","version":3,"diagnostics":[{}]}}}}"#,
        diags.join(",")
    )
}

fn bench_lsp_dispatch(c: &mut Criterion) {
    let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, source()).snapshot();
    let empty = ruse_core::Document::new(ruse_core::DocumentId::FIRST, Vec::new()).snapshot();
    let body = frame();
    let msg: Value = serde_json::from_str(&body).expect("the frame parses");
    assert_eq!(ruse_tui::lsp_dispatch_diagnostics(&msg, &snap), DIAGS);
    let mut g = c.benchmark_group("lsp_dispatch");
    g.sample_size(20);
    g.bench_function("dispatch/10k_diags_on_10k_lines", |b| {
        b.iter(|| ruse_tui::lsp_dispatch_diagnostics(&msg, &snap))
    });
    // The same against an empty buffer: every position clamps at once, so this is the classify half
    // (the parsed message turned into the typed params), apart from the position mapping.
    g.bench_function("classify/10k_diags", |b| {
        b.iter(|| ruse_tui::lsp_dispatch_diagnostics(&msg, &empty))
    });
    g.bench_function("decode/10k_diags", |b| {
        b.iter(|| serde_json::from_str::<Value>(&body).map(|v| v.is_object()))
    });
    g.finish();
}

criterion_group!(benches, bench_lsp_dispatch);
criterion_main!(benches);
