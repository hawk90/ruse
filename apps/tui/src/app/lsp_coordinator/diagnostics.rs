//! A `publishDiagnostics` is converted on the worker pool, not on the loop (#2246, RFC-0038 § The latency
//! bound: one 10,000-diagnostic message cost ~7 ms on the loop, past the ~2 ms a slice may take). The loop
//! matches the message's URI to a buffer open to a server, focused or not (#778), and hands its raw params,
//! with the buffer's snapshot, to the pool ([`LspCoordinator::submit_publishes`]); the worker reads the params into typed values and
//! maps every range to bytes of that snapshot, and the loop stores the result when it drains the
//! completion queue ([`LspCoordinator::apply_diagnostics`]), anchored so the set follows later edits
//! (`diag_store.rs`).
//!
//! **Freshness (D-080).** Diagnostics are `Exact` at ingest: a conversion is stored only while its document
//! is still at the revision it was mapped against (`Current`). One whose document moved on (`Behind`) is
//! not stored; the same diagnostics are carried, on the pool, through the edits made since to the text as
//! it now stands (#2355, [`Converted::carry`]), as their anchors carry a stored set through later edits:
//! the publish is read against the text it was taken at, and a line typed above while it was converted
//! moves it with its text, as nvim's extmarks follow the edits after its handler ran
//! (`diagnostic_lsp_to_vim`). The change is read from the two texts (their common prefix and suffix, as the
//! ranged `didChange` is); a diagnostic inside it, between two edits far apart, is replayed through each
//! edit the document kept since (RFC-0051, `Document::edits_since`), read with the carry's target
//! ([`Target`]), or mapped again from its published range when none are kept, as every `Behind` set was
//! before #2355. They are not dropped: a server need not
//! publish again after the edit (one that checks on save only), so dropping would lose the server's
//! latest word until its next publish. One whose buffer was wiped (`Gone`) is dropped, and its pool task
//! is cancelled with the buffer.
//!
//! **Progress (#2253).** A publish goes back to the pool once. A carry that comes back `Behind` too (the
//! edits outpace the worker: a paste, key repeat, a macro) is carried on the loop to the text as it now
//! stands and stored at once, so a publish is stored by the second drain of its conversions. Only the
//! carry runs on the loop, never the JSON decode the pool is there for (#2246), and only within
//! [`LOOP_REMAP_BYTES`] per drain, shared by every buffer in it ([`Converted::carry_within`]: the diff at
//! [`lsp::protocol::DIFF_BYTES_PER_COST`], and [`Converted::remap_cost`] for what it maps again): about
//! 0.6 ms (the `lsp_dispatch` bench's `remap/*` and `carry/*` cases; 10,000 diagnostics on 40-byte lines
//! carried past a line typed above them read 53 us). A carry that does not fit what is left of the
//! drain's budget (for one set alone, a text past ~8 MiB, whose diff charge alone is over it) is replayed
//! whole through the edits since, reading no text (RFC-0051 Q7), or with none kept (or a replay over what
//! is left) mapped again from its published ranges instead, within what is left, as before #2355: a set is not held back for being in a large file. A set
//! over that too goes back to the pool: a pathological one (many diagnostics on very long lines) still
//! waits for input to pause, as every set did before #2253.
//!
//! **Order.** Each publish taken for a buffer gets the next number; only the newest number of a buffer is
//! ever stored, so an older publish finishing late (a carry, a held conversion) never overwrites a newer
//! one. A newer publish cancels the older one's job, which the worker then skips.
//!
//! **Fallback (#2357).** The loop never decodes a publish, and carries one only within the drain's
//! budget. A conversion the pool refuses (its queue is full, no worker could start) is held, one per
//! buffer, and handed to the pool again at the next drain (a carry is finished on the loop then, within
//! the budget). A job that comes back empty because it never ran (its worker died on an earlier job) goes
//! back to the pool with the input it left, where the next job starts a new worker; a carry is finished
//! on the loop within the budget. A job that panicked took its input with it, and is not retried, where it
//! would panic again (STAB-6).
//!
//! **Freeing.** What the fallbacks let go (the messages a refused job was to free, a held conversion a
//! newer publish replaces, a result superseded or for a wiped buffer) goes to a bin the next job frees on
//! the worker; a drain that submits nothing else submits a job of its own for it. While the pool takes no
//! job the bin holds at most [`BIN_CAP`] items, past which it is freed on the loop. A pool that cannot
//! start a worker at all shows no new diagnostics until it can: every publish is held.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ruse_core::{
    Admitted, Document, DocumentId, DocumentSnapshot, EditsSince, Freshness, Lag, Latest, Revision,
    Stamped, Verdict, Workspace,
};

use super::LspCoordinator;
use crate::lsp::{self, protocol::Converted};
use crate::sched::{Completion, Output, Scheduler, TaskId, TaskKind};

/// The consumer's name in the freshness counters and the log.
const CONSUMER: &str = "lsp.diagnostics";

/// How much remapping one drain may do on the loop, in [`Converted::remap_cost`] bytes (#2253): ~0.6 ms
/// by the `lsp_dispatch` bench (~0.59 ns per line byte since the sorted walk, #2354; 2026-12-14 at load
/// average 25-37; PROVISIONAL, #2346), within RFC-0038's ~2 ms per slice. The estimate charges each line a
/// position is on whole, and the walk decodes a line at most to its end, so it is an upper bound. The
/// rest of the stored set (anchoring) is not measured.
const LOOP_REMAP_BYTES: usize = 1 << 20;

/// What a conversion job starts from: a publish's raw params, or a conversion mapped against an earlier
/// text of the buffer, to carry to the job's (#2355). A carry holds no edits: they are read with its
/// target ([`Target`], RFC-0051), so an input that comes back to the loop (a job that never ran, one the
/// pool refused) is carried to a fresh target with edits read again.
pub(super) enum DiagInput {
    Raw(lsp::Opaque),
    Carry(Converted, DocumentSnapshot),
}

impl DiagInput {
    /// Convert against `snap`; a carry goes through `edits`, the edits since its text read with `snap`.
    fn convert(self, snap: &DocumentSnapshot, edits: Option<&EditsSince>) -> Option<Converted> {
        match self {
            DiagInput::Raw(params) => Converted::from_value(params, snap),
            DiagInput::Carry(mut c, from) => {
                c.carry(&from, snap, edits);
                Some(c)
            }
        }
    }
}

/// Where a carry goes (RFC-0051's target rule): the buffer's text as it now stands, and the edits since
/// the carry's text, read from the same document at the same moment by [`DiagJobs::target`], the one place
/// either is read for a carry. A pool job holds both (the edits in its closure, beside the snapshot); a
/// job that never ran or a carry the pool refused drops them, and its input is carried to a target read
/// again. `edits` is `None` when the document no longer keeps the edits since (past its bound, or across
/// a re-read): the carry falls back to the span.
pub(super) struct Target {
    now: DocumentSnapshot,
    edits: Option<EditsSince>,
}

/// The job's input, shared with the loop: the worker takes it when the job starts, so a job that never ran
/// leaves it for the loop to convert inline.
type Slot = Arc<Mutex<Option<DiagInput>>>;

fn take(slot: &Slot) -> Option<DiagInput> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// Something the loop lets go that may be large (a publish's params, a converted set, an old text): freed
/// on the worker by the next job, not on the loop.
type Garbage = Box<dyn Send>;

/// What a job is to free, shared with the loop as its input is: a job the pool refuses, or that never ran,
/// gives it back to the loop's bin.
type Freed = Arc<Mutex<Vec<Garbage>>>;

fn take_freed(freed: &Freed) -> Vec<Garbage> {
    std::mem::take(&mut *freed.lock().unwrap_or_else(PoisonError::into_inner))
}

/// The most the bin holds while the pool takes no job (a full queue, no worker): past it, what it holds is
/// freed on the loop, so a pool that is gone for good cannot grow it without bound. It counts items, and an
/// item can be a multi-MiB publish or a whole held text, so it bounds memory only loosely: kept small.
const BIN_CAP: usize = 16;

/// A conversion in flight on the pool.
pub(super) struct DiagJob {
    doc: DocumentId,
    /// The text of `doc` it maps against, at revision `base`.
    snap: DocumentSnapshot,
    base: Revision,
    /// The publish's number (its arrival order); `None` for a job that only frees the messages a pass let
    /// go (publishes for other files, and older ones of the same buffer).
    number: Option<u64>,
    /// A carry of a conversion that came back `Behind`: if it does too, it is carried on the loop (#2253).
    carry: bool,
    input: Slot,
    freed: Freed,
}

/// A conversion the pool refused (its queue was full, no worker could start), held for the next drain
/// (#2357): publish `number`'s input, to map against `snap`.
struct Deferred {
    number: u64,
    snap: DocumentSnapshot,
    input: DiagInput,
}

