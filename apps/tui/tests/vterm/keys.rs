//! Key routing in a `:terminal` buffer (F-011) through the real binary on an 80x24 PTY: what a key does
//! once the child has exited, and the Normal grammar in Terminal-Normal mode. The child is `/bin/sh`
//! (the harness sets no SHELL). Expected results were captured from nvim 0.12.6 (`nvim --clean` in tmux
//! at 80x24, `:terminal sh`); the nvim oracle has no `:terminal` support, so there is no oracle fixture.

#![cfg(unix)]

use crate::support;

use std::path::Path;
use std::time::{Duration, Instant};
use support::{Editor, Scratch, Screen, HANG_GUARD};

/// `CTRL-\ CTRL-N` in the legacy key encoding (0x1c 0x0e).
const TO_NORMAL: &str = "\u{1c}\u{e}";

/// Wait (up to [`HANG_GUARD`]) until the screen satisfies `ok`, and return its rows; fail with `what`, the
/// rows and the cursor. `ok` gets the rows and the cursor of one parse ([`Editor::screen`]), so a condition
/// on both is met by one output prefix, never by the rows of one and the cursor of a later one (#2532).
fn wait_rows(ed: &Editor, what: &str, mut ok: impl FnMut(&Screen) -> bool) -> Vec<String> {
    let start = Instant::now();
    loop {
        let screen = ed.screen();
        if ok(&screen) {
            return screen.rows;
        }
        assert!(
            start.elapsed() < HANG_GUARD,
            "{what} after {:.1?}, the cursor at {:?}: {:#?}",
            start.elapsed(),
            screen.cursor,
            screen.rows
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Type `keys`, then wait (up to [`HANG_GUARD`]) until a row the keys changed holds `text`. A row that
/// held it before the keys does not count, so a stale frame cannot meet the wait.
fn keys_then_row(ed: &mut Editor, keys: &str, text: &str) -> Vec<String> {
    let before = ed.rows();
    ed.keys(keys);
    wait_rows(
        ed,
        &format!("no new row with {text:?} after {keys:?}"),
        |rows| {
            rows.iter()
                .zip(&before)
                .any(|(row, was)| row != was && row.contains(text))
        },
    )
}

/// Wait (up to [`HANG_GUARD`]) until `path` holds `want`, and return what it holds then.
fn file_once(path: &Path, want: &[u8]) -> Vec<u8> {
    let mut got = Vec::new();
    support::wait_until(HANG_GUARD, || {
        got = std::fs::read(path).unwrap_or_default();
        got == want
    });
    got
}

/// The editor's exit status, waiting up to [`HANG_GUARD`] for it to quit.
fn quit_status(ed: &mut Editor) -> i32 {
    ed.exit_within(HANG_GUARD)
        .unwrap_or_else(|| panic!("ruse did not quit: {:#?}", ed.rows()))
}

/// `:w`, then the file's bytes once the editor reports the write. The editor's `written` reply is the
/// condition, not a fixed poll of the file (#2136): `:w` fsyncs the file and its directory, which disk
/// traffic on a loaded machine slows, and a poll that ran out read the old text.
fn written(ed: &mut Editor, file: &Path) -> Vec<u8> {
    keys_then_row(ed, ":w\r", "written");
    std::fs::read(file).unwrap_or_default()
}

/// Start ruse on `f.txt` holding `text`, open a `:terminal`, and end its shell with `exit 1`: a non-zero
/// exit keeps the buffer and its notice (a plain shell that exits 0 closes at once, #1818).
fn exited_terminal(dir: &Scratch, text: &str) -> (Editor, std::path::PathBuf) {
    let file = dir.file("f.txt", text.as_bytes());
    let mut ed = Editor::start(dir, &[Path::new("f.txt")]);
    keys_then_row(&mut ed, ":terminal\r", "$");
    keys_then_row(&mut ed, "exit 1\r", "[Process exited 1]");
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
    assert_eq!(quit_status(&mut ed), 0, "`:qa!` did not quit");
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
    // The listing's absence of the terminal is read once the listing's last row is painted (#2530): the
    // message row, which a frame paints below the rest, holds the one listed buffer, or the hit-enter
    // prompt below two.
    let before = ed.rows();
    ed.keys(":ls\r");
    let rows = wait_rows(&ed, "no `:ls` listing", |rows| {
        rows[23] != before[23] && (rows[23].contains("f.txt") || rows[23].contains("Press ENTER"))
    });
    // A terminal buffer is named `term://{cwd}//{pid}:{cmd}` (#628); no buffer is named `[terminal]`, the
    // text this used to look for, so the check could not fail.
    assert!(
        !rows.concat().contains("term://"),
        "the terminal buffer is gone: {rows:#?}"
    );
    ed.keys(":q\r");
    assert_eq!(quit_status(&mut ed), 0);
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
    assert_eq!(quit_status(&mut ed), 0);
}

// ---- The Normal grammar in Terminal-Normal (#1781) ----------------------------------------------------

/// The shell prompt the Terminal-Normal tests set, so the lines they yank are the same on every platform.
const PROMPT: &str = "PS1=P> ";

/// The environment of a Terminal-Normal test's editor: [`PROMPT`], and `ENV` naming a startup file that
/// turns the interactive shell's job control off (`set +m`). These tests read the shell's output line by
/// line, and with job control on, the shell's own diagnostics share the screen with it: under load,
/// macOS's `sh` (bash 3.2) once printed `sh: child setpgid (…): Operation not permitted` between the
/// command line and `seq`'s `1`, shifting every line by one (#1913, and a `verify --full` run in #2470).
/// The keys under test do not depend on job control.
fn shell_env(dir: &Scratch) -> [String; 2] {
    let rc = dir.file("sh.env", b"set +m\n");
    [PROMPT.to_owned(), format!("ENV={}", rc.display())]
}

/// Start ruse on `f.txt` with [`shell_env`].
fn start_terminal_editor(dir: &Scratch) -> Editor {
    let env = shell_env(dir);
    let env: Vec<&str> = env.iter().map(String::as_str).collect();
    Editor::start_env(dir, &[Path::new("f.txt")], &env)
}

/// Start ruse on `f.txt` holding `one`, open a `:terminal` whose shell prompts `P> `, and run `line` in it,
/// waiting until its output has all been drawn: `last`, its last line, on a row of its own with the next
/// prompt below it (#1913). Waiting for `last` alone is met by the echoed command line (`P> seq 1 50`
/// holds `50`) before any output has arrived.
fn terminal_after(dir: &Scratch, line: &str, last: &str) -> (Editor, std::path::PathBuf) {
    let file = dir.file("f.txt", b"one\n");
    let mut ed = start_terminal_editor(dir);
    keys_then_row(&mut ed, ":terminal\r", "P>");
    ed.keys(&format!("{line}\r"));
    wait_rows(&ed, &format!("no {last:?} above a prompt"), |rows| {
        rows.windows(2)
            .any(|w| w[0].trim_end() == last && w[1].trim_end() == "P>")
    });
    (ed, file)
}

/// Yank with `keys` in Terminal-Normal into register `a`, then put it below the file's first line and
/// write it ([`written`]), and check the file holds `want`. A mismatch shows the screen, so a wrong
/// yank tells itself apart from a slow write.
fn yank_in_terminal_normal(ed: &mut Editor, file: &Path, keys: &str, want: &[u8]) {
    keys_then_row(ed, &format!("{TO_NORMAL}{keys}:b1\r"), "f.txt");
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
    assert_eq!(quit_status(&mut ed), 0);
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
    assert_eq!(quit_status(&mut ed), 0);
}

/// nvim: entering Terminal-Normal does not scroll: the window still shows the screen rows (`30`..`50`
/// and the prompt; `w0` is line 31 of 52), the cursor on the prompt.
#[test]
fn entering_terminal_normal_keeps_the_screen_in_view() {
    let dir = Scratch::new();
    let (mut ed, _) = terminal_after(&dir, "seq 1 50", "50");
    // Terminal mode showed the same rows, so the wait needs the mode word too; and the cursor is placed
    // last in a frame, so it is part of the state waited for rather than read once `NORMAL` shows (#2136).
    ed.keys(TO_NORMAL);
    wait_rows(
        &ed,
        "Terminal-Normal does not show `30`..`50` with the cursor on the prompt row",
        |screen| {
            screen.iter().any(|r| r.contains("NORMAL"))
                && screen[0].trim_end() == "30"
                && screen[21].trim_end() == "P>"
                && screen.cursor.0 == 21
        },
    );
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// `gg` goes to the oldest line, and a count moves from it: `gg4j` is the line `4` (line 1 is the
/// command line `P> seq 1 50`), and `"a2yy` yanks it and `5`.
///
/// `gg` is checked on the screen before the count runs (#2136): a loaded run once yanked `3` and `4`, one
/// line too high, and only the file was left to show it. Now a buffer whose oldest lines are not the
/// command line and `1` fails here with the window on them, and the count is checked from a top it saw.
#[test]
fn counts_and_motions_in_terminal_normal_walk_the_lines() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal_after(&dir, "seq 1 50", "50");
    ed.keys(&format!("{TO_NORMAL}gg"));
    wait_rows(
        &ed,
        "`gg` does not show the command line and `1` at the top",
        |screen| {
            screen.iter().any(|r| r.contains("NORMAL"))
                && screen[0].trim_end() == "P> seq 1 50"
                && screen[1].trim_end() == "1"
                && screen.cursor.0 == 0
        },
    );
    yank_in_terminal_normal(&mut ed, &file, "4j\"a2yy", b"one\n4\n5\n");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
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
    keys_then_row(
        &mut ed,
        &format!("{TO_NORMAL}:set scbk?\r"),
        "scrollback=10000",
    );
    keys_then_row(&mut ed, ":setlocal scbk=3\r:set scbk?\r", "scrollback=3");
    yank_in_terminal_normal(&mut ed, &file, "gg\"ayy", b"one\n27\n");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// `:set scbk=5` before `:terminal` gives it 5 rows: after `seq 1 50` and `MARK`, about `26`..`30`. The
/// cursor goes to `30` by searching for it, then the rows `100`..`102` scroll off drop lines and the
/// cursor stays on `30`, as many lines higher (it would be on `33` were it kept on its line number).
///
/// Where `30` sits depends on how many rows had scrolled by the time Terminal-Normal took its snapshot
/// (the shell's first prompt, the terminal's resize to its window, how the PTY output was chunked), so
/// the test reads the line it found rather than assuming line 5 (#2110: a run read `31` after `gg4j`,
/// the scrollback one row further along). How many lines drop after it is the child's to say, not the
/// test's: a loaded run dropped 4, `30` reaching line 1 (#2530).
///
/// Every read is tied to the event it observes (#2530). `gg` puts line 1 on the window's top row, and a
/// drop moves the top line up with the text, so line `n` is row `n - 1` throughout: the `:.=` number
/// counts only on the frame whose row `n - 1` holds `30` with the cursor on it, and the drop is seen as
/// `30` on a higher row with the cursor on it. The yank after it is ordered behind the keys, so it reads
/// the cursor wherever later output has moved it. The test used to take any number on the message row (a
/// stale one was taken as the answer), and to re-ask `:.=` every 500 ms until one read `n - 3`: a
/// wall-clock step in place of the drop, and a count of drops the shell's output did not promise.
#[test]
fn a_cursor_stays_on_its_text_while_a_full_scrollback_drops_lines() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"one\n");
    let mut ed = start_terminal_editor(&dir);
    ed.keys(":set scbk=5\r");
    keys_then_row(&mut ed, ":terminal\r", "P>");
    // One command line, so no echo scrolls the screen once `MARK` is drawn. The last `seq` waits for `go`,
    // which the test creates once it has read where `30` is: the drop comes after, by order rather than
    // because a `sleep 2` outlasted the keys (#2297).
    ed.send(b"seq 1 50; echo MA''RK; until [ -e go ]; do sleep 0.05; done; seq 100 102\r");
    wait_rows(&ed, "no `MARK`", |rows| {
        rows.iter().any(|r| r.contains("MARK"))
    });
    ed.send(format!("{TO_NORMAL}gg/^30\r:.=\r").as_bytes());
    let mut found = 0;
    wait_rows(&ed, "no `:.=` reply on the row of `30`", |screen| {
        found = screen[23].trim_end().parse().unwrap_or(0);
        on_row(screen, found, "30")
    });
    // `seq 100 102` scrolls 3 rows after the snapshot, so `30` must start below line 3 to stay in the buffer.
    assert!(found > 3, "`30` is on line {found}: 3 drops would take it");
    // The window follows the cursor, so `102` is never drawn; a drop shows as `30` on a higher row.
    dir.file("go", b"");
    wait_rows(&ed, "the cursor did not follow `30` up", |screen| {
        (1..found).any(|line| on_row(screen, line, "30"))
    });
    yank_in_terminal_normal(&mut ed, &file, "\"ayy", b"one\n30\n");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// Whether line `line` (1-based) of a window whose top row shows line 1 holds `text`, with the cursor at
/// its start, in one parse of the output ([`Screen`], #2532).
fn on_row(screen: &Screen, line: usize, text: &str) -> bool {
    (1..=22).contains(&line)
        && screen[line - 1].trim_end() == text
        && screen.cursor == (u16::try_from(line - 1).unwrap_or(u16::MAX), 0)
}

/// The terminal's lines are 'nomodifiable': `x` is E21 and changes nothing.
#[test]
fn a_change_in_terminal_normal_is_e21() {
    let dir = Scratch::new();
    let (mut ed, _) = terminal_after(&dir, "echo hi", "hi");
    keys_then_row(&mut ed, &format!("{TO_NORMAL}x"), "E21");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// Output that arrives in Terminal-Normal reaches its lines: `?^LATE` finds it and `"ayy` yanks it. Then
/// `i` resumes Terminal mode at the prompt. `LATE` waits for a file the test creates once Terminal-Normal
/// shows, so it arrives there by order, not because a `sleep 1` outlasted the mode switch (#2297).
#[test]
fn output_keeps_arriving_in_terminal_normal() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"one\n");
    let out = dir.path("out.txt");
    let mut ed = start_terminal_editor(&dir);
    keys_then_row(&mut ed, ":terminal\r", "P>");
    ed.keys(&format!(
        "until [ -e go ]; do sleep 0.05; done; echo LA''TE\r{TO_NORMAL}"
    ));
    wait_rows(&ed, "no Terminal-Normal", |rows| {
        rows.iter().any(|r| r.starts_with("T-NORMAL  "))
    });
    dir.file("go", b"");
    wait_rows(&ed, "no `LATE`", |rows| {
        rows.iter().any(|r| r.contains("LATE"))
    });
    // A live terminal never goes quiet, so each settle runs to the harness's limit: type it at once.
    ed.keys("?^LATE\r\"ayyiecho ok > out.txt\r");
    assert_eq!(file_once(&out, b"ok\n"), b"ok\n");
    keys_then_row(&mut ed, &format!("{TO_NORMAL}:b1\r"), "f.txt");
    ed.keys("\"ap");
    assert_eq!(written(&mut ed, &file), b"one\nLATE\n");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// nvim: `2:` in Terminal-Normal opens the command line with the count as a range, `:.,.+1`. ruse seeds
/// the same lines as absolute numbers, `:1,2`, as it does in Normal. The count used to be dropped before
/// the `:`, which opened a bare `:`.
#[test]
fn a_count_in_terminal_normal_reaches_the_next_key() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    keys_then_row(&mut ed, ":terminal\r", "$");
    keys_then_row(&mut ed, &format!("{TO_NORMAL}2:"), ":1,2");
    ed.keys("\u{1b}:qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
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
    assert_eq!(file_once(&out, b"ok\n"), b"ok\n");
    ed.keys(&format!("{TO_NORMAL}:qa!\r"));
    assert_eq!(quit_status(&mut ed), 0);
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
    // No key can ask whether the terminal is still open without closing it, so the screen is not read
    // here: a read after the paste's settle proves nothing (#2530). The file does: `i` closes the
    // terminal; were it closed already, `i` would insert `ay` before `one`.
    ed.keys("i");
    ed.keys("ay\u{1b}");
    assert_eq!(written(&mut ed, &file), b"oyne\n");
    ed.keys(":q\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// nvim: the same in Terminal-Normal after the exit: the paste is dropped and the buffer stays open in
/// Terminal-Normal, so `:qa!` quits and the file is untouched.
#[test]
fn a_paste_after_exit_in_terminal_normal_is_dropped() {
    let dir = Scratch::new();
    let (mut ed, file) = exited_terminal(&dir, "one\n");
    keys_then_row(&mut ed, TO_NORMAL, "NORMAL");
    ed.raw_chunks(&[PASTE_XY]);
    // Keys are handled in order, so once `:set ts?` replies the paste has been: the screen then shows
    // whether it closed the terminal, without waiting for the output to go quiet (#2136).
    let rows = keys_then_row(&mut ed, ":set ts?\r", "tabstop=");
    assert!(
        rows.concat().contains("[Process exited 1]") && !rows.concat().contains("f.txt"),
        "the paste closed the terminal: {rows:#?}"
    );
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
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
    // Terminal mode painted the notice too, so the wait needs the mode word in the same frame (#2136).
    ed.keys(TO_NORMAL);
    wait_rows(&ed, "Terminal-Normal does not paint the notice", |rows| {
        rows.iter().any(|r| r.contains("NORMAL")) && rows.concat().contains("[Process exited 1]")
    });
    ed.keys("ggyG:e f.txt\rGp:w\r");
    let mut text = String::new();
    let written = support::wait_until(HANG_GUARD, || {
        text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        text.contains("exit 1")
    });
    assert!(written, "the yank was not put: {text:?}");
    assert!(!text.contains("Process"), "the notice was yanked: {text:?}");
    ed.keys(":qa!\r");
    assert_eq!(quit_status(&mut ed), 0);
}

/// A terminal shown in windows of 7, 7 and 6 rows takes the largest size, 7x80, and the 6-row window in
/// Terminal mode shows the grid's rows that keep the cursor in view: its prompt on the window's last row,
/// the caret after it. nvim 0.13.0 (`:terminal`, `CTRL-\ CTRL-N`, `:split` twice in tmux at 80x24) gives
/// the child the largest height and width among its windows (`terminal_check_size`) and sets each
/// window's topline to `cursor - height + 1` (`adjust_topline_cursor`). Painting the grid from its top
/// row clipped the prompt and put the caret on `END_2` (#2469); sizing to the smallest window shows
/// `6 80`.
#[test]
fn a_shorter_window_on_a_terminal_keeps_its_prompt_in_view() {
    let dir = Scratch::new();
    let (mut ed, _) = terminal_after(&dir, "echo hi", "hi");
    keys_then_row(&mut ed, &format!("{TO_NORMAL}:split\r"), "window split");
    ed.keys(":split\r");
    // Three windows: rows 0..7 and 8..15 above separators, the focused one on rows 16..22 above its bar.
    wait_rows(&ed, "no third window", |rows| {
        rows[7].starts_with('─') && rows[15].starts_with('─') && rows[22].contains("[win 3/3]")
    });
    ed.keys("iseq 60; stty size; echo END_2\r");
    let rows = wait_rows(
        &ed,
        "the 6-row window does not end on `END_2` and the prompt with the caret after it",
        |screen| {
            screen[20].trim_end() == "END_2"
                && screen[21].trim_end() == "P>"
                && screen.cursor == (21, 3)
        },
    );
    assert_eq!(
        rows[19].trim_end(),
        "7 80",
        "the largest window's size: {rows:#?}"
    );
    ed.keys(&format!("{TO_NORMAL}:qa!\r"));
    assert_eq!(quit_status(&mut ed), 0);
}
