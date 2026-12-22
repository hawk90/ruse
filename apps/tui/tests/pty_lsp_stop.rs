//! A language server stopped inside the session never freezes the editor (RFC-0050 slice 2, #2528, D-092),
//! through the real binary on a PTY. Every stop is held on the server's reply, not on time: the editor's
//! shutdown grace is raised past the hang guard (debug-only `RUSE_DEBUG_SHUTDOWN_GRACE_MS`, which raises the
//! reaper's watch with it), and the scripted server answers `shutdown` only once the test creates `go`
//! (`--answer-shutdown-on`). So text typed after the stop shows on the screen before `go` only if the loop
//! did not wait for the server; with a blocking stop the wait reaches the hang guard.
//!
//! Each start of the server is numbered by its shim, which appends `start <pid>` to `starts` before it
//! execs the server; the server appends `exit <pid>` there when it reads `exit` (`--exit-log`). The order
//! of that file is the order of the starts and the ends (D-087: one live process per kind).
//!
//! Every wait is a hang guard ([`HANG_GUARD`]) on a file a server writes or on screen text (#2297).

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: `kill(pid, 0)` checks whether the editor's language server is gone"
)]
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;
use support::fake_lsp::FakeServer;
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// The editor's shutdown grace raised past the hang guard: only the server's reply ends the wait for it.
fn held_grace() -> String {
    format!("RUSE_DEBUG_SHUTDOWN_GRACE_MS={}", HANG_GUARD.as_millis())
}

/// Start ruse on `a.rs` in a trusted scratch workspace whose `rust-analyzer` is the scripted server with
/// `args` (each start numbered: `opened<n>`, `methods<n>`), with the extra environment `env`.
fn start(args: &str, env: &[&str]) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let shim = format!(
        r#"#!/bin/sh
echo "start $$" >> starts
n=$(grep -c start starts)
exec python3 '{}' --ready-file "opened$n" --method-log "methods$n" --exit-log starts {args}
"#,
        server.display()
    );
    shim_start(dir, &shim, env)
}

/// [`start`] with the shim `shim` itself.
fn shim_start(dir: Scratch, shim: &str, env: &[&str]) -> (Scratch, Editor) {
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path_env = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let mut envs = vec![path_env.as_str(), trust_env.as_str()];
    envs.extend_from_slice(env);
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &envs);
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened1").exists()),
        "the server never got didOpen:\n{}",
        ed.rows().join("\n")
    );
    (dir, ed)
}

