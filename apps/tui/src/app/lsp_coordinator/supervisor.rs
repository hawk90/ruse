//! Language-server supervision per kind (RFC-0046, D-087): what the coordinator knows of each server kind
//! across its clients, the end of a client, and the restart.
//!
//! A client's end is recorded by the pass only once its cause is known and everything it wrote is in its
//! lane ([`LspClient::end`]): its exit was seen, or its stdout reached EOF and no exit followed within the
//! exit grace; or it answered `initialize` with an error. The pass's `end_pass` then retires it whole
//! ([`LspCoordinator::settle_ends`]): its requests fail and their tasks are cancelled, so nothing keyed by
//! its server outlives it; it moves into a stop record, which ends and reaps its process group without
//! blocking the loop and closes its lanes once it is done, before any later pass registers a new client's
//! under the same key (RFC-0050); and the diagnostics of the documents open
//! to it go, with their conversions in flight and the publishes the pass stashed. Then the kind's state is
//! set: a crash is restarted on the next pass, then after 1 s, 5 s and 15 s ([`BACKOFF`]), and the fifth
//! fails the kind for the session ([`FAIL_AT`]); the count decays by one per 3 minutes Ready ([`DECAY`]).
//! A later pass's start restarts a kind whose deadline is due ([`LspCoordinator::restart_due`]), with the
//! folders it had, and reopens the documents that were open to it ([`LspCoordinator::reopen_docs`]).

use std::collections::HashMap;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use ruse_core::{BufferKind, DocumentId, ErrorCode, Workspace};

use super::sync_poll::LspPass;
use super::{LspCoordinator, Place};
use crate::app::dispatch::Files;
use crate::app::messages::{ErrorReport, Kind, Msg, Status};
use crate::lsp::client::{exit_parts, is_crash, End};
use crate::lsp::roots::Folder;
use crate::lsp::{self, LspClient};
use crate::sched::Scheduler;

/// The wait before each restart of a run, by the crash count after the crash (RFC-0046 R3): the next
/// pass, then 1 s, 5 s and 15 s. Fixed, with no config key (Q1).
pub(super) const BACKOFF: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(15),
];

/// The crash count that fails a kind for the session (`lsp.server_disabled`).
pub(super) const FAIL_AT: u32 = 5;

/// The Ready time that takes one crash off the count (RFC-0046 R4).
pub(super) const DECAY: Duration = Duration::from_secs(180);

/// The state of one server kind (RFC-0046 R7), named after the stability design's `ServiceStatus`
/// (§11.1; no `Degraded`: a degraded server is not supervised, and the crash edge goes from `Ready` to
/// `Recovering`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerState {
    /// Spawned by first use (or a file load after a stop); `initialize` not answered yet.
    Starting,
    /// `initialize` was answered with a result, at `since`.
    Ready { since: Instant },
    /// Crashed, `attempt` crashes into its run: restarted at `due`; `None` once due (restarted and not
    /// Ready yet, or waiting for a document of the kind to be synced).
    Recovering { attempt: u32, due: Option<Instant> },
    /// Exited cleanly or by SIGTERM, or stopped by `:lsp stop` (#2395): never restarted automatically; a
    /// file loaded after it starts it.
    Stopped,
    /// Not started again by a sync or a load this session: `lsp.server_disabled` after [`FAIL_AT`]
    /// crashes, or `lsp.spawn_failed`.
    Failed { code: ErrorCode },
    /// Turned off by `:lsp disable` (#2395): not started by a sync, a load or a restart this session
    /// until `:lsp enable`; kept across `:untrust`.
    Disabled,
}

