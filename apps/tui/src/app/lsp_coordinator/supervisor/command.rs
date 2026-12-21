//! `:lsp {sub} [name …]` (RFC-0046 R8, #2395) and `M-x eglot-reconnect`: restart, stop, enable or disable
//! language server kinds, with nvim 0.13's errors (`runtime/lua/vim/_core/ex_cmd.lua`; nvim is evidence,
//! D-088). A name is a server kind (`rust-analyzer`), as nvim's is a config's or client's name. Each name
//! that fails gives its own error, and they show as the rows of one message (RFC-0041 `ErrorReport`), as
//! nvim echoes one per name. A success says nothing, as in nvim.
//!
//! Recorded deviations from nvim 0.13: `restart` also takes a kind that has no client (recovering, stopped
//! or failed), as restarting it is the purpose (R8), but not a disabled one; `stop` also takes a kind that
//! waits out a restart backoff, and cancels it; `enable` with no name takes the focused buffer's file
//! extension for nvim's `'filetype'`, which ruse does not have.

use std::time::Instant;

use ruse_core::Workspace;

use super::{ServerState, Supervised};
use crate::app::dispatch::Files;
use crate::app::lsp_coordinator::LspCoordinator;
use crate::app::messages::{ErrorReport, Kind, Msg, Status};
use crate::input::LspSub;
use crate::lsp;
use crate::sched::Scheduler;

/// E5805: no name, and no client for the focused buffer.
const NO_CLIENT_HERE: &str = "E5805: No clients attached to current buffer";

impl LspCoordinator {
    /// `:lsp {sub}` with a subcommand nvim does not have: nvim 0.13's E5800 (R8, #2344).
    pub(crate) fn bad_subcommand(sub: &str, status: &mut Status) {
        status.error(format!("E5800: Invalid :lsp subcommand: {sub}"));
    }

    /// `:lsp {sub} [name …]`.
    pub(crate) fn lsp_cmd(
        &mut self,
        sub: LspSub,
        names: &[String],
        ws: &Workspace,
        files: &Files,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        match sub {
            LspSub::Restart => self.restart_cmd(names, ws, files, status, sched),
            LspSub::Stop => self.stop_cmd(names, ws, status, sched),
            LspSub::Enable => self.enable_cmd(names, ws, files, status),
            LspSub::Disable => self.disable_cmd(names, ws, status, sched),
        }
    }

    /// Restart each named kind, or the focused buffer's kind, now: its count goes to 0 and it is spawned
    /// on the next pass (R6b), a live client first retired with its requests failed quietly (the clients
    /// stopped together, in one shared grace, #1016). Accepted in every state but disabled, as restarting
    /// a stopped or failed kind is the purpose. A name with no state (and no old server still being
    /// stopped), or a disabled one, nvim 0.13's E5806; no name and none for the focused buffer, E5805 (#2344). Untrusted, no server runs, which is
    /// nvim's case of no client (#2460): the untrusted notice says why, then E5805 or E5806 for each name,
    /// as the rows of one message (as `:lsp enable` gives the notice before its errors).
    pub(crate) fn restart_cmd(
        &mut self,
        names: &[String],
        ws: &Workspace,
        files: &Files,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        if self.trusted.is_none() {
            let mut links = vec![Msg::new(Kind::Warning, self.refusal(ws, files).0)];
            if names.is_empty() {
                links.push(Msg::error(NO_CLIENT_HERE));
            }
            links.extend(names.iter().map(|n| no_client_named(n)));
            give(links, status);
            return;
        }
        // A kind with no state whose old server is still being stopped (`:untrust`, then `:trust`, cleared
        // its state) is restartable too: the restart hurries the stop (RFC-0050 Q3), and the next sync of a
        // file of the kind starts it, as `:trust` starts a kind with no state.
        let restartable = |c: &LspCoordinator, k: &str| match c.supervised.get(k) {
            Some(s) => s.state != ServerState::Disabled,
            None => c.held(k),
        };
        if names.is_empty() {
            let focused = focused_kind(ws, files).unwrap_or_default();
            if !restartable(self, focused) {
                status.error(NO_CLIENT_HERE);
                return;
            }
            self.restart_kinds(&[focused.to_string()], Instant::now(), sched);
            return;
        }
        let (keys, errors): (Vec<&String>, Vec<&String>) =
            names.iter().partition(|n| restartable(self, n));
        let keys: Vec<String> = keys.into_iter().cloned().collect();
        self.restart_kinds(&keys, Instant::now(), sched);
        give(
            errors
                .into_iter()
                .map(|n| no_client_named(n.as_str()))
                .collect(),
            status,
        );
    }

