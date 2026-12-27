//! The buffer search primitives (F-009): forward/backward Vim-regex match lookup with wrap-around. Split
//! out of `editor/mod.rs` as pure, self-contained functions — they take bytes + a pattern + options and
//! return a byte offset, touching no `View`/`EditorState`, so the search command handling in the engine
//! core calls them without any state coupling.

use crate::pattern;

/// The byte offset of the first search match whose landing is at/after `from`, wrapping to the first
/// match of the document under `'wrapscan'` (`wrap`, F-009; without it, none past the end is `None`).
/// Matches are the ones a `/` search sees ([`search_spans`]), compared by [`landing_key`], so `n` agrees
/// with `/`: a `\zs` match is found by its reported start, and an empty match (`^`, `$`, `\<`) counts.
/// The scan starts at the line holding `from` and stops at the first landing ([`next_landing`], #1670).
/// Invalid UTF-8, an unrepresentable/malformed pattern, no match or an interrupt yields `None` — the
/// caller keeps the cursor (Vim rings the bell).
pub(crate) fn search_fwd(
    b: &[u8],
    pattern: &str,
    from: usize,
    opts: pattern::Options,
    wrap: bool,
) -> Option<usize> {
    let re = pattern::Regex::compile(pattern, opts).ok()?;
    next_landing(b, &re, from, wrap)
}

/// How many bytes of whole lines a search hands the engine at a time (#1670): the haystack
/// ([`pattern::Hay`]) is made per chunk, and a search stops at the chunk holding its first landing. The
/// unit tests use a few lines, so their small buffers cross chunk edges.
const CHUNK: usize = if cfg!(test) { 24 } else { 1 << 20 };

/// The first match in document order that `keep` admits and `hit` accepts, as a `(start, end)` span, or
/// under `wrap` the first match `keep` admits; `None` when there is none or the user interrupted the scan
/// ([`crate::interrupt::breakcheck`], polled between lines). The scan starts at the line holding `from`
/// and runs to the end of the buffer, so it is right only when no admitted match on an earlier line
/// passes `hit`; a pattern that can match a line break is scanned from the top, since its reported start
/// (`\_.*\zsx`) can lie lines after its line. The wrap part scans the lines before that one.
pub(crate) fn first_match(
    b: &[u8],
    re: &pattern::Regex,
    from: usize,
    wrap: bool,
    keep: impl Fn(usize, usize) -> bool,
    hit: impl Fn(usize, usize) -> bool,
) -> Option<(usize, usize)> {
    let top = if re.multiline() {
        0
    } else {
        crate::text::pos::raw::line_start(b, from)
    };
    let mut seen = None;
    let mut found = None;
    scan_fwd(b, re, top, b.len(), |s, e| {
        if !keep(s, e) {
            return false;
        }
        seen = seen.or(Some((s, e)));
        found = hit(s, e).then_some((s, e));
        found.is_some()
    })?;
    if found.is_some() || !wrap {
        return found;
    }
    let mut first = None;
    scan_fwd(b, re, 0, top, |s, e| {
        first = keep(s, e).then_some((s, e));
        first.is_some()
    })?;
    first.or(seen)
}

/// The last match in document order that `keep` admits and `hit` accepts, or under `wrap` the last match
/// `keep` admits; `None` when there is none or the scan was interrupted. The mirror of [`first_match`]:
/// it scans backwards from the end of the line holding `before`, in chunks of whole lines each scanned
/// forwards, so it is right only when no admitted match on a later line passes `hit`. A pattern that
/// can match a line break is scanned as one chunk.
pub(crate) fn last_match(
    b: &[u8],
    re: &pattern::Regex,
    before: usize,
    wrap: bool,
    keep: impl Fn(usize, usize) -> bool,
    hit: impl Fn(usize, usize) -> bool,
) -> Option<(usize, usize)> {
    let bottom = if re.multiline() {
        b.len()
    } else {
        line_after(b, before)
    };
    // The last admitted match of the lines scanned: the last one of the first chunk that has one.
    let mut seen: Option<((usize, usize), usize)> = None;
    let mut found = None;
    scan_bwd(b, re, bottom, 0, |s, e, chunk| {
        if keep(s, e) {
            if seen.is_none_or(|(_, c)| c == chunk) {
                seen = Some(((s, e), chunk));
            }
            if hit(s, e) {
                found = Some((s, e));
            }
        }
        found.is_some()
    })?;
    if found.is_some() || !wrap {
        return found;
    }
    let mut last = None;
    scan_bwd(b, re, b.len(), bottom, |s, e, _| {
        if keep(s, e) {
            last = Some((s, e));
        }
        last.is_some()
    })?;
    last.or(seen.map(|(m, _)| m))
}

