//! What the `:set` grammar (#614) shows and which copy of an option it writes, through the real key path.
//! The buffer effects and the E-numbers are pinned by the oracle corpus (`set_grammar_*`, `setlocal_*`,
//! `setglobal_*`); this covers the messages, ruse's defaults, the local/global split and the options the
//! corpus does not observe. Message texts are nvim v0.12.6's (probed headless with `execute()`).

use ruse_tui::headless::{Headless, Profile};

fn status_after(keys: &str) -> String {
    let mut h = Headless::vim("x");
    h.keys(keys);
    h.status().to_string()
}

#[test]
fn show_forms_print_like_nvim() {
    // ruse's defaults: ts=4, ic on (the shipped smartcase pair), so=5, fixeol on as nvim (#2576).
    assert_eq!(status_after(":set ts?<CR>"), "  tabstop=4");
    assert_eq!(status_after(":set ts<CR>"), "  tabstop=4");
    assert_eq!(status_after(":set ic?<CR>"), "  ignorecase");
    assert_eq!(status_after(":set noic<CR>:set ic?<CR>"), "noignorecase");
    assert_eq!(status_after(":set noic?<CR>"), "  ignorecase");
    assert_eq!(status_after(":set so?<CR>"), "  scrolloff=5");
    assert_eq!(status_after(":set fixeol?<CR>"), "  fixendofline");
    assert_eq!(status_after(":set fdm?<CR>"), "  foldmethod=manual");
    // Several shows: one row each, from the command line's row (RFC-0027 §3).
    assert_eq!(
        status_after(":set sw? ts?<CR>"),
        "  shiftwidth=4\n  tabstop=4"
    );
    // A plain set prints nothing.
    assert_eq!(status_after(":set ts=8 sw=2<CR>"), "");
}

#[test]
fn operators_and_defaults() {
    assert_eq!(
        status_after(":set ts=4<CR>:set ts+=2<CR>:set ts?<CR>"),
        "  tabstop=6"
    );
    assert_eq!(
        status_after(":set ts=6 ts-=3<CR>:set ts?<CR>"),
        "  tabstop=3"
    );
    assert_eq!(
        status_after(":set ts=5 ts^=3<CR>:set ts?<CR>"),
        "  tabstop=15"
    );
    assert_eq!(status_after(":set ts:7<CR>:set ts?<CR>"), "  tabstop=7");
    // `&` is ruse's default, `&vim` Vim's.
    assert_eq!(
        status_after(":set ts=7<CR>:set ts&<CR>:set ts?<CR>"),
        "  tabstop=4"
    );
    assert_eq!(status_after(":set ts&vim<CR>:set ts?<CR>"), "  tabstop=8");
    assert_eq!(
        status_after(":set noic<CR>:set ic&<CR>:set ic?<CR>"),
        "  ignorecase"
    );
    assert_eq!(status_after(":set ic&vim<CR>:set ic?<CR>"), "noignorecase");
    assert_eq!(
        status_after(":set nofixeol<CR>:set fixeol&vim<CR>:set fixeol?<CR>"),
        "  fixendofline"
    );
    assert_eq!(status_after(":set ic!<CR>:set ic?<CR>"), "noignorecase");
    assert_eq!(status_after(":set invic<CR>:set ic?<CR>"), "noignorecase");
    assert_eq!(
        status_after(":set ts=8 sw=2 all&<CR>:set sw? ts?<CR>"),
        "  shiftwidth=4\n  tabstop=4"
    );
    assert_eq!(status_after(":set so=-2<CR>:set so?<CR>"), "  scrolloff=-2");
}

