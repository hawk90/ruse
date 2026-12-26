//! The snippet session (F-014 completion snippets slice 2, #1017): after an accepted snippet item is
//! inserted, `<Tab>` and `<S-Tab>` move between its tabstops, and a placeholder is selected in Select mode
//! so typing replaces it, as nvim's `vim.snippet` does (v0.13.0, `runtime/lua/vim/snippet.lua`).
//!
//! **State.** The tabstop ranges [`crate::lsp::snippet::expand`] reports, and the range of the whole
//! snippet, are kept as byte anchors in the document's anchor store, namespace [`SNIPPET`] (RFC-0040 R5), so
//! they follow every edit (typing in a placeholder, an undo, an edit elsewhere). The session owns exactly
//! the anchors of that namespace in its document: ending it clears the namespace.
//!
//! **The invariant.** For a flat snippet (placeholders, empty tabstops and mirrors, touching or apart; no
//! nested tabstop, transform, second placeholder of one number, or undo within the session), after every
//! key each tabstop's range is exactly the text that belongs to it in snippet order: the current tabstop holds what was typed in it, every other occurrence of its number
//! holds a copy of that text, and every other tabstop keeps its own text and its place between its
//! neighbours in the body. Where two ranges touch (`${1:a}$1$1`, `${1}${2:x}`, `${1:a}${2}$1`), text
//! inserted at the shared offset belongs to the one the key was typed in, or the one the copy was made
//! into, never to its neighbour. The model test (`snippet_keys::model`) checks it on random snippets of
//! that shape; the shapes outside it follow the same rules without that guarantee.
//!
//! Two parts keep it:
//! - **Gravity, for typing.** On each jump the anchors are made again with biases close to nvim's
//!   `Session:set_gravity`: every occurrence of the current number grows from both ends (start
//!   [`Bias::Before`], end [`Bias::After`]), except that an occurrence starting where an earlier one ends
//!   starts `After`, so text typed at that end stays in the earlier one (#2441). Any other tabstop's edge
//!   keeps its place up to the current tabstop's start and moves after it; at that start it moves only
//!   when the tabstop comes after an empty occurrence there (`${1}${2:x}`), so the text typed into the
//!   empty one stays out of it (#2442), while an enclosing tabstop's edge stays. The snippet's own range
//!   grows at both ends, as nvim's session extmark does.
//! - **Placement, for copies.** A mirror copy is an edit at the offsets the typing biases were chosen
//!   for, and a shared offset cannot be right for both. So after each copy, the occurrences of the current
//!   number and every tabstop with an edge where a copy starts or ends are made again by snippet order:
//!   an edge where a copy ends goes past it, one where a copy starts stays before it unless its tabstop
//!   comes after that (empty) occurrence. The cursor stays where the text was typed.
//!
//! **Mirrors** (#2359). After each key that changed the text, every other occurrence of the current
//! number is set to the current tabstop's text, as nvim's `TextChanged`/`TextChangedI` handler does: one
//! recorded edit batch with the workspace's origin, so it joins the typed text's undo step (one `u`
//! takes back both). An occurrence overlapping the current tabstop (a mirror inside its own placeholder)
//! and a transform ([`Tabstop::transform`]) are left alone; a transform is never landed on either. A
//! tabstop with more than [`MAX_MIRRORS`] mirrors is not kept in sync at all, which bounds a key's cost.
//! nvim 0.13 loses the copies of touching mirrors (`${1:a}$1$1` with `xy` gives `xya`); ruse keeps the
//! invariant, a recorded deviation (`docs/parity/neovim.md`).
//!
//! **Jumps.** Tabstops are visited by number, `$1`, `$2`, …, then `$0` (the snippet's end when the body
//! has none), nvim's `get_dest_index`. A number with several occurrences lands on the first in the text. A
//! tabstop whose text was deleted around it (a nested one inside a replaced placeholder) is skipped.
//! Landing on a non-empty range selects it ([`Landing::Select`]); on an empty one, Insert there; on `$0`,
//! Insert there, and the session ends. `<S-Tab>` at the first tabstop does nothing.
//!
//! **End.** Besides `$0`, the session ends (nvim's autocommands, `setup_autocmds`) when another buffer is
//! focused, when the mode returns to Normal, when in Insert or Select the cursor is outside the snippet or
//! on no numbered tabstop, and when the snippet's text is gone (its range empty, or its anchors replaced by
//! `:e!`).

