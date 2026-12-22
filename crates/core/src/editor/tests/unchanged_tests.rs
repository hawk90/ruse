//! #2513 #2514 #2515 #2516: an operator that changes no text, or fails, leaves one thing behind, as nvim's
//! `op_*` does after its `u_save`: an undo step that restores nothing, the marks it names, no `'modified'`,
//! and the line `U` keeps. The owner is [`crate::editor::action::Unchanged`], applied by `commit`.

#[cfg(test)]
mod unchanged_change_tests {
    use crate::editor::*;

    fn run(initial: &str, cursor: usize, cmds: &[Command]) -> EditorState {
        let mut st = EditorState::new(initial.as_bytes().to_vec());
        st.view.indent.style = IndentStyle::Space;
        st.set_cursor(BytePos(cursor));
        for c in cmds {
            apply_command(&mut st, c);
        }
        st
    }

    fn text(st: &EditorState) -> String {
        String::from_utf8(st.bytes().to_vec()).expect("utf8")
    }

    /// `(line, byte col)` of a mark, 0-based.
    fn at(st: &EditorState, p: Option<BytePos>) -> Option<(usize, usize)> {
        let b = st.bytes();
        p.map(|p| {
            let p = p.0;
            (
                crate::pos::raw::line_of(b, p),
                p - crate::motion::line_start(b, p),
            )
        })
    }

    fn shift_left(count: u32) -> Command {
        Command::ShiftLeft(count)
    }

    /// `<<` at column 0 changes nothing, and is still one undo step: `u` undoes it, not the edit before
    /// it, and the buffer is not modified by it (nvim's `u_save` without a change).
    #[test]
    fn a_change_of_nothing_is_one_undo_step_that_modifies_nothing() {
        let mut st = run("a\nb\n", 0, &[]);
        st.doc.mark_saved();
        apply_command(&mut st, &shift_left(1));
        assert_eq!(text(&st), "a\nb\n");
        assert!(!st.doc.is_modified(), "an unchanged step modifies nothing");
        assert!(st.doc.can_undo(), "the step is on the undo tree");
        apply_command(&mut st, &Command::Undo);
        assert_eq!(text(&st), "a\nb\n");
        assert!(!st.doc.is_modified(), "nor does its undo");
        assert!(!st.doc.can_undo(), "the step was the only one");
        // After a real edit, the empty step is undone first and the edit second.
        let mut st = run(
            "a\nb\n",
            0,
            &[Command::DeleteUnder(1), Command::BreakUndo, shift_left(1)],
        );
        assert_eq!(text(&st), "\nb\n");
        apply_command(&mut st, &Command::Undo);
        assert_eq!(text(&st), "\nb\n", "u undoes the empty step");
        apply_command(&mut st, &Command::Undo);
        assert_eq!(text(&st), "a\nb\n", "then the delete");
    }

    /// The marks an unchanged operator names: `<<` at column 0 marks its line and its `'.` (nvim's
    /// `op_shift` calls `changed_lines`), `guu` on lower case marks the line and sets no `'.`.
    #[test]
    fn an_unchanged_operator_leaves_its_marks() {
        let st = run("ab\ncd\n", 3, &[shift_left(1)]);
        assert_eq!(at(&st, st.view.change_mark_start()), Some((1, 0)));
        assert_eq!(at(&st, st.view.change_mark_end()), Some((1, 1)));
        assert_eq!(at(&st, st.view.last_change()), Some((1, 0)));
        let st = run(
            "abc\n",
            1,
            &[Command::CaseMotion {
                count: 1,
                motion: Motion::Line,
                case: WordCase::Downcase,
                wise: None,
            }],
        );
        assert_eq!(text(&st), "abc\n");
        assert_eq!(at(&st, st.view.change_mark_start()), Some((0, 0)));
        assert_eq!(at(&st, st.view.change_mark_end()), Some((0, 2)));
        assert_eq!(
            at(&st, st.view.last_change()),
            None,
            "no `'.`: nothing changed"
        );
    }

    /// An empty yank (`yh` at column 0) writes an empty charwise register; an empty delete (`dh`) writes
    /// none and is an undo step.
    #[test]
    fn an_empty_yank_writes_an_empty_register_and_an_empty_delete_none() {
        let st = run("ab\n", 0, &[Command::Yank(1, Motion::Left)]);
        let reg = st.view.registers.get(None);
        assert!(reg.is_set() && reg.is_empty() && reg.kind() == crate::RegKind::Charwise);
        let st = run("ab\n", 0, &[Command::Delete(1, Motion::Left)]);
        assert!(!st.view.registers.get(None).is_set());
        assert!(st.doc.can_undo(), "`dh` at column 0 saved the line");
    }

