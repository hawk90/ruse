//! The outgoing side of an LSP client (#1930): one writer thread per server drains a bounded queue of
//! framed messages into the server's stdin, so the editor's thread never blocks on the pipe. A server that
//! stops reading fills the pipe; the writer thread then waits inside `write`, the queue grows up to
//! [`WRITE_QUEUE_BYTES`], and past that [`Writer::send`] refuses instead of blocking. Mirrors the PTY's
//! outgoing queue (#1805).
//!
//! A document's whole text is never serialized on the editor's thread (RFC-0044 § 2c, D-085): a `didOpen` or
//! a full `didChange` is queued as a *deferred* item holding the snapshot, and the writer thread builds its
//! frame when it pops it. Ranged `didChange` frames for one generation of a document (from a `didOpen` to
//! its `didClose` or the next queued request, #2318) queue in order up to a cap of `min(text bytes, 1 MiB)`;
//! the next change past it removes them and queues one deferred full text instead. While that item is
//! queued, later changes replace its snapshot in place, so a stalled server holds at most the cap plus one
//! snapshot per document and generation (the queue bound refuses past that). All of it is
//! decided under the queue lock.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ruse_core::DocumentSnapshot;
use serde_json::{json, Value};

use super::sync::{has_lone_cr, view, CrFlag, Offer};
use crate::sched::Pump;

/// The queue's bound: bytes of framed messages waiting for the server to read them. A message that would
/// take the queue past it is refused, unless the queue is empty, so one message of any size (a `didOpen` of a
/// large file) still goes through.
pub(crate) const WRITE_QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// The most bytes of ranged `didChange` frames queued for one document generation (RFC-0044 § 2c), and
/// never more than the document's text.
pub(crate) const RANGED_CAP: usize = 1024 * 1024;

/// How long stopping a server waits for its writer thread to write what is queued (`exit` last) and close
/// its stdin before the exit grace starts (#1016): a server that reads gets `exit` before any signal, and
/// one whose stdin pipe is full (it stopped reading, and would never read `exit`) costs at most this.
pub(crate) const FLUSH_GRACE: Duration = Duration::from_millis(100);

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

/// A document's whole text, serialized by the writer thread when it pops it: a `didOpen` (`language` set)
/// or a full `didChange`.
pub(crate) struct Deferred {
    pub(crate) uri: String,
    pub(crate) version: i64,
    /// The `languageId` of a `didOpen`; `None` for a `didChange`.
    pub(crate) language: Option<&'static str>,
    pub(crate) snap: DocumentSnapshot,
    /// `'endofline'`: the view keeps the final `\n`.
    pub(crate) eol: bool,
    /// Published at pop, before the frame is written; shared with the last-sent record while the item
    /// backs it.
    pub(crate) cr: CrFlag,
}

impl Deferred {
    /// The bytes it pins that nothing else holds: none while it backs the last-sent record (whose snapshot
    /// it is), its text once that record dropped it (an orphan, § 2c).
    fn pinned(&self) -> usize {
        if self.cr.held_elsewhere() {
            0
        } else {
            view(self.snap.bytes(), self.eol).len()
        }
    }

    /// Scan for a lone `\r` and publish it (unless the loop already did, for a queued `didOpen`), then
    /// frame the message.
    fn build(&self) -> Option<Vec<u8>> {
        let text = view(self.snap.bytes(), self.eol);
        if self.cr.lone().is_none() {
            self.cr.publish(has_lone_cr(text));
        }
        let text = String::from_utf8_lossy(text);
        let (method, params) = match self.language {
            Some(lang) => (
                "textDocument/didOpen",
                super::protocol::did_open_params(&self.uri, lang, self.version, &text),
            ),
            None => (
                "textDocument/didChange",
                super::protocol::did_change_params(&self.uri, self.version, &text),
            ),
        };
        let msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        let mut frame = Vec::new();
        super::codec::write_message(&mut frame, &msg).ok()?;
        Some(frame)
    }
}

