//! The diff flush and the synchronized-output fence. Split from `render.rs` (#1386).

use super::*;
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