/// What the coordinator keeps of one server kind across its clients (RFC-0046 R7).
#[derive(Debug)]
pub(super) struct Supervised {
    pub(super) state: ServerState,
    /// The decaying crash count (R4), as of the last crash.
    pub(super) crashes: u32,
    /// Every crash of the kind this session (`:checkhealth`).
    pub(super) session_crashes: u32,
    /// The documents still to reopen to the kind's next client (R6b), from its last client's end until
    /// each is opened to the new one.
    pub(super) reopen: Vec<DocumentId>,
    /// The last client's workspace folders, sent in the next `initialize` (D-086; `None` under the
    /// `RUSE_LSP_ROOT=cwd` kill-switch or before a first end).
    pub(super) folders: Option<Vec<Folder>>,
    /// The load stamp when the kind stopped: a file loaded after it starts it again (R6c).
    pub(super) stopped_at: u64,
    /// The program a failed spawn named (`:checkhealth`).
    pub(super) program: String,
}

impl Supervised {
    fn new(state: ServerState) -> Supervised {
        Supervised {
            state,
            crashes: 0,
            session_crashes: 0,
            reopen: Vec::new(),
            folders: None,
            stopped_at: 0,
            program: String::new(),
        }
    }

    /// The crash count at `now` after decay (R4): one less per full [`DECAY`] the current client has been
    /// Ready.
    pub(super) fn crashes_at(&self, now: Instant) -> u32 {
        match self.state {
            ServerState::Ready { since } => {
                let ready = now.saturating_duration_since(since).as_secs() / DECAY.as_secs();
                self.crashes
                    .saturating_sub(u32::try_from(ready).unwrap_or(u32::MAX))
            }
            _ => self.crashes,
        }
    }

    /// A crash seen at `now` (R3, R4): the count decays, then counts it; the kind is restarted after its
    /// [`BACKOFF`], or fails at [`FAIL_AT`].
    pub(super) fn on_crash(&mut self, now: Instant) -> Crash {
        let before = self.crashes_at(now);
        self.crashes = before + 1;
        self.session_crashes += 1;
        let attempt = self.crashes;
        let failed = attempt >= FAIL_AT;
        let delay = BACKOFF
            .get(attempt as usize - 1)
            .copied()
            .unwrap_or(Duration::ZERO);
        self.state = if failed {
            ServerState::Failed {
                code: crate::ui::codes::LSP_SERVER_DISABLED,
            }
        } else {
            ServerState::Recovering {
                attempt,
                due: Some(now + delay),
            }
        };
        Crash {
            first: before == 0,
            failed,
        }
    }

    /// Whether a restart is due at `now`. Never while the kind is `held`, its old server still being
    /// stopped (RFC-0050, D-087: one live process per kind): the deadline is kept, not spent, so the
    /// restart runs in the pass that sees the stop end.
    pub(super) fn due(&self, now: Instant, held: bool) -> bool {
        !held && matches!(self.state, ServerState::Recovering { due: Some(d), .. } if d <= now)
    }

    /// How long until the restart is due (zero once it is), for the loop's timer; none while the kind is
    /// `held` (its stop's own deadlines and its reaper job wake the loop, so a held restart never spins it).
    pub(super) fn wake(&self, now: Instant, held: bool) -> Option<Duration> {
        match self.state {
            ServerState::Recovering { due: Some(d), .. } if !held => {
                Some(d.saturating_duration_since(now))
            }
            _ => None,
        }
    }
}

/// What one crash decided (R5): whether it starts a run (the one shown) and whether it failed the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Crash {
    pub(super) first: bool,
    pub(super) failed: bool,
}

/// Why a client ended (RFC-0046 R2), as the pass recorded it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// Its process exited with this status: a crash or a clean exit, by [`is_crash`].
    Exit(ExitStatus),
    /// Its stdout reached EOF and no exit was seen within the exit grace.
    Silent,
    /// It sent a message that could not be framed (#2367): its reader stopped.
    Malformed,
    /// It answered `initialize` with an error (its JSON-RPC code and message).
    InitError {
        rpc_code: Option<i64>,
        message: String,
    },
}

