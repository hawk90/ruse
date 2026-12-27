//! The session-level key intercepts of `pty_intercepts.rs`, driven through the headless session (#895):
//! the same `Session::on_key` the binary runs, without a PTY, so each case takes microseconds instead of a
//! process start. `pty_intercepts.rs` stays as the end-to-end check that the binary wires the same path.
//!
//! The terminal is 80x24 as in the PTY harness (a 22-row text area above the bar and the message row, as
//! nvim's default) at `scrolloff=3`, ruse's default before #2576, which [`SO`] sets in both. Expected
//! results match Neovim 0.12.6 unless a comment pins a known divergence by its issue.

use crate::support;
use support::hygiene::TestDir;

use ruse_core::{Mode, SelectKind};
use ruse_tui::headless::Headless;

/// `line1\n` … `line{n}\n`.
fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line{i}\n")).collect()
}

/// `numbered(n)` with the given 1-based lines removed.
fn without(n: usize, gone: &[usize]) -> String {
    (1..=n)
        .filter(|i| !gone.contains(i))
        .map(|i| format!("line{i}\n"))
        .collect()
}

/// The `'scrolloff'` the nvim measurements ran at.
const SO: &str = ":set so=3<CR>";

/// Open `text`, type `keys` then `<Esc>` at [`SO`], and return the buffer.
fn edit(text: &str, keys: &str) -> String {
    let mut h = Headless::vim(text);
    h.keys(SO).keys(keys).keys("<Esc>");
    assert!(!h.quit(), "keys {keys:?} quit the session");
    h.text()
}

// ---- `C-w` window prefix ------------------------------------------------------------------------------

#[test]
fn ctrl_w_s_and_v_split_and_ctrl_w_w_moves_focus() {
    assert_eq!(edit(&numbered(5), "<C-w>sjdd<C-w>wdd"), without(5, &[1, 2]));
    assert_eq!(edit(&numbered(5), "<C-w>vjdd<C-w>wdd"), without(5, &[1, 2]));
    let mut h = Headless::vim(&numbered(5));
    h.keys("<C-w>s");
    assert_eq!(h.workspace().window_count(), 2);
}

#[test]
fn ctrl_w_c_closes_the_focused_window() {
    let mut h = Headless::vim(&numbered(5));
    h.keys("<C-w>sjdd<C-w>c");
    assert_eq!(h.workspace().window_count(), 1);
    h.keys("dd");
    assert_eq!(h.text(), without(5, &[1, 2]));
}

/// The focused window's buffer name, its file name only.
fn focused_name(h: &Headless) -> String {
    let ws = h.workspace();
    let name = ws.buffer_name(ws.focused_buffer()).unwrap_or_default();
    std::path::Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// #2098: `:split {file}` / `:vsplit +N {file}` open the file in the new window. nvim v0.12.7: two
/// windows, the new one focused on `b.txt` (at line N), the other still on `a.txt`; `:split` of the current
/// buffer's own file neither re-reads it nor refuses its unsaved changes; a file that cannot be edited
/// closes the new window again (`do_exedit`).
#[test]
fn split_with_a_file_opens_it_in_the_new_window() {
    let dir = TestDir::new("split-file");
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    std::fs::write(&a, "a1\na2\na3\n").unwrap();
    std::fs::write(&b, "b1\nb2\nb3\n").unwrap();
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &a);
    h.keys(&format!(":split {}<CR>", b.display()));
    assert_eq!(h.workspace().window_count(), 2, "{}", h.status());
    assert_eq!(focused_name(&h), "b.txt");
    assert_eq!(h.text(), "b1\nb2\nb3\n");
    h.keys("<C-w>w");
    assert_eq!(
        focused_name(&h),
        "a.txt",
        "the other window keeps its buffer"
    );

    h.keys(&format!(":only<CR>:vsplit +2 {}<CR>", b.display()));
    assert_eq!(h.workspace().window_count(), 2);
    assert_eq!(h.workspace().split_dir(), ruse_core::SplitDir::Vertical);
    assert_eq!(focused_name(&h), "b.txt");
    assert_eq!(h.cursor_row_col().0, 2, "+2 runs in the new window");

    h.keys("<C-w>w:only<CR>x");
    h.keys(&format!(":split {}<CR>", a.display()));
    assert_eq!(h.workspace().window_count(), 2, "{}", h.status());
    assert_eq!(h.text(), "1\na2\na3\n", "its own file is not re-read");
    assert!(!h.status().starts_with("E37"), "{}", h.status());

    h.keys(&format!(":only<CR>:split ++enc=nosuch {}<CR>", b.display()));
    assert!(h.status().starts_with("E"), "{}", h.status());
    assert_eq!(
        h.workspace().window_count(),
        1,
        "the failed edit closes the new window"
    );
    assert_eq!(focused_name(&h), "a.txt");
}

#[test]
fn ctrl_w_prefix_swallows_an_unknown_second_key() {
    assert_eq!(edit("abc\n", "<C-w>x"), "abc\n");
}

#[test]
fn ctrl_w_in_insert_deletes_a_word_not_a_window_prefix() {
    assert_eq!(edit("one two\n", "A<C-w><Esc>"), "one \n");
}

/// #851: the `q` of `C-w q` reaches the window command, not the macro layer. On the last window it quits.
#[test]
fn ctrl_w_q_quits_on_the_last_clean_window() {
    let mut h = Headless::vim("a\n");
    h.keys("<C-w>q");
    assert!(h.quit());
}

/// `C-w q` on the last window is `:quit`, so unsaved changes refuse it with E37, as in Neovim.
#[test]
fn ctrl_w_q_refuses_a_modified_last_window() {
    let mut h = Headless::vim("a\n");
    h.keys("x<C-w>q");
    assert!(!h.quit());
    assert!(h.status().starts_with("E37"), "status {:?}", h.status());
    // Nothing is left armed: the next key is an ordinary command.
    h.keys("ib<Esc>");
    assert_eq!(h.text(), "b\n");
}

#[test]
fn ctrl_w_q_closes_a_split_without_quitting() {
    let mut h = Headless::vim("a\n");
    h.keys("x<C-w>s<C-w>q");
    assert!(!h.quit());
    assert_eq!(h.workspace().window_count(), 1);
}

/// #1068: `{count}C-w w` goes to window `count`, clamped to the last one; the count may also follow `C-w`.
/// nvim 0.12.6 with three windows: `2<C-w>w` -> 2, `9<C-w>w` -> 3, `<C-w>3w` -> 3, `1<C-w>W` -> 1.
/// (ruse opens a split below the focused window, nvim above, so the window numbers differ; the count
/// semantics are what is pinned.)
#[test]
fn counted_ctrl_w_w_goes_to_that_window() {
    let focus = |keys: &str| {
        let mut h = Headless::vim(
            "a
b
",
        );
        h.keys("<C-w>s<C-w>s").keys(keys);
        assert_eq!(h.workspace().window_count(), 3);
        h.workspace().focus()
    };
    assert_eq!(focus(""), 2);
    assert_eq!(focus("1<C-w>w"), 0);
    assert_eq!(focus("2<C-w>w"), 1);
    assert_eq!(
        focus("9<C-w>w"),
        2,
        "a count past the last window goes to the last"
    );
    assert_eq!(focus("1<C-w><C-w>"), 0);
    assert_eq!(focus("<C-w>1w"), 0, "the count may follow C-w");
    assert_eq!(focus("<C-w>12w"), 2);
    assert_eq!(focus("1<C-w>W"), 0);
    // Without a count `w` / `C-w` step forward and `W` back, wrapping.
    assert_eq!(focus("<C-w>w"), 0);
    assert_eq!(focus("<C-w><C-w>"), 0);
    assert_eq!(focus("<C-w>W"), 1);
    assert_eq!(focus("1<C-w>w<C-w>W"), 2);
    // The count is the window command's: it does not leak into the next command.
    let mut h = Headless::vim(
        "abcdef
",
    );
    h.keys("<C-w>s2<C-w>wx");
    assert_eq!(
        h.text(),
        "bcdef
"
    );
}

// ---- `z` scroll prefix (observed through `H`/`M`/`L`, which read the viewport) ---------------------------

#[test]
fn zt_then_h_lands_on_the_cursor_line() {
    assert_eq!(edit(&numbered(100), "50GztHdd"), without(100, &[50]));
}

#[test]
fn zb_then_h_and_l() {
    assert_eq!(edit(&numbered(100), "50GzbHdd"), without(100, &[35]));
    assert_eq!(edit(&numbered(100), "50GzbLdd"), without(100, &[50]));
}

#[test]
fn zz_then_m_lands_on_the_cursor_line() {
    assert_eq!(edit(&numbered(100), "50GzzMdd"), without(100, &[50]));
}

#[test]
fn zt_sets_the_view_top_inside_scrolloff() {
    let mut h = Headless::vim(&numbered(100));
    h.keys(SO).keys("50Gzt");
    assert_eq!(
        h.workspace().focused().view.top(),
        46,
        "line 50 sits 3 rows below the top"
    );
}

// ---- `H`/`M`/`L` with a count and under an operator ---------------------------------------------------

#[test]
fn counted_h_counts_from_the_top() {
    assert_eq!(edit(&numbered(100), "50Gzt2Hdd"), without(100, &[50]));
}

