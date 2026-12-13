//! One pass's LSP work, split by phase: sync the focused buffer to its server ([`LspCoordinator::begin_pass`]),
//! take in the servers' messages (diagnostics, request responses, server `workspace/applyEdit`s) one per
//! scheduler slice ([`LspCoordinator::take_one`], RFC-0038 slice 2) or all at once under the
//! `RUSE_SCHED=tick` kill-switch ([`LspCoordinator::take_all`]), then apply the responses that need
//! `&mut self` once the clients borrow is released and hand the pass's diagnostics to the worker pool
//! ([`LspCoordinator::end_pass`], #2246). The phase order is
//! load-bearing: the sync phase's didChange precedes the ingest, and the completion ingest precedes the
//! live-filter re-request, which precedes the resolve merge and the lazy resolve request.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ruse_core::{DocumentId, DocumentSnapshot, Revision, Stamped, Workspace};
use serde_json::Value;

use super::doc_sync::{LspDoc, SentText};
use super::supervisor::{Cause, ServerState};
use super::workspace_edit::{decline_file_ops, server_edit_reply, FILE_OPS_REASON};
use super::{
    env_notice, GotoJump, LspCoordinator, LspKind, Pending, Place, ServerEdit, UNTRUSTED_NOTICE,
};
use crate::app::dispatch::Files;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp::client::Polled;
use crate::lsp::roots::Folder;
use crate::lsp::sync::CrFlag;
use crate::lsp::{self, LspClient};
use crate::sched::{Scheduler, Step};

/// The JSON-RPC error codes of a benign cancel or race, logged and never shown (#773): `RequestCancelled`
/// (-32800), `ContentModified` (-32801, which the LSP spec says not to show) and `ServerCancelled`
/// (-32802), as nvim hides them (`runtime/lua/vim/lsp/handlers.lua`, `rpc.lua`).
const BENIGN_RPC_CODES: [i64; 3] = [-32800, -32801, -32802];

/// Status shown when a references reply is dropped because its buffer changed since the request (D-080).
const STALE_REFERENCES: &str = "references discarded: the buffer changed since the request";

/// The responses drained during the pass whose ingest is `&mut self` (`ingest_completion`,
/// `ingest_resolve`), stashed until the ingest is done: the request id, (for resolve) the pum index, and
/// the stamped reply; and the pass's `publishDiagnostics` params, for the worker pool. The windows of the
/// commands the user ran live on the coordinator, across passes (#2249).
#[derive(Default)]
pub(super) struct Drained {
    completions: Vec<(i64, Stamped<Value>)>,
    /// The publishes for the buffers open to a server (the focused one and the others, #778), in arrival
    /// order, each with the server that sent it (RFC-0046 R6a step 5) and the buffer its URI names (#2246).
    publishes: Vec<(String, DocumentId, Value)>,
    /// The publishes for files no such buffer holds: not converted, freed on the worker.
    discard: Vec<Value>,
    /// The buffers open to a server by the decoded path of their URI, built for the pass's first publish
    /// that does not name the focused buffer.
    open_paths: Option<HashMap<PathBuf, Vec<DocumentId>>>,
    resolves: Vec<(i64, usize, Stamped<Value>)>,
    /// The servers that answered `initialize` with an error (RFC-0046 R2 case 2), for `end_pass`.
    pub(super) ended: Vec<(String, Cause)>,
}

impl Drained {
    /// Stash a publish from server `key` for document `id`, as the ingest does (RFC-0046 test 5).
    #[cfg(test)]
    pub(super) fn stash_publish(&mut self, key: &str, id: DocumentId, params: Value) {
        self.publishes.push((key.to_string(), id, params));
    }

    /// Drop the publishes server `key` sent this pass: its client ended (RFC-0046 R6a step 5).
    pub(super) fn drop_publishes(&mut self, key: &str) {
        self.publishes.retain(|(k, _, _)| k != key);
    }

    /// The publishes for the worker pool, without their servers.
    fn take_publishes(&mut self) -> Vec<(DocumentId, Value)> {
        std::mem::take(&mut self.publishes)
            .into_iter()
            .map(|(_, id, params)| (id, params))
            .collect()
    }
}

/// One pass's LSP state between its phases: the pass's clock, the focused buffer, the path its diagnostics
/// match, and what the ingest stashed.
pub(crate) struct LspPass {
    /// The clock the pass was begun with (RFC-0046 R11): the session's `Instant::now()`, a test's own.
    pub(super) now: Instant,
    pub(super) id: DocumentId,
    pub(super) focused_path: Option<PathBuf>,
    pub(super) drained: Drained,
    /// The servers retired this pass after they ended, whose lanes `end_pass` closes (the scheduler is
    /// busy running the ingest when they are retired).
    closing: Vec<String>,
    /// The clients whose end is known, and why (RFC-0046 R6a), for `end_pass` to settle.
    pub(super) ended: Vec<(String, Cause)>,
}

impl LspCoordinator {
    /// Keep the language server in sync with the FOCUSED file buffer (spawn once per server, didOpen once
    /// per buffer, didChange on a revision change), then take in every client's messages: apply the focused
    /// buffer's diagnostics and dispatch request responses. Missing servers / non-code buffers are silent
    /// no-ops. The session runs the phases itself, the ingest inside the scheduler's pass.
    #[cfg(test)]
    pub(crate) fn sync_and_poll(
        &mut self,
        ws: &mut Workspace,
        files: &Files,
        doc: &DocumentSnapshot,
        status: &mut Status,
    ) {
        self.follow_diagnostics(ws);
        let mut sched = Scheduler::new(crate::sched::Mode::Tick);
        let now = Instant::now();
        let mut pass = self.begin_pass(ws, files, doc, now, status, &mut sched);
        self.take_all(ws, &mut pass, status);
        self.end_pass(ws, files, doc, pass, status, &mut sched);
        // The diagnostics converted on this call's pool, stored before it ends.
        self.settle_diagnostics(ws, &mut sched);
    }

