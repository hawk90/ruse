use super::*;

/// #1834: the exit notice goes on the line below the cursor, counted over the scrollback and the
/// screen, and on the last line when the cursor is on the bottom row (nvim 0.12.7 extmark rows:
/// `echo hi` 2, `printf a` 1, `seq 1 20` in 6 rows 20, `seq 1 5; printf x` in 6 rows 5); it moves up as
/// rows drop off the top.
#[test]
fn the_exit_notice_sits_below_the_cursor() {
    let at = |out: &[u8]| {
        let mut grid = Grid::new(6, 30);
        ChunkParser::new().advance(&mut grid, out);
        grid.set_exit_notice("[Process exited 3]".into());
        grid.exit_notice().map(|(line, _)| line)
    };
    assert_eq!(at(b"hi\r\n"), Some(2));
    assert_eq!(at(b"a"), Some(1));
    let seq: String = (1..=20).map(|i| format!("{i}\r\n")).collect();
    assert_eq!(at(seq.as_bytes()), Some(20));
    assert_eq!(at(b"1\r\n2\r\n3\r\n4\r\n5\r\nx"), Some(5));
    let mut grid = Grid::new(2, 10);
    ChunkParser::new().advance(&mut grid, b"a\r\nb\r\nc\r\nd");
    grid.set_exit_notice("n".into());
    assert_eq!(
        grid.exit_notice(),
        Some((3, "n")),
        "scrollback a b, screen c d"
    );
    grid.set_scrollback_max(1);
    assert_eq!(grid.exit_notice(), Some((2, "n")), "a dropped: one line up");
    assert_eq!(Grid::new(2, 10).exit_notice(), None);
}
use crossterm::style::Color;
use vte::Parser;

fn feed(grid: &mut Grid, bytes: &[u8]) {
    let mut parser = Parser::new();
    parser.advance(grid, bytes);
}

#[test]
fn incomplete_utf8_tail_counts_only_a_valid_unfinished_sequence() {
    assert_eq!(incomplete_utf8_tail(b""), 0);
    assert_eq!(incomplete_utf8_tail(b"ab"), 0);
    assert_eq!(incomplete_utf8_tail("a\u{e9}".as_bytes()), 0);
    assert_eq!(incomplete_utf8_tail(b"a\xc3"), 1);
    assert_eq!(incomplete_utf8_tail(b"a\xe4\xb8"), 2);
    assert_eq!(incomplete_utf8_tail(b"\xf0\x9f\x98"), 3);
    assert_eq!(incomplete_utf8_tail(b"\x80"), 0, "a lone continuation");
    assert_eq!(incomplete_utf8_tail(b"\xff"), 0, "never a lead byte");
    assert_eq!(incomplete_utf8_tail(b"\xf0\x80"), 0, "not a valid prefix");
    assert_eq!(incomplete_utf8_tail(b"\xc3\x1b"), 0);
}

/// The vte defect `ChunkParser` works around (#1765): a char completed across `advance` calls swallows
/// the bytes after it when its 4-byte lookahead does not end on a char boundary (here the LF before
/// `中`). When this fails, a vte update fixed it and the carry in `ChunkParser` can go.
#[test]
fn raw_vte_drops_the_byte_after_a_split_char() {
    let bytes = "\u{e9}\n\u{4e2d}".as_bytes();
    let (mut whole, mut split) = (Grid::new(2, 4), Grid::new(2, 4));
    feed(&mut whole, bytes);
    let mut parser = Parser::new();
    parser.advance(&mut split, &bytes[..1]);
    parser.advance(&mut split, &bytes[1..]);
    assert_eq!(whole.cursor(), (1, 3));
    assert_eq!(split.cursor(), (0, 3), "vte skipped the LF");

    let mut fixed = Grid::new(2, 4);
    let mut parser = ChunkParser::new();
    parser.advance(&mut fixed, &bytes[..1]);
    parser.advance(&mut fixed, &bytes[1..]);
    assert_eq!(fixed.cursor(), whole.cursor());
    assert_eq!(row_text(&fixed, 1), row_text(&whole, 1));
}

