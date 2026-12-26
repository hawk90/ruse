//! One window's display for a frame (#615, #616): its options resolved (window-local over global), its
//! gutter (`'signcolumn'`, `'number'` / `'relativenumber'`), the screen rows each line takes, and the
//! screen-line motions (`gj`, `gk`, `g0`, `g^`, `gm`, `g$`) and horizontal scroll (`zh`, `zl`, `zs`, `ze`,
//! `'sidescroll'`) that count in those rows, as nvim v0.12.6 does.
//!
//! Pure over the buffer bytes, a line index and the folds; the session and the renderer share it, so the
//! rows the viewport scrolls over are the rows the painter draws.

use ruse_core::View;

pub(crate) use crate::input::options::display::{
    parse_colorcolumn, parse_culopt, parse_fillchars, parse_foldcolumn, parse_signcolumn,
    ColorColumn, CursorLineOpt, FillChars, FoldColumn, SignColumn,
};
pub(crate) use crate::input::ScreenMotion;
use crate::ui::line_layout::{self, BreakAt, BriOpt, LineLayout, ListChars};
use crate::ui::window::folds::Fold;

mod fold_gutter;
mod hscroll;
mod pane_lines;
mod screen_motion;

pub(crate) use fold_gutter::*;
pub(crate) use hscroll::*;
pub(crate) use pane_lines::*;
pub(crate) use screen_motion::*;

/// The global copies of the display options that are global or global-local in nvim (#615, #616).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayGlobals {
    pub showbreak: String,
    pub listchars: String,
    pub fillchars: String,
    pub breakat: String,
    /// `'display'`, as typed.
    pub display: String,
    pub sidescroll: i64,
    pub sidescrolloff: i64,
    pub scrolljump: i64,
    /// `'cpoptions'` (its flag `n` puts a wrapped line's later rows in the number column, #2573).
    pub cpoptions: crate::input::options::cpoptions::Cpoptions,
    /// The chrome the session's profile draws (#2571): set once, at startup, from the profile.
    pub chrome: crate::ui::chrome_policy::Chrome,
    /// `'display'` was set by the user (`:set`, `:set display&`; it has no config key): its last-line marker
    /// then wins over the profile's chrome (#2571). Unreachable under the Emacs profile today (no `:set`
    /// there); an Emacs option path must clear it on `:set display&` / `:set all&`.
    pub display_set: bool,
}

impl Default for DisplayGlobals {
    fn default() -> DisplayGlobals {
        DisplayGlobals {
            showbreak: String::new(),
            listchars: line_layout::LISTCHARS_DEFAULT.into(),
            fillchars: String::new(),
            breakat: line_layout::BREAKAT_DEFAULT.into(),
            display: "lastline".into(),
            sidescroll: 1,
            sidescrolloff: 0,
            scrolljump: 1,
            cpoptions: crate::input::options::cpoptions::Cpoptions::default(),
            chrome: crate::ui::chrome_policy::Chrome::VIM,
            display_set: false,
        }
    }
}

impl DisplayGlobals {
    /// Whether `'display'` holds `uhex`: a control char shows as `<xx>`, not `^X` (#1181).
    pub(crate) fn uhex(&self) -> bool {
        self.display.split(',').any(|f| f == "uhex")
    }
}

/// How the last line shows when it does not fit (`'display'`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LastLine {
    /// `@` in the first column of each row it would take (`display=`).
    AtRows,
    /// As much as fits, `@@@` in the last row's last cells (`lastline`).
    Lastline,
    /// As much as fits, the last row `@@@` (`truncate`).
    Truncate,
    /// As much as fits, unmarked: the Emacs profile while `'display'` is not set (#2571).
    Plain,
}

