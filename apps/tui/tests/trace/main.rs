#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../../crates/core/tests/common/proptest_cases.rs"]
mod proptest_cases;
mod replay;
mod save_check;
#[path = "../support/mod.rs"]
mod support;
