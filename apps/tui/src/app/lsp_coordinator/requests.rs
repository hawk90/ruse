//! The requests the coordinator sends and the one freshness rule their replies meet (D-080, RFC-0039 R2):
//! what each request is for ([`LspKind`]: its lag, deadline, supersession, consumer name and failure label),
//! the pending table and its send order, cancellation (RFC-0038 slice 4, #1021), the per-kind freshness
//! counters, and the scheduler tasks that mirror the requests in flight (RFC-0038 slice 2).

use std::time::{Duration, Instant};

use ruse_core::{
    Admitted, BytePos, DocumentId, Freshness, FreshnessCounts, Lag, Latest, Revision, Stamped,
    Verdict, ViewId, Workspace,
};

use super::LspCoordinator;
use crate::lsp;

/// What a pending LSP request was for, so its response (correlated by id) is dispatched correctly.
#[derive(Clone, Copy, Debug)]
pub(super) enum LspKind {
    Hover,
    /// A goto-definition request from this View with its cursor at this byte: the jump applies only while
    /// that View is focused with its cursor there (D-080, #948).
    Goto {
        view: ViewId,
        cursor: BytePos,
    },
    Format,
    Rename,
    /// A completion request; a reply is applied only for the latest one, at its request revision (F-014
    /// live-filter).
    Completion,
    /// A references request; the response's locations are stashed for the loop to open its picker.
    References,
    /// A code-action request; the response's actions are stashed for the loop to open its picker.
    CodeAction,
    /// A `completionItem/resolve` for the pum item at this index (F-014).
    Resolve(usize),
    /// A `workspace/executeCommand` (a command-only code action) — its result is ignored; the effect
    /// returns as a server `workspace/applyEdit` (F-014), judged by this kind's freshness (#2256).
    ExecuteCommand,
}

impl LspKind {
    /// What a reply of this kind does once its document moved past the request (D-080, RFC-0039 R2),
    /// declared once here for every kind (no wildcard, so a new kind must declare one). Goto is `Exact`
    /// and also guarded by its View and cursor (`goto_still_wanted`). A command's reply is ignored; its
    /// lag judges the server edit it causes (RFC-0039's solicited `applyEdit` row, #2256).
    pub(super) fn lag(self) -> Lag {
        match self {
            LspKind::Hover => Lag::Show,
            LspKind::ExecuteCommand
            | LspKind::Goto { .. }
            | LspKind::Format
            | LspKind::Rename
            | LspKind::Completion
            | LspKind::References
            | LspKind::CodeAction
            | LspKind::Resolve(_) => Lag::Exact,
        }
    }

    /// How long a request of this kind may stay pending before it is retired, sent `$/cancelRequest` and
    /// reported (`lsp.request_timeout`, #2010, #2362), declared for every kind (no wildcard, so a new kind,
    /// such as `signatureHelp` or another goto, must declare one). The clock starts when the request is
    /// made, held before `initialize` or not, so a server that never becomes ready is reported too.
    ///
    /// - A command the user ran: 120 s ([`EXECUTE_COMMAND_DEADLINE`]): while its window is open a server
    ///   `workspace/applyEdit` is accepted (#1937, #2249), so a server that never replies must not keep it
    ///   open.
    /// - A question about the cursor or the document (hover, goto, code actions, formatting) and the
    ///   completion requests: [`QUERY_DEADLINE`].
    /// - A question about the whole workspace (references, rename): [`WORKSPACE_DEADLINE`].
    ///
    /// Completion and its resolves expire silently ([`LspKind::label`] is `None`): they are made as the
    /// user types, the next key supersedes them, and a message per hung re-request would flood the line.
    pub(super) fn deadline(self) -> Option<Duration> {
        match self {
            LspKind::ExecuteCommand => Some(EXECUTE_COMMAND_DEADLINE),
            LspKind::Hover
            | LspKind::Goto { .. }
            | LspKind::CodeAction
            | LspKind::Format
            | LspKind::Completion
            | LspKind::Resolve(_) => Some(QUERY_DEADLINE),
            LspKind::References | LspKind::Rename => Some(WORKSPACE_DEADLINE),
        }
    }