    /// `U` after `guu` puts the line back (#2516): the recase stays on its line.
    #[test]
    fn line_undo_restores_after_a_linewise_recase() {
        let st = run(
            "AbC\n",
            0,
            &[
                Command::CaseMotion {
                    count: 1,
                    motion: Motion::Line,
                    case: WordCase::Downcase,
                    wise: None,
                },
                Command::LineUndo,
            ],
        );
        assert_eq!(text(&st), "AbC\n");
    }

    /// Visual `u` over lower case changes nothing (review round 1): one undo step, `'modified'` unset,
    /// `'[` `']` on the selection, no `'.`; on a blank line too.
    #[test]
    fn a_visual_recase_of_nothing_is_an_unchanged_step() {
        let lower = [
            Command::EnterVisual {
                kind: SelectKind::Linewise,
            },
            Command::CaseSelection(WordCase::Downcase),
        ];
        let mut st = run("abc\nx\n", 0, &[]);
        st.doc.mark_saved();
        for c in &lower {
            apply_command(&mut st, c);
        }
        assert_eq!(text(&st), "abc\nx\n");
        assert!(!st.doc.is_modified());
        assert!(st.doc.can_undo());
        assert_eq!(at(&st, st.view.change_mark_start()), Some((0, 0)));
        assert_eq!(at(&st, st.view.change_mark_end()), Some((0, 2)));
        assert_eq!(at(&st, st.view.last_change()), None);
        let st = run("a\n\n", 2, &lower);
        assert!(st.doc.can_undo(), "a blank line is saved too");
        assert_eq!(at(&st, st.view.change_mark_start()), Some((1, 0)));
    }

    /// `3~` over digits toggles nothing: one undo step, the cursor on the line's last char (nvim's
    /// `n_swapchar` saves the line first).
    #[test]
    fn a_toggle_of_no_letter_is_an_unchanged_step() {
        let st = run("123\n", 0, &[Command::ToggleCase(3)]);
        assert_eq!(text(&st), "123\n");
        assert!(st.doc.can_undo());
        assert_eq!(st.view.cursor, 2);
    }

    /// `dd` on a buffer's one empty line leaves the same line (#2623): no undo step, no `'.`, the line in
    /// the register, `'[` `']` on it; `:d` the same.
    #[test]
    fn deleting_the_lone_empty_line_is_no_change() {
        let st = run("\n", 0, &[Command::Delete(1, Motion::Line)]);
        assert_eq!(text(&st), "\n");
        assert!(!st.doc.can_undo());
        assert_eq!(at(&st, st.view.last_change()), None);
        assert_eq!(at(&st, st.view.change_mark_start()), Some((0, 0)));
        assert_eq!(st.view.registers.get(None).text(), b"\n");
        let mut st = run("\n", 0, &[]);
        assert_eq!(st.delete_lines(SubRange::CurrentLine), 1);
        assert_eq!(text(&st), "\n");
        assert!(!st.doc.can_undo());
        assert_eq!(at(&st, st.view.last_change()), None);
    }

    /// `u` of an unchanged step returns to the line it saved: `<<` at column 0 of line 2, then `u`, puts
    /// the cursor and `'[` on line 2 (nvim's `u_undoredo` over the saved entry).
    #[test]
    fn undo_of_an_unchanged_step_returns_to_its_line() {
        let st = run("a\nb\nc\n", 2, &[shift_left(1), Command::Undo]);
        assert_eq!(at(&st, Some(BytePos(st.view.cursor))), Some((1, 0)));
        assert_eq!(at(&st, st.view.change_mark_start()), Some((1, 0)));
    }

    /// An inclusive motion on a line's end is no empty region: `D` on an empty line does nothing at all
    /// (nvim's `op_delete` returns on the empty line), while `dl` there saves the line.
    #[test]
    fn an_inclusive_motion_on_a_line_end_is_not_an_empty_region() {
        let st = run("a\n\n", 2, &[Command::Delete(1, Motion::LineEnd)]);
        assert!(!st.doc.can_undo(), "`D` on an empty line makes no step");
        let st = run("a\n\n", 2, &[Command::Delete(1, Motion::Right)]);
        assert!(st.doc.can_undo(), "`dl` there saves the line");
    }

