//! The one place server-supplied edits are applied (D-093): a server `WorkspaceEdit` with text only (rename,
//! code action, server `workspace/applyEdit`) across files, a formatting reply and a completion accept with
//! its `additionalTextEdits` in the focused buffer. Each is checked whole before any buffer changes (for a
//! workspace edit: local, inside a trusted root, at the document version last sent, a buffer that opens;
//! for every one: a buffer that may change and edits that apply, #1927/#1936/#1937/#2418), giving a
//! [`Checked`] edit, which only this module builds; then [`apply_checked`], the only apply, changes the
//! buffers and gives W10 for each `'readonly'` buffer it changed (#2563). Also the reply to a server
//! `workspace/applyEdit`.

use std::collections::HashMap;
use std::path::PathBuf;

use ruse_core::{BytePos, DocumentId, EditorState, ExCmd, ExOutcome, TransactionOrigin, Workspace};

use super::resource_ops::{show, Cause, Entry, FsProbe, LocalFs, Refusal};
use super::{LspCoordinator, Record};
use crate::app::dispatch::{open_file_into_buffer, Files, Highlighters, ReadOnly, W10};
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
    for (doc, edits) in edit {
        // An entry with no edits changes nothing, so it is not judged (#2418).
        if edits.is_empty() || doc.version.is_some_and(|v| v >= 1) {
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

/// What applying a checked text-only `WorkspaceEdit` did: the files it edited and the edits applied, the
/// `'readonly'` buffers it gave W10 (nvim applies an edit to a `'readonly'` buffer, and warns as for any
/// first change to it, D-093), and `aborted` when an entry did not apply after every check passed (the
/// checks are exactly the apply's, so this is not expected; the entries before it stay applied, as `abort`
/// allows).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Applied {
    pub(super) files: usize,
    pub(super) edits: usize,
    pub(super) warned: usize,
    pub(super) aborted: Option<Refusal>,
}

/// What a text-only `WorkspaceEdit` came to (#2418): applied whole, or declined whole by the first entry
/// that failed a check, nothing changed.
pub(super) type TextOutcome = Result<Applied, Refusal>;

/// Report a text-only `WorkspaceEdit` on the status line: `<verb>: N edit(s) across M file(s)`, or, coded
/// `lsp.edit_refused`, the entry that declined it and why; then W10 for each `'readonly'` buffer it
/// changed ([`warn_read_only`]).
pub(super) fn report_workspace_edit(verb: &str, done: &TextOutcome, status: &mut Status) {
    match done {
        Ok(Applied {
            files,
            edits,
            aborted: None,
            ..
        }) => status.info(format!("{verb}: {edits} edit(s) across {files} file(s)")),
        Ok(Applied {
            files,
            edits,
            aborted: Some(r),
            ..
        }) => status.give(Msg::coded(
            Kind::Error,
            format!("{verb}: {edits} edit(s) across {files} file(s), then stopped: {r}"),
            crate::ui::codes::LSP_EDIT_REFUSED,
        )),
        Err(r) => status.give(Msg::coded(
            Kind::Warning,
            format!("{DECLINED}: {r}"),
            crate::ui::codes::LSP_EDIT_REFUSED,
        )),
    }
    warn_read_only(done, status);
}

/// W10 once for each `'readonly'` buffer an applied edit changed, after the edit's own report, so the
/// status shows it (nvim gives W10 per buffer as the edit changes it, D-093).
pub(super) fn warn_read_only(done: &TextOutcome, status: &mut Status) {
    if let Ok(applied) = done {
        for _ in 0..applied.warned {
            status.warn(W10);
        }
    }
}

/// Decline a text-only edit whose entry at `index` cannot be read (#2418): the status names it, and the
/// reply for a server `workspace/applyEdit` (the callers that answer no request drop it).
pub(super) fn malformed_edit(
    index: usize,
    uri: Option<String>,
    cwd: &std::path::Path,
    status: &mut Status,
) -> lsp::Opaque {
    let change = match uri {
        Some(uri) => format!("edit {}", show(&uri, cwd, &LocalFs)),
        None => "edit with no document".into(),
    };
    let done = Err(Refusal {
        index,
        change,
        cause: Cause::Malformed,
    });
    report_workspace_edit("", &done, status);
    server_edit_reply(Ok(&done))
}

/// The prefix of the status that names the entry declining an edit (as `decline_resource_ops` words it).
pub(super) const DECLINED: &str = "declined a server edit";

/// The reply to a server `workspace/applyEdit`: `Err(reason)` for one declined whole before its entries
/// were checked (unsolicited, or stale), else what the text-only edit came to: `applied: true` only when
/// every entry applied; a declined one names the entry (`failedChange`, the index the server sent) and why.
pub(super) fn server_edit_reply(done: Result<&TextOutcome, &str>) -> lsp::Opaque {
    match done {
        Err(reason) => lsp::protocol::apply_edit_result(Some(reason)),
        Ok(Ok(Applied { aborted: None, .. })) => lsp::protocol::apply_edit_result(None),
        Ok(
            Ok(Applied {
                aborted: Some(r), ..
            })
            | Err(r),
        ) => lsp::protocol::apply_edit_failed(&r.to_string(), r.index),
    }
}

/// What a `WorkspaceEdit` may touch: the versions last sent per document (for the version check) and the
/// trusted roots its files must lie in — the working directory and the user's trusted roots (#1937) —
/// and the protected library set none of them may lie in (RFC-0045 R3), whatever the kill-switch.
pub(super) struct EditScope<'a> {
    pub(super) lsp_docs: &'a HashMap<DocumentId, super::doc_sync::LspDoc>,
    pub(super) roots: Vec<PathBuf>,
    pub(super) protected: &'a lsp::libraries::Protected,
    /// The working directory, to show an entry's path relative to it.
    pub(super) cwd: &'a std::path::Path,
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
            cwd: &self.cwd,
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

/// The file a text entry at `uri` edits, by the checks that need no buffer (#1936, #1937, RFC-0045 R3), over
/// the file system as `probe` sees it (#2418, RFC-0048 R11: a remote agent runs it where the files are): a
/// file that is not local is refused ([`Cause::NotLocal`]), never resolved against the cwd; one outside every
/// trusted root of `scope`, a dangling link or one under a missing directory included (`file_in_roots`), is
/// [`Cause::Outside`]; one in a dependency's source, even under a trusted root that holds its cache (a
/// trusted `~`), is [`Cause::Protected`]. The resource-operation planner's text check must refuse at least
/// what this refuses (RFC-0048 R3).
pub(super) fn text_target_in(
    uri: &str,
    scope: &EditScope<'_>,
    probe: &dyn FsProbe,
) -> Result<PathBuf, Cause> {
    let path = lsp::uri_to_path(uri).ok_or(Cause::NotLocal)?;
    let canon = |p: &std::path::Path| probe.canonicalize(p);
    let target = canon(&path).unwrap_or(path);
    let is_link = |p: &std::path::Path| probe.entry(p) == Some(Entry::Link);
    if !crate::config::trust::file_in_roots_with(
        &target,
        scope.roots.iter().cloned(),
        &canon,
        &is_link,
    ) {
        return Err(Cause::Outside);
    }
    if scope.protected.holds_with(&target, &canon) {
        return Err(Cause::Protected);
    }
    Ok(target)
}

/// A text-only `WorkspaceEdit` that passed every check ([`check_workspace_edit`]): per entry with edits, in
/// order, the buffer it edits and its edits in that buffer's bytes as they will be when it applies.
pub(super) struct Checked {
    entries: Vec<Ready>,
}

struct Ready {
    index: usize,
    doc: DocumentId,
    edits: Vec<(BytePos, BytePos, String)>,
}

/// Where the check phase opens and reads the buffers of an edit.
pub(super) struct Buffers<'a> {
    pub(super) ws: &'a mut Workspace,
    pub(super) files: &'a mut Files,
    pub(super) highlighters: &'a mut Highlighters,
    pub(super) read_only: &'a mut ReadOnly,
}

