//! Completion (F-014): the `<C-x><C-o>` omni trigger and its request, the reply ingest under the
//! live-filter contract (latest request id + revision + Insert-mode buffer), `completionItem/resolve`
//! merges, the pum's key handling and accept, and the pum view the renderer reads. #1018: a typed server
//! trigger character requests completion (`lsp.completion.autotrigger`), and an accept waits a bounded
//! time for the selected item's resolve in flight, so its `additionalTextEdits` apply with it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(test)]
use ruse_core::Freshness;
use ruse_core::{Admitted, BytePos, DocumentId, ExCmd, Mode, Revision, Stamped, Workspace};

use super::workspace_edit::{apply_focused_edits, warn_read_only, Warns};
use super::{LspCoordinator, LspKind, Record};

#[cfg(test)]
mod key_tests;
mod parse_job;
use crate::app::dispatch::{is_ctrl, Files};
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp;
pub(super) use parse_job::ParseJob;

/// Status shown when the batch apply refuses an accepted item's edits whole (#774), with code
/// `lsp.edit_refused`.
const COMPLETION_REFUSED: &str =
    "completion refused: its edits could not be applied (overlapping, out of range or too large)";
/// Status shown when an accepted item's `additionalTextEdits` hold an edit that cannot be read: nothing is
/// inserted (#2560, D-093's rule for a formatting reply or a workspace edit).
pub(super) const COMPLETION_MALFORMED: &str =
    "completion refused: the server sent an additional edit that is not a well-formed text edit";

/// The open completion popup menu (pum): the reply's candidates, those the typed prefix keeps, and the
/// highlighted one (F-014 #5). The typed prefix an accepted item replaces is recomputed at accept time,
/// not stored (#1932).
pub(super) struct CompletionMenu {
    /// Every item of the latest reply, in the server's order, whatever the prefix: a key typed over a
    /// complete list filters these again without asking the server (#2362).
    all: Vec<lsp::protocol::CompletionItem>,
    /// The items the menu shows, as indexes into `all`, in its order. `selected` and the `Resolve`
    /// request's index count in this list.
    shown: Vec<usize>,
    pub(super) selected: usize,
    /// The first item the popup showed (nvim's `pum_first`): the renderer keeps the window there while
    /// the selection moves inside it, and writes back the one it shows (#2059).
    pub(super) top: std::cell::Cell<usize>,
}

impl CompletionMenu {
    /// A complete menu showing every item of `items`, the first selected.
    pub(super) fn new(items: Vec<lsp::protocol::CompletionItem>) -> CompletionMenu {
        CompletionMenu {
            shown: (0..items.len()).collect(),
            all: items,
            selected: 0,
            top: std::cell::Cell::new(0),
        }
    }

    /// How many items the menu shows.
    pub(super) fn len(&self) -> usize {
        self.shown.len()
    }

    /// The `i`th item the menu shows.
    pub(super) fn item(&self, i: usize) -> Option<&lsp::protocol::CompletionItem> {
        self.shown.get(i).map(|&k| &self.all[k])
    }

    /// The `i`th item the menu shows, to merge its resolve into.
    pub(super) fn item_mut(&mut self, i: usize) -> Option<&mut lsp::protocol::CompletionItem> {
        self.shown.get(i).map(|&k| &mut self.all[k])
    }

    /// The labels the menu shows, in order (tests).
    #[cfg(test)]
    pub(super) fn labels(&self) -> Vec<&str> {
        self.shown
            .iter()
            .map(|&k| self.all[k].label.as_str())
            .collect()
    }

    /// Show the items whose label starts with `prefix` (case folded, as the menu always matched),
    /// selecting the one labelled `keep` when it is shown, else the first. Whether any item is shown.
    fn filter(&mut self, prefix: &str, keep: Option<String>) -> bool {
        // Folded per char on both sides, with no string built per label: a reply may hold 10,000 items
        // and the loop filters them (#2353).
        let ascii = prefix.is_ascii().then_some(prefix.as_bytes());
        let prefix: Vec<char> = prefix.chars().flat_map(char::to_lowercase).collect();
        let starts = |label: &str| {
            // An ASCII prefix against an ASCII head: the bytes decide.
            if let Some(p) = ascii {
                match label.as_bytes().get(..p.len()) {
                    Some(head) if head.is_ascii() => return head.eq_ignore_ascii_case(p),
                    None if label.is_ascii() => return false,
                    _ => {}
                }
            }
            let mut folded = label.chars().flat_map(char::to_lowercase);
            prefix.iter().all(|&p| folded.next() == Some(p))
        };
        self.shown = (0..self.all.len())
            .filter(|&k| starts(&self.all[k].label))
            .collect();
        self.selected = keep
            .and_then(|lbl| self.shown.iter().position(|&k| self.all[k].label == lbl))
            .unwrap_or(0);
        !self.shown.is_empty()
    }

    /// Take the selected item out; the other items are left.
    fn take_selected(
        mut self,
    ) -> (
        Option<lsp::protocol::CompletionItem>,
        Vec<lsp::protocol::CompletionItem>,
    ) {
        let item = self
            .shown
            .get(self.selected)
            .map(|&k| self.all.swap_remove(k));
        (item, self.all)
    }
}

/// The loop's part of opening the menu on a read reply of `items` with `prefix` typed: the menu, every
/// item shown that the prefix keeps. For the `lsp_dispatch` bench (#2353); the result is dropped by the
/// caller.
#[doc(hidden)]
pub fn open_menu_for_bench(items: Vec<lsp::protocol::CompletionItem>, prefix: &str) -> impl Send {
    let mut menu = CompletionMenu::new(items);
    menu.filter(prefix, None);
    menu
}

/// How long an accept waits for the selected item's `completionItem/resolve` in flight (#1018). The keys
/// typed meanwhile are held, not lost, and go in after the accept. nvim does not wait: it resolves at
/// accept and applies the reply's edits whenever it comes, after any keys typed since.
const RESOLVE_WAIT: Duration = Duration::from_millis(500);

/// [`RESOLVE_WAIT`]. A debug build reads `RUSE_DEBUG_RESOLVE_WAIT_MS` instead when it is set, so an
/// end-to-end test holds the accept on its server's reply free of how loaded the machine is. Not in a
/// release build.
fn resolve_wait() -> Duration {
    crate::observe::debug_env::duration("RUSE_DEBUG_RESOLVE_WAIT_MS", RESOLVE_WAIT)
}

/// Completion's trigger-character and accept-wait state (#1018).
#[derive(Default)]
pub(super) struct AutoState {
    /// A server trigger character typed in Insert mode, whose request the next pass sends once the
    /// character is synced.
    pub(super) typed: Option<String>,
    /// The trigger characters of the server the latest completion request went to: an empty prefix
    /// right after one lists every item.
    pub(super) triggers: Vec<String>,
    /// An accept waiting for the selected item's resolve, until this time at the latest.
    pub(super) held: Option<Instant>,
    /// The latest reply's `isIncomplete` (nvim's `Context.isIncomplete`, #2362, #2522): a char typed
    /// meanwhile asks the server again (`triggerKind` 3). It outlives the menu: a key that ends the menu
    /// (`foo.wi<Space>`) leaves it set, so the next char typed asks again and the reply opens the menu
    /// anew. A complete reply clears it, and so does the end of completion ([`LspCoordinator::close_completion`]:
    /// `<C-e>`, `<C-y>`, `<Esc>`, an accept, leaving Insert mode or the buffer), as nvim's `Context:reset`,
    /// and a reply to the latest request that is not shown ([`LspCoordinator::reply_not_shown`]), as nvim's
    /// reply callback clears it before its row check. Only a shown reply sets it.
    pub(super) incomplete: bool,
    /// The next refilter asks again while `incomplete`: a char was typed into the buffer since the last
    /// pass (nvim's `InsertCharPre`), or the reply on the request's row was dropped (D-080) where nvim
    /// shows it.
    pub(super) again: bool,
    /// The line (0-based) the latest completion request was sent at: nvim shows a reply only on the row
    /// it was asked at.
    pub(super) row: u32,
}

/// A snippet item an accept inserted (#1017): its buffer, where its text starts and how long it is, and
/// its tabstops (offsets in that text), for the snippet session the session starts over it.
pub(crate) struct AcceptedSnippet {
    pub(crate) doc: DocumentId,
    pub(crate) base: usize,
    pub(crate) len: usize,
    pub(crate) tabstops: Vec<lsp::snippet::Tabstop>,
}

