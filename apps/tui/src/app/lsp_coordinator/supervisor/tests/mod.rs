//! RFC-0046 against fake servers: `sh` scripts that end, crash or stop talking on cue and end on EOF on
//! their stdin (#2311). The passes run on an injected clock where a grace or a deadline is the subject;
//! a test waits only for the fake process itself, under [`HANG_GUARD`].
#![cfg(unix)]
#[cfg(all(test, unix))]
pub(super) mod lifecycle;
#[cfg(all(test, unix))]
pub(super) mod stop;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ruse_core::{DocumentId, Workspace};
use serde_json::json;

use super::super::tests::{fake_server, run_without_keys};
use super::super::{LspCoordinator, LspKind, HANG_GUARD};
use super::{Crash, ServerState, Supervised};
use crate::app::dispatch::Files;
use crate::app::messages::Status;
use crate::sched::{LaneKey, Mode, Scheduler, Step};
use crate::FakeServer;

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
    let c = LspCoordinator::new(
        PathBuf::from(format!("/nonexistent-ruse-{name}")),
        crate::config::trust::Trusted::test(true),
    );
    (
        c,
        Workspace::new(&b"fn main() {}\n"[..]),
        Scheduler::new(Mode::Wake),
    )
}

/// A `publishDiagnostics` for the fake server's document, with one error.
fn publish() -> String {
    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
        "uri":"file:///nonexistent-ruse-exit/a.rs","diagnostics":[{"range":{
            "start":{"line":0,"character":0},"end":{"line":0,"character":2}},
            "severity":1,"message":"boom"}]}})
    .to_string()
}

