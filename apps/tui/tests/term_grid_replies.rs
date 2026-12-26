//! The grid's answers to the child's queries (#1780). Each fixture feeds one stream to a fresh [`Grid`] and
//! states the bytes the grid queues for the PTY. Report formats were checked against nvim 0.12.6
//! `:terminal` (libvterm, `nvim --clean --headless`, a raw-mode child that sends each query and records the
//! answer); where ruse answers differently the fixture says why.

#![cfg(unix)]

use ruse_tui::vterm::grid::{ChunkParser, Grid};

fn replies(rows: u16, cols: u16, input: &[u8]) -> Vec<u8> {
    let mut g = Grid::new(rows, cols);
    ChunkParser::new().advance(&mut g, input);
    g.take_replies()
}

macro_rules! replies {
    ($( $name:ident: ($rows:expr, $cols:expr, $input:expr) => $want:expr; )*) => {
        $(
            #[test]
            fn $name() {
                let got = replies($rows, $cols, $input);
                assert_eq!(
                    String::from_utf8_lossy(&got),
                    String::from_utf8_lossy($want),
                    "replies for {:?}",
                    String::from_utf8_lossy($input)
                );
            }
        )*
    };
}

replies! {
    // libvterm answers `?61;22;52c`; the grid does not act on OSC 52, so ruse leaves 52 out.
    da1: (2, 4, b"\x1b[c") => b"\x1b[?61;22c";
    da1_with_zero: (2, 4, b"\x1b[0c") => b"\x1b[?61;22c";
    da1_with_another_parameter_is_not_answered: (2, 4, b"\x1b[1c") => b"";
    da3_is_not_answered: (2, 4, b"\x1b[=c") => b"";
    dsr_status_is_ok: (2, 4, b"\x1b[5n") => b"\x1b[0n";
    cpr_is_one_based: (24, 80, b"\x1b[3;7H\x1b[6n") => b"\x1b[3;7R";
    cpr_at_the_pending_wrap_is_the_last_column: (2, 4, b"abcd\x1b[6n") => b"\x1b[1;4R";
    // Under DECOM the row is relative to the scroll region (VT510, xterm). libvterm reports `6;3R` here,
    // the absolute row.
    cpr_under_decom_is_relative_to_the_region: (24, 80, b"\x1b[5;10r\x1b[?6h\x1b[2;3H\x1b[6n") => b"\x1b[2;3R";
    cpr_after_decom_off_is_absolute: (24, 80, b"\x1b[5;10r\x1b[?6h\x1b[?6l\x1b[3;3H\x1b[6n") => b"\x1b[3;3R";
    other_dsr_is_not_answered: (2, 4, b"\x1b[7n\x1b[?15n") => b"";
    osc10_answers_the_default_foreground: (2, 4, b"\x1b]10;?\x07") => b"\x1b]10;rgb:e0e0/e2e2/eaea\x07";
    osc11_answers_the_default_background: (2, 4, b"\x1b]11;?\x07") => b"\x1b]11;rgb:1414/1616/1b1b\x07";
    osc_answer_ends_as_the_query_did: (2, 4, b"\x1b]10;?\x1b\\") => b"\x1b]10;rgb:e0e0/e2e2/eaea\x1b\\";
    // libvterm answers neither a chained query nor OSC 12 / OSC 4.
    chained_osc_query_is_not_answered: (2, 4, b"\x1b]10;?;?\x07") => b"";
    osc_setting_a_colour_is_not_answered: (2, 4, b"\x1b]10;#ffffff\x07\x1b]12;?\x07\x1b]4;1;?\x07") => b"";
    decrqm_cursor_visible: (2, 4, b"\x1b[?25$p") => b"\x1b[?25;1$y";
    decrqm_cursor_hidden: (2, 4, b"\x1b[?25l\x1b[?25$p") => b"\x1b[?25;2$y";
    decrqm_cursor_keys: (2, 4, b"\x1b[?1$p\x1b[?1h\x1b[?1$p") => b"\x1b[?1;2$y\x1b[?1;1$y";
    decrqm_origin: (2, 4, b"\x1b[?6$p\x1b[?6h\x1b[?6$p") => b"\x1b[?6;2$y\x1b[?6;1$y";
    decrqm_autowrap: (2, 4, b"\x1b[?7$p\x1b[?7l\x1b[?7$p") => b"\x1b[?7;1$y\x1b[?7;2$y";
    decrqm_bracketed_paste: (2, 4, b"\x1b[?2004$p\x1b[?2004h\x1b[?2004$p") => b"\x1b[?2004;2$y\x1b[?2004;1$y";
    // libvterm answers 0 for 1049; the grid tracks the alternate screen, so it answers its state.
    decrqm_alt_screen: (2, 4, b"\x1b[?1049$p\x1b[?1049h\x1b[?1049$p\x1b[?47$p") => b"\x1b[?1049;2$y\x1b[?1049;1$y\x1b[?47;1$y";
    decrqm_untracked_mode_is_not_recognized: (2, 4, b"\x1b[?9999$p\x1b[?1000$p") => b"\x1b[?9999;0$y\x1b[?1000;0$y";
    decrqm_reverse_screen: (2, 4, b"\x1b[?5$p\x1b[?5h\x1b[?5$p") => b"\x1b[?5;2$y\x1b[?5;1$y";
    // IRM is the one ANSI mode the grid tracks; any other is "not recognized". xterm answers ANSI DECRQM
    // this way; libvterm answers no ANSI DECRQM at all (#1844).
    decrqm_insert_mode: (2, 4, b"\x1b[4$p\x1b[4h\x1b[4$p\x1b[4l\x1b[4$p") => b"\x1b[4;2$y\x1b[4;1$y\x1b[4;2$y";
    // DECSTR (#1850) resets these modes; libvterm answers the same for each.
    decstr_resets_the_modes: (2, 4, b"\x1b[?25l\x1b[?2004h\x1b[?1h\x1b[?6h\x1b[?7l\x1b[!p\x1b[?25$p\x1b[?2004$p\x1b[?1$p\x1b[?6$p\x1b[?7$p")
        => b"\x1b[?25;1$y\x1b[?2004;2$y\x1b[?1;2$y\x1b[?6;2$y\x1b[?7;1$y";
    decstr_resets_irm: (2, 4, b"\x1b[4h\x1b[!p\x1b[4$p") => b"\x1b[4;2$y";
    // DECSCNM survives DECSTR, as in the VT510 table. libvterm answers `?5;2` here but keeps painting the
    // screen reversed (its `global_reverse` is never reset).
    decstr_keeps_decscnm: (2, 4, b"\x1b[?5h\x1b[!p\x1b[?5$p") => b"\x1b[?5;1$y";
    decrqm_other_ansi_mode_is_not_recognized: (2, 4, b"\x1b[20$p") => b"\x1b[20;0$y";
    // Not answered: XTGETTCAP, the kitty keyboard query, XTVERSION.
    xtgettcap_is_not_answered: (2, 4, b"\x1bP+q544e\x1b\\") => b"";
    kitty_keyboard_query_is_not_answered: (2, 4, b"\x1b[?u") => b"";
    queries_answer_in_order: (2, 4, b"\x1b[5n\x1b[6n\x1b[c") => b"\x1b[0n\x1b[1;1R\x1b[?61;22c";
}

