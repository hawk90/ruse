use super::*;
use ruse_core::{Document, DocumentId};
use serde_json::json;
use std::io;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// A deadline for waiting on the writer thread, never a measure of its speed.
const HANG_GUARD: Duration = Duration::from_secs(60);

fn snapshot(text: &str) -> DocumentSnapshot {
    Document::new(DocumentId::FIRST, text).snapshot()
}

/// A ranged `didChange` frame inserting `text` at the start of `uri`.
fn range_frame(uri: &str, version: i64, text: &str) -> Vec<u8> {
    let msg = json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":
        super::super::protocol::did_change_range_params(uri, version, (0, 0), (0, 0), text)});
    let mut f = Vec::new();
    super::super::codec::write_message(&mut f, &msg).unwrap();
    f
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

/// A server that reads nothing until the test opens the gate, then everything, into `sink`.
struct Gate {
    open: Mutex<mpsc::Receiver<()>>,
    opened: bool,
    sink: Arc<Mutex<Vec<u8>>>,
}

impl Write for Gate {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.opened {
            let _ = self.open.lock().expect("gate").recv();
            self.opened = true;
        }
        self.sink.lock().expect("sink").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer whose thread has taken a first frame and blocks writing it; the sender releases it.
fn stalled(limit: usize) -> (Writer, mpsc::Sender<()>) {
    let (release, rx) = mpsc::channel();
    let w = Writer::with_limit(Stalled(Mutex::new(rx)), limit, &Pump::detached());
    assert_eq!(
        w.send(&json!({"jsonrpc":"2.0","id":0,"method":"a"})),
        Sent::Queued
    );
    drained(&w);
    (w, release)
}

/// A gated writer whose thread blocks on a first frame; the sender opens the gate.
fn gated(limit: usize) -> (Writer, mpsc::Sender<()>, Arc<Mutex<Vec<u8>>>) {
    let (open, rx) = mpsc::channel();
    let sink = Arc::new(Mutex::new(Vec::new()));
    let w = Writer::with_limit(
        Gate {
            open: Mutex::new(rx),
            opened: false,
            sink: Arc::clone(&sink),
        },
        limit,
        &Pump::detached(),
    );
    assert_eq!(
        w.send(&json!({"jsonrpc":"2.0","id":0,"method":"a"})),
        Sent::Queued
    );
    drained(&w);
    (w, open, sink)
}

/// Wait until the thread has popped everything queued.
fn drained(w: &Writer) {
    let until = Instant::now() + HANG_GUARD;
    while w.queued().0 != 0 {
        assert!(Instant::now() < until, "the writer never popped");
        thread::sleep(Duration::from_millis(1));
    }
}

/// The queue as `(uri, kind, version)`: a frame's version is read back from it.
fn order(w: &Writer) -> Vec<(String, Kind, i64)> {
    let q = w.out.lock();
    q.items
        .iter()
        .map(|i| {
            let version = match &i.body {
                Body::Text(d) => d.version,
                Body::Frame(f) => {
                    let text = String::from_utf8_lossy(f);
                    let body = &text[text.find('{').unwrap_or(0)..];
                    serde_json::from_str::<Value>(body)
                        .ok()
                        .and_then(|v| v.pointer("/params/textDocument/version")?.as_i64())
                        .unwrap_or(0)
                }
            };
            (i.doc.clone().unwrap_or_default(), i.kind, version)
        })
        .collect()
}

/// The text of the queued deferred item for `uri`.
fn deferred_text(w: &Writer, uri: &str) -> Option<String> {
    let q = w.out.lock();
    q.items.iter().find_map(|i| match &i.body {
        Body::Text(d) if d.uri == uri => Some(String::from_utf8_lossy(d.snap.bytes()).into_owned()),
        _ => None,
    })
}

fn full(w: &Writer, uri: &str, version: i64, text: &str) -> (Offer, Sent) {
    w.change(uri, version, None, snapshot(text), true, CrFlag::unknown())
}

fn range(w: &Writer, uri: &str, version: i64, text: &str, after: &str) -> (Offer, Sent) {
    w.change(
        uri,
        version,
        Some(range_frame(uri, version, text)),
        snapshot(after),
        true,
        CrFlag::unknown(),
    )
}

/// § 2c: ranged frames queue in order up to the cap; the change past it removes them and queues one
/// deferred full text of the newest snapshot; later changes replace that item (each handing back its flag
/// for the last-sent record) rather than adding one; another document's frames are untouched.
#[test]
fn ranged_frames_collapse_past_the_cap_and_then_replace() {
    let (w, release) = stalled(WRITE_QUEUE_BYTES);
    let one = range_frame("file:///a", 2, "y").len();
    let doc = "x".repeat(4 * one); // the cap: four frames
    let big = "b".repeat(RANGED_CAP * 2);
    let mut v = 2;
    while v < 6 {
        assert!(matches!(
            range(&w, "file:///a", v, "y", &doc).0,
            Offer::Ranged
        ));
        assert!(matches!(
            range(&w, "file:///b", v, "y", &big).0,
            Offer::Ranged
        ));
        v += 1;
    }
    let ranged = order(&w).iter().filter(|(u, ..)| u == "file:///a").count();
    assert_eq!(ranged, 4);
    let versions: Vec<i64> = order(&w)
        .iter()
        .filter(|(u, ..)| u == "file:///a")
        .map(|(_, _, v)| *v)
        .collect();
    assert!(
        versions.windows(2).all(|p| p[0] < p[1]),
        "in order: {versions:?}"
    );

    // Past the cap: one deferred item, built from this change's snapshot.
    let (offer, _) = range(&w, "file:///a", v, "z", "newest");
    let Offer::Full {
        cr,
        collapsed: true,
    } = offer
    else {
        panic!("{offer:?}")
    };
    let a: Vec<_> = order(&w)
        .into_iter()
        .filter(|(u, ..)| u == "file:///a")
        .collect();
    assert_eq!(a, vec![("file:///a".to_string(), Kind::Change, v)]);
    assert_eq!(deferred_text(&w, "file:///a").as_deref(), Some("newest"));
    assert_eq!(w.pinned_bytes(), 0, "it backs the last-sent record");

    // Replaced in place, not duplicated; the flag handed back is the item's.
    let (offer, _) = range(&w, "file:///a", v + 1, "q", "newer");
    let Offer::Full {
        cr: again,
        collapsed: true,
    } = offer
    else {
        panic!("{offer:?}")
    };
    drop(cr);
    assert_eq!(w.pinned_bytes(), 0, "the new record holds the item's flag");
    drop(again);
    assert_eq!(w.pinned_bytes(), "newer".len(), "an orphan pins its text");
    let a: Vec<_> = order(&w)
        .into_iter()
        .filter(|(u, ..)| u == "file:///a")
        .collect();
    assert_eq!(a, vec![("file:///a".to_string(), Kind::Change, v + 1)]);
    assert_eq!(deferred_text(&w, "file:///a").as_deref(), Some("newer"));
    assert!(
        order(&w).iter().filter(|(u, ..)| u == "file:///b").count() > 1,
        "b untouched"
    );
    release.send(()).ok();
}

/// § 2c Full cases: a full change with ranged frames queued removes them and queues one deferred item at
/// its version; with a deferred item queued it replaces it. Versions only rise.
#[test]
fn a_full_change_replaces_or_supersedes_the_queued_changes() {
    let (w, release) = stalled(WRITE_QUEUE_BYTES);
    let doc = "d".repeat(4096);
    assert!(matches!(
        range(&w, "file:///a", 2, "y", &doc).0,
        Offer::Ranged
    ));
    assert!(matches!(
        range(&w, "file:///a", 3, "y", &doc).0,
        Offer::Ranged
    ));
    let (offer, _) = full(&w, "file:///a", 4, "healed");
    assert!(
        matches!(
            offer,
            Offer::Full {
                collapsed: false,
                ..
            }
        ),
        "{offer:?}"
    );
    assert_eq!(order(&w), vec![("file:///a".to_string(), Kind::Change, 4)]);
    let (offer, _) = full(&w, "file:///a", 5, "again");
    assert!(matches!(offer, Offer::Full { .. }));
    assert_eq!(order(&w), vec![("file:///a".to_string(), Kind::Change, 5)]);
    release.send(()).ok();
}

/// #2318: a queued request ends every document's generation. A heal's full text after it neither removes
/// the ranged changes queued before it nor replaces a deferred text queued before it, so the server answers
/// the request against the text those changes give; later changes merge behind the request only.
#[test]
fn a_change_never_jumps_ahead_of_a_queued_request() {
    let (w, release) = stalled(WRITE_QUEUE_BYTES);
    let doc = "d".repeat(4096);
    assert!(matches!(
        range(&w, "file:///a", 2, "y", &doc).0,
        Offer::Ranged
    ));
    assert!(matches!(
        range(&w, "file:///b", 2, "y", &doc).0,
        Offer::Ranged
    ));
    assert_eq!(
        w.send(&json!({"jsonrpc":"2.0","id":5,"method":"workspace/executeCommand"})),
        Sent::Queued
    );
    // A heal at an unchanged revision: full text behind the request; the ranged change stays ahead of it.
    let (offer, _) = full(&w, "file:///a", 3, "healed");
    assert!(matches!(offer, Offer::Full { .. }), "{offer:?}");
    // b's next range starts a new tally behind the request.
    assert!(matches!(
        range(&w, "file:///b", 3, "y", &doc).0,
        Offer::Ranged
    ));
    let a = |v| ("file:///a".to_string(), Kind::Ranged, v);
    let b = |v| ("file:///b".to_string(), Kind::Ranged, v);
    assert_eq!(
        order(&w),
        vec![
            a(2),
            b(2),
            (String::new(), Kind::Request, 0),
            ("file:///a".to_string(), Kind::Change, 3),
            b(3),
        ]
    );
    // A deferred text queued before a second request is not replaced by a change after it.
    assert_eq!(
        w.send(&json!({"jsonrpc":"2.0","id":6,"method":"textDocument/formatting"})),
        Sent::Queued
    );
    let (offer, _) = full(&w, "file:///a", 4, "again");
    assert!(matches!(offer, Offer::Full { .. }));
    let kinds: Vec<(Kind, i64)> = order(&w)
        .into_iter()
        .filter(|(u, ..)| u == "file:///a" || u.is_empty())
        .map(|(_, k, v)| (k, v))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (Kind::Ranged, 2),
            (Kind::Request, 0),
            (Kind::Change, 3),
            (Kind::Request, 0),
            (Kind::Change, 4),
        ]
    );
    // A notification (here a reply-less `$/cancelRequest`) is no barrier.
    w.send(&json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":6}}));
    full(&w, "file:///a", 5, "third");
    assert_eq!(
        order(&w).last(),
        Some(&(String::new(), Kind::Other, 0)),
        "replaced in place ahead of the notification"
    );
    release.send(()).ok();
}

