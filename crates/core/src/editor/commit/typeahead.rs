//! The `'.` a run of typeahead chars leaves in Insert mode (#1650).
//!
//! nvim's `insertchar` (edit.c) inserts a typed char one at a time (`ins_char`, each moving `'.` onto it),
//! except when more input is already pending (`vpeekc() != NUL`): then it takes the plain chars that follow
//! as one string and inserts it with `ins_str`, whose `changed_bytes` marks the change at the string's
//! first char. Keys a `:normal`, a macro replay or a `.` feed are all pending at once, so each of their runs
//! leaves `'.` on its first char, where keys typed one by one leave it on the last.
//!
//! An `i_CTRL-R` stuffs the register's text into the input (#2168), so that text is pending as a whole and
//! goes in by the same runs, whether its keys were typed or not. A redo (a `.`, a count's repeats,
//! `i_CTRL-A`) re-types the text the `<C-r>` inserted, not the `<C-r>`, so there the text continues the
//! run of the chars before it.
//!
//! The frontend says which keys are typeahead ([`View::typeahead`](super::super::View)) and which are a
//! redo; this module keeps the open run and moves the newest change-list entry back to its start.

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

impl TypeaheadRun {
    /// Whether the char at `at` joins this run, `tw` being the `'textwidth'` a run stops at.
    fn takes(&self, at: usize, tw: usize) -> bool {
        self.next == at && self.len < INPUT_BUFLEN && (tw == 0 || self.vcol < tw)
    }

    /// The run with the char at `at` added.
    fn take(self, at: usize) -> Self {
        TypeaheadRun {
            next: at + 1,
            len: self.len + 1,
            vcol: self.vcol + 1,
            ..self
        }
    }

    /// A run of the one char at `at`, in a buffer at `rev`.
    fn open(st: &EditorState, at: usize, tw: usize, rev: Revision) -> Self {
        let b = st.doc.bytes();
        TypeaheadRun {
            start: at,
            next: at + 1,
            len: 1,
            // The column only matters under `'textwidth'`; finding it walks the line (#1231).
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
            rev,
        }
    }
}

/// A char a run can hold: one byte, not one of the keys `insertchar` treats as special (`ISSPECIAL`: a
/// control char, DEL and up, `0` and `^`, which `CTRL-D` reads after them).
fn plain(c: char) -> bool {
    c.is_ascii() && c >= ' ' && c != '\x7f' && c != '0' && c != '^'
}

/// After `cmd` committed: when it typed a plain char in Insert mode that continues the open run, put `'.`
/// back on the run's first char; open a run at the char when more typeahead follows it. A register's text
/// (`i_CTRL-R`) goes in by runs of its own ([`settle_splice`]). `entry_mode` is the mode the command began
/// in.
pub(super) fn settle(st: &mut EditorState, cmd: &Command, entry_mode: Mode, entry_rev: Revision) {
    let open = st.view.typeahead_run.take();
    // `'cindent'` and an indenter (nvim's `'indentexpr'`) re-indent on typed keys, Replace mode replaces
    // char by char: nvim takes no run then (`cindent_on()`, `REPLACE_FLAG`).
    if entry_mode != Mode::Insert
        || st.view.mode != Mode::Insert
        || st.view.format.cindent
        || st.view.indenter
        || st.view.keep_jumps
    {
        return;
    }
    let c = match *cmd {
        Command::InsertChar(c) => c,
        // A charwise `-` is not stuffed: nvim's `insert_reg` puts it (`do_put`) and writes the `<C-r>-` key
        // itself into the redo buffer, so `'.` stays on the put's start and the text takes no run, in a redo
        // too, where that key ends the run before it. A small delete is always charwise; only a `-` set
        // otherwise (linewise, blockwise) is stuffed and goes in by runs, as nvim does.
        Command::InsertRegister('-')
            if st.view.registers.get(Some('-')).kind() == crate::RegKind::Charwise
                && !st.view.registers.get(Some('-')).is_empty() =>
        {
            return;
        }
        Command::InsertRegister(_) | Command::InsertEval(_) => {
            return settle_splice(st, open, entry_rev);
        }
        _ => return,
    };
    if !plain(c) || st.doc.revision() == entry_rev {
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
        Some(r) if st.view.typeahead && r.rev == entry_rev && r.takes(at, tw) => {
            if let Some(dot) = st.view.changes.last_mut() {
                *dot = r.start;
            }
            r.take(at)
        }
        // The run takes the next char only if it is already pending when this one goes in.
        _ if !st.view.typeahead => return,
        _ => TypeaheadRun::open(st, at, tw, entry_rev),
    };
    st.view.typeahead_run = Some(TypeaheadRun {
        rev: st.doc.revision(),
        ..run
    });
}

/// A register's text spliced at the caret (`i_CTRL-R`, `i_CTRL-R =`): nvim stuffs it, so its plain chars go
/// in by runs and `'.` ends on the last run's first char, or on the last special char when no plain char
/// follows that (#2168). In a redo the text continues the `open` run, which an empty register leaves
/// open; a typed `<C-r>` is itself special and ends it. The last run stays open while typeahead follows.
fn settle_splice(st: &mut EditorState, open: Option<TypeaheadRun>, entry_rev: Revision) {
    let open = open.filter(|r| st.view.redo && st.view.typeahead && r.rev == entry_rev);
    if st.doc.revision() == entry_rev {
        st.view.typeahead_run = open;
        return;
    }
    // The splice's `'.` is its first byte, and the caret is left just past its last.
    let (Some(&start), end) = (st.view.changes.last(), st.view.cursor) else {
        return;
    };
    let b = st.doc.bytes();
    let Some(text) = b.get(start..end).filter(|t| !t.is_empty()) else {
        return;
    };
    let tw = st.view.text_width_for(false);
    let rev = st.doc.revision();
    let mut run = open.filter(|r| r.next == start);
    let mut dot = start;
    for (i, &byte) in text.iter().enumerate() {
        let at = start + i;
        if plain(char::from(byte)) {
            run = Some(match run {
                Some(r) if r.takes(at, tw) => r.take(at),
                _ => TypeaheadRun::open(st, at, tw, rev),
            });
        } else {
            run = None;
            // A special char goes in by itself, its `'.` on it; a multibyte char's on its first byte.
            if byte & 0xC0 != 0x80 {
                dot = at;
            }
        }
        if let Some(r) = run {
            dot = r.start;
        }
    }
    if let Some(d) = st.view.changes.last_mut() {
        *d = dot;
    }
    if st.view.typeahead {
        st.view.typeahead_run = run.map(|r| TypeaheadRun { rev, ..r });
    }
}
