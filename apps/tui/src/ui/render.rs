//! The frame renderer: paint the workspace into a fresh `screen::Screen`, diff it against the previous
//! frame, and emit only the changed cells (F-006). Pure over the screen buffer and `Write`.

use std::io::{self, Write};

use crossterm::{queue, terminal};

use ruse_core::{Command, Mode, SelectKind, SplitDir, Workspace};

use crate::ui::layout::Rect;
use crate::ui::window::view::{PaneText, WinView};
use crate::{screen, syntax::highlight, ui::image::graphics};

mod caret;
mod chrome;
mod columns;
mod flush;
mod image;
mod status;
mod window;

pub(crate) use caret::*;
pub(crate) use chrome::*;
#[cfg(test)]
use columns::*;
pub(crate) use flush::*;
use image::*;
pub(crate) use status::OneShot;
use status::*;
pub(crate) use window::*;

/// The schema default tabstop (`editor.tab_width`), in display columns — the fixed width the renderer
/// tests paint at. Live painting reads each window's own `'tabstop'` from its `WinView`.
#[cfg(test)]
pub(crate) const TAB_WIDTH: u16 = 4;

/// The terminal grids the renderer may paint (F-011), keyed by their placeholder buffer id. Unix-only; on
/// other targets it is an empty map (there are no terminals) so `render`'s signature stays platform-neutral.
#[cfg(unix)]
pub(crate) type TermViews<'a> =
    std::collections::HashMap<ruse_core::DocumentId, &'a crate::vterm::grid::Grid>;
#[cfg(not(unix))]
pub(crate) type TermViews<'a> = std::collections::HashMap<ruse_core::DocumentId, &'a ()>;

/// Paint a terminal's VT grid into `rect` (F-011 slice 2): one grid cell per screen cell, with its full
/// style. Continuation cells (right half of a wide glyph) are skipped — the wide glyph already covered them.
/// A lone combining mark (#1830) is painted on a space, so the host terminal does not compose it onto the
/// cell to its left. Under DECSCNM (`?5`, #1844) every cell, blanks too, paints with its reverse attribute
/// flipped, as libvterm's `vterm_screen_get_cell` hands it to nvim.
///
/// A window shorter than the grid (the terminal takes its tallest window's size) shows the rows from
/// [`grid_top`], so the cursor row stays in view.
#[cfg(unix)]
fn paint_grid(cur: &mut screen::Screen, rect: Rect, grid: &crate::vterm::grid::Grid) {
    let (grows, gcols) = grid.size();
    let flip = grid.reverse_screen();
    let top = grid_top(grid, rect.h);
    for r in 0..grows.saturating_sub(top).min(rect.h) {
        for c in 0..gcols.min(rect.w) {
            if let Some((text, style)) = grid.cell(top + r, c) {
                let g = grid_cell_text(text);
                let mut style = *style;
                style.reverse ^= flip;
                cur.put_styled(rect.y + r, rect.x + c, &g, &style);
            }
        }
    }
    // The child's exit notice (#1834) overlays its line when the line is on the screen.
    if let Some((line, text)) = grid.exit_notice() {
        let row = line
            .checked_sub(grid.scrollback_len())
            .and_then(|r| u16::try_from(r).ok())
            .and_then(|r| r.checked_sub(top))
            .filter(|&r| r < grows.saturating_sub(top).min(rect.h));
        if let Some(r) = row {
            paint_overlay(cur, rect.y + r, rect.x, rect.x + gcols.min(rect.w), text);
        }
    }
}

/// The first grid row a window `height` rows tall shows: 0 when the grid fits, else the row that puts the
/// cursor on the window's last row when it would be below it. A terminal shown in several windows takes
/// the largest of their sizes, and nvim keeps the cursor in view in each of them (`adjust_topline_cursor`
/// sets the topline to `cursor - height + 1`, #2469). nvim's topline may reach into the scrollback when
/// the cursor is near the screen's top; ruse paints only the screen, so the top stops at row 0.
#[cfg(unix)]
pub(crate) fn grid_top(grid: &crate::vterm::grid::Grid, height: u16) -> u16 {
    grid.cursor().0.saturating_sub(height.max(1) - 1)
}

