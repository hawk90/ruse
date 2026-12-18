//! The central scheduler (C-SCHEDULER, D-079, RFC-0038 slice 1): plain state the main loop owns, no lock
//! (INV-NO-GLOBAL-STATE; only the waker's flags are shared with the pumps). It owns every background producer
//! as a **lane**: an owner, a direction, a bound, an overflow policy (scheduler.md §10's names) and a cancel
//! token. The blocking fd pumps stay std threads (the PTY reader and writer, `crate::pty`; a language
//! server's `lsp-reader` and `lsp-writer`, started by [`Pump::spawn`]), each handed a [`Pump`] when it is
//! spawned; the loop feeds their output to its consumer within one shared per-pass
//! budget instead of a budget per producer, and is woken when a lane fills instead of polling a tick.
//!
//! **Waking (normative order, RFC-0038, amended by #2220).** A pump (1) sends into its lane, then (2) calls
//! [`Pump::wake`], which sets the shared `pending` flag and then signals only if it takes the loop's
//! `sleeping` flag (a swap to false that finds it true). The loop (a) clears `pending`, then (b) drains
//! ([`Scheduler::ingest_cut`]); before it waits for a key it (c) sets `sleeping`, then reads `pending`: if output
//! is already pending it takes `sleeping` back and does not block ([`Scheduler::sleep`]); after the wait it
//! (d) clears `sleeping` ([`Scheduler::woke`]). (2) and (c) are a store then a load on the two flags, all
//! `SeqCst`, so at least one side sees the other's store: either the pump finds `sleeping` set and signals,
//! or the loop finds `pending` set and does not block. No wake is lost, and only the swap that takes
//! `sleeping` signals: **at most one signal per wait, and none to a loop marked busy.**
//!
//! **Neither hides the other at the wait (INV-WAKE, #2288).** The wake and the tty are both reported by one
//! event source, and it is level-triggered (`crate::terminal::events`: crossterm's `use-dev-tty` source, `poll(2)`
//! or `select(2)` on the tty and the `SIGWINCH` pipe at every wait). When a wake and a key are ready in the
//! same wait, the source returns one of them (the key first) and reports the other at the next wait, which
//! then does not block. So a key that has arrived is read without another byte behind it, and a wake is
//! not lost behind a key, at the wait. crossterm's default (mio) source was edge-triggered and returned from
//! the middle of a batch: a signal reported first dropped the tty's readiness until the next byte (#2288;
//! #2220 made the collision rarer by signalling only a waiting loop, and could not close it). A real resize
//! goes the same way.
//!
//! **Not yet covered (#2525):** crossterm reads the tty fd blocking, so a lone partial escape sequence
//! (`ESC [`, `ESC O`) holds the loop inside crossterm's `read` until the next byte; a wake or a resize that
//! comes meanwhile is served only then. This predates #2288.
//!
//! **The signal, Unix only.** Until ruse owns its tty reader (RFC-0030, unmerged), the signal is the
//! self-sent `SIGWINCH` the fatal-signal handlers already use (`crate::signals`): crossterm's event source
//! turns it into `Event::Resize`, which the loop treats as one more pass. The waker sends it only once
//! [`Scheduler::arm`] says that source exists. Off Unix there is no waker, and the scheduler runs in
//! [`Mode::Tick`].
//!
//! **Kill-switch.** `RUSE_SCHED=tick` ([`Mode::from_env`], for one release) restores the polling ticks, the
//! per-terminal drain budget (`term_buffer::DRAIN_BUDGET`) and the drain of every language server's
//! messages in one pass, as before.
//!
//! **Language servers (slice 2).** A server's reader is an ingest lane bounded by frame bytes
//! ([`byte_lane`], `NeverDrop`, B4), fed one message per slice under the shared budget; its writer is an
//! egress lane (`lsp::writer`, coalescing full-text `didChange`). Its requests in flight are [`Tasks`]: an
//! id, a kind, the document and base revision the reply is computed against, and a cancel token, which a
//! buffer wipe, a superseding request or a deadline trips; the coordinator then sends the server
//! `$/cancelRequest` (slice 4, #1021).
//!
//! **CPU jobs (slice 3).** A [`pool`] of one worker, started by the first job, runs CPU work off the loop
//! (the journal's base hash first, B6; a language server's `publishDiagnostics` conversion, #2246); each job is a task record of the scheduler's own, and its result
//! comes back through a bounded completion queue that the loop drains in submission (`seq`) order
//! ([`Scheduler::completions`]). A job whose task was cancelled (its buffer wiped) is skipped if it has not
//! started, and its result is dropped as stale (`sched.completion.stale`) if it has.

