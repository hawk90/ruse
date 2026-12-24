//! The command path (INV-CMD-PATH, RFC-0049 slice 7): running a finished command the way a typed key runs
//! (#689), the display-only commands, the search resolution, the chain of rewrite steps every resolved
//! command goes through ([`Session::dispatch_resolved`]), and the free helpers they use. Split from
//! `session.rs` (#1423).
//!
//! This module is the only place a `Command` reaches the editor from the session: [`Editing::run`] is private
//! to it, and the executors it wraps (`dispatch::run_cmd`, `run_cmd_reported`, `run_repeat`,
//! `Workspace::apply`) are banned by clippy everywhere else (`clippy.toml`). A command takes one of three
//! ways in, each through [`Session::dispatch_resolved`] with the [`Via`] that names its steps, or, for a
//! step the session takes on its own (a mode change, a placement), [`Editing::step`], whose [`Step`] type
//! admits no editing command.

use super::{
    highlight, indent, line_index, regex_error_msg, search_pattern, sync_special_registers,
    Command, DocumentId, Editing, Files, FrameCtx, HashMap, InputEngine, Msg, OpenKind, Session,
    Status, Workspace, E35,
};
use crate::app::dispatch::{run_cmd, run_cmd_reported, run_repeat};

/// How a command came to the command path (INV-CMD-PATH): it picks which of the chain's steps apply to it.
/// The steps themselves, and their order, are [`Session::dispatch_resolved`]'s.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Via {
    /// A command an input resolved and stands for itself: the engine's answer to a key, a key under
    /// `keepjumps`, the palette's pick, and the operator or put an intercept resolved for the engine (`dH`,
    /// `zp`, `zy`). Every step.
    Typed,
    /// One of `.`'s replayed commands (#819, #1205, #2168): the closed folds for the first only (the rest
    /// follow from where it leaves the cursor), the special registers once, 'indentkeys', the report, and
    /// the fold opening nvim does whatever typed the key (a shift's, `op_shift`; entering Insert, `edit()`).
    /// No 'formatprg', tree rewrite, hlsearch or 'foldopen': nvim's redo re-types the keys, which here are
    /// already the resolved commands, and 'foldopen' reads `KeyTyped`, false for them.
    Repeat {
        /// The first command of the replay.
        first: bool,
    },
    /// A command the engine built for a key the session resolved against the buffer, whose typed key is
    /// not the command (`i_CTRL-E`/`i_CTRL-Y`'s char, a completion's word, the Insert page keys' undo
    /// break), a bracketed paste's (#600), or an Emacs View-mode key's: the special registers only. nvim's
    /// rewrites read the key typed, which is the chord or the paste, not the text it inserts.
    Plain,
}

/// The steps of the chain a [`Via`] runs, in [`Session::dispatch_resolved`]'s order.
#[derive(Clone, Copy)]
struct Steps {
    /// Over closed folds (#819).
    folds: bool,
    /// `gq` under 'formatprg', `=` under 'equalprg' (#617, #618).
    prg: bool,
    /// 'indentkeys' read before and the re-indent after (#1205, #1206), and the indenter's typeahead rule
    /// (#1650).
    indent: bool,
    /// The tree-aware `=`, `o`/`O`/`<CR>` and closer (F-015).
    tree: bool,
    /// A search turns hlsearch on for its pattern (F-009).
    hlsearch: bool,
    /// The read-only special registers `"/ ": ". "% "#` refreshed before the command reads them.
    registers: bool,
    /// The line-count report (`3 fewer lines`, #1276).
    report: bool,
    /// The fold opening nvim does for any key, typed or not (#2502): a shift (`op_shift`) and a command that
    /// leaves the cursor in Insert, Replace or Virtual Replace mode (`edit()`'s `foldOpenCursor`).
    fold_opens: bool,
    /// 'foldopen', for a typed key only (#1141; nvim checks `KeyTyped`).
    foldopen: bool,
}

impl Steps {
    /// None of the chain's steps: the `g-`/`g+` steps of `:earlier`/`:later` ([`Session::time_travel`]),
    /// whose line refreshes the special registers at its end (#2271) and applies 'foldopen' once. Private to
    /// this module, so no input can run a command with no steps (review round 2).
    const NONE: Steps = Steps {
        folds: false,
        prg: false,
        indent: false,
        tree: false,
        hlsearch: false,
        registers: false,
        report: false,
        fold_opens: false,
        foldopen: false,
    };
}

impl Via {
    const fn steps(self) -> Steps {
        match self {
            Via::Typed => Steps {
                folds: true,
                prg: true,
                indent: true,
                tree: true,
                hlsearch: true,
                registers: true,
                report: true,
                fold_opens: true,
                foldopen: true,
            },
            Via::Repeat { first } => Steps {
                folds: first,
                prg: false,
                indent: true,
                tree: false,
                hlsearch: false,
                registers: first,
                report: true,
                fold_opens: true,
                foldopen: false,
            },
            Via::Plain => Steps {
                folds: false,
                prg: false,
                indent: false,
                tree: false,
                hlsearch: false,
                registers: true,
                report: false,
                fold_opens: false,
                foldopen: false,
            },
        }
    }
}

