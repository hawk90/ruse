//! #2418: a text-only `WorkspaceEdit` applies whole or not at all (`textOnlyTransactional`, D-093): every
//! check runs on every entry before any buffer changes, and the first entry that fails declines the edit
//! with its wire index.

use std::path::{Path, PathBuf};

use ruse_core::{DocumentId, Workspace};
use serde_json::json;

use super::super::resource_ops::Cause;
use super::super::tests::opened_file;
use super::super::LspCoordinator;
use super::{
    apply_workspace_edit, report_workspace_edit, server_edit_reply, Applied, Buffers, TextOutcome,
};
use crate::app::dispatch::{run_ex, Files, Highlighters, ReadOnly, W10};
use crate::app::messages::Status;
use crate::lsp::{self, protocol::EditTarget, protocol::LspTextEdit};

/// A working directory with a focused buffer on `a.rs` (text `a_text`, not on disk) and, on disk, the
/// files `others` with their texts.
struct Rig {
    _dir: crate::TestDir,
    cwd: PathBuf,
    ws: Workspace,
    files: Files,
    c: LspCoordinator,
    a: DocumentId,
}

impl Rig {
    fn new(tag: &str, a_text: &str, others: &[(&str, &str)]) -> Rig {
        let dir = crate::TestDir::new(tag);
        let cwd = std::fs::canonicalize(dir.join(".")).unwrap();
        for (name, text) in others {
            std::fs::write(cwd.join(name), text).unwrap();
        }
        let ws = Workspace::new(a_text.as_bytes());
        let a = ws.focused_buffer();
        let mut files = Files::new();
        opened_file(&mut files, a, &cwd.join("a.rs").display().to_string());
        let c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        Rig {
            _dir: dir,
            cwd,
            ws,
            files,
            c,
            a,
        }
    }

    fn uri(&self, name: &str) -> String {
        lsp::path_to_uri(&self.cwd.join(name))
    }

    /// An unversioned entry for `name` with `edits`.
    fn entry(&self, name: &str, edits: &[LspTextEdit]) -> lsp::protocol::FileEdit {
        let target = EditTarget {
            uri: self.uri(name),
            version: None,
        };
        (target, edits.to_vec())
    }

    fn apply(
        &mut self,
        edit: Vec<lsp::protocol::FileEdit>,
        read_only: &mut ReadOnly,
    ) -> TextOutcome {
        let mut highlighters = Highlighters::new();
        let mut recorded = Vec::new();
        let mut bufs = Buffers {
            ws: &mut self.ws,
            files: &mut self.files,
            highlighters: &mut highlighters,
            read_only,
        };
        apply_workspace_edit(edit, &self.c.edit_scope(), &mut bufs, &mut |ws, ex| {
            run_ex(ex, ws, &mut recorded)
        })
    }

    /// Every buffer's text, in buffer order.
    fn texts(&self) -> Vec<String> {
        self.ws
            .buffers()
            .iter()
            .map(|b| String::from_utf8_lossy(self.ws.document(b.id).unwrap().bytes()).into_owned())
            .collect()
    }

    /// The buffer on `name`, opening the file.
    fn open(&mut self, name: &str) -> DocumentId {
        let mut highlighters = Highlighters::new();
        let id = crate::app::dispatch::open_file_into_buffer(
            &self.cwd.join(name).display().to_string(),
            &mut self.ws,
            &mut self.files,
            &mut highlighters,
        )
        .id
        .expect("opened");
        self.ws.focus_buffer(self.a);
        id
    }
}

fn insert(text: &str) -> LspTextEdit {
    ((0, 0), (0, 0), text.to_string())
}

/// The cause and index an outcome was declined with.
fn declined(done: &TextOutcome) -> (usize, Cause) {
    let r = done.as_ref().expect_err("declined");
    (r.index, r.cause)
}

