//! The incremental reparse cache: a [`Highlight`] kept across revisions, with the edit derived by diffing.

use std::sync::Arc;

use ruse_core::Revision;
use tree_sitter::{InputEdit, Parser, Point, Tree};

use crate::observe::cache::{vec_bytes, CacheStats, Counters};

use super::markdown::markdown_decorations;
use super::{Highlight, Span, VirtLine, IMAGE_PLACEHOLDER_ROWS};

/// A [`Highlight`] that reparses only when the document revision changes (D-042 win A), and does so
/// INCREMENTALLY: it keeps the previous parse tree and the text it was parsed from (a shared handle on
/// that revision's bytes, not a copy: RFC-0039 R3), computes the `InputEdit` between old and new bytes,
/// and lets tree-sitter reuse unchanged subtrees.
///
/// [`Revision`] is a sound cache key: every buffer mutation (apply/undo/redo) strictly advances it, and
/// nothing else changes the bytes (INV-TXN). So on an unchanged revision — cursor motion, mode changes,
/// scrolling — no work is done at all. The spans' key names every input they read (CACHE-002): the
/// revision, the image-block height and the visible ranges (inventory row C1, query-and-snapshot.md §8).
pub struct CachedHighlight {
    hl: Highlight,
    /// Markdown uses a tree WALK ([`markdown_decorations`]) instead of the generic highlights query — the
    /// parser is still `hl.parser` (the block grammar), but span production branches on this (F-031).
    markdown: bool,
    /// Org uses a hand-rolled LINE scanner ([`crate::syntax::highlight::org`]) and never touches the tree-sitter tree (F-031
    /// slice 4). Mutually exclusive with `markdown`.
    org: bool,
    /// The tree-sitter-md INLINE grammar parser (F-031 slice 1b). The block grammar leaves heading /
    /// paragraph text as opaque `inline` nodes; this re-parses each such node's bytes to recover
    /// emphasis / strong / code-span / link structure. `Some` only when `markdown`.
    inline: Option<Parser>,
    /// The virtual-line blocks (image placeholders) for the current frame, refreshed by [`Self::recompute`]
    /// alongside `spans`. Empty for non-Markdown highlighters (F-031 slice 3a).
    virt_lines: Vec<VirtLine>,
    /// The display height (rows) an image block reserves — tall on a graphics-capable terminal (room for
    /// real pixels), short otherwise (just the alt placeholder). Set by [`Self::set_image_rows`] from the
    /// pinned graphics capability (F-031 slice 3b-2b); defaults to the placeholder height. Part of the
    /// spans' key.
    image_rows: u16,
    rev: Option<Revision>,
    /// The `(revision, image rows, visible ranges)` the cached spans were computed for. Spans are
    /// recomputed when ANY changes — a new edit (revision), a new block height, or a scroll (visible
    /// ranges) — since the query is bounded to the viewports. The ranges are disjoint and sorted: the
    /// panes on one buffer, merged where they overlap or touch (#1003).
    key: Option<SpansKey>,
    tree: Option<Tree>,
    /// The text of the last parse, kept so the next edit's `InputEdit` can be derived by diffing. A
    /// shared handle on the document's bytes at that revision: it pins one older revision between an edit
    /// and the next refresh, and costs no copy.
    src: Arc<Vec<u8>>,
    spans: Vec<Span>,
    /// Hits: a refresh at the same key. Misses: the spans recomputed. Rebuilds: a reparse.
    counts: Counters,
}

/// The inputs the cached spans were computed from: revision, image-block rows and visible ranges.
type SpansKey = (Revision, u16, Vec<std::ops::Range<usize>>);

impl CachedHighlight {
    /// A cached highlighter for the file extension `ext`, or `None` if unsupported.
    pub fn for_ext(ext: &str) -> Option<CachedHighlight> {
        let markdown = matches!(ext, "md" | "markdown");
        // Build the inline parser once, alongside the block parser, when this is Markdown. If the inline
        // grammar fails to load we simply emit no inline decorations (block-level conceal still works).
        let inline = if markdown {
            let mut p = Parser::new();
            p.set_language(&tree_sitter_md::INLINE_LANGUAGE.into())
                .ok()
                .map(|()| p)
        } else {
            None
        };
        Some(CachedHighlight {
            hl: Highlight::for_ext(ext)?,
            markdown,
            org: matches!(ext, "org" | "orgmode"),
            inline,
            virt_lines: Vec::new(),
            image_rows: IMAGE_PLACEHOLDER_ROWS,
            rev: None,
            key: None,
            tree: None,
            src: Arc::default(),
            spans: Vec::new(),
            counts: Counters::default(),
        })
    }

