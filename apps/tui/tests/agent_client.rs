//! F-017 slice 1 integration test: the client↔agent split PROVEN end-to-end against the real `ruse agent`
//! subprocess (no SSH) — spawn it, handshake (version + capability negotiation with degradation), and read a
//! file THROUGH the agent (execution on the agent side, driven by the local client).

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the test starts the agent (`ruse agent`) as its own child"
)]

mod support;

use ruse_tui::remote::client::AgentClient;
use std::process::Command;

#[test]
fn client_handshakes_and_reads_a_file_over_the_agent() {
    let path = std::env::temp_dir().join(format!("ruse_agent_it_{}.txt", std::process::id()));
    std::fs::write(&path, b"remote bytes").unwrap();

    // Spawn the real agent binary (`ruse agent`). The client WANTS more than the agent offers, so the
    // extra capability must degrade away rather than fail the connection.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ruse"));
    cmd.arg("agent");
    let mut client = AgentClient::spawn(cmd, &["fs.readFile", "search"]).expect("spawn agent");

    assert_eq!(
        client.protocol_version(),
        1,
        "handshake exchanges the protocol version"
    );
    assert!(
        client.has("fs.readFile"),
        "the offered service is negotiated in"
    );
    assert!(
        !client.has("search"),
        "a wanted-but-unoffered capability degrades, not errors"
    );

    let content = client.read_file(path.to_str().unwrap()).unwrap();
    assert_eq!(
        content, "remote bytes",
        "the client reads a file through the agent"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn client_writes_stats_and_lists_through_the_agent() {
    let dir = std::env::temp_dir().join(format!("ruse_agent_fs_it_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ruse"));
    cmd.arg("agent");
    let mut client =
        AgentClient::spawn(cmd, &["fs.readFile", "fs.writeFile", "fs.stat", "fs.list"])
            .expect("spawn agent");

    // Write a file THROUGH the agent, then read it back through the agent — the write is proven by the read.
    let file = dir.join("hello.txt");
    let fp = file.to_str().unwrap();
    let n = client.write_file(fp, "written remotely").unwrap();
    assert_eq!(n, "written remotely".len() as u64, "byte count echoed back");
    assert_eq!(
        client.read_file(fp).unwrap(),
        "written remotely",
        "the file the agent wrote reads back through the agent"
    );

    // stat: the written file exists; a missing sibling is `exists: false`, not an error.
    let st = client.stat(fp).unwrap();
    assert!(st.exists && st.is_file && st.len == 16);
    assert!(
        !client
            .stat(dir.join("ghost").to_str().unwrap())
            .unwrap()
            .exists,
        "a missing path stats as absent, not an error"
    );

    // list: the written file appears among the directory entries.
    let names: Vec<String> = client
        .list(dir.to_str().unwrap())
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"hello.txt".to_string()));

    let _ = std::fs::remove_dir_all(&dir);
}

/// A transport that starts but never runs the agent (here `sleep`, standing in for an `ssh` session whose
/// remote command never answers) fails the handshake with `TimedOut` within the deadline instead of blocking.
/// The deadline used is the explicit 200 ms, not `DEFAULT_CALL_TIMEOUT` (30 s, #1919): the error names
/// it, and the wait lasted at least that long. These are the correctness checks, by content not by wall
/// time; the upper bound is only a liveness bound ([`support::HANG_GUARD`]), and the peer sleeps past
/// it, so a client that blocks until the peer exits fails instead of waiting the sleep out (#2297).
#[cfg(unix)]
#[test]
fn a_peer_that_never_replies_fails_the_handshake_with_timed_out() {
    use std::time::{Duration, Instant};
    let mut cmd = Command::new("sleep");
    cmd.arg((support::HANG_GUARD * 5).as_secs().to_string());
    let t = Instant::now();
    let err = AgentClient::spawn_with_timeout(cmd, &["fs.readFile"], Duration::from_millis(200))
        .err()
        .expect("a silent peer must not connect");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        err.to_string().contains("200ms"),
        "the explicit deadline, not the default, timed out: {err}"
    );
    assert!(
        t.elapsed() >= Duration::from_millis(200),
        "gave up before the deadline: {:?}",
        t.elapsed()
    );
    assert!(
        t.elapsed() < support::HANG_GUARD,
        "returned before the peer exited: {:?}",
        t.elapsed()
    );
}
