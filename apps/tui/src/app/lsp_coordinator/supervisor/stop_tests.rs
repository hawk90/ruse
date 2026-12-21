//! RFC-0050 slice 2 (#2528) against fake `sh` servers: every in-session stop runs as a record the loop steps,
//! and a kind it holds is not started until the stop is done (D-087). A stop is held on its server's
//! reply, not on time: the tests give it a shutdown grace past [`HANG_GUARD`] (`hold_shutdown`), so the
//! reaper's watch never signals the held server, and the server answers `shutdown` only once the test
//! creates its cue file (#2297). The passes after the cue run with no key, woken only by the scheduler's
//! wake and the coordinator's timers, as the loop is ([`run_without_keys`], INV-WAKE).

use std::time::{Duration, Instant};

use serde_json::json;

use super::tests::{server, Rig, CHANGES};
use super::ServerState;
use crate::app::lsp_coordinator::HANG_GUARD;
use crate::app::messages::Status;
use crate::input::LspSub;
use crate::lsp::client::{hold_shutdown, STOP_BATCHES};
use crate::lsp::LspClient;

const RA: &str = "rust-analyzer";

/// After `initialize`, record what it reads to `log<pid>`, and answer `shutdown` (request 2: nothing else
/// was asked of it) once `{d}/<cue>` exists; it ends at the EOF of its stdin, which `exit` gives it. The
/// reader dups stdin to fd 3 first: dash (Linux's `sh`) gives a background list /dev/null as its stdin
/// before its own redirections, so `cat <&0 &` would read nothing there, and the server would end at its
/// reply instead of at `exit`.
fn answers_shutdown_on(cue: &str) -> String {
    let reply = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
    server(
        "{}",
        &format!(
            "exec 3<&0; cat <&3 >\"{{d}}/log$$\" & while [ ! -e '{{d}}/{cue}' ]; do sleep 0.01; done; \
             printf 'Content-Length: {}\\r\\n\\r\\n%s' '{reply}'; wait",
            reply.len()
        ),
    )
}

/// After `initialize`, record what it reads to `log<pid>`, answer nothing, and end at the EOF of its stdin,
/// the shell keeping its stdout open meanwhile. The `exit 0` keeps `cat` from being the script's last
/// command: dash (Linux's `sh`) runs the last command of `sh -c` by `exec`, and `cat`'s redirection would
/// then close the server's stdout at once, so the server would read as ended before it was stopped.
const LOGS_UNTIL_EOF: &str = "cat >\"{d}/log$$\"; exit 0";

/// Whether the rig's `rust-analyzer` is up and answered `initialize`.
fn ready(r: &Rig) -> bool {
    r.c.lsp.get(RA).is_some_and(LspClient::ready)
}

/// The pid of the rig's live `rust-analyzer`.
fn pid(r: &Rig) -> libc::pid_t {
    libc::pid_t::try_from(r.c.lsp[RA].pid()).expect("a pid")
}

/// The methods the server with `pid` read, in order (its `log<pid>`).
fn methods(r: &Rig, pid: libc::pid_t) -> Vec<String> {
    r.sent(&format!("log{pid}"))
        .iter()
        .filter_map(|m| m["method"].as_str().map(str::to_string))
        .collect()
}

