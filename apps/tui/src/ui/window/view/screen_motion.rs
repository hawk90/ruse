//! The screen-line motions (`gj`, `gk`, `g0`, `g^`, `gm`, `g$`) and the cursor's columns in a window,
//! as nvim v0.12.6 counts them over screen rows. Split from `window_view.rs` (#2153).

use super::{PaneText, ScreenMotion, WinView};
use crate::ui::line_layout::{self, LineLayout};
use crate::ui::window::folds::Fold;

/// nvim's `curs_columns` horizontal part for an unwrapped window: the `leftcol` that keeps the cursor's
/// cells `'sidescrolloff'` inside the window, scrolling by at least `'sidescroll'` columns, or putting the
/// cursor in the middle when it is far off (or `'sidescroll'` is 0).
pub(crate) fn follow_leftcol(win: &WinView, start: usize, end: usize, cursor_vcol: usize) -> usize {
    let w = win.width as isize;
    let siso = win.sidescrolloff.min(win.width.saturating_sub(1) / 2) as isize;
    let leftcol = win.leftcol as isize;
    let off_left = start as isize - leftcol - siso;
    let off_right = end as isize - (leftcol + w - siso) + 1;
    if off_left >= 0 && off_right <= 0 {
        return win.leftcol;
    }
    let mut diff = if off_left < 0 { -off_left } else { off_right };
    let new = if win.sidescroll == 0 || diff >= w / 2 || off_right >= off_left {
        cursor_vcol as isize - w / 2
    } else {
        diff = diff.max(win.sidescroll as isize);
        if off_left < 0 {
            leftcol - diff
        } else {
            leftcol + diff
        }
    };
    usize::try_from(new.max(0)).unwrap_or(0)
}

/// The cursor's place on a laid-out line: its virtual column, and the first and last cells of the char
/// it is on (nvim's `getvvcol`).
pub(crate) fn cursor_cols(
    l: &LineLayout<'_>,
    line_byte: usize,
    tab_end: bool,
) -> (usize, usize, usize) {
    let v = l.cursor_vcol(line_byte, tab_end);
    match l.char_index(line_byte) {
        Some(i) => {
            let c = l.chars[i];
            (c.vcol + c.head, c.vcol + c.size.max(1) - 1, v)
        }
        None => (v, v, v),
    }
}

/// [`cursor_cols`] for the cursor on line byte `byte` of `text`'s line `l`, without laying the line
/// out when it is plain printable ASCII up to the cursor (one cell per byte, which no wrap rule changes
/// without 'showbreak' / 'breakindent' / 'linebreak'): a cursor at the end of a huge line costs a byte
/// scan, not a layout.
pub(crate) fn cursor_place(
    win: &WinView,
    text: PaneText<'_>,
    l: usize,
    byte: usize,
    tab_end: bool,
) -> (usize, usize, usize) {
    let s = text.start(l);
    let plain = |b: &u8| (0x20..0x7f).contains(b);
    let simple = !win.linebreak && win.showbreak.is_empty() && win.breakindent.is_none();
    if simple
        && text
            .bytes
            .get(s..s + byte)
            .is_some_and(|p| p.iter().all(plain))
        && text
            .bytes
            .get(s + byte)
            .is_none_or(|b| *b == b'\n' || plain(b))
    {
        return (byte, byte, byte);
    }
    let lay = line_layout::cursor_layout(text.line_upto(l, byte + 64), &win.layout(), byte);
    cursor_cols(&lay, byte, tab_end)
}

/// Where a screen-line motion lands: the line, the byte in it, whether the motion is inclusive, and the
/// wanted column nvim keeps after it (`gj` / `gk` keep theirs, `usize::MAX` sticks to the row's end).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Landing {
    pub line: usize,
    pub byte: usize,
    pub inclusive: bool,
    pub want: Option<usize>,
}

/// A resolved screen-line motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resolved {
    /// Without `'wrap'` `gj` / `gk` are `j` / `k` (linewise under an operator).
    Lines { down: bool },
    /// The motion lands here; `complete` is false when it stopped early at the buffer's end (nvim moves
    /// that far and beeps, and an operator is cancelled).
    At { landing: Landing, complete: bool },
    /// Nothing to move to (nvim beeps).
    Fail,
}

