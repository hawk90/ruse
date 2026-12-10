//! Lifecycle events (RFC-0040 R3, #945) and the `:bd` View leak (P16).

use super::*;
use crate::workspace::{Lifecycle, Replace};

/// The Views still in the arena, shown or hidden.
fn live_views(w: &Workspace) -> Vec<ViewId> {
    (0..w.views.len())
        .map(ViewId::from_slot)
        .filter(|&v| w.view_is_live(v))
        .collect()
}

/// The buffers still in the arena.
fn live_docs(w: &Workspace) -> Vec<DocumentId> {
    (0..w.docs.len())
        .map(DocumentId::from_slot)
        .filter(|&d| w.doc_is_live(d))
        .collect()
}

/// RFC-0040 P16 (LEAK, M1): `remove_buffer` gave each window a new View of the replacement, so every
/// `:bd` left one hidden View that each later command pinned. Through `view_for_buffer` the window takes
/// the replacement's hidden View back: after 1,000 `:bd` the one hidden View left is the one a buffer
/// never shown had from the start, and the shown buffer's cursor is where its window left it.
#[test]
fn a_thousand_bd_leave_one_hidden_view() {
    let mut w = Workspace::new(b"one\ntwo\nthree\n".to_vec());
    let a = w.focused_buffer();
    w.apply(&Command::Move(1, Motion::Down));
    let _never_shown = w.add_buffer(b"c\n".to_vec(), None);
    for _ in 0..1_000 {
        let b = w.add_buffer(b"b\n".to_vec(), None);
        assert!(w.focus_buffer(b));
        assert!(w.remove_buffer(b));
        assert_eq!(w.focused_buffer(), a, "the alternate replaces it");
    }
    w.assert_invariants();
    let live = live_views(&w);
    assert_eq!(live.len(), 2, "one shown View and one hidden: {live:?}");
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(4),
        "the window took its View of the buffer back, cursor and all"
    );
}

/// Two windows on the wiped buffer: the first takes the replacement's hidden View, the second gets a fresh
/// one (two windows never share a View), with its own window options.
#[test]
fn bd_on_two_windows_reuses_one_hidden_view() {
    let mut w = Workspace::new(b"a\n".to_vec());
    let a_view = w.focused_view();
    let b = w.add_buffer(b"b\n".to_vec(), None);
    assert!(w.focus_buffer(b));
    w.split(SplitDir::Horizontal);
    let before = live_views(&w).len();
    assert!(w.remove_buffer(b));
    w.assert_invariants();
    assert_eq!(w.window_buffers(), [DocumentId::FIRST, DocumentId::FIRST]);
    assert!(
        (0..2).any(|i| w.window_view(i) == a_view),
        "a window took the hidden View back"
    );
    // Two Views of `b` retired, one new View of `a`.
    assert_eq!(live_views(&w).len(), before - 1);
}

/// Each retire path records exactly its events, oldest first, and a drain clears them.
#[test]
fn each_retire_path_records_its_events() {
    let mut w = Workspace::new(b"a\n".to_vec());
    let first = w.focused_view();
    assert!(
        w.take_lifecycle().is_empty(),
        "a fresh workspace retired nothing"
    );
    let second = w.split(SplitDir::Horizontal);
    assert!(w.close_focused());
    assert_eq!(w.take_lifecycle(), [Lifecycle::ViewRetired(second)]);
    assert!(w.take_lifecycle().is_empty(), "the drain cleared the list");

    let s1 = w.split(SplitDir::Horizontal);
    w.split(SplitDir::Horizontal);
    assert_eq!(w.only(), 2);
    assert_eq!(
        w.take_lifecycle(),
        [Lifecycle::ViewRetired(first), Lifecycle::ViewRetired(s1)]
    );

    let id = w.focused_buffer();
    w.reload_focused(b"new\n".to_vec());
    assert!(w.replace_snapshot(id, b"snap\n".to_vec(), false, 0));
    assert_eq!(
        w.take_lifecycle(),
        [
            Lifecycle::Replaced {
                doc: id,
                reason: Replace::Reload
            },
            Lifecycle::Replaced {
                doc: id,
                reason: Replace::Snapshot
            },
        ]
    );

    let b = w.add_buffer(b"b\n".to_vec(), None);
    let b_view = (0..w.views.len())
        .map(ViewId::from_slot)
        .find(|&v| w.views[v.slot()].as_ref().is_some_and(|x| x.doc() == b))
        .expect("add_buffer made a View");
    w.split(SplitDir::Horizontal);
    assert!(w.focus_buffer(b));
    let shown_b = w.focused_view();
    assert_eq!(shown_b, b_view, "the split took b's hidden View");
    assert_eq!(w.close_windows_showing(b), 1);
    assert_eq!(w.take_lifecycle(), [Lifecycle::ViewRetired(b_view)]);
    assert!(w.remove_buffer(b), "b is still loaded, hidden");
    assert_eq!(w.take_lifecycle(), [Lifecycle::BufferWiped(b)]);
    assert!(!w.remove_buffer(b), "a wiped buffer cannot be wiped twice");
    assert!(w.take_lifecycle().is_empty());
    assert!(!w.close_focused(), "the last window stays");
    assert!(w.take_lifecycle().is_empty());
}