/// Check a text-only `WorkspaceEdit` whole before any buffer changes (#2418, `textOnlyTransactional`). The
/// checks that need no buffer run on every entry first, so an edit declined by one opens no file: a local
/// file (#1936), inside a trusted root and outside the protected set (#1937, RFC-0045 R3), through `probe`;
/// a versioned entry at the version last sent (#1927), and any entry for a file open to the server only in
/// displaced buffers declined (#2583). Then each entry's buffer is found (the one whose text the server
/// holds, #2323) or its file opened (#848), and checked: opened, `'modifiable'` (a `'readonly'`
/// buffer is edited, with W10, as nvim does, D-093), and its edits a batch the core takes ([`ruse_core::batch_applies`]) against the text they
/// will meet: the buffer's, or for a file named by an earlier entry too, the text those entries leave
/// (applied to a scratch copy with the same caret gravity). The first entry that fails declines the edit:
/// no buffer is changed, though a file opened before the failing entry stays open. An entry with no edits
/// changes nothing and is not checked. The original buffer is focused again either way.
pub(super) fn check_workspace_edit(
    edit: Vec<lsp::protocol::FileEdit>,
    scope: &EditScope<'_>,
    probe: &dyn FsProbe,
    bufs: &mut Buffers<'_>,
) -> Result<Checked, Refusal> {
    let refusal = |index: usize, uri: &str, cause| Refusal {
        index,
        change: format!("edit {}", show(uri, scope.cwd, probe)),
        cause,
    };
    let mut targets = Vec::with_capacity(edit.len());
    for (index, (doc, ledits)) in edit.into_iter().enumerate() {
        if ledits.is_empty() {
            continue;
        }
        let target =
            text_target_in(&doc.uri, scope, probe).map_err(|c| refusal(index, &doc.uri, c))?;
        let holds = holder(scope.lsp_docs, &target);
        // The edit lands only in the buffer whose text the server holds, the one it was computed against
        // (on a URI two buffers share, not merely the first buffer on the path, #2323). With none holding
        // it (`Nobody`: the holder was wiped and every other buffer on the URI is displaced), no buffer has
        // the text the edit was computed against, so the entry is declined whatever its version (#2583); a
        // versioned one is declined by the same rule in `version_matches`.
        let held = match holds {
            Holder::Nobody => return Err(refusal(index, &doc.uri, Cause::Stale)),
            Holder::Buffer(id, _) => Some(id),
            Holder::None => None,
        };
        if doc
            .version
            .is_some_and(|v| !version_matches(&holds, bufs.ws, v))
        {
            return Err(refusal(index, &doc.uri, Cause::Stale));
        }
        targets.push((index, doc.uri, target, held, ledits));
    }
    let orig = bufs.ws.focused_buffer();
    let checked = check_buffers(targets, bufs, &refusal);
    bufs.ws.focus_buffer(orig);
    checked
}

