//! RFC-0044 R4 against a recording server: a `sh` script that answers `initialize` announcing a sync kind
//! and writes every message it reads to a log. The test replays the log as a server would (each ranged
//! change applied by an LSP decoder written apart from the code under test) and compares the copy with the
//! buffer.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use ruse_core::{BytePos, Edit, EditList, Transaction, TransactionOrigin, Workspace};
use serde_json::{json, Value};

use super::*;
use crate::app::dispatch::{BufferFile, Files};
use crate::app::lsp_coordinator::HANG_GUARD;
use crate::app::messages::Status;
use crate::lsp::LspClient;

const KEY: &str = "rust-analyzer";

/// `head` followed by 56 KiB of comment lines. The cap on a document's queued ranged frames is its own
/// size (§ 2c), so a tiny buffer's second queued change already goes as full text; a test of ranged
/// changes gives its buffer room.
fn padded(head: &str) -> String {
    format!("{head}{}", "// pad\n".repeat(8192))
}

/// How the recording server behaves.
#[derive(Clone, Copy, Default)]
struct Script {
    /// The `textDocumentSync` it announces (JSON).
    sync: &'static str,
    /// It answers `initialize` only once `init.go` exists in its directory.
    hold_init: bool,
    /// It reads nothing after answering until `read.go` exists.
    stall: bool,
}

/// Start the recording server in `dir`, logging to `log` there: it answers `initialize` once it read it,
/// and keeps its stdout open, so the client does not see it end. With `stall`, it stops reading before it
/// answers (the client writes nothing until the reply) and reads on only once `read.go` exists.
fn server(dir: &Path, log: &str, s: Script) -> LspClient {
    let reply = format!(
        r#"{{"jsonrpc":"2.0","id":1,"result":{{"capabilities":{{"textDocumentSync":{}}}}}}}"#,
        s.sync
    );
    let mut fake = crate::FakeServer::logging(dir.join(log).display()).after("initialize");
    if s.hold_init {
        fake = fake.after_file(dir.join("init.go").display());
    }
    if s.stall {
        fake = fake
            .stop_reading()
            .reply(&reply)
            .after_file(dir.join("read.go").display());
    } else {
        fake = fake.reply(&reply);
    }
    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", &fake.idle()]);
    LspClient::spawn(cmd, "file:///").expect("sh starts")
}

/// A coordinator with the recording server as `rust-analyzer`, and a workspace whose focused buffer is
/// `a.rs` in `dir` holding `text`.
struct Rig {
    dir: crate::TestDir,
    ws: Workspace,
    files: Files,
    c: LspCoordinator,
    a: DocumentId,
}

impl Rig {
    fn new(name: &str, text: &str, s: Script) -> Rig {
        let dir = crate::TestDir::new(name);
        let ws = Workspace::new(text.as_bytes());
        let a = ws.focused_buffer();
        let mut c =
            LspCoordinator::new(dir.to_path_buf(), crate::config::trust::Trusted::test(true));
        c.sync_full = false;
        c.lsp.insert(KEY.to_string(), server(&dir, "log", s));
        let mut rig = Rig {
            dir,
            ws,
            files: Files::new(),
            c,
            a,
        };
        rig.file(a, "a.rs");
        rig
    }

    /// Register buffer `id` as the file `name` in the rig's directory.
    fn file(&mut self, id: DocumentId, name: &str) {
        let path = self.dir.join(name);
        std::fs::write(&path, b"").expect("write");
        self.files.insert(
            id,
            BufferFile {
                path,
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
                load: crate::app::dispatch::next_load(),
            },
        );
    }

    /// One pass of the loop on the focused buffer.
    fn pass(&mut self) {
        let snap = self.ws.focused().doc.snapshot();
        let mut status = Status::default();
        self.c
            .sync_and_poll(&mut self.ws, &self.files, &snap, &mut status);
    }

