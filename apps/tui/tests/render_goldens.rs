//! Cell-grid goldens of whole frames (#905, testing-and-benchmarks.md §1.7): a headless session drives the
//! real key path, paints the frame the binary would paint ([`Headless::screen`]) and compares it with a
//! reviewed snapshot in `tests/terminal-matrix/golden/<name>.txt`: the text of each row, the cursor, and a
//! compact map of the styled cells.
//!
//! After a deliberate change to what a frame shows, regenerate the snapshots and review their diff:
//! `RUSE_UPDATE_GOLDENS=1 cargo test -p ruse-tui --test render_goldens`.

use std::path::PathBuf;

use ruse_tui::headless::{Headless, Profile};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/terminal-matrix/golden")
}

/// Compare `frame` with the golden `name`, or write it when `RUSE_UPDATE_GOLDENS` is set.
fn check(name: &str, frame: &str) {
    let path = golden_dir().join(format!("{name}.txt"));
    if std::env::var_os("RUSE_UPDATE_GOLDENS").is_some() {
        std::fs::create_dir_all(golden_dir()).unwrap();
        std::fs::write(&path, frame).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run with RUSE_UPDATE_GOLDENS=1 to create it",
            path.display()
        )
    });
    assert!(
        want == frame,
        "{name}: the frame differs from {}\n--- want\n{want}--- got\n{frame}",
        path.display()
    );
}

/// The frame of a `cols`x`rows` Vim session over `text` after `keys`.
fn frame(text: &str, cols: u16, rows: u16, keys: &str) -> String {
    let mut h = Headless::with_size(Profile::Vim, text, cols, rows);
    h.keys(keys);
    h.screen()
}

#[test]
fn plain_text() {
    check("plain", &frame("hello\nworld\n", 24, 6, "j$"));
}

#[test]
fn a_long_line_wraps() {
    let text = "one two three four five six seven eight nine ten\nshort\n";
    check("wrap", &frame(text, 20, 7, "jk"));
}

#[test]
fn the_number_column() {
    let text: String = (1..=12).map(|i| format!("line {i}\n")).collect();
    check("number", &frame(&text, 20, 8, ":set nu<CR>5G"));
}

#[test]
fn a_vertical_split() {
    let text = "left and right\nsecond line\n";
    check("vsplit", &frame(text, 30, 6, ":vsplit<CR>j"));
}

#[test]
fn a_closed_fold() {
    let text: String = (1..=8).map(|i| format!("row {i}\n")).collect();
    check("fold", &frame(&text, 24, 8, "jzf3jgg"));
}

/// Wide glyphs, a combining mark and an emoji in two windows: a wide glyph with one cell left at a
/// window's right edge shows `>` there and moves to the next row (nvim), and the separator stays whole.
#[test]
fn wide_glyphs_at_a_pane_edge() {
    let text = "a漢字かな交じり文\né e\u{301} 😀 x\n";
    check("wide_edge", &frame(text, 21, 6, ":vsplit<CR>"));
}

/// The buffer-line picker (`CTRL-L`) over the text, its query typed.
#[test]
fn the_line_picker() {
    let text = "alpha\nbeta\ngamma\ndelta\n";
    check("picker", &frame(text, 30, 10, "<C-l>a"));
}

/// The command line's completion menu over wide glyphs: its edges cut wide glyphs in the text below it,
/// whose other halves are left blank, not half drawn (#2054).
#[test]
fn a_menu_over_wide_glyphs() {
    let text = "a漢字かな交じり文漢字かな交じり文\n".repeat(8);
    check("menu_over_wide", &frame(&text, 30, 10, ":se<Tab>"));
}

/// RFC-0037 slice 2: the unfocused window paints its own closed fold (the top one: `zo` opened the
/// split's copy only), as nvim does.
#[test]
fn an_unfocused_window_paints_its_own_fold() {
    let text: String = (1..=8).map(|i| format!("row {i}\n")).collect();
    check("fold_unfocused", &frame(&text, 24, 14, "zfj:split<CR>zo"));
}

/// RFC-0037 slice 2: the unfocused window scrolls over its own folds. The top window folds lines 2-20
/// and goes to line 22, then the focus goes back to the split, which has no folds, for `G`. The top
/// window still starts at line 1, its fold one row (nvim v0.12.7: `line('w0')` 1 in that window).
#[test]
fn an_unfocused_window_scrolls_over_its_own_folds() {
    let text: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    check(
        "fold_unfocused_scroll",
        &frame(&text, 24, 14, ":split<CR><C-w>w:2,20fold<CR>22G<C-w>wG"),
    );
}