#[test]
fn errors_quote_the_argument() {
    assert_eq!(
        status_after(":set bogus<CR>"),
        "E518: Unknown option: bogus"
    );
    assert_eq!(
        status_after(":set ts=4 bogus sw=2<CR>"),
        "E518: Unknown option: bogus "
    );
    assert_eq!(
        status_after(":set ts=0<CR>"),
        "E487: Argument must be positive: ts=0"
    );
    assert_eq!(
        status_after(":set sw=-1<CR>"),
        "E487: Argument must be positive: sw=-1"
    );
    assert_eq!(
        status_after(":set sw=0 sw-=1<CR>"),
        "E487: Argument must be positive: sw-=1"
    );
    assert_eq!(
        status_after(":set ts=10000<CR>"),
        "E474: Invalid argument: ts=10000"
    );
    assert_eq!(
        status_after(":set ic=1<CR>"),
        "E474: Invalid argument: ic=1"
    );
    assert_eq!(
        status_after(":set ts=abc<CR>"),
        "E521: Number required after =: ts=abc"
    );
    assert_eq!(
        status_after(":set ts!<CR>"),
        "E488: Trailing characters: ts!"
    );
    assert_eq!(
        status_after(":set fdm=bogus<CR>"),
        "E474: Invalid argument: fdm=bogus"
    );
    assert_eq!(
        status_after(":set fdm+=x<CR>"),
        "E474: Invalid argument: fdm+=x"
    );
    // The arguments before the bad one still apply, the ones after it do not.
    assert_eq!(
        status_after(":set sw=2 bogus sw=6<CR>:set sw?<CR>"),
        "  shiftwidth=2"
    );
    // An option nvim knows but ruse does not implement only says so; the rest of the line still runs.
    assert_eq!(
        status_after(":set nospell<CR>"),
        "option not supported: nospell"
    );
    assert_eq!(
        status_after(":set nospell ts=6<CR>:set ts?<CR>"),
        "  tabstop=6"
    );
    assert_eq!(
        status_after(":set fdm=marker<CR>"),
        "option not supported: fdm=marker"
    );
    // nvim accepts and ignores terminal key codes.
    assert_eq!(status_after(":set t_xx=1 <F1><CR>"), "");
}

#[test]
fn setlocal_and_setglobal_write_their_copy() {
    // `:setlocal` changes the focused window only; a new buffer takes the global value.
    assert_eq!(
        status_after(":setlocal ts=3<CR>:setglobal ts?<CR>"),
        "  tabstop=4"
    );
    assert_eq!(
        status_after(":setlocal ts=3<CR>:setlocal ts?<CR>"),
        "  tabstop=3"
    );
    assert_eq!(
        status_after(":setlocal ts=3<CR>:enew<CR>:set ts?<CR>"),
        "  tabstop=4"
    );
    // `:setglobal` changes what new buffers take, not the current window.
    assert_eq!(
        status_after(":setglobal ts=6<CR>:set ts?<CR>"),
        "  tabstop=4"
    );
    assert_eq!(
        status_after(":setglobal ts=6<CR>:enew<CR>:set ts?<CR>"),
        "  tabstop=6"
    );
    assert_eq!(
        status_after(":setglobal ts=6<CR>:setlocal ts<<CR>:set ts?<CR>"),
        "  tabstop=6"
    );
    assert_eq!(
        status_after(":setglobal ts=6<CR>:set ts<<CR>:set ts?<CR>"),
        "  tabstop=6"
    );
    // A Vim-global option has one value: `:setlocal` reaches every window.
    assert_eq!(
        status_after(":split<CR>:setlocal noic<CR><C-w>w:set ic?<CR>"),
        "noignorecase"
    );
    assert_eq!(
        status_after(":setglobal noic<CR>:setlocal ic?<CR>"),
        "noignorecase"
    );
}

#[test]
fn bare_set_lists_what_differs_from_the_default() {
    let mut h = Headless::vim("x");
    h.keys(":set ts=2 noic<CR>:set<CR>");
    // The listing goes below the typed command line, as nvim's does (RFC-0027 §3).
    assert_eq!(
        h.status(),
        ":set\n--- Options ---\nnoignorecase          tabstop=2"
    );
    let mut h = Headless::vim("x");
    h.keys(":set<CR>");
    assert_eq!(h.status(), ":set\n--- Options ---");
    let mut h = Headless::vim("x");
    h.keys(":setlocal ts=2<CR>:setglobal<CR>");
    assert_eq!(h.status(), ":setglobal\n--- Global option values ---");
}

#[test]
fn scrolloff_is_settable() {
    let text: String = (1..=50).map(|i| format!("{i}\n")).collect();
    // 10 text rows (the bar and the message row are extra): `L` keeps 'scrolloff' rows of context
    // above the window's bottom; at the default 5, line 5 (nvim v0.13.0, a 10-row window, `so=5`).
    let mut h = Headless::with_size(Profile::Vim, &text, 80, 12);
    h.keys("L");
    assert_eq!(h.cursor_row_col().0, 5);
    let mut h = Headless::with_size(Profile::Vim, &text, 80, 12);
    h.keys(":set so=0<CR>L");
    assert_eq!(h.cursor_row_col().0, 10);
}

