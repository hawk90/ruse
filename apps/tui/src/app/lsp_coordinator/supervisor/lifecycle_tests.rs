//! LSP session leak and child-lifecycle checks (#1753), the LSP half of #915 beside the PTY's
//! `pty/lifecycle_tests.rs`: after many rounds of a language server started and ended through the
//! coordinator and its supervisor (RFC-0046), whether it exited cleanly, crashed and was restarted after
//! its backoff, was replaced by `:lsp restart`, or was stopped by `:untrust`, the process holds exactly
//! the fds and threads it had before and has no child left, so neither a pipe to a server, the reader or
//! writer thread, nor a server process (as a zombie) leaks. A coordinator dropped with its server live
//! (the editor quitting) ends each round that leaves one running.
//!
//! The counting only holds with nothing else running, so the probe runs alone in a fresh copy of the test
//! binary, as the PTY probes do ([`run_probe`]). The writer thread is detached and ends only once its
//! `Writer` drops or its lane is closed (#2361), so the counts are awaited with a bound, never read once.
//!
//! The fake servers end on their own once the test process is gone, so a failed probe leaks nothing: the
//! long-lived ones read their stdin (`cat`) and end at its EOF, which the client's `Drop` or the process's
//! death gives them; the others exit right after answering `initialize`.

use std::time::{Duration, Instant};

use super::tests::{server, Rig};
use super::ServerState;
use crate::app::lsp_coordinator::LspCoordinator;
use crate::app::messages::Status;
use crate::lsp::LspClient;
use crate::pty::lifecycle_tests::{
    gone, no_children_left, open_fds, run_probe, settles_to, thread_count,
};

/// Set (to the probe's name) in the isolated child test process that runs one counting probe.
const PROBE_ENV: &str = "RUSE_LSP_LEAK_PROBE";
const RA: &str = "rust-analyzer";
/// Upper bound for anything that should happen promptly, as the PTY probes use.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long the counts must hold still before they count as a baseline.
const STEADY: Duration = Duration::from_millis(200);

/// A server that answers `initialize`, then reads its stdin to EOF. `exec 3>&1` keeps its stdout open:
/// `cat`'s own stdout is /dev/null, and a server whose stdout closes early ends its client at once.
const LIVES: &str = "exec 3>&1; exec cat >/dev/null";

/// How a round's server ends, one per teardown path.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// Exits 0 on its own after `initialize`: the kind is `Stopped`.
    CleanExit,
    /// The first exits 3 after `initialize`; the supervisor restarts it after the backoff, and the
    /// coordinator is dropped with the second one live.
    CrashRestart,
    /// `:lsp restart` retires a live server and starts another; the coordinator is dropped with it live.
    ManualRestart,
    /// `:untrust` stops a live server.
    Untrust,
}

/// Whether the rig's server is up and answered `initialize`.
fn ready(r: &Rig) -> bool {
    r.c.lsp.get(RA).is_some_and(LspClient::ready)
}

