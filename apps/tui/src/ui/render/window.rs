//! Painting one window: its text, the gutter, and the cursorline and colorcolumn overlays. Split from `render.rs` (#1386).

use super::{
    collect_image, graphics, highlight, paint_grid, paint_image_cells, paint_image_fault,
    paint_overlay, paint_virt_block, screen, Mode, PaneText, Rect, TermViews, WinView, Workspace,
};

/// What one window paints (F-006; wrap, gutter and `'list'` #615, #616).
pub(crate) struct PaneInput<'a> {
    pub text: PaneText<'a>,
    pub win: &'a WinView,
    /// The syntax FACE per byte (fg + bold/italic; an unstyled byte ⇒ default) — F-031 slice 0.
    pub byte_style: &'a FaceMap,
    pub top: usize,
    /// The Visual selection (reverse video), charwise/linewise or blockwise rows.
    pub sel: Option<(usize, usize)>,
    pub block: Option<&'a [(usize, usize)]>,
    /// The search / `:s///c` matches, also in reverse video.
    pub hl: &'a [(usize, usize)],
    /// The active snippet's tabstops (#2359), sorted and disjoint, in reverse video as the selection is.
    pub snippet: &'a [(usize, usize)],
    /// The diagnostic ranges (F-014), underlined.
    pub underline: &'a [(usize, usize)],
    /// Byte ranges HIDDEN from layout except on `caret_line` (F-031 reveal-at-point), with the text painted
    /// in their place.
    pub conceal: &'a [(usize, usize, Option<&'a str>)],
    /// The line conceal reveals: the caret's, in the focused window only (`None` elsewhere, #1003).
    pub caret_line: Option<usize>,
    /// This window's cursor line, which `'relativenumber'` counts from.
    pub cursor_line: usize,
    /// Virtual blocks (image placeholders) below lines (F-031 slice 3a).
    pub virt: &'a [highlight::VirtLine],
    pub folds: &'a [crate::ui::window::folds::Fold],
    /// The same folds indexed for the per-line questions (#841).
    pub fold_index: &'a crate::ui::window::folds::FoldIndex,
    /// `(line, sign text, colour)` for the sign column (#616): the diagnostics' `E`/`W`/`I`/`H`.
    pub signs: &'a [(usize, char, crossterm::style::Color)],
    /// The window is in Visual mode: `'cursorline'` leaves the text alone then (nvim).
    pub visual: bool,
    pub graphics_on: bool,
    pub image_info: &'a std::collections::HashMap<String, crate::ui::image::files::ImageProbe>,
    /// An overlay virtual text over the start of a line: a terminal's exit notice in Terminal-Normal
    /// (#1834).
    pub overlay: Option<(usize, &'a str)>,
}

/// The colour nvim's `NonText` / `Whitespace` / `LineNr` groups get here.
const DIM: crossterm::style::Color = crossterm::style::Color::DarkGrey;
/// The background of nvim's `CursorLine` / `CursorColumn` (its default `NvimDarkGrey3`) and
/// `ColorColumn` (`NvimDarkGrey4`), as the nearest 256-colour cells (#616).
pub(super) const CURSORLINE_BG: crossterm::style::Color = crossterm::style::Color::AnsiValue(236);
pub(super) const COLORCOLUMN_BG: crossterm::style::Color = crossterm::style::Color::AnsiValue(239);

/// The frame overlays of one painted line (#616): its screen rows, which of its own rows they are,
/// and its laid-out rows.
struct LineRows {
    line: usize,
    /// The first screen row and how many show.
    srow: u16,
    shown: usize,
    /// The line's own row the first shown one is (the rows `skip` leaves out above).
    skip: usize,
    /// The line's rows when laid out (1 for a closed fold).
    rows: usize,
    fold: bool,
}

/// Paint the `'cursorline'`, `'cursorcolumn'` and `'colorcolumn'` backgrounds and the `CursorLineNr`
/// gutter of one line, as nvim v0.12.6 places them: the columns are virtual columns, so a wrapped line
/// shows them on the row holding that column and nowhere past its last row.
fn paint_line_overlays(cur: &mut screen::Screen, rect: Rect, p: &PaneInput<'_>, lr: &LineRows) {
    let win = p.win;
    let gutter = u16::try_from(win.gutter()).unwrap_or(u16::MAX).min(rect.w);
    let (tx, x1) = (rect.x + gutter, rect.x + rect.w);
    let tw = usize::from(rect.w - gutter);
    let leftcol = if win.wrap { 0 } else { win.leftcol };
    let cursor_vcol = win.cursor.map_or(0, |(_, v)| v);
    let is_cursor_line = p.fold_index.snap_out(p.cursor_line) == lr.line;
    let rows = win.widths();
    // Where the text of the line's row `r` starts: a later row in the number column under 'cpoptions' `n`.
    let row_x = |r: usize| {
        rect.x
            + u16::try_from(win.row_gutter(r))
                .unwrap_or(u16::MAX)
                .min(rect.w)
    };
    // The screen cell of virtual column `v` on this line, if it shows.
    let cell = |v: usize| -> Option<(u16, u16)> {
        let (r, c) = if win.wrap {
            rows.place(v)
        } else if v >= leftcol && v - leftcol < tw {
            (0, v - leftcol)
        } else {
            return None;
        };
        (r >= lr.skip && r < lr.rows && r - lr.skip < lr.shown)
            .then(|| (lr.srow + (r - lr.skip) as u16, row_x(r) + c as u16))
            .filter(|&(_, x)| x < x1)
    };
    if let (Some(o), true) = (win.cursorline, is_cursor_line) {
        let crow = if lr.fold || !win.wrap {
            0
        } else {
            rows.row(cursor_vcol).saturating_sub(lr.skip)
        };
        if !p.visual && (o.line || o.screenline) {
            for r in 0..lr.shown {
                if o.line || r == crow {
                    let x0 = if lr.fold { tx } else { row_x(r + lr.skip) };
                    for x in x0..x1 {
                        cur.set_bg(lr.srow + r as u16, x, CURSORLINE_BG);
                    }
                }
            }
        }
        if o.number && win.num_w > 0 {
            let x0 = rect.x + (win.fold_w + win.sign_w) as u16;
            for r in 0..lr.shown {
                // The number's row, or every row of the line with `line`; not a later row whose number
                // column holds text ('cpoptions' `n`).
                let text_there = r + lr.skip > 0 && row_x(r + lr.skip) < tx;
                if (o.line || r + lr.skip == 0) && !win.signs_in_number && !text_there {
                    for x in x0..(x0 + win.num_w as u16).min(x1) {
                        cur.set_bold(lr.srow + r as u16, x);
                    }
                }
            }
        }
    }
    if win.cursorcolumn && !is_cursor_line && !lr.fold {
        if let Some((y, x)) = cell(cursor_vcol) {
            cur.set_bg(y, x, CURSORLINE_BG);
        }
    }
    for &v in &win.colorcolumns {
        if let Some((y, x)) = cell(v) {
            cur.set_bg(y, x, COLORCOLUMN_BG);
        }
    }
}