/// A step the session takes on its own, not a command an input resolved (INV-CMD-PATH): a mode change, a
/// cursor placement an Ex range, a scroll or a count computed, the register a snippet's landing arms. None
/// of the chain's rewrites applies to it and it reads no special register, so it runs as it is
/// ([`Editing::step`]). The type admits no command that changes the text: an operator, a put, an insert or
/// an undo goes through [`Session::dispatch_resolved`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    /// `<Esc>` to Normal.
    Normal,
    /// `i`.
    Insert,
    /// `a`.
    InsertAfter,
    /// `A`.
    AppendLineEnd,
    /// `R`.
    Replace,
    /// `gR`.
    VirtualReplace,
    /// Terminal mode (F-011).
    Terminal,
    /// Terminal-Normal mode (F-011).
    TerminalNormal,
    /// Visual mode of `kind`.
    Visual(ruse_core::SelectKind),
    /// Select mode of `kind`.
    Select(ruse_core::SelectKind),
    /// Visual `o`.
    SwapSelectionEnds,
    /// Arm (`Some`) or drop (`None`) the register the next command uses.
    Register(Option<char>),
    /// `n` lines down (`true`) or up, keeping the wanted column.
    Lines(u32, bool),
    /// To byte `n - 1` (`{n}go`).
    ToByte(u32),
    /// `p` of the armed register: `:put` of an empty one runs nvim's `do_put` too, which saves the line
    /// for undo and marks the cursor before it reports E353 (#2513).
    Put,
}

impl Step {
    /// The command this step runs.
    fn command(self) -> Command {
        use ruse_core::Motion;
        match self {
            Step::Normal => Command::EnterNormal,
            Step::Insert => Command::EnterInsert,
            Step::InsertAfter => Command::EnterInsertAfter,
            Step::AppendLineEnd => Command::AppendLineEnd,
            Step::Replace => Command::EnterReplace,
            Step::VirtualReplace => Command::EnterVirtualReplace,
            Step::Terminal => Command::EnterTerminal,
            Step::TerminalNormal => Command::EnterTerminalNormal,
            Step::Visual(kind) => Command::EnterVisual { kind },
            Step::Select(kind) => Command::EnterSelect { kind },
            Step::SwapSelectionEnds => Command::SwapSelectionEnds,
            Step::Register(name) => Command::SetRegister(name),
            Step::Lines(n, true) => Command::Move(n, Motion::Down),
            Step::Lines(n, false) => Command::Move(n, Motion::Up),
            Step::ToByte(n) => Command::Move(n, Motion::GotoByte),
            Step::Put => Command::Paste {
                after: true,
                count: 1,
                move_after: false,
            },
        }
    }
}

impl Editing {
    /// Record `cmd` and apply it: the end of the command path. Private to it (INV-CMD-PATH).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CMD-PATH: the command path's executor"
    )]
    fn run(&mut self, cmd: Command) {
        run_cmd(
            cmd,
            &mut self.ws,
            &self.files,
            &mut self.recorded,
            &mut self.status,
            &mut self.quit,
        );
    }

    /// [`Editing::run`] with nvim's line-count report for a `report` threshold.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CMD-PATH: the command path's executor, with the report step"
    )]
    fn run_reported(&mut self, cmd: Command, report: i64) {
        run_cmd_reported(
            cmd,
            &mut self.ws,
            &self.files,
            &mut self.recorded,
            &mut self.status,
            &mut self.quit,
            report,
        );
    }

    /// Take a [`Step`] of the session's own: run its command as it is (INV-CMD-PATH).
    pub(super) fn step(&mut self, step: Step) {
        self.run(step.command());
    }
}

impl Session {
    /// Run a finished engine `Command` the way a typed key's is run (#689): the frontend-resolved ones
    /// (`&`/`g&`, the INFO commands, `[i`/`[I`, `*`/`#`, a missed search, `gd`, tree-aware `=`) are resolved
    /// here, hlsearch and the special registers are refreshed, then it is recorded and applied. The
    /// command palette dispatches through this too, so a command picked there behaves as when typed.
    pub(super) fn run_resolved_cmd(&mut self, cmd: Command, frame: &FrameCtx) {
        // The Emacs profile's Quit is `save-buffers-kill-terminal`, which asks (#619).
        if self.emacs_profile && cmd == Command::Quit {
            self.emacs_action(crate::input::EmacsAction::KillTerminal, frame);
            return;
        }
        if self.display_cmd(&cmd) {
            return;
        }
        let Some(cmd) = self.resolve_search(cmd) else {
            return;
        };
        self.dispatch_resolved(cmd, Via::Typed);
    }

