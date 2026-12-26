//! The Ex address grammar (`:help :range`, #608): resolve the leading range of a `:` line against the
//! focused buffer into plain line numbers, so the per-command parsers in `input::ex` only ever see `N`,
//! `N,M` or `%`. This is the one place an address is read; every range-taking command goes through it.

use crate::input::blank::{is_blank, Blanks};
use ruse_core::{BytePos, SubRange, Workspace};

/// An ex line whose leading range [`resolve_ex_range`] turned into plain line numbers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExRange {
    /// The line to parse: its range, if any, is now `N` or `N,M` (1-based), or still `%`.
    Line(String),
    /// A range and no command (`:5`, `:$`, `:.+2`, `:/pat/`): go to that line, clamped to the buffer.
    Goto(usize),
    /// The range runs backwards (`:3,2d`): Vim asks `Backwards range given, OK to swap (y/n)?` and, on `y`,
    /// runs this line, which has the two addresses swapped.
    Backwards(String),
}

/// What [`resolve_ex_range`] found: the resolved line or why it was refused; the pattern a `/pat/` or
/// `?pat?` address searched for with its direction, which becomes the last search pattern (`n` repeats
/// it, as in Vim); and the line a `;` moved the cursor to, which Vim keeps even when the command fails.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) range: Result<ExRange, ExRangeError>,
    pub(crate) search: Option<(String, bool)>,
    pub(crate) cursor: Option<usize>,
}

/// The patterns a `\/`, `\?` (the last search) or `\&` (the last substitute) address searches for.
#[derive(Clone, Copy, Default)]
pub(crate) struct AddrPatterns<'a> {
    pub(crate) search: Option<&'a str>,
    pub(crate) substitute: Option<&'a str>,
}

/// Why [`resolve_ex_range`] refused a line. `Display` is nvim's message.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(crate) enum ExRangeError {
    /// An address above the last line or below 0 (`E16`).
    InvalidRange,
    /// A mark address (`'a`, `'<`, `''`, …) whose mark is not set (`E20`).
    MarkNotSet,
    /// `\/`, `\?` or an empty `//` before any search (`E35`).
    NoPreviousPattern,
    /// `\&` before any `:s` (`E33`).
    NoPreviousSubstitute,
    /// A pattern address that matches no line (`E486`).
    PatternNotFound(String),
    /// Under 'nowrapscan', a pattern address with no match before the end of the buffer (`E385`) or, for
    /// `?pat?`, its start (`E384`, #1558).
    HitEdge { pattern: String, backward: bool },
    /// A pattern address that does not compile (the regex error's own message).
    BadPattern(String),
    /// A zero count after the command (`:d 0`, `E939`).
    PositiveCount,
    /// Text after a command's register and count (`:d x y`, `E488`).
    Trailing(String),
}

impl std::fmt::Display for ExRangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExRangeError::InvalidRange => f.write_str("E16: Invalid range"),
            ExRangeError::MarkNotSet => f.write_str("E20: Mark not set"),
            ExRangeError::NoPreviousPattern => f.write_str("E35: No previous regular expression"),
            ExRangeError::NoPreviousSubstitute => {
                f.write_str("E33: No previous substitute regular expression")
            }
            ExRangeError::PatternNotFound(p) => write!(f, "E486: Pattern not found: {p}"),
            ExRangeError::HitEdge { pattern, backward } => {
                f.write_str(&search_hit_edge(pattern, *backward))
            }
            ExRangeError::BadPattern(m) => f.write_str(m),
            ExRangeError::PositiveCount => f.write_str("E939: Positive count required"),
            ExRangeError::Trailing(t) => write!(f, "E488: Trailing characters: {t}"),
        }
    }
}

/// Resolve the leading range of an ex line (`:help :range`) against the focused buffer, so the numeric
/// range parsers see `N` or `N,M`. An address is one of
/// - a line number, `.` (the cursor's line), `$` (the last line);
/// - `%` (`1,$`) or `*` (`'<,'>`), which stand for two addresses;
/// - a mark: `'a`–`'z`, `'<`/`'>` (the last Visual selection), `'[`/`']` (the last change or yank), `'.`
///   (the last change), `''` (the line before the latest jump), `'A`–`'Z` and `'0`–`'9`; an unset one is
///   `E20`;
/// - `/pat/` (the next line that matches, wrapping around the end) or `?pat?` (the previous one), where
///   another `/pat/` or `?pat?` may follow to search on from there (`:/a//b/`), and an empty pattern is the
///   last search; `\/` and `\?` search for the last search pattern, `\&` for the last substitute pattern;
///
/// followed by any `+N`/`-N` offsets; a bare offset counts from the cursor's line. Addresses are separated
/// by `,`, or by `;`, which makes the one before it the current line for the next (`:2;+1`, `:3;/pat/`). A
/// missing address after a separator is the cursor's line. Of more than two addresses the last two count.
///
/// As in Vim, an address above the last line or below 0 is `E16: Invalid range` for every range-taking
/// command (#1079), while a range with no command just goes to the line, clamped. A range that runs
/// backwards comes back as [`ExRange::Backwards`] for the caller to confirm. `:d`, `:y`, `:j`, `:>` and
/// `:<` also take a count after the command (`:d 3`, `:2y a 2`), which becomes the range of that many lines
/// from the range's last line (`:help :d`); the line comes back in the canonical `N,Md x` form. A line
/// without a range comes back unchanged.
pub(crate) fn resolve_ex_range(
    line: &str,
    ws: &mut Workspace,
    pats: AddrPatterns<'_>,
    folds: Option<&[crate::ui::window::folds::Fold]>,
) -> Resolved {
    let mut side = Side {
        search: None,
        cursor: None,
    };
    let range = resolve(line, ws, pats, folds, &mut side);
    Resolved {
        range,
        search: side.search,
        cursor: side.cursor,
    }
}

/// What resolving a range does besides the range itself (see [`Resolved`]).
struct Side {
    search: Option<(String, bool)>,
    cursor: Option<usize>,
}

