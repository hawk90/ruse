//! The session's input entry points (#878, #1496): [`Session::on_key`] and [`Session::on_paste`], the
//! answer to the prompt the last frame showed, and the routing of one key through its owners in the
//! order they claim it. Split from `session.rs`.

use crossterm::event::{KeyEvent, KeyEventKind};
use ruse_core::{BytePos, ExCmd, GroupKind, Mode};

use super::intercepts::{Act, Decision};
use super::{scrolloff_for, Flow, FrameCtx, Prefix, Session, Via};
use crate::app::dispatch::note_ex;
use crate::input::Feed;

impl Session {
    /// The key typed at the prompt the last frame showed (true: the key is used up). At the hit-enter
    /// prompt (#1222) it clears the message: `<CR>`, `<NL>`, `<Space>` and `CTRL-C` only do that; any other
    /// key, `<Esc>` too, then runs as typed, `:` opening the command line, as nvim v0.12.6's `wait_return`
    /// puts it back into the typeahead. At `-- More --` (#1235) the paging keys move the message and `q`
    /// ends it ([`crate::ui::message::Pager::more_key`]).
    /// Act on the key a prompt took during routing ([`Session::prompt_owns`]): answer the backwards-range,
    /// `'confirm'` or Emacs prompt, and run the `:`-line rests a finished `:s///c` loop held. Also after each
    /// key of a `:normal` pass, so a key the pass feeds answers a prompt a line inside it raised (nvim
    /// v0.12.6: `:normal :2,1d|3d^My` swaps and runs `3d`).
    pub(super) fn settle_prompt_answer(&mut self, frame: &FrameCtx) {
        if let Some(key) = self.swap_answer.take() {
            if let Some(prompt) = self.swap.take() {
                self.answer_swap(prompt, key, frame);
            } else if let Some(prompt) = self.changed_prompt.take() {
                self.answer_changed(prompt, key, frame);
            } else if let Some(prompt) = self.emacs_prompt.take() {
                self.answer_emacs(prompt, key);
            }
        }
        if let Some(rests) = self.confirm_rests.take() {
            self.after_confirm(rests, frame);
        }
    }

    pub(super) fn answer_prompt(&mut self, key: KeyEvent) -> bool {
        use crate::ui::message::{Answer, Prompt};
        let prompt = std::mem::take(&mut self.pager.prompt);
        let answer = match prompt {
            Prompt::None => return false,
            Prompt::HitEnter => self.pager.hit_enter_key(key),
            Prompt::More => self.pager.more_key(key),
        };
        // Output left at `-- More --` keeps for `g<` only the rows that were on the screen (E21).
        if prompt == Prompt::More && answer != Answer::Stay {
            self.ed.status.keep_seen(self.pager.seen(), self.pager.cols);
        }
        match answer {
            Answer::Stay => true,
            Answer::Done => {
                self.ed.status.clear();
                true
            }
            Answer::DoneThenRun => {
                self.ed.status.clear();
                false
            }
        }
    }