/// What [`paint_window`] works out once for the whole window: the text area's columns, the layout options
/// and the `'fillchars'` `lastline` text.
struct WinGeom<'a> {
    /// The text area's first column and the window's right edge.
    tx: u16,
    /// The gutter's cells (`tx` less the window's first column).
    gutter: u16,
    x1: u16,
    /// The text area's width in cells.
    tw: usize,
    /// The first virtual column shown (0 with `'wrap'`).
    leftcol: usize,
    lay_opts: crate::ui::line_layout::Layout<'a>,
    lastline: String,
}

impl WinGeom<'_> {
    /// The first column of a wrapped line's row `r`: the text area's, or a later row's in the number column
    /// under `'cpoptions'` `n` (#2573), never left of the window.
    fn row_x(&self, win: &WinView, r: usize) -> u16 {
        let back = u16::try_from(win.gutter() - win.row_gutter(r)).unwrap_or(0);
        self.tx.saturating_sub(back).max(self.tx - self.gutter)
    }
}

/// What the row loop of [`paint_window`] carries from one line to the next.
struct RowCursor {
    /// The window row the next line paints at.
    row: u16,
    /// The buffer line painted next.
    line: usize,
    /// No line painted yet: the first one starts `win.skip` rows in and always paints.
    first: bool,
    /// A last line that did not fit ended the loop (no `eob` filler then).
    cut: bool,
}

/// One buffer line as the row loop hands it to a row painter.
struct LineAt<'a> {
    line: usize,
    /// The screen row it starts at.
    srow: u16,
    /// The byte where it starts.
    ls: usize,
    /// Its own rows above the window (`win.skip` on the first line).
    skip: usize,
    /// The virtual column past which nothing shows.
    max_vcol: usize,
    /// Its bytes, up to what the window can show.
    text: &'a [u8],
}

/// Whether the row loop goes on after a line.
enum Step {
    Next,
    /// A last line that did not fit was painted as `'display'` says: the window is full.
    Stop,
}

/// Paint one window into its `rect`: from line `top`, each line laid out by [`line_layout`] (soft wrap,
/// `'showbreak'`, `'breakindent'`, `'linebreak'`, `'list'`, or the columns from `leftcol` without
/// `'wrap'`), behind the sign and number columns. A closed fold's start row shows its summary; a last line
/// that does not fit shows as `'display'` says. One GRAPHEME CLUSTER per cell at its display width.
pub(crate) fn paint_window(
    cur: &mut screen::Screen,
    rect: Rect,
    p: &PaneInput<'_>,
    out_images: &mut Vec<graphics::ImageBlock>,
) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    let win = p.win;
    let gutter = u16::try_from(win.gutter()).unwrap_or(u16::MAX).min(rect.w);
    let mut buf = [0u8; 4];
    let lastline: &str = win.fill.lastline.encode_utf8(&mut buf);
    let g = WinGeom {
        tx: rect.x + gutter,
        gutter,
        x1: rect.x + rect.w,
        tw: usize::from(rect.w - gutter),
        leftcol: if win.wrap { 0 } else { win.leftcol },
        lay_opts: win.layout(),
        lastline: lastline.to_string(),
    };
    let count = p.text.line_count();
    let mut at = RowCursor {
        row: 0,
        line: p.top,
        first: true,
        cut: false,
    };
    while at.row < rect.h && at.line < count {
        if p.fold_index.hidden(at.line) {
            at.line += 1;
            continue;
        }
        // Only what the window can show is laid out (a huge line costs its visible rows).
        let skip = if at.first { win.skip } else { 0 };
        let max_vcol = if win.wrap {
            win.widths().start(skip + usize::from(rect.h - at.row) + 1)
        } else {
            g.leftcol + g.tw + 1
        };
        let ln = LineAt {
            line: at.line,
            srow: rect.y + at.row,
            ls: p.text.start(at.line),
            skip,
            max_vcol,
            text: p.text.line_upto(at.line, PaneText::bytes_for(max_vcol)),
        };
        if let Some(fold) = p.fold_index.closed_starting_at(at.line) {
            paint_fold_row(cur, rect, p, &g, fold, &ln);
            at.row += 1;
        } else {
            let step = paint_text_line(cur, rect, p, &g, &mut at, &ln);
            // An overlay sits on the line's first screen cell, when the window shows it (#1834).
            if let Some((_, text)) = p.overlay.filter(|&(l, _)| l == ln.line) {
                if ln.skip == 0 && g.leftcol == 0 {
                    paint_overlay(cur, ln.srow, g.tx, g.x1, text);
                }
            }
            if let Step::Stop = step {
                break;
            }
        }
        at.first = false;
        paint_virt_below(cur, rect, p, &mut at, out_images);
        at.line += 1;
    }
    // The rows after the buffer's last line show 'fillchars' `eob` in their first column.
    if !at.cut && at.line >= count {
        let mut eb = [0u8; 4];
        let eob: &str = win.fill.eob.encode_utf8(&mut eb);
        for r in at.row..rect.h {
            cur.put(rect.y + r, rect.x, eob, DIM, false);
        }
    }
    paint_skip_marker(cur, rect, &g, win);
}

