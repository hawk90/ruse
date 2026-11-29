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
