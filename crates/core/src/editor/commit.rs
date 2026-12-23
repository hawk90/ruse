//! The commit half of the plan / commit pipeline (RFC-0012): [`commit`] applies a `Plan`, and
//! [`apply_command`] plans and commits one command, with the change marks, registers, jumps, Insert state
//! and `curswant` bookkeeping around them. Moved out of `editor/mod.rs` (#1379); a child module, so it
//! reads the private `EditorState` and `View` fields as before.
//!
//! The helpers around the core live in children (#1504): [`placement`] (the `[`/`]` span, the change start
//! and the undo landing), [`classify`] (command predicates), [`insert_state`] (Insert-session bookkeeping)
//! and [`curswant`] (the sticky wanted column).

use super::{
    lisp, planner, prepare_selection_op, Action, BlockGeom, Mark, MarkAt, MarkCol, MarkWrite,
    OpMarks, RegWrite, Unchanged, UndoStep, MAXCOL,
};
use crate::motion::{self, col_of, line_end, line_start, prev_grapheme, snap};
use crate::{
    plan, BlockInsertKind, CaretGravity, Command, Document, EditList, EditorState, Effect,
    GroupHint, Mode, Plan, RegisterStore, SelectKind, Tracked, VisualOp,
};

mod classify;
mod curswant;
mod insert_state;
mod placement;
mod typeahead;

use classify::{adds_text, is_jump, uses_reg_one};
use curswant::{keeps_curswant_on_failure, update_curswant};
use insert_state::{
    drop_opened_line_undo, opened_line_start, select_replace_start, set_insert_state,
    track_insert_start, Opened,
};
use placement::{change_start, edit_bracket, undo_step, undo_target};
pub(crate) use typeahead::TypeaheadRun;

/// Whether `mode` is one of the text-entry sessions (Insert / Replace / VirtualReplace) — used to decide how
/// the `[`/`]` change marks are bounded (a whole typed run, tracked from session entry to exit) versus a
/// one-shot Normal edit (bounded directly by its [`EditList`]).
fn is_text_entry(mode: Mode) -> bool {
    matches!(mode, Mode::Insert | Mode::Replace | Mode::VirtualReplace)
}

/// The text-entry commands that splice text at the caret in one step, and change nothing when the text is
/// empty (#2018).
fn splices_text(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::InsertRegister(_)
            | Command::InsertEval(_)
            | Command::InsertPaste(_)
            | Command::ReplacePaste(_)
            | Command::EmacsPaste(_)
    )
}

/// The `'>`-side end of a Visual area left with the cursor at `cursor`: where the cursor is, except that a
/// charwise or blockwise area whose cursor last moved with `curswant` at MAXCOL (`v$`, `$vj`;
/// [`View::visual_eol`]) ends one past its line's last char, where nvim's Visual cursor rests
/// (`coladvance(MAXCOL)` stops on the NUL with `'selection'` inclusive), so its raw column is the line's
/// length (#1304). The offset stays on the cursor, which every reader of the area
/// already handles.
fn visual_end(st: &EditorState, cursor: usize, kind: SelectKind) -> Mark {
    if kind == SelectKind::Linewise || !st.view.visual_eol || st.view.curswant != MAXCOL {
        return Mark::at(cursor);
    }
    Mark {
        at: cursor,
        past: line_end(st.doc.bytes(), cursor).saturating_sub(cursor),
    }
}

