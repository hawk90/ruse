//! ruse-core — the editor kernel.
//!
//! This crate is the reference implementation of ruse's kernel contracts. The first vertical slice
//! implements the mutation spine end-to-end, **built against the design docs, not invented**:
//!
//! - [`pos`] — typed coordinates + [`crate::text::pos::Revision`] (INV-POS-TYPED, INV-TXN).
//! - [`edit`] — the canonical [`crate::text::edit::Edit`] and the disjoint, sorted [`crate::text::edit::EditList`] (RFC-0007).
//! - [`anchor`] — the long-lived-position store: bias, span-delete policy, the §3 update rule and the
//!   §4 batched `O(A+E)` sweep (anchor-store.md / D-023 / INV-ANCHOR).
//! - [`transaction`] — [`crate::text::transaction::Transaction`] carrying `base_revision` + origin (INV-ORIGIN).
//! - [`undo`] — the branching undo tree with a chronological index (persistence §7 / INV-UNDO).
//! - [`document`] — [`crate::text::document::Document`]: atomic transaction apply, undo/redo, anchors (INV-TXN).
//! - [`snapshot`] — the immutable, revision-stamped [`crate::text::snapshot::DocumentSnapshot`] (INV-QUERY-SNAPSHOT).
//!
//! Out of scope for this slice (owned by F-008 persistence): the on-disk journal, atomic save, and
//! crash recovery. Those extend this in-memory core; the contracts here are their substrate.

// D-041: a non-test `.unwrap()` is an unjustified panic — use `.expect("<invariant>")` (the message IS the
// invariant) or a typed `Result`. Tests are exempt via `allow-unwrap-in-tests` in clippy.toml. The kernel is
// IO-free, so it prints nothing: diagnostics belong to the frontend's `tracing` sink (#990).
// The kernel has no unsafe code (RFC-0051 review: a raw write or read would make or copy a `RevisionLog`
// past the `revision_log_sites` gate). Forbidden outside tests; denied in them, where one FFI clock call
// allows it locally (`trace.rs`, `thread_cpu`).
#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(test, deny(unsafe_code))]
#![deny(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::disallowed_methods
)]
// INV-TXN (RFC-0049 R3): unit tests drive a bare `Document` directly; the lib pass still flags production
// code, where each sanctioned site carries its own `#[expect]`.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "INV-TXN: unit tests apply, undo and re-read a bare Document directly"
    )
)]

pub use crate::chars::cells::{CellRules, Tabs, VarStops};
pub mod chars;
pub mod code;
pub mod command;
pub mod editor;
pub mod interrupt;
pub mod motion;
pub mod pattern;
pub mod register;
pub mod stamped;
pub mod text;
pub mod trace;
pub mod window_options;
pub mod workspace;

/// `n` proptest cases, scaled by `RUSE_PROPTEST_SCALE` (`tests/support/proptest_cases.rs`).
#[cfg(test)]
#[allow(
    dead_code,
    reason = "shared test support: unit tests use `cases`, integration tests `beside`"
)]
#[path = "../tests/support/proptest_cases.rs"]
mod proptest_cases;
#[cfg(test)]
pub(crate) use proptest_cases::cases as test_cases;