/// Paint `text` over row `srow` from column `x0`, in the default colours, stopping before a cluster that
/// would reach `x1`: an overlay virtual text, as nvim's `virt_text_pos = 'overlay'` extmark draws the
/// terminal's `[Process exited N]` (#1834). It covers the cells under it and nothing else.
pub(super) fn paint_overlay(cur: &mut screen::Screen, srow: u16, x0: u16, x1: u16, text: &str) {
    use unicode_segmentation::UnicodeSegmentation;
    let mut col = x0;
    for g in text.graphemes(true) {
        if col + screen::cluster_width(g) > x1 {
            break;
        }
        col = cur.put_styled(srow, col, g, &screen::CellStyle::default());
    }
}

#[cfg(all(test, unix))]
#[test]
fn decscnm_paints_every_grid_cell_reversed() {
    let mut grid = crate::vterm::grid::Grid::new(1, 3);
    crate::vterm::grid::ChunkParser::new().advance(&mut grid, b"a\x1b[7mb\x1b[m\x1b[?5h");
    let mut cur = screen::Screen::new(3, 1);
    paint_grid(
        &mut cur,
        Rect {
            x: 0,
            y: 0,
            w: 3,
            h: 1,
        },
        &grid,
    );
    let reversed: Vec<bool> = (0..3).map(|c| cur.cell(0, c).style.reverse).collect();
    assert_eq!(reversed, [true, false, true], "a, the reversed b, a blank");
}

/// #2469: a window shorter than the grid shows the rows that end on the cursor's row, as nvim's
/// `adjust_topline_cursor` keeps the cursor in each window on a terminal; one tall enough shows them all.
#[cfg(all(test, unix))]
#[test]
fn a_short_window_shows_the_grid_rows_that_end_on_the_cursor() {
    let mut grid = crate::vterm::grid::Grid::new(4, 2);
    crate::vterm::grid::ChunkParser::new().advance(&mut grid, b"a\r\nb\r\nc\r\nd");
    let shown = |h: u16| -> Vec<String> {
        let mut cur = screen::Screen::new(2, h);
        let rect = Rect {
            x: 0,
            y: 0,
            w: 2,
            h,
        };
        paint_grid(&mut cur, rect, &grid);
        (0..h)
            .map(|r| match &cur.cell(r, 0).content {
                screen::Content::Cluster(g) => g.to_string(),
                _ => " ".into(),
            })
            .collect()
    };
    assert_eq!(shown(2), ["c", "d"]);
    assert_eq!(shown(4), ["a", "b", "c", "d"]);
    assert_eq!(grid_top(&grid, 2), 2);
}

/// #1834: Terminal mode paints the exit notice over the line below the cursor, clipped to the pane, while
/// the grid holds only the child's text (nvim 0.12.7: `echo hi` then exit 3 shows `hi`, a blank row, then
/// `[Process exited 3]` on row 2 of its terminal window).
#[cfg(all(test, unix))]
#[test]
fn the_exit_notice_paints_over_the_terminal_grid() {
    let mut grid = crate::vterm::grid::Grid::new(4, 12);
    crate::vterm::grid::ChunkParser::new().advance(&mut grid, b"hi\r\n");
    grid.set_exit_notice("[Process exited 3]".into());
    let mut cur = screen::Screen::new(12, 4);
    let rect = Rect {
        x: 0,
        y: 0,
        w: 12,
        h: 4,
    };
    paint_grid(&mut cur, rect, &grid);
    let row = |r: u16| -> String {
        (0..12)
            .map(|c| match &cur.cell(r, c).content {
                screen::Content::Cluster(g) => g.clone(),
                _ => " ".into(),
            })
            .collect()
    };
    assert_eq!(row(0), "hi          ");
    assert_eq!(row(1), "            ", "the cursor's row stays blank");
    assert_eq!(row(2), "[Process exi", "clipped to the pane");
    assert_eq!(grid.cell(2, 0).map(|(t, _)| t), Some(""), "not grid text");
}

/// What a grid cell paints: a space for a blank, a lone combining mark on a space, else the cell's text.
#[cfg(unix)]
fn grid_cell_text(text: &str) -> std::borrow::Cow<'_, str> {
    match text.chars().next() {
        None => " ".into(),
        Some(base) if ruse_core::chars::cells::zero_width(base) => format!(" {text}").into(),
        Some(_) => text.into(),
    }
}

#[cfg(all(test, unix))]
#[test]
fn a_lone_combining_mark_in_a_grid_cell_paints_on_a_space() {
    assert_eq!(grid_cell_text(""), " ");
    assert_eq!(grid_cell_text("\u{301}"), " \u{301}");
    assert_eq!(grid_cell_text("e\u{301}"), "e\u{301}");
}

