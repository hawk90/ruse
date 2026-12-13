//! Completion (F-014): the `<C-x><C-o>` omni trigger and its request, the reply ingest under the
//! live-filter contract (latest request id + revision + Insert-mode buffer), `completionItem/resolve`
//! merges, the pum's key handling and accept, and the pum view the renderer reads. #1018: a typed server
//! trigger character requests completion (`lsp.completion.autotrigger`), and an accept waits a bounded
//! time for the selected item's resolve in flight, so its `additionalTextEdits` apply with it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ruse_core::{BytePos, DocumentId, ExCmd, Freshness, Mode, Revision, Workspace};

use super::{apply_lsp_edits, LspCoordinator, LspKind, Record};
use crate::app::dispatch::{is_ctrl, Files};
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp;

/// Status shown when the batch apply refuses an accepted item's edits whole (#774), with code
/// `lsp.edit_refused`.
const COMPLETION_REFUSED: &str =
    "completion refused: its edits could not be applied (overlapping, out of range or too large)";

/// The open completion popup menu (pum): the parsed candidates and the highlighted index (F-014 #5). The
/// typed prefix an accepted item replaces is recomputed at accept time, not stored (#1932).
pub(super) struct CompletionMenu {
    pub(super) items: Vec<lsp::protocol::CompletionItem>,
    pub(super) selected: usize,
    /// The first item the popup showed (nvim's `pum_first`): the renderer keeps the window there while
    /// the selection moves inside it, and writes back the one it shows (#2059).
    pub(super) top: std::cell::Cell<usize>,
}

/// How long an accept waits for the selected item's `completionItem/resolve` in flight (#1018). The keys
/// typed meanwhile are held, not lost, and go in after the accept. nvim does not wait: it resolves at
/// accept and applies the reply's edits whenever it comes, after any keys typed since.
const RESOLVE_WAIT: Duration = Duration::from_millis(500);

