//! Terminal-Normal over a terminal's lines (#1007 slice 1): entering it fills the terminal's read-only
//! document with the grid's scrollback and screen ([`crate::term_buffer::snapshot`]), so motions, counts,
//! yanks and `/` run over them as in nvim 0.12.6. New output keeps arriving into it, and Terminal mode
//! empties it again: the grid paints while the document is empty or the view is in Terminal mode.

use ruse_core::{BytePos, DocumentId, Mode};

use super::Session;

impl Session {
    /// The focused terminal just entered Terminal-Normal (`CTRL-\ CTRL-N`, `CTRL-\ CTRL-O`): fill its
    /// document with its lines, the cursor on the grid's cursor and the window on the screen rows, as
    /// nvim places them (a cursor past its line's text lands on the line's last char).
    pub(super) fn enter_terminal_lines(&mut self) {
        let id = self.ed.ws.focused_buffer();
        let Some(t) = self.terminals.get_mut(&id) else {
            return;
        };
        let snap = t.take_snapshot();
        self.ed.ws.replace_snapshot(id, snap.text, false, 0);
        let cursor = normal_cursor(self.ed.ws.focused().doc.bytes(), snap.cursor);
        self.ed.ws.set_focused_cursor(BytePos(cursor));
        let focus = self.ed.ws.focus();
        self.ed.ws.set_top(focus, snap.top);
    }

    /// Before a frame: keep each terminal's lines in step with its grid. A terminal focused in Terminal
    /// mode drops them (Terminal mode paints the grid, and the next Terminal-Normal takes them afresh); a
    /// focused terminal in another mode with none yet takes them (a window switched to it); one that has
    /// them takes the output that arrived since, a cursor on the last line following it, as nvim's does.
    pub(super) fn refresh_terminal_lines(&mut self) {
        let focused = self.ed.ws.focused_buffer();
        let focused_mode = self.ed.ws.focused().view.mode();
        let ids: Vec<DocumentId> = self.terminals.keys().copied().collect();
        for id in ids {
            let shown = self.ed.ws.document(id).is_some_and(|d| !d.is_empty());
            if id == focused && focused_mode == Mode::Terminal {
                if shown {
                    self.ed.ws.replace_snapshot(id, Vec::new(), false, 0);
                }
                continue;
            }
            if id == focused && !shown {
                self.enter_terminal_lines();
                continue;
            }
            let Some(t) = self.terminals.get_mut(&id) else {
                continue;
            };
            if shown && t.changed_since_snapshot() {
                // Lines a full scrollback dropped since the last snapshot move the views up (#1847).
                let dropped = t.dropped_since_snapshot();
                let snap = t.take_snapshot();
                self.ed.ws.replace_snapshot(id, snap.text, true, dropped);
            }
        }
    }
}

/// `at` as a Normal-mode cursor in `bytes`: on its line's last char when it lies past the line's text.
fn normal_cursor(bytes: &[u8], at: usize) -> usize {
    let at = at.min(bytes.len());
    let start = bytes[..at]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let end = bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |i| start + i);
    if at < end {
        return at;
    }
    // Past the text: back to the start of the last char, or the line's start when it is empty.
    let line = &bytes[start..end];
    match std::str::from_utf8(line) {
        Ok(s) => s.char_indices().last().map_or(start, |(i, _)| start + i),
        Err(_) => end.saturating_sub(1).max(start),
    }
}

#[cfg(test)]
mod tests {
    use super::normal_cursor;

    #[test]
    fn a_cursor_past_the_text_lands_on_the_last_char() {
        assert_eq!(normal_cursor(b"ab\n$ \n", 3 + 2), 4);
        assert_eq!(
            normal_cursor(b"ab\n\n", 3),
            3,
            "an empty line keeps its start"
        );
        assert_eq!(normal_cursor("가\n".as_bytes(), 3), 0);
        assert_eq!(normal_cursor(b"abc\n", 1), 1);
    }
}
