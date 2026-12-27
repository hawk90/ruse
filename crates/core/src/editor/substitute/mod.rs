//! `:s`: the substitute/global (`:s` / `:g`) data types, the two pure text helpers behind them
//! (`line_spans`, `expand_replacement`), and the `EditorState::{substitute, substitute_preview,
//! substitute_count, apply_substitutions}` methods (#1352). A child module, so the methods read the
//! private `View`/`Document` state as they did in `mod.rs`; `:g` is in `line_cmds/global.rs`.
//! The public types stay `pub` and remain reachable at the crate root via `crate::lib`'s re-export.

use crate::pattern::{Match, Regex};
use crate::text::pos::BytePos;
use crate::{motion, Edit, EditList, EditorState, RegexError};

mod confirm;
use confirm::DotAt;

/// The pure decision for one command.
#[must_use]
/// The line range a `:s` acts on. `Lines` is 1-based inclusive (as the user types `:N,Ms`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SubRange {
    /// No range prefix: only the cursor's line.
    CurrentLine,
    /// `:%s` — every line.
    WholeFile,
    /// `:N,Ms` — 1-based inclusive line numbers.
    Lines(usize, usize),
}

/// A destination line address for `:m`/`:t` — where to place the moved/copied block. Resolved against the
/// buffer to a 0-based INSERT INDEX in `0..=line_count` (`Line(0)` = top; `Last` = end; `Current` = after
/// the cursor's line). Vim's `:m N` means "after line N", so `Line(n)` inserts before 0-based line `n`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineAddr {
    /// `:m N` / `:m 0` — after 1-based line N (0 = the very top). Stored as the insert index N.
    Line(usize),
    /// `:m $` — after the last line (the buffer end).
    Last,
    /// `:m .` — after the current (cursor) line.
    Current,
    /// `:m +N` / `:m .-N` — after the line `N` lines below (negative: above) the cursor's line.
    CurrentOffset(isize),
    /// `:m $-N` — after the line `N` lines above the last one.
    LastOffset(isize),
}

impl LineAddr {
    /// The 0-based insert index in `0..=nlines` for a buffer of `nlines` lines with the cursor on 0-based
    /// line `cursor_line`. A relative address that lands outside the buffer is `None` (Vim E16); an
    /// absolute `Line` past the end clamps to the end.
    #[must_use]
    pub fn insert_index(self, cursor_line: usize, nlines: usize) -> Option<usize> {
        let offset =
            |base: usize, d: isize| base.checked_add_signed(d).filter(|&ins| ins <= nlines);
        match self {
            LineAddr::Line(n) => Some(n.min(nlines)),
            LineAddr::Last => Some(nlines),
            LineAddr::Current => Some((cursor_line + 1).min(nlines)),
            LineAddr::CurrentOffset(d) => offset(cursor_line + 1, d),
            LineAddr::LastOffset(d) => offset(nlines, d),
        }
    }
}

/// The `:s///` flags this MVP honors (F-009 #2). `c` (confirm) is an interactive frontend loop, not a
/// field here; `'gdefault'` is applied by the caller (it inverts `g`) before constructing this.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SubFlags {
    /// `g`: replace ALL matches on each line. Default (no `g`) = the first match per line only.
    pub global: bool,
    /// Case override from a flag: `i` → `Some(true)` (ignore case), `I` → `Some(false)`
    /// (case-sensitive); `None` = use the search config.
    pub ignore_case: Option<bool>,
}

/// One pending substitution from [`crate::EditorState::substitute_preview`]: the byte span `[start, end)` to
/// replace and the (expanded) replacement bytes, plus the 0-based line it sits on. Absolute offsets into
/// the CURRENT buffer — valid only until the buffer is edited, so an interactive confirm loop collects
/// the ACCEPTED subset and applies it all at once ([`crate::EditorState::apply_substitutions`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Substitution {
    /// Byte offset of the reported match start (the `\zs`-adjusted start).
    pub start: BytePos,
    /// Byte offset of the reported match end.
    pub end: BytePos,
    /// The replacement bytes to write over `[start, end)`.
    pub replacement: Vec<u8>,
    /// 0-based line index the match sits on (for the "M lines" echo + cursor placement).
    pub line: usize,
}

