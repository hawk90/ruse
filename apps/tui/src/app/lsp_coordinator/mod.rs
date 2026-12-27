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
#[cfg(test)]
use std::time::{Duration, Instant};

use ruse_core::{BytePos, DocumentId, ExCmd, ExOutcome, Stamped, ViewId, Workspace};
#[cfg(test)]
use ruse_core::{Freshness, FreshnessCounts, Revision, TransactionOrigin};

use crate::app::dispatch::Files;
#[cfg(test)]
use crate::app::messages::Status;
use crate::lsp::{self, LspClient};

mod completion;
mod deferred;
mod diag_store;
mod diagnostics;
mod doc_sync;
mod ex_requests;
mod navigation;
mod requests;
mod resource_ops;
mod solicit;
mod stopping;
mod supervisor;
mod sync_poll;
#[cfg(test)]
mod tests;
mod trust;
mod workspace_edit;
#[cfg(test)]
use workspace_edit::apply_lsp_edits_for_test;
pub(crate) use workspace_edit::{apply_server_edits, Warns};

use crate::config::trust::Trusted;
pub use completion::open_menu_for_bench;
pub(crate) use completion::AcceptedSnippet;
use completion::CompletionMenu;
pub(crate) use navigation::not_local_file;
use requests::{Consumer, LspKind, Pending};
use solicit::{ServerEdit, Solicit};
pub(crate) use sync_poll::LspPass;
use trust::{Place, UNTRUSTED_NOTICE};
#[cfg(test)]
use trust::{LIBRARY_NOTICE, OUTSIDE_ROOT_NOTICE};

/// Where the coordinator's writes to the focused buffer go: the session records each resolved command in
/// the trace and runs it (`dispatch::run_ex`, RFC-0020 R6).
pub(crate) type Record<'a> = &'a mut dyn FnMut(&mut Workspace, ExCmd) -> ExOutcome;

/// The completion popup as the renderer paints it: every item of the reply, the indexes of those it shows
/// (#2362), the selected one among them, and the first item it showed (#2059).
pub(crate) type CompletionView<'a> = (
    &'a [lsp::protocol::CompletionItem],
    &'a [usize],
    usize,
    &'a std::cell::Cell<usize>,
);

/// Status shown once a session when a language server starts with credential-shaped variables and the
/// user has not set `lsp.env.drop` / `lsp.env.pass` (D-077). Counts only; `:checkhealth` lists the names.
fn env_notice(server: &str, received: usize) -> String {
    let s = if received == 1 { "" } else { "s" };
    format!(
        "{server} received {received} credential-shaped environment variable{s}; :checkhealth lists them \
         (lsp.env.drop holds them back)"
    )
}

/// A goto-definition reply's target, `(uri, line, UTF-16 column)`, stamped (reached only through the
/// rule, INV-ASYNC-ORDER), and the View and cursor byte it was requested from, which the apply reads first.
struct GotoJump {
    view: ViewId,
    cursor: BytePos,
    target: Stamped<(String, u32, u32)>,
}

/// `payload` stamped for request `seq` so that it stands at `fresh` in the workspace returned with it (a
/// buffer at the stamped revision, one edited past it, or one wiped): for a test that judges a reply at a
/// given freshness through the real rule ([`Stamped::admit`]).
#[cfg(test)]
fn stamp_at<T>(seq: u64, fresh: Freshness, payload: T) -> (Workspace, Stamped<T>) {
    let mut ws = Workspace::new(&b"x"[..]);
    let doc = ws.focused_buffer();
    let reply = Stamped::new(doc, ws.focused().doc.revision(), seq, payload);
    match fresh {
        Freshness::Current => {}
        Freshness::Behind => {
            let edit = [(BytePos(0), BytePos(0), "y".to_string())];
            assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        }
        Freshness::Gone => {
            let other = ws.add_buffer(&b""[..], None);
            assert!(ws.focus_buffer(other) && ws.remove_buffer(doc));
        }
    }
    (ws, reply)
}

