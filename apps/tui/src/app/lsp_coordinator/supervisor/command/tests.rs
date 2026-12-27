//! `:lsp stop`, `disable` and `enable` against fake `sh` servers (#2395).

use std::time::{Duration, Instant};

use super::super::tests::{server, Rig, CHANGES};
use super::*;

const RA: &str = "rust-analyzer";

fn names(n: &[&str]) -> Vec<String> {
    n.iter().map(|s| (*s).to_string()).collect()
}

/// Run `:lsp {sub} {names}` on the rig; what it showed.
fn run(r: &mut Rig, sub: LspSub, n: &[&str]) -> Status {
    let mut status = Status::default();
    r.c.lsp_cmd(sub, &names(n), &r.ws, &r.files, &mut status, &mut r.sched);
    status
}

/// A rig whose servers run until their stdin closes, with `a.rs` open to a ready one.
fn running(name: &str) -> (Rig, ruse_core::DocumentId) {
    let mut r = Rig::new(name);
    r.serve(&server(CHANGES).idle());
    let a = r.open("a.rs");
    r.until("never ready", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    (r, a)
}

/// `:lsp stop` stops the focused buffer's server (its requests failing quietly) and says nothing; the
/// kind is `Stopped`, so nothing starts it by the clock or a focus, and a load does (R6c). A second
/// stop has no server: E5805; a name with none, E5806, one row per name.
#[test]
fn lsp_stop_stops_the_server_until_a_load() {
    let (mut r, a) = running("lsp-stop");
    let hover = r.c.send(
        RA,
        "textDocument/hover",
        serde_json::json!({}).into(),
        crate::app::lsp_coordinator::LspKind::Hover,
        a,
    );
    assert!(hover.is_some());
    let pid = libc::pid_t::try_from(r.c.lsp[RA].pid()).expect("a pid");
    let lines = crate::observe::log::tests::Capture::run(|| {
        let shown = run(&mut r, LspSub::Stop, &[]);
        assert_eq!(shown.text(), "");
    });
    assert!(r.c.lsp.is_empty() && r.c.pending.is_empty());
    // RFC-0050: the stop runs on; its lanes close once it is done.
    r.c.settle_stops(&mut r.sched);
    assert!(r.sched.lanes().is_empty());
    assert!(
        crate::platform::child::reap::peek(pid).is_err(),
        "ended and reaped"
    );
    assert!(crate::observe::log::tests::line(&lines, "lsp.request_failed").contains("lsp.hover"));
    assert_eq!(r.c.supervised[RA].state, ServerState::Stopped);
    r.pass_at(Instant::now() + Duration::from_secs(3600));
    assert_eq!(r.spawns(), 1, "not started by the clock");
    let shown = run(&mut r, LspSub::Stop, &[]);
    assert_eq!(shown.text(), NO_CLIENT_HERE);
    assert_eq!(shown.code(), Some(crate::ui::codes::E5805));
    let shown = run(&mut r, LspSub::Stop, &[RA, "gopls"]);
    assert_eq!(
        shown.text(),
        "E5806: No active clients matching name: rust-analyzer\n\
         E5806: No active clients matching name: gopls"
    );
    assert_eq!(shown.history().len(), 2);
    r.reload(a);
    r.until("the load never started it", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    assert_eq!(r.spawns(), 2);
}

/// `:lsp stop a b` stops the named servers together (#1016): two servers that never answer `shutdown`
/// are stopped in one batch, sharing one grace, where stopping them one by one waits a grace for each.
/// Their lanes close after they are stopped (#2361).
#[test]
fn lsp_stop_of_two_hung_servers_shares_one_grace() {
    let mut r = Rig::new("lsp-stop-two");
    // Reads stdin to its end and answers nothing: `shutdown` is never answered; `exit` and the closed
    // stdin end it.
    r.serve(&server(CHANGES).idle());
    r.open("a.rs");
    r.open("main.go");
    r.until("never ready", |r| {
        [RA, "gopls"]
            .iter()
            .all(|k| r.c.lsp.get(*k).is_some_and(crate::lsp::LspClient::ready))
    });
    crate::lsp::client::STOP_BATCHES.with(|b| b.borrow_mut().clear());
    let t = Instant::now();
    let shown = run(&mut r, LspSub::Stop, &[RA, "gopls"]);
    let took = t.elapsed();
    assert_eq!(shown.text(), "");
    assert_eq!(
        crate::lsp::client::STOP_BATCHES.with(|b| b.borrow().clone()),
        vec![2],
        "one batch of two, not one per server"
    );
    // A hang bound only: the batch is the claim, and the waits after the grace stretch under load (#2297).
    assert!(
        took < crate::app::lsp_coordinator::HANG_GUARD,
        "the stop took {took:?}"
    );
    assert!(r.c.lsp.is_empty());
    r.c.settle_stops(&mut r.sched);
    assert!(r.sched.lanes().is_empty(), "both kinds' lanes closed");
    for key in [RA, "gopls"] {
        assert_eq!(r.c.supervised[key].state, ServerState::Stopped, "{key}");
    }
}

/// `:lsp enable` untrusted enables the kind all the same and gives the untrusted notice, as `:lsp
/// restart` does: nothing starts until `:trust`.
#[test]
fn lsp_enable_untrusted_says_so() {
    let mut r = Rig::new("lsp-enable-untrusted");
    r.serve(&server(CHANGES).idle());
    run(&mut r, LspSub::Disable, &["gopls"]);
    r.c.revoke_trust(&mut r.sched);
    assert_eq!(r.c.supervised["gopls"].state, ServerState::Disabled);
    let shown = run(&mut r, LspSub::Enable, &["gopls", "nope"]);
    assert_eq!(
        shown.text(),
        format!(
            "{}\nE5801: No client config named: nope",
            crate::app::lsp_coordinator::UNTRUSTED_NOTICE
        )
    );
    assert_ne!(r.c.supervised["gopls"].state, ServerState::Disabled);
}

/// `:lsp disable` stops the focused buffer's server and keeps it from starting: not by a load, not by
/// `:lsp restart` (E5806), not after `:untrust` and `:trust`; a request says how to enable it, and the
/// checkhealth row says it is disabled. `:lsp enable` starts it again and reopens the document.
#[test]
fn lsp_disable_keeps_the_server_off_until_enable() {
    let (mut r, a) = running("lsp-disable");
    assert_eq!(run(&mut r, LspSub::Disable, &[]).text(), "");
    assert!(r.c.lsp.is_empty());
    r.c.settle_stops(&mut r.sched);
    assert_eq!(r.c.supervised[RA].state, ServerState::Disabled);
    r.reload(a);
    r.pass();
    r.pass();
    assert_eq!(r.spawns(), 1, "a load does not start a disabled kind");
    assert_eq!(
        r.hover(),
        "hover failed: language server disabled; :lsp enable rust-analyzer"
    );
    let shown = run(&mut r, LspSub::Restart, &[RA]);
    assert_eq!(
        shown.text(),
        "E5806: No active clients matching name: rust-analyzer"
    );
    let row = r.c.server_health(Instant::now());
    assert_eq!(
        row[0].detail,
        "disabled by :lsp disable; :lsp enable rust-analyzer"
    );
    r.c.revoke_trust(&mut r.sched);
    r.c.grant_trust(&mut Status::default());
    r.reload(a);
    r.pass();
    assert_eq!(r.spawns(), 1, "still disabled after :untrust and :trust");
    assert_eq!(run(&mut r, LspSub::Enable, &[]).text(), "");
    r.until("enable never started it", |r| {
        r.c.lsp.get(RA).is_some_and(crate::lsp::LspClient::ready)
    });
    assert_eq!(r.spawns(), 2);
    assert!(r.shown().is_empty(), "{:?}", r.shown());
}

/// `:lsp disable {name}` takes a kind with no server too, and `:lsp enable {name}` gives it back with
/// nothing started until a file of it syncs; an unknown name is E5801 for each, the known ones still
/// taking effect.
#[test]
fn lsp_disable_and_enable_by_name() {
    let mut r = Rig::new("lsp-disable-name");
    r.serve(&server(CHANGES).idle());
    let shown = run(&mut r, LspSub::Disable, &["gopls", "nope", "x*"]);
    assert_eq!(
        shown.text(),
        "E5801: No client config named: nope\nE5801: No client config named: x*"
    );
    assert_eq!(shown.code(), Some(crate::ui::codes::E5801));
    assert_eq!(r.c.supervised["gopls"].state, ServerState::Disabled);
    let complete = r.c.completion_names();
    let of = |sub: &str| complete.iter().find(|(s, _)| *s == sub).unwrap().1.clone();
    assert_eq!(of("enable"), ["gopls"]);
    assert!(!of("disable").contains(&"gopls".to_string()));
    assert!(of("restart").is_empty() && of("stop").is_empty());
    let shown = run(&mut r, LspSub::Enable, &["gopls", "nope"]);
    assert_eq!(shown.text(), "E5801: No client config named: nope");
    r.pass();
    assert_eq!(r.spawns(), 0, "nothing of it is open");
    assert!(r.c.may_spawn("gopls", 0));
}

/// The errors with no name, by the focused buffer (nvim 0.13): `enable` on a buffer with no file
/// extension is E5802, on one no kind serves E5803 with the extension; `disable` with no server for
/// the buffer is E5804; `restart` E5805.
#[test]
fn lsp_errors_by_the_focused_buffer() {
    let mut r = Rig::new("lsp-errors");
    let shown = run(&mut r, LspSub::Enable, &[]);
    assert_eq!(shown.text(), "E5802: Current buffer has no filetype");
    assert_eq!(shown.code(), Some(crate::ui::codes::E5802));
    let txt = r.ws.add_buffer(&b"x\n"[..], None);
    r.files.insert(
        txt,
        crate::app::dispatch::BufferFile {
            path: r.cwd.join("notes.txt"),
            fmt: Default::default(),
            read_only: false,
            reloads: 0,
            large: false,
            swapfile: true,
            load: crate::app::dispatch::next_load(),
        },
    );
    r.ws.focus_buffer(txt);
    let shown = run(&mut r, LspSub::Enable, &[]);
    assert_eq!(shown.text(), "E5803: No configs for filetype: txt");
    assert_eq!(shown.code(), Some(crate::ui::codes::E5803));
    let shown = run(&mut r, LspSub::Disable, &[]);
    assert_eq!(
        shown.text(),
        "E5804: No configs with clients attached to current buffer"
    );
    assert_eq!(shown.code(), Some(crate::ui::codes::E5804));
    assert_eq!(run(&mut r, LspSub::Restart, &[]).text(), NO_CLIENT_HERE);
}

/// #2460: untrusted, no server runs, which is nvim 0.13's case of no client (probed with `nvim -u NONE`):
/// `:lsp stop` gives E5805 and `:lsp stop {name}` E5806, as there; `:lsp restart`, which would start one,
/// gives the untrusted notice first, then the same errors. Nothing starts.
#[test]
fn lsp_untrusted_gives_nvims_no_client_errors() {
    let (mut r, _) = running("lsp-untrusted");
    r.c.revoke_trust(&mut r.sched);
    assert!(r.c.lsp.is_empty());
    // Once its stop is done: a second stop during it would hurry it (RFC-0050 Q3).
    r.c.settle_stops(&mut r.sched);
    let shown = run(&mut r, LspSub::Stop, &[]);
    assert_eq!(shown.text(), NO_CLIENT_HERE);
    assert_eq!(shown.code(), Some(crate::ui::codes::E5805));
    let shown = run(&mut r, LspSub::Stop, &[RA]);
    assert_eq!(
        shown.text(),
        "E5806: No active clients matching name: rust-analyzer"
    );
    let notice = crate::app::lsp_coordinator::UNTRUSTED_NOTICE;
    let shown = run(&mut r, LspSub::Restart, &[]);
    assert_eq!(shown.text(), format!("{notice}\n{NO_CLIENT_HERE}"));
    assert_eq!(shown.code(), Some(crate::ui::codes::E5805));
    let shown = run(&mut r, LspSub::Restart, &[RA]);
    assert_eq!(
        shown.text(),
        format!("{notice}\nE5806: No active clients matching name: rust-analyzer")
    );
    r.pass();
    assert_eq!(r.spawns(), 1, "nothing started");
}
