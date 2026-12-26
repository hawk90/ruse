//! `<Esc>` closing a blockwise insert-replicate session (`CTRL-V` `I`/`A`/`c`): the top row's typed
//! text replicated down the block, or a block change broken by a `<CR>`.

use super::{edit, motion, nop, BytePos, Edit, GroupHint, Mode, Plan};
use crate::editor::planner::block_insert_point;
use crate::editor::{line_cells, range, BlockInsert, MarkAt, MarkCol, OpMarks};
use crate::motion::{line_end, line_start};
use crate::text::undo_cursor::UndoEntry;
use crate::{CellRules, EditList};

/// The change marks of a block insert or change whose `<Esc>` copies the typed text down the block, as
/// nvim's `op_insert` / `op_change` leave them (#1302): `'[` `']` the Insert's own (where it began and where
/// `<Esc>` found the caret), except that `block_insert` (`I`/`A`) moves `']` to the end of the text it put
/// on the block's bottom row (`bottom`, when that row took it); `'.` column 0 of the line below the top one,
/// from the `changed_lines(start + 1, 0, ..)` that ends the copy even when every row was skipped. `None`
/// for a one-row block, where nothing is copied. Each mark is a line and column of the text BEFORE the
/// copy, which only inserts within lines below the top one: nvim's marks keep their raw columns there.
fn replicate_marks(
    b: &[u8],
    cur: usize,
    session: &BlockInsert,
    entry_start: Option<usize>,
    bottom: Option<MarkAt>,
) -> Option<OpMarks> {
    if session.rows_below == 0 {
        return None;
    }
    let at = |p: usize| {
        let ls = line_start(b, p);
        MarkAt::new(crate::text::pos::raw::line_of(b, ls), MarkCol::Byte(p - ls))
    };
    let s = entry_start.unwrap_or(cur);
    let top = crate::text::pos::raw::line_of(b, session.top_line_start);
    Some(OpMarks {
        start: at(s.min(cur)),
        end: bottom.unwrap_or_else(|| at(s.max(cur))),
        dot: MarkAt::new(top + 1, MarkCol::Byte(0)),
    })
}

/// What ends a blockwise insert-replicate session: `<Esc>` back to Normal, or `i_CTRL-O`, after which the
/// Insert goes on (#2009). nvim's `ins_esc` steps the caret left only for `<Esc>`; under `CTRL-O`
/// (`restart_edit`) it stays where the typing left it, unless `op_insert` puts it back on the block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Exit {
    Esc,
    OneShot,
}

impl Exit {
    fn mode(self) -> Mode {
        match self {
            Exit::Esc => Mode::Normal,
            Exit::OneShot => Mode::Insert,
        }
    }

    /// The caret `<Esc>` would leave at `esc`, or, for `CTRL-O`, the caret `cur` as typing left it.
    fn rest(self, esc: usize, cur: usize) -> usize {
        match self {
            Exit::Esc => esc,
            Exit::OneShot => cur,
        }
    }
}

