//! Property-based tests for the core's load-bearing semantic invariants (testing-and-benchmarks.md §1.2;
//! anti-patterns TEST-5 "no transaction property tests" / TEST-7). Example tests prove *specific* behaviors;
//! these throw thousands of generated inputs at the invariants that must hold for *every* input — the bug
//! class a human reviewer cannot enumerate: a motion that lands mid-codepoint, an edit that corrupts UTF-8,
//! an undo path that doesn't round-trip, an inverse that isn't an inverse.
//!
//! `proptest` is a dev-dependency only; the core crate stays dependency-free at build time.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the property tests apply, undo and re-read a bare Document directly"
)]

use proptest::prelude::*;
use ruse_core::{
    anchor::map_byte, apply_command, AnchorId, AnchorNs, AnchorPolicy, Bias, BytePos, Command,
    Document, DocumentId, Edit, EditList, EditorState, GroupHint, LineGravity, LineMap, Mode,
    Motion, Revision, SelectKind, Trace, Track, Transaction, TransactionOrigin, UndoLimits,
};

/// `n` cases, scaled by `RUSE_PROPTEST_SCALE` for the scheduled deep tier (#920), with the reject budget
/// scaled alike so a filtering test does not abort a long run.
fn cases(n: u32) -> ProptestConfig {
    let scale = std::env::var("RUSE_PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let base = ProptestConfig::default();
    ProptestConfig {
        cases: n.saturating_mul(scale),
        max_global_rejects: base.max_global_rejects.saturating_mul(scale),
        ..base
    }
}

/// An arbitrary buffer: any sequence of Unicode scalars (incl. newlines / control chars) as UTF-8 bytes.
fn text() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<char>(), 0..30)
        .prop_map(|cs| cs.into_iter().collect::<String>().into_bytes())
}

/// An arbitrary motion.
fn motion() -> impl Strategy<Value = Motion> {
    prop_oneof![
        Just(Motion::Left),
        Just(Motion::Right),
        Just(Motion::Up),
        Just(Motion::Down),
        Just(Motion::LineStart),
        Just(Motion::LineEnd),
        Just(Motion::WordFwd),
        Just(Motion::WordBack),
        Just(Motion::WordEnd),
        Just(Motion::BigWordFwd),
        Just(Motion::BigWordBack),
        Just(Motion::BigWordEnd),
        Just(Motion::InnerWord),
        Just(Motion::AWord),
        Just(Motion::InnerBigWord),
        Just(Motion::ABigWord),
        Just(Motion::InnerParagraph),
        Just(Motion::AParagraph),
        Just(Motion::InnerSentence),
        Just(Motion::ASentence),
        (any::<char>(), any::<char>(), any::<bool>()).prop_map(|(open, close, around)| {
            Motion::Pair {
                open,
                close,
                around,
            }
        }),
        (any::<char>(), any::<bool>()).prop_map(|(ch, around)| Motion::Quote { ch, around }),
        Just(Motion::Line),
        Just(Motion::GotoLine),
        Just(Motion::LastLine),
        Just(Motion::MatchBracket),
        (any::<char>(), any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
            |(ch, forward, till, repeat)| Motion::FindChar {
                ch,
                forward,
                till,
                repeat
            }
        ),
    ]
}

/// An arbitrary semantic command from the full v0 editing set (including registers and Visual mode).
fn command() -> impl Strategy<Value = Command> {
    prop_oneof![
        any::<char>().prop_map(Command::InsertChar),
        Just(Command::InsertNewline),
        Just(Command::DeleteBack),
        (1u32..4).prop_map(Command::DeleteUnder),
        // `r`/`gr` with a count from 0 (a replayed trace can carry 0, #1347).
        (0u32..4, any::<char>()).prop_map(|(n, c)| Command::ReplaceChar(n, c)),
        (0u32..4, any::<char>()).prop_map(|(n, c)| Command::VirtualReplaceChar(n, c)),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Move(n, m)),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Delete(n, m)),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Change(n, m)),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Yank(n, m)),
        (any::<bool>(), 1u32..4).prop_map(|(after, count)| Command::Paste {
            after,
            count,
            move_after: false,
        }),
        (0u8..3).prop_map(|k| Command::EnterVisual {
            kind: match k {
                0 => SelectKind::Charwise,
                1 => SelectKind::Linewise,
                _ => SelectKind::Blockwise,
            },
        }),
        Just(Command::DeleteSelection),
        Just(Command::YankSelection),
        Just(Command::ChangeSelection),
        Just(Command::EnterInsert),
        Just(Command::EnterInsertAfter),
        Just(Command::EnterNormal),
        Just(Command::Undo),
        Just(Command::Redo),
    ]
}

/// Editing commands only (no Undo/Redo — those are driven explicitly by the round-trip test).
fn edit_command() -> impl Strategy<Value = Command> {
    prop_oneof![
        any::<char>().prop_map(Command::InsertChar),
        Just(Command::InsertNewline),
        Just(Command::DeleteBack),
        (1u32..4).prop_map(Command::DeleteUnder),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Delete(n, m)),
        (1u32..4, motion()).prop_map(|(n, m)| Command::Change(n, m)),
        Just(Command::EnterInsert),
        Just(Command::EnterNormal),
    ]
}

/// A raw candidate edit over a ~30-byte buffer; many will be out of range and are filtered by `check_bounds`.
fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        (0usize..30, prop::collection::vec(any::<u8>(), 0..4))
            .prop_map(|(p, b)| Edit::insert(ruse_core::BytePos(p), b)),
        (0usize..30, 0usize..8).prop_map(|(p, d)| Edit::delete(ruse_core::BytePos(p), d)),
        (
            0usize..30,
            0usize..8,
            prop::collection::vec(any::<u8>(), 0..4)
        )
            .prop_map(|(p, d, b)| Edit::replace(ruse_core::BytePos(p), d, b)),
    ]
}

