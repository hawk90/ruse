//! Terminal-Normal's text (#1007): the grid's scrollback, oldest row first, then its screen rows, as the
//! lines of the terminal's read-only document, so motions, counts, yanks and `/` work over them as in
//! nvim 0.12.6, whose terminal buffer holds the same lines. A row ends after its last written cell (a cell
//! the child never wrote is not text, a written space is), blanks before it read as spaces, and the right
//! half of a wide glyph adds nothing. Each run of styled cells becomes a [`Span`], so the text keeps the
//! child's colours.

use crate::screen::CellStyle;
use crate::syntax::highlight::Span;
use crate::vterm::grid::Grid;

/// A terminal's text as its document holds it in Terminal-Normal, with where the grid's cursor and its
/// screen sit in it.
pub struct Snapshot {
    /// One line per scrollback row, then one per screen row, each ending in `\n`.
    pub text: Vec<u8>,
    /// The cells' styles, as byte ranges of `text`; unstyled cells have none.
    pub spans: Vec<Span>,
    /// The byte the grid's cursor is on (past its line's text when it sits after it).
    pub cursor: usize,
    /// The line of screen row 0: the first line the window shows on entry.
    pub top: usize,
    /// The grid's [`Grid::dropped_rows`] when the snapshot was taken: lines dropped off the top since
    /// another snapshot are the difference, by which a line of that one moved up (#1847).
    pub dropped: u64,
}

/// Build the snapshot of `grid`.
pub fn snapshot(grid: &Grid) -> Snapshot {
    let mut out = Builder::default();
    for row in grid.scrollback() {
        out.row(row.width(), |c| row.cell(c), None);
    }
    let top = grid.scrollback_len();
    let (rows, cols) = grid.size();
    let (cy, cx) = grid.cursor();
    let mut cursor = 0;
    for r in 0..rows {
        let at = out.row(cols, |c| grid.cell(r, c), (r == cy).then_some(cx));
        if let Some(at) = at {
            cursor = at;
        }
    }
    Snapshot {
        text: out.text,
        spans: out.spans,
        cursor,
        top,
        dropped: grid.dropped_rows(),
    }
}

#[derive(Default)]
struct Builder {
    text: Vec<u8>,
    spans: Vec<Span>,
}