/// What a `:s` did, for the status echo ("N substitutions on M lines").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SubOutcome {
    /// Total matches replaced.
    pub replacements: usize,
    /// Distinct lines that had at least one replacement. A multi-line match counts once, on the line it
    /// starts on. `lines > 0` with no replacements is a `:s/\n//` join on the last line: nothing to join,
    /// and not an error (Vim).
    pub lines: usize,
}

/// The command a `:g/pat/cmd` runs on each marked line (F-009 #4). MVP supports the two most common
/// forms; `:normal`, `:m`/`:t`, `:p`, etc. are post-MVP.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum GlobalCmd {
    /// `:g/pat/d` — delete the matched line.
    Delete,
    /// `:g/pat/s/pat2/rep/flags` — substitute on the matched line.
    Substitute {
        /// The substitute pattern (the `:s` pattern, independent of the `:g` selector).
        pattern: String,
        /// The substitute replacement.
        replacement: String,
        /// The substitute flags (`g`/`i`/`I`; `c` confirm is not offered inside `:g`).
        flags: SubFlags,
    },
}

/// Resolve a [`SubRange`] to an inclusive 0-based line index pair `(first, last)` over `lines`, using
/// `cursor_line` for the no-range `CurrentLine` default (as Vim's `:d`/`:m`/`:t`/`:y` do). Both ends are
/// clamped to the last line; the caller guards the empty-buffer case.
pub(crate) fn resolve_line_range(
    range: SubRange,
    lines: &[(usize, usize)],
    cursor_line: usize,
) -> (usize, usize) {
    resolve_lines(range, lines.len(), cursor_line)
}

/// [`resolve_line_range`] over a buffer of `nlines` lines ([`line_count`]), for the line commands that
/// need only the ends of the range and not every line's span (#1257).
pub(crate) fn resolve_lines(range: SubRange, nlines: usize, cursor_line: usize) -> (usize, usize) {
    let last = nlines.saturating_sub(1);
    match range {
        SubRange::CurrentLine => (cursor_line.min(last), cursor_line.min(last)),
        SubRange::WholeFile => (0, last),
        // A reversed range is taken in order (#733), as the Ex parser already swaps `:3,1d`; an API
        // caller passing one must not underflow.
        SubRange::Lines(a, b) => {
            let (a, b) = (a.min(b), a.max(b));
            (a.saturating_sub(1).min(last), b.saturating_sub(1).min(last))
        }
    }
}

/// The byte span `(start, end)` of every line (`end` excludes the `\n`). Always at least one line. The
/// empty slot after a final newline is not a line in Vim's model (#677), so a terminated buffer has no span
/// for it: `:%d` counts two lines in `a\nb\n`, `:%j` stops at the last real line, and a zero-width pattern
/// never substitutes there. An empty buffer is one empty line.
pub(crate) fn line_spans<B: AsRef<[u8]> + ?Sized>(hay: &B) -> Vec<(usize, usize)> {
    let hay = hay.as_ref();
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in hay.iter().enumerate() {
        if b == b'\n' {
            out.push((start, i));
            start = i + 1;
        }
    }
    if start < hay.len() || out.is_empty() {
        out.push((start, hay.len())); // an unterminated final line, or the empty buffer's one line
    }
    out
}

/// The number of lines [`line_spans`] finds in `doc` (at least one), from its line index (#1257).
pub(crate) fn line_count(doc: &crate::Document) -> usize {
    doc.line_starts().len() - usize::from(doc.bytes().last() == Some(&b'\n'))
}

/// The span [`line_spans`] gives the 0-based line `i` of `doc` (`i` below [`line_count`]), from its
/// line index.
pub(crate) fn line_span(doc: &crate::Document, i: usize) -> (usize, usize) {
    let (starts, len) = (doc.line_starts(), doc.len());
    let s = starts.get(i).copied().unwrap_or(len);
    (s, starts.get(i + 1).map_or(len, |&next| next - 1))
}