/// Where the line holding `pos` ends, past its `\n` (the buffer's end on the last line).
fn line_after(b: &[u8], pos: usize) -> usize {
    let le = crate::text::pos::raw::line_end(b, pos);
    (le + 1).min(b.len())
}

/// Run `found` on each match from the line start `top` on, chunk by chunk, until it returns `true` or the
/// lines before `until` (a line start, or the buffer's end) are scanned. `None` when interrupted.
fn scan_fwd(
    b: &[u8],
    re: &pattern::Regex,
    top: usize,
    until: usize,
    mut found: impl FnMut(usize, usize) -> bool,
) -> Option<()> {
    let mut cs = top;
    // An empty buffer is one empty line; past a final `\n` there is no line to scan.
    while cs < until || (b.is_empty() && cs == 0 && until == 0 && top == 0) {
        let ce = if re.multiline() {
            b.len()
        } else {
            chunk_end(b, cs).min(until)
        };
        if scan_chunk(b, re, cs, ce, &mut found)? || ce >= b.len() {
            break;
        }
        cs = ce;
    }
    Some(())
}

/// Run `found` on each match of the lines in `[down_to, bottom)` (line starts, or the buffer's end),
/// a chunk at a time from the bottom up, each chunk in document order, until a chunk in which `found`
/// returned `true` (the answer is in it) is done. `found` also gets the chunk's number, counted from 0
/// at the bottom. `None` when interrupted.
fn scan_bwd(
    b: &[u8],
    re: &pattern::Regex,
    bottom: usize,
    down_to: usize,
    mut found: impl FnMut(usize, usize, usize) -> bool,
) -> Option<()> {
    let mut ce = bottom;
    let mut chunk = 0;
    loop {
        if ce <= down_to && !(b.is_empty() && down_to == 0 && bottom == 0 && ce == 0) {
            return Some(());
        }
        let cs = if re.multiline() {
            down_to
        } else {
            chunk_start(b, ce).max(down_to)
        };
        let mut settled = false;
        scan_chunk(b, re, cs, ce, |s, e| {
            settled |= found(s, e, chunk);
            false
        })?;
        if settled || cs <= down_to {
            return Some(());
        }
        ce = cs;
        chunk += 1;
    }
}

/// The end of the chunk of whole lines that starts at the line start `cs`: past the `\n` of the line
/// holding `cs + CHUNK`, or the buffer's end.
fn chunk_end(b: &[u8], cs: usize) -> usize {
    let probe = cs.saturating_add(CHUNK);
    if probe >= b.len() {
        return b.len();
    }
    b[probe..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |i| probe + i + 1)
}

/// The start of the chunk of whole lines that ends at `ce` (a line start, or the buffer's end): the start
/// of the line holding `ce - CHUNK`, or 0.
fn chunk_start(b: &[u8], ce: usize) -> usize {
    crate::text::pos::raw::line_start(b, ce.saturating_sub(CHUNK))
}

/// Run `found` on each match of the lines in `[cs, ce)` as buffer offsets, in document order, until it
/// returns `true` (then `Some(true)`). The haystack is this chunk alone; since the chunk is whole lines,
/// its matches are the whole buffer's there (see [`pattern::Regex::search_each`]). `None` when the
/// interrupt was raised, polled before each line.
fn scan_chunk(
    b: &[u8],
    re: &pattern::Regex,
    cs: usize,
    ce: usize,
    mut found: impl FnMut(usize, usize) -> bool,
) -> Option<bool> {
    if crate::interrupt::breakcheck() {
        return None;
    }
    let hay = pattern::Hay::new(&b[cs..ce]);
    let mut broke = false;
    let stopped = re.search_each(
        hay.as_str(),
        || {
            broke = crate::interrupt::breakcheck();
            broke
        },
        |m| found(cs + hay.to_buf(m.start.0), cs + hay.to_buf(m.end.0)),
    );
    if broke {
        return None;
    }
    Some(stopped)
}