/// Owns the app-side LSP state and drives one [`LspClient`] per language server.
pub(crate) struct LspCoordinator {
    /// Every server's `rootUri`: the canonical working directory (RFC-0045 R1, #2313), the form document
    /// URIs use.
    root_uri: String,
    /// The working directory, fixed at startup (`:cd` does not move it): the servers' root and process
    /// directory.
    cwd: PathBuf,
    /// Its canonical form, every server's first workspace folder (RFC-0045 R1).
    cwd_canon: PathBuf,
    /// `RUSE_LSP_ROOT=cwd`, read at startup (RFC-0045 R4): no folder capability, no `workspaceFolders`,
    /// no folder adds.
    root_switch: bool,
    /// Per buffer, the project root the walk found for its file (RFC-0045 R2), cached by the path it was
    /// made for beside `file_trust` and cleared with it.
    doc_roots: HashMap<DocumentId, (PathBuf, Option<lsp::roots::Detected>)>,
    /// The walks run (a test counts that the cache and the gate hold).
    #[cfg(test)]
    walks: u64,
    /// A `sh -c` script a test starts instead of every server's binary, `{key}` replaced by the server's.
    #[cfg(test)]
    fake_server: Option<String>,
    /// A program a test starts instead of every server's binary (one it can remove, RFC-0046 test 10).
    #[cfg(test)]
    fake_program: Option<PathBuf>,
    /// The workspace-trust decision (INV-TRUST-1, D-058). Language servers execute workspace code (e.g.
    /// rust-analyzer runs `build.rs` + proc-macros), so NO server is spawned while this is `None`: a spawn
    /// needs the token (`Spec::spawn_workspace`, #2477). Granted only by the user: `RUSE_TRUSTED_WORKSPACES`
    /// or `workspace.trusted_roots` at startup, or `:trust` (`grant_trust`); `:untrust` drops it.
    trusted: Option<Trusted>,
    /// The one-time "language servers held back: untrusted" notice was shown (not re-set every frame).
    trust_notice_shown: bool,
    /// The user's trusted roots besides the working directory (`workspace.trusted_roots`,
    /// `RUSE_TRUSTED_WORKSPACES`): a buffer's file must lie inside the working directory or one of these
    /// before a server is given it (#1933).
    trusted_roots: Vec<PathBuf>,
    /// The library locations per kind as the environment named them at startup (RFC-0045 R3), before
    /// the working directory and the trusted roots are taken out.
    env_libraries: lsp::libraries::Libraries,
    /// The routing set: [`LspCoordinator::env_libraries`] without the locations holding the working
    /// directory or a trusted root, each dropped whole (so `GOROOT=/` routes nothing). Off under the
    /// kill-switch.
    libraries: lsp::libraries::Libraries,
    /// The protected set: every location of [`LspCoordinator::env_libraries`] minus the working directory's
    /// and the trusted roots' subtrees inside one. A file there outside the routing set is never given to
    /// a server, and no server edit touches a file there; on under the kill-switch too.
    protected: lsp::libraries::Protected,
    /// The per-buffer location check, cached by the path it was made for: `(path, where it lies,
    /// outside-root notice shown)`. Cleared when the trust decision changes.
    file_trust: HashMap<DocumentId, (PathBuf, Place, bool)>,
    /// What a server does not inherit and keeps anyway (`lsp.env.*`, D-077), read at startup.
    env_policy: crate::platform::child::env::EnvPolicy,
    /// The user or machine config sets `lsp.env.drop` or `lsp.env.pass` (even to `[]`): the user has
    /// decided, so the credential notice is not shown and `:checkhealth` reports `OK`.
    env_acknowledged: bool,
    /// The once-per-session "server received credential-shaped variables" notice was shown.
    env_notice_shown: bool,
    /// Per server (its table key), the names its environment was reported by at spawn.
    env_reports: std::collections::BTreeMap<String, crate::platform::child::env::EnvReport>,
    /// One client per server (keyed by server command); the buffers opened into them; the normalized
    /// diagnostics.
    lsp: HashMap<String, LspClient>,
    /// The servers being stopped inside the session (RFC-0050): each record's kinds are held, not started,
    /// until it is done, and their lanes stay open until then.
    stopping: Vec<stopping::StopRecord>,
    /// A record ended outside a pass start: the next pass is asked for at once (`wake_ms`), and clears it.
    released: bool,
    /// The documents opened to a server, with the text each server holds (RFC-0044).
    lsp_docs: HashMap<DocumentId, doc_sync::LspDoc>,
    /// `RUSE_LSP_SYNC=full`, read at startup: every `didChange` carries the whole text (RFC-0044).
    sync_full: bool,
    /// The ranged bytes one unfocused sync may build ([`doc_sync::MOVED_RANGED_BUDGET`]; a test lowers it).
    moved_budget: u64,
    /// The `didOpen` items and `didChange`s made (a test counts that nothing is built for a client that
    /// cannot answer).
    #[cfg(test)]
    text_builds: u64,
    /// The `didClose`s handed to a client (a test counts them where the wire cannot be read: `:untrust`
    /// ends the server right after).
    #[cfg(test)]
    closes: u64,
    /// Per server kind, its supervised state (RFC-0046 R7): also the spawn gate, so a kind that failed or
    /// stopped is not started again by each frame's sync.
    supervised: supervisor::States,
    /// The kinds whose spawn failure was shown (N9, `lsp.spawn_failed`): once a session per key
    /// (RFC-0046 R2).
    spawn_failure_shown: HashSet<String>,
    /// The diagnostics by buffer, anchored so they follow edits (#778).
    diagnostics: diag_store::DiagStore,
    /// The publishes that replaced a buffer's diagnostics (inventory row C6: nothing looks them up, each
    /// publish rebuilds the set).
    diagnostics_counts: crate::observe::cache::Counters,
    /// The `publishDiagnostics` conversions on the worker pool (#2246).
    diag_jobs: diagnostics::DiagJobs,
    /// Pending requests keyed by (server command, request id).
    pending: HashMap<(String, i64), Pending>,
    /// The windows of the commands the user ran, keyed as `pending` (#2249).
    solicits: HashMap<(String, i64), Solicit>,
    /// The transient hover panel (shown in the overlay slot; cleared on the next key).
    hover_panel: Option<Vec<String>>,
    /// The completion pum, nvim's Insert-mode completion: live while it is `Some`, whether it shows items or
    /// none (hidden, #2522), until a key ends it ([`LspCoordinator::on_completion_key`]). An incomplete
    /// list's re-querying outlives it (`auto.incomplete`).
    completion: Option<CompletionMenu>,
    /// The snippet an accept just inserted, for the session to start its tabstop session with (#1017;
    /// the coordinator issues no mode commands, so it only reports where the snippet is).
    accepted_snippet: Option<AcceptedSnippet>,
    /// The id of the LATEST completion request — the ONLY id whose response is applied. Any other (stale,
    /// out-of-order) completion response is discarded. Cleared to `None` whenever the pum closes, so a
    /// response arriving after a close is dropped too (F-014 live-filter, request-id invalidation).
    completion_req: Option<i64>,
    /// The buffer the latest completion request was sent for. A reply opens the pum only while that
    /// buffer is focused and in Insert mode (#1921); leaving either clears the request.
    completion_doc: Option<DocumentId>,
    /// A key went to the buffer while completion was live (a word char or Backspace over the pum, any key
    /// while an incomplete list is re-queried) → refilter the pum and, for an incomplete list, ask again
    /// once the edit is synced (set in `on_completion_key` and `note_typed_key`, consumed in
    /// `sync_and_poll`).
    refilter: bool,
    /// The id of the latest `completionItem/resolve` request — the only one whose response is applied.
    resolve_req: Option<i64>,
    /// The pum index whose item to (lazily) resolve — set when the pum opens / selection moves, sent in
    /// `sync_and_poll` (gated on the item having `data` and being unresolved).
    pending_resolve: Option<usize>,
    /// Trigger characters and the accept that waits for a resolve (#1018).
    auto: completion::AutoState,
    /// The latest completion reply being read on the pool (#2353).
    parse_job: Option<completion::ParseJob>,
    /// The pool tasks completion submitted (reads and frees) whose results the loop has not taken yet.
    completion_tasks: HashSet<crate::sched::TaskId>,
    /// What completion let go on the loop, for the pass to free on the pool (#2353).
    trash: Vec<Box<dyn Send>>,
    // Deferred results — set while polling (inside the frame's `spans` borrow) and drained AFTER render.
    goto_jump: Option<GotoJump>,
    /// A formatting reply's edits (UTF-16 positions), mapped to bytes when applied after render; `None`
    /// when one of them cannot be read (#2418). A reply with no edits is judged at ingest, not held.
    pending_format: Option<Stamped<Option<Vec<lsp::protocol::LspTextEdit>>>>,
    /// A rename reply with edits (one with none is judged at ingest, not held).
    pending_rename: Option<Stamped<lsp::protocol::WorkspaceEdit>>,
    pending_refs: Option<Vec<(String, u32, u32)>>,
    pending_actions: Option<Vec<lsp::protocol::CodeAction>>,
    /// The document state the code actions handed to the picker were computed against, and their request:
    /// the picked action is judged by it (`admit`); with none, it is declined.
    actions_origin: Option<Stamped<()>>,
    /// Server `workspace/applyEdit` requests to apply + reply after render.
    pending_server_edits: Vec<ServerEdit>,
    /// The number the last request was sent with (requests are numbered in the order they are sent, across
    /// servers, for the freshness rule's "the later request wins").
    seq: u64,
    /// Per reply kind ([`LspKind::consumer`]), the newest reply taken and the freshness counts (D-080).
    consumers: HashMap<&'static str, Consumer>,
    /// The requests in flight as scheduler tasks (RFC-0038 slice 2): opened when sent, ended by their
    /// reply, cancelled when their buffer is wiped or their server can no longer answer (#2213).
    tasks: crate::sched::Tasks,
    /// The kinds ([`LspKind::consumer`]) of the unshown requests whose failure was logged (#773): once per
    /// kind a session.
    quiet_failures: HashSet<&'static str>,
    /// The servers a timed-out request was shown for (#2362) and that have not replied since: a later
    /// timeout of theirs is logged only (`sched.task.cancelled`, reason `deadline`), so a hung server is
    /// reported once, not once per request. Cleared by a reply or an error reply from the server, and
    /// when its requests are retired with it.
    hung: HashSet<String>,
    /// The request whose progress echo the line showed, and the line's serial then (#2362).
    progress: Option<((String, i64), u64)>,
}