/// The coordinator's diagnostics conversions: the jobs in flight by pool task, the conversions the pool
/// refused (at most one per buffer, its newest), and per buffer the number of the newest publish taken in
/// and not yet stored.
#[derive(Default)]
pub(super) struct DiagJobs {
    jobs: HashMap<TaskId, DiagJob>,
    deferred: HashMap<DocumentId, Deferred>,
    latest: HashMap<DocumentId, u64>,
    /// Per buffer, step 3 of the rule over the conversions admitted (`Stamped::admit`): the buffer is the
    /// consumer key, as publishes for two buffers do not supersede each other.
    admitted: HashMap<DocumentId, Latest>,
    next: u64,
    /// What the fallbacks let go, for the next job to free on the worker (#2357).
    bin: Vec<Garbage>,
    /// How many carry targets found no edits since the carry's text (RFC-0051 Observability): each falls
    /// back to the span.
    without_edits: u64,
}

impl DiagJobs {
    /// The target of a carry of a set mapped against `from` (RFC-0051): `doc`'s snapshot and the edits
    /// since `from`, read together. Every carry target is read here, never the edits alone.
    fn target(&mut self, doc: &Document, from: &DocumentSnapshot) -> Target {
        let target = Target {
            now: doc.snapshot(),
            edits: doc.edits_since(from.revision()),
        };
        if target.edits.is_none() {
            self.without_edits += 1;
            crate::observe::log::lsp_carry_without_edits();
        }
        target
    }

    /// How many carry targets found no edits (tests).
    #[cfg(test)]
    pub(super) fn without_edits(&self) -> u64 {
        self.without_edits
    }

    /// Buffer `id` was wiped: forget its jobs (the scheduler cancelled their tasks), the one the pool
    /// refused and its newest number.
    pub(super) fn forget(&mut self, id: DocumentId) {
        self.jobs.retain(|_, j| j.doc != id);
        if let Some(held) = self.deferred.remove(&id) {
            self.bin(held.input);
        }
        self.latest.remove(&id);
        self.admitted.remove(&id);
    }

    /// Hold `g` for the next job to free on the worker (#2357); past [`BIN_CAP`], free what is held here.
    fn bin(&mut self, g: impl Send + 'static) {
        self.bin.push(Box::new(g));
        if self.bin.len() > BIN_CAP {
            self.bin.clear();
        }
    }

    /// What the bin holds (tests).
    #[cfg(test)]
    pub(super) fn binned(&self) -> usize {
        self.bin.len()
    }

    /// Every buffer named here (the lifecycle walker).
    pub(super) fn buffer_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.jobs
            .values()
            .map(|j| j.doc)
            .chain(self.deferred.keys().copied())
            .chain(self.latest.keys().copied())
            .chain(self.admitted.keys().copied())
    }

    /// How many conversions are in flight (tests).
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.jobs.len()
    }

    /// How many conversions the pool refused wait for the next drain (tests).
    #[cfg(test)]
    pub(super) fn deferred(&self) -> usize {
        self.deferred.len()
    }
}

/// A pass's messages to free, as garbage for a job.
fn garbage(messages: Vec<lsp::Opaque>) -> Vec<Garbage> {
    messages
        .into_iter()
        .map(|m| Box::new(m) as Garbage)
        .collect()
}

impl LspCoordinator {
    /// The pass's publishes, handed to the pool (#2246): `publishes`, in arrival order, each with the buffer
    /// its URI names (the focused one or another open to a server, #778); `discard` are those for files no
    /// buffer holds. Per buffer only the last of its publishes is converted, against the buffer's text as
    /// it is now; the others are older, and go with `discard` for the worker to free, so a message the pass
    /// let go is not freed on the loop either. A publish whose buffer is gone or not `Normal` is freed too.
    /// With nothing to convert, the messages to free are a job of their own.
    pub(crate) fn submit_publishes(
        &mut self,
        ws: &mut Workspace,
        publishes: Vec<(DocumentId, lsp::Opaque)>,
        mut discard: Vec<lsp::Opaque>,
        sched: &mut Scheduler,
    ) {
        // The newest publish per buffer, in the order the buffers were first named.
        let mut newest: Vec<(DocumentId, lsp::Opaque)> = Vec::new();
        let mut at: HashMap<DocumentId, usize> = HashMap::new();
        for (id, params) in publishes {
            match at.get(&id) {
                Some(&i) => discard.push(std::mem::replace(&mut newest[i].1, params)),
                None => {
                    at.insert(id, newest.len());
                    newest.push((id, params));
                }
            }
        }
        let mut first = true;
        for (id, params) in newest {
            let snap = ws
                .document(id)
                .map(ruse_core::Document::snapshot)
                .filter(|s| s.kind() == ruse_core::BufferKind::Normal);
            let Some(snap) = snap else {
                discard.push(params);
                continue;
            };
            self.diag_jobs.next += 1;
            let number = self.diag_jobs.next;
            self.diag_jobs.latest.insert(id, number);
            let freed = if first {
                garbage(std::mem::take(&mut discard))
            } else {
                Vec::new()
            };
            first = false;
            let input = Some(DiagInput::Raw(params));
            self.submit_diag(Self::raw(snap), Some(number), input, freed, sched);
        }
        if !discard.is_empty() {
            let snap = ws.focused().doc.snapshot();
            self.submit_diag(Self::raw(snap), None, None, garbage(discard), sched);
        }
    }

    /// The target of a job that carries nothing: raw params, or only garbage to free.
    fn raw(snap: DocumentSnapshot) -> Target {
        Target {
            now: snap,
            edits: None,
        }
    }

    /// Submit one conversion of `input` against `target` (publish `number`), carrying `discard` and what the
    /// bin holds for the worker to free. A conversion the pool refuses is held for the next drain, never
    /// run here, and what it was to free goes back to the bin (#2357); the edits it held go with the job.
    fn submit_diag(
        &mut self,
        target: Target,
        number: Option<u64>,
        input: Option<DiagInput>,
        mut discard: Vec<Garbage>,
        sched: &mut Scheduler,
    ) {
        discard.append(&mut self.diag_jobs.bin);
        let Target { now: snap, edits } = target;
        let (doc, base) = (snap.id(), snap.revision());
        let carry = matches!(input, Some(DiagInput::Carry(..)));
        if number.is_some() {
            // A newer publish for `doc`: the older conversions still queued are not wanted.
            for (task, job) in &self.diag_jobs.jobs {
                if job.doc == doc && job.number.is_some() {
                    sched.cancel(*task);
                }
            }
        }
        let slot: Slot = Arc::new(Mutex::new(input));
        let freed: Freed = Arc::new(Mutex::new(discard));
        let work = {
            let (slot, freed) = (Arc::clone(&slot), Arc::clone(&freed));
            let snap = snap.clone();
            Box::new(move || {
                drop(take_freed(&freed));
                Output::Diagnostics(take(&slot).and_then(|i| i.convert(&snap, edits.as_ref())))
            })
        };
        match sched.submit(TaskKind::LspDiagnostics, doc, base, work) {
            Some(task) => {
                let job = DiagJob {
                    doc,
                    snap,
                    base,
                    number,
                    carry,
                    input: slot,
                    freed,
                };
                self.diag_jobs.jobs.insert(task, job);
            }
            // Refused: held for the next drain (`retry_deferred`). Converting here would decode the
            // publish, or carry it however large its text, on the loop (#2357).
            None => {
                self.diag_jobs.bin.append(&mut take_freed(&freed));
                if let (Some(number), Some(input)) = (number, take(&slot)) {
                    let held = Deferred {
                        number,
                        snap,
                        input,
                    };
                    if let Some(old) = self.diag_jobs.deferred.insert(doc, held) {
                        self.diag_jobs.bin(old.input);
                    }
                } else if let Some(input) = take(&slot) {
                    self.diag_jobs.bin(input);
                }
                if self.diag_jobs.bin.len() > BIN_CAP {
                    self.diag_jobs.bin.clear();
                }
            }
        }
    }

    /// Apply the pool's diagnostics results, drained in `seq` order (#2246), after handing the
    /// conversions it refused to it again (#2357): a conversion of the newest publish of its buffer is
    /// stored while the buffer is still at the text it was mapped against, carried to the current text
    /// when the buffer moved on (#2355; on the pool once, then here within the drain's budget: #2253), and
    /// dropped when the buffer is gone or a newer publish came. A result that is not one of these
    /// conversions is logged as stale.
    pub(crate) fn apply_diagnostics(
        &mut self,
        done: Vec<Completion>,
        ws: &mut Workspace,
        sched: &mut Scheduler,
    ) {
        self.apply_diagnostics_within(done, ws, sched, LOOP_REMAP_BYTES);
    }

