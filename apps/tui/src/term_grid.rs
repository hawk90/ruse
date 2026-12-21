//! A VT terminal screen grid (F-011 slice 2), driven by the `vte` parser. A [`Grid`] is a `rows × cols`
//! matrix of styled cells with a cursor; it implements [`vte::Perform`] so `Terminal::drain` can feed raw
//! PTY bytes straight in. This replaces slice 1's line-mode `AnsiStrip` scrollback, so colors, cursor
//! addressing, erases, and the alternate screen render correctly and full-screen TUIs (vim/htop) are usable.
//!
//! Scope (slice 2): printable + wrap + CR/LF/BS/TAB; cursor CUP/CUU/CUD/CUF/CUB/CHA/VPA + save/restore; SGR
//! (16 + bright colors, truecolor, bold/dim/italic/underline/blink/reverse/conceal); erase ED/EL; alt-screen
//! (`?1049h/l`); IND/NEL/RI and SU/SD scrolling; scroll regions; insert/delete char/line; IRM (`4h`); REP
//! (`rep.rs`); DECSCNM (`?5`); DECAWM (`?7`); the DEC special graphics charset (`charset.rs`); `?25` cursor
//! visibility; settable tab stops (`tabs.rs`); DECALN; DECSTR; DECOM; answers to DA/DSR/CPR/DECRQM/OSC 10/11
//! queries (`reply.rs`). Deferred: the scrollback PAGING UI (rows accumulate here), mouse. `vte` decodes
//! UTF-8 itself, so `print` receives `char`.

#![cfg(unix)]

use std::collections::VecDeque;

use vte::{Params, Perform};

use crate::screen::CellStyle;

mod charset;
mod chunk;
mod rep;
mod reply;
mod scrollback;
mod sgr;
mod tabs;
#[cfg(test)]
use chunk::{incomplete_utf8_tail, OscTrack};
pub use chunk::{ChunkParser, SLICE_CELLS};
use scrollback::ScrollRow;
pub use scrollback::{SCROLLBACK_DEFAULT, SCROLLBACK_LIMIT};
use tabs::default_tab_stop;

/// Combining marks kept per cell; further marks are dropped (#780). xterm keeps 2 by default (up to 10 with
/// `combiningChars`); 8 covers stacked diacritics and Hebrew points with cantillation and still bounds a cell.
const COMBINING_MAX: usize = 8;

/// What one cell given text of its own counts in [`Grid::written`], against 1 for a blank (#2205): its text
/// is a `String` allocated per cell, and the erase that later clears it frees it. Bench `term_slice` at load
/// ~200: DECALN 119-146 ns a cell, a whole-screen erase 5-17 ns.
const TEXT_CELL: usize = 16;

/// One grid cell: the (usually single-char) text, its style, and whether it is the right half of a wide glyph
/// to the left (the painter skips continuations — the wide glyph already covered two columns). The default
/// is a blank in the default style, which a scrollback row is padded with past its stored cells (#1853).
#[derive(Clone, Debug, Default)]
struct GridCell {
    text: String,
    style: CellStyle,
    continuation: bool,
}

impl GridCell {
    fn blank(style: CellStyle) -> GridCell {
        GridCell {
            text: String::new(),
            style,
            continuation: false,
        }
    }
}

/// One screen row of `cols` cells.
type Row = Vec<GridCell>;

/// The cell as the painter sees it: `None` for the right half of a wide glyph.
fn visible(c: &GridCell) -> Option<(&str, &CellStyle)> {
    (!c.continuation).then_some((c.text.as_str(), &c.style))
}

/// A read-only view of one grid row, for readers outside the grid (the scrollback, #1751). A scrollback
/// row stores its cells up to the last one that is not a default-pen blank (#1853); the view pads it
/// back to its width with such blanks.
#[derive(Clone, Copy)]
pub struct RowView<'a> {
    cells: &'a [GridCell],
    width: u16,
}

impl<'a> RowView<'a> {
    /// The row's width in cells. A scrollback row keeps the width the screen had when it scrolled off.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// The cell at `col` as `(text, style)`, with [`Grid::cell`]'s meaning: `None` for a continuation cell
    /// or past the row's end, an empty string for a blank.
    pub fn cell(&self, col: u16) -> Option<(&'a str, &'a CellStyle)> {
        match self.cells.get(col as usize) {
            Some(c) => visible(c),
            None => (col < self.width).then_some(("", &scrollback::DEFAULT_PEN)),
        }
    }
}

/// A blank screen: `rows` rows of `cols` default cells.
fn blank_screen(rows: u16, cols: u16) -> Vec<Row> {
    vec![vec![GridCell::default(); cols as usize]; rows as usize]
}

/// The key-encoding modes the child set (#1743), which `pty::encode_key` follows. One set for both
/// screens, as in xterm; RIS resets them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModes {
    /// DECCKM (`CSI ? 1 h`): the unmodified cursor keys and Home/End send `SS3 A`, not `CSI A`.
    pub app_cursor: bool,
    /// DECKPAM (`ESC =`) set, DECKPNM (`ESC >`) reset: application keypad. Recorded only: the host
    /// terminal reports keypad keys as the plain keys, so no key the encoder receives is a keypad key.
    pub app_keypad: bool,
    /// XTMODKEYS modifyOtherKeys (`CSI > 4 ; n m`): 0 off, 1 or 2. Chords with no legacy encoding (1), or
    /// every modified key (2), are sent as `CSI 27 ; <mod> ; <code> ~`.
    pub modify_other: u8,
}