/// Apply a plan to the state, returning the effects the frontend must perform.
pub fn commit(st: &mut EditorState, plan: Plan) -> Vec<Effect> {
    // `"x` sets the one-shot pending register and nothing else — it must NOT be cleared by the tail below
    // (that clear is what consumes the selection on the FOLLOWING command), so it returns early.
    if let Action::SetPending(name) = plan.action {
        st.view.pending_register = name;
        return plan.effects;
    }
    // `"=<expr><CR>`: store the evaluated result into the `"=` slot and arm `=` as the pending register, so
    // the NEXT paste reads it. Returns early like `SetPending` — it must not fall into the tail that clears
    // the pending register (that clear is what consumes the selection on the FOLLOWING command).
    if let Action::SetExprPending(result) = plan.action {
        st.view.registers.set_expr(result);
        st.view.pending_register = Some('=');
        return plan.effects;
    }
    let entry_selection = st.view.mode.selection();
    let entry = Entry {
        cursor: st.view.cursor,
        anchor: st.view.anchor,
        mode: st.view.mode,
        // Every command outside a text-entry session is a new change for `U`; inside one only the first
        // change is (and the first after an undo break, which the transaction's `BreakBefore` hint carries).
        new_command: !is_text_entry(st.view.mode),
        undo_entry: plan.undo_entry,
        saves_line: !plan.saves_no_line,
    };
    // Whether the buffer ended in a newline before this command: only then is a cursor left at the end
    // the phantom slot (see the clamp below). `x` on the one char of an unterminated last line leaves that
    // line empty, which the byte model spells the same as a final newline.
    let entry_terminated = st.doc.bytes().last() == Some(&b'\n');
    // A lone empty line, which a delete leaves as the emptied buffer: the same one empty line to nvim.
    let entry_lone_empty = st.doc.bytes() == b"\n";
    // The undo group before the command: an edit that leaves a different one began a new undo step.
    let entry_group = st.doc.history().current_group();
    // Leaving a selection remembers it (anchor, active end, kind) for `gv` and `'<`/`'>` — the depth-1
    // slice of D-027's selection history — BEFORE the operator's edit, so the edit carries it as nvim's
    // `mark_adjust` carries `b_visual` (#686).
    // A dot-repeat's rebuilt area (nvim's `redo_VIsual`) is not remembered (#1304).
    if plan.mode.selection().is_none() {
        if let (Some(kind), Some(a)) = (entry_selection, entry.anchor) {
            if !std::mem::take(&mut st.view.redo_visual) {
                st.view.last_visual = Some((Mark::at(a), visual_end(st, entry.cursor, kind), kind));
                st.view.visual_mode_eval = Some(kind);
                st.view.visual_one_end = None;
            }
        }
    }
    let replace_run = matches!(plan.action, Action::ReplaceTxn { .. });
    // Vim `` `^ ``: leaving Insert for Normal records where the caret was (the pre-clamp insert position),
    // so `gi` resumes Insert exactly there. A block insert's `<Esc>` replicates the typed text down the
    // block after nvim's `ins_esc` set the mark, so that edit carries it (#1306); the autoindent cleanup
    // runs before (`stop_insert`), so the mark is where the caret rests after it.
    let leaving_insert = matches!(st.view.mode, Mode::Insert) && matches!(plan.mode, Mode::Normal);
    let block_insert_esc = leaving_insert && st.view.block_insert.is_some();
    if block_insert_esc {
        st.view.last_insert = Some(Mark::at(entry.cursor));
    }
    let entry_rev = st.doc.revision();
    let line_undo = matches!(plan.action, Action::LineUndo);
    let applied = apply_action(st, plan.action, plan.mode, &entry);
    // The cursor the plan computed is valid for the post-action buffer, except undo/redo which resize the
    // text unpredictably — clamp and snap to a char boundary either way.
    // `g;`/`g,` navigate the change list: the action stepped `change_idx` above and yielded the target
    // (or `None` at an end), which overrides the plan's placeholder cursor for this frame only.
    let resolved_cursor = applied.nav_target.unwrap_or(plan.cursor);
    st.view.cursor = snap(st.doc.bytes(), resolved_cursor);
    if leaving_insert && !block_insert_esc {
        let at = if st.doc.revision() == entry_rev {
            entry.cursor
        } else {
            st.view.cursor
        };
        st.view.last_insert = Some(Mark::at(at));
    }
    st.view.mode = plan.mode;
    st.view.last_was_edit = plan.is_edit;
    // Vim change list: an edit records where it happened (the cursor it left behind) as the newest entry,
    // which is also the `` `. `` mark. Motions/undo/g;/g, don't push. Snapped below with the other offsets.
    // An operator with its own marks (`OpMarks`) records its `'.` instead, and a no-op one still makes a
    // change there: nvim's operator began an undo step (`u_save`) and called `changed_lines` (#1302).
    let op_marks = plan.op_marks.map(|m| resolve_op_marks(&st.doc, m));
    // A yank's marks are only `'[` `']`: it changes nothing. A no-op `<Esc>` ending a block insert stays in
    // the insert's undo step, as nvim's `block_insert` saves into it.
    let yank = matches!(plan.set_register, Some(RegWrite::Yank(..)));
    // Deleting a lone empty line (`dd`, `dgg` on `[""]`) leaves the one empty line nvim had: no line
    // changed, so no `'.` (#2514).
    let deletes = matches!(
        plan.set_register,
        Some(RegWrite::Edit(_) | RegWrite::EditRingOne(_))
    );
    let same_lines = entry_lone_empty
        && !is_text_entry(plan.mode)
        && (st.doc.bytes().is_empty() || (deletes && !plan.is_edit && st.doc.bytes() == b"\n"));
    if (plan.is_edit || (op_marks.is_some() && !yank)) && !same_lines {
        let new_step = (!plan.is_edit && !is_text_entry(entry.mode))
            || st.doc.history().current_group() != entry_group;
        // A change typed in Insert/Replace puts `'.` where it began, on the char it typed (nvim's
        // `ins_char` → `changed_bytes` at that char's column), not on the caret after it (#1302).
        let typed = is_text_entry(entry.mode) && is_text_entry(st.view.mode);
        let at = match applied.edit_span {
            Some((s, _)) if typed => s,
            _ => st.view.cursor,
        };
        let dot = op_marks.map_or(at, |(_, _, dot)| dot);
        st.view.push_change(&st.doc, dot, new_step);
        let b = st.doc.bytes();
        st.view.dot_past_end |= op_marks.is_some() && !st.view.keep_jumps && past_last_line(b, dot);
    }
    // nvim's `u_undoline` calls `changed_bytes(lnum, 0)`: `U` leaves `'.` at column 0 of its line.
    if line_undo && st.doc.revision() != entry_rev {
        let ls = line_start(st.doc.bytes(), st.view.cursor);
        st.view.push_change(&st.doc, ls, false);
    }
    let leaving_entry = set_change_marks(st, &entry, &plan.set_register, &applied);
    let black_hole_yank = yank && st.view.pending_register == Some('_');
    if let Some((start, end, _)) = op_marks.filter(|_| !black_hole_yank) {
        st.view.change_start = Some(start);
        st.view.change_end = Some(end);
    }
    if let Some(u) = plan.unchanged {
        leave_unchanged(st, u);
    }
    st.view.snap_offsets(st.doc.bytes());
    // The `<BS>`-restore history lives only while a replace session is active; drop it on any exit, and
    // on a caret jump inside one (`<Left>`, `<End>`): nvim's `stop_arrow` starts a fresh run there, so a
    // `<BS>` after it restores nothing typed before it (#727).
    if !matches!(st.view.mode, Mode::Replace | Mode::VirtualReplace)
        || (!replace_run && st.view.cursor != entry.cursor)
    {
        st.view.replace_stack.clear();
    }
    // A blockwise insert-replicate session lives only while Insert is held; drop it on any exit (the
    // `<Esc>` that closes it already read the session to build the replicate before this runs).
    if st.view.mode != Mode::Insert {
        st.view.block_insert = None;
    }
    settle_normal_cursor(st, plan.is_edit, leaving_entry, entry_terminated);
    write_register(st, plan.set_register);
    set_anchor_and_mark(
        st,
        entry_selection.is_some(),
        entry.cursor,
        plan.set_anchor,
        plan.set_mark,
    );
    // The pending register (`"x`) is one-shot: any command other than `SetRegister` (which returned early
    // above) consumes it. Cleared here AFTER the register write so a stray `"x` before a non-register
    // command is simply forgotten, and a later plain edit never leaks into the named slot.
    st.view.pending_register = None;
    let mut effects = plan.effects;
    effects.extend(applied.extra);
    effects
}