/// #1779: an OSC body past the cap is dropped up to its terminator, and what follows parses as if the
/// whole OSC had reached vte, however the stream is split.
#[test]
fn an_osc_past_the_cap_is_cut_and_parsing_resumes() {
    let mut track = OscTrack::Other;
    let mut fed = 0;
    for &b in b"\x1b]0;abcdefgh" {
        let (next, keep) = track.step(b, 4);
        track = next;
        fed += keep as usize;
    }
    assert_eq!(track, OscTrack::Osc(4));
    assert_eq!(fed, 2 + 4, "ESC ] and four body bytes");
    let bytes = b"\x1b]0;abcdefgh\x07ok\x1b]2;long title\x1b\\!\x1b\x00]9;xyz\x07?";
    let mut whole = Grid::new(1, 6);
    feed(&mut whole, bytes);
    assert_eq!(row_text(&whole, 0), "ok!?  ");
    for cut in 0..=bytes.len() {
        let mut g = Grid::new(1, 6);
        let mut parser = ChunkParser::new();
        parser.osc_max = 4;
        parser.advance(&mut g, &bytes[..cut]);
        parser.advance(&mut g, &bytes[cut..]);
        assert_eq!(row_text(&g, 0), "ok!?  ", "cut at {cut}");
        assert_eq!(g.cursor(), whole.cursor(), "cut at {cut}");
    }
}

fn row_text(grid: &Grid, row: u16) -> String {
    (0..grid.cols)
        .filter_map(|c| {
            grid.cell(row, c)
                .map(|(t, _)| if t.is_empty() { " " } else { t })
        })
        .collect()
}

#[test]
fn prints_and_wraps_and_line_feeds() {
    let mut g = Grid::new(3, 4);
    feed(&mut g, b"abcdef"); // 4 cols: "abcd" then wrap "ef"
    assert_eq!(row_text(&g, 0), "abcd");
    assert_eq!(row_text(&g, 1).trim_end(), "ef");
    feed(&mut g, b"\r\nX"); // CR+LF to row 2, then X
    assert_eq!(row_text(&g, 2).chars().next(), Some('X'));
}

#[test]
fn cup_positions_the_cursor() {
    let mut g = Grid::new(5, 10);
    feed(&mut g, b"\x1b[3;5Hhi"); // row 3, col 5 (1-based) → (2,4)
    assert_eq!(g.cursor(), (2, 6)); // after writing "hi"
    assert_eq!(&row_text(&g, 2)[4..6], "hi");
}

#[test]
fn sgr_sets_color_and_bold() {
    let mut g = Grid::new(2, 8);
    feed(&mut g, b"\x1b[1;31mR\x1b[0mn");
    let (_, style) = g.cell(0, 0).unwrap();
    assert!(style.bold && style.fg == Color::AnsiValue(1));
    let (_, plain) = g.cell(0, 1).unwrap();
    assert!(!plain.bold && plain.fg == Color::Reset);
}

#[test]
fn truecolor_fg() {
    let mut g = Grid::new(2, 4);
    feed(&mut g, b"\x1b[38;2;10;20;30mX");
    let (_, style) = g.cell(0, 0).unwrap();
    assert_eq!(
        style.fg,
        Color::Rgb {
            r: 10,
            g: 20,
            b: 30
        }
    );
}

/// #779: colon-form SGR subparameters belong to their group, not to the SGR code list.
#[test]
fn sgr_colon_subparameters_stay_in_their_group() {
    let rgb = Color::Rgb {
        r: 10,
        g: 20,
        b: 30,
    };
    let style = |bytes: &str| {
        let mut g = Grid::new(1, 4);
        feed(&mut g, bytes.as_bytes());
        *g.cell(0, 0).unwrap().1
    };
    let s = style("\x1b[4:3mX"); // curly underline: not italic
    assert!(s.underline && !s.italic);
    let s = style("\x1b[1;4m\x1b[4:0mX"); // underline off: not a full reset
    assert!(s.bold && !s.underline);
    assert_eq!(style("\x1b[38:2::10:20:30mX").fg, rgb);
    assert_eq!(style("\x1b[38:2:10:20:30mX").fg, rgb); // colour-space id omitted
    assert_eq!(style("\x1b[48:2::10:20:30mX").bg, rgb);
    let s = style("\x1b[38:5:1mX"); // 256-colour index 1, not bold
    assert!(s.fg == Color::AnsiValue(1) && !s.bold);
    let s = style("\x1b[58:2::1:3:4mX"); // underline colour: ignored, no bold/italic/underline
    assert!(!s.bold && !s.italic && !s.underline);
    // The `;` form still spends the following parameters.
    let s = style("\x1b[38;5;1;1mX");
    assert!(s.fg == Color::AnsiValue(1) && s.bold);
    assert_eq!(style("\x1b[48;2;10;20;30mX").bg, rgb);
}

#[test]
fn erase_line_clears_to_end() {
    let mut g = Grid::new(2, 6);
    feed(&mut g, b"abcdef\x1b[1;3H\x1b[K"); // home-ish to col 3, erase to EOL
    assert_eq!(row_text(&g, 0), "ab    ");
}

