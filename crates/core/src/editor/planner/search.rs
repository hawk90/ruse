//! Search: `n`/`N`, `/`/`?`, `gn`, `*`/`#`, `gd`, `[i` and `[I`, and their helpers (#1350).
//!
//! Split out of [`super::plan_cmd`] (#1349); the arms are as they were there.

use super::{apply_op, beep, captured, delete_quirk, edit_yank, nop, one, plan_op_over_span};
use crate::editor::{
    exclusive_linewise, first_match, landing_key, last_match, match_spans, next_landing,
    prev_landing, search_bwd, search_fwd, search_spans, step_char, walk_count, OpSpan, RegWrite,
};
use crate::motion::{self, prev_boundary};
use crate::{
    BytePos, Command, Edit, EditorState, GroupHint, MarkOp, Mode, Plan, SearchOffset, SearchOp,
    SelectKind,
};

pub(super) fn plan(st: &EditorState, b: &[u8], cur: usize, hint: GroupHint, cmd: &Command) -> Plan {
    match cmd {
        Command::SearchNext(pat) => {
            let m = search_fwd(
                b,
                pat,
                cur + 1,
                st.view.search_options(),
                st.view.wrapscan(),
            )
            .unwrap_or(cur);
            nop(m, st.view.mode)
        }
        Command::SearchPrev(pat) => {
            let m = search_bwd(b, pat, cur, st.view.search_options(), st.view.wrapscan())
                .unwrap_or(cur);
            nop(m, st.view.mode)
        }
        // `/pat` / `?pat` as a motion: step to the `count`-th match in the search direction (each step
        // resumes from just past/before the last), then either move there (`Move`) or fold the exclusive
        // span into an edit (`d/pat`, `c?pat`, `y?pat`). No match on the operative side aborts (a clean
        // no-op, never a reversed/empty edit). See `plan_search` for the direction geometry.
        Command::Search {
            op,
            count,
            pattern,
            backward,
            offset,
        } => plan_search(st, b, cur, op, *count, pattern, *backward, *offset, hint),
        Command::SearchObject {
            op,
            count,
            pattern,
            backward,
        } => plan_search_object(st, b, cur, op, *count, pattern, *backward, hint),
        // `*`/`#`/`g*`/`g#`: a charwise search for the keyword under the cursor, run from the keyword's
        // start, operator-aware like `/pat` (`d*`, #1071). No keyword on the line → no-op (E348).
        Command::SearchWordUnder {
            forward,
            whole_word,
            op,
            count,
        } => match word_search(b, cur, *whole_word) {
            Some((origin, pattern)) => plan_search_char(
                st,
                b,
                cur,
                origin,
                op,
                *count,
                &pattern,
                !*forward,
                SearchOffset::None,
                hint,
            ),
            None => nop(cur, st.view.mode),
        },
        // `gd`/`gD` are resolved by the frontend (it reads the keyword under the cursor from the buffer and
        // rewrites this to a concrete `GotoFirstMatch`), so the pure core never acts on it directly.
        Command::GotoDeclaration { .. } => nop(cur, st.view.mode),
        // Visual `*`/`#` are resolved by the frontend into the `Search` they run (it records the pattern
        // and leaves Visual first), so the pure core never acts on them directly.
        Command::SearchSelection { .. } => nop(cur, st.view.mode),
        // `[i`/`]i`/`[I`/`]I` are resolved by the frontend (it reads the keyword under the cursor and scans
        // the buffer lines, echoing or listing the matches); a pure display command — never mutates.
        Command::ShowKeywordLines { .. } => nop(cur, st.view.mode),
        // The resolved `gd`/`gD` jump: land on the FIRST whole-word match scanning from the TOP of the file
        // (offset 0 — matching nvim v0.12.4's `gd`/`gD`), else keep the cursor. `is_jump` records the leave.
        Command::GotoFirstMatch(pat) => {
            let m = search_fwd(b, pat, 0, st.view.search_options(), true).unwrap_or(cur);
            nop(m, st.view.mode)
        }
        _ => unreachable!("planner::search plans only its own commands"),
    }
}

/// `[op]/pat` (forward) or `[op]?pat` (backward) — search `count` times, then apply the pending operator
/// (move/delete/change/yank) over the charwise-EXCLUSIVE span between the cursor and the match: `[cur, m)`
/// forward, `[m, cur)` backward. An operator that finds no match on the correct side of the cursor is a
/// no-op (Vim rings the bell). Matches nvim v0.12.4 (`d?pat` geometry verified via the oracle harness).
#[allow(clippy::too_many_arguments)]
fn plan_search(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    op: &SearchOp,
    count: u32,
    pattern: &str,
    backward: bool,
    offset: SearchOffset,
    hint: GroupHint,
) -> Plan {
    // An empty pattern is a search with no previous pattern to repeat (`n` before any search, #1173): it
    // fails before it searches (E35), an operator with it.
    if pattern.is_empty() {
        return beep(cur, st.view.mode);
    }
    match offset {
        // A LINE offset (`/pat/+1`) reshapes the whole motion into a linewise one; the others (none /
        // `s` / `e`) stay charwise. Split so each keeps its own, simpler geometry.
        SearchOffset::Line(n) => {
            plan_search_line(st, b, cur, op, count, pattern, backward, n, hint)
        }
        _ => plan_search_char(st, b, cur, cur, op, count, pattern, backward, offset, hint),
    }
}

