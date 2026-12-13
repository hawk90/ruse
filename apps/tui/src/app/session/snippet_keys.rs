//! The snippet session's keys and mode changes (#1017): `<Tab>`/`<S-Tab>` jump while a snippet is active,
//! a placeholder is selected in Select mode, and the session ends when it no longer holds. The state and
//! the jump rules are [`crate::app::snippet_session`]; this side runs the commands a landing needs, through
//! the recorded command path (`Editing::run`), so a trace replays them.

use ruse_core::SelectKind;

use super::{place_cursor, Command, KeyCode, KeyEvent, KeyModifiers, Mode, Session};
use crate::app::lsp_coordinator::AcceptedSnippet;
use crate::app::snippet_session::{Dir, Landing, SnippetSession};

impl Session {
    /// Start the session over the snippet an accept just inserted, and jump to its first tabstop. A
    /// session already active ends first (nvim stacks them; see the design doc).
    pub(super) fn start_snippet(&mut self, accepted: AcceptedSnippet) {
        self.end_snippet();
        let Some(doc) = self.ed.ws.document_mut(accepted.doc) else {
            return;
        };
        self.snippet = SnippetSession::start(
            doc,
            accepted.doc,
            accepted.base,
            accepted.len,
            &accepted.tabstops,
        );
        self.snippet_jump(Dir::Next);
    }

    /// Whether a snippet session is active.
    #[cfg(test)]
    pub(crate) fn snippet_active(&self) -> bool {
        self.snippet.is_some()
    }

    /// End the active session, dropping its anchors.
    pub(super) fn end_snippet(&mut self) {
        if let Some(s) = self.snippet.take() {
            s.end(&mut self.ed.ws);
        }
    }

    /// After a key: end the session once it no longer holds (another buffer, Normal mode, the cursor off
    /// its tabstops, its text gone).
    pub(super) fn follow_snippet(&mut self) {
        if self.snippet.is_none() {
            return;
        }
        let one_shot = self.engine.in_one_shot();
        if self
            .snippet
            .as_ref()
            .is_some_and(|s| !s.holds(&self.ed.ws, one_shot))
        {
            self.end_snippet();
        }
    }

