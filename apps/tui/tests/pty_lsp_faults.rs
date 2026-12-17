//! A language server that hangs or dies mid-session leaves the editor responsive (#1316, the v0.1.9 review's
//! `RA-RUSE-009`), through the real binary on a PTY. Each case types and saves while the server is faulty,
//! checks the file on disk, and quits. Quitting sends each server `shutdown`, then `exit` after its reply or
//! the grace, whether it answers or not (#2368, #1016).
//!
//! The faults are timed by the client's own messages (`tests/fixtures/lsp/scripted_server.py`), not by
//! sleeps. Every wait is a hang guard ([`HANG_GUARD`]): a frame that never comes fails, a slow one does not.
//! The tests write with [`Editor::send`] and synchronize on screen text, not on quiet output, as
//! `pty_lsp_completion.rs` does.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: `kill(pid, 0)` checks whether the editor's language server is gone"
)]
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use support::{wait_until, Editor, Scratch, HANG_GUARD};

const ESC: &str = "\u{1b}";

/// Start ruse on `a.rs` (holding `text`) in a trusted scratch workspace whose `rust-analyzer` is `shim`, a
/// shell script run in the scratch directory; `{server}` in it is replaced by the scripted server's path.
fn start(text: &[u8], shim: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", text);
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let shim = shim.replace("{server}", &server.display().to_string());
    let path = dir.file("bin/rust-analyzer", shim.as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let root = std::fs::canonicalize(dir.path("")).expect("canonical");
    let path_env = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path_env, &trust_env]);
    (dir, ed)
}

/// Type `keys`, then wait (a hang guard) until the output written after them shows `text`: the editor drew
/// a frame for them.
fn type_until(ed: &mut Editor, keys: &str, text: &str) {
    let mark = ed.mark();
    ed.send(keys.as_bytes());
    ed.wait_for_after_within(mark, text, HANG_GUARD);
}

/// Open `n` lines below the cursor, `step0` to `step{n-1}`, one at a time, each drawn before the next is
/// typed; the text they add below the cursor line.
fn type_steps(ed: &mut Editor, n: usize) -> String {
    let mut added = String::new();
    for i in 0..n {
        type_until(ed, &format!("ostep{i}"), &format!("step{i}"));
        type_until(ed, ESC, "NORMAL");
        added.push_str(&format!("step{i}\n"));
    }
    added
}

/// Write the buffer and wait for the report.
fn save(ed: &mut Editor) {
    type_until(ed, ":w\r", "written");
}

/// Type `:qa!` and wait for the exit (a hang guard), returning its status. A typed key can sit unread until
/// the next byte arrives (#2288, a lost tty wake with its own test); an Esc every 2 s wakes such a reader
/// and does nothing once `:qa!` has run, so only an editor blocked behind the server reaches the guard.
fn quit(ed: &mut Editor) -> Option<i32> {
    quit_by(ed, ":qa!\r")
}

/// [`quit`] with the command `cmd`.
fn quit_by(ed: &mut Editor, cmd: &str) -> Option<i32> {
    ed.send(cmd.as_bytes());
    let start = Instant::now();
    loop {
        if let Some(status) = ed.exit_within(Duration::from_secs(2)) {
            return Some(status);
        }
        if start.elapsed() >= HANG_GUARD {
            return None;
        }
        ed.send(ESC.as_bytes());
    }
}

/// The pid a shim wrote to `name` (`echo $$` before `exec`, so the server's own pid).
/// The shell's redirect creates the file before `echo` writes it, so it is read until it parses.
fn pid(dir: &Scratch, name: &str) -> libc::pid_t {
    let read = || {
        std::fs::read_to_string(dir.path(name))
            .ok()
            .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
    };
    assert!(
        wait_until(HANG_GUARD, || read().is_some()),
        "the server started"
    );
    read().expect("a pid")
}

/// Whether `pid` is gone within the guard: the editor ended it, or (a hung fixture server) it saw the
/// editor gone and exited, so a test leaves no server behind.
fn gone(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes whether the pid exists.
    wait_until(HANG_GUARD, || unsafe { libc::kill(pid, 0) != 0 })
}

/// A server that answers, then stops reading and writing mid-session with a request in flight: a hover is
/// never answered, and every edit sends the whole 256 KiB document (`--full-sync`) to a stdin nobody reads,
/// so the first edit's `didChange` alone fills the pipe (the writer replaces a queued full text in place,
/// so later edits do not pile up behind it). Keys still draw, `:w` writes, and `:qa!` exits and ends the
/// server. Hover has no request deadline (`LspKind::deadline`), so nothing reports the lost reply.
#[test]
fn a_server_that_hangs_mid_session_leaves_editing_saving_and_quit_responsive() {
    let filler = "// the quick brown fox jumps over the lazy dog\n".repeat(256 * 1024 / 47);
    let text = format!("fn main() {{}}\n{filler}");
    let (dir, mut ed) = start(
        text.as_bytes(),
        "#!/bin/sh\necho $$ > server.pid\nexec python3 '{server}' --full-sync --hang-after-hover\n",
    );
    let server = pid(&dir, "server.pid");
    // The server is live: it answers the first hover, then hangs.
    type_until(&mut ed, "K", "HOVERMARK");
    type_until(&mut ed, "ihung", "INSERT");
    type_until(&mut ed, ESC, "NORMAL");
    // A request the hung server never answers.
    ed.send(b"K");
    let added = type_steps(&mut ed, 12);
    save(&mut ed);
    let want = format!("hungfn main() {{}}\n{added}{filler}");
    let got = std::fs::read(dir.path("a.rs")).expect("a.rs");
    assert!(
        got == want.as_bytes(),
        "the file holds every edit ({} bytes, want {})",
        got.len(),
        want.len()
    );
    assert_eq!(
        quit(&mut ed),
        Some(0),
        ":qa! exits (no hang behind the server)"
    );
    // The editor kills and reaps its server before it exits, while a hung server needs up to 0.2 s to see
    // its parent gone: probed at once, it is already gone only if the editor ended it.
    // SAFETY: signal 0 sends nothing; it only asks whether the pid exists.
    assert!(
        unsafe { libc::kill(server, 0) } != 0,
        "the editor ended the server before it exited"
    );
    assert!(gone(server), "the hung server is gone with the editor");
}

