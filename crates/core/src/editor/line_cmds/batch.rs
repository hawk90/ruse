//! The provenance-agnostic batch edit ([`EditorState::apply_edits`]) that the LSP frontend (and any
//! snippet/macro/AI batch) applies as one undo group under its own origin.

use crate::editor::{EditorState, MAX_APPLY_EDITS, MAX_APPLY_EDIT_BYTES};
use crate::text::edit::{Edit, EditList};
use crate::text::pos::BytePos;
use crate::text::transaction::TransactionOrigin;

impl EditorState {
    /// Apply a set of DISJOINT byte-range replacements as ONE undo group, tagged with the caller-supplied
    /// `origin` — a separate undo unit from user edits (F-005). This is a PROVENANCE-AGNOSTIC batch-edit
    /// primitive: the CORE provides the mechanism, the CALLER states the policy (the LSP frontend passes
    /// [`TransactionOrigin::Lsp`]; a snippet/macro/AI batch would pass its own origin). Each edit is
    /// `(start, end, replacement)` in [`BytePos`] (INV-POS-TYPED: a caller holding UTF-16 or char columns,
    /// as an LSP client does, converts at its side of this boundary). Edits that share a start are joined
    /// first ([`join_same_start`], #774): inserts there are valid and land in the order given (LSP 3.17
    /// § TextEdit). The batch is atomic (#716): if any edit is reversed, out of range, splits a UTF-8
    /// character or overlaps another, NOTHING is applied and this returns `false`. The cursor is carried
    /// through the edits as a byte anchor that follows the text after it, so an edit above it moves it with
    /// its text. A batch of more than [`MAX_APPLY_EDITS`] edits or
    /// [`MAX_APPLY_EDIT_BYTES`] of replacement text is refused too, so a trace's `ex_edits` record has the
    /// same bound live and in replay (RFC-0020 R6).
    pub fn apply_edits(
        &mut self,
        edits: &[(BytePos, BytePos, String)],
        origin: TransactionOrigin,
    ) -> bool {
        // `'nomodifiable'` (#619, #2418): no batch changes the text, whichever buffer it targets and
        // whatever its origin. The Ex path (`apply_ex`) and the typed path (`commit`) check it themselves;
        // this is the one a frontend reaches for a buffer that is not focused by a typed command.
        if !self.doc.is_modifiable() {
            return false;
        }
        let Some((mut es, given)) = batch(self.doc.bytes(), edits) else {
            return false;
        };
        // The cursor follows the edits as given: it stays before the newline added below.
        let cursor = crate::text::anchor::map_byte(
            &given,
            BytePos(self.view.cursor),
            crate::text::anchor::Bias::After,
        )
        .0;
        // The edits address the bytes, so the emptied buffer's text is the empty text they were made
        // against; what they give it ends with the line's newline (RFC-0024 §5), as typing there would.
        if self.makes_the_emptied_line() {
            if let Some(last) = es.iter_mut().rev().find(|e| !e.ins.is_empty()) {
                if last.ins.last() != Some(&b'\n') {
                    last.ins.push(b'\n');
                }
            }
        }
        let Ok(list) = EditList::new(es) else {
            return false;
        };
        if self.apply_ex_edit(list, origin, None).is_err() {
            return false;
        }
        self.view.last_was_edit = true;
        self.set_cursor(BytePos(cursor.min(self.doc.bytes().len())));
        self.settle_offsets();
        true
    }
}

/// Whether [`EditorState::apply_edits`] takes the batch `edits` against the text `bytes` (#2418): none
/// reversed, past the end or splitting a UTF-8 character, no two overlapping, and within
/// [`MAX_APPLY_EDITS`] and [`MAX_APPLY_EDIT_BYTES`]. It is the check `apply_edits` makes, split out so a
/// frontend can judge a whole multi-file edit before it changes any buffer; `apply_edits` also refuses a
/// `'nomodifiable'` buffer, which this does not see.
#[must_use]
pub fn batch_applies(bytes: &[u8], edits: &[(BytePos, BytePos, String)]) -> bool {
    batch(bytes, edits).is_some()
}

