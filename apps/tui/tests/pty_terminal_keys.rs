//! Key routing in a `:terminal` buffer (F-011) through the real binary on an 80x24 PTY: what a key does
//! once the child has exited, and the Normal grammar in Terminal-Normal mode. The child is `/bin/sh`
//! (the harness sets no SHELL). Expected results were captured from nvim 0.12.6 (`nvim --clean` in tmux
//! at 80x24, `:terminal sh`); the nvim oracle has no `:terminal` support, so there is no oracle fixture.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::Duration;
use support::{Editor, Scratch};

/// `CTRL-\ CTRL-N` in the legacy key encoding (0x1c 0x0e).
const TO_NORMAL: &str = "\u{1c}\u{e}";

/// `:w`, then the file's bytes once the editor reports the write. The editor's `written` reply is the
/// condition, not a fixed poll of the file (#2136): `:w` fsyncs the file and its directory, which disk
/// traffic on a loaded machine slows, and a poll that ran out read the old text.
fn written(ed: &mut Editor, file: &Path) -> Vec<u8> {
    ed.keys_then_wait_for(":w\r", "written");
    std::fs::read(file).unwrap_or_default()
}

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
    ed.keys("ay\u{1b}");
    assert_eq!(written(&mut ed, &file), b"oyne\n");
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
    ed.keys("ay\u{1b}");
    assert_eq!(written(&mut ed, &file), b"oyne\n");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

// ---- The Normal grammar in Terminal-Normal (#1781) ----------------------------------------------------

/// The shell prompt the Terminal-Normal tests set, so the lines they yank are the same on every platform.
const PROMPT: &str = "PS1=P> ";

/// Start ruse on `f.txt` holding `one`, open a `:terminal` whose shell prompts `P> `, and run `line` in it,
/// waiting until its output has all been drawn: `last`, its last line, on a row of its own with the next
/// prompt below it (#1913). Waiting for `last` alone is met by the echoed command line (`P> seq 1 50`
/// holds `50`) before any output has arrived.
fn terminal_after(dir: &Scratch, line: &str, last: &str) -> (Editor, std::path::PathBuf) {
    let file = dir.file("f.txt", b"one\n");
    let mut ed = Editor::start_env(dir, &[Path::new("f.txt")], &[PROMPT]);
    ed.keys_then_wait_for(":terminal\r", "P>");
    ed.keys(&format!("{line}\r"));
    let done = support::wait_until(Duration::from_secs(10), || {
        ed.rows()
            .windows(2)
            .any(|w| w[0].trim_end() == last && w[1].trim_end() == "P>")
    });
    assert!(done, "no {last:?} above a prompt: {:#?}", ed.rows());
    (ed, file)
}

/// Yank with `keys` in Terminal-Normal into register `a`, then put it below the file's first line and
/// write it ([`written`]), and check the file holds `want`. A mismatch shows the screen, so a wrong
/// yank tells itself apart from a slow write.
fn yank_in_terminal_normal(ed: &mut Editor, file: &Path, keys: &str, want: &[u8]) {
    ed.keys_then_wait_for(&format!("{TO_NORMAL}{keys}:b1\r"), "f.txt");
    ed.keys("\"ap");
    let got = written(ed, file);
    assert_eq!(
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(want),
        "after {keys:?}: {:#?}",
        ed.rows()
    );
}

