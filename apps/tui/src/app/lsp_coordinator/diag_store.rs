//! The stored diagnostics of every buffer, pinned to its document by anchors so they follow edits (#778,
//! RFC-0039 slice 4, INV-ANCHOR).
//!
//! A set is accepted at `Current` (D-080 `Exact` at ingest, `diagnostics.rs`) and anchored then, in the
//! document's anchor store, as manual folds are (`folds/anchored.rs`): each diagnostic's start with
//! [`Bias::After`] (text typed at it goes before it, so it moves right) and its end with [`Bias::Before`]
//! (text typed at it does not widen it). After an edit, [`DiagStore::follow`] reads every diagnostic's range
//! back from its anchors, so the underline, the `[E:n W:n]` count, `:diagnostics` and a code action's
//! context name the text the server meant, not the bytes that now stand where it was.
//!
//! **Dropped.** A diagnostic whose whole (non-empty) range was deleted or replaced is dropped: the text it
//! described is gone, and the server's next publish says what holds for the new text. A point (an empty
//! range) is anchored over one character, as nvim widens it to one column and clamps the column to the
//! line's last character (`vim/diagnostic/_store.lua`, `set_position_extmarks`): mid-line, over the character
//! it stands before; at a non-empty line's end, over the line's last character (shown at its end); on an
//! empty line, over the line break. Deleting that character (`x`, `dd`) drops it. Only a point at the end
//! of the text after a line break has nothing to cover: its anchors are [`AnchorPolicy::Invalidate`].
//!
//! **Re-read.** `:e!` replaces the anchor store (RFC-0040 R2, D-081): no anchor survives it. As nvim's
//! `BufRead` handler does, the set is then converted again from the positions the server published, against
//! the new text, and anchored afresh (positions past the end clamp, as a fresh publish's do).

use std::collections::HashMap;

use ruse_core::{
    AnchorId, AnchorPolicy, Bias, BytePos, Document, DocumentId, Resolved, Revision, Workspace,
};

use crate::anchor_ns::DIAGNOSTICS;
use crate::lsp::protocol::Converted;
use crate::lsp::Diag;

/// How a stored diagnostic reads back from its anchors.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A range: dropped when it is empty.
    Range,
    /// A point anchored over one character, shown at the start (`at_end`: at the end) of what remains of
    /// it; dropped when that character is gone.
    Point { at_end: bool },
    /// A point with no character to cover (the end of the text after a line break): dropped when deleted
    /// text surrounds it.
    Bare,
}

/// One stored diagnostic's anchors: its start and end.
#[derive(Clone, Copy)]
struct Live {
    ids: [AnchorId; 2],
    shape: Shape,
}

/// One buffer's diagnostics, their anchors and the publish they came from (`source`: `None` for a set a
/// test stored without a document, which is not followed).
struct Set {
    /// The document revision `diags` were last read back at.
    rev: Option<Revision>,
    diags: Vec<Diag>,
    live: Vec<Live>,
    source: Option<Converted>,
}

/// The diagnostics by buffer, and the buffers whose sets were dropped where their documents could not be
/// reached, whose anchors (namespace [`DIAGNOSTICS`]) are cleared at the next [`DiagStore::follow`].
#[derive(Default)]
pub(super) struct DiagStore {
    sets: HashMap<DocumentId, Set>,
    released: Vec<DocumentId>,
}

/// Every anchor in `doc`'s namespace [`DIAGNOSTICS`] is one of `set`'s, and the other way round (#942):
/// the store holds a document's whole set, so a full republish or a drop clears the namespace.
fn check_count(doc: &Document, set: Option<&Set>) {
    debug_assert_eq!(
        set.map_or(0, |s| s.anchor_ids().len()),
        doc.anchor_count_in(DIAGNOSTICS),
        "the diagnostics namespace holds exactly the store's anchors"
    );
}

/// The end of the character at `at`, if one stands there on its line (not a line break, not the end).
fn char_end(bytes: &[u8], at: usize) -> Option<usize> {
    let b = *bytes.get(at)?;
    if b == b'\n' || b == b'\r' {
        return None;
    }
    let mut end = at + 1;
    while bytes.get(end).is_some_and(|c| c & 0xC0 == 0x80) {
        end += 1;
    }
    Some(end)
}

