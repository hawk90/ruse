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
        self.replace_terminal_lines(id, snap.text, false, 0);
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
                    self.replace_terminal_lines(id, Vec::new(), false, 0);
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
                self.replace_terminal_lines(id, snap.text, true, dropped);
            }
        }
    }

    /// Replace terminal `id`'s lines with `text` ([`ruse_core::Workspace::replace_snapshot`]) and carry
    /// the folds of every View on it across, as RFC-0040 R2 orders a replace (#2074): followed and
    /// re-anchored against the old lines first, then shifted up by the `dropped` lines and re-anchored
    /// in the new ones, so no fold anchor is left dead.
    fn replace_terminal_lines(
        &mut self,
        id: DocumentId,
        text: Vec<u8>,
        follow_end: bool,
        dropped: usize,
    ) {
        let mut vf = super::view_folds::ViewFolds {
            folds: &mut self.folds,
            anchors: &mut self.fold_anchors,
            rev: &mut self.fold_rev,
        };
        vf.settle(&mut self.ed.ws, id);
        if self.ed.ws.replace_snapshot(id, text, follow_end, dropped) {
            vf.replaced(
                &mut self.ed.ws,
                id,
                super::view_folds::Replace::Snapshot { dropped },
            );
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

/// RFC-0040 slice 1 (#2074) on a terminal snapshot: the snapshot retires every anchor of the old lines,
/// so each View's folds are followed first, then shifted up by the lines the scrollback dropped and
/// anchored in the new lines, shown and hidden Views alike, with no dead fold anchor left behind.
#[cfg(test)]
mod snapshot_fold_tests {
    use ruse_core::{Command, Motion, SplitDir};

    use super::super::{Session, SessionInit, TermInfo};
    use crate::folds::Fold;

    fn numbered(from: usize, to: usize) -> Vec<u8> {
        (from..=to)
            .flat_map(|i| format!("line{i}\n").into_bytes())
            .collect()
    }

    fn closed(start: usize, end: usize) -> Fold {
        Fold {
            start,
            end,
            closed: true,
            level: 1,
        }
    }

    fn ranges(s: &Session, v: ruse_core::ViewId) -> Vec<(usize, usize)> {
        s.folds[&v].iter().map(|f| (f.start, f.end)).collect()
    }

    #[test]
    fn a_snapshot_carries_every_views_folds_by_the_dropped_lines() {
        let dir = crate::TestDir::new("i2074-snapshot");
        let mut s = Session::new(SessionInit {
            path: None,
            fmt: crate::persist::encoding::FileFormat::default(),
            initial: numbered(1, 10),
            status: String::new(),
            profile: "vim",
            term: TermInfo::default(),
            cwd: dir.to_path_buf(),
            trusted: false,
            rescue: false,
        });
        let id = s.ed.ws.focused_buffer();
        let w1 = s.ed.ws.focused_view();
        s.folds.insert(w1, vec![closed(2, 3), closed(7, 8)]);
        s.ed.ws.split(SplitDir::Horizontal);
        let w2 = s.ed.ws.focused_view();
        s.folds.insert(w2, vec![closed(5, 6)]);
        s.pre_frame(80, 24);
        // w2's window leaves for another buffer: its View is hidden, its folds anchored.
        let other = s.ed.ws.add_buffer(b"x\n".to_vec(), None);
        assert!(s.ed.ws.focus_buffer(other));
        s.ed.ws.focus_next();
        assert_eq!(s.ed.ws.focused_view(), w1);
        // `:1,2d` through w1: w2's anchors move, its stored ranges lag until it is followed.
        s.ed.ws.apply(&Command::Delete(1, Motion::Down));
        assert_eq!(s.ed.ws.focused().doc.bytes(), numbered(3, 10).as_slice());
        // One line leaves the top of the scrollback and one arrives.
        s.replace_terminal_lines(id, numbered(4, 11), true, 1);
        s.assert_fold_invariants();
        // w1 followed to 0-1 (line3-4, now gone with the dropped line) and 5-6 (line8-9, now 4-5).
        assert_eq!(ranges(&s, w1), [(4, 5)]);
        // w2 followed to 3-4 (line6-7), which the snapshot puts on 2-3: not the stale 5-6 shifted.
        assert_eq!(ranges(&s, w2), [(2, 3)]);
        // Re-anchored at the snapshot, the hidden folds follow the next edit too.
        s.ed.ws.apply(&Command::Delete(1, Motion::Down));
        s.pre_frame(80, 24);
        s.assert_fold_invariants();
        assert_eq!(ranges(&s, w1), [(2, 3)]);
        s.ed.ws.focus_next();
        assert!(s.ed.ws.focus_buffer(id));
        assert_eq!(s.ed.ws.focused_view(), w2, "the hidden View is shown again");
        s.pre_frame(80, 24);
        s.assert_fold_invariants();
        assert_eq!(ranges(&s, w2), [(0, 1)]);
        // An empty snapshot (Terminal mode) leaves no fold past its one line, and no dead anchor.
        s.replace_terminal_lines(id, Vec::new(), false, 0);
        s.pre_frame(80, 24);
        s.assert_fold_invariants();
        assert_eq!(ranges(&s, w1), []);
    }
}