/// A window that starts inside its top line (`skip` rows of it left out: a line taller than the window
/// under the cursor, or `'smoothscroll'`) marks its first row as nvim v0.13.0 does, `'smoothscroll'` or
/// not (`wlv_put_linebuf`, #2103): `'list'` with a `precedes` char shows it at the text's first cell, after
/// any `'showbreak'` (the `lcs_prec_todo` case of `win_line`); else, with no `'showbreak'`, `<<<` goes over the row's first three
/// cells, after the line number's digits under `'number'` + `'relativenumber'` (`123<<<xt`).
fn paint_skip_marker(cur: &mut screen::Screen, rect: Rect, g: &WinGeom<'_>, win: &WinView) {
    if win.skip == 0 || !win.wrap {
        return;
    }
    if let Some(ch) = win.list.as_ref().and_then(|lc| lc.precedes) {
        // On the first text cell, after the `'showbreak'` the row starts with (`>><r the lazy d`). Over a
        // wide glyph its other half becomes `<` (nvim's `MB_FILLER_CHAR`: `<<字漢字`).
        // The row shown first is a later row of its line: in the number column under 'cpoptions' `n`.
        let x = g.row_x(win, 1).saturating_add(
            u16::try_from(crate::ui::line_layout::str_width(&win.showbreak)).unwrap_or(u16::MAX),
        );
        if x >= g.x1 {
            return;
        }
        let wide = matches!(&cur.cell(rect.y, x).content,
            screen::Content::Cluster(c) if screen::cluster_width(c) == 2);
        let mut buf = [0u8; 4];
        cur.put(rect.y, x, ch.encode_utf8(&mut buf), DIM, false);
        if wide && x + 1 < g.x1 {
            cur.put(rect.y, x + 1, "<", DIM, false);
        }
        return;
    }
    // The profile's chrome may leave `<<<` out (the Emacs profile, #2571); a `precedes` set is drawn above.
    if !win.showbreak.is_empty() || !win.skip_marker {
        return;
    }
    let digit = |cur: &screen::Screen, x: u16| {
        matches!(&cur.cell(rect.y, x).content,
            screen::Content::Cluster(d) if d.len() == 1 && d.as_bytes()[0].is_ascii_digit())
    };
    let mut x = rect.x;
    while win.number && win.relativenumber && x < g.x1 && digit(cur, x) {
        x += 1;
    }
    for k in x..g.x1.min(x.saturating_add(3)) {
        cur.put(rect.y, k, "<", DIM, false);
    }
}

/// A closed fold's start row: its one-line summary in place of the text, then 'fillchars' `fold`.
fn paint_fold_row(
    cur: &mut screen::Screen,
    rect: Rect,
    p: &PaneInput<'_>,
    g: &WinGeom<'_>,
    fold: &crate::ui::window::folds::Fold,
    ln: &LineAt<'_>,
) {
    use unicode_segmentation::UnicodeSegmentation;
    let (srow, x1) = (ln.srow, g.x1);
    paint_gutter(cur, rect, srow, ln.line, 0, p);
    let mut c = g.tx;
    for gph in
        crate::ui::window::folds::summary(fold, &String::from_utf8_lossy(ln.text)).graphemes(true)
    {
        if c >= x1 {
            break;
        }
        // A wide glyph with too few cells left shows `>` in them, as nvim's fold line does (#834).
        if c + crate::screen::cluster_width(gph) > x1 {
            c = cur.put(srow, c, ">", DIM, false);
            break;
        }
        c = cur.put(srow, c, gph, DIM, false);
    }
    // 'fillchars' `fold` fills the rest of the row.
    let mut fb = [0u8; 4];
    let fill: &str = p.win.fill.fold.encode_utf8(&mut fb);
    while c < x1 {
        c = cur.put(srow, c, fill, DIM, false);
    }
    paint_line_overlays(
        cur,
        rect,
        p,
        &LineRows {
            line: ln.line,
            srow,
            shown: 1,
            skip: 0,
            rows: 1,
            fold: true,
        },
    );
}

