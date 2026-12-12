//! Per-view marks snapshots.

use super::*;

/// F-003: `marks_snapshot` lists the set named marks then `.` (last change) and `^` (last insert).
#[test]
fn marks_snapshot_lists_named_then_dot_and_caret() {
    let mut w = Workspace::new(b"abc\ndef\n".to_vec());
    assert!(w.marks_snapshot().is_empty(), "nothing set yet");
    w.place_focused_cursor(BytePos(5));
    w.apply(&Command::SetNamedMark('a'));
    w.apply(&Command::DeleteUnder(1)); // sets the `.` last-change mark
    let snap = w.marks_snapshot();
    assert!(
        snap.iter().any(|&(c, _)| c == 'a'),
        "named mark a present; got {snap:?}"
    );
    assert!(
        snap.iter().any(|&(c, _)| c == '.'),
        "last-change `.` present; got {snap:?}"
    );
}

/// #948: `ExCmd::Jump` (an LSP goto the frontend resolved) records the cursor on the jumplist as Vim's
/// `setpcmark` (`m'`) does, so `CTRL-O` returns and `CTRL-I` goes forward again, and sets the wanted
/// column where it lands, so `j` keeps it. A jump onto the cursor itself records an entry that the next
/// `CTRL-O` folds away (on the cursor's line); `:keepjumps` keeps it off the list. Ad-hoc probe of nvim
/// 0.13.0 `vim.lsp.buf.definition` (the pinned oracle is v0.12.7): `CTRL-O`/`CTRL-I` walk it, `j` after
/// a goto to column 2 lands on column 2.
#[test]
fn an_ex_jump_records_where_it_left() {
    use crate::editor::ExCmd;
    let mut w = Workspace::new(b"one\ntwo\nthree\nfour\n".to_vec());
    w.place_focused_cursor(BytePos(1));
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(9))));
    assert_eq!(w.focused().view.cursor(), BytePos(9));
    assert_eq!(w.jumps_snapshot(), [BytePos(1)]);
    w.apply(&Command::GotoOlderJump);
    assert_eq!(w.focused().view.cursor(), BytePos(1), "CTRL-O returns");
    w.apply(&Command::GotoNewerJump);
    assert_eq!(w.focused().view.cursor(), BytePos(9), "CTRL-I goes forward");

    // The wanted column: from column 0, a jump to "three"'s column 1, then `j` lands on "four"'s 1.
    w.place_focused_cursor(BytePos(0));
    w.apply(&Command::Move(1, Motion::Down));
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(9))));
    w.apply(&Command::Move(1, Motion::Down));
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(15),
        "j keeps the jump's column"
    );

    let mut w = Workspace::new(b"one\ntwo\n".to_vec());
    w.place_focused_cursor(BytePos(5));
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(5))));
    assert_eq!(
        w.jumps_snapshot(),
        [BytePos(5)],
        "onto the cursor: an entry"
    );
    w.apply(&Command::GotoOlderJump);
    assert_eq!(
        w.focused().view.cursor(),
        BytePos(5),
        "CTRL-O folds it away"
    );
    assert!(w.jumps_snapshot().is_empty(), "the phantom entry is gone");
    w.set_keep_jumps(true);
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(0))));
    assert_eq!(w.focused().view.cursor(), BytePos(0));
    assert!(w.jumps_snapshot().is_empty(), ":keepjumps: no entry");
}
