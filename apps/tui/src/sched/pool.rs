//! The worker pool and the completion queue (RFC-0038 slice 3, B6). One worker thread (`ruse-sched-worker`),
//! started by the first job, so an idle session keeps its two threads; it runs CPU jobs one at a time, in
//! the order they were submitted, and queues each result as a [`Done`] for the loop. A job never touches
//! editor state: it gets owned inputs (an `Arc` of the bytes to hash) and returns a value, which the loop
//! applies when it drains the queue ([`Pool::drain`]), in `seq` order (INV-ASYNC-ORDER). The worker wakes
//! the loop after each result, as a pump does after a send.
//!
//! Both queues are bounded: at most [`JOBS`] jobs wait (a job past it is refused, and its submitter runs
//! the work inline, as a failed thread spawn did before; a diagnostics conversion waits for the next
//! drain instead, #2357) and at most [`DONE`] results (a full queue holds
//! the worker until the loop drains it, `NeverDrop`). A job whose token was tripped before it starts is
//! skipped; its result slot still comes back, empty, so the `seq` order never waits on it.
//!
//! A job that panics ends the worker (no `catch_unwind`, STAB-6). The pool notices at the next
//! [`Pool::drain`] or [`Pool::wait`], which first take every result already queued, or at the next
//! [`Pool::submit`], which finds the job queue disconnected: that job is refused (its submitter runs it
//! inline, and its task ends as done) and the results queued but not yet drained are dropped with the
//! dead worker's queue. Either way every job still in flight then comes back empty (`output: None`; the
//! journal writer computes the hash itself), and the next submitted job starts a new worker.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

use super::{CancelToken, Waker};

/// At most this many jobs wait for the worker; one more is refused (`RejectNewest`: the journal hash runs
/// inline in its submitter, a diagnostics conversion is held for the next drain, a completion read is done
/// inline). The job kinds: one hash per large document opened, and per pass at most one
/// `publishDiagnostics` conversion and one job that frees the publishes it superseded, plus at most one
/// carry per buffer whose result came back stale (#2355), and the conversions it refused before, held one
/// per buffer and handed back at the next drain (#2357); and per pass at most one completion read and two
/// jobs that free what completion let go (one at the pass's end, one when its read is applied, #2353).
pub(crate) const JOBS: usize = 64;

/// At most this many results wait for the loop; a full queue holds the worker (`NeverDrop`).
pub(crate) const DONE: usize = 64;

/// The worker thread's name.
pub(crate) const WORKER: &str = "ruse-sched-worker";

/// What a job computes. One variant per job kind; the loop matches it to apply the result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The SHA-256 of a large document's base text (RFC-0023 §5, #1203).
    JournalHash([u8; 32]),
    /// A `publishDiagnostics` converted against its document's snapshot (#2246); `None` when its params
    /// did not parse, or the job only freed the messages its pass let go.
    Diagnostics(Option<crate::lsp::protocol::Converted>),
    /// A completion reply read into the menu's items (#2353); `None` when the job had nothing to read (it
    /// only freed what completion let go).
    Completion(Option<crate::lsp::protocol::CompletionList>),
}

type Work = Box<dyn FnOnce() -> Output + Send>;

struct Job {
    seq: u64,
    cancel: CancelToken,
    work: Work,
}

/// One job's result, in its submission order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Done {
    /// The job's place in submission order (from 1); the loop drains results in this order.
    pub(crate) seq: u64,
    /// `None`: the job was cancelled before it started, or its worker died.
    pub(crate) output: Option<Output>,
}

/// The pool: one lazily started worker, the job queue into it and the completion queue out of it.
pub(crate) struct Pool {
    waker: Waker,
    /// The worker's job queue and its results, while a worker runs.
    worker: Option<(SyncSender<Job>, Receiver<Done>)>,
    /// How many workers were started this session (`:checkhealth`, tests).
    started: u64,
    next_seq: u64,
    /// The jobs handed to the worker whose result has not been drained yet, oldest first.
    in_flight: std::collections::BTreeSet<u64>,
    /// Results that arrived ahead of an older one (the worker died between them), held until it comes.
    held: BTreeMap<u64, Done>,
}

