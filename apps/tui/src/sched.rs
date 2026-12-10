//! The central scheduler (C-SCHEDULER, D-079, RFC-0038 slice 1): plain state the main loop owns, no lock
//! (INV-NO-GLOBAL-STATE; only the waker's flag is shared with the pumps). It owns every background producer
//! as a **lane**: an owner, a direction, a bound, an overflow policy (scheduler.md §10's names) and a cancel
//! token. The blocking fd pumps stay std threads (the PTY reader and writer, `crate::pty`), each handed a
//! [`Pump`] when it is spawned; the loop feeds their output to its consumer within one shared per-pass
//! budget instead of a budget per producer, and is woken when a lane fills instead of polling a tick.
//!
//! **Waking (normative order, RFC-0038).** A pump (1) sends into its lane, then (2) calls [`Pump::wake`],
//! which swaps the shared flag to true and signals only if it was false. The loop (a) swaps the flag back
//! to false, then (b) drains ([`Scheduler::ingest`]). A send that (b) misses happened after (a), so its (2)
//! either finds the flag false and signals, or finds it true because another pump set it after (a), and that
//! pump's signal is still pending: no wake is lost, and there is at most one signal per pass. Both sides use
//! `swap` with `AcqRel`, so the clear in (a) also acquires every send that set the flag before it.
//!
//! **The signal, Unix only.** Until ruse owns its tty reader (RFC-0030, unmerged), the signal is the
//! self-sent `SIGWINCH` the fatal-signal handlers already use (`crate::signals`): crossterm's event source
//! turns it into `Event::Resize`, which the loop treats as one more pass. The waker sends it only once
//! [`Scheduler::arm`] says that source exists. Off Unix there is no waker, and the scheduler runs in
//! [`Mode::Tick`].
//!
//! **Kill-switch.** `RUSE_SCHED=tick` ([`Mode::from_env`], for one release) restores the polling tick and
//! the per-terminal drain budget (`term_buffer::DRAIN_BUDGET`) of before.

// Off Unix no producer has a lane yet (ConPTY is F-011 slice 3; the LSP lanes come with RFC-0038 slice 2).
#![cfg_attr(not(unix), allow(dead_code))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ruse_core::DocumentId;

/// B2: the wall time one pass may spend feeding lane output to its consumers, shared by all lanes and
/// checked between slices, so a pass overshoots it by at most one slice (RFC-0038 § The latency bound).
pub(crate) const BUDGET: Duration = Duration::from_millis(8);

/// [`Mode::Tick`]'s poll interval while a lane is open (≈30 passes a second): today's terminal tick, kept
/// for the kill-switch and for targets with no waker.
pub(crate) const TICK: Duration = Duration::from_millis(33);

/// How the loop learns of lane output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A pump wakes the loop; with no lane output and no timer due, the loop blocks (Unix).
    Wake,
    /// The loop polls every [`TICK`] while a lane is open and drains each terminal within its own budget:
    /// `RUSE_SCHED=tick`, and every non-Unix target.
    Tick,
}

impl Mode {
    /// The mode `RUSE_SCHED` asks for: `tick` is the kill-switch, anything else (or unset) the waker.
    pub(crate) fn from_env() -> Mode {
        Mode::parse(std::env::var("RUSE_SCHED").ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Mode {
        if cfg!(unix) && value != Some("tick") {
            Mode::Wake
        } else {
            Mode::Tick
        }
    }
}

/// The flag a pump sets after it sends, shared with every pump of the session.
#[derive(Clone, Default)]
pub(crate) struct Waker(Arc<WakeState>);

#[derive(Default)]
struct WakeState {
    /// A pump sent since the loop last cleared it.
    pending: AtomicBool,
    /// The loop's event source exists and [`Mode::Wake`] is on: a wake signals.
    armed: AtomicBool,
}

impl Waker {
    /// Mark output pending; signal the loop if nothing was pending yet.
    fn wake(&self) {
        if !self.0.pending.swap(true, Ordering::AcqRel) && self.0.armed.load(Ordering::Acquire) {
            signal();
        }
    }

    /// Clear the flag before a drain; whether it was set.
    fn clear(&self) -> bool {
        self.0.pending.swap(false, Ordering::AcqRel)
    }
}

/// Wake the event loop's blocked `event::poll`/`event::read`: a `SIGWINCH` at this process only (a child
/// learns of a size through `TIOCSWINSZ`, never through ruse's own signal).
#[cfg(unix)]
fn signal() {
    // SAFETY: getpid and kill have no preconditions; the signal goes to this process alone.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGWINCH);
    }
}

#[cfg(not(unix))]
fn signal() {}

/// A lane's cancel token: tripped when the lane's owner goes (a terminal buffer wiped). A pump checks it
/// and stops; for a terminal the rest of the cancel is the PTY's `Drop` (hang-up, reaper).
#[derive(Clone, Debug, Default)]
pub(crate) struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// What a pump thread holds: the session's waker and its lane's cancel token.
#[derive(Clone)]
pub(crate) struct Pump {
    waker: Waker,
    cancel: CancelToken,
}

impl Pump {
    /// A pump attached to no scheduler (tests, benches): its wakes set a flag nobody reads.
    #[cfg(test)]
    pub(crate) fn detached() -> Pump {
        Pump {
            waker: Waker::default(),
            cancel: CancelToken::default(),
        }
    }