/// Finish a blockwise insert-replicate session (`<Esc>` after `CTRL-V` `I`/`A`/`c`): take the text typed
/// on the top row since `session.insert_start` and insert it at `session.target_col` on each of the
/// `rows_below` rows beneath the top line. `append` rows pad short lines with spaces; non-append (`I`/`c`)
/// rows shorter than the target column are skipped (Vim). A newline typed on the top row aborts the
/// replicate (Vim). For `I`/`A` the cursor returns to the block's top-left corner (`session.top_left`);
/// for `c` (change) it rests one char left of the top row's typed text — the normal Insert-exit position,
/// which Vim keeps for a block change (matters only when more than one char was typed). `entry_start` is
/// where the Insert began (the view's `insert_start`), for the change marks. Under `exit` `CTRL-O` the
/// mode stays Insert and a caret `<Esc>` would step left stays put.
pub(super) fn block_replicate(
    b: &[u8],
    cur: usize,
    session: BlockInsert,
    entry_start: Option<usize>,
    hint: GroupHint,
    ts: CellRules,
    exit: Exit,
) -> Plan {
    let nop = |cursor: usize| nop(exit.rest(cursor, cur), exit.mode());
    let mut start = session.insert_start;
    // Insert left the block's top line (a `<BS>` at its start joined it onto the line above): nothing is
    // replicated, as Vim's `op_insert` gives up when the cursor's line changed, and the cursor steps left
    // as a plain `<Esc>` does. `insert_start` and `top_left` no longer point into that line.
    let cur_ls = line_start(b, cur);
    let tls = session.top_line_start;
    if session.change && cur_ls > tls && line_start(b, tls) == tls {
        return block_change_split(b, cur, &session, entry_start, hint, ts, exit);
    }
    if cur_ls != tls {
        return nop(motion::prev_boundary(b, cur).max(cur_ls));
    }
    // The cursor rests at the block's top-left when the session ends — for `I`/`A`, and for a `c` where the
    // typed run is empty/aborted (nothing to sit after). A non-empty block CHANGE instead rests one char
    // left of the top row's typed text (Vim's normal Insert-exit), computed once `typed` is known below.
    let end_cursor = session.top_left.min(b.len());
    // A `<BS>` past the insert start and wider text typed over it (`c<BS><BS>é`) can leave `start` inside a
    // char. nvim copies the net bytes added from the start column regardless and writes a split char onto
    // the rows below (verified vs nvim v0.12.6); here the copy starts at the next char instead (#1149).
    while start < cur && start < b.len() && (b[start] & 0xC0) == 0x80 {
        start += 1;
    }
    // The text typed on the top row. Empty (or containing a newline) → nothing to replicate. With nothing
    // typed the cursor steps left as a plain `<Esc>` does: nvim's `op_insert` / `op_change` move it back to
    // the block only after copying (`l<C-v>jjc<Esc>` rests on column 0, `A<Esc>` on the block's last column).
    if cur <= start {
        return nop(motion::prev_boundary(b, cur).max(cur_ls));
    }
    if b[start..cur].contains(&b'\n') {
        return nop(end_cursor);
    }
    // `op_insert` puts the caret back on the block's corner after copying, under `CTRL-O` too; a block
    // change leaves it where typing (or `<Esc>`) did.
    let typed = &b[start..cur];
    let rest_cursor = if session.change {
        exit.rest(motion::prev_boundary(b, cur), cur)
    } else {
        end_cursor
    };

    let mut edits: Vec<Edit> = Vec::new();
    let mut rs = session.top_line_start;
    // `']` at the end of what the bottom row took (nvim's `block_insert`); a block change leaves it alone.
    let mut bottom = None;
    for i in 0..session.rows_below {
        let le = line_end(b, rs);
        if le >= b.len() {
            break; // no further line to replicate onto
        }
        rs = le + 1;
        let row_le = line_end(b, rs);
        let mut mark_end = |col: usize| {
            if i + 1 == session.rows_below && !session.change {
                bottom = Some(MarkAt::new(
                    crate::text::pos::raw::line_of(b, rs),
                    MarkCol::Byte(col),
                ));
            }
        };
        if session.to_eol {
            // `$A`: append at THIS row's own end (ragged), never a fixed column.
            mark_end(row_le - rs + typed.len());
            edits.push(Edit::insert(BytePos(row_le), typed.to_vec()));
            continue;
        }
        // Non-append + short row: skipped (Vim leaves lines shorter than the block's left edge untouched).
        if !session.append && line_cells(b, rs, ts) < session.target_col {
            continue;
        }
        let (at, del, pre, post) =
            block_insert_point(b, rs, session.target_col, ts, session.append);
        let mut ins = vec![b' '; pre];
        ins.extend_from_slice(typed);
        ins.extend(std::iter::repeat_n(b' ', post));
        mark_end(at - rs + ins.len());
        edits.push(Edit::replace(BytePos(at), del, ins));
    }
    let op_marks = replicate_marks(b, cur, &session, entry_start, bottom);
    if edits.is_empty() {
        return Plan {
            op_marks,
            ..super::nop(rest_cursor, exit.mode())
        };
    }
    let list = EditList::new(edits).expect("block-replicate inserts are disjoint (one per line)");
    // `I`/`A`: nvim's `block_insert` saves the rows below as one entry. A change (`c`): `op_change` copies
    // into them without saving them, as `op_delete` saved the block.
    let undo_entry = if session.change {
        UndoEntry::Covered
    } else {
        UndoEntry::One
    };
    Plan {
        op_marks,
        undo_entry,
        ..edit(list, rest_cursor, exit.mode(), hint)
    }
}

/// A block change (`c`/`C`) whose Insert broke the top row with a `<CR>` (#1142), as nvim's `op_change`:
/// the text the top row GREW by (its length now less its length when Insert began), taken from the insert
/// column, goes into the lines BELOW the top row by line number, the rows the block had: the lines the
/// `<CR>` opened come first, so `x<CR>y` over two rows writes the `x` into the `y` line too. A line that
/// ends before the block's left column is skipped. The cursor stays where `<Esc>` leaves it, at its byte
/// column.
fn block_change_split(
    b: &[u8],
    cur: usize,
    session: &BlockInsert,
    entry_start: Option<usize>,
    hint: GroupHint,
    ts: CellRules,
    exit: Exit,
) -> Plan {
    let cur_ls = line_start(b, cur);
    let rest = exit.rest(motion::prev_boundary(b, cur).max(cur_ls), cur);
    let tls = session.top_line_start;
    let tle = line_end(b, tls);
    let mut at = session.insert_start.clamp(tls, tle);
    let grew = (tle - tls).saturating_sub(session.top_len);
    let mut end = (at + grew).min(tle);
    // nvim copies bytes; a character the cut would split is left out, at either end (#2009).
    while end > at && end < tle && (b[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    while at < end && (b[at] & 0xC0) == 0x80 {
        at += 1;
    }
    if end <= at {
        return nop(rest, exit.mode());
    }
    let text = &b[at..end];
    let mut edits: Vec<Edit> = Vec::new();
    let mut rs = tls;
    for _ in 0..session.rows_below {
        let le = line_end(b, rs);
        if le >= b.len() {
            break;
        }
        rs = le + 1;
        if line_cells(b, rs, ts) < session.target_col {
            continue;
        }
        edits.push(Edit::insert(
            BytePos(range::want_col(b, rs, session.target_col, ts)),
            text.to_vec(),
        ));
    }
    let op_marks = replicate_marks(b, cur, session, entry_start, None);
    if edits.is_empty() {
        return Plan {
            op_marks,
            ..nop(rest, exit.mode())
        };
    }
    // The lines above the cursor's grew; its own line keeps the cursor's byte column.
    let shift: usize = edits
        .iter()
        .filter(|e| e.pos.0 < cur_ls)
        .map(|e| e.ins.len())
        .sum();
    let list = EditList::new(edits).expect("one insert per line, top to bottom: disjoint");
    // nvim's `op_change` copies into the lines below without saving them: `op_delete` saved the block.
    Plan {
        op_marks,
        undo_entry: UndoEntry::Covered,
        ..edit(list, rest + shift, exit.mode(), hint)
    }
}