    /// The Visual twin of #2623 (review round 2): `Vd` on `[""]` is the lone-line delete (no step, the line
    /// in the register, `'[` on it, no `'.`); `vd` there is an empty region, which saves the line and sets
    /// no `'[` (nvim's `op_delete` returns on `oap->empty`).
    #[test]
    fn a_visual_delete_on_the_lone_empty_line() {
        let visual = |kind| [Command::EnterVisual { kind }, Command::DeleteSelection];
        let st = run("\n", 0, &visual(SelectKind::Linewise));
        assert_eq!(text(&st), "\n");
        assert!(!st.doc.can_undo(), "`Vd` makes no step");
        assert_eq!(at(&st, st.view.last_change()), None);
        assert_eq!(at(&st, st.view.change_mark_start()), Some((0, 0)));
        assert_eq!(st.view.registers.get(None).text(), b"\n");
        let st = run("\n", 0, &visual(SelectKind::Charwise));
        assert_eq!(text(&st), "\n");
        assert!(st.doc.can_undo(), "`vd` saves the line");
        assert!(!st.doc.is_modified());
        assert_eq!(at(&st, st.view.last_change()), None);
        assert_eq!(at(&st, st.view.change_mark_start()), None);
    }

    /// nvim's `op_delete` empty-line check (review round 3): a one-row block delete on an empty line does
    /// nothing (no step, no marks), while a block of two rows saves and marks; a charwise Visual change on
    /// the lone empty line is an empty region, an undo step, then Insert.
    #[test]
    fn a_block_delete_on_one_empty_row_is_nothing_and_an_empty_visual_change_saves() {
        let block = |extra: &[Command]| {
            let mut c = vec![Command::EnterVisual {
                kind: SelectKind::Blockwise,
            }];
            c.extend_from_slice(extra);
            c.push(Command::DeleteSelection);
            c
        };
        let st = run("\n", 0, &block(&[]));
        assert!(!st.doc.can_undo(), "one empty row: no step");
        assert_eq!(at(&st, st.view.change_mark_start()), None);
        let st = run("a\n\nb\n", 2, &block(&[]));
        assert!(!st.doc.can_undo(), "one empty row mid-buffer: no step");
        let st = run("\n\n", 0, &block(&[Command::Move(1, Motion::Down)]));
        assert!(st.doc.can_undo(), "two empty rows save");
        assert_eq!(at(&st, st.view.change_mark_start()), Some((0, 0)));
        let st = run(
            "\n",
            0,
            &[
                Command::EnterVisual {
                    kind: SelectKind::Charwise,
                },
                Command::ChangeSelection,
            ],
        );
        assert!(st.doc.can_undo(), "`vc` saves the line");
        assert_eq!(st.mode(), Mode::Insert);
        for change in [
            Command::ChangeSelection,
            Command::BlockInsert(BlockInsertKind::Change),
        ] {
            let mut cmds = block(&[]);
            cmds[1] = change;
            let st = run("\n", 0, &cmds);
            assert!(st.doc.can_undo(), "`<C-v>c` saves the line");
            assert!(!st.doc.is_modified());
            assert_eq!(st.mode(), Mode::Insert);
        }
    }

    /// `u` and `CTRL-R` of a block change over empty rows go back to the block's top-left (review round 4):
    /// the change that saved the rows began there (nvim's `uh_cursor`, set at `op_delete`'s `u_save` after
    /// the operator moved the cursor to the block's start), although it edited nothing.
    #[test]
    fn undo_of_an_empty_block_change_returns_to_its_top_left() {
        let change = [
            Command::EnterVisual {
                kind: SelectKind::Blockwise,
            },
            Command::MoveDown,
            Command::BlockInsert(BlockInsertKind::Change),
            Command::InsertChar('X'),
            Command::InsertChar('Y'),
            Command::EnterNormal,
        ];
        let mut st = run("\n\n", 0, &change);
        assert_eq!(text(&st), "XY\nXY\n");
        apply_command(&mut st, &Command::Undo);
        assert_eq!(text(&st), "\n\n");
        assert_eq!(at(&st, Some(BytePos(st.view.cursor))), Some((0, 0)));
        apply_command(&mut st, &Command::Redo);
        assert_eq!(text(&st), "XY\nXY\n");
        assert_eq!(at(&st, Some(BytePos(st.view.cursor))), Some((0, 0)));
    }
}
