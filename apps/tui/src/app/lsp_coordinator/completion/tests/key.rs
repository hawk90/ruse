//! #2522: the live completion menu's one key table, shown or hidden, against nvim v0.13.0. Ground truth
//! (probed 2026-12-23 in tmux, `nvim -u NONE` with an in-process fake server, `vim.lsp.completion.enable`
//! with `autotrigger`, `completeopt=menuone,noinsert,popup`, `.` its trigger character; `Gofoo.` opens an
//! incomplete `width`/`window` reply, `z` hides it while its re-request is in flight):
//!
//! | state | key | nvim |
//! | --- | --- | --- |
//! | hidden, asked again | `<C-n>`, `<C-p>` | nothing; the reply then shows the menu |
//! | hidden, asked again | `<C-e>` | ends completion, inserts nothing, cancels the request |
//! | hidden, asked again | `<Tab>`, `<Space>`, `.` | typed; asks again; the reply lists every item |
//! | hidden, asked again | `<C-h>`, `<C-w>` | deletes; no new request; the reply in flight shows the menu |
//! | hidden, asked again | `<CR>`, `<Up>` | the reply in flight is not shown (another row) |
//! | hidden, asked again | `<CR>`, the reply, `b` | the reply ends the context off its row; `b` asks nothing |
//! | hidden, reply landed first | `<CR>`, `b` | `b` asks again (the context outlived the menu) |
//! | hidden, asked again | `<C-y>`, `b` | ends completion, cancels the request; `b` asks nothing |
//! | hidden | `<C-o>l`, `b` | `InsertLeave` ends the context; `b` asks nothing |
//! | shown | `<C-p>` on the first item, `<Down>` | no selection; moves without inserting (#2684) |
//! | hidden, asked again | `<Esc>` | Normal mode, the request cancelled |
//! | empty incomplete reply | `<C-n>` | nothing |
//! | empty incomplete reply | `<C-e>` | ends completion, inserts nothing |
//! | empty incomplete reply | `<Space>`, `.`, `<Tab>`, `b` | typed; asks again; the reply shows the menu |
//! | empty incomplete reply | `<C-h>`, `<C-w>` | deletes; no request |
//! | shown incomplete | `<Space>` | typed; asks again; the reply lists every item |
//! | shown incomplete | `<C-e>` / `<C-y>` / `<Esc>` | ends, nothing inserted / accepts / Normal mode |
//! | menu ended by `<Left>` | `b` | asks again (the incomplete list outlives the menu) |
//! | complete list filtered to nothing | `<C-n>` / `<C-e>` | nothing / ends, nothing inserted |
//!
//! Each key runs as the session runs it: the pum's table (`on_completion_key`), then, unless it took the
//! key, nvim's `InsertCharPre` (`note_typed_key`), the editor's edit, and the pass's refilter.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ruse_core::{BytePos, Freshness, Workspace};
use serde_json::{json, Value};

use crate::app::dispatch::{run_ex, Files};
use crate::app::lsp_coordinator::tests::{fake_server, inside, opened_file};
use crate::app::lsp_coordinator::{apply_lsp_edits_for_test, LspCoordinator, LspKind, Warns};
use crate::app::messages::Status;

/// A coordinator with an idle fake server for an Insert-mode buffer of `text`, the cursor at `at`.
struct Live {
    ws: Workspace,
    c: LspCoordinator,
    files: Files,
    /// The fake server's scheduler: the client lives while it does.
    _sched: crate::sched::Scheduler,
    /// `lsp.completion.autotrigger`.
    autotrigger: bool,
}

impl Live {
    fn new(text: &str, at: usize) -> Live {
        let mut ws = Workspace::new(text.as_bytes());
        ws.apply(&ruse_core::Command::EnterInsert);
        ws.place_focused_cursor(BytePos(at));
        let mut c = LspCoordinator::new(
            std::path::PathBuf::from("/"),
            crate::config::trust::Trusted::test(true),
        );
        let doc = ws.focused_buffer();
        let mut files = Files::new();
        opened_file(&mut files, doc, "/nonexistent-ruse-exit/a.rs");
        inside(&mut c, doc, &files);
        let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
        let rev = ws.focused().doc.revision();
        let script = crate::FakeServer::new().idle();
        fake_server(&mut c, &mut sched, &script, doc, rev);
        c.lsp.get_mut("rust-analyzer").unwrap().assume_ready();
        Live {
            ws,
            c,
            files,
            _sched: sched,
            autotrigger: true,
        }
    }

