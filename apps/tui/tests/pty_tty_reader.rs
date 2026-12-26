//! Timing: a gap the deadline must cover is a fixed sleep against a deadline set far above it (a test of
//! joining is never a race with the 50 ms default); a gap that must pass the deadline is the editor's own note
//! that it read the Esc key (`RUSE_DEBUG_INPUT_LOG`, a debug build's hook), never a sleep. So the tests
//! that need that note are ignored in a release build.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use support::{Editor, OnSlave, Scratch, HANG_GUARD};

const ESC: u8 = 0x1b;

const EMACS_SAVE_QUIT: &[u8] = b"\x18\x13\x18\x03";

fn user_config(dir: &Scratch, toml: &str) {
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    std::fs::write(dir.path("home/ruse/config.toml"), toml).unwrap();
}

fn editor(dir: &Scratch, start: &[u8], toml: &str, env: &[&str]) -> Editor {
    user_config(dir, toml);
    dir.file("f.txt", start);
    Editor::start_proving_splits(dir, &[Path::new("f.txt")], env)
}

fn finish(mut ed: Editor, dir: &Scratch, quit: &[u8]) -> String {
    ed.raw_chunks(&[quit]);
    assert_eq!(ed.exit_status(), 0, "exits cleanly");
    String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap()
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

const LONG_TTM: &str = "[input]\nttimeoutlen = 10000\n";

/// nvim 0.13.0: `jA`, ESC, 30 ms, `OAX` gives `oneX`; 200 ms gives `one`, `AX`, `two`.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn vim_esc_then_oa_joins_within_the_deadline_and_splits_past_it() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\ntwo\n", LONG_TTM, &[]);
    ed.raw_chunks(&[b"jA"]);
    ed.send_noted(b"\x1b", b'p');
    sleep_ms(30);
    ed.raw_chunks(&[b"OA", b"X\x1b"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "oneX\ntwo\n", "joined: Up");

    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\ntwo\n", "", &[]);
    ed.raw_chunks(&[b"jA", b"\x1b", b"OAX\x1b"]);
    assert_eq!(
        finish(ed, &dir, b":wq\r"),
        "one\nAX\ntwo\n",
        "split: Esc, O"
    );
}

/// #2627; nvim 0.13.0 gives `xyz`, `one`.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn the_key_typed_after_a_lone_partial_is_never_lost() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "", &[]);
    ed.raw_chunks(&[b"A"]);
    let events = ed.notes(b'.');
    ed.send_noted(b"\x1bO", b'p');
    ed.wait_note(b'.', events);
    ed.raw_chunks(&[b"x", b"y", b"z", b"\x1b"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "xyz\none\n");
}

/// R3's marker floor, also behind a leading ESC (#2680 item 3); nvim 0.13.0 has none (`Abc`).
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn a_paste_opener_prefix_waits_a_second_also_behind_an_esc() {
    for held in [&b"\x1b[2"[..], b"\x1b\x1b[2"] {
        let dir = Scratch::new();
        let mut ed = editor(&dir, b"abc\n", "", &[]);
        ed.send_noted(held, b'p');
        sleep_ms(200);
        ed.raw_chunks(&[b"00~PP\x1b[201~"]);
        assert_eq!(finish(ed, &dir, b":wq\r"), "aPPbc\n", "{held:?}");
    }
}

/// A declared deviation: nvim 0.13.0 keeps 50 ms under kitty.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn under_kitty_a_split_csi_waits_a_second() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\ntwo\n", "", &["TERM=xterm-kitty"]);
    ed.wait_for("\u{1b}[>3u");
    ed.raw_chunks(&[b"jA"]);
    ed.send_noted(b"\x1b[", b'p');
    sleep_ms(200);
    ed.raw_chunks(&[b"AX", b"\x1b[27u"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "oneX\ntwo\n");
}

/// nvim 0.13.0: `jA`, `ESC ESC [A`, `X` gives `oe`, `two`.
#[test]
fn vim_alt_up_is_esc_then_up() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\ntwo\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.raw_chunks(&[b"jA", b"\x1b\x1b[A", b"X"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "oe\ntwo\n");
}

/// nvim 0.13.0: `ttm=0` and `nottimeout` split a 30 ms `ESC`|`OA`.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn vim_ttimeoutlen_zero_and_nottimeout_resolve_at_once() {
    for toml in [
        "[input]\nttimeoutlen = 0\n",
        "[input]\nttimeout = false\nttimeoutlen = 10000\n",
    ] {
        let dir = Scratch::new();
        let mut ed = editor(&dir, b"one\ntwo\n", toml, &[]);
        ed.raw_chunks(&[b"jA"]);
        ed.send_noted(b"\x1b", b'p');
        sleep_ms(30);
        ed.raw_chunks(&[b"OAX\x1b"]);
        assert_eq!(finish(ed, &dir, b":wq\r"), "one\nAX\ntwo\n", "{toml}");
    }
}

