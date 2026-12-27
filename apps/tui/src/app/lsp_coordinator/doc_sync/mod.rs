//! The text sync of each open document to its server (RFC-0044, D-085): the last-sent text per (document,
//! client), the choice between a ranged change and full text, the in-session heal, and its counters.
//!
//! A document's entry records the text its server holds (`sent`) and for which client instance. On a change
//! of `(revision, 'endofline')` the views are diffed into one ranged change, or the text goes whole (built by
//! the writer thread, never here) when the server did not announce incremental sync, the kill-switch
//! `RUSE_LSP_SYNC=full` is set, there is no last-sent text, the text may hold a lone `\r`, the heal is due, or
//! the change inserts at least half the text.

use ruse_core::{BufferKind, DocumentId, DocumentSnapshot, Revision, Workspace};

use super::LspCoordinator;
use crate::app::dispatch::Files;
use crate::lsp;
use crate::lsp::sync::{self, Change, CrFlag, Offer, Reason, SyncKind, HEAL_EVERY};

/// The text a server holds for a document: the snapshot it was sent from and its `'endofline'`, whether it
/// holds a lone `\r` (shared with a deferred item still queued), and the ranged changes since the last full
/// text (R1).
pub(super) struct SentText {
    pub(super) snap: DocumentSnapshot,
    pub(super) eol: bool,
    pub(super) lone_cr: CrFlag,
    pub(super) ranged_since_full: u32,
    /// The text went as a `didOpen`, which is never replaced in the queue: while its flag is unknown, the
    /// loop scans it once rather than send full text behind it.
    pub(super) opened: bool,
}

/// One document opened to a server.
pub(super) struct LspDoc {
    pub(super) uri: String,
    /// The buffer's path the URI was made from: a sync whose path differs makes the URI again, and a
    /// changed URI or server reopens the document (RFC-0045 R1).
    pub(super) path: std::path::PathBuf,
    /// The version last sent.
    pub(super) version: i64,
    /// The first version at which the server's copy held the text it holds now: a heal sends the same text
    /// at a new version, so a server edit computed at any version from this one on is still fresh
    /// (`version_matches`, #2318).
    pub(super) text_since: i64,
    /// The revision last synced: a request's reply is stamped with it (D-080).
    pub(super) rev: Revision,
    /// `'endofline'` as last synced.
    pub(super) eol: bool,
    /// The server key and the client instance the document was opened to (5b).
    pub(super) server: &'static str,
    pub(super) client_gen: u64,
    /// The document's save count as last seen; a change sets `heal_due` (R7).
    pub(super) saves: u64,
    pub(super) heal_due: bool,
    pub(super) sent: Option<SentText>,
    /// Another buffer holds the same URI open to the same client instance (#2323): the server keeps one
    /// copy of the file, which follows the buffer that synced it last, and the URI's versions are shared.
    pub(super) shared: bool,
    /// Another buffer on the shared URI synced it since this one did: the server no longer holds this
    /// buffer's text, so its next sync (when it is focused, or before a request) sends its whole text.
    pub(super) displaced: bool,
    /// The reasons already logged as `lsp.sync_full` for this document.
    logged: u16,
}

impl LspDoc {
    pub(super) fn new(
        uri: String,
        rev: Revision,
        eol: bool,
        server: &'static str,
        client_gen: u64,
        saves: u64,
        sent: Option<SentText>,
    ) -> LspDoc {
        LspDoc {
            uri,
            path: std::path::PathBuf::new(),
            version: 1,
            text_since: 1,
            rev,
            eol,
            server,
            client_gen,
            saves,
            heal_due: false,
            sent,
            shared: false,
            displaced: false,
            logged: 0,
        }
    }

    /// Whether `other` is open on the same URI to the same client instance.
    fn same_copy(&self, other: &LspDoc) -> bool {
        self.server == other.server && self.client_gen == other.client_gen && self.uri == other.uri
    }
}

