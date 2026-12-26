//! The buffer list and reload.

use super::*;

/// `:e!` (reload) replaces the focused buffer with fresh bytes and marks it saved, discarding the
/// unsaved edit.
#[test]
fn reload_focused_replaces_and_marks_saved() {
    let mut w = Workspace::new(b"old\n".to_vec());
    w.apply(&Command::EnterInsert);
    w.apply(&Command::InsertChar('x'));
    assert!(w.focused().doc.is_modified(), "the edit dirtied the buffer");
    w.reload_focused(b"fresh\ndisk\n".to_vec());
    assert_eq!(w.focused().doc.bytes(), b"fresh\ndisk\n");
    assert!(
        !w.focused().doc.is_modified(),
        "the reloaded buffer is clean"
    );
}

/// #2187: `:e!` under 'undoreload' is one undo step that `u` takes back to the discarded text, unsaved, and
/// CTRL-R redoes to the saved re-read; the cursor keeps its line and column; the re-read is recorded as a
/// `Replaced { Reload }` like the replace.
#[test]
fn an_undoable_reload_is_one_step_back_to_the_discarded_text() {
    use crate::{Lifecycle, Replace};
    let mut w = Workspace::new(b"one\ntwo\nthree\n".to_vec());
    w.focused_doc_mut().mark_saved();
    w.apply(&Command::Move(2, Motion::Down));
    w.apply(&Command::Move(2, Motion::Right));
    w.apply(&Command::EnterInsert);
    w.apply(&Command::InsertChar('X'));
    w.apply(&Command::EnterNormal);
    assert_eq!(w.focused().doc.bytes(), b"one\ntwo\nthXree\n");
    let _ = w.take_lifecycle();
    w.place_focused_cursor(BytePos(10));
    assert!(w.reload_focused_undoable(b"one\ntwo\nthree\n".to_vec()));
    let id = w.focused_buffer();
    assert_eq!(
        w.take_lifecycle(),
        [Lifecycle::Replaced {
            doc: id,
            reason: Replace::Reload
        }]
    );
    assert_eq!(w.focused().doc.bytes(), b"one\ntwo\nthree\n");
    assert!(!w.focused().doc.is_modified(), "the re-read is saved");
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(10),
        "line 3, column 2 kept"
    );
    w.apply(&Command::Undo);
    assert_eq!(w.focused().doc.bytes(), b"one\ntwo\nthXree\n");
    assert!(
        w.focused().doc.is_modified(),
        "the discarded text is unsaved"
    );
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(10),
        "back where it stood, on the changed line"
    );
    w.apply(&Command::Redo);
    assert_eq!(w.focused().doc.bytes(), b"one\ntwo\nthree\n");
    assert!(!w.focused().doc.is_modified());
    w.assert_invariants();
}

/// #2187: a re-read of the same text is still a step (nvim saves the buffer before it reads): `u` gives the
/// same text back, unsaved, with the cursor where `:e!` left it (no line changed, nvim's
/// `u_find_first_changed`); the edit before it is the next `u`.
#[test]
fn an_undoable_reload_of_the_same_text_is_still_a_step() {
    let mut w = Workspace::new(b"one\ntwo\n".to_vec());
    w.focused_doc_mut().mark_saved();
    w.apply(&Command::Move(1, Motion::Down));
    w.apply(&Command::DeleteUnder(1));
    w.focused_doc_mut().mark_saved();
    let text = w.focused().doc.bytes().to_vec();
    assert_eq!(text, b"one\nwo\n");
    assert!(w.reload_focused_undoable(text.clone()));
    w.apply(&Command::Undo);
    assert_eq!(w.focused().doc.bytes(), text.as_slice());
    assert!(w.focused().doc.is_modified());
    assert_eq!(w.focused().view.cursor(), BytePos(4), "line 2, column 0");
    w.apply(&Command::Undo);
    assert_eq!(w.focused().doc.bytes(), b"one\ntwo\n");
}

