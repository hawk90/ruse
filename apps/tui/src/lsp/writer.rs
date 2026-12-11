//! The outgoing side of an LSP client (#1930): one writer thread per server drains a bounded queue of
//! framed messages into the server's stdin, so the editor's thread never blocks on the pipe. A server that
//! stops reading fills the pipe; the writer thread then waits inside `write`, the queue grows up to
//! [`WRITE_QUEUE_BYTES`], and past that [`Writer::send`] refuses instead of blocking. Mirrors the PTY's
//! outgoing queue (#1805).
//!
//! Full-text `didChange` notifications for one document are coalesced: a newer one replaces a queued older
//! one (moved to the back, so it still follows every message queued before it). With full-document sync each
//! carries the whole text, so only the latest matters, and typing into a large file while the server is
//! slow keeps one copy queued per document instead of one per keystroke.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use serde_json::Value;

/// The queue's bound: bytes of framed messages waiting for the server to read them. A message that would
/// take the queue past it is refused, unless the queue is empty, so one message of any size (a `didOpen` of a
/// large file) still goes through.
pub(crate) const WRITE_QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// What became of a message handed to [`Writer::send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    /// Queued for the writer thread.
    Queued,
    /// Refused: the queue is at its bound because the server is not reading.
    Full,
    /// Refused: the server's stdin failed (it exited) or the writer was closed.
    Closed,
}

/// One queued frame, with the document it replaces older copies of (a full-text `didChange`'s URI).
struct Queued {
    coalesce: Option<String>,
    frame: Vec<u8>,
}

#[derive(Default)]
struct OutQueue {
    items: VecDeque<Queued>,
    /// The sum of the queued frames' lengths.
    bytes: usize,
    /// Set by [`Writer::close`]: the thread writes what is queued, then exits (closing the server's stdin).
    closed: bool,
    /// Set by the thread when a write fails: messages are refused from then on.
    broken: bool,
}

impl OutQueue {
    /// Queue `item`, first dropping a queued frame with the same coalescing key. `false` (nothing queued)
    /// when the queue is non-empty and `item` would take it past `limit`.
    fn push(&mut self, item: Queued, limit: usize) -> bool {
        if let Some(key) = &item.coalesce {
            if let Some(i) = self
                .items
                .iter()
                .position(|q| q.coalesce.as_ref() == Some(key))
            {
                if let Some(old) = self.items.remove(i) {
                    self.bytes -= old.frame.len();
                }
            }
        }
        if !self.items.is_empty() && self.bytes + item.frame.len() > limit {
            return false;
        }
        self.bytes += item.frame.len();
        self.items.push_back(item);
        true
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let item = self.items.pop_front()?;
        self.bytes -= item.frame.len();
        Some(item.frame)
    }
}

#[derive(Default)]
struct Outgoing {
    queue: Mutex<OutQueue>,
    /// Signalled when a frame is queued or the queue is closed.
    ready: Condvar,
}

impl Outgoing {
    fn lock(&self) -> MutexGuard<'_, OutQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The handle the client keeps: queues frames for the writer thread. Dropping it closes the queue; the
/// thread is never joined, so a write blocked on a server that does not read cannot hold anything up (it
/// fails once the server is killed).
pub(crate) struct Writer {
    out: Arc<Outgoing>,
    limit: usize,
}

impl Writer {
    /// Start the writer thread for `w` (the server's stdin) with the default bound.
    pub(crate) fn spawn<W: Write + Send + 'static>(w: W) -> Writer {
        Self::with_limit(w, WRITE_QUEUE_BYTES)
    }

    fn with_limit<W: Write + Send + 'static>(mut w: W, limit: usize) -> Writer {
        let out = Arc::new(Outgoing::default());
        let shared = Arc::clone(&out);
        thread::spawn(move || {
            while let Some(frame) = next_frame(&shared) {
                if w.write_all(&frame).and_then(|()| w.flush()).is_err() {
                    let mut q = shared.lock();
                    q.broken = true;
                    q.items.clear();
                    q.bytes = 0;
                    return;
                }
            }
        });
        Writer { out, limit }
    }

    /// Frame `msg` and queue it without blocking. A full-text `didChange` replaces a queued one for the same
    /// document.
    pub(crate) fn send(&self, msg: &Value) -> Sent {
        let mut frame = Vec::new();
        if super::codec::write_message(&mut frame, msg).is_err() {
            return Sent::Closed; // not serializable: nothing a server could read
        }
        let mut q = self.out.lock();
        if q.broken || q.closed {
            return Sent::Closed;
        }
        let item = Queued {
            coalesce: coalesce_key(msg),
            frame,
        };
        if !q.push(item, self.limit) {
            return Sent::Full;
        }
        drop(q);
        self.out.ready.notify_one();
        Sent::Queued
    }

    /// Close the queue: the thread writes what is already queued, then exits.
    pub(crate) fn close(&self) {
        self.out.lock().closed = true;
        self.out.ready.notify_one();
    }

    /// The bytes of frames waiting for the server to read them (`:checkhealth`).
    pub(crate) fn queued_bytes(&self) -> usize {
        self.out.lock().bytes
    }

    #[cfg(test)]
    fn queued(&self) -> (usize, usize) {
        let q = self.out.lock();
        (q.items.len(), q.bytes)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.close();
    }
}