/// A charwise search motion with no offset or an `s`/`e`/`b` character offset (`:help search-offset`).
///
/// The landing is the offset-applied position of the count-th match found in the search direction. The
/// match is picked by comparing OFFSET-APPLIED positions against the cursor (`> cursor` forward,
/// `< cursor` backward, wrapping): this single rule reproduces every nvim case — fresh searches, `n`/`N`,
/// and retyping — because after any offset search the cursor already sits at the previous landing, so the
/// same comparison advances past it (even when the offset, e.g. `s-1`, lands the cursor *before* the
/// match). Under an operator the span is `[cursor, target)` EXCLUSIVE, except an `e` (End) offset makes it
/// INCLUSIVE through the offset char (Vim: only `e` turns the motion inclusive). The search runs from
/// `origin` — the cursor, except `*`/`#`, which start at the keyword's start — while the operator span
/// always starts at the cursor.
#[allow(clippy::too_many_arguments)]
fn plan_search_char(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    origin: usize,
    op: &SearchOp,
    count: u32,
    pattern: &str,
    backward: bool,
    offset: SearchOffset,
    hint: GroupHint,
) -> Plan {
    let Some(target) = search_char_landing(st, b, origin, count, pattern, backward, offset) else {
        // `*`/`#` put the cursor on the keyword's start before they search, so one that fails (no other
        // match before the edge under 'nowrapscan', #1558) leaves it there, an operator with it.
        return beep(origin, st.view.mode);
    };
    // A `$` match is past the line's last character; outside Visual mode the cursor is put back on that
    // character, also as an operator's end (nvim: `d/$` on "ab cd" from `b` deletes "b c", #737). Visual
    // mode keeps the real landing, so the selection takes in the line break.
    let target = if st.view.mode == Mode::Normal {
        landing_key(b, target)
    } else {
        target
    };
    if matches!(op, SearchOp::Move) {
        return nop(target, st.view.mode);
    }
    let span = match search_char_span(b, cur, target, offset) {
        (SearchSpan::Empty, _) => return nop(cur, st.view.mode),
        (SearchSpan::Lines { first, last }, adjusted) => {
            return plan_search_lines(st, b, cur, op, first, last, adjusted, target, hint);
        }
        (SearchSpan::Chars { lo, hi, inclusive }, adjusted) => {
            if let Some(span_op) = op.span_op() {
                return plan_op_over_span(
                    st, b, cur, span_op, lo, hi, false, inclusive, adjusted, target, hint,
                );
            }
            (lo, hi, inclusive, adjusted)
        }
    };
    // The delete promotion reads the inclusive end of an `e` offset (`d/^$/e` from `foo` deletes the empty
    // line with it, linewise, #2517).
    let (lo, hi, inclusive, adjusted) = span;
    let sp = OpSpan {
        s: lo,
        e: hi,
        linewise: false,
        adjusted,
        failed: false,
        inclusive,
    };
    match op {
        SearchOp::Delete => apply_op(
            st,
            b,
            cur,
            MarkOp::Delete,
            delete_quirk(b, sp, false),
            target,
            hint,
        ),
        SearchOp::Change => apply_op(st, b, cur, MarkOp::Change, sp, target, hint),
        SearchOp::Yank => apply_op(st, b, cur, MarkOp::Yank, sp, target, hint),
        SearchOp::Move
        | SearchOp::Case(_)
        | SearchOp::Shift { .. }
        | SearchOp::Reindent
        | SearchOp::Format { .. }
        | SearchOp::Comment => unreachable!("handled above"),
    }
}

/// `gn` / `gN` (the search-match text object, Vim `:help gn`). Selects/operates on the WHOLE match under the
/// cursor, or — when the cursor is not on a match — the next (`gn`) or previous (`gN`) one; `count` advances
/// that many matches (wrapping). The bare form ([`SearchOp::Move`]) enters charwise Visual with the match
/// selected; `Delete`/`Change`/`Yank` operate on the match span `[start, end)` directly.
#[allow(clippy::too_many_arguments)]
fn plan_search_object(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    op: &SearchOp,
    count: u32,
    pattern: &str,
    backward: bool,
    hint: GroupHint,
) -> Plan {
    // Bare `gn`/`gN` in Visual (any kind) EXTENDS the selection (#723): the anchor stays, only the cursor
    // moves. The operator forms never run in Visual (`d` there deletes the selection).
    let visual = match (op, st.view.mode) {
        (SearchOp::Move, Mode::Visual { .. }) => st.view.anchor,
        _ => None,
    };
    let found = (!pattern.is_empty())
        .then(|| search_object_match(st, b, cur, count, pattern, backward, visual))
        .flatten();
    let Some((s, e)) = found else {
        // No match, or no previous pattern (empty, #1184): nvim's `current_search` fails (`clearopbeep`),
        // so `dgn` is no change for `.` (#1179). In Visual the selection stays as it was.
        return beep(cur, st.view.mode);
    };
    match op {
        // Bare `gn`/`gN` (nvim `current_search`): enter (or switch to) charwise Visual over the match.
        SearchOp::Move => {
            let charwise = Mode::Visual {
                kind: SelectKind::Charwise,
            };
            let last = motion::prev_grapheme(b, e);
            match visual {
                // From Normal: `gn` anchors at the match start with the cursor on its last char; `gN` the
                // other way round. `commit` applies `set_anchor` after its enter-selection default.
                None if backward => Plan {
                    set_anchor: Some(last),
                    ..nop(s, charwise)
                },
                None => Plan {
                    set_anchor: Some(s),
                    ..nop(last, charwise)
                },
                // In Visual the anchor is kept (`commit` keeps it while a selection stays one). `gN` puts the
                // cursor on the match start. `gn` puts it on the match's last char when the anchor is before
                // the match end — or on the match start when the cursor sat before the anchor — and on the
                // match start when the whole match is before the anchor (nvim's cursor placement verbatim,
                // including the cursor landing on the match end when that is the anchor itself).
                Some(_) if backward => nop(s, charwise),
                Some(anchor) => {
                    let to = if anchor < e {
                        if cur < anchor {
                            s
                        } else {
                            last
                        }
                    } else if e < anchor {
                        s
                    } else {
                        e
                    };
                    nop(to, charwise)
                }
            }
        }
        SearchOp::Delete => {
            let reg = captured(b, s, e, false);
            edit_yank(
                one(Edit::delete(BytePos(s), e - s)),
                s,
                Mode::Normal,
                hint,
                reg,
            )
        }
        SearchOp::Change => {
            let reg = captured(b, s, e, false);
            edit_yank(
                one(Edit::delete(BytePos(s), e - s)),
                s,
                Mode::Insert,
                hint,
                reg,
            )
        }
        // `ygn` is inclusive: `']` on the match's last byte (#1613).
        SearchOp::Yank => {
            let reg = captured(b, s, e, false);
            super::op_marks::with_marks(
                Plan {
                    set_register: Some(RegWrite::Yank(reg, (s, e))),
                    ..nop(s, st.view.mode)
                },
                super::op_marks::inclusive_yank_marks(&st.doc, (s, e)),
            )
        }
        // `gUgn`, `>gn`, `gqgn`, ...: the shared span-operator planner over the match.
        SearchOp::Case(_)
        | SearchOp::Shift { .. }
        | SearchOp::Reindent
        | SearchOp::Format { .. }
        | SearchOp::Comment => {
            let span_op = op.span_op().expect("a span op");
            plan_op_over_span(st, b, cur, span_op, s, e, false, false, false, s, hint)
        }
    }
}

