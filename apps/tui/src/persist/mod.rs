//! Durable persistence & crash recovery (F-008, `docs/design/persistence-and-recovery.md`).
//!
//!   * [`atomic`]   — temp + fsync + rename + directory fsync (durable "Saved"). (#1)
//!   * [`encoding`] — detect the original EOL/BOM and restore it on save. (#2)
//!   * [`codec`]    — the file encodings' name table and codecs (RFC-0025, D-066).
//!   * [`rj01`]     — the per-transaction journal record format and its replay (RFC-0023, D-064). (#4)
//!   * [`journal`]  — where journals live, the writer, the crash-path rescue, the open-time offer. (#4)
//!   * [`rjs0`]     — the legacy snapshot journal, read once and archived.
//!   * [`diff`]     — the line-based unified diff the recovery prompt's `d` shows.
//!   * [`disk`]     — whether a file still holds what ruse read or saved (`[disk changed]`, RFC-0023 §8).
//!   * [`Recovery`] — the open-time offer; recovery never auto-overwrites. (#3, #4)
//!
//! The format and the decisions are pure over bytes, so the persistence contract is unit-testable; only
//! the journal's thin file wrappers and the atomic save touch the disk.

use std::path::PathBuf;

use ruse_core::{BytePos, ExCmd, TransactionOrigin};

pub mod atomic;
pub mod backup;
pub mod codec;
pub(crate) mod crc32;
pub mod diff;
pub mod disk;
pub mod encoding;
pub mod fenc;
pub mod journal;
pub(crate) mod recover;
pub mod retention;
pub mod rj01;
pub mod rjs0;

/// What a document's journal offers at open time (RFC-0023 §7), once compared against the disk text. The
/// prompt renders it ([`crate::ui::recovery`]); the original file is never written here or there.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Recovery {
    /// No journal, or one whose text is the disk text: nothing to recover.
    None,
    /// Unsaved changes from a session that is gone, differing from the disk text.
    Available(Box<Available>),
    /// The journal's owner is a ruse process still running on this host (its pid answers `kill(pid, 0)` and
    /// its start time matches the Header's): another session is editing the file (#1193).
    InUse {
        owner: rj01::Owner,
        journal: PathBuf,
        /// Unsaved work a second session that is gone left beside the live one's journal (#1210): the
        /// in-use prompt offers it too, so it need not wait until the live session ends.
        crashed: Option<Box<Available>>,
        /// A journal beside it that could not be offered: why (the status line, after the answer).
        note: Option<String>,
    },
    /// A journal exists but cannot be offered: from a newer major version (kept), not readable (kept), or a
    /// large-file journal whose disk text changed (archived, RFC-0023 §5). `reason` is the status line.
    Unreplayable { reason: String },
}

/// An [`Recovery::Available`] offer: what the prompt shows and what each answer acts on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Available {
    /// The text the journal replays to.
    pub recovered: Vec<u8>,
    /// What the journal's edits applied to; `None` for a legacy RJS0 snapshot.
    pub base: Option<rj01::Base>,
    /// Edit records after the base; `None` for a legacy snapshot, which does not count them.
    pub changes: Option<usize>,
    /// The last replayed edit's time, Unix milliseconds.
    pub last_change: Option<u64>,
    /// The last sync Marker's time: what the journal is "recovered up to".
    pub up_to: Option<u64>,
    /// A torn or corrupt tail was dropped: later changes could not be recovered.
    pub lost_tail: bool,
    /// The disk file's modification time, Unix milliseconds, when it is newer than the journal (#897).
    pub stale: Option<u64>,
    /// Who wrote the journal (a session that is gone, or one on another host); `None` for a legacy one.
    pub owner: Option<rj01::Owner>,
    /// The journal file the answer acts on.
    pub journal: PathBuf,
    /// The journal is a legacy RJS0 sidecar in the project tree.
    pub legacy: bool,
    /// The buffer's format as the journal last recorded it (its Header, then any format Meta), which a
    /// recovery restores (#1286); `None` for a legacy snapshot, which has none.
    pub format: Option<encoding::FileFormat>,
}