    /// Drop the cached tree/spans but KEEP the compiled parser + query, so the next `spans` call does a
    /// full from-scratch parse. Used by the `highlight_parse` bench to measure a full reparse WITHOUT
    /// re-paying the one-time query compilation (which a fresh `rust()` would, inflating the number).
    /// Also the right primitive for a future buffer-switch; unused in the bin today.
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.rev = None;
        self.key = None;
        self.tree = None;
        self.src = Arc::default();
        self.spans.clear();
    }

    /// Spans for the `visible` byte range of the document at `rev`. Reuses the cache when neither the
    /// revision nor the viewport changed. The TREE is reparsed only on a revision change (incrementally,
    /// against the previous tree); a scroll re-runs only the viewport-bounded query.
    /// The cached parse tree (current as of the last [`Self::spans`] call — refreshed every render), for
    /// the tree-aware indent engine. `None` before the first parse.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// The cached tree lined up with `src`: when the buffer moved on since the last parse (an edit earlier in
    /// the same frame), a copy edited by the difference, so its nodes sit at `src`'s offsets (the text that
    /// changed is not reparsed). For the Python indenter's string and comment lookups (#1205).
    pub fn tree_matching(&self, src: &[u8]) -> Option<Tree> {
        let mut tree = self.tree.clone()?;
        if self.src.as_slice() != src {
            if let Some(edit) = input_edit(&self.src, src) {
                tree.edit(&edit);
            }
        }
        Some(tree)
    }

    /// [`Self::refresh`] over one range of `src`, for tests and benches that hold bytes, not a document:
    /// the bytes are copied into a shared handle (the frame passes the document's own).
    pub fn spans(&mut self, rev: Revision, src: &[u8], visible: std::ops::Range<usize>) -> &[Span] {
        self.refresh(rev, &Arc::new(src.to_vec()), std::slice::from_ref(&visible));
        &self.spans
    }

    /// Bring the cached spans and blocks up to date for the document at `rev`, whose bytes are `text`,
    /// over the disjoint, sorted byte `ranges` its panes show (#1003): the tree is reparsed only on a
    /// revision change, and the query re-runs only when the ranges, the image-block height or the
    /// revision moved. Each range is queried alone and its spans clipped to it, so a long span of one
    /// range (a block comment) never covers another range's faces. Read the result with
    /// [`Self::current`], which borrows immutably, so several buffers' highlighters can be read together
    /// for one frame.
    pub fn refresh(
        &mut self,
        rev: Revision,
        text: &Arc<Vec<u8>>,
        ranges: &[std::ops::Range<usize>],
    ) {
        self.recompute(rev, text, ranges);
    }

    /// What this highlighter holds and how its refreshes went (inventory row C1). The bytes are the spans
    /// and blocks it keeps; the parse tree's memory is tree-sitter's and not exposed, and the kept text is
    /// the document's own while it is current.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let ranges = self.key.as_ref().map_or(0, |(_, _, r)| vec_bytes(r));
        CacheStats::one(
            vec_bytes(&self.spans) + vec_bytes(&self.virt_lines) + ranges,
            self.counts,
        )
    }

    /// The key of the cached spans, `(revision, image rows, ranges)`, for the differential test.
    #[cfg(test)]
    pub(crate) fn key(&self) -> Option<&SpansKey> {
        self.key.as_ref()
    }

    /// The spans and blocks of the last [`Self::refresh`].
    #[must_use]
    pub fn current(&self) -> (&[Span], &[VirtLine]) {
        (&self.spans, &self.virt_lines)
    }

    /// Whether this language can put image blocks below lines (Markdown and Org): the frame's second
    /// scroll pass is only for those (#820).
    #[must_use]
    pub fn has_blocks(&self) -> bool {
        self.markdown || self.org
    }

    /// Set the reserved display height for image blocks (F-031 slice 3b-2b). A graphics-capable terminal
    /// wants room for real pixels; a plain one only needs the short alt placeholder. The height is part of
    /// the spans' key, so the next refresh re-emits blocks at a new one.
    pub fn set_image_rows(&mut self, rows: u16) {
        self.image_rows = rows.max(1);
    }

    /// Spans PLUS the virtual-line blocks (F-031 slice 3a: Markdown image placeholders) for the same
    /// frame — both borrow `self` immutably, so the caller holds them together across one `render`.
    pub fn spans_and_virt(
        &mut self,
        rev: Revision,
        src: &[u8],
        visible: std::ops::Range<usize>,
    ) -> (&[Span], &[VirtLine]) {
        self.refresh(rev, &Arc::new(src.to_vec()), std::slice::from_ref(&visible));
        self.current()
    }

    /// Reparse (incrementally) if needed and refresh the cached spans + virt_lines for `(rev, ranges)`.
    fn recompute(&mut self, rev: Revision, text: &Arc<Vec<u8>>, ranges: &[std::ops::Range<usize>]) {
        let rows = self.image_rows;
        if self
            .key
            .as_ref()
            .is_some_and(|(r, h, k)| *r == rev && *h == rows && k.as_slice() == ranges)
        {
            self.counts.hit();
            return;
        }
        self.counts.miss();
        let src = text.as_slice();
        self.spans.clear();
        self.virt_lines.clear();
        // Org is a pure line scanner — no tree-sitter parse (F-031 slice 4). Short-circuit before the tree.
        if self.org {
            for visible in ranges {
                let (spans, virt) =
                    crate::syntax::highlight::org::decorations(src, visible, self.image_rows);
                push_clipped(&mut self.spans, spans, visible);
                self.virt_lines.extend(virt);
            }
            self.key = Some((rev, rows, ranges.to_vec()));
            return;
        }
        if self.rev != Some(rev) {
            // Edit the old tree to match the new bytes so the parse reuses unchanged subtrees. No old
            // tree (first parse) or no diff means a full parse.
            if let Some(tree) = self.tree.as_mut() {
                if let Some(edit) = input_edit(&self.src, src) {
                    tree.edit(&edit);
                }
            }
            let had_tree = self.tree.is_some() || self.rev.is_none();
            self.counts.rebuild();
            self.tree = self.hl.parser.parse(src, self.tree.as_ref());
            // No tree means no highlighting until a parse succeeds again: logged when it starts.
            if self.tree.is_none() && had_tree {
                crate::observe::log::degrade("syntax", "parse_failed", "");
            }
            self.src = Arc::clone(text);
            self.rev = Some(rev);
        }
        for visible in ranges {
            let (spans, virt) = match &self.tree {
                Some(tree) if self.markdown => {
                    let mut virt = Vec::new();
                    let spans = markdown_decorations(
                        tree,
                        src,
                        self.inline.as_mut(),
                        visible,
                        &mut virt,
                        self.image_rows,
                    );
                    (spans, virt)
                }
                Some(tree) => (
                    self.hl.spans_with_injections(tree, src, visible.clone()),
                    Vec::new(),
                ),
                None => (Vec::new(), Vec::new()),
            };
            push_clipped(&mut self.spans, spans, visible);
            // A Markdown image is reported by every range its paragraph meets, so a paragraph that spans
            // two windows' ranges reports its images twice (#2097): keep a block an earlier range
            // reported once. Within one range every block stays (two equal images on one line).
            let earlier = self.virt_lines.len();
            for v in virt {
                if !self.virt_lines[..earlier].contains(&v) {
                    self.virt_lines.push(v);
                }
            }
        }
        self.key = Some((rev, rows, ranges.to_vec()));
    }
}

