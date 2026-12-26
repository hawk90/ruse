//! #1650: the `'.` a run of typeahead chars leaves in Insert mode (nvim's `insertchar` takes the pending
//! plain chars as one `ins_str`, marked at its first char), and the Insert start a Select-mode replace
//! leaves. Ground truth: the `i1650_*` oracle fixtures (nvim v0.12.6).

#[cfg(test)]
mod typeahead_mark_tests {
    use crate::editor::*;

    /// Apply `cmds` from `cursor`, each as typeahead when `typeahead` is set.
    fn run_typeahead(
        initial: &str,
        cursor: usize,
        typeahead: bool,
        cmds: &[Command],
    ) -> EditorState {
        let mut st = EditorState::new(initial.as_bytes().to_vec());
        st.set_cursor(BytePos(cursor));
        st.view.typeahead = typeahead;
        for c in cmds {
            apply_command(&mut st, c);
        }
        st
    }

    fn typed(lead: Command, s: &str) -> Vec<Command> {
        let mut v = vec![lead];
        v.extend(s.chars().map(Command::InsertChar));
        v.push(Command::EnterNormal);
        v
    }

    /// `'.` after `i{s}<Esc>` from `cursor`.
    fn ins(initial: &str, cursor: usize, typeahead: bool, s: &str) -> usize {
        dot(&run_typeahead(
            initial,
            cursor,
            typeahead,
            &typed(Command::EnterInsert, s),
        ))
    }

    /// `'.` as a byte offset.
    fn dot(st: &EditorState) -> usize {
        st.view.last_change().expect("'. set").0
    }

    #[test]
    fn a_typeahead_run_marks_its_first_char() {
        // `:normal ixyz`: one run, '. on x.
        assert_eq!(ins("abc\n", 0, true, "xyz"), 0);
        // Typed one by one, '. follows each char to the last.
        assert_eq!(ins("abc\n", 0, false, "xyz"), 2);
        // `:normal lixy`: the run starts mid-line.
        assert_eq!(ins("abc\n", 1, true, "xy"), 1);
        // A blank joins a run (no abbreviations are defined).
        assert_eq!(ins("abc\n", 0, true, "a b"), 0);
    }

    #[test]
    fn special_and_multibyte_chars_end_a_run() {
        // `0` and `^` are ISSPECIAL: each goes in alone, and the char after them starts a new run.
        assert_eq!(ins("abc\n", 0, true, "x0y"), 2);
        assert_eq!(ins("abc\n", 0, true, "xy^z"), 3);
        // A multibyte char is never in a run.
        assert_eq!(ins("abc\n", 0, true, "x\u{e9}y"), 3);
        assert_eq!(ins("abc\n", 0, true, "\u{e9}xy"), 2);
    }

    #[test]
    fn a_caret_move_ends_a_run() {
        // `:normal ixy<Left>zw`: "zw" is a second run, at col 1.
        let mut cmds = vec![Command::EnterInsert];
        cmds.extend("xy".chars().map(Command::InsertChar));
        cmds.push(Command::Move(1, Motion::Left));
        cmds.extend("zw".chars().map(Command::InsertChar));
        cmds.push(Command::EnterNormal);
        assert_eq!(dot(&run_typeahead("abc\n", 0, true, &cmds)), 1);
    }

    #[test]
    fn a_run_holds_at_most_input_buflen_chars() {
        // nvim's INPUT_BUFLEN: the 101st char starts the next run.
        let text = "x".repeat(150);
        assert_eq!(ins("\n", 0, true, &text), 100);
    }

    #[test]
    fn replace_mode_takes_no_run() {
        // `:normal Rxy`: Replace replaces char by char, '. on y.
        let mut cmds = vec![Command::EnterReplace];
        cmds.extend("xy".chars().map(Command::InsertChar));
        cmds.push(Command::EnterNormal);
        assert_eq!(dot(&run_typeahead("abc\n", 0, true, &cmds)), 1);
    }