/// An arbitrary anchor gravity.
fn bias() -> impl Strategy<Value = Bias> {
    prop_oneof![Just(Bias::Before), Just(Bias::After)]
}

/// An arbitrary span-delete policy.
fn policy() -> impl Strategy<Value = AnchorPolicy> {
    prop_oneof![Just(AnchorPolicy::Clamp), Just(AnchorPolicy::Invalidate)]
}

proptest! {
    #![proptest_config(cases(128))]

    /// The headline safety property: no sequence of commands, from any buffer, ever produces invalid UTF-8
    /// or leaves the cursor off a character boundary or out of bounds. This is the invariant that a
    /// mid-codepoint motion or a bad delete would violate — invisible to example tests.
    #[test]
    fn command_sequences_preserve_utf8_and_cursor_boundary(
        init in text(),
        cmds in prop::collection::vec(command(), 0..60),
    ) {
        let mut st = EditorState::new(init);
        for c in &cmds {
            apply_command(&mut st, c);
            st.assert_invariants();
            let s = std::str::from_utf8(st.bytes());
            prop_assert!(s.is_ok(), "buffer became invalid UTF-8 after {c:?}");
            let s = s.unwrap();
            prop_assert!(st.cursor().0 <= s.len(), "cursor {} past end {} after {c:?}", st.cursor().0, s.len());
            prop_assert!(
                s.is_char_boundary(st.cursor().0),
                "cursor {} off a char boundary after {c:?}", st.cursor().0
            );
        }
    }

    /// INV-TEXT-TERMINATED (RFC-0024): from line-terminated text (a file as read, or the emptied buffer),
    /// no sequence of Vim commands leaves the text without its final newline, and undo walks back through
    /// texts that are terminated too.
    #[test]
    fn vim_commands_keep_the_text_line_terminated(
        init in text(),
        empty in any::<bool>(),
        cmds in prop::collection::vec(command(), 0..60),
    ) {
        let mut init = if empty { Vec::new() } else { init };
        if !init.is_empty() && init.last() != Some(&b'\n') {
            init.push(b'\n');
        }
        let terminated = |b: &[u8]| b.is_empty() || b.last() == Some(&b'\n');
        let mut st = EditorState::new(init);
        for c in &cmds {
            apply_command(&mut st, c);
            prop_assert!(terminated(st.bytes()), "{:?} after {c:?}", st.bytes());
        }
        for _ in 0..cmds.len() {
            apply_command(&mut st, &Command::Undo);
            prop_assert!(terminated(st.bytes()), "{:?} after undo", st.bytes());
        }
    }

    /// Full undo returns to the initial buffer; full redo returns to the edited buffer — for any edit
    /// sequence, regardless of how edits coalesce into undo groups (INV-UNDO substrate).
    #[test]
    fn undo_all_then_redo_all_round_trips(
        init in text(),
        cmds in prop::collection::vec(edit_command(), 1..40),
    ) {
        let mut st = EditorState::new(init.clone());
        for c in &cmds {
            apply_command(&mut st, c);
        }
        let edited = st.bytes().to_vec();

        let mut guard = 0;
        while st.doc().can_undo() {
            apply_command(&mut st, &Command::Undo);
            guard += 1;
            prop_assert!(guard < 10_000, "undo did not terminate");
        }
        prop_assert_eq!(st.bytes(), init.as_slice(), "full undo restores the initial buffer");

        guard = 0;
        while st.doc().can_redo() {
            apply_command(&mut st, &Command::Redo);
            guard += 1;
            prop_assert!(guard < 10_000, "redo did not terminate");
        }
        prop_assert_eq!(st.bytes(), edited.as_slice(), "full redo restores the edited buffer");
    }

    /// Replaying a recorded trace on the same initial document reproduces the exact final state reached by
    /// driving the commands directly — and survives a serialize→parse round-trip. Determinism is the trace
    /// pillar's core contract (RFC-0012).
    #[test]
    fn trace_replay_is_deterministic(
        init in text(),
        cmds in prop::collection::vec(command(), 0..40),
    ) {
        let mut direct = EditorState::new(init.clone());
        for c in &cmds {
            apply_command(&mut direct, c);
        }

        let trace = Trace::record(&init, cmds);
        let replayed = trace.replay(&init).expect("replay on the recorded initial doc succeeds");
        prop_assert_eq!(replayed.bytes(), direct.bytes(), "replay reproduces the buffer");
        prop_assert_eq!(replayed.cursor().0, direct.cursor().0, "replay reproduces the cursor");

        let reparsed = Trace::from_text(&trace.to_text()).expect("trace text round-trips");
        let replayed2 = reparsed.replay(&init).expect("replay of the reparsed trace succeeds");
        prop_assert_eq!(replayed2.bytes(), direct.bytes(), "serialize→parse→replay is stable");
    }
}

proptest! {
    #![proptest_config(cases(256))]

    /// A constructed `EditList` is always sorted ascending and pairwise disjoint (touching-at-a-point is
    /// allowed); overlaps are rejected, never silently accepted.
    #[test]
    fn editlist_is_sorted_and_disjoint(raw in prop::collection::vec(edit(), 0..6)) {
        if let Ok(list) = EditList::new(raw) {
            let es = list.edits();
            for w in es.windows(2) {
                prop_assert!(
                    w[0].end().0 <= w[1].pos.0,
                    "edits overlap or are unsorted: {:?} then {:?}", w[0], w[1]
                );
            }
        }
    }

    /// Applying an edit list and then its inverse restores the original buffer exactly — the substrate every
    /// undo relies on. Holds for any buffer and any in-range edit list.
    #[test]
    fn apply_then_inverse_is_identity(
        buf in prop::collection::vec(any::<u8>(), 0..30),
        raw in prop::collection::vec(edit(), 0..5),
    ) {
        let Ok(list) = EditList::new(raw) else { return Ok(()); };
        prop_assume!(list.check_bounds(buf.len()).is_ok());
        let after = list.apply_to(&buf);
        let inverse = list.inverse(&buf);
        let restored = inverse.apply_to(&after);
        prop_assert_eq!(restored, buf, "inverse(apply(buf)) must equal buf");
    }
}

