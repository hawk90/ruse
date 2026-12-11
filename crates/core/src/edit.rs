//! The canonical [`Edit`] and a normalized, non-overlapping [`EditList`].
//!
//! An `Edit` is one replacement `(pos, del, ins)` in the document's canonical byte unit (RFC-0007;
//! architecture §3.3; anchor-store "Edit"). A transaction's edits form an [`EditList`] that is
//! **disjoint and position-sorted** (INV-TXN) — the property that makes both apply and the batched
//! anchor sweep (anchor-store §4) total and order-free. Construction *rejects* overlaps, so a
//! transaction applies atomically or not at all (F-001).

use crate::pos::BytePos;

/// One normalized replacement: delete `del` bytes at `pos`, then insert `ins` there.
///
/// The affected interval is the closed range `[pos, pos + del]` (anchor-store §3).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Edit {
    /// Byte gap the edit acts at.
    pub pos: BytePos,
    /// Number of bytes deleted at `pos`.
    pub del: usize,
    /// Bytes inserted at `pos` (after the deletion).
    pub ins: Vec<u8>,
}

impl Edit {
    /// Pure insertion of `bytes` at `pos` (no deletion).
    pub fn insert(pos: BytePos, bytes: impl Into<Vec<u8>>) -> Edit {
        Edit {
            pos,
            del: 0,
            ins: bytes.into(),
        }
    }

    /// Pure deletion of `del` bytes at `pos` (no insertion).
    #[must_use]
    pub fn delete(pos: BytePos, del: usize) -> Edit {
        Edit {
            pos,
            del,
            ins: Vec::new(),
        }
    }

    /// Replace `del` bytes at `pos` with `bytes`.
    pub fn replace(pos: BytePos, del: usize, bytes: impl Into<Vec<u8>>) -> Edit {
        Edit {
            pos,
            del,
            ins: bytes.into(),
        }
    }

    /// The one edit that turns `old` into `new`, leaving the whole lines they share at the start and the
    /// end in place (#735). A line command (`:m`, `:t`, `:put`, `:r`, `:{range}!`, `:sort`) that rebuilds
    /// the buffer then records only the lines it touched: an undo entry holds those, and anchors on the
    /// untouched lines (marks, `:g` line marks) do not collapse. Both ends stop at a line boundary.
    #[must_use]
    pub fn lines_changed(old: &[u8], new: Vec<u8>) -> Edit {
        let common = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        // The shared head, cut back to just after its last newline.
        let head = old[..common]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let room = (old.len() - head).min(new.len() - head);
        let same_tail = old[head..]
            .iter()
            .rev()
            .zip(new[head..].iter().rev())
            .take(room)
            .take_while(|(a, b)| a == b)
            .count();
        // The shared tail, cut forward to the start of a line: just after a newline that both sides keep
        // in front of it, or at the head.
        let mut tail = same_tail;
        while tail > 0 {
            let (at, nat) = (old.len() - tail, new.len() - tail);
            if (at == head || old[at - 1] == b'\n') && (nat == head || new[nat - 1] == b'\n') {
                break;
            }
            tail -= 1;
        }
        let ins = new[head..new.len() - tail].to_vec();
        Edit::replace(BytePos(head), old.len() - tail - head, ins)
    }