/// A text line: laid out (concealed but on the caret's line), its gutter, cells, `'listchars'` edges and
/// overlays, then `at.row` moved past its rows. A last line that does not fit shows as `'display'` says,
/// sets `at.cut` and stops the loop.
fn paint_text_line(
    cur: &mut screen::Screen,
    rect: Rect,
    p: &PaneInput<'_>,
    g: &WinGeom<'_>,
    at: &mut RowCursor,
    ln: &LineAt<'_>,
) -> Step {
    use crate::ui::window::view::LastLine;
    let win = p.win;
    let (srow, ls, skip, text, tw) = (ln.srow, ln.ls, ln.skip, ln.text, g.tw);
    // F-031 conceal: hidden on every line but the caret's, which is revealed so its markup stays
    // editable.
    let conceal: Vec<(usize, usize, Option<&str>)> = if Some(ln.line) == p.caret_line {
        Vec::new()
    } else {
        p.conceal
            .iter()
            .filter(|&&(s, e, _)| s >= ls && s < ls + text.len().max(1) && e > s)
            .map(|&(s, e, v)| (s - ls, (e - ls).min(text.len()), v))
            .collect()
    };
    // The rows above the window (`skip`) or the columns left of it are counted, not laid out.
    let min_vcol = if win.wrap {
        win.widths().start(skip)
    } else {
        g.leftcol
    };
    let lay = crate::ui::line_layout::layout_from(
        text,
        &g.lay_opts,
        &conceal,
        min_vcol,
        ln.max_vcol,
        usize::MAX,
    );
    let rows = lay.rows.saturating_sub(skip).max(1);
    let avail = usize::from(rect.h - at.row);
    // The first line always paints; a later one that does not fit shows as 'display' says.
    let partial = rows > avail && !at.first;
    if partial && win.lastline == LastLine::AtRows {
        for r in 0..avail {
            cur.put(srow + r as u16, g.tx, &g.lastline, DIM, false);
        }
        at.cut = true;
        return Step::Stop;
    }
    let shown = rows.min(avail);
    for r in 0..shown {
        paint_gutter(cur, rect, srow + r as u16, ln.line, r + skip, p);
    }
    let truncate_row = (partial && win.lastline == LastLine::Truncate).then_some(shown - 1);
    paint_cells(cur, p, g, &lay, ln, shown, truncate_row);
    if !win.wrap {
        paint_list_edges(cur, p, g, &lay, srow);
    }
    paint_line_overlays(
        cur,
        rect,
        p,
        &LineRows {
            line: ln.line,
            srow,
            shown,
            skip,
            rows: lay.rows,
            fold: false,
        },
    );
    if partial {
        let last = srow + (shown - 1) as u16;
        match win.lastline {
            LastLine::Plain => {}
            LastLine::Lastline => {
                for k in 0..3.min(tw) {
                    cur.put(last, g.x1 - 1 - k as u16, &g.lastline, DIM, false);
                }
            }
            LastLine::AtRows | LastLine::Truncate => {
                for k in 0..3.min(tw) {
                    cur.put(last, g.tx + k as u16, &g.lastline, DIM, false);
                }
            }
        }
        at.cut = true;
        return Step::Stop;
    }
    at.row += shown as u16;
    Step::Next
}

/// The laid-out cells of a text line on its `shown` rows from its row `skip` (none on `truncate_row`).
fn paint_cells(
    cur: &mut screen::Screen,
    p: &PaneInput<'_>,
    g: &WinGeom<'_>,
    lay: &crate::ui::line_layout::LineLayout<'_>,
    ln: &LineAt<'_>,
    shown: usize,
    truncate_row: Option<usize>,
) {
    use crate::ui::line_layout::{CellKind, CellText};
    let win = p.win;
    let (skip, leftcol) = (ln.skip, g.leftcol);
    for c in &lay.cells {
        let (r, col) = if win.wrap {
            lay.place(c.vcol)
        } else {
            (0, c.vcol)
        };
        if r < skip || r - skip >= shown || Some(r - skip) == truncate_row {
            continue;
        }
        // A later row starts in the number column under 'cpoptions' `n` (#2573), so it is wider.
        let back = g.tx - g.row_x(win, r);
        let tw = g.tw + usize::from(back);
        let srow = ln.srow + (r - skip) as u16;
        // Without 'wrap' the window shows the columns from `leftcol`: a wide glyph cut at the left
        // edge shows `<`, one cut at the right edge `>`.
        let (col, text, width, kind) = if win.wrap {
            (col, c.text.clone(), c.width, c.kind)
        } else if col + c.width <= leftcol || col >= leftcol + tw {
            continue;
        } else if col < leftcol {
            (0, CellText::Char('<'), 1, CellKind::NonText)
        } else if col + c.width > leftcol + tw {
            (col - leftcol, CellText::Char('>'), 1, CellKind::NonText)
        } else {
            (col - leftcol, c.text.clone(), c.width, c.kind)
        };
        if col >= tw {
            continue;
        }
        let x = g.tx - back + col as u16;
        let byte = c.byte.map(|b| ln.ls + b);
        let style = cell_style(p, byte, kind);
        let mut buf = [0u8; 4];
        let glyph: &str = match &text {
            CellText::Str(s) => s,
            CellText::Char(ch) => ch.encode_utf8(&mut buf),
            CellText::Blank => " ",
        };
        if col + width > tw {
            // A wide glyph with no room for its second half (a window narrower than it).
            cur.put_styled(srow, x, " ", &style);
        } else {
            cur.put_styled(srow, x, glyph, &style);
        }
    }
}