/// Find the substitutions `:s` makes on the lines `first..=last` (0-based, inclusive) of `hay`, appending
/// them to `out` in document order. `lines` is [`line_spans`] of `hay`. `consumed` carries, across calls,
/// the end of the last match that ran past its own line: a line that match joined away is skipped, as Vim
/// deletes it (`:g/a/s/a\nb/X/` marks lines first, then substitutes on the ones still there).
///
/// A pattern that cannot match a line break is matched one line at a time. A [`Regex::multiline`] pattern
/// is matched against the whole buffer from each line, the way nvim's `do_sub` does (v0.12.6): a match
/// belongs to the line its whole match starts on; after a match that ends on a later line the search goes
/// on in that line (even without `g`, Vim's `do_again`) while it is in the range, and stops once it is
/// past the range. The last line's line break matches `\n` whether or not the buffer ends in one, and
/// the replacement goes in BEFORE it, so the buffer keeps its final newline (`:%s/\n/,/` on `a\nb\n`
/// gives `a,b,\n`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn find_substitutions(
    re: &Regex,
    buf: &crate::pattern::Hay<'_>,
    lines: &[(usize, usize)],
    (first, last): (usize, usize),
    global: bool,
    replacement: &str,
    consumed: &mut Option<usize>,
    out: &mut Vec<Substitution>,
) {
    // The search runs on the haystack (`lines` are its lines, `consumed` its offset); each substitution is
    // pushed in buffer offsets, a byte that is not UTF-8 written back as itself (#1243).
    let hay = buf.as_str();
    let mut push = |start: usize, end: usize, replacement: Vec<u8>, line: usize| {
        let replacement = match std::str::from_utf8(&replacement) {
            Ok(text) => crate::pattern::unspell(text).into_owned(),
            Err(_) => replacement,
        };
        out.push(Substitution {
            start: BytePos(buf.to_buf(start)),
            end: BytePos(buf.to_buf(end)),
            replacement,
            line,
        });
    };
    if !re.multiline() {
        for (li, &(ls, le)) in lines.iter().enumerate().take(last + 1).skip(first) {
            // CTRL-C stops the scan; the matches found so far are still substituted, as in nvim.
            if crate::interrupt::breakcheck() {
                return;
            }
            let line = &hay[ls..le];
            let matches: Vec<Match> = if global {
                re.find_all(line)
            } else {
                re.find_at(line, BytePos(0)).into_iter().collect()
            };
            for m in matches {
                push(
                    ls + m.start.0,
                    ls + m.end.0,
                    expand_replacement(replacement, &line[m.start.0..m.end.0]),
                    li,
                );
            }
        }
        return;
    }
    // Search a haystack that always ends in a line break, so the last line's `\n` can match. Positions are
    // the buffer's own; an edit never reaches past the buffer (see the clamp below).
    let owned;
    let hay: &str = if hay.ends_with('\n') {
        hay
    } else {
        owned = format!("{hay}\n");
        &owned
    };
    let n = hay.len();
    // The line holding byte `pos`; `lines.len()` for the end of the haystack (past the last line).
    let line_of = |pos: usize| {
        if pos >= n {
            lines.len()
        } else {
            lines.partition_point(|&(s, _)| s <= pos) - 1
        }
    };
    let mut global = global;
    let mut li = first;
    while li <= last {
        if crate::interrupt::breakcheck() {
            return;
        }
        let (ls, le) = lines[li];
        if consumed.is_some_and(|e| ls <= e) {
            li += 1; // joined into the line above by an earlier match
            continue;
        }
        let Some((BytePos(ws), mut m)) = re.find_whole_at(hay, BytePos(ls)) else {
            return; // no match anywhere below
        };
        if ws > le {
            li = line_of(ws); // the leftmost match starts on a later line: no line before it matches
            continue;
        }
        let group = li;
        let mut cur = li;
        let mut col = ls;
        let mut prev_end: Option<usize> = None;
        loop {
            if m.start.0 >= n {
                return; // `\n\zs` at the end of the last line: past the buffer
            }
            if m.start.0 > lines[cur].1 {
                cur = line_of(m.start.0); // a `\zs` after a line break reports a later line
            }
            let mut do_again = false;
            let mut stop = false;
            if prev_end == Some(col) && m.start.0 == m.end.0 && m.end.0 == col {
                // An empty match right where the previous one ended does not count (Vim).
                if col >= lines[cur].1 {
                    stop = true;
                } else {
                    // One character: a whole cluster, as `utfc_ptr2len` steps (#2519).
                    col = crate::pattern::cluster_step(hay, col);
                }
            } else {
                col = m.end.0;
                prev_end = Some(col);
                // A match through the last line break replaces up to it; the break stays.
                stop = m.end.0 >= n;
                push(
                    m.start.0,
                    m.end.0.min(n - 1).max(m.start.0),
                    expand_replacement(replacement, &hay[m.start.0..m.end.0]),
                    group,
                );
                let end_line = line_of(m.end.0);
                if end_line > cur {
                    cur = end_line;
                    *consumed = Some(m.end.0);
                    if cur <= last {
                        do_again = true;
                    } else {
                        global = false;
                    }
                }
            }
            if stop || cur > last || !(global || do_again) {
                break;
            }
            match re.find_whole_at(hay, BytePos(col)) {
                Some((BytePos(ws), next)) if ws <= lines[cur].1 => m = next,
                _ => break,
            }
        }
        li = cur + 1;
    }
}