proptest! {
    #![proptest_config(cases(128))]

    /// Transaction atomicity (INV-TXN / F-001): a transaction applies fully or not at all. A rejected apply
    /// — stale base revision, or an edit out of range — leaves the document's bytes AND revision *exactly*
    /// unchanged (no partial mutation, no revision bump); a successful apply strictly advances the revision.
    #[test]
    fn failed_transaction_leaves_document_untouched(
        init in text(),
        raw in prop::collection::vec(edit(), 0..5),
        wrong_base in any::<bool>(),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let Ok(list) = EditList::new(raw) else { return Ok(()); };
        let in_range = list.check_bounds(doc.len()).is_ok();

        // A wrong base is any revision != current; the correct base is the document's own revision.
        let base = if wrong_base {
            Revision(doc.revision().0 + 1)
        } else {
            doc.revision()
        };
        let expected = if !wrong_base && in_range {
            list.apply_to(doc.bytes())
        } else {
            doc.bytes().to_vec()
        };
        let txn = Transaction::new(base, list, TransactionOrigin::UserInput);

        let bytes_before = doc.bytes().to_vec();
        let rev_before = doc.revision();
        match doc.apply(txn) {
            Ok(_) => {
                // Success is only possible with the correct base and in-range edits.
                prop_assert!(!wrong_base && in_range, "apply succeeded on an invalid transaction");
                prop_assert!(doc.revision() > rev_before, "a successful apply must advance the revision");
                prop_assert_eq!(doc.bytes(), expected.as_slice(), "apply produced the wrong buffer");
            }
            Err(_) => {
                // Atomicity: a rejected transaction changes nothing at all.
                prop_assert_eq!(doc.bytes(), bytes_before.as_slice(), "failed apply mutated the buffer");
                prop_assert_eq!(doc.revision(), rev_before, "failed apply advanced the revision");
            }
        }
    }

    /// Anchor-transform safety (INV-ANCHOR): after any in-range edit, every still-live anchor resolves to a
    /// position inside the document — a transformed anchor never points past the end. (The full affinity /
    /// span-delete semantics have their own example tests; this is the totality guarantee over random edits.)
    #[test]
    fn anchors_stay_in_bounds_across_edits(
        init in text(),
        specs in prop::collection::vec((0usize..40, bias(), policy()), 0..6),
        raw in prop::collection::vec(edit(), 0..4),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let ids: Vec<_> = specs
            .into_iter()
            .map(|(off, b, p)| doc.create_anchor(BytePos(off.min(doc.len())), b, p))
            .collect();

        let Ok(list) = EditList::new(raw) else { return Ok(()); };
        prop_assume!(list.check_bounds(doc.len()).is_ok());
        let txn = Transaction::new(doc.revision(), list, TransactionOrigin::UserInput);
        doc.apply(txn).expect("in-range transaction on the current revision applies");

        let len = doc.len();
        for id in ids {
            if let Some(r) = doc.resolve_anchor(id) {
                prop_assert!(
                    r.offset.0 <= len,
                    "anchor resolved to {} past end {}", r.offset.0, len
                );
            }
        }
    }
}

/// A buffer of short lines over a tiny alphabet, so the line rule meets empty lines, joins and splits.
fn lined() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop_oneof![Just(b'a'), Just(b'b'), Just(b'\n')], 0..40)
}

/// An edit over a `lined()` buffer, inserting from the same alphabet.
fn lined_edit() -> impl Strategy<Value = Edit> {
    let ins = prop::collection::vec(prop_oneof![Just(b'x'), Just(b'\n')], 0..4);
    (0usize..42, 0usize..6, ins).prop_map(|(p, d, b)| Edit::replace(ruse_core::BytePos(p), d, b))
}

/// The namespaces [`NsOp`] draws from (0 is [`AnchorNs::UNOWNED`]).
const NAMESPACES: u16 = 4;

/// One step of the namespace property: create an anchor in a namespace, remove one, clear a namespace,
/// or edit.
#[derive(Debug, Clone)]
enum NsOp {
    Create(u16, usize, Track),
    Remove(usize),
    Clear(u16),
    Edit(Vec<Edit>),
}

fn ns_op() -> impl Strategy<Value = NsOp> {
    prop_oneof![
        4 => (0..NAMESPACES, 0usize..45, track()).prop_map(|(n, o, t)| NsOp::Create(n, o, t)),
        1 => any::<usize>().prop_map(NsOp::Remove),
        1 => (0..NAMESPACES).prop_map(NsOp::Clear),
        2 => prop::collection::vec(lined_edit(), 0..4).prop_map(NsOp::Edit),
    ]
}

/// The five ways an anchor can follow an edit.
fn track() -> impl Strategy<Value = Track> {
    prop_oneof![
        Just(Track::Byte(Bias::Before)),
        Just(Track::Byte(Bias::After)),
        Just(Track::Line(LineGravity::Drop)),
        Just(Track::Line(LineGravity::Keep)),
        Just(Track::Line(LineGravity::Cursor)),
    ]
}