impl Pool {
    pub(crate) fn new(waker: Waker) -> Pool {
        Pool {
            waker,
            worker: None,
            started: 0,
            next_seq: 0,
            in_flight: std::collections::BTreeSet::new(),
            held: BTreeMap::new(),
        }
    }

    /// Queue `work` for the worker, starting it if none runs; skipped if `cancel` trips first. Its `seq`,
    /// or `None` when it was refused (the queue is full, or no thread could be started): the caller runs
    /// the work itself.
    pub(crate) fn submit(&mut self, cancel: CancelToken, work: Work) -> Option<u64> {
        if self.worker.is_none() {
            self.worker = Some(self.start()?);
        }
        let seq = self.next_seq + 1;
        let (jobs, _) = self.worker.as_ref()?;
        match jobs.try_send(Job { seq, cancel, work }) {
            Ok(()) => {
                self.next_seq = seq;
                self.in_flight.insert(seq);
                Some(seq)
            }
            Err(TrySendError::Full(_)) => None,
            Err(TrySendError::Disconnected(_)) => {
                // The worker died: what it held comes back empty at the next drain; this job is refused.
                self.lose_worker();
                None
            }
        }
    }

    fn start(&mut self) -> Option<(SyncSender<Job>, Receiver<Done>)> {
        let (jobs_tx, jobs_rx) = mpsc::sync_channel::<Job>(JOBS);
        let (done_tx, done_rx) = mpsc::sync_channel::<Done>(DONE);
        let waker = self.waker.clone();
        std::thread::Builder::new()
            .name(WORKER.into())
            .spawn(move || work_loop(&jobs_rx, &done_tx, &waker))
            .ok()?;
        self.started += 1;
        Some((jobs_tx, done_rx))
    }

    /// The worker is gone: every job it held comes back empty, in order.
    fn lose_worker(&mut self) {
        self.worker = None;
        for &seq in &self.in_flight {
            self.held.entry(seq).or_insert(Done { seq, output: None });
        }
    }

    /// The results that have arrived, in `seq` order: each one whose older jobs have all come back.
    pub(crate) fn drain(&mut self) -> Vec<Done> {
        let mut lost = false;
        if let Some((_, done)) = &self.worker {
            loop {
                match done.try_recv() {
                    Ok(d) => {
                        self.held.insert(d.seq, d);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        lost = true;
                        break;
                    }
                }
            }
        }
        if lost {
            self.lose_worker();
        }
        self.release()
    }

    /// Wait for job `seq`'s result (a risky operation needs it now), then [`Pool::drain`]. Returns at once
    /// if it is not in flight.
    pub(crate) fn wait(&mut self, seq: u64) -> Vec<Done> {
        while self.in_flight.contains(&seq) && !self.held.contains_key(&seq) {
            let Some((_, done)) = &self.worker else {
                break;
            };
            match done.recv() {
                Ok(d) => {
                    self.held.insert(d.seq, d);
                }
                Err(_) => self.lose_worker(),
            }
        }
        self.drain()
    }

    /// Hand out the held results from the oldest job in flight on, stopping at the first that has not
    /// come back.
    fn release(&mut self) -> Vec<Done> {
        let mut out = Vec::new();
        while let Some(&oldest) = self.in_flight.first() {
            let Some(d) = self.held.remove(&oldest) else {
                break;
            };
            self.in_flight.remove(&oldest);
            out.push(d);
        }
        out
    }

    /// How many jobs were handed to the worker and not yet drained.
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// How many workers were started this session (0 until the first job).
    pub(crate) fn started(&self) -> u64 {
        self.started
    }
}

/// The worker: run each job in order, unless its token tripped first; queue its result and wake the loop.
/// Ends when the pool (the job queue's sender) is dropped, or the loop's half of the results is gone.
fn work_loop(jobs: &Receiver<Job>, done: &SyncSender<Done>, waker: &Waker) {
    while let Ok(job) = jobs.recv() {
        let output = (!job.cancel.is_cancelled()).then(job.work);
        if done
            .send(Done {
                seq: job.seq,
                output,
            })
            .is_err()
        {
            return;
        }
        waker.wake();
    }
}