    /// [`Edit::lines_changed`] for the `new` that is `old` with `text` inserted at `at`, found without
    /// building `new`: what both sides share is known up to the insertion, so only the bytes around it
    /// are compared (#1257, a `:t` per line of a `:g`).
    #[must_use]
    pub(crate) fn lines_changed_by_insert(old: &[u8], at: usize, text: Vec<u8>) -> Edit {
        let (olen, l) = (old.len(), text.len());
        let nlen = olen + l;
        let new_at = |i: usize| -> u8 {
            if i < at {
                old[i]
            } else if i < at + l {
                text[i - at]
            } else {
                old[i - l]
            }
        };
        // Everything before `at` is shared; the shared head may run on into the inserted text.
        let mut common = at;
        while common < olen && old[common] == new_at(common) {
            common += 1;
        }
        let head = old[..common]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let room = olen - head; // `new` is the longer side
                                // Everything after `at` is shared at the end; the shared tail may run on back before it.
        let mut same_tail = (olen - at).min(room);
        while same_tail < room && old[olen - same_tail - 1] == new_at(nlen - same_tail - 1) {
            same_tail += 1;
        }
        let mut tail = same_tail;
        while tail > 0 {
            let (o, n) = (olen - tail, nlen - tail);
            if (o == head || old[o - 1] == b'\n') && (n == head || new_at(n - 1) == b'\n') {
                break;
            }
            tail -= 1;
        }
        let ins: Vec<u8> = (head..nlen - tail).map(new_at).collect();
        Edit::replace(BytePos(head), olen - tail - head, ins)
    }

    /// Signed length change this edit makes to the document: `ins.len() - del`.
    #[must_use]
    pub fn delta(&self) -> isize {
        self.ins.len() as isize - self.del as isize
    }

    /// End of the affected interval, `pos + del`.
    #[must_use]
    pub fn end(&self) -> BytePos {
        BytePos(self.pos.0 + self.del)
    }
}

/// Why a set of edits could not form a valid [`EditList`], or could not apply to a buffer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EditError {
    /// Two edits share a byte or an insertion gap — the set is not disjoint (INV-TXN).
    Overlap { first_pos: usize, second_pos: usize },
    /// An edit reaches past the end of the buffer it is applied to.
    OutOfRange { pos: usize, del: usize, len: usize },
}

/// A transaction's edit set: **disjoint** and **position-sorted** (INV-TXN).
///
/// [`EditList::new`] normalizes (sorts) and validates disjointness, so downstream apply and the anchor
/// sweep never have to defend against overlaps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditList {
    edits: Vec<Edit>,
}