/// What an operator that changed no text leaves beyond its undo step, which its empty transaction made
/// ([`Unchanged`], #2515): `'[` `']` where it ran, `'.` only when nvim's operator still called
/// `changed_lines`. Its step continues into the Insert a `c` opens, as nvim's `op_change` saves the line
/// once for both.
fn leave_unchanged(st: &mut EditorState, u: Unchanged) {
    let at = |m: MarkAt| {
        resolve_op_marks(
            &st.doc,
            OpMarks {
                start: m,
                end: m,
                dot: m,
            },
        )
        .0
    };
    if let Some((start, end)) = u.marks {
        st.view.change_start = Some(at(start));
        st.view.change_end = Some(at(end));
    }
    if let Some(dot) = u.dot {
        let dot = at(dot).at;
        st.view.push_change(&st.doc, dot, true);
    }
    st.view.last_was_edit = true;
}

/// The state a command found, read before [`commit`] runs its action.
struct Entry {
    cursor: usize,
    anchor: Option<usize>,
    mode: Mode,
    /// Whether the command starts a new change for `U` (see [`commit`]).
    new_command: bool,
    /// How the plan's edits map onto Vim undo entries ([`Plan::undo_entry`], #1612).
    undo_entry: crate::undo_cursor::UndoEntry,
    /// Whether the change saves its line for `U` (not `=`, #2516).
    saves_line: bool,
}

/// What a plan's action left for the rest of [`commit`] to read.
#[derive(Default)]
struct Applied {
    /// The `[`/`]` change-mark span of a Normal-mode edit, read off the plan's edits (post-edit coords)
    /// before they are moved into a Transaction. A yank has no edits; its span rides in `RegWrite::Yank`.
    edit_span: Option<(usize, usize)>,
    /// `g;`/`g,`, the jumplist and undo resolve their destination here (they step state the pure planner
    /// cannot); it overrides the plan's cursor.
    nav_target: Option<usize>,
    /// The lines an undo/redo leaves `[`, `]` and `.` on (#1168).
    undo_marks: Option<crate::undo_cursor::ChangeMarks>,
    /// Effects the commit itself adds (a failed `g;`/`CTRL-O`), after the plan's own.
    extra: Vec<Effect>,
}

/// Run a plan's action: apply its edits, step undo or a list, or arm a session.
fn apply_action(st: &mut EditorState, action: Action, mode: Mode, entry: &Entry) -> Applied {
    let mut out = Applied::default();
    match action {
        Action::Txn { edits, hint } => {
            out.edit_span = apply_planned(st, edits, hint, entry);
        }
        Action::ReplaceTxn {
            edits,
            hint,
            push,
            pop,
        } => {
            out.edit_span = apply_planned(st, edits, hint, entry);
            let keep = st.view.replace_stack.len().saturating_sub(pop);
            st.view.replace_stack.truncate(keep);
            st.view.replace_stack.extend(push);
        }
        Action::Undo => undo_nav(st, &mut out, mode, |d, t| {
            UndoStep::Undo.take(d, entry.cursor, t)
        }),
        Action::Redo => undo_nav(st, &mut out, mode, |d, t| {
            UndoStep::Redo.take(d, entry.cursor, t)
        }),
        Action::UndoChrono { older } => undo_nav(st, &mut out, mode, |d, t| {
            UndoStep::Chrono { older }.take(d, entry.cursor, t)
        }),
        Action::LineUndo => out.nav_target = st.line_undo_at(entry.cursor),
        Action::JumpChange { older } => {
            // A change on a line shortened since rests on its last char, as `` `a `` does (#728).
            let target = st.view.nav_change(older);
            // The newest entry on the line past the buffer's end (a join or a delete that took the last
            // line, #1302) is no line: nvim's `E19`, and the cursor stays.
            let newest = st.view.change_idx + 1 == st.view.changes.len();
            if newest && st.view.dot_past_end && target.is_some_and(|p| p >= st.doc.bytes().len()) {
                out.extra.push(Effect::Status(
                    "E19: Mark has invalid line number".to_string(),
                ));
                out.extra.push(Effect::Beep);
                return out;
            }
            out.nav_target = target.map(|p| planner::mark_char_target(st.doc.bytes(), p, mode));
            if out.nav_target.is_none() {
                // nvim's `nv_pcmark`: each end of the change list has its own error.
                let msg = if st.view.changes.is_empty() {
                    "E664: Changelist is empty"
                } else if older {
                    "E662: At start of changelist"
                } else {
                    "E663: At end of changelist"
                };
                out.extra.push(Effect::Status(msg.to_string()));
                out.extra.push(Effect::Beep);
            }
        }
        Action::JumpList { older } => {
            out.nav_target = st.view.nav_jump(older, entry.cursor, st.doc.bytes());
            if out.nav_target.is_none() {
                out.extra.push(Effect::Beep);
            }
        }
        Action::SetNamedMark { ch } => {
            st.view.set_named_mark(ch, st.view.cursor);
        }
        Action::BlockInsertArm {
            edits,
            hint,
            session,
        } => {
            // A block change that removes nothing is still an undo step (`UndoEntry::Unchanged`, #2623).
            if !edits.is_empty() || entry.undo_entry.steps_without_edits() {
                out.edit_span = apply_planned(st, edits, hint, entry);
            }
            // Retain this block's geometry so a later `.` (dot-repeat) can rebuild an equivalent block at
            // the caret. Set on ARM (the geometry is known here) so it is available before the session's
            // `<Esc>` closes; the dot-replay re-arms with the SAME geometry, so `..` stays idempotent.
            let kind = if session.change {
                BlockInsertKind::Change
            } else if session.append {
                BlockInsertKind::Append
            } else {
                BlockInsertKind::Insert
            };
            st.view.last_block_geom = Some(BlockGeom {
                height: session.rows_below + 1,
                width: session.width,
                kind,
                to_eol: session.to_eol,
            });
            st.view.block_insert = Some(session);
        }
        Action::Nop => {}
        // Handled by the early return above; the buffer-mutating tail never runs for them.
        Action::SetPending(_) => unreachable!("SetPending is handled before the action match"),
        Action::SetExprPending(_) => {
            unreachable!("SetExprPending is handled before the action match")
        }
    }
    out
}

