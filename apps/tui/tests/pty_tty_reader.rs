//! ruse's own Unix tty reader and its escape deadline end to end (RFC-0030 slice 2a, Tests → "Slice 2a"; D-071).
//!
//! The rule: a partial escape sequence never costs a key and never waits unbounded. Its deadline is one
//! session timer (R3), from the last byte, and profile-scoped (TUX-002): `input.ttimeoutlen`/`input.ttimeout`
//! under Vim and Native, `emacs.read_key_delay` (every reader but the editing keymap) and
//! `emacs.escape_sequence_timeout` (the editing keymap, nil by default) under Emacs; at least 1 s for a
//! partial no key starts. Expected results are nvim 0.13.0's (Vim) or Emacs 31.1's (Emacs) for the same bytes
//! and gaps, probed in a PTY (the PR body has the table), except where a test says otherwise.
//!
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

/// `C-x C-s` then `C-x C-c`.
const EMACS_SAVE_QUIT: &[u8] = b"\x18\x13\x18\x03";

fn user_config(dir: &Scratch, toml: &str) {
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    std::fs::write(dir.path("home/ruse/config.toml"), toml).unwrap();
}

/// An editor on `f.txt` holding `start`, with `toml` as its user config and `env`, noting its reads.
fn editor(dir: &Scratch, start: &[u8], toml: &str, env: &[&str]) -> Editor {
    user_config(dir, toml);
    dir.file("f.txt", start);
    Editor::start_proving_splits(dir, &[Path::new("f.txt")], env)
}

/// Quit with `quit`, then the file.
fn finish(mut ed: Editor, dir: &Scratch, quit: &[u8]) -> String {
    ed.raw_chunks(&[quit]);
    assert_eq!(ed.exit_status(), 0, "exits cleanly");
    String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap()
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

const LONG_TTM: &str = "[input]\nttimeoutlen = 10000\n";

/// Vim: `ESC`, a gap within the deadline, `OA` is Up (nvim 0.13.0: `jA`, ESC, 30 ms, `OAX` gives `oneX`);
/// past it, Esc and `O` (200 ms: `one`, `AX`, `two`). The default deadline is 50 ms.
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

/// #2627: `A`, then `ESC O` alone in a read, then `x`, `y`, `z`: the partial resolves at its deadline (Esc
/// and `O`, the line above) and every key after it is kept. crossterm's reader lost the `x` (`yz`). nvim
/// 0.13.0 gives `xyz`, `one`.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn the_key_typed_after_a_lone_partial_is_never_lost() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "", &[]);
    ed.raw_chunks(&[b"A"]);
    let events = ed.notes(b'.');
    ed.send_noted(b"\x1bO", b'p');
    ed.wait_note(b'.', events); // Alt-O, resolved at the deadline
    ed.raw_chunks(&[b"x", b"y", b"z", b"\x1b"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "xyz\none\n");
}

/// R3's marker floor: `ESC [ 2` is a prefix of the paste opener (mode 2004 is on), so it waits at least 1 s:
/// 200 ms later `00~PP` then `CSI 201 ~` is one paste. Also behind a leading ESC (#2680 item 3): `ESC ESC [ 2`
/// is the opener behind an Alt, not Alt-Esc, `[`, `2`, `0`. nvim 0.13.0 has no such floor (its 50 ms resolves
/// `ESC [ 2` as keys: `Abc`), a deliberate improvement.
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

/// Under the kitty encoding every partial waits at least 1 s (a lone Esc is `CSI 27 u` there): `ESC [`,
/// 200 ms, `A` is Up. A declared deviation: nvim 0.13.0 keeps 50 ms under kitty too (`one`, `to`).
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

/// Vim: `ESC ESC [ A` in one read is Alt-Up, split by the session into Esc + Up (nvim 0.13.0: `jA`, the
/// bytes, `X` gives `oe`, `two`).
#[test]
fn vim_alt_up_is_esc_then_up() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\ntwo\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.raw_chunks(&[b"jA", b"\x1b\x1b[A", b"X"]);
    assert_eq!(finish(ed, &dir, b":wq\r"), "oe\ntwo\n");
}