/// § 2c scope: a queued `didOpen` or `didClose` ends merging into what precedes it. A `didClose` drops the
/// generation's queued `didChange` items; a deferred `didOpen` is never replaced; a change after a reopen
/// starts a new tally behind the `didOpen` and never rewrites an item before it.
#[test]
fn merging_never_crosses_a_close_or_an_open() {
    let (w, release) = stalled(WRITE_QUEUE_BYTES);
    let open = |version: i64| Deferred {
        uri: "file:///a".into(),
        version,
        language: Some("rust"),
        snap: snapshot("opened"),
        eol: true,
        cr: CrFlag::unknown(),
    };
    let flag = CrFlag::unknown();
    let mut d = open(1);
    d.cr = flag.share();
    assert_eq!(w.open(d), Sent::Queued);
    let (offer, _) = full(&w, "file:///a", 2, "changed");
    assert!(
        matches!(offer, Offer::Full { .. }),
        "behind the didOpen, not into it"
    );
    assert_eq!(
        order(&w),
        vec![
            ("file:///a".to_string(), Kind::Open, 1),
            ("file:///a".to_string(), Kind::Change, 2)
        ]
    );
    assert!(matches!(
        range(&w, "file:///a", 3, "y", "doc").0,
        Offer::Full { .. }
    ));
    assert_eq!(order(&w).len(), 2, "the deferred change took it");

    // A didClose drops the generation's didChange items; the deferred didOpen stays.
    let close = json!({"jsonrpc":"2.0","method":"textDocument/didClose",
        "params":{"textDocument":{"uri":"file:///a"}}});
    assert_eq!(w.send(&close), Sent::Queued);
    assert_eq!(
        order(&w),
        vec![
            ("file:///a".to_string(), Kind::Open, 1),
            ("file:///a".to_string(), Kind::Close, 0)
        ]
    );
    // Reopened: changes queue behind the new didOpen in a new tally; nothing before it is rewritten.
    assert_eq!(w.open(open(1)), Sent::Queued);
    assert!(matches!(
        range(&w, "file:///a", 2, "y", &"d".repeat(4096)).0,
        Offer::Ranged
    ));
    let (offer, _) = full(&w, "file:///a", 3, "full");
    assert!(matches!(offer, Offer::Full { .. }));
    let kinds: Vec<Kind> = order(&w).iter().map(|(_, k, _)| *k).collect();
    assert_eq!(
        kinds,
        vec![Kind::Open, Kind::Close, Kind::Open, Kind::Change]
    );
    drop(flag);
    release.send(()).ok();
}

