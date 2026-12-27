//! The diff flush and the synchronized-output fence. Split from `render.rs` (#1386).

use crate::ui::render::*;
use crossterm::style::Color;

/// F-006 #1: an unchanged frame emits ZERO bytes — no full-screen redraw.
#[test]
fn an_unchanged_frame_emits_nothing() {
    let mut a = screen::Screen::new(20, 3);
    a.put_str(0, 0, "hello world", Color::Reset, false);
    let mut b = screen::Screen::new(20, 3);
    b.put_str(0, 0, "hello world", Color::Reset, false);
    let mut buf: Vec<u8> = Vec::new();
    flush_diff(&mut buf, &b, &a, false).unwrap();
    assert!(buf.is_empty(), "identical frames must produce no output");
}

/// F-006 #1: a one-cell change emits a small, bounded batch containing just the new glyph — not
/// the whole screen. (A full redraw of 60 cells would be far larger.)
#[test]
fn a_one_cell_change_emits_only_that_cell() {
    let mut a = screen::Screen::new(20, 3);
    a.put_str(0, 0, "hello world", Color::Reset, false);
    let mut b = screen::Screen::new(20, 3);
    b.put_str(0, 0, "hello wOrld", Color::Reset, false); // one char differs
    let mut buf: Vec<u8> = Vec::new();
    flush_diff(&mut buf, &b, &a, false).unwrap();
    let s = String::from_utf8_lossy(&buf);
    assert!(s.contains('O'), "the changed glyph is emitted");
    assert!(!s.contains("hello"), "the unchanged run is NOT re-emitted");
}

/// F-006 #3: with sync support the batch is fenced in DEC synchronized output (?2026h/l).
#[test]
fn sync_output_fences_the_batch_when_supported() {
    let a = screen::Screen::new(10, 1);
    let mut b = screen::Screen::new(10, 1);
    b.put(0, 0, "Z", Color::Reset, false);
    let mut on: Vec<u8> = Vec::new();
    flush_diff(&mut on, &b, &a, true).unwrap();
    assert!(
        on.windows(8).any(|w| w == b"\x1b[?2026h"),
        "begins synchronized output"
    );
    assert!(
        on.windows(8).any(|w| w == b"\x1b[?2026l"),
        "ends synchronized output"
    );
    let mut off: Vec<u8> = Vec::new();
    flush_diff(&mut off, &b, &a, false).unwrap();
    assert!(
        !off.windows(8).any(|w| w == b"\x1b[?2026h"),
        "no fence when unsupported"
    );
}

/// #1844: a grid cell's dim, blink and conceal reach the host terminal as SGR 2, 5 and 8, and turning
/// them off resets the attributes before the next cell.
#[test]
fn dim_blink_and_conceal_are_emitted_and_reset() {
    let a = screen::Screen::new(4, 1);
    let mut b = screen::Screen::new(4, 1);
    let on = screen::CellStyle {
        dim: true,
        blink: true,
        conceal: true,
        ..Default::default()
    };
    b.put_styled(0, 0, "x", &on);
    b.put_styled(0, 1, "y", &screen::CellStyle::default());
    let mut buf: Vec<u8> = Vec::new();
    flush_diff(&mut buf, &b, &a, false).unwrap();
    let s = String::from_utf8_lossy(&buf);
    let (x, y) = (s.find('x').unwrap(), s.find('y').unwrap());
    for sgr in ["\x1b[2m", "\x1b[5m", "\x1b[8m"] {
        assert!(s[..x].contains(sgr), "{sgr:?} before x in {s:?}");
    }
    assert!(
        s[x..y].contains("\x1b[0m"),
        "reset between x and y in {s:?}"
    );
}

/// A bold face and a reverse face, both coloured, then a plain cell: `BBB` bold on red, `RRR` reverse on
/// blue, `N` plain.
fn bold_reverse_plain() -> (screen::Screen, screen::Screen) {
    let a = screen::Screen::new(8, 1);
    let mut b = screen::Screen::new(8, 1);
    let bold = screen::CellStyle {
        fg: Color::Red,
        bold: true,
        ..Default::default()
    };
    let reverse = screen::CellStyle {
        fg: Color::Rgb { r: 1, g: 2, b: 3 },
        bg: Color::Blue,
        reverse: true,
        ..Default::default()
    };
    for col in 0..3 {
        b.put_styled(0, col, "B", &bold);
        b.put_styled(0, col + 3, "R", &reverse);
    }
    b.put_styled(0, 6, "N", &screen::CellStyle::default());
    (a, b)
}

