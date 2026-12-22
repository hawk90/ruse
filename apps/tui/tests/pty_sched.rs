//! The central scheduler's wake-up (RFC-0038 slice 1, D-079, #1870) through the real binary on an 80x24
//! PTY: a `:terminal`'s output is painted when it arrives, with no key and no polling tick, and an idle
//! `:terminal` costs the event loop no passes. `RUSE_SCHED=tick` (the one-release kill-switch) brings the
//! 33 ms tick back. The pass count comes from the debug build's `RUSE_DEBUG_PASS_FILE`. The child is
//! `/bin/sh` (the harness sets no SHELL). The same for a language server's reader (slice 2): diagnostics
//! paint when they arrive, an idle server costs no passes, and the kill-switch brings the 100 ms tick back.
//! And the worker pool (slice 3): an idle session has two threads, and a large open starts the one worker.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the test signals the terminal's shell (a child of the editor under test) to order its SIGWINCH count"
)]
#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};
use support::fake_lsp::FakeServer;
use support::{Editor, Scratch};

/// How many passes the editor's main loop has made, as it last wrote them to `file` (0 before the first).
/// The editor rewrites the file in place after each pass, so a read can land between its truncation and
/// its write; such a read is retried rather than taken as 0.
fn passes(file: &Path) -> u64 {
    let mut n = None;
    support::wait_until(support::HANG_GUARD, || {
        match std::fs::read_to_string(file) {
            Ok(s) => {
                n = s.trim().parse().ok();
                n.is_some()
            }
            Err(_) => {
                n = Some(0);
                true
            }
        }
    });
    n.unwrap_or_else(|| panic!("no pass count in {}", file.display()))
}

/// The fewest passes the editor made in one second, once it has made its first: seconds are measured one
/// after another until one has at most 1 pass, or until [`support::HANG_GUARD`]. On a loaded machine the
/// passes that finish starting (a server's handshake, a shell's prompt, the frames they draw) can outlast
/// any quiet window and land in a measured second (#2285); a "held still for 500 ms" wait was only a guess
/// that startup had ended, so a later second is measured instead (#2297). A session that never goes idle
/// passes every second, so none comes in under the bound and the caller's assert fails. A second that load
/// stretches only lets more idle timers in, so it never hides a busy loop.
fn fewest_passes_in_a_second(file: &Path) -> u64 {
    let started = support::wait_until(support::HANG_GUARD, || passes(file) > 0);
    assert!(started, "the editor made no pass");
    let mut fewest = u64::MAX;
    support::wait_until(support::HANG_GUARD, || {
        let before = passes(file);
        std::thread::sleep(Duration::from_secs(1));
        fewest = fewest.min(passes(file) - before);
        fewest <= 1
    });
    fewest
}

/// Start ruse in `dir` with `env`, counting its passes in `passes.txt`, and open a `:terminal` whose shell
/// shows its prompt.
fn terminal(dir: &Scratch, env: &[&str]) -> (Editor, std::path::PathBuf) {
    let file = dir.path("passes.txt");
    let pass_env = format!("RUSE_DEBUG_PASS_FILE={}", file.display());
    let env: Vec<&str> = env.iter().copied().chain([pass_env.as_str()]).collect();
    let mut ed = Editor::start_env(dir, &[], &env);
    ed.keys_then_wait_for(":terminal\r", "$");
    (ed, file)
}

/// Moves the idle disk check (debug builds only, #2289) past [`support::HANG_GUARD`], so in a test that
/// waits for a paint without a key only the wake can paint. A release build ignores the variable and runs
/// the disk check 4 s (`persist::journal::IDLE`) after the last key, which would paint too; a wall-clock
/// race against that timer is no proof (#2297), so the tests that need this are debug-only.
const NO_IDLE_CHECK: &str = "RUSE_DEBUG_DISK_IDLE_MS=600000";

