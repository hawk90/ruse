//! Output rows and the one pager on a real 80x24 PTY (RFC-0027 §3–§4, #1678). Every screen asserted here
//! was captured from `nvim --clean` v0.12.6 in tmux at 80x24 with the same files and keys (ruse's bar for
//! nvim's status line): `f.txt` is `abc\ndef\nxyz\n` and `n.txt` holds the lines `1` to `60`. At the
//! default `'cmdheight'` 1 the bar is row 23 and the message row 24 (rows are 1-based below).

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::Duration;

use support::{Editor, Scratch};

const ESC: &str = "\u{1b}";
const HIT_ENTER: &str = "Press ENTER or type command to continue";
const MORE: &str = "-- More --";

fn start(dir: &Scratch, file: &str) -> Editor {
    dir.file("f.txt", b"abc\ndef\nxyz\n");
    let numbers: String = (1..=60).map(|n| format!("{n}\n")).collect();
    dir.file("n.txt", numbers.as_bytes());
    Editor::start(dir, &[Path::new(file)])
}

/// Wait until the screen's rows from 1-based row `first` read `want`; panic with the screen when not.
fn wait_rows(ed: &mut Editor, first: usize, want: &[&str]) {
    let ok = support::wait_until(Duration::from_secs(10), || {
        let rows = ed.rows();
        want.iter()
            .enumerate()
            .all(|(i, w)| rows[first - 1 + i].trim_end() == *w)
    });
    assert!(
        ok,
        "rows from {first} are not {want:?}:\n{}",
        ed.rows().join("\n")
    );
}

/// The numbers `from..=to`, one row each.
fn numbers(from: usize, to: usize) -> Vec<String> {
    (from..=to).map(|n| n.to_string()).collect()
}

fn wait_numbers(ed: &mut Editor, from: usize, to: usize, prompt: &str) {
    let rows = numbers(from, to);
    let mut want: Vec<&str> = rows.iter().map(String::as_str).collect();
    want.push(prompt);
    wait_rows(ed, 24 - want.len() + 1, &want);
}

/// E16, E17: `:!` shows the typed command line, then a row per output line, a trailing newline leaving
/// one blank row, then the hit-enter prompt; no output is one blank row, and a failure's `shell returned
/// N` comes on its own row.
#[test]
fn shell_output_shows_below_the_typed_line() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":!printf \"a\\nb\\nc\\n\"\r");
    wait_rows(
        &mut ed,
        18,
        &[
            "",
            ":!printf \"a\\nb\\nc\\n\"",
            "a",
            "b",
            "c",
            "",
            HIT_ENTER,
        ],
    );
    ed.keys("\r:!printf a\r");
    wait_rows(&mut ed, 21, &["", ":!printf a", "a", HIT_ENTER]);
    ed.keys("\r:!true\r");
    wait_rows(&mut ed, 21, &["", ":!true", "", HIT_ENTER]);
    ed.keys("\r:!false\r");
    wait_rows(
        &mut ed,
        20,
        &["", ":!false", "", "shell returned 1", HIT_ENTER],
    );
    ed.keys("\r:w !cat\r");
    wait_rows(
        &mut ed,
        18,
        &["", ":w !cat", "abc", "def", "xyz", "", HIT_ENTER],
    );
    ed.keys("\r:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E18: shell output taller than the screen shows its end; `b` at the hit-enter prompt scrolls back
/// with `-- More --`. `g<` then shows it again from its end (E23).
#[test]
fn tall_shell_output_shows_its_end() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":!seq 1 60\r");
    let mut end: Vec<String> = numbers(39, 60);
    end.extend([String::new(), HIT_ENTER.to_string()]);
    let end: Vec<&str> = end.iter().map(String::as_str).collect();
    wait_rows(&mut ed, 1, &end);
    ed.keys("b");
    wait_numbers(&mut ed, 16, 38, MORE);
    ed.keys("q");
    wait_rows(&mut ed, 1, &["abc", "def", "xyz"]);
    ed.keys("jkg<");
    wait_rows(&mut ed, 1, &end);
    ed.keys("\r:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E11 and `:ls` in nvim's columns: the typed `:ls`, then one row per buffer, the hit-enter prompt at
/// `'cmdheight'` 1; at 3 the two rows fit the message rows with no prompt.
#[test]
fn ls_lists_a_row_per_buffer() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":ls\r");
    wait_rows(
        &mut ed,
        21,
        &[
            "",
            ":ls",
            "  1 %a   \"f.txt\"                        line 1",
            HIT_ENTER,
        ],
    );
    ed.keys("\r:set hidden\r:e n.txt\r:ls\r");
    wait_rows(
        &mut ed,
        20,
        &[
            "",
            ":ls",
            "  1 #h   \"f.txt\"                        line 1",
            "  2 %a   \"n.txt\"                        line 1",
            HIT_ENTER,
        ],
    );
    ed.keys("\r:b1\r:set ch=3\r:ls\r");
    wait_rows(
        &mut ed,
        22,
        &[
            ":ls",
            "  1 %a   \"f.txt\"                        line 1",
            "  2 #h   \"n.txt\"                        line 1",
        ],
    );
    assert!(!ed.rows().iter().any(|r| r.contains(HIT_ENTER)));
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E20, E21, E24: a listing taller than the screen starts at its top with `-- More --` and pages with
/// nvim's keys; `q` drops the rows not yet shown, and `g<` shows those that were, once.
#[test]
fn a_listing_pages_from_its_top() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "n.txt");
    ed.keys(":%p\r");
    wait_numbers(&mut ed, 1, 23, MORE);
    ed.keys(" ");
    wait_numbers(&mut ed, 24, 46, MORE);
    ed.keys("j");
    wait_numbers(&mut ed, 25, 47, MORE);
    ed.keys("\r");
    wait_numbers(&mut ed, 26, 48, MORE);
    ed.keys("d");
    wait_numbers(&mut ed, 38, 60, HIT_ENTER);
    ed.keys("b");
    wait_numbers(&mut ed, 15, 37, MORE);
    ed.keys("u");
    wait_numbers(&mut ed, 3, 25, MORE);
    ed.keys("k");
    wait_numbers(&mut ed, 2, 24, MORE);
    ed.keys("x");
    wait_rows(
        &mut ed,
        24,
        &["-- More -- SPACE/d/j: screen/page/line down, b/u/k: up, q: quit"],
    );
    ed.keys("G");
    wait_numbers(&mut ed, 38, 60, HIT_ENTER);
    ed.keys("g");
    wait_numbers(&mut ed, 1, 23, MORE);
    ed.keys("q");
    wait_rows(&mut ed, 23, &["NORMAL  n.txt"]);
    // Every row has been shown: `g<` shows the whole listing from its end.
    ed.keys("g<");
    wait_numbers(&mut ed, 38, 60, HIT_ENTER);
    ed.keys("\rg<");
    wait_rows(&mut ed, 24, &[""]);
    // Left at the first page, only its rows are kept (the typed `:%p` above them).
    ed.keys("gg:%p\r");
    wait_numbers(&mut ed, 1, 23, MORE);
    ed.keys("qg<");
    wait_numbers(&mut ed, 1, 23, HIT_ENTER);
    ed.keys("\r:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E22: output shown with no prompt is kept too, the typed command line first, and a motion in between
/// leaves it; `g<` of a one-row message (CTRL-G) shows nothing.
#[test]
fn g_less_shows_the_typed_line_and_its_rows() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":set ch=2\r:2,3p\r");
    wait_rows(&mut ed, 23, &["def", "xyz"]);
    ed.keys("kg<");
    wait_rows(&mut ed, 20, &["", ":2,3p", "def", "xyz", HIT_ENTER]);
    ed.keys("\r:set ch=1\r");
    ed.keys("\x07");
    wait_rows(&mut ed, 24, &["\"f.txt\" 3 lines --66%--"]);
    ed.keys("g<");
    wait_rows(&mut ed, 24, &["\"f.txt\" 3 lines --66%--"]);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E25, E26: under `'nomore'` the last page shows above the hit-enter prompt, which does not scroll
