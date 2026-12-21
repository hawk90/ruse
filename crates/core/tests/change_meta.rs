//! Change causes and the change-metadata record (RFC-0040 R6, D-081, #949): one [`ChangeMeta`] per
//! revision bump on every path, stamped with the cause set when the change was made, off by default, and
//! the same cause on the journal's [`ruse_core::ChangeEntry`].

#![allow(
    clippy::disallowed_methods,
    reason = "INV-TXN: the test drives a bare Document's change record on every mutating path"
)]

use proptest::prelude::*;
use ruse_core::{
    BufferKind, BytePos, Cause, CauseSeq, ChangeDrain, ChangeMeta, Document, DocumentId, Edit,
    EditList, Revision, Transaction, TransactionOrigin, Workspace,
};

/// `n` cases, scaled by `RUSE_PROPTEST_SCALE` for the scheduled deep tier (#920).
fn cases(n: u32) -> ProptestConfig {
    let scale = std::env::var("RUSE_PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    ProptestConfig {
        cases: n.saturating_mul(scale),
        ..ProptestConfig::default()
    }
}

#[derive(Clone, Debug)]
enum Op {
    /// A new input: the next cause.
    Cause,
    Insert(usize, bool),
    Delete(usize),
    Empty,
    Undo,
    Redo,
    Older,
    Sync,
    LineUndo(usize),
    /// `Document::replacing` (a re-read, a terminal snapshot).
    Replace(usize),
    Drain,
}

fn op(replace: bool) -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => Just(Op::Cause),
        4 => (0usize..40, any::<bool>()).prop_map(|(at, nl)| Op::Insert(at, nl)),
        2 => (0usize..40).prop_map(Op::Delete),
        1 => Just(Op::Empty),
        2 => Just(Op::Undo),
        2 => Just(Op::Redo),
        1 => Just(Op::Older),
        1 => Just(Op::Sync),
        1 => (0usize..40).prop_map(Op::LineUndo),
        1 => (0usize..5).prop_map(move |n| if replace { Op::Replace(n) } else { Op::Drain }),
        2 => Just(Op::Drain),
    ]
}

fn txn(doc: &Document, edit: Edit) -> Transaction {
    txn_by(doc, edit, TransactionOrigin::UserInput)
}

fn txn_by(doc: &Document, edit: Edit, origin: TransactionOrigin) -> Transaction {
    Transaction::new(doc.revision(), EditList::new(vec![edit]).unwrap(), origin)
}

/// The origin each op's changes carry (INV-ORIGIN, #2476): an undo move's are its nodes', made by an
/// insert (user input), a delete (a macro) or `U` (user input); an empty transaction makes no node.
fn origins(op: &Op) -> &'static [TransactionOrigin] {
    use TransactionOrigin::{Lsp, Macro, Reload, UserInput};
    match op {
        Op::Insert(..) | Op::LineUndo(_) => &[UserInput],
        Op::Delete(_) => &[Macro],
        Op::Empty => &[Lsp],
        Op::Undo | Op::Redo | Op::Older => &[UserInput, Macro],
        Op::Replace(_) => &[Reload],
        Op::Cause | Op::Sync | Op::Drain => &[],
    }
}