impl From<End> for Cause {
    fn from(end: End) -> Cause {
        match end {
            End::Exit(status) => Cause::Exit(status),
            End::Silent => Cause::Silent,
            End::Malformed => Cause::Malformed,
        }
    }
}

/// The supervisor's state by server kind.
pub(super) type States = HashMap<String, Supervised>;

impl LspCoordinator {
    /// Whether kind `key`, which has no client, may be spawned by the sync of its file `load` stamp
    /// (RFC-0046 R7: the state map is the spawn gate): one never started this session; one whose restart
    /// came due with no document of it left to start it with (R6b); and a stopped one, for a file loaded
    /// after it stopped (R6c). Never a failed kind, nor one waiting out its backoff.
    pub(super) fn may_spawn(&self, key: &str, load: u64) -> bool {
        match self.supervised.get(key).map(|s| (s.state, s.stopped_at)) {
            None | Some((ServerState::Recovering { due: None, .. }, _)) => true,
            Some((ServerState::Stopped, at)) => load > at,
            Some(_) => false,
        }
    }

    /// The folders a new client of kind `key` is told about in `initialize` when the kind had a client
    /// before (D-086: the list it had; the kill-switch's `None` stays `None`); `None` when it had none.
    pub(super) fn restart_folders(&self, key: &str) -> Option<Option<Vec<Folder>>> {
        let s = self.supervised.get(key)?;
        s.folders
            .as_ref()
            .map(|f| (!self.root_switch).then(|| f.clone()))
    }

    /// Kind `key` was spawned, or could not be (`Failed { lsp.spawn_failed }`, naming `program`). A
    /// restarted kind stays `Recovering` until it is Ready; a first start, or a stopped kind started by a
    /// load, is `Starting` with a count of 0.
    pub(super) fn note_spawn(&mut self, key: &str, started: bool, program: &str) {
        let s = self
            .supervised
            .entry(key.to_string())
            .or_insert_with(|| Supervised::new(ServerState::Starting));
        if !started {
            s.state = ServerState::Failed {
                code: crate::ui::codes::LSP_SPAWN_FAILED,
            };
            s.program = program.to_string();
            return;
        }
        if !matches!(s.state, ServerState::Recovering { .. }) {
            s.state = ServerState::Starting;
            s.crashes = 0;
        }
    }

    /// Kind `key`'s server answered `initialize` with a result.
    pub(super) fn note_ready(&mut self, key: &str, now: Instant) {
        if let Some(s) = self.supervised.get_mut(key) {
            if matches!(
                s.state,
                ServerState::Starting | ServerState::Recovering { .. }
            ) {
                s.state = ServerState::Ready { since: now };
            }
        }
    }

    /// Whether a request to kind `key` about a buffer whose document was never opened to it is answered
    /// without a server reply (RFC-0046 R5): its client is present but no longer answers (it ended or
    /// stopped reading, and is not yet retired: [`crate::lsp::client::LspClient::silent_reason`]), or it has no client and its
    /// supervised state is the answer ([`LspCoordinator::unanswered`]): it ran and crashed (`Recovering`,
    /// or `Failed` after [`FAIL_AT`] crashes), was stopped, or was disabled. A kind that never ran (no
    /// state, or a spawn that failed) has no answer of its own: the buffer has no language server. Whether
    /// a document was opened to its last client does not matter (#2531): a server that died before the
    /// `didOpen` is answered as one that died after it, also while its end is still being retired.
    pub(super) fn answers_by_state(&self, key: &str) -> bool {
        if let Some(client) = self.lsp.get(key) {
            return !client.answers();
        }
        match self.supervised.get(key).map(|s| s.state) {
            Some(ServerState::Recovering { .. } | ServerState::Stopped | ServerState::Disabled) => {
                true
            }
            Some(ServerState::Failed { code }) => code == crate::ui::codes::LSP_SERVER_DISABLED,
            Some(ServerState::Starting | ServerState::Ready { .. }) | None => false,
        }
    }

