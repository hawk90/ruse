//! Diff the frame against the previous one and emit only the changed cells (F-006 #1). Split from `render.rs` (#1386).

use crossterm::cursor;
use crossterm::style::Print;

use super::{io, queue, screen, Caret, Write};

/// Whether the frame carries colour: not when `NO_COLOR` is set and non-empty (<https://no-color.org/>,
/// the test crossterm makes). Read once. ruse drops the colour itself (#1808): crossterm under NO_COLOR
/// writes `ESC[m` (SGR 0) in place of each colour SGR, which also cancels bold, reverse and the rest
/// wherever a coloured face starts, so a Visual selection lost its reverse video. So crossterm's own
/// NO_COLOR handling is turned off (`force_color_output`) and, under NO_COLOR, every cell's colours are
/// `Color::Reset`, which the lazy diff below never needs to write.
pub(crate) fn colour_output() -> bool {
    static COLOUR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *COLOUR.get_or_init(|| {
        crossterm::style::force_color_output(true);
        std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
    })
}

/// What the terminal shows after the last frame: its cells and its cursor. [`Shown::new`] is a terminal
/// that shows nothing known, so the next frame repaints every cell and places the cursor (the first
/// frame, and after a resume or a prompt that painted over the editor).
pub(crate) struct Shown {
    pub(crate) screen: screen::Screen,
    caret: Option<Caret>,
}

impl Shown {
    pub(crate) fn new() -> Shown {
        Shown {
            screen: screen::Screen::new(0, 0),
            caret: None,
        }
    }
}

/// Bring the terminal from what `shown` holds to the frame `cur` with its cursor at `caret`: the changed
/// cells ([`flush_diff`]), then the cursor, then a flush. A frame the terminal already shows writes
/// nothing at all, so an idle wake (a language server or `:terminal` tick) leaves the terminal alone
/// (#1997). The cursor is written again whenever cells were, as the cell flush hides it.
pub(crate) fn flush_frame(
    out: &mut impl Write,
    cur: screen::Screen,
    caret: Caret,
    shown: &mut Shown,
    sync: bool,
) -> io::Result<()> {
    let wrote = flush_diff(out, &cur, &shown.screen, sync)?;
    shown.screen = cur;
    if !wrote && shown.caret == Some(caret) {
        return Ok(());
    }
    caret.emit(out)?;
    shown.caret = Some(caret);
    out.flush()
}

/// Emit only the cells that changed between `cur` and `prev` (F-006 #1). Each changed run is one
/// `MoveTo` then its cells, printed with lazy SGR (colour/reverse) changes; a continuation cell is
/// skipped (the wide glyph to its left already advanced over it). When `sync` is set the whole batch
/// is fenced in DEC synchronized-output (`?2026h`/`l`) so the terminal shows the frame atomically (#3).
/// Under `NO_COLOR` the colours are dropped and the attributes kept (#1808, [`colour_output`]). Returns
/// whether it wrote anything (it hides the cursor when it does).
pub(crate) fn flush_diff(
    out: &mut impl Write,
    cur: &screen::Screen,
    prev: &screen::Screen,
    sync: bool,
) -> io::Result<bool> {
    flush_diff_with(out, cur, prev, sync, colour_output())
}

/// [`flush_diff`] with the colour decision passed in: with `colour` false every cell's colours are
/// written as `Color::Reset`.
pub(crate) fn flush_diff_with(
    out: &mut impl Write,
    cur: &screen::Screen,
    prev: &screen::Screen,
    sync: bool,
    colour: bool,
) -> io::Result<bool> {
    use crossterm::style::{
        Attribute, Color, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    };
    use screen::CellStyle;

    let runs = cur.diff(prev);
    if runs.is_empty() {
        return Ok(false); // nothing changed — no full-screen redraw
    }
    queue!(out, cursor::Hide)?;
    if sync {
        out.write_all(b"\x1b[?2026h")?;
    }
    // Track the currently-emitted style; emit an SGR only when a field changes (lazy, like the original).
    let mut style = CellStyle::default();
    queue!(
        out,
        ResetColor,
        SetAttribute(Attribute::Reset) // clears every attribute to a known baseline
    )?;
    for (row, start, cells) in runs {
        queue!(out, cursor::MoveTo(start, row))?;
        for cell in &cells {
            let text: &str = match &cell.content {
                screen::Content::Continuation => continue, // covered by the wide glyph on the left
                screen::Content::Blank => " ",
                screen::Content::Cluster(s) => s,
            };
            let s = &if colour {
                cell.style
            } else {
                CellStyle {
                    fg: Color::Reset,
                    bg: Color::Reset,
                    ..cell.style
                }
            };
            // Attributes: if any boolean toggled OFF, `Attribute::Reset` is the only portable way back, so
            // reset then re-assert the ones still on (also re-emit colours, which Reset clears).
            let attrs_off = (style.bold && !s.bold)
                || (style.underline && !s.underline)
                || (style.italic && !s.italic)
                || (style.reverse && !s.reverse)
                || (style.dim && !s.dim)
                || (style.blink && !s.blink)
                || (style.conceal && !s.conceal);
            if attrs_off {
                queue!(out, SetAttribute(Attribute::Reset))?;
                style = CellStyle::default();
            }
            if s.bold && !style.bold {
                queue!(out, SetAttribute(Attribute::Bold))?;
            }
            if s.underline && !style.underline {
                queue!(out, SetAttribute(Attribute::Underlined))?;
            }
            if s.italic && !style.italic {
                queue!(out, SetAttribute(Attribute::Italic))?;
            }
            if s.reverse && !style.reverse {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            // SGR 2, 5 and 8 from a terminal grid (#1844), passed on as nvim's TUI does.
            if s.dim && !style.dim {
                queue!(out, SetAttribute(Attribute::Dim))?;
            }
            if s.blink && !style.blink {
                queue!(out, SetAttribute(Attribute::SlowBlink))?;
            }
            if s.conceal && !style.conceal {
                queue!(out, SetAttribute(Attribute::Hidden))?;
            }
            if s.fg != style.fg {
                queue!(out, SetForegroundColor(s.fg))?;
            }
            if s.bg != style.bg {
                queue!(out, SetBackgroundColor(s.bg))?;
            }
            style = *s;
            queue!(out, Print(text))?;
        }
    }
    queue!(out, SetAttribute(Attribute::Reset), ResetColor)?;
    if sync {
        out.write_all(b"\x1b[?2026l")?;
    }
    Ok(true)
}
