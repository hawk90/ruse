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

/// Start ruse on `f.txt` holding `text`, open a `:terminal`, and end its shell with `exit 1`: a non-zero
/// exit keeps the buffer and its notice (a plain shell that exits 0 closes at once, #1818).
fn exited_terminal(dir: &Scratch, text: &str) -> (Editor, std::path::PathBuf) {
    let file = dir.file("f.txt", text.as_bytes());
    let mut ed = Editor::start(dir, &[Path::new("f.txt")]);
    ed.keys_then_wait_for(":terminal\r", "$");
    ed.keys_then_wait_for("exit 1\r", "[Process exited 1]");
    (ed, file)
}

// ---- A terminal whose child exited (#1816) ------------------------------------------------------------

/// nvim: after `[Process exited 1]`, `CTRL-\ CTRL-N` leaves the buffer in Terminal-Normal and `:qa!`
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

// ---- The Normal grammar in Terminal-Normal (#1781) ----------------------------------------------------

/// nvim: Terminal-Normal is ordinary Normal mode, so `"ayy` yanks the cursor line into register `a`.
/// The terminal's document is empty in ruse (scrollback is #1007), so the yank is one empty line, which
/// `"ap` puts below the file's first line. The register and operator used to be dropped between keys.
#[test]
fn a_registered_yank_in_terminal_normal_fills_the_register() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"one\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.keys_then_wait_for(":terminal\r", "$");
    ed.keys_then_wait_for(&format!("{TO_NORMAL}\"ayy:b1\r"), "f.txt");
    ed.keys("\"ap:w\r");
    assert_eq!(support::wait_for_file(&file, b"one\n\n"), b"one\n\n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: `2:` in Terminal-Normal opens the command line with the count as a range, `:.,.+1`. ruse seeds
/// the same lines as absolute numbers, `:1,2`, as it does in Normal. The count used to be dropped before
/// the `:`, which opened a bare `:`.
#[test]
fn a_count_in_terminal_normal_reaches_the_next_key() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys_then_wait_for(":terminal\r", "$");
    ed.keys_then_wait_for(&format!("{TO_NORMAL}2:"), ":1,2");
    ed.keys("\u{1b}:qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: a selection's `<Esc>` on a terminal buffer leaves it in Terminal-Normal (`nt`), so `i` resumes
/// Terminal and the shell line runs (#1831). ruse left it in plain Normal, where `i` entered Insert.
#[test]
fn a_selection_escape_in_terminal_normal_stays_in_terminal_normal() {
    let dir = Scratch::new();
    let out = dir.path("out.txt");
    let mut ed = Editor::start(&dir, &[]);
    ed.keys(&format!(
        ":terminal\r{TO_NORMAL}v\u{1b}iecho ok > out.txt\r"
    ));
    assert_eq!(support::wait_for_file(&out, b"ok\n"), b"ok\n");
    ed.keys(&format!("{TO_NORMAL}:qa!\r"));
    assert_eq!(ed.exit_status(), 0);
}

// ---- A paste into a terminal whose child exited (#1832) -----------------------------------------------

/// A bracketed paste of `XY`, as the host terminal sends it.
const PASTE_XY: &[u8] = b"\x1b[200~XY\x1b[201~";

/// nvim 0.12.6 (`nvim --clean`, probed over `--listen`): a paste into a terminal whose child exited is
/// dropped without a message in Terminal mode, and the terminal stays open (a paste is not a key, so it
/// does not close it). The next key closes it and is used up; the paste reaches no buffer.
#[test]
fn a_paste_after_exit_is_dropped_and_keeps_the_terminal() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    ed.raw_chunks(&[PASTE_XY]);
    assert!(
        ed.rows().concat().contains("[Process exited 1]"),
        "the paste closed the terminal: {:#?}",
        ed.rows()
    );
    // `i` closes the terminal; were it closed already, `i` would insert `ay` before `one`.
    ed.keys("i");
    ed.keys("ay\u{1b}:w\r");
    assert_eq!(support::wait_for_file(&file, b"oyne\n"), b"oyne\n");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: the same in Terminal-Normal after the exit: the paste is dropped and the buffer stays open in
/// Terminal-Normal, so `:qa!` quits and the file is untouched.
#[test]
fn a_paste_after_exit_in_terminal_normal_is_dropped() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    ed.keys(TO_NORMAL);
    ed.raw_chunks(&[PASTE_XY]);
    assert!(
        ed.rows().concat().contains("[Process exited 1]"),
        "the paste closed the terminal: {:#?}",
        ed.rows()
    );
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"one\n");
}
