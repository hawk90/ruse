//! The ingest's reply dispatch: take in what a poll of one server collected (its diagnostics, request
//! responses and error replies, server `workspace/applyEdit`s), dispatch each response by the pending
//! request it answers, and report failed requests (#773, RFC-0041 slice 2).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ruse_core::{Admitted, DocumentId, Stamped, Workspace};

use super::super::supervisor::Cause;
use super::super::{GotoJump, LspCoordinator, LspKind, Pending, ServerEdit};
use super::Drained;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp;
use crate::lsp::client::Polled;

/// The JSON-RPC error codes of a benign cancel or race, logged and never shown (#773): `RequestCancelled`
/// (-32800), `ContentModified` (-32801, which the LSP spec says not to show) and `ServerCancelled`
/// (-32802), as nvim hides them (`runtime/lua/vim/lsp/handlers.lua`, `rpc.lua`).
const BENIGN_RPC_CODES: [i64; 3] = [-32800, -32801, -32802];

/// Status shown when a references reply is dropped because its buffer changed since the request (D-080).
const STALE_REFERENCES: &str = "references discarded: the buffer changed since the request";

impl LspCoordinator {
    /// Fail every request pending on server `key` with `reason`, as an error reply with that message
    /// would ([`LspCoordinator::on_error`]), oldest first, and cancel their tasks.
    pub(in crate::app::lsp_coordinator) fn fail_requests(
        &mut self,
        key: &str,
        reason: &str,
        status: &mut Status,
    ) {
        if let Some(msg) = self.fail_requests_as(key, reason, true) {
            status.give_logged(msg);
        }
    }

    /// [`LspCoordinator::fail_requests`], with nothing shown unless `show` (a restart the user asked for,
    /// RFC-0046 R8: logged only). The message to show, for the caller to give alone or as a link of a
    /// report (the end that failed them, #2326).
    pub(in crate::app::lsp_coordinator) fn fail_requests_as(
        &mut self,
        key: &str,
        reason: &str,
        show: bool,
    ) -> Option<Msg> {
        // Nothing more comes from it: its commands' windows close (#2249), a replied one with no pending
        // request included.
        self.solicits.retain(|(k, _), _| k != key);
        self.hung.remove(key);
        if !self.pending.keys().any(|(k, _)| k == key) {
            return None;
        }
        let mut rids: Vec<i64> = self
            .pending
            .keys()
            .filter(|(k, _)| k == key)
            .map(|(_, rid)| *rid)
            .collect();
        rids.sort_unstable();
        // One message for the lot (#773): the newest request the user made says why; the others are
        // logged only.
        let shown = rids.iter().rev().copied().find(|rid| {
            self.pending
                .get(&(key.to_string(), *rid))
                .is_some_and(|p| p.kind.label().is_some())
        });
        let error = lsp::RpcError {
            code: None,
            message: reason.to_string(),
        };
        let mut msg = None;
        for rid in rids {
            msg = self
                .on_error(key, rid, &error, show && Some(rid) == shown)
                .or(msg);
        }
        self.tasks.cancel_server(key);
        msg
    }

    /// The drain-everything ingest: poll every client and, per client in this order, stash its diagnostics
    /// for the focused buffer, dispatch its responses by their pending `(serverKey, id)`, and stash its
    /// server `workspace/applyEdit`s. The client map is taken out for the loop and put back unchanged, so
    /// the handlers can take `&mut self`; none of them touches `self.lsp`.
    pub(super) fn poll_clients(
        &mut self,
        ws: &Workspace,
        focus: (DocumentId, Option<&Path>),
        now: Instant,
        status: &mut Status,
        drained: &mut Drained,
    ) {
        let mut clients = std::mem::take(&mut self.lsp);
        for (key, client) in clients.iter_mut() {
            let polled = client.poll(now);
            self.ingest(ws, key, polled, focus, status, drained);
        }
        self.lsp = clients;
    }