    /// The commands the session answers on the status line or in an overlay, never planned: `g&`, `&`
    /// picked from the palette, the INFO commands and `[i`/`[I`. Whether `cmd` was one.
    pub(super) fn display_cmd(&mut self, cmd: &Command) -> bool {
        // `g&` — nvim's `:%s//~/&`: the last SEARCH pattern (#1942) over the WHOLE FILE with the last
        // replacement and all its flags, `c` included (#1648). Resolved here (the engine has no
        // substitute history), like `&`.
        if matches!(*cmd, Command::RepeatSubstituteGlobal) {
            self.repeat_substitute_last_search();
            return true;
        }
        // `&` picked by its command id (the palette): the typed `&` with no count.
        if matches!(*cmd, Command::RepeatSubstituteLine) {
            self.repeat_substitute_lines(1);
            return true;
        }
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            readonly,
            ..
        } = self;
        // INFO commands (`ga`/`:ascii`, `CTRL-G`, `g CTRL-G`): print to the status line, no buffer
        // mutation. Like `*`/`gd`, the engine has no buffer, so the frontend reads the focused
        // buffer's bytes + cursor here and formats the message via the pure `ruse_core::info` helpers.
        let read_only = readonly.get(files, ws.focused_buffer());
        let final_newline = writes_final_newline(files, ws);
        if let Some(msg) = info_status(cmd, ws, final_newline, &files.shortmess, read_only) {
            status.give(msg);
            return true;
        }
        // `[i`/`]i`/`[I`/`]I` (keyword under cursor): the engine has no buffer, so resolve the
        // keyword here and scan the buffer lines. `[i`/`]i` echo the count'th match on the status
        // line; `[I`/`]I` open a view-only listing overlay. Purely a display command (never planned).
        // No keyword under the cursor → `E349` (like nvim; note `*`/`gd` use `E348`, a different code).
        if let Command::ShowKeywordLines { above, list, count } = *cmd {
            self.show_keyword_lines(above, list, count);
            return true;
        }
        false
    }

    /// `[i`/`]i` echo the `count`'th line holding the keyword under the cursor; `[I`/`]I` (`list`) open a
    /// view-only listing of them. `E349` with no keyword under the cursor.
    pub(super) fn show_keyword_lines(&mut self, above: bool, list: bool, count: u32) {
        let Session {
            ed: Editing { ws, status, .. },
            ..
        } = self;
        match ws.word_under_cursor() {
            Some(keyword) => {
                let pane = ws.focused();
                let bytes = pane.doc.bytes();
                let cursor_line = pane.doc.line_of(pane.view.cursor()) + 1;
                let matches = ruse_core::keyword_line_numbers(bytes, &keyword);
                if list {
                    let rows: Vec<(usize, String)> =
                        ruse_core::keyword_list(&matches, cursor_line, above)
                            .into_iter()
                            .map(|l| (l, ruse_core::line_text(bytes, l)))
                            .collect();
                    // nvim v0.12.6 prints the file's name, then a row per match (RFC-0027 §4.3).
                    if rows.is_empty() {
                        status.error("E389: Couldn't find pattern");
                    } else {
                        let name = ws.buffer_name(ws.focused_buffer()).unwrap_or_default();
                        let listing = std::iter::once(name.to_string())
                            .chain(crate::ui::keyword_lines::rows(&rows))
                            .collect();
                        crate::app::ex_more::show_rows(listing, status);
                    }
                } else {
                    status.give(
                        match ruse_core::keyword_echo(&matches, cursor_line, above, count as usize)
                        {
                            ruse_core::KeywordEcho::Line(l) => {
                                Msg::echo(ruse_core::line_text(bytes, l))
                            }
                            ruse_core::KeywordEcho::CurrentLine => {
                                Msg::error("E387: Match is on current line")
                            }
                            ruse_core::KeywordEcho::NotFound => {
                                Msg::error("E389: Couldn't find pattern")
                            }
                        },
                    );
                }
            }
            None => status.error("E349: No identifier under cursor"),
        }
    }

    /// Resolve a search before it runs: `*`/`#` record their pattern, a search that matches nowhere or has
    /// no previous pattern fails here (it may still run for the wanted column), and `gd`/`gD` become a
    /// whole-word first-match jump. `None` when nothing more runs.
    pub(super) fn resolve_search(&mut self, cmd: Command) -> Option<Command> {
        let Session {
            ed,
            engine,
            search_hl,
            last_ex_line,
            alt_file,
            ..
        } = self;
        let cmd = match cmd {
            Command::SearchSelection { forward, count } => {
                selection_search(ed, engine, forward, count)?
            }
            cmd => cmd,
        };
        // `*`/`#` (word under cursor): the planner resolves the keyword and searches; record the same
        // pattern as the last search (direction too, so `#` then `n` continues backward) and for
        // hlsearch. No keyword on the line → E348 and nothing runs.
        if !note_word_search(&cmd, &ed.ws, engine, search_hl, &mut ed.status) {
            return None;
        }
        // A search (`/pat`, `?pat`, `n`, `N`, bare, under an operator or `!`) whose pattern matches
        // nowhere fails with E486 and nothing runs (#901). The core fails it too (a beep, nothing moved or
        // edited); it still runs so the wanted column resets, as nvim's `normal_search` sets
        // `w_set_curswant` before it searches (#1171).
        // `n`/`N`/`/<CR>` before any search fail with E35 (#1173). The core fails the empty pattern (a beep,
        // nothing moved); it runs, recorded, so the wanted column resets as nvim's `normal_search` resets it.
        if no_previous_pattern(&cmd) {
            ed.run(cmd);
            ed.status.error(E35);
            return None;
        }
        if search_misses(&cmd, &mut ed.ws, &mut ed.status) {
            // nvim stores the pattern before it scans, so `"/` holds it after a failed search too (#2176);
            // refreshed here as `dispatch_resolved` would, which a failed search never reaches.
            sync_special_registers(
                &mut ed.ws,
                &mut ed.recorded,
                engine,
                last_ex_line,
                &ed.files,
                alt_file,
            );
            // A `*`/`#` that fails under 'nowrapscan' (#1558) still runs: the cursor moves to the keyword's
            // start, as nvim's `nv_ident` puts it there before it searches.
            if matches!(
                cmd,
                Command::Search { .. } | Command::SearchWordUnder { .. }
            ) {
                let err = ed.status.take();
                ed.run(cmd);
                ed.status.restore(err);
            }
            return None;
        }
        // `gd`/`gD` (declaration under cursor, TEXT heuristic — not LSP): like `*`/`#`, the engine
        // has no buffer, so resolve the keyword here and rewrite to a concrete whole-file first-match
        // jump. `gd` and `gD` are currently identical (matching nvim v0.12.4). Set the last-search to
        // the whole-word pattern forward so a following `n` continues from the landing spot (nvim's
        // `gd` sets `@/` too). `global` is unused for now — the `gd` block-scope refinement reads it.
        let cmd = if let Command::GotoDeclaration { .. } = cmd {
            match ed.ws.word_under_cursor() {
                Some(word) => {
                    let pat = format!("\\<{word}\\>");
                    engine.set_last_search(pat.clone(), true);
                    Command::GotoFirstMatch(pat)
                }
                None => {
                    ed.status.error("E348: No string under cursor");
                    return None;
                }
            }
        } else {
            cmd
        };
        Some(cmd)
    }

    /// Run a resolved command through the chain (INV-CMD-PATH): the one way a command reaches the editor from
    /// the session. The steps run in this order, each where `via`'s [`Steps`] has it:
    ///
    /// 1. over closed folds (#819): `j`/`k` count a fold as one line, an operator takes it whole, `o`/`p`
    ///    open and put past it; before the tree rewrite, which reads the cursor line `o` opens from;
    /// 2. 'foldopen' is decided on the command as the folds left it;
    /// 3. `gq` under 'formatprg' / `=` under 'equalprg' filter through the program instead, and end here;
    /// 4. 'indentkeys' read the command before it runs, and the indenter's typeahead rule is set;
    /// 5. the tree-aware rewrite (F-015);
    /// 6. a search turns hlsearch on for its pattern;
    /// 7. the special registers are refreshed, so a `"/p`, `C-r :`, `".p` or `"%p` reads the live values;
    /// 8. the command runs, with its report;
    /// 9. the 'indentkeys' re-indent;
    /// 10. 'foldopen' opens the fold the cursor lands in;
    /// 11. a Visual or Select mode the command started takes a closed fold at either end whole (#2555).
    ///
    /// The buffer is read as it is now, not as the frame saw it: an earlier command of the same key (a
    /// paste's `a`, `.`'s first) may have changed it. `false` when step 1 failed the command (a beep) and
    /// nothing ran.
    pub(super) fn dispatch_resolved(&mut self, cmd: Command, via: Via) -> bool {
        self.dispatch_steps(cmd, via.steps())
    }

    /// [`Session::dispatch_resolved`] with the steps named directly: private, for the paths here that are
    /// not an input's (`time_travel`).
    fn dispatch_steps(&mut self, cmd: Command, steps: Steps) -> bool {
        let report = self.ui_opts.report;
        let Session {
            ed,
            highlighters,
            line_idx,
            engine,
            search_hl,
            last_ex_line,
            alt_file,
            folds,
            can_cindent,
            key_typed,
            normal_depth,
            ui_opts,
            ..
        } = self;
        let doc = ed.ws.focused().doc.snapshot();
        line_idx.refresh(ed.ws.focused().doc);
        let snapshot = doc.bytes();
        // 1. Over closed folds.
        let cmd = if steps.folds {
            let fv = crate::folds::for_view(folds, ed.ws.focused_view());
            let Some(cmd) = crate::app::fold_cmds::prepare(
                cmd,
                &mut ed.ws,
                fv,
                line_idx,
                snapshot,
                &mut ed.recorded,
            ) else {
                return false;
            };
            cmd
        } else {
            cmd
        };
        // 2. 'foldopen' applies to typed keys only (nvim checks `KeyTyped`): not to a macro, `:normal`, a
        // `:g` of them or `.`. A shift opens the fold whatever 'foldopen' holds and whoever typed it
        // (`op_shift`).
        let typed = *key_typed && *normal_depth == 0;
        let opens_fold = (steps.fold_opens && crate::app::fold_cmds::shift_opens_fold(&cmd))
            || (steps.foldopen
                && typed
                && crate::app::fold_cmds::opens_fold(&cmd, &ui_opts.foldopen));
        // 3. 'formatprg' / 'equalprg'.
        if steps.prg
            && crate::app::dispatch::run_prg_operator(
                &cmd,
                &mut ed.ws,
                &ed.files,
                &mut ed.recorded,
                &mut ed.status,
            )
        {
            return true;
        }
        // 4. 'indentkeys', read before. An indenter takes no typeahead run in Insert mode (#1650).
        let indent_after = steps.indent.then(|| {
            let after = crate::app::indent_keys::before(&cmd, &ed.ws, highlighters, can_cindent);
            let indenter = crate::app::indent_keys::has_indenter(&ed.ws, highlighters);
            ed.ws.set_indenter(indenter);
            after
        });
        // 5. The tree-aware rewrite.
        let cmd = if steps.tree {
            resolve_tree_aware(cmd, &ed.ws, highlighters, line_idx, snapshot)
        } else {
            cmd
        };
        // 6. A completed search turns on hlsearch for that pattern (F-009 #1).
        if steps.hlsearch {
            if let Some(p) = search_pattern(&cmd) {
                *search_hl = Some(p);
            }
        }
        // 7. The read-only special registers `"/ ": ". "% "#` (`:help quote_/`).
        if steps.registers {
            sync_special_registers(
                &mut ed.ws,
                &mut ed.recorded,
                engine,
                last_ex_line,
                &ed.files,
                alt_file,
            );
        }
        // 8. Run.
        let starts_visual = steps.folds
            && matches!(
                cmd,
                Command::EnterVisual { .. } | Command::EnterSelect { .. }
            )
            && !matches!(
                ed.ws.focused().view.mode(),
                ruse_core::Mode::Visual { .. } | ruse_core::Mode::Select { .. }
            );
        let searches = is_search(&cmd);
        let needs_change = undoes_nothing_keeps_folds(&cmd);
        let revision = ed.ws.focused().doc.revision();
        if steps.report {
            ed.run_reported(cmd, report);
        } else {
            ed.run(cmd);
        }
        if searches && ruse_core::interrupt::interrupted() {
            // CTRL-C stopped the scan (#1670): nvim gives `Interrupted` as an error (`v:errmsg`).
            ed.status.error(INTERRUPTED);
        }
        // 9. Python re-indents the line its 'indentkeys' and opens leave (#1205, #1206).
        if let Some(fix) = indent_after
            .and_then(|after| crate::app::indent_keys::after(after, &ed.ws, highlighters))
        {
            ed.run(fix);
        }
        // 10. 'foldopen': a search, a horizontal move, a mark, undo… open the fold the cursor lands in; so
        // does entering Insert, typed or replayed (nvim's `edit()`, #2502).
        let inserts = matches!(
            ed.ws.focused().view.mode(),
            ruse_core::Mode::Insert | ruse_core::Mode::Replace | ruse_core::Mode::VirtualReplace
        );
        // An undo or redo that found nothing to do opens nothing (`u_undo_end` is not reached), except
        // `g-`, which nvim's `undo_time` ends at the oldest state with the fold open (review round 2).
        let changed = ed.ws.focused().doc.revision() != revision;
        let opens_fold = opens_fold && (changed || !needs_change);
        if opens_fold || (steps.fold_opens && inserts) {
            // Entering Insert opens the fold after the edit that entered it (`o` above a closed fold
            // leaves it closed), so the folds are carried through that edit first. 'foldopen' keeps the
            // folds where they stood: nvim's undo adjusts a manual fold differently from ruse's line
            // anchors (#2502 follow-up), and the fold at the cursor's line before the carry is nvim's.
            let carry = steps.fold_opens && inserts && changed;
            self.open_fold_at_cursor(carry);
        }
        // 11. A Visual or Select mode started in a closed fold takes the fold whole (#2555): nvim's
        // `n_start_visual_mode`, in any feed and inside a `:normal` too. Starting one moves no wanted column.
        if starts_visual {
            let want = self.ed.ws.focused().view.curswant();
            self.visual_over_folds(Some(want));
        }
        true
    }

    /// Open the folds holding the cursor line (step 10, `:earlier`'s 'foldopen'). With `carry`, the folds
    /// are first carried through the edit just made ([`Session::reconcile_folds`]), so the fold opened is
    /// the one the cursor is in now, not the one at its line number before.
    fn open_fold_at_cursor(&mut self, carry: bool) {
        if carry {
            self.line_idx.refresh(self.ed.ws.focused().doc);
            self.reconcile_folds();
        }
        if let Some(fv) = self.folds.get_mut(&self.ed.ws.focused_view()) {
            let pane = self.ed.ws.focused();
            // The core's line index: this runs after every such key (RFC-0042 R1).
            crate::folds::open_at(fv, pane.doc.line_of(pane.view.cursor()));
        }
    }

    /// Take a closed fold at either end of the Visual (or Select) area whole, as nvim's `foldAdjustVisual`
    /// does (#2555, [`crate::app::fold_cmds::visual_over_folds`]): the area's start moves to the fold's first
    /// line, its end past the fold's last line. nvim runs it where a Visual mode starts
    /// (`n_start_visual_mode`, at any depth: [`Session::dispatch_steps`]) and after each command its main
    /// loop runs (`normal_check_folds`: a typed or macro-replayed key, [`Session::on_key`]), never between a
    /// `:normal`'s keys or a `.` replay's commands. The moves are recorded (`o` around the anchor's), so a
    /// replay needs no folds. `keep_want`: the wanted column to keep, as nvim's adjustment leaves
    /// `w_curswant` alone (a vertical move's column rides on); `None` when the key set the column, which nvim
    /// then measures where the adjusted cursor rests (`update_curswant` after `normal_check_folds`): on a
    /// closed fold's line, whose virtual column is the window's left column (`curs_columns`; nvim 0.13.0,
    /// `set foldopen=`, `jzf2jggvj0j` lands on column 0 of line 5, not 2).
    pub(super) fn visual_over_folds(&mut self, keep_want: Option<usize>) {
        let pane = self.ed.ws.focused();
        let selecting = matches!(
            pane.view.mode(),
            ruse_core::Mode::Visual { .. } | ruse_core::Mode::Select { .. }
        );
        let (true, Some(anchor)) = (selecting, pane.view.visual_anchor()) else {
            return;
        };
        let (cursor, leftcol) = (pane.view.cursor().0, pane.view.leftcol());
        let fv = crate::folds::for_view(&self.folds, self.ed.ws.focused_view());
        let Some((a, c)) = crate::app::fold_cmds::visual_over_folds(fv, pane.doc, anchor.0, cursor)
        else {
            return;
        };
        let ed = &mut self.ed;
        if a != anchor.0 {
            ed.step(Step::SwapSelectionEnds);
            crate::app::dispatch::place_cursor(&mut ed.ws, &mut ed.recorded, a);
            ed.step(Step::SwapSelectionEnds);
        }
        if c != cursor {
            crate::app::dispatch::place_cursor(&mut ed.ws, &mut ed.recorded, c);
        }
        let want = match keep_want {
            Some(want) => Some(want),
            None => (c != cursor).then_some(leftcol),
        };
        if let Some(want) = want {
            crate::app::dispatch::run_ex(
                ruse_core::ExCmd::Want(want),
                &mut ed.ws,
                &mut ed.recorded,
            );
        }
    }

    /// A counted repeat (`3.` of an insert, `5ix<Esc>`, `i_CTRL-A`; #683): the special registers, then
    /// [`run_repeat`], which runs each command with its report and batches a plain-text unit. Part of the
    /// command path (INV-CMD-PATH).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CMD-PATH: the command path's executor for a counted repeat"
    )]
    pub(super) fn dispatch_repeat(&mut self, r: crate::input::Repeat) {
        self.sync_registers();
        let report = self.ui_opts.report;
        let ed = &mut self.ed;
        run_repeat(
            r,
            &mut ed.ws,
            &ed.files,
            &mut ed.recorded,
            &mut ed.status,
            &mut ed.quit,
            report,
        );
    }

    /// `:earlier {n}` / `:later {n}`: `n` steps of `g-` / `g+`, through the command path with none of its
    /// steps, and recorded one by one so each lands in the trace. The walk stops at the end of the undo
    /// time line, where a step changes nothing, so a huge count costs no more steps than there are changes
    /// (#685); CTRL-C stops it too. Then 'foldopen' `undo` opens the fold the cursor ended in, once and for
    /// a typed line only, as nvim's `u_undo_end` does (`KeyTyped`, #2502): for `:later` only when it
    /// redid something, for `:earlier` also at the oldest state, as for `g-`. Only the Ex dispatch builds a
    /// [`TimeTravel`](super::ex_line::TimeTravel), so no key owner can walk the undo tree past the path (INV-KEY-ROUTE).
    pub(super) fn time_travel(&mut self, walk: super::ex_line::TimeTravel) {
        let (older, n) = (walk.older(), walk.n());
        let cmd = if older {
            Command::UndoOlder
        } else {
            Command::UndoNewer
        };
        let start = self.ed.ws.focused().doc.revision();
        for _ in 0..n {
            let before = self.ed.ws.focused().doc.revision();
            self.dispatch_steps(cmd.clone(), Steps::NONE);
            if self.ed.ws.focused().doc.revision() == before || ruse_core::interrupt::breakcheck() {
                break;
            }
        }
        let typed = self.key_typed && self.normal_depth == 0;
        let changed = self.ed.ws.focused().doc.revision() != start;
        if typed
            && (changed || older)
            && crate::app::fold_cmds::opens_fold(&cmd, &self.ui_opts.foldopen)
        {
            self.open_fold_at_cursor(false);
        }
        let dir = if older { "earlier" } else { "later" };
        self.ed.status.info(format!("{n} change(s) {dir}"));
    }

    /// Refresh the read-only special registers' stored slots (`"/ ": ". "% "#`) from their sources: the
    /// command path's step 7, and the end of every `:` line (#2271), whose commands set the last search
    /// pattern (`:s`, `:g`, a `:/pat/` range) and the last command line.
    pub(super) fn sync_registers(&mut self) {
        let Session {
            ed,
            engine,
            last_ex_line,
            alt_file,
            ..
        } = self;
        sync_special_registers(
            &mut ed.ws,
            &mut ed.recorded,
            engine,
            last_ex_line,
            &ed.files,
            alt_file,
        );
    }
}