use ruse_core::{
    AnchorId, AnchorPolicy, Bias, BytePos, Document, DocumentId, DocumentMut, Mode, Workspace,
};

use crate::lsp::snippet::Tabstop;
use crate::ui::window::anchor_ns::SNIPPET;

/// The most mirrors a tabstop is kept in sync with (#2359). Each key that changes the tabstop's text
/// sets every mirror in one batch, which costs the key time and undo space in proportion to the mirrors
/// (and the anchor sweep over the batch); a real snippet repeats a name a handful of times, while a
/// server item may repeat `$1` up to the expansion cap (about 500 000 times). Past this many, the
/// tabstop's mirrors keep the text they were expanded with.
pub(crate) const MAX_MIRRORS: usize = 64;

/// The byte edits of a mirror copy: `(start, end, text)`, disjoint and sorted.
pub(crate) type MirrorEdits = Vec<(BytePos, BytePos, String)>;

/// Where each occurrence of the current number is once a mirror copy applied (`(stop index, start, end)`),
/// and the cursor.
pub(crate) struct Settle {
    places: Vec<(usize, usize, usize)>,
    /// Where the cursor stays: a copy into a mirror that starts at it goes after it, so the next key is
    /// typed where the last one was (#2441).
    pub(crate) cursor: usize,
}

/// Which way a jump goes: `<Tab>` or `<S-Tab>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    Next,
    Prev,
}

/// Where a jump lands, as byte offsets in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Landing {
    /// Select `start..end` (a placeholder, a choice's option or an unknown variable's name), the cursor
    /// at its start, as nvim leaves it.
    Select { start: usize, end: usize },
    /// Insert at `at` (an empty tabstop).
    Insert { at: usize },
    /// Insert at `at`, the final tabstop `$0`; the session has ended.
    Final { at: usize },
}

/// One tabstop occurrence: its number, its anchors (start, end), whether it is a choice and whether it is
/// a transform (never kept equal to its number's text).
#[derive(Clone, Copy, Debug)]
struct Stop {
    n: u32,
    ids: [AnchorId; 2],
    choice: bool,
    transform: bool,
}

/// A tabstop occurrence resolved against the current text.
#[derive(Clone, Copy, Debug)]
struct Live {
    /// Its index in [`SnippetSession::stops`].
    i: usize,
    n: u32,
    start: usize,
    end: usize,
    choice: bool,
    transform: bool,
}

/// An active snippet: its document, the anchors of its range and of each tabstop, and the tabstop the
/// cursor was last sent to.
pub(crate) struct SnippetSession {
    doc: DocumentId,
    region: [AnchorId; 2],
    stops: Vec<Stop>,
    /// The number jumped to last; `None` before the first jump.
    current: Option<u32>,
    /// The occurrence of `current` jumped to (an index in `stops`).
    current_stop: Option<usize>,
}

impl SnippetSession {
    /// Start a session over the snippet text inserted at `base..base + len` of `doc` (buffer `id`), whose
    /// tabstops are `tabstops` (offsets relative to `base`). `None` (and no anchor made) when it has no
    /// numbered tabstop: nvim then leaves the cursor at `$0` with no session.
    pub(crate) fn start(
        doc: &mut DocumentMut<'_>,
        id: DocumentId,
        base: usize,
        len: usize,
        tabstops: &[Tabstop],
    ) -> Option<SnippetSession> {
        if !tabstops.iter().any(|t| t.n > 0) {
            return None;
        }
        let end = (base + len).min(doc.bytes().len());
        let mut specs = vec![
            (BytePos(base), Bias::Before, AnchorPolicy::Clamp),
            (BytePos(end), Bias::After, AnchorPolicy::Clamp),
        ];
        for t in tabstops {
            let (s, e) = ((base + t.start).min(end), (base + t.end).min(end));
            specs.push((BytePos(s), Bias::After, AnchorPolicy::Invalidate));
            specs.push((BytePos(e), Bias::After, AnchorPolicy::Invalidate));
        }
        let ids = doc.create_anchors_in(SNIPPET, specs);
        let stops = tabstops
            .iter()
            .zip(ids[2..].as_chunks::<2>().0)
            .map(|(t, pair)| Stop {
                n: t.n,
                ids: *pair,
                choice: t.choice,
                transform: t.transform,
            })
            .collect();
        Some(SnippetSession {
            doc: id,
            region: [ids[0], ids[1]],
            stops,
            current: None,
            current_stop: None,
        })
    }

