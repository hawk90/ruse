pub(super) mod key;

use super::{cword, snippet_line, CompletionMenu, LspCoordinator, LspKind};
use crate::app::dispatch::run_ex;
use crate::app::lsp_coordinator::Pending;
use crate::app::messages::Status;
use crossterm::event::{KeyCode, KeyEvent};
use ruse_core::{BytePos, Freshness, Workspace};
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A coordinator and an Insert-mode buffer holding `text`, the cursor at its end.
fn insert_at_end(text: &str) -> (Workspace, LspCoordinator) {
    let mut ws = Workspace::new(text.as_bytes());
    ws.apply(&ruse_core::Command::EnterInsert);
    ws.place_focused_cursor(BytePos(text.len()));
    let c = LspCoordinator::new(
        PathBuf::from("/"),
        crate::config::trust::Trusted::test(true),
    );
    (ws, c)
}

/// #1018 (the #1998 review): an empty prefix right after one of the server's trigger characters
/// (`foo.<C-x><C-o>`) lists every item, as nvim's omnifunc does; elsewhere an empty prefix at the
/// trigger still closes.
#[test]
fn an_empty_prefix_after_a_trigger_character_lists_every_item() {
    let reply = json!({"items": [{"label": "width"}, {"label": "window"}]});
    for (text, triggers, open) in [
        ("foo.", vec!["."], true),
        ("a::", vec![".", "::"], true),
        ("foo.", vec![], false),
        ("foo ", vec!["."], false),
    ] {
        let (ws, mut c) = insert_at_end(text);
        c.auto.triggers = triggers.iter().map(|t| (*t).to_string()).collect();
        c.completion_req = Some(1);
        c.completion_doc = Some(ws.focused_buffer());
        let ins = LspCoordinator::insert_doc(&ws);
        let (cur, bytes) = (text.len(), text.as_bytes());
        c.ingest_completion(1, Freshness::Current, reply.clone().into(), cur, bytes, ins);
        let shown = c.completion.as_ref().map_or(0, |m| m.len());
        assert_eq!(shown, if open { 2 } else { 0 }, "{text:?} {triggers:?}");
    }
}

/// #2338: the prefix is the keyword run before the cursor (`\k*$`, as nvim's `vim.lsp.completion`), not
/// only ASCII: a Hangul, CJK or accented identifier opens the pum at the trigger and filters it, and a
/// run that crosses a script change (`API를`) is one prefix.
#[test]
fn a_non_ascii_keyword_prefix_opens_and_filters_the_pum() {
    let reply = json!({"items": [{"label": "변수"}, {"label": "변환"}, {"label": "값"},
        {"label": "café"}, {"label": "API를"}, {"label": "API"}]});
    for (text, want) in [
        ("let x = 변", vec!["변수", "변환"]),
        ("let x = 변수", vec!["변수"]),
        ("x.caf", vec!["café"]),
        ("x.CAFÉ", vec!["café"]),
        ("x API를", vec!["API를"]),
        ("x 값", vec!["값"]),
    ] {
        let (ws, mut c) = insert_at_end(text);
        c.completion_req = Some(1);
        c.completion_doc = Some(ws.focused_buffer());
        let ins = LspCoordinator::insert_doc(&ws);
        let (cur, bytes) = (text.len(), text.as_bytes());
        c.ingest_completion(1, Freshness::Current, reply.clone().into(), cur, bytes, ins);
        let shown: Vec<_> = c
            .completion
            .as_ref()
            .map(|m| m.labels())
            .unwrap_or_default();
        assert_eq!(shown, want, "{text:?}");
    }
}

