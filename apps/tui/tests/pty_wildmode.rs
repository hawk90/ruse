//! `'wildmode'` `list` and `'wildmenu'` on a real 80x24 PTY (#613, RFC-0032 slice 1: E9-E11, E5). What the
//! line holds after each key is pinned by the `wim_613_*` oracle fixtures; these tests pin what only the
//! screen shows, the listing and the menu. Expected rows were captured from `nvim --clean` v0.12.6 in tmux
//! at 80x24 over the same tree: `alpha.c`, `alpha.txt`, `alphabet.md`, `alps/`, `f.txt`. nvim lists the
//! matches as `alpha.c      alpha.txt    alphabet.md  alps/` on the row above the line.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::Duration;

use support::{Editor, Scratch};

const LISTING: &str = "alpha.c      alpha.txt    alphabet.md  alps/";

fn start(dir: &Scratch) -> Editor {
    std::fs::create_dir_all(dir.path("alps")).unwrap();
    for f in ["alpha.c", "alpha.txt", "alphabet.md"] {
        dir.file(f, b"");
    }
    dir.file("f.txt", b"abc\n");
    Editor::start(dir, &[Path::new("f.txt")])
}

/// Wait until the command line (the last row) reads `want`; panic with the screen when it does not.
fn wait_line(ed: &mut Editor, want: &str) -> Vec<String> {
    let ok = support::wait_until(Duration::from_secs(10), || ed.rows()[23].trim_end() == want);
    let rows = ed.rows();
    assert!(ok, "the line is not {want:?}:\n{}", rows.join("\n"));
    rows
}

fn listed(rows: &[String]) -> bool {
    rows.iter().any(|r| r.trim_end() == LISTING)
}

/// A menu row: an entry the line does not hold, painted at the end of a row above the line (nvim:
/// `~  alphabet.md`, the menu over the `~` column).
fn menu_shown(rows: &[String]) -> bool {
    rows[..23]
        .iter()
        .any(|r| r.trim_end().ends_with("  alphabet.md"))
}

/// E9: `list:longest` inserts the common part and lists the matches, with no menu; another Tab does the
/// same.
#[test]
fn list_longest_lists_with_the_common_part() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set wim=list:longest\r:e al\t");
    let rows = wait_line(&mut ed, ":e alp");
    assert!(listed(&rows), "{}", rows.join("\n"));
    assert!(!menu_shown(&rows), "{}", rows.join("\n"));
    ed.keys("\t");
    let rows = wait_line(&mut ed, ":e alp");
    assert!(listed(&rows) && !menu_shown(&rows), "{}", rows.join("\n"));
    ed.keys("\x1b:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E10: `longest,list`: the first Tab inserts the common part and shows nothing; the second lists.
#[test]
fn longest_then_list_lists_on_the_second_tab() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set wim=longest,list\r:e al\t");
    let rows = wait_line(&mut ed, ":e alp");
    assert!(!listed(&rows) && !menu_shown(&rows), "{}", rows.join("\n"));
    ed.keys("\t");
    let rows = wait_line(&mut ed, ":e alp");
    assert!(listed(&rows), "{}", rows.join("\n"));
    ed.keys("\x1b:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E11: `list:full`: the first Tab lists and leaves the line; the second inserts the first match and
/// opens the menu.
#[test]
fn list_full_lists_then_opens_the_menu() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set wim=list:full\r:e al\t");
    let rows = wait_line(&mut ed, ":e al");
    assert!(listed(&rows) && !menu_shown(&rows), "{}", rows.join("\n"));
    ed.keys("\t");
    let rows = wait_line(&mut ed, ":e alpha.c");
    assert!(menu_shown(&rows), "{}", rows.join("\n"));
    ed.keys("\x1b:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E5: `nowildmenu`: Tab inserts the matches in turn and no menu is painted.
#[test]
fn nowildmenu_paints_no_menu() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set nowmnu\r:e al\t\t");
    let rows = wait_line(&mut ed, ":e alpha.txt");
    assert!(!menu_shown(&rows) && !listed(&rows), "{}", rows.join("\n"));
    ed.keys("\x1b:q\r");
    assert_eq!(ed.exit_status(), 0);
}
