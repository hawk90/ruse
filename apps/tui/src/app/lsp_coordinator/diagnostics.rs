//! A `publishDiagnostics` is converted on the worker pool, not on the loop (#2246, RFC-0038 § The latency
//! bound: one 10,000-diagnostic message cost ~7 ms on the loop, past the ~2 ms a slice may take). The loop
//! matches the message's URI to the focused buffer and hands its raw params, with the buffer's snapshot,
//! to the pool ([`LspCoordinator::submit_publishes`]); the worker reads the params into typed values and
//! maps every range to bytes of that snapshot, and the loop stores the result when it drains the
//! completion queue ([`LspCoordinator::apply_diagnostics`]).
//!
//! **Freshness (D-080).** Diagnostics are `Exact` at ingest: a conversion is stored only while its document
//! is still at the revision it was mapped against (`Current`). One whose document moved on (`Behind`) is
//! not stored; the same diagnostics are mapped again against the text as it now stands, on the pool, from
//! the LSP ranges the conversion kept. They are not dropped: before this change a publish was mapped against
//! the text of the pass that took it, and a server need not publish again after the edit (one that checks on
//! save only), so dropping would lose the server's latest word until its next publish. One whose buffer was
//! wiped (`Gone`) is dropped, and its pool task is cancelled with the buffer.
//!
//! **Order.** Each publish taken for a buffer gets the next number; only the newest number of a buffer is
//! ever stored, so an older publish finishing late (a remap, an inline fallback) never overwrites a newer
//! one. A newer publish cancels the older one's job, which the worker then skips.
//!
//! **Fallback.** A job the pool refuses (its queue is full, no worker could start) runs inline at once,
//! as the journal hash does. A job that comes back empty because it never ran (its worker died on an
//! earlier job) is converted inline from the input it left; a job that panicked took its input with it,
//! and is not retried on the loop, where it would panic again (STAB-6).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ruse_core::{DocumentId, DocumentSnapshot, Freshness, Revision, Stamped, Verdict, Workspace};
use serde_json::Value;

use super::LspCoordinator;
use crate::lsp::protocol::Converted;
use crate::sched::{Completion, Output, Scheduler, TaskId, TaskKind};

/// The consumer's name in the freshness counters and the log.
const CONSUMER: &str = "lsp.diagnostics";

/// What a conversion job starts from: a publish's raw params, or a conversion to map again.
pub(super) enum DiagInput {
    Raw(Value),
    Mapped(Converted),
}

impl DiagInput {
    fn convert(self, snap: &DocumentSnapshot) -> Option<Converted> {
        match self {
            DiagInput::Raw(params) => Converted::from_value(params, snap),
            DiagInput::Mapped(mut c) => {
                c.remap(snap);
                Some(c)
            }
        }
    }
}

/// The job's input, shared with the loop: the worker takes it when the job starts, so a job that never ran
/// leaves it for the loop to convert inline.
type Slot = Arc<Mutex<Option<DiagInput>>>;

fn take(slot: &Slot) -> Option<DiagInput> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// A conversion in flight on the pool.
pub(super) struct DiagJob {
    doc: DocumentId,
    /// The revision of `doc` it maps against.
    base: Revision,
    /// The publish's number (its arrival order); `None` for a job that only frees the messages a pass let
    /// go (publishes for other files, and older ones of the same buffer).
    number: Option<u64>,
    input: Slot,
}

/// The coordinator's diagnostics conversions: the jobs in flight by pool task, and per buffer the number of
/// the newest publish taken in and not yet stored.
#[derive(Default)]
pub(super) struct DiagJobs {
    jobs: HashMap<TaskId, DiagJob>,
    latest: HashMap<DocumentId, u64>,
    next: u64,
}

impl DiagJobs {
    /// Buffer `id` was wiped: forget its jobs (the scheduler cancelled their tasks) and its newest number.
    pub(super) fn forget(&mut self, id: DocumentId) {
        self.jobs.retain(|_, j| j.doc != id);
        self.latest.remove(&id);
    }

    /// Every buffer named here (the lifecycle walker).
    pub(super) fn buffer_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.jobs
            .values()
            .map(|j| j.doc)
            .chain(self.latest.keys().copied())
    }

    /// How many conversions are in flight (tests).
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.jobs.len()
    }
}