    /// Whether a newer request of this kind supersedes one still pending (RFC-0038 slice 4, #1021):
    /// the older is cancelled (`$/cancelRequest`) and its reply, if one still comes, is dropped unseen.
    /// Only the kinds whose reply one slot shows or applies: the completion menu (nvim cancels its
    /// pending completion before each new one, `lsp/completion.lua` `Context:cancel_pending`), the item
    /// resolve (nvim's `CompletionResolver:cancel_pending_requests`), the hover panel and the goto jump
    /// (nvim cancels neither; ruse's `LatestWins`, `scheduler.md` §4). A request the user made as an
    /// action of its own (format, rename, references, code actions, a command) is never superseded.
    /// "Of its kind" means the same consumer across every server and document: one request per kind is
    /// live. A future fan-out of one request to several servers must cancel per batch, not per request,
    /// or each server's request would cancel its siblings. Declared for every kind (no wildcard).
    pub(super) fn supersedes(self) -> bool {
        match self {
            LspKind::Hover | LspKind::Goto { .. } | LspKind::Completion | LspKind::Resolve(_) => {
                true
            }
            LspKind::Format
            | LspKind::Rename
            | LspKind::References
            | LspKind::CodeAction
            | LspKind::ExecuteCommand => false,
        }
    }

    /// The consumer's name in the counters and the log.
    pub(super) fn consumer(self) -> &'static str {
        match self {
            LspKind::Hover => "lsp.hover",
            LspKind::Goto { .. } => "lsp.definition",
            LspKind::Format => "lsp.formatting",
            LspKind::Rename => "lsp.rename",
            LspKind::Completion => "lsp.completion",
            LspKind::References => "lsp.references",
            LspKind::CodeAction => "lsp.code_action",
            LspKind::Resolve(_) => "lsp.resolve",
            LspKind::ExecuteCommand => "lsp.execute_command",
        }
    }

    /// What the user calls a request of this kind in a failure report (`formatting failed: …`, #773), or
    /// `None` for one the user did not ask for by itself (completion's re-requests and resolves): its
    /// failure is logged once per kind and not shown. Declared for every kind (no wildcard).
    pub(super) fn label(self) -> Option<&'static str> {
        match self {
            LspKind::Hover => Some("hover"),
            LspKind::Goto { .. } => Some("definition"),
            LspKind::Format => Some("formatting"),
            LspKind::Rename => Some("rename"),
            LspKind::References => Some("references"),
            LspKind::CodeAction => Some("code actions"),
            LspKind::ExecuteCommand => Some("command"),
            LspKind::Completion | LspKind::Resolve(_) => None,
        }
    }
}

/// How long a `workspace/executeCommand` the user ran waits for its reply (#2010). Unmeasured: nvim and
/// VS Code have neither the edit gate (#1937) nor a timeout, and a slow `go mod`, a cold tsserver or a
/// jdtls import can take tens of seconds; any finite bound ends the window that never closed. Revisit on
/// the first report (RFC-0038's budget table).
const EXECUTE_COMMAND_DEADLINE: Duration = Duration::from_secs(120);

/// How long a hover, goto, code-action, formatting, completion or resolve request waits for its reply
/// (#2362). rust-analyzer answers each of them on this repository within 1.0 s, loading or warm
/// (RFC-0038's budget table), so a reply this late is a hung server, not a slow one. Neither reference
/// reports one: nvim has no timeout for an async request, and Eglot (Emacs 31.1) times out only its async
/// ones (hover, signatureHelp, documentHighlight, code-action hints) at jsonrpc's 10 s, logged and not
/// shown; its definition, references, formatting, rename and code actions wait synchronously with no
/// timeout, so a hang blocks Emacs until `C-g`. ruse blocks nothing, so without a deadline a hang would
/// go unseen; the value is jsonrpc's (a recorded deviation, `docs/parity/neovim.md`).
pub(super) const QUERY_DEADLINE: Duration = Duration::from_secs(10);

/// How long a references or rename request waits for its reply (#2362): it searches the whole workspace,
/// so it is given three times [`QUERY_DEADLINE`]: rust-analyzer's slowest on this repository took 2.5 s
/// (RFC-0038's budget table).
pub(super) const WORKSPACE_DEADLINE: Duration = Duration::from_secs(30);

/// A sent request awaiting its response: what it was for, the document state it was computed against (the
/// buffer and its revision), its place in the order requests were sent, and when it is retired unanswered
/// ([`LspKind::deadline`]).
#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub(super) kind: LspKind,
    pub(super) doc: DocumentId,
    pub(super) base: Revision,
    pub(super) seq: u64,
    pub(super) deadline: Option<Instant>,
}

/// One kind of reply as a consumer of the freshness rule: the newest reply it took, and its counts.
#[derive(Default)]
pub(super) struct Consumer {
    pub(super) latest: Latest,
    pub(super) counts: FreshnessCounts,
}

