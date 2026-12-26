//! The `document` test area (RFC-0054 R3): its files are in `tests/document/`.

#[path = "support/mod.rs"]
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

#[path = "document/change_log.rs"]
mod change_log;
#[path = "document/change_meta.rs"]
mod change_meta;
#[path = "document/vertical_slice.rs"]
mod vertical_slice;