/// RFC-0046 test 4 (and the reap of test 3): a server killed with requests and a command window in flight
/// leaves nothing behind once its end is settled: no lane under its key, no pending request, window or
/// task, no client, and its process is ended and reaped. Its requests fail with one message.
#[test]
fn an_ended_client_leaves_no_lane_request_window_or_process() {
    let (mut c, mut ws, mut sched) = rig("survivors");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    fake_server(&mut c, &mut sched, &FakeServer::new().idle(), doc, rev);
    let hover = c.send(
        RA,
        "textDocument/hover",
        json!({}).into(),
        LspKind::Hover,
        doc,
    );
    let command = c.send(
        RA,
        "workspace/executeCommand",
        json!({}).into(),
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
    // The group is ended by its stop record, which runs on after the pass (RFC-0050).
    c.settle_stops(&mut sched);
    assert!(
        !crate::platform::child::groups::is_live(pid),
        "its group was ended"
    );
    assert!(
        crate::platform::child::reap::peek(pid).is_err(),
        "and reaped"
    );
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
    let script = FakeServer::new()
        .notify(&p)
        .after_file(go.display())
        .notify(&p)
        .exit(3);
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
/// reported with its status, and exit 0 is a clean stop, with no message. The order is held, not raced
/// (#2403): a pass sees the EOF while the server still waits for its cue, and the next pass, half the
/// client's exit grace later on the injected clock, runs only once the exit can be waited for.
#[test]
fn an_exit_after_the_eof_is_seen_before_the_client_is_dropped() {
    for (code, crashed) in [(101, true), (0, false)] {
        let (mut c, mut ws, mut sched) = rig("eof-exit");
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let dir = crate::TestDir::new("lsp-eof-exit");
        let go = dir.join("go");
        let script = FakeServer::new()
            .run("exec >&-")
            .after_file(go.display())
            .exit(code);
        fake_server(&mut c, &mut sched, &script, doc, rev);
        let pid = libc::pid_t::try_from(c.lsp[RA].pid()).expect("a pid");
        wait(|| c.lsp[RA].ended(), "the EOF was never seen");
        let files = Files::new();
        let mut status = Status::default();
        let t = Instant::now();
        pass_at(&mut c, &mut ws, &files, &mut sched, &mut status, t);
        assert!(c.lsp.contains_key(RA), "not ended at the EOF");
        assert!(!c.lsp[RA].exit_seen(), "the server waits for its cue");
        std::fs::write(&go, b"").expect("write");
        wait(
            || matches!(crate::platform::child::reap::peek(pid), Ok(Some(_))),
            "the server never exited",
        );
        let half = crate::lsp::client::EXIT_GRACE / 2;
        pass_at(&mut c, &mut ws, &files, &mut sched, &mut status, t + half);
        assert!(c.lsp.is_empty(), "dropped once its exit is seen");
        let shown: Vec<&str> = status.history().last(None).collect();
        if crashed {
            assert_eq!(
                shown,
                ["language server rust-analyzer quit with exit code 101 and signal 0"]
            );
            assert_eq!(
                status.history().codes(),
                [Some(crate::ui::codes::LSP_SERVER_CRASHED)]
            );
            assert!(matches!(
                c.supervised[RA].state,
                ServerState::Recovering { attempt: 1, .. }
            ));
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
        &FakeServer::new().run("exec >&-").idle(),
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
    let lines = crate::observe::log::tests::Capture::run(|| {
        pass_at(
            &mut c,
            &mut ws,
            &files,
            &mut sched,
            &mut status,
            t + ms(2000),
        );
    });
    assert!(c.lsp.is_empty(), "ended at the grace");
    c.settle_stops(&mut sched);
    // Logged once, as `lsp.exited`: the stop that ends it adds no `lsp.stopped`.
    assert!(crate::observe::log::tests::line(&lines, "lsp.exited").contains("crashed=true"));
    assert!(
        !lines.iter().any(|l| l.contains("event=\"lsp.stopped\"")),
        "{lines:#?}"
    );
    assert!(
        crate::platform::child::reap::peek(pid).is_err(),
        "its group was ended and reaped"
    );
    assert_eq!(
        status.text(),
        "language server rust-analyzer closed its output and did not exit"
    );
    assert_eq!(status.code(), Some(crate::ui::codes::LSP_SERVER_CRASHED));
}

/// RFC-0046 test 1: the schedule. Each crash of a run is restarted after its backoff (the next pass, 1 s,
/// 5 s, 15 s), the first starts the run, and the fifth fails the kind; a deadline due gives the loop a
/// zero timer.
#[test]
fn the_schedule_restarts_after_its_backoff_and_fails_at_the_fifth() {
    let t = Instant::now();
    let mut s = Supervised::new(ServerState::Starting);
    for (n, secs) in [0, 1, 5, 15].into_iter().enumerate() {
        let crash = s.on_crash(t);
        assert_eq!(
            crash,
            Crash {
                first: n == 0,
                failed: false
            }
        );
        let attempt = u32::try_from(n).unwrap() + 1;
        let due = Some(t + Duration::from_secs(secs));
        assert_eq!(s.state, ServerState::Recovering { attempt, due });
        if attempt == 2 {
            assert!(!s.due(t + Duration::from_millis(999), false));
            assert!(s.due(t + Duration::from_secs(1), false));
            assert!(!s.due(t + Duration::from_secs(1), true), "never while held");
        }
    }
    let crash = s.on_crash(t);
    assert_eq!(
        crash,
        Crash {
            first: false,
            failed: true
        }
    );
    assert_eq!(
        s.state,
        ServerState::Failed {
            code: crate::ui::codes::LSP_SERVER_DISABLED
        }
    );
    assert_eq!((s.crashes, s.session_crashes), (5, 5));
    assert_eq!(s.wake(t, false), None, "a failed kind wakes nothing");

    // The coordinator's timer is zero for a restart due, and the backoff's for one waiting.
    let mut c = LspCoordinator::new(
        PathBuf::from("/nonexistent-ruse-schedule"),
        crate::config::trust::Trusted::test(true),
    );
    let mut s = Supervised::new(ServerState::Starting);
    s.on_crash(t);
    c.supervised.insert(RA.to_string(), s);
    assert_eq!(c.wake_ms(t), Some(0));
    c.supervised.get_mut(RA).unwrap().on_crash(t);
    assert_eq!(c.wake_ms(t), Some(1000));
}

/// RFC-0046 test 2: the count decays by one per full 3 minutes Ready, applied at the crash. A crash
/// after a count decayed to 0 starts a new run (shown), and four quick crashes then 4 minutes Ready,
/// repeated, fail the kind within the second cycle.
#[test]
fn the_crash_count_decays_while_ready() {
    let t = Instant::now();
    let min = |m: u64| Duration::from_secs(60 * m);
    let mut s = Supervised::new(ServerState::Ready { since: t });
    s.crashes = 3;
    assert_eq!(s.crashes_at(t + min(7)), 1);
    let crash = s.on_crash(t + min(7));
    assert_eq!((s.crashes, crash.first), (2, false), "3 - 2 + 1");

    let mut s = Supervised::new(ServerState::Ready { since: t });
    s.crashes = 1;
    assert!(s.on_crash(t + min(3)).first, "a new run");

    // The boundaries: 179 s Ready takes nothing off; 7 minutes from a count of 1 stops at 0.
    let mut s = Supervised::new(ServerState::Ready { since: t });
    s.crashes = 2;
    assert_eq!(s.crashes_at(t + Duration::from_secs(179)), 2);
    assert_eq!(s.crashes_at(t + Duration::from_secs(180)), 1);
    s.crashes = 1;
    assert_eq!(s.crashes_at(t + min(7)), 0);

    let mut s = Supervised::new(ServerState::Starting);
    let mut now = t;
    let mut cycles = 0;
    let failed = 'run: loop {
        cycles += 1;
        assert!(cycles <= 2, "not failed within the second cycle");
        for _ in 0..4 {
            if s.on_crash(now).failed {
                break 'run cycles;
            }
            now += Duration::from_secs(1);
        }
        s.state = ServerState::Ready { since: now };
        now += min(4);
    };
    assert_eq!(failed, 2);
}

/// RFC-0046 test 13: `:checkhealth`'s row for each state, against a fixed clock.
#[test]
fn the_checkhealth_row_names_each_state() {
    let t = Instant::now();
    let mut c = LspCoordinator::new(
        PathBuf::from("/nonexistent-ruse-health"),
        crate::config::trust::Trusted::test(true),
    );
    let mut put = |key: &str, state: ServerState, crashes: u32, session: u32| {
        let mut s = Supervised::new(state);
        s.crashes = crashes;
        s.session_crashes = session;
        s.program = "gopls".to_string();
        c.supervised.insert(key.to_string(), s);
    };
    let disabled = crate::ui::codes::LSP_SERVER_DISABLED;
    let spawn = crate::ui::codes::LSP_SPAWN_FAILED;
    let in_1s = Some(t + Duration::from_secs(181));
    put("a", ServerState::Starting, 0, 0);
    put("b", ServerState::Ready { since: t }, 2, 7);
    let c_state = ServerState::Recovering {
        attempt: 2,
        due: in_1s,
    };
    put("c", c_state, 2, 2);
    let d_state = ServerState::Recovering {
        attempt: 3,
        due: None,
    };
    put("d", d_state, 3, 3);
    put("e", ServerState::Stopped, 0, 0);
    put("f", ServerState::Failed { code: disabled }, 5, 5);
    put("g", ServerState::Failed { code: spawn }, 0, 0);
    let rows: Vec<(String, String, bool)> = c
        .server_health(t + Duration::from_secs(180))
        .into_iter()
        .map(|r| (r.server, r.detail, r.warn))
        .collect();
    let row = |k: &str, d: &str, w: bool| (k.to_string(), d.to_string(), w);
    assert_eq!(
        rows,
        [
            row("a", "starting", false),
            row("b", "ready; crash count 1 (7 this session)", false),
            row("c", "recovering: attempt 2, next start in 1.0 s", true),
            row("d", "recovering: attempt 3, starting", true),
            row("e", "stopped: exited cleanly; :lsp restart e", false),
            row(
                "f",
                "failed: disabled after 5 crashes (lsp.server_disabled); :lsp restart f",
                true
            ),
            row(
                "g",
                "failed: gopls is not installed, not on PATH, or not executable (lsp.spawn_failed)",
                true
            ),
        ]
    );
}

/// A coordinator in a trusted working directory whose servers are a `sh` script (`{d}` is the working
/// directory), with its buffers' files and a woken scheduler.
pub(super) struct Rig {
    _dir: crate::TestDir,
    pub(super) cwd: PathBuf,
    pub(super) ws: Workspace,
    pub(super) files: Files,
    pub(super) c: LspCoordinator,
    pub(super) sched: Scheduler,
    pub(super) status: Status,
}

impl Rig {
    pub(super) fn new(name: &str) -> Rig {
        let dir = crate::TestDir::new(name);
        let cwd = std::fs::canonicalize(&*dir).expect("canonical");
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        c.root_switch = false;
        // The credential notice is not the subject.
        c.env_acknowledged = true;
        Rig {
            _dir: dir,
            cwd,
            ws: Workspace::new(&b""[..]),
            files: Files::new(),
            c,
            sched: Scheduler::new(Mode::Wake),
            status: Status::default(),
        }
    }

    /// Serve every kind with `script`, `{d}` replaced by the working directory.
    pub(super) fn serve(&mut self, script: &str) {
        let d = self.cwd.display().to_string();
        self.c.fake_server = Some(script.replace("{d}", &d));
    }

    /// Create `rel` and open it in a new focused buffer, then run a pass.
    pub(super) fn open(&mut self, rel: &str) -> DocumentId {
        let path = self.cwd.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&path, "fn main() {}\n").expect("write");
        let id = self.ws.add_buffer(&b"fn main() {}\n"[..], None);
        self.files.insert(
            id,
            crate::app::dispatch::BufferFile {
                path,
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
                load: crate::app::dispatch::next_load(),
            },
        );
        self.ws.focus_buffer(id);
        self.pass();
        id
    }

    /// Read buffer `id`'s file again, as `:e` does (the load hook, RFC-0046 R6c).
    pub(super) fn reload(&mut self, id: DocumentId) {
        if let Some(bf) = self.files.get_mut(&id) {
            bf.load = crate::app::dispatch::next_load();
        }
    }

    pub(super) fn pass_at(&mut self, now: Instant) {
        pass_at(
            &mut self.c,
            &mut self.ws,
            &self.files,
            &mut self.sched,
            &mut self.status,
            now,
        );
        self.c.settle_diagnostics(&mut self.ws, &mut self.sched);
    }

    pub(super) fn pass(&mut self) {
        self.pass_at(Instant::now());
    }

    /// Passes on the real clock until `done`.
    pub(super) fn until(&mut self, what: &str, done: impl Fn(&Rig) -> bool) {
        let until = Instant::now() + HANG_GUARD;
        loop {
            self.pass();
            if done(self) {
                return;
            }
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Passes on a clock `step` ahead per pass (from `t`), until `done`; the clock reached.
    pub(super) fn until_from(
        &mut self,
        mut t: Instant,
        step: Duration,
        what: &str,
        done: impl Fn(&Rig) -> bool,
    ) -> Instant {
        let until = Instant::now() + HANG_GUARD;
        loop {
            self.pass_at(t);
            if done(self) {
                return t;
            }
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(2));
            t += step;
        }
    }

    /// How many times the script was started (it records its pid in `spawns`).
    pub(super) fn spawns(&self) -> usize {
        std::fs::read_to_string(self.cwd.join("spawns"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// What the server that recorded to `name` read, in order.
    pub(super) fn sent(&self, name: &str) -> Vec<serde_json::Value> {
        let bytes = std::fs::read(self.cwd.join(name)).unwrap_or_default();
        let mut cur = std::io::Cursor::new(bytes);
        let mut out = Vec::new();
        while let Ok(Some(v)) = crate::lsp::codec::read_frame(&mut cur) {
            out.push(v);
        }
        out
    }

    /// The `didOpen`s in what `name` recorded: each document's URI and text.
    pub(super) fn opened(&self, name: &str) -> Vec<(String, String)> {
        self.sent(name)
            .iter()
            .filter(|m| m["method"] == "textDocument/didOpen")
            .map(|m| {
                let d = &m["params"]["textDocument"];
                (
                    d["uri"].as_str().unwrap_or_default().to_string(),
                    d["text"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    pub(super) fn touch(&self, name: &str) {
        std::fs::write(self.cwd.join(name), b"").expect("touch");
    }

    /// The messages shown, oldest first.
    pub(super) fn shown(&self) -> Vec<String> {
        self.status
            .history()
            .last(None)
            .map(str::to_string)
            .collect()
    }

    /// Replace the focused buffer's text with `text`, as an edit.
    pub(super) fn type_text(&mut self, text: &str) {
        let len = self.ws.focused().doc.bytes().len();
        let edits = vec![(
            ruse_core::BytePos(0),
            ruse_core::BytePos(len),
            text.to_string(),
        )];
        let mut recorded = Vec::new();
        assert!(super::super::apply_lsp_edits_for_test(
            &mut self.ws,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
            edits
        ));
    }

    /// `K` on the focused buffer: what it said.
    pub(super) fn hover(&mut self) -> String {
        let bytes = self.ws.focused().doc.bytes().to_vec();
        let mut status = Status::default();
        let k = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('K'));
        assert!(self
            .c
            .on_normal_key(k, true, &self.ws, &self.files, &bytes, &mut status));
        status.text().to_string()
    }
}

/// A `sh` server (the one builder, `crate::FakeServer`) that records its pid in `{d}/spawns`.
pub(super) fn spawned() -> FakeServer {
    FakeServer::new().run("echo $$ >> '{d}/spawns'")
}

/// A [`spawned`] server that runs `pick` (a statement that may set `$log`), records what it reads to `log`
/// (`{d}` the rig's dir, `$$` its pid), and answers `initialize` with `caps` once it read it.
pub(super) fn server_picking(caps: &str, pick: &str, log: &str) -> FakeServer {
    let reply = format!(r#"{{"jsonrpc":"2.0","id":1,"result":{{"capabilities":{caps}}}}}"#);
    let mut s = spawned();
    if !pick.is_empty() {
        s = s.run(pick);
    }
    s.log_to(log).after("initialize").reply(&reply)
}

/// A [`spawned`] server that records what it reads to `{d}/log<pid>` and answers `initialize` with `caps`
/// once it read it.
pub(super) fn server(caps: &str) -> FakeServer {
    server_picking(caps, "", "{d}/log$$")
}

/// A server that takes folder changes and full text.
pub(super) const CHANGES: &str = r#"{"textDocumentSync":1,"workspace":{"workspaceFolders":{"supported":true,"changeNotifications":true}}}"#;

/// A `publishDiagnostics` for `uri` with one error.
fn publish_for(uri: &str) -> String {
    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
        "uri":uri,"diagnostics":[{"range":{"start":{"line":0,"character":0},
        "end":{"line":0,"character":2}},"severity":1,"message":"boom"}]}})
    .to_string()
}

/// RFC-0046 tests 3 and 4: a server that crashes once is restarted on the next pass. Its in-flight request
/// fails with one message; its process is reaped; its lanes are closed after the crash pass and
/// registered again by the restart pass; its diagnostics are gone; and the new process gets `initialize`
/// with the old folder list (one of them added after the start), then `didOpen` with the edited text of
/// the focused document and then of the unfocused one. A request to the new client takes id 2, as the
/// old hover did, with nothing left to collide with.
#[test]
fn a_crashed_server_is_restarted_with_its_folders_and_documents() {
    let mut r = Rig::new("lsp-restart");
    let a_path = r.cwd.join("two/src/a.rs");
    let b_path = r.cwd.join("one/src/b.rs");
    // The first server publishes for `a.rs` on cue, then crashes on cue; the second records what it reads
    // to `second.log` and answers the hover once it read it and the test's cue.
    let hover = json!({"jsonrpc":"2.0","id":2,"result":{"contents":"HOVERMARK"}}).to_string();
    let fake = server_picking(
        CHANGES,
        "log='{d}/first.log'; if [ -e '{d}/crashed' ]; then log='{d}/second.log'; fi",
        "$log",
    )
    .when("[ -e '{d}/crashed' ]", |s| {
        s.after("textDocument/hover")
            .after_file("{d}/hovered")
            .reply(&hover)
            .run("wait; exit 0")
    })
    .run("touch '{d}/crashed'")
    .after_file("{d}/pub")
    .notify(&publish_for(&crate::lsp::path_to_uri(&a_path)))
    .after_file("{d}/go")
    .exit(3);
    r.serve(&fake);
    for krate in ["one", "two"] {
        std::fs::create_dir_all(r.cwd.join(krate)).unwrap();
        std::fs::write(
            r.cwd.join(krate).join("Cargo.toml"),
            format!("[package]\nname = \"{krate}\"\n"),
        )
        .unwrap();
    }
    r.open("one/src/b.rs");
    r.until("the first server never became ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    r.type_text("fn b() {}\n");
    r.pass();
    let a = r.open("two/src/a.rs");
    r.type_text("fn a() {}\n");
    r.pass();
    let folders = r.c.lsp[RA].folders().map(<[_]>::to_vec).expect("folders");
    assert_eq!(folders.len(), 3, "{folders:?}");
    r.touch("pub");
    r.until("the publish was never stored", |r| {
        !r.c.diagnostics_for(a).is_empty()
    });
    let hover = r.c.send(
        RA,
        "textDocument/hover",
        json!({}).into(),
        LspKind::Hover,
        a,
    );
    assert_eq!(hover, Some(2));
    let old = libc::pid_t::try_from(r.c.lsp[RA].pid()).expect("a pid");
    r.touch("go");
    // Both the EOF and the exit are in before the pass that settles the crash, so it is settled in one
    // pass with the hover it failed, whatever the machine's load.
    wait(
        || r.c.lsp[RA].ended() && matches!(crate::platform::child::reap::peek(old), Ok(Some(_))),
        "the server never exited",
    );
    r.pass();
    assert!(r.c.lsp.is_empty(), "the crash was settled in one pass");
    assert!(
        r.sched.lanes().is_empty(),
        "the old lanes closed in the crash pass"
    );
    assert!(r.c.pending.is_empty() && r.c.solicits.is_empty());
    assert_eq!(r.c.tasks().running().count(), 0);
    assert!(r.c.diagnostics_for(a).is_empty(), "its diagnostics went");
    // The process is ended by its stop record, which runs on after the pass (RFC-0050).
    r.c.settle_stops(&mut r.sched);
    assert!(
        crate::platform::child::reap::peek(old).is_err(),
        "the old process was reaped"
    );
    // One report (#2326): the line shows the crash alone, one row, and `:messages` keeps the hover it
    // failed behind it.
    assert_eq!(
        r.status.text(),
        "language server rust-analyzer quit with exit code 3 and signal 0"
    );
    assert_eq!(
        r.shown(),
        [
            "language server rust-analyzer quit with exit code 3 and signal 0",
            "hover failed: language server exited"
        ]
    );
    r.until("the server was never restarted", |r| {
        r.opened("second.log").len() == 2
    });
    assert_eq!(r.spawns(), 2);
    assert_eq!(r.sched.lanes().len(), 2, "the new client's lanes");
    let sent = r.sent("second.log");
    let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
    assert_eq!(
        methods[..4],
        [
            "initialize",
            "initialized",
            "textDocument/didOpen",
            "textDocument/didOpen"
        ]
    );
    let announced: Vec<&str> = sent[0]["params"]["workspaceFolders"]
        .as_array()
        .expect("folders")
        .iter()
        .filter_map(|f| f["uri"].as_str())
        .collect();
    let want: Vec<String> = folders
        .iter()
        .map(|f| crate::lsp::path_to_uri(f.path()))
        .collect();
    assert_eq!(announced, want, "the old folder list");
    assert_eq!(
        r.opened("second.log"),
        [
            (crate::lsp::path_to_uri(&a_path), "fn a() {}\n".to_string()),
            (crate::lsp::path_to_uri(&b_path), "fn b() {}\n".to_string()),
        ],
        "the focused document first, each with its current text"
    );
    let hover = r.c.send(
        RA,
        "textDocument/hover",
        json!({}).into(),
        LspKind::Hover,
        a,
    );
    assert_eq!(hover, Some(2), "the new client's ids start again");
    assert_eq!(r.c.pending.len(), 1);
    // The new server's reply to id 2 answers that hover: nothing fails.
    let shown = r.shown().len();
    r.touch("hovered");
    r.until("the reply to id 2 never arrived", |r| {
        r.c.pending.is_empty()
    });
    assert_eq!(r.shown().len(), shown, "{:?}", r.shown());
}

/// RFC-0046 test 6: a server that crashes on every start is spawned five times, on the backoff's clock,
/// then fails: one `lsp.server_crashed` and one `lsp.server_disabled` are shown, nothing starts it an
/// hour later, by focus or by a load, and a hover says how to restart it.
///
/// #2531: the first server dies only once its document was opened to it (the test cues it after it saw the
/// open); every later one finds the cue and dies at once, before or after its `didOpen` as the machine
/// runs. Either order gives the same answer ([`a_server_that_dies_before_its_document_is_opened_fails_the_same`]
/// pins the other one).
#[test]
fn a_server_that_always_crashes_fails_after_five_spawns() {
    let mut r = Rig::new("lsp-always-crashes");
    r.serve(&spawned().after_file("{d}/crash").exit(3));
    let a = r.open("a.rs");
    assert!(
        r.c.lsp_docs.contains_key(&a),
        "the document is opened to the first server"
    );
    r.touch("crash");
    five_crashes_fail_the_kind(&mut r, a);
}

/// #2531: a server that dies before its document is opened to it (each start returns only once its reader
/// saw the EOF, [`crate::lsp::client::await_eof_at_start`]: an event, not a delay) fails the kind as one
/// that dies after: `K` says the kind is disabled and how to restart it, not "no language server" with a
/// fall-through to `'keywordprg'`.
#[test]
fn a_server_that_dies_before_its_document_is_opened_fails_the_same() {
    let mut r = Rig::new("lsp-dies-unopened");
    r.serve(&spawned().exit(3));
    crate::lsp::client::await_eof_at_start(true);
    let a = r.open("a.rs");
    assert!(
        !r.c.lsp_docs.contains_key(&a),
        "the server was dead before the open"
    );
    five_crashes_fail_the_kind(&mut r, a);
    crate::lsp::client::await_eof_at_start(false);
    assert!(
        !r.c.lsp_docs.contains_key(&a),
        "no server took the document"
    );
}

/// #2531 (review): a server that closed its stdout before its document was opened to it, and has not
/// exited, stays a client until its silent end is retired ([`crate::lsp::client::EXIT_GRACE`] after the
/// EOF). In that window `K` is answered by the client's own reason, not "no language server" with a
/// fall-through to `'keywordprg'`. The window is held by the clock: the open's pass took its `now` before
/// the start saw the EOF ([`crate::lsp::client::await_eof_at_start`]), and no later pass runs.
#[test]
fn a_server_whose_output_ended_before_the_open_answers_before_it_is_retired() {
    let mut r = Rig::new("lsp-eof-unopened");
    r.serve(&spawned().run("exec >&-").after_file("{d}/never").exit(0));
    crate::lsp::client::await_eof_at_start(true);
    let a = r.open("a.rs");
    crate::lsp::client::await_eof_at_start(false);
    assert!(
        !r.c.lsp_docs.contains_key(&a),
        "the server's output ended before the open"
    );
    let client = r.c.lsp.get(RA).expect("the client is not retired yet");
    assert!(!client.answers(), "its output ended");
    let said = r.hover();
    assert!(
        said.contains("language server exited"),
        "K answers by the client's reason: {said:?}"
    );
}

/// Drive the always-crashing kind of [`Rig::serve`] (document `a` focused) to `Failed`, then check what
/// [`a_server_that_always_crashes_fails_after_five_spawns`] claims.
fn five_crashes_fail_the_kind(r: &mut Rig, a: DocumentId) {
    let t = r.until_from(
        Instant::now(),
        Duration::from_secs(20),
        "the kind never failed",
        |r| matches!(r.c.supervised[RA].state, ServerState::Failed { .. }),
    );
    assert_eq!(r.spawns(), 5);
    assert_eq!(
        r.status.history().codes(),
        [
            Some(crate::ui::codes::LSP_SERVER_CRASHED),
            Some(crate::ui::codes::LSP_SERVER_DISABLED)
        ]
    );
    assert_eq!(
        r.shown()[1],
        "language server rust-analyzer disabled after 5 crashes; :lsp restart rust-analyzer to retry"
    );
    let later = t + Duration::from_secs(3600);
    r.pass_at(later);
    r.reload(a);
    r.pass_at(later);
    let b = r.open("b.rs");
    r.ws.focus_buffer(a);
    r.pass_at(later);
    assert_eq!(r.spawns(), 5, "no sixth spawn, by focus or by a load");
    let _ = b;
    assert_eq!(
        r.hover(),
        "hover failed: language server disabled; :lsp restart rust-analyzer"
    );
}

/// RFC-0046 test 7: an error reply to `initialize` is a crash: the client is retired (dropped), restarted,
/// and the message is shown for the first crash of the run only.
#[test]
fn an_initialize_error_is_a_crash_shown_once_a_run() {
    let mut r = Rig::new("lsp-init-error");
    let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no workspace"}}"#;
    r.serve(
        &spawned()
            .log_to("{d}/log$$")
            .after("initialize")
            .reply(body)
            .idle(),
    );
    r.open("a.rs");
    r.until_from(
        Instant::now(),
        Duration::from_secs(20),
        "never crashed twice",
        |r| r.c.supervised[RA].session_crashes >= 2,
    );
    assert!(r.spawns() >= 2);
    let failed: Vec<String> = r
        .shown()
        .into_iter()
        .filter(|m| m.contains("failed to initialize"))
        .collect();
    assert_eq!(
        failed,
        ["language server rust-analyzer failed to initialize: no workspace"]
    );
    assert_eq!(
        r.status.history().codes()[0],
        Some(crate::ui::codes::LSP_REQUEST_FAILED)
    );
}

/// #2367, #2326: a server that sends a frame with a `Content-Length` that is not a number, and runs on, is
/// ended at once (no exit grace: the pass's clock does not move) as a crash with its own cause, one
/// report: the line shows the malformed message alone (`lsp.frame_error`, one row, no hit-enter prompt),
/// and `:messages` keeps the hover it failed behind it, with that reason in place of "language server
/// exited". Logged once, as `lsp.frame_error` with the shown code; no
/// `lsp.exited` and no `lsp.stopped`. The kind restarts as after any crash. The fake server sends the bad
/// frame only once the test's cue file exists, after the hover is in flight.
#[test]
fn a_malformed_frame_ends_the_server_at_once_with_its_cause() {
    let mut r = Rig::new("lsp-malformed");
    r.serve(
        &server("{}")
            .after_file("{d}/cue")
            .bad_frame("Content-Length: abc\\r\\n\\r\\n")
            .idle(),
    );
    let a = r.open("a.rs");
    r.until("never ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    let hover = r.c.send(
        RA,
        "textDocument/hover",
        json!({}).into(),
        LspKind::Hover,
        a,
    );
    assert_eq!(hover, Some(2));
    let pid = libc::pid_t::try_from(r.c.lsp[RA].pid()).expect("a pid");
    r.touch("cue");
    wait(|| r.c.lsp[RA].ended(), "the malformed frame was never read");
    assert!(
        crate::platform::child::groups::is_live(pid),
        "the server runs on"
    );
    let t = Instant::now();
    let lines = crate::observe::log::tests::Capture::run(|| r.pass_at(t));
    assert!(r.c.lsp.is_empty(), "ended in the pass that saw it");
    assert!(r.c.pending.is_empty());
    r.c.settle_stops(&mut r.sched);
    assert!(
        crate::platform::child::reap::peek(pid).is_err(),
        "its group was ended and reaped"
    );
    assert_eq!(
        r.status.text(),
        "language server rust-analyzer sent a malformed message"
    );
    assert_eq!(
        r.shown(),
        [
            "language server rust-analyzer sent a malformed message",
            "hover failed: language server sent a malformed message"
        ]
    );
    assert_eq!(
        r.status.history().codes(),
        [
            Some(crate::ui::codes::LSP_FRAME_ERROR),
            Some(crate::ui::codes::LSP_REQUEST_FAILED)
        ]
    );
    let logged = crate::observe::log::tests::line(&lines, "lsp.frame_error");
    assert!(
        logged.contains("server=\"rust-analyzer\"")
            && logged.contains("error_code=\"lsp.frame_error\""),
        "{logged}"
    );
    for quiet in ["lsp.exited", "lsp.stopped", "event=\"message\""] {
        assert!(
            !lines.iter().any(|l| l.contains(quiet)),
            "{quiet}: {lines:#?}"
        );
    }
    assert!(matches!(
        r.c.supervised[RA].state,
        ServerState::Recovering { attempt: 1, .. }
    ));
}

/// RFC-0046 test 9: a server that exits cleanly is `Stopped`, logged only: nothing starts it an hour later
/// or on a focus; reading one of its files again (`:e`) starts it once, and the kind's other document is
/// reopened to it.
#[test]
fn a_cleanly_stopped_server_starts_again_on_a_load_only() {
    let mut r = Rig::new("lsp-stopped");
    r.serve(
        &server_picking(
            CHANGES,
            "log='{d}/first.log'; if [ -e '{d}/stopped' ]; then log='{d}/second.log'; fi",
            "$log",
        )
        .when("[ -e '{d}/stopped' ]", |s| s.run("wait; exit 0"))
        .run("touch '{d}/stopped'")
        .after_file("{d}/go")
        .exit(0),
    );
    let a = r.open("a.rs");
    let b = r.open("b.rs");
    r.touch("go");
    r.until("never stopped", |r| r.c.lsp.is_empty());
    assert_eq!(r.c.supervised[RA].state, ServerState::Stopped);
    assert!(r.shown().is_empty(), "{:?}", r.shown());
    let later = Instant::now() + Duration::from_secs(3600);
    r.pass_at(later);
    r.ws.focus_buffer(a);
    r.pass_at(later);
    assert_eq!(r.spawns(), 1, "no restart by the clock or a focus");
    assert_eq!(
        r.hover(),
        "hover failed: language server stopped; :lsp restart rust-analyzer"
    );
    r.reload(a);
    r.until("the load never reopened both", |r| {
        r.opened("second.log").len() == 2
    });
    assert_eq!(r.spawns(), 2);
    let uris: Vec<String> = r.opened("second.log").into_iter().map(|(u, _)| u).collect();
    let uri = |id: DocumentId| crate::lsp::path_to_uri(&r.files[&id].path);
    assert_eq!(uris, [uri(a), uri(b)]);
    assert_eq!(r.c.supervised[RA].crashes, 0);
}

/// RFC-0046 test 10: a server whose program is removed after a good start, then crashes: the restart's
/// spawn fails, N9 is shown once (the good start did not set its guard), and the kind is
/// `Failed { lsp.spawn_failed }`.
#[test]
fn a_binary_removed_after_a_good_start_fails_the_restart_with_n9() {
    use std::os::unix::fs::PermissionsExt;
    let mut r = Rig::new("lsp-vanished");
    let program = r.cwd.join("rust-analyzer");
    std::fs::write(
        &program,
        format!("#!/bin/sh\n{}\n", server("{}").after_file("{d}/go").exit(3))
            .replace("{d}", &r.cwd.display().to_string()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    r.c.fake_program = Some(program.clone());
    let a = r.open("a.rs");
    r.until("never started", |r| r.spawns() == 1);
    std::fs::remove_file(&program).unwrap();
    r.touch("go");
    r.until("the restart never failed", |r| {
        matches!(
            r.c.supervised[RA].state,
            ServerState::Failed { code } if code == crate::ui::codes::LSP_SPAWN_FAILED
        )
    });
    let n9: Vec<String> = r
        .shown()
        .into_iter()
        .filter(|m| m.contains("failed to start"))
        .collect();
    assert_eq!(
        n9,
        ["language server rust-analyzer failed to start: rust-analyzer is not installed, not on PATH, or not executable"]
    );
    r.pass();
    assert_eq!(
        r.shown()
            .iter()
            .filter(|m| m.contains("failed to start"))
            .count(),
        1
    );
    // #2531 (review): a kind whose spawn failed has no answer of its own: `K` on a buffer never opened to
    // a server of it falls through to `'keywordprg'`.
    assert!(r.c.lsp_docs.contains_key(&a), "the first server held `a`");
    let b = r.open("b.rs");
    assert!(
        matches!(
            r.c.supervised[RA].state,
            ServerState::Failed { code } if code == crate::ui::codes::LSP_SPAWN_FAILED
        ),
        "opening `b` spawned nothing"
    );
    assert!(!r.c.lsp_docs.contains_key(&b), "no server holds `b`");
    assert_eq!(r.c.focused_server(&r.ws, &r.files), None);
    let bytes = r.ws.focused().doc.bytes().to_vec();
    let k = crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('K'));
    let mut status = Status::default();
    assert!(
        !r.c.on_normal_key(k, true, &r.ws, &r.files, &bytes, &mut status),
        "K falls through: {:?}",
        status.text()
    );
}

/// RFC-0046 test 11: `:untrust` during a backoff cancels the restart: nothing spawns at the deadline, and
/// the states and the command windows are gone. After `:trust`, the next focus spawns with a count of 0.
#[test]
fn untrust_during_a_backoff_cancels_the_restart() {
    let mut r = Rig::new("lsp-untrust-backoff");
    r.serve(&spawned().exit(3));
    r.open("a.rs");
    r.until("never crashed", |r| {
        matches!(r.c.supervised[RA].state, ServerState::Recovering { .. })
    });
    r.c.revoke_trust(&mut r.sched);
    assert!(r.c.supervised.is_empty() && r.c.solicits.is_empty());
    let spawns = r.spawns();
    r.pass_at(Instant::now() + Duration::from_secs(60));
    assert_eq!(r.spawns(), spawns, "no spawn while untrusted");
    let mut status = Status::default();
    r.c.grant_trust(&mut status);
    r.serve(&server("{}").idle());
    r.until("the next focus never spawned", |r| r.spawns() == spawns + 1);
    assert_eq!(r.c.supervised[RA].crashes, 0);
    assert!(matches!(
        r.c.supervised[RA].state,
        ServerState::Starting | ServerState::Ready { .. }
    ));
}

/// #2362: a server shown as hung before `:untrust` does not hide the first timeout of the one `:trust`
/// starts: a new client is not hung, whether or not it ever answers `initialize`.
#[test]
fn a_server_started_after_trust_is_not_hung() {
    let mut r = Rig::new("lsp-2362-trust-hung");
    // fd 3 keeps its stdout open: a closed one is an EOF, ended as silent after the grace (#2497).
    r.serve(&spawned().idle());
    r.open("a.rs");
    r.until("never spawned", |r| r.spawns() == 1);
    r.c.hung.insert(RA.to_string());
    r.c.revoke_trust(&mut r.sched);
    let mut status = Status::default();
    r.c.grant_trust(&mut status);
    r.until("the next focus never spawned", |r| r.spawns() == 2);
    assert!(!r.c.lsp[RA].ready(), "it never answers `initialize`");
    assert!(!r.c.hung.contains(RA), "the new server is not hung");
}

/// RFC-0046 test 12, a failed kind: `:lsp restart <key>` re-enables it with one spawn and a count of 0.
#[test]
fn lsp_restart_re_enables_a_failed_kind() {
    let mut r = Rig::new("lsp-restart-failed");
    r.serve(&spawned().exit(3));
    let a = r.open("a.rs");
    let t = r.until_from(
        Instant::now(),
        Duration::from_secs(20),
        "the kind never failed",
        |r| matches!(r.c.supervised[RA].state, ServerState::Failed { .. }),
    );
    assert_eq!(r.spawns(), 5);
    // The last crash's stop is done (a restart waits for it, RFC-0050).
    r.c.settle_stops(&mut r.sched);
    r.serve(&server("{}").idle());
    let mut status = Status::default();
    r.c.restart_cmd(
        &[RA.to_string()],
        &r.ws,
        &r.files,
        &mut status,
        &mut r.sched,
    );
    assert_eq!(
        status.text(),
        "",
        "a restart the user asked for shows nothing"
    );
    assert_eq!(r.c.supervised[RA].crashes, 0);
    assert_eq!(r.c.wake_ms(t), Some(0), "it starts on the next pass");
    r.pass_at(t);
    let pid = r.c.lsp[RA].pid();
    r.until("the restart never ran", |r| r.spawns() == 6);
    r.pass_at(t + Duration::from_secs(60));
    assert_eq!(r.c.lsp[RA].pid(), pid, "one spawn");
    assert!(r.c.lsp.contains_key(RA));
    let _ = a;
}

/// RFC-0046 test 12, a live server: `:lsp restart` (the focused buffer's kind) retires it now, its in-flight
/// request failing quietly (logged, not shown), reaps its process, and the next pass starts a new one with
/// the document reopened.
#[test]
fn lsp_restart_replaces_a_live_server_quietly() {
    let mut r = Rig::new("lsp-restart-live");
    r.serve(
        &server_picking(
            CHANGES,
            "log='{d}/first.log'; if [ -e '{d}/first' ]; then log='{d}/second.log'; fi",
            "$log",
        )
        .when("[ -e '{d}/first' ]", |s| s.run("wait; exit 0"))
        .run("touch '{d}/first'")
        .idle(),
    );
    let a = r.open("a.rs");
    r.until("never ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    // The first server marks itself after its `initialize` reply, so the second can tell it is second.
    r.until("the first server never marked itself", |r| {
        r.cwd.join("first").exists()
    });
    let hover = r.c.send(
        RA,
        "textDocument/hover",
        json!({}).into(),
        LspKind::Hover,
        a,
    );
    assert_eq!(hover, Some(2));
    let old = libc::pid_t::try_from(r.c.lsp[RA].pid()).expect("a pid");
    let mut status = Status::default();
    let lines = crate::observe::log::tests::Capture::run(|| {
        r.c.restart_cmd(&[], &r.ws, &r.files, &mut status, &mut r.sched);
    });
    assert_eq!(status.text(), "", "nothing shown: {:?}", status.text());
    let failed = crate::observe::log::tests::line(&lines, "lsp.request_failed");
    assert!(
        !failed.contains("error_code"),
        "logged, not shown: {failed}"
    );
    assert!(r.c.lsp.is_empty() && r.c.pending.is_empty());
    r.c.settle_stops(&mut r.sched);
    assert!(r.sched.lanes().is_empty());
    assert!(
        crate::platform::child::reap::peek(old).is_err(),
        "the old process was reaped"
    );
    r.until("the restart never reopened the document", |r| {
        r.opened("second.log").len() == 1
    });
    assert_eq!(r.spawns(), 2);
    assert!(r.shown().is_empty(), "{:?}", r.shown());
}

/// RFC-0046 test 12, during a backoff: the restart spawns on the next pass with a count of 0, and the old
/// deadline never fires a second spawn.
#[test]
fn lsp_restart_during_a_backoff_spawns_once() {
    let mut r = Rig::new("lsp-restart-backoff");
    r.serve(&spawned().exit(3));
    r.open("a.rs");
    let t = Instant::now();
    // Two crashes: the next start waits 1 s past the second.
    let t = r.until_from(t, Duration::ZERO, "never waited", |r| {
        matches!(
            r.c.supervised[RA].state,
            ServerState::Recovering { attempt: 2, .. }
        )
    });
    assert_eq!(r.spawns(), 2);
    // The last crash's stop is done (a restart waits for it, RFC-0050).
    r.c.settle_stops(&mut r.sched);
    r.serve(&server("{}").idle());
    let mut status = Status::default();
    r.c.restart_cmd(
        &[RA.to_string()],
        &r.ws,
        &r.files,
        &mut status,
        &mut r.sched,
    );
    assert_eq!(r.c.supervised[RA].crashes, 0);
    let now = Instant::now();
    r.pass_at(now);
    let pid = r.c.lsp[RA].pid();
    r.until("the restart never ran", |r| r.spawns() == 3);
    let _ = t;
    r.pass_at(now + Duration::from_secs(1));
    r.pass_at(now + Duration::from_secs(60));
    assert_eq!(r.c.lsp[RA].pid(), pid, "the old deadline fired nothing");
    assert_eq!(r.spawns(), 3);
}

/// RFC-0046 test 12, the errors: an unknown key, no server for the focused buffer, another subcommand,
/// each with its code; untrusted (#2460), the untrusted notice, then nvim 0.13's E5805 or E5806 for each
/// name, as nvim gives with no client, one row each.
#[test]
fn lsp_restart_errors_give_their_codes() {
    let mut r = Rig::new("lsp-restart-errors");
    r.serve(&server("{}").idle());
    r.open("a.rs");
    let mut status = Status::default();
    r.c.restart_cmd(
        &["gopls".to_string()],
        &r.ws,
        &r.files,
        &mut status,
        &mut r.sched,
    );
    assert_eq!(
        status.text(),
        "E5806: No active clients matching name: gopls"
    );
    assert_eq!(status.code(), Some(crate::ui::codes::E5806));
    let txt = r.ws.add_buffer(&b"x\n"[..], None);
    let bf = crate::app::dispatch::BufferFile {
        path: r.cwd.join("notes.txt"),
        fmt: Default::default(),
        read_only: false,
        reloads: 0,
        large: false,
        swapfile: true,
        load: crate::app::dispatch::next_load(),
    };
    r.files.insert(txt, bf);
    r.ws.focus_buffer(txt);
    let mut status = Status::default();
    r.c.restart_cmd(&[], &r.ws, &r.files, &mut status, &mut r.sched);
    assert_eq!(
        status.text(),
        "E5805: No clients attached to current buffer"
    );
    assert_eq!(status.code(), Some(crate::ui::codes::E5805));
    let mut status = Status::default();
    LspCoordinator::bad_subcommand("foo", &mut status);
    assert_eq!(status.text(), "E5800: Invalid :lsp subcommand: foo");
    assert_eq!(status.code(), Some(crate::ui::codes::E5800));
    r.c.revoke_trust(&mut r.sched);
    r.c.settle_stops(&mut r.sched);
    let notice = super::super::UNTRUSTED_NOTICE;
    let mut status = Status::default();
    let names = [RA.to_string(), "gopls".to_string()];
    r.c.restart_cmd(&names, &r.ws, &r.files, &mut status, &mut r.sched);
    assert_eq!(
        status.text(),
        format!(
            "{notice}\n\
             E5806: No active clients matching name: rust-analyzer\n\
             E5806: No active clients matching name: gopls"
        )
    );
    assert_eq!(status.code(), Some(crate::ui::codes::E5806));
    assert_eq!(status.history().len(), 3, "one :messages entry per row");
    let mut status = Status::default();
    r.c.restart_cmd(&[], &r.ws, &r.files, &mut status, &mut r.sched);
    assert_eq!(
        status.text(),
        format!("{notice}\nE5805: No clients attached to current buffer")
    );
    assert_eq!(status.code(), Some(crate::ui::codes::E5805));
    assert_eq!(r.spawns(), 1, "nothing started");
}

/// RFC-0046 test 5, without timing: in the pass that settles a crash, a publish the ingest stashed from
/// it and a conversion of its publish already on the pool are both dropped, so neither stores anything
/// after the end.
#[test]
fn the_pass_that_settles_a_crash_drops_its_stashed_and_converting_publishes() {
    let (mut c, mut ws, mut sched) = rig("diags-settle");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    let dir = crate::TestDir::new("lsp-settle-diags");
    let go = dir.join("go");
    let script = FakeServer::new().after_file(go.display()).exit(3);
    fake_server(&mut c, &mut sched, &script, doc, rev);
    std::fs::write(&go, b"").expect("write");
    wait(
        || {
            let now = Instant::now();
            let client = c.lsp.get_mut(RA).expect("the client");
            client.check_exit(now);
            client.end(now).is_some()
        },
        "the end was never known",
    );
    let uri = c.lsp_docs[&doc].uri.clone();
    let params = json!({"uri": uri, "diagnostics": [{"range": {
        "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}},
        "severity": 1, "message": "boom"}]});
    let files = Files::new();
    let mut status = Status::default();
    let snap = ws.focused().doc.snapshot();
    let mut pass = c.begin_pass(&ws, &files, &snap, Instant::now(), &mut status, &mut sched);
    assert!(pass.ended.iter().any(|(k, _)| k == RA), "settled this pass");
    pass.drained.stash_publish(RA, doc, params.clone().into());
    c.submit_publishes(&mut ws, vec![(doc, params.into())], Vec::new(), &mut sched);
    assert_eq!(c.diag_jobs.in_flight(), 1, "one conversion on the pool");
    c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
    assert!(c.lsp.is_empty());
    wait(
        || {
            c.settle_diagnostics(&mut ws, &mut sched);
            c.diag_jobs.in_flight() == 0
        },
        "a conversion never finished",
    );
    assert!(c.diagnostics_for(doc).is_empty(), "nothing was stored");
}

/// RFC-0046 R6a: the diagnostics a kind published for a document opened to an earlier client of it (its
/// `lsp_docs` entry not of the ending client's generation, as for a document still waiting to be
/// reopened) go when the kind's client ends.
#[test]
fn a_crash_clears_the_diagnostics_of_documents_opened_to_an_earlier_client() {
    let (mut c, mut ws, mut sched) = rig("diags-gen");
    let doc = ws.focused_buffer();
    let rev = ws.focused().doc.revision();
    let dir = crate::TestDir::new("lsp-gen-diags");
    let go = dir.join("go");
    let script = FakeServer::new().after_file(go.display()).exit(3);
    fake_server(&mut c, &mut sched, &script, doc, rev);
    c.lsp_docs.get_mut(&doc).expect("opened").client_gen += 100;
    let diag = crate::lsp::Diag {
        start: 0,
        end: 2,
        severity: crate::lsp::model::Severity::Error,
        message: "boom".into(),
    };
    c.diagnostics.set_fixed(doc, vec![diag]);
    std::fs::write(&go, b"").expect("write");
    let mut status = Status::default();
    run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
        c.lsp.is_empty()
    });
    assert!(c.diagnostics_for(doc).is_empty(), "no stale diagnostics");
}

/// RFC-0046 R6a: an edit the ended server asked for (`workspace/applyEdit`) that waits to be applied is
/// dropped with it, so its reply never reaches a new client under the old request id.
#[test]
fn a_retired_servers_waiting_edits_are_dropped() {
    let mut r = Rig::new("lsp-restart-edits");
    r.serve(&server("{}").idle());
    r.open("a.rs");
    r.until("never ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    r.c.pending_server_edits.push(super::super::ServerEdit {
        key: RA.to_string(),
        reply_id: json!(7).into(),
        edit: Default::default(),
        sent: None,
    });
    let mut status = Status::default();
    r.c.restart_cmd(
        &[RA.to_string()],
        &r.ws,
        &r.files,
        &mut status,
        &mut r.sched,
    );
    assert!(r.c.pending_server_edits.is_empty());
}

/// RFC-0045 R3: a library file never starts a server, a restart included. After a crash with only a
/// library document left to reopen, no restart is spawned, however late; a project file starts the
/// kind again, and the library document is reopened to that server.
#[test]
fn a_library_document_restarts_no_server() {
    let mut r = Rig::new("lsp-restart-library");
    let cache = crate::TestDir::new("lsp-restart-library-cache");
    let lib = cache.join("cargo/registry/src/index/dep-1.0.0/src/lib.rs");
    std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
    std::fs::write(&lib, "fn main() {}\n").unwrap();
    let cargo = cache.join("cargo").into_os_string();
    r.c.inject_libraries(crate::lsp::libraries::Libraries::from_vars(|k| {
        (k == "CARGO_HOME").then(|| cargo.clone())
    }));
    // The first server crashes on cue (or when this test ends: dropping its client ends it sooner); the
    // second records what it reads.
    r.serve(
        &server_picking(
            CHANGES,
            "log='{d}/first.log'; if [ -e '{d}/crashed' ]; then log='{d}/second.log'; fi",
            "$log",
        )
        .when("[ -e '{d}/crashed' ]", |s| s.run("wait; exit 0"))
        .run("touch '{d}/crashed'")
        .after_file("{d}/go")
        .exit(3),
    );
    let main = r.open("src/main.rs");
    r.until("the first server never became ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    let id = r.ws.add_buffer(&b"fn main() {}\n"[..], None);
    r.files.insert(
        id,
        crate::app::dispatch::BufferFile {
            path: lib.clone(),
            fmt: Default::default(),
            read_only: false,
            reloads: 0,
            large: false,
            swapfile: true,
            load: crate::app::dispatch::next_load(),
        },
    );
    r.ws.focus_buffer(id);
    r.pass();
    assert!(r.c.lsp_docs.contains_key(&id), "sent to the running server");
    r.c.forget_buffer(main);
    r.touch("go");
    r.until("the crash was never settled", |r| r.c.lsp.is_empty());
    for _ in 0..3 {
        r.pass_at(Instant::now() + Duration::from_secs(3600));
    }
    assert!(r.c.lsp.is_empty(), "no restart for a library document");
    assert_eq!(r.spawns(), 1);

    r.open("src/other.rs");
    let uri = crate::lsp::path_to_uri(&std::fs::canonicalize(&lib).unwrap());
    r.until("the library document was never reopened", |r| {
        r.opened("second.log").iter().any(|(u, _)| *u == uri)
    });
    assert_eq!(r.spawns(), 2);
}

/// #2500 round 1: a document a kind still owes a reopen is a buffer the walker sees, and its wipe takes it
/// off every kind's list.
#[test]
fn a_wiped_buffer_leaves_no_reopen_behind() {
    let mut ws = Workspace::new(&b""[..]);
    let id = ws.add_buffer(&b"fn main() {}\n"[..], None);
    let mut c = LspCoordinator::new(
        PathBuf::from("/nonexistent-ruse-trust"),
        crate::config::trust::Trusted::test(false),
    );
    let mut s = Supervised::new(ServerState::Starting);
    s.reopen.push(id);
    c.supervised.insert(RA.to_string(), s);
    assert!(
        c.buffer_ids().any(|d| d == id),
        "the walker sees the reopen list"
    );
    c.forget_buffer(id);
    assert!(c.buffer_ids().all(|d| d != id), "the wipe forgot it");
}