#[test]
fn alt_screen_isolates_then_restores() {
    let mut g = Grid::new(2, 5);
    feed(&mut g, b"main");
    feed(&mut g, b"\x1b[?1049h"); // enter alt: cleared
    assert_eq!(row_text(&g, 0).trim_end(), "");
    feed(&mut g, b"alt");
    feed(&mut g, b"\x1b[?1049l"); // leave alt: main restored
    assert_eq!(row_text(&g, 0).trim_end(), "main");
}

#[test]
fn scroll_pushes_top_row_to_scrollback() {
    let mut g = Grid::new(2, 3);
    feed(&mut g, b"aaa\r\nbbb\r\nccc"); // 3rd line forces a scroll
    assert_eq!(g.scrollback.len(), 1);
    assert_eq!(row_text(&g, 0), "bbb");
    assert_eq!(row_text(&g, 1), "ccc");
}

#[test]
fn scroll_region_confines_the_scroll() {
    let mut g = Grid::new(4, 4);
    feed(&mut g, b"\x1b[2;3r"); // region = rows 2..3 (1-based) → 0-based [1,2]
    feed(&mut g, b"\x1b[1;1Ha\x1b[2;1Hb\x1b[3;1Hc\x1b[4;1Hd");
    feed(&mut g, b"\x1b[3;1H\n"); // cursor to the bottom margin, LF scrolls only the region
    assert_eq!(row_text(&g, 0).trim_end(), "a"); // above the region: untouched
    assert_eq!(row_text(&g, 1).trim_end(), "c"); // region scrolled up
    assert_eq!(row_text(&g, 2).trim_end(), ""); // fresh blank at the region bottom
    assert_eq!(row_text(&g, 3).trim_end(), "d"); // below the region: untouched
}

#[test]
fn insert_and_delete_lines() {
    let mut g = Grid::new(4, 4);
    feed(&mut g, b"\x1b[1;1Ha\x1b[2;1Hb\x1b[3;1Hc\x1b[4;1Hd");
    feed(&mut g, b"\x1b[2;1H\x1b[L"); // cursor row 2, insert a blank line
    assert_eq!(row_text(&g, 1).trim_end(), "");
    assert_eq!(row_text(&g, 2).trim_end(), "b");
    feed(&mut g, b"\x1b[2;1H\x1b[M"); // delete it → b pulls back up
    assert_eq!(row_text(&g, 1).trim_end(), "b");
}

/// #1739: the row rotation keeps row order: scrollback gets the departing rows oldest first (moved, with
/// their text), and multi-line IL/DL/RI inside a region move each row by exactly `n`.
#[test]
fn row_shifts_keep_row_order() {
    let mut g = Grid::new(3, 2);
    feed(&mut g, b"a\r\nb\r\nc\r\nd\r\ne");
    let back: Vec<String> = g
        .scrollback
        .iter()
        .map(|row| {
            (0..2)
                .filter_map(|c| row.view().cell(c))
                .map(|(t, _)| t)
                .collect()
        })
        .collect();
    assert_eq!(back, ["a", "b"]);
    let rows = |g: &Grid| (0..g.rows).map(|r| row_text(g, r)).collect::<Vec<_>>();
    assert_eq!(rows(&g), ["c ", "d ", "e "]);

    let mut g = Grid::new(6, 1);
    feed(
        &mut g,
        b"\x1b[1;1Ha\x1b[2;1Hb\x1b[3;1Hc\x1b[4;1Hd\x1b[5;1He\x1b[6;1Hf",
    );
    feed(&mut g, b"\x1b[2;5r\x1b[3;1H\x1b[2L"); // region rows 2..=5, IL 2 at row 3
    assert_eq!(rows(&g), ["a", "b", " ", " ", "c", "f"]);
    feed(&mut g, b"\x1b[2;1H\x1b[3M"); // DL 3 at row 2
    assert_eq!(rows(&g), ["a", "c", " ", " ", " ", "f"]);
    feed(&mut g, b"\x1b[2;1H\x1bM"); // RI at the top margin scrolls the region down
    assert_eq!(rows(&g), ["a", " ", "c", " ", " ", "f"]);
    assert!(
        g.scrollback.is_empty(),
        "a region scroll keeps no scrollback"
    );
}

#[test]
fn insert_and_delete_chars() {
    let mut g = Grid::new(1, 6);
    feed(&mut g, b"abcdef\x1b[1;3H\x1b[@"); // cursor col 3, insert a blank
    assert_eq!(row_text(&g, 0), "ab cde");
    feed(&mut g, b"\x1b[1;3H\x1b[P"); // delete a char
    assert_eq!(row_text(&g, 0), "abcde ");
}