/// The pids of every server the rig started (each records `$$`, the process the client spawned).
fn spawned_pids(r: &Rig) -> Vec<libc::pid_t> {
    std::fs::read_to_string(r.cwd.join("spawns"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// Run one round that ends as `how`, drop its coordinator, and check that every server it started is
/// gone (not even a zombie) and that this process has no child left.
fn round(n: usize, how: Ending) {
    let mut r = Rig::new(&format!("lsp-leak-{n}-{how:?}"));
    match how {
        Ending::CleanExit => {
            r.serve(&server("{}", "exit 0"));
            r.open("a.rs");
            r.until("never stopped", |r| {
                r.c.lsp.is_empty()
                    && r.c
                        .supervised
                        .get(RA)
                        .is_some_and(|s| s.state == ServerState::Stopped)
            });
        }
        Ending::CrashRestart => {
            r.serve(&server(
                "{}",
                &format!(
                    "if [ -e '{{d}}/crashed' ]; then {LIVES}; fi; touch '{{d}}/crashed'; exit 3"
                ),
            ));
            r.open("a.rs");
            r.until_from(
                Instant::now(),
                Duration::from_secs(20),
                "the crash was never restarted",
                |r| r.spawns() == 2 && ready(r),
            );
        }
        Ending::ManualRestart => {
            r.serve(&server("{}", LIVES));
            r.open("a.rs");
            r.until("never ready", ready);
            let mut status = Status::default();
            r.c.restart_cmd(None, &r.ws, &r.files, &mut status, &mut r.sched);
            r.until("the restart never ran", |r| r.spawns() == 2 && ready(r));
        }
        Ending::Untrust => {
            r.serve(&server("{}", LIVES));
            r.open("a.rs");
            r.until("never ready", ready);
            assert_eq!(r.c.revoke_trust(&mut r.sched), 1, "one server stopped");
            assert!(r.c.lsp.is_empty());
        }
    }
    let pids = spawned_pids(&r);
    let want = match how {
        Ending::CleanExit | Ending::Untrust => 1,
        Ending::CrashRestart | Ending::ManualRestart => 2,
    };
    assert_eq!(pids.len(), want, "round {n}, {how:?}: servers started");
    drop(r);
    // Each server first: `no_children_left` reaps whatever zombie its `waitpid(-1)` finds, so only
    // `kill(pid, 0)` failing with ESRCH proves the editor reaped the server itself.
    for pid in pids {
        assert!(
            settles_to(true, || gone(pid)),
            "round {n}, {how:?}: server {pid} left behind (running or zombie)"
        );
    }
    assert!(
        settles_to(true, no_children_left),
        "round {n}, {how:?}: a child is left unreaped"
    );
}

/// This process's fd and thread counts once they hold still: two reads [`STEADY`] apart agree (polled
/// every 50 ms, for at most [`PATIENCE`]), so a detached writer thread still ending does not
/// inflate a baseline.
fn settled_counts() -> (usize, Option<usize>) {
    let read = || (open_fds().len(), thread_count());
    let deadline = Instant::now() + PATIENCE;
    let mut last = read();
    let mut since = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let now = read();
        if now != last {
            (last, since) = (now, Instant::now());
        } else if since.elapsed() >= STEADY {
            return now;
        }
    }
    panic!("the fd and thread counts never held still: last {last:?}");
}

/// Outer half of [`fds_threads_and_children_return_to_baseline_probe`].
#[test]
fn fds_threads_and_children_return_to_baseline() {
    if std::env::var_os(PROBE_ENV).is_some() {
        return; // this copy runs only its probe
    }
    run_probe(
        "app::lsp_coordinator::supervisor::lifecycle_tests",
        PROBE_ENV,
        "fds_threads_and_children_return_to_baseline_probe",
    );
}

/// Start and end language servers through every teardown path, five rounds each; afterwards the process
/// holds exactly the fds and threads it had before and has no child left.
#[test]
fn fds_threads_and_children_return_to_baseline_probe() {
    if std::env::var(PROBE_ENV).as_deref()
        != Ok("fds_threads_and_children_return_to_baseline_probe")
    {
        return;
    }
    // An inherited ignored SIGCHLD makes Linux reap every child by itself, and the reap checks would prove
    // nothing; the binary's startup resets it, a test binary does not (#1905).
    crate::signals::reset_child_reaping();
    // A warm-up round starts whatever the first one starts lazily (the log, the scheduler's state); its
    // servers are reaped on this thread (`lsp::process::end_all`), but its detached writer threads may still
    // be ending, so the baseline is taken once the counts hold still.
    round(0, Ending::ManualRestart);
    let (fds, threads) = settled_counts();

    let endings = [
        Ending::CleanExit,
        Ending::CrashRestart,
        Ending::ManualRestart,
        Ending::Untrust,
    ];
    for n in 1..=5 {
        for how in endings {
            round(n, how);
        }
    }

    let after = settles_to(fds, || open_fds().len());
    assert_eq!(after, fds, "fds leaked: {fds} open before, {after} after");
    if let Some(before) = threads {
        let after = settles_to(threads, thread_count);
        assert_eq!(
            after, threads,
            "threads leaked: {before} before, {after:?} after"
        );
    }
}

/// #2368, #2361: a live server is sent `shutdown` and then `exit`, and nothing after, whether the
/// coordinator is dropped (the editor quitting) or `:untrust` stops it before closing its lanes. The
/// server records its stdin and never answers `shutdown`, so `exit` follows the grace. It ignores
/// `SIGTERM`: the stop puts `exit` in the pipe and closes it (awaited up to `FLUSH_GRACE`) before any
/// signal, and the server then reads to that EOF; only `SIGKILL`, 200 ms later, could cut that short.
#[test]
fn a_live_server_receives_shutdown_then_exit() {
    // What the log guarantees whatever the load: `shutdown` arrived, and `exit`, if it was read before
    // the server was killed, came after it, last. The writer's own success is checked where the client
    // can be reached (`lsp::client`'s stop tests); here the coordinator drops it.
    let check = |r: &Rig, untrust: bool| {
        let got: Vec<String> = r
            .sent("stdin")
            .iter()
            .filter_map(|m| m["method"].as_str().map(str::to_string))
            .collect();
        let shutdown = got.iter().position(|m| m == "shutdown");
        assert!(
            shutdown.is_some(),
            "untrust: {untrust}, no shutdown: {got:?}"
        );
        if let Some(exit) = got.iter().position(|m| m == "exit") {
            assert!(
                exit > shutdown.unwrap_or(0) && exit + 1 == got.len(),
                "untrust: {untrust}: {got:?}"
            );
        }
    };
    let recorder = server("{}", "trap '' TERM; exec 3>&1; exec cat >'{d}/stdin'");
    for untrust in [false, true] {
        let mut r = Rig::new(&format!("lsp-shutdown-order-{untrust}"));
        r.serve(&recorder);
        r.open("a.rs");
        r.until("never ready", ready);
        if untrust {
            assert_eq!(r.c.revoke_trust(&mut r.sched), 1, "one server stopped");
        } else {
            let fresh = LspCoordinator::new(r.cwd.clone(), true);
            drop(std::mem::replace(&mut r.c, fresh));
        }
        check(&r, untrust);
    }
}