/// The operator span of a charwise search motion (`d/pat`, `dn`, `d*`), after Vim's exclusive-linewise rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SearchSpan {
    /// The landing is the cursor itself (`d*` on a word with no other match): an empty exclusive span.
    Empty,
    /// The charwise span `[lo, hi)`; `inclusive` for an `e` offset, whose end [`motion::inclusive_end`] gave
    /// (on an empty line's NUL, the span ends there).
    Chars {
        lo: usize,
        hi: usize,
        inclusive: bool,
    },
    /// Whole lines `first..=last` (the exclusive-linewise promotion).
    Lines { first: usize, last: usize },
}

impl SearchSpan {
    /// The 0-based inclusive LINE range the span covers; an empty span covers the cursor's line (`!*` on a
    /// lone word opens `:.!`, verified against nvim 0.12.6).
    fn lines(self, b: &[u8], cur: usize) -> (usize, usize) {
        match self {
            SearchSpan::Empty => {
                let l = crate::pos::raw::line_of(b, cur);
                (l, l)
            }
            SearchSpan::Chars { lo, hi, inclusive } => (
                crate::pos::raw::line_of(b, lo),
                crate::pos::raw::line_of(
                    b,
                    if inclusive {
                        motion::inclusive_last(b, lo, hi)
                    } else {
                        hi - 1
                    },
                ),
            ),
            SearchSpan::Lines { first, last } => (first, last),
        }
    }
}

/// The offset-applied landing of the `count`-th charwise search match from `origin` (see
/// [`plan_search_char`] for the rule), or `None` when the pattern has no match.
#[allow(clippy::too_many_arguments)]
fn search_char_landing(
    st: &EditorState,
    b: &[u8],
    origin: usize,
    count: u32,
    pattern: &str,
    backward: bool,
    offset: SearchOffset,
) -> Option<usize> {
    let wrap = st.view.wrapscan();
    // A landing at the end of a line is compared one character back, where the cursor is put (#737).
    let key = |lp: usize| landing_key(b, lp);
    if matches!(offset, SearchOffset::None | SearchOffset::Start(0)) {
        // The landing is the match: each step scans from the cursor's line and stops at the next landing
        // (#1670), the same one the list below would give.
        let re = crate::pattern::Regex::compile(pattern, st.view.search_options()).ok()?;
        let step = |pos: usize| -> Option<usize> {
            if backward {
                prev_landing(b, &re, key(pos), wrap)
            } else {
                next_landing(b, &re, key(pos) + 1, wrap)
            }
        };
        return walk_count(origin, count, step);
    }
    // An offset can carry a landing across lines, away from its match: list every landing. Every match a
    // search can land on, empty ones included (`/^$`, `/\<`, `/foo\zs`, #705).
    let spans = search_spans(b, pattern, st.view.search_options());
    if spans.is_empty() {
        return None;
    }
    // The offset-applied cursor landing for a match `[s, e)`.
    let landing = |(s, e): (usize, usize)| -> usize {
        match offset {
            SearchOffset::None | SearchOffset::Start(0) => s,
            SearchOffset::Start(k) => step_char(b, s, k),
            // `e` is relative to the match's LAST char (`e` = end-exclusive `e`, so back up one boundary). An
            // EMPTY match has no last char: nvim's `searchit` keeps the match start (`/^$/e` lands on the
            // empty line, not before it, #2517).
            SearchOffset::End(k) if s == e => step_char(b, s, k),
            SearchOffset::End(k) => step_char(b, motion::prev_grapheme(b, e), k),
            SearchOffset::Line(_) => unreachable!("line offsets take plan_search_line"),
        }
    };
    // The distinct landings in order. `key` never decreases along them, so the next landing after a
    // position is a binary search away.
    let mut lps: Vec<usize> = spans.iter().map(|&sp| landing(sp)).collect();
    lps.sort_unstable();
    lps.dedup();
    let (first, last) = (lps[0], lps[lps.len() - 1]);
    // One `n` (or `N`): the nearest landing strictly past the cursor's key, wrapping around the buffer
    // under 'wrapscan'; without it a step past the edge fails, and so does the whole count (#1558).
    let step = |pos: usize| -> Option<usize> {
        let k = key(pos);
        if backward {
            match lps.partition_point(|&lp| key(lp) < k) {
                0 => wrap.then_some(last),
                i => Some(lps[i - 1]),
            }
        } else {
            lps.get(lps.partition_point(|&lp| key(lp) <= k))
                .copied()
                .or(wrap.then_some(first))
        }
    };
    walk_count(origin, count, step)
}

