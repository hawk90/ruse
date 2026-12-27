//! The keys the session queues for itself and the undo steps around them (#1496): the split Alt chord's
//! key half, the macro replay queue and its one undo block, the undo sync before a typed key, and the
//! CTRL-C interrupt that ends a replay. Split from `session.rs`.

use crossterm::event::KeyEvent;
use ruse_core::{ExCmd, Mode};

use super::Session;
use crate::app::dispatch::{note_ex, place_cursor};

impl Session {
    /// Whether keys of a macro replay are still to run (the event loop paints less often meanwhile).
    pub(crate) fn replaying(&self) -> bool {
        self.macros.replay_pending()
    }

    /// The event loop read a typed key (`from_replay` false, not a Release) or a bracketed paste: the next
    /// painted pass ingests one step, so the key paints after one step instead of a whole budget (rule 2
    /// of RFC-0038's #2237 amendment).
    pub(crate) fn mark_typed(&mut self, key: Option<KeyEvent>) {
        if key.is_none_or(|k| k.kind != crossterm::event::KeyEventKind::Release) {
            self.typed_pass = true;
        }
    }

    /// Arm the scheduler (the loop's event source exists): a wake may signal it, and an ingest asks
    /// whether input is ready, the CTRL-C check's read-ahead first, then `tty` (RFC-0038's #2237
    /// amendment, rule 1).
    pub(crate) fn arm_scheduler(&mut self, tty: fn() -> bool) {
        self.sched.arm(Box::new(move || {
            crate::platform::terminal::breakcheck::input_ready(tty)
        }));
    }

    /// The [`crate::sched::Cut`] for this pass's ingest, taking the typed-key mark (rule 2). Neither rule
    /// applies while a replay is pending: its painted passes keep the full budget, and the input the
    /// CTRL-C check read ahead waits for the replay to end anyway. Neither applies to an unarmed
    /// scheduler either (a headless session): [`crate::sched::Scheduler::ingest_cut`] checks that.
    pub(super) fn take_cut(&mut self) -> crate::sched::Cut {
        let typed = std::mem::take(&mut self.typed_pass);
        let replaying = self.replaying();
        crate::sched::Cut {
            one_step: typed && !replaying,
            on_input: !replaying,
        }
    }

    /// The next key the session queued for itself, if any, with its `from_replay` flag: the key half of a
    /// split Alt chord (typed, #896), else the next key of a macro replay (`@{reg}`, `@:`). The caller runs
    /// a full frame before each one and feeds it to [`Session::on_key`] before reading the terminal.
    pub(crate) fn next_queued(&mut self) -> Option<(KeyEvent, bool)> {
        if let Some(k) = self.meta_tail.take() {
            return Some((k, false));
        }
        // CTRL-C between two replayed keys stops the replay (a runaway macro, #787 / #898).
        if self.macros.replay_pending() && ruse_core::interrupt::breakcheck() {
            self.settle_interrupt();
            return None;
        }
        self.place_line_run();
        let next = self.macros.next_replay();
        if next.is_none() {
            self.end_macro_undo();
        }
        next.map(|k| (k, true))
    }

    /// A linewise-Visual `@{reg}` runs on each line from its column 0 (#2408): when the replay starts its
    /// next line, put the cursor there ([`line_run_start`]). Both replay loops call it before a key: the
    /// event loop's ([`Session::next_queued`]) and a `:normal`'s ([`Session::nested_key`]).
    pub(super) fn place_line_run(&mut self) {
        if let Some(line) = self.macros.next_line_run() {
            let at = line_run_start(self.ed.ws.focused().doc.bytes(), line);
            place_cursor(&mut self.ed.ws, &mut self.ed.recorded, at);
        }
    }

    /// Close the undo block a macro replay opened ([`Session::macro_undo`]).
    pub(super) fn end_macro_undo(&mut self) {
        if let Some(doc) = self.macro_undo.take() {
            if let Some(mut d) = self.ed.ws.document_mut(doc) {
                d.end_undo_block();
            }
            note_ex(ExCmd::End, &mut self.ed.recorded);
        }
    }

    /// Vim's undo sync before a TYPED key (#678): a key read outside text entry, or by an `i_CTRL-O`
    /// one-shot, begins a new command, so its change is an undo step of its own; Insert keeps typing in one
    /// step, except the text typed after an `i_CTRL-O` command returns (a new insert). Keys that were not
    /// typed (a macro replay, `:normal`) never sync. The Emacs profile keeps its grouping (consecutive edits
    /// until a motion).
    pub(super) fn sync_undo_before_typed(&mut self) {
        if self.emacs_profile {
            return;
        }
        let mode = self.ed.ws.focused().view.mode();
        let entry = matches!(mode, Mode::Insert | Mode::Replace | Mode::VirtualReplace);
        if !entry || self.engine.in_one_shot() || self.engine.insert_resumed() {
            // Recorded when it closes a group, so a replay's `u` undoes what it undid live (RFC-0020).
            if !self.ed.ws.focused().doc.history().is_synced() {
                note_ex(ExCmd::UndoSync, &mut self.ed.recorded);
            }
            self.ed.ws.focused_doc_mut().sync_undo();
        }
    }

    /// After a key: if CTRL-C interrupted what it ran ([`ruse_core::interrupt`]), every loop on the way out
    /// has stopped; drop the keys still to replay (nvim flushes typeahead on `got_int`), close the replay's
    /// undo step, say so, and clear the interrupt for the next command.
    pub(super) fn settle_interrupt(&mut self) {
        if ruse_core::interrupt::take() {
            self.macros.interrupt_replay();
            self.end_macro_undo();
            // The dropped keys were the typeahead: a run they left open ends here (#1650).
            self.ed.ws.set_typeahead(false);
            // A search already said so, as an error (#1670).
            let said =
                self.ed.status.is_error() && self.ed.status.text() == super::commands::INTERRUPTED;
            if !said {
                self.ed.status.info("Interrupted");
            }
        }
    }
}

/// Where a line run's 0-based `line` starts in `b`: its column 0, clamped to the last line (a line deleted
/// by the run's earlier lines runs on the last line, as in Vim). A final `\n` ends the last line; it does
/// not start another.
fn line_run_start(b: &[u8], line: usize) -> usize {
    let lines = ruse_core::text::pos::count_newlines(b) + usize::from(b.last() != Some(&b'\n'));
    ruse_core::text::pos::nth_line_start(b, line.min(lines.saturating_sub(1))).0
}

#[cfg(test)]
mod line_run_tests {
    use super::line_run_start;

    #[test]
    fn a_line_run_starts_at_column_0_clamped_to_the_last_line() {
        assert_eq!(line_run_start(b"", 0), 0);
        assert_eq!(line_run_start(b"", 3), 0);
        let t = b"ab\ncd\nef\n";
        assert_eq!(line_run_start(t, 0), 0);
        assert_eq!(line_run_start(t, 1), 3);
        assert_eq!(line_run_start(t, 2), 6);
        assert_eq!(
            line_run_start(t, 3),
            6,
            "past the last line: the last line, not after the final newline"
        );
        let u = b"ab\ncd";
        assert_eq!(line_run_start(u, 1), 3, "a last line without a newline");
        assert_eq!(line_run_start(u, 9), 3);
        assert_eq!(line_run_start(b"\n\n", 5), 1, "empty lines");
    }
}
