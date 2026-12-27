//! A completion reply read and freed on the worker pool (#2353), as #2246 moved `publishDiagnostics`
//! there: a 10,000-item reply costs about 4-5 ms to parse and 6-11 ms to free, past RFC-0038's ~2 ms bar
//! for one message on the loop.
//!
//! The pass hands an admitted reply to the pool ([`LspCoordinator::submit_completion`]); the worker reads
//! it into a [`CompletionList`] and returns it as the job's result ([`Output::Completion`]). When the loop
//! drains the pool's results it opens the menu on the list ([`LspCoordinator::apply_completion_jobs`]) if
//! the request is still the latest and its buffer still in Insert mode, with the prefix typed by then; the
//! menu shows one wake later than it did. What completion lets go on the loop (a reply that is superseded
//! or stale, a menu a newer reply or a filter replaced, a closed one, the items an accept did not take)
//! goes to [`LspCoordinator::trash`], which the pass hands to the pool to free
//! ([`LspCoordinator::flush_trash`]).
//!
//! The loop picks the completion jobs' results out by task ([`LspCoordinator::completion_tasks`]) before
//! the diagnostics apply sees the rest. The reply waits in the job's slot until the worker takes it, so a
//! job that never runs (the pool refused it, or its worker died first) leaves it for the loop to read.

use std::sync::{Arc, Mutex, PoisonError};

#[cfg(test)]
use ruse_core::Freshness;
use ruse_core::{Stamped, Workspace};

use super::super::LspCoordinator;
use crate::app::dispatch::Files;
use crate::lsp;
use crate::lsp::protocol::CompletionList;
use crate::sched::{Completion, Output, Scheduler, TaskId, TaskKind};

/// A read job's slot: the reply until the worker reads it. The list comes back in the job's result
/// ([`Output::Completion`]); the slot keeps the reply for the loop when the job never runs (the pool
/// refused it, or its worker died first).
pub(in crate::app::lsp_coordinator) type Slot = Arc<Mutex<Option<lsp::Opaque>>>;

/// The read in flight for the latest completion request.
pub(in crate::app::lsp_coordinator) struct ParseJob {
    pub(in crate::app::lsp_coordinator) task: TaskId,
    /// The request it answers.
    pub(in crate::app::lsp_coordinator) rid: i64,
    /// Where the keyword run before the cursor started when the reply was taken: the word the request
    /// completes. The menu opens only while the cursor is still in that word.
    pub(in crate::app::lsp_coordinator) start: usize,
    pub(in crate::app::lsp_coordinator) slot: Slot,
}

/// Read what `slot` still holds: the worker's part of a read job, or the loop's when the job never ran.
/// `None` when it holds nothing (a worker panicked reading it).
fn read(slot: &Slot) -> Option<CompletionList> {
    let reply = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    reply.map(lsp::protocol::parse_completion_list)
}

/// Where the keyword run before the focused cursor starts (the completion's start, #2338). A cursor
/// before an earlier start gives an earlier start, so an unchanged start also means the cursor is at or
/// after it.
fn word_start(ws: &Workspace) -> usize {
    let bytes = ws.focused().doc.bytes();
    let cur = ws.focused().view.cursor().0.min(bytes.len());
    cur - super::identifier_prefix_len(bytes, cur)
}

impl LspCoordinator {
    /// Let `x` go off the loop: the next pass hands it to the pool to free.
    pub(in crate::app::lsp_coordinator) fn trash(&mut self, x: impl Send + 'static) {
        self.trash.push(Box::new(x));
    }

    /// Hand what completion let go to the pool to free, as one job. A job the pool refuses is freed here.
    pub(in crate::app::lsp_coordinator) fn flush_trash(
        &mut self,
        ws: &Workspace,
        sched: &mut Scheduler,
    ) {
        if self.trash.is_empty() {
            return;
        }
        let trash = std::mem::take(&mut self.trash);
        let (doc, base) = (ws.focused_buffer(), ws.focused().doc.revision());
        let work = Box::new(move || {
            drop(trash);
            Output::Completion(None)
        });
        if let Some(task) = sched.submit(TaskKind::LspCompletion, doc, base, work) {
            self.completion_tasks.insert(task);
        }
    }