pub use crate::chars::charclass::{char_class, is_keyword_char};
pub use crate::command::effect::Effect;
pub use crate::command::registry::{
    available, command_by_id, ArgSchema, Category, CommandId, CommandSpec, Context, When,
};
pub use crate::editor::info::{ascii_info, cursor_pos_info, file_info, utf8_info};
pub use crate::editor::keyword::{
    keyword_echo, keyword_line_numbers, keyword_list, line_text, KeywordEcho,
};
pub use crate::register::clipboard::{Clipboard, MemClipboard, NoClipboard};
pub use crate::register::expr::{
    eval as eval_expr, eval_or_empty as eval_expr_or_empty, ExprError,
};
pub use crate::text::anchor::{
    AnchorId, AnchorNs, AnchorPolicy, AnchorStore, Bias, LineGravity, LineMap, Resolved, Track,
    Tracked,
};
pub use crate::text::cause::{Cause, CauseSeq, ChangeMeta, CHANGE_META_CAP};
pub use crate::text::change_log::{
    ChangeDrain, ChangeEntry, ChangeKind, ChangeLogCap, CheckpointReason,
};
pub use crate::text::document::{BufferKind, Document, DocumentId, DocumentMut, TxnError, E21};
pub use crate::text::edit::{Edit, EditError, EditList};
pub use crate::text::pos::{BytePos, CellCol, CharPos, GraphemePos, Revision};
pub use crate::text::revision_log::{EditsSince, MAX_KEPT_BYTES, MAX_KEPT_LISTS};
pub use crate::text::snapshot::{AnchorIndex, DocumentSnapshot};
pub use crate::text::transaction::{GroupHint, Transaction, TransactionOrigin};
pub use crate::text::undo::{MonotonicSeq, UndoHistory, UndoLimits, UndoStep};
pub use crate::text::undo_cursor::{ChangeMarks, UndoCursor};
pub use code::ErrorCode;
pub use command::{
    BlockInsertKind, Command, CommandParseError, ForcedWise, MarkOp, OpKind, OpenKind,
    SearchOffset, SearchOp, SelectKind, VisualOp, WordCase,
};
pub use editor::{
    apply_command, batch_applies, commit, plan, CaretGravity, CinKey, CinOptions, EditorOption,
    EditorState, ExCmd, ExOutcome, GlobalCmd, GroupKind, IndentStyle, LineAddr, Mode, Plan,
    SortKind, SortOptions, SubAnswer, SubFlags, SubOutcome, SubRange, Substitution, View,
    DEFAULT_CINKEYS, DEFAULT_CINSCOPEDECLS, DEFAULT_LISPWORDS, MAX_APPLY_EDITS,
    MAX_APPLY_EDIT_BYTES, MAX_SHIFT_LEVELS,
};
pub use motion::{cword_span, keyword_run_start, Motion};
pub use pattern::{Magic, Match, Options as RegexOptions, Regex, RegexError};
pub use register::{RegKind, Register, RegisterStore, MAX_REGISTER_BYTES};
pub use stamped::{
    freshness, Admitted, Dropped, Freshness, FreshnessCounts, Lag, Latest, Stamped, Verdict,
};
pub use trace::{doc_hash, Trace, TraceError, MAX_REPLAY_GROWTH, TRACE_FORMAT_VERSION};
pub use window_options::WindowOptions;
pub use workspace::{Lifecycle, OptionLevel, Pane, Replace, SplitDir, ViewId, Window, Workspace};

#[cfg(test)]
mod proptest_cases_tests {
    use super::proptest_cases::{beside, cases, scaled};

    /// #2807: the deep tier's `RUSE_PROPTEST_SCALE` multiplies the cases and the reject budget alike; an
    /// unset, unparsable or zero scale leaves both as they are.
    #[test]
    fn the_proptest_scale_multiplies_cases_and_rejects() {
        let base = proptest::prelude::ProptestConfig::default().max_global_rejects;
        let deep = scaled(8, Some("16"));
        assert_eq!((deep.cases, deep.max_global_rejects), (128, base * 16));
        for scale in [None, Some("x"), Some("0"), Some("1")] {
            let c = scaled(8, scale);
            assert_eq!((c.cases, c.max_global_rejects), (8, base), "{scale:?}");
        }
        let here = std::env::var("RUSE_PROPTEST_SCALE").ok();
        assert_eq!(
            cases(8).cases,
            scaled(8, here.as_deref()).cases,
            "cases reads the scale"
        );
    }

    /// #2821: `beside` keeps a test's seeds next to its file and changes nothing else of `cases`.
    #[test]
    fn beside_persists_next_to_the_test_and_keeps_the_cases() {
        use proptest::test_runner::FileFailurePersistence;
        let config = beside(8);
        let persistence = config
            .failure_persistence
            .as_deref()
            .expect("beside persists");
        assert_eq!(
            persistence
                .as_any()
                .downcast_ref::<FileFailurePersistence>(),
            Some(&FileFailurePersistence::WithSource("proptest-regressions"))
        );
        let plain = cases(8);
        assert_eq!(
            (config.cases, config.max_global_rejects),
            (plain.cases, plain.max_global_rejects)
        );
    }
}
