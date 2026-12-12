//! RFC-0046 against fake servers: `sh` scripts that end, crash or stop talking on cue and end on EOF on
//! their stdin (#2311). The passes run on an injected clock where a grace or a deadline is the subject;
//! a test waits only for the fake process itself, under [`HANG_GUARD`].
#![cfg(unix)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ruse_core::Workspace;
use serde_json::json;

use super::super::tests::{fake_server, run_without_keys};
use super::super::{LspCoordinator, LspKind, HANG_GUARD};
use super::ServerState;
use crate::app::dispatch::Files;
use crate::app::messages::Status;
use crate::sched::{LaneKey, Mode, Scheduler, Step};

const RA: &str = "rust-analyzer";

/// One pass as the session runs it in `Mode::Wake`, begun at `now`: the sync phase, the scheduler's
/// ingest, then the apply phase.
pub(super) fn pass_at(
    c: &mut LspCoordinator,
    ws: &mut Workspace,
    files: &Files,
    sched: &mut Scheduler,
    status: &mut Status,
    now: Instant,
) {
    let snap = ws.focused().doc.snapshot();
    let mut pass = c.begin_pass(ws, files, &snap, now, status, sched);
    let start = Instant::now();
    sched.ingest(&mut || start.elapsed(), &mut |key| match key {
        LaneKey::Lsp(server) => c.take_one(ws, server, &mut pass, status),
        LaneKey::Pty(_) => Step::Dry,
    });
    c.end_pass(ws, files, &snap, pass, status, sched);
}

/// Wait (for the fake process, never for a grace) until `done`.
pub(super) fn wait(mut done: impl FnMut() -> bool, what: &str) {
    let until = Instant::now() + HANG_GUARD;
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A coordinator in a directory that does not exist, a workspace, and a woken scheduler.
fn rig(name: &str) -> (LspCoordinator, Workspace, Scheduler) {
    let c = LspCoordinator::new(PathBuf::from(format!("/nonexistent-ruse-{name}")), true);
    (
        c,
        Workspace::new(&b"fn main() {}\n"[..]),
        Scheduler::new(Mode::Wake),
    )
}

/// A `publishDiagnostics` frame for the fake server's document, with one error, printed by `sh`.
fn publish() -> String {
    let body = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
        "uri":"file:///nonexistent-ruse-exit/a.rs","diagnostics":[{"range":{
            "start":{"line":0,"character":0},"end":{"line":0,"character":2}},
            "severity":1,"message":"boom"}]}})
    .to_string();
    format!(
        "printf 'Content-Length: {}\\r\\n\\r\\n%s' '{body}'",
        body.len()
    )
}

/// RFC-0046 test 4 (and the reap of test 3): a server killed with requests and a command window in flight
/// leaves nothing behind once its end is settled: no lane under its key, no pending request, window or
/// task, no client, and its process is ended and reaped. Its requests fail with one message.
#[test]
fn an_ended_client_leaves_no_lane_request_window_or_process() {
    let (mut c, mut ws, mut sched) = rig("survivors");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    fake_server(
        &mut c,
        &mut sched,
        "exec 3>&1; exec cat >/dev/null",
        doc,
        rev,
    );
    let hover = c.send(RA, "textDocument/hover", json!({}), LspKind::Hover, doc);
    let command = c.send(
        RA,
        "workspace/executeCommand",
        json!({}),
        LspKind::ExecuteCommand,
        doc,
    );
    assert_eq!((hover, command), (Some(2), Some(3)));
    assert_eq!((c.pending.len(), c.solicits.len()), (2, 1));
    let pid = libc::pid_t::try_from(c.lsp[RA].pid()).expect("a pid");
    // SAFETY: SIGKILL to the fake server this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    let mut status = Status::default();
    run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
        c.lsp.is_empty()
    });
    assert!(sched.lanes().is_empty(), "its lanes closed");
    assert!(c.pending.is_empty() && c.solicits.is_empty());
    assert_eq!(c.tasks().running().count(), 0);
    assert!(!crate::lsp::process::is_live(pid), "its group was ended");
    assert!(crate::reap::peek(pid).is_err(), "and reaped");
    let shown: Vec<&str> = status.history().last(None).collect();
    assert_eq!(
        shown
            .iter()
            .filter(|m| m.starts_with("command failed"))
            .count(),
        1,
        "{shown:?}"
    );
    assert!(shown.contains(&"language server rust-analyzer quit with exit code 0 and signal 9"));
}

