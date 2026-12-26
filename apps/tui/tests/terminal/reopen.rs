//! The editor reads a private, non-blocking open of its terminal (RFC-0030 slice 0, #2525, INV-WAKE).
//!
//! The rule: the editor's terminal input fd never blocks the loop. ruse opens its terminal device again
//! (`O_NONBLOCK`) and puts that open on fd 0, so crossterm's inner read returns `EAGAIN` instead of waiting
//! for the byte that would complete a partial escape sequence; the shell's open of the terminal (fd 1, fd 2
//! and the parent's) is never modified, so no exit path, SIGKILL included, has anything to restore.

#![cfg(unix)]

use crate::support;

use std::path::Path;
use std::time::Duration;

use support::{Editor, Scratch, HANG_GUARD, NO_IDLE_READ};

/// After `i` and a lone partial escape sequence, a resize repaints: the loop is back in its wait, not in a
/// read blocked on the byte that would complete the partial. Each partial runs in its own editor, since
/// the partial is still held (its key is slice 2a's, #2627). The new last row (30) is drawn only by the
/// resize's repaint: an event, waited for under the hang guard. Fails on `645b0167` (no repaint until another
/// byte completes an event) and with `O_NONBLOCK` dropped from the reopen.
#[test]
fn a_partial_escape_sequence_does_not_block_a_resize() {
    for partial in [&b"\x1b["[..], b"\x1bO"] {
        let dir = Scratch::new();
        dir.file("f.txt", b"one\n");
        // Nothing but the terminal is read while the partial goes in, so `send_read`'s `rchar` proof holds
        // on Linux: no idle disk check (the one reader an idle editor runs by itself).
        let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], &[NO_IDLE_READ]);
        ed.keys("i");
        ed.wait_for("INSERT");
        ed.send_read(partial);
        let mark = ed.mark();
        ed.resize(30, 100);
        // crossterm's `MoveTo` to row 30 (1-based), reachable only on the resized screen.
        ed.wait_for_after(mark, "\x1b[30;");
    }
}

/// The shell's fd 0, shared with the editor's fd 1 and 2, is still blocking after the editor ends, by a
/// quit and by SIGKILL, which runs nothing in the process: the editor never set `O_NONBLOCK` on it, so there
/// was nothing to restore. Read by the job shell on its own fd 0 ([`support::Job::shell_fd0_blocking`]).
/// Fails when the reopen is replaced by `fcntl(0, F_SETFL, O_NONBLOCK)` (nvim's way, which leaks on SIGKILL).
#[test]
fn the_shells_terminal_stays_blocking_after_the_editor_ends() {
    const REPORT_WAIT: Duration = HANG_GUARD;
    for kill in [true, false] {
        let what = if kill { "SIGKILL" } else { ":q" };
        let dir = Scratch::new();
        dir.file("a.txt", b"one\n");
        let (mut ed, mut job) = Editor::start_job(&dir, &[Path::new("a.txt")]);
        ed.wait_for("one");
        if kill {
            job.signal_group(libc::SIGKILL);
        } else {
            ed.keys(":q\r");
        }
        assert_eq!(
            job.shell_fd0_blocking(REPORT_WAIT),
            Some(true),
            "{what}: the shell's fd 0 is still blocking"
        );
        let want = if kill { 128 + libc::SIGKILL } else { 0 };
        assert_eq!(ed.exit_status(), want, "{what}: the job's status");
    }
}

/// The off switch end to end (RFC-0030 § Rollback): under `RUSE_TTY_REOPEN=0` the editor leaves fd 0 as the
/// shell's open and logs `degrade terminal tty_reopen off`; by default the reopen succeeds and logs nothing.
/// The reopen runs before raw mode and the log sink writes synchronously, so once the first frame is drawn
/// ([`Editor::start_env`] waits for it) the line is in the file or never will be: an event, not a wait for
/// absence. That the switched-off editor then blocks on a partial is not checked here: it would need a
/// wait for a repaint that must not come, which no event bounds; the fail-on-main run of
/// [`a_partial_escape_sequence_does_not_block_a_resize`] is that behaviour.
#[test]
fn the_off_switch_keeps_the_shells_open_and_says_so() {
    for off in [true, false] {
        let dir = Scratch::new();
        dir.file("f.txt", b"one\n");
        let log = dir.path("ruse.log");
        let log_env = format!("RUSE_LOG={}", log.display());
        let mut env = vec![log_env.as_str()];
        if off {
            env.push("RUSE_TTY_REOPEN=0");
        }
        let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], &env);
        ed.wait_for("one");
        let text = String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()).into_owned();
        let line = text.lines().find(|l| l.contains("tty_reopen"));
        if off {
            let line =
                line.unwrap_or_else(|| panic!("RUSE_TTY_REOPEN=0: no tty_reopen line in\n{text}"));
            assert!(
                line.contains("degrade") && line.contains("terminal") && line.contains("off"),
                "RUSE_TTY_REOPEN=0: {line}"
            );
        } else {
            assert_eq!(line, None, "default: the reopen succeeds and logs nothing");
        }
    }
}