/// INV-WIDTH (#2503): the grid places a glyph as wide as the screen paints it, so a `🏳` or a `❤️` a child
/// prints is painted whole, followed by what the child wrote after it. Grid and screen used two width models
/// before (unicode-width per char, the core's per cluster), and the screen's second half of `🏳` was
/// overwritten by the grid's blank next cell, which blanked the glyph. Each row is nvim v0.13.0's terminal
/// line for `cat` of the text then `CSI 5 G` and `Z` (probed 2026-12-22).
#[cfg(all(test, unix))]
#[test]
fn a_grid_glyph_paints_as_wide_as_the_grid_placed_it() {
    for (text, want) in [
        ("\u{1f3f3}", "\u{1f3f3}  Z "),
        ("\u{1f1f0}", "\u{1f1f0}  Z "),
        ("\u{1f1f0}\u{1f1f7}", "\u{1f1f0}\u{1f1f7}  Z "),
        ("\u{2764}\u{fe0f}", "\u{2764}\u{fe0f}  Z "),
        (
            "\u{1f468}\u{200d}\u{1f469}",
            "\u{1f468}\u{200d}\u{1f469}  Z ",
        ),
        ("\u{5bbd}", "\u{5bbd}  Z "),
        ("e\u{301}", "e\u{301}   Z "),
    ] {
        let mut grid = crate::vterm::grid::Grid::new(1, 6);
        crate::vterm::grid::ChunkParser::new()
            .advance(&mut grid, format!("{text}\x1b[5GZ").as_bytes());
        let mut cur = screen::Screen::new(6, 1);
        let rect = Rect {
            x: 0,
            y: 0,
            w: 6,
            h: 1,
        };
        paint_grid(&mut cur, rect, &grid);
        let row: String = (0..6)
            .map(|c| match &cur.cell(0, c).content {
                screen::Content::Cluster(g) => g.to_string(),
                screen::Content::Continuation => String::new(),
                screen::Content::Blank => " ".into(),
            })
            .collect();
        assert_eq!(row, want, "{text:?}");
    }
}

/// The pattern a search command carries (turns on hlsearch for it), else `None` (F-009 #1).
pub(crate) fn search_pattern(cmd: &Command) -> Option<String> {
    match cmd {
        Command::Search { pattern, .. } => Some(pattern.clone()),
        Command::SearchNext(p) | Command::SearchPrev(p) => Some(p.clone()),
        // `gd`/`gD` resolve to this; like `*`, the landing turns on hlsearch for the whole-word pattern.
        Command::GotoFirstMatch(p) => Some(p.clone()),
        _ => None,
    }
}

/// Everything one frame paints, gathered from the session by the event loop (or by the headless session for
/// the cell-grid goldens, #905): the workspace and its windows, the command line and its menus, each shown
/// buffer's highlights and diagnostics, each window's folds, the overlays and what the bottom rows show.
#[derive(Clone, Copy)]
pub(crate) struct FrameInput<'a> {
    pub(crate) ws: &'a Workspace,
    /// The command line: its prompt (a prefix glyph, or an `input()` prompt's text), text and caret.
    pub(crate) cmd_line: Option<(&'a str, &'a str, Option<usize>)>,
    pub(crate) cmd_menu: &'a CmdMenu<'a>,
    pub(crate) status: &'a str,
    /// One per distinct buffer on screen (#1003); a window finds its own through `panes[i].doc`.
    pub(crate) docs: &'a [DocDecor<'a>],
    pub(crate) rects: &'a [Rect],
    pub(crate) wins: &'a [WinView],
    pub(crate) focus_hl: &'a [(usize, usize)],
    pub(crate) palette_rows: &'a [(String, bool)],
    /// The open picker's kept first row (#2059); `None` for the lists that keep no window (the
    /// command-line window, an LSP hover).
    pub(crate) palette_top: Option<&'a std::cell::Cell<usize>>,
    pub(crate) terminals: &'a TermViews<'a>,
    /// The focused buffer's diagnostics, which the status line counts.
    pub(crate) diagnostics: &'a [crate::lsp::Diag],
    pub(crate) completion: Option<crate::app::lsp_coordinator::CompletionView<'a>>,
    pub(crate) graphics_on: bool,
    pub(crate) image_info:
        &'a std::collections::HashMap<String, crate::ui::image::files::ImageProbe>,
    /// What each window paints of its own View (index `i` is window `i`).
    pub(crate) panes: &'a [PaneDecor<'a>],
    pub(crate) line_idx: &'a crate::ui::window::line_index::LineIndex,
    pub(crate) pane_idx: &'a crate::ui::window::line_index::PaneIndexes,
    pub(crate) showmode: bool,
    pub(crate) one_shot: Option<OneShot>,
    pub(crate) conceal_on: bool,
    pub(crate) flags: &'a str,
    pub(crate) status_serial: u64,
    pub(crate) question: bool,
    pub(crate) cmdheight: i64,
    /// Which messages too long are cut to fit (`'shortmess'` `t` and `T`).
    pub(crate) shorten: crate::ui::message::Shorten,
}