impl LspCoordinator {
    /// Send a request about buffer `doc` to `key`'s client and record its pending kind with the revision of
    /// `doc` the server last saw (the state the reply is computed against); returns the request id (or
    /// `None` if the client is gone or did not send it).
    pub(super) fn send(
        &mut self,
        key: &str,
        method: &str,
        params: lsp::Opaque,
        kind: LspKind,
        doc: DocumentId,
    ) -> Option<i64> {
        let base = self.lsp_docs.get(&doc).map_or(Revision::ZERO, |d| d.rev);
        self.send_at(key, method, params, kind, doc, base)
    }

    /// [`LspCoordinator::send`] with the reply's base revision given: completion and resolve are stamped
    /// with the revision the request read its position from (F-014 live-filter).
    pub(super) fn send_at(
        &mut self,
        key: &str,
        method: &str,
        params: lsp::Opaque,
        kind: LspKind,
        doc: DocumentId,
        base: Revision,
    ) -> Option<i64> {
        // R7: past 500 ranged changes, the server's copy is healed before a request about the document.
        self.heal_before_request(key, doc);
        if kind.supersedes() {
            self.cancel_kind(kind, "superseded");
        }
        let client = self.lsp.get_mut(key)?;
        // A request the client did not send gets no reply: it is neither pending nor a task (#2248). A
        // command's write is stamped: what can answer it counts from when it is written (#2432, #2526).
        let command = matches!(kind, LspKind::ExecuteCommand);
        let rid = if command {
            client.request_stamped(method, params)?
        } else {
            client.request(method, params)?
        };
        self.seq += 1;
        let seq = self.seq;
        let deadline = kind.deadline().map(|d| Instant::now() + d);
        self.pending.insert(
            (key.to_string(), rid),
            Pending {
                kind,
                doc,
                base,
                seq,
                deadline,
            },
        );
        if command {
            self.open_solicit(key, rid, seq, deadline, None);
        }
        self.open_task(key, rid, method, doc, base);
        Some(rid)
    }

    /// Cancel request `rid` to server `key` for `reason` (RFC-0038 slice 4, #1021): its pending entry goes,
    /// its task is cancelled, and the server is sent `$/cancelRequest` while it can still take it. A reply
    /// that still comes (a result, or a `RequestCancelled` error) finds nothing pending and is dropped
    /// unseen. nvim differs: its RPC layer drops only the `RequestCancelled` acknowledgement
    /// (`lsp/rpc.lua`), and `Client:cancel_request` keeps the callback, so a result to a cancelled request
    /// still reaches its handler, whose own context check ignores it. The window of a cancelled
    /// `workspace/executeCommand` is left to its own rules (#2249). The `$/cancelRequest` can be the send
    /// that fills the client's write queue (32 MiB): the client then degrades as for any other send
    /// (#1930), and its requests are retired in the next pass. What was pending.
    pub(super) fn cancel(&mut self, key: &str, rid: i64, reason: &str) -> Option<Pending> {
        let pending = self.pending.remove(&(key.to_string(), rid))?;
        self.tasks.cancel_request(key, rid, reason);
        if let Some(client) = self.lsp.get_mut(key) {
            client.cancel_request(rid);
        }
        Some(pending)
    }

    /// Cancel every pending request of `kind`'s consumer ([`LspKind::consumer`]) for `reason`, oldest first
    /// ([`LspCoordinator::cancel`]), whatever its server or document ([`LspKind::supersedes`]).
    pub(super) fn cancel_kind(&mut self, kind: LspKind, reason: &str) {
        let consumer = kind.consumer();
        self.cancel_where(|p| p.kind.consumer() == consumer, reason);
    }

    /// Cancel every pending request `which` selects for `reason`, oldest first.
    pub(super) fn cancel_where(&mut self, which: impl Fn(&Pending) -> bool, reason: &str) {
        let mut gone: Vec<(u64, String, i64)> = self
            .pending
            .iter()
            .filter(|(_, p)| which(p))
            .map(|((k, rid), p)| (p.seq, k.clone(), *rid))
            .collect();
        gone.sort_unstable_by_key(|(seq, ..)| *seq);
        for (_, key, rid) in gone {
            self.cancel(&key, rid, reason);
        }
    }

