//! Suspend and resume on a real PTY (#988), as nvim v0.12.6's `tui_suspend` does them (probed with
//! `nvim --clean` in tmux): CTRL-Z (or `:suspend`) pops every mode the guard pushed, leaves the alternate
//! screen and raw mode, prints nothing, and stops the process group with SIGTSTP; SIGCONT (the shell's
//! `fg`) enters raw mode and the alternate screen again, pushes the same modes and redraws the whole screen.
//! What the session does before (the `'autowrite'`, the operator dropped) is `tests/suspend.rs`.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the test stops the editor under test (a job of its harness) with SIGTSTP"
)]
#![cfg(unix)]

use crate::support;

use std::path::Path;
use std::time::Duration;

use support::{Editor, Scratch};

const LEAVE_ALT: &str = "\u{1b}[?1049l";
const ENTER_ALT: &str = "\u{1b}[?1049h";
const SHOW_CURSOR: &str = "\u{1b}[?25h";
const MOK_ON: &str = "\u{1b}[>4;2m";
const MOK_OFF: &str = "\u{1b}[>4;0m";
/// How long a job report may take: every wait here expects one, so the bound is a liveness guard
/// ([`support::HANG_GUARD`]), not a latency check (#2297).
const REPORT_WAIT: Duration = support::HANG_GUARD;

/// The DEC private modes `out` sets (`CSI ? n h`), other than the alternate screen and the cursor: what the
/// guard pushed from its capability ledger.
fn pushed_modes(out: &str) -> Vec<String> {
    let mut modes = Vec::new();
    for part in out.split("\u{1b}[?").skip(1) {
        let n: String = part.chars().take_while(char::is_ascii_digit).collect();
        if !n.is_empty()
            && part[n.len()..].starts_with('h')
            && n != "1049"
            && n != "25"
            && !modes.contains(&n)
        {
            modes.push(n);
        }
    }
    modes
}

/// Whether the terminal is in raw mode: no canonical input, no echo, no signal keys.
fn raw(t: &libc::termios) -> bool {
    t.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG) == 0
}

#[test]
fn ctrl_z_stops_with_the_terminal_restored_and_sigcont_enters_it_again() {
    let dir = Scratch::new();
    dir.file("a.txt", b"hello\n");
    let (mut ed, mut job) = Editor::start_job(&dir, &[Path::new("a.txt")]);
    ed.wait_for("hello");
    let start = ed.screen_bytes();
    let modes = pushed_modes(&start);
    assert!(
        modes.contains(&"2004".to_string()),
        "bracketed paste is pushed at start: {modes:?}"
    );
    assert!(raw(&ed.slave_termios()), "raw while editing");

    let mark = ed.mark();
    ed.send(b"\x1a"); // CTRL-Z
    assert_eq!(
        job.next_report(REPORT_WAIT),
        Some(b'S'),
        "waitpid(WUNTRACED) sees ruse stopped"
    );
    let out = ed.wait_for_after(mark, LEAVE_ALT);
    let suspend = &out[mark..];
    for n in &modes {
        let pop = format!("\u{1b}[?{n}l");
        let at = suspend.find(&pop);
        assert!(at.is_some(), "mode {n} is popped: {suspend:?}");
        assert!(
            at < suspend.find(LEAVE_ALT),
            "mode {n} is popped before the alternate screen is left"
        );
    }
    // modifyOtherKeys (the harness answers DA1 with no kitty reply, RFC-0030 R6) is reset before the stop.
    assert!(
        start.contains(MOK_ON),
        "modifyOtherKeys is requested at start"
    );
    let reset = suspend.find(MOK_OFF);
    assert!(
        reset.is_some() && reset < suspend.find(LEAVE_ALT),
        "modifyOtherKeys is reset before the alternate screen is left: {suspend:?}"
    );
    let left = suspend.rfind(LEAVE_ALT).unwrap();
    assert!(suspend[left..].contains(SHOW_CURSOR), "the cursor is shown");
    assert!(
        !raw(&ed.slave_termios()),
        "the shell gets a cooked terminal"
    );
    assert!(ed.is_running());

    let mark = ed.mark();
    job.signal_group(libc::SIGCONT);
    // Continued: the whole screen is drawn again, after the alternate screen and the modes.
    let out = ed.wait_for_after(mark, "hello");
    let resume = &out[mark..];
    let entered = resume.find(ENTER_ALT);
    assert!(entered.is_some(), "the alternate screen again: {resume:?}");
    for n in &modes {
        let push = format!("\u{1b}[?{n}h");
        assert!(
            resume.contains(&push),
            "mode {n} is pushed again: {resume:?}"
        );
    }
    assert!(
        resume.contains(MOK_ON),
        "modifyOtherKeys is requested again"
    );
    assert!(
        resume.find("hello") > entered,
        "redrawn on the alternate screen"
    );
    assert!(raw(&ed.slave_termios()), "raw again");

    // Still the same session: a second suspend works too, then a quit.
    ed.keys(":sus\r");
    assert_eq!(job.next_report(REPORT_WAIT), Some(b'S'), ":sus stops too");
    let mark = ed.mark();
    job.signal_group(libc::SIGCONT);
    ed.wait_for_after(mark, ENTER_ALT);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
    // The quit after two resumes still hands the terminal back: the restore was armed again on each resume.
    ed.assert_restored("quit after a resume");
}