#[test]
fn d_l_deletes_through_the_true_bottom_line_ignoring_scrolloff() {
    let gone: Vec<usize> = (50..=68).collect();
    assert_eq!(edit(&numbered(100), "50GztdL"), without(100, &gone));
}

#[test]
fn d_h_deletes_through_the_true_top_line_ignoring_scrolloff() {
    let gone: Vec<usize> = (32..=50).collect();
    assert_eq!(edit(&numbered(100), "50GzbdH"), without(100, &gone));
}

// ---- `zf{motion}`, Visual `zf`, `zo`/`zc` -------------------------------------------------------------

#[test]
fn zf_with_a_motion_folds_the_lines_it_covers() {
    assert_eq!(edit(&numbered(10), "zfjzo]zdd"), without(10, &[2]));
    assert_eq!(edit(&numbered(10), "zf2jzo]zdd"), without(10, &[3]));
    assert_eq!(edit(&numbered(10), "5Gzfggzo]zdd"), without(10, &[5]));
}

#[test]
fn zf_reports_the_folded_line_count() {
    let mut h = Headless::vim(&numbered(10));
    h.keys("zf2j");
    assert_eq!(h.status(), "folded 3 lines");
}

#[test]
fn zf_with_a_count_before_it() {
    assert_eq!(edit(&numbered(10), "3zfjzo]zdd"), without(10, &[4]));
}

#[test]
fn zf_cancelled_by_escape_makes_no_fold() {
    assert_eq!(edit(&numbered(10), "zf<Esc>zo]zdd"), without(10, &[1]));
}

#[test]
fn visual_zf_folds_the_selection() {
    assert_eq!(edit(&numbered(10), "Vjzfzo]zdd"), without(10, &[2]));
}

#[test]
fn zo_opens_the_fold_so_j_enters_it() {
    assert_eq!(edit(&numbered(10), "zfjzojdd"), without(10, &[2]));
}

/// #819: `zc` keeps the cursor on its line inside the fold, and `j` from a closed fold goes to the line
/// after it (Neovim).
#[test]
fn zc_keeps_the_cursor_and_j_leaves_the_closed_fold() {
    assert_eq!(edit(&numbered(10), "zfjzojzczodd"), without(10, &[2]));
    assert_eq!(edit(&numbered(10), "zfjjzodd"), without(10, &[3]));
}

/// #2555: nvim 0.13.0, 'foldopen' empty: `vjj` lands on `[5, 1]`, `vjhj` on `[5, 0]`.
#[test]
fn a_visual_end_in_a_closed_fold_keeps_or_resets_its_wanted_column() {
    let text = "L1\nL2\nL3\nL4xy\nabcdef\nL6\n";
    for (keys, want) in [("jzf2jgglvjj", (5, 1)), ("jzf2jgglvjhj", (5, 0))] {
        let mut h = Headless::vim(text);
        h.set_options("foldopen=").expect("'foldopen' empty");
        h.keys(keys);
        assert_eq!(h.cursor_row_col(), want, "{keys}");
    }
}

// ---- `[z`/`]z` fold navigation, and the engine's own bracket commands --------------------------------

#[test]
fn bracket_z_moves_to_the_fold_start_and_end() {
    assert_eq!(edit(&numbered(10), "3Gzf3jzo5G[zdd"), without(10, &[3]));
    assert_eq!(edit(&numbered(10), "3Gzf3jzo5G]zdd"), without(10, &[6]));
}

#[test]
fn bracket_p_still_reaches_the_engine() {
    assert_eq!(edit("a\nb\n", "yyj]p"), "a\nb\na\n");
}

/// #679: the `[` given to `r` is only its argument, so `zz` recenters and `x` deletes the `[`, as in Neovim.
#[test]
fn r_bracket_does_not_arm_the_bracket_prefix() {
    assert_eq!(edit("abc\n", "r[zzx"), "bc\n");
}

// ---- Keys the engine is waiting for are never intercepted (#679) ---------------------------------------

#[test]
fn intercept_letters_reach_a_pending_find_or_replace() {
    let line = "abc [z zHLq&@ xyz\nnext\n";
    for (keys, want) in [
        ("fzx", "abc [ zHLq&@ xyz\nnext\n"),
        ("fHx", "abc [z zLq&@ xyz\nnext\n"),
        ("fLx", "abc [z zHq&@ xyz\nnext\n"),
        ("fqx", "abc [z zHL&@ xyz\nnext\n"),
        ("f@x", "abc [z zHLq& xyz\nnext\n"),
        ("f&x", "abc [z zHLq@ xyz\nnext\n"),
        ("rz", "zbc [z zHLq&@ xyz\nnext\n"),
        ("rM", "Mbc [z zHLq&@ xyz\nnext\n"),
        ("rq", "qbc [z zHLq&@ xyz\nnext\n"),
    ] {
        assert_eq!(edit(line, keys), want, "keys {keys:?}");
    }
}

#[test]
fn an_argument_q_leaves_nothing_armed() {
    // After `rq`/`fq` the macro layer holds no `q` prefix, so `:q` still quits.
    let mut h = Headless::vim("abq\n");
    h.keys("rqfq:q!<CR>");
    assert!(h.quit());
}

#[test]
fn marks_and_registers_named_z_and_q_work() {
    assert_eq!(edit("abc def\n", "mzw`zx"), "bc def\n");
    assert_eq!(edit("abc\n", "\"qyy\"qP"), "abc\nabc\n");
    assert_eq!(edit("abc\n", "\"zyy\"zp"), "abc\nabc\n");
}

#[test]
fn the_second_key_of_g_reaches_the_engine() {
    assert_eq!(edit("aa\nbb\ncc\n", "gqj"), "aa bb\ncc\n");
    assert_eq!(edit("aa\nbb\ncc\n", "2gqq"), "aa bb\ncc\n");
    assert_eq!(edit("a a\na a\n", ":s/a/b/g<CR>g&"), "b b\nb b\n");
}

#[test]
fn native_leader_q_quits() {
    let mut h = Headless::new(ruse_tui::headless::Profile::Native, "a\n");
    h.keys("<Space>q");
    assert!(h.quit());
}

// ---- Intercepts consume their count and cancel an armed operator (#850) ---------------------------------

#[test]
fn counted_z_goes_to_the_line_and_drops_the_count() {
    let ab = "alpha beta\n".repeat(10);
    let line5 = |s: &str| {
        let mut v: Vec<&str> = vec!["alpha beta"; 10];
        v[4] = s;
        v.iter().map(|l| format!("{l}\n")).collect::<String>()
    };
    assert_eq!(edit(&ab, "5zzx"), line5("lpha beta"));
    assert_eq!(edit(&ab, "lll5zzx"), line5("alpa beta"));
    assert_eq!(edit(&ab, "4jlll5ztx"), line5("alpa beta"));
}

#[test]
fn session_chords_do_not_leak_their_count() {
    let ab = "alpha beta\n";
    for keys in [
        "3&x",
        "3<C-w>wx",
        "2<C-l><Esc>x",
        "2<C-p><Esc>x",
        "2<C-b><Esc>x",
        "2<C-f><Esc>x",
    ] {
        assert_eq!(edit(ab, keys), "lpha beta\n", "keys {keys:?}");
    }
}

#[test]
fn session_chords_cancel_an_armed_operator() {
    let text = numbered(5);
    for keys in [
        "dzzj", "dztj", "d<C-l>j", "d<C-w>wj", "d<C-e>j", "d<C-d>j", "d&j",
    ] {
        assert_eq!(edit(&text, keys), text, "keys {keys:?}");
    }
}

/// #2520: a chord that cancels an operator consumes only itself unless nvim reads a second char for it
/// under an operator (`z` does, NV_NCH_ALW; `C-w` does not, NV_NCH_NOP): `y<C-w>x` runs `x` (nvim v0.13.0).
#[test]
fn a_cancelling_chord_takes_the_next_key_only_when_nvim_reads_one() {
    for (keys, want) in [
        ("y<C-w>x", "b\n"),
        ("d<C-w>x", "b\n"),
        ("d2<C-w>x", "b\n"),
        ("gU<C-w>x", "b\n"),
        ("d<C-w>:s/a/X/<CR>", "Xb\n"),
        ("d<C-e>x", "b\n"),
        ("d&x", "b\n"),
        // `z` takes its key first, so `x` is `zx` and nothing is deleted.
        ("dzx", "ab\n"),
    ] {
        assert_eq!(edit("ab\n", keys), want, "keys {keys:?}");
    }
    // The cursor moves with the `j` after `d<C-w>`, as a motion of its own.
    let mut h = Headless::vim("a\nb\n");
    h.keys("d<C-w>j");
    assert_eq!(h.cursor_row_col(), (2, 0));
}

#[test]
fn counted_ampersand_substitutes_count_lines_and_rejects_a_range_past_the_end() {
    assert_eq!(edit("a a\na a\na a\n", ":s/a/b/<CR>j2&"), "b a\nb a\nb a\n");
    let mut h = Headless::vim("a a\na a\na a\n");
    h.keys(":s/a/b/<CR>j5&");
    assert_eq!(h.status(), "E16: Invalid range");
    assert_eq!(h.text(), "b a\na a\na a\n");
}

// ---- The macro layer never takes a key another layer owns (#851) ----------------------------------------

