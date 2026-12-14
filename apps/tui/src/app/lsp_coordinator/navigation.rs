//! Navigation (F-014): `K` hover and `<C-]>` goto-definition requests, the hover panel, the references
//! locations handed to the picker, and the diagnostics the renderer reads.

use crossterm::event::{KeyCode, KeyEvent};
use ruse_core::{DocumentId, Workspace};

use super::{LspCoordinator, LspKind};
use crate::app::dispatch::{is_ctrl, Files};
use crate::app::messages::Status;
use crate::lsp::{self, Diag};

impl LspCoordinator {
    /// `K` = hover, `<C-]>` = goto-definition (Normal, when the focused buffer has a live server). Returns
    /// whether the key was consumed: both keys fall through when there is no server, except when the trust
    /// gate keeps one from the buffer (an untrusted workspace, a file outside the trusted roots), where they
    /// say so on `status` and send nothing (#2005).
    pub(crate) fn on_normal_key(
        &mut self,
        key: KeyEvent,
        normal: bool,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        status: &mut Status,
    ) -> bool {
        // `K` only unmodified (SHIFT aside); `<C-]>` in either encoding (a legacy terminal sends `CTRL-5`).
        let k = matches!(key.code, KeyCode::Char('K')) && !crate::input::is_chord(key);
        if !(normal && (k || is_ctrl(key, ']'))) {
            return false;
        }
        if let Some((key_s, uri)) = self.request_target(ws, files) {
            let cursor = ws.focused().view.cursor();
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cursor.0);
            let (method, kind) = if k {
                ("textDocument/hover", LspKind::Hover)
            } else {
                // The jump applies only while this View is focused with its cursor here (D-080, #948).
                let view = ws.focused_view();
                ("textDocument/definition", LspKind::Goto { view, cursor })
            };
            self.send_or_report(
                key_s,
                method,
                lsp::protocol::position_params(&uri, line, ch),
                kind,
                ws.focused_buffer(),
                status,
            );
            return true;
        }
        let (why, gated) = self.refusal(ws, files);
        if gated {
            status.warn(why.to_string());
        }
        gated
    }

    /// Any key dismisses a shown hover panel (a fresh `K` re-populates it after its response).
    pub(crate) fn clear_hover(&mut self) {
        self.hover_panel = None;
    }

    /// The hover panel's overlay rows (shares the overlay slot when no picker is open).
    pub(crate) fn hover_overlay(&self) -> Option<Vec<(String, bool)>> {
        self.hover_panel
            .as_ref()
            .map(|lines| lines.iter().map(|l| (l.clone(), false)).collect())
    }

    /// The references locations resolved this frame (the loop opens its generic picker from these).
    pub(crate) fn take_refs(&mut self) -> Option<Vec<(String, u32, u32)>> {
        self.pending_refs.take()
    }

    /// The focused buffer's diagnostics (for the underline + `[E:n W:n]` status count).
    pub(crate) fn diagnostics_for(&self, id: DocumentId) -> &[Diag] {
        self.diagnostics.get(id)
    }

    /// Whether a window on `id` has a sign column: the one input of a frame's layout the LSP ingest can
    /// change (INV-REPAINT, #2469).
    pub(crate) fn has_signs(&self, id: DocumentId) -> bool {
        !self.diagnostics_for(id).is_empty()
    }

    /// Set `id`'s diagnostics as a server would publish them (the render tests).
    #[cfg(test)]
    pub(crate) fn set_diagnostics(&mut self, id: DocumentId, diags: Vec<Diag>) {
        self.diagnostics.set_fixed(id, diags);
    }
}

/// The status message for a server location whose URI does not name a local file.
pub(crate) fn not_local_file(uri: &str) -> String {
    format!("not a local file: {}", uri.escape_debug())
}