    /// Hand what an ingest stashed in `drained` to the pool, as `end_pass` does (a test without a pass).
    #[cfg(test)]
    pub(super) fn submit_drained(
        &mut self,
        ws: &mut Workspace,
        drained: &mut Drained,
        sched: &mut Scheduler,
    ) {
        let publishes = drained.take_publishes();
        let discard = std::mem::take(&mut drained.discard);
        self.submit_publishes(ws, publishes, discard, sched);
    }

    /// Wait for every diagnostics conversion on `sched`'s pool and apply it (a test's pass).
    #[cfg(test)]
    pub(crate) fn settle_diagnostics(&mut self, ws: &mut Workspace, sched: &mut Scheduler) {
        loop {
            let Some(task) = sched
                .tasks()
                .running()
                .find(|t| t.kind == crate::sched::TaskKind::LspDiagnostics)
                .map(|t| t.id)
            else {
                break;
            };
            let done = sched.wait(task);
            self.apply_diagnostics(done, ws, sched);
        }
    }

    /// The sync phase: spawn the focused buffer's server once (its lanes registered with `sched`), didOpen
    /// the buffer once or didChange it on a revision change, and note each server's exit and the clients
    /// whose end is known by `now` (RFC-0046 R6a). Then the ingest: [`LspCoordinator::take_one`] per
    /// slice, or [`LspCoordinator::take_all`], which retire a server that can no longer answer
    /// ([`LspCoordinator::retire`]); then [`LspCoordinator::end_pass`]. `now` is the session's clock, a
    /// test's own (RFC-0046 R11).
    pub(crate) fn begin_pass(
        &mut self,
        ws: &Workspace,
        files: &Files,
        doc: &DocumentSnapshot,
        now: Instant,
        status: &mut Status,
        sched: &mut Scheduler,
    ) -> LspPass {
        let id = ws.focused_buffer();
        // #783: the unfocused documents whose text moved (a `:bufdo`, an edit applied elsewhere) first.
        self.sync_moved(ws, files, Some(id));
        self.note_documents(ws, id);
        // RFC-0046 R6b: the kinds whose restart is due start again, and the documents of every kind with
        // a new client are reopened to it, before the focused buffer's sync.
        self.restart_due(ws, files, now, status, sched);
        self.reopen_docs(ws, files, id);
        // A server is given a `Normal` buffer only, by its kind (RFC-0040 R4): never a terminal's lines or
        // a `nofile` buffer, whatever the registry says. The kind is the snapshot's, the one the synced text
        // was taken with (RFC-0039 slice 6).
        let focused_uri = (doc.kind() == ruse_core::BufferKind::Normal)
            .then(|| self.sync_focused(ws, id, files, doc, status, sched))
            .flatten();
        // Diagnostics match by DECODED path, not URI string: servers may re-encode a URI differently (hex
        // case, which reserved chars they escape) than we sent it.
        let focused_path = focused_uri.as_deref().and_then(lsp::uri_to_path);
        for client in self.lsp.values_mut() {
            client.check_exit(now);
        }
        let mut ended = Vec::new();
        self.note_ends(now, &mut ended);
        // Before the ingest: a command past its deadline no longer solicits an edit (#2010).
        self.expire(now, status);
        LspPass {
            now,
            id,
            focused_path,
            drained: Drained::default(),
            closing: Vec::new(),
            ended,
        }
    }

    /// Retire the requests of server `key` once it can no longer answer them (#2213, #2248), as an error
    /// reply retires one ([`LspCoordinator::on_error`]): its pending entry goes, a command the user ran is
    /// reported failed, the others end quietly, and its task is cancelled. Run from the ingest, after the
    /// pass cleared the wake flag, when the server's lane runs dry: a reader that ends later sets its EOF
    /// flag and then wakes the loop again.
    ///
    /// A server that ended is retired once its reader reached EOF (or the exit grace ran out,
    /// `LspClient::settled`), so a reply it wrote just before exiting is in its lane; that is taken in
    /// first, and its lanes are closed in `end_pass`. A degraded server (#1930) keeps its lanes, its reader
    /// still running; the replies it may still send to requests sent before it degraded find no pending
    /// entry and are dropped, as the client follows up on nothing more. Idempotent: a retired server has
    /// nothing left to retire.
    fn retire(&mut self, ws: &Workspace, key: &str, pass: &mut LspPass, status: &mut Status) {
        let Some(client) = self.lsp.get(key) else {
            return;
        };
        let ended = client.ended();
        let reason = client.silent_reason();
        if client.answers() || ended && !client.settled(pass.now) {
            return; // an ended server's last bytes may still be in the pipe: wait for EOF (or the grace)
        }
        if ended {
            if let Some(mut client) = self.lsp.remove(key) {
                let polled = client.poll(pass.now);
                let focus = (pass.id, pass.focused_path.as_deref());
                self.ingest(ws, key, polled, focus, status, &mut pass.drained);
                self.lsp.insert(key.to_string(), client);
            }
            if !pass.closing.iter().any(|k| k == key) {
                pass.closing.push(key.to_string());
            }
        }
        self.fail_requests(key, reason, status);
    }