impl LspCoordinator {
    /// Open the pum on `items` in buffer `doc` as a complete completion reply would (a test has no server).
    #[cfg(test)]
    pub(crate) fn offer_for_test(
        &mut self,
        items: Vec<lsp::protocol::CompletionItem>,
        doc: DocumentId,
    ) {
        self.completion = Some(CompletionMenu::new(items));
        self.completion_doc = Some(doc);
    }

    /// The snippet the last accept inserted, once (#1017).
    pub(crate) fn take_accepted_snippet(&mut self) -> Option<AcceptedSnippet> {
        self.accepted_snippet.take()
    }

    /// Send a `textDocument/completion` at the cursor and mark it the latest completion request (its id
    /// gates which response is applied). Shared by the `<C-x><C-o>` trigger, the live-filter re-request and
    /// a typed server `trigger` character (#1018), which the request's `context` names.
    pub(super) fn request_completion(
        &mut self,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
        trigger: lsp::protocol::Trigger<'_>,
    ) {
        if let Some((key_s, uri)) = self.request_target(ws, files) {
            let cur = ws.focused().view.cursor().0.min(snapshot.len());
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cur);
            self.auto.row = line;
            self.auto.triggers = self
                .lsp
                .get(key_s)
                .map_or_else(Vec::new, |c| c.trigger_chars().to_vec());
            self.completion_req = self.send_at(
                key_s,
                "textDocument/completion",
                lsp::protocol::completion_params(&uri, line, ch, trigger),
                LspKind::Completion,
                ws.focused_buffer(),
                revision,
            );
            self.completion_doc = Some(ws.focused_buffer());
        }
    }

    /// The buffer a completion reply may open the pum in now: the focused one, while it is in Insert mode.
    pub(super) fn insert_doc(ws: &Workspace) -> Option<DocumentId> {
        matches!(ws.focused().view.mode(), Mode::Insert).then(|| ws.focused_buffer())
    }

    /// Close the pum and drop any in-flight completion request once the focused buffer is no longer the
    /// one it was requested for in Insert mode (Esc, a buffer switch), so a late reply is discarded.
    pub(super) fn drop_completion_outside_insert(&mut self, insert_doc: Option<DocumentId>) {
        let live =
            self.completion_req.is_some() || self.completion.is_some() || self.auto.incomplete;
        if live && insert_doc != self.completion_doc {
            self.close_completion();
        }
    }

    /// Apply a completion response — the pure core of the live-filter contract, unit-tested without a client.
    /// DISCARDS the response unless it is the LATEST request (`rid == completion_req`) AND the freshness rule
    /// takes it (`Exact`: the buffer has not moved since, D-080; here a reply stamped so that it is at
    /// `fresh`, [`super::stamp_at`]), and closes it unless `insert_doc` (the focused buffer, when it is in
    /// Insert mode) is the buffer the request was sent for (#1921); then reads it and opens the menu
    /// ([`LspCoordinator::open_completion`]). A pass reads the reply on the pool instead
    /// ([`LspCoordinator::submit_completion`], #2353).
    #[cfg(test)]
    pub(super) fn ingest_completion(
        &mut self,
        rid: i64,
        fresh: Freshness,
        result: lsp::Opaque,
        cur: usize,
        snapshot: &[u8],
        insert_doc: Option<DocumentId>,
    ) {
        self.seq += 1;
        let (ws, reply) = super::stamp_at(self.seq, fresh, result);
        let Some(result) = self.take_completion(rid, reply, &ws, insert_doc, (snapshot, cur))
        else {
            return;
        };
        let list = lsp::protocol::parse_completion_list(result);
        self.open_completion(list, cur, snapshot);
    }

    /// The checks a completion reply passes before it is read: it answers the latest request, the
    /// freshness rule takes it (`admit`), and `insert_doc` is still the buffer it was requested for (else
    /// the menu closes). The reply, when it is taken; one that is not is freed off the loop. `here`: the
    /// focused buffer's bytes and cursor, for a dropped reply's row ([`LspCoordinator::reply_not_shown`]).
    pub(super) fn take_completion(
        &mut self,
        rid: i64,
        reply: Stamped<lsp::Opaque>,
        ws: &Workspace,
        insert_doc: Option<DocumentId>,
        here: (&[u8], usize),
    ) -> Option<lsp::Opaque> {
        // Defensive: a superseded or dismissed completion was cancelled and forgotten (#1021).
        if Some(rid) != self.completion_req {
            self.drop_reply(LspKind::Completion, reply.freshness(ws), "superseded");
            self.trash(reply); // freed off the loop, stamp and all (#2353)
            return None; // stale: a newer request is in flight
        }
        let result = match self.admit(LspKind::Completion, reply, ws) {
            Admitted::Apply(result) => result,
            // Stale: the buffer moved since this request.
            Admitted::Rebase(result) | Admitted::Drop(result, _) => {
                self.trash(result);
                let on_row = self.on_request_row(here.0, here.1);
                self.reply_not_shown(Some(on_row));
                return None;
            }
        };
        if insert_doc != self.completion_doc {
            self.close_completion(); // Insert mode was left, or another buffer is focused
            self.trash(result);
            return None;
        }
        Some(result)
    }

    /// Open the menu on a read reply `list`: recompute the typed prefix from the cursor `cur`, filter the
    /// items by it and refresh the pum, preserving the selected item by label when it survives. No
    /// surviving item opens the menu hidden (#2522, [`LspCoordinator::filter_completion`]); an empty prefix
    /// closes it only at the trigger (with the pum open it lists every item: live filtering Backspaced to
    /// the completion's start, #1998), unless it follows one of the server's trigger characters (`foo.`)
    /// or answers an incomplete list asked again (`foo.wi<Space>`), where every item is listed as nvim
    /// does (#1018, #2522). The reply's `isIncomplete` is the context's from here on. The menu it replaces
    /// is freed off the loop (#2353).
    pub(super) fn open_completion(
        &mut self,
        list: lsp::protocol::CompletionList,
        cur: usize,
        snapshot: &[u8],
    ) {
        let prefix_len = identifier_prefix_len(snapshot, cur);
        let after_trigger = || {
            let before = &snapshot[..cur.min(snapshot.len())];
            self.auto
                .triggers
                .iter()
                .any(|t| before.ends_with(t.as_bytes()))
        };
        if prefix_len == 0 && self.completion.is_none() && !self.auto.incomplete && !after_trigger()
        {
            // An empty prefix at the trigger: close rather than list the whole world. With the pum open it
            // means live-filtering Backspaced to the completion's start, where the menu stays (#1998).
            self.completion_req = None;
            self.trash(list);
            return;
        }
        let menu = CompletionMenu::new(list.items);
        self.auto.incomplete = list.incomplete;
        let keep = self.selected_label();
        // A refilter keeps the window where it was; the renderer clamps it to the new list.
        if let Some(old) = self.completion.replace(menu) {
            if let Some(m) = &self.completion {
                m.top.set(old.top.get());
            }
            self.trash(old);
            // A resolve in flight was for an item of the old menu: its reply must not merge into the
            // new menu's item at the same index.
            self.cancel_kind(LspKind::Resolve(0), "superseded");
            self.resolve_req = None;
        }
        self.filter_completion(cur, snapshot, keep, false);
    }

    /// A key typed while completion is live, now synced (#2362, #2522): the menu, when open, is filtered
    /// here by the new prefix, as nvim's pum filters it. An incomplete list is asked for again
    /// (`triggerKind` 3), the request superseding one still in flight (#1021), when a char was typed
    /// (nvim's `InsertCharPre`), or when another key moved the buffer under a request in flight while the
    /// cursor stays on the row it was asked at: nvim still shows that reply (`foo.z<C-w>`), and ruse drops
    /// a reply the buffer moved past (D-080), so it asks again at this revision. Until the reply replaces
    /// the menu, the menu shows the old items the prefix keeps (#2459), as nvim v0.13.0's pum narrows while
    /// the re-request is in flight.
    pub(super) fn refilter_completion(
        &mut self,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
    ) {
        let again = std::mem::take(&mut self.auto.again);
        let cur = ws.focused().view.cursor().0.min(snapshot.len());
        if self.completion.is_some() {
            let keep = self.selected_label();
            self.filter_completion(cur, snapshot, keep, true);
        }
        if !self.auto.incomplete {
            return;
        }
        let on_row = || lsp::model::byte_to_lsp_pos(snapshot, cur).0 == self.auto.row;
        if again || (self.completion_in_flight() && on_row()) {
            let again = lsp::protocol::Trigger::Incomplete;
            self.request_completion(ws, files, snapshot, revision, again);
        }
    }

    /// Whether the latest completion request still awaits its reply.
    fn completion_in_flight(&self) -> bool {
        self.completion_req.is_some_and(|rid| {
            self.pending
                .iter()
                .any(|((_, r), p)| *r == rid && matches!(p.kind, LspKind::Completion))
        })
    }

    /// The label of the menu's selected item.
    fn selected_label(&self) -> Option<String> {
        let m = self.completion.as_ref()?;
        m.item(m.selected).map(|it| it.label.clone())
    }

    /// Filter the open menu by the typed prefix before `cur` (#2362): the items whose label starts with
    /// it are shown, the one labelled `keep` (the selection before) selected when it is among them, else
    /// the first. No item left keeps the menu live, showing nothing ([`LspCoordinator::completion_view`]
    /// hides it), as nvim's completion goes on with its pum hidden (#2459, #2522): a Backspace shows the
    /// items again, an incomplete list's reply opens it, and its keys stay the menu's
    /// ([`LspCoordinator::on_completion_key`]). A complete list with no item at all has nothing a key
    /// could bring back: a `key` typed over it ends it, as nvim ends completion there. Run on a reply and
    /// on each key typed over the menu.
    fn filter_completion(&mut self, cur: usize, snapshot: &[u8], keep: Option<String>, key: bool) {
        let Some(menu) = self.completion.as_mut() else {
            return;
        };
        let cur = cur.min(snapshot.len());
        let prefix_len = identifier_prefix_len(snapshot, cur);
        let prefix = String::from_utf8_lossy(&snapshot[cur - prefix_len..cur]);
        if !menu.filter(&prefix, keep) {
            if key && !self.auto.incomplete && menu.all.is_empty() {
                self.close_completion();
            }
            return;
        }
        self.pending_resolve = Some(menu.selected); // lazily resolve the shown selection
    }

    /// Merge a `completionItem/resolve` response into the pum item at `idx` — discarded unless it is the
    /// latest resolve request (`resolve_req` id), the freshness rule takes it (`admit`, `Exact`: the buffer
    /// has not moved since the request) and the pum + index are still valid.
    pub(super) fn ingest_resolve(
        &mut self,
        rid: i64,
        idx: usize,
        reply: Stamped<lsp::Opaque>,
        ws: &Workspace,
    ) {
        // Defensive: a superseded or dismissed resolve was cancelled and forgotten (#1021).
        if Some(rid) != self.resolve_req {
            self.drop_reply(LspKind::Resolve(idx), reply.freshness(ws), "superseded");
            return; // stale: superseded
        }
        let Admitted::Apply(result) = self.admit(LspKind::Resolve(idx), reply, ws) else {
            return; // stale: the buffer moved since the request
        };
        if let Some(item) = self.completion.as_mut().and_then(|m| m.item_mut(idx)) {
            lsp::protocol::apply_resolve(item, &result);
        }
    }

    /// [`LspCoordinator::ingest_resolve`] with a reply stamped so that it is at `fresh`
    /// ([`super::stamp_at`]), for a test.
    #[cfg(test)]
    pub(super) fn ingest_resolve_at(
        &mut self,
        rid: i64,
        fresh: Freshness,
        idx: usize,
        result: &lsp::Opaque,
    ) {
        self.seq += 1;
        let (ws, reply) = super::stamp_at(self.seq, fresh, result.clone());
        self.ingest_resolve(rid, idx, reply, &ws);
    }

    /// Close the completion pum AND clear the latest-request id, so a completion response arriving after the
    /// close is discarded (its id no longer matches `completion_req`). The completion and resolve requests
    /// still in flight are cancelled (`$/cancelRequest`, #1021), as nvim's `Context:reset` cancels them when
    /// the menu is dismissed or Insert mode is left.
    pub(super) fn close_completion(&mut self) {
        self.cancel_kind(LspKind::Completion, "dismissed");
        self.cancel_kind(LspKind::Resolve(0), "dismissed");
        // The menu and a reply still being read are freed off the loop (#2353); that read's result is
        // let go when it comes back.
        if let Some(menu) = self.completion.take() {
            self.trash(menu);
        }
        if let Some(job) = self.parse_job.take() {
            self.trash(job.slot);
        }
        self.completion_req = None;
        self.completion_doc = None;
        self.resolve_req = None;
        self.pending_resolve = None;
        self.auto.held = None;
        self.auto.incomplete = false;
        self.auto.again = false;
    }

    /// The reply to the latest request will not be shown (#2522): D-080 dropped it (the buffer moved
    /// since), its read found the cursor out of its word, or the read failed. The request is over. nvim's
    /// reply callback ends the incomplete context (`Context.isIncomplete = false`) before it checks the
    /// row, so off the request's row (`<CR>` under a reply in flight) the context ends and a char typed
    /// next asks nothing. On its row nvim shows the reply, which ruse cannot: an incomplete context asks
    /// again at this revision instead. A char typed since asks again anyway (nvim's `InsertCharPre` sent
    /// a new request, cancelling this one). `on_row`: the cursor is on the request's row, when known.
    pub(super) fn reply_not_shown(&mut self, on_row: Option<bool>) {
        self.completion_req = None;
        if !self.auto.incomplete || self.auto.again {
            return;
        }
        if on_row == Some(true) {
            self.auto.again = true;
            self.refilter = true;
        } else {
            self.auto.incomplete = false;
        }
    }

    /// The line (0-based) of the cursor at `cur` in `snapshot` is the latest request's.
    pub(super) fn on_request_row(&self, snapshot: &[u8], cur: usize) -> bool {
        lsp::model::byte_to_lsp_pos(snapshot, cur.min(snapshot.len())).0 == self.auto.row
    }

    /// End the menu, not completion (#2522): a key nvim's pum does not take ended it (`<Space>`, `<CR>`
    /// over a hidden menu, a cursor key). Over an incomplete list the re-querying goes on, as nvim's
    /// `Context.isIncomplete` outlives its pum: the request in flight stays, and the next char typed asks
    /// again ([`LspCoordinator::note_typed_key`]). A complete list ends whole.
    fn end_menu(&mut self) {
        if !self.auto.incomplete {
            self.close_completion();
            return;
        }
        if let Some(menu) = self.completion.take() {
            self.trash(menu);
        }
        // A resolve in flight was for an item of the menu.
        self.cancel_kind(LspKind::Resolve(0), "dismissed");
        self.resolve_req = None;
        self.pending_resolve = None;
    }

    /// The one key table of the live completion menu (F-014 #5, #2522), shown or hidden (an incomplete
    /// list filtered to nothing while it is asked again, an incomplete reply that matches nothing, a
    /// complete list filtered to nothing), nvim v0.13.0's (`completeopt=menuone,noinsert`):
    /// - `<C-n>`/`<C-p>` move the selection (wrapping; nvim's cycle also passes through no selection and
    ///   inserts the item, #2684); with nothing shown there is nothing to move to, and completion goes on
    ///   (consumed). `<Down>`/`<Up>` move it in a shown menu only.
    /// - `<C-e>` ends completion and inserts nothing, and stops an incomplete list's re-querying.
    /// - `<CR>`, `<Tab>` and `<C-y>` accept the selected item of a shown menu (replace the typed prefix,
    ///   stay in Insert). ruse's `<Tab>` accepting is its own (nvim types it).
    /// - `<Esc>` ends completion and goes on as typed (Insert mode ends). So does `<C-y>` with nothing
    ///   shown: it is typed (`i_CTRL-Y` inserts the char above; nvim also accepts the hidden selection
    ///   first, a quirk not followed), and an incomplete list is not asked again.
    /// - A keyword char, or a Backspace (`<C-h>`) at or after the completion's start, live-filters (#1998):
    ///   it goes on as typed and the menu stays, refiltered once the edit is synced.
    /// - Any other key, and a Backspace that would go before the start, ends the menu and goes on as typed
    ///   ([`LspCoordinator::end_menu`]: an incomplete list is asked again when a char is typed,
    ///   [`LspCoordinator::note_typed_key`]).
    ///
    /// Returns whether the key was consumed.
    pub(crate) fn on_completion_key(
        &mut self,
        key: KeyEvent,
        ws: &mut Workspace,
        warns: Warns<'_>,
        status: &mut Status,
        rec: Record<'_>,
    ) -> bool {
        let Some(menu) = self.completion.as_mut() else {
            return false;
        };
        let shown = menu.len() > 0;
        let n = menu.len().max(1);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let next = is_ctrl(key, 'n') || (shown && key.code == KeyCode::Down);
        let prev = is_ctrl(key, 'p') || (shown && key.code == KeyCode::Up);
        if next || prev {
            if shown {
                menu.selected = if next {
                    (menu.selected + 1) % n
                } else {
                    (menu.selected + n - 1) % n
                };
                self.pending_resolve = Some(menu.selected);
            }
            return true;
        }
        if is_ctrl(key, 'e') {
            self.close_completion();
            return true;
        }
        if key.code == KeyCode::Esc || (!shown && is_ctrl(key, 'y')) {
            self.close_completion();
            return false;
        }
        let accept = matches!(key.code, KeyCode::Enter | KeyCode::Tab) || is_ctrl(key, 'y');
        if shown && accept {
            let sel = menu.selected;
            let rev = ws.focused().doc.revision();
            if self.unresolved(sel) && !self.resolve_in_flight(sel, Some(rev)) {
                // Its resolve was never sent, failed, or was sent at an older revision, so its reply would
                // not be taken: resolve it at the revision the accept is held at, as nvim resolves at
                // accept (`on_complete_done`).
                self.pending_resolve = Some(sel);
            }
            if self.resolve_due() {
                // Its resolve may carry `additionalTextEdits` (an auto-import): wait for it, a bounded
                // time, with a refilter in flight cancelled (#1021) and none sent. The session holds the
                // keys typed meanwhile and finishes the accept (`finish_held_accept`).
                self.auto.held = Some(Instant::now() + resolve_wait());
                self.cancel_kind(LspKind::Completion, "superseded");
                self.completion_req = None;
                self.refilter = false;
                return true;
            }
            self.accept_selected(ws, warns, status, rec);
            return true;
        }
        // Live-filter: an identifier char or a Backspace that stays at or after the completion's start (the
        // start of the identifier before the cursor, which an accepted item replaces) edits the buffer AND
        // keeps the pum open — the edit falls through to be typed, and `refilter` triggers a fresh request
        // (at the new revision) in sync_and_poll. A Backspace with the cursor AT that start would go before
        // it: the items no longer have a word to replace, so the pum closes and the Backspace deletes as
        // typed (nvim ends completion there too; it also ends it on a Backspace into the text typed before
        // the trigger, where ruse keeps filtering — an intentional divergence, #1998). The identifier char is
        // a keyword char (`\k`), as `identifier_prefix_len` counts it, so the start stays `cursor - prefix`
        // while the pum is open (#2338).
        let word_char =
            plain && matches!(key.code, KeyCode::Char(c) if ruse_core::is_keyword_char(c));
        let backspace = (plain && key.code == KeyCode::Backspace) || is_ctrl(key, 'h');
        if backspace {
            let snap = ws.focused().doc.snapshot();
            let cursor = ws.focused().view.cursor().0.min(snap.len());
            if identifier_prefix_len(snap.bytes(), cursor) == 0 {
                self.end_menu(); // Backspace before the start: end the menu, then delete
                return false;
            }
        }
        if word_char || backspace {
            self.refilter = true;
            return false; // do NOT consume — let the key edit the buffer
        }
        self.end_menu(); // any other key (space, punctuation, …): end the menu, then type it
        false
    }

    /// Whether accepting the selected item must wait for its resolve (#1018): it is resolvable (carries
    /// `data`) and not resolved yet, and its resolve is in flight or about to be sent this pass.
    fn resolve_due(&self) -> bool {
        let Some(sel) = self.completion.as_ref().map(|m| m.selected) else {
            return false;
        };
        self.unresolved(sel)
            && (self.pending_resolve == Some(sel) || self.resolve_in_flight(sel, None))
    }

    /// Whether pum item `idx` is resolvable (carries `data`) and not resolved yet.
    fn unresolved(&self, idx: usize) -> bool {
        self.completion
            .as_ref()
            .and_then(|m| m.item(idx))
            .is_some_and(|it| !it.resolved && lsp::protocol::has_resolve_data(it))
    }

    /// Whether the latest resolve request, for pum item `idx`, still awaits its reply; with `at`, only one
    /// sent at that revision, whose reply the freshness rule takes while the buffer stays there.
    fn resolve_in_flight(&self, idx: usize, at: Option<Revision>) -> bool {
        self.resolve_req.is_some_and(|rid| {
            self.pending.iter().any(|((_, r), p)| {
                *r == rid
                    && matches!(p.kind, LspKind::Resolve(i) if i == idx)
                    && at.is_none_or(|rev| p.base == rev)
            })
        })
    }

    /// Whether an accept waits for its item's resolve (#1018): the session holds the keys typed meanwhile.
    pub(crate) fn accept_held(&self) -> bool {
        self.auto.held.is_some()
    }

    /// The time left until a held accept goes ahead without its resolve, for the loop's wait.
    pub(super) fn held_wake(&self, now: Instant) -> Option<Duration> {
        self.auto.held.map(|d| d.saturating_duration_since(now))
    }

    /// Finish a held accept once its item is resolved, its resolve can no longer come (failed, dropped,
    /// its server gone), its wait ran out at `now`, or `force` (a key arrived anyway: a headless run).
    /// Whether it finished; an accepted snippet is then taken with [`LspCoordinator::take_accepted_snippet`].
    pub(crate) fn finish_held_accept(
        &mut self,
        now: Instant,
        force: bool,
        ws: &mut Workspace,
        warns: Warns<'_>,
        status: &mut Status,
        rec: Record<'_>,
    ) -> bool {
        let Some(deadline) = self.auto.held else {
            return false;
        };
        if !(force || now >= deadline || !self.resolve_due()) {
            return false;
        }
        // What ran before it this pass (a goto, a server edit) left Insert mode or the buffer: the item
        // has nothing to replace there.
        if Self::insert_doc(ws) != self.completion_doc {
            self.close_completion();
            return true;
        }
        self.accept_selected(ws, warns, status, rec);
        true
    }

    /// Accept the pum's selected item: replace the typed prefix with its text, apply its
    /// `additionalTextEdits` in the same undo step, and close the pum. The edits are checked, then applied,
    /// as every server edit is (D-093): W10 for a `'readonly'` buffer that has not warned yet.
    fn accept_selected(
        &mut self,
        ws: &mut Workspace,
        warns: Warns<'_>,
        status: &mut Status,
        rec: Record<'_>,
    ) {
        let item = self.completion.take().and_then(|menu| {
            let (item, rest) = menu.take_selected();
            self.trash(rest);
            item
        });
        let Some(item) = item else {
            self.close_completion();
            return;
        };
        self.close_completion();
        // One unreadable `additionalTextEdits` entry refuses the accept whole: neither the word nor the
        // other edits go in, as a formatting reply with one is refused (#2560, D-093). nvim v0.13.0 inserts
        // the word, then its `apply_text_edits` throws on the bad edit before applying any of them (probed).
        let Some(additional) = &item.additional else {
            status.give(Msg::coded(
                Kind::Warning,
                COMPLETION_MALFORMED,
                crate::ui::codes::LSP_EDIT_REFUSED,
            ));
            return;
        };
        // The replaced span is the identifier typed before the cursor NOW, recomputed from the current
        // bytes: keys typed since the last reply (live-filter) changed it (#1932). The run is whole chars,
        // so `start` is never inside a UTF-8 sequence.
        let snap = ws.focused().doc.snapshot();
        let cursor = ws.focused().view.cursor().0.min(snap.len());
        let start = cursor - identifier_prefix_len(snap.bytes(), cursor);
        // A snippet item's `insert` is a snippet body → expand to plain text + the first-tabstop cursor;
        // a plain item inserts literally (cursor after it).
        let (text, caret, tabstops) = if item.snippet {
            let path = self
                .lsp_docs
                .get(&ws.focused_buffer())
                .and_then(|d| lsp::uri_to_path(&d.uri));
            let (line, line_index, word) = snippet_line(snap.bytes(), start, cursor);
            let env = lsp::snippet::Env {
                path: path.as_deref(),
                line: &line,
                line_index,
                word: &word,
            };
            let e = lsp::snippet::expand(&item.insert, &env);
            // Laid out at the cursor line (#2359): its indent on every later line, and with
            // 'expandtab' each Tab as 'shiftwidth' spaces, as nvim's `vim.snippet.expand` does.
            let view = ws.focused().view;
            let expandtab = view
                .editing_options()
                .contains(&ruse_core::EditorOption::ExpandTab(true));
            let base = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
            let e = lsp::snippet::indent(e, base, expandtab.then(|| view.shift_width()));
            (e.text, e.cursor, e.tabstops)
        } else {
            (item.insert.clone(), item.insert.len(), Vec::new())
        };
        let len = text.len();
        // The `additionalTextEdits` (e.g. an auto-import), with the item or from its resolve, converted
        // to byte edits against the CURRENT bytes and combined with the main insert into ONE Lsp-origin
        // transaction: one undo step. The caret is shifted by imports landing before it.
        // The main edit goes LAST: inserts at one position land in array order (#774), so an import at
        // the completed word's start lands before the word, as nvim's separate apply after the word
        // puts it (`lsp/completion.lua`), and the shift below (`e <= start`) counts it.
        let lines = lsp::model::LineStarts::new(&snap);
        let mut edits = Vec::new();
        let mut shift: isize = 0;
        for &((sl, sc), (el, ec), ref t) in additional {
            let s = lines.lsp_pos_to_byte(sl, sc);
            let e = lines.lsp_pos_to_byte(el, ec);
            if e <= start {
                shift += t.len() as isize - (e as isize - s as isize);
            }
            edits.push((BytePos(s), BytePos(e), t.clone()));
        }
        edits.push((BytePos(start), BytePos(cursor), text));
        let applied = match apply_focused_edits(edits, ws, warns, rec) {
            Ok(applied) if applied.aborted.is_none() => applied,
            _ => {
                status.give(Msg::coded(
                    Kind::Warning,
                    COMPLETION_REFUSED,
                    crate::ui::codes::LSP_EDIT_REFUSED,
                ));
                return;
            }
        };
        let base = (start as isize + shift).max(0) as usize;
        let caret_pos = base + caret;
        rec(ws, ExCmd::Place(BytePos(caret_pos)));
        // A snippet with tabstops: the session selects the first and runs `<Tab>` over the rest.
        if !tabstops.is_empty() {
            self.accepted_snippet = Some(AcceptedSnippet {
                doc: ws.focused_buffer(),
                base,
                len,
                tabstops,
            });
        }
        status.echo(format!("completed: {}", item.label));
        warn_read_only(&Ok(applied), status);
    }

    /// A key Insert mode typed that the pum did not take, as nvim's `InsertCharPre` handler
    /// (`on_insert_char_pre`) sees it. While the latest list is incomplete (#2522), the key goes to the
    /// live filter: a char typed (a plain char or `<Tab>`) asks the server again once it is in the buffer
    /// (`refilter_completion`), and no trigger is armed, as nvim asks again instead. Once the menu has
    /// ended, that re-querying goes on only with `enabled` (`lsp.completion.autotrigger`), as nvim's
    /// handler exists only with autotrigger; without it the key ends completion. Else (#1018), with
    /// `enabled`, in the Vim profile's Insert mode, one of the focused server's trigger characters arms a
    /// completion request, which the next pass sends once the character is in the buffer
    /// (`send_typed_trigger`).
    ///
    /// `insert`: the key is typed in the Vim profile's Insert mode, not in the Normal command an
    /// `i_CTRL-O` runs (the core mode still reads Insert there). A key typed outside it ends completion
    /// first: Insert was left (nvim's `InsertLeave` resets the context, and `<C-o>` fires it), and with the
    /// `<C-o>` command in the same batch as the key that ends it, the pass would find Insert mode again.
    pub(crate) fn note_typed_key(
        &mut self,
        key: KeyEvent,
        ws: &Workspace,
        files: &Files,
        enabled: bool,
        insert: bool,
    ) {
        let live =
            self.completion_req.is_some() || self.completion.is_some() || self.auto.incomplete;
        if !insert && live {
            self.close_completion();
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.auto.incomplete {
            if self.completion.is_none() && !enabled {
                self.close_completion();
            } else {
                self.refilter = true;
                if plain && matches!(key.code, KeyCode::Char(_) | KeyCode::Tab) {
                    self.auto.again = true;
                    return;
                }
            }
        }
        let KeyCode::Char(c) = key.code else {
            return;
        };
        if !(enabled && plain && insert) {
            return;
        }
        let Some((key_s, _)) = self.focused_server(ws, files) else {
            return;
        };
        let mut buf = [0u8; 4];
        let typed: &str = c.encode_utf8(&mut buf);
        let is_trigger = self
            .lsp
            .get(key_s)
            .is_some_and(|cl| cl.trigger_chars().iter().any(|t| t.ends_with(typed)));
        if is_trigger {
            self.auto.typed = Some(typed.to_string());
        }
    }

    /// Send the completion request a typed trigger character armed (`note_typed_key`), now that it is in
    /// the buffer: only while the buffer is in Insert mode and the text before the cursor still ends with
    /// one of the server's trigger characters ending in it (a later key moved on: none is sent).
    pub(super) fn send_typed_trigger(
        &mut self,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
    ) {
        let Some(typed) = self.auto.typed.take() else {
            return;
        };
        if Self::insert_doc(ws).is_none() || self.completion.is_some() {
            return;
        }
        let Some((key_s, _)) = self.focused_server(ws, files) else {
            return;
        };
        let cur = ws.focused().view.cursor().0.min(snapshot.len());
        let trigger = self.lsp.get(key_s).and_then(|cl| {
            cl.trigger_chars()
                .iter()
                .find(|t| t.ends_with(&typed) && snapshot[..cur].ends_with(t.as_bytes()))
                .cloned()
        });
        if let Some(t) = trigger {
            let trigger = lsp::protocol::Trigger::Char(&t);
            self.request_completion(ws, files, snapshot, revision, trigger);
        }
    }

    /// `<C-x><C-o>` in Vim/Native Insert opens the omni-completion pum (F-014). The Vim insert engine owns
    /// the `i_CTRL-X` submode: `ctrl_x_pending` is its armed flag, and this claims only the `<C-o>` that
    /// follows it, and only when the focused buffer has a live server. Every other submode key goes on to
    /// the engine with the submode intact (#602). `<C-o>` with no server reports nvim's `E764` (no
    /// `'omnifunc'`) and also goes on, so the engine ends the submode inserting nothing. Returns whether
    /// the key was consumed; the caller then ends the engine's submode.
    #[allow(clippy::too_many_arguments)] // the omni trigger needs the full key + workspace + LSP context
    pub(crate) fn on_omni_key(
        &mut self,
        key: KeyEvent,
        ctrl_x_pending: bool,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
        emacs_profile: bool,
        status: &mut Status,
    ) -> bool {
        let vim_insert = matches!(ws.focused().view.mode(), Mode::Insert) && !emacs_profile;
        if !(vim_insert && ctrl_x_pending && is_ctrl(key, 'o')) {
            return false;
        }
        if self.focused_server(ws, files).is_none() {
            // The trust gate says why rather than nvim's message for a buffer with no completion (#2005).
            match self.refusal(ws, files) {
                (why, true) => status.warn(why.to_string()),
                _ => status.error("E764: Option 'omnifunc' is not set"),
            }
            return false;
        }
        let invoked = lsp::protocol::Trigger::Invoked;
        self.request_completion(ws, files, snapshot, revision, invoked);
        if self.completion_req.is_some() {
            self.echo_progress("completing…".to_string(), status);
        }
        true
    }

    /// The completion pum view for the renderer: `(every item, those shown, selected, the first item
    /// shown)`.
    pub(crate) fn completion_view(&self) -> Option<super::CompletionView<'_>> {
        // A menu that shows nothing (an incomplete list waiting for its reply, #2459) is not drawn.
        self.completion
            .as_ref()
            .filter(|m| m.len() > 0)
            .map(|m| (m.all.as_slice(), m.shown.as_slice(), m.selected, &m.top))
    }
}

