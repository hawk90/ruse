//! #2418: a text-only `WorkspaceEdit` applies whole or not at all (`textOnlyTransactional`, D-093): every
//! check runs on every entry before any buffer changes, and the first entry that fails declines the edit
//! with its wire index.

use std::path::{Path, PathBuf};

use ruse_core::{DocumentId, Workspace};
use serde_json::json;

use super::super::resource_ops::Cause;
use super::super::tests::opened_file;
use super::super::LspCoordinator;
use super::{apply_workspace_edit, server_edit_reply, Applied, Buffers, TextOutcome};
use crate::app::dispatch::{run_ex, Files, Highlighters, ReadOnly};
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
        let c = LspCoordinator::new(cwd.clone(), true);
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

    fn apply(&mut self, edit: Vec<lsp::protocol::FileEdit>, read_only: &ReadOnly) -> TextOutcome {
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
    let done = r.apply(edit, &ReadOnly::default());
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
/// edited by an earlier entry, is not changed. `'readonly'` declines it too, as does a file buffer opened in
/// `ruse -R` mode before it was marked.
#[test]
fn a_buffer_that_may_not_change_declines_the_edit_wherever_it_is() {
    let mut r = Rig::new("lsp-2418-nomodifiable", "a\n", &[("b.rs", "b\n")]);
    let b = r.open("b.rs");
    let whole = vec![
        r.entry("a.rs", &[insert("A")]),
        r.entry("b.rs", &[insert("B")]),
    ];
    let edit = || whole.clone();
    let e = edit();
    r.ws.document_mut(b).unwrap().set_modifiable(false);
    let done = r.apply(e, &ReadOnly::default());
    assert_eq!(declined(&done), (1, Cause::NotModifiable));
    assert_eq!(r.texts(), ["a\n", "b\n"]);

    r.ws.document_mut(b).unwrap().set_modifiable(true);
    r.files.get_mut(&b).unwrap().read_only = true;
    let e = edit();
    let done = r.apply(e, &ReadOnly::default());
    assert_eq!(declined(&done), (1, Cause::ReadOnly));
    assert_eq!(r.texts(), ["a\n", "b\n"]);

    r.files.get_mut(&b).unwrap().read_only = false;
    let mut mode = ReadOnly::default();
    mode.mode = true;
    let e = edit();
    let done = r.apply(e, &mode);
    assert_eq!(
        declined(&done),
        (0, Cause::ReadOnly),
        "a.rs is new to the mode too"
    );
    assert_eq!(r.texts(), ["a\n", "b\n"]);

    let e = edit();
    let done = r.apply(e, &ReadOnly::default());
    assert_eq!(
        done,
        Ok(Applied {
            files: 2,
            edits: 2,
            aborted: None
        })
    );
    assert_eq!(r.texts(), ["Aa\n", "Bb\n"]);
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
        &ReadOnly::default(),
        &snapshot,
        &mut status,
        &mut |ws, ex| run_ex(ex, ws, &mut recorded),
    );
    assert_eq!(repaint, crate::app::repaint::Repaint::Now);
    assert_eq!(
        status.text(),
        "declined a server edit: change 1 (edit b.rs) is not a well-formed text edit"
    );
    assert_eq!(status.code(), Some(crate::codes::LSP_EDIT_REFUSED));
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
    let done = r.apply(edit, &ReadOnly::default());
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
/// order, one undo step each (the undo grouping is unchanged by #2418).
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
    let done = r.apply(edit, &ReadOnly::default());
    assert_eq!(declined(&done), (2, Cause::Refused));
    assert_eq!(r.texts()[0], "ab\n", "nothing applied");

    let edit = vec![
        r.entry("a.rs", &[insert("1")]),
        r.entry("a.rs", &[((0, 1), (0, 1), "2".to_string())]),
    ];
    let done = r.apply(edit, &ReadOnly::default());
    assert_eq!(
        done,
        Ok(Applied {
            files: 1,
            edits: 2,
            aborted: None
        })
    );
    assert_eq!(r.texts()[0], "12ab\n");
    r.ws.apply(&ruse_core::Command::Undo);
    assert_eq!(r.texts()[0], "1ab\n", "each entry is one undo step");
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
    r.c.apply_code_action(
        &action,
        &mut r.ws,
        &mut r.files,
        &mut Highlighters::new(),
        &ReadOnly::default(),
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