    /// The buffer the snippet is in.
    pub(crate) fn doc(&self) -> DocumentId {
        self.doc
    }

    /// How many anchors the session holds: what namespace [`SNIPPET`] of its document must count.
    pub(crate) fn anchor_count(&self) -> usize {
        2 + 2 * self.stops.len()
    }

    /// The snippet's range now, or `None` once its anchors are gone (`:e!` replaced the store).
    fn region(&self, doc: &Document) -> Option<(usize, usize)> {
        let [s, e] = self.region.map(|a| doc.resolve_anchor(a));
        Some((s?.offset.0, e?.offset.0))
    }

    /// The tabstop occurrences whose text is still there (neither anchor sat inside a deleted span).
    fn live(&self, doc: &Document) -> Vec<Live> {
        self.stops
            .iter()
            .enumerate()
            .filter_map(|(i, st)| {
                let [s, e] = st.ids.map(|a| doc.resolve_anchor(a));
                let (s, e) = (s?, e?);
                (!s.invalidated && !e.invalidated).then_some(Live {
                    i,
                    n: st.n,
                    start: s.offset.0,
                    end: e.offset.0.max(s.offset.0),
                    choice: st.choice,
                    transform: st.transform,
                })
            })
            .collect()
    }

    /// The number a jump `dir` goes to: `Some(0)` for the final tabstop; `None` when there is none that way
    /// (`<S-Tab>` at the first), when the key is left to do what it does without a session.
    /// A transform is never landed on (its text is not computed: typing there would overwrite the
    /// placeholder through the mirror copy), so a number with only transforms is not visited.
    fn dest(&self, live: &[Live], dir: Dir) -> Option<u32> {
        let mut numbers: Vec<u32> = live
            .iter()
            .filter(|l| l.n > 0 && !l.transform)
            .map(|l| l.n)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        match (dir, self.current) {
            (Dir::Next, None) => Some(numbers.first().copied().unwrap_or(0)),
            (Dir::Next, Some(c)) => Some(numbers.into_iter().find(|&n| n > c).unwrap_or(0)),
            (Dir::Prev, None) => None,
            (Dir::Prev, Some(c)) => numbers.into_iter().rev().find(|&n| n < c),
        }
    }

    /// Jump `dir` in `doc` (the session's buffer): where the cursor goes, or `None` when the jump has no
    /// destination (the key is not taken). A jump to `$0` ends the session: the caller then drops it with
    /// [`SnippetSession::end`].
    pub(crate) fn jump(&mut self, doc: &mut DocumentMut<'_>, dir: Dir) -> Option<Landing> {
        let (_, region_end) = self.region(doc)?;
        let live = self.live(doc);
        let n = self.dest(&live, dir)?;
        if n == 0 {
            let at = live
                .iter()
                .find(|l| l.n == 0)
                .map_or(region_end, |l| l.start);
            return Some(Landing::Final { at });
        }
        let dest = live
            .iter()
            .filter(|l| l.n == n && !l.transform)
            .min_by_key(|l| (l.start, l.end))
            .copied()?;
        self.current = Some(n);
        self.current_stop = Some(dest.i);
        self.regravitate(doc, dest);
        Some(if dest.start == dest.end && !dest.choice {
            Landing::Insert { at: dest.start }
        } else {
            Landing::Select {
                start: dest.start,
                end: dest.end,
            }
        })
    }

    /// Whether stop `i` is an occurrence of number `n` that its number's text is copied to and from: not
    /// a transform.
    fn mirrors(&self, i: usize, n: u32) -> bool {
        let st = &self.stops[i];
        st.n == n && !st.transform
    }

    /// Make the tabstops' anchors again at their current offsets with the biases a jump to `dest` gives
    /// them (see the module docs). A stop already dropped (its text deleted) keeps its old anchors, still
    /// flagged, so it stays skipped.
    fn regravitate(&mut self, doc: &mut DocumentMut<'_>, dest: Live) {
        self.place_all(doc, dest.i, dest.n, &[]);
    }

