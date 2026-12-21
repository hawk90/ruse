//! The SSH stdio transport (F-017 slice 2a) against a mock `ssh` (#911), as Emacs runs its remote tests on a
//! mock Tramp method: a script named `ssh`, first on the child's `PATH`, records its arguments and runs
//! the remote command locally, so `ssh <host> ruse agent` reaches the real `ruse agent` with no SSH. The
//! command `transport::ssh_command` builds is used unchanged; only `PATH` differs. The live smoke against a
//! real host stays in `agent_ssh.rs` (ignored).

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the test runs its mock ssh as its own child"
)]
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use ruse_tui::child::Spec;

use ruse_tui::remote::client::AgentClient;
use ruse_tui::remote::transport;
use support::Scratch;

/// The mock: appends its arguments to `ssh.args` beside it, then checks them as ssh(1) would see them
/// (`-o BatchMode=yes -- <host> <command…>`). Host `down` fails as an unreachable host does (exit 255,
/// the reason on stderr, nothing on stdout); any other host runs the command. Running it with `exec`
/// keeps one process on the client's pipes, so it ends when the client closes them.
const MOCK_SSH: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$*" >> "$here/ssh.args"
[ "$1" = -o ] && [ "$2" = BatchMode=yes ] && [ "$3" = -- ] || { echo "mock ssh: bad options: $*" >&2; exit 2; }
host=$4
shift 4
if [ "$host" = down ]; then
    echo "ssh: connect to host down port 22: Connection refused" >&2
    exit 255
fi
# Real ssh joins the remote words with spaces and runs them through the remote shell; do the same, so a
# remote command that needs quoting fails here as it would on a host.
exec sh -c "$*"
"#;

/// A scratch directory with `bin/ssh` (the mock) and `bin/ruse` (this build), and the `PATH` that finds
/// them first.
fn mock_path(dir: &Scratch) -> String {
    let bin = dir.path("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let ssh = dir.file("bin/ssh", MOCK_SSH.as_bytes());
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ruse"), bin.join("ruse")).expect("symlink");
    format!("{}:/usr/bin:/bin", bin.display())
}

/// The transport's command for `host`, with `PATH` pointed at the mock.
fn ssh_to(host: &str, path: &str) -> Spec {
    let mut cmd =
        transport::ssh_command(host, transport::DEFAULT_REMOTE_AGENT_CMD).expect("valid host");
    cmd.env("PATH", path);
    cmd
}

/// One round trip through the transport: handshake, then a file written and read back through the agent
/// at the far end of `ssh build-box ruse agent`.
#[test]
fn the_ssh_transport_handshakes_and_round_trips_a_file() {
    let dir = Scratch::new();
    let path = mock_path(&dir);
    let mut client = AgentClient::spawn(
        ssh_to("me@build-box", &path),
        &["fs.readFile", "fs.writeFile"],
    )
    .expect("handshake through the mock ssh");
    assert_eq!(client.protocol_version(), 1);
    assert!(client.has("fs.readFile") && client.has("fs.writeFile"));
    let file = dir.path("remote.txt");
    let fp = file.to_str().expect("utf-8 path");
    assert_eq!(client.write_file(fp, "over ssh").unwrap(), 8);
    assert_eq!(client.read_file(fp).unwrap(), "over ssh");
    drop(client);
    assert_eq!(
        std::fs::read_to_string(dir.path("bin/ssh.args")).expect("ssh.args"),
        "-o BatchMode=yes -- me@build-box ruse agent\n",
        "ssh got the options, the host after `--`, then the remote command"
    );
}

/// An ssh that cannot reach its host exits before any frame: the handshake fails with the EOF, not with
/// `TimedOut` after the call deadline (30 s).
#[test]
fn an_unreachable_host_fails_the_handshake_at_once() {
    let dir = Scratch::new();
    let path = mock_path(&dir);
    let mut cmd = ssh_to("down", &path);
    // The mock's refusal goes to /dev/null: left to the `Transport` class, its stderr is a pipe the client
    // copies to this test's own stderr (#2474).
    cmd.stderr(std::fs::File::create("/dev/null").expect("/dev/null"));
    let err = AgentClient::spawn(cmd, &["fs.readFile"])
        .err()
        .expect("an unreachable host must not connect");
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof, "{err}");
}

/// `ruse ssh <host>` end to end: the binary builds the ssh command itself, the mock carries it to a local
/// agent, and the negotiated result is printed; an unreachable host is a failure exit, and ssh's own
/// reason reaches the user before `ruse ssh`'s verdict: the `Transport` class pipes the agent's stderr and
/// the client copies it to the editor's stderr, and has copied all of it before it is gone (#2474).
#[test]
fn ruse_ssh_connects_through_the_transport_and_reports_failure() {
    let dir = Scratch::new();
    let path = mock_path(&dir);
    let run = |host: &str| {
        Command::new(env!("CARGO_BIN_EXE_ruse"))
            .args(["ssh", host])
            .env("PATH", &path)
            .output()
            .expect("run ruse ssh")
    };
    let ok = run("build-box");
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(ok.status.success(), "{ok:?}");
    assert!(
        stdout.contains("ruse ssh build-box: connected to Workspace Agent (protocol v1"),
        "{stdout}"
    );
    let down = run("down");
    assert!(!down.status.success(), "{down:?}");
    let err = String::from_utf8_lossy(&down.stderr);
    let verdict = err.find("ruse ssh: agent handshake failed");
    let reason = err.find("ssh: connect to host down port 22: Connection refused");
    assert!(verdict.is_some(), "{down:?}");
    assert!(reason.is_some(), "ssh's own error is shown: {down:?}");
    assert!(
        reason < verdict,
        "ssh's error comes before the verdict: {down:?}"
    );
}