/// The recovered text as one edit over the disk text (#863): `(start, end, text)` replaces `disk[start..end]`
/// with `text` and yields `recovered`. Only the span that differs is replaced, so the recovery is a small
/// change the trace records and `u` takes back to the disk text. The span is widened to character
/// boundaries; `None` when its recovered side is not valid UTF-8, which a text edit cannot carry, or when
/// no boundary exists to cut the disk text at (it opens with a stray continuation byte).
pub fn recovery_edit(disk: &[u8], recovered: &[u8]) -> Option<(usize, usize, String)> {
    let cont = |b: &[u8], i: usize| i < b.len() && (b[i] & 0xC0) == 0x80;
    let mut pre = disk
        .iter()
        .zip(recovered)
        .take_while(|(a, b)| a == b)
        .count();
    while pre > 0 && (cont(disk, pre) || cont(recovered, pre)) {
        pre -= 1;
    }
    if cont(disk, pre) {
        return None; // a stray continuation byte opens the disk text: no boundary to cut at
    }
    let room = disk.len().min(recovered.len()) - pre;
    let mut suf = disk
        .iter()
        .rev()
        .zip(recovered.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while suf > 0 && (cont(disk, disk.len() - suf) || cont(recovered, recovered.len() - suf)) {
        suf -= 1;
    }
    let text = String::from_utf8(recovered[pre..recovered.len() - suf].to_vec()).ok()?;
    Some((pre, disk.len() - suf, text))
}

/// The recorded Ex commands that turn the disk text into the recovered text as one change (#863, #1194):
/// they run as one undo step ([`ruse_core::ExCmd::Begin`]/`End` when there are two), so `u` goes back to the
/// disk text and a saved trace starts from it.
///
/// * The span that differs as one text edit ([`recovery_edit`]) when it is UTF-8.
/// * Otherwise the bytes as lines: a filter of every line (`ex_filter`, which carries bytes), or, for an empty
///   disk text, which has no line to filter, a read above line 1 (`ex_read 0`). Both texts are
///   line-terminated (RFC-0024), so the filter gives the recovered text exactly. In Vim's line model
///   (`emptied_line`) the read keeps the emptied buffer's one line below what it reads, as nvim's `:0r`
///   does, and a one-character edit removes it; in the Emacs profile it leaves out the final newline,
///   which a one-character edit adds.
pub fn recovery_commands(disk: &[u8], recovered: &[u8], emptied_line: bool) -> Vec<ExCmd> {
    if let Some((start, end, text)) = recovery_edit(disk, recovered) {
        return vec![edit(start, end, text)];
    }
    if disk.is_empty() {
        let read = ExCmd::ReadText {
            dest: 0,
            cursor_on_last: false,
            bytes: recovered.to_vec(),
        };
        let n = recovered.len();
        if emptied_line {
            // Vim's emptied buffer has its line: `:0r` reads above it, then it goes.
            return vec![read, edit(n, n + 1, String::new())];
        }
        // The Emacs profile's empty buffer is no text: the read gives the lines without the final newline.
        return match recovered.strip_suffix(b"\n") {
            Some(body) => vec![read, edit(body.len(), body.len(), "\n".into())],
            None => vec![read],
        };
    }
    vec![ExCmd::FilterReplace {
        first: 1,
        last: line_count(disk),
        bytes: recovered.to_vec(),
    }]
}

fn edit(start: usize, end: usize, text: String) -> ExCmd {
    ExCmd::Edits {
        origin: TransactionOrigin::UserInput,
        edits: vec![(BytePos(start), BytePos(end), text)],
    }
}

/// The number of lines of `text`, as a line range counts them (a final line without `\n` counts).
pub fn line_count(text: &[u8]) -> usize {
    text.iter().filter(|&&b| b == b'\n').count()
        + usize::from(!text.is_empty() && !text.ends_with(b"\n"))
}

/// Read a file to open it as a buffer, refusing paths that are not files instead of hanging or reading
/// without end (#907). The type is checked (symlinks followed) before anything is read:
///
/// * a directory is an error (`is a directory`);
/// * a character or block device or a socket is an error (`is not a file`, Neovim's message) — `/dev/zero`
///   would otherwise be read until memory runs out;
/// * a FIFO is opened without blocking. With no writer it is an error (`is a FIFO with no writer`) where
///   Neovim v0.12.6 hangs before any UI; with a writer (`ruse <(cmd)`) it is read to EOF as usual.
///
/// A missing file keeps its `NotFound` error so callers can still open it as a new buffer.
pub fn read_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind};
    let meta = std::fs::metadata(path)?;
    let ft = meta.file_type();
    if ft.is_dir() {
        return Err(Error::new(ErrorKind::IsADirectory, "is a directory"));
    }
    if ft.is_file() {
        return std::fs::read(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if ft.is_fifo() {
            return read_fifo(path);
        }
    }
    Err(Error::new(ErrorKind::InvalidInput, "is not a file"))
}