    /// Route one key through the session (#878): the macro state machine, the LSP hover / completion
    /// intercepts, a `:s///c` confirm loop, an open picker, a terminal buffer, the session prefixes and
    /// chords, `H`/`M`/`L`, and finally the input engine and its resolution. `frame` is the frame built
    /// for this key by [`Session::pre_frame`].
    pub(crate) fn on_key(
        &mut self,
        raw_key: KeyEvent,
        from_replay: bool,
        frame: &FrameCtx,
    ) -> Flow {
        // One input, numbered for the log's cause chain (RFC-0040 R6); a key's release is none.
        if raw_key.kind != KeyEventKind::Release {
            self.begin_input(if from_replay { "replayed_key" } else { "key" });
        }
        let status_before = self.ed.status.serial();
        let replayed_before = self.macros.replay_pending();
        self.last_input = std::time::Instant::now();
        self.auto_saved_since_input = false;
        if !from_replay {
            // A typed key comes after any replay drained; a block left open would join this key's change.
            self.end_macro_undo();
            self.sync_undo_before_typed();
        }
        let ro_watch = self.readonly.watch(&self.ed.ws, &self.ed.files);
        let trace_before = (self.ed.recorded.len(), self.ed.ws.focused_buffer());
        // A replayed key's edits are the macro's (INV-ORIGIN, #880).
        self.key_typed = !from_replay;
        let cmdline_open = self.engine.cmdline().is_some();
        // The line a `:`, `/` or `?` command line holds: nvim leaves it on the message row once it has
        // run and given no message (E45).
        let typed = self
            .engine
            .cmdline()
            .filter(|(c, _, _)| matches!(c, ':' | '/' | '?'))
            .map(|(c, text, _)| format!("{c}{text}"));
        // A replayed key is typeahead, and stays so while more of the replay is queued; a typed key is
        // not, so it never continues a run the replay left open (#1650).
        self.ed.ws.set_typeahead(from_replay);
        self.stamp_buffer_use();
        let want_before = (
            self.ed.ws.focused_view(),
            self.ed.ws.focused().view.curswant(),
        );
        self.route_as(raw_key, from_replay, frame);
        // nvim's main loop takes a closed fold at either end of the Visual area whole after each command it
        // runs, typed or replayed from a macro (`normal_check_folds`, #2555); then it measures the wanted
        // column from the adjusted cursor if the command set the column (`update_curswant`).
        let want_now = (
            self.ed.ws.focused_view(),
            self.ed.ws.focused().view.curswant(),
        );
        self.visual_over_folds((want_now == want_before).then_some(want_now.1));
        self.ed
            .ws
            .set_typeahead(from_replay && self.macros.replay_pending());
        self.key_typed = false;
        self.stamp_buffer_use();
        // A command line that closes with no new message (`<Esc>`, CTRL-C, `<BS>` on an empty line, a
        // command that gives none) leaves the message row empty, as nvim v0.12.6's does: the message it
        // covered is not shown again (#1677). The history keeps it. A line that ran (`<CR>`) stays on the
        // row instead, as nvim's typed `:set ts=4` and `/def` do (#1678).
        // A command that gave only an empty message (`:e` under `'shortmess'` `F`) leaves it too.
        if cmdline_open
            && self.engine.cmdline().is_none()
            && (self.ed.status.serial() == status_before || self.ed.status.text().is_empty())
        {
            match typed.filter(|_| ran_line(raw_key)) {
                Some(line) => self.ed.status.leave_typed(line),
                None => self.ed.status.clear(),
            }
        }
        self.readonly
            .warn(ro_watch, &self.ed.ws, &mut self.ed.status);
        self.trace_watch
            .after_input(trace_before, &mut self.ed.ws, &mut self.ed.recorded);
        if !from_replay && !self.emacs_profile {
            // A typed `@{reg}` (or `@:`, `Q`) queued its replay: one undo step for all of it (#939).
            if self.macros.replay_pending() && !self.ed.ws.focused().doc.in_undo_block() {
                self.ed.ws.focused_doc_mut().begin_undo_block();
                self.macro_undo = Some(self.ed.ws.focused_buffer());
                note_ex(ExCmd::Begin(GroupKind::Macro), &mut self.ed.recorded);
            }
        }
        // A replay that starts (a typed `@q`) clears the typed-key mark: its first painted pass keeps the
        // full budget (RFC-0038's #2237 amendment, rule 2). A replay flushed within this same key (its
        // first command failed) started too, so that key loses its one-step pass, on purpose.
        if !replayed_before && self.macros.replay_pending() {
            self.typed_pass = false;
        }
        self.settle_prompt_answer(frame);

        if self.failed_since(status_before) {
            self.macros.flush_replay();
        }
        self.settle_interrupt();
        if self.ed.quit {
            Flow::Quit
        } else {
            Flow::Continue
        }
    }