/// The VT screen. `cells` holds one [`Row`] per screen row, so a scroll moves row handles, not cells
/// (#1739); `cx`/`cy` are the cursor column/row; `style` is the active SGR.
pub struct Grid {
    rows: u16,
    cols: u16,
    cells: Vec<Row>,
    cx: u16,
    cy: u16,
    style: CellStyle,
    saved: Option<SavedCursor>,
    /// The stashed MAIN screen while the alternate screen is active (`?1049h`); `None` on the main screen.
    alt: Option<Box<AltState>>,
    scrollback: VecDeque<ScrollRow>,
    /// `'scrollback'` and [`Grid::dropped_rows`] (#1847, `scrollback.rs`).
    scrollback_max: usize,
    dropped: u64,
    /// The vertical scroll region `[top, bottom]` (0-based inclusive), set by `DECSTBM` (CSI `r`). Scrolls
    /// (LF at the bottom margin, RI at the top, IL/DL) stay within it; default = the whole screen (slice 2b).
    scroll_top: u16,
    scroll_bottom: u16,
    /// Deferred wrap: a printable at the last column leaves the cursor there and arms this; the NEXT printable
    /// wraps first (so writing exactly `cols` chars does not scroll until char `cols+1`).
    wrap_next: bool,
    /// DECAWM (`CSI ? 7 h`, on by default): a printable at the right margin arms [`Grid::wrap_next`]. Reset,
    /// the cursor stays on the last column and the next printable overwrites it (#1800).
    autowrap: bool,
    /// IRM (`CSI 4 h`, #1844): a printable first shifts the rest of the line right by its width, as ICH.
    insert: bool,
    /// DECSCNM (`CSI ? 5 h`, #1844): the painter shows every cell with its reverse attribute flipped.
    reverse_screen: bool,
    /// What REP (`CSI n b`) repeats: the last graphic char printed, with its combining marks
    /// (`rep::RepGlyph`).
    rep: rep::RepGlyph,
    /// The last printable written, as `(row, col, width)` (`col` is its left half for a wide glyph): a
    /// combining mark joins it while the cursor is on it or just past it (#1822, #1830).
    last_glyph: Option<(u16, u16, u16)>,
    cursor_visible: bool,
    /// The child turned bracketed paste on (`CSI ? 2004 h`): a paste forwarded to it is wrapped in
    /// `CSI 200 ~` / `CSI 201 ~` (#600).
    bracketed_paste: bool,
    /// DECCKM, DECKPAM and modifyOtherKeys, for the key encoder (#1743).
    key_modes: KeyModes,
    /// `tabs[c]`: column `c` has a tab stop. Set by HTS, cleared by TBC, every 8 columns after RIS (#1751).
    /// One set for both screens, as in xterm.
    tabs: Vec<bool>,
    /// [`ChunkParser`] is feeding a lone 0x80..=0x9F byte (not a UTF-8 encoded U+0080..=U+009F). vte
    /// executes such a byte as an 8-bit C1 control; xterm in UTF-8 mode does not take 8-bit C1 and prints
    /// U+FFFD for the malformed byte, so [`Grid::execute`] prints that while this is set (#1750).
    lone_c1: bool,
    /// DECOM (`CSI ? 6 h`): cursor rows are relative to the scroll region and stay inside it (#1780).
    origin: bool,
    /// [`ChunkParser`] cut the current OSC at its cap, so [`Grid::osc_dispatch`] must not act on it (#1779).
    osc_cut: bool,
    /// Answers to the child's queries, waiting for [`Grid::take_replies`] (#1780).
    replies: reply::Replies,
    /// G0/G1 and SO/SI (#1802). Each screen keeps its own: the alternate screen starts with the main
    /// screen's and leaving it restores the main screen's (xterm's `?1049` does, by DECSC/DECRC).
    charsets: charset::Charsets,
    /// The `[Process exited N]` notice and the line it overlays, counted from the first row ever kept (the
    /// dropped rows included, so it stays on its line as rows drop off the top) (#1834).
    exit_notice: Option<(u64, String)>,
    /// Cells the bulk operations wrote, cleared or dropped since the grid began (wrapping): the erases (ED 3
    /// a screen-width row per scrollback row), row blanks of a scroll or IL/DL, ICH/DCH, REP, DECALN, RIS and
    /// the alternate screen's switches; a cell given text (REP, DECALN) counts [`TEXT_CELL`]. A printable is
    /// not counted, since it costs a byte of its own. [`ChunkParser::advance_slice`] ends a slice on it
    /// (#2205).
    written: usize,
}

/// What DECSC / SCOSC save and DECRC / SCORC restore (#1803): the position, the pen, DECOM and the
/// charsets, as the VT510 manual and xterm list them. The default is what DECRC restores when nothing was
/// saved: home, the default pen, DECOM reset, ASCII in G0 and G1.
#[derive(Clone, Copy, Default)]
struct SavedCursor {
    cy: u16,
    cx: u16,
    style: CellStyle,
    origin: bool,
    charsets: charset::Charsets,
}

/// The saved main-screen state during alternate-screen mode.
struct AltState {
    cells: Vec<Row>,
    cx: u16,
    cy: u16,
    style: CellStyle,
    saved: Option<SavedCursor>,
    charsets: charset::Charsets,
}

impl Grid {
    pub fn new(rows: u16, cols: u16) -> Grid {
        let (rows, cols) = (rows.max(1), cols.max(1));
        Grid {
            rows,
            cols,
            cells: blank_screen(rows, cols),
            cx: 0,
            cy: 0,
            style: CellStyle::default(),
            saved: None,
            alt: None,
            scrollback: VecDeque::new(),
            scrollback_max: SCROLLBACK_DEFAULT,
            dropped: 0,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            wrap_next: false,
            autowrap: true,
            insert: false,
            reverse_screen: false,
            rep: rep::RepGlyph::default(),
            last_glyph: None,
            cursor_visible: true,
            bracketed_paste: false,
            key_modes: KeyModes::default(),
            tabs: (0..cols as usize).map(default_tab_stop).collect(),
            lone_c1: false,
            origin: false,
            osc_cut: false,
            replies: reply::Replies::default(),
            charsets: charset::Charsets::default(),
            exit_notice: None,
            written: 0,
        }
    }

    // --- read side (the renderer) ---

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    pub fn cursor(&self) -> (u16, u16) {
        (self.cy, self.cx)
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// DECSCNM is set: the painter flips every cell's reverse attribute, blanks too (libvterm).
    pub fn reverse_screen(&self) -> bool {
        self.reverse_screen
    }

    /// The answers to the child's queries since the last call, for the PTY writer (#1780). Bounded: see
    /// `reply::REPLY_MAX`.
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.replies.take()
    }

