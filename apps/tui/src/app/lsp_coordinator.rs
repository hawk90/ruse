//! The app-layer LSP coordinator (F-014, `CAP-LSP-COORD`). Owns the app-side LSP state and drives the
//! cross-platform [`crate::lsp::LspClient`], exposing a small method surface the session event loop calls at
//! the right points — so the loop is no longer sprinkled with LSP logic. `lsp/` stays the pure client
//! (protocol/codec/model, no app types); THIS is the wiring that touches `Workspace`/`Files`/highlighters.
//!
//! Determinism boundary (F-022, RFC-0020 R6): the coordinator issues no key `Command`s. A server's edits
//! to the focused buffer are external input, so they go to the session as resolved records
//! (`ExCmd::Edits` with `TransactionOrigin::Lsp`, and `ExCmd::Place` for the cursor it leaves) through a
//! [`Record`] sink, which records them in the trace and runs them; replay applies the same edit list.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent};
use ruse_core::{
    BytePos, DocumentId, ExCmd, ExOutcome, Mode, Revision, TransactionOrigin, Workspace,
};
use serde_json::Value;

use crate::app::dispatch::{is_ctrl, open_file_into_buffer, Files, Highlighters};
use crate::app::messages::Status;
use crate::input::Ex;
use crate::lsp::{self, Diag, LspClient};

mod sync_poll;

/// Where the coordinator's writes to the focused buffer go: the session records each resolved command in
/// the trace and runs it (`dispatch::run_ex`, RFC-0020 R6).
pub(crate) type Record<'a> = &'a mut dyn FnMut(&mut Workspace, ExCmd) -> ExOutcome;

/// Apply a server's resolved byte edits to the focused buffer as one `Lsp`-origin undo group, through the
/// trace (`ex_edits`, RFC-0020 R6). Returns whether the batch applied (`apply_edits` refuses a bad one whole).
pub(crate) fn apply_lsp_edits(
    ws: &mut Workspace,
    rec: Record<'_>,
    edits: Vec<(BytePos, BytePos, String)>,
) -> bool {
    let ex = ExCmd::Edits {
        origin: TransactionOrigin::Lsp,
        edits,
    };
    rec(ws, ex) == ExOutcome::Applied(true)
}

/// Status shown when a language server is held back because the workspace is not trusted (D-058).
const UNTRUSTED_NOTICE: &str =
    "language server not started: workspace untrusted (:trust to allow, or RUSE_TRUSTED_WORKSPACES)";

/// What a pending LSP request was for, so its response (correlated by id) is dispatched correctly.
#[derive(Clone, Copy)]
enum LspKind {
    Hover,
    Goto,
    Format,
    Rename,
    /// A completion request; carries the buffer revision at request time, so a response for a stale
    /// revision (the buffer moved on since) is discarded rather than applied (F-014 live-filter).
    Completion(Revision),
    /// A references request; the response's locations are stashed for the loop to open its picker.
    References,
    /// A code-action request; the response's actions are stashed for the loop to open its picker.
    CodeAction,
    /// A `completionItem/resolve` for the pum item at this index, at the request-time revision (F-014).
    Resolve(Revision, usize),
    /// A `workspace/executeCommand` (a command-only code action) — its result is ignored; the effect
    /// returns as a server `workspace/applyEdit` (F-014).
    ExecuteCommand,
}

/// A stashed server `workspace/applyEdit`: `(serverKey, reply-id, per-file edits)`.
type ServerEdit = (
    String,
    Value,
    Vec<(String, Vec<lsp::protocol::LspTextEdit>)>,
);

/// The open completion popup menu (pum): the parsed candidates and the highlighted index (F-014 #5). The
/// typed prefix an accepted item replaces is recomputed at accept time, not stored (#1932).
struct CompletionMenu {
    items: Vec<lsp::protocol::CompletionItem>,
    selected: usize,
}

/// Owns the app-side LSP state and drives one [`LspClient`] per language server.
pub(crate) struct LspCoordinator {
    root_uri: String,
    cwd: PathBuf,
    /// The workspace-trust decision (INV-TRUST-1, D-058). Language servers execute workspace code (e.g.
    /// rust-analyzer runs `build.rs` + proc-macros), so NO server is spawned while this is false. Granted
    /// only by the user: `RUSE_TRUSTED_WORKSPACES` at startup or `:trust` (`grant_trust`).
    trusted: bool,
    /// The one-time "language servers held back: untrusted" notice was shown (not re-set every frame).
    trust_notice_shown: bool,
    /// One client per server (keyed by server command); the buffers opened into them; the servers already
    /// tried to spawn (so a missing binary is not retried each frame); the normalized diagnostics.
    lsp: HashMap<String, LspClient>,
    lsp_docs: HashMap<DocumentId, (String, i64, Revision)>, // id → (uri, version, rev)
    lsp_tried: HashSet<String>,
    diagnostics: HashMap<DocumentId, Vec<Diag>>,
    /// Pending requests keyed by (server command, request id).
    pending: HashMap<(String, i64), LspKind>,
    /// The transient hover panel (shown in the overlay slot; cleared on the next key).
    hover_panel: Option<Vec<String>>,
    /// The open completion pum (persists across frames until dismissed).
    completion: Option<CompletionMenu>,
    /// The id of the LATEST completion request — the ONLY id whose response is applied. Any other (stale,
    /// out-of-order) completion response is discarded. Cleared to `None` whenever the pum closes, so a
    /// response arriving after a close is dropped too (F-014 live-filter, request-id invalidation).
    completion_req: Option<i64>,
    /// The buffer the latest completion request was sent for. A reply opens the pum only while that
    /// buffer is focused and in Insert mode (#1921); leaving either clears the request.
    completion_doc: Option<DocumentId>,
    /// A keystroke (word char / backspace) edited the buffer while the pum was open → re-request completion
    /// once the edit is synced (set in `on_completion_key`, consumed in `sync_and_poll`).
    refilter: bool,
    /// The id of the latest `completionItem/resolve` request — the only one whose response is applied.
    resolve_req: Option<i64>,
    /// The pum index whose item to (lazily) resolve — set when the pum opens / selection moves, sent in
    /// `sync_and_poll` (gated on the item having `data` and being unresolved).
    pending_resolve: Option<usize>,
    // Deferred results — set while polling (inside the frame's `spans` borrow) and drained AFTER render.
    goto_jump: Option<(String, u32, u32)>,
    pending_edits: Vec<(BytePos, BytePos, String)>,
    pending_rename: Vec<(String, Vec<lsp::protocol::LspTextEdit>)>,
    pending_refs: Option<Vec<(String, u32, u32)>>,
    pending_actions: Option<Vec<lsp::protocol::CodeAction>>,
    /// Server `workspace/applyEdit` requests to apply + reply after render.
    pending_server_edits: Vec<ServerEdit>,
}