    /// Retire every request whose deadline ([`LspKind::deadline`]) is not after `now`, unanswered (#2010):
    /// its pending entry goes, its task is cancelled (reason `deadline`), and the user is told the command
    /// timed out (code `lsp.request_timeout`, D-082), oldest first. From then on a server
    /// `workspace/applyEdit` no longer answers it and is declined, and a late reply finds no pending entry
    /// and is dropped. The server is sent `$/cancelRequest` (RFC-0038 slice 4, #1021), as nvim's
    /// `request_sync` cancels on its timeout. `now` is the caller's, so a test drives the deadline without
    /// waiting.
    ///
    /// A request of a server whose ingest lane still holds messages is not retired yet: its reply, or the
    /// edit it caused, may be queued there, having arrived in time but not been read (the shared ingest
    /// budget left it, or the loop was blocked or stopped). It expires in the first pass that finds the
    /// lane empty.
    ///
    /// Also closes the windows of server edits (#2249), by the same lane rule: a command's window closes
    /// at its deadline, and a command replied to without an edit closes at once, whatever the time. Run
    /// at a pass's start, before its ingest, so a reply taken in during a pass keeps its window for the
    /// rest of that pass and for every later pass whose start finds the lane holding messages: an edit the
    /// server wrote right behind its reply is queued behind it and still answers the user. An edit the
    /// server writes later, in a write of its own, finds the window closed once a pass started with the
    /// lane empty in between, and is declined.
    pub(super) fn expire(&mut self, now: Instant, status: &mut Status) {
        let queued = |key: &str| self.lsp.get(key).is_some_and(|c| c.queued().0 > 0);
        let lanes: HashMap<String, bool> = self
            .solicits
            .keys()
            .map(|(k, _)| (k.clone(), queued(k)))
            .collect();
        self.solicits.retain(|(k, _), s| {
            let done = s.replied && !s.edited || s.deadline.is_some_and(|d| d <= now);
            !done || lanes[k]
        });
        let mut due: Vec<(u64, String, i64, LspKind)> = self
            .pending
            .iter()
            .filter(|((k, _), p)| p.deadline.is_some_and(|d| d <= now) && !queued(k))
            .map(|((k, rid), p)| (p.seq, k.clone(), *rid, p.kind))
            .collect();
        due.sort_unstable_by_key(|(seq, ..)| *seq);
        for (_, key, rid, kind) in due {
            self.cancel(&key, rid, "deadline");
            let secs = kind.deadline().map_or(0, |d| d.as_secs());
            status.give(Msg::coded(
                Kind::Error,
                format!(
                    "command timed out: no reply from {key} in {secs} s; a later edit from it is declined"
                ),
                crate::codes::LSP_REQUEST_TIMEOUT,
            ));
        }
    }

    /// Fail every request pending on server `key` with `reason`, as an error reply with that message
    /// would ([`LspCoordinator::on_error`]), oldest first, and cancel their tasks.
    pub(super) fn fail_requests(&mut self, key: &str, reason: &str, status: &mut Status) {
        self.fail_requests_as(key, reason, true, status);
    }

    /// [`LspCoordinator::fail_requests`], with nothing shown unless `show` (a restart the user asked for,
    /// RFC-0046 R8: logged only).
    pub(super) fn fail_requests_as(
        &mut self,
        key: &str,
        reason: &str,
        show: bool,
        status: &mut Status,
    ) {
        // Nothing more comes from it: its commands' windows close (#2249), a replied one with no pending
        // request included.
        self.solicits.retain(|(k, _), _| k != key);
        if !self.pending.keys().any(|(k, _)| k == key) {
            return;
        }
        let mut rids: Vec<i64> = self
            .pending
            .keys()
            .filter(|(k, _)| k == key)
            .map(|(_, rid)| *rid)
            .collect();
        rids.sort_unstable();
        // One message for the lot (#773): the newest request the user made says why; the others are
        // logged only.
        let shown = rids.iter().rev().copied().find(|rid| {
            self.pending
                .get(&(key.to_string(), *rid))
                .is_some_and(|p| p.kind.label().is_some())
        });
        let error = serde_json::json!({ "message": reason });
        for rid in rids {
            self.on_error(key, rid, &error, show && Some(rid) == shown, status);
        }
        self.tasks.cancel_server(key);
    }

    /// One scheduler slice of server `server`'s lane (RFC-0038 B2): take one message and dispatch it
    /// ([`LspCoordinator::ingest`]). `Dry` when nothing is queued (or the server is gone).
    pub(crate) fn take_one(
        &mut self,
        ws: &Workspace,
        server: &str,
        pass: &mut LspPass,
        status: &mut Status,
    ) -> Step {
        let Some(client) = self.lsp.get_mut(server) else {
            return Step::Dry;
        };
        let mut polled = Polled::default();
        if !client.take_one(&mut polled) {
            self.retire(ws, server, pass, status);
            return Step::Dry;
        }
        let focus = (pass.id, pass.focused_path.as_deref());
        self.ingest(ws, server, polled, focus, status, &mut pass.drained);
        Step::Fed
    }

    /// Every client's every queued message at once (the `RUSE_SCHED=tick` kill-switch, non-Unix targets).
    pub(crate) fn take_all(&mut self, ws: &Workspace, pass: &mut LspPass, status: &mut Status) {
        let focus = (pass.id, pass.focused_path.as_deref());
        self.poll_clients(ws, focus, pass.now, status, &mut pass.drained);
        let stopped: Vec<String> = self
            .lsp
            .iter()
            .filter(|(_, c)| !c.answers())
            .map(|(k, _)| k.clone())
            .collect();
        for key in stopped {
            self.retire(ws, &key, pass, status);
        }
    }