/// Rewrite a command into its tree-aware variant when the focused buffer has a live syntax tree (F-015).
/// Three independent rewrites, each a no-op without a tree so plain-text editing is untouched:
/// - `Reindent` (`=`) → `SetIndents` with tree-computed levels (else the core bracket-depth fallback).
/// - `OpenBelow`/`OpenAbove`/`InsertNewline` (`o`/`O`/`<CR>`) → `OpenLineIndent` seeded with the suggested
///   indent for the newly opened line.
/// - `InsertChar` of a closer `}`/`)`/`]` → `InsertCloser`, which auto-dedents to the matching opener.
///
/// Pure `Command -> Command` over the workspace + highlighter cache (lifted out of the `run` loop).
pub(super) fn resolve_tree_aware(
    cmd: Command,
    ws: &Workspace,
    highlighters: &HashMap<DocumentId, highlight::CachedHighlight>,
    line_idx: &line_index::LineIndex,
    snapshot: &[u8],
) -> Command {
    // A buffer whose language is not indented by node depth (Markdown, #818) keeps the core's plain `=`/`o`.
    let has_tree = |ws: &Workspace| {
        highlighters
            .get(&ws.focused_buffer())
            .and_then(highlight::CachedHighlight::tree)
            .filter(|t| indent::uses_node_depth(t))
    };
    // Lines `first..=last` indent by the tree, or, where it has an error, by a window of the buffer with its
    // open blocks closed, so a block still being typed indents by the depth it will have (#1214).
    let tree_of = |ws: &Workspace, first: usize, last: usize| {
        has_tree(ws).map(|t| {
            let next = line_idx.nth_line_start(last + 1);
            let last_le = if next > 0 && snapshot.get(next - 1) == Some(&b'\n') {
                next - 1
            } else {
                snapshot.len()
            };
            indent::IndentTree::new(t, snapshot, first, line_idx.nth_line_start(first), last_le)
        })
    };
    // `'lisp'` indents in the core, as nvim's Lisp rules win over an indent expression (#1163).
    if ws.focused().view.lisp() {
        return cmd;
    }
    // C indents by nvim's cindent after the edit (`indent_keys`), and `=` in the core (#1163).
    if crate::app::indent_keys::is_cindent(ws, highlighters) {
        return match cmd {
            Command::InsertReindent => crate::app::indent_keys::c_reindent_caret_line(ws, snapshot),
            other => other,
        };
    }
    // Python indents as nvim's indent script does, after the edit (`indent_keys`), in columns (#1205).
    let python = crate::app::indent_keys::is_python(ws, highlighters);
    if python {
        return match cmd {
            Command::Reindent { count, motion } => match ws.reindent_range(motion, count) {
                Some((first, last)) => {
                    crate::app::indent_keys::reindent(ws, highlighters, snapshot, first, last)
                }
                None => Command::Reindent { count, motion },
            },
            Command::InsertReindent => {
                crate::app::indent_keys::reindent_caret_line(ws, highlighters, snapshot)
            }
            other => other,
        };
    }
    // `i_CTRL-F` re-indents the caret's line from the tree.
    if matches!(cmd, Command::InsertReindent) {
        let row = line_idx.line_of(ws.focused().view.cursor().0);
        if let Some(tree) = tree_of(ws, row, row) {
            return Command::SetIndents {
                first_line: row,
                last_line: row,
                levels: tree.levels(row, row),
            };
        }
        return cmd;
    }
    // `=` — resolve the reindent range + levels from the tree, else fall through to the core `=`.
    let cmd = if let Command::Reindent { count, motion } = cmd {
        let range = ws.reindent_range(motion, count);
        match range.and_then(|(first, last)| Some((first, last, tree_of(ws, first, last)?))) {
            Some((first_line, last_line, tree)) => Command::SetIndents {
                first_line,
                last_line,
                levels: tree.levels(first_line, last_line),
            },
            None => Command::Reindent { count, motion },
        }
    } else {
        cmd
    };
    // `o`/`O`/`<CR>` — seed the opened line with the tree-suggested indent. Dot-repeat replays the plain
    // open (column-0), so a stale recorded level is never re-applied at a new location.
    let continues_comment = {
        let pane = ws.focused();
        pane.view.opens_comment(pane.doc.bytes(), &cmd)
    };
    let cmd = if matches!(
        cmd,
        Command::OpenBelow | Command::OpenAbove | Command::InsertNewline
    ) && !continues_comment
    {
        let cur = ws.focused().view.cursor().0;
        let row = line_idx.line_of(cur);
        match tree_of(ws, row, row) {
            Some(tree) => {
                let ls = line_idx.nth_line_start(row);
                let next = line_idx.nth_line_start(row + 1);
                let le = if next > 0 && snapshot.get(next - 1) == Some(&b'\n') {
                    next - 1
                } else {
                    snapshot.len()
                };
                // Where the tree is still broken after closing the open blocks, its depth means nothing:
                // the core's plain open keeps the line's indent (autoindent, #1214).
                let at = match cmd {
                    Command::OpenBelow => le,
                    Command::OpenAbove => ls,
                    _ => cur,
                };
                if tree.broken_at(at) {
                    return cmd;
                }
                let (kind, level) = match cmd {
                    Command::OpenBelow => (OpenKind::Below, tree.open_below(ls, le, row + 1)),
                    Command::OpenAbove => (OpenKind::Above, tree.suggest_indent(ls, row)),
                    _ => (OpenKind::Split, tree.suggest_indent(cur, row + 1)),
                };
                Command::OpenLineIndent { kind, level }
            }
            None => cmd,
        }
    } else {
        cmd
    };
    // `}`/`)`/`]` — realign to the matching opener in a tree-backed buffer (the core bracket-match decides
    // whether to actually move). Dot-repeat replays the plain `InsertChar` (column unchanged).
    match cmd {
        Command::InsertChar(c @ ('}' | ')' | ']')) if has_tree(ws).is_some() => {
            Command::InsertCloser { ch: c }
        }
        other => other,
    }
}