/// What a queued item is to the document rules of § 2c.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Not about a document's text (a reply, `initialized`).
    Other,
    /// A request: answered against the text queued before it, so it ends every document's generation
    /// (#2318). A later change never replaces or removes a change queued before it.
    Request,
    /// A `didOpen`: starts a generation; never replaced or merged into.
    Open,
    /// A `didClose`: ends a generation.
    Close,
    /// A ranged `didChange` frame.
    Ranged,
    /// A deferred full `didChange`: replaced in place by later changes of its generation.
    Change,
}

enum Body {
    Frame(Vec<u8>),
    Text(Box<Deferred>),
}

/// One queued item: its body, the document it is about and what it is to that document.
struct Queued {
    doc: Option<String>,
    kind: Kind,
    body: Body,
    /// The id of a request whose write is stamped with the server's message count ([`Writer::stamped`],
    /// #2526).
    stamp: Option<i64>,
}

impl Queued {
    fn frame_len(&self) -> usize {
        match &self.body {
            Body::Frame(f) => f.len(),
            Body::Text(_) => 0,
        }
    }

    fn is(&self, uri: &str, kind: Kind) -> bool {
        self.kind == kind && self.doc.as_deref() == Some(uri)
    }
}

#[derive(Default)]
struct OutQueue {
    items: VecDeque<Queued>,
    /// The sum of the queued frames' lengths (a deferred item counts in [`OutQueue::load`] only).
    bytes: usize,
    /// Set by [`Writer::close`]: the thread writes what is queued, then exits (closing the server's stdin).
    closed: bool,
    /// Set by the thread when a write fails: messages are refused from then on.
    broken: bool,
}

impl OutQueue {
    /// The bytes of the deferred items that no longer back a last-sent record (§ 2c).
    fn pinned(&self) -> usize {
        self.items
            .iter()
            .map(|q| match &q.body {
                Body::Text(d) => d.pinned(),
                Body::Frame(_) => 0,
            })
            .sum()
    }

    /// The refusal tally: the queued frames plus the pinned bytes of orphaned deferred items.
    fn load(&self) -> usize {
        self.bytes + self.pinned()
    }

    /// Whether an item of `add` bytes fits once `drop` of the queued items (holding `freed` frame bytes)
    /// are removed: an empty queue takes one item of any size.
    fn fits(&self, add: usize, drop: usize, freed: usize, limit: usize) -> bool {
        self.items.len() == drop || self.load() - freed + add <= limit
    }

    /// Where `uri`'s current generation starts: just after the last queued `didOpen` or `didClose` for it,
    /// or the last queued request of any kind (#2318). Nothing before it is merged into or replaced, so a
    /// full text (a heal) never moves the document past a request the server is to answer against the
    /// changes queued before it.
    fn generation(&self, uri: &str) -> usize {
        self.items
            .iter()
            .rposition(|q| {
                q.kind == Kind::Request || q.is(uri, Kind::Open) || q.is(uri, Kind::Close)
            })
            .map_or(0, |i| i + 1)
    }

    /// Remove `uri`'s queued `didChange` items (ranged frames and deferred full texts) from `from` on.
    fn remove_changes(&mut self, uri: &str, from: usize) {
        let mut i = from;
        while i < self.items.len() {
            if self.items[i].is(uri, Kind::Ranged) || self.items[i].is(uri, Kind::Change) {
                if let Some(q) = self.items.remove(i) {
                    self.bytes -= q.frame_len();
                }
            } else {
                i += 1;
            }
        }
    }

    fn push(&mut self, item: Queued) {
        self.bytes += item.frame_len();
        self.items.push_back(item);
    }

    /// The thread stopped (a write failed, or the lane was cancelled): drop what is queued and refuse
    /// every later message.
    fn break_off(&mut self) {
        self.broken = true;
        self.items.clear();
        self.bytes = 0;
    }

    fn pop(&mut self) -> Option<(Body, Option<i64>)> {
        let item = self.items.pop_front()?;
        self.bytes -= item.frame_len();
        Some((item.body, item.stamp))
    }
}