impl LspCoordinator {
    pub(crate) fn new(cwd: PathBuf, trusted: bool) -> LspCoordinator {
        LspCoordinator {
            root_uri: lsp::path_to_uri(&cwd),
            cwd,
            trusted,
            trust_notice_shown: false,
            lsp: HashMap::new(),
            lsp_docs: HashMap::new(),
            lsp_tried: HashSet::new(),
            diagnostics: HashMap::new(),
            pending: HashMap::new(),
            hover_panel: None,
            completion: None,
            completion_req: None,
            completion_doc: None,
            refilter: false,
            resolve_req: None,
            pending_resolve: None,
            goto_jump: None,
            pending_edits: Vec::new(),
            pending_rename: Vec::new(),
            pending_refs: None,
            pending_actions: None,
            pending_server_edits: Vec::new(),
        }
    }

    /// `:trust` — the user trusts this workspace for the session: language servers may start (the next
    /// `sync_and_poll` spawns the focused buffer's server). Not persisted (D-058).
    pub(crate) fn grant_trust(&mut self, status: &mut Status) {
        status.info(if self.trusted {
            "workspace already trusted".to_string()
        } else {
            self.trusted = true;
            format!(
                "workspace trusted for this session: language servers enabled ({})",
                self.cwd.display()
            )
        });
    }

    /// `:untrust` — take back the session's trust: no language server starts from now on (one already
    /// running keeps running until it exits).
    pub(crate) fn revoke_trust(&mut self) {
        self.trusted = false;
        self.trust_notice_shown = false;
    }