/// Whether a search for `pattern` from `from` (`backward`: before it) finds a landing anywhere in the
/// buffer, wrapping around it: the scan runs in the search's direction and stops at the first landing, so
/// it costs what the search itself does (#1670). `Ok(false)` also when the user interrupted the scan
/// ([`crate::interrupt::interrupted`] tells the two apart).
///
/// # Errors
/// The pattern's [`pattern::RegexError`].
pub(crate) fn search_finds(
    b: &[u8],
    pattern: &str,
    opts: pattern::Options,
    from: usize,
    backward: bool,
) -> Result<bool, pattern::RegexError> {
    let re = pattern::Regex::compile(pattern, opts)?;
    Ok(if backward {
        prev_landing(b, &re, from, true)
    } else {
        next_landing(b, &re, from, true)
    }
    .is_some())
}

/// The first landing of `re` at/after `from` (compared by [`landing_key`]), else under `wrap` the first
/// match of the buffer: [`search_fwd`] with a compiled pattern, scanning from the line holding `from` and
/// stopping at the landing (#1670). `None` when there is no landing or the scan was interrupted.
pub(crate) fn next_landing(
    b: &[u8],
    re: &pattern::Regex,
    from: usize,
    wrap: bool,
) -> Option<usize> {
    first_match(
        b,
        re,
        from,
        wrap,
        |_, _| true,
        |s, _| landing_key(b, s) >= from,
    )
    .map(|(s, _)| s)
}

/// The last landing of `re` strictly before `before` (compared by [`landing_key`]), else under `wrap`
/// the last match of the buffer: [`search_bwd`] with a compiled pattern, scanning backwards from the line
/// holding `before` in chunks of whole lines (#1670). `None` when there is none or the scan was
/// interrupted.
pub(crate) fn prev_landing(
    b: &[u8],
    re: &pattern::Regex,
    before: usize,
    wrap: bool,
) -> Option<usize> {
    last_match(
        b,
        re,
        before,
        wrap,
        |_, _| true,
        |s, _| landing_key(b, s) < before,
    )
    .map(|(s, _)| s)
}

/// Take `count` (at least one) steps of `step` from `start`, or `None` when a step finds nothing. A search
/// step is a pure function of the position and every landing is one of the buffer's finitely many matches,
/// so the walk becomes periodic once a landing repeats: the remaining steps are taken modulo that period. A
/// hostile count (`99999999/foo`, `999999999n`) then costs at most one step per distinct landing plus one
/// period, not `count` steps (#682).
pub(crate) fn walk_count(
    start: usize,
    count: u32,
    mut step: impl FnMut(usize) -> Option<usize>,
) -> Option<usize> {
    let count = count.max(1);
    let mut seen: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    let mut pos = start;
    let mut i = 0;
    while i < count {
        if let Some(&j) = seen.get(&pos) {
            for _ in 0..(count - i) % (i - j) {
                pos = step(pos)?;
            }
            return Some(pos);
        }
        seen.insert(pos, i);
        pos = step(pos)?;
        i += 1;
    }
    Some(pos)
}

/// Every match a `/` or `?` search can land on, as `(start, end)` byte spans (end exclusive), in
/// document order: [`pattern::Regex::search_all`], empty matches included. A byte that is not UTF-8 is
/// one char to the pattern ([`pattern::Hay`], #1243). An unrepresentable/malformed pattern yields an
/// empty list.
pub(crate) fn search_spans(b: &[u8], pattern: &str, opts: pattern::Options) -> Vec<(usize, usize)> {
    let Ok(re) = pattern::Regex::compile(pattern, opts) else {
        return Vec::new();
    };
    let hay = pattern::Hay::new(b);
    re.search_all(hay.as_str())
        .into_iter()
        .map(|m| (hay.to_buf(m.start.0), hay.to_buf(m.end.0)))
        .collect()
}

/// [`search_spans`] without the empty matches: the matches `gn` can select, listed for a pattern that can
/// match a line break. A text object over an
/// empty span is meaningless and would make selection/advance loop (nvim: `/\s` then `gnd` on "a\nb"
/// selects nothing).
pub(crate) fn match_spans(b: &[u8], pattern: &str, opts: pattern::Options) -> Vec<(usize, usize)> {
    let mut spans = search_spans(b, pattern, opts);
    spans.retain(|&(s, e)| e > s);
    spans
}

