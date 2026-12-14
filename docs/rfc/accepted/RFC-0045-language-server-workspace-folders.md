---
doc: rfc
project: ruse
title: "RFC-0045: Language-server workspace folders: one server per kind, each opened file's project root added as a folder"
summary: >
  ruse runs one language server per kind with the working directory as `rootUri` and declares no workspace
  folders. Measured against rust-analyzer, that fails for one layout users hit: a crate two or more levels
  below the working directory with no Cargo.toml above it (a monorepo), where diagnostics, hover and definition
  all come back empty. The same server, told the crate's root with `didChangeWorkspaceFolders`, serves it fully.
  This RFC keeps one server per kind and decides:
  (1) `initialize` declares `workspaceFolders` with the canonical working directory, and the client answers
  `workspace/workspaceFolders`;
  (2) when a file is opened under a trusted root, its project root is found by a per-kind marker walk (a Cargo
  step that follows Cargo's rule) bounded by the innermost trusted root, and added as a folder when the server
  supports folder change notifications; in slice 1 only for rust-analyzer, the one kind measured;
  (3) a document whose URI changes (`:saveas`) is closed and reopened;
  (4) library files (Cargo, rustup and Go caches) go to the kind's running server, never start one;
  (5) `RUSE_LSP_ROOT=cwd` returns to today's behaviour except three fixes that stay (canonical `rootUri`,
  reopen on a URI change, process cwd).
  Revision 3 drops revision 2's server per (kind, root), whose ServerId, slots and cap no measured case needs.
  Accepted 2026-12-13 by the maintainer, Q1 and Q2 decided yes (D-086).
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/lsp.md
  - ../../design/view-window-workspace.md
  - ../../design/remote-runtime.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0044-incremental-didchange.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/design-requirements.yaml
  - ../../../spec/dependencies.yaml
---