    /// A completion reply the pass took (#2353): unless it is the latest request, admitted by the
    /// freshness rule and for the buffer still in Insert mode (the checks of
    /// [`LspCoordinator::take_completion`]), it is let go; else the pool reads it, superseding a parse
    /// still in flight, and [`LspCoordinator::apply_completion_jobs`] opens the menu on it. A job the
    /// pool refuses is read here at once.
    pub(in crate::app::lsp_coordinator) fn submit_completion(
        &mut self,
        rid: i64,
        reply: Stamped<lsp::Opaque>,
        ws: &Workspace,
        files: &Files,
        sched: &mut Scheduler,
    ) {
        let insert_doc = Self::insert_doc(ws);
        let snap = ws.focused().doc.snapshot();
        let here = (snap.bytes(), ws.focused().view.cursor().0);
        if let Some(result) = self.take_completion(rid, reply, ws, insert_doc, here) {
            self.submit_read(rid, result, ws, files, sched);
        }
    }

    /// [`LspCoordinator::submit_completion`] with a reply stamped so that it is at `fresh`
    /// ([`super::super::stamp_at`]), judged there, for a test.
    #[cfg(test)]
    pub(in crate::app::lsp_coordinator) fn submit_completion_at(
        &mut self,
        rid: i64,
        fresh: Freshness,
        result: lsp::Opaque,
        ws: &Workspace,
        files: &Files,
        sched: &mut Scheduler,
    ) {
        self.seq += 1;
        let (judge, reply) = super::super::stamp_at(self.seq, fresh, result);
        let snap = ws.focused().doc.snapshot();
        let here = (snap.bytes(), ws.focused().view.cursor().0);
        if let Some(result) = self.take_completion(rid, reply, &judge, Self::insert_doc(ws), here) {
            self.submit_read(rid, result, ws, files, sched);
        }
    }

    /// Hand a taken completion reply to the pool to read.
    fn submit_read(
        &mut self,
        rid: i64,
        result: lsp::Opaque,
        ws: &Workspace,
        files: &Files,
        sched: &mut Scheduler,
    ) {
        if let Some(old) = self.parse_job.take() {
            // Cancelled, its result still comes back (empty when it never ran) and is let go there:
            // its task stays in `completion_tasks`, so the diagnostics apply never sees it. The reply or
            // list goes with its slot.
            sched.cancel(old.task);
            self.trash(old.slot);
        }
        let start = word_start(ws);
        let slot: Slot = Arc::new(Mutex::new(Some(result)));
        let work = {
            let slot = Arc::clone(&slot);
            Box::new(move || Output::Completion(read(&slot)))
        };
        let doc = ws.focused_buffer();
        match sched.submit(
            TaskKind::LspCompletion,
            doc,
            ws.focused().doc.revision(),
            work,
        ) {
            Some(task) => {
                self.completion_tasks.insert(task);
                self.parse_job = Some(ParseJob {
                    task,
                    rid,
                    start,
                    slot,
                });
            }
            // Refused: read here at once.
            None => self.open_read(rid, start, read(&slot), ws, files),
        }
    }

    /// Apply the pool's completion results among `done` (#2353), returning the others in order: a read
    /// of the latest request opens the menu; one that was superseded, or whose request was closed or left
    /// Insert mode meanwhile, is let go. A read whose job never ran (its worker died) is done here.
    pub(crate) fn apply_completion_jobs(
        &mut self,
        done: Vec<Completion>,
        ws: &Workspace,
        files: &Files,
        sched: &mut Scheduler,
    ) -> Vec<Completion> {
        let mut rest = Vec::with_capacity(done.len());
        for c in done {
            if !self.completion_tasks.remove(&c.task) {
                rest.push(c);
                continue;
            }
            let job = match &self.parse_job {
                Some(j) if j.task == c.task => self.parse_job.take(),
                _ => None,
            };
            match (job, c.output) {
                (Some(job), Some(Output::Completion(list))) => {
                    self.open_read(job.rid, job.start, list, ws, files);
                }
                // It never ran: its reply is still in the slot.
                (Some(job), None) => {
                    let list = read(&job.slot);
                    self.open_read(job.rid, job.start, list, ws, files);
                }
                // A superseded read, or a free job: what it gives back goes to the pool too.
                (None, Some(Output::Completion(Some(list)))) => self.trash(list),
                _ => {}
            }
        }
        // A task whose buffer was wiped was ended without a result (`cancel_doc`): it never comes back.
        // Every result already drained is in `done`, so what is not running any more is gone.
        let running: std::collections::HashSet<TaskId> =
            sched.tasks().running().map(|t| t.id).collect();
        self.completion_tasks.retain(|t| running.contains(t));
        self.flush_trash(ws, sched);
        rest
    }

