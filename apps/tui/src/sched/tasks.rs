//! Task records (RFC-0038 slice 2): one per piece of background work in flight, so `:checkhealth` and the
//! `sched.task.*` log events can say what runs. A record has an id, a kind, the document and the base
//! revision its result is computed against, and a cancel token. The first kind is an LSP request: opened
//! when it is sent (never for a request the client did not send, #2248), ended when its reply (a result or
//! an error) arrives, cancelled when its document is wiped, a newer request of its kind supersedes it, its
//! deadline passes, or its server can no longer answer (#2213). The LSP coordinator sends the server
//! `$/cancelRequest` for one cancelled while the server can still answer (slice 4, #1021), and drops its
//! pending entry, so a reply that still comes is dropped unseen. The second kind (slice 3) is a worker-pool job,
//! the journal's base hash, then (#2246) an LSP diagnostics conversion: opened when it is submitted, ended
//! when the loop drains its result, cancelled when its document is wiped (the worker skips it if it has not
//! started).

use super::{BTreeMap, CancelToken, DocumentId, Revision};

/// A task's id: never reused within its [`Tasks`] registry. There are two (the LSP coordinator's requests
/// and the scheduler's pool jobs), each numbering from 1, so an id names a task only with its registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TaskId(u64);

/// What a task is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskKind {
    /// A request to language server `server` (its key), with the JSON-RPC id `request` the client gave it.
    LspRequest {
        server: String,
        request: i64,
        method: String,
    },
    /// A worker-pool job: the SHA-256 of a large document's base text for its journal (RFC-0023 §5).
    JournalHash,
    /// A worker-pool job: a `publishDiagnostics` converted against its document's snapshot (#2246).
    LspDiagnostics,
    /// A worker-pool job: a completion reply read into the menu's items, or the completion data the loop
    /// let go freed (#2353).
    LspCompletion,
}

impl TaskKind {
    /// The kind as `:checkhealth` groups it and the log names it: `lsp textDocument/hover`.
    pub(crate) fn label(&self) -> String {
        match self {
            TaskKind::LspRequest { method, .. } => format!("lsp {method}"),
            TaskKind::JournalHash => "journal hash".to_string(),
            TaskKind::LspDiagnostics => "lsp diagnostics".to_string(),
            TaskKind::LspCompletion => "lsp completion".to_string(),
        }
    }
}

/// One task in flight.
#[derive(Clone, Debug)]
pub(crate) struct TaskRecord {
    pub(crate) id: TaskId,
    pub(crate) kind: TaskKind,
    /// The document the result is for.
    pub(crate) doc: DocumentId,
    /// That document's revision the result is computed against. Read by the tests now; slice 4 cancels
    /// a request whose document moved past it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) base: Revision,
    cancel: CancelToken,
}

impl TaskRecord {
    /// The task's cancel token (tripped with the `$/cancelRequest` of slice 4).
    #[cfg(test)]
    pub(crate) fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }
}

/// The tasks in flight, by id (so in the order they were opened), and how many ended each way.
#[derive(Default)]
pub(crate) struct Tasks {
    next: u64,
    live: BTreeMap<TaskId, TaskRecord>,
    finished: u64,
    cancelled: u64,
}

impl Tasks {
    /// Record a task of `kind` for `doc` at `base`; its id.
    pub(crate) fn open(&mut self, kind: TaskKind, doc: DocumentId, base: Revision) -> TaskId {
        self.next += 1;
        let id = TaskId(self.next);
        let record = TaskRecord {
            id,
            kind,
            doc,
            base,
            cancel: CancelToken::default(),
        };
        self.live.insert(id, record);
        id
    }

    /// Task `id`'s cancel token, while it is in flight (a pool job checks it before it starts).
    pub(crate) fn token(&self, id: TaskId) -> Option<CancelToken> {
        self.live.get(&id).map(|r| r.cancel.clone())
    }

