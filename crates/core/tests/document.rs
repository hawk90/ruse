#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

mod document {
    mod change_log;
    mod change_meta;
    mod vertical_slice;
}
