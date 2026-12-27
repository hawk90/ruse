//! Characterization of the session-level key intercepts `Session::route_key` offers a key to (#878;
//! `app/session/route.rs`, `keys.rs` and `normal_keys/`): the `C-w` window prefix, the `z` scroll/fold
//! prefix and `zf{motion}`, the `[`/`]` fold-nav prefix, `H`/`M`/`L` (bare and under an operator),
//! the Normal and Insert chords the session resolves itself, and the terminal escape.
//! No other test reaches this routing: the parity corpora call `InputEngine::feed` directly.
//!
//! Each case runs the real binary on an 80x24 PTY, writes the buffer, and checks the file. Expected results
//! match Neovim 0.12.6 (`nvim --headless -u NONE --cmd 'set so=3'`; [`edit_as`] sets `so=3` in ruse) unless a
//! comment says the case pins a known divergence, named by its issue. Those pins are meant to flip when the
//! issue is fixed. One layout difference is not a divergence of the intercepts: ruse's text area is 23 rows
//! (the status line doubles as the command line), Neovim's is 22, so viewport-relative lines differ by one.

#![cfg(unix)]

use crate::support;

use std::path::Path;
use support::{Editor, Scratch};

const ESC: &str = "\u{1b}";
const CTRL_W: &str = "\u{17}";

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

/// Open `text` in ruse, type `keys`, write with `:w`, quit, and return the file's contents.
fn edit(text: &str, keys: &str) -> String {
    edit_as("f.txt", text, keys)
}

/// [`edit`] on a file called `name`, so its extension picks the syntax tree (tree-aware indent).
fn edit_as(name: &str, text: &str, keys: &str) -> String {
    let dir = Scratch::new();
    let file = dir.file(name, text.as_bytes());
    let mut ed = Editor::start(&dir, &[Path::new(name)]);
    ed.keys(":set so=3\r");
    ed.keys(keys);
    // `:qa!`, not `:q!`: with a split left open, `:q!` closes only the focused window (#611, as in nvim).
    ed.keys(&format!("{ESC}:w\r:qa!\r"));
    assert_eq!(ed.exit_status(), 0, "keys {keys:?} left ruse running");
    String::from_utf8(std::fs::read(&file).unwrap()).unwrap()
}

// ---- `C-w` window prefix (observed through per-window cursors on one buffer) ---------------------------

#[test]
fn ctrl_w_s_and_v_split_and_ctrl_w_w_moves_focus() {
    // Without a split, `C-w w` is a no-op and the second `dd` hits line 3.
    assert_eq!(
        edit(&numbered(5), &format!("{CTRL_W}sjdd{CTRL_W}wdd")),
        without(5, &[1, 2])
    );
    assert_eq!(
        edit(&numbered(5), &format!("{CTRL_W}vjdd{CTRL_W}wdd")),
        without(5, &[1, 2])
    );
}

#[test]
fn ctrl_w_c_closes_the_focused_window() {
    assert_eq!(
        edit(&numbered(5), &format!("{CTRL_W}sjdd{CTRL_W}cdd")),
        without(5, &[1, 2])
    );
}

#[test]
fn ctrl_w_prefix_swallows_an_unknown_second_key() {
    // `C-w x` is not a window command here: the `x` is consumed by the prefix, not run as a delete.
    assert_eq!(edit("abc\n", &format!("{CTRL_W}x")), "abc\n");
}

#[test]
fn ctrl_w_in_insert_deletes_a_word_not_a_window_prefix() {
    assert_eq!(edit("one two\n", &format!("A{CTRL_W}{ESC}")), "one \n");
}