#[test]
fn erase_chars_in_place() {
    let mut g = Grid::new(1, 6);
    feed(&mut g, b"abcdef\x1b[1;2H\x1b[3X"); // erase 3 cells from col 2
    assert_eq!(row_text(&g, 0), "a   ef");
}

#[test]
fn resize_clamps_cursor_and_keeps_overlap() {
    let mut g = Grid::new(4, 8);
    feed(&mut g, b"\x1b[4;8Hhi"); // cursor near the far corner
    g.resize(2, 4);
    let (r, c) = g.cursor();
    assert!(r < 2 && c < 4, "cursor clamped into the new size");
}

/// #907 (found by `hostile_output_never_panics`): a maximal CUF/CUD/ECH count overflowed `u16` — a panic in
/// debug builds and a wrapped (wrong, leftward) cursor in release. It clamps to the edge instead.
#[test]
fn huge_cursor_counts_clamp_to_the_edge() {
    let mut g = Grid::new(3, 5);
    feed(&mut g, b"ab\x1b[65535C");
    assert_eq!(g.cursor(), (0, 4));
    feed(&mut g, b"\x1b[65535B");
    assert_eq!(g.cursor(), (2, 4));
    feed(&mut g, b"\x1b[1;2Hxyz\x1b[1;2H\x1b[65535X");
    assert_eq!(row_text(&g, 0), "a    ");
}

/// #775: a pending wrap at the right margin is cancelled by any cursor movement, so the next printable
/// lands where the cursor was moved to instead of wrapping onto the next row first.
#[test]
fn cursor_movement_cancels_the_pending_wrap() {
    for (moves, want) in [
        (&b"\x1b[2G"[..], "aXcd"),                   // CHA
        (b"\x08", "abXd"),                           // BS
        (b"\x1b[D", "abXd"),                         // CUB
        (b"\x1b[C", "abcX"),                         // CUF (already at the margin)
        (b"\x1b[1;1H\x1b7\x1b[1;4H\x1b8", "Xbcd"),   // DECRC
        (b"\x1b[1;1H\x1b[s\x1b[1;4H\x1b[u", "Xbcd"), // SCORC
        (b"\x1b[r", "Xbcd"),                         // DECSTBM homes the cursor
    ] {
        let mut g = Grid::new(2, 4);
        feed(&mut g, b"abcd");
        feed(&mut g, moves);
        feed(&mut g, b"X");
        assert_eq!(row_text(&g, 0), want, "after {moves:?}");
        assert_eq!(row_text(&g, 1), "    ", "after {moves:?}: no wrap");
    }
    // CUU / CUD / VPA on the last column: the next printable overwrites that column on the new row.
    for (moves, row) in [(&b"\x1b[A"[..], 0), (b"\x1b[B", 2), (b"\x1b[3d", 2)] {
        let mut g = Grid::new(3, 4);
        feed(&mut g, b"\x1b[2;1Habcd");
        feed(&mut g, moves);
        feed(&mut g, b"X");
        assert_eq!(g.cursor(), (row, 3), "after {moves:?}");
        assert_eq!(g.cell(row, 3).map(|(t, _)| t), Some("X"), "after {moves:?}");
    }
}

/// #776: a CSI with a private marker or intermediate the grid does not handle is ignored, instead of
/// running as the plain CSI with the same final byte.
#[test]
fn unhandled_private_and_intermediate_csi_are_ignored() {
    let mut g = Grid::new(3, 6);
    feed(&mut g, b"\x1b[2;2H\x1b[s\x1b[1;1H"); // saved cursor (1,1), cursor home
    for seq in [
        &b"\x1b[>4;2m"[..], // XTMODKEYS, not SGR 4 (underline)
        b"\x1b[>1u",        // kitty keyboard push, not SCORC
        b"\x1b[=1u",        // kitty keyboard set, not SCORC
        b"\x1b[<u",         // kitty keyboard pop, not SCORC
        b"\x1b[?1s",        // XTSAVE, not SCOSC
        b"\x1b[?1r",        // XTRESTORE, not DECSTBM
        b"\x1b[?2J",        // DECSED, not ED
        b"\x1b[?2K",        // DECSEL, not EL
        b"\x1b[2 q",        // DECSCUSR, not a cursor move
        b"\x1b[>c",         // secondary DA
    ] {
        feed(&mut g, b"\x1b[1;1Hab");
        feed(&mut g, seq);
        feed(&mut g, b"c");
        assert_eq!(row_text(&g, 0), "abc   ", "after {seq:?}");
        let (_, style) = g.cell(0, 2).unwrap();
        assert!(!style.underline, "after {seq:?}");
    }
    feed(&mut g, b"\x1b[u"); // the saved cursor is still (1,1): no marker form overwrote it
    assert_eq!(g.cursor(), (1, 1));
    feed(&mut g, b"\x1b[?25l\x1b[?2004h"); // DECRST / DECSET still apply
    assert!(!g.cursor_visible() && g.bracketed_paste());
}