/// The address parser of one Ex line: where it is in the line, and what the addresses so far set.
struct Addrs<'a> {
    rest: &'a str,
    i: usize,
    nlines: i64,
    cur_line: i64,
    /// The last Visual selection's lines, for `'<`, `'>` and `*`.
    visual: Option<(i64, i64)>,
    /// The last search pattern as of this point of the range: a `/pat/` address replaces it for the
    /// addresses after it (`:/a/;//d`).
    last_search: Option<String>,
    /// The range was `%`.
    whole: bool,
    addrs: Vec<i64>,
    ws: &'a mut Workspace,
    pats: AddrPatterns<'a>,
    folds: Option<&'a [crate::ui::window::folds::Fold]>,
    side: &'a mut Side,
}

fn resolve(
    line: &str,
    ws: &mut Workspace,
    pats: AddrPatterns<'_>,
    folds: Option<&[crate::ui::window::folds::Fold]>,
    side: &mut Side,
) -> Result<ExRange, ExRangeError> {
    let rest = line.trim_start_matches(|c: char| is_blank(c) || c == ':');
    let (nlines, cur_line, visual) = line_context(ws);
    let mut p = Addrs {
        rest,
        i: 0,
        nlines,
        cur_line,
        visual,
        last_search: pats.search.map(str::to_string),
        whole: false,
        addrs: Vec::new(),
        ws,
        pats,
        folds,
        side,
    };
    if !p.parse()? {
        // Not a mark after `'`, or not a pattern after `\`: leave the line to the parser.
        return Ok(ExRange::Line(rest.to_string()));
    }
    let tail = rest[p.i..].skip_blanks();
    // `:m`/`:t` take an address after the command too: it resolves here, with the same parser.
    let Some(dest) = p.destination(tail)? else {
        return range_text(rest, tail, &p.addrs, p.cur_line, nlines, p.whole, folds);
    };
    let line = format!("{}{dest}", &rest[..rest.len() - tail.len()]);
    let tail = &line[line.len() - dest.len()..];
    range_text(&line, tail, &p.addrs, p.cur_line, nlines, p.whole, folds)
}

/// The focused buffer's line count, the cursor's line and the last Visual selection's lines, from the
/// buffer's line index (#1257): a `:g` resolves a range once per line it runs on.
fn line_context(ws: &Workspace) -> (i64, i64, Option<(i64, i64)>) {
    let pane = ws.focused();
    let doc = pane.doc;
    let nlines =
        (doc.line_starts().len() - usize::from(doc.bytes().ends_with(b"\n"))).max(1) as i64;
    let cur = (doc.line_of(pane.view.cursor()) as i64 + 1).min(nlines);
    let visual = pane
        .view
        .last_visual_bounds()
        .map(|(BytePos(s), BytePos(e), _)| {
            (
                doc.line_of(BytePos(s)) as i64 + 1,
                doc.line_of(BytePos(e)) as i64 + 1,
            )
        });
    (nlines, cur, visual)
}

impl<'a> Addrs<'a> {
    /// The byte `off` past the current position.
    fn at(&self, off: usize) -> Option<&u8> {
        self.rest.as_bytes().get(self.i + off)
    }

    /// Step over the blanks at the current position: a space or a tab (`blank`, nvim's `skipwhite`).
    fn skip_blanks(&mut self) {
        while self.at(0).is_some_and(|&b| is_blank(char::from(b))) {
            self.i += 1;
        }
    }

    /// A run of digits at the current position, if any (saturating at `i64::MAX`).
    fn digits(&mut self) -> Option<i64> {
        let start = self.i;
        while self.at(0).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        (start < self.i).then(|| self.rest[start..self.i].parse().unwrap_or(i64::MAX))
    }

    /// Read the addresses and their separators into `addrs`. `false` when the line is no range after all
    /// (a `'` that is no mark, a `\` that is no pattern).
    fn parse(&mut self) -> Result<bool, ExRangeError> {
        loop {
            self.skip_blanks();
            let start = self.i;
            let Some(base) = self.base()? else {
                return Ok(false);
            };
            let (v, have) = self.offsets(base.unwrap_or(self.cur_line), base.is_some());
            let i = self.i;
            // No range at all, unless a separator follows: a missing first address is the cursor's line too
            // (`:,d`, `:;+1d`).
            if !have
                && self.addrs.is_empty()
                && i == start
                && !matches!(self.at(0), Some(b',' | b';'))
            {
                break;
            }
            self.addrs.push(v);
            self.skip_blanks();
            match self.at(0) {
                Some(b',') => self.i += 1,
                Some(b';') => {
                    // Vim moves the cursor here (and leaves it there even if the command then fails).
                    self.i += 1;
                    self.cur_line = v.clamp(1, self.nlines);
                    self.side.cursor = Some(self.cur_line as usize);
                }
                _ => break,
            }
            // A separator with nothing after it (`:5,d`) closes the range on the cursor's line.
            if !matches!(
                self.at(0),
                Some(
                    b'0'..=b'9'
                        | b'.'
                        | b'$'
                        | b'%'
                        | b'*'
                        | b'\''
                        | b'/'
                        | b'?'
                        | b'\\'
                        | b'+'
                        | b'-'
                        | b' '
                        | b'\t'
                )
            ) {
                self.addrs.push(self.cur_line);
                break;
            }
        }
        Ok(true)
    }