/// B1: a file that cannot be opened (no read permission) declines the edit, where it was skipped and the
/// reply said `applied: true`; the other files are not edited.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_opened_declines_the_edit() {
    use std::os::unix::fs::PermissionsExt;
    let mut r = Rig::new(
        "lsp-2418-unopenable",
        "a\n",
        &[("b.rs", "b\n"), ("c.rs", "c\n")],
    );
    let b = r.cwd.join("b.rs");
    std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&b).is_ok() {
        // Running as root: nothing is unreadable.
        return;
    }
    let edit = vec![
        r.entry("a.rs", &[insert("A")]),
        r.entry("b.rs", &[insert("B")]),
        r.entry("c.rs", &[insert("C")]),
    ];
    let done = r.apply(edit, &mut ReadOnly::default());
    std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(declined(&done), (1, Cause::Unopenable));
    assert_eq!(r.texts(), ["a\n"], "no buffer edited, c.rs not opened");
    let reply = server_edit_reply(Ok(&done));
    assert_eq!(
        reply,
        json!({"applied": false, "failedChange": 1,
               "failureReason": "change 1 (edit b.rs) names a file that could not be opened"})
    );
    assert_eq!(r.ws.focused_buffer(), r.a);
}

/// B2: a buffer that is not the focused one and is `'nomodifiable'` declines the edit; the focused buffer,
/// edited by an earlier entry, is not changed.
#[test]
fn a_buffer_that_may_not_change_declines_the_edit_wherever_it_is() {
    let mut r = Rig::new("lsp-2418-nomodifiable", "a\n", &[("b.rs", "b\n")]);
    let b = r.open("b.rs");
    let whole = vec![
        r.entry("a.rs", &[insert("A")]),
        r.entry("b.rs", &[insert("B")]),
    ];
    r.ws.document_mut(b).unwrap().set_modifiable(false);
    let done = r.apply(whole.clone(), &mut ReadOnly::default());
    assert_eq!(declined(&done), (1, Cause::NotModifiable));
    assert_eq!(r.texts(), ["a\n", "b\n"]);

    r.ws.document_mut(b).unwrap().set_modifiable(true);
    let done = r.apply(whole, &mut ReadOnly::default());
    assert_eq!(
        done,
        Ok(Applied {
            files: 2,
            edits: 2,
            warned: 0,
            aborted: None
        })
    );
    assert_eq!(r.texts(), ["Aa\n", "Bb\n"]);
}

/// D-093: a `'readonly'` buffer does not decline the edit: it is applied, and W10 is given once per buffer
/// the edit changes that was unmodified and had not warned, focused or not, and for a file the edit opens
/// under `ruse -R`; not again while modified (nvim v0.13.0, probed, while its current buffer is unmodified).
/// Judged by the edited buffer: b.rs warns though entry 0 modified the focused a.rs first, where nvim's
/// `curbufIsChanged()` gives none (a recorded deviation, D-093).
#[test]
fn a_readonly_buffer_takes_the_edit_and_warns_once() {
    let mut r = Rig::new("lsp-2418-readonly", "a\n", &[("b.rs", "b\n")]);
    let b = r.open("b.rs");
    r.files.get_mut(&b).unwrap().read_only = true;
    let mut ro = ReadOnly::default();
    let edit = |r: &Rig| {
        vec![
            r.entry("a.rs", &[insert("A")]),
            r.entry("b.rs", &[insert("B")]),
        ]
    };
    let done = r.apply(edit(&r), &mut ro);
    assert_eq!(
        done,
        Ok(Applied {
            files: 2,
            edits: 2,
            warned: 1,
            aborted: None
        })
    );
    assert_eq!(r.texts(), ["Aa\n", "Bb\n"]);
    assert_eq!(server_edit_reply(Ok(&done)), json!({"applied": true}));
    let mut status = Status::default();
    report_workspace_edit("renamed", &done, &mut status);
    assert_eq!(status.text(), W10, "W10 is what the status shows");
    assert_eq!(status.code(), Some(crate::ui::codes::W10));

    // b.rs is modified now: no second W10 (nvim's `b_did_warn` and `curbufIsChanged`).
    let done = r.apply(edit(&r), &mut ro);
    assert_eq!(done.as_ref().map(|d| d.warned), Ok(0));
    assert_eq!(r.texts(), ["AAa\n", "BBb\n"]);
    // Setting 'readonly' again lets a change warn again, but not one to a modified buffer (probed).
    ro.set(&mut r.files, b, true);
    let done = r.apply(edit(&r), &mut ro);
    assert_eq!(done.as_ref().map(|d| d.warned), Ok(0));

    // `ruse -R`: a file the edit opens is read-only from the start, and so is a.rs, not yet marked.
    let mut r = Rig::new("lsp-2418-readonly-mode", "a\n", &[("b.rs", "b\n")]);
    let mut mode = ReadOnly::default();
    mode.mode = true;
    let done = r.apply(edit(&r), &mut mode);
    assert_eq!(done.as_ref().map(|d| (d.files, d.warned)), Ok((2, 2)));
    assert_eq!(r.texts(), ["Aa\n", "Bb\n"]);
}