impl LspDoc {
    /// An entry for a test that stands a document up as opened (no client instance, no last-sent text).
    #[cfg(test)]
    pub(super) fn opened(uri: &str, version: i64, rev: Revision) -> LspDoc {
        let mut d = LspDoc::new(uri.to_string(), rev, true, "rust-analyzer", 0, 0, None);
        d.version = version;
        d.text_since = version;
        d
    }
}

/// What a sync sends.
enum Plan {
    /// Nothing: the views are equal.
    Same,
    Full(Reason),
    Range(Change),
}

/// The ranged bytes one [`LspCoordinator::sync_moved`] call may build (#783): the writer's per-document
/// cap on queued ranged frames (`RANGED_CAP`, 1 MiB), for the whole call.
pub(super) const MOVED_RANGED_BUDGET: u64 = crate::lsp::writer::RANGED_CAP as u64;

/// Whether `RUSE_LSP_SYNC=full` is set (read once, at startup).
pub(super) fn kill_switch_from_env() -> bool {
    std::env::var_os("RUSE_LSP_SYNC").is_some_and(|v| v == "full")
}

impl LspCoordinator {
    /// The per-pass bookkeeping after [`LspCoordinator::sync_moved`] (R5, R7): a document saved since the
    /// last pass is due a heal, and a document other than the focused one whose text still moved since it
    /// was last sent (its sync could not go: the client is not ready or cannot answer) drops that text (its
    /// next sync sends full text), so an unfocused edit pins nothing.
    pub(super) fn note_documents(&mut self, ws: &Workspace, focused: DocumentId) {
        for (id, d) in &mut self.lsp_docs {
            let Some(doc) = ws.document(*id) else {
                continue;
            };
            if doc.saves() != d.saves {
                d.saves = doc.saves();
                d.heal_due = true;
            }
            if *id != focused
                && d.sent
                    .as_ref()
                    .is_some_and(|s| s.snap.revision() != doc.revision())
            {
                d.sent = None;
            }
        }
    }

    /// Sync every document open to a server whose `(revision, 'endofline')` moved since it was last synced,
    /// `skip` aside (#783): the focused buffer at a pass start, which `sync_focused` syncs with the frame's
    /// snapshot; `None` after a multi-file edit, so the server holds the whole edit before anything else
    /// goes. A buffer a workspace edit (rename, code action, server `applyEdit`) or `:bufdo` changed so
    /// reaches the server at once.
    ///
    /// The bounds (D-085 as amended by #783):
    /// - A document whose text did not move costs one revision compare; one whose client cannot take a
    ///   change now (not ready, cannot answer, another instance) costs one lookup more and is left to
    ///   [`LspCoordinator::note_documents`]'s drop.
    /// - One call builds at most [`MOVED_RANGED_BUDGET`] bytes of ranged frames (`moved_budget`), and none
    ///   once the client's write queue is half full: past that, the remaining documents go as deferred full
    ///   text (`burst`), which is built off the loop and counts nothing against the lane while it backs the
    ///   last-sent text. A `:bufdo` over a thousand buffers so neither stalls the loop on spans nor fills
    ///   the 32 MiB lane.
    /// - Only a document still `Normal`, still mapped by its extension to the server it was opened to, and
    ///   still in a trusted root is synced.
    /// - A save alone does not heal here: that waits for the next sync of the document, so no full text
    ///   is queued without a revision change behind requests already queued (#2318).
    pub(super) fn sync_moved(&mut self, ws: &Workspace, files: &Files, skip: Option<DocumentId>) {
        if self.trusted.is_none() {
            return;
        }
        let clients = &self.lsp;
        let moved: Vec<DocumentId> = self
            .lsp_docs
            .iter()
            .filter(|(id, d)| {
                Some(**id) != skip
                    && ws.document(**id).is_some_and(|doc| {
                        let eol = files.get(id).map_or(d.eol, |bf| bf.fmt.final_newline);
                        (doc.revision(), eol) != (d.rev, d.eol)
                    })
                    && clients
                        .get(d.server)
                        .is_some_and(|c| c.answers() && c.ready() && c.generation() == d.client_gen)
            })
            .map(|(id, _)| *id)
            .collect();
        let mut spent: u64 = 0;
        for id in moved {
            let (Some(doc), Some(bf)) = (ws.document(id), files.get(&id)) else {
                continue;
            };
            let Some(server) = self.lsp_docs.get(&id).map(|d| d.server) else {
                continue;
            };
            let key = bf
                .path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(lsp::server_for_ext)
                .map(|(k, _, _)| k);
            if doc.kind() != BufferKind::Normal
                || key != Some(server)
                || !self.file_trusted(id, &bf.path)
            {
                continue;
            }
            let Some(client) = self.lsp.get(server) else {
                continue;
            };
            let before = client.stats.ranged_bytes;
            let force = (spent >= self.moved_budget
                || client.queued().1 >= crate::lsp::writer::WRITE_QUEUE_BYTES / 2)
                .then_some(Reason::Burst);
            self.sync_doc_as(id, &doc.snapshot(), bf.fmt.final_newline, force);
            let after = self
                .lsp
                .get(server)
                .map_or(before, |c| c.stats.ranged_bytes);
            spent += after.saturating_sub(before);
        }
    }