/// The checks of [`batch_applies`]: the edits joined at shared starts ([`join_same_start`]) and the
/// [`EditList`] they make as given, or `None` when the batch is refused.
fn batch(bytes: &[u8], edits: &[(BytePos, BytePos, String)]) -> Option<(Vec<Edit>, EditList)> {
    let b = bytes;
    let boundary = |p: usize| p == b.len() || (p < b.len() && (b[p] & 0xC0) != 0x80);
    let text_bytes = edits
        .iter()
        .map(|(_, _, t)| t.len())
        .fold(0usize, usize::saturating_add);
    if edits.is_empty()
        || edits.len() > MAX_APPLY_EDITS
        || text_bytes > MAX_APPLY_EDIT_BYTES
        || !edits
            .iter()
            .all(|(s, e, _)| s <= e && e.0 <= b.len() && boundary(s.0) && boundary(e.0))
    {
        return None;
    }
    // Two edits that remove text from one start overlap: `None`.
    let es = join_same_start(
        edits
            .iter()
            .map(|(s, e, t)| Edit::replace(*s, e.0 - s.0, t.clone().into_bytes()))
            .collect(),
    )?;
    // Overlapping edits are refused rather than corrupt the buffer.
    let given = EditList::new(es.clone()).ok()?;
    Some((es, given))
}

