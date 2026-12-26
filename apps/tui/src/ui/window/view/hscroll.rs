//! Horizontal scroll (`zh`, `zl`, `zH`, `zL`, `zs`, `ze`) for a window that does not wrap. Split from `window_view.rs` (#2153).

use super::{cursor_cols, WinView};
use crate::ui::line_layout::LineLayout;

/// A horizontal scroll command (`:help scroll-horizontal`), for a window that does not wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HScroll {
    /// `zh` / `z<Left>`: the view `n` columns right (the text moves right).
    Left(usize),
    /// `zl` / `z<Right>`: the view `n` columns left.
    Right(usize),
    /// `zs`: the cursor's column first.
    CursorFirst,
    /// `ze`: the cursor's column last.
    CursorLast,
}

/// nvim's `nv_zet` horizontal commands and `leftcol_changed` on the cursor's laid-out line: the new
/// `leftcol`, and the line byte the cursor moves to when the scroll left it outside the window
/// (`'sidescrolloff'` inside). `None` with `'wrap'` on, where they do nothing.
pub(crate) fn hscroll(
    win: &WinView,
    lay: &LineLayout<'_>,
    line_byte: usize,
    tab_end: bool,
    folded: bool,
    cmd: HScroll,
) -> Option<(usize, Option<usize>)> {
    if win.wrap {
        return None;
    }
    let siso = win.sidescrolloff;
    let (start, end, _) = cursor_cols(lay, line_byte, tab_end);
    let leftcol = match cmd {
        HScroll::Left(n) => win.leftcol.saturating_sub(n),
        HScroll::Right(n) => win.leftcol.saturating_add(n),
        HScroll::CursorFirst => {
            let col = if folded { 0 } else { start };
            return Some((col.saturating_sub(siso), None));
        }
        HScroll::CursorLast => {
            let col = if folded { 0 } else { end };
            let n = win.width;
            return Some((
                if col + siso < n {
                    0
                } else {
                    col + siso - n + 1
                },
                None,
            ));
        }
    };
    // `leftcol_changed`: bring the cursor back inside the window, 'sidescrolloff' from its edges.
    let lastcol = (leftcol + win.width).saturating_sub(1);
    let virtcol = lay.cursor_vcol(line_byte, tab_end);
    let coladv = |wcol: usize| lay.char_at_vcol(wcol).map_or(0, |i| lay.chars[i].byte);
    let mut byte = line_byte;
    let mut moved = false;
    if virtcol > lastcol.saturating_sub(siso) {
        byte = coladv(lastcol.saturating_sub(siso));
        moved = true;
    } else if virtcol < leftcol + siso {
        byte = coladv(leftcol + siso);
        moved = true;
    }
    let (s, e, _) = cursor_cols(lay, byte, tab_end);
    let mut leftcol = leftcol;
    if e > lastcol {
        byte = coladv(s.saturating_sub(1));
        moved = true;
    } else if s < leftcol {
        let next = coladv(e + 1);
        if next == byte {
            leftcol = s; // no char after it: scroll back to show it instead
        } else {
            byte = next;
            moved = true;
        }
    }
    Some((leftcol, moved.then_some(byte)))
}
