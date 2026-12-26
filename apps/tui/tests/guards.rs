#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
#[path = "../../../crates/core/tests/support/source_scan.rs"]
mod source_scan;
mod support;

mod guards {
    mod cell_store;
    mod children_end;
    mod debug_hooks;
    mod lsp_boundary;
    mod process_ids;
    mod scratch_dirs;
    mod threads;
}