/// #2187: an empty buffer re-read as empty is a step too, as in nvim: `u` takes it back, unsaved.
#[test]
fn an_undoable_reload_of_an_empty_buffer_is_a_step() {
    let mut w = Workspace::new(Vec::new());
    w.focused_doc_mut().mark_saved();
    assert!(!w.focused().doc.can_undo());
    assert!(w.reload_focused_undoable(Vec::new()));
    assert!(w.focused().doc.can_undo());
    assert!(!w.focused().doc.is_modified());
    w.apply(&Command::Undo);
    assert_eq!(w.focused().doc.bytes(), b"");
    assert!(w.focused().doc.is_modified(), "back before the re-read");
    w.apply(&Command::Redo);
    assert!(!w.focused().doc.is_modified());
    w.assert_invariants();
}

/// #2187: a reload that drops the history keeps the cursor's line and column too, clamped into the new text.
#[test]
fn a_reload_keeps_the_cursor_line_and_column() {
    let mut w = Workspace::new(b"one\ntwo\nthree\n".to_vec());
    w.place_focused_cursor(BytePos(12));
    w.reload_focused(b"one\ntwo\nthree\n".to_vec());
    assert_eq!(w.focused().view.cursor(), BytePos(12), "line 3, column 4");
    w.reload_focused(b"one\nto\n".to_vec());
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(5),
        "the last line's last char"
    );
    assert!(!w.focused().doc.can_undo(), "no history");
}

/// #687: a reload continues the buffer's revisions (never `Revision(0)` again under one id), and the
/// other views of the buffer are clamped into the new text.
#[test]
fn reload_continues_the_revision_and_clamps_other_views() {
    let mut w = Workspace::new("a한글 x\n".as_bytes().to_vec());
    w.split(SplitDir::Horizontal);
    w.apply(&Command::Move(1, Motion::LineEnd));
    let before = w.focused().doc.revision();
    w.apply(&Command::EnterInsert);
    w.apply(&Command::InsertChar('y'));
    let edited = w.focused().doc.revision();
    assert!(edited > before);
    w.focus_next();
    w.reload_focused(b"ab".to_vec());
    assert!(w.focused().doc.revision() > edited, "revisions continue");
    for i in 0..2 {
        assert!(w.pane(i).view.cursor().0 <= 2, "pane {i} clamped");
    }
}

/// #2406: every reload path re-snaps the buffer's other views the same way: a cursor past the new end
/// clamps to it, and one inside a multi-byte char moves to the char's first byte.
#[test]
fn every_reload_path_snaps_the_other_views_alike() {
    type Reload = fn(&mut Workspace, DocumentId, Vec<u8>);
    let paths: [(&str, Reload); 3] = [
        ("reload_focused", |w, _, t| w.reload_focused(t)),
        ("reload_focused_undoable", |w, _, t| {
            w.reload_focused_undoable(t);
        }),
        ("reload_undoable", |w, id, t| {
            w.reload_undoable(id, t);
        }),
    ];
    // The other view's cursor is on `f` (byte 5); in "a한글" byte 5 is inside `글` (bytes 4..7).
    for (text, want) in [("a한글", 4), ("ab", 2), ("", 0)] {
        for (name, reload) in paths {
            let mut w = Workspace::new(b"abcdef\n".to_vec());
            let id = w.focused_buffer();
            w.split(SplitDir::Horizontal);
            w.place_focused_cursor(BytePos(5));
            let other = w.focus();
            w.focus_next();
            assert_ne!(w.focus(), other);
            reload(&mut w, id, text.as_bytes().to_vec());
            assert_eq!(w.pane(other).view.cursor().0, want, "{name} on {text:?}");
            w.assert_invariants();
        }
    }
}

