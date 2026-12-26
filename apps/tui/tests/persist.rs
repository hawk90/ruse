#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../crates/core/tests/support/proptest_cases.rs"]
mod proptest_cases;
mod support;

mod persist {
    mod autosave;
    mod autowrite;
    mod backup;
    mod buffer_state;
    mod commands;
    mod crash_recovery;
    mod disk_changed;
    mod encodings;
    mod encodings_pty;
    mod formats;
    mod fs_faults;
    mod journal_roundtrip;
    mod journal_torn_write;
    mod large_edit;
    mod large_file;
    mod readonly;
    mod recovery_prompt;
    mod roundtrip;
    mod write_options;
}