// Off Unix no PTY lane exists yet (ConPTY is F-011 slice 3).
#![cfg_attr(not(unix), allow(dead_code))]

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ruse_core::{DocumentId, Revision};

/// B2: the wall time one pass may spend feeding lane output to its consumers, shared by all lanes and
/// checked between slices, so a pass overshoots it by at most one slice (RFC-0038 § The latency bound).
pub(crate) const BUDGET: Duration = Duration::from_millis(8);

/// Rule 1 of the #2237 amendment: the ingest asks whether input is ready at most once per this much of
/// its time ([`Cut::on_input`]).
pub(crate) const INPUT_CHECK: Duration = Duration::from_micros(250);

/// Whether input is ready for the loop to read (rule 1's source, given by [`Scheduler::arm`]): true also
/// when the check itself failed, so the loop meets the error at its own read.
pub(crate) type InputReady = Box<dyn FnMut() -> bool + Send>;

/// What, besides the budget, ends one pass's ingest early ([`Scheduler::ingest_cut`]; RFC-0038
/// § Amendments, #2237). [`Mode::Wake`] only; the default cuts nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cut {
    /// Rule 2: the pass after a typed key ingests one step (one PTY slice or one LSP message), once
    /// [`Scheduler::arm`] ran.
    pub(crate) one_step: bool,
    /// Rule 1: ready input ends the ingest after at least one step, checked at most every
    /// [`INPUT_CHECK`], and only once [`Scheduler::arm`] gave the source. The caller clears it while a
    /// replay is pending.
    pub(crate) on_input: bool,
}

/// [`Mode::Tick`]'s poll interval while a terminal lane is open (≈30 passes a second): the terminal tick of
/// before, kept for the kill-switch and for targets with no waker.
pub(crate) const TICK: Duration = Duration::from_millis(33);

/// [`Mode::Tick`]'s poll interval while only language-server lanes are open (≈10 passes a second): the LSP
/// tick of before (`LSP_TICK_MS`). Gone on Unix, where the reader wakes the loop; kept elsewhere (D-079).
pub(crate) const LSP_TICK: Duration = Duration::from_millis(100);

/// B4: a language server's ingest lane holds at most this many bytes of frames, counted from each frame's
/// `Content-Length` as the reader queues it, `NeverDrop`: twice the largest frame the reader accepts
/// (`lsp::codec::MAX_FRAME_BYTES`), so one maximal frame always fits behind another. The lane holds parsed
/// JSON, whose heap is a multiple of the frame bytes, so the memory bound is that multiple of this.
pub(crate) const LSP_IN_BYTES: usize = 2 * crate::lsp::codec::MAX_FRAME_BYTES;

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
    /// The loop is waiting for a key (or about to): the first wake to take this signals.
    sleeping: AtomicBool,
    /// The loop's event source exists and [`Mode::Wake`] is on: a wake signals.
    armed: AtomicBool,
}