    /// Tell the loop the lane holds output (after the send). A cancelled lane wakes nobody.
    pub(crate) fn wake(&self) {
        if !self.cancel.is_cancelled() {
            self.waker.wake();
        }
    }

    /// Whether the lane's owner went: the pump should stop.
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// Which producer a lane carries, and so its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaneKey {
    /// A `:terminal`'s PTY, owned by its buffer: it ends when the buffer is wiped, not when a window on it
    /// closes (nvim 0.12.7 keeps a hidden terminal's job, D-079).
    Pty(DocumentId),
}

impl LaneKey {
    /// The buffer whose wipe ends the lane.
    pub(crate) fn owner(self) -> DocumentId {
        match self {
            LaneKey::Pty(id) => id,
        }
    }
}

/// Which way a lane's data flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    /// Producer → loop: drained within [`BUDGET`] by [`Scheduler::ingest`].
    Ingest,
    /// Loop → producer (keys for a child): queued by the loop, written by the pump; never drained here.
    Egress,
}

/// What a full lane does (scheduler.md §10's names). `CoalesceLatest` comes with the LSP lanes (slice 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overflow {
    /// Back-pressure the producer; drop nothing (PTY output, #770).
    NeverDrop,
    /// Refuse what does not fit and say so (keys for a child that stopped reading, #1805).
    RejectNewest,
}

/// A lane's bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    /// At most `count` chunks of at most `size` bytes each.
    Chunks { count: usize, size: usize },
    /// At most this many bytes queued.
    Bytes(usize),
}

/// One registered lane: the inventory entry for a producer.
#[derive(Clone, Debug)]
pub(crate) struct Lane {
    pub(crate) key: LaneKey,
    pub(crate) dir: Dir,
    // Read by the tests now and by `:checkhealth`'s scheduler section (RFC-0038 slice 2).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) policy: Overflow,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) bound: Bound,
    cancel: CancelToken,
}

/// What one slice of a lane did, as its consumer reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A slice was fed; the lane may hold more.
    Fed,
    /// Nothing more is queued in the lane for now.
    Dry,
}

/// The scheduler: lanes in registration order, the round-robin cursor, the waker and the budget.
pub(crate) struct Scheduler {
    mode: Mode,
    waker: Waker,
    lanes: Vec<Lane>,
    /// Which ingest lane goes first next pass (B5): it advances one lane per pass.
    cursor: usize,
    budget: Duration,
    /// The last pass stopped on its budget, or (in [`Mode::Tick`]) a terminal's own budget, with output
    /// still queued: the next wait is zero.
    backlog: bool,
}

