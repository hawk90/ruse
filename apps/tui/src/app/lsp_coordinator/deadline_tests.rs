//! #2362 item 3: every request kind has a deadline ([`LspKind::deadline`]). A request past it is retired,
//! sent `$/cancelRequest` and reported once per hung server; completion and its resolves expire silently.
//! The clock is given to `expire`, never waited for; the server never answers.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ruse_core::Workspace;
use serde_json::json;

use super::requests::{QUERY_DEADLINE, WORKSPACE_DEADLINE};
use super::tests::pend;
use super::{sync_poll, LspCoordinator, LspKind};
use crate::app::messages::Status;

/// The deadline of request `rid` to the fake server.
fn due(c: &LspCoordinator, key: &str, rid: i64) -> Instant {
    c.pending[&(key.to_string(), rid)]
        .deadline
        .expect("every kind has a deadline")
}

/// Every kind declares a deadline: the cursor and document questions and completion 10 s, the workspace
/// questions 30 s, a command 120 s (#2010).
#[test]
fn every_kind_declares_its_deadline() {
    let goto = LspKind::Goto {
        view: Workspace::new(&b""[..]).focused_view(),
        cursor: ruse_core::BytePos(0),
    };
    for kind in [
        LspKind::Hover,
        goto,
        LspKind::CodeAction,
        LspKind::Format,
        LspKind::Completion,
        LspKind::Resolve(0),
    ] {
        assert_eq!(kind.deadline(), Some(QUERY_DEADLINE), "{kind:?}");
    }
    for kind in [LspKind::References, LspKind::Rename] {
        assert_eq!(kind.deadline(), Some(WORKSPACE_DEADLINE), "{kind:?}");
    }
    assert_eq!(
        LspKind::ExecuteCommand.deadline(),
        Some(Duration::from_secs(120))
    );
}

/// A hung server is reported once: the newest of its requests due in a pass is shown as a warning with
/// code `lsp.request_timeout`, completion and resolve are never shown, and a later timeout is not shown
/// until the server replies to something. Every due request is retired and its task cancelled. A reply
/// to a timed-out request is dropped unseen.
#[test]
fn a_hung_server_is_reported_once_until_it_replies() {
    let ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let base = ws.document(doc).unwrap().revision();
    let mut c = LspCoordinator::new(PathBuf::from("/"), crate::trust::Trusted::test(true));
    let goto = LspKind::Goto {
        view: ws.focused_view(),
        cursor: ws.focused().view.cursor(),
    };
    for (rid, kind, method) in [
        (1, LspKind::Hover, "textDocument/hover"),
        (2, goto, "textDocument/definition"),
        (3, LspKind::References, "textDocument/references"),
        (4, LspKind::Completion, "textDocument/completion"),
        (5, LspKind::Format, "textDocument/formatting"),
        (6, LspKind::Resolve(0), "completionItem/resolve"),
    ] {
        pend(&mut c, &ws, rid, kind, doc);
        c.open_task("fake", rid, method, doc, base);
    }
    let pending = |c: &LspCoordinator| {
        let mut ids: Vec<i64> = c.pending.keys().map(|(_, rid)| *rid).collect();
        ids.sort_unstable();
        ids
    };

    // Before the first deadline: nothing.
    let mut status = Status::default();
    c.expire(due(&c, "fake", 1) - Duration::from_millis(1), &mut status);
    assert_eq!(status.text(), "");
    assert_eq!(pending(&c), [1, 2, 3, 4, 5, 6]);

    // Past the 10 s ones: all five retired, one message, for the newest the user made (formatting).
    c.expire(due(&c, "fake", 6), &mut status);
    assert_eq!(pending(&c), [3], "references waits for its 30 s");
    assert_eq!(c.tasks.ended(), (0, 5), "cancelled, not finished");
    assert_eq!(
        status.text(),
        "formatting timed out: no reply from fake in 10 s"
    );
    assert_eq!(status.code(), Some(crate::codes::LSP_REQUEST_TIMEOUT));
    assert_eq!(status.history().codes().len(), 1, "one message for the lot");

    // The references past its 30 s: retired, not shown, the server already reported hung.
    c.expire(due(&c, "fake", 3), &mut status);
    assert!(c.pending.is_empty());
    assert_eq!(c.tasks.ended(), (0, 6));
    assert_eq!(status.history().codes().len(), 1, "reported once");

    // A late reply to the hover: nothing pending, nothing shown. The server answered, so it is no longer
    // hung: its next timeout is shown.
    let mut drained = sync_poll::Drained::default();
    let polled = crate::lsp::client::Polled {
        responses: vec![(1, json!({"contents": "late"}).into())],
        ..Default::default()
    };
    let mut late = Status::default();
    c.ingest(&ws, "fake", polled, (doc, None), &mut late, &mut drained);
    assert_eq!(late.text(), "");
    assert!(c.hover_panel.is_none(), "the late hover is not shown");
    pend(&mut c, &ws, 7, LspKind::Rename, doc);
    c.expire(due(&c, "fake", 7), &mut status);
    assert_eq!(
        status.text(),
        "rename timed out: no reply from fake in 30 s"
    );
    assert_eq!(status.history().codes().len(), 2);

    // Completion alone never shows a timeout.
    let mut quiet = Status::default();
    pend(&mut c, &ws, 8, LspKind::Completion, doc);
    c.expire(due(&c, "fake", 8), &mut quiet);
    assert!(c.pending.is_empty());
    assert_eq!(quiet.text(), "");
}

