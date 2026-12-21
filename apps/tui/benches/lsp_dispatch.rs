//! One large `publishDiagnostics` (RFC-0038 slice 2, #968; #2246): the scheduler takes a language server's
//! lane one message per slice and checks its 8 ms per-pass budget between slices, so one message's step on
//! the loop is what a pass overshoots the budget by; RFC-0038 § The latency bound allows ~2 ms. The message:
//! 10,000 diagnostics on a 10,000-line buffer, one per line. Since #2246 the loop's part is `dispatch`
//! (classify the parsed message, move its params out, take the snapshot) and later `apply` (store the
//! converted set, freeing the one it replaces); `convert` (read the params into typed values, map every
//! range to bytes) runs on the worker pool, and so does `drop` (freeing a message the pass let go: a
//! publish for another file, or an older one of the same buffer); `decode` (parse the frame's JSON) runs
//! on the reader thread. Before #2246 the loop ran `convert` and `drop` itself (~7 ms).
//!
//! `carry` (#2355) carries a converted set to a later text through the edit read from the two texts.
//! `remap` (#2253) maps a converted set's ranges again against a text: on the pool, and on the loop for a
//! remap that came back `Behind` twice, within `LOOP_REMAP_BYTES` of [`Converted::remap_cost`] per drain.
//! Its cost is the bytes of the lines its positions are on, each line once (one sorted walk per line,
//! #2354), so the long-line case is the bound's measure: a few diagnostics on one 1 MiB line.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the bench edits a bare Document to measure the diagnostics remap"
)]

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
    frame_at((0..DIAGS).map(|i| (i % LINES, 4)))
}

