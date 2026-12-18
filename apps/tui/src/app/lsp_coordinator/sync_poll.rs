//! One pass's LSP work, split by phase: sync the focused buffer to its server ([`LspCoordinator::begin_pass`]),
//! take in the servers' messages (diagnostics, request responses, server `workspace/applyEdit`s) one per
//! scheduler slice ([`LspCoordinator::take_one`], RFC-0038 slice 2) or all at once under the
//! `RUSE_SCHED=tick` kill-switch ([`LspCoordinator::take_all`]), then apply the responses that need
//! `&mut self` once the clients borrow is released and hand the pass's diagnostics to the worker pool
//! ([`LspCoordinator::end_pass`], #2246). The phase order is
//! load-bearing: the sync phase's didChange precedes the ingest, and the completion ingest precedes the
//! live-filter re-request, which precedes the resolve merge and the lazy resolve request.
//!
//! This file holds the pass itself (its state, phase order, deadlines and retirement); the sync phase's
//! spawn and `didOpen` are in `sync_phase`, the ingest's reply dispatch and failure reports in `ingest`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use ruse_core::{DocumentId, DocumentSnapshot, Revision, Stamped, Workspace};

use super::supervisor::Cause;
use super::{LspCoordinator, LspKind};
use crate::app::dispatch::Files;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp;
use crate::lsp::client::Polled;
use crate::sched::{Scheduler, Step};

mod ingest;
mod sync_phase;

/// The responses drained during the pass whose ingest is `&mut self` (`ingest_completion`,
/// `ingest_resolve`), stashed until the ingest is done: the request id, (for resolve) the pum index, and
/// the stamped reply; and the pass's `publishDiagnostics` params, for the worker pool. The windows of the
/// commands the user ran live on the coordinator, across passes (#2249).
#[derive(Default)]
pub(super) struct Drained {
    completions: Vec<(i64, Stamped<lsp::Opaque>)>,
    /// The publishes for the buffers open to a server (the focused one and the others, #778), in arrival
    /// order, each with the server that sent it (RFC-0046 R6a step 5) and the buffer its URI names (#2246).
    publishes: Vec<(String, DocumentId, lsp::Opaque)>,
    /// The publishes for files no such buffer holds: not converted, freed on the worker.
    discard: Vec<lsp::Opaque>,
    /// The buffers open to a server by the decoded path of their URI, built for the pass's first publish
    /// that does not name the focused buffer.
    open_paths: Option<HashMap<PathBuf, Vec<DocumentId>>>,
    resolves: Vec<(i64, usize, Stamped<lsp::Opaque>)>,
    /// The servers that answered `initialize` with an error (RFC-0046 R2 case 2), for `end_pass`.
    pub(super) ended: Vec<(String, Cause)>,
}

impl Drained {
    /// Stash a publish from server `key` for document `id`, as the ingest does (RFC-0046 test 5).
    #[cfg(test)]
    pub(super) fn stash_publish(&mut self, key: &str, id: DocumentId, params: lsp::Opaque) {
        self.publishes.push((key.to_string(), id, params));
    }

    /// Drop the publishes server `key` sent this pass: its client ended (RFC-0046 R6a step 5).
    pub(super) fn drop_publishes(&mut self, key: &str) {
        self.publishes.retain(|(k, _, _)| k != key);
    }

    /// The publishes for the worker pool, without their servers.
    fn take_publishes(&mut self) -> Vec<(DocumentId, lsp::Opaque)> {
        std::mem::take(&mut self.publishes)
            .into_iter()
            .map(|(_, id, params)| (id, params))
            .collect()
    }
}