    /// One address's base: a line number, `.`, `$`, `%`, `*`, a mark or a pattern search. `None` when the
    /// line is no range after all; `Some(None)` when there is no base (the cursor's line, offsets aside).
    fn base(&mut self) -> Result<Option<Option<i64>>, ExRangeError> {
        Ok(Some(match self.at(0) {
            Some(b'0'..=b'9') => self.digits(),
            Some(b'.') => {
                self.i += 1;
                Some(self.cur_line)
            }
            Some(b'$') => {
                self.i += 1;
                Some(self.nlines)
            }
            // `%` is `1,$` and `*` is `'<,'>`: the first address goes in here, the second is the base.
            Some(b'%') => {
                self.i += 1;
                self.whole = true;
                self.addrs.push(1);
                Some(self.nlines)
            }
            Some(b'*') => {
                let (first, last) = self.visual.ok_or(ExRangeError::MarkNotSet)?;
                self.i += 1;
                self.addrs.push(first);
                Some(last)
            }
            Some(b'\'') => match self
                .at(1)
                .copied()
                .and_then(|c| mark_line(self.ws, c, self.visual))
            {
                Some(line) => {
                    self.i += 2;
                    Some(line.ok_or(ExRangeError::MarkNotSet)?)
                }
                None => return Ok(None), // not a mark: leave the line to the parser
            },
            Some(b'/' | b'?') => {
                let mut from = self.cur_line;
                while let Some(&delim @ (b'/' | b'?')) = self.at(0) {
                    let forward = delim == b'/';
                    let (raw, end) = scan_pattern(self.rest, self.i + 1, delim as char);
                    self.i = end;
                    // In `?pat?` a `\?` is the delimiter, not the `?` quantifier.
                    let pat = if forward {
                        raw.to_string()
                    } else {
                        raw.replace("\\?", "?")
                    };
                    let pat = if pat.is_empty() {
                        self.last_search
                            .clone()
                            .ok_or(ExRangeError::NoPreviousPattern)?
                    } else {
                        self.side.search = Some((pat.clone(), forward));
                        self.last_search = Some(pat.clone());
                        pat
                    };
                    from = search_line(self.ws, &pat, from, forward)?;
                }
                Some(from)
            }
            Some(b'\\') => {
                let (pat, forward) = match self.at(1) {
                    Some(b'/') => (self.last_search.clone(), true),
                    Some(b'?') => (self.last_search.clone(), false),
                    Some(b'&') => (
                        Some(
                            self.pats
                                .substitute
                                .ok_or(ExRangeError::NoPreviousSubstitute)?
                                .to_string(),
                        ),
                        true,
                    ),
                    _ => return Ok(None),
                };
                let pat = pat.ok_or(ExRangeError::NoPreviousPattern)?;
                self.i += 2;
                Some(search_line(self.ws, &pat, self.cur_line, forward)?)
            }
            _ => None,
        }))
    }

    /// `tail` (the command after the range) with its `:m`/`:co`/`:t` destination resolved to a line number,
    /// or `None` when it is no such command or has no destination that starts an address (the command's
    /// parser reports it). The destination is an address like those of the range, from the cursor's line:
    /// `:m'a`, `:m 'a+1`, `:m /pat/`, `:m ?pat?` (nvim's `ex_copymove` → `get_address`). An unset mark is
    /// E20, a line before 0 or past the end E16, and text after the address E488 naming that text.
    fn destination(&mut self, tail: &'a str) -> Result<Option<String>, ExRangeError> {
        let word_len = tail
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let word = &tail[..word_len];
        if word != "t" && !matches!(crate::input::full_command_name(word), Some("move" | "copy")) {
            return Ok(None);
        }
        let arg = tail[word_len..].skip_blanks();
        if arg.is_empty() {
            return Ok(None);
        }
        let (rest, i) = (self.rest, self.i);
        let addrs = std::mem::take(&mut self.addrs);
        self.rest = arg;
        self.i = 0;
        let found = self.one_address();
        let after = arg[self.i..].skip_blanks();
        self.rest = rest;
        self.i = i;
        self.addrs = addrs;
        let Some(v) = found? else {
            return Ok(None);
        };
        if !after.is_empty() {
            return Err(ExRangeError::Trailing(after.to_string()));
        }
        if v < 0 || v > self.nlines {
            return Err(ExRangeError::InvalidRange);
        }
        Ok(Some(format!("{word} {v}")))
    }

    /// One address at the current position: its line, or `None` when there is none.
    fn one_address(&mut self) -> Result<Option<i64>, ExRangeError> {
        let Some(base) = self.base()? else {
            return Ok(None);
        };
        let (v, have) = self.offsets(base.unwrap_or(self.cur_line), base.is_some());
        Ok(have.then_some(v))
    }

    /// The `+N`/`-N` offsets after a base `v` (`have` = a base was given); the address and whether there
    /// is one. As in nvim's `get_address`, blanks may come before each offset, and a number after the base
    /// is a `+N` offset (`:.5`, `:2 1`, `:2<Tab>+<Tab>1`).
    fn offsets(&mut self, mut v: i64, mut have: bool) -> (i64, bool) {
        loop {
            let before = self.i;
            self.skip_blanks();
            let sign = match self.at(0) {
                Some(&sign @ (b'+' | b'-')) => {
                    self.i += 1;
                    sign
                }
                Some(b'0'..=b'9') => b'+',
                _ => {
                    self.i = before;
                    break;
                }
            };
            // An offset in an address after the first counts from the end of the closed fold the line
            // is in (nvim's `get_address`): `:2;+1d` on a fold of lines 2-4 reaches line 5.
            if !self.addrs.is_empty() {
                if let Some(fv) = self.folds {
                    if let Some(r) = usize::try_from(v - 1)
                        .ok()
                        .and_then(|l| crate::ui::window::folds::closed_range(fv, l))
                    {
                        v = r.1 as i64 + 1;
                    }
                }
            }
            let n = self.digits().unwrap_or(1);
            v = if sign == b'+' {
                v.saturating_add(n)
            } else {
                v.saturating_sub(n)
            };
            have = true;
        }
        (v, have)
    }
}