proptest! {
    #![proptest_config(cases(256))]

    /// INV-ANCHOR (#686, #758, #941): the store — offset-ordered, with shifts applied lazily per region —
    /// puts every anchor, across several transactions, exactly where the one-anchor rules do (`map_byte`
    /// for a byte anchor, [`LineMap`] for a line anchor), and flags a dropped line anchor.
    #[test]
    fn the_store_moves_each_anchor_by_the_one_anchor_rule(
        init in lined(),
        specs in prop::collection::vec((0usize..45, track()), 0..30),
        txns in prop::collection::vec(prop::collection::vec(lined_edit(), 0..5), 1..5),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let mut want: Vec<(AnchorId, usize, Track, bool)> = specs
            .into_iter()
            .map(|(off, t)| {
                let off = off.min(doc.len());
                let id = match t {
                    Track::Byte(b) => doc.create_anchor(BytePos(off), b, AnchorPolicy::Clamp),
                    Track::Line(g) => doc.create_line_anchor(BytePos(off), g),
                };
                (id, off, t, false)
            })
            .collect();
        for raw in txns {
            let Ok(list) = EditList::new(raw) else { continue };
            if list.check_bounds(doc.len()).is_err() {
                continue;
            }
            let old = doc.bytes().to_vec();
            doc.apply(Transaction::new(doc.revision(), list.clone(), TransactionOrigin::UserInput))
                .expect("in range");
            let map = LineMap::new(&old, doc.bytes(), &list);
            for w in &mut want {
                match w.2 {
                    Track::Byte(b) => w.1 = map_byte(&list, ruse_core::BytePos(w.1), b).0,
                    Track::Line(g) => match map.map(ruse_core::BytePos(w.1), g) {
                        Some(p) => w.1 = p.0,
                        None => {
                            w.1 = map.map(ruse_core::BytePos(w.1), LineGravity::Keep).expect("Keep never drops").0;
                            w.3 = true;
                        }
                    },
                }
            }
            for &(id, off, t, gone) in &want {
                let r = doc.resolve_anchor(id).expect("live");
                prop_assert_eq!(r.offset.0, off, "{:?} after {:?}", t, list.edits());
                if matches!(t, Track::Line(_)) {
                    prop_assert_eq!(r.invalidated, gone);
                }
            }
        }
    }

    /// RFC-0040 R5 (#942): after any mix of creations, removals, clears and edits, each namespace counts
    /// exactly its live anchors, every anchor stays in the namespace it was made in, and a clear frees
    /// exactly its own namespace's anchors.
    #[test]
    fn namespaces_count_and_clear_exactly_their_anchors(
        init in lined(),
        ops in prop::collection::vec(ns_op(), 1..40),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let mut live: Vec<(AnchorId, AnchorNs)> = Vec::new();
        let mut gone: Vec<AnchorId> = Vec::new();
        for op in ops {
            match op {
                NsOp::Create(ns, off, t) => {
                    let ns = AnchorNs::new(ns);
                    let at = BytePos(off.min(doc.len()));
                    let id = match t {
                        Track::Byte(b) => doc.create_anchor_in(ns, at, b, AnchorPolicy::Invalidate),
                        Track::Line(g) => doc.create_line_anchor_in(ns, at, g),
                    };
                    live.push((id, ns));
                }
                NsOp::Remove(i) => {
                    if !live.is_empty() {
                        let (id, _) = live.swap_remove(i % live.len());
                        prop_assert!(doc.remove_anchor(id));
                        gone.push(id);
                    }
                }
                NsOp::Clear(ns) => {
                    let ns = AnchorNs::new(ns);
                    let (cleared, kept): (Vec<_>, Vec<_>) = live.iter().partition(|(_, n)| *n == ns);
                    prop_assert_eq!(doc.clear_anchors(ns), cleared.len());
                    gone.extend(cleared.iter().map(|(id, _)| *id));
                    live = kept;
                }
                NsOp::Edit(raw) => {
                    let Ok(list) = EditList::new(raw) else { continue };
                    if list.check_bounds(doc.len()).is_ok() {
                        doc.apply(Transaction::new(doc.revision(), list, TransactionOrigin::UserInput))
                            .expect("in range");
                    }
                }
            }
            for n in 0..NAMESPACES {
                let ns = AnchorNs::new(n);
                let want = live.iter().filter(|(_, m)| *m == ns).count();
                prop_assert_eq!(doc.anchor_count_in(ns), want, "namespace {}", n);
            }
            prop_assert_eq!(doc.anchor_count(), live.len());
            for &(id, ns) in &live {
                prop_assert!(doc.resolve_anchor(id).is_some());
                prop_assert_eq!(doc.anchor_namespace(id), Some(ns), "an anchor left its namespace");
            }
            for &id in &gone {
                prop_assert!(doc.resolve_anchor(id).is_none(), "a removed or cleared id resolves");
                prop_assert_eq!(doc.anchor_namespace(id), None);
            }
            doc.assert_invariants();
        }
        // A replacement (`:e!`, a terminal snapshot; RFC-0040 R2) starts with every namespace empty, and
        // no id from before resolves or names a namespace.
        let doc = Document::replacing(doc, b"ab\nab".to_vec(), TransactionOrigin::Reload);
        for n in 0..NAMESPACES {
            prop_assert_eq!(doc.anchor_count_in(AnchorNs::new(n)), 0, "namespace {} after replacing", n);
        }
        for &(id, _) in &live {
            prop_assert!(doc.resolve_anchor(id).is_none());
            prop_assert_eq!(doc.anchor_namespace(id), None);
        }
        doc.assert_invariants();
    }

    /// The byte rule keeps the order of anchors of one bias, and at one offset `Before` never lands
    /// past `After` (anchor-store §3, #941): a same-bias range never inverts.
    #[test]
    fn the_byte_rule_is_monotonic_per_bias(
        raw in prop::collection::vec(lined_edit(), 0..6),
        a in 0usize..45,
        b in 0usize..45,
    ) {
        let Ok(list) = EditList::new(raw) else { return Ok(()); };
        let (a, b) = (a.min(b), a.max(b));
        for bias in [Bias::Before, Bias::After] {
            prop_assert!(map_byte(&list, ruse_core::BytePos(a), bias) <= map_byte(&list, ruse_core::BytePos(b), bias));
        }
        prop_assert!(map_byte(&list, ruse_core::BytePos(a), Bias::Before) <= map_byte(&list, ruse_core::BytePos(a), Bias::After));
    }

    /// The line rule lands in the new text, on a char boundary, and a position on a line no edit
    /// touches keeps its column (nvim's `mark_adjust` moves only line numbers).
    #[test]
    fn the_line_rule_stays_in_bounds_and_keeps_untouched_columns(
        init in text(),
        raw in prop::collection::vec(edit(), 0..4),
        o in 0usize..40,
    ) {
        let Ok(list) = EditList::new(raw) else { return Ok(()); };
        prop_assume!(list.check_bounds(init.len()).is_ok());
        let new = list.apply_to(&init);
        let map = LineMap::new(&init, &new, &list);
        let mut o = o.min(init.len());
        while o < init.len() && o > 0 && (init[o] & 0xC0) == 0x80 {
            o -= 1; // positions rest on char boundaries
        }
        let utf8 = std::str::from_utf8(&new).is_ok();
        for g in [LineGravity::Drop, LineGravity::Keep, LineGravity::Cursor] {
            if let Some(ruse_core::BytePos(p)) = map.map(ruse_core::BytePos(o), g) {
                prop_assert!(p <= new.len());
                // Edits of raw bytes can break UTF-8; on valid text the result is a char boundary.
                prop_assert!(!utf8 || new.is_empty() || p == new.len() || (new[p] & 0xC0) != 0x80);
            }
        }
        // A line strictly between edits (no edit within a line of it) keeps its column.
        let ls = ruse_core::pos::line_start(&init, ruse_core::BytePos(o)).0;
        let le = ruse_core::pos::line_end(&init, ruse_core::BytePos(o)).0;
        let near = list.edits().iter().any(|e| e.pos.0 <= le + 1 && e.end().0 + 1 >= ls);
        if !near && std::str::from_utf8(&init).is_ok() && std::str::from_utf8(&new).is_ok() {
            let p = map.map(ruse_core::BytePos(o), LineGravity::Drop).expect("an untouched line is not deleted").0;
            prop_assert_eq!(p - ruse_core::pos::line_start(&new, ruse_core::BytePos(p)).0, o - ls);
        }
    }
}