/// #2205: the grid after each cell-writing sequence (ED, EL, IL, DL, SU, SD) over rows holding a wide
/// glyph, inside and outside a scroll region, and the same grid when a slice ends after every sequence
/// ([`ChunkParser::advance_slice`] with a one-cell bound), so ending slices early changes no cell.
#[test]
fn cell_writing_sequences_leave_the_same_grid_when_slices_end_early() {
    const FILL: &[u8] = "\x1b[1;1HAA한AA\x1b[2;1HBB한BB\x1b[3;1HCC한CC\x1b[4;1HDD한DD".as_bytes();
    let (a, b, c, d, blank) = ("AA한AA", "BB한BB", "CC한CC", "DD한DD", "      ");
    let cases: [(&str, &[u8], [&str; 4], usize); 12] = [
        // ED 0 from the right half of the wide glyph: it goes whole, and every row below.
        ("ed0", b"\x1b[2;4H\x1b[J", [a, "BB    ", blank, blank], 0),
        // ED 1 to its left half: every row above, and the glyph whole.
        ("ed1", b"\x1b[3;3H\x1b[1J", [blank, blank, "    CC", d], 0),
        ("ed2", b"\x1b[2;2H\x1b[2J", [blank; 4], 0),
        ("el0", b"\x1b[1;3H\x1b[K", ["AA    ", b, c, d], 0),
        ("el1", b"\x1b[4;4H\x1b[1K", [a, b, c, "    DD"], 0),
        ("el2", b"\x1b[3;6H\x1b[2K", [a, b, blank, d], 0),
        // IL/DL inside the region rows 2-3: row 4 stays, the row pushed out of the region is lost.
        (
            "il_region",
            b"\x1b[2;3r\x1b[2;1H\x1b[L",
            [a, blank, b, d],
            0,
        ),
        (
            "dl_region",
            b"\x1b[2;3r\x1b[2;1H\x1b[M",
            [a, c, blank, d],
            0,
        ),
        // SU/SD scroll the region whatever the cursor row; a region below the top feeds no scrollback.
        (
            "su_region",
            b"\x1b[2;3r\x1b[4;1H\x1b[S",
            [a, c, blank, d],
            0,
        ),
        ("sd_region", b"\x1b[2;3r\x1b[99T", [a, blank, blank, d], 0),
        // SU on the whole screen, and on a region at its top, feed the scrollback.
        ("su_screen", b"\x1b[2S", [c, d, blank, blank], 2),
        ("su_top_region", b"\x1b[1;3r\x1b[S", [b, c, blank, d], 1),
    ];
    let rows = |g: &Grid| (0..g.rows).map(|r| row_text(g, r)).collect::<Vec<_>>();
    for (name, seq, want, scrolled) in cases {
        let bytes = [FILL, seq].concat();
        let mut whole = Grid::new(4, 6);
        ChunkParser::new().advance(&mut whole, &bytes);
        assert_eq!(rows(&whole), want, "{name}");
        assert_eq!(whole.scrollback.len(), scrolled, "{name}");

        let (mut parser, mut sliced) = (ChunkParser::new(), Grid::new(4, 6));
        let mut at = 0;
        while at < bytes.len() {
            at += parser.advance_slice(&mut sliced, &bytes[at..], 1);
        }
        assert_eq!(rows(&sliced), want, "{name}, sliced");
        assert_eq!(sliced.cursor(), whole.cursor(), "{name}, sliced");
        assert_eq!(sliced.scrollback.len(), scrolled, "{name}, sliced");
    }

    // An erase takes the pen's background (BCE), as xterm and libvterm do.
    let mut g = Grid::new(2, 4);
    feed(&mut g, b"ab\x1b[41m\x1b[2J");
    assert_eq!(g.cell(1, 3).map(|(_, s)| s.bg), Some(Color::AnsiValue(1)));
}