/// #1007: a snapshot replaces the text without an undo step, keeps `'modifiable'`, and keeps each view's
/// line and column; with `follow_end` a cursor on the last line moves to the new last line.
#[test]
fn replace_snapshot_keeps_lines_and_follows_the_end() {
    let mut w = Workspace::new(b"a1\nb2\nc3\n".to_vec());
    w.focused_doc_mut().set_modifiable(false);
    let id = w.focused_buffer();
    w.apply(&Command::Move(1, Motion::Down));
    w.apply(&Command::Move(1, Motion::Right));
    assert!(w.replace_snapshot(id, b"a1\nB2\nc3\nd4\n".to_vec(), true, 0));
    assert_eq!(w.focused().doc.bytes(), b"a1\nB2\nc3\nd4\n");
    assert_eq!(w.focused().view.cursor().0, 4, "line 2, column 1");
    assert!(!w.focused().doc.is_modifiable());
    assert!(!w.focused().doc.can_undo());
    assert!(!w.focused().doc.is_modified());
    // On the last line: it follows the end.
    w.apply(&Command::Move(1, Motion::LastLine));
    assert!(w.replace_snapshot(id, b"a1\nB2\nc3\nd4\ne5\nf6\n".to_vec(), true, 0));
    let at = w.focused().view.cursor().0;
    assert_eq!(w.focused().doc.line_of(BytePos(at)), 5, "on `f6`");
    // A shorter text clamps; an empty one puts the cursor at 0.
    assert!(w.replace_snapshot(id, b"xy\n".to_vec(), false, 0));
    assert_eq!(w.focused().view.cursor().0, 1);
    assert!(w.replace_snapshot(id, Vec::new(), false, 0));
    assert_eq!(w.focused().view.cursor().0, 0);
}

/// #1847: lines dropped off the top move a cursor above the last line up with its text, and its top
/// line too; a cursor whose text was dropped lands on the first line. nvim 0.12.6, `'scrollback'` 5:
/// the cursor on `19` (line 3), then 13 more lines of output, puts it on line 1.
#[test]
fn replace_snapshot_moves_views_up_by_the_dropped_lines() {
    let mut w = Workspace::new(b"a\nb\nc\nd\ne\n".to_vec());
    w.focused_doc_mut().set_modifiable(false);
    let id = w.focused_buffer();
    w.apply(&Command::Move(3, Motion::Down));
    w.set_top(w.focus(), 2);
    assert!(w.replace_snapshot(id, b"c\nd\ne\nf\ng\n".to_vec(), true, 2));
    let at = w.focused().view.cursor().0;
    assert_eq!(w.focused().doc.line_of(BytePos(at)), 1, "still on `d`");
    assert_eq!(w.focused().view.top(), 0);
    assert!(w.replace_snapshot(id, b"x\ny\nz\nw\nv\n".to_vec(), true, 5));
    assert_eq!(w.focused().view.cursor().0, 0, "its text is gone: line 1");
    // On the last line it follows the new last line instead.
    w.apply(&Command::Move(1, Motion::LastLine));
    assert!(w.replace_snapshot(id, b"y\nz\nw\nv\nu\n".to_vec(), true, 1));
    let at = w.focused().view.cursor().0;
    assert_eq!(w.focused().doc.line_of(BytePos(at)), 4);
}

/// #686: an edit through one window moves the other window's cursor and marks with their lines, as
/// nvim's `mark_adjust` does. nvim: `:split`, `jj`, `CTRL-W w`, `O999<Esc>`, `CTRL-W w`, `x` leaves
/// `999 11 22 3`.
#[test]
fn an_edit_in_one_window_moves_the_other_windows_cursor_and_marks() {
    let mut w = Workspace::new(b"11\n22\n33\n".to_vec());
    w.split(SplitDir::Horizontal);
    w.apply(&Command::Move(2, Motion::Down));
    w.apply(&Command::SetNamedMark('a'));
    w.focus_next();
    w.apply(&Command::OpenAbove);
    for c in "999".chars() {
        w.apply(&Command::InsertChar(c));
    }
    w.apply(&Command::EnterNormal);
    w.focus_next();
    assert_eq!(
        w.focused().view.named_mark('a'),
        Some(BytePos(10)),
        "the mark followed its line"
    );
    w.apply(&Command::DeleteUnder(1));
    assert_eq!(w.focused().doc.bytes(), b"999\n11\n22\n3\n");
}