/// The loop with no key typed: a pass, then a wait for the scheduler's wake or the coordinator's timer
/// (`wake_ms`), and again until `done`. A pass that nothing would bring fails as a block.
fn run_without_keys(r: &mut Rig, what: &str, done: impl Fn(&Rig) -> bool) {
    let begun = Instant::now();
    loop {
        r.pass();
        if done(r) {
            return;
        }
        assert!(begun.elapsed() < HANG_GUARD, "{what}: never done");
        let timer = r.c.wake_ms(Instant::now()).map(Duration::from_millis);
        let asleep = Instant::now();
        // `done` may watch what the server wrote (a file), which lands after the pass that sent it and
        // wakes nothing: it is checked while the loop would sleep, too.
        while !r.sched.woken() && timer.is_none_or(|t| asleep.elapsed() < t) && !done(r) {
            assert!(
                asleep.elapsed() < HANG_GUARD,
                "{what}: the loop would block (no wake, timer {timer:?})"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Run `:lsp {sub} {names}`; what it showed.
fn run(r: &mut Rig, sub: LspSub, names: &[&str]) -> Status {
    let names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
    let mut status = Status::default();
    r.c.lsp_cmd(sub, &names, &r.ws, &r.files, &mut status, &mut r.sched);
    status
}

/// A rig whose `rust-analyzer` answers `shutdown` only on the cue `go`, with `a.rs` open to it, ready, and
/// every stop held past the hang guard.
fn held_rig(name: &str) -> (Rig, ruse_core::DocumentId) {
    hold_shutdown(Some(HANG_GUARD));
    let mut r = Rig::new(name);
    r.serve(&answers_shutdown_on("go"));
    let a = r.open("a.rs");
    r.until("never ready", ready);
    (r, a)
}

/// T4 (and T3 at the coordinator): `:lsp restart` with the old server held on `shutdown` leaves the kind
/// `Recovering { due: Some(t) }` across passes, its timer the stop's own (not `Some(0)`), and starts
/// nothing; once the stop is done the restart runs with no key, exactly once. The gate is the `due` one:
/// the spawn backstop never fires (`lsp.spawn_held`).
#[test]
fn a_restart_waits_for_the_old_stop_and_starts_once() {
    let (mut r, _) = held_rig("stop-restart");
    let old = pid(&r);
    let lines = crate::log::tests::Capture::run(|| {
        assert_eq!(run(&mut r, LspSub::Restart, &[]).text(), "");
        assert!(r.c.lsp.is_empty() && r.c.held(RA));
        for _ in 0..3 {
            r.pass();
            assert!(
                matches!(
                    r.c.supervised[RA].state,
                    ServerState::Recovering {
                        attempt: 0,
                        due: Some(_)
                    }
                ),
                "{:?}",
                r.c.supervised[RA].state
            );
        }
        assert_eq!(r.spawns(), 1, "nothing started while the old server stops");
        assert!(
            !r.sched.lanes().is_empty(),
            "its lanes stay open until the stop is done"
        );
        let ms = r.c.wake_ms(Instant::now());
        assert!(
            ms.is_some_and(|ms| ms > 1000),
            "the stop's timer only: {ms:?}"
        );
        r.touch("go");
        run_without_keys(&mut r, "the restart never ran", ready);
    });
    assert!(
        crate::child::reap::peek(old).is_err(),
        "the old server was reaped first"
    );
    let got = methods(&r, old);
    let shutdown = got.iter().position(|m| m == "shutdown").expect("shutdown");
    assert_eq!(&got[shutdown..], ["shutdown", "exit"], "{got:?}");
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.spawns(), 2, "exactly one new server");
    assert!(
        !lines.iter().any(|l| l.contains("lsp.spawn_held")),
        "the spawn backstop fired: {lines:#?}"
    );
    hold_shutdown(None);
}

/// T5: `:lsp enable` right after `:lsp disable`, its stop in flight, makes the kind due but starts
/// nothing until the stop is done; then it starts with no key.
#[test]
fn enable_after_disable_waits_for_the_stop() {
    let (mut r, _) = held_rig("stop-enable");
    assert_eq!(run(&mut r, LspSub::Disable, &[]).text(), "");
    assert_eq!(run(&mut r, LspSub::Enable, &[RA]).text(), "");
    for _ in 0..3 {
        r.pass();
        assert!(matches!(
            r.c.supervised[RA].state,
            ServerState::Recovering { due: Some(_), .. }
        ));
    }
    assert_eq!(r.spawns(), 1);
    r.touch("go");
    run_without_keys(&mut r, "enable never started it", ready);
    assert_eq!(r.spawns(), 2);
    hold_shutdown(None);
}

/// T6: `:untrust` with the server held on `shutdown` cuts it off in its own pass: the coordinator holds
/// no client, a diagnostic it publishes meanwhile is stored nowhere, its `workspace/applyEdit` is
/// declined as the stop declines it (`applied: false`), and after `shutdown` it is sent `exit` and
/// nothing else of the editor's own. Its lanes close once the stop is done.
#[test]
fn untrust_cuts_the_server_off_in_its_pass() {
    hold_shutdown(Some(HANG_GUARD));
    let mut r = Rig::new("stop-untrust");
    let uri = crate::lsp::path_to_uri(&r.cwd.join("a.rs"));
    let publish = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
        "uri":uri,"diagnostics":[{"range":{"start":{"line":0,"character":0},
        "end":{"line":0,"character":2}},"severity":1,"message":"boom"}]}})
    .to_string();
    let mut changes = serde_json::Map::new();
    changes.insert(
        uri.clone(),
        json!([{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},
            "newText":"// pushed\n"}]),
    );
    let edit = json!({"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit",
        "params":{"edit":{"changes":changes}}})
    .to_string();
    let frame = |body: &str| {
        format!(
            "printf 'Content-Length: {}\\r\\n\\r\\n%s' '{body}'",
            body.len()
        )
    };
    let reply = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
    r.serve(&server(
        "{}",
        &format!(
            "exec 3<&0; cat <&3 >\"{{d}}/log$$\" & while [ ! -e '{{d}}/cue' ]; do sleep 0.01; done; {}; {}; \
             while [ ! -e '{{d}}/go' ]; do sleep 0.01; done; {}; wait",
            frame(&publish),
            frame(&edit),
            frame(reply)
        ),
    ));
    let a = r.open("a.rs");
    r.until("never ready", ready);
    let server = pid(&r);
    let text = r.ws.document(a).expect("a.rs").bytes().to_vec();
    assert_eq!(r.c.revoke_trust(&mut r.sched), 1);
    assert!(
        r.c.lsp.is_empty() && r.c.held(RA),
        "cut off in the command's pass"
    );
    r.touch("cue");
    let answered = |r: &Rig| {
        r.sent(&format!("log{server}"))
            .into_iter()
            .find(|m| m["id"] == "s1" && m.get("method").is_none())
    };
    run_without_keys(&mut r, "the edit was never answered", |r| {
        answered(r).is_some()
    });
    let reply = answered(&r).expect("the reply");
    assert_eq!(reply["result"]["applied"], false, "{reply}");
    assert_eq!(
        reply["result"]["failureReason"], "the language server is being stopped",
        "{reply}"
    );
    r.c.settle_diagnostics(&mut r.ws, &mut r.sched);
    assert!(
        r.c.diagnostics_for(a).is_empty(),
        "nothing it sent is stored"
    );
    assert_eq!(
        r.ws.document(a).expect("a.rs").bytes(),
        text,
        "nothing applied"
    );
    r.touch("go");
    run_without_keys(&mut r, "the stop never ended", |r| !r.c.held(RA));
    assert!(r.sched.lanes().is_empty(), "its lanes closed at the end");
    let got = methods(&r, server);
    let shutdown = got.iter().position(|m| m == "shutdown").expect("shutdown");
    assert_eq!(&got[shutdown..], ["shutdown", "exit"], "{got:?}");
    assert_eq!(r.spawns(), 1, "nothing started untrusted");
    hold_shutdown(None);
}

