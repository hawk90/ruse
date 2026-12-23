---
doc: rfc
project: ruse
title: "RFC-0048: LSP resource operations: create, rename and delete files from a workspace edit, checked whole before any is applied"
summary: >
  A `WorkspaceEdit` that creates, renames or deletes files is declined whole today (#1014), and
  `resourceOperations` is not advertised, so rust-analyzer refuses to rename a module or to offer "Create
  module" (measured: JSON-RPC -32803). This RFC applies the three operations for an edit that answers a
  command the user ran: the whole edit is checked first (trusted roots, the protected library set, the
  option semantics, open buffers), any failure declines all of it, then the changes run in order and stop at
  the first I/O failure. A renamed buffer keeps its document, undo and journal; a modified buffer is never
  deleted or overwritten; a delete or an overwrite asks once. Each kind is advertised only by the slice that
  applies it.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/lsp.md
  - ../../design/persistence-and-recovery.md
  - ../accepted/RFC-0045-language-server-workspace-folders.md
  - ../accepted/RFC-0047-milestone-hygiene-pass.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
---

# RFC-0048: LSP resource operations: create, rename and delete files from a workspace edit, checked whole before any is applied

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted 2026-12-13 by the maintainer, Q1-Q6 decided as recommended
  ([§ Open questions](#open-questions)). R1, R7 and Q1 amended 2026-12-19 by D-093
  ([§ Amendment](#amendment-text-only-edits-apply-whole-d-093-2418)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-090](../../../spec/DECISIONS.md) (decided)
- **Issues:** #2365 (v0.2.15), split from #1019. Builds on #1014 (honest capabilities, the whole-edit
  decline), #1937 (user-action correlation and the root check), #1927 / #2256 (version checks), #2329
  (protected library locations, RFC-0045 R3), #2249 / #2010 (the edit window and its deadline).

## Summary

ruse applies a `WorkspaceEdit` (a rename reply, a picked code action's inline edit, a solicited server
`workspace/applyEdit`) as text edits to buffers. An edit with a `CreateFile`, `RenameFile` or `DeleteFile`
entry is declined whole. This RFC applies those entries. It keeps three rules that exist today: only an edit
that answers a command the user ran is applied; no path outside the trusted roots or inside the protected
library set is touched; the server's intended state is never half-applied without saying so. It adds:

1. a **preflight** that checks every change of the edit, in order, against a virtual view of the file system
   before anything is touched; any failure declines the whole edit;
2. **sequential execution** that stops at the first I/O failure and reports exactly what was done (no
   rollback);
3. **open-buffer rules**: a renamed file's buffer is re-pointed and keeps its document id, undo history,
   modified state and journal; a modified buffer is never deleted or overwritten;
4. a **confirmation** for destructive changes only (a delete, or an overwrite of an existing file); a create or
   a plain rename runs without one;
5. **honest capabilities**: each `resourceOperations` kind is advertised by the slice that applies it.

## Motivation / Problem

Measured on 2026-12-13 against rust-analyzer 1.99.0 (b940084d 2026-09-28), a crate with `mod foo;`
(`src/foo.rs` exists) and `mod missing;` (no file), a probe client sending ruse's capability shape with and
without `resourceOperations`:

| Request | Without `resourceOperations` (ruse today) | With `["create","rename","delete"]` |
| --- | --- | --- |
| `textDocument/rename` of `foo` to `bar` | error -32803 `Client does not support rename capability.` | `documentChanges`: a `TextDocumentEdit` of `lib.rs` (version 1, both `foo`s) then `{kind: rename, oldUri: …/foo.rs, newUri: …/bar.rs}` |
| `textDocument/codeAction` on `mod missing;` | error -32803 `Client does not support create capability.` | two quickfixes, each one bare `{kind: create, uri: …/missing.rs}` (and `…/missing/mod.rs`) |

So renaming a Rust module and the "Create module" fix are unavailable in ruse, and they are common Rust
operations. Both measured edits name a path whose parent may not exist (`missing/mod.rs`), which today's
`trust::file_in_roots` refuses: it canonicalizes the parent and matches nothing when that fails
(`apps/tui/src/trust.rs`). The applying needs a design because it touches the file system, the trust
boundary, open buffers and the recovery journal (`docs/design/lsp.md` § Later names this, #2365).

## Evidence

### nvim v0.13.0 (the pin, `spec/parity/upstreams.yaml`; `runtime/lua/vim/lsp/util.lua`)

- **Capabilities** (`protocol.lua:623-624`): `documentChanges = true`, `resourceOperations = { 'rename',
  'create', 'delete' }`; no `failureHandling`.
- **Order** (`apply_workspace_edit`, `util.lua:588`): `documentChanges` are applied in order, one at a time; no
  preflight, no rollback. The `workspace/applyEdit` handler (`handlers.lua:190-205`) wraps it in `pcall` and
  replies `applied = false` only when it throws, so a change that fails before an `assert`/`error` leaves the
  earlier ones applied.
- **Create** (`create_file`, `util.lua:557`): truncates the file unless `ignoreIfExists` is set and
  `overwrite` is not: with neither option an existing file is **emptied**. `mkdir -p` of the parent, then
  `bufadd` (an unlisted, unloaded buffer).
- **Rename** (`M.rename`, `util.lua:489`): skips (an error notification, `return`; the edit goes on and replies
  `applied: true`) when the target exists unless `overwrite` is set and `ignoreIfExists` is not. Deletes a
  conflicting buffer at the new name (refuses when it is loaded and the rename would skip). `mkdir -p`,
  `os.rename` (asserted), renames the undofile, then `:saveas!` each loaded buffer under the old path:
  **this writes the buffer's unsaved text to the new file**, and sends `didClose`/`didOpen`.
- **Delete** (`delete_file`, `util.lua:572`): `vim.fs.rm` with `force = ignoreIfNotExists` and `recursive`,
  then `nvim_buf_delete(bufnr, { force = true })`: **a modified buffer's unsaved changes are lost**.
- **Trust:** no root check, no confirmation; an unsolicited `applyEdit` is applied as a solicited one.

### Emacs Eglot 1.24.31 (emacs-31.1, the pin; `lisp/progmodes/eglot.el`)

- **Capabilities** (`eglot.el:1094-1096`): `resourceOperations ["create" "delete" "rename"]`,
  `failureHandling "abort"`.
- **Confirmation** (`eglot-confirm-server-edits`, default `((t . maybe-summary))`, `eglot.el:504`): an edit
  with any file operation is not "peaceful" (`eglot--apply-workspace-edit`, `eglot.el:4562-4566`), so by default
  the user is asked once, `[eglot] Server wants to: … Proceed?`, listing each change. The option can be keyed
  by operation kind (`create`, `rename`, `delete`).
- **Create** (`do-create`, `eglot.el:4475`): errors when the file exists and neither option is set; writes an empty file when
  it does not exist or `overwrite` is set.
- **Rename** (`do-rename`, `eglot.el:4485`): errors when the target exists and neither option is set; re-points a visiting
  buffer with `set-visited-file-name new t t` (the buffer keeps its unsaved text and is **not written**), then
  `rename-file` (with `ignoreIfExists` and an existing target, `rename-file` without `overwrite` signals
  `file-already-exists`, so that case errors too).
- **Delete** (`do-delete`, `eglot.el:4499`): errors when the path is missing unless `ignoreIfNotExists`. It calls
  `(delete-file path recursive)`, whose second argument is TRASH (`files.el:6761`), not recursion, so Eglot
  cannot delete a directory (`delete-file` unlinks only); `recursive` only selects the trash. It kills a visiting
  buffer with `kill-buffer`, which asks `Buffer … modified; kill anyway?` for a modified one
  (`kill-buffer--possibly-save`, `simple.el:11507`); the answer is not checked, so on "no" the buffer stays and
  the file is deleted anyway.
- **Order and failure:** applied in order; an error stops the rest (abort) with no rollback; no root check.

### ruse (on `20d17088`)

- `protocol::parse_workspace_edit` returns `Err(FileOps)` for any `documentChanges` entry with a `kind`; four
  callers decline the edit whole: the rename reply and a server `applyEdit` at ingest (`sync_poll.rs`), a
  picked code action (`ex_requests.rs`, its command included), and the action list keeps it to say why.
- `workspace_edit::apply_workspace_edit` applies text entries per file to buffers (one `Lsp`-origin
  transaction each); an entry that is not local, stale, outside the trusted roots or in the protected set is
  skipped and counted, and the others still apply. The edited buffers are modified buffers the user saves; no
  server edit writes to disk today.
- A buffer's path change is handled for the **focused** buffer: `file_cmds::adopt_file` (used by `:file
  {name}`) re-points name, highlighter and format, but names the buffer through `set_focused_buffer_name`
  (`file_cmds/target.rs:163`), so re-pointing an unfocused buffer (or every buffer under a renamed directory) is
  new code; the journal writer follows (`persist/journal/writer.rs`
  `Writer::follow`: renames the journal file and records `Meta::Rename`); the next LSP sync sends `didClose`
  for the old URI and `didOpen` for the new (`docs/design/lsp.md` § A document whose file changes).
- ruse has **no swap files and no persistent undo files** (undo is in memory; persistent undo is #639). The
  only per-file side state is the recovery journal (keyed by the canonical path's hash) and the disk-seen
  record (`persist/disk.rs`, keyed by canonical path), which has no move or re-key today (new code).
- **Remote:** no buffer is edited through the agent yet. `remote::` is used only by `app/cli.rs`; the agent
  serves `fs.readFile`, `fs.writeFile`, `fs.stat`, `fs.list` (`remote/agent.rs:17`) and no LSP. Every language
  server runs locally.
- **macOS:** the default APFS volume is case-insensitive (measured: `foo.rs` and `Foo.rs` stat to the same
  inode; `rename("foo.rs", "Foo.rs")` changes the case), and `realpath(3)`, which `std::fs::canonicalize`
  calls, returns the on-disk case (measured: `realpath FOO.rs` → `…/foo.rs`).

## Decision criteria (fixed before the options)

1. **Safety.** No path outside the trusted roots or inside the protected library set is created, moved or
   removed; no unsaved buffer text is lost without the user's explicit yes (INV-TRUST-1, RFC-0045 R3).
2. **No silent half state.** The server's intended state is either reached, or the user and the server are
   told exactly which changes ran.
3. **Honest capabilities** (#1014): advertise only what is applied.
4. **Unblock the measured features:** rust-analyzer's module rename and "Create module".
5. **Parity where it does not conflict with 1-2;** each deviation is recorded.
6. **Deterministic tests:** unit tests over a faked file system, PTY tests with the scripted server.
7. **Cost:** no new crate, no new thread, no new save semantics.

## Options

- **A. Keep declining (status quo).** Meets 1-3, 6, 7; fails 4 (both measured requests fail with -32803).
- **B. nvim's:** apply in order, no checks, no prompt, force-delete buffers, `:saveas!` on rename. Fails 1 (no
  root check; a delete loses unsaved text; a create with no options empties an existing file) and 2 (a skipped
  rename replies `applied: true`).
- **C. Eglot's:** a summary prompt for any edit with a file operation, apply in order, abort on error. Better
  on 2; fails 1 (no root check; a refused buffer kill still deletes the file).
- **D. Preflight the whole edit, then apply in order and abort on an I/O failure; confirm destructive changes
  only.** Meets 1-7; a mid-way I/O failure (permission, `EXDEV`, a race) leaves earlier changes applied, which
  2 allows because it is reported per change.
- **E. Transactional: stage every change and roll back on failure.** Meets 2 more strongly; fails 7: undoing a
  delete needs a trash directory, a rollback can itself fail, and a cross-device stage is a copy.
- **F. Stage file operations in buffers** (a create is an unsaved buffer, a rename re-points the buffer and
  moves the file at `:w`, a delete marks the buffer). Undoable, but fails 7 (new save semantics: `:w` would
  remove another file) and 2 (until the user saves, the server's model, which already moved, disagrees with
  the disk; rust-analyzer reports the module unresolved).

## Recommendation

**D.** It is the only option that unblocks rust-analyzer without giving up the root check or unsaved text. It
takes from Eglot the abort-on-failure order and asking before a change that destroys data, from nvim the
silent create and rename (the user ran the rename, or picked an action titled `Create module at missing.rs`),
and from neither the preflight, which is what lets "any check fails → nothing happens" hold for every failure
that can be known before acting.

## Guide-level explanation

- `:lsp rename bar` (or the rename key) on `mod foo;` renames the symbol and `src/foo.rs` to `src/bar.rs`. An
  open `foo.rs` buffer becomes `bar.rs`: same window, cursor, undo history and unsaved changes; the status says
  `renamed: 2 edit(s) across 1 file(s); renamed src/foo.rs → src/bar.rs`. The renamed file on disk holds what
  was last saved; unsaved changes stay in the buffer until `:w`, as for any server edit.
- Picking `Create module at missing.rs` creates an empty `src/missing.rs` (and any missing parent directory).
  No buffer opens unless the edit also puts text in it.
- An edit that deletes a file, or creates or renames over an existing one with `overwrite`, asks once:
  `Server edit deletes src/old.rs and src/gen/ (a directory, 14 entries). Apply? (y/n)`. `n` declines all of
  it.
- An edit that would touch a path outside the trusted workspace or a dependency's source, delete or overwrite
  a buffer with unsaved changes, or meet an existing file without an option saying what to do, does nothing:
  `declined a server edit: change 2 (rename src/a.rs → /tmp/a.rs) is outside the trusted workspace`
  (warning, `lsp.edit_refused`).
- `u` undoes the text the edit put in a buffer, as today. It does not move a file back or bring a deleted one
  back.

## Reference-level explanation

### R1. Parsing

`parse_workspace_edit` returns an ordered `Vec<Change>` instead of `Result<Vec<FileEdit>, FileOps>`:
`Change::Text(FileEdit)`, `Change::Create { uri, overwrite, ignore_if_exists }`, `Change::Rename { old, new,
overwrite, ignore_if_exists }`, `Change::Delete { uri, recursive, ignore_if_not_exists }`. Order is kept
(LSP 3.17: `documentChanges` apply in order). A `kind` that is none of the three declines the edit (an unknown
change cannot be applied, nor skipped without breaking the order). `changeAnnotations` are ignored:
`changeAnnotationSupport` is not advertised. The `changes` map form carries text only and is unchanged. A
`Change` list with no resource operation takes today's text path, unchanged (#1937 per-entry skip); see Q1.
*Amended by D-093 (#2418):* that path is now whole or nothing, and every entry keeps its wire index (an entry
with no edits, or one that cannot be read, `Change::Malformed`, is no longer dropped).

### R2. When an edit with resource operations is applied

Only where a text edit is applied today: a rename reply, a picked code action's inline edit, and a server
`applyEdit` that answers an open command window (#2249). An unsolicited `applyEdit` stays declined. The
freshness rules (#1927, #2256) apply to its text entries.

### R3. Preflight (whole edit, before anything is touched)

The planner walks the changes in order over a **virtual view**: the disk as stat-ed now and the open buffers
(path, modified, whether the file exists on disk), plus an overlay of what earlier changes in the same edit
create, move or remove **and which buffers they dirty**: a text change marks its path's buffer modified in the
overlay, so a later delete or overwrite of that path declines. A rename carries each moved buffer's state
(modified or not) to its new path in the overlay, so a rename followed by a delete of the new path declines when
the buffer is modified. It runs over a probe (`exists`, `is_dir`,
`is_symlink`, `same_file`, `canonicalize`, `list_dir` with a cap), as `lsp/roots.rs` does, so tests fake the
tree and a remote agent can run it where the files are (R11). Any failure declines the whole edit: nothing is
created, moved, removed or edited; the reply is `{applied: false, failureReason}` naming the change's index,
kind, path(s) and cause; the status shows the same as a warning coded `lsp.edit_refused`.

Per path (create `uri`, rename `old` and `new`, delete `uri`):

1. **Local:** `uri_to_path` accepts it (#1936).
2. **Placed:** its location is the canonical path of its nearest existing ancestor joined with the remaining
   components, which must all be normal names (no `.`, `..` or root component). This extends
   `trust::file_in_roots` to a path whose parent does not exist yet (the measured `missing/mod.rs`). The final
   component is not followed.
3. **Inside, strictly:** the location lies inside the working directory or a trusted root, and is not equal
   to, nor an ancestor of, any of them (a change never moves or removes a root or the directory holding one).
4. **Not protected:** the location is not in the protected library set (`lsp::libraries::Protected`, RFC-0045
   R3), whatever the kill-switch. `Protected::holds` must take the same walked-up `PlacedPath` as R3.2: today it
   canonicalizes the parent and answers "not protected" when the parent is missing
   (`lsp/libraries.rs:137-141`), so `~/.cargo/registry/src/x/newdir/f.rs` would pass under a trusted `~`.
   Slice 1 fixes `holds` first. Today's two callers are not exposed: each also requires
   `trust::file_in_roots`, which fails closed on a missing parent (`workspace_edit.rs:281-282`;
   `LspCoordinator::file_place` falls through to it, `lsp_coordinator/trust.rs:186-188`), so the fail-open is latent,
   not live.
5. **Not a symbolic link:** when the final component exists and is a symbolic link, the change is refused. A
   rename or delete of a link moves or removes the link while a buffer opened through it is keyed by its
   target; no server was found to need this (re-evaluation condition).

Per change, against the virtual view:

| Change | Target state | nvim | Eglot | ruse |
| --- | --- | --- | --- | --- |
| create | absent | create | create | create (parents too) |
| create | exists, no option | **truncate** | error | **decline** (the spec gives no default) |
| create | exists, `ignoreIfExists` only | no-op | no-op | no-op |
| create | exists, `overwrite` | truncate | truncate | truncate, **confirmed** (R6); declined when a buffer holding it is modified |
| rename | target absent | rename | rename | rename (parents too) |
| rename | target exists, no option | skip, reply `applied: true` | error | **decline** |
| rename | target exists, `ignoreIfExists` only | skip | error (`rename-file`) | no-op (the spec's meaning) |
| rename | target exists, `overwrite` | replace | replace | replace, **confirmed**; declined when a buffer holding the target is modified |
| rename | the same file, case only (same parent, names equal ignoring case, same inode) | skip unless `overwrite` | error unless `overwrite` | rename (not a conflict) |
| rename | source absent | error | error | decline |
| delete | absent, `ignoreIfNotExists` | no-op | no-op | no-op |
| delete | absent | error | error | decline |
| delete | file | delete; buffer force-wiped | delete; buffer kill asks | delete, **confirmed**; **declined when a buffer holding it is modified** |
| delete | directory | `recursive` needed | fails (`delete-file` unlinks only; `recursive` is passed as TRASH) | `recursive` needed when not empty; **confirmed**; declined when any buffer under it is modified, when any entry under it is protected, or past `DIR_DELETE_CAP` entries (Q3) |

**Buffers at a target** (nvim guards the same case, `util.lua:509-525`): a create or rename target held by a
modified buffer, or by a buffer whose file is not on disk (an unwritten buffer), declines, so two buffers never
name one path; a clean buffer on an existing target follows the overwrite rows above.

A text change inside an edit that has resource operations must pass every check today's per-entry path makes
(local, inside, not protected, fresh); where today it is skipped and counted, here it **declines the edit**,
since its text and the file changes are one intent (rust-analyzer's module rename edits `lib.rs` and moves the
file). A text change for a path the overlay says will not exist when it runs (deleted earlier, or never
created) declines.

### R4. Execution (in order, abort on failure)

After the preflight (and the confirmation, R6), the changes run in order on the loop thread, in
`apply_pending` where text edits run today. The prompt and a running server separate preflight from execution,
so **each change's path checks (R3.1-R3.5) and its buffer checks run again on the live disk immediately before
its syscall**, and a failure there stops the run as an I/O failure does. The syscalls do not follow a symbolic
link at any component (on Unix, through the existing `libc` dependency). Each canonical trusted root a change
needs is opened once per edit (`open(O_DIRECTORY)`, after its own re-canonicalization still matches) and the
descriptor is held until the edit ends; from it, each
directory component is opened with `openat(O_DIRECTORY | O_NOFOLLOW)` (`mkdirat` for a missing one), and the
change acts relative to the held parent descriptor (`openat(O_CREAT | O_EXCL | O_NOFOLLOW)`, `renameat`,
`unlinkat`; a recursive delete opens each subdirectory with `openat(O_DIRECTORY | O_NOFOLLOW)`, lists it with
`fdopendir` on that held descriptor, removes files with `unlinkat` and emptied subdirectories with
`unlinkat(AT_REMOVEDIR)`, bounded by `DIR_DELETE_CAP`). A directory swapped for
a link after the check then fails with `ELOOP`/`ENOTDIR` instead of leading outside the root. Off Unix the
re-check runs just before a path-based call, and the window between them remains (a residual race, stated).
`create_dir_all`, `std::fs::rename` and `remove_dir_all` on a full path are not used, as they follow
intermediate links:

- **Text:** as today (`apply_workspace_edit`'s per-file body): the buffer is reused or opened, one
  `Lsp`-origin transaction per entry.
- **Create:** the missing parents (`mkdirat`), then create the file (`O_EXCL`), or truncate it under
  `overwrite`, never following a link; a clean buffer holding a truncated file is reloaded.
- **Rename:** the target's missing parents, then `renameat`. Every buffer whose file is the source, or under it
  for a directory, is re-pointed by a new by-id form of what `:file {new}` does (`adopt_file` re-points only the
  focused buffer): same
  `DocumentId`, views, marks, undo history and modified flag; the journal follows (`Writer::follow`, a
  `Meta::Rename` record); the disk-seen record moves to the new path (a new `persist::disk` re-key), so
  `[disk changed]` keeps working. The
  file is not written: unsaved text stays in the buffer (Eglot; nvim's `:saveas!` writes it). An overwritten
  target's clean buffer is wiped first, as `:bwipeout`.
- **Delete:** `unlinkat`, or the descriptor-relative recursive walk for a directory; each clean buffer holding a removed file is wiped as `:bwipeout` (its views close, as `:bd` does).

An I/O failure (permission, `EXDEV` across file systems, `ENOSPC`, another process racing the preflight) stops
the run: earlier changes stay; later ones (text included) do not run. The reply is `{applied: false,
failedChange: N, failureReason: "change N (rename a → b) failed: <io error>; changes 0..N-1 were applied"}`
(LSP 3.17 ties `failedChange` to an advertised `failureHandling`; it is an optional field, sent anyway so a
server can read the index; a preflight decline sets it to the failing change's index too); the status shows the
same as an error coded `lsp.file_op_failed` (new, D-082). There is no rollback (option E rejected). `EXDEV` is
not worked around by copy-and-delete (Q4).

After the run, `sync_moved` sends every changed document, then the LSP sync's path rule sends `didClose` for a
re-pointed buffer's old URI and `didOpen` for its new one, before the `applyEdit` reply or the action's
command, as today (#783). `workspace.fileOperations` (`willRenameFiles` and friends) are not sent (Q6).

### R5. Undo and the trace

A file operation is not a document transaction (INV-TXN covers document mutation; the file system is not a
document), so `u` does not undo it. `u` in an edited buffer undoes that buffer's text change, as today; in a
renamed buffer the text change is undone and the file keeps its new name. A wiped buffer's history goes with
it, as with `:bwipeout`; that is why a delete is confirmed and a modified buffer is never deleted. The
session trace (RFC-0020) records the focused buffer's text edits as today; file operations are not recorded.

### R6. Confirmation

A create or a rename without `overwrite` runs without a prompt: the user ran the rename or picked the action,
whose title names the file. A delete, or a create or rename with `overwrite` that meets an existing file,
needs one `y/n` answer for the whole edit, after the preflight passes, listing each destructive change (a
directory with its entry count). `n` (or `<Esc>`) declines the edit whole: reply `{applied: false,
failureReason: "the user declined"}`. While the prompt waits, the server's `applyEdit` request waits for its
reply; the executeCommand deadline (#2010) does not apply to it (the command was already replied to or is
answered by this edit). The prompt is a new message-line prompt beside `:s///c`'s `Confirm`
(`ui/prompts.rs`).

### R7. Capabilities

`workspace.workspaceEdit.resourceOperations` lists the kinds the shipped slices apply: `["create"]`, then
`["create", "rename"]`, then all three. `failureHandling` stays absent (Q1): text-only edits still skip a
failing entry and apply the rest, which is none of the four kinds, and the capability is per client, not per
edit. The pin `client_capabilities_are_pinned` and the table in `docs/design/lsp.md` § Client capabilities
change with each slice. *Amended by D-093 (#2418):* text-only edits now apply whole or not at all, so
`failureHandling` is `"textOnlyTransactional"`, advertised from v0.2.16: the resource path's preflight followed by
an in-order run that stops at the first I/O failure (R4) is its `abort` half.

### R8. Journal, undo and swap files

The journal follows a rename (R4). A deleted file's buffer is clean (R3), so it has no journal; archived
journals of it are left to retention (RFC-0023 §9). ruse writes no swap files and no undo files; when
persistent undo lands (#639), its files must follow a rename as the journal does (nvim renames the undofile).

### R9. Trust boundary: whole edit, not per change

A path that fails R3's checks declines the whole edit, not the one change: skipping a rename while applying
the text that refers to the new name, or skipping a create and applying text into the missing file, leaves
the half state criterion 2 forbids. This is stricter than today's text-only rule (skip and count), on purpose.

### R10. Symlinks and case-insensitive file systems

Checks use canonical locations (R3.2), and execution re-checks each change and walks every component without
following a link (R4), so a symbolic link inside a root, present at preflight or swapped in after it, does not
lead a change outside the root on Unix (off Unix a residual race remains, R4). On
macOS a case variant of a protected path is still protected (`realpath` returns the on-disk case). A
case-only rename is detected by "same parent, names equal ignoring case, same inode" and runs; a hard link
(same inode, other name) is not a case-only rename and counts as an existing target (POSIX `rename` of two
links to the same file does nothing). APFS also treats names that differ only in Unicode normalization
(NFC `é` vs NFD `e` + U+0301) as one file, as it does case; a rename between the two forms is detected the same
way (same parent, names equal after case folding and normalization, same inode) and runs. The names a server
sends are compared after canonicalization, so a buffer is found whichever form the URI uses.

### R11. Remote workspaces

Not applicable today: no buffer is edited through the agent and no language server runs remotely (Evidence).
When F-017 brings remote editing and LSP (C-AGENT), the changes must run on the agent: new methods
`fs/createFile`, `fs/rename`, `fs/remove` (with `recursive`), and the R3 planner run agent-side over the
agent's own canonical paths and trusted roots, because the client cannot canonicalize remote paths. The
planner's probe (R3) is the seam; the slice is scheduled with remote LSP, not here.

### R12. Design hygiene (RFC-0047 layer A)

- **Large module, hotspot:** `lsp_coordinator.rs` and `sync_poll.rs` are the top hotspots of the v0.2.14
  audit. The planner and executor go to a new `app/lsp_coordinator/resource_ops.rs`; the four `FileOps`
  call sites become one decline path (Shotgun Surgery removed, not added).
- **Long Parameter List:** `apply_workspace_edit` already takes six arguments; the executor takes one
  context struct, not more arguments.
- **Primitive Obsession:** a path that passed R3 is a `PlacedPath` (its canonical location), so the executor
  cannot act on an unchecked path.
- **Speculative Generality:** no undo command, no copy fallback, no `failureHandling` until a question below
  decides one.

## Reference Invariants

- **INV-TRUST-1:** side effects are capability-gated: a file change runs only for an edit that answers a
  user command, inside the trusted roots, outside the protected set, and a destructive one only after the
  user's yes.
- **INV-TXN / INV-UNDO:** unchanged. Text changes are `Lsp`-origin transactions (INV-ORIGIN); file operations
  are not document mutations and are outside the undo history (R5).
- **INV-ERR-CLASS / D-082:** a preflight decline is `lsp.edit_refused`; a mid-way I/O failure is the new
  `lsp.file_op_failed`; each is shown once and logged once.
- **INV-DOC-VIEW:** a rename re-points the document's file; views keep their state.
- **INV-REMOTE-FIRST** (deferred, D-039): the planner runs over a probe so it can run where the files are.

## Failure modes & Recovery

| Failure | Effect | Recovery |
| --- | --- | --- |
| A preflight check fails | nothing changes; warning, reply `applied: false` | fix the cause (save the buffer, trust the root), run the command again |
| The user answers `n` | nothing changes | run again |
| I/O failure at change N | changes before N stay; error names N and what ran | the user finishes or reverts by hand; `u` reverts text changes |
| Another process changes the tree between preflight and execution | the change fails as I/O (no `O_CREAT` over an existing file without `overwrite`: create uses `create_new`), and the run stops | as above |
| A directory is swapped for a symbolic link after preflight (during the prompt, or by the server) | the per-change re-check refuses it, or the `O_NOFOLLOW` walk fails with `ELOOP`/`ENOTDIR`; the run stops at that change, nothing outside the root is touched (Unix) | as for an I/O failure; off Unix the residual race is stated (R4) |
| A crash mid-run | changes done stay on disk; buffers re-pointed before the crash have their journals under the new name | the recovery offer at the next open, as today |

## Security impact

The new capability lets a trusted language server create, move and remove files. Bounded by: the user-action
correlation (#1937), the strict-inside root check with the parent walk (R3), the protected library set even
under a trusted `~` (#2329), no symbolic-link endpoints, a per-change re-check right before each syscall with a
no-follow component walk (R4), no change to a root or its ancestors, a yes for every
destructive change, and no modified buffer lost. A server can still create files inside the workspace and
rename them, which the user could not review before; that is the same power a code action's text edit has once
saved, and the status names every change.

## Performance impact

The preflight is a few `stat`/`canonicalize` calls per path; a directory delete lists at most `DIR_DELETE_CAP`
entries (Q3). Execution is one syscall per change plus a bounded directory walk. All on the loop thread, inside
`apply_pending`, as today's multi-file apply. Not measured; a server sends a handful of changes per edit.

## Compatibility & Migration

The capability grows per slice; servers that saw no `resourceOperations` start offering the module rename and
the create-module fixes. An edit with resource operations that ruse declined before is now applied (or asked
about). No config, file format or save behaviour changes.

## Observability

- Status: the summary per edit (`renamed: … ; renamed a → b; created c`), declines and failures as above.
- Log: `lsp.file_op` (debug) per change: kind, `path_id`s, result; a decline logs the failing index and cause.
- `lsp.file_op_failed` is a new error code (D-082 registry).

## Side effects

- rust-analyzer (and other servers) offer more actions; some users will see "Create module" for the first time.
- A rename now leaves the old path's journal moved and the old buffer name gone; the alternate file is not
  changed (unlike `:file`).
- A destructive change asks; a user who ran a server command expecting no prompt sees one.
- ruse does not advertise `workspace.didChangeWatchedFiles`, so after a change to a file no buffer holds, only a
  server with its own file watcher learns of it; an open buffer's change reaches the server through
  `didClose`/`didOpen`. A server without a watcher keeps a stale view of the unopened files until it rescans
  (Q6).

## Rollback

Each slice is reversible by removing its kind from `resourceOperations`: servers then stop sending it (or fail
the request as today), and `parse_workspace_edit` declines any that arrives. No data format changes, so no
migration back.

## Alternatives

Options A-F above. Also considered: a per-kind config switch (`lsp.resource_operations = [...]`); not
proposed until a user asks, because the root check and the prompt already bound it.

## Rejected approaches

- **nvim's create with no option truncates an existing file:** silent data loss; the spec gives no default.
- **nvim's `:saveas!` on rename:** writes unsaved text as a side effect of a server edit; ruse never writes a
  buffer for a server.
- **nvim's force-delete of a modified buffer** and **Eglot's delete after a refused kill:** lose or orphan
  unsaved text.
- **Per-change skip for resource operations:** leaves the half state of R9.
- **Rollback (E)** and **buffer staging (F):** see Options.

## Trade-offs

- Stricter than both oracles: an edit that nvim would apply partly is declined whole. A server that sends a
  rename onto an existing file without an option is refused where nvim skips silently.
- No rollback: a mid-way I/O failure needs the user's hand, as in nvim and Eglot.
- **Spec deviation (retired by D-093):** the reply sent `failedChange` while `failureHandling` was not
  advertised (Q1). LSP 3.17 says the field "is only available if the client signals a failureHandling
  strategy". Since #2418 ruse advertises `textOnlyTransactional`, so the field is sanctioned.
- One prompt for destructive changes is one more interaction than nvim, fewer than Eglot's default.

## Re-evaluation conditions

- A server needs to rename or delete a symbolic link (R3.5).
- `EXDEV` failures are reported in practice (Q4).
- Persistent undo (#639) lands: its files must follow a rename (R8).
- Remote LSP (F-017) lands: R11's agent methods.
- Users ask to undo file operations (Q5).
- A real directory delete a server asks for exceeds `DIR_DELETE_CAP` (10 000 entries, unmeasured; Q3), or
  the walk up to the cap is measured to stall the loop: measure it and move the cap.

## Slices

1. **Parse and plan** (no capability change): first the `Protected::holds` walk-up fix (R3.4); `Change`
   parsing (R1), the planner over a probe with buffer state (R3) with unit tests; every edit with resource operations still declines, now with the planner's reason. Removes `FileOps`.
2. **Create** (advertise `["create"]`): R4 create with the per-change re-check and the no-follow walk, the
   parent walk in the root check, the `lsp.file_op_failed` code, no prompt (overwrite of an existing file
   declines until slice 4).
3. **Rename** (advertise `["create", "rename"]`): a by-id re-point of any buffer (not only the focused one), the
   new `persist::disk` re-key, journal follow, the
   `didClose`/`didOpen` order, case-only renames (overwrite declines until slice 4).
4. **Delete and overwrite** (advertise all three): the confirmation prompt (R6), buffer wipes, recursive
   delete with the cap.
5. **Remote:** with F-017's remote LSP (R11); not scheduled.

Spec edits per slice: `docs/design/lsp.md` (capability table, § Later), `spec/PRD.yaml` F-014's comment,
`apps/tui/src/codes.rs` and the code registry for `lsp.file_op_failed` (slice 2). No config key.

## Tests

Levels as RFC-0047's table: U unit, H headless, P PTY, R release profile.

- **U (planner, faked probe):** each row of R3's table; parent walk (`missing/mod.rs` with `missing/` absent);
  `..` in the tail refused; a path equal to or above a root refused; protected location refused under a
  trusted `~`, including a new file under a missing directory of a registry crate
  (`~/.cargo/registry/src/x/newdir/f.rs`, the `holds` fail-open); a symlink endpoint refused; a rename or create
  target held by a modified or unwritten buffer; a delete after a text change of the same path in the same edit;
  an NFC/NFD rename on a faked APFS probe; case-only rename vs hard link; a text change after a create, after a
  rename (new URI) and after a delete; a modified buffer under a deleted directory; the cap.
- **U (parse):** order kept; unknown `kind` declines; `changes` map unchanged; capability pin per slice.
- **H (coordinator, temp dir):** rename re-points an open modified buffer (same `DocumentId`, undo, modified,
  journal moved with a `Meta::Rename`) and an unfocused one; the disk-seen record re-keyed (an external change
  to the new path is still seen); a directory replaced by a symbolic link to outside the root between preflight
  and execution fails that change and touches nothing outside (Unix); a mid-way failure (a read-only directory) stops at N and replies the
  index; the reply and status texts.
- **P (PTY, `scripted_server.py` with a new `--file-ops` flag):** the server answers a rename with
  rust-analyzer's measured shape (text edit + `RenameFile`) and a code action with a bare `CreateFile`; a
  command answered by an `applyEdit` with a `DeleteFile` shows the prompt, `n` keeps the file, `y` removes it
  and wipes the buffer; the server receives `didClose` old / `didOpen` new after a rename. Not ignored in the
  release profile (R).

## Open questions

All six decided by the maintainer at acceptance (2026-12-13), each as recommended:

1. **`failureHandling` and text-only edits: decided, unadvertised.** Text-only edits keep today's per-entry skip
   (#1937). Unifying every edit under the preflight and advertising `abort` is its own decision: a follow-up
   issue in v0.2.16 (#2418). *Amended by D-093 (2026-12-19):* text-only edits apply whole or not at all, and
   `textOnlyTransactional` is advertised (not `abort`, which promises less than a whole-edit preflight does).
2. **Prompt for create and rename: decided, none** (nvim); only a delete or an overwrite asks (R6).
3. **`DIR_DELETE_CAP`: decided, 10 000 entries,** refused above; an unmeasured default with a re-evaluation
   trigger (§ Re-evaluation conditions).
4. **`EXDEV`: decided, fails** with the I/O report of R4 (`lsp.file_op_failed`); no copy-then-delete.
5. **Undo of file operations: decided, no command;** `u` undoes text changes only (R5).
6. **`workspace.fileOperations` and `didChangeWatchedFiles`: decided, out of scope;** a separate issue when
   one is wanted (judged with RFC-0043's watcher).

### Follow-ups

- #2418 (v0.2.16): judge unifying text-only edits under the whole-edit preflight and advertising `failureHandling:
  abort` (Q1).

## Amendment: text-only edits apply whole (D-093, #2418)

Decided by the maintainer on 2026-12-19 (option C of the #2418 memo). It amends R1, R7 and Q1:

- A `WorkspaceEdit` with text only is checked whole before any buffer changes, then applied whole. The checks:
  a local file, inside a trusted root, outside the protected set (through the `FsProbe`, as R11 asks of the
  planner), the version, a file that opens, a buffer that is `'modifiable'`, every
  `TextEdit` well-formed, and a batch the core takes against the text it will meet. The first entry that fails
  declines the edit: `{applied: false, failureReason, failedChange}` and `lsp.edit_refused`. A declined code
  action's command does not run. A `'readonly'` buffer does not decline it: it is edited with W10, as in nvim.
- An edit with resource operations keeps R3 and R4: the whole-edit preflight, then an in-order run that stops at
  the first I/O failure with no rollback.
- Together that is `textOnlyTransactional`, which R7 now advertises. `failedChange` is the index the server sent
  (B4: entries are no longer dropped at parse), so the deviation recorded under Trade-offs is retired.
- Undo: one `Lsp` undo step in each buffer the edit changes, none across buffers (R5). *(Amended 2026-12-23,
  #2561, D-093: this said one step per entry; one edit's entries for one buffer are one step, as in nvim.)*

## D-record draft

See D-090 in `spec/DECISIONS.md` (decided).