/// One window's display for a frame: its options resolved and its geometry.
#[derive(Clone, Debug)]
pub(crate) struct WinView {
    pub wrap: bool,
    pub linebreak: bool,
    pub breakat: BreakAt,
    pub showbreak: String,
    pub breakindent: Option<BriOpt>,
    pub list: Option<ListChars>,
    /// `'display'` `uhex` (#1181).
    pub uhex: bool,
    pub tabstop: ruse_core::Tabs,
    pub lastline: LastLine,
    pub number: bool,
    pub relativenumber: bool,
    /// The sign column's cells (two per sign), 0 when it does not show.
    pub sign_w: usize,
    /// The number column's cells, its trailing blank included; 0 without `'number'`/`'relativenumber'`.
    pub num_w: usize,
    /// Whether signs show in the number column (`signcolumn=number`).
    pub signs_in_number: bool,
    /// The text area's width (the window's width less the gutter), at least 1: a wrapped line's first row.
    pub width: usize,
    /// What a wrapped line's later rows have beyond `width` (nvim's `win_col_off2`): the number column under
    /// `'cpoptions'` `n` with `'number'` or `'relativenumber'` (those rows start at the number column, #2573),
    /// else 0. [`WinView::widths`] is the rows' widths.
    pub col_off2: usize,
    pub sidescroll: usize,
    pub sidescrolloff: usize,
    pub leftcol: usize,
    /// Screen rows of the first line left out at the top: a cursor line taller than the window shows
    /// from the row that keeps the cursor in view.
    pub skip: usize,
    /// The cursor's buffer byte and virtual column as the viewport pass found them, so the frame's
    /// render does not lay the cursor's line out again.
    pub cursor: Option<(usize, usize)>,
    /// `'fillchars'` (#616).
    pub fill: FillChars,
    /// `'cursorlineopt'` when `'cursorline'` is on.
    pub cursorline: Option<CursorLineOpt>,
    /// `'cursorcolumn'`.
    pub cursorcolumn: bool,
    /// `'colorcolumn'`, as 0-based virtual columns (`'textwidth'` applied).
    pub colorcolumns: Vec<usize>,
    /// `'foldcolumn'` as set, and its cells this frame ([`WinView::with_folds`]).
    pub foldcolumn: FoldColumn,
    pub fold_w: usize,
    /// `'smoothscroll'`.
    pub smoothscroll: bool,
    /// A window that starts inside its top line (`skip`) marks its first row `<<<`: the profile's chrome
    /// says (#2571). A `'listchars'` `precedes` the user set marks it in every profile.
    pub skip_marker: bool,
}

/// nvim's `number_width`: the digits of the largest number shown, at least `'numberwidth'` - 1.
fn number_digits(view: &ruse_core::WindowOptions, line_count: usize, height: usize) -> usize {
    let n = if view.relativenumber && !view.number {
        height
    } else {
        line_count
    };
    let digits = n.max(1).ilog10() as usize + 1;
    digits.max(usize::try_from(view.numberwidth - 1).unwrap_or(0))
}

impl WinView {
    /// Resolve `view`'s display for a window `rect_w` x `height` over a buffer of `line_count` lines;
    /// `has_signs` says whether any line has a sign (a diagnostic).
    pub(crate) fn resolve(
        view: &View,
        g: &DisplayGlobals,
        rect_w: usize,
        height: usize,
        line_count: usize,
        has_signs: bool,
    ) -> WinView {
        let o = view.window_options();
        let sbr = o.showbreak.clone().unwrap_or_else(|| g.showbreak.clone());
        let lcs = o.listchars.as_deref().unwrap_or(&g.listchars);
        let numbered = o.number || o.relativenumber;
        let scl = parse_signcolumn(&o.signcolumn).unwrap_or(SignColumn::Auto { min: 0, max: 1 });
        let signs = usize::from(has_signs);
        let (sign_cols, signs_in_number) = match scl {
            SignColumn::No => (0, false),
            SignColumn::Yes(n) => (n, false),
            SignColumn::Auto { min, max } => (signs.min(max).max(min), false),
            SignColumn::Number if numbered => (0, true),
            SignColumn::Number => (signs, false),
        };
        let mut num_w = if numbered {
            number_digits(o, line_count, height) + 1
        } else {
            0
        };
        if signs_in_number && has_signs && num_w < 3 {
            num_w = 3; // a sign needs two cells plus the blank
        }
        let sign_w = sign_cols * 2;
        let fcs = o.fillchars.as_deref().unwrap_or(&g.fillchars);
        let textwidth = view
            .editing_options()
            .iter()
            .find_map(|e| match e {
                ruse_core::editor::EditorOption::TextWidth(n) => Some(*n),
                _ => None,
            })
            .unwrap_or(0);
        let colorcolumns = parse_colorcolumn(&o.colorcolumn)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| {
                let col = match c {
                    ColorColumn::At(n) => n,
                    // Relative to 'textwidth', and only with one.
                    ColorColumn::FromTextWidth(_) if textwidth == 0 => return None,
                    ColorColumn::FromTextWidth(n) => i64::try_from(textwidth).ok()? + n,
                };
                usize::try_from(col - 1).ok()
            })
            .collect();
        let foldcolumn = parse_foldcolumn(&o.foldcolumn).unwrap_or(FoldColumn::Fixed(0));
        let fold_w = match foldcolumn {
            FoldColumn::Fixed(n) => n,
            FoldColumn::Auto(_) => 0,
        };
        let display = &g.display;
        let has = |f: &str| display.split(',').any(|x| x == f);
        // The profile's chrome (#2571) decides the markers and the filler nvim draws by default; a value
        // the user set ('fillchars' `eob:`, 'display') wins over it.
        let chrome = g.chrome;
        let mut fill = parse_fillchars(fcs).unwrap_or_default();
        if !chrome.eob_filler && !fcs.split(',').any(|f| f.starts_with("eob:")) {
            fill.eob = ' ';
        }