/// Run `op`; a drain moves the record onto `out`.
fn run(doc: &mut Document, seq: &mut CauseSeq, op: &Op, out: &mut Vec<ChangeMeta>) {
    match op {
        Op::Cause => doc.set_cause(Some(seq.next_cause())),
        Op::Insert(at, nl) => {
            let at = (*at).min(doc.len());
            let s: &[u8] = if *nl { b"a\n" } else { b"b" };
            doc.apply(txn(doc, Edit::insert(BytePos(at), s.to_vec())))
                .unwrap();
        }
        Op::Delete(at) => {
            if !doc.is_empty() {
                let at = (*at).min(doc.len() - 1);
                doc.apply(txn_by(
                    doc,
                    Edit::delete(BytePos(at), 1),
                    TransactionOrigin::Macro,
                ))
                .unwrap();
            }
        }
        Op::Empty => {
            doc.apply(Transaction::new(
                doc.revision(),
                EditList::new(Vec::new()).unwrap(),
                TransactionOrigin::Lsp,
            ))
            .unwrap();
        }
        Op::Undo => {
            doc.undo();
        }
        Op::Redo => {
            doc.redo();
        }
        Op::Older => {
            doc.undo_chronological(true);
        }
        Op::Sync => doc.sync_undo(),
        Op::LineUndo(at) => {
            let at = (*at).min(doc.len());
            doc.line_undo_tracked(BytePos(at), TransactionOrigin::UserInput, &mut []);
        }
        Op::Replace(n) => {
            let prev = std::mem::replace(doc, Document::new(DocumentId::FIRST, Vec::new()));
            *doc = Document::replacing(
                prev,
                "r\n".repeat(*n).into_bytes(),
                TransactionOrigin::Reload,
            );
        }
        Op::Drain => {
            assert_eq!(doc.drain_change_meta(out), 0, "nothing past the cap here");
        }
    }
}

proptest! {
    #![proptest_config(cases(256))]

    /// Any run of edits, empty transactions, undo moves, `U` and replaces, with new causes and drains
    /// anywhere: the record holds one entry per revision bump, chained from the start revision to the
    /// current one, each stamped with the cause set when it was made (so the causes never go down
    /// along the chain), and with the origin of what made it.
    #[test]
    fn every_revision_bump_is_recorded_once_with_its_cause(
        init in prop::collection::vec(prop_oneof![Just(b'x'), Just(b'\n')], 0..20),
        ops in prop::collection::vec(op(true), 0..60),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, init);
        doc.record_change_meta(true);
        let mut seq = CauseSeq::new();
        let start = doc.revision();
        let mut out = Vec::new();
        for op in &ops {
            let (before, len) = (doc.revision(), out.len());
            let cause = doc.cause();
            run(&mut doc, &mut seq, op, &mut out);
            doc.drain_change_meta(&mut out);
            let made = &out[len..];
            prop_assert_eq!(
                made.len() as u64,
                doc.revision().0 - before.0,
                "one entry per bump for {:?}", op
            );
            for m in made {
                prop_assert_eq!(m.cause, cause, "{:?} carries the cause set before it", op);
                prop_assert!(origins(op).contains(&m.origin), "{:?} recorded {:?}", op, m.origin);
            }
        }
        let mut at = start;
        let mut last: Option<Cause> = None;
        for m in &out {
            prop_assert_eq!(m.base_revision, at);
            prop_assert!(m.result_revision > m.base_revision);
            at = m.result_revision;
            prop_assert!(m.cause >= last, "causes only grow along the chain");
            last = m.cause;
        }
        prop_assert_eq!(at, doc.revision());
    }

    /// Without replaces (which restart the journal's log), the journal's entries carry the same causes
    /// as the record, revision for revision.
    #[test]
    fn the_journal_entries_carry_the_same_causes(
        ops in prop::collection::vec(op(false), 0..60),
    ) {
        let mut doc = Document::new(DocumentId::FIRST, b"ab\ncd\n".to_vec());
        doc.record_change_meta(true);
        doc.record_changes(true);
        let ChangeDrain::Checkpoint { .. } = doc.drain_changes() else {
            panic!("the journal's log starts with a checkpoint");
        };
        let mut seq = CauseSeq::new();
        let mut metas = Vec::new();
        let mut entries = Vec::new();
        for op in &ops {
            run(&mut doc, &mut seq, op, &mut metas);
            match doc.drain_changes() {
                ChangeDrain::Changes(v) => entries.extend(v),
                ChangeDrain::Checkpoint { reason, .. } => panic!("{reason:?}"),
            }
        }
        doc.drain_change_meta(&mut metas);
        prop_assert_eq!(entries.len(), metas.len());
        for (e, m) in entries.iter().zip(&metas) {
            prop_assert_eq!(e.result_revision, m.result_revision);
            prop_assert_eq!(e.cause, m.cause);
            prop_assert_eq!(e.origin, m.origin);
        }
    }

    /// A cause is never reused: every one a counter gives is greater than the one before.
    #[test]
    fn causes_are_monotonic(n in 1usize..2000) {
        let mut seq = CauseSeq::new();
        let mut last = seq.next_cause();
        for _ in 1..n {
            let c = seq.next_cause();
            prop_assert!(c > last);
            prop_assert_eq!(c.get(), last.get() + 1);
            last = c;
        }
    }
}