/// What one window paints of its own View, beside its buffer's text (RFC-0037 slice 2: every window
/// paints and scrolls with its own folds): the View's folds and the index of their closed ranges, the
/// same one its scroll used, and which of the frame's buffers it shows.
#[derive(Clone, Copy)]
pub(crate) struct PaneDecor<'a> {
    pub(crate) folds: &'a [crate::ui::window::folds::Fold],
    pub(crate) fold_index: &'a crate::ui::window::folds::FoldIndex,
    /// Its buffer's slot in [`FrameInput::docs`]; `None` paints it plain (a terminal grid).
    pub(crate) doc: Option<usize>,
}

/// What one buffer on screen paints in every window on it (#1003): its highlight spans over the ranges
/// those windows show, gathered once however many show it, its image blocks and its diagnostics.
#[derive(Clone, Copy)]
pub(crate) struct DocDecor<'a> {
    pub(crate) doc: ruse_core::DocumentId,
    pub(crate) spans: &'a [highlight::Span],
    pub(crate) virt_lines: &'a [highlight::VirtLine],
    pub(crate) diagnostics: &'a [crate::lsp::Diag],
    /// Its hlsearch matches over the bytes its windows show, painted in every window on it but the
    /// focused one, which paints [`FrameInput::focus_hl`] (#2086).
    pub(crate) search_hl: &'a [(usize, usize)],
    /// The active snippet's tabstops (#2359), sorted and disjoint, painted as the Visual selection is (nvim's `SnippetTabstop`
    /// and `SnippetTabstopActive` link to `Visual`) in every window on it.
    pub(crate) snippet_hl: &'a [(usize, usize)],
}

/// One painted frame: its cells, where the terminal cursor goes, and the image blocks it shows (path and
/// screen placement) for the graphics pass after the flush (F-031 slice 3b-2b).
pub(crate) struct PaintedFrame {
    pub(crate) screen: screen::Screen,
    pub(crate) caret: Caret,
    pub(crate) images: Vec<graphics::ImageBlock>,
}

/// Paint and show one frame on the terminal: [`paint_frame`] at the terminal's size, then the flush of
/// what changed and the cursor ([`flush_frame`]). Returns the image blocks for the graphics pass.
pub(crate) fn render(
    out: &mut io::Stdout,
    input: &FrameInput<'_>,
    pager: &mut crate::ui::message::Pager,
    shown: &mut Shown,
    sync: bool,
) -> io::Result<Vec<graphics::ImageBlock>> {
    let frame = paint_frame(input, pager, terminal::size().unwrap_or((80, 24)));
    flush_frame(out, frame.screen, frame.caret, shown, sync)?;
    Ok(frame.images)
}