    /// [`SnippetSession::regravitate`] for the current stop `di` (number `dn`), each stop at its current
    /// offsets unless `over` (sorted by stop index) gives it `(stop index, start, end)`.
    fn place_all(
        &mut self,
        doc: &mut DocumentMut<'_>,
        di: usize,
        dn: u32,
        over: &[(usize, usize, usize)],
    ) {
        let at: Vec<(usize, usize, usize)> = self
            .stops
            .iter()
            .enumerate()
            .filter_map(|(i, st)| {
                if let Ok(k) = over.binary_search_by_key(&i, |&(i, _, _)| i) {
                    return Some(over[k]);
                }
                let [s, e] = st.ids.map(|a| doc.resolve_anchor(a));
                let (s, e) = (s?, e?);
                (!s.invalidated && !e.invalidated)
                    .then(|| (i, s.offset.0, e.offset.0.max(s.offset.0)))
            })
            .collect();
        let Some(&(_, dest_start, _)) = at.iter().find(|&&(i, _, _)| i == di) else {
            return;
        };
        // The occurrences of the current number. Each edge looks them up by binary search, so a jump costs
        // O(T log M) for T tabstops and M occurrences, however many of each.
        let current = |i: usize| i == di || self.mirrors(i, dn);
        let group: Vec<(usize, usize, usize)> =
            at.iter().copied().filter(|&(i, _, _)| current(i)).collect();
        let touch = Touch::new(group.into_iter());
        let mut specs = Vec::with_capacity(2 * at.len());
        for &(i, s, e) in &at {
            let bias = |at: usize, end: bool| {
                if current(i) {
                    touch.bias(i, di, s, e, end)
                } else if touch.after_empty(at, i) || at > dest_start {
                    Bias::After
                } else {
                    Bias::Before
                }
            };
            specs.push((BytePos(s), bias(s, false), AnchorPolicy::Invalidate));
            specs.push((BytePos(e), bias(e, true), AnchorPolicy::Invalidate));
        }
        let old: Vec<AnchorId> = at.iter().flat_map(|&(i, _, _)| self.stops[i].ids).collect();
        doc.remove_anchors(old);
        let ids = doc.create_anchors_in(SNIPPET, specs);
        for (&(i, _, _), pair) in at.iter().zip(ids.as_chunks::<2>().0) {
            self.stops[i].ids = *pair;
        }
    }

    /// The edits that make every other occurrence of the current number hold the current tabstop's text
    /// (see the module docs): `(start, end, text)` byte edits, disjoint, none when they already agree.
    #[cfg(test)]
    pub(crate) fn mirror_edits(&self, doc: &Document) -> Vec<(BytePos, BytePos, String)> {
        self.mirror_sync(doc, 0).map(|(e, _)| e).unwrap_or_default()
    }