/// Apply a plan's edits as one transaction whose cursor is where the change began; the `[`/`]` span of
/// the edits, in post-edit coordinates.
fn apply_planned(
    st: &mut EditorState,
    edits: EditList,
    hint: GroupHint,
    entry: &Entry,
) -> Option<(usize, usize)> {
    let span = edit_bracket(&edits);
    let start = change_start(
        st.doc.bytes(),
        entry.mode,
        entry.cursor,
        entry.anchor,
        &edits,
    );
    // `U` returns to the column the change saved its line at, where the operator had moved the cursor
    // (nvim's `u_saveline` reads `w_cursor` after `op_tilde` went to the start, #2516).
    st.doc
        .prime_line_undo(start, entry.new_command, entry.saves_line);
    st.apply_planned_txn(edits, hint, start, entry.undo_entry);
    span
}

/// One undo-tree step (`u`, `CTRL-R`, `g-`/`g+`): where it puts the cursor and the marks it leaves.
fn undo_nav(
    st: &mut EditorState,
    out: &mut Applied,
    mode: Mode,
    step: impl FnOnce(&mut Document, &mut [Tracked]) -> Option<crate::undo_cursor::UndoCursor>,
) {
    let placed = undo_step(st, st.view.cursor, step);
    out.nav_target = placed.map(|p| undo_target(st, p, mode));
    out.undo_marks = placed.map(|p| p.marks);
}

/// The `[`/`]` change marks and the `.` entry an undo leaves; whether the command left a text-entry
/// session.
fn set_change_marks(
    st: &mut EditorState,
    entry: &Entry,
    set_register: &Option<RegWrite>,
    applied: &Applied,
) -> bool {
    let (entry_mode, entry_cursor) = (entry.mode, entry.cursor);
    let plan_mode = st.view.mode;
    let undo_marks = applied.undo_marks;
    let edit_span = applied.edit_span;
    // Undo and redo put `[`/`]` at column 0 of the first and last line they re-applied, and `.` (the newest
    // change-list entry, without starting a new one) at column 0 of the top line of the last entry they
    // re-applied: nvim's `u_undoredo` and `changed_lines` (#1168).
    if let Some(m) = undo_marks {
        // From the line index: no count from byte 0 on the undo path (RFC-0042 R1).
        let doc = &st.doc;
        st.view.change_start = Some(Mark::at(doc.nth_line_start(m.start_line).0));
        st.view.change_end = Some(Mark::at(doc.nth_line_start(m.end_line).0));
        if let Some(line) = m.last_change_line {
            st.view.push_change(doc, doc.nth_line_start(line).0, false);
        }
    }
    // Vim `[`/`]` change marks: bound the last changed OR yanked text. A text-entry session (Insert/Replace)
    // is ONE change bracketed from where it began to the caret at exit (so `ihello<Esc>` brackets the whole
    // run, not just the last typed char); a one-shot Normal edit is bounded by its `EditList`; a yank by the
    // span carried in `RegWrite::Yank`. `]` is stored as the LAST char (inclusive) for delete/replace/put/
    // yank, but as the exclusive insert END-caret for a session — the jump's EOL clamp reconciles both to
    // match Neovim. Individual keystrokes WITHIN a session don't touch the marks (only entry/exit do).
    let entering_entry = !is_text_entry(entry_mode) && is_text_entry(plan_mode);
    let leaving_entry = is_text_entry(entry_mode) && !is_text_entry(plan_mode);
    if entering_entry {
        st.view.insert_start = Some(st.view.cursor);
    }
    if leaving_entry {
        let start = st.view.insert_start.unwrap_or(entry_cursor);
        st.view.change_start = Some(Mark::at(start.min(entry_cursor)));
        st.view.change_end = Some(Mark::at(start.max(entry_cursor)));
        st.view.insert_start = None;
    } else if !is_text_entry(plan_mode) {
        // A completed Normal-mode edit, or a yank (which carries its own span since it makes no edits).
        // A yank into the black hole is nothing to do for nvim's `op_yank`: it returns before the marks.
        let yank_span = match set_register {
            Some(RegWrite::Yank(_, span)) if st.view.pending_register != Some('_') => Some(*span),
            _ => None,
        };
        if let Some((s, e)) = edit_span.or(yank_span) {
            let b = st.doc.bytes();
            let s = s.min(b.len());
            st.view.change_start = Some(Mark::at(s));
            // A change that reaches the buffer's end ends on its last char: the final newline is no
            // position (`yyjp` on the last line: `']` on the put line's last char, RFC-0024).
            let e = e.min(crate::motion::content_end(b)).max(s);
            st.view.change_end = Some(Mark::at(if e > s { prev_grapheme(b, e) } else { s }));
        }
    }
    leaving_entry
}

