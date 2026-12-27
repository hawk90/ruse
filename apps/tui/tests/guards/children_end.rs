//! Every child a test starts ends when its test process ends, however it ends (#2552, #2599), and the
//! scratch dir a killed run left is swept by the next (#2553). The check runs a copy of this binary as a
//! test that starts one child of each kind the test suites start, SIGKILLs the copy, and asserts that every
//! child is gone within the hang guard (an event: each ends at its own next look, not after a quiet time)
//! and that the copy's dir is swept.
//!
//! The kinds, each by the one mechanism of `tests/support/hygiene/mod.rs`:
//!
//! - a script on pipes that waits with `UNTIL_ORPHANED` (it watches its parent);
//! - a script behind a lingering intermediate (a shell that `wait`s for it): it watches the test named by
//!   `RUSE_TEST_PID` as well as its parent;
//! - fake language servers built by `FakeServer`: one that reads to its EOF, one that holds, and one
//!   that polls for a file that never comes behind a lingering intermediate (only `ALIVE`'s test pid ends
//!   it);
//! - the Python scripted server (`watch_test`), if `python3` runs;
//! - a copy of the test binary started `spawn_tethered` (a Rust process watches no parent of its own);
//! - an editor on a PTY with a fake `rust-analyzer` that holds (#2599's orphan), which must be given the
//!   test's pid (`RUSE_TEST_PID`).
//!
//! Also here: the pieces' own checks (the sweep's rules, the builder under `dash`).

#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: this test starts and signals its own children to check that they end"
)]

use crate::support;

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use support::fake_lsp::FakeServer;
use support::hygiene::{self, TestDir, TEST_PID_ENV, UNTIL_ORPHANED};
use support::{gone_now, gone_within, wait_until, Editor, Scratch, HANG_GUARD};

/// Names the file the probe copy writes its children's pids to; unset, the probe does nothing.
const PROBE_ENV: &str = "RUSE_CHILDREN_PROBE";

/// Names the file the tethered inner copy writes its pid to; unset, the inner probe does nothing.
const INNER_ENV: &str = "RUSE_CHILDREN_INNER";

/// The pid in `path` once a process wrote it there.
fn read_pid(path: &Path) -> libc::pid_t {
    let mut pid = None;
    let written = wait_until(HANG_GUARD, || {
        pid = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        pid.is_some()
    });
    assert!(written, "no pid in {}", path.display());
    pid.unwrap()
}

/// A copy of this binary running the one test `name`, with `env`, its output written to `log`; spawn it
/// with `hygiene::spawn_tethered` and wait for it with [`until_up`].
fn copy(name: &str, env: (&str, &Path), log: &Path) -> Command {
    let log = std::fs::File::create(log).expect("the copy's log");
    let mut cmd = support::proc_probe::test_copy(module_path!(), &[name]);
    cmd.env(env.0, env.1)
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("the copy's log"))
        .stderr(log);
    cmd
}

/// Wait until `up` holds for a [`copy`] that never ends by itself. A copy that ends first ran no test
/// (a name no test has) or failed: that fails here at once, with its `log`, not after the hang guard.
fn until_up(copy: &mut Child, log: &Path, mut up: impl FnMut() -> bool) -> bool {
    let mut ended = None;
    let held = wait_until(HANG_GUARD, || {
        ended = copy.try_wait().expect("poll the copy");
        up() || ended.is_some()
    });
    if let (Some(status), false) = (ended, up()) {
        let out = Output {
            status,
            stdout: std::fs::read(log).unwrap_or_default(),
            stderr: Vec::new(),
        };
        support::proc_probe::assert_copy_ran(&out, 1, "the copy ended before it was up");
        panic!("the copy ran its test and ended ({status}) before it was up");
    }
    held
}

/// Wait here until this process is killed: the probe's end. A child that is to outlive it must not
/// depend on any work this process does.
fn park() -> ! {
    loop {
        std::thread::park();
    }
}