/// [`RESOLVE_WAIT`]. A debug build reads `RUSE_DEBUG_RESOLVE_WAIT_MS` instead when it is set, so an
/// end-to-end test holds the accept on its server's reply free of how loaded the machine is. Not in a
/// release build.
fn resolve_wait() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("RUSE_DEBUG_RESOLVE_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    RESOLVE_WAIT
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
    /// Open the pum on `items` as a completion reply would (a test has no server).
    #[cfg(test)]
    pub(crate) fn offer_for_test(&mut self, items: Vec<lsp::protocol::CompletionItem>) {
        self.completion = Some(CompletionMenu {
            items,
            selected: 0,
            top: std::cell::Cell::new(0),
        });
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
        trigger: Option<&str>,
    ) {
        if let Some((key_s, uri)) = self.request_target(ws, files) {
            let cur = ws.focused().view.cursor().0.min(snapshot.len());
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cur);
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
        let live = self.completion_req.is_some() || self.completion.is_some();
        if live && insert_doc != self.completion_doc {
            self.close_completion();
        }
    }

    /// Apply a completion response — the pure core of the live-filter contract, unit-tested without a client.
    /// DISCARDS the response unless it is the LATEST request (`rid == completion_req`) AND the freshness rule
    /// takes it (`Exact`: `fresh` is `Current`, the buffer has not moved since, D-080), and closes it unless
    /// `insert_doc` (the focused buffer, when it is in Insert mode) is the buffer the request was sent for
    /// (#1921). Recomputes the typed identifier prefix from the CURRENT cursor,
    /// filters items by it, and refreshes the pum — preserving the selected item by label when it survives.
    /// No surviving items closes the pum; an empty prefix closes it only at the trigger (with the pum open it
    /// lists every item: live filtering Backspaced to the completion's start, #1998), unless it follows
    /// one of the server's trigger characters (`foo.`), where every item is listed as nvim does (#1018).
    pub(super) fn ingest_completion(
        &mut self,
        rid: i64,
        fresh: Freshness,
        result: lsp::Opaque,
        cur: usize,
        snapshot: &[u8],
        insert_doc: Option<DocumentId>,
    ) {
        // Defensive: a superseded or dismissed completion was cancelled and forgotten (#1021).
        if Some(rid) != self.completion_req {
            self.drop_reply(LspKind::Completion, fresh, "superseded");
            return; // stale: a newer request is in flight
        }
        if !self.admit(LspKind::Completion, fresh) {
            return; // stale: the buffer moved since this request
        }
        if insert_doc != self.completion_doc {
            self.close_completion(); // Insert mode was left, or another buffer is focused
            return;
        }
        let prefix_len = identifier_prefix_len(snapshot, cur);
        let after_trigger = || {
            let before = &snapshot[..cur.min(snapshot.len())];
            self.auto
                .triggers
                .iter()
                .any(|t| before.ends_with(t.as_bytes()))
        };
        if prefix_len == 0 && self.completion.is_none() && !after_trigger() {
            // An empty prefix at the trigger: close rather than list the whole world. With the pum open it
            // means live-filtering Backspaced to the completion's start, where the menu stays (#1998).
            self.completion_req = None;
            return;
        }
        let prefix =
            String::from_utf8_lossy(&snapshot[cur.saturating_sub(prefix_len)..cur]).to_lowercase();
        let items: Vec<_> = lsp::protocol::parse_completion(result)
            .into_iter()
            .filter(|it| it.label.to_lowercase().starts_with(&prefix))
            .collect();
        if items.is_empty() {
            self.completion = None;
            self.completion_req = None;
            return;
        }
        // Preserve the current selection by label when it survives the refilter; else reset to the top.
        let keep = self
            .completion
            .as_ref()
            .and_then(|m| m.items.get(m.selected))
            .map(|it| it.label.clone());
        let selected = keep
            .and_then(|lbl| items.iter().position(|it| it.label == lbl))
            .unwrap_or(0);
        // A refilter keeps the window where it was; the renderer clamps it to the new list.
        let top = self.completion.as_ref().map_or(0, |m| m.top.get());
        self.completion = Some(CompletionMenu {
            items,
            selected,
            top: std::cell::Cell::new(top),
        });
        self.pending_resolve = Some(selected); // lazily resolve the shown selection
    }

    /// Merge a `completionItem/resolve` response into the pum item at `idx` — discarded unless it is the
    /// latest resolve request (`resolve_req` id), the freshness rule takes it (`Exact`: `fresh` is `Current`)
    /// and the pum + index are still valid.
    pub(super) fn ingest_resolve(
        &mut self,
        rid: i64,
        fresh: Freshness,
        idx: usize,
        result: &lsp::Opaque,
    ) {
        // Defensive: a superseded or dismissed resolve was cancelled and forgotten (#1021).
        if Some(rid) != self.resolve_req {
            self.drop_reply(LspKind::Resolve(idx), fresh, "superseded");
            return; // stale: superseded
        }
        if !self.admit(LspKind::Resolve(idx), fresh) {
            return; // stale: the buffer moved since the request
        }
        if let Some(item) = self.completion.as_mut().and_then(|m| m.items.get_mut(idx)) {
            lsp::protocol::apply_resolve(item, result);
        }
    }

    /// Close the completion pum AND clear the latest-request id, so a completion response arriving after the
    /// close is discarded (its id no longer matches `completion_req`). The completion and resolve requests
    /// still in flight are cancelled (`$/cancelRequest`, #1021), as nvim's `Context:reset` cancels them when
    /// the menu is dismissed or Insert mode is left.
    pub(super) fn close_completion(&mut self) {
        self.cancel_kind(LspKind::Completion, "dismissed");
        self.cancel_kind(LspKind::Resolve(0), "dismissed");
        self.completion = None;
        self.completion_req = None;
        self.completion_doc = None;
        self.resolve_req = None;
        self.pending_resolve = None;
        self.auto.held = None;
    }

    /// The completion pum owns the keystream while open: `<C-n>`/`↓` and `<C-p>`/`↑` move (wrapping),
    /// `<CR>`/`<Tab>` accept (replace the typed prefix, stay in Insert), `<Esc>` closes; an identifier char
    /// or a Backspace at or after the completion's start live-filters (#1998); any OTHER key, and a
    /// Backspace that would go before the start, closes the menu and returns `false` so the keypress still
    /// types. Returns whether the key was consumed.
    pub(crate) fn on_completion_key(
        &mut self,
        key: KeyEvent,
        ws: &mut Workspace,
        status: &mut Status,
        rec: Record<'_>,
    ) -> bool {
        let Some(menu) = self.completion.as_mut() else {
            return false;
        };
        let n = menu.items.len().max(1);
        if is_ctrl(key, 'n') || key.code == KeyCode::Down {
            menu.selected = (menu.selected + 1) % n;
            self.pending_resolve = Some(menu.selected);
            return true;
        }
        if is_ctrl(key, 'p') || key.code == KeyCode::Up {
            menu.selected = (menu.selected + n - 1) % n;
            self.pending_resolve = Some(menu.selected);
            return true;
        }
        if key.code == KeyCode::Esc {
            self.close_completion();
            return true;
        }
        if matches!(key.code, KeyCode::Enter | KeyCode::Tab) {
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
            self.accept_selected(ws, status, rec);
            return true;
        }
        // Live-filter: an identifier char or a Backspace that stays at or after the completion's start (the
        // start of the identifier before the cursor, which an accepted item replaces) edits the buffer AND
        // keeps the pum open — the edit falls through to be typed, and `refilter` triggers a fresh request
        // (at the new revision) in sync_and_poll. A Backspace with the cursor AT that start would go before
        // it: the items no longer have a word to replace, so the pum closes and the Backspace deletes as
        // typed (nvim ends completion there too; it also ends it on a Backspace into the text typed before
        // the trigger, where ruse keeps filtering — an intentional divergence, #1998). The identifier char is
        // ASCII, as `identifier_prefix_len` counts it, so the start stays `cursor - prefix` while the pum is open.
        let word_char =
            matches!(key.code, KeyCode::Char(c) if c.is_ascii_alphanumeric() || c == '_');
        let backspace = key.code == KeyCode::Backspace;
        if backspace {
            let snap = ws.focused().doc.snapshot();
            let cursor = ws.focused().view.cursor().0.min(snap.len());
            if identifier_prefix_len(snap.bytes(), cursor) == 0 {
                self.close_completion(); // Backspace before the start: end completion, then delete
                return false;
            }
        }
        if word_char || backspace {
            self.refilter = true;
            return false; // do NOT consume — let the key edit the buffer
        }
        self.close_completion(); // any other key (space, punctuation, …): dismiss, then type it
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
            .and_then(|m| m.items.get(idx))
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
        self.accept_selected(ws, status, rec);
        true
    }

    /// Accept the pum's selected item: replace the typed prefix with its text, apply its
    /// `additionalTextEdits` in the same undo step, and close the pum.
    fn accept_selected(&mut self, ws: &mut Workspace, status: &mut Status, rec: Record<'_>) {
        let Some(item) = self.completion.take().and_then(|mut m| {
            (m.selected < m.items.len()).then(|| m.items.swap_remove(m.selected))
        }) else {
            self.close_completion();
            return;
        };
        self.close_completion();
        // The replaced span is the identifier typed before the cursor NOW, recomputed from the current
        // bytes: keys typed since the last reply (live-filter) changed it (#1932). The run is ASCII, so
        // `start` is never inside a UTF-8 sequence.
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
        for &((sl, sc), (el, ec), ref t) in &item.additional {
            let s = lines.lsp_pos_to_byte(sl, sc);
            let e = lines.lsp_pos_to_byte(el, ec);
            if e <= start {
                shift += t.len() as isize - (e as isize - s as isize);
            }
            edits.push((BytePos(s), BytePos(e), t.clone()));
        }
        edits.push((BytePos(start), BytePos(cursor), text));
        if !apply_lsp_edits(ws, rec, edits) {
            status.give(Msg::coded(
                Kind::Warning,
                COMPLETION_REFUSED,
                crate::codes::LSP_EDIT_REFUSED,
            ));
            return;
        }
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
    }

    /// A key Insert mode typed that the pum did not take (#1018): with `enabled`
    /// (`lsp.completion.autotrigger`), in the Vim profile's Insert mode, one of the focused server's
    /// trigger characters arms a completion request, which the next pass sends once the character is in
    /// the buffer (`send_typed_trigger`).
    pub(crate) fn note_typed_key(
        &mut self,
        key: KeyEvent,
        ws: &Workspace,
        files: &Files,
        enabled: bool,
        emacs_profile: bool,
    ) {
        let KeyCode::Char(c) = key.code else {
            return;
        };
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !(enabled && plain && !emacs_profile && matches!(ws.focused().view.mode(), Mode::Insert))
        {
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
            self.request_completion(ws, files, snapshot, revision, Some(&t));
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
        self.request_completion(ws, files, snapshot, revision, None);
        if self.completion_req.is_some() {
            status.echo("completing…");
        }
        true
    }

    /// The completion pum view for the renderer: `(items, selected, the first item shown)`.
    pub(crate) fn completion_view(&self) -> Option<super::CompletionView<'_>> {
        self.completion
            .as_ref()
            .map(|m| (m.items.as_slice(), m.selected, &m.top))
    }
}