    /// `<Tab>` / `<S-Tab>` in Insert or Select while a snippet is active in the focused buffer, with no
    /// prefix pending (`CTRL-V`, `CTRL-R`, a `"x`): whether the jump took the key. `<S-Tab>` at the first
    /// tabstop is not taken, as nvim's mapping then falls back to the key.
    pub(super) fn snippet_owns(&mut self, key: KeyEvent) -> bool {
        if self.snippet.is_none() {
            return false;
        }
        let dir = match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => Dir::Next,
            KeyCode::Tab if key.modifiers == KeyModifiers::SHIFT => Dir::Prev,
            KeyCode::BackTab => Dir::Prev,
            _ => return false,
        };
        let ready = match self.ed.ws.focused().view.mode() {
            Mode::Insert => self.engine.insert_plain_text_ctx(),
            Mode::Select { .. } => self.engine.at_clean_boundary(),
            _ => false,
        };
        if !ready {
            return false;
        }
        // Keys read in one batch reach here before the check after the previous key's frame.
        self.follow_snippet();
        self.snippet_jump(dir)
    }

    /// Jump `dir` and put the cursor and mode where the landing says; whether there was a jump.
    fn snippet_jump(&mut self, dir: Dir) -> bool {
        let Some(s) = self.snippet.as_mut() else {
            return false;
        };
        let Some(doc) = self.ed.ws.document_mut(s.doc()) else {
            self.end_snippet();
            return false;
        };
        let Some(landing) = s.jump(doc, dir) else {
            return false;
        };
        if let Landing::Final { .. } = landing {
            self.end_snippet();
        }
        self.land(landing);
        true
    }

    /// Run what a landing needs, as nvim's `select_tabstop` feeds it: Insert at an empty tabstop or `$0`
    /// (leaving Select first), and for a placeholder `<Esc>`, `v` over it, `o` (the cursor at its start)
    /// and `CTRL-G` to Select, with the black-hole register armed (nvim's `<C-r>_`) so typing over the
    /// placeholder leaves the registers alone.
    fn land(&mut self, landing: Landing) {
        let mode = self.ed.ws.focused().view.mode();
        match landing {
            Landing::Insert { at } | Landing::Final { at } => {
                if mode != Mode::Insert {
                    if mode != Mode::Normal {
                        self.ed.run(Command::EnterNormal);
                    }
                    self.ed.run(Command::EnterInsert);
                }
                place_cursor(&mut self.ed.ws, &mut self.ed.recorded, at);
            }
            Landing::Select { start, end } => {
                if mode != Mode::Normal {
                    self.ed.run(Command::EnterNormal);
                }
                // Leaving Insert may have changed the text (an autoindent removed): read the range again.
                let (start, end) = self
                    .snippet
                    .as_ref()
                    .zip(self.ed.ws.document(self.ed.ws.focused_buffer()))
                    .and_then(|(s, doc)| s.current_range(doc))
                    .unwrap_or((start, end));
                let bytes = self.ed.ws.focused().doc.bytes();
                let mut last = end.saturating_sub(1).max(start);
                while last > start && last < bytes.len() && (bytes[last] & 0xC0) == 0x80 {
                    last -= 1;
                }
                let kind = SelectKind::Charwise;
                place_cursor(&mut self.ed.ws, &mut self.ed.recorded, start);
                self.ed.run(Command::EnterVisual { kind });
                place_cursor(&mut self.ed.ws, &mut self.ed.recorded, last);
                self.ed.run(Command::SwapSelectionEnds);
                self.ed.run(Command::EnterSelect { kind });
                self.ed.run(Command::SetRegister(Some('_')));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::headless::Headless;
    use ruse_core::{Mode, SelectKind};

    const SELECT: Mode = Mode::Select {
        kind: SelectKind::Charwise,
    };

    /// `keep` yanked, a new line, `wr` typed, and the snippet item `wrap` with `body` accepted. A plain
    /// `<Tab>` inserts a Tab character (nvim's defaults).
    fn accepted(body: &str) -> Headless {
        let mut h = Headless::vim("keep\n");
        h.keys(":set noet sts=0 sw=8<CR>yiwowr");
        h.offer_snippet("wrap", body);
        h.keys("<CR>");
        h
    }

    /// nvim v0.13.0 (`vim.snippet`): the accept selects `$1` in Select mode, typing replaces it, `<Tab>`
    /// selects `$2`, the next `<Tab>` lands at `$0` in Insert and ends the session, and a `<Tab>` after
    /// that is a plain Tab. Typing over a placeholder leaves the unnamed register alone (nvim's `<C-r>_`).
    #[test]
    fn tab_walks_the_tabstops_and_typing_replaces_the_placeholder() {
        let mut h = accepted("wrap(${1:alpha}, ${2:beta})$0");
        assert_eq!(h.text(), "keep\nwrap(alpha, beta)\n");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nwrap(".len()));
        assert!(h.snippet_active());
        h.keys("zz");
        assert_eq!(
            (h.text().as_str(), h.mode()),
            ("keep\nwrap(zz, beta)\n", Mode::Insert)
        );
        h.keys("<Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nwrap(zz, ".len()));
        h.keys("yy<Tab>");
        assert_eq!(
            (h.mode(), h.cursor()),
            (Mode::Insert, "keep\nwrap(zz, yy)".len())
        );
        assert!(!h.snippet_active(), "`$0` ends the session");
        h.keys("<Tab>!<Esc>");
        assert_eq!(h.text(), "keep\nwrap(zz, yy)\t!\n");
        assert_eq!(h.register('"').0, "keep");
        h.assert_invariants();
        // The landings are recorded commands: the trace replays to the same text.
        let st = h.trace().replay(b"keep\n").expect("replay");
        assert_eq!(st.doc.bytes(), h.text().as_bytes());
    }

    /// `<S-Tab>` goes back to the previous placeholder; at the first it does nothing (nvim).
    #[test]
    fn shift_tab_goes_back_and_stops_at_the_first() {
        let mut h = accepted("wrap(${1:alpha}, ${2:beta})");
        h.keys("<Tab><S-Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nwrap(".len()));
        h.keys("<S-Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nwrap(".len()));
        assert_eq!(h.text(), "keep\nwrap(alpha, beta)\n");
        // The implicit `$0` is the snippet's end.
        h.keys("<Tab><Tab>");
        assert_eq!(
            (h.mode(), h.cursor()),
            (Mode::Insert, "keep\nwrap(alpha, beta)".len())
        );
        assert!(!h.snippet_active());
    }

    /// Empty tabstops are Insert landings; the snippet's end follows them (nvim: `f($1, $2)`).
    #[test]
    fn empty_tabstops_stay_in_insert() {
        let mut h = accepted("wrap($1, $2)");
        assert_eq!((h.mode(), h.cursor()), (Mode::Insert, "keep\nwrap(".len()));
        h.keys("a<Tab>b<Tab>c<Esc>");
        assert_eq!(h.text(), "keep\nwrap(a, b)c\n");
    }

    /// Leaving to Normal mode ends the session (nvim's `ModeChanged` `s:n`), and so does moving the
    /// cursor off the tabstops in Insert (its `CursorMovedI`): `<Tab>` is then a plain Tab.
    #[test]
    fn the_session_ends_on_esc_and_on_leaving_the_tabstops() {
        let mut h = accepted("wrap(${1:alpha}, ${2:beta})");
        h.keys("<Esc>");
        assert!(!h.snippet_active());
        h.keys("i<Tab><Esc>");
        assert_eq!(h.text(), "keep\nwrap(\talpha, beta)\n");

        let mut h = accepted("wrap(${1:alpha}, ${2:beta})");
        h.keys("zz");
        assert!(h.snippet_active());
        h.keys("<Right><Right>");
        assert!(!h.snippet_active(), "the cursor left `$1`");
        h.keys("<Tab><Esc>");
        assert_eq!(h.text(), "keep\nwrap(zz, \tbeta)\n");
    }

    /// A snippet with no numbered tabstop starts no session: the cursor goes to `$0` (slice 1).
    #[test]
    fn a_snippet_without_tabstops_starts_no_session() {
        let mut h = accepted("wrap()$0;");
        assert_eq!((h.mode(), h.cursor()), (Mode::Insert, "keep\nwrap()".len()));
        assert!(!h.snippet_active());
        h.keys("<Tab><Esc>");
        assert_eq!(h.text(), "keep\nwrap()\t;\n");
    }

    /// Undoing the accept from Insert (`<C-o>u` at an empty `$1`, so no `<Esc>` ends the session first)
    /// takes the snippet's text away, which ends the session (nvim's `TextChanged`).
    #[test]
    fn undo_ends_the_session_with_the_text() {
        let mut h = accepted("wrap($1)");
        assert!(h.snippet_active());
        h.keys("<C-o>u");
        assert_eq!(h.text(), "keep\nwr\n");
        assert!(!h.snippet_active());
        h.assert_invariants();
    }
}