impl LspCoordinator {
    /// The coordinator for working directory `cwd`, with the library locations of ruse's environment
    /// (none in a unit test, which injects its own through [`LspCoordinator::new_with_libraries`]).
    pub(crate) fn new(cwd: PathBuf, trusted: Option<Trusted>) -> LspCoordinator {
        #[cfg(not(test))]
        let libraries = lsp::libraries::Libraries::from_env();
        #[cfg(test)]
        let libraries = lsp::libraries::Libraries::none();
        LspCoordinator::new_with_libraries(cwd, trusted, libraries)
    }

    /// [`LspCoordinator::new`] with the library locations `env_libraries` (RFC-0045 R3); those holding
    /// the working directory are dropped.
    pub(crate) fn new_with_libraries(
        cwd: PathBuf,
        trusted: Option<Trusted>,
        env_libraries: lsp::libraries::Libraries,
    ) -> LspCoordinator {
        let cwd_canon = std::fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
        let libraries = env_libraries.clone().without_holding(&cwd_canon);
        let protected = env_libraries.protected([cwd_canon.as_path()]);
        LspCoordinator {
            root_uri: lsp::path_to_uri(&cwd_canon),
            cwd,
            cwd_canon,
            root_switch: lsp::roots::kill_switch_from_env(),
            doc_roots: HashMap::new(),
            #[cfg(test)]
            walks: 0,
            #[cfg(test)]
            fake_server: None,
            #[cfg(test)]
            fake_program: None,
            trusted,
            trust_notice_shown: false,
            trusted_roots: Vec::new(),
            env_libraries,
            libraries,
            protected,
            file_trust: HashMap::new(),
            env_policy: crate::platform::child::env::EnvPolicy::default(),
            env_acknowledged: false,
            env_notice_shown: false,
            env_reports: std::collections::BTreeMap::new(),
            lsp: HashMap::new(),
            stopping: Vec::new(),
            released: false,
            lsp_docs: HashMap::new(),
            sync_full: doc_sync::kill_switch_from_env(),
            moved_budget: doc_sync::MOVED_RANGED_BUDGET,
            #[cfg(test)]
            text_builds: 0,
            #[cfg(test)]
            closes: 0,
            supervised: supervisor::States::new(),
            spawn_failure_shown: HashSet::new(),
            diagnostics: diag_store::DiagStore::default(),
            diagnostics_counts: crate::observe::cache::Counters::default(),
            diag_jobs: diagnostics::DiagJobs::default(),
            pending: HashMap::new(),
            solicits: HashMap::new(),
            hover_panel: None,
            completion: None,
            accepted_snippet: None,
            completion_req: None,
            completion_doc: None,
            refilter: false,
            resolve_req: None,
            pending_resolve: None,
            auto: completion::AutoState::default(),
            parse_job: None,
            completion_tasks: HashSet::new(),
            trash: Vec::new(),
            goto_jump: None,
            pending_format: None,
            pending_rename: None,
            pending_refs: None,
            pending_actions: None,
            actions_origin: None,
            pending_server_edits: Vec::new(),
            seq: 0,
            consumers: HashMap::new(),
            tasks: crate::sched::Tasks::default(),
            quiet_failures: HashSet::new(),
            hung: HashSet::new(),
            progress: None,
        }
    }