/// A frame body with one error at each `(line, character)`, over three characters.
fn frame_at(at: impl Iterator<Item = (usize, usize)>) -> String {
    let diags: Vec<String> = at
        .enumerate()
        .map(|(i, (line, c))| {
            let e = c + 3;
            format!(
                r#"{{"range":{{"start":{{"line":{line},"character":{c}}},"end":{{"line":{line},"character":{e}}}}},"severity":1,"source":"rustc","code":"E0308","message":"mismatched types: expected `i32`, found `&str` ({i})"}}"#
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
    g.bench_function("remap/10k_diags_on_10k_lines", |b| {
        b.iter_batched(
            || set.clone(),
            |mut s| {
                s.remap(&snap);
                s
            },
            BatchSize::LargeInput,
        )
    });
    // `carry` (#2355): a set mapped against one text carried to a later one, through the edit the two
    // texts' common prefix and suffix leave: on the pool, and on the loop within the same budget. A line
    // typed above every diagnostic: the diff reads the whole text (~400 KB), each diagnostic is carried.
    let typed = [b"// typed\n".as_slice(), &source()].concat();
    let later = ruse_core::Document::new(ruse_core::DocumentId::FIRST, typed).snapshot();
    g.bench_function("carry/10k_diags_on_10k_lines", |b| {
        b.iter_batched(
            || set.clone(),
            |mut s| {
                s.carry(&snap, &later, None);
                s
            },
            BatchSize::LargeInput,
        )
    });
    // RFC-0051: 16 one-byte transactions spread over the text (the first above every diagnostic, the
    // last below them), so every diagnostic is inside the span and replayed through 16 lists. The edits
    // are read with the later snapshot, as the carry's target rule reads them.
    let mut doc = ruse_core::Document::new(ruse_core::DocumentId::FIRST, source());
    let base = doc.snapshot();
    for i in 0..16usize {
        let at = ruse_core::BytePos(i * (LINES / 15) * 40);
        let list = ruse_core::EditList::new(vec![ruse_core::Edit::insert(at, b"x".to_vec())])
            .expect("one edit");
        let txn = ruse_core::Transaction::new(
            doc.revision(),
            list,
            ruse_core::TransactionOrigin::UserInput,
        );
        doc.apply(txn).expect("in range");
    }
    let (through, edits) = (doc.snapshot(), doc.edits_since(base.revision()));
    let edits = edits.expect("16 lists are kept");
    assert_eq!(edits.lists().len(), 16);
    let base_set = ruse_tui::lsp_convert_diagnostics(
        ruse_tui::lsp_dispatch_diagnostics(msg.clone(), &base).expect("a publish"),
    )
    .expect("the params parse");
    g.bench_function("carry/10k_diags_through_16_edits", |b| {
        b.iter_batched(
            || base_set.clone(),
            |mut s| {
                s.carry(&base, &through, Some(&edits));
                s
            },
            BatchSize::LargeInput,
        )
    });
    // 16 diagnostics on a 16 MiB text, a byte typed mid-text: the diff's cost per byte compared.
    let big_text = "    let value = compute(x, y) + offset;\n".repeat((16 << 20) / 40);
    let big = ruse_core::Document::new(ruse_core::DocumentId::FIRST, big_text.clone()).snapshot();
    let mut edited = big_text.into_bytes();
    edited.insert(edited.len() / 2, b'x');
    let big_later = ruse_core::Document::new(ruse_core::DocumentId::FIRST, edited).snapshot();
    let at = (0..16).map(|i| (i * 1000, 4));
    let big_msg: Value = serde_json::from_str(&frame_at(at)).expect("the frame parses");
    let big_job = ruse_tui::lsp_dispatch_diagnostics(big_msg, &big).expect("a publish");
    let big_set = ruse_tui::lsp_convert_diagnostics(big_job).expect("the params parse");
    g.bench_function("carry/16_diags_on_16mib", |b| {
        b.iter_batched(
            || big_set.clone(),
            |mut s| {
                s.carry(&big, &big_later, None);
                s
            },
            BatchSize::LargeInput,
        )
    });
    // 16 diagnostics on one 7 MiB line (a minified file), a byte typed mid-line: the diff reads the
    // shorter text once, whatever its lines. The snapped span a ranged didChange uses scans the lines it
    // touches: 20.8 ms here, against 0.57 ms for the whole carry (2026-12-14, load average ~210).
    let seven = "x".repeat(7 << 20);
    let seven_snap =
        ruse_core::Document::new(ruse_core::DocumentId::FIRST, seven.clone()).snapshot();
    let mut seven_typed = seven.into_bytes();
    seven_typed.insert(7 << 19, b'y');
    let seven_later =
        ruse_core::Document::new(ruse_core::DocumentId::FIRST, seven_typed).snapshot();
    let at = (0..16).map(|i| (0, i * ((7 << 20) / 16)));
    let seven_msg: Value = serde_json::from_str(&frame_at(at)).expect("the frame parses");
    let seven_job = ruse_tui::lsp_dispatch_diagnostics(seven_msg, &seven_snap).expect("a publish");
    let seven_set = ruse_tui::lsp_convert_diagnostics(seven_job).expect("the params parse");
    g.bench_function("carry/16_diags_on_one_7mib_line", |b| {
        b.iter_batched(
            || seven_set.clone(),
            |mut s| {
                s.carry(&seven_snap, &seven_later, None);
                s
            },
            BatchSize::LargeInput,
        )
    });
    // 16 diagnostics spread over one 1 MiB line: one walk along the line (#2354; 1 MiB by `remap_cost`,
    // which charges the line once). Before #2354 each position scanned the whole line: 32 MiB.
    let long =
        ruse_core::Document::new(ruse_core::DocumentId::FIRST, "x".repeat(1 << 20)).snapshot();
    let at = (0..16).map(|i| (0, i * (1 << 16)));
    let long_msg: Value = serde_json::from_str(&frame_at(at)).expect("the frame parses");
    let long_job = ruse_tui::lsp_dispatch_diagnostics(long_msg, &long).expect("a publish");
    let long_set = ruse_tui::lsp_convert_diagnostics(long_job).expect("the params parse");
    assert_eq!(long_set.remap_cost(&long), (1 << 20) + 16 * 16);
    assert_eq!(set.remap_cost(&snap), (40 + 2 * 8) * DIAGS);
    g.bench_function("remap/16_diags_on_1mib_line", |b| {
        b.iter_batched(
            || long_set.clone(),
            |mut s| {
                s.remap(&long);
                s
            },
            BatchSize::LargeInput,
        )
    });
    // 1,000 diagnostics spread over the same 1 MiB line (#2354: a minified file): the conversion's cost.
    let at = (0..1000).map(|i| (0, i * ((1 << 20) / 1000)));
    let many_long_msg: Value = serde_json::from_str(&frame_at(at)).expect("the frame parses");
    g.bench_function("convert/1k_diags_on_1mib_line", |b| {
        b.iter_batched(
            || ruse_tui::lsp_dispatch_diagnostics(many_long_msg.clone(), &long).expect("a publish"),
            ruse_tui::lsp_convert_diagnostics,
            BatchSize::LargeInput,
        )
    });
    // 100,000 diagnostics, one per two-byte line: the per-position cost, with next to no line to scan.
    let short =
        ruse_core::Document::new(ruse_core::DocumentId::FIRST, "x\n".repeat(100_000)).snapshot();
    let short_msg: Value =
        serde_json::from_str(&frame_at((0..100_000).map(|i| (i, 0)))).expect("the frame parses");
    let short_job = ruse_tui::lsp_dispatch_diagnostics(short_msg, &short).expect("a publish");
    let short_set = ruse_tui::lsp_convert_diagnostics(short_job).expect("the params parse");
    g.bench_function("remap/100k_diags_on_short_lines", |b| {
        b.iter_batched(
            || short_set.clone(),
            |mut s| {
                s.remap(&short);
                s
            },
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
    // Since #2353 `parse` and `drop` run on the pool; the loop's part of a reply is `dispatch`, then
    // `open`: the menu built on the read items and filtered by the typed prefix (`co` keeps them all;
    // the menu is freed outside the timing, as the pool frees it). `open/` with `compute_value_9` keeps
    // 1,111 of them.
    for prefix in ["co", "compute_value_9"] {
        g.bench_function(format!("open/10k_completion/{prefix}"), |b| {
            b.iter_batched(
                || items.clone(),
                |items| ruse_tui::lsp_open_completion_menu(items, prefix),
                BatchSize::LargeInput,
            )
        });
    }
    g.finish();
}

criterion_group!(benches, bench_lsp_dispatch);
criterion_main!(benches);
