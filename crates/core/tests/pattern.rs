//! The `pattern` test area (RFC-0054 R3): its files are in `tests/pattern/`.

#[path = "support/mod.rs"]
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

#[path = "pattern/cases.rs"]
mod cases;
#[path = "pattern/oracle.rs"]
mod oracle;