/// The byte length of the identifier run (`[A-Za-z0-9_]`) immediately before `cur` in `snapshot` — the
/// prefix a completion filters by and the accepted item replaces.
pub(super) fn identifier_prefix_len(snapshot: &[u8], cur: usize) -> usize {
    let cur = cur.min(snapshot.len());
    snapshot[..cur]
        .iter()
        .rev()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_')
        .count()
}

/// The cursor line a snippet's variables read once the typed prefix `start..cursor` is replaced: the line's
/// text without the prefix, its zero-based index, and the word at the cursor ([`cword`]).
fn snippet_line(snapshot: &[u8], start: usize, cursor: usize) -> (String, usize, String) {
    let line_start = snapshot[..start]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let line_end = snapshot[cursor..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(snapshot.len(), |i| cursor + i);
    let mut line = snapshot[line_start..start].to_vec();
    line.extend_from_slice(&snapshot[cursor..line_end]);
    let index = snapshot[..start].iter().filter(|&&b| b == b'\n').count();
    let line = String::from_utf8_lossy(&line).into_owned();
    let word = cword(&line, start - line_start);
    (line, index, word)
}

/// nvim's `<cword>` at byte `col` of `line`: the word (Unicode alphanumerics and `_`) under the cursor, else
/// the next word on the line, else the non-blank run under or after the cursor, else empty.
fn cword(line: &str, col: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let at = line
        .char_indices()
        .position(|(i, _)| i >= col)
        .unwrap_or(chars.len());
    let run = |is: fn(char) -> bool| -> Option<String> {
        let first = (at..chars.len()).find(|&k| is(chars[k]))?;
        let start = (0..first)
            .rev()
            .take_while(|&k| is(chars[k]))
            .last()
            .unwrap_or(first);
        let end = (first..chars.len())
            .find(|&k| !is(chars[k]))
            .unwrap_or(chars.len());
        Some(chars[start..end].iter().collect())
    };
    run(|c| c.is_alphanumeric() || c == '_')
        .or_else(|| run(|c| !c.is_whitespace()))
        .unwrap_or_default()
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
        let c = LspCoordinator::new(PathBuf::from("/"), true);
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
            let shown = c.completion.as_ref().map_or(0, |m| m.items.len());
            assert_eq!(shown, if open { 2 } else { 0 }, "{text:?} {triggers:?}");
        }
    }

    /// An open pum on one resolvable (`data`) item `Hash`, whose resolve `rid` is in flight.
    fn resolvable(c: &mut LspCoordinator, ws: &Workspace, rid: i64) {
        let mut item = lsp_item("Hash");
        item.raw = json!({"label": "Hash", "data": 1}).into();
        c.completion = Some(CompletionMenu {
            items: vec![item],
            selected: 0,
            top: std::cell::Cell::new(0),
        });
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
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        assert!(c.accept_held(), "the accept waits");
        assert_eq!(text(&ws), "Ha", "nothing is inserted yet");
        let now = Instant::now();
        assert!(!c.finish_held_accept(now, false, &mut ws, &mut status, &mut rec));
        c.pending.clear(); // the reply took the request off the pending map
        c.ingest_resolve(7, Freshness::Current, 0, &import.clone().into());
        assert!(c.finish_held_accept(now, false, &mut ws, &mut status, &mut rec));
        assert_eq!(text(&ws), "use x::Hash;\nHash");
        assert_eq!(ws.focused().view.cursor().0, "use x::Hash;\nHash".len());
        assert!(!c.accept_held() && c.completion.is_none());
        ws.apply(&ruse_core::Command::Undo);
        assert_eq!(text(&ws), "Ha", "the word and its import are one undo step");

        // The wait runs out: the item goes in as it stands.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        let late = Instant::now() + Duration::from_secs(60);
        assert!(c.finish_held_accept(late, false, &mut ws, &mut status, &mut rec));
        assert_eq!(text(&ws), "Hash");

        // The resolve failed (its pending entry went): it is asked again at accept; one that cannot be
        // sent (the pass takes `pending_resolve` and sends nothing) lets the accept go ahead at once.
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        c.pending.clear();
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        assert!(c.accept_held() && c.pending_resolve == Some(0));
        c.pending_resolve = None;
        assert!(c.finish_held_accept(Instant::now(), false, &mut ws, &mut status, &mut rec));
        assert_eq!(text(&ws), "Hash");

        // Insert mode left before the accept finishes (a goto or server edit ran first this pass).
        let (mut ws, mut c) = insert_at_end("Ha");
        resolvable(&mut c, &ws, 7);
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        ws.apply(&ruse_core::Command::EnterNormal);
        assert!(c.finish_held_accept(Instant::now(), true, &mut ws, &mut status, &mut rec));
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
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        assert!(c.accept_held());
        assert!(c.finish_held_accept(Instant::now(), true, &mut ws, &mut status, &mut rec));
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
        assert!(super::apply_lsp_edits(&mut ws, &mut rec, edit)); // a key: R+1
        ws.place_focused_cursor(BytePos(2));
        let enter = KeyEvent::from(KeyCode::Enter);
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        assert!(c.accept_held());
        assert_eq!(c.pending_resolve, Some(0), "resolved again at R+1");
        // The pass sends it (at R+1); the old reply, at R, would be Behind and is superseded anyway.
        c.pending_resolve = None;
        c.pending.clear();
        in_flight(&mut c, &ws, 8);
        c.ingest_resolve(7, Freshness::Behind, 0, &import.clone().into());
        let now = Instant::now();
        assert!(!c.finish_held_accept(now, false, &mut ws, &mut status, &mut rec));
        c.pending.clear();
        c.ingest_resolve(8, Freshness::Current, 0, &import.clone().into());
        assert!(c.finish_held_accept(now, false, &mut ws, &mut status, &mut rec));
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
        assert!(c.on_completion_key(enter, &mut ws, &mut status, &mut rec));
        assert!(!c.refilter, "no refilter is sent while the accept waits");
        let ins = LspCoordinator::insert_doc(&ws);
        let other = json!({"items": [{"label": "Hat"}]});
        c.ingest_completion(3, Freshness::Current, other.into(), 2, b"Ha", ins);
        let late = Instant::now() + Duration::from_secs(60);
        assert!(c.finish_held_accept(late, false, &mut ws, &mut status, &mut rec));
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
    /// `foo bar`@4 `bar`, `héllo wörld`@1 `héllo`, `  `@1 empty, `ab.cd`@3 `cd`.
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
        ] {
            assert_eq!(cword(line, col), want, "{line:?} @{col}");
        }
    }
}
