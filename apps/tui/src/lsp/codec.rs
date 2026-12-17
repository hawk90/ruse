//! LSP JSON-RPC framing (F-014): messages are `Content-Length: N\r\n\r\n` followed by an `N`-byte JSON body.
//! [`spawn_reader`] parses frames off the server's stdout on a dedicated thread (mirroring `pty::spawn_reader`)
//! and queues each parsed message in the server's scheduler lane (`crate::sched`, RFC-0038);
//! [`write_message`] frames an outgoing message.

use std::io::{self, BufRead, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use serde_json::Value;

use crate::sched::LaneTx;

/// Frame and write one JSON-RPC message.
pub(in crate::lsp) fn write_message<W: Write>(w: &mut W, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    write!(w, "Content-Length: {}\r\n\r\n", body.len())?;
    w.write_all(&body)?;
    w.flush()
}

/// The largest LSP message body the client will buffer. LSP has no protocol-level cap and no ruse contract
/// pins one (the 4 MiB `CONTRACT-REMOTE` budget is for the client↔agent wire, not language servers, whose
/// legitimate replies — big completion lists, whole-file diagnostics — can run to several MiB), so this is a
/// generous memory-safety bound: it stops a server's `Content-Length` from requesting an arbitrary allocation.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// The longest header line accepted (`Content-Length: <digits>\r\n` needs ~40); bounds a newline-less stream.
const MAX_HEADER_LINE: u64 = 1024;

/// An `InvalidData` framing error: the stream cannot be resynchronised past it, so the reader stops.
fn framing_error(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Read one header block (lines up to a blank line) and return its `Content-Length`. Shared by both
/// `Content-Length` framings (this LSP codec and `remote::protocol`); each caller applies its own over-limit
/// policy to the returned length. Header names are matched case-insensitively, as base-protocol headers are.
///
/// `Ok(None)` at EOF, also when EOF cuts a header line short (a stream that ends inside its last header line
/// ended, it did not send a malformed message, #2367). A header line over 1 KiB, a `Content-Length` that is not a non-negative integer, or a
/// block with no `Content-Length` is an `InvalidData` framing error: without a length the body cannot be
/// skipped, so every later frame would be misread.
pub(crate) fn read_headers<R: BufRead>(r: &mut R) -> io::Result<Option<usize>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = r.by_ref().take(MAX_HEADER_LINE).read_line(&mut line)?;
        if n == 0 {
            return Ok(None); // EOF
        }
        if !line.ends_with('\n') {
            if n as u64 == MAX_HEADER_LINE {
                return Err(framing_error(format!(
                    "frame header line exceeds {MAX_HEADER_LINE} bytes"
                )));
            }
            return Ok(None); // EOF inside the line
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break; // end of the header block
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            continue; // not a `Name: value` line; ignored like an unknown header
        };
        if name.trim().eq_ignore_ascii_case("Content-Length") {
            let value = value.trim();
            let parsed = value
                .parse::<usize>()
                .map_err(|_| framing_error(format!("invalid Content-Length {value:?}")))?;
            len = Some(parsed);
        }
    }
    len.map(Some)
        .ok_or_else(|| framing_error("frame header block has no Content-Length".into()))
}

/// One frame as [`read_sized_frame`] read it.
#[derive(Debug, PartialEq)]
enum Frame {
    /// A JSON body.
    Message(Value),
    /// A body over [`MAX_FRAME_BYTES`], drained unread (logged as `lsp.frame_dropped`).
    Dropped,
    /// A body that is not JSON, consumed (#2367).
    Unparsed,
}

/// Read one frame: parse `Content-Length` from the header block ([`read_headers`]), then that many body bytes.
/// Returns `Ok(None)` at EOF. A missing or unparsable `Content-Length` (or a header line over 1 KiB) is an
/// `InvalidData` error, and the reader thread ends: the server sent a malformed message (#2367). A body over
/// [`MAX_FRAME_BYTES`] is DRAINED (streamed to a sink, never allocated) and yields `Value::Null`, so one
/// oversized reply is dropped without desyncing the stream; a body that is not JSON also yields `Value::Null`
/// (its bytes were consumed, so the stream stays in sync).
#[cfg(any(test, fuzzing))]
pub(crate) fn read_frame<R: BufRead>(r: &mut R) -> io::Result<Option<Value>> {
    Ok(read_sized_frame(r)?.map(|(f, _)| match f {
        Frame::Message(v) => v,
        Frame::Dropped | Frame::Unparsed => Value::Null,
    }))
}