/// The range text the command gets for the resolved addresses: closed folds taken whole, `%` kept, one
/// address for `:put`/`:r`, a count folded in, and `:N` as a jump.
fn range_text(
    rest: &str,
    tail: &str,
    addrs: &[i64],
    cur_line: i64,
    nlines: i64,
    whole: bool,
    folds: Option<&[crate::ui::window::folds::Fold]>,
) -> Result<ExRange, ExRangeError> {
    let mut addrs = addrs.to_vec();
    // A closed fold the range starts or ends in is taken whole (nvim's `do_one_cmd`), for a range of two
    // addresses or a command that acts on whole folds, which also widens its default line (#1141).
    let fold_cmd = whole_fold_command(tail);
    let closed = |l: i64| -> Option<(i64, i64)> {
        let fv = folds?;
        let r = crate::ui::window::folds::closed_range(fv, usize::try_from(l - 1).ok()?)?;
        Some((r.0 as i64 + 1, r.1 as i64 + 1))
    };
    if addrs.is_empty() && fold_cmd.is_some_and(|c| c.current_line) && closed(cur_line).is_some() {
        addrs.push(cur_line);
    }
    let Some(&last) = addrs.last() else {
        // No range, but a counted command still needs the cursor's line (`:d 3`). A count with no address
        // is one address to nvim (`addr_count` 1), so a count of one line stays one (`:j 1` joins the next
        // line where `:2j1` joins nothing, #2518).
        return Ok(match counted(tail, cur_line, nlines)? {
            None => ExRange::Line(rest.to_string()),
            Some((Some((a, b)), t)) if a == b => ExRange::Line(format!("{a}{t}")),
            Some((Some((a, b)), t)) => ExRange::Line(format!("{a},{b}{t}")),
            Some((None, t)) => ExRange::Line(t),
        });
    };
    if tail.is_empty() {
        // Going to a line clamps past the end (`:99`), but not below the start (`:-5` on line 3 is E16).
        if last < 0 {
            return Err(ExRangeError::InvalidRange);
        }
        return Ok(ExRange::Goto(last.clamp(1, nlines) as usize));
    }
    let used = &addrs[addrs.len().saturating_sub(2)..];
    // A backwards range is asked about before it is checked (nvim's `do_one_cmd`: the swap prompt, then
    // `invalid_range`), so `:4,2d` on one line asks, and only a `y` gives E16, on the swapped `2,4d`
    // (#2518).
    if let [a, b] = *used {
        if a > b {
            return Ok(ExRange::Backwards(format!("{b},{a}{tail}")));
        }
    }
    if used.iter().any(|&a| a < 0 || a > nlines) {
        return Err(ExRangeError::InvalidRange);
    }
    let (mut first, mut last) = match *used {
        [a, b] => (a, b),
        _ => (last, last),
    };
    if used.len() >= 2 || fold_cmd.is_some() {
        first = closed(first).map_or(first, |r| r.0);
        last = closed(last).map_or(last, |r| r.1);
    }
    let range = match (used, fold_cmd) {
        ([1, b], _) if whole && *b == nlines => "%".to_string(),
        // `:put` and `:r` take one address: after the fold, or before it for `:put!`.
        (_, Some(FoldCmd { single: true, .. }))
            if tail.starts_with('p')
                && tail
                    .trim_start_matches(char::is_alphabetic)
                    .starts_with('!') =>
        {
            first.to_string()
        }
        (_, Some(FoldCmd { single: true, .. })) => last.to_string(),
        _ if first != last || used.len() == 2 => format!("{first},{last}"),
        _ => last.to_string(),
    };
    Ok(ExRange::Line(match counted(tail, last, nlines)? {
        None => format!("{range}{tail}"),
        Some((Some((a, b)), t)) => format!("{a},{b}{t}"),
        Some((None, t)) => format!("{range}{t}"),
    }))
}

/// How a command takes a range over closed folds (nvim's `EX_WHOLEFOLD` commands).
#[derive(Clone, Copy)]
struct FoldCmd {
    /// Its default range is the cursor's line (not the whole buffer), so that widens too.
    current_line: bool,
    /// It takes one address (`:put`, `:r`).
    single: bool,
}

/// Whether the command `tail` starts with acts on closed folds whole (nvim's `EX_WHOLEFOLD`), and how; a
/// command that is not (`:normal`, `:k`, `:=`, `:a`) widens only a range of two addresses.
fn whole_fold_command(tail: &str) -> Option<FoldCmd> {
    let cur = |single| {
        Some(FoldCmd {
            current_line: true,
            single,
        })
    };
    let all = Some(FoldCmd {
        current_line: false,
        single: false,
    });
    match tail.as_bytes().first()? {
        b'>' | b'<' | b'&' | b'~' | b'#' => return cur(false),
        b'!' => return all,
        _ => {}
    }
    let word_len = tail
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(tail.len());
    let word = &tail[..word_len];
    if word.is_empty() {
        return None;
    }
    if crate::input::is_substitute_word(word) {
        return cur(false);
    }
    match crate::input::full_command_name(word) {
        Some(
            "delete" | "yank" | "join" | "substitute" | "copy" | "t" | "move" | "print" | "list"
            | "number" | "z" | "fold" | "foldopen" | "foldclose",
        ) => cur(false),
        Some("put" | "read") => cur(true),
        Some(
            "global" | "vglobal" | "write" | "update" | "wq" | "xit" | "exit" | "sort" | "retab"
            | "folddoopen" | "folddoclosed",
        ) => all,
        // Not implemented here, but nvim's: `:ce[nter]`, `:le[ft]`, `:ri[ght]`, `:c[hange]`.
        _ if matches!(
            word,
            "ce" | "cen"
                | "cent"
                | "cente"
                | "center"
                | "le"
                | "lef"
                | "left"
                | "ri"
                | "rig"
                | "righ"
                | "right"
                | "c"
                | "ch"
                | "cha"
                | "chan"
                | "chang"
                | "change"
        ) =>
        {
            cur(false)
        }
        _ => None,
    }
}

/// The 1-based line of the mark named by the byte `c` after a `'`: `Some(None)` for a mark that is not set,
/// `None` when `c` names no mark.
fn mark_line(ws: &Workspace, c: u8, visual: Option<(i64, i64)>) -> Option<Option<i64>> {
    let view = &ws.focused().view;
    let pos = match c {
        // An uppercase or numbered mark is kept with its buffer (#1088, #1241).
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => view.named_mark(c as char),
        b'<' => return Some(visual.map(|v| v.0)),
        b'>' => return Some(visual.map(|v| v.1)),
        b'[' => view.change_mark_start(),
        b']' => view.change_mark_end(),
        b'.' => view.last_change(),
        b'\'' | b'`' => view.context_mark(),
        _ => return None,
    };
    let b = ws.focused().doc.bytes();
    Some(pos.map(|p| ruse_core::text::pos::line_of(b, p) as i64 + 1))
}

