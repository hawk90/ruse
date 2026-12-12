//! The LSP ex commands (F-014): `:fmt`, `:rename {new}`, `:references`, `:codeaction` send their
//! requests; the code actions resolved for the picker, and running the one the user selects.

use ruse_core::{DocumentId, Workspace};
use serde_json::Value;

use super::workspace_edit::{apply_workspace_edit, report_workspace_edit};
use super::{LspCoordinator, LspKind, Record};
use crate::app::dispatch::{Files, Highlighters};
use crate::app::messages::Status;
use crate::input::Ex;
use crate::lsp;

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
        let Some((key_s, uri)) = self.focused_server(ws, files) else {
            status.warn(self.refusal(ws, files).0.to_string());
            return true;
        };
        match ex {
            Ex::Format => {
                self.send(
                    key_s,
                    "textDocument/formatting",
                    lsp::protocol::formatting_params(&uri, 4, true),
                    LspKind::Format,
                    ws.focused_buffer(),
                );
                status.echo("formatting…");
            }
            Ex::Rename(new_name) => {
                let (line, ch) =
                    lsp::model::byte_to_lsp_pos(snapshot, ws.focused().view.cursor().0);
                self.send(
                    key_s,
                    "textDocument/rename",
                    lsp::protocol::rename_params(&uri, line, ch, new_name),
                    LspKind::Rename,
                    ws.focused_buffer(),
                );
                status.echo(format!("renaming → {new_name}…"));
            }
            Ex::References => {
                let (line, ch) =
                    lsp::model::byte_to_lsp_pos(snapshot, ws.focused().view.cursor().0);
                self.send(
                    key_s,
                    "textDocument/references",
                    lsp::protocol::references_params(&uri, line, ch, true),
                    LspKind::References,
                    ws.focused_buffer(),
                );
                status.echo("finding references…");
            }
            Ex::CodeAction => {
                let cursor = ws.focused().view.cursor().0;
                let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cursor);
                // Reconstruct the LSP diagnostics overlapping the cursor so the server offers their
                // quickfixes (alongside cursor-position assists/refactors).
                let diags = self.diagnostics.get(&ws.focused_buffer());
                let ctx: Vec<Value> = diags
                    .into_iter()
                    .flatten()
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
                            "message": d.message,
                        })
                    })
                    .collect();
                self.send(
                    key_s,
                    "textDocument/codeAction",
                    lsp::protocol::code_action_params(&uri, line, ch, Value::Array(ctx)),
                    LspKind::CodeAction,
                    ws.focused_buffer(),
                );
                status.echo("finding code actions…");
            }
            _ => unreachable!("guarded by the matches! above"),
        }
        true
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
        if !action.edit.is_empty() {
            let done = apply_workspace_edit(
                action.edit.clone(),
                &self.edit_scope(),
                ws,
                files,
                highlighters,
                rec,
            );
            // #783: the unfocused files the edit changed reach their servers now.
            self.sync_moved(ws, files, Some(ws.focused_buffer()));
            report_workspace_edit("applied", &done, status);
        }
        if let Some((command, arguments)) = &action.command {
            if let Some((key_s, _uri)) = self.focused_server(ws, files) {
                // The server is sent the action's inline edit before the command (nvim flushes its
                // pending changes before every request): every document open to it that the edit
                // changed, in any file, so the command and the edit it causes are computed against the
                // text the user sees, and the command's window records those versions (#2256).
                if !action.edit.is_empty() {
                    let moved: Vec<DocumentId> = self
                        .lsp_docs
                        .iter()
                        .filter(|(id, d)| {
                            d.server == key_s
                                && ws.document(**id).is_some_and(|doc| doc.revision() != d.rev)
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    for id in moved {
                        if let Some(doc) = ws.document(id) {
                            if let Some(bf) = files.get(&id) {
                                let eol = bf.fmt.final_newline;
                                self.sync_doc(id, &doc.snapshot(), eol);
                            }
                        }
                    }
                }
                self.send(
                    key_s,
                    "workspace/executeCommand",
                    serde_json::json!({ "command": command, "arguments": arguments }),
                    LspKind::ExecuteCommand,
                    ws.focused_buffer(),
                );
                status.echo(format!("running: {}", action.title));
            } else {
                // The server is gone since the actions were listed: say so rather than nothing.
                status.warn(self.refusal(ws, files).0.to_string());
            }
        }
    }
}