    /// The `(server key, uri)` for the FOCUSED buffer, if it is backed by a spawned+opened language server.
    fn focused_server(&self, ws: &Workspace, files: &Files) -> Option<(&'static str, String)> {
        let bid = ws.focused_buffer();
        let key = files
            .get(&bid)?
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext)
            .map(|(k, _, _)| k)?;
        let uri = self.lsp_docs.get(&bid).map(|(u, _, _)| u.clone())?;
        Some((key, uri))
    }

    /// Send a request to `key`'s client and record its pending kind; returns the request id (or `None` if
    /// the client is gone).
    fn send(&mut self, key: &str, method: &str, params: Value, kind: LspKind) -> Option<i64> {
        let client = self.lsp.get_mut(key)?;
        let rid = client.request(method, params);
        self.pending.insert((key.to_string(), rid), kind);
        Some(rid)
    }

    /// Send a `textDocument/completion` at the cursor and mark it the latest completion request (its id
    /// gates which response is applied). Shared by the `<C-x><C-o>` trigger and the live-filter re-request.
    fn request_completion(
        &mut self,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
    ) {
        if let Some((key_s, uri)) = self.focused_server(ws, files) {
            let cur = ws.focused().view.cursor().0.min(snapshot.len());
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cur);
            self.completion_req = self.send(
                key_s,
                "textDocument/completion",
                lsp::protocol::completion_params(&uri, line, ch),
                LspKind::Completion(revision),
            );
            self.completion_doc = Some(ws.focused_buffer());
        }
    }

    /// The buffer a completion reply may open the pum in now: the focused one, while it is in Insert mode.
    fn insert_doc(ws: &Workspace) -> Option<DocumentId> {
        matches!(ws.focused().view.mode(), Mode::Insert).then(|| ws.focused_buffer())
    }

    /// Close the pum and drop any in-flight completion request once the focused buffer is no longer the
    /// one it was requested for in Insert mode (Esc, a buffer switch), so a late reply is discarded.
    fn drop_completion_outside_insert(&mut self, insert_doc: Option<DocumentId>) {
        let live = self.completion_req.is_some() || self.completion.is_some();
        if live && insert_doc != self.completion_doc {
            self.close_completion();
        }
    }

    /// Apply a completion response — the pure core of the live-filter contract, unit-tested without a client.
    /// DISCARDS the response unless it is the LATEST request (`rid == completion_req`) AND the buffer has not
    /// moved since (`req_rev == current_rev`), and closes it unless `insert_doc` (the focused buffer, when it
    /// is in Insert mode) is the buffer the request was sent for (#1921). Recomputes the typed identifier prefix from the CURRENT cursor,
    /// filters items by it, and refreshes the pum — preserving the selected item by label when it survives.
    /// An empty prefix or no surviving items closes the pum.
    #[allow(clippy::too_many_arguments)] // the reply, its request, and the buffer state it is checked against
    fn ingest_completion(
        &mut self,
        rid: i64,
        req_rev: Revision,
        result: &Value,
        cur: usize,
        snapshot: &[u8],
        current_rev: Revision,
        insert_doc: Option<DocumentId>,
    ) {
        if Some(rid) != self.completion_req || req_rev != current_rev {
            return; // stale: a newer request is in flight, or the buffer moved since this one
        }
        if insert_doc != self.completion_doc {
            self.close_completion(); // Insert mode was left, or another buffer is focused
            return;
        }
        let prefix_len = identifier_prefix_len(snapshot, cur);
        if prefix_len == 0 {
            self.completion = None; // empty prefix → close rather than list the whole world
            self.completion_req = None;
            return;
        }
        let prefix =
            String::from_utf8_lossy(&snapshot[cur.saturating_sub(prefix_len)..cur]).to_lowercase();
        let items: Vec<_> = lsp::protocol::parse_completion(result)
            .into_iter()
            .filter(|it| it.label.to_lowercase().starts_with(&prefix))
            .collect();
        if items.is_empty() {
            self.completion = None;
            self.completion_req = None;
            return;
        }
        // Preserve the current selection by label when it survives the refilter; else reset to the top.
        let keep = self
            .completion
            .as_ref()
            .and_then(|m| m.items.get(m.selected))
            .map(|it| it.label.clone());
        let selected = keep
            .and_then(|lbl| items.iter().position(|it| it.label == lbl))
            .unwrap_or(0);
        self.completion = Some(CompletionMenu { items, selected });
        self.pending_resolve = Some(selected); // lazily resolve the shown selection
    }

    /// Merge a `completionItem/resolve` response into the pum item at `idx` — discarded unless it is the
    /// latest resolve request (`resolve_req` id) at the current revision and the pum + index are still valid.
    fn ingest_resolve(
        &mut self,
        rid: i64,
        req_rev: Revision,
        idx: usize,
        result: &Value,
        current_rev: Revision,
    ) {
        if Some(rid) != self.resolve_req || req_rev != current_rev {
            return; // stale: superseded, or the buffer moved since the request
        }
        if let Some(item) = self.completion.as_mut().and_then(|m| m.items.get_mut(idx)) {
            lsp::protocol::apply_resolve(item, result);
        }
    }

    /// Apply the deferred goto jump, format edits, and multi-file rename now render is done (opening a
    /// buffer mutates `highlighters`, which the frame's `spans` borrow forbids during the poll). A goto
    /// into the SAME file moves the cursor, and the edits to the focused buffer apply, through `rec`, which
    /// the session records in the trace (#1134, RFC-0020 R6).
    pub(crate) fn apply_pending(
        &mut self,
        ws: &mut Workspace,
        files: &mut Files,
        highlighters: &mut Highlighters,
        snapshot: &[u8],
        status: &mut Status,
        rec: Record<'_>,
    ) {
        // Goto: same file → move the cursor; another file → open it, then move.
        // A location that is not a local file (#1936) is reported and not opened.
        let goto = self.goto_jump.take().and_then(|(uri, l, c)| {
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
                    ExCmd::Place(BytePos(lsp::model::lsp_pos_to_byte(snapshot, l, c))),
                );
            } else {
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
        // Format edits: one Lsp-origin undo group.
        if !self.pending_edits.is_empty() {
            apply_lsp_edits(ws, rec, std::mem::take(&mut self.pending_edits));
            status.info("formatted");
        }
        // Rename across every affected file (the multi-file WorkspaceEdit apply, shared with code actions).
        if !self.pending_rename.is_empty() {
            let edit = std::mem::take(&mut self.pending_rename);
            let tally = apply_workspace_edit(edit, ws, files, highlighters, rec);
            report_workspace_edit("renamed", tally, status);
        }
        // Server-initiated `workspace/applyEdit` (from an executeCommand): apply the TEXT edits as one
        // Lsp-origin transaction per file, then reply `{applied}` to the (blocked) server request. Trust:
        // text edits only (resource ops are already dropped by parse_workspace_edit), no process execution.
        // An edit naming a file that is not local is skipped, and the reply says it was not fully applied.
        for (key, id, edit) in std::mem::take(&mut self.pending_server_edits) {
            let mut reply = serde_json::json!({ "applied": !edit.is_empty() });
            if !edit.is_empty() {
                let tally = apply_workspace_edit(edit, ws, files, highlighters, rec);
                if tally.skipped > 0 {
                    reply = serde_json::json!({
                        "applied": false,
                        "failureReason": format!("{} edited file(s) not local", tally.skipped),
                    });
                    report_workspace_edit("applied server edit", tally, status);
                } else {
                    status.info("applied server edit");
                }
            }
            if let Some(client) = self.lsp.get_mut(&key) {
                client.respond(id, reply);
            }
        }
    }

    /// Whether [`LspCoordinator::apply_pending`] has an edit batch to apply (format edits, a rename, a
    /// server's `workspace/applyEdit`): the session syncs the journal before it (RFC-0023 §4).
    pub(crate) fn has_edit_batch(&self) -> bool {
        !self.pending_edits.is_empty()
            || !self.pending_rename.is_empty()
            || self
                .pending_server_edits
                .iter()
                .any(|(_, _, e)| !e.is_empty())
    }

    /// Queue format edits as a server's formatting response does, for a test without a server.
    #[cfg(test)]
    pub(crate) fn queue_format_edits(&mut self, edits: Vec<(BytePos, BytePos, String)>) {
        self.pending_edits = edits;
    }

    /// The references locations resolved this frame (the loop opens its generic picker from these).
    pub(crate) fn take_refs(&mut self) -> Option<Vec<(String, u32, u32)>> {
        self.pending_refs.take()
    }

    /// The code actions resolved this frame (the loop opens its generic picker from these).
    pub(crate) fn take_actions(&mut self) -> Option<Vec<lsp::protocol::CodeAction>> {
        self.pending_actions.take()
    }

    /// Run a selected code action (from the action picker's accept, past the `spans` borrow): apply its
    /// inline `WorkspaceEdit` (multi-file, like rename), THEN — if it carries a `command` — fire
    /// `workspace/executeCommand` for it (its result is ignored; the effect returns as a server
    /// `workspace/applyEdit`, applied in `apply_pending`). Executing only a user-SELECTED action's command
    /// (never auto) is the trust boundary; a namespace allowlist is future hardening.
    pub(crate) fn apply_code_action(
        &mut self,
        action: &lsp::protocol::CodeAction,
        ws: &mut Workspace,
        files: &mut Files,
        highlighters: &mut Highlighters,
        status: &mut Status,
        rec: Record<'_>,
    ) {
        if !action.edit.is_empty() {
            let tally = apply_workspace_edit(action.edit.clone(), ws, files, highlighters, rec);
            report_workspace_edit("applied", tally, status);
        }
        if let Some((command, arguments)) = &action.command {
            if let Some((key_s, _uri)) = self.focused_server(ws, files) {
                self.send(
                    key_s,
                    "workspace/executeCommand",
                    serde_json::json!({ "command": command, "arguments": arguments }),
                    LspKind::ExecuteCommand,
                );
                status.echo(format!("running: {}", action.title));
            }
        }
    }

    /// The working directory, for relativizing picker paths.
    pub(crate) fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    /// Any key dismisses a shown hover panel (a fresh `K` re-populates it after its response).
    pub(crate) fn clear_hover(&mut self) {
        self.hover_panel = None;
    }

    /// Close the completion pum AND clear the latest-request id, so a completion response arriving after the
    /// close is discarded (its id no longer matches `completion_req`).
    fn close_completion(&mut self) {
        self.completion = None;
        self.completion_req = None;
        self.completion_doc = None;
        self.resolve_req = None;
        self.pending_resolve = None;
    }

    /// The completion pum owns the keystream while open: `<C-n>`/`↓` and `<C-p>`/`↑` move (wrapping),
    /// `<CR>`/`<Tab>` accept (replace the typed prefix, stay in Insert), `<Esc>` closes; any OTHER key
    /// closes the menu and returns `false` so the keypress still types. Returns whether the key was consumed.
    pub(crate) fn on_completion_key(
        &mut self,
        key: KeyEvent,
        ws: &mut Workspace,
        status: &mut Status,
        rec: Record<'_>,
    ) -> bool {
        let Some(menu) = self.completion.as_mut() else {
            return false;
        };
        let n = menu.items.len().max(1);
        if is_ctrl(key, 'n') || key.code == KeyCode::Down {
            menu.selected = (menu.selected + 1) % n;
            self.pending_resolve = Some(menu.selected);
            return true;
        }
        if is_ctrl(key, 'p') || key.code == KeyCode::Up {
            menu.selected = (menu.selected + n - 1) % n;
            self.pending_resolve = Some(menu.selected);
            return true;
        }
        if key.code == KeyCode::Esc {
            self.close_completion();
            return true;
        }
        if matches!(key.code, KeyCode::Enter | KeyCode::Tab) {
            let item = menu.items[menu.selected].clone();
            self.close_completion();
            // The replaced span is the identifier typed before the cursor NOW, recomputed from the current
            // bytes: keys typed since the last reply (live-filter) changed it (#1932). The run is ASCII, so
            // `start` is never inside a UTF-8 sequence.
            let bytes = ws.focused().doc.bytes().to_vec();
            let cursor = ws.focused().view.cursor().0.min(bytes.len());
            let start = cursor - identifier_prefix_len(&bytes, cursor);
            // A snippet item's `insert` is a snippet body → expand to plain text + the first-tabstop cursor;
            // a plain item inserts literally (cursor after it).
            let (text, caret) = if item.snippet {
                let e = lsp::snippet::expand(&item.insert);
                (e.text, e.cursor)
            } else {
                (item.insert.clone(), item.insert.len())
            };
            // The resolved `additionalTextEdits` (e.g. an auto-import), converted to byte edits against the
            // CURRENT bytes and combined with the main insert into ONE Lsp-origin transaction. Cross-file
            // edits (uri != focused) are dropped this slice. The caret is shifted by imports landing before it.
            let lines = lsp::model::LineStarts::new(&bytes);
            let mut edits = vec![(BytePos(start), BytePos(cursor), text)];
            let mut shift: isize = 0;
            for (uri, ledits) in &item.additional {
                if !uri.is_empty() {
                    continue; // additionalTextEdits target the completed (focused) doc; others deferred
                }
                for &((sl, sc), (el, ec), ref t) in ledits {
                    let s = lines.lsp_pos_to_byte(sl, sc);
                    let e = lines.lsp_pos_to_byte(el, ec);
                    if e <= start {
                        shift += t.len() as isize - (e as isize - s as isize);
                    }
                    edits.push((BytePos(s), BytePos(e), t.clone()));
                }
            }
            apply_lsp_edits(ws, rec, edits);
            let caret_pos = (start as isize + caret as isize + shift).max(0) as usize;
            rec(ws, ExCmd::Place(BytePos(caret_pos)));
            status.echo(format!("completed: {}", item.label));
            return true;
        }
        // Live-filter: a word char or backspace edits the buffer AND keeps the pum open — the edit falls
        // through to be typed, and `refilter` triggers a fresh request (at the new revision) in sync_and_poll.
        let word_char = matches!(key.code, KeyCode::Char(c) if c.is_alphanumeric() || c == '_');
        if word_char || key.code == KeyCode::Backspace {
            self.refilter = true;
            return false; // do NOT consume — let the key edit the buffer
        }
        self.close_completion(); // any other key (space, punctuation, …): dismiss, then type it
        false
    }

    /// `<C-x><C-o>` in Vim/Native Insert opens the omni-completion pum (F-014). The Vim insert engine owns
    /// the `i_CTRL-X` submode: `ctrl_x_pending` is its armed flag, and this claims only the `<C-o>` that
    /// follows it, and only when the focused buffer has a live server. Every other submode key goes on to
    /// the engine with the submode intact (#602). `<C-o>` with no server reports nvim's `E764` (no
    /// `'omnifunc'`) and also goes on, so the engine ends the submode inserting nothing. Returns whether
    /// the key was consumed; the caller then ends the engine's submode.
    #[allow(clippy::too_many_arguments)] // the omni trigger needs the full key + workspace + LSP context
    pub(crate) fn on_omni_key(
        &mut self,
        key: KeyEvent,
        ctrl_x_pending: bool,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
        emacs_profile: bool,
        status: &mut Status,
    ) -> bool {
        let vim_insert = matches!(ws.focused().view.mode(), Mode::Insert) && !emacs_profile;
        if !(vim_insert && ctrl_x_pending && is_ctrl(key, 'o')) {
            return false;
        }
        if self.focused_server(ws, files).is_none() {
            status.error("E764: Option 'omnifunc' is not set");
            return false;
        }
        self.request_completion(ws, files, snapshot, revision);
        if self.completion_req.is_some() {
            status.echo("completing…");
        }
        true
    }

    /// `K` = hover, `<C-]>` = goto-definition (Normal, when the focused buffer has a live server). Returns
    /// whether the key was consumed (both keys fall through when there is no server).
    pub(crate) fn on_normal_key(
        &mut self,
        key: KeyEvent,
        normal: bool,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
    ) -> bool {
        // `K` only unmodified (SHIFT aside); `<C-]>` in either encoding (a legacy terminal sends `CTRL-5`).
        let k = matches!(key.code, KeyCode::Char('K')) && !crate::input::is_chord(key);
        if !(normal && (k || is_ctrl(key, ']'))) {
            return false;
        }
        if let Some((key_s, uri)) = self.focused_server(ws, files) {
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, ws.focused().view.cursor().0);
            let hover = k;
            let method = if hover {
                "textDocument/hover"
            } else {
                "textDocument/definition"
            };
            self.send(
                key_s,
                method,
                lsp::protocol::position_params(&uri, line, ch),
                if hover { LspKind::Hover } else { LspKind::Goto },
            );
            return true;
        }
        false
    }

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
            status.warn(
                if self.trusted {
                    "no language server for this buffer"
                } else {
                    UNTRUSTED_NOTICE
                }
                .to_string(),
            );
            return true;
        };
        match ex {
            Ex::Format => {
                self.send(
                    key_s,
                    "textDocument/formatting",
                    lsp::protocol::formatting_params(&uri, 4, true),
                    LspKind::Format,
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
                );
                status.echo("finding code actions…");
            }
            _ => unreachable!("guarded by the matches! above"),
        }
        true
    }

    // --- render inputs (getters the loop folds into its render call / overlay chains / poll-gate) ---

    /// The focused buffer's diagnostics (for the underline + `[E:n W:n]` status count).
    pub(crate) fn diagnostics_for(&self, id: DocumentId) -> &[Diag] {
        self.diagnostics.get(&id).map_or(&[][..], Vec::as_slice)
    }

    /// The completion pum view for the renderer: `(items, selected)`.
    pub(crate) fn completion_view(&self) -> Option<(&[lsp::protocol::CompletionItem], usize)> {
        self.completion
            .as_ref()
            .map(|m| (m.items.as_slice(), m.selected))
    }

    /// The hover panel's overlay rows (shares the overlay slot when no picker is open).
    pub(crate) fn hover_overlay(&self) -> Option<Vec<(String, bool)>> {
        self.hover_panel
            .as_ref()
            .map(|lines| lines.iter().map(|l| (l.clone(), false)).collect())
    }

    /// Whether any language server is live (so the loop polls with a timeout for async diagnostics).
    pub(crate) fn has_live_client(&self) -> bool {
        !self.lsp.is_empty()
    }
}

