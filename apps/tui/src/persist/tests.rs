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