    /// `foo.` typed, its trigger request answered by `reply`.
    fn answered(reply: Value) -> Live {
        let mut l = Live::new("foo.\nbelow\n", 4);
        l.ask();
        l.reply(reply);
        l
    }

    /// The hidden state: an incomplete `width`/`window` reply at `foo.`, then `z` filters it to nothing
    /// while its re-request is in flight.
    fn hidden() -> Live {
        let mut l = Live::answered(incomplete(&["width", "window"]));
        assert_eq!(l.shown(), "width window");
        l.key(KeyEvent::from(KeyCode::Char('z')), Edit::Type("z"));
        assert!(
            l.c.completion.is_some() && l.shown().is_empty(),
            "hidden, live"
        );
        assert_eq!(l.asked(), 1, "asked again");
        l
    }

    /// Send a completion request at the cursor, as a trigger does.
    fn ask(&mut self) {
        let snap = self.ws.focused().doc.snapshot();
        let rev = self.ws.focused().doc.revision();
        let trigger = crate::lsp::protocol::Trigger::Char(".");
        self.c
            .request_completion(&self.ws, &self.files, snap.bytes(), rev, trigger);
        assert!(self.c.completion_req.is_some(), "the request went");
        // The fake server names no trigger character: `.` is one, as the probe's server's is.
        self.c.auto.triggers = vec![".".to_string()];
    }

    /// The reply to the latest request, read at the cursor now.
    fn reply(&mut self, reply: Value) {
        self.reply_as(Freshness::Current, reply);
    }

    /// The reply to the latest request, at `fresh` against the buffer now (`Behind`: it moved since).
    fn reply_as(&mut self, fresh: Freshness, reply: Value) {
        let rid = self.c.completion_req.expect("a request");
        self.c.pending.retain(|(_, r), _| *r != rid);
        let snap = self.ws.focused().doc.snapshot();
        let cur = self.ws.focused().view.cursor().0;
        let ins = LspCoordinator::insert_doc(&self.ws);
        self.c
            .ingest_completion(rid, fresh, reply.into(), cur, snap.bytes(), ins);
    }

    /// One key as the session runs it; whether the pum took it.
    fn key(&mut self, key: KeyEvent, edit: Edit) -> bool {
        let (mut recorded, mut status) = (Vec::new(), Status::default());
        let mut rec = |ws: &mut Workspace, ex| run_ex(ex, ws, &mut recorded);
        let took =
            self.c
                .on_completion_key(key, &mut self.ws, Warns::for_test(), &mut status, &mut rec);
        if took {
            return true;
        }
        let autotrigger = self.autotrigger;
        let insert = matches!(self.ws.focused().view.mode(), ruse_core::Mode::Insert);
        self.c
            .note_typed_key(key, &self.ws, &self.files, autotrigger, insert);
        let at = self.ws.focused().view.cursor().0;
        let bytes = self.ws.focused().doc.bytes().to_vec();
        let edit = match edit {
            Edit::Type(t) => Some((at, at, t)),
            Edit::Delete(n) => Some((at - n, at, "")),
            Edit::Move(to) => {
                self.ws.place_focused_cursor(BytePos(to));
                None
            }
            Edit::Leave => {
                self.ws.apply(&ruse_core::Command::EnterNormal);
                None
            }
        };
        if let Some((s, e, t)) = edit {
            assert!(apply_lsp_edits_for_test(
                &mut self.ws,
                &mut rec,
                vec![(BytePos(s), BytePos(e), t.to_string())]
            ));
            self.ws.place_focused_cursor(BytePos(s + t.len()));
        }
        assert!(bytes.len() < 64, "a short buffer");
        self.pass();
        false
    }

    /// The pass: leaving Insert mode drops completion, then the refilter.
    fn pass(&mut self) {
        let ins = LspCoordinator::insert_doc(&self.ws);
        self.c.drop_completion_outside_insert(ins);
        if std::mem::take(&mut self.c.refilter) {
            let snap = self.ws.focused().doc.snapshot();
            let rev = self.ws.focused().doc.revision();
            self.c
                .refilter_completion(&self.ws, &self.files, snap.bytes(), rev);
        }
    }