/// For `*`/`#`/`g*`/`g#` ([`Command::SearchWordUnder`]): record the keyword pattern the planner will search
/// for as the engine's last search (with its direction), in the search history (#1617) and as the hlsearch
/// pattern. `false` (with E348 on the status line) when the line has no keyword, so the caller runs nothing.
/// Any other command passes.
pub(super) fn note_word_search(
    cmd: &Command,
    ws: &Workspace,
    engine: &mut InputEngine,
    search_hl: &mut Option<String>,
    status: &mut Status,
) -> bool {
    let Command::SearchWordUnder {
        forward,
        whole_word,
        ..
    } = *cmd
    else {
        return true;
    };
    match ws.word_search_pattern(whole_word) {
        Some(pat) => {
            // nvim's `nv_ident` adds it to the search history too (#1617): `/<Up>` recalls it.
            engine.push_search_history(&pat);
            engine.set_last_search(pat.clone(), forward);
            *search_hl = Some(pat);
            true
        }
        None => {
            status.error("E348: No string under cursor");
            false
        }
    }
}

/// Visual `*`/`#` ([`Command::SearchSelection`], #1557), as nvim's default mapping runs them
/// (`:help v_star-default`): read the selected text's `\V` pattern, leave Visual, record the pattern as the
/// last search (with its direction, so `n`/`N` continue with it) and in the search history, and give back
/// the `count`-th search it runs — the mapping's `<Esc>{count}n`, one more backward when the cursor rests
/// past the selection's start. No register is touched. An empty selection (an empty line) is E348 and
/// nothing more runs; picked outside Visual (the palette) it does nothing.
fn selection_search(
    ed: &mut Editing,
    engine: &mut InputEngine,
    forward: bool,
    count: u32,
) -> Option<Command> {
    let found = ed.ws.selection_search();
    ed.run(Command::EnterNormal);
    let (pattern, past_start) = found?;
    if pattern.is_empty() {
        ed.status.error("E348: No string under cursor");
        return None;
    }
    engine.set_last_search(pattern.clone(), forward);
    engine.push_search_history(&pattern);
    Some(Command::Search {
        op: ruse_core::SearchOp::Move,
        count: count.saturating_add(u32::from(!forward && past_start)),
        pattern,
        backward: !forward,
        offset: ruse_core::SearchOffset::None,
    })
}