    /// Open the menu on `list`, the reply to request `rid`, read, if that request is still the latest,
    /// its buffer still focused in Insert mode and the cursor still in the word it completes (the keyword
    /// run before the cursor still starts at `start`), against the prefix before the cursor now; else let
    /// it go and forget the request ([`LspCoordinator::reply_not_shown`]). The buffer may have moved since
    /// the reply was taken: keys typed into the word refilter it, as a key over the open menu does; keys
    /// that left the word (`foo.` then `x y`) would open the menu away from the request.
    fn open_read(
        &mut self,
        rid: i64,
        start: usize,
        list: Option<CompletionList>,
        ws: &Workspace,
        files: &Files,
    ) {
        // `None`: its worker panicked reading it, and the request has no reply to show.
        let Some(list) = list else {
            if Some(rid) == self.completion_req {
                self.reply_not_shown(None);
            }
            return;
        };
        if Some(rid) != self.completion_req || Self::insert_doc(ws) != self.completion_doc {
            self.trash(list);
            return;
        }
        let snap = ws.focused().doc.snapshot();
        let cur = ws.focused().view.cursor().0.min(snap.len());
        if word_start(ws) != start {
            self.trash(list);
            let on_row = self.on_request_row(snap.bytes(), cur);
            self.reply_not_shown(Some(on_row));
            // Asked again now: a pool read may land after the pass's refilter.
            if std::mem::take(&mut self.refilter) {
                let rev = ws.focused().doc.revision();
                self.refilter_completion(ws, files, snap.bytes(), rev);
            }
            return;
        }
        self.open_completion(list, cur, snap.bytes());
        self.send_pending_resolve(ws, files, ws.focused().doc.revision());
    }