    /// How long the loop may wait before an exited server whose stdout is still open must be retired
    /// anyway (`LspClient::grace_left`, #2213), a pending request reaches its deadline (#2010), or a server
    /// whose stdout ended is looked at again for its exit (`LspClient::exit_poll`, #773), in ms:
    /// `Session::poll_ms`'s timer for them. `now` is the session's clock, a test's own (RFC-0046 R11).
    pub(crate) fn wake_ms(&self, now: Instant) -> Option<u64> {
        let deadlines = self
            .pending
            .values()
            .filter_map(|p| p.deadline)
            .map(|d| d.saturating_duration_since(now));
        // A restart already due runs on the next pass, at once (RFC-0046 R3).
        if self.restart_wake(now).is_some_and(|d| d.is_zero()) {
            return Some(0);
        }
        let exits = self.lsp.values().filter_map(|c| c.exit_poll(now));
        let left = self
            .lsp
            .values()
            .filter_map(|c| c.grace_left(now))
            .chain(deadlines)
            .chain(exits)
            .chain(self.restart_wake(now))
            .chain(self.held_wake(now))
            .min()?;
        // Round up: a timer that fires before the grace or the deadline has run out finds nothing due
        // and costs another pass.
        Some(
            u64::try_from(left.as_micros().div_ceil(1000))
                .unwrap_or(u64::MAX)
                .max(1),
        )
    }

    /// The pass's last phase: close the lanes of the servers retired after they ended (#2213), settle the
    /// clients whose end is known ([`LspCoordinator::settle_ends`], RFC-0046 R6a), apply what the ingest
    /// stashed ([`LspCoordinator::apply_drained`]), and hand
    /// the pass's diagnostics to `sched`'s worker pool, mapped against `doc` (#2246); the loop stores them
    /// when it drains the completion queue ([`LspCoordinator::apply_diagnostics`]).
    pub(crate) fn end_pass(
        &mut self,
        ws: &mut Workspace,
        files: &Files,
        doc: &DocumentSnapshot,
        mut pass: LspPass,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        for key in &pass.closing {
            sched.close_lsp(key);
        }
        self.settle_ends(ws, &mut pass, status, sched);
        // 2b-ii: a server that answered `initialize` during this pass gets the edits made while it started,
        // now: after this pass the loop may block until the next key. Only a document already opened to it
        // (so trusted at `didOpen`) is synced; nothing is spawned here.
        let became: Vec<String> = self
            .lsp
            .iter_mut()
            .filter_map(|(k, c)| c.take_became_ready().then(|| k.clone()))
            .collect();
        for key in &became {
            self.note_ready(key, pass.now);
        }
        if doc.kind() == ruse_core::BufferKind::Normal && doc.id() == pass.id {
            let ready = self
                .lsp_docs
                .get(&pass.id)
                .is_some_and(|d| became.iter().any(|k| k == d.server));
            if let (true, Some(bf)) = (ready, files.get(&pass.id)) {
                self.sync_doc(pass.id, doc, bf.fmt.final_newline);
            }
        }
        // #783: and so does every other document open to it whose text moved meanwhile.
        if !became.is_empty() {
            self.sync_moved(ws, files, Some(pass.id));
        }
        let publishes = pass.drained.take_publishes();
        let discard = std::mem::take(&mut pass.drained.discard);
        self.submit_publishes(ws, publishes, discard, sched);
        let (revision, snapshot) = (doc.revision(), doc.bytes());
        self.apply_drained(ws, files, revision, snapshot, pass.drained);
    }

