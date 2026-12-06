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
mod workspace_edit;

use workspace_edit::{
    apply_workspace_edit, report_workspace_edit, server_edit_reply, to_byte_edits, EditOutcome,
    UNSOLICITED_EDIT,
};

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

/// Status shown once a session when a language server starts with credential-shaped variables and the
/// user has not set `lsp.env.drop` / `lsp.env.pass` (D-077). Counts only; `:checkhealth` lists the names.
fn env_notice(server: &str, received: usize) -> String {
    let s = if received == 1 { "" } else { "s" };
    format!(
        "{server} received {received} credential-shaped environment variable{s}; :checkhealth lists them \
         (lsp.env.drop holds them back)"
    )
}

/// Status shown when a buffer's file lies outside every trusted root, so no language server is given it
/// (INV-TRUST-1, #1933).
const OUTSIDE_ROOT_NOTICE: &str =
    "language server not started: file outside the trusted workspace \
     (add its root to RUSE_TRUSTED_WORKSPACES or workspace.trusted_roots)";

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

/// The document state a request was computed against: the buffer it was sent for and that buffer's
/// revision as last synced to the server. An edit-bearing reply applies only while the buffer is still at
/// this revision (#1927).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Origin {
    doc: DocumentId,
    rev: Revision,
}

impl Origin {
    /// Whether the document is still open and unchanged since the request was sent.
    fn is_current(self, ws: &Workspace) -> bool {
        ws.document(self.doc)
            .is_some_and(|d| d.revision() == self.rev)
    }
}

/// A sent request awaiting its response: what it was for and the document state it was computed against.
#[derive(Clone, Copy)]
struct Pending {
    kind: LspKind,
    origin: Origin,
}