/// The byte length of the keyword run immediately before `cur` in `snapshot` — the prefix a completion
/// filters by and the accepted item replaces. A keyword char is Vim's `\k` (class 2 or more: XID letters,
/// CJK, Hangul, emoji, not only ASCII), and the run is nvim's `\k*$`, the boundary `vim.lsp.completion`
/// uses for an item without a `textEdit` (#2338). Its start is a char boundary.
pub(super) fn identifier_prefix_len(snapshot: &[u8], cur: usize) -> usize {
    let cur = cur.min(snapshot.len());
    cur - ruse_core::keyword_run_start(snapshot, BytePos(cur)).0
}

/// The cursor line a snippet's variables read once the typed prefix `start..cursor` is replaced: the line's
/// text without the prefix, its zero-based index, and the word at the cursor ([`cword`]).
fn snippet_line(snapshot: &[u8], start: usize, cursor: usize) -> (String, usize, String) {
    let line_start = ruse_core::text::pos::line_start(snapshot, ruse_core::BytePos(start)).0;
    let line_end = ruse_core::text::pos::line_end(snapshot, ruse_core::BytePos(cursor)).0;
    let mut line = snapshot[line_start..start].to_vec();
    line.extend_from_slice(&snapshot[cursor..line_end]);
    let index = snapshot[..start].iter().filter(|&&b| b == b'\n').count();
    let line = String::from_utf8_lossy(&line).into_owned();
    let word = cword(&line, start - line_start);
    (line, index, word)
}