/// Pieces of hard text (#909): wide CJK and Hangul, combining sequences, a ZWJ emoji family, a flag pair,
/// a conjoining-jamo syllable, tabs and line breaks — the clusters a cursor must never split.
const HARD: &[&str] = &[
    "가",
    "漢字",
    "e\u{301}",
    "a\u{301}\u{302}",
    "👨\u{200d}👩\u{200d}👧",
    "🇰🇷",
    "\u{1100}\u{1161}\u{11a8}",
    "\t",
    "\n",
    "a",
    " ",
];

/// Chars to type, each a cluster of its own: a lone flag letter or a leading jamo joins the text after the
/// caret into one cluster around it, and a mark or joiner typed at a line start joins the line above once
/// a `<BS>` removes the break, so those are the starting buffer's business, not the typist's.
const TYPED: &[char] = &['가', '漢', 'e', '👨', '\t', '\n', 'a', ' '];

/// A buffer built from [`HARD`] pieces.
fn hard_text() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop::sample::select(HARD), 0..16).prop_map(|ps| ps.concat().into_bytes())
}

/// The extended grapheme cluster boundaries of `s` (UAX #29), as byte offsets including the end.
fn cluster_boundaries(s: &str) -> Vec<usize> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut b: Vec<usize> = s.grapheme_indices(true).map(|(i, _)| i).collect();
    b.push(s.len());
    b
}

/// A motion a key can move the cursor by (a text object selects, it is no bare move: it maps to `h`).
fn bare_motion() -> impl Strategy<Value = Motion> {
    motion().prop_map(|m| {
        let object = matches!(
            m,
            Motion::InnerWord
                | Motion::AWord
                | Motion::InnerBigWord
                | Motion::ABigWord
                | Motion::InnerParagraph
                | Motion::AParagraph
                | Motion::InnerSentence
                | Motion::ASentence
                | Motion::Pair { .. }
                | Motion::Quote { .. }
        );
        if object {
            Motion::Left
        } else {
            m
        }
    })
}

/// Run `cmds` over `init` and check that the cursor rests on a cluster boundary whenever it rests ON a
/// character (Normal mode; in Insert it is an insertion point, and a typed char may join the text after it
/// into one cluster, as a lone flag letter typed before a flag does).
fn rests_on_clusters(init: Vec<u8>, cmds: &[Command]) -> Result<(), TestCaseError> {
    let mut st = EditorState::new(init);
    for c in cmds {
        apply_command(&mut st, c);
        if st.mode() != Mode::Normal {
            continue;
        }
        let s = std::str::from_utf8(st.bytes()).expect("valid UTF-8");
        let b = cluster_boundaries(s);
        prop_assert!(
            b.binary_search(&st.cursor().0).is_ok(),
            "cursor {} inside a cluster of {:?} after {:?}",
            st.cursor().0,
            s,
            c
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(256))]

    /// The cursor never rests inside a user-perceived character (F-002, #909): after any motion, `x`,
    /// undo or `<Esc>` over wide, combining, ZWJ and flag text, it sits on an extended grapheme cluster
    /// boundary. (`e`/`E` landed on a combining mark before #909.)
    #[test]
    fn motions_rest_on_a_cluster_boundary(
        init in hard_text(),
        cmds in prop::collection::vec(prop_oneof![
            6 => (1u32..3, bare_motion()).prop_map(|(n, m)| Command::Move(n, m)),
            1 => (1u32..3).prop_map(Command::DeleteUnder),
            1 => Just(Command::EnterInsert),
            1 => Just(Command::EnterNormal),
            1 => Just(Command::Undo),
        ], 0..30),
    ) {
        rests_on_clusters(init, &cmds)?;
    }

    /// The same over edits that delete or type one char at a time (`X`, Insert `<BS>`, typing): `<BS>`
    /// deleted one code point, half a flag or a base without its marks, before #909.
    #[test]
    fn edits_rest_on_a_cluster_boundary(
        init in hard_text(),
        cmds in prop::collection::vec(prop_oneof![
            4 => (1u32..3, bare_motion()).prop_map(|(n, m)| Command::Move(n, m)),
            1 => (1u32..3).prop_map(Command::DeleteUnder),
            1 => Just(Command::DeleteBack),
            1 => prop::sample::select(TYPED).prop_map(Command::InsertChar),
            1 => Just(Command::EnterInsert),
            1 => Just(Command::EnterNormal),
            1 => Just(Command::Undo),
        ], 0..30),
    ) {
        rests_on_clusters(init, &cmds)?;
    }
}