/// How long past its deadline a request of a server whose ingest lane never empties waits before it is
/// expired anyway (#2362): its reply may be queued there, but a flood that keeps the lane full this long
/// must not hold the timeout off for ever.
pub(super) const LANE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether something due at `deadline` has expired at `now`, its server's ingest lane holding messages or
/// not (`queued`): at the deadline when the lane is empty, else only [`LANE_GRACE`] after it. The one rule
/// for a pending request and a command's edit window (#2249, #2362).
fn expired(deadline: Option<Instant>, now: Instant, queued: bool) -> bool {
    deadline.is_some_and(|d| d <= now && (!queued || d + LANE_GRACE <= now))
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
    /// The message for the requests of an ended server the ingest retired, by server: given in `end_pass`
    /// after the end it follows from when that is settled in the same pass, as one report (#2326).
    pub(super) failed: Vec<(String, Msg)>,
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
        // The completion read and the diagnostics converted on this call's pool, applied before it ends.
        self.settle_completion(ws, files, &mut sched);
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
        // RFC-0050: the servers being stopped first, so the pass that sees a stop end also closes its
        // lanes and starts what waited on it (`restart_due` below, or the sync).
        self.step_stops(now, sched);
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
            failed: Vec::new(),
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
            if let Some(msg) = self.fail_requests_as(key, reason, true) {
                pass.failed.push((key.to_string(), msg));
            }
            return;
        }
        self.fail_requests(key, reason, status);
    }

    /// Retire every request whose deadline ([`LspKind::deadline`]) is not after `now`, unanswered (#2010,
    /// #2362): its pending entry goes, its task is cancelled (reason `deadline`), and the server is sent
    /// `$/cancelRequest` (RFC-0038 slice 4, #1021), as nvim's `request_sync` cancels on its timeout. A late
    /// reply then finds no pending entry and is dropped. `now` is the caller's, so a test drives the
    /// deadline without waiting. The user is told, with code `lsp.request_timeout` (D-082):
    ///
    /// - A command, always, as an error: from then on a server `workspace/applyEdit` no longer answers it
    ///   and is declined.
    /// - Another request the user made, as a warning `{label} timed out: no reply from {server} in {n} s`,
    ///   once per hung server: the newest of a server's due requests is shown, and none of its later ones
    ///   until it replies to anything ([`LspCoordinator::hung`]). The others are logged only.
    /// - Completion and its resolves: never (logged only), as an error reply of theirs is not shown.
    ///
    /// A request of a server whose ingest lane still holds messages is not retired yet: its reply, or the
    /// edit it caused, may be queued there, having arrived in time but not been read (the shared ingest
    /// budget left it, or the loop was blocked or stopped). It expires in the first pass that finds the
    /// lane empty. A request still held behind `initialize` (#2366) was never written, so nothing queued
    /// can answer it: it expires at its deadline, lane or not, and is never written later (#2526).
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
        // Whether request `rid` of `key` may have its reply queued: it was written and the lane holds
        // messages. A held request was not written.
        let lane =
            |key: &str, rid: i64| queued(key) && !self.lsp.get(key).is_some_and(|c| c.holds(rid));
        let lanes: HashMap<(String, i64), bool> = self
            .solicits
            .keys()
            .map(|(k, rid)| ((k.clone(), *rid), lane(k, *rid)))
            .collect();
        // A command's window and its pending entry expire by the same rule, so the user is never told a
        // later edit is declined while its window still takes one.
        self.solicits.retain(|id, s| {
            let answered = s.replied && !s.edited && !lanes[id];
            !answered && !expired(s.deadline, now, lanes[id])
        });
        let mut due: Vec<(u64, String, i64, LspKind)> = self
            .pending
            .iter()
            .filter(|((k, rid), p)| expired(p.deadline, now, lane(k, *rid)))
            .map(|((k, rid), p)| (p.seq, k.clone(), *rid, p.kind))
            .collect();
        due.sort_unstable_by_key(|(seq, ..)| *seq);
        // Per server, the newest due request the user made (other than a command): the one shown.
        let mut shown: HashMap<String, i64> = HashMap::new();
        for (_, key, rid, kind) in &due {
            if kind.label().is_some() && !matches!(kind, LspKind::ExecuteCommand) {
                shown.insert(key.clone(), *rid);
            }
        }
        for (_, key, rid, kind) in due {
            self.cancel(&key, rid, "deadline");
            let secs = kind.deadline().map_or(0, |d| d.as_secs());
            if matches!(kind, LspKind::ExecuteCommand) {
                status.give(Msg::coded(
                    Kind::Error,
                    format!(
                        "command timed out: no reply from {key} in {secs} s; a later edit from it is declined"
                    ),
                    crate::codes::LSP_REQUEST_TIMEOUT,
                ));
                continue;
            }
            let Some(label) = kind.label().filter(|_| shown.get(&key) == Some(&rid)) else {
                self.clear_progress(&key, rid, status);
                continue;
            };
            if !self.hung.insert(key.clone()) {
                self.clear_progress(&key, rid, status);
                continue;
            }
            status.give(Msg::coded(
                Kind::Warning,
                format!("{label} timed out: no reply from {key} in {secs} s"),
                crate::codes::LSP_REQUEST_TIMEOUT,
            ));
        }
    }

    /// Show `text` as the progress of the request just sent (`formatting…`, `completing…`), remembered with
    /// the line's serial so that a timeout which shows nothing can take it off the line (#2362).
    pub(super) fn echo_progress(&mut self, text: String, status: &mut Status) {
        status.echo(text);
        let newest = self
            .pending
            .iter()
            .max_by_key(|(_, p)| p.seq)
            .map(|(k, _)| k.clone());
        self.progress = newest.map(|k| (k, status.serial()));
    }

    /// Request `rid` to server `key` timed out with nothing shown: the line is cleared if it still shows
    /// that request's progress echo, so `renaming → x…` does not stay there with no answer coming.
    fn clear_progress(&mut self, key: &str, rid: i64, status: &mut Status) {
        let ours = self
            .progress
            .as_ref()
            .is_some_and(|((k, r), serial)| k == key && *r == rid && *serial == status.serial());
        if ours {
            status.clear();
            self.progress = None;
        }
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
            // A server being stopped keeps its lanes until its stop is done (RFC-0050): its record
            // takes what it sends, and nothing reaches a buffer or the screen.
            return self.take_stopping(server, pass.now);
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
        self.take_all_stopping(pass.now);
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
    /// anyway (`LspClient::grace_left`, #2213), a pending request reaches its deadline (#2010), a server
    /// whose stdout ended is looked at again for its exit (`LspClient::exit_poll`, #773), or a server being
    /// stopped needs its next step (its grace's end, RFC-0050), in ms:
    /// `Session::poll_ms`'s timer for them. `now` is the session's clock, a test's own (RFC-0046 R11).
    pub(crate) fn wake_ms(&self, now: Instant) -> Option<u64> {
        let deadlines = self
            .pending
            .values()
            .filter_map(|p| p.deadline)
            .map(|d| d.saturating_duration_since(now));
        // A restart already due runs on the next pass, at once (RFC-0046 R3), as does the pass a stop
        // that ended outside a pass start asked for (RFC-0050 `released`).
        if self.restart_wake(now).is_some_and(|d| d.is_zero()) || self.released {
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
            .chain(self.stopping_wake(now))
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
        // An ended server's failed requests whose end is not known yet (its exit grace runs) are told now.
        for (_, msg) in std::mem::take(&mut pass.failed) {
            status.give_logged(msg);
        }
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
            // A timeout shown while it started (a request held before `initialize`) does not hide the
            // first one of the server at work (#2362).
            self.hung.remove(key);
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
        // #2434: the documents under a folder an absorbing add removed this pass are sent again.
        self.refresh_removed_folders(ws);
        let publishes = pass.drained.take_publishes();
        let discard = std::mem::take(&mut pass.drained.discard);
        self.submit_publishes(ws, publishes, discard, sched);
        let (revision, snapshot) = (doc.revision(), doc.bytes());
        self.apply_drained(ws, files, revision, snapshot, pass.drained, sched);
        // What completion let go this pass (and on the keys before it) is freed on the pool (#2353).
        self.flush_trash(ws, sched);
    }

    /// The apply phase, after the drain: hand completion responses to the pool to read (#2353),
    /// refilter or re-request completion for a live-filter keystroke, merge resolve responses, then send
    /// the lazy resolve for the selection.
    fn apply_drained(
        &mut self,
        ws: &Workspace,
        files: &Files,
        revision: Revision,
        snapshot: &[u8],
        drained: Drained,
        sched: &mut Scheduler,
    ) {
        // Leaving Insert mode or the requesting buffer drops the pum and any in-flight request (#1921).
        let insert_doc = Self::insert_doc(ws);
        self.drop_completion_outside_insert(insert_doc);
        for (rid, reply) in drained.completions {
            let fresh = reply.freshness(ws);
            self.submit_completion(rid, fresh, reply.payload, ws, files, sched);
        }
        // Live-filter: a word char / backspace edited the buffer while the pum was open. A complete list is
        // filtered here; an incomplete one is re-requested now the edit is synced (the sync phase's
        // didChange bumped the revision, #2362). One request per pass: it cancels the one still in flight
        // (`$/cancelRequest`, #1021); its reply is judged by `take_completion` (latest id, revision) when
        // taken and by `open_from` (latest id, Insert buffer, cursor in the word) when read (#2353).
        if std::mem::take(&mut self.refilter) {
            self.refilter_completion(ws, files, snapshot, revision);
        }
        // A typed trigger character (#1018), now synced: request at the cursor after it.
        self.send_typed_trigger(ws, files, snapshot, revision);
        // Merge resolve responses (detail/documentation/additionalTextEdits) into the pum item.
        for (rid, idx, reply) in drained.resolves {
            let fresh = reply.freshness(ws);
            self.ingest_resolve(rid, fresh, idx, &reply.payload);
        }
        self.send_pending_resolve(ws, files, revision);
    }

    /// Lazily resolve the selected item (fills detail/docs + auto-import), gated on it carrying `data` and
    /// being unresolved. One request per selection; stale responses dropped by resolve_req + revision.
    /// Sent after the drain, and when a reply read on the pool opens the menu (#2353).
    pub(super) fn send_pending_resolve(
        &mut self,
        ws: &Workspace,
        files: &Files,
        revision: Revision,
    ) {
        if let Some(idx) = self.pending_resolve.take() {
            let raw = self
                .completion
                .as_ref()
                .and_then(|m| m.item(idx))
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