/// nvim: Terminal-Normal is ordinary Normal mode, so `"ayy` yanks the cursor line into register `a`. On
/// entry the cursor is on the grid's cursor, the prompt line (#1007), so `"ap` puts `P> ` below the
/// file's first line. The register and operator used to be dropped between keys (#1781).
#[test]
fn a_registered_yank_in_terminal_normal_fills_the_register() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal_after(&dir, "echo hi", "hi");
    yank_in_terminal_normal(&mut ed, &file, "\"ayy", b"one\nP> \n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

// ---- Terminal-Normal over the scrollback and screen (#1007) -------------------------------------------

// nvim 0.12.6 (`nvim --clean`, `:terminal sh` at 80x24, probed over `--listen`): Terminal-Normal's buffer
// holds the scrollback rows, then every screen row; `seq 1 50` leaves its command line and `1`..`29` in the scrollback. The
// cursor starts on the grid's cursor and the window on the screen rows; `/`, counts and yanks work over
// them; new output keeps arriving; a change is E21 ('nomodifiable').

/// `/^25` finds a line that scrolled off the screen, and `"ayy` yanks it.
#[test]
fn a_search_in_terminal_normal_reaches_the_scrollback() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal_after(&dir, "seq 1 50", "50");
    yank_in_terminal_normal(&mut ed, &file, "/^25\r\"ayy", b"one\n25\n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: entering Terminal-Normal does not scroll: the window still shows the screen rows (`30`..`50`
/// and the prompt; `w0` is line 31 of 52), the cursor on the prompt.
#[test]
fn entering_terminal_normal_keeps_the_screen_in_view() {
    let dir = Scratch::new();
    let (mut ed, _) = terminal_after(&dir, "seq 1 50", "50");
    ed.keys_then_wait_for(TO_NORMAL, "NORMAL");
    let rows = ed.rows();
    assert_eq!(rows[0].trim_end(), "30", "{rows:#?}");
    assert_eq!(rows[21].trim_end(), "P>", "{rows:#?}");
    assert_eq!(ed.cursor().0, 21, "the cursor is on the prompt row");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// `gg` goes to the oldest line, and a count moves from it: `gg4j` is the line `4` (line 1 is the
/// command line `P> seq 1 50`), and `"a2yy` yanks it and `5`.
#[test]
fn counts_and_motions_in_terminal_normal_walk_the_lines() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal_after(&dir, "seq 1 50", "50");
    yank_in_terminal_normal(&mut ed, &file, "gg4j\"a2yy", b"one\n4\n5\n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

// ---- 'scrollback' (#1847) ------------------------------------------------------------------------------

// nvim 0.12.6 (`nvim --clean`): 'scrollback' is buffer-local; a new terminal takes the global value
// (-1: 10000); lowering it on a live terminal drops the oldest rows at once; once the scrollback is
// full, a cursor above the last line stays on its text while the oldest lines go.

/// `:setlocal scbk=3` after `seq 1 50` keeps `27`..`29` above the screen, so `gg` is on `27`.
#[test]
fn lowering_scrollback_drops_the_oldest_lines() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal_after(&dir, "seq 1 50", "50");
    ed.keys_then_wait_for(&format!("{TO_NORMAL}:set scbk?\r"), "scrollback=10000");
    ed.keys_then_wait_for(":setlocal scbk=3\r:set scbk?\r", "scrollback=3");
    yank_in_terminal_normal(&mut ed, &file, "gg\"ayy", b"one\n27\n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// `:set scbk=5` before `:terminal` gives it 5 rows: after `seq 1 50` and `MARK`, about `26`..`30`. The
/// cursor goes to `30` by searching for it, then the 3 rows `100`..`102` scroll off drop 3 lines and the
/// cursor stays on `30`, 3 lines higher (it would be on `33` were it kept on its line number).
///
/// Where `30` sits depends on how many rows had scrolled by the time Terminal-Normal took its snapshot
/// (the shell's first prompt, the terminal's resize to its window, how the PTY output was chunked), so
/// the test reads the line it found and waits for that line minus 3, rather than assuming line 5
/// (#2110: a run read `31` after `gg4j`, the scrollback one row further along).
#[test]
fn a_cursor_stays_on_its_text_while_a_full_scrollback_drops_lines() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"one\n");
    let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], &[PROMPT]);
    ed.keys(":set scbk=5\r");
    ed.keys_then_wait_for(":terminal\r", "P>");
    // One command line, so no echo scrolls the screen once `MARK` is drawn. A live terminal never goes
    // quiet, so `keys` would settle past the sleep: send without settling.
    ed.send(b"seq 1 50; echo MA''RK; sleep 2; seq 100 102\r");
    ed.wait_for("MARK");
    ed.send(format!("{TO_NORMAL}gg/^30\r").as_bytes());
    // The line `30` is on, as `:.=` reports it on the message row (bounded, #1913).
    ed.send(b":.=\r");
    let mut found = None;
    support::wait_until(Duration::from_secs(5), || {
        found = ed.rows()[23].trim_end().parse::<usize>().ok();
        found.is_some()
    });
    let found = found.unwrap_or_else(|| panic!("no `:.=` line: {:#?}", ed.rows()));
    assert!(
        found > 3,
        "`30` is on line {found}: the 3 drops would take it: {:#?}",
        ed.rows()
    );
    // The window follows the cursor, so `102` is never drawn: ask `:.=` until the drop has moved the
    // cursor up 3 lines, rather than sleeping past the shell's `sleep 2`.
    let want = (found - 3).to_string();
    let moved = support::wait_until(Duration::from_secs(10), || {
        ed.send(b":.=\r");
        support::wait_until(Duration::from_millis(500), || {
            ed.rows()[23].trim_end() == want
        })
    });
    assert!(
        moved,
        "the cursor never reached line {}: {:#?}",
        found - 3,
        ed.rows()
    );
    yank_in_terminal_normal(&mut ed, &file, "\"ayy", b"one\n30\n");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// The terminal's lines are 'nomodifiable': `x` is E21 and changes nothing.
#[test]
fn a_change_in_terminal_normal_is_e21() {
    let dir = Scratch::new();
    let (mut ed, _) = terminal_after(&dir, "echo hi", "hi");
    ed.keys_then_wait_for(&format!("{TO_NORMAL}x"), "E21");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// Output that arrives in Terminal-Normal reaches its lines: `?^LATE` finds it and `"ayy` yanks it. Then
/// `i` resumes Terminal mode at the prompt.
#[test]
fn output_keeps_arriving_in_terminal_normal() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"one\n");
    let out = dir.path("out.txt");
    let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], &[PROMPT]);
    ed.keys_then_wait_for(":terminal\r", "P>");
    ed.keys(&format!("sleep 1; echo LA''TE\r{TO_NORMAL}"));
    ed.wait_for("LATE");
    // A live terminal never goes quiet, so each settle runs to the harness's limit: type it at once.
    ed.keys("?^LATE\r\"ayyiecho ok > out.txt\r");
    assert_eq!(support::wait_for_file(&out, b"ok\n"), b"ok\n");
    ed.keys_then_wait_for(&format!("{TO_NORMAL}:b1\r"), "f.txt");
    ed.keys("\"ap");
    assert_eq!(written(&mut ed, &file), b"one\nLATE\n");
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
    ed.keys("ay\u{1b}");
    assert_eq!(written(&mut ed, &file), b"oyne\n");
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

// ---- The exit notice is an overlay (#1834) -------------------------------------------------------------

/// nvim 0.12.7 shows `[Process exited N]` as an overlay extmark one line below the cursor: the buffer's
/// lines are the child's output only. So in Terminal-Normal the notice is painted but `yG` from the top
/// copies the shell's lines without it.
#[test]
fn the_exit_notice_is_not_yanked() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    ed.keys(TO_NORMAL);
    assert!(
        ed.rows().concat().contains("[Process exited 1]"),
        "Terminal-Normal paints the notice: {:#?}",
        ed.rows()
    );
    ed.keys("ggyG:e f.txt\rGp:w\r");
    let mut text = String::new();
    let written = support::wait_until(Duration::from_secs(10), || {
        text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        text.contains("exit 1")
    });
    assert!(written, "the yank was not put: {text:?}");
    assert!(!text.contains("Process"), "the notice was yanked: {text:?}");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