    /// The mirror copy after a key ([`SnippetSession::mirror_edits`]), `None` when there is nothing to
    /// copy, and where each occurrence of the current number and the `cursor` are once the edits apply,
    /// for [`SnippetSession::settle`].
    pub(crate) fn mirror_sync(
        &self,
        doc: &Document,
        cursor: usize,
    ) -> Option<(MirrorEdits, Settle)> {
        let cur = self.current_stop?;
        let live = self.live(doc);
        let c = live.iter().find(|l| l.i == cur)?;
        let bytes = doc.bytes();
        // Not UTF-8 (a mirror edit carries a `String`): left alone, as no copy could equal it.
        let text = std::str::from_utf8(bytes.get(c.start..c.end)?).ok()?;
        let group: Vec<&Live> = live
            .iter()
            .filter(|l| l.i == cur || self.mirrors(l.i, c.n))
            .collect();
        if group.len() > MAX_MIRRORS + 1 {
            return None;
        }
        let mut others: Vec<&Live> = group.iter().copied().filter(|l| l.i != cur).collect();
        others.retain(|l| l.start >= c.end || l.end <= c.start);
        others.retain(|l| bytes.get(l.start..l.end) != Some(text.as_bytes()));
        others.sort_by_key(|l| (l.start, l.end));
        let mut edits: MirrorEdits = Vec::new();
        let mut edited: Vec<usize> = Vec::new();
        for l in others {
            if edits.last().is_some_and(|&(_, e, _)| l.start < e.0) {
                continue; // overlaps the one before: two mirrors cannot both be set
            }
            edits.push((BytePos(l.start), BytePos(l.end), text.to_string()));
            edited.push(l.i);
        }
        if edits.is_empty() {
            return None;
        }
        // Where each occurrence is after the copy (#2441): touching ones (`${1:a}$1$1`) share an offset
        // whose anchors no bias keeps apart through both the typing and the copy, so they are made again
        // there. One the copy cuts into (a mirror inside another) is left to its anchors.
        let delta =
            |(s, e, t): &(BytePos, BytePos, String)| t.len() as isize - (e.0 - s.0) as isize;
        let shift = |k: usize| -> isize { edits[..k].iter().map(delta).sum() };
        let at = |o: usize, d: isize| o.checked_add_signed(d);
        let mut places: Vec<(usize, usize, usize)> = group
            .iter()
            .filter_map(|l| {
                if let Some(k) = edited.iter().position(|&i| i == l.i) {
                    let s = at(l.start, shift(k))?;
                    return Some((l.i, s, s + text.len()));
                }
                let crosses = edits.iter().any(|(s, e, _)| {
                    let (s, e) = (s.0, e.0);
                    s.max(l.start) < e.min(l.end)
                        || (l.start == l.end && s < l.start && l.start < e)
                        || (s == e && l.start < s && s < l.end)
                });
                if crosses {
                    return None;
                }
                // The edits wholly before it: an empty one at its start is before it when it holds text.
                let k = edits
                    .iter()
                    .take_while(|(s, e, _)| e.0 <= l.start && (s.0 < l.start || l.start < l.end))
                    .count();
                let s = at(l.start, shift(k))?;
                Some((l.i, s, s + (l.end - l.start)))
            })
            .collect();
        // Another tabstop with an edge where a copy starts or ends (an empty one between touching
        // occurrences, `${1:a}${2}$1`) is placed by its order in the snippet too: no bias keeps it right
        // through both the typing and the copy either.
        let cuts: Vec<(usize, usize, usize, usize)> = edits
            .iter()
            .zip(&edited)
            .map(|((s, e, _), &m)| (s.0, e.0, text.len(), m))
            .collect();
        let touches = |o: usize| cuts.iter().any(|&(s, e, _, _)| o == s || o == e);
        for l in live.iter().filter(|l| !group.iter().any(|g| g.i == l.i)) {
            if !touches(l.start) && !touches(l.end) {
                continue;
            }
            if let (Some(s), Some(e)) = (moved(&cuts, l.start, l.i), moved(&cuts, l.end, l.i)) {
                places.push((l.i, s, e.max(s)));
            }
        }
        places.sort_unstable();
        let k = edits
            .iter()
            .take_while(|(s, e, _)| e.0 <= cursor && s.0 < cursor)
            .count();
        let cursor = at(cursor, shift(k))?;
        Some((edits, Settle { places, cursor }))
    }

    /// Make the tabstops again where [`SnippetSession::mirror_sync`] said they are once its edits applied
    /// (the occurrences of the current number, and the tabstops touching a copy), with the biases a jump
    /// gives them. Called only when the edits applied.
    pub(crate) fn settle(&mut self, doc: &mut DocumentMut<'_>, settle: Settle) {
        let (Some(dest), Some(n)) = (self.current_stop, self.current) else {
            return;
        };
        let len = doc.bytes().len();
        if settle.places.iter().any(|&(_, _, e)| e > len) {
            return;
        }
        self.place_all(doc, dest, n, &settle.places);
    }