/// [`read_frame`] with the frame's `Content-Length`, which the reader's lane counts (RFC-0038 B4).
fn read_sized_frame<R: BufRead>(r: &mut R) -> io::Result<Option<(Frame, usize)>> {
    let Some(len) = read_headers(r)? else {
        return Ok(None); // EOF
    };
    if len > MAX_FRAME_BYTES {
        crate::log::lsp_frame_dropped(len, MAX_FRAME_BYTES);
        let want = len as u64;
        if io::copy(&mut r.by_ref().take(want), &mut io::sink())? < want {
            return Ok(None); // EOF inside the oversized body
        }
        return Ok(Some((Frame::Dropped, len)));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let frame = serde_json::from_slice(&buf).map_or(Frame::Unparsed, Frame::Message);
    Ok(Some((frame, len)))
}

/// How a server's reader thread ended, shared with its client (#2213, #2367): `ended` once the thread is
/// done, so every message the server wrote is in the lane; `malformed` when it stopped at a framing error,
/// set before `ended`.
#[derive(Debug, Default)]
pub(crate) struct ReaderEnd {
    ended: AtomicBool,
    malformed: AtomicBool,
}

impl ReaderEnd {
    /// The reader thread ended.
    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// The reader thread ended at a framing error: the server sent a malformed message.
    pub(crate) fn malformed(&self) -> bool {
        self.ended() && self.malformed.load(Ordering::Relaxed)
    }
}

/// Read frames off `r` on a dedicated thread, queueing each parsed message in the server's ingest lane `tx`
/// (RFC-0038 B4: bounded by frame bytes, `NeverDrop`), which wakes the loop. Ends on EOF (server exit), an
/// I/O error, a framing error (`end.malformed`, #2367), or once the loop's half of the lane is gone; the end
/// wakes the loop too, so its next pass looks at the server. `end` is set at the end BEFORE that wake
/// (#2213): a pass the wake causes, or one already past the wake flag's clear, sees it set.
pub(crate) fn spawn_reader<R: BufRead + Send + 'static>(
    r: R,
    tx: LaneTx<Value>,
    end: Arc<ReaderEnd>,
) -> JoinHandle<()> {
    let pump = tx.pump().clone();
    pump.spawn("lsp-reader", move || {
        if forward_frames(r, &tx) {
            end.malformed.store(true, Ordering::Relaxed);
        }
        end.ended.store(true, Ordering::Release);
        tx.wake();
    })
}

