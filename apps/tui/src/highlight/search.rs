//! Search-match spans cached per buffer, revision, viewport, pattern and case options.

use ruse_core::{DocumentId, Magic, Regex, RegexOptions, Revision};

use crate::observe::cache::{vec_bytes, CacheStats, Counters};

/// The compile options as a comparable key (`RegexOptions` has no `PartialEq`).
type OptsKey = (Magic, bool, bool);

fn opts_key(o: RegexOptions) -> OptsKey {
    (o.magic, o.ignore_case, o.smart_case)
}

/// What the cached spans were computed for: the buffer (`None` for a single-buffer caller), revision,
/// visible range, pattern and options.
type SpansKey = (
    Option<DocumentId>,
    Revision,
    std::ops::Range<usize>,
    String,
    OptsKey,
);

/// Cached hlsearch / incsearch match spans for the focused pane (F-009 #1). Same shape as
/// [`CachedHighlight`](super::CachedHighlight): keyed on `(revision, viewport, pattern, options)`, so an
/// unchanged frame — cursor motion, a mode switch — does no work, and a scroll or a new revision
/// recomputes only the VISIBLE byte range rather than re-running a full-buffer regex every frame. The
/// Vim regex is compiled only when the pattern changes (incsearch re-types the pattern each keystroke;
/// hlsearch holds it fixed). The key includes the buffer: revisions count per document, so two buffers
/// share revision numbers (#687). The options are the view's `'ignorecase'` / `'smartcase'`, the ones the
/// search itself compiles with, so the highlight paints what `n` lands on (#824). Inventory row C2
/// (query-and-snapshot.md §8): the key names every input the spans read.
#[derive(Default)]
pub struct CachedSearch {
    key: Option<SpansKey>,
    compiled: Option<(String, OptsKey, Regex)>,
    spans: Vec<(usize, usize)>,
    /// Hits: a lookup at the same key. Misses: the spans searched again. Rebuilds: a regex compile.
    counts: Counters,
}

impl CachedSearch {
    /// [`CachedSearch::spans_in`] for a single-buffer caller (benches, tests), case-sensitive.
    pub fn spans(
        &mut self,
        rev: Revision,
        bytes: &[u8],
        visible: std::ops::Range<usize>,
        pattern: &str,
    ) -> &[(usize, usize)] {
        self.spans_keyed(None, rev, bytes, visible, pattern, RegexOptions::default())
    }

    /// Match spans of `pattern`, compiled with `opts`, within the `visible` byte range of buffer `doc`'s
    /// `bytes` at `rev`. Empty on an unmatchable pattern (highlighting is best-effort). Spans are in absolute
    /// buffer byte offsets.
    pub fn spans_in(
        &mut self,
        doc: DocumentId,
        rev: Revision,
        bytes: &[u8],
        visible: std::ops::Range<usize>,
        pattern: &str,
        opts: RegexOptions,
    ) -> &[(usize, usize)] {
        self.spans_keyed(Some(doc), rev, bytes, visible, pattern, opts)
    }

    /// [`CachedSearch::spans_in`] keyed on `doc`, or on no buffer for a single-buffer caller.
    fn spans_keyed(
        &mut self,
        doc: Option<DocumentId>,
        rev: Revision,
        bytes: &[u8],
        visible: std::ops::Range<usize>,
        pattern: &str,
        opts: RegexOptions,
    ) -> &[(usize, usize)] {
        let ok = opts_key(opts);
        if self.key.as_ref().is_some_and(|(d, r, v, p, o)| {
            *d == doc && *r == rev && *v == visible && p == pattern && *o == ok
        }) {
            self.counts.hit();
            return &self.spans;
        }
        self.counts.miss();
        // Recompile only when the pattern or its options changed (a scroll or an edit keeps the same regex).
        if self
            .compiled
            .as_ref()
            .is_none_or(|(p, o, _)| p != pattern || *o != ok)
        {
            self.counts.rebuild();
            self.compiled = Regex::compile(pattern, opts)
                .ok()
                .map(|re| (pattern.to_string(), ok, re));
        }
        self.spans.clear();
        let vis = visible.start.min(bytes.len())..visible.end.min(bytes.len());
        if let Some((_, _, re)) = &self.compiled {
            // The viewport range is line-aligned (see `nth_line_start`), so a match on any visible line
            // is fully inside it — searching the slice and offsetting is complete for what render paints.
            // A byte that is not UTF-8 is one char to the pattern (#1243).
            let hay = ruse_core::pattern::Hay::new(&bytes[vis.clone()]);
            for m in re.find_all(hay.as_str()) {
                let m = hay.to_buf_match(m);
                self.spans
                    .push((vis.start + m.start.0, vis.start + m.end.0));
            }
        }
        self.key = Some((doc, rev, visible, pattern.to_string(), ok));
        &self.spans
    }