    /// The ranges nvim highlights (`SnippetTabstop`, the current one `SnippetTabstopActive`, #2359): every
    /// tabstop whose text is still there and covers some. They come sorted and merged (disjoint, none
    /// touching), so a painted cell finds its range by binary search whatever the number of tabstops.
    pub(crate) fn highlights(&self, doc: &Document) -> Vec<(usize, usize)> {
        let mut ranges: Vec<(usize, usize)> = self
            .live(doc)
            .iter()
            .filter(|l| l.start < l.end)
            .map(|l| (l.start, l.end))
            .collect();
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
        for (s, e) in ranges {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        merged
    }

    /// The range of the tabstop jumped to last, now: a [`Landing::Select`] re-read after the caller left
    /// Insert to select it (leaving Insert may edit the text).
    pub(crate) fn current_range(&self, doc: &Document) -> Option<(usize, usize)> {
        let st = self.stops.get(self.current_stop?)?;
        let [s, e] = st.ids.map(|a| doc.resolve_anchor(a));
        let (s, e) = (s?.offset.0, e?.offset.0);
        Some((s, e.max(s)))
    }

    /// Whether the session still holds after the last key, given the focused buffer, its mode and cursor
    /// (nvim's `CursorMoved`/`ModeChanged`/`BufLeave`/`TextChanged` handlers). `one_shot` is an `i_CTRL-O`
    /// command in flight, whose Normal mode does not end the session (nvim's `niI` is not `n`).
    pub(crate) fn holds(&self, ws: &Workspace, one_shot: bool) -> bool {
        if ws.focused_buffer() != self.doc {
            return false;
        }
        let pane = ws.focused();
        let doc = pane.doc;
        let Some((rs, re)) = self.region(doc) else {
            return false;
        };
        if rs >= re {
            return false;
        }
        match pane.view.mode() {
            Mode::Normal => one_shot,
            Mode::Insert | Mode::Select { .. } => {
                let c = pane.view.cursor().0;
                (rs..=re).contains(&c)
                    && self
                        .live(doc)
                        .iter()
                        .any(|l| l.n > 0 && (l.start..=l.end).contains(&c))
            }
            _ => true,
        }
    }

    /// End the session: drop its anchors (the whole [`SNIPPET`] namespace of its buffer, when the buffer
    /// is still live).
    pub(crate) fn end(self, ws: &mut Workspace) {
        if let Some(mut doc) = ws.document_mut(self.doc) {
            doc.clear_anchors(SNIPPET);
        }
    }
}

/// Where an edge at `o` of stop `i` is once the mirror copies `cuts` (`(start, end, new length, stop
/// index)`, sorted and disjoint) apply, `None` inside one. An edge where a copy ends moves past it; one
/// where a copy starts stays before it unless the stop comes after that occurrence in snippet order: after
/// an empty one it moves past the copy, inside a non-empty one it is cut (`None`).
fn moved(cuts: &[(usize, usize, usize, usize)], o: usize, i: usize) -> Option<usize> {
    let mut d = 0isize;
    for &(s, e, len, m) in cuts {
        let delta = len as isize - (e - s) as isize;
        if o > e || (o == e && (s < e || i > m)) {
            d += delta;
        } else if s < o && o < e || (o == s && s < e && i > m) {
            return None;
        }
    }
    o.checked_add_signed(d)
}

/// Where the occurrences of the current number end, for the biases of their edges and of the edges
/// that touch them.
struct Touch {
    /// The ends of the non-empty occurrences, sorted.
    ends: Vec<usize>,
    /// The empty occurrences by place, then by stop index (the stops are in snippet order, an enclosing
    /// one before what it holds).
    empties: Vec<(usize, usize)>,
}

impl Touch {
    /// Over the occurrences `(stop index, start, end)`.
    fn new(group: impl Iterator<Item = (usize, usize, usize)>) -> Touch {
        let (mut ends, mut empties) = (Vec::new(), Vec::new());
        for (i, s, e) in group {
            if s < e {
                ends.push(e);
            } else {
                empties.push((s, i));
            }
        }
        ends.sort_unstable();
        empties.sort_unstable();
        Touch { ends, empties }
    }

    /// The first stop with an empty occurrence at `at`.
    fn first_empty(&self, at: usize) -> Option<usize> {
        let k = self.empties.partition_point(|&(p, _)| p < at);
        self.empties
            .get(k)
            .filter(|&&(p, _)| p == at)
            .map(|&(_, i)| i)
    }

    /// Whether stop `i` comes after an empty occurrence at `at`: an edge of it there then moves past the
    /// text typed or copied into that occurrence (#2442).
    fn after_empty(&self, at: usize, i: usize) -> bool {
        self.first_empty(at).is_some_and(|first| first < i)
    }