/// A solicited server `workspace/applyEdit` into a `'readonly'` buffer applies, replies `applied: true`,
/// and leaves W10 on the status (D-093).
#[test]
fn a_server_edit_into_a_readonly_buffer_applies_with_w10() {
    let mut r = Rig::new("lsp-2418-readonly-server", "a\n", &[("b.rs", "b\n")]);
    let b = r.open("b.rs");
    r.files.get_mut(&b).unwrap().read_only = true;
    let edit = vec![r.entry("b.rs", &[insert("B")])].into();
    r.c.pending_server_edits
        .push(super::super::solicit::ServerEdit {
            key: "fake".into(),
            reply_id: json!(1).into(),
            edit,
            sent: Some(Vec::new()),
        });
    let mut status = Status::default();
    let mut recorded = Vec::new();
    let snapshot = r.ws.focused().doc.bytes().to_vec();
    let repaint = r.c.apply_pending(
        &mut r.ws,
        &mut r.files,
        &mut Highlighters::new(),
        &mut ReadOnly::default(),
        &snapshot,
        &mut status,
        &mut |ws, ex| run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(repaint, crate::app::repaint::Repaint::Now);
    assert_eq!(r.texts(), ["a\n", "Bb\n"]);
    assert_eq!(status.text(), W10);
}

/// #2563: a formatting reply into a `'readonly'` buffer is applied with W10, once, after its report, as any
/// server edit is (one apply, `apply_checked`). nvim v0.13.0 (probed, `vim.lsp.buf.format` on a buffer with
/// `'readonly'` set): the edit applies, `v:warningmsg` is W10; a second format gives none.
#[test]
fn a_format_reply_into_a_readonly_buffer_applies_with_w10() {
    let mut r = Rig::new("lsp-2563-format-ro", "a\n", &[]);
    r.files.get_mut(&r.a).unwrap().read_only = true;
    let mut ro = ReadOnly::default();
    let format = |r: &mut Rig, ro: &mut ReadOnly| {
        r.c.queue_format_edits(&r.ws, vec![insert("F")]);
        let mut status = Status::default();
        let mut recorded = Vec::new();
        let snapshot = r.ws.focused().doc.bytes().to_vec();
        let repaint = r.c.apply_pending(
            &mut r.ws,
            &mut r.files,
            &mut Highlighters::new(),
            ro,
            &snapshot,
            &mut status,
            &mut |ws, ex| run_ex(ex, ws, &mut recorded),
        );
        assert_eq!(repaint, crate::app::repaint::Repaint::Now);
        status
    };
    let status = format(&mut r, &mut ro);
    assert_eq!(r.texts(), ["Fa\n"]);
    assert_eq!(status.text(), W10, "W10 is what the status shows");
    assert_eq!(status.code(), Some(crate::ui::codes::W10));
    // The buffer is modified now: the next format warns no more (nvim's `b_did_warn`).
    let status = format(&mut r, &mut ro);
    assert_eq!(r.texts(), ["FFa\n"]);
    assert_eq!(status.text(), "formatted");
}

/// A code action picked by a key that edits the focused `'readonly'` buffer warns once: the key's own W10
/// (`ReadOnly::warn`) does not repeat the edit's.
#[test]
fn a_key_whose_edit_warned_does_not_warn_again() {
    let mut r = Rig::new("lsp-2418-readonly-key", "a\n", &[]);
    r.files.get_mut(&r.a).unwrap().read_only = true;
    let mut ro = ReadOnly::default();
    let watched = ro.watch(&r.ws, &r.files);
    assert!(watched.is_some());
    let action = lsp::protocol::CodeAction {
        title: "Fix".into(),
        edit: vec![r.entry("a.rs", &[insert("A")])].into(),
        command: None,
    };
    let mut status = Status::default();
    let mut recorded = Vec::new();
    r.c.actions_listed_now(&r.ws);
    r.c.apply_code_action(
        &action,
        &mut r.ws,
        &mut r.files,
        &mut Highlighters::new(),
        &mut ro,
        &mut status,
        &mut |ws, ex| run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(r.texts(), ["Aa\n"]);
    assert_eq!(status.text(), W10);
    let before = status.serial();
    ro.warn(watched, &r.ws, &mut status);
    assert_eq!(status.serial(), before, "no second W10");
}

/// A third entry for one file is checked against the text the first two leave, not the first alone: the
/// scratch copy takes each entry it checks, so the check sees what the apply will (review, #2418).
#[test]
fn a_third_entry_for_a_file_is_checked_against_the_text_the_second_leaves() {
    let mut r = Rig::new("lsp-2418-third", "aa", &[]);
    let edit = vec![
        r.entry("a.rs", &[((0, 0), (0, 0), String::new())]),
        r.entry("a.rs", &[insert("a")]),
        r.entry("a.rs", &[((0, 0), (0, 3), String::new())]),
    ];
    let done = r.apply(edit, &mut ReadOnly::default());
    assert_eq!(
        done,
        Ok(Applied {
            files: 1,
            edits: 3,
            warned: 0,
            aborted: None
        })
    );
    assert_eq!(
        r.texts(),
        [""],
        "the third deletes the three characters the second leaves"
    );
}

/// An entry with no edits changes nothing and is not checked: an edit with one beside a valid entry applies
/// (`applied: true`), as nvim takes it.
#[test]
fn an_entry_with_no_edits_does_not_decline_the_edit() {
    let mut r = Rig::new("lsp-2418-empty-entry", "a\n", &[]);
    let outside = lsp::path_to_uri(Path::new("/nonexistent-ruse-2418/o.rs"));
    let edit = vec![
        (
            EditTarget {
                uri: outside,
                version: None,
            },
            Vec::new(),
        ),
        r.entry("a.rs", &[insert("A")]),
    ];
    let done = r.apply(edit, &mut ReadOnly::default());
    assert_eq!(server_edit_reply(Ok(&done)), json!({"applied": true}));
    assert_eq!(r.texts(), ["Aa\n"]);
}

/// B3: a server `workspace/applyEdit` with one malformed `TextEdit` in an entry is declined whole: the
/// well-formed edits of that entry and of the others are not applied, and the reply names the entry.
#[test]
fn a_malformed_text_edit_declines_the_server_edit_whole() {
    let mut r = Rig::new("lsp-2418-malformed", "a\n", &[("b.rs", "b\n")]);
    let te = |t: &str| json!({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": t});
    let doc = |name: &str| json!({"uri": r.uri(name), "version": null});
    let params = json!({"edit": {"documentChanges": [
        {"textDocument": doc("a.rs"), "edits": [te("A")]},
        {"textDocument": doc("b.rs"), "edits": [te("B"), {"range": {"start": {"line": 0, "character": 0}}, "newText": "C"}]}
    ]}});
    let edit = lsp::protocol::parse_apply_edit(&params.into());
    r.c.pending_server_edits
        .push(super::super::solicit::ServerEdit {
            key: "fake".into(),
            reply_id: json!(1).into(),
            edit: edit.clone(),
            sent: Some(Vec::new()),
        });
    let mut status = Status::default();
    let mut recorded = Vec::new();
    let snapshot = r.ws.focused().doc.bytes().to_vec();
    let repaint = r.c.apply_pending(
        &mut r.ws,
        &mut r.files,
        &mut Highlighters::new(),
        &mut ReadOnly::default(),
        &snapshot,
        &mut status,
        &mut |ws, ex| run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(repaint, crate::app::repaint::Repaint::Now);
    assert_eq!(
        status.text(),
        "declined a server edit: change 1 (edit b.rs) is not a well-formed text edit"
    );
    assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
    assert_eq!(r.texts(), ["a\n"], "nothing applied, b.rs not opened");
    let lsp::protocol::WorkspaceEdit::Malformed { index, uri } = edit else {
        panic!("{edit:?}");
    };
    let reply = super::malformed_edit(index, uri, &r.cwd, &mut Status::default());
    assert_eq!(reply["failedChange"], json!(1), "{reply:?}");
    assert_eq!(reply["applied"], json!(false), "{reply:?}");
}

/// B4: `failedChange` is the index the server sent: an entry with no edits before the failing one keeps
/// its place, on the text path and on the resource-operation path.
#[test]
fn failed_change_is_the_index_the_server_sent() {
    let mut r = Rig::new("lsp-2418-index", "a\n", &[("b.rs", "b\n")]);
    let outside = lsp::path_to_uri(Path::new("/nonexistent-ruse-2418/o.rs"));
    let te = json!({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "X"});
    let doc = |uri: &str| json!({"uri": uri, "version": null});
    let text = json!({"edit": {"documentChanges": [
        {"textDocument": doc(&r.uri("b.rs")), "edits": []},
        {"textDocument": doc(&r.uri("a.rs")), "edits": [te]},
        {"textDocument": doc(&outside), "edits": [te]}
    ]}});
    let lsp::protocol::WorkspaceEdit::Text(edit) = lsp::protocol::parse_apply_edit(&text.into())
    else {
        panic!("text only");
    };
    let done = r.apply(edit, &mut ReadOnly::default());
    assert_eq!(declined(&done), (2, Cause::Outside));
    assert_eq!(server_edit_reply(Ok(&done))["failedChange"], json!(2));
    assert_eq!(r.texts(), ["a\n"]);

    let ops = json!({"edit": {"documentChanges": [
        {"textDocument": doc(&r.uri("b.rs")), "edits": []},
        {"kind": "create", "uri": outside}
    ]}});
    let lsp::protocol::WorkspaceEdit::Resources(changes) =
        lsp::protocol::parse_apply_edit(&ops.into())
    else {
        panic!("resource operations");
    };
    let reply =
        r.c.decline_resource_ops(&changes, &r.ws, &r.files, &mut Status::default());
    assert_eq!(reply["failedChange"], json!(1), "{reply:?}");
}

/// A file named by two entries: the second is checked against the text the first leaves (a scratch copy),
/// so an entry that only fails there declines the edit before anything applies; two that both apply land in
/// order, as one undo step (#2561).
#[test]
fn a_second_entry_for_a_file_is_checked_against_the_text_the_first_leaves() {
    let mut r = Rig::new("lsp-2418-twice", "ab\n", &[("b.rs", "b\n")]);
    // Against `ab`, (0,5) clamps to the line end and the insert at (0,3) touches the replacement's end;
    // after `xyz` is inserted, the insert falls inside the replaced range.
    let first = [insert("xyz")];
    let second = [
        ((0, 0), (0, 5), "Q".to_string()),
        ((0, 3), (0, 3), "I".to_string()),
    ];
    let edit = vec![
        r.entry("b.rs", &[insert("B")]),
        r.entry("a.rs", &first),
        r.entry("a.rs", &second),
    ];
    let done = r.apply(edit, &mut ReadOnly::default());
    assert_eq!(declined(&done), (2, Cause::Refused));
    assert_eq!(r.texts()[0], "ab\n", "nothing applied");

    let edit = vec![
        r.entry("a.rs", &[insert("1")]),
        r.entry("a.rs", &[((0, 1), (0, 1), "2".to_string())]),
    ];
    let done = r.apply(edit, &mut ReadOnly::default());
    assert_eq!(
        done,
        Ok(Applied {
            files: 1,
            edits: 2,
            warned: 0,
            aborted: None
        })
    );
    assert_eq!(r.texts()[0], "12ab\n");
    r.ws.apply(&ruse_core::Command::Undo);
    assert_eq!(r.texts()[0], "ab\n", "both entries are one undo step");
}

/// #2561: every entry of one workspace edit for one buffer is one undo step in it, as nvim v0.13.0 makes
/// them (probed with `vim.lsp.util.apply_workspace_edit`, headless: two `documentChanges` entries for one
/// file, the same interleaved with another file's (`a, b, a`), a `changes` map, one file under two URIs in
/// a `changes` map, and a second entry editing what the first inserted each take one `undotree().seq_cur`
/// step, and one `u` restores the file; an edit after a typed change is a step of its own). Each buffer keeps
/// its own step, the focused one through the trace (one recorded sync, so a replay groups as the session
/// did), and a typed change before the edit stays its own step.
#[test]
fn one_workspace_edits_entries_for_one_file_are_one_undo_step() {
    use ruse_core::{Command, ExCmd};
    let edits = |json: serde_json::Value| {
        let lsp::protocol::WorkspaceEdit::Text(edit) =
            lsp::protocol::parse_apply_edit(&json!({ "edit": json }).into())
        else {
            panic!("a text edit");
        };
        edit
    };
    let range = |l: u32, c0: u32, c1: u32, t: &str| {
        json!({"range": {"start": {"line": l, "character": c0}, "end": {"line": l, "character": c1}},
            "newText": t})
    };
    let forms = |r: &Rig| {
        let (a, b) = (r.uri("a.rs"), r.uri("b.rs"));
        let entry = |uri: &str, e: serde_json::Value| json!({"textDocument": {"uri": uri, "version": null}, "edits": [e]});
        vec![
            (
                "documentChanges a, a",
                json!({"documentChanges": [
                entry(&a, range(0, 0, 3, "ONE")), entry(&a, range(1, 0, 5, "THREE"))]}),
            ),
            (
                "documentChanges a, b, a",
                json!({"documentChanges": [
                entry(&a, range(0, 0, 3, "ONE")), entry(&b, range(0, 0, 3, "BEE")),
                entry(&a, range(1, 0, 5, "THREE"))]}),
            ),
            (
                "changes",
                json!({"changes": {a.clone(): [range(0, 0, 3, "ONE"), range(1, 0, 5, "THREE")]}}),
            ),
            (
                "an entry over the first's text",
                json!({"documentChanges": [
                entry(&a, range(0, 0, 0, "X")), entry(&a, range(0, 0, 1, "YY"))]}),
            ),
            (
                "changes, one file under two URIs",
                json!({"changes": {
                a.clone(): [range(0, 0, 3, "ONE")],
                a.replace("/a.rs", "/./a.rs"): [range(1, 0, 5, "THREE")]}}),
            ),
        ]
    };
    for form in 0..5 {
        let mut r = Rig::new("lsp-2561", "one two\nthree four\n", &[("b.rs", "bee\n")]);
        let (what, json) = forms(&r).swap_remove(form);
        // A typed change first: it stays its own step.
        r.ws.apply(&Command::EnterInsert);
        r.ws.apply(&Command::InsertChar('>'));
        r.ws.apply(&Command::EnterNormal);
        r.ws.focused_doc_mut().sync_undo();
        let typed = r.texts()[0].clone();
        let edit = edits(json);
        let mut recorded = Vec::new();
        let mut highlighters = Highlighters::new();
        let mut read_only = ReadOnly::default();
        let mut bufs = Buffers {
            ws: &mut r.ws,
            files: &mut r.files,
            highlighters: &mut highlighters,
            read_only: &mut read_only,
        };
        let done = apply_workspace_edit(edit, &r.c.edit_scope(), &mut bufs, &mut |ws, ex| {
            run_ex(ex, ws, &mut recorded)
        });
        assert!(
            matches!(done, Ok(Applied { aborted: None, .. })),
            "{what}: {done:?}"
        );
        let syncs = recorded
            .iter()
            .filter(|c| matches!(c, Command::Ex(ExCmd::UndoSync)))
            .count();
        assert!(
            syncs <= 1,
            "{what}: one sync for the focused buffer, {recorded:?}"
        );
        let applied = r.texts()[0].clone();
        // The trace replays to the same text and the same one undo step.
        let mut replay = Workspace::new(typed.as_bytes());
        for c in &recorded {
            let Command::Ex(ex) = c else { continue };
            replay.apply_ex(ex);
        }
        let text = |w: &Workspace| String::from_utf8_lossy(w.focused().doc.bytes()).into_owned();
        assert_eq!(text(&replay), applied, "{what}: the replay");
        replay.apply(&Command::Undo);
        assert_eq!(text(&replay), typed, "{what}: the replay's one step");
        assert_ne!(applied, typed, "{what}: applied");
        r.ws.apply(&Command::Undo);
        assert_eq!(
            r.texts()[0],
            typed,
            "{what}: one `u` undoes the whole edit, not the typed change"
        );
        r.ws.apply(&Command::Redo);
        assert_eq!(r.texts()[0], applied, "{what}: one redo applies it again");
        if r.ws.buffers().len() > 1 {
            assert_eq!(r.texts()[1], "BEE\n", "{what}");
            let b = r.ws.buffers()[1].id;
            r.ws.focus_buffer(b);
            r.ws.apply(&Command::Undo);
            assert_eq!(r.texts()[1], "bee\n", "{what}: b's own step");
            r.ws.focus_buffer(r.a);
        }
    }
}

/// #2561 in a buffer the edit does not start in: two entries for an opened, unfocused file are one step
/// there too (the apply syncs that buffer once, not through the trace).
#[test]
fn two_entries_for_an_unfocused_file_are_one_undo_step() {
    let mut r = Rig::new("lsp-2561-unfocused", "a\n", &[("b.rs", "b\n")]);
    let b = r.open("b.rs");
    let edit = vec![
        r.entry("b.rs", &[insert("1")]),
        r.entry("a.rs", &[insert("A")]),
        r.entry("b.rs", &[((0, 1), (0, 1), "2".to_string())]),
    ];
    assert!(matches!(
        r.apply(edit, &mut ReadOnly::default()),
        Ok(Applied { aborted: None, .. })
    ));
    assert_eq!(r.texts(), ["Aa\n", "12b\n"]);
    r.ws.focus_buffer(b);
    r.ws.apply(&ruse_core::Command::Undo);
    assert_eq!(r.texts()[1], "b\n", "both of b's entries are one step");
}

/// A picked code action whose inline edit is declined does not run its command: the command expects the
/// edit's text (as for an edit with file operations, RFC-0048).
#[test]
fn a_code_action_whose_edit_is_declined_runs_no_command() {
    let mut r = Rig::new("lsp-2418-action", "a\n", &[]);
    let outside = lsp::path_to_uri(Path::new("/nonexistent-ruse-2418/o.rs"));
    let action = lsp::protocol::CodeAction {
        title: "Fix".into(),
        edit: vec![
            r.entry("a.rs", &[insert("A")]),
            (
                EditTarget {
                    uri: outside,
                    version: None,
                },
                vec![insert("O")],
            ),
        ]
        .into(),
        command: Some(("fix.it".into(), json!([]).into())),
    };
    let mut status = Status::default();
    let mut recorded = Vec::new();
    r.c.actions_listed_now(&r.ws);
    r.c.apply_code_action(
        &action,
        &mut r.ws,
        &mut r.files,
        &mut Highlighters::new(),
        &mut ReadOnly::default(),
        &mut status,
        &mut |ws, ex| run_ex(ex, ws, &mut recorded),
    );
    // Had the command been tried, the status would say why it was not sent (no server here).
    assert_eq!(
        status.text(),
        "declined a server edit: change 1 (edit /nonexistent-ruse-2418/o.rs) is outside the trusted workspace"
    );
    assert_eq!(r.texts(), ["a\n"]);
    assert!(r.c.pending.is_empty() && r.c.tasks().running().count() == 0);
}

/// The check phase is exact (the review's probe, #2418). For random multi-entry edits over two
/// files (the focused one and an opened one), in both caret gravities, with multibyte, astral, CR and
/// empty texts: a checked edit never aborts in the apply, a declined one changes nothing, and the outcome
/// equals a per-entry apply that maps each entry's UTF-16 positions against the live text at that moment.
mod check_is_exact {
    use super::*;
    use proptest::prelude::*;
    use ruse_core::{CaretGravity, TransactionOrigin};

    fn chunk() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![Just("a"), Just("é"), Just("\n"), Just("\r"), Just("😀")],
            0..6,
        )
        .prop_map(|v| v.concat())
    }

    fn ledit() -> impl Strategy<Value = LspTextEdit> {
        (0u32..3, 0u32..5, 0u32..3, 0u32..5, chunk())
            .prop_map(|(sl, sc, el, ec, t)| ((sl, sc), (el, ec), t))
    }

    proptest! {
        // 64 cases, unscaled: the deep tier has no room for its 16x (#2807). The deterministic tests and
        // the committed seeds pin the check/apply mutants; no env var reaches `cases`, so raise it to widen.
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]
        #[test]
        fn a_checked_edit_applies_as_entries_applied_in_turn(
            a_text in chunk(),
            b_text in chunk(),
            emacs in any::<bool>(),
            entries in proptest::collection::vec(
                (any::<bool>(), proptest::collection::vec(ledit(), 0..3)), 1..4),
        ) {
            let mut r = Rig::new("lsp-2418-exact", &a_text, &[("b.rs", &b_text)]);
            if emacs {
                r.ws.set_caret_gravity(CaretGravity::BetweenChar);
            }
            let b = r.open("b.rs");
            let a = r.a;
            // The reference: the same buffers, each entry applied against the live text.
            let mut refw = Workspace::new(r.ws.document(a).unwrap().bytes());
            if emacs {
                refw.set_caret_gravity(CaretGravity::BetweenChar);
            }
            let ra = refw.focused_buffer();
            let rb = refw.add_buffer(r.ws.document(b).unwrap().bytes().to_vec(), Some("b.rs".into()));
            let before = r.texts();
            let mut ref_ok = true;
            for (on_a, edits) in &entries {
                if edits.is_empty() {
                    continue;
                }
                refw.focus_buffer(if *on_a { ra } else { rb });
                let snap = refw.focused().doc.snapshot();
                let be = super::super::to_byte_edits(&snap, edits.clone());
                refw.focused_doc_mut().sync_undo();
                if !refw.apply_edits(&be, TransactionOrigin::Lsp) {
                    ref_ok = false;
                    break;
                }
            }
            let edit: Vec<_> = entries
                .iter()
                .map(|(on_a, e)| r.entry(if *on_a { "a.rs" } else { "b.rs" }, e))
                .collect();
            let done = r.apply(edit, &mut ReadOnly::default());
            match &done {
                Ok(applied) => {
                    prop_assert!(applied.aborted.is_none(), "aborted after the check: {done:?}");
                    prop_assert!(ref_ok, "checked, but a per-entry apply refuses");
                    let want = vec![
                        String::from_utf8_lossy(refw.document(ra).unwrap().bytes()).into_owned(),
                        String::from_utf8_lossy(refw.document(rb).unwrap().bytes()).into_owned(),
                    ];
                    prop_assert_eq!(r.texts(), want);
                }
                Err(refusal) => {
                    prop_assert_eq!(r.texts(), before, "declined, yet changed");
                    prop_assert_eq!(refusal.cause, Cause::Refused);
                    prop_assert!(!ref_ok, "declined, yet a per-entry apply takes it: {refusal:?}");
                }
            }
        }
    }
}

/// `.` after a server edit repeats the last change typed, not the edit, and the edit is its own undo step
/// (nvim v0.13.0, probed: `0x`, a two-entry `apply_workspace_edit`, then `.` deletes the next char). A
/// server edit never passes through the input engines, so it is no repeatable change in either profile.
#[test]
fn dot_after_a_server_edit_repeats_the_typed_change() {
    let mut h = crate::headless::Headless::vim("one two\nthree four\n");
    h.keys("0x");
    assert!(h.lsp_edits(&[(7, 12, "THREE")]));
    h.keys(".");
    assert_eq!(h.text(), "e two\nTHREE four\n");
    h.keys("u");
    assert_eq!(
        h.text(),
        "ne two\nTHREE four\n",
        "`u` takes back the repeat"
    );
    h.keys("u");
    assert_eq!(
        h.text(),
        "ne two\nthree four\n",
        "then the server edit, whole"
    );
}