    /// The sync phase: spawn the focused buffer's server once (trust-gated), then didOpen the buffer once
    /// per client instance or sync it on a change ([`LspCoordinator::sync_doc`]). Returns the URI the
    /// server knows the buffer by, if any.
    fn sync_focused(
        &mut self,
        ws: &Workspace,
        id: DocumentId,
        files: &Files,
        doc: &DocumentSnapshot,
        status: &mut Status,
        sched: &mut Scheduler,
    ) -> Option<String> {
        let bf = files.get(&id)?;
        let server = bf
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext);
        // RFC-0045 R1: a document opened to a server stays open only while the session is trusted, its
        // file's kind is still that server's, the file lies inside a trusted root and its URI is the one
        // the server knows (made again only when the buffer's path changed, so `:cd`, which rewrites the
        // path but not the file, sends nothing). Otherwise (`:saveas` to another file, kind or root) it
        // is closed and its diagnostics go; the open path below opens it again where it now qualifies.
        self.check_moved(id, &bf.path, server.as_ref().map(|(k, _, _)| *k));
        let (key, cmd, lang) = server?;
        // INV-TRUST-1 / D-058: never spawn a server (which runs workspace code) in an untrusted
        // workspace. Say why once, instead of failing silently.
        if !self.trusted {
            if !self.trust_notice_shown {
                self.trust_notice_shown = true;
                status.warn(UNTRUSTED_NOTICE);
            }
            return None;
        }
        // INV-TRUST-1 / #1933: trusting the working directory does not trust a file elsewhere — a server
        // given it loads the project configuration found next to it. Only a file inside a trusted root is
        // handed to a server (no spawn for it, no didOpen / didChange).
        // RFC-0045 R3 (D-086 Q1): a file under a library location of its kind (a dependency's source) goes
        // to the kind's running server only: it is not walked, adds no folder and starts no server, so
        // with none running it is not served.
        let library = match self.file_place(id, &bf.path) {
            Place::Outside => {
                self.notice_outside_root(id, status);
                return None;
            }
            Place::Library => {
                if !self.lsp.contains_key(key) {
                    return None;
                }
                true
            }
            Place::Root => false,
        };
        // RFC-0045 R2: the project root, for a kind with folder adds, while the server may take them (its
        // support is unknown until `initialize` is answered).
        let adds = lsp::roots::adds_folders(key) && !self.root_switch && !library;
        let client = self.lsp.get(key);
        let open_here = self.lsp_docs.get(&id).is_some_and(|d| {
            d.server == key && client.is_some_and(|c| c.generation() == d.client_gen)
        });
        let walk = adds && !open_here && client.is_none_or(|c| !c.ready() || c.folder_changes());
        let detected = if walk {
            self.project_root(id, &bf.path, key)
        } else {
            None
        };
        // Spawn the server once per the kind's state (RFC-0046 R7: a kind that failed is not retried each
        // frame, one waiting out its backoff waits, a stopped one starts for a file loaded since).
        // Its reader and writer are the scheduler's lanes for it (RFC-0038 slice 2).
        if !self.lsp.contains_key(key) && self.may_spawn(key, bf.load) {
            let recovering = matches!(
                self.supervised.get(key).map(|s| s.state),
                Some(ServerState::Recovering { .. })
            );
            if recovering {
                // A restart that came due with no document of the kind to start it with (R6b).
                self.restart(key, status, sched);
            } else {
                // The kind's folders when it ran before (R6c); else the working directory, and the
                // spawning file's root when it differs (as nvim sends the root in `initialize`), so the
                // first file needs no add.
                let folders = self.restart_folders(key).unwrap_or_else(|| {
                    (!self.root_switch).then(|| {
                        let mut folders = vec![Folder::new(self.cwd_canon.clone())];
                        if let Some(d) = &detected {
                            let root = Folder::of(&d.root);
                            if !folders.contains(&root) {
                                crate::log::lsp_folder_added(key, d.group, root.path());
                                folders.push(root);
                            }
                        }
                        folders
                    })
                });
                self.spawn_server(key, cmd, folders, status, sched);
            }
        }
        let client = self.lsp.get_mut(key)?;
        let opened = self
            .lsp_docs
            .get(&id)
            .filter(|d| d.server == key && d.client_gen == client.generation())
            .map(|d| d.uri.clone());
        if let Some(uri) = opened {
            self.sync_doc(id, doc, bf.fmt.final_newline);
            return Some(uri);
        }
        // RFC-0044 5b: a client that cannot answer is given nothing, and no text is built for it.
        if !client.answers() {
            return self.lsp_docs.get(&id).map(|d| d.uri.clone());
        }
        // RFC-0045 R1: a root no announced folder equals is added before the `didOpen` (held, in order,
        // before `initialize` is answered).
        if let Some(d) = &detected {
            if client.add_folder(Folder::of(&d.root)) {
                crate::log::lsp_folder_added(key, d.group, d.root.path());
            }
        }
        self.open_doc(ws, id, key, lang, bf, doc)
    }

    /// `didOpen` document `id` (its file `bf`, its text `doc`) to kind `key`'s client as language `lang`,
    /// recording what was sent for that client instance (RFC-0044). The URI the server knows it by;
    /// `None` when there is no client that answers.
    pub(super) fn open_doc(
        &mut self,
        ws: &Workspace,
        id: DocumentId,
        key: &'static str,
        lang: &'static str,
        bf: &crate::app::dispatch::BufferFile,
        doc: &DocumentSnapshot,
    ) -> Option<String> {
        let client = self.lsp.get_mut(key).filter(|c| c.answers())?;
        // The server sees the file's view: without `'endofline'` the buffer's final newline is not part of
        // it (nvim's `_buf_get_full_text`, RFC-0024 §3).
        let eol = bf.fmt.final_newline;
        let uri = doc_uri(&bf.path);
        let cr = CrFlag::unknown();
        #[cfg(test)]
        {
            self.text_builds += 1;
        }
        let sent = client
            .did_open(&uri, lang, 1, doc.clone(), eol, cr.share())
            .then(|| SentText {
                snap: doc.clone(),
                eol,
                lone_cr: cr,
                ranged_since_full: 0,
                opened: true,
            });
        let saves = ws.document(id).map_or(0, ruse_core::Document::saves);
        let mut entry = LspDoc::new(
            uri.clone(),
            doc.revision(),
            eol,
            key,
            client.generation(),
            saves,
            sent,
        );
        entry.path.clone_from(&bf.path);
        self.lsp_docs.insert(id, entry);
        Some(uri)
    }

    /// The moved-document check of buffer `id` (RFC-0045 R1), whose file is now at `path`, of server kind
    /// `kind`: its open document is kept only while the session is trusted, `kind` is the server it was
    /// opened to, the file lies inside a trusted root and its canonical URI is the one sent; otherwise it
    /// is closed (`didClose` to its server) and its diagnostics are dropped.
    fn check_moved(&mut self, id: DocumentId, path: &Path, kind: Option<&'static str>) {
        let Some((server, same_path)) = self.lsp_docs.get(&id).map(|d| (d.server, d.path == path))
        else {
            return;
        };
        let keep = self.trusted
            && kind == Some(server)
            && self.file_trusted(id, path)
            && (same_path
                || self
                    .lsp_docs
                    .get(&id)
                    .is_some_and(|d| d.uri == doc_uri(path)));
        if keep {
            if let Some(d) = self.lsp_docs.get_mut(&id) {
                if !same_path {
                    d.path = path.to_path_buf();
                }
            }
        } else if let Some(old) = self.lsp_docs.remove(&id) {
            self.close_doc(&old);
            self.diagnostics.remove(id);
            self.diag_jobs.forget(id);
        }
    }

    /// The drain-everything ingest: poll every client and, per client in this order, stash its diagnostics
    /// for the focused buffer, dispatch its responses by their pending `(serverKey, id)`, and stash its
    /// server `workspace/applyEdit`s. The client map is taken out for the loop and put back unchanged, so
    /// the handlers can take `&mut self`; none of them touches `self.lsp`.
    fn poll_clients(
        &mut self,
        ws: &Workspace,
        focus: (DocumentId, Option<&Path>),
        now: Instant,
        status: &mut Status,
        drained: &mut Drained,
    ) {
        let mut clients = std::mem::take(&mut self.lsp);
        for (key, client) in clients.iter_mut() {
            let polled = client.poll(now);
            self.ingest(ws, key, polled, focus, status, drained);
        }
        self.lsp = clients;
    }

    /// Take in what one poll of server `key` collected, in this order: its diagnostics for the focused
    /// buffer (`focus` = its id and path), stashed for the worker pool (#2246: only the URI is read here,
    /// the params are converted or freed on the pool after the ingest, `end_pass`), its responses and error
    /// replies (dispatched by their pending `(serverKey, id)`), then its server `workspace/applyEdit`s,
    /// stashed to apply or decline after render.
    pub(super) fn ingest(
        &mut self,
        ws: &Workspace,
        key: &str,
        polled: Polled,
        focus: (DocumentId, Option<&Path>),
        status: &mut Status,
        drained: &mut Drained,
    ) {
        let (focused, focused_path) = focus;
        // A server that refused `initialize` never becomes ready: a crash (RFC-0046 R2 case 2), which
        // `end_pass` settles and reports.
        if let Some(error) = polled.init_error {
            let rpc_code = error.get("code").and_then(Value::as_i64);
            let message = error.get("message").and_then(Value::as_str).unwrap_or("");
            if !drained.ended.iter().any(|(k, _)| k == key) {
                let message = message.to_string();
                drained
                    .ended
                    .push((key.to_string(), Cause::InitError { rpc_code, message }));
            }
        }
        // A publish is kept for every buffer open to a server whose file it names, focused or not (#778):
        // matched by DECODED path, as a server may re-encode the URI it was sent.
        for p in polled.diagnostics {
            let path = lsp::uri_to_path(&p.uri);
            if path.is_some() && path.as_deref() == focused_path {
                drained.publishes.push((key.to_string(), focused, p.params));
                continue;
            }
            let docs = &self.lsp_docs;
            let open = drained.open_paths.get_or_insert_with(|| {
                let mut m: HashMap<PathBuf, Vec<DocumentId>> = HashMap::new();
                for (id, d) in docs {
                    if let Some(p) = lsp::uri_to_path(&d.uri) {
                        m.entry(p).or_default().push(*id);
                    }
                }
                m
            });
            match path.as_ref().and_then(|p| open.get(p)) {
                Some(ids) => {
                    let (last, rest) = ids.split_last().expect("a path maps to a buffer");
                    for id in rest {
                        drained
                            .publishes
                            .push((key.to_string(), *id, p.params.clone()));
                    }
                    drained.publishes.push((key.to_string(), *last, p.params));
                }
                None => drained.discard.push(p.params),
            }
        }
        // A command's reply marks its window (#2249): the window outlives the reply, so an edit the server
        // sends right after its reply, in this poll or a later pass whose start finds it still queued
        // (`expire`), still answers the user's action (#1937).
        for (rid, result) in polled.responses {
            self.end_task(key, rid);
            self.note_command_reply(key, rid, false);
            self.on_response(ws, key, rid, result, status, drained);
        }
        for (rid, error) in polled.errors {
            self.end_task(key, rid);
            self.note_command_reply(key, rid, true);
            self.on_error(key, rid, &error, true, status);
        }
        // Server `workspace/applyEdit` requests: stash them to apply (or decline) + reply after render
        // (applying needs `&mut ws`), with the versions the command they answer was sent against (#2256).
        // One that creates, renames or deletes files is declined whole now (#1014).
        for (reply_id, params) in polled.apply_edits {
            let edit = match params.get("edit").map(lsp::protocol::parse_workspace_edit) {
                Some(Err(lsp::protocol::FileOps)) => {
                    decline_file_ops(status);
                    if let Some(client) = self.lsp.get_mut(key) {
                        client.respond(reply_id, server_edit_reply(Err(FILE_OPS_REASON)));
                    }
                    continue;
                }
                Some(Ok(edit)) => edit,
                None => Vec::new(),
            };
            let sent = self.solicit_edit(key);
            self.pending_server_edits.push(ServerEdit {
                key: key.to_string(),
                reply_id,
                edit,
                sent,
            });
        }
        // A window closes only after the poll that answered it: in one poll (the drain-all ingest) the
        // edit and an error reply come apart from their order on the wire.
        self.close_solicits(key);
    }

    /// Retire the request an error reply answers (or one its server can no longer answer, `fail_requests`)
    /// and report it ([`LspCoordinator::report_failure`]; `show: false` logs it only).
    fn on_error(&mut self, key: &str, rid: i64, error: &Value, show: bool, status: &mut Status) {
        let Some(Pending { kind, .. }) = self.pending.remove(&(key.to_string(), rid)) else {
            return;
        };
        let rpc_code = error.get("code").and_then(Value::as_i64);
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        self.report_failure(key, kind, rpc_code, message, show, status);
    }

    /// Report that a request of `kind` to server `key` failed with `message` (#773, RFC-0041 slice 2): a
    /// request the user made is shown as `{label} failed: {message}`, an error with code
    /// `lsp.request_failed`, and logged once as `lsp.request_failed` with its JSON-RPC `rpc_code` (`None`
    /// when the server can no longer answer). Not shown, only logged: a benign cancel or race
    /// ([`BENIGN_RPC_CODES`]: the LSP spec says not to show `ContentModified`, and nvim hides it), and a
    /// failure the caller does not `show` (all but one of a dead server's requests, `fail_requests`). One
    /// the user did not make by itself (completion, resolve) is not shown either, and its kind is logged
    /// the first time only, so a failing server cannot flood the message line or the log.
    pub(super) fn report_failure(
        &mut self,
        key: &str,
        kind: LspKind,
        rpc_code: Option<i64>,
        message: &str,
        show: bool,
        status: &mut Status,
    ) {
        let Some(label) = kind.label() else {
            if self.quiet_failures.insert(kind.consumer()) {
                crate::log::lsp_request_failed(key, kind.consumer(), rpc_code, None);
            }
            return;
        };
        if !show || rpc_code.is_some_and(|c| BENIGN_RPC_CODES.contains(&c)) {
            crate::log::lsp_request_failed(key, kind.consumer(), rpc_code, None);
            return;
        }
        let code = crate::codes::LSP_REQUEST_FAILED;
        crate::log::lsp_request_failed(key, kind.consumer(), rpc_code, Some(code));
        let text = match (message, rpc_code) {
            ("", Some(n)) => format!("{label} failed: error {n}"),
            ("", None) => format!("{label} failed"),
            (m, _) => format!("{label} failed: {m}"),
        };
        status.give_logged(Msg::coded(Kind::Error, text, code));
    }

    /// Dispatch one response by the pending request it answers (removing it), through the freshness rule
    /// (D-080): a reply older than one its kind already took is dropped; hover (`Show`) and references
    /// (`Exact`) are judged here. Results that open a buffer or edit are stashed for after render, stamped
    /// with the document state they were computed against, so `apply_pending` judges them when they apply
    /// (#1927); completion and resolve go to `drained` for `apply_drained`.
    fn on_response(
        &mut self,
        ws: &Workspace,
        key: &str,
        rid: i64,
        result: Value,
        status: &mut Status,
        drained: &mut Drained,
    ) {
        let Some(Pending {
            kind,
            doc,
            base,
            seq,
            ..
        }) = self.pending.remove(&(key.to_string(), rid))
        else {
            return;
        };
        // executeCommand's result is ignored — the effect returns via `workspace/applyEdit`.
        if matches!(kind, LspKind::ExecuteCommand) {
            return;
        }
        let stamp = Stamped::new(doc, base, ());
        if !self.newest(kind, &stamp, seq, ws) {
            return;
        }
        match kind {
            LspKind::Hover => {
                if self.admit(kind, stamp.freshness(ws)) {
                    self.hover_panel = lsp::protocol::parse_hover(&result);
                }
            }
            // Defer the jump until AFTER render — it may open a buffer (mutating `highlighters`), which
            // the frame's live `spans` borrow forbids here.
            LspKind::Goto { view, cursor } => {
                self.goto_jump = lsp::protocol::parse_definition(&result).map(|target| {
                    Stamped::new(
                        doc,
                        base,
                        GotoJump {
                            view,
                            cursor,
                            target,
                        },
                    )
                });
            }
            // TextEdits (UTF-16 ranges), mapped to byte ranges against the buffer when applied after render.
            LspKind::Format => {
                self.pending_format = Some(Stamped::new(
                    doc,
                    base,
                    lsp::protocol::parse_text_edits(&result),
                ));
            }
            // A WorkspaceEdit spans files; keep the raw per-file UTF-16 edits and convert each against
            // its own bytes when applied after render (offsets are per-document).
            // One that creates, renames or deletes files is declined whole (#1014).
            LspKind::Rename => match lsp::protocol::parse_workspace_edit(&result) {
                Ok(edit) => self.pending_rename = Some(Stamped::new(doc, base, edit)),
                Err(lsp::protocol::FileOps) => decline_file_ops(status),
            },
            // Completion: stash for after the drain (ingested against the post-drain cursor).
            LspKind::Completion => drained
                .completions
                .push((rid, Stamped::new(doc, base, result))),
            // Resolve: stash for after the drain (merged after the live-filter re-request).
            LspKind::Resolve(idx) => {
                drained
                    .resolves
                    .push((rid, idx, Stamped::new(doc, base, result)))
            }
            LspKind::ExecuteCommand => {}
            // References: locations into the text, so only while the buffer is unchanged; the loop opens
            // its picker after render.
            LspKind::References => {
                if !self.admit(kind, stamp.freshness(ws)) {
                    status.warn(STALE_REFERENCES);
                    return;
                }
                let locs = lsp::protocol::parse_locations(&result);
                if locs.is_empty() {
                    status.echo("no references");
                } else {
                    status.echo(format!("{} reference(s)", locs.len()));
                    self.pending_refs = Some(locs);
                }
            }
            // Code actions: stash the edit-bearing actions; the loop opens its picker after render. The
            // one picked is judged when it applies (`apply_code_action`).
            LspKind::CodeAction => {
                let actions = lsp::protocol::parse_code_actions(&result);
                if actions.is_empty() {
                    status.echo("no code actions");
                } else {
                    status.echo(format!("{} code action(s)", actions.len()));
                    self.pending_actions = Some(actions);
                    self.actions_origin = Some(stamp);
                }
            }
        }
    }

    /// The apply phase, after the drain: ingest completion responses, re-request completion for a
    /// live-filter keystroke, merge resolve responses, then send the lazy resolve for the selection.
    fn apply_drained(
        &mut self,
        ws: &Workspace,
        files: &Files,
        revision: Revision,
        snapshot: &[u8],
        drained: Drained,
    ) {
        let cur = ws.focused().view.cursor().0.min(snapshot.len());
        // Leaving Insert mode or the requesting buffer drops the pum and any in-flight request (#1921).
        let insert_doc = Self::insert_doc(ws);
        self.drop_completion_outside_insert(insert_doc);
        for (rid, reply) in drained.completions {
            let fresh = reply.freshness(ws);
            self.ingest_completion(rid, fresh, reply.payload, cur, snapshot, insert_doc);
        }
        // Live-filter: a word char / backspace edited the buffer while the pum was open — re-request now the
        // edit is synced (the sync phase's didChange bumped the revision). One request per keystroke: it
        // cancels the one still in flight (`$/cancelRequest`, #1021); a reply that still passes is judged by
        // the completion_req id + revision guard in ingest_completion.
        if self.refilter {
            self.refilter = false;
            if self.completion.is_some() {
                self.request_completion(ws, files, snapshot, revision, None);
            }
        }
        // A typed trigger character (#1018), now synced: request at the cursor after it.
        self.send_typed_trigger(ws, files, snapshot, revision);
        // Merge resolve responses (detail/documentation/additionalTextEdits) into the pum item.
        for (rid, idx, reply) in drained.resolves {
            let fresh = reply.freshness(ws);
            self.ingest_resolve(rid, fresh, idx, &reply.payload);
        }
        // Lazily resolve the selected item (fills detail/docs + auto-import), gated on it carrying `data`
        // and being unresolved. One request per selection; stale responses dropped by resolve_req + revision.
        if let Some(idx) = self.pending_resolve.take() {
            let raw = self
                .completion
                .as_ref()
                .and_then(|m| m.items.get(idx))
                .and_then(|it| {
                    (!it.resolved && lsp::protocol::has_resolve_data(it)).then(|| it.raw.clone())
                });
            if let Some(raw) = raw {
                if let Some((key_s, _uri)) = self.focused_server(ws, files) {
                    self.resolve_req = self.send_at(
                        key_s,
                        "completionItem/resolve",
                        raw,
                        LspKind::Resolve(idx),
                        ws.focused_buffer(),
                        revision,
                    );
                }
            }
        }
    }
}