/// `:bd` retires a buffer and repoints the window to the alternate; deleting the last buffer opens a
/// fresh scratch (never zero buffers); a non-live id is a no-op.
#[test]
fn remove_buffer_repoints_and_retires() {
    let mut w = Workspace::new(b"first\n".to_vec()); // buffer 1
    let b2 = w.add_buffer(b"second\n".to_vec(), Some("second".to_string()));
    w.focus_buffer(b2); // focused = b2, alternate = buffer 1
    assert_eq!(w.focused_buffer(), b2);

    assert!(w.remove_buffer(b2), "delete the focused buffer");
    assert!(!w.doc_is_live(b2), "b2 is retired");
    assert_eq!(w.focused_buffer().number(), 1, "window shows the alternate");
    assert_eq!(w.buffers().len(), 1);

    // Deleting the last buffer opens a fresh scratch — never zero buffers.
    let last = w.focused_buffer();
    assert!(w.remove_buffer(last));
    assert_eq!(w.buffers().len(), 1, "a scratch replaces the last buffer");
    assert_ne!(w.focused_buffer(), last, "focused a new buffer");

    // A non-live id is a no-op.
    assert!(!w.remove_buffer(last));
}

/// F-007 multi-buffer: a fresh workspace lists exactly its one buffer; `add_buffer` appends without
/// changing focus, and `focus_buffer` switches the focused window while preserving each buffer's cursor.
#[test]
fn add_and_switch_buffers_preserves_per_buffer_cursor() {
    let mut w = ws();
    w.set_focused_buffer_name("a.txt");
    let a = w.focused_buffer();
    assert_eq!(w.buffers().len(), 1, "one buffer to start");

    let b = w.add_buffer(b"second buffer\ntext\n".to_vec(), Some("b.txt".into()));
    assert_eq!(w.buffers().len(), 2, "add_buffer appends to the list");
    assert_eq!(w.focused_buffer(), a, "add_buffer does not change focus");

    // Move the cursor in buffer A, then switch to B — B starts at its own cursor (0).
    w.apply(&Command::Move(1, Motion::Down));
    let a_cursor = w.focused().view.cursor().0;
    assert!(a_cursor > 0);
    assert!(w.focus_buffer(b), "switch to a live buffer succeeds");
    assert_eq!(w.focused_buffer(), b);
    assert_eq!(w.focused().view.cursor().0, 0, "B has its own cursor");

    // Back to A — its cursor is preserved (the hidden view survived).
    assert!(w.focus_buffer(a));
    assert_eq!(
        w.focused().view.cursor().0,
        a_cursor,
        "A's cursor is restored on return"
    );
}

/// F-007 multi-buffer: `:ls` flags (current/alt/modified), the `#` alternate, and `:bn`/`:bp` cycling.
#[test]
fn buffer_list_flags_alternate_and_cycling() {
    let mut w = ws();
    w.set_focused_buffer_name("a.txt");
    let a = w.focused_buffer();
    let b = w.add_buffer(b"bbb".to_vec(), Some("b.txt".into()));
    let c = w.add_buffer(b"ccc".to_vec(), Some("c.txt".into()));

    w.focus_buffer(b); // leaving A → A is the alternate
    assert_eq!(w.alternate(), Some(a));
    let info = w.buffers();
    assert!(info.iter().find(|i| i.id == b).unwrap().current);
    assert!(info.iter().find(|i| i.id == a).unwrap().alt);

    // Cycle forward from B: order is [a, b, c] → next after b is c; wraps c → a.
    w.cycle_buffer(true);
    assert_eq!(w.focused_buffer(), c);
    w.cycle_buffer(true);
    assert_eq!(w.focused_buffer(), a, "cycling wraps");
    // Backward from A wraps to c.
    w.cycle_buffer(false);
    assert_eq!(w.focused_buffer(), c);

    // A modified buffer shows the flag; switching to a dead id fails.
    w.focus_buffer(a);
    w.apply(&Command::EnterInsert);
    w.apply(&Command::InsertChar('X'));
    assert!(w.buffers().iter().find(|i| i.id == a).unwrap().modified);
    assert!(
        !w.focus_buffer(DocumentId::numbered(999)),
        "unknown buffer id is a no-op"
    );
}