/// The message of a search CTRL-C stopped (#1670), an error as nvim's `e_interr`.
pub(super) const INTERRUPTED: &str = "Interrupted";

/// Whether `cmd` scans the buffer for a pattern (`/ ? n N * # gd gn`), so CTRL-C can stop it (#1670).
fn is_search(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Search { .. }
            | Command::SearchNext(_)
            | Command::SearchPrev(_)
            | Command::SearchWordUnder { .. }
            | Command::SearchObject { .. }
            | Command::GotoFirstMatch(_)
    )
}

/// Whether `cmd` is a search the engine issued with no previous pattern to repeat (an empty one, #1173),
/// or a `gn`/`gN` with none to match (#1184).
pub(super) fn no_previous_pattern(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Search { pattern, .. } | Command::SearchObject { pattern, .. } if pattern.is_empty()
    )
}

/// Whether `cmd` is a search whose pattern matches nowhere in the focused buffer; if so the status gets
/// Vim's `E486` (`:help E486`). The test is a search from the cursor in the command's direction that
/// stops at the first landing (#1670), so it costs what the search does; a pattern that can span a line
/// break (`\n`, `\_x`) is left to the search itself. Under 'nowrapscan' a search fails whenever it finds no
/// target before the edge of the buffer, `*`/`#` too, with `E385` (forward) or `E384` (backward) in place
/// of `E486`, as nvim (#1558). A search the user interrupted (CTRL-C) fails too, with nvim's `Interrupted`
/// error, and the cursor stays.
pub(super) fn search_misses(cmd: &Command, ws: &mut Workspace, status: &mut Status) -> bool {
    if !ws.focused().view.wrapscan() {
        return search_hits_edge(cmd, ws, status);
    }
    let (pattern, backward) = match cmd {
        Command::Search {
            pattern, backward, ..
        } => (pattern, *backward),
        Command::SearchNext(pattern) => (pattern, false),
        Command::SearchPrev(pattern) => (pattern, true),
        _ => return false,
    };
    if pattern.is_empty() || pattern.contains("\\n") || pattern.contains("\\_") {
        return false;
    }
    match ws.search_finds(pattern, backward) {
        Ok(false) if ruse_core::interrupt::interrupted() => {
            status.error(INTERRUPTED);
            true
        }
        Ok(false) => {
            status.error(format!("E486: Pattern not found: {pattern}"));
            true
        }
        // A malformed pattern (`/\(`, `/a\{`) fails with the pattern reader's error, and nothing runs (#1087).
        Err(e @ ruse_core::RegexError::Syntax(_)) => {
            status.error(regex_error_msg(&e));
            true
        }
        _ => false,
    }
}

