//! The client side of the client↔agent split (F-017 slice 1): spawn the agent as a subprocess, handshake
//! (exchange version + negotiate capabilities, degrading), and issue blocking request→response calls. The
//! launch [`Command`] is the transport seam — `ruse agent` over a local pipe today, `ssh host ruse agent`
//! later — so the client is transport-agnostic.
//!
//! Every call has a deadline (#1919): the agent's stdout is read on a reader thread and requests are written
//! on a writer thread, so `call` waits on a channel with `recv_timeout` and returns `ErrorKind::TimedOut`
//! when the peer stays silent (or only sends frames that are not the reply) past the deadline. After a
//! timeout, an EOF or a framing error the connection is unusable and later calls fail at once.

use std::io::{self, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::protocol::{negotiate, read_message, request, write_message, PROTOCOL_VERSION};

/// How long one call (the `initialize` handshake included) waits for its reply before giving up.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Frames the reader thread may queue ahead of `call`. Bounded so a peer streaming frames faster than the
/// client consumes them blocks the reader thread instead of growing memory.
const INBOX_DEPTH: usize = 16;

/// What the reader thread hands to `call`: a frame, `Ok(None)` at EOF, or the framing error that ended it.
type Inbound = io::Result<Option<Value>>;

/// A connected Workspace Agent: the child process + the framed stdio threads + the negotiated handshake result.
pub struct AgentClient {
    child: Option<Child>,
    outbox: Option<Sender<Vec<u8>>>,
    inbox: Receiver<Inbound>,
    timeout: Duration,
    /// Why the connection is unusable (a timeout, EOF or framing error), once it is.
    broken: Option<String>,
    next_id: i64,
    protocol_version: u32,
    capabilities: Vec<String>,
}

impl AgentClient {
    /// Spawn `command` (e.g. `ruse agent`, later `ssh host ruse agent`) and handshake. `want` is the set of
    /// capabilities the client needs; the negotiated set (`capabilities()`) is their intersection with the
    /// agent's — a wanted-but-missing capability DEGRADES (dropped), it does not fail the connection. Each
    /// call waits at most [`DEFAULT_CALL_TIMEOUT`].
    pub fn spawn(command: Command, want: &[&str]) -> io::Result<AgentClient> {
        AgentClient::spawn_with_timeout(command, want, DEFAULT_CALL_TIMEOUT)
    }

    /// [`AgentClient::spawn`] with an explicit per-call deadline (the handshake and every later call).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: remote agent spawn site; moves onto child::Spec (#2471)"
    )]
    pub fn spawn_with_timeout(
        mut command: Command,
        want: &[&str],
        timeout: Duration,
    ) -> io::Result<AgentClient> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        crate::child::signals::reset_in_child(&mut command); // #1819
        let mut child = command.spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("agent stdio unavailable"));
        };
        let mut c = AgentClient::connect(Some(child), stdout, stdin, timeout)?;
        c.handshake(want)?;
        Ok(c)
    }

    /// Wire a client to an agent's output (`reader`) and input (`writer`) by starting the reader and writer
    /// threads. `child` (if any) is killed and reaped on drop.
    fn connect(
        child: Option<Child>,
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        timeout: Duration,
    ) -> io::Result<AgentClient> {
        let (in_tx, inbox) = mpsc::sync_channel(INBOX_DEPTH);
        let (outbox, out_rx) = mpsc::channel();
        let c = AgentClient {
            child,
            outbox: Some(outbox),
            inbox,
            timeout,
            broken: None,
            next_id: 1,
            protocol_version: 0,
            capabilities: Vec::new(),
        };
        // On a spawn failure `c` drops on return, which kills and reaps the child.
        thread::Builder::new()
            .name("ruse-agent-read".into())
            .spawn(move || read_loop(reader, &in_tx))?;
        thread::Builder::new()
            .name("ruse-agent-write".into())
            .spawn(move || write_loop(writer, &out_rx))?;
        Ok(c)
    }

    /// The `initialize` round-trip: record the agent's version and negotiate `want` against its offer.
    fn handshake(&mut self, want: &[&str]) -> io::Result<()> {
        let result = self.call("initialize", json!({ "protocolVersion": PROTOCOL_VERSION }))?;
        self.protocol_version = result
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let offered: Vec<String> = result
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        self.capabilities = negotiate(want, &offered);
        Ok(())
    }

    /// The agent's protocol version (from the handshake).
    pub fn protocol_version(&self) -> u32 {
        self.protocol_version
    }

    /// The negotiated capability set (what BOTH sides support).
    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    /// Whether a capability survived negotiation.
    pub fn has(&self, cap: &str) -> bool {
        self.capabilities.iter().any(|c| c == cap)
    }

    /// A blocking request→response round-trip: returns the `result`, or an `Err` for an error reply, EOF, a
    /// framing error, or `ErrorKind::TimedOut` when no reply with this call's id arrives within the deadline.
    /// Frames that are not the reply (other ids, frames whose body is not JSON) are discarded while waiting but
    /// never extend the deadline. After a timeout, EOF or framing error the connection is unusable: later
    /// calls return `ErrorKind::NotConnected` at once. An error reply or a refused oversized request leaves
    /// it usable.
    pub fn call(&mut self, method: &str, params: Value) -> io::Result<Value> {
        if let Some(why) = &self.broken {
            return Err(io::Error::new(io::ErrorKind::NotConnected, why.clone()));
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut frame = Vec::new();
        write_message(&mut frame, &request(id, method, params))?; // an oversized request is refused here
        let sent = self.outbox.as_ref().is_some_and(|o| o.send(frame).is_ok());
        if !sent {
            return Err(self.fail(io::ErrorKind::BrokenPipe, "agent closed".into()));
        }
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.timed_out());
            }
            let msg = match self.inbox.recv_timeout(left) {
                Ok(Ok(Some(msg))) => msg,
                Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.fail(io::ErrorKind::UnexpectedEof, "agent closed".into()));
                }
                Ok(Err(e)) => return Err(self.fail(e.kind(), e.to_string())),
                Err(RecvTimeoutError::Timeout) => return Err(self.timed_out()),
            };
            if msg.get("id").and_then(Value::as_i64) != Some(id) {
                continue; // a body that was not JSON (`Null`) or not our reply
            }
            if let Some(err) = msg.get("error") {
                let m = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("agent error");
                return Err(io::Error::other(m.to_string()));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Mark the connection unusable and return the error that made it so.
    fn fail(&mut self, kind: io::ErrorKind, why: String) -> io::Error {
        self.broken = Some(why.clone());
        io::Error::new(kind, why)
    }

    fn timed_out(&mut self) -> io::Error {
        let why = format!("remote agent did not respond within {:?}", self.timeout);
        self.fail(io::ErrorKind::TimedOut, why)
    }

    /// `fs.readFile` — read a file on the agent (returns its text). Requires the `fs.readFile` capability.
    pub fn read_file(&mut self, path: &str) -> io::Result<String> {
        let r = self.call("fs/readFile", json!({ "path": path }))?;
        Ok(r.get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    /// `fs.writeFile` — write text to a file on the agent (create/truncate); returns the byte count.
    pub fn write_file(&mut self, path: &str, content: &str) -> io::Result<u64> {
        let r = self.call("fs/writeFile", json!({ "path": path, "content": content }))?;
        Ok(r.get("bytesWritten").and_then(Value::as_u64).unwrap_or(0))
    }

    /// `fs.stat` — metadata for a path on the agent. A missing path is `FileStat { exists: false, .. }`, not
    /// an error (probe before read/write without catching).
    pub fn stat(&mut self, path: &str) -> io::Result<FileStat> {
        let r = self.call("fs/stat", json!({ "path": path }))?;
        Ok(FileStat {
            exists: r.get("exists").and_then(Value::as_bool).unwrap_or(false),
            is_dir: r.get("isDir").and_then(Value::as_bool).unwrap_or(false),
            is_file: r.get("isFile").and_then(Value::as_bool).unwrap_or(false),
            len: r.get("len").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    /// `fs.list` — the immediate entries of a directory on the agent (non-recursive).
    pub fn list(&mut self, path: &str) -> io::Result<Vec<DirEntry>> {
        let r = self.call("fs/list", json!({ "path": path }))?;
        let entries = r
            .get("entries")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|e| DirEntry {
                        name: e
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        is_dir: e.get("isDir").and_then(Value::as_bool).unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(entries)
    }
}

/// Metadata for a path on the agent (`fs.stat`). `exists: false` means the path was absent, not an IO error.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileStat {
    pub exists: bool,
    pub is_dir: bool,
    pub is_file: bool,
    pub len: u64,
}

/// One immediate entry of a directory on the agent (`fs.list`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// The reader thread: forward each frame until EOF, a framing error, or the client is gone.
fn read_loop(reader: impl Read, tx: &SyncSender<Inbound>) {
    let mut r = BufReader::new(reader);
    loop {
        let msg = read_message(&mut r);
        let last = !matches!(msg, Ok(Some(_)));
        if tx.send(msg).is_err() || last {
            return;
        }
    }
}

/// The writer thread: write each framed request until the client is gone or the pipe fails. A peer that
/// never reads blocks only this thread; the caller's deadline still runs.
fn write_loop(mut writer: impl Write, rx: &Receiver<Vec<u8>>) {
    for frame in rx {
        if writer
            .write_all(&frame)
            .and_then(|()| writer.flush())
            .is_err()
        {
            return;
        }
    }
}

impl Drop for AgentClient {
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: remote agent teardown (SIGKILL, unbounded wait); bounded escalation in #2474"
    )]
    fn drop(&mut self) {
        // Best-effort graceful shutdown on a live connection, then ensure the child is gone (closing its
        // pipes, which also ends the reader and writer threads).
        if self.broken.is_none() {
            let mut frame = Vec::new();
            if write_message(&mut frame, &request(0, "shutdown", Value::Null)).is_ok() {
                if let Some(o) = &self.outbox {
                    let _ = o.send(frame);
                }
            }
        }
        self.outbox = None;
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that blocks until its paired sender is dropped, then reports EOF: a peer that accepts
    /// requests and never answers.
    struct Silent(Receiver<()>);

    impl Read for Silent {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    /// A reader that endlessly repeats one byte sequence: a peer that keeps sending frames, none of them the
    /// reply.
    struct Repeat {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl Read for Repeat {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.bytes.len() - self.pos);
            buf[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
            self.pos = (self.pos + n) % self.bytes.len();
            Ok(n)
        }
    }

    const SHORT: Duration = Duration::from_millis(150);
    /// A liveness bound, never a latency check: a call that must end (by its own short deadline, an
    /// error, or a reply) and has not by now never will; a 5 s bound failed slow healthy runs (#2297).
    const HANG_GUARD: Duration = Duration::from_secs(60);

    #[test]
    fn a_silent_peer_times_out_and_the_connection_is_unusable() {
        let (_hold, rx) = mpsc::channel();
        let mut c = AgentClient::connect(None, Silent(rx), io::sink(), SHORT).unwrap();
        let t = Instant::now();
        let err = c.call("initialize", json!({})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("did not respond"), "{err}");
        assert!(
            t.elapsed() >= SHORT && t.elapsed() < HANG_GUARD,
            "{:?}",
            t.elapsed()
        );
        let again = c.call("fs/stat", json!({ "path": "/" })).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::NotConnected);
    }

    #[test]
    fn frames_that_are_not_the_reply_do_not_extend_the_deadline() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &json!({ "id": 999, "result": null })).unwrap();
        bytes.extend_from_slice(b"Content-Length: 3\r\n\r\nxyz"); // a body that is not JSON (skipped)
        let peer = Repeat { bytes, pos: 0 };
        let mut c = AgentClient::connect(None, peer, io::sink(), SHORT).unwrap();
        let t = Instant::now();
        let err = c.call("initialize", json!({})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(t.elapsed() < HANG_GUARD, "{:?}", t.elapsed());
    }

    /// The normal path is unchanged: a handshake and a service call round-trip against the real serve loop
    /// over in-process pipes, and dropping the client shuts the loop down.
    #[test]
    fn round_trips_against_the_serve_loop() {
        let (agent_in, client_out) = io::pipe().unwrap();
        let (client_in, agent_out) = io::pipe().unwrap();
        let agent = thread::spawn(move || {
            super::super::agent::serve(BufReader::new(agent_in), agent_out).unwrap();
        });
        let mut c = AgentClient::connect(None, client_in, client_out, HANG_GUARD).unwrap();
        c.handshake(&["fs.stat", "search"]).unwrap();
        assert_eq!(c.protocol_version(), PROTOCOL_VERSION);
        assert_eq!(c.capabilities(), ["fs.stat".to_string()]);
        assert!(c.stat("/").unwrap().is_dir);
        drop(c); // sends `shutdown`; the serve loop returns
        agent.join().unwrap();
    }

    /// A reply whose `Content-Length` is unparsable (even one followed by a valid reply) is a framing error
    /// (#1929): the reader thread hands it to the call, which returns it at once instead of waiting out the
    /// deadline, and the connection is unusable afterwards.
    #[test]
    fn a_framing_error_fails_the_call_and_breaks_the_connection() {
        let mut bytes = b"Content-Length: abc\r\n\r\n{\"id\":1,\"result\":{}}".to_vec();
        write_message(&mut bytes, &json!({ "id": 1, "result": {} })).unwrap();
        let mut c =
            AgentClient::connect(None, io::Cursor::new(bytes), io::sink(), HANG_GUARD).unwrap();
        let t = Instant::now();
        let err = c.call("initialize", json!({})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(t.elapsed() < HANG_GUARD, "{:?}", t.elapsed());
        let again = c.call("fs/stat", json!({ "path": "/" })).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::NotConnected);
    }
}