/// nvim's `coladvance(wcol)` on `layout`: the line byte of the char holding virtual column `wcol` (the
/// last char past the end; 0 on an empty line).
pub(crate) fn coladvance(l: &LineLayout<'_>, wcol: usize, one_more: bool) -> usize {
    if one_more && wcol >= l.total {
        // Visual mode may stop past the last char, on the line's end.
        return l.chars.last().map_or(0, |c| c.byte + c.len);
    }
    l.char_at_vcol(wcol).map_or(0, |i| l.chars[i].byte)
}

/// Resolve a screen-line motion from the cursor at `(line, line_byte)` with `curswant` (the core's
/// wanted column; `usize::MAX` after `$`), `count` times, in a window `win` with closed `folds`. `None`
/// when it fails (nvim beeps): `gj` on the last screen row of the buffer, `gk` on the first.
#[allow(clippy::too_many_arguments)]
pub(crate) fn screen_motion(
    text: PaneText<'_>,
    win: &WinView,
    folds: &[Fold],
    line: usize,
    line_byte: usize,
    curswant: usize,
    motion: ScreenMotion,
    count: usize,
    one_more: bool,
) -> Resolved {
    let count = count.max(1);
    let cur_line = text.line(line);
    let lay = win.lay(cur_line);
    let virtcol = lay.cursor_vcol(line_byte, false);
    let rows = win.widths();
    let (width1, width2) = (rows.first, rows.rest);
    match motion {
        ScreenMotion::Down | ScreenMotion::Up if !win.wrap => Resolved::Lines {
            down: motion == ScreenMotion::Down,
        },
        ScreenMotion::Down | ScreenMotion::Up => {
            let down = motion == ScreenMotion::Down;
            screengo(
                text, win, folds, line, virtcol, curswant, down, count, one_more,
            )
        }
        ScreenMotion::Start | ScreenMotion::FirstNonBlank | ScreenMotion::Middle => {
            let mut i = if win.wrap {
                if virtcol >= width1 {
                    (virtcol - width1) / width2 * width2 + width1
                } else {
                    0
                }
            } else {
                win.leftcol
            };
            if motion == ScreenMotion::Middle {
                // The middle of the row the cursor is on: a later row is wider under 'cpoptions' `n`.
                i += if win.wrap && i > 0 {
                    width2 / 2
                } else {
                    win.width / 2
                };
            }
            let mut byte = coladvance(&lay, i, false);
            if motion == ScreenMotion::FirstNonBlank {
                let b = cur_line;
                while matches!(b.get(byte), Some(b' ' | b'\t')) && byte + 1 < b.len() {
                    byte += 1;
                }
            }
            at(Landing {
                line,
                byte,
                inclusive: false,
                want: None,
            })
        }
        ScreenMotion::End => {
            if win.wrap {
                if count > 1 {
                    let dist = count - 1;
                    return match screengo(
                        text,
                        win,
                        folds,
                        line,
                        virtcol,
                        usize::MAX,
                        true,
                        dist,
                        false,
                    ) {
                        Resolved::At {
                            mut landing,
                            complete: true,
                        } => {
                            landing.inclusive = true;
                            at(landing)
                        }
                        _ => Resolved::Fail,
                    };
                }
                let mut i = width1 - 1;
                if virtcol >= width1 {
                    i += ((virtcol - width1) / width2 + 1) * width2;
                }
                let mut byte = coladvance(&lay, i, false);
                // A char split at the row's end belongs to the next row: stay on this one.
                if let Some(ci) = lay.char_index(byte) {
                    let c = lay.chars[ci];
                    if byte > 0 && c.vcol + c.head > i && ci > 0 {
                        byte = lay.chars[ci - 1].byte;
                    }
                }
                at(Landing {
                    line,
                    byte,
                    inclusive: true,
                    want: Some(usize::MAX),
                })
            } else {
                let line = if count > 1 {
                    crate::ui::window::folds::line_down(
                        folds,
                        line,
                        count - 1,
                        text.line_count() - 1,
                    )
                    .unwrap_or(line)
                } else {
                    line
                };
                let lay = win.lay(text.line(line));
                let i = win.leftcol + win.width - 1;
                let mut byte = coladvance(&lay, i, false);
                if let Some(ci) = lay.char_index(byte) {
                    let c = lay.chars[ci];
                    if ci > 0
                        && c.size > 1
                        && !c.is_tab
                        && c.vcol + c.size > win.leftcol + win.width
                    {
                        byte = lay.chars[ci - 1].byte;
                    }
                }
                at(Landing {
                    line,
                    byte,
                    inclusive: true,
                    want: None,
                })
            }
        }
        // `H` / `M` / `L` resolve a viewport line, not a screen row: the session does (#1577).
        ScreenMotion::ViewHigh | ScreenMotion::ViewMiddle | ScreenMotion::ViewLow => Resolved::Fail,
    }
}