#[test]
fn confirm_loop_q_ends_the_loop() {
    let mut h = Headless::vim("a\na\na\n");
    h.keys(":set report=0<CR>:%s/a/b/gc<CR>yq");
    assert_eq!(h.status(), "1 substitution on 1 line");
    // The cursor is on the match `q` was typed at, as nvim leaves it (#1628).
    h.keys("x");
    assert_eq!(
        h.text(),
        "b\n\na\n",
        "the next key is a command, not a register name"
    );
}

#[test]
fn picker_query_takes_q_and_at() {
    assert_eq!(edit("aaa\nqq@u\nccc\n", "<C-l>qq@u<CR>dd"), "aaa\nccc\n");
}

#[test]
fn recording_q_is_text_in_insert_and_a_find_target() {
    let mut h = Headless::vim("abqcq\n");
    h.keys("qqfqxq");
    assert_eq!(h.text(), "abcq\n");
    assert_eq!(h.status(), "recorded @q (3 keys)");
    let mut h = Headless::vim("alpha\n");
    h.keys("qaiq<Esc>q");
    assert_eq!(h.text(), "qalpha\n");
    assert_eq!(h.status(), "recorded @a (3 keys)");
}

#[test]
fn counted_q_drops_the_count() {
    assert_eq!(edit("foo bar baz\n", "3qaxq"), "oo bar baz\n");
    assert_eq!(edit("foo bar baz\n", "3qa<Esc>qx"), "oo bar baz\n");
}

// ---- Normal chords resolved in the session -----------------------------------------------------------

#[test]
fn ampersand_repeats_the_last_substitute_on_the_current_line() {
    assert_eq!(edit("ab\nab\n", ":s/b/X/<CR>j&"), "aX\naX\n");
}

#[test]
fn ampersand_without_a_substitute_reports_it() {
    let mut h = Headless::vim("ab\n");
    h.keys("&");
    assert_eq!(h.status(), "E33: No previous substitute regular expression");
}

#[test]
fn ctrl_d_and_ctrl_u_move_half_a_page() {
    assert_eq!(edit(&numbered(30), "<C-d>dd"), without(30, &[12]));
    assert_eq!(edit(&numbered(30), "<C-d><C-u>dd"), without(30, &[1]));
}

#[test]
fn ctrl_e_scrolls_and_drags_the_cursor_inside_scrolloff() {
    assert_eq!(edit(&numbered(30), "<C-e>dd"), without(30, &[5]));
    assert_eq!(edit(&numbered(30), "3<C-e>dd"), without(30, &[7]));
}

#[test]
fn pickers_own_the_keystream_until_escape() {
    for open in ["<C-p>", "<C-l>"] {
        assert_eq!(
            edit("abc\n", &format!("{open}x<Esc>")),
            "abc\n",
            "picker {open}"
        );
    }
    // `C-b` / `C-f` open the buffer / file pickers under Native only; under Vim they page-scroll.
    for open in ["<C-b>", "<C-f>"] {
        let mut h = Headless::new(ruse_tui::headless::Profile::Native, "abc\n");
        h.keys(&format!("{open}x<Esc>"));
        assert_eq!(h.text(), "abc\n", "native picker {open}");
    }
}

#[test]
fn line_picker_jumps_to_the_chosen_line() {
    assert_eq!(edit(&numbered(10), "<C-l>line7<CR>dd"), without(10, &[7]));
}

/// The line numbers of the picker rows (`07|     7: line7`) on `h`'s screen, top to bottom.
fn picker_lines(h: &mut Headless) -> Vec<usize> {
    h.screen()
        .lines()
        .filter_map(|l| {
            l.split_once('|')?
                .1
                .trim()
                .split_once(": line")?
                .0
                .parse()
                .ok()
        })
        .collect()
}

/// #2059: a picker keeps its window while the selection moves inside it, as the cmdline pum and nvim's
/// pum do (`pum_set_selected`): stepping down keeps three rows below the selection, and stepping back up
/// leaves the window until three rows above the selection are needed. The window used to be recomputed
/// every frame, so the first step up jumped it to end at the selection.
#[test]
fn a_picker_keeps_its_window_like_the_nvim_pum() {
    // 11 rows: nine picker rows above the status line and the prompt.
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, &numbered(30), 40, 11);
    h.keys("<C-l>");
    let shown = picker_lines(&mut h);
    assert_eq!(shown, (1..=9).collect::<Vec<_>>());
    // One key per frame, as typed.
    for _ in 0..15 {
        h.keys("<Down>");
        h.screen();
    }
    // The selection is line 16, three rows of context below it.
    assert_eq!(picker_lines(&mut h), (11..=19).collect::<Vec<_>>());
    for _ in 0..2 {
        h.keys("<Up>");
        h.screen();
    }
    // Line 14 has three rows above it in the window: the window stays.
    assert_eq!(picker_lines(&mut h), (11..=19).collect::<Vec<_>>());
    h.keys("<Up>");
    assert_eq!(picker_lines(&mut h), (10..=18).collect::<Vec<_>>());
}

// ---- Insert chords resolved in the session -----------------------------------------------------------

#[test]
fn insert_ctrl_y_and_ctrl_e_copy_from_the_adjacent_lines() {
    assert_eq!(
        edit(&numbered(3), "jo<C-y><C-y><C-e>"),
        "line1\nline2\nlin\nline3\n"
    );
}

#[test]
fn insert_ctrl_n_completes_a_keyword() {
    assert_eq!(
        edit(&numbered(3), "Goli<C-n>"),
        "line1\nline2\nline3\nline1\n"
    );
}

/// #602: `CTRL-X` reaches the insert engine past the LSP coordinator (no server here), so `CTRL-X CTRL-L`
/// completes the nearest whole line above, as Neovim does.
#[test]
fn insert_ctrl_x_ctrl_l_completes_the_line() {
    assert_eq!(
        edit(&numbered(3), "Goli<C-x><C-l>"),
        "line1\nline2\nline3\nline3\n"
    );
}

/// #602: with no language server, `CTRL-X CTRL-O` is not claimed by the coordinator: it reports nvim's
/// `E764`, the engine ends the submode inserting nothing, and Insert goes on.
#[test]
fn insert_ctrl_x_ctrl_o_without_a_server_inserts_nothing() {
    let mut h = Headless::vim("ab\n");
    h.keys("A<C-x><C-o>z<Esc>");
    assert_eq!(h.text(), "abz\n");
    assert_eq!(h.emsg(), "E764");
}

// ---- Macros and the Ex line through the session ------------------------------------------------------

#[test]
fn a_recorded_macro_reports_and_replays() {
    let mut h = Headless::vim("a\nb\nc\n");
    h.keys("qqA!<Esc>jq");
    assert_eq!(h.status(), "recorded @q (4 keys)");
    h.keys("2@q");
    assert_eq!(h.text(), "a!\nb!\nc!\n");
}

#[test]
fn at_colon_repeats_the_last_ex_line() {
    let mut h = Headless::vim("a\nb\nc\n");
    h.keys(":s/$/!/<CR>j@:j@:");
    assert_eq!(h.text(), "a!\nb!\nc!\n");
}

#[test]
fn at_colon_without_an_ex_line_is_e30() {
    let mut h = Headless::vim("a\n");
    h.keys("@:");
    assert_eq!(h.status(), "E30: No previous command line");
}

/// #1068: `@{reg}` and `Q` run from charwise and blockwise Visual as if the keys were typed there, the count
/// repeating them; `q` records from Visual. Ground truth: nvim 0.12.6, typed keys.
#[test]
fn at_and_q_run_a_macro_in_visual() {
    const ONE: &str = "abc def ghi\n";
    assert_eq!(edit(ONE, "qalq0v@ad"), "c def ghi\n");
    assert_eq!(edit(ONE, "qalq0v2@ad"), " def ghi\n");
    assert_eq!(edit(ONE, "qalq0vQd"), "c def ghi\n");
    assert_eq!(edit(ONE, "qaxq0v@a"), "c def ghi\n");
    assert_eq!(edit(ONE, "vqalqd"), "c def ghi\n");
    assert_eq!(
        edit("abc\ndef\nghi\njkl\n", "qaxqj<C-v>j@ad"),
        "bc\nef\nhi\njkl\n"
    );
    // `@:` from Visual repeats the Ex line over the selection (`:'<,'>`).
    assert_eq!(edit("a\na\na\na\n", ":s/a/X/<CR>jvj@:"), "X\nX\nX\na\n");
    // A Select-mode `@` is typed text, not a macro.
    assert_eq!(edit(ONE, "qalq0gh@"), "@bc def ghi\n");
}

/// #1068: in linewise Visual, `@{reg}` and `Q` run the register once per selected line from its column 0
/// and ignore the count (nvim's `v_@-default`, `:'<,'>normal! @{reg}`). Ground truth: nvim 0.12.6.
#[test]
fn linewise_visual_at_runs_the_macro_on_each_line() {
    const FOUR: &str = "abc\ndef\nghi\njkl\n";
    let run = |keys: &str| {
        let mut h = Headless::vim(FOUR);
        h.keys(keys);
        assert!(!h.quit());
        (h.text(), h.cursor_row_col())
    };
    assert_eq!(run("qaxqjVj@a"), ("bc\nef\nhi\njkl\n".into(), (3, 0)));
    assert_eq!(run("qaxqjVj3@a"), ("bc\nef\nhi\njkl\n".into(), (3, 0)));
    assert_eq!(run("qaxqjVjQ"), ("bc\nef\nhi\njkl\n".into(), (3, 0)));
    assert_eq!(run("qaxqGVk@a"), ("bc\ndef\nhi\nkl\n".into(), (4, 0)));
    // `@@` afterwards repeats it once, in Normal mode.
    assert_eq!(run("qaxqjVj@a@@"), ("bc\nef\ni\njkl\n".into(), (3, 0)));
    // Each run starts at column 0, and one left in Insert is ended before the next line.
    assert_eq!(
        run("qaAx<Esc>qjVj@a"),
        ("abcx\ndefx\nghix\njkl\n".into(), (3, 3))
    );
    // Lines are not renumbered after a run deletes some: line 2 of what is left is next. (Unterminated, as
    // `dd` on the last line of a terminated buffer leaves the cursor past it.)
    let mut h = Headless::vim("abc\ndef\nghi\njkl");
    h.keys("qaddqVj@a");
    assert_eq!((h.text(), h.cursor_row_col()), ("ghi".into(), (1, 0)));
}