impl Waker {
    /// Mark output pending; signal the loop if it sleeps and no other wake has signalled it yet. Whether
    /// this call took the loop's sleep (and so signalled, when armed).
    fn wake(&self) -> bool {
        self.0.pending.store(true, Ordering::SeqCst);
        let took = self.0.sleeping.swap(false, Ordering::SeqCst);
        if took && self.0.armed.load(Ordering::Acquire) {
            signal();
        }
        took
    }

    /// Clear the flag before a drain; whether it was set.
    fn clear(&self) -> bool {
        self.0.pending.swap(false, Ordering::SeqCst)
    }
}

/// Wake the event loop's blocked `event::poll`/`event::read`: a `SIGWINCH` at this process only (a child
/// learns of a size through `TIOCSWINSZ`, never through ruse's own signal).
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: self-signal, SIGWINCH to this process only; signals no child"
)]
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

    /// Start this lane's pump thread, named `name`: the blocking loop that feeds the lane from an fd or
    /// drains it into one (a language server's `lsp-reader` and `lsp-writer`). Only a lane handle the
    /// scheduler minted ([`Scheduler::pump`], or [`Pump::detached`] in tests) can start one, so a lane's
    /// pump thread starts only through its `Pump` (INV-SCHED-1, #2204, #2221; the PTY threads still start in
    /// `pty.rs`, allowlisted). The thread runs on the default
    /// stack; a panic in `f` ends only it, surfacing through the returned handle to whoever joins it, and a
    /// caller that never joins drops the handle and the thread runs detached. Panics if the thread cannot
    /// be started, as `std::thread::spawn` does.
    pub(crate) fn spawn<F, T>(&self, name: &str, f: F) -> std::thread::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(f)
            .unwrap_or_else(|e| panic!("start the {name} thread: {e}"))
    }
}

/// Which producer a lane carries, and so its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaneKey {
    /// A `:terminal`'s PTY, owned by its buffer: it ends when the buffer is wiped, not when a window on it
    /// closes (nvim 0.12.7 keeps a hidden terminal's job, D-079).
    Pty(DocumentId),
    /// A language server's pipes, owned by the server (its key, `lsp::server_for_ext`): they close when its
    /// stdout reaches EOF, or 2 s after its exit was seen while something else holds that stdout open
    /// (`lsp::client`'s `EXIT_GRACE`, #2213).
    Lsp(&'static str),
}

impl LaneKey {
    /// The buffer whose wipe ends the lane; `None` for a lane no buffer owns (a language server's).
    pub(crate) fn owner(self) -> Option<DocumentId> {
        match self {
            LaneKey::Pty(id) => Some(id),
            LaneKey::Lsp(_) => None,
        }
    }

    /// The producer kind, as the `sched.lane.*` log events name it.
    pub(crate) fn kind(self) -> &'static str {
        match self {
            LaneKey::Pty(_) => "pty",
            LaneKey::Lsp(_) => "lsp",
        }
    }

    /// [`Mode::Tick`]'s poll interval while this lane is open.
    fn tick(self) -> Duration {
        match self {
            LaneKey::Pty(_) => TICK,
            LaneKey::Lsp(_) => LSP_TICK,
        }
    }
}

impl std::fmt::Display for LaneKey {
    /// `pty 3` (the terminal's buffer number) or `lsp rust-analyzer` (the server's key).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaneKey::Pty(id) => write!(f, "pty {}", id.number()),
            LaneKey::Lsp(server) => write!(f, "lsp {server}"),
        }
    }
}

/// Which way a lane's data flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    /// Producer → loop: drained within [`BUDGET`] by [`Scheduler::ingest_cut`].
    Ingest,
    /// Loop → producer (keys for a child): queued by the loop, written by the pump; never drained here.
    Egress,
}

impl Dir {
    /// `in` (producer to loop) or `out` (loop to producer).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Dir::Ingest => "in",
            Dir::Egress => "out",
        }
    }
}