/// #2074 (RFC-0040 M2): a replace retires every anchor of the old text. An id made before `:e!` (or a
/// terminal snapshot) resolves to nothing, also once new anchors exist (it once aliased the first one),
/// and removing it removes no other owner's anchor.
#[test]
fn an_anchor_id_from_before_a_replace_never_resolves_after_it() {
    use crate::text::anchor::{AnchorPolicy, Bias};
    type Replace = fn(&mut Workspace, DocumentId);
    let reload: Replace = |w, _| w.reload_focused(b"0123456789abcdefghij\n".to_vec());
    let snapshot: Replace = |w, id| {
        assert!(w.replace_snapshot(id, b"0123456789abcdefghij\n".to_vec(), false, 0));
    };
    // #2187: `:e!` under 'undoreload' keeps the Document and its history, and retires the anchors too.
    let undoable: Replace = |w, _| {
        assert!(w.reload_focused_undoable(b"0123456789abcdefghij\n".to_vec()));
    };
    for (how, replace) in [
        ("reload_focused", reload),
        ("replace_snapshot", snapshot),
        ("reload_focused_undoable", undoable),
    ] {
        let mut w = Workspace::new(b"abc\ndef\n".to_vec());
        let id = w.focused_buffer();
        let mut doc = w.document_mut(id).expect("live");
        let old = doc.create_line_anchor(BytePos(4), LineGravity::Keep);
        let other = doc.create_anchor(BytePos(1), Bias::After, AnchorPolicy::Clamp);
        assert_eq!(doc.resolve_anchor(old).map(|r| r.offset), Some(BytePos(4)));
        replace(&mut w, id);
        let mut doc = w.document_mut(id).expect("live");
        assert!(doc.resolve_anchor(old).is_none(), "{how}: retired");
        assert!(doc.resolve_anchor(other).is_none(), "{how}: retired");
        assert_eq!(doc.anchor_count(), 0, "{how}: no anchor carried over");
        let new = doc.create_anchor(BytePos(15), Bias::After, AnchorPolicy::Clamp);
        assert_ne!(old, new, "{how}: the old id is not handed out again");
        assert_ne!(other, new, "{how}: the old id is not handed out again");
        assert!(
            doc.resolve_anchor(old).is_none(),
            "{how}: the old id does not alias the new anchor"
        );
        assert!(!doc.remove_anchor(old), "{how}: the old id removes nothing");
        assert_eq!(doc.remove_anchors([old, other]), 0, "{how}: nor in a batch");
        assert_eq!(
            doc.resolve_anchor(new).map(|r| r.offset),
            Some(BytePos(15)),
            "{how}: the new owner's anchor survives"
        );
        w.assert_invariants();
    }
}

/// The op of [`no_anchor_id_resolves_across_a_replace`].
#[derive(Clone, Debug)]
enum AnchorOp {
    Create(usize),
    Remove(usize),
    Reload(usize),
    Snapshot(usize),
    /// `:e!` under 'undoreload' (#2187).
    Reread(usize),
}

use proptest::strategy::Strategy as _;

