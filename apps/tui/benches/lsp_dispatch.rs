//! One large `publishDiagnostics` (RFC-0038 slice 2, #968; #2246): the scheduler takes a language server's
//! lane one message per slice and checks its 8 ms per-pass budget between slices, so one message's step on
//! the loop is what a pass overshoots the budget by; RFC-0038 § The latency bound allows ~2 ms. The message:
//! 10,000 diagnostics on a 10,000-line buffer, one per line. Since #2246 the loop's part is `dispatch`
//! (classify the parsed message, move its params out, take the snapshot) and later `apply` (store the
//! converted set, freeing the one it replaces); `convert` (read the params into typed values, map every
//! range to bytes) runs on the worker pool, and so does `drop` (freeing a message the pass let go: a
//! publish for another file, or an older one of the same buffer); `decode` (parse the frame's JSON) runs
//! on the reader thread. Before #2246 the loop ran `convert` and `drop` itself (~7 ms).

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use serde_json::Value;

const LINES: usize = 10_000;
const DIAGS: usize = 10_000;
/// The items of one large `textDocument/completion` reply (#2252).
const ITEMS: usize = 10_000;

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

/// A completion reply of `ITEMS` items, each shaped as rust-analyzer sends one (a text edit, sort and
/// filter text, resolve data).
fn completion_frame() -> String {
    let items: Vec<String> = (0..ITEMS)
        .map(|i| {
            format!(
                r#"{{"label":"compute_value_{i}","kind":3,"detail":"fn(x: i32, y: i32) -> i32","sortText":"ffff{i:05}","filterText":"compute_value_{i}","insertTextFormat":1,"textEdit":{{"range":{{"start":{{"line":12,"character":4}},"end":{{"line":12,"character":7}}}},"newText":"compute_value_{i}"}},"data":{{"position":{{"textDocument":{{"uri":"file:///src/main.rs"}},"position":{{"line":12,"character":7}}}},"imports":[],"version":3}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"jsonrpc":"2.0","id":42,"result":{{"isIncomplete":true,"items":[{}]}}}}"#,
        items.join(",")
    )
}

fn bench_lsp_dispatch(c: &mut Criterion) {
    let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, source()).snapshot();
    let body = frame();
    let msg: Value = serde_json::from_str(&body).expect("the frame parses");
    let job = ruse_tui::lsp_dispatch_diagnostics(msg.clone(), &snap).expect("a publish");
    let set = ruse_tui::lsp_convert_diagnostics(job).expect("the params parse");
    assert_eq!(set.diags().len(), DIAGS);
    let mut g = c.benchmark_group("lsp_dispatch");
    g.sample_size(20);
    // Each routine's output is freed outside the timing (criterion drops it after the batch): what the
    // loop hands on is the job, freed on the worker.
    g.bench_function("dispatch/10k_diags_on_10k_lines", |b| {
        b.iter_batched(
            || msg.clone(),
            |m| ruse_tui::lsp_dispatch_diagnostics(m, &snap),
            BatchSize::LargeInput,
        )
    });
    g.bench_function("apply/10k_diags", |b| {
        b.iter_batched(
            || (set.clone().into_diags(), set.clone().into_diags()),
            |(mut held, next)| {
                drop(std::mem::replace(&mut held, next)); // the set it replaces is freed here
                held
            },
            BatchSize::LargeInput,
        )
    });
    g.bench_function("convert/10k_diags_on_10k_lines", |b| {
        b.iter_batched(
            || ruse_tui::lsp_dispatch_diagnostics(msg.clone(), &snap).expect("a publish"),
            ruse_tui::lsp_convert_diagnostics,
            BatchSize::LargeInput,
        )
    });
    g.bench_function("drop/10k_diags", |b| {
        b.iter_batched(|| msg.clone(), drop, BatchSize::LargeInput)
    });
    g.bench_function("decode/10k_diags", |b| {
        b.iter(|| serde_json::from_str::<Value>(&body).map(|v| v.is_object()))
    });
    // A 10,000-item completion reply (#2252), all on the loop. `dispatch` is the reply's slice (classify
    // it, move its result out; what is left of the message is freed there); `parse` reads the result
    // into the menu's items after the drain, moving each item's JSON into the item; `drop` frees the
    // items (the ones the typed prefix filters out, or a menu the next reply replaces). Before #2252
    // `dispatch` cloned the result and freed the message (~15 ms), and `parse` cloned every item's JSON
    // and the result was freed after it.
    let reply: Value = serde_json::from_str(&completion_frame()).expect("the reply parses");
    let (_, result) = ruse_tui::lsp_dispatch_reply(reply.clone()).expect("a reply");
    let items = ruse_tui::lsp_parse_completion(result.clone());
    assert_eq!(items.len(), ITEMS);
    g.bench_function("dispatch/10k_completion", |b| {
        b.iter_batched(
            || reply.clone(),
            ruse_tui::lsp_dispatch_reply,
            BatchSize::LargeInput,
        )
    });
    g.bench_function("parse/10k_completion", |b| {
        b.iter_batched(
            || result.clone(),
            ruse_tui::lsp_parse_completion,
            BatchSize::LargeInput,
        )
    });
    g.bench_function("drop/10k_completion", |b| {
        b.iter_batched(|| items.clone(), drop, BatchSize::LargeInput)
    });
    g.finish();
}

criterion_group!(benches, bench_lsp_dispatch);
criterion_main!(benches);