/// 'listchars' `extends` / `precedes` on a line without 'wrap': it goes on past the right / left edge.
fn paint_list_edges(
    cur: &mut screen::Screen,
    p: &PaneInput<'_>,
    g: &WinGeom<'_>,
    lay: &crate::ui::line_layout::LineLayout<'_>,
    srow: u16,
) {
    let Some(lc) = p.win.list.as_ref() else {
        return;
    };
    let (tx, tw, leftcol) = (g.tx, g.tw, g.leftcol);
    let past_right = lay.cells.iter().any(|c| c.vcol >= leftcol + tw);
    if let (Some(ch), true) = (lc.extends, past_right) {
        let mut buf = [0u8; 4];
        cur.put(
            srow,
            tx + (tw - 1) as u16,
            ch.encode_utf8(&mut buf),
            DIM,
            false,
        );
    }
    if let (Some(ch), true) = (lc.precedes, leftcol > 0 && lay.total > leftcol) {
        let mut buf = [0u8; 4];
        cur.put(srow, tx, ch.encode_utf8(&mut buf), DIM, false);
    }
}

/// A virtual block (an image placeholder) below line `at.line` pushes the lines after it down: painted
/// (and its image collected) while it starts inside the window, `at.row` moved past it either way.
fn paint_virt_below(
    cur: &mut screen::Screen,
    rect: Rect,
    p: &PaneInput<'_>,
    at: &mut RowCursor,
    out_images: &mut Vec<graphics::ImageBlock>,
) {
    // Every block after the line, in order: the caret and the viewport count them all (#820).
    for vb in p.virt.iter().filter(|v| v.after_line == at.line) {
        let row = at.row;
        if row < rect.h {
            let probe = vb.path.as_deref().and_then(|q| p.image_info.get(q));
            match (p.graphics_on, &vb.path) {
                // A graphics terminal shows the real image ONLY when it can (a PNG whose size was read);
                // otherwise a text band says why (#839) instead of a blank placeholder grid.
                // Only the pixels are collected for the graphics pass.
                (true, Some(path)) => {
                    let ok = probe.and_then(|r| r.as_ref().ok());
                    match ok.and_then(|i| Some((*i, i.shown_dims()?))) {
                        Some(shown) => {
                            paint_image_cells(cur, rect, row, vb.height, path, shown);
                            collect_image(out_images, rect, row, vb, probe);
                        }
                        None => paint_image_fault(cur, rect, row, vb, probe),
                    }
                }
                _ => paint_virt_block(cur, rect, row, vb, probe),
            }
        }
        at.row = row.saturating_add(vb.height);
    }
}

/// The style of a painted cell: the byte's face plus the frame overlays (selection and match reverse
/// video, diagnostic underline); decoration cells are dim.
fn cell_style(
    p: &PaneInput<'_>,
    byte: Option<usize>,
    kind: crate::ui::line_layout::CellKind,
) -> screen::CellStyle {
    use crate::ui::line_layout::CellKind;
    let Some(i) = byte else {
        return screen::CellStyle {
            fg: DIM,
            ..screen::CellStyle::default()
        };
    };
    let inside = |&(s, e): &(usize, usize)| i >= s && i < e;
    let selected = p.sel.as_ref().is_some_and(inside)
        || p.block.is_some_and(|rows| rows.iter().any(inside))
        || p.hl.iter().any(inside)
        || covered(p.snippet, i);
    let base = p.byte_style.get(i);
    let mut style = screen::CellStyle {
        reverse: selected,
        underline: base.underline || p.underline.iter().any(inside),
        ..base
    };
    if kind != CellKind::Text {
        style.fg = DIM;
    }
    style
}

/// Whether byte `i` is in one of `ranges`, sorted and disjoint: a binary search, so a snippet with many
/// tabstops (#2359) costs a painted cell O(log n).
fn covered(ranges: &[(usize, usize)], i: usize) -> bool {
    let k = ranges.partition_point(|&(s, _)| s <= i);
    k > 0 && i < ranges[k - 1].1
}