/// Apply a `WorkspaceEdit` (per-file UTF-16 `TextEdit`s) across every affected file, returning
/// `(files, edits)` applied. Each file is focused in turn (reuse an open buffer, else open it), its edits
/// are mapped to byte offsets against ITS OWN bytes, and applied as one `Lsp`-origin undo group; then the
/// original buffer is refocused. Opened files are modified buffers the user saves. Shared by rename and
/// code-action apply. Must run AFTER render (opening a buffer mutates `highlighters`). The edits to the
/// buffer that was focused go through `rec` (the trace, RFC-0020 R6); a trace follows one document, so the
/// edits to other files are applied without a record, as a cursor placed there is.
fn apply_workspace_edit(
    edit: Vec<(String, Vec<lsp::protocol::LspTextEdit>)>,
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    rec: Record<'_>,
) -> EditTally {
    let mut tally = EditTally::default();
    if edit.is_empty() {
        return tally;
    }
    let orig = ws.focused_buffer();
    for (uri, ledits) in edit {
        // A file that is not local (#1936) is skipped and counted, never resolved against the cwd.
        let Some(path) = lsp::uri_to_path(&uri) else {
            tally.skipped += 1;
            continue;
        };
        let target = std::fs::canonicalize(&path).unwrap_or(path);
        // The open helper reuses a buffer already holding the file (#848). A file it could not open
        // (read error, or a recovery journal the user kept) is skipped rather than having its edits
        // land in whatever buffer happens to be focused.
        let opened = open_file_into_buffer(&target.display().to_string(), ws, files, highlighters);
        if opened.id.is_none() {
            continue;
        }
        let bytes = ws.focused().doc.bytes().to_vec();
        let lines = lsp::model::LineStarts::new(&bytes);
        let byte_edits: Vec<(BytePos, BytePos, String)> = ledits
            .into_iter()
            .map(|((sl, sc), (el, ec), text)| {
                (
                    BytePos(lines.lsp_pos_to_byte(sl, sc)),
                    BytePos(lines.lsp_pos_to_byte(el, ec)),
                    text,
                )
            })
            .collect();
        tally.edits += byte_edits.len();
        if ws.focused_buffer() == orig {
            apply_lsp_edits(ws, rec, byte_edits);
        } else {
            ws.apply_edits(&byte_edits, TransactionOrigin::Lsp);
        }
        tally.files += 1;
    }
    ws.focus_buffer(orig);
    tally
}