    /// Install the language-server environment policy (`lsp.env.*`, read at startup; both keys are locked,
    /// so a reload never changes them) and whether the user or machine config set either key.
    pub(crate) fn set_env_policy(
        &mut self,
        policy: crate::platform::child::env::EnvPolicy,
        acknowledged: bool,
    ) {
        self.env_policy = policy;
        self.env_acknowledged = acknowledged;
    }

    /// The stored diagnostics, for `:checkhealth`'s cache rows (inventory row C6): an entry per buffer, the
    /// bytes of its diagnostics, their anchors, the publish they came from (ranges) and their messages (shared
    /// by both, counted once), and a rebuild per publish taken in.
    pub(crate) fn diagnostics_stats(&self) -> crate::observe::cache::CacheStats {
        let bytes = self.diagnostics.bytes();
        crate::observe::cache::CacheStats {
            entries: self.diagnostics.len(),
            bytes,
            counts: self.diagnostics_counts,
        }
    }

    /// `:checkhealth`'s language-server environment rows: per started server, its report, and whether
    /// the user has decided (D-077).
    pub(crate) fn env_health(
        &self,
    ) -> (Vec<(String, crate::platform::child::env::EnvReport)>, bool) {
        let rows = self
            .env_reports
            .iter()
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        (rows, self.env_acknowledged)
    }

