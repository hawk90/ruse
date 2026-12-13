//! Completion (F-014): the `<C-x><C-o>` omni trigger and its request, the reply ingest under the
//! live-filter contract (latest request id + revision + Insert-mode buffer), `completionItem/resolve`
//! merges, the pum's key handling and accept, and the pum view the renderer reads.

use crossterm::event::{KeyCode, KeyEvent};
use ruse_core::{BytePos, DocumentId, ExCmd, Freshness, Mode, Revision, Workspace};
use serde_json::Value;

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
    /// gates which response is applied). Shared by the `<C-x><C-o>` trigger and the live-filter re-request.
    pub(super) fn request_completion(
        &mut self,
        ws: &Workspace,
        files: &Files,
        snapshot: &[u8],
        revision: Revision,
    ) {
        if let Some((key_s, uri)) = self.request_target(ws, files) {
            let cur = ws.focused().view.cursor().0.min(snapshot.len());
            let (line, ch) = lsp::model::byte_to_lsp_pos(snapshot, cur);
            self.completion_req = self.send_at(
                key_s,
                "textDocument/completion",
                lsp::protocol::completion_params(&uri, line, ch),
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
    /// lists every item: live filtering Backspaced to the completion's start, #1998).
    pub(super) fn ingest_completion(
        &mut self,
        rid: i64,
        fresh: Freshness,
        result: Value,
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
        if prefix_len == 0 && self.completion.is_none() {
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
        result: &Value,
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
            let item = menu.items[menu.selected].clone();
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
            // The resolved `additionalTextEdits` (e.g. an auto-import), converted to byte edits against the
            // CURRENT bytes and combined with the main insert into ONE Lsp-origin transaction. Cross-file
            // edits (uri != focused) are dropped this slice. The caret is shifted by imports landing before it.
            // The main edit goes LAST: inserts at one position land in array order (#774), so an import at
            // the completed word's start lands before the word, as nvim's separate apply after the word
            // puts it (`lsp/completion.lua`), and the shift below (`e <= start`) counts it.
            let lines = lsp::model::LineStarts::new(&snap);
            let mut edits = Vec::new();
            let mut shift: isize = 0;
            for (uri, ledits) in &item.additional {
                if !uri.is_empty() {
                    continue; // additionalTextEdits target the completed (focused) doc; others deferred
                }
                for &((sl, sc), (el, ec), ref t) in ledits {
                    let s = lines.lsp_pos_to_byte(sl, sc);
                    let e = lines.lsp_pos_to_byte(el, ec);
                    if e <= start {
                        shift += t.len() as isize - (e as isize - s as isize);
                    }
                    edits.push((BytePos(s), BytePos(e), t.clone()));
                }
            }
            edits.push((BytePos(start), BytePos(cursor), text));
            if !apply_lsp_edits(ws, rec, edits) {
                status.give(Msg::coded(
                    Kind::Warning,
                    COMPLETION_REFUSED,
                    crate::codes::LSP_EDIT_REFUSED,
                ));
                return true;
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
        self.request_completion(ws, files, snapshot, revision);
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
    use super::{cword, snippet_line};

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
