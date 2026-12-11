//! Lifecycle events (RFC-0040 R3, D-081): the workspace records each buffer it wipes, each View it
//! retires and each Document it replaces, and the frontend drains the list once per pass, so one prune
//! covers every map it keys by a [`DocumentId`] or a [`ViewId`], whichever path retired the id.

use crate::{DocumentId, ViewId, Workspace};

/// How a buffer's Document was replaced under the same id ([`Lifecycle::Replaced`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Replace {
    /// Its file was re-read (`:e!`, [`Workspace::reload_focused`]).
    Reload,
    /// A terminal's lines were snapshotted (Terminal-Normal, [`Workspace::replace_snapshot`]).
    Snapshot,
}

/// One death or replacement since the last [`Workspace::take_lifecycle`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lifecycle {
    /// The buffer was wiped ([`Workspace::remove_buffer`]); its id is never handed out again.
    BufferWiped(DocumentId),
    /// The View was retired: its window closed (`close_focused`, `close_windows_showing`, `only`) or its
    /// buffer was wiped (`remove_buffer`).
    ViewRetired(ViewId),
    /// The buffer's Document was replaced: a new text, a new undo history, every anchor retired (#2074).
    Replaced {
        /// The buffer, still live under the same id.
        doc: DocumentId,
        /// What replaced it.
        reason: Replace,
    },
}

impl Workspace {
    /// The deaths and replacements since the last call, oldest first, clearing the list (RFC-0040 R3). A
    /// frontend drains it once per pass and prunes the state it keyed by the ids. A caller that never
    /// drains keeps a list of a few bytes per death.
    pub fn take_lifecycle(&mut self) -> Vec<Lifecycle> {
        std::mem::take(&mut self.lifecycle)
    }

    /// Retire View `id`: remove its arena entry and record it.
    pub(super) fn retire_view(&mut self, id: ViewId) {
        self.views.remove(id);
        self.lifecycle.push(Lifecycle::ViewRetired(id));
    }
}