    /// [`LspCoordinator::apply_diagnostics`] with `budget` bytes of loop carrying and remapping for the
    /// drain.
    fn apply_diagnostics_within(
        &mut self,
        done: Vec<Completion>,
        ws: &mut Workspace,
        sched: &mut Scheduler,
        mut budget: usize,
    ) {
        self.retry_deferred(ws, sched, &mut budget);
        for c in done {
            let Some(job) = self.diag_jobs.jobs.remove(&c.task) else {
                crate::observe::log::sched_completion_stale("superseded");
                if let Some(output) = c.output {
                    self.diag_jobs.bin(output);
                }
                continue;
            };
            if c.output.is_none() {
                // It never ran: what it was to free is still here.
                let mut freed = take_freed(&job.freed);
                self.diag_jobs.bin.append(&mut freed);
            }
            let Some(number) = job.number else {
                continue; // it only freed messages
            };
            // A probe for the paths that take no conversion; the conversion itself goes through the rule.
            let freshness = ruse_core::freshness(ws, job.doc, job.base);
            if self.diag_jobs.latest.get(&job.doc) != Some(&number) {
                self.diag_dropped(freshness, "superseded");
                if let Some(output) = c.output {
                    self.diag_jobs.bin(output);
                }
                if let Some(input) = take(&job.input) {
                    self.diag_jobs.bin(input);
                }
                continue;
            }
            let conv = match c.output {
                Some(Output::Diagnostics(conv)) => conv,
                Some(Output::JournalHash(_) | Output::Completion(_)) => continue,
                // The job never ran (its worker died before it, #2357): its input goes back to the pool
                // (the next job starts a new worker), never decoded here; a carry is finished here within
                // the drain's budget. One that ran and panicked left nothing (STAB-6: not retried).
                None => match (take(&job.input), ws.document(job.doc)) {
                    (Some(DiagInput::Raw(params)), Some(_)) => {
                        let input = Some(DiagInput::Raw(params));
                        let target = Self::raw(job.snap);
                        self.submit_diag(target, Some(number), input, Vec::new(), sched);
                        continue;
                    }
                    // T1 (RFC-0051): the edits the job held went with it; read them again.
                    (Some(DiagInput::Carry(conv, from)), Some(d)) => {
                        let target = self.diag_jobs.target(d, &from);
                        self.carry_here(ws, number, conv, from, target, &mut budget, sched);
                        continue;
                    }
                    (input, _) => {
                        if let Some(input) = input {
                            self.diag_jobs.bin(input);
                        }
                        self.diag_jobs.latest.remove(&job.doc);
                        self.diag_dropped(freshness, "lost");
                        continue;
                    }
                },
            };
            // The conversion through the one rule (INV-ASYNC-ORDER): `Rebase`, so a set behind its buffer
            // is carried to the text as it now stands (#2355, RFC-0051), never dropped for it.
            let admitted = Stamped::new(job.doc, job.base, number, conv).admit(
                ws,
                Lag::Rebase,
                self.diag_jobs.admitted.entry(job.doc).or_default(),
                &mut self.consumers.entry(CONSUMER).or_default().counts,
            );
            match admitted {
                Admitted::Apply(conv) => self.store(ws, job.doc, number, conv),
                Admitted::Rebase(conv) => match (conv, ws.document(job.doc)) {
                    (Some(conv), Some(d)) => {
                        // T2 (RFC-0051): the target and the edits since the job's text, together.
                        let target = self.diag_jobs.target(d, &job.snap);
                        if job.carry {
                            // The carry fell behind too: finish it here (#2253).
                            self.carry_here(ws, number, conv, job.snap, target, &mut budget, sched);
                        } else {
                            let input = Some(DiagInput::Carry(conv, job.snap));
                            self.submit_diag(target, Some(number), input, Vec::new(), sched);
                        }
                    }
                    (conv, _) => {
                        if let Some(conv) = conv {
                            self.diag_jobs.bin(conv);
                        }
                        self.diag_jobs.latest.remove(&job.doc);
                    }
                },
                Admitted::Drop(conv, why) => {
                    if let Some(conv) = conv {
                        self.diag_jobs.bin(conv);
                    }
                    self.diag_jobs.latest.remove(&job.doc);
                    crate::observe::log::query_stale_dropped(CONSUMER, why.reason());
                }
            }
        }
        if !self.diag_jobs.bin.is_empty() {
            // Nothing else was submitted to take it: a job of its own frees it.
            let snap = ws.focused().doc.snapshot();
            self.submit_diag(Self::raw(snap), None, None, Vec::new(), sched);
        }
    }

    /// Carry publish `number`'s set, mapped against `from`, to `target` (its buffer's text as it is, and
    /// the edits since `from`, read together) on the loop, within `budget`, and store it. A text too large
    /// to diff within it is replayed whole through the edits (RFC-0051 Q7), or with none kept mapped again
    /// by its published positions, as before #2355, rather than held back. A replay over the budget is
    /// mapped again too, so a set is never held back where it was not before (#2253). A set over that
    /// too goes to the pool (T3: with the same target).
    #[allow(clippy::too_many_arguments)]
    fn carry_here(
        &mut self,
        ws: &mut Workspace,
        number: u64,
        mut conv: Converted,
        from: DocumentSnapshot,
        target: Target,
        budget: &mut usize,
        sched: &mut Scheduler,
    ) {
        let (now, edits) = (&target.now, target.edits.as_ref());
        let doc = now.id();
        if conv.carry_within(&from, now, edits, budget)
            || edits.is_some_and(|es| conv.replay_within(&from, now, es, budget))
        {
            self.store_carried(ws, doc, number, conv);
        } else if conv.remap_cost(now) <= *budget {
            *budget -= conv.remap_cost(now);
            conv.remap(now);
            self.store_carried(ws, doc, number, conv);
        } else {
            let input = Some(DiagInput::Carry(conv, from));
            self.submit_diag(target, Some(number), input, Vec::new(), sched);
        }
    }

    /// Hand the conversions the pool refused to it again (#2357), each buffer's newest publish only: raw
    /// params against the text they were read at, a carry finished here within `budget` as a carry that
    /// fell behind twice is. One refused again waits for the next drain.
    fn retry_deferred(&mut self, ws: &mut Workspace, sched: &mut Scheduler, budget: &mut usize) {
        if self.diag_jobs.deferred.is_empty() {
            return;
        }
        for (doc, held) in std::mem::take(&mut self.diag_jobs.deferred) {
            if self.diag_jobs.latest.get(&doc) != Some(&held.number) {
                self.diag_jobs.bin(held.input); // a newer publish came
                continue;
            }
            let Some(d) = ws.document(doc) else {
                self.diag_jobs.bin(held.input);
                self.diag_jobs.latest.remove(&doc);
                continue;
            };
            match held.input {
                DiagInput::Raw(params) => {
                    let input = Some(DiagInput::Raw(params));
                    let target = Self::raw(held.snap);
                    self.submit_diag(target, Some(held.number), input, Vec::new(), sched);
                }
                // T4 (RFC-0051): the edits the refused job held went with it; read them again.
                DiagInput::Carry(conv, from) => {
                    let target = self.diag_jobs.target(d, &from);
                    self.carry_here(ws, held.number, conv, from, target, budget, sched);
                }
            }
        }
    }

    /// Store publish `number`'s conversion as `doc`'s diagnostics, anchored in its text so they follow the
    /// edits made after (#778, `diag_store.rs`; `None`: its params did not parse, so the buffer keeps the
    /// ones it has, as before #2246).
    fn store(&mut self, ws: &mut Workspace, doc: DocumentId, number: u64, conv: Option<Converted>) {
        if self.diag_jobs.latest.get(&doc) == Some(&number) {
            self.diag_jobs.latest.remove(&doc);
        }
        let Some(conv) = conv else {
            return;
        };
        self.diagnostics.set(ws, doc, conv);
        self.diagnostics_counts.rebuild();
    }

    /// [`Self::store`] a set carried to the current text (the rule admitted it as `Rebase`): counted again,
    /// as applied at `Current`, as before RFC-0049 slice 6.
    fn store_carried(&mut self, ws: &mut Workspace, doc: DocumentId, number: u64, conv: Converted) {
        self.consumers
            .entry(CONSUMER)
            .or_default()
            .counts
            .record(Freshness::Current, Verdict::Apply);
        self.store(ws, doc, number, Some(conv));
    }

    /// Carry every buffer's stored diagnostics through the edits made since they were last read (#778):
    /// before a frame reads them (`Session::ingest_pass`) and before `:diagnostics` lists them.
    pub(crate) fn follow_diagnostics(&mut self, ws: &mut Workspace) {
        self.diagnostics.follow(ws);
    }