#[test]
fn hlsearch_tildeop_and_folds_keep_working() {
    assert_eq!(status_after(":set nohls<CR>:set hls?<CR>"), "nohlsearch");
    assert_eq!(status_after(":set top<CR>:set top?<CR>"), "  tildeop");
    assert_eq!(
        status_after(":set fdm=indent fdl=2<CR>:set fdm? fdl?<CR>"),
        "  foldmethod=indent\n  foldlevel=2"
    );
    assert_eq!(status_after(":set nofen<CR>:set fen?<CR>"), "nofoldenable");
}

/// RFC-0037 slice 3 (#2078): `'foldmethod'`, `'foldlevel'` and `'foldenable'` are window-local, as in
/// nvim v0.12.7 (probed headless with `vim.wo`/`vim.go`). `:setlocal` and `:set` in one window leave the
/// other window's value, `:setglobal` leaves the current window, a split copies the current window's
/// value, and `zR` writes the local copy only (RFC-0037 T1).
#[test]
fn fold_options_are_window_local() {
    assert_eq!(
        status_after(":split<CR>:setlocal fdm=indent<CR><C-w>w:set fdm?<CR>"),
        "  foldmethod=manual"
    );
    assert_eq!(
        status_after(":split<CR>:set fdl=3<CR><C-w>w:set fdl?<CR>"),
        "  foldlevel=0"
    );
    assert_eq!(
        status_after(":split<CR>:setlocal nofen<CR><C-w>w:set fen?<CR>"),
        "  foldenable"
    );
    assert_eq!(
        status_after(":setglobal fdm=indent<CR>:set fdm?<CR>"),
        "  foldmethod=manual"
    );
    assert_eq!(
        status_after(":setglobal fdm=indent<CR>:setglobal fdm?<CR>"),
        "  foldmethod=indent"
    );
    assert_eq!(
        status_after(":setlocal fdl=2<CR>:split<CR>:set fdl?<CR>"),
        "  foldlevel=2"
    );
    let mut h = Headless::vim("a\n  b\n    c\n    d\ne\n");
    h.keys(":set sw=2 fdm=indent<CR>zR:set fdl?<CR>");
    assert_eq!(h.status(), "  foldlevel=2");
    h.keys(":setglobal fdl?<CR>");
    assert_eq!(h.status(), "  foldlevel=0");
}

/// #1211: `'readonly'` (nvim v0.12.6, probed headless). The first change to an unmodified read-only
/// buffer gives W10, and so does starting Insert mode before a character is typed. It warns once until
/// `'readonly'` is set again, not after an undo back to the unmodified text; a buffer already modified
/// when `'readonly'` is set does not warn. The text still changes.
#[test]
fn readonly_warns_once_on_the_first_change() {
    const W10: &str = "W10: Warning: Changing a readonly file";
    assert_eq!(status_after(":set ro?<CR>"), "noreadonly");
    assert_eq!(status_after(":set ro<CR>:set ro?<CR>"), "  readonly");
    assert_eq!(
        status_after(":set ro<CR>:set noro<CR>:set ro?<CR>"),
        "noreadonly"
    );
    let mut h = Headless::vim("abc");
    h.keys(":set ro<CR>x");
    assert_eq!((h.status(), h.text().as_str()), (W10, "bc"));
    // `:set ts?` puts something else on the status line first.
    h.keys(":set ts?<CR>x");
    assert_eq!(
        (h.status(), h.text().as_str()),
        ("  tabstop=4", "c"),
        "once"
    );
    h.keys("uu:set ts?<CR>x");
    assert_eq!(
        h.status(),
        "  tabstop=4",
        "not again after undo to the unmodified text"
    );
    h.keys("u:set ro<CR>x");
    assert_eq!(h.status(), W10, "setting 'readonly' again warns again");
    // Insert mode warns as it starts.
    let mut h = Headless::vim("abc");
    h.keys(":set ro<CR>i");
    assert_eq!(h.status(), W10);
    // `:set noro` stops it; a modified buffer does not warn.
    assert_eq!(status_after(":set ro<CR>:set noro<CR>x"), "");
    let mut h = Headless::vim("abc");
    h.keys("x:set ro<CR>:set ts?<CR>x");
    assert_eq!((h.status(), h.text().as_str()), ("  tabstop=4", "c"));
    // A command-line change warns too.
    assert_eq!(status_after(":set ro<CR>:s/x/y/<CR>"), W10);
}