/// The active case transform for the replacement expander: uppercase or lowercase.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Upper,
    Lower,
}

/// The case-modifier state machine driving [`expand_replacement`]. Vim's `\u`/`\l` set a ONE-CHARACTER
/// pending case that takes priority over any region for the next emitted char, then reverts; `\U`/`\L`
/// open a region that persists until `\e`/`\E`. Setting a region does NOT clear a pending one-char
/// modifier (verified vs nvim: `\l\U&` on "abcd" → "aBCD"), and any emitted char — text OR a control
/// escape like `\r` — consumes the pending modifier (`\u\rx` leaves `x` lowercase).
#[derive(Default)]
struct CaseState {
    /// A one-shot `\u`/`\l` awaiting the next emitted character; wins over `region` for that char.
    pending: Option<Case>,
    /// A `\U`/`\L` region in effect until `\e`/`\E`.
    region: Option<Case>,
}

impl CaseState {
    /// Emit `s` into `out`, applying the pending one-char case to the FIRST char and the region case to
    /// the rest. The pending modifier is consumed by the first char (if any); an empty `s` leaves it.
    fn emit(&mut self, s: &str, out: &mut Vec<u8>) {
        let mut buf = [0u8; 4];
        for ch in s.chars() {
            match self.pending.take().or(self.region) {
                // nvim's `do_upper` / `do_lower`: `mb_toupper` / `mb_tolower`, one character to one
                // (`\U` on `ß` gives `ẞ`, not `SS`).
                Some(Case::Upper) => out.extend_from_slice(
                    crate::chars::casemap::vim_toupper(ch)
                        .encode_utf8(&mut buf)
                        .as_bytes(),
                ),
                Some(Case::Lower) => out.extend_from_slice(
                    crate::chars::casemap::vim_tolower(ch)
                        .encode_utf8(&mut buf)
                        .as_bytes(),
                ),
                None => out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes()),
            }
        }
    }
}

