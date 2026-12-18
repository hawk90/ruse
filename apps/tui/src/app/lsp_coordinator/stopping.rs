//! The servers being stopped inside the session (RFC-0050 slice 2, D-092): every in-session stop (`:lsp
//! stop`, `:lsp restart`, `:lsp disable`, `M-x eglot-reconnect`, `:untrust`, the retirement of a server that
//! ended) moves its clients into a [`StopRecord`], a [`ServerStop`] the loop steps without blocking. The
//! loop never waits on a server: the `shutdown` reply comes on the server's ingest lane, which stays open
//! and is routed here; each grace is a `wake_ms` timer; and the process half runs on the reaper's
//! schedule, whose end wakes the loop through an unregistered pump that no lane's close can cancel.
//!
//! A kind a record holds is *held* until the record is done (D-087: one live process per kind, and lanes
//! are keyed by kind): a restart of it is not due and sets no timer (`Supervised::due`/`wake`), and a sync
//! that would start it notes the start on the record instead (`then_start`, RFC-0046 R6c). The records are
//! stepped first in each pass (`begin_pass`, before `restart_due`), so the pass that sees a stop end closes
//! its kinds' lanes (#2361: only now, once `shutdown` and `exit` were written) and starts what waited on it.
//! A record that ends elsewhere (the ingest) sets the one-shot `released`, so that pass comes at once
//! (INV-WAKE).

use std::time::{Duration, Instant};

use super::supervisor::ServerState;
use super::LspCoordinator;
use crate::lsp::client::ServerStop;
use crate::lsp::LspClient;
use crate::sched::{Scheduler, Step};

/// One in-session stop the loop drives, and the kinds a sync asked to start meanwhile.
pub(super) struct StopRecord {
    pub(super) stop: ServerStop,
    /// The kinds whose start a sync asked for while this record held them (R6c), each with the latest load
    /// stamp that asked: started when it is done if the stamp may still spawn the kind then
    /// (`may_spawn`), so a `:lsp stop` after the load (its `stopped_at` at or past the stamp) wins.
    then_start: Vec<(String, u64)>,
}

impl LspCoordinator {
    /// Start stopping `clients` (each with its kind) together at the real clock (the reaper's schedule is
    /// absolute), woken through an unregistered pump of `sched`. Their lanes stay open until the stop is
    /// done.
    pub(super) fn begin_stop(&mut self, clients: Vec<(String, LspClient)>, sched: &Scheduler) {
        if clients.is_empty() {
            return;
        }
        let stop = crate::lsp::client::begin_stop(clients, Instant::now(), Some(sched.pump()));
        self.stopping.push(StopRecord {
            stop,
            then_start: Vec::new(),
        });
    }

    /// Whether kind `key`'s old server is still being stopped: it is held, not started.
    pub(super) fn held(&self, key: &str) -> bool {
        self.stopping.iter().any(|r| r.stop.holds(key))
    }

    /// A sync of a file with load stamp `load` asked to start held kind `key` (R6c): noted on its record
    /// (the latest stamp kept), applied when the record is done.
    pub(super) fn note_then_start(&mut self, key: &str, load: u64) {
        if let Some(r) = self.stopping.iter_mut().find(|r| r.stop.holds(key)) {
            match r.then_start.iter_mut().find(|(k, _)| k == key) {
                Some((_, at)) => *at = (*at).max(load),
                None => r.then_start.push((key.to_string(), load)),
            }
        }
    }

    /// RFC-0050 Q3: a second stop or restart of a kind being stopped skips the rest of its shutdown grace
    /// (its record's `exit` now; the escalation follows).
    pub(super) fn hurry_stops(&mut self, keys: &[String], now: Instant) {
        for r in &mut self.stopping {
            if keys.iter().any(|k| r.stop.holds(k)) {
                r.stop.hurry(now);
            }
        }
    }

    /// The pass start's look at the records (before `restart_due`): each is stepped at `now`, and each that
    /// is done closes its kinds' lanes, makes the starts noted on it due and goes. The one-shot `released`
    /// is cleared: this is the pass it asked for.
    pub(super) fn step_stops(&mut self, now: Instant, sched: &mut Scheduler) {
        self.released = false;
        for r in &mut self.stopping {
            r.stop.step(now);
        }
        let (done, live): (Vec<StopRecord>, Vec<StopRecord>) = std::mem::take(&mut self.stopping)
            .into_iter()
            .partition(|r| r.stop.is_done());
        self.stopping = live;
        for r in done {
            for key in r.stop.kinds() {
                sched.close_lsp(key);
            }
            // R6c is checked again at the end, not only at the note: a stop or disable of the kind since
            // the load (`stopped_at` at or past its stamp) is the user's last word.
            for (key, load) in &r.then_start {
                if self.may_spawn(key, *load) {
                    self.start_released(key, now);
                }
            }
        }
    }