    /// Route one bracketed paste (#600, `:help paste`). The text never becomes keys, so no mapping, macro
    /// prefix, session prefix or chord sees it. Line endings are normalised first (CRLF and CR become LF,
    /// as nvim's TUI pastes). A terminal buffer forwards it to its child (bracketed if the child asked);
    /// a picker or a `:s///c` confirm loop declines it with a message; everything else goes through
    /// [`InputEngine::paste`]. A paste does not end a macro recording and is not recorded into it.
    pub(crate) fn on_paste(&mut self, raw: &str, frame: &FrameCtx) -> Flow {
        self.begin_input("paste");
        self.last_input = std::time::Instant::now();
        self.auto_saved_since_input = false;
        let text = crate::input::paste_text(raw);
        if text.is_empty() {
            return Flow::Continue;
        }
        self.lsp.clear_hover();
        self.prefix = Prefix::None;
        self.meta_tail = None;
        if self.overlay_open() {
            self.ed.status.warn("paste ignored: close the picker first");
            return Flow::Continue;
        }
        let mode = self.ed.ws.focused().view.mode();
        #[cfg(unix)]
        if matches!(mode, Mode::Terminal | Mode::TerminalNormal) {
            if let Some(t) = self.terminals.get_mut(&self.ed.ws.focused_buffer()) {
                t.paste(&text);
                return Flow::Continue;
            }
        }
        self.sync_undo_before_typed();
        let terminal_shot = self.engine.in_terminal_one_shot();
        let visual_append = self.visual_paste_appends(mode, frame.doc.bytes());
        let out = self.engine.paste(&text, mode, visual_append);
        let ro_watch = self.readonly.watch(&self.ed.ws, &self.ed.files);
        let trace_before = (self.ed.recorded.len(), self.ed.ws.focused_buffer());
        // The paste's commands are finished as a key's are (INV-KEY-ROUTE): the command path, then the
        // steps after every input. The snippet's mirrors follow it as they follow typing (#2359).
        let acts = match out {
            Feed::Cmd(cmd) => vec![Act::Run(cmd, Via::Plain)],
            Feed::Replay(cmds) => cmds.into_iter().map(|c| Act::Run(c, Via::Plain)).collect(),
            Feed::Repeat(r) => vec![Act::Repeat(r)],
            _ => Vec::new(),
        };
        let focused_h = self.focused_height(frame);
        self.finish_owned(acts, frame, focused_h);
        self.after_input(terminal_shot, frame);
        self.readonly
            .warn(ro_watch, &self.ed.ws, &mut self.ed.status);
        self.trace_watch
            .after_input(trace_before, &mut self.ed.ws, &mut self.ed.recorded);
        self.settle_interrupt();
        if self.ed.quit {
            Flow::Quit
        } else {
            Flow::Continue
        }
    }

    /// For a paste over a blockwise Visual/Select selection: whether deleting the block leaves the caret
    /// past the end of its top row, so the text must be appended (`a`) rather than inserted (`i`) to land
    /// where the block began, as nvim does. Charwise and linewise pastes replace the selection in the core.
    pub(super) fn visual_paste_appends(&self, mode: Mode, bytes: &[u8]) -> bool {
        let (Mode::Visual { kind } | Mode::Select { kind }) = mode else {
            return false;
        };
        if kind != ruse_core::SelectKind::Blockwise {
            return false;
        }
        let span = self
            .ed
            .ws
            .focused()
            .view
            .block_spans(bytes)
            .and_then(|rows| rows.first().copied());
        let Some((BytePos(s), BytePos(e))) = span else {
            return false;
        };
        let at_line_start = s == 0 || bytes.get(s - 1) == Some(&b'\n');
        let rest_empty = matches!(bytes.get(e), None | Some(b'\n'));
        !at_line_start && rest_empty
    }

    /// Whether a modal overlay owns the keystream: a `:s///c` confirm loop or an open picker. The macro
    /// layer must not take its `q`/`@` (#851).
    pub(super) fn overlay_open(&self) -> bool {
        self.confirm.is_some()
            || self.swap.is_some()
            || self.changed_prompt.is_some()
            || self.emacs_prompt.is_some()
            || self.overlay.is_some()
    }

    /// The focused window's `'scrolloff'` as the rows of context the viewport keeps.
    pub(super) fn scrolloff_rows(&self) -> usize {
        scrolloff_for(self.ed.ws.focused().view, self.scrolloff)
    }

