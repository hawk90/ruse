//! The reader's tests (RFC-0030 Tests, "Slice 2a"): the wait, the read and the session timer, over pipes
//! standing in for the tty. The PTY tests (`apps/tui/tests/pty_input.rs`, `pty_tty_reader.rs`) cover the
//! same rules end to end.

use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A reader over pipes: the write ends of its tty, wake and signal pipes, and the state.
struct Rig {
    tty: RawFd,
    wake: RawFd,
    winch: RawFd,
    st: State,
}

impl Rig {
    fn new() -> Rig {
        let (tty_r, tty_w) = pipe().unwrap();
        let (wake_r, wake_w) = pipe().unwrap();
        let (winch_r, winch_w) = pipe().unwrap();
        Rig {
            tty: tty_w,
            wake: wake_w,
            winch: winch_w,
            st: State::new(tty_r, wake_r, winch_r),
        }
    }

    fn type_bytes(&self, bytes: &[u8]) {
        write(self.tty, bytes);
    }

    fn next(&mut self) -> Got {
        self.st.next(Some(Duration::ZERO)).unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for fd in [
            self.tty,
            self.wake,
            self.winch,
            self.st.tty,
            self.st.wake,
            self.st.winch,
        ] {
            if fd >= 0 {
                close(fd);
            }
        }
    }
}