    /// Take in what one poll of server `key` collected, in this order: its diagnostics for the focused
    /// buffer (`focus` = its id and path), stashed for the worker pool (#2246: only the URI is read here,
    /// the params are converted or freed on the pool after the ingest, `end_pass`), its responses and error
    /// replies (dispatched by their pending `(serverKey, id)`), then its server `workspace/applyEdit`s,
    /// stashed to apply or decline after render.
    pub(in crate::app::lsp_coordinator) fn ingest(
        &mut self,
        ws: &Workspace,
        key: &str,
        polled: Polled,
        focus: (DocumentId, Option<&Path>),
        status: &mut Status,
        drained: &mut Drained,
    ) {
        let (focused, focused_path) = focus;
        // A server that refused `initialize` never becomes ready: a crash (RFC-0046 R2 case 2), which
        // `end_pass` settles and reports.
        if let Some(error) = polled.init_error {
            if !drained.ended.iter().any(|(k, _)| k == key) {
                let (rpc_code, message) = (error.code, error.message);
                drained
                    .ended
                    .push((key.to_string(), Cause::InitError { rpc_code, message }));
            }
        }
        // A publish is kept for every buffer open to a server whose file it names, focused or not (#778):
        // matched by DECODED path, as a server may re-encode the URI it was sent.
        for p in polled.diagnostics {
            let path = lsp::uri_to_path(&p.uri);
            if path.is_some() && path.as_deref() == focused_path {
                drained.publishes.push((key.to_string(), focused, p.params));
                continue;
            }
            let docs = &self.lsp_docs;
            let open = drained.open_paths.get_or_insert_with(|| {
                let mut m: HashMap<PathBuf, Vec<DocumentId>> = HashMap::new();
                for (id, d) in docs {
                    if let Some(p) = lsp::uri_to_path(&d.uri) {
                        m.entry(p).or_default().push(*id);
                    }
                }
                m
            });
            match path.as_ref().and_then(|p| open.get(p)) {
                Some(ids) => {
                    let (last, rest) = ids.split_last().expect("a path maps to a buffer");
                    for id in rest {
                        drained
                            .publishes
                            .push((key.to_string(), *id, p.params.clone()));
                    }
                    drained.publishes.push((key.to_string(), *last, p.params));
                }
                None => drained.discard.push(p.params),
            }
        }
        // A command's reply marks its window (#2249): the window outlives the reply, so an edit the server
        // sends right after its reply, in this poll or a later pass whose start finds it still queued
        // (`expire`), still answers the user's action (#1937).
        // A server that replies is no longer hung: its next timeout is shown again (#2362).
        if !polled.responses.is_empty() || !polled.errors.is_empty() {
            self.hung.remove(key);
        }
        for (rid, result) in polled.responses {
            self.end_task(key, rid);
            self.note_command_reply(key, rid, false);
            self.on_response(ws, key, rid, result, status, drained);
        }
        for (rid, error) in polled.errors {
            self.end_task(key, rid);
            self.note_command_reply(key, rid, true);
            if let Some(msg) = self.on_error(key, rid, &error, true) {
                status.give_logged(msg);
            }
        }
        // Server `workspace/applyEdit` requests: stash them to apply (or decline) + reply after render
        // (applying needs `&mut ws`, and one that creates, renames or deletes files is planned against the
        // open buffers, RFC-0048), with the versions the command they answer was sent against (#2256).
        // The commands written to the server so far: their windows count from their write (#2526).
        self.note_written(key, &polled.written);
        for (reply_id, params, arrival) in polled.apply_edits {
            let edit = lsp::protocol::parse_apply_edit(&params);
            let sent = self.solicit_edit(key, arrival);
            self.pending_server_edits.push(ServerEdit {
                key: key.to_string(),
                reply_id,
                edit,
                sent,
            });
        }
        // A window closes only after the poll that answered it: in one poll (the drain-all ingest) the
        // edit and an error reply come apart from their order on the wire.
        self.close_solicits(key);
    }