/// #2205: what each bulk operation adds to [`Grid::written`] on a 4x6 screen of text (24 cells): the
/// cells it erases, blanks, shifts or drops, a text cell (REP, DECALN) counted [`TEXT_CELL`] times, ED 3
/// a screen-width row per scrollback row. `setup` is fed first and not counted.
#[test]
fn each_bulk_operation_counts_the_cells_it_writes() {
    const TEXT: &[u8] = b"\x1b[1;1Haaaaaa\x1b[2;1Hbbbbbb\x1b[3;1Hcccccc\x1b[4;1Hdddddd";
    let t = TEXT_CELL;
    let cases: [(&str, &[u8], &[u8], usize); 20] = [
        ("ed0", b"\x1b[2;3H", b"\x1b[J", 4 + 2 * 6),
        ("ed1", b"\x1b[2;3H", b"\x1b[1J", 6 + 3),
        ("ed2", b"", b"\x1b[2J", 24),
        // Two rows scrolled off by the two extra lines.
        ("ed3", b"\x1b[4;1H\n\n", b"\x1b[3J", 2 * 6),
        ("el0", b"\x1b[1;3H", b"\x1b[K", 4),
        ("el1", b"\x1b[1;3H", b"\x1b[1K", 3),
        ("el2", b"\x1b[1;3H", b"\x1b[2K", 6),
        ("ech", b"\x1b[1;2H", b"\x1b[3X", 3),
        ("ech_clamped", b"\x1b[1;5H", b"\x1b[99X", 2),
        ("il", b"\x1b[2;1H", b"\x1b[2L", 2 * 6),
        ("dl", b"\x1b[2;1H", b"\x1b[M", 6),
        ("su", b"", b"\x1b[2S", 2 * 6),
        ("sd", b"", b"\x1b[T", 6),
        ("ich", b"\x1b[1;3H", b"\x1b[@", 4),
        ("dch", b"\x1b[1;3H", b"\x1b[2P", 4),
        ("rep", b"\x1b[1;1Hy", b"\x1b[3b", 3 * t),
        ("decaln", b"", b"\x1b#8", 24 * t),
        ("ris", b"", b"\x1bc", 24),
        ("ris_in_alt", b"\x1b[?1049h", b"\x1bc", 2 * 24),
        ("alt_enter_leave", b"", b"\x1b[?1049h\x1b[?1049l", 2 * 24),
    ];
    for (name, setup, op, want) in cases {
        let (mut parser, mut g) = (ChunkParser::new(), Grid::new(4, 6));
        parser.advance(&mut g, TEXT);
        parser.advance(&mut g, setup);
        let before = g.cells_written();
        parser.advance(&mut g, op);
        assert_eq!(g.cells_written() - before, want, "{name}");
    }
    // Printables count nothing.
    let mut g = Grid::new(4, 6);
    ChunkParser::new().advance(&mut g, TEXT);
    assert_eq!(g.cells_written(), 0);
}

/// #2205: a slice ends once `max_cells` or more were written: exactly the bound ends it.
#[test]
fn a_slice_ends_when_its_cells_reach_the_bound() {
    let bytes = b"\x1b[2K\x1b[2K\x1b[2K"; // 6 cells each on a 6-column row
    for (max, fed) in [(12, 8), (13, 12), (6, 4), (1, 4)] {
        let mut g = Grid::new(4, 6);
        let n = ChunkParser::new().advance_slice(&mut g, bytes, max);
        assert_eq!(n, fed, "bound {max}");
    }
}

/// #781: `CSI 3 J` erases the scrollback only; `CSI 2 J` erases the screen only.
#[test]
fn ed3_clears_only_the_scrollback() {
    let mut g = Grid::new(2, 3);
    feed(&mut g, b"aaa\r\nbbb\r\nccc"); // one row scrolled off
    assert_eq!(g.scrollback.len(), 1);
    feed(&mut g, b"\x1b[3J");
    assert!(g.scrollback.is_empty());
    assert_eq!(row_text(&g, 0), "bbb");
    assert_eq!(row_text(&g, 1), "ccc");
    feed(&mut g, b"\r\nddd\x1b[2J"); // scroll one more off, then erase the screen
    assert_eq!(g.scrollback.len(), 1);
    assert_eq!(row_text(&g, 0), "   ");
    assert_eq!(row_text(&g, 1), "   ");
}

/// #782: overwriting either half of a wide glyph blanks the other half.
#[test]
fn overwriting_half_a_wide_glyph_blanks_the_other_half() {
    for (bytes, want) in [
        ("한\x1b[1;2HX", " X   "),   // narrow onto the right half
        ("한\x1b[1;1HX", "X    "),   // narrow onto the left half
        ("a한\x1b[1;1H中", "中   "), // wide whose right half lands on a left half
        ("한\x1b[1;2H中", " 中  "),  // wide whose left half lands on a right half
    ] {
        let mut g = Grid::new(1, 5);
        feed(&mut g, bytes.as_bytes());
        assert_eq!(row_text(&g, 0), want, "after {bytes:?}");
    }
}