/// Output that arrives after the last key is painted without another key: the PTY reader wakes the loop
/// (on Unix there is no tick left to pick it up). With [`NO_IDLE_CHECK`] no idle timer can paint it, so
/// the bound is only a hang guard. The output waits for a file the test creates once the shell has shown
/// it read the line, so "after the last key" is an order, not a 1 s sleep (#2297).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn terminal_output_paints_without_a_key() {
    for env in [&[][..], &["RUSE_SCHED=tick"][..]] {
        let dir = Scratch::new();
        let env: Vec<&str> = env.iter().copied().chain([NO_IDLE_CHECK]).collect();
        let (mut ed, _) = terminal(&dir, &env);
        // The typed line echoes `s$((1+2))t` and `ruse_$((6*7))`; only the shell's output reads `s3t` (the
        // line was read) and `ruse_42` (after `go`).
        ed.keys("echo s$((1+2))t; until [ -e go ]; do sleep 0.05; done; echo ruse_$((6*7))\r");
        ed.wait_for_after_within(0, "s3t", support::HANG_GUARD);
        let mark = ed.mark();
        dir.file("go", b"");
        ed.wait_for_after_within(mark, "ruse_42", support::HANG_GUARD);
        ed.keys("\u{1c}\u{e}:qa!\r");
        assert_eq!(ed.exit_status(), 0, "{env:?}");
    }
}