/// Vim: `ttimeoutlen=0` and `nottimeout` resolve at once (nvim: `:set ttm=0` and `:set nottimeout` split a
/// 30 ms `ESC`|`OA`), so 30 ms is past the deadline; the default would join it.
#[test]
fn vim_ttimeoutlen_zero_and_nottimeout_resolve_at_once() {
    for toml in [
        "[input]\nttimeoutlen = 0\n",
        "[input]\nttimeout = false\nttimeoutlen = 10000\n",
    ] {
        let dir = Scratch::new();
        user_config(&dir, toml);
        dir.file("f.txt", b"one\ntwo\n");
        let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
        ed.raw_chunks(&[b"jA"]);
        ed.send(b"\x1b");
        sleep_ms(30);
        ed.raw_chunks(&[b"OAX\x1b"]);
        assert_eq!(finish(ed, &dir, b":wq\r"), "one\nAX\ntwo\n", "{toml}");
    }
}

/// TUX-002: the keys are profile-scoped. `emacs.read_key_delay` changes nothing under Vim (a lone ESC is
/// still Esc after `ttimeoutlen`, 50 ms, not 10 s); `input.ttimeoutlen` 0 changes nothing under Emacs (the
/// editing keymap still holds a split `ESC`|`[A` for its tail).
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

/// Emacs, the editing keymap: `ESC` alone, 300 ms, then the rest of a paste opener and a paste; the file. ruse's
/// Emacs profile binds no arrow key yet (#2709), so the split sequence is the paste opener, which
/// Emacs 31.1 joins the same way (`ESC`|`[A` at 300 ms and 1500 ms gives Up, D3).
fn emacs_split_paste(toml: &str) -> String {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", toml, &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1b", b'h');
    sleep_ms(300);
    ed.raw_chunks(&[b"[200~PP\x1b[201~"]);
    finish(ed, &dir, EMACS_SAVE_QUIT)
}

/// Emacs, the editing keymap: a split sequence is one key however long the gap (Emacs 31.1 `-nw -Q`: `C-n`,
/// ESC, 300 ms and 1500 ms, `[A`, `X` gives `Xone`): `emacs.escape_sequence_timeout` is nil. With it at 100,
/// the lone ESC resolves after 100 ms: it is then the meta prefix, `[` makes the unbound `M-[`, and `A`
/// inserts.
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

/// #2673 (RFC-0030 R2 P7, corrected): under the Emacs editing keymap `ESC ESC ESC x` is Esc, Esc, Esc, then
/// `x`, and `ESC ESC :` is Esc, Esc, `:` (Emacs 31.1 reads `[27 27 27]` then a plain `x`, and `M-ESC :`);
/// under Vim the same bytes are Alt-Esc, then Alt-`x`. Read from the editor's input log (an Esc key is an
/// ESC note, any other event a `.`): what the keymap then does with them is `feed_emacs`'s (its `M-ESC`
/// prefix map is #2710).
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
        ed.raw_chunks(&[b"\x07"]); // C-g: whatever it started
    }
    drop(ed);

    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one\n", "", &[]);
    let (e, dots) = (ed.notes(ESC), ed.notes(b'.'));
    ed.send_noted(b"\x1b\x1b\x1bx", b'.');
    assert_eq!(ed.notes(ESC) - e, 1, "Vim: Alt-Esc");
    assert_eq!(ed.notes(b'.') - dots, 1, "Vim: then Alt-x");
}

/// Emacs, outside the editing keymap: a lone Esc in the `M-x` minibuffer cancels it after
/// `emacs.read_key_delay` (ruse's deliberate deviation: Emacs 31.1 holds it, so `M-x`, ESC, 300 ms, `f`
/// reads `M-f`), and the key after it reaches the buffer.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn a_lone_esc_cancels_the_minibuffer_after_read_key_delay() {
    let dir = Scratch::new();
    let mut ed = editor(&dir, b"one two\n", "", &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1bx", b'.'); // M-x
    ed.raw_chunks(&[b"\x1b", b"u"]);
    assert_eq!(finish(ed, &dir, EMACS_SAVE_QUIT), "uone two\n");
}

