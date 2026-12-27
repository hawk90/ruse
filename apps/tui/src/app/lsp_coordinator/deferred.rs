//! The deferred replies applied after render (`apply_pending`): the goto jump, format edits, the
//! multi-file rename, and server `workspace/applyEdit` requests with their replies. Opening a buffer
//! mutates `highlighters`, which the frame's `spans` borrow forbids during the poll.

#[cfg(test)]
use ruse_core::Stamped;
use ruse_core::{Admitted, BytePos, Dropped, ExCmd, Freshness, Workspace};

use super::navigation::not_local_file;
use super::workspace_edit::{
    apply_focused_edits, apply_workspace_edit, malformed_edit, report_workspace_edit,
    server_edit_reply, to_byte_edits, unversioned_fresh, warn_read_only, Applied, Buffers, Warns,
    STALE_REASON, STALE_SERVER_EDIT, UNSOLICITED_EDIT, UNSOLICITED_REASON,
};
use super::{GotoJump, LspCoordinator, LspKind, Record};
use crate::app::dispatch::{open_file_into_buffer, Files, Highlighters, ReadOnly};
use crate::app::messages::{Kind, Msg, Status};
use crate::app::repaint::Repaint;
use crate::lsp;
use crate::lsp::protocol::WorkspaceEdit;

/// Status shown when a reply is dropped because its buffer changed since the request (#1927).
const STALE_FORMAT: &str = "formatting discarded: the buffer changed since the request";
/// Status shown when the batch apply refuses a server's formatting edits whole (#774).
const REFUSED_FORMAT: &str = "formatting refused: the server's edits could not be applied (overlapping, out of range or too large)";
/// Status shown when a server's formatting reply holds an edit that cannot be read (#2418).
const MALFORMED_FORMAT: &str =
    "formatting refused: the server sent an edit that is not a well-formed text edit";
const STALE_RENAME: &str = "rename discarded: the buffer changed since the request";
/// Status shown when a goto is dropped because its buffer changed while its View waited at the requested
/// cursor (#948); a goto dropped because the user moved on is dropped silently.
pub(super) const STALE_GOTO: &str = "definition discarded: the buffer changed since the request";