    /// What this cache holds and how its lookups went: one entry, its spans and its pattern (the compiled
    /// regex's memory is not exposed).
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let pattern = self.key.as_ref().map_or(0, |k| k.3.capacity());
        CacheStats::one(vec_bytes(&self.spans) + pattern, self.counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_search_matches_and_bounds_to_viewport() {
        let mut s = CachedSearch::default();
        let bytes = b"a b a";
        // Full range: every match (Vim-magic regex).
        assert_eq!(
            s.spans(Revision(0), bytes, 0..bytes.len(), "a"),
            &[(0, 1), (4, 5)]
        );
        // Magic quantifier, not literal.
        assert_eq!(
            s.spans(Revision(1), b"aa b aaa", 0..8, "a\\+"),
            &[(0, 2), (5, 8)]
        );
        // An unrepresentable/invalid pattern highlights nothing (never errors).
        assert!(s.spans(Revision(2), b"abc", 0..3, "\\1").is_empty());
        // Viewport bound: the first line's match is excluded when only the second line is visible.
        let two = b"a\na\n";
        assert_eq!(s.spans(Revision(3), two, 2..4, "a"), &[(2, 3)]);
    }

    /// Regression (issue #514): an empty-matching search pattern used to spin `find_all` forever inside
    /// hlsearch highlighting, hanging the editor on `/a*`, `/$`, `/.*`, `/x*`, or an empty `/`. This drives
    /// the real `CachedSearch::spans` path — it would NOT return if the bug regressed. Spans are the
    /// nvim v0.12.4-faithful zero-width behavior (no trailing empty match at end-of-line for an unanchored
    /// pattern; a lone anchored `$` match at EOL is kept).
    #[test]
    fn cached_search_empty_matching_pattern_terminates() {
        let mut s = CachedSearch::default();
        // `a*` on "aax": only the "aa" run (no empty span after it, none at EOL).
        assert_eq!(s.spans(Revision(0), b"aax", 0..3, "a*"), &[(0, 2)]);
        // `x*` on "abc": a zero-width match before each char, but NOT at end-of-line.
        assert_eq!(
            s.spans(Revision(1), b"abc", 0..3, "x*"),
            &[(0, 0), (1, 1), (2, 2)]
        );
        // `$` on "abc": the lone anchored empty match at EOL is kept.
        assert_eq!(s.spans(Revision(2), b"abc", 0..3, "$"), &[(3, 3)]);
        // Empty pattern / empty buffer: the sole zero-width match is kept.
        assert_eq!(s.spans(Revision(3), b"", 0..0, "x*"), &[(0, 0)]);
    }

    #[test]
    fn cached_search_reuses_on_unchanged_key() {
        // Same (revision, viewport, pattern) but different bytes → a cache hit returns the stale spans.
        let mut s = CachedSearch::default();
        let n = s.spans(Revision(0), b"a a", 0..3, "a").len();
        let stale = s.spans(Revision(0), b"zzzzz", 0..3, "a").len();
        assert_eq!(stale, n, "an unchanged key does not re-search");
    }

    #[test]
    fn cached_search_compiles_with_the_case_options_and_keys_on_them() {
        // The options are part of the key (#824): the same revision, viewport and pattern under other
        // options recompiles and re-searches.
        let mut s = CachedSearch::default();
        let bytes = b"foo Foo";
        let ic = |smart_case| RegexOptions {
            ignore_case: true,
            smart_case,
            ..RegexOptions::default()
        };
        let mut at = |o| {
            s.spans_keyed(None, Revision(0), bytes, 0..7, "foo", o)
                .to_vec()
        };
        assert_eq!(at(RegexOptions::default()), [(0, 3)]);
        assert_eq!(at(ic(true)), [(0, 3), (4, 7)]);
        assert_eq!(at(RegexOptions::default()), [(0, 3)]);
        // Smartcase: an uppercase letter makes it case-sensitive again.
        assert_eq!(
            s.spans_keyed(None, Revision(0), bytes, 0..7, "Foo", ic(true)),
            &[(4, 7)]
        );
        assert_eq!(
            s.spans_keyed(None, Revision(0), bytes, 0..7, "Foo", ic(false)),
            &[(0, 3), (4, 7)]
        );
    }
}