/// Two hung servers are each reported, in one pass.
#[test]
fn each_hung_server_is_reported() {
    let ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let mut c = LspCoordinator::new(PathBuf::from("/"), crate::trust::Trusted::test(true));
    pend(&mut c, &ws, 1, LspKind::Hover, doc);
    let hover = c.pending.remove(&("fake".to_string(), 1)).unwrap();
    c.pending.insert(("other".to_string(), 1), hover);
    pend(&mut c, &ws, 2, LspKind::CodeAction, doc);
    let last = due(&c, "fake", 2);
    let mut status = Status::default();
    c.expire(last, &mut status);
    let texts: Vec<&str> = status.history().last(None).collect();
    assert_eq!(
        texts,
        [
            "hover timed out: no reply from other in 10 s",
            "code actions timed out: no reply from fake in 10 s",
        ]
    );
}

/// A timeout that shows nothing (the server already reported hung, or a completion) takes the request's
/// progress echo off the line, so `renaming → x…` does not stay there; a message given since is kept.
#[test]
fn a_quiet_timeout_clears_its_progress_echo() {
    let ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let mut c = LspCoordinator::new(PathBuf::from("/"), crate::trust::Trusted::test(true));
    c.hung.insert("fake".to_string());
    let mut status = Status::default();
    pend(&mut c, &ws, 1, LspKind::Rename, doc);
    c.echo_progress("renaming → x…".to_string(), &mut status);
    c.expire(due(&c, "fake", 1), &mut status);
    assert!(c.pending.is_empty());
    assert_eq!(status.text(), "", "the echo went with the request");

    pend(&mut c, &ws, 2, LspKind::Completion, doc);
    c.echo_progress("completing…".to_string(), &mut status);
    c.expire(due(&c, "fake", 2), &mut status);
    assert_eq!(status.text(), "", "a silent completion timeout too");

    // Another message since the echo: kept.
    pend(&mut c, &ws, 3, LspKind::Format, doc);
    c.echo_progress("formatting…".to_string(), &mut status);
    status.info("written");
    c.expire(due(&c, "fake", 3), &mut status);
    assert_eq!(status.text(), "written");
}