    /// The row a cursor-addressing row parameter (1-based) lands on: relative to and clamped inside the
    /// scroll region under DECOM, else to the screen.
    fn address_row(&self, row: u16) -> u16 {
        let row = row.max(1) - 1;
        if self.origin {
            self.scroll_top.saturating_add(row).min(self.scroll_bottom)
        } else {
            row.min(self.rows - 1)
        }
    }

    /// Home the cursor: the scroll region's top-left under DECOM, else the screen's.
    fn home(&mut self) {
        self.cx = 0;
        self.cy = if self.origin { self.scroll_top } else { 0 };
        self.wrap_next = false;
    }

    /// CUU: up `n` rows, stopping at the top margin when the cursor starts at or below it, else at row 0
    /// (VT510, xterm `CursorUp`; #1801). Under DECOM the cursor is inside the region, so it stays there.
    fn cursor_up(&mut self, n: u16) {
        let top = if self.cy >= self.scroll_top {
            self.scroll_top
        } else {
            0
        };
        self.cy = self.cy.saturating_sub(n).max(top);
    }

    /// CUD: down `n` rows, stopping at the bottom margin when the cursor starts at or above it, else at the
    /// last row.
    fn cursor_down(&mut self, n: u16) {
        let bottom = if self.cy <= self.scroll_bottom {
            self.scroll_bottom
        } else {
            self.rows - 1
        };
        self.cy = self.cy.saturating_add(n).min(bottom);
    }

    /// DECSC / SCOSC.
    fn save_cursor(&mut self) {
        self.saved = Some(SavedCursor {
            cy: self.cy,
            cx: self.cx,
            style: self.style,
            origin: self.origin,
            charsets: self.charsets,
        });
    }

    /// DECRC / SCORC: restore what [`Grid::save_cursor`] saved, or the defaults when nothing was saved
    /// (VT510: home, attributes off, DECOM reset, ASCII). The pending wrap is not saved, so it is cancelled
    /// (libvterm). libvterm also homes and resets the pen with nothing saved, but saves neither DECOM nor the
    /// charsets; the grid follows the DEC manual there.
    fn restore_cursor(&mut self) {
        let s = self.saved.unwrap_or_default();
        self.cy = s.cy.min(self.rows - 1);
        self.cx = s.cx.min(self.cols - 1);
        self.style = s.style;
        self.origin = s.origin;
        self.charsets = s.charsets;
        self.wrap_next = false;
    }