    /// Buffer `id` was re-read (`:e!`, `Lifecycle::Replaced { Reload }`): its stored set is converted
    /// again from the published positions against the new text and anchored afresh, as nvim's `BufRead`
    /// handler puts the cached diagnostics back (#778).
    pub(crate) fn reread_diagnostics(&mut self, ws: &mut Workspace, id: DocumentId) {
        self.diagnostics.reread(ws, id);
    }

    /// Count and log a conversion that was not stored.
    fn diag_dropped(&mut self, freshness: Freshness, reason: &'static str) {
        self.consumers
            .entry(CONSUMER)
            .or_default()
            .counts
            .record(freshness, Verdict::Drop);
        crate::observe::log::query_stale_dropped(CONSUMER, reason);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ruse_core::{BytePos, TransactionOrigin};
    use serde_json::{json, Value};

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
        let c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        (ws, c, Scheduler::new(Mode::Wake))
    }

    /// Take publishes in for the focused buffer, as one pass's `end_pass` does.
    fn pass(c: &mut LspCoordinator, ws: &mut Workspace, sched: &mut Scheduler, p: Vec<Value>) {
        let id = ws.focused_buffer();
        let p = p.into_iter().map(|v| (id, v.into())).collect();
        c.submit_publishes(ws, p, Vec::new(), sched);
    }