/// An entry past the checks that need no buffer: its index, URI, file, the buffer whose text the server
/// holds (if any) and its edits.
type Target = (
    usize,
    String,
    PathBuf,
    Option<DocumentId>,
    Vec<lsp::protocol::LspTextEdit>,
);

/// The buffer half of [`check_workspace_edit`]: each entry's buffer focused (opened when no buffer holds
/// it), then checked.
fn check_buffers(
    targets: Vec<Target>,
    bufs: &mut Buffers<'_>,
    refusal: &dyn Fn(usize, &str, Cause) -> Refusal,
) -> Result<Checked, Refusal> {
    let mut entries: Vec<Ready> = Vec::with_capacity(targets.len());
    // A copy of each buffer named by more than one entry, with the entries checked so far applied.
    let mut scratch: HashMap<DocumentId, EditorState> = HashMap::new();
    for (index, uri, target, held, ledits) in targets {
        let ws = &mut *bufs.ws;
        let focused = held.is_some_and(|id| ws.focus_buffer(id));
        if !focused
            && open_file_into_buffer(
                &target.display().to_string(),
                ws,
                bufs.files,
                bufs.highlighters,
            )
            .id
            .is_none()
        {
            return Err(refusal(index, &uri, Cause::Unopenable));
        }
        let id = ws.focused_buffer();
        let pane = ws.focused();
        if !pane.doc.is_modifiable() {
            return Err(refusal(index, &uri, Cause::NotModifiable));
        }
        let earlier: Vec<&Ready> = entries.iter().filter(|r| r.doc == id).collect();
        let edits = if earlier.is_empty() {
            let edits = to_byte_edits(&pane.doc.snapshot(), ledits);
            if !ruse_core::batch_applies(pane.doc.bytes(), &edits) {
                return Err(refusal(index, &uri, Cause::Refused));
            }
            edits
        } else {
            let st = scratch.entry(id).or_insert_with(|| {
                let mut st = EditorState::new(pane.doc.bytes().to_vec());
                st.set_caret_gravity(pane.view.caret_gravity());
                for r in &earlier {
                    st.apply_edits(&r.edits, TransactionOrigin::Lsp);
                }
                st
            });
            let edits = to_byte_edits(&st.doc().snapshot(), ledits);
            if !ruse_core::batch_applies(st.doc().bytes(), &edits) {
                return Err(refusal(index, &uri, Cause::Refused));
            }
            st.apply_edits(&edits, TransactionOrigin::Lsp);
            edits
        };
        entries.push(Ready {
            index,
            doc: id,
            edits,
        });
    }
    Ok(Checked { entries })
}

