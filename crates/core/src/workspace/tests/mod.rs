//! Unit tests of the workspace, one file per topic under `tests/`; the shared fixtures live here.

use super::*;
use crate::command::Command;
use crate::motion::Motion;
use crate::motion::Motion as Mo;
use crate::register::clipboard::MemClipboard;

fn ws() -> Workspace {
    Workspace::new(b"hello\nworld\nfoo\nbar\n".to_vec())
}

const PASTE: Command = Command::Paste {
    after: true,
    count: 1,
    move_after: false,
};

mod buffers;
mod indent;
mod lifecycle;
mod line_cmds;
mod options;
mod queries;
mod registers;
mod view_state;
mod windows;