/// The pattern of a `/pat/` or `?pat?` address that starts at byte `from` of `s`: the text up to the next
/// unescaped `delim` (or the end of the line), and the offset just past that delimiter.
fn scan_pattern(s: &str, from: usize, delim: char) -> (&str, usize) {
    let mut chars = s[from..].char_indices();
    while let Some((j, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == delim {
            return (&s[from..from + j], from + j + c.len_utf8());
        }
    }
    (&s[from..], s.len())
}

/// nvim's error for a search that hit the edge of the buffer under 'nowrapscan' (#1558): `E384` at the top
/// (`backward`), `E385` at the bottom.
pub(crate) fn search_hit_edge(pattern: &str, backward: bool) -> String {
    if backward {
        format!("E384: Search hit TOP without match for: {pattern}")
    } else {
        format!("E385: Search hit BOTTOM without match for: {pattern}")
    }
}

/// The line a pattern address lands on: the first line after `from` that matches (`forward`) or the last
/// one before it, wrapping around the end of the buffer under 'wrapscan', so `from` itself matches last.
/// Under 'nowrapscan' there is no wrap: no match before the edge is `E385` / `E384` (#1558).
fn search_line(
    ws: &mut Workspace,
    pat: &str,
    from: i64,
    forward: bool,
) -> Result<i64, ExRangeError> {
    let hits = ws
        .global_marks(SubRange::WholeFile, pat, false)
        .map_err(|e| ExRangeError::BadPattern(crate::app::dispatch::regex_error_msg(&e)))?;
    let hits: Vec<i64> = hits.into_iter().map(|l| l as i64).collect();
    if !ws.focused().view.wrapscan() {
        let hit = if forward {
            hits.iter().find(|&&l| l > from)
        } else {
            hits.iter().rev().find(|&&l| l < from)
        };
        return hit.copied().ok_or_else(|| ExRangeError::HitEdge {
            pattern: pat.to_string(),
            backward: !forward,
        });
    }
    let hit = if forward {
        hits.iter().find(|&&l| l > from).or(hits.first())
    } else {
        hits.iter().rev().find(|&&l| l < from).or(hits.last())
    };
    let hit = hit.copied();
    hit.ok_or_else(|| ExRangeError::PatternNotFound(pat.to_string()))
}

/// For `:d` (and `:dl`/`:dp`, #1241), `:y` (each `[x] [count]`), `:j[!] [count]`, `:>`/`:<` `[count]` and
/// the print commands `:p`/`:l`/`:nu`/`:#` `[count] [flags]` (`:help :d`, `:help :p`): the command in
/// canonical form, `{verb}` then the register after one space (`d a`) and the flags, with a `"` comment
/// dropped (#1240); and, for a count, the range of `count` lines from `line2` (clamped to the buffer, as
/// Vim does), which replaces the caller's. `None` when `tail` is not one of these commands or has no
/// argument. A digit is always a count, never a register (`:d2` deletes two lines), because these
/// commands take a count.
///
/// # Errors
/// [`ExRangeError::PositiveCount`] for a zero count, [`ExRangeError::Trailing`] for anything after the
/// register and count.
fn counted(tail: &str, line2: i64, nlines: i64) -> Result<Option<Canonical>, ExRangeError> {
    let (verb, args) = match tail.as_bytes().first() {
        Some(&c @ (b'>' | b'<')) => {
            tail.split_at(tail.find(|x| x != c as char).unwrap_or(tail.len()))
        }
        Some(b'#') => tail.split_at(1),
        _ => {
            let end = tail
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(tail.len());
            let bang = usize::from(tail[end..].starts_with('!'));
            tail.split_at(end + bang)
        }
    };
    // The print commands (#609) take `[count] [flags]`: the flags (`l`, `p`, `#`) stay after the count.
    let prints = verb == "#"
        || matches!(
            crate::input::full_command_name(verb),
            Some("print" | "list" | "number")
        );
    let takes_register = match verb {
        "d" | "de" | "del" | "dele" | "delet" | "delete" | "y" | "ya" | "yan" | "yank" => true,
        _ if crate::input::delete_print_flags(verb).is_some() => true,
        "j" | "jo" | "joi" | "join" | "j!" | "jo!" | "joi!" | "join!" => false,
        _ if verb.starts_with(['>', '<']) || prints => false,
        _ => return Ok(None),
    };
    let mut a = crate::input::comment_free(args).trim_blanks();
    if a.is_empty() {
        // Nothing but a comment (`:d " why`) is the bare command; nothing at all is the caller's line.
        return Ok((a.len() != args.len()).then(|| (None, verb.to_string())));
    }
    let mut reg = None;
    if takes_register {
        if let Some(c) = a
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '_' | '*' | '+' | '#'))
        {
            reg = Some(c);
            a = a[1..].skip_blanks();
        }
    }
    let digits = a.find(|c: char| !c.is_ascii_digit()).unwrap_or(a.len());
    let count = if digits > 0 {
        let n: i64 = a[..digits].parse().unwrap_or(i64::MAX);
        if n == 0 {
            return Err(ExRangeError::PositiveCount);
        }
        a = a[digits..].skip_blanks();
        Some(n)
    } else {
        None
    };
    let mut flags = "";
    if prints {
        let end = a.find(|c: char| !"lp# \t".contains(c)).unwrap_or(a.len());
        flags = a[..end].trim_end_blanks();
        a = &a[end..];
    }
    if !a.is_empty() {
        return Err(ExRangeError::Trailing(a.to_string()));
    }
    let reg = reg.map(|c| format!(" {c}")).unwrap_or_default();
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" {flags}")
    };
    let range = count.map(|n| (line2, line2.saturating_add(n - 1).min(nlines)));
    Ok(Some((range, format!("{verb}{reg}{flags}"))))
}