/// DA2 is a VT100-class type 0 with ruse's version, as libvterm's `>0;100;0c` is with its own.
#[test]
fn da2_is_type_zero_with_the_ruse_version() {
    let got = String::from_utf8(replies(2, 4, b"\x1b[>c")).unwrap();
    assert!(
        got.starts_with("\x1b[>0;") && got.ends_with(";0c"),
        "{got:?}"
    );
    assert_eq!(replies(2, 4, b"\x1b[>0c"), got.as_bytes());
}

/// Taking the replies empties the queue.
#[test]
fn take_replies_drains_the_queue() {
    let mut g = Grid::new(2, 4);
    ChunkParser::new().advance(&mut g, b"\x1b[5n");
    assert_eq!(g.take_replies(), b"\x1b[0n");
    assert!(g.take_replies().is_empty());
}

/// A child that floods queries between two drains cannot grow the queue past its bound, and no answer
/// is cut in two.
#[test]
fn a_query_flood_is_bounded() {
    let flood = b"\x1b[5n".repeat(10_000);
    let got = replies(2, 4, &flood);
    assert!(got.len() <= 4096, "{} bytes queued", got.len());
    assert_eq!(got.len() % 4, 0);
    assert!(got.chunks(4).all(|r| r == b"\x1b[0n"));
}

/// The queries print nothing and leave the cursor.
#[test]
fn queries_leave_the_screen() {
    let mut g = Grid::new(1, 4);
    ChunkParser::new().advance(&mut g, b"a\x1b[c\x1b[>c\x1b[6n\x1b]11;?\x07\x1b[?25$pb");
    assert_eq!(g.cursor(), (0, 2));
    assert_eq!(g.cell(0, 1).map(|(t, _)| t), Some("b"));
}
