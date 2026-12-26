//! The bodies of the longer Ex commands `Session::execute_ex_parsed` dispatches (#1353): each one a
//! method that borrows the `Session` fields it uses, as the dispatcher did.
//!
//! This file keeps the line-range edits and listings that run one core `ExCmd` or print lines
//! (`:put`, `:z`, `:set`, `:mark`, `:>`/`:<`, `:d`, `:p`, `:retab`, `:j`, `:t`, `:y`, `:=`, `:only`).
//! The other families are children (#1500): `:s`/`:&` in [`substitute`], `:g` in [`global`], the
//! file and buffer commands in [`files`], the shell and terminal commands in [`shell`], the fold
//! commands in [`folds`], and the pickers and reports in [`listings`].

use crate::app::session::{
    give_report, goto_line, lines_outcome, place_cursor, regex_error_msg, report, run_ex, to_i64,
    Editing, ExCmd, ExOutcome, FrameCtx, Session, Step,
};
use ruse_core::{LineAddr, SubRange};

mod files;
#[cfg(test)]
pub(crate) use files::CD_PINNED;
mod folds;
mod global;
mod listings;
mod shell;
mod substitute;

pub(in crate::app::session) use substitute::LastSubstitute;

impl Session {
    /// `:[line]put [reg]` — put a register's text LINEWISE as new whole line(s) after the addressed
    /// line (a charwise register is still put as whole lines — the linewise-forcing rule).
    pub(in crate::app::session) fn ex_put(
        &mut self,
        addr: LineAddr,
        reg: Option<char>,
        above: bool,
    ) {
        let Session { ed, ui_opts, .. } = self;
        let target = put_target(ed, addr);
        // `:put!` puts above the line (#609).
        let addr = if above {
            crate::app::session::ex_line::put::put_above(addr)
        } else {
            addr
        };
        let n = ed.ws.resolve_addr(addr).map_or(0, |dest| {
            lines_outcome(&run_ex(
                ExCmd::Put { dest, reg },
                &mut ed.ws,
                &mut ed.recorded,
            ))
        });
        if n > 0 {
            give_report(&mut ed.status, report::more(to_i64(n), ui_opts.report));
        } else if !matches!(reg, Some('+' | '*')) {
            // An empty register: nvim's `ex_put` moves the cursor to the addressed line, then `do_put`
            // saves it for undo, marks the cursor and reports `E353` (#2513): the put of nothing a `p`
            // makes, which says E353 itself.
            if let Some(line) = target {
                goto_line(line.max(1), ed);
            }
            ed.step(Step::Register(reg));
            ed.step(Step::Put);
        } else {
            ed.status.clear();
        }
    }

    /// `:[line]put[!] ={expr}` (#1342): evaluate `expr` (an empty one is the last expression, nvim's
    /// `expr_line`), store the result in the `"=` register and put it as [`Session::ex_put`] puts a
    /// register. An expression that does not evaluate puts nothing: nvim's error for it (`E15`, `E121`,
    /// `E488`, … — [`ruse_core::ExprError::message`], #1570) with the cursor on the addressed line, as
    /// nvim's `ex_put` moves it there before it reads the register. With no expression at all (an empty
    /// one, none typed before) nothing is put and nothing is said.
    pub(in crate::app::session) fn ex_put_expr(
        &mut self,
        addr: LineAddr,
        expr: String,
        above: bool,
    ) {
        let expr = self.engine.take_expr_line(expr);
        let ed = &mut self.ed;
        let error = match ruse_core::eval_expr(&expr) {
            Ok(bytes) => {
                let value = ruse_core::Register::expr_result(bytes);
                let name = Some('=');
                run_ex(
                    ExCmd::Register { name, value },
                    &mut ed.ws,
                    &mut ed.recorded,
                );
                return self.ex_put(addr, name, above);
            }
            // `None` for an empty expression: none was ever typed, and nvim says nothing.
            Err(e) => e.message(),
        };
        if let Some(line) = put_target(ed, addr) {
            goto_line(line.max(1), ed);
        }
        if let Some(msg) = error {
            ed.status.error(msg);
        }
    }

