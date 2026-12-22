//! One canary per INV-CMD-PATH path banned in `clippy.toml` (RFC-0049 slice 7, #2502). A banned path that
//! stops resolving (a function renamed or moved) is only a warning to clippy, even under `-D warnings`, and
//! the ban would silently stop. Each canary names exactly its banned path under an `#[expect]`: once the path
//! no longer resolves, the expectation is unfulfilled and the build fails. Each one is also the gate's
//! planted violation: without its `#[expect]`, clippy rejects it. Nothing here is ever called.

use super::{run_cmd, run_cmd_reported, run_repeat};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: canary for `ruse_tui::app::dispatch::run_cmd`"
)]
const _: () = {
    let _ = run_cmd;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: canary for `ruse_tui::app::dispatch::run_cmd_reported`"
)]
const _: () = {
    let _ = run_cmd_reported;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: canary for `ruse_tui::app::dispatch::run_repeat`"
)]
const _: () = {
    let _ = run_repeat;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: canary for `ruse_core::workspace::Workspace::apply`"
)]
const _: () = {
    let _ = ruse_core::Workspace::apply;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: canary for `ruse_core::editor::commit::apply_command`"
)]
const _: () = {
    let _ = ruse_core::apply_command;
};
