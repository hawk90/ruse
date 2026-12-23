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

/// `known-divergences.txt` beside the goldens: each entry names a golden that exists, once, and cites the
/// issue that tracks how it differs from nvim (#2103). That the issue is open is checked with `gh` by
/// `tools/parity/divergence_issues.py`.
#[test]
fn every_known_divergence_names_a_golden_and_an_issue() {
    let path = golden_dir().join("known-divergences.txt");
    let body = std::fs::read_to_string(&path).unwrap();
    let mut seen = std::collections::HashSet::new();
    for (i, line) in body.lines().enumerate() {
        let (name, reason) = line.split_once('#').unwrap_or((line, ""));
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let at = format!("{}:{}", path.display(), i + 1);
        assert!(seen.insert(name), "{at}: `{name}` is listed twice");
        assert!(
            golden_dir().join(format!("{name}.txt")).is_file(),
            "{at}: `{name}` is no golden"
        );
        let cite = reason
            .trim()
            .strip_prefix('#')
            .and_then(|r| r.split_once(':'));
        assert!(
            cite.is_some_and(|(num, what)| !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
                && !what.trim().is_empty()),
            "{at}: `{name}` must cite `# #<issue>: what differs`"
        );
    }
    assert!(!seen.is_empty(), "{}: no entries read", path.display());
}

/// A Vim session of `cols`x`rows` over `text` after `keys`, its frame checked as `name`, then resized to
/// each of `sizes` in turn, each frame checked as `name_<cols>x<rows>`.
fn resized(text: &str, (cols, rows): (u16, u16), keys: &str, name: &str, sizes: &[(u16, u16)]) {
    for (i, &(c, r)) in sizes.iter().enumerate() {
        let mut h = Headless::with_size(Profile::Vim, text, cols, rows);
        h.keys(keys);
        let before = h.screen();
        if i == 0 {
            check(name, &before);
        }
        h.resize(c, r);
        check(&format!("{name}_{c}x{r}"), &h.screen());
    }
}

/// A line longer than three rows of any window here, then two short ones.
const LONG_LINE: &str =
    "the quick brown fox jumps over the lazy dog again and again, and then it rests by \
                         the river bank\nshort\nthird line here\n";

/// #2103: a terminal resize reflows the wrapped lines to the new width and keeps the caret on its char.
/// Shrunk to 15x8, the cursor line (at its end) no longer fits the window: the window starts inside it,
/// its first row marked `<<<`; at 12x5 more of it is left out; at 45x6 it fits again. nvim v0.13.0
/// (`screenstring()`, `'laststatus'` 3) shows the same text and caret at each size.
#[test]
fn a_resize_reflows_the_wrap_and_keeps_the_caret() {
    resized(
        LONG_LINE,
        (30, 8),
        "$",
        "resize_wrap",
        &[(15, 8), (12, 5), (45, 6)],
    );
}

/// #2103: a resize under a vertical split. At 61 columns both windows are 30 wide as in nvim v0.13.0
/// (`'splitright'`, so the focused window is the right one in both); at 41 the left window keeps its 30
/// columns and the right one takes the change, 10 (#2567, nvim's `frame_new_width`), each window reflowed to
/// its width and the focused one starting inside its line to keep the caret on its end in view.
#[test]
fn a_resize_under_a_vertical_split() {
    let mut h = Headless::with_size(Profile::Vim, LONG_LINE, 61, 8);
    h.keys(":vsplit<CR>$");
    check("resize_vsplit_before", &h.screen());
    h.resize(41, 10);
    check("resize_vsplit_after", &h.screen());
}

/// #2103: a resize under three stacked windows: 10 text rows tile 4,3,3 at 14 rows, the bottom window
/// on line 15; at 9 rows the bottom window gives up its rows down to 1, then the middle one, then the top
/// one, 3,1,1 (#2567, nvim's `frame_new_height`), and the bottom one keeps its cursor line in view.
#[test]
fn a_resize_under_horizontal_splits() {
    let text: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    let mut h = Headless::with_size(Profile::Vim, &text, 24, 14);
    h.keys(":split<CR>:split<CR>15G");
    check("resize_split_before", &h.screen());
    h.resize(24, 9);
    check("resize_split_after", &h.screen());
}

/// #2103: the first row of a window that starts inside its top line, as nvim v0.13.0 marks it with or
/// without `'smoothscroll'` (15x8, the cursor at the end of a line taller than the window): `<<<`
/// (`skip_marker`); after the number's digits under `'number'` + `'relativenumber'`, `1<<<e lazy dog`
/// (`skip_marker_nu_rnu`); the `'listchars'` `precedes` char instead under `'list'`, `<fox jumps over`
/// (`skip_marker_precedes`); and no mark under `'showbreak'`, `>>er the lazy d` (`skip_marker_showbreak`).
#[test]
fn a_window_that_starts_inside_its_top_line_marks_its_first_row() {
    for (name, set) in [
        ("skip_marker", ""),
        ("skip_marker_nu_rnu", ":set nu rnu<CR>"),
        ("skip_marker_precedes", ":set list lcs=precedes:<<CR>"),
        ("skip_marker_showbreak", ":set sbr=>><CR>"),
        (
            "skip_marker_precedes_showbreak",
            ":set list lcs=precedes:< sbr=>><CR>",
        ),
    ] {
        check(name, &frame(LONG_LINE, 15, 8, &format!("{set}$")));
    }
}