#[derive(Default)]
struct Outgoing {
    queue: Mutex<OutQueue>,
    /// Signalled when a frame is queued or the queue is closed.
    ready: Condvar,
    /// Deferred texts the writer thread serialized, and their frames' bytes.
    built: AtomicU64,
    built_bytes: AtomicU64,
    /// Set by the thread as it ends, once it has let go of the server's stdin.
    finished: AtomicBool,
    /// The count of messages the server has sent (its ingest lane's, [`crate::sched::LaneRx::counter`]),
    /// read by the thread just before it writes a stamped request (#2526).
    arrived: Option<Arc<AtomicU64>>,
    /// `(request id, count)` for each stamped request written since [`Writer::take_stamps`] last ran.
    stamps: Mutex<Vec<(i64, u64)>>,
    /// Set after a stamp is pushed, before its request is written: [`Writer::take_stamps`] takes the
    /// lock only when it is set (it runs once per message the client takes).
    stamped: AtomicBool,
}

impl Outgoing {
    fn lock(&self) -> MutexGuard<'_, OutQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The handle the client keeps: queues frames for the writer thread. Dropping it closes the queue; the
/// thread is never joined, so a write blocked on a server that does not read cannot hold anything up (it
/// fails once the server is killed).
///
/// The thread also stops when its egress lane's cancel trips (`close_lsp`, #2361): at its next wake (an
/// item queued, or the queue closed), once what is already queued is written, it breaks the queue off and
/// later messages are refused. Nothing queued is dropped by the cancel: `close_lsp` closes the lanes of a
/// server whose stdout reached EOF, which may still run and read its stdin (a server that closes its output
/// and exits once it reads `initialize`). Its owners also stop the client before they close its lanes (or
/// close them only once the server has ended: its exit was seen, or its stdout reached EOF). A server
/// whose stdout reached EOF while it still runs gets no `shutdown` (it cannot answer); a stop's `exit`
/// queued after the thread broke off is refused, and the teardown's `SIGTERM` ends the server.
pub(crate) struct Writer {
    out: Arc<Outgoing>,
    limit: usize,
}

impl Writer {
    /// Start the writer thread for `w` (the server's stdin) on the egress lane's `pump`, with the default
    /// bound and no stamps (a test's).
    #[cfg(test)]
    pub(crate) fn spawn<W: Write + Send + 'static>(w: W, pump: &Pump) -> Writer {
        Self::with_limit(w, WRITE_QUEUE_BYTES, pump)
    }