/// #1808: under NO_COLOR the colours go and the attributes stay. Bold and reverse are each set just
/// before their span, nothing at all is written inside a span (no `ESC[m` or `ESC[0m` cancelling it),
/// and no colour SGR is written.
#[test]
fn no_color_keeps_the_attributes_through_their_span() {
    let (a, b) = bold_reverse_plain();
    let mut buf: Vec<u8> = Vec::new();
    flush_diff_with(&mut buf, &b, &a, false, false).unwrap();
    let s = String::from_utf8_lossy(&buf);
    let span = |c: char| (s.find(c).unwrap(), s.rfind(c).unwrap());
    let ((b0, b1), (r0, r1), n) = (span('B'), span('R'), s.find('N').unwrap());
    assert_eq!(&s[b0..=b1], "BBB", "no SGR inside the bold span: {s:?}");
    assert_eq!(&s[r0..=r1], "RRR", "no SGR inside the reverse span: {s:?}");
    assert!(s[..b0].ends_with("\x1b[1m"), "bold just before BBB: {s:?}");
    assert!(
        s[b1..r0].ends_with("\x1b[7m"),
        "reverse just before RRR: {s:?}"
    );
    assert!(
        s[r1..n].contains("\x1b[0m"),
        "the reverse ends before N: {s:?}"
    );
    assert!(!s.contains("\x1b[m"), "no bare SGR 0: {s:?}");
    for colour in ["38;", "48;", "39m", "49m", "39;", "49;"] {
        assert!(!s.contains(colour), "no colour SGR {colour:?}: {s:?}");
    }
}

/// #1808: with colour on, the same frame writes its colours (the NO_COLOR test above is not vacuous).
#[test]
fn colour_output_writes_the_colours() {
    let (a, b) = bold_reverse_plain();
    let mut buf: Vec<u8> = Vec::new();
    flush_diff_with(&mut buf, &b, &a, false, true).unwrap();
    let s = String::from_utf8_lossy(&buf);
    for colour in ["\x1b[38;5;9m", "\x1b[38;2;1;2;3m", "\x1b[48;5;12m"] {
        assert!(s.contains(colour), "{colour:?} in {s:?}");
    }
}

/// #1808: once ruse has made its colour decision, crossterm no longer applies NO_COLOR itself, so a
/// colour command it is asked to write is never replaced by an empty SGR (`ESC[m`), whatever the
/// environment says.
#[test]
fn crossterm_colour_output_is_forced_on() {
    use crossterm::style::{SetBackgroundColor, SetForegroundColor};
    let _ = colour_output();
    let mut out = String::new();
    crossterm::Command::write_ansi(&SetForegroundColor(Color::Reset), &mut out).unwrap();
    crossterm::Command::write_ansi(&SetBackgroundColor(Color::Red), &mut out).unwrap();
    assert_eq!(out, "\x1b[39m\x1b[48;5;9m");
}

/// A 20×3 frame showing `text` on its first row.
fn frame_of(text: &str) -> screen::Screen {
    let mut s = screen::Screen::new(20, 3);
    s.put_str(0, 0, text, Color::Reset, false);
    s
}

/// What [`flush_frame`] writes for `cur` with the cursor at `caret`, given what the terminal `shown`.
fn frame_bytes(cur: screen::Screen, caret: Caret, shown: &mut Shown) -> String {
    let mut buf: Vec<u8> = Vec::new();
    flush_frame(&mut buf, cur, caret, shown, false).unwrap();
    String::from_utf8(buf).unwrap()
}

/// #1997: a frame the terminal already shows, cursor included, writes zero bytes. Every idle wake (a
/// language server tick, a `:terminal` tick) repaints, and used to write `MoveTo` + `Show` each time.
#[test]
fn an_idle_frame_writes_nothing_not_even_the_cursor() {
    let mut shown = Shown::new();
    let first = frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    assert!(
        first.contains("hello") && first.ends_with("\x1b[1;3H\x1b[?25h"),
        "{first:?}"
    );
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown),
        ""
    );
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown),
        ""
    );
}

/// #1997: a cursor that moved over an unchanged frame writes the move alone; a hidden cursor is hidden
/// once, then left alone.
#[test]
fn a_moved_or_hidden_cursor_writes_only_the_cursor() {
    let mut shown = Shown::new();
    frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::At(1, 0), &mut shown),
        "\x1b[2;1H\x1b[?25h"
    );
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::Hidden, &mut shown),
        "\x1b[?25l"
    );
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::Hidden, &mut shown),
        ""
    );
    assert_eq!(
        frame_bytes(frame_of("hello"), Caret::At(1, 0), &mut shown),
        "\x1b[2;1H\x1b[?25h"
    );
}