/// What the apply reads to give W10 (D-093, #2563): each buffer's file and its `'readonly'` state.
pub(crate) struct Warns<'a> {
    pub(crate) files: &'a Files,
    pub(crate) read_only: &'a mut ReadOnly,
}

#[cfg(test)]
impl Warns<'static> {
    /// No buffer `'readonly'`, for a test (leaked: a few bytes per test).
    pub(crate) fn for_test() -> Warns<'static> {
        Warns {
            files: Box::leak(Box::default()),
            read_only: Box::leak(Box::default()),
        }
    }
}

/// Check server edits to the focused buffer, already in its bytes (a formatting reply, a completion accept
/// with its `additionalTextEdits`), as [`check_workspace_edit`] checks an entry: the buffer is
/// `'modifiable'` ([`Cause::NotModifiable`]) and the edits are a batch the core takes
/// ([`ruse_core::batch_applies`], else [`Cause::Refused`]).
pub(super) fn check_focused(
    ws: &Workspace,
    edits: Vec<(BytePos, BytePos, String)>,
) -> Result<Checked, Cause> {
    let pane = ws.focused();
    if !pane.doc.is_modifiable() {
        return Err(Cause::NotModifiable);
    }
    if !ruse_core::batch_applies(pane.doc.bytes(), &edits) {
        return Err(Cause::Refused);
    }
    Ok(Checked {
        entries: vec![Ready {
            index: 0,
            doc: ws.focused_buffer(),
            edits,
        }],
    })
}

/// Check, then apply, server edits to the focused buffer ([`check_focused`], [`apply_checked`]): what the
/// apply did, or the cause the check declined them for, nothing changed.
pub(super) fn apply_focused_edits(
    edits: Vec<(BytePos, BytePos, String)>,
    ws: &mut Workspace,
    warns: Warns<'_>,
    rec: Record<'_>,
) -> Result<Applied, Cause> {
    let checked = check_focused(ws, edits)?;
    Ok(apply_checked(checked, ws, warns, rec))
}

/// [`apply_focused_edits`] for the headless stand-in for a server's reply (`Headless::lsp_edits`): whether
/// every edit applied; W10 as for a server's ([`warn_read_only`]).
pub(crate) fn apply_server_edits(
    edits: Vec<(BytePos, BytePos, String)>,
    ws: &mut Workspace,
    warns: Warns<'_>,
    status: &mut Status,
    rec: Record<'_>,
) -> bool {
    match apply_focused_edits(edits, ws, warns, rec) {
        Ok(applied) => {
            let whole = applied.aborted.is_none();
            warn_read_only(&Ok(applied), status);
            whole
        }
        Err(_) => false,
    }
}

/// Apply one batch of byte edits to the focused buffer as an `Lsp`-origin change, through the trace
/// (`ex_edits`, RFC-0020 R6). Whether the batch applied (`apply_edits` refuses a bad one whole). Only
/// [`apply_checked`] calls it: it is private to this module, and the tests reach it only through the
/// `#[cfg(test)]` wrapper [`apply_lsp_edits_for_test`], so no other path can apply server edits unchecked.
///
/// With `step`, the batch starts an undo step of its own (#2350): the undo sync runs only before a typed
/// key, and two batches share the `Lsp` origin, so with no key between them they would join. nvim 0.13
/// applies each reply in a main-loop wake of its own, and so in an undo block of its own. Emacs joins two
/// batches applied with no command between them until its 10 s boundary timer runs; the Emacs profile does
/// not (one server reply is one undo step in both profiles). Without `step` it joins the step before: a
/// later entry of one workspace edit for the same buffer (#2561). The sync is recorded, so a replay undoes
/// as the session did.
fn apply_lsp_edits(
    ws: &mut Workspace,
    rec: Record<'_>,
    edits: Vec<(BytePos, BytePos, String)>,
    step: bool,
) -> bool {
    if step && !ws.focused().doc.history().is_synced() {
        rec(ws, ExCmd::UndoSync);
    }
    let ex = ExCmd::Edits {
        origin: TransactionOrigin::Lsp,
        edits,
    };
    rec(ws, ex) == ExOutcome::Applied(true)
}