/// #2362: a key typed over a complete list filters it here, sending nothing (a Backspace brings the
/// items back from the reply); over an incomplete list it asks the server again, with `triggerKind` 3
/// (`TriggerForIncompleteCompletions`), as nvim's `vim.lsp.completion` does.
#[cfg(unix)]
#[test]
fn a_complete_list_filters_here_and_an_incomplete_one_asks_again() {
    use crate::app::dispatch::Files;
    use crate::app::lsp_coordinator::tests::{fake_server, inside, opened_file};
    let dir = crate::TestDir::new("lsp-2362-refilter");
    let log = dir.join("in.log");
    let (mut ws, mut c) = insert_at_end("let wi");
    let doc = ws.focused_buffer();
    let mut files = Files::new();
    opened_file(&mut files, doc, "/nonexistent-ruse-exit/a.rs");
    inside(&mut c, doc, &files);
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    let rev = ws.focused().doc.revision();
    // The server records its input and keeps its stdout open.
    let script = crate::FakeServer::logging(log.display()).idle();
    fake_server(&mut c, &mut sched, &script, doc, rev);
    // It answers no `initialize`: take it as ready so the request goes at once (#2366).
    c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
    let (mut recorded, mut status) = (Vec::new(), Status::default());
    let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
    let reply = |incomplete: bool| {
        json!({"isIncomplete": incomplete, "items": [{"label": "width"}, {"label": "window"},
            {"label": "wibble"}, {"label": "fold"}]})
    };
    let ingest = |c: &mut LspCoordinator, ws: &Workspace, rid: i64, incomplete: bool| {
        c.completion_req = Some(rid);
        c.completion_doc = Some(ws.focused_buffer());
        let snap = ws.focused().doc.snapshot();
        let (cur, ins) = (ws.focused().view.cursor().0, LspCoordinator::insert_doc(ws));
        let r = reply(incomplete).into();
        c.ingest_completion(rid, Freshness::Current, r, cur, snap.bytes(), ins);
    };
    // A key typed over the menu, as the session runs it: the pum sees it, the editor types it, and
    // the next pass refilters.
    let mut key = |c: &mut LspCoordinator, ws: &mut Workspace, code: KeyCode| {
        assert!(!c.on_completion_key(
            KeyEvent::from(code),
            ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        // Then the key the pum let go reaches nvim's `InsertCharPre` (autotrigger off).
        c.note_typed_key(KeyEvent::from(code), ws, &files, false, true);
        let at = ws.focused().view.cursor().0;
        let edit = match code {
            KeyCode::Char(ch) => (BytePos(at), BytePos(at), ch.to_string()),
            _ => (BytePos(at - 1), BytePos(at), String::new()),
        };
        let end = edit.0 .0 + edit.2.len();
        assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
            ws,
            &mut rec,
            vec![edit]
        ));
        ws.place_focused_cursor(BytePos(end));
        assert!(std::mem::take(&mut c.refilter), "the key live-filters");
        let snap = ws.focused().doc.snapshot();
        let rev = ws.focused().doc.revision();
        c.refilter_completion(ws, &files, snap.bytes(), rev);
    };
    let labels = |c: &LspCoordinator| c.completion.as_ref().map(|m| m.labels().join(" "));
    let completions = |c: &LspCoordinator| {
        c.pending
            .values()
            .filter(|p| matches!(p.kind, LspKind::Completion))
            .count()
    };

    ingest(&mut c, &ws, 1, false);
    assert_eq!(labels(&c).as_deref(), Some("width window wibble"));
    key(&mut c, &mut ws, KeyCode::Char('d'));
    assert_eq!(labels(&c).as_deref(), Some("width"), "filtered here");
    key(&mut c, &mut ws, KeyCode::Backspace);
    assert_eq!(labels(&c).as_deref(), Some("width window wibble"));
    assert_eq!(completions(&c), 0, "a complete list asks nothing");
    assert_eq!(c.completion_req, Some(1));

    ingest(&mut c, &ws, 1, true);
    key(&mut c, &mut ws, KeyCode::Char('n'));
    assert_eq!(completions(&c), 1, "an incomplete list asks again");
    let rid = c.completion_req.expect("the re-request is the latest");
    assert_ne!(rid, 1);
    // The server read it: a completion request with `triggerKind` 3.
    let until = Instant::now() + crate::app::lsp_coordinator::HANG_GUARD;
    let context = loop {
        let bytes = std::fs::read(&log).unwrap_or_default();
        let mut cur = std::io::Cursor::new(bytes);
        let mut found = None;
        while let Ok(Some(v)) = crate::lsp::codec::read_frame(&mut cur) {
            if v["method"] == "textDocument/completion" {
                found = Some(v["params"]["context"].clone());
            }
        }
        if let Some(f) = found {
            break f;
        }
        assert!(
            Instant::now() < until,
            "the request never reached the server"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(context, json!({"triggerKind": 3}));
}

/// #2459: while an incomplete list is asked for again, each key filters the menu here at once, as
/// nvim v0.13.0's pum narrows before the reply; the reply then replaces it. A key that leaves no item
/// hides the menu with its request still in flight (a Backspace shows the items again), and a key
/// that is not a live filter ends it.
#[cfg(unix)]
#[test]
fn an_incomplete_list_narrows_on_each_key_before_its_reply() {
    use crate::app::dispatch::Files;
    use crate::app::lsp_coordinator::tests::{fake_server, inside, opened_file};
    let (mut ws, mut c) = insert_at_end("let wi");
    let doc = ws.focused_buffer();
    let mut files = Files::new();
    opened_file(&mut files, doc, "/nonexistent-ruse-exit/a.rs");
    inside(&mut c, doc, &files);
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    let rev = ws.focused().doc.revision();
    fake_server(
        &mut c,
        &mut sched,
        &crate::FakeServer::new().idle(),
        doc,
        rev,
    );
    c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
    let (mut recorded, mut status) = (Vec::new(), Status::default());
    let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
    let ingest = |c: &mut LspCoordinator, ws: &Workspace, reply: serde_json::Value| {
        let rid = c.completion_req.expect("a request in flight");
        let snap = ws.focused().doc.snapshot();
        let (cur, ins) = (ws.focused().view.cursor().0, LspCoordinator::insert_doc(ws));
        c.ingest_completion(
            rid,
            Freshness::Current,
            reply.into(),
            cur,
            snap.bytes(),
            ins,
        );
    };
    let mut key = |c: &mut LspCoordinator, ws: &mut Workspace, code: KeyCode| {
        assert!(!c.on_completion_key(
            KeyEvent::from(code),
            ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        // Then the key the pum let go reaches nvim's `InsertCharPre` (autotrigger off).
        c.note_typed_key(KeyEvent::from(code), ws, &files, false, true);
        let at = ws.focused().view.cursor().0;
        let edit = match code {
            KeyCode::Char(ch) => (BytePos(at), BytePos(at), ch.to_string()),
            _ => (BytePos(at - 1), BytePos(at), String::new()),
        };
        let end = edit.0 .0 + edit.2.len();
        assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
            ws,
            &mut rec,
            vec![edit]
        ));
        ws.place_focused_cursor(BytePos(end));
        assert!(std::mem::take(&mut c.refilter), "the key live-filters");
        let snap = ws.focused().doc.snapshot();
        let rev = ws.focused().doc.revision();
        c.refilter_completion(ws, &files, snap.bytes(), rev);
    };
    let shown = |c: &LspCoordinator| {
        c.completion_view()
            .map(|(all, shown, ..)| {
                let labels: Vec<&str> = shown.iter().map(|&k| all[k].label.as_str()).collect();
                labels.join(" ")
            })
            .unwrap_or_default()
    };
    let asked = |c: &LspCoordinator| {
        let n = c
            .pending
            .values()
            .filter(|p| matches!(p.kind, LspKind::Completion))
            .count();
        (n, c.completion_req)
    };

    c.completion_req = Some(1);
    c.completion_doc = Some(doc);
    ingest(
        &mut c,
        &ws,
        json!({"isIncomplete": true, "items": [{"label": "width"}, {"label": "window"},
            {"label": "wibble"}, {"label": "fold"}]}),
    );
    assert_eq!(shown(&c), "width window wibble");
    key(&mut c, &mut ws, KeyCode::Char('n'));
    assert_eq!(shown(&c), "window", "narrowed before the reply");
    let (n, first) = asked(&c);
    assert!(n == 1 && first.is_some_and(|r| r != 1), "asked again");
    key(&mut c, &mut ws, KeyCode::Char('d'));
    assert_eq!(shown(&c), "window");
    let (n, second) = asked(&c);
    assert!(n == 1 && second != first, "the newer request supersedes");
    // No item left: hidden, its request still in flight; a Backspace shows the items again.
    key(&mut c, &mut ws, KeyCode::Char('z'));
    assert_eq!(shown(&c), "", "hidden");
    assert!(c.completion.is_some(), "still live");
    assert_eq!(asked(&c).0, 1, "asked again");
    key(&mut c, &mut ws, KeyCode::Backspace);
    assert_eq!(shown(&c), "window");
    // The reply replaces the menu.
    ingest(
        &mut c,
        &ws,
        json!({"isIncomplete": true, "items": [{"label": "windmill"}, {"label": "window"}]}),
    );
    assert_eq!(shown(&c), "windmill window", "the reply's items");
    // Hidden, a key that does not live-filter ends the menu and goes on as typed.
    key(&mut c, &mut ws, KeyCode::Char('q'));
    assert_eq!(shown(&c), "");
    let esc = KeyEvent::from(KeyCode::Esc);
    assert!(!c.on_completion_key(
        esc,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(c.completion.is_none() && c.completion_req.is_none());
}

/// A reply that replaces the open menu forgets the resolve in flight for the old menu's item, so its
/// reply does not merge into the new menu's item at the same index.
#[test]
fn a_replacing_reply_forgets_the_old_menus_resolve() {
    let (ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    let list = crate::lsp::protocol::parse_completion_list(
        json!({"items": [{"label": "Hat", "data": 2}]}).into(),
    );
    c.open_completion(list, 2, b"Ha");
    assert_eq!(c.resolve_req, None);
    assert!(c.pending.is_empty(), "the old resolve is cancelled");
    let late = json!({"detail": "struct Hash"});
    c.ingest_resolve_at(7, Freshness::Current, 0, &late.into());
    let item = c.completion.as_ref().and_then(|m| m.item(0)).expect("Hat");
    assert_eq!((item.label.as_str(), item.detail.as_deref()), ("Hat", None));
}

/// An open pum on one resolvable (`data`) item `Hash`, whose resolve `rid` is in flight.
fn resolvable(c: &mut LspCoordinator, ws: &Workspace, rid: i64) {
    let mut item = lsp_item("Hash");
    item.raw = json!({"label": "Hash", "data": 1}).into();
    c.completion = Some(CompletionMenu::new(vec![item]));
    c.completion_doc = Some(ws.focused_buffer());
    in_flight(c, ws, rid);
}

/// A resolve `rid` for pum item 0, sent at the buffer's current revision, awaiting its reply.
fn in_flight(c: &mut LspCoordinator, ws: &Workspace, rid: i64) {
    c.resolve_req = Some(rid);
    let pending = Pending {
        kind: LspKind::Resolve(0),
        doc: ws.focused_buffer(),
        base: ws.focused().doc.revision(),
        seq: 1,
        deadline: None,
    };
    c.pending.insert(("rust".to_string(), rid), pending);
}

fn lsp_item(label: &str) -> crate::lsp::protocol::CompletionItem {
    crate::lsp::protocol::parse_completion(json!([{ "label": label }]).into())
        .pop()
        .expect("one item")
}

/// The focused buffer's text.
fn text(ws: &Workspace) -> String {
    String::from_utf8(ws.focused().doc.bytes().to_vec()).expect("UTF-8")
}

/// #1018: `<CR>` on an item whose resolve is in flight waits for it: the buffer is untouched until
/// the reply, then the word and the reply's `additionalTextEdits` (an auto-import) apply as one undo
/// step. A wait that runs out accepts the item as it stands; one whose resolve fails or was never
/// sent goes ahead at once.
#[test]
fn an_accept_waits_for_the_resolve_in_flight_and_applies_its_import() {
    let import = json!({"additionalTextEdits": [{"newText": "use x::Hash;\n",
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}}]});
    let enter = KeyEvent::from(KeyCode::Enter);
    let (mut recorded, mut status) = (Vec::new(), Status::default());

    // The reply comes within the wait.
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
    // Read before the key holds the accept, so `now` is before the wait runs out however late the
    // check below runs (#2297).
    let now = Instant::now();
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(c.accept_held(), "the accept waits");
    assert_eq!(text(&ws), "Ha", "nothing is inserted yet");
    assert!(!c.finish_held_accept(
        now,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    c.pending.clear(); // the reply took the request off the pending map
    c.ingest_resolve_at(7, Freshness::Current, 0, &import.clone().into());
    assert!(c.finish_held_accept(
        now,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "use x::Hash;\nHash");
    assert_eq!(ws.focused().view.cursor().0, "use x::Hash;\nHash".len());
    assert!(!c.accept_held() && c.completion.is_none());
    ws.apply(&ruse_core::Command::Undo);
    assert_eq!(text(&ws), "Ha", "the word and its import are one undo step");

    // The wait runs out: the item goes in as it stands.
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    let late = Instant::now() + Duration::from_secs(60);
    assert!(c.finish_held_accept(
        late,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "Hash");

    // The resolve failed (its pending entry went): it is asked again at accept; one that cannot be
    // sent (the pass takes `pending_resolve` and sends nothing) lets the accept go ahead at once.
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    c.pending.clear();
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(c.accept_held() && c.pending_resolve == Some(0));
    c.pending_resolve = None;
    assert!(c.finish_held_accept(
        Instant::now(),
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "Hash");

    // Insert mode left before the accept finishes (a goto or server edit ran first this pass).
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    ws.apply(&ruse_core::Command::EnterNormal);
    assert!(c.finish_held_accept(
        Instant::now(),
        true,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(
        text(&ws),
        "Ha",
        "left Insert meanwhile: the pum closes, nothing is accepted"
    );

    // A resolve about to be sent this pass (the selection just moved) is waited for too; a key that
    // arrives anyway (a headless run) finishes the accept first.
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    c.pending.clear();
    c.pending_resolve = Some(0);
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(c.accept_held());
    assert!(c.finish_held_accept(
        Instant::now(),
        true,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "Hash");
}

/// #1018 (review): a key typed after the selected item's resolve went out moves the buffer past that
/// resolve's revision, so its reply will not be taken; `<CR>` resolves it again at the revision the
/// accept is held at, and the import of that reply lands with the word.
#[test]
fn an_accept_after_a_typed_key_resolves_again_and_keeps_the_import() {
    let import = json!({"additionalTextEdits": [{"newText": "use x::Hash;\n",
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}}]});
    let (mut ws, mut c) = insert_at_end("H");
    resolvable(&mut c, &ws, 7); // sent at R
    let (mut recorded, mut status) = (Vec::new(), Status::default());
    let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
    let edit = vec![(BytePos(1), BytePos(1), "a".to_string())];
    assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
        &mut ws, &mut rec, edit
    )); // a key: R+1
    ws.place_focused_cursor(BytePos(2));
    let enter = KeyEvent::from(KeyCode::Enter);
    // Read before the key holds the accept, so `now` is before the wait runs out (#2297).
    let now = Instant::now();
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(c.accept_held());
    assert_eq!(c.pending_resolve, Some(0), "resolved again at R+1");
    // The pass sends it (at R+1); the old reply, at R, would be Behind and is superseded anyway.
    c.pending_resolve = None;
    c.pending.clear();
    in_flight(&mut c, &ws, 8);
    c.ingest_resolve_at(7, Freshness::Behind, 0, &import.clone().into());
    assert!(!c.finish_held_accept(
        now,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    c.pending.clear();
    c.ingest_resolve_at(8, Freshness::Current, 0, &import.clone().into());
    assert!(c.finish_held_accept(
        now,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "use x::Hash;\nHash");
}

/// #1018: a refilter reply that arrives while an accept waits is discarded, so the item accepted is
/// the one selected at `<CR>`.
#[test]
fn a_refilter_reply_during_the_wait_is_discarded() {
    let (mut ws, mut c) = insert_at_end("Ha");
    resolvable(&mut c, &ws, 7);
    c.completion_req = Some(3);
    c.completion_doc = Some(ws.focused_buffer());
    c.refilter = true; // a key typed just before `<CR>`, its refilter not sent yet
    let (mut recorded, mut status) = (Vec::new(), Status::default());
    let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
    let enter = KeyEvent::from(KeyCode::Enter);
    assert!(c.on_completion_key(
        enter,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert!(!c.refilter, "no refilter is sent while the accept waits");
    let ins = LspCoordinator::insert_doc(&ws);
    let other = json!({"items": [{"label": "Hat"}]});
    c.ingest_completion(3, Freshness::Current, other.into(), 2, b"Ha", ins);
    let late = Instant::now() + Duration::from_secs(60);
    assert!(c.finish_held_accept(
        late,
        false,
        &mut ws,
        crate::app::lsp_coordinator::Warns::for_test(),
        &mut status,
        &mut rec
    ));
    assert_eq!(text(&ws), "Hash");
}

/// #785: snippet variables see the cursor line with the replaced prefix gone, its zero-based index,
/// and the word at the cursor.
#[test]
fn snippet_line_drops_the_replaced_prefix() {
    let text = b"fn a() {}\n    let x = pri;\nend";
    assert_eq!(&text[22..25], b"pri");
    assert_eq!(
        snippet_line(text, 22, 25),
        ("    let x = ;".to_string(), 1, ";".to_string())
    );
    assert_eq!(
        snippet_line(b"ab cd", 0, 1),
        ("b cd".to_string(), 0, "b".to_string())
    );
    assert_eq!(snippet_line(b"", 0, 0), (String::new(), 0, String::new()));
}

/// `TM_CURRENT_WORD` is nvim's `<cword>`. Ground truth, nvim 0.13 (`nvim --clean --headless`, `setline`,
/// `cursor(1, col)`, `expand('<cword>')`): `let x = ;`@9 gives `;`, `a = ;b`@5 `b`, `x ;; y`@3 `y`,
/// `foo bar`@4 `bar`, `héllo wörld`@1 `héllo`, `  `@1 empty, `ab.cd`@3 `cd`, `API를 x`@1 `API`.
#[test]
fn cword_matches_nvim() {
    for (line, col, want) in [
        ("let x = ;", 8, ";"),
        ("a = ;b", 4, "b"),
        ("x ;; y", 2, "y"),
        ("foo bar", 3, "bar"),
        ("héllo wörld", 0, "héllo"),
        ("  ", 0, ""),
        ("ab.cd", 2, "cd"),
        ("foo_bar", 4, "foo_bar"),
        ("wörld", 3, "wörld"),
        // #2494, nvim 0.13 `expand('<cword>')`: Vim's classes cut "API를" into "API" and "를".
        ("API를 x", 0, "API"),
        ("API를 x", 3, "를"),
        ("漢字abc x", 0, "漢字"),
        ("foo.", 4, ""),
    ] {
        assert_eq!(cword(line, col), want, "{line:?} @{col}");
    }
}
