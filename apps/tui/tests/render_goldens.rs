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

/// #834: a closed fold's summary line shows `>` where a wide glyph has one cell left, at a window's
/// edge before the separator and at the screen's edge, as nvim v0.12.7 does (`+--  2 lines: ` then `가`
/// in a 15-column window: `[:][ ][>]`). Each window here has 14 text columns: `▸ 2 lines: ` takes 11,
/// `가` two more, and `나` finds one.
#[test]
fn a_fold_summary_shows_gt_where_a_wide_glyph_does_not_fit() {
    let text = "가나다라마바사\nx\ny\n";
    check("fold_wide_edge", &frame(text, 29, 6, "zfj:vsplit<CR>"));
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

/// The frame of a `cols`x`rows` Vim session over `text` in a buffer named `file` after `keys`.
fn named_frame(text: &str, file: &str, cols: u16, rows: u16, keys: &str) -> String {
    let mut h = Headless::vim_named_sized(text, file, cols, rows);
    h.keys(keys);
    h.screen()
}

/// #1003: a window on another buffer than the focused one keeps its own syntax faces. The window `:split`
/// opens edits a new Markdown file; the other one, unfocused, still shows the Rust buffer, faced.
#[test]
fn an_unfocused_window_on_another_buffer_keeps_its_syntax() {
    let text = "fn main() {\n    let x = 1; // one\n}\n";
    check(
        "syntax_unfocused_other_buffer",
        &named_frame(
            text,
            "golden_a.rs",
            30,
            12,
            ":split<CR>:e golden_absent.md<CR>",
        ),
    );
}

/// #1003: every window on a Markdown buffer conceals its markup, and only the focused one reveals its
/// cursor line. `j` moves the cursor of the window `:split` opens to line 2, then `<C-w>w` focuses the
/// other one, whose cursor is on the heading: the focused window reveals the heading, the unfocused one
/// conceals it and every other line (nvim v0.12.7 with `conceallevel=2`).
#[test]
fn an_unfocused_window_conceals_its_cursor_line() {
    let text = "# Head\n**bold** text\nplain\n";
    check(
        "conceal_unfocused_cursor_line",
        &named_frame(text, "golden_c.md", 30, 12, ":split<CR>j<C-w>w"),
    );
}

/// #1003: a window on a Markdown buffer paints its image blocks when another window has the focus. With
/// no graphics (as here) a block is the alt-text placeholder band; the lines below it move down.
#[test]
fn an_unfocused_window_paints_its_image_blocks() {
    let text = "# Pics\n![a cat](cat.png)\nafter\n";
    check(
        "image_unfocused",
        &named_frame(
            text,
            "golden_i.md",
            30,
            12,
            ":split<CR>:e golden_absent.txt<CR>",
        ),
    );
}

/// #1005, #839: with no graphics each image block is a 2-row box, the alt text on its top border and on its
/// bottom one the image's size and format read from its header (a PNG, and a JPEG ruse cannot send), or
/// why there is none. The paths resolve beside the document (#829): `tests/fixtures/images/`.
#[test]
fn image_placeholders_show_the_size_or_the_reason() {
    let text = "![wide](wide.png)\n![photo](photo.jpg)\n![gone](gone.png)\nend\n";
    let mut h = Headless::vim_named_sized(text, "tests/fixtures/images/doc.md", 30, 12);
    h.keys("G");
    check("image_placeholders", &h.screen());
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

/// #2086: hlsearch matches show in every window, as nvim v0.12.7 paints them (`screenattr` on `foo` in
/// the unfocused window after `:split`). Two windows on one buffer: the focused one at the top, the
/// unfocused one below, both paint every visible `foo`.
#[test]
fn an_unfocused_window_paints_hlsearch() {
    let text = "foo one\ntwo foo\nthree\n";
    check(
        "hlsearch_unfocused",
        &frame(text, 24, 12, "/foo<CR>:split<CR>"),
    );
}

/// #2086: a window on another buffer than the focused one paints that buffer's hlsearch matches. The
/// search runs first; the window `:split` opens then edits a new file with no match.
#[test]
fn an_unfocused_window_on_another_buffer_paints_hlsearch() {
    let text = "foo one\ntwo foo\nthree\n";
    check(
        "hlsearch_unfocused_other_buffer",
        &named_frame(
            text,
            "golden_h.txt",
            24,
            12,
            "/foo<CR>:split<CR>:e golden_absent.txt<CR>",
        ),
    );
}

/// #2087: a wrapped line that conceal shortens takes the rows it paints in, in the frame's scroll and in
/// the caret as in the paint. Five Markdown links each wrap to two rows but show `a`, one row; `G` goes
/// to the line under them. Counting their unconcealed rows the window scrolled three lines to fit ten
/// rows, painted three `~` rows below `end`, and put the caret two rows under it; now the window keeps
/// its top and the caret is on `end`.
#[test]
fn a_concealed_wrapped_line_takes_the_rows_it_paints() {
    let text: String = (1..=5)
        .map(|i| format!("[a](http://example.com/a/very/long/path/{i})\n"))
        .chain(std::iter::once("end\n".to_string()))
        .collect();
    let mut h = Headless::vim_named_sized(&text, "golden_l.md", 30, 8);
    h.keys(":set so=0<CR>G");
    assert_eq!(h.topline(), 0, "five one-row links and `end` fit six rows");
    check("conceal_wrapped_rows", &h.screen());
}