/// Paint the whole frame for a `cols`x`rows` terminal into a fresh cell grid, with no IO: what the flush
/// diffs against the previous frame, and what the cell-grid goldens snapshot (#905).
pub(crate) fn paint_frame(
    input: &FrameInput<'_>,
    pager: &mut crate::ui::message::Pager,
    (cols, rows): (u16, u16),
) -> PaintedFrame {
    let FrameInput {
        ws,
        cmd_line,
        status,
        docs,
        rects,
        wins,
        focus_hl,
        terminals,
        diagnostics,
        graphics_on,
        image_info,
        panes,
        line_idx,
        showmode,
        one_shot,
        flags,
        status_serial,
        question,
        cmdheight,
        shorten,
        ..
    } = *input;
    // The windows, the bar and the `'cmdheight'` message rows (RFC-0027 §1.1).
    let bottom = crate::ui::layout::BottomLayout::new(rows, cmdheight);
    let text_rows = bottom.text_rows;
    let cmd_row = bottom.cmd_row();
    // Paint the whole frame into a fresh cell grid; the diff against `prev` emits only what changed.
    let mut cur = screen::Screen::new(cols, rows);
    // The focused pane's visible image blocks (path + screen placement), returned for the graphics pass
    // that draws real pixels after the cell flush (F-031 slice 3b-2b).
    let mut images: Vec<graphics::ImageBlock> = Vec::new();

    let focus = ws.focused();
    let fbytes = focus.doc.bytes();
    // The focused pane's closed folds, indexed once in `pre_frame` for its scroll, painter and caret.
    let fold_index = panes
        .get(ws.focus())
        .map_or(crate::ui::window::folds::FoldIndex::empty(), |p| {
            p.fold_index
        });
    let doc_paints = doc_paints(input);
    // The focused buffer's image blocks, which its caret's row counts.
    let virt_lines = panes
        .get(ws.focus())
        .and_then(|p| p.doc)
        .and_then(|k| docs.get(k))
        .map_or(&[][..], |d| d.virt_lines);
    let f = Focused {
        ws,
        docs: doc_paints,
        // The focused caret's buffer row — from the revision-cached line index (O(log n)) rather than an
        // O(cursor-offset) newline scan every frame. `line_idx` is refreshed on this same focused buffer.
        caret_line: line_idx.line_of(focus.view.cursor().0.min(fbytes.len())),
        focus_hl,
        panes,
        wins,
        terminals,
        graphics_on,
        image_info,
    };

    // The focused buffer's concealed ranges, which the rows above its caret count as painted (#2087).
    let focus_conceal: &[(usize, usize, Option<&str>)] = panes
        .get(ws.focus())
        .and_then(|p| p.doc)
        .and_then(|k| f.docs.get(k))
        .map_or(&[], |d| &d.conceal);
    // The focused cursor's cell in its window (the completion menu's anchor and the terminal cursor).
    let focus_cursor = || match wins.get(ws.focus()) {
        Some(win) => cursor_screen(
            PaneText {
                bytes: fbytes,
                idx: line_idx,
            },
            win,
            focus.view.top(),
            fold_index,
            virt_lines,
            focus_conceal,
            focus.view.cursor().0,
            focus.view.mode(),
        ),
        None => (0, 0),
    };

    // A layout past the text area (a terminal that shrank under the splits, #2118) paints what fits.
    let shown: Vec<Rect> = rects
        .iter()
        .map(|&r| crate::ui::layout::clip_to(r, cols, text_rows))
        .collect();
    paint_windows(&mut cur, &shown, &f, &mut images);
    draw_separators(&mut cur, rects, ws.split_dir(), cols, text_rows, wins);

    let status_input = StatusInput {
        status,
        flags,
        diagnostics,
        showmode,
        one_shot,
        question,
        status_serial,
        shorten,
    };
    let prefix = bar_prefix(ws, &status_input);
    paint_bar(&mut cur, &prefix, bottom);

    // `'display'` is global: every window holds the same `uhex`.
    let uhex = wins.first().is_some_and(|w| w.uhex);
    paint_menus(
        &mut cur,
        input,
        &focus_cursor,
        (cols, text_rows, cmd_row),
        uhex,
    );
    let (cmd_col, last) = paint_command_line(
        &mut cur,
        cmd_line,
        &prefix,
        &status_input,
        pager,
        bottom,
        (cols, rows),
        uhex,
    );

    let at_prompt = (pager.prompt != crate::ui::message::Prompt::None).then_some(last.as_str());
    let caret = terminal_caret(
        ws,
        rects,
        terminals,
        at_prompt,
        cmd_col,
        focus_cursor,
        wins.get(ws.focus()).is_none_or(|w| w.wrap),
        (cols, rows, text_rows, cmd_row),
    );
    // The flush diffs the finished grid against the previous frame and emits ONLY the changed runs (F-006
    // #1), wrapped in synchronized output when supported so a big repaint lands atomically (#3), then the
    // cursor; nothing at all when the terminal already shows this frame (#1997).
    PaintedFrame {
        screen: cur,
        caret,
        images,
    }
}

/// Each shown buffer's faces, conceal, signs and underline, once for all the windows on it (#1003), over
/// the bytes of the first window showing it and its line index (the focused buffer's, else the one the
/// viewport pass refreshed).
fn doc_paints<'a>(input: &FrameInput<'a>) -> Vec<DocPaint<'a>> {
    let FrameInput {
        ws,
        docs,
        panes,
        line_idx,
        pane_idx,
        conceal_on,
        ..
    } = *input;
    let focus = ws.focused();
    docs.iter()
        .enumerate()
        .map(|(k, d)| {
            let shown = (0..ws.window_count())
                .find(|&i| panes.get(i).and_then(|p| p.doc) == Some(k))
                .map(|i| ws.pane(i).doc);
            let rev = shown.map_or(ruse_core::Revision(0), ruse_core::Document::revision);
            let idx = pane_idx.known((focus.view.doc(), line_idx), d.doc, rev);
            DocPaint::new(d, shown, idx, conceal_on)
        })
        .collect()
}

