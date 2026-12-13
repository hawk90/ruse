//! The LSP ex commands (F-014): `:fmt`, `:rename {new}`, `:references`, `:codeaction` send their
//! requests; the code actions resolved for the picker, and running the one the user selects.

use ruse_core::Workspace;
use serde_json::Value;

use super::workspace_edit::{apply_workspace_edit, decline_file_ops, report_workspace_edit};
use super::{LspCoordinator, LspKind, Record};
use crate::app::dispatch::{Files, Highlighters};
use crate::app::messages::Status;
use crate::input::Ex;
use crate::lsp::{self, LspClient};

/// Status shown when a reply is dropped because its buffer changed since the request (#1927).
const STALE_CODE_ACTION: &str = "code action discarded: the buffer changed since the request";

impl LspCoordinator {
    /// `:fmt` / `:rename {new}` / `:references` / `:codeaction` (F-014). Returns whether the ex line was an
    /// LSP one (handled).
    pub(crate) fn on_ex(
        &mut self,
        ex: &Ex,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        status: &mut Status,
    ) -> bool {
        if !matches!(
            ex,
            Ex::Format | Ex::Rename(_) | Ex::References | Ex::CodeAction
        ) {
            return false;
        }
        let Some((key_s, uri)) = self.request_target(ws, files) else {
            status.warn(self.refusal(ws, files).0.to_string());
            return true;
        };
        let (method, params, kind, progress) = match ex {
            Ex::Format => (
                "textDocument/formatting",
                lsp::protocol::formatting_params(&uri, 4, true),
                LspKind::Format,
                "formatting…".to_string(),
            ),
            Ex::Rename(new_name) => {
                let (line, ch) =
                    lsp::model::byte_to_lsp_pos(snapshot, ws.focused().view.cursor().0);
                (
                    "textDocument/rename",
                    lsp::protocol::rename_params(&uri, line, ch, new_name),
                    LspKind::Rename,
                    format!("renaming → {new_name}…"),
                )
            }
            Ex::References => {
                let (line, ch) =
                    lsp::model::byte_to_lsp_pos(snapshot, ws.focused().view.cursor().0);
                (
                    "textDocument/references",
                    lsp::protocol::references_params(&uri, line, ch, true),
                    LspKind::References,
                    "finding references…".to_string(),
                )
            }
            Ex::CodeAction => {
                let cursor = ws.focused().view.cursor().0;
                let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cursor);
                // Reconstruct the LSP diagnostics overlapping the cursor so the server offers their
                // quickfixes (alongside cursor-position assists/refactors).
                let diags = self.diagnostics.get(ws.focused_buffer());
                let ctx: Vec<Value> = diags
                    .iter()
                    .filter(|d| d.start <= cursor && cursor <= d.end)
                    .map(|d| {
                        let (sl, sc) = lsp::model::byte_to_lsp_pos(snapshot, d.start);
                        let (el, ec) = lsp::model::byte_to_lsp_pos(snapshot, d.end);
                        serde_json::json!({
                            "range": {
                                "start": {"line": sl, "character": sc},
                                "end": {"line": el, "character": ec}
                            },
                            "severity": d.severity.to_lsp(),
                            "message": &*d.message,
                        })
                    })
                    .collect();
                (
                    "textDocument/codeAction",
                    lsp::protocol::code_action_params(&uri, line, ch, Value::Array(ctx)),
                    LspKind::CodeAction,
                    "finding code actions…".to_string(),
                )
            }
            _ => unreachable!("guarded by the matches! above"),
        };
        if self.send_or_report(key_s, method, params, kind, ws.focused_buffer(), status) {
            status.echo(progress);
        }
        true
    }

    /// `:rename` with no name (#1019): whether the name may be asked for, that is whether the focused
    /// buffer has a live server. Otherwise the reason goes on `status`, as `:rename {new}` reports it, and
    /// no prompt opens: nvim's `vim.lsp.buf.rename()` asks only when a client can rename.
    pub(crate) fn can_rename(&self, ws: &Workspace, files: &Files, status: &mut Status) -> bool {
        if self.focused_server(ws, files).is_some() {
            return true;
        }
        status.warn(self.refusal(ws, files).0.to_string());
        false
    }

    /// Send a request the user made; when it was not sent (its server exited or stopped reading its
    /// input, #2248), say why on `status` instead of nothing (#773). Whether it was sent.
    pub(super) fn send_or_report(
        &mut self,
        key: &str,
        method: &str,
        params: Value,
        kind: LspKind,
        doc: ruse_core::DocumentId,
        status: &mut Status,
    ) -> bool {
        if self.send(key, method, params, kind, doc).is_some() {
            return true;
        }
        // With no client, the reason is the kind's state (RFC-0046 R5).
        let reason = self.lsp.get(key).map_or_else(
            || self.unanswered(key),
            |c| LspClient::silent_reason(c).to_string(),
        );
        self.report_failure(key, kind, None, &reason, true, status);
        false
    }

    /// The code actions resolved this frame (the loop opens its generic picker from these).
    pub(crate) fn take_actions(&mut self) -> Option<Vec<lsp::protocol::CodeAction>> {
        self.pending_actions.take()
    }

    /// Run a selected code action (from the action picker's accept, past the `spans` borrow): apply its
    /// inline `WorkspaceEdit` (multi-file, like rename), THEN — if it carries a `command` — fire
    /// `workspace/executeCommand` for it (its result is ignored; the effect returns as a server
    /// `workspace/applyEdit`, applied in `apply_pending` while this request is pending). Executing only a
    /// user-SELECTED action's command (never auto) is the trust boundary; there is no command allowlist
    /// (docs/design/lsp.md, #1937).
    pub(crate) fn apply_code_action(
        &mut self,
        action: &lsp::protocol::CodeAction,
        ws: &mut Workspace,
        files: &mut Files,
        highlighters: &mut Highlighters,
        status: &mut Status,
        rec: Record<'_>,
    ) {
        // Trust was taken back after the actions were listed (#2005): the action is a server's, so neither
        // its edit nor its command runs.
        if !self.trusted {
            status.warn(self.refusal(ws, files).0.to_string());
            return;
        }
        // The actions were computed against the buffer at request time; one picked after that buffer
        // changed (or closed) would edit at stale positions, so it is dropped whole.
        if let Some(origin) = self.actions_origin.take() {
            if !self.admit(LspKind::CodeAction, origin.freshness(ws)) {
                status.warn(STALE_CODE_ACTION);
                return;
            }
        }
        // Its edit creates, renames or deletes files: declined whole, its command included (#1014).
        if action.file_ops {
            decline_file_ops(status);
            return;
        }
        if !action.edit.is_empty() {
            let done = apply_workspace_edit(
                action.edit.clone(),
                &self.edit_scope(),
                ws,
                files,
                highlighters,
                rec,
            );
            // #783, #2256: every file the edit changed, the focused one included, reaches its server now,
            // before the action's command (nvim flushes its pending changes before every request), so the
            // command and the edit it causes are computed against the text the user sees, and the
            // command's window records those versions.
            self.sync_moved(ws, files, None);
            report_workspace_edit("applied", &done, status);
        }
        if let Some((command, arguments)) = &action.command {
            if let Some((key_s, _uri)) = self.request_target(ws, files) {
                let sent = self.send_or_report(
                    key_s,
                    "workspace/executeCommand",
                    serde_json::json!({ "command": command, "arguments": arguments }),
                    LspKind::ExecuteCommand,
                    ws.focused_buffer(),
                    status,
                );
                if sent {
                    status.echo(format!("running: {}", action.title));
                }
            } else {
                // The server is gone since the actions were listed: say so rather than nothing.
                status.warn(self.refusal(ws, files).0.to_string());
            }
        }
    }
}