/// back, and the output is not kept for `g<`.
#[test]
fn nomore_shows_the_last_page() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "n.txt");
    ed.keys(":set nomore\r:%p\r");
    wait_numbers(&mut ed, 38, 60, HIT_ENTER);
    ed.keys("b");
    wait_rows(&mut ed, 23, &["NORMAL  n.txt"]);
    ed.keys("g<");
    wait_rows(&mut ed, 23, &["NORMAL  n.txt", ""]);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E45: a command line that ran and gave no message stays on the message row (`:set ts=4`, `/def`);
/// one closed with `<Esc>` leaves it empty; at `'cmdheight'` 0 the bar shows none.
#[test]
fn the_typed_line_stays_on_the_message_row() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":set ts=4\r");
    wait_rows(&mut ed, 24, &[":set ts=4"]);
    ed.keys("/def\r");
    wait_rows(&mut ed, 24, &["/def"]);
    ed.keys(&format!(":{ESC}"));
    wait_rows(&mut ed, 24, &[""]);
    ed.keys(":set ch=0\r:set ts=4\r");
    wait_rows(&mut ed, 24, &["NORMAL  f.txt"]);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// `[I` and `:set` through the pager: `[I` the file name, then a row per match (no typed row); `:set`
/// below its typed command line.
#[test]
fn keyword_lines_and_set_listing_use_the_pager() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys("G[I");
    wait_rows(&mut ed, 21, &["", "f.txt", "  1:    3 xyz", HIT_ENTER]);
    ed.keys("\r:set ts=2\r:set\r");
    ed.wait_for_row("--- Options ---");
    let rows = ed.rows();
    let at = rows.iter().position(|r| r == "--- Options ---").unwrap();
    assert_eq!(rows[at - 1], ":set", "{rows:#?}");
    assert_eq!(rows[23], HIT_ENTER);
    ed.keys("\r:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E27 (slice 4): under `'messagesopt'` `wait:` output that would ask for `<CR>` shows with no prompt,
/// on the prompt's row too, and is cleared when the time is up; shell output fills the screen from its end.
#[test]
fn messagesopt_wait_shows_output_for_a_while() {
    let dir = Scratch::new();
    let mut ed = start(&dir, "f.txt");
    ed.keys(":set mopt=wait:1500,history:500\r:%p\r");
    wait_rows(&mut ed, 21, &["", "abc", "def", "xyz"]);
    assert!(!ed.rows().iter().any(|r| r.contains(HIT_ENTER)));
    wait_rows(&mut ed, 23, &["NORMAL  f.txt", ""]);
    ed.keys(":!seq 1 30\r");
    let mut want = numbers(8, 30);
    want.push(String::new());
    let want: Vec<&str> = want.iter().map(String::as_str).collect();
    wait_rows(&mut ed, 1, &want);
    wait_rows(&mut ed, 23, &["NORMAL  f.txt", ""]);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}