impl Builder {
    /// Append one row of `width` cells read through `cell`, and its `\n`. With `cursor_col`, the byte that
    /// cell starts at (the end of the row's text when the cell lies past it).
    fn row<'a>(
        &mut self,
        width: u16,
        cell: impl Fn(u16) -> Option<(&'a str, &'a CellStyle)>,
        cursor_col: Option<u16>,
    ) -> Option<usize> {
        let start = self.text.len();
        // The written cells end at the last one with text; a blank before it reads as a space.
        let end_col = (0..width)
            .rev()
            .find(|&c| cell(c).is_some_and(|(t, _)| !t.is_empty()))
            .map_or(0, |c| c + 1);
        let mut cursor = None;
        for c in 0..end_col {
            if cursor_col == Some(c) {
                cursor = Some(self.text.len());
            }
            // The right half of a wide glyph: its left half already holds the text.
            let Some((text, style)) = cell(c) else {
                continue;
            };
            let from = self.text.len();
            self.text.extend_from_slice(if text.is_empty() {
                b" "
            } else {
                text.as_bytes()
            });
            self.style(from, *style);
        }
        if cursor_col.is_some() && cursor.is_none() {
            cursor = Some(self.text.len());
        }
        self.text.push(b'\n');
        debug_assert!(self.text.len() > start);
        cursor
    }

    /// Style the bytes from `from` to the end of the text, extending the last span when it is the same
    /// style and touches them.
    fn style(&mut self, from: usize, style: CellStyle) {
        let to = self.text.len();
        if style == CellStyle::default() {
            return;
        }
        if let Some(last) = self.spans.last_mut() {
            if last.end == from && last.style == style {
                last.end = to;
                return;
            }
        }
        self.spans.push(Span {
            start: from,
            end: to,
            style,
            conceal: false,
            virt: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vterm::grid::ChunkParser;

    fn grid_after(rows: u16, cols: u16, bytes: &[u8]) -> Grid {
        let mut grid = Grid::new(rows, cols);
        let mut parser = ChunkParser::new();
        parser.advance(&mut grid, bytes);
        grid
    }

    fn lines(s: &Snapshot) -> Vec<&str> {
        std::str::from_utf8(&s.text).unwrap().lines().collect()
    }

    /// nvim: every screen row is a line, unwritten cells are not text, a written trailing space is.
    #[test]
    fn screen_rows_become_lines_trimmed_after_the_last_written_cell() {
        let g = grid_after(4, 10, b"ab  c\r\n$ ");
        let s = snapshot(&g);
        assert_eq!(lines(&s), vec!["ab  c", "$ ", "", ""]);
        assert_eq!(s.top, 0);
        // The cursor sits after `$ `: past the line's text, at its `\n`.
        assert_eq!(s.cursor, "ab  c\n$ ".len());
    }

    /// The rows that scrolled off come first, oldest first; `top` is the line of screen row 0.
    #[test]
    fn scrollback_rows_come_before_the_screen() {
        let g = grid_after(2, 10, b"1\r\n2\r\n3\r\n4");
        let s = snapshot(&g);
        assert_eq!(lines(&s), vec!["1", "2", "3", "4"]);
        assert_eq!(s.top, 2);
        assert_eq!(s.cursor, "1\n2\n3\n4".len());
    }

    /// #1847: a full scrollback drops its oldest row for each new one and counts it, and a lower limit
    /// drops the oldest rows past it at once (nvim 0.12.6: `seq 1 300` at 22 rows, then
    /// `:setlocal scrollback=10`, keeps 32 lines from `270`).
    #[test]
    fn a_full_or_lowered_scrollback_drops_its_oldest_rows_and_counts_them() {
        let mut g = Grid::new(2, 10);
        g.set_scrollback_max(3);
        ChunkParser::new().advance(&mut g, b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        let s = snapshot(&g);
        assert_eq!(lines(&s), vec!["2", "3", "4", "5", "6"]);
        assert_eq!((s.top, s.dropped), (3, 1));
        g.set_scrollback_max(1);
        let s = snapshot(&g);
        assert_eq!(lines(&s), vec!["4", "5", "6"]);
        assert_eq!((s.top, s.dropped), (1, 3));
        // Raising it keeps what is there; `CSI 3 J` drops the rest, and counts them too.
        g.set_scrollback_max(100);
        assert_eq!(g.scrollback_len(), 1);
        ChunkParser::new().advance(&mut g, b"\x1b[3J");
        assert_eq!((g.scrollback_len(), g.dropped_rows()), (0, 4));
        // At least one row, at most nvim's 1000000.
        g.set_scrollback_max(0);
        assert_eq!(g.scrollback_max(), 1);
        g.set_scrollback_max(usize::MAX);
        assert_eq!(g.scrollback_max(), crate::vterm::grid::SCROLLBACK_LIMIT);
    }

    /// A wide glyph is one char; the cursor on a cell maps to that cell's byte.
    #[test]
    fn a_wide_glyph_is_one_char_and_the_cursor_maps_to_its_cell() {
        let g = grid_after(1, 10, "가b\x1b[1G\x1b[2C".as_bytes());
        let s = snapshot(&g);
        assert_eq!(lines(&s), vec!["가b"]);
        assert_eq!(s.cursor, "가".len(), "column 2 is `b`");
    }

    /// Styled runs become spans over their bytes; the default style has none.
    #[test]
    fn styled_cells_become_spans() {
        let g = grid_after(1, 10, b"a\x1b[31mbc\x1b[0md");
        let s = snapshot(&g);
        assert_eq!(s.spans.len(), 1);
        assert_eq!((s.spans[0].start, s.spans[0].end), (1, 3));
        assert_ne!(s.spans[0].style, CellStyle::default());
    }
}