    #[test]
    fn a_select_replace_starts_the_insert_where_the_area_was() {
        // `lghm<Esc>`: '[ and '. on m at col 1, '] after it.
        let st = run_typeahead(
            "abc\n",
            1,
            false,
            &[
                Command::EnterVisual {
                    kind: SelectKind::Charwise,
                },
                Command::EnterSelect {
                    kind: SelectKind::Charwise,
                },
                Command::ReplaceSelection('m'),
                Command::EnterNormal,
            ],
        );
        assert_eq!(String::from_utf8_lossy(st.bytes()), "amc\n");
        assert_eq!(st.view.change_mark_start().map(|p| p.0), Some(1));
        assert_eq!(st.view.change_mark_end().map(|p| p.0), Some(2));
        assert_eq!(dot(&st), 1);
    }

    #[test]
    fn a_select_replace_measures_the_line_before_the_char() {
        // nvim's `Insstart_textlen` for 'formatoptions' `l`: "abcdef" with "cd" replaced is "abef" (4
        // cells) when the Insert begins, before the X goes in.
        let st = run_typeahead(
            "abcdef\n",
            2,
            false,
            &[
                Command::EnterVisual {
                    kind: SelectKind::Charwise,
                },
                Command::Move(1, Motion::Right),
                Command::EnterSelect {
                    kind: SelectKind::Charwise,
                },
                Command::ReplaceSelection('X'),
            ],
        );
        assert_eq!(String::from_utf8_lossy(st.bytes()), "abXef\n");
        assert_eq!(st.view.insstart_line, Some((0, 4)));
        assert_eq!(st.view.insstart, Some(2));
    }

    #[test]
    fn an_indenter_takes_no_run() {
        // nvim's `cindent_on()`: 'cindent' or an 'indentexpr' (the frontend's indenter) re-indents on
        // typed keys, so each char goes in alone and '. ends on the last.
        let mut st = EditorState::new(b"abc\n".to_vec());
        st.view.typeahead = true;
        st.view.set_indenter(true);
        for c in typed(Command::EnterInsert, "xyz") {
            apply_command(&mut st, &c);
        }
        assert_eq!(dot(&st), 2);
    }

    #[test]
    fn the_end_of_the_typeahead_closes_the_run() {
        // `A<C-a>z`: the CTRL-A text is a batch; z, typed after it, was not pending with it.
        let mut st = EditorState::new(b"\n".to_vec());
        st.view.set_typeahead(true);
        apply_command(&mut st, &Command::EnterInsert);
        apply_command(&mut st, &Command::InsertChar('x'));
        apply_command(&mut st, &Command::InsertChar('y'));
        assert_eq!(dot(&st), 0);
        st.view.set_typeahead(false);
        assert!(st.view.typeahead_run.is_none());
        apply_command(&mut st, &Command::InsertChar('z'));
        assert_eq!(dot(&st), 2);
    }

    #[test]
    fn a_char_typed_after_a_run_does_not_join_it() {
        // Even with the run still open, a char that is not typeahead starts afresh.
        let mut st = EditorState::new(b"\n".to_vec());
        st.view.typeahead = true;
        apply_command(&mut st, &Command::EnterInsert);
        apply_command(&mut st, &Command::InsertChar('x'));
        apply_command(&mut st, &Command::InsertChar('y'));
        st.view.typeahead = false;
        apply_command(&mut st, &Command::InsertChar('z'));
        assert_eq!(dot(&st), 2);
    }

    #[test]
    fn wrapmargin_ends_a_run_as_textwidth_does() {
        // nvim's `comp_textwidth`: with 'textwidth' 0, a window 80 wide less 'wrapmargin' 78 wraps at 2,
        // so the run "xy" stops there and z starts the next.
        let mut st = EditorState::new(b"\n".to_vec());
        st.view.set_text_cols(80);
        st.view.format.wrapmargin = 78;
        st.view.typeahead = true;
        for c in typed(Command::EnterInsert, "xyz") {
            apply_command(&mut st, &c);
        }
        assert_eq!(dot(&st), 2);
    }
}