    /// Start the writer thread for `w` (the server's stdin) on the egress lane's `pump`, with the default
    /// bound, stamping each request queued with [`Writer::stamped`] with the count `arrived` holds when
    /// the request is written (#2526).
    pub(crate) fn spawn_stamping<W: Write + Send + 'static>(
        w: W,
        pump: &Pump,
        arrived: Arc<AtomicU64>,
    ) -> Writer {
        Self::start(w, WRITE_QUEUE_BYTES, pump, Some(arrived))
    }

    #[cfg(test)]
    fn with_limit<W: Write + Send + 'static>(w: W, limit: usize, pump: &Pump) -> Writer {
        Self::start(w, limit, pump, None)
    }

    fn start<W: Write + Send + 'static>(
        mut w: W,
        limit: usize,
        pump: &Pump,
        arrived: Option<Arc<AtomicU64>>,
    ) -> Writer {
        let out = Arc::new(Outgoing {
            arrived,
            ..Outgoing::default()
        });
        let shared = Arc::clone(&out);
        let lane = pump.clone();
        let _thread = pump.spawn("lsp-writer", move || {
            drain(&shared, &lane, &mut w);
            drop(w); // the server's stdin: closed before `finished` says so
            shared.finished.store(true, Ordering::Release);
        });
        #[cfg(test)]
        super::detached::keep(_thread);
        Writer { out, limit }
    }

    /// Frame `msg` and queue it without blocking. A `didOpen` or `didClose` (sent framed: a test's, or the
    /// close of a wiped buffer, #783) ends its document's generation; a `didClose` also drops the generation's queued
    /// `didChange` items, whose text the server is about to drop. A request ends every document's
    /// generation (#2318).
    pub(in crate::lsp) fn send(&self, msg: &Value) -> Sent {
        self.queue(msg, None)
    }

    /// [`Writer::send`] for request `id`, whose write is stamped (#2526): just before the thread writes
    /// it, it records the count of messages the server had sent by then, which [`Writer::take_stamps`]
    /// hands on. A message counted there was written by the server before it could read the request.
    pub(in crate::lsp) fn stamped(&self, msg: &Value, id: i64) -> Sent {
        self.queue(msg, Some(id))
    }

    /// The stamps of the requests written since the last call, `(id, count)`, in write order.
    pub(in crate::lsp) fn take_stamps(&self) -> Vec<(i64, u64)> {
        if !self.out.stamped.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        std::mem::take(
            &mut *self
                .out
                .stamps
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn queue(&self, msg: &Value, stamp: Option<i64>) -> Sent {
        let mut frame = Vec::new();
        if super::codec::write_message(&mut frame, msg).is_err() {
            return Sent::Closed; // not serializable: nothing a server could read
        }
        let doc = msg
            .pointer("/params/textDocument/uri")
            .and_then(Value::as_str)
            .map(String::from);
        let kind = match msg.get("method").and_then(Value::as_str) {
            Some("textDocument/didOpen") if doc.is_some() => Kind::Open,
            Some("textDocument/didClose") if doc.is_some() => Kind::Close,
            Some(_) if msg.get("id").is_some() => Kind::Request,
            _ => Kind::Other,
        };
        let mut q = self.out.lock();
        if q.broken || q.closed {
            return Sent::Closed;
        }
        if kind == Kind::Close {
            if let Some(uri) = doc.as_deref() {
                let from = q.generation(uri);
                q.remove_changes(uri, from);
            }
        }
        if !q.fits(frame.len(), 0, 0, self.limit) {
            return Sent::Full;
        }
        q.push(Queued {
            doc,
            kind,
            body: Body::Frame(frame),
            stamp,
        });
        drop(q);
        self.out.ready.notify_one();
        Sent::Queued
    }

    /// Queue a deferred `didOpen` (`d.language` set): it starts a new generation and is never replaced.
    pub(crate) fn open(&self, d: Deferred) -> Sent {
        let mut q = self.out.lock();
        if q.broken || q.closed {
            return Sent::Closed;
        }
        let item = Queued {
            doc: Some(d.uri.clone()),
            kind: Kind::Open,
            body: Body::Text(Box::new(d)),
            stamp: None,
        };
        // It backs the last-sent record, so it adds nothing to the tally.
        if !q.fits(0, 0, 0, self.limit) {
            return Sent::Full;
        }
        q.push(item);
        drop(q);
        self.out.ready.notify_one();
        Sent::Queued
    }

    /// Offer a `didChange` of `uri` at `version` (§ 2c): `frame` is a ranged change's framed message, `None`
    /// for full text. `snap` and `eol` are the text after it, and `cr` the flag a new deferred item takes.
    ///
    /// - A deferred `didChange` of the generation still queued takes the new text in place (a range is
    ///   discarded: it was computed against an older text than that item's).
    /// - A range is queued while the generation's queued ranged bytes stay within the cap (an empty tally
    ///   takes one of any size); past it, or for full text, the generation's queued `didChange` items are
    ///   removed and one deferred item is queued.
    pub(crate) fn change(
        &self,
        uri: &str,
        version: i64,
        frame: Option<Vec<u8>>,
        snap: DocumentSnapshot,
        eol: bool,
        cr: CrFlag,
    ) -> (Offer, Sent) {
        let mut q = self.out.lock();
        if q.broken || q.closed {
            return (Offer::Refused, Sent::Closed);
        }
        let from = q.generation(uri);
        let ranged = frame.is_some();
        if let Some(item) = q.items.range_mut(from..).find(|i| i.is(uri, Kind::Change)) {
            if let Body::Text(d) = &mut item.body {
                d.snap = snap;
                d.eol = eol;
                d.version = version;
                d.cr.reset();
                let cr = d.cr.share();
                return (
                    Offer::Full {
                        cr,
                        collapsed: ranged,
                    },
                    Sent::Queued,
                );
            }
        }
        let (count, tally) = q
            .items
            .range(from..)
            .filter(|i| i.is(uri, Kind::Ranged))
            .fold((0, 0), |(n, b), i| (n + 1, b + i.frame_len()));
        if let Some(frame) = frame {
            let cap = view(snap.bytes(), eol).len().min(RANGED_CAP);
            if tally == 0 || tally + frame.len() <= cap {
                if !q.fits(frame.len(), 0, 0, self.limit) {
                    return (Offer::Refused, Sent::Full);
                }
                q.push(Queued {
                    doc: Some(uri.to_string()),
                    kind: Kind::Ranged,
                    body: Body::Frame(frame),
                    stamp: None,
                });
                drop(q);
                self.out.ready.notify_one();
                return (Offer::Ranged, Sent::Queued);
            }
        }
        // The deferred item backs the last-sent record: it adds nothing to the tally.
        if !q.fits(0, count, tally, self.limit) {
            return (Offer::Refused, Sent::Full);
        }
        q.remove_changes(uri, from);
        let held = cr.share();
        q.push(Queued {
            doc: Some(uri.to_string()),
            kind: Kind::Change,
            body: Body::Text(Box::new(Deferred {
                uri: uri.to_string(),
                version,
                language: None,
                snap,
                eol,
                cr,
            })),
            stamp: None,
        });
        drop(q);
        self.out.ready.notify_one();
        (
            Offer::Full {
                cr: held,
                collapsed: ranged,
            },
            Sent::Queued,
        )
    }

    /// Close the queue: the thread writes what is already queued, then exits.
    pub(crate) fn close(&self) {
        self.out.lock().closed = true;
        self.out.ready.notify_one();
    }

    /// The thread has ended and closed the server's stdin: everything queued before [`Writer::close`] was
    /// written (or the queue broke off).
    pub(crate) fn finished(&self) -> bool {
        self.out.finished.load(Ordering::Acquire)
    }

    /// The refusal tally: the bytes of frames waiting for the server to read them plus the pinned bytes of
    /// orphaned deferred items (`:checkhealth`).
    pub(crate) fn queued_bytes(&self) -> usize {
        self.out.lock().load()
    }

    /// The pinned bytes of orphaned deferred items (`:checkhealth`).
    pub(crate) fn pinned_bytes(&self) -> usize {
        self.out.lock().pinned()
    }

    /// The deferred texts serialized by the writer thread, and their frames' bytes.
    pub(crate) fn built(&self) -> (u64, u64) {
        (
            self.out.built.load(Ordering::Relaxed),
            self.out.built_bytes.load(Ordering::Relaxed),
        )
    }

    /// The queue broke off: a write failed or the lane was cancelled (a test).
    #[cfg(test)]
    pub(crate) fn broken(&self) -> bool {
        self.out.lock().broken
    }

    /// The items queued and their frame bytes (a test).
    #[cfg(test)]
    pub(crate) fn queued(&self) -> (usize, usize) {
        let q = self.out.lock();
        (q.items.len(), q.bytes)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.close();
    }
}

/// The writer thread's loop: write each item as it comes, until the queue is closed and drained, broken, or
/// its lane cancelled; a failed write breaks the queue off.
fn drain(out: &Outgoing, lane: &Pump, w: &mut impl Write) {
    while let Some((body, stamp)) = next_body(out, lane) {
        let frame = match body {
            Body::Frame(f) => f,
            Body::Text(d) => {
                let Some(f) = d.build() else { continue };
                out.built.fetch_add(1, Ordering::Relaxed);
                out.built_bytes.fetch_add(f.len() as u64, Ordering::Relaxed);
                f
            }
        };
        // A stamped request: the server's message count now, before the server can read it (#2526).
        if let (Some(id), Some(arrived)) = (stamp, &out.arrived) {
            let at = arrived.load(Ordering::SeqCst);
            out.stamps
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((id, at));
            out.stamped.store(true, Ordering::Release);
        }
        if w.write_all(&frame).and_then(|()| w.flush()).is_err() {
            out.lock().break_off();
            return;
        }
    }
}

/// The writer thread's next item: waits while the queue is empty and open; `None` once it is closed and
/// drained, broken, or drained with its lane's cancel tripped (which breaks it off, #2361).
fn next_body(out: &Outgoing, lane: &Pump) -> Option<(Body, Option<i64>)> {
    let mut q = out.lock();
    loop {
        if q.broken {
            return None;
        }
        if let Some(item) = q.pop() {
            return Some(item);
        }
        if lane.cancelled() {
            q.break_off();
            return None;
        }
        if q.closed {
            return None;
        }
        q = out.ready.wait(q).unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests;