    /// Passes until the server answered `initialize`.
    fn until_ready(&mut self) {
        let until = Instant::now() + HANG_GUARD;
        while !self.c.lsp[KEY].ready() {
            assert!(Instant::now() < until, "initialize never answered");
            self.pass();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Passes until the server answered `initialize`, then until the writer scanned the `didOpen` text
    /// (its lone-`\r` flag known, so the next change may go ranged).
    fn ready(&mut self) {
        self.until_ready();
        self.settle(self.a);
    }

    /// Wait until the last text sent for `id` has its lone-`\r` flag known (the writer popped it).
    fn settle(&self, id: DocumentId) {
        let until = Instant::now() + HANG_GUARD;
        while self
            .entry(id)
            .sent
            .as_ref()
            .is_some_and(|s| s.lone_cr.lone().is_none())
        {
            assert!(Instant::now() < until, "the writer never popped the text");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the writer thread has taken everything queued, so the next change is not measured
    /// against frames a busy machine left in the queue (the cap is per queued bytes).
    fn drain(&self) {
        let until = Instant::now() + HANG_GUARD;
        while !self.c.lsp[KEY].writer_idle() {
            assert!(Instant::now() < until, "the writer never drained");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Replace `del` bytes at `at` of buffer `id` with `text`, as one user edit.
    fn edit(&mut self, id: DocumentId, at: usize, del: usize, text: &str) {
        let mut guard = self.ws.document_mut(id).expect("buffer");
        let doc = guard.unguarded();
        let edits = EditList::new(vec![Edit::replace(BytePos(at), del, text)]).expect("edit");
        doc.apply(Transaction::new(
            doc.revision(),
            edits,
            TransactionOrigin::UserInput,
        ))
        .expect("applies");
    }

    /// The focused buffer's text as its server should hold it.
    fn expected(&self, id: DocumentId) -> String {
        let eol = self.files[&id].fmt.final_newline;
        let bytes = self.ws.document(id).expect("buffer").bytes();
        String::from_utf8_lossy(crate::lsp::sync::view(bytes, eol)).into_owned()
    }

    fn entry(&self, id: DocumentId) -> &LspDoc {
        &self.c.lsp_docs[&id]
    }

    fn stats(&self) -> crate::lsp::sync::SyncStats {
        self.c.lsp[KEY].stats
    }

    /// Wait until the server received the version last sent for `id` and its copy of the file (as
    /// replayed from `log`) equals the buffer.
    fn converges(&self, log: &str, id: DocumentId) -> Vec<Value> {
        let uri = self.entry(id).uri.clone();
        let want = (Some(self.expected(id)), self.entry(id).version);
        let until = Instant::now() + HANG_GUARD;
        loop {
            let msgs = received(&self.dir.join(log));
            let got = (copy(&msgs, &uri), last_version(&msgs, &uri));
            if got == want {
                return msgs;
            }
            assert!(
                Instant::now() < until,
                "the server's copy never matched: {got:?} != {want:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Every message in the recording server's log (a partial last frame is left out).
fn received(log: &Path) -> Vec<Value> {
    let bytes = std::fs::read(log).unwrap_or_default();
    let mut cur = std::io::Cursor::new(bytes);
    let mut out = Vec::new();
    while let Ok(Some(v)) = crate::lsp::codec::read_frame(&mut cur) {
        out.push(v);
    }
    out
}

/// The document `uri`'s messages: `(method, version, ranged)`.
fn doc_msgs<'a>(msgs: &'a [Value], uri: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    msgs.iter().filter(move |m| {
        m.pointer("/params/textDocument/uri")
            .and_then(Value::as_str)
            == Some(uri)
    })
}

fn method(m: &Value) -> &str {
    m["method"].as_str().unwrap_or_default()
}

fn ranged(m: &Value) -> bool {
    m["params"]["contentChanges"]
        .as_array()
        .is_some_and(|c| c.iter().any(|c| c.get("range").is_some()))
}

/// The version of the last logged message about `uri`.
fn last_version(msgs: &[Value], uri: &str) -> i64 {
    doc_msgs(msgs, uri)
        .filter_map(|m| m.pointer("/params/textDocument/version")?.as_i64())
        .last()
        .unwrap_or(0)
}

/// The server's copy of `uri` after the logged messages, as a server applies them.
fn copy(msgs: &[Value], uri: &str) -> Option<String> {
    let mut text: Option<String> = None;
    let mut version = 0;
    for m in doc_msgs(msgs, uri) {
        let v = m
            .pointer("/params/textDocument/version")
            .and_then(Value::as_i64);
        match method(m) {
            "textDocument/didOpen" => {
                text = Some(m["params"]["textDocument"]["text"].as_str()?.to_string());
            }
            "textDocument/didChange" => {
                let held = text.as_mut()?;
                for c in m["params"]["contentChanges"].as_array()? {
                    let new = c["text"].as_str()?;
                    *held = match c.get("range") {
                        None => new.to_string(),
                        Some(r) => {
                            let pos = |p: &Value| {
                                (
                                    p["line"].as_u64().unwrap() as u32,
                                    p["character"].as_u64().unwrap() as u32,
                                )
                            };
                            crate::lsp::sync::tests::apply_to(
                                held,
                                pos(&r["start"]),
                                pos(&r["end"]),
                                new,
                            )
                        }
                    };
                }
            }
            // The server drops its copy; a later `didOpen` starts its versions again.
            "textDocument/didClose" => {
                text = None;
                version = 0;
                continue;
            }
            _ => continue,
        }
        let v = v.unwrap_or(0);
        assert!(v > version, "versions rise: {v} after {version}");
        version = v;
    }
    text
}

/// R4 differential: the recording server applies every change it receives; its copy equals the buffer
/// after edits of every kind. Announcing incremental sync, the edits go ranged; announcing full sync, the
/// server receives only full text (and so under the kill-switch).
#[test]
fn a_server_copy_matches_the_buffer_under_each_sync_kind() {
    for (sync, kill, want_ranged) in [
        ("2", false, true),
        (r#"{"change":1}"#, false, false),
        ("2", true, false),
    ] {
        let script = Script {
            sync,
            ..Script::default()
        };
        let text = padded("fn main() {\n    let x = 1;\n}\n");
        let mut r = Rig::new("lsp-sync-diff", &text, script);
        r.c.sync_full = kill;
        r.pass();
        r.ready();
        let a = r.a;
        let steps: [(usize, usize, &str); 6] = [
            (16, 0, "é🦀"),
            (3, 4, "start"),
            (0, 0, "// head\r\n"),
            (10, 1, ""),
            (0, 3, "\u{2028}"),
            (12, 0, "\n\n"),
        ];
        for (at, del, text) in steps {
            r.edit(a, at, del, text);
            r.pass();
            r.drain();
        }
        // An `'endofline'` flip alone, then undo.
        r.files.get_mut(&a).unwrap().fmt.final_newline = false;
        r.pass();
        r.ws.document_mut(a).unwrap().unguarded().undo();
        r.pass();
        let msgs = r.converges("log", a);
        let uri = r.entry(a).uri.clone();
        let changes: Vec<&Value> = doc_msgs(&msgs, &uri)
            .filter(|m| method(m) == "textDocument/didChange")
            .collect();
        if want_ranged {
            assert_eq!(changes.len(), 8);
            assert!(changes.iter().all(|m| ranged(m)), "every change ranged");
            assert_eq!(r.stats().ranged, 8);
        } else {
            // A full text still queued takes the next one in place, so fewer may arrive.
            assert!(!changes.is_empty());
            assert!(!changes.iter().any(|m| ranged(m)), "only full text");
            let reason = if kill {
                Reason::KillSwitch
            } else {
                Reason::Kind
            };
            assert_eq!(r.stats().full[reason.index()], 8);
            assert_eq!(r.stats().ranged, 0);
        }
    }
}

/// R4 stalled server: it stops reading after the `didOpen` while keys arrive. The ranged frames queue to
/// the cap, then collapse into one deferred full text (`queued_cap`) that later keys replace (`pending_scan`); every full
/// text is built by the writer thread, at most one per collapse, and once the server reads again its copy
/// matches the buffer.
#[test]
fn a_stalled_server_gets_ranged_changes_to_the_cap_then_one_full_text() {
    let line = "// the quick brown fox jumps over the lazy dog\n";
    let text = line.repeat(200 * 1024 / line.len());
    let script = Script {
        sync: "2",
        stall: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-stall", &text, script);
    r.pass();
    r.ready();
    let a = r.a;
    // Each key overwrites 4 KiB, so the text (and the cap) keeps its size while ranged frames queue.
    for i in 0..200u8 {
        let paste = char::from(b'a' + i % 26).to_string().repeat(4 * 1024);
        r.edit(
            a,
            (usize::from(i) * 997) % (100 * 1024),
            paste.len(),
            &paste,
        );
        r.pass();
    }
    let stats = r.stats();
    assert!(stats.ranged > 0, "{stats:?}");
    assert!(stats.full[Reason::QueuedCap.index()] > 0, "{stats:?}");
    // The collapse is `queued_cap`; each later key, which finds that text still queued and unscanned,
    // replaces it (`pending_scan`).
    assert_eq!(
        stats.full_total(),
        stats.full[Reason::QueuedCap.index()] + stats.full[Reason::PendingScan.index()]
    );
    std::fs::write(r.dir.join("read.go"), b"").unwrap();
    let msgs = r.converges("log", a);
    let (built, _, _) = r.c.lsp[KEY].writer_stats();
    let fulls = msgs
        .iter()
        .filter(|m| method(m) == "textDocument/didChange" && !ranged(m))
        .count() as u64;
    // The didOpen and each full didChange: built on the writer thread, never on the loop.
    assert_eq!(built, fulls + 1, "every full text built by the writer");
    assert!(
        fulls < stats.full_total(),
        "replacements, not one text per key: {fulls}"
    );
}

/// R4 startup (2b-ii): while `initialize` is unanswered, keys send no `didChange` (the held `didOpen` is
/// the only text made). Once the reply arrives with no further key, the pass that takes it syncs the
/// edits made meanwhile, and the server's copy matches.
#[test]
fn the_edits_made_while_the_server_starts_arrive_with_its_reply() {
    let script = Script {
        sync: "2",
        hold_init: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-start", "fn main() {}\n", script);
    r.pass();
    let a = r.a;
    for i in 0..5 {
        r.edit(a, 11 + i, 0, "x");
        r.pass();
    }
    assert_eq!(r.c.text_builds, 1, "only the didOpen");
    assert_eq!(r.entry(a).version, 1);
    std::fs::write(r.dir.join("init.go"), b"").unwrap();
    // No key: passes take the reply; the one that does syncs.
    r.until_ready();
    assert_eq!(r.entry(a).version, 2, "the re-sync of end_pass");
    assert_eq!(r.c.text_builds, 2);
    let msgs = r.converges("log", a);
    let uri = r.entry(a).uri.clone();
    let order: Vec<&str> = doc_msgs(&msgs, &uri).map(method).collect();
    assert_eq!(order, ["textDocument/didOpen", "textDocument/didChange"]);
    let init = msgs.iter().position(|m| method(m) == "initialized");
    let open = msgs
        .iter()
        .position(|m| method(m) == "textDocument/didOpen");
    assert!(init < open, "the held didOpen follows initialized");
}

/// R4 heal: a save with no edit sends nothing; a save after ranged changes sends exactly one full text
/// with no new revision; an unfocused document saved heals at its next sync.
#[test]
fn a_save_after_ranged_changes_heals_with_one_full_text() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-heal", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    r.ws.document_mut(a).unwrap().mark_saved();
    r.pass();
    assert_eq!(
        r.entry(a).version,
        1,
        "a save with nothing ranged sends nothing"
    );

    r.edit(a, 11, 0, "x");
    r.pass();
    assert_eq!(r.stats().ranged, 1);
    let rev = r.entry(a).rev;
    r.ws.document_mut(a).unwrap().mark_saved();
    r.pass();
    assert_eq!(r.entry(a).version, 3);
    assert_eq!(r.entry(a).rev, rev, "no new revision");
    assert_eq!(r.stats().full[Reason::Heal.index()], 1);
    r.pass();
    assert_eq!(r.entry(a).version, 3, "consumed");
    let msgs = r.converges("log", a);
    let uri = r.entry(a).uri.clone();
    let last = doc_msgs(&msgs, &uri).last().unwrap();
    assert!(!ranged(last), "the heal is full text");
    r.settle(a);

    // Unfocused: edit A (ranged), focus B, save A, then back to A.
    r.edit(a, 0, 0, "y");
    r.pass();
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    r.ws.document_mut(a).unwrap().mark_saved();
    r.pass();
    let healed = r.stats().full[Reason::Heal.index()];
    assert_eq!(healed, 1, "not while unfocused");
    r.ws.focus_buffer(a);
    r.pass();
    assert_eq!(r.stats().full[Reason::Heal.index()], 2, "at its next sync");
    r.converges("log", a);
}

/// R4 heal by count: after the 500th ranged change, a request about the document is preceded by one full
/// text (the text already sent, at the next version, the request's revision unchanged); and the next edit
/// after the 500th goes as full text.
#[test]
fn five_hundred_ranged_changes_heal_before_a_request_or_with_the_next_edit() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-count", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    for _ in 0..HEAL_EVERY {
        r.edit(a, 11, 0, "x");
        r.pass();
        r.drain();
    }
    assert_eq!(r.stats().ranged, u64::from(HEAL_EVERY));
    assert_eq!(r.stats().full_total(), 0);
    let (rev, version) = (r.entry(a).rev, r.entry(a).version);
    let params = json!({"textDocument": {"uri": r.entry(a).uri}});
    r.c.send(
        KEY,
        "textDocument/formatting",
        params.into(),
        super::super::LspKind::Format,
        a,
    )
    .expect("sent");
    assert_eq!(r.entry(a).version, version + 1);
    assert_eq!(r.entry(a).rev, rev);
    assert_eq!(r.stats().full[Reason::Heal.index()], 1);
    r.converges("log", a);
    // The request is written after the heal: wait for it too before reading the order.
    let msgs = r.until_logged("textDocument/formatting");
    let heal = msgs
        .iter()
        .rposition(|m| method(m) == "textDocument/didChange")
        .unwrap();
    let request = msgs
        .iter()
        .position(|m| method(m) == "textDocument/formatting");
    assert!(!ranged(&msgs[heal]));
    assert!(
        request.is_some_and(|q| heal < q),
        "the heal precedes the request"
    );
    r.settle(a);

    // Again to 500; this time the next edit heals.
    for _ in 0..HEAL_EVERY {
        r.edit(a, 11, 0, "x");
        r.pass();
        r.drain();
    }
    assert_eq!(r.stats().full[Reason::Heal.index()], 1);
    r.edit(a, 11, 0, "x");
    r.pass();
    assert_eq!(r.stats().full[Reason::Heal.index()], 2);
    r.converges("log", a);
}

/// #2318 (review): a heal sends the same text at a new version, so a server edit computed against the
/// version before it is still fresh: a command's unversioned entry judged by the version the server had
/// when the command was sent, and an entry naming that version, both apply after a save's heal.
#[test]
fn a_heal_does_not_make_a_fresh_server_edit_stale() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-2318-heal-edit", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    r.edit(a, 3, 4, "start");
    r.pass();
    assert_eq!(r.entry(a).version, 2);
    r.c.open_solicit(KEY, 1, 1, None, Some(0));
    let sent = r.c.solicits[&(KEY.to_string(), 1)].sent.clone();
    r.ws.document_mut(a).unwrap().mark_saved();
    r.pass();
    assert_eq!(r.entry(a).version, 3, "the heal");
    let uri = r.entry(a).uri.clone();
    let edit = |version| {
        let target = crate::lsp::protocol::EditTarget {
            uri: uri.clone(),
            version,
        };
        vec![(target, vec![((0, 0), (0, 0), "// x\n".to_string())])]
    };
    let Rig { c, ws, files, .. } = &mut r;
    let scope = c.edit_scope();
    let fresh = |e: &[crate::lsp::protocol::FileEdit], ws: &Workspace| {
        super::super::workspace_edit::unversioned_fresh(e, &sent, &scope, ws)
    };
    assert_eq!(
        fresh(&edit(None), ws),
        Some(true),
        "unversioned: still fresh"
    );
    assert_eq!(
        fresh(&edit(Some(2)), ws),
        None,
        "versioned: judged when applied"
    );
    // Applied: the entry naming version 2 edits the buffer.
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut recorded = Vec::new();
    let done = super::super::workspace_edit::apply_edit_for_test(
        edit(Some(2)),
        &scope,
        ws,
        files,
        &mut highlighters,
        &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(done.map(|d| d.files), Ok(1));
}

/// #2184: a request goes after the focused buffer's changes, even when no pass synced them (typed keys
/// already waiting hold the paint, whose sync phase sends them): `ciwfoo<Esc>K` in one burst edits, then
/// asks for hover with no pass between, and the server reads the `didChange` first, at the text the hover's
/// position is in. As nvim flushes its pending changes before every request.
#[test]
fn a_request_goes_after_the_changes_no_pass_synced() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-request", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let version = r.entry(a).version;
    // `ciwfoo<Esc>` on `main`, with no pass after it.
    r.edit(a, 3, 4, "foo");
    let snapshot = r.ws.focused().doc.bytes().to_vec();
    let k = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('K'));
    let mut status = Status::default();
    assert!(r
        .c
        .on_normal_key(k, true, &r.ws, &r.files, &snapshot, &mut status));
    assert_eq!(r.entry(a).version, version + 1, "the change went with K");
    assert_eq!(r.entry(a).rev, r.ws.document(a).unwrap().revision());
    let msgs = r.until_logged("textDocument/hover");
    let change = msgs
        .iter()
        .rposition(|m| method(m) == "textDocument/didChange");
    let hover = msgs.iter().position(|m| method(m) == "textDocument/hover");
    assert!(
        change.zip(hover).is_some_and(|(c, h)| c < h),
        "didChange {change:?} before hover {hover:?}"
    );
    r.converges("log", a);
}

/// #2366: a request made before the server answered `initialize`, after edits no pass could sync (the
/// client was not ready), is held until the server answers, behind those edits: it is stamped with the
/// revision the server holds when it answers (so its reply is not judged stale by the edits made before
/// it), and the server reads `initialized`, the `didOpen`, the edits, then the request.
#[test]
fn a_request_before_initialize_goes_after_the_edits_made_before_it() {
    let script = Script {
        sync: "2",
        hold_init: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-early", &padded("fn main() {}\n"), script);
    r.pass();
    let a = r.a;
    r.edit(a, 3, 4, "foo");
    r.pass();
    assert_eq!(r.entry(a).version, 1, "nothing synced before initialize");
    r.edit(a, 0, 0, "// x\n");
    let snapshot = r.ws.focused().doc.bytes().to_vec();
    let k = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('K'));
    let mut status = Status::default();
    assert!(r
        .c
        .on_normal_key(k, true, &r.ws, &r.files, &snapshot, &mut status));
    let rev = r.ws.document(a).unwrap().revision();
    let bases: Vec<Revision> = r.c.pending.values().map(|p| p.base).collect();
    assert_eq!(bases, [rev], "stamped with the edited revision");
    assert_eq!(r.entry(a).rev, rev);
    std::fs::write(r.dir.join("init.go"), b"").unwrap();
    r.until_ready();
    let msgs = r.until_logged("textDocument/hover");
    let at = |name: &str| msgs.iter().position(|m| method(m) == name);
    let change = msgs
        .iter()
        .rposition(|m| method(m) == "textDocument/didChange");
    let order = [
        at("initialized"),
        at("textDocument/didOpen"),
        change,
        at("textDocument/hover"),
    ];
    assert!(
        order.iter().all(Option::is_some) && order.windows(2).all(|w| w[0] < w[1]),
        "initialized, didOpen, didChange, hover: {order:?}"
    );
    assert_eq!(r.entry(a).rev, rev, "nothing more to sync");
    r.converges("log", a);
}

/// R4 client lifetime: a client that cannot answer (ended, or degraded) is given nothing over several
/// passes with edits, and no text is built for it; a replacement client (a new instance under the same
/// key) is sent `didOpen`.
#[test]
fn a_client_that_cannot_answer_is_given_nothing_and_a_new_one_is_opened() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-life", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    r.c.lsp.get_mut(KEY).unwrap().degrade_for_test();
    let builds = r.c.text_builds;
    for _ in 0..3 {
        r.edit(a, 0, 0, "x");
        r.pass();
    }
    assert_eq!(
        r.c.text_builds, builds,
        "nothing built for a degraded client"
    );

    // An ended client, never opened to: no didOpen is built either.
    let mut ended = std::process::Command::new("sh");
    ended.args(["-c", &crate::FakeServer::new().exit(0)]);
    r.c.lsp
        .insert(KEY.into(), LspClient::spawn(ended, "file:///").unwrap());
    let until = Instant::now() + HANG_GUARD;
    while r.c.lsp[KEY].answers() {
        assert!(Instant::now() < until, "the server never ended");
        r.c.lsp.get_mut(KEY).unwrap().check_exit(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..3 {
        r.edit(a, 0, 0, "x");
        r.pass();
    }
    assert_eq!(r.c.text_builds, builds, "nothing built for an ended client");

    // A new instance: didOpen to it, with the buffer's text.
    r.c.lsp.insert(KEY.into(), server(&r.dir, "log2", script));
    r.pass();
    assert_eq!(r.c.text_builds, builds + 1);
    assert_eq!(r.entry(a).client_gen, r.c.lsp[KEY].generation());
    r.until_ready();
    let msgs = r.converges("log2", a);
    assert_eq!(
        method(doc_msgs(&msgs, &r.entry(a).uri).next().unwrap()),
        "textDocument/didOpen"
    );
}

/// #2005: `:untrust` stops the server and forgets what it was sent; after `:trust`, the next server is
/// opened with the buffer's text as it is now, edits made before and while untrusted included.
#[test]
fn a_server_after_untrust_and_trust_is_opened_with_the_current_text() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-untrust", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    r.edit(a, 0, 0, "// one\n");
    r.pass();

    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    assert_eq!(r.c.revoke_trust(&mut sched), 1);
    assert!(r.c.lsp_docs.is_empty());
    r.edit(a, 0, 0, "// two\n");
    r.pass();
    assert!(r.c.lsp.is_empty(), "nothing starts while untrusted");
    let mut status = Status::default();
    r.c.grant_trust(&mut status);

    // The fake stands in for the server `sync_focused` would start for the key.
    r.c.lsp.insert(KEY.into(), server(&r.dir, "log2", script));
    r.pass();
    r.until_ready();
    let msgs = r.converges("log2", a);
    let opened = doc_msgs(&msgs, &r.entry(a).uri)
        .next()
        .expect("a message about the buffer");
    assert_eq!(method(opened), "textDocument/didOpen");
    assert_eq!(
        opened
            .pointer("/params/textDocument/text")
            .and_then(Value::as_str),
        Some("// two\n// one\nfn main() {}\n"),
        "the didOpen carries the edited text"
    );
}

/// #783: an unfocused document whose text moved (a `:bufdo`) is synced in the next pass, ranged against
/// the text last sent, without being focused.
#[test]
fn an_unfocused_edit_is_synced_in_the_next_pass() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-unfocused", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    assert!(r.entry(a).sent.is_some(), "unchanged: kept");
    r.edit(a, 0, 0, "// renamed\n");
    r.pass();
    assert_eq!(r.entry(a).rev, r.ws.document(a).unwrap().revision());
    assert_eq!(r.stats().ranged, 1, "{:?}", r.stats());
    assert_eq!(r.stats().full_total(), 0);
    r.converges("log", a);
    // Focusing it again sends nothing more.
    let version = r.entry(a).version;
    r.ws.focus_buffer(a);
    r.pass();
    assert_eq!(r.entry(a).version, version);
}

/// R5: an unfocused document whose text moved and whose sync cannot go (its client degraded) drops the
/// text last sent, so the unfocused edit pins nothing.
#[test]
fn an_unfocused_edit_that_cannot_sync_drops_the_last_sent_text() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-unfocused-drop", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    assert!(r.entry(a).sent.is_some(), "unchanged: kept");
    r.c.lsp.get_mut(KEY).unwrap().degrade_for_test();
    r.edit(a, 0, 0, "// renamed\n");
    r.pass();
    assert!(r.entry(a).sent.is_none(), "moved while unfocused: dropped");
}

/// R4 lane accounting: a deferred text whose record is dropped (`:bw`) counts its bytes against the lane
/// bound; past it the next change is refused, which leaves that document's last-sent text unchanged and
/// degrades the client (D-079). Repeated `:bw` and `:e` against a stalled server so stay bounded.
#[test]
fn orphaned_texts_count_against_the_lane_and_degrade_past_it() {
    let script = Script {
        sync: "2",
        stall: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-orphan", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    r.edit(a, 0, 0, "x");
    r.pass();
    let big = "y".repeat(12 * 1024 * 1024);
    let mut cycles = 0;
    // Each cycle opens a 12 MiB file (its didOpen queued behind the blocked writer) and wipes it.
    while r.c.lsp[KEY].answers() {
        cycles += 1;
        assert!(cycles <= 5, "never degraded");
        let id = r.ws.add_buffer(big.as_bytes(), None);
        r.file(id, &format!("big{cycles}.rs"));
        r.ws.focus_buffer(id);
        r.pass();
        r.ws.focus_buffer(a);
        r.c.forget_buffer(id);
        let sent = r.entry(a).sent.as_ref().map(|s| s.snap.revision());
        r.edit(a, 0, 0, "x");
        r.pass();
        if !r.c.lsp[KEY].answers() {
            assert_eq!(
                r.entry(a).sent.as_ref().map(|s| s.snap.revision()),
                sent,
                "a refused change leaves the last-sent text"
            );
        }
    }
    assert!(cycles >= 2, "one orphan fits under the bound: {cycles}");
}

/// An edit made while the `didOpen` is still queued (the writer is blocked behind a large request to a
/// server that does not read) goes ranged: the loop scans the queued `didOpen`'s text once for a lone
/// `\r`, since a full text could only queue behind it. Once the server reads, its copy matches.
#[test]
fn an_edit_behind_a_queued_did_open_goes_ranged() {
    let script = Script {
        sync: "2",
        stall: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-sync-open-queued", &padded("fn main() {}\n"), script);
    let until = Instant::now() + HANG_GUARD;
    while !r.c.lsp[KEY].ready() {
        assert!(Instant::now() < until, "initialize never answered");
        r.c.lsp.get_mut(KEY).unwrap().poll(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    // A request far larger than a pipe buffer: the writer thread blocks writing it.
    let pad = "p".repeat(1024 * 1024);
    r.c.lsp
        .get_mut(KEY)
        .unwrap()
        .request("textDocument/hover", json!({ "pad": pad }).into())
        .expect("queued");
    let until = Instant::now() + HANG_GUARD;
    while !r.c.lsp[KEY].writer_idle() {
        assert!(Instant::now() < until, "the writer never took the request");
        std::thread::sleep(Duration::from_millis(1));
    }
    r.pass();
    let a = r.a;
    assert_eq!(r.entry(a).version, 1);
    assert_eq!(
        r.entry(a).sent.as_ref().map(|s| s.lone_cr.lone()),
        Some(None),
        "the didOpen is queued, not scanned"
    );
    r.edit(a, 11, 0, "x");
    r.pass();
    assert_eq!(r.stats().ranged, 1, "{:?}", r.stats());
    assert_eq!(r.stats().full_total(), 0);
    std::fs::write(r.dir.join("read.go"), b"").unwrap();
    let msgs = r.converges("log", a);
    let uri = r.entry(a).uri.clone();
    let order: Vec<(&str, bool)> = doc_msgs(&msgs, &uri)
        .map(|m| (method(m), ranged(m)))
        .collect();
    assert_eq!(
        order,
        [
            ("textDocument/didOpen", false),
            ("textDocument/didChange", true)
        ]
    );
}

/// #2256: a code action with an inline edit and a command sends the edit's `didChange`s, for every file it
/// changed that is open to the server (focused or not), before the `workspace/executeCommand` (as nvim
/// flushes its changes before a request), and the command's window records the versions after the edit:
/// the server computes the command's edit against the text the user sees, so judging that edit under
/// `Exact` does not decline it for the action's own edit.
#[test]
fn a_code_action_syncs_its_inline_edit_before_its_command() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-2256-action", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    // A second file open to the server, then unfocused.
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    r.settle(b);
    r.ws.focus_buffer(a);
    r.pass();
    let (uri_a, uri_b) = (r.entry(a).uri.clone(), r.entry(b).uri.clone());
    let insert = |uri: &str| {
        let target = crate::lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: None,
        };
        (target, vec![((0, 0), (0, 0), "// a\n".to_string())])
    };
    let action = crate::lsp::protocol::CodeAction {
        title: "fix".to_string(),
        edit: vec![insert(&uri_a), insert(&uri_b)].into(),
        command: Some(("x.fix".to_string(), json!([]).into())),
    };
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut status = Status::default();
    let mut recorded = Vec::new();
    r.c.actions_listed_now(&r.ws);
    r.c.apply_code_action(
        &action,
        &mut r.ws,
        &mut r.files,
        &mut highlighters,
        &mut crate::app::dispatch::ReadOnly::default(),
        &mut status,
        &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(r.ws.document(a).unwrap().bytes(), b"// a\nfn main() {}\n");
    assert_eq!(r.ws.document(b).unwrap().bytes(), b"// a\nfn b() {}\n");
    for id in [a, b] {
        let rev = r.ws.document(id).unwrap().revision();
        assert_eq!(r.entry(id).rev, rev, "synced before the command");
    }
    let mut sent: Vec<(std::path::PathBuf, i64)> =
        r.c.solicits.values().next().expect("a window").sent.clone();
    sent.sort();
    let mut want: Vec<_> = [a, b]
        .iter()
        .map(|id| {
            (
                crate::lsp::uri_to_path(&r.entry(*id).uri).unwrap(),
                r.entry(*id).version,
            )
        })
        .collect();
    want.sort();
    assert_eq!(sent, want, "the window records the versions after the edit");
    let until = Instant::now() + HANG_GUARD;
    let msgs = loop {
        let msgs = received(&r.dir.join("log"));
        if msgs.iter().any(|m| method(m) == "workspace/executeCommand") {
            break msgs;
        }
        assert!(
            Instant::now() < until,
            "the command never reached the server"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    let command = msgs
        .iter()
        .position(|m| method(m) == "workspace/executeCommand")
        .unwrap();
    for uri in [&uri_a, &uri_b] {
        let change = msgs.iter().rposition(|m| {
            method(m) == "textDocument/didChange"
                && m.pointer("/params/textDocument/uri")
                    .and_then(Value::as_str)
                    == Some(uri)
        });
        assert!(
            change.is_some_and(|i| i < command),
            "{uri}: didChange first"
        );
    }
    assert_eq!(copy(&msgs, &uri_a), Some(r.expected(a)));
    assert_eq!(copy(&msgs, &uri_b), Some(r.expected(b)));
}

impl Rig {
    /// Wipe buffer `id` as `:bw` does, and drain the workspace's lifecycle events into the coordinator as
    /// the session's drain does (`Session::drain_lifecycle`, RFC-0040 R3).
    fn wipe(&mut self, id: DocumentId) {
        assert!(self.ws.remove_buffer(id));
        for event in self.ws.take_lifecycle() {
            if let ruse_core::Lifecycle::BufferWiped(gone) = event {
                self.c.forget_buffer(gone);
                self.files.remove(&gone);
            }
        }
    }

    /// Wait until the recording server logged a message of `method`, and return the log.
    fn until_logged(&self, method_name: &str) -> Vec<Value> {
        let until = Instant::now() + HANG_GUARD;
        loop {
            let msgs = received(&self.dir.join("log"));
            if msgs.iter().any(|m| method(m) == method_name) {
                return msgs;
            }
            assert!(
                Instant::now() < until,
                "{method_name} never reached the server"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// #783 (RFC-0040 D1): a wiped buffer is closed on its server and its entry goes; the file opened again in
/// a new buffer is one `didOpen` after the `didClose`, and the server's copy is the new buffer's text.
#[test]
fn a_wiped_buffer_is_closed_and_reopening_it_opens_it_once() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-wipe", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    let uri = r.entry(a).uri.clone();
    let other = r.ws.add_buffer(&b"x\n"[..], None);
    r.ws.focus_buffer(other);
    r.wipe(a);
    assert!(r.c.lsp_docs.is_empty(), "the wiped buffer's entry goes");
    assert!(r.c.buffer_ids().all(|d| d != a));
    r.until_logged("textDocument/didClose");

    let again = r.ws.add_buffer(&b"fn again() {}\n"[..], None);
    r.file(again, "a.rs");
    r.ws.focus_buffer(again);
    r.pass();
    r.pass();
    assert_eq!(r.entry(again).uri, uri, "the same file, the same URI");
    let msgs = r.converges("log", again);
    let order: Vec<&str> = doc_msgs(&msgs, &uri).map(method).collect();
    assert_eq!(
        order,
        [
            "textDocument/didOpen",
            "textDocument/didClose",
            "textDocument/didOpen"
        ]
    );
    assert_eq!(r.c.lsp_docs.len(), 1);
}

/// #783: a buffer wiped before its server answered `initialize` was never seen open by it: its held
/// `didOpen` is dropped and no `didClose` goes.
#[test]
fn a_buffer_wiped_before_the_server_is_ready_is_never_opened() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-early", "fn main() {}\n", script);
    // The sync phase only: the client has taken nothing in, so it is not ready and holds the didOpen.
    let snap = r.ws.focused().doc.snapshot();
    let mut status = Status::default();
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    let pass = r.c.begin_pass(
        &r.ws,
        &r.files,
        &snap,
        Instant::now(),
        &mut status,
        &mut sched,
    );
    drop(pass);
    assert!(!r.c.lsp[KEY].ready());
    let a = r.a;
    let other = r.ws.add_buffer(&b"x\n"[..], None);
    r.ws.focus_buffer(other);
    r.wipe(a);
    r.until_ready();
    r.c.lsp
        .get_mut(KEY)
        .unwrap()
        .request("x/sentinel", json!({}).into())
        .expect("queued");
    let msgs = r.until_logged("x/sentinel");
    assert!(
        msgs.iter().all(|m| !method(m).starts_with("textDocument/")),
        "{msgs:?}"
    );
}

/// #783: a rename's edits reach the server as they are applied, ranged against the text last sent: the
/// buffer that is not focused without being focused again, and the focused one with it, so the server
/// never holds half of the edit.
#[test]
fn a_rename_syncs_the_unfocused_buffers_it_changed_at_once() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-rename", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let b = r.ws.add_buffer(padded("fn b() {}\n").as_bytes(), None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    r.settle(b);
    r.ws.focus_buffer(a);
    r.pass();
    r.drain();
    let (uri_a, uri_b) = (r.entry(a).uri.clone(), r.entry(b).uri.clone());
    let insert = |uri: &str| {
        let target = crate::lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: None,
        };
        (target, vec![((0, 3), (0, 3), "renamed_".to_string())])
    };
    let rev = r.ws.document(a).unwrap().revision();
    r.c.pending_rename = Some(ruse_core::Stamped::new(
        a,
        rev,
        1,
        vec![insert(&uri_a), insert(&uri_b)].into(),
    ));
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut status = Status::default();
    let mut recorded = Vec::new();
    let shown = r.ws.focused().doc.bytes().to_vec();
    let repaint = r.c.apply_pending(
        &mut r.ws,
        &mut r.files,
        &mut highlighters,
        &mut crate::app::dispatch::ReadOnly::default(),
        &shown,
        &mut status,
        &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(
        repaint,
        crate::app::repaint::Repaint::Now,
        "the rename was taken in"
    );
    assert_eq!(r.ws.focused_buffer(), a, "focus is restored");
    assert!(r
        .ws
        .document(b)
        .unwrap()
        .bytes()
        .starts_with(b"fn renamed_b()"));
    for id in [a, b] {
        let rev = r.ws.document(id).unwrap().revision();
        assert_eq!(r.entry(id).rev, rev, "synced at the apply");
    }
    assert!(
        r.entry(b).sent.is_some(),
        "its last-sent text is the new one"
    );
    assert_eq!(r.stats().ranged, 2, "{:?}", r.stats());
    assert_eq!(r.stats().full_total(), 0);
    r.converges("log", b);
    r.converges("log", a);
    // The next pass has nothing left to send.
    let version = r.entry(a).version;
    r.pass();
    assert_eq!(r.entry(a).version, version);
    let msgs = received(&r.dir.join("log"));
    assert_eq!(copy(&msgs, &uri_a), Some(r.expected(a)));
    assert_eq!(copy(&msgs, &uri_b), Some(r.expected(b)));
}

/// #783 budget: one unfocused sync builds ranged frames up to its budget; the documents past it go as
/// deferred full text (`burst`), and the client is not degraded. The budget is lowered to one byte, so
/// the first document goes ranged and every later one full.
#[test]
fn an_unfocused_sync_past_its_budget_sends_full_text() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-budget", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    let mut docs = Vec::new();
    for i in 0..4 {
        let id =
            r.ws.add_buffer(padded(&format!("fn f{i}() {{}}\n")).as_bytes(), None);
        r.file(id, &format!("f{i}.rs"));
        r.ws.focus_buffer(id);
        r.pass();
        r.settle(id);
        docs.push(id);
    }
    r.ws.focus_buffer(a);
    r.pass();
    r.drain();
    r.c.moved_budget = 1;
    let before = r.stats();
    for &id in &docs {
        r.edit(id, 0, 0, "// bufdo\n");
    }
    r.pass();
    let after = r.stats();
    assert_eq!(after.ranged - before.ranged, 1, "{after:?}");
    assert_eq!(
        after.full[Reason::Burst.index()] - before.full[Reason::Burst.index()],
        3,
        "{after:?}"
    );
    assert!(r.c.lsp[KEY].answers(), "not degraded");
    for &id in &docs {
        assert_eq!(r.entry(id).rev, r.ws.document(id).unwrap().revision());
        r.converges("log", id);
    }
}

/// #783: a document edited while not focused before its server answered `initialize` reaches the server
/// in the pass that takes the reply (`end_pass`), not at its next focus.
#[test]
fn an_unfocused_edit_made_while_the_server_starts_goes_with_its_reply() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-ready", "fn main() {}\n", script);
    let mut status = Status::default();
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    // The sync phase alone: the client has taken nothing in, so `a`'s didOpen is held.
    let snap = r.ws.focused().doc.snapshot();
    drop(r.c.begin_pass(
        &r.ws,
        &r.files,
        &snap,
        Instant::now(),
        &mut status,
        &mut sched,
    ));
    let a = r.a;
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.edit(a, 0, 0, "// edited\n");
    // The `initialize` reply is in the ingest lane before the pass that takes it.
    let until = Instant::now() + HANG_GUARD;
    while r.c.lsp[KEY].queued().0 == 0 {
        assert!(Instant::now() < until, "initialize never answered");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!r.c.lsp[KEY].ready());
    r.pass();
    assert!(r.c.lsp[KEY].ready());
    assert_eq!(
        r.entry(a).rev,
        r.ws.document(a).unwrap().revision(),
        "synced in the pass that took the reply"
    );
    r.converges("log", a);
}

/// #783: `:untrust` closes every document on its server before the server is shut down.
#[test]
fn untrust_closes_every_document() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-untrust", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let b = r.ws.add_buffer(&b"fn b() {}\n"[..], None);
    r.file(b, "b.rs");
    r.ws.focus_buffer(b);
    r.pass();
    assert_eq!(r.c.lsp_docs.len(), 2);
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    assert_eq!(r.c.revoke_trust(&mut sched), 1, "one server stopped");
    // The server is ended right after, so the count is read rather than its log.
    assert_eq!(r.c.closes, 2);
    assert!(r.c.lsp_docs.is_empty());
}

/// #2323: a second buffer on a URI already open to the server (two spellings of a file created after both
/// were loaded) sends no second `didOpen`. The server keeps one copy, which follows the buffer synced last
/// (the one focused, as its whole text), at versions that rise across both buffers.
#[test]
fn a_second_buffer_on_one_uri_shares_the_server_copy() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-2323-shared", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let twin = r.ws.add_buffer(padded("fn twin() {}\n").as_bytes(), None);
    r.file(twin, "a.rs");
    r.ws.focus_buffer(twin);
    r.pass();
    assert_eq!(r.entry(twin).uri, r.entry(a).uri);
    assert_eq!(r.entry(twin).version, 2, "the URI's next version");
    r.converges("log", twin);
    // Back to the first buffer: its text goes whole, and its edits then go ranged.
    r.ws.focus_buffer(a);
    r.pass();
    assert_eq!(r.entry(a).version, 3);
    r.settle(a);
    r.edit(a, 3, 4, "start");
    r.pass();
    assert_eq!(r.entry(a).version, 4);
    let msgs = r.converges("log", a);
    let uri = r.entry(a).uri.clone();
    let kinds: Vec<(&str, bool)> = doc_msgs(&msgs, &uri)
        .map(|m| (method(m), ranged(m)))
        .collect();
    assert_eq!(
        kinds,
        [
            ("textDocument/didOpen", false),
            ("textDocument/didChange", false),
            ("textDocument/didChange", false),
            ("textDocument/didChange", true),
        ]
    );
}

/// #783: while two buffers hold the same file's URI open to one server, wiping one sends no `didClose`;
/// wiping the last one does.
#[test]
fn a_shared_uri_is_closed_with_its_last_buffer() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-783-shared", "fn main() {}\n", script);
    r.pass();
    r.ready();
    let a = r.a;
    let twin = r.ws.add_buffer(&b"fn main() {}\n"[..], None);
    r.file(twin, "a.rs");
    r.ws.focus_buffer(twin);
    r.pass();
    assert_eq!(r.entry(twin).uri, r.entry(a).uri);
    let other = r.ws.add_buffer(&b"x\n"[..], None);
    r.ws.focus_buffer(other);
    r.wipe(twin);
    assert_eq!(r.c.closes, 0, "a still holds it open");
    r.wipe(a);
    assert_eq!(r.c.closes, 1);
    let msgs = r.until_logged("textDocument/didClose");
    assert_eq!(
        msgs.iter()
            .filter(|m| method(m) == "textDocument/didClose")
            .count(),
        1
    );
}

/// #2323 (review): wiping the shared buffer that sent the URI's highest version does not let the other
/// buffer's next change go at a lower version.
#[test]
fn versions_stay_monotonic_after_wiping_one_shared_buffer() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-review-shared-ver", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let twin = r.ws.add_buffer(padded("fn twin() {}\n").as_bytes(), None);
    r.file(twin, "a.rs");
    r.ws.focus_buffer(twin);
    r.pass();
    assert_eq!(r.entry(twin).version, 2);
    r.ws.focus_buffer(a);
    r.pass();
    r.settle(a);
    r.edit(a, 3, 4, "start");
    r.pass();
    r.edit(a, 3, 4, "again");
    r.pass();
    let high = r.entry(a).version;
    r.ws.focus_buffer(twin);
    r.wipe(a);
    r.pass();
    let v = r.entry(twin).version;
    assert!(
        v > high,
        "twin sent version {v} after the URI reached {high}"
    );
}

/// #2366 (review): before `initialize` is answered, two completions (the second supersedes the first),
/// dismissed, then an edit and a hover: the server's copy converges to the buffer.
#[test]
fn held_texts_converge_after_cancelled_completions() {
    let script = Script {
        sync: "2",
        hold_init: true,
        ..Script::default()
    };
    let mut r = Rig::new("lsp-review-held", &padded("fn main() {}\n"), script);
    r.pass();
    let a = r.a;
    let complete = |r: &mut Rig| {
        let snap = r.ws.focused().doc.bytes().to_vec();
        let rev = r.ws.focused().doc.revision();
        r.c.request_completion(
            &r.ws,
            &r.files,
            &snap,
            rev,
            crate::lsp::protocol::Trigger::Invoked,
        );
    };
    r.edit(a, 0, 0, "a");
    complete(&mut r);
    r.edit(a, 0, 0, "b");
    complete(&mut r);
    r.c.close_completion();
    r.edit(a, 0, 0, "c");
    let snapshot = r.ws.focused().doc.bytes().to_vec();
    let k = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('K'));
    let mut status = Status::default();
    assert!(r
        .c
        .on_normal_key(k, true, &r.ws, &r.files, &snapshot, &mut status));
    std::fs::write(r.dir.join("init.go"), b"").unwrap();
    r.until_ready();
    r.until_logged("textDocument/hover");
    r.pass();
    r.converges("log", a);
}

/// #2323 (review): on a URI two buffers share, a command's window records one version for the file, the
/// one whose text the server holds, and a server edit is judged by that buffer, not by the displaced one,
/// and applied to it, not to the first buffer on the path.
#[test]
fn a_shared_uri_is_judged_by_the_buffer_the_server_holds() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-2323-judge", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let twin = r.ws.add_buffer(padded("fn twin() {}\n").as_bytes(), None);
    r.file(twin, "a.rs");
    r.ws.focus_buffer(twin);
    r.pass();
    assert!(r.entry(a).displaced && !r.entry(twin).displaced);
    r.c.open_solicit(KEY, 1, 1, None, Some(0));
    let sent = r.c.solicits[&(KEY.to_string(), 1)].sent.clone();
    let path = crate::lsp::uri_to_path(&r.entry(twin).uri).unwrap();
    assert_eq!(sent, [(path, 2)], "one entry, the holder's version");
    let uri = r.entry(a).uri.clone();
    let edit = |version| {
        let target = crate::lsp::protocol::EditTarget {
            uri: uri.clone(),
            version: Some(version),
        };
        vec![(target, vec![((0, 0), (0, 0), "// x\n".to_string())])]
    };
    let Rig { c, ws, files, .. } = &mut r;
    let scope = c.edit_scope();
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut recorded = Vec::new();
    let mut apply = |version| {
        super::super::workspace_edit::apply_edit_for_test(
            edit(version),
            &scope,
            ws,
            files,
            &mut highlighters,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        )
    };
    assert_eq!(
        apply(1).map_err(|r| r.cause),
        Err(super::super::resource_ops::Cause::Stale),
        "the displaced buffer's version is stale"
    );
    assert_eq!(
        apply(2).map(|d| d.files),
        Ok(1),
        "the holder's version applies"
    );
    let text = |id| ws.document(id).unwrap().bytes().to_vec();
    assert!(
        text(twin).starts_with(b"// x\nfn twin() {}"),
        "the edit lands in the buffer the server holds"
    );
    assert!(
        text(a).starts_with(b"fn main() {}"),
        "not in the first buffer on the path"
    );
}

/// #2583: on a URI two buffers share, once the buffer whose text the server holds is wiped the other is
/// still displaced (`Holder::Nobody`): no buffer has the text the server computed its edits against. A
/// rename reply's `changes` entry (no version) for that URI is declined, naming the entry, as a versioned
/// one is; before, it opened the path and landed in the displaced buffer. nvim cannot reach this state:
/// it keeps one buffer per file name (probed on v0.13.0: two spellings give one buffer).
#[test]
fn an_unversioned_edit_for_a_uri_no_buffer_holds_is_declined() {
    let script = Script {
        sync: "2",
        ..Script::default()
    };
    let mut r = Rig::new("lsp-2583-nobody", &padded("fn main() {}\n"), script);
    r.pass();
    r.ready();
    let a = r.a;
    let twin = r.ws.add_buffer(padded("fn twin() {}\n").as_bytes(), None);
    r.file(twin, "a.rs");
    r.ws.focus_buffer(twin);
    r.pass();
    assert!(r.entry(a).displaced && !r.entry(twin).displaced);
    r.ws.focus_buffer(a);
    r.wipe(twin);
    assert!(
        r.entry(a).displaced,
        "the holder went; a is still displaced"
    );
    let before = r.ws.document(a).unwrap().bytes().to_vec();
    let uri = r.entry(a).uri.clone();
    let edit = |version| {
        let target = crate::lsp::protocol::EditTarget {
            uri: uri.clone(),
            version,
        };
        vec![(target, vec![((0, 0), (0, 0), "// x\n".to_string())])]
    };
    let Rig { c, ws, files, .. } = &mut r;
    let scope = c.edit_scope();
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut recorded = Vec::new();
    for version in [None, Some(0), Some(2)] {
        let done = super::super::workspace_edit::apply_edit_for_test(
            edit(version),
            &scope,
            ws,
            files,
            &mut highlighters,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        let refused = done.expect_err("declined");
        assert_eq!(
            (refused.index, refused.cause),
            (0, super::super::resource_ops::Cause::Stale),
            "version {version:?}"
        );
        assert!(refused.change.contains("a.rs"), "{}", refused.change);
    }
    assert_eq!(
        ws.document(a).unwrap().bytes(),
        &before[..],
        "the displaced buffer is not edited"
    );
}