    /// Sync document `id`, already open to its server, to `snap` with `'endofline'` `eol` (R1). Nothing is
    /// built while the client cannot answer or is another instance than the one the document was opened
    /// to; nothing is sent before `initialize` is answered (2b-ii: `rev` stays, so the change goes once it
    /// is); otherwise a change of `(revision, eol)`, or a due heal, is sent.
    pub(super) fn sync_doc(&mut self, id: DocumentId, snap: &DocumentSnapshot, eol: bool) {
        self.sync_doc_as(id, snap, eol, None);
    }

    /// [`LspCoordinator::sync_doc`], sending full text for `force` when the change would otherwise go
    /// ranged (decided before any span is computed). On a shared URI (#2323) the change takes the URI's
    /// next version, and the other buffers holding it are displaced once it went.
    fn sync_doc_as(
        &mut self,
        id: DocumentId,
        snap: &DocumentSnapshot,
        eol: bool,
        force: Option<Reason>,
    ) {
        let next = self.next_version(id);
        if self.sync_doc_at(id, snap, eol, force, next) {
            self.displace_others(id);
        }
    }

    /// The version the next change of document `id` goes at: one past the last sent for its URI, over every
    /// buffer sharing it (#2323), so the server sees the URI's versions rise.
    pub(super) fn next_version(&self, id: DocumentId) -> i64 {
        let Some(d) = self.lsp_docs.get(&id) else {
            return 1;
        };
        let last = if d.shared {
            self.lsp_docs
                .values()
                .filter(|o| o.same_copy(d))
                .map(|o| o.version)
                .max()
                .unwrap_or(d.version)
        } else {
            d.version
        };
        last + 1
    }

    /// Document `id` just sent its text: the other buffers sharing its URI no longer hold the server's copy
    /// (#2323). Each sends its whole text at its next sync.
    pub(super) fn displace_others(&mut self, id: DocumentId) {
        let Some(d) = self.lsp_docs.get_mut(&id) else {
            return;
        };
        d.displaced = false;
        if !d.shared {
            return;
        }
        let (uri, server, gen) = (d.uri.clone(), d.server, d.client_gen);
        for (other, o) in &mut self.lsp_docs {
            if *other != id && o.server == server && o.client_gen == gen && o.uri == uri {
                o.displaced = true;
                o.sent = None;
            }
        }
    }