/// Test-only entry to [`apply_lsp_edits`], which tests use to type an edit as a reply would; it does not
/// exist outside the tests.
#[cfg(test)]
pub(super) fn apply_lsp_edits_for_test(
    ws: &mut Workspace,
    rec: Record<'_>,
    edits: Vec<(BytePos, BytePos, String)>,
) -> bool {
    apply_lsp_edits(ws, rec, edits, true)
}

/// The only apply of server-supplied edits: a [`Checked`] edit, all its entries for one buffer as one
/// `Lsp`-origin undo step in that buffer (#2561: nvim v0.13.0 applies a workspace edit in one main-loop
/// wake, so one undo block per buffer, whatever the entries' order or form: `documentChanges` or
/// `changes`, versioned or not, from a rename, a code action or `workspace/applyEdit`); no undo step spans
/// buffers. Each entry stays a change (a revision) of its own. Then the original buffer is focused again.
/// Opened files are modified buffers the user saves. The edits to the buffer that was focused go through
/// `rec` (the trace, RFC-0020 R6); a trace follows one document, so the edits to other files are applied
/// without a record, as a cursor placed there is. Then each `'readonly'` buffer it changed that was
/// unmodified and had not warned yet gives W10 ([`Applied::warned`], the rule a key's change follows,
/// `ReadOnly::watch`), as nvim warns on any change to it (D-093; a formatting reply too, #2563). Must run
/// AFTER render (opening a buffer mutates `highlighters`).
pub(super) fn apply_checked(
    checked: Checked,
    ws: &mut Workspace,
    warns: Warns<'_>,
    rec: Record<'_>,
) -> Applied {
    // Each buffer the edit names, with whether it was modified and its revision before the apply.
    let mut before: Vec<(DocumentId, bool, ruse_core::Revision)> = Vec::new();
    for r in &checked.entries {
        if let (false, Some(doc)) = (
            before.iter().any(|(id, ..)| *id == r.doc),
            ws.document(r.doc),
        ) {
            before.push((r.doc, doc.is_modified(), doc.revision()));
        }
    }
    let orig = ws.focused_buffer();
    let mut done = Applied::default();
    let mut files: Vec<DocumentId> = Vec::new();
    for Ready { index, doc, edits } in checked.entries {
        ws.focus_buffer(doc);
        let n = edits.len();
        // The buffer's first entry starts its undo step (#2350); a later one joins it (#2561).
        let step = !files.contains(&doc);
        let applied = if doc == orig {
            apply_lsp_edits(ws, rec, edits, step)
        } else {
            if step {
                ws.focused_doc_mut().sync_undo();
            }
            ws.apply_edits(&edits, TransactionOrigin::Lsp)
        };
        if !applied {
            done.aborted = Some(Refusal {
                index,
                change: "edit".into(),
                cause: Cause::Refused,
            });
            break;
        }
        done.edits += n;
        if !files.contains(&doc) {
            files.push(doc);
        }
    }
    done.files = files.len();
    ws.focus_buffer(orig);
    for (id, modified, rev) in before {
        let changed = ws.document(id).is_some_and(|d| d.revision() != rev);
        if changed && warns.read_only.warns_on_change(warns.files, id, modified) {
            done.warned += 1;
        }
    }
    done
}

/// Check, then apply, a text-only `WorkspaceEdit` (rename, code action, server `workspace/applyEdit`): all
/// of it, or none of it ([`check_workspace_edit`], [`apply_checked`]) against the local file system.
pub(super) fn apply_workspace_edit(
    edit: Vec<lsp::protocol::FileEdit>,
    scope: &EditScope<'_>,
    bufs: &mut Buffers<'_>,
    rec: Record<'_>,
) -> TextOutcome {
    let checked = check_workspace_edit(edit, scope, &LocalFs, bufs)?;
    let warns = Warns {
        files: bufs.files,
        read_only: bufs.read_only,
    };
    Ok(apply_checked(checked, bufs.ws, warns, rec))
}

/// [`apply_workspace_edit`] with no buffer `'readonly'`, for a test.
#[cfg(test)]
pub(super) fn apply_edit_for_test(
    edit: Vec<lsp::protocol::FileEdit>,
    scope: &EditScope<'_>,
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    rec: Record<'_>,
) -> TextOutcome {
    let mut read_only = ReadOnly::default();
    let mut bufs = Buffers {
        ws,
        files,
        highlighters,
        read_only: &mut read_only,
    };
    apply_workspace_edit(edit, scope, &mut bufs, rec)
}

#[cfg(test)]
mod tests;