/// nvim's `<cword>` at byte `col` of `line` (`vim.snippet` reads `expand('<cword>')`), by core's one
/// `<cword>` rule and Vim's character classes ([`ruse_core::cword_span`], #2494): the keyword
/// under or after the cursor, else the non-blank run there, else empty. The line ends in its NUL (a `\n`
/// here), so a cursor past the end has no word, as for nvim.
fn cword(line: &str, col: usize) -> String {
    let text = format!("{line}\n");
    ruse_core::cword_span(text.as_bytes(), BytePos(col), false)
        .map_or_else(String::new, |r| text[r.start.0..r.end.0].to_string())
}

#[cfg(test)]
mod tests {
    use super::{cword, snippet_line, CompletionMenu, LspCoordinator, LspKind};
    use crate::app::dispatch::run_ex;
    use crate::app::lsp_coordinator::Pending;
    use crate::app::messages::Status;
    use crossterm::event::{KeyCode, KeyEvent};
    use ruse_core::{BytePos, Freshness, Workspace};
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// A coordinator and an Insert-mode buffer holding `text`, the cursor at its end.
    fn insert_at_end(text: &str) -> (Workspace, LspCoordinator) {
        let mut ws = Workspace::new(text.as_bytes());
        ws.apply(&ruse_core::Command::EnterInsert);
        ws.place_focused_cursor(BytePos(text.len()));
        let c = LspCoordinator::new(
            PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        (ws, c)
    }

    /// #1018 (the #1998 review): an empty prefix right after one of the server's trigger characters
    /// (`foo.<C-x><C-o>`) lists every item, as nvim's omnifunc does; elsewhere an empty prefix at the
    /// trigger still closes.
    #[test]
    fn an_empty_prefix_after_a_trigger_character_lists_every_item() {
        let reply = json!({"items": [{"label": "width"}, {"label": "window"}]});
        for (text, triggers, open) in [
            ("foo.", vec!["."], true),
            ("a::", vec![".", "::"], true),
            ("foo.", vec![], false),
            ("foo ", vec!["."], false),
        ] {
            let (ws, mut c) = insert_at_end(text);
            c.auto.triggers = triggers.iter().map(|t| (*t).to_string()).collect();
            c.completion_req = Some(1);
            c.completion_doc = Some(ws.focused_buffer());
            let ins = LspCoordinator::insert_doc(&ws);
            let (cur, bytes) = (text.len(), text.as_bytes());
            c.ingest_completion(1, Freshness::Current, reply.clone().into(), cur, bytes, ins);
            let shown = c.completion.as_ref().map_or(0, |m| m.len());
            assert_eq!(shown, if open { 2 } else { 0 }, "{text:?} {triggers:?}");
        }
    }

    /// #2338: the prefix is the keyword run before the cursor (`\k*$`, as nvim's `vim.lsp.completion`), not
    /// only ASCII: a Hangul, CJK or accented identifier opens the pum at the trigger and filters it, and a
    /// run that crosses a script change (`API를`) is one prefix.
    #[test]
    fn a_non_ascii_keyword_prefix_opens_and_filters_the_pum() {
        let reply = json!({"items": [{"label": "변수"}, {"label": "변환"}, {"label": "값"},
            {"label": "café"}, {"label": "API를"}, {"label": "API"}]});
        for (text, want) in [
            ("let x = 변", vec!["변수", "변환"]),
            ("let x = 변수", vec!["변수"]),
            ("x.caf", vec!["café"]),
            ("x.CAFÉ", vec!["café"]),
            ("x API를", vec!["API를"]),
            ("x 값", vec!["값"]),
        ] {
            let (ws, mut c) = insert_at_end(text);
            c.completion_req = Some(1);
            c.completion_doc = Some(ws.focused_buffer());
            let ins = LspCoordinator::insert_doc(&ws);
            let (cur, bytes) = (text.len(), text.as_bytes());
            c.ingest_completion(1, Freshness::Current, reply.clone().into(), cur, bytes, ins);
            let shown: Vec<_> = c
                .completion
                .as_ref()
                .map(|m| m.labels())
                .unwrap_or_default();
            assert_eq!(shown, want, "{text:?}");
        }
    }

    /// #2362: a key typed over a complete list filters it here, sending nothing (a Backspace brings the
    /// items back from the reply); over an incomplete list it asks the server again, with `triggerKind` 3
    /// (`TriggerForIncompleteCompletions`), as nvim's `vim.lsp.completion` does.
    #[cfg(unix)]
    #[test]
    fn a_complete_list_filters_here_and_an_incomplete_one_asks_again() {
        use crate::app::dispatch::Files;
        use crate::app::lsp_coordinator::tests::{fake_server, inside, opened_file};
        let dir = crate::TestDir::new("lsp-2362-refilter");
        let log = dir.join("in.log");
        let (mut ws, mut c) = insert_at_end("let wi");
        let doc = ws.focused_buffer();
        let mut files = Files::new();
        opened_file(&mut files, doc, "/nonexistent-ruse-exit/a.rs");
        inside(&mut c, doc, &files);
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        // The server records its input and keeps its stdout open.
        let script = crate::FakeServer::logging(log.display()).idle();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        // It answers no `initialize`: take it as ready so the request goes at once (#2366).
        c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        let reply = |incomplete: bool| {
            json!({"isIncomplete": incomplete, "items": [{"label": "width"}, {"label": "window"},
                {"label": "wibble"}, {"label": "fold"}]})
        };
        let ingest = |c: &mut LspCoordinator, ws: &Workspace, rid: i64, incomplete: bool| {
            c.completion_req = Some(rid);
            c.completion_doc = Some(ws.focused_buffer());
            let snap = ws.focused().doc.snapshot();
            let (cur, ins) = (ws.focused().view.cursor().0, LspCoordinator::insert_doc(ws));
            let r = reply(incomplete).into();
            c.ingest_completion(rid, Freshness::Current, r, cur, snap.bytes(), ins);
        };
        // A key typed over the menu, as the session runs it: the pum sees it, the editor types it, and
        // the next pass refilters.
        let mut key = |c: &mut LspCoordinator, ws: &mut Workspace, code: KeyCode| {
            assert!(!c.on_completion_key(
                KeyEvent::from(code),
                ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut rec
            ));
            // Then the key the pum let go reaches nvim's `InsertCharPre` (autotrigger off).
            c.note_typed_key(KeyEvent::from(code), ws, &files, false, true);
            let at = ws.focused().view.cursor().0;
            let edit = match code {
                KeyCode::Char(ch) => (BytePos(at), BytePos(at), ch.to_string()),
                _ => (BytePos(at - 1), BytePos(at), String::new()),
            };
            let end = edit.0 .0 + edit.2.len();
            assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
                ws,
                &mut rec,
                vec![edit]
            ));
            ws.place_focused_cursor(BytePos(end));
            assert!(std::mem::take(&mut c.refilter), "the key live-filters");
            let snap = ws.focused().doc.snapshot();
            let rev = ws.focused().doc.revision();
            c.refilter_completion(ws, &files, snap.bytes(), rev);
        };
        let labels = |c: &LspCoordinator| c.completion.as_ref().map(|m| m.labels().join(" "));
        let completions = |c: &LspCoordinator| {
            c.pending
                .values()
                .filter(|p| matches!(p.kind, LspKind::Completion))
                .count()
        };

