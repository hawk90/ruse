//! The editor's test suites, one file per topic under `tests/` (#1397).

use crate::editor::*;

mod emacs;
mod ex_lines;
mod insert;
mod line_model;
mod motion;
mod normal_edit;
mod op_marks;
mod registers;
mod search;
mod substitute;
mod text_object;
mod typeahead;
mod unchanged;
mod visual;

fn apply_all(st: &mut EditorState, cmds: &[Command]) {
    for c in cmds {
        apply_command(st, c);
    }
}

fn run_bytes(initial: &[u8], cmds: &[Command]) -> EditorState {
    let mut st = EditorState::new(initial.to_vec());
    apply_all(&mut st, cmds);
    st
}

fn run(initial: &str, cmds: &[Command]) -> EditorState {
    run_bytes(initial.as_bytes(), cmds)
}

fn run_setup(initial: &str, setup: impl FnOnce(&mut EditorState), cmds: &[Command]) -> EditorState {
    let mut st = EditorState::new(initial.as_bytes().to_vec());
    setup(&mut st);
    apply_all(&mut st, cmds);
    st
}

fn run_at(initial: &str, cursor: usize, cmds: &[Command]) -> EditorState {
    run_setup(initial, |st| st.set_cursor(BytePos(cursor)), cmds)
}

fn run_at_space_indent(initial: &str, cursor: usize, cmds: &[Command]) -> EditorState {
    run_setup(
        initial,
        |st| {
            st.view.indent.style = IndentStyle::Space;
            st.set_cursor(BytePos(cursor));
        },
        cmds,
    )
}

fn text(st: &EditorState) -> String {
    String::from_utf8(st.bytes().to_vec()).expect("utf8")
}