/// Expand a `:s` replacement: `&` / `\0` → the whole matched text; `\t` `\\` `\&` escapes; and the case
/// modifiers `\u` `\l` (next char) / `\U` `\L` (region) / `\e` `\E` (end region), applied to the emitted text
/// (including `&`/`\0` insertions) as a small state machine — see [`CaseState`].
///
/// Line breaks follow Vim (`:help sub-replace-special`, nvim v0.12.6): `\r` and a literal carriage return
/// (typed with `CTRL-V <CR>`) split the line, `\<CR>` inserts a literal carriage return, and `\n` inserts
/// a NUL byte. A carriage return or line break inside the MATCHED text is copied as it is.
///
/// Capture backreferences `\1`-`\9` are DEFERRED: `\(…\)` compiles to a real regex group, but the
/// `pattern::Match` type surfaces only the reported `start`/`end` span, not per-group spans, and the
/// substitute path passes only the whole matched slice here — so group text is not reachable at
/// expansion time without threading group spans through `Match`/`find_all`/`find_at`. An unsupported
/// `\<d>` keeps the digit literal rather than erroring.
pub(crate) fn expand_replacement(replacement: &str, matched: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut st = CaseState::default();
    let mut chars = replacement.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => st.emit(matched, &mut out),
            '\\' => match chars.next() {
                Some('0') => st.emit(matched, &mut out),
                Some('n') => st.emit("\0", &mut out),
                Some('t') => st.emit("\t", &mut out),
                Some('r') => st.emit("\n", &mut out),
                Some('\r') => st.emit("\r", &mut out),
                Some('&') => st.emit("&", &mut out),
                Some('\\') => st.emit("\\", &mut out),
                Some('u') => st.pending = Some(Case::Upper),
                Some('l') => st.pending = Some(Case::Lower),
                Some('U') => st.region = Some(Case::Upper),
                Some('L') => st.region = Some(Case::Lower),
                Some('e' | 'E') => st.region = None,
                Some(other) => {
                    let mut buf = [0u8; 4];
                    st.emit(other.encode_utf8(&mut buf), &mut out);
                }
                None => st.emit("\\", &mut out),
            },
            '\r' => st.emit("\n", &mut out),
            _ => {
                let mut buf = [0u8; 4];
                st.emit(c.encode_utf8(&mut buf), &mut out);
            }
        }
    }
    out
}

impl EditorState {
    /// Execute `:[range]s/pattern/replacement/flags` (F-009 #2). Every substitution across the range is
    /// applied as ONE undo group (a single [`Transaction`]). Matches are found with the Vim-regex engine
    /// (magic + `\zs`/`\ze`); the REPORTED span is what gets replaced, so `:s/foo\zsbar/X/` rewrites only
    /// `bar`. The replacement supports `&`/`\0` (the whole reported match) and `\n`/`\t`/`\\`/`\&`
    /// escapes; capture backreferences `\1`-`\9` are a documented follow-up (they need the lowering to
    /// expose a group-index map). The cursor lands on the start of the last changed line (Vim).
    ///
    /// # Errors
    /// [`RegexError`] if the pattern is unrepresentable or malformed.
    pub fn substitute(
        &mut self,
        range: SubRange,
        pattern: &str,
        replacement: &str,
        flags: SubFlags,
    ) -> Result<SubOutcome, RegexError> {
        // On the emptied buffer `:s` works on its one line (nvim: `:s/^/#/` gives `#`, RFC-0024 §5).
        if self.makes_the_emptied_line() {
            return self
                .on_the_emptied_line(|st| st.substitute(range, pattern, replacement, flags));
        }
        if pattern == r"\n" && replacement.is_empty() && flags.ignore_case.is_none() {
            return Ok(self.substitute_join(range));
        }
        let subs = self.substitute_preview(range, pattern, replacement, flags)?;
        Ok(self.apply_substitutions_in(&subs, range))
    }

    /// [`EditorState::apply_substitutions`] for the `:s` over `range` that found `subs` (the whole set,
    /// or the subset a `c` confirm accepted): the range, resolved against the buffer `subs` were found
    /// in, bounds the `'[`/`']` marks, as nvim's `do_sub` sets them from `line1`/`line2` (#1618).
    pub(crate) fn apply_substitutions_in(
        &mut self,
        subs: &[Substitution],
        range: SubRange,
    ) -> SubOutcome {
        let bytes = self.doc.bytes();
        let cursor_line = crate::text::pos::raw::line_of(bytes, self.view.cursor);
        let lines = resolve_line_range(range, &line_spans(bytes), cursor_line);
        self.apply_substitutions_over(subs, Some(lines))
    }

