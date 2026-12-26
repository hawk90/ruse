#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../crates/core/tests/support/proptest_cases.rs"]
mod proptest_cases;
mod support;

mod session {
    mod fuzz;
    mod intercepts;
    mod intercepts_pty;
    mod paste;
    mod resource_bounds;
    mod scenarios;
}
