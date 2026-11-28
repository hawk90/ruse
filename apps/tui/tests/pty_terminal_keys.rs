//! Key routing in a `:terminal` buffer (F-011) through the real binary on an 80x24 PTY: what a key does
//! once the child has exited, and the Normal grammar in Terminal-Normal mode. The child is `/bin/sh`
//! (the harness sets no SHELL). Expected results were captured from nvim 0.12.6 (`nvim --clean` in tmux
//! at 80x24, `:terminal sh`); the nvim oracle has no `:terminal` support, so there is no oracle fixture.

#![cfg(unix)]

mod support;

use std::path::Path;
use support::{Editor, Scratch};

/// `CTRL-\ CTRL-N` in the legacy key encoding (0x1c 0x0e).
const TO_NORMAL: &str = "\u{1c}\u{e}";

/// Start ruse on `f.txt` holding `text`, open a `:terminal`, and end its shell with `exit`.
fn exited_terminal(dir: &Scratch, text: &str) -> (Editor, std::path::PathBuf) {
    let file = dir.file("f.txt", text.as_bytes());
    let mut ed = Editor::start(dir, &[Path::new("f.txt")]);
    ed.keys_then_wait_for(":terminal\r", "$");
    ed.keys_then_wait_for("exit\r", "[process exited]");
    (ed, file)
}

// ---- A terminal whose child exited (#1816) ------------------------------------------------------------

/// nvim: after `[Process exited 0]`, `CTRL-\ CTRL-N` leaves the buffer in Terminal-Normal and `:qa!`
/// quits. Before #1733 guarded the `i`/`a`/`A` resume, the `a` of `:qa!` resumed Terminal mode from the
/// open command line, so the editor never quit.
#[test]
fn ctrl_backslash_ctrl_n_after_exit_then_qa_quits() {
    let dir = Scratch::new();
    let (mut ed, _) = exited_terminal(&dir, "one\n");
    ed.keys(&format!("{TO_NORMAL}:qa!\r"));
    assert_eq!(ed.exit_status(), 0, "`:qa!` did not quit");
}

/// nvim: in Terminal mode after the exit, any key closes the terminal buffer and is used up; the window
/// shows the file again, in Normal mode. Here `i` closes it, so `ay<Esc>` appends after the `o`.
#[test]
fn a_key_after_exit_closes_the_terminal_and_is_used_up() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    ed.keys("i");
    ed.keys("ay\u{1b}:w\r");
    assert_eq!(support::wait_for_file(&file, b"oyne\n"), b"oyne\n");
    ed.keys_then_wait_for(":ls\r", "f.txt");
    assert!(
        !ed.rows().concat().contains("[terminal]"),
        "the terminal buffer is gone: {:#?}",
        ed.rows()
    );
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: `CTRL-\` after the exit still waits for its second key, and a key other than `CTRL-N` closes
/// the terminal (the `CTRL-\` and the key are both used up).
#[test]
fn ctrl_backslash_then_another_key_after_exit_closes_the_terminal() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    ed.keys("\u{1c}i");
    ed.keys("ay\u{1b}:w\r");
    assert_eq!(support::wait_for_file(&file, b"oyne\n"), b"oyne\n");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}
