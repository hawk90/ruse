//! The window separators and the command-line popup menu. Split from `render.rs` (#1386).

use std::cell::Cell;

use super::{screen, Rect, SplitDir, WinView};

/// Draw the one-cell dividers between adjacent panes (F-007): a `─` band for a horizontal split, a
/// `│` column for a vertical split. Only interior gaps are drawn (never past the text area).
pub(crate) fn draw_separators(
    cur: &mut screen::Screen,
    rects: &[Rect],
    split: SplitDir,
    cols: u16,
    text_rows: u16,
    wins: &[WinView],
) {
    use crossterm::style::Color;
    for (i, pair) in rects.windows(2).enumerate() {
        // The window before the divider owns it: its 'fillchars' `vert` / `horiz` (#616).
        let fill = wins.get(i).map(|w| &w.fill);
        let mut buf = [0u8; 4];
        match split {
            SplitDir::Horizontal => {
                let ch: &str = fill.map_or('\u{2500}', |f| f.horiz).encode_utf8(&mut buf);
                let y = pair[0].y + pair[0].h;
                if y < text_rows {
                    for x in 0..cols {
                        cur.put(y, x, ch, Color::Reset, false);
                    }
                }
            }
            SplitDir::Vertical => {
                let ch: &str = fill.map_or('\u{2502}', |f| f.vert).encode_utf8(&mut buf);
                let x = pair[0].x + pair[0].w;
                if x < cols {
                    for y in 0..text_rows {
                        cur.put(y, x, ch, Color::Reset, false);
                    }
                }
            }
        }
    }
}

/// What the open command line shows above itself (#613): the wildmenu's popup menu and the matches
/// `c_CTRL-D` listed.
#[derive(Default)]
pub(crate) struct CmdMenu<'a> {
    /// The popup menu: its entries, the selected one, the char column of the line (after the prompt
    /// glyph) its text aligns with, and the first entry it showed last frame (kept by the wild state).
    pub pum: Option<crate::input::wildmode::WildMenu<'a>>,
    /// The `c_CTRL-D` listing.
    pub listing: Option<&'a [crate::input::complete::Item]>,
}

/// The cells `s` paints across: the buffer's width model ([`ruse_core::chars::cells::str_cells`]), as the
/// [`screen::Screen`] paints it (control chars as `^X`), so a menu's columns line up with what is drawn
/// and with nvim's `strdisplaywidth()` (#2067).
fn cells(s: &str) -> usize {
    ruse_core::chars::cells::str_cells(s, false)
}

/// `s` cut to at most `w` cells, never through a wide glyph (one that would cross the edge is left out),
/// then padded with blanks to exactly `w` cells (#835).
fn fit_cells(s: &str, w: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(s, true) {
        let c = cells(g);
        if used + c > w {
            break;
        }
        out.push_str(g);
        used += c;
    }
    out.push_str(&" ".repeat(w - used));
    out
}

/// nvim's `'pumwidth'` default: the popup menu's narrowest text column.
const PUM_MIN_WIDTH: usize = 15;

/// The first item a `height`-row menu shows so that `selected` is in view (#827): the top until the
/// selection passes the bottom row, then the window ends at the selection. The lists that keep no window
/// between frames scroll by it: the command-line window and a hover (the pickers keep theirs, #2059).
fn scroll_top(selected: Option<usize>, height: usize) -> usize {
    selected.map_or(0, |s| (s + 1).saturating_sub(height))
}