    /// `:[range]s/\n//` (with no flag but `g`), which Vim runs as a join (`sub_joining_lines`, nvim
    /// v0.12.6): the range's lines plus the next one, if there is one, are joined with nothing in between,
    /// and the cursor lands where the last joined line begins. Joining a single line (the last one) is not
    /// an error; it reports no replacements on one line.
    fn substitute_join(&mut self, range: SubRange) -> SubOutcome {
        let bytes = self.doc.bytes();
        let lines = line_spans(bytes);
        let cursor_line = crate::text::pos::raw::line_of(bytes, self.view.cursor);
        let (first, last) = resolve_line_range(range, &lines, cursor_line);
        let joined = last - first + 1 + usize::from(last + 1 < lines.len());
        if joined <= 1 {
            // Vim still moves to the range's first line, keeping the column.
            let col = self.view.cursor - lines[cursor_line.min(lines.len() - 1)].0;
            let (ls, le) = lines[first];
            self.view.cursor = (ls + col).min(le);
            self.settle_offsets();
            return SubOutcome {
                replacements: 0,
                lines: 1,
            };
        }
        let seams = joined - 1;
        let edits: Vec<Edit> = (first..first + seams)
            .map(|li| Edit::delete(BytePos(lines[li].1), 1))
            .collect();
        let cursor = lines[first + seams].0 - seams;
        let first_len = lines[first].1 - lines[first].0;
        let list = EditList::new(edits).expect("line breaks are disjoint and ordered");
        let group = self.doc.history().current_group();
        self.apply_ex_edit(list, self.origin, None)
            .expect("join substitute applies cleanly");
        self.view.last_was_edit = true;
        self.set_join_marks(first, first_len, Some(group));
        self.view.cursor = cursor.min(self.doc.bytes().len());
        self.settle_offsets();
        SubOutcome {
            replacements: seams,
            lines: 1,
        }
    }

    /// Compute — but do NOT apply — the substitutions `:[range]s/pat/rep/flags` would make (F-009 #2).
    /// Returns each pending [`Substitution`] (absolute byte span + replacement) in document order, so an
    /// interactive `c`-confirm loop can present them one by one and apply only the accepted subset with
    /// [`EditorState::apply_substitutions`]. Offsets are valid only until the buffer is edited — which is
    /// why confirm collects the accepted set and applies it in one pass at the end.
    ///
    /// # Errors
    /// [`RegexError`] if the pattern is unrepresentable/malformed.
    pub fn substitute_preview(
        &self,
        range: SubRange,
        pattern: &str,
        replacement: &str,
        flags: SubFlags,
    ) -> Result<Vec<Substitution>, RegexError> {
        // Case: an explicit `i`/`I` flag overrides the config (and disables smartcase for this command).
        let base = self.view.search_options();
        let opts = crate::pattern::Options {
            magic: base.magic,
            ignore_case: flags.ignore_case.unwrap_or(base.ignore_case),
            smart_case: flags.ignore_case.is_none() && base.smart_case,
        };
        let re = crate::pattern::Regex::compile(pattern, opts)?;

        let bytes = self.doc.bytes();
        // A byte that is not UTF-8 is one char to the pattern (#1243).
        let hay = crate::pattern::Hay::new(bytes);
        // (start, end-excluding-newline) per line, without the slot after a final newline, so a zero-width
        // pattern (`^`, `$`, `x*`) never substitutes there (`:%s/^/#/` on "abc\ndef\n" appends no line).
        let lines = line_spans(hay.as_str());
        let cursor_line = crate::text::pos::raw::line_of(bytes, self.view.cursor);
        // 1-based inclusive from the user, clamped into range and put in order.
        let (first, last) = resolve_line_range(range, &lines, cursor_line);

        let mut out: Vec<Substitution> = Vec::new();
        find_substitutions(
            &re,
            &hay,
            &lines,
            (first, last),
            flags.global,
            replacement,
            &mut None,
            &mut out,
        );
        Ok(out)
    }

