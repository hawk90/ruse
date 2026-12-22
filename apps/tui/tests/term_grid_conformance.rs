//! VT conformance fixtures for the terminal grid (#913). Each fixture feeds one byte stream to a fresh
//! [`Grid`] and states the screen text and cursor that xterm documents for it (ctlseqs.ms, "XTerm Control
//! Sequences"; VT100/VT220 manuals for the DEC behaviour xterm follows). Style fixtures check the SGR pen.
//! A property then proves chunk-split equivalence: feeding a stream whole or split at arbitrary positions,
//! inside escape sequences and inside UTF-8 sequences, yields the same grid (a PTY read can end anywhere).
//!
//! Screen rows are rendered one char per column: a blank cell is a space, the right half of a wide glyph is
//! omitted (the wide glyph covers it), and a cell keeps its combining marks.

#![cfg(unix)]

use crossterm::style::Color;
use proptest::prelude::*;
use ruse_tui::screen::CellStyle;
use ruse_tui::term_grid::{ChunkParser, Grid};

fn feed(rows: u16, cols: u16, bytes: &[u8]) -> Grid {
    let mut g = Grid::new(rows, cols);
    ChunkParser::new().advance(&mut g, bytes);
    g
}

fn screen(g: &Grid) -> Vec<String> {
    let (rows, cols) = g.size();
    (0..rows)
        .map(|r| {
            (0..cols)
                .filter_map(|c| {
                    g.cell(r, c)
                        .map(|(t, _)| if t.is_empty() { " " } else { t })
                })
                .collect()
        })
        .collect()
}

fn check(rows: u16, cols: u16, input: &[u8], want: &[&str], cursor: (u16, u16)) {
    let g = feed(rows, cols, input);
    let got = screen(&g);
    assert_eq!(got, want, "screen for {:?}", String::from_utf8_lossy(input));
    assert_eq!(
        g.cursor(),
        cursor,
        "cursor (row, col) for {:?}",
        String::from_utf8_lossy(input)
    );
}