/// The op of [`every_retirement_is_recorded_once`].
#[derive(Clone, Debug)]
enum WsOp {
    Split,
    Close,
    Only,
    CloseShowing(usize),
    Add,
    Focus(usize),
    Remove(usize),
    Next,
    Reload,
    Snapshot(usize),
}

use proptest::strategy::Strategy as _;

proptest::proptest! {
    /// RFC-0040 slice 2: over random window and buffer operations, the events after each one are exactly
    /// the Views and buffers it took out of the arenas, each once, plus one `Replaced` per replace; a
    /// buffer is wiped after its Views are retired, and no event names a live View or buffer.
    #[test]
    fn every_retirement_is_recorded_once(
        ops in proptest::collection::vec(
            proptest::prop_oneof![
                2 => proptest::strategy::Just(WsOp::Split),
                2 => proptest::strategy::Just(WsOp::Close),
                1 => proptest::strategy::Just(WsOp::Only),
                1 => (0usize..8).prop_map(WsOp::CloseShowing),
                2 => proptest::strategy::Just(WsOp::Add),
                2 => (0usize..8).prop_map(WsOp::Focus),
                2 => (0usize..8).prop_map(WsOp::Remove),
                1 => proptest::strategy::Just(WsOp::Next),
                1 => proptest::strategy::Just(WsOp::Reload),
                1 => (0usize..8).prop_map(WsOp::Snapshot),
            ],
            0..80,
        ),
    ) {
        let mut w = Workspace::new(b"a\nb\n".to_vec());
        for op in ops {
            let (views, docs) = (live_views(&w), live_docs(&w));
            let pick = |k: usize| docs[k % docs.len()];
            let mut replaced = None;
            match op {
                WsOp::Split => {
                    w.split(SplitDir::Horizontal);
                }
                WsOp::Close => {
                    w.close_focused();
                }
                WsOp::Only => {
                    w.only();
                }
                WsOp::CloseShowing(k) => {
                    w.close_windows_showing(pick(k));
                }
                WsOp::Add => {
                    w.add_buffer(b"x\n".to_vec(), None);
                }
                WsOp::Focus(k) => {
                    w.focus_buffer(pick(k));
                }
                WsOp::Remove(k) => {
                    w.remove_buffer(pick(k));
                }
                WsOp::Next => w.focus_next(),
                WsOp::Reload => {
                    w.reload_focused(b"r\n".to_vec());
                    replaced = Some(Lifecycle::Replaced {
                        doc: w.focused_buffer(),
                        reason: Replace::Reload,
                    });
                }
                WsOp::Snapshot(k) => {
                    let id = pick(k);
                    proptest::prop_assert!(w.replace_snapshot(id, b"s\n".to_vec(), true, 0));
                    replaced = Some(Lifecycle::Replaced {
                        doc: id,
                        reason: Replace::Snapshot,
                    });
                }
            }
            w.assert_invariants();
            let events = w.take_lifecycle();
            let (after_views, after_docs) = (live_views(&w), live_docs(&w));
            let mut want: Vec<Lifecycle> = views
                .iter()
                .filter(|v| !after_views.contains(v))
                .map(|&v| Lifecycle::ViewRetired(v))
                .chain(
                    docs.iter()
                        .filter(|d| !after_docs.contains(d))
                        .map(|&d| Lifecycle::BufferWiped(d)),
                )
                .chain(replaced)
                .collect();
            let mut got = events.clone();
            let key = |e: &Lifecycle| format!("{e:?}");
            want.sort_by_key(key);
            got.sort_by_key(key);
            proptest::prop_assert_eq!(&got, &want, "after {:?}", op);
            // A wipe comes after the retirement of every View of the buffer.
            if let Some(at) = events.iter().position(|e| matches!(e, Lifecycle::BufferWiped(_))) {
                proptest::prop_assert!(events[at + 1..].iter().all(|e| !matches!(e, Lifecycle::ViewRetired(_))));
            }
        }
    }
}