#[test]
fn the_record_is_off_by_default() {
    let mut doc = Document::new(DocumentId::FIRST, b"a\n".to_vec());
    assert!(!doc.is_recording_change_meta());
    doc.apply(txn(&doc, Edit::insert(BytePos(0), b"x".to_vec())))
        .unwrap();
    let mut out = Vec::new();
    assert_eq!(doc.drain_change_meta(&mut out), 0);
    assert!(out.is_empty());
    let ws = Workspace::new("a\n");
    assert!(!ws.is_recording_change_meta());
    assert!(!ws.focused().doc.is_recording_change_meta());
    assert_eq!(ws.cause(), None);
}

#[test]
fn the_record_is_bounded_and_counts_what_it_drops() {
    let mut doc = Document::new(DocumentId::FIRST, Vec::new());
    doc.record_change_meta(true);
    let extra = 3;
    for _ in 0..ruse_core::CHANGE_META_CAP + extra {
        doc.apply(txn(&doc, Edit::insert(BytePos(0), b"x".to_vec())))
            .unwrap();
    }
    let mut out = Vec::new();
    assert_eq!(doc.drain_change_meta(&mut out), extra as u64);
    assert_eq!(out.len(), ruse_core::CHANGE_META_CAP);
    assert_eq!(out[0].base_revision, Revision::ZERO, "the oldest are kept");
}

/// The workspace stamps its cause on every buffer, a buffer made later included, and records the
/// metadata of every buffer but a terminal's (a terminal's lines are no edit, INV-BUFFER-KIND).
#[test]
fn the_workspace_stamps_every_buffer_and_records_normal_ones() {
    let mut ws = Workspace::new("a\n");
    let first = ws.focused_buffer();
    let mut seq = CauseSeq::new();
    ws.record_change_meta(true);
    let c1 = seq.next_cause();
    ws.set_cause(c1);
    let second = ws.add_buffer("b\n", None);
    let term = ws.add_buffer_of(BufferKind::Terminal, "$ \n", None);
    for id in [first, second, term] {
        assert_eq!(ws.document(id).unwrap().cause(), Some(c1), "{id:?}");
    }
    assert!(ws.document(first).unwrap().is_recording_change_meta());
    assert!(ws.document(second).unwrap().is_recording_change_meta());
    assert!(!ws.document(term).unwrap().is_recording_change_meta());
    let c2 = seq.next_cause();
    ws.set_cause(c2);
    for id in [first, second] {
        let mut guard = ws.document_mut(id).unwrap();
        let doc = guard.unguarded();
        doc.apply(txn(doc, Edit::insert(BytePos(0), b"x".to_vec())))
            .unwrap();
        let mut out = Vec::new();
        doc.drain_change_meta(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cause, Some(c2));
        assert_eq!(out[0].origin, TransactionOrigin::UserInput);
    }
    ws.record_change_meta(false);
    assert!(!ws.document(first).unwrap().is_recording_change_meta());
}