    /// R8's effect on each kind of `keys` at `now`: a live client is retired as R6a steps 1-5 do, its
    /// requests failed quietly (`language server restarted`, logged, not shown), the clients stopped
    /// together; then the kind is `Recovering` at attempt 0, due now, with a count of 0, so the next pass
    /// starts it (`lsp.restarted` with `manual = true`). A pending deadline is replaced. A spawn that fails
    /// shows N9 again.
    pub(in crate::app::lsp_coordinator) fn restart_kinds(
        &mut self,
        keys: &[String],
        now: Instant,
        sched: &mut Scheduler,
    ) {
        // Q3 (RFC-0050): a kind already being stopped is hurried; the restart waits for its end.
        self.hurry_stops(keys, now);
        self.retire_together(keys, "language server restarted", sched);
        for key in keys {
            self.spawn_failure_shown.remove(key);
            if let Some(s) = self.supervised.get_mut(key) {
                s.crashes = 0;
                s.state = ServerState::Recovering {
                    attempt: 0,
                    due: Some(now),
                };
            }
        }
    }

    /// `:lsp stop [name …]` (#2395): stop each named kind's server, or the focused buffer's, as `:lsp
    /// restart` retires one (`shutdown`, then `exit`, the servers together in one bounded grace, #1016),
    /// its requests failing quietly (`language server stopped`). The kind is then `Stopped`: a file of its
    /// kind loaded after it starts it again (R6c), as a buffer nvim opens after a stop starts its client. A
    /// kind waiting out a backoff stops too (its restart is cancelled). A name with no server is E5806; no
    /// name and no server for the focused buffer, E5805.
    fn stop_cmd(
        &mut self,
        names: &[String],
        ws: &Workspace,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        if names.is_empty() {
            match self.attached_kind(ws) {
                Some(key) => self.stop_kinds(&[key], ServerState::Stopped, sched),
                None => status.error(NO_CLIENT_HERE),
            }
            return;
        }
        let (keys, errors): (Vec<&String>, Vec<&String>) =
            names.iter().partition(|n| self.running(n));
        let keys: Vec<String> = keys.into_iter().cloned().collect();
        self.stop_kinds(&keys, ServerState::Stopped, sched);
        give(
            errors
                .into_iter()
                .map(|n| no_client_named(n.as_str()))
                .collect(),
            status,
        );
    }

    /// `:lsp disable [name …]` (#2395): keep each named kind, or the focused buffer's, from starting this
    /// session (`Disabled`; nvim's `vim.lsp.enable(name, false)`), stopping its server as `:lsp stop` does.
    /// A name that is no server kind is E5801; no name and no server for the focused buffer, E5804.
    fn disable_cmd(
        &mut self,
        names: &[String],
        ws: &Workspace,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        if names.is_empty() {
            match self.attached_kind(ws) {
                Some(key) => self.stop_kinds(&[key], ServerState::Disabled, sched),
                None => status.error("E5804: No configs with clients attached to current buffer"),
            }
            return;
        }
        let mut keys = Vec::new();
        let mut errors = Vec::new();
        for name in names {
            match lsp::server_for_key(name) {
                Some((key, _)) => keys.push(key.to_string()),
                None => errors.push(no_config_named(name)),
            }
        }
        self.stop_kinds(&keys, ServerState::Disabled, sched);
        give(errors, status);
    }

    /// `:lsp enable [name …]` (#2395): let each named kind, or the focused buffer's, start again (nvim's
    /// `vim.lsp.enable(name)`), and start it as nvim starts an enabled config for the buffers of its
    /// filetype: a kind with no live server is restarted as `:lsp restart` does (its documents reopened to
    /// it on the next pass, or the next sync of a file of its kind). A kind that is running, or that never
    /// ran (the next sync of one of its files starts it), is left alone. Untrusted, the kinds are enabled
    /// all the same, and the untrusted notice says nothing starts until `:trust`, as `:lsp restart` gives
    /// it. A name that is no server kind is E5801; with no name, a buffer with no file extension is E5802
    /// and one whose extension no kind serves E5803.
    fn enable_cmd(&mut self, names: &[String], ws: &Workspace, files: &Files, status: &mut Status) {
        let mut keys = Vec::new();
        let mut errors = Vec::new();
        if names.is_empty() {
            let ext = files
                .get(&ws.focused_buffer())
                .and_then(|bf| bf.path.extension())
                .map(|e| e.to_string_lossy().into_owned())
                .filter(|e| !e.is_empty());
            match ext.as_deref().map(|e| (e, lsp::server_for_ext(e))) {
                None => errors.push(Msg::error("E5802: Current buffer has no filetype")),
                Some((_, Some((key, _, _)))) => keys.push(key),
                Some((e, None)) => {
                    errors.push(Msg::error(format!("E5803: No configs for filetype: {e}")));
                }
            }
        } else {
            for name in names {
                match lsp::server_for_key(name) {
                    Some((key, _)) => keys.push(key),
                    None => errors.push(no_config_named(name)),
                }
            }
        }
        for key in &keys {
            self.enable_kind(key);
        }
        let mut links = Vec::new();
        if !keys.is_empty() && self.trusted.is_none() {
            links.push(Msg::new(Kind::Warning, self.refusal(ws, files).0));
        }
        links.extend(errors);
        give(links, status);
    }