/// R3: a deferred item's lone-`\r` flag is published when the writer pops it, before its bytes are
/// written (here the write never completes).
#[test]
fn the_lone_cr_flag_is_published_at_pop() {
    let (w, open, sink) = gated(WRITE_QUEUE_BYTES);
    let Offer::Full { cr, .. } = full(&w, "file:///a", 2, "a\rb").0 else {
        panic!()
    };
    let Offer::Full { cr: clear, .. } = full(&w, "file:///b", 2, "a\r\nb").0 else {
        panic!()
    };
    assert_eq!(cr.lone(), None, "unknown while queued");
    open.send(()).ok();
    drained(&w);
    let until = Instant::now() + HANG_GUARD;
    while clear.lone().is_none() {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!((cr.lone(), clear.lone()), (Some(true), Some(false)));
    let until = Instant::now() + HANG_GUARD;
    while w.built().0 < 2 {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    let written = String::from_utf8_lossy(&sink.lock().unwrap()).into_owned();
    assert!(written.contains(r#""text":"a\rb""#), "{written}");
}

/// § 2c lane accounting: the deferred item backing the last-sent record counts 0, so a collapse of a text
/// past the bound is accepted while other frames are queued. Once orphaned (its record dropped) it counts
/// its text, and a later send past the bound is refused (the client degrades, D-079). Re-backed by a
/// replacement, or popped, it leaves the tally where it was.
#[test]
fn a_deferred_item_counts_only_once_orphaned() {
    let (w, open, _sink) = gated(1024);
    assert_eq!(w.send(&json!({"id":1,"pad":"x".repeat(512)})), Sent::Queued);
    let before = w.queued_bytes();
    let big = "y".repeat(4096); // past the 1 KiB bound
    let (offer, sent) = full(&w, "file:///a", 2, &big);
    assert_eq!(sent, Sent::Queued, "a backing item counts 0");
    let Offer::Full { cr, .. } = offer else {
        panic!()
    };
    assert_eq!(w.queued_bytes(), before);

    // Orphaned: its bytes count, and the next send past the bound is refused.
    drop(cr);
    assert_eq!(w.queued_bytes(), before + big.len());
    assert_eq!(w.pinned_bytes(), big.len());
    assert_eq!(w.send(&json!({"id":2})), Sent::Full);

    // Re-backed by a replacement: back to where it was.
    let Offer::Full { cr, .. } = full(&w, "file:///a", 3, &big).0 else {
        panic!()
    };
    assert_eq!(w.queued_bytes(), before);
    drop(cr);
    // Popped (the server reads again): nothing is left counted.
    open.send(()).ok();
    drained(&w);
    assert_eq!(w.queued_bytes(), 0);
    assert_eq!(w.pinned_bytes(), 0);
}

/// Past the bound a message is refused (`Full`) rather than queued or blocked on; a message of any size
/// is accepted into an empty queue.
#[test]
fn a_full_queue_refuses_instead_of_blocking() {
    let (w, release) = stalled(1024);
    let big = "x".repeat(4096);
    assert_eq!(
        w.send(&json!({"id":1,"big":big})),
        Sent::Queued,
        "empty queue takes any size"
    );
    assert_eq!(w.send(&json!({"id":2})), Sent::Full);
    release.send(()).expect("release");
    // The blocked write fails (the server is gone): later sends are refused as closed.
    let until = Instant::now() + HANG_GUARD;
    while w.send(&json!({"id":3})) != Sent::Closed && Instant::now() < until {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(w.send(&json!({"id":4})), Sent::Closed);
}

/// While the server does not read (the writer thread blocked in `write`), repeated full changes are each
/// taken (`send` returns rather than waiting on the server) and keep one queued text per document.
#[test]
fn full_changes_keep_one_text_per_document_while_the_server_does_not_read() {
    let (w, release) = stalled(WRITE_QUEUE_BYTES);
    let mut flags = Vec::new();
    for v in 2..200 {
        let (offer, sent) = full(&w, "file:///a", v, "aaaa");
        assert_eq!(sent, Sent::Queued);
        let Offer::Full { cr, .. } = offer else {
            panic!()
        };
        flags.push(cr);
        let Offer::Full { cr, .. } = full(&w, "file:///b", v, "bb").0 else {
            panic!()
        };
        flags.push(cr);
    }
    assert_eq!(
        order(&w),
        vec![
            ("file:///a".to_string(), Kind::Change, 199),
            ("file:///b".to_string(), Kind::Change, 199)
        ]
    );
    release.send(()).expect("release");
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
    let w = Writer::spawn(sink.clone(), &Pump::detached());
    for id in 0..3 {
        assert_eq!(w.send(&json!({"id": id})), Sent::Queued);
    }
    drop(w);
    let until = Instant::now() + HANG_GUARD;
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

/// #2361: closing the server's lanes (`close_lsp`) with the client still holding its writer ends the
/// writer thread at its next wake, once what is queued is written (a server whose stdout reached EOF may
/// still read it): both frames go out, every later message is refused, and the thread lets go of the
/// server's stdin.
#[test]
fn a_cancelled_lane_ends_the_writer_thread() {
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    let pump = sched.pump();
    sched.register_lsp("cancel-test", &pump);
    let (open, rx) = mpsc::channel();
    let sink = Arc::new(Mutex::new(Vec::new()));
    let gate = Gate {
        open: Mutex::new(rx),
        opened: false,
        sink: Arc::clone(&sink),
    };
    let w = Writer::with_limit(gate, WRITE_QUEUE_BYTES, &pump);
    assert_eq!(w.send(&json!({"id": 0})), Sent::Queued);
    drained(&w); // the thread holds frame 0, blocked at the gate
    assert_eq!(w.send(&json!({"id": 1})), Sent::Queued);
    assert_eq!(sched.close_lsp("cancel-test"), 2, "both lanes closed");
    open.send(()).expect("open the gate");
    // The thread ends with the writer still alive, having dropped the gate (the server's stdin).
    let until = Instant::now() + HANG_GUARD;
    while !w.finished() {
        assert!(Instant::now() < until, "the writer thread never ended");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(w.broken(), "the thread broke the queue off as it ended");
    assert_eq!(
        Arc::strong_count(&sink),
        1,
        "the thread let go of the server's stdin"
    );
    assert_eq!(w.send(&json!({"id": 2})), Sent::Closed);
    let bytes = sink.lock().expect("sink").clone();
    let mut cur = io::Cursor::new(bytes);
    let mut got = Vec::new();
    while let Ok(Some(v)) = super::super::codec::read_frame(&mut cur) {
        got.push(v["id"].clone());
    }
    assert_eq!(got, vec![json!(0), json!(1)], "what was queued went out");
}