    /// The bias of an edge of occurrence `i` at `start..end` (`end_edge`: its end), the current one being
    /// `dest`. Each grows from both ends, as nvim's, except where an occurrence starts at the end of one
    /// before it (adjacent mirrors, `${1:a}$1$1`): its start moves past the text typed at that end, which
    /// belongs to the one before (#2441).
    fn bias(&self, i: usize, dest: usize, start: usize, end: usize, end_edge: bool) -> Bias {
        if end_edge {
            return Bias::After;
        }
        let follows = self.ends.binary_search(&start).is_ok()
            || self
                .first_empty(start)
                .is_some_and(|first| start < end || first < i);
        if i != dest && follows {
            Bias::After
        } else {
            Bias::Before
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::snippet::{expand, Env};
    use ruse_core::{Edit, EditList, Transaction, TransactionOrigin};

    /// A document holding `pre` + the expansion of `body` + `post`, and a session over it.
    fn setup(pre: &str, body: &str, post: &str) -> (Document, SnippetSession) {
        let e = expand(body, &Env::default());
        let text = format!("{pre}{}{post}", e.text);
        let mut doc = Document::new(DocumentId::FIRST, text);
        let id = DocumentId::FIRST;
        let s = SnippetSession::start(
            &mut DocumentMut::from(&mut doc),
            id,
            pre.len(),
            e.text.len(),
            &e.tabstops,
        )
        .expect("a numbered tabstop");
        (doc, s)
    }

    /// Replace `at..at + del` with `ins` in `doc`, as one transaction.
    fn edit(doc: &mut Document, at: usize, del: usize, ins: &str) {
        let edits = EditList::new(vec![Edit::replace(BytePos(at), del, ins.as_bytes())]).unwrap();
        let txn = Transaction::new(doc.revision(), edits, TransactionOrigin::UserInput);
        doc.apply(txn).expect("applies");
    }

    /// nvim v0.13.0 (`vim.snippet.expand('f(${1:a}, ${2:b})$0')` after `x`): the first jump selects `a`,
    /// `<Tab>` selects `b`, the next lands in Insert after `)` and ends the session; `<S-Tab>` from `b`
    /// goes back to `a`, and from `a` goes nowhere.
    #[test]
    fn tab_visits_the_placeholders_in_order_then_the_final_tabstop() {
        let (mut doc, mut s) = setup("x", "f(${1:a}, ${2:b})$0", "");
        assert_eq!(doc.anchor_count_in(SNIPPET), s.anchor_count());
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            None,
            "no jump back before the first"
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 3, end: 4 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            None,
            "`$1` is the first"
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 6, end: 7 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            Some(Landing::Select { start: 3, end: 4 })
        );
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Final { at: 8 })
        );
        assert_eq!(doc.anchor_count_in(SNIPPET), s.anchor_count(), "no leak");
    }