/// The writer thread's next frame: waits while the queue is empty and open; `None` once it is closed and
/// drained (or broken).
fn next_frame(out: &Outgoing) -> Option<Vec<u8>> {
    let mut q = out.lock();
    loop {
        if q.broken {
            return None;
        }
        if let Some(frame) = q.pop() {
            return Some(frame);
        }
        if q.closed {
            return None;
        }
        q = out.ready.wait(q).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The coalescing key of a message: a full-text `textDocument/didChange`'s document URI, else `None`. Only
/// a change whose every content change is a whole-text replacement (no `range`) qualifies.
pub(crate) fn coalesce_key(msg: &Value) -> Option<String> {
    if msg.get("method").and_then(Value::as_str) != Some("textDocument/didChange") {
        return None;
    }
    let params = msg.get("params")?;
    let full = params
        .get("contentChanges")
        .and_then(Value::as_array)
        .is_some_and(|c| c.iter().all(|c| c.get("range").is_none()));
    if !full {
        return None;
    }
    params
        .get("textDocument")
        .and_then(|d| d.get("uri"))
        .and_then(Value::as_str)
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn change(uri: &str, version: i64, text: &str) -> Value {
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":
            super::super::protocol::did_change_params(uri, version, text)})
    }

    /// A writer whose `write` blocks until the test releases it: a server that has stopped reading.
    struct Stalled(Mutex<mpsc::Receiver<()>>);

    impl Write for Stalled {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            let _ = self.0.lock().expect("stalled").recv();
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn coalesce_key_is_a_full_text_did_change_uri_only() {
        assert_eq!(
            coalesce_key(&change("file:///a", 2, "x")).as_deref(),
            Some("file:///a")
        );
        let ranged = json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":"file:///a","version":2},
            "contentChanges":[{"range":{},"text":"x"}]}});
        assert_eq!(coalesce_key(&ranged), None);
        assert_eq!(
            coalesce_key(&json!({"method":"textDocument/didOpen","params":{}})),
            None
        );
        assert_eq!(coalesce_key(&json!({"id":1,"result":{}})), None);
    }

    /// While the server does not read, repeated changes to one document keep one queued copy (the latest,
    /// behind everything queued before it), and `send` never blocks.
    #[test]
    fn changes_coalesce_while_the_server_does_not_read() {
        let (release, stalled) = mpsc::channel();
        let w = Writer::spawn(Stalled(Mutex::new(stalled)));
        // The first frame is taken by the thread, which then blocks in `write`.
        assert_eq!(
            w.send(&json!({"jsonrpc":"2.0","id":1,"method":"a"})),
            Sent::Queued
        );
        let until = Instant::now() + Duration::from_secs(5);
        while w.queued().0 != 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        let start = Instant::now();
        for v in 0..200 {
            assert_eq!(w.send(&change("file:///a", v, "aaaa")), Sent::Queued);
            assert_eq!(w.send(&change("file:///b", v, "bb")), Sent::Queued);
        }
        assert_eq!(
            w.send(&json!({"jsonrpc":"2.0","id":2,"method":"hover"})),
            Sent::Queued
        );
        assert_eq!(w.send(&change("file:///a", 999, "last")), Sent::Queued);
        assert!(start.elapsed() < Duration::from_secs(1), "send blocked");
        let q = w.out.lock();
        let order: Vec<String> = q
            .items
            .iter()
            .map(|i| String::from_utf8_lossy(&i.frame).into_owned())
            .collect();
        drop(q);
        assert_eq!(order.len(), 3, "{order:#?}");
        assert!(order[0].contains("file:///b") && order[0].contains("\"version\":199"));
        assert!(order[1].contains("hover"));
        assert!(order[2].contains("\"text\":\"last\""));
        release.send(()).expect("release");
    }

    /// Past the bound a message is refused (`Full`) rather than queued or blocked on; a message of any size
    /// is accepted into an empty queue.
    #[test]
    fn a_full_queue_refuses_instead_of_blocking() {
        let (release, stalled) = mpsc::channel();
        let w = Writer::with_limit(Stalled(Mutex::new(stalled)), 1024);
        assert_eq!(w.send(&json!({"id":0})), Sent::Queued);
        let until = Instant::now() + Duration::from_secs(5);
        while w.queued().0 != 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        let big = "x".repeat(4096);
        assert_eq!(
            w.send(&json!({"id":1,"big":big})),
            Sent::Queued,
            "empty queue takes any size"
        );
        assert_eq!(w.send(&json!({"id":2})), Sent::Full);
        release.send(()).expect("release");
        // The blocked write fails (the server is gone): later sends are refused as closed.
        let until = Instant::now() + Duration::from_secs(5);
        while w.send(&json!({"id":3})) != Sent::Closed && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(w.send(&json!({"id":4})), Sent::Closed);
    }

    /// Closing writes what is queued, in order, then ends the thread (dropping the server's stdin).
    #[test]
    fn close_flushes_the_queue_in_order() {
        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("sink").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let w = Writer::spawn(sink.clone());
        for id in 0..3 {
            assert_eq!(w.send(&json!({"id": id})), Sent::Queued);
        }
        drop(w);
        let until = Instant::now() + Duration::from_secs(5);
        let mut got = Vec::new();
        while Instant::now() < until {
            let bytes = sink.0.lock().expect("sink").clone();
            let mut cur = io::Cursor::new(bytes);
            got.clear();
            while let Ok(Some(v)) = super::super::codec::read_frame(&mut cur) {
                got.push(v["id"].clone());
            }
            if got.len() == 3 {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(got, vec![json!(0), json!(1), json!(2)]);
    }
}