/// The palette, the completion menu and the command line's menus. The palette and the command line's
/// menus sit just above the row their prompt is on (`cmd_row`), as nvim's wildmenu popup and `c_CTRL-D`
/// listing do (over the status line at `ch=1`); the completion menu is anchored at the focused cursor's
/// screen cell, `focus_cursor` (the same math the terminal cursor uses).
fn paint_menus(
    cur: &mut screen::Screen,
    input: &FrameInput<'_>,
    focus_cursor: &impl Fn() -> (u16, u16),
    (cols, text_rows, cmd_row): (u16, u16, u16),
    uhex: bool,
) {
    let FrameInput {
        ws,
        cmd_line,
        cmd_menu,
        rects,
        palette_rows,
        palette_top,
        completion,
        ..
    } = *input;
    paint_palette(cur, palette_rows, palette_top, cols, cmd_row);
    if let Some(menu) = completion.filter(|(items, ..)| !items.is_empty()) {
        paint_completion(
            cur,
            menu,
            focus_cursor(),
            focus_rect(ws, rects, cols, text_rows),
            cols,
            text_rows,
        );
    }
    paint_cmd_menus(cur, cmd_menu, cmd_line, (cols, cmd_row), uhex);
}

/// The command line and the message rows ([`paint_bottom`]). The command line shows control chars as
/// `^X` (`<xx>` under `uhex`; a literal `<CR>` typed with `c_CTRL-V` is `^M`) and puts the terminal caret
/// on its own caret, not at the end (F-026 line editor). Returns that caret's column, when a command line
/// is open, and the last row's text.
#[allow(clippy::too_many_arguments)]
fn paint_command_line(
    cur: &mut screen::Screen,
    cmd_line: Option<(&str, &str, Option<usize>)>,
    prefix: &BarPrefix,
    status: &StatusInput<'_>,
    pager: &mut crate::ui::message::Pager,
    bottom: crate::ui::layout::BottomLayout,
    size: (u16, u16),
    uhex: bool,
) -> (Option<usize>, String) {
    let cmd_shown = cmd_line.map(|(prefix, text, caret)| {
        let (shown, col) =
            crate::input::display_with_caret(text, caret.unwrap_or(usize::MAX), uhex);
        // The caret's screen column counts the prompt's cells.
        (
            format!("{prefix}{shown}"),
            col + crate::ui::message::width(prefix),
        )
    });
    let last = paint_bottom(
        cur,
        cmd_shown.as_ref().map(|(shown, _)| shown.as_str()),
        prefix,
        status,
        pager,
        bottom,
        size,
    );
    (cmd_shown.map(|(_, col)| col), last)
}

/// The focused window's rectangle (the text area when there is none).
fn focus_rect(ws: &Workspace, rects: &[Rect], cols: u16, text_rows: u16) -> Rect {
    rects.get(ws.focus()).copied().unwrap_or(Rect {
        x: 0,
        y: 0,
        w: cols,
        h: text_rows,
    })
}

#[cfg(test)]
mod display_tests;

/// A `LineIndex` over `bytes`, for the renderer tests.
#[cfg(test)]
fn li(bytes: &[u8]) -> crate::ui::window::line_index::LineIndex {
    crate::ui::window::line_index::LineIndex::of_text(bytes)
}

// ---- F-031 slice 0: the display-coordinate layout seam (P1/P2/P6) + faces ----

#[cfg(test)]
mod render_tests {
    use super::*;

    /// F-009 #1: a search command carries its pattern for hlsearch; other commands do not.
    #[test]
    fn search_pattern_extracts_only_from_search_commands() {
        assert_eq!(
            search_pattern(&ruse_core::Command::SearchNext("foo".into())),
            Some("foo".to_string())
        );
        assert_eq!(search_pattern(&ruse_core::Command::MoveLeft), None);
    }
}

#[cfg(test)]
mod caret_tests;
#[cfg(test)]
mod columns_tests;
#[cfg(test)]
mod flush_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod nvim_parity_tests;
#[cfg(test)]
mod window_tests;