/// [`search_misses`] under 'nowrapscan' (#1558): a search (`/`, `?`, `n`, `N`, `*`, `#`, `g*`, `g#`, under an
/// operator or `!` too) with no target before the edge fails with `E385` / `E384`, also when the pattern
/// matches nowhere. The planner's own span is the test, so the message agrees with what the search does.
fn search_hits_edge(cmd: &Command, ws: &mut Workspace, status: &mut Status) -> bool {
    let (pattern, backward) = match cmd {
        Command::Search {
            pattern, backward, ..
        } => (pattern.clone(), *backward),
        Command::SearchNext(pattern) => (pattern.clone(), false),
        Command::SearchPrev(pattern) => (pattern.clone(), true),
        Command::SearchWordUnder {
            forward,
            whole_word,
            ..
        } => match ws.word_search_pattern(*whole_word) {
            Some(pattern) => (pattern, !*forward),
            None => return false,
        },
        _ => return false,
    };
    if pattern.is_empty() {
        return false;
    }
    // A malformed pattern fails with the pattern reader's error first (#1087).
    if let Err(e @ ruse_core::RegexError::Syntax(_)) =
        ruse_core::Regex::compile(&pattern, ws.focused().view.search_options())
    {
        status.error(regex_error_msg(&e));
        return true;
    }
    if ws.span_lines(cmd).is_some() {
        return false;
    }
    if ruse_core::interrupt::interrupted() {
        status.error(INTERRUPTED); // CTRL-C stopped the search
        return true;
    }
    status.error(crate::app::ex_range::search_hit_edge(&pattern, backward));
    true
}