    /// Count — WITHOUT editing — the matches `:[range]s/pat//n` (the `n` "report only" flag) would act on
    /// (F-009 #2). Returns the same [`SubOutcome`] shape as [`EditorState::substitute`] (total matches +
    /// distinct lines), but the buffer is UNCHANGED, no [`Transaction`] is created, no undo entry is added,
    /// and the cursor does not move — this borrows `&self`, so mutation is impossible by construction. The
    /// `g` flag counts every match on each line; without it, one match per line. Verified vs nvim v0.12.4:
    /// the frontend echoes `N matches on M lines`.
    ///
    /// # Errors
    /// [`RegexError`] if the pattern is unrepresentable/malformed.
    pub fn substitute_count(
        &self,
        range: SubRange,
        pattern: &str,
        flags: SubFlags,
    ) -> Result<SubOutcome, RegexError> {
        // Reuse the exact match-finding of `substitute_preview` (with an empty replacement, never applied),
        // so the count is guaranteed consistent with what a real `:s` would replace.
        let subs = self.substitute_preview(range, pattern, "", flags)?;
        let lines = subs
            .iter()
            .map(|s| s.line)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        Ok(SubOutcome {
            replacements: subs.len(),
            lines,
        })
    }

    /// The `'[`/`']` marks a `:[range]s///n` that counted a match leaves (#2156): `'[` at the start of
    /// the range's first line and `']` at the start of its last, as nvim's `do_sub` sets them from
    /// `line1`/`line2` for a count too (v0.12.x: `:1,4s/a//n` with no match on line 4 still puts `']`
    /// there). Nothing else moves: no `'.`, no cursor, no change-list entry.
    pub(crate) fn set_count_marks(&mut self, range: SubRange) {
        let cursor_line = crate::text::pos::raw::line_of(self.doc.bytes(), self.view.cursor);
        let (first, last) = resolve_lines(range, line_count(&self.doc), cursor_line);
        self.view.change_start = Some(super::Mark::at(line_span(&self.doc, first).0));
        self.view.change_end = Some(super::Mark::at(line_span(&self.doc, last).0));
    }

    /// Apply a set of pending [`Substitution`]s as ONE undo group (a single [`Transaction`]) and move the
    /// cursor to the start of the last changed line (Vim). The subs must be disjoint and in document
    /// order (as [`EditorState::substitute_preview`] returns them, or an accepted subset of it).
    pub fn apply_substitutions(&mut self, subs: &[Substitution]) -> SubOutcome {
        self.apply_substitutions_over(subs, None)
    }

    /// [`EditorState::apply_substitutions`] for a `:s` over the 0-based lines `range`, which bound the
    /// `'[`/`']` marks it leaves (`None`: the lines of the substitutions).
    pub(super) fn apply_substitutions_over(
        &mut self,
        subs: &[Substitution],
        range: Option<(usize, usize)>,
    ) -> SubOutcome {
        self.apply_substitutions_marked(subs, range, None)
    }