/// One step of the undo-bound property: a change (synced first or not), an undo move, or new limits.
#[derive(Clone, Debug)]
enum UndoOp {
    Change(Edit, bool),
    Undo,
    Redo,
    Older,
    Newer,
    Limits(UndoLimits),
}

fn undo_limits() -> impl Strategy<Value = UndoLimits> {
    (
        prop_oneof![Just(None), (0u32..5).prop_map(Some)],
        prop_oneof![Just(None), (0usize..600).prop_map(Some)],
    )
        .prop_map(|(levels, bytes)| UndoLimits { levels, bytes })
}

fn undo_op() -> impl Strategy<Value = UndoOp> {
    prop_oneof![
        6 => (edit(), any::<bool>()).prop_map(|(e, s)| UndoOp::Change(e, s)),
        2 => Just(UndoOp::Undo),
        1 => Just(UndoOp::Redo),
        1 => Just(UndoOp::Older),
        1 => Just(UndoOp::Newer),
        1 => undo_limits().prop_map(UndoOp::Limits),
    ]
}

proptest! {
    #![proptest_config(cases(256))]

    /// The undo bound (RFC-0026 §1): random changes and undo moves under random limits keep the tree
    /// valid, the text equal to the text its current state was made with (so every kept state still
    /// replays to its own text), the level and byte counts within the bound after each change (only the
    /// current group may stay past the byte budget), and the newest change undoable unless
    /// `'undolevels'` is negative.
    #[test]
    fn the_undo_bound_keeps_a_valid_replayable_tree(
        init in text(),
        limits in undo_limits(),
        ops in prop::collection::vec(undo_op(), 0..80),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init.clone());
        doc.set_undo_limits(limits);
        let mut texts = std::collections::HashMap::new();
        texts.insert(doc.history().current_seq(), init);
        for op in &ops {
            match op {
                UndoOp::Change(e, sync) => {
                    let Ok(list) = EditList::new(vec![e.clone()]) else { continue };
                    if *sync {
                        doc.sync_undo();
                    }
                    let hint = if *sync { GroupHint::BreakBefore } else { GroupHint::Continue };
                    let txn = Transaction::new(doc.revision(), list, TransactionOrigin::UserInput)
                        .with_hint(hint);
                    let before = doc.history().current_seq();
                    if doc.apply(txn).is_err() {
                        continue;
                    }
                    let h = doc.history();
                    // An empty edit list makes no state, so nothing is bounded until the next one.
                    if h.current_seq() == before {
                        continue;
                    }
                    texts.insert(h.current_seq(), doc.bytes().to_vec());
                    let l = h.limits();
                    match l.levels {
                        Some(n) => {
                            prop_assert!(h.group_count() <= n as usize + 1, "{} levels kept", h.group_count());
                            prop_assert!(h.group_count() >= 1, "the newest change was dropped");
                        }
                        None => prop_assert_eq!(h.group_count(), 0, "a negative 'undolevels' keeps a level"),
                    }
                    if let Some(b) = l.bytes {
                        prop_assert!(
                            h.payload_bytes() <= b || h.group_count() <= 1,
                            "{} bytes in {} levels past a budget of {}", h.payload_bytes(), h.group_count(), b
                        );
                    }
                }
                UndoOp::Undo => {
                    doc.undo();
                }
                UndoOp::Redo => {
                    doc.redo();
                }
                UndoOp::Older => {
                    doc.undo_chronological(true);
                }
                UndoOp::Newer => {
                    doc.undo_chronological(false);
                }
                UndoOp::Limits(l) => doc.set_undo_limits(*l),
            }
            doc.assert_invariants();
            let seq = doc.history().current_seq();
            prop_assert_eq!(Some(doc.bytes()), texts.get(&seq).map(Vec::as_slice), "the text of state {:?}", seq);
        }
        // Undo as far as it goes: it ends at the root, the oldest kept state, with that state's text.
        if doc.history().limits().levels != Some(0) {
            let mut guard = 0;
            while doc.undo().is_some() {
                guard += 1;
                prop_assert!(guard < 1000, "undo did not terminate");
            }
            let root = doc.history().root_seq();
            prop_assert_eq!(doc.history().current_seq(), root, "undo stops at the root");
            prop_assert_eq!(Some(doc.bytes()), texts.get(&root).map(Vec::as_slice), "the root's text");
        }
    }
}

/// One step of the snapshot property: an edit (several edits in one transaction), an undo, a redo, a read
/// of the line starts (so the next change carries them, or with none between two changes scans), or a
/// snapshot kept to the end.
#[derive(Clone, Debug)]
enum SnapOp {
    Edit(Vec<Edit>),
    Undo,
    Redo,
    Read,
    Snapshot,
}

fn snap_op() -> impl Strategy<Value = SnapOp> {
    prop_oneof![
        4 => prop::collection::vec(lined_edit(), 1..4).prop_map(SnapOp::Edit),
        1 => Just(SnapOp::Undo),
        1 => Just(SnapOp::Redo),
        1 => Just(SnapOp::Read),
        2 => Just(SnapOp::Snapshot),
    ]
}