# RFC-0045: Language-server workspace folders: one server per kind, each opened file's project root added as a folder

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted 2026-12-13 by the maintainer (Q1: yes, Q2: yes), revision 4. Revision 3 narrowed the scope to the cases the maintainer measured;
  revision 4 answers its review ([§ Changes since review](#changes-since-review)).
  D-086 is decided. Status note (2026-12-14, #2363): the other kinds were probed (§ Evidence, "Other kinds");
  pyright, lua-language-server and gopls now get adds, only for a root outside every folder (D-086's
  amendment); typescript-language-server and clangd need none.
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-086](../../../spec/DECISIONS.md) (open).
- **Issues:**
  - Fixes #2006's case for rust-analyzer (slice 1), the one kind measured. #2006 stays open for the other
    kinds until a probe enables their adds (R1); the per-root server and the per-root revoke stay with #1010.
  - Closes #2313 for the working directory and detected roots (slice 1).
  - Unblocks nothing and blocks nothing in #963: restart state stays keyed per kind.

## Summary

ruse starts one language server per kind (rust-analyzer, clangd, ...), keyed by the kind, with the working
directory as `rootUri` and no workspace folders. The maintainer measured rust-analyzer stable in four
layouts (§ Evidence). Three work today. One does not: in a monorepo whose crate lies two levels below the
working directory, with no `Cargo.toml` above it, rust-analyzer never discovers the crate, and diagnostics,
hover and definition all come back empty. Told the crate's root through `workspace/didChangeWorkspaceFolders`,
the same server serves it fully.

So this RFC keeps one server per kind and teaches it the project roots of the files it is given:

- `initialize` declares `workspace.workspaceFolders` and sends the canonical working directory as the first
  folder. The client answers `workspace/workspaceFolders` with the current list.
- When a file is first handed to the server, a per-kind marker walk finds its project root. The walk is bounded
  by the innermost trusted root holding the file, and its Cargo step follows Cargo's own rule. If no announced
  folder equals that root, and the server declared `workspace.workspaceFolders.supported` and
  `changeNotifications`, the root is added with `didChangeWorkspaceFolders`. Folders are never removed during
  the session. In slice 1 the adds are on for rust-analyzer only, the one kind measured; every kind gets the
  declaration and the first folder.
- A library file (Cargo registry and git caches, rustup toolchains and the sysroot, GOMODCACHE, GOROOT) goes to
  the kind's running server without a walk and never starts a server.
- `RUSE_LSP_ROOT=cwd` returns to today's behaviour except three fixes that stay: the canonical `rootUri` (#2313),
  the close and reopen of a document whose URI changed, and the server process in `LspCoordinator.cwd`. With no
  folder capability declared, `workspace/workspaceFolders` is answered `null` as today.

This diverges from nvim on purpose. nvim-lspconfig's per-root `root_dir` starts a new client per root, and
nvim adds workspace folders only on an explicit `add_workspace_folder`. ruse adds them automatically to one
server, which saves a process (about 0.5 GiB for rust-analyzer, measured) and avoids indexing shared
dependencies twice.

## Motivation / Problem

### 1. Premise on `main` (`d7dbf0bb`)

- **The root is fixed.** `LspCoordinator::new` sets `root_uri: lsp::path_to_uri(&cwd)`
  (`apps/tui/src/app/lsp_coordinator.rs:350`), not canonicalized; `spawn_server` passes it
  (`app/lsp_coordinator/sync_poll.rs:789`), and `initialize_params` sends it as `rootUri`
  (`lsp/protocol.rs:104-116`). No `workspaceFolders` are sent and the capability is not declared.
- **One server per kind.** `server_for_ext` (`lsp/mod.rs:29-50`) returns the kind key; `lsp_tried` tries each
  kind once a session (`sync_poll.rs:400`).
- **Server requests get `null`.** `LspClient::take_one` answers every server request it does not handle with
  a `null` result (`lsp/client.rs:494`). In LSP 3.17, `null` for `workspace/workspaceFolders` means a single
  file is open (no workspace); `[]` means a workspace is open with no folders.
- **An open document never moves.** `sync_focused` returns early once the buffer's `LspDoc` is open to the
  client (`sync_poll.rs:407-414`), so after `:saveas` the server keeps the old URI.
- **The server's capabilities are read once.** `InitResponse` sets the sync kind from them
  (`lsp/client.rs:502-505`); nothing else is kept.
- **Document URIs are canonical.** `sync_focused` builds the `didOpen` URI from `std::fs::canonicalize`
  (`sync_poll.rs:420-422`). With a symlinked working directory, the root and the files are in different forms:
  #2313, where rust-analyzer 1.99.0 published no diagnostics at all.
- **Library files are refused.** `sync_focused` checks `file_trusted` before any server
  (`sync_poll.rs:393-396`). A goto into a dependency opens the file (`deferred.rs`), and that buffer then gets
  the "file outside the trusted workspace" notice, no hover and no definition.

### 2. Why the working directory was the root

F-014 slice 1 (#294) started one rust-analyzer for the focused file, rooted at the working directory, with
"no duplicate process per server" as acceptance (`lsp/mod.rs:26-28`). D-058 trusted only the working directory,
and rust-analyzer finds most layouts from there by itself (§ Evidence, A0 and B). That holds except where the
server's own discovery stops (A), and for files under other trusted roots (#1933, #2006).

### 3. What other editors do [read in source]

- **nvim**, the pinned v0.12.7 (`spec/parity/upstreams.yaml:82-83`), `runtime/lua/vim/`:
  - `vim.lsp.start` computes `root_dir` from `root_markers` with `vim.fs.root` (`lsp.lua:749`), and
    `reuse_client_default` (`lsp.lua:119`) reuses a client only for the same name and folders: one client per
    (name, root).
  - `initialize` sends `rootUri` and `workspaceFolders = [root]` (`lsp/client.lua:562`); the client declares
    `workspace.workspaceFolders = true` (`lsp/protocol.lua:598`).
  - `didChangeWorkspaceFolders` goes out only on an explicit `add_workspace_folder` /
    `remove_workspace_folder` (`lsp/client.lua:1480`, `:1502`; callers `lsp/buf.lua:1059`, `:1082`).
  - `vim.fs.root` (`fs.lua:475`) climbs with no upper bound; a nested marker list gives equal priority.
- **nvim-lspconfig** (`lsp/*.lua`): `rust_analyzer.lua` takes the nearest `Cargo.toml` and asks
  `cargo metadata` for `workspace_root`, then `rust-project.json`, then `.git`; a library file reuses the most
  recent client's root and never starts one (`rust_analyzer.lua:70-86`, and `gopls.lua:88-101` for the module
  cache and GOROOT). The marker lists of `ts_ls`, `pyright`, `clangd`, `gopls` and `lua_ls` are R2's table.

### 4. The problem

A crate rust-analyzer does not discover from the working directory gets nothing, and a dependency reached by
goto gets nothing. Both are fixable without a second process.

## Evidence

### The maintainer's probe (2026-12-13)

rust-analyzer stable (`rust-analyzer 1.99.0`, the stable toolchain), one server, `rootUri` = the working
directory, `checkOnSave`, build scripts and proc-macros off, URIs from `realpath`. The probe scripts
(`probe.py`, plain; `probeW.py`, with folders) were ephemeral, run from a session scratch directory, and are
not kept; the test crates are deleted. § Appendix describes what they did.

| Case | Layout and setup | Diagnostics | Hover | Definition |
| --- | --- | --- | --- | --- |
| A | Monorepo `mono/`, crate two levels deep at `mono/services/api`, no top-level `Cargo.toml`; `rootUri` = `mono` | none | none | `[]` |
| A0 | The same crate one level deep, `mono/api` | works | works | works |
| B | ruse opened in a subdirectory: `rootUri` = `proj/src` | works (rust-analyzer climbs to `proj/Cargo.toml` itself) | works | works |
| C | A registry file (`~/.cargo/registry/src/.../itoa-1.0.19/src/lib.rs`) opened in `proj`'s server | — | works | works |
| A + folder | Case A with `workspaceFolders=[mono]`, `workspace.workspaceFolders=true`, then `didChangeWorkspaceFolders` adding `mono/services/api` before `didOpen` | E0308 reported | works | works |

Reading: rust-analyzer discovers `Cargo.toml` at the root and one level below it, and climbs above `rootUri`;
it does not search two levels down. C works on the wire, so the only reason ruse fails there is its own trust
filter.

### Other kinds (#2363, 2026-12-14)

The same layout per kind: a working directory and a second trusted root `other/` beside it holding
`other/proj`. One server, `initialize` as ruse sends it (`rootUri` and the one folder = the working
directory, `workspace.workspaceFolders: true`), then the file under `other/proj` opened; "add" sends
`didChangeWorkspaceFolders` adding `other/proj` before the `didOpen`. A nested case puts the working
directory at a repository and adds a subdirectory holding a weaker marker.

| Server | Version | Folder changes | `other/proj` without the add | With the add | Nested add |
| --- | --- | --- | --- | --- | --- |
| pyright-langserver | pyright 1.1.414 | yes | `pkg.util` and a `[tool.pyright] extraPaths` import unresolved; hover `Unknown`; definition `null` | the type error reported; hover and definition work (as with `rootUri` = `other/proj`) | `repo/scripts/` (`requirements.txt`): `repo`'s imports and `extraPaths` go unresolved, which worked without it |
| typescript-language-server | 6.1.0 on TypeScript 5.9.3 | not declared | works: tsserver finds `tsconfig.json` (`paths` alias) walking up from the file | not sent: no capability | n/a |
| lua-language-server | 3.19.4 | yes | `require("lib.util")` unresolved: hover `unknown`, definition `null` | hover and definition work | `repo/sub/` (`.stylua.toml`): the `require` goes unresolved and `repo/.luarc.json`'s globals are lost |
| gopls | v0.25.0 (go1.27.5) | yes (a registration id) | "This file is within module `../other/proj`, which is not included in your workspace"; `example.com/proj/util` cannot be imported; hover and definition `null` | the type error reported; hover and definition work (as with `rootUri` = `other/proj`) | `repo/sub/` (its own `go.mod`): no change; gopls already served the nested module |

Reading: pyright and lua-language-server serve a file in the innermost folder that holds it, so an add fixes
a project outside every folder and breaks a nested one. gopls needs an add only outside every folder. All
three get adds only for a root outside every folder announced or held (`roots::adds_nested` is false for
them). An add that is an ancestor of announced folders removes them in the same event, so the list never
nests whatever the open order (D-086's amendment; § Risks).

### Revision 2's measurement (2026-12-13)

rust-analyzer 1.99.0 on tiny crates, three processes at once, RSS after every `$/progress` ended and 5 s of
quiet: 528.0 MiB rooted at a two-member workspace, 536.5 MiB rooted at a single crate, 534.6 MiB for one
process with both as `workspaceFolders`. A second process costs about 0.5 GiB, almost all fixed cost (std's
sysroot); a folder on the same process costs about nothing at this size.

### Cargo

`cargo metadata --no-deps --manifest-path ws/m1/Cargo.toml` on a two-member workspace returns
`workspace_root = ws` and both packages (checked for revision 1). The review probed the rule R2 follows.

## Decision criteria (fixed before the options)

1. **The measured failures are fixed:** A and a goto into a dependency (C).
2. **Nothing that works today changes:** A0, B, a single-project session, and servers without folder support.
3. **Trust (INV-TRUST-1):** no root is announced above a trusted root, and no new code runs outside what the
   user trusted.
4. **Cost:** processes and memory, measured.
5. **Reversibility:** a runtime switch back to today; no persisted state.

## Options

### (a) One server per (kind, root), behind a never-reused `ServerId` (revision 2; dropped)

A process per project root, as nvim does. It fixes A and #2006, but costs about 0.5 GiB per extra
rust-analyzer root, a `ServerId` refactor over about 70 lines, slots, a cap and a notice. No measured case needs
a second process: A is fixed by a folder on the one server. It stays the shape #1010 may need for per-root
revoke (§ Re-evaluation conditions).

### (b) One server per kind, project roots added as folders (recommended)

Fixes A with no new process. B is unchanged (its root is the working directory). A0 gets a needless add for a
crate rust-analyzer already loaded; slice 1's smoke run must show it causes no reload or flicker (criterion 2).
A server that does not support folder changes, and every kind other than rust-analyzer in slice 1, is
unchanged apart from the declaration and the first folder.

### (c) The status quo plus a notice (rejected)

A stays broken; a notice would only describe it.

### Root detection: a file walk, not `cargo metadata`

As in revision 2: `cargo` goes through the rustup proxy, which honours a workspace's `rust-toolchain.toml`
(it may install a toolchain or name a local toolchain `path`: code the workspace chose); a subprocess would
also have to run off the loop (its cost, a rustup proxy plus a Cargo start, is inferred, not measured). Cargo's
rule needs no glob matching, so `Cargo.toml` is parsed with DEP-TOML and no crate is added (D-034).

## Recommendation

Adopt (b) with R1-R4. Drop (a) to #1010's design space; reject (c).

## Guide-level explanation

- A user who opens ruse at the top of a monorepo and edits `services/api/src/main.rs` gets diagnostics, hover
  and definition. Behind the scenes, ruse told rust-analyzer about `services/api` as a workspace folder.
- A goto into a dependency (`~/.cargo/registry/...`) opens a buffer that hover and definition work in (Q1).
- `:checkhealth` lists each server's workspace folders. A server that does not support folder changes says so.
- `RUSE_LSP_ROOT=cwd` returns to today's behaviour except three fixes that stay: the canonical `rootUri` (#2313),
  the close and reopen of a document whose URI changed, and the server process in `LspCoordinator.cwd`. With no
  folder capability declared, `workspace/workspaceFolders` is answered `null` as today.

## Reference-level explanation

"The working directory" is `LspCoordinator.cwd`, fixed at startup; `:cd` does not move it.

### R1. Folders on the one server (slice 1)

- **`initialize`:** `rootUri` is built from the **canonical** working directory, the form document URIs
  already use; this closes #2313 for the working directory. `workspaceFolders` holds that folder and, for a
  kind with adds on, the project root of the file that triggers the spawn when it differs (as nvim sends the
  root in `initialize`), so the first file needs no held add. The client declares
  `workspace.workspaceFolders: true`. The process runs with `current_dir(LspCoordinator.cwd)`, not whatever
  the process directory is after a `:cd`.
- **The folder list lives on `LspClient`.** It is per kind, so it belongs to the client; the coordinator only
  appends to it. It is deduplicated and ordered, compared by canonical path, and nothing is removed during the
  session (removal when a folder's last buffer closes is a later change).
- **Capability:** the client keeps whether the server declared `workspace.workspaceFolders.supported` and
  `changeNotifications` (`true` or a registration id string) in its `initialize` result, beside the sync kind.
  A later dynamic `client/registerCapability` for `workspace/didChangeWorkspaceFolders` is not honoured: such
  a server gets no adds (the client registers nothing today).
- **Adds, rust-analyzer only in slice 1.** For the other kinds R2 is not run and nothing is added. A kind's
  adds are enabled only after a probe shows its failing case and shows the add fixes it. The review named two
  risks for the others: a pyright repository with `scripts/requirements.txt` would announce `scripts/` with
  settings unlike the repository's, and a nested `.git` or `.clang-format` would announce a directory that is
  not a project.
- **Adding a folder:** when a buffer is handed to a server with adds on and change support, R2 finds its root.
  If no folder in the list equals it, the root is appended and `workspace/didChangeWorkspaceFolders`
  (`added: [root]`, `removed: []`) is sent **before** the buffer's `didOpen`, the order measured in A + folder.
  A later file opened before `initialize` answers has its add held as its own `Held::Folder` item, ahead of
  the `didOpen` it precedes, and flushed in order when the capability is known; a server without change
  support gets nothing (the held add is dropped). Its own variant keeps `did_close`'s `retain` over
  `Held::Text` (`lsp/client.rs:373`) from dropping it.
- **`workspace/workspaceFolders`** is answered by the client, in `take_one`, with its list, not `null`.
- **A buffer whose URI changes.** On each sync the coordinator compares the `LspDoc`'s (kind, URI) with the
  pair the buffer maps to now, before the early return at `sync_poll.rs:407-414`. If the URI changed (a
  `:saveas`), it sends `didClose` for the old URI and then `didOpen` for the new one, and runs R2 for the new
  path first, so a new root is added before the `didOpen`. This fixes `:saveas` for every kind, within one
  project as well. `:cd` rewrites buffer paths to relative ones (`app/ex_more.rs:179-210`); R2 and the URI
  canonicalize, so `:cd` changes neither and sends nothing.
- **`:untrust`** stops every server as today (#2005), and its list goes with it; `:trust` starts with the
  working directory again, and folders are re-added as buffers are handed over.
- **Logs:** `lsp.folder_added` (debug) with the kind, the marker group that matched, and the root as
  `log::path_id`, never a path.

### R2. Project roots (slice 1)

```rust
/// A project root (RFC-0045 R2): built only by `detect_root`, compared by canonical path.
pub(crate) struct LspRoot { path: PathBuf /* canonical */ }
```

**Probe.** The walk runs over three operations, so tests can fake a filesystem and a remote agent can run the
same walk where the files are (INV-REMOTE-FIRST's seam, D-039):

- `exists(dir, name)`, not `is_file`: `.git` is a directory, or a file in worktrees and submodules;
- `read_small(path, cap)`;
- `canonicalize(path)`.

**Bound.** The walk starts at the file's directory and never looks above the **innermost** trusted root that
holds the file (the working directory counts while the session is trusted), so no folder is announced outside
what the user trusted (INV-TRUST-1). With no marker, the root is that bound; for a file under the working
directory that is the working directory, already a folder, so nothing is sent.

Edge case: a trusted root listed inside the working directory that is itself a Cargo workspace member (say
`repo/crates/a` listed, with `repo` the working directory) bounds the walk there, so the member is announced
as its own folder although rust-analyzer already loaded it from `repo`. That is the A0 case; the smoke run
covers it.

**Markers.** Ordered groups per kind; within a group the nearest directory wins; the first group with a hit
decides. The lists are nvim-lspconfig's; ruse makes a kind's project markers one equal-priority group.

| Kind | Groups, in order |
| --- | --- |
| rust-analyzer | the Cargo step; `rust-project.json`; `.git` |
| clangd | `.clangd`, `.clang-tidy`, `.clang-format`, `compile_commands.json`, `compile_flags.txt`, `configure.ac`; `.git` |
| pyright | `pyrightconfig.json`, `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, `Pipfile`; `.git` |
| typescript-language-server | `package-lock.json`, `yarn.lock`, `pnpm-lock.yaml`, `bun.lockb`, `bun.lock`; `.git` |
| gopls | `go.work`; `go.mod`; `.git` |
| lua-language-server | `.emmyrc.json`, `.luarc.json`, `.luarc.jsonc`; `.luacheckrc`, `.stylua.toml`, `stylua.toml`, `selene.toml`, `selene.yml`; `.git` |

**The Cargo step** follows Cargo's rule, as the review probed it:

1. Find the nearest `Cargo.toml` between the file and the bound. Its directory is the crate, `C`. None: next
   group.
2. If `C/Cargo.toml` has `[workspace]`, the root is `C`.
3. If it sets `package.workspace = "<path>"`, the root is `C/<path>` when that lies within the bound and has
   `[workspace]`.
4. Otherwise walk up from `C`'s parent to the bound, skipping each `[workspace]` whose `exclude` covers `C`;
   the first that does not is the root. `members` is not checked.
5. `exclude` entries are path prefixes relative to the manifest, not globs; a literal `members` entry naming
   `C` overrides them. Implicit members (path dependencies of a root package under a `[workspace]` with no
   `members`) are reached by step 4.
6. A manifest that does not parse, is over 1 MiB or cannot be read gives `C`.

Worked through for case A: the working directory is `mono/`, the file `mono/services/api/src/main.rs`. The
nearest manifest is `mono/services/api/Cargo.toml`, with no `[workspace]` above it inside `mono/`. The root is
`mono/services/api`; it is not `mono`, so it is added. For A0 the root is `mono/api` and is added too;
rust-analyzer already found that crate, and a folder naming a crate it loaded is expected to change nothing
(inferred, not measured; slice 1's smoke run checks it). For B, the bound is `proj/src`, which holds no
manifest, so the root is the working directory and nothing is sent; rust-analyzer climbs to `proj` itself.

**Cost.** A walk is a few `stat`s per ancestor (at most depth × markers, about 80 for a ten-deep path) and one
or two small manifest reads, once per buffer, cached beside the buffer's `file_trust` entry and cleared with it.
It runs only for a kind with adds on (rust-analyzer in slice 1): for the file that starts the server, before its
capabilities are known, and afterwards only when the server supports folder changes.

### R3. Library files (slice 2)

A file under a library location of its kind is not walked and never starts a server. It is sent to the kind's
running server, if there is one; otherwise it is not served.

| Kind | Library locations (from the environment, with the tools' defaults; no program is run) |
| --- | --- |
| rust-analyzer | `$CARGO_HOME/registry`, `$CARGO_HOME/git` (default `~/.cargo`); `$RUSTUP_HOME/toolchains` (default `~/.rustup`), which holds the sysroot sources |
| gopls | `$GOMODCACHE` (default `$GOPATH/pkg/mod`, `$GOPATH` default `~/go`); `$GOROOT` when set |

The locations are read from ruse's own environment at startup and canonicalized; a file matches by its
canonical path having one as a prefix. Today such a file lies outside every trusted root, unless one holds the
cache (a trusted `~`, for example), and is refused by #1933's filter. Whether a library file may pass that
filter is Q1.

### R4. Kill-switch (slice 1)

`RUSE_LSP_ROOT=cwd` returns to today's behaviour except three fixes that stay: the canonical `rootUri` (#2313),
the close and reopen of a document whose URI changed, and the server process in `LspCoordinator.cwd`. With no
folder capability declared, `workspace/workspaceFolders` is answered `null` as today.
It sends no `workspaceFolders`, adds no folders and routes no library
files. *As built (slice 2):* the protected library set (R3's locations minus the user's project subtrees
inside them) stays on as a fourth exception: a file there is never given to a server and no server edit
touches it, which only refuses. It follows `RUSE_LSP_SYNC=full` (D-085), and
`:checkhealth` names it while it is set. It stays until a per-server config key replaces it.

### #963

Restart, backoff and disable stay keyed per kind. A restarted server gets `initialize` with the working
directory and has the kind's folder list re-added before its documents are reopened. This RFC no longer
blocks #963; #963's own comment about request-id collisions across a restart is #963's to solve (key
`pending` by the client generation).

*Amended by RFC-0046 (D-087, 2026-12-13):* a restarted server gets `initialize` with the old client's folder
list copied in (no re-adds after start), then its documents reopened; RFC-0046 settles the old client before
the restart, so no request id of it survives and none needs a generation key.

## Reference Invariants

- **INV-TRUST-1:** no folder is announced above the innermost trusted root holding the file; no server starts
  without the session grant (D-058, unchanged). A folder makes the server index and build that project, which
  the user trusted. Q1 is the one widening, and it is a question.
- **INV-FAIL-BOUNDED:** one process per kind, as today. The folder list is bounded by the distinct project roots
  of opened files.
- **INV-REMOTE-FIRST** (deferred): `LspRoot` is opaque and the walk runs over a probe.

## Failure modes & Recovery

| Failure | Effect | Recovery |
| --- | --- | --- |
| A marker the table misses | The root is a parent or the bound; the server may not find the project, as today | A config override of markers later; no worse than today |
| The server mishandles a folder add | Wrong or duplicate indexing | `RUSE_LSP_ROOT=cwd`; a per-server key later |
| The server lacks folder change support | Behaviour as today, A still fails for it | None in this RFC; a per-root server is #1010's |
| A manifest cannot be read | Root = the crate directory; the server finds the workspace itself | None needed |
| Many projects opened | Many folders on one server, each indexed | Folder removal later; `:untrust`/`:trust` resets |

## Security impact

- A folder add makes the server load that project, run its build scripts and proc-macros (rust-analyzer).
  The project lies inside a trusted root, so this is within the user's grant. The walk itself runs no
  program and reads only inside a trusted root.
- Today the same server already receives files from other trusted roots (#1933); the folder only lets it
  build their project correctly.
- Q1 would let read-only library files reach the running server. The server already indexes those crates as
  dependencies; no new project is announced and nothing is started.

## Performance impact

- No new process. A folder costs the server its project's index, which (a) would also pay, without (a)'s
  0.5 GiB fixed cost per root (measured).
- One cached walk per buffer, on the loop, only for a supporting server.

## Compatibility & Migration

- No persisted state; `workspaceFolders` and `didChangeWorkspaceFolders` are standard LSP.
- Behaviour changes in slice 1: the canonical `rootUri` (a fix for a symlinked working directory, #2313); the
  folder capability and the first folder; folder adds for nested or outside project roots (rust-analyzer only); the close and reopen of a document whose URI changed; the server process directory pinned to `LspCoordinator.cwd`.
- Behaviour changes in slice 2 (#2329): a library file outside the trusted roots reaches its kind's running
  server (Q1). A file in the protected set (every library location minus the working directory's and
  the trusted roots' subtrees inside one) that is not routed is never given to a server, even under a
  trusted root that holds it (a trusted `~`): it starts no server and its crate is not added as a folder,
  since building a dependency crate as a workspace could run its build scripts and proc-macros. A server
  edit (rename, code action, `applyEdit`) never touches a file in the protected set; it is counted as
  outside the trusted workspace. Both stay on under `RUSE_LSP_ROOT=cwd` (R4).
- Text updates: `spec/PRD.yaml` F-014 (one process per server, plus project folders); `docs/design/lsp.md`
  (a "Workspace folders" section, the trust-gate paragraph); `docs/design/health-check.md` (folder rows);
  `spec/dependencies.yaml:40` DEP-TOML (`purpose` and `exit_strategy` widen to `Cargo.toml` parsing). D-058 is
  unchanged.

## Observability

- `:checkhealth`: per server, its folders (relative to the working directory, or `~`-abbreviated), whether it
  supports folder changes, and the kill-switch row.
- Logs: `lsp.folder_added` (debug); roots only as `path_id`.

## Side effects

| Area | Effect |
| --- | --- |
| Trace and replay | None. LSP I/O is outside the determinism boundary (`lsp/mod.rs:4-6`); `--replay` ignores it |
| Remote (F-017, C-AGENT) | No remote LSP exists. The agent runs the same walk over its probe, and announces folders in its own path form |
| Plugins (RFC-0003, deferred) | A future plugin API may read a server's folders; nothing is exposed now |
| Design requirements | XPLAT-002 (folders compare by canonical path; Windows not claimed: no CI, and `canonicalize` returns `\\?\` paths that `path_to_uri` would break), TRUST-002 (gate unchanged; Q1 noted if accepted). The edits are listed per slice |
| Profiles | Identical under the vim and emacs profiles |
| macOS and Linux | `canonicalize` on both; on macOS `/tmp` and `/var` resolve to `/private/...`, which is #2313's case and is tested. No platform-sensitive path changes (no spawn or process change) |

## Rollback

`RUSE_LSP_ROOT=cwd` at run time; reverting either slice's PR in code. Nothing is persisted.

## Alternatives

- (a), a server per (kind, root): dropped (§ Options); the shape #1010 may need.
- (c), the status quo plus a notice: rejected.
- `cargo metadata` for the Rust root: rejected (§ Root detection).
- Adding a folder only when the root is outside every announced folder (rather than not equal to one):
  rejected, because case A's crate lies inside the working directory's folder and is exactly the one that must
  be added.
- The Cargo search climbing to the outermost trusted root (revision 2's Q6): not taken. With one server,
  rust-analyzer climbs from a member to its workspace itself (B), so the wider climb buys nothing measured.

## Rejected approaches

- Removing folders when their last buffer closes, now: deferred; a remove makes the server drop an index the
  user may come back to, and nothing measured needs it.

## Trade-offs

- One process instead of one per root, against nvim's default shape and #1010's per-root revoke (which must
  then stop the whole server, as `:untrust` does today).
- A file walk instead of Cargo: no program runs, at the cost of following Cargo's rule ourselves.

## Risks

- A folder naming a crate the server already found (A0) is inferred harmless; the smoke run checks that it
  causes no reload or flicker, not only the end state. If it does, slice 1 adds only roots rust-analyzer
  would not discover (two or more levels below a folder) and says so.
- Servers other than rust-analyzer were not probed for folder support; for those without it nothing changes.
  (#2363 probed pyright, typescript-language-server, lua-language-server and gopls.)
- An ancestor add for pyright, lua-language-server or gopls removes the folders below it in the same event
  (D-086's amendment), so files opened in any order end in one non-nested list. pyright then clears the
  diagnostics of an open file that moved to the ancestor until that file's next `didChange` (probed with
  pyright 1.1.414); hover and definition work at once. lua-language-server publishes again at once.

## Re-evaluation conditions

- #1010 lands per-root trust and revoke: a per-root server ((a)) may be needed to revoke one root.
- A server is reported to mishandle folder adds, or folders grow large in practice: add removal, or a
  per-server key.
- The config-driven server registry lands: markers become per-server config.
- C-AGENT (remote LSP) lands: run the walk agent-side.

## Slices

| # | Issue | Milestone | Content | Acceptance and tests | Spec, doc and DR updates |
| --- | --- | --- | --- | --- | --- |
| 1 | #2006 | v0.2.14 | R1, R2, R4: canonical `rootUri`; `workspaceFolders` in `initialize` (the working directory, plus the spawning file's root for rust-analyzer); the capability declared and the server's read; the folder list on `LspClient` and `workspace/workspaceFolders` answered by `take_one`; process cwd = `LspCoordinator.cwd`; the walk with its probe, marker table and Cargo step; **folder adds for rust-analyzer only**, before `didOpen`, with `Held::Folder` before `initialize`; the (kind, URI) check with `didClose`/`didOpen` on a changed URI; the kill-switch | **Walk unit tests on a fake probe:** each kind's groups and order; nearest within a group; `.git` as a directory and a file; a marker above the bound ignored; fallback to the bound; Cargo: a member gets its workspace root, the first non-excluding ancestor wins, `members` unchecked, `exclude` as a path prefix, a literal member overriding it, an implicit member, `package.workspace`, a bad or oversized manifest. **Coordinator tests with a fake server:** `initialize` carries the canonical `rootUri` and folder under a symlinked working directory (#2313); a spawn triggered by a case-A file puts its root in `initialize`; a later case-A file sends one `didChangeWorkspaceFolders` before its `didOpen`; a second file of the same project sends none; a file whose root is the working directory sends none; a pyright or clangd server with change support gets no add; a server without `changeNotifications` gets no add; an add before `initialize` answers is held as `Held::Folder`, survives a `didClose` of another document, and is sent in order; `workspace/workspaceFolders` returns the list (and `null` under the kill-switch); `:saveas` sends `didClose` then `didOpen` with the new URI, adding a new root first; `:cd` sends nothing; `:untrust`/`:trust` resets the list; `RUSE_LSP_ROOT=cwd` sends no folders. **Smoke** (ignored, like `live_lsp_pipeline`): rust-analyzer on case A (diagnostics, hover, definition), and on A0, where the needless add must cause no workspace reload and no diagnostics flicker (no new `$/progress` reload cycle, and no publish that clears the file's diagnostics after they first arrive), not only the right end state | PRD F-014; `lsp.md`; `health-check.md`; `spec/dependencies.yaml:40` (DEP-TOML); D-086 rollout. DR: XPLAT-002 (canonical comparison of roots and folders) |
| 2 | #2329 (shipped) | v0.2.14 | R3: library locations per kind; routing to the running server; the trust-filter rule per Q1 | A registry, toolchain and GOMODCACHE file reaches the running server and starts none; with no server running, it is not served; a library file is not walked and adds no folder; under `RUSE_LSP_ROOT=cwd` it is refused as today | `lsp.md` (trust gate); `config-schema.yaml` `workspace.trusted_roots` description if Q1 is accepted. DR: TRUST-002 notes. *As built:* the locations live in `lsp/libraries.rs`; the routing set drops a location that holds the working directory (the user's project, e.g. `$GOROOT/src`, is never a dependency); the library check runs before the trusted-root check, so a trusted root holding a cache starts nothing for it; a library document is reopened to a restarted server but never restarts one; two sets: the routing set drops whole each location holding the working directory or a trusted root (`GOROOT=/` routes nothing), the protected set keeps every location minus the user's project subtrees inside one, and an unrouted protected file is Outside and never edited, under the kill-switch too; gopls routing mirrors lspconfig but is unmeasured |

## Open questions

Each was checked against the code as a case users hit.

1. **May a library file pass the #1933 trust filter?** *Case:* a goto into a dependency opens
   `~/.cargo/registry/.../lib.rs`; `sync_focused` refuses it before any server (`sync_poll.rs:393-396`), so the
   buffer shows the outside-root notice and hover and definition fail, though the server serves it (case C).
   *Recommendation:* yes, only for R3's library locations of the file's own kind, only to an already running
   server, and never with a folder add or a spawn. The server already indexes these crates as dependencies,
   nothing new is started, and the user's trust decision covers the project that depends on them.
2. **Should a file under another trusted root (outside the working directory) get its root added as a
   folder?** *Case:* #2006, a file under a second root listed in `workspace.trusted_roots`; today it reaches
   the cwd-rooted server (`file_trusted`, `lsp_coordinator.rs:531-541`) with the wrong project model.
   *Recommendation:* yes, the same rule as inside the working directory. The root is trusted, and the server
   already receives the file. The cost is that #1010's per-root revoke cannot take one folder's running code
   back without stopping the server; until #1010, `:untrust` stops everything anyway. Rejecting it means adds
   happen only for files under the working directory, and #2006 stays as reported.

## Changes since review

### Revision 4 (review of revision 3: NOT READY, 4 required changes; design confirmed)

1. **Adds for rust-analyzer only in slice 1.** Every kind gets the declaration and the first folder; another
   kind's adds wait for a probe of its failing case (the pyright `scripts/requirements.txt` and nested
   `.git`/`.clang-format` risks). The A0 smoke check covers reload and flicker.
2. **`:saveas`:** revision 3's text was wrong against `sync_poll.rs:407-414`. The (kind, URI) check on each
   sync is back, closing and reopening on a changed URI and walking the new path.
3. **The folder list lives on `LspClient`,** answered in `take_one` (`client.rs:494`); LSP 3.17's `null` and
   `[]` are stated; the held add has its own `Held::Folder` variant, which `did_close`'s `retain`
   (`client.rs:373`) does not drop.
4. **One kill-switch wording** everywhere.

Recommended changes, all taken: the first file's root goes in `initialize.workspaceFolders`; process cwd is
`LspCoordinator.cwd`; dynamic registration for folder changes is not honoured; the probe scripts are said to be
ephemeral; #2006 stays open for the other kinds; the nested-trusted-root member edge case; the Q2 rejection
consequence; Q1's locations from ruse's environment, compared as canonical prefixes.

### Revision 3 (maintainer measurements; scope narrowed)

The maintainer measured rust-analyzer stable in five setups (§ Evidence). Only case A fails, and a workspace
folder on the same server fixes it; a registry file works on the wire. So:

- One server per kind stays. Revision 2's `ServerId`, slots, per-kind cap, notice and lane re-keying are
  dropped; (a) moves to #1010's design space.
- `initialize` declares workspace folders; project roots found by the walk are added with
  `didChangeWorkspaceFolders` when the server supports it; none are removed.
- Kept from revision 2: the Cargo rule, the probe API, canonical comparison and #2313, the library-file rule
  (now routed to the one server), the kill-switch (now turning off folder adds and library routing).
- The divergence from nvim is recorded. #963 stays per kind and is no longer blocked.
- Questions: revision 2's Q1-Q6 are resolved or gone (no cap, the kill-switch kept, `workspaceFolders` sent,
  process cwd unchanged, the session grant unchanged, the innermost bound kept); two remain, each a case read
  in the code.
- The file was renamed from `RFC-0045-language-server-identity-and-roots.md`.

### Revision 2 (independent review: NOT READY, 12 required changes)

The review found the revision 1 design sound and asked for: one kill-switch definition; library files never
spawning a root; the Cargo step following Cargo's actual rule (first non-excluding ancestor, `exclude` as a
path prefix, a literal member overriding it, implicit members, no globs); the DEP-TOML amendment; roots
compared by canonical path, not `(dev, ino)` (#2313), with Windows not claimed; Q6 offering the outermost
bound for the Cargo search; the (`ServerId`, URI) check on each sync; the cap's semantics; slice 1's
byte-identical `:checkhealth`; the DR edits per slice; a probe with `exists` and `canonicalize`; nvim cited at
the pinned v0.12.7. Nits: the generation's other uses, `server_id` logged from the coordinator, display-only
lane labels, `ServerId` in `sched`, the `cargo` cost marked inferred, the sync counters on `LspClient`, relative
`PATH` entries, #963's 5 × N crash loop, a recommendation on every question.

## D-record draft

See D-086 in `spec/DECISIONS.md`; it is open until accepted.

## Appendix: the probes

- **Revision 3 (the maintainer's; ephemeral, not kept):** `probe.py` starts rust-analyzer in the given root with `checkOnSave`,
  build scripts and proc-macros off, sends `initialize`, `initialized` and `didOpen` (URIs from `realpath`),
  answers server requests with `null`, waits for progress to end, and records diagnostics, hover and
  definition. `probeW.py` adds `workspaceFolders=[root]` and the client capability to `initialize`, and sends
  `didChangeWorkspaceFolders` adding the crate before `didOpen`.
- **Revision 2's RSS probe:** a Python driver started three servers at once (`rootUri` = a two-member
  workspace; a single crate; the workspace with both as `workspaceFolders`), waited until every `$/progress`
  token ended plus 5 s of quiet, sampled `ps -o rss` three times, and shut each down.