        WinView {
            wrap: o.wrap,
            linebreak: o.linebreak,
            breakat: BreakAt::new(&g.breakat),
            showbreak: sbr,
            breakindent: o
                .breakindent
                .then(|| line_layout::parse_briopt(&o.breakindentopt).unwrap_or_default()),
            list: o.list.then(|| {
                line_layout::parse_listchars(lcs)
                    .or_else(|_| line_layout::parse_listchars(line_layout::LISTCHARS_DEFAULT))
                    .unwrap_or_default()
            }),
            uhex: has("uhex"),
            tabstop: view.tabs(),
            lastline: if !chrome.lastline_marker && !g.display_set {
                LastLine::Plain
            } else if has("truncate") {
                LastLine::Truncate
            } else if has("lastline") {
                LastLine::Lastline
            } else {
                LastLine::AtRows
            },
            number: o.number,
            relativenumber: o.relativenumber,
            sign_w,
            num_w,
            signs_in_number,
            width: rect_w.saturating_sub(fold_w + sign_w + num_w).max(1),
            col_off2: if g.cpoptions.has('n') { num_w } else { 0 },
            sidescroll: usize::try_from(g.sidescroll).unwrap_or(0),
            sidescrolloff: usize::try_from(
                o.sidescrolloff
                    .filter(|&n| n >= 0)
                    .unwrap_or(g.sidescrolloff),
            )
            .unwrap_or(0),
            leftcol: view.leftcol(),
            skip: 0,
            cursor: None,
            fill,
            cursorline: o
                .cursorline
                .then(|| parse_culopt(&o.cursorlineopt).ok())
                .flatten(),
            cursorcolumn: o.cursorcolumn,
            colorcolumns,
            foldcolumn,
            fold_w,
            smoothscroll: o.smoothscroll,
            skip_marker: chrome.skip_marker,
        }
    }

    /// Size an `auto` fold column for the window's `folds` (as deep as the deepest fold, at most its
    /// maximum) and narrow the text area by it.
    pub(crate) fn with_folds(mut self, folds: &[Fold]) -> WinView {
        if let FoldColumn::Auto(max) = self.foldcolumn {
            let w = deepest_fold(folds).min(max);
            self.width = (self.width + self.fold_w).saturating_sub(w).max(1);
            self.fold_w = w;
        }
        self
    }

    /// A window `width` x `height` with no gutter that does not wrap: how the renderer drew every window
    /// before #615 (its tests paint through it).
    #[cfg(test)]
    pub(crate) fn plain(width: usize, tabstop: impl Into<ruse_core::Tabs>) -> WinView {
        let tabstop = tabstop.into();
        WinView {
            wrap: false,
            linebreak: false,
            breakat: BreakAt::default(),
            showbreak: String::new(),
            breakindent: None,
            list: None,
            uhex: false,
            tabstop,
            lastline: LastLine::Lastline,
            number: false,
            relativenumber: false,
            sign_w: 0,
            num_w: 0,
            signs_in_number: false,
            width: width.max(1),
            col_off2: 0,
            sidescroll: 1,
            sidescrolloff: 0,
            leftcol: 0,
            skip: 0,
            cursor: None,
            fill: FillChars::default(),
            cursorline: None,
            cursorcolumn: false,
            colorcolumns: Vec::new(),
            foldcolumn: FoldColumn::Fixed(0),
            fold_w: 0,
            smoothscroll: false,
            skip_marker: true,
        }
    }

    /// The gutter's width: the fold column, the sign column and the number column.
    pub(crate) fn gutter(&self) -> usize {
        self.fold_w + self.sign_w + self.num_w
    }

    /// The gutter of a wrapped line's row `row`: a later row starts `col_off2` cells left of the first, in the
    /// number column under `'cpoptions'` `n` (#2573).
    pub(crate) fn row_gutter(&self, row: usize) -> usize {
        if row > 0 && self.wrap {
            self.gutter() - self.col_off2
        } else {
            self.gutter()
        }
    }

    /// The widths of a wrapped line's rows (nvim's `width1` / `width2`): the one owner of the row
    /// arithmetic ([`line_layout::RowWidths`]).
    pub(crate) fn widths(&self) -> line_layout::RowWidths {
        self.layout().row_widths()
    }

    /// The line layout options.
    pub(crate) fn layout(&self) -> line_layout::Layout<'_> {
        line_layout::Layout {
            width: self.width,
            col_off2: self.col_off2,
            tabstop: self.tabstop,
            wrap: self.wrap,
            linebreak: self.linebreak,
            breakat: &self.breakat,
            showbreak: &self.showbreak,
            breakindent: self.breakindent,
            list: self.list.as_ref(),
            uhex: self.uhex,
        }
    }

    /// Lay out `line`.
    pub(crate) fn lay<'t>(&'t self, line: impl line_layout::LineBytes<'t>) -> LineLayout<'t> {
        line_layout::layout(line, &self.layout(), &[])
    }

    /// Whether the cursor on a tab shows on its last cell (Normal mode without `'list'`).
    pub(crate) fn tab_end(&self, mode: ruse_core::Mode) -> bool {
        self.list.is_none() && mode == ruse_core::Mode::Normal
    }
}
