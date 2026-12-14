//! Applying a server `WorkspaceEdit` (rename, code action, server `workspace/applyEdit`) across files:
//! the per-entry checks (inside a trusted root, at the document version last sent, #1927/#1937), the
//! multi-file apply, and the reply to a server `workspace/applyEdit`.

use std::collections::HashMap;
use std::path::PathBuf;

use ruse_core::{BytePos, DocumentId, TransactionOrigin, Workspace};

use super::{apply_lsp_edits, LspCoordinator, Record};
use crate::app::dispatch::{open_file_into_buffer, Files, Highlighters};
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp;

/// Map UTF-16 `TextEdit`s to byte edits against `snap` (the document they apply to).
pub(super) fn to_byte_edits(
    snap: &ruse_core::DocumentSnapshot,
    ledits: Vec<lsp::protocol::LspTextEdit>,
) -> Vec<(BytePos, BytePos, String)> {
    let lines = lsp::model::LineStarts::new(snap);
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

/// Status shown when a `WorkspaceEdit` (rename, code action, server `workspace/applyEdit`) creates, renames
/// or deletes files and every check of its plan passes (RFC-0048 slice 1: none is applied yet), followed by
/// the operations it names, with code `lsp.edit_refused`.
pub(super) const FILE_OPS_EDIT: &str =
    "declined a server edit: it creates, renames or deletes files, which ruse does not apply yet";

/// The `failureReason` of a server `workspace/applyEdit` declined for its file operations (#1014).
pub(super) const FILE_OPS_REASON: &str =
    "the edit creates, renames or deletes files, which this client does not apply";

/// Status shown when a server `workspace/applyEdit` arrives with no user-triggered command pending (#1937).
pub(super) const UNSOLICITED_EDIT: &str = "declined a server edit: no command you ran is pending";

/// The `failureReason` of a server `workspace/applyEdit` declined as unsolicited (#1937).
pub(super) const UNSOLICITED_REASON: &str = "no user-triggered command is pending";

/// Status shown when a solicited server `workspace/applyEdit` has an entry that names no document version
/// for a buffer that changed since its command was sent (D-080 `Exact`, #2256), with code
/// `lsp.edit_stale`.
pub(super) const STALE_SERVER_EDIT: &str =
    "declined a server edit: the buffer changed since the command was run; run it again";

/// The `failureReason` of a server `workspace/applyEdit` declined as stale (#2256).
pub(super) const STALE_REASON: &str = "an entry names no version, and its document changed since the revision the server had when the command was sent";

/// Judge the entries of a solicited `WorkspaceEdit` that name no document version (the `changes` map, a
/// null version, or one below 1) each by its own file (#2256): an entry for a document open to the
/// server when the command was sent is given the version it had then (`sent`), and must still match
/// (`version_matches`: that version is still the one last sent, and the buffer unchanged since). `None`
/// when no entry was judged: every entry names a version (checked per entry when applied), or is for a
/// file the server did not have open (unchecked, as nvim leaves an unversioned entry); else whether
/// every judged entry matches.
pub(super) fn unversioned_fresh(
    edit: &[lsp::protocol::FileEdit],
    sent: &[(PathBuf, i64)],
    scope: &EditScope<'_>,
    ws: &Workspace,
) -> Option<bool> {
    let mut judged = false;
    for (doc, _) in edit {
        if doc.version.is_some_and(|v| v >= 1) {
            continue;
        }
        let Some(path) = lsp::uri_to_path(&doc.uri) else {
            continue;
        };
        let target = std::fs::canonicalize(&path).unwrap_or(path);
        let Some((_, version)) = sent.iter().find(|(p, _)| *p == target) else {
            continue;
        };
        if !version_matches(&holder(scope.lsp_docs, &target), ws, *version) {
            return Some(false);
        }
        judged = true;
    }
    judged.then_some(true)
}

/// What [`apply_workspace_edit`] did: files edited and edits applied, and the files skipped for each
/// cause — a URI that does not name a local file (#1936), a versioned entry whose document changed since
/// the edit was computed (#1927), a file outside every trusted root (#1937), or a file whose edits the
/// batch apply refused whole (overlapping, out of range or splitting a character, #774).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct EditOutcome {
    pub(super) files: usize,
    pub(super) edits: usize,
    pub(super) not_local: usize,
    pub(super) stale: usize,
    pub(super) outside: usize,
    pub(super) refused: usize,
}