    /// The labels the menu shows ("" when hidden or closed).
    fn shown(&self) -> String {
        self.c
            .completion_view()
            .map(|(all, shown, ..)| {
                let labels: Vec<&str> = shown.iter().map(|&k| all[k].label.as_str()).collect();
                labels.join(" ")
            })
            .unwrap_or_default()
    }

    /// The completion requests in flight.
    fn asked(&self) -> usize {
        self.c
            .pending
            .values()
            .filter(|p| matches!(p.kind, LspKind::Completion))
            .count()
    }

    fn text(&self) -> String {
        String::from_utf8(self.ws.focused().doc.bytes().to_vec()).expect("UTF-8")
    }

    /// Whether completion is over: no menu, no request, no incomplete list re-queried.
    fn ended(&self) -> bool {
        self.c.completion.is_none() && self.c.completion_req.is_none() && !self.c.auto.incomplete
    }
}

/// What the editor does with a key the pum let go.
#[derive(Clone, Copy)]
enum Edit {
    Type(&'static str),
    Delete(usize),
    Move(usize),
    Leave,
}

fn incomplete(labels: &[&str]) -> Value {
    let items: Vec<Value> = labels.iter().map(|l| json!({ "label": l })).collect();
    json!({"isIncomplete": true, "items": items})
}

fn complete(labels: &[&str]) -> Value {
    let items: Vec<Value> = labels.iter().map(|l| json!({ "label": l })).collect();
    json!({"isIncomplete": false, "items": items})
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn plain(code: KeyCode) -> KeyEvent {
    KeyEvent::from(code)
}

/// The server's answer to every re-request in these tests.
fn again() -> Value {
    incomplete(&["zap", "zip", "width"])
}

#[cfg(unix)]
#[test]
fn on_a_hidden_menu_c_n_and_c_p_do_nothing_and_the_reply_shows_it() {
    for k in [ctrl('n'), ctrl('p')] {
        let mut l = Live::hidden();
        let rid = l.c.completion_req;
        assert!(l.key(k, Edit::Type("never")), "the menu takes it");
        assert_eq!(l.text(), "foo.z\nbelow\n", "no keyword completion");
        assert!(l.c.completion.is_some(), "completion goes on");
        assert_eq!(
            (l.asked(), l.c.completion_req),
            (1, rid),
            "the same request"
        );
        l.reply(again());
        assert_eq!(l.shown(), "zap zip", "the reply shows the menu");
    }
}

#[cfg(unix)]
#[test]
fn c_e_ends_completion_and_inserts_nothing_shown_or_hidden() {
    let shown = Live::answered(incomplete(&["width", "window"]));
    let empty = Live::answered(incomplete(&[]));
    let filtered = {
        let mut l = Live::answered(complete(&["width", "window"]));
        l.key(plain(KeyCode::Char('z')), Edit::Type("z"));
        assert!(l.c.completion.is_some() && l.shown().is_empty());
        l
    };
    for (what, mut l) in [
        ("hidden", Live::hidden()),
        ("shown", shown),
        ("empty reply", empty),
        ("complete, filtered to nothing", filtered),
    ] {
        let text = l.text();
        assert!(l.key(ctrl('e'), Edit::Type("b")), "{what}: taken");
        assert_eq!(l.text(), text, "{what}: nothing inserted");
        assert!(l.ended() && l.asked() == 0, "{what}: ended, cancelled");
    }
}

#[cfg(unix)]
#[test]
fn a_typed_char_on_a_live_incomplete_list_asks_again_and_the_reply_lists_every_item() {
    for (k, t) in [
        (plain(KeyCode::Tab), "\t"),
        (plain(KeyCode::Char(' ')), " "),
        (plain(KeyCode::Char('.')), "."),
    ] {
        for (what, mut l) in [
            ("hidden", Live::hidden()),
            ("empty reply", Live::answered(incomplete(&[]))),
            ("shown", Live::answered(incomplete(&["width", "window"]))),
        ] {
            if what == "shown" && k.code == KeyCode::Tab {
                continue; // ruse's `<Tab>` accepts a shown item (a recorded deviation)
            }
            let before = l.c.completion_req;
            assert!(!l.key(k, Edit::Type(t)), "{what} {t:?}: typed");
            assert!(l.c.completion.is_none(), "{what} {t:?}: the menu ended");
            assert_eq!(l.asked(), 1, "{what} {t:?}: asked again");
            assert_ne!(l.c.completion_req, before, "{what} {t:?}: a new request");
            l.reply(again());
            assert_eq!(l.shown(), "zap zip width", "{what} {t:?}: every item");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_delete_asks_again_only_for_a_reply_in_flight() {
    // Hidden, its re-request in flight: `<C-h>` and `<C-w>` delete the `z`, and the reply nvim would show is
    // asked for again at the new text.
    for k in [ctrl('h'), ctrl('w')] {
        let mut l = Live::hidden();
        let before = l.c.completion_req;
        assert!(!l.key(k, Edit::Delete(1)), "deletes");
        assert_eq!(l.text(), "foo.\nbelow\n");
        assert_eq!(l.asked(), 1);
        assert_ne!(l.c.completion_req, before, "asked again");
        l.reply(again());
        assert_eq!(l.shown(), "zap zip width");
    }
    // No request in flight (an empty reply, a shown settled list): a delete asks nothing.
    for k in [ctrl('h'), ctrl('w'), plain(KeyCode::Backspace)] {
        for mut l in [
            Live::answered(incomplete(&[])),
            Live::answered(incomplete(&["width", "window"])),
        ] {
            assert!(!l.key(k, Edit::Delete(1)));
            assert_eq!(l.text(), "foo\nbelow\n");
            assert!(l.asked() == 0 && l.shown().is_empty(), "nothing asked");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_key_that_leaves_the_row_drops_the_reply_and_the_list_is_asked_again_later() {
    // `<CR>` and `<Down>` on the hidden menu: not taken; nothing is asked from the new row, the request in
    // flight is the one nvim would not show (its row changed).
    for (k, edit) in [
        (plain(KeyCode::Enter), Edit::Type("\n")),
        (plain(KeyCode::Down), Edit::Move(6)),
    ] {
        let mut l = Live::hidden();
        let before = l.c.completion_req;
        assert!(!l.key(k, edit), "not taken");
        assert!(l.c.completion.is_none(), "the menu ended");
        assert_eq!(l.c.completion_req, before, "nothing asked from the new row");
        // The list is still incomplete: the next char typed asks again (nvim's `InsertCharPre`).
        assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
        assert_ne!(l.c.completion_req, before, "asked again");
        l.reply(incomplete(&["bad", "zap"]));
        assert_eq!(l.shown(), "bad");
    }
    // A shown menu ended by a cursor key (`<Left>`): the next char typed asks again.
    let mut l = Live::answered(incomplete(&["width", "window"]));
    assert!(!l.key(plain(KeyCode::Left), Edit::Move(3)));
    assert!(l.c.completion.is_none() && l.asked() == 0);
    assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
    assert_eq!(l.asked(), 1, "asked again");
}

#[cfg(unix)]
#[test]
fn without_autotrigger_the_re_querying_ends_with_the_menu() {
    let mut l = Live::answered(incomplete(&["width", "window"]));
    l.autotrigger = false;
    // Over the menu a keyword char still asks again (#2362).
    assert!(!l.key(plain(KeyCode::Char('w')), Edit::Type("w")));
    assert_eq!(l.asked(), 1);
    // A key that ends the menu ends completion: nvim has no `InsertCharPre` handler without autotrigger.
    assert!(!l.key(plain(KeyCode::Char(' ')), Edit::Type(" ")));
    assert!(l.ended() && l.asked() == 0);
}

#[cfg(unix)]
#[test]
fn esc_ends_completion_and_goes_on_and_c_y_accepts_a_shown_item() {
    for mut l in [
        Live::hidden(),
        Live::answered(incomplete(&["width", "window"])),
    ] {
        assert!(!l.key(plain(KeyCode::Esc), Edit::Leave), "goes on as typed");
        assert!(l.ended() && l.asked() == 0);
    }
    let mut l = Live::answered(incomplete(&["width", "window"]));
    assert!(l.key(ctrl('y'), Edit::Type("never")));
    assert_eq!(l.text(), "foo.width\nbelow\n");
    assert!(l.ended(), "an accept ends completion");
    // `<C-y>` with nothing shown is the editor's (`i_CTRL-Y`).
    let mut l = Live::answered(incomplete(&[]));
    assert!(!l.key(ctrl('y'), Edit::Type("b")));
}

#[cfg(unix)]
#[test]
fn a_complete_list_filtered_to_nothing_stays_live_until_a_key_ends_it() {
    let mut l = Live::answered(complete(&["width", "window"]));
    l.key(plain(KeyCode::Char('z')), Edit::Type("z"));
    assert!(l.c.completion.is_some() && l.shown().is_empty(), "hidden");
    assert!(l.key(ctrl('n'), Edit::Type("never")), "nothing to move to");
    assert_eq!(l.text(), "foo.z\nbelow\n");
    l.key(plain(KeyCode::Backspace), Edit::Delete(1));
    assert_eq!(
        l.shown(),
        "width window",
        "a Backspace shows the items again"
    );
    assert_eq!(l.asked(), 0, "a complete list asks nothing");
    l.key(plain(KeyCode::Char('z')), Edit::Type("z"));
    assert!(!l.key(plain(KeyCode::Char(' ')), Edit::Type(" ")));
    assert!(l.ended(), "a key that is no filter ends it");
    // A complete reply with no item at all ends at the next key typed.
    let mut l = Live::answered(complete(&[]));
    assert!(l.c.completion.is_some(), "live");
    assert!(l.key(ctrl('n'), Edit::Type("never")));
    assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
    assert!(l.ended());
}

/// nvim's reply callback ends the incomplete context (`Context.isIncomplete = false`) before its row
/// check (#2522 round 1). `<CR>` under the reply in flight: the reply lands off its row and is not shown
/// (here D-080 drops it too: the buffer moved), the context is over, and `b` asks nothing (probed: one
/// request in all).
#[cfg(unix)]
#[test]
fn a_reply_not_shown_off_its_row_ends_the_incomplete_context() {
    let mut l = Live::hidden();
    assert!(!l.key(plain(KeyCode::Enter), Edit::Type("\n")));
    assert_eq!(l.asked(), 1, "`<CR>` asks nothing; the reply is in flight");
    l.reply_as(Freshness::Behind, again());
    assert!(l.ended(), "the reply ended the context");
    assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
    assert_eq!(l.asked(), 0, "nvim asks nothing after an off-row reply");
}

/// On its row nvim shows the reply; when D-080 drops it (the buffer moved since) ruse asks again at this
/// revision, and the context goes on.
#[cfg(unix)]
#[test]
fn a_reply_dropped_on_its_row_is_asked_again() {
    let mut l = Live::hidden();
    let rid = l.c.completion_req;
    l.reply_as(Freshness::Behind, again());
    l.pass();
    assert_eq!(l.asked(), 1, "asked again");
    assert_ne!(l.c.completion_req, rid, "a new request");
    assert!(l.c.auto.incomplete, "the context goes on");
    l.reply(again());
    assert_eq!(l.shown(), "zap zip", "its reply shows the menu");
}

/// The other order (probed): the reply lands on its row first, matching nothing (hidden, still
/// incomplete), then `<CR>` and `b`: the context outlived the menu, so `b` asks again and its reply opens
/// the menu.
#[cfg(unix)]
#[test]
fn a_reply_shown_before_cr_keeps_the_context_for_the_next_char() {
    let mut l = Live::hidden();
    l.reply(incomplete(&["bad"]));
    assert!(l.c.completion.is_some() && l.shown().is_empty(), "hidden");
    assert!(!l.key(plain(KeyCode::Enter), Edit::Type("\n")));
    assert_eq!(l.asked(), 0);
    assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
    assert_eq!(l.asked(), 1, "`b` asks again");
    l.reply(incomplete(&["bad"]));
    assert_eq!(l.shown(), "bad");
}

/// An error reply to the latest request ends the context: nvim's callback runs with `err` too.
#[cfg(unix)]
#[test]
fn an_error_reply_ends_the_incomplete_context() {
    let mut l = Live::hidden();
    let rid = l.c.completion_req.expect("in flight");
    let key =
        l.c.pending
            .keys()
            .find(|(_, r)| *r == rid)
            .expect("pending")
            .0
            .clone();
    let polled = crate::lsp::client::Polled {
        errors: vec![(
            rid,
            json!({"code": -32801, "message": "content modified"}).into(),
        )],
        ..Default::default()
    };
    let doc = l.ws.focused_buffer();
    let mut drained = crate::app::lsp_coordinator::sync_poll::Drained::default();
    l.c.ingest(
        &l.ws,
        &key,
        polled,
        (doc, None),
        &mut Status::default(),
        &mut drained,
    );
    assert!(l.c.completion_req.is_none() && !l.c.auto.incomplete, "over");
    assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
    assert_eq!(l.asked(), 0, "nothing asked again");
}

/// `<C-y>` with nothing shown ends completion and is typed (probed: nvim cancels the request, `b` asks
/// nothing; `i_CTRL-Y` inserts the char above, the rig's `e`).
#[cfg(unix)]
#[test]
fn c_y_with_nothing_shown_ends_completion_and_is_typed() {
    for (what, mut l) in [
        ("hidden", Live::hidden()),
        ("empty reply", Live::answered(incomplete(&[]))),
    ] {
        assert!(!l.key(ctrl('y'), Edit::Type("e")), "{what}: typed");
        assert!(l.ended() && l.asked() == 0, "{what}: ended, cancelled");
        assert!(!l.key(plain(KeyCode::Char('b')), Edit::Type("b")));
        assert_eq!(l.asked(), 0, "{what}: `b` asks nothing");
    }
}

/// The same table through the session's key path (`popup_owns` before the editor, headless): what a key
/// the menu takes or lets go does to the buffer and the mode.
mod session {
    use crate::headless::Headless;
    use ruse_core::Mode;

    /// `qux` above and `below` under an Insert-mode line `x.`, a complete `width`/`window` menu open there.
    fn open() -> Headless {
        let mut h = Headless::vim("qux\nx.\nbelow\n");
        h.keys("jA");
        h.offer_words(&["width", "window"]);
        h
    }

    fn shown(h: &Headless) -> usize {
        h.session().lsp.completion_view().map_or(0, |v| v.1.len())
    }

    /// Type `keys`, then run the frame's pass (its live filter), as the loop does before it paints.
    fn press(h: &mut Headless, keys: &str) {
        h.keys(keys);
        let _ = h.screen();
    }

    /// `q` filters the menu to nothing: hidden, live. `<C-n>` and `<C-p>` move nothing and run no keyword
    /// completion (`i_CTRL-N` would complete `q` to `qux`); `<C-e>` ends it inserting nothing (`i_CTRL-E`
    /// would insert the `o` below).
    #[test]
    fn keys_on_a_hidden_menu_are_the_menus() {
        let mut h = open();
        press(&mut h, "q");
        assert!(h.session().lsp.completion_view().is_none(), "hidden");
        press(&mut h, "<C-n><C-p>");
        assert_eq!(h.text(), "qux\nx.q\nbelow\n", "no keyword completion");
        press(&mut h, "<BS>");
        assert_eq!(shown(&h), 2, "still live: a Backspace shows the items");
        press(&mut h, "q");
        press(&mut h, "<C-e>");
        assert_eq!(h.text(), "qux\nx.q\nbelow\n", "nothing inserted");
        // Completion is over: `<C-e>` is the editor's again.
        press(&mut h, "<C-e>");
        assert_eq!(h.text(), "qux\nx.qo\nbelow\n");
    }

    /// `<C-o>` leaves Insert mode (nvim's `InsertLeave` resets the context, probed: `<C-o>l` then `b` asks
    /// nothing), also when the Normal command after it is in the same batch, before the pass sees Insert
    /// mode again.
    #[test]
    fn c_o_ends_completion_with_its_command_in_one_batch() {
        let mut h = open();
        h.session_mut().ui_opts.autotrigger = true;
        h.session_mut().lsp.auto.incomplete = true;
        press(&mut h, "q");
        assert!(h.session().lsp.completion.is_some(), "hidden, live");
        press(&mut h, "<C-o>l");
        assert_eq!(h.mode(), Mode::Insert, "back in Insert mode");
        let lsp = &h.session().lsp;
        assert!(
            lsp.completion.is_none() && !lsp.auto.incomplete,
            "completion ended"
        );
    }

    /// On a shown menu `<C-e>` inserts nothing, `<C-y>` accepts, and `<Esc>` leaves Insert mode in one key.
    #[test]
    fn c_e_c_y_and_esc_on_a_shown_menu() {
        let mut h = open();
        h.keys("<C-e>");
        assert_eq!(h.text(), "qux\nx.\nbelow\n", "nothing inserted");
        let mut h = open();
        h.keys("<C-y>");
        assert_eq!(h.text(), "qux\nx.width\nbelow\n", "accepted");
        assert_eq!(h.mode(), Mode::Insert);
        let mut h = open();
        h.keys("<Esc>");
        assert_eq!(h.mode(), Mode::Normal, "one <Esc> leaves Insert");
        assert!(h.session().lsp.completion_view().is_none());
    }
}
