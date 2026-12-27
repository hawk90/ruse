#[allow(
    dead_code,
    reason = "shared test support; not every binary uses every helper"
)]
mod support;

mod editor {
    mod graphemes;
    mod long_line_columns;
    mod spine;
}