#[test]
fn star_searches_the_word_and_sets_hlsearch_pattern() {
    let mut h = Headless::vim("foo bar\nfoo\n");
    h.keys("*");
    assert_eq!(h.cursor_row_col(), (2, 0));
}

#[test]
fn info_commands_print_to_the_status_line() {
    let mut h = Headless::vim("Hi\n");
    h.keys("lga");
    assert_eq!(h.status(), "<i>  105,  Hex 69,  Octal 151");
}

#[test]
fn alt_key_in_the_vim_profile_is_escape_then_the_key() {
    // `<M-x>` (`ESC x` read as one Alt chord, #896) leaves Insert, then `x` deletes the char under the cursor.
    let mut h = Headless::vim("\n");
    h.keys("ihello<M-x>");
    assert_eq!(h.text(), "hell\n");
}

/// Open `text` with Vim's factory search case, type `keys`, and return the session.
fn run(text: &str, keys: &str) -> Headless {
    let mut h = Headless::vim(text).vanilla_search_case();
    h.keys(keys);
    h
}

#[test]
fn put_from_an_empty_register_is_e353_and_spends_the_register() {
    let h = run("abc\n", "\"ap");
    assert_eq!(h.status(), "E353: Nothing in register a");
    assert_eq!(h.text(), "abc\n");
    // The `"a` is spent: the next `p` reads the unnamed register (#901, nvim v0.12.6).
    assert_eq!(run("abc\n", "\"apyl$p").text(), "abca\n");
    assert_eq!(run("abc\n", "p").status(), "E353: Nothing in register \"");
    assert_eq!(
        run("abc\n", "\":p").status(),
        "E30: No previous command line"
    );
    assert_eq!(
        run("abc\n", "\"_p").status(),
        "",
        "the black hole puts nothing quietly"
    );
}

#[test]
fn an_unset_mark_is_e20_and_nothing_runs() {
    let h = run("abc\ndef\n", "jd'a");
    assert_eq!(h.status(), "E20: Mark not set");
    assert_eq!(h.text(), "abc\ndef\n");
    assert_eq!(h.cursor_row_col(), (2, 0));
}

#[test]
fn a_search_that_matches_nowhere_is_e486_and_nothing_runs() {
    let h = run("abc def\n", "wd/zzz<CR>");
    assert_eq!(h.status(), "E486: Pattern not found: zzz");
    assert_eq!(h.text(), "abc def\n");
    assert_eq!(h.cursor_row_col(), (1, 4));
    // The keys typed after it still run (they are typed, not flushed).
    assert_eq!(run("abc\n", "l/zzz<CR>x").text(), "ac\n");
}

/// #2176: a search that fails still sets `"/`, as nvim stores the pattern before it scans (probed on nvim
/// 0.13.0, now the pin, which 0.12.7 agreed with per the issue: `/zzz<CR>` -> E486, `@/` is `zzz`). An
/// abandoned search (`<Esc>`, CTRL-C on the line) leaves `"/` as it was. Read from the store without
/// another command, so no later dispatch refreshes the register first.
#[test]
fn a_failed_search_sets_the_search_register() {
    for (keys, want) in [
        ("/zzz<CR>", "zzz"),
        ("/foo<CR>/zzz<CR>", "zzz"),
        ("/foo<CR>?zzz<CR>", "zzz"),
        ("/foo<CR>/zzz<CR>n", "zzz"),
        ("/foo<CR>d/zzz<CR>", "zzz"),
        ("/foo<CR>!/zzz<CR>", "zzz"),
        (":set nows<CR>G$/foo<CR>", "foo"),
        ("/foo<CR>/zzz<Esc>", "foo"),
        ("/foo<CR>/zz<C-c>", "foo"),
        ("/zzz<Esc>", ""),
    ] {
        let h = run("foo bar\nbaz foo\nqux\n", keys);
        assert_eq!(search_register(&h), want, "{keys}");
    }
    // `*` under 'nowrapscan' that finds nothing below still records its pattern.
    let h = run("foo bar\nbaz foo\nqux\n", ":set nows<CR>j$b*");
    assert_eq!(
        h.status(),
        "E385: Search hit BOTTOM without match for: \\<foo\\>"
    );
    assert_eq!(search_register(&h), "\\<foo\\>");
    // The Emacs profile's isearch never writes `"/`.
    let mut h = Headless::emacs("foo bar\nbaz foo\nqux\n");
    h.keys("<C-s>zzz<CR>");
    assert_eq!(search_register(&h), "");
}

/// #2271: an Ex command that searches sets `"/` once its line has run, matched or failed, as nvim stores the
/// pattern before it scans (nvim 0.13.0, `tools/parity/fixtures/nvim/i2271.jsonl`): `:s`, `:g`, `:v` and a
/// `:/pat/` range do, `:sort /pat/` does not, and `:keeppatterns` puts it back. Read from the store, so no
/// later command refreshes it first; `":` is stored at the same point.
#[test]
fn an_ex_command_that_searches_sets_the_search_register() {
    for (keys, want) in [
        ("/foo<CR>:s/zzz/x/<CR>", "zzz"),
        ("/foo<CR>:s/bar/x/<CR>", "bar"),
        ("/foo<CR>:%s/ba/x/<CR>", "ba"),
        ("/foo<CR>:g/zzz/d<CR>", "zzz"),
        ("/foo<CR>:g/baz/d<CR>", "baz"),
        // The command `:g` runs searches last.
        ("/foo<CR>:g/baz/s/z/Z/<CR>", "z"),
        ("/foo<CR>:v/a/d<CR>", "a"),
        ("/foo<CR>:/baz/<CR>", "baz"),
        ("/foo<CR>:/zzz/<CR>", "zzz"),
        ("/foo<CR>:sort /./<CR>", "foo"),
        ("/foo<CR>:keeppatterns s/bar/x/<CR>", "foo"),
    ] {
        let h = run("foo bar\nbaz\n", keys);
        assert_eq!(search_register(&h), want, "{keys}");
    }
    let h = run("foo bar\nbaz\n", ":s/zzz/x/<CR>");
    assert_eq!(
        String::from_utf8_lossy(h.registers().get(Some(':')).text()),
        "s/zzz/x/"
    );
}

/// The `"/` slot as stored, without the refresh a `"/p` or `c_CTRL-R` runs first (`:registers` does not
/// list it).
fn search_register(h: &Headless) -> String {
    String::from_utf8_lossy(h.registers().get(Some('/')).text()).into_owned()
}

/// #1670: CTRL-C during a search stops it (the scan polls the interrupt between lines). As nvim 0.12.7
/// (probed: an interrupted `/\(.*\)\{5}z` on 3 M lines): the cursor stays, the message is the error
/// `Interrupted` (`v:errmsg`, no E-number),
/// and the pattern is the last search pattern and in the history anyway, since nvim stores it before it
/// scans. The interrupt is raised before `<CR>`, as the hook would raise it once the scan starts.
#[test]
fn an_interrupted_search_keeps_the_cursor_and_says_interrupted() {
    for (keys, ws) in [
        ("/alpha", ""),
        ("?alpha", ""),
        ("/alpha", ":set nows<CR>"),
        ("/zzz", ""),
    ] {
        let mut h = Headless::vim("one\ntwo alpha\nthree\n");
        h.keys(ws).keys("jl");
        h.keys(keys);
        ruse_core::interrupt::raise();
        h.keys("<CR>");
        assert!(!ruse_core::interrupt::take(), "{keys}: the key settled it");
        assert_eq!(h.cursor_row_col(), (2, 1), "{keys}{ws}");
        assert_eq!(h.status(), "Interrupted", "{keys}{ws}");
        assert!(h.status_is_error(), "{keys}{ws}: nvim gives it as an error");
        assert_eq!(h.engine().last_search(), Some(&keys[1..]), "{keys}{ws}");
        // The interrupt is spent: `n` searches again.
        h.keys("n");
        let want = if keys.ends_with("zzz") {
            (2, 1)
        } else {
            (2, 4)
        };
        assert_eq!(h.cursor_row_col(), want, "{keys}{ws}");
    }
    // `gn` has no check before it runs: the core's scan stops, and the run reports it the same way.
    let mut h = Headless::vim("one\ntwo alpha\nthree\n");
    h.keys("/alpha<CR>ggg");
    let at = h.cursor_row_col();
    ruse_core::interrupt::raise();
    h.keys("n");
    assert!(!ruse_core::interrupt::take());
    assert_eq!(h.cursor_row_col(), at);
    assert_eq!(h.mode(), ruse_core::Mode::Normal);
    assert_eq!(h.status(), "Interrupted");
    assert!(h.status_is_error());
}

