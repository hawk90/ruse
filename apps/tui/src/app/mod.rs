//! The application layer: the CLI entry point (`cli::run`), the event-loop hub (`session::run`), and
//! the frontend's command/ex dispatch (`dispatch`). `main.rs` is a one-line shim over `cli::run`.

pub(crate) mod abandon;
pub(crate) mod cli;
pub(crate) mod dispatch;
pub(crate) mod ex_more;
pub(crate) mod ex_print;
pub(crate) mod ex_range;
pub(crate) mod exit;
pub(crate) mod file_cmds;
pub(crate) mod fold_cmds;
pub(crate) mod indent_keys;
pub(crate) mod lsp_coordinator;
pub(crate) mod messages;
pub(crate) mod repaint;
pub(crate) mod report;
pub(crate) mod session;
pub(crate) mod set_exec;
pub(crate) mod shortmess;
pub(crate) mod snippet_session;
pub(crate) mod trace_check;
pub(crate) mod write_opts;
