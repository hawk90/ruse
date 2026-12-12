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
/// `setpcmark` does, so `CTRL-O` returns and `CTRL-I` goes forward again; a jump onto the cursor itself
/// records nothing, and `:keepjumps` keeps it off the list (nvim 0.13 `vim.lsp.buf.definition`).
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

    let mut w = Workspace::new(b"one\ntwo\n".to_vec());
    w.place_focused_cursor(BytePos(5));
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(5))));
    assert!(w.jumps_snapshot().is_empty(), "onto the cursor: no entry");
    w.set_keep_jumps(true);
    w.apply(&Command::Ex(ExCmd::Jump(BytePos(0))));
    assert_eq!(w.focused().view.cursor(), BytePos(0));
    assert!(w.jumps_snapshot().is_empty(), ":keepjumps: no entry");
}
