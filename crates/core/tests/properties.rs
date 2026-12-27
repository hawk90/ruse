#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

mod properties {
    mod invariants;
    mod reference_model;
}