impl EditOutcome {
    /// A status suffix naming the skipped files by cause, empty when none were.
    pub(super) fn skipped_note(&self) -> String {
        let mut note = String::new();
        if self.not_local > 0 {
            note += &format!(
                "; skipped {} file(s) not on the local file system",
                self.not_local
            );
        }
        if self.stale > 0 {
            note += &format!(
                "; skipped {} file(s) changed since the edit was computed",
                self.stale
            );
        }
        if self.outside > 0 {
            note += &format!(
                "; skipped {} file(s) outside the trusted workspace",
                self.outside
            );
        }
        if self.refused > 0 {
            note += &format!(
                "; could not apply the edits to {} file(s) (overlapping, out of range or too large)",
                self.refused
            );
        }
        note
    }

    /// The `failureReason` of a server `workspace/applyEdit` reply that skipped files, naming each cause;
    /// `None` when no entry was skipped.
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
        if self.outside > 0 {
            reasons.push(format!("{} outside the trusted workspace", self.outside));
        }
        if self.refused > 0 {
            reasons.push(format!(
                "the edits to {} file(s) could not be applied (overlapping, out of range or too large)",
                self.refused
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

/// Report a [`apply_workspace_edit`] result on the status line as `<verb>: N edit(s) across M file(s)`,
/// followed by a note for each cause of skipped files; a warning when any URI was not a local file
/// (#1936), coded `lsp.edit_refused` when a file's edits were refused (#774).
pub(super) fn report_workspace_edit(verb: &str, done: &EditOutcome, status: &mut Status) {
    let msg = format!(
        "{verb}: {} edit(s) across {} file(s){}",
        done.edits,
        done.files,
        done.skipped_note()
    );
    if done.refused > 0 {
        status.give(Msg::coded(
            Kind::Warning,
            msg,
            crate::codes::LSP_EDIT_REFUSED,
        ));
    } else if done.not_local > 0 {
        status.warn(msg);
    } else {
        status.info(msg);
    }
}

/// The reply to a server `workspace/applyEdit`: `Err(reason)` for one declined whole (unsolicited, or
/// stale), else what applying it did. `applied` is true only when no entry was skipped; otherwise
/// `failureReason` says why.
pub(super) fn server_edit_reply(done: Result<&EditOutcome, &str>) -> lsp::Opaque {
    let reason = match done {
        Err(reason) => Some(reason.to_string()),
        Ok(d) => d.failure_reason(),
    };
    lsp::protocol::apply_edit_result(reason.as_deref())
}

/// What a `WorkspaceEdit` may touch: the versions last sent per document (for the version check) and the
/// trusted roots its files must lie in — the working directory and the user's trusted roots (#1937) —
/// and the protected library set none of them may lie in (RFC-0045 R3), whatever the kill-switch.
pub(super) struct EditScope<'a> {
    pub(super) lsp_docs: &'a HashMap<DocumentId, super::doc_sync::LspDoc>,
    pub(super) roots: Vec<PathBuf>,
    pub(super) protected: &'a lsp::libraries::Protected,
}

impl LspCoordinator {
    /// The [`EditScope`] for a `WorkspaceEdit` applied now.
    pub(super) fn edit_scope(&self) -> EditScope<'_> {
        EditScope {
            lsp_docs: &self.lsp_docs,
            roots: std::iter::once(self.cwd.clone())
                .chain(self.trusted_roots.iter().cloned())
                .collect(),
            protected: &self.protected,
        }
    }
}

/// Which buffer holds the server's copy of the file at `target`.
pub(super) enum Holder<'a> {
    /// The file is not open to the server.
    None,
    /// The buffer whose text the server holds: on a URI two buffers share, the one not displaced (#2323).
    Buffer(DocumentId, &'a super::doc_sync::LspDoc),
    /// Every buffer on the URI is displaced (the holder was wiped): the server holds no buffer's text.
    Nobody,
}

pub(super) fn holder<'a>(
    lsp_docs: &'a HashMap<DocumentId, super::doc_sync::LspDoc>,
    target: &std::path::Path,
) -> Holder<'a> {
    let mut open = lsp_docs
        .iter()
        .filter(|(_, d)| lsp::uri_to_path(&d.uri).as_deref() == Some(target))
        .peekable();
    if open.peek().is_none() {
        return Holder::None;
    }
    open.find(|(_, d)| !d.displaced)
        .map_or(Holder::Nobody, |(id, d)| Holder::Buffer(*id, d))
}