/// The span a point at `at` is anchored over (see the module doc) and its shape.
fn point_span(bytes: &[u8], at: usize) -> (usize, usize, Shape) {
    if let Some(end) = char_end(bytes, at) {
        return (at, end, Shape::Point { at_end: false });
    }
    // At a line break or the end of the text: where the line's text ends (before a `\r\n`).
    let brk = if bytes.get(at) == Some(&b'\n') && at > 0 && bytes[at - 1] == b'\r' {
        at - 1
    } else {
        at
    };
    let line_start = bytes[..brk]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    if brk > line_start {
        // A non-empty line: its last character.
        let mut last = brk - 1;
        while last > line_start && bytes[last] & 0xC0 == 0x80 {
            last -= 1;
        }
        return (last, brk, Shape::Point { at_end: true });
    }
    match bytes.get(brk) {
        // An empty line: its line break.
        Some(&b) => {
            let n = if b == b'\r' && bytes.get(brk + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            (brk, brk + n, Shape::Point { at_end: false })
        }
        None => (brk, brk, Shape::Bare),
    }
}

/// Anchor `diags` (ranges in `doc`'s current text) in `doc`: the diagnostics clamped into the text, and
/// their anchors. A message is shared, not copied.
fn anchor(doc: &mut Document, diags: &[Diag]) -> (Vec<Diag>, Vec<Live>) {
    let bytes = doc.bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(diags.len());
    let mut shapes = Vec::with_capacity(diags.len());
    let mut specs = Vec::with_capacity(diags.len() * 2);
    for d in diags {
        let start = d.start.min(len);
        let end = d.end.clamp(start, len);
        let (a, b, shape) = if start == end {
            point_span(bytes, start)
        } else {
            (start, end, Shape::Range)
        };
        let policy = if shape == Shape::Bare {
            AnchorPolicy::Invalidate
        } else {
            AnchorPolicy::Clamp
        };
        specs.push((BytePos(a), Bias::After, policy));
        specs.push((BytePos(b), Bias::Before, policy));
        shapes.push(shape);
        let shown = match shape {
            Shape::Point { at_end: true } => b,
            Shape::Point { at_end: false } | Shape::Bare => a,
            Shape::Range => start,
        };
        out.push(Diag {
            start: shown,
            end: if shape == Shape::Range { end } else { shown },
            severity: d.severity,
            message: std::sync::Arc::clone(&d.message),
        });
    }
    let ids = doc.create_anchors_in(DIAGNOSTICS, specs);
    let live = ids
        .as_chunks::<2>()
        .0
        .iter()
        .zip(shapes)
        .map(|(ids, shape)| Live { ids: *ids, shape })
        .collect();
    (out, live)
}

impl Set {
    fn anchor_ids(&self) -> Vec<AnchorId> {
        self.live.iter().flat_map(|l| l.ids).collect()
    }

    /// Read the set back from its anchors in `doc`, which moved since. A set any of whose anchors is gone
    /// was re-read (`:e!`): it is converted again from its source against the new text.
    fn follow(&mut self, doc: &mut Document) {
        self.rev = Some(doc.revision());
        let Some(source) = &self.source else {
            return;
        };
        let resolved: Option<Vec<[Resolved; 2]>> = self
            .live
            .iter()
            .map(|l| {
                let [s, e] = l.ids.map(|a| doc.resolve_anchor(a));
                Some([s?, e?])
            })
            .collect();
        let Some(resolved) = resolved else {
            // Re-read: no anchor of the old text survives (D-081); new ones from the published positions.
            doc.clear_anchors(DIAGNOSTICS);
            let mut conv = source.clone();
            conv.remap(&doc.snapshot());
            (self.diags, self.live) = anchor(doc, conv.diags());
            return;
        };
        let mut gone = Vec::new();
        let mut diags = Vec::with_capacity(self.diags.len());
        let mut live = Vec::with_capacity(self.live.len());
        for ((mut d, l), [s, e]) in std::mem::take(&mut self.diags)
            .into_iter()
            .zip(std::mem::take(&mut self.live))
            .zip(resolved)
        {
            let (s_at, e_at) = (s.offset.0, e.offset.0);
            let dropped = match l.shape {
                Shape::Bare => s.invalidated || e.invalidated,
                Shape::Range | Shape::Point { .. } => e_at <= s_at,
            };
            if dropped {
                gone.extend(l.ids);
                continue;
            }
            (d.start, d.end) = match l.shape {
                Shape::Range => (s_at, e_at),
                Shape::Point { at_end: true } => (e_at, e_at),
                Shape::Point { at_end: false } | Shape::Bare => (s_at, s_at),
            };
            diags.push(d);
            live.push(l);
        }
        doc.remove_anchors(gone);
        self.diags = diags;
        self.live = live;
    }
}

impl DiagStore {
    /// Buffer `id`'s diagnostics, as last followed.
    pub(super) fn get(&self, id: DocumentId) -> &[Diag] {
        self.sets.get(&id).map_or(&[][..], |s| s.diags.as_slice())
    }

    /// Replace buffer `id`'s diagnostics with publish `conv`, converted against its current text, anchored
    /// in its document (the old set's anchors released). Nothing is stored for a document that is gone.
    pub(super) fn set(&mut self, ws: &mut Workspace, id: DocumentId, conv: Converted) {
        let old = self.sets.remove(&id);
        let Some(doc) = ws.document_mut(id) else {
            if old.is_some() && !self.released.contains(&id) {
                self.released.push(id);
            }
            return;
        };
        // The whole set is replaced: the namespace goes, a drop still pending release included.
        self.released.retain(|r| *r != id);
        doc.clear_anchors(DIAGNOSTICS);
        let (diags, live) = anchor(doc, conv.diags());
        let set = Set {
            rev: Some(doc.revision()),
            diags,
            live,
            source: Some(conv),
        };
        check_count(doc, Some(&set));
        self.sets.insert(id, set);
    }

    /// Store `diags` for `id` as they are, not anchored (the render tests).
    #[cfg(test)]
    pub(super) fn set_fixed(&mut self, id: DocumentId, diags: Vec<Diag>) {
        let set = Set {
            rev: None,
            diags,
            live: Vec::new(),
            source: None,
        };
        self.sets.insert(id, set);
    }

    /// Drop buffer `id`'s diagnostics; their anchors go at the next [`DiagStore::follow`] (a wiped buffer
    /// takes them with its document).
    pub(super) fn remove(&mut self, id: DocumentId) {
        if self.sets.remove(&id).is_some() && !self.released.contains(&id) {
            self.released.push(id);
        }
    }

    /// Release the anchors of the sets dropped since, and read every set whose document moved back from
    /// its anchors ([`Set::follow`]). Costs one revision compare per set whose document did not move.
    pub(super) fn follow(&mut self, ws: &mut Workspace) {
        for id in self.released.drain(..) {
            if let Some(doc) = ws.document_mut(id) {
                doc.clear_anchors(DIAGNOSTICS);
                check_count(doc, None);
            }
        }
        for (id, set) in &mut self.sets {
            Self::follow_set(ws, *id, set);
        }
    }

    /// Buffer `id` was re-read (`Lifecycle::Replaced { Reload }`): convert its set again against the new
    /// text now, before anything reads it.
    pub(super) fn reread(&mut self, ws: &mut Workspace, id: DocumentId) {
        if let Some(set) = self.sets.get_mut(&id) {
            Self::follow_set(ws, id, set);
        }
    }

    fn follow_set(ws: &mut Workspace, id: DocumentId, set: &mut Set) {
        let Some(rev) = set.rev else {
            return;
        };
        let Some(doc) = ws.document_mut(id) else {
            return; // wiped: `forget_buffer` drops the set
        };
        if doc.revision() != rev {
            set.follow(doc);
            check_count(doc, Some(set));
        }
    }

    /// The buffers that hold a set (the lifecycle walker).
    pub(super) fn keys(&self) -> impl Iterator<Item = &DocumentId> + '_ {
        self.sets.keys()
    }

    /// The heap bytes the sets hold: per set its live diagnostics and anchors, and the publish it came from
    /// (ranges and messages, which the live list shares: counted once).
    pub(super) fn bytes(&self) -> usize {
        self.sets
            .values()
            .map(|s| {
                let own = s.diags.capacity() * std::mem::size_of::<Diag>()
                    + s.live.capacity() * std::mem::size_of::<Live>();
                own + match &s.source {
                    Some(c) => c.heap_bytes(),
                    None => s.diags.iter().map(|d| d.message.len()).sum(),
                }
            })
            .sum()
    }

    /// How many buffers hold a set.
    pub(super) fn len(&self) -> usize {
        self.sets.len()
    }
}