/// R6c while held: a load of a stopped kind's file during its stop starts nothing then (the sync notes
/// the start on the record), and the kind starts with no key once the stop is done. The sync's gate,
/// not the spawn backstop, holds it.
#[test]
fn a_load_during_a_stop_starts_the_kind_once_it_is_done() {
    let (mut r, a) = held_rig("stop-load");
    let lines = crate::log::tests::Capture::run(|| {
        assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
        r.reload(a);
        for _ in 0..3 {
            r.pass();
        }
        assert_eq!(r.spawns(), 1, "held: nothing started");
        assert_eq!(r.c.supervised[RA].state, ServerState::Stopped);
        r.touch("go");
        run_without_keys(&mut r, "the load never started it", ready);
    });
    assert_eq!(r.spawns(), 2);
    assert!(
        !lines.iter().any(|l| l.contains("lsp.spawn_held")),
        "the spawn backstop fired: {lines:#?}"
    );
    hold_shutdown(None);
}

/// R6c's note is what starts it: a load during the stop, then the focus moved to a buffer of no kind, so
/// no sync of the loaded file follows the stop's end; the kind starts with no key all the same, from the
/// start noted on the record.
#[test]
fn a_noted_load_starts_the_kind_with_no_sync_after_the_stop() {
    let (mut r, a) = held_rig("stop-load-away");
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    r.reload(a);
    r.pass();
    r.open("notes.txt");
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.spawns(), 1, "held: nothing started");
    r.touch("go");
    run_without_keys(&mut r, "the noted load never started it", ready);
    assert_eq!(r.spawns(), 2);
    hold_shutdown(None);
}

/// R6c at the stop's end (review F1): a load during a stop notes a start, but a later `:lsp stop` of the
/// kind is the user's last word: once the stop is done the kind stays stopped and nothing starts, as it
/// would with no stop in flight (and in nvim).
#[test]
fn a_second_stop_after_a_held_load_keeps_it_stopped() {
    let (mut r, a) = held_rig("stop-load-stop");
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    r.reload(a);
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.spawns(), 1, "held: nothing started");
    // The user stops it again (Q3 hurries the stop).
    assert_eq!(run(&mut r, LspSub::Stop, &[RA]).text(), "");
    r.touch("go");
    run_without_keys(&mut r, "the stop never ended", |r| !r.c.held(RA));
    for _ in 0..5 {
        r.pass();
    }
    assert_eq!(
        r.c.supervised[RA].state,
        ServerState::Stopped,
        "{:?}",
        r.c.supervised[RA].state
    );
    assert_eq!(
        r.spawns(),
        1,
        "a second :lsp stop was overridden by the noted start"
    );
    hold_shutdown(None);
}