/// Whether a `documentChanges` entry at `version` for the file at `target` still matches the document:
/// when the file is open to the server, `version` must name the text last sent for it by the buffer whose
/// text the server holds (#2323; with none holding it, nothing matches), either the version last sent or
/// an earlier one only a heal followed, which sent the same text again (#2318), and that buffer must be
/// unchanged since that send. A file never opened to the server has no sent version to compare, and a
/// version below 1 names none (the versions sent start at 1; nvim also leaves such a version unchecked).
pub(super) fn version_matches(held: &Holder<'_>, ws: &Workspace, version: i64) -> bool {
    if version < 1 {
        return true;
    }
    match held {
        Holder::None => true,
        Holder::Nobody => false,
        Holder::Buffer(id, d) => {
            (d.text_since..=d.version).contains(&version)
                && ruse_core::freshness(ws, *id, d.rev) == ruse_core::Freshness::Current
        }
    }
}

/// Why [`text_target`] skips a text entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Skip {
    NotLocal,
    Outside,
}

/// The file a text entry at `uri` edits, by the per-entry checks (#1936, #1937, RFC-0045 R3): a file that
/// is not local is skipped, never resolved against the cwd; one outside every trusted root of `scope`, a
/// dangling link or one under a missing directory included (`file_in_roots`), or in a dependency's source,
/// even under a trusted root that holds its cache (a trusted `~`), counts as outside. The resource-operation
/// planner's text check must refuse at least what this refuses (RFC-0048 R3).
pub(super) fn text_target(uri: &str, scope: &EditScope<'_>) -> Result<PathBuf, Skip> {
    let path = lsp::uri_to_path(uri).ok_or(Skip::NotLocal)?;
    let target = std::fs::canonicalize(&path).unwrap_or(path);
    if !crate::trust::file_in_roots(&target, scope.roots.iter().cloned())
        || scope.protected.holds(&target)
    {
        return Err(Skip::Outside);
    }
    Ok(target)
}

/// Apply a `WorkspaceEdit` (per-file UTF-16 `TextEdit`s) across every affected file. Each file is focused
/// in turn (reuse an open buffer, else open it), its edits are mapped to byte offsets against ITS OWN bytes,
/// and applied as one `Lsp`-origin undo group; then the original buffer is refocused. An entry whose URI
/// does not name a local file is skipped and counted, as is an entry for a file outside every trusted root
/// of `scope` or under a library location (RFC-0045 R3; it is never opened), as is a versioned
/// entry whose version no longer matches the document (`version_matches`), and a file whose edits the batch
/// apply refused whole is counted as refused, not edited (#774). Opened files
/// are modified buffers the user saves. Shared by rename and code-action apply. Must run AFTER render
/// (opening a buffer mutates `highlighters`). The edits to the buffer that was focused go through `rec`
/// (the trace, RFC-0020 R6); a trace follows one document, so the edits to other files are applied without
/// a record, as a cursor placed there is.
pub(super) fn apply_workspace_edit(
    edit: Vec<lsp::protocol::FileEdit>,
    scope: &EditScope<'_>,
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
        let target = match text_target(&doc.uri, scope) {
            Ok(target) => target,
            Err(Skip::NotLocal) => {
                done.not_local += 1;
                continue;
            }
            Err(Skip::Outside) => {
                done.outside += 1;
                continue;
            }
        };
        let held = holder(scope.lsp_docs, &target);
        if doc.version.is_some_and(|v| !version_matches(&held, ws, v)) {
            done.stale += 1;
            continue;
        }
        // The edit lands in the buffer whose text the server holds, the one it was computed against (on
        // a URI two buffers share, not merely the first buffer on the path, #2323). Otherwise the open
        // helper reuses a buffer already holding the file (#848); a file it could not open (read error,
        // or a recovery journal the user kept) is skipped rather than having its edits land in whatever
        // buffer happens to be focused.
        let focused = matches!(held, Holder::Buffer(id, _) if ws.focus_buffer(id));
        if !focused
            && open_file_into_buffer(&target.display().to_string(), ws, files, highlighters)
                .id
                .is_none()
        {
            continue;
        }
        let byte_edits = to_byte_edits(&ws.focused().doc.snapshot(), ledits);
        let n = byte_edits.len();
        if n == 0 {
            continue;
        }
        let applied = if ws.focused_buffer() == orig {
            apply_lsp_edits(ws, rec, byte_edits)
        } else {
            // An undo step of its own, as `apply_lsp_edits` makes one (#2350).
            ws.focused_doc_mut().sync_undo();
            ws.apply_edits(&byte_edits, TransactionOrigin::Lsp)
        };
        if applied {
            done.edits += n;
            done.files += 1;
        } else {
            done.refused += 1;
        }
    }
    ws.focus_buffer(orig);
    done
}