/// A server that exits mid-request: the first start dies at a hover without answering it. The crash is
/// reported, editing and `:w` go on, and the restarted server (RFC-0046) answers the next hover.
#[test]
fn a_server_that_exits_mid_request_leaves_editing_and_saving_working() {
    let (dir, mut ed) = start(
        b"fn main() {}\n",
        "#!/bin/sh\nif [ -e crashed ]; then\n    echo $$ > second.pid\n    exec python3 '{server}'\nfi\n\
         touch crashed\nexec python3 '{server}' --exit-on-hover\n",
    );
    type_until(&mut ed, "K", "quit with exit code 3");
    let added = type_steps(&mut ed, 3);
    save(&mut ed);
    assert_eq!(
        std::fs::read_to_string(dir.path("a.rs")).expect("a.rs"),
        format!("fn main() {{}}\n{added}")
    );
    let second = pid(&dir, "second.pid");
    type_until(&mut ed, "ggK", "HOVERMARK");
    assert_eq!(quit(&mut ed), Some(0));
    assert!(
        gone(second),
        "the restarted server was ended with the editor"
    );
}

/// A server that hangs at `initialize`: it never answers and never reads its stdin. The editor holds the
/// document's notifications (bounded, `pending_changes_keep_one_entry_per_document`), a hover goes
/// unanswered, and editing, `:w` and `:qa!` work.
#[test]
fn a_server_that_hangs_at_initialize_leaves_editing_saving_and_quit_responsive() {
    let (dir, mut ed) = start(
        b"fn main() {}\n",
        "#!/bin/sh\necho $$ > server.pid\nexec python3 '{server}' --hang-at-initialize\n",
    );
    let server = pid(&dir, "server.pid");
    ed.send(b"K");
    let added = type_steps(&mut ed, 3);
    save(&mut ed);
    assert_eq!(
        std::fs::read_to_string(dir.path("a.rs")).expect("a.rs"),
        format!("fn main() {{}}\n{added}")
    );
    assert_eq!(quit(&mut ed), Some(0));
    // The editor kills and reaps its server before it exits, while a hung server needs up to 0.2 s to see
    // its parent gone: probed at once, it is already gone only if the editor ended it.
    // SAFETY: signal 0 sends nothing; it only asks whether the pid exists.
    assert!(
        unsafe { libc::kill(server, 0) } != 0,
        "the editor ended the server before it exited"
    );
    assert!(gone(server), "the server is gone with the editor");
}

/// The methods the scripted server logged to `methods` (`--method-log`), in the order it received them.
fn methods(dir: &Scratch) -> Vec<String> {
    std::fs::read_to_string(dir.path("methods"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// What a server's log guarantees whatever the load: `shutdown` arrived, and `exit`, if it was read before
/// the server was killed, came after it, last.
fn assert_shutdown_then_exit(got: &[String]) {
    let shutdown = got.iter().position(|m| m == "shutdown");
    assert!(shutdown.is_some(), "no shutdown: {got:?}");
    if let Some(exit) = got.iter().position(|m| m == "exit") {
        assert!(
            exit > shutdown.unwrap_or(0) && exit + 1 == got.len(),
            "{got:?}"
        );
    }
}

/// Start the scripted server with `args` and the method log, wait for its `didOpen`, quit with `:q`, and
/// return what it received.
fn quit_and_log(args: &str) -> Vec<String> {
    let shim = format!(
        "#!/bin/sh\nexec python3 '{{server}}' --ready-file opened --method-log methods {args}\n"
    );
    let (dir, mut ed) = start(b"fn main() {}\n", &shim);
    assert!(
        wait_until(HANG_GUARD, || dir.path("opened").exists()),
        "the server never got didOpen:\n{}",
        ed.rows().join("\n")
    );
    assert_eq!(quit_by(&mut ed, ":q\r"), Some(0));
    methods(&dir)
}

/// #2368, #1016: quitting sends the server `shutdown`, waits for its reply, then sends `exit`: the server
/// receives `shutdown`, and `exit` (if it read it before it was killed) after it, last. The editor writes
/// `exit` before any signal, and the server ignores `SIGTERM`, so `exit` is normally logged; the test does
/// not depend on it, as a loaded machine could delay the server's read past the `SIGKILL`.
#[test]
fn quit_sends_shutdown_then_exit() {
    let got = quit_and_log("");
    assert_shutdown_then_exit(&got);
}

/// #1016: a server that never answers `shutdown` still gets `exit` once the grace has run out, and the
/// editor exits.
#[test]
fn quit_sends_exit_to_a_server_that_never_answers_shutdown() {
    let got = quit_and_log("--ignore-shutdown");
    assert_shutdown_then_exit(&got);
}