/// #1558: under 'nowrapscan' a search that finds nothing before the edge says nvim's E385 / E384 (also
/// for a pattern that matches nowhere), the cursor stays, and an operator over it does nothing.
#[test]
fn nowrapscan_searches_say_hit_bottom_or_top() {
    let h = run("a\nb\na\nb\n", ":set nows<CR>G/a<CR>");
    assert_eq!(h.status(), "E385: Search hit BOTTOM without match for: a");
    assert_eq!(h.cursor_row_col(), (4, 0));
    let h = run("a\nb\na\n", ":set nows<CR>?b<CR>");
    assert_eq!(h.status(), "E384: Search hit TOP without match for: b");
    assert_eq!(h.cursor_row_col(), (1, 0));
    let h = run("a\nb\n", ":set nows<CR>/zzz<CR>");
    assert_eq!(h.status(), "E385: Search hit BOTTOM without match for: zzz");
    let h = run("a\nb\na\n", ":set nows<CR>jd/b<CR>");
    assert_eq!(h.status(), "E385: Search hit BOTTOM without match for: b");
    assert_eq!(h.text(), "a\nb\na\n");
    let h = run("abc def\n", ":set nows<CR>l*");
    assert_eq!(
        h.status(),
        "E385: Search hit BOTTOM without match for: \\<abc\\>"
    );
    assert_eq!(h.cursor_row_col(), (1, 0));
    let h = run("a\nb\na\nb\n", ":set nows<CR>G:/a/d<CR>");
    assert_eq!(h.status(), "E385: Search hit BOTTOM without match for: a");
    assert_eq!(h.text(), "a\nb\na\nb\n");
    // 'wrapscan' (the default) wraps.
    let h = run("a\nb\na\nb\n", ":set nows<CR>:set ws<CR>G/a<CR>");
    assert_eq!(h.cursor_row_col(), (1, 0));
}

#[test]
fn quiet_substitute_and_global_misses_are_not_errors() {
    assert_eq!(run("abc\n", ":s/zzz/y/e<CR>").status(), "");
    assert_eq!(
        run("abc\n", ":g/zzz/d<CR>").status(),
        "Pattern not found: zzz"
    );
    assert_eq!(
        run("abc\n", ":foo<CR>").status(),
        "E492: Not an editor command: foo"
    );
}

#[test]
fn at_at_before_any_macro_is_e748() {
    let h = run("abc\n", "@@x");
    assert_eq!(h.emsg(), "E748");
    assert_eq!(h.text(), "bc\n");
}

#[test]
fn visual_colon_leaves_the_cursor_at_the_selection_start() {
    // nvim v0.12.6: the colon operator moves to the area's start before the line opens; `<Esc>` keeps it.
    assert_eq!(run("abcd\nefgh\n", "jllvkh:<Esc>").cursor_row_col(), (1, 1));
    assert_eq!(run("abcd\nefgh\n", "llVj:<Esc>").cursor_row_col(), (1, 0));
    assert_eq!(run("abcd\nefgh\n", "jllVk:<Esc>").cursor_row_col(), (1, 2));
    assert_eq!(
        run("abcd\nefgh\n", "jl<C-v>kl:<Esc>").cursor_row_col(),
        (1, 1)
    );
    // `'<,'>` still names the whole selection.
    assert_eq!(run("a\nb\nc\n", "jVj:d<CR>").text(), "a\n");
}

// ---- `:normal` and `:g/pat/normal` take the typed-key path (#689, #852, #853) ---------------------------

#[test]
fn normal_runs_a_nested_ex_line_and_the_outer_macro_resumes_after_it() {
    // nvim v0.12.6: `@b` with b = `:normal x^Mx` deletes two chars — the `x` after the `:normal` still
    // runs, so the replay queue survives the nested run.
    assert_eq!(
        run("abcd\nwxyz\n", "qb:normal x<CR>xqj0@b").text(),
        "cd\nyz\n"
    );
    // A `:` line inside `:normal` runs (`:exe "normal :s/a/X/\r"` in nvim); it used to be dropped.
    assert_eq!(run("a\nb\n", ":normal :s/a/X/\r<CR>").text(), "X\nb\n");
}

#[test]
fn normal_takes_its_payload_literally() {
    // nvim v0.12.6 (#815): `:normal` reads no `<>` notation, so `<Esc>` is five typed keys; a real
    // Escape goes in with `c_CTRL-V`.
    assert_eq!(run("x\n", ":normal iA<lt>Esc>x<CR>").text(), "A<Esc>xx\n");
    assert_eq!(run("xy\n", ":normal iA<C-v><Esc>x<CR>").text(), "xy\n");
}

#[test]
fn normal_keeps_the_visual_its_keys_start() {
    // nvim v0.12.6 (#1307): `:normal` ends like `<Esc>` only an unfinished command, so a Visual its keys
    // start at a finished command stays, and the keys typed after act on it.
    let visual = Mode::Visual {
        kind: SelectKind::Charwise,
    };
    assert_eq!(run("abc\ncd\n", ":normal vl<CR>").mode(), visual);
    assert_eq!(run("abc\ncd\n", ":normal vl<CR>d").text(), "c\ncd\n");
    // A failed key ends the keys, not the Visual.
    assert_eq!(run("abc\ncd\n", ":normal vfzx<CR>").mode(), visual);
    // A command left unfinished in Visual gets the `<Esc>`: it cancels a pending `f` (Visual stays) but
    // ends Visual after a bare count, as a typed `<Esc>` does.
    assert_eq!(run("abc\ncd\n", ":normal vlf<CR>").mode(), visual);
    assert_eq!(run("abc\ncd\n", ":normal v3<CR>").mode(), Mode::Normal);
    // A trailing `"x` is a finished command: its register goes unused and Visual stays.
    let mut h = run("abc\ncd\n", ":normal vl\"a<CR>y");
    assert_eq!(h.mode(), Mode::Normal);
    assert_eq!(h.register('"').0, "ab");
    assert_eq!(h.register('a').0, "");
    // An armed `q` takes the `<Esc>` too, so it does not swallow the next typed key.
    let h = run("abc\ncd\n", ":normal vlq<CR>d");
    assert_eq!(h.text(), "c\ncd\n");
    // Over a range the Visual carries into the next line, whose `v` ends it.
    assert_eq!(run("abc\ncd\n", ":1,2normal vl<CR>").mode(), Mode::Normal);
    assert_eq!(run("abc\ncd\nef\n", ":%normal vl<CR>").mode(), visual);
    // Insert still ends.
    assert_eq!(run("abc\n", ":normal ixy<CR>").mode(), Mode::Normal);
}

#[test]
fn normal_that_recurses_stops_with_e192() {
    // `@a` where a = `:normal @a^M` never ends; Vim stops at 'maxmapdepth' with E192, ruse earlier.
    let h = run("abc\n", "qa:normal @a<CR>q@a");
    assert_eq!(h.emsg(), "E192");
    assert_eq!(h.text(), "abc\n");
}

#[test]
fn g_normal_skips_lines_an_earlier_pass_deleted_or_joined() {
    // nvim v0.12.6: the `x2` line is gone when its turn comes, so it is not acted on.
    assert_eq!(
        run("x1\nx2\ny\nz\n", ":g/x/normal jdd<CR>").text(),
        "x1\ny\nz\n"
    );
    assert_eq!(run("x1\nx2\ny\n", ":g/x/normal J<CR>").text(), "x1 x2\ny\n");
}

#[test]
fn a_failed_motion_ends_a_recursive_macro() {
    // `qaq` empties `a`, then `qa0xj@aq` records a macro that calls itself; replaying it stops when `j`
    // fails on the last line, instead of running on to the replay key cap (#1085, nvim v0.12.6). The
    // recording ran line 1, so the replay is `0xj@a` on lines 2 and 3 and `0xj` on line 4: 13 keys, counted
    // exactly rather than bounded in CPU time, which a run to the cap stays under on a fast machine (#2786).
    let h = run("a1\na2\na3\na4\n", "qaqqa0xj@aq@a");
    assert_eq!(h.replayed_keys(), 13);
    assert_eq!(h.text(), "1\n2\n3\n4\n");
    // Keys typed after the failure still run: only the replay is flushed.
    assert_eq!(run("abc\n", "$wx").text(), "ab\n");
}

#[test]
fn registers_are_shared_by_buffers_and_splits() {
    // Vim registers are global (#944, nvim v0.12.6): a yank in one split pastes in the other, a yank in one
    // buffer pastes in a new one, and a macro recorded in one buffer replays in the next.
    assert_eq!(
        run("one\ntwo\n", ":split<CR>yy<C-w>wjp").text(),
        "one\ntwo\none\n"
    );
    assert_eq!(run("one\ntwo\n", "yy:enew<CR>p").text(), "\none\n");
    assert_eq!(run("one\n", "qaA!<Esc>q:enew<CR>@a").text(), "!\n");
}

// ---- Folds per window (RFC-0037 slice 1, #881) --------------------------------------------------------

/// The focused window's folds as `start-end` (1-based) with `c` for closed and `o` for open, in order.
fn folds_shown(h: &Headless) -> Vec<String> {
    h.folds()
        .iter()
        .map(|f| {
            let state = if f.closed { 'c' } else { 'o' };
            format!("{}-{}{state}", f.start + 1, f.end + 1)
        })
        .collect()
}