/// A stashed server `workspace/applyEdit`.
struct ServerEdit {
    /// The server it came from (its reply goes back there).
    key: String,
    reply_id: Value,
    edit: Vec<lsp::protocol::FileEdit>,
    /// It answers a user action: an `executeCommand` the user triggered was pending on that server when
    /// it arrived (#1937). An unsolicited edit is declined.
    solicited: bool,
}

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
    /// The user's trusted roots besides the working directory (`workspace.trusted_roots`,
    /// `RUSE_TRUSTED_WORKSPACES`): a buffer's file must lie inside the working directory or one of these
    /// before a server is given it (#1933).
    trusted_roots: Vec<PathBuf>,
    /// The per-buffer location check, cached by the path it was made for: `(path, inside a trusted root,
    /// outside-root notice shown)`. Cleared when the trust decision changes.
    file_trust: HashMap<DocumentId, (PathBuf, bool, bool)>,
    /// What a server does not inherit and keeps anyway (`lsp.env.*`, D-077), read at startup.
    env_policy: crate::child_env::EnvPolicy,
    /// The user or machine config sets `lsp.env.drop` or `lsp.env.pass` (even to `[]`): the user has
    /// decided, so the credential notice is not shown and `:checkhealth` reports `OK`.
    env_acknowledged: bool,
    /// The once-per-session "server received credential-shaped variables" notice was shown.
    env_notice_shown: bool,
    /// Per server (its table key), the names its environment was reported by at spawn.
    env_reports: std::collections::BTreeMap<String, crate::child_env::EnvReport>,
    /// One client per server (keyed by server command); the buffers opened into them; the servers already
    /// tried to spawn (so a missing binary is not retried each frame); the normalized diagnostics.
    lsp: HashMap<String, LspClient>,
    lsp_docs: HashMap<DocumentId, (String, i64, Revision)>, // id → (uri, version, rev)
    lsp_tried: HashSet<String>,
    diagnostics: HashMap<DocumentId, Vec<Diag>>,
    /// Pending requests keyed by (server command, request id).
    pending: HashMap<(String, i64), Pending>,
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
    /// A formatting reply's edits (UTF-16 positions), mapped to bytes when applied after render.
    pending_format: Option<(Origin, Vec<lsp::protocol::LspTextEdit>)>,
    pending_rename: Option<(Origin, Vec<lsp::protocol::FileEdit>)>,
    pending_refs: Option<Vec<(String, u32, u32)>>,
    pending_actions: Option<Vec<lsp::protocol::CodeAction>>,
    /// The document state the code actions handed to the picker were computed against.
    actions_origin: Option<Origin>,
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
            trusted_roots: Vec::new(),
            file_trust: HashMap::new(),
            env_policy: crate::child_env::EnvPolicy::default(),
            env_acknowledged: false,
            env_notice_shown: false,
            env_reports: std::collections::BTreeMap::new(),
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
            pending_format: None,
            pending_rename: None,
            pending_refs: None,
            pending_actions: None,
            actions_origin: None,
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
            self.file_trust.clear();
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
        self.file_trust.clear();
    }

    /// Install the language-server environment policy (`lsp.env.*`, read at startup; both keys are locked,
    /// so a reload never changes them) and whether the user or machine config set either key.
    pub(crate) fn set_env_policy(
        &mut self,
        policy: crate::child_env::EnvPolicy,
        acknowledged: bool,
    ) {
        self.env_policy = policy;
        self.env_acknowledged = acknowledged;
    }

    /// `:checkhealth`'s language-server environment rows: per started server, its report, and whether
    /// the user has decided (D-077).
    pub(crate) fn env_health(&self) -> (Vec<(String, crate::child_env::EnvReport)>, bool) {
        let rows = self
            .env_reports
            .iter()
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        (rows, self.env_acknowledged)
    }

    /// Install the user's trusted roots besides the working directory (`workspace.trusted_roots` and
    /// `RUSE_TRUSTED_WORKSPACES`, read at startup).
    pub(crate) fn set_trusted_roots(&mut self, roots: Vec<PathBuf>) {
        self.trusted_roots = roots;
        self.file_trust.clear();
    }

    /// Whether buffer `id`'s file at `path` lies inside a trusted root: the working directory (trusted, as
    /// every server is started with it as the root) or one of the user's `trusted_roots`. Cached per buffer
    /// and path so the check does not touch the filesystem every frame.
    fn file_trusted(&mut self, id: DocumentId, path: &std::path::Path) -> bool {
        if let Some((p, ok, _)) = self.file_trust.get(&id) {
            if p == path {
                return *ok;
            }
        }
        let roots = std::iter::once(self.cwd.clone()).chain(self.trusted_roots.iter().cloned());
        let ok = crate::trust::file_in_roots(path, roots);
        self.file_trust.insert(id, (path.to_path_buf(), ok, false));
        ok
    }

    /// Show the outside-root notice for buffer `id` once (its cache entry records that it was shown).
    fn notice_outside_root(&mut self, id: DocumentId, status: &mut Status) {
        if let Some((_, _, shown)) = self.file_trust.get_mut(&id) {
            if !*shown {
                *shown = true;
                status.warn(OUTSIDE_ROOT_NOTICE);
            }
        }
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

    /// Send a request about buffer `doc` to `key`'s client and record its pending kind with the revision of
    /// `doc` the server last saw (the state the reply is computed against); returns the request id (or
    /// `None` if the client is gone).
    fn send(
        &mut self,
        key: &str,
        method: &str,
        params: Value,
        kind: LspKind,
        doc: DocumentId,
    ) -> Option<i64> {
        let rev = self
            .lsp_docs
            .get(&doc)
            .map_or(Revision::ZERO, |(_, _, rev)| *rev);
        let client = self.lsp.get_mut(key)?;
        let rid = client.request(method, params);
        let origin = Origin { doc, rev };
        self.pending
            .insert((key.to_string(), rid), Pending { kind, origin });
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
                ws.focused_buffer(),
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
        // Format edits: one Lsp-origin undo group — only into the buffer they were computed for, and only
        // while it is unchanged since the request (a reply for a buffer since edited or left is dropped).
        if let Some((origin, ledits)) = self.pending_format.take() {
            if origin.doc != ws.focused_buffer() || !origin.is_current(ws) {
                status.warn(STALE_FORMAT);
            } else if !ledits.is_empty() {
                let bytes = ws.focused().doc.bytes().to_vec();
                apply_lsp_edits(ws, rec, to_byte_edits(&bytes, ledits));
                status.info("formatted");
            }
        }
        // Rename across every affected file (the multi-file WorkspaceEdit apply, shared with code actions),
        // dropped whole when the buffer it was requested from changed since.
        if let Some((origin, edit)) = self.pending_rename.take() {
            if !origin.is_current(ws) {
                status.warn(STALE_RENAME);
            } else if !edit.is_empty() {
                let done =
                    apply_workspace_edit(edit, &self.edit_scope(), ws, files, highlighters, rec);
                report_workspace_edit("renamed", &done, status);
            }
        }
        // Server-initiated `workspace/applyEdit`: applied only when it answers a user action (an
        // executeCommand the user triggered was pending, #1937); an unsolicited one is declined. The TEXT
        // edits apply as one Lsp-origin transaction per file (resource ops are already dropped by
        // parse_workspace_edit), then the reply `{applied}` goes to the (blocked) server request. An entry
        // naming a file that is not local, for a document that changed since, or for a file outside the
        // trusted roots, is skipped, and the reply says it was not fully applied.
        for se in std::mem::take(&mut self.pending_server_edits) {
            let done = if !se.solicited {
                status.warn(UNSOLICITED_EDIT);
                None
            } else if se.edit.is_empty() {
                Some(EditOutcome::default())
            } else {
                let done =
                    apply_workspace_edit(se.edit, &self.edit_scope(), ws, files, highlighters, rec);
                if done.failure_reason().is_some() {
                    report_workspace_edit("applied server edit", &done, status);
                } else {
                    status.info("applied server edit");
                }
                Some(done)
            };
            if let Some(client) = self.lsp.get_mut(&se.key) {
                client.respond(se.reply_id, server_edit_reply(done.as_ref()));
            }
        }
    }

    /// Whether [`LspCoordinator::apply_pending`] has an edit batch to apply (format edits, a rename, a
    /// server's `workspace/applyEdit`): the session syncs the journal before it (RFC-0023 §4).
    pub(crate) fn has_edit_batch(&self) -> bool {
        self.pending_format
            .as_ref()
            .is_some_and(|(_, e)| !e.is_empty())
            || self
                .pending_rename
                .as_ref()
                .is_some_and(|(_, e)| !e.is_empty())
            || self
                .pending_server_edits
                .iter()
                .any(|se| se.solicited && !se.edit.is_empty())
    }

    /// Queue format edits for the focused buffer at its current revision, as a server's formatting
    /// response does, for a test without a server.
    #[cfg(test)]
    pub(crate) fn queue_format_edits(
        &mut self,
        ws: &Workspace,
        edits: Vec<lsp::protocol::LspTextEdit>,
    ) {
        let origin = Origin {
            doc: ws.focused_buffer(),
            rev: ws.focused().doc.revision(),
        };
        self.pending_format = Some((origin, edits));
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
        // The actions were computed against the buffer at request time; one picked after that buffer
        // changed (or closed) would edit at stale positions, so it is dropped whole.
        if self
            .actions_origin
            .take()
            .is_some_and(|origin| !origin.is_current(ws))
        {
            status.warn(STALE_CODE_ACTION);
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
            report_workspace_edit("applied", &done, status);
        }
        if let Some((command, arguments)) = &action.command {
            if let Some((key_s, _uri)) = self.focused_server(ws, files) {
                self.send(
                    key_s,
                    "workspace/executeCommand",
                    serde_json::json!({ "command": command, "arguments": arguments }),
                    LspKind::ExecuteCommand,
                    ws.focused_buffer(),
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
                ws.focused_buffer(),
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
            let outside = files
                .get(&ws.focused_buffer())
                .and_then(|bf| self.file_trust.get(&ws.focused_buffer()).map(|t| (bf, t)))
                .is_some_and(|(bf, (p, ok, _))| *p == bf.path && !ok);
            status.warn(
                if !self.trusted {
                    UNTRUSTED_NOTICE
                } else if outside {
                    OUTSIDE_ROOT_NOTICE
                } else {
                    "no language server for this buffer"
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

/// Status shown when a reply is dropped because its buffer changed since the request (#1927).
const STALE_FORMAT: &str = "formatting discarded: the buffer changed since the request";
const STALE_RENAME: &str = "rename discarded: the buffer changed since the request";
const STALE_CODE_ACTION: &str = "code action discarded: the buffer changed since the request";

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
        let at = |uri: &str| lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: None,
        };
        c.pending_rename = Some((
            origin_of(&ws, ws.focused_buffer()),
            vec![
                (at("file://host/a.rs"), edit("bad")),
                (at("file://localhostfoo/a.rs"), edit("bad")),
                (at("http://a/b"), edit("bad")),
                (at("a.rs"), edit("bad")),
                (at(&lsp::path_to_uri(&local)), edit("new")),
            ],
        ));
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

    /// #1927 + #1936 + #1937: files skipped for each cause are counted apart and each cause is named, in the
    /// status note and in a server applyEdit's `failureReason`.
    #[test]
    fn edit_outcome_names_each_skip_cause() {
        let all = EditOutcome {
            files: 1,
            edits: 2,
            not_local: 3,
            stale: 4,
            outside: 5,
        };
        assert_eq!(
            all.skipped_note(),
            "; skipped 3 file(s) not on the local file system; \
             skipped 4 file(s) changed since the edit was computed; \
             skipped 5 file(s) outside the trusted workspace"
        );
        assert_eq!(
            all.failure_reason().as_deref(),
            Some(
                "3 edited file(s) not local; 4 document(s) changed since the edit was computed; \
                 5 outside the trusted workspace"
            )
        );
        let clean = EditOutcome {
            files: 1,
            edits: 2,
            ..EditOutcome::default()
        };
        assert_eq!(clean.skipped_note(), "");
        assert_eq!(clean.failure_reason(), None);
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

    /// #1933: with the working directory trusted, a focused file under it is given to its server; a file
    /// outside it and outside every trusted root is not (no didOpen, a one-time notice, and LSP commands
    /// say why), until its root is among the user's trusted roots. A live fake server stands in for the
    /// real one so nothing is spawned.
    #[cfg(unix)]
    #[test]
    fn a_file_outside_every_trusted_root_is_not_given_to_a_server() {
        let base = crate::TestDir::new("lsp-file-trust");
        let (cwd, other) = (base.join("cwd"), base.join("other"));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let inside = ws.focused_buffer();
        let outside = ws.add_buffer(&b"fn x() {}\n"[..], None);
        let mut files = Files::new();
        file_at(
            &mut files,
            inside,
            &cwd.join("main.rs").display().to_string(),
        );
        file_at(
            &mut files,
            outside,
            &other.join("x.rs").display().to_string(),
        );
        let mut c = LspCoordinator::new(cwd.clone(), true);
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", "cat >/dev/null"]);
        let client = LspClient::spawn(fake, "file:///").expect("sh starts");
        c.lsp.insert("rust-analyzer".to_string(), client);
        let sync = |c: &mut LspCoordinator, ws: &Workspace| {
            let mut status = Status::default();
            let bytes = ws.focused().doc.bytes().to_vec();
            c.sync_and_poll(ws, &files, ws.focused().doc.revision(), &bytes, &mut status);
            status
        };

        // Under the trusted working directory: opened to the server.
        sync(&mut c, &ws);
        assert!(c.lsp_docs.contains_key(&inside), "didOpen under the cwd");

        // Outside it and outside every trusted root: not opened, and the user is told once.
        ws.focus_buffer(outside);
        let status = sync(&mut c, &ws);
        assert!(!c.lsp_docs.contains_key(&outside), "no didOpen outside");
        assert!(status.contains("outside the trusted workspace"), "{status}");
        assert_eq!(sync(&mut c, &ws), "", "the notice is shown once");
        let mut status = Status::default();
        let bytes = ws.focused().doc.bytes().to_vec();
        assert!(c.on_ex(&Ex::Format, &ws, &files, &bytes, &mut status));
        assert!(status.contains("outside the trusted workspace"), "{status}");

        // Its root among the user's trusted roots: opened.
        c.set_trusted_roots(vec![other.clone()]);
        sync(&mut c, &ws);
        assert!(
            c.lsp_docs.contains_key(&outside),
            "didOpen once its root is trusted"
        );
    }

    /// A file buffer at `path` registered in `files` (the file need not exist).
    fn file_at(files: &mut Files, id: DocumentId, path: &str) {
        files.insert(
            id,
            crate::app::dispatch::BufferFile {
                path: PathBuf::from(path),
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
            },
        );
    }

    /// Run `apply_pending` the way the session does after render, returning the status it left.
    fn apply(c: &mut LspCoordinator, ws: &mut Workspace, files: &mut Files) -> Status {
        let mut highlighters = Highlighters::new();
        let mut status = Status::default();
        let mut recorded = Vec::new();
        let snapshot = ws.focused().doc.bytes().to_vec();
        c.apply_pending(
            ws,
            files,
            &mut highlighters,
            &snapshot,
            &mut status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        status
    }

    fn origin_of(ws: &Workspace, doc: DocumentId) -> Origin {
        Origin {
            doc,
            rev: ws.document(doc).unwrap().revision(),
        }
    }

    /// #1927: a formatting reply computed for buffer A that arrives while buffer B is focused changes
    /// neither buffer; the same reply with A focused and unchanged applies.
    #[test]
    fn format_reply_for_another_buffer_changes_neither() {
        let mut ws = Workspace::new(&b"fn a() {}\n"[..]);
        let mut files = Files::new();
        let a = ws.focused_buffer();
        let b = ws.add_buffer(&b"fn b() {}\n"[..], None);
        let mut c = LspCoordinator::new(PathBuf::from("/"), true);
        let edit = vec![((0, 0), (0, 0), "// f\n".to_string())];

        c.pending_format = Some((origin_of(&ws, a), edit.clone()));
        ws.focus_buffer(b);
        assert!(c.has_edit_batch());
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"fn a() {}\n");
        assert_eq!(ws.document(b).unwrap().bytes(), b"fn b() {}\n");

        // Control: the reply applies to the buffer it was computed for while that buffer is unchanged.
        ws.focus_buffer(a);
        c.pending_format = Some((origin_of(&ws, a), edit));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status, "formatted");
        assert_eq!(ws.document(a).unwrap().bytes(), b"// f\nfn a() {}\n");
    }

    /// #1927: a formatting reply that arrives after the user edited the same buffer is dropped, so the
    /// typed text survives instead of being overwritten at the old offsets.
    #[test]
    fn format_reply_after_an_edit_is_dropped() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let mut files = Files::new();
        let a = ws.focused_buffer();
        let mut c = LspCoordinator::new(PathBuf::from("/"), true);
        // The server's reply replaces `main` (bytes 3..7) — computed before the user typed.
        c.pending_format = Some((
            origin_of(&ws, a),
            vec![((0, 3), (0, 7), "start".to_string())],
        ));
        let typed = vec![(BytePos(0), BytePos(0), "pub ".to_string())];
        assert!(ws.apply_edits(&typed, TransactionOrigin::UserInput));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("discarded"), "{status}");
        assert_eq!(ws.focused().doc.bytes(), b"pub fn main() {}\n");
    }

    /// #1927: a rename reply whose `documentChanges` entry names a version other than the one last sent for
    /// that document skips that entry (and says so), while an entry at the current version applies; a rename
    /// reply computed before an edit to its buffer, and a code action picked after one, are dropped whole.
    #[test]
    fn stale_document_changes_entries_and_replies_are_skipped() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let mut files = Files::new();
        let a = ws.focused_buffer();
        let b = ws.add_buffer(&b"use x;\n"[..], None);
        let root = crate::TestDir::new("lsp-1927");
        let (path_a, path_b) = (root.join("a.rs"), root.join("b.rs"));
        file_at(&mut files, a, &path_a.display().to_string());
        file_at(&mut files, b, &path_b.display().to_string());
        let uri_a = lsp::path_to_uri(&path_a);
        let uri_b = lsp::path_to_uri(&path_b);
        let mut c = LspCoordinator::new(root.to_path_buf(), true);
        // The versions last sent: A at 3, B at 2, each at the buffer's current revision.
        c.lsp_docs
            .insert(a, (uri_a.clone(), 3, ws.document(a).unwrap().revision()));
        c.lsp_docs
            .insert(b, (uri_b.clone(), 2, ws.document(b).unwrap().revision()));
        let target = |uri: &str, version| lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: Some(version),
        };
        let rename_x = |line_char: u32| vec![((0, line_char), (0, line_char + 1), "y".to_string())];
        let edit = vec![
            (target(&uri_a, 3), rename_x(4)),
            (target(&uri_b, 1), rename_x(4)), // B is at version 2 now: stale
        ];

        c.pending_rename = Some((origin_of(&ws, a), edit.clone()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("skipped 1 file(s)"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n");
        assert_eq!(
            ws.document(b).unwrap().bytes(),
            b"use x;\n",
            "stale entry skipped"
        );
        assert_eq!(ws.focused_buffer(), a, "the original buffer stays focused");

        // A rename reply requested before the buffer changed is dropped whole.
        let before = origin_of(&ws, a);
        let typed = vec![(BytePos(0), BytePos(0), "// \n".to_string())];
        assert!(ws.apply_edits(&typed, TransactionOrigin::UserInput));
        c.pending_rename = Some((before, edit));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("rename discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"// \nlet y = 1;\n");

        // A code action computed before that edit is dropped when picked.
        c.actions_origin = Some(before);
        let action = lsp::protocol::CodeAction {
            title: "Rename".into(),
            edit: vec![(target(&uri_a, 3), rename_x(4))],
            command: None,
        };
        let mut highlighters = Highlighters::new();
        let mut status = Status::default();
        let mut recorded = Vec::new();
        c.apply_code_action(
            &action,
            &mut ws,
            &mut files,
            &mut highlighters,
            &mut status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        assert!(status.contains("code action discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"// \nlet y = 1;\n");
    }
    /// A `documentChanges` edit renaming `x` (column 4) to `y` in the file at `uri`, at no version.
    fn rename_x_in(uri: &str) -> lsp::protocol::FileEdit {
        let target = lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: None,
        };
        (target, vec![((0, 4), (0, 5), "y".to_string())])
    }

    /// #1937: a server `workspace/applyEdit` applies only when it answers a command the user ran (one was
    /// pending when it arrived); an unsolicited one is declined with a notice and changes nothing. An entry
    /// for a file outside the working directory and every trusted root is skipped (never opened), and the
    /// reply then says `applied: false` with a reason.
    #[test]
    fn server_edits_apply_only_for_a_user_command_and_inside_the_roots() {
        let base = crate::TestDir::new("lsp-1937-server-edit");
        let (cwd, other) = (base.join("cwd"), base.join("other"));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        let path_a = cwd.join("a.rs");
        file_at(&mut files, a, &path_a.display().to_string());
        let uri_a = lsp::path_to_uri(&path_a);
        let uri_out = lsp::path_to_uri(&other.join("o.rs"));
        let mut c = LspCoordinator::new(cwd.clone(), true);
        let server_edit = |edit, solicited| ServerEdit {
            key: "fake".into(),
            reply_id: json!(1),
            edit,
            solicited,
        };

        // Unsolicited: declined, nothing changes.
        c.pending_server_edits
            .push(server_edit(vec![rename_x_in(&uri_a)], false));
        assert!(!c.has_edit_batch(), "a declined edit is no edit batch");
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("declined a server edit"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");

        // Solicited: the in-root entry applies, the out-of-root one is skipped and never opened.
        c.pending_server_edits.push(server_edit(
            vec![rename_x_in(&uri_a), rename_x_in(&uri_out)],
            true,
        ));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("applied server edit"), "{status}");
        assert!(
            status.contains("skipped 1 file(s) outside the trusted workspace"),
            "{status}"
        );
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n");
        assert_eq!(files.len(), 1, "the outside file was not opened");
        assert_eq!(ws.focused_buffer(), a);

        // The replies.
        assert_eq!(
            server_edit_reply(None),
            json!({"applied": false, "failureReason": "no user-triggered command is pending"})
        );
        let all = EditOutcome {
            files: 1,
            edits: 1,
            ..EditOutcome::default()
        };
        assert_eq!(server_edit_reply(Some(&all)), json!({"applied": true}));
        let partial = EditOutcome { outside: 1, ..all };
        let reply = server_edit_reply(Some(&partial));
        assert_eq!(reply["applied"], json!(false));
        assert!(reply["failureReason"]
            .as_str()
            .unwrap()
            .contains("1 outside"));
    }

    /// #1937: the root check covers every `WorkspaceEdit`: a rename entry for a file outside the working
    /// directory and every trusted root is skipped and counted, until that root is trusted.
    #[test]
    fn rename_skips_files_outside_the_trusted_roots() {
        let base = crate::TestDir::new("lsp-1937-rename");
        let (cwd, other) = (base.join("cwd"), base.join("other"));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("o.rs"), "use x;\n").unwrap();
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        let path_a = cwd.join("a.rs");
        file_at(&mut files, a, &path_a.display().to_string());
        let edit = vec![
            rename_x_in(&lsp::path_to_uri(&path_a)),
            rename_x_in(&lsp::path_to_uri(&other.join("o.rs"))),
        ];
        let mut c = LspCoordinator::new(cwd.clone(), true);

        c.pending_rename = Some((origin_of(&ws, a), edit.clone()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(
            status.contains("across 1 file(s); skipped 1 file(s) outside the trusted workspace"),
            "{status}"
        );
        assert_eq!(files.len(), 1, "the outside file was not opened");

        // Once its root is trusted, the same entry applies.
        c.set_trusted_roots(vec![other.clone()]);
        c.pending_rename = Some((origin_of(&ws, a), vec![edit[1].clone()]));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("across 1 file(s)"), "{status}");
        assert!(!status.contains("skipped"), "{status}");
        assert_eq!(files.len(), 2);
    }

    /// #1937: a server may reply to the user's `executeCommand` in the same poll as the
    /// `workspace/applyEdit` it caused (here the reply comes first). Whether a command was pending is taken
    /// before the replies are dispatched, so that edit still counts as answering the user. Once the reply
    /// (a result or an error) is dispatched the command is retired: an applyEdit in a later poll is
    /// unsolicited, and so is one with no command pending at all.
    #[test]
    fn an_edit_answers_the_user_only_while_its_command_is_pending() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let focus = (ws.focused_buffer(), None);
        let apply_edit = (json!("s1"), json!({"edit": {"changes": {}}}));
        let solicited = |c: &mut LspCoordinator, polled: crate::lsp::client::Polled| {
            let mut status = Status::default();
            let mut drained = sync_poll::Drained::default();
            c.ingest("fake", polled, focus, b"", &mut status, &mut drained);
            let se = c
                .pending_server_edits
                .pop()
                .expect("the applyEdit is stashed");
            (se.solicited, status)
        };
        let command_pending = |c: &mut LspCoordinator| {
            let origin = origin_of(&ws, ws.focused_buffer());
            let kind = LspKind::ExecuteCommand;
            c.pending
                .insert(("fake".to_string(), 99), Pending { kind, origin });
        };
        let mut c = LspCoordinator::new(PathBuf::from("/"), true);

        // The command's reply and the edit in one poll: the edit answers the user; the command retires.
        command_pending(&mut c);
        let polled = crate::lsp::client::Polled {
            responses: vec![(99, Value::Null)],
            apply_edits: vec![apply_edit.clone()],
            ..Default::default()
        };
        assert!(solicited(&mut c, polled).0, "same poll as the reply");
        assert!(c.pending.is_empty(), "the reply retired the command");

        // A later poll: the command is no longer pending.
        let polled = crate::lsp::client::Polled {
            apply_edits: vec![apply_edit.clone()],
            ..Default::default()
        };
        assert!(!solicited(&mut c, polled).0, "after the reply: unsolicited");

        // An error reply retires the command too (and is reported); a later edit is unsolicited.
        command_pending(&mut c);
        let polled = crate::lsp::client::Polled {
            errors: vec![(99, json!({"code": -32603, "message": "no such command"}))],
            apply_edits: vec![apply_edit.clone()],
            ..Default::default()
        };
        let (same_poll, status) = solicited(&mut c, polled);
        assert!(same_poll, "same poll as the error reply");
        assert!(
            status.contains("command failed: no such command"),
            "{status}"
        );
        assert!(c.pending.is_empty(), "the error reply retired the command");
        let polled = crate::lsp::client::Polled {
            apply_edits: vec![apply_edit],
            ..Default::default()
        };
        let (later, _) = solicited(&mut c, polled);
        assert!(!later, "after an error reply: unsolicited");

        // Declined when applied.
        c.pending_server_edits.push(ServerEdit {
            key: "fake".into(),
            reply_id: json!("s2"),
            edit: Vec::new(),
            solicited: later,
        });
        let mut ws = ws;
        let status = apply(&mut c, &mut ws, &mut Files::new());
        assert!(status.contains("declined a server edit"), "{status}");
    }

    fn env_report(received: &[&str]) -> crate::child_env::EnvReport {
        crate::child_env::EnvReport {
            received: received.iter().map(|s| (*s).to_string()).collect(),
            held_back: Vec::new(),
        }
    }

    /// D-077: the credential notice is shown once a session, for the first server that receives such
    /// names, and never once the user has set `lsp.env.drop` / `lsp.env.pass`.
    #[test]
    fn the_credential_notice_is_shown_once_and_not_after_the_user_decides() {
        let mut c = LspCoordinator::new(PathBuf::from("/nonexistent-ruse-env"), true);
        let mut status = Status::default();
        c.note_env("c", env_report(&[]), &mut status);
        assert_eq!(
            status.text(),
            "",
            "no notice for a server without such names"
        );
        c.note_env(
            "rust",
            env_report(&["GITHUB_TOKEN", "NPM_TOKEN"]),
            &mut status,
        );
        assert!(status
            .text()
            .contains("rust received 2 credential-shaped environment variables"));
        assert!(
            !status.text().contains("GITHUB_TOKEN"),
            "the notice carries counts, not names"
        );
        let mut status = Status::default();
        c.note_env("python", env_report(&["GH_TOKEN"]), &mut status);
        assert_eq!(status.text(), "", "once a session");
        let (rows, ack) = c.env_health();
        assert_eq!(rows.len(), 3);
        assert!(!ack);

        let mut c = LspCoordinator::new(PathBuf::from("/nonexistent-ruse-env"), true);
        c.set_env_policy(crate::child_env::EnvPolicy::default(), true);
        let mut status = Status::default();
        c.note_env("rust", env_report(&["GITHUB_TOKEN"]), &mut status);
        assert_eq!(status.text(), "", "acknowledged");
        assert!(c.env_health().1);
    }
}