    /// The stored diagnostics of the focused buffer as `(start, end, message)`.
    fn stored(c: &LspCoordinator, ws: &Workspace) -> Vec<(usize, usize, String)> {
        c.diagnostics_for(ws.focused_buffer())
            .iter()
            .map(|d| (d.start, d.end, d.message.to_string()))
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
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
        assert!(stored(&c, &ws).is_empty(), "not stored on the loop");
        assert_eq!(c.diag_jobs.in_flight(), 1);
        let running: Vec<String> = s.tasks().running().map(|t| t.kind.label()).collect();
        assert_eq!(running, ["lsp diagnostics"]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "b")]);
        assert_eq!(c.diag_jobs.in_flight(), 0);
        assert_eq!(c.counts(CONSUMER).current, 1);
        assert_eq!(
            c.buffer_ids().count(),
            2,
            "only the stored set and the rule's last admitted conversion name the buffer"
        );
    }

    /// D-080: an edit while the publish was converted makes the result `Behind`; it is not stored, and
    /// the same diagnostics are carried through the edit to the text as it now stands (#2355), not lost:
    /// a line typed above moves the set with the text the server meant, as nvim's extmarks follow the
    /// edits made after its handler read the publish.
    #[test]
    fn an_edit_during_the_conversion_carries_the_set_through_it() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
        let edit = [(BytePos(0), BytePos(0), "// x\n".to_string())];
        assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert!(
            stored(&c, &ws).is_empty(),
            "the stale conversion is not stored"
        );
        // The rule admits it as `Rebase` (RFC-0049 slice 6): counted as rebased, then carried.
        assert_eq!(c.counts(CONSUMER).rebased, 1);
        assert_eq!(c.counts(CONSUMER).stale_dropped, 0);
        // The carry is a job of its own, to the current text, where "bb" is line 2 (before #2355 the
        // set was mapped again by line, onto "aa": diag(5)).
        assert_eq!(c.diag_jobs.in_flight(), 1);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"// x\naa\nbb\ncc\n");
        assert_eq!(stored(&c, &ws), [diag(8, "b")]);
        assert_eq!(c.counts(CONSUMER).current, 1);
    }

    /// #2355, RFC-0051: the carry reads the change made during the conversion from the two texts, one
    /// span. A diagnostic outside it is carried as its anchors would be (text typed at its start goes
    /// before it); one inside it, between two edits far apart, is replayed through each edit the document
    /// kept, so it stays on its text as nvim's extmark does (#2428; before, it was mapped again from its
    /// published range, onto "bb"); one whose text was replaced is dropped.
    #[test]
    fn a_carry_follows_the_edit_and_each_edit_inside_it() {
        let (_, mut c, mut s) = setup();
        let mut ws = Workspace::new(&b"aa\nbb\ncc\ndd\n"[..]);
        let publishes = vec![publish(&[(0, "a"), (2, "c"), (3, "d")])];
        pass(&mut c, &mut ws, &mut s, publishes);
        // A line typed above "bb", and "X" at the start of "dd": the span is "bb\ncc\n".
        let edits = [
            (BytePos(3), BytePos(3), "//\n".to_string()),
            (BytePos(9), BytePos(9), "X".to_string()),
        ];
        assert!(ws.apply_edits(&edits, TransactionOrigin::UserInput));
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"aa\n//\nbb\ncc\nXdd\n");
        // "cc", line 3 of the new text (the span alone put it on line 2, "bb").
        assert_eq!(stored(&c, &ws), [diag(0, "a"), diag(9, "c"), diag(13, "d")]);
        assert_eq!(c.diag_jobs.without_edits(), 0);

        // "bb" replaced while the publish naming it is converted: it goes; "cc" is carried.
        let (mut ws, mut c, mut s) = setup();
        pass(
            &mut c,
            &mut ws,
            &mut s,
            vec![publish(&[(1, "b"), (2, "c")])],
        );
        let edit = [(BytePos(3), BytePos(5), "zz".to_string())];
        assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(6, "c")]);
    }

    /// RFC-0051's probe: `aa bb cc dd ee` (one per line), a publish naming "aa" (L0), "cc" (L2) and "ee"
    /// (L4) taken in, its conversion on the pool.
    fn probe() -> (Workspace, LspCoordinator, Scheduler) {
        let (_, mut c, mut s) = setup();
        let mut ws = Workspace::new(&b"aa\nbb\ncc\ndd\nee\n"[..]);
        let names = [(0, "L0"), (2, "L2"), (4, "L4")];
        pass(&mut c, &mut ws, &mut s, vec![publish(&names)]);
        (ws, c, s)
    }

    /// One transaction of the focused buffer: each `(from, to, text)` replaces `from..to`.
    fn edit(ws: &mut Workspace, edits: &[(usize, usize, &str)]) {
        let edits: Vec<_> = edits
            .iter()
            .map(|&(a, b, t)| (BytePos(a), BytePos(b), t.to_string()))
            .collect();
        assert!(ws.apply_edits(&edits, TransactionOrigin::UserInput));
    }

    /// `u` on the focused buffer.
    fn undo(ws: &mut Workspace) {
        let id = ws.focused_buffer();
        let mut doc = ws.document_mut(id).expect("the focused document");
        assert!(doc.unguarded().undo().is_some(), "something to undo");
    }

    /// #2428 (RFC-0051): a set carried through edits far apart made during its conversion lands where
    /// nvim 0.13.0's extmarks put each diagnostic (the RFC's Appendix A probe, `vim.diagnostic.set` then
    /// the same edits, each extmark read back): through each edit inside the span, the span outside it.
    #[test]
    fn a_carry_lands_where_nvim_puts_each_diagnostic() {
        // P1: one transaction, "//" typed above "bb" and "X" at the start of "ee". nvim: L0 (0,0)-(0,2),
        // L2 (3,0)-(3,2), L4 (5,1)-(5,3).
        let (mut ws, mut c, mut s) = probe();
        edit(&mut ws, &[(3, 3, "//\n"), (12, 12, "X")]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"aa\n//\nbb\ncc\ndd\nXee\n");
        assert_eq!(
            stored(&c, &ws),
            [diag(0, "L0"), diag(9, "L2"), diag(16, "L4")]
        );

        // P2: two transactions, "//" at the top, then "X" at the start of "ee". nvim: L0 (1,0)-(1,2), L2
        // (3,0)-(3,2), L4 (5,1)-(5,3). The span alone put L0 on "//" and L2 on "bb".
        let (mut ws, mut c, mut s) = probe();
        edit(&mut ws, &[(0, 0, "//\n")]);
        edit(&mut ws, &[(15, 15, "X")]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"//\naa\nbb\ncc\ndd\nXee\n");
        assert_eq!(
            stored(&c, &ws),
            [diag(3, "L0"), diag(9, "L2"), diag(16, "L4")]
        );

        // P3: "aa" deleted (`dd`), then "X" at the start of "ee". nvim: L0 invalid, L2 (1,0)-(1,2), L4
        // (3,1)-(3,3). The span alone kept L0 on "bb" and put L2 on "dd".
        let (mut ws, mut c, mut s) = probe();
        edit(&mut ws, &[(0, 3, "")]);
        edit(&mut ws, &[(9, 9, "X")]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"bb\ncc\ndd\nXee\n");
        assert_eq!(stored(&c, &ws), [diag(3, "L2"), diag(10, "L4")]);

        // P4: `dd` on "aa", then `u`. nvim restores L0's extmark: all three stay. The texts are equal, so
        // nothing is inside the span and nothing is replayed: L0 is kept, as before.
        let (mut ws, mut c, mut s) = probe();
        edit(&mut ws, &[(0, 3, "")]);
        undo(&mut ws);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"aa\nbb\ncc\ndd\nee\n");
        assert_eq!(
            stored(&c, &ws),
            [diag(0, "L0"), diag(6, "L2"), diag(12, "L4")]
        );

        // P5, a recorded deviation (docs/design/lsp.md): `dd` on "cc", `u`, then P2's edits. nvim restores
        // L2 (L0 (1,0), L2 (3,0), L4 (5,1)); here L2 is inside the span and its deletion is replayed, so
        // it is dropped, as the store drops a diagnostic whose text is deleted and the deletion undone.
        let (mut ws, mut c, mut s) = probe();
        edit(&mut ws, &[(6, 9, "")]);
        undo(&mut ws);
        edit(&mut ws, &[(0, 0, "//\n")]);
        edit(&mut ws, &[(15, 15, "X")]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"//\naa\nbb\ncc\ndd\nXee\n");
        assert_eq!(stored(&c, &ws), [diag(3, "L0"), diag(16, "L4")]);
        assert_eq!(c.diag_jobs.without_edits(), 0);
    }

    /// P2's two edits, as made while the publish converts: "//" at the top, "X" at the start of "ee".
    fn e1_e2(ws: &mut Workspace) {
        edit(ws, &[(0, 0, "//\n")]);
        edit(ws, &[(15, 15, "X")]);
    }

    /// A third edit, after the carry was built and before it runs: one transaction, "//" at the top and
    /// "Z" at the start of "Xee", so it too has a diagnostic inside its span.
    fn e3(ws: &mut Workspace) {
        edit(ws, &[(0, 0, "//\n"), (15, 15, "Z")]);
    }

    /// Where nvim 0.13.0 puts the probe's diagnostics after `e1_e2` then `e3` (Appendix A, the same
    /// edits): L0 (2,0)-(2,2), L2 (4,0)-(4,2), L4 (6,2)-(6,4).
    fn after_e3(c: &LspCoordinator, ws: &Workspace) {
        assert_eq!(ws.focused().doc.bytes(), b"//\n//\naa\nbb\ncc\ndd\nZXee\n");
        assert_eq!(
            stored(c, ws),
            [diag(6, "L0"), diag(12, "L2"), diag(20, "L4")]
        );
    }

    /// RFC-0051's target rule at T1: a carry that never ran (its worker died) comes back to the loop
    /// without the edits its job held; it is carried to the text as it now stands with the edits since
    /// read again, so an edit made after the carry was built lands where nvim puts it.
    #[test]
    fn a_carry_that_never_ran_reads_its_edits_again() {
        let (mut ws, mut c, mut s) = probe();
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        e1_e2(&mut ws);
        let done = s.wait(oldest(&s));
        let (open, boom) = gated(true);
        let boom = s.submit(TaskKind::JournalHash, doc, rev, boom).unwrap();
        c.apply_diagnostics(done, &mut ws, &mut s); // `Behind`: the carry queues behind `boom`
        assert_eq!(c.diag_jobs.in_flight(), 1);
        e3(&mut ws);
        open.send(()).unwrap();
        let done = s.wait(boom);
        assert_eq!(done.len(), 2, "the carry comes back empty");
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert_eq!(c.diag_jobs.in_flight(), 0, "finished on the loop");
        after_e3(&c, &ws);
    }

    /// RFC-0051's target rule at T2: a carry that comes back `Behind` too is carried on the loop through
    /// the edits since the text it was carried to, read with the current text, not the ones its job held.
    #[test]
    fn a_carry_behind_twice_reads_the_edits_since_its_own_text() {
        let (mut ws, mut c, mut s) = probe();
        e1_e2(&mut ws);
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert_eq!(c.diag_jobs.in_flight(), 1, "carried on the pool");
        e3(&mut ws);
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert_eq!(c.diag_jobs.in_flight(), 0, "finished on the loop");
        after_e3(&c, &ws);
    }

    /// RFC-0051's target rule at T3: a carry over the drain's budget goes to the pool with the target it
    /// was given and the edits read with it.
    #[test]
    fn a_carry_over_the_budget_takes_its_edits_to_the_pool() {
        let (mut ws, mut c, mut s) = probe();
        e1_e2(&mut ws);
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        e3(&mut ws);
        let done = s.wait(oldest(&s));
        c.apply_diagnostics_within(done, &mut ws, &mut s, 0);
        assert!(stored(&c, &ws).is_empty(), "over the budget");
        assert_eq!(c.diag_jobs.in_flight(), 1, "back on the pool");
        c.settle_diagnostics(&mut ws, &mut s);
        after_e3(&c, &ws);
    }

    /// RFC-0051's target rule at T4: a carry the pool refused is held without edits, and finished on the
    /// next drain through the edits since its text, read then.
    #[test]
    fn a_refused_carry_reads_its_edits_when_it_is_finished() {
        let (mut ws, mut c, mut s) = probe();
        e1_e2(&mut ws);
        let done = s.wait(oldest(&s));
        let (open, blocker) = fill_queue(&ws, &mut s);
        c.apply_diagnostics(done, &mut ws, &mut s); // `Behind`: the carry is refused
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (0, 1));
        e3(&mut ws);
        c.apply_diagnostics(Vec::new(), &mut ws, &mut s);
        assert_eq!(c.diag_jobs.deferred(), 0);
        after_e3(&c, &ws);
        empty_queue(&mut s, &open, blocker);
    }

    /// RFC-0051 Q6: a carry across `:e!` under 'undoreload' finds no edits (the log restarted, as the
    /// anchors are retired, D-081) and falls back to the span: the diagnostics inside it are mapped again
    /// by their published positions.
    #[test]
    fn a_carry_across_a_reread_falls_back_to_the_span() {
        let (mut ws, mut c, mut s) = probe();
        assert!(ws.reload_focused_undoable(&b"//\naa\nbb\ncc\ndd\nXee\n"[..]));
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(ws.focused().doc.bytes(), b"//\naa\nbb\ncc\ndd\nXee\n");
        assert_eq!(
            stored(&c, &ws),
            [diag(0, "L0"), diag(6, "L2"), diag(16, "L4")]
        );
        assert_eq!(c.diag_jobs.without_edits(), 1);
    }

    /// RFC-0051 Q7: on the loop, a text too large to diff within the budget is replayed whole through the
    /// edits, which drops a diagnostic whose deletion was undone during the conversion (P4), as the store
    /// would; nvim restores it. Within the budget the span keeps it (the texts are equal). Mapping it
    /// again by its published range, as with no edits kept, would keep it too.
    #[test]
    fn over_the_budget_the_whole_set_is_replayed() {
        for budget in [LOOP_REMAP_BYTES, 60] {
            let (_, mut c, mut s) = setup();
            let text = format!("aa\nbb\ncc\ndd\nee\n{}", "zz\n".repeat(200));
            let mut ws = Workspace::new(text.as_bytes());
            let names = [(0, "L0"), (2, "L2"), (4, "L4")];
            pass(&mut c, &mut ws, &mut s, vec![publish(&names)]);
            edit(&mut ws, &[(0, 3, "")]);
            undo(&mut ws);
            let done = s.wait(oldest(&s));
            let (open, blocker) = fill_queue(&ws, &mut s);
            // Refused: finished on the loop at the next drain. The diff of the 615-byte text costs 76;
            // the replay of three diagnostics through two lists, 48; the remap of three 3-byte lines, six
            // positions, 57.
            c.apply_diagnostics(done, &mut ws, &mut s);
            c.apply_diagnostics_within(Vec::new(), &mut ws, &mut s, budget);
            if budget == LOOP_REMAP_BYTES {
                assert_eq!(
                    stored(&c, &ws),
                    [diag(0, "L0"), diag(6, "L2"), diag(12, "L4")]
                );
            } else {
                assert_eq!(stored(&c, &ws), [diag(6, "L2"), diag(12, "L4")]);
            }
            empty_queue(&mut s, &open, blocker);
        }
    }

    /// #2253: edits that outpace the carry do not hold the set back. An edit lands while every
    /// conversion of the publish is on the pool, so each comes back `Behind`; the first is carried on the
    /// pool, and the carry that comes back `Behind` too is carried to the current text on the loop and
    /// stored, so the set is stored within two drains, still on the text the server meant (#2355).
    #[test]
    fn edits_that_outpace_the_remap_do_not_hold_the_set_back() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
        let mut drains = 0;
        while stored(&c, &ws).is_empty() {
            assert!(drains < 2, "stored within two drains");
            // A line typed above while the conversion is in flight: its result comes back `Behind`.
            type_at(&mut c, &mut ws, 0, "//\n");
            let done = s.wait(oldest(&s));
            c.apply_diagnostics(done, &mut ws, &mut s);
            drains += 1;
        }
        assert_eq!(drains, 2);
        // Carried through both edits: still on "bb" (before #2355, on line 1 of the current text: the
        // second "//").
        assert_eq!(ws.focused().doc.bytes(), b"//\n//\naa\nbb\ncc\n");
        assert_eq!(stored(&c, &ws), [diag(9, "b")]);
        assert_eq!(c.diag_jobs.in_flight(), 0, "nothing left on the pool");
        assert_eq!(c.counts(CONSUMER).rebased, 2);
        assert_eq!(c.counts(CONSUMER).current, 1);
        // The next publish starts with a fresh bound: its first `Behind` goes back to the pool. Its line 2
        // is "aa", read before the edit.
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(2, "a")])]);
        type_at(&mut c, &mut ws, 0, "//\n");
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(12, "b")], "the old set stays");
        assert_eq!(c.diag_jobs.in_flight(), 1, "carried on the pool");
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(9, "a")]);
    }

    /// #2355, RFC-0051 Q7: a carry that falls behind twice and whose text is too large to diff within
    /// the drain's budget is replayed whole through the edits made since, on the loop, not held back. With
    /// no edits kept (past the document's bound), it is mapped again by its published positions, as
    /// before.
    #[test]
    fn a_carry_too_large_for_the_loop_is_replayed_or_mapped_again_there() {
        for past_the_bound in [false, true] {
            let (_, mut c, mut s) = setup();
            let mut ws = Workspace::new("aa\n".repeat(200).as_bytes());
            pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "a")])]);
            type_at(&mut c, &mut ws, 0, "//\n");
            let done = s.wait(oldest(&s));
            c.apply_diagnostics(done, &mut ws, &mut s);
            assert_eq!(c.diag_jobs.in_flight(), 1, "carried on the pool");
            type_at(&mut c, &mut ws, 0, "//\n");
            if past_the_bound {
                for _ in 0..ruse_core::MAX_KEPT_LISTS {
                    type_at(&mut c, &mut ws, 0, "x");
                }
            }
            let done = s.wait(oldest(&s));
            // The diff of the 606-byte text costs 75 (107 past the bound); the replay of one diagnostic
            // through one list, 8; the remap of one 3-byte line, two positions: 19.
            c.apply_diagnostics_within(done, &mut ws, &mut s, 50);
            assert_eq!(c.diag_jobs.in_flight(), 0, "stored on the loop");
            let x = ruse_core::MAX_KEPT_LISTS;
            if past_the_bound {
                // Line 1 of the current text: the second "//", past the typed "x"s.
                assert_eq!(stored(&c, &ws), [diag(x + 3, "a")]);
                assert_eq!(c.diag_jobs.without_edits(), 1);
            } else {
                // Replayed: still on line 1 of the text it was read at, now line 3.
                assert_eq!(stored(&c, &ws), [diag(9, "a")]);
                assert_eq!(c.diag_jobs.without_edits(), 0);
            }
        }
    }

    /// #2253, INV-ASYNC-ORDER: publish N's remap, in flight when publish N+1 comes, is dropped as
    /// superseded; N+1 is stored and N never is.
    #[test]
    fn a_remap_of_an_older_publish_never_overwrites_a_newer_one() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "old")])]);
        type_at(&mut c, &mut ws, 0, "//\n");
        let done = s.wait(oldest(&s));
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert_eq!(c.diag_jobs.in_flight(), 1, "N is mapped again on the pool");
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(2, "new")])]);
        type_at(&mut c, &mut ws, 0, "//\n");
        let dropped = c.counts(CONSUMER).stale_dropped;
        let done = s.wait(oldest(&s)); // N's remap, and N+1's conversion if it is back
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert!(stored(&c, &ws).is_empty(), "N's remap is not stored");
        assert!(
            c.counts(CONSUMER).stale_dropped > dropped,
            "N's remap is dropped"
        );
        assert_eq!(c.counts(CONSUMER).current, 0);
        c.settle_diagnostics(&mut ws, &mut s);
        // N+1 named line 2 of the text it was read at, "bb".
        assert_eq!(ws.focused().doc.bytes(), b"//\n//\naa\nbb\ncc\n");
        assert_eq!(stored(&c, &ws), [diag(9, "new")]);
        assert_eq!(c.counts(CONSUMER).current, 1, "only N+1 is stored");
        assert_eq!(c.diag_jobs.in_flight(), 0);
    }

    /// #2253: the loop's remap budget is per drain, shared by its buffers. Two buffers' remaps come back
    /// `Behind` in one drain with budget for one: the first is mapped on the loop and stored, the second goes
    /// back to the pool and is stored when it comes back.
    #[test]
    fn the_loop_remap_budget_is_shared_by_a_drains_buffers() {
        let (mut ws, mut c, mut s) = setup();
        let a = ws.focused_buffer();
        let b = ws.add_buffer(&b"xx\nyy\n"[..], Some("b.rs".to_string()));
        let type_both = |ws: &mut Workspace| {
            for id in [b, a] {
                assert!(ws.focus_buffer(id));
                let edit = [(BytePos(0), BytePos(0), "//\n".to_string())];
                assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
            }
        };
        let drain_all = |c: &mut LspCoordinator, ws: &mut Workspace, s: &mut Scheduler, budget| {
            let last = s.tasks().running().map(|t| t.id).last().expect("a task");
            let done = s.wait(last);
            assert_eq!(done.len(), 2, "both buffers' results");
            c.apply_diagnostics_within(done, ws, s, budget);
        };
        let of = |c: &LspCoordinator, id| -> Vec<(usize, usize, String)> {
            c.diagnostics_for(id)
                .iter()
                .map(|d| (d.start, d.end, d.message.to_string()))
                .collect()
        };
        let publishes = vec![
            (a, publish(&[(1, "a")]).into()),
            (b, publish(&[(1, "b")]).into()),
        ];
        c.submit_publishes(&mut ws, publishes, Vec::new(), &mut s);
        type_both(&mut ws);
        drain_all(&mut c, &mut ws, &mut s, LOOP_REMAP_BYTES);
        assert_eq!(c.diag_jobs.in_flight(), 2, "both mapped again on the pool");
        type_both(&mut ws);
        // Each set's carry costs the diff of its longer text (15 and 12 bytes: 1 by
        // `DIFF_BYTES_PER_COST`) and its one diagnostic: 9; the budget holds one.
        let cost = 1 + crate::lsp::protocol::POSITION_COST;
        drain_all(&mut c, &mut ws, &mut s, cost + cost / 2);
        let held = [a, b].iter().filter(|&&id| of(&c, id).is_empty()).count();
        assert_eq!(held, 1, "one stored on the loop, the other over the budget");
        assert_eq!(c.diag_jobs.in_flight(), 1, "back on the pool");
        c.settle_diagnostics(&mut ws, &mut s);
        // Each named its buffer's line 1 ("bb", "yy"), now below two typed lines.
        assert_eq!(of(&c, a), [diag(9, "a")]);
        assert_eq!(of(&c, b), [diag(9, "b")]);
        assert_eq!(c.diag_jobs.in_flight(), 0);
    }

    /// INV-ASYNC-ORDER per buffer: a later publish is never overwritten by an earlier one finishing late
    /// (here the earlier one's result is applied after the later one's).
    #[test]
    fn a_later_publish_wins_over_an_earlier_one_finishing_late() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(0, "first")])]);
        let early = s.wait(oldest(&s));
        pass(
            &mut c,
            &mut ws,
            &mut s,
            vec![publish(&[(1, "second"), (2, "second")])],
        );
        let late = s.wait(oldest(&s));
        c.apply_diagnostics(late, &mut ws, &mut s);
        c.apply_diagnostics(early, &mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "second"), diag(6, "second")]);
        assert_eq!(
            c.counts(CONSUMER).stale_dropped,
            1,
            "the earlier one is dropped"
        );
        // ...and freed on the worker, by a job of its own (#2357), not on the loop.
        assert_eq!(c.diag_jobs.binned(), 0);
        assert_eq!(c.diag_jobs.in_flight(), 1, "the dropped set's free job");
        c.settle_diagnostics(&mut ws, &mut s);

        // In one pass only the newest publish is converted; the older one is freed on the worker.
        let two = vec![publish(&[(0, "old")]), publish(&[(2, "new")])];
        pass(&mut c, &mut ws, &mut s, two);
        assert_eq!(c.diag_jobs.in_flight(), 1);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(6, "new")]);

        // An older publish still queued when a newer one comes is cancelled: the worker skips it.
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        let (open, block) = gated(false);
        let blocker = s.submit(TaskKind::JournalHash, doc, rev, block).unwrap();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(0, "queued")])]);
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "newest")])]);
        open.send(()).unwrap();
        let rest = s.wait(blocker).split_off(1);
        c.apply_diagnostics(rest, &mut ws, &mut s);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "newest")]);
    }

    /// Fill the pool's queue behind a job the worker holds: the returned sender lets it go.
    fn fill_queue(ws: &Workspace, s: &mut Scheduler) -> (std::sync::mpsc::Sender<()>, TaskId) {
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        let (open, started, block) = gated_started();
        let blocker = s.submit(TaskKind::JournalHash, doc, rev, block).unwrap();
        started.recv().expect("the worker takes the blocker");
        let filler = || -> Job { Box::new(|| Output::JournalHash([1; 32])) };
        while s
            .submit(TaskKind::JournalHash, doc, rev, filler())
            .is_some()
        {}
        (open, blocker)
    }

    /// Let the blocker go and take every result the queue held (none of them a conversion).
    fn empty_queue(s: &mut Scheduler, open: &std::sync::mpsc::Sender<()>, blocker: TaskId) {
        open.send(()).unwrap();
        let queued = s.tasks().running().count();
        let mut done = s.wait(blocker).len();
        while done < queued {
            let last = s.tasks().running().map(|t| t.id).last().expect("a task");
            done += s.wait(last).len();
        }
    }

    /// #2357: a publish the pool refuses (its queue is full) is not decoded on the loop: it waits for the
    /// next drain, which hands it to the pool again, against the text it was read at; an edit made
    /// meanwhile is carried. A newer publish replaces it.
    #[test]
    fn a_refused_publish_waits_for_the_pool() {
        let (mut ws, mut c, mut s) = setup();
        let (open, blocker) = fill_queue(&ws, &mut s);
        let two = vec![publish(&[(0, "older")]), publish(&[(2, "held")])];
        pass(&mut c, &mut ws, &mut s, two);
        assert!(stored(&c, &ws).is_empty(), "not converted on the loop");
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (0, 1));
        assert_eq!(
            c.diag_jobs.binned(),
            1,
            "the older publish waits to be freed"
        );
        // A drain while the queue is still full: refused again, still held.
        c.apply_diagnostics(Vec::new(), &mut ws, &mut s);
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (0, 1));
        type_at(&mut c, &mut ws, 0, "//\n");
        empty_queue(&mut s, &open, blocker);
        c.apply_diagnostics(Vec::new(), &mut ws, &mut s);
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (1, 0));
        assert_eq!(c.diag_jobs.binned(), 0, "freed by the conversion's job");
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(9, "held")], "\"cc\", carried");

        // Refused, then a newer publish: only the newer one is converted.
        let (open, blocker) = fill_queue(&ws, &mut s);
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(0, "old")])]);
        empty_queue(&mut s, &open, blocker);
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "new")])]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(c.diag_jobs.deferred(), 0);
        assert_eq!(stored(&c, &ws), [diag(3, "new")]);
    }

    /// #2357: a carry the pool refuses is finished on the next drain, on the loop within its budget.
    #[test]
    fn a_refused_carry_is_finished_on_the_next_drain() {
        let (mut ws, mut c, mut s) = setup();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
        type_at(&mut c, &mut ws, 0, "//\n");
        let done = s.wait(oldest(&s));
        let (open, blocker) = fill_queue(&ws, &mut s);
        c.apply_diagnostics(done, &mut ws, &mut s); // `Behind`: the carry is refused
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (0, 1));
        assert!(stored(&c, &ws).is_empty());
        // Over the next drain's budget it goes to the pool, refused again while the queue is full.
        c.apply_diagnostics_within(Vec::new(), &mut ws, &mut s, 0);
        assert_eq!((c.diag_jobs.in_flight(), c.diag_jobs.deferred()), (0, 1));
        c.apply_diagnostics(Vec::new(), &mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(6, "b")], "carried on the loop");
        assert_eq!(c.diag_jobs.deferred(), 0);
        empty_queue(&mut s, &open, blocker);
    }

    /// #2357: a conversion that never ran because its worker died on an earlier job is not decoded on
    /// the loop: its raw params go back to the pool (a new worker), against the text they were read at.
    #[test]
    fn an_orphaned_publish_goes_back_to_the_pool() {
        let (mut ws, mut c, mut s) = setup();
        let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
        let (open, boom) = gated(true);
        let boom = s.submit(TaskKind::JournalHash, doc, rev, boom).unwrap();
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "orphan")])]);
        type_at(&mut c, &mut ws, 0, "//\n");
        open.send(()).unwrap();
        let done = s.wait(boom); // the worker died: the conversion comes back empty
        assert_eq!(done.len(), 2);
        c.apply_diagnostics(done, &mut ws, &mut s);
        assert!(stored(&c, &ws).is_empty(), "not converted on the loop");
        assert_eq!(c.diag_jobs.in_flight(), 1, "back on the pool");
        assert_eq!(s.pool_stats().0, 2, "a new worker");
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(
            stored(&c, &ws),
            [diag(6, "orphan")],
            "read at its text, carried"
        );
    }

    /// #2357: a carry that never ran because its worker died is finished on the loop within the drain's
    /// budget, or goes back to the pool when it is over it.
    #[test]
    fn an_orphaned_carry_is_finished_within_the_budget() {
        for budget in [LOOP_REMAP_BYTES, 0] {
            let (mut ws, mut c, mut s) = setup();
            let (doc, rev) = (ws.focused_buffer(), ws.focused().doc.revision());
            pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
            type_at(&mut c, &mut ws, 0, "//\n");
            let done = s.wait(oldest(&s));
            let (open, boom) = gated(true);
            let boom = s.submit(TaskKind::JournalHash, doc, rev, boom).unwrap();
            c.apply_diagnostics(done, &mut ws, &mut s); // `Behind`: the carry queues behind `boom`
            assert_eq!(c.diag_jobs.in_flight(), 1);
            open.send(()).unwrap();
            let done = s.wait(boom);
            assert_eq!(done.len(), 2, "the carry comes back empty");
            c.apply_diagnostics_within(done, &mut ws, &mut s, budget);
            if budget == 0 {
                assert!(stored(&c, &ws).is_empty(), "over the budget");
                assert_eq!(c.diag_jobs.in_flight(), 1, "back on the pool");
                c.settle_diagnostics(&mut ws, &mut s);
            } else {
                assert_eq!(c.diag_jobs.in_flight(), 0, "finished on the loop");
            }
            assert_eq!(stored(&c, &ws), [diag(6, "b")], "budget {budget}");
        }
    }

    /// The anchors in the focused buffer's document (each stored diagnostic holds two).
    /// The focused document's anchors, every one of them in the diagnostics namespace (#942).
    fn anchors(ws: &Workspace) -> usize {
        let doc = &ws.focused().doc;
        let n = doc.anchor_count();
        assert_eq!(
            n,
            doc.anchor_count_in(crate::ui::window::anchor_ns::DIAGNOSTICS)
        );
        n
    }

    /// Insert `text` at `at` of the focused buffer, and carry the stored diagnostics through it as a frame
    /// does.
    fn type_at(c: &mut LspCoordinator, ws: &mut Workspace, at: usize, text: &str) {
        let edit = [(BytePos(at), BytePos(at), text.to_string())];
        assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        c.follow_diagnostics(ws);
    }

    /// #778: a stored set follows the edits made after it was stored, by anchors (RFC-0039 slice 4): text
    /// typed above or at a diagnostic's start moves it, text typed at its end does not widen it, and a
    /// diagnostic whose text is deleted goes with it (its anchors released). A replaced document (`:e!`)
    /// takes every anchor with its text, and the set with them.
    #[test]
    fn stored_diagnostics_follow_edits_and_go_with_their_text() {
        let (mut ws, mut c, mut s) = setup();
        pass(
            &mut c,
            &mut ws,
            &mut s,
            vec![publish(&[(1, "b"), (2, "c")])],
        );
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "b"), diag(6, "c")]);
        assert_eq!(anchors(&ws), 4, "two anchors per diagnostic");

        // A line typed above: both move down with their text, as nvim's extmarks do.
        type_at(&mut c, &mut ws, 0, "// x\n");
        assert_eq!(ws.focused().doc.bytes(), b"// x\naa\nbb\ncc\n");
        assert_eq!(stored(&c, &ws), [diag(8, "b"), diag(11, "c")]);
        // Typed at the start of "bb": before it. Typed at its end: not part of it.
        type_at(&mut c, &mut ws, 8, "Z");
        type_at(&mut c, &mut ws, 11, "Y");
        assert_eq!(ws.focused().doc.bytes(), b"// x\naa\nZbbY\ncc\n");
        assert_eq!(stored(&c, &ws), [diag(9, "b"), diag(13, "c")]);

        // "bb" deleted: its diagnostic goes, and so do its anchors.
        let del = [(BytePos(9), BytePos(11), String::new())];
        assert!(ws.apply_edits(&del, TransactionOrigin::UserInput));
        c.follow_diagnostics(&mut ws);
        assert_eq!(stored(&c, &ws), [diag(11, "c")]);
        assert_eq!(anchors(&ws), 2);

        // A re-read (`:e!`) retires every anchor (D-081); the set comes back from the positions the server
        // published, against the new text, anchored afresh (nvim's `BufRead`), even the one deleted
        // before. The lifecycle hook does it; a follow that sees the anchors gone first does the same.
        ws.reload_focused(&b"aa\nbb\ncc\n"[..]);
        let id = ws.focused_buffer();
        c.reread_diagnostics(&mut ws, id);
        assert_eq!(stored(&c, &ws), [diag(3, "b"), diag(6, "c")]);
        assert_eq!(anchors(&ws), 4, "new anchors only");
        type_at(&mut c, &mut ws, 0, "\n");
        assert_eq!(
            stored(&c, &ws),
            [diag(4, "b"), diag(7, "c")],
            "they follow again"
        );
        // Under 'undoreload' (#2187): the same, through `follow`. Past the end, positions clamp.
        assert!(ws.reload_focused_undoable(&b"aa\nbb\n"[..]));
        c.follow_diagnostics(&mut ws);
        assert_eq!(stored(&c, &ws), [diag(3, "b"), (6, 6, "c".to_string())]);
        assert_eq!(anchors(&ws), 4);

        // A new publish replaces the set and releases the old anchors.
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(0, "a")])]);
        c.settle_diagnostics(&mut ws, &mut s);
        pass(&mut c, &mut ws, &mut s, vec![publish(&[(1, "b")])]);
        c.settle_diagnostics(&mut ws, &mut s);
        assert_eq!(stored(&c, &ws), [diag(3, "b")]);
        assert_eq!(anchors(&ws), 2, "the replaced set's anchors are released");

        // Dropped while its buffer lives (`:untrust`): the anchors go at the next follow.
        c.forget_buffer(ws.focused_buffer());
        c.follow_diagnostics(&mut ws);
        assert_eq!(anchors(&ws), 0);
    }

    /// A publish of points (empty ranges): `(line, character)` each.
    fn points(at: &[(u32, u32)]) -> Value {
        let diags: Vec<Value> = at
            .iter()
            .map(|(line, ch)| {
                let p = json!({"line": line, "character": ch});
                json!({"range": {"start": p, "end": p}, "severity": 1, "message": "p"})
            })
            .collect();
        json!({"uri": "file:///a.rs", "diagnostics": diags})
    }

    /// The focused buffer of a workspace on `text`, with the points `at` published and stored.
    fn with_points(text: &str, at: &[(u32, u32)]) -> (Workspace, LspCoordinator, Scheduler) {
        let (_, mut c, mut s) = setup();
        let mut ws = Workspace::new(text.as_bytes());
        pass(&mut c, &mut ws, &mut s, vec![points(at)]);
        c.settle_diagnostics(&mut ws, &mut s);
        (ws, c, s)
    }

    /// Delete `from..to` of the focused buffer and follow, as a frame does.
    fn delete(c: &mut LspCoordinator, ws: &mut Workspace, from: usize, to: usize) {
        let del = [(BytePos(from), BytePos(to), String::new())];
        assert!(ws.apply_edits(&del, TransactionOrigin::UserInput));
        c.follow_diagnostics(ws);
    }

    fn pt(at: usize) -> (usize, usize, String) {
        (at, at, "p".to_string())
    }

    /// #778: a point diagnostic (an empty range) stays a point, is anchored over one character as nvim's
    /// (widened to one column, the column clamped to the line's last character: `set_position_extmarks`),
    /// and goes with that character: mid-line the one it stands before, at a non-empty line's end the
    /// line's last one (where `A` and typing leave it), on an empty line the line break (`dd`).
    #[test]
    fn a_point_diagnostic_goes_with_the_text_around_it() {
        // Before "b" (3), at the end of "bb" (5: over the last "b"), before "c" (6).
        let (mut ws, mut c, _s) = with_points("aa\nbb\ncc\n", &[(1, 0), (1, 2), (2, 0)]);
        assert_eq!(stored(&c, &ws), [pt(3), pt(5), pt(6)]);
        assert_eq!(anchors(&ws), 6);
        // Typed before the first: it moves with its "b"; so do the others.
        type_at(&mut c, &mut ws, 3, "x"); // "aa\nxbb\ncc\n"
        assert_eq!(stored(&c, &ws), [pt(4), pt(6), pt(7)]);
        // `A` and typing at the line's end: the end point stays over the last "b" (nvim).
        type_at(&mut c, &mut ws, 6, "y"); // "aa\nxbby\ncc\n"
        assert_eq!(stored(&c, &ws), [pt(4), pt(6), pt(8)]);
        // `dd` on "xbby": both points on it go; the one before "c" stays.
        delete(&mut c, &mut ws, 3, 8); // "aa\ncc\n"
        assert_eq!(stored(&c, &ws), [pt(3)]);
        assert_eq!(anchors(&ws), 2);
        // `x` on the "c" it stands before: it goes.
        delete(&mut c, &mut ws, 3, 4);
        assert!(stored(&c, &ws).is_empty());
        assert_eq!(anchors(&ws), 0);

        // `x` on a line's last character drops the point at the line's end.
        let (mut ws, mut c, _s) = with_points("ab\n", &[(0, 2)]);
        assert_eq!(stored(&c, &ws), [pt(2)]);
        delete(&mut c, &mut ws, 1, 2);
        assert!(stored(&c, &ws).is_empty());

        // A point on an empty line goes with `dd` on it (its line break), not onto the next line.
        let (mut ws, mut c, _s) = with_points("aa\n\ncc\n", &[(1, 0)]);
        assert_eq!(stored(&c, &ws), [pt(3)]);
        delete(&mut c, &mut ws, 3, 4);
        assert!(stored(&c, &ws).is_empty());
        // ...also in a `\r\n` text.
        let (mut ws, mut c, _s) = with_points("aa\r\n\r\ncc\r\n", &[(1, 0)]);
        assert_eq!(stored(&c, &ws), [pt(4)]);
        delete(&mut c, &mut ws, 4, 6);
        assert!(stored(&c, &ws).is_empty());

        // `dd` on a last line with no line break after it: the point at its end goes.
        let (mut ws, mut c, _s) = with_points("aa\nbb", &[(1, 2)]);
        assert_eq!(stored(&c, &ws), [pt(5)]);
        delete(&mut c, &mut ws, 2, 5);
        assert!(stored(&c, &ws).is_empty());
        assert_eq!(anchors(&ws), 0);
    }

    /// #778: a publish for a buffer open to a server but not focused is stored for that buffer, and follows
    /// its edits; one for a file no such buffer holds is freed.
    #[test]
    fn a_publish_for_an_unfocused_buffer_is_kept() {
        use crate::lsp::client::{Polled, Published};
        let (mut ws, mut c, mut s) = setup();
        let a = ws.focused_buffer();
        let b = ws.add_buffer(&b"xx\nyy\n"[..], Some("b.rs".to_string()));
        assert_eq!(ws.focused_buffer(), a, "b is not focused");
        for (id, uri) in [(a, "file:///w/a.rs"), (b, "file:///w/b.rs")] {
            let rev = ws.document(id).unwrap().revision();
            let doc = super::super::doc_sync::LspDoc::opened(uri, 1, rev);
            c.lsp_docs.insert(id, doc);
        }
        let published = |uri: &str| Published {
            uri: uri.to_string(),
            params: publish(&[(1, "y")]).into(),
        };
        let polled = Polled {
            diagnostics: vec![published("file:///w/b.rs"), published("file:///w/c.rs")],
            ..Default::default()
        };
        let mut status = crate::app::messages::Status::default();
        let mut drained = super::super::sync_poll::Drained::default();
        let focus = (a, Some(std::path::Path::new("/w/a.rs")));
        c.ingest(&ws, "fake", polled, focus, &mut status, &mut drained);
        c.submit_drained(&mut ws, &mut drained, &mut s);
        c.settle_diagnostics(&mut ws, &mut s);
        let of = |c: &LspCoordinator, id| -> Vec<(usize, usize, String)> {
            c.diagnostics_for(id)
                .iter()
                .map(|d| (d.start, d.end, d.message.to_string()))
                .collect()
        };
        assert_eq!(of(&c, b), [diag(3, "y")], "kept for the unfocused buffer");
        assert!(of(&c, a).is_empty());
        assert_eq!(c.counts(CONSUMER).current, 1, "the other file's is freed");

        // Edited while unfocused (`:bufdo`): the set follows.
        assert!(ws.focus_buffer(b));
        let edit = [(BytePos(0), BytePos(0), "//\n".to_string())];
        assert!(ws.apply_edits(&edit, TransactionOrigin::UserInput));
        assert!(ws.focus_buffer(a));
        c.follow_diagnostics(&mut ws);
        assert_eq!(of(&c, b), [diag(6, "y")]);
    }
}