/// A session over `numbered(10)` after `keys`, its invariants checked (every fold key a live View).
fn folded(keys: &str) -> Headless {
    let mut h = Headless::vim(&numbered(10));
    h.keys(keys);
    h.assert_invariants();
    h
}

/// `sw=2 fdm=indent` over `a/·b/·c/d/·e/·f/g` (folds 2-3 and 5-6), then `5Gzo` and `keys`: the focused
/// window's folds, invariants checked. Expectations are nvim 0.12.7's (`i2081.jsonl`).
fn indent_folded(keys: &str) -> Vec<String> {
    let mut h = Headless::vim("a\n  b\n  c\nd\n  e\n  f\ng\n");
    h.keys(":set sw=2 fdm=indent<CR>5Gzo");
    h.keys(keys);
    h.assert_invariants();
    folds_shown(&h)
}

/// #2081: an indent fold keeps its open/closed state across edits above, inside and below it, and
/// across undo, as nvim's do; before, every edit re-applied 'foldlevel' and closed the opened fold.
#[test]
fn an_opened_indent_fold_stays_open_across_edits() {
    assert_eq!(indent_folded("ggOnew<Esc>"), ["3-4c", "6-7o"]);
    assert_eq!(indent_folded("ggOnew<Esc>u"), ["2-3c", "5-6o"]);
    assert_eq!(indent_folded("ggdd"), ["1-2c", "4-5o"]);
    assert_eq!(indent_folded("Gox<Esc>"), ["2-3c", "5-6o"]);
    // The new deeper line is a one-line fold (#2117), open as in nvim: its first `zc` closes only it.
    assert_eq!(indent_folded("o  x<Esc>"), ["2-3c", "5-7o", "6-6o"]);
}

/// #2081: an opened indent fold split in two by an edit leaves both halves open (nvim's `foldSplit`
/// copies the fold's state into the new one).
#[test]
fn both_halves_of_a_split_indent_fold_keep_its_state() {
    let mut h = Headless::vim("a\n  b\n  c\n  d\n  e\n  f\ng\n");
    h.keys(":set sw=2 fdm=indent<CR>2Gzo4G0d^");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["2-3o", "5-6o"]);
}

/// #2144 (with #2154): an indent that skips a level is a level-1 fold around a level-2 one on the same
/// lines; opened with `zozo`, both stay open across an edit above or inside them. Before, the one fold
/// had level 2, the edit renested it to level 1, and the recompute's level-2 fold found no state to keep.
/// Expectations are nvim 0.12.7's (`i2154.jsonl`).
#[test]
fn an_opened_fold_over_a_skipped_level_stays_open_across_edits() {
    let jump = |keys: &str| {
        let mut h = Headless::vim("x\na\n    b\n    c\n    d\ne\n");
        h.keys(":set sw=2 fdm=indent<CR>");
        h.keys(keys);
        h.assert_invariants();
        h.fold_lines()
    };
    // `foldclosed()`, `foldclosedend()`, `foldlevel()` per line, as nvim reports them.
    let o = |l: i64| [-1, -1, l];
    assert_eq!(
        jump("3GzozoggOnew<Esc>"),
        [o(0), o(0), o(0), o(2), o(2), o(2), o(0)]
    );
    assert_eq!(
        jump("3Gzozoyyp"),
        [o(0), o(0), o(2), o(2), o(2), o(2), o(0)]
    );
    // One `zo` opens only the outer fold: the lines stay closed under the inner one.
    let shut = [4, 6, 2];
    assert_eq!(
        jump("3GzoggOnew<Esc>"),
        [o(0), o(0), o(0), shut, shut, shut, o(0)]
    );
}

/// #2117: a single line deeper than its neighbours is a one-line indent fold: it counts for `zR` and
/// `zm`, and the first `zc` on it closes it (nothing shows), the second its parent. Before, it was no fold,
/// so `zRzm` and one `zc` closed the parent. Expectations are nvim 0.12.7's (`i2117.jsonl`).
#[test]
fn a_one_line_indent_fold_counts_but_never_shows_closed() {
    let run = |keys: &str| {
        let mut h = Headless::vim("a\n  b\n    c\nd\n");
        h.keys(":set sw=2 fdm=indent<CR>");
        h.keys(keys);
        h.assert_invariants();
        h.fold_lines()
    };
    let open = [[-1, -1, 0], [-1, -1, 1], [-1, -1, 2], [-1, -1, 0]];
    assert_eq!(run("zRzm"), open);
    assert_eq!(run("zR3Gzc"), open);
    assert_eq!(
        run("zR3Gzczc"),
        [[-1, -1, 0], [2, 3, 1], [2, 3, 2], [-1, -1, 0]]
    );
}

/// The issue's repro (RFC-0037 P3): a fold made in the split is not the first window's, so `j` there
/// lands on line 2.
#[test]
fn a_fold_made_in_a_split_is_not_the_other_windows() {
    let mut h = Headless::vim("1\n2\n3\n4\n");
    h.keys(":split<CR>zfj<C-w>wjx");
    assert_eq!(h.text(), "1\n\n3\n4\n");
}

/// P5a, Q1a: a split copies every fold with its open or closed state; then each window folds alone (Q1b-e,
/// P13).
#[test]
fn a_split_copies_the_folds_then_each_window_has_its_own() {
    let h = folded(":2,3fold<CR>:6,8fold<CR>6Gzo:split<CR>");
    assert_eq!(folds_shown(&h), ["2-3c", "6-8o"]);
    assert_eq!(
        folds_shown(&folded(":2,3fold<CR>:split<CR>2Gzo<C-w>w")),
        ["2-3c"],
        "zo in one window leaves the other's fold closed"
    );
    assert!(folds_shown(&folded(":2,3fold<CR>:split<CR>zE<C-w>w")) == ["2-3c"]);
    assert_eq!(
        folds_shown(&folded(":split<CR><C-w>w:7,9fold<CR><C-w>w")),
        Vec::<String>::new(),
        "a fold made after the split stays in its window"
    );
}

/// P4a, Q6a: an edit through one window moves the other window's folds, and deleting a fold's lines
/// deletes it there too.
#[test]
fn an_edit_in_one_window_moves_the_other_windows_folds() {
    assert_eq!(
        folds_shown(&folded(":5,7fold<CR>:split<CR>zEggdd<C-w>w")),
        ["4-6c"]
    );
    assert_eq!(
        folds_shown(&folded(":5,7fold<CR>:split<CR>5Gzo3dd<C-w>w")),
        Vec::<String>::new()
    );
}

/// W4: a split and an edit in one command line move both windows' folds. And the copy rule: a split
/// whose source was edited earlier in the same line copies the folds where the edit moved them.
#[test]
fn a_split_and_an_edit_in_one_line_move_both_copies() {
    let h = folded(":5,7fold<CR>:split | 1d<CR>");
    assert_eq!(folds_shown(&h), ["4-6c"]);
    let mut h = h;
    h.keys("<C-w>w");
    assert_eq!(folds_shown(&h), ["4-6c"]);

    let mut h = folded(":5,7fold<CR>:1d | split<CR>");
    assert_eq!(folds_shown(&h), ["4-6c"]);
    h.keys("<C-w>w");
    assert_eq!(folds_shown(&h), ["4-6c"]);
}

/// RFC-0037 Q2 (an intentional divergence from nvim, whose hidden window keeps its folds at their old
/// line numbers): the folds of a View its window left follow the edits made through another window. The
/// split (w2) leaves the buffer for `:enew`, w1 edits, and w2 comes back with `:b#`.
#[test]
fn a_hidden_views_folds_follow_edits_made_while_it_was_away() {
    let away = ":5,7fold<CR>:split<CR>:enew<CR><C-w>w";
    let back = "<C-w>w:b#<CR>";
    // A line inserted above: the fold keeps its text.
    let h = folded(&format!("{away}ggOnew<Esc>{back}"));
    assert_eq!(folds_shown(&h), ["6-8c"]);
    assert_eq!(h.text().lines().nth(5), Some("line5"));
    // Its lines deleted: the fold is gone.
    assert_eq!(
        folds_shown(&folded(&format!("{away}:5,7d<CR>{back}"))),
        Vec::<String>::new()
    );
    // `o` inside the fold (open in w1) grows it.
    assert_eq!(
        folds_shown(&folded(&format!("{away}6Gzoonew<Esc>{back}"))),
        ["5-8c"]
    );
    // Inserted, back, then undone: the fold is on its text again.
    let h = folded(&format!("{away}ggOnew<Esc>{back}u"));
    assert_eq!(folds_shown(&h), ["5-7c"]);
    assert_eq!(h.text(), numbered(10));
}

/// P6a: a window that left the buffer gets its own folds back, not the other window's.
#[test]
fn a_window_that_comes_back_to_a_buffer_gets_its_own_folds() {
    let h = folded(":2,3fold<CR>:split<CR>zE:6,8fold<CR>:enew<CR>:b#<CR>");
    assert_eq!(folds_shown(&h), ["6-8c"]);
    let h = folded(":2,3fold<CR>:6,8fold<CR>6Gzo:enew<CR>:b#<CR>");
    assert_eq!(folds_shown(&h), ["2-3c", "6-8o"]);
}

