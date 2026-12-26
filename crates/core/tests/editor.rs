//! The `editor` test area (RFC-0054 R3): its files are in `tests/editor/`.

#[path = "support/mod.rs"]
#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

#[path = "editor/graphemes.rs"]
mod graphemes;
#[path = "editor/long_line_columns.rs"]
mod long_line_columns;
#[path = "editor/spine.rs"]
mod spine;