/// #2609: leaving the alternate screen keeps the position of the last glyph written there (`中`, a
/// pair), now over the main screen's one-column `❤`. A VS16 joins `❤`, and the joined `❤️`, two columns
/// in the core's model, is written as a pair: the width comes from the cells and the text, not from
/// the glyph the alternate screen held.
#[test]
fn a_join_after_leaving_the_alternate_screen_writes_a_pair() {
    let (mut g, mut parser) = (Grid::new(1, 1), ChunkParser::new());
    parser.advance(&mut g, "\u{2764}\x1b[?1049h".as_bytes());
    g.resize(0, 2);
    parser.advance(&mut g, "\u{4e2d}\x1b[?1049l\u{fe0f}".as_bytes());
    assert_eq!(g.cells.lone_half(), None);
    assert_eq!(g.cell(0, 0).map(|(t, _)| t), Some("\u{2764}\u{fe0f}"));
    assert_eq!(g.cell(0, 1), None, "its continuation");
}

/// #780: a combining mark joins the glyph it follows: the last cell while a wrap is pending, the left
/// half of a wide glyph (never its skipped continuation), and at most `COMBINING_MAX` marks per cell.
#[test]
fn combining_marks_join_the_glyph_they_follow() {
    let text = |g: &Grid, col: u16| {
        g.cell(0, col)
            .map_or("<cont>".into(), |(t, _)| t.to_string())
    };
    let mut g = Grid::new(2, 3);
    feed(&mut g, "abc\u{301}".as_bytes()); // `c` is at the last column, wrap pending
    assert_eq!(text(&g, 1), "b");
    assert_eq!(text(&g, 2), "c\u{301}");
    feed(&mut g, b"d"); // the pending wrap is untouched by the mark
    assert_eq!(row_text(&g, 1).trim_end(), "d");

    let mut g = Grid::new(1, 5);
    feed(&mut g, "한\u{302}".as_bytes()); // after a wide glyph mid-line
    assert_eq!(text(&g, 0), "한\u{302}");
    assert_eq!(text(&g, 1), "<cont>");

    let mut g = Grid::new(2, 4);
    feed(&mut g, "ab한\u{302}".as_bytes()); // a wide glyph ending at the last column
    assert_eq!(text(&g, 2), "한\u{302}");

    let mut g = Grid::new(1, 4);
    feed(&mut g, "\u{301}a".as_bytes()); // nothing to join: a lone glyph (#1830)
    assert_eq!(text(&g, 0), "\u{301}");
    assert_eq!(text(&g, 1), "a");

    let mut g = Grid::new(1, 4);
    feed(&mut g, format!("e{}", "\u{301}".repeat(1000)).as_bytes());
    assert_eq!(text(&g, 0).chars().count(), 1 + COMBINING_MAX);
}

/// Each char in `plain`'s ranges behaves as `a` (Other), `😀` (Other, Extended_Pictographic), `가` (LV) or
/// `각` (LVT) does against every
/// Grapheme_Cluster_Break class on either side (and in the contexts GB9c, GB11 and GB12 read), and those
/// four never share a cluster with each other, so two plain chars never do and `joins` may skip the full
/// UAX #29 test for them.
#[test]
fn plain_ranges_never_share_a_cluster() {
    use unicode_segmentation::UnicodeSegmentation;
    let sides = [
        "a",
        "\r",
        "\n",
        "\u{1}",
        "\u{301}",
        "\u{200d}",
        "\u{1f600}\u{200d}",
        "\u{1f1f0}",
        "\u{600}",
        "\u{903}",
        "\u{1100}",
        "\u{1161}",
        "\u{11a8}",
        "\u{ac00}",
        "\u{ac01}",
        "\u{1f600}",
        "\u{915}\u{94d}",
        "\u{915}",
        "\u{fe0f}",
        "\u{a9}",
    ];
    let count = |s: String| s.graphemes(true).count();
    let like = |c: char, model: char| {
        sides.iter().all(|side| {
            count(format!("{side}{c}")) == count(format!("{side}{model}"))
                && count(format!("{c}{side}")) == count(format!("{model}{side}"))
        })
    };
    let models = ['a', '\u{1f600}', '\u{ac00}', '\u{ac01}'];
    for p in models {
        for c in models {
            assert_eq!(count(format!("{p}{c}")), 2, "{p:?} then {c:?}");
        }
    }
    let mut checked = 0;
    for c in (0..=0x10_ffff)
        .filter_map(char::from_u32)
        .filter(|&c| super::plain(c))
    {
        assert!(models.iter().any(|&m| like(c, m)), "{c:?} is not plain");
        assert!(!ruse_core::chars::cells::zero_width(c), "{c:?}");
        checked += 1;
    }
    assert!(checked > 39_000, "{checked}");
}