/// A counted command in canonical form ([`counted`]): the range its count makes, if it has one, and the
/// command after the range.
type Canonical = (Option<(i64, i64)>, String);

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_in(ws: &mut Workspace, line: &str) -> Result<ExRange, ExRangeError> {
        resolve_ex_range(line, ws, AddrPatterns::default(), None).range
    }

    /// #1079: the leading range resolves `.`, `$`, offsets and `;` to line numbers, and an address past the
    /// last line is E16 for a command but clamps for a bare `:N` (nvim v0.12.6).
    #[test]
    fn ex_ranges_resolve_and_refuse_past_the_end() {
        let resolve = |cursor_line: usize, line: &str| {
            let mut ws = Workspace::new(b"a\nb\nc\nd\n".to_vec());
            ws.place_focused_cursor(BytePos(cursor_line * 2));
            resolve_in(&mut ws, line)
        };
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        let e16 = Err(ExRangeError::InvalidRange);
        assert_eq!(resolve(0, "2,$d"), line("2,4d"));
        assert_eq!(resolve(1, ".,$d"), line("2,4d"));
        assert_eq!(resolve(1, ".,.+1d"), line("2,3d"));
        assert_eq!(resolve(0, ".+1,$-1d"), line("2,3d"));
        assert_eq!(resolve(0, "2;+1d"), line("2,3d"));
        assert_eq!(resolve(2, "-,+d"), line("2,4d"));
        assert_eq!(
            resolve(0, "1,2,3d"),
            line("2,3d"),
            "the last two addresses count"
        );
        assert_eq!(
            resolve(3, "2,d"),
            line("2,4d"),
            "a missing address is the cursor's line"
        );
        assert_eq!(resolve(0, "%d"), line("%d"));
        assert_eq!(resolve(0, "% d"), line("%d"));
        assert_eq!(resolve(0, "s/a/b/"), line("s/a/b/"));
        assert_eq!(resolve(0, "0d"), line("0d"));
        for past in [
            "2,6d",
            "5d",
            "2,6y",
            "2,6s/a/b/",
            "2,6>",
            "2,6m0",
            "2,6t0",
            "2,6normal x",
            "5put",
        ] {
            assert_eq!(resolve(0, past), e16, "{past}");
        }
        assert_eq!(resolve(0, "$-5,$d"), e16);
        assert_eq!(
            resolve(2, "-5"),
            e16,
            "a bare range above line 1 is still E16"
        );
        assert_eq!(resolve(0, "9"), Ok(ExRange::Goto(4)), "a bare range clamps");
        assert_eq!(resolve(0, "$"), Ok(ExRange::Goto(4)));
        assert_eq!(resolve(0, "%"), Ok(ExRange::Goto(4)));
        assert_eq!(resolve(2, "-"), Ok(ExRange::Goto(2)));
        assert_eq!(resolve(0, "0"), Ok(ExRange::Goto(1)));
        assert_eq!(resolve(0, "'<,'>d"), Err(ExRangeError::MarkNotSet));
        assert_eq!(resolve(0, "*d"), Err(ExRangeError::MarkNotSet));
        // A buffer without a final newline has the same lines; an empty buffer has one.
        let mut ws = Workspace::new(b"a\nb".to_vec());
        assert_eq!(resolve_in(&mut ws, "3d"), e16);
        assert_eq!(resolve_in(&mut ws, "2d"), line("2d"));
        let mut ws = Workspace::new(Vec::new());
        assert_eq!(resolve_in(&mut ws, "1d"), line("1d"));
        assert_eq!(resolve_in(&mut ws, "2d"), e16);
    }

    /// #608: marks, patterns and the last-pattern addresses, checked against nvim v0.12.6.
    /// #1558: under 'nowrapscan' a pattern address does not wrap: no match before the end is E385, none
    /// before the start E384, also for a pattern that matches nowhere (nvim v0.12.6).
    #[test]
    fn nowrapscan_pattern_addresses_stop_at_the_edge() {
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        let mut ws = Workspace::new(b"a1\nb2\na3\nb4\na5\n".to_vec());
        ws.set_option(ruse_core::EditorOption::WrapScan(false));
        let edge = |p: &str, backward| {
            Err(ExRangeError::HitEdge {
                pattern: p.into(),
                backward,
            })
        };
        assert_eq!(resolve_in(&mut ws, "/b/d"), line("2d"));
        assert_eq!(resolve_in(&mut ws, "?b?d"), edge("b", true));
        assert_eq!(resolve_in(&mut ws, "/a1/d"), edge("a1", false));
        assert_eq!(resolve_in(&mut ws, "/zz/d"), edge("zz", false));
        assert_eq!(
            edge("b", true).unwrap_err().to_string(),
            "E384: Search hit TOP without match for: b"
        );
        assert_eq!(
            edge("zz", false).unwrap_err().to_string(),
            "E385: Search hit BOTTOM without match for: zz"
        );
    }

    #[test]
    fn mark_and_pattern_addresses_resolve() {
        let text = b"a1\nb2\na3\nb4\na5\n".to_vec();
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        let mut ws = Workspace::new(text.clone());
        assert_eq!(resolve_in(&mut ws, "/b/d"), line("2d"));
        assert_eq!(resolve_in(&mut ws, "/b/;/b/d"), line("2,4d"));
        assert_eq!(resolve_in(&mut ws, "/b//a/d"), line("3d"));
        assert_eq!(resolve_in(&mut ws, "/b/+1d"), line("3d"));
        assert_eq!(resolve_in(&mut ws, "?b?d"), line("4d"), "backward wraps");
        assert_eq!(
            resolve_in(&mut ws, "/a1/d"),
            line("1d"),
            "the line itself last"
        );
        assert_eq!(resolve_in(&mut ws, "/b"), Ok(ExRange::Goto(2)));
        assert_eq!(
            resolve_in(&mut ws, "/zz/d"),
            Err(ExRangeError::PatternNotFound("zz".into()))
        );
        assert_eq!(
            resolve_in(&mut ws, "\\/d"),
            Err(ExRangeError::NoPreviousPattern)
        );
        assert_eq!(
            resolve_in(&mut ws, "\\&d"),
            Err(ExRangeError::NoPreviousSubstitute)
        );
        let pats = AddrPatterns {
            search: Some("a"),
            substitute: Some("b"),
        };
        let r = |ws: &mut Workspace, l: &str| resolve_ex_range(l, ws, pats, None).range;
        assert_eq!(r(&mut ws, "\\/d"), line("3d"));
        assert_eq!(r(&mut ws, "\\?d"), line("5d"));
        assert_eq!(r(&mut ws, "\\&d"), line("2d"));
        assert_eq!(
            r(&mut ws, "//d"),
            line("3d"),
            "an empty pattern is the last search"
        );
        let found = resolve_ex_range("?b?", &mut ws, pats, None);
        assert_eq!(found.search, Some(("b".to_string(), false)));
        assert_eq!(
            r(&mut ws, "/b/;//d"),
            line("2,4d"),
            "`//` is the pattern just searched"
        );
        let semi = resolve_ex_range("5;-2d", &mut ws, pats, None);
        assert_eq!(semi.range, Ok(ExRange::Backwards("3,5d".into())));
        assert_eq!(semi.cursor, Some(5), "`;` moves the cursor");
        // Marks.
        assert_eq!(resolve_in(&mut ws, "'a,'bd"), Err(ExRangeError::MarkNotSet));
        assert_eq!(resolve_in(&mut ws, "'Ad"), Err(ExRangeError::MarkNotSet));
        ws.place_focused_cursor(BytePos(3));
        ws.apply(&ruse_core::Command::SetNamedMark('a'));
        ws.place_focused_cursor(BytePos(9));
        ws.apply(&ruse_core::Command::SetNamedMark('b'));
        assert_eq!(resolve_in(&mut ws, "'a,'bd"), line("2,4d"));
        assert_eq!(
            resolve_in(&mut ws, "'b,'ad"),
            Ok(ExRange::Backwards("2,4d".into()))
        );
        assert_eq!(resolve_in(&mut ws, "'a"), Ok(ExRange::Goto(2)));
        // #2518: a backwards range past the end is asked about first; the swapped range gives E16 on `y`
        // (nvim v0.13.0's `do_one_cmd`).
        assert_eq!(
            resolve_in(&mut ws, "9,2d"),
            Ok(ExRange::Backwards("2,9d".into()))
        );
        assert_eq!(resolve_in(&mut ws, "2,9d"), Err(ExRangeError::InvalidRange));
    }

    /// `:d`, `:y`, `:j`, `:>` take a register and a count after the command (nvim v0.12.6).
    #[test]
    fn a_count_after_the_command_is_a_range() {
        let resolve = |cursor_line: usize, line: &str| {
            let mut ws = Workspace::new(b"a1\nb2\na3\nb4\na5\n".to_vec());
            ws.place_focused_cursor(BytePos(cursor_line * 3));
            resolve_in(&mut ws, line)
        };
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        assert_eq!(resolve(0, "d 3"), line("1,3d"));
        assert_eq!(resolve(0, "2d 2"), line("2,3d"));
        assert_eq!(resolve(0, "2,3d 2"), line("3,4d"));
        assert_eq!(resolve(0, "d a 2"), line("1,2d a"));
        assert_eq!(resolve(0, "4d 9"), line("4,5d"), "clamped to the buffer");
        assert_eq!(resolve(0, "%d 2"), line("5,5d"));
        assert_eq!(resolve(1, "y 2"), line("2,3y"));
        assert_eq!(resolve(0, "j 3"), line("1,3j"));
        assert_eq!(resolve(0, "j! 3"), line("1,3j!"));
        assert_eq!(resolve(0, "> 2"), line("1,2>"));
        assert_eq!(resolve(0, ">>2"), line("1,2>>"));
        assert_eq!(
            resolve(0, "d a"),
            line("d a"),
            "a register alone is the parser's"
        );
        assert_eq!(resolve(0, "d 0"), Err(ExRangeError::PositiveCount));
        assert_eq!(resolve(0, "d x y"), Err(ExRangeError::Trailing("y".into())));
        assert_eq!(resolve(0, "j x"), Err(ExRangeError::Trailing("x".into())));
        assert_eq!(resolve(0, "> x"), Err(ExRangeError::Trailing("x".into())));
        assert_eq!(resolve(0, "dig"), line("dig"), "another verb is left alone");
    }

    /// #1240: a digit after a count-taking command is a count, glued on or not, never a register; a `"`
    /// starts a comment. #1241: `:dl`/`:dp` take a register and a count as `:d` does (nvim v0.12.6).
    #[test]
    fn a_digit_is_a_count_and_a_quote_a_comment() {
        let resolve = |cursor_line: usize, line: &str| {
            let mut ws = Workspace::new(b"a1\nb2\na3\nb4\na5\n".to_vec());
            ws.place_focused_cursor(BytePos(cursor_line * 3));
            resolve_in(&mut ws, line)
        };
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        assert_eq!(resolve(0, "d2"), line("1,2d"));
        assert_eq!(resolve(0, "delete2"), line("1,2delete"));
        assert_eq!(resolve(0, "d_2"), line("1,2d _"));
        assert_eq!(resolve(0, "y a2"), line("1,2y a"));
        assert_eq!(resolve(0, "j2"), line("1,2j"));
        assert_eq!(resolve(0, "j!3"), line("1,3j!"));
        assert_eq!(resolve(0, "<2"), line("1,2<"));
        assert_eq!(resolve(0, "p2"), line("1,2p"));
        assert_eq!(resolve(0, "#2"), line("1,2#"));
        assert_eq!(resolve(0, "2;+1d 2"), line("3,4d"));
        assert_eq!(
            resolve(0, "d\"2"),
            line("d"),
            "a comment, not register `\"`"
        );
        assert_eq!(resolve(0, "d \" why"), line("d"));
        assert_eq!(resolve(0, "3j \" why"), line("3j"));
        assert_eq!(resolve(0, "d a \" why"), line("d a"));
        assert_eq!(resolve(0, "d2x"), Err(ExRangeError::Trailing("x".into())));
        assert_eq!(resolve(0, "dl2"), line("1,2dl"));
        assert_eq!(resolve(0, "dl a 2"), line("1,2dl a"));
        assert_eq!(resolve(0, "deletep 2"), line("1,2deletep"));
        assert_eq!(
            resolve(0, "dl x y"),
            Err(ExRangeError::Trailing("y".into()))
        );
        // `:co` reads an address, which resolves here (#2436).
        assert_eq!(resolve(0, "co2"), line("co 2"), "`:co` reads an address");
    }

    /// #1141: a range grows to the closed folds it starts or ends in, for two addresses or a command that
    /// acts on whole folds (nvim v0.12.6, `fold_ex_*` fixtures), and not inside a `:g`.
    #[test]
    fn a_range_takes_closed_folds_whole() {
        let fold = crate::ui::window::folds::Fold {
            start: 1,
            end: 3,
            closed: true,
            level: 1,
        };
        let resolve =
            |cursor_line: usize, line: &str, folds: Option<&[crate::ui::window::folds::Fold]>| {
                let mut ws = Workspace::new(b"a\nb\nc\nd\ne\nf\n".to_vec());
                ws.place_focused_cursor(BytePos(cursor_line * 2));
                resolve_ex_range(line, &mut ws, AddrPatterns::default(), folds).range
            };
        let f = Some(&[fold][..]);
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        assert_eq!(resolve(0, "3d", f), line("2,4d"));
        assert_eq!(resolve(0, "1,3d", f), line("1,4d"));
        assert_eq!(resolve(0, "3,5y", f), line("2,5y"));
        assert_eq!(resolve(2, "d", f), line("2,4d"), "the default line widens");
        assert_eq!(
            resolve(1, "d 2", f),
            line("4,5d"),
            "a count counts from the fold's end"
        );
        assert_eq!(resolve(0, "3normal x", f), line("3normal x"));
        assert_eq!(resolve(0, "3,3normal x", f), line("2,4normal x"));
        assert_eq!(resolve(2, "normal x", f), line("normal x"));
        assert_eq!(resolve(0, "3put", f), line("4put"));
        assert_eq!(resolve(0, "3put!", f), line("2put!"));
        assert_eq!(resolve(0, "3", f), Ok(ExRange::Goto(3)));
        assert_eq!(resolve(0, "%d", f), line("%d"));
        assert_eq!(
            resolve(2, "g/x/d", f),
            line("g/x/d"),
            "`:g` defaults to the whole buffer"
        );
        assert_eq!(resolve(0, "3d", None), line("3d"), "no folds inside a `:g`");
        let open = crate::ui::window::folds::Fold {
            closed: false,
            ..fold
        };
        assert_eq!(resolve(0, "3d", Some(&[open][..])), line("3d"));
    }

    /// #2436: every blank in a range may be a tab (nvim's `skipwhite`), blanks may come before an offset, and
    /// a number after an address is a `+N` offset (nvim's `get_address`).
    #[test]
    fn a_tab_is_a_blank_anywhere_in_a_range() {
        let resolve = |line: &str| {
            let mut ws = Workspace::new(b"one\ntwo\nthree\nfour\nfive\n".to_vec());
            resolve_in(&mut ws, line)
        };
        let line = |s: &str| Ok(ExRange::Line(s.to_string()));
        assert_eq!(resolve("\t2\t,\t3\td"), line("2,3d"));
        assert_eq!(resolve("2,\t3d"), line("2,3d"));
        assert_eq!(resolve("2\t,3d"), line("2,3d"));
        assert_eq!(resolve("2;\t+1d"), line("2,3d"));
        assert_eq!(resolve("2\t;\t+\t1d"), line("2,4d"));
        assert_eq!(resolve("2\t+\t1,4d"), line("4,4d"));
        assert_eq!(resolve("2 1d"), line("3d"));
        assert_eq!(resolve(".2d"), line("3d"));
        assert_eq!(resolve("2,3\tj"), line("2,3j"));
        // A count after the command: a tab is a blank, a NO-BREAK SPACE trailing (nvim 0.13 E488).
        assert_eq!(resolve("d\t2"), line("1,2d"));
        assert_eq!(
            resolve("d 2\u{a0}"),
            Err(ExRangeError::Trailing("\u{a0}".into()))
        );
    }

    /// #2436: the `:m`/`:t` destination is an address like the range's (nvim 0.13 `ex_copymove`): a mark, a
    /// mark with an offset, a pattern either way; an unset mark is E20, a line before 1 E16, and what
    /// follows the address E488 naming only it.
    #[test]
    fn a_move_destination_is_an_address() {
        let run = |keys: &str| {
            let mut h = crate::headless::Headless::vim("one\ntwo\nthree\nfour\nfive");
            h.keys(keys);
            (h.text(), h.emsg().to_string())
        };
        let text = |t: &str| t.replace(' ', "\n");
        assert_eq!(
            run("jjma:1m'a<CR>"),
            (text("two three one four five"), String::new())
        );
        assert_eq!(
            run("jjma:1m 'a+1<CR>"),
            (text("two three four one five"), String::new())
        );
        assert_eq!(
            run(":1m /four/<CR>"),
            (text("two three four one five"), String::new())
        );
        assert_eq!(
            run("G:m ?one?<CR>"),
            (text("one five two three four"), String::new())
        );
        assert_eq!(
            run(":1t<C-v><Tab>0<CR>"),
            (text("one one two three four five"), String::new())
        );
        assert_eq!(
            run(":m 'z<CR>"),
            (text("one two three four five"), "E20".to_string())
        );
        assert_eq!(
            run(":m 1-2<CR>"),
            (text("one two three four five"), "E16".to_string())
        );
        assert_eq!(
            run(":m+x<CR>"),
            (text("one two three four five"), "E488".to_string())
        );
        assert_eq!(
            run(":t$ x<CR>"),
            (text("one two three four five"), "E488".to_string())
        );
        let mut ws = Workspace::new(b"one\ntwo\n".to_vec());
        assert_eq!(
            resolve_in(&mut ws, "m+x"),
            Err(ExRangeError::Trailing("x".into()))
        );
    }
}
