//! Replay-trace text through the parser (#920): any text is a trace or a typed error, never a panic
//! (`trace::tests::from_text_never_panics_on_arbitrary_text`, #1057). A parsed trace also replays on a
//! small buffer without a panic; a replay is the same command stream a session produces.
//!
//! The replay stops once the document is past [`DOC_LIMIT`], as the proptest replay does
//! (`trace::tests::FUZZ_DOC_LIMIT`, #1224): a few short lines can grow the buffer by tens of MiB (a put
//! with a large count, an indent of a large level), and every later command then makes passes over it.
//! The fuzz checks that parsing and replay never panic, not long-line speed (#1906).

#![no_main]

use libfuzzer_sys::fuzz_target;
use ruse_core::{apply_command, doc_hash, Command, EditorState, ExCmd, Trace};

/// The largest document the replay goes on editing (the proptest's `FUZZ_DOC_LIMIT`).
const DOC_LIMIT: usize = 256 << 10;

const INITIAL: &[u8] = b"ab\ncd\n";

/// [`Trace::replay`] on [`INITIAL`], stopping after the first command that leaves the document past
/// [`DOC_LIMIT`]. An `ex_begin`/`ex_end` group holds one undo block open, as in `Trace::replay`. This
/// mirrors `Trace::replay_until` (`crates/core/src/trace.rs`, crate-private) through the public API; keep
/// the two in step.
fn bounded_replay(trace: &Trace) {
    if trace.doc_hash != doc_hash(INITIAL) {
        return; // `Trace::replay` refuses it with `HashMismatch`
    }
    let mut st = EditorState::new(INITIAL.to_vec());
    let mut depth = 0usize;
    for c in &trace.commands {
        match c {
            Command::Ex(ExCmd::Begin(_)) => {
                if depth == 0 {
                    st.doc_mut().begin_undo_block();
                }
                depth += 1;
            }
            Command::Ex(ExCmd::End) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    st.doc_mut().end_undo_block();
                }
            }
            _ => {
                let _ = apply_command(&mut st, c);
            }
        }
        if st.bytes().len() > DOC_LIMIT {
            break;
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok(trace) = Trace::from_text(&text) {
        bounded_replay(&trace);
    }
});
