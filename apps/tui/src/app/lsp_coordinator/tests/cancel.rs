//! RFC-0038 slice 4 (#1021) against a recording server: a `sh` script that writes the replies given to it,
//! then records every message it reads. A superseded, dismissed, timed-out or wiped request is sent
//! `$/cancelRequest` with its id and forgotten, so its reply (a result, or a `RequestCancelled` error)
//! shows nothing and leaves nothing pending. The tests read what the server was sent, in order; no
//! assertion depends on timing.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ruse_core::Workspace;
use serde_json::{json, Value};

use crate::app::dispatch::Files;
use crate::app::lsp_coordinator::tests::fake_server;
use crate::app::lsp_coordinator::{LspCoordinator, LspKind, HANG_GUARD};
use crate::app::messages::Status;
use crate::lsp;

const KEY: &str = "rust-analyzer";

/// The messages the server read, in order.
fn sent(log: &std::path::Path) -> Vec<Value> {
    let bytes = std::fs::read(log).unwrap_or_default();
    let mut cur = std::io::Cursor::new(bytes);
    let mut out = Vec::new();
    while let Ok(Some(v)) = lsp::codec::read_frame(&mut cur) {
        out.push(v);
    }
    out
}

/// What the server read, as `(method, id)`: a request's own id, a `$/cancelRequest`'s target id.
fn trail(sent: &[Value]) -> Vec<(String, i64)> {
    sent.iter()
        .filter_map(|m| {
            let method = m.get("method")?.as_str()?.to_string();
            let id = m
                .get("id")
                .or_else(|| m.pointer("/params/id"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            Some((method, id))
        })
        .collect()
}

/// A completion superseded by the next, a hover superseded by the next and a completion dismissed by
/// leaving Insert mode are each sent `$/cancelRequest` with their id, before the request that replaced
/// them; a command past its deadline and the requests of a wiped buffer too. A reference request is never
/// superseded. The cancelled requests' replies, one a `RequestCancelled` error and one a result, show
/// nothing, reach no freshness count and log no failure.
#[test]
fn superseded_and_wiped_requests_are_cancelled_and_their_replies_dropped() {
    let dir = crate::TestDir::new("lsp-1021-cancel");
    let log = dir.join("in.log");
    let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let mut c = LspCoordinator::new(
        PathBuf::from("/nonexistent-ruse-exit"),
        crate::config::trust::Trusted::test(true),
    );
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    // `initialize` is request 1. The server cancels completion 2 and still answers hover 4, once it read
    // the definition request (6) sent after both; it records its input and keeps its stdout open, so it
    // has not ended.
    let cancelled = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32800,"message":"cancelled"}}"#;
    let late = r#"{"jsonrpc":"2.0","id":4,"result":{"contents":"stale"}}"#;
    let script = crate::FakeServer::logging(log.display())
        .after("textDocument/definition")
        .reply(cancelled)
        .reply(late)
        .idle();
    let rev = ws.focused().doc.revision();
    fake_server(&mut c, &mut sched, &script, doc, rev);
    // It answers no `initialize`: taken as past it, so the requests go at once (#2366).
    c.lsp.get_mut(KEY).unwrap().assume_ready();
    let complete = |c: &mut LspCoordinator| {
        c.send_at(
            KEY,
            "textDocument/completion",
            json!({}).into(),
            LspKind::Completion,
            doc,
            rev,
        )
    };
    let goto = LspKind::Goto {
        view: ws.focused_view(),
        cursor: ws.focused().view.cursor(),
    };
    let hover = |c: &mut LspCoordinator| {
        c.send(
            KEY,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        )
    };
    let refs = |c: &mut LspCoordinator| {
        c.send(
            KEY,
            "textDocument/references",
            json!({}).into(),
            LspKind::References,
            doc,
        )
    };
    // Every request below is sent after `t0`, so its own deadline (#2362) is at least `t0` + 10 s: the
    // passes and the expiry run on `t0`, and no stall between them retires one early (#2297).
    let t0 = Instant::now();
    assert_eq!(complete(&mut c), Some(2));
    c.completion_doc = Some(doc);
    c.completion_req = complete(&mut c);
    assert_eq!(c.completion_req, Some(3));
    assert_eq!(hover(&mut c), Some(4));
    assert_eq!(hover(&mut c), Some(5));
    assert_eq!(
        c.send(KEY, "textDocument/definition", json!({}).into(), goto, doc),
        Some(6)
    );
    assert_eq!(refs(&mut c), Some(7));
    assert_eq!(refs(&mut c), Some(8));
    let mut ids: Vec<i64> = c.pending.keys().map(|(_, rid)| *rid).collect();
    ids.sort_unstable();
    assert_eq!(ids, [3, 5, 6, 7, 8], "2 and 4 were superseded");
    assert_eq!(c.tasks().running().count(), 5);
    assert_eq!(c.tasks().ended(), (0, 2), "cancelled, not finished");

    // Both replies queued, then one pass takes them. The buffer is not in Insert mode, so the pass also
    // dismisses completion 3 (nvim's `Context:reset` on leaving Insert mode).
    let both = cancelled.len() + late.len();
    let begun = Instant::now();
    while c.queued(KEY).map(|q| q.0) != Some(both) {
        assert!(begun.elapsed() < HANG_GUARD, "the replies never queued");
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut status = Status::default();
    let files = Files::new();
    let snap = ws.focused().doc.snapshot();
    let mut pass = c.begin_pass(&ws, &files, &snap, t0, &mut status, &mut sched);
    c.take_all(&ws, &mut pass, &mut status);
    c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
    assert_eq!(
        status.text(),
        "",
        "a cancelled request's reply shows nothing"
    );
    assert!(
        c.hover_panel.is_none(),
        "the superseded hover's result is not shown"
    );
    assert!(c.completion.is_none() && c.completion_req.is_none());
    for consumer in ["lsp.completion", "lsp.hover"] {
        let n = c.counts(consumer);
        assert_eq!(
            (n.current, n.shown_behind, n.rebased, n.stale_dropped),
            (0, 0, 0, 0),
            "{consumer}: no reply reached the freshness rule"
        );
    }
    assert!(c.quiet_failures.is_empty(), "no failure logged");
    let mut ids: Vec<i64> = c.pending.keys().map(|(_, rid)| *rid).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [5, 6, 7, 8],
        "no pending entry for a cancelled request"
    );
    assert_eq!(c.tasks().ended(), (0, 3));

    // A command past its deadline is cancelled too; so are the wiped buffer's requests, oldest first.
    let command = c.send(
        KEY,
        "workspace/executeCommand",
        json!({}).into(),
        LspKind::ExecuteCommand,
        doc,
    );
    assert_eq!(command, Some(9));
    // Brought forward to `t0`, before the earlier requests' own deadlines (#2362).
    c.pending.get_mut(&(KEY.to_string(), 9)).unwrap().deadline = Some(t0);
    c.expire(t0, &mut status);
    assert!(
        status.text().contains("command timed out"),
        "{}",
        status.text()
    );
    c.forget_buffer(doc);
    assert!(c.pending.is_empty());
    assert_eq!(c.tasks().running().count(), 0);
    assert_eq!(c.tasks().ended(), (0, 8));

    let want: Vec<(String, i64)> = [
        ("initialize", 1),
        ("textDocument/completion", 2),
        ("$/cancelRequest", 2),
        ("textDocument/completion", 3),
        ("textDocument/hover", 4),
        ("$/cancelRequest", 4),
        ("textDocument/hover", 5),
        ("textDocument/definition", 6),
        ("textDocument/references", 7),
        ("textDocument/references", 8),
        ("$/cancelRequest", 3),
        ("workspace/executeCommand", 9),
        ("$/cancelRequest", 9),
        ("$/cancelRequest", 5),
        ("$/cancelRequest", 6),
        ("$/cancelRequest", 7),
        ("$/cancelRequest", 8),
    ]
    .into_iter()
    .map(|(m, id)| (m.to_string(), id))
    .collect();
    let begun = Instant::now();
    let read = loop {
        let read = trail(&sent(&log));
        if read.len() >= want.len() {
            break read;
        }
        assert!(
            begun.elapsed() < HANG_GUARD,
            "the server never read: {read:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    // What the wipe sends after its cancels (`didClose`) is not this test's.
    assert_eq!(read[..want.len()], want[..], "{read:?}");
}

/// A goto superseded by a goto and a resolve superseded by a resolve are each sent `$/cancelRequest`
/// before the request that replaced them; `<Esc>` on the menu cancels the resolve still in flight; a wipe
/// cancels the buffer's goto but leaves a command alone (it acts on the workspace, #2249).
#[test]
fn goto_and_resolve_supersede_their_kind_and_esc_cancels_the_resolve() {
    let dir = crate::TestDir::new("lsp-1021-goto-resolve");
    let log = dir.join("in.log");
    let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let mut c = LspCoordinator::new(
        PathBuf::from("/nonexistent-ruse-exit"),
        crate::config::trust::Trusted::test(true),
    );
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    // The server records its input and keeps its stdout open, so it has not ended.
    let script = crate::FakeServer::logging(log.display()).idle();
    let rev = ws.focused().doc.revision();
    fake_server(&mut c, &mut sched, &script, doc, rev);
    // It answers no `initialize`: taken as past it, so the requests go at once (#2366).
    c.lsp.get_mut(KEY).unwrap().assume_ready();
    let goto = LspKind::Goto {
        view: ws.focused_view(),
        cursor: ws.focused().view.cursor(),
    };
    let resolve = |c: &mut LspCoordinator, idx| {
        c.send_at(
            KEY,
            "completionItem/resolve",
            json!({}).into(),
            LspKind::Resolve(idx),
            doc,
            rev,
        )
    };
    let pending = |c: &LspCoordinator| {
        let mut ids: Vec<i64> = c.pending.keys().map(|(_, rid)| *rid).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(
        c.send(KEY, "textDocument/definition", json!({}).into(), goto, doc),
        Some(2)
    );
    assert_eq!(
        c.send(KEY, "textDocument/definition", json!({}).into(), goto, doc),
        Some(3)
    );
    assert_eq!(resolve(&mut c, 0), Some(4));
    assert_eq!(resolve(&mut c, 1), Some(5));
    assert_eq!(pending(&c), [3, 5], "2 and 4 were superseded");
    let command = c.send(
        KEY,
        "workspace/executeCommand",
        json!({}).into(),
        LspKind::ExecuteCommand,
        doc,
    );
    assert_eq!(command, Some(6));

    // `<Esc>` on the open menu dismisses it and cancels resolve 5, and goes on as typed (Insert mode ends,
    // as in nvim, #2522).
    let item = crate::lsp::protocol::parse_completion(json!([{ "label": "x" }]).into());
    c.completion = Some(crate::app::lsp_coordinator::CompletionMenu::new(item));
    c.resolve_req = Some(5);
    let (mut recorded, mut status) = (Vec::new(), Status::default());
    let esc = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc);
    assert!(!c.on_completion_key(
        esc,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut |ws, ex| { crate::app::dispatch::run_ex(ex, ws, &mut recorded) }
    ));
    assert!(c.completion.is_none() && c.resolve_req.is_none());
    assert_eq!(pending(&c), [3, 6]);

    // The wipe cancels goto 3, not command 6, and closes the buffer's document.
    c.forget_buffer(doc);
    assert_eq!(pending(&c), [6]);
    assert_eq!(c.tasks().ended(), (0, 4), "2, 4, 5 and 3 cancelled");
    assert_eq!(c.tasks().running().count(), 1, "the command's task stays");
    // A last request: the writer keeps order, so a cancel of 6 would be read before it.
    let refs = c.send(
        KEY,
        "textDocument/references",
        json!({}).into(),
        LspKind::References,
        doc,
    );
    assert_eq!(refs, Some(7));

    let want: Vec<(String, i64)> = [
        ("initialize", 1),
        ("textDocument/definition", 2),
        ("$/cancelRequest", 2),
        ("textDocument/definition", 3),
        ("completionItem/resolve", 4),
        ("$/cancelRequest", 4),
        ("completionItem/resolve", 5),
        ("workspace/executeCommand", 6),
        ("$/cancelRequest", 5),
        ("$/cancelRequest", 3),
        ("textDocument/didClose", 0),
        ("textDocument/references", 7),
    ]
    .into_iter()
    .map(|(m, id)| (m.to_string(), id))
    .collect();
    let last = ("textDocument/references".to_string(), 7);
    let begun = Instant::now();
    let read = loop {
        let read = trail(&sent(&log));
        if read.contains(&last) {
            break read;
        }
        assert!(
            begun.elapsed() < HANG_GUARD,
            "the server never read: {read:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(read, want);
}