    /// Forget wiped buffer `id` (RFC-0040 R3): its trust check, its open-document record, its
    /// diagnostics and their conversions on the pool (the scheduler cancels their tasks), and cancel the
    /// requests in flight for it (RFC-0038 slice 4, #1021: each is sent `$/cancelRequest` and forgotten, so
    /// a reply that still comes is dropped unseen), a command (`workspace/executeCommand`) aside. The server the document was opened to is then sent
    /// `didClose` (RFC-0040 R3, D1, #783), so a buffer opened again on the file is one `didOpen` after it.
    pub(crate) fn forget_buffer(&mut self, id: DocumentId) {
        // A command acts on the whole workspace: its request and its window (#2249) do not hang on the
        // buffer it was run from.
        self.cancel_where(
            |p| p.doc == id && !matches!(p.kind, LspKind::ExecuteCommand),
            "owner_gone",
        );
        self.file_trust.remove(&id);
        self.doc_roots.remove(&id);
        if let Some(d) = self.lsp_docs.remove(&id) {
            self.close_doc(&d);
        }
        self.diagnostics.remove(id);
        self.diag_jobs.forget(id);
        // The tasks left for it: a command's, kept with its pending entry.
        let kept = &self.pending;
        self.tasks.cancel_doc_but(id, |server, request| {
            kept.contains_key(&(server.to_string(), request))
        });
        self.forget_reopen(id);
    }