/// The body of the [`spawn_reader`] thread: forward frames until EOF, an error, or a dropped receiver. A
/// full lane holds it (the server's stdout pipe then fills and the server waits); nothing is dropped. A
/// body that is not JSON is skipped and logged as `lsp.frame_unparsed` (its length and how many so far, at
/// the 1st, 2nd, 4th, 8th … of this reader, so a server that keeps sending them cannot flood the log).
/// Whether it stopped at a framing error.
fn forward_frames<R: BufRead>(mut r: R, tx: &LaneTx<Value>) -> bool {
    let mut unparsed: u64 = 0;
    loop {
        match read_sized_frame(&mut r) {
            Ok(Some((Frame::Message(v), len))) => {
                if !v.is_null() && tx.send(v, len).is_err() {
                    return false; // receiver dropped
                }
            }
            Ok(Some((Frame::Dropped, _))) => {}
            Ok(Some((Frame::Unparsed, len))) => {
                unparsed += 1;
                if unparsed.is_power_of_two() {
                    crate::log::lsp_frame_unparsed(len, unparsed);
                }
            }
            Ok(None) => return false, // EOF
            Err(e) => return e.kind() == io::ErrorKind::InvalidData,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn write_then_read_round_trips() {
        let msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"x":42}});
        let mut buf = Vec::new();
        write_message(&mut buf, &msg).unwrap();
        // The header is present and the body follows a blank line.
        assert!(buf.starts_with(b"Content-Length: "));
        let mut cur = Cursor::new(buf);
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), msg);
        assert!(read_frame(&mut cur).unwrap().is_none()); // EOF after the one frame
    }

    #[test]
    fn reads_two_back_to_back_frames() {
        let a = json!({"a":1});
        let b = json!({"b":2});
        let mut buf = Vec::new();
        write_message(&mut buf, &a).unwrap();
        write_message(&mut buf, &b).unwrap();
        let mut cur = Cursor::new(buf);
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), a);
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), b);
        assert!(read_frame(&mut cur).unwrap().is_none());
    }

    /// Regression: a server-declared `Content-Length` over the limit is never allocated. The oversized body
    /// is drained and skipped (`Null`), and the NEXT frame still parses — the stream stays in sync. A
    /// `usize::MAX` length with no body behind it simply reaches EOF.
    #[test]
    fn oversized_frame_is_skipped_without_allocating() {
        let big = MAX_FRAME_BYTES + 1;
        let mut buf = format!("Content-Length: {big}\r\n\r\n").into_bytes();
        buf.resize(buf.len() + big, b' ');
        let after = json!({"after": true});
        write_message(&mut buf, &after).unwrap();
        let mut cur = Cursor::new(buf);
        assert_eq!(read_frame(&mut cur).unwrap(), Some(Value::Null));
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), after);

        let mut cur = Cursor::new(format!("Content-Length: {}\r\n\r\n", usize::MAX).into_bytes());
        assert!(read_frame(&mut cur).unwrap().is_none());
    }

    /// A newline-less header stream is capped (an error), not buffered without bound.
    #[test]
    fn overlong_header_line_is_rejected() {
        let mut cur = Cursor::new(vec![b'a'; 64 * 1024]);
        assert_eq!(
            read_frame(&mut cur).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    /// A `Content-Length` that is not a number is a framing error, not a skipped frame: the reader cannot
    /// know where the body ends, so it must not go on to misread the body as the next header block.
    #[test]
    fn unparsable_content_length_is_a_framing_error() {
        for bad in ["abc", "-1", "", "12x"] {
            let mut buf = format!("Content-Length: {bad}\r\n\r\n{{\"a\":1}}").into_bytes();
            write_message(&mut buf, &json!({"b": 2})).unwrap();
            let err = read_frame(&mut Cursor::new(buf)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
    }

    /// A header line that EOF cuts short is the end of the stream, not a malformed message (#2367): the
    /// reader's end is then the server's exit, not a framing error.
    #[test]
    fn a_header_line_cut_by_eof_is_the_end() {
        for bytes in [
            &b"Content-Length: "[..],
            b"Content-Length: 12",
            b"Content-Le",
        ] {
            assert!(read_frame(&mut Cursor::new(bytes.to_vec()))
                .unwrap()
                .is_none());
        }
        let (tx, _rx) = crate::sched::byte_lane(1024, crate::sched::Pump::detached());
        assert!(!forward_frames(
            Cursor::new(b"Content-Length: ".to_vec()),
            &tx
        ));
    }

    /// A header block with no `Content-Length` at all is also a framing error.
    #[test]
    fn missing_content_length_is_a_framing_error() {
        let mut cur = Cursor::new(b"Content-Type: x\r\n\r\n{}".to_vec());
        assert_eq!(
            read_frame(&mut cur).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    /// Header names are case-insensitive: a lowercase `content-length` frames normally, next to other
    /// headers in any order.
    #[test]
    fn header_names_are_case_insensitive() {
        let mut buf =
            b"content-type: application/vscode-jsonrpc\r\ncontent-length: 7\r\n\r\n{\"a\":1}"
                .to_vec();
        buf.extend_from_slice(b"CONTENT-LENGTH:7\r\n\r\n{\"b\":2}");
        let mut cur = Cursor::new(buf);
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), json!({"a": 1}));
        assert_eq!(read_frame(&mut cur).unwrap().unwrap(), json!({"b": 2}));
        assert!(read_frame(&mut cur).unwrap().is_none());
    }

    /// The reader thread stops at a framing error instead of forwarding later frames misread, and says it
    /// did (#2367); EOF is not one. The client's owner logs it (`lsp.frame_error`), not the thread.
    #[test]
    fn reader_thread_ends_at_a_framing_error() {
        let mut buf = b"Content-Length: abc\r\n\r\n{\"a\":1}".to_vec();
        write_message(&mut buf, &json!({"after": 1})).unwrap();
        let (tx, rx) = crate::sched::byte_lane(1024, crate::sched::Pump::detached());
        assert!(forward_frames(Cursor::new(buf), &tx), "a framing error");
        assert!(rx.try_recv().is_none());
        let mut buf = Vec::new();
        write_message(&mut buf, &json!({"a": 1})).unwrap();
        assert!(!forward_frames(Cursor::new(buf), &tx), "EOF");
        assert!(rx.try_recv().is_some());
    }

    /// `ReaderEnd` (#2367): the spawned reader marks the end, and a malformed one, before its wake.
    #[test]
    fn the_reader_end_says_whether_the_stream_was_malformed() {
        for (bytes, malformed) in [
            (b"Content-Length: abc\r\n\r\n".to_vec(), true),
            (b"Content-Length: 2\r\n\r\n{}".to_vec(), false),
        ] {
            let (tx, _rx) = crate::sched::byte_lane(1024, crate::sched::Pump::detached());
            let end = Arc::new(ReaderEnd::default());
            assert!(!end.ended() && !end.malformed());
            spawn_reader(Cursor::new(bytes), tx, Arc::clone(&end))
                .join()
                .unwrap();
            assert!(end.ended());
            assert_eq!(end.malformed(), malformed);
        }
    }

    /// A body that is not JSON is skipped, the stream stays in sync, and it is logged as
    /// `lsp.frame_unparsed` with its length and never its bytes, at the 1st, 2nd and 4th of five (#2367).
    #[test]
    fn an_unparsable_body_is_logged_and_skipped() {
        let mut buf = Vec::new();
        for _ in 0..5 {
            buf.extend_from_slice(b"Content-Length: 11\r\n\r\nnot-json-xy");
        }
        write_message(&mut buf, &json!({"after": 1})).unwrap();
        let (tx, rx) = crate::sched::byte_lane(1024, crate::sched::Pump::detached());
        let lines = crate::log::tests::Capture::run(|| {
            assert!(!forward_frames(Cursor::new(buf), &tx));
        });
        assert_eq!(rx.try_recv(), Some(json!({"after": 1})));
        let unparsed: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("lsp.frame_unparsed"))
            .collect();
        assert_eq!(unparsed.len(), 3, "{lines:#?}");
        assert!(
            unparsed.iter().all(|l| l.contains("len=11")),
            "{unparsed:#?}"
        );
        assert!(unparsed[2].contains("count=4"), "{unparsed:#?}");
        assert!(!lines.join("\n").contains("not-json"));
    }

    /// How long a test waits for the reader thread before it calls the wait a hang. Only a deadline: no
    /// assertion depends on how fast the thread is (#2297).
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

    /// A reader held on a full lane (RFC-0038 B4) waits on the lane, not on its input, so closing the loop's
    /// half (as `LspClient`'s `Drop` does before its bounded join) must end it.
    #[test]
    fn closing_a_full_lane_ends_its_blocked_reader() {
        let mut buf = Vec::new();
        for i in 0..8 {
            write_message(&mut buf, &json!({"n": i, "pad": "x".repeat(64)})).unwrap();
        }
        let (tx, rx) = crate::sched::byte_lane(100, crate::sched::Pump::detached());
        let reader = spawn_reader(Cursor::new(buf), tx, Arc::default());
        let until = std::time::Instant::now() + HANG_GUARD;
        while rx.queued_bytes() == 0 {
            assert!(std::time::Instant::now() < until, "nothing was queued");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Held by construction: the 8 frames are far past the 100-byte lane, which nothing drains, so the
        // reader cannot finish before the close (no wait is needed to show it, #2297).
        assert!(!reader.is_finished(), "the reader is held by the full lane");
        rx.close();
        let until = std::time::Instant::now() + HANG_GUARD;
        while !reader.is_finished() {
            assert!(
                std::time::Instant::now() < until,
                "the reader stayed blocked"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        reader.join().unwrap();
    }

    /// One piece of a slow or broken server stream: a well-formed frame, a header with a lying length, a bare
    /// header line, or raw bytes.
    pub(crate) fn chunk() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
        use proptest::prelude::*;
        let len = prop_oneof![
            0usize..64,
            Just(usize::MAX),
            Just(4 * 1024 * 1024 + 1),
            Just(MAX_FRAME_BYTES + 1),
        ];
        prop_oneof![
            any::<i64>().prop_map(|n| {
                let mut b = Vec::new();
                write_message(&mut b, &json!({"id": n})).unwrap();
                b
            }),
            (len, proptest::collection::vec(any::<u8>(), 0..48)).prop_map(|(n, body)| {
                let mut b = format!("Content-Length: {n}\r\n\r\n").into_bytes();
                b.extend(body);
                b
            }),
            "(Content-(Length|Type): ?[-+0-9a-z ]{0,24})?\r?\n".prop_map(String::into_bytes),
            proptest::collection::vec(any::<u8>(), 0..96),
        ]
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// A hostile byte stream never panics the reader, and every call makes progress (no frame loop
        /// without consuming input), so the reader thread always ends at EOF.
        #[test]
        fn read_frame_never_panics_and_terminates(
            chunks in proptest::collection::vec(chunk(), 0..8),
        ) {
            let bytes: Vec<u8> = chunks.concat();
            let total = bytes.len() as u64;
            let mut cur = Cursor::new(bytes);
            for _ in 0..=total + 1 {
                let before = cur.position();
                match read_frame(&mut cur) {
                    Ok(Some(_)) => proptest::prop_assert!(cur.position() > before, "no progress"),
                    Ok(None) | Err(_) => return Ok(()),
                }
            }
            proptest::prop_assert!(false, "reader did not reach EOF");
        }
    }
}