    /// The task ended with a result (or an error): it leaves the inventory.
    pub(crate) fn finish(&mut self, id: TaskId) -> Option<TaskRecord> {
        let record = self.live.remove(&id)?;
        self.finished += 1;
        Some(record)
    }

    /// The task for language server `server`'s request `request`, if it is in flight.
    pub(crate) fn lsp_request(&self, server: &str, request: i64) -> Option<TaskId> {
        self.live.values().find_map(|r| match &r.kind {
            TaskKind::LspRequest {
                server: s,
                request: q,
                ..
            } if s == server && *q == request => Some(r.id),
            TaskKind::LspRequest { .. }
            | TaskKind::JournalHash
            | TaskKind::LspDiagnostics
            | TaskKind::LspCompletion => None,
        })
    }

    /// Document `doc` was wiped: trip the token of every task for it and end them (logged as
    /// `sched.task.cancelled`, reason `owner_gone`). How many went.
    pub(crate) fn cancel_doc(&mut self, doc: DocumentId) -> usize {
        self.cancel_where(|r| r.doc == doc, "owner_gone")
    }

    /// [`Tasks::cancel_doc`], keeping the LSP requests `keep` selects by server and request id (a
    /// `workspace/executeCommand`, which acts on the workspace, outlives the buffer it was run from,
    /// #1021). How many went.
    pub(crate) fn cancel_doc_but(
        &mut self,
        doc: DocumentId,
        keep: impl Fn(&str, i64) -> bool,
    ) -> usize {
        let to = |r: &TaskRecord| {
            r.doc == doc
                && !matches!(&r.kind, TaskKind::LspRequest { server, request, .. } if keep(server, *request))
        };
        self.cancel_where(to, "owner_gone")
    }

    /// Language server `server` can no longer answer (#2213, #2248: it ended, or its client degraded):
    /// trip the token of every request task to it and end them (logged as `sched.task.cancelled`, reason
    /// `server_gone`). How many went.
    pub(crate) fn cancel_server(&mut self, server: &str) -> usize {
        let to = |r: &TaskRecord| matches!(&r.kind, TaskKind::LspRequest { server: s, .. } if s == server);
        self.cancel_where(to, "server_gone")
    }

    /// Language server `server`'s request `request` is cancelled for `reason` (RFC-0038 slice 4, #1021):
    /// `deadline` (it passed its deadline unanswered, #2010), `superseded` (a newer request of its kind
    /// replaced it), `dismissed` (the completion menu it was for closed) or `owner_gone` (its document
    /// was wiped). Trip its token and end it (logged as
    /// `sched.task.cancelled`). Whether it was in flight.
    pub(crate) fn cancel_request(&mut self, server: &str, request: i64, reason: &str) -> bool {
        let to = |r: &TaskRecord| matches!(&r.kind, TaskKind::LspRequest { server: s, request: q, .. } if s == server && *q == request);
        self.cancel_where(to, reason) > 0
    }

    /// Cancel every task `which` selects, for `reason`. How many went.
    fn cancel_where(&mut self, which: impl Fn(&TaskRecord) -> bool, reason: &str) -> usize {
        let gone: Vec<TaskId> = self
            .live
            .values()
            .filter(|r| which(r))
            .map(|r| r.id)
            .collect();
        for id in &gone {
            if let Some(r) = self.live.remove(id) {
                r.cancel.cancel();
                crate::observe::log::sched_task_cancelled(&r.kind.label(), reason);
            }
        }
        self.cancelled += gone.len() as u64;
        gone.len()
    }

    /// The tasks in flight, oldest first.
    pub(crate) fn running(&self) -> impl Iterator<Item = &TaskRecord> {
        self.live.values()
    }

    /// How many tasks ended with a result, and how many were cancelled, this session.
    pub(crate) fn ended(&self) -> (u64, u64) {
        (self.finished, self.cancelled)
    }
}