    /// The one freshness rule (D-080, INV-ASYNC-ORDER) for a reply of `kind`: [`Stamped::admit`] with the
    /// kind's [`Lag`] and its consumer's [`Latest`] and counts, the only way to a reply's payload. A drop
    /// is logged with its reason. No LSP kind declares `Rebase`.
    pub(super) fn admit<T>(
        &mut self,
        kind: LspKind,
        reply: Stamped<T>,
        ws: &Workspace,
    ) -> Admitted<T> {
        let consumer = self.consumers.entry(kind.consumer()).or_default();
        let admitted = reply.admit(ws, kind.lag(), &mut consumer.latest, &mut consumer.counts);
        if let Admitted::Drop(_, why) = &admitted {
            crate::observe::log::query_stale_dropped(kind.consumer(), why.reason());
        }
        admitted
    }

    /// Count a judgement of `kind` at `freshness` that is not a stamped reply: a solicited server
    /// `workspace/applyEdit`, judged per entry by the document version the command was sent at (#2256,
    /// D-093), not by a [`Stamped`] (INV-ASYNC-ORDER's one exemption). Whether its lag takes it.
    pub(super) fn count_unstamped(&mut self, kind: LspKind, freshness: Freshness) -> bool {
        let verdict = kind.lag().verdict(freshness);
        self.consumers
            .entry(kind.consumer())
            .or_default()
            .counts
            .record(freshness, verdict);
        if verdict == Verdict::Drop {
            crate::observe::log::query_stale_dropped(kind.consumer(), "behind");
        }
        verdict == Verdict::Apply
    }

    /// Drop a reply of `kind` for a reason outside its freshness (`reason`: `superseded` by a newer
    /// request, or `moved`: goto's View or cursor), counted and logged as the rule's drops are.
    pub(super) fn drop_reply(&mut self, kind: LspKind, freshness: Freshness, reason: &'static str) {
        self.consumers
            .entry(kind.consumer())
            .or_default()
            .counts
            .record(freshness, Verdict::Drop);
        crate::observe::log::query_stale_dropped(kind.consumer(), reason);
    }

    /// Hold `reply` of `kind` in its `slot` for the apply after render, keeping the newer of it and one
    /// already held (step 3: the higher base, then the later request); the other is dropped as superseded.
    /// Two replies of a kind that does not supersede (format, rename, code actions) can arrive in one pass.
    pub(super) fn hold<T>(
        &mut self,
        kind: LspKind,
        slot: fn(&mut Self) -> &mut Option<Stamped<T>>,
        reply: Stamped<T>,
        ws: &Workspace,
    ) {
        let held = slot(self);
        let older = match held.take() {
            Some(old) if !reply.is_newer_than(&old) => {
                *held = Some(old);
                reply
            }
            old => {
                *held = Some(reply);
                let Some(old) = old else { return };
                old
            }
        };
        self.drop_reply(kind, older.freshness(ws), "superseded");
    }

    /// The freshness counts of reply kind `consumer` (a test reads them).
    #[cfg(test)]
    pub(super) fn counts(&self, consumer: &str) -> FreshnessCounts {
        self.consumers
            .get(consumer)
            .map_or_else(FreshnessCounts::default, |c| c.counts)
    }

    /// Record request `rid` to server `key` as a scheduler task (RFC-0038 slice 2): its method, the
    /// document and the revision the reply is computed against, and a cancel token.
    pub(super) fn open_task(
        &mut self,
        key: &str,
        rid: i64,
        method: &str,
        doc: DocumentId,
        base: Revision,
    ) {
        let kind = crate::sched::TaskKind::LspRequest {
            server: key.to_string(),
            request: rid,
            method: method.to_string(),
        };
        self.tasks.open(kind, doc, base);
    }

    /// Request `rid` to server `key` was answered (a result or an error): its task ends.
    pub(super) fn end_task(&mut self, key: &str, rid: i64) {
        if let Some(id) = self.tasks.lsp_request(key, rid) {
            self.tasks.finish(id);
        }
    }

    /// The LSP requests in flight, as scheduler tasks (`:checkhealth`).
    pub(crate) fn tasks(&self) -> &crate::sched::Tasks {
        &self.tasks
    }

    /// How each reply kind's results came out under the freshness rule (D-080), by its fixed consumer
    /// name, for `:checkhealth`: the kinds that had a reply, in name order.
    pub(crate) fn freshness_report(&self) -> Vec<(&'static str, FreshnessCounts)> {
        let mut rows: Vec<_> = self.consumers.iter().map(|(k, c)| (*k, c.counts)).collect();
        rows.sort_by_key(|(k, _)| *k);
        rows
    }
}