/// An operator's [`OpMarks`] on the text after it: `('[, '], '.)`. `'[` and `']` keep a byte column past
/// their line's end, or inside a multibyte char, as their raw column beyond the offset (#1615); `'.` is a
/// change-list offset, clamped onto its line.
fn resolve_op_marks(doc: &crate::Document, m: OpMarks) -> (Mark, Mark, usize) {
    let b = doc.bytes();
    let at = |m: MarkAt| {
        // The line index, not a count from byte 0: every operator resolves its marks (RFC-0042 R1).
        let ls = doc.nth_line_start(m.line).0;
        let len = line_end(b, ls) - ls;
        let (col, raw) = match m.col {
            MarkCol::Byte(c) => (c, true),
            MarkCol::LineEnd => (len, true),
            MarkCol::LastByte => (len.saturating_sub(1), true),
            MarkCol::LastChar => (len.saturating_sub(1), false),
        };
        let on = ls + col.min(len);
        let at = snap(b, on);
        Mark {
            at,
            past: if raw {
                on - at + col.saturating_sub(len)
            } else {
                0
            },
        }
    };
    (at(m.start), at(m.end), at(m.dot).at)
}

/// Where an edit leaves the on-char cursor: never on the newline, never inside a cluster, never on the
/// phantom slot after the final newline.
fn settle_normal_cursor(
    st: &mut EditorState,
    is_edit: bool,
    leaving_entry: bool,
    entry_terminated: bool,
) {
    // Vim never rests the Normal-mode cursor on the newline: after an edit that leaves it beyond the final
    // char of a non-empty line, pull it back onto the last char (e.g. `dw` on the last word → the cursor
    // clamps to the trailing char rather than the line end). Scoped to edits in Normal mode so it never
    // touches Insert's legitimate cursor-past-end, and guarded by `ls < le` so an empty line keeps `[n,0]`.
    // Gated on `CaretGravity::OnChar` (D-050): the Emacs profile is BetweenChar, so Emacs point legitimately
    // rests on the after-last slot and must NOT be clamped (`kill-line`/`yank` land point N+1, not N).
    if is_edit && st.view.mode == Mode::Normal && st.view.caret == CaretGravity::OnChar {
        let b = st.doc.bytes();
        let le = line_end(b, st.view.cursor);
        let ls = line_start(b, st.view.cursor);
        if st.view.cursor == le && ls < le {
            st.view.cursor = motion::prev_grapheme(b, le);
        }
    }
    // The on-char cursor never rests inside a cluster, whatever put it there (#2519): a search landing on
    // a composing mark (`/\%u0301`), or an edit that joins the text around it into one cluster, deleting a
    // byte that is not UTF-8 from between a base and a combining mark (#1232). It goes to the cluster's
    // start, as nvim's `mb_adjust_cursor` puts it on a char's head.
    if st.view.caret == CaretGravity::OnChar && !is_text_entry(st.view.mode) {
        let b = st.doc.bytes();
        let cur = st.view.cursor;
        if cur < b.len() && b[cur] != b'\n' {
            let head = motion::prev_grapheme(b, motion::next_grapheme(b, cur));
            if head < cur {
                st.view.cursor = head;
            }
        }
    }
    // The phantom slot after the final newline is not a line (#677): an on-char caret outside text entry
    // never rests there, whatever put it there (a motion running off the end, a linewise delete of the last
    // line, undo). Exempt where the byte model cannot tell that slot from a real empty last line: leaving
    // Insert (the caret is on the line just typed into, as after `o` on an unterminated last line), and a
    // buffer that was unterminated before the command (`x` emptying its last line).
    if st.view.caret == CaretGravity::OnChar
        && !is_text_entry(st.view.mode)
        && !leaving_entry
        && entry_terminated
    {
        st.view.cursor = motion::off_phantom_at(st.doc.bytes(), st.view.cursor);
    }
}