/// #1997: changed cells put the cursor back even where it already was, as the cell flush hides it and
/// leaves it after the last cell written.
#[test]
fn changed_cells_put_the_cursor_back() {
    let mut shown = Shown::new();
    frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    let out = frame_bytes(frame_of("hellO"), Caret::At(0, 2), &mut shown);
    assert!(out.contains('O') && !out.contains("hell"), "{out:?}");
    assert!(out.ends_with("\x1b[1;3H\x1b[?25h"), "{out:?}");
}

/// #1997: a terminal that shows nothing known (after a resume, or a prompt that painted over the editor)
/// gets every cell and the cursor again.
#[test]
fn a_reset_terminal_gets_the_whole_frame_and_the_cursor() {
    let mut shown = Shown::new();
    frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    shown = Shown::new();
    let out = frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    assert!(out.contains("hello"), "{out:?}");
    assert!(out.ends_with("\x1b[1;3H\x1b[?25h"), "{out:?}");
}

/// #1997: a resize repaints every cell, and so the cursor too, though its cell is the same.
#[test]
fn a_resized_frame_puts_the_cursor_back() {
    let mut shown = Shown::new();
    frame_bytes(frame_of("hello"), Caret::At(0, 2), &mut shown);
    let mut wider = screen::Screen::new(30, 3);
    wider.put_str(0, 0, "hello", Color::Reset, false);
    let out = frame_bytes(wider, Caret::At(0, 2), &mut shown);
    assert!(out.contains("hello"), "{out:?}");
    assert!(out.ends_with("\x1b[1;3H\x1b[?25h"), "{out:?}");
}

/// #905: redraw equals repaint. A terminal that shows a full paint of `prev` and then takes the bytes
/// `flush_diff(next, prev)` writes shows exactly `next`, cell by cell (text and style), and so does a
/// full repaint of `next` onto a fresh terminal. The terminal is ruse's own VT emulator
/// ([`crate::vterm::grid::Grid`]), which is property-tested on its own. Frames are built with the
/// painters' API (`put_styled`, `set_bg`), so overlapping wide glyphs (#2054, which this property
/// found), combining marks, transcribed control bytes and every style field are covered. ZWJ emoji
/// sequences are left out: the emulator
/// prints each joined emoji as its own wide glyph (as many terminals do), so it cannot stand for the
/// host there.
#[cfg(unix)]
mod redraw_equals_repaint {
    use super::*;
    use crate::vterm::grid::{ChunkParser, Grid};
    use proptest::prelude::*;

    /// One painter call on a frame.
    #[derive(Clone, Debug)]
    enum Op {
        Put(u16, u16, &'static str, screen::CellStyle),
        Bg(u16, u16, Color),
    }

    const GLYPHS: &[&str] = &[
        "a",
        "Z",
        " ",
        "宽",
        "广",
        "e\u{301}",
        "é",
        "\u{1f600}",
        "\x1b",
        "\t",
        "~",
    ];

    fn colour() -> impl Strategy<Value = Color> {
        prop_oneof![
            Just(Color::Reset),
            Just(Color::Red),
            Just(Color::DarkGrey),
            Just(Color::Blue),
            (0u8..=255).prop_map(Color::AnsiValue),
            (any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(r, g, b)| Color::Rgb { r, g, b }),
        ]
    }

    fn style() -> impl Strategy<Value = screen::CellStyle> {
        (colour(), colour(), any::<[bool; 7]>()).prop_map(|(fg, bg, a)| screen::CellStyle {
            fg,
            bg,
            bold: a[0],
            underline: a[1],
            italic: a[2],
            reverse: a[3],
            dim: a[4],
            blink: a[5],
            conceal: a[6],
        })
    }