/// Paint line `line`'s sign column and number column on screen row `srow` (#616): the sign (or blank),
/// then the number right-aligned with a blank after it — the cursor line's own number left-aligned under
/// `'number'` + `'relativenumber'`, distances that count a closed fold as one line.
fn paint_gutter(
    cur: &mut screen::Screen,
    rect: Rect,
    srow: u16,
    line: usize,
    line_row: usize,
    p: &PaneInput<'_>,
) {
    let win = p.win;
    let mut x = rect.x;
    let end = rect.x + rect.w;
    if win.fold_w > 0 {
        // 'foldcolumn' (#616): on every row of the line, as nvim draws it.
        for ch in crate::ui::window::view::fold_column(p.folds, line, win.fold_w, &win.fill) {
            if x >= end {
                return;
            }
            let mut buf = [0u8; 4];
            x = cur.put(srow, x, ch.encode_utf8(&mut buf), DIM, false);
        }
    }
    // The window's first row when it starts inside its top line (`skip` rows left out) is drawn as the
    // line's first row (nvim v0.13.0 `draw_lnum_col`, `draw_sign`): its sign, in the sign column or under
    // `'signcolumn'` `number` in the number column; the number itself only under `'number'` +
    // `'relativenumber'`, its leading blanks as `-`, for the `<<<` marker to follow ([`paint_skip_marker`]).
    let skip_row = line_row > 0 && line_row == win.skip && srow == rect.y;
    if line_row > 0 && !skip_row {
        // A wrapped line's later rows show no sign or number.
        return;
    }
    let sign = p.signs.iter().find(|s| s.0 == line);
    if win.sign_w > 0 {
        if let Some(&(_, ch, color)) = sign {
            let mut buf = [0u8; 4];
            cur.put(srow, x, ch.encode_utf8(&mut buf), color, false);
        }
        x += win.sign_w as u16;
    }
    if win.num_w == 0 || x >= end {
        return;
    }
    // Under 'cpoptions' `n` a later row's number column holds its text (#2573): the first row shown of a
    // window that starts inside its line draws no number there either, unless 'breakindent' keeps the
    // column (nvim's `draw_lnum_col`).
    if line_row > 0 && win.col_off2 > 0 && win.breakindent.is_none() {
        return;
    }
    let w = win.num_w - 1;
    if let (true, Some(&(_, ch, color))) = (win.signs_in_number, sign) {
        let mut buf = [0u8; 4];
        cur.put(
            srow,
            x + (w - 2) as u16,
            ch.encode_utf8(&mut buf),
            color,
            false,
        );
        return;
    }
    if skip_row && !(win.number && win.relativenumber) {
        return;
    }
    let rel = if line >= p.cursor_line {
        line - p.cursor_line - p.fold_index.hidden_between(p.cursor_line, line)
    } else {
        p.cursor_line - line - p.fold_index.hidden_between(line, p.cursor_line)
    };
    let label = match (win.number, win.relativenumber) {
        (true, true) if rel == 0 => format!("{:<w$} ", line + 1),
        (_, true) => format!("{rel:>w$} "),
        _ => format!("{:>w$} ", line + 1),
    };
    let label = if skip_row {
        let digits = label.trim_start_matches(' ');
        format!("{}{digits}", "-".repeat(label.len() - digits.len()))
    } else {
        label
    };
    let mut c = x;
    for ch in label.chars() {
        if c >= end {
            break;
        }
        let mut buf = [0u8; 4];
        c = cur.put(srow, c, ch.encode_utf8(&mut buf), DIM, false);
    }
}

/// Paint one buffer view into its `rect` without wrapping or a gutter — how every window painted before
/// #615 — for the tests that pin the conceal, fold and virtual-block rules.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_pane(
    cur: &mut screen::Screen,
    rect: Rect,
    bytes: &[u8],
    byte_style: &[screen::CellStyle],
    top: usize,
    sel: Option<(usize, usize)>,
    block: Option<&[(usize, usize)]>,
    hl: &[(usize, usize)],
    underline: &[(usize, usize)],
    conceal: &[(usize, usize, Option<&str>)],
    caret_line: usize,
    virt: &[highlight::VirtLine],
    out_images: &mut Vec<graphics::ImageBlock>,
    graphics_on: bool,
    image_info: &std::collections::HashMap<String, crate::ui::image::files::ImageProbe>,
    folds: &[crate::ui::window::folds::Fold],
    tab: u16,
) {
    let idx = crate::ui::window::line_index::LineIndex::of_text(bytes);
    let win = WinView::plain(usize::from(rect.w), usize::from(tab));
    let fold_index = crate::ui::window::folds::FoldIndex::new(folds);
    let byte_style = FaceMap::from_bytes(byte_style);
    let p = PaneInput {
        text: PaneText { bytes, idx: &idx },
        win: &win,
        byte_style: &byte_style,
        top,
        sel,
        block,
        hl,
        snippet: &[],
        underline,
        conceal,
        caret_line: Some(caret_line),
        cursor_line: caret_line,
        virt,
        folds,
        fold_index: &fold_index,
        signs: &[],
        visual: false,
        graphics_on,
        image_info,
        overlay: None,
    };
    paint_window(cur, rect, &p, out_images);
}

/// What the frame paints into every window: each shown buffer's faces, conceal, signs, diagnostic
/// underline and virtual blocks, painted in every pane on it (#1003); the focused pane's search matches
/// and reveal line; each window's own folds; and the per-window layout.
pub(super) struct Focused<'a> {
    pub(super) ws: &'a Workspace,
    /// One per distinct buffer on screen; a pane finds its own through `panes[i].doc`.
    pub(super) docs: Vec<DocPaint<'a>>,
    /// The focused caret's buffer line (reveal-at-point), revealed in the focused pane only.
    pub(super) caret_line: usize,
    pub(super) focus_hl: &'a [(usize, usize)],
    /// What each window paints of its own View: its folds (RFC-0037 slice 2) and its buffer's slot.
    pub(super) panes: &'a [super::PaneDecor<'a>],
    pub(super) wins: &'a [WinView],
    pub(super) terminals: &'a TermViews<'a>,
    pub(super) graphics_on: bool,
    pub(super) image_info:
        &'a std::collections::HashMap<String, crate::ui::image::files::ImageProbe>,
}

/// What one buffer on screen paints, built once for all the panes showing it (#1003): its line index, its
/// faces over the ranges its panes show, its conceal ranges, image blocks, signs and diagnostic underline.
pub(super) struct DocPaint<'a> {
    idx: Option<&'a crate::ui::window::line_index::LineIndex>,
    own_idx: crate::ui::window::line_index::LineIndex,
    pub(super) faces: FaceMap,
    pub(super) conceal: Vec<(usize, usize, Option<&'static str>)>,
    pub(super) virt_lines: &'a [highlight::VirtLine],
    pub(super) signs: Vec<(usize, char, crossterm::style::Color)>,
    pub(super) underline: Vec<(usize, usize)>,
    pub(super) search_hl: &'a [(usize, usize)],
    pub(super) snippet_hl: &'a [(usize, usize)],
}