    /// `:z` (#609): a window of lines around the addressed one; the cursor goes to the line nvim's
    /// `ex_z` picks, at column 0 when that is another line.
    pub(in crate::app::session) fn ex_z(&mut self, spec: crate::input::ZSpec, frame: &FrameCtx) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ex_filter,
            ui_opts,
            ..
        } = self;
        let cols = frame.cols;
        let text_rows = frame.text_rows;
        let rects = &frame.rects;
        let keep = match crate::app::session::ex_line::filter::filter_keep(ws, ex_filter.as_ref()) {
            Ok(keep) => keep,
            Err(e) => {
                status.error(regex_error_msg(&e));
                return;
            }
        };
        let (lnum, addressed) = match spec.line {
            Some(r) => (crate::app::dispatch::resolve_normal_range(ws, r).1, true),
            None => (
                crate::app::dispatch::resolve_normal_range(ws, ruse_core::SubRange::CurrentLine).1,
                false,
            ),
        };
        let win_h = usize::from(rects.get(ws.focus()).map_or(text_rows, |r| r.h));
        // Twice `'scroll'` (half the window) with one window, the window less 3 with more, and the
        // screen less one row under `!` (nvim's `Rows - 1`, whatever `'cmdheight'` is).
        let window = if spec.bang {
            usize::from(frame.rows.saturating_sub(1))
        } else if ws.window_count() == 1 {
            win_h / 2 * 2
        } else {
            win_h.saturating_sub(3)
        };
        let pane = ws.focused();
        let b = pane.doc.bytes();
        let nlines = crate::app::dispatch::line_count(b);
        let cur = ruse_core::text::pos::line_of(b, pane.view.cursor()) + 1;
        let (start, end, curs) =
            crate::app::session::ex_line::print::z_window(&spec, lnum, addressed, window, nlines);
        let dashes = "-".repeat(usize::from(cols).saturating_sub(1));
        let mut rows = Vec::new();
        for n in start..=end {
            let mark = spec.kind == Some('=') && n == lnum;
            if mark {
                rows.push(dashes.clone());
            }
            rows.extend(crate::app::session::ex_line::print::rows(
                b,
                n,
                n,
                spec.flags,
                pane.view.tabs(),
                ui_opts.display.uhex(),
                &*keep,
            ));
            if mark {
                rows.push(dashes.clone());
            }
        }
        if curs != cur {
            let at = crate::app::session::ex_line::put::line_start(b, curs);
            place_cursor(ws, recorded, at);
        }
        crate::app::session::ex_line::print::show_rows(rows, status);
    }

    /// `:set` / `:setlocal` / `:setglobal` (#614): the grammar is `input/set_cmd.rs`, the values it
    /// reads and writes are behind `set_exec::OptionHost`.
    pub(crate) fn ex_set(&mut self, line: crate::input::options::set::SetLine, frame: &FrameCtx) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            engine,
            folds,
            fold_rev,
            search_hl,
            hlsearch_on,
            incsearch_on,
            scrolloff,
            ui_opts,
            opt_sources,
            ex_verbose,
            readonly,
            terminals,
            ..
        } = self;
        let cols = frame.cols;
        let win_height = frame.rects.get(ws.focus()).map_or(0, |r| usize::from(r.h));
        let mut host = crate::app::set_exec::OptionHost {
            ws,
            recorded,
            engine,
            hlsearch_on,
            search_hl,
            incsearch_on,
            scrolloff,
            folds,
            fold_rev,
            sources: opt_sources,
            ui: ui_opts,
            files,
            readonly,
            terminals,
            win_height,
            screen_rows: frame.rows,
        };
        let out = crate::app::set_exec::run_set(&line, &mut host, cols as usize, *ex_verbose);
        status.history_mut().set_cap(ui_opts.message_history());
        status.set_more(ui_opts.more);
        // A listing (`:set`, `:set all`) starts on the row after the typed command line, as nvim's does;
        // the values asked for (`:set ts? sw?`) take the command line's row.
        if out.listing {
            status.output(out.rows);
        } else {
            crate::app::session::ex_line::print::show_rows(out.rows, status);
        }
        if let Some(e) = out.error {
            status.error(e);
        }
    }

    /// `:[range]mark {x}` / `:[range]k{x}` (#1088).
    pub(in crate::app::session) fn ex_mark(&mut self, range: SubRange, name: char) {
        let Session {
            ed: Editing { ws, recorded, .. },
            ..
        } = self;
        let line = match range {
            ruse_core::SubRange::WholeFile => {
                crate::app::dispatch::line_count(ws.focused().doc.bytes())
            }
            range => ws.resolve_range(range).1,
        };
        let mark = ExCmd::Mark {
            line,
            name,
            nonblank: true,
        };
        run_ex(mark, ws, recorded);
    }

    /// `:[range]>` / `:[range]<` — shift the range's lines one indent level per repeated verb char,
    /// reusing the core `>>`/`<<` shift (no range = the current line).
    pub(in crate::app::session) fn ex_shift(&mut self, range: SubRange, left: bool, levels: u32) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            folds,
            ui_opts,
            ..
        } = self;
        let (first, last) = ws.resolve_range(range);
        let ex = ExCmd::Shift {
            first,
            last,
            left,
            levels: levels.min(ruse_core::MAX_SHIFT_LEVELS),
        };
        let n = lines_outcome(&run_ex(ex, ws, recorded));
        give_report(
            status,
            report::shifted(
                n,
                left,
                levels.min(ruse_core::MAX_SHIFT_LEVELS),
                ui_opts.report,
            ),
        );
        // A shift opens the fold the cursor ends in (nvim's `op_shift`), as `>>` does.
        if let Some(fv) = folds.get_mut(&ws.focused_view()) {
            let pane = ws.focused();
            crate::ui::window::folds::open_at(
                fv,
                ruse_core::text::pos::line_of(pane.doc.bytes(), pane.view.cursor()),
            );
        }
    }

    /// `:[range]d` — delete the range's lines (no range = the current line) as one undo group.
    /// `:d`, `:>` and `:<` are jumps from where the cursor stood (nvim's `ex_operators`, #1119).
    pub(in crate::app::session) fn ex_delete(
        &mut self,
        range: SubRange,
        reg: Option<char>,
        flags: Option<crate::input::PrintFlags>,
    ) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ui_opts,
            ..
        } = self;
        let (first, last) = ws.resolve_range(range);
        let n = lines_outcome(&run_ex(ExCmd::Delete { first, last, reg }, ws, recorded));
        match flags {
            // `:dl`/`:dp` (#1241): show the new current line, as `ex_may_print` does.
            Some(flags) => {
                let pane = ws.focused();
                let b = pane.doc.bytes();
                let line = ruse_core::text::pos::line_of(b, pane.view.cursor()) + 1;
                let tab_width = pane.view.tabs();
                let uhex = ui_opts.display.uhex();
                status.echo(
                    crate::app::session::ex_line::print::rows(
                        b,
                        line,
                        line,
                        flags,
                        tab_width,
                        uhex,
                        &|_| true,
                    )
                    .pop()
                    .unwrap_or_default(),
                );
            }
            // nvim says this instead of the count when the buffer is left empty.
            None if ws.focused().doc.bytes().is_empty() => {
                status.echo("--No lines in buffer--");
            }
            None => give_report(status, report::more(-to_i64(n), ui_opts.report)),
        }
    }

    /// `:p`, `:l`, `:nu`, `:#` (#609): the range's lines in the message area, filtered by a `:filter`;
    /// the cursor goes to the last line of the range at the wanted column, as `:N` does.
    pub(in crate::app::session) fn ex_print(
        &mut self,
        range: SubRange,
        flags: crate::input::PrintFlags,
    ) {
        let Session {
            ed,
            ex_filter,
            ui_opts,
            ..
        } = self;
        let keep =
            match crate::app::session::ex_line::filter::filter_keep(&ed.ws, ex_filter.as_ref()) {
                Ok(keep) => keep,
                Err(e) => {
                    ed.status.error(regex_error_msg(&e));
                    return;
                }
            };
        let (first, last) = crate::app::dispatch::resolve_normal_range(&ed.ws, range);
        let pane = ed.ws.focused();
        let rows = crate::app::session::ex_line::print::rows(
            pane.doc.bytes(),
            first,
            last,
            flags,
            pane.view.tabs(),
            ui_opts.display.uhex(),
            &*keep,
        );
        goto_line(last, ed);
        crate::app::session::ex_line::print::show_rows(rows, &mut ed.status);
    }

    /// `:retab` (#609).
    pub(in crate::app::session) fn ex_retab(
        &mut self,
        range: SubRange,
        bang: bool,
        tabstop: Option<Box<ruse_core::VarStops>>,
    ) {
        let Session {
            ed: Editing { ws, recorded, .. },
            ..
        } = self;
        let (first, last) = ws.resolve_range(range);
        let ex = ExCmd::Retab {
            first,
            last,
            bang,
            tabstop: tabstop.map(|v| *v),
        };
        run_ex(ex, ws, recorded);
    }

    /// `:[range]j[oin][!]` — join the range's lines into one, reusing the core `J`/`gJ` join (no range =
    /// the current line, which joins with the next). `bang` is the raw `gJ` form. As nvim's `ex_join`
    /// (#2518), one line is no range to join: given by two addresses (`pair`: `:2,2j`, `:2j1`) it joins
    /// nothing, and given by one on the last line (`:$j`) it beeps; either way the cursor goes to that
    /// line, its column kept (clamped to the line).
    pub(in crate::app::session) fn ex_join(&mut self, range: SubRange, bang: bool, pair: bool) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ..
        } = self;
        let (first, last) = ws.resolve_range(range);
        let (_, nlines) = ws.resolve_range(SubRange::WholeFile);
        if first == last && (pair || last >= nlines) {
            let at = same_column_on(ws, first);
            place_cursor(ws, recorded, at);
            if !pair {
                ws.beep();
            }
            return;
        }
        let ex = ExCmd::Join {
            first,
            last,
            no_space: bang,
        };
        // nvim's `:j` gives no report, whatever the count.
        run_ex(ex, ws, recorded);
        status.clear();
    }

    /// `:[range]t {addr}` / `:copy` — copy the range's lines to after the destination line.
    pub(in crate::app::session) fn ex_copy(&mut self, range: SubRange, dest: LineAddr) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ui_opts,
            ..
        } = self;
        let ((first, last), dest) = (ws.resolve_range(range), ws.resolve_addr(dest));
        let copied =
            dest.and_then(
                |dest| match run_ex(ExCmd::Copy { first, last, dest }, ws, recorded) {
                    ExOutcome::Relocated(n) => n,
                    _ => None,
                },
            );
        match copied {
            Some(n) => give_report(status, report::more(to_i64(n), ui_opts.report)),
            None => status.error("E486: invalid copy"),
        }
    }

    /// `:[range]y` — yank the range's lines linewise into the unnamed register (like `yy`).
    pub(in crate::app::session) fn ex_yank(&mut self, range: SubRange, reg: Option<char>) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ui_opts,
            ..
        } = self;
        let (first, last) = ws.resolve_range(range);
        let n = lines_outcome(&run_ex(ExCmd::Yank { first, last, reg }, ws, recorded));
        give_report(status, report::yanked(n, false, reg, ui_opts.report));
    }

    /// `:=` (#609): the last line number of the range, or of the buffer.
    pub(in crate::app::session) fn ex_line_number(&mut self, range: Option<SubRange>) {
        let Session {
            ed: Editing { ws, status, .. },
            ..
        } = self;
        let n = match range {
            Some(r) => crate::app::dispatch::resolve_normal_range(ws, r).1,
            None => crate::app::dispatch::line_count(ws.focused().doc.bytes()),
        };
        status.info(n.to_string());
    }

    /// `:only`.
    pub(in crate::app::session) fn ex_only(&mut self) {
        let Session {
            ed: Editing { ws, status, .. },
            ..
        } = self;
        status.echo(match ws.only() {
            0 => "already one window".into(),
            1 => "1 window closed".into(),
            n => format!("{n} windows closed"),
        });
    }
}