/// What a full lane does (scheduler.md §10's names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overflow {
    /// Back-pressure the producer; drop nothing (PTY output, #770; a language server's messages, B4).
    NeverDrop,
    /// A newer item replaces a queued one with the same key; past the bound the item is refused (a
    /// language server's full-text `didChange` per document; a refusal degrades the client, #1930).
    CoalesceLatest,
    /// Refuse what does not fit and say so (keys for a child that stopped reading, #1805).
    RejectNewest,
}

impl Overflow {
    /// scheduler.md §10's name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Overflow::NeverDrop => "NeverDrop",
            Overflow::CoalesceLatest => "CoalesceLatest",
            Overflow::RejectNewest => "RejectNewest",
        }
    }
}

/// A lane's bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    /// At most `count` chunks of at most `size` bytes each.
    Chunks { count: usize, size: usize },
    /// At most this many bytes queued.
    Bytes(usize),
}

impl std::fmt::Display for Bound {
    /// `64 x 4096 B` or `65536 B`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Bound::Chunks { count, size } => write!(f, "{count} x {size} B"),
            Bound::Bytes(n) => write!(f, "{n} B"),
        }
    }
}

/// One registered lane: the inventory entry for a producer.
#[derive(Clone, Debug)]
pub(crate) struct Lane {
    pub(crate) key: LaneKey,
    pub(crate) dir: Dir,
    pub(crate) policy: Overflow,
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
    /// Rule 1's source of ready input, set by [`Scheduler::arm`]: `None` in a headless session, a bench or
    /// a test that ingests directly, which so never poll the tty.
    input: Option<InputReady>,
    /// The last pass stopped on its budget, or (in [`Mode::Tick`]) a terminal's own budget, with output
    /// still queued: the next wait is zero.
    backlog: bool,
    /// The worker pool and its completion queue (slice 3).
    pool: Pool,
    /// The pool's jobs as task records, and which task each job `seq` runs.
    tasks: Tasks,
    jobs: BTreeMap<u64, TaskId>,
    /// Results dropped because their task was cancelled first (`:checkhealth`).
    stale: u64,
    /// Results drained by a caller that applies only its own kind ([`Scheduler::requeue`]), handed out
    /// first by the next [`Scheduler::completions`].
    requeued: Vec<Completion>,
}

/// A pool job's result for the loop to apply: its task, the document it was for and what it computed
/// (`None`: the worker died before it ran; the submitter does the work itself).
#[derive(Debug)]
pub(crate) struct Completion {
    pub(crate) task: TaskId,
    pub(crate) doc: DocumentId,
    pub(crate) output: Option<Output>,
}