/// The lines of `starts`: `start <pid>` and `exit <pid>`, in order.
fn starts(dir: &Scratch) -> Vec<String> {
    std::fs::read_to_string(dir.path("starts"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The pid of start `n` (from 1).
fn pid(dir: &Scratch, n: usize) -> libc::pid_t {
    starts(dir)
        .iter()
        .filter_map(|l| l.strip_prefix("start "))
        .nth(n - 1)
        .and_then(|p| p.trim().parse().ok())
        .expect("a pid")
}

/// The methods start `n` of the server read, in order.
fn methods(dir: &Scratch, n: usize) -> Vec<String> {
    std::fs::read_to_string(dir.path(&format!("methods{n}")))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Wait until start `n` of the server has read `method`.
fn read(dir: &Scratch, n: usize, method: &str) {
    assert!(
        wait_until(HANG_GUARD, || methods(dir, n).iter().any(|m| m == method)),
        "start {n} never read {method}: {:?}",
        methods(dir, n)
    );
}

/// Whether `pid` is gone (signal 0 finds no process).
fn gone_now(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes whether the pid exists.
    unsafe { libc::kill(pid, 0) != 0 }
}

/// Type `text` and wait (a hang guard) until it shows on the screen: the loop took and painted the keys.
fn typed_shows(ed: &mut Editor, keys: &str, text: &str, what: &str) {
    let mark = ed.mark();
    ed.send(keys.as_bytes());
    let shown = wait_until(HANG_GUARD, || {
        ed.rows().iter().any(|r| r.contains(text)) || ed.screen_bytes()[mark..].contains(text)
    });
    assert!(
        shown,
        "{what}: the typed text never showed while the stop was held (the loop blocked on the server):\n{}",
        ed.rows().join("\n")
    );
}

/// T8: after each stop command, with the server holding its reply to `shutdown`, typed text is painted
/// before the test lets the server answer; then the server is sent `exit`. In both profiles: `:lsp stop`,
/// `:lsp restart`, `:lsp disable` and `:untrust` in Vim's, `M-x eglot-reconnect` in Emacs's.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn typed_text_paints_while_each_stop_is_held() {
    let grace = held_grace();
    for cmd in [
        ":lsp stop\r",
        ":lsp restart\r",
        ":lsp disable\r",
        ":untrust\r",
    ] {
        let (dir, mut ed) = start("--answer-shutdown-on go", &[&grace]);
        ed.send(cmd.as_bytes());
        read(&dir, 1, "shutdown");
        if cmd == ":untrust\r" {
            // The untrusted notice follows the command's own message, at the hit-enter prompt.
            ed.wait_for_after_within(0, "Press ENTER", HANG_GUARD);
            ed.send(b"\r");
        }
        typed_shows(&mut ed, "iTYPED", "TYPED", cmd.trim());
        if cmd == ":untrust\r" {
            // T6's message, in `:messages`: the servers are cut off, not gone yet.
            let mark = ed.mark();
            ed.send(format!("{ESC}:messages\r").as_bytes());
            let text = ed.wait_for_after_within(mark, "stopping", HANG_GUARD);
            let rows = ed.rows().concat();
            assert!(rows.contains("1 language server stopping"), "{text}");
            ed.send(b"\r");
        }
        std::fs::write(dir.path("go"), b"").expect("go");
        read(&dir, 1, "exit");
        ed.keys(&format!("{ESC}:qa!\r"));
        assert_eq!(ed.exit_status(), 0, "{}", cmd.trim());
    }
    let profile = "RUSE_PROFILE=emacs";
    let (dir, mut ed) = start("--answer-shutdown-on go", &[&grace, profile]);
    ed.keys("\x1bxeglot-reconnect\r");
    read(&dir, 1, "shutdown");
    typed_shows(&mut ed, "TYPED", "TYPED", "M-x eglot-reconnect");
    std::fs::write(dir.path("go"), b"").expect("go");
    read(&dir, 1, "exit");
    ed.signal(libc::SIGTERM);
    assert_eq!(ed.exit_within(HANG_GUARD), Some(-libc::SIGTERM));
}

/// T9: `:lsp restart` starts the new server only once the old one is gone, with no key typed after the
/// test lets the old one answer: `starts` reads `start A`, `exit A`, `start B`. While the old one is held,
/// one start.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn a_restart_starts_the_new_server_after_the_old_one_exits() {
    let (dir, mut ed) = start("--answer-shutdown-on go", &[&held_grace()]);
    ed.send(b":lsp restart\r");
    read(&dir, 1, "shutdown");
    typed_shows(&mut ed, "iTYPED", "TYPED", ":lsp restart");
    assert_eq!(starts(&dir).len(), 1, "{:?}", starts(&dir));
    // The last key: from here on only the server's reply and the editor's own wakes move it.
    std::fs::write(dir.path("go"), b"").expect("go");
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the new server never started: {:?}",
        starts(&dir)
    );
    let (a, b) = (pid(&dir, 1), pid(&dir, 2));
    assert_eq!(
        starts(&dir),
        [
            format!("start {a}"),
            format!("exit {a}"),
            format!("start {b}")
        ]
    );
    ed.keys(&format!("{ESC}:qa!\r"));
    assert_eq!(ed.exit_status(), 0);
}

/// T10: quitting while a stop is held restores the terminal first (#2421), then finishes the stop: the
/// alternate screen is left while the editor still waits for the server, and once the server answers the
/// editor exits 0 with the server gone.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn quit_during_a_held_stop_restores_then_finishes_it() {
    let (dir, mut ed) = start("--answer-shutdown-on go", &[&held_grace()]);
    let server = pid(&dir, 1);
    ed.send(b":lsp stop\r");
    read(&dir, 1, "shutdown");
    let mark = ed.mark();
    ed.send(b":q\r");
    assert!(
        wait_until(HANG_GUARD, || ed.screen_bytes()[mark..]
            .contains("\u{1b}[?1049l")),
        "the terminal was not restored before the stop's wait"
    );
    assert!(ed.is_running(), "the quit waits for the held stop");
    std::fs::write(dir.path("go"), b"").expect("go");
    assert_eq!(ed.exit_within(HANG_GUARD), Some(0));
    // The stop was finished, not abandoned: the server was sent `exit` (an abandoned one only sees its
    // stdin close when the editor exits).
    assert_eq!(methods(&dir, 1).last().map(String::as_str), Some("exit"));
    assert!(
        wait_until(HANG_GUARD, || gone_now(server)),
        "the server outlived the editor"
    );
}

