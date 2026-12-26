//! The PTY smoke test (RFC-0030 Tests, "Slice 1"): the pristine copy is crossterm. A few corpus entries, each
//! written whole to a fresh PTY and read in its own child process (crossterm's event source is a process
//! singleton) with crossterm's public `event::read`, give exactly the pristine copy's events, filtered as
//! `event::read` filters them. Entries end on a complete sequence: crossterm's reader blocks on a trailing
//! partial (#2525).

use super::*;
use std::io::Write as _;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

/// Set in the child copy of the test binary: it reads its stdin, a PTY slave, with crossterm.
const CHILD_ENV: &str = "RUSE_TEST_TTY_DECODE_SMOKE";

const ENTRIES: &[&[u8]] = &[
    b"abc XYZ",
    b"\r\t\x7f\x01\x1c\x00",
    "한글".as_bytes(),
    b"\x1b[A\x1b[1;5C\x1b[3~\x1b[15;2~\x1b[Z",
    b"\x1bOP\x1bOA",
    b"\x1bx\x1bX\x1b\r",
    b"\x1b[97;5u\x1b[97;1:3u\x1b[57399u",
    b"\x1b[200~hi\r\x1b[201~x",
    b"\x1b[<0;10;5M\x1b[<0;10;5m\x1b[M #!",
    b"\x1b[I\x1b[O",
    // Internal or dropped: crossterm returns nothing for these.
    b"\x1b[1;5Rx",
    b"\x1b[27;5;105~x",
    b"\x1b[?62;4cx",
];

/// A fresh pty, as (master, slave), the slave in raw mode, as the guard would leave it.
fn raw_pty() -> (OwnedFd, OwnedFd) {
    let (mut m, mut s) = (-1, -1);
    // SAFETY: both out-pointers are valid; name, termios and winsize may be NULL.
    let rc = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty returned two fresh fds that nothing else owns.
    let (m, s) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    // SAFETY: a zeroed termios is a valid out-buffer for tcgetattr, which fills it from the live slave fd.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `s` is a live terminal fd and `t` a valid termios.
    unsafe {
        assert_eq!(libc::tcgetattr(s.as_raw_fd(), &mut t), 0, "tcgetattr");
        libc::cfmakeraw(&mut t);
        assert_eq!(
            libc::tcsetattr(s.as_raw_fd(), libc::TCSANOW, &t),
            0,
            "tcsetattr"
        );
    }
    (m, s)
}

/// crossterm's events for `bytes`, read by a child copy of this test binary from a PTY they were written to.
fn crossterm_events(bytes: &[u8]) -> Vec<String> {
    let (master, slave) = raw_pty();
    let mut writer = std::fs::File::from(master.try_clone().expect("dup master"));
    writer.write_all(bytes).expect("write to the pty");
    let exe = std::env::current_exe().expect("test binary path");
    let child = crate::spawn_tethered(
        crate::detached(&mut std::process::Command::new(exe))
            .args([
                "terminal::input::decode::tests::smoke_tests::smoke_child",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .stdin(std::process::Stdio::from(slave))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .expect("spawn the child copy");
    let out = child.wait_with_output().expect("wait for the child copy");
    // The master stays open until the child is done: a closed master is a hang-up, which crossterm spins on.
    drop(master);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child failed for {bytes:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
        .lines()
        // libtest writes `test … ... ` on the line the first event lands on.
        .filter_map(|l| l.split_once("EV ").map(|(_, e)| e.to_owned()))
        .collect()
}

#[test]
fn the_pristine_copy_is_crossterm_on_a_pty() {
    for bytes in ENTRIES {
        let mut p = pristine::Parser::default();
        p.advance(bytes, false);
        let pristine: Vec<String> = p
            .filter_map(|ie| match ie {
                pristine::InternalEvent::Event(e) => Some(format!("{e:?}")),
                _ => None,
            })
            .collect();
        assert_eq!(crossterm_events(bytes), pristine, "{bytes:?}");
    }
}

/// The child half: read the PTY on stdin with crossterm until it has been quiet for half a second.
#[test]
fn smoke_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let mut out = std::io::stdout();
    crossterm::terminal::enable_raw_mode().expect("raw mode");
    while crossterm::event::poll(Duration::from_millis(500)).expect("poll") {
        let e = crossterm::event::read().expect("read");
        writeln!(out, "\nEV {e:?}").expect("stdout");
    }
    crossterm::terminal::disable_raw_mode().expect("raw mode off");
}