impl LspCoordinator {
    /// Apply the deferred goto jump, format edits, and multi-file rename now render is done (opening a
    /// buffer mutates `highlighters`, which the frame's `spans` borrow forbids during the poll). A goto
    /// into the SAME file moves the cursor, and the edits to the focused buffer apply, through `rec`, which
    /// the session records in the trace (#1134, RFC-0020 R6).
    ///
    /// INV-REPAINT: [`Repaint::Now`] when it took one in (applied, declined or dropped), as each can move
    /// the cursor, change a buffer or leave a status after the frame was painted (#2446). The references
    /// and code-action lists stay for the session, which opens their pickers ([`Self::take_refs`],
    /// [`Self::take_actions`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "the session's state, lent field by field past the frame's borrows"
    )]
    pub(crate) fn apply_pending(
        &mut self,
        ws: &mut Workspace,
        files: &mut Files,
        highlighters: &mut Highlighters,
        read_only: &mut ReadOnly,
        snapshot: &[u8],
        status: &mut Status,
        rec: Record<'_>,
    ) -> Repaint {
        let repaint = Repaint::when(self.has_edit_or_jump());
        // Goto: same file → move the cursor; another file → open it, then move. Only while the buffer is
        // unchanged and the requesting View is focused with its cursor where it was (D-080, #948). It is
        // a jump: the cursor it leaves goes on the jumplist (Vim's `setpcmark`), so `CTRL-O` returns.
        // A location that is not a local file (#1936) is reported and not opened.
        let goto = self
            .goto_jump
            .take()
            .and_then(|j| self.goto_still_wanted(ws, j, status));
        let goto = goto.and_then(|(uri, l, c)| {
            let path = lsp::uri_to_path(&uri);
            if path.is_none() {
                status.error(not_local_file(&uri));
            }
            Some((path?, l, c))
        });
        if let Some((path, l, c)) = goto {
            let target = std::fs::canonicalize(&path).unwrap_or(path);
            let cur_path = files
                .get(&ws.focused_buffer())
                .and_then(|bf| std::fs::canonicalize(&bf.path).ok());
            if cur_path.as_deref() == Some(target.as_path()) {
                rec(
                    ws,
                    ExCmd::Jump(BytePos(lsp::model::lsp_pos_to_byte(snapshot, l, c))),
                );
            } else {
                // The entry goes on the requesting View's own jumplist, before the open moves the focus,
                // as a recorded jump to the cursor itself (so a trace replays it); entries name no buffer
                // yet, so `CTRL-O` from the target does not cross back (#946). A failed open leaves the
                // entry at the unmoved cursor, which the next walk folds away.
                let here = ws.focused().view.cursor();
                rec(ws, ExCmd::Jump(here));
                let opened =
                    open_file_into_buffer(&target.display().to_string(), ws, files, highlighters);
                if opened.id.is_some() {
                    let bytes = ws.focused().doc.bytes().to_vec();
                    ws.place_focused_cursor(BytePos(lsp::model::lsp_pos_to_byte(&bytes, l, c)));
                } else {
                    status.give(opened.status);
                }
            }
        }
        // Format edits: one Lsp-origin undo group — only into the buffer they were computed for, and only
        // while it is unchanged since the request (a reply for a buffer since edited or left is dropped).
        if let Some(reply) = self.pending_format.take() {
            let admitted = if reply.doc() == ws.focused_buffer() {
                self.admit(LspKind::Format, reply, ws)
            } else {
                self.drop_reply(LspKind::Format, reply.freshness(ws), "moved");
                Admitted::Drop(None, Dropped::Behind)
            };
            if let Admitted::Apply(ledits) = admitted {
                match ledits {
                    Some(ledits) if !ledits.is_empty() => {
                        let edits = to_byte_edits(&ws.focused().doc.snapshot(), ledits);
                        // Checked, then applied, as every server edit is (D-093): W10 for a 'readonly'
                        // buffer, after the report so the status shows it, as nvim warns (#2563).
                        let warns = Warns {
                            files: &*files,
                            read_only: &mut *read_only,
                        };
                        let done = apply_focused_edits(edits, ws, warns, rec);
                        if let Ok(applied @ Applied { aborted: None, .. }) = done {
                            status.info("formatted");
                            warn_read_only(&Ok(applied), status);
                        } else {
                            // A batch refused whole is not reported as formatted (#774).
                            status.give(Msg::coded(
                                Kind::Warning,
                                REFUSED_FORMAT,
                                crate::ui::codes::LSP_EDIT_REFUSED,
                            ));
                        }
                    }
                    Some(_) => {}
                    // One unreadable edit refuses the reply whole, never the rest without it (#2418).
                    None => status.give(Msg::coded(
                        Kind::Warning,
                        MALFORMED_FORMAT,
                        crate::ui::codes::LSP_EDIT_REFUSED,
                    )),
                }
            } else {
                status.warn(STALE_FORMAT);
            }
        }
        // Rename across every affected file (the multi-file WorkspaceEdit apply, shared with code actions),
        // dropped whole when the buffer it was requested from changed since; applied whole or declined
        // whole (#2418).
        if let Some(reply) = self.pending_rename.take() {
            if let Admitted::Apply(edit) = self.admit(LspKind::Rename, reply, ws) {
                match edit {
                    edit if edit.is_empty() => {}
                    WorkspaceEdit::Text(edit) => {
                        let mut bufs = Buffers {
                            ws,
                            files,
                            highlighters,
                            read_only,
                        };
                        let done = apply_workspace_edit(edit, &self.edit_scope(), &mut bufs, rec);
                        // #783: every file the rename changed, the focused one included, reaches its
                        // server now.
                        self.sync_moved(ws, files, None);
                        report_workspace_edit("renamed", &done, status);
                    }
                    WorkspaceEdit::Malformed { index, uri } => {
                        malformed_edit(index, uri, &self.cwd, status);
                    }
                    // RFC-0048: planned whole, then declined (slice 1).
                    WorkspaceEdit::Resources(changes) => {
                        self.decline_resource_ops(&changes, ws, files, status);
                    }
                }
            } else {
                status.warn(STALE_RENAME);
            }
        }
        // Server-initiated `workspace/applyEdit`: applied only when it answers a user action (an
        // executeCommand the user triggered was pending, #1937); an unsolicited one is declined. The TEXT
        // edits are checked whole, then apply as one Lsp-origin transaction per file, then the reply
        // `{applied}` goes to the (blocked) server request; when any entry fails a check (a file that is
        // not local, outside the trusted roots, a document that changed since, a buffer that cannot open or
        // change, edits that do not apply) nothing applies and the reply names it (`failedChange`, #2418).
        // An entry that names no version is judged by its own file against the version the server had when
        // the command was sent (`Exact`, D-080, RFC-0039 R2, #2256): when one fails, the edit is declined
        // whole and the user told. One with file operations is planned whole, then declined (RFC-0048
        // slice 1), the reply naming the change that failed.
        for se in std::mem::take(&mut self.pending_server_edits) {
            let fresh = |c: &mut Self, sent| match &se.edit {
                WorkspaceEdit::Text(edit) => c.admit_unversioned(edit, sent, ws),
                WorkspaceEdit::Malformed { .. } => true,
                WorkspaceEdit::Resources(changes) => {
                    let text: Vec<_> = changes
                        .iter()
                        .filter_map(|c| match c {
                            lsp::protocol::Change::Text(edit) => Some(edit.clone()),
                            _ => None,
                        })
                        .collect();
                    c.admit_unversioned(&text, sent, ws)
                }
            };
            let reply = match &se.sent {
                None => {
                    status.warn(UNSOLICITED_EDIT);
                    server_edit_reply(Err(UNSOLICITED_REASON))
                }
                Some(sent) if !fresh(self, sent) => {
                    status.give(Msg::coded(
                        Kind::Warning,
                        STALE_SERVER_EDIT,
                        crate::ui::codes::LSP_EDIT_STALE,
                    ));
                    server_edit_reply(Err(STALE_REASON))
                }
                Some(_) => match se.edit {
                    WorkspaceEdit::Resources(changes) => {
                        self.decline_resource_ops(&changes, ws, files, status)
                    }
                    edit if edit.is_empty() => server_edit_reply(Ok(&Ok(Applied::default()))),
                    WorkspaceEdit::Malformed { index, uri } => {
                        malformed_edit(index, uri, &self.cwd, status)
                    }
                    WorkspaceEdit::Text(edit) => {
                        let mut bufs = Buffers {
                            ws,
                            files,
                            highlighters,
                            read_only,
                        };
                        let done = apply_workspace_edit(edit, &self.edit_scope(), &mut bufs, rec);
                        // #783: every file it changed, the focused one included, reaches the server before
                        // the reply.
                        self.sync_moved(ws, files, None);
                        match &done {
                            Ok(Applied { aborted: None, .. }) => {
                                status.info("applied server edit");
                                warn_read_only(&done, status);
                            }
                            _ => report_workspace_edit("applied server edit", &done, status),
                        }
                        server_edit_reply(Ok(&done))
                    }
                },
            };
            if let Some(client) = self.lsp.get_mut(&se.key) {
                client.respond(se.reply_id, reply);
            }
        }
        repaint
    }

    /// Whether a solicited server edit's entries that name no version still match their documents
    /// ([`unversioned_fresh`]), counted under the `lsp.execute_command` consumer when any was judged
    /// (`Exact`: a changed document drops the edit).
    fn admit_unversioned(
        &mut self,
        edit: &[lsp::protocol::FileEdit],
        sent: &[(std::path::PathBuf, i64)],
        ws: &Workspace,
    ) -> bool {
        match unversioned_fresh(edit, sent, &self.edit_scope(), ws) {
            None => true,
            Some(fresh) => {
                let freshness = if fresh {
                    Freshness::Current
                } else {
                    Freshness::Behind
                };
                self.count_unstamped(LspKind::ExecuteCommand, freshness)
            }
        }
    }

    /// The target of a goto reply that still applies (D-080, RFC-0039 R2): `Exact` (its buffer unchanged since the
    /// request), and the View it was requested from is still live, focused and with its cursor at the
    /// requested byte. A cursor motion or a window or buffer switch with no edit drops it too, where nvim
    /// and Helix jump anyway (positions-history.md); the user repeats the request. That drop is silent (the
    /// user moved on); a drop while the View still waits where it asked, because the buffer changed, says
    /// so on `status`, as a dropped format, rename or references reply does.
    fn goto_still_wanted(
        &mut self,
        ws: &Workspace,
        jump: GotoJump,
        status: &mut Status,
    ) -> Option<(String, u32, u32)> {
        let GotoJump {
            view,
            cursor,
            target,
        } = jump;
        let kind = LspKind::Goto { view, cursor };
        let here = ws.view_is_live(view)
            && ws.focused_view() == view
            && ws.focused().view.cursor() == cursor;
        let fresh = target.freshness(ws);
        if fresh != Freshness::Gone && !here {
            self.drop_reply(kind, fresh, "moved");
            return None;
        }
        match self.admit(kind, target, ws) {
            Admitted::Apply(target) => Some(target),
            Admitted::Rebase(_) | Admitted::Drop(..) => {
                if here {
                    status.warn(STALE_GOTO);
                }
                None
            }
        }
    }

    /// Whether [`LspCoordinator::apply_pending`] has a reply to take in (#2446): a goto jump, format edits,
    /// a rename or a server's `workspace/applyEdit`. Taking it in changes the screen after the frame that
    /// ingested it was painted.
    fn has_edit_or_jump(&self) -> bool {
        self.goto_jump.is_some()
            || self.pending_format.is_some()
            || self.pending_rename.is_some()
            || !self.pending_server_edits.is_empty()
    }

    /// Whether [`LspCoordinator::apply_pending`] has an edit batch to apply (format edits, a rename, a
    /// server's `workspace/applyEdit`): the session syncs the journal before it (RFC-0023 §4).
    pub(crate) fn has_edit_batch(&self) -> bool {
        // A reply with no edits is not held (ingest judges it at once); a malformed format reply is, and
        // counts here though it edits nothing.
        self.pending_format.is_some()
            || self.pending_rename.is_some()
            || self
                .pending_server_edits
                .iter()
                .any(|se| se.sent.is_some() && !se.edit.is_empty())
    }

    /// Queue format edits for the focused buffer at its current revision, as a server's formatting
    /// response does, for a test without a server.
    #[cfg(test)]
    pub(crate) fn queue_format_edits(
        &mut self,
        ws: &Workspace,
        edits: Vec<lsp::protocol::LspTextEdit>,
    ) {
        let doc = ws.focused_buffer();
        self.seq += 1;
        let reply = Stamped::new(doc, ws.focused().doc.revision(), self.seq, Some(edits));
        self.pending_format = Some(reply);
    }

    /// Queue a references list for the picker, as a server's references response does, for a test without
    /// a server.
    #[cfg(test)]
    pub(crate) fn queue_refs(&mut self, locs: Vec<(String, u32, u32)>) {
        self.pending_refs = Some(locs);
    }
}