    /// The final tabstop is the snippet's end when the body has no `$0`, and an empty tabstop is an Insert
    /// landing (nvim: `f($1, $2)` stays in Insert at each).
    #[test]
    fn an_empty_tabstop_is_inserted_at_and_the_end_is_the_implicit_final() {
        let (mut doc, mut s) = setup("", "f($1, $2)", " tail");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 2 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 4 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Final { at: 5 })
        );
    }

    /// Tabstops go by number, not by place (nvim: `${2:b} ${1:a}` selects `a`, then `b`); a number seen
    /// twice lands on its first occurrence.
    #[test]
    fn jumps_go_by_number_and_land_on_the_first_occurrence() {
        let (mut doc, mut s) = setup("", "${2:b} ${1:a} $2", "");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 2, end: 3 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 0, end: 1 })
        );
    }

    /// Typing over the selected placeholder keeps the text in it, and the later tabstops follow (nvim:
    /// `zz` over `a`, `<Tab>` selects `b`, `yy`, `<Tab>` ends after `)`).
    #[test]
    fn typed_text_stays_in_the_current_tabstop() {
        let (mut doc, mut s) = setup("x", "f(${1:a}, ${2:b})$0", "");
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        edit(&mut doc, 3, 1, "z");
        edit(&mut doc, 4, 0, "z");
        assert_eq!(doc.bytes(), b"xf(zz, b)");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 7, end: 8 })
        );
        edit(&mut doc, 7, 1, "yy");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            Some(Landing::Select { start: 3, end: 5 }),
            "`$1` holds what was typed in it"
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 7, end: 9 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Final { at: 10 })
        );
    }

    /// Adjacent tabstops: typing at the end of the current one does not widen the next, and typing at the
    /// start of the current one does not widen the one before.
    #[test]
    fn an_adjacent_tabstop_does_not_take_typed_text() {
        let (mut doc, mut s) = setup("", "${1:a}${2:b}$3", "");
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        edit(&mut doc, 1, 0, "A");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 2, end: 3 })
        );
        edit(&mut doc, 2, 0, "B");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 4 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            Some(Landing::Select { start: 2, end: 4 })
        );
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            Some(Landing::Select { start: 0, end: 2 })
        );
    }

    /// #2442, nvim v0.13.0 (`vim.snippet.expand('${1}${2:x}')`, keys one at a time): `a` typed into the
    /// empty `$1` stays out of `$2`, so `<Tab>` selects `x` alone and `q` gives `aq`; `<S-Tab>` selects
    /// `a` again (`z` gives `zq`). A tabstop enclosing the empty one keeps the typed text (`${2:${1}x}`).
    #[test]
    fn text_typed_into_an_empty_tabstop_stays_out_of_the_next() {
        let (mut doc, mut s) = setup("", "${1}${2:x}", "");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 0 })
        );
        edit(&mut doc, 0, 0, "a");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 1, end: 2 })
        );
        edit(&mut doc, 1, 1, "q");
        assert_eq!(doc.bytes(), b"aq");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Prev),
            Some(Landing::Select { start: 0, end: 1 })
        );

        let (mut doc, mut s) = setup("", "${2:${1}x}", "");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 0 })
        );
        edit(&mut doc, 0, 0, "a");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 0, end: 2 })
        );
    }

    /// A tabstop nested in a placeholder is visited in turn, and skipped once the placeholder holding it is
    /// typed over.
    #[test]
    fn a_nested_tabstop_is_skipped_once_its_placeholder_is_replaced() {
        let (mut doc, mut s) = setup("", "${1:a ${2:b} c}$3", "");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 0, end: 5 })
        );
        edit(&mut doc, 0, 5, "q");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Insert { at: 1 })
        );
        let (mut doc, mut s) = setup("", "${1:a ${2:b} c}$3", "");
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 2, end: 3 }),
            "kept, it lands on `b`"
        );
    }

    /// A choice selects the option it shows (nvim inserts none and offers them in a menu: a deviation).
    #[test]
    fn a_choice_selects_its_option() {
        let (mut doc, mut s) = setup("", "${1|pub,priv|} fn", "");
        assert_eq!(
            s.jump(&mut DocumentMut::from(&mut doc), Dir::Next),
            Some(Landing::Select { start: 0, end: 3 })
        );
    }

    /// #2359: the mirror edits set every other occurrence of the current number to its text, and skip a
    /// transform (its text is not computed) and a mirror inside the current tabstop (copying it there would
    /// grow it on every key).
    #[test]
    fn mirror_edits_copy_the_current_text_to_the_other_occurrences() {
        let (mut doc, mut s) = setup("", "${1:a} ${1/x/y/} $1", "");
        assert_eq!(doc.bytes(), b"a  a");
        assert!(s.mirror_edits(&doc).is_empty(), "before a jump: no current");
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        assert!(s.mirror_edits(&doc).is_empty(), "already equal");
        edit(&mut doc, 0, 1, "bc");
        assert_eq!(
            s.mirror_edits(&doc),
            [(BytePos(4), BytePos(5), "bc".to_string())]
        );
        let (mut doc, mut s) = setup("", "${1:a$1}", "");
        assert_eq!(doc.bytes(), b"aa");
        s.jump(&mut DocumentMut::from(&mut doc), Dir::Next);
        edit(&mut doc, 2, 0, "z");
        assert!(s.mirror_edits(&doc).is_empty(), "the mirror is inside it");
    }

    /// The highlights come sorted and merged, a nested tabstop inside its placeholder's range.
    #[test]
    fn highlights_are_sorted_and_merged() {
        let (doc, s) = setup("", "${2:b} ${1:a ${3:c}} $2", "");
        assert_eq!(doc.bytes(), b"b a c b");
        assert_eq!(s.highlights(&doc), [(0, 1), (2, 5), (6, 7)]);
    }

    /// A body with only `$0` (or none) starts no session, and makes no anchor.
    #[test]
    fn no_numbered_tabstop_no_session() {
        let e = expand("foo$0bar", &Env::default());
        let mut doc = Document::new(DocumentId::FIRST, e.text.clone());
        let none = SnippetSession::start(
            &mut DocumentMut::from(&mut doc),
            DocumentId::FIRST,
            0,
            6,
            &e.tabstops,
        );
        assert!(none.is_none());
        assert_eq!(doc.anchor_count_in(SNIPPET), 0);
    }
}
