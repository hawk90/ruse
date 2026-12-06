//! The `'.` a run of typeahead chars leaves in Insert mode (#1650).
//!
//! nvim's `insertchar` (edit.c) inserts a typed char one at a time (`ins_char`, each moving `'.` onto it),
//! except when more input is already pending (`vpeekc() != NUL`): then it takes the plain chars that follow
//! as one string and inserts it with `ins_str`, whose `changed_bytes` marks the change at the string's
//! first char. Keys a `:normal`, a macro replay or a `.` feed are all pending at once, so each of their runs
//! leaves `'.` on its first char, where keys typed one by one leave it on the last.
//!
//! The frontend says which keys are typeahead ([`View::typeahead`](super::super::View)); this module
//! keeps the open run and moves the newest change-list entry back to its start.

use crate::{Command, EditorState, Mode, Revision};

/// nvim's `INPUT_BUFLEN`: the most chars one run takes; the next char starts a new run.
const INPUT_BUFLEN: usize = 100;

/// An open typeahead run: the chars one `ins_str` would take so far.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TypeaheadRun {
    /// The run's first char: the run's `'.`.
    start: usize,
    /// Where the next char of the run goes (just past the last one).
    next: usize,
    /// The chars taken so far.
    len: usize,
    /// The virtual column the next char goes to (`'textwidth'` ends a run there).
    vcol: usize,
    /// The buffer revision the last char left: any other change in between ends the run.
    rev: Revision,
}

/// A char a run can hold: one byte, not one of the keys `insertchar` treats as special (`ISSPECIAL`: a
/// control char, DEL and up, `0` and `^`, which `CTRL-D` reads after them).
fn plain(c: char) -> bool {
    c.is_ascii() && c >= ' ' && c != '\x7f' && c != '0' && c != '^'
}

/// After `cmd` committed: when it typed a plain char in Insert mode that continues the open run, put `'.`
/// back on the run's first char; open a run at the char when more typeahead follows it. `entry_mode` is the
/// mode the command began in.
pub(super) fn settle(st: &mut EditorState, cmd: &Command, entry_mode: Mode, entry_rev: Revision) {
    let open = st.view.typeahead_run.take();
    let Command::InsertChar(c) = *cmd else {
        return;
    };
    // `'cindent'` and an indenter (nvim's `'indentexpr'`) re-indent on typed keys, Replace mode replaces
    // char by char: nvim takes no run then (`cindent_on()`, `REPLACE_FLAG`).
    if !plain(c)
        || entry_mode != Mode::Insert
        || st.view.mode != Mode::Insert
        || st.view.format.cindent
        || st.view.indenter
        || st.view.keep_jumps
        || st.doc.revision() == entry_rev
    {
        return;
    }
    let b = st.doc.bytes();
    let Some(at) = st.view.cursor.checked_sub(1) else {
        return;
    };
    if b.get(at) != Some(&(c as u8)) {
        return;
    }
    // nvim's `comp_textwidth`: `'textwidth'`, else the window less `'wrapmargin'`.
    let tw = st.view.text_width_for(false);
    let run = match open {
        // Only a char of the same batch continues the run: one typed after it was not pending with it.
        Some(r)
            if st.view.typeahead
                && r.next == at
                && r.rev == entry_rev
                && r.len < INPUT_BUFLEN
                && (tw == 0 || r.vcol < tw) =>
        {
            if let Some(dot) = st.view.changes.last_mut() {
                *dot = r.start;
            }
            TypeaheadRun {
                next: at + 1,
                len: r.len + 1,
                vcol: r.vcol + 1,
                rev: st.doc.revision(),
                ..r
            }
        }
        // The run takes the next char only if it is already pending when this one goes in.
        _ if !st.view.typeahead => return,
        // The column only matters under `'textwidth'`; finding it walks the line (#1231).
        _ => TypeaheadRun {
            start: at,
            next: at + 1,
            len: 1,
            vcol: if tw == 0 {
                0
            } else {
                crate::motion::vcol_of(
                    b,
                    crate::motion::line_start(b, at),
                    at,
                    st.view.cell_rules(),
                ) + 1
            },
            rev: st.doc.revision(),
        },
    };
    if st.view.typeahead {
        st.view.typeahead_run = Some(run);
    }
}