    /// Retire the request an error reply answers (or one its server can no longer answer, `fail_requests`)
    /// and report it ([`LspCoordinator::failure`]; `show: false` logs it only): the message to show. The
    /// latest completion request's failure is a reply not shown: it ends an incomplete context, as nvim's
    /// reply callback runs for an error too ([`LspCoordinator::reply_not_shown`], #2522).
    fn on_error(&mut self, key: &str, rid: i64, error: &lsp::RpcError, show: bool) -> Option<Msg> {
        let Pending { kind, .. } = self.pending.remove(&(key.to_string(), rid))?;
        if matches!(kind, LspKind::Completion) && Some(rid) == self.completion_req {
            self.reply_not_shown(None);
        }
        self.failure(key, kind, error.code, &error.message, show)
    }

    /// Report that a request of `kind` to server `key` failed with `message` (#773, RFC-0041 slice 2): a
    /// request the user made is shown as `{label} failed: {message}`, an error with code
    /// `lsp.request_failed`, and logged once as `lsp.request_failed` with its JSON-RPC `rpc_code` (`None`
    /// when the server can no longer answer). Not shown, only logged: a benign cancel or race
    /// ([`BENIGN_RPC_CODES`]: the LSP spec says not to show `ContentModified`, and nvim hides it), and a
    /// failure the caller does not `show` (all but one of a dead server's requests, `fail_requests`). One
    /// the user did not make by itself (completion, resolve) is not shown either, and its kind is logged
    /// the first time only, so a failing server cannot flood the message line or the log.
    pub(in crate::app::lsp_coordinator) fn report_failure(
        &mut self,
        key: &str,
        kind: LspKind,
        rpc_code: Option<i64>,
        message: &str,
        show: bool,
        status: &mut Status,
    ) {
        if let Some(msg) = self.failure(key, kind, rpc_code, message, show) {
            status.give_logged(msg);
        }
    }

    /// [`LspCoordinator::report_failure`]'s log, and the message it would give.
    fn failure(
        &mut self,
        key: &str,
        kind: LspKind,
        rpc_code: Option<i64>,
        message: &str,
        show: bool,
    ) -> Option<Msg> {
        let Some(label) = kind.label() else {
            if self.quiet_failures.insert(kind.consumer()) {
                crate::observe::log::lsp_request_failed(key, kind.consumer(), rpc_code, None);
            }
            return None;
        };
        if !show || rpc_code.is_some_and(|c| BENIGN_RPC_CODES.contains(&c)) {
            crate::observe::log::lsp_request_failed(key, kind.consumer(), rpc_code, None);
            return None;
        }
        let code = crate::ui::codes::LSP_REQUEST_FAILED;
        crate::observe::log::lsp_request_failed(key, kind.consumer(), rpc_code, Some(code));
        let text = match (message, rpc_code) {
            ("", Some(n)) => format!("{label} failed: error {n}"),
            ("", None) => format!("{label} failed"),
            (m, _) => format!("{label} failed: {m}"),
        };
        Some(Msg::coded(Kind::Error, text, code))
    }

