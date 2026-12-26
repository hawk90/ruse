//! The `guards` test area (RFC-0054 R3): its files are in `tests/guards/`.

#[path = "support/mod.rs"]
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

#[path = "guards/revision_log_sites.rs"]
mod revision_log_sites;
#[path = "guards/usize_coords.rs"]
mod usize_coords;