    /// Why a request to kind `key` that has no client to answer it was not sent (RFC-0046 R5): the reason
    /// by the kind's state.
    pub(super) fn unanswered(&self, key: &str) -> String {
        match self.supervised.get(key).map(|s| s.state) {
            Some(ServerState::Stopped) => format!("language server stopped; :lsp restart {key}"),
            Some(ServerState::Failed { .. }) => {
                format!("language server disabled; :lsp restart {key}")
            }
            Some(ServerState::Disabled) => format!("language server disabled; :lsp enable {key}"),
            _ => "language server exited".to_string(),
        }
    }

    /// How long until the next restart is due, for `wake_ms` (zero once one is: the next pass runs at
    /// once, R3).
    pub(super) fn restart_wake(&self, now: Instant) -> Option<Duration> {
        self.supervised
            .iter()
            .filter_map(|(k, s)| s.wake(now, self.held(k)))
            .min()
    }

    /// Every document a kind still owes a reopen (the lifecycle walker, RFC-0040 R3).
    pub(super) fn reopen_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.supervised
            .values()
            .flat_map(|s| s.reopen.iter().copied())
    }

    /// Document `id` was wiped: it is no longer reopened to any kind.
    pub(super) fn forget_reopen(&mut self, id: DocumentId) {
        for s in self.supervised.values_mut() {
            s.reopen.retain(|d| *d != id);
        }
    }

    /// The pass start's look at every client (RFC-0046 R6a): each whose end is known by `now` is recorded
    /// in `ended`, for `end_pass` to settle.
    pub(super) fn note_ends(&self, now: Instant, ended: &mut Vec<(String, Cause)>) {
        for (key, client) in &self.lsp {
            if let Some(end) = client.end(now) {
                if !ended.iter().any(|(k, _)| k == key) {
                    ended.push((key.clone(), end.into()));
                }
            }
        }
    }

    /// Settle every client whose end `pass` recorded (RFC-0046 R6a, steps 1-6), in `end_pass` once the
    /// ingest gave the client map back: take in what is left in its lane, fail its requests and cancel
    /// their tasks, stop it without blocking the loop (its lanes close once the stop is done), clear the
    /// diagnostics of the documents open to it (with their conversions in flight and the publishes
    /// stashed this pass), and set the kind's state.
    pub(super) fn settle_ends(
        &mut self,
        ws: &Workspace,
        pass: &mut LspPass,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        // The ingest's polls may have seen an exit since the pass began: nothing would wake the loop for
        // it again (its EOF was taken, so neither the exit look nor the grace timer runs).
        let mut ended = std::mem::take(&mut pass.ended);
        ended.append(&mut pass.drained.ended);
        self.note_ends(pass.now, &mut ended);
        for (key, cause) in ended {
            let Some(mut client) = self.lsp.remove(&key) else {
                continue;
            };
            // What it wrote last (a reply, a publish) is taken in first, as `retire` does.
            let polled = client.poll(pass.now);
            let focus = (pass.id, pass.focused_path.as_deref());
            self.ingest(ws, &key, polled, focus, status, &mut pass.drained);
            pass.drained.ended.clear();
            // A silent or malformed end is logged (`lsp.exited`, `lsp.frame_error`) by `settle_state`, not
            // again by the drop.
            if matches!(cause, Cause::Silent | Cause::Malformed) {
                client.note_end_logged();
            }
            self.lsp.insert(key.clone(), client);
            let reason = match cause {
                Cause::Malformed => crate::lsp::client::MALFORMED_REASON,
                _ => "language server exited",
            };
            let mut failed = self.retire_client(&key, reason, true, sched);
            // The ingest may have failed them already, once the server's lane ran dry.
            if let Some(i) = pass.failed.iter().position(|(k, _)| *k == key) {
                failed = failed.or(Some(pass.failed.remove(i).1));
            }
            pass.drained.drop_publishes(&key);
            // One report (RFC-0041 `ErrorReport`, #2326): the end, when it is shown, is the cause and the
            // only row on the line (nvim 0.13 shows one message; no hit-enter prompt takes the keys being
            // typed), and the request it failed is kept in `:messages` behind it.
            let mut links = self.settle_state(&key, cause, pass.now);
            links.extend(failed);
            if let Some(report) = ErrorReport::of(links) {
                status.report_cause_logged(report);
            }
        }
    }

    /// R6a steps 1-5 for kind `key`'s client, shared by a settled end and a restart the user asked for
    /// (R8): fail its requests with `reason` (one message when `show`, else logged only; handed back for
    /// the caller to give) and cancel their tasks; drop the edits it asked for that wait to be applied, as nothing could answer them; close its
    /// lanes, once its stop is done, before any later pass registers a new client's under the same key (it
    /// moves into a stop record, which ends and reaps its process group, RFC-0050); keep its folders and the documents open to it for the restart; and clear
    /// the diagnostics, with their conversions in flight, of every document the kind may have published
    /// for (any of its `lsp_docs` entries, whichever client opened it, and its reopen list).
    pub(super) fn retire_client(
        &mut self,
        key: &str,
        reason: &str,
        show: bool,
        sched: &mut Scheduler,
    ) -> Option<Msg> {
        let (failed, client) = self.detach_client(key, reason, show);
        if let Some(client) = client {
            // Stopped without blocking the loop (RFC-0050): its record closes its lanes once the stop is
            // done, as a closed lane's writer thread drops what is still queued (#2361).
            self.begin_stop(vec![(key.to_string(), client)], sched);
        }
        failed
    }

    /// [`LspCoordinator::retire_client`] but for the stop and the lanes: everything else is done for
    /// kind `key`, and its client is handed back for the caller to stop (with others, in one
    /// stop record sharing each grace, #1016), whose end closes the kind's lanes (#2361).
    pub(super) fn detach_client(
        &mut self,
        key: &str,
        reason: &str,
        show: bool,
    ) -> (Option<Msg>, Option<LspClient>) {
        let failed = self.fail_requests_as(key, reason, show);
        self.tasks.cancel_server(key);
        self.pending_server_edits.retain(|se| se.key != key);
        debug_assert!(
            !self.pending.keys().any(|(k, _)| k == key)
                && !self.solicits.keys().any(|(k, _)| k == key)
                && !self.pending_server_edits.iter().any(|se| se.key == key)
                && !self.tasks.running().any(|t| matches!(
                    &t.kind,
                    crate::sched::TaskKind::LspRequest { server, .. } if *server == key
                )),
            "nothing of an ended client survives it (RFC-0046 R6a step 2)"
        );
        let Some(client) = self.lsp.remove(key) else {
            return (failed, None);
        };
        let docs = self.docs_of(key, &client);
        let folders = client.folders().map(<[Folder]>::to_vec);
        let s = self
            .supervised
            .entry(key.to_string())
            .or_insert_with(|| Supervised::new(ServerState::Starting));
        // With the documents a client that ended before they were reopened to it still owes.
        for id in docs {
            if !s.reopen.contains(&id) {
                s.reopen.push(id);
            }
        }
        s.folders = Some(folders.unwrap_or_default());
        let mut clear = s.reopen.clone();
        clear.extend(
            self.lsp_docs
                .iter()
                .filter(|(_, d)| d.server == key)
                .map(|(id, _)| *id),
        );
        for id in clear {
            self.diagnostics.remove(id);
            self.diag_jobs.forget(id);
        }
        (failed, Some(client))
    }

    /// The documents open to `client` of kind `key`, by id.
    fn docs_of(&self, key: &str, client: &LspClient) -> Vec<DocumentId> {
        let mut docs: Vec<DocumentId> = self
            .lsp_docs
            .iter()
            .filter(|(_, d)| d.server == key && d.client_gen == client.generation())
            .map(|(id, _)| *id)
            .collect();
        docs.sort_unstable();
        docs
    }

    /// Count the end of kind `key`'s client at `now`, set the kind's state, log the end once, and hand
    /// back what the user is told (RFC-0046 R5): the first crash of a run, and the crash that fails the
    /// kind. A clean exit (or SIGTERM) stops the kind, logged only.
    fn settle_state(&mut self, key: &str, cause: Cause, now: Instant) -> Vec<Msg> {
        let s = self
            .supervised
            .get_mut(key)
            .expect("settle_ends made the entry");
        let crashed = match &cause {
            Cause::Exit(exit) => is_crash(*exit),
            Cause::Silent | Cause::Malformed | Cause::InitError { .. } => true,
        };
        let crash = if crashed {
            Some(s.on_crash(now))
        } else {
            s.state = ServerState::Stopped;
            s.stopped_at = crate::app::dispatch::last_load();
            None
        };
        let first = crash.is_some_and(|c| c.first);
        let failed = crash.is_some_and(|c| c.failed);
        let shown_crash = match &cause {
            Cause::InitError { .. } => crate::ui::codes::LSP_REQUEST_FAILED,
            Cause::Exit(_) | Cause::Silent => crate::ui::codes::LSP_SERVER_CRASHED,
            Cause::Malformed => crate::ui::codes::LSP_FRAME_ERROR,
        };
        // The one record carries the code it was shown with (D-082): the failing crash's is the disable.
        let record = if failed {
            Some(crate::ui::codes::LSP_SERVER_DISABLED)
        } else {
            first.then_some(shown_crash)
        };
        let (text, kind) = match &cause {
            Cause::Exit(exit) => {
                crate::observe::log::lsp_exited(key, *exit, record);
                let (code, signal) = exit_parts(*exit);
                (
                    format!("language server {key} quit with exit code {code} and signal {signal}"),
                    Kind::Warning,
                )
            }
            Cause::Silent => {
                crate::observe::log::lsp_exited_silent(key, record);
                (
                    format!("language server {key} closed its output and did not exit"),
                    Kind::Warning,
                )
            }
            Cause::Malformed => {
                crate::observe::log::lsp_frame_error(key, record);
                (
                    format!("language server {key} sent a malformed message"),
                    Kind::Warning,
                )
            }
            Cause::InitError { rpc_code, message } => {
                crate::observe::log::lsp_request_failed(key, "lsp.initialize", *rpc_code, record);
                (
                    format!("language server {key} failed to initialize: {message}"),
                    Kind::Error,
                )
            }
        };
        let mut links = Vec::new();
        if first {
            links.push(Msg::coded(kind, text, shown_crash));
        }
        if failed {
            links.push(Msg::coded(
                Kind::Warning,
                format!(
                    "language server {key} disabled after {FAIL_AT} crashes; :lsp restart {key} to \
                     retry"
                ),
                crate::ui::codes::LSP_SERVER_DISABLED,
            ));
        }
        links
    }

    /// The pass start's restarts (RFC-0046 R6b), before the focused buffer's sync: each kind whose
    /// deadline is due at `now` is started again, while the workspace is trusted, when one of the
    /// documents that were open to it still exists and passes the trust filter. Otherwise the kind waits,
    /// due, for the next sync of a file of its kind ([`LspCoordinator::may_spawn`]).
    pub(super) fn restart_due(
        &mut self,
        ws: &Workspace,
        files: &Files,
        now: Instant,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        let mut due: Vec<String> = self
            .supervised
            .iter()
            .filter(|(k, s)| s.due(now, self.held(k)))
            .map(|(k, _)| k.clone())
            .collect();
        due.sort_unstable();
        for key in due {
            let Some(s) = self.supervised.get_mut(&key) else {
                continue;
            };
            if let ServerState::Recovering { attempt, .. } = s.state {
                s.state = ServerState::Recovering { attempt, due: None };
            }
            let reopen = s.reopen.clone();
            let live = reopen
                .iter()
                .any(|id| self.trusted.is_some() && self.starts(ws, files, *id, &key));
            if live && !self.lsp.contains_key(&key) {
                self.restart(&key, status, sched);
            }
        }
    }

    /// Start kind `key` again after its client ended, with the folders that client had, and log it
    /// (`lsp.restarted`: the attempt, 0 for one the user asked for, the wait it served, and `manual`).
    pub(super) fn restart(&mut self, key: &str, status: &mut Status, sched: &mut Scheduler) {
        let Some((key, cmd)) = lsp::server_for_key(key) else {
            return;
        };
        let attempt = match self.supervised.get(key).map(|s| s.state) {
            Some(ServerState::Recovering { attempt, .. }) => attempt,
            _ => 0,
        };
        // Attempt 0 is the restart the user asked for (R8).
        let manual = attempt == 0;
        let delay = attempt
            .checked_sub(1)
            .and_then(|i| BACKOFF.get(i as usize))
            .copied()
            .unwrap_or(Duration::ZERO);
        let folders = self.restart_folders(key).unwrap_or_else(|| {
            (!self.root_switch).then(|| vec![Folder::new(self.cwd_canon.clone())])
        });
        self.spawn_server(key, cmd, folders, status, sched);
        // Logged once it started: a spawn that failed is `lsp.spawn_failed` and `Failed`.
        if self.lsp.contains_key(key) {
            crate::observe::log::lsp_restarted(key, attempt, delay, manual);
        }
    }

    /// Whether document `id` may start kind `key` again: it is reopenable and its file lies inside a
    /// trusted root. A library file is reopened to a server started for another document, but never
    /// starts one itself (RFC-0045 R3).
    fn starts(&mut self, ws: &Workspace, files: &Files, id: DocumentId, key: &str) -> bool {
        self.reopenable(ws, files, id, key).is_some()
            && files
                .get(&id)
                .map(|bf| bf.path.clone())
                .is_some_and(|p| self.file_place(id, &p) == Place::Root)
    }

    /// Document `id` as it can be reopened to kind `key` now (RFC-0046 R6b): it exists, is `Normal`, its
    /// file is still of that kind and inside a trusted root or under a library location of that kind
    /// (INV-TRUST-1, RFC-0045 R3). Its language id.
    fn reopenable(
        &mut self,
        ws: &Workspace,
        files: &Files,
        id: DocumentId,
        key: &str,
    ) -> Option<&'static str> {
        let doc = ws.document(id)?;
        let bf = files.get(&id)?;
        let (k, _, lang) = bf
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext)?;
        let path = bf.path.clone();
        (doc.kind() == BufferKind::Normal && k == key && self.file_trusted(id, &path))
            .then_some(lang)
    }

    /// Open the documents each kind's last client had open to its new one (RFC-0046 R6b step 3): the
    /// focused one first, then by id, each with its current text and a fresh record (RFC-0044: the
    /// version and the last-sent text are per client). One no longer reopenable leaves the list. While
    /// the new client's write queue is half full the rest wait on the list for a later pass, as an
    /// unfocused sync's budget does (#783).
    pub(super) fn reopen_docs(&mut self, ws: &Workspace, files: &Files, focused: DocumentId) {
        if self.trusted.is_none() {
            return;
        }
        let mut kinds: Vec<String> = self
            .supervised
            .iter()
            .filter(|(k, s)| {
                !s.reopen.is_empty() && self.lsp.get(*k).is_some_and(LspClient::answers)
            })
            .map(|(k, _)| k.clone())
            .collect();
        kinds.sort_unstable();
        for key in kinds {
            let Some(mut list) = self
                .supervised
                .get_mut(&key)
                .map(|s| std::mem::take(&mut s.reopen))
            else {
                continue;
            };
            if let Some(i) = list.iter().position(|d| *d == focused) {
                let id = list.remove(i);
                list.insert(0, id);
            }
            let mut rest = Vec::new();
            for id in list {
                let full = self
                    .lsp
                    .get(&key)
                    .is_none_or(|c| c.queued().1 >= crate::lsp::writer::WRITE_QUEUE_BYTES / 2);
                if full {
                    rest.push(id);
                    continue;
                }
                let Some(lang) = self.reopenable(ws, files, id, &key) else {
                    continue;
                };
                let (Some(doc), Some(bf)) = (ws.document(id), files.get(&id)) else {
                    continue;
                };
                let generation = self.lsp.get(&key).map(LspClient::generation);
                let open = self
                    .lsp_docs
                    .get(&id)
                    .is_some_and(|d| d.server == key && Some(d.client_gen) == generation);
                if !open {
                    let key = lsp::server_for_key(&key).map_or("", |(k, _)| k);
                    self.open_doc(ws, id, key, lang, bf, &doc.snapshot());
                }
            }
            if let Some(s) = self.supervised.get_mut(&key) {
                s.reopen = rest;
            }
        }
    }

    /// `:checkhealth`'s server rows (RFC-0046 R9): per kind with state, its state against the clock
    /// `now`, and whether it warns.
    pub(crate) fn server_health(&self, now: Instant) -> Vec<crate::app::health::LspServer> {
        let mut rows: Vec<crate::app::health::LspServer> = self
            .supervised
            .iter()
            .map(|(key, s)| {
                let (detail, warn) = match s.state {
                    ServerState::Starting => ("starting".to_string(), false),
                    ServerState::Ready { .. } => (
                        format!(
                            "ready; crash count {} ({} this session)",
                            s.crashes_at(now),
                            s.session_crashes
                        ),
                        false,
                    ),
                    ServerState::Recovering { attempt, due } => (
                        match due {
                            Some(d) => format!(
                                "recovering: attempt {attempt}, next start in {:.1} s",
                                d.saturating_duration_since(now).as_secs_f64()
                            ),
                            None => format!("recovering: attempt {attempt}, starting"),
                        },
                        true,
                    ),
                    ServerState::Stopped => (
                        format!("stopped: exited cleanly; :lsp restart {key}"),
                        false,
                    ),
                    ServerState::Disabled => (
                        format!("disabled by :lsp disable; :lsp enable {key}"),
                        false,
                    ),
                    ServerState::Failed { code } if code == crate::ui::codes::LSP_SPAWN_FAILED => (
                        format!(
                            "failed: {} is not installed, not on PATH, or not executable \
                             (lsp.spawn_failed)",
                            s.program
                        ),
                        true,
                    ),
                    ServerState::Failed { code } => (
                        format!(
                            "failed: disabled after {FAIL_AT} crashes ({}); :lsp restart {key}",
                            code.as_str()
                        ),
                        true,
                    ),
                };
                // RFC-0050: its old server is still being stopped; what follows waits for that.
                let detail = if self.held(key) {
                    format!("stopping; then {detail}")
                } else {
                    detail
                };
                crate::app::health::LspServer {
                    server: key.clone(),
                    detail,
                    warn,
                }
            })
            .collect();
        // A kind being stopped with no state left (`:untrust` cleared it).
        for key in self.stopping_kinds() {
            if !self.supervised.contains_key(&key) {
                rows.push(crate::app::health::LspServer {
                    server: key,
                    detail: "stopping".to_string(),
                    warn: false,
                });
            }
        }
        rows.sort_by(|a, b| a.server.cmp(&b.server));
        rows
    }
}

mod command;
#[cfg(all(test, unix))]
mod lifecycle_tests;
#[cfg(all(test, unix))]
mod stop_tests;
#[cfg(test)]
mod tests;