impl Scheduler {
    pub(crate) fn new(mode: Mode) -> Scheduler {
        let waker = Waker::default();
        Scheduler {
            mode,
            pool: Pool::new(waker.clone()),
            waker,
            lanes: Vec::new(),
            cursor: 0,
            budget: BUDGET,
            input: None,
            backlog: false,
            tasks: Tasks::default(),
            jobs: BTreeMap::new(),
            stale: 0,
            requeued: Vec::new(),
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// The loop's event source exists (crossterm registered its `SIGWINCH` handler), so a wake can signal
    /// it, and `input` says whether input is ready (rule 1 of #2237, [`Cut::on_input`]). Without this (a
    /// unit test, the headless session) a wake only sets the flag and no ingest polls for input. A no-op in
    /// [`Mode::Tick`].
    pub(crate) fn arm(&mut self, input: InputReady) {
        if self.mode == Mode::Wake {
            self.input = Some(input);
            self.waker.0.armed.store(true, Ordering::Release);
        }
    }

    /// Give rule 1 a source without arming, so a test can show that an unarmed scheduler never asks it.
    #[cfg(test)]
    pub(crate) fn set_input_ready(&mut self, input: InputReady) {
        self.input = Some(input);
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
    ///
    /// No open lane may have the same key and direction (RFC-0050, D-087's one live process per kind): a
    /// language server's new lanes register only once its old ones closed, at the end of its stop.
    pub(crate) fn register_lane(
        &mut self,
        key: LaneKey,
        dir: Dir,
        policy: Overflow,
        bound: Bound,
        pump: &Pump,
    ) {
        debug_assert!(
            !self.lanes.iter().any(|l| l.key == key && l.dir == dir),
            "lane {key} ({}) registered while one is open (one producer per key)",
            dir.name()
        );
        crate::log::sched_lane_opened(key.kind(), dir.name(), policy.name());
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

    /// A language server's two lanes (B4): its messages (`NeverDrop`, [`LSP_IN_BYTES`] of frames) and its
    /// writer queue (`CoalesceLatest` for full-text `didChange`, `lsp::writer::WRITE_QUEUE_BYTES`).
    pub(crate) fn register_lsp(&mut self, server: &'static str, pump: &Pump) {
        let key = LaneKey::Lsp(server);
        let messages = Bound::Bytes(LSP_IN_BYTES);
        self.register_lane(key, Dir::Ingest, Overflow::NeverDrop, messages, pump);
        let writes = Bound::Bytes(crate::lsp::writer::WRITE_QUEUE_BYTES);
        self.register_lane(key, Dir::Egress, Overflow::CoalesceLatest, writes, pump);
    }

    /// Run `work` on the pool as a task of `kind` for `doc` at `base` (B6). Its task, or `None` when the
    /// pool refused it (its queue is full, or no worker could be started): the caller runs it itself.
    pub(crate) fn submit(
        &mut self,
        kind: TaskKind,
        doc: DocumentId,
        base: Revision,
        work: Box<dyn FnOnce() -> Output + Send>,
    ) -> Option<TaskId> {
        let task = self.tasks.open(kind, doc, base);
        let cancel = self.tasks.token(task)?;
        match self.pool.submit(cancel, work) {
            Some(seq) => {
                self.jobs.insert(seq, task);
                Some(task)
            }
            None => {
                self.tasks.finish(task);
                None
            }
        }
    }

    /// The pool's results that have arrived, in `seq` order (INV-ASYNC-ORDER): each ends its task. A
    /// result whose task was cancelled meanwhile is dropped (`sched.completion.stale`).
    pub(crate) fn completions(&mut self) -> Vec<Completion> {
        let done = self.pool.drain();
        let mut out = std::mem::take(&mut self.requeued);
        out.extend(self.complete(done));
        out
    }

    /// Hand back results a caller drained but does not apply (a journal sync waiting for its hash drains
    /// the diagnostics conversions too): the next [`Scheduler::completions`] returns them first. They are
    /// older than anything drained after them, so the `seq` order holds.
    pub(crate) fn requeue(&mut self, done: Vec<Completion>) {
        self.requeued.extend(done);
    }

    /// Cancel pool task `task` (its result is no longer wanted: a newer one supersedes it). The worker
    /// skips it if it has not started; its result still comes back, empty, so the `seq` order never waits.
    pub(crate) fn cancel(&self, task: TaskId) {
        if let Some(token) = self.tasks.token(task) {
            token.cancel();
        }
    }

    /// The documents of the results handed back and not yet applied (the lifecycle walker).
    pub(crate) fn requeued_docs(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.requeued.iter().map(|c| c.doc)
    }

    /// Wait for `task`'s result (a risky operation needs it now), then [`Scheduler::completions`]: every
    /// result up to it and any that arrived after, in `seq` order. At once if `task` is not on the pool.
    pub(crate) fn wait(&mut self, task: TaskId) -> Vec<Completion> {
        let done = match self.jobs.iter().find(|(_, t)| **t == task) {
            Some((&seq, _)) => self.pool.wait(seq),
            None => self.pool.drain(),
        };
        self.complete(done)
    }

    fn complete(&mut self, done: Vec<pool::Done>) -> Vec<Completion> {
        let mut out = Vec::with_capacity(done.len());
        for d in done {
            let Some(task) = self.jobs.remove(&d.seq) else {
                continue;
            };
            match self.tasks.finish(task) {
                Some(record) => out.push(Completion {
                    task,
                    doc: record.doc,
                    output: d.output,
                }),
                None => {
                    self.stale += 1;
                    crate::log::sched_completion_stale("cancelled");
                }
            }
        }
        out
    }

    /// The pool's task records (`:checkhealth`).
    pub(crate) fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// The pool: how many workers were started, how many jobs are in flight, and how many results were
    /// dropped as stale (`:checkhealth`).
    pub(crate) fn pool_stats(&self) -> (u64, usize, u64) {
        (self.pool.started(), self.pool.in_flight(), self.stale)
    }

    /// Buffer `doc` was wiped: trip its lanes' tokens and drop them, and cancel its pool tasks. Returns
    /// how many lanes went.
    pub(crate) fn close_owner(&mut self, doc: DocumentId) -> usize {
        self.tasks.cancel_doc(doc);
        self.requeued.retain(|c| c.doc != doc);
        let before = self.lanes.len();
        self.lanes.retain(|l| {
            let keep = l.key.owner() != Some(doc);
            if !keep {
                l.cancel.cancel();
                crate::log::sched_lane_closed(l.key.kind(), l.dir.name(), "owner_gone");
            }
            keep
        });
        before - self.lanes.len()
    }

    /// Language server `server` ended (#2213): trip its lanes' token and drop them. Returns how many lanes
    /// went (none once they are gone).
    pub(crate) fn close_lsp(&mut self, server: &str) -> usize {
        let before = self.lanes.len();
        self.lanes.retain(|l| {
            let keep = !matches!(l.key, LaneKey::Lsp(s) if s == server);
            if !keep {
                l.cancel.cancel();
                crate::log::sched_lane_closed(l.key.kind(), l.dir.name(), "server_gone");
            }
            keep
        });
        before - self.lanes.len()
    }

    /// Every lane, in registration order (the inventory).
    pub(crate) fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// One pass's ingest (B2, B5) with nothing but the budget to end it: [`Scheduler::ingest_cut`] with the
    /// default [`Cut`]. For tests that ingest directly: they never poll for input.
    #[cfg(test)]
    pub(crate) fn ingest(
        &mut self,
        elapsed: &mut dyn FnMut() -> Duration,
        feed: &mut dyn FnMut(LaneKey) -> Step,
    ) -> bool {
        self.ingest_cut(Cut::default(), elapsed, feed)
    }

    /// One pass's ingest (B2, B5): clear the wake flag, then visit the ingest lanes round-robin from the
    /// cursor, feeding each one slice at a time through `feed` until it runs dry or the pass is cut.
    /// `elapsed` is the time since the pass began. Between slices, after the first (always fed, so a
    /// flood still progresses), the pass ends when (RFC-0038 § Amendments, #2237):
    /// - `cut.one_step` is set and the scheduler is [armed](Scheduler::arm): the pass after a typed key
    ///   ingests one step (rule 2);
    /// - the shared budget is spent;
    /// - `cut.on_input` is set, the scheduler is [armed](Scheduler::arm), and its source reports ready
    ///   input, asked at most once per [`INPUT_CHECK`] of ingest (rule 1).
    ///
    /// A pass cut short leaves the flag set until the next one clears it, so the next pass comes at once.
    /// Whether any slice was fed.
    pub(crate) fn ingest_cut(
        &mut self,
        cut: Cut,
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
        let budget = self.budget;
        // Both rules apply only once the loop armed the scheduler (RFC-0038 § Amendments, #2237).
        let armed = self.waker.0.armed.load(Ordering::Acquire);
        let one_step = cut.one_step && armed;
        let mut input = if cut.on_input && armed {
            self.input.as_mut()
        } else {
            None
        };
        let mut checked = Duration::ZERO;
        let mut fed = false;
        for key in keys[start..].iter().chain(&keys[..start]) {
            loop {
                if fed && (one_step || spent(elapsed(), budget, &mut checked, &mut input)) {
                    // The next pass comes at once (`wait_hint` is zero, and `sleep` sees the flag), so the
                    // loop does not sleep and no pump signals it.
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

    /// The loop is about to wait for a key (RFC-0038 § Waking, step (c)): whether it may block. In
    /// [`Mode::Wake`] it marks itself sleeping, so the next wake signals; if a pump sent since the last
    /// ingest, it takes the mark back and must not block (that pump found it busy and did not signal),
    /// unless a pump already took the mark, whose signal is on its way. Always true in [`Mode::Tick`].
    /// Every call is followed by [`Scheduler::woke`] once the wait ends.
    pub(crate) fn sleep(&self) -> bool {
        if self.mode != Mode::Wake {
            return true;
        }
        let w = &self.waker.0;
        w.sleeping.store(true, Ordering::SeqCst);
        !(w.pending.load(Ordering::SeqCst) && w.sleeping.swap(false, Ordering::SeqCst))
    }

    /// The wait for a key ended (step (d)): no wake signals until the next [`Scheduler::sleep`].
    pub(crate) fn woke(&self) {
        self.waker.0.sleeping.store(false, Ordering::SeqCst);
    }

    /// [`Mode::Tick`]: whether a terminal's own drain stopped on its budget with output queued.
    pub(crate) fn set_backlog(&mut self, backlog: bool) {
        self.backlog = backlog;
    }

    /// How long the loop may wait for a key: zero while a lane still holds output the budget left queued;
    /// in [`Mode::Tick`] at most the shortest tick of an open ingest lane ([`TICK`] for a terminal,
    /// [`LSP_TICK`] for a language server; [`TICK`] while a pool job runs); else the nearest of `timers`;
    /// else `None` (block until a key or a wake).
    pub(crate) fn wait_hint(&self, timers: impl IntoIterator<Item = Duration>) -> Option<Duration> {
        let lanes = if self.backlog {
            Some(Duration::ZERO)
        } else if self.mode == Mode::Tick {
            // With no waker, a pool job's result is picked up by the tick too.
            let pool = (self.pool.in_flight() > 0).then_some(TICK);
            self.lanes
                .iter()
                .filter(|l| l.dir == Dir::Ingest)
                .map(|l| l.key.tick())
                .chain(pool)
                .min()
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

    /// Whether an ingest may ask for ready input (rule 1): armed, with a source.
    #[cfg(test)]
    pub(crate) fn polls_input(&self) -> bool {
        self.input.is_some() && self.waker.0.armed.load(Ordering::Acquire)
    }

    /// Whether a pump woke the loop since the last ingest.
    #[cfg(test)]
    pub(crate) fn woken(&self) -> bool {
        self.waker.0.pending.load(Ordering::Acquire)
    }
}

/// Whether an ingest `now` into its pass stops: the budget is spent, or (rule 1) the input source, asked
/// when [`INPUT_CHECK`] has passed since it was `checked` last, reports ready input.
fn spent(
    now: Duration,
    budget: Duration,
    checked: &mut Duration,
    input: &mut Option<&mut InputReady>,
) -> bool {
    if now >= budget {
        return true;
    }
    match input {
        Some(ready) if now.saturating_sub(*checked) >= INPUT_CHECK => {
            *checked = now;
            ready()
        }
        _ => false,
    }
}

mod byte_lane;
pub(crate) mod pool;
mod tasks;

pub(crate) use byte_lane::{byte_lane, LaneRx, LaneTx};
pub(crate) use pool::Output;
use pool::Pool;
pub(crate) use tasks::{TaskId, TaskKind, Tasks};

#[cfg(test)]
mod tests;