/// The operator span between the cursor and a charwise search `target`, plus whether Vim's
/// exclusive-linewise rule ADJUSTED its end (`end_adjusted` in nvim's `do_pending_operator`, which moves the
/// `gq` cursor one line further, #1071). `[cursor, target)` when the landing is after the cursor, else
/// `[target, cursor)`; an `e` offset makes it inclusive through the offset char and exempts it from the rule.
fn search_char_span(
    b: &[u8],
    cur: usize,
    target: usize,
    offset: SearchOffset,
) -> (SearchSpan, bool) {
    // The span runs between the cursor and the landing whichever way the search went: a search that
    // WRAPPED past the buffer's end lands before the cursor (`Gd/foo` deletes back to `foo`, #710).
    let (lo, hi) = (cur.min(target), cur.max(target));
    // An `e` offset makes the span INCLUSIVE through the landing (`:help search-offset`), which ends ON an
    // empty line's NUL rather than past its line break ([`motion::inclusive_end`], #2517).
    if matches!(offset, SearchOffset::End(_)) {
        let hi = motion::inclusive_end(b, hi);
        return if hi <= lo {
            (SearchSpan::Empty, false)
        } else {
            (
                SearchSpan::Chars {
                    lo,
                    hi,
                    inclusive: true,
                },
                false,
            )
        };
    }
    if hi <= lo {
        return (SearchSpan::Empty, false);
    }
    // Vim's exclusive-linewise rule (`:help exclusive-linewise`): an exclusive span ending at column 0 of a
    // later line becomes linewise when it starts at/before its first non-blank, else it pulls back one byte
    // (`d/foo` and `dn` landing on a line start).
    let (lo2, hi2, linewise) = exclusive_linewise(b, lo, hi);
    let adjusted = linewise || hi2 != hi;
    if linewise {
        let (first, last) = (
            crate::pos::raw::line_of(b, lo2),
            crate::pos::raw::line_of(b, hi2 - 1),
        );
        return (SearchSpan::Lines { first, last }, adjusted);
    }
    if hi2 <= lo2 {
        return (SearchSpan::Empty, adjusted);
    }
    (
        SearchSpan::Chars {
            lo: lo2,
            hi: hi2,
            inclusive: false,
        },
        adjusted,
    )
}