    /// [`LspCoordinator::sync_doc_as`] at version `next`. Whether a change went.
    fn sync_doc_at(
        &mut self,
        id: DocumentId,
        snap: &DocumentSnapshot,
        eol: bool,
        force: Option<Reason>,
        next: i64,
    ) -> bool {
        let kill_switch = self.sync_full;
        let Some(d) = self.lsp_docs.get_mut(&id) else {
            return false;
        };
        let Some(client) = self.lsp.get_mut(d.server) else {
            return false;
        };
        if !client.answers() || client.generation() != d.client_gen || !client.ready() {
            return false;
        }
        let moved = d.displaced || (d.rev, d.eol) != (snap.revision(), eol);
        // A `didOpen` still queued (not yet scanned by the writer) is never replaced, so a full text would
        // only queue behind it: scan its text here, once, so the change can go ranged (a refinement of
        // RFC-0044 § 2c; one byte pass). A forced full text (a burst) needs no scan.
        if moved && force.is_none() {
            if let Some(sent) = d
                .sent
                .as_ref()
                .filter(|s| s.opened && s.lone_cr.lone().is_none())
            {
                sent.lone_cr
                    .publish(sync::has_lone_cr(sync::view(sent.snap.bytes(), sent.eol)));
            }
        }
        let ranged = d.sent.as_ref().map_or(0, |s| s.ranged_since_full);
        let heal = (d.heal_due && ranged > 0) || (moved && ranged >= HEAL_EVERY);
        d.heal_due = false;
        if !moved && !heal {
            return false;
        }
        let full = if client.sync_kind() != SyncKind::Incremental {
            Some(Reason::Kind)
        } else if kill_switch {
            Some(Reason::KillSwitch)
        } else if d.sent.is_none() {
            Some(Reason::NoSent)
        } else if let Some(lone) = d
            .sent
            .as_ref()
            .map(|s| s.lone_cr.lone())
            .filter(|l| *l != Some(false))
        {
            // Unknown: the full text last sent is still queued (the writer scans it at pop), and this
            // one only replaces it.
            Some(if lone.is_some() {
                Reason::LoneCr
            } else {
                Reason::PendingScan
            })
        } else if heal {
            Some(Reason::Heal)
        } else {
            force
        };
        let plan = match (full, &d.sent) {
            (None, Some(sent)) => {
                let old = sync::view(sent.snap.bytes(), sent.eol);
                let new = sync::view(snap.bytes(), eol);
                match sync::span(old, new) {
                    // The same text under a new revision (an undo back to the text sent): nothing to send.
                    None => Plan::Same,
                    Some(s) if s.inserted() > 0 && 2 * s.inserted() >= new.len() => {
                        Plan::Full(Reason::WideSpan)
                    }
                    Some(s) if sync::span_lone_cr(old, new, s) => Plan::Full(Reason::LoneCr),
                    Some(s) => {
                        let start = sync::lsp_pos(&sent.snap, s.a);
                        let end = sync::lsp_pos(&sent.snap, s.old_end);
                        let text = String::from_utf8_lossy(&new[s.a..s.new_end]).into_owned();
                        #[cfg(debug_assertions)]
                        if !sync::self_check(old, new, start, end, &text) {
                            crate::observe::log::lsp_sync_mismatch(d.server);
                            #[cfg(test)]
                            panic!("lsp.sync_mismatch: {start:?}..{end:?} {text:?}");
                        }
                        Plan::Range(Change::Range {
                            start,
                            end,
                            text,
                            snap: snap.clone(),
                            eol,
                        })
                    }
                }
            }
            (reason, _) => Plan::Full(reason.unwrap_or(Reason::NoSent)),
        };
        let (change, reason) = match plan {
            Plan::Same => {
                d.rev = snap.revision();
                d.eol = eol;
                if let Some(sent) = d.sent.as_mut() {
                    sent.snap = snap.clone();
                    sent.eol = eol;
                }
                return false;
            }
            Plan::Range(range) => (range, None),
            Plan::Full(reason) => (
                Change::Full {
                    snap: snap.clone(),
                    eol,
                },
                Some(reason),
            ),
        };
        #[cfg(test)]
        {
            self.text_builds += 1;
        }
        let offer = client.did_change(&d.uri, next, change);
        // A refusal leaves the entry as it was: nothing was sent (5b).
        let went = !matches!(offer, Offer::Refused);
        if went {
            d.version = next;
            // A heal alone (the text unmoved) sends the same text: what was fresh stays fresh.
            if moved {
                d.text_since = next;
            }
            d.rev = snap.revision();
            d.eol = eol;
        }
        let stats = &mut client.stats;
        match offer {
            Offer::Refused => {}
            Offer::Ranged => {
                let since = d.sent.as_ref().map_or(0, |s| s.ranged_since_full);
                d.sent = Some(SentText {
                    snap: snap.clone(),
                    eol,
                    lone_cr: CrFlag::known(false),
                    ranged_since_full: since + 1,
                    opened: false,
                });
            }
            Offer::Full { cr, collapsed } => {
                let reason = if collapsed {
                    Reason::QueuedCap
                } else {
                    reason.unwrap_or(Reason::NoSent)
                };
                stats.full[reason.index()] += 1;
                let bit = 1u16 << reason.index();
                if d.logged & bit == 0 {
                    d.logged |= bit;
                    crate::observe::log::lsp_sync_full(d.server, reason.name());
                }
                d.sent = Some(SentText {
                    snap: snap.clone(),
                    eol,
                    lone_cr: cr,
                    ranged_since_full: 0,
                    opened: false,
                });
            }
        }
        went
    }