/// Append `spans`, the query result of `range`, to `out`, each clipped to the range and dropped when it
/// falls outside it (#1003). With several ranges this keeps their spans disjoint, so a long span of one
/// (a block comment) never covers another's specific faces in the last-wins flatten, and the order
/// within a range (longest first) still decides. With one it changes no face in view, and bounds the
/// face map to the view even under a span that starts far above it (#2089). The ranges start and end
/// at line starts, so no conceal marker (all within a line) is cut.
pub(super) fn push_clipped(out: &mut Vec<Span>, spans: Vec<Span>, range: &std::ops::Range<usize>) {
    out.extend(spans.into_iter().filter_map(|mut s| {
        if s.start == s.end {
            return (range.start <= s.start && s.start <= range.end).then_some(s);
        }
        s.start = s.start.max(range.start);
        s.end = s.end.min(range.end);
        (s.start < s.end).then_some(s)
    }));
}

/// The `InputEdit` transforming `old` into `new`, found by trimming the common prefix and suffix so the
/// edit span is minimal. `None` when the bytes are identical (nothing to edit). Columns are byte offsets
/// within the line, which is what tree-sitter's UTF-8 `Point` expects.
fn input_edit(old: &[u8], new: &[u8]) -> Option<InputEdit> {
    if old == new {
        return None;
    }
    let max = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < max && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < max - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let start_byte = prefix;
    let old_end_byte = old.len() - suffix;
    let new_end_byte = new.len() - suffix;
    Some(InputEdit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start_position: point_at(old, start_byte),
        old_end_position: point_at(old, old_end_byte),
        new_end_position: point_at(new, new_end_byte),
    })
}

/// The tree-sitter `Point` (row, byte-column) of `byte` in `src`, over the shared `ruse_core::text::pos`
/// line math (tree-sitter columns are byte offsets within the line).
fn point_at(src: &[u8], byte: usize) -> Point {
    Point {
        row: ruse_core::text::pos::line_of(src, ruse_core::BytePos(byte)),
        column: byte.min(src.len())
            - ruse_core::text::pos::line_start(src, ruse_core::BytePos(byte)).0,
    }
}