    /// Held kind `key`'s start, asked for by a sync while it was held and still allowed (`may_spawn` of the
    /// noted load), now that its stop is done: a stopped kind is due now at attempt 0 (logged as a manual restart), and a recovering one waiting for a sync is
    /// due now. A kind whose state went meanwhile (`:untrust`) is left alone: the next sync starts it.
    fn start_released(&mut self, key: &str, now: Instant) {
        let Some(s) = self.supervised.get_mut(key) else {
            return;
        };
        match s.state {
            ServerState::Stopped => {
                s.crashes = 0;
                s.state = ServerState::Recovering {
                    attempt: 0,
                    due: Some(now),
                };
            }
            ServerState::Recovering { attempt, due: None } => {
                s.state = ServerState::Recovering {
                    attempt,
                    due: Some(now),
                };
            }
            _ => {}
        }
    }

    /// One scheduler slice of kind `server`'s lane while its server is being stopped: its record takes the
    /// message (nothing reaches the coordinator) and is stepped at `now`. A record done here asks for the
    /// next pass at once (`released`).
    pub(super) fn take_stopping(&mut self, server: &str, now: Instant) -> Step {
        let Some(r) = self.stopping.iter_mut().find(|r| r.stop.holds(server)) else {
            return Step::Dry;
        };
        let step = r.stop.take_one(server);
        r.stop.step(now);
        if r.stop.is_done() {
            self.released = true;
        }
        step
    }

    /// Every record's every queued message at once, then a step (the `RUSE_SCHED=tick` kill-switch,
    /// non-Unix targets).
    pub(super) fn take_all_stopping(&mut self, now: Instant) {
        for r in &mut self.stopping {
            let kinds: Vec<String> = r.stop.kinds().map(str::to_string).collect();
            for k in kinds {
                while r.stop.take_one(&k) == Step::Fed {}
            }
            r.stop.step(now);
            if r.stop.is_done() {
                self.released = true;
            }
        }
    }

    /// How long until a record needs a look though nothing wakes the loop (its open phase's deadline), for
    /// `wake_ms`; zero once a record ended outside a pass start.
    pub(super) fn stopping_wake(&self, now: Instant) -> Option<Duration> {
        if self.released {
            return Some(Duration::ZERO);
        }
        self.stopping
            .iter()
            .filter_map(|r| r.stop.next_deadline())
            .map(|d| d.saturating_duration_since(now))
            .min()
    }

    /// The bytes queued in kind `server`'s lanes while it is being stopped (`:checkhealth`).
    pub(super) fn stopping_queued(&self, server: &str) -> Option<(usize, usize)> {
        self.stopping.iter().find_map(|r| r.stop.queued(server))
    }

    /// The kinds being stopped, sorted (`:checkhealth`).
    pub(super) fn stopping_kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self
            .stopping
            .iter()
            .flat_map(|r| r.stop.kinds().map(str::to_string))
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }

    /// Drive every record, and every live client moved into a new one, to its end on this thread: the
    /// quit's stop (#1016, #2421), after the terminal is restored; also the `Drop` of the coordinator. Not
    /// hurried: a record keeps its own deadlines, so one already past its shutdown grace does not wait again.
    pub(super) fn finish_stops(&mut self) {
        let live: Vec<(String, LspClient)> = self.lsp.drain().collect();
        if !live.is_empty() {
            let stop = crate::lsp::client::begin_stop(live, Instant::now(), None);
            self.stopping.push(StopRecord {
                stop,
                then_start: Vec::new(),
            });
        }
        crate::lsp::client::finish_all(self.stopping.iter_mut().map(|r| &mut r.stop));
        self.stopping.clear();
    }

    /// Finish every record blocking, then collect them as a pass start would (their lanes closed, the
    /// starts noted on them made due): a test's settle after a stop.
    #[cfg(test)]
    pub(super) fn settle_stops(&mut self, sched: &mut Scheduler) {
        crate::lsp::client::finish_all(self.stopping.iter_mut().map(|r| &mut r.stop));
        self.step_stops(Instant::now(), sched);
    }
}