/// TUX-002.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn each_profile_reads_only_its_own_keys() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "[emacs]\nread_key_delay = 10000\n", &[]);
    ed.raw_chunks(&[b"A"]);
    let start = Instant::now();
    ed.raw_chunks(&[b"\x1b"]); // returns once the editor read the Esc key
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "Vim waited emacs.read_key_delay: {:?}",
        start.elapsed()
    );
    assert_eq!(finish(ed, &dir, b":wq\r"), "one\n");

    assert_eq!(
        emacs_split_paste("[input]\nttimeoutlen = 0\n"),
        "PPone\n",
        "Emacs ignores input.ttimeoutlen"
    );
}

/// The paste opener stands in for an arrow (#2709); Emacs 31.1 joins `ESC`|`[A` at 300 and 1500 ms.
fn emacs_split_paste(toml: &str) -> String {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", toml, &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1b", b'h');
    sleep_ms(300);
    ed.raw_chunks(&[b"[200~PP\x1b[201~"]);
    finish(ed, &dir, EMACS_SAVE_QUIT)
}

/// Emacs 31.1 `-nw -Q`: `C-n`, ESC, 300 ms, `[A`, `X` gives `Xone`.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn the_emacs_editing_keymap_holds_unless_escape_sequence_timeout_bounds_it() {
    assert_eq!(emacs_split_paste(""), "PPone\n", "nil: held for its tail");
    let dir = Scratch::new();
    let toml = "[emacs]\nescape_sequence_timeout = 100\n";
    let mut ed = editor(&dir, b"one\n", toml, &["RUSE_PROFILE=emacs"]);
    ed.raw_chunks(&[b"\x1b"]); // returns once the editor read the Esc key
    ed.raw_chunks(&[b"[A", b"X"]);
    assert_eq!(finish(ed, &dir, EMACS_SAVE_QUIT), "AXone\n");
}

/// #2673; Emacs 31.1 reads `[27 27 27]` then `x`. `feed_emacs`'s `M-ESC` map is #2710.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn escapes_after_an_escape_are_plain_under_the_emacs_editing_keymap() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "", &["RUSE_PROFILE=emacs"]);
    for (bytes, escs) in [(&b"\x1b\x1b\x1bx"[..], 3), (b"\x1b\x1b:", 2)] {
        let (e, dots) = (ed.notes(ESC), ed.notes(b'.'));
        ed.send_noted(bytes, b'.');
        assert_eq!(ed.notes(ESC) - e, escs, "{bytes:?}: the Esc keys");
        assert_eq!(ed.notes(b'.') - dots, 1, "{bytes:?}: then one key");
        ed.raw_chunks(&[b"\x07"]);
    }
    drop(ed);

    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "", &[]);
    let (e, dots) = (ed.notes(ESC), ed.notes(b'.'));
    ed.send_noted(b"\x1b\x1b\x1bx", b'.');
    assert_eq!(ed.notes(ESC) - e, 1, "Vim: Alt-Esc");
    assert_eq!(ed.notes(b'.') - dots, 1, "Vim: then Alt-x");
}

/// A declared deviation: Emacs 31.1 holds a lone ESC in the minibuffer.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn a_lone_esc_cancels_the_minibuffer_after_read_key_delay() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one two\n", "", &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1bx", b'.');
    ed.raw_chunks(&[b"\x1b", b"u"]);
    assert_eq!(finish(ed, &dir, EMACS_SAVE_QUIT), "uone two\n");
}

/// RFC-0030 R3: the 50 ms floor outside the editing keymap.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn a_split_arrow_in_the_minibuffer_is_one_key() {
    let dir = Scratch::new();
    let toml = "[emacs]\nread_key_delay = 0\n";
    let mut ed = editor(&dir, b"one two\n", toml, &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1bx", b'.');
    ed.send_noted(b"\x1b[", b'p');
    ed.raw_chunks(&[b"B", b"upcase-word\r"]);
    assert_eq!(finish(ed, &dir, EMACS_SAVE_QUIT), "ONE two\n");
}