impl LspCoordinator {
    /// Start server `key` as `cmd` in the working directory, announcing `folders` (`None` under the
    /// `RUSE_LSP_ROOT=cwd` kill-switch), its reader and writer on lanes registered with `sched`. A server that
    /// cannot be started (most often: not installed) is reported, as a warning with code
    /// `lsp.spawn_failed` (#773, RFC-0041 N9); its `lsp.spawn_failed` event carries the code and stays the
    /// one log record, shown once a session per key (the N9 guard, RFC-0046 R2). The kind's state is set:
    /// `Starting`, or `Failed { lsp.spawn_failed }`, which is never retried.
    pub(super) fn spawn_server(
        &mut self,
        key: &'static str,
        cmd: std::process::Command,
        folders: Option<Vec<Folder>>,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        #[cfg(test)]
        let cmd = self.fake_server.as_ref().map_or(cmd, |script| {
            let mut fake = std::process::Command::new("sh");
            fake.args(["-c", &script.replace("{key}", key)]);
            fake
        });
        #[cfg(test)]
        let cmd = self
            .fake_program
            .as_ref()
            .map_or(cmd, std::process::Command::new);
        let mut cmd = cmd;
        let program = Path::new(cmd.get_program())
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        // The server runs in the working directory the session started in, not wherever `:cd` went
        // (RFC-0045 R1).
        cmd.current_dir(&self.cwd);
        let pump = sched.pump();
        let (client, report) = LspClient::spawn_with(
            cmd,
            (&self.root_uri, folders),
            &self.env_policy,
            std::env::vars_os(),
            pump.clone(),
        );
        let Some(c) = client else {
            self.note_spawn(key, false, &program);
            if self.spawn_failure_shown.insert(key.to_string()) {
                status.give_logged(Msg::coded(
                    Kind::Warning,
                    format!(
                        "language server {key} failed to start: {program} is not installed, not on \
                         PATH, or not executable"
                    ),
                    crate::codes::LSP_SPAWN_FAILED,
                ));
            }
            return;
        };
        self.note_spawn(key, true, &program);
        sched.register_lsp(key, &pump);
        self.note_env(key, report, status);
        self.lsp.insert(key.to_string(), c);
    }

    /// Keep server `key`'s environment report for `:checkhealth`, and show the credential notice the first
    /// time in the session a server receives such names while the user has not decided (D-077).
    pub(super) fn note_env(
        &mut self,
        key: &str,
        report: crate::child_env::EnvReport,
        status: &mut Status,
    ) {
        if !report.received.is_empty() && !self.env_acknowledged && !self.env_notice_shown {
            self.env_notice_shown = true;
            status.warn(env_notice(key, report.received.len()));
        }
        self.env_reports.insert(key.to_string(), report);
    }
}

/// The URI a server knows the file at `path` by: its canonical path's (#2313), or the path's own when it
/// cannot be resolved.
fn doc_uri(path: &Path) -> String {
    std::fs::canonicalize(path)
        .map(|p| lsp::path_to_uri(&p))
        .unwrap_or_else(|_| lsp::path_to_uri(path))
}