    /// Kind `key` starts again: with no live server and a state, it is due now at attempt 0, as `:lsp
    /// restart` leaves it (R8); the spawn waits for trust as every spawn does.
    fn enable_kind(&mut self, key: &str) {
        let idle = !self.lsp.contains_key(key)
            && self
                .supervised
                .get(key)
                .is_some_and(|s| !matches!(s.state, ServerState::Recovering { due: Some(_), .. }));
        if !idle {
            return;
        }
        self.spawn_failure_shown.remove(key);
        if let Some(s) = self.supervised.get_mut(key) {
            s.crashes = 0;
            s.state = ServerState::Recovering {
                attempt: 0,
                due: Some(Instant::now()),
            };
        }
    }

    /// Stop the servers of `keys` that run, together, and leave each kind in `state` (`Stopped` or
    /// `Disabled`), any restart deadline cancelled. Their requests fail quietly; their documents and
    /// folders are kept for their next start.
    fn stop_kinds(&mut self, keys: &[String], state: ServerState, sched: &mut Scheduler) {
        // Q3 (RFC-0050): a second stop of a kind being stopped skips the rest of its shutdown grace.
        self.hurry_stops(keys, Instant::now());
        self.retire_together(keys, "language server stopped", sched);
        for key in keys {
            let s = self
                .supervised
                .entry(key.clone())
                .or_insert_with(|| Supervised::new(state));
            s.state = state;
            s.stopped_at = crate::app::dispatch::last_load();
        }
    }

    /// Retire the live clients of `keys` as `retire_client` does, their requests failing quietly with
    /// `reason`, but stop them together in one record (`shutdown` to each, one shared grace for the
    /// replies, then `exit` and the end of each group, #1016), so N hung servers cost one grace, not N, and
    /// none of it on the loop's thread (RFC-0050): the record closes their lanes once it is done (#2361).
    fn retire_together(&mut self, keys: &[String], reason: &str, sched: &mut Scheduler) {
        let mut clients = Vec::new();
        for key in keys {
            if let (_, Some(client)) = self.detach_client(key, reason, false) {
                clients.push((key.clone(), client));
            }
        }
        self.begin_stop(clients, sched);
    }

    /// Kind `key` has a server to stop: a live client, one still being stopped (RFC-0050 Q3: a second stop
    /// hurries it), or a restart pending after a crash.
    fn running(&self, key: &str) -> bool {
        self.lsp.contains_key(key)
            || self.held(key)
            || self
                .supervised
                .get(key)
                .is_some_and(|s| matches!(s.state, ServerState::Recovering { .. }))
    }

    /// The kind whose server the focused buffer is open to, when it runs (nvim's clients attached to the
    /// current buffer).
    fn attached_kind(&self, ws: &Workspace) -> Option<String> {
        let key = &self.lsp_docs.get(&ws.focused_buffer())?.server;
        self.running(key).then(|| key.to_string())
    }

    /// The completions of `:lsp {sub} ` (#2395, as nvim's `complete_args`): `restart` the kinds with
    /// state that are not disabled, `stop` those with a server, `enable` the disabled ones and `disable`
    /// every kind that is not; each sorted.
    pub(crate) fn completion_names(&self) -> Vec<(&'static str, Vec<String>)> {
        let with = |keep: &dyn Fn(&str, Option<&Supervised>) -> bool| {
            let mut v: Vec<String> = lsp::SERVER_KEYS
                .iter()
                .filter(|k| keep(k, self.supervised.get(**k)))
                .map(|k| (*k).to_string())
                .collect();
            v.sort_unstable();
            v
        };
        let disabled = |s: Option<&Supervised>| s.is_some_and(|s| s.state == ServerState::Disabled);
        vec![
            ("restart", with(&|_, s| s.is_some() && !disabled(s))),
            ("stop", with(&|k, _| self.running(k))),
            ("enable", with(&|_, s| disabled(s))),
            ("disable", with(&|_, s| !disabled(s))),
        ]
    }
}

/// The kind of the focused buffer's file, by its extension.
fn focused_kind(ws: &Workspace, files: &Files) -> Option<&'static str> {
    files
        .get(&ws.focused_buffer())
        .and_then(|bf| bf.path.extension())
        .and_then(|e| e.to_str())
        .and_then(lsp::server_for_ext)
        .map(|(k, _, _)| k)
}

/// E5806 for `name`.
fn no_client_named(name: &str) -> Msg {
    Msg::error(format!("E5806: No active clients matching name: {name}"))
}

/// E5801 for `name`.
fn no_config_named(name: &str) -> Msg {
    Msg::error(format!("E5801: No client config named: {name}"))
}

/// Give the errors of one command as the rows of one message.
fn give(errors: Vec<Msg>, status: &mut Status) {
    if let Some(report) = ErrorReport::of(errors) {
        status.report(report);
    }
}

#[cfg(all(test, unix))]
mod tests;