/// Write what a plan captured into the pending register (or the unnamed one), and keep the Emacs kill run.
fn write_register(st: &mut EditorState, set_register: Option<RegWrite>) {
    // A yank/delete/change writes its captured span into the pending register (or unnamed when none),
    // mirroring the unnamed slot on a named write; append (`"A`) is handled inside the store. An Emacs kill
    // additionally ACCUMULATES onto the unnamed entry when the previous command was also a kill, and always
    // marks the run so the next kill accumulates onto it; any other command breaks the run.
    let was_kill = st.view.last_was_kill;
    st.view.last_was_kill = false;
    match set_register {
        Some(RegWrite::Edit(reg)) => st.view.registers.delete(st.view.pending_register, reg),
        Some(RegWrite::EditRingOne(reg)) => {
            st.view
                .registers
                .delete_ring(st.view.pending_register, reg, true);
        }
        Some(RegWrite::Replaced(reg)) => st.view.registers.delete(None, reg),
        Some(RegWrite::Yank(reg, _)) => st.view.registers.yank(st.view.pending_register, reg),
        Some(RegWrite::KillAppend(reg)) => {
            if was_kill {
                st.view.registers.kill_append(reg);
            } else {
                st.view.registers.write(st.view.pending_register, reg);
            }
            st.view.last_was_kill = true;
        }
        Some(RegWrite::KillPrepend(reg)) => {
            if was_kill {
                st.view.registers.kill_prepend(reg);
            } else {
                st.view.registers.write(st.view.pending_register, reg);
            }
            st.view.last_was_kill = true;
        }
        Some(RegWrite::Write(reg)) => st.view.registers.write(st.view.pending_register, reg),
        None => {}
    }
}

/// The selection anchor and the Emacs mark after a command, snapped into the text.
fn set_anchor_and_mark(
    st: &mut EditorState,
    was_selection: bool,
    entry_cursor: usize,
    set_anchor: Option<usize>,
    set_mark: Option<MarkWrite>,
) {
    // Maintain the selection anchor: set it when entering a selection mode (Visual/Select; the fixed end
    // is where the cursor was), keep it while staying in one — including across a Visual↔Select CTRL-G
    // toggle, since both are selection modes — and clear it on any exit to Normal/Insert.
    match (was_selection, st.view.mode.selection().is_some()) {
        (false, true) => st.view.anchor = Some(entry_cursor),
        // Leaving a selection (remembered for `gv` above, before the edit) drops the anchor.
        (_, false) => st.view.anchor = None,
        (true, true) => {}
    }
    // A text object in a selection mode overrides the anchor to span the object (both ends move at once).
    if let Some(a) = set_anchor {
        st.view.anchor = Some(a);
    }
    // Keep the raw-offset anchor valid: an edit applied while in Visual mode can resize the buffer under it,
    // and a stale anchor past the new end would make `selection_range` slice out of bounds (a core panic).
    // Snapping clamps it into range and onto a char boundary. The edit-tracking anchor-store position that
    // would move the anchor *semantically* with the edit is deferred (D-027); v0 only guarantees totality.
    if let Some(a) = st.view.anchor {
        st.view.anchor = Some(snap(st.doc.bytes(), a));
    }
    // The Emacs mark (D-027): a plan installs or drops it; otherwise it persists. Snap it into range like the
    // anchor so an edit that resized the buffer under it can never make `KillRegion` slice out of bounds.
    match set_mark {
        Some(MarkWrite::Set(m)) => st.view.mark = Some(m),
        None => {}
    }
    if let Some(m) = st.view.mark {
        st.view.mark = Some(snap(st.doc.bytes(), m));
    }
}

/// Convenience: plan then commit one command, then maintain the sticky desired column (curswant).
pub fn apply_command(st: &mut EditorState, cmd: &Command) -> Vec<Effect> {
    // A command that adds text to the emptied buffer adds it to its one line (RFC-0024 §5).
    if st.makes_the_emptied_line() && adds_text(st, cmd) {
        return st.on_the_emptied_line(|st| apply_command_here(st, cmd));
    }
    apply_command_here(st, cmd)
}