/// #2103: the `precedes` char goes on the first text cell after `'showbreak'` (nvim v0.13.0 at 15x8,
/// `list lcs=precedes:< sbr=>>`: `>><r the lazy d`, in `skip_marker_precedes_showbreak` above), and over
/// a wide glyph its other half becomes `<` (nvim's `MB_FILLER_CHAR`): `<<字漢字漢字漢>` for a line of CJK.
#[test]
fn precedes_over_a_wide_glyph_fills_its_other_half() {
    let text = format!("{}\n", "漢字".repeat(40));
    check(
        "skip_marker_precedes_wide",
        &frame(&text, 15, 8, ":set list lcs=precedes:<<CR>$"),
    );
}

/// #2103: grapheme clusters at the edges of two 20-column windows, as nvim v0.13.0 shows them at 41
/// columns (`'splitright'`): `é` (a combining mark) in a window's last cell; an emoji ZWJ family with one
/// cell left shows `>` there and moves to the next row; `👍🏽` (a modifier) fills the last two cells;
/// `🇰🇷` (a flag), stacked marks `x́̂̃`, `❤️` (VS16, two cells), `1️⃣` (a keycap, one) and `❤︎` (VS15, one).
#[test]
fn grapheme_clusters_at_pane_edges_and_under_wrap() {
    let text = "abcdefghijklmnopqrse\u{301}xyz\n\
                abcdefghijklmnopqrs👨\u{200d}👩\u{200d}👧z\n\
                abcdefghijklmnopqr👍🏽🇰🇷z\n\
                x\u{301}\u{302}\u{303}y ❤\u{fe0f} 1\u{fe0f}\u{20e3} ❤\u{fe0e} z\n";
    check("graphemes", &frame(text, 41, 10, ":vsplit<CR>"));
}

/// #2103: East Asian ambiguous-width chars take one cell, as nvim v0.13.0 shows them under
/// `'ambiwidth'` single (its default): `★` in a window's last cell, and a run that wraps at the edge.
/// `'ambiwidth'` double (two cells each, a `>` where one is left) is not built: `:set ambiwidth=double`
/// says `option not supported` (#672).
#[test]
fn ambiguous_width_chars_take_one_cell() {
    let text = "abcdefghijklmnopqrs★x\nabcdefghijklmnopqr±×÷αβγ①②→←§¶°…‘’“”\n";
    check("ambiwidth_single", &frame(text, 41, 8, ":vsplit<CR>"));
}

const TABS: &str = "\tone\n\t\ttwo\nab\tc\td  \n  \t x\n";

/// #2103: tabs at `'tabstop'` 8 without `'list'`: the caret on a tab sits on its last cell, as nvim
/// v0.13.0 puts it (`wincol()` 8 on line 1).
#[test]
fn tabs_at_tabstop_8() {
    check("tabs_ts8", &frame(TABS, 30, 7, ":set ts=8<CR>0"));
}

/// #2103: `'list'` at `'tabstop'` 4 with the default `'listchars'` (`tab:> ,trail:-`): a tab is `>` then
/// blanks, trailing blanks `-`, and the caret on a tab sits on its first cell (nvim v0.13.0).
#[test]
fn tabs_under_list() {
    check("tabs_list", &frame(TABS, 30, 7, ":set ts=4 list<CR>0"));
}

/// #2103: `'listchars'` `tab:<->` (a tab of one cell is `>`, of two `<>`, of more `<-->`) and `trail:~`,
/// as nvim v0.13.0 shows them.
#[test]
fn tabs_under_a_three_char_listchars_tab() {
    check(
        "tabs_lcs_three",
        &frame(TABS, 30, 7, ":set ts=4 list lcs=tab:<->,trail:~<CR>2G0"),
    );
}

/// #2103, #831: a narrow bar cuts the buffer name from the left at a `<` and keeps the flags and the
/// window position, as nvim v0.13.0 cuts `'statusline'` `NORMAL  %<%f %m  [win 2/2]` at 41 cells:
/// `NORMAL  <ger_file_name.txt [+]  [win 2/2]`.
#[test]
fn a_narrow_bar_cuts_the_name_at_a_lt() {
    let mut h = Headless::vim_named_sized(
        "x\n",
        "a_rather_long_directory/and_an_even_longer_file_name.txt",
        41,
        6,
    );
    h.keys(":vsplit<CR>ix<Esc>");
    check("status_cut", &h.screen());
}

/// #2103: a wide char the bar's cut would halve is dropped, and the cell it leaves is a blank at the
/// bar's end, as nvim v0.13.0 fills it: `NORMAL  %<%f %m` at 24 cells is `NORMAL  <字漢字.txt [+] `.
#[test]
fn a_bar_cut_through_a_wide_char_fills_at_its_end() {
    let mut h = Headless::vim_named_sized("x\n", "d/漢字漢字漢字漢字漢字.txt", 24, 6);
    h.keys("ix<Esc>");
    check("status_cut_wide", &h.screen());
}
