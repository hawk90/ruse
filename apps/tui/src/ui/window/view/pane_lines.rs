//! A window's lines as the viewport scrolls over them: the buffer text by line, the rows each line
//! takes (wrapped, concealed) and the virtual rows and closed folds ([`PaneLines`]). Split from `window_view.rs` (#2153).

use super::WinView;
use crate::ui::line_layout;
use crate::ui::window::folds::Fold;
use crate::ui::window::line_index::LineIndex;
use crate::ui::window::viewport::Lines;

/// A buffer's text by line, over its line index.
#[derive(Clone, Copy)]
pub(crate) struct PaneText<'a> {
    pub bytes: &'a [u8],
    pub idx: &'a LineIndex,
}

impl<'a> PaneText<'a> {
    /// The number of lines (the slot after a final newline is no line, #677).
    pub(crate) fn line_count(&self) -> usize {
        let end =
            ruse_core::motion::off_phantom(self.bytes, ruse_core::BytePos(self.bytes.len())).0;
        self.idx.line_of(end) + 1
    }

    /// Line `l`'s text, without its newline. Its bytes need not be UTF-8: the layout shows a byte that is
    /// not as `<ff>` (#1251).
    pub(crate) fn line(&self, l: usize) -> &'a [u8] {
        let s = self.idx.nth_line_start(l).min(self.bytes.len());
        let e = self.idx.nth_line_start(l + 1).min(self.bytes.len());
        let mut e = e.max(s);
        if e > s && self.bytes[e - 1] == b'\n' {
            e -= 1;
        }
        &self.bytes[s..e]
    }

    /// The first `max` bytes of line `l`: what a layout limited to the window's cells reads, so a huge line
    /// costs what the window shows. A char the cut splits shows as its bytes, past what the window shows.
    pub(crate) fn line_upto(&self, l: usize, max: usize) -> &'a [u8] {
        let line = self.line(l);
        &line[..line.len().min(max)]
    }

    /// The bytes a layout of `vcols` virtual columns reads at most, give or take long clusters.
    pub(crate) fn bytes_for(vcols: usize) -> usize {
        vcols.saturating_mul(4).saturating_add(4096)
    }

    /// The byte where line `l` starts.
    pub(crate) fn start(&self, l: usize) -> usize {
        self.idx.nth_line_start(l)
    }
}

/// The rows line `l` takes laid out up to `limit` virtual columns (a huge line costs what the window
/// shows), with the `conceal` ranges (absolute bytes, any order) that start on it hidden, as the paint
/// lays a concealed line out (#2087): a wrapped Markdown link whose URL is concealed takes fewer rows.
pub(crate) fn line_rows(
    text: PaneText<'_>,
    win: &WinView,
    l: usize,
    limit: usize,
    conceal: &[(usize, usize, Option<&str>)],
) -> usize {
    let line = text.line_upto(l, PaneText::bytes_for(limit));
    let rel = line_conceal(text, l, conceal);
    if rel.is_empty() {
        line_layout::rows_upto(line, &win.layout(), limit)
    } else {
        line_layout::layout_upto(line, &win.layout(), &rel, limit, usize::MAX).rows
    }
}