/// The first of `len` items a `height`-row popup menu shows when `selected` becomes the selection and
/// `prev` was the first shown (#2059): nvim v0.12.7's `pum_set_selected`, verbatim. The window stays put
/// while the selection keeps `min(height / 2, 3)` rows of context on either side, and scrolls by the
/// least that restores it; a jump of more than one item (several keys between frames) scrolls about a
/// page first, as nvim does for PageUp/PageDown. No selection (the original text) keeps the window.
/// The command-line pum, the completion popup and the pickers scroll by it, keeping `prev` with the
/// menu's owner.
pub(crate) fn pum_first(prev: usize, selected: Option<usize>, height: usize, len: usize) -> usize {
    let range = len.saturating_sub(height);
    let Some(sel) = selected.filter(|&s| s < len && height > 0) else {
        return prev.min(range);
    };
    let to_i = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    let (h, s) = (to_i(height), to_i(sel));
    let mut first = to_i(prev);
    let scroll_offset = s - h;
    if first > s - 4 {
        // Scroll down; a jump is probably a PageUp: scroll a whole page.
        if first > s - 2 {
            first -= h - 2;
            if first < 0 {
                first = 0;
            } else if first > s {
                first = s;
            }
        } else {
            first = s;
        }
    } else if first < scroll_offset + 5 {
        // Scroll up; a jump is probably a PageDown: scroll a whole page.
        if first < scroll_offset + 3 {
            first = (first + h - 2).max(scroll_offset + 1);
        } else {
            first = scroll_offset + 1;
        }
    }
    // Give a few lines of context when possible.
    let context = (h / 2).min(3);
    if h > 2 {
        if first > s - context {
            first = (s - context).max(0);
        } else if first < s + context - h + 1 {
            first = s + context - h + 1;
        }
    }
    usize::try_from(first.max(0)).map_or(0, |f| f.min(range))
}

/// Paint the command line's wildmenu as nvim v0.12.6 does with `wildoptions=pum` (#613): a menu just
/// above the command line, as tall as the screen allows, its text column aligned with the completed
/// word's text (one blank cell before it), at least [`PUM_MIN_WIDTH`] wide, the selected entry in
/// reverse video, and a scrollbar on its right when the entries do not fit.
pub(super) fn paint_cmd_pum(
    cur: &mut screen::Screen,
    entries: &[&str],
    selected: Option<usize>,
    kept_top: &Cell<usize>,
    text_col: u16,
    cols: u16,
    text_rows: u16,
) {
    use crossterm::style::Color;
    let height = entries.len().min(usize::from(text_rows));
    if height == 0 || cols < 2 {
        return;
    }
    let scroll = entries.len() > height;
    let w = entries
        .iter()
        .map(|e| cells(e) + 1)
        .max()
        .unwrap_or(0)
        .max(PUM_MIN_WIDTH);
    let box_w = (w + 1 + usize::from(scroll)).min(usize::from(cols));
    let left = usize::from(text_col.saturating_sub(1)).min(usize::from(cols) - box_w);
    // Keep the window while the selection has context in it, as nvim's pum does (#2059).
    let top_item = pum_first(kept_top.get(), selected, height, entries.len());
    kept_top.set(top_item);
    let first_row = text_rows - height as u16;
    let menu = screen::CellStyle {
        bg: Color::DarkGrey,
        ..screen::CellStyle::default()
    };
    // nvim's thumb (`pum_redraw`): `height² / len` rows (at least one), placed by the share scrolled.
    let thumb = {
        let size = (height * height / entries.len()).max(1);
        let range = entries.len() - height;
        let pos = (top_item * (height - size) + range / 2)
            .checked_div(range)
            .unwrap_or(0);
        (pos, size)
    };
    for r in 0..height {
        let i = top_item + r;
        let style = screen::CellStyle {
            reverse: Some(i) == selected,
            ..menu
        };
        let row = first_row + r as u16;
        let mut text = String::from(" ");
        text.push_str(entries[i]);
        let pad = (w + 1).saturating_sub(cells(&text));
        text.push_str(&" ".repeat(pad));
        let mut col = left as u16;
        for g in unicode_segmentation::UnicodeSegmentation::graphemes(text.as_str(), true) {
            if usize::from(col) >= left + box_w - usize::from(scroll) {
                break;
            }
            col = cur.put_styled(row, col, g, &style).max(col + 1);
        }
        if scroll {
            let on = r >= thumb.0 && r < thumb.0 + thumb.1;
            let bar = screen::CellStyle {
                bg: if on { Color::Grey } else { Color::DarkGrey },
                ..screen::CellStyle::default()
            };
            cur.put_styled(row, (left + box_w - 1) as u16, " ", &bar);
        }
    }
}