/// What [`apply_workspace_edit`] did: the files and edits applied, and how many files it skipped because
/// their URI does not name a local file.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct EditTally {
    files: usize,
    edits: usize,
    skipped: usize,
}

/// Report a [`apply_workspace_edit`] result on the status line as `<verb>: N edit(s) across M file(s)`,
/// as a warning naming the skipped files when any URI was not a local file.
fn report_workspace_edit(verb: &str, t: EditTally, status: &mut Status) {
    let done = format!("{verb}: {} edit(s) across {} file(s)", t.edits, t.files);
    if t.skipped > 0 {
        status.warn(format!(
            "{done}; skipped {} file(s) not on the local file system",
            t.skipped
        ));
    } else {
        status.info(done);
    }
}

/// The status message for a server location whose URI does not name a local file.
pub(crate) fn not_local_file(uri: &str) -> String {
    format!("not a local file: {}", uri.escape_debug())
}

/// The byte length of the identifier run (`[A-Za-z0-9_]`) immediately before `cur` in `snapshot` — the
/// prefix a completion filters by and the accepted item replaces.
fn identifier_prefix_len(snapshot: &[u8], cur: usize) -> usize {
    let cur = cur.min(snapshot.len());
    snapshot[..cur]
        .iter()
        .rev()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_')
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::dispatch::run_ex;
    use serde_json::json;

    /// #1936: a rename whose edits name files that are not local (another host, an authority that only
    /// starts with `localhost`, another scheme, a bare path) opens and edits no buffer; the edit to a local
    /// file in the same rename still applies, and the status line reports the skipped files.
    #[test]
    fn rename_skips_edits_to_files_that_are_not_local() {
        let dir = crate::TestDir::new("lsp-rename-uri");
        let local = dir.join("a.rs");
        std::fs::write(&local, "old\n").unwrap();
        let edit = |text: &str| vec![((0, 0), (0, 3), text.to_string())];
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let mut files = Files::new();
        let mut highlighters = Highlighters::new();
        let mut status = Status::default();
        let mut c = LspCoordinator::new(dir.to_path_buf(), true);
        c.pending_rename = vec![
            ("file://host/a.rs".to_string(), edit("bad")),
            ("file://localhostfoo/a.rs".to_string(), edit("bad")),
            ("http://a/b".to_string(), edit("bad")),
            ("a.rs".to_string(), edit("bad")),
            (lsp::path_to_uri(&local), edit("new")),
        ];
        let snapshot = ws.focused().doc.bytes().to_vec();
        let mut recorded = 0;
        c.apply_pending(
            &mut ws,
            &mut files,
            &mut highlighters,
            &snapshot,
            &mut status,
            &mut |_, _| {
                recorded += 1;
                ExOutcome::Done
            },
        );
        assert_eq!(recorded, 0, "the focused buffer is not edited");
        assert_eq!(ws.focused().doc.bytes(), b"fn main() {}\n");
        let docs: Vec<Vec<u8>> = ws
            .buffers()
            .iter()
            .map(|b| ws.document(b.id).unwrap().bytes().to_vec())
            .collect();
        assert_eq!(docs.len(), 2, "only the local file was opened: {docs:?}");
        assert!(docs.contains(&b"new\n".to_vec()), "{docs:?}");
        assert_eq!(
            status.text(),
            "renamed: 1 edit(s) across 1 file(s); skipped 4 file(s) not on the local file system"
        );
    }

    fn item(label: &str) -> lsp::protocol::CompletionItem {
        lsp::protocol::CompletionItem {
            label: label.to_string(),
            insert: label.to_string(),
            detail: None,
            snippet: false,
            documentation: None,
            additional: Vec::new(),
            raw: serde_json::json!({"label": label}),
            resolved: false,
        }
    }

    fn menu(items: &[&str], selected: usize) -> CompletionMenu {
        CompletionMenu {
            items: items.iter().map(|l| item(l)).collect(),
            selected,
        }
    }

    /// The live-filter contract (F-014), tested WITHOUT a server: `ingest_completion` applies a response only
    /// when it is the latest request (id) at the current revision, recomputes the prefix, filters, preserves
    /// the selection when the item survives, and closes on an empty prefix / no matches.
    #[test]
    fn ingest_completion_stale_and_refilter_contract() {
        let bytes = b"let wi"; // cursor at 6 → identifier prefix "wi" (len 2)
        let cur = bytes.len();
        let rev = Revision::ZERO;
        let newer = rev.next();
        let ins = Some(Workspace::new(&b""[..]).focused_buffer()); // the requesting buffer, in Insert
        let result =
            json!({"items": [{"label": "width"}, {"label": "window"}, {"label": "wibble"}]});

        // STALE by request-id: a response whose id isn't the latest is discarded.
        let mut c = LspCoordinator::new(std::path::PathBuf::from("/"), true);
        c.completion_req = Some(9);
        c.completion_doc = ins;
        c.ingest_completion(1, rev, &result, cur, bytes, rev, ins);
        assert!(c.completion.is_none(), "wrong id → discarded");

        // STALE by revision: the buffer moved on since the request → discarded.
        c.completion_req = Some(1);
        c.completion_doc = ins;
        c.ingest_completion(1, rev, &result, cur, bytes, newer, ins);
        assert!(c.completion.is_none(), "req_rev != current → discarded");

        // FRESH: latest id + matching revision → open, filtered to the "wi" prefix (width/window/wibble).
        c.completion_req = Some(1);
        c.completion_doc = ins;
        c.ingest_completion(1, rev, &result, cur, bytes, rev, ins);
        let m = c.completion.as_ref().expect("fresh response opens the pum");
        assert_eq!(m.items.len(), 3);

        // SELECTION PRESERVED across a refilter when the selected label survives.
        c.completion = Some(menu(&["width", "window", "wibble"], 1)); // "window" selected
        c.completion_req = Some(2);
        c.completion_doc = ins;
        c.ingest_completion(2, rev, &result, cur, bytes, rev, ins);
        let m = c.completion.as_ref().unwrap();
        assert_eq!(
            m.items[m.selected].label, "window",
            "selection kept by label"
        );

        // EMPTY PREFIX closes the pum (cursor not after an identifier char).
        c.completion = Some(menu(&["width"], 0));
        c.completion_req = Some(3);
        c.completion_doc = ins;
        c.ingest_completion(3, rev, &result, 0, b" ", rev, ins);
        assert!(c.completion.is_none(), "empty prefix → closed");
        assert!(
            c.completion_req.is_none(),
            "closing clears the latest-id guard"
        );
    }

    /// #1921: a completion reply opens the pum only in the buffer it was requested for, while that buffer
    /// is in Insert mode. Leaving Insert (Esc) or focusing another buffer before the reply drops the
    /// in-flight request on the next tick, and a reply ingested in that state closes instead of opening.
    /// Ground truth, Neovim 0.12.6 `runtime/lua/vim/lsp/completion.lua` (`trigger`'s reply handler): it
    /// returns without showing a menu when `nvim_get_mode().mode` is not `i`/`ic` or the cursor row
    /// changed; and `complete()` outside Insert mode is `E785: complete() can only be used in Insert mode`.
    #[test]
    fn completion_reply_after_leaving_insert_or_the_buffer_is_dropped() {
        let result = json!({"items": [{"label": "width"}]});
        let bytes = b"wi";
        let mut ws = Workspace::new(&bytes[..]);
        let rev = ws.focused().doc.revision();
        let doc = ws.focused_buffer();
        let files = Files::new();
        let mut status = Status::default();
        let mut c = LspCoordinator::new(PathBuf::from("/"), true);
        let arm = |c: &mut LspCoordinator| {
            c.completion_req = Some(1);
            c.completion_doc = Some(doc);
        };

        // Insert mode in the requesting buffer: the reply opens the pum.
        ws.apply(&ruse_core::Command::EnterInsert);
        arm(&mut c);
        c.sync_and_poll(&ws, &files, rev, bytes, &mut status);
        assert!(
            c.completion_req.is_some(),
            "still in Insert: the request stays in flight"
        );
        c.ingest_completion(
            1,
            rev,
            &result,
            2,
            bytes,
            rev,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(c.completion.is_some(), "reply in Insert opens the pum");

        // Esc before the reply: the next tick drops the request, and a late reply opens nothing.
        c.close_completion();
        arm(&mut c);
        ws.apply(&ruse_core::Command::EnterNormal);
        c.sync_and_poll(&ws, &files, rev, bytes, &mut status);
        assert!(
            c.completion_req.is_none(),
            "leaving Insert drops the request"
        );
        c.ingest_completion(
            1,
            rev,
            &result,
            2,
            bytes,
            rev,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(
            c.completion.is_none(),
            "late reply in Normal mode is dropped"
        );

        // Even a reply ingested before that tick (same frame as the Esc) closes instead of opening.
        arm(&mut c);
        c.ingest_completion(
            1,
            rev,
            &result,
            2,
            bytes,
            rev,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(c.completion.is_none() && c.completion_req.is_none());

        // Another buffer focused (in Insert) before the reply: dropped too.
        arm(&mut c);
        let other = ws.add_buffer(&b"wi"[..], None);
        assert!(ws.focus_buffer(other));
        ws.apply(&ruse_core::Command::EnterInsert);
        assert_eq!(LspCoordinator::insert_doc(&ws), Some(other));
        c.sync_and_poll(&ws, &files, rev, bytes, &mut status);
        assert!(
            c.completion_req.is_none(),
            "a buffer switch drops the request"
        );
        arm(&mut c);
        c.ingest_completion(
            1,
            rev,
            &result,
            2,
            bytes,
            rev,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(
            c.completion.is_none(),
            "reply for another buffer is dropped"
        );
    }

    /// Open the pum on a reply for the focused buffer of `ws` (Insert mode, cursor at the end of `text`).
    fn open_menu(text: &str) -> (Workspace, LspCoordinator) {
        let mut ws = Workspace::new(text.as_bytes());
        ws.apply(&ruse_core::Command::EnterInsert);
        ws.place_focused_cursor(BytePos(text.len()));
        let rev = ws.focused().doc.revision();
        let mut c = LspCoordinator::new(PathBuf::from("/"), true);
        c.completion_req = Some(1);
        c.completion_doc = Some(ws.focused_buffer());
        let result = json!({"items": [{"label": "width"}]});
        let ins = LspCoordinator::insert_doc(&ws);
        c.ingest_completion(1, rev, &result, text.len(), text.as_bytes(), rev, ins);
        assert!(c.completion.is_some(), "the reply opens the pum");
        (ws, c)
    }

    /// Edit the buffer as a keystroke typed past the pum does: replace `[s, e)` with `t`, cursor after it.
    fn type_edit(ws: &mut Workspace, s: usize, e: usize, t: &str) {
        let mut recorded = Vec::new();
        let edits = vec![(BytePos(s), BytePos(e), t.to_string())];
        assert!(apply_lsp_edits(
            ws,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
            edits
        ));
        ws.place_focused_cursor(BytePos(s + t.len()));
    }

    /// Accept the selected item with `<CR>`; return the buffer.
    fn accept(ws: &mut Workspace, c: &mut LspCoordinator) -> String {
        let mut recorded = Vec::new();
        let mut status = Status::default();
        let enter = KeyEvent::from(KeyCode::Enter);
        assert!(
            c.on_completion_key(enter, ws, &mut status, &mut |ws, ex| run_ex(
                ex,
                ws,
                &mut recorded
            ))
        );
        String::from_utf8(ws.focused().doc.bytes().to_vec()).expect("valid UTF-8")
    }

    /// #1932: accepting replaces the identifier typed before the cursor at accept time, not the prefix the
    /// last reply saw. Ground truth, Neovim 0.12.6 (`nvim --clean`, an `omnifunc` returning `width`/`window`,
    /// `completeopt=menuone,noinsert`): `A wi<C-x><C-o>d<CR>` on `let ` gives `let  width`; with
    /// `noselect`, `A wid<C-x><C-o><BS><C-n><C-y>` gives `let  width`.
    #[test]
    fn accept_replaces_the_prefix_typed_since_the_reply() {
        // `wi` at the reply, then `d` typed before the refilter reply: `wid` is replaced.
        let (mut ws, mut c) = open_menu("let wi");
        type_edit(&mut ws, 6, 6, "d");
        assert_eq!(accept(&mut ws, &mut c), "let width");

        // `éwi` at the reply, then Backspace: `w` is replaced and the `é` stays whole.
        let (mut ws, mut c) = open_menu("éwi");
        type_edit(&mut ws, 3, 4, "");
        assert_eq!(accept(&mut ws, &mut c), "éwidth");
    }

    proptest::proptest! {
        /// Whatever the text and the char boundary the cursor sits on, accepting never splits a UTF-8
        /// sequence: the result is the text with the ASCII identifier run before the cursor replaced.
        #[test]
        fn accept_never_splits_a_utf8_sequence(
            before in "[a-z_é한 ]{0,8}[ é한]wi",
            typed in "[a-zé한_ ]{0,3}",
            after in "[a-z é]{0,4}",
        ) {
            let (mut ws, mut c) = open_menu(&before);
            let at = before.len();
            type_edit(&mut ws, at, at, &typed);
            let text = format!("{before}{typed}");
            let after_at = text.len();
            type_edit(&mut ws, after_at, after_at, &after);
            ws.place_focused_cursor(BytePos(after_at));
            let got = accept(&mut ws, &mut c);
            let keep = text.trim_end_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '_');
            proptest::prop_assert_eq!(got, format!("{keep}width{after}"));
        }
    }

    /// `ingest_resolve` merges only for the latest request at the current revision with a valid index; every
    /// stale / out-of-bounds case is a no-op (F-014 resolve contract).
    #[test]
    fn ingest_resolve_stale_index_and_merge() {
        let rev = Revision::ZERO;
        let resolved = json!({"detail": "struct HashMap"});
        let mut c = LspCoordinator::new(std::path::PathBuf::from("/"), true);
        c.completion = Some(menu(&["HashMap", "HashSet"], 0));
        let detail0 = |c: &LspCoordinator| c.completion.as_ref().unwrap().items[0].detail.clone();

        c.resolve_req = Some(9); // stale id
        c.ingest_resolve(1, rev, 0, &resolved, rev);
        assert_eq!(detail0(&c), None);

        c.resolve_req = Some(1);
        c.ingest_resolve(1, rev, 0, &resolved, rev.next()); // stale revision
        assert_eq!(detail0(&c), None);

        c.ingest_resolve(1, rev, 99, &resolved, rev); // bad index → no panic, no change
        assert_eq!(detail0(&c), None);

        c.ingest_resolve(1, rev, 0, &resolved, rev); // fresh + valid → merged
        assert_eq!(detail0(&c).as_deref(), Some("struct HashMap"));
        assert!(c.completion.as_ref().unwrap().items[0].resolved);
    }

    /// #602: the coordinator claims only the `<C-o>` of `CTRL-X CTRL-O`, only while the engine's `CTRL-X`
    /// submode is armed, and only when the focused buffer has a live server; every other key (`CTRL-X`
    /// itself, `CTRL-X CTRL-L`, `<C-o>` with no server) goes on to the engine. With the fake server (a
    /// process that reads and ignores) the claimed `<C-o>` sends `textDocument/completion`.
    #[cfg(unix)]
    #[test]
    fn omni_claims_only_ctrl_o_after_ctrl_x_with_a_server() {
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), crossterm::event::KeyModifiers::CONTROL);
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        ws.apply(&ruse_core::Command::EnterInsert);
        assert!(matches!(ws.focused().view.mode(), Mode::Insert));
        let mut files = Files::new();
        files.insert(
            ws.focused_buffer(),
            crate::app::dispatch::BufferFile {
                path: PathBuf::from("/nonexistent-ruse-omni/src/main.rs"),
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
            },
        );
        let bytes = ws.focused().doc.bytes().to_vec();
        let rev = ws.focused().doc.revision();
        let mut c = LspCoordinator::new(PathBuf::from("/nonexistent-ruse-omni"), true);
        let mut status = Status::default();
        let mut omni = |c: &mut LspCoordinator, key, armed, emacs| {
            c.on_omni_key(key, armed, &ws, &files, &bytes, rev, emacs, &mut status)
        };

        // No server: nothing is claimed, so the engine sees `CTRL-X` and its selector.
        assert!(
            !omni(&mut c, ctrl('x'), false, false),
            "CTRL-X is the engine's"
        );
        assert!(
            !omni(&mut c, ctrl('o'), true, false),
            "no server → <C-o> to the engine"
        );
        assert!(status.contains("E764"), "{status}");
        let mut status = Status::default();
        let mut omni = |c: &mut LspCoordinator, key, armed, emacs| {
            c.on_omni_key(key, armed, &ws, &files, &bytes, rev, emacs, &mut status)
        };

        // A live (fake) server for the focused `.rs` buffer.
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", "cat >/dev/null"]);
        let client = LspClient::spawn(fake, "file:///").expect("sh starts");
        c.lsp.insert("rust-analyzer".to_string(), client);
        c.lsp_docs.insert(
            ws.focused_buffer(),
            (
                "file:///nonexistent-ruse-omni/src/main.rs".to_string(),
                1,
                rev,
            ),
        );
        assert!(
            !omni(&mut c, ctrl('x'), false, false),
            "CTRL-X still the engine's"
        );
        assert!(
            !omni(&mut c, ctrl('l'), true, false),
            "CTRL-X CTRL-L to the engine"
        );
        assert!(
            !omni(&mut c, ctrl('o'), false, false),
            "<C-o> without CTRL-X is i_CTRL-O"
        );
        assert!(
            !omni(&mut c, ctrl('o'), true, true),
            "the Emacs profile never omni-completes"
        );
        assert!(c.completion_req.is_none());
        assert!(
            omni(&mut c, ctrl('o'), true, false),
            "CTRL-X CTRL-O goes to the server"
        );
        assert!(c.completion_req.is_some(), "textDocument/completion sent");
        assert_eq!(status, "completing…");
    }

    /// Regression (INV-TRUST-1 / D-058): in an UNTRUSTED workspace, focusing a file with a known language
    /// server spawns nothing — previously opening a `.rs` file auto-started rust-analyzer, which runs the
    /// project's build scripts. The user sees why (once), LSP commands report it, and `:trust` lifts the gate.
    #[test]
    fn untrusted_workspace_never_spawns_a_language_server() {
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let mut files = Files::new();
        files.insert(
            ws.focused_buffer(),
            crate::app::dispatch::BufferFile {
                path: PathBuf::from("/nonexistent-ruse-trust/src/main.rs"),
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
            },
        );
        let bytes = ws.focused().doc.bytes().to_vec();
        let rev = ws.focused().doc.revision();
        let mut c = LspCoordinator::new(PathBuf::from("/nonexistent-ruse-trust"), false);

        let mut status = Status::default();
        c.sync_and_poll(&ws, &files, rev, &bytes, &mut status);
        assert!(
            c.lsp.is_empty() && c.lsp_tried.is_empty(),
            "no spawn attempted"
        );
        assert!(c.lsp_docs.is_empty(), "no didOpen");
        assert!(status.contains("untrusted"), "status explains: {status}");

        // The notice is shown once, not re-asserted every frame over other status messages.
        let mut status = Status::default();
        status.echo("other");
        c.sync_and_poll(&ws, &files, rev, &bytes, &mut status);
        assert_eq!(status, "other");
        assert!(c.lsp_tried.is_empty());

        // An LSP command in an untrusted workspace says why it cannot run.
        let mut status = Status::default();
        assert!(c.on_ex(&Ex::Format, &ws, &files, &bytes, &mut status));
        assert!(status.contains("untrusted"), "{status}");

        // `:trust` grants trust for the session (a second `:trust` is a no-op).
        let mut status = Status::default();
        c.grant_trust(&mut status);
        assert!(c.trusted && status.contains("trusted"), "{status}");
        c.grant_trust(&mut status);
        assert_eq!(status, "workspace already trusted");
    }
}