/// The probe: run only as the copy [`every_child_ends_when_its_test_is_killed`] starts. Starts one child
/// of each kind, writes `kind pid` lines (and the scratch dir) to the file [`PROBE_ENV`] names once all
/// are up, and waits to be killed. Its children are deliberately never waited for or killed.
#[test]
fn probe_children() {
    let Some(out) = std::env::var_os(PROBE_ENV).map(PathBuf::from) else {
        return;
    };
    let dir = Scratch::new();
    let mut lines = vec![format!("dir {}", dir.0.display())];
    let me = std::process::id().to_string();

    // A script on pipes, parent-watching.
    let direct = Command::new("sh")
        .args(["-c", UNTIL_ORPHANED])
        .stdin(Stdio::null())
        .spawn()
        .expect("sh");
    lines.push(format!("direct {}", direct.id()));

    // A script behind an intermediate that lingers as long as it does: only the test pid ends it.
    let inner = dir.path("inner.pid");
    let outer = Command::new("sh")
        .args(["-c", "sh -c \"$1\" inner \"$2\" & wait", "outer"])
        .arg(format!("echo $$ > \"$1\"; {UNTIL_ORPHANED}"))
        .arg(&inner)
        .env(TEST_PID_ENV, &me)
        .stdin(Stdio::null())
        .spawn()
        .expect("sh");
    lines.push(format!("outer {}", outer.id()));
    lines.push(format!("inner {}", read_pid(&inner)));

    // A fake server that polls for a file that never comes, behind a lingering intermediate: only the
    // test pid in `ALIVE` ends it.
    let poll_pid = dir.path("poll.pid");
    let poll_outer = Command::new("sh")
        .args(["-c", "sh -c \"$1\" inner & wait", "outer"])
        .arg(
            FakeServer::new()
                .run(&format!("echo $$ > '{}'", poll_pid.display()))
                .after_file(dir.path("never").display())
                .hold(),
        )
        .env(TEST_PID_ENV, &me)
        .stdin(Stdio::null())
        .spawn()
        .expect("sh");
    lines.push(format!("poll-outer {}", poll_outer.id()));
    lines.push(format!("fake-poll {}", read_pid(&poll_pid)));

    // Fake language servers: one reads to its EOF (the copy holds its stdin), one holds past it.
    let reads = Command::new("sh")
        .args([
            "-c",
            &FakeServer::logging(dir.path("in.log").display()).idle(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh");
    lines.push(format!("fake-idle {}", reads.id()));
    let holds = Command::new("sh")
        .args(["-c", &FakeServer::new().stop_reading().hold()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh");
    lines.push(format!("fake-hold {}", holds.id()));

    // The Python scripted server, deaf to its stdin (`--hang-at-initialize`): only `watch_test` ends it.
    let scripted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    if let Ok(py) = Command::new("python3")
        .arg(&scripted)
        .arg("--hang-at-initialize")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        lines.push(format!("python {}", py.id()));
        std::mem::forget(py);
        // The same behind a lingering intermediate (a shell that waits for it, its stdin held): its
        // parent lives on, so only the test pid (`RUSE_TEST_PID`, #2599's claim for the shims) ends it.
        let py_pid = dir.path("python.pid");
        let py_outer = Command::new("sh")
            .args([
                "-c",
                "exec 4<&0; python3 \"$1\" --hang-at-initialize <&4 & echo $! > \"$2\"; wait",
                "outer",
            ])
            .arg(&scripted)
            .arg(&py_pid)
            .env(TEST_PID_ENV, &me)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh");
        lines.push(format!("python-outer {}", py_outer.id()));
        lines.push(format!("python-behind {}", read_pid(&py_pid)));
        std::mem::forget(py_outer);
    }

    // A tethered copy of this binary that parks: only the tether ends it.
    let inner_copy = dir.path("copy.pid");
    let inner_log = dir.path("copy.log");
    let mut copy = hygiene::spawn_tethered(&mut copy(
        "probe_inner",
        (INNER_ENV, &inner_copy),
        &inner_log,
    ))
    .expect("the inner copy");
    lines.push(format!("copy {}", copy.id()));
    until_up(&mut copy, &inner_log, || inner_copy.exists());
    read_pid(&inner_copy);

    // An editor on a PTY whose fake `rust-analyzer` holds: the PTY's hangup ends the editor, and the
    // server watches the editor and the test (#2599).
    std::fs::create_dir_all(dir.path("bin")).expect("bin dir");
    let server = dir.file(
        "bin/rust-analyzer",
        support::fake_lsp::file(
            &FakeServer::logging("server.log")
                .run("echo $$ > server.pid; echo \"$RUSE_TEST_PID\" > server.test_pid")
                .after("initialize")
                .reply(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#)
                .hold(),
        )
        .as_bytes(),
    );
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    dir.file("main.rs", b"fn main() {}\n");
    let path = format!("PATH={}:/usr/bin:/bin", dir.path("bin").display());
    let trusted = format!("RUSE_TRUSTED_WORKSPACES={}", dir.path("").display());
    let ed = Editor::start_env(&dir, &[Path::new("main.rs")], &[&path, &trusted]);
    lines.push(format!("editor {}", ed.pid()));
    lines.push(format!("server {}", read_pid(&dir.path("server.pid"))));
    // The harness names this process to the editor's children (#2599): the editor's death alone (its
    // hangup) would end the server here, so the name is checked, not inferred.
    let named = std::fs::read_to_string(dir.path("server.test_pid")).expect("server.test_pid");
    lines.push(format!("named {}", named.trim()));
    lines.push(format!("probe {me}"));

    let tmp = out.with_extension("tmp");
    std::fs::write(&tmp, lines.join("\n") + "\n").expect("write the pids");
    std::fs::rename(&tmp, &out).expect("publish the pids");
    // Nothing of this process is dropped: the outer test kills it here.
    std::mem::forget((dir, direct, outer, poll_outer, reads, holds, copy, ed));
    park();
}

/// The tethered inner copy: writes its pid to the file [`INNER_ENV`] names and parks.
#[test]
fn probe_inner() {
    let Some(out) = std::env::var_os(INNER_ENV).map(PathBuf::from) else {
        return;
    };
    std::fs::write(out, std::process::id().to_string()).expect("write the pid");
    park();
}

/// #2552: a tethered copy that ends first is not killed, and its watcher ends with it: no watcher is left
/// behind by a test run whose copies all ended.
#[test]
fn a_watcher_ends_with_its_copy() {
    let mut copy = Command::new("sh")
        .args(["-c", "read x || :"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("sh");
    let watcher = libc::pid_t::try_from(hygiene::tether(copy.id())).expect("a pid");
    assert!(!gone_now(watcher), "the watcher runs while the copy does");
    drop(copy.stdin.take());
    let status = copy.wait().expect("reap the copy");
    assert!(
        status.success(),
        "the copy ended by itself, not killed: {status}"
    );
    assert!(
        gone_within(watcher, HANG_GUARD),
        "the watcher outlived its copy"
    );
}

/// #2552, #2599, #2553: SIGKILL a test (a copy of this binary running [`probe_children`]) with every kind
/// of test child running: each ends, and the dir it left is swept.
#[test]
fn every_child_ends_when_its_test_is_killed() {
    let dir = TestDir::new("children-end");
    let out = dir.join("pids");
    // The probe's TestDirs go under this test's own dir, so no other test process's sweep (each run's
    // first `TestDir::new` sweeps the shared base) takes the dead probe's dir before this test looks.
    let base = dir.join("base");
    std::fs::create_dir(&base).expect("the probe's base");
    let log = dir.join("probe.log");
    let mut probe = hygiene::spawn_tethered(
        copy("probe_children", (PROBE_ENV, &out), &log).env(hygiene::BASE_ENV, &base),
    )
    .expect("the probe copy");
    let up = until_up(&mut probe, &log, || out.exists());
    probe.kill().expect("SIGKILL the probe");
    probe.wait().expect("reap the probe");
    assert!(up, "the probe never started its children");

    let text = std::fs::read_to_string(&out).expect("the pids");
    let mut scratch = None;
    let mut kids = Vec::new();
    let mut names = Vec::new();
    for line in text.lines() {
        let (kind, value) = line.split_once(' ').expect("kind value");
        if kind == "dir" {
            scratch = Some(PathBuf::from(value));
        } else if kind == "named" || kind == "probe" {
            names.push(value.to_owned());
        } else {
            kids.push((
                kind.to_owned(),
                value.parse::<libc::pid_t>().expect("a pid"),
            ));
        }
    }
    let kinds: Vec<&str> = kids.iter().map(|(k, _)| k.as_str()).collect();
    for want in [
        "direct",
        "outer",
        "inner",
        "poll-outer",
        "fake-poll",
        "fake-idle",
        "fake-hold",
        "copy",
        "editor",
        "server",
    ] {
        assert!(kinds.contains(&want), "no {want} child: {kinds:?}");
    }
    wait_until(HANG_GUARD, || kids.iter().all(|(_, pid)| gone_now(*pid)));
    let left: Vec<_> = kids
        .iter()
        .filter(|(_, pid)| !gone_now(*pid))
        .cloned()
        .collect();
    for (_, pid) in &left {
        // Ours: end them so a failure leaves nothing either.
        // SAFETY: SIGKILL to a pid this test's probe started and recorded.
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
    assert!(left.is_empty(), "children outlived their test: {left:?}");
    assert!(
        names.len() == 2 && names[0] == names[1],
        "the editor's server was not given the test's pid: {names:?}"
    );

    let scratch = scratch.expect("the probe's dir");
    assert!(
        scratch.exists(),
        "the killed probe's dir stays until a sweep"
    );
    assert_eq!(
        scratch.parent(),
        Some(base.as_path()),
        "the probe's private base"
    );
    let removed = hygiene::sweep_stale(&base);
    assert!(
        removed.contains(&scratch) && !scratch.exists(),
        "the dead run's dir was not swept: {removed:?}"
    );
}

/// A process that has ended and been reaped: its pid, unused until the system reuses it.
fn dead_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("true");
    child.wait().expect("reap");
    child.id()
}

/// #2553: the sweep removes a dead run's `TestDir` and nothing else: not a live run's (this process's, or
/// pid 1's), not the product's `'shelltemp'` dir, not a link or a file of a `TestDir`'s name, and nothing a
/// link points to.
#[test]
fn the_sweep_removes_only_a_dead_runs_dirs() {
    let base = TestDir::new("sweep");
    let dead = dead_pid();
    let mine = std::process::id();
    let keep = base.join("target");
    std::fs::create_dir(&keep).unwrap();
    std::fs::write(keep.join("f"), b"kept").unwrap();
    let swept = base.join(format!("ruse-t-{dead}-0"));
    std::fs::create_dir(&swept).unwrap();
    std::fs::write(swept.join("f"), b"x").unwrap();
    std::os::unix::fs::symlink(&keep, swept.join("link")).unwrap();
    let kept = [
        format!("ruse-t-{mine}-0"),
        "ruse-t-1-0".to_owned(),
        format!("ruse-shell-{dead}-1-2"),
        format!("ruse-t-{dead}"),
        format!("other-t-{dead}-0"),
    ];
    for name in &kept {
        std::fs::create_dir(base.join(name)).unwrap();
    }
    std::os::unix::fs::symlink(&keep, base.join(format!("ruse-t-{dead}-1"))).unwrap();
    std::fs::write(base.join(format!("ruse-t-{dead}-2")), b"a file").unwrap();

    let removed = hygiene::sweep_stale(&base);
    assert_eq!(
        removed,
        std::slice::from_ref(&swept),
        "only the dead run's dir"
    );
    assert!(!swept.exists());
    for name in &kept {
        assert!(base.join(name).is_dir(), "{name} was swept");
    }
    assert!(base.join(format!("ruse-t-{dead}-1")).exists(), "the link");
    assert!(base.join(format!("ruse-t-{dead}-2")).is_file(), "the file");
    assert_eq!(
        std::fs::read(keep.join("f")).unwrap(),
        b"kept",
        "a link's target"
    );
}

#[test]
fn a_relative_temp_dir_is_no_base() {
    // #2559: `std::env::temp_dir()` returns a relative `TMPDIR` unchanged (`TMPDIR=rel`).
    assert_eq!(hygiene::fallback_base(PathBuf::from("rel")), None);
    assert_eq!(hygiene::fallback_base(PathBuf::from("./rel/x")), None);
    let abs = PathBuf::from("/var/folders/x/T");
    assert_eq!(hygiene::fallback_base(abs.clone()), Some(abs));
}

#[test]
fn a_test_dir_name_gives_its_pid() {
    assert_eq!(hygiene::test_dir_pid("ruse-pty-123-0"), Some(123));
    assert_eq!(hygiene::test_dir_pid("ruse-lsp-init-error-77-12"), Some(77));
    for name in [
        "ruse-123-0",
        "ruse-pty-123",
        "ruse-pty-x-0",
        "ruse-pty-123-x",
        "ruse-shell-123-4-56",
        "other-pty-123-0",
    ] {
        assert_eq!(hygiene::test_dir_pid(name), None, "{name}");
    }
    // A TestDir's own name parses to this process.
    let dir = TestDir::new("named");
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(hygiene::test_dir_pid(name), Some(std::process::id()));
}

/// A frame: `Content-Length` and `body`.
fn frame(body: &str) -> Vec<u8> {
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

/// The shells to run a builder server under: `sh`, and `dash` where it is installed (Linux's `sh`).
fn shells() -> Vec<&'static str> {
    ["sh", "/bin/dash", "/usr/bin/dash"]
        .into_iter()
        .filter(|s| !s.starts_with('/') || Path::new(s).exists())
        .collect()
}

/// Run `script` under `sh`, write it `input` (frames), make the file `cue` if given once they are written,
/// and wait (within the hang guard) until its output is `want`; then close its stdin and return its exit
/// status, with its whole output checked to be `want` (no frame before or after).
fn talk(sh: &str, script: &str, input: &[&str], cue: Option<&Path>, want: &[u8]) -> ExitStatus {
    let mut server = Command::new(sh)
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the shell");
    let mut stdout = server.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut got = Vec::new();
        let mut buf = [0; 256];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            got.extend_from_slice(&buf[..n]);
            let _ = tx.send(got.clone());
        }
        got
    });
    let mut stdin = server.stdin.take().unwrap();
    for body in input {
        stdin.write_all(&frame(body)).unwrap();
    }
    if let Some(cue) = cue {
        std::fs::write(cue, b"").unwrap();
    }
    let mut got = Vec::new();
    let full = wait_until(HANG_GUARD, || {
        while let Ok(g) = rx.try_recv() {
            got = g;
        }
        got == want
    });
    assert!(full, "{sh}: {:?}", String::from_utf8_lossy(&got));
    drop(stdin);
    let status = server.wait().expect("reap");
    let all = reader.join().expect("the reader");
    assert_eq!(all, want, "{sh}: nothing more after the answer");
    status
}

/// #2547, #2529: builder servers of every step answer once they read the request and end as built, under
/// `sh` and under `dash` (Linux's `sh`: the script's last command is exec'd there). A message that is no
/// `initialize` gets no answer. That a reply waits for its request is the builder's own rule
/// ([`a_reply_before_its_request_is_read_is_refused`]), not a time measured here.
#[test]
fn a_fake_server_answers_after_it_reads_under_every_sh() {
    let reply = r#"{"id":1,"jsonrpc":"2.0","result":{"capabilities":{}}}"#;
    let note = r#"{"jsonrpc":"2.0","method":"note"}"#;
    let request = r#"{"id":1,"jsonrpc":"2.0","method":"initialize","params":{}}"#;
    for sh in shells() {
        let dir = TestDir::new("fake-sh");
        let log = dir.join("in.log");

        // after, reply, idle: answers, then ends at its EOF.
        let script = FakeServer::logging(log.display())
            .after("initialize")
            .reply(reply)
            .idle();
        let status = talk(sh, &script, &[note, request], None, &frame(reply));
        assert!(status.success(), "{sh}: ends at its EOF: {status}");
        let read = std::fs::read_to_string(&log).unwrap();
        assert!(read.contains("\"initialize\""), "{sh}: {read}");

        // when (not taken), stop_reading, after_file, notify, exit: one notification on cue, then the
        // exit status as built.
        let flag = dir.join("flag");
        let go = dir.join("go");
        let built = |dir: &Path| {
            FakeServer::logging(dir.join("in2.log").display())
                .when(&format!("[ -e '{}' ]", flag.display()), |s| {
                    s.after("initialize").reply(reply).run("wait; exit 0")
                })
                .after("initialize")
                .stop_reading()
                .after_file(go.display())
                .notify(note)
                .exit(3)
        };
        let status = talk(sh, &built(&dir), &[request], Some(&go), &frame(note));
        assert_eq!(status.code(), Some(3), "{sh}: exit as built");
        // The same server with its branch taken: the reply, then its EOF ends it.
        std::fs::remove_file(&go).unwrap();
        std::fs::write(&flag, b"").unwrap();
        let status = talk(sh, &built(&dir), &[request], None, &frame(reply));
        assert!(status.success(), "{sh}: the branch's end: {status}");

        // reply_after_exit: the server exits, its reply follows on the cue.
        let cue = dir.join("cue3");
        let script = FakeServer::logging(dir.join("in3.log").display())
            .after("initialize")
            .reply_after_exit(reply, cue.display());
        let status = talk(sh, &script, &[request], Some(&cue), &frame(reply));
        assert!(status.success(), "{sh}: {status}");
    }
}

#[test]
#[should_panic(expected = "a reply is written only after its request is read")]
fn a_reply_before_its_request_is_read_is_refused() {
    let _ = FakeServer::new().reply(r#"{"jsonrpc":"2.0","id":1,"result":null}"#);
}