    /// Set (`h`) or reset (`l`) DEC private mode `mode`.
    fn set_dec_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1049 | 1047 | 47 if on => self.enter_alt_screen(),
            1049 | 1047 | 47 => self.leave_alt_screen(),
            1 => self.key_modes.app_cursor = on,
            5 => self.reverse_screen = on,
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            2004 => self.bracketed_paste = on,
            6 => {
                self.origin = on;
                self.home();
            }
            _ => {}
        }
    }

    /// XTMODKEYS (`CSI > Pp ; Pv m`) and its reset (`CSI > Pp n`): only `Pp` 4, modifyOtherKeys, is kept.
    /// An omitted `Pv`, or `CSI > m` with no resource, restores the default (off), as xterm does; a level
    /// past 2 is ignored.
    fn set_modify_keys(&mut self, ps: &[u16], action: char) {
        let resource = ps.first().copied();
        if !matches!(resource, None | Some(4)) {
            return;
        }
        let level = if action == 'm' {
            ps.get(1).copied().unwrap_or(0)
        } else {
            0
        };
        if let Ok(level @ 0..=2) = u8::try_from(level) {
            self.key_modes.modify_other = level;
        }
    }

    /// The key-encoding modes the child set (#1743).
    pub fn key_modes(&self) -> KeyModes {
        self.key_modes
    }

    /// Whether the child enabled bracketed paste (DEC private mode 2004).
    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    /// The cell at `(row, col)` as `(text, style)`, or `None` for a continuation cell or out of bounds — the
    /// painter skips those. Blank cells return an empty string (paint a space with the cell's background).
    pub fn cell(&self, row: u16, col: u16) -> Option<(&str, &CellStyle)> {
        self.at(row, col).and_then(visible)
    }

    /// Show `text` as the child's exit notice (#1834). It is not grid text: as nvim's `TermClose` handler
    /// puts `[Process exited N]` in an overlay extmark, it is painted over the line below the cursor's (the
    /// last line when the cursor is on the bottom row), and never enters the scrollback, the
    /// Terminal-Normal text or a yank, nor moves the cursor.
    pub fn set_exit_notice(&mut self, text: String) {
        let row = usize::from((self.cy + 1).min(self.rows - 1));
        let line = (self.scrollback.len() + row) as u64;
        self.exit_notice = Some((self.dropped_rows() + line, text));
    }

    /// The exit notice and the line it overlays, a line of the scrollback-then-screen text
    /// (Terminal-Normal's document): `None` without one, or once its line dropped off the top. Clamped to
    /// the last line, which a resize can move up.
    pub fn exit_notice(&self) -> Option<(usize, &str)> {
        let (abs, text) = self.exit_notice.as_ref()?;
        let line = usize::try_from(abs.checked_sub(self.dropped_rows())?).ok()?;
        let last = self.scrollback.len() + usize::from(self.rows) - 1;
        Some((line.min(last), text.as_str()))
    }

    /// How many rows the scrollback holds (at most `'scrollback'`). The alternate screen keeps none.
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Scrollback row `index`, oldest first (`0` is the oldest kept row, `scrollback_len() - 1` the row
    /// that scrolled off last, just above screen row 0). `None` past the end.
    pub fn scrollback_row(&self, index: usize) -> Option<RowView<'_>> {
        self.scrollback.get(index).map(ScrollRow::view)
    }

    /// Every scrollback row, oldest first; `.rev()` walks up from the screen.
    pub fn scrollback(&self) -> impl DoubleEndedIterator<Item = RowView<'_>> + ExactSizeIterator {
        self.scrollback.iter().map(ScrollRow::view)
    }

    fn at(&self, row: u16, col: u16) -> Option<&GridCell> {
        (row < self.rows && col < self.cols).then(|| &self.cells[row as usize][col as usize])
    }

    /// A bulk operation wrote (cleared, dropped) `cells` cells ([`Grid::written`]).
    fn wrote(&mut self, cells: usize) {
        self.written = self.written.wrapping_add(cells);
    }

    /// [`Grid::written`].
    #[cfg(test)]
    pub(crate) fn cells_written(&self) -> usize {
        self.written
    }

    /// The whole screen's cells, as one RIS, DECALN or alternate-screen switch writes them.
    fn screen_cells(&self) -> usize {
        usize::from(self.rows) * usize::from(self.cols)
    }

    fn row_mut(&mut self, row: u16) -> &mut [GridCell] {
        &mut self.cells[row as usize]
    }

    // --- resize (window geometry / PTY winsize change) ---

    /// Reallocate to `rows × cols`, preserving the top-left overlap and clamping the cursor. Content that no
    /// longer fits is dropped (no reflow — a common simplification; slice 2b can reflow).
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        if rows == self.rows && cols == self.cols {
            return;
        }
        self.cells = remap(&self.cells, rows, cols);
        if let Some(alt) = self.alt.as_mut() {
            alt.cells = remap(&alt.cells, rows, cols);
        }
        // Tab stops on the kept columns survive; new columns get the default stops (libvterm, VTE).
        let old = self.tabs.len();
        self.tabs.truncate(cols as usize);
        self.tabs.extend((old..cols as usize).map(default_tab_stop));
        self.rows = rows;
        self.cols = cols;
        self.cx = self.cx.min(cols - 1);
        self.cy = self.cy.min(rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.wrap_next = false;
    }

    // --- write side (VT actions) ---

    /// Before cell `(row, col)` is overwritten: if it is one half of a wide glyph, blank the other half, so the
    /// glyph does not survive as a stray half (#782).
    fn split_wide(&mut self, row: u16, col: u16) {
        let (cols, i) = (self.cols as usize, col as usize);
        let line = self.row_mut(row);
        if line[i].continuation && i > 0 {
            line[i - 1] = GridCell::blank(line[i - 1].style);
        }
        if i + 1 < cols && line[i + 1].continuation {
            line[i + 1] = GridCell::blank(line[i + 1].style);
        }
    }

    /// Before an erase or shift whose edge falls between columns `col - 1` and `col`: if that edge cuts a wide
    /// glyph (`col` is its continuation), blank both halves with the current pen, as xterm's `ClearCells` /
    /// `DamagedCells` do, so no lone half survives the operation (#1734).
    fn cut_wide_at(&mut self, row: u16, col: u16) {
        if col == 0 || col >= self.cols {
            return;
        }
        let (style, i) = (self.style, col as usize);
        let line = self.row_mut(row);
        if line[i].continuation {
            line[i - 1] = GridCell::blank(style);
            line[i] = GridCell::blank(style);
        }
    }

    /// Write one glyph `text` (a char, or a char with its marks for REP) `w` columns wide at the cursor.
    fn write_glyph(&mut self, text: &str, w: u16) {
        if self.cx >= self.cols {
            return;
        }
        self.split_wide(self.cy, self.cx);
        if w == 2 && self.cx + 1 < self.cols {
            self.split_wide(self.cy, self.cx + 1);
        }
        let (style, wide, i) = (
            self.style,
            w == 2 && self.cx + 1 < self.cols,
            self.cx as usize,
        );
        let line = self.row_mut(self.cy);
        line[i] = GridCell {
            text: text.to_string(),
            style,
            continuation: false,
        };
        if wide {
            line[i + 1] = GridCell {
                text: String::new(),
                style,
                continuation: true,
            };
        }
    }

    /// Join a char to the last written glyph (#780) when it has no width of its own or continues the glyph's
    /// grapheme cluster ([`continues`]: a flag's second half, a char after a zero-width joiner, a variation
    /// selector), as nvim v0.13.0's vterm does (`vterm/state.c`, `utf_iscomposing`): only while the cursor is
    /// on that glyph's row, between its first column and the column just past it. That covers a pending wrap (the cursor stays on the last column), a
    /// right-margin overwrite with DECAWM reset, and a move back onto the glyph or its right half (#1822).
    /// The mark goes on the glyph's left half (the painter skips continuations) and the cursor goes past
    /// the glyph again, re-arming a wrap at the right margin. Returns `false` when the cursor has left the
    /// glyph (a CR, a move elsewhere) or the glyph is gone; the caller then prints the mark as a lone glyph
    /// at the cursor (#1830). At most [`COMBINING_MAX`] marks are kept per cell, so a flood of marks cannot
    /// grow one cell without bound.
    ///
    /// The cluster is measured again by the core's width model ([`glyph_cols`], INV-WIDTH), as vterm measures
    /// it (`utf_ClusterInfo_len`): `❤` and a VS16 together are two columns. A glyph that grows is written
    /// again two columns wide at its column, or, with no room left on the row, moved to the next row as a wide
    /// glyph that does not fit is (nvim v0.13.0 in a 4-column terminal: `abc❤` and a VS16 leave `abc` and
    /// `❤️`).
    fn combine(&mut self, c: char) -> bool {
        let Some((row, col, w)) = self.last_glyph else {
            return false;
        };
        let on_glyph = row == self.cy
            && (col..=col + w).contains(&self.cx)
            && self
                .at(row, col)
                .is_some_and(|cell| !cell.continuation && !cell.text.is_empty());
        if !on_glyph || !joins(&self.cells[row as usize][col as usize].text, c) {
            return false;
        }
        self.rep.push_mark(c);
        self.wrap_next = false;
        let text = &mut self.cells[row as usize][col as usize].text;
        if text.chars().count() <= COMBINING_MAX {
            text.push(c);
        }
        if w == 1 && self.cols > 1 && glyph_cols(text) == 2 {
            let joined = std::mem::take(text);
            if col + 1 >= self.cols {
                let cell = &mut self.cells[row as usize][col as usize];
                *cell = GridCell::blank(cell.style);
                self.carriage_return();
                self.line_feed();
            } else {
                self.cx = col;
            }
            self.write_glyph(&joined, 2);
            self.last_glyph = Some((self.cy, self.cx, 2));
            self.advance_past(self.cx, 2);
            return true;
        }
        self.advance_past(col, w);
        true
    }

    /// Put the cursor past a glyph `w` columns wide written at column `col`: at the right margin with
    /// DECAWM set, stay on the last column with a wrap pending; reset, stay on the glyph.
    fn advance_past(&mut self, col: u16, w: u16) {
        if col + w < self.cols {
            self.cx = col + w;
        } else if self.autowrap {
            self.cx = self.cols - 1;
            self.wrap_next = true;
        } // DECAWM reset: the cursor stays on the glyph it wrote
    }

    fn carriage_return(&mut self) {
        self.cx = 0;
        self.wrap_next = false;
    }

    /// LF / VT / FF and IND: down one row, scrolling the region at its bottom margin. It cancels a pending
    /// wrap, so the next printable lands in the new row's cursor column (libvterm).
    fn line_feed(&mut self) {
        self.wrap_next = false;
        if self.cy == self.scroll_bottom {
            self.scroll_region_up(1); // at the bottom margin: scroll the region
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    /// Set all cells of row `r` to a blank carrying the current style.
    fn blank_row(&mut self, r: u16) {
        let style = self.style;
        self.wrote(usize::from(self.cols));
        self.row_mut(r).fill(GridCell::blank(style));
    }

    /// Move rows `top..=bottom` up by `n` (at most the span); the `n` rows freed at the bottom are blanked.
    /// Rotating the slice of row handles moves `rows` pointers and clones no cell (#1739).
    fn shift_rows_up(&mut self, top: u16, bottom: u16, n: u16) {
        let n = n.min(bottom - top + 1);
        self.cells[top as usize..=bottom as usize].rotate_left(n as usize);
        for r in bottom + 1 - n..=bottom {
            self.blank_row(r);
        }
    }

    /// Move rows `top..=bottom` down by `n` (at most the span); the `n` rows freed at the top are blanked.
    fn shift_rows_down(&mut self, top: u16, bottom: u16, n: u16) {
        let n = n.min(bottom - top + 1);
        self.cells[top as usize..=bottom as usize].rotate_right(n as usize);
        for r in top..top + n {
            self.blank_row(r);
        }
    }

    /// Scroll the scroll region up by `n` rows: rows move toward the top margin, blank rows fill the bottom.
    /// When the region starts at row 0 on the main screen, the departing top rows go to scrollback, as
    /// libvterm sends them (nvim 0.12.6 `:terminal`; a status line below the region does not stop it,
    /// #1851): each keeps its cells up to the last one that is not a default-pen blank (#1853), and its row
    /// stays on screen to be blanked.
    fn scroll_region_up(&mut self, n: u16) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let n = n.min(bottom - top + 1);
        if top == 0 && self.alt.is_none() {
            for r in top..top + n {
                let departing = ScrollRow::take_written(&mut self.cells[r as usize], self.cols);
                self.scrollback.push_back(departing);
                while self.scrollback.len() > self.scrollback_max {
                    self.scrollback.pop_front();
                    self.dropped += 1;
                }
            }
        }
        self.shift_rows_up(top, bottom, n);
    }

    /// Scroll the scroll region down by `n` rows: rows move toward the bottom margin, blank rows fill the top.
    fn scroll_region_down(&mut self, n: u16) {
        self.shift_rows_down(self.scroll_top, self.scroll_bottom, n);
    }

    /// RI: up one row, scrolling the region down at its top margin; like LF it cancels a pending wrap.
    fn reverse_index(&mut self) {
        self.wrap_next = false;
        if self.cy == self.scroll_top {
            self.scroll_region_down(1); // at the top margin: scroll the region down
        } else if self.cy > 0 {
            self.cy -= 1;
        }
    }

    /// Erase the cells `[from, to)` on row `row` to a blank carrying the current style. A wide glyph cut by
    /// either edge is erased whole.
    fn erase_span(&mut self, row: u16, from: u16, to: u16) {
        let to = to.min(self.cols);
        if from >= to {
            return;
        }
        self.cut_wide_at(row, from);
        self.cut_wide_at(row, to);
        let style = self.style;
        self.wrote(usize::from(to - from));
        self.row_mut(row)[from as usize..to as usize].fill(GridCell::blank(style));
    }

    fn erase_in_line(&mut self, mode: u16) {
        match mode {
            0 => self.erase_span(self.cy, self.cx, self.cols), // cursor → EOL
            1 => self.erase_span(self.cy, 0, self.cx + 1),     // BOL → cursor
            2 => self.erase_span(self.cy, 0, self.cols),       // whole line
            _ => {}
        }
    }

    fn erase_in_display(&mut self, mode: u16) {
        match mode {
            0 => {
                self.erase_span(self.cy, self.cx, self.cols);
                for r in self.cy + 1..self.rows {
                    self.erase_span(r, 0, self.cols);
                }
            }
            1 => {
                for r in 0..self.cy {
                    self.erase_span(r, 0, self.cols);
                }
                self.erase_span(self.cy, 0, self.cx + 1);
            }
            2 => {
                for r in 0..self.rows {
                    self.erase_span(r, 0, self.cols);
                }
            }
            3 => self.erase_scrollback(), // xterm "erase saved lines": the screen stays (#781)
            _ => {}
        }
    }

    /// `IL` — insert `n` blank lines at the cursor row, pushing the rows below down within the scroll region
    /// (rows shoved past the bottom margin are lost). A no-op when the cursor is outside the region.
    fn insert_lines(&mut self, n: u16) {
        if self.cy < self.scroll_top || self.cy > self.scroll_bottom {
            return;
        }
        self.shift_rows_down(self.cy, self.scroll_bottom, n);
    }

    /// `DL` — delete `n` lines at the cursor row, pulling the rows below up within the scroll region; blank
    /// rows fill the bottom of the region.
    fn delete_lines(&mut self, n: u16) {
        if self.cy < self.scroll_top || self.cy > self.scroll_bottom {
            return;
        }
        self.shift_rows_up(self.cy, self.scroll_bottom, n);
    }

    /// `ICH` — insert `n` blank cells at the cursor, shifting the rest of the line right (cells past the right
    /// edge are lost). A wide glyph split at the cursor or pushed half off the edge is blanked whole.
    fn insert_chars(&mut self, n: u16) {
        let n = n.min(self.cols - self.cx);
        let row = self.cy;
        self.cut_wide_at(row, self.cx);
        self.cut_wide_at(row, self.cols - n);
        self.wrote(usize::from(self.cols - self.cx));
        let (style, cx, n) = (self.style, self.cx as usize, n as usize);
        let line = &mut self.row_mut(row)[cx..];
        line.rotate_right(n); // the cells pushed past the right edge come round to the cursor, then blank
        line[..n].fill(GridCell::blank(style));
    }

    /// `DCH` — delete `n` cells at the cursor, shifting the rest of the line left; blanks fill the right edge.
    /// A wide glyph only partly deleted is blanked whole.
    fn delete_chars(&mut self, n: u16) {
        let n = n.min(self.cols - self.cx);
        let row = self.cy;
        self.cut_wide_at(row, self.cx);
        self.cut_wide_at(row, self.cx + n);
        self.wrote(usize::from(self.cols - self.cx));
        let (style, cx, n) = (self.style, self.cx as usize, n as usize);
        let line = &mut self.row_mut(row)[cx..];
        line.rotate_left(n); // the deleted cells come round to the right edge, then blank
        let len = line.len();
        line[len - n..].fill(GridCell::blank(style));
    }

    fn enter_alt_screen(&mut self) {
        if self.alt.is_some() {
            return;
        }
        self.wrote(self.screen_cells());
        let cells = std::mem::replace(&mut self.cells, blank_screen(self.rows, self.cols));
        self.alt = Some(Box::new(AltState {
            cells,
            cx: self.cx,
            cy: self.cy,
            style: self.style,
            saved: self.saved,
            charsets: self.charsets,
        }));
        self.cx = 0;
        self.cy = 0;
        self.style = CellStyle::default();
    }

    fn leave_alt_screen(&mut self) {
        if let Some(alt) = self.alt.take() {
            self.wrote(self.screen_cells());
            self.cells = alt.cells;
            self.cx = alt.cx.min(self.cols - 1);
            self.cy = alt.cy.min(self.rows - 1);
            self.style = alt.style;
            self.saved = alt.saved;
            self.charsets = alt.charsets;
        }
    }

    /// DECALN (`ESC # 8`): fill the screen with `E` in the default rendition, reset the scroll region and
    /// home the cursor, as the VT100/VT510 manuals and xterm do (#1792). libvterm fills the screen but keeps
    /// the cursor, the pending wrap and the margins; the DEC behaviour is the reference here.
    fn screen_alignment(&mut self) {
        let e = GridCell {
            text: "E".to_string(),
            style: CellStyle::default(),
            continuation: false,
        };
        self.wrote(self.screen_cells() * TEXT_CELL);
        for row in &mut self.cells {
            row.fill(e.clone());
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.cx = 0;
        self.cy = 0;
        self.wrap_next = false;
    }

    /// DECSTR (`CSI ! p`, #1850): reset the modes and the pen but keep the screen, the cursor position, a
    /// pending wrap and the alternate screen, as libvterm (nvim 0.12.6 `:terminal`) and the VT510 manual
    /// do. Reset: IRM, DECOM, DECAWM (set), DECTCEM (visible), DECCKM, DECKPAM, bracketed paste, the scroll
    /// margins, the SGR pen, the charsets (G0/G1 ASCII, SI) and the DECSC state (DECRC then homes, as with
    /// nothing saved). Kept: the tab stops and DECSCNM, which the VT510 table leaves alone (libvterm
    /// resets the tab stops and keeps a saved cursor; the grid follows the DEC manual there).
    fn soft_reset(&mut self) {
        self.insert = false;
        self.origin = false;
        self.autowrap = true;
        self.cursor_visible = true;
        self.key_modes.app_cursor = false;
        self.key_modes.app_keypad = false;
        self.bracketed_paste = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.style = CellStyle::default();
        self.charsets = charset::Charsets::default();
        self.saved = None;
    }

    fn full_reset(&mut self) {
        if self.alt.is_some() {
            self.wrote(self.screen_cells()); // the alternate screen's cells are dropped too
        }
        self.alt = None;
        self.style = CellStyle::default();
        self.saved = None;
        self.cx = 0;
        self.cy = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_next = false;
        self.autowrap = true;
        self.insert = false;
        self.reverse_screen = false;
        self.rep = rep::RepGlyph::default();
        self.last_glyph = None;
        self.cursor_visible = true;
        self.bracketed_paste = false;
        self.key_modes = KeyModes::default();
        self.origin = false;
        self.charsets = charset::Charsets::default();
        self.tabs = (0..self.cols as usize).map(default_tab_stop).collect();
        self.wrote(self.screen_cells());
        self.cells = blank_screen(self.rows, self.cols);
    }
}

/// The columns a glyph (a char with the marks and chars that joined it) takes: its cluster's cells in the
/// core's one width model ([`ruse_core::cells::cluster_width`], INV-WIDTH), as nvim v0.13.0's vterm measures
/// a cluster (`utf_ClusterInfo_len().cells`): `🏳`, a lone `🇰`, `🇰🇷` and `❤️` two, `1️⃣` and `é` one, a
/// lone mark one. The screen paints it with the same model, so the two agree on every glyph.
fn glyph_cols(text: &str) -> u16 {
    if ruse_core::cells::cluster_width(text) >= 2 {
        2
    } else {
        1
    }
}

/// The columns a lone char takes as a glyph: [`glyph_cols`] of the one-char cluster, which for one char is its
/// [`ruse_core::cells::char_cells`] (a mark alone is one column, as libvterm counts it).
fn char_cols(c: char) -> u16 {
    if ruse_core::cells::char_cells(c) >= 2 {
        2
    } else {
        1
    }
}

/// Whether `c` joins the glyph `text` holds: it has no width of its own, or it continues the glyph's grapheme
/// cluster ([`continues`]). An ASCII char never joins (as before #2503; a Prepend char before it, which UAX #29
/// would join, is not handled).
fn joins(text: &str, c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    let Some(last) = text.chars().next_back() else {
        return false;
    };
    // Two chars of a plain run (CJK, kana, Hangul, Latin, Greek, Cyrillic or emoji text) never share a cluster:
    // no UAX #29 rule but GB999 applies to the pair, so the full test is skipped on the common path.
    if plain(last) && plain(c) {
        return false;
    }
    ruse_core::cells::zero_width(c) || continues(text, c)
}

/// Whether `c` is a printable char of a plain run: two such chars side by side never share a UAX #29 cluster.
/// Each is Grapheme_Cluster_Break Other (an Extended_Pictographic one joins only after a zero-width joiner,
/// which is not plain), a precomposed Hangul syllable (LV or LVT, which join only jamo), and InCB None: the
/// ranges hold no Extend, SpacingMark, Prepend, ZWJ, regional indicator, Hangul jamo, Indic consonant or
/// linker (`plain_ranges_never_share_a_cluster` checks every char against unicode-segmentation).
fn plain(c: char) -> bool {
    matches!(
        u32::from(c),
        0x20..=0x7e
            | 0xc0..=0x24f
            | 0x370..=0x3ff
            | 0x400..=0x482
            | 0x48a..=0x4ff
            | 0x3001..=0x3029
            | 0x3041..=0x3096
            | 0x30a1..=0x30fa
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xac00..=0xd7a3
            | 0xff01..=0xff60
            | 0x2600..=0x27bf
            | 0x1f300..=0x1f3fa
            | 0x1f400..=0x1f64f
            | 0x1f680..=0x1f6ff
            | 0x1f900..=0x1f9ff
    )
}

/// Whether `c` continues the grapheme cluster `text` holds (UAX #29, as nvim's vterm asks
/// `utf_iscomposing`): a flag's second regional indicator, a char after a zero-width joiner, a variation
/// selector. A char that starts a new cluster does not. The test runs on a stack copy of `text` and `c`: a
/// glyph holds at most [`COMBINING_MAX`] marks after its char, so it always fits.
fn continues(text: &str, c: char) -> bool {
    const CAP: usize = 4 * (COMBINING_MAX + 2);
    let mut buf = [0u8; CAP];
    let n = text.len();
    if n + c.len_utf8() > CAP {
        return false;
    }
    buf[..n].copy_from_slice(text.as_bytes());
    let end = n + c.encode_utf8(&mut buf[n..]).len();
    let Ok(joined) = std::str::from_utf8(&buf[..end]) else {
        return false;
    };
    let mut cursor = unicode_segmentation::GraphemeCursor::new(n, end, true);
    cursor.is_boundary(joined, 0) == Ok(false)
}

/// Copy the top-left overlap of `old` into a fresh `rows × cols` screen (blanks fill the rest). No reflow — good enough for slice 2.
/// A wide glyph left without its right half becomes a blank with the glyph's pen, as xterm and VTE do, so no
/// lone left half survives (#1785): one whose right half falls past the new right edge, and one a 1-column
/// screen held alone (all `write_glyph` can do there) once the screen widens. A 1-column screen keeps it.
fn remap(old: &[Row], rows: u16, cols: u16) -> Vec<Row> {
    let mut out = blank_screen(rows, cols);
    for (dst, src) in out.iter_mut().zip(old) {
        for (d, s) in dst.iter_mut().zip(src) {
            d.clone_from(s);
        }
        if cols == 1 {
            continue;
        }
        for c in 0..dst.len() {
            let wide = !dst[c].continuation && glyph_cols(&dst[c].text) == 2;
            if wide && !dst.get(c + 1).is_some_and(|n| n.continuation) {
                dst[c] = GridCell::blank(dst[c].style);
            }
        }
    }
    out
}

impl Perform for Grid {
    fn print(&mut self, c: char) {
        let c = self.charsets.map(c);
        if !c.is_ascii() && self.combine(c) {
            return;
        }
        // A mark with no glyph to join prints as a lone glyph one column wide, as libvterm counts it.
        let w = char_cols(c);
        // A wrap armed before DECAWM was reset still wraps, and a wide glyph that does not fit wraps even
        // with DECAWM reset (libvterm).
        if self.wrap_next {
            self.carriage_return();
            self.line_feed();
        }
        if w == 2 && self.cx + 1 >= self.cols {
            self.carriage_return();
            self.line_feed();
        }
        // A wide glyph on a 1-column screen is written one column wide (`write_glyph`).
        let written = if w == 2 && self.cx + 1 < self.cols {
            2
        } else {
            1
        };
        if self.insert {
            self.insert_chars(written); // IRM: make room first, as libvterm and xterm do
        }
        self.write_glyph(c.encode_utf8(&mut [0; 4]), w);
        self.rep.set(c);
        self.last_glyph = Some((self.cy, self.cx, written));
        self.advance_past(self.cx, w);
    }

    fn execute(&mut self, byte: u8) {
        if self.lone_c1 {
            self.print('\u{fffd}');
            return;
        }
        match byte {
            0x0a..=0x0c => self.line_feed(), // LF / VT / FF
            0x0d => self.carriage_return(),
            0x0e => self.charsets.shift(true),  // SO
            0x0f => self.charsets.shift(false), // SI
            0x09 => self.tab_forward(1),
            0x08 => {
                self.cx = self.cx.saturating_sub(1);
                self.wrap_next = false;
            }
            _ => {} // BEL and other C0: ignore
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        // The parser collects a private marker (`?`, `>`, `=`, `<`) and intermediate bytes (` `, `!`, `$`, …)
        // into `intermediates`. The only such forms handled are the queries (`reply.rs`), `CSI ? … h|l`
        // (DECSET/DECRST), DECSTR (`CSI ! p`) and XTMODKEYS (`CSI > … m|n`, #1743); any other is a different
        // control and must not run as the plain CSI — `CSI > 4 ; 2 m` is not SGR underline, `CSI > 1 u`
        // (kitty keyboard) is not restore-cursor (#776).
        let ps: Vec<u16> = params.iter().flatten().copied().collect();
        if intermediates == b">" && matches!(action, 'm' | 'n') {
            self.set_modify_keys(&ps, action);
            return;
        }
        if self.answer_csi(&ps, intermediates, action) {
            return;
        }
        if intermediates == b"?" && matches!(action, 'h' | 'l') {
            for &mode in &ps {
                self.set_dec_mode(mode, action == 'h');
            }
            return;
        }
        if intermediates == b"!" && action == 'p' {
            self.soft_reset(); // DECSTR; any parameter is ignored, as in libvterm
            return;
        }
        if !intermediates.is_empty() {
            return;
        }
        let first = ps.first().copied().unwrap_or(0);
        let n = first.max(1);
        // Any cursor movement cancels a pending wrap (xterm, VT100): `abcd` at the right margin then `CHA 2`
        // must overwrite column 2, not wrap first (#775). DECSTBM homes the cursor, so it counts too.
        if matches!(
            action,
            'A' | 'B' | 'C' | 'D' | 'E' | 'F' | 'G' | 'd' | 'r' | 'u' | 'Z'
        ) {
            self.wrap_next = false;
        }
        match action {
            'H' | 'f' => {
                let col = ps.get(1).copied().unwrap_or(1).max(1);
                self.cy = self.address_row(first);
                self.cx = (col - 1).min(self.cols - 1);
                self.wrap_next = false;
            }
            'A' => self.cursor_up(n),
            'B' => self.cursor_down(n),
            // CNL / CPL: CUD / CUU, then column 0 (xterm `CursorNextLine`), so they stop at the margins too
            // (#1821).
            'E' => {
                self.cursor_down(n);
                self.cx = 0;
            }
            'F' => {
                self.cursor_up(n);
                self.cx = 0;
            }
            'C' => self.cx = self.cx.saturating_add(n).min(self.cols - 1),
            'D' => self.cx = self.cx.saturating_sub(n),
            'G' => self.cx = (n - 1).min(self.cols - 1),
            'd' => self.cy = self.address_row(n),
            'I' => self.tab_forward(n),  // CHT
            'Z' => self.tab_backward(n), // CBT
            'g' => self.clear_tab_stops(first),
            'J' => self.erase_in_display(first),
            'K' => self.erase_in_line(first),
            'L' => self.insert_lines(n),
            'M' => self.delete_lines(n),
            '@' => self.insert_chars(n),
            'P' => self.delete_chars(n),
            'X' => self.erase_span(self.cy, self.cx, self.cx.saturating_add(n)), // ECH: erase n cells in place
            // SU / SD scroll the region whatever the cursor row, and keep the cursor and a pending wrap
            // (libvterm); SU on the whole main screen feeds the scrollback, as a LF there does.
            'S' => self.scroll_region_up(n),
            'T' => self.scroll_region_down(n),
            'b' => self.repeat_last(n), // REP
            // SM / RM: IRM is the only ANSI mode the grid keeps. Every listed mode applies, as in xterm
            // (libvterm reads only the first).
            'h' | 'l' if ps.contains(&4) => self.insert = action == 'h',
            'r' => {
                // DECSTBM: set the scroll region `[top, bottom]` (1-based, inclusive) and home the cursor.
                let top = ps.first().copied().unwrap_or(1).max(1) - 1;
                let bottom = ps.get(1).copied().filter(|&b| b != 0).unwrap_or(self.rows) - 1;
                if top < bottom && bottom < self.rows {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.home();
                }
            }
            'm' => self.apply_sgr(&params.iter().collect::<Vec<_>>()),
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            _ => {} // mouse modes etc. — later
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        if !self.osc_cut {
            self.answer_osc(params, bell_terminated);
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        // A sequence with intermediates is a different control from the plain final byte: `ESC # 8` is
        // DECALN, not DECRC, and `ESC ( H` designates a charset, not HTS (#1792). The grid runs DECALN and
        // the G0/G1 designators (#1802); the rest (DEC line size `ESC # 3`..`6`, S7C1T/S8C1T `ESC SP F`/`G`,
        // G2/G3 designators and `ESC % G`) are ignored, as libvterm leaves the screen text and cursor for them.
        if !intermediates.is_empty() {
            if intermediates == b"#" && byte == b'8' {
                self.screen_alignment();
            } else {
                self.charsets.designate(intermediates, byte);
            }
            return;
        }
        match byte {
            b'H' => self.tabs[self.cx as usize] = true, // HTS
            b'D' => self.line_feed(),                   // IND
            b'E' => {
                // NEL
                self.carriage_return();
                self.line_feed();
            }
            b'M' => self.reverse_index(),
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'c' => self.full_reset(),
            b'=' => self.key_modes.app_keypad = true, // DECKPAM
            b'>' => self.key_modes.app_keypad = false, // DECKPNM
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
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
        const FILL: &[u8] =
            "\x1b[1;1HAA한AA\x1b[2;1HBB한BB\x1b[3;1HCC한CC\x1b[4;1HDD한DD".as_bytes();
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
            assert!(!ruse_core::cells::zero_width(c), "{c:?}");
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
                // No lone half of a wide glyph, after a resize too (#1785).
                for (r, row) in g.cells.iter().enumerate() {
                    for (c, cell) in row.iter().enumerate() {
                        let wide = super::glyph_cols(&cell.text) == 2;
                        let next_cont = row.get(c + 1).is_some_and(|n| n.continuation);
                        proptest::prop_assert!(!cell.continuation || (c > 0 && !row[c - 1].continuation),
                            "orphan continuation at ({r},{c})");
                        proptest::prop_assert!(!wide || next_cont || c + 1 == row.len() && row.len() == 1,
                            "lone left half at ({r},{c})");
                    }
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
}
