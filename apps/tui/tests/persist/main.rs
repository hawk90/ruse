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
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../../crates/core/tests/common/proptest_cases.rs"]
mod proptest_cases;
mod readonly;
mod recovery_prompt;
mod roundtrip;
#[path = "../support/mod.rs"]
mod support;
mod write_options;