    fn op(cols: u16, rows: u16) -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0..rows, 0..cols, proptest::sample::select(GLYPHS), style())
                .prop_map(|(r, c, g, s)| Op::Put(r, c, g, s)),
            1 => (0..rows, 0..cols, colour()).prop_map(|(r, c, bg)| Op::Bg(r, c, bg)),
        ]
    }

    fn frame(cols: u16, rows: u16, ops: &[Op]) -> screen::Screen {
        let mut s = screen::Screen::new(cols, rows);
        for op in ops {
            match op {
                Op::Put(r, c, g, st) => {
                    s.put_styled(*r, *c, g, st);
                }
                Op::Bg(r, c, bg) => s.set_bg(*r, *c, *bg),
            }
        }
        s
    }

    /// `(cols, rows, prev ops, next ops)`, both frames the same size (a resize is a full repaint,
    /// which the repaint half of the property covers).
    fn frames() -> impl Strategy<Value = (u16, u16, Vec<Op>, Vec<Op>)> {
        (1u16..=10, 1u16..=4).prop_flat_map(|(cols, rows)| {
            (
                Just(cols),
                Just(rows),
                proptest::collection::vec(op(cols, rows), 0..24),
                proptest::collection::vec(op(cols, rows), 0..24),
            )
        })
    }

    /// The terminal's colour for a crossterm colour: the named colours are written as 256-colour
    /// indices (`Red` is `38;5;9`), which is what the terminal keeps.
    fn as_written(c: Color) -> Color {
        let i = match c {
            Color::Black => 0,
            Color::DarkRed => 1,
            Color::DarkGreen => 2,
            Color::DarkYellow => 3,
            Color::DarkBlue => 4,
            Color::DarkMagenta => 5,
            Color::DarkCyan => 6,
            Color::Grey => 7,
            Color::DarkGrey => 8,
            Color::Red => 9,
            Color::Green => 10,
            Color::Yellow => 11,
            Color::Blue => 12,
            Color::Magenta => 13,
            Color::Cyan => 14,
            Color::White => 15,
            other => return other,
        };
        Color::AnsiValue(i)
    }

    /// What one cell shows: `None` for the right half of a wide glyph, else its text (a blank is a
    /// space) and style.
    type Shown = Option<(String, screen::CellStyle)>;

    fn shown_by_frame(s: &screen::Screen, row: u16, col: u16) -> Shown {
        let cell = s.cell(row, col);
        let text = match cell.content {
            screen::Content::Continuation => return None,
            screen::Content::Blank => " ".to_string(),
            screen::Content::Cluster(g) => g.to_string(),
        };
        let style = screen::CellStyle {
            fg: as_written(cell.style.fg),
            bg: as_written(cell.style.bg),
            ..cell.style
        };
        Some((text, style))
    }

    fn shown_by_terminal(g: &Grid, row: u16, col: u16) -> Shown {
        g.cell(row, col).map(|(text, style)| {
            let text = if text.is_empty() { " " } else { text };
            (text.to_string(), *style)
        })
    }

    /// Every cell of `g` against `s`; the first difference, if any.
    fn first_difference(g: &Grid, s: &screen::Screen, cols: u16, rows: u16) -> Option<String> {
        (0..rows)
            .flat_map(|r| (0..cols).map(move |c| (r, c)))
            .find_map(|(r, c)| {
                let (want, got) = (shown_by_frame(s, r, c), shown_by_terminal(g, r, c));
                (want != got).then(|| format!("({r},{c}): frame {want:?}, terminal {got:?}"))
            })
    }

    /// The bytes that bring a terminal from `prev` to `next`.
    fn diff_bytes(next: &screen::Screen, prev: &screen::Screen) -> Vec<u8> {
        let mut buf = Vec::new();
        flush_diff_with(&mut buf, next, prev, false, true).unwrap();
        buf
    }

    /// A fresh terminal with `bytes` applied.
    fn replay(cols: u16, rows: u16, bytes: &[u8]) -> Grid {
        let mut g = Grid::new(rows, cols);
        ChunkParser::new().advance(&mut g, bytes);
        g
    }

    /// The bytes of a full repaint of `s` (what the first frame, a resize or a resume writes).
    fn full(s: &screen::Screen) -> Vec<u8> {
        diff_bytes(s, &screen::Screen::new(0, 0))
    }

    proptest! {
        #![proptest_config(crate::test_cases(256))]

        #[test]
        fn redraw_equals_repaint((cols, rows, a, b) in frames()) {
            let (prev, next) = (frame(cols, rows, &a), frame(cols, rows, &b));

            let repainted = replay(cols, rows, &full(&next));
            if let Some(d) = first_difference(&repainted, &next, cols, rows) {
                prop_assert!(false, "a full repaint differs from the frame at {}", d);
            }

            let mut redrawn = replay(cols, rows, &full(&prev));
            let bytes = diff_bytes(&next, &prev);
            ChunkParser::new().advance(&mut redrawn, &bytes);
            if let Some(d) = first_difference(&redrawn, &next, cols, rows) {
                prop_assert!(false, "the redraw differs from the frame at {}", d);
            }

            // The diff touches the cursor only when it writes: it hides it then (the caret is placed
            // after the flush), and an unchanged frame writes nothing at all.
            if bytes.is_empty() {
                prop_assert!(next.diff(&prev).is_empty());
            } else {
                prop_assert!(!redrawn.cursor_visible(), "a redraw leaves the cursor hidden");
            }
        }
    }
}