/// The note keeps the latest load that asked (review R2-1): a load noted before a second `:lsp stop`, then
/// one after it (newer than its `stopped_at`), all while the kind is held. With the focus moved away, no
/// sync follows the stop's end, so only the later note can start the kind, and it does, with no key.
#[test]
fn the_latest_noted_load_starts_the_kind_after_a_second_stop() {
    let (mut r, a) = held_rig("stop-load-stop-load");
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    r.reload(a);
    r.pass();
    // The second stop hurries the first and stamps `stopped_at` at the first load.
    assert_eq!(run(&mut r, LspSub::Stop, &[RA]).text(), "");
    r.reload(a);
    r.pass();
    assert!(
        r.c.held(RA),
        "the hurried stop ended before the second load was noted"
    );
    r.open("notes.txt");
    assert_eq!(r.spawns(), 1, "held: nothing started");
    r.touch("go");
    run_without_keys(&mut r, "the later noted load never started it", ready);
    assert_eq!(r.spawns(), 2);
    hold_shutdown(None);
}

/// The same rule across `:untrust`: `:untrust`, then `:trust`, leaves the kind held with no state, and the
/// sync of its file notes a start; a `:lsp stop` of it then (accepted: its old server still runs) makes it
/// `Stopped`, and the noted start does not override that when the stop is done.
#[test]
fn a_stop_after_untrust_and_trust_keeps_a_held_kind_stopped() {
    let (mut r, _) = held_rig("stop-untrust-stop");
    assert_eq!(r.c.revoke_trust(&mut r.sched), 1);
    let mut status = Status::default();
    r.c.grant_trust(&mut status);
    for _ in 0..3 {
        r.pass();
    }
    assert!(r.c.held(RA) && !r.c.supervised.contains_key(RA));
    assert_eq!(r.spawns(), 1, "held: nothing started");
    assert_eq!(run(&mut r, LspSub::Stop, &[RA]).text(), "");
    r.touch("go");
    run_without_keys(&mut r, "the stop never ended", |r| !r.c.held(RA));
    for _ in 0..5 {
        r.pass();
    }
    assert_eq!(r.c.supervised[RA].state, ServerState::Stopped);
    assert_eq!(r.spawns(), 1, "the noted start overrode the stop");
    hold_shutdown(None);
}

/// RFC-0050 Q3 for a held kind with no state (`:untrust`, then `:trust`, cleared it): `:lsp restart` of it
/// is accepted (not E5806) and hurries its stop, which ends with no reply to `shutdown`; the sync of its
/// file then starts it.
#[test]
fn a_restart_of_a_held_kind_with_no_state_hurries_its_stop() {
    let (mut r, _) = held_rig("stop-untrust-restart");
    assert_eq!(r.c.revoke_trust(&mut r.sched), 1);
    let mut status = Status::default();
    r.c.grant_trust(&mut status);
    r.pass();
    assert!(r.c.held(RA) && !r.c.supervised.contains_key(RA));
    let shown = run(&mut r, LspSub::Restart, &[RA]);
    assert_eq!(shown.text(), "", "{}", shown.text());
    // No cue: only the hurry ends the stop before the held grace.
    run_without_keys(&mut r, "the restart never ran", ready);
    assert_eq!(r.spawns(), 2);
    hold_shutdown(None);
}

/// T11 (Q3): a second `:lsp stop` of a kind being stopped is accepted and skips the rest of its grace:
/// `exit` goes out at once and the stop ends with no reply to `shutdown` and no key.
#[test]
fn a_second_stop_hurries_the_first() {
    hold_shutdown(Some(HANG_GUARD));
    let mut r = Rig::new("stop-hurry");
    // Records what it reads, answers nothing, ends at the EOF of its stdin (the shell keeps its stdout
    // open meanwhile).
    r.serve(&server("{}", LOGS_UNTIL_EOF));
    r.open("a.rs");
    r.until("never ready", ready);
    let server = pid(&r);
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    let shown = run(&mut r, LspSub::Stop, &[]);
    assert_eq!(
        shown.text(),
        "",
        "a stopping kind still runs: {}",
        shown.text()
    );
    run_without_keys(&mut r, "the hurried stop never ended", |r| !r.c.held(RA));
    assert_eq!(methods(&r, server).last().map(String::as_str), Some("exit"));
    assert!(crate::child::reap::peek(server).is_err(), "reaped");
    let shown = run(&mut r, LspSub::Stop, &[]);
    assert_eq!(shown.code(), Some(crate::codes::E5805), "now none is left");
    hold_shutdown(None);
}