/// Read a FIFO without blocking on its open: `O_NONBLOCK` makes the open return at once, a first read of
/// EOF means no writer is connected (an error), and otherwise blocking mode is restored and the stream is
/// read to EOF.
#[cfg(unix)]
fn read_fifo(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    match f.read(&mut buf) {
        Ok(0) => {
            return Err(Error::new(
                ErrorKind::WouldBlock,
                "is a FIFO with no writer",
            ))
        }
        Ok(n) => out.extend_from_slice(&buf[..n]),
        Err(e) if e.kind() == ErrorKind::WouldBlock => {} // a writer is connected; no data yet
        Err(e) => return Err(e),
    }
    let fd = f.as_raw_fd();
    // SAFETY: `fd` is a valid open descriptor owned by `f` for the duration of both calls.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return Err(Error::last_os_error());
    }
    f.read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_file_refuses_directories_and_devices() {
        let dir = crate::TestDir::new("read-file");
        let e = read_file(&dir).unwrap_err();
        assert_eq!(e.to_string(), "is a directory");
        #[cfg(unix)]
        {
            let e = read_file(std::path::Path::new("/dev/zero")).unwrap_err();
            assert_eq!(e.to_string(), "is not a file");
        }
        let f = dir.join("f.txt");
        std::fs::write(&f, b"text\n").unwrap();
        assert_eq!(read_file(&f).unwrap(), b"text\n");
        let missing = read_file(&dir.join("missing")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }

    /// A FIFO with no writer is refused at once instead of blocking the open; one with a writer is read.
    #[cfg(unix)]
    #[test]
    fn read_file_does_not_block_on_a_fifo() {
        use std::os::unix::ffi::OsStrExt;
        let dir = crate::TestDir::new("read-fifo");
        let fifo = dir.join("p");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // A blocked open never returns: run it aside and bound it by a hang guard, not a latency (#2297).
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_file(&path).map_err(|e| e.to_string()));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the open of a FIFO with no writer blocked");
        assert_eq!(got.unwrap_err(), "is a FIFO with no writer");

        // A writer holding the FIFO open (as `<(cmd)` does) is read through to EOF.
        // A placeholder reader lets the write-open return at once; the bytes wait in the pipe buffer.
        let placeholder = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
                .unwrap()
        };
        let mut w = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        std::io::Write::write_all(&mut w, b"piped\n").unwrap();
        // EOF only once `read_file` has the bytes (the pipe is empty again), never after a fixed delay: a
        // writer gone before the open would leave a FIFO with no writer (#2297).
        let queued = {
            use std::os::unix::io::AsRawFd;
            let fd = placeholder.as_raw_fd();
            move || {
                let mut n: libc::c_int = 0;
                // SAFETY: `fd` is the placeholder's open fd, alive until after the join; `n` is valid.
                let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) };
                assert_eq!(rc, 0, "FIONREAD");
                n
            }
        };
        let writer = std::thread::spawn(move || {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while queued() > 0 && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            drop(w); // EOF for the reader
        });
        assert_eq!(read_file(&fifo).unwrap(), b"piped\n");
        writer.join().unwrap();
        drop(placeholder);
    }

    fn apply(disk: &[u8], (s, e, t): &(usize, usize, String)) -> Vec<u8> {
        [&disk[..*s], t.as_bytes(), &disk[*e..]].concat()
    }

    #[test]
    fn recovery_edit_replaces_only_the_changed_span() {
        let e = recovery_edit(b"one\ntwo\nthree\n", b"one\nTWO!\nthree\n").unwrap();
        assert_eq!(e, (4, 7, "TWO!".into()));
        assert_eq!(
            recovery_edit(b"", b"new\n").unwrap(),
            (0, 0, "new\n".into())
        );
        assert_eq!(
            recovery_edit(b"gone\n", b"").unwrap(),
            (0, 5, String::new())
        );
        // A shared lead byte of two different characters is not split.
        let e = recovery_edit("é".as_bytes(), "è".as_bytes()).unwrap();
        assert_eq!(e, (0, 2, "è".into()));
        // Unchanged non-UTF-8 bytes around the change are fine; a non-UTF-8 change is not a text edit.
        let e = recovery_edit(b"caf\xe9 x\n", b"caf\xe9 y\n").unwrap();
        assert_eq!(apply(b"caf\xe9 x\n", &e), b"caf\xe9 y\n");
        assert_eq!(recovery_edit(b"x\n", b"\xff\n"), None);
    }

    mod fuzz {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(crate::test_cases(256))]

            /// Whenever an edit is returned, it turns the disk text into the recovered text exactly, and
            /// its cut points are character boundaries of the disk text (what `apply_edits` requires).
            #[test]
            fn recovery_edit_reproduces_the_recovered_text(
                disk in proptest::collection::vec(prop_oneof![Just(b'a'), Just(b'\n'), Just(0xC3u8), Just(0xA9u8), Just(0xFFu8)], 0..24),
                rec in proptest::collection::vec(prop_oneof![Just(b'a'), Just(b'b'), Just(b'\n'), Just(0xC3u8), Just(0xA9u8)], 0..24),
            ) {
                if let Some(e) = recovery_edit(&disk, &rec) {
                    prop_assert_eq!(apply(&disk, &e), rec);
                    let boundary = |p: usize| p == disk.len() || (disk[p] & 0xC0) != 0x80;
                    prop_assert!(e.0 <= e.1 && boundary(e.0) && boundary(e.1));
                } else {
                    let stray_start = disk.first().is_some_and(|b| b & 0xC0 == 0x80);
                    prop_assert!(std::str::from_utf8(&rec).is_err() || stray_start);
                }
            }
        }
    }

    #[test]
    fn recovery_commands_follow_the_bytes() {
        let filter = |last, bytes: &[u8]| ExCmd::FilterReplace {
            first: 1,
            last,
            bytes: bytes.to_vec(),
        };
        assert_eq!(
            recovery_commands(b"caf\xe9\n", b"caf\xe9 au lait\n", true),
            [edit(4, 4, " au lait".into())]
        );
        assert_eq!(
            recovery_commands(b"x\ny\n", b"\xff\n", true),
            [filter(2, b"\xff\n")]
        );
        // The disk text is the emptied buffer: a read above its one line, which then goes (RFC-0024).
        let read = ExCmd::ReadText {
            dest: 0,
            cursor_on_last: false,
            bytes: b"\xff\n".to_vec(),
        };
        assert_eq!(
            recovery_commands(b"", b"\xff\n", true),
            [read.clone(), edit(2, 3, String::new())]
        );
        // The Emacs profile's empty buffer has no line: the read leaves out the final newline.
        assert_eq!(
            recovery_commands(b"", b"\xff\n", false),
            [read, edit(1, 1, "\n".into())]
        );
        // Both texts are line-terminated (RFC-0024), so the filter gives the recovered text as it is.
        assert_eq!(
            recovery_commands(b"a\nb\n", b"\xff\n\n", true),
            [filter(2, b"\xff\n\n")]
        );
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"a\nb"), 2);
        assert_eq!(line_count(b"a\n"), 1);
    }
}