/// T11 (Q3): a second `:lsp stop` of a server that is being stopped skips the rest of its shutdown grace:
/// it is sent `exit` at once, though it never answers `shutdown` and the grace is held past the guard.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn a_second_stop_sends_exit_at_once() {
    // The grace is held past three guards, so the `exit` the wait below sees is the hurried one.
    let grace = format!(
        "RUSE_DEBUG_SHUTDOWN_GRACE_MS={}",
        3 * HANG_GUARD.as_millis()
    );
    let (dir, mut ed) = start("--ignore-shutdown", &[&grace]);
    ed.send(b":lsp stop\r");
    read(&dir, 1, "shutdown");
    ed.send(b":lsp stop\r");
    read(&dir, 1, "exit");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// How many passes the editor has made (the debug build's `RUSE_DEBUG_PASS_FILE`).
fn passes(file: &Path) -> u64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// T12: a restart held behind its old server's stop makes no busy passes: in some second while it is
/// held, at most one pass runs (the restart's deadline is kept, not timed; only the stop's own deadlines,
/// raised past the guard, and its wakes bring a pass).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the pass counter and the raised grace exist only in debug builds"
)]
fn a_held_restart_makes_no_busy_passes() {
    let dir_passes = "passes.txt";
    let (dir, mut ed) = start(
        "--answer-shutdown-on go",
        &[
            &held_grace(),
            &format!("RUSE_DEBUG_PASS_FILE={dir_passes}"),
            "RUSE_DEBUG_DISK_IDLE_MS=600000",
        ],
    );
    ed.send(b":lsp restart\r");
    read(&dir, 1, "shutdown");
    typed_shows(&mut ed, "iTYPED", "TYPED", ":lsp restart");
    let file = dir.path(dir_passes);
    let mut fewest = u64::MAX;
    wait_until(HANG_GUARD, || {
        let before = passes(&file);
        std::thread::sleep(Duration::from_secs(1));
        fewest = fewest.min(passes(&file) - before);
        fewest <= 1
    });
    assert!(
        fewest <= 1,
        "{fewest} passes in the idlest second while held"
    );
    std::fs::write(dir.path("go"), b"").expect("go");
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the restart never ran"
    );
    ed.keys(&format!("{ESC}:qa!\r"));
    assert_eq!(ed.exit_status(), 0);
}

/// T13: `:lsp restart rust-analyzer` typed in a buffer of another kind (`notes.txt` focused) starts the
/// new server once the old one is gone, with no key typed after the old one answers and no `.rs` sync.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn a_restart_from_another_kinds_buffer_runs_with_no_key() {
    let (dir, mut ed) = start("--answer-shutdown-on go", &[&held_grace()]);
    dir.file("notes.txt", b"notes\n");
    ed.keys_then_wait_for(":e notes.txt\r", "notes");
    ed.send(b":lsp restart rust-analyzer\r");
    read(&dir, 1, "shutdown");
    typed_shows(&mut ed, "iTYPED", "TYPED", ":lsp restart rust-analyzer");
    std::fs::write(dir.path("go"), b"").expect("go");
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the restart waited for a key: {:?}",
        starts(&dir)
    );
    ed.keys(&format!("{ESC}:qa!\r"));
    assert_eq!(ed.exit_status(), 0);
}