/// RFC-0030 R4: macOS gives EOF, Linux EIO.
#[test]
fn a_hang_up_without_sighup_ends_the_session() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\n");
    let log = dir.path("ruse.log");
    let log_s = log.display().to_string();
    let mut ed = OnSlave::start(&dir, &[Path::new("f.txt")], &[("RUSE_LOG", &log_s)], &[]);
    ed.send(b"i");
    ed.wait_for(b"INSERT");
    ed.send(b"x");
    ed.wait_for(b"[+]");
    ed.hang_up();
    assert_eq!(ed.exit_within(HANG_GUARD), Some(1), "the exit status");
    let text = String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()).into_owned();
    assert!(
        text.lines()
            .any(|l| l.contains("recover.written") && l.contains("input_eof")),
        "the rescue's reason is input_eof:\n{text}"
    );
}

/// As nvim (`tui.c:822-830`). Every pass reads the size, so a forced pass would paint row 40 whatever the
/// SIGWINCH did: in debug the input log shows the report was the one event read.
#[test]
fn the_inband_resize_report_is_the_source_under_mode_2048() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\n");
    let log = dir.0.join("input.log");
    let log_env = log.to_str().expect("a UTF-8 scratch path").to_owned();
    let env = [("RUSE_DEBUG_INPUT_LOG", log_env.as_str())];
    let mut ed = OnSlave::start(&dir, &[Path::new("f.txt")], &env, &[2048]);
    ed.wait_for(b"\x1b[?2048h");
    ed.wait_for(b"NORMAL");
    ed.resize_and_signal(40, 80);
    ed.read_for(Duration::from_millis(500));
    assert!(
        !support::contains(ed.output(), b"\x1b[40;"),
        "a SIGWINCH under 2048 is no resize"
    );
    ed.send(b"\x1b[48;40;80;0;0t");
    ed.wait_for(b"\x1b[40;");
    ed.read_for(Duration::from_millis(200));
    if cfg!(debug_assertions) {
        let read = std::fs::read(&log).unwrap_or_default();
        assert_eq!(read, b".", "the report is the one event read");
    }
}

/// RFC-0030 R4.
#[test]
fn a_sigwinch_is_the_resize_without_mode_2048() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\n");
    let log = dir.0.join("input.log");
    let log_env = log.to_str().expect("a UTF-8 scratch path").to_owned();
    let env = [("RUSE_DEBUG_INPUT_LOG", log_env.as_str())];
    let mut ed = OnSlave::start(&dir, &[Path::new("f.txt")], &env, &[]);
    ed.wait_for(b"NORMAL");
    ed.resize_and_signal(30, 80);
    ed.wait_for(b"\x1b[30;");
    if cfg!(debug_assertions) {
        let read = std::fs::read(&log).unwrap_or_default();
        assert_eq!(read, b".", "the resize is the one event read");
    }
}

/// Set in the copy of this binary that [`the_editor_on_a_slave_never_reaches_the_runners_terminal`] starts.
const UNDER_CTTY: &str = "RUSE_TEST_UNDER_CTTY";

/// #2794: the [`OnSlave`] tests, run in a copy of this binary that has a controlling terminal, as a run from
/// a developer's terminal has (CI's has none). The editor they start must not reach it: through `/dev/tty`
/// it would read that terminal's size (crossterm's `terminal::size` opens `/dev/tty` first), never the
/// slave's, and keep that session. The copy's terminal is 50x132, the slave 24x80.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: a copy of the test binary in a session whose controlling terminal is a test pty"
)]
fn the_editor_on_a_slave_never_reaches_the_runners_terminal() {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    if std::env::var_os(UNDER_CTTY).is_some() {
        return;
    }
    let (master, slave) = support::open_pty();
    let size = libc::winsize {
        ws_row: 50,
        ws_col: 132,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: a valid master fd; `size` is an initialised winsize the call only reads.
    assert_eq!(
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) },
        0
    );
    let tests = [
        "a_hang_up_without_sighup_ends_the_session",
        "the_inband_resize_report_is_the_source_under_mode_2048",
        "a_sigwinch_is_the_resize_without_mode_2048",
    ];
    let mut copy = Command::new(std::env::current_exe().expect("the test binary"));
    copy.args(tests)
        .args(["--exact", "--test-threads=1"])
        .env(UNDER_CTTY, "1")
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the hook runs in the forked child before exec and makes only async-signal-safe calls
    // (`setsid`, `ioctl`); building the error from errno allocates nothing.
    unsafe {
        copy.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let out = support::hygiene::spawn_tethered(&mut copy)
        .expect("start the copy on its own terminal")
        .wait_with_output()
        .expect("the copy ends");
    drop(master);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("3 passed"),
        "under a controlling terminal:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