/// The 50 ms floor for a partial of two or more bytes outside the editing keymap (R3 round 4): in the `M-x`
/// minibuffer with `emacs.read_key_delay` 0, a split `ESC [`|`B` is still Down, not a cancel and then `B`
/// typed, so the command name after it runs.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "needs the editor's input log")]
fn a_split_arrow_in_the_minibuffer_is_one_key() {
    let dir = Scratch::new();
    let toml = "[emacs]\nread_key_delay = 0\n";
    let mut ed = editor(&dir, b"one two\n", toml, &["RUSE_PROFILE=emacs"]);
    ed.send_noted(b"\x1bx", b'.'); // M-x
    ed.send_noted(b"\x1b[", b'p');
    ed.raw_chunks(&[b"B", b"upcase-word\r"]);
    assert_eq!(finish(ed, &dir, EMACS_SAVE_QUIT), "ONE two\n");
}

/// R4: the terminal's other side gone with no SIGHUP (the slave is the editor's stdio but not its
/// controlling terminal; macOS gives EOF, Linux EIO) ends the session through the normal exit path: status
/// 1, the modified buffer journaled with reason `input_eof`, not a signal death and not a spin.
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
    ed.read_for(Duration::from_millis(300));
    ed.hang_up();
    assert_eq!(ed.exit_within(HANG_GUARD), Some(1), "the exit status");
    let text = String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()).into_owned();
    assert!(
        text.lines()
            .any(|l| l.contains("recover.written") && l.contains("input_eof")),
        "the rescue's reason is input_eof:\n{text}"
    );
}

/// R4: where the terminal confirms mode 2048, the in-band report (`CSI 48 ; rows ; cols ; … t`) is the
/// resize source and a SIGWINCH is ignored, as nvim (`tui.c:822-830`): the SIGWINCH for 40 rows draws
/// nothing at row 40; the report then does (the pass it brings reads the terminal's size).
#[test]
fn the_inband_resize_report_is_the_source_under_mode_2048() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\n");
    let mut ed = OnSlave::start(&dir, &[Path::new("f.txt")], &[], &[2048]);
    ed.wait_for(b"\x1b[?2048h"); // pushed: the terminal confirmed it
    ed.read_for(Duration::from_millis(500)); // the start-up frames
    ed.resize_and_signal(40, 80);
    ed.read_for(Duration::from_millis(500));
    assert!(
        !support::contains(ed.output(), b"\x1b[40;"),
        "a SIGWINCH under 2048 is no resize"
    );
    ed.send(b"\x1b[48;40;80;0;0t");
    ed.wait_for(b"\x1b[40;");
}

/// Without mode 2048, a SIGWINCH is the resize: the reader's signal pipe (ruse's own SIGWINCH handler). The
/// signal goes once the first frame is drawn (the probe answered: the reader is open); a debug build's input
/// log shows the resize was read as an event, not met by a later pass that reads the size anyway.
#[test]
fn a_sigwinch_is_the_resize_without_mode_2048() {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\n");
    let log = dir.0.join("input.log");
    let log_env = log.to_str().expect("a UTF-8 scratch path").to_owned();
    let env = [("RUSE_DEBUG_INPUT_LOG", log_env.as_str())];
    let mut ed = OnSlave::start(&dir, &[Path::new("f.txt")], &env, &[]);
    ed.wait_for(b"NORMAL"); // the first frame, the probe's DA1 answered
    ed.resize_and_signal(30, 80);
    ed.wait_for(b"\x1b[30;");
    if cfg!(debug_assertions) {
        let read = std::fs::read(&log).unwrap_or_default();
        assert_eq!(read, b".", "the resize is the one event read");
    }
}