impl LspCoordinator {
    /// The pass's publishes, handed to the pool (#2246): `publishes`, in arrival order, are the focused
    /// buffer `doc`'s; `discard` are those for other files. Only the last of `publishes` is converted, against
    /// `doc`; the others are older, and go with `discard` for the worker to free, so a message the pass let
    /// go is not freed on the loop either. With nothing to convert, the messages to free are a job of their
    /// own.
    pub(crate) fn submit_publishes(
        &mut self,
        doc: &DocumentSnapshot,
        mut publishes: Vec<Value>,
        mut discard: Vec<Value>,
        sched: &mut Scheduler,
    ) {
        let newest = publishes.pop();
        discard.append(&mut publishes);
        match newest {
            Some(params) => {
                self.diag_jobs.next += 1;
                let number = self.diag_jobs.next;
                self.diag_jobs.latest.insert(doc.id(), number);
                self.submit_diag(
                    doc.clone(),
                    Some(number),
                    Some(DiagInput::Raw(params)),
                    discard,
                    sched,
                );
            }
            None if !discard.is_empty() => {
                self.submit_diag(doc.clone(), None, None, discard, sched);
            }
            None => {}
        }
    }

    /// Submit one conversion of `input` against `snap` (publish `number`), carrying `discard` for the worker
    /// to free. A job the pool refuses runs here at once.
    fn submit_diag(
        &mut self,
        snap: DocumentSnapshot,
        number: Option<u64>,
        input: Option<DiagInput>,
        discard: Vec<Value>,
        sched: &mut Scheduler,
    ) {
        let (doc, base) = (snap.id(), snap.revision());
        if number.is_some() {
            // A newer publish for `doc`: the older conversions still queued are not wanted.
            for (task, job) in &self.diag_jobs.jobs {
                if job.doc == doc && job.number.is_some() {
                    sched.cancel(*task);
                }
            }
        }
        let slot: Slot = Arc::new(Mutex::new(input));
        let here = snap.clone();
        let work = {
            let slot = Arc::clone(&slot);
            Box::new(move || {
                drop(discard);
                Output::Diagnostics(take(&slot).and_then(|i| i.convert(&snap)))
            })
        };
        match sched.submit(TaskKind::LspDiagnostics, doc, base, work) {
            Some(task) => {
                let job = DiagJob {
                    doc,
                    base,
                    number,
                    input: slot,
                };
                self.diag_jobs.jobs.insert(task, job);
            }
            // Refused: convert inline against the same text, the document's current one (every caller
            // passes the snapshot of the text as it is now).
            None => {
                if let (Some(number), Some(input)) = (number, take(&slot)) {
                    let conv = input.convert(&here);
                    self.store(doc, number, conv, Freshness::Current);
                }
            }
        }
    }

    /// Apply the pool's diagnostics results, drained in `seq` order (#2246): a conversion of the newest
    /// publish of its buffer is stored while the buffer is still at the text it was mapped against, mapped
    /// again against the current text when the buffer moved on, and dropped when the buffer is gone or a
    /// newer publish came. A result that is not one of these conversions is logged as stale.
    pub(crate) fn apply_diagnostics(
        &mut self,
        done: Vec<Completion>,
        ws: &Workspace,
        sched: &mut Scheduler,
    ) {
        for c in done {
            let Some(job) = self.diag_jobs.jobs.remove(&c.task) else {
                crate::log::sched_completion_stale("superseded");
                continue;
            };
            let Some(number) = job.number else {
                continue; // it only freed messages
            };
            let stamp = Stamped::new(job.doc, job.base, ());
            let freshness = stamp.freshness(ws);
            if self.diag_jobs.latest.get(&job.doc) != Some(&number) {
                self.diag_dropped(freshness, "superseded");
                continue;
            }
            let (conv, freshness) = match c.output {
                Some(Output::Diagnostics(conv)) => (conv, freshness),
                Some(Output::JournalHash(_)) => continue,
                // The job never ran (its worker died before it): convert what it left, against the text
                // as it is now. One that ran and panicked left nothing (STAB-6: not retried here).
                None => match (take(&job.input), ws.document(job.doc)) {
                    (Some(input), Some(d)) => (input.convert(&d.snapshot()), Freshness::Current),
                    _ => {
                        self.diag_jobs.latest.remove(&job.doc);
                        self.diag_dropped(freshness, "lost");
                        continue;
                    }
                },
            };
            match freshness {
                Freshness::Current => self.store(job.doc, number, conv, freshness),
                Freshness::Behind => {
                    self.diag_dropped(freshness, "behind");
                    match (conv, ws.document(job.doc)) {
                        (Some(conv), Some(d)) => {
                            let input = Some(DiagInput::Mapped(conv));
                            self.submit_diag(d.snapshot(), Some(number), input, Vec::new(), sched);
                        }
                        _ => {
                            self.diag_jobs.latest.remove(&job.doc);
                        }
                    }
                }
                Freshness::Gone => {
                    self.diag_jobs.latest.remove(&job.doc);
                    self.diag_dropped(freshness, "gone");
                }
            }
        }
    }