    /// Dispatch one response by the pending request it answers (removing it), through the freshness rule
    /// (D-080, `admit`): hover (`Show`) and references (`Exact`) are judged here, a reply older than one
    /// its kind already took dropped with them. Results that open a buffer or edit are stashed for after render, stamped
    /// with the document state they were computed against, so `apply_pending` judges them when they apply
    /// (#1927); completion and resolve go to `drained` for `apply_drained`.
    fn on_response(
        &mut self,
        ws: &Workspace,
        key: &str,
        rid: i64,
        result: lsp::Opaque,
        status: &mut Status,
        drained: &mut Drained,
    ) {
        // A reply nothing takes is freed off the loop: a superseded completion's may hold thousands of
        // items (#2353).
        let Some(Pending {
            kind,
            doc,
            base,
            seq,
            ..
        }) = self.pending.remove(&(key.to_string(), rid))
        else {
            self.trash(result);
            return;
        };
        // executeCommand's result is ignored — the effect returns via `workspace/applyEdit`.
        if matches!(kind, LspKind::ExecuteCommand) {
            return;
        }
        // Each reply is stamped with the document state its request was computed against and the request's
        // place in the send order; its payload is reached only through the rule (`admit`,
        // INV-ASYNC-ORDER), here or, for a reply that opens a buffer or edits, after render.
        match kind {
            LspKind::Hover => match self.admit(kind, Stamped::new(doc, base, seq, result), ws) {
                Admitted::Apply(result) => self.hover_panel = lsp::protocol::parse_hover(&result),
                Admitted::Rebase(result) | Admitted::Drop(result, _) => self.trash(result),
            },
            // Defer the jump until AFTER render — it may open a buffer (mutating `highlighters`), which
            // the frame's live `spans` borrow forbids here. A newer goto cancelled this one's
            // predecessors (`supersedes`), so one is held at most.
            LspKind::Goto { view, cursor } => {
                self.goto_jump = lsp::protocol::parse_definition(&result).map(|target| GotoJump {
                    view,
                    cursor,
                    target: Stamped::new(doc, base, seq, target),
                });
            }
            // TextEdits (UTF-16 ranges), mapped to byte ranges against the buffer when applied after render;
            // `None` when one cannot be read (#2418). A reply with no edits changes nothing: judged (and
            // counted) now, silently, stale or not: there is nothing to discard (#2481; it used to warn
            // "formatting discarded" when stale). Rename's empty reply below is the same.
            LspKind::Format => match lsp::protocol::parse_text_edits(&result) {
                Some(edits) if edits.is_empty() => {
                    let _ = self.admit(kind, Stamped::new(doc, base, seq, ()), ws);
                }
                edits => self.hold(
                    kind,
                    |c| &mut c.pending_format,
                    Stamped::new(doc, base, seq, edits),
                    ws,
                ),
            },
            // A WorkspaceEdit spans files; keep the raw per-file UTF-16 edits and convert each against
            // its own bytes when applied after render (offsets are per-document). One that creates,
            // renames or deletes files is planned then, against the open buffers (RFC-0048).
            LspKind::Rename => {
                let edit: lsp::protocol::WorkspaceEdit =
                    lsp::protocol::parse_workspace_edit(&result).into();
                if edit.is_empty() {
                    let _ = self.admit(kind, Stamped::new(doc, base, seq, ()), ws);
                } else {
                    self.hold(
                        kind,
                        |c| &mut c.pending_rename,
                        Stamped::new(doc, base, seq, edit),
                        ws,
                    );
                }
            }
            // Completion: stash for after the drain (ingested against the post-drain cursor).
            LspKind::Completion => drained
                .completions
                .push((rid, Stamped::new(doc, base, seq, result))),
            // Resolve: stash for after the drain (merged after the live-filter re-request).
            LspKind::Resolve(idx) => {
                drained
                    .resolves
                    .push((rid, idx, Stamped::new(doc, base, seq, result)))
            }
            LspKind::ExecuteCommand => {}
            // References: locations into the text, so only while the buffer is unchanged; the loop opens
            // its picker after render.
            LspKind::References => {
                let result = match self.admit(kind, Stamped::new(doc, base, seq, result), ws) {
                    Admitted::Apply(result) => result,
                    Admitted::Rebase(result) | Admitted::Drop(result, _) => {
                        self.trash(result);
                        status.warn(STALE_REFERENCES);
                        return;
                    }
                };
                let locs = lsp::protocol::parse_locations(&result);
                if locs.is_empty() {
                    status.echo("no references");
                } else {
                    status.echo(format!("{} reference(s)", locs.len()));
                    self.pending_refs = Some(locs);
                }
            }
            // Code actions: stash the edit-bearing actions; the loop opens its picker after render. The
            // one picked is judged when it applies (`apply_code_action`), by the origin stamped here; a
            // list older than the one held is dropped.
            LspKind::CodeAction => {
                let origin = Stamped::new(doc, base, seq, ());
                if let Some(held) = &self.actions_origin {
                    if !origin.is_newer_than(held) {
                        self.drop_reply(kind, origin.freshness(ws), "superseded");
                        self.trash(result);
                        return;
                    }
                }
                let actions = lsp::protocol::parse_code_actions(&result);
                if actions.is_empty() {
                    status.echo("no code actions");
                } else {
                    status.echo(format!("{} code action(s)", actions.len()));
                    self.pending_actions = Some(actions);
                    self.actions_origin = Some(origin);
                }
            }
        }
    }
}