impl EditList {
    /// Sort by position and reject any overlap. Two sorted edits `a`, `b` are disjoint iff `b` starts
    /// strictly after `a`'s affected interval ends (`b.pos > a.pos + a.del`); sharing a start position
    /// (including two inserts at the same gap) is an [`EditError::Overlap`] because their order would be
    /// ambiguous.
    pub fn new(mut edits: Vec<Edit>) -> Result<EditList, EditError> {
        // Drop no-op edits (delete nothing, insert nothing): they carry no information, and keeping one
        // would let a later `inverse` emit two edits at the same position (which `from_sorted` rejects).
        // The canonical list contains only edits that actually change the buffer.
        edits.retain(|e| e.del != 0 || !e.ins.is_empty());
        edits.sort_by_key(|e| e.pos.0);
        for w in edits.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if b.pos.0 == a.pos.0 || b.pos.0 < a.end().0 {
                return Err(EditError::Overlap {
                    first_pos: a.pos.0,
                    second_pos: b.pos.0,
                });
            }
        }
        Ok(EditList { edits })
    }

    /// Build from edits already known to be sorted and disjoint (e.g. a computed inverse). Debug-asserts
    /// the invariant rather than re-sorting.
    fn from_sorted(edits: Vec<Edit>) -> EditList {
        // Same disjointness rule as `new`: ascending, non-overlapping, distinct start gaps — but *touching*
        // (`w[1].pos == w[0].end()`) is allowed, exactly as `new` allows it. (An inverse of touching forward
        // edits is itself touching; requiring a strict gap here would wrongly reject a valid list.)
        debug_assert!(
            edits
                .windows(2)
                .all(|w| w[1].pos.0 >= w[0].end().0 && w[1].pos.0 != w[0].pos.0),
            "from_sorted given overlapping or unsorted edits"
        );
        EditList { edits }
    }

    /// The edits, ascending by position.
    #[must_use]
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// The memory the list's edits hold, the cost model the undo bound and the change log share
    /// (RFC-0026 §1): per edit its struct ([`Edit`]: a position, a deleted length and the inserted `Vec`'s
    /// header) plus its inserted bytes. The `Vec` of edits itself is not counted.
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.edits
            .iter()
            .map(|e| std::mem::size_of::<Edit>() + e.ins.len())
            .sum()
    }

    /// Whether the list has no edits (a no-op transaction).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// Check every edit lies within a buffer of `len` bytes. Called before apply so a range error is
    /// reported *before* any mutation (atomicity, F-001).
    pub fn check_bounds(&self, len: usize) -> Result<(), EditError> {
        for e in &self.edits {
            if e.pos.0 > len || e.end().0 > len {
                return Err(EditError::OutOfRange {
                    pos: e.pos.0,
                    del: e.del,
                    len,
                });
            }
        }
        Ok(())
    }

    /// Apply the edits to `buf`, returning the new buffer. Assumes [`EditList::check_bounds`] passed.
    /// Walks edits ascending, splicing each in — O(n + total insert bytes). The new buffer is reserved at
    /// its exact length: reserving the old one made an edit that grows the text reallocate it to twice its
    /// size, and macOS kept each freed block resident (RSS 0.4 to 3.2 GB after 21 typed characters on
    /// 100 MB, #2172).
    #[must_use]
    pub fn apply_to(&self, buf: &[u8]) -> Vec<u8> {
        let len = self
            .edits
            .iter()
            .fold(buf.len(), |n, e| n.wrapping_add_signed(e.delta()));
        crate::pos::scan_meter::text();
        let mut out = Vec::with_capacity(len);
        let mut cur = 0;
        for e in &self.edits {
            out.extend_from_slice(&buf[cur..e.pos.0]);
            out.extend_from_slice(&e.ins);
            cur = e.end().0;
        }
        out.extend_from_slice(&buf[cur..]);
        out
    }

    /// The exact inverse of applying `self` to `buf`: an `EditList` that, applied to
    /// `self.apply_to(buf)`, restores `buf`. Storing it makes undo O(record) (persistence §2).
    ///
    /// For each forward edit the inverse deletes the bytes that were inserted and re-inserts the bytes
    /// that were deleted, at the position the insertion occupies in the *new* buffer.
    #[must_use]
    pub fn inverse(&self, buf: &[u8]) -> EditList {
        let mut inv: Vec<Edit> = Vec::with_capacity(self.edits.len());
        let mut delta: isize = 0;
        for e in &self.edits {
            let new_pos = (e.pos.0 as isize + delta) as usize;
            let removed = buf[e.pos.0..e.end().0].to_vec();
            delta += e.delta();
            // Forward edits that *touch* (the next starts exactly where the previous ends) invert to the
            // same position — e.g. `delete[a,b)` then `insert@b`. Merging them into one edit keeps the
            // inverse a valid disjoint list (a strict gap otherwise separates the inverse positions).
            if let Some(last) = inv.last_mut() {
                if last.pos.0 == new_pos {
                    last.del += e.ins.len();
                    last.ins.extend_from_slice(&removed);
                    continue;
                }
            }
            inv.push(Edit {
                pos: BytePos(new_pos),
                del: e.ins.len(),
                ins: removed,
            });
        }
        EditList::from_sorted(inv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #735: a rebuilt buffer becomes one edit over the lines that changed, cut at line boundaries.
    #[test]
    fn lines_changed_keeps_the_shared_lines_in_place() {
        let check = |old: &str, new: &str, pos: usize, del: usize, ins: &str| {
            let e = Edit::lines_changed(old.as_bytes(), new.as_bytes().to_vec());
            assert_eq!(
                (e.pos.0, e.del, e.ins.as_slice()),
                (pos, del, ins.as_bytes())
            );
            let list = EditList::new(vec![e]).unwrap();
            assert_eq!(
                list.apply_to(old.as_bytes()),
                new.as_bytes(),
                "{old:?} -> {new:?}"
            );
        };
        // `:put` after line 2: only an insertion at the start of line 3.
        check("a\nb\nc\n", "a\nb\nx\nc\n", 4, 0, "x\n");
        // `:m0` of line 3: lines 1-3 change, nothing after them.
        check("a\nb\nc\nd\n", "c\na\nb\nd\n", 0, 6, "c\na\nb\n");
        // A shared prefix inside a line is not kept: the edit starts at that line's start.
        check("ab\nac\n", "ac\nab\n", 0, 6, "ac\nab\n");
        // Identical buffers: an empty edit.
        check("a\nb\n", "a\nb\n", 4, 0, "");
        // Appending to a buffer without a final newline, and emptying a buffer.
        check("a\nb", "a\nb\nc", 2, 1, "b\nc");
        check("a\nb\n", "", 0, 4, "");
        check("", "a\n", 0, 0, "a\n");
    }

    #[test]
    fn overlapping_edits_are_rejected() {
        // deleting [2,5) and inserting at 3 (inside the deleted span) is not disjoint.
        let err = EditList::new(vec![
            Edit::delete(BytePos(2), 3),
            Edit::insert(BytePos(3), b"x".to_vec()),
        ]);
        assert!(matches!(err, Err(EditError::Overlap { .. })));
        // two inserts at the same gap are ambiguous → rejected.
        assert!(matches!(
            EditList::new(vec![
                Edit::insert(BytePos(4), b"a".to_vec()),
                Edit::insert(BytePos(4), b"b".to_vec())
            ]),
            Err(EditError::Overlap { .. })
        ));
    }

    #[test]
    fn adjacent_edits_are_disjoint() {
        // delete [2,4) then insert at 4 (touching at a point, not overlapping) is allowed.
        let list = EditList::new(vec![
            Edit::insert(BytePos(4), b"x".to_vec()),
            Edit::delete(BytePos(2), 2),
        ])
        .unwrap();
        assert_eq!(list.edits().len(), 2);
        assert_eq!(list.edits()[0].pos.0, 2); // sorted ascending
    }

    #[test]
    fn apply_and_inverse_round_trip() {
        let buf = b"hello world".to_vec();
        // replace "hello" with "HI", delete " world" tail's "world" -> two disjoint edits.
        let fwd = EditList::new(vec![
            Edit::replace(BytePos(0), 5, b"HI".to_vec()),
            Edit::delete(BytePos(6), 5),
        ])
        .unwrap();
        fwd.check_bounds(buf.len()).unwrap();
        let inv = fwd.inverse(&buf);
        let after = fwd.apply_to(&buf);
        assert_eq!(after, b"HI ");
        // applying the inverse to the new buffer restores the original exactly (INV-UNDO substrate).
        let restored = inv.apply_to(&after);
        assert_eq!(restored, buf);
    }

    #[test]
    fn out_of_range_is_reported_before_apply() {
        let list = EditList::new(vec![Edit::delete(BytePos(3), 10)]).unwrap();
        assert_eq!(
            list.check_bounds(5),
            Err(EditError::OutOfRange {
                pos: 3,
                del: 10,
                len: 5
            })
        );
    }

    /// #2172: the new buffer is reserved at its exact length, so an edit that grows the text does not
    /// reallocate it to twice its size (and one that shrinks it holds no spare room).
    #[test]
    fn apply_to_reserves_the_exact_length() {
        let buf = vec![b'a'; 4096];
        for edits in [
            vec![Edit::insert(BytePos(10), "xyz")],
            vec![Edit::insert(BytePos(4096), "\n")],
            vec![Edit::delete(BytePos(0), 1)],
            vec![
                Edit::replace(BytePos(0), 2, "long insert".to_string()),
                Edit::delete(BytePos(100), 50),
                Edit::insert(BytePos(4000), "tail"),
            ],
        ] {
            let out = EditList::new(edits).unwrap().apply_to(&buf);
            assert_eq!(out.capacity(), out.len());
        }
    }
}