/// A View new to a buffer that every other View of it shows copies the folds of the first window on it
/// (RFC-0037 slice 1; nvim copies its most recent `wininfo` entry, the same window here).
#[test]
fn a_fresh_view_copies_the_folds_of_a_window_on_its_buffer() {
    // w1 leaves A for B, w2 (a split on B) takes A's hidden View, then w1 comes back to A, which has no
    // View off screen: it gets a fresh one with w2's folds.
    let h = folded(":2,3fold<CR>:enew<CR>:split<CR>:b1<CR><C-w>w:b1<CR>");
    assert_eq!(folds_shown(&h), ["2-3c"]);
}

/// The retire pass: `:close`, `:only` and `:bwipeout` drop the folds of the Views they retire (the walker
/// in `folded` checks every key), and the windows left keep theirs.
#[test]
fn closing_a_window_drops_its_folds_and_keeps_the_others() {
    assert_eq!(
        folds_shown(&folded(":2,3fold<CR>:split<CR>zE:close<CR>")),
        ["2-3c"]
    );
    assert_eq!(
        folds_shown(&folded(":2,3fold<CR>:split<CR>zE<C-w>w:only<CR>")),
        ["2-3c"]
    );
    let h = folded(":split<CR>:enew<CR>:2,3fold<CR>:bwipeout!<CR>");
    assert_eq!(folds_shown(&h), Vec::<String>::new());
}

/// #2077: `:e!` (and `:e` of an unmodified buffer) re-reads the file and drops the manual folds of every
/// window on it, whatever the new text: nvim 0.12.7, probed with the file rewritten to 20, 4 and 30
/// lines. Before, the folds stayed past the end of a shorter file and the invariant walker panicked.
#[test]
fn a_reread_drops_the_folds_of_every_window_on_the_buffer() {
    let dir = TestDir::new("i2077");
    for (name, lines, cmd) in [
        ("same.txt", 20, ":e!<CR>"),
        ("short.txt", 4, ":e!<CR>"),
        ("long.txt", 30, ":e!<CR>"),
        ("plain.txt", 4, ":e<CR>"),
    ] {
        let f = std::path::absolute(dir.join(name)).unwrap();
        std::fs::write(&f, numbered(20)).unwrap();
        let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
        h.keys(":6,8fold<CR>:12,13fold<CR>12Gzo:split<CR>:2,3fold<CR>");
        assert_eq!(folds_shown(&h).len(), 3, "{name}: folds before the re-read");
        std::fs::write(&f, numbered(lines)).unwrap();
        h.keys(cmd);
        h.assert_invariants();
        assert_eq!(folds_shown(&h), Vec::<String>::new(), "{name}: this window");
        h.keys("<C-w>w");
        h.assert_invariants();
        assert_eq!(
            folds_shown(&h),
            Vec::<String>::new(),
            "{name}: the other window"
        );
    }
}

/// A file `name` holding `numbered(lines)` in a fresh directory for test `tag`, and the directory.
fn numbered_file(tag: &str, name: &str, lines: usize) -> (TestDir, std::path::PathBuf) {
    let dir = TestDir::new(tag);
    let f = dir.file(name, numbered(lines));
    (dir, f)
}

/// RFC-0040 slice 1 (#2074), nvim 0.12.7's F1 and F2: a re-read drops the folds of the windows showing
/// the buffer (#2077, #2137) but not of a View whose window is away: it keeps the folds that fit the new
/// text and loses the ones past its end. F1: folds in w1, w2 and an away w3, `:e!` in w2. F2: an away
/// View with folds 2-3 and 6-7, the file rewritten to 3 lines.
#[test]
fn a_reread_keeps_the_folds_of_a_hidden_view_that_fit() {
    let (dir, f) = numbered_file("i2074-f1", "f1.txt", 20);
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":6,8fold<CR>:split<CR>:split<CR>:enew<CR><C-w>w:e!<CR>");
    h.assert_invariants();
    assert_eq!(
        folds_shown(&h),
        Vec::<String>::new(),
        "F1: the window re-read"
    );
    h.keys("<C-w>w");
    assert_eq!(
        folds_shown(&h),
        Vec::<String>::new(),
        "F1: another window on it"
    );
    h.keys("<C-w>w:b1<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["6-8c"], "F1: the window that was away");

    let f = std::path::absolute(dir.join("f2.txt")).unwrap();
    std::fs::write(&f, numbered(20)).unwrap();
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":2,3fold<CR>:6,7fold<CR>:split<CR>:enew<CR><C-w>w");
    std::fs::write(&f, numbered(3)).unwrap();
    h.keys(":e!<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), Vec::<String>::new());
    h.keys("<C-w>w:b1<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["2-3c"], "F2: 6-7 is past the new end");
}

/// RFC-0040 R2: a hidden View's kept folds are anchored at the re-read, so they follow later edits. It
/// keeps 2-3 after `:e!` to a 3-line file, the shown window deletes lines 2-3, and the View comes back
/// on a one-line buffer with no fold (unanchored, 2-3 would lie past the end: #2077's walker).
#[test]
fn a_hidden_views_kept_folds_follow_edits_after_a_reread() {
    let (_dir, f) = numbered_file("i2074-r2", "r2.txt", 20);
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":2,3fold<CR>:6,7fold<CR>:split<CR>:enew<CR><C-w>w");
    std::fs::write(&f, numbered(3)).unwrap();
    h.keys(":e!<CR>:2,3d<CR>");
    assert_eq!(h.text(), "line1\n");
    h.keys("<C-w>w:b1<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), Vec::<String>::new());
}

/// RFC-0040 R2 step 1: before a re-read a hidden View's folds follow the edits made through another
/// window, so the kept fold is on the lines it had moved to. A hidden fold on 5-6, `:1,2d` elsewhere,
/// then `:e!` of the unchanged file: the fold is kept at 3-4, not at the stale 5-6.
#[test]
fn a_hidden_view_follows_its_folds_before_a_reread() {
    let (_dir, f) = numbered_file("i2074-follow", "follow.txt", 20);
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":5,6fold<CR>:split<CR>:enew<CR><C-w>w:1,2d<CR>:e!<CR>");
    assert_eq!(h.text(), numbered(20));
    h.keys("<C-w>w:b1<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["3-4c"]);
}

/// RFC-0040 R2 step 1 runs before every `:e`, also one that does not re-read: following and
/// re-anchoring there must lose nothing. Hidden folds 3-4 and 5-6, `:1,2d` elsewhere, `:e other.txt`:
/// shown again, both folds are there, at 1-2 and 3-4.
#[test]
fn an_edit_of_another_file_keeps_a_hidden_views_folds() {
    let (dir, f) = numbered_file("i2074-other", "self.txt", 20);
    let other = std::path::absolute(dir.join("other.txt")).unwrap();
    std::fs::write(&other, "other\n").unwrap();
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":3,4fold<CR>:5,6fold<CR>:split<CR>:enew<CR><C-w>w:1,2d<CR>");
    h.keys(&format!(":e {}<CR>", other.display()));
    assert_eq!(h.text(), "other\n", "{}", h.status());
    h.keys("<C-w>w:b1<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["1-2c", "3-4c"]);
}

/// RFC-0040 slice 2 (#945): the re-read's fold drop runs on the drained `Replaced` event, and the drain
/// runs after each Ex command, so an `:e! +cmd` that makes a fold keeps it (nvim drops the old folds, then
/// runs the command), and a `:bd` leaves no session map naming the buffer (the walker in
/// `assert_invariants`).
#[test]
fn a_plus_cmd_after_a_reread_runs_after_the_fold_drop() {
    let (_dir, f) = numbered_file("i945-plus", "plus.txt", 20);
    let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
    h.keys(":2,3fold<CR>:e! +5,6fold<CR>");
    h.assert_invariants();
    assert_eq!(folds_shown(&h), ["5-6c"], "{}", h.status());
    h.keys(":enew<CR>:b1<CR>:bd<CR>");
    h.assert_invariants();
    assert_eq!(h.workspace().buffers().len(), 1, "{}", h.status());
}

/// RFC-0037 slice 2: an edit in one window moves the other window's fold at once, without focusing it,
/// and that window paints the fold on its new lines.
#[test]
fn an_edit_in_one_window_moves_the_unfocused_windows_fold_in_place() {
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, &numbered(10), 30, 14);
    h.keys(":5,7fold<CR>:split<CR>zEggdd");
    h.assert_invariants();
    let fold = h.window_folds(0);
    assert_eq!(
        fold.iter()
            .map(|f| (f.start + 1, f.end + 1))
            .collect::<Vec<_>>(),
        [(4, 6)]
    );
    let screen = h.screen();
    assert!(
        screen
            .lines()
            .nth(3)
            .is_some_and(|l| l.starts_with("03|▸ 3 lines: line5")),
        "the top window paints its fold on line 4:\n{screen}"
    );
    assert!(
        screen.lines().nth(7) == Some("07|line2"),
        "the focused window has no fold:\n{screen}"
    );
}

// ---- Splits need room (#837) ------------------------------------------------------------------------