/// The 1-based line a `:put` at `addr` leaves the cursor on when it puts nothing (the addressed line, as
/// nvim's `ex_put` moves the cursor there before it reads the register), or `None` off the buffer.
/// The cursor's byte column carried to 1-based `line` of the focused buffer, clamped to its last char
/// (nvim sets `w_cursor.lnum` and `check_cursor` fixes the column).
fn same_column_on(ws: &ruse_core::Workspace, line: usize) -> usize {
    let pane = ws.focused();
    let b = pane.doc.bytes();
    let cur = pane.view.cursor().0;
    let col = cur - ruse_core::text::pos::line_start(b, ruse_core::BytePos(cur)).0;
    let start = ruse_core::text::pos::nth_line_start(b, line.saturating_sub(1)).0;
    let end = ruse_core::text::pos::line_end(b, ruse_core::BytePos(start)).0;
    let mut at = (start + col).min(end);
    if at == end && end > start {
        at -= 1;
    }
    while at > start && b.get(at).is_some_and(|&c| c & 0xC0 == 0x80) {
        at -= 1;
    }
    at
}

fn put_target(ed: &Editing, addr: LineAddr) -> Option<usize> {
    let pane = ed.ws.focused();
    let b = pane.doc.bytes();
    let cur = ruse_core::text::pos::line_of(b, pane.view.cursor());
    addr.insert_index(cur, crate::app::dispatch::line_count(b))
}