/// An idle `:terminal` makes the loop pass at most once a second (an idle timer, the disk check every
/// `persist::journal::IDLE`, may fall in the window), where the kill-switch's tick makes about 30.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the pass counter (RUSE_DEBUG_PASS_FILE) exists only in debug builds"
)]
fn an_idle_terminal_makes_no_passes() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal(&dir, &[]);
    let idle = fewest_passes_in_a_second(&file);
    assert!(idle <= 1, "{idle} passes in the idlest second");
    ed.keys("\u{1c}\u{e}:qa!\r");
    assert_eq!(ed.exit_status(), 0);

    // The kill-switch's tick passes with no input. With the idle check moved away nothing else passes, so
    // reaching 10 shows the tick; how many land in a wall-clock second is load, not the contract (#2297).
    let dir = Scratch::new();
    let (mut ed, file) = terminal(&dir, &["RUSE_SCHED=tick", NO_IDLE_CHECK]);
    let before = passes(&file);
    let ticked = support::wait_until(support::HANG_GUARD, || passes(&file) - before >= 10);
    assert!(
        ticked,
        "the kill-switch ticked only {} times",
        passes(&file) - before
    );
    ed.keys("\u{1c}\u{e}:qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// A shell script that counts the `SIGWINCH`s it gets, writes its pid to `pid.txt`, says `ready`, and stays
/// idle while the editor that started it lives (#2311). Each `SIGUSR1` writes `<how many USR1s> <how many
/// WINCHes>` to `sync.txt` (see [`winches`]).
const WINCH_COUNTER: &str = r#"n=0
u=0
trap 'n=$((n+1))' WINCH
trap 'u=$((u+1)); echo "$u $n" > sync.txt' USR1
echo $$ > pid.txt
echo ready
while kill -0 $PPID 2>/dev/null; do sleep 0.1; done
"#;

/// How many `SIGWINCH`s the [`WINCH_COUNTER`] shell `pid` in `dir` has taken, counting every one sent
/// before this call: an ordering event, not a quiet second (#2297). A `SIGWINCH` still pending when the
/// first `SIGUSR1` arrives can have its trap run after that one's, so a second `SIGUSR1` is sent once the
/// first is answered; its answer comes from a later trap point, after every such `SIGWINCH`.
fn winches(dir: &Scratch, pid: libc::pid_t, sent: &mut u64) -> u64 {
    let mut n = 0;
    for _ in 0..2 {
        *sent += 1;
        // SAFETY: `pid` is the terminal's shell, alive until the editor quits.
        unsafe {
            libc::kill(pid, libc::SIGUSR1);
        }
        let want = *sent;
        let answered = support::wait_until(support::HANG_GUARD, || {
            let line = std::fs::read_to_string(dir.path("sync.txt")).unwrap_or_default();
            let mut it = line.split_whitespace().map(|w| w.parse::<u64>().ok());
            match (it.next().flatten(), it.next().flatten()) {
                (Some(u), Some(got)) if u == want => {
                    n = got;
                    true
                }
                _ => false,
            }
        });
        assert!(answered, "the shell answered no SIGUSR1 #{want}");
    }
    n
}

/// #2469: an idle Terminal-Normal terminal shown in two windows of different sizes makes the loop pass at
/// most once a second, and its child gets no `SIGWINCH` while nothing changes. The terminal used to be
/// resized to each window in turn on every pass, so its size changed twice a pass, the child got a
/// `SIGWINCH` each time, and the change asked for another pass (about 1300 a second). It now takes one
/// size, the largest of its windows, as nvim's does.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the pass counter (RUSE_DEBUG_PASS_FILE) exists only in debug builds"
)]
fn an_idle_terminal_in_two_windows_makes_no_passes() {
    let dir = Scratch::new();
    dir.file("winch.sh", WINCH_COUNTER.as_bytes());
    let file = dir.path("passes.txt");
    let pass_env = format!("RUSE_DEBUG_PASS_FILE={}", file.display());
    let mut ed = Editor::start_env(&dir, &[], &[&pass_env]);
    ed.keys_then_wait_for(":terminal sh winch.sh\r", "ready");
    // CTRL-\ CTRL-N, then a second window on it, of another height.
    ed.keys("\u{1c}\u{e}");
    ed.keys(":split\r");
    let idle = fewest_passes_in_a_second(&file);
    assert!(idle <= 1, "{idle} passes in the idlest second");
    let pid: libc::pid_t = std::fs::read_to_string(dir.path("pid.txt"))
        .expect("pid.txt")
        .trim()
        .parse()
        .expect("a pid");
    let mut sent = 0;
    let before = winches(&dir, pid, &mut sent);
    assert_ne!(before, 0, "the split's resize never reached the child");
    // The idle window is measured by the pass counter, and every SIGWINCH sent in it is counted by the
    // ordered read after it.
    let idle = fewest_passes_in_a_second(&file);
    assert!(idle <= 1, "{idle} passes in the idlest second");
    assert_eq!(
        winches(&dir, pid, &mut sent),
        before,
        "the child got a SIGWINCH while idle"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// #2220: keys typed beside a flooding `:terminal` are read and painted one after another. A wake used to
/// signal whenever a pump sent while none was pending, so under a flood that drains dry every pass a
/// `SIGWINCH` was pending each time the loop polled; crossterm reports such a poll as a resize without
/// reading the tty, and its edge-triggered tty registration does not report the key again until more input
/// arrives, so the next key never painted. A wake now signals only a loop that waits.
#[test]
fn keys_paint_while_a_terminal_floods() {
    /// A key paints in milliseconds; a starved one never does, so the bound is a hang guard.
    const KEY_LIMIT: Duration = support::HANG_GUARD;
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    // The flood starts once the layout is built, so the setup keys settle on a quiet screen.
    ed.keys(":terminal sh -c 'sleep 2; exec yes'\r");
    ed.keys("\u{1c}\u{e}");
    ed.keys(":split\r:enew\r");
    ed.keys_then_wait_for("i@@", "@@");
    let flooding = support::wait_until(support::HANG_GUARD, || {
        ed.rows().iter().filter(|r| r.trim() == "y").count() >= 3
    });
    assert!(flooding, "no flood:\n{}", ed.rows().join("\n"));
    let mut want = String::from("@@");
    for i in 0..30 {
        want.push('k');
        let typed = Instant::now();
        ed.send(b"k");
        let painted =
            support::wait_until(KEY_LIMIT, || ed.rows().iter().any(|r| r.contains(&want)));
        assert!(
            painted,
            "key {i} not painted after {:?}:\n{}",
            typed.elapsed(),
            ed.rows().join("\n")
        );
    }
    // Leave Insert before `:`, seen on the screen rather than slept out: `ESC :` read together would not
    // be `<Esc>` then `:` (#2297). The flood never goes quiet, so `keys` cannot settle here.
    assert!(
        ed.rows().iter().any(|r| r.contains("INSERT")),
        "Insert is shown:\n{}",
        ed.rows().join("\n")
    );
    ed.send(b"\x1b");
    let normal = support::wait_until(support::HANG_GUARD, || {
        !ed.rows().iter().any(|r| r.contains("INSERT"))
    });
    assert!(normal, "Insert never ended:\n{}", ed.rows().join("\n"));
    ed.send(b":qa!\r");
    assert_eq!(ed.exit_within(support::HANG_GUARD), Some(0));
}

/// A fake `rust-analyzer` (RFC-0038 slice 2) for the scratch whose canonical path is `root`: copies its
/// stdin to `stdin.log`, answers `initialize` (the client's first request, id 1) once it read it, then once
/// the file `go` exists publishes one error for `root/main.rs`, and stays idle. Its waits end with the
/// editor or the test (`FakeServer`): on pipes no hangup reaches it, so a killed run (or a removed scratch,
/// where `go` never comes) left it looping for days (#2311, #2599).
fn fake_server(root: &Path) -> String {
    let uri = format!("file://{}/main.rs", root.display());
    let publish = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","diagnostics":[{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":2}}}},"severity":1,"message":"boom"}}]}}}}"#
    );
    support::fake_lsp::file(
        &FakeServer::logging("stdin.log")
            .after("initialize")
            .reply(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#)
            .after_file("go")
            .notify(&publish)
            .idle(),
    )
}