/// A concealed byte range and the text painted in its place (F-031 conceal).
pub(crate) type ConcealRange = (usize, usize, Option<&'static str>);

/// The `conceal` ranges (absolute bytes, any order) that start on line `l`, made line-relative and cut at
/// its end, as the paint passes them to the layout.
fn line_conceal<'c>(
    text: PaneText<'_>,
    l: usize,
    conceal: &[(usize, usize, Option<&'c str>)],
) -> Vec<(usize, usize, Option<&'c str>)> {
    let (ls, full) = (text.start(l), text.line(l).len());
    conceal
        .iter()
        .filter(|&&(s, e, _)| s >= ls && s < ls + full.max(1) && e > s)
        .map(|&(s, e, v)| (s - ls, (e - ls).min(full), v))
        .collect()
}

/// The lines one window scrolls over: their wrapped rows, the virtual rows below them and the closed
/// folds (the viewport's [`Lines`]).
pub(crate) struct PaneLines<'a> {
    pub text: PaneText<'a>,
    pub win: &'a WinView,
    pub folds: &'a [Fold],
    /// The same folds indexed (#841): the viewport asks per line which closed fold holds it.
    pub fold_index: &'a crate::ui::window::folds::FoldIndex,
    /// `(after_line, rows)` of the virtual blocks (images) below lines.
    pub virt: &'a [(usize, usize)],
    /// The concealed byte ranges in reach, sorted by start, with their replacement text: a line's rows are
    /// counted laid out without them, as the paint lays it out (#2087).
    pub conceal: &'a [(usize, usize, Option<&'a str>)],
    /// The line conceal reveals (the focused window's cursor line), counted unconcealed.
    pub reveal: Option<usize>,
    /// The window's height: a line's rows are counted up to it.
    pub height: usize,
}

impl<'a> PaneLines<'a> {
    /// The rows of line `l`'s text alone (no virtual rows), counted up to the window's height (nvim's
    /// `plines_win` limit), which is all the viewport reads.
    pub(crate) fn text_rows(&self, l: usize) -> usize {
        if self.win.wrap {
            let limit = self.win.widths().start(self.height.saturating_add(1));
            self.rows_within(l, limit)
        } else {
            1
        }
    }

    /// The rows of line `l` laid out up to `limit` virtual columns, its concealed ranges hidden unless it
    /// is the revealed line (#2087).
    pub(crate) fn rows_within(&self, l: usize, limit: usize) -> usize {
        let conceal = if Some(l) == self.reveal {
            &[][..]
        } else {
            self.conceal_on(l)
        };
        line_rows(self.text, self.win, l, limit, conceal)
    }

    /// The concealed ranges that start on line `l` (none on the revealed line's caller's behalf: see
    /// [`Self::rows_within`]).
    pub(crate) fn conceal_on(&self, l: usize) -> &'a [(usize, usize, Option<&'a str>)] {
        if self.conceal.is_empty() {
            return &[];
        }
        let (ls, le) = (self.text.start(l), self.text.start(l + 1));
        let from = self.conceal.partition_point(|&(s, _, _)| s < ls);
        let to = from + self.conceal[from..].partition_point(|&(s, _, _)| s < le.max(ls + 1));
        &self.conceal[from..to]
    }

    /// Line `l`'s virtual columns, laid out concealed unless it is the revealed line (#2087): what a
    /// `'smoothscroll'` row step over it counts.
    pub(crate) fn line_cols(&self, l: usize) -> usize {
        let line = self.text.line(l);
        if !self.conceals(l) {
            return self.win.lay(line).total;
        }
        let rel = line_conceal(self.text, l, self.conceal_on(l));
        line_layout::layout(line, &self.win.layout(), &rel).total
    }

    /// Whether line `l` lays out other than its plain text: it has concealed ranges and is not revealed.
    pub(crate) fn conceals(&self, l: usize) -> bool {
        Some(l) != self.reveal && !self.conceal_on(l).is_empty()
    }

    /// The rows of the virtual blocks (images) below line `l`.
    pub(crate) fn virt_rows(&self, l: usize) -> usize {
        self.virt
            .iter()
            .filter(|&&(a, _)| a == l)
            .map(|&(_, h)| h)
            .sum()
    }
}

impl Lines for PaneLines<'_> {
    fn count(&self) -> usize {
        self.text.line_count()
    }

    fn height(&self, l: usize) -> usize {
        self.text_rows(l) + self.virt_rows(l)
    }

    fn full_height(&self, l: usize) -> usize {
        let text = if self.win.wrap {
            self.rows_within(l, usize::MAX)
        } else {
            1
        };
        text + self.virt_rows(l)
    }

    fn fold(&self, l: usize) -> Option<(usize, usize)> {
        self.fold_index.closed_range(l)
    }

    fn any_fold(&self) -> bool {
        self.fold_index.any_closed()
    }
}