    /// #2366: before the server answered `initialize`, a request about document `id` is held by its client
    /// until it does. The document's edits since its `didOpen` (or the text last held) are held ahead of it,
    /// as one full text of `snap` with `'endofline'` `eol`, so the request is stamped with the revision the
    /// server holds when it answers. Otherwise a client that is not ready is synced by nothing (2b-ii:
    /// `end_pass` sends the edits once it is ready).
    pub(super) fn hold_before_request(
        &mut self,
        id: DocumentId,
        snap: &DocumentSnapshot,
        eol: bool,
    ) {
        let next = self.next_version(id);
        let Some(d) = self.lsp_docs.get_mut(&id) else {
            return;
        };
        let Some(client) = self.lsp.get_mut(d.server) else {
            return;
        };
        if client.ready()
            || !client.answers()
            || client.generation() != d.client_gen
            || (!d.displaced && (d.rev, d.eol) == (snap.revision(), eol))
        {
            return;
        }
        let change = Change::Full {
            snap: snap.clone(),
            eol,
        };
        if let Offer::Full { cr, .. } = client.did_change(&d.uri, next, change) {
            d.version = next;
            d.text_since = next;
            d.rev = snap.revision();
            d.eol = eol;
            d.sent = Some(SentText {
                snap: snap.clone(),
                eol,
                lone_cr: cr,
                ranged_since_full: 0,
                opened: false,
            });
            self.displace_others(id);
        }
    }

    /// The count heal before a request (R7): once 500 ranged changes went since the last full text, the
    /// text the server should already hold (`sent`) is sent whole at the next version before a request
    /// about document `id` goes to `key`, so the request's positions are computed on healed text. The
    /// revision the request is stamped with does not move. Nothing is sent while the client is not ready or
    /// cannot answer.
    pub(super) fn heal_before_request(&mut self, key: &str, id: DocumentId) {
        let next = self.next_version(id);
        let Some(d) = self.lsp_docs.get_mut(&id).filter(|d| d.server == key) else {
            return;
        };
        let Some(sent) = d
            .sent
            .as_mut()
            .filter(|s| s.ranged_since_full >= HEAL_EVERY)
        else {
            return;
        };
        let Some(client) = self.lsp.get_mut(key) else {
            return;
        };
        if !client.answers() || !client.ready() || client.generation() != d.client_gen {
            return;
        }
        let change = Change::Full {
            snap: sent.snap.clone(),
            eol: sent.eol,
        };
        if let Offer::Full { cr, .. } = client.did_change(&d.uri, next, change) {
            d.version = next;
            client.stats.full[Reason::Heal.index()] += 1;
            sent.lone_cr = cr;
            sent.ranged_since_full = 0;
            sent.opened = false;
        }
    }

