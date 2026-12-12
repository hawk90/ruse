//! Language-server supervision per kind (RFC-0046, D-087): what the coordinator knows of each server kind
//! across its clients, and the end of a client.
//!
//! A client's end is recorded by the pass only once its cause is known and everything it wrote is in its
//! lane ([`LspClient::end`]): its exit was seen, or its stdout reached EOF and no exit followed within the
//! exit grace. The pass's `end_pass` then retires it whole ([`LspCoordinator::settle_ends`]): its requests
//! fail and their tasks are cancelled, so nothing keyed by its server outlives it; its lanes close before
//! any later pass registers a new client's under the same key; it is dropped, which ends and reaps its
//! process group; and the diagnostics of the documents open to it go, with their conversions in flight and
//! the publishes the pass stashed. Then the kind's state is set.

use std::collections::HashMap;
use std::process::ExitStatus;
use std::time::Instant;

use ruse_core::{DocumentId, ErrorCode, Workspace};

use super::sync_poll::LspPass;
use super::LspCoordinator;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp::client::{exit_parts, is_crash, End};
use crate::lsp::LspClient;
use crate::sched::Scheduler;

/// The state of one server kind (RFC-0046 R7), named after the stability design's `ServiceStatus`
/// (§11.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerState {
    /// Spawned; `initialize` not answered yet.
    Starting,
    /// `initialize` was answered with a result, at `since`.
    Ready { since: Instant },
    /// Exited cleanly or by SIGTERM: never restarted automatically.
    Stopped,
    /// Not started again this session: it crashed, or it could not be spawned (`lsp.spawn_failed`).
    Failed { code: ErrorCode },
}

/// What the coordinator keeps of one server kind across its clients.
#[derive(Debug)]
pub(super) struct Supervised {
    pub(super) state: ServerState,
}

impl Supervised {
    fn new(state: ServerState) -> Supervised {
        Supervised { state }
    }
}

/// Why a client ended (RFC-0046 R2), as the pass recorded it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// Its process exited with this status: a crash or a clean exit, by [`is_crash`].
    Exit(ExitStatus),
    /// Its stdout reached EOF and no exit was seen within the exit grace.
    Silent,
}

impl From<End> for Cause {
    fn from(end: End) -> Cause {
        match end {
            End::Exit(status) => Cause::Exit(status),
            End::Silent => Cause::Silent,
        }
    }
}

/// The supervisor's state by server kind.
pub(super) type States = HashMap<String, Supervised>;

impl LspCoordinator {
    /// Whether kind `key`, which has no client, may be spawned by a sync: only one never started this
    /// session (RFC-0046 R7: the state map is the spawn gate).
    pub(super) fn may_spawn(&self, key: &str) -> bool {
        !self.supervised.contains_key(key)
    }

    /// Kind `key` was spawned (`Starting`), or could not be (`Failed { lsp.spawn_failed }`).
    pub(super) fn note_spawn(&mut self, key: &str, started: bool) {
        let state = if started {
            ServerState::Starting
        } else {
            ServerState::Failed {
                code: crate::codes::LSP_SPAWN_FAILED,
            }
        };
        self.supervised
            .insert(key.to_string(), Supervised::new(state));
    }

    /// Kind `key`'s server answered `initialize` with a result (it was `Starting`).
    pub(super) fn note_ready(&mut self, key: &str, now: Instant) {
        if let Some(s) = self.supervised.get_mut(key) {
            if s.state == ServerState::Starting {
                s.state = ServerState::Ready { since: now };
            }
        }
    }

    /// The pass start's look at every client (RFC-0046 R6a): each whose end is known by `now` is recorded
    /// in `pass`, for `end_pass` to settle.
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
    /// their tasks, close its lanes, drop it (which ends and reaps its process group), clear the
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
        self.note_ends(pass.now, &mut ended);
        for (key, cause) in ended {
            let Some(mut client) = self.lsp.remove(&key) else {
                continue;
            };
            // What it wrote last (a reply, a publish) is taken in first, as `retire` does.
            let polled = client.poll(pass.now);
            let focus = (pass.id, pass.focused_path.as_deref());
            self.ingest(ws, &key, polled, focus, status, &mut pass.drained);
            self.lsp.insert(key.clone(), client);
            self.fail_requests(&key, "language server exited", status);
            self.tasks.cancel_server(&key);
            debug_assert!(
                !self.pending.keys().any(|(k, _)| *k == key)
                    && !self.solicits.keys().any(|(k, _)| *k == key)
                    && !self.tasks.running().any(|t| matches!(
                        &t.kind,
                        crate::sched::TaskKind::LspRequest { server, .. } if *server == key
                    )),
                "nothing of an ended client survives it (RFC-0046 R6a step 2)"
            );
            let Some(client) = self.lsp.remove(&key) else {
                continue;
            };
            let docs = self.docs_of(&key, &client);
            sched.close_lsp(&key);
            drop(client);
            for id in &docs {
                self.diagnostics.remove(*id);
                self.diag_jobs.forget(*id);
            }
            pass.drained.drop_publishes(&key);
            self.settle_state(&key, cause, status);
        }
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

    /// Log the end of kind `key`'s client, tell the user of a crash, and set the kind's state: a crash
    /// fails it for the session; a clean exit (or SIGTERM) stops it.
    fn settle_state(&mut self, key: &str, cause: Cause, status: &mut Status) {
        let crashed = match cause {
            Cause::Exit(exit) => is_crash(exit),
            Cause::Silent => true,
        };
        let shown = crashed.then_some(crate::codes::LSP_SERVER_CRASHED);
        let text = match cause {
            Cause::Exit(exit) => {
                crate::log::lsp_exited(key, exit, shown);
                let (code, signal) = exit_parts(exit);
                format!("language server {key} quit with exit code {code} and signal {signal}")
            }
            Cause::Silent => {
                crate::log::lsp_exited_silent(key, shown);
                format!("language server {key} closed its output and did not exit")
            }
        };
        if let Some(code) = shown {
            status.give_logged(Msg::coded(Kind::Warning, text, code));
        }
        let state = if crashed {
            ServerState::Failed {
                code: crate::codes::LSP_SERVER_CRASHED,
            }
        } else {
            ServerState::Stopped
        };
        self.supervised
            .insert(key.to_string(), Supervised::new(state));
    }
}

#[cfg(test)]
mod tests;