proptest::proptest! {
    /// #2074 (RFC-0040 slice 1): over random creates, removes, reloads and terminal snapshots, every id
    /// issued before a replace stays dead after it (never resolving, never removing another anchor), and
    /// every id made since still resolves.
    #[test]
    fn no_anchor_id_resolves_across_a_replace(
        ops in proptest::collection::vec(
            proptest::prop_oneof![
                4 => (0usize..64).prop_map(AnchorOp::Create),
                2 => (0usize..64).prop_map(AnchorOp::Remove),
                1 => (0usize..40).prop_map(AnchorOp::Reload),
                1 => (0usize..40).prop_map(AnchorOp::Snapshot),
                1 => (0usize..40).prop_map(AnchorOp::Reread),
            ],
            0..60,
        ),
    ) {
        use crate::text::anchor::{AnchorPolicy, Bias};
        let mut w = Workspace::new(b"ab\ncd\nef\n".to_vec());
        let id = w.focused_buffer();
        let mut live = Vec::new();
        let mut dead = Vec::new();
        for op in ops {
            let mut doc = w.document_mut(id).expect("live");
            match op {
                AnchorOp::Create(at) => {
                    let at = BytePos(at.min(doc.len()));
                    live.push(doc.create_anchor(at, Bias::After, AnchorPolicy::Clamp));
                }
                AnchorOp::Remove(i) if !live.is_empty() => {
                    let a = live.swap_remove(i % live.len());
                    proptest::prop_assert!(doc.remove_anchor(a));
                    dead.push(a);
                }
                AnchorOp::Remove(_) => {}
                AnchorOp::Reload(n) | AnchorOp::Snapshot(n) | AnchorOp::Reread(n) => {
                    let text: Vec<u8> = (0..n).map(|i| if i % 4 == 3 { b'\n' } else { b'x' }).collect();
                    match op {
                        AnchorOp::Reload(_) => w.reload_focused(text),
                        AnchorOp::Reread(_) => {
                            w.reload_focused_undoable(text);
                        }
                        _ => proptest::prop_assert!(w.replace_snapshot(id, text, false, 0)),
                    }
                    dead.append(&mut live);
                }
            }
            let mut doc = w.document_mut(id).expect("live");
            for &a in &live {
                proptest::prop_assert!(doc.resolve_anchor(a).is_some(), "a live id resolves");
            }
            for &a in &dead {
                proptest::prop_assert!(doc.resolve_anchor(a).is_none(), "a dead id stays dead");
                proptest::prop_assert!(!live.contains(&a), "a dead id is never issued again");
            }
            proptest::prop_assert_eq!(doc.remove_anchors(dead.iter().copied()), 0);
            proptest::prop_assert_eq!(doc.anchor_count(), live.len());
            w.assert_invariants();
        }
    }
}

/// RFC-0040 R4 (#945): a buffer's kind is a field of its Document. `add_buffer` makes a `Normal` one,
/// `add_buffer_of` the kind asked for, and a replace keeps it: a terminal's snapshot is still a terminal.
#[test]
fn a_buffer_kind_lives_on_the_document_and_survives_a_replace() {
    use crate::BufferKind;
    let mut w = Workspace::new(b"a\n".to_vec());
    let first = w.focused_buffer();
    assert_eq!(w.focused().doc.kind(), BufferKind::Normal);
    let t = w.add_buffer_of(BufferKind::Terminal, Vec::new(), Some("term".into()));
    assert_eq!(
        w.document(t).map(Document::kind),
        Some(BufferKind::Terminal)
    );
    assert!(w.replace_snapshot(t, b"$ ls\n".to_vec(), true, 0));
    assert_eq!(
        w.document(t).map(Document::kind),
        Some(BufferKind::Terminal)
    );
    w.document_mut(first)
        .expect("live")
        .set_kind(BufferKind::NoFile);
    w.reload_focused(b"b\n".to_vec());
    assert_eq!(w.focused().doc.kind(), BufferKind::NoFile);
    let n = w.add_buffer(b"n\n".to_vec(), None);
    assert_eq!(w.document(n).map(Document::kind), Some(BufferKind::Normal));
    w.assert_invariants();
}