/// One past every `\n`, after `0`: the line starts of `b` by a plain scan.
fn scanned_starts(b: &[u8]) -> Vec<usize> {
    std::iter::once(0)
        .chain(
            b.iter()
                .enumerate()
                .filter(|&(_, &c)| c == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect()
}

proptest! {
    #![proptest_config(cases(256))]

    /// INV-QUERY-SNAPSHOT with the line index (D-080, RFC-0039 slice 1): across random edits, undos and
    /// redos, every snapshot taken along the way still reads its own id, revision, text and lines, and each
    /// one's lines equal a fresh scan of its text, whether the document carried them or scanned.
    #[test]
    fn snapshots_keep_their_text_and_lines_under_later_edits(
        init in lined(),
        ops in prop::collection::vec(snap_op(), 0..40),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let mut held = vec![(doc.snapshot(), doc.revision(), doc.bytes().to_vec())];
        for op in &ops {
            match op {
                SnapOp::Edit(raw) => {
                    let Ok(list) = EditList::new(raw.clone()) else { continue };
                    if list.check_bounds(doc.len()).is_err() {
                        continue;
                    }
                    doc.sync_undo();
                    doc.apply(Transaction::new(doc.revision(), list, TransactionOrigin::UserInput))
                        .expect("in range");
                }
                SnapOp::Undo => {
                    doc.undo();
                }
                SnapOp::Redo => {
                    doc.redo();
                }
                SnapOp::Read => {
                    let _ = doc.line_starts();
                }
                SnapOp::Snapshot => {
                    held.push((doc.snapshot(), doc.revision(), doc.bytes().to_vec()));
                }
            }
            for (snap, rev, text) in &held {
                prop_assert_eq!(snap.id(), DocumentId::FIRST);
                prop_assert_eq!(snap.revision(), *rev);
                prop_assert_eq!(snap.bytes(), text.as_slice());
                let want = scanned_starts(text);
                prop_assert_eq!(snap.line_starts(), want.as_slice(), "lines at {:?}", rev);
                prop_assert_eq!(snap.line_count(), want.len());
                for at in 0..=text.len() + 1 {
                    prop_assert_eq!(snap.line_of(BytePos(at)), ruse_core::pos::line_of(text, BytePos(at)));
                }
                for l in 0..=want.len() + 1 {
                    prop_assert_eq!(snap.nth_line_start(l), ruse_core::pos::nth_line_start(text, l));
                }
            }
            let fresh = scanned_starts(doc.bytes());
            prop_assert_eq!(doc.line_starts(), fresh.as_slice());
        }
    }
}

/// One step of the edits-since properties (RFC-0051) on a bare `Document`.
#[derive(Debug, Clone)]
enum RingOp {
    /// A transaction of up to four edits (an empty list is an empty transaction), with an undo sync first.
    Change(Vec<Edit>, bool),
    Undo,
    Redo,
    /// `g-` / `g+`, `n` times (`:earlier n` / `:later n`).
    Chrono(bool, u8),
    /// Vim `U`.
    LineUndo,
    Limits(UndoLimits),
    /// An `'autoread'` reload, `:e!` under `'undoreload'`, and a replacing document.
    Reload(Vec<u8>),
    Reread(Vec<u8>),
    Replace(Vec<u8>),
    /// An anchor planted at the current revision: (offset, bias, policy).
    Plant(usize, Bias, AnchorPolicy),
}

fn ring_op() -> impl Strategy<Value = RingOp> {
    prop_oneof![
        8 => (prop::collection::vec(edit(), 0..4), any::<bool>()).prop_map(|(e, s)| RingOp::Change(e, s)),
        2 => Just(RingOp::Undo),
        1 => Just(RingOp::Redo),
        1 => (any::<bool>(), 1u8..4).prop_map(|(o, n)| RingOp::Chrono(o, n)),
        1 => Just(RingOp::LineUndo),
        1 => undo_limits().prop_map(RingOp::Limits),
        1 => text().prop_map(RingOp::Reload),
        1 => text().prop_map(RingOp::Reread),
        1 => text().prop_map(RingOp::Replace),
        3 => (0usize..40, bias(), policy()).prop_map(|(o, b, p)| RingOp::Plant(o, b, p)),
    ]
}

/// The text at each revision seen, and the revision below which no answer may span (the last replace or
/// re-read).
struct Seen {
    texts: std::collections::BTreeMap<Revision, Vec<u8>>,
    floor: Revision,
}

impl Seen {
    fn new(doc: &Document) -> Seen {
        let mut texts = std::collections::BTreeMap::new();
        texts.insert(doc.revision(), doc.bytes().to_vec());
        Seen {
            texts,
            floor: doc.revision(),
        }
    }

    /// RFC-0051 criterion 1 and 3: every base since the floor and within the bound answers, and composes:
    /// its lists applied in order to the text at that base give the current text; no base below answers.
    fn check(&mut self, doc: &Document) -> Result<(), TestCaseError> {
        let now = doc.revision();
        self.texts.insert(now, doc.bytes().to_vec());
        let kept = Revision(now.0.saturating_sub(ruse_core::MAX_KEPT_LISTS as u64)).max(self.floor);
        for (&base, text) in &self.texts {
            // Every answer composes, whatever the base; an answer below the floor is wrong, and a base
            // since the floor and within the bound must answer.
            let Some(es) = doc.edits_since(base) else {
                prop_assert!(
                    base < kept,
                    "{:?} is kept but answers None at {:?}",
                    base,
                    now
                );
                continue;
            };
            prop_assert!(
                base >= self.floor,
                "{:?} below the floor {:?} answers",
                base,
                self.floor
            );
            prop_assert_eq!((es.base(), es.result()), (base, now));
            let carried = es.lists().iter().fold(text.clone(), |t, l| l.apply_to(&t));
            prop_assert_eq!(
                carried.as_slice(),
                doc.bytes(),
                "from {:?} to {:?}",
                base,
                now
            );
        }
        Ok(())
    }
}

/// RFC-0051 criterion 2: an anchor planted at `base` resolves where `EditsSince::map` carries its offset,
/// invalidation included, whenever `edits_since(base)` answers.
fn check_planted(
    doc: &Document,
    planted: &[(AnchorId, Revision, usize, Bias, AnchorPolicy)],
) -> Result<(), TestCaseError> {
    for &(id, base, off, bias, policy) in planted {
        let Some(es) = doc.edits_since(base) else {
            continue;
        };
        let r = doc
            .resolve_anchor(id)
            .ok_or_else(|| TestCaseError::fail("an anchor is gone while its base still answers"))?;
        let (at, inside) = es.map(BytePos(off), bias);
        prop_assert_eq!(
            r.offset,
            at,
            "{:?} {:?} at {} from {:?}",
            bias,
            policy,
            off,
            base
        );
        prop_assert_eq!(
            r.invalidated,
            inside && policy == AnchorPolicy::Invalidate,
            "{:?} {:?} at {}",
            bias,
            policy,
            off
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(256))]

    /// RFC-0051 (D-094), criteria 1-3 on a bare Document: through transactions, empty transactions, undo,
    /// redo, `g-`/`g+` (`:earlier`/`:later`), `U`, any undo bound, an `'autoread'` reload, `:e!` under
    /// `'undoreload'` and a replacing document, `edits_since` composes from every kept base, answers
    /// nothing across a replace or a re-read, and carries a planted anchor exactly as the store does.
    #[test]
    fn edits_since_composes_and_agrees_with_the_store(
        init in text(),
        ops in prop::collection::vec(ring_op(), 0..60),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        let mut seen = Seen::new(&doc);
        let mut planted = Vec::new();
        for op in ops {
            match op {
                RingOp::Change(edits, sync) => {
                    let Ok(list) = EditList::new(edits) else { continue };
                    if sync {
                        doc.sync_undo();
                    }
                    let _ = doc.apply(Transaction::new(doc.revision(), list, TransactionOrigin::UserInput));
                }
                RingOp::Undo => { doc.undo(); }
                RingOp::Redo => { doc.redo(); }
                RingOp::Chrono(older, n) => {
                    for _ in 0..n {
                        doc.undo_chronological(older);
                    }
                }
                RingOp::LineUndo => { doc.line_undo_tracked(BytePos(0), TransactionOrigin::UserInput, &mut []); }
                RingOp::Limits(l) => doc.set_undo_limits(l),
                RingOp::Reload(b) => { doc.reload_tracked(b, &mut []); }
                RingOp::Reread(b) => {
                    doc.reread_undoable(b, BytePos(0), &mut []);
                    seen.floor = doc.revision();
                }
                RingOp::Replace(b) => {
                    let prev = std::mem::replace(&mut doc, Document::new(DocumentId::FIRST, Vec::new()));
                    doc = Document::replacing(prev, b, TransactionOrigin::Reload);
                    seen.floor = doc.revision();
                }
                RingOp::Plant(off, bias, policy) => {
                    let off = off.min(doc.len());
                    let id = doc.create_anchor(BytePos(off), bias, policy);
                    planted.push((id, doc.revision(), off, bias, policy));
                }
            }
            seen.check(&doc)?;
            check_planted(&doc, &planted)?;
        }
    }

    /// RFC-0051 criterion 1 through the editor: Vim commands (the final newline kept, Visual, paste, undo,
    /// `U`, `g-`/`g+`) from text or from the emptied buffer, where a command that adds nothing takes back
    /// the line it made (`retract_tracked`): every kept base composes, and a planted anchor agrees.
    #[test]
    fn edits_since_composes_through_editor_commands(
        init in text(),
        empty in any::<bool>(),
        cmds in prop::collection::vec(prop_oneof![
            6 => command(),
            1 => Just(Command::UndoOlder),
            1 => Just(Command::UndoNewer),
            1 => Just(Command::LineUndo),
            // `gi`: on the emptied buffer, the line it makes is taken back (`retract_tracked`).
            1 => Just(Command::InsertAtLastInsert),
        ], 0..50),
        plant in prop::collection::vec((0usize..40, bias(), policy()), 0..4),
    ) {
        let mut st = EditorState::new(if empty { Vec::new() } else { init });
        let mut seen = Seen::new(st.doc());
        let mut planted = Vec::new();
        for (i, c) in cmds.iter().enumerate() {
            if let Some(&(off, bias, policy)) = plant.get(i) {
                let off = off.min(st.doc().len());
                let id = st.doc_mut().create_anchor(BytePos(off), bias, policy);
                planted.push((id, st.doc().revision(), off, bias, policy));
            }
            apply_command(&mut st, c);
            seen.check(st.doc())?;
            check_planted(st.doc(), &planted)?;
        }
    }
}

/// RFC-0051: a command on the emptied buffer that changes nothing (`gi`, #1364) makes the buffer's line
/// and takes it back (`retract_tracked`, a `reapply`): two revisions, both kept, composing back to the
/// empty text.
#[test]
fn a_retracted_line_is_two_kept_lists() {
    let mut st = EditorState::new(Vec::new());
    apply_command(&mut st, &Command::EnterInsert);
    apply_command(&mut st, &Command::EnterNormal);
    assert_eq!(st.doc().revision(), Revision::ZERO);
    apply_command(&mut st, &Command::InsertAtLastInsert);
    apply_command(&mut st, &Command::EnterNormal);
    assert_eq!(
        st.doc().revision(),
        Revision(2),
        "the line was made and taken back"
    );
    assert!(st.bytes().is_empty());
    assert!(!st.doc().is_modified());
    let es = st.doc().edits_since(Revision::ZERO).expect("kept");
    assert_eq!(es.lists().len(), 2);
    assert_eq!(es.lists()[0].apply_to(b""), b"\n");
    let back = es.lists().iter().fold(Vec::new(), |t, l| l.apply_to(&t));
    assert!(back.is_empty());
}
