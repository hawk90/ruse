//! Terminal-Normal over a terminal's lines (#1007 slice 1): entering it fills the terminal's read-only
//! document with the grid's scrollback and screen ([`crate::term_buffer::snapshot`]), so motions, counts,
//! yanks and `/` run over them as in nvim 0.12.6. New output keeps arriving into it while a window shows
//! it (a hidden terminal takes it in one snapshot when it is shown again, #2270), and Terminal mode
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

    /// Before a frame: keep each shown terminal's lines in step with its grid. A terminal focused in
    /// Terminal mode drops them (Terminal mode paints the grid, and the next Terminal-Normal takes them
    /// afresh); a focused terminal in another mode with none yet takes them (a window switched to it); one
    /// that has them and that a window shows takes the output that arrived since, a cursor on the last line
    /// following it, as nvim's does. A terminal no window shows keeps its last snapshot while output
    /// arrives and is marked stale (#2270): the pass that shows it again (a window switch, `:b`, a split)
    /// takes the output of every pass it skipped in one snapshot, before that frame paints, and a command
    /// that focuses it mid-pass takes it then ([`Session::refresh_focused_terminal`]).
    pub(super) fn refresh_terminal_lines(&mut self) {
        let focused = self.ed.ws.focused_buffer();
        let focused_mode = self.ed.ws.focused().view.mode();
        let displayed = self.ed.ws.window_buffers();
        let ids: Vec<DocumentId> = self.terminals.keys().copied().collect();
        for id in ids {
            let has_lines = self.ed.ws.document(id).is_some_and(|d| !d.is_empty());
            if id == focused && focused_mode == Mode::Terminal {
                self.terminals_stale.remove(&id);
                if has_lines {
                    self.replace_terminal_lines(id, Vec::new(), false, 0);
                }
                continue;
            }
            if id == focused && !has_lines {
                self.terminals_stale.remove(&id);
                self.enter_terminal_lines();
                continue;
            }
            if !displayed.contains(&id) {
                if has_lines && self.terminals[&id].changed_since_snapshot() {
                    self.terminals_stale.insert(id);
                }
                continue;
            }
            self.follow_terminal_output(id);
        }
    }

    /// Mid-pass, before a command reads the focused buffer (each command of a `:`-line, each key of a
    /// `:normal`): a stale terminal ([`Session::refresh_terminal_lines`]) that a command just focused takes
    /// the output it skipped, so `:b term | %y` yanks its current lines, not those of when it was hidden
    /// (#2270). A terminal that is not stale takes nothing here.
    pub(super) fn refresh_focused_terminal(&mut self) {
        if self.terminals_stale.is_empty() {
            return;
        }
        let id = self.ed.ws.focused_buffer();
        if self.ed.ws.focused().view.mode() == Mode::Terminal || !self.terminals_stale.contains(&id)
        {
            return;
        }
        self.follow_terminal_output(id);
    }

    /// Terminal `id`, which has lines: take the output that arrived since its last snapshot, if any, a
    /// cursor on the last line following it, every other moved up by the lines the scrollback dropped
    /// meanwhile (#1847), however many passes that spans. It is no longer stale.
    fn follow_terminal_output(&mut self, id: DocumentId) {
        self.terminals_stale.remove(&id);
        let has_lines = self.ed.ws.document(id).is_some_and(|d| !d.is_empty());
        let Some(t) = self.terminals.get_mut(&id) else {
            return;
        };
        if has_lines && t.changed_since_snapshot() {
            let dropped = t.dropped_since_snapshot();
            let snap = t.take_snapshot();
            self.replace_terminal_lines(id, snap.text, true, dropped);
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
    let start = ruse_core::pos::line_start(bytes, ruse_core::BytePos(at)).0;
    let end = ruse_core::pos::line_end(bytes, ruse_core::BytePos(start)).0;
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
            trusted: None,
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

/// #2270: a terminal no window shows takes no snapshot while its output arrives; the pass that shows it
/// again takes exactly one, before that frame paints, so the window never shows stale lines. Counted, not
/// timed: the only clock is [`HANG_GUARD`] on the child's output.
#[cfg(all(test, unix))]
mod hidden_snapshot_tests {
    use std::time::{Duration, Instant};

    use ruse_core::{BytePos, DocumentId, SplitDir};

    use super::super::{Session, SessionInit, TermInfo};
    use crate::term_buffer::Terminal;

    /// The longest the child may take to print what a step waits for.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    /// A session on `x`, with `/bin/sh` running in a terminal buffer no window shows yet: the session,
    /// its scratch dir, the editing buffer and the terminal's. `None` without a PTY (sandbox).
    fn session(name: &str) -> Option<(Session, crate::TestDir, DocumentId, DocumentId)> {
        let dir = crate::TestDir::new(name);
        let mut s = Session::new(SessionInit {
            path: None,
            fmt: crate::persist::encoding::FileFormat::default(),
            initial: b"x\n".to_vec(),
            status: String::new(),
            profile: "vim",
            term: TermInfo::default(),
            cwd: dir.to_path_buf(),
            trusted: None,
            rescue: false,
        });
        let term = Terminal::spawn_detached(&["/bin/sh"], 24, 80).ok()?;
        let edit = s.ed.ws.focused_buffer();
        let id = s.ed.ws.add_buffer(Vec::new(), Some("term".into()));
        s.terminals.insert(id, term);
        Some((s, dir, edit, id))
    }

    /// Run `script` in the terminal's shell and drain its output into the grid until a line reads
    /// `mark` (the typed command echoes `mark` with quotes in it, so only the output matches).
    fn run(s: &mut Session, id: DocumentId, script: &str, mark: &str) {
        let t = s.terminals.get_mut(&id).expect("terminal");
        t.send(format!("{script}; echo {}''{}\n", &mark[..1], &mark[1..]).as_bytes());
        let start = Instant::now();
        while !grid_has_line(t.grid(), mark) {
            assert!(start.elapsed() < HANG_GUARD, "no {mark} in the grid");
            t.drain();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(t.changed_since_snapshot());
    }

    fn grid_has_line(grid: &crate::term_grid::Grid, line: &str) -> bool {
        let (rows, cols) = grid.size();
        (0..rows).any(|r| {
            let text: String = (0..cols)
                .filter_map(|c| grid.cell(r, c))
                .map(|(t, _)| if t.is_empty() { " " } else { t })
                .collect();
            text.trim_end() == line
        })
    }

    fn snapshots(s: &Session, id: DocumentId) -> u64 {
        s.terminals[&id].snapshots_taken()
    }

    fn has(s: &Session, id: DocumentId, text: &str) -> bool {
        let bytes = s.ed.ws.document(id).expect("live").bytes();
        String::from_utf8_lossy(bytes).lines().any(|l| l == text)
    }

    /// The focused window's cursor line and its buffer's line count.
    fn cursor_line(s: &Session) -> (usize, usize) {
        let p = s.ed.ws.focused();
        (p.doc.line_of(p.view.cursor()), p.doc.buffer_lines())
    }

    #[test]
    fn a_hidden_terminal_snapshots_once_when_shown_again() {
        let Some((mut s, _dir, edit, id)) = session("i2270-hidden") else {
            return; // no PTY available (sandbox)
        };
        // Shown in Terminal-Normal (a window switched to it): its lines are taken once.
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 1);
        // `:b` away: hidden. Its output arrives and many passes run: no snapshot, the old lines stay.
        assert!(s.ed.ws.focus_buffer(edit));
        s.pre_frame(80, 24);
        run(&mut s, id, "echo one", "ONE");
        for _ in 0..5 {
            s.pre_frame(80, 24);
        }
        assert_eq!(snapshots(&s, id), 1, "a hidden terminal took a snapshot");
        assert!(!has(&s, id, "ONE"));
        // `:b` back: the first pass, before its frame paints, takes the output in one snapshot.
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 2);
        assert!(has(&s, id, "ONE"), "the shown terminal kept stale lines");
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 2, "an unchanged grid is not taken again");

        // Shown again in a window that is not focused (a split): it follows its output on every pass.
        assert!(s.ed.ws.focus_buffer(edit));
        run(&mut s, id, "echo two", "TWO");
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 2);
        s.ed.ws.split(SplitDir::Horizontal);
        assert!(s.ed.ws.focus_buffer(id));
        s.ed.ws.focus_next();
        assert_eq!(s.ed.ws.focused_buffer(), edit);
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 3);
        assert!(has(&s, id, "TWO"));
        run(&mut s, id, "echo three", "THREE");
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 4);
        assert!(has(&s, id, "THREE"));
    }

    /// The one snapshot of a re-shown terminal places its view as the skipped ones would have: a cursor
    /// on the last line follows the output to the new last line, as nvim 0.12.7 shows a terminal buffer
    /// `:b` returns to (its lines were appended while hidden); a cursor on the first line stays there.
    #[test]
    fn a_reshown_terminal_places_its_cursor_as_nvim() {
        for at_end in [true, false] {
            let Some((mut s, _dir, edit, id)) = session("i2270-cursor") else {
                return; // no PTY available (sandbox)
            };
            assert!(s.ed.ws.focus_buffer(id));
            s.pre_frame(80, 24);
            let (_, lines) = cursor_line(&s);
            let to = if at_end {
                s.ed.ws.focused().doc.nth_line_start(lines - 1)
            } else {
                BytePos(0)
            };
            s.ed.ws.set_focused_cursor(to);
            assert!(s.ed.ws.focus_buffer(edit));
            s.pre_frame(80, 24);
            // More lines than the screen holds, so the scrollback grows while it is hidden.
            run(
                &mut s,
                id,
                "i=0; while [ $i -lt 40 ]; do echo L$i; i=$((i+1)); done",
                "DONE",
            );
            s.pre_frame(80, 24);
            assert_eq!(snapshots(&s, id), 1);
            assert!(s.ed.ws.focus_buffer(id));
            s.pre_frame(80, 24);
            assert_eq!(snapshots(&s, id), 2);
            let (line, now) = cursor_line(&s);
            assert!(now > lines, "the scrollback did not grow: {now} lines");
            let want = if at_end { now - 1 } else { 0 };
            assert_eq!(line, want, "at_end {at_end}");
        }
    }

    /// A full `'scrollback'` drops lines while the terminal is hidden: the one snapshot that shows it again
    /// moves a cursor on a middle line up by every line dropped meanwhile, as the skipped ones would have.
    #[test]
    fn a_reshown_terminal_moves_its_cursor_by_every_dropped_line() {
        let Some((mut s, _dir, edit, id)) = session("i2270-dropped") else {
            return; // no PTY available (sandbox)
        };
        s.terminals
            .get_mut(&id)
            .expect("terminal")
            .set_scrollback(5);
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        // Fill the scrollback, so the next lines drop the oldest, and take them while shown.
        run(
            &mut s,
            id,
            "i=0; while [ $i -lt 40 ]; do echo L$i; i=$((i+1)); done",
            "FULL",
        );
        s.pre_frame(80, 24);
        let (_, lines) = cursor_line(&s);
        assert_eq!(lines, 5 + 24, "a full scrollback and a screen");
        let at = s.ed.ws.focused().doc.nth_line_start(20);
        s.ed.ws.set_focused_cursor(at);
        assert!(s.ed.ws.focus_buffer(edit));
        s.pre_frame(80, 24);
        run(&mut s, id, "echo a; echo b", "MORE");
        s.pre_frame(80, 24);
        let dropped = s.terminals[&id].dropped_since_snapshot();
        assert!((1..20).contains(&dropped), "dropped {dropped}");
        let before = snapshots(&s, id);
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), before + 1);
        assert_eq!(cursor_line(&s).0, 20 - dropped);
    }

    /// #2533: the lines a full `'scrollback'` drops while a shown terminal's cursor sits on `30` arrive
    /// split across passes, a lowered `'scrollback'` among them: each pass moves the cursor and the top
    /// line up by that pass's drops only, so the cursor stays on `30` until its text drops, then line 1.
    #[test]
    fn drops_split_across_passes_keep_the_cursor_on_its_text() {
        let line_text = |s: &Session| {
            let p = s.ed.ws.focused();
            let bytes = p.doc.bytes();
            let start = p.doc.nth_line_start(p.doc.line_of(p.view.cursor())).0;
            let end = ruse_core::pos::line_end(bytes, BytePos(start)).0;
            String::from_utf8_lossy(&bytes[start..end]).into_owned()
        };
        // Each pass: the lines fed, and a lowered 'scrollback' before them.
        let splits: [&[(usize, Option<usize>)]; 6] = [
            &[(3, None)],
            &[(1, None), (1, None), (1, None)],
            &[(1, None), (2, None)],
            &[(2, None), (0, None), (1, None)],
            &[(1, Some(8)), (1, None)],
            &[(2, None), (2, None), (2, None)],
        ];
        for split in splits {
            let Some((mut s, _dir, _edit, id)) = session("i2533-split") else {
                return; // no PTY available (sandbox)
            };
            let tx = s.terminals.get_mut(&id).expect("terminal").feed_from_test();
            s.terminals
                .get_mut(&id)
                .expect("terminal")
                .set_scrollback(10);
            assert!(s.ed.ws.focus_buffer(id));
            s.pre_frame(80, 24);
            let feed = |s: &mut Session, lines: Vec<u8>| {
                tx.send(lines).expect("feed");
                let t = s.terminals.get_mut(&id).expect("terminal");
                while t.drain() {}
            };
            let numbers = |from: usize, n: usize| -> Vec<u8> {
                (from..from + n)
                    .flat_map(|i| format!("{i}\r\n").into_bytes())
                    .collect()
            };
            feed(&mut s, numbers(1, 50));
            s.pre_frame(80, 24);
            let line = (0..s.ed.ws.focused().doc.buffer_lines())
                .find(|&l| {
                    let at = s.ed.ws.focused().doc.nth_line_start(l);
                    s.ed.ws.set_focused_cursor(at);
                    line_text(&s) == "30"
                })
                .expect("`30` in the snapshot");
            let focus = s.ed.ws.focus();
            s.ed.ws.set_top(focus, line - 5);
            let top = s.ed.ws.focused().view.top();
            let (mut gone, mut next, mut scrollback) = (0, 100, 10);
            for &(n, lower) in split {
                // A full scrollback drops one line per line fed, and a lower limit the rows past it.
                let mut dropped = n;
                if let Some(rows) = lower {
                    s.terminals
                        .get_mut(&id)
                        .expect("terminal")
                        .set_scrollback(rows);
                    dropped += scrollback - rows;
                    scrollback = rows;
                }
                feed(&mut s, numbers(next, n));
                next += n;
                assert_eq!(s.terminals[&id].dropped_since_snapshot(), dropped);
                s.pre_frame(80, 24);
                gone += dropped;
                let want = line.saturating_sub(gone);
                assert_eq!(cursor_line(&s).0, want, "{split:?}: {gone} dropped");
                if gone <= line {
                    assert_eq!(line_text(&s), "30", "{split:?}: {gone} dropped");
                }
                let want_top = top.saturating_sub(gone);
                assert_eq!(s.ed.ws.focused().view.top(), want_top, "{split:?}");
            }
            assert!(gone >= 3, "{split:?}: {gone} dropped");
        }
    }

    /// The unnamed register's text.
    fn yanked(s: &Session) -> String {
        String::from_utf8_lossy(s.ed.ws.registers().get(None).text()).into_owned()
    }

    /// `:b term | %y` in one key: the second command reads the terminal the first one focused, so it takes
    /// its snapshot mid-pass and yanks the output that arrived while it was hidden. A terminal a window
    /// shows takes no extra snapshot mid-pass: the pre-frame one already followed it.
    #[test]
    fn a_command_after_b_reads_the_current_lines() {
        let Some((mut s, _dir, edit, id)) = session("i2270-ex-chain") else {
            return; // no PTY available (sandbox)
        };
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        assert!(s.ed.ws.focus_buffer(edit));
        s.pre_frame(80, 24);
        run(&mut s, id, "echo one", "ONE");
        let frame = s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 1);
        s.execute_ex(format!("b {} | %y", id.number()), &frame);
        assert_eq!(s.ed.ws.focused_buffer(), id);
        assert_eq!(snapshots(&s, id), 2);
        assert!(yanked(&s).lines().any(|l| l == "ONE"), "{}", yanked(&s));
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 2, "the pre-frame refresh took it again");

        // Shown in a split, not focused: its output is the pre-frame refresh's, never a mid-pass one.
        assert!(s.ed.ws.focus_buffer(edit));
        s.ed.ws.split(SplitDir::Horizontal);
        assert!(s.ed.ws.focus_buffer(id));
        s.ed.ws.focus_next();
        let frame = s.pre_frame(80, 24);
        let shown = snapshots(&s, id);
        run(&mut s, id, "echo two", "TWO");
        s.execute_ex(format!("b {} | %y", id.number()), &frame);
        assert_eq!(
            snapshots(&s, id),
            shown,
            "a shown terminal took a mid-pass snapshot"
        );
        s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), shown + 1);
    }

    /// `:normal :b term^MG`: the `G` after the buffer switch lands on the last line of the current lines,
    /// not of those of when the terminal was hidden.
    #[test]
    fn a_normal_key_after_a_switch_reads_the_current_lines() {
        let Some((mut s, _dir, edit, id)) = session("i2270-normal") else {
            return; // no PTY available (sandbox)
        };
        assert!(s.ed.ws.focus_buffer(id));
        s.pre_frame(80, 24);
        assert!(s.ed.ws.focus_buffer(edit));
        let lines = s.ed.ws.document(id).expect("live").buffer_lines();
        run(
            &mut s,
            id,
            "i=0; while [ $i -lt 40 ]; do echo L$i; i=$((i+1)); done",
            "DONE",
        );
        let frame = s.pre_frame(80, 24);
        assert_eq!(snapshots(&s, id), 1);
        s.execute_ex(format!("normal :b {}\rG", id.number()), &frame);
        assert_eq!(s.ed.ws.focused_buffer(), id);
        assert_eq!(snapshots(&s, id), 2);
        let (line, now) = cursor_line(&s);
        assert!(now > lines, "stale lines: {now}");
        assert_eq!(line, now - 1);
    }
}