fn apply_command_here(st: &mut EditorState, cmd: &Command) -> Vec<Effect> {
    // `%` follows the View's `'lisp'` rules while the command runs (#1163).
    let _lisp = crate::findmatch::lisp_scope(st.view.format.lisp);
    // A resolved Ex edit (RFC-0020) runs the same `EditorState` method the live Ex command runs; it has no
    // plan of its own.
    if let Command::Ex(ex) = cmd {
        st.apply_ex(ex);
        return Vec::new();
    }
    // A jump records the position it LEAVES onto the jumplist (Vim), so `CTRL-O` can return there.
    let jump_from = is_jump(cmd).then_some(st.view.cursor);
    // A rebuilt area that never reached the commit leaving it (a refused operator) is not kept.
    st.view.redo_visual = false;
    prepare_selection_op(st, cmd);
    let (entry_mode, entry_cursor, entry_rev) = (st.view.mode, st.view.cursor, st.doc.revision());
    let entry_was_edit = st.view.last_was_edit;
    // The buffer as the command found it (a refcount, not a copy): the entry column and line below are
    // measured from it only when needed, since finding them walks the line from its start (#1231).
    let entry_text = st.doc.text_arc();
    let entry_col = || {
        col_of(
            &entry_text,
            line_start(&entry_text, entry_cursor),
            entry_cursor,
        )
    };
    let opened = Opened::of(st, cmd);
    let mut p = plan(st, cmd);
    // `'nomodifiable'` (#619): a command that would change the text or step the undo history does
    // nothing but say E21 (nvim checks `MODIFIABLE` before each change), so no register, mark or mode
    // change happens either.
    if !st.doc.is_modifiable()
        && matches!(
            p.action,
            Action::Txn { .. }
                | Action::ReplaceTxn { .. }
                | Action::Undo
                | Action::Redo
                | Action::LineUndo
                | Action::UndoChrono { .. }
        )
    {
        return vec![Effect::Status(crate::document::E21.to_string())];
    }
    // A linewise change (`cc`, `S`, `Vc`) leaves its line with the kept indent and nothing typed: the
    // same autoindent cleanup an opened line gets applies (nvim's `op_change` sets `did_ai`).
    let linewise_change = entry_mode != Mode::Insert
        && p.mode == Mode::Insert
        && matches!(&p.set_register, Some(RegWrite::Edit(r) | RegWrite::EditRingOne(r)) if r.is_linewise());
    if uses_reg_one(cmd) {
        if let Some(RegWrite::Edit(reg)) = p.set_register.take() {
            p.set_register = Some(RegWrite::EditRingOne(reg));
        }
    }
    // A refused register still ran the operator in nvim (`op_delete` fails inside `do_pending_operator`,
    // which has already set the wanted column), so it is not a failure that keeps the column (#1171).
    let refused = refuse_unwritable_register(st, cmd, &p);
    let was_refused = refused.is_some();
    if let Some(refused) = refused {
        p = refused;
    }
    // A Visual put leaves `'<` `'>` on what it put, in the selection's kind (nvim's `nv_put_opt` copies
    // `'[` `']` into `b_visual`, #1614); a dot-repeat's rebuilt area is not remembered. The put's marks lie
    // on the put text, so they are read at their in-buffer offsets (nvim has no past-end column there).
    let visual_put = matches!(cmd, Command::PasteSelection { .. })
        && entry_mode.selection().is_some()
        && !st.view.redo_visual;
    // The text before the plan's first edit is the same after it, unless something past the commit edits
    // too: what tells a key that stayed on its line without walking the line (#2058).
    let same = first_edit_pos(&p.action);
    // An operator that changed nothing made an undo step, but it still failed to move or change anything
    // for the wanted column's sake (`<C-a>` with no number, #1171, #2515).
    let unchanged = p.unchanged.is_some();
    let mut effects = commit(st, p);
    let committed = st.doc.revision();
    typeahead::settle(st, cmd, entry_mode, entry_rev);
    if visual_put && st.view.mode.selection().is_none() {
        if let (Some((_, _, kind)), Some(s), Some(e)) = (
            st.view.last_visual,
            st.view.change_mark_start(),
            st.view.change_mark_end(),
        ) {
            st.view.last_visual = Some((Mark::at(s.0), Mark::at(e.0), kind));
        }
    }
    // The uppercase line forms over a charwise or blockwise selection run linewise, so `visualmode()` says
    // linewise; `gv` and `'<`/`'>` keep the selection's kind (nvim's `v_visop` / `restore_visual_mode`, #1305).
    if forces_linewise(cmd, entry_mode) {
        st.view.visual_mode_eval = Some(SelectKind::Linewise);
    }
    effects.extend(lisp_reindent(
        st,
        cmd,
        linewise_change,
        opened.leader,
        entry_rev,
    ));
    let failed = !was_refused
        && st.view.cursor == entry_cursor
        && (st.doc.revision() == entry_rev || unchanged)
        && st.view.mode == entry_mode;
    let kept_col = failed && keeps_curswant_on_failure(st, cmd, effects.contains(&Effect::Beep));
    track_insert_start(st, cmd, entry_mode, entry_cursor, entry_rev, &entry_col);
    select_replace_start(st, cmd, entry_mode, entry_rev);
    drop_opened_line_undo(st, cmd, entry_rev);
    opened_line_start(st, cmd, entry_mode);
    // `CTRL-G U` + `<Left>`/`<Right>` moves without starting a new undo group.
    if matches!(cmd, Command::InsertCaretStep { .. }) {
        st.view.last_was_edit = entry_was_edit;
    }
    // A text-entry splice that inserts nothing (`i_CTRL-R` of an empty register, an `i_CTRL-R_=` with an
    // empty result, an empty paste) keeps the undo step going: nvim's `insert_reg` / `ins_eval` change
    // nothing and leave `ins_need_undo` alone, so the text typed after it joins the same step (#2018).
    if is_text_entry(entry_mode) && splices_text(cmd) && st.doc.revision() == entry_rev {
        st.view.last_was_edit = entry_was_edit;
    }
    // `i_CTRL-O` ended the Insert (nvim's `ins_esc`, #2009): a block session it closed is gone, and the
    // Insert the one-shot command returns to starts a fresh undo step.
    if matches!(cmd, Command::InsertOneShot) {
        st.view.block_insert = None;
        st.view.last_was_edit = false;
    }
    // A failed jump (a search that matches nowhere) records nothing.
    if let Some(from) = jump_from.filter(|_| !effects.contains(&Effect::Beep)) {
        // A jump edits nothing, except the untouched autoindent an Insert one-shot leaves behind
        // (`leave_autoindent`): the jump then leaves from where that removal put the cursor (#1368).
        let from = if st.doc.revision() == entry_rev {
            from
        } else {
            through_change(&entry_text, st.doc.bytes(), from)
        };
        st.view.push_jump(from);
    }
    let same = if st.doc.revision() == committed {
        same
    } else {
        0
    };
    set_insert_state(
        st,
        cmd,
        &opened,
        linewise_change,
        &entry_text,
        entry_cursor,
        same,
    );
    update_curswant(st, cmd, entry_mode, kept_col);
    // Where nvim's Visual cursor rests for the area's `'>` (#1304): a move with `curswant` at MAXCOL puts it
    // on the NUL; entering the selection does not move it.
    if st.view.mode.selection().is_some() {
        if entry_mode.selection().is_none() {
            st.view.visual_eol = false;
        } else if st.view.cursor != entry_cursor {
            st.view.visual_eol = st.view.curswant == MAXCOL;
        }
    }
    effects
}