    pub(super) fn route(&mut self, raw_key: KeyEvent, from_replay: bool, frame: &FrameCtx) {
        let terminal_shot = self.engine.in_terminal_one_shot();
        self.route_key(raw_key, from_replay, frame);
        self.after_input(terminal_shot, frame);
    }

    /// The steps after every key and every paste, once its commands ran: the snippet's mirrors, Emacs's
    /// read-only message, a window key's Ex command, and a terminal buffer's mode. `terminal_shot` is
    /// whether a `t_CTRL-\_CTRL-O` one-shot was in flight before the input.
    fn after_input(&mut self, terminal_shot: bool, frame: &FrameCtx) {
        self.follow_snippet();
        // A read-only buffer refuses a change in Emacs's words (#619).
        if self.emacs_profile
            && self.ed.status.is_error()
            && self.ed.status.text() == ruse_core::E21
        {
            let name = self
                .ed
                .ws
                .buffer_name(self.ed.ws.focused_buffer())
                .unwrap_or("*scratch*");
            let base = std::path::Path::new(name)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.ed
                .status
                .error(format!("Buffer is read-only: #<buffer {base}>"));
        }
        // A window key that stands for an Ex command (`CTRL-W q` = `:quit`) runs it now, before the next
        // key, through the Ex dispatch and its unsaved-changes gate (#619).
        if let Some(line) = self.window_ex.take() {
            self.ed.status.clear();
            self.run_ex_line(line.to_string(), frame);
        }
        #[cfg(unix)]
        self.keep_terminal_normal();
        #[cfg(unix)]
        self.settle_terminal_one_shot(terminal_shot);
        #[cfg(not(unix))]
        let _ = terminal_shot;
    }

    pub(super) fn route_key(&mut self, raw_key: KeyEvent, from_replay: bool, frame: &FrameCtx) {
        if raw_key.kind == KeyEventKind::Release {
            return;
        }
        // The macro layer first: it may take the key, or split an Alt key into `<Esc>` and the key.
        let Some(key) = self.macro_key(raw_key, from_replay) else {
            return;
        };
        // F-014: any key dismisses a shown hover panel (a fresh `K` re-populates it after its response).
        self.lsp.clear_hover();
        // The focused pane's visible height (for the scroll / recenter commands).
        let focused_h = self.focused_height(frame);
        // The one finishing point (INV-KEY-ROUTE): an owner's commands run here, and a key no owner
        // took goes to the engine, whose output `feed_engine` finishes.
        match self.intercept(key, frame, focused_h) {
            Decision::Own(acts) => self.finish_owned(acts, frame, focused_h),
            Decision::Pass => self.feed_engine(key, frame),
        }
    }

    /// Run what an owner resolved its key to, in order, through the command path (INV-CMD-PATH). A
    /// command the command path refuses at its fold step ends the run.
    fn finish_owned(&mut self, acts: Vec<Act>, frame: &FrameCtx, focused_h: usize) {
        for act in acts {
            match act {
                Act::Run(cmd, via) => {
                    if !self.dispatch_resolved(cmd, via) {
                        return;
                    }
                }
                Act::Resolve(cmd) => self.run_resolved_cmd(cmd, frame),
                Act::Repeat(r) => self.dispatch_repeat(r),
                Act::Scroll(key) => self.scroll_key(key, frame, focused_h),
            }
        }
    }

    /// The focused pane's visible height in rows.
    pub(super) fn focused_height(&self, frame: &FrameCtx) -> usize {
        frame
            .rects
            .get(self.ed.ws.focus())
            .map_or(frame.text_rows as usize, |r| r.h as usize)
    }
}

/// The key runs the command line: `<CR>`, CTRL-M or CTRL-J (`<NL>`).
fn ran_line(key: KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    match key.code {
        KeyCode::Enter => true,
        KeyCode::Char('m' | 'j') => key.modifiers.contains(KeyModifiers::CONTROL),
        _ => false,
    }
}