/// #837: a split that would leave a window no row or column is refused with E36 and makes no window,
/// as nvim 0.12.7 in a PTY (2 windows at 6 lines, 6 vertical ones at 12 columns). Before, eight `C-w s`
/// at 40x6 made eight windows whose rows were all dividers.
#[test]
fn a_split_with_no_room_is_e36() {
    let bar = |h: &mut Headless| {
        let screen = h.screen();
        let at = screen.find("[win ").expect("the bar names the window");
        screen[at..]
            .split(']')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, "1\n2\n", 40, 6);
    h.keys("<C-w>s");
    assert_eq!(h.status(), "");
    h.keys("<C-w>s");
    assert_eq!(h.status(), "E36: Not enough room");
    h.keys(":split<CR>");
    assert_eq!(h.status(), "E36: Not enough room");
    // `:split {file}` (#2098) takes the same path: E36, no new window and no edit.
    h.keys(":split no-room-for-this.txt<CR>");
    assert_eq!(h.status(), "E36: Not enough room");
    assert_eq!(h.workspace().window_count(), 2);
    assert_eq!(h.text(), "1\n2\n", "the file is not edited");
    h.assert_invariants();
    assert!(bar(&mut h).ends_with("/2"), "two windows");
    // Vertical: 12 columns hold six windows and their five dividers.
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, "1\n", 12, 24);
    h.keys(":vsplit<CR>:vsplit<CR>:vsplit<CR>:vsplit<CR>:vsplit<CR>");
    assert_eq!(h.status(), "window vsplit");
    h.keys("<C-w>v");
    assert_eq!(h.status(), "E36: Not enough room");
    h.assert_invariants();
}

/// The screen's row `r` (`NN|text`) and the caret's row, from [`Headless::screen`].
fn row_and_caret(screen: &str, r: usize) -> (String, usize) {
    let row = screen
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{r:02}|")))
        .unwrap_or_default()
        .to_string();
    let caret = screen
        .lines()
        .find_map(|l| l.strip_prefix("caret "))
        .and_then(|c| c.split(',').next())
        .and_then(|c| c.parse().ok())
        .expect("a caret line");
    (row, caret)
}

/// #2118: a terminal that shrinks under the splits leaves every window one row at least, as nvim keeps
/// 'winminheight' (a PTY resize of four stacked windows to 3 rows: each window stays 1 row and the
/// terminal shows the top of the grid). What does not fit is clipped, the bar stays on its row, and the
/// caret stays in the text area. Before, windows 2 and 3 got no row, and with window 3 focused the caret
/// sat on the bar.
#[test]
fn a_terminal_that_shrinks_under_splits_keeps_a_row_per_window() {
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, "one\ntwo\n", 30, 8);
    h.keys("<C-w>s<C-w>s");
    assert_eq!(h.workspace().window_count(), 3);
    // 5 rows: 3 text rows, the bar and the command line.
    h.resize(30, 5);
    h.keys("9<C-w>w");
    let screen = h.screen();
    let (second, caret) = row_and_caret(&screen, 2);
    assert_eq!(second, "one", "window 2 keeps its row\n{screen}");
    let (bar, _) = row_and_caret(&screen, 3);
    assert!(bar.contains("[win 3/3]"), "the bar keeps its row\n{screen}");
    assert!(
        caret < 3,
        "window 3 is past the text area; the caret stays in it\n{screen}"
    );
    h.keys("1<C-w>w");
    assert_eq!(row_and_caret(&h.screen(), 0).1, 0, "window 1's caret");
    h.keys("2<C-w>wj");
    let screen = h.screen();
    assert_eq!(
        row_and_caret(&screen, 2),
        ("two".to_string(), 2),
        "window 2 scrolls in its one row\n{screen}"
    );
    h.assert_invariants();
    // Side by side: six windows at 12 columns, shrunk to 6. Each stays one column wide.
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, "abc\n", 12, 6);
    h.keys(":vsplit<CR>:vsplit<CR>:vsplit<CR>:vsplit<CR>:vsplit<CR>");
    assert_eq!(h.workspace().window_count(), 6);
    h.resize(6, 6);
    let screen = h.screen();
    assert_eq!(row_and_caret(&screen, 0).0, "a│a│a│", "{screen}");
    h.keys("9<C-w>w");
    h.assert_invariants();
}

/// #2567: the windows keep their sizes across frames. nvim v0.13.0 (`nvim_win_get_width`/`_height`):
/// `:vsplit` at 61 columns is 30|30 and a resize to 41 gives 30|10, the last window taking the change;
/// showing another buffer keeps that (`:enew`); a split or a close re-tiles evenly (`'equalalways'`:
/// `:vsplit` 13,13,13, `:close` 20|20); a `'cmdheight'` that takes rows takes them from the last window
/// (3,3,3 under two `:split` at 13 lines, `:set ch=3` → 3,3,1).
#[test]
fn a_resize_keeps_the_sizes_and_a_split_re_tiles_them() {
    let row = |h: &mut Headless, r: usize| row_and_caret(&h.screen(), r).0;
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, "abc\n", 61, 8);
    h.keys("<C-w>v");
    assert_eq!(row(&mut h, 0), format!("abc{}│abc", " ".repeat(27)));
    h.resize(41, 8);
    assert_eq!(row(&mut h, 0), format!("abc{}│abc", " ".repeat(27)));
    h.keys(":enew<CR>");
    assert_eq!(row(&mut h, 0), format!("abc{}│", " ".repeat(27)), "30|10");
    h.keys(":b1<CR><C-w>v");
    assert_eq!(
        row(&mut h, 0),
        format!("abc{0}│abc{0}│abc", " ".repeat(10)),
        "13,13,13"
    );
    h.keys(":close<CR>");
    assert_eq!(
        row(&mut h, 0),
        format!("abc{}│abc", " ".repeat(17)),
        "20|20"
    );
    let text: String = (1..=9).map(|i| format!("{i}\n")).collect();
    let mut h = Headless::with_size(ruse_tui::headless::Profile::Vim, &text, 24, 13);
    h.keys("<C-w>s<C-w>s");
    let dividers = |h: &mut Headless| -> Vec<usize> {
        let screen = h.screen();
        (0..11)
            .filter(|&r| row_and_caret(&screen, r).0.starts_with('─'))
            .collect()
    };
    assert_eq!(dividers(&mut h), [3, 7], "3,3,3");
    h.keys(":set ch=3<CR>");
    assert_eq!(
        dividers(&mut h),
        [3, 7],
        "3,3,1: the top windows keep theirs"
    );
    assert_eq!(row(&mut h, 8), "1");
    assert_ne!(row(&mut h, 9), "2", "the last window has one row");
    h.assert_invariants();
}

// ---- Shift on a key that is no ASCII letter (#1118) ----------------------------------------------------
// A terminal under modifyOtherKeys reports `S-&` as `CSI 27 ; 2 ; 38 ~`, which ruse reads as `&` with Shift,
// as nvim reads `<S-&>`. nvim gives that Shift to mappings only: every other reader takes the bare key.

fn shifted(c: char) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char(c),
        crossterm::event::KeyModifiers::SHIFT,
    )
}

#[test]
fn a_shifted_ampersand_repeats_the_last_substitute() {
    let mut h = Headless::vim("ab\nab\n");
    h.keys(":s/b/X/<CR>j");
    h.key(shifted('&'));
    assert_eq!(h.text(), "aX\naX\n");
}

#[test]
fn a_shifted_space_moves_right_in_normal_and_visual() {
    let mut h = Headless::vim("abc\n");
    h.key(shifted(' '));
    h.keys("x");
    assert_eq!(h.text(), "ac\n");
    let mut h = Headless::vim("abc\n");
    h.keys("v");
    h.key(shifted(' '));
    h.keys("d");
    assert_eq!(h.text(), "c\n");
}

/// `zB` is no command: nvim beeps (`nv_zet`), which ends a `:normal` (#1111). The `B` comes with Shift, as a
/// terminal types it.
#[test]
fn an_unknown_uppercase_z_command_beeps() {
    assert_eq!(edit("abc\n", ":normal zBix<CR>"), "abc\n");
    let mut h = Headless::vim("abc\n");
    h.keys("z");
    h.key(shifted('B'));
    h.keys("ix<Esc>");
    assert_eq!(h.text(), "xabc\n", "typed keys after a beep still run");
}

/// `z<S-&>` is no command: nvim beeps, which ends the `:normal` (#1111, #1118). A beep shows only where it
/// flushes keys, and ruse's `\<S-&>` and macro record both hand over the bare `&`, so this pins the outcome;
/// the typed `<S-&>` takes the same `z_fold` arm through `input::is_unmodified`.
#[test]
fn z_then_a_shifted_non_letter_beeps_as_the_bare_key() {
    let mut h = Headless::vim("abc\n");
    h.keys(r#":exe "normal z\<S-&>ix"<CR>"#);
    assert_eq!(h.text(), "abc\n", "the beep ends the :normal");
}

/// `d<S-&>` cancels the operator as `d&` does, and the key after it runs as typed (nvim v0.13.0). The
/// session owns the key, so the `"a` typed before the operator still names the register: `p` puts the empty
/// `a`, not the unnamed `a` that `yl` yanked.
#[test]
fn a_shifted_ampersand_cancels_an_armed_operator() {
    let mut h = Headless::vim("abcdef\n");
    h.keys("yl\"ad");
    h.key(shifted('&'));
    h.keys("p<Esc>");
    assert_eq!(h.text(), "abcdef\n");
    let text = numbered(5);
    let mut h = Headless::vim(&text);
    h.keys("d");
    h.key(shifted('&'));
    h.keys("j<Esc>");
    assert_eq!(h.text(), text);
    let mut h = Headless::vim("ab\n");
    h.keys("d");
    h.key(shifted('&'));
    h.keys("x<Esc>");
    assert_eq!(h.text(), "b\n");
}