/// #851: the `q` of `C-w q` reaches the window command, so on the last window it quits, as in Neovim. A
/// modified buffer refuses it (E37) first, and `:q!` still quits after that.
#[test]
fn ctrl_w_q_quits_on_the_last_window() {
    let dir = Scratch::new();
    dir.file("f.txt", b"a\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.keys(&format!("{CTRL_W}q"));
    assert_eq!(ed.exit_status(), 0);

    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.keys_then_wait_for(&format!("x{CTRL_W}q"), "E37");
    assert!(ed.is_running(), "`C-w q` dropped unsaved changes");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}

// ---- `z` scroll prefix (observed through `H`/`M`/`L`, which read the viewport) ---------------------------

#[test]
fn zt_then_h_lands_on_the_cursor_line() {
    assert_eq!(edit(&numbered(100), "50GztHdd"), without(100, &[50]));
}

#[test]
fn zb_then_h_and_l() {
    // The 22-row window ending at line 53 starts at line 32; `H` keeps the scrolloff margin (nvim: 35).
    assert_eq!(edit(&numbered(100), "50GzbHdd"), without(100, &[35]));
    assert_eq!(edit(&numbered(100), "50GzbLdd"), without(100, &[50]));
}

#[test]
fn zz_then_m_lands_on_the_cursor_line() {
    assert_eq!(edit(&numbered(100), "50GzzMdd"), without(100, &[50]));
}

// ---- `H`/`M`/`L` with a count and under an operator ---------------------------------------------------

#[test]
fn counted_h_counts_from_the_top() {
    assert_eq!(edit(&numbered(100), "50Gzt2Hdd"), without(100, &[50]));
}

#[test]
fn d_l_deletes_through_the_true_bottom_line_ignoring_scrolloff() {
    // Window 47..=68, as nvim's.
    let gone: Vec<usize> = (50..=68).collect();
    assert_eq!(edit(&numbered(100), "50GztdL"), without(100, &gone));
}

#[test]
fn d_h_deletes_through_the_true_top_line_ignoring_scrolloff() {
    // Window 32..=53, as nvim's.
    let gone: Vec<usize> = (32..=50).collect();
    assert_eq!(edit(&numbered(100), "50GzbdH"), without(100, &gone));
}

// ---- `zf{motion}`, Visual `zf`, `zo`/`zc` (the fold's extent is observed through `zo` then `]z`) --------

#[test]
fn zf_with_a_motion_folds_the_lines_it_covers() {
    assert_eq!(edit(&numbered(10), "zfjzo]zdd"), without(10, &[2]));
    assert_eq!(edit(&numbered(10), "zf2jzo]zdd"), without(10, &[3]));
    assert_eq!(edit(&numbered(10), "5Gzfggzo]zdd"), without(10, &[5]));
}

#[test]
fn zf_with_a_count_before_it() {
    assert_eq!(edit(&numbered(10), "3zfjzo]zdd"), without(10, &[4]));
}

#[test]
fn zf_cancelled_by_escape_makes_no_fold() {
    assert_eq!(
        edit(&numbered(10), &format!("zf{ESC}zo]zdd")),
        without(10, &[1])
    );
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

// ---- `[z`/`]z` fold navigation, and the engine's own bracket commands --------------------------------

#[test]
fn bracket_z_moves_to_the_fold_start_and_end() {
    assert_eq!(edit(&numbered(10), "3Gzf3jzo5G[zdd"), without(10, &[3]));
    assert_eq!(edit(&numbered(10), "3Gzf3jzo5G]zdd"), without(10, &[6]));
}

/// #819: over a closed fold `dd` deletes the whole fold, `o` opens below it and `p` puts below it, `j`
/// steps over it (Neovim 0.12.6, same keys).
#[test]
fn edits_on_a_closed_fold_act_on_the_whole_fold() {
    assert_eq!(edit(&numbered(6), "jzf2jdd"), without(6, &[2, 3, 4]));
    assert_eq!(
        edit(&numbered(6), &format!("jzf2joNEW{ESC}")),
        "line1\nline2\nline3\nline4\nNEW\nline5\nline6\n"
    );
    assert_eq!(
        edit(&numbered(6), "jzf2jggyyjp"),
        "line1\nline2\nline3\nline4\nline1\nline5\nline6\n"
    );
    assert_eq!(edit(&numbered(6), "jzf2jggjjdd"), without(6, &[5]));
}

/// #818: tree-aware indent does not count the root node, so top-level lines stay at column 0 (Neovim
/// 0.12.6 with `filetype plugin indent on`, `sw=4 et`: the same bytes).
#[test]
fn tree_aware_indent_leaves_top_level_lines_alone() {
    assert_eq!(
        edit_as(
            "f.rs",
            "fn a() {}\nfn b() {\nlet x = 1;\n}\n\nstruct S;\n",
            "=G"
        ),
        "fn a() {}\nfn b() {\n    let x = 1;\n}\n\nstruct S;\n"
    );
    assert_eq!(
        edit_as("f.rs", "fn a() {}\nfn b() {}\n", &format!("joz{ESC}")),
        "fn a() {}\nfn b() {}\nz\n"
    );
    let py = "import os\ndef f():\n    x = 1\n    y = 2\n\nz = 3\n";
    assert_eq!(edit_as("f.py", py, "=G"), py);
    // Markdown is not indented by node depth: a line under `## Sub` opens at column 0.
    let md = "# Top\n\n## Sub\n\nSome paragraph\nmore\n";
    assert_eq!(edit_as("f.md", md, "=G"), md);
    assert_eq!(
        edit_as("f.md", "# Top\n\n## Sub\n", &format!("Goabc{ESC}")),
        "# Top\n\n## Sub\nabc\n"
    );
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

/// #679: an intercepted letter that is the argument of a pending command reaches it. `dfL` once deleted
/// the whole buffer (`L` ran as `dL`); `fq` armed a macro prefix that ate the `:w` after it.
#[test]
fn pending_arguments_are_not_intercepted() {
    assert_eq!(edit("abLdef\nline2\nline3\n", "dfL"), "def\nline2\nline3\n");
    assert_eq!(edit("abqcq\n", "fqx"), "abcq\n");
    assert_eq!(edit("abc\n", "\"qyy\"qP"), "abc\nabc\n");
}

/// #850: `5zz` goes to line 5 and its count does not leak into the `x` after it.
#[test]
fn counted_zz_drops_its_count() {
    assert_eq!(
        edit("alpha beta\n".repeat(6).as_str(), "5zzx"),
        "alpha beta\n".repeat(4) + "lpha beta\nalpha beta\n"
    );
}

// ---- Normal chords resolved in the session -----------------------------------------------------------

#[test]
fn ampersand_repeats_the_last_substitute_on_the_current_line() {
    assert_eq!(
        edit("ab\nab\n", ":s/b/X/\rj&"),
        "aX\naX\n",
        "`&` repeats `:s` (ruse keeps the flags, like `:&&`)"
    );
}

#[test]
fn ctrl_d_and_ctrl_u_move_half_a_page() {
    assert_eq!(edit(&numbered(30), "\u{4}dd"), without(30, &[12]));
    assert_eq!(edit(&numbered(30), "\u{4}\u{15}dd"), without(30, &[1]));
}

#[test]
fn ctrl_e_scrolls_and_drags_the_cursor_inside_scrolloff() {
    assert_eq!(edit(&numbered(30), "\u{5}dd"), without(30, &[5]));
    assert_eq!(edit(&numbered(30), "3\u{5}dd"), without(30, &[7]));
}

#[test]
fn ctrl_f_and_ctrl_b_page_scroll_under_vim() {
    // nvim 0.12.6 with its default 22-row window and `so=3`: `C-f` puts line 21 on top and the
    // cursor on line 24; `C-b` then brings the cursor back to line 19.
    assert_eq!(edit(&numbered(60), "\u{6}dd"), without(60, &[24]));
    assert_eq!(edit(&numbered(60), "\u{6}\u{2}dd"), without(60, &[19]));
}

#[test]
fn pickers_own_the_keystream_until_escape() {
    // `C-p`, `C-l`: each picker takes the typed `x` into its query and Esc closes it. (`C-b`/`C-f` are the
    // Native profile's pickers; under Vim they page-scroll, above.)
    for open in ["\u{10}", "\u{c}"] {
        assert_eq!(
            edit("abc\n", &format!("{open}x{ESC}")),
            "abc\n",
            "picker {open:?}"
        );
    }
}

#[test]
fn line_picker_jumps_to_the_chosen_line() {
    assert_eq!(edit(&numbered(10), "\u{c}line7\rdd"), without(10, &[7]));
}

// ---- Insert chords resolved in the session -----------------------------------------------------------

#[test]
fn insert_ctrl_y_and_ctrl_e_copy_from_the_adjacent_lines() {
    assert_eq!(
        edit(&numbered(3), "jo\u{19}\u{19}\u{5}"),
        "line1\nline2\nlin\nline3\n"
    );
}

#[test]
fn insert_ctrl_n_completes_a_keyword() {
    assert_eq!(
        edit(&numbered(3), "Goli\u{e}"),
        "line1\nline2\nline3\nline1\n"
    );
}

/// #602: `CTRL-X` reaches the insert engine past the LSP coordinator, so `CTRL-X CTRL-L` completes the
/// nearest whole line above in the binary, as Neovim does.
#[test]
fn insert_ctrl_x_ctrl_l_completes_the_line() {
    assert_eq!(
        edit(&numbered(3), "Goli\u{18}\u{c}"),
        "line1\nline2\nline3\nline3\n"
    );
}

// ---- Terminal escape (`CTRL-\ CTRL-N`); the child is `/bin/sh` since the harness sets no SHELL --------

/// #603: under the legacy key encoding `CTRL-\` arrives as `CTRL-4`; the escape prefix accepts it, so
/// `CTRL-\ CTRL-N` leaves Terminal mode and `:q!` quits, as in Neovim.
#[test]
fn terminal_escape_arms_under_legacy_encoding() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys(":terminal\r");
    ed.keys("\u{1c}\u{e}:q!\r");
    assert_eq!(ed.exit_status(), 0, "`:q!` went to the shell");
}

// ---- `CTRL-\ CTRL-O`: one Normal command from Terminal mode (#1733) -----------------------------------

/// In a `:terminal`, start the shell line `echo ok > out.txt`, typing `CTRL-\ CTRL-O` (legacy encoding:
/// 0x1c 0x0f) and `cmd` in the middle of it. `out.txt` holds `ok` only if no key of `cmd` reached the
/// shell and Terminal mode resumed once `cmd` finished.
fn terminal_after_one_shot(cmd: &str) -> Vec<u8> {
    let dir = Scratch::new();
    let out = dir.path("out.txt");
    let mut ed = Editor::start(&dir, &[]);
    // A live terminal never goes quiet, so each settle runs to the harness's limit: type it all at once.
    ed.keys(&format!(":terminal\recho \u{1c}\u{f}{cmd}ok > out.txt\r"));
    support::wait_for_file(&out, b"ok\n")
}

// nvim 0.12.6 (`nvim --clean`, a `:terminal`): `CTRL-\ CTRL-O` shows mode `ntT`, and once the one command
// ends (a motion, a counted or registered yank, `<Esc>`, a `:` line's `<CR>`, a `v` selection's `<Esc>`, or
// an `i` that is itself the mode change) the mode is `t` again.

#[test]
fn ctrl_backslash_ctrl_o_motion_resumes_terminal() {
    assert_eq!(terminal_after_one_shot("k"), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_counted_operator_resumes_terminal() {
    assert_eq!(terminal_after_one_shot("2yk"), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_registered_yank_resumes_terminal() {
    // `a` is the register name here, not the Terminal-Normal `a` that resumes Terminal.
    assert_eq!(terminal_after_one_shot("\"ayy"), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_escape_resumes_terminal() {
    assert_eq!(terminal_after_one_shot(ESC), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_command_line_resumes_terminal_after_enter() {
    assert_eq!(terminal_after_one_shot(":noh\r"), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_visual_resumes_terminal_after_its_escape() {
    // Terminal waits for the selection to end: `l` is a Visual motion, not shell input.
    assert_eq!(terminal_after_one_shot("vl\u{1b}"), b"ok\n");
}

#[test]
fn ctrl_backslash_ctrl_o_insert_resumes_terminal() {
    assert_eq!(terminal_after_one_shot("i"), b"ok\n");
}

/// The bar row: the one that starts with the mode word.
fn bar_row(rows: &[String], word: &str) -> String {
    rows.iter()
        .find(|r| r.starts_with(word))
        .cloned()
        .unwrap_or_default()
}

/// #1782: nvim v0.12.7 shows `-- (terminal) --` during `t_CTRL-\_CTRL-O` (`ntT`), `-- (terminal) VISUAL --`
/// once its command starts a selection, and `-- TERMINAL --` again after it.
#[test]
fn ctrl_backslash_ctrl_o_shows_the_terminal_one_shot_mode() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys(":terminal\r");
    ed.wait_for_row("TERMINAL  ");
    ed.keys("\u{1c}\u{f}");
    let rows = ed.wait_for_row("(terminal)  ");
    assert!(!bar_row(&rows, "(terminal)  ").is_empty(), "{rows:#?}");
    ed.keys("v");
    ed.wait_for_row("(terminal) VISUAL  ");
    ed.keys(ESC);
    ed.wait_for_row("TERMINAL  ");
}

/// #1782: nvim v0.12.7 shows `-- (insert) --` during `i_CTRL-O` (`niI`), and `-- INSERT --` once the
/// command ran.
#[test]
fn insert_ctrl_o_shows_the_insert_one_shot_mode() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys("ihi\u{f}");
    let rows = ed.wait_for_row("(insert)  ");
    assert!(
        bar_row(&rows, "(insert)  ").contains("[No Name] [+]"),
        "{rows:#?}"
    );
    ed.keys("0");
    ed.wait_for_row("INSERT  ");
    ed.keys(&format!("{ESC}:q!\r"));
    assert_eq!(ed.exit_status(), 0);
}

/// nvim: `CTRL-\ CTRL-N` inside the one-shot (`ntT`) leaves plain Terminal-Normal (`nt`), so `:q!` quits.
#[test]
fn ctrl_backslash_ctrl_n_inside_the_one_shot_stays_in_terminal_normal() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys(":terminal\r\u{1c}\u{f}\u{1c}\u{e}:q!\r");
    assert_eq!(ed.exit_status(), 0, "`:q!` went to the shell");
}

// nvim 0.12.6 (`nvim --clean`, a `:terminal sh`): `CTRL-C` inside the one-shot (`ntT`), bare or after a
// count or an operator, cancels it and leaves plain Terminal-Normal (`nt`, `:echo mode(1)`), so the next
// `k` is an ordinary motion and the `i` after it resumes Terminal (#1831). Were the one-shot still in
// flight, `k` would resume Terminal and `i` would reach the shell (`iok`); were `CTRL-C` read as the `c`
// operator, `ck` would change lines.

#[test]
fn ctrl_c_inside_the_one_shot_cancels_it_into_terminal_normal() {
    assert_eq!(terminal_after_one_shot("\u{3}ki"), b"ok\n");
}

#[test]
fn ctrl_c_after_a_count_inside_the_one_shot_cancels_it() {
    assert_eq!(terminal_after_one_shot("2\u{3}ki"), b"ok\n");
}

#[test]
fn ctrl_c_after_an_operator_inside_the_one_shot_cancels_it() {
    assert_eq!(terminal_after_one_shot("y\u{3}ki"), b"ok\n");
}

#[test]
fn ctrl_c_in_a_selection_inside_the_one_shot_cancels_it() {
    assert_eq!(terminal_after_one_shot("v\u{3}ki"), b"ok\n");
}

#[test]
fn ctrl_c_after_a_register_inside_the_one_shot_cancels_it() {
    assert_eq!(terminal_after_one_shot("\"a\u{3}ki"), b"ok\n");
}

/// #628: `:terminal {cmd}` runs `{cmd}` through `'shell'` `'shellcmdflag'` (`sh -c` here: the harness sets
/// no SHELL) and names the buffer `term://{cwd}//{pid}:{cmd}`, as nvim v0.12.6 does.
#[test]
fn terminal_with_a_command_runs_it_through_the_shell() {
    let dir = Scratch::new();
    let mut ed = Editor::start(&dir, &[]);
    ed.keys_then_wait_for(":terminal echo ruse_$((6*7)); sleep 300\r", "ruse_42");
    ed.keys_then_wait_for("\u{1c}\u{e}:ls\r", "Press ENTER");
    // The `:ls` row wraps where the cwd's length puts it: read it whole.
    let listing = ed.screen_joined();
    let cwd = std::fs::canonicalize(dir.path(""))
        .unwrap()
        .display()
        .to_string();
    let name = listing
        .find("term://")
        .map(|at| &listing[at..])
        .unwrap_or_default();
    assert!(
        name.starts_with(&format!("term://{}/", cwd.trim_end_matches('/'))),
        "the buffer name starts with term://{{cwd}}//: {listing:?}"
    );
    let after_pid = name
        .split_once("//")
        .and_then(|(_, rest)| rest.rsplit_once("//"))
        .map(|(_, tail)| tail)
        .unwrap_or_default();
    let (pid, cmd) = after_pid.split_once(':').unwrap_or_default();
    assert!(
        !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()),
        "{name:?}"
    );
    assert!(cmd.starts_with("echo ruse_$((6*7)); sleep 300"), "{name:?}");
    // Ended by a signal: after the `:ls` prompt the keys stop reaching the command line (a separate
    // divergence), so `:qa!` cannot be typed here.
    ed.signal(libc::SIGTERM);
    assert_eq!(ed.exit_status(), -libc::SIGTERM);
}
