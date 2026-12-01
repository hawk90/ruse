//! Applying a server `WorkspaceEdit` (rename, code action, server `workspace/applyEdit`) across files:
//! the per-entry checks (a local file, at the document version last sent, #1936/#1927), the multi-file
//! apply, and its status report.

use std::collections::HashMap;

use ruse_core::{BytePos, DocumentId, Revision, TransactionOrigin, Workspace};

use super::{apply_lsp_edits, Record};
use crate::app::dispatch::{open_file_into_buffer, Files, Highlighters};
use crate::app::messages::Status;
use crate::lsp;

/// Map UTF-16 `TextEdit`s to byte edits against `bytes` (the document they apply to).
pub(super) fn to_byte_edits(
    bytes: &[u8],
    ledits: Vec<lsp::protocol::LspTextEdit>,
) -> Vec<(BytePos, BytePos, String)> {
    let lines = lsp::model::LineStarts::new(bytes);
    ledits
        .into_iter()
        .map(|((sl, sc), (el, ec), text)| {
            (
                BytePos(lines.lsp_pos_to_byte(sl, sc)),
                BytePos(lines.lsp_pos_to_byte(el, ec)),
                text,
            )
        })
        .collect()
}

/// What [`apply_workspace_edit`] did: files edited and edits applied, and the files skipped for each
/// cause — a URI that does not name a local file (#1936), or a versioned entry whose document changed
/// since the edit was computed (#1927).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct EditOutcome {
    pub(super) files: usize,
    pub(super) edits: usize,
    pub(super) not_local: usize,
    pub(super) stale: usize,
}

impl EditOutcome {
    /// A status suffix naming the skipped files by cause, empty when none were.
    pub(super) fn skipped_note(&self) -> String {
        let mut note = String::new();
        if self.not_local > 0 {
            note.push_str(&format!(
                "; skipped {} file(s) not on the local file system",
                self.not_local
            ));
        }
        if self.stale > 0 {
            note.push_str(&format!(
                "; skipped {} file(s) changed since the edit was computed",
                self.stale
            ));
        }
        note
    }

    /// The `failureReason` of a server `workspace/applyEdit` reply that skipped files, naming each cause;
    /// `None` when every file applied.
    pub(super) fn failure_reason(&self) -> Option<String> {
        let mut reasons = Vec::new();
        if self.not_local > 0 {
            reasons.push(format!("{} edited file(s) not local", self.not_local));
        }
        if self.stale > 0 {
            reasons.push(format!(
                "{} document(s) changed since the edit was computed",
                self.stale
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

/// Whether a `documentChanges` entry at `version` for the file at `target` still matches the document:
/// when the file is open to the server, `version` must be the version last sent for it and the buffer
/// unchanged since that send. A file never opened to the server has no sent version to compare, and a
/// version below 1 names none (the versions sent start at 1; nvim also leaves such a version unchecked).
fn version_matches(
    lsp_docs: &HashMap<DocumentId, (String, i64, Revision)>,
    ws: &Workspace,
    target: &std::path::Path,
    version: i64,
) -> bool {
    if version < 1 {
        return true;
    }
    let Some((id, (_, sent, rev))) = lsp_docs
        .iter()
        .find(|(_, (uri, _, _))| lsp::uri_to_path(uri).as_deref() == Some(target))
    else {
        return true;
    };
    *sent == version && ws.document(*id).is_some_and(|d| d.revision() == *rev)
}

/// Apply a `WorkspaceEdit` (per-file UTF-16 `TextEdit`s) across every affected file. Each file is focused
/// in turn (reuse an open buffer, else open it), its edits are mapped to byte offsets against ITS OWN bytes,
/// and applied as one `Lsp`-origin undo group; then the original buffer is refocused. A versioned entry
/// whose version no longer matches the document (`version_matches`) is skipped and counted. Opened files
/// are modified buffers the user saves. Shared by rename and code-action apply. Must run AFTER render
/// (opening a buffer mutates `highlighters`). The edits to the buffer that was focused go through `rec`
/// (the trace, RFC-0020 R6); a trace follows one document, so the edits to other files are applied without
/// a record, as a cursor placed there is.
pub(super) fn apply_workspace_edit(
    edit: Vec<lsp::protocol::FileEdit>,
    lsp_docs: &HashMap<DocumentId, (String, i64, Revision)>,
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    rec: Record<'_>,
) -> EditOutcome {
    let mut done = EditOutcome::default();
    if edit.is_empty() {
        return done;
    }
    let orig = ws.focused_buffer();
    for (doc, ledits) in edit {
        // A file that is not local (#1936) is skipped and counted, never resolved against the cwd.
        let Some(path) = lsp::uri_to_path(&doc.uri) else {
            done.not_local += 1;
            continue;
        };
        let target = std::fs::canonicalize(&path).unwrap_or(path);
        if doc
            .version
            .is_some_and(|v| !version_matches(lsp_docs, ws, &target, v))
        {
            done.stale += 1;
            continue;
        }
        // The open helper reuses a buffer already holding the file (#848). A file it could not open
        // (read error, or a recovery journal the user kept) is skipped rather than having its edits
        // land in whatever buffer happens to be focused.
        let opened = open_file_into_buffer(&target.display().to_string(), ws, files, highlighters);
        if opened.id.is_none() {
            continue;
        }
        let bytes = ws.focused().doc.bytes().to_vec();
        let byte_edits = to_byte_edits(&bytes, ledits);
        done.edits += byte_edits.len();
        if ws.focused_buffer() == orig {
            apply_lsp_edits(ws, rec, byte_edits);
        } else {
            ws.apply_edits(&byte_edits, TransactionOrigin::Lsp);
        }
        done.files += 1;
    }
    ws.focus_buffer(orig);
    done
}

/// Report a [`apply_workspace_edit`] result on the status line as `<verb>: N edit(s) across M file(s)`,
/// followed by a note for each cause of skipped files: a warning when any URI was not a local file
/// (#1936), and a note when a versioned entry no longer matched its document (#1927).
pub(super) fn report_workspace_edit(verb: &str, done: &EditOutcome, status: &mut Status) {
    let msg = format!(
        "{verb}: {} edit(s) across {} file(s){}",
        done.edits,
        done.files,
        done.skipped_note()
    );
    if done.not_local > 0 {
        status.warn(msg);
    } else {
        status.info(msg);
    }
}