/// Start ruse on `main.rs` in a trusted scratch workspace whose `rust-analyzer` is [`fake_server`], with
/// `env`, counting its passes in `passes.txt`; returned once the handshake is done (the server has the
/// `didOpen`, which the client sends only after it read the `initialize` reply).
fn with_server(dir: &Scratch, env: &[&str]) -> (Editor, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let root = std::fs::canonicalize(dir.path("")).expect("scratch root");
    let server = dir.file("bin/rust-analyzer", fake_server(&root).as_bytes());
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    dir.file("main.rs", b"fn main() {}\n");
    let file = dir.path("passes.txt");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let pass_env = format!("RUSE_DEBUG_PASS_FILE={}", file.display());
    let env: Vec<&str> = env
        .iter()
        .copied()
        .chain([path.as_str(), trusted.as_str(), pass_env.as_str()])
        .collect();
    let mut ed = Editor::start_env(dir, &[Path::new("main.rs")], &env);
    let log = dir.path("stdin.log");
    let opened = support::wait_until(support::HANG_GUARD, || {
        std::fs::read(&log).is_ok_and(|b| support::contains(&b, b"textDocument/didOpen"))
    });
    assert!(
        opened,
        "the server got no didOpen:\n{}",
        ed.rows().join("\n")
    );
    ed.settle();
    (ed, file)
}

/// A language server's diagnostics are painted when they arrive, with no key: its reader wakes the loop
/// (RFC-0038 slice 2). With the kill-switch the 100 ms LSP tick paints them too. With [`NO_IDLE_CHECK`] no
/// idle timer can paint them, so the bound is only a hang guard.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the idle-check override (RUSE_DEBUG_DISK_IDLE_MS) exists only in debug builds"
)]
fn diagnostics_paint_without_a_key() {
    for env in [&[][..], &["RUSE_SCHED=tick"][..]] {
        let dir = Scratch::new();
        let env: Vec<&str> = env.iter().copied().chain([NO_IDLE_CHECK]).collect();
        let (mut ed, _) = with_server(&dir, &env);
        let mark = ed.mark();
        dir.file("go", b"");
        ed.wait_for_after_within(mark, "[E:1 W:0]", support::HANG_GUARD);
        ed.keys(":qa!\r");
        assert_eq!(ed.exit_status(), 0, "{env:?}");
    }
}