fn at(landing: Landing) -> Resolved {
    Resolved::At {
        landing,
        complete: true,
    }
}

/// The line's virtual width rounded up to its last screen row (nvim's `n` in `nv_screengo`).
fn row_span(linelen: usize, width1: usize, width2: usize) -> usize {
    if linelen > width1 {
        ((linelen - width1 - 1) / width2 + 1) * width2 + width1
    } else {
        width1
    }
}

/// nvim's `nv_screengo`: `gj` / `gk` `dist` screen rows, keeping the wanted column within the row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn screengo(
    text: PaneText<'_>,
    win: &WinView,
    folds: &[Fold],
    line: usize,
    virtcol: usize,
    curswant: usize,
    down: bool,
    dist: usize,
    one_more: bool,
) -> Resolved {
    let last = text.line_count() - 1;
    let rows = win.widths();
    let (width1, width2) = (rows.first, rows.rest);
    let linetabsize = |l: usize| win.lay(text.line(l)).total;
    let mut line = line;
    let mut linelen = linetabsize(line);
    let atend = curswant == usize::MAX;
    // nvim's `want` is signed: under 'cpoptions' `n` (`width1 < width2`) a step can take it below 0, which
    // the landing clips to column 0.
    let as_i = |n: usize| isize::try_from(n).unwrap_or(isize::MAX);
    let (w1, w2) = (as_i(width1), as_i(width2));
    let mut want: isize = if atend {
        let mut w = w1 - 1;
        if as_i(virtcol) > w {
            w += ((as_i(virtcol) - w - 1) / w2 + 1) * w2;
        }
        w
    } else {
        as_i(curswant.min(row_span(linelen, width1, width2) - 1))
    };
    let folded = |l: usize| crate::ui::window::folds::closed_range(folds, l).is_some();
    let mut moved = false;
    let mut complete = true;
    for _ in 0..dist {
        if down {
            let n = as_i(row_span(linelen, width1, width2));
            if want + w2 < n && !folded(line) {
                want += w2;
            } else {
                let Some(next) = crate::ui::window::folds::line_down(folds, line, 1, last)
                    .filter(|&n| n != line)
                else {
                    complete = false;
                    break;
                };
                line = next;
                want %= w2;
                // Below the number column (width1 < width2 under 'cpoptions' `n`): clipped to column 0.
                if want >= w1 {
                    want -= w2;
                }
                linelen = linetabsize(line);
            }
        } else if want >= w1 && !folded(line) {
            want -= w2;
        } else {
            let Some(prev) = crate::ui::window::folds::line_up(folds, line, 1) else {
                complete = false;
                break;
            };
            line = prev;
            linelen = linetabsize(line);
            if linelen > width1 {
                want += as_i(((linelen - width1 - 1) / width2 + 1) * width2);
            }
        }
        moved = true;
    }
    if !moved {
        return Resolved::Fail;
    }
    let want = usize::try_from(want).unwrap_or(0);
    let lay = win.lay(text.line(line));
    let mut byte = coladvance(&lay, want, one_more);
    // Landing on a char split at the end of the row above: nvim steps back one when the wanted column
    // is past the middle of that row.
    if let Some(ci) = lay.char_index(byte).filter(|_| byte > 0) {
        let c = lay.chars[ci];
        let mut vc = c.vcol + c.head;
        if vc > width1 && !win.showbreak.is_empty() {
            vc -= line_layout::str_width(&win.showbreak);
        }
        let past_half = if want < width1 {
            want > width1 / 2
        } else {
            (want - width1) % width2 > width2 / 2
        };
        if vc > want && past_half && ci > 0 {
            byte = lay.chars[ci - 1].byte;
        }
    }
    Resolved::At {
        landing: Landing {
            line,
            byte,
            inclusive: atend,
            want: Some(if atend { usize::MAX } else { want }),
        },
        complete,
    }
}