/// The keyword search `*`/`#` (`whole_word`) or `g*`/`g#` runs from the cursor: the keyword's START (Vim moves
/// there before searching) and its pattern (`\<word\>` for the whole-word form). `None` when the line has
/// no keyword at or after the cursor.
///
/// A line with no keyword but other non-blank text searches that text instead (`...`), as nvim's
/// `find_ident_under_cursor` falls back to the non-blank string: its magic characters are escaped and it
/// gets no `\<`/`\>` (#1087). `None` only when the rest of the line is blank (E348).
pub(crate) fn word_search(b: &[u8], cur: usize, whole_word: bool) -> Option<(usize, String)> {
    let Some((s, e)) = motion::word_under_cursor(b, cur) else {
        let (s, e) = motion::cword_under_cursor(b, cur, false)?;
        // A byte that is not UTF-8 is spelled as the regex engine's escape char (#1243).
        let text = crate::pattern::spell(&b[s..e]);
        // nvim's `nv_ident` escapes `/.*~[^$\` (`?` too for `#`, which its `?` search then unescapes).
        let mut pattern = String::with_capacity(2 * text.len());
        for c in text.chars() {
            if "/.*~[^$\\".contains(c) {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        return Some((s, pattern));
    };
    let word = crate::pattern::spell(&b[s..e]);
    // Keyword chars (alnum/`_`/non-ASCII) are regex-safe; `\<…\>` = whole word.
    let pattern = if whole_word {
        format!("\\<{word}\\>")
    } else {
        word.to_string()
    };
    Some((s, pattern))
}

/// The pattern Visual `*`/`#` search for over the selected `text` (nvim's `_visual_search`): very nomagic
/// (`\V`), with each `\` doubled and each line break spelled `\n`, so the text matches literally — a `/`
/// needs no escape, since the pattern never passes through a `/` command line. A byte that is not UTF-8
/// is spelled as the regex engine's escape char ([`crate::pattern::spell`]). Empty for empty `text`
/// (nvim's E348).
pub(crate) fn selection_search_pattern(text: &[u8]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let text = crate::pattern::spell(text);
    let mut pattern = String::with_capacity(2 + 2 * text.len());
    pattern.push_str("\\V");
    for c in text.chars() {
        match c {
            '\\' => pattern.push_str("\\\\"),
            '\n' => pattern.push_str("\\n"),
            c => pattern.push(c),
        }
    }
    pattern
}

/// The target line of a line-offset search (`/pat/+N`): the `count`-th match's line moved by `n`, clamped
/// to the buffer. `None` when a step finds no match.
#[allow(clippy::too_many_arguments)]
fn search_line_target(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    count: u32,
    pattern: &str,
    backward: bool,
    n: i32,
) -> Option<usize> {
    // Each step scans from the line of the last landing and stops at the next match start (#1670); a
    // hostile count costs at most one pass over the distinct starts (#682).
    let re = crate::pattern::Regex::compile(pattern, st.view.search_options()).ok()?;
    let wrap = st.view.wrapscan();
    let step = |pos: usize| -> Option<usize> {
        if backward {
            prev_landing(b, &re, pos, wrap)
        } else {
            next_landing(b, &re, pos + 1, wrap)
        }
    };
    let pos = walk_count(cur, count, step)?;
    let last_line = crate::pos::raw::line_of(b, b.len());
    let match_line = crate::pos::raw::line_of(b, pos);
    Some((match_line as i64 + i64::from(n)).clamp(0, last_line as i64) as usize)
}

/// The 0-based inclusive LINE range a span command's operator would cover — a search (`/`, `?`, `n`, `N`,
/// `*`, `#`, `g*`, `g#`), a `gn` match or a mark — or `None` when it has no target (no match, unset mark).
/// The command's operator is ignored. This is how the `!` filter over those motions numbers its
/// `:{range}!` line (#800): the frontend gets the command from the engine and asks the planner, so the
/// filter and every other operator share one span geometry.
pub(crate) fn span_lines(st: &EditorState, cmd: &Command) -> Option<(usize, usize)> {
    let b = st.bytes();
    let cur = st.view.cursor;
    match cmd {
        // No previous pattern (#1173): no target.
        Command::Search { pattern, .. } if pattern.is_empty() => None,
        Command::SearchNext(pat) | Command::SearchPrev(pat) => {
            let (opts, wrap) = (st.view.search_options(), st.view.wrapscan());
            let m = if matches!(cmd, Command::SearchNext(_)) {
                search_fwd(b, pat, cur + 1, opts, wrap)
            } else {
                search_bwd(b, pat, cur, opts, wrap)
            }?;
            let (l, c) = (
                crate::pos::raw::line_of(b, m),
                crate::pos::raw::line_of(b, cur),
            );
            Some((l.min(c), l.max(c)))
        }
        Command::Search {
            count,
            pattern,
            backward,
            offset: SearchOffset::Line(n),
            ..
        } => {
            let target = search_line_target(st, b, cur, *count, pattern, *backward, *n)?;
            let cur_line = crate::pos::raw::line_of(b, cur);
            Some((cur_line.min(target), cur_line.max(target)))
        }
        Command::Search {
            count,
            pattern,
            backward,
            offset,
            ..
        } => {
            let target = search_char_landing(st, b, cur, *count, pattern, *backward, *offset)?;
            Some(search_char_span(b, cur, target, *offset).0.lines(b, cur))
        }
        Command::SearchWordUnder {
            forward,
            whole_word,
            count,
            ..
        } => {
            let (origin, pattern) = word_search(b, cur, *whole_word)?;
            let target = search_char_landing(
                st,
                b,
                origin,
                *count,
                &pattern,
                !forward,
                SearchOffset::None,
            )?;
            Some(
                search_char_span(b, cur, target, SearchOffset::None)
                    .0
                    .lines(b, cur),
            )
        }
        Command::SearchObject {
            count,
            pattern,
            backward,
            ..
        } => {
            let (s, e) = search_object_match(st, b, cur, *count, pattern, *backward, None)?;
            Some((
                crate::pos::raw::line_of(b, s),
                crate::pos::raw::line_of(b, prev_boundary(b, e)),
            ))
        }
        Command::OpToMark { name, linewise, .. } => {
            let mark = st.view.op_mark(*name)?.0.min(b.len());
            let (lo, hi) = (cur.min(mark), cur.max(mark));
            let lines = if *linewise {
                (
                    crate::pos::raw::line_of(b, lo),
                    crate::pos::raw::line_of(b, hi),
                )
            } else if lo >= hi {
                SearchSpan::Empty.lines(b, cur)
            } else {
                SearchSpan::Chars {
                    lo,
                    hi,
                    inclusive: false,
                }
                .lines(b, cur)
            };
            Some(lines)
        }
        _ => None,
    }
}

/// A search motion with a LINE offset (`/pat/+N`, `/pat/-N`, `/pat/N`). The match is found by the plain
/// rule (count-th match with start beyond the cursor in the search direction, wrapping) — the line offset
/// only reshapes the RESULT. As a bare motion (`Move`) the cursor lands on COLUMN 0 of the target line
/// (Vim "column 1" — NOT the first non-blank; verified against nvim v0.12.4). Under an operator the motion
/// is LINEWISE over the lines between the cursor's line and the target line.
#[allow(clippy::too_many_arguments)]
fn plan_search_line(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    op: &SearchOp,
    count: u32,
    pattern: &str,
    backward: bool,
    n: i32,
    hint: GroupHint,
) -> Plan {
    let Some(target_line) = search_line_target(st, b, cur, count, pattern, backward, n) else {
        return beep(cur, st.view.mode);
    };
    if matches!(op, SearchOp::Move) {
        // Column 0 of the target line (snapped/clamped in `commit`).
        return nop(
            crate::pos::raw::nth_line_start(b, target_line),
            st.view.mode,
        );
    }
    // Linewise over the cursor's line .. target line (inclusive), regardless of search direction.
    let cur_line = crate::pos::raw::line_of(b, cur);
    let (first, last) = (cur_line.min(target_line), cur_line.max(target_line));
    let landing = crate::pos::raw::nth_line_start(b, target_line);
    plan_search_lines(st, b, cur, op, first, last, false, landing, hint)
}

/// A search operator applied LINEWISE over lines `first..=last` — a line-offset search (`d/pat/+1`) and an
/// exclusive search span promoted by Vim's exclusive-linewise rule (`dn` landing at column 0, #799).
/// `end_adjusted` is that promotion (see [`search_char_span`]); `landing` is where the search moved the
/// cursor.
#[allow(clippy::too_many_arguments)]
fn plan_search_lines(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    op: &SearchOp,
    first: usize,
    last: usize,
    end_adjusted: bool,
    landing: usize,
    hint: GroupHint,
) -> Plan {
    let first_ls = crate::pos::raw::nth_line_start(b, first);
    let last_ls = crate::pos::raw::nth_line_start(b, last);
    if let Some(span_op) = op.span_op() {
        return plan_op_over_span(
            st,
            b,
            cur,
            span_op,
            first_ls,
            last_ls,
            true,
            false,
            end_adjusted,
            landing,
            hint,
        );
    }
    let op = match op {
        SearchOp::Delete => MarkOp::Delete,
        SearchOp::Change => MarkOp::Change,
        SearchOp::Yank => MarkOp::Yank,
        SearchOp::Move
        | SearchOp::Case(_)
        | SearchOp::Shift { .. }
        | SearchOp::Reindent
        | SearchOp::Format { .. }
        | SearchOp::Comment => unreachable!("handled above"),
    };
    plan_op_over_span(
        st,
        b,
        cur,
        op,
        first_ls,
        last_ls,
        true,
        false,
        end_adjusted,
        landing,
        hint,
    )
}

/// The match `[start, end)` `gn`/`gN` selects (see [`plan_search_object`]), or `None` with no match.
/// `visual` is the anchor when a bare `gn`/`gN` runs in Visual (#723), which shifts where the search starts.
fn search_object_match(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    count: u32,
    pattern: &str,
    backward: bool,
    visual: Option<usize>,
) -> Option<(usize, usize)> {
    let re = crate::pattern::Regex::compile(pattern, st.view.search_options()).ok()?;
    if re.multiline() {
        // A match that runs onto a later line ends its line's scan, so the next line's scan can find a
        // match again (`a\_.\{-}\zsc`): matches are not named by their start. Count in the list.
        return gn_in_list(st, b, cur, count, backward, visual, pattern);
    }
    // The matches `gn` can select are the non-empty ones: a text object over an empty span is meaningless
    // and would make selection/advance loop (nvim: `/\s` then `gnd` on "a\nb" selects nothing).
    let nonempty = |s: usize, e: usize| e > s;
    // The match to start from, after nvim's `current_search` (a backward-then-forward search pair, so a
    // match at the cursor is found). Outside Visual: forward, the first whose last char is at or past the
    // cursor (the one containing it, or the next); backward, the last that starts at or before it. In
    // Visual the search starts one char past the cursor (`incl`, forward) or before it (`decl`, backward),
    // so a selection that already ends on a match's last char extends to the NEXT match; and with the
    // cursor before the anchor, forward skips the backward half and takes the first match starting after
    // that next char. Either direction wraps around the document under 'wrapscan'; without it a search
    // that runs off the edge fails, silently as in nvim (#1558). Each scan starts at the cursor's line
    // and stops at its match (#1670).
    let wrap = st.view.wrapscan();
    let start = if backward {
        let from = if visual.is_some() {
            visual_decl(b, cur)
        } else {
            cur
        };
        last_match(b, &re, from, wrap, nonempty, |s, _| s <= from)
    } else {
        match visual {
            Some(anchor) if cur < anchor => {
                let from = visual_incl(b, cur);
                first_match(b, &re, from, wrap, nonempty, |s, _| s > from)
            }
            Some(_) => {
                let from = visual_incl(b, cur);
                first_match(b, &re, from, wrap, nonempty, |_, e| {
                    motion::prev_grapheme(b, e) >= from
                })
            }
            None => first_match(b, &re, cur, wrap, nonempty, |_, e| e > cur),
        }
    }?;
    // Advance `count-1` further matches in the direction of travel, wrapping around the document. The
    // non-empty matches start at distinct, increasing offsets, so a match is named by its start.
    let steps = count.max(1) - 1;
    if steps == 0 {
        return Some(start);
    }
    let mut ends = std::collections::HashMap::from([start]);
    let step = |p: usize| -> Option<usize> {
        let (s, e) = if backward {
            last_match(b, &re, p, wrap, nonempty, |s, _| s < p)
        } else {
            first_match(b, &re, p, wrap, nonempty, |s, _| s > p)
        }?;
        ends.insert(s, e);
        Some(s)
    };
    let s = walk_count(start.0, steps, step)?;
    Some((s, ends[&s]))
}

/// [`search_object_match`] over the list of every non-empty match of the buffer: the walk for a pattern
/// that can match a line break, whose matches can repeat (and the `gn` before #1670).
fn gn_in_list(
    st: &EditorState,
    b: &[u8],
    cur: usize,
    count: u32,
    backward: bool,
    visual: Option<usize>,
    pattern: &str,
) -> Option<(usize, usize)> {
    let spans = match_spans(b, pattern, st.view.search_options());
    if spans.is_empty() {
        return None;
    }
    let len = spans.len();
    let wrap = st.view.wrapscan();
    let start_idx: i64 = if backward {
        let from = if visual.is_some() {
            visual_decl(b, cur)
        } else {
            cur
        };
        match spans.iter().position(|&(s, _)| s > from) {
            Some(i) => i as i64 - 1,
            None => len as i64 - 1,
        }
    } else {
        let found = match visual {
            Some(anchor) if cur < anchor => {
                let from = visual_incl(b, cur);
                spans.iter().position(|&(s, _)| s > from)
            }
            Some(_) => {
                let from = visual_incl(b, cur);
                spans
                    .iter()
                    .position(|&(_, e)| motion::prev_grapheme(b, e) >= from)
            }
            None => spans.iter().position(|&(_, e)| e > cur),
        };
        found.map_or(len as i64, |i| i as i64)
    };
    // Advance `count-1` further matches in the direction of travel, wrapping around the document.
    let steps = i64::from(count.max(1)) - 1;
    let delta = if backward { -steps } else { steps };
    let idx = start_idx + delta;
    if !wrap && !(0..len as i64).contains(&idx) {
        return None;
    }
    Some(spans[idx.rem_euclid(len as i64) as usize])
}

/// Vim's `incl()` on a byte offset: one char forward, stepping past a line's end onto the next line's start
/// (where `gn` in Visual starts searching, #723). At the buffer's end it stays put.
fn visual_incl(b: &[u8], pos: usize) -> usize {
    if pos >= b.len() {
        return pos;
    }
    if b[pos] == b'\n' {
        return pos + 1;
    }
    let next = motion::next_grapheme(b, pos);
    if next + 1 < b.len() && b[next] == b'\n' {
        next + 1
    } else {
        next
    }
}

/// Vim's `decl()` on a byte offset: one char back, from a line's start onto the previous line's last char
/// (its end, when it is empty) — where `gN` in Visual starts searching (#723). At offset 0 it stays put.
fn visual_decl(b: &[u8], pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    if b[pos - 1] != b'\n' {
        return motion::prev_grapheme(b, pos);
    }
    let eol = pos - 1;
    if eol > 0 && b[eol - 1] != b'\n' {
        motion::prev_grapheme(b, eol)
    } else {
        eol
    }
}

#[cfg(test)]
mod landing_tests {
    //! #1670: the searches that stop at their first landing land where the whole-buffer scan they replaced
    //! did. Each `old_*` below is the code before #1670, over [`search_spans`] (every match of the buffer);
    //! the buffers are small, and the scan's chunks are a few lines under test, so they cross chunk edges.

    use super::{gn_in_list, search_char_landing, search_line_target, search_object_match};
    use crate::editor::{
        landing_key, search_bwd, search_fwd, search_spans, walk_count, EditorOption, EditorState,
    };
    use crate::{SearchOffset, SubRange};
    use proptest::prelude::*;

    fn old_fwd(b: &[u8], pat: &str, from: usize, wrap: bool) -> Option<usize> {
        let spans = search_spans(b, pat, crate::pattern::Options::default());
        spans
            .iter()
            .map(|&(s, _)| s)
            .find(|&s| landing_key(b, s) >= from)
            .or_else(|| spans.first().filter(|_| wrap).map(|&(s, _)| s))
    }

    fn old_bwd(b: &[u8], pat: &str, before: usize, wrap: bool) -> Option<usize> {
        let spans = search_spans(b, pat, crate::pattern::Options::default());
        spans
            .iter()
            .rev()
            .map(|&(s, _)| s)
            .find(|&s| landing_key(b, s) < before)
            .or_else(|| spans.last().filter(|_| wrap).map(|&(s, _)| s))
    }

    /// Whether `key` never decreases along `starts`, which the binary searches below assume. It can
    /// decrease where a match starts inside the last character of a line (a combining mark) and an empty
    /// one ends the line (`$`, `a*`): the end-of-line one is compared from that character's start. There
    /// the binary search's answer is arbitrary, and the walk is checked against the order of the matches
    /// instead: the first landing past the cursor, or the last one before it.
    fn monotone(starts: &[usize], key: impl Fn(usize) -> usize) -> bool {
        starts.windows(2).all(|w| key(w[0]) <= key(w[1]))
    }

    /// The step of a search walk in document order (`starts`): the first landing whose key is past `k`
    /// (`back`: the last one before it), wrapping to the first (last) under `wrap`.
    fn linear_step(
        starts: &[usize],
        k: usize,
        key: impl Fn(usize) -> usize,
        back: bool,
        wrap: bool,
    ) -> Option<usize> {
        if back {
            starts
                .iter()
                .rev()
                .copied()
                .find(|&s| key(s) < k)
                .or(wrap.then(|| *starts.last().unwrap()))
        } else {
            starts
                .iter()
                .copied()
                .find(|&s| key(s) > k)
                .or(wrap.then_some(starts[0]))
        }
    }

    /// `search_char_landing` without an offset, before #1670.
    fn old_char(
        b: &[u8],
        pat: &str,
        origin: usize,
        count: u32,
        back: bool,
        wrap: bool,
    ) -> Option<usize> {
        let spans = search_spans(b, pat, crate::pattern::Options::default());
        if spans.is_empty() {
            return None;
        }
        let key = |lp: usize| landing_key(b, lp);
        let mut lps: Vec<usize> = spans.iter().map(|&(s, _)| s).collect();
        lps.sort_unstable();
        lps.dedup();
        if !monotone(&lps, key) {
            let order: Vec<usize> = spans.iter().map(|&(s, _)| s).collect();
            return walk_count(origin, count, |pos| {
                linear_step(&order, key(pos), key, back, wrap)
            });
        }
        let (first, last) = (lps[0], lps[lps.len() - 1]);
        let step = |pos: usize| -> Option<usize> {
            let k = key(pos);
            if back {
                match lps.partition_point(|&lp| key(lp) < k) {
                    0 => wrap.then_some(last),
                    i => Some(lps[i - 1]),
                }
            } else {
                lps.get(lps.partition_point(|&lp| key(lp) <= k))
                    .copied()
                    .or(wrap.then_some(first))
            }
        };
        walk_count(origin, count, step)
    }

    /// The match start `search_line_target` walks to, before #1670.
    fn old_line(
        b: &[u8],
        pat: &str,
        cur: usize,
        count: u32,
        back: bool,
        wrap: bool,
    ) -> Option<usize> {
        let mut starts: Vec<usize> = search_spans(b, pat, crate::pattern::Options::default())
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        let order = starts.clone();
        starts.sort_unstable();
        starts.dedup();
        let (&first, &last) = (starts.first()?, starts.last()?);
        let key = |s: usize| landing_key(b, s);
        if !monotone(&starts, key) {
            return walk_count(cur, count, |pos| linear_step(&order, pos, key, back, wrap));
        }
        let step = |pos: usize| -> Option<usize> {
            if back {
                match starts.partition_point(|&s| key(s) < pos) {
                    0 => wrap.then_some(last),
                    i => Some(starts[i - 1]),
                }
            } else {
                starts
                    .get(starts.partition_point(|&s| key(s) <= pos))
                    .copied()
                    .or(wrap.then_some(first))
            }
        };
        walk_count(cur, count, step)
    }

    /// Text pieces: words, blanks, empty lines, CRLF, multibyte and combining chars, bytes that are not
    /// UTF-8.
    const PIECES: &[&[u8]] = &[
        b"a",
        b"ab",
        b"b",
        b"abc",
        b"c",
        b" ",
        b"\t",
        b"\n",
        b"\n",
        b"\n\n",
        b"\r\n",
        "é".as_bytes(),
        "e\u{301}".as_bytes(),
        "\u{301}".as_bytes(),
        "가나".as_bytes(),
        "漢".as_bytes(),
        b"\xff",
        b"\xea\xb0",
    ];

    /// Patterns: literals, empty matches (`^`, `$`, `\<`, `x*`), `\zs`/`\ze`, classes, multibyte, and
    /// patterns that can match a line break.
    const PATTERNS: &[&str] = &[
        "a",
        "ab",
        "b",
        "c",
        "^",
        "$",
        "^$",
        "\\<",
        "\\>",
        "a*",
        "x*",
        "\\<a",
        "b\\>",
        "\\<ab\\>",
        "a\\zsb",
        "a\\zeb",
        "a\\|$",
        ".",
        "\\s",
        "[^a]",
        "é",
        "\\u0301",
        "가",
        "[가-힣]\\+",
        "\\n",
        "a\\n",
        "b\\nc",
        "\\_s\\+",
        "\\_.",
        "\\n\\zsa",
        "a\\_.\\{-}\\zsc",
        "\\_^",
        "\\_$",
        "\\%xff",
    ];

    fn buffer() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(0..PIECES.len(), 0..80)
            .prop_map(|ix| ix.iter().flat_map(|&k| PIECES[k].iter().copied()).collect())
    }

    /// The editor over `b` with 'wrapscan' set to `wrap`.
    fn editor(b: &[u8], wrap: bool) -> EditorState {
        let mut st = EditorState::new(b.to_vec());
        st.set_option(EditorOption::WrapScan(wrap));
        st
    }

    proptest! {
        #![proptest_config(crate::test_cases(300))]

        /// `n` / `N` / `gd` ([`search_fwd`] / [`search_bwd`]) land where the whole-buffer scan did, from every
        /// position, wrapping or not.
        #[test]
        fn next_and_prev_landing_agree_with_the_whole_buffer_scan(
            b in buffer(),
            p in 0..PATTERNS.len(),
            wrap in any::<bool>(),
        ) {
            let pat = PATTERNS[p];
            let opts = crate::pattern::Options::default();
            for pos in 0..=b.len() + 1 {
                prop_assert_eq!(search_fwd(&b, pat, pos, opts, wrap), old_fwd(&b, pat, pos, wrap), "fwd {}", pos);
                prop_assert_eq!(search_bwd(&b, pat, pos, opts, wrap), old_bwd(&b, pat, pos, wrap), "bwd {}", pos);
            }
        }

        /// `[count]/pat`, `[count]?pat`, `*`, `#` (no offset), a line offset's walk, and `gn` / `gN` (in
        /// Visual too) with a count agree with the whole-buffer scan.
        #[test]
        fn counted_searches_and_gn_agree_with_the_whole_buffer_scan(
            b in buffer(),
            p in 0..PATTERNS.len(),
            wrap in any::<bool>(),
            back in any::<bool>(),
            count in prop_oneof![1u32..4, Just(999_999u32)],
            cur in any::<prop::sample::Index>(),
            anchor in any::<prop::sample::Index>(),
            visual in 0..3u8,
        ) {
            let pat = PATTERNS[p];
            let st = editor(&b, wrap);
            let cur = cur.index(b.len() + 1).min(b.len().saturating_sub(1));
            prop_assert_eq!(
                search_char_landing(&st, &b, cur, count, pat, back, SearchOffset::None),
                old_char(&b, pat, cur, count, back, wrap)
            );
            prop_assert_eq!(
                search_char_landing(&st, &b, cur, count, pat, back, SearchOffset::Start(0)),
                old_char(&b, pat, cur, count, back, wrap)
            );
            let line = old_line(&b, pat, cur, count, back, wrap)
                .map(|pos| crate::pos::raw::line_of(&b, pos));
            prop_assert_eq!(search_line_target(&st, &b, cur, count, pat, back, 0), line);
            let visual = match visual {
                0 => None,
                _ => Some(anchor.index(b.len() + 1)),
            };
            // `gn_in_list` is the `gn` before #1670, kept for a pattern that can match a line break.
            prop_assert_eq!(
                search_object_match(&st, &b, cur, count, pat, back, visual),
                gn_in_list(&st, &b, cur, count, back, visual, pat)
            );
        }

        /// The frontend's E486 test ("matches nowhere") can ask the search instead of marking every line
        /// like `:g`: for a pattern that cannot match a line break the two agree.
        #[test]
        fn a_landing_exists_exactly_when_g_marks_a_line(
            b in buffer(),
            p in 0..PATTERNS.len(),
            cur in any::<prop::sample::Index>(),
            back in any::<bool>(),
        ) {
            let pat = PATTERNS[p];
            prop_assume!(!pat.contains("\\n") && !pat.contains("\\_"));
            let st = editor(&b, true);
            let marked = !st.global_marks(SubRange::WholeFile, pat, false).expect("compiles").is_empty();
            let cur = cur.index(b.len() + 1);
            let opts = crate::pattern::Options::default();
            let found = if back {
                search_bwd(&b, pat, cur, opts, true)
            } else {
                search_fwd(&b, pat, cur, opts, true)
            };
            prop_assert_eq!(found.is_some(), marked);
        }
    }
}