impl<'a> DocPaint<'a> {
    /// `d`'s paint over `shown`, the document of the first window showing it: its line index is `idx`
    /// when the frame has one for it (the focused buffer's, or the pane index the viewport pass refreshed,
    /// #1182), else `shown`'s snapshot (an `Arc` clone, D-080).
    pub(super) fn new(
        d: &super::DocDecor<'a>,
        shown: Option<&ruse_core::Document>,
        idx: Option<&'a crate::ui::window::line_index::LineIndex>,
        conceal_on: bool,
    ) -> Self {
        let bytes = shown.map_or(&[][..], ruse_core::Document::bytes);
        let own_idx = match (idx, shown) {
            (None, Some(doc)) => crate::ui::window::line_index::LineIndex::of(doc),
            _ => crate::ui::window::line_index::LineIndex::default(),
        };
        let signs = diagnostic_signs(d.diagnostics, idx.unwrap_or(&own_idx), bytes.len());
        DocPaint {
            idx,
            own_idx,
            faces: FaceMap::new(d.spans),
            conceal: concealed(d.spans, conceal_on),
            virt_lines: d.virt_lines,
            signs,
            underline: d.diagnostics.iter().map(|g| (g.start, g.end)).collect(),
            search_hl: d.search_hl,
            snippet_hl: d.snippet_hl,
        }
    }

    pub(super) fn idx(&self) -> &crate::ui::window::line_index::LineIndex {
        self.idx.unwrap_or(&self.own_idx)
    }
}

/// The syntax faces of a buffer's shown ranges, per byte (F-031 slice 0), stored only over the bytes some
/// span covers: one run per stretch of overlapping or touching spans, so its size is the styled bytes in
/// view, whatever the offset of the view in the file (#2089). Any other byte reads as the default face.
#[derive(Default, Debug)]
pub(crate) struct FaceMap {
    /// `(start, end, offset)` of each run, sorted and disjoint; `styles[offset..]` holds its faces.
    runs: Vec<(usize, usize, usize)>,
    styles: Vec<screen::CellStyle>,
}

impl FaceMap {
    /// Flatten highlight spans into faces. Longest spans come first (highlight orders them), so this
    /// last-wins flatten lets the shortest, most specific capture win — the slice-0 stand-in for the
    /// decoration model's priority resolution (F-031).
    pub(crate) fn new(spans: &[highlight::Span]) -> FaceMap {
        let mut extents: Vec<(usize, usize)> = spans
            .iter()
            .filter(|s| s.start < s.end)
            .map(|s| (s.start, s.end))
            .collect();
        extents.sort_unstable();
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        let mut len = 0;
        for (s, e) in extents {
            match runs.last_mut() {
                Some(last) if s <= last.1 => {
                    if e > last.1 {
                        len += e - last.1;
                        last.1 = e;
                    }
                }
                _ => {
                    runs.push((s, e, len));
                    len += e - s;
                }
            }
        }
        let mut map = FaceMap {
            runs,
            styles: vec![screen::CellStyle::default(); len],
        };
        for s in spans.iter().filter(|s| s.start < s.end) {
            let (rs, _, off) = map.runs[map.run_of(s.start).unwrap_or_default()];
            let from = off + (s.start - rs);
            for slot in &mut map.styles[from..from + (s.end - s.start)] {
                *slot = s.style;
            }
        }
        map
    }

    /// The faces of a whole buffer given byte by byte (the painter tests).
    #[cfg(test)]
    pub(crate) fn from_bytes(styles: &[screen::CellStyle]) -> FaceMap {
        FaceMap {
            runs: vec![(0, styles.len(), 0)],
            styles: styles.to_vec(),
        }
    }

    /// The run holding byte `i`.
    fn run_of(&self, i: usize) -> Option<usize> {
        let k = self.runs.partition_point(|r| r.0 <= i).checked_sub(1)?;
        (i < self.runs[k].1).then_some(k)
    }

    /// The face of byte `i`.
    pub(crate) fn get(&self, i: usize) -> screen::CellStyle {
        self.run_of(i).map_or_else(screen::CellStyle::default, |k| {
            let (s, _, off) = self.runs[k];
            self.styles[off + i - s]
        })
    }

    /// How many bytes it stores faces for.
    #[cfg(test)]
    pub(crate) fn stored(&self) -> usize {
        self.styles.len()
    }
}

/// F-031 conceal: the byte ranges the providers marked hidden (Markdown heading `# ` prefixes today).
/// Off with `render.conceal = false` in the config (`conceal_on`), or `RUSE_CONCEAL=off` for one run.
/// The revealed line is the focused caret's buffer line (reveal-at-point), in the focused window only:
/// another window on the buffer conceals its own cursor line too, as nvim's does (#1003).
pub(crate) fn concealed(
    spans: &[highlight::Span],
    conceal_on: bool,
) -> Vec<(usize, usize, Option<&'static str>)> {
    let conceal_on = conceal_on && std::env::var("RUSE_CONCEAL").as_deref() != Ok("off");
    if conceal_on {
        spans
            .iter()
            .filter(|s| s.conceal)
            .map(|s| (s.start, s.end, s.virt))
            .collect()
    } else {
        Vec::new()
    }
}