/// An idle language server makes the loop pass at most once a second (an idle timer may fall in the
/// window), where the kill-switch's 100 ms LSP tick makes about 10 (RFC-0038 slice 2: `LSP_TICK_MS` is gone
/// on Unix).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the pass counter (RUSE_DEBUG_PASS_FILE) exists only in debug builds"
)]
fn an_idle_language_server_makes_no_passes() {
    let dir = Scratch::new();
    let (mut ed, file) = with_server(&dir, &[]);
    let idle = fewest_passes_in_a_second(&file);
    assert!(idle <= 1, "{idle} passes in the idlest second");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);

    // As in `an_idle_terminal_makes_no_passes`: with the idle check moved away only the tick passes, and
    // reaching 5 shows it; a count per wall-clock second would measure the load (#2297).
    let dir = Scratch::new();
    let (mut ed, file) = with_server(&dir, &["RUSE_SCHED=tick", NO_IDLE_CHECK]);
    let before = passes(&file);
    let ticked = support::wait_until(support::HANG_GUARD, || passes(&file) - before >= 5);
    assert!(
        ticked,
        "the kill-switch ticked only {} times",
        passes(&file) - before
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// How many threads process `pid` runs (Linux: `/proc/<pid>/task`; macOS: `proc_pidinfo`).
#[cfg(target_os = "linux")]
fn threads(pid: libc::pid_t) -> Option<usize> {
    Some(std::fs::read_dir(format!("/proc/{pid}/task")).ok()?.count())
}

/// How many threads process `pid` runs (Linux: `/proc/<pid>/task`; macOS: `proc_pidinfo`).
#[cfg(target_os = "macos")]
fn threads(pid: libc::pid_t) -> Option<usize> {
    // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes for the PROC_PIDTASKINFO flavor.
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    (n == size)
        .then(|| usize::try_from(info.pti_threadnum).ok())
        .flatten()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn threads(_: libc::pid_t) -> Option<usize> {
    None
}

/// RFC-0038 slice 3 (B6): an idle session runs two threads (the main loop and the signal watchdog); the
/// worker pool's one thread starts with the first job, a large file's journal base hash (which had a
/// thread of its own per open), and stays for the next. A risky operation's journal sync (`:!`) waits
/// for that hash, so the journal names the disk text by its hash and replays the change on it.
#[test]
fn an_idle_session_has_two_threads_and_a_large_open_starts_the_worker() {
    let dir = Scratch::new();
    let small = dir.file("a.txt", b"a\n");
    let mut big = vec![b'b'; ruse_tui::persist::rj01::LARGE_FILE + 1];
    *big.last_mut().unwrap() = b'\n';
    let big_path = dir.file("big.txt", &big);
    let mut ed = Editor::start(&dir, &[&small]);
    if threads(ed.pid()).is_none() {
        return; // no thread count on this platform
    }
    // Waited for, not read after a quiet period: a thread of the startup can still be ending (#2297).
    let idle = support::wait_until(support::HANG_GUARD, || threads(ed.pid()) == Some(2));
    assert!(idle, "an idle session: {:?}", threads(ed.pid()));
    ed.keys(":e big.txt\r");
    let started = support::wait_until(support::HANG_GUARD, || threads(ed.pid()) == Some(3));
    assert!(started, "the worker started: {:?}", threads(ed.pid()));
    ed.keys("x");
    // The contract, checked by the command itself: the journal is synced before a `:!` runs, so the
    // command finds it non-empty (the atomic save renames a written file over the empty one created first,
    // so non-empty is complete). Waiting for the command's output, not its echo, waits for it to finish
    // (#2285); `SYN''CED` echoes as typed and prints `SYNCED`.
    let journal = dir.journals().path_for(&big_path);
    ed.keys(&format!(
        ":!test -s '{}' && echo SYN''CED\r",
        journal.display()
    ));
    // The sync first waits for the 32 MiB file's base hash on the worker: on a loaded debug build that
    // can outlast `wait_for`'s 10 s, so the bound here is the hang guard.
    let synced = support::wait_until(support::HANG_GUARD, || {
        ed.rows().iter().any(|r| r.trim() == "SYNCED")
    });
    assert!(synced, "no SYNCED:\n{}", ed.rows().join("\n"));
    let want = &big[1..];
    let replayed = dir.journals().replay(Some(&big_path));
    // Lengths, not the 32 MiB texts, in the message.
    assert!(
        replayed.as_deref() == Some(want),
        "the change on the disk text: replays to {:?} bytes, want {}",
        replayed.map(|t| t.len()),
        want.len()
    );
    // The `:!`'s output reader (`shell::run`'s unnamed reader thread) can still be ending after its output
    // shows (#2285): seen by name (proc_pidinfo) as a 4th, unnamed thread while the `:!` runs, gone soon
    // after; the only permanent helper, `reaper`, never appeared. Wait for it to end, then check the
    // count holds at 3 across the next open: the worker stays, and a per-hash thread would have ended too,
    // leaving 2.
    let ended = support::wait_until(support::HANG_GUARD, || threads(ed.pid()) == Some(3));
    assert!(ended, "the :! reader ended: {:?}", threads(ed.pid()));
    ed.keys(":e a.txt\r");
    ed.sync(); // the open has run
    assert_eq!(
        threads(ed.pid()),
        Some(3),
        "the worker stays, no thread per hash"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// How many frames `bytes` holds: each frame that writes cells hides the cursor first (`flush_diff`).
fn frames(bytes: &str) -> usize {
    bytes.matches("\u{1b}[?25l").count()
}

/// #2184 (RFC-0038 Q8): typed keys already waiting are handled before a paint, in order. A burst of 200
/// keys written at once paints a few frames, not one per key; the debug build's
/// `RUSE_DEBUG_TYPEAHEAD_PAINT_MS` lifts the hold past the test, so the count does not depend on how long
/// a key takes on a loaded machine. A burst that raises a hit-enter prompt (`:ls`) still has that prompt
/// answer its next key: the `<CR>` only dismisses it (else it would move the cursor to `one`), so the `x`
/// after it deletes on the burst's own line.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "RUSE_DEBUG_TYPEAHEAD_PAINT_MS exists only in debug builds"
)]
fn a_burst_of_typed_keys_paints_few_frames_in_order() {
    let dir = Scratch::new();
    let file = dir.file("t.txt", b"one\ntwo\n");
    let mut ed = Editor::start_env(&dir, &[&file], &["RUSE_DEBUG_TYPEAHEAD_PAINT_MS=600000"]);
    ed.wait_for("one");
    ed.keys_then_wait_for("O", "INSERT");
    let burst: String = (0..200u8).map(|i| char::from(b'a' + i % 26)).collect();
    let mark = ed.mark();
    ed.send(burst.as_bytes());
    // The last 20 keys land on the burst's third row (80 columns).
    let out = ed.wait_for_after(mark, &burst[180..]);
    let painted = frames(out.get(mark..).unwrap_or_default());
    // With the hold lifted, one frame: the last key's. The PTY may hand the burst over in more than one
    // read, and a read that lands while the loop waits for its next key ends a drain, so allow two more.
    assert!(
        (1..=3).contains(&painted),
        "{painted} frames for 200 keys waiting"
    );
    ed.keys("\u{1b}");
    ed.send(b":ls\r\rx:w\r");
    let want = format!("{}\none\ntwo\n", &burst[..199]);
    assert_eq!(
        String::from_utf8_lossy(&support::wait_for_file(&file, want.as_bytes())),
        want,
        "the keys ran in order, and the hit-enter prompt took the <CR>"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// Start ruse on `file` with the typeahead hold lifted past the test (`RUSE_DEBUG_TYPEAHEAD_PAINT_MS`), so
/// every key of a burst written at once is drained before a paint unless something else forces one.
fn held(dir: &Scratch, file: &Path) -> Editor {
    Editor::start_env(dir, &[file], &["RUSE_DEBUG_TYPEAHEAD_PAINT_MS=600000"])
}

/// #2184: the `-- More --` prompt takes every key of a burst written at once while it stays up. A paging
/// key (`<Space>`) keeps it up and changes no message, so only the prompt the painted frame laid out stops
/// the hold: else the second `<Space>` would move the cursor and the `q` start a recording.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "RUSE_DEBUG_TYPEAHEAD_PAINT_MS exists only in debug builds"
)]
fn a_more_prompt_takes_each_key_of_a_burst() {
    let dir = Scratch::new();
    let numbers: String = (1..=100).map(|n| format!("{n}\n")).collect();
    let file = dir.file("n.txt", numbers.as_bytes());
    let mut ed = held(&dir, &file);
    ed.wait_for("n.txt");
    // A listing taller than the screen starts at its top, at `-- More --`; it leaves the cursor on line 100.
    ed.keys_then_wait_for(":%p\r", "-- More --");
    let mark = ed.mark();
    ed.send(b"  q");
    ed.wait_for_after(mark, "100");
    ed.keys("ix\u{1b}");
    ed.keys(":w\r");
    let want = numbers.replace("\n100\n", "\nx100\n");
    assert_eq!(
        String::from_utf8_lossy(&support::wait_for_file(&file, want.as_bytes())),
        want,
        "the prompt took `<Space><Space>q`: the cursor stayed and no recording started"
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// #2184: a held pass reparses the focused buffer's syntax tree, as the paint does, so the tree-aware
/// indent of a line typed in the same burst as the block that opens it sees that block.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "RUSE_DEBUG_TYPEAHEAD_PAINT_MS exists only in debug builds"
)]
fn a_burst_indents_by_the_tree_it_typed() {
    let dir = Scratch::new();
    let file = dir.file("t.rs", b"");
    let mut ed = held(&dir, &file);
    ed.keys_then_wait_for("i", "INSERT");
    let mark = ed.mark();
    ed.send(b"fn f() {\rx");
    ed.wait_for_after(mark, "x");
    ed.keys("\u{1b}");
    ed.keys(":w\r");
    let want = b"fn f() {\n    x\n";
    assert_eq!(
        String::from_utf8_lossy(&support::wait_for_file(&file, want)),
        String::from_utf8_lossy(want),
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// A key that arrives right behind a `SIGWINCH` is read without another key (#2288). The scheduler's wake
/// is a self-sent `SIGWINCH` (RFC-0038 § Waking), and crossterm 0.29 returns `Resize` for a poll that
/// reports the signal first without reading the tty, whose edge-triggered registration (mio: `EV_CLEAR`,
/// `EPOLLET`) does not report it again until more input arrives. The first signal makes the loop do a
/// pass; the second and the key land during it, in that order, so the next poll sees both, signal first.
#[test]
fn a_key_right_behind_a_sigwinch_is_read() {
    let dir = Scratch::new();
    let file = dir.file("a.txt", b"\n");
    let mut ed = Editor::start(&dir, &[&file]);
    ed.keys_then_wait_for("i", "INSERT");
    let shown = |ed: &Editor, typed: &str| ed.rows().iter().any(|row| row.contains(typed));
    // Three lines of 50 keys, each shorter than the 80-column screen.
    for line in 0..3 {
        let mut typed = String::new();
        for c in "abcdefghijklmnopqrstuvwxyz".chars().cycle().take(50) {
            ed.signal(libc::SIGWINCH);
            ed.signal(libc::SIGWINCH);
            ed.send(c.to_string().as_bytes());
            typed.push(c);
            // A hang guard, not a latency bound (#2297): a key stuck behind a SIGWINCH waits for
            // ever, so only a stuck key reaches it; load cannot.
            if !support::wait_until(support::HANG_GUARD, || shown(&ed, &typed)) {
                // Stuck, not slow: one more byte brings it out at once.
                ed.send(b"!");
                let later = support::wait_until(support::HANG_GUARD, || shown(&ed, &typed));
                panic!(
                    "line {line}, key {}: `{c}` was not read behind a SIGWINCH within the hang guard; \
                     one more byte read it: {later}",
                    typed.len()
                );
            }
        }
        ed.send(b"\r");
    }
    ed.send(b"\x1b");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// INV-WAKE (#2288, RFC-0049 slice 3): a key that is ready in the same wait as a scheduler wake is read
/// without another byte. The debug build's collision hook (`RUSE_DEBUG_COLLIDE_DIR`) makes the collision
/// instead of waiting for load to: at the loop's next blocking wait it wakes itself as a pump does (the
/// self-sent `SIGWINCH`), says so with `woke`, and enters the wait only once the key is queued, so the
/// event source finds the wake and then the key ready in one poll. crossterm's edge-triggered mio source
/// returned the resize and dropped the tty's readiness, so the key sat unread until the next byte: stuck,
/// not slow, which the extra byte shows.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the collision hook (RUSE_DEBUG_COLLIDE_DIR) exists only in debug builds"
)]
fn a_key_ready_with_a_wake_in_one_wait_is_read() {
    let dir = Scratch::new();
    let file = dir.file("a.txt", b"\n");
    let hook = format!("RUSE_DEBUG_COLLIDE_DIR={}", dir.path("").display());
    let mut ed = Editor::start_env(&dir, &[&file], &[&hook]);
    // The hook is armed one key ahead: `arm` exists before the key that ends the current pass is sent, so
    // it fires at the blocking wait right after that pass, not at a later one some timer happens to end.
    let woke = dir.path("woke");
    dir.file("arm", b"");
    ed.keys_then_wait_for("i", "INSERT");
    let shown = |ed: &Editor, typed: &str| ed.rows().iter().any(|row| row.contains(typed));
    let keys: Vec<char> = "abcdefghijklmnopqrst".chars().collect();
    let mut typed = String::new();
    for (k, &c) in keys.iter().enumerate() {
        assert!(
            support::wait_until(support::HANG_GUARD, || woke.exists()),
            "the loop never reached a blocking wait with the hook armed"
        );
        std::fs::remove_file(&woke).expect("remove woke");
        if k + 1 < keys.len() {
            dir.file("arm", b"");
        }
        ed.send(c.to_string().as_bytes());
        typed.push(c);
        if !support::wait_until(support::HANG_GUARD, || shown(&ed, &typed)) {
            ed.send(b"!");
            let later = support::wait_until(support::HANG_GUARD, || shown(&ed, &typed));
            panic!(
                "key {}: `{c}` was not read after a wake in the same wait; one more byte read it: {later}",
                typed.len()
            );
        }
    }
    ed.send(b"\x1b");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}