/// A buffer wiped before the drain still hands over what it recorded, first.
#[test]
fn a_wiped_buffer_hands_its_record_to_the_next_drain() {
    let mut ws = Workspace::new("a\n");
    ws.record_change_meta(true);
    let mut seq = CauseSeq::new();
    let c = seq.next_cause();
    ws.set_cause(c);
    let other = ws.add_buffer("b\n", None);
    let mut guard = ws.document_mut(other).unwrap();
    let doc = guard.unguarded();
    doc.apply(txn(doc, Edit::insert(BytePos(0), b"x".to_vec())))
        .unwrap();
    assert!(ws.remove_buffer(other));
    let mut scratch = Vec::new();
    let mut seen = Vec::new();
    ws.drain_change_meta(&mut scratch, |id, metas, dropped| {
        seen.push((id, metas.to_vec(), dropped));
    });
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, other);
    assert_eq!(seen[0].1.len(), 1);
    assert_eq!(seen[0].1[0].cause, Some(c));
    ws.drain_change_meta(&mut scratch, |_, _, _| panic!("drained once"));
}

/// INV-ORIGIN (#2476): an undo, redo or `g-`/`g+` step records the origin of the change it replays, in
/// the change record and in the journal's log alike, not that of the user who pressed `u`.
#[test]
fn an_undo_move_records_the_origin_of_the_change_it_replays() {
    use TransactionOrigin::{AiAgent, Lsp};
    let mut doc = Document::new(DocumentId::FIRST, b"ab\n".to_vec());
    doc.record_change_meta(true);
    doc.record_changes(true);
    let _ = doc.drain_changes();
    doc.apply(txn_by(&doc, Edit::insert(BytePos(0), b"x".to_vec()), Lsp))
        .unwrap();
    doc.sync_undo();
    doc.apply(txn_by(
        &doc,
        Edit::insert(BytePos(0), b"y".to_vec()),
        AiAgent,
    ))
    .unwrap();
    let mut out = Vec::new();
    doc.drain_change_meta(&mut out);
    let _ = doc.drain_changes();
    let mut step = |doc: &mut Document, f: fn(&mut Document) -> bool, origin| {
        assert!(f(doc));
        out.clear();
        doc.drain_change_meta(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].origin, origin);
        let ChangeDrain::Changes(entries) = doc.drain_changes() else {
            panic!("the journal's log keeps the step");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].origin, origin, "the journal names it alike");
    };
    step(&mut doc, |d| d.undo().is_some(), AiAgent);
    step(&mut doc, |d| d.undo().is_some(), Lsp);
    step(&mut doc, |d| d.redo().is_some(), Lsp);
    step(&mut doc, |d| d.undo_chronological(false).is_some(), AiAgent);
    step(&mut doc, |d| d.undo_chronological(true).is_some(), AiAgent);
}

/// INV-ORIGIN (#2476): a replace records the origin its caller names, and the workspace's two replaces,
/// `:e!` past `'undoreload'` and a snapshot, are re-reads.
#[test]
fn a_replace_records_the_origin_its_caller_names() {
    let mut doc = Document::new(DocumentId::FIRST, b"a\n".to_vec());
    doc.record_change_meta(true);
    let mut doc = Document::replacing(doc, b"b\n".to_vec(), TransactionOrigin::Plugin);
    let mut out = Vec::new();
    doc.drain_change_meta(&mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].origin, TransactionOrigin::Plugin);
    assert_eq!(out[0].result_revision, doc.revision());

    let mut ws = Workspace::new("a\n");
    ws.record_change_meta(true);
    let mut scratch = Vec::new();
    let mut seen = Vec::new();
    ws.reload_focused(b"disk\n".to_vec());
    let id = ws.focused_buffer();
    assert!(ws.replace_snapshot(id, b"snap\n".to_vec(), false, 0));
    ws.drain_change_meta(&mut scratch, |_, metas, _| seen.extend_from_slice(metas));
    let origins: Vec<_> = seen.iter().map(|m| m.origin).collect();
    assert_eq!(
        origins,
        [TransactionOrigin::Reload, TransactionOrigin::Reload]
    );
}