/// RFC-0046 test 5: a crashed server's diagnostics go with it: the ones stored, the publish it wrote last
/// (stashed in the pass that settles it, or already converting on the pool), so the buffer shows none.
#[test]
fn a_crashed_servers_diagnostics_stored_stashed_or_converting_go() {
    let (mut c, mut ws, mut sched) = rig("diags");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    let dir = crate::TestDir::new("lsp-crash-diags");
    let go = dir.join("go");
    let p = publish();
    let script = format!(
        "{p}; while [ ! -e '{}' ]; do sleep 0.01; done; {p}; exit 3",
        go.display()
    );
    fake_server(&mut c, &mut sched, &script, doc, rev);
    let mut status = Status::default();
    let files = Files::new();
    wait(
        || {
            pass_at(
                &mut c,
                &mut ws,
                &files,
                &mut sched,
                &mut status,
                Instant::now(),
            );
            c.settle_diagnostics(&mut ws, &mut sched);
            !c.diagnostics_for(doc).is_empty()
        },
        "the first publish was never stored",
    );
    std::fs::write(&go, b"").expect("write");
    run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
        c.lsp.is_empty()
    });
    c.settle_diagnostics(&mut ws, &mut sched);
    assert!(c.diagnostics_for(doc).is_empty(), "no diagnostics are left");
    assert_eq!(c.diag_jobs.in_flight(), 0);
}

/// RFC-0046 test 8a: the cause is known before the drop. A server that closes its stdout and exits a
/// moment later is not ended at the EOF: its exit is seen within the grace, so exit 101 is a crash,
/// reported with its status, and exit 0 is a clean stop, with no message.
#[test]
fn an_exit_after_the_eof_is_seen_before_the_client_is_dropped() {
    for (code, crashed) in [(101, true), (0, false)] {
        let (mut c, mut ws, mut sched) = rig("eof-exit");
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let script = format!("exec >&-; read l; exit {code}");
        fake_server(&mut c, &mut sched, &script, doc, rev);
        let mut status = Status::default();
        run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
            c.lsp.is_empty()
        });
        let shown: Vec<&str> = status.history().last(None).collect();
        if crashed {
            assert_eq!(
                shown,
                ["language server rust-analyzer quit with exit code 101 and signal 0"]
            );
            assert_eq!(
                status.history().codes(),
                [Some(crate::codes::LSP_SERVER_CRASHED)]
            );
            assert!(matches!(c.supervised[RA].state, ServerState::Failed { .. }));
        } else {
            assert!(shown.is_empty(), "{shown:?}");
            assert_eq!(c.supervised[RA].state, ServerState::Stopped);
        }
    }
}

/// RFC-0046 test 8: a server that closes its stdout and keeps running is retired at the EOF (its client
/// stays in the map), counted as a crash once the exit grace has run out on the injected clock with no
/// exit seen, and then ended: its group goes, and the message names the closed output.
#[test]
fn a_server_that_closes_its_output_and_runs_on_is_ended_after_the_grace() {
    let (mut c, mut ws, mut sched) = rig("silent");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    fake_server(
        &mut c,
        &mut sched,
        "exec >&-; exec cat >/dev/null",
        doc,
        rev,
    );
    let pid = libc::pid_t::try_from(c.lsp[RA].pid()).expect("a pid");
    wait(|| c.lsp[RA].ended(), "the EOF was never seen");
    let files = Files::new();
    let mut status = Status::default();
    let t = Instant::now();
    pass_at(&mut c, &mut ws, &files, &mut sched, &mut status, t);
    let ms = Duration::from_millis;
    pass_at(
        &mut c,
        &mut ws,
        &files,
        &mut sched,
        &mut status,
        t + ms(1999),
    );
    assert!(c.lsp.contains_key(RA), "within the grace it stays");
    assert!(sched.lanes().is_empty(), "retired at the EOF");
    assert!(status.history().last(None).next().is_none());
    pass_at(
        &mut c,
        &mut ws,
        &files,
        &mut sched,
        &mut status,
        t + ms(2000),
    );
    assert!(c.lsp.is_empty(), "ended at the grace");
    assert!(
        crate::reap::peek(pid).is_err(),
        "its group was ended and reaped"
    );
    assert_eq!(
        status.text(),
        "language server rust-analyzer closed its output and did not exit"
    );
    assert_eq!(status.code(), Some(crate::codes::LSP_SERVER_CRASHED));
}
