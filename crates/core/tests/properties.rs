//! The `properties` test area (RFC-0054 R3): its files are in `tests/properties/`.

#[path = "support/mod.rs"]
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

#[path = "properties/invariants.rs"]
mod invariants;
#[path = "properties/reference_model.rs"]
mod reference_model;
