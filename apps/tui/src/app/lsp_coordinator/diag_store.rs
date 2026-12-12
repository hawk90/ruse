//! The stored diagnostics of every buffer, pinned to its document by anchors so they follow edits (#778,
//! RFC-0039 slice 4, INV-ANCHOR).
//!
//! A set is accepted at `Current` (D-080 `Exact` at ingest, `diagnostics.rs`) and anchored then, in the
//! document's anchor store, as manual folds are (`folds/anchored.rs`): each diagnostic's start with
//! [`Bias::After`] (text typed at it goes before it, so it moves right) and its end with [`Bias::Before`]
//! (text typed at it does not widen it). After an edit, [`DiagStore::follow`] reads every diagnostic's range
//! back from its anchors, so the underline, the `[E:n W:n]` count, `:diagnostics` and a code action's
//! context name the text the server meant, not the bytes that now stand where it was. A diagnostic whose
//! whole (non-empty) range was deleted or replaced is dropped: the text it described is gone, and the
//! server's next publish says what holds for the new text. One whose anchors are gone with the document's
//! text (`:e!` replaces the anchor store, RFC-0040 R2) is dropped likewise.

use std::collections::HashMap;

use ruse_core::{AnchorId, AnchorPolicy, Bias, BytePos, DocumentId, Revision, Workspace};

use crate::lsp::Diag;

/// One buffer's diagnostics and, per diagnostic, its start and end anchors (`None`: set by a test without
/// a document, not followed).
struct Set {
    /// The document revision `diags` were last read back at.
    rev: Option<Revision>,
    diags: Vec<Diag>,
    anchors: Option<Vec<[AnchorId; 2]>>,
}

/// The diagnostics by buffer, and the anchors of the sets dropped where the documents could not be
/// reached, released at the next [`DiagStore::follow`].
#[derive(Default)]
pub(super) struct DiagStore {
    sets: HashMap<DocumentId, Set>,
    released: Vec<(DocumentId, Vec<AnchorId>)>,
}

impl DiagStore {
    /// Buffer `id`'s diagnostics, as last followed.
    pub(super) fn get(&self, id: DocumentId) -> &[Diag] {
        self.sets.get(&id).map_or(&[][..], |s| s.diags.as_slice())
    }

    /// Replace buffer `id`'s diagnostics with `diags`, ranges in its current text, anchored in its document
    /// (the old set's anchors released). Nothing is stored for a document that is gone.
    pub(super) fn set(&mut self, ws: &mut Workspace, id: DocumentId, diags: Vec<Diag>) {
        let old = self.sets.remove(&id);
        let Some(doc) = ws.document_mut(id) else {
            if let Some(ids) = old.and_then(|s| s.anchors) {
                self.released
                    .push((id, ids.into_iter().flatten().collect()));
            }
            return;
        };
        if let Some(ids) = old.and_then(|s| s.anchors) {
            doc.remove_anchors(ids.into_iter().flatten());
        }
        let len = doc.len();
        let specs = diags.iter().flat_map(|d| {
            let start = d.start.min(len);
            [
                (BytePos(start), Bias::After, AnchorPolicy::Clamp),
                (
                    BytePos(d.end.clamp(start, len)),
                    Bias::Before,
                    AnchorPolicy::Clamp,
                ),
            ]
        });
        let ids = doc.create_anchors(specs);
        let anchors = ids.as_chunks::<2>().0.to_vec();
        let set = Set {
            rev: Some(doc.revision()),
            diags,
            anchors: Some(anchors),
        };
        self.sets.insert(id, set);
    }

    /// Store `diags` for `id` as they are, not anchored (the render tests).
    #[cfg(test)]
    pub(super) fn set_fixed(&mut self, id: DocumentId, diags: Vec<Diag>) {
        let set = Set {
            rev: None,
            diags,
            anchors: None,
        };
        self.sets.insert(id, set);
    }

    /// Drop buffer `id`'s diagnostics; their anchors go at the next [`DiagStore::follow`] (a wiped buffer
    /// takes them with its document).
    pub(super) fn remove(&mut self, id: DocumentId) {
        if let Some(ids) = self.sets.remove(&id).and_then(|s| s.anchors) {
            self.released
                .push((id, ids.into_iter().flatten().collect()));
        }
    }

    /// Release the anchors of the sets dropped since, and read every set whose document moved back from
    /// its anchors: a diagnostic whose non-empty range is now empty, or whose anchors are gone, is dropped
    /// (with its anchors). Costs one revision compare per set whose document did not move.
    pub(super) fn follow(&mut self, ws: &mut Workspace) {
        for (id, ids) in self.released.drain(..) {
            if let Some(doc) = ws.document_mut(id) {
                doc.remove_anchors(ids);
            }
        }
        for (id, set) in &mut self.sets {
            let (Some(rev), Some(anchors)) = (set.rev, set.anchors.as_mut()) else {
                continue;
            };
            let Some(doc) = ws.document_mut(*id) else {
                continue; // wiped: `forget_buffer` drops the set
            };
            if doc.revision() == rev {
                continue;
            }
            set.rev = Some(doc.revision());
            let mut gone = Vec::new();
            let mut keep = Vec::with_capacity(anchors.len());
            for (mut d, ids) in std::mem::take(&mut set.diags)
                .into_iter()
                .zip(anchors.drain(..))
            {
                let [Some(s), Some(e)] = ids.map(|a| doc.resolve_anchor(a)) else {
                    gone.extend(ids);
                    continue;
                };
                let was_empty = d.start == d.end;
                d.start = s.offset.0;
                d.end = e.offset.0.max(d.start);
                if d.start == d.end && !was_empty {
                    gone.extend(ids);
                    continue;
                }
                keep.push((d, ids));
            }
            doc.remove_anchors(gone);
            let (diags, ids): (Vec<Diag>, Vec<[AnchorId; 2]>) = keep.into_iter().unzip();
            set.diags = diags;
            *anchors = ids;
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