/// `name: (rows, cols, input) => [screen rows] @ (cursor row, cursor col);` — one `#[test]` per row, plus
/// the [`FIXTURES`] table the chunk-split property replays. A fixture may carry attributes (`#[ignore]`).
macro_rules! fixtures {
    ($( $(#[$attr:meta])* $name:ident: ($rows:expr, $cols:expr, $input:expr) => [$($line:expr),* $(,)?] @ $cursor:expr; )*) => {
        $(
            #[test]
            $(#[$attr])*
            fn $name() {
                check($rows, $cols, $input, &[$($line),*], $cursor);
            }
        )*
        /// Every fixture's `(name, rows, cols, input)`.
        const FIXTURES: &[(&str, u16, u16, &[u8])] = &[$((stringify!($name), $rows, $cols, $input)),*];
    };
}

fixtures! {
    // --- printing, wrap, C0 controls ---
    plain_text_wraps_at_the_right_margin: (2, 4, b"abcde") => ["abcd", "e   "] @ (1, 1);
    // xterm/VT100 pending wrap: the cursor stays on the last column until the NEXT printable.
    writing_exactly_cols_chars_leaves_a_pending_wrap: (2, 4, b"abcd") => ["abcd", "    "] @ (0, 3);
    carriage_return_cancels_the_pending_wrap: (2, 4, b"abcd\rx") => ["xbcd", "    "] @ (0, 1);
    cub_cancels_the_pending_wrap: (2, 4, b"abcd\x1b[Dx") => ["abxd", "    "] @ (0, 3);
    cha_cancels_the_pending_wrap: (2, 4, b"abcd\x1b[2Gx") => ["axcd", "    "] @ (0, 2);
    cup_cancels_the_pending_wrap: (2, 4, b"abcd\x1b[1;1Hx") => ["xbcd", "    "] @ (0, 1);
    backspace_cancels_the_pending_wrap: (2, 4, b"abcd\x08x") => ["abxd", "    "] @ (0, 3);
    wrap_at_the_bottom_scrolls: (2, 3, b"abcdefg") => ["def", "g  "] @ (1, 1);
    // LF is a pure index (no LNM): the column is kept.
    line_feed_keeps_the_column: (3, 4, b"ab\ncd") => ["ab  ", "  cd", "    "] @ (1, 3);
    vertical_tab_and_form_feed_are_line_feeds: (3, 3, b"a\x0bb\x0cc") => ["a  ", " b ", "  c"] @ (2, 2);
    line_feed_at_the_bottom_scrolls: (2, 2, b"a\r\nb\r\nc") => ["b ", "c "] @ (1, 1);
    backspace_moves_left_one: (1, 4, b"ab\x08c") => ["ac  "] @ (0, 2);
    backspace_stops_at_column_zero: (1, 4, b"\x08\x08a") => ["a   "] @ (0, 1);
    tab_stops_every_eight_columns: (1, 12, b"a\tb") => ["a       b   "] @ (0, 9);
    tab_stops_at_the_right_margin: (1, 10, b"\t\tx") => ["         x"] @ (0, 9);
    // Settable tab stops (#1751), checked against libvterm (nvim 0.12 `:terminal`).
    hts_sets_a_tab_stop: (1, 12, b"\x1b[4G\x1bH\r\tx") => ["   x        "] @ (0, 4);
    hts_after_an_intermediate_is_a_charset_designator: (1, 12, b"\x1b[4G\x1b(H\r\tx") => ["        x   "] @ (0, 9);
    tbc_clears_the_stop_at_the_cursor: (1, 20, b"\x1b[9G\x1b[g\r\tx") => ["                x   "] @ (0, 17);
    tbc_3_clears_every_stop: (1, 12, b"\x1b[3g\tx") => ["           x"] @ (0, 11);
    tbc_with_another_parameter_is_ignored: (1, 20, b"\x1b[9G\x1b[2g\r\tx") => ["        x           "] @ (0, 9);
    ris_restores_the_default_tab_stops: (1, 12, b"\x1b[3g\x1bc\tx") => ["        x   "] @ (0, 9);
    cht_moves_forward_n_stops: (1, 20, b"\x1b[3G\x1bH\x1b[1G\x1b[2Ix") => ["        x           "] @ (0, 9);
    cht_past_the_last_stop_stops_at_the_margin: (1, 10, b"\x1b[9Ix") => ["         x"] @ (0, 9);
    cbt_moves_back_n_stops: (1, 20, b"\x1b[19G\x1b[2Zx") => ["        x           "] @ (0, 9);
    cbt_without_a_stop_goes_to_column_zero: (1, 10, b"ab\x1b[3g\x1b[Zx") => ["xb        "] @ (0, 1);
    cbt_cancels_the_pending_wrap: (2, 10, b"abcdefghij\x1b[Zx") => ["abcdefghxj", "          "] @ (0, 9);
    // HT keeps a pending wrap, so the next printable wraps (libvterm).
    tab_at_the_pending_wrap_keeps_it: (2, 10, b"abcdefghij\tx") => ["abcdefghij", "x         "] @ (1, 1);
    bel_and_other_c0_are_ignored: (1, 4, b"a\x07\x00\x01b") => ["ab  "] @ (0, 2);

    // --- cursor addressing ---
    cup_is_one_based: (3, 4, b"\x1b[2;3Hx") => ["    ", "  x ", "    "] @ (1, 3);
    cup_without_params_homes: (2, 3, b"ab\x1b[Hx") => ["xb ", "   "] @ (0, 1);
    cup_clamps_to_the_screen: (2, 3, b"\x1b[99;99Hx") => ["   ", "  x"] @ (1, 2);
    hvp_is_cup: (2, 3, b"\x1b[2;2fx") => ["   ", " x "] @ (1, 2);
    cuu_cud_cuf_cub_move_and_clamp:
        (3, 4, b"\x1b[3;1H\x1b[9Aa\x1b[9Bb\x1b[9Cc\x1b[9Dd") => ["a   ", "    ", "db c"] @ (2, 1);
    // CUU/CUD and the scroll margins (#1801). Under DECOM they stay inside the region (libvterm, nvim 0.12.6
    // `:terminal`). Without it they stop at a margin the cursor starts at or inside of, as VT510 and xterm
    // (`CursorUp`/`CursorDown`) do; libvterm clamps only to the screen there.
    cuu_under_decom_stops_at_the_top_margin: (5, 2, b"\x1b[2;4r\x1b[?6h\x1b[3;1H\x1b[9Ax") => ["  ", "x ", "  ", "  ", "  "] @ (1, 1);
    cud_under_decom_stops_at_the_bottom_margin: (5, 2, b"\x1b[2;4r\x1b[?6h\x1b[2;1H\x1b[9Bx") => ["  ", "  ", "  ", "x ", "  "] @ (3, 1);
    cuu_inside_the_region_stops_at_the_top_margin: (5, 2, b"\x1b[2;4r\x1b[3;1H\x1b[9Ax") => ["  ", "x ", "  ", "  ", "  "] @ (1, 1);
    cud_inside_the_region_stops_at_the_bottom_margin: (5, 2, b"\x1b[2;4r\x1b[3;1H\x1b[9Bx") => ["  ", "  ", "  ", "x ", "  "] @ (3, 1);
    cuu_below_the_region_stops_at_the_top_margin: (5, 2, b"\x1b[2;3r\x1b[5;1H\x1b[9Ax") => ["  ", "x ", "  ", "  ", "  "] @ (1, 1);
    cud_above_the_region_stops_at_the_bottom_margin: (5, 2, b"\x1b[3;4r\x1b[1;1H\x1b[9Bx") => ["  ", "  ", "  ", "x ", "  "] @ (3, 1);
    cuu_above_the_region_stops_at_row_zero: (5, 2, b"\x1b[3;4r\x1b[2;1H\x1b[9Ax") => ["x ", "  ", "  ", "  ", "  "] @ (0, 1);
    cud_below_the_region_stops_at_the_last_row: (5, 2, b"\x1b[2;3r\x1b[4;1H\x1b[9Bx") => ["  ", "  ", "  ", "  ", "x "] @ (4, 1);
    // CNL / CPL are CUD / CUU then column 0 (#1821). Checked against libvterm except the two inside the
    // region without DECOM, which follow xterm as CUU/CUD do (libvterm clamps only to the screen there).
    cnl_moves_down_to_column_zero: (5, 3, b"ab\x1b[2Ex") => ["ab ", "   ", "x  ", "   ", "   "] @ (2, 1);
    cpl_moves_up_to_column_zero: (5, 3, b"\x1b[4;2H\x1b[2Fx") => ["   ", "x  ", "   ", "   ", "   "] @ (1, 1);
    cnl_cpl_default_and_zero_mean_one: (5, 3, b"\x1b[3;2H\x1b[Fa\x1b[0Fb\x1b[0Ec") => ["b  ", "c  ", "   ", "   ", "   "] @ (1, 1);
    cnl_at_the_last_row_stays: (3, 3, b"\x1b[3;2H\x1b[Ex") => ["   ", "   ", "x  "] @ (2, 1);
    cnl_cancels_the_pending_wrap: (3, 3, b"abc\x1b[Ex") => ["abc", "x  ", "   "] @ (1, 1);
    cpl_cancels_the_pending_wrap: (3, 3, b"\x1b[2;1Habc\x1b[Fx") => ["x  ", "abc", "   "] @ (0, 1);
    cnl_under_decom_stops_at_the_bottom_margin: (5, 3, b"\x1b[2;4r\x1b[?6h\x1b[2;2H\x1b[9Ex") => ["   ", "   ", "   ", "x  ", "   "] @ (3, 1);
    cnl_inside_the_region_stops_at_the_bottom_margin: (5, 3, b"\x1b[2;4r\x1b[3;2H\x1b[9Ex") => ["   ", "   ", "   ", "x  ", "   "] @ (3, 1);
    cpl_inside_the_region_stops_at_the_top_margin: (5, 3, b"\x1b[2;4r\x1b[3;2H\x1b[9Fx") => ["   ", "x  ", "   ", "   ", "   "] @ (1, 1);
    cnl_below_the_region_stops_at_the_last_row: (5, 3, b"\x1b[2;3r\x1b[4;2H\x1b[9Ex") => ["   ", "   ", "   ", "   ", "x  "] @ (4, 1);
    cpl_above_the_region_stops_at_row_zero: (5, 3, b"\x1b[3;4r\x1b[2;2H\x1b[9Fx") => ["x  ", "   ", "   ", "   ", "   "] @ (0, 1);
    cuf_zero_means_one: (1, 4, b"\x1b[0Cx") => [" x  "] @ (0, 2);
    vpa_sets_the_row: (3, 3, b"a\x1b[3dx") => ["a  ", "   ", " x "] @ (2, 2);
    decsc_decrc_restore_the_position: (2, 4, b"a\x1b7\x1b[2;4Hb\x1b8c") => ["ac  ", "   b"] @ (0, 2);
    scosc_scorc_restore_the_position: (2, 4, b"a\x1b[s\x1b[2;4Hb\x1b[uc") => ["ac  ", "   b"] @ (0, 2);
    // DECSC/DECRC (#1803). Checked against libvterm (nvim 0.12.6 `:terminal`): DECRC with nothing saved
    // homes, the pending wrap is not restored, and the position under DECOM is restored.
    decrc_without_a_save_homes: (3, 4, b"\x1b[2;3H\x1b8x") => ["x   ", "    ", "    "] @ (0, 1);
    decrc_does_not_restore_a_pending_wrap: (2, 4, b"abcd\x1b7\x1b[2;1H\x1b8x") => ["abcx", "    "] @ (0, 3);
    decrc_restores_the_position_under_decom:
        (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[2;2H\x1b7\x1b[H\x1b8x") => ["    ", "    ", " x  ", "    ", "    "] @ (2, 2);
    // DECOM and the charsets are saved, and reset when nothing was saved, as the VT510 manual and xterm do;
    // libvterm saves neither (and ignores SCOSC/SCORC).
    scorc_without_a_save_homes: (3, 4, b"\x1b[2;3H\x1b[ux") => ["x   ", "    ", "    "] @ (0, 1);
    decrc_without_a_save_resets_decom:
        (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[2;2H\x1b8x\x1b[1;1Hy") => ["y   ", "    ", "    ", "    ", "    "] @ (0, 1);
    decrc_without_a_save_resets_the_charsets: (1, 10, b"\x1b(0\x1b8q") => ["q         "] @ (0, 1);
    decsc_saves_decom_set: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b7\x1b[?6l\x1b8\x1b[1;1Hx") => ["    ", "x   ", "    ", "    ", "    "] @ (1, 1);
    decsc_saves_decom_reset: (5, 4, b"\x1b[2;4r\x1b7\x1b[?6h\x1b8\x1b[1;1Hx") => ["x   ", "    ", "    ", "    ", "    "] @ (0, 1);
    decsc_saves_g0: (1, 10, b"\x1b(0\x1b7\x1b(Bq\x1b8q") => ["─         "] @ (0, 1);
    decsc_saves_g1: (1, 10, b"\x1b)0\x0e\x1b7\x1b)Bq\x1b8q") => ["─         "] @ (0, 1);
    decsc_saves_the_shift: (1, 10, b"\x1b)0\x0e\x1b7\x0fq\x1b8q") => ["─         "] @ (0, 1);
    scosc_saves_the_charsets: (1, 10, b"\x1b(0\x1b[s\x1b(Bq\x1b[uq") => ["─         "] @ (0, 1);

    // --- erase ---
    el0_erases_to_the_end_of_line: (1, 5, b"abcde\x1b[3G\x1b[K") => ["ab   "] @ (0, 2);
    el1_erases_to_the_cursor_inclusive: (1, 5, b"abcde\x1b[3G\x1b[1K") => ["   de"] @ (0, 2);
    el2_erases_the_whole_line: (2, 5, b"abcde\r\nfg\x1b[1A\x1b[2K") => ["     ", "fg   "] @ (0, 2);
    el_at_the_pending_wrap_erases_the_last_column: (1, 4, b"abcd\x1b[K") => ["abc "] @ (0, 3);
    ed0_erases_to_the_end_of_screen: (3, 3, b"abc\r\ndef\r\nghi\x1b[2;2H\x1b[J") => ["abc", "d  ", "   "] @ (1, 1);
    ed1_erases_to_the_cursor_inclusive: (3, 3, b"abc\r\ndef\r\nghi\x1b[2;2H\x1b[1J") => ["   ", "  f", "ghi"] @ (1, 1);
    ed2_erases_the_screen_and_keeps_the_cursor: (2, 3, b"abc\r\nde\x1b[2J") => ["   ", "   "] @ (1, 2);
    // xterm "erase saved lines": CSI 3 J clears the scrollback only (#781); see `ed3_clears_the_scrollback`.
    ed3_keeps_the_screen: (2, 3, b"abc\r\nde\x1b[3J") => ["abc", "de "] @ (1, 2);
    ech_erases_in_place: (1, 5, b"abcde\x1b[2G\x1b[2X") => ["a  de"] @ (0, 1);
    ech_clamps_at_the_right_margin: (1, 4, b"abcd\x1b[2G\x1b[99X") => ["a   "] @ (0, 1);

    // --- insert / delete ---
    ich_shifts_right_and_drops_at_the_margin: (1, 5, b"abcde\x1b[2G\x1b[2@") => ["a  bc"] @ (0, 1);
    ich_clamps_its_count: (1, 4, b"abcd\x1b[2G\x1b[99@") => ["a   "] @ (0, 1);
    dch_shifts_left_and_blanks_the_margin: (1, 5, b"abcde\x1b[2G\x1b[2P") => ["ade  "] @ (0, 1);
    dch_clamps_its_count: (1, 4, b"abcd\x1b[2G\x1b[99P") => ["a   "] @ (0, 1);
    il_pushes_rows_down: (3, 2, b"a\r\nb\r\nc\x1b[2;1H\x1b[L") => ["a ", "  ", "b "] @ (1, 0);
    dl_pulls_rows_up: (3, 2, b"a\r\nb\r\nc\x1b[1;1H\x1b[M") => ["b ", "c ", "  "] @ (0, 0);
    il_outside_the_region_is_a_no_op: (3, 2, b"a\r\nb\r\nc\x1b[1;2r\x1b[3;1H\x1b[L") => ["a ", "b ", "c "] @ (2, 0);

    // --- scroll region, index, reverse index ---
    decstbm_homes_the_cursor: (3, 3, b"\x1b[2;2H\x1b[2;3rx") => ["x  ", "   ", "   "] @ (0, 1);
    lf_at_the_bottom_margin_scrolls_only_the_region:
        (4, 2, b"a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\nx") => ["a ", "c ", "x ", "d "] @ (2, 1);
    ri_moves_up: (2, 2, b"\x1b[2;1H\x1bMx") => ["x ", "  "] @ (0, 1);
    ri_at_the_top_scrolls_down: (3, 2, b"a\r\nb\r\nc\x1b[1;1H\x1bM") => ["  ", "a ", "b "] @ (0, 0);
    ri_at_the_top_margin_scrolls_only_the_region:
        (4, 2, b"a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[2;1H\x1bM") => ["a ", "  ", "b ", "d "] @ (1, 0);
    // IND, NEL, and RI (#1799), checked against libvterm (nvim 0.12.6 `:terminal`): IND is LF, NEL is CR LF,
    // and each cancels a pending wrap, as LF does.
    ind_moves_down_and_keeps_the_column: (3, 4, b"ab\x1bDx") => ["ab  ", "  x ", "    "] @ (1, 3);
    ind_at_the_bottom_scrolls: (2, 2, b"a\r\nb\x1bDx") => ["b ", " x"] @ (1, 1);
    ind_at_the_bottom_margin_scrolls_only_the_region:
        (4, 2, b"a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\x1bDx") => ["a ", "c ", "x ", "d "] @ (2, 1);
    ind_above_the_region_moves_down: (4, 2, b"\x1b[3;4r\x1b[1;1H\x1bDx") => ["  ", "x ", "  ", "  "] @ (1, 1);
    ind_on_the_last_row_below_the_region_stays: (3, 2, b"a\x1b[1;2r\x1b[3;1H\x1bDx") => ["a ", "  ", "x "] @ (2, 1);
    ind_cancels_the_pending_wrap: (3, 4, b"abcd\x1bDx") => ["abcd", "   x", "    "] @ (1, 3);
    nel_moves_to_the_next_line_start: (3, 4, b"ab\x1bEx") => ["ab  ", "x   ", "    "] @ (1, 1);
    nel_at_the_bottom_scrolls: (2, 3, b"a\r\nbc\x1bEx") => ["bc ", "x  "] @ (1, 1);
    nel_cancels_the_pending_wrap: (3, 4, b"abcd\x1bEx") => ["abcd", "x   ", "    "] @ (1, 1);
    lf_cancels_the_pending_wrap: (3, 4, b"abcd\nx") => ["abcd", "   x", "    "] @ (1, 3);
    ri_cancels_the_pending_wrap: (3, 4, b"\x1b[2;1Habcd\x1bMx") => ["   x", "abcd", "    "] @ (0, 3);
    ri_above_the_region_moves_up: (4, 2, b"\x1b[3;4r\x1b[2;1H\x1bMx") => ["x ", "  ", "  ", "  "] @ (0, 1);
    ri_on_row_zero_above_the_region_stays: (3, 2, b"\x1b[2;3r\x1b[1;1H\x1bMx") => ["x ", "  ", "  "] @ (0, 1);
    ri_below_the_region_moves_up: (4, 2, b"a\r\nb\r\nc\r\nd\x1b[1;2r\x1b[4;1H\x1bMx") => ["a ", "b ", "x ", "d "] @ (2, 1);

    // --- SU / SD, IRM, REP (#1844), checked against libvterm (nvim 0.12.6 `:terminal`) ---
    // SU / SD scroll the region whatever the cursor row; the cursor and a pending wrap stay; 0 counts as 1.
    su_scrolls_up: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[S") => ["b  ", "c  ", "d  ", "e  ", "   "] @ (1, 1);
    su_scrolls_up_n: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[2S") => ["c  ", "d  ", "e  ", "   ", "   "] @ (1, 1);
    su_0_is_su_1: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[0S") => ["b  ", "c  ", "d  ", "e  ", "   "] @ (1, 1);
    su_clamps_its_count: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[99S") => ["   ", "   ", "   ", "   ", "   "] @ (1, 1);
    su_below_the_region_scrolls_only_the_region:
        (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;4r\x1b[5;2H\x1b[Sx") => ["a  ", "c  ", "d  ", "   ", "ex "] @ (4, 2);
    su_above_the_region_scrolls_only_the_region:
        (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;4r\x1b[1;1H\x1b[2Sx") => ["x  ", "d  ", "   ", "   ", "e  "] @ (0, 1);
    sd_scrolls_down: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[T") => ["   ", "a  ", "b  ", "c  ", "d  "] @ (1, 1);
    sd_scrolls_down_n: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[2T") => ["   ", "   ", "a  ", "b  ", "c  "] @ (1, 1);
    sd_clamps_its_count: (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;2H\x1b[99T") => ["   ", "   ", "   ", "   ", "   "] @ (1, 1);
    sd_below_the_region_scrolls_only_the_region:
        (5, 3, b"a\r\nb\r\nc\r\nd\r\ne\x1b[2;4r\x1b[5;2H\x1b[Tx") => ["a  ", "   ", "b  ", "c  ", "ex "] @ (4, 2);
    su_keeps_the_cursor: (3, 3, b"\x1b[2;2H\x1b[Sx") => ["   ", " x ", "   "] @ (1, 2);
    su_keeps_the_pending_wrap: (3, 3, b"abc\x1b[Sx") => ["   ", "x  ", "   "] @ (1, 1);
    sd_keeps_the_pending_wrap: (3, 3, b"abc\x1b[Tx") => ["   ", "xbc", "   "] @ (1, 1);
    // xterm reads five parameters as mouse highlight tracking; libvterm (and the grid) scroll by the first.
    sd_with_five_parameters_scrolls_by_the_first: (3, 3, b"a\r\nb\r\nc\x1b[1;1;1;1;1T") => ["   ", "a  ", "b  "] @ (2, 1);
    sd_with_a_private_marker_is_not_sd: (3, 3, b"a\r\nb\r\nc\x1b[>1T") => ["a  ", "b  ", "c  "] @ (2, 1);
    su_with_a_private_marker_is_not_su: (3, 3, b"a\r\nb\r\nc\x1b[?1;1S") => ["a  ", "b  ", "c  "] @ (2, 1);
    su_on_the_alt_screen: (3, 3, b"\x1b[?1049ha\r\nb\r\nc\x1b[S") => ["b  ", "c  ", "   "] @ (2, 1);
    // IRM: each printable first shifts the rest of the line right; cells pushed past the margin are lost.
    irm_inserts: (1, 6, b"abcd\x1b[2G\x1b[4hXY") => ["aXYbcd"] @ (0, 3);
    irm_reset_overwrites_again: (1, 6, b"abcd\x1b[2G\x1b[4hX\x1b[4lY") => ["aXYcd "] @ (0, 3);
    irm_pushes_cells_off_the_margin: (1, 4, b"abcd\x1b[1G\x1b[4hXY") => ["XYab"] @ (0, 2);
    irm_pushes_a_wide_glyph_whole: (1, 6, "ab中d\x1b[1G\x1b[4hX".as_bytes()) => ["Xab中d"] @ (0, 1);
    // libvterm makes room for one column and the wide glyph overwrites `b` (`a中cd`); the grid makes room
    // for the glyph's width, as xterm does.
    irm_inserts_a_wide_glyph_by_its_width: (1, 6, "abcd\x1b[2G\x1b[4h中".as_bytes()) => ["a中bcd"] @ (0, 3);
    irm_wraps_and_inserts_on_the_next_row: (2, 4, b"wxyz\r\n1234\x1b[1;1H\x1b[4habcdef") => ["abcd", "ef12"] @ (1, 2);
    irm_combining_mark_does_not_insert: (1, 6, b"abcd\x1b[2G\x1b[4hX\xcc\x81Y") => ["aX\u{301}Ybcd"] @ (0, 3);
    irm_at_the_margin_overwrites: (1, 4, b"abc\x1b[4G\x1b[4hX") => ["abcX"] @ (0, 3);
    irm_with_decawm_reset: (1, 4, b"\x1b[?7labcd\x1b[4hX") => ["abcX"] @ (0, 3);
    ris_resets_irm: (1, 6, b"\x1b[4h\x1bcabcd\x1b[2GX") => ["aXcd  "] @ (0, 2);
    // libvterm's SM reads only its first parameter, so it leaves IRM off here; xterm (and the grid) set
    // every mode listed.
    sm_sets_every_mode_it_lists: (1, 6, b"abcd\x1b[2G\x1b[20;4hX") => ["aXbcd "] @ (0, 2);
    decset_4_is_not_irm: (1, 6, b"abcd\x1b[2G\x1b[?4hX") => ["aXcd  "] @ (0, 2);
    // REP repeats the last printed glyph (whatever came between), stops at the margin and arms the wrap.
    rep_repeats_the_last_glyph: (1, 8, b"a\x1b[3b") => ["aaaa    "] @ (0, 4);
    rep_0_is_rep_1: (1, 8, b"a\x1b[0b") => ["aa      "] @ (0, 2);
    rep_without_a_count_is_rep_1: (1, 8, b"a\x1b[b") => ["aa      "] @ (0, 2);
    rep_stops_at_the_margin: (2, 4, b"ab\x1b[4b") => ["abbb", "    "] @ (0, 3);
    rep_at_the_margin_arms_the_wrap: (2, 4, b"ab\x1b[4bx") => ["abbb", "x   "] @ (1, 1);
    rep_with_a_pending_wrap_writes_nothing: (2, 4, b"abcd\x1b[2b") => ["abcd", "    "] @ (0, 3);
    rep_with_decawm_reset_stays_on_the_margin: (2, 4, b"\x1b[?7lab\x1b[4bx") => ["abbx", "    "] @ (0, 3);
    rep_after_a_cr: (1, 8, b"ab\r\x1b[2b") => ["bb      "] @ (0, 2);
    rep_after_a_cursor_move: (1, 8, b"ab\x1b[5G\x1b[2b") => ["ab  bb  "] @ (0, 6);
    rep_after_a_line_feed: (2, 8, b"ab\n\x1b[2b") => ["ab      ", "  bb    "] @ (1, 4);
    rep_after_sgr: (1, 8, b"ab\x1b[1m\x1b[2b") => ["abbb    "] @ (0, 4);
    rep_after_a_bel: (1, 8, b"ab\x07\x1b[2b") => ["abbb    "] @ (0, 4);
    rep_after_a_space: (1, 8, b"a \x1b[2b") => ["a       "] @ (0, 4);
    rep_after_rep: (1, 8, b"a\x1b[2b\x1b[2b") => ["aaaaa   "] @ (0, 5);
    rep_keeps_the_combining_marks: (1, 8, b"e\xcc\x81\x1b[2b") => ["e\u{301}e\u{301}e\u{301}     "] @ (0, 3);
    rep_repeats_the_mapped_dec_graphic: (1, 8, b"\x1b(0q\x1b[2b") => ["───     "] @ (0, 3);
    rep_overwrites_under_irm: (1, 8, b"xyz\x1b[1G\x1b[4ha\x1b[2b") => ["aaaz    "] @ (0, 3);
    // A mark after REP joins the glyph REP copied, so here it prints alone past the copies.
    rep_then_a_mark_does_not_join_a_copy: (1, 6, b"ab\x1b[2b\xcc\x81") => ["abbb\u{301} "] @ (0, 5);
    // libvterm counts columns (`中中` at col 4); the grid repeats the glyph `Ps` times, as xterm does.
    rep_repeats_a_wide_glyph_ps_times: (1, 8, "中\x1b[2b".as_bytes()) => ["中中中  "] @ (0, 6);
    // libvterm loops forever here (nvim 0.12.6 hangs); the grid does nothing.
    rep_before_any_glyph_does_nothing: (1, 4, b"\x1b[3bx") => ["x   "] @ (0, 1);
    ris_forgets_the_rep_glyph: (1, 4, b"a\x1bc\x1b[3bx") => ["x   "] @ (0, 1);
    // DECSCNM changes how the screen is painted, not its text.
    decscnm_keeps_the_text: (1, 4, b"ab\x1b[?5hc") => ["abc "] @ (0, 3);

    // --- modes and reset ---
    // DECOM (`?6`, #1780), checked against libvterm (nvim 0.12.6 `:terminal`): addressing is relative to
    // the scroll region and clamped inside it; setting, resetting or a DECSTBM homes the cursor.
    decom_homes_to_the_region_top: (5, 4, b"\x1b[2;4r\x1b[?6hx") => ["    ", "x   ", "    ", "    ", "    "] @ (1, 1);
    decom_cup_is_relative_to_the_region: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[2;2Hx") => ["    ", "    ", " x  ", "    ", "    "] @ (2, 2);
    decom_cup_clamps_to_the_region: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[9;1Hx") => ["    ", "    ", "    ", "x   ", "    "] @ (3, 1);
    decom_vpa_is_relative_to_the_region: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[3dx") => ["    ", "    ", "    ", "x   ", "    "] @ (3, 1);
    decstbm_under_decom_homes_to_the_region_top: (5, 4, b"\x1b[?6h\x1b[2;4rx") => ["    ", "x   ", "    ", "    ", "    "] @ (1, 1);
    decom_reset_homes_to_the_screen: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[3;3H\x1b[?6lx") => ["x   ", "    ", "    ", "    ", "    "] @ (0, 1);
    decset_applies_every_mode_it_lists: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[?25;6lx") => ["x   ", "    ", "    ", "    ", "    "] @ (0, 1);
    ris_resets_decom: (5, 4, b"\x1b[2;4r\x1b[?6h\x1bcx") => ["x   ", "    ", "    ", "    ", "    "] @ (0, 1);
    // DECAWM (`?7`, #1800), checked against libvterm (nvim 0.12.6 `:terminal`): reset, a printable at the
    // right margin overwrites the last column; a wrap armed before the reset and a wide glyph that does not
    // fit still wrap.
    decawm_reset_overwrites_the_last_column: (2, 4, b"\x1b[?7labcdef") => ["abcf", "    "] @ (0, 3);
    decawm_set_wraps_again: (2, 4, b"\x1b[?7labcdef\x1b[?7hgh") => ["abcg", "h   "] @ (1, 1);
    decawm_reset_keeps_a_wrap_already_armed: (2, 4, b"abcd\x1b[?7lx") => ["abcd", "x   "] @ (1, 1);
    decawm_set_at_the_margin_arms_no_wrap: (2, 4, b"\x1b[?7labcd\x1b[?7hx") => ["abcx", "    "] @ (0, 3);
    decawm_reset_still_wraps_a_wide_glyph_that_does_not_fit:
        (2, 4, "\x1b[?7labc中".as_bytes()) => ["abc ", "中  "] @ (1, 2);
    decawm_reset_keeps_the_cursor_on_a_wide_glyph_at_the_margin:
        (2, 4, "\x1b[?7lab中x".as_bytes()) => ["abx ", "    "] @ (0, 3);
    ris_sets_decawm: (2, 4, b"\x1b[?7l\x1bcabcde") => ["abcd", "e   "] @ (1, 1);
    alt_screen_is_blank_then_restores_the_main: (2, 3, b"ab\x1b[?1049hzz\x1b[?1049l") => ["ab ", "   "] @ (0, 2);
    alt_screen_starts_blank: (2, 3, b"ab\x1b[?1049hz") => ["z  ", "   "] @ (0, 1);
    ris_clears_and_homes: (2, 3, b"abc\r\nd\x1bcx") => ["x  ", "   "] @ (0, 1);
    ris_resets_the_scroll_region: (3, 2, b"\x1b[1;2r\x1bc\x1b[3;1Ha\nb") => ["  ", "a ", " b"] @ (2, 1);
    // DECSTR (`CSI ! p`, #1850), checked against libvterm (nvim 0.12.6 `:terminal`): the modes, margins,
    // pen and charsets reset; the screen, the cursor, a pending wrap and the alternate screen stay.
    decstr_keeps_the_screen_and_the_cursor: (3, 4, b"abc\r\nde\x1b[2;2H\x1b[!px") => ["abc ", "dx  ", "    "] @ (1, 2);
    decstr_resets_irm: (1, 6, b"\x1b[4habcd\x1b[2G\x1b[!pX") => ["aXcd  "] @ (0, 2);
    decstr_ignores_a_parameter: (1, 6, b"\x1b[4habcd\x1b[2G\x1b[1!pX") => ["aXcd  "] @ (0, 2);
    decstr_resets_decom: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[!p\x1b[1;1Hx") => ["x   ", "    ", "    ", "    ", "    "] @ (0, 1);
    decstr_under_decom_keeps_the_cursor: (5, 4, b"\x1b[2;4r\x1b[?6h\x1b[2;2H\x1b[!px") => ["    ", "    ", " x  ", "    ", "    "] @ (2, 2);
    decstr_resets_the_scroll_region: (3, 2, b"\x1b[1;2r\x1b[!p\x1b[3;1Ha\nb") => ["  ", "a ", " b"] @ (2, 1);
    decstr_does_not_home: (3, 3, b"\x1b[2;3r\x1b[3;3H\x1b[!px") => ["   ", "   ", "  x"] @ (2, 2);
    decstr_sets_decawm: (2, 4, b"\x1b[?7l\x1b[!pabcde") => ["abcd", "e   "] @ (1, 1);
    decstr_resets_g0: (1, 4, b"\x1b(0\x1b[!pq") => ["q   "] @ (0, 1);
    decstr_resets_the_shift: (1, 4, b"\x1b)0\x0e\x1b[!pq") => ["q   "] @ (0, 1);
    decstr_resets_g1: (1, 4, b"\x1b)0\x1b[!p\x0eq") => ["q   "] @ (0, 1);
    decstr_keeps_the_pending_wrap: (2, 4, b"abcd\x1b[!px") => ["abcd", "x   "] @ (1, 1);
    decstr_keeps_the_alt_screen: (2, 3, b"ab\x1b[?1049h\x1b[Hzz\x1b[!py") => ["zzy", "   "] @ (0, 2);
    decstr_then_leaving_the_alt_screen_restores_the_main: (2, 3, b"ab\x1b[?1049hzz\x1b[!p\x1b[?1049l") => ["ab ", "   "] @ (0, 2);
    decstr_keeps_the_glyph_a_mark_joins: (1, 4, b"ab\x1b[!p\xcc\x81") => ["ab\u{301}  "] @ (0, 2);
    decstr_keeps_the_rep_glyph: (1, 6, b"ab\x1b[!p\x1b[2b") => ["abbb  "] @ (0, 4);
    // The VT510 manual resets the DECSC state to home and keeps the tab stops. libvterm keeps the saved
    // cursor (DECRC lands at (1, 2)) and restores the default tab stops (`x` at column 8).
    decstr_resets_the_saved_cursor: (3, 4, b"\x1b[2;3H\x1b7\x1b[!p\x1b[1;1H\x1b8x") => ["x   ", "    ", "    "] @ (0, 1);
    decstr_keeps_the_tab_stops: (1, 12, b"\x1b[3g\x1b[!p\tx") => ["           x"] @ (0, 11);

    // --- private markers and intermediates (#776) ---
    xtmodkeys_is_not_sgr: (1, 3, b"\x1b[>4;2mx") => ["x  "] @ (0, 1);
    kitty_keyboard_push_is_not_restore_cursor: (1, 4, b"a\x1b[s\x1b[3G\x1b[>1ux") => ["a x "] @ (0, 3);
    decscusr_is_not_save_cursor: (1, 4, b"a\x1b[2 qb") => ["ab  "] @ (0, 2);
    da2_query_does_not_print: (1, 3, b"\x1b[>cx") => ["x  "] @ (0, 1);

    // --- ESC with intermediates (#1792): its own meaning or nothing, never the plain final byte ---
    // DECALN fills the screen with `E` and homes the cursor (VT510, xterm). libvterm (nvim 0.12.6
    // `:terminal`) fills the same screen but keeps the cursor, so these cursors follow the DEC manual.
    decaln_fills_the_screen_with_e: (2, 4, b"ab\x1b#8") => ["EEEE", "EEEE"] @ (0, 0);
    decaln_homes_the_cursor_not_decrc: (3, 4, b"\x1b[3;3H\x1b7\x1b[2;2H\x1b#8x") => ["xEEE", "EEEE", "EEEE"] @ (0, 1);
    decaln_cancels_the_pending_wrap: (2, 4, b"\x1b[2;1Habcd\x1b#8x") => ["xEEE", "EEEE"] @ (0, 1);
    decaln_resets_the_scroll_region: (3, 2, b"\x1b[1;2r\x1b#8\x1b[3;1H\nx") => ["EE", "EE", "x "] @ (2, 1);
    // The other intermediate forms leave the text and the cursor (libvterm, nvim 0.12.6 `:terminal`).
    dec_double_height_top_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b#3x") => ["      ", " x    ", "      "] @ (1, 2);
    dec_double_height_bottom_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b#4x") => ["      ", " x    ", "      "] @ (1, 2);
    dec_single_width_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b#5x") => ["      ", " x    ", "      "] @ (1, 2);
    dec_double_width_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b#6x") => ["      ", " x    ", "      "] @ (1, 2);
    s7c1t_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b Fx") => ["      ", " x    ", "      "] @ (1, 2);
    s8c1t_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b Gx") => ["      ", " x    ", "      "] @ (1, 2);
    select_utf8_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b%Gx") => ["      ", " x    ", "      "] @ (1, 2);
    select_default_charset_is_ignored: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b%@x") => ["      ", " x    ", "      "] @ (1, 2);
    designator_with_final_8_is_not_decrc: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b(8x") => ["      ", " x    ", "      "] @ (1, 2);
    designator_with_final_7_is_not_decsc: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b)7\x1b8x") => ["      ", "      ", "   x  "] @ (2, 4);
    designator_with_final_m_is_not_ri: (3, 6, b"\x1b[3;4H\x1b7\x1b[2;2H\x1b(Mx") => ["      ", " x    ", "      "] @ (1, 2);
    designator_with_final_c_is_not_ris: (3, 6, b"ab\x1b[2;2H\x1b(cx") => ["ab    ", " x    ", "      "] @ (1, 2);

    // --- the DEC special graphics charset (#1802), checked against libvterm (nvim 0.12.6 `:terminal`) ---
    dec_special_graphics_maps_0x60_to_0x7e:
        (2, 40, b"\x1b(0_`abcdefghijklmnopqrstuvwxyz{|}~\x1b(Bq") => ["_◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│⩽⩾π≠£·q       ", "                                        "] @ (0, 33);
    dec_special_graphics_leaves_other_ascii: (1, 10, b"\x1b(0ABC^]0\x1b(B") => ["ABC^]0    "] @ (0, 6);
    dec_special_graphics_leaves_non_ascii: (1, 10, "\x1b(0éq".as_bytes()) => ["é─        "] @ (0, 2);
    so_and_si_select_g1_and_g0: (1, 10, b"\x1b)0a\x0eq\x0fq") => ["a─q       "] @ (0, 3);
    so_with_g1_undesignated_prints_ascii: (1, 10, b"\x0eq\x0fq") => ["qq        "] @ (0, 2);
    so_from_a_special_g0_to_an_ascii_g1: (1, 10, b"\x1b(0q\x0eq\x0fq") => ["─q─       "] @ (0, 3);
    g2_and_g3_designators_are_ignored: (1, 10, b"\x1b*0q\x1b+0q") => ["qq        "] @ (0, 2);
    ris_resets_the_charsets: (1, 10, b"\x1b(0\x1b)0\x0e\x1bcq") => ["q         "] @ (0, 1);
    alt_screen_starts_with_the_main_charsets: (2, 10, b"\x1b(0\x1b[?1049hq") => ["─         ", "          "] @ (0, 1);
    // Each screen keeps its own charsets: leaving the alternate screen restores the main screen's, as
    // xterm's `?1049` does by DECRC. libvterm keeps one set for both screens.
    leaving_the_alt_screen_restores_the_main_charsets:
        (2, 10, b"q\x1b[?1049h\x1b(0q\x1b[?1049lq") => ["qq        ", "          "] @ (0, 2);

    // --- wide glyphs and combining marks (#780, #782) ---
    wide_glyph_takes_two_columns: (1, 4, "中a".as_bytes()) => ["中a "] @ (0, 3);
    wide_glyph_at_the_last_column_wraps_first: (2, 3, "ab中".as_bytes()) => ["ab ", "中 "] @ (1, 2);
    overwriting_the_left_half_blanks_the_right: (1, 3, "中\rx".as_bytes()) => ["x  "] @ (0, 1);
    overwriting_the_right_half_blanks_the_left: (1, 3, "中\x1b[2Gx".as_bytes()) => [" x "] @ (0, 2);
    // An erase or shift that cuts a wide glyph blanks its other half too (xterm `ClearCells`, #1734).
    el_from_the_right_half_erases_the_whole_glyph: (1, 4, "a中b\x1b[1;3H\x1b[K".as_bytes()) => ["a   "] @ (0, 2);
    el1_to_the_left_half_erases_the_whole_glyph: (1, 4, "a中b\x1b[1;2H\x1b[1K".as_bytes()) => ["   b"] @ (0, 1);
    ed_from_the_right_half_erases_the_whole_glyph:
        (2, 4, "a中b\r\nxy\x1b[1;3H\x1b[J".as_bytes()) => ["a   ", "    "] @ (0, 2);
    ed1_to_the_left_half_erases_the_whole_glyph:
        (2, 4, "xy\r\na中b\x1b[2;2H\x1b[1J".as_bytes()) => ["    ", "   b"] @ (1, 1);
    ech_on_the_right_half_erases_the_whole_glyph: (1, 4, "a中b\x1b[1;3H\x1b[X".as_bytes()) => ["a  b"] @ (0, 2);
    ech_ending_on_the_left_half_erases_the_whole_glyph:
        (1, 4, "a中b\x1b[1;1H\x1b[2X".as_bytes()) => ["   b"] @ (0, 0);
    ich_on_the_right_half_blanks_the_glyph: (1, 5, "a中bc\x1b[1;3H\x1b[@".as_bytes()) => ["a   b"] @ (0, 2);
    ich_pushing_half_a_glyph_off_the_edge_blanks_it:
        (1, 4, "ab中\x1b[1;1H\x1b[@".as_bytes()) => [" ab "] @ (0, 0);
    dch_on_the_right_half_blanks_the_glyph: (1, 5, "a中bc\x1b[1;3H\x1b[P".as_bytes()) => ["a bc "] @ (0, 2);
    dch_shifting_a_glyph_to_the_edge_keeps_it: (1, 5, "abc中\x1b[1;1H\x1b[P".as_bytes()) => ["bc中 "] @ (0, 0);
    dch_of_the_left_half_blanks_the_glyph: (1, 5, "a中bc\x1b[1;2H\x1b[P".as_bytes()) => ["a bc "] @ (0, 1);
    combining_mark_joins_the_previous_glyph: (1, 3, "e\u{301}x".as_bytes()) => ["e\u{301}x "] @ (0, 2);
    combining_mark_joins_the_glyph_at_the_pending_wrap: (1, 2, "ab\u{301}".as_bytes()) => ["ab\u{301}"] @ (0, 1);
    combining_mark_joins_a_wide_glyph: (1, 3, "中\u{301}".as_bytes()) => ["中\u{301} "] @ (0, 2);
    // INV-WIDTH (#2503): a glyph is a grapheme cluster as wide as the core's width model says, as nvim v0.13.0's
    // vterm places it (`utf_iscomposing`, `utf_ClusterInfo_len`). Probed 2026-12-22: `cat` of each text then
    // `CSI 5 G` and `Z` in `:terminal`: `🏳  Z`, `🇰🇷  Z`, `🇰  Z`, `❤️  Z`, `❤   Z`, `👨‍👩  Z`, `1️⃣   Z`; in a
    // 4-column terminal, `abc❤️` is `abc` then `❤️`, `ab❤️x` is `ab❤️` then `x`, `abc🇰🇷` is `abc` then `🇰🇷`.
    cluster_white_flag_takes_two_columns: (1, 6, "\u{1f3f3}\x1b[5GZ".as_bytes()) => ["\u{1f3f3}  Z "] @ (0, 5);
    cluster_lone_regional_indicator_takes_two_columns:
        (1, 6, "\u{1f1f0}\x1b[5GZ".as_bytes()) => ["\u{1f1f0}  Z "] @ (0, 5);
    cluster_flag_is_one_glyph_two_columns:
        (1, 6, "\u{1f1f0}\u{1f1f7}\x1b[5GZ".as_bytes()) => ["\u{1f1f0}\u{1f1f7}  Z "] @ (0, 5);
    cluster_vs16_widens_its_glyph:
        (1, 6, "\u{2764}\u{fe0f}\x1b[5GZ".as_bytes()) => ["\u{2764}\u{fe0f}  Z "] @ (0, 5);
    cluster_text_presentation_stays_one_column: (1, 6, "\u{2764}\x1b[5GZ".as_bytes()) => ["\u{2764}   Z "] @ (0, 5);
    cluster_zwj_sequence_is_one_glyph:
        (1, 6, "\u{1f468}\u{200d}\u{1f469}\x1b[5GZ".as_bytes()) => ["\u{1f468}\u{200d}\u{1f469}  Z "] @ (0, 5);
    cluster_keycap_stays_one_column:
        (1, 6, "1\u{fe0f}\u{20e3}\x1b[5GZ".as_bytes()) => ["1\u{fe0f}\u{20e3}   Z "] @ (0, 5);
    cluster_widened_at_the_margin_moves_to_the_next_row:
        (2, 4, "abc\u{2764}\u{fe0f}".as_bytes()) => ["abc ", "\u{2764}\u{fe0f}  "] @ (1, 2);
    cluster_widened_mid_row_pends_the_wrap:
        (2, 4, "ab\u{2764}\u{fe0f}x".as_bytes()) => ["ab\u{2764}\u{fe0f}", "x   "] @ (1, 1);
    cluster_flag_at_the_margin_wraps_whole:
        (2, 4, "abc\u{1f1f0}\u{1f1f7}".as_bytes()) => ["abc ", "\u{1f1f0}\u{1f1f7}  "] @ (1, 2);
    // Once the cursor has left the last glyph, the mark prints as a lone glyph one column wide at the cursor
    // and a mark after it joins it (libvterm, nvim 0.12.6, #1830).
    combining_mark_with_nothing_written_is_a_lone_glyph:
        (1, 4, "\u{301}a".as_bytes()) => ["\u{301}a  "] @ (0, 2);
    combining_mark_after_a_carriage_return_is_a_lone_glyph:
        (1, 3, "abc\r\u{301}".as_bytes()) => ["\u{301}bc"] @ (0, 1);
    combining_mark_after_a_carriage_return_moves_the_cursor:
        (1, 3, "abc\r\u{301}x".as_bytes()) => ["\u{301}xc"] @ (0, 2);
    combining_mark_after_a_lone_mark_joins_it:
        (1, 3, "abc\r\u{301}\u{302}".as_bytes()) => ["\u{301}\u{302}bc"] @ (0, 1);
    combining_mark_moved_off_the_last_glyph_is_a_lone_glyph:
        (1, 3, "abc\x1b[D\u{301}".as_bytes()) => ["a\u{301}c"] @ (0, 2);
    combining_mark_moved_right_of_the_last_glyph_is_a_lone_glyph:
        (1, 5, "a\x1b[C\u{301}x".as_bytes()) => ["a \u{301}x "] @ (0, 4);
    combining_mark_on_a_blank_is_a_lone_glyph: (1, 5, "a\x1b[2C\u{301}".as_bytes()) => ["a  \u{301} "] @ (0, 4);
    combining_mark_just_past_the_last_glyph_again_joins_it:
        (1, 4, "ab\r\x1b[2C\u{301}".as_bytes()) => ["ab\u{301}  "] @ (0, 2);
    combining_mark_after_a_backspace_onto_the_last_glyph_joins_it:
        (1, 4, "ab\x08\u{301}x".as_bytes()) => ["ab\u{301}x "] @ (0, 3);
    combining_mark_moved_back_one_from_past_the_last_glyph_joins_it:
        (1, 4, "abc\x1b[D\u{301}".as_bytes()) => ["abc\u{301} "] @ (0, 3);
    combining_mark_on_the_right_half_of_a_wide_last_glyph_joins_it:
        (1, 5, "a中\x1b[D\u{301}x".as_bytes()) => ["a中\u{301}x "] @ (0, 4);
    combining_mark_back_on_a_wrapped_last_glyph_arms_the_wrap_again:
        (2, 3, "abc\r\x1b[2C\u{301}x".as_bytes()) => ["abc\u{301}", "x  "] @ (1, 1);
    // The cursor still on the cell last written: the mark joins that cell (libvterm, nvim 0.12.6, #1822).
    combining_mark_after_a_last_column_overwrite_joins_it:
        (1, 3, "\x1b[?7labc\u{301}".as_bytes()) => ["abc\u{301}"] @ (0, 2);
    combining_mark_after_a_second_last_column_overwrite_joins_it:
        (1, 3, "\x1b[?7labcd\u{301}".as_bytes()) => ["abd\u{301}"] @ (0, 2);
    combining_mark_after_a_wide_last_column_overwrite_joins_it:
        (1, 4, "\x1b[?7lab中\u{301}".as_bytes()) => ["ab中\u{301}"] @ (0, 2);
    // Moved back onto it, the mark joins it and the cursor goes past it again, as after the print.
    combining_mark_with_the_cursor_moved_back_onto_the_last_glyph_joins_it:
        (1, 4, "ab\x1b[D\u{301}x".as_bytes()) => ["ab\u{301}x "] @ (0, 3);
    combining_mark_moved_back_onto_a_wide_last_glyph_joins_it:
        (1, 5, "a中\x1b[2D\u{301}x".as_bytes()) => ["a中\u{301}x "] @ (0, 4);
    combining_mark_moved_back_onto_the_last_column_arms_the_wrap:
        (2, 3, "abc\x1b[1;3H\u{301}x".as_bytes()) => ["abc\u{301}", "x  "] @ (1, 1);
    combining_mark_after_an_overwrite_keeps_the_cursor_on_the_glyph:
        (2, 3, "\x1b[?7labc\u{301}x".as_bytes()) => ["abx", "   "] @ (0, 2);

    // --- invalid UTF-8 (vte decodes; xterm shows U+FFFD for a malformed sequence) ---
    invalid_byte_prints_a_replacement: (1, 4, b"a\xffb") => ["a\u{fffd}b "] @ (0, 3);
    truncated_sequence_then_ascii_prints_a_replacement: (1, 4, b"a\xe4\xb8b") => ["a\u{fffd}b "] @ (0, 3);
    // xterm in UTF-8 mode does not take 8-bit C1 controls: a lone 0x80..=0x9F byte is malformed UTF-8 and
    // shows U+FFFD (#1750). An encoded U+0080..=U+009F is still a C1 control, which the grid ignores.
    lone_continuation_byte_prints_a_replacement: (1, 4, b"\x80a") => ["\u{fffd}a  "] @ (0, 2);
    lone_8bit_csi_is_not_a_csi: (1, 6, b"\x9b1mab") => ["\u{fffd}1mab "] @ (0, 5);
    lone_c1_after_a_rejected_lead_prints_two_replacements:
        (1, 4, b"\xe0\x85a") => ["\u{fffd}\u{fffd}a "] @ (0, 3);
    encoded_c1_is_a_control_not_a_replacement: (1, 4, "a\u{85}b".as_bytes()) => ["ab  "] @ (0, 2);

    // --- OSC, DCS, and other strings are consumed, never printed ---
    osc_title_terminated_by_bel: (1, 4, b"\x1b]0;title\x07ab") => ["ab  "] @ (0, 2);
    osc_title_terminated_by_st: (1, 4, b"\x1b]2;title\x1b\\ab") => ["ab  "] @ (0, 2);
    osc8_hyperlink_prints_only_the_link_text:
        (1, 6, b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\") => ["link  "] @ (0, 4);
    unknown_osc_is_ignored: (1, 4, b"\x1b]777;notify;a;b\x07ok") => ["ok  "] @ (0, 2);
    osc_with_utf8_payload_is_ignored: (1, 4, "\x1b]0;中文\x07ok".as_bytes()) => ["ok  "] @ (0, 2);
    dcs_is_consumed: (1, 4, b"\x1bP1$r0m\x1b\\ok") => ["ok  "] @ (0, 2);
    can_aborts_a_csi: (1, 4, b"\x1b[2\x18J") => ["J   "] @ (0, 1);
    c0_inside_a_csi_executes: (2, 4, b"ab\x1b[1\rC") => ["ab  ", "    "] @ (0, 1);
}

/// Tab stops on the columns a resize keeps survive it; the columns it adds get the default stops (libvterm:
/// a 10-column screen with every stop cleared, widened to 20, tabs from column 0 to 16) (#1751).
#[test]
fn resize_keeps_tab_stops_and_defaults_new_columns() {
    let mut g = feed(1, 10, b"\x1b[3g\x1b[4G\x1bH");
    g.resize(1, 20);
    ChunkParser::new().advance(&mut g, b"\r\t\tx");
    assert_eq!(screen(&g), ["   ".to_string() + &" ".repeat(13) + "x   "]);
    let mut g = feed(1, 20, b"\x1b[3g\x1b[4G\x1bH");
    g.resize(1, 10);
    ChunkParser::new().advance(&mut g, b"\r\tx");
    assert_eq!(screen(&g), ["   x      "]);
}

/// A resize that cuts a wide glyph at the new right edge blanks its left half with the glyph's pen, as
/// xterm and VTE do; a glyph the new width still holds whole is kept (#1785). The alternate screen and the
/// stashed main screen are cut alike.
#[test]
fn resize_blanks_a_wide_glyph_it_cuts() {
    let mut g = feed(2, 12, "\x1b[1;10H\x1b[44m中\x1b[m\x1b[2;9H文".as_bytes());
    g.resize(2, 10);
    assert_eq!(screen(&g), ["          ", "        文"]);
    assert_eq!(
        g.cell(0, 9).unwrap().1.bg,
        Color::AnsiValue(4),
        "the glyph's pen"
    );
    assert_eq!(lone_wide_half(&g), None);

    let mut g = feed(1, 12, "\x1b[1;10H中\x1b[?1049h\x1b[1;10H文".as_bytes());
    g.resize(1, 10);
    assert_eq!(screen(&g), ["          "]);
    ChunkParser::new().advance(&mut g, b"\x1b[?1049l");
    assert_eq!(screen(&g), ["          "]);

    // A 1-column screen holds a wide glyph alone; widened, the glyph has no right half and is blanked.
    let mut g = feed(1, 1, "中".as_bytes());
    assert_eq!(screen(&g), ["中"]);
    g.resize(1, 3);
    assert_eq!(screen(&g), ["   "]);
}

/// The scrollback, oldest first, rendered like [`screen`].
fn scrollback(g: &Grid) -> Vec<String> {
    g.scrollback()
        .map(|row| {
            (0..row.width())
                .filter_map(|c| row.cell(c).map(|(t, _)| if t.is_empty() { " " } else { t }))
                .collect()
        })
        .collect()
}

/// Rows that scroll off the top go to the scrollback in order, keep their style, and `CSI 3 J` clears it
/// while the screen stays (#781, #1751).
#[test]
fn ed3_clears_the_scrollback() {
    let g = feed(2, 3, "a\x1b[31m中\x1b[m\r\nbbb\r\nccc\r\nd".as_bytes());
    assert_eq!(scrollback(&g), ["a中", "bbb"]);
    assert_eq!(g.scrollback_len(), 2);
    let first = g.scrollback_row(0).expect("oldest row");
    assert_eq!(first.cell(1).unwrap().1.fg, Color::AnsiValue(1));
    assert!(first.cell(2).is_none(), "the right half of the wide glyph");
    assert!(g.scrollback_row(2).is_none());
    assert_eq!(
        g.scrollback().next_back().map(|r| r.cell(0).unwrap().0),
        Some("b")
    );
    let mut g = g;
    ChunkParser::new().advance(&mut g, b"\x1b[3J");
    assert!(scrollback(&g).is_empty());
    assert_eq!(screen(&g), ["ccc", "d  "]);
}

/// SU on the whole main screen sends the rows it scrolls off to the scrollback, as a LF at the bottom does
/// (libvterm, xterm); SD brings nothing back (#1844).
#[test]
fn su_feeds_the_scrollback() {
    let mut g = feed(3, 2, b"a\r\nb\r\nc\x1b[2S");
    assert_eq!(scrollback(&g), ["a ", "b "]);
    ChunkParser::new().advance(&mut g, b"\x1b[2T");
    assert_eq!(scrollback(&g), ["a ", "b "]);
    assert_eq!(screen(&g), ["  ", "  ", "c "]);
}

/// A scroll region that starts at row 0 feeds the scrollback on the main screen, a status line below it
/// staying put, as libvterm does (#1851; nvim 0.12.6 `:terminal`, whose buffer then holds the rows above the
/// screen). LF, IND and SU all count; a region lower down and the alternate screen keep none.
#[test]
fn a_region_at_the_top_feeds_the_scrollback() {
    const STATUS: &[u8] = b"\x1b[4;1Hstat\x1b[1;3r\x1b[1;1H";
    let lf = feed(
        4,
        6,
        &[STATUS, b"r1\r\nr2\r\nr3\r\nr4\r\nr5\r\nr6"].concat(),
    );
    assert_eq!(scrollback(&lf), ["r1    ", "r2    ", "r3    "]);
    assert_eq!(screen(&lf), ["r4    ", "r5    ", "r6    ", "stat  "]);
    let su = feed(4, 6, &[STATUS, b"r1\r\nr2\r\nr3\x1b[2S"].concat());
    assert_eq!(scrollback(&su), ["r1    ", "r2    "]);
    assert_eq!(screen(&su), ["r3    ", "      ", "      ", "stat  "]);
    let ind = feed(4, 6, &[STATUS, b"r1\r\nr2\r\nr3\x1bDx"].concat());
    assert_eq!(scrollback(&ind), ["r1    "]);
    assert_eq!(screen(&ind), ["r2    ", "r3    ", "  x   ", "stat  "]);
    let decom = feed(
        4,
        6,
        &[STATUS, b"\x1b[?6h\x1b[1;1Hr1\r\nr2\r\nr3\r\nr4"].concat(),
    );
    assert_eq!(scrollback(&decom), ["r1    "]);
    let mid = feed(
        4,
        6,
        b"\x1b[1;1Htop\x1b[2;4r\x1b[2;1Hr1\r\nr2\r\nr3\r\nr4\r\nr5",
    );
    assert!(scrollback(&mid).is_empty());
    assert_eq!(screen(&mid), ["top   ", "r3    ", "r4    ", "r5    "]);
    let alt = feed(
        4,
        6,
        &[b"\x1b[?1049h", STATUS, b"r1\r\nr2\r\nr3\r\nr4\r\nr5"].concat(),
    );
    assert!(scrollback(&alt).is_empty());
}

/// A combining mark that does not widen its glyph joins it in the glyph's own pen, not the pen set since: `e`
/// stays red after `CSI 32 m` and U+0301, and the next char takes the new pen. This is ruse's behaviour, as
/// xterm keeps the base cell's attributes; nvim v0.13.0's vterm repaints the joined glyph in the current pen
/// (probed 2026-12-22: `nvim__inspect_cell` gives `é` the attribute of a plain green `e`), a deviation. A glyph
/// that widens is written anew in the current pen, as nvim does.
#[test]
fn combining_mark_keeps_the_base_glyphs_pen() {
    let g = feed(1, 4, "\x1b[31me\x1b[32m\u{301}x".as_bytes());
    let (text, style) = g.cell(0, 0).unwrap();
    assert_eq!((text, style.fg), ("e\u{301}", Color::AnsiValue(1)));
    assert_eq!(g.cell(0, 1).unwrap().1.fg, Color::AnsiValue(2));
}

/// REP copies take the current pen, not the pen the glyph was printed with (libvterm `putglyph`).
#[test]
fn rep_copies_take_the_current_pen() {
    let g = feed(1, 3, b"a\x1b[31m\x1b[b");
    assert_eq!(g.cell(0, 0).unwrap().1.fg, Color::Reset);
    assert_eq!(g.cell(0, 1).unwrap().1.fg, Color::AnsiValue(1));
}

/// DECSTR resets the pen and the key modes, and keeps DECSCNM (#1850).
#[test]
fn decstr_resets_the_pen_and_the_key_modes() {
    let g = feed(1, 2, b"\x1b[1;2;31;44m\x1b[?1h\x1b=\x1b[!px");
    assert_eq!(*g.cell(0, 0).unwrap().1, CellStyle::default());
    assert_eq!(g.key_modes(), ruse_tui::term_grid::KeyModes::default());
    assert!(feed(1, 2, b"\x1b[?5h\x1b[!p").reverse_screen());
}

/// DECSCNM is a flag the painter reads; RIS clears it (#1844).
#[test]
fn decscnm_sets_the_reverse_screen_flag() {
    assert!(feed(1, 2, b"\x1b[?5h").reverse_screen());
    assert!(!feed(1, 2, b"\x1b[?5h\x1b[?5l").reverse_screen());
    assert!(!feed(1, 2, b"\x1b[?5h\x1bc").reverse_screen());
}

/// The alternate screen keeps no scrollback.
#[test]
fn alt_screen_scrolls_keep_no_scrollback() {
    let g = feed(2, 2, b"\x1b[?1049ha\r\nb\r\nc\r\nd");
    assert_eq!(g.scrollback_len(), 0);
}

// --- chunk-split regressions (#1765), found by `chunk_split_is_equivalent_to_one_feed` ---
//
// vte 0.15 completes a UTF-8 sequence cut across `advance` calls from a lookahead, and skips the bytes
// after the char that the lookahead held. `ChunkParser` keeps the cut sequence back instead.

fn assert_split_matches_one_feed(rows: u16, cols: u16, bytes: &[u8], cuts: &[usize]) {
    assert_eq!(
        snapshot(feed_split(rows, cols, bytes, cuts)),
        snapshot(feed(rows, cols, bytes)),
        "{:?} cut at {cuts:?}",
        String::from_utf8_lossy(bytes)
    );
}

/// `é` cut between its two bytes lost the LF after it, so `中` overwrote the row that holds `é`.
#[test]
fn split_utf8_keeps_the_linefeed_after_it() {
    let bytes = "xyz\x1bM\x1b[H\x1b[?38:5:200H\n\x1b]0;t\x07xyz\u{e9}\n\u{4e2d}\x1b[?H".as_bytes();
    let cut = bytes.iter().position(|&b| b == 0xc3).expect("é") + 1;
    assert_split_matches_one_feed(1, 3, bytes, &[cut]);
}

/// NBSP cut between its two bytes lost the CR after it, so the U+FFFD for the lone 0xA0 landed one cell right.
#[test]
fn split_utf8_keeps_the_carriage_return_after_it() {
    let bytes = b"\x1b[?38:5:200;H\xc2\xa0\r\xa0\x00\x00a";
    assert_eq!(screen(&feed(1, 2, bytes)), ["\u{fffd}a"]);
    assert_split_matches_one_feed(1, 2, bytes, &[14]);
}

/// `é` cut between its two bytes lost the space after it (then a lone 0x80 follows).
#[test]
fn split_utf8_then_lone_c1_matches_one_feed() {
    assert_split_matches_one_feed(1, 2, b"\xc3\xa9 \x80", &[1]);
}

/// A U+0085 (NEL) cut between its two bytes was printed; one feed executes it as a C1 control.
#[test]
fn split_utf8_c1_control_is_executed_as_in_one_feed() {
    assert_split_matches_one_feed(1, 4, b"a\xc2\x85b", &[2]);
}

// --- SGR pen fixtures ---

fn pen(input: &[u8]) -> CellStyle {
    let g = feed(1, 2, input);
    *g.cell(0, 0).expect("cell (0,0)").1
}

#[test]
fn sgr_basic_attributes_set_and_reset() {
    let s = pen(b"\x1b[1;3;4;7mx");
    assert!(s.bold && s.italic && s.underline && s.reverse);
    let s = pen(b"\x1b[1;3;4;7m\x1b[22;23;24;27mx");
    assert!(!s.bold && !s.italic && !s.underline && !s.reverse);
    assert_eq!(
        pen(b"\x1b[1;31m\x1b[mx"),
        CellStyle::default(),
        "CSI m is SGR 0"
    );
}

/// SGR 2 / 5 / 8 (#1844), as libvterm keeps them (nvim 0.12.6 draws them as dim, blink and conceal):
/// 22 ends both bold and dim, 25 blink, 28 conceal, 0 all of them.
#[test]
fn sgr_dim_blink_and_conceal_set_and_reset() {
    let s = pen(b"\x1b[2;5;8mx");
    assert!(s.dim && s.blink && s.conceal && !s.bold);
    let s = pen(b"\x1b[1;2;5;8m\x1b[22;25;28mx");
    assert!(!s.bold && !s.dim && !s.blink && !s.conceal);
    let s = pen(b"\x1b[1;2m\x1b[22mx");
    assert!(!s.bold && !s.dim, "22 is normal intensity");
    assert_eq!(pen(b"\x1b[2;5;8m\x1b[0mx"), CellStyle::default());
}

#[test]
fn sgr_16_colors() {
    let s = pen(b"\x1b[31;42mx");
    assert_eq!((s.fg, s.bg), (Color::AnsiValue(1), Color::AnsiValue(2)));
    let s = pen(b"\x1b[91;102mx");
    assert_eq!((s.fg, s.bg), (Color::AnsiValue(9), Color::AnsiValue(10)));
    let s = pen(b"\x1b[31;42m\x1b[39;49mx");
    assert_eq!((s.fg, s.bg), (Color::Reset, Color::Reset));
}

#[test]
fn sgr_extended_colors_semicolon_form() {
    assert_eq!(pen(b"\x1b[38;5;196mx").fg, Color::AnsiValue(196));
    let s = pen(b"\x1b[48;2;1;2;3;1mx");
    assert_eq!(s.bg, Color::Rgb { r: 1, g: 2, b: 3 });
    assert!(s.bold, "the parameter after the RGB triple is its own SGR");
}

/// SGR 58 (underline colour) in the `;` form spends its colour parameters as 38/48 do (VTE, kitty), so
/// they set no attribute; the cell model has no underline colour, so the pen is unchanged (#1742).
#[test]
fn sgr_58_semicolon_form_spends_its_parameters() {
    for seq in [
        &b"\x1b[58;5;1mx"[..],
        b"\x1b[58;2;3;4;5mx",
        b"\x1b[58;5mx",
        b"\x1b[58;2;3mx",
    ] {
        assert_eq!(
            pen(seq),
            CellStyle::default(),
            "{:?}",
            String::from_utf8_lossy(seq)
        );
    }
    let s = pen(b"\x1b[58;2;3;4;5;1mx");
    assert!(s.bold, "the parameter after the RGB triple is its own SGR");
    assert!(!s.italic && !s.underline);
}

/// ITU T.416 colon subparameters stay in their group (#779).
#[test]
fn sgr_extended_colors_colon_form() {
    assert_eq!(
        pen(b"\x1b[38:2::10:20:30mx").fg,
        Color::Rgb {
            r: 10,
            g: 20,
            b: 30
        }
    );
    assert_eq!(
        pen(b"\x1b[38:2:10:20:30mx").fg,
        Color::Rgb {
            r: 10,
            g: 20,
            b: 30
        }
    );
    assert_eq!(pen(b"\x1b[48:5:9mx").bg, Color::AnsiValue(9));
    let s = pen(b"\x1b[38:5:1mx");
    assert!(!s.bold, "subparameter 1 is not SGR bold");
    let s = pen(b"\x1b[4m\x1b[4:0mx");
    assert!(!s.underline, "4:0 is no underline");
    assert!(
        pen(b"\x1b[4:3mx").underline,
        "4:3 (curly) draws as underline"
    );
}

#[test]
fn erase_uses_the_current_background() {
    let g = feed(1, 3, b"abc\x1b[44m\x1b[2K");
    assert_eq!(g.cell(0, 1).unwrap().1.bg, Color::AnsiValue(4));
}

/// DECSC saves the pen and DECRC restores it; with nothing saved DECRC resets it (#1803; libvterm, VT510).
#[test]
fn decsc_saves_the_pen_and_decrc_without_a_save_resets_it() {
    let bold_red = pen(b"\x1b[1;31m\x1b7\x1b[0;32m\x1b8x");
    assert!(bold_red.bold && bold_red.fg == Color::AnsiValue(1));
    assert_eq!(pen(b"\x1b[1;31m\x1b8x"), CellStyle::default());
    let scorc = pen(b"\x1b[4m\x1b[s\x1b[0m\x1b[ux");
    assert!(scorc.underline);
}

#[test]
fn ris_resets_the_pen_and_modes() {
    let g = feed(1, 2, b"\x1b[31m\x1b[?25l\x1b[?2004h\x1bcx");
    assert_eq!(*g.cell(0, 0).unwrap().1, CellStyle::default());
    assert!(g.cursor_visible());
    assert!(!g.bracketed_paste());
}

#[test]
fn dectcem_and_bracketed_paste_modes() {
    let g = feed(1, 1, b"\x1b[?25l\x1b[?1049;2004h");
    assert!(!g.cursor_visible());
    assert!(g.bracketed_paste());
    let g = feed(1, 1, b"\x1b[?25l\x1b[?2004h\x1b[?25h\x1b[?2004l");
    assert!(g.cursor_visible());
    assert!(!g.bracketed_paste());
}

#[test]
fn fixture_table_is_nonempty_and_named_uniquely() {
    let mut names: Vec<&str> = FIXTURES.iter().map(|f| f.0).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), FIXTURES.len());
}

// --- chunk-split equivalence ---

/// Everything observable on a grid: every cell (None = wide continuation), cursor, and modes.
#[derive(Debug, PartialEq)]
struct Snapshot {
    cells: Vec<Option<(String, CellStyle)>>,
    cursor: (u16, u16),
    cursor_visible: bool,
    bracketed_paste: bool,
    /// The answers to the stream's queries (#1780): a split must not change them either.
    replies: Vec<u8>,
}

fn snapshot(mut g: Grid) -> Snapshot {
    let (rows, cols) = g.size();
    let cells = (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .map(|(r, c)| g.cell(r, c).map(|(t, s)| (t.to_string(), *s)))
        .collect();
    Snapshot {
        cells,
        cursor: g.cursor(),
        cursor_visible: g.cursor_visible(),
        bracketed_paste: g.bracketed_paste(),
        replies: g.take_replies(),
    }
}

/// Feed `bytes` split at the (sorted, deduplicated, clamped) `cuts`, through one parser.
fn feed_split(rows: u16, cols: u16, bytes: &[u8], cuts: &[usize]) -> Grid {
    let mut cuts: Vec<usize> = cuts.iter().map(|&c| c % (bytes.len() + 1)).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut g = Grid::new(rows, cols);
    let mut parser = ChunkParser::new();
    let mut start = 0;
    for cut in cuts.into_iter().chain(std::iter::once(bytes.len())) {
        parser.advance(&mut g, &bytes[start..cut]);
        start = cut;
    }
    g
}

/// No lone half of a wide glyph: a width-2 glyph is followed by its continuation (unless it sits in the
/// last column, where only a 1-column screen can put it), and a continuation follows a width-2 glyph (#1734).
fn lone_wide_half(g: &Grid) -> Option<(u16, u16)> {
    let (rows, cols) = g.size();
    let wide = |r: u16, c: u16| {
        g.cell(r, c)
            .is_some_and(|(t, _)| ruse_core::cells::cluster_width(t) == 2)
    };
    (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .find(|&(r, c)| {
            let continuation = g.cell(r, c).is_none();
            let lone_left = wide(r, c) && c + 1 < cols && g.cell(r, c + 1).is_some();
            let orphan = continuation && (c == 0 || !wide(r, c - 1));
            lone_left || orphan
        })
}

/// `n` cases, scaled by `RUSE_PROPTEST_SCALE` for the scheduled deep tier (#920).
fn cases(n: u32) -> ProptestConfig {
    let scale = std::env::var("RUSE_PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    ProptestConfig {
        cases: n.saturating_mul(scale),
        ..ProptestConfig::default()
    }
}

/// One piece of terminal output, weighted toward multi-byte units a read boundary can cut: CSI (with `;`
/// and `:` parameters and private markers), OSC (BEL or ST), DCS, multi-byte and invalid UTF-8, C0, raw bytes.
fn piece() -> impl Strategy<Value = Vec<u8>> {
    let param = prop_oneof![
        Just(String::new()),
        (0u32..12).prop_map(|n| n.to_string()),
        Just("38:2::1:2:3".to_string()),
        Just("38:5:200".to_string()),
        Just("4:3".to_string()),
        Just("1049".to_string()),
        Just("2004".to_string()),
        Just("6".to_string()),
    ];
    let csi = (
        prop_oneof![Just(""), Just("?"), Just(">")],
        proptest::collection::vec(param, 0..5),
        prop_oneof![
            proptest::sample::select(b"HfABCDGdJKLM@PXrmsuhlgIZcn".to_vec()).prop_map(|a| vec![a]),
            Just(b"$p".to_vec()),
        ],
    )
        .prop_map(|(lead, ps, act)| {
            let mut b = format!("\x1b[{lead}{}", ps.join(";")).into_bytes();
            b.extend_from_slice(&act);
            b
        });
    let osc = (
        prop_oneof![Just("0;"), Just("10;"), Just("11;")],
        prop_oneof!["[ -~]{0,12}", Just("?".to_string())],
        prop_oneof![Just("\x07"), Just("\x1b\\")],
    )
        .prop_map(|(code, body, end)| format!("\x1b]{code}{body}{end}").into_bytes());
    prop_oneof![
        3 => csi,
        1 => osc,
        1 => Just(b"\x1bP1$r0m\x1b\\".to_vec()),
        1 => proptest::sample::select(b"M78cH".to_vec()).prop_map(|c| vec![0x1b, c]),
        3 => proptest::sample::select(vec![
            "a", "xyz", "\u{4e2d}", "\u{e9}", "\u{301}", "\u{1f600}", "\t", "\r\n", "\n", "\x08",
        ])
        .prop_map(|s| s.as_bytes().to_vec()),
        1 => proptest::sample::select(vec![
            b"\xff".to_vec(), b"\xe4\xb8".to_vec(), b"\x80".to_vec(), b"\xf0\x9f\x98".to_vec(),
        ]),
        1 => proptest::collection::vec(any::<u8>(), 0..12),
    ]
}

proptest! {
    #![proptest_config(cases(256))]

    /// A byte stream fed in one call and the same stream fed in pieces cut anywhere give the same grid.
    #[test]
    fn chunk_split_is_equivalent_to_one_feed(
        size in (1u16..8, 1u16..10),
        pieces in proptest::collection::vec(piece(), 0..24),
        cuts in proptest::collection::vec(any::<usize>(), 0..12),
    ) {
        let bytes = pieces.concat();
        let whole = snapshot(feed(size.0, size.1, &bytes));
        let split = snapshot(feed_split(size.0, size.1, &bytes, &cuts));
        prop_assert_eq!(whole, split);
        let g = feed(size.0, size.1, &bytes);
        prop_assert_eq!(lone_wide_half(&g), None, "{:?}", String::from_utf8_lossy(&bytes));
    }

    /// Every fixture stream, cut anywhere, still gives its one-feed grid.
    #[test]
    fn fixtures_survive_any_split(
        idx in 0..FIXTURES.len(),
        cuts in proptest::collection::vec(any::<usize>(), 1..8),
    ) {
        let (name, rows, cols, input) = FIXTURES[idx];
        let whole = snapshot(feed(rows, cols, input));
        let split = snapshot(feed_split(rows, cols, input, &cuts));
        prop_assert_eq!(whole, split, "fixture {}", name);
    }
}

/// Every split point of every fixture, exhaustively (fixtures are short).
#[test]
fn fixtures_survive_every_single_split() {
    for &(name, rows, cols, input) in FIXTURES {
        let whole = snapshot(feed(rows, cols, input));
        for cut in 0..=input.len() {
            let split = snapshot(feed_split(rows, cols, input, &[cut]));
            assert_eq!(whole, split, "fixture {name} cut at byte {cut}");
        }
    }
}

/// Byte-at-a-time is the worst split: every fixture fed one byte per call.
#[test]
fn fixtures_survive_byte_at_a_time() {
    for &(name, rows, cols, input) in FIXTURES {
        let whole = snapshot(feed(rows, cols, input));
        let cuts: Vec<usize> = (1..input.len()).collect();
        let split = snapshot(feed_split(rows, cols, input, &cuts));
        assert_eq!(whole, split, "fixture {name} fed byte at a time");
    }
}