/// RFC-0040 R1 (#973): a typed buffer number reaches a `DocumentId` only through `Workspace::buffer`,
/// which answers for live buffers only: never 0, a number not issued yet, or a wiped buffer's (E86).
/// Numbers count from 1 and are never reused (nvim's buffer numbers, B1); View ids count from 1 too.
#[test]
fn a_buffer_number_names_only_a_live_buffer_and_is_never_reused() {
    let mut w = Workspace::new(b"one\n".to_vec());
    assert_eq!(w.buffer(1), Some(DocumentId::FIRST));
    assert_eq!(DocumentId::FIRST.number(), 1);
    assert_eq!(w.buffer(0), None, "no buffer 0");
    assert_eq!(w.buffer(2), None, "not issued yet");
    assert_eq!(w.buffer(u64::MAX), None);
    assert_eq!(w.focused_view(), ViewId::numbered(1));
    assert_eq!(w.focused_view().0.get(), 1, "View ids count from 1");

    let b2 = w.add_buffer(b"two\n".to_vec(), None);
    assert_eq!((b2.number(), w.buffer(2)), (2, Some(b2)));
    assert!(w.remove_buffer(b2));
    assert_eq!(w.buffer(2), None, "a wiped buffer's number names nothing");
    let b3 = w.add_buffer(b"three\n".to_vec(), None);
    assert_eq!(b3.number(), 3, "the wiped number is not reused");
    assert_eq!(w.buffer(3), Some(b3));
    w.assert_invariants();
}

/// #2519: a re-read settles the cursor as an edit does: kept at its column, then onto the head of the
/// grapheme cluster there (`View::settle_cursor`), not on a composing mark.
#[test]
fn a_reload_settles_the_cursor_on_a_cluster_head() {
    let mut w = Workspace::new("eZ\u{301}a\n".as_bytes().to_vec());
    w.apply(&Command::Move(1, Motion::Right));
    assert_eq!(w.focused().view.cursor().0, 1);
    w.reload_focused("e\u{301}a\n".as_bytes().to_vec());
    assert_eq!(w.focused().view.cursor().0, 0);
    w.apply(&Command::Move(1, Motion::Right));
    w.reload_focused_undoable("e\u{301}a\n".as_bytes().to_vec());
    assert_eq!(w.focused().view.cursor().0, 3);
    w.reload_focused_undoable("ae\u{301}\n".as_bytes().to_vec());
    assert_eq!(w.focused().view.cursor().0, 1);
}

/// #2519: an edit through one window settles the other window's cursor as its own (`reclaim`): on
/// "e<Tab>◌́a" a mark after a control is a character of its own; with the other cursor on it, `x` on the
/// tab joins it to the `e`, and that cursor goes to the head of "é", not onto the mark.
#[test]
fn an_edit_in_one_window_settles_the_other_windows_cursor_on_a_cluster_head() {
    let mut w = Workspace::new("e\t\u{301}a\n".as_bytes().to_vec());
    w.split(SplitDir::Horizontal);
    w.apply(&Command::Move(2, Motion::Right));
    assert_eq!(w.focused().view.cursor().0, 2);
    w.focus_next();
    w.place_focused_cursor(BytePos(1));
    w.apply(&Command::DeleteUnder(1));
    assert_eq!(w.focused().doc.bytes(), "e\u{301}a\n".as_bytes());
    w.focus_next();
    assert_eq!(w.focused().view.cursor().0, 0);
}

/// #2519: a placement (an LSP location, a picked diagnostic) lands on a cluster's head, as nvim's
/// `nvim_win_set_cursor` and `show_document` do: byte 2 of "xéa" (decomposed) is [1,1].
#[test]
fn a_placement_lands_on_a_cluster_head() {
    let mut w = Workspace::new("xe\u{301}a\n".as_bytes().to_vec());
    w.place_focused_cursor(BytePos(2));
    assert_eq!(w.focused().view.cursor().0, 1);
    w.apply(&Command::Ex(crate::ExCmd::Jump(BytePos(2))));
    assert_eq!(w.focused().view.cursor().0, 1);
    w.place_focused_cursor(BytePos(0));
    w.apply(&Command::Ex(crate::ExCmd::Place(BytePos(2))));
    assert_eq!(w.focused().view.cursor().0, 1);
}