/// Where a plan's first edit begins: the text before it is the same once the action applied (the final
/// newline [`crate::Document`] may add goes at the end). `0` for an action with no edits of its own.
fn first_edit_pos(action: &Action) -> usize {
    match action {
        Action::Txn { edits, .. }
        | Action::ReplaceTxn { edits, .. }
        | Action::BlockInsertArm { edits, .. } => edits.edits().first().map_or(0, |e| e.pos.0),
        _ => 0,
    }
}

/// Whether `cmd`, issued in `mode`, is a Visual operator nvim makes linewise before it runs (`v_visop`):
/// `D`/`X`/`Y`/`C`/`S`/`R` over a charwise selection, and `S`/`R` over a block (the block `D`/`C`/`X`/`Y`
/// stay blockwise, #1305).
fn forces_linewise(cmd: &Command, mode: Mode) -> bool {
    let Some(kind) = mode.selection() else {
        return false;
    };
    match cmd {
        Command::VisualOp(VisualOp::Lines(_)) => true,
        Command::VisualOp(VisualOp::BlockToEol(_)) => kind != SelectKind::Blockwise,
        _ => false,
    }
}

/// `'lisp'` under `'autoindent'`: the line an open or a linewise change leaves takes the Lisp indent
/// (nvim's `open_line` and `op_change` run `fixthisline(get_lisp_indent)`, #1163).
fn lisp_reindent(
    st: &mut EditorState,
    cmd: &Command,
    linewise_change: bool,
    opened_leader: bool,
    entry_rev: crate::Revision,
) -> Vec<Effect> {
    if st.view.format.lisp
        && st.view.indent.autoindent
        && st.view.mode == Mode::Insert
        && !opened_leader
        && st.view.caret == CaretGravity::OnChar
        && (linewise_change
            || (matches!(
                cmd,
                Command::OpenBelow | Command::OpenAbove | Command::InsertNewline
            ) && st.doc.revision() != entry_rev))
    {
        let b = st.doc.bytes();
        let row = crate::pos::raw::line_of(b, st.view.cursor);
        let cols = lisp::line_indent(b, row, st.view.indent.tabs(), &st.view.format.lispwords);
        let fix = planner::plan_set_indents(st, row, row, &[Some(cols)], GroupHint::Continue);
        return commit(st, fix);
    }
    Vec::new()
}

/// `p`, an offset into `old`, in `new`, which differs from it in one contiguous span: unchanged before
/// the span, shifted after it, and the span's start inside it.
pub(super) fn through_change(old: &[u8], new: &[u8], p: usize) -> usize {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    if p <= prefix {
        p
    } else if p >= old.len() - suffix {
        p + new.len() - old.len()
    } else {
        prefix
    }
}

/// A yank, delete or change naming a register it cannot write (`"/dd`, `":yy`, `"%cw` — the read-only
/// registers, #1022) fails as nvim's `op_delete`/`op_yank` do: nothing is captured or deleted, the cursor
/// goes to the start of the text the operator covered, a selection ends, and a change still enters Insert
/// there. `None` when the plan writes no register or may write the one named.
fn refuse_unwritable_register(st: &EditorState, cmd: &Command, p: &Plan) -> Option<Plan> {
    let (start, linewise, op) = match p.set_register.as_ref()? {
        RegWrite::Yank(reg, (s, _)) => (*s, reg.is_linewise(), planner::RefusedOp::Yank),
        RegWrite::Edit(reg) | RegWrite::EditRingOne(reg) => (
            match &p.action {
                Action::Txn { edits, .. } => edits.edits().first().map_or(p.cursor, |e| e.pos.0),
                _ => p.cursor,
            },
            reg.is_linewise(),
            if p.mode == Mode::Insert {
                planner::RefusedOp::Change
            } else {
                planner::RefusedOp::Delete
            },
        ),
        RegWrite::Replaced(_)
        | RegWrite::KillAppend(_)
        | RegWrite::KillPrepend(_)
        | RegWrite::Write(_) => return None,
    };
    if RegisterStore::is_writable(st.view.pending_register) {
        return None;
    }
    let mode = if p.mode == Mode::Insert {
        Mode::Insert
    } else {
        Mode::Normal
    };
    // A linewise range starts on its first line (#1174); the edit's start can be the newline before it.
    let start = linewise
        .then(|| planner::refused_linewise_cursor(st, cmd, op))
        .flatten()
        .unwrap_or(start);
    Some(Plan {
        action: Action::Nop,
        cursor: start.min(st.doc.bytes().len()),
        mode,
        is_edit: false,
        effects: vec![Effect::Beep, Effect::RegisterRefused],
        set_register: None,
        set_anchor: None,
        set_mark: None,
        op_marks: None,
        undo_entry: crate::undo_cursor::UndoEntry::PerEdit,
        unchanged: None,
        saves_no_line: false,
    })
}

/// Whether `pos` is the slot after a final newline: the line past the buffer's last (#1302).
fn past_last_line(b: &[u8], pos: usize) -> bool {
    pos >= b.len() && b.last() == Some(&b'\n')
}