    /// #2434: an absorbing folder add removed folders from a server (`didChangeWorkspaceFolders`). Each
    /// document open to it under one of them is sent again whole, at the next version, so a server that
    /// moved it to the ancestor and cleared its diagnostics (pyright) publishes them again with no edit.
    /// The text is the one the server holds (`sent`, else the buffer's when it has not moved since its
    /// last sync); a copy another buffer displaced is skipped, as the server holds the other's. An
    /// unfocused document with edits not yet sent and no `sent` text (dropped by `note_documents`) is
    /// skipped too: the server's text is not at hand, and the change still owed for those edits goes at
    /// its next sync, which republishes the diagnostics as this resend would.
    pub(super) fn refresh_removed_folders(&mut self, ws: &Workspace) {
        let gone: Vec<(String, Vec<std::path::PathBuf>)> = self
            .lsp
            .iter_mut()
            .map(|(key, client)| (key.clone(), client.take_removed_folders()))
            .filter(|(_, removed)| !removed.is_empty())
            .collect();
        for (key, removed) in gone {
            let mut ids: Vec<DocumentId> = self
                .lsp_docs
                .iter()
                .filter(|(_, d)| d.server == key && !d.displaced)
                .filter(|(_, d)| {
                    lsp::uri_to_path(&d.uri)
                        .is_some_and(|p| removed.iter().any(|f| p.starts_with(f)))
                })
                .map(|(id, _)| *id)
                .collect();
            ids.sort_by_key(|id| id.number());
            for id in ids {
                self.refresh_doc(id, ws);
            }
        }
    }

    /// Send document `id`'s text again whole at its next version ([`Reason::Folders`]).
    fn refresh_doc(&mut self, id: DocumentId, ws: &Workspace) {
        let next = self.next_version(id);
        let Some(d) = self.lsp_docs.get_mut(&id) else {
            return;
        };
        let Some(client) = self.lsp.get_mut(d.server) else {
            return;
        };
        if !client.answers() || !client.ready() || client.generation() != d.client_gen {
            return;
        }
        let (snap, eol) = match (&d.sent, ws.document(id)) {
            (Some(sent), _) => (sent.snap.clone(), sent.eol),
            (None, Some(doc)) if doc.revision() == d.rev => (doc.snapshot(), d.eol),
            _ => return,
        };
        let change = Change::Full {
            snap: snap.clone(),
            eol,
        };
        if let Offer::Full { cr, .. } = client.did_change(&d.uri, next, change) {
            d.version = next;
            client.stats.full[Reason::Folders.index()] += 1;
            let bit = 1u16 << Reason::Folders.index();
            if d.logged & bit == 0 {
                d.logged |= bit;
                crate::observe::log::lsp_sync_full(d.server, Reason::Folders.name());
            }
            d.sent = Some(SentText {
                snap,
                eol,
                lone_cr: cr,
                ranged_since_full: 0,
                opened: false,
            });
        }
    }

    /// `:checkhealth`'s sync rows: per started server, how it takes `didChange` and the counters.
    pub(crate) fn sync_health(&self) -> Vec<crate::app::health::LspSync> {
        let mut rows: Vec<crate::app::health::LspSync> = self
            .lsp
            .iter()
            .map(|(key, c)| {
                let (built, bytes, pinned) = c.writer_stats();
                crate::app::health::LspSync {
                    server: key.clone(),
                    kind: c.sync_kind(),
                    kill_switch: self.sync_full,
                    stats: c.stats,
                    built: (built, bytes),
                    pinned,
                }
            })
            .collect();
        rows.sort_by(|a, b| a.server.cmp(&b.server));
        rows
    }
}

#[cfg(test)]
mod tests;