    /// Store publish `number`'s conversion as `doc`'s diagnostics (`None`: its params did not parse, so the
    /// buffer keeps the ones it has, as before #2246).
    fn store(
        &mut self,
        doc: DocumentId,
        number: u64,
        conv: Option<Converted>,
        freshness: Freshness,
    ) {
        if self.diag_jobs.latest.get(&doc) == Some(&number) {
            self.diag_jobs.latest.remove(&doc);
        }
        let Some(conv) = conv else {
            return;
        };
        self.consumers
            .entry(CONSUMER)
            .or_default()
            .counts
            .record(freshness, Verdict::Apply);
        self.diagnostics.insert(doc, conv.into_diags());
        self.diagnostics_counts.rebuild();
    }

    /// Count and log a conversion that was not stored.
    fn diag_dropped(&mut self, freshness: Freshness, reason: &'static str) {
        self.consumers
            .entry(CONSUMER)
            .or_default()
            .counts
            .record(freshness, Verdict::Drop);
        crate::log::query_stale_dropped(CONSUMER, reason);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ruse_core::{BytePos, TransactionOrigin};
    use serde_json::json;

    use super::*;
    use crate::sched::Mode;

    type Job = Box<dyn FnOnce() -> Output + Send>;

    /// A publish's params: one error per `(line, message)`, over its first two characters.
    fn publish(diags: &[(u32, &str)]) -> Value {
        let diags: Vec<Value> = diags
            .iter()
            .map(|(line, message)| {
                let at = |c: u32| json!({"line": line, "character": c});
                json!({"range": {"start": at(0), "end": at(2)}, "severity": 1, "message": message})
            })
            .collect();
        json!({"uri": "file:///a.rs", "diagnostics": diags})
    }

    fn setup() -> (Workspace, LspCoordinator, Scheduler) {
        let ws = Workspace::new(&b"aa\nbb\ncc\n"[..]);
        let c = LspCoordinator::new(PathBuf::from("/"), true);
        (ws, c, Scheduler::new(Mode::Wake))
    }

    /// Take publishes in for the focused buffer, as one pass's `end_pass` does.
    fn pass(c: &mut LspCoordinator, ws: &Workspace, sched: &mut Scheduler, p: Vec<Value>) {
        let snap = ws.focused().doc.snapshot();
        c.submit_publishes(&snap, p, Vec::new(), sched);
    }

    /// The stored diagnostics of the focused buffer as `(start, end, message)`.
    fn stored(c: &LspCoordinator, ws: &Workspace) -> Vec<(usize, usize, String)> {
        c.diagnostics_for(ws.focused_buffer())
            .iter()
            .map(|d| (d.start, d.end, d.message.clone()))
            .collect()
    }

    fn diag(start: usize, message: &str) -> (usize, usize, String) {
        (start, start + 2, message.to_string())
    }

    /// The oldest pool task in flight.
    fn oldest(s: &Scheduler) -> TaskId {
        s.tasks().running().next().map(|t| t.id).expect("a task")
    }

    /// A job that tells the returned receiver when the worker has taken it, then waits for the sender:
    /// a test that fills the pool's queue behind it waits for the first, so the worker cannot free a slot
    /// after the queue is full (#2305).
    fn gated_started() -> (
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<()>,
        Job,
    ) {
        let (open, gate) = std::sync::mpsc::channel::<()>();
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let job: Job = Box::new(move || {
            let _ = started_tx.send(());
            let _ = gate.recv();
            Output::JournalHash([0; 32])
        });
        (open, started, job)
    }

    /// A job that waits for the returned sender before it ends (`panics`: then panics).
    fn gated(panics: bool) -> (std::sync::mpsc::Sender<()>, Job) {
        let (open, gate) = std::sync::mpsc::channel::<()>();
        let job: Job = Box::new(move || {
            let _ = gate.recv();
            assert!(!panics, "a job panics (test)");
            Output::JournalHash([0; 32])
        });
        (open, job)
    }

    /// The conversion runs on the pool: nothing is stored until the loop drains it, and a result whose
    /// buffer is still at its text is stored as it is (`Current`).
    #[test]
    fn a_publish_is_converted_on_the_pool_and_stored_when_drained() {
        let (ws, mut c, mut s) = setup();
        pass(&mut c, &ws, &mut s, vec![publish(&[(1, "b")])]);
        assert!(stored(&c, &ws).is_empty(), "not stored on the loop");
        assert_eq!(c.diag_jobs.in_flight(), 1);
        let running: Vec<String> = s.tasks().running().map(|t| t.kind.label()).collect();
        assert_eq!(running, ["lsp diagnostics"]);
        c.settle_diagnostics(&ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "b")]);
        assert_eq!(c.diag_jobs.in_flight(), 0);
        assert_eq!(c.counts(CONSUMER).current, 1);
        assert_eq!(
            c.buffer_ids().count(),
            1,
            "only the stored set names the buffer"
        );
    }

    /// D-080: an edit while the publish was converted makes the result `Behind`; it is not stored, and
    /// the same diagnostics are mapped again against the text as it now stands (as a publish taken after
    /// the edit was before #2246), not lost.
    #[test]
    fn an_edit_during_the_conversion_maps_it_again() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &ws, &mut s, vec![publish(&[(1, "b")])]);
        let edit = [(BytePos(0), BytePos(0), "// x\n".to_string())];
        assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &ws, &mut s);
        assert!(
            stored(&c, &ws).is_empty(),
            "the stale conversion is not stored"
        );
        assert_eq!(c.counts(CONSUMER).stale_dropped, 1);
        // The remap is a job of its own, against the current text, where line 1 is "aa".
        assert_eq!(c.diag_jobs.in_flight(), 1);
        c.settle_diagnostics(&ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(5, "b")]);
        assert_eq!(c.counts(CONSUMER).current, 1);
    }

    /// INV-ASYNC-ORDER per buffer: a later publish is never overwritten by an earlier one finishing late
    /// (here the earlier one's result is applied after the later one's).
    #[test]
    fn a_later_publish_wins_over_an_earlier_one_finishing_late() {
        let (ws, mut c, mut s) = setup();
        pass(&mut c, &ws, &mut s, vec![publish(&[(0, "first")])]);
        let early = s.wait(oldest(&s));
        pass(
            &mut c,
            &ws,
            &mut s,
            vec![publish(&[(1, "second"), (2, "second")])],
        );
        let late = s.wait(oldest(&s));
        c.apply_diagnostics(late, &ws, &mut s);
        c.apply_diagnostics(early, &ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "second"), diag(6, "second")]);
        assert_eq!(
            c.counts(CONSUMER).stale_dropped,
            1,
            "the earlier one is dropped"
        );

        // In one pass only the newest publish is converted; the older one is freed on the worker.
        let two = vec![publish(&[(0, "old")]), publish(&[(2, "new")])];
        pass(&mut c, &ws, &mut s, two);
        assert_eq!(c.diag_jobs.in_flight(), 1);
        c.settle_diagnostics(&ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(6, "new")]);

        // An older publish still queued when a newer one comes is cancelled: the worker skips it.
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        let (open, block) = gated(false);
        let blocker = s.submit(TaskKind::JournalHash, doc, rev, block).unwrap();
        pass(&mut c, &ws, &mut s, vec![publish(&[(0, "queued")])]);
        pass(&mut c, &ws, &mut s, vec![publish(&[(1, "newest")])]);
        open.send(()).unwrap();
        let rest = s.wait(blocker).split_off(1);
        c.apply_diagnostics(rest, &ws, &mut s);
        c.settle_diagnostics(&ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "newest")]);
    }

    /// A job the pool refuses (its queue is full) is converted inline at once; a job that never ran
    /// because its worker died on an earlier job is converted inline from the input it left.
    #[test]
    fn a_refused_or_orphaned_conversion_runs_inline() {
        let (ws, mut c, mut s) = setup();
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        let (open, started, block) = gated_started();
        let blocker = s.submit(TaskKind::JournalHash, doc, rev, block).unwrap();
        started.recv().expect("the worker takes the blocker");
        let filler = || -> Job { Box::new(|| Output::JournalHash([1; 32])) };
        while s
            .submit(TaskKind::JournalHash, doc, rev, filler())
            .is_some()
        {}
        pass(&mut c, &ws, &mut s, vec![publish(&[(2, "inline")])]);
        assert_eq!(stored(&c, &ws), [diag(6, "inline")], "stored at once");
        assert_eq!(c.diag_jobs.in_flight(), 0, "no job left behind");
        open.send(()).unwrap();
        let queued = s.tasks().running().count();
        let mut done = s.wait(blocker).len();
        while done < queued {
            std::thread::sleep(std::time::Duration::from_millis(2));
            done += s.completions().len();
        }

        // The worker dies on a job ahead of the conversion: it comes back empty and runs inline.
        let (open, boom) = gated(true);
        s.submit(TaskKind::JournalHash, doc, rev, boom).unwrap();
        pass(&mut c, &ws, &mut s, vec![publish(&[(0, "orphan")])]);
        open.send(()).unwrap();
        c.settle_diagnostics(&ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(0, "orphan")]);
        assert_eq!(c.diag_jobs.in_flight(), 0);
        assert_eq!(s.pool_stats().0, 1, "converted inline: no new worker");
    }
}
