#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../crates/core/tests/support/proptest_cases.rs"]
mod proptest_cases;
mod support;

mod vim {
    mod dot_repeat;
    mod failed_curswant;
    mod failed_dot;
    mod filter_screen_op;
    mod filter_undo;
    mod lang_arg;
    mod last_line_delete;
    mod line_undo;
    mod marks_registers;
    mod parity;
    mod pending_grammar;
    mod registers;
    mod search_history;
    mod special_keys;
    mod typeahead;
    mod undo_bound;
}
