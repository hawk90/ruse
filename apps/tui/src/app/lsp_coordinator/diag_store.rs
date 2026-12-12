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
//! range) is anchored over the character it stands before, as nvim widens it to one column
//! (`vim/diagnostic/_store.lua`, `set_position_extmarks`), so deleting that character drops it; one at a
//! line's end has no character, and its anchors are [`AnchorPolicy::Invalidate`]: deleted text around it
//! (`dd` on its line) drops it, as nvim's `invalidate` extmark is.
//!
//! **Re-read.** `:e!` replaces the anchor store (RFC-0040 R2, D-081): no anchor survives it. As nvim's
//! `BufRead` handler does, the set is then converted again from the positions the server published, against
//! the new text, and anchored afresh (positions past the end clamp, as a fresh publish's do).

use std::collections::HashMap;

use ruse_core::{
    AnchorId, AnchorPolicy, Bias, BytePos, Document, DocumentId, Resolved, Revision, Workspace,
};

use crate::lsp::protocol::Converted;
use crate::lsp::Diag;

/// One stored diagnostic's anchors: its start and end (for a point, the end of the character it stands
/// before, when there is one: `wide`).
#[derive(Clone, Copy)]
struct Live {
    ids: [AnchorId; 2],
    point: bool,
    wide: bool,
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

/// The diagnostics by buffer, and the anchors of the sets dropped where the documents could not be
/// reached, released at the next [`DiagStore::follow`].
#[derive(Default)]
pub(super) struct DiagStore {
    sets: HashMap<DocumentId, Set>,
    released: Vec<(DocumentId, Vec<AnchorId>)>,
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

/// Anchor `diags` (ranges in `doc`'s current text) in `doc`: the diagnostics clamped into the text, and
/// their anchors.
fn anchor(doc: &mut Document, diags: &[Diag]) -> (Vec<Diag>, Vec<Live>) {
    let bytes = doc.bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(diags.len());
    let mut live = Vec::with_capacity(diags.len());
    let mut specs = Vec::with_capacity(diags.len() * 2);
    for d in diags {
        let start = d.start.min(len);
        let end = d.end.clamp(start, len);
        let point = start == end;
        let (anchor_end, policy) = match (point, point.then(|| char_end(bytes, start)).flatten()) {
            (false, _) => (end, AnchorPolicy::Clamp),
            (true, Some(e)) => (e, AnchorPolicy::Invalidate),
            (true, None) => (start, AnchorPolicy::Invalidate),
        };
        specs.push((BytePos(start), Bias::After, policy));
        specs.push((BytePos(anchor_end), Bias::Before, policy));
        live.push((point, point && anchor_end > start));
        out.push(Diag {
            start,
            end,
            severity: d.severity,
            message: d.message.clone(),
        });
    }
    let ids = doc.create_anchors(specs);
    let live = ids
        .as_chunks::<2>()
        .0
        .iter()
        .zip(live)
        .map(|(ids, (point, wide))| Live {
            ids: *ids,
            point,
            wide,
        })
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
            doc.remove_anchors(self.anchor_ids());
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
            let dropped = if l.point {
                s.invalidated || e.invalidated || (l.wide && e_at <= s_at)
            } else {
                e_at <= s_at
            };
            if dropped {
                gone.extend(l.ids);
                continue;
            }
            d.start = s_at;
            d.end = if l.point { s_at } else { e_at };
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
        let old = self.sets.remove(&id).map(|s| s.anchor_ids());
        let Some(doc) = ws.document_mut(id) else {
            self.released.extend(old.map(|ids| (id, ids)));
            return;
        };
        if let Some(ids) = old {
            doc.remove_anchors(ids);
        }
        let (diags, live) = anchor(doc, conv.diags());
        let set = Set {
            rev: Some(doc.revision()),
            diags,
            live,
            source: Some(conv),
        };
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
        if let Some(s) = self.sets.remove(&id) {
            self.released.push((id, s.anchor_ids()));
        }
    }

    /// Release the anchors of the sets dropped since, and read every set whose document moved back from
    /// its anchors ([`Set::follow`]). Costs one revision compare per set whose document did not move.
    pub(super) fn follow(&mut self, ws: &mut Workspace) {
        for (id, ids) in self.released.drain(..) {
            if let Some(doc) = ws.document_mut(id) {
                doc.remove_anchors(ids);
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
        }
    }

    /// The buffers that hold a set (the lifecycle walker).
    pub(super) fn keys(&self) -> impl Iterator<Item = &DocumentId> + '_ {
        self.sets.keys()
    }

    /// Every stored set (`:checkhealth`'s cache rows).
    pub(super) fn values(&self) -> impl Iterator<Item = &Vec<Diag>> + '_ {
        self.sets.values().map(|s| &s.diags)
    }

    /// How many buffers hold a set.
    pub(super) fn len(&self) -> usize {
        self.sets.len()
    }
}
