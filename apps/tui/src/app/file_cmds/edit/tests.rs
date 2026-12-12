//! `:e!` under `'undoreload'` (#2187): the expected values are nvim's, from the `i2187_*` fixtures
//! (`tools/parity/fixtures/nvim/i2187.jsonl`), first probed with nvim v0.13.0 and now captured in the
//! corpus by the oracle (v0.12.7 at #2208, the pinned v0.13.0 since #2332); v0.12.7's `do_ecmd`
//! (`ex_cmds.c:2733`) is the rule they follow.

use crate::headless::{Headless, Profile};

/// A Vim session visiting a file that holds `text`, in a fresh scratch directory.
fn visiting(text: &str) -> (crate::TestDir, Headless) {
    let dir = crate::TestDir::new("e-bang");
    let path = dir.join("f.txt");
    std::fs::write(&path, text).unwrap();
    let h = Headless::visiting(Profile::Vim, &path);
    (dir, h)
}

/// The text as lines, and the cursor as nvim reports it: 1-based line, byte column.
fn state(h: &Headless) -> (Vec<String>, (usize, usize)) {
    let text = h.text();
    let lines = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .split('\n')
        .map(str::to_string)
        .collect();
    let (row, col) = h.cursor_row_col();
    (lines, (row, col))
}

fn lines(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

const F: &str = "one\ntwo\nthree\n";

#[test]
fn u_after_e_bang_brings_back_the_discarded_text() {
    let (_d, mut h) = visiting(F);
    h.keys("jddx:e!<CR>");
    assert_eq!(state(&h).0, lines(&["one", "two", "three"]), "re-read");
    assert!(!h.workspace().focused().doc.is_modified(), "read as saved");
    h.keys("u");
    assert_eq!(state(&h), (lines(&["one", "hree"]), (2, 0)));
    assert!(
        h.workspace().focused().doc.is_modified(),
        "the discarded text is unsaved"
    );
    h.keys("u");
    assert_eq!(
        state(&h),
        (lines(&["one", "three"]), (2, 0)),
        "the edits before"
    );
    h.keys("u");
    assert_eq!(state(&h), (lines(&["one", "two", "three"]), (2, 0)));
    assert!(
        h.workspace().focused().doc.is_modified(),
        "the text first read, but not the re-read's saved state (nvim's u_unchanged)"
    );
}

/// The `'[`, `']` and `'.` marks as nvim's `[line, col]`, the unset ones `None`.
fn marks(h: &Headless) -> [Option<(usize, usize)>; 3] {
    let ws = h.workspace();
    let (b, view) = (ws.focused().doc.bytes(), &ws.focused().view);
    let at = |p: usize| {
        let p = p.min(b.len());
        let start = b[..p]
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |i| i + 1);
        (
            b[..p].iter().filter(|&&c| c == b'\n').count() + 1,
            p - start,
        )
    };
    let [s, e] = view.change_marks_raw().map(|m| m.map(|(p, _)| at(p.0)));
    [s, e, view.last_change().map(|p| at(p.0))]
}

/// Where `u` and `CTRL-R` put the cursor over the re-read is nvim's `u_find_first_changed` (`undo.c:2782`):
/// the first line, of the new text's lines but its last, that differs, at column 0; else the line after the
/// shorter text when the line count changed; else where the cursor stood at `:e!`.
#[test]
fn u_and_ctrl_r_go_where_u_find_first_changed_says() {
    for (keys, text, cursor) in [
        ("jllx:e!<CR>u", &["one", "tw", "three"][..], (2, 0)),
        ("jjllxgg:e!<CR>u", &["one", "two", "thee"], (1, 2)),
        ("x:w<CR>jjll:e!<CR>u", &["ne", "two", "three"], (3, 2)),
        ("jx:w<CR>:e!<CR>u", &["one", "wo", "three"], (2, 0)),
        ("jjllx:e!<CR>u<C-r>", &["one", "two", "three"], (3, 2)),
        ("jllxgg:e!<CR>u<C-r>", &["one", "two", "three"], (2, 0)),
    ] {
        let (_d, mut h) = visiting(F);
        h.keys(keys);
        assert_eq!(state(&h), (lines(text), cursor), "{keys}");
    }
}

/// The re-read is one entry over the whole buffer: `u` brackets every line with `'[`/`']`, `'.` on line 1.
#[test]
fn u_after_e_bang_marks_the_whole_buffer() {
    for (keys, end) in [("jddx:e!<CR>u", 2), ("jjllx:e!<CR>u", 3)] {
        let (_d, mut h) = visiting(F);
        h.keys(keys);
        assert_eq!(
            marks(&h),
            [Some((1, 0)), Some((end, 0)), Some((1, 0))],
            "{keys}"
        );
    }
}

#[test]
fn ctrl_r_redoes_the_reload_and_it_is_saved_again() {
    let (_d, mut h) = visiting(F);
    h.keys("jddx:e!<CR>u<C-r>");
    assert_eq!(state(&h), (lines(&["one", "two", "three"]), (2, 0)));
    assert!(
        !h.workspace().focused().doc.is_modified(),
        "the text read is the saved state"
    );
}

#[test]
fn u_after_e_bang_goes_to_the_first_changed_line() {
    let (_d, mut h) = visiting(F);
    h.keys("jxjll:e!<CR>u");
    assert_eq!(state(&h), (lines(&["one", "wo", "three"]), (2, 0)));
    let (_d, mut h) = visiting(F);
    h.keys("jjllx:e!<CR>u");
    assert_eq!(
        state(&h),
        (lines(&["one", "two", "thee"]), (3, 2)),
        "the column the cursor had on that line"
    );
}

#[test]
fn e_bang_keeps_the_cursor_line_and_column() {
    let (_d, mut h) = visiting(F);
    h.keys("jjllx:e!<CR>");
    assert_eq!(state(&h), (lines(&["one", "two", "three"]), (3, 2)));
}

#[test]
fn undoreload_bounds_the_line_count() {
    // The buffer has 2 lines at the `:e!`.
    for (ur, undoable) in [("0", false), ("1", false), ("2", true), ("-1", true)] {
        let (_d, mut h) = visiting(F);
        h.keys(&format!(":set ur={ur}<CR>jddx:e!<CR>u"));
        let want = if undoable {
            lines(&["one", "hree"])
        } else {
            lines(&["one", "two", "three"])
        };
        assert_eq!(state(&h), (want, (2, 0)), "'undoreload' {ur}");
    }
}

#[test]
fn undoreload_is_an_option_with_nvims_default() {
    let (_d, mut h) = visiting(F);
    h.keys(":set undoreload?<CR>");
    assert_eq!(h.status(), "  undoreload=10000");
    h.keys(":set ur=5<CR>:set ur?<CR>");
    assert_eq!(h.status(), "  undoreload=5");
}

#[test]
fn e_bang_of_the_same_text_is_still_an_undo_step() {
    let (_d, mut h) = visiting(F);
    h.keys("x:w<CR>:e!<CR>u");
    assert_eq!(state(&h), (lines(&["ne", "two", "three"]), (1, 0)));
    assert!(h.workspace().focused().doc.is_modified());
}