/// Join the edits that share a start into one, so a batch the LSP allows passes [`EditList::new`]'s
/// distinct-start rule (#774). At one start the inserts (nothing removed) come first, in the order given
/// (LSP 3.17 § TextEdit: "If multiple inserts have the same position, the order in the array defines the
/// order in which the inserted strings appear in the resulting text"; nvim's `apply_text_edits` sorts by
/// start with the array index as the tie-break), then the one edit that removes text from there: an
/// insert at a position sits in the gap before the byte a replacement there removes. Two edits that both
/// remove text from one start overlap: `None`. Edits at distinct starts are left for [`EditList::new`] to
/// check.
fn join_same_start(mut edits: Vec<Edit>) -> Option<Vec<Edit>> {
    // Stable: edits at one start keep the order given.
    edits.sort_by_key(|e| e.pos.0);
    // Each joined edit, with the length of its replacement's text (the tail of its `ins`).
    let mut out: Vec<(Edit, usize)> = Vec::with_capacity(edits.len());
    for e in edits {
        let Some((last, tail)) = out.last_mut().filter(|(l, _)| l.pos == e.pos) else {
            let tail = if e.del == 0 { 0 } else { e.ins.len() };
            out.push((e, tail));
            continue;
        };
        if e.del == 0 {
            // After the inserts joined so far, before the replacement's text.
            let at = last.ins.len() - *tail;
            last.ins.splice(at..at, e.ins);
        } else if last.del == 0 {
            last.del = e.del;
            *tail = e.ins.len();
            last.ins.extend(e.ins);
        } else {
            return None;
        }
    }
    Some(out.into_iter().map(|(e, _)| e).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::Just;

    fn batch(text: &str, edits: &[(usize, usize, &str)]) -> Option<String> {
        let mut st = EditorState::new(text.as_bytes().to_vec());
        let edits: Vec<_> = edits
            .iter()
            .map(|&(s, e, t)| (BytePos(s), BytePos(e), t.to_string()))
            .collect();
        st.apply_edits(&edits, TransactionOrigin::Lsp)
            .then(|| String::from_utf8(st.doc.bytes().to_vec()).unwrap())
    }

    /// #774: inserts at one position are valid LSP and land in array order (two inserts at (0,0) on `x`
    /// give `ABx`, as nvim applies them).
    #[test]
    fn inserts_at_one_position_land_in_the_order_given() {
        assert_eq!(
            batch("x\n", &[(0, 0, "A"), (0, 0, "B")]).as_deref(),
            Some("ABx\n")
        );
        assert_eq!(
            batch("x\n", &[(0, 0, "B"), (0, 0, "A")]).as_deref(),
            Some("BAx\n")
        );
        // Interleaved with edits elsewhere, in any array position.
        assert_eq!(
            batch(
                "ab\n",
                &[(1, 1, "2"), (0, 0, "X"), (1, 1, "3"), (0, 0, "Y")]
            )
            .as_deref(),
            Some("XYa23b\n")
        );
        // And undone as one group.
        let mut st = EditorState::new(b"x\n".to_vec());
        let ins = |t: &str| (BytePos(0), BytePos(0), t.to_string());
        assert!(st.apply_edits(&[ins("A"), ins("B"), ins("C")], TransactionOrigin::Lsp));
        crate::apply_command(&mut st, &crate::Command::Undo);
        assert_eq!(st.doc.bytes(), b"x\n");
    }

    /// #774: an insert at the start of a replaced range lands before the replacement, whatever the array
    /// order: a completion at the top of the file with an auto-import.
    #[test]
    fn an_insert_where_a_replacement_starts_lands_before_it() {
        let want = Some("use x;\nHash\n");
        assert_eq!(
            batch("Ha\n", &[(0, 2, "Hash"), (0, 0, "use x;\n")]).as_deref(),
            want
        );
        assert_eq!(
            batch("Ha\n", &[(0, 0, "use x;\n"), (0, 2, "Hash")]).as_deref(),
            want
        );
        assert_eq!(
            batch("Ha\n", &[(0, 0, "1"), (0, 2, "R"), (0, 0, "2")]).as_deref(),
            Some("12R\n")
        );
    }

    /// Overlapping ranges stay refused whole: two replacements from one start, a replacement that covers
    /// another's start, and an insert inside a replaced range.
    #[test]
    fn overlapping_ranges_are_still_refused() {
        for edits in [
            &[(0, 2, "X"), (0, 1, "Y")][..],
            &[(0, 2, "X"), (0, 0, "I"), (0, 3, "Y")],
            &[(0, 3, "X"), (2, 4, "Y")],
            &[(0, 3, "X"), (1, 1, "I")],
        ] {
            assert_eq!(batch("abcdef\n", edits), None, "{edits:?}");
        }
        // Touching is not overlap: an insert where a replacement ends.
        assert_eq!(
            batch("abc\n", &[(0, 2, "X"), (2, 2, "I")]).as_deref(),
            Some("XIc\n")
        );
    }

    /// #2418 (B2): a `'nomodifiable'` buffer is never changed by a batch, whatever its origin; the batch
    /// that it refuses applies once the buffer is modifiable again.
    #[test]
    fn a_nomodifiable_buffer_refuses_every_batch() {
        let mut st = EditorState::new(b"x\n".to_vec());
        st.doc.set_modifiable(false);
        let ins = [(BytePos(0), BytePos(0), "A".to_string())];
        for origin in [TransactionOrigin::Lsp, TransactionOrigin::UserInput] {
            assert!(!st.apply_edits(&ins, origin), "{origin:?}");
            assert_eq!(st.doc.bytes(), b"x\n");
        }
        assert!(
            batch_applies(st.doc.bytes(), &ins),
            "the batch itself is valid"
        );
        st.doc.set_modifiable(true);
        assert!(st.apply_edits(&ins, TransactionOrigin::Lsp));
        assert_eq!(st.doc.bytes(), b"Ax\n");
    }

    proptest::proptest! {
        /// #2418: [`batch_applies`] judges a batch exactly as [`EditorState::apply_edits`] does, so a
        /// frontend that checks every file of an edit first never meets a refusal when it applies them.
        #[test]
        fn batch_applies_agrees_with_apply_edits(
            text in proptest::collection::vec(
                proptest::prop_oneof![Just(b'a'), Just(b'\n'), Just(0xC3u8), Just(0xA9u8)],
                0..12,
            ),
            edits in proptest::collection::vec((0usize..14, 0usize..14, "[xy]{0,2}"), 0..5),
        ) {
            let edits: Vec<_> = edits
                .into_iter()
                .map(|(s, e, t)| (BytePos(s), BytePos(e), t))
                .collect();
            let mut st = EditorState::new(text.clone());
            let judged = batch_applies(&text, &edits);
            proptest::prop_assert_eq!(st.apply_edits(&edits, TransactionOrigin::Lsp), judged);
        }
    }

    proptest::proptest! {
        /// Any number of inserts at any positions, with at most one replacement of a byte per start placed
        /// anywhere in the array, applies: at each position its inserts in array order, then the
        /// replacement's text in place of the byte.
        #[test]
        fn inserts_anywhere_apply_in_array_order(
            ins in proptest::collection::vec((0usize..6, "[a-z]{1,3}"), 1..8),
            reps in proptest::collection::vec(
                proptest::option::of(("[A-Z]{0,2}", 0usize..16)),
                5,
            ),
        ) {
            // The final newline is never edited around: the buffer stays line-terminated.
            let base = "abcde\n";
            let mut edits: Vec<_> = ins.iter().map(|(p, t)| (*p, *p, t.as_str())).collect();
            for (p, rep) in reps.iter().enumerate() {
                if let Some((t, at)) = rep {
                    edits.insert(at % (edits.len() + 1), (p, p + 1, t.as_str()));
                }
            }
            let mut want = String::new();
            for p in 0..base.len() {
                for (_, t) in ins.iter().filter(|(q, _)| *q == p) {
                    want.push_str(t);
                }
                match reps.get(p) {
                    Some(Some((t, _))) => want.push_str(t),
                    _ => want.push_str(&base[p..=p]),
                }
            }
            proptest::prop_assert_eq!(batch(base, &edits), Some(want));
        }
    }
}
