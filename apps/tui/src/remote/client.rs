//! The client side of the client↔agent split (F-017 slice 1): spawn the agent as a subprocess, handshake
//! (exchange version + negotiate capabilities, degrading), and issue blocking request→response calls. The
//! launch [`Spec`] is the transport seam — `ruse agent` over a local pipe today, `ssh host ruse agent`
//! later — so the client is transport-agnostic.
//!
//! Every call has a deadline (#1919): the agent's stdout is read on a reader thread and requests are written
//! on a writer thread, so `call` waits on a channel with `recv_timeout` and returns `ErrorKind::TimedOut`
//! when the peer stays silent (or only sends frames that are not the reply) past the deadline. After a
//! timeout, an EOF or a framing error the connection is unusable and later calls fail at once.

use crate::child::{ChildClass, ChildHandle, Io, Spec};
use std::io::{self, BufReader, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::protocol::{negotiate, read_message, request, write_message, PROTOCOL_VERSION};

/// How long one call (the `initialize` handshake included) waits for its reply before giving up.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an agent whose stdin was closed after `shutdown` gets to exit by itself before it is ended
/// (#2474): the local agent exits at once, `ssh` after one round trip to the host.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(1);

/// Frames the reader thread may queue ahead of `call`. Bounded so a peer streaming frames faster than the
/// client consumes them blocks the reader thread instead of growing memory.
const INBOX_DEPTH: usize = 16;

/// What the reader thread hands to `call`: a frame, `Ok(None)` at EOF, or the framing error that ended it.
type Inbound = io::Result<Option<Value>>;

/// A connected Workspace Agent: the child process + the framed stdio threads + the negotiated handshake result.
pub struct AgentClient {
    child: Option<ChildHandle>,
    /// Disconnected once the agent's stderr has been copied to the end ([`drain_stderr`]).
    stderr_done: Option<Receiver<()>>,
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
    pub fn spawn(command: Spec, want: &[&str]) -> io::Result<AgentClient> {
        AgentClient::spawn_with_timeout(command, want, DEFAULT_CALL_TIMEOUT)
    }

    /// [`AgentClient::spawn`] with an explicit per-call deadline (the handshake and every later call). The
    /// agent is a `Transport` child: the signal reset (#1819), its own process group, the editor's
    /// environment (#1934), and its stderr on a pipe drained to the editor's (#2474: ssh's own errors
    /// reach a headless user, [`drain_stderr`]).
    pub fn spawn_with_timeout(
        mut command: Spec,
        want: &[&str],
        timeout: Duration,
    ) -> io::Result<AgentClient> {
        command.stdin(Io::Piped).stdout(Io::Piped);
        let mut child = command.spawn(ChildClass::Transport)?;
        let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
            let _ = child.end_agent(Duration::ZERO);
            return Err(io::Error::other("agent stdio unavailable"));
        };
        let stderr = child.take_stderr();
        let mut c = AgentClient::connect(Some(child), stdout, stdin, timeout)?;
        if let Some(err) = stderr {
            c.stderr_done = Some(drain_stderr(err, io::stderr())?);
        }
        c.handshake(want)?;
        Ok(c)
    }

    /// Wire a client to an agent's output (`reader`) and input (`writer`) by starting the reader and writer
    /// threads. `child` (if any) is ended and reaped on drop.
    fn connect(
        child: Option<ChildHandle>,
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        timeout: Duration,
    ) -> io::Result<AgentClient> {
        let (in_tx, inbox) = mpsc::sync_channel(INBOX_DEPTH);
        let (outbox, out_rx) = mpsc::channel();
        let c = AgentClient {
            child,
            stderr_done: None,
            outbox: Some(outbox),
            inbox,
            timeout,
            broken: None,
            next_id: 1,
            protocol_version: 0,
            capabilities: Vec::new(),
        };
        // On a spawn failure `c` drops on return, which ends and reaps the child.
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
    fn drop(&mut self) {
        // Best-effort graceful shutdown on a live connection, then ensure the child is gone (closing its
        // pipes, which also ends the reader and writer threads).
        let live = self.broken.is_none();
        if live {
            let mut frame = Vec::new();
            if write_message(&mut frame, &request(0, "shutdown", Value::Null)).is_ok() {
                if let Some(o) = &self.outbox {
                    let _ = o.send(frame);
                }
            }
        }
        // The writer thread sends what is queued, then drops the agent's stdin: its EOF.
        self.outbox = None;
        // INV-CHILD (#2474): a live agent gets [`EXIT_GRACE`] to exit on the `shutdown` and the EOF, one
        // that stopped answering none; then `SIGTERM` to its group (ssh and what it started), `SIGKILL`,
        // and a reap bounded by a deadline (`child::TRANSPORT`). Whatever is left of its group when it
        // exits is SIGKILLed before the reap.
        if let Some(child) = self.child.take() {
            let _ = child.end_agent(if live { EXIT_GRACE } else { Duration::ZERO });
        }
        // What the agent wrote to stderr before it ended is shown before the client is gone (`ruse ssh`
        // prints its own verdict next). Bounded: a process that left the agent's group may hold the pipe.
        if let Some(done) = self.stderr_done.take() {
            let _ = done.recv_timeout(EXIT_GRACE);
        }
    }
}

/// Copy the agent's stderr (`ssh`'s errors, the agent's logs) to `out` on a thread, to its end (#2474).
/// The `Transport` class pipes it rather than handing the child the terminal: ssh leads its own process
/// group, so a write of its own to the terminal would stop it with `SIGTTOU` under `stty tostop`. Today the
/// agent runs only headless (`ruse ssh`), where `out` is the editor's stderr; under a TUI it would be the
/// log (RFC-0049 § Whole-project check). The receiver disconnects once the copy has ended.
fn drain_stderr(
    mut err: impl Read + Send + 'static,
    mut out: impl Write + Send + 'static,
) -> io::Result<Receiver<()>> {
    let (done, rx) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("ruse-agent-stderr".into())
        .spawn(move || {
            let _ = io::copy(&mut err, &mut out);
            drop(done);
        })?;
    Ok(rx)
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

    /// An agent started as a `Transport` child that says `ready` on stdout once `script` (run by `sh`)
    /// has set itself up, and the client wired to it, its stderr drained to the returned [`Shared`]; with
    /// its pid.
    #[cfg(unix)]
    fn agent(script: &str) -> (AgentClient, libc::pid_t, Shared) {
        let mut spec = Spec::new("sh");
        spec.args(["-c", script]).stdin(Io::Piped).stdout(Io::Piped);
        let mut child = spec.spawn(ChildClass::Transport).expect("sh starts");
        let pid = libc::pid_t::try_from(child.id()).expect("a pid");
        let (stdin, mut stdout) = (child.take_stdin().unwrap(), child.take_stdout().unwrap());
        let err = child.take_stderr().expect("Transport pipes stderr");
        let mut ready = [0; 6];
        stdout.read_exact(&mut ready).expect("the agent says ready");
        assert_eq!(&ready, b"ready\n");
        let mut c = AgentClient::connect(Some(child), stdout, stdin, HANG_GUARD).unwrap();
        let shared = Shared::default();
        c.stderr_done = Some(drain_stderr(err, shared.clone()).unwrap());
        (c, pid, shared)
    }

    /// A drain's output, readable by the test while the drain thread writes it.
    #[derive(Clone, Default)]
    struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Drop `c` on another thread and say whether the drop returned within [`HANG_GUARD`].
    #[cfg(unix)]
    fn drop_returns(c: AgentClient) -> bool {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            drop(c);
            let _ = tx.send(());
        });
        rx.recv_timeout(HANG_GUARD).is_ok()
    }

    /// The fixture for a process outside the agent's group: `python3` leaves the group (`setsid`), says
    /// `ready` on the agent's stdout in the agent's place, lets go of stdout, then runs `rest` (Python,
    /// one statement a line) with the agent's stderr still open. The agent itself waits for its stdin's EOF.
    #[cfg(unix)]
    fn outsider(rest: &str) -> String {
        let py = format!(
            "import os, sys, time\nos.setsid()\nsys.stdout.write(\"ready\\n\")\nsys.stdout.flush()\n\
             os.dup2(os.open(os.devnull, os.O_WRONLY), 1)\n{rest}"
        );
        format!("python3 -c '{py}' </dev/null & exec cat >/dev/null")
    }

    /// What the reap trace holds for `pid` since `since` (INV-CHILD's events, not time).
    #[cfg(unix)]
    fn trace(pid: libc::pid_t, since: Instant) -> Vec<crate::child::reap::trace::Event> {
        let (_, events) = crate::child::reap::trace::wait_end(pid, since, Duration::ZERO);
        events.into_iter().map(|(_, e)| e).collect()
    }

    /// #2474: an agent that ignores both the `shutdown` and its stdin's EOF, and `SIGTERM` too, is sent
    /// `SIGTERM` (first, to its group), then `SIGKILL`, and is reaped before the client's drop returns.
    /// Before the fix the drop sent `SIGKILL` alone, then waited with no deadline.
    #[cfg(unix)]
    #[test]
    fn dropping_the_client_ends_the_agent_with_sigterm_then_sigkill_and_reaps_it() {
        use crate::child::reap::trace::Event;
        let (c, pid, _) = agent(&format!(
            "trap '' TERM; echo ready; {}",
            crate::UNTIL_ORPHANED
        ));
        let since = Instant::now();
        drop(c);
        let events = trace(pid, since);
        let sent: Vec<libc::c_int> = events
            .iter()
            .filter_map(|e| match e {
                Event::Signal { sig, sent: true } => Some(*sig),
                _ => None,
            })
            .collect();
        assert_eq!(
            sent,
            [libc::SIGTERM, libc::SIGKILL],
            "SIGTERM first, then SIGKILL: {events:?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Waited)),
            "reaped before the drop returned: {events:?}"
        );
    }

    /// #2474: an agent that exits once its stdin closes (the `shutdown`, then the EOF) is sent no `SIGTERM`,
    /// but what it left in its group is SIGKILLed before it is reaped, as `end_group` ends a group: a
    /// member that holds a FIFO open dies, so the FIFO's reader sees its EOF. Before the fix the member
    /// outlived the agent's end.
    #[cfg(unix)]
    #[test]
    fn an_agent_that_exits_on_the_shutdown_has_its_group_ended() {
        use crate::child::reap::trace::Event;
        let dir = crate::TestDir::new("agent-group");
        let fifo = dir.path("member");
        let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        // The member waits for this test process to go (not for the agent: then it would end by itself).
        let script = format!(
            "sh -c 'while kill -0 {} 2>/dev/null; do sleep 0.05; done' >'{}' </dev/null 2>/dev/null & \
             echo ready; exec cat >/dev/null",
            std::process::id(),
            fifo.display()
        );
        let (c, pid, _) = agent(&script);
        // Opening the FIFO waits for the member to open it; its EOF comes once every writer is gone.
        // `echo ready` runs as soon as the `&` forks, before the member's redirection opens the FIFO, so the
        // test waits for that open (the event) before it ends the agent: a member SIGKILLed while still
        // blocked in its open never becomes a writer, and the reader's open would then wait forever.
        let (opened_tx, opened) = mpsc::channel();
        let (eof_tx, eof) = mpsc::channel();
        let reader = fifo.clone();
        thread::spawn(move || {
            let mut rest = Vec::new();
            let got = std::fs::File::open(reader).and_then(|mut f| {
                let _ = opened_tx.send(());
                f.read_to_end(&mut rest)
            });
            let _ = eof_tx.send(got);
        });
        opened
            .recv_timeout(HANG_GUARD)
            .expect("the member opens the FIFO");
        let since = Instant::now();
        drop(c);
        let events = trace(pid, since);
        let member_gone = eof.recv_timeout(HANG_GUARD);
        assert!(
            matches!(member_gone, Ok(Ok(0))),
            "the member outlived the agent's end: {member_gone:?}, {events:?}"
        );
        let sent: Vec<libc::c_int> = events
            .iter()
            .filter_map(|e| match e {
                Event::Signal { sig, sent: true } => Some(*sig),
                _ => None,
            })
            .collect();
        assert_eq!(
            sent,
            [libc::SIGKILL],
            "no SIGTERM to an agent that exited by itself; SIGKILL to what it left: {events:?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Waited)),
            "reaped before the drop returned: {events:?}"
        );
    }

    /// #2474: the drop waits for the drain, so all the agent's stderr is copied out before the client is
    /// gone (`ruse ssh` prints its verdict next): a process outside the agent's group writes to that stderr
    /// only once the agent is reaped, then exits, and its line is in the drain's output when the drop
    /// returns.
    #[cfg(unix)]
    #[test]
    fn the_drop_waits_for_the_agents_stderr_to_be_copied() {
        let leader = "leader = os.getppid()";
        let wait = "while True:\n    try:\n        os.kill(leader, 0)\n    except OSError:\n        break\n    time.sleep(0.005)";
        let (c, _, out) = agent(&outsider(&format!(
            "{leader}\n{wait}\nsys.stderr.write(\"late\\n\")\nsys.stderr.flush()"
        )));
        drop(c);
        assert_eq!(out.text(), "late\n", "copied before the drop returned");
    }

    /// #2474: the drop's wait for the drain is bounded: a process outside the agent's group that holds the
    /// agent's stderr open (never killed with the group) does not hold the drop.
    #[cfg(unix)]
    #[test]
    fn a_process_outside_the_group_that_holds_stderr_does_not_hold_the_drop() {
        // The holder lasts until this test process goes (or the test kills it).
        let hold = format!(
            "sys.stderr.write(\"held %d\\n\" % os.getpid())\nsys.stderr.flush()\n\
             while True:\n    try:\n        os.kill({}, 0)\n    except OSError:\n        break\n    \
             time.sleep(0.05)",
            std::process::id()
        );
        let (c, _, out) = agent(&outsider(&hold));
        let returned = drop_returns(c);
        let held = out.text();
        if let Some(pid) = held
            .strip_prefix("held ")
            .and_then(|p| p.trim().parse::<libc::pid_t>().ok())
        {
            // SAFETY: kill touches no memory; the pid is the holder's, which leads its own session.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(
            returned,
            "the drop waited on a stderr held open outside the group: {held:?}"
        );
        assert!(held.starts_with("held "), "the holder ran: {held:?}");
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