/// `:checkhealth` while a kind is held: its row says it is stopping, and its lanes' queues are still read
/// (from the record); after `:untrust`, which clears its state, it still has a `stopping` row.
#[test]
fn checkhealth_shows_a_stopping_kind_and_its_queues() {
    let (mut r, _) = held_rig("stop-health");
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    let rows = r.c.server_health(Instant::now());
    assert_eq!(
        rows[0].detail,
        "stopping; then stopped: exited cleanly; :lsp restart rust-analyzer"
    );
    assert!(!rows[0].warn);
    assert!(
        r.c.queued(RA).is_some(),
        "its queues are read from the record"
    );
    r.c.revoke_trust(&mut r.sched);
    let rows = r.c.server_health(Instant::now());
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].server.as_str(), rows[0].detail.as_str()),
        (RA, "stopping")
    );
    r.touch("go");
    r.c.settle_stops(&mut r.sched);
    assert!(r.c.server_health(Instant::now()).is_empty());
    assert!(r.c.queued(RA).is_none());
    hold_shutdown(None);
}

/// T7: quitting finishes a stop already in flight and stops a live server, each in its own batch: the
/// record is not begun again (one `shutdown` each), and both servers are reaped when `stop_servers`
/// returns. The record's server answers once its cue exists, which the test creates before the quit;
/// only the quit's driver steps the record past it, so a record the quit forgot would leave that server
/// running past its held grace.
#[test]
fn quit_finishes_a_stop_in_flight_and_the_live_servers() {
    hold_shutdown(Some(HANG_GUARD));
    let mut r = Rig::new("stop-quit");
    r.serve(&answers_shutdown_on("go"));
    r.open("a.rs");
    r.until("never ready", ready);
    let first = pid(&r);
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    hold_shutdown(None);
    // `gopls` answers nothing: its stop runs the usual grace.
    r.serve(&server(CHANGES, LOGS_UNTIL_EOF));
    r.open("main.go");
    r.until("gopls never ready", |r| {
        r.c.lsp.get("gopls").is_some_and(LspClient::ready)
    });
    let second = libc::pid_t::try_from(r.c.lsp["gopls"].pid()).expect("a pid");
    r.touch("go");
    STOP_BATCHES.with(|b| b.borrow_mut().clear());
    r.c.stop_servers();
    assert_eq!(
        STOP_BATCHES.with(|b| b.borrow().clone()),
        vec![1],
        "only the live server is begun at quit"
    );
    for pid in [first, second] {
        assert!(
            crate::child::reap::peek(pid).is_err(),
            "{pid} reaped at quit"
        );
        let got = methods(&r, pid);
        assert_eq!(
            got.iter().filter(|m| *m == "shutdown").count(),
            1,
            "{got:?}"
        );
    }
    assert!(r.c.stopping.is_empty() && r.c.lsp.is_empty());
}

/// INV-WAKE: a stop that ends outside a pass start (in the ingest, where the scheduler is busy and its
/// lanes cannot close) asks for the next pass at once (`released`: `wake_ms` is `Some(0)`), and that pass
/// collects it, closes its lanes and clears the ask.
#[test]
fn a_stop_done_in_the_ingest_asks_for_the_next_pass_at_once() {
    hold_shutdown(None);
    let mut r = Rig::new("stop-released");
    r.serve(&answers_shutdown_on("go"));
    r.open("a.rs");
    r.until("never ready", ready);
    r.touch("go");
    assert_eq!(run(&mut r, LspSub::Stop, &[]).text(), "");
    let until = Instant::now() + HANG_GUARD;
    while !r.c.stopping[0].stop.is_done() {
        assert!(Instant::now() < until, "the stop never ended");
        r.c.stopping[0].stop.step(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(r.c.wake_ms(Instant::now()), None, "nothing asked yet");
    // The ingest's slice of its lane finds it done.
    assert_eq!(
        r.c.take_stopping(RA, Instant::now()),
        crate::sched::Step::Dry
    );
    assert_eq!(
        r.c.wake_ms(Instant::now()),
        Some(0),
        "the next pass at once"
    );
    assert!(!r.sched.lanes().is_empty());
    r.pass();
    assert!(r.c.stopping.is_empty() && r.sched.lanes().is_empty());
    assert_eq!(r.c.wake_ms(Instant::now()), None, "asked once");
}