/// The command palette (F-004): paint its match rows just above the status line, the selection in
/// reverse video. When the matches outnumber the rows the list scrolls to keep the selection in view
/// (#827), so Enter never accepts a row that is not shown. A picker passes its `kept_top`, the first row
/// it showed last frame, and its window stays put while the selection moves inside it, as the nvim pum's
/// does ([`pum_first`], #2059); a list without one (the command-line window, a hover) scrolls by
/// [`scroll_top`].
pub(super) fn paint_palette(
    cur: &mut screen::Screen,
    palette_rows: &[(String, bool)],
    kept_top: Option<&Cell<usize>>,
    cols: u16,
    text_rows: u16,
) {
    let shown = palette_rows.len().min(text_rows.saturating_sub(1) as usize);
    let top = text_rows.saturating_sub(shown as u16); // first palette row
    let selected = palette_rows.iter().position(|(_, sel)| *sel);
    let first = match kept_top {
        Some(kept) => {
            let first = pum_first(kept.get(), selected, shown, palette_rows.len());
            kept.set(first);
            first
        }
        None => scroll_top(selected, shown),
    };
    for (i, (label, selected)) in palette_rows.iter().skip(first).take(shown).enumerate() {
        let row = top + i as u16;
        // Clear the row then paint the label (reverse for the selected match).
        paint_row(cur, row, cols, 1, label, *selected);
    }
}

/// F-014 #5: the completion popup menu (pum) — a bordered box anchored at the cursor, drawn over the
/// buffer into the cell grid (the diff emits it; clearing it next frame repaints the covered cells).
/// `(crow, ccol)` is the focused cursor's cell in its window `frect`, where the menu anchors.
pub(super) fn paint_completion(
    cur: &mut screen::Screen,
    (all, shown, selected, kept_top): crate::app::lsp_coordinator::CompletionView<'_>,
    (crow, ccol): (u16, u16),
    frect: Rect,
    cols: u16,
    text_rows: u16,
) {
    use crossterm::style::Color;
    let items: Vec<&crate::lsp::protocol::CompletionItem> =
        shown.iter().map(|&k| &all[k]).collect();
    // One display string per item: "label  detail" (detail is the dimmed type/signature).
    let rows: Vec<String> = items
        .iter()
        .map(|it| match &it.detail {
            Some(d) => format!("{}  {}", it.label, d),
            None => it.label.clone(),
        })
        .collect();
    let iw = rows
        .iter()
        .map(|r| cells(r))
        .max()
        .unwrap_or(10)
        .clamp(10, 40);
    let height = rows.len().min(10) as u16;
    // Keep the window while the selection has context in it, as nvim's pum does (#2059).
    let first_item = pum_first(
        kept_top.get(),
        Some(selected),
        usize::from(height),
        rows.len(),
    );
    kept_top.set(first_item);
    let arow = frect.y + crow;
    let acol = frect.x.saturating_add(ccol); // ccol saturates on a >u16 line (#899)
    let box_w = iw as u16 + 2; // + side borders
    let left = acol.min(cols.saturating_sub(box_w));
    // Prefer below the cursor; flip above if the box (content + 2 borders) would overflow the text.
    let below_top = arow + 1;
    let (top, first) = if below_top + height + 2 <= text_rows {
        (below_top, below_top + 1)
    } else {
        let t = arow.saturating_sub(height + 2);
        (t, t + 1)
    };
    let border = |n: usize| "─".repeat(n);
    cur.put_str(top, left, &format!("┌{}┐", border(iw)), Color::Reset, false);
    for (i, text) in rows
        .iter()
        .enumerate()
        .skip(first_item)
        .take(height as usize)
    {
        let r = first + (i - first_item) as u16;
        let content = fit_cells(text, iw);
        cur.put(r, left, "│", Color::Reset, false);
        cur.put_str(r, left + 1, &content, Color::Reset, i == selected);
        cur.put(r, left + 1 + iw as u16, "│", Color::Reset, false);
    }
    let bottom = first + height;
    cur.put_str(
        bottom,
        left,
        &format!("└{}┘", border(iw)),
        Color::Reset,
        false,
    );
    if let Some(doc) = items
        .get(selected)
        .and_then(|it| it.documentation.as_deref())
    {
        paint_docs(cur, doc, (top, left, box_w), cols, text_rows);
    }
}