/// The search highlight after `keys` on `foo Foo FOO bar`.
fn highlighted(keys: &str) -> Vec<(usize, usize)> {
    let mut h = Headless::vim("foo Foo FOO bar");
    h.keys(keys);
    h.search_highlights()
}

#[test]
fn hlsearch_and_incsearch_follow_ignorecase_and_smartcase() {
    // nvim v0.12.6 (`screenattr` after `:set hls`): hlsearch paints what the search matches, under the
    // same 'ignorecase' / 'smartcase' and `\c` / `\C` (#824). ruse ships `ic` + `scs`.
    let (foo, cap, all) = (vec![(0, 3)], vec![(4, 7)], vec![(0, 3), (4, 7), (8, 11)]);
    assert_eq!(highlighted("/foo<CR>"), all);
    assert_eq!(highlighted("/Foo<CR>"), cap);
    assert_eq!(highlighted("/\\Cfoo<CR>"), foo);
    assert_eq!(highlighted(":set noic<CR>/foo<CR>"), foo);
    assert_eq!(highlighted(":set noic<CR>/\\cfoo<CR>"), all);
    assert_eq!(highlighted(":set noscs<CR>/Foo<CR>"), all);
    // Incsearch: the pattern being typed.
    assert_eq!(highlighted("/foo"), all);
    assert_eq!(highlighted("/Fo"), [(4, 6)]);
    // Changing the option repaints a held hlsearch pattern.
    assert_eq!(highlighted("/foo<CR>:set noic<CR>"), foo);
}

/// #1640: `:set display+=uhex` reaches the core's columns. nvim v0.12.7 on `a^Abcd`: with `uhex` the `^A`
/// is `<01>`, 4 cells, so `6|` lands on `b` (col 3) and `5|` still on the `^A`; without it `4|` is `b`.
#[test]
fn display_uhex_counts_a_control_char_as_four_cells() {
    let col = |keys: &str| {
        let mut h = Headless::vim("a\u{1}bcd\n");
        h.keys(keys);
        h.cursor()
    };
    assert_eq!(col("4|"), 2);
    assert_eq!(col(":set display+=uhex<CR>5|"), 1);
    assert_eq!(col(":set display+=uhex<CR>6|"), 2);
    assert_eq!(col(":set display+=uhex<CR>:set display-=uhex<CR>4|"), 2);
}

/// #2521: setting an option that changes display columns forgets the wanted column, as nvim's
/// `did_set_option` sets `w_set_curswant`, so the next vertical move measures the caret anew; an option
/// that changes no column keeps it, and so does `$` (the end of the line). nvim v0.13.0, measured with
/// `jl:set {opt}<CR>kjj` on `\tab`/`x`/`abcdefghij` (ts=8): forgotten lands on col 0, kept on col 7.
#[test]
fn a_display_column_option_forgets_the_wanted_column() {
    let row_col = |set: &str| {
        let mut h = Headless::vim("\tab\nx\nabcdefghij\n");
        h.keys(":set ts=8<CR>");
        h.keys(&["jl:", set, "<CR>kjj"].concat());
        h.cursor_row_col()
    };
    for set in [
        "set ts=2",
        "set ts=8",
        "setlocal ts=2",
        "setglobal ts=2",
        "set vts=2",
        "set nu",
        "set list",
        "set lbr",
        "set nowrap",
        "set dy=uhex",
    ] {
        assert_eq!(row_col(set), (3, 0), ":{set}");
    }
    for set in ["set sw=2", "set et", "set tw=5", "set ts?"] {
        assert_eq!(row_col(set), (3, 7), ":{set}");
    }
    // `$` stays the end of the line.
    let mut h = Headless::vim("\tab\nx\nabcdefghijklm\n");
    h.keys(":set ts=8<CR>$jk:set ts=2<CR>jj");
    assert_eq!(h.cursor_row_col(), (3, 12));
    // Under 'list' the caret on a tab stands on its first cell, so the column is the tab's start.
    let mut h = Headless::vim("\tab\nx\nabcdefghij\n");
    h.keys(":set ts=8<CR>jk:set list<CR>jj");
    assert_eq!(h.cursor_row_col(), (3, 0));
}