        ingest(&mut c, &ws, 1, false);
        assert_eq!(labels(&c).as_deref(), Some("width window wibble"));
        key(&mut c, &mut ws, KeyCode::Char('d'));
        assert_eq!(labels(&c).as_deref(), Some("width"), "filtered here");
        key(&mut c, &mut ws, KeyCode::Backspace);
        assert_eq!(labels(&c).as_deref(), Some("width window wibble"));
        assert_eq!(completions(&c), 0, "a complete list asks nothing");
        assert_eq!(c.completion_req, Some(1));

        ingest(&mut c, &ws, 1, true);
        key(&mut c, &mut ws, KeyCode::Char('n'));
        assert_eq!(completions(&c), 1, "an incomplete list asks again");
        let rid = c.completion_req.expect("the re-request is the latest");
        assert_ne!(rid, 1);
        // The server read it: a completion request with `triggerKind` 3.
        let until = Instant::now() + crate::app::lsp_coordinator::HANG_GUARD;
        let context = loop {
            let bytes = std::fs::read(&log).unwrap_or_default();
            let mut cur = std::io::Cursor::new(bytes);
            let mut found = None;
            while let Ok(Some(v)) = crate::lsp::codec::read_frame(&mut cur) {
                if v["method"] == "textDocument/completion" {
                    found = Some(v["params"]["context"].clone());
                }
            }
            if let Some(f) = found {
                break f;
            }
            assert!(
                Instant::now() < until,
                "the request never reached the server"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(context, json!({"triggerKind": 3}));
    }

    /// #2459: while an incomplete list is asked for again, each key filters the menu here at once, as
    /// nvim v0.13.0's pum narrows before the reply; the reply then replaces it. A key that leaves no item
    /// hides the menu with its request still in flight (a Backspace shows the items again), and a key
    /// that is not a live filter ends it.
    #[cfg(unix)]
    #[test]
    fn an_incomplete_list_narrows_on_each_key_before_its_reply() {
        use crate::app::dispatch::Files;
        use crate::app::lsp_coordinator::tests::{fake_server, inside, opened_file};
        let (mut ws, mut c) = insert_at_end("let wi");
        let doc = ws.focused_buffer();
        let mut files = Files::new();
        opened_file(&mut files, doc, "/nonexistent-ruse-exit/a.rs");
        inside(&mut c, doc, &files);
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        fake_server(
            &mut c,
            &mut sched,
            &crate::FakeServer::new().idle(),
            doc,
            rev,
        );
        c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        let ingest = |c: &mut LspCoordinator, ws: &Workspace, reply: serde_json::Value| {
            let rid = c.completion_req.expect("a request in flight");
            let snap = ws.focused().doc.snapshot();
            let (cur, ins) = (ws.focused().view.cursor().0, LspCoordinator::insert_doc(ws));
            c.ingest_completion(
                rid,
                Freshness::Current,
                reply.into(),
                cur,
                snap.bytes(),
                ins,
            );
        };
        let mut key = |c: &mut LspCoordinator, ws: &mut Workspace, code: KeyCode| {
            assert!(!c.on_completion_key(
                KeyEvent::from(code),
                ws,
                crate::app::lsp_coordinator::Warns::for_test(),
                &mut status,
                &mut rec
            ));
            // Then the key the pum let go reaches nvim's `InsertCharPre` (autotrigger off).
            c.note_typed_key(KeyEvent::from(code), ws, &files, false, true);
            let at = ws.focused().view.cursor().0;
            let edit = match code {
                KeyCode::Char(ch) => (BytePos(at), BytePos(at), ch.to_string()),
                _ => (BytePos(at - 1), BytePos(at), String::new()),
            };
            let end = edit.0 .0 + edit.2.len();
            assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
                ws,
                &mut rec,
                vec![edit]
            ));
            ws.place_focused_cursor(BytePos(end));
            assert!(std::mem::take(&mut c.refilter), "the key live-filters");
            let snap = ws.focused().doc.snapshot();
            let rev = ws.focused().doc.revision();
            c.refilter_completion(ws, &files, snap.bytes(), rev);
        };
        let shown = |c: &LspCoordinator| {
            c.completion_view()
                .map(|(all, shown, ..)| {
                    let labels: Vec<&str> = shown.iter().map(|&k| all[k].label.as_str()).collect();
                    labels.join(" ")
                })
                .unwrap_or_default()
        };
        let asked = |c: &LspCoordinator| {
            let n = c
                .pending
                .values()
                .filter(|p| matches!(p.kind, LspKind::Completion))
                .count();
            (n, c.completion_req)
        };