/// One piece of hostile terminal output: a CSI/ESC sequence with arbitrary (often huge) parameters, a
/// wide or combining character, a C0 control, or raw bytes.
fn chunk() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
    use proptest::prelude::*;
    let param = prop_oneof![
        Just(String::new()),
        (0u32..12).prop_map(|n| n.to_string()),
        Just("65535".to_string()),
        Just("99999".to_string()),
        any::<u16>().prop_map(|n| n.to_string()),
    ];
    let csi = (
        prop_oneof![Just(""), Just("?")],
        proptest::collection::vec(param, 0..6),
        proptest::sample::select(b"HfABCDGdJKLM@PXrmsuhlSTgIZ".to_vec()),
    )
        .prop_map(|(lead, ps, act)| {
            let mut b = format!("\x1b[{lead}{}", ps.join(";")).into_bytes();
            b.push(act);
            b
        });
    prop_oneof![
        csi,
        proptest::sample::select(b"M78cDEH".to_vec()).prop_map(|c| vec![0x1b, c]),
        Just(b"\x1b[?1049h".to_vec()),
        Just(b"\x1b[?1049l".to_vec()),
        Just(b"\x1b]0;".to_vec()),
        proptest::sample::select(vec![
            "\u{4e2d}",
            "\u{301}",
            "\u{1f600}",
            // Cluster chars (#2503): a glyph INV-WIDTH calls wide that the per-char width did not, a
            // regional indicator, a heart a VS16 widens, the VS16, a zero-width joiner, and whole
            // clusters (a widened heart, a flag) so a resize often cuts one.
            "\u{1f3f3}",
            "\u{1f1f0}",
            "\u{2764}",
            "\u{fe0f}",
            "\u{200d}",
            "\u{2764}\u{fe0f}",
            "\u{1f1f0}\u{1f1f7}",
            "a",
            "\t",
            "\r\n",
            "\x08"
        ])
        .prop_map(|s| s.as_bytes().to_vec()),
        proptest::collection::vec(any::<u8>(), 0..24),
    ]
}

proptest::proptest! {
    #![proptest_config(crate::test_cases(512))]

    /// Arbitrary child-process output never panics the grid (a PTY child is untrusted), across resizes,
    /// and the cursor always stays inside the screen.
    #[test]
    fn hostile_output_never_panics(
        size in (1u16..12, 1u16..12),
        parts in proptest::collection::vec(
            (chunk(), proptest::option::of((0u16..14, 0u16..14))), 0..24),
    ) {
        let mut g = Grid::new(size.0, size.1);
        let mut parser = ChunkParser::new();
        parser.osc_max = 8; // reach the OSC cap (#1779)
        for (bytes, resize) in parts {
            parser.advance(&mut g, &bytes);
            if let Some((r, c)) = resize {
                g.resize(r, c);
            }
            let (rows, cols) = g.size();
            let (cy, cx) = g.cursor();
            proptest::prop_assert!(cy < rows && cx < cols, "cursor ({cy},{cx}) outside {rows}x{cols}");
            // No lone half of a wide glyph, after a resize too (#1785), on either screen (#2609).
            proptest::prop_assert_eq!(g.cells.lone_half(), None);
            if let Some(alt) = &g.alt {
                proptest::prop_assert_eq!(alt.cells.lone_half(), None, "the stashed main screen");
            }
            for r in 0..rows {
                for c in 0..cols {
                    let _ = g.cell(r, c);
                }
            }
        }
    }

    /// Cutting OSC bodies at the cap changes no grid, since the grid ignores OSC (#1779): any stream, cut
    /// at a tiny cap, gives the grid it gives uncut.
    #[test]
    fn the_osc_cap_changes_no_grid(
        parts in proptest::collection::vec(chunk(), 0..24),
        max in 0usize..6,
    ) {
        let bytes = parts.concat();
        let mut cut = Grid::new(4, 6);
        let mut parser = ChunkParser::new();
        parser.osc_max = max;
        parser.advance(&mut cut, &bytes);
        let mut raw = Grid::new(4, 6);
        let mut uncut = ChunkParser::new();
        uncut.osc_max = usize::MAX;
        uncut.advance(&mut raw, &bytes);
        let cells = |g: &Grid| {
            (0..4u16)
                .flat_map(|r| (0..6u16).map(move |c| (r, c)))
                .map(|(r, c)| g.cell(r, c).map(|(t, s)| (t.to_string(), *s)))
                .collect::<Vec<_>>()
        };
        proptest::prop_assert_eq!(cells(&cut), cells(&raw));
        proptest::prop_assert_eq!(cut.cursor(), raw.cursor());
    }
}