    /// Send `didClose` for document `d`, just removed from `lsp_docs`, to the client instance it was opened
    /// to, while that client can still take it. Nothing goes while another buffer still holds the same URI
    /// open to that instance (one file reached by two paths canonicalizes to one URI); those buffers take
    /// its version as their own when it is higher, so the URI's versions keep rising (#2323).
    fn close_doc(&mut self, d: &doc_sync::LspDoc) {
        let mut shared = false;
        for o in self.lsp_docs.values_mut() {
            if o.uri == d.uri && o.server == d.server && o.client_gen == d.client_gen {
                shared = true;
                o.version = o.version.max(d.version);
            }
        }
        let Some(client) = self.lsp.get_mut(d.server) else {
            return;
        };
        if !shared && client.answers() && client.generation() == d.client_gen {
            client.did_close(&d.uri);
            #[cfg(test)]
            {
                self.closes += 1;
            }
        }
    }

    /// Every buffer the coordinator keys anything by (the lifecycle walker, RFC-0040 R3).
    pub(crate) fn buffer_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.file_trust
            .keys()
            .chain(self.doc_roots.keys())
            .chain(self.lsp_docs.keys())
            .chain(self.diagnostics.keys())
            .copied()
            .chain(self.diag_jobs.buffer_ids())
            .chain(self.reopen_ids())
    }

    /// The `(server key, uri)` for the FOCUSED buffer, if it is backed by a spawned+opened language server,
    /// or by a kind that answers without its server ([`LspCoordinator::answers_by_state`]: its client no
    /// longer answers, or it ran and has no client now, so a request is refused with that reason, RFC-0046
    /// R5, #2531).
    /// `None` while the workspace is untrusted, whatever is still recorded (INV-TRUST-1, #2005); and unless
    /// the buffer's current file was found inside a trusted root (or under a library location of its kind,
    /// RFC-0045 R3) and its document is open to that file's
    /// server, so a request never goes for a URI the buffer has left (`:saveas` before the next sync,
    /// RFC-0045 R1). A kind answered by its state needs no open document: its server may have died before
    /// the document was opened to it, and the answer is the same as after (#2531).
    fn focused_server(&self, ws: &Workspace, files: &Files) -> Option<(&'static str, String)> {
        self.trusted.as_ref()?;
        let bid = ws.focused_buffer();
        let bf = files.get(&bid)?;
        let inside = self
            .file_trust
            .get(&bid)
            .is_some_and(|(p, place, _)| *p == bf.path && *place != Place::Outside);
        if !inside {
            return None;
        }
        let key = bf
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext)
            .map(|(k, _, _)| k)?;
        let opened = self
            .lsp_docs
            .get(&bid)
            .filter(|d| d.server == key)
            .map(|d| d.uri.clone());
        // With no client, nothing is sent: the URI only names the request that is refused.
        let uri = opened.or_else(|| {
            self.answers_by_state(key)
                .then(|| lsp::path_to_uri(&bf.path))
        })?;
        Some((key, uri))
    }

    /// [`LspCoordinator::focused_server`] for a request about to be sent: the focused buffer's changes
    /// since its last sync reach the server first, as nvim flushes its pending changes before every request
    /// (#2184). Between two paints the sync phase does not run (typed keys already waiting hold the paint,
    /// and a macro replay paints every 100 ms), so a request from a held key would otherwise go ahead of
    /// the `didChange` for the keys before it, with a position in text the server has not seen. Before the
    /// server answered `initialize`, the changes are held ahead of the request, which is held too (#2366).
    fn request_target(&mut self, ws: &Workspace, files: &Files) -> Option<(&'static str, String)> {
        let target = self.focused_server(ws, files)?;
        let id = ws.focused_buffer();
        let eol = files.get(&id).map(|bf| bf.fmt.final_newline);
        let lags = self.lsp_docs.get(&id).zip(eol).is_some_and(|(d, eol)| {
            d.displaced || (d.rev, d.eol) != (ws.focused().doc.revision(), eol)
        });
        if let (true, Some(eol)) = (lags, eol) {
            let snap = ws.focused().doc.snapshot();
            self.sync_doc(id, &snap, eol);
            self.hold_before_request(id, &snap, eol);
        }
        Some(target)
    }

    /// Per server, the frame bytes queued in its ingest lane and the bytes queued for its writer
    /// (`:checkhealth`).
    pub(crate) fn queued(&self, server: &str) -> Option<(usize, usize)> {
        self.lsp
            .get(server)
            .map(LspClient::queued)
            .or_else(|| self.stopping_queued(server))
    }

    /// `:checkhealth`'s folder rows (RFC-0045): per started server with a folder list, its folders,
    /// relative to the working directory (`.` for it) or `~`-abbreviated, and whether it takes folder
    /// changes (unknown until `initialize` is answered).
    pub(crate) fn folder_health(&self) -> Vec<crate::app::health::LspFolders> {
        let shown = |p: &std::path::Path| match p.strip_prefix(&self.cwd_canon) {
            Ok(rest) if rest.as_os_str().is_empty() => ".".to_string(),
            Ok(rest) => rest.display().to_string(),
            Err(_) => {
                let abs = p.display().to_string();
                crate::input::home_relative(&abs).unwrap_or(abs)
            }
        };
        let mut rows: Vec<crate::app::health::LspFolders> = self
            .lsp
            .iter()
            .filter_map(|(key, c)| {
                let folders = c.folders()?.iter().map(|f| shown(f.path())).collect();
                Some(crate::app::health::LspFolders {
                    server: key.clone(),
                    folders,
                    changes: c.ready().then(|| c.folder_changes()),
                })
            })
            .collect();
        rows.sort_by(|a, b| a.server.cmp(&b.server));
        rows
    }

    /// Whether the `RUSE_LSP_ROOT=cwd` kill-switch is set (`:checkhealth`).
    pub(crate) fn root_switch(&self) -> bool {
        self.root_switch
    }

    /// The working directory, for relativizing picker paths.
    pub(crate) fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }
}

impl LspCoordinator {
    /// The editor quits (#1016): every running server is stopped together, so quitting with N servers
    /// costs one shutdown grace, not N, and every stop still in flight inside the session is finished
    /// with them (RFC-0050), each on its own deadlines. The terminal session calls this after it restored
    /// the terminal (`event_loop::teardown`, #2421); the `Drop` below stops what is left on any other path
    /// (a panic's unwind, whose hook restored the terminal first, a headless session).
    pub(crate) fn stop_servers(&mut self) {
        self.finish_stops();
    }
}

impl Drop for LspCoordinator {
    fn drop(&mut self) {
        self.stop_servers();
    }
}

#[cfg(test)]
use crate::HANG_GUARD;