impl Scheduler {
    pub(crate) fn new(mode: Mode) -> Scheduler {
        Scheduler {
            mode,
            waker: Waker::default(),
            lanes: Vec::new(),
            cursor: 0,
            budget: BUDGET,
            backlog: false,
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// The loop's event source exists (crossterm registered its `SIGWINCH` handler), so a wake can signal
    /// it. Without this (a unit test, the headless session) a wake only sets the flag. A no-op in
    /// [`Mode::Tick`].
    pub(crate) fn arm(&self) {
        if self.mode == Mode::Wake {
            self.waker.0.armed.store(true, Ordering::Release);
        }
    }

    /// A pump handle for a producer about to be spawned: the session's waker and a fresh cancel token.
    /// [`Scheduler::register_lane`] records the lane once its owner exists.
    pub(crate) fn pump(&self) -> Pump {
        Pump {
            waker: self.waker.clone(),
            cancel: CancelToken::default(),
        }
    }

    /// Record a lane fed or drained by `pump`'s producer. Registration order is the round-robin order.
    pub(crate) fn register_lane(
        &mut self,
        key: LaneKey,
        dir: Dir,
        policy: Overflow,
        bound: Bound,
        pump: &Pump,
    ) {
        self.lanes.push(Lane {
            key,
            dir,
            policy,
            bound,
            cancel: pump.cancel.clone(),
        });
    }

    /// A terminal's two lanes: its output (`NeverDrop`, the PTY channel's bound, #770) and its keys
    /// (`RejectNewest`, the writer queue's bound, #1805).
    #[cfg(unix)]
    pub(crate) fn register_pty(&mut self, doc: DocumentId, pump: &Pump) {
        let out = Bound::Chunks {
            count: crate::pty::CHANNEL_CHUNKS,
            size: crate::pty::READ_CHUNK,
        };
        let key = LaneKey::Pty(doc);
        self.register_lane(key, Dir::Ingest, Overflow::NeverDrop, out, pump);
        let keys = Bound::Bytes(crate::pty::WRITE_QUEUE);
        self.register_lane(key, Dir::Egress, Overflow::RejectNewest, keys, pump);
    }

    /// Buffer `doc` was wiped: trip its lanes' tokens and drop them. Returns how many went.
    pub(crate) fn close_owner(&mut self, doc: DocumentId) -> usize {
        let before = self.lanes.len();
        self.lanes.retain(|l| {
            let keep = l.key.owner() != doc;
            if !keep {
                l.cancel.cancel();
            }
            keep
        });
        before - self.lanes.len()
    }

    /// Every lane, in registration order (the inventory).
    pub(crate) fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// One pass's ingest (B2, B5): clear the wake flag, then visit the ingest lanes round-robin from the
    /// cursor, feeding each one slice at a time through `feed` until it runs dry or the shared budget is
    /// spent. `elapsed` is the time since the pass began; it is checked between slices, and the first slice
    /// of a pass is always fed, so a flood still progresses. A pass stopped by the budget leaves the flag
    /// set until the next one clears it. Whether any slice was fed.
    pub(crate) fn ingest(
        &mut self,
        elapsed: &mut dyn FnMut() -> Duration,
        feed: &mut dyn FnMut(LaneKey) -> Step,
    ) -> bool {
        self.waker.clear();
        self.backlog = false;
        let keys: Vec<LaneKey> = self
            .lanes
            .iter()
            .filter(|l| l.dir == Dir::Ingest)
            .map(|l| l.key)
            .collect();
        let n = keys.len();
        if n == 0 {
            return false;
        }
        let start = self.cursor % n;
        self.cursor = (start + 1) % n;
        let mut fed = false;
        for key in keys[start..].iter().chain(&keys[..start]) {
            loop {
                if fed && elapsed() >= self.budget {
                    // The next pass comes at once (`wait_hint` is zero), so the flag is set again: a pump
                    // that sends meanwhile need not signal. Under a sustained flood no SIGWINCH is sent,
                    // so no resize event queues ahead of the keys.
                    self.backlog = true;
                    self.waker.0.pending.store(true, Ordering::Release);
                    return true;
                }
                match feed(*key) {
                    Step::Fed => fed = true,
                    Step::Dry => break,
                }
            }
        }
        fed
    }

    /// [`Mode::Tick`]: whether a terminal's own drain stopped on its budget with output queued.
    pub(crate) fn set_backlog(&mut self, backlog: bool) {
        self.backlog = backlog;
    }

    /// How long the loop may wait for a key: zero while a lane still holds output the budget left queued;
    /// in [`Mode::Tick`] at most [`TICK`] while an ingest lane is open; else the nearest of `timers`; else
    /// `None` (block until a key or a wake).
    pub(crate) fn wait_hint(&self, timers: impl IntoIterator<Item = Duration>) -> Option<Duration> {
        let lanes = if self.backlog {
            Some(Duration::ZERO)
        } else if self.mode == Mode::Tick && self.lanes.iter().any(|l| l.dir == Dir::Ingest) {
            Some(TICK)
        } else {
            None
        };
        timers.into_iter().chain(lanes).min()
    }

    /// Replace the budget, so a test can stop an ingest early.
    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, budget: Duration) {
        self.budget = budget;
    }

    /// Whether a pump woke the loop since the last ingest.
    #[cfg(test)]
    pub(crate) fn woken(&self) -> bool {
        self.waker.0.pending.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests;