/// Where a search compares a match landing at `pos` against the cursor: one character back when `pos`
/// is the end of a non-empty line (a `$` match), since the Normal cursor is put there afterwards. This is
/// nvim's `searchit` rule that keeps `/$` and `n` from sticking at the end of a line; the landing itself
/// stays at `pos`.
pub(crate) fn landing_key(b: &[u8], pos: usize) -> usize {
    let at_eol = pos >= b.len() || b[pos] == b'\n';
    if at_eol && pos > 0 && pos <= b.len() && b[pos - 1] != b'\n' {
        crate::motion::prev_grapheme(b, pos)
    } else {
        pos
    }
}

/// The last landable cursor byte in `b` — the last char of the last line (Vim never rests the Normal
/// cursor past it, nor on a line-terminating `\n`). `0` for an empty buffer. The clamp target when a
/// rightward character offset (`/pat/e+N`) runs off the end of the buffer.
fn last_landable(b: &[u8]) -> usize {
    let steps = crate::motion::Steps::new(b);
    let mut p = b.len();
    while p > 0 {
        let pp = steps.prev(p);
        if b[pp] != b'\n' {
            return pp;
        }
        p = pp;
    }
    0
}

/// Move `n` CHARACTERS from `pos` (right if `n > 0`, left if `n < 0`), crossing line boundaries the way
/// Vim's `e`/`s`/`b` search offsets do (`:help search-offset`): one step right off a line's last char
/// lands on the NEXT line's first column, and a line-terminating `\n` is never itself a landing spot.
/// Clamps to the buffer — running off the end stops on the last landable char, off the front stops at 0.
/// (Empty lines are a documented corner: a char offset stepping ACROSS a truly empty line skips over it.)
pub(crate) fn step_char(b: &[u8], pos: usize, n: i32) -> usize {
    let steps = crate::motion::Steps::new(b);
    let mut p = pos.min(b.len());
    if n >= 0 {
        for _ in 0..n {
            let mut np = steps.next(p);
            while np < b.len() && b[np] == b'\n' {
                np = crate::motion::next_boundary(b, np);
            }
            if np >= b.len() {
                return last_landable(b);
            }
            p = np;
        }
    } else {
        for _ in 0..n.unsigned_abs() {
            if p == 0 {
                return 0;
            }
            let mut pp = steps.prev(p);
            while pp > 0 && b[pp] == b'\n' {
                pp = steps.prev(pp);
            }
            p = pp;
        }
    }
    p
}

/// The byte offset of the previous search match landing strictly before `before`, wrapping to the last
/// match under `'wrapscan'` (`wrap`; see [`search_fwd`] for which matches count). The scan runs backwards
/// from the line holding `before` and stops at the landing ([`prev_landing`], #1670).
pub(crate) fn search_bwd(
    b: &[u8],
    pattern: &str,
    before: usize,
    opts: pattern::Options,
    wrap: bool,
) -> Option<usize> {
    let re = pattern::Regex::compile(pattern, opts).ok()?;
    prev_landing(b, &re, before, wrap)
}

#[cfg(test)]
mod walk_tests {
    use super::walk_count;

    /// The naive walk `walk_count` replaces: `count` steps, one by one.
    fn naive(start: usize, count: u32, step: impl Fn(usize) -> Option<usize>) -> Option<usize> {
        let mut pos = start;
        for _ in 0..count.max(1) {
            pos = step(pos)?;
        }
        Some(pos)
    }

    #[test]
    fn walk_count_agrees_with_the_naive_walk() {
        // Wrapping walks over a few landing sets, including one that enters its cycle late (a tail).
        let sets: [&[usize]; 4] = [&[3], &[1, 4, 9], &[0, 2, 5, 7, 11], &[2, 2, 6]];
        for set in sets {
            let fwd = |p: usize| Some(set.iter().copied().find(|&s| s > p).unwrap_or(set[0]));
            let tail = |p: usize| {
                Some(if p < 100 {
                    p + 30
                } else {
                    set[0] + 100 + (p + 1) % 3
                })
            };
            for start in 0..12 {
                for count in 0..40 {
                    assert_eq!(walk_count(start, count, fwd), naive(start, count, fwd));
                    assert_eq!(walk_count(start, count, tail), naive(start, count, tail));
                }
            }
        }
        assert_eq!(
            walk_count(0, u32::MAX, |p| Some((p + 1) % 7)),
            Some(u32::MAX as usize % 7)
        );
        assert_eq!(walk_count(0, 5, |_| None), None);
    }
}
