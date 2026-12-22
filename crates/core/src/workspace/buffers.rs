//! The buffer list: add, focus, cycle, remove, name and reload buffers, and look them up by id.

use super::{BufferInfo, Lifecycle, Replace};
use crate::{
    BytePos, Document, DocumentId, DocumentMut, TransactionOrigin, View, ViewId, Workspace,
};

impl Workspace {
    /// The focused buffer, mutably for everything but its text — for a durable save to `mark_saved()` after
    /// writing to disk. A [`DocumentMut`], so no `Document` can be put in its place (INV-TXN, #2588).
    pub fn focused_doc_mut(&mut self) -> DocumentMut<'_> {
        let did = self.focused_buffer();
        DocumentMut::new(self.docs.get_mut(did).expect("focused doc live"))
    }

    /// Make `id` the alternate buffer (`None` clears it), as `:keepalt` restores it (#609).
    pub fn set_alternate(&mut self, id: Option<DocumentId>) {
        self.alt = id;
    }

    /// Name (or rename) buffer `id`; a retired id is ignored (`:cd` renames every buffer, #610).
    pub fn set_buffer_name(&mut self, id: DocumentId, name: impl Into<String>) {
        if !self.doc_is_live(id) {
            return;
        }
        let name = name.into();
        match self.names.get_mut(id) {
            Some(n) => *n = name,
            None => self.names.insert(id, name),
        }
    }

    /// Remove the FOCUSED buffer's name (`:0file`, #610).
    pub fn clear_focused_buffer_name(&mut self) {
        self.names.remove(self.focused_buffer());
    }

    /// Whether a `DocumentId` still names a live buffer (for tests / retirement assertions).
    #[must_use]
    pub fn doc_is_live(&self, id: DocumentId) -> bool {
        self.document(id).is_some()
    }

    /// The live buffer the user calls number `n` (`:b N`, `:ls`), or `None` when no live buffer has that
    /// number: 0, a number never issued, or a retired buffer's (#870; Vim's E86). The only way to turn
    /// a typed number into a [`DocumentId`] (RFC-0040 R1, D-081).
    #[must_use]
    pub fn buffer(&self, n: u64) -> Option<DocumentId> {
        let id = DocumentId::from_number(n)?;
        self.docs.get(id).map(Document::id)
    }

    /// The document of buffer `id`, or `None` for a retired buffer. Read-only, so a frontend can observe an
    /// unfocused buffer (e.g. to journal its unsaved bytes) without focusing it.
    #[must_use]
    pub fn document(&self, id: DocumentId) -> Option<&Document> {
        self.docs.get(id)
    }

    /// The buffer `id`, mutably for everything but its text, or `None` if it is not live (an undo block or
    /// anchor owner that outlived a buffer switch). A [`DocumentMut`], so no `Document` can be put in its
    /// place (INV-TXN, #2588).
    pub fn document_mut(&mut self, id: DocumentId) -> Option<DocumentMut<'_>> {
        self.docs.get_mut(id).map(DocumentMut::new)
    }

    /// The `DocumentId` of the buffer the FOCUSED window currently shows.
    #[must_use]
    pub fn focused_buffer(&self) -> DocumentId {
        let vid = self.windows[self.focus].view;
        self.views.get(vid).expect("focused view live").doc()
    }

    /// The display name of buffer `id` (`None` for an unnamed/scratch buffer, or a retired one).
    #[must_use]
    pub fn buffer_name(&self, id: DocumentId) -> Option<&str> {
        self.names.get(id).map(String::as_str)
    }

    /// The alternate buffer (`#`), if one is set and still live.
    #[must_use]
    pub fn alternate(&self) -> Option<DocumentId> {
        self.alt.filter(|&id| self.doc_is_live(id))
    }

    /// Name (or rename) the FOCUSED buffer — the frontend calls this to label the initial buffer with its
    /// file path, and to name a buffer when it gains a file.
    pub fn set_focused_buffer_name(&mut self, name: impl Into<String>) {
        let id = self.focused_buffer();
        self.set_buffer_name(id, name);
    }

    /// Replace the focused buffer's contents with `bytes` (Vim `:e!` reload from disk past `'undoreload'`): a
    /// fresh, saved Document under the SAME id, so unsaved changes and undo history are discarded. The
    /// focused cursor keeps its line and column, clamped into the new text (nvim's `do_ecmd` under
    /// `'nostartofline'`, #2187). Splits of this buffer see the new content (shared Document). Recorded as
    /// [`Lifecycle::Replaced`] with [`Replace::Reload`].
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: `:e!` past 'undoreload' replaces the text (a sanctioned whole-text re-read, INV-BUFFER-KIND, D-081)"
    )]
    pub fn reload_focused(&mut self, bytes: impl Into<Vec<u8>>) {
        let place = self.focused_place();
        let id = self.focused_buffer();
        // The focused buffer is live (`assert_invariants`: every window shows a live buffer).
        let prev = self.docs.take(id).expect("the focused buffer is live");
        let modifiable = prev.is_modifiable();
        // Its anchors are retired with the old text: an old id never resolves to a new anchor (#2074).
        // A re-read from the file (INV-ORIGIN, #2476).
        let mut doc = Document::replacing(prev, bytes, TransactionOrigin::Reload);
        doc.set_undo_limits(self.undo_limits);
        doc.mark_saved();
        doc.set_modifiable(modifiable);
        // Every other view of the buffer keeps its place, clamped into the new text (#686, #687).
        for v in self.views.values_mut().filter(|v| v.doc() == id) {
            let c = crate::motion::snap(doc.bytes(), v.cursor().0);
            v.set_cursor(BytePos(c));
            v.snap_offsets(doc.bytes());
        }
        self.docs.put(id, doc);
        self.lifecycle.push(Lifecycle::Replaced {
            doc: id,
            reason: Replace::Reload,
        });
        self.restore_focused_place(place);
    }

    /// [`Workspace::reload_focused`] under `'undoreload'` (#2187): the re-read is ONE undo step that `u`
    /// takes back, as nvim saves the buffer for undo before it reads (the frontend decides when, from the
    /// line count). The undo history stays, the result is marked saved, and every anchor is retired as on a
    /// replace (D-081). Recorded as [`Lifecycle::Replaced`] with [`Replace::Reload`], like the replace, so
    /// the frontend drops the shown windows' folds the same way. Returns whether a step was recorded.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: `:e!` under 'undoreload' re-reads inside `with_tracked` (a sanctioned re-read, D-081)"
    )]
    pub fn reload_focused_undoable(&mut self, bytes: impl Into<Vec<u8>>) -> bool {
        let place = self.focused_place();
        let id = self.focused_buffer();
        let cursor = self.focused().view.cursor();
        let bytes = bytes.into();
        let ok =
            self.with_focused(|st| st.with_tracked(|d, t| d.reread_undoable(bytes, cursor, t)));
        if let Some(doc) = self.docs.get(id) {
            for v in self.views.values_mut().filter(|v| v.doc() == id) {
                let c = crate::motion::snap(doc.bytes(), v.cursor().0);
                v.set_cursor(BytePos(c));
                v.snap_offsets(doc.bytes());
            }
        }
        self.lifecycle.push(Lifecycle::Replaced {
            doc: id,
            reason: Replace::Reload,
        });
        self.restore_focused_place(place);
        ok
    }

    /// The focused cursor's 0-based line and byte column.
    fn focused_place(&self) -> (usize, usize) {
        let st = self.focused();
        let at = st.view.cursor();
        let line = st.doc.line_of(at);
        (line, at.0 - st.doc.nth_line_start(line).0)
    }

    /// Put the focused cursor at `(line, col)`, clamped into the text: past the last line onto it, past the
    /// line's last char onto that char (Normal mode), as nvim's `check_cursor` after a re-read.
    fn restore_focused_place(&mut self, (line, col): (usize, usize)) {
        let doc = self
            .docs
            .get(self.focused_buffer())
            .expect("focused doc live");
        let b = doc.bytes();
        let line = line.min(line_count(b).saturating_sub(1));
        let start = doc.nth_line_start(line).0;
        let end = b[start..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(b.len(), |i| start + i);
        let pos = (start + col).min(end.saturating_sub(1).max(start));
        let pos = BytePos(crate::motion::snap(b, pos));
        self.place_focused_cursor(pos);
    }

    /// Replace buffer `id`'s text with `bytes` as a snapshot of what it shows, not an edit: a fresh saved
    /// Document under the SAME id, with no undo history and its `'modifiable'` kept (a terminal's lines in
    /// Terminal-Normal, #1007). Every view of it keeps its cursor's line and column, clamped into the new
    /// text; with `follow_end`, a view whose cursor was on the last line moves to the new last line, as
    /// nvim's terminal buffer follows new output. `dropped` lines left the top of the text since the old
    /// one (a full scrollback, #1847): every other view's cursor and top line move up by as many, so the
    /// cursor stays on its text, or on the first line once its text is gone, as in nvim. Returns whether
    /// `id` is live; a replace is recorded as [`Lifecycle::Replaced`] with [`Replace::Snapshot`].
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: a terminal snapshot replaces the text (a sanctioned whole-text re-read, INV-BUFFER-KIND, D-081)"
    )]
    pub fn replace_snapshot(
        &mut self,
        id: DocumentId,
        bytes: Vec<u8>,
        follow_end: bool,
        dropped: usize,
    ) -> bool {
        if !self.doc_is_live(id) {
            return false;
        }
        let old = self.docs.take(id).expect("live doc");
        // Each view's cursor line and column in the old text, read before the old Document is consumed.
        let old_b = old.bytes();
        let old_last = line_count(old_b).saturating_sub(1);
        let places: Vec<(usize, usize)> = self
            .views
            .values()
            .filter(|v| v.doc() == id)
            .map(|v| {
                let at = v.cursor().0.min(old_b.len());
                let line = old.line_of(BytePos(at));
                (line, at - old.nth_line_start(line).0)
            })
            .collect();
        let modifiable = old.is_modifiable();
        // Its anchors are retired with the old text: an old id never resolves to a new anchor (#2074).
        // A re-read of what the terminal shows, from its screen (INV-ORIGIN, #2476).
        let mut doc = Document::replacing(old, bytes, TransactionOrigin::Reload);
        doc.set_undo_limits(self.undo_limits);
        doc.mark_saved();
        doc.set_modifiable(modifiable);
        let new_b = doc.bytes();
        let new_last = line_count(new_b).saturating_sub(1);
        let views = self.views.values_mut().filter(|v| v.doc() == id);
        for (v, (line, col)) in views.zip(places) {
            let line = if follow_end && line == old_last {
                new_last
            } else {
                v.set_top(v.top().saturating_sub(dropped));
                line.saturating_sub(dropped).min(new_last)
            };
            let start = if new_b.is_empty() {
                0
            } else {
                doc.nth_line_start(line).0
            };
            let end = new_b[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(new_b.len(), |i| start + i);
            // On the line's text, the last char at most (Normal mode); an empty line keeps its start.
            let pos = (start + col).min(end.saturating_sub(1).max(start));
            v.set_cursor(BytePos(crate::motion::snap(new_b, pos)));
            v.snap_offsets(new_b);
        }
        self.docs.put(id, doc);
        self.lifecycle.push(Lifecycle::Replaced {
            doc: id,
            reason: Replace::Snapshot,
        });
        true
    }

    /// Re-read buffer `id` from its file's new `bytes` as ONE undoable change (nvim's `'autoread'` reload,
    /// which `u` takes back while the file is under `'undoreload'`), then mark it saved. Every view of it
    /// keeps its place, clamped into the new text. `'nomodifiable'` does not stop a reload. Returns whether
    /// the text changed.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: an 'autoread' reload re-reads inside `with_tracked`, or with no view to carry (a sanctioned re-read, D-081)"
    )]
    pub fn reload_undoable(&mut self, id: DocumentId, bytes: Vec<u8>) -> bool {
        let Some(doc) = self.document(id) else {
            return false;
        };
        if doc.bytes() == bytes.as_slice() {
            if let Some(d) = self.docs.get_mut(id) {
                d.mark_saved();
            }
            return false;
        }
        let ok = if id == self.focused_buffer() {
            self.with_focused(|st| st.with_tracked(|d, t| d.reload_tracked(bytes, t)))
        } else {
            match self.docs.get_mut(id) {
                Some(d) => d.reload_tracked(bytes, &mut []),
                None => false,
            }
        };
        if let Some(doc) = self.docs.get(id) {
            for v in self.views.values_mut().filter(|v| v.doc() == id) {
                let c = crate::motion::snap(doc.bytes(), v.cursor().0);
                v.set_cursor(BytePos(c));
                v.snap_offsets(doc.bytes());
            }
        }
        ok
    }

    /// Add a new buffer over `bytes` with optional display `name`, plus a fresh View onto it (not shown
    /// in any window yet). Appends to the buffer list and returns the new buffer's id. `focus_buffer`
    /// brings it into the focused window.
    pub fn add_buffer(&mut self, bytes: impl Into<Vec<u8>>, name: Option<String>) -> DocumentId {
        self.add_buffer_of(crate::BufferKind::Normal, bytes, name)
    }

    /// [`Workspace::add_buffer`] for a buffer of kind `kind` (a terminal's, RFC-0040 R4).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TXN: a new buffer's document under a fresh id; nothing is replaced"
    )]
    pub fn add_buffer_of(
        &mut self,
        kind: crate::BufferKind,
        bytes: impl Into<Vec<u8>>,
        name: Option<String>,
    ) -> DocumentId {
        // Ids only grow, so a new id is past every live one (stability §1: a duplicate DocumentId is an
        // invariant violation, not an error; `assert_invariants` checks the order).
        let id = self.last_doc.next();
        self.last_doc = id;
        let mut doc = Document::new(id, bytes);
        doc.set_kind(kind);
        doc.set_undo_limits(self.undo_limits);
        doc.mark_saved();
        // A buffer made during an input is stamped with it, and recorded for the log as the others are
        // (RFC-0040 R6).
        doc.set_cause(self.cause);
        doc.record_change_meta(self.record_meta && kind != crate::BufferKind::Terminal);
        self.docs.insert(id, doc);
        if let Some(name) = name {
            self.names.insert(id, name);
        }
        self.push_view(id);
        self.buffer_order.push(id);
        id
    }

    /// A [`ViewId`] naming buffer `id` that is safe to install in window `win`: a live view for the
    /// buffer that no OTHER window shows (a resident/hidden view, whose cursor is preserved), or a fresh
    /// one if every existing view for the buffer is already on screen (so two windows never share a View).
    fn view_for_buffer(&mut self, win: usize, id: DocumentId) -> ViewId {
        let shown_elsewhere = |ws: &Self, vid: ViewId| {
            ws.windows
                .iter()
                .enumerate()
                .any(|(i, w)| i != win && w.view == vid)
        };
        let reusable = self
            .views
            .iter()
            .find(|&(vid, view)| view.doc() == id && !shown_elsewhere(self, vid))
            .map(|(vid, _)| vid);
        reusable.unwrap_or_else(|| {
            // A buffer new to this window keeps the window's display options (nvim's window-local
            // options stay with the window across `:edit` / `:buffer`).
            let opts = self.pane(win).view.window_options().clone();
            let vid = self.push_view(id);
            if let Some(v) = self.views.get_mut(vid) {
                v.set_window_options(opts);
            }
            vid
        })
    }

    /// Show buffer `id` in the FOCUSED window (Vim `:buffer`). Records the buffer being left as the
    /// alternate (`#`). No-op (returns `true`) if it is already focused; `false` if `id` is not a live
    /// buffer. The previously shown view stays in the arena, so returning to a buffer restores its cursor.
    pub fn focus_buffer(&mut self, id: DocumentId) -> bool {
        if !self.doc_is_live(id) {
            return false;
        }
        let current = self.focused_buffer();
        if current == id {
            return true;
        }
        self.alt = Some(current);
        let vid = self.view_for_buffer(self.focus, id);
        self.windows[self.focus].view = vid;
        true
    }

    /// The buffer list in `:ls` order, each with its display name and status flags (current/alt/modified).
    #[must_use]
    pub fn buffers(&self) -> Vec<BufferInfo> {
        let current = self.focused_buffer();
        let alt = self.alternate();
        self.buffer_order
            .iter()
            .filter(|&&id| self.doc_is_live(id))
            .map(|&id| BufferInfo {
                id,
                name: self
                    .buffer_name(id)
                    .map_or_else(|| "[No Name]".to_string(), str::to_string),
                current: id == current,
                alt: Some(id) == alt,
                modified: self.docs.get(id).is_some_and(Document::is_modified),
            })
            .collect()
    }

    /// The 1-based line of the cursor in buffer `id`, as `:ls` gives it (`line 3`): the focused window's
    /// when it shows the buffer, else the view a window last left in it; 0 when no window has shown it.
    /// Read-only (RFC-0027 §3).
    #[must_use]
    pub fn buffer_cursor_line(&self, id: DocumentId) -> usize {
        let Some(doc) = self.document(id) else {
            return 0;
        };
        let focused = self.focused();
        let view = if focused.view.doc() == id {
            Some(focused.view)
        } else {
            self.views.values().find(|v| v.doc() == id)
        };
        view.map_or(0, |v| crate::pos::line_of(doc.bytes(), v.cursor()) + 1)
    }

    /// Switch the focused window to the next (`:bnext`) or previous (`:bprevious`) live buffer in `:ls`
    /// order, wrapping. No-op with a single buffer. `forward` selects the direction.
    pub fn cycle_buffer(&mut self, forward: bool) {
        let live: Vec<DocumentId> = self
            .buffer_order
            .iter()
            .copied()
            .filter(|&id| self.doc_is_live(id))
            .collect();
        if live.len() <= 1 {
            return;
        }
        let current = self.focused_buffer();
        let Some(pos) = live.iter().position(|&id| id == current) else {
            return;
        };
        let n = live.len();
        let next = if forward {
            (pos + 1) % n
        } else {
            (pos + n - 1) % n
        };
        self.focus_buffer(live[next]);
    }

    /// Delete buffer `id` from the buffer list (Vim `:bd`): retire its Document + Views (recorded as
    /// [`Lifecycle`] events) and repoint every window showing it to a replacement buffer (the alternate if live, else the next buffer in `:ls`
    /// order, else a fresh scratch when it was the last buffer). Returns `false` if `id` is not live. The
    /// caller enforces the unsaved-changes guard (E89) — this is the unconditional removal.
    pub fn remove_buffer(&mut self, id: DocumentId) -> bool {
        if !self.doc_is_live(id) {
            return false;
        }
        // Pick the replacement: the alternate (`#`) if usable, else the next live buffer after `id` in
        // `:ls` order (wrapping), else a brand-new scratch (deleting the last buffer never leaves zero).
        let replacement = self
            .alt
            .filter(|&a| a != id && self.doc_is_live(a))
            .or_else(|| {
                let p = self.buffer_order.iter().position(|&b| b == id)?;
                self.buffer_order
                    .iter()
                    .cycle()
                    .skip(p + 1)
                    .take(self.buffer_order.len())
                    .copied()
                    .find(|&b| b != id && self.doc_is_live(b))
            })
            .unwrap_or_else(|| self.add_buffer(Vec::new(), None));

        // Repoint every window showing `id` to the replacement: its hidden View when it has one, as
        // `focus_buffer` does, so a `:bd` leaves no View behind (RFC-0040 P16, RFC-0037's C2).
        for i in 0..self.windows.len() {
            let vid = self.windows[i].view;
            if self.views.get(vid).map(View::doc) == Some(id) {
                let nv = self.view_for_buffer(i, replacement);
                self.windows[i].view = nv;
            }
        }
        // Retire every View that named `id`, then the buffer itself.
        let dead: Vec<ViewId> = self
            .views
            .iter()
            .filter(|(_, v)| v.doc() == id)
            .map(|(vid, _)| vid)
            .collect();
        for v in dead {
            self.retire_view(v);
        }
        self.lifecycle.push(Lifecycle::BufferWiped(id));
        if let Some(mut doc) = self.docs.remove(id) {
            // Its changes since the last drain still reach the log (RFC-0040 R6).
            if doc.is_recording_change_meta() {
                let mut metas = Vec::new();
                let dropped = doc.drain_change_meta(&mut metas);
                if !metas.is_empty() || dropped > 0 {
                    self.wiped_meta.push((id, metas, dropped));
                }
            }
        }
        self.names.remove(id);
        self.buffer_order.retain(|&b| b != id);
        if self.alt == Some(id) {
            self.alt = None;
        }
        true
    }
}

/// How many lines `bytes` holds, Vim's way: a final `\n` ends the last line rather than opening one.
fn line_count(bytes: &[u8]) -> usize {
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    if bytes.last().is_none_or(|&b| b != b'\n') {
        newlines + 1
    } else {
        newlines
    }
}