    /// [`EditorState::apply_substitutions_over`] with `'.` at `dot` (`None`: the first line substituted
    /// in the range).
    fn apply_substitutions_marked(
        &mut self,
        subs: &[Substitution],
        range: Option<(usize, usize)>,
        dot: Option<DotAt>,
    ) -> SubOutcome {
        if subs.is_empty() {
            return SubOutcome {
                replacements: 0,
                lines: 0,
            };
        }
        let mut lines_seen = std::collections::BTreeSet::new();
        let edits: Vec<Edit> = subs
            .iter()
            .map(|s| {
                lines_seen.insert(s.line);
                Edit::replace(s.start, s.end.0 - s.start.0, s.replacement.clone())
            })
            .collect();
        let replacements = edits.len();
        // Where the last replacement ends once every edit is in: its start moves by the length change of
        // the edits before it.
        let last_end = subs.last().map(|last| {
            let before: isize = subs[..subs.len() - 1]
                .iter()
                .map(|s| s.replacement.len() as isize - (s.end.0 - s.start.0) as isize)
                .sum();
            (last.start.0 as isize + before) as usize + last.replacement.len()
        });
        // Disjoint + ordered by construction; `new` re-validates (a bad accepted set is a caller bug).
        let list = EditList::new(edits).expect("substitutions are disjoint and ordered");
        let old_lines = line_spans(self.doc.bytes());
        let group = self.doc.history().current_group();
        self.apply_ex_edit(list, self.origin, None)
            .expect("substitute transaction applies cleanly");
        self.view.last_was_edit = true;
        self.set_substitute_marks(subs, &old_lines, (range, dot), group);
        if let Some(end) = last_end {
            // Vim: the line the last replacement ends on (a `\r` in it moves the cursor down with the new
            // line), at its first non-blank (`beginline(BL_WHITE | BL_FIX)`).
            let nb = self.doc.bytes();
            let end = end.min(nb.len());
            let line_start = crate::text::pos::raw::line_start(nb, end);
            self.view.cursor = motion::first_non_blank(nb, line_start);
        }
        self.settle_offsets();
        self.view.curswant = self.wanted_col(); // Vim's `beginline` resets the wanted column (#1104)
        SubOutcome {
            replacements,
            lines: lines_seen.len(),
        }
    }
}

impl EditorState {
    /// The change marks a `:s` that substituted `subs` leaves (nvim's `do_sub`, #1303), the lines of the
    /// buffer before it being `old_lines`: `'[` at the start of the range's first line and `']` at the
    /// start of its last, where they are now (a `\r` adds lines, a matched newline joins them), and `'.`
    /// at the start of the first line substituted in the range. `range` is `None` for the lines of `subs`;
    /// `dot`, when given, names the substitution `'.` is on instead (a `:s///c`, #1628).
    fn set_substitute_marks(
        &mut self,
        subs: &[Substitution],
        old_lines: &[(usize, usize)],
        (range, dot_at): (Option<(usize, usize)>, Option<DotAt>),
        group_before: u64,
    ) {
        let (Some(head), Some(tail)) = (subs.first(), subs.last()) else {
            return;
        };
        let (first, last) = range.unwrap_or((head.line, tail.line));
        // An offset of the old buffer where it is now: moved by the length changes of the substitutions
        // before it (and of those that begin at it, when `at_end`), or at the end of the replacement of
        // one it is inside.
        let map = |off: usize, at_end: bool| {
            let mut delta = 0isize;
            for s in subs {
                if s.start.0 > off || (s.start.0 == off && !at_end) {
                    break;
                }
                let new_start = (s.start.0 as isize + delta) as usize;
                if s.end.0 > off {
                    return new_start + s.replacement.len();
                }
                delta += s.replacement.len() as isize - (s.end.0 - s.start.0) as isize;
            }
            (off as isize + delta) as usize
        };
        let dot_sub = subs.iter().find(|s| s.line >= first).unwrap_or(head);
        let b = self.doc.bytes();
        let line_at = |off: usize| crate::motion::line_start(b, off.min(b.len()));
        let start = line_at(map(old_lines[first.min(old_lines.len() - 1)].0, false));
        let end = line_at(map(old_lines[last.min(old_lines.len() - 1)].1, true));
        let dot = match dot_at {
            // A confirmed `y`/`l` puts it on the line the replacement ends on, an `a` where it starts.
            Some(DotAt { sub, at_end }) => {
                let s = &subs[sub.min(subs.len() - 1)];
                let len = if at_end { s.replacement.len() } else { 0 };
                line_at(map(s.start.0, false) + len)
            }
            None => line_at(map(dot_sub.start.0, false)),
        };
        self.set_ex_marks((start, end), dot, Some(group_before));
    }
}