    /// Wait for every completion job on `sched`'s pool and apply it (a test's pass).
    #[cfg(test)]
    pub(crate) fn settle_completion(
        &mut self,
        ws: &Workspace,
        files: &Files,
        sched: &mut Scheduler,
    ) {
        while let Some(&task) = self.completion_tasks.iter().next() {
            let done = sched.wait(task);
            let rest = self.apply_completion_jobs(done, ws, files, sched);
            sched.requeue(rest);
            // A task the scheduler ended without a result (its buffer was wiped) never comes back.
            if sched.tasks().running().all(|t| t.id != task) {
                self.completion_tasks.remove(&task);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use ruse_core::{BytePos, Freshness, Workspace};
    use serde_json::json;

    use super::{read, Slot};
    use crate::app::dispatch::Files;
    use crate::app::lsp_coordinator::LspCoordinator;
    use crate::sched::{Mode, Scheduler, TaskKind};

    /// A coordinator and an Insert-mode buffer holding `text`, the cursor at its end, whose latest
    /// completion request is `rid`.
    fn asked(text: &str, rid: i64) -> (Workspace, LspCoordinator) {
        let mut ws = Workspace::new(text.as_bytes());
        ws.apply(&ruse_core::Command::EnterInsert);
        ws.place_focused_cursor(BytePos(text.len()));
        let mut c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        c.completion_req = Some(rid);
        c.completion_doc = Some(ws.focused_buffer());
        (ws, c)
    }

    fn reply() -> crate::lsp::Opaque {
        json!({"items": [{"label": "width"}, {"label": "window"}, {"label": "fold"}]}).into()
    }

    /// The completion jobs `sched` holds whose results the loop has not taken.
    fn jobs(sched: &Scheduler) -> usize {
        let kind = TaskKind::LspCompletion;
        sched.tasks().running().filter(|t| t.kind == kind).count()
    }

    fn labels(c: &LspCoordinator) -> Option<String> {
        c.completion.as_ref().map(|m| m.labels().join(" "))
    }

    /// #2353: a pass hands an admitted reply to the pool, so the menu is not opened on the loop; it opens
    /// when the loop takes the read reply, filtered by the prefix typed by then. A reply whose request was
    /// dismissed meanwhile, or that a newer reply superseded, opens nothing, and what it held is freed
    /// on the pool.
    #[test]
    fn a_reply_is_read_on_the_pool_and_opens_with_the_prefix_typed_since() {
        let files = Files::new();
        let mut sched = Scheduler::new(Mode::Wake);

        let (mut ws, mut c) = asked("let wi", 1);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        assert!(c.completion.is_none(), "not read on the loop");
        assert_eq!(jobs(&sched), 1, "read on the pool");
        // A key typed before the read comes back: the menu opens filtered by `wid`.
        let mut recorded = Vec::new();
        let edit = vec![(BytePos(6), BytePos(6), "d".to_string())];
        let mut rec = |ws: &mut Workspace, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded);
        assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
            &mut ws, &mut rec, edit
        ));
        ws.place_focused_cursor(BytePos(7));
        c.settle_completion(&ws, &files, &mut sched);
        assert_eq!(labels(&c).as_deref(), Some("width"));
        assert_eq!(jobs(&sched), 0);

        // Dismissed before the read comes back: nothing opens; the slot goes to the pool to free.
        let (ws, mut c) = asked("let wi", 1);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        c.close_completion();
        assert!(c.parse_job.is_none() && c.trash.len() == 1);
        c.settle_completion(&ws, &files, &mut sched);
        assert!(c.completion.is_none() && c.trash.is_empty());
        assert_eq!(jobs(&sched), 0, "the read and the free came back");

        // Superseded by a newer reply: only the newer one opens; the older read is cancelled.
        let (ws, mut c) = asked("let wi", 1);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        c.completion_req = Some(2);
        let newer = json!({"items": [{"label": "wide"}]}).into();
        c.submit_completion_at(2, Freshness::Current, newer, &ws, &files, &mut sched);
        c.settle_completion(&ws, &files, &mut sched);
        assert_eq!(labels(&c).as_deref(), Some("wide"));

        // Not the latest request, or stale: let go at once, freed on the pool, nothing read.
        let (ws, mut c) = asked("let wi", 2);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        c.submit_completion_at(2, Freshness::Behind, reply(), &ws, &files, &mut sched);
        assert!(c.parse_job.is_none() && c.trash.len() == 2);
        c.flush_trash(&ws, &mut sched);
        assert_eq!(jobs(&sched), 1, "one job frees both");
        c.settle_completion(&ws, &files, &mut sched);
        assert!(c.completion.is_none() && jobs(&sched) == 0);
    }

