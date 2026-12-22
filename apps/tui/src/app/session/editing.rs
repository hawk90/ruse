//! The session state a semantic command runs against (#1509).

use ruse_core::{Command, Workspace};

use crate::app::dispatch::Files;
use crate::app::messages::Status;

/// What the command path's executor (`dispatch::run_cmd`) reads and writes: the workspace, its file buffers,
/// the recorded command trace, the status line (with the `:messages` history) and the quit flag. A session
/// key handler borrows it whole next to the other session fields it uses. A command runs on it only through
/// the command path in `commands.rs` (INV-CMD-PATH): `Session::dispatch_resolved`, or `Editing::step` for a
/// step of the session's own.
pub(crate) struct Editing {
    pub(crate) ws: Workspace,
    pub(crate) files: Files,
    pub(crate) recorded: Vec<Command>,
    /// The status line's message and the `:messages` history (#1235).
    pub(crate) status: Status,
    pub(crate) quit: bool,
}