/// T15: `:lsp restart`, then a second `.rs` file opened during the stop, then `:untrust`, then `:trust`,
/// all while the old server is held: with one `go` at the end, exactly one new server starts, after the
/// old one's exit, and the editor (whose debug build asserts that no two lanes of a kind are open) runs on.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the raised shutdown grace (RUSE_DEBUG_SHUTDOWN_GRACE_MS) exists only in debug builds"
)]
fn restart_open_untrust_and_trust_during_a_stop_start_one_server() {
    let (dir, mut ed) = start("--answer-shutdown-on go", &[&held_grace()]);
    dir.file("b.rs", b"fn b() {}\n");
    ed.send(b":lsp restart\r");
    read(&dir, 1, "shutdown");
    ed.keys_then_wait_for(":e b.rs\r", "fn b()");
    ed.keys_then_wait_for(":untrust\r", "untrusted");
    if ed.rows().iter().any(|r| r.contains("Press ENTER")) {
        ed.send(b"\r");
    }
    ed.keys_then_wait_for(":trust\r", "trusted");
    if ed.rows().iter().any(|r| r.contains("Press ENTER")) {
        ed.send(b"\r");
    }
    assert_eq!(starts(&dir).len(), 1, "{:?}", starts(&dir));
    std::fs::write(dir.path("go"), b"").expect("go");
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "no server started after the stop: {:?}",
        starts(&dir)
    );
    let a = pid(&dir, 1);
    let got = starts(&dir);
    assert_eq!(
        &got[..2],
        [format!("start {a}"), format!("exit {a}")],
        "{got:?}"
    );
    // One more key-driven pass: a second start would have come by now.
    ed.keys_then_wait_for(":set ts?\r", "tabstop=");
    let got = starts(&dir);
    assert_eq!(
        got.iter().filter(|l| l.starts_with("start ")).count(),
        2,
        "{got:?}"
    );
    assert!(ed.is_running(), "the editor runs on");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// T16: a server that closes its output and runs on, ignoring `SIGTERM`, ends as a silent crash. Its
/// restart is held until the reaper has ended it (after `SIGKILL`), then runs with no key typed: the
/// reaper's wake (or the stop's look deadline) brings the pass, though the server's own lanes are closed.
#[test]
fn a_silent_crash_restarts_once_its_leader_is_killed_with_no_key() {
    let dir = Scratch::new();
    dir.file("a.rs", b"fn main() {}\n");
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    // The first start answers `initialize` once it read it, closes its stdout and runs on, deaf to
    // SIGTERM, until the editor (or the test) is gone; the second is the scripted server.
    let shim = support::fake_lsp::file(
        &FakeServer::new()
            .run("echo \"start $$\" >> starts")
            .when("[ -e crashed ]", |s| {
                s.run(&format!(
                    "exec python3 '{}' --ready-file opened2 --method-log methods2",
                    server.display()
                ))
            })
            .run("touch crashed")
            .log_to("first.log")
            .after("initialize")
            .stop_reading()
            .reply(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#)
            .run("touch opened1")
            .run("exec >&-")
            .run("trap '' TERM")
            .hold(),
    );
    // No idle disk check: only the stop's own wake or look may bring the pass.
    let (dir, mut ed) = shim_start(dir, &shim, &["RUSE_DEBUG_DISK_IDLE_MS=600000"]);
    let first = pid(&dir, 1);
    ed.wait_for_after_within(0, "closed its output and did not exit", HANG_GUARD);
    // No key from here on.
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened2").exists()),
        "the restart waited for a key: {:?}",
        starts(&dir)
    );
    assert!(
        gone_now(first),
        "the new server started while the old one ran"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