/// #1018: the selected completion item's documentation, in a bordered box beside the pum whose box is
/// `(top, left, width)`, its top border on the pum's. As nvim's `'completeopt'` `popup` info window: to
/// the right of the menu when the text fits there or that side is the wider, else to its left; wrapped
/// at the box's width (by cell, as nvim's info window wraps) and as tall as the text rows below `top`
/// allow. A tab or control character shows as a space. Blank documentation, or no room beside the pum,
/// shows nothing.
fn paint_docs(
    cur: &mut screen::Screen,
    doc: &str,
    (top, pum_left, pum_w): (u16, u16, u16),
    cols: u16,
    text_rows: u16,
) {
    use crossterm::style::Color;
    // A tab or another control character shows as a space: the box has no tab stops, and `^I` would
    // be noise in prose.
    let lines: Vec<String> = doc
        .trim_end()
        .lines()
        .map(|l| {
            l.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    let want = lines.iter().map(|l| cells(l)).max().unwrap_or(0);
    if want == 0 {
        return;
    }
    let right_room = usize::from(cols.saturating_sub(pum_left + pum_w));
    let left_room = usize::from(pum_left);
    let right = right_room >= want + 2 || right_room >= left_room;
    let room = if right { right_room } else { left_room };
    if room < 3 {
        return;
    }
    let w = want.min(room - 2);
    let x = if right {
        pum_left + pum_w
    } else {
        pum_left - (w as u16 + 2)
    };
    let rows: Vec<String> = lines.iter().flat_map(|l| wrap_cells(l, w)).collect();
    let height = rows
        .len()
        .min(usize::from(text_rows.saturating_sub(top + 2)));
    if height == 0 {
        return;
    }
    let border = "─".repeat(w);
    cur.put_str(top, x, &format!("┌{border}┐"), Color::Reset, false);
    for (i, text) in rows.iter().take(height).enumerate() {
        let r = top + 1 + i as u16;
        cur.put(r, x, "│", Color::Reset, false);
        cur.put_str(r, x + 1, &fit_cells(text, w), Color::Reset, false);
        cur.put(r, x + 1 + w as u16, "│", Color::Reset, false);
    }
    let bottom = top + 1 + height as u16;
    cur.put_str(bottom, x, &format!("└{border}┘"), Color::Reset, false);
}

/// `s` cut into pieces of at most `w` cells, never through a grapheme; a line with no text is one empty
/// piece.
fn wrap_cells(s: &str, w: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut used = 0;
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(s, true) {
        let c = cells(g);
        if used + c > w && used > 0 {
            out.push(String::new());
            used = 0;
        }
        out.last_mut().expect("one piece at least").push_str(g);
        used += c;
    }
    out
}

/// The command line's own menus: the `c_CTRL-D` listing in columns above it (#613) and the wildmenu
/// popup aligned with the completed word.
pub(super) fn paint_cmd_menus(
    cur: &mut screen::Screen,
    cmd_menu: &CmdMenu<'_>,
    cmd_line: Option<(&str, &str, Option<usize>)>,
    (cols, text_rows): (u16, u16),
    uhex: bool,
) {
    // `c_CTRL-D` lists the matches in columns just above the command line (#613).
    if let Some(items) = cmd_menu.listing {
        let lines = crate::input::complete::list_columns(items, usize::from(cols));
        let shown = lines.len().min(usize::from(text_rows));
        let top = text_rows - shown as u16;
        for (i, line) in lines.iter().take(shown).enumerate() {
            let row = top + i as u16;
            paint_row(cur, row, cols, 0, line, false);
        }
    }
    if let Some((entries, selected, col, kept_top)) = &cmd_menu.pum {
        // The entries align with the completed word's text, right of the prompt.
        let text_col = cmd_line.map_or(0, |(prompt, text, _)| {
            let head: String = text.chars().take(*col).collect();
            crate::input::display_with_caret(&head, usize::MAX, uhex).1
                + crate::ui::message::width(prompt)
        });
        paint_cmd_pum(
            cur,
            entries,
            *selected,
            kept_top,
            u16::try_from(text_col).unwrap_or(u16::MAX),
            cols,
            text_rows,
        );
    }
}

/// Clear screen row `row` across all `cols` and write `text` from column `x`, reversed when `reverse`
/// (a palette selection). The rows painted over the windows above the status line use it.
pub(super) fn paint_row(
    cur: &mut screen::Screen,
    row: u16,
    cols: u16,
    x: u16,
    text: &str,
    reverse: bool,
) {
    use crossterm::style::Color;
    for c in 0..cols {
        cur.put(row, c, " ", Color::Reset, reverse);
    }
    cur.put_str(row, x, text, Color::Reset, reverse);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Row `r` of `scr` as text, trailing blanks trimmed.
    fn row(scr: &screen::Screen, r: u16, cols: u16) -> String {
        (0..cols)
            .filter_map(|c| match scr.cell(r, c).content {
                screen::Content::Continuation => None,
                screen::Content::Blank => Some(" ".to_string()),
                screen::Content::Cluster(g) => Some(g.to_string()),
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// The rows of `scr` whose cell at `col` is in reverse video.
    fn reversed(scr: &screen::Screen, rows: u16, col: u16) -> Vec<u16> {
        (0..rows)
            .filter(|&r| scr.cell(r, col).style.reverse)
            .collect()
    }

    fn picker_rows(n: usize, selected: usize) -> Vec<(String, bool)> {
        (0..n)
            .map(|i| (format!("item{i}"), i == selected))
            .collect()
    }

    #[test]
    fn scroll_top_keeps_the_selection_in_view() {
        assert_eq!(scroll_top(None, 4), 0);
        assert_eq!(scroll_top(Some(3), 4), 0);
        assert_eq!(scroll_top(Some(4), 4), 1);
        assert_eq!(scroll_top(Some(19), 4), 16);
    }

    /// #827: a selection past the visible rows scrolls a list that keeps no window (the command-line
    /// window, a hover) so it stays on screen.
    #[test]
    fn palette_scrolls_to_a_selection_below_the_window() {
        let (cols, text_rows) = (20, 6);
        let mut scr = screen::Screen::new(cols, text_rows + 1);
        // 20 matches, 5 rows to show (text_rows - 1), the 13th selected.
        paint_palette(&mut scr, &picker_rows(20, 12), None, cols, text_rows);
        let shown: Vec<String> = (1..text_rows).map(|r| row(&scr, r, cols)).collect();
        assert_eq!(shown, [" item8", " item9", " item10", " item11", " item12"]);
        assert_eq!(reversed(&scr, text_rows, 1), [5]);
    }

    #[test]
    fn palette_shows_the_top_while_the_selection_fits() {
        let (cols, text_rows) = (20, 6);
        let mut scr = screen::Screen::new(cols, text_rows + 1);
        paint_palette(&mut scr, &picker_rows(20, 2), None, cols, text_rows);
        assert_eq!(row(&scr, 1, cols), " item0");
        assert_eq!(row(&scr, 5, cols), " item4");
        assert_eq!(reversed(&scr, text_rows, 1), [3]);
    }

    fn completion(n: usize) -> Vec<crate::lsp::protocol::CompletionItem> {
        (0..n)
            .map(|i| crate::lsp::protocol::CompletionItem {
                label: format!("cand{i:02}"),
                insert: String::new(),
                detail: None,
                snippet: false,
                documentation: None,
                additional: Some(Vec::new()),
                raw: serde_json::Value::Null.into(),
                resolved: false,
            })
            .collect()
    }

    /// #827/#2059: the completion popup shows ten items and scrolls so the selected one stays in the box;
    /// a jump from the top to the 14th of 15 scrolls as far as the list goes.
    #[test]
    fn completion_popup_scrolls_to_the_selection() {
        let (cols, text_rows) = (40, 20);
        let frect = Rect {
            x: 0,
            y: 0,
            w: cols,
            h: text_rows,
        };
        let mut scr = screen::Screen::new(cols, text_rows);
        let items = completion(15);
        let top = Cell::new(0);
        let shown: Vec<usize> = (0..items.len()).collect();
        let view = (items.as_slice(), shown.as_slice(), 13, &top);
        paint_completion(&mut scr, view, (0, 0), frect, cols, text_rows);
        // The box's top border is row 1, its ten items rows 2..=11.
        let shown: Vec<String> = (2..12).map(|r| row(&scr, r, cols)).collect();
        assert_eq!(shown[0], "│cand05    │");
        assert_eq!(shown[9], "│cand14    │");
        assert_eq!(reversed(&scr, text_rows, 1), [10]);
        assert_eq!(top.get(), 5, "the popup keeps the window it showed");
    }

    /// #1018: the selected item's documentation shows in a box beside the pum, its top on the pum's: to
    /// the right while it fits there, wrapped at the room left, else on the wider left side, as nvim
    /// 0.13's `'completeopt'` `popup` info window (probed in a 60- and a 40-column tmux: right of the menu
    /// at column 4, left of it at column 29). An item without documentation shows none.
    #[test]
    fn the_selected_items_documentation_shows_beside_the_pum() {
        let text_rows = 12;
        let paint = |cols: u16, ccol: u16, selected: usize| {
            let frect = Rect {
                x: 0,
                y: 0,
                w: cols,
                h: text_rows,
            };
            let mut scr = screen::Screen::new(cols, text_rows);
            let mut items = completion(2);
            items[0].documentation = Some("Docs\tline one\nlonger second line".to_string());
            let top = Cell::new(0);
            let at = (0, ccol);
            let shown = [0, 1];
            paint_completion(
                &mut scr,
                (&items, &shown, selected, &top),
                at,
                frect,
                cols,
                text_rows,
            );
            (1..6).map(|r| row(&scr, r, cols)).collect::<Vec<_>>()
        };
        // Room on the right: the box follows the pum, as wide as the longest line.
        assert_eq!(
            paint(60, 0, 0),
            [
                "┌──────────┐┌──────────────────┐",
                "│cand00    ││Docs line one     │",
                "│cand01    ││longer second line│",
                "└──────────┘└──────────────────┘",
                "",
            ]
        );
        // Not enough room on the right, more on the left: the box goes left, wrapped to fit.
        assert_eq!(
            paint(40, 17, 0),
            [
                "┌───────────────┐┌──────────┐",
                "│Docs line one  ││cand00    │",
                "│longer second l││cand01    │",
                "│ine            │└──────────┘",
                "└───────────────┘",
            ]
        );
        // The other item has none: the pum alone.
        assert_eq!(paint(60, 0, 1)[0], "┌──────────┐");
    }

    #[test]
    fn wrap_cells_cuts_by_cell_and_keeps_empty_lines() {
        assert_eq!(wrap_cells("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap_cells("", 4), [""]);
        assert_eq!(wrap_cells("한글자", 4), ["한글", "자"]);
    }

    /// nvim v0.12.7 `complete()` of 30 items under `'pumheight'` 10, and its `:` wildmenu over 30
    /// commands (probed in a nested nvim terminal): a step at a time, the window keeps its top while
    /// the selection has 3 rows of context, then scrolls by one.
    #[test]
    fn pum_first_follows_nvim_step_by_step() {
        let mut top = 0;
        let mut walk = |sel: Option<usize>| {
            top = pum_first(top, sel, 10, 30);
            top
        };
        assert_eq!(walk(Some(0)), 0);
        for s in 1..=6 {
            assert_eq!(walk(Some(s)), 0, "sel {s}: 3 rows below it still shown");
        }
        let mut last = 0;
        for s in 7..=15 {
            last = walk(Some(s));
        }
        assert_eq!(last, 9, "sel 15: rows 9..=18, three below it");
        for s in (12..=14).rev() {
            assert_eq!(walk(Some(s)), 9, "sel {s}: the window stays");
        }
        for s in (7..=11).rev() {
            last = walk(Some(s));
        }
        assert_eq!(last, 4, "sel 7: rows 4..=13, three above it");
        for s in (1..=6).rev() {
            last = walk(Some(s));
        }
        assert_eq!(last, 0);
        assert_eq!(walk(Some(0)), 0);
        assert_eq!(walk(None), 0, "the original text keeps the window");
        assert_eq!(
            walk(Some(29)),
            20,
            "wrapping to the last item shows the end"
        );
        // A short list never scrolls; nothing is past its end.
        assert_eq!(pum_first(0, Some(3), 4, 4), 0);
        assert_eq!(pum_first(25, Some(3), 10, 12), 0);
    }

    /// #2059: the command-line pum keeps its window when the selection moves back inside it, where the
    /// stateless window used to end at the selection.
    #[test]
    fn cmd_pum_keeps_its_window_while_the_selection_moves_inside() {
        let (cols, text_rows) = (30, 10);
        let names: Vec<String> = (0..30).map(|i| format!("W{i:02}")).collect();
        let entries: Vec<&str> = names.iter().map(String::as_str).collect();
        let top = Cell::new(0);
        let paint = |sel: usize| {
            let mut scr = screen::Screen::new(cols, text_rows);
            paint_cmd_pum(&mut scr, &entries, Some(sel), &top, 1, cols, text_rows);
            (0..text_rows)
                .map(|r| row(&scr, r, cols))
                .collect::<Vec<_>>()
        };
        for s in 0..=15 {
            paint(s);
        }
        // Ten rows, 15 selected: W09..W18 (nvim), three rows below the selection.
        let rows = paint(15);
        assert!(rows[0].starts_with(" W09"), "{rows:?}");
        assert!(rows[9].starts_with(" W18"), "{rows:?}");
        for s in (12..15).rev() {
            paint(s);
        }
        let rows = paint(12);
        assert!(rows[0].starts_with(" W09"), "kept: {rows:?}");
    }

    /// The column of each `│` on screen row `r`.
    fn bars(scr: &screen::Screen, r: u16, cols: u16) -> Vec<u16> {
        (0..cols)
            .filter(|&c| scr.cell(r, c).content == screen::Content::Cluster("│".into()))
            .collect()
    }

    /// #835: the popup sizes, cuts and pads its rows in cells: a CJK label and a wide detail keep both
    /// borders in the same columns on every row, and a wide glyph that would cross the border is left out.
    #[test]
    fn completion_popup_measures_its_rows_in_cells() {
        let (cols, text_rows) = (60, 20);
        let frect = Rect {
            x: 0,
            y: 0,
            w: cols,
            h: text_rows,
        };
        let mut items = completion(3);
        items[0].label = "가나다".into();
        items[1].label = "abc".into();
        items[2].label = "x".into();
        items[2].detail = Some("界".repeat(30));
        let mut scr = screen::Screen::new(cols, text_rows);
        let top = Cell::new(0);
        let shown: Vec<usize> = (0..items.len()).collect();
        let view = (items.as_slice(), shown.as_slice(), 1, &top);
        paint_completion(&mut scr, view, (0, 0), frect, cols, text_rows);
        // 40 cells inside (the clamp), so the right border sits at column 41 on every item row.
        for r in 2..5 {
            assert_eq!(
                bars(&scr, r, cols),
                [0, 41],
                "row {r}: {:?}",
                row(&scr, r, cols)
            );
        }
        assert_eq!(row(&scr, 2, cols), format!("│가나다{}│", " ".repeat(34)));
        // `x  ` is 3 cells, then 18 wide glyphs (36 cells) fit, the 19th would cross: one blank pads.
        assert_eq!(row(&scr, 4, cols), format!("│x  {} │", "界".repeat(18)));
    }

    /// #2067: the command-line pum measures its entries as the buffer does: a keycap is one cell, so a
    /// 16-keycap entry needs a 17-cell text column, not 33.
    #[test]
    fn cmd_pum_measures_entries_as_the_buffer_does() {
        let (cols, text_rows) = (60, 10);
        let mut scr = screen::Screen::new(cols, text_rows);
        let key = "1\u{fe0f}\u{20e3}".repeat(16);
        let top = Cell::new(0);
        paint_cmd_pum(
            &mut scr,
            &[key.as_str(), "ab"],
            Some(1),
            &top,
            1,
            cols,
            text_rows,
        );
        // The box is ` ` + 16 cells + ` `: 18 cells from column 0, so column 18 is untouched.
        let bg = |r: u16, c: u16| scr.cell(r, c).style.bg;
        assert_eq!(bg(8, 17), crossterm::style::Color::DarkGrey);
        assert_ne!(bg(8, 18), crossterm::style::Color::DarkGrey);
        assert_eq!(bg(9, 17), crossterm::style::Color::DarkGrey);
        assert_ne!(bg(9, 18), crossterm::style::Color::DarkGrey);
    }

    #[test]
    fn completion_popup_shows_the_top_while_the_selection_fits() {
        let (cols, text_rows) = (40, 20);
        let frect = Rect {
            x: 0,
            y: 0,
            w: cols,
            h: text_rows,
        };
        let mut scr = screen::Screen::new(cols, text_rows);
        let items = completion(15);
        let top = Cell::new(0);
        let shown: Vec<usize> = (0..items.len()).collect();
        let view = (items.as_slice(), shown.as_slice(), 3, &top);
        paint_completion(&mut scr, view, (0, 0), frect, cols, text_rows);
        assert_eq!(row(&scr, 2, cols), "│cand00    │");
        assert_eq!(reversed(&scr, text_rows, 1), [5]);
    }
}