/// A server whose requests are retired with it (it ended, or `:lsp restart`) is no longer hung: its
/// successor's first timeout is shown.
#[test]
fn retiring_a_servers_requests_clears_its_hung_mark() {
    let ws = Workspace::new(&b"fn main() {}\n"[..]);
    let doc = ws.focused_buffer();
    let mut c = LspCoordinator::new(PathBuf::from("/"), crate::trust::Trusted::test(true));
    c.hung.insert("fake".to_string());
    pend(&mut c, &ws, 1, LspKind::Hover, doc);
    assert!(c
        .fail_requests_as("fake", "language server exited", false)
        .is_none());
    assert!(c.pending.is_empty());
    assert!(!c.hung.contains("fake"));
}

#[cfg(unix)]
mod wire {
    use super::*;
    use crate::app::lsp_coordinator::tests::fake_server;
    use crate::app::lsp_coordinator::HANG_GUARD;
    use crate::lsp;
    use serde_json::Value;

    const KEY: &str = "rust-analyzer";

    /// What the server read, as `(method, id)`: a request's own id, a `$/cancelRequest`'s target id.
    fn read(log: &std::path::Path, n: usize) -> Vec<(String, i64)> {
        let begun = Instant::now();
        loop {
            let bytes = std::fs::read(log).unwrap_or_default();
            let mut cur = std::io::Cursor::new(bytes);
            let mut out = Vec::new();
            while let Ok(Some(v)) = lsp::codec::read_frame(&mut cur) {
                let method = v.get("method").and_then(Value::as_str).map(str::to_string);
                let id = v
                    .get("id")
                    .or_else(|| v.pointer("/params/id"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if let Some(method) = method {
                    out.push((method, id));
                }
            }
            if out.len() >= n {
                return out;
            }
            assert!(
                begun.elapsed() < HANG_GUARD,
                "the server never read: {out:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A server that reads and never answers: a hover and a references request past their deadlines are
    /// each sent `$/cancelRequest`, in deadline order, and the user is told once.
    #[test]
    fn a_request_past_its_deadline_is_cancelled_on_the_wire() {
        let dir = crate::TestDir::new("lsp-2362-deadline");
        let log = dir.join("in.log");
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // fd 3 keeps the server's stdout open once `cat` records its input, so it has not ended.
        let script = format!("exec 3>&1; exec cat >'{}'", log.display());
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        c.lsp.get_mut(KEY).unwrap().assume_ready();
        let send =
            |c: &mut LspCoordinator, method, kind| c.send(KEY, method, json!({}).into(), kind, doc);
        assert_eq!(
            send(&mut c, "textDocument/references", LspKind::References),
            Some(2)
        );
        assert_eq!(send(&mut c, "textDocument/hover", LspKind::Hover), Some(3));

        let mut status = Status::default();
        c.expire(due(&c, KEY, 3), &mut status);
        assert_eq!(
            status.text(),
            "hover timed out: no reply from rust-analyzer in 10 s"
        );
        c.expire(due(&c, KEY, 2), &mut status);
        assert!(c.pending.is_empty());
        assert_eq!(status.history().codes().len(), 1);

        let want: Vec<(String, i64)> = [
            ("initialize", 1),
            ("textDocument/references", 2),
            ("textDocument/hover", 3),
            ("$/cancelRequest", 3),
            ("$/cancelRequest", 2),
        ]
        .into_iter()
        .map(|(m, id)| (m.to_string(), id))
        .collect();
        assert_eq!(read(&log, want.len()), want);
    }

    /// A server slow to answer `initialize` holds the requests made meanwhile (#2366): one past its
    /// deadline is reported as any other and leaves the held queue, so when the `initialize` reply comes
    /// and the queue is flushed it is not sent, and no `$/cancelRequest` goes for it. Becoming ready
    /// clears the server's hung mark, so its first timeout at work is shown.
    #[test]
    fn a_request_held_before_initialize_times_out_and_is_never_sent() {
        held_request_times_out("lsp-2362-held", false);
    }

    /// #2526: the same with the `initialize` reply already in the lane at the deadline, unread. The lane
    /// grace is for a reply that may be queued; a held request was never written, so none is: it expires
    /// at its deadline all the same, and is never written once the reply is read.
    #[test]
    fn a_held_request_expires_with_the_initialize_reply_queued() {
        held_request_times_out("lsp-2526-held-queued", true);
    }

    /// #2526: a command held behind `initialize` has its window closed with its timeout at the deadline,
    /// though the `initialize` reply waits in the lane: nothing queued can answer a command not written.
    #[test]
    fn a_held_command_closes_its_window_with_the_initialize_reply_queued() {
        let dir = crate::TestDir::new("lsp-2526-held-command");
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let cue = dir.join("cue");
        let script = format!(
            "while [ ! -e '{}' ]; do sleep 0.01; done; \
             printf 'Content-Length: {}\\r\\n\\r\\n%s' '{init}'; exec 3>&1; exec cat >/dev/null",
            cue.display(),
            init.len(),
        );
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let command = c.send(
            KEY,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2), "held");
        std::fs::write(&cue, b"").unwrap();
        let begun = Instant::now();
        while c.queued(KEY).map(|q| q.0) != Some(init.len()) {
            assert!(begun.elapsed() < HANG_GUARD, "the reply never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut status = Status::default();
        c.expire(due(&c, KEY, 2), &mut status);
        assert!(c.pending.is_empty(), "the command expired");
        assert!(c.solicits.is_empty(), "and its window closed with it");
        assert!(
            status.text().starts_with("command timed out"),
            "{}",
            status.text()
        );
    }

    /// The server answers `initialize` once the test writes `cue`: after the deadline is checked, or, with
    /// `queued_first`, before it, the reply then waited for in the lane. The order is an event either way.
    fn held_request_times_out(name: &str, queued_first: bool) {
        let dir = crate::TestDir::new(name);
        let log = dir.join("in.log");
        let cue = dir.join("cue");
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let script = format!(
            "while [ ! -e '{}' ]; do sleep 0.01; done; \
             printf 'Content-Length: {}\\r\\n\\r\\n%s' '{init}'; exec 3>&1; exec cat >'{}'",
            cue.display(),
            init.len(),
            log.display()
        );
        let queued = |c: &LspCoordinator| {
            let begun = Instant::now();
            while c.queued(KEY).map(|q| q.0) != Some(init.len()) {
                assert!(begun.elapsed() < HANG_GUARD, "the reply never queued");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let hover = c.send(
            KEY,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(hover, Some(2));
        if queued_first {
            std::fs::write(&cue, b"").unwrap();
            queued(&c);
        }
        let mut status = Status::default();
        c.expire(due(&c, KEY, 2), &mut status);
        assert!(c.pending.is_empty());
        assert_eq!(
            status.text(),
            "hover timed out: no reply from rust-analyzer in 10 s"
        );
        assert!(c.hung.contains(KEY));

        // The `initialize` reply is taken in: the held queue is flushed, and the server is not hung.
        std::fs::write(&cue, b"").unwrap();
        queued(&c);
        let begun = Instant::now();
        let files = crate::app::dispatch::Files::new();
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(&ws, &files, &snap, Instant::now(), &mut status, &mut sched);
        c.take_all(&ws, &mut pass, &mut status);
        c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
        assert!(c.lsp[KEY].ready());
        assert!(!c.hung.contains(KEY), "ready clears the hung mark");

        // A last request: the writer keeps order, so the hover or its cancel would be read before it.
        let refs = c.send(
            KEY,
            "textDocument/references",
            json!({}).into(),
            LspKind::References,
            doc,
        );
        assert_eq!(refs, Some(3));
        let read = loop {
            let read = read(&log, 1);
            if read.iter().any(|(m, _)| m == "textDocument/references") {
                break read;
            }
            assert!(begun.elapsed() < HANG_GUARD, "never read: {read:?}");
            std::thread::sleep(Duration::from_millis(1));
        };
        let requests: Vec<(String, i64)> = read.into_iter().filter(|(_, id)| *id != 0).collect();
        let want: Vec<(String, i64)> = [("initialize", 1), ("textDocument/references", 3)]
            .into_iter()
            .map(|(m, id)| (m.to_string(), id))
            .collect();
        assert_eq!(requests, want, "the hover never went, nor a cancel of it");
    }

    /// A server whose lane never empties (a flood) still has its request expired, `LANE_GRACE` past the
    /// deadline: before that the reply may be queued unread, after it the timeout is not held off.
    #[test]
    fn a_flooding_server_expires_its_request_after_the_lane_grace() {
        let dir = crate::TestDir::new("lsp-2362-flood");
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // One notification queued and never read here: the lane holds a message throughout.
        let note =
            r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":4,"message":"x"}}"#;
        let script = format!(
            "printf 'Content-Length: {}\\r\\n\\r\\n%s' '{note}'; exec 3>&1; exec cat >'{}'",
            note.len(),
            dir.join("in.log").display()
        );
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        c.lsp.get_mut(KEY).unwrap().assume_ready();
        let hover = c.send(
            KEY,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(hover, Some(2));
        let begun = Instant::now();
        while c.queued(KEY).map(|q| q.0) != Some(note.len()) {
            assert!(begun.elapsed() < HANG_GUARD, "the message never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let deadline = due(&c, KEY, 2);
        let grace = sync_poll::LANE_GRACE;
        let mut status = Status::default();
        c.expire(deadline + grace - Duration::from_millis(1), &mut status);
        assert_eq!(
            c.pending.len(),
            1,
            "within the grace the lane may hold the reply"
        );
        c.expire(deadline + grace, &mut status);
        assert!(
            c.pending.is_empty(),
            "past it, the flood does not hold it off"
        );
        assert_eq!(
            status.text(),
            "hover timed out: no reply from rust-analyzer in 10 s"
        );
    }

    /// Under a flood a command expires `LANE_GRACE` past its deadline, and its edit window closes with it:
    /// once the user is told a later edit is declined, a `workspace/applyEdit` is declined.
    #[test]
    fn a_flooded_command_closes_its_window_with_its_timeout() {
        let dir = crate::TestDir::new("lsp-2362-flood-command");
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let note =
            r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":4,"message":"x"}}"#;
        let script = format!(
            "printf 'Content-Length: {}\\r\\n\\r\\n%s' '{note}'; exec 3>&1; exec cat >'{}'",
            note.len(),
            dir.join("in.log").display()
        );
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        c.lsp.get_mut(KEY).unwrap().assume_ready();
        let command = c.send(
            KEY,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2));
        let begun = Instant::now();
        while c.queued(KEY).map(|q| q.0) != Some(note.len()) {
            assert!(begun.elapsed() < HANG_GUARD, "the message never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let deadline = due(&c, KEY, 2);
        let grace = sync_poll::LANE_GRACE;
        let mut status = Status::default();
        c.expire(deadline + grace - Duration::from_millis(1), &mut status);
        assert_eq!(
            (c.pending.len(), c.solicits.len()),
            (1, 1),
            "within the grace: open"
        );
        c.expire(deadline + grace, &mut status);
        assert!(c.pending.is_empty(), "the command expired");
        assert!(c.solicits.is_empty(), "and its window closed with it");
        assert!(
            status.text().starts_with("command timed out"),
            "{}",
            status.text()
        );

        let polled = crate::lsp::client::Polled {
            apply_edits: vec![(
                json!("s1").into(),
                json!({"edit": {"changes": {}}}).into(),
                0,
            )],
            ..Default::default()
        };
        let mut drained = sync_poll::Drained::default();
        c.ingest(&ws, KEY, polled, (doc, None), &mut status, &mut drained);
        let edit = c
            .pending_server_edits
            .pop()
            .expect("the applyEdit is stashed");
        assert!(
            edit.sent.is_none(),
            "unsolicited: it is declined when applied"
        );
    }
}