    /// #2353 (review): a read that comes back after the cursor left the word it completes opens nothing
    /// and forgets the request: on `foo.`, keys `x y` typed before the read is taken would otherwise open
    /// the menu at `y`, showing `yes`. On main no menu showed there (the reply was taken against the
    /// buffer as it was).
    #[test]
    fn a_read_taken_after_the_cursor_left_the_word_opens_nothing() {
        let files = Files::new();
        let mut sched = Scheduler::new(Mode::Wake);
        let (mut ws, mut c) = asked("foo.", 1);
        let items = json!({"items": [{"label": "bar"}, {"label": "yes"}]}).into();
        c.submit_completion_at(1, Freshness::Current, items, &ws, &files, &mut sched);
        let mut recorded = Vec::new();
        let mut rec = |ws: &mut Workspace, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded);
        let edit = vec![(BytePos(4), BytePos(4), "x y".to_string())];
        assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
            &mut ws, &mut rec, edit
        ));
        ws.place_focused_cursor(BytePos(7));
        c.settle_completion(&ws, &files, &mut sched);
        assert_eq!(
            labels(&c),
            None,
            "the menu does not open away from the request"
        );
        assert_eq!(c.completion_req, None);
        assert_eq!(c.trash.len(), 0, "the list went to the pool");
    }

    /// #2522 (round 1): the reply to an incomplete list's re-request, taken before `<CR>` and read after
    /// it (the reply arrived first): the cursor left its row, so the read is not shown and, as nvim's
    /// reply callback ends the context before its row check, the list is not asked again. The same read
    /// with the cursor moved within the row (`<Left>`) is one nvim shows there: the context goes on.
    #[test]
    fn a_read_off_its_row_ends_the_incomplete_context() {
        let files = Files::new();
        let mut sched = Scheduler::new(Mode::Wake);
        for (edit, at, on_row) in [("\n", 5, false), ("", 3, true)] {
            let (mut ws, mut c) = asked("foo.", 1);
            c.auto.incomplete = true;
            let items = json!({"isIncomplete": true, "items": [{"label": "bar"}]}).into();
            c.submit_completion_at(1, Freshness::Current, items, &ws, &files, &mut sched);
            let mut recorded = Vec::new();
            let mut rec =
                |ws: &mut Workspace, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded);
            let edit = vec![(BytePos(4), BytePos(4), edit.to_string())];
            assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
                &mut ws, &mut rec, edit
            ));
            ws.place_focused_cursor(BytePos(at));
            c.settle_completion(&ws, &files, &mut sched);
            assert_eq!(labels(&c), None, "{on_row}: not shown");
            assert_eq!(c.completion_req, None, "{on_row}: the request is over");
            assert_eq!(c.auto.incomplete, on_row, "{on_row}: the context");
        }
    }

    /// #2353 (review): the result of a read a newer reply superseded is cancelled and still comes back;
    /// it is taken here, not handed on to the diagnostics apply. A task whose buffer was wiped never
    /// comes back, and is forgotten.
    #[test]
    fn a_superseded_read_is_taken_here_and_a_wiped_one_forgotten() {
        let files = Files::new();
        let mut sched = Scheduler::new(Mode::Wake);
        let (ws, mut c) = asked("let wi", 1);
        let first = json!({"items": [{"label": "width"}]}).into();
        c.submit_completion_at(1, Freshness::Current, first, &ws, &files, &mut sched);
        c.completion_req = Some(2);
        let newer = json!({"items": [{"label": "wide"}]}).into();
        c.submit_completion_at(2, Freshness::Current, newer, &ws, &files, &mut sched);
        let task = c.parse_job.as_ref().expect("the newer read").task;
        let done = sched.wait(task);
        let rest = c.apply_completion_jobs(done, &ws, &files, &mut sched);
        assert!(rest.is_empty(), "nothing goes on to the diagnostics apply");
        assert_eq!(labels(&c).as_deref(), Some("wide"));
        c.settle_completion(&ws, &files, &mut sched);
        assert!(c.completion_tasks.is_empty());

        let (ws, mut c) = asked("let wi", 1);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        sched.close_owner(ws.focused_buffer());
        let rest = c.apply_completion_jobs(Vec::new(), &ws, &files, &mut sched);
        assert!(
            rest.is_empty() && c.completion_tasks.is_empty(),
            "the wiped read is forgotten"
        );
    }

    /// #2353, through a pass: the latest request's reply is handed to the pool, not read on the loop, and
    /// the reply to a superseded request (its pending entry gone) is freed on the pool too; the menu opens
    /// when the loop takes the read.
    #[cfg(unix)]
    #[test]
    fn a_pass_reads_and_frees_completion_replies_on_the_pool() {
        use crate::app::lsp_coordinator::tests::{fake_server, until_ready, INIT_REPLY};
        use crate::app::lsp_coordinator::{LspKind, HANG_GUARD};
        use std::time::{Duration, Instant};
        let (ws, mut c) = asked("let wi", 0);
        let doc = ws.focused_buffer();
        let rev = ws.focused().doc.revision();
        let mut sched = Scheduler::new(Mode::Wake);
        // `initialize` is request 1; the server answers completions 2 (superseded) and 3 once it read 3
        // (its id as serde_json writes it, keys sorted), and keeps its stdout open.
        let dir = crate::TestDir::new("lsp-parse-pool");
        let r2 = r#"{"jsonrpc":"2.0","id":2,"result":{"items":[{"label":"stale"}]}}"#;
        let r3 =
            r#"{"jsonrpc":"2.0","id":3,"result":{"items":[{"label":"width"},{"label":"fold"}]}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .reply(INIT_REPLY)
            .after_text(r#"{"id":3,"jsonrpc":"2.0","method":"textDocument/completion""#)
            .reply(r2)
            .reply(r3)
            .idle();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        // Past `initialize` (its reply read), so the requests are written at once (#2366).
        until_ready(c.lsp.get_mut("rust-analyzer").unwrap());
        let complete = |c: &mut LspCoordinator| {
            let params = json!({}).into();
            let kind = LspKind::Completion;
            c.send_at(
                "rust-analyzer",
                "textDocument/completion",
                params,
                kind,
                doc,
                rev,
            )
        };
        assert_eq!(complete(&mut c), Some(2));
        c.completion_req = complete(&mut c);
        assert_eq!(c.completion_req, Some(3), "2 is superseded and forgotten");
        let both = r2.len() + r3.len();
        let begun = Instant::now();
        while c.queued("rust-analyzer").map(|q| q.0) != Some(both) {
            assert!(begun.elapsed() < HANG_GUARD, "the replies never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        let files = Files::new();
        let mut status = crate::app::messages::Status::default();
        let mut ws = ws;
        let snap = ws.focused().doc.snapshot();
        let now = Instant::now();
        let mut pass = c.begin_pass(&ws, &files, &snap, now, &mut status, &mut sched);
        c.take_all(&ws, &mut pass, &mut status);
        c.end_pass(&mut ws, &files, &snap, pass, &mut status, &mut sched);
        assert!(c.completion.is_none(), "the reply is not read on the loop");
        assert!(c.parse_job.is_some() && c.trash.is_empty());
        assert_eq!(jobs(&sched), 2, "the read of 3 and the free of 2");
        c.settle_completion(&ws, &files, &mut sched);
        assert_eq!(labels(&c).as_deref(), Some("width"));
        assert_eq!(jobs(&sched), 0);
    }

    /// #2353: what the loop lets go of an open menu (the menu a newer reply or a filter replaced, a
    /// closed one, the items an accept left) is not freed on the loop but handed to the pool.
    #[test]
    fn a_replaced_or_closed_menu_is_freed_on_the_pool() {
        let files = Files::new();
        let mut sched = Scheduler::new(Mode::Wake);
        let (ws, mut c) = asked("let wi", 1);
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        c.settle_completion(&ws, &files, &mut sched);
        assert!(c.trash.is_empty() && c.completion.is_some());
        c.submit_completion_at(1, Freshness::Current, reply(), &ws, &files, &mut sched);
        c.settle_completion(&ws, &files, &mut sched);
        assert!(c.completion.is_some());
        assert!(
            c.trash.is_empty(),
            "the replaced menu was handed to the pool"
        );
        c.close_completion();
        assert_eq!(c.trash.len(), 1, "the closed menu waits for the pass");
        c.flush_trash(&ws, &mut sched);
        assert!(c.trash.is_empty() && jobs(&sched) == 1);
        c.settle_completion(&ws, &files, &mut sched);
    }

    /// #2353: a read whose job never ran (the pool refused it, or its worker died first) is read on the
    /// loop; one whose worker panicked leaves the request without a reply.
    #[test]
    fn a_read_that_never_ran_is_done_on_the_loop() {
        let files = Files::new();
        let (ws, mut c) = asked("let wi", 1);
        let slot: Slot = Arc::new(Mutex::new(Some(reply())));
        c.open_read(1, 4, read(&slot), &ws, &files);
        assert_eq!(labels(&c).as_deref(), Some("width window"));

        let (ws, mut c) = asked("let wi", 1);
        let slot: Slot = Arc::new(Mutex::new(None));
        c.open_read(1, 4, read(&slot), &ws, &files);
        assert!(c.completion.is_none() && c.completion_req.is_none());
    }
}