        c.completion_req = Some(1);
        c.completion_doc = Some(doc);
        ingest(
            &mut c,
            &ws,
            json!({"isIncomplete": true, "items": [{"label": "width"}, {"label": "window"},
                {"label": "wibble"}, {"label": "fold"}]}),
        );
        assert_eq!(shown(&c), "width window wibble");
        key(&mut c, &mut ws, KeyCode::Char('n'));
        assert_eq!(shown(&c), "window", "narrowed before the reply");
        let (n, first) = asked(&c);
        assert!(n == 1 && first.is_some_and(|r| r != 1), "asked again");
        key(&mut c, &mut ws, KeyCode::Char('d'));
        assert_eq!(shown(&c), "window");
        let (n, second) = asked(&c);
        assert!(n == 1 && second != first, "the newer request supersedes");
        // No item left: hidden, its request still in flight; a Backspace shows the items again.
        key(&mut c, &mut ws, KeyCode::Char('z'));
        assert_eq!(shown(&c), "", "hidden");
        assert!(c.completion.is_some(), "still live");
        assert_eq!(asked(&c).0, 1, "asked again");
        key(&mut c, &mut ws, KeyCode::Backspace);
        assert_eq!(shown(&c), "window");
        // The reply replaces the menu.
        ingest(
            &mut c,
            &ws,
            json!({"isIncomplete": true, "items": [{"label": "windmill"}, {"label": "window"}]}),
        );
        assert_eq!(shown(&c), "windmill window", "the reply's items");
        // Hidden, a key that does not live-filter ends the menu and goes on as typed.
        key(&mut c, &mut ws, KeyCode::Char('q'));
        assert_eq!(shown(&c), "");
        let esc = KeyEvent::from(KeyCode::Esc);
        assert!(!c.on_completion_key(
            esc,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(c.completion.is_none() && c.completion_req.is_none());
    }

    /// A reply that replaces the open menu forgets the resolve in flight for the old menu's item, so its
    /// reply does not merge into the new menu's item at the same index.
    #[test]
    fn a_replacing_reply_forgets_the_old_menus_resolve() {
        let (ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        let list = crate::lsp::protocol::parse_completion_list(
            json!({"items": [{"label": "Hat", "data": 2}]}).into(),
        );
        c.open_completion(list, 2, b"Ha");
        assert_eq!(c.resolve_req, None);
        assert!(c.pending.is_empty(), "the old resolve is cancelled");
        let late = json!({"detail": "struct Hash"});
        c.ingest_resolve_at(7, Freshness::Current, 0, &late.into());
        let item = c.completion.as_ref().and_then(|m| m.item(0)).expect("Hat");
        assert_eq!((item.label.as_str(), item.detail.as_deref()), ("Hat", None));
    }

    /// An open pum on one resolvable (`data`) item `Hash`, whose resolve `rid` is in flight.
    fn resolvable(c: &mut LspCoordinator, ws: &Workspace, rid: i64) {
        let mut item = lsp_item("Hash");
        item.raw = json!({"label": "Hash", "data": 1}).into();
        c.completion = Some(CompletionMenu::new(vec![item]));
        c.completion_doc = Some(ws.focused_buffer());
        in_flight(c, ws, rid);
    }

    /// A resolve `rid` for pum item 0, sent at the buffer's current revision, awaiting its reply.
    fn in_flight(c: &mut LspCoordinator, ws: &Workspace, rid: i64) {
        c.resolve_req = Some(rid);
        let pending = Pending {
            kind: LspKind::Resolve(0),
            doc: ws.focused_buffer(),
            base: ws.focused().doc.revision(),
            seq: 1,
            deadline: None,
        };
        c.pending.insert(("rust".to_string(), rid), pending);
    }

    fn lsp_item(label: &str) -> crate::lsp::protocol::CompletionItem {
        crate::lsp::protocol::parse_completion(json!([{ "label": label }]).into())
            .pop()
            .expect("one item")
    }

    /// The focused buffer's text.
    fn text(ws: &Workspace) -> String {
        String::from_utf8(ws.focused().doc.bytes().to_vec()).expect("UTF-8")
    }

    /// #1018: `<CR>` on an item whose resolve is in flight waits for it: the buffer is untouched until
    /// the reply, then the word and the reply's `additionalTextEdits` (an auto-import) apply as one undo
    /// step. A wait that runs out accepts the item as it stands; one whose resolve fails or was never
    /// sent goes ahead at once.
    #[test]
    fn an_accept_waits_for_the_resolve_in_flight_and_applies_its_import() {
        let import = json!({"additionalTextEdits": [{"newText": "use x::Hash;\n",
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}}]});
        let enter = KeyEvent::from(KeyCode::Enter);
        let (mut recorded, mut status) = (Vec::new(), Status::default());

        // The reply comes within the wait.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        // Read before the key holds the accept, so `now` is before the wait runs out however late the
        // check below runs (#2297).
        let now = Instant::now();
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(c.accept_held(), "the accept waits");
        assert_eq!(text(&ws), "Ha", "nothing is inserted yet");
        assert!(!c.finish_held_accept(
            now,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        c.pending.clear(); // the reply took the request off the pending map
        c.ingest_resolve_at(7, Freshness::Current, 0, &import.clone().into());
        assert!(c.finish_held_accept(
            now,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "use x::Hash;\nHash");
        assert_eq!(ws.focused().view.cursor().0, "use x::Hash;\nHash".len());
        assert!(!c.accept_held() && c.completion.is_none());
        ws.apply(&ruse_core::Command::Undo);
        assert_eq!(text(&ws), "Ha", "the word and its import are one undo step");

        // The wait runs out: the item goes in as it stands.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        let late = Instant::now() + Duration::from_secs(60);
        assert!(c.finish_held_accept(
            late,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "Hash");

        // The resolve failed (its pending entry went): it is asked again at accept; one that cannot be
        // sent (the pass takes `pending_resolve` and sends nothing) lets the accept go ahead at once.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        c.pending.clear();
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(c.accept_held() && c.pending_resolve == Some(0));
        c.pending_resolve = None;
        assert!(c.finish_held_accept(
            Instant::now(),
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "Hash");

        // Insert mode left before the accept finishes (a goto or server edit ran first this pass).
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        ws.apply(&ruse_core::Command::EnterNormal);
        assert!(c.finish_held_accept(
            Instant::now(),
            true,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(
            text(&ws),
            "Ha",
            "left Insert meanwhile: the pum closes, nothing is accepted"
        );

        // A resolve about to be sent this pass (the selection just moved) is waited for too; a key that
        // arrives anyway (a headless run) finishes the accept first.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        c.pending.clear();
        c.pending_resolve = Some(0);
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(c.accept_held());
        assert!(c.finish_held_accept(
            Instant::now(),
            true,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "Hash");
    }

    /// #1018 (review): a key typed after the selected item's resolve went out moves the buffer past that
    /// resolve's revision, so its reply will not be taken; `<CR>` resolves it again at the revision the
    /// accept is held at, and the import of that reply lands with the word.
    #[test]
    fn an_accept_after_a_typed_key_resolves_again_and_keeps_the_import() {
        let import = json!({"additionalTextEdits": [{"newText": "use x::Hash;\n",
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}}]});
        let (mut ws, mut c) = insert_at_end("H");
        resolvable(&mut c, &ws, 7); // sent at R
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        let edit = vec![(BytePos(1), BytePos(1), "a".to_string())];
        assert!(crate::app::lsp_coordinator::apply_lsp_edits_for_test(
            &mut ws, &mut rec, edit
        )); // a key: R+1
        ws.place_focused_cursor(BytePos(2));
        let enter = KeyEvent::from(KeyCode::Enter);
        // Read before the key holds the accept, so `now` is before the wait runs out (#2297).
        let now = Instant::now();
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(c.accept_held());
        assert_eq!(c.pending_resolve, Some(0), "resolved again at R+1");
        // The pass sends it (at R+1); the old reply, at R, would be Behind and is superseded anyway.
        c.pending_resolve = None;
        c.pending.clear();
        in_flight(&mut c, &ws, 8);
        c.ingest_resolve_at(7, Freshness::Behind, 0, &import.clone().into());
        assert!(!c.finish_held_accept(
            now,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        c.pending.clear();
        c.ingest_resolve_at(8, Freshness::Current, 0, &import.clone().into());
        assert!(c.finish_held_accept(
            now,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "use x::Hash;\nHash");
    }

    /// #1018: a refilter reply that arrives while an accept waits is discarded, so the item accepted is
    /// the one selected at `<CR>`.
    #[test]
    fn a_refilter_reply_during_the_wait_is_discarded() {
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        c.completion_req = Some(3);
        c.completion_doc = Some(ws.focused_buffer());
        c.refilter = true; // a key typed just before `<CR>`, its refilter not sent yet
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        let enter = KeyEvent::from(KeyCode::Enter);
        assert!(c.on_completion_key(
            enter,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert!(!c.refilter, "no refilter is sent while the accept waits");
        let ins = LspCoordinator::insert_doc(&ws);
        let other = json!({"items": [{"label": "Hat"}]});
        c.ingest_completion(3, Freshness::Current, other.into(), 2, b"Ha", ins);
        let late = Instant::now() + Duration::from_secs(60);
        assert!(c.finish_held_accept(
            late,
            false,
            &mut ws,
            crate::app::lsp_coordinator::Warns::for_test(),
            &mut status,
            &mut rec
        ));
        assert_eq!(text(&ws), "Hash");
    }

    /// #785: snippet variables see the cursor line with the replaced prefix gone, its zero-based index,
    /// and the word at the cursor.
    #[test]
    fn snippet_line_drops_the_replaced_prefix() {
        let text = b"fn a() {}\n    let x = pri;\nend";
        assert_eq!(&text[22..25], b"pri");
        assert_eq!(
            snippet_line(text, 22, 25),
            ("    let x = ;".to_string(), 1, ";".to_string())
        );
        assert_eq!(
            snippet_line(b"ab cd", 0, 1),
            ("b cd".to_string(), 0, "b".to_string())
        );
        assert_eq!(snippet_line(b"", 0, 0), (String::new(), 0, String::new()));
    }

    /// `TM_CURRENT_WORD` is nvim's `<cword>`. Ground truth, nvim 0.13 (`nvim --clean --headless`, `setline`,
    /// `cursor(1, col)`, `expand('<cword>')`): `let x = ;`@9 gives `;`, `a = ;b`@5 `b`, `x ;; y`@3 `y`,
    /// `foo bar`@4 `bar`, `héllo wörld`@1 `héllo`, `  `@1 empty, `ab.cd`@3 `cd`, `API를 x`@1 `API`.
    #[test]
    fn cword_matches_nvim() {
        for (line, col, want) in [
            ("let x = ;", 8, ";"),
            ("a = ;b", 4, "b"),
            ("x ;; y", 2, "y"),
            ("foo bar", 3, "bar"),
            ("héllo wörld", 0, "héllo"),
            ("  ", 0, ""),
            ("ab.cd", 2, "cd"),
            ("foo_bar", 4, "foo_bar"),
            ("wörld", 3, "wörld"),
            // #2494, nvim 0.13 `expand('<cword>')`: Vim's classes cut "API를" into "API" and "를".
            ("API를 x", 0, "API"),
            ("API를 x", 3, "를"),
            ("漢字abc x", 0, "漢字"),
            ("foo.", 4, ""),
        ] {
            assert_eq!(cword(line, col), want, "{line:?} @{col}");
        }
    }
}