/// Resolve a Normal-mode INFO command (`ga`/`:ascii` → [`Command::AsciiInfo`], `CTRL-G` →
/// [`Command::FileInfo`], `g CTRL-G` → [`Command::CursorInfo`]) into its status-line message against the
/// focused buffer, or `None` for any other command. These print only — the buffer is never mutated — so the
/// run loop just sets `status` and skips dispatch. Splitting this out keeps the whole
/// keystroke→Command→message path unit-testable without a session.
/// `ga` is not kept in `:messages` and `CTRL-G` is (nvim v0.12.6); `g8` and `g CTRL-G` follow them.
/// `final_newline` is whether a write of the focused buffer ends it with a newline (`g CTRL-G` counts the
/// bytes a write gives, RFC-0024 §3). CTRL-G's tags follow `shm` (`m`, `r`) and `read_only`, the focused
/// buffer's `'readonly'`.
pub(super) fn info_status(
    cmd: &Command,
    ws: &Workspace,
    final_newline: bool,
    shm: &crate::app::shortmess::Shortmess,
    read_only: bool,
) -> Option<Msg> {
    match cmd {
        Command::AsciiInfo => {
            let pane = ws.focused();
            Some(Msg::echo(ruse_core::ascii_info(
                pane.doc.bytes(),
                pane.view.cursor(),
            )))
        }
        Command::Utf8Info => {
            let pane = ws.focused();
            Some(Msg::echo(ruse_core::utf8_info(
                pane.doc.bytes(),
                pane.view.cursor(),
            )))
        }
        Command::FileInfo => {
            let id = ws.focused_buffer();
            let name = ws.buffer_name(id);
            let pane = ws.focused();
            Some(Msg::info(shm.file_info(
                name,
                pane.doc.is_modified(),
                read_only,
                pane.doc.bytes(),
                pane.view.cursor(),
            )))
        }
        Command::CursorInfo => {
            let pane = ws.focused();
            // The `Col` vcol uses the View's `'tabstop'` (ruse's default is 4, not nvim's 8) — the same width
            // the renderer paints tabs at, so it reflects the on-screen layout the user actually sees.
            Some(Msg::info(ruse_core::cursor_pos_info(
                pane.doc.bytes(),
                pane.view.cursor(),
                pane.view.cell_rules(),
                final_newline,
            )))
        }
        _ => None,
    }
}

/// Whether a write of the focused buffer ends it with a newline: `'endofline'`, or the write policy.
pub(super) fn writes_final_newline(files: &Files, ws: &Workspace) -> bool {
    files
        .write
        .add_final_newline(crate::app::file_cmds::buffer_format(
            files,
            ws.focused_buffer(),
        ))
}

/// An undo command whose 'foldopen' needs it to have changed something: `u`, `C-r` and `g+` that find
/// nothing to undo or redo keep the fold closed in nvim, while `g-` at the oldest state opens it.
fn undoes_nothing_keeps_folds(cmd: &Command) -> bool {
    matches!(cmd, Command::Undo | Command::Redo | Command::UndoNewer)
}
