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

#[cfg(test)]
mod cancel_tests;
mod completion;
#[cfg(test)]
mod deadline_tests;
mod deferred;
mod diag_store;
mod diagnostics;
mod doc_sync;
mod ex_requests;
#[cfg(test)]
mod folder_tests;
mod navigation;
mod requests;
mod resource_ops;
mod solicit;
mod stopping;
mod supervisor;
mod sync_poll;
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

#[cfg(test)]
mod tests {
    use super::workspace_edit::{server_edit_reply, Applied, TextOutcome};
    use super::*;
    use crate::app::dispatch::{run_ex, Highlighters};
    use crate::input::Ex;
    use crossterm::event::{KeyCode, KeyEvent};
    use ruse_core::Mode;
    use serde_json::{json, Value};

    /// #1936, #2418: a rename whose edit names a file that is not local (another host, an authority that
    /// only starts with `localhost`, another scheme, a bare path) is declined whole: the edit to a local file
    /// in the same rename is not applied either, no buffer is opened, and the status names the entry.
    #[test]
    fn a_rename_with_a_file_that_is_not_local_is_declined_whole() {
        let dir = crate::TestDir::new("lsp-rename-uri");
        let local = dir.join("a.rs");
        std::fs::write(&local, "old\n").unwrap();
        let edit = |text: &str| vec![((0, 0), (0, 3), text.to_string())];
        let at = |uri: &str| lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: None,
        };
        for bad in [
            "file://host/a.rs",
            "file://localhostfoo/a.rs",
            "http://a/b",
            "a.rs",
        ] {
            let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
            let mut files = Files::new();
            let mut highlighters = Highlighters::new();
            let mut status = Status::default();
            let mut c =
                LspCoordinator::new(dir.to_path_buf(), crate::config::trust::Trusted::test(true));
            c.pending_rename = Some(stamped(
                &ws,
                ws.focused_buffer(),
                vec![
                    (at(&lsp::path_to_uri(&local)), edit("new")),
                    (at(bad), edit("bad")),
                ]
                .into(),
            ));
            let snapshot = ws.focused().doc.bytes().to_vec();
            let mut recorded = 0;
            let repaint = c.apply_pending(
                &mut ws,
                &mut files,
                &mut highlighters,
                &mut crate::app::dispatch::ReadOnly::default(),
                &snapshot,
                &mut status,
                &mut |_, _| {
                    recorded += 1;
                    ExOutcome::Done
                },
            );
            assert_eq!(
                repaint,
                crate::app::repaint::Repaint::Now,
                "a reply was taken in"
            );
            assert_eq!(recorded, 0, "the focused buffer is not edited");
            assert_eq!(ws.buffers().len(), 1, "no file was opened ({bad})");
            assert_eq!(std::fs::read_to_string(&local).unwrap(), "old\n");
            assert_eq!(
                status.text(),
                format!(
                    "declined a server edit: change 1 (edit {bad}) is not a file on the local file system"
                )
            );
            assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        }
    }

    /// #2418: a declined text-only edit names its entry and cause in the status (`lsp.edit_refused`) and in a
    /// server `applyEdit` reply (`failedChange`, the wire index); an applied one replies `applied: true`.
    #[test]
    fn a_declined_edit_names_its_entry_in_the_status_and_the_reply() {
        use super::resource_ops::{Cause, Refusal};
        let declined: TextOutcome = Err(Refusal {
            index: 3,
            change: "edit src/b.rs".into(),
            cause: Cause::NotModifiable,
        });
        let mut status = Status::default();
        crate::app::lsp_coordinator::workspace_edit::report_workspace_edit(
            "renamed",
            &declined,
            &mut status,
        );
        assert_eq!(
            status.text(),
            "declined a server edit: change 3 (edit src/b.rs) edits a buffer that is not 'modifiable'"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        assert_eq!(
            server_edit_reply(Ok(&declined)),
            json!({"applied": false, "failedChange": 3,
                   "failureReason": "change 3 (edit src/b.rs) edits a buffer that is not 'modifiable'"})
        );
        let applied: TextOutcome = Ok(Applied {
            files: 2,
            edits: 3,
            warned: 0,
            aborted: None,
        });
        let mut status = Status::default();
        crate::app::lsp_coordinator::workspace_edit::report_workspace_edit(
            "renamed",
            &applied,
            &mut status,
        );
        assert_eq!(status.text(), "renamed: 3 edit(s) across 2 file(s)");
        assert_eq!(server_edit_reply(Ok(&applied)), json!({"applied": true}));
    }

    /// #2350: two `WorkspaceEdit`s with no key between them are two undo steps in every file they edit,
    /// the focused one (through the trace) and another one (applied directly).
    #[test]
    fn two_workspace_edits_undo_one_at_a_time_in_each_file() {
        let base = crate::TestDir::new("lsp-2350-two-edits");
        let cwd = base.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let (path_a, path_b) = (cwd.join("a.rs"), cwd.join("b.rs"));
        std::fs::write(&path_b, "y\n").unwrap();
        let mut ws = Workspace::new(&b"x\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &path_a.display().to_string());
        let c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let mut highlighters = Highlighters::new();
        let mut recorded = Vec::new();
        for text in ["1", "2"] {
            let edits = vec![((0, 0), (0, 0), text.to_string())];
            let entry = |path: &std::path::Path| {
                let target = lsp::protocol::EditTarget {
                    uri: lsp::path_to_uri(path),
                    version: None,
                };
                (target, edits.clone())
            };
            let done = crate::app::lsp_coordinator::workspace_edit::apply_edit_for_test(
                vec![entry(&path_a), entry(&path_b)],
                &c.edit_scope(),
                &mut ws,
                &mut files,
                &mut highlighters,
                &mut |ws, ex| run_ex(ex, ws, &mut recorded),
            );
            assert_eq!(done.map(|d| d.files), Ok(2));
        }
        let ids: Vec<DocumentId> = ws.buffers().iter().map(|b| b.id).collect();
        let mut after = Vec::new();
        for id in ids {
            assert!(ws.focus_buffer(id));
            ws.apply(&ruse_core::Command::Undo);
            after.push(String::from_utf8_lossy(ws.focused().doc.bytes()).into_owned());
        }
        assert_eq!(after, ["1x\n", "1y\n"], "one undo step per edit");
    }

    /// #774, #2418: inserts at one position are valid LSP and apply in array order, through every path a
    /// `WorkspaceEdit` takes (the focused buffer through the trace, another file directly). A batch the core
    /// refuses (overlapping ranges) in the second of three files declines the whole edit: the first and the
    /// third file are not edited, and the server's `workspace/applyEdit` reply names that entry.
    #[test]
    fn same_position_inserts_apply_and_a_refused_batch_declines_the_edit() {
        let base = crate::TestDir::new("lsp-774-same-position");
        let cwd = base.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let (path_a, path_b, path_c) = (cwd.join("a.rs"), cwd.join("b.rs"), cwd.join("c.rs"));
        std::fs::write(&path_b, "y\n").unwrap();
        std::fs::write(&path_c, "z\n").unwrap();
        let mut ws = Workspace::new(&b"x\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &path_a.display().to_string());
        let c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let mut highlighters = Highlighters::new();
        let mut recorded = Vec::new();
        let entry = |path: &std::path::Path, edits: &[lsp::protocol::LspTextEdit]| {
            let target = lsp::protocol::EditTarget {
                uri: lsp::path_to_uri(path),
                version: None,
            };
            (target, edits.to_vec())
        };
        let edit = |s, e, t: &str| (s, e, t.to_string());
        let inserts = [edit((0, 0), (0, 0), "A"), edit((0, 0), (0, 0), "B")];
        let overlap = [edit((0, 0), (0, 2), "X"), edit((0, 1), (0, 2), "Y")];

        let done = crate::app::lsp_coordinator::workspace_edit::apply_edit_for_test(
            vec![
                entry(&path_a, &inserts),
                entry(&path_b, &inserts),
                entry(&path_c, &inserts),
            ],
            &c.edit_scope(),
            &mut ws,
            &mut files,
            &mut highlighters,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        assert_eq!(
            done,
            Ok(Applied {
                files: 3,
                edits: 6,
                warned: 0,
                aborted: None
            })
        );
        assert_eq!(server_edit_reply(Ok(&done)), json!({"applied": true}));
        let docs: Vec<Vec<u8>> = ws
            .buffers()
            .iter()
            .map(|b| ws.document(b.id).unwrap().bytes().to_vec())
            .collect();
        assert_eq!(
            docs,
            [b"ABx\n".to_vec(), b"ABy\n".to_vec(), b"ABz\n".to_vec()]
        );

        let done = crate::app::lsp_coordinator::workspace_edit::apply_edit_for_test(
            vec![
                entry(&path_a, &inserts),
                entry(&path_b, &overlap),
                entry(&path_c, &inserts),
            ],
            &c.edit_scope(),
            &mut ws,
            &mut files,
            &mut highlighters,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        let refusal = done.as_ref().expect_err("declined");
        assert_eq!(
            (refusal.index, refusal.cause),
            (1, super::resource_ops::Cause::Refused)
        );
        let reply = server_edit_reply(Ok(&done));
        assert_eq!(reply["applied"], json!(false), "{reply:?}");
        assert_eq!(reply["failedChange"], json!(1), "{reply:?}");
        assert_eq!(
            reply["failureReason"],
            json!("change 1 (edit b.rs) has edits that overlap, run backwards, split a character or are too large")
        );
        let after: Vec<Vec<u8>> = ws
            .buffers()
            .iter()
            .map(|b| ws.document(b.id).unwrap().bytes().to_vec())
            .collect();
        assert_eq!(after, docs, "a declined edit changes no file");
        assert_eq!(ws.focused_buffer(), a, "the original buffer stays focused");
    }

    /// #774: a solicited server `workspace/applyEdit`, a rename and a formatting reply whose batch the core
    /// refuses each tell the user (code `lsp.edit_refused`) instead of reporting success.
    #[test]
    fn a_refused_server_batch_is_reported_with_its_code() {
        let base = crate::TestDir::new("lsp-774-refused");
        let cwd = base.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let path = cwd.join("a.rs");
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &path.display().to_string());
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let overlap = vec![
            ((0, 0), (0, 5), "X".to_string()),
            ((0, 4), (0, 5), "Y".to_string()),
        ];
        let target = lsp::protocol::EditTarget {
            uri: lsp::path_to_uri(&path),
            version: None,
        };
        let edit = vec![(target, overlap.clone())];

        c.pending_server_edits.push(ServerEdit {
            key: "fake".into(),
            reply_id: json!(1).into(),
            edit: edit.clone().into(),
            sent: Some(Vec::new()),
        });
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_REFUSED),
            "{status}"
        );
        assert!(
            status
                .text()
                .starts_with("declined a server edit: change 0 (edit a.rs) has edits that overlap"),
            "{status}"
        );

        c.pending_rename = Some(stamped(&ws, a, edit.into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_REFUSED),
            "{status}"
        );
        assert!(
            status
                .text()
                .starts_with("declined a server edit: change 0"),
            "{status}"
        );

        c.pending_format = Some(stamped(&ws, a, Some(overlap)));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_REFUSED),
            "{status}"
        );
        assert!(status.text().starts_with("formatting refused"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");
    }

    fn item(label: &str) -> lsp::protocol::CompletionItem {
        lsp::protocol::CompletionItem {
            label: label.to_string(),
            insert: label.to_string(),
            detail: None,
            snippet: false,
            documentation: None,
            additional: Some(Vec::new()),
            raw: serde_json::json!({"label": label}).into(),
            resolved: false,
        }
    }

    fn menu(items: &[&str], selected: usize) -> CompletionMenu {
        let mut m = CompletionMenu::new(items.iter().map(|l| item(l)).collect());
        m.selected = selected;
        m
    }

    /// The live-filter contract (F-014), tested WITHOUT a server: `ingest_completion` applies a response only
    /// when it is the latest request (id) at the current revision, recomputes the prefix, filters, preserves
    /// the selection when the item survives, and closes on an empty prefix / no matches.
    #[test]
    fn ingest_completion_stale_and_refilter_contract() {
        let bytes = b"let wi"; // cursor at 6 → identifier prefix "wi" (len 2)
        let cur = bytes.len();
        let ins = Some(Workspace::new(&b""[..]).focused_buffer()); // the requesting buffer, in Insert
        let result =
            json!({"items": [{"label": "width"}, {"label": "window"}, {"label": "wibble"}]});

        // STALE by request-id: a response whose id isn't the latest is discarded.
        let mut c = LspCoordinator::new(
            std::path::PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        c.completion_req = Some(9);
        c.completion_doc = ins;
        c.ingest_completion(
            1,
            Freshness::Current,
            result.clone().into(),
            cur,
            bytes,
            ins,
        );
        assert!(c.completion.is_none(), "wrong id → discarded");

        // STALE by revision: the buffer moved on since the request → discarded.
        c.completion_req = Some(1);
        c.completion_doc = ins;
        c.ingest_completion(1, Freshness::Behind, result.clone().into(), cur, bytes, ins);
        assert!(c.completion.is_none(), "req_rev != current → discarded");

        // FRESH: latest id + matching revision → open, filtered to the "wi" prefix (width/window/wibble).
        c.completion_req = Some(1);
        c.completion_doc = ins;
        c.ingest_completion(
            1,
            Freshness::Current,
            result.clone().into(),
            cur,
            bytes,
            ins,
        );
        let m = c.completion.as_ref().expect("fresh response opens the pum");
        assert_eq!(m.len(), 3);

        // SELECTION PRESERVED across a refilter when the selected label survives.
        c.completion = Some(menu(&["width", "window", "wibble"], 1)); // "window" selected
        c.completion_req = Some(2);
        c.completion_doc = ins;
        c.ingest_completion(
            2,
            Freshness::Current,
            result.clone().into(),
            cur,
            bytes,
            ins,
        );
        let m = c.completion.as_ref().unwrap();
        assert_eq!(
            m.item(m.selected).unwrap().label,
            "window",
            "selection kept by label"
        );

        // EMPTY PREFIX at the trigger (no pum open) opens nothing (cursor not after an identifier char).
        c.completion = None;
        c.completion_req = Some(3);
        c.completion_doc = ins;
        c.ingest_completion(3, Freshness::Current, result.clone().into(), 1, b" ", ins);
        assert!(
            c.completion.is_none(),
            "empty prefix at the trigger → closed"
        );
        assert!(
            c.completion_req.is_none(),
            "closing clears the latest-id guard"
        );

        // EMPTY PREFIX with the pum open: live filtering Backspaced to the start → every item (#1998).
        c.completion = Some(menu(&["width"], 0));
        c.completion_req = Some(4);
        c.completion_doc = ins;
        c.ingest_completion(4, Freshness::Current, result.clone().into(), 1, b" ", ins);
        assert_eq!(c.completion.as_ref().map(|m| m.len()), Some(3));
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
        let snap = ws.focused().doc.snapshot();
        let doc = ws.focused_buffer();
        let files = Files::new();
        let mut status = Status::default();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let arm = |c: &mut LspCoordinator| {
            c.completion_req = Some(1);
            c.completion_doc = Some(doc);
        };

        // Insert mode in the requesting buffer: the reply opens the pum.
        ws.apply(&ruse_core::Command::EnterInsert);
        arm(&mut c);
        c.sync_and_poll(&mut ws, &files, &snap, &mut status);
        assert!(
            c.completion_req.is_some(),
            "still in Insert: the request stays in flight"
        );
        c.ingest_completion(
            1,
            Freshness::Current,
            result.clone().into(),
            2,
            bytes,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(c.completion.is_some(), "reply in Insert opens the pum");

        // Esc before the reply: the next tick drops the request, and a late reply opens nothing.
        c.close_completion();
        arm(&mut c);
        ws.apply(&ruse_core::Command::EnterNormal);
        c.sync_and_poll(&mut ws, &files, &snap, &mut status);
        assert!(
            c.completion_req.is_none(),
            "leaving Insert drops the request"
        );
        c.ingest_completion(
            1,
            Freshness::Current,
            result.clone().into(),
            2,
            bytes,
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
            Freshness::Current,
            result.clone().into(),
            2,
            bytes,
            LspCoordinator::insert_doc(&ws),
        );
        assert!(c.completion.is_none() && c.completion_req.is_none());

        // Another buffer focused (in Insert) before the reply: dropped too.
        arm(&mut c);
        let other = ws.add_buffer(&b"wi"[..], None);
        assert!(ws.focus_buffer(other));
        ws.apply(&ruse_core::Command::EnterInsert);
        assert_eq!(LspCoordinator::insert_doc(&ws), Some(other));
        c.sync_and_poll(&mut ws, &files, &snap, &mut status);
        assert!(
            c.completion_req.is_none(),
            "a buffer switch drops the request"
        );
        arm(&mut c);
        c.ingest_completion(
            1,
            Freshness::Current,
            result.clone().into(),
            2,
            bytes,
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
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        c.completion_req = Some(1);
        c.completion_doc = Some(ws.focused_buffer());
        let ins = LspCoordinator::insert_doc(&ws);
        let (cur, bytes) = (text.len(), text.as_bytes());
        c.ingest_completion(1, Freshness::Current, menu_reply().into(), cur, bytes, ins);
        assert!(c.completion.is_some(), "the reply opens the pum");
        (ws, c)
    }

    /// Edit the buffer as a keystroke typed past the pum does: replace `[s, e)` with `t`, cursor after it.
    fn type_edit(ws: &mut Workspace, s: usize, e: usize, t: &str) {
        let mut recorded = Vec::new();
        let edits = vec![(BytePos(s), BytePos(e), t.to_string())];
        assert!(apply_lsp_edits_for_test(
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
        assert!(c.on_completion_key(
            enter,
            ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded)
        ));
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

        // `·wi` at the reply, then Backspace: `w` is replaced and the `·` (not a keyword char) stays whole.
        let (mut ws, mut c) = open_menu("·wi");
        type_edit(&mut ws, 3, 4, "");
        assert_eq!(accept(&mut ws, &mut c), "·width");

        // #2338: a non-ASCII keyword char is part of the word the accept replaces, as nvim's `\k*$`.
        let (mut ws, mut c) = open_menu("x = wi");
        type_edit(&mut ws, 6, 6, "한");
        assert_eq!(accept(&mut ws, &mut c), "x = width");
    }

    /// Feed `<BS>` to the open pum as the session does: the pum sees the key first, then (unconsumed) it
    /// deletes the char before the cursor, and a live-filter re-request's reply is ingested. Returns whether
    /// the pum is still open.
    fn backspace(ws: &mut Workspace, c: &mut LspCoordinator) -> bool {
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let bs = KeyEvent::from(KeyCode::Backspace);
        assert!(
            !c.on_completion_key(
                bs,
                ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ),
            "Backspace is never consumed: it always deletes"
        );
        let cur = ws.focused().view.cursor().0;
        let prev = ws.focused().doc.snapshot().bytes()[..cur]
            .iter()
            .rposition(|b| !(0x80..0xC0).contains(b))
            .expect("a char before the cursor");
        type_edit(ws, prev, cur, "");
        refilter(ws, c);
        c.completion.is_some()
    }

    /// The live filter's step in the pass after a key typed over the pum (`apply_drained`): a complete
    /// list is filtered here; for an incomplete one the re-request is sent (no server here: it is not) and
    /// its reply, the same items, ingested (#2362).
    fn refilter(ws: &Workspace, c: &mut LspCoordinator) {
        if !std::mem::take(&mut c.refilter) {
            return;
        }
        let snap = ws.focused().doc.snapshot();
        let rev = ws.focused().doc.revision();
        c.refilter_completion(ws, &Files::new(), snap.bytes(), rev);
        if c.auto.incomplete {
            let rid = c.completion_req.map_or(1, |r| r + 1);
            c.completion_req = Some(rid);
            let mut result = menu_reply();
            result["isIncomplete"] = json!(true);
            let cur = ws.focused().view.cursor().0;
            let ins = LspCoordinator::insert_doc(ws);
            c.ingest_completion(
                rid,
                Freshness::Current,
                result.into(),
                cur,
                snap.bytes(),
                ins,
            );
        }
    }

    /// The reply `open_menu` opens the pum on: `width`, `window` and `fold`, a complete list.
    fn menu_reply() -> serde_json::Value {
        json!({"isIncomplete": false,
            "items": [{"label": "width"}, {"label": "window"}, {"label": "fold"}]})
    }

    /// #1998: Backspace with the pum open live-filters while the cursor stays at or after the completion's
    /// start (the identifier before the cursor, which an accepted item replaces), and ends completion,
    /// deleting as typed, once it would go before that start. Ground truth, Neovim 0.12.7 (`nvim -u NONE`,
    /// an `omnifunc` returning `width`/`widget`/`wide`/`window`, `completeopt=menuone,noinsert`):
    /// `iwid<C-x><C-o><BS><CR>` gives `wi` and a new line, as nvim ends completion on a Backspace into the
    /// text typed before the trigger; ruse keeps filtering there and `<CR>` accepts, an intentional
    /// divergence (docs/design/lsp.md, docs/parity/neovim.md). Past the start both end completion:
    /// `ifoo.wid<C-x><C-o><BS><BS><BS><BS><CR>` gives `foo` and a new line in nvim.
    #[test]
    fn backspace_filters_to_the_start_and_closes_before_it() {
        // Within the typed prefix: the pum stays, re-filtered; <CR> accepts the item.
        let (mut ws, mut c) = open_menu("wid");
        assert!(backspace(&mut ws, &mut c), "`wi`: the pum stays");
        let m = c.completion.as_ref().unwrap();
        let labels: Vec<_> = m.labels();
        assert_eq!(labels, ["width", "window"], "re-filtered by `wi`");
        assert_eq!(accept(&mut ws, &mut c), "width");

        // Down to the start, then before it: the pum lists every item at the start, then closes and the
        // Backspace deletes the `.`; the word before it (`foo`) is never offered for replacement.
        let (mut ws, mut c) = open_menu("foo.wid");
        assert!(backspace(&mut ws, &mut c));
        assert!(backspace(&mut ws, &mut c));
        assert!(backspace(&mut ws, &mut c), "at the start: the pum stays");
        assert_eq!(c.completion.as_ref().map(|m| m.len()), Some(3));
        assert!(!backspace(&mut ws, &mut c), "before the start: closed");
        assert!(c.completion_req.is_none() && !c.refilter, "no re-request");
        assert_eq!(ws.focused().doc.bytes(), b"foo", "the text stays as typed");
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let enter = KeyEvent::from(KeyCode::Enter);
        assert!(
            !c.on_completion_key(
                enter,
                &mut ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ),
            "<CR> after the close goes on to the editor"
        );

        // With the pum closed a Backspace is the editor's alone: no live-filter re-request is armed.
        let bs = KeyEvent::from(KeyCode::Backspace);
        assert!(!c.on_completion_key(
            bs,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
        ));
        assert!(!c.refilter, "a closed pum sends no refilter");

        // Multi-byte text before the start: the pum stays at the start, then the Backspace before it
        // closes the pum and deletes the `·` whole.
        let (mut ws, mut c) = open_menu("·wid");
        assert!(backspace(&mut ws, &mut c));
        assert!(backspace(&mut ws, &mut c));
        assert!(backspace(&mut ws, &mut c), "at the start: the pum stays");
        assert!(!backspace(&mut ws, &mut c), "before the start: closed");
        assert_eq!(ws.focused().doc.bytes(), b"", "the `·` is deleted whole");

        // #2338: a non-ASCII keyword char (`\k`: `é`, `한`) live-filters, as an ASCII letter does; a
        // non-ASCII char that is not one (`·`) ends completion.
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        for (ch, open) in [('é', true), ('한', true), ('·', false)] {
            let (mut ws, mut c) = open_menu("wi");
            let key = KeyEvent::from(KeyCode::Char(ch));
            assert!(!c.on_completion_key(
                key,
                &mut ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ));
            assert_eq!(c.completion.is_some(), open, "{ch:?}");
            assert_eq!(c.refilter, open, "{ch:?}");
        }
    }

    /// #774: an auto-import inserted where the completed word starts lands before the word, the caret after
    /// the word (nvim applies `additionalTextEdits` after inserting the word, `lsp/completion.lua`); an
    /// item whose edits the batch apply refuses warns (code `lsp.edit_refused`) and changes nothing.
    #[test]
    fn an_import_at_the_word_start_lands_before_it_and_a_refused_item_warns() {
        let accept_with = |text: &str, at: usize, extra: lsp::protocol::LspTextEdit| {
            let mut ws = Workspace::new(text.as_bytes());
            ws.apply(&ruse_core::Command::EnterInsert);
            ws.place_focused_cursor(BytePos(at));
            let mut c = LspCoordinator::new(
                PathBuf::from("/"),
                crate::config::trust::Trusted::test(true),
            );
            let mut hash = item("Hash");
            hash.additional = Some(vec![extra]);
            c.completion = Some(CompletionMenu::new(vec![hash]));
            let (mut recorded, mut status) = (Vec::new(), Status::default());
            let enter = KeyEvent::from(KeyCode::Enter);
            assert!(c.on_completion_key(
                enter,
                &mut ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ));
            let text = String::from_utf8(ws.focused().doc.bytes().to_vec()).unwrap();
            (text, ws.focused().view.cursor().0, status)
        };
        let import = ((0, 0), (0, 0), "use x;\n".to_string());

        // An empty prefix at the start of the file: both edits insert at byte 0.
        let (text, caret, status) = accept_with("\n", 0, import.clone());
        assert_eq!(text, "use x;\nHash\n");
        assert_eq!(caret, "use x;\nHash".len());
        assert_eq!(status.text(), "completed: Hash");
        // A typed prefix the word replaces: the import still lands before it.
        let (text, caret, _) = accept_with("Ha\n", 2, import);
        assert_eq!(text, "use x;\nHash\n");
        assert_eq!(caret, "use x;\nHash".len());

        // An additional edit inside the replaced prefix overlaps it: refused whole, and said so.
        let (text, _, status) = accept_with("Ha\n", 2, ((0, 1), (0, 2), "Y".to_string()));
        assert_eq!(text, "Ha\n");
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_REFUSED),
            "{status}"
        );
        assert!(status.text().starts_with("completion refused"), "{status}");
    }

    /// #2560 (D-093's rule): an item whose `additionalTextEdits` hold one edit that cannot be read, with
    /// the item or from its resolve, refuses the accept whole: neither the word nor the readable import goes
    /// in, and the status names the cause (`lsp.edit_refused`). Before, the bad edit was dropped and the
    /// rest applied.
    #[test]
    fn a_malformed_additional_edit_refuses_the_accept_whole() {
        let import = json!({"newText": "use x;\n",
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}});
        let bad = json!({"newText": "BAD", "range": {"start": {"line": 0}}});
        let accept = |reply: serde_json::Value, resolve: Option<serde_json::Value>| {
            let mut ws = Workspace::new(&b"Ha\n"[..]);
            ws.apply(&ruse_core::Command::EnterInsert);
            ws.place_focused_cursor(BytePos(2));
            let mut c = LspCoordinator::new(
                PathBuf::from("/"),
                crate::config::trust::Trusted::test(true),
            );
            let mut items = lsp::protocol::parse_completion(reply.into());
            if let Some(resolved) = resolve {
                lsp::protocol::apply_resolve(&mut items[0], &resolved.into());
            }
            c.completion = Some(CompletionMenu::new(items));
            let (mut recorded, mut status) = (Vec::new(), Status::default());
            let enter = KeyEvent::from(KeyCode::Enter);
            assert!(c.on_completion_key(
                enter,
                &mut ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ));
            assert!(c.completion.is_none(), "the menu closes");
            let text = String::from_utf8(ws.focused().doc.bytes().to_vec()).unwrap();
            (text, status)
        };
        let with =
            |edits: serde_json::Value| json!([{"label": "Hash", "additionalTextEdits": edits}]);

        let (text, status) = accept(with(json!([import.clone(), bad.clone()])), None);
        assert_eq!(text, "Ha\n", "nothing is inserted");
        assert_eq!(
            status.text(),
            crate::app::lsp_coordinator::completion::COMPLETION_MALFORMED
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        // From the item's resolve: the same.
        let resolve = json!({"label": "Hash", "additionalTextEdits": [import.clone(), bad]});
        let (text, status) = accept(with(json!([])), Some(resolve));
        assert_eq!(text, "Ha\n");
        assert_eq!(
            status.text(),
            crate::app::lsp_coordinator::completion::COMPLETION_MALFORMED
        );
        // Control: the readable import alone lands with the word.
        let (text, status) = accept(with(json!([import])), None);
        assert_eq!(text, "use x;\nHash\n");
        assert_eq!(status.text(), "completed: Hash");
    }

    /// #2563 (review M5): a completion accept is a server edit like any other (one apply): on a
    /// `'readonly'` buffer not modified and not warned yet (the menu opened with nothing typed, as
    /// `<C-x><C-o>` at once can), the accept gives W10 once; a second accept, the buffer now modified, none.
    #[test]
    fn a_completion_accept_into_a_readonly_buffer_warns_once() {
        let mut ws = Workspace::new(&b"\n"[..]);
        ws.apply(&ruse_core::Command::EnterInsert);
        let id = ws.focused_buffer();
        let mut files = Files::new();
        let mut ro = crate::app::dispatch::ReadOnly::default();
        ro.set(&mut files, id, true);
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let mut accept = |ws: &mut Workspace, label: &str| {
            c.completion = Some(CompletionMenu::new(vec![item(label)]));
            let (mut recorded, mut status) = (Vec::new(), Status::default());
            let warns = Warns {
                files: &files,
                read_only: &mut ro,
            };
            assert!(c.on_completion_key(
                KeyEvent::from(KeyCode::Enter),
                ws,
                warns,
                &mut status,
                &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
            ));
            let w10 = status
                .history()
                .codes()
                .into_iter()
                .filter(|c| *c == Some(crate::ui::codes::W10))
                .count();
            (status, w10)
        };
        let (status, w10) = accept(&mut ws, "Hash");
        assert_eq!(ws.focused().doc.bytes(), b"Hash\n");
        assert_eq!(w10, 1, "one W10");
        assert_eq!(
            status.text(),
            crate::app::dispatch::W10,
            "after the accept's own report"
        );
        // The typed `Hash` is the prefix the next item replaces.
        let (_, w10) = accept(&mut ws, "Hashing");
        assert_eq!(ws.focused().doc.bytes(), b"Hashing\n");
        assert_eq!(w10, 0, "modified now: no second W10");
    }

    /// #1014: the shape rust-analyzer's postfix items take once `snippetSupport` is advertised (`x.if`):
    /// a snippet body plus an additional edit deleting the receiver `x.`, ending where the typed prefix
    /// starts. Both apply as one batch, and the caret lands at `$0`, inside the block.
    #[test]
    fn a_postfix_snippet_deletes_its_receiver_and_places_the_caret_inside() {
        let text = "x.if\n";
        let mut ws = Workspace::new(text.as_bytes());
        ws.apply(&ruse_core::Command::EnterInsert);
        ws.place_focused_cursor(BytePos(4));
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let mut postfix = item("if");
        postfix.insert = "if x {\n    $0\n}".to_string();
        postfix.snippet = true;
        postfix.additional = Some(vec![((0, 0), (0, 2), String::new())]);
        c.completion = Some(CompletionMenu::new(vec![postfix]));
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let enter = KeyEvent::from(KeyCode::Enter);
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut |ws, ex| { run_ex(ex, ws, &mut recorded) }
        ));
        let got = String::from_utf8(ws.focused().doc.bytes().to_vec()).unwrap();
        assert_eq!(got, "if x {\n    \n}\n", "{status}");
        assert_eq!(ws.focused().view.cursor().0, "if x {\n    ".len());
    }

    proptest::proptest! {
        /// Whatever the text and the char boundary the cursor sits on, accepting never splits a UTF-8
        /// sequence: the result is the text with the keyword run (`\k*`, #2338) before the cursor replaced.
        #[test]
        fn accept_never_splits_a_utf8_sequence(
            before in "[a-z_é한 ]{0,8}[ ·…]wi",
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
            let keep = text.trim_end_matches(ruse_core::is_keyword_char);
            proptest::prop_assert_eq!(got, format!("{keep}width{after}"));
        }
    }

    /// `ingest_resolve` merges only for the latest request at the current revision with a valid index; every
    /// stale / out-of-bounds case is a no-op (F-014 resolve contract).
    #[test]
    fn ingest_resolve_stale_index_and_merge() {
        let resolved = json!({"detail": "struct HashMap"});
        let mut c = LspCoordinator::new(
            std::path::PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        c.completion = Some(menu(&["HashMap", "HashSet"], 0));
        let detail0 = |c: &LspCoordinator| {
            c.completion
                .as_ref()
                .unwrap()
                .item(0)
                .unwrap()
                .detail
                .clone()
        };

        c.resolve_req = Some(9); // stale id
        c.ingest_resolve_at(1, Freshness::Current, 0, &resolved.clone().into());
        assert_eq!(detail0(&c), None);

        c.resolve_req = Some(1);
        c.ingest_resolve_at(1, Freshness::Behind, 0, &resolved.clone().into()); // stale revision
        assert_eq!(detail0(&c), None);

        c.ingest_resolve_at(1, Freshness::Current, 99, &resolved.clone().into()); // bad index → no panic, no change
        assert_eq!(detail0(&c), None);

        c.ingest_resolve_at(1, Freshness::Current, 0, &resolved.clone().into()); // fresh + valid → merged
        assert_eq!(detail0(&c).as_deref(), Some("struct HashMap"));
        assert!(c.completion.as_ref().unwrap().item(0).unwrap().resolved);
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
                load: crate::app::dispatch::next_load(),
            },
        );
        let bytes = ws.focused().doc.bytes().to_vec();
        let rev = ws.focused().doc.revision();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-omni"),
            crate::config::trust::Trusted::test(true),
        );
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
        fake.args(["-c", &crate::FakeServer::new().idle()]);
        let client = LspClient::spawn(fake, "file:///").expect("sh starts");
        c.lsp.insert("rust-analyzer".to_string(), client);
        c.lsp_docs.insert(
            ws.focused_buffer(),
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
                "file:///nonexistent-ruse-omni/src/main.rs",
                1,
                rev,
            ),
        );
        inside(&mut c, ws.focused_buffer(), &files);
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
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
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
                load: crate::app::dispatch::next_load(),
            },
        );
        let snap = ws.focused().doc.snapshot();
        let bytes = snap.bytes();
        let mut c = LspCoordinator::new(PathBuf::from("/nonexistent-ruse-trust"), None);

        let mut status = Status::default();
        c.sync_and_poll(&mut ws, &files, &snap, &mut status);
        assert!(
            c.lsp.is_empty() && c.supervised.is_empty(),
            "no spawn attempted"
        );
        assert!(c.lsp_docs.is_empty(), "no didOpen");
        assert!(status.contains("untrusted"), "status explains: {status}");

        // The notice is shown once, not re-asserted every frame over other status messages.
        let mut status = Status::default();
        status.echo("other");
        c.sync_and_poll(&mut ws, &files, &snap, &mut status);
        assert_eq!(status, "other");
        assert!(c.supervised.is_empty());

        // An LSP command in an untrusted workspace says why it cannot run.
        let mut status = Status::default();
        assert!(c.on_ex(&Ex::Format, &ws, &files, bytes, &mut status));
        assert!(status.contains("untrusted"), "{status}");

        // `:trust` grants trust for the session (a second `:trust` is a no-op).
        let mut status = Status::default();
        c.grant_trust(&mut status);
        assert!(
            c.trusted.is_some() && status.contains("trusted"),
            "{status}"
        );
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
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", &crate::FakeServer::new().idle()]);
        let client = LspClient::spawn(fake, "file:///").expect("sh starts");
        c.lsp.insert("rust-analyzer".to_string(), client);
        let sync = |c: &mut LspCoordinator, ws: &mut Workspace| {
            let mut status = Status::default();
            let snap = ws.focused().doc.snapshot();
            c.sync_and_poll(ws, &files, &snap, &mut status);
            status
        };

        // Under the trusted working directory: opened to the server.
        sync(&mut c, &mut ws);
        assert!(c.lsp_docs.contains_key(&inside), "didOpen under the cwd");

        // Outside it and outside every trusted root: not opened, and the user is told once.
        ws.focus_buffer(outside);
        let status = sync(&mut c, &mut ws);
        assert!(!c.lsp_docs.contains_key(&outside), "no didOpen outside");
        assert!(status.contains("outside the trusted workspace"), "{status}");
        assert_eq!(sync(&mut c, &mut ws), "", "the notice is shown once");
        let mut status = Status::default();
        let bytes = ws.focused().doc.bytes().to_vec();
        assert!(c.on_ex(&Ex::Format, &ws, &files, &bytes, &mut status));
        assert!(status.contains("outside the trusted workspace"), "{status}");

        // Its root among the user's trusted roots: opened.
        c.set_trusted_roots(vec![other.clone()]);
        sync(&mut c, &mut ws);
        assert!(
            c.lsp_docs.contains_key(&outside),
            "didOpen once its root is trusted"
        );
    }

    /// RFC-0040 R4 (#945): the coordinator reads the buffer's kind, not only whether it has a file. A
    /// buffer that is not `Normal` is never opened to a server, even with a file entry; a `Normal` one
    /// under the trusted working directory is. A live fake server stands in for the real one.
    #[cfg(unix)]
    #[test]
    fn a_buffer_that_is_not_normal_is_not_given_to_a_server() {
        let base = crate::TestDir::new("lsp-kind");
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let normal = ws.focused_buffer();
        let term = ws.add_buffer_of(ruse_core::BufferKind::Terminal, &b"$ ls\n"[..], None);
        let mut files = Files::new();
        file_at(
            &mut files,
            normal,
            &base.join("main.rs").display().to_string(),
        );
        file_at(
            &mut files,
            term,
            &base.join("term.rs").display().to_string(),
        );
        let mut c = LspCoordinator::new(
            base.to_path_buf(),
            crate::config::trust::Trusted::test(true),
        );
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", &crate::FakeServer::new().idle()]);
        let client = LspClient::spawn(fake, "file:///").expect("sh starts");
        c.lsp.insert("rust-analyzer".to_string(), client);
        let sync = |c: &mut LspCoordinator, ws: &mut Workspace| {
            let mut status = Status::default();
            let snap = ws.focused().doc.snapshot();
            c.sync_and_poll(ws, &files, &snap, &mut status);
        };
        ws.focus_buffer(term);
        sync(&mut c, &mut ws);
        assert!(!c.lsp_docs.contains_key(&term), "no didOpen for a terminal");
        ws.focus_buffer(normal);
        sync(&mut c, &mut ws);
        assert!(
            c.lsp_docs.contains_key(&normal),
            "didOpen for a Normal buffer"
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
                load: crate::app::dispatch::next_load(),
            },
        );
    }

    /// Run `apply_pending` the way the session does after render, returning the status it left.
    fn apply(c: &mut LspCoordinator, ws: &mut Workspace, files: &mut Files) -> Status {
        let mut highlighters = Highlighters::new();
        let mut status = Status::default();
        let mut recorded = Vec::new();
        let snapshot = ws.focused().doc.bytes().to_vec();
        let repaint = c.apply_pending(
            ws,
            files,
            &mut highlighters,
            &mut crate::app::dispatch::ReadOnly::default(),
            &snapshot,
            &mut status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        assert_eq!(
            repaint,
            crate::app::repaint::Repaint::Now,
            "a reply was taken in"
        );
        status
    }

    fn origin_of(ws: &Workspace, doc: DocumentId) -> Stamped<()> {
        stamped(ws, doc, ())
    }

    /// `payload` stamped as computed against `doc` as it is now, for a request later than every one
    /// stamped before it.
    fn stamped<T>(ws: &Workspace, doc: DocumentId, payload: T) -> Stamped<T> {
        stamped_at(doc, ws.document(doc).unwrap().revision(), payload)
    }

    /// `payload` stamped as computed against `doc` at `base`, for a request later than every one stamped
    /// before it.
    fn stamped_at<T>(doc: DocumentId, base: Revision, payload: T) -> Stamped<T> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 32);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Stamped::new(doc, base, seq, payload)
    }

    /// #2446, INV-REPAINT: every reply the ingest leaves for after render asks for another pass once taken
    /// in: `apply_pending` answers `Now` for a goto, format edits, a rename or a server edit, then
    /// `Settled`; the references and code-action lists stay for the session's pickers.
    #[test]
    fn every_reply_left_for_after_render_is_deferred_until_applied() {
        use crate::app::repaint::Repaint;
        let mut ws = Workspace::new(&b"fn a() {}\n"[..]);
        let a = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let view = ws.focused_view();
        let apply = |c: &mut LspCoordinator, ws: &mut Workspace| {
            let snapshot = ws.focused().doc.bytes().to_vec();
            c.apply_pending(
                ws,
                &mut Files::new(),
                &mut Highlighters::new(),
                &mut crate::app::dispatch::ReadOnly::default(),
                &snapshot,
                &mut Status::default(),
                &mut |_, _| ExOutcome::Done,
            )
        };
        assert_eq!(apply(&mut c, &mut ws), Repaint::Settled, "nothing pending");
        for k in 0..6 {
            match k {
                0 => {
                    let goto = GotoJump {
                        view,
                        cursor: BytePos(0),
                        target: stamped(&ws, a, ("http://a/b".to_string(), 0, 0)),
                    };
                    c.goto_jump = Some(goto);
                }
                1 => c.pending_format = Some(stamped(&ws, a, Some(Vec::new()))),
                2 => {
                    c.pending_rename = Some(stamped(
                        &ws,
                        a,
                        Vec::<lsp::protocol::FileEdit>::new().into(),
                    ))
                }
                3 => c.pending_server_edits.push(ServerEdit {
                    key: "fake".into(),
                    reply_id: json!(1).into(),
                    edit: Vec::<lsp::protocol::FileEdit>::new().into(),
                    sent: None,
                }),
                4 => c.pending_refs = Some(Vec::new()),
                _ => c.pending_actions = Some(Vec::new()),
            }
            if k < 4 {
                assert_eq!(apply(&mut c, &mut ws), Repaint::Now, "result {k}");
            } else {
                assert_eq!(apply(&mut c, &mut ws), Repaint::Settled, "list {k}");
                let listed = c.take_refs().is_some() || c.take_actions().is_some();
                assert!(listed, "list {k} is left for its picker");
            }
            assert_eq!(
                apply(&mut c, &mut ws),
                Repaint::Settled,
                "result {k} applied"
            );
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
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let edit = vec![((0, 0), (0, 0), "// f\n".to_string())];

        c.pending_format = Some(stamped(&ws, a, Some(edit.clone())));
        ws.focus_buffer(b);
        assert!(c.has_edit_batch());
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"fn a() {}\n");
        assert_eq!(ws.document(b).unwrap().bytes(), b"fn b() {}\n");

        // Control: the reply applies to the buffer it was computed for while that buffer is unchanged.
        ws.focus_buffer(a);
        c.pending_format = Some(stamped(&ws, a, Some(edit)));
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
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        // The server's reply replaces `main` (bytes 3..7) — computed before the user typed.
        c.pending_format = Some(stamped(
            &ws,
            a,
            Some(vec![((0, 3), (0, 7), "start".to_string())]),
        ));
        let typed = vec![(BytePos(0), BytePos(0), "pub ".to_string())];
        assert!(ws.apply_edits(&typed, TransactionOrigin::UserInput));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("discarded"), "{status}");
        assert_eq!(ws.focused().doc.bytes(), b"pub fn main() {}\n");
    }

    /// #1927, #2418: a rename reply whose `documentChanges` entry names a version other than the one last
    /// sent for that document is declined whole (and says so), its entry at the current version included;
    /// without that entry it applies. A rename reply computed before an edit to its buffer, and a code
    /// action picked after one, are dropped whole.
    #[test]
    fn stale_document_changes_entries_and_replies_are_declined() {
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
        let mut c = LspCoordinator::new(
            root.to_path_buf(),
            crate::config::trust::Trusted::test(true),
        );
        // The versions last sent: A at 3, B at 2, each at the buffer's current revision.
        c.lsp_docs.insert(
            a,
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
                &uri_a,
                3,
                ws.document(a).unwrap().revision(),
            ),
        );
        c.lsp_docs.insert(
            b,
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
                &uri_b,
                2,
                ws.document(b).unwrap().revision(),
            ),
        );
        let target = |uri: &str, version| lsp::protocol::EditTarget {
            uri: uri.to_string(),
            version: Some(version),
        };
        let rename_x = |line_char: u32| vec![((0, line_char), (0, line_char + 1), "y".to_string())];
        let edit = vec![
            (target(&uri_a, 3), rename_x(4)),
            (target(&uri_b, 1), rename_x(4)), // B is at version 2 now: stale
        ];

        c.pending_rename = Some(stamped(&ws, a, edit.clone().into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(
            status.contains(
                "change 1 (edit b.rs) edits a document that changed since the edit was computed"
            ),
            "{status}"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        assert_eq!(
            ws.document(a).unwrap().bytes(),
            b"let x = 1;\n",
            "declined whole"
        );
        assert_eq!(ws.document(b).unwrap().bytes(), b"use x;\n");
        assert_eq!(ws.focused_buffer(), a, "the original buffer stays focused");
        // Without the stale entry, the edit applies.
        c.pending_rename = Some(stamped(&ws, a, vec![edit[0].clone()].into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status.text(), "renamed: 1 edit(s) across 1 file(s)");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n");

        // A rename reply requested before the buffer changed is dropped whole.
        let before = ws.document(a).unwrap().revision();
        let typed = vec![(BytePos(0), BytePos(0), "// \n".to_string())];
        assert!(ws.apply_edits(&typed, TransactionOrigin::UserInput));
        c.pending_rename = Some(stamped_at(a, before, edit.into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("rename discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"// \nlet y = 1;\n");

        // A code action computed before that edit is dropped when picked.
        c.actions_origin = Some(stamped_at(a, before, ()));
        let action = lsp::protocol::CodeAction {
            title: "Rename".into(),
            edit: vec![(target(&uri_a, 3), rename_x(4))].into(),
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
            &mut crate::app::dispatch::ReadOnly::default(),
            &mut status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        assert!(status.contains("code action discarded"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"// \nlet y = 1;\n");
    }

    /// RFC-0049 slice 6 (#2481, INV-ASYNC-ORDER): a picked code action is judged by the origin its list was
    /// stamped with, through `admit`. With no origin left (taken by an earlier pick from a list a newer
    /// reply replaced), it is dropped, not applied unjudged as before; a second pick with the origin of a
    /// list already judged is dropped as superseded. Two format replies taken in one pass keep the newer,
    /// whichever arrives last.
    #[test]
    fn a_reply_is_applied_only_through_the_rule() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let action = lsp::protocol::CodeAction {
            title: "Comment".into(),
            edit: vec![(
                lsp::protocol::EditTarget {
                    uri: "file:///a.rs".into(),
                    version: None,
                },
                vec![((0, 0), (0, 0), "// ".to_string())],
            )]
            .into(),
            command: None,
        };
        let pick = |c: &mut LspCoordinator, ws: &mut Workspace, files: &mut Files| {
            let (mut status, mut recorded) = (Status::default(), Vec::new());
            c.apply_code_action(
                &action,
                ws,
                files,
                &mut Highlighters::new(),
                &mut crate::app::dispatch::ReadOnly::default(),
                &mut status,
                &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
            );
            status
        };
        let status = pick(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.text(),
            crate::app::lsp_coordinator::ex_requests::UNJUDGED_CODE_ACTION
        );
        assert_eq!(
            ws.document(a).unwrap().bytes(),
            b"let x = 1;\n",
            "not applied"
        );
        // An origin admitted, then an older one at the same base: superseded (step 3, `Latest`). An action
        // with no edit and no command changes nothing either way, so only the rule tells them apart.
        let noop = lsp::protocol::CodeAction {
            title: "Nothing".into(),
            edit: Vec::<lsp::protocol::FileEdit>::new().into(),
            command: None,
        };
        let (older, newer) = (stamped(&ws, a, ()), stamped(&ws, a, ()));
        let mut pick_noop = |c: &mut LspCoordinator, origin| {
            c.actions_origin = Some(origin);
            let (mut status, mut recorded) = (Status::default(), Vec::new());
            c.apply_code_action(
                &noop,
                &mut ws,
                &mut files,
                &mut Highlighters::new(),
                &mut crate::app::dispatch::ReadOnly::default(),
                &mut status,
                &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
            );
            status
        };
        assert_eq!(pick_noop(&mut c, newer).text(), "");
        assert_eq!(
            pick_noop(&mut c, older).text(),
            "code action discarded: the buffer changed since the request"
        );
        drop(pick_noop);
        let n = c.counts("lsp.code_action");
        assert_eq!((n.current, n.stale_dropped), (1, 1));

        // Format: the newer reply is held, whichever of the two was taken last; the older is counted as
        // superseded and never applied.
        let edit = |t: &str| Some(vec![((0, 0), (0, 0), t.to_string())]);
        let (first, second) = (stamped(&ws, a, edit("1")), stamped(&ws, a, edit("2")));
        c.hold(LspKind::Format, |c| &mut c.pending_format, second, &ws);
        c.hold(LspKind::Format, |c| &mut c.pending_format, first, &ws);
        assert_eq!(c.counts("lsp.formatting").stale_dropped, 1);
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status.text(), "formatted");
        assert_eq!(ws.document(a).unwrap().bytes(), b"2let x = 1;\n");
    }

    /// Step 3 for code actions on arrival (#2481 review M4): with list 2 held, list 1, requested earlier on
    /// the same buffer state, arrives and is dropped as superseded; the picker and the origin it is judged
    /// by stay on list 2.
    #[test]
    fn an_older_code_action_list_does_not_replace_the_held_one() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        pend(&mut c, &ws, 1, LspKind::CodeAction, a);
        pend(&mut c, &ws, 2, LspKind::CodeAction, a);
        let (seq1, seq2) = (
            c.pending[&("fake".to_string(), 1)].seq,
            c.pending[&("fake".to_string(), 2)].seq,
        );
        assert!(seq1 < seq2);
        let list =
            |title: &str| json!([{"title": title, "command": {"title": title, "command": "x"}}]);
        assert_eq!(
            reply(&mut c, &ws, 2, &list("two")).text(),
            "1 code action(s)"
        );
        let late = reply(&mut c, &ws, 1, &list("one"));
        assert_eq!(late.text(), "", "the older list is not announced");
        let titles: Vec<_> = c
            .pending_actions
            .as_ref()
            .expect("list 2 is held")
            .iter()
            .map(|a| a.title.clone())
            .collect();
        assert_eq!(titles, ["two"]);
        let base = ws.document(a).unwrap().revision();
        let held = c.actions_origin.as_ref().expect("an origin is held");
        assert!(held.is_newer_than(&Stamped::new(a, base, seq1, ())));
        assert!(!held.is_newer_than(&Stamped::new(a, base, seq2, ())));
        assert_eq!(c.counts("lsp.code_action").stale_dropped, 1);
    }

    /// #1014, RFC-0048 slice 1: a code action whose edit creates, renames or deletes files is planned
    /// and declined whole when picked: a coded warning naming the failing change, no text edit, and its
    /// command is not run.
    #[test]
    fn a_file_operation_code_action_is_declined_whole() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut files = Files::new();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-1014"),
            crate::config::trust::Trusted::test(true),
        );
        let action = lsp::protocol::CodeAction {
            title: "Create module".into(),
            edit: lsp::protocol::WorkspaceEdit::Resources(vec![lsp::protocol::Change::Create {
                uri: "file:///nonexistent-ruse-1014/m.rs".into(),
                overwrite: false,
                ignore_if_exists: false,
            }]),
            command: Some(("create.it".into(), json!([]).into())),
        };
        let mut status = Status::default();
        let mut recorded = Vec::new();
        c.actions_listed_now(&ws);
        c.apply_code_action(
            &action,
            &mut ws,
            &mut files,
            &mut Highlighters::new(),
            &mut crate::app::dispatch::ReadOnly::default(),
            &mut status,
            &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
        );
        assert!(
            status.contains(
                "declined a server edit: change 0 (create m.rs) is outside the trusted workspace"
            ),
            "{status}"
        );
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_REFUSED),
            "{status}"
        );
        assert_eq!(ws.document(doc).unwrap().bytes(), b"let x = 1;\n");
        assert!(c.pending.is_empty() && c.tasks().running().count() == 0);
    }
    /// #1014, RFC-0048 slice 1: a server `workspace/applyEdit` and a rename reply that create, rename or
    /// delete files are stashed at ingest whole, then planned when applied and declined (coded
    /// `lsp.edit_refused`): the unsolicited `applyEdit` as unsolicited (R2), the rename reply, whose
    /// every check passes, naming what it would do; nothing is created and no text is edited.
    #[test]
    fn a_file_operation_edit_is_planned_then_declined_whole() {
        let dir = crate::TestDir::new("lsp-2365-stash");
        let cwd = dir.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let path_a = cwd.join("a.rs");
        std::fs::write(&path_a, "let x = 1;\n").unwrap();
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &path_a.display().to_string());
        let focus = (a, None);
        let ops = json!({"documentChanges": [
            {"kind": "create", "uri": lsp::path_to_uri(&cwd.join("m.rs"))},
            {"textDocument": {"uri": lsp::path_to_uri(&path_a), "version": null}, "edits": [
                {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                 "newText": "mod m;\n"}
            ]}
        ]});
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let polled = crate::lsp::client::Polled {
            apply_edits: vec![(json!("s1").into(), json!({ "edit": ops.clone() }).into(), 0)],
            ..Default::default()
        };
        let mut status = Status::default();
        let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
        c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
        assert!(matches!(
            c.pending_server_edits.as_slice(),
            [ServerEdit { edit: lsp::protocol::WorkspaceEdit::Resources(ch), sent: None, .. }] if ch.len() == 2
        ));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("no command you ran is pending"), "{status}");

        // A rename reply with a file operation is stashed whole, then planned.
        c.pending.insert(
            ("fake".to_string(), 5),
            Pending {
                kind: LspKind::Rename,
                doc: a,
                base: ws.document(a).unwrap().revision(),
                seq: 0,
                deadline: None,
            },
        );
        let polled = crate::lsp::client::Polled {
            responses: vec![(5, ops.into())],
            ..Default::default()
        };
        let mut status = Status::default();
        c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
        assert!(c.pending_rename.is_some(), "stashed");
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.text(),
            "declined a server edit: it creates, renames or deletes files, which ruse does not apply yet (create m.rs)"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        assert!(!cwd.join("m.rs").exists(), "nothing is created");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");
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
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let command = Some(Vec::new());
        let server_edit = |edit: Vec<lsp::protocol::FileEdit>, sent| ServerEdit {
            key: "fake".into(),
            reply_id: json!(1).into(),
            edit: edit.into(),
            sent,
        };

        // Unsolicited: declined, nothing changes.
        c.pending_server_edits
            .push(server_edit(vec![rename_x_in(&uri_a)], None));
        assert!(!c.has_edit_batch(), "a declined edit is no edit batch");
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("declined a server edit"), "{status}");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");

        // Solicited, with an out-of-root entry: declined whole (#2418), the outside file never opened.
        c.pending_server_edits.push(server_edit(
            vec![rename_x_in(&uri_a), rename_x_in(&uri_out)],
            command.clone(),
        ));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(
            status.contains("declined a server edit: change 1 (edit ")
                && status.contains("o.rs) is outside the trusted workspace"),
            "{status}"
        );
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");
        assert_eq!(files.len(), 1, "the outside file was not opened");
        assert_eq!(ws.focused_buffer(), a);

        // Solicited, inside the roots: applied.
        c.pending_server_edits
            .push(server_edit(vec![rename_x_in(&uri_a)], command));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status.text(), "applied server edit");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n");

        // The replies.
        assert_eq!(
            server_edit_reply(Err(
                crate::app::lsp_coordinator::workspace_edit::UNSOLICITED_REASON
            )),
            json!({"applied": false, "failureReason": "no user-triggered command is pending"})
        );
    }

    /// #1937, #2418: the root check covers every `WorkspaceEdit`: a rename entry for a file outside the
    /// working directory and every trusted root declines the rename whole, until that root is trusted.
    #[test]
    fn a_rename_into_a_file_outside_the_trusted_roots_is_declined_whole() {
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
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));

        c.pending_rename = Some(stamped(&ws, a, edit.clone().into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(
            status.contains("change 1 (edit ")
                && status.contains("is outside the trusted workspace"),
            "{status}"
        );
        assert_eq!(files.len(), 1, "the outside file was not opened");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n");

        // Once its root is trusted, the same edit applies whole.
        c.set_trusted_roots(vec![other.clone()]);
        c.pending_rename = Some(stamped(&ws, a, edit.into()));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status.text(), "renamed: 2 edit(s) across 2 file(s)");
        assert_eq!(files.len(), 2);
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n");
    }

    /// #1937: a server may reply to the user's `executeCommand` in the same poll as the
    /// `workspace/applyEdit` it caused (here the reply comes first). The command's window closes only after
    /// the poll, so that edit still counts as answering the user. A window that was replied to and
    /// answered by an edit, or failed by an error reply, is closed: an applyEdit in a later poll is
    /// unsolicited, and so is one with no command pending at all (#2249).
    #[test]
    fn an_edit_answers_the_user_only_while_its_command_is_pending() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let focus = (ws.focused_buffer(), None);
        let apply_edit = (
            json!("s1").into(),
            json!({"edit": {"changes": {}}}).into(),
            0,
        );
        let solicited = |c: &mut LspCoordinator, polled: crate::lsp::client::Polled| {
            let mut status = Status::default();
            let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
            c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
            let se = c
                .pending_server_edits
                .pop()
                .expect("the applyEdit is stashed");
            (se.sent.is_some(), status)
        };
        let command_pending = |c: &mut LspCoordinator| {
            let kind = LspKind::ExecuteCommand;
            c.pending.insert(
                ("fake".to_string(), 99),
                Pending {
                    kind,
                    doc: ws.focused_buffer(),
                    base: ws.focused().doc.revision(),
                    seq: 0,
                    deadline: None,
                },
            );
            c.open_solicit("fake", 99, 0, None, Some(0));
        };
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );

        // The command's reply and the edit in one poll: the edit answers the user; the command retires.
        command_pending(&mut c);
        let polled = crate::lsp::client::Polled {
            responses: vec![(99, Value::Null.into())],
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
            errors: vec![(
                99,
                json!({"code": -32603, "message": "no such command"}).into(),
            )],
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
            reply_id: json!("s2").into(),
            edit: Default::default(),
            sent: None,
        });
        let mut ws = ws;
        let status = apply(&mut c, &mut ws, &mut Files::new());
        assert!(status.contains("declined a server edit"), "{status}");
    }

    /// #2010: a command the user ran solicits a server edit only until its deadline. Before it, an
    /// applyEdit answers the user; at it, the command is retired unanswered (its task cancelled) and the
    /// user is told, with code `lsp.request_timeout`; after it, an applyEdit is declined, and a late reply
    /// (a result or an error) finds nothing pending and changes nothing. Time is given, never waited for.
    #[test]
    fn a_command_past_its_deadline_is_retired_and_solicits_no_edit() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let focus = (doc, None);
        let apply_edit = (
            json!("s1").into(),
            json!({"edit": {"changes": {}}}).into(),
            0,
        );
        let ingest = |c: &mut LspCoordinator, polled: crate::lsp::client::Polled| {
            let mut status = Status::default();
            let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
            c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
            status
        };
        let edit_solicited = |c: &mut LspCoordinator| {
            let polled = crate::lsp::client::Polled {
                apply_edits: vec![apply_edit.clone()],
                ..Default::default()
            };
            ingest(c, polled);
            c.pending_server_edits
                .pop()
                .expect("the applyEdit is stashed")
                .sent
                .is_some()
        };
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        pend(&mut c, &ws, 7, LspKind::ExecuteCommand, doc);
        let base = ws.document(doc).unwrap().revision();
        c.open_task("fake", 7, "workspace/executeCommand", doc, base);
        let deadline = c.pending[&("fake".to_string(), 7)]
            .deadline
            .expect("a command has a deadline");

        // Within the window: nothing expires, and the edit answers the user.
        let mut status = Status::default();
        c.expire(deadline - Duration::from_millis(1), &mut status);
        assert_eq!(status.text(), "");
        assert_eq!(c.pending.len(), 1);
        assert!(edit_solicited(&mut c), "within the deadline: solicited");

        // At the deadline: retired, its task cancelled, and the user told with the stable code.
        c.expire(deadline, &mut status);
        assert!(c.pending.is_empty(), "the deadline retired the command");
        assert_eq!(c.tasks.running().count(), 0);
        assert_eq!(c.tasks.ended(), (0, 1), "cancelled, not finished");
        assert_eq!(
            status.text(),
            "command timed out: no reply from fake in 120 s; a later edit from it is declined"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_TIMEOUT));
        assert_eq!(
            status.history().codes(),
            vec![Some(crate::ui::codes::LSP_REQUEST_TIMEOUT)]
        );
        c.expire(deadline + Duration::from_secs(60), &mut status);
        assert_eq!(status.history().codes().len(), 1, "reported once");

        // After it: an applyEdit is unsolicited, and declined when applied.
        let later = edit_solicited(&mut c);
        assert!(!later, "after the deadline: unsolicited");
        c.pending_server_edits.push(ServerEdit {
            key: "fake".into(),
            reply_id: json!("s2").into(),
            edit: Default::default(),
            sent: None,
        });
        let mut ws2 = Workspace::new(&b"let x = 1;\n"[..]);
        let status = apply(&mut c, &mut ws2, &mut Files::new());
        assert!(status.contains("declined a server edit"), "{status}");

        // A late reply, then a late error reply: nothing pending, nothing reported, nothing ends twice.
        let polled = crate::lsp::client::Polled {
            responses: vec![(7, Value::Null.into())],
            ..Default::default()
        };
        assert_eq!(ingest(&mut c, polled).text(), "");
        let polled = crate::lsp::client::Polled {
            errors: vec![(7, json!({"code": -32603, "message": "too late"}).into())],
            ..Default::default()
        };
        assert_eq!(ingest(&mut c, polled).text(), "", "no `command failed`");
        assert!(c.pending.is_empty());
        assert_eq!(c.tasks.ended(), (0, 1));
    }

    /// #2010: a reply and the edit it caused that reached the server's lane in time are not lost to the
    /// deadline when they are read after it (the ingest budget left them queued, or the loop was blocked):
    /// a command of a server whose lane holds messages is not expired; the edit answers the user. A
    /// command left unanswered expires in the first pass that finds the lane empty. The lane is waited for
    /// by its state (the frames queued), the deadline is given.
    #[cfg(unix)]
    #[test]
    fn a_reply_queued_in_time_is_not_expired_unread() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let files = Files::new();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-deadline"),
            crate::config::trust::Trusted::test(true),
        );
        let dir = crate::TestDir::new("lsp-2010-queued");
        // `initialize` is request 1; the commands below are 2 (answered, after its edit) and 3 (never).
        // Both frames are written once the server has read command 2, which caused them (#2526).
        let edit = r#"{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}"#;
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("workspace/executeCommand")
            .reply(edit)
            .reply(reply)
            .idle();
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", &script]);
        let mut client = LspClient::spawn(fake, "file:///").expect("sh starts");
        // It answers no `initialize`: taken as past it, so the commands are written at once (#2366).
        client.assume_ready();
        c.lsp.insert("rust-analyzer".to_string(), client);
        c.lsp_docs.insert(
            doc,
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
                "file:///nonexistent-ruse-deadline/a.rs",
                1,
                rev,
            ),
        );
        let run = |c: &mut LspCoordinator| {
            c.send(
                "rust-analyzer",
                "workspace/executeCommand",
                json!({}).into(),
                LspKind::ExecuteCommand,
                doc,
            )
        };
        assert_eq!(run(&mut c), Some(2));
        assert_eq!(run(&mut c), Some(3));
        let key = |rid| ("rust-analyzer".to_string(), rid);
        let deadline = c.pending[&key(3)].deadline.expect("`send` sets a deadline");
        let past = deadline + Duration::from_secs(1);

        // Both frames queued (the reader thread's event), none read yet.
        let both = edit.len() + reply.len();
        let until = Instant::now() + HANG_GUARD;
        while c.queued("rust-analyzer").map(|q| q.0) != Some(both) {
            assert!(Instant::now() < until, "the frames never queued");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Past the deadline with the lane holding messages: nothing expires.
        let mut status = Status::default();
        c.expire(past, &mut status);
        assert_eq!(c.pending.len(), 2, "{status}");
        assert_eq!(status.text(), "");

        // The pass reads them: the edit answers the user, the reply retires command 2.
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(&ws, &files, &snap, Instant::now(), &mut status, &mut sched);
        while c.take_one(&ws, "rust-analyzer", &mut pass, &mut status) == crate::sched::Step::Fed {}
        c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
        let solicited: Vec<bool> = c
            .pending_server_edits
            .iter()
            .map(|e| e.sent.is_some())
            .collect();
        assert_eq!(
            solicited,
            [true],
            "the edit read after the deadline still counts"
        );
        assert!(!c.pending.contains_key(&key(2)), "its reply retired it");
        assert_eq!(status.text(), "");

        // The lane is empty now: the unanswered command expires.
        c.expire(past, &mut status);
        assert!(c.pending.is_empty());
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_TIMEOUT));
    }

    /// #2249: a command's window outlives its reply for the rest of the pass. An edit the server sends
    /// after its reply in the same pass (a later poll) still answers the user, as does one sent before the
    /// reply; the window closes once the reply has come and an edit was taken in, so a further edit is
    /// unsolicited. An error reply closes it. A reply with no edit keeps it only until the next pass start
    /// that finds the lane empty (`expire`, any time: no server here, so the lane is empty), silently.
    #[test]
    fn a_command_window_outlives_its_reply_for_its_pass() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let focus = (doc, None);
        let poll = |c: &mut LspCoordinator, polled: crate::lsp::client::Polled| {
            let mut status = Status::default();
            let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
            c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
            status
        };
        let replied = |rid| crate::lsp::client::Polled {
            responses: vec![(rid, Value::Null.into())],
            ..Default::default()
        };
        let solicited = |c: &mut LspCoordinator| {
            let polled = crate::lsp::client::Polled {
                apply_edits: vec![(
                    json!("s").into(),
                    json!({"edit": {"changes": {}}}).into(),
                    0,
                )],
                ..Default::default()
            };
            poll(c, polled);
            let se = c
                .pending_server_edits
                .pop()
                .expect("the applyEdit is stashed");
            se.sent.is_some()
        };
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );

        // The reply in one poll, the edit in a later one: the edit answers the command.
        pend(&mut c, &ws, 7, LspKind::ExecuteCommand, doc);
        poll(&mut c, replied(7));
        assert!(c.pending.is_empty(), "the reply retired the request");
        assert_eq!(c.solicits.len(), 1, "its window stays open for the edit");
        assert!(solicited(&mut c));
        assert!(c.solicits.is_empty(), "replied and answered: closed");
        assert!(!solicited(&mut c), "a further edit is unsolicited");

        // The other order: the edit first (the window stays for the reply), then the reply closes it.
        pend(&mut c, &ws, 8, LspKind::ExecuteCommand, doc);
        assert!(solicited(&mut c));
        assert_eq!(c.solicits.len(), 1, "no reply yet: open");
        assert!(solicited(&mut c), "a second edit before the reply");
        poll(&mut c, replied(8));
        assert!(c.solicits.is_empty(), "the reply after an edit closes it");
        assert!(!solicited(&mut c));

        // An error reply closes the window: a later edit is unsolicited.
        pend(&mut c, &ws, 9, LspKind::ExecuteCommand, doc);
        let polled = crate::lsp::client::Polled {
            errors: vec![(
                9,
                json!({"code": -32603, "message": "no such command"}).into(),
            )],
            ..Default::default()
        };
        assert!(poll(&mut c, polled).text().contains("command failed"));
        assert!(
            c.solicits.is_empty(),
            "a failed command solicits nothing more"
        );
        assert!(!solicited(&mut c));

        // A reply with no edit: closed at the next pass start that finds the lane empty, long before the
        // deadline, without a report.
        pend(&mut c, &ws, 10, LspKind::ExecuteCommand, doc);
        poll(&mut c, replied(10));
        assert_eq!(c.solicits.len(), 1, "open for the rest of the pass");
        let mut status = Status::default();
        c.expire(Instant::now(), &mut status);
        assert!(c.solicits.is_empty(), "the next pass start closed it");
        assert_eq!(status.text(), "", "nothing is reported");
        assert!(!solicited(&mut c), "a later edit is unsolicited");

        // A command never replied to keeps its window until its deadline.
        pend(&mut c, &ws, 11, LspKind::ExecuteCommand, doc);
        let deadline = c.pending[&("fake".to_string(), 11)]
            .deadline
            .expect("a command has a deadline");
        c.expire(deadline - Duration::from_millis(1), &mut status);
        assert_eq!(c.solicits.len(), 1, "unreplied, before the deadline: open");
        c.expire(deadline, &mut status);
        assert!(c.solicits.is_empty(), "the deadline closed it");
    }

    /// #2249, #2256: with two commands open on one server, an edit answers the oldest one not yet replied
    /// to: command A was replied to with no edit, command B sends its edit before its reply, and that
    /// edit carries the versions B was sent against, not A's. A's window closes at the next pass start.
    #[test]
    fn an_edit_answers_the_unreplied_command_before_a_replied_one() {
        let ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let key = "rust-analyzer";
        let path = PathBuf::from("/nonexistent-ruse-2249/a.rs");
        let rev = ws.focused().doc.revision();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-2249"),
            crate::config::trust::Trusted::test(true),
        );
        let mut d =
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(&lsp::path_to_uri(&path), 1, rev);
        d.server = key;
        c.lsp_docs.insert(doc, d);
        c.open_solicit(key, 1, 1, None, Some(0));
        c.lsp_docs.get_mut(&doc).unwrap().version = 2;
        c.open_solicit(key, 2, 2, None, Some(0));
        let poll = |c: &mut LspCoordinator, polled: crate::lsp::client::Polled| {
            let mut status = Status::default();
            let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
            c.ingest(&ws, key, polled, (doc, None), &mut status, &mut drained);
        };
        // A's reply, then B's edit, in one pass.
        let polled = crate::lsp::client::Polled {
            responses: vec![(1, Value::Null.into())],
            ..Default::default()
        };
        poll(&mut c, polled);
        let polled = crate::lsp::client::Polled {
            apply_edits: vec![(
                json!("s").into(),
                json!({"edit": {"changes": {}}}).into(),
                0,
            )],
            ..Default::default()
        };
        poll(&mut c, polled);
        let se = c.pending_server_edits.pop().expect("stashed");
        assert_eq!(se.sent, Some(vec![(path.clone(), 2)]), "B's versions");
        let polled = crate::lsp::client::Polled {
            responses: vec![(2, Value::Null.into())],
            ..Default::default()
        };
        poll(&mut c, polled);
        let open: Vec<i64> = c.solicits.keys().map(|(_, rid)| *rid).collect();
        assert_eq!(open, [1], "B is closed; A waits for the pass start");
        c.expire(Instant::now(), &mut Status::default());
        assert!(c.solicits.is_empty());
    }

    /// #2249: a retired server's windows close, even one with no request pending (`fail_requests` used
    /// to return before it closed them), so a later edit from the degraded server is unsolicited.
    #[cfg(unix)]
    #[test]
    fn a_retired_server_leaves_no_window() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-2249"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        fake_server(
            &mut c,
            &mut sched,
            &crate::FakeServer::new().idle(),
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        // A window with no pending request and no deadline: only the retire can close it.
        c.open_solicit(key, 50, 1, None, Some(0));
        assert!(c.pending.is_empty());
        c.lsp.get_mut(key).unwrap().degrade_for_test();
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        assert!(c.solicits.is_empty(), "the retire closed the window");
        let polled = crate::lsp::client::Polled {
            apply_edits: vec![(
                json!("s").into(),
                json!({"edit": {"changes": {}}}).into(),
                0,
            )],
            ..Default::default()
        };
        let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
        c.ingest(&ws, key, polled, (doc, None), &mut status, &mut drained);
        let se = c.pending_server_edits.pop().expect("stashed");
        assert_eq!(se.sent, None, "unsolicited");
    }

    /// #2256: a solicited edit's entries are judged each by its own file. A versioned entry at the
    /// version last sent applies on a buffer that moved (and was synced) after the command; an entry that
    /// names no version for that buffer is given the version the server had when the command was sent,
    /// which no longer matches, so the edit is declined whole; an unversioned entry for a file the server
    /// did not have open is not judged.
    #[test]
    fn each_unversioned_entry_is_judged_by_its_own_file() {
        let base = crate::TestDir::new("lsp-2256-per-file");
        let cwd = base.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let path = cwd.join("a.rs");
        let uri = lsp::path_to_uri(&path);
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &path.display().to_string());
        let key = "rust-analyzer";
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let mut d = crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
            &uri,
            1,
            ws.document(a).unwrap().revision(),
        );
        d.server = key;
        c.lsp_docs.insert(a, d);
        c.open_solicit(key, 1, 1, None, Some(0));
        let sent = c.solicits[&(key.to_string(), 1)].sent.clone();
        assert_eq!(sent, [(path.clone(), 1)]);
        // The user types after the command; the change is synced as version 2.
        age(&mut ws, a, Freshness::Behind);
        let now = ws.document(a).unwrap().revision();
        let doc = c.lsp_docs.get_mut(&a).unwrap();
        (doc.version, doc.text_since, doc.rev) = (2, 2, now);
        let entry = |version| {
            let (mut target, edits) = rename_x_in(&uri);
            target.version = version;
            (target, edits)
        };
        let other = rename_x_in(&lsp::path_to_uri(&cwd.join("b.rs")));
        let judged = |c: &LspCoordinator, ws: &Workspace, edit: &[lsp::protocol::FileEdit]| {
            crate::app::lsp_coordinator::workspace_edit::unversioned_fresh(
                edit,
                &sent,
                &c.edit_scope(),
                ws,
            )
        };
        assert_eq!(judged(&c, &ws, &[entry(Some(2))]), None, "versioned");
        assert_eq!(
            judged(&c, &ws, std::slice::from_ref(&other)),
            None,
            "not open: unjudged"
        );
        assert_eq!(judged(&c, &ws, &[entry(None)]), Some(false));
        assert_eq!(judged(&c, &ws, &[entry(Some(0))]), Some(false));
        assert_eq!(judged(&c, &ws, &[entry(Some(2)), entry(None)]), Some(false));
        // An entry with no edits changes nothing and is not judged (#2418: it keeps its index now).
        let (empty, _) = entry(None);
        assert_eq!(judged(&c, &ws, &[(empty, Vec::new())]), None);

        let server_edit = |edit: Vec<lsp::protocol::FileEdit>| ServerEdit {
            key: key.into(),
            reply_id: json!(1).into(),
            edit: edit.into(),
            sent: Some(sent.clone()),
        };
        // Unversioned on the moved buffer: declined whole, coded.
        c.pending_server_edits.push(server_edit(vec![entry(None)]));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(
            status.code(),
            Some(crate::ui::codes::LSP_EDIT_STALE),
            "{status}"
        );
        assert_eq!(ws.document(a).unwrap().bytes(), b"let x = 1;\n// x\n");
        // Versioned at the version last sent: applies, though the buffer moved after the command.
        c.pending_server_edits
            .push(server_edit(vec![entry(Some(2))]));
        let status = apply(&mut c, &mut ws, &mut files);
        assert_eq!(status.text(), "applied server edit");
        assert_eq!(ws.document(a).unwrap().bytes(), b"let y = 1;\n// x\n");
        assert_eq!(
            c.counts("lsp.execute_command"),
            FreshnessCounts {
                stale_dropped: 1,
                ..FreshnessCounts::default()
            }
        );
    }

    /// #2249, #2256, end to end with a fake server that sends the command's reply and THEN an unversioned
    /// `workspace/applyEdit`: the first pass takes only the reply (as the ingest budget may end a pass
    /// there), the second the edit, which still answers the command. On a buffer unchanged since the
    /// command was sent it applies and the server is told `applied: true`; on one the user edited since,
    /// it is declined whole (D-080 `Exact`), the user is told (code `lsp.edit_stale`) and the server gets
    /// `applied: false` with a `failureReason`. The fake server logs what it reads; the test waits on that
    /// log's content, bounded only by the hang guard.
    #[cfg(unix)]
    #[test]
    fn a_split_unversioned_edit_applies_only_on_the_unchanged_buffer() {
        for edited in [false, true] {
            let (status, bytes, log) = split_reply_and_edit(edited);
            if edited {
                assert_eq!(
                    status.code(),
                    Some(crate::ui::codes::LSP_EDIT_STALE),
                    "{status}"
                );
                assert!(
                    status.text().contains("changed since the command"),
                    "{status}"
                );
                assert_eq!(bytes, b"let x = 1;\n// x\n", "the edit was not applied");
                assert!(
                    log.contains(r#""id":"s1","jsonrpc":"2.0","result":{"applied":false,"failureReason":"an entry names no version"#),
                    "{log}"
                );
            } else {
                assert_eq!(status.text(), "applied server edit");
                assert_eq!(bytes, b"let y = 1;\n");
                assert!(
                    log.contains(r#""id":"s1","jsonrpc":"2.0","result":{"applied":true}"#),
                    "{log}"
                );
            }
        }
    }

    /// Run a case of `a_split_unversioned_edit_applies_only_on_the_unchanged_buffer`: the status
    /// `apply_pending` left, the buffer's bytes, and what the fake server read.
    #[cfg(unix)]
    fn split_reply_and_edit(edited: bool) -> (Status, Vec<u8>, String) {
        let dir = crate::TestDir::new("lsp-2249-split");
        let cwd = dir.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        // The file is never written: the edit finds its buffer by path (#848).
        let path = cwd.join("a.rs");
        let uri = lsp::path_to_uri(&path);
        let log = dir.join("in.log");
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, doc, &path.display().to_string());
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // `initialize` is request 1, the command 2: its reply, then the edit it caused.
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
        let range = r#"{"start":{"line":0,"character":4},"end":{"line":0,"character":5}}"#;
        let edit = format!(
            r#"{{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{{"edit":{{"changes":{{"{uri}":[{{"range":{range},"newText":"y"}}]}}}}}}}}"#
        );
        // dash's `printf` (Linux CI) and macOS's both take `%s` arguments verbatim. Both frames are written
        // once the server has read the command, which caused them (#2526).
        let script = crate::FakeServer::logging(log.display())
            .after("workspace/executeCommand")
            .reply(reply)
            .reply(&edit)
            .idle();
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        // It answers no `initialize`: taken as past it, so the command is written at once (#2366).
        c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
        let generation = c.lsp["rust-analyzer"].generation();
        let entry = c.lsp_docs.get_mut(&doc).unwrap();
        (entry.uri, entry.client_gen) = (uri, generation);
        let key = "rust-analyzer";
        let command = c.send(
            key,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2));
        if edited {
            // The user types after running the command; the server computed its edit before that.
            age(&mut ws, doc, Freshness::Behind);
        }
        // Both frames in the lane (the reader thread's event), none read yet.
        let both = reply.len() + edit.len();
        let begun = Instant::now();
        while c.queued(key).map(|q| q.0) != Some(both) {
            assert!(begun.elapsed() < HANG_GUARD, "the frames never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut status = Status::default();
        let none = Files::new();
        let snap = ws.focused().doc.snapshot();
        // The first pass ends after the reply.
        let mut pass = c.begin_pass(&ws, &none, &snap, Instant::now(), &mut status, &mut sched);
        let step = c.take_one(&ws, key, &mut pass, &mut status);
        assert_eq!(step, crate::sched::Step::Fed);
        c.end_pass(&mut ws, &none, &snap, pass, &mut status, &mut sched);
        assert!(c.pending.is_empty(), "the reply retired the command");
        assert!(
            c.pending_server_edits.is_empty(),
            "the edit is still queued"
        );
        // The next pass takes the edit.
        let mut pass = c.begin_pass(&ws, &none, &snap, Instant::now(), &mut status, &mut sched);
        while c.take_one(&ws, key, &mut pass, &mut status) == crate::sched::Step::Fed {}
        c.end_pass(&mut ws, &none, &snap, pass, &mut status, &mut sched);
        assert_eq!(c.pending_server_edits.len(), 1);
        assert!(
            c.pending_server_edits[0].sent.is_some(),
            "it answers the command"
        );
        assert!(c.solicits.is_empty(), "replied and answered: closed");
        let status = apply(&mut c, &mut ws, &mut files);
        // The reply to the edit reaches the server's log.
        let begun = Instant::now();
        let read = loop {
            let read = std::fs::read_to_string(&log).unwrap_or_default();
            if read.contains(r#""id":"s1""#) {
                break read;
            }
            assert!(
                begun.elapsed() < HANG_GUARD,
                "the reply never reached the server"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        (status, ws.document(doc).unwrap().bytes().to_vec(), read)
    }

    /// #2432, #2526: a command's window counts from when the command is written to the server, not from
    /// when it is queued. A command sent before `initialize` is answered is held (#2366) and written only
    /// when the answer comes; an edit the server wrote before that, right behind its `initialize` result,
    /// was written before the server could read the command, so it does not answer it.
    #[cfg(unix)]
    #[test]
    fn an_edit_written_before_a_held_command_is_written_is_unsolicited() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let dir = crate::TestDir::new("lsp-2526-held");
        let cue = dir.join("cue");
        // Once cued: the `initialize` result, then an edit, both before the server read anything else.
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let edit = r#"{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .after_file(cue.display())
            .reply(init)
            .notify(edit)
            .idle();
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        let command = c.send(
            key,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2), "held behind `initialize`");
        std::fs::write(&cue, b"").unwrap();
        let both = init.len() + edit.len();
        let begun = Instant::now();
        while c.queued(key).map(|q| q.0) != Some(both) {
            assert!(begun.elapsed() < HANG_GUARD, "the frames never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        let se = c.pending_server_edits.pop().expect("the edit is stashed");
        assert_eq!(se.sent, None, "written before the command was: unsolicited");
    }

    /// #2526: a command never written to the server answers no edit. Held behind an `initialize` the server
    /// never answers, the command is never written, so an edit the server sends meanwhile is unsolicited.
    #[cfg(unix)]
    #[test]
    fn an_edit_while_the_command_is_never_written_is_unsolicited() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let dir = crate::TestDir::new("lsp-2526-unwritten");
        let cue = dir.join("cue");
        let edit = r#"{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}"#;
        let script = crate::FakeServer::new()
            .after_file(cue.display())
            .notify(edit)
            .idle();
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        let command = c.send(
            key,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2), "held: `initialize` is never answered");
        std::fs::write(&cue, b"").unwrap();
        let begun = Instant::now();
        while c.queued(key).map(|q| q.0) != Some(edit.len()) {
            assert!(begun.elapsed() < HANG_GUARD, "the edit never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        assert_eq!(c.solicits.len(), 1, "the command's window is open");
        let se = c.pending_server_edits.pop().expect("the edit is stashed");
        assert_eq!(se.sent, None, "the command was never written: unsolicited");
    }

    /// #2526: a stamp belongs to the client's request, never to its reply to a server request with the
    /// same id (the two directions number their requests apart). The server asks the client something
    /// (`window/showMessageRequest`, id 2) before it answers `initialize`, while command 2 is held; once
    /// it has read the client's reply, it sends the `initialize` result and an edit, both before it can
    /// read the command. The reply does not take the command's stamp: the edit is unsolicited.
    #[cfg(unix)]
    #[test]
    fn a_reply_to_a_server_request_does_not_take_a_commands_stamp() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let dir = crate::TestDir::new("lsp-2526-reply-id");
        let log = dir.join("in.log");
        let cue = dir.join("cue");
        let ask = r#"{"jsonrpc":"2.0","id":2,"method":"window/showMessageRequest","params":{"type":3,"message":"?"}}"#;
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let edit = r#"{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}"#;
        // The client's reply to `ask`, as serde_json writes it (keys sorted).
        let reply = r#""id":2,"jsonrpc":"2.0","result""#;
        let script = crate::FakeServer::logging(log.display())
            .after_file(cue.display())
            .notify(ask)
            .after_text(reply)
            .reply(init)
            .notify(edit)
            .idle();
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        let command = c.send(
            key,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!(command, Some(2), "held behind `initialize`, as id 2");
        std::fs::write(&cue, b"").unwrap();
        let wait = |c: &LspCoordinator, bytes: usize, what: &str| {
            let begun = Instant::now();
            while c.queued(key).map(|q| q.0) != Some(bytes) {
                assert!(begun.elapsed() < HANG_GUARD, "{what} never queued");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait(&c, ask.len(), "the server's request");
        // A pass takes the server's request and replies to it.
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        // The server read the reply and sent the rest; the next pass takes it.
        wait(&c, init.len() + edit.len(), "the result and the edit");
        pass(&mut c, &mut ws, &mut sched, &mut status);
        let se = c.pending_server_edits.pop().expect("the edit is stashed");
        assert_eq!(se.sent, None, "written before the command was: unsolicited");
    }

    /// #2432: a server edit is judged by the command that solicited it, not by the newest window. Command A
    /// is replied to and its edit, written right behind the reply, is still queued when the pass ends; the
    /// user then edits and runs command B. In the next pass A's edit is taken in: it arrived before B was
    /// sent, so it answers A and carries the version A was sent against, and B's window stays open for its
    /// own edit.
    #[cfg(unix)]
    #[test]
    fn a_late_edit_answers_its_own_command_not_a_newer_one() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let dir = crate::TestDir::new("lsp-2432-late");
        // `initialize` is request 1, command A 2: A's reply, then the edit A caused, written once the
        // server has read A (#2526).
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":null}"#;
        let edit = r#"{"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{"changes":{}}}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("workspace/executeCommand")
            .reply(reply)
            .reply(edit)
            .idle();
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        c.lsp.get_mut(key).unwrap().assume_ready();
        let path = PathBuf::from("/nonexistent-ruse-exit/a.rs");
        let command = |c: &mut LspCoordinator| {
            c.send(
                key,
                "workspace/executeCommand",
                json!({}).into(),
                LspKind::ExecuteCommand,
                doc,
            )
        };
        assert_eq!(command(&mut c), Some(2), "A, sent at version 1");
        // Both frames in the lane (the reader thread's event), none read yet.
        let both = reply.len() + edit.len();
        let begun = Instant::now();
        while c.queued(key).map(|q| q.0) != Some(both) {
            assert!(begun.elapsed() < HANG_GUARD, "the frames never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut status = Status::default();
        let none = Files::new();
        let snap = ws.focused().doc.snapshot();
        // The pass ends after A's reply: A's window stays open, its edit still queued.
        let mut pass = c.begin_pass(&ws, &none, &snap, Instant::now(), &mut status, &mut sched);
        assert_eq!(
            c.take_one(&ws, key, &mut pass, &mut status),
            crate::sched::Step::Fed
        );
        c.end_pass(&mut ws, &none, &snap, pass, &mut status, &mut sched);
        assert!(
            c.pending_server_edits.is_empty(),
            "the edit is still queued"
        );
        // The user's edit reached the server as version 2; then command B.
        c.lsp_docs.get_mut(&doc).unwrap().version = 2;
        assert_eq!(command(&mut c), Some(3), "B, sent at version 2");
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(&ws, &none, &snap, Instant::now(), &mut status, &mut sched);
        while c.take_one(&ws, key, &mut pass, &mut status) == crate::sched::Step::Fed {}
        c.end_pass(&mut ws, &none, &snap, pass, &mut status, &mut sched);
        let se = c.pending_server_edits.pop().expect("the edit is stashed");
        assert_eq!(se.sent, Some(vec![(path, 1)]), "A's versions, not B's");
        let open: Vec<i64> = c.solicits.keys().map(|(_, rid)| *rid).collect();
        assert_eq!(
            open,
            [3],
            "A answered and closed; B still waits for its edit"
        );
    }

    /// #2010: the pass expires a command due before it takes the commands that solicit an edit, and the
    /// loop's timer wakes it for the deadline while nothing else would.
    #[test]
    fn the_pass_expires_a_due_command_and_the_loop_wakes_for_it() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        assert_eq!(
            c.wake_ms(Instant::now()),
            None,
            "nothing pending, no server: no timer"
        );

        pend(&mut c, &ws, 7, LspKind::ExecuteCommand, doc);
        let ms = c.wake_ms(Instant::now()).expect("a timer for the deadline");
        assert!((1..=120_000).contains(&ms), "{ms}");
        // A hover's timer is the nearer one (#2362).
        pend(&mut c, &ws, 8, LspKind::Hover, doc);
        let ms = c
            .wake_ms(Instant::now())
            .expect("a timer for the deadlines");
        assert!((1..=10_000).contains(&ms), "{ms}");
        // The pass below runs on the wall clock: the hover's deadline goes past any stall before it, so
        // only the command's explicit one is due (#2297).
        c.pending
            .get_mut(&("fake".to_string(), 8))
            .unwrap()
            .deadline = Some(Instant::now() + 2 * HANG_GUARD);

        // Already due when the pass begins: the pass retires it.
        c.pending
            .get_mut(&("fake".to_string(), 7))
            .unwrap()
            .deadline = Some(Instant::now());
        let mut status = Status::default();
        let snap = ws.focused().doc.snapshot();
        c.sync_and_poll(&mut ws, &Files::new(), &snap, &mut status);
        assert!(!c.pending.contains_key(&("fake".to_string(), 7)));
        assert!(
            c.pending.contains_key(&("fake".to_string(), 8)),
            "hover waits for its own deadline"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_TIMEOUT));
    }

    fn env_report(received: &[&str]) -> crate::platform::child::env::EnvReport {
        crate::platform::child::env::EnvReport {
            received: received.iter().map(|s| (*s).to_string()).collect(),
            held_back: Vec::new(),
        }
    }

    /// D-077: the credential notice is shown once a session, for the first server that receives such
    /// names, and never once the user has set `lsp.env.drop` / `lsp.env.pass`.
    #[test]
    fn the_credential_notice_is_shown_once_and_not_after_the_user_decides() {
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-env"),
            crate::config::trust::Trusted::test(true),
        );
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

        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-env"),
            crate::config::trust::Trusted::test(true),
        );
        c.set_env_policy(crate::platform::child::env::EnvPolicy::default(), true);
        let mut status = Status::default();
        c.note_env("rust", env_report(&["GITHUB_TOKEN"]), &mut status);
        assert_eq!(status.text(), "", "acknowledged");
        assert!(c.env_health().1);
    }

    /// Record request `rid` of `kind` about `doc` at its current revision, as `send` does (no server).
    pub(super) fn pend(
        c: &mut LspCoordinator,
        ws: &Workspace,
        rid: i64,
        kind: LspKind,
        doc: DocumentId,
    ) {
        c.seq += 1;
        let (base, seq) = (ws.document(doc).unwrap().revision(), c.seq);
        let deadline = kind.deadline().map(|d| Instant::now() + d);
        let pending = Pending {
            kind,
            doc,
            base,
            seq,
            deadline,
        };
        c.pending.insert(("fake".to_string(), rid), pending);
        if matches!(kind, LspKind::ExecuteCommand) {
            c.open_solicit("fake", rid, seq, deadline, Some(0));
        }
    }

    /// Take in `result` as the fake server's reply to request `rid`, as one poll; the status it left.
    fn reply(c: &mut LspCoordinator, ws: &Workspace, rid: i64, result: &Value) -> Status {
        let mut status = Status::default();
        let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
        let polled = crate::lsp::client::Polled {
            responses: vec![(rid, result.clone().into())],
            ..Default::default()
        };
        let focus = (ws.focused_buffer(), None);
        c.ingest(ws, "fake", polled, focus, &mut status, &mut drained);
        status
    }

    /// Bring a reply about `doc` to `to`: edit `doc` past its request (`Behind`, at its end, so the
    /// cursor stays) or close it (`Gone`).
    fn age(ws: &mut Workspace, doc: DocumentId, to: Freshness) {
        match to {
            Freshness::Current => {}
            Freshness::Behind => {
                let end = BytePos(ws.document(doc).unwrap().bytes().len());
                let edit = [(end, end, "// x\n".to_string())];
                assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
            }
            Freshness::Gone => {
                let other = ws.add_buffer(&b"other\n"[..], None);
                assert!(ws.focus_buffer(other));
                assert!(ws.remove_buffer(doc));
            }
        }
    }

    /// `(current, shown_behind, stale_dropped)` of a consumer's counts.
    fn tally(c: &LspCoordinator, consumer: &str) -> (u64, u64, u64) {
        let n = c.counts(consumer);
        (n.current, n.shown_behind, n.stale_dropped)
    }

    /// D-080 (RFC-0039 R2): hover is `Show`, applied at `Current` and `Behind` and dropped once its buffer
    /// is gone; references are `Exact`, applied only at `Current`, and a dropped reply says so. Every
    /// outcome is counted per consumer.
    #[test]
    fn hover_shows_behind_and_references_need_the_requested_text() {
        let hover = json!({"contents": "fn main()"});
        let at = json!({"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}});
        let refs = json!([{"uri": "file:///a.rs", "range": at}]);
        for (to, shown, listed) in [
            (Freshness::Current, true, true),
            (Freshness::Behind, true, false),
            (Freshness::Gone, false, false),
        ] {
            let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
            let a = ws.focused_buffer();
            let mut c = LspCoordinator::new(
                PathBuf::from("/"),
                crate::config::trust::Trusted::test(true),
            );
            pend(&mut c, &ws, 1, LspKind::Hover, a);
            pend(&mut c, &ws, 2, LspKind::References, a);
            age(&mut ws, a, to);
            reply(&mut c, &ws, 1, &hover);
            assert_eq!(c.hover_panel.is_some(), shown, "hover at {to:?}");
            let status = reply(&mut c, &ws, 2, &refs);
            assert_eq!(c.take_refs().is_some(), listed, "references at {to:?}");
            assert_eq!(
                status.text().contains("references discarded"),
                !listed,
                "{to:?}: {}",
                status.text()
            );
            let (hover_n, refs_n) = match to {
                Freshness::Current => ((1, 0, 0), (1, 0, 0)),
                Freshness::Behind => ((0, 1, 0), (0, 0, 1)),
                Freshness::Gone => ((0, 0, 1), (0, 0, 1)),
            };
            assert_eq!(tally(&c, "lsp.hover"), hover_n, "{to:?}");
            assert_eq!(tally(&c, "lsp.references"), refs_n, "{to:?}");
        }
    }

    /// D-080 step 3: replies of one kind arriving out of order — the later request's reply is kept, and the
    /// earlier one, arriving after it, is dropped as superseded rather than overwriting it.
    #[test]
    fn an_older_reply_arriving_later_is_dropped() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let a = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        pend(&mut c, &ws, 1, LspKind::Hover, a);
        age(&mut ws, a, Freshness::Behind);
        pend(&mut c, &ws, 2, LspKind::Hover, a);
        reply(&mut c, &ws, 2, &json!({"contents": "newer"}));
        reply(&mut c, &ws, 1, &json!({"contents": "older"}));
        assert_eq!(c.hover_panel, Some(vec!["newer".to_string()]));
        assert_eq!(tally(&c, "lsp.hover"), (1, 0, 1));
    }

    /// D-080: the edit-bearing and completion replies are `Exact`; besides `Behind` (the tests above for
    /// each kind), a reply whose buffer was closed is dropped too.
    #[test]
    fn replies_for_a_closed_buffer_are_dropped() {
        let mut ws = Workspace::new(&b"let x = 1;\n"[..]);
        let a = ws.focused_buffer();
        let mut files = Files::new();
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let rename = vec![rename_x_in("file:///a.rs")];
        let format = stamped(&ws, a, Some(vec![((0, 0), (0, 0), "x".to_string())]));
        let rename = stamped(&ws, a, rename.into());
        c.actions_origin = Some(origin_of(&ws, a));
        age(&mut ws, a, Freshness::Gone);
        c.pending_format = Some(format);
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("formatting discarded"), "{status}");
        c.pending_rename = Some(rename);
        let status = apply(&mut c, &mut ws, &mut files);
        assert!(status.contains("rename discarded"), "{status}");
        let action = lsp::protocol::CodeAction {
            title: "Rename".into(),
            edit: vec![rename_x_in("file:///a.rs")].into(),
            command: None,
        };
        let mut status = Status::default();
        let mut recorded = Vec::new();
        c.apply_code_action(
            &action,
            &mut ws,
            &mut files,
            &mut Highlighters::new(),
            &mut crate::app::dispatch::ReadOnly::default(),
            &mut status,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        assert!(status.text().contains("code action discarded"));
        assert_eq!(ws.buffers().len(), 1, "no file was opened");

        c.completion_req = Some(1);
        c.completion_doc = Some(a);
        let items = json!({"items": [{"label": "width"}]});
        c.ingest_completion(1, Freshness::Gone, items.clone().into(), 2, b"wi", Some(a));
        assert!(c.completion.is_none());
        c.completion = Some(menu(&["HashMap"], 0));
        c.resolve_req = Some(2);
        c.ingest_resolve_at(
            2,
            Freshness::Gone,
            0,
            &json!({"detail": "struct HashMap"}).into(),
        );
        assert_eq!(c.completion.as_ref().unwrap().item(0).unwrap().detail, None);
        for consumer in ["lsp.formatting", "lsp.rename", "lsp.code_action"] {
            assert_eq!(tally(&c, consumer), (0, 0, 1), "{consumer}");
        }
        assert_eq!(tally(&c, "lsp.completion"), (0, 0, 1));
        assert_eq!(tally(&c, "lsp.resolve"), (0, 0, 1));
    }

    /// D-080, #948: a goto reply jumps only while its buffer is unchanged and the View it was requested
    /// from is still live, focused and with its cursor at the requested byte. A cursor motion, a switch to
    /// another window (`:split` focuses the new one, as `C-w w` would) or the requesting View's retirement,
    /// all with no edit, drop it silently; an edit while the View waits drops it with a warning (as a
    /// dropped format, rename or references reply); with nothing moved it jumps.
    #[test]
    fn goto_jumps_only_from_where_it_was_requested() {
        let dir = crate::TestDir::new("lsp-goto-guard");
        let path = dir.join("a.rs");
        let text = "fn main() {}\nfn other() {}\n";
        std::fs::write(&path, text).unwrap();
        let start = json!({"line": 1, "character": 3});
        let def = json!({"uri": lsp::path_to_uri(&path), "range": {"start": start, "end": start}});
        let target = "fn main() {}\n".len() + 3;
        // Request from the focused View after `before`, change the workspace with `after`, then take the
        // reply in and apply it after render: the focused cursor and the definition counts.
        let run = |before: fn(&mut Workspace), after: fn(&mut Workspace)| {
            let mut ws = Workspace::new(text.as_bytes());
            let a = ws.focused_buffer();
            let mut files = Files::new();
            file_at(&mut files, a, &path.display().to_string());
            let mut c =
                LspCoordinator::new(dir.to_path_buf(), crate::config::trust::Trusted::test(true));
            before(&mut ws);
            let kind = LspKind::Goto {
                view: ws.focused_view(),
                cursor: ws.focused().view.cursor(),
            };
            pend(&mut c, &ws, 1, kind, a);
            after(&mut ws);
            reply(&mut c, &ws, 1, &def);
            let status = apply(&mut c, &mut ws, &mut files);
            let warned = status.text().to_string();
            (
                ws.focused().view.cursor().0,
                tally(&c, "lsp.definition"),
                warned,
            )
        };
        let silent = String::new;
        let stale = || crate::app::lsp_coordinator::deferred::STALE_GOTO.to_string();
        let nothing: fn(&mut Workspace) = |_| {};
        assert_eq!(
            run(nothing, nothing),
            (target, (1, 0, 0), silent()),
            "nothing moved"
        );
        let moved: fn(&mut Workspace) = |ws| ws.place_focused_cursor(BytePos(1));
        assert_eq!(
            run(nothing, moved),
            (1, (0, 0, 1), silent()),
            "cursor moved"
        );
        let split: fn(&mut Workspace) = |ws| {
            ws.split(ruse_core::SplitDir::Horizontal);
        };
        assert_eq!(
            run(nothing, split),
            (0, (0, 0, 1), silent()),
            "another window"
        );
        let close: fn(&mut Workspace) = |ws| assert!(ws.close_focused());
        assert_eq!(
            run(split, close),
            (0, (0, 0, 1), silent()),
            "its View retired"
        );
        let edit: fn(&mut Workspace) = |ws| age(ws, ws.focused_buffer(), Freshness::Behind);
        assert_eq!(
            run(nothing, edit),
            (0, (0, 0, 1), stale()),
            "the buffer changed"
        );
    }

    /// #948: a goto is a jump, as nvim's `vim.lsp.buf.definition` is (its `:cfirst` sets the pcmark; an
    /// ad-hoc probe of nvim 0.13.0, now the pinned oracle: from `a.txt:1:1` to `a.txt:3:2`,
    /// `CTRL-O` returns and `CTRL-I` goes forward again). In the same file the cursor it leaves goes on the
    /// jumplist and the trace records the jump; to another file the entry goes on the requesting View's
    /// jumplist, recorded as a jump to the cursor itself, so the way back is `CTRL-^` then `CTRL-O`
    /// (an entry naming another buffer, nvim's cross-file `CTRL-O`, is #946). A dropped goto records
    /// nothing.
    #[test]
    fn goto_is_a_jump_that_ctrl_o_returns_from() {
        let dir = crate::TestDir::new("lsp-goto-jump");
        let (a_path, b_path) = (dir.join("a.rs"), dir.join("b.rs"));
        let text = "fn main() {}\nfn other() {}\nfn third() {}\n";
        std::fs::write(&a_path, text).unwrap();
        std::fs::write(&b_path, "fn b() {}\nfn bee() {}\n").unwrap();
        let at = |path: &std::path::Path| {
            let p = json!({"line": 1, "character": 3});
            json!({"uri": lsp::path_to_uri(path), "range": {"start": p, "end": p}})
        };
        let goto = |c: &mut LspCoordinator, ws: &mut Workspace, files: &mut Files, def: &Value| {
            let kind = LspKind::Goto {
                view: ws.focused_view(),
                cursor: ws.focused().view.cursor(),
            };
            let doc = ws.focused_buffer();
            let rid = i64::try_from(c.seq).unwrap() + 1;
            pend(c, ws, rid, kind, doc);
            reply(c, ws, rid, def);
            let mut highlighters = Highlighters::new();
            let mut status = Status::default();
            let mut recorded = Vec::new();
            let snapshot = ws.focused().doc.bytes().to_vec();
            let repaint = c.apply_pending(
                ws,
                files,
                &mut highlighters,
                &mut crate::app::dispatch::ReadOnly::default(),
                &snapshot,
                &mut status,
                &mut |ws, ex| run_ex(ex, ws, &mut recorded),
            );
            assert_eq!(
                repaint,
                crate::app::repaint::Repaint::Now,
                "a reply was taken in"
            );
            recorded
        };
        let mut ws = Workspace::new(text.as_bytes());
        let a = ws.focused_buffer();
        let mut files = Files::new();
        file_at(&mut files, a, &a_path.display().to_string());
        let mut c =
            LspCoordinator::new(dir.to_path_buf(), crate::config::trust::Trusted::test(true));
        let target = "fn main() {}\n".len() + 3;

        // Same file: the jump is recorded, CTRL-O returns, CTRL-I goes forward again.
        ws.place_focused_cursor(BytePos(1));
        let recorded = goto(&mut c, &mut ws, &mut files, &at(&a_path));
        assert_eq!(ws.focused().view.cursor().0, target);
        assert_eq!(
            recorded,
            [ruse_core::Command::Ex(ExCmd::Jump(BytePos(target)))]
        );
        assert_eq!(ws.jumps_snapshot(), [BytePos(1)]);
        ws.apply(&ruse_core::Command::GotoOlderJump);
        assert_eq!(ws.focused().view.cursor().0, 1, "CTRL-O returns");
        ws.apply(&ruse_core::Command::GotoNewerJump);
        assert_eq!(ws.focused().view.cursor().0, target, "CTRL-I goes forward");

        // A goto dropped because the cursor moved records nothing.
        let before = ws.jumps_snapshot();
        let kind = LspKind::Goto {
            view: ws.focused_view(),
            cursor: ws.focused().view.cursor(),
        };
        pend(&mut c, &ws, 90, kind, a);
        ws.place_focused_cursor(BytePos(0));
        reply(&mut c, &ws, 90, &at(&a_path));
        apply(&mut c, &mut ws, &mut files);
        assert_eq!(ws.focused().view.cursor().0, 0, "dropped");
        assert_eq!(ws.jumps_snapshot(), before, "a dropped goto is no jump");

        // Another file: it opens there; the entry is on a's View, which CTRL-^ and CTRL-O walk back to.
        ws.place_focused_cursor(BytePos(5));
        let recorded = goto(&mut c, &mut ws, &mut files, &at(&b_path));
        // The entry is recorded in a, before the switch the trace does not follow.
        assert_eq!(recorded, [ruse_core::Command::Ex(ExCmd::Jump(BytePos(5)))]);
        let b = ws.focused_buffer();
        assert_ne!(b, a, "b.rs opened");
        assert_eq!(ws.focused().view.cursor().0, "fn b() {}\n".len() + 3);
        ws.apply(&ruse_core::Command::GotoOlderJump);
        assert_eq!(
            ws.focused_buffer(),
            b,
            "CTRL-O does not cross buffers (#946)"
        );
        assert!(ws.focus_buffer(a));
        assert_eq!(ws.focused().view.cursor().0, 5, "a's View kept its cursor");
        ws.place_focused_cursor(BytePos(text.len() - 2));
        ws.apply(&ruse_core::Command::GotoOlderJump);
        assert_eq!(ws.focused().view.cursor().0, 5, "CTRL-O in a returns");
    }

    /// RFC-0038 slice 2: a request is a scheduler task from its send to its reply, which one scheduler
    /// slice takes off the server's lane and dispatches; a request whose buffer is wiped is cancelled
    /// (its task ends, counted, and its token trips).
    #[cfg(unix)]
    #[test]
    fn a_request_is_a_task_until_its_reply_or_its_buffer_goes() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let files = Files::new();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-tasks"),
            crate::config::trust::Trusted::test(true),
        );
        // The hover below is request 2 (`initialize` is 1), answered once the server read it. The server
        // keeps its stdout open after the reply (no EOF: it still answers).
        let dir = crate::TestDir::new("lsp-tasks");
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":{"contents":"TASKHOVER"}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .reply(INIT_REPLY)
            .after("textDocument/hover")
            .reply(reply)
            .idle();
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", &script]);
        let mut client = LspClient::spawn(fake, "file:///").expect("sh starts");
        // Past `initialize` (its reply read), so the hover is written at once (#2366).
        until_ready(&mut client);
        c.lsp.insert("rust-analyzer".to_string(), client);
        c.lsp_docs.insert(
            doc,
            crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
                "file:///nonexistent-ruse-tasks/a.rs",
                1,
                rev,
            ),
        );

        let rid = c.send(
            "rust-analyzer",
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(rid, Some(2));
        let running: Vec<(String, DocumentId, Revision)> = c
            .tasks()
            .running()
            .map(|t| (t.kind.label(), t.doc, t.base))
            .collect();
        assert_eq!(running, [("lsp textDocument/hover".to_string(), doc, rev)]);

        // One slice takes the reply off the lane and dispatches it: the hover shows, the task ends.
        let mut status = Status::default();
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(&ws, &files, &snap, Instant::now(), &mut status, &mut sched);
        let until = std::time::Instant::now() + HANG_GUARD;
        while c.take_one(&ws, "rust-analyzer", &mut pass, &mut status) == crate::sched::Step::Dry {
            assert!(std::time::Instant::now() < until, "the reply never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
        assert!(c.hover_panel.is_some(), "the reply was dispatched");
        assert_eq!(c.tasks().running().count(), 0);
        assert_eq!(c.tasks().ended(), (1, 0));

        // A request whose buffer is wiped before its reply: its task is cancelled.
        c.send(
            "rust-analyzer",
            "textDocument/definition",
            json!({}).into(),
            LspKind::Goto {
                view: ws.focused_view(),
                cursor: ws.focused().view.cursor(),
            },
            doc,
        );
        assert_eq!(c.tasks().running().count(), 1);
        c.forget_buffer(doc);
        assert_eq!(c.tasks().running().count(), 0);
        assert_eq!(c.tasks().ended(), (1, 1));
    }
    /// Start `script` under `sh` as server `rust-analyzer` for `doc`, its lanes registered with `sched`
    /// the way `sync_focused` registers a spawned server's.
    #[cfg(unix)]
    /// The fake servers' answer to `initialize` (request 1).
    pub(super) const INIT_REPLY: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;

    /// Poll `client` until it read its server's answer to `initialize` (within the hang guard): from then
    /// on a request is written at once, not held (#2366), so a test's single pass sees its reply.
    pub(super) fn until_ready(client: &mut LspClient) {
        let until = Instant::now() + HANG_GUARD;
        while !client.ready() {
            assert!(
                Instant::now() < until,
                "the server never answered `initialize`"
            );
            client.poll(Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(super) fn fake_server(
        c: &mut LspCoordinator,
        sched: &mut crate::sched::Scheduler,
        script: &str,
        doc: DocumentId,
        rev: Revision,
    ) {
        let mut fake = std::process::Command::new("sh");
        fake.args(["-c", script]);
        let pump = sched.pump();
        let policy = crate::platform::child::env::EnvPolicy::default();
        let (client, _) = LspClient::spawn_with(
            fake.into(),
            &crate::config::trust::Trusted::test(true).expect("a test token"),
            ("file:///", None),
            &policy,
            std::env::vars_os(),
            pump.clone(),
        );
        sched.register_lsp("rust-analyzer", &pump);
        let client = client.expect("sh starts");
        // Opened to this client instance, as a sync would have (RFC-0044 5b).
        let mut opened = crate::app::lsp_coordinator::doc_sync::LspDoc::opened(
            "file:///nonexistent-ruse-exit/a.rs",
            1,
            rev,
        );
        opened.client_gen = client.generation();
        c.lsp.insert("rust-analyzer".to_string(), client);
        c.lsp_docs.insert(doc, opened);
    }

    /// One pass's sync and ingest phases, as the session runs them under the kill-switch (`take_all`).
    #[cfg(unix)]
    fn pass(
        c: &mut LspCoordinator,
        ws: &mut Workspace,
        sched: &mut crate::sched::Scheduler,
        status: &mut Status,
    ) {
        let files = Files::new();
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(ws, &files, &snap, Instant::now(), status, sched);
        c.take_all(ws, &mut pass, status);
        c.end_pass(ws, &files, &snap, pass, status, sched);
    }

    /// One pass as the session runs it in `Mode::Wake`: the sync phase, the scheduler's ingest (one message
    /// per slice, `take_one`), then the apply phase.
    #[cfg(unix)]
    pub(super) fn wake_pass(
        c: &mut LspCoordinator,
        ws: &mut Workspace,
        sched: &mut crate::sched::Scheduler,
        status: &mut Status,
    ) {
        wake_pass_at(c, ws, sched, status, Instant::now());
    }

    /// [`wake_pass`] begun at the caller's `now`, so a stall before it cannot carry the pass past a grace
    /// or deadline the test reckons from `now` (#2297).
    #[cfg(unix)]
    fn wake_pass_at(
        c: &mut LspCoordinator,
        ws: &mut Workspace,
        sched: &mut crate::sched::Scheduler,
        status: &mut Status,
        now: Instant,
    ) {
        let files = Files::new();
        let snap = ws.focused().doc.snapshot();
        let mut pass = c.begin_pass(ws, &files, &snap, now, status, sched);
        let start = std::time::Instant::now();
        sched.ingest(&mut || start.elapsed(), &mut |key| match key {
            crate::sched::LaneKey::Lsp(server) => c.take_one(ws, server, &mut pass, status),
            crate::sched::LaneKey::Pty(_) => crate::sched::Step::Dry,
        });
        c.end_pass(ws, &files, &snap, pass, status, sched);
    }

    /// Run passes as the event loop does while no key is typed, until `done`: after each pass the loop
    /// waits for a scheduler wake or for the coordinator's timer (`wake_ms`, which `Session::poll_ms`
    /// adds); with neither it would block for good, which fails the test. Both waits are bounded by
    /// [`HANG_GUARD`] only: how fast a wake comes decides nothing (#2297).
    #[cfg(unix)]
    pub(super) fn run_without_keys(
        c: &mut LspCoordinator,
        ws: &mut Workspace,
        sched: &mut crate::sched::Scheduler,
        status: &mut Status,
        done: impl Fn(&LspCoordinator, &crate::sched::Scheduler) -> bool,
    ) {
        run_without_keys_on(c, ws, sched, status, None, done);
    }

    /// [`run_without_keys`] with every pass begun at `clock` (`None`: the wall clock). On a fixed clock no
    /// grace or deadline the passes reckon runs out while the test waits for an event (#2509); the waits
    /// between passes still follow the scheduler's wakes and the coordinator's timer.
    #[cfg(unix)]
    fn run_without_keys_on(
        c: &mut LspCoordinator,
        ws: &mut Workspace,
        sched: &mut crate::sched::Scheduler,
        status: &mut Status,
        clock: Option<Instant>,
        done: impl Fn(&LspCoordinator, &crate::sched::Scheduler) -> bool,
    ) {
        use std::time::{Duration, Instant};
        let begun = Instant::now();
        loop {
            wake_pass_at(c, ws, sched, status, clock.unwrap_or_else(Instant::now));
            if done(c, sched) {
                return;
            }
            assert!(begun.elapsed() < HANG_GUARD, "never done");
            let timer = c
                .wake_ms(clock.unwrap_or_else(Instant::now))
                .map(Duration::from_millis);
            let asleep = Instant::now();
            while !sched.woken() && timer.is_none_or(|t| asleep.elapsed() < t) {
                assert!(
                    asleep.elapsed() < HANG_GUARD,
                    "the loop would block: no wake and no timer due ({timer:?})"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// #2213, #2248: a server killed with requests in flight leaves no lane, task or pending entry: with
    /// no key typed, the passes its reader's EOF wakes close its lanes, cancel its request tasks
    /// (`:checkhealth` lists no task and counts them cancelled) and retire its pending requests as an
    /// error reply would (the command the user ran is reported failed). A request to it afterwards is not
    /// sent, so it opens no task.
    #[cfg(unix)]
    #[test]
    fn a_killed_server_leaves_no_lane_task_or_pending_request() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // Reads everything, answers nothing, and keeps its stdout open (an end would be the server's EOF).
        fake_server(
            &mut c,
            &mut sched,
            &crate::FakeServer::new().idle(),
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        let hover = c.send(
            key,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        let command = c.send(
            key,
            "workspace/executeCommand",
            json!({}).into(),
            LspKind::ExecuteCommand,
            doc,
        );
        assert_eq!((hover, command), (Some(2), Some(3)));
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        assert_eq!(
            c.tasks().running().count(),
            2,
            "a live server keeps its requests"
        );
        assert_eq!(c.pending.len(), 2);
        assert_eq!(sched.lanes().len(), 2);

        let pid = libc::pid_t::try_from(c.lsp[key].pid()).expect("a pid");
        // SAFETY: SIGKILL to the fake server this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, sched| {
            c.pending.is_empty() && sched.lanes().is_empty()
        });
        assert_eq!(c.tasks().running().count(), 0, "no task is left");
        assert_eq!(c.tasks().ended(), (0, 2), "both were cancelled");
        // One message for the requests that failed together (#773): the newest the user made (the
        // command) says why; the hover is logged only. The crash report (`lsp.server_crashed`, tested
        // below) may be the last message.
        let shown: Vec<&str> = status.history().last(None).collect();
        assert!(
            shown.contains(&"command failed: language server exited"),
            "{shown:?}"
        );
        assert!(
            !shown.iter().any(|m| m.starts_with("hover failed")),
            "{shown:?}"
        );

        // A request to the dead server is not sent: no task, no pending entry.
        let hover = c.send(
            key,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(hover, None);
        pass(&mut c, &mut ws, &mut sched, &mut status);
        assert_eq!(c.tasks().running().count(), 0);
        assert!(c.pending.is_empty());
        assert_eq!(c.tasks().ended(), (0, 2));
    }

    /// #2213: a server's exit is seen before the reply it wrote last is read (here a process it started
    /// writes the reply after the server exited, holding its stdout): the server is retired only once its
    /// stdout reached EOF, so the reply is delivered and its task ends with it, not failed or cancelled;
    /// the passes run on wakes alone.
    ///
    /// #2509: the order is made, not hoped for: the reply is written on a cue the test gives once a pass
    /// saw the exit, and every pass runs on one fixed clock, so the exit grace (`EXIT_GRACE`) cannot run
    /// out however long the reply takes; only the EOF retires the server.
    #[cfg(unix)]
    #[test]
    fn a_reply_written_before_the_exit_is_read_is_delivered() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let dir = crate::TestDir::new("lsp-last-reply");
        let (go, cue) = (dir.join("go"), dir.join("cue"));
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // Waits until it read the test's hover (request 2) and the test's go, then exits at once, leaving
        // behind a process that writes the reply on the test's cue.
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":{"contents":"LASTWORDS"}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .reply(INIT_REPLY)
            .after("textDocument/hover")
            .after_file(go.display())
            .reply_after_exit(reply, cue.display());
        fake_server(
            &mut c,
            &mut sched,
            &script,
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        // Past `initialize` (its reply read), so the hover is written at once (#2366).
        until_ready(c.lsp.get_mut(key).unwrap());
        let hover = c.send(
            key,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(hover, Some(2));
        let now = Instant::now();
        // The hover's deadline lies past the fixed clock, so only its reply or the EOF can retire it.
        c.pending.get_mut(&(key.to_string(), 2)).unwrap().deadline = Some(now + HANG_GUARD);
        std::fs::write(&go, b"").unwrap();
        let mut status = Status::default();
        // Seen exited, or already retired (a client retired at its exit has nothing left to deliver).
        let exit_seen = |c: &LspCoordinator| c.lsp.get(key).is_none_or(LspClient::exit_seen);
        // The exit wakes nothing (the stdout stays open), so the test makes the passes until one saw it.
        let until = Instant::now() + HANG_GUARD;
        while !exit_seen(&c) {
            assert!(Instant::now() < until, "the exit was never seen");
            std::thread::sleep(Duration::from_millis(2));
            wake_pass_at(&mut c, &mut ws, &mut sched, &mut status, now);
        }
        assert!(c.hover_panel.is_none(), "the reply came before the exit");
        std::fs::write(&cue, b"").unwrap();
        run_without_keys_on(
            &mut c,
            &mut ws,
            &mut sched,
            &mut status,
            Some(now),
            |c, sched| c.pending.is_empty() && sched.lanes().is_empty(),
        );
        assert!(c.hover_panel.is_some(), "the last reply was delivered");
        assert_eq!(c.tasks().ended(), (1, 0), "its task ended with the reply");
    }

    /// #2213: a server that exits while a process it started keeps its stdout open never reaches EOF, so
    /// once a pass saw the exit the coordinator's timer (`wake_ms`, in `Session::poll_ms`) brings the
    /// pass that retires it after the exit grace, with no key typed and no wake; then the timer is gone.
    #[cfg(unix)]
    #[test]
    fn a_server_whose_stdout_stays_open_is_retired_after_the_exit_grace() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let dir = crate::TestDir::new("lsp-exit-grace");
        let go = dir.join("go");
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // Waits for the test's hover, then exits, leaving a process that holds its stdout and writes nothing
        // while this test runs.
        let script = crate::FakeServer::new()
            .after_file(go.display())
            .run(&format!("({}) &", crate::UNTIL_ORPHANED))
            .exit(0);
        let rev = ws.focused().doc.revision();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        let key = "rust-analyzer";
        let hover = c.send(
            key,
            "textDocument/hover",
            json!({}).into(),
            LspKind::Hover,
            doc,
        );
        assert_eq!(hover, Some(2));
        // The hover's deadline goes past any stall in this test, so only the exit grace retires it; the
        // child's wait outlives the test's waits and ends with the server's group when it is retired (#2297).
        let sent = Instant::now();
        c.pending.get_mut(&(key.to_string(), 2)).unwrap().deadline = Some(sent + 2 * HANG_GUARD);
        // While the server runs, the only timer is the hover's deadline (#2362), past any exit grace.
        let ms = c.wake_ms(sent);
        assert!(ms.is_some_and(|ms| ms > 2000), "{ms:?}");
        std::fs::write(&go, b"").unwrap();
        // The pass a key makes sees the exit, on the clock it then runs on: a stall between the two cannot
        // run out the grace (#2297).
        let until = std::time::Instant::now() + HANG_GUARD;
        let mut seen = Instant::now();
        while !c.lsp[key].ended() {
            assert!(std::time::Instant::now() < until, "the exit was never seen");
            std::thread::sleep(std::time::Duration::from_millis(5));
            seen = Instant::now();
            c.lsp.get_mut(key).unwrap().check_exit(seen);
        }
        let mut status = Status::default();
        wake_pass_at(&mut c, &mut ws, &mut sched, &mut status, seen);
        assert_eq!(
            c.pending.len(),
            1,
            "within the grace the request waits for EOF"
        );
        assert!(
            c.wake_ms(seen).is_some_and(|ms| ms <= 2000),
            "{:?}",
            c.wake_ms(seen)
        );
        // With no key typed, the passes its stop's timers and its reaper job wake end it (RFC-0050).
        run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, sched| {
            c.pending.is_empty() && sched.lanes().is_empty() && c.stopping.is_empty()
        });
        assert_eq!(c.tasks().running().count(), 0);
        assert_eq!(c.tasks().ended(), (0, 1));
        assert_eq!(
            c.wake_ms(Instant::now()),
            None,
            "the timer is gone with the grace"
        );
    }

    /// #2248: a degraded client (#1930: its server stopped reading, so its write queue filled) sends
    /// nothing more: the request it refused opens no task, and the next pass retires the requests it had
    /// sent (their tasks cancelled, nothing pending). Its lanes stay: its reader still runs.
    #[cfg(unix)]
    #[test]
    fn a_degraded_server_leaves_no_task_or_pending_request() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-exit"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        // Never reads its stdin.
        fake_server(
            &mut c,
            &mut sched,
            &crate::FakeServer::new().hold(),
            doc,
            ws.focused().doc.revision(),
        );
        let key = "rust-analyzer";
        // It answers no `initialize`: taken as past it, so the requests go at once (#2366).
        c.lsp.get_mut(key).unwrap().assume_ready();
        let pad = "y".repeat(8 * 1024 * 1024);
        let mut sent = 0;
        // References: a kind no newer request supersedes (#1021), so every one sent stays pending.
        while c
            .send(
                key,
                "textDocument/references",
                json!({"pad": pad}).into(),
                LspKind::References,
                doc,
            )
            .is_some()
        {
            sent += 1;
            assert!(sent < 16, "the write queue never filled");
        }
        assert!(sent > 0);
        assert_eq!(
            c.tasks().running().count(),
            sent,
            "the refused request opened no task"
        );
        assert_eq!(c.pending.len(), sent);
        let mut status = Status::default();
        pass(&mut c, &mut ws, &mut sched, &mut status);
        assert_eq!(c.tasks().running().count(), 0);
        assert_eq!(c.tasks().ended(), (0, sent as u64));
        assert!(c.pending.is_empty());
        assert_eq!(
            sched.lanes().len(),
            2,
            "a degraded server's lanes stay open"
        );
    }

    /// #2005: `:untrust` shuts down the servers already running (each was started for the working
    /// directory whose trust went): their process is ended and reaped, their lanes close, their requests
    /// in flight and the documents opened to them are dropped. After it, hover (`K`), goto (`<C-]>`),
    /// `:rename`, `:codeaction`, `:fmt`, `:references` and a code action listed before it (its edit and
    /// its command) do nothing, and each says why. `:trust` lets the server start again.
    #[cfg(unix)]
    #[test]
    fn untrust_stops_the_servers_and_every_request_says_why() {
        let dir = crate::TestDir::new("lsp-untrust");
        let cwd = std::fs::canonicalize(&*dir).expect("canonical");
        let seen = cwd.join("seen");
        let path = cwd.join("main.rs");
        std::fs::write(&path, b"fn main() {}\n").expect("write");
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let mut files = Files::new();
        files.insert(
            doc,
            crate::app::dispatch::BufferFile {
                path: path.clone(),
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
                load: crate::app::dispatch::next_load(),
            },
        );
        let bytes = ws.focused().doc.bytes().to_vec();
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        // A code action's edit: `// ` at the start of the buffer's file.
        let comment = || {
            let target = lsp::protocol::EditTarget {
                uri: lsp::path_to_uri(&path),
                version: None,
            };
            vec![(target, vec![((0, 0), (0, 0), "// ".to_string())])]
        };
        let mut recorded = Vec::new();
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
        // The server records what it is sent; it ends at EOF on its stdin, so it cannot outlive the
        // test process (#2311).
        // It keeps its stdout open: with stdout closed the reader sees EOF at once, the client has ended,
        // and a request is not sent (#2248) — a race Linux CI lost.
        let script = crate::FakeServer::logging(seen.display()).idle();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        // It answers no `initialize`: taken as past it, so the requests go at once (#2366).
        c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
        inside(&mut c, doc, &files);
        let pid = libc::pid_t::try_from(c.lsp["rust-analyzer"].pid()).expect("a pid");
        let read = || std::fs::read_to_string(&seen).unwrap_or_default();

        // While trusted, `K` reaches the server (the recording works).
        let k = KeyEvent::from(KeyCode::Char('K'));
        let mut status = Status::default();
        assert!(c.on_normal_key(k, true, &ws, &files, &bytes, &mut status));
        assert_eq!(c.pending.len(), 1);
        let until = Instant::now() + HANG_GUARD;
        while !read().contains("textDocument/hover") {
            assert!(Instant::now() < until, "the hover never reached the server");
            std::thread::sleep(Duration::from_millis(2));
        }
        // And a picked code action's edit applies.
        let action = lsp::protocol::CodeAction {
            title: "Comment".into(),
            edit: comment().into(),
            command: None,
        };
        let mut status = Status::default();
        c.actions_listed_now(&ws);
        c.apply_code_action(
            &action,
            &mut ws,
            &mut files,
            &mut Highlighters::new(),
            &mut crate::app::dispatch::ReadOnly::default(),
            &mut status,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        let applied: &[u8] = b"// fn main() {}\n";
        assert_eq!(ws.document(doc).unwrap().bytes(), applied, "{status}");

        // A server `workspace/applyEdit` still queued is answered (declined) before the cut, not dropped
        // with its server waiting on it (#2418).
        c.pending_server_edits.push(ServerEdit {
            key: "rust-analyzer".into(),
            reply_id: json!("q1").into(),
            edit: comment().into(),
            sent: Some(Vec::new()),
        });

        // `:untrust`: the server is shut down and reaped, its lanes and its request go.
        assert_eq!(c.revoke_trust(&mut sched), 1);
        assert!(c.lsp.is_empty() && c.supervised.is_empty() && c.lsp_docs.is_empty());
        c.settle_stops(&mut sched);
        assert!(
            !crate::platform::child::groups::is_live(pid),
            "the server was ended"
        );
        assert!(
            crate::platform::child::reap::peek(pid).is_err(),
            "the server was reaped"
        );
        assert!(sched.lanes().is_empty(), "its lanes closed");
        assert!(c.pending.is_empty());
        assert_eq!(c.tasks().running().count(), 0);
        assert!(c.pending_server_edits.is_empty());
        // Framed messages, one after another: the reply is the body that names `q1`.
        let sent = read();
        let at = sent
            .find(r#""id":"q1""#)
            .expect("the queued applyEdit was answered");
        let start = sent[..at].rfind("\r\n\r\n").expect("its header") + 4;
        let answer: Value = serde_json::Deserializer::from_str(&sent[start..])
            .into_iter()
            .next()
            .expect("a body")
            .expect("JSON");
        assert_eq!(
            answer["result"],
            json!({"applied": false, "failureReason": crate::app::lsp_coordinator::trust::UNTRUSTED_REASON}),
            "{sent}"
        );
        assert_eq!(
            ws.document(doc).unwrap().bytes(),
            applied,
            "the queued edit was not applied"
        );

        // Every LSP command is refused with the reason, and opens no request.
        let ctrl_bracket =
            KeyEvent::new(KeyCode::Char(']'), crossterm::event::KeyModifiers::CONTROL);
        for key in [k, ctrl_bracket] {
            let mut status = Status::default();
            assert!(
                c.on_normal_key(key, true, &ws, &files, &bytes, &mut status),
                "the key is taken, not passed on"
            );
            assert!(status.contains("untrusted"), "{status}");
        }
        for ex in [
            Ex::Rename("y".into()),
            Ex::CodeAction,
            Ex::Format,
            Ex::References,
        ] {
            let mut status = Status::default();
            assert!(c.on_ex(&ex, &ws, &files, &bytes, &mut status));
            assert!(status.contains("untrusted"), "{ex:?}: {status}");
        }
        // A code action listed before `:untrust` and picked after it runs neither its edit nor its
        // command.
        let action = lsp::protocol::CodeAction {
            title: "Fix".into(),
            edit: comment().into(),
            command: Some(("fix.it".into(), json!([]).into())),
        };
        let mut status = Status::default();
        c.apply_code_action(
            &action,
            &mut ws,
            &mut files,
            &mut Highlighters::new(),
            &mut crate::app::dispatch::ReadOnly::default(),
            &mut status,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        assert!(status.contains("untrusted"), "{status}");
        assert_eq!(
            ws.document(doc).unwrap().bytes(),
            applied,
            "the edit was not applied"
        );
        // No request was made: none is pending, no task is open, and no client is left to take one.
        assert!(c.pending.is_empty() && c.tasks().running().count() == 0 && c.lsp.is_empty());

        // `:trust` lets the server start again (its key is no longer marked as tried).
        let mut status = Status::default();
        c.grant_trust(&mut status);
        assert!(c.trusted.is_some() && c.supervised.is_empty());
    }

    /// #773: an error reply to a request the user made is shown as `{label} failed: {message}`, an error
    /// with code `lsp.request_failed`, and logged once, as `lsp.request_failed` carrying the JSON-RPC
    /// code (no second `message` event). A request the user did not make by itself (completion, resolve)
    /// shows nothing, and its kind is logged the first time only.
    #[test]
    fn an_error_reply_is_shown_for_a_request_the_user_made_and_logged_once_for_others() {
        let ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-errors"),
            crate::config::trust::Trusted::test(true),
        );
        let take = |c: &mut LspCoordinator, rid: i64, error: Value| {
            let mut status = Status::default();
            let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
            let polled = crate::lsp::client::Polled {
                errors: vec![(rid, error.into())],
                ..Default::default()
            };
            c.ingest(&ws, "fake", polled, (doc, None), &mut status, &mut drained);
            status
        };
        let goto = LspKind::Goto {
            view: ws.focused_view(),
            cursor: ws.focused().view.cursor(),
        };
        let shown = [
            (LspKind::Hover, "hover"),
            (goto, "definition"),
            (LspKind::Format, "formatting"),
            (LspKind::Rename, "rename"),
            (LspKind::References, "references"),
            (LspKind::CodeAction, "code actions"),
            (LspKind::ExecuteCommand, "command"),
        ];
        let lines = crate::observe::log::tests::Capture::run(|| {
            for (rid, (kind, label)) in (1..).zip(shown) {
                pend(&mut c, &ws, rid, kind, doc);
                let status = take(&mut c, rid, json!({"code": -32603, "message": "boom"}));
                assert_eq!(status.text(), format!("{label} failed: boom"));
                assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_FAILED));
                assert!(status.is_error());
                assert!(c.pending.is_empty(), "the error reply retired {label}");
            }
            // No message in the reply: its code says what failed.
            pend(&mut c, &ws, 20, LspKind::Format, doc);
            let status = take(&mut c, 20, json!({"code": -32601}));
            assert_eq!(status.text(), "formatting failed: error -32601");
            // A benign cancel or race (`x` then `K` while the server re-analyses: ContentModified) is
            // logged, never shown, as the LSP spec asks and nvim does.
            for (rid, rpc) in (40..).zip([-32800, -32801, -32802]) {
                pend(&mut c, &ws, rid, LspKind::Hover, doc);
                let status = take(
                    &mut c,
                    rid,
                    json!({"code": rpc, "message": "content modified"}),
                );
                assert_eq!(status.text(), "", "{rpc}");
                assert!(c.pending.is_empty());
            }
            // Completion and resolve: nothing shown, however often they fail.
            for rid in 30..33 {
                for kind in [LspKind::Completion, LspKind::Resolve(0)] {
                    pend(&mut c, &ws, rid, kind, doc);
                    let status = take(&mut c, rid, json!({"code": -32603, "message": "x"}));
                    assert_eq!(status.text(), "");
                    assert!(c.pending.is_empty());
                }
            }
        });
        let failed: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains("event=\"lsp.request_failed\""))
            .collect();
        assert_eq!(failed.len(), shown.len() + 1 + 3 + 2, "{failed:#?}");
        let benign: Vec<_> = failed
            .iter()
            .filter(|l| l.contains("rpc_code=-3280"))
            .collect();
        assert_eq!(benign.len(), 3, "{benign:#?}");
        assert!(
            benign.iter().all(|l| !l.contains("error_code")),
            "{benign:#?}"
        );
        assert!(
            failed[0].contains("kind=\"lsp.hover\"")
                && failed[0].contains("rpc_code=-32603")
                && failed[0].contains("error_code=\"lsp.request_failed\""),
            "{}",
            failed[0]
        );
        for quiet in ["lsp.completion", "lsp.resolve"] {
            let of: Vec<_> = failed
                .iter()
                .filter(|l| l.contains(&format!("kind=\"{quiet}\"")))
                .collect();
            assert_eq!(of.len(), 1, "{quiet} is logged once: {of:#?}");
            assert!(!of[0].contains("error_code"), "{}", of[0]);
        }
        assert!(
            !lines.iter().any(|l| l.contains("event=\"message\"")),
            "a shown failure is logged once: {lines:#?}"
        );
    }

    /// Record buffer `doc`'s file as checked inside a trusted root, as a sync would (a test that stands a
    /// document up as opened without one).
    pub(super) fn inside(c: &mut LspCoordinator, doc: DocumentId, files: &Files) {
        let path = files[&doc].path.clone();
        c.file_trust.insert(doc, (path, Place::Root, false));
    }

    /// A buffer of `path` in `files`, as a file the user opened.
    pub(super) fn opened_file(files: &mut Files, doc: DocumentId, path: &str) {
        files.insert(
            doc,
            crate::app::dispatch::BufferFile {
                path: PathBuf::from(path),
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
                load: crate::app::dispatch::next_load(),
            },
        );
    }

    /// #773: a request the user makes to a server that exited is not sent and says so, instead of its
    /// progress text (`formatting…`) that nothing would ever replace; `K` says so too. A clean exit is
    /// not reported by itself (nvim's rule, RFC-0041 N10).
    #[cfg(unix)]
    #[test]
    fn a_request_to_an_exited_server_says_why_instead_of_its_progress() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let bytes = ws.focused().doc.bytes().to_vec();
        let mut files = Files::new();
        opened_file(&mut files, doc, "/nonexistent-ruse-dead/a.rs");
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-dead"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        fake_server(
            &mut c,
            &mut sched,
            &crate::FakeServer::new().exit(0),
            doc,
            rev,
        );
        inside(&mut c, doc, &files);
        let key = "rust-analyzer";
        let until = Instant::now() + HANG_GUARD;
        while !c.lsp[key].exit_seen() {
            assert!(Instant::now() < until, "the exit was never seen");
            std::thread::sleep(Duration::from_millis(2));
            c.lsp.get_mut(key).unwrap().check_exit(Instant::now());
        }
        let mut status = Status::default();
        // Settled once its EOF is seen too (RFC-0046 R6a): the kind is then `Stopped`.
        run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
            c.lsp.is_empty()
        });
        assert_eq!(status.text(), "", "a clean exit is not reported");

        for (ex, label) in [
            (Ex::Format, "formatting"),
            (Ex::Rename("x".into()), "rename"),
            (Ex::References, "references"),
            (Ex::CodeAction, "code actions"),
        ] {
            let mut status = Status::default();
            assert!(c.on_ex(&ex, &ws, &files, &bytes, &mut status));
            assert_eq!(
                status.text(),
                format!("{label} failed: language server stopped; :lsp restart rust-analyzer")
            );
            assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_FAILED));
        }
        let k = KeyEvent::from(KeyCode::Char('K'));
        let mut status = Status::default();
        assert!(c.on_normal_key(k, true, &ws, &files, &bytes, &mut status));
        assert_eq!(
            status.text(),
            "hover failed: language server stopped; :lsp restart rust-analyzer"
        );
        assert!(c.pending.is_empty() && c.tasks().running().count() == 0);
    }

    /// #773: a server that crashes (here: exit code 3) is reported once, with its exit status, as a
    /// warning with code `lsp.server_crashed`, with no key typed: the passes its EOF and the
    /// coordinator's timer bring see the exit. Its `lsp.exited` event carries the code and stays the one
    /// log record. Later passes say nothing more. The ended client is dropped (RFC-0046 R6a).
    #[cfg(unix)]
    #[test]
    fn a_crashed_server_is_reported_once_with_its_exit_status() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-crash"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        let mut status = Status::default();
        let lines = crate::observe::log::tests::Capture::run(|| {
            fake_server(
                &mut c,
                &mut sched,
                &crate::FakeServer::new().exit(3),
                doc,
                rev,
            );
            run_without_keys(&mut c, &mut ws, &mut sched, &mut status, |c, _| {
                c.lsp.is_empty()
            });
            for _ in 0..3 {
                wake_pass(&mut c, &mut ws, &mut sched, &mut status);
            }
        });
        let want = "language server rust-analyzer quit with exit code 3 and signal 0";
        let shown: Vec<&str> = status.history().last(None).collect();
        assert_eq!(shown, [want], "reported once");
        assert_eq!(
            status.history().codes(),
            [Some(crate::ui::codes::LSP_SERVER_CRASHED)]
        );
        let exited = crate::observe::log::tests::line(&lines, "lsp.exited");
        assert!(
            exited.contains("code=3") && exited.contains("error_code=\"lsp.server_crashed\""),
            "{exited}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("event=\"message\"")),
            "{lines:#?}"
        );
        assert!(
            matches!(
                c.supervised["rust-analyzer"].state,
                crate::app::lsp_coordinator::supervisor::ServerState::Recovering { attempt: 1, .. }
            ),
            "its restart waits for a document of its kind (RFC-0046 R6b)"
        );
    }

    /// #773 (RFC-0041 N9): a server that cannot be started (its program does not exist) is reported, a
    /// warning with code `lsp.spawn_failed` naming the program, never its path; its `lsp.spawn_failed`
    /// event carries the code and is the one log record. No client or lane is left.
    #[test]
    fn a_server_that_cannot_start_is_reported() {
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-spawn"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let mut status = Status::default();
        let lines = crate::observe::log::tests::Capture::run(|| {
            let missing = std::process::Command::new("/nonexistent/ruse-no-such-server");
            c.spawn_server(
                "rust-analyzer",
                missing.into(),
                None,
                &mut status,
                &mut sched,
            );
        });
        assert_eq!(
            status.text(),
            "language server rust-analyzer failed to start: ruse-no-such-server is not installed, \
             not on PATH, or not executable"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_SPAWN_FAILED));
        let failed = crate::observe::log::tests::line(&lines, "lsp.spawn_failed");
        assert!(
            failed.contains("error_code=\"lsp.spawn_failed\""),
            "{failed}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("event=\"message\"")),
            "{lines:#?}"
        );
        assert!(c.lsp.is_empty() && sched.lanes().is_empty());
    }

    /// INV-TRUST-1 (#2477): once `:untrust` has taken the trust back, no server starts, even when a
    /// caller past the gates asks for one: the spawn needs the `Trusted` token, and `:untrust` dropped the
    /// only one. Proved by what started (no client, no lane, no report), not by time.
    #[test]
    fn no_server_starts_after_untrust() {
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-untrusted"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let mut status = Status::default();
        assert_eq!(c.revoke_trust(&mut sched), 0);
        let mut server = std::process::Command::new("sh");
        server.args(["-c", &crate::FakeServer::new().idle()]);
        c.spawn_server(
            "rust-analyzer",
            server.into(),
            None,
            &mut status,
            &mut sched,
        );
        assert!(c.lsp.is_empty(), "a server started untrusted");
        assert!(sched.lanes().is_empty());
        assert_eq!(status.text(), "");
    }

    /// #773, RFC-0046 R2: a server that answers `initialize` with an error never becomes ready; it is retired
    /// as a crash, and the user is told, with the server's message. The fake server ends on EOF on its stdin
    /// (#2311); it keeps its stdout open, so a pass that comes late finds no silent end to report first
    /// (#2497).
    #[cfg(unix)]
    #[test]
    fn an_initialize_error_is_reported() {
        let mut ws = Workspace::new(&b"fn main() {}\n"[..]);
        let doc = ws.focused_buffer();
        let mut c = LspCoordinator::new(
            PathBuf::from("/nonexistent-ruse-init"),
            crate::config::trust::Trusted::test(true),
        );
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        let dir = crate::TestDir::new("lsp-init-error");
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no workspace"}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .reply(body)
            .idle();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        let mut status = Status::default();
        let until = Instant::now() + HANG_GUARD;
        while status.text().is_empty() {
            assert!(
                Instant::now() < until,
                "the initialize error was never taken in"
            );
            std::thread::sleep(Duration::from_millis(2));
            wake_pass(&mut c, &mut ws, &mut sched, &mut status);
        }
        assert_eq!(
            status.text(),
            "language server rust-analyzer failed to initialize: no workspace"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_REQUEST_FAILED));
        assert!(c.lsp.is_empty(), "retired as a crash (RFC-0046 R2)");
        assert!(matches!(
            c.supervised["rust-analyzer"].state,
            crate::app::lsp_coordinator::supervisor::ServerState::Recovering { attempt: 1, .. }
        ));
    }
}