fn write(fd: RawFd, bytes: &[u8]) {
    // SAFETY: `bytes` is a valid buffer of the length given; `fd` is a pipe's write end the rig owns.
    let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    assert_eq!(usize::try_from(n).ok(), Some(bytes.len()));
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn is_key(got: &Got, code: KeyCode) -> bool {
    matches!(got, Got::Event(ev) if *ev == key(code))
}

const MS: fn(u64) -> Duration = Duration::from_millis;

/// R4: a read that leaves a partial held and decodes nothing says so (the session arms its timer); nothing
/// ready is a timeout, not a block.
#[test]
fn a_held_partial_is_reported_and_a_zero_timeout_never_blocks() {
    let mut r = Rig::new();
    assert!(matches!(r.next(), Got::TimedOut));
    r.type_bytes(b"\x1b[");
    assert!(matches!(r.next(), Got::Held));
    assert!(r.st.partial_since.is_some());
    assert!(matches!(r.next(), Got::TimedOut), "held, not decoded again");
}

/// R3: the deadline runs from the last read that left the partial held; a later byte restarts it; before it,
/// the timers step resolves nothing, and at it the partial is read as keys (P5).
#[test]
fn the_deadline_runs_from_the_last_byte_and_resolves_the_partial_as_keys() {
    let mut r = Rig::new();
    r.st.profile = Profile::Vim {
        ttimeoutlen: MS(50),
    };
    r.type_bytes(b"\x1b");
    assert!(matches!(r.next(), Got::Held));
    let since = r.st.partial_since.unwrap();
    assert_eq!(r.st.escape_wake(since), Some(MS(50)));
    assert_eq!(r.st.escape_wake(since + MS(20)), Some(MS(30)));
    assert!(!r.st.expire_due(since + MS(49)));
    assert!(r.st.expire_due(since + MS(50)));
    assert!(is_key(&r.next(), KeyCode::Esc));
    assert_eq!(r.st.escape_wake(since + MS(60)), None, "nothing held");
}

/// #2627 at the reader: the key typed after a lone partial joins it or follows it, and is never lost.
#[test]
fn the_key_after_a_lone_partial_is_never_lost() {
    let mut r = Rig::new();
    r.type_bytes(b"\x1bO");
    assert!(matches!(r.next(), Got::Held));
    let since = r.st.partial_since.unwrap();
    assert!(r.st.expire_due(since + MS(50)));
    assert!(
        matches!(r.next(), Got::Event(Event::Key(k)) if k.code == KeyCode::Char('O')
        && k.modifiers.contains(KeyModifiers::ALT))
    );
    r.type_bytes(b"x");
    assert!(matches!(r.next(), Got::Event(Event::Key(k)) if k.code == KeyCode::Char('x')));
}

#[test]
fn a_later_byte_restarts_the_timer() {
    let mut r = Rig::new();
    r.type_bytes(b"\x1b");
    assert!(matches!(r.next(), Got::Held));
    let first = r.st.partial_since.unwrap();
    std::thread::sleep(MS(5));
    r.type_bytes(b"[");
    assert!(matches!(r.next(), Got::Held));
    let second = r.st.partial_since.unwrap();
    assert!(second > first);
    assert!(
        !r.st.expire_due(first + MS(50)),
        "the timer restarted at the `[`"
    );
}

/// R3: a deadline that changes while a partial is held (a picker opened by a reply) runs from the change, so
/// the held partial resolves the new deadline after it, never at once; an Emacs-editing nil has no timer.
#[test]
fn a_deadline_change_while_held_runs_from_the_change() {
    let mut r = Rig::new();
    r.st.profile = Profile::EmacsEditing { timeout: None };
    r.type_bytes(b"\x1b");
    assert!(matches!(r.next(), Got::Held));
    let since = r.st.partial_since.unwrap();
    assert_eq!(r.st.escape_wake(since + MS(5000)), None, "nil: held");
    let change = since + MS(5000);
    r.st.set_profile(
        Profile::EmacsOther {
            read_key_delay: MS(10),
        },
        change,
    );
    assert_eq!(r.st.escape_wake(change), Some(MS(10)), "not at once");
    assert!(!r.st.expire_due(change + MS(9)));
    assert!(r.st.expire_due(change + MS(10)));
    assert!(is_key(&r.next(), KeyCode::Esc));
}

/// The same profile told again changes nothing (the session tells it before every wait).
#[test]
fn the_same_profile_again_does_not_restart_the_timer() {
    let mut r = Rig::new();
    r.type_bytes(b"\x1b");
    assert!(matches!(r.next(), Got::Held));
    let since = r.st.partial_since.unwrap();
    r.st.set_profile(Profile::default(), since + MS(40));
    assert!(r.st.expire_due(since + MS(50)));
}

/// #2673 (the R2 P7 erratum): under the Emacs editing keymap an ESC after a released ESC is released plain
/// too, so `ESC ESC ESC x` is Esc, Esc, Esc, `x`; elsewhere a doubled ESC is an Alt (Alt-Esc, then Alt-`x`
/// behind the third).
#[test]
fn the_emacs_editing_keymap_reads_escapes_plain() {
    let mut r = Rig::new();
    r.st.set_profile(Profile::EmacsEditing { timeout: None }, Instant::now());
    r.type_bytes(b"\x1b\x1b\x1bx");
    for code in [KeyCode::Esc, KeyCode::Esc, KeyCode::Esc, KeyCode::Char('x')] {
        assert!(is_key(&r.next(), code));
    }
    let mut v = Rig::new();
    v.type_bytes(b"\x1b\x1b\x1bx");
    let alt = |c| Event::Key(KeyEvent::new(c, KeyModifiers::ALT));
    assert!(matches!(v.next(), Got::Event(e) if e == alt(KeyCode::Esc)));
    assert!(matches!(v.next(), Got::Event(e) if e == alt(KeyCode::Char('x'))));
}

/// INV-WAKE at the reader: a key and a wake ready in one wait give the key, and the wake stays for the
/// next wait (level-triggered: neither hides the other).
#[test]
fn a_key_and_a_wake_together_give_the_key_then_the_wake() {
    let mut r = Rig::new();
    write(r.wake, b"\x01");
    r.type_bytes(b"a");
    assert!(is_key(&r.next(), KeyCode::Char('a')));
    assert!(matches!(r.next(), Got::Woke));
    assert!(matches!(r.next(), Got::TimedOut), "the wake pipe drained");
}

/// A blocking wait ends on the doorbell.
#[test]
fn the_doorbell_ends_a_blocking_wait() {
    let mut r = Rig::new();
    let wake = r.wake;
    let t = std::thread::spawn(move || {
        std::thread::sleep(MS(20));
        write(wake, b"\x01");
    });
    assert!(matches!(r.st.next(None).unwrap(), Got::Woke));
    t.join().unwrap();
}

/// R4: while mode 2048 is on, a SIGWINCH is no resize (the in-band report is the source, as nvim).
#[test]
fn a_sigwinch_under_inband_resize_is_not_a_resize() {
    let mut r = Rig::new();
    r.st.modes.inband_resize = true;
    write(r.winch, b"\x01");
    assert!(matches!(r.next(), Got::TimedOut));
    r.type_bytes(b"\x1b[48;24;80;0;0t");
    assert!(matches!(r.next(), Got::Event(Event::Resize(80, 24))));
}

/// R4: the tty's other side gone (EOF here; EIO and ENXIO take the same arm) is `UnexpectedEof`, never a
/// spin of empty reads.
#[test]
fn a_hang_up_is_unexpected_eof() {
    let mut r = Rig::new();
    r.type_bytes(b"\x1b[");
    close(r.tty);
    r.tty = -1;
    assert!(matches!(r.next(), Got::Held));
    let err = r.st.next(Some(MS(1000))).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}

/// A timeout is honoured: the wait ends at it, not before (rounded up), with nothing ready, and also when
/// something the reader ignores (a SIGWINCH under mode 2048) ends one wait early.
#[test]
fn a_timeout_ends_the_wait_not_before_its_time() {
    let mut r = Rig::new();
    let start = Instant::now();
    assert!(matches!(r.st.next(Some(MS(30))).unwrap(), Got::TimedOut));
    assert!(start.elapsed() >= MS(30));

    r.st.modes.inband_resize = true;
    write(r.winch, b"\x01");
    let start = Instant::now();
    assert!(matches!(r.st.next(Some(MS(30))).unwrap(), Got::TimedOut));
    assert!(start.elapsed() >= MS(30));
}
