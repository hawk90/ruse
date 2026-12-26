//! The snippet session's keys and mode changes (#1017): `<Tab>`/`<S-Tab>` jump while a snippet is active,
//! a placeholder is selected in Select mode, and the session ends when it no longer holds. The state and
//! the jump rules are [`crate::app::snippet_session`]; this side runs the commands a landing needs, through
//! the recorded command path (`Editing::run`), so a trace replays them.

use ruse_core::SelectKind;

use crate::app::dispatch::run_ex;
use crate::app::lsp_coordinator::AcceptedSnippet;
use crate::app::session::{place_cursor, KeyCode, KeyEvent, KeyModifiers, Mode, Session, Step};
use crate::app::snippet_session::{Dir, Landing, SnippetSession};
use ruse_core::ExCmd;

impl Session {
    /// Start the session over the snippet an accept just inserted, and jump to its first tabstop. A
    /// session already active ends first (nvim stacks them; see the design doc).
    pub(in crate::app::session) fn start_snippet(&mut self, accepted: AcceptedSnippet) {
        self.end_snippet();
        let Some(mut doc) = self.ed.ws.document_mut(accepted.doc) else {
            return;
        };
        self.snippet = SnippetSession::start(
            &mut doc,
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
    pub(in crate::app::session) fn end_snippet(&mut self) {
        if let Some(s) = self.snippet.take() {
            s.end(&mut self.ed.ws);
        }
    }

    /// After a key: copy the current tabstop's text to its mirrors (#2359), then end the session once it
    /// no longer holds (another buffer, Normal mode, the cursor off its tabstops, its text gone).
    pub(in crate::app::session) fn follow_snippet(&mut self) {
        if self.snippet.is_none() {
            return;
        }
        self.sync_mirrors();
        let one_shot = self.engine.in_one_shot();
        if self
            .snippet
            .as_ref()
            .is_some_and(|s| !s.holds(&self.ed.ws, one_shot))
        {
            self.end_snippet();
        }
    }

    /// Set the current tabstop's mirrors to its text, as nvim's `TextChanged`/`TextChangedI` handler does: a
    /// recorded edit batch (so a trace replays it) with the workspace's origin, so it joins the undo step
    /// of the text typed (no undo sync comes between a key and this).
    fn sync_mirrors(&mut self) {
        let Some(s) = self.snippet.as_ref() else {
            return;
        };
        // The edits go to the focused window's buffer: only the session's own buffer may take them.
        if self.ed.ws.focused_buffer() != s.doc() {
            return;
        }
        let Some(doc) = self.ed.ws.document(s.doc()) else {
            return;
        };
        let cursor = self.ed.ws.focused().view.cursor().0;
        let Some((edits, settle)) = s.mirror_sync(doc, cursor) else {
            return;
        };
        let (id, before) = (s.doc(), doc.revision());
        let origin = self.ed.ws.origin();
        run_ex(
            ExCmd::Edits { origin, edits },
            &mut self.ed.ws,
            &mut self.ed.recorded,
        );
        // The occurrences are made again where the copy left them (#2441), once it applied.
        if let (Some(s), Some(mut doc)) = (self.snippet.as_mut(), self.ed.ws.document_mut(id)) {
            if doc.revision() == before {
                return;
            }
            let cursor = settle.cursor;
            s.settle(&mut doc, settle);
            // The batch moves a cursor at a copy's start past it: it stays (a recorded placement).
            if self.ed.ws.focused().view.cursor().0 != cursor {
                run_ex(
                    ExCmd::Place(ruse_core::BytePos(cursor)),
                    &mut self.ed.ws,
                    &mut self.ed.recorded,
                );
            }
        }
    }

    /// `<Tab>` / `<S-Tab>` in Insert or Select while a snippet is active in the focused buffer, with no
    /// prefix pending (`CTRL-V`, `CTRL-R`, a `"x`): whether the jump took the key. `<S-Tab>` at the first
    /// tabstop is not taken, as nvim's mapping then falls back to the key.
    pub(in crate::app::session) fn snippet_owns(&mut self, key: KeyEvent) -> bool {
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
        let Some(mut doc) = self.ed.ws.document_mut(s.doc()) else {
            self.end_snippet();
            return false;
        };
        let Some(landing) = s.jump(&mut doc, dir) else {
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
                        self.ed.step(Step::Normal);
                    }
                    self.ed.step(Step::Insert);
                }
                place_cursor(&mut self.ed.ws, &mut self.ed.recorded, at);
            }
            Landing::Select { start, end } => {
                if mode != Mode::Normal {
                    self.ed.step(Step::Normal);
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
                self.ed.step(Step::Visual(kind));
                place_cursor(&mut self.ed.ws, &mut self.ed.recorded, last);
                self.ed.step(Step::SwapSelectionEnds);
                self.ed.step(Step::Select(kind));
                self.ed.step(Step::Register(Some('_')));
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
    pub(super) fn accepted(body: &str) -> Headless {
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
        assert_eq!(st.doc().bytes(), h.text().as_bytes());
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

    /// #2359, nvim v0.13.0 (`vim.snippet.expand('${1:foo} $1')`, then keys one at a time): the mirror
    /// shows the placeholder, follows each key typed over it (`bar` gives `bar bar`, `<BS>` too), and one
    /// `u` after `<Esc>` takes back the typing and its copies together (`foo foo`); a second `u` the accept.
    #[test]
    fn a_mirror_follows_the_typed_text_and_undoes_with_it() {
        let mut h = accepted("${1:foo} $1");
        assert_eq!((h.text().as_str(), h.mode()), ("keep\nfoo foo\n", SELECT));
        h.keys("b");
        assert_eq!(h.text(), "keep\nb b\n");
        h.keys("ar");
        assert_eq!(
            (h.text().as_str(), h.mode(), h.cursor()),
            ("keep\nbar bar\n", Mode::Insert, "keep\nbar".len())
        );
        h.keys("<BS>");
        assert_eq!(h.text(), "keep\nba ba\n");
        h.keys("<Esc>");
        assert!(!h.snippet_active());
        h.assert_invariants();
        let st = h.trace().replay(b"keep\n").expect("replay");
        assert_eq!(
            st.doc().bytes(),
            h.text().as_bytes(),
            "the copies are recorded"
        );
        h.keys("u");
        assert_eq!(h.text(), "keep\nfoo foo\n");
        h.keys("u");
        assert_eq!(h.text(), "keep\nwr\n");
    }

    /// nvim v0.13.0: every mirror follows (`a${1}b$1c$1` with `xy` typed gives `axybxycxy`), a mirror
    /// before its placeholder is the one landed on (`$1 ${1:foo}`), and after a jump the new tabstop's
    /// mirrors follow it while the old ones keep their text (`${1:a} ${2:b} $1 $2` with
    /// `X<Tab>Y<S-Tab>Z` gives `Z Y Z Y`).
    #[test]
    fn every_mirror_of_the_current_tabstop_follows_it() {
        let mut h = accepted("a${1}b$1c$1");
        h.keys("xy");
        assert_eq!(h.text(), "keep\naxybxycxy\n");
        assert_eq!(h.cursor(), "keep\naxy".len());

        let mut h = accepted("$1 ${1:foo}");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\n".len()));
        h.keys("zz");
        assert_eq!(h.text(), "keep\nzz zz\n");

        let mut h = accepted("${1:a} ${2:b} $1 $2");
        h.keys("X<Tab>Y");
        assert_eq!(h.text(), "keep\nX Y X Y\n");
        h.keys("<S-Tab>Z");
        assert_eq!(
            (h.text().as_str(), h.mode()),
            ("keep\nZ Y Z Y\n", Mode::Insert)
        );
        h.assert_invariants();

        // A tabstop touching a mirror does not take the mirror's text, before it or after it (nvim:
        // `bar xbar` and `bar barx`, `x` selected and typed over).
        let mut h = accepted("${1:foo} ${2:x}$1");
        h.keys("bar<Tab>");
        assert_eq!(h.text(), "keep\nbar xbar\n");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nbar ".len()));
        h.keys("q");
        assert_eq!(h.text(), "keep\nbar qbar\n");
        let mut h = accepted("${1:foo} $1${2:x}");
        h.keys("bar<Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nbar bar".len()));
        h.keys("q");
        assert_eq!(h.text(), "keep\nbar barq\n");
    }

    /// #2441: mirrors that touch each other and the tabstop keep apart, and every one takes the typed text
    /// (`${1:a}$1$1` with `xy` gives `xyxyxy`, `<BS>` `xxx`; nvim v0.13.0 gives `xya` and `xa`, a
    /// deviation); a mirror touching its placeholder follows it (`${1:foo}$1` gives `xyxy`, nvim `xyfoo`),
    /// and so does an empty one (`${1}$1 ${2:b}` gives `xyxy b`, nvim `xy b`), and mirrors touching each
    /// other only (`${1:a} $1$1` gives `xy xyxy`, nvim `xy xy`). A snippet of empty tabstops only
    /// (`${1}$1`) has an empty range, which ends the session at once, as nvim's does.
    #[test]
    fn touching_mirrors_all_take_the_typed_text() {
        let mut h = accepted("${1:a}$1$1");
        h.keys("xy");
        assert_eq!(h.text(), "keep\nxyxyxy\n");
        assert_eq!((h.mode(), h.cursor()), (Mode::Insert, "keep\nxy".len()));
        h.keys("<BS>");
        assert_eq!(h.text(), "keep\nxxx\n");
        h.assert_invariants();
        let st = h.trace().replay(b"keep\n").expect("replay");
        assert_eq!(
            st.doc().bytes(),
            h.text().as_bytes(),
            "the copies are recorded"
        );
        h.keys("<Esc>u");
        assert_eq!(h.text(), "keep\naaa\n", "one undo step with the copies");

        let mut h = accepted("${1:foo}$1");
        h.keys("xy");
        assert_eq!(h.text(), "keep\nxyxy\n");

        let mut h = accepted("${1}$1 ${2:b}");
        h.keys("xy");
        assert_eq!(h.text(), "keep\nxyxy b\n");
        h.keys("<Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\nxyxy ".len()));
        h.keys("<S-Tab>z");
        assert_eq!(h.text(), "keep\nzz b\n");

        // Mirrors touching each other only (nvim: `xy xy`).
        let mut h = accepted("${1:a} $1$1");
        h.keys("xy");
        assert_eq!(h.text(), "keep\nxy xyxy\n");
    }

    /// An empty tabstop between a placeholder and its touching mirror keeps its place between them
    /// (`${1:a}${2}$1;`: `xy<Tab>q` gives `xyqxy;`), and two empty mirrors at one offset both take the
    /// text (`p${1}${1}${1}` with `ab` gives `pababab`). nvim 0.13 gives `qxya;` (`<S-Tab>z`: `za;`) and
    /// `pab`: it loses the copies of touching mirrors (a recorded deviation).
    #[test]
    fn a_tabstop_between_touching_occurrences_keeps_its_place() {
        let mut h = accepted("${1:a}${2}$1;");
        h.keys("xy<Tab>");
        assert_eq!(h.text(), "keep\nxyxy;\n");
        assert_eq!((h.mode(), h.cursor()), (Mode::Insert, "keep\nxy".len()));
        h.keys("q");
        assert_eq!(h.text(), "keep\nxyqxy;\n");
        h.keys("<S-Tab>z");
        assert_eq!(h.text(), "keep\nzqz;\n");

        let mut h = accepted("p${1}${1}${1}");
        h.keys("ab");
        assert_eq!(h.text(), "keep\npababab\n");
        assert_eq!(h.cursor(), "keep\npab".len());
        h.assert_invariants();
    }

    /// An empty tabstop after two touching empty occurrences of the current number stays after the copy
    /// (`${2}${2}${3}p` with `a<Tab>` lands in `$3` after `aa`): an edge where an empty occurrence's copy
    /// goes moves past it when its tabstop comes after that occurrence (the model test's shrunk input).
    #[test]
    fn a_tabstop_after_touching_empty_mirrors_lands_after_the_copies() {
        let mut h = accepted("${2}${2}${3}p");
        h.keys("a");
        assert_eq!(h.text(), "keep\naap\n");
        h.keys("<Tab>");
        assert_eq!((h.mode(), h.cursor()), (Mode::Insert, "keep\naa".len()));
        h.keys("q");
        assert_eq!(h.text(), "keep\naaqp\n");
    }

    /// #2442, nvim v0.13.0 (`vim.snippet.expand('${1}${2:x}')`, keys one at a time): text typed into the
    /// empty `$1` is not taken by `$2` (`a<Tab>q` gives `aq`, then `<S-Tab>z` gives `zq`).
    #[test]
    fn text_typed_into_an_empty_tabstop_stays_in_it() {
        let mut h = accepted("${1}${2:x}");
        h.keys("a<Tab>");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\na".len()));
        h.keys("q");
        assert_eq!(h.text(), "keep\naq\n");
        h.keys("<S-Tab>z");
        assert_eq!((h.text().as_str(), h.mode()), ("keep\nzq\n", Mode::Insert));
    }

    /// #2359, nvim v0.13.0 (`vim.snippet.expand('if x {\n\t$1\n}')` on an indented line): the later lines
    /// take the line's indent and the cursor lands in the indented body; with `'expandtab'` the body's Tab
    /// is `'shiftwidth'` spaces.
    #[test]
    fn a_multi_line_snippet_takes_the_line_indent() {
        let body = "if x {\n\t$1\n}";
        let mut h = Headless::vim("keep\n");
        h.keys(":set noet sts=0 sw=8<CR>o    wr");
        h.offer_snippet("wrap", body);
        h.keys("<CR>");
        assert_eq!(h.text(), "keep\n    if x {\n    \t\n    }\n");
        assert_eq!(
            (h.mode(), h.cursor()),
            (Mode::Insert, "keep\n    if x {\n    \t".len())
        );
        h.keys("y<Tab>z<Esc>");
        assert_eq!(h.text(), "keep\n    if x {\n    \ty\n    }z\n");

        let mut h = Headless::vim("keep\n");
        h.keys(":set et sw=2<CR>o\twr");
        h.offer_snippet("wrap", body);
        h.keys("<CR>");
        // The line's own indent is copied as it is (nvim: `\t  `).
        assert_eq!(h.text(), "keep\n\tif x {\n\t  \n\t}\n");
        assert_eq!(h.cursor(), "keep\n\tif x {\n\t  ".len());
    }

    /// #2359: a tabstop with more than `MAX_MIRRORS` mirrors is not kept in sync (a key's cost and undo
    /// stay bounded whatever a server's item repeats), while one at the cap is.
    #[test]
    fn mirrors_past_the_cap_keep_their_text() {
        use crate::app::snippet_session::MAX_MIRRORS;
        // Mirrors apart (`x $1 $1 …`): adjacent ones are a separate case.
        let body = |n: usize| format!("${{1:x}}{}", " $1".repeat(n));
        let text = |first: &str, rest: &str, n: usize| {
            format!("keep\n{first}{}\n", format!(" {rest}").repeat(n))
        };
        let mut h = accepted(&body(MAX_MIRRORS));
        h.keys("y");
        assert_eq!(h.text(), text("y", "y", MAX_MIRRORS));

        let past = 20 * MAX_MIRRORS;
        let mut h = accepted(&body(past));
        // The work is bounded in this thread's CPU time, which load barely stretches (#2297).
        let start = crate::thread_cpu();
        h.keys("yz<BS>");
        assert_eq!(h.text(), text("y", "x", past));
        assert!(h.snippet_active());
        h.keys("<Esc>u");
        assert_eq!(
            h.text(),
            text("x", "x", past),
            "one undo step, no copies in it"
        );
        let cost = crate::thread_cpu() - start;
        assert!(cost < std::time::Duration::from_secs(30), "{cost:?} CPU");
    }

    /// A jump onto a number with many occurrences among many other tabstops stays fast: each edge looks
    /// the occurrences up by binary search (a linear scan made the jump quadratic, #2359).
    #[test]
    fn a_jump_among_many_tabstops_is_not_quadratic() {
        let k = 40_000;
        let empties: String = (3..k + 3).map(|n| format!("${{{n}}}")).collect();
        // The empty tabstops sit apart from every `$2`, so none of their edges is an occurrence's start.
        let body = format!("${{1:a}} {empties} ${{2:b}}{}", " $2".repeat(k));
        let mut h = accepted(&body);
        let start = crate::thread_cpu();
        h.keys("<Tab>");
        let took = crate::thread_cpu() - start;
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\na  ".len()));
        assert!(
            took < std::time::Duration::from_secs(4),
            "the jump took {took:?} CPU"
        );
    }

    /// A tabstop transform is never landed on: `${1/x/y/} ${1:foo}` selects `foo`, and typing there
    /// leaves the transform empty (its text is not computed); a number with only a transform is skipped.
    #[test]
    fn a_transform_is_not_landed_on() {
        let mut h = accepted("${1/x/y/} ${1:foo}");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\n ".len()));
        h.keys("z");
        assert_eq!(h.text(), "keep\n z\n");
        let h = accepted("${1/x/y/}(${2:a})");
        assert_eq!((h.mode(), h.cursor()), (SELECT, "keep\n(".len()));
    }

    /// A bracketed paste changes the text as typing does, and the mirrors follow it (nvim's
    /// `TextChangedI`).
    #[test]
    fn a_paste_is_copied_to_the_mirrors() {
        let mut h = accepted("${1:foo} $1");
        h.keys("b");
        h.paste("ar");
        assert_eq!(h.text(), "keep\nbar bar\n");
        assert!(h.snippet_active());
    }

    /// The copies go to the snippet's buffer only: a key that changes the current tabstop and then
    /// focuses another buffer (`<C-o>:s/…/|b2`) leaves that buffer alone, and ends the session.
    #[test]
    fn a_copy_never_lands_in_another_buffer() {
        let mut h = Headless::vim("keep\n");
        h.keys(
            ":set hidden noet sts=0 sw=8<CR>:enew<CR>ithe other buffer, long enough<Esc>:b1<CR>",
        );
        h.keys("owr");
        h.offer_snippet("wrap", "${1:foo} $1");
        h.keys("<CR>b");
        assert_eq!(h.text(), "keep\nb b\n");
        h.keys("<C-o>:s/b/zz/|b2<CR>");
        assert_eq!(h.text(), "the other buffer, long enough\n");
        assert!(!h.snippet_active());
        h.keys(":b1<CR>");
        assert_eq!(h.text(), "keep\nzz b\n");
    }

    /// The style marks of screen row `row` in `h`'s screen golden, each mark replaced by whether its
    /// style is reverse video (`r`) or not (`.`).
    fn reverse_marks(h: &mut Headless, row: usize) -> String {
        let screen = h.screen();
        let (_, styles) = screen.split_once("styles\n").expect("a styles section");
        let reverse: Vec<char> = styles
            .lines()
            .filter_map(|l| l.strip_prefix("  "))
            .filter(|l| l.contains("reverse"))
            .filter_map(|l| l.chars().next())
            .collect();
        let marks = styles
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{row:02}|")))
            .unwrap_or("");
        marks
            .chars()
            .map(|c| if reverse.contains(&c) { 'r' } else { '.' })
            .collect::<String>()
            .trim_end_matches('.')
            .to_string()
    }

    /// #2359, nvim v0.13.0 (`hl-SnippetTabstop`, `hl-SnippetTabstopActive`, both linked to `Visual` by
    /// default): every tabstop that covers text is painted as the selection is, the current one and the
    /// others, and nothing once the session ends.
    #[test]
    fn the_tabstops_are_highlighted_while_the_session_lasts() {
        let mut h = accepted("wrap(${1:alpha}, ${2:beta}) $1");
        assert_eq!(h.text(), "keep\nwrap(alpha, beta) alpha\n");
        assert_eq!(reverse_marks(&mut h, 1), ".....rrrrr..rrrr..rrrrr");
        h.keys("ab");
        assert_eq!(h.mode(), Mode::Insert);
        assert_eq!(reverse_marks(&mut h, 1), ".....rr..rrrr..rr");
        h.keys("<Esc>");
        assert!(!h.snippet_active());
        assert_eq!(reverse_marks(&mut h, 1), "");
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

/// The snippet session against a reference model (the anchor rule in [`crate::app::snippet_session`]'s
/// module docs): random flat snippets of placeholders, empty tabstops and mirrors (touching or apart) of
/// up to four numbers, driven by typed text, `<BS>`, `<Tab>` and `<S-Tab>`. The model keeps one text per
/// number, what was typed in its tabstop, and every occurrence shows it; the cursor is at the end of the
/// current tabstop's text in Insert, at its start in Select; `<BS>` over a selected placeholder deletes it
/// and ends the session (Normal mode), as in nvim 0.13. nvim 0.13 loses the copies of touching
/// mirrors (`docs/parity/neovim.md`): the model is ruse's rule, not nvim's.
#[cfg(test)]
mod model {
    use super::tests::accepted;
    use proptest::prelude::*;
    use ruse_core::{Mode, SelectKind};

    /// One piece of a flat snippet body.
    #[derive(Clone, Debug)]
    enum Piece {
        /// Literal text (no snippet syntax).
        Text(String),
        /// An occurrence of tabstop `n`: `${n:default}` when `default` is given and no earlier occurrence
        /// of `n` had one, else `${n}` (an empty tabstop, or a mirror of the placeholder).
        Stop(u32, Option<String>),
    }

    #[derive(Clone, Copy, Debug)]
    enum Key {
        Type(char),
        Bs,
        Tab,
        STab,
    }

    /// The body, and the text each number starts with.
    fn render(pieces: &[Piece]) -> (String, std::collections::BTreeMap<u32, String>) {
        let mut body = String::new();
        let mut texts = std::collections::BTreeMap::new();
        for p in pieces {
            match p {
                Piece::Text(t) => {
                    body.push_str(t);
                }
                Piece::Stop(n, default) => match default {
                    Some(d) if !texts.contains_key(n) => {
                        body.push_str(&format!("${{{n}:{d}}}"));
                        texts.insert(*n, d.clone());
                    }
                    _ => body.push_str(&format!("${{{n}}}")),
                },
            }
        }
        for p in pieces {
            if let Piece::Stop(n, _) = p {
                texts.entry(*n).or_default();
            }
        }
        (body, texts)
    }

    /// The model's buffer line, and where the first occurrence of `n` starts in it.
    fn line(
        pieces: &[Piece],
        texts: &std::collections::BTreeMap<u32, String>,
        n: u32,
    ) -> (String, usize) {
        let mut s = String::new();
        let mut at = None;
        for p in pieces {
            match p {
                Piece::Text(t) => s.push_str(t),
                Piece::Stop(m, _) => {
                    if *m == n && at.is_none() {
                        at = Some(s.len());
                    }
                    s.push_str(&texts[m]);
                }
            }
        }
        (s, at.unwrap_or(0))
    }

    fn piece() -> impl Strategy<Value = Piece> {
        prop_oneof![
            "[p-r]{1,2}".prop_map(Piece::Text),
            (1u32..=4, proptest::option::of("[x-z]{1,2}")).prop_map(|(n, d)| Piece::Stop(n, d)),
        ]
    }

    fn key() -> impl Strategy<Value = Key> {
        prop_oneof![
            3 => proptest::char::range('a', 'c').prop_map(Key::Type),
            1 => Just(Key::Bs),
            2 => Just(Key::Tab),
            1 => Just(Key::STab),
        ]
    }

    const SELECT: Mode = Mode::Select {
        kind: SelectKind::Charwise,
    };

    proptest! {
        #![proptest_config(crate::test_cases(256))]

        #[test]
        fn every_occurrence_shows_what_was_typed_in_its_tabstop(
            pieces in proptest::collection::vec(piece(), 1..7)
                .prop_filter("a numbered tabstop and some literal text", |p| {
                    p.iter().any(|x| matches!(x, Piece::Stop(..)))
                        && p.iter().any(|x| matches!(x, Piece::Text(_)))
                }),
            keys in proptest::collection::vec(key(), 0..12),
        ) {
            let (body, mut texts) = render(&pieces);
            let numbers: Vec<u32> = texts.keys().copied().collect();
            let mut h = accepted(&body);
            let mut cur = numbers[0];
            let mut select = !texts[&cur].is_empty();
            let mut log = vec![format!("{body:?}")];
            let (want, at) = line(&pieces, &texts, cur);
            prop_assert_eq!(h.text(), format!("keep\n{want}\n"), "{:?}", log);
            let landed = if select { (SELECT, at) } else { (Mode::Insert, at) };
            prop_assert_eq!((h.mode(), h.cursor()), (landed.0, "keep\n".len() + landed.1), "{:?}", log);
            for k in keys {
                // The model: what the key does, or `None` when it is not sent (no tabstop that way,
                // nothing to delete), or `Some(true)` when it ends the session.
                let pos = numbers.iter().position(|&n| n == cur).expect("a number");
                let ends = match k {
                    Key::Type(c) => {
                        let t = texts.get_mut(&cur).expect("text");
                        if select {
                            t.clear();
                        }
                        t.push(c);
                        select = false;
                        false
                    }
                    // nvim 0.13: Select mode's `<BS>` deletes the placeholder and leaves for Normal mode,
                    // which ends the session.
                    Key::Bs if select => {
                        texts.get_mut(&cur).expect("text").clear();
                        true
                    }
                    Key::Bs if texts[&cur].is_empty() => continue,
                    Key::Bs => {
                        texts.get_mut(&cur).expect("text").pop();
                        false
                    }
                    Key::Tab => match numbers.get(pos + 1) {
                        Some(&n) => {
                            cur = n;
                            select = !texts[&cur].is_empty();
                            false
                        }
                        None => true,
                    },
                    Key::STab if pos == 0 => continue,
                    Key::STab => {
                        cur = numbers[pos - 1];
                        select = !texts[&cur].is_empty();
                        false
                    }
                };
                let name = match k {
                    Key::Type(c) => c.to_string(),
                    Key::Bs => "<BS>".to_string(),
                    Key::Tab => "<Tab>".to_string(),
                    Key::STab => "<S-Tab>".to_string(),
                };
                h.keys(&name);
                log.push(name);
                let (want, at) = line(&pieces, &texts, cur);
                prop_assert_eq!(h.text(), format!("keep\n{want}\n"), "{:?}", log);
                if ends {
                    prop_assert!(!h.snippet_active(), "{:?}", log);
                    break;
                }
                prop_assert!(h.snippet_active(), "{:?}", log);
                let (mode, cursor) = if select {
                    (SELECT, at)
                } else {
                    (Mode::Insert, at + texts[&cur].len())
                };
                prop_assert_eq!((h.mode(), h.cursor()), (mode, "keep\n".len() + cursor), "{:?}", log);
            }
        }
    }
}