/// #616: a buffer's diagnostics as signs, the most severe one on each line.
pub(super) fn diagnostic_signs(
    diagnostics: &[crate::lsp::Diag],
    line_idx: &crate::ui::window::line_index::LineIndex,
    len: usize,
) -> Vec<(usize, char, crossterm::style::Color)> {
    use crate::lsp::model::Severity;
    use crossterm::style::Color;
    let mut by_line: std::collections::BTreeMap<usize, Severity> = Default::default();
    let rank = |s: &Severity| match s {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    };
    for d in diagnostics {
        let l = line_idx.line_of(d.start.min(len));
        let e = by_line.entry(l).or_insert(d.severity);
        if rank(&d.severity) < rank(e) {
            *e = d.severity;
        }
    }
    by_line
        .into_iter()
        .map(|(l, s)| match s {
            Severity::Error => (l, 'E', Color::Red),
            Severity::Warning => (l, 'W', Color::Yellow),
            Severity::Info => (l, 'I', Color::Blue),
            Severity::Hint => (l, 'H', Color::Cyan),
        })
        .collect()
}

/// A terminal buffer's exit notice and its line (#1834), which Terminal-Normal paints over its text.
#[cfg(unix)]
fn term_notice<'a>(
    terminals: &TermViews<'a>,
    doc: ruse_core::DocumentId,
) -> Option<(usize, &'a str)> {
    terminals.get(&doc).and_then(|g| g.exit_notice())
}

#[cfg(not(unix))]
fn term_notice<'a>(_: &TermViews<'a>, _: ruse_core::DocumentId) -> Option<(usize, &'a str)> {
    None
}

/// Paint every window into its sub-rectangle; the focused view owns the terminal cursor below.
pub(super) fn paint_windows(
    cur: &mut screen::Screen,
    rects: &[Rect],
    f: &Focused<'_>,
    images: &mut Vec<graphics::ImageBlock>,
) {
    for (i, &rect) in rects.iter().enumerate().take(f.ws.window_count()) {
        let p = f.ws.pane(i);
        // F-011 slice 2: a terminal window paints its VT grid (colors, cursor, styles) in Terminal mode
        // and while its document is empty; in Terminal-Normal it paints its lines, the document (#1007).
        #[cfg(unix)]
        if let Some(&grid) = f
            .terminals
            .get(&p.view.doc())
            .filter(|_| p.view.mode() == Mode::Terminal || p.doc.is_empty())
        {
            paint_grid(cur, rect, grid);
            continue;
        }
        let pbytes = p.doc.bytes();
        let focused = i == f.ws.focus();
        let decor = f.panes.get(i);
        // The pane's buffer paints its own faces, conceal, signs and underline in every window on it
        // (#1003); a pane the frame gathered nothing for paints plain.
        let doc = decor.and_then(|d| d.doc).and_then(|k| f.docs.get(k));
        let sel = p.view.selection_span(pbytes).map(|(s, e)| (s.0, e.0));
        let block: Option<Vec<(usize, usize)>> = p
            .view
            .block_spans(pbytes)
            .map(|rows| rows.into_iter().map(|(s, e)| (s.0, e.0)).collect());
        // The search matches in reverse video, on top of any live Visual selection (F-009 #1): the focused
        // pane paints the `:s///c` confirm match, else the incsearch pattern being typed, else hlsearch;
        // every other pane its buffer's hlsearch matches (#2086, as nvim paints them in every window).
        let hl: &[(usize, usize)] = if focused {
            f.focus_hl
        } else {
            doc.map_or(&[], |d| d.search_hl)
        };
        // Virtual blocks (image placeholders) paint into every pane on the buffer (F-031 slice 3a), whose
        // scroll counted their rows (#820, #1003).
        let pane_virt: &[highlight::VirtLine] = doc.map_or(&[], |d| d.virt_lines);
        // Folds are per View: every pane collapses its own (RFC-0037 slice 2; F-007 carve-out).
        let (pane_folds, pane_fold_index): (&[crate::ui::window::folds::Fold], _) = match decor {
            Some(d) => (d.folds, d.fold_index),
            None => (&[], crate::ui::window::folds::FoldIndex::empty()),
        };
        let empty = FaceMap::default();
        let own_idx;
        let idx = match doc {
            Some(d) => d.idx(),
            None => {
                own_idx = crate::ui::window::line_index::LineIndex::of(p.doc);
                &own_idx
            }
        };
        let fallback;
        let win = match f.wins.get(i) {
            Some(w) => w,
            None => {
                // Unreachable from a session (`scroll_windows` lays out one `WinView` per rect); plain,
                // with no display option and nvim's chrome.
                debug_assert!(f.wins.is_empty(), "window {i} has no WinView");
                fallback = WinView::resolve(
                    p.view,
                    &crate::ui::window::view::DisplayGlobals::default(),
                    usize::from(rect.w),
                    usize::from(rect.h),
                    1,
                    false,
                );
                &fallback
            }
        };
        let input = PaneInput {
            text: PaneText { bytes: pbytes, idx },
            win,
            byte_style: doc.map_or(&empty, |d| &d.faces),
            top: p.view.top(),
            sel,
            block: block.as_deref(),
            hl,
            snippet: doc.map_or(&[], |d| d.snippet_hl),
            underline: doc.map_or(&[], |d| &d.underline),
            conceal: doc.map_or(&[], |d| &d.conceal),
            caret_line: focused.then_some(f.caret_line),
            cursor_line: idx.line_of(p.view.cursor().0.min(pbytes.len())),
            virt: pane_virt,
            folds: pane_folds,
            fold_index: pane_fold_index,
            signs: doc.map_or(&[], |d| &d.signs),
            visual: matches!(p.view.mode(), Mode::Visual { .. } | Mode::Select { .. }),
            graphics_on: f.graphics_on,
            image_info: f.image_info,
            overlay: term_notice(f.terminals, p.view.doc()),
        };
        paint_window(cur, rect, &input, images);
    }
}