/// A group the kernel does not let stop (the harness's ruse leads its own session, an orphaned group):
/// the suspend restores the terminal, returns at once, and the editor goes on with the screen redrawn.
#[test]
fn a_suspend_that_cannot_stop_redraws_at_once() {
    let dir = Scratch::new();
    dir.file("a.txt", b"hello\n");
    let mut ed = Editor::start(&dir, &[Path::new("a.txt")]);
    ed.wait_for("hello");
    let mark = ed.mark();
    ed.keys(":suspend\r");
    let out = ed.wait_for_after(mark, ENTER_ALT);
    let after = &out[mark..];
    assert!(after.find(LEAVE_ALT) < after.find(ENTER_ALT));
    ed.wait_for_after(mark, "hello");
    assert!(ed.is_running());
    assert!(raw(&ed.slave_termios()));
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// An external SIGTSTP (#1793, `kill -TSTP`) suspends as CTRL-Z does, as Vim 9.1 does it: the terminal is
/// restored before the stop and entered again on SIGCONT. Like Vim's (`ex_stop` with `forceit`), it is
/// `:stop!`: neither `'autowrite'` nor `'autowriteall'` writes (#1908; `awa` implies `aw`). nvim 0.12.6
/// ignores the signal (its server writes under `'autowriteall'`); ruse follows Vim on purpose.
#[test]
fn an_external_sigtstp_suspends_with_the_terminal_restored() {
    let dir = Scratch::new();
    let file = dir.file("a.txt", b"hello\n");
    let (mut ed, mut job) = Editor::start_job(&dir, &[Path::new("a.txt")]);
    ed.wait_for("hello");
    ed.keys(":set awa\rx");
    ed.wait_for("ello");
    for round in 0..2 {
        let mark = ed.mark();
        // SAFETY: a plain kill to the job's pid, which the leader has not reported ended.
        unsafe {
            libc::kill(job.pid, libc::SIGTSTP);
        }
        assert_eq!(
            job.next_report(REPORT_WAIT),
            Some(b'S'),
            "round {round}: ruse stopped"
        );
        let out = ed.wait_for_after(mark, LEAVE_ALT);
        assert!(out[mark..].contains(SHOW_CURSOR), "the cursor is shown");
        assert!(
            !raw(&ed.slave_termios()),
            "round {round}: the shell gets a cooked terminal"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"hello\n", "no autowrite");
        let mark = ed.mark();
        job.signal_group(libc::SIGCONT);
        let out = ed.wait_for_after(mark, "ello");
        assert!(
            out[mark..].contains(ENTER_ALT),
            "the alternate screen again"
        );
        assert!(raw(&ed.slave_termios()), "round {round}: raw again");
    }
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}
