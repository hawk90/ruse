---
doc: rfc
project: ruse
title: "RFC-0045: Language-server identity and roots: one server per (kind, project root), behind a never-reused ServerId"
summary: >
  ruse starts one language server per kind (rust-analyzer, clangd, ...), keyed by a string, with the working
  directory as `rootUri`. Since #1933 a file under another trusted root is served by that cwd-rooted server,
  whose project model does not contain it (#2006), and #963's restart has no identity to hang its state on.
  This RFC decides five things:
  (1) identity: a never-reused `ServerId` per server process replaces the string key everywhere, including
  `LaneKey::Lsp`, with a slot per (kind, root) holding what outlives a process;
  (2) roots: per-kind markers found by a walk that never climbs above the innermost trusted root holding the
  file (except the Cargo workspace search, Q6), compared by canonical path, with a Cargo workspace step that follows Cargo's own rule so a member
  crate gets its workspace's root (Q6 proposes letting that step climb to the outermost trusted root), and
  library files that never start a server;
  (3) spawn failures: a missing binary is remembered per kind, a failed start per (kind, root);
  (4) `:untrust` stays "stop all" until #1010;
  (5) #963's supervision state lives on the (kind, root) slot, not on the process id.
  Measured: rust-analyzer 1.99.0 holds 528-537 MiB per process on tiny crates, and one process with two
  workspace folders 535 MiB, so a second root costs about 0.5 GiB; a per-kind cap of 8 and a notice at 3
  bound it. Open until the maintainer decides Q1-Q6 (D-086).
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/lsp.md
  - ../../design/view-window-workspace.md
  - ../../design/stability-and-observability.md
  - ../../design/scheduler.md
  - ../../design/remote-runtime.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md
  - ../accepted/RFC-0041-error-codes-and-reports.md
  - ../accepted/RFC-0044-incremental-didchange.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/design-requirements.yaml
---

# RFC-0045: Language-server identity and roots: one server per (kind, project root), behind a never-reused ServerId

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** proposed, revision 2 (after one independent review). D-086 is open until the maintainer decides
  Q1-Q6
  ([§ Open questions](#open-questions)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-086](../../../spec/DECISIONS.md) (open).
- **Issues:**
  - Closes #2006 (slice 2).
  - Gives #963 (supervision) its identity (slice 3 is #963 itself).
  - Leaves #1010 (multi-root workspaces with per-root trust and per-root revoke) out of scope; slice 2's slot
    key is what #1010's per-root revoke filters by.

## Summary

Today one language server runs per *kind*, keyed by the `&'static str` that `lsp::server_for_ext` returns, and
every one is started with the working directory as `rootUri`. #1933 made files under the user's other trusted
roots eligible for a server, so such a file now reaches a server rooted somewhere else: its project model does
not contain the file (#2006). #963's restart needs to tell an old process from its replacement, and today the
replacement would reuse the same key and restart request ids at 1 (noted on #963).

This RFC proposes nvim's model: **one server per (kind, project root)**. Each running process gets a
`ServerId`, minted by the coordinator and never reused, which keys everything that belongs to that process (the
client map, open documents, pending requests, solicit windows, tasks, scheduler lanes, environment reports).
What outlives a process (the spawn failure, and later #963's restart count, backoff and disabled flag) lives on
a **slot** keyed by (kind, root). The root comes from a per-kind marker walk that never climbs above the
innermost trusted root holding the file. A Cargo workspace step gives a member crate its workspace's root.
With no marker, the root is that trusted root, which for a file under the working directory is the working
directory (today's root). A missing binary is remembered per kind, a failed start per slot. `:untrust` still
stops every server.

The cost is a process per extra root. Measured on rust-analyzer 1.99.0, that is about 0.5 GiB per root, so a
per-kind cap (8) and a one-time notice at the third root bound it. Option (b), one process per kind with
`workspaceFolders`, measured 535 MiB for two roots. It is deferred, not rejected: the trust and supervision
arguments below decide against it for now, and the slot key admits it later per kind.

The work lands in three slices: 1, the `ServerId` refactor with no behaviour change; 2, roots and per-root
spawn (#2006); 3, supervision (#963).

## Motivation / Problem

### 1. Premise on `main` (`d7dbf0bb`)

Each line below was read in the code on that commit.

- **The root is fixed at construction.** `LspCoordinator::new` sets `root_uri: lsp::path_to_uri(&cwd)`
  (`apps/tui/src/app/lsp_coordinator.rs:350`). `spawn_server` passes it to every spawn
  (`app/lsp_coordinator/sync_poll.rs:789`), and `initialize_params` sends it as `rootUri`
  (`lsp/protocol.rs:104-116`). No `workspaceFolders` are sent and the client does not declare the capability.
  The server process inherits ruse's own working directory: `spawn_lane` sets no `current_dir`
  (`lsp/client.rs:111-131`).
- **Servers are keyed by kind.** `server_for_ext` (`lsp/mod.rs:29-50`) maps an extension to
  `(key, command, languageId)`; `.ts`/`.js` share one key, and so do `.c`/`.cpp`/`.h`. That key, as a
  `&'static str` or a `String` copy, keys:
  - the client map `lsp: HashMap<String, LspClient>`;
  - `lsp_tried: HashSet<String>` (one spawn attempt per key a session, `sync_poll.rs:400`);
  - `env_reports`;
  - `pending` and `solicits` (`HashMap<(String, i64), _>`);
  - `ServerEdit.key`;
  - `LspDoc.server` (with `client_gen` beside it);
  - `sched::Tasks` (`TaskKind::LspRequest { server: String, .. }`, `cancel_server`);
  - the scheduler's `LaneKey::Lsp(&'static str)` (`sched.rs:221`, registered at `:459`, closed at `:580`).

  That is about 70 non-comment lines across the coordinator, `sched.rs` and `sched/tasks.rs`.
- **Client instances already have a never-reused number.** `LspClient::generation()` comes from a global
  `AtomicU64` (`lsp/client.rs:72`, `:174`). RFC-0044 keys a document's last-sent text by it, and `close_doc`
  and the `didClose` gating check it (`lsp_coordinator.rs:565-569`, `:674`). Request ids restart at 1 per
  client (`client.rs:170`).
- **Trusted roots only filter.** `file_trusted` (`lsp_coordinator.rs:531-541`) admits a file under the working
  directory or a listed root (`trust::file_in_roots`), but the server it is handed to is the one rooted at the
  working directory. Every server still needs the session grant (`self.trusted`, D-058), which belongs to the
  working directory.
- **Spawn failure is per kind and for the session.** A failed `Command::spawn` is reported once
  (`lsp.spawn_failed`, #773), and the key stays in `lsp_tried`, so nothing retries it. A server that starts and
  then dies stays in the map as an ended client (noted on #963: it is never reaped).
- **`:untrust` stops everything** (`revoke_trust`, `lsp_coordinator.rs:418-446`, #2005).

### 2. Why the working directory was the root, and why that no longer holds

F-014 slice 1 (#294) started one rust-analyzer for the focused file with the working directory as root. Its
acceptance was "no duplicate process per server" (`lsp/mod.rs:26-28`). It was the smallest correct shape at the
time, because D-058 trusted only the working directory: a file elsewhere got no server at all, so a single root
could not be wrong for any file that was served.

Two things changed:

1. #1933 added `workspace.trusted_roots` as a per-file filter. A file under `~/other` is now served, by a
   server whose `rootUri` is the working directory. rust-analyzer then sees a file outside every crate it
   loaded, and a TypeScript, Python or Go server applies the wrong project's configuration to it (#2006).
2. #963 needs an identity per process. A restarted client would take the same string key, and its request ids
   would collide with the dead one's in `pending` and `solicits`. Supervision state also needs a home that
   survives the process.

`docs/design/view-window-workspace.md` §8.2 already says each `WorkspaceRoot` scopes its LSP services. This RFC
is the LSP half of that sentence, without #1010's per-root trust.

### 3. What other editors do [read in source]

- **nvim**, the pinned v0.12.7 (`spec/parity/upstreams.yaml:82-83`), under `runtime/lua/vim/`. The local
  v0.13.0 runtime was read first and agrees in substance; the line numbers below are the pinned tag's.
  - `reuse_client_default` (`lsp.lua:119`) reuses a client only if the name matches and every workspace folder
    of the new config is among the client's. So the default is one client per (name, root).
  - `vim.lsp.start` computes `root_dir` from `root_markers` with `vim.fs.root` (`lsp.lua:749`).
  - The server process runs with `cwd = config.cmd_cwd or config.root_dir` (`lsp/client.lua:489`).
  - `initialize` sends `rootUri`, `rootPath` and `workspaceFolders = [root]` (`lsp/client.lua:562`), and the
    client declares `workspace.workspaceFolders = true` (`lsp/protocol.lua:598`).
  - `didChangeWorkspaceFolders` is sent only on an explicit `add_workspace_folder` / `remove_workspace_folder`
    (`lsp/client.lua:1480`, `:1502`; callers `lsp/buf.lua:1059`, `:1082`).
  - A client is not stopped when its last buffer detaches: `_on_detach` sends `didClose` and keeps the client
    (`lsp/client.lua:1365`).
  - `vim.fs.root` (`fs.lua:475`) climbs to the filesystem root with no upper bound. Each marker item is tried
    against all ancestors before the next item, and a nested list gives equal priority.
- **nvim-lspconfig** (`~/.local/share/nvim/lazy/nvim-lspconfig/lsp/`), the configs most nvim users run:
  - `rust_analyzer.lua` takes the nearest `Cargo.toml` and then runs
    `cargo metadata --no-deps --manifest-path <crate>/Cargo.toml` to get `workspace_root`. It falls back to
    `rust-project.json`, then `.git`. A library file (registry, toolchain, sysroot) reuses the most recent
    client's root and never starts one (`rust_analyzer.lua:70-86`); `gopls.lua:88-101` does the same for the
    module cache and GOROOT.
  - `ts_ls.lua` uses lockfiles (`package-lock.json`, `yarn.lock`, `pnpm-lock.yaml`, `bun.lockb`,
    `bun.lock`), then `.git`, then cwd. A lockfile marks a monorepo's root, where a `package.json` would split
    it into one server per package.
  - `pyright.lua`: `pyrightconfig.json`, `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`,
    `Pipfile`, `.git`.
  - `clangd.lua`: `.clangd`, `.clang-tidy`, `.clang-format`, `compile_commands.json`, `compile_flags.txt`,
    `configure.ac`, `.git`.
  - `gopls.lua`: `go.work`, then `go.mod`, then `.git`.
  - `lua_ls.lua`: `.emmyrc.json`/`.luarc.json`/`.luarc.jsonc`, then the linter and formatter configs, then
    `.git`.
- **Cargo** (verified here): `cargo metadata --no-deps --manifest-path ws/m1/Cargo.toml` on a two-member
  workspace returns `workspace_root = ws` and both packages. So rust-analyzer started on a member crate loads
  the whole workspace anyway, and two members rooted apart mean two full copies.

### 4. The problem

A file under a second trusted root gets the wrong project model (#2006). Supervision (#963) has no identity
that tells processes apart and no place for state that must survive a restart.

## Decision criteria (fixed before the options)

1. **Correctness:** each served file reaches a server whose root contains its project. A Cargo member must get
   its workspace's root.
2. **Trust (INV-TRUST-1):** the root never widens what a server is pointed at beyond a trusted root. A later
   per-root revoke (#1010) must be able to stop exactly the code it revokes, the reading D-058 and #2005 adopted
   ("stopping the server is the only state equal to never having trusted").
3. **Failure isolation:** one root's crash loop or bad build must not take down or disable another root's
   service (#963).
4. **Cost:** processes and resident memory per extra root, measured. The total stays bounded
   (INV-FAIL-BOUNDED).
5. **Reversibility:** what it adds to a protocol, persisted state or a dependency, and whether a runtime switch
   returns to today's behaviour.
6. **Parity:** what nvim does by default.

## Options

### (a) One server per (kind, root), behind a never-reused `ServerId` (recommended)

Each (kind, root) pair gets its own process, as in nvim. The criteria:

- **Correctness and parity:** both hold.
- **Trust:** a per-root revoke stops exactly that root's processes.
- **Isolation:** one root's crash does not touch another's server.
- **Cost:** a process per extra root, about 0.5 GiB each for rust-analyzer (§ Measurements).

### (b) One server per kind, with `workspaceFolders` and `didChangeWorkspaceFolders` (deferred)

The first root starts the server, and each later root is added with `didChangeWorkspaceFolders`. Measured: one
rust-analyzer with two folders held 534.6 MiB against 528.0 + 536.5 MiB for two processes. So (b) saves about
0.5 GiB per extra rust-analyzer root. It is deferred, not rejected, for these reasons:

- **Trust.** Removing a folder does not stop what the server already runs for it: build scripts,
  proc-macro servers, a `cargo check`. #1010's per-root revoke then has no state equal to "never trusted" short
  of stopping the whole process, which takes every other root with it. That is the reading of INV-TRUST-1 that
  D-058/#2005 adopted.
- **Support varies.** A server announces multi-root support in `workspace.workspaceFolders`. One that does not
  needs (a) anyway, so (b) means two code paths, chosen per server at run time. ruse has seven kinds and
  probed this for none but rust-analyzer.
- **Isolation.** One crash takes every root of the kind down, and #963's restart and disable act on all of
  them together.
- **Parity.** nvim adds folders only on an explicit `add_workspace_folder`.
- **Re-evaluate** if users hit the per-kind cap or the notice, or if memory complaints name a kind. The slot
  key (kind, root) admits mapping several slots to one `ServerId` for a kind that declares support, without
  changing the identity model.

### (c) The status quo plus a notice (rejected)

Keep the cwd-rooted server, and tell the user once that a file outside the working directory is served with
the working directory's project model. This costs nothing, but #2006 stays: diagnostics, goto and completion
are wrong or empty for such a file. The notice would only describe the bug. It remains what ships until
slice 2.

### Root detection: a file walk, not `cargo metadata`

nvim-lspconfig asks Cargo for the workspace root. ruse walks the files instead and parses `Cargo.toml` with
the `toml` crate it already has (DEP-TOML, `apps/tui/Cargo.toml:50`). The reasons:

- **Cargo runs workspace-chosen programs.** `cargo` goes through the rustup proxy, which honours the workspace's
  `rust-toolchain.toml`. That file may install a toolchain or name a local toolchain `path`, which is code the
  workspace chose.
- **Cost.** A subprocess would have to run off the loop and delay the first spawn. Its cost (inferred, not
  measured here: a rustup proxy plus a Cargo start) is milliseconds to tens of milliseconds.
- **Cargo's rule is small enough to follow exactly** (R2's Cargo step, probed against `cargo metadata` by the
  review): no glob matching is needed, so no new crate is needed either (D-034). Where a manifest cannot be
  read, the walk falls back to the crate directory. That is still correct, because rust-analyzer runs
  `cargo metadata` from there and loads the workspace itself; it only loses the deduplication.

## Measurements

Taken on 2026-12-13, macOS arm64, under a host load average of about 88 on 12 cores. RSS does not depend on
timing, so the load does not affect the numbers. The binary was `rust-analyzer 1.99.0 (b940084d 2026-09-28)`,
from the stable toolchain. It was launched at `nice 15` by a 150-line Python LSP driver (§ Appendix). Three
servers ran at once:

| Server | `rootUri` | `workspaceFolders` | Files opened | RSS after settle |
| --- | --- | --- | --- | --- |
| a_ws | `ws` (a workspace of two one-line crates) | — | `ws/m1/src/lib.rs` | 528.0 MiB |
| a_solo | `solo` (one one-line crate) | — | `solo/src/lib.rs` | 536.5 MiB |
| b_both | `ws` | `[ws, solo]` | both | 534.6 MiB |

- **How it was read:** "settled" means every `$/progress` token had ended and the server had been quiet for
  5 s. All three settled in 39 s. RSS (`ps -o rss`) was sampled three times, 2 s apart, and all three
  samples agreed. Every process was then shut down (`shutdown`/`exit`), and none was left running (checked
  with `pgrep`).
- **Reading:** about 0.53 GiB per process is fixed cost, which is std's sysroot and the server's own tables.
  The projects add almost nothing at this size. So (a) costs about 0.5 GiB per extra rust-analyzer root and
  (b) costs about nothing for small projects.
- **Inferred, not measured:** for real projects the per-project index adds the same amount under both (a) and
  (b), so the gap between them stays roughly the fixed cost.
- **Not measured:** the other servers. clangd is installed but was not probed, to keep to one measurement on a
  loaded host. Their costs are unknown, and their fixed costs are expected to be smaller than
  rust-analyzer's.
- **Threads and lanes:** each server has a reader thread and a writer thread, and scheduler lane bounds of
  128 MiB in and 32 MiB out (`sched.rs:95`, `lsp/writer.rs:29`). These are bounds, not allocations.

## Recommendation

Adopt (a) with the identity in R1, the roots in R2, the failure bookkeeping in R3 and the bounds in R5. Defer
(b) with the trigger above, and reject (c).

## Guide-level explanation

A user who trusts `~/work/api` and `~/work/web` and starts ruse in `~/work/api` today gets one rust-analyzer
rooted at `~/work/api`, which also receives `~/work/web/src/lib.rs`. After slice 2:

- Opening `~/work/web/src/lib.rs` starts a second rust-analyzer, rooted at `~/work/web` (or at its Cargo
  workspace root inside that trusted root), with its process working directory there.
- Files of the same project share one server. Two member crates of one Cargo workspace share the
  workspace's server.
- `:checkhealth` lists each server with its kind and root:
  - `lsp server: rust-analyzer (.)  running, 3 documents`
  - `lsp server: rust-analyzer (~/work/web)  running, 1 document`
- Messages name the root when it is not the working directory: `language server rust-analyzer (~/work/web)
  exited (signal 9)`.
- The third concurrent server of one kind shows a one-time notice that each root runs its own server and that
  `:checkhealth` lists them. Past 8 servers of a kind, a new root is not served, and the file's LSP commands
  say why.
- `RUSE_LSP_ROOT=cwd` maps every file to the slot (kind, working directory): today's behaviour, #2006
  included. The server process then runs in the working directory. `:checkhealth` names the switch while it is
  set.

Nothing changes for a single-project session: a file under the working directory with no marker between it
and the working directory is rooted at the working directory, as today.

## Reference-level explanation

### R1. Identity (slice 1)

"The working directory" in this RFC is `LspCoordinator.cwd`, fixed at startup. A later `:cd` does not move
it, and no server is re-rooted by `:cd`.

```rust
/// One language-server process for this session (RFC-0045 R1). Minted by the coordinator, never reused;
/// a restart (#963) mints a new one. Process-local: never on the LSP wire, never persisted (ID-003).
/// Defined in `sched` (or a small ids module beside it), so `sched.rs` does not import from the coordinator.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(crate) struct ServerId(NonZeroU64);

/// What outlives one process: the server for one (kind, root).
struct Slot {
    kind: &'static str,          // `server_for_ext`'s key until a config registry replaces it
    root: LspRoot,               // R2
    current: Option<ServerId>,   // the live process, if any
    failed: Option<StartFailure>,// R3
    // #963 adds: restarts, backoff_until, disabled (R4)
}
```

- **Live processes are keyed by `ServerId`.** That covers:
  - the client map (`HashMap<ServerId, LspClient>`; the sync counters stay on `LspClient`, so they follow it);
  - `LspDoc.server`, replacing both `server: &'static str` and `client_gen`, with every use in `doc_sync.rs`,
    `close_doc` and the `didClose` gating (`lsp_coordinator.rs:565-569`, `:674`);
  - `pending` and `solicits` (`(ServerId, i64)`), `ServerEdit` and `env_reports`;
  - `sched::Tasks` (`TaskKind::LspRequest { server: ServerId, .. }`);
  - `LaneKey::Lsp(ServerId)`, including its matches outside `sched.rs`: `app/session/frame_gather.rs:479` and
    `app/session/ex_exec/listings.rs:231`.
- **`ServerId` subsumes the client generation.** The coordinator mints it and `LspClient::generation` goes, so
  `lsp/` never names the type. The `no_process_ids` scan (`apps/tui/tests/no_process_ids.rs`, ID-003) adds
  `ServerId` to `PROCESS_IDS`.
- **Request ids cannot collide across a restart.** The restarted process has a new `ServerId`, and pending
  entries are keyed by `(ServerId, request id)`. This closes #963's comment about `next_id` restarting at 1.
- **Slots are keyed by `(kind, LspRoot)`** in `HashMap<(&'static str, LspRoot), Slot>`. In slice 1 the root is
  always the working directory, so there is one slot per kind. Slice 1 keeps today's `rootUri` byte for byte:
  the working directory's URI as given, not canonicalized. So nothing changes in slice 1 for a symlinked
  working directory either; slice 2 switches to the canonical root (R2).
- **The scheduler keeps a label per LSP lane** (`register_lsp(id, label, pump)`), so `:checkhealth` lane rows
  still read `lsp rust-analyzer in`. With more than one root of a kind they read
  `lsp rust-analyzer (~/work/web) in`. The label is display-only, and it may contain a path, so the
  `sched.lane.*` log events keep logging only `LaneKey::kind()`.
- **`:checkhealth` stays byte-identical in slice 1.** Server rows (env, sync, lanes) are sorted by (kind, root),
  and a kind with one slot is labelled by its kind alone, as today.
- **Display, in one place:**
  - **`:checkhealth`, the status line and messages** show the kind and the root. The root is shown relative to
    the working directory when it lies under it (`.` for the working directory itself), and otherwise as an
    absolute path with `~` for the home directory. Messages omit the root when it is the working directory, so
    the single-root wording is today's.
  - **Logs** (`lsp.spawned`, `lsp.exited`, `lsp.spawn_failed`, `lsp.stopped`, `lsp.sync_full`, ...) carry
    `server` (the kind), `server_id` (the number) and `root` as `log::path_id(root)`, never a path
    (`log.rs` policy: paths are logged as a 16-hex hash). The coordinator passes these values in. Today some
    of these events log the program's file name, taken inside `lsp/client.rs`; they switch to the
    coordinator's values.
  - **The `ServerId` number** appears in logs and in the debug form (`rust-analyzer#3`). The user is shown the
    root, not the id.

### R2. Roots (slice 2)

```rust
/// A language server's project root (RFC-0045 R2): built only by `detect_root`, compared by canonical path.
pub(crate) struct LspRoot { path: PathBuf /* canonical */ }
```

**Typed root.** `LspRoot` has private fields, so only the detector can build one. Two roots are equal when
their canonical paths are equal, on every platform.

- **Not `(dev, ino)`.** Comparing `(dev, ino)` was considered and dropped. It would join two different
  canonical spellings of one directory under one server, which would then see URIs in a form other than its
  root's. That is #2313's failure: a symlinked root with canonical file paths gets no diagnostics from
  rust-analyzer.
- **Closes #2313 for detected roots.** `rootUri` and `workspaceFolders` are built from the canonical root,
  the same form as the canonical file URIs ruse already sends. The root becomes a URI only at the protocol
  boundary (`initialize`).
- **Non-Unix is not claimed.** ruse has no Windows CI, and `std::fs::canonicalize` there returns a verbatim
  `\\?\` path, which `path_to_uri` would turn into a broken URI. A Windows root needs that prefix stripped
  before it reaches a URI, with a test, once Windows CI exists (XPLAT-002).

INV-REMOTE-FIRST is deferred (D-039), but the type keeps its seam. A remote root, when C-AGENT lands, is a
further variant with a host. It never equals a local root, so no local path can stand for a remote one. The
detector is written over a three-method probe, so the agent can run the same walk where the files are:

- `exists(dir, name)`, not `is_file`: `.git` is a directory, or a file in worktrees and submodules;
- `read_small(path, cap)`;
- `canonicalize(path)`.

**Bound.** The marker walk starts at the file's directory and stops at the bound: the **innermost** trusted
root that holds the file. The working directory counts as a trusted root while the session is trusted. The
walk never looks above the bound (INV-TRUST-1). The innermost root is chosen so that a user who trusts `~`
does not get a `~/.git` dotfiles repository as the root of a file in a project without markers. `.git` and
the fallback stop there.

**The Cargo exception (Q6).** The Cargo workspace search (step 4 of the Cargo step below) is the one exception
proposed for the maintainer: it may climb to the **outermost** trusted root that holds the file. Every
directory it climbs through is inside a trusted root, so INV-TRUST-1 holds.

Example: `RUSE_TRUSTED_WORKSPACES=~/code`, with the working directory at `~/code/proj/crates/a`.

- The innermost root is `~/code/proj/crates/a`, but the workspace manifest `~/code/proj/Cargo.toml` lies
  within the trusted `~/code`.
- With the outermost bound for this step, the crate gets the workspace root `~/code/proj`, and a later file in
  `~/code/proj/crates/b` shares that server.
- With the innermost bound, the two member crates would each get a rust-analyzer loading the whole
  workspace.

**Library files.** A file under a toolchain or package cache never starts a server for its own root:

- for rust-analyzer, `CARGO_HOME/registry`, `CARGO_HOME/git`, `RUSTUP_HOME/toolchains` and the sysroot source;
- for gopls, `GOMODCACHE` and `GOROOT`.

Such a file (reached by goto, for example) is served by the kind's most recently used live slot, or by none if
there is none. lspconfig does the same (`rust_analyzer.lua:70-86`, `gopls.lua:88-101`). The file is still
subject to the trust filter (#1933). Today such a file lies outside every trusted root and is not served at
all, and that stays so unless a trusted root holds the cache (a trusted `~`, for example).

**Markers.** Each kind has ordered groups. Within a group the nearest directory with any of its markers wins
(nvim's "equal priority" nested list). The first group with a hit decides.

| Kind | Groups, in order |
| --- | --- |
| rust-analyzer | the Cargo step below; `rust-project.json`; `.git` |
| clangd | `.clangd`, `.clang-tidy`, `.clang-format`, `compile_commands.json`, `compile_flags.txt`, `configure.ac`; `.git` |
| pyright | `pyrightconfig.json`, `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, `Pipfile`; `.git` |
| typescript-language-server | `package-lock.json`, `yarn.lock`, `pnpm-lock.yaml`, `bun.lockb`, `bun.lock`; `.git` |
| gopls | `go.work`; `go.mod`; `.git` |
| lua-language-server | `.emmyrc.json`, `.luarc.json`, `.luarc.jsonc`; `.luacheckrc`, `.stylua.toml`, `stylua.toml`, `selene.toml`, `selene.yml`; `.git` |

The lists are nvim-lspconfig's. One difference is ruse's choice: lspconfig's flat lists (pyright, clangd) try
each marker against every ancestor in turn, and ruse makes a kind's project markers one equal-priority group,
so the nearest project wins. A user's config can override a kind's groups when the config-driven server
registry lands.

**The Cargo step.** It follows Cargo's own rule, which the review probed with `cargo metadata`. These steps
run once, from the file's directory:

1. Find the nearest `Cargo.toml` between the file and the bound, inclusive. Its directory is the crate, `C`.
   If there is none, go on to the next group.
2. If `C/Cargo.toml` has a `[workspace]` table, the root is `C`.
3. If it sets `package.workspace = "<path>"`, the candidate is `C/<path>`. It is accepted if it lies within
   step 4's bound (Q6) and has a `[workspace]` table.
4. Otherwise walk up from `C`'s parent to the bound (Q6), skipping each `[workspace]` whose `exclude` covers
   `C`. The first one that does not is the root, `W`. `members` is not checked, because Cargo does not check it
   to find the workspace.
5. `exclude` entries are path prefixes relative to the manifest, not globs. A literal `members` entry naming
   `C` overrides an `exclude` that covers it.
6. Implicit members need no extra step. They are the path dependencies of a root package under a `[workspace]`
   with no `members`, and step 4 reaches that `[workspace]` from them.
7. When a manifest does not parse, is larger than 1 MiB or cannot be read, the root is `C`.

No glob matching is needed, so no crate is added (D-034).

A worked example, with the working directory at `repo/` and `repo/Cargo.toml` containing
`[workspace] members = ["crates/*"]`:

- `repo/crates/a/src/lib.rs`: the crate is `repo/crates/a`, which has no `[workspace]` and no
  `package.workspace`. `repo/crates/` has no manifest. `repo/Cargo.toml` has `[workspace]` and no `exclude`
  covering the crate, so the root is `repo/`.
- `repo/crates/b/src/lib.rs` gets the same root, so both files share one server.

  Rooting at the members instead would start two rust-analyzers, each loading the whole workspace (Cargo
  returns the full workspace from a member, § 3): about 1 GiB, and `cargo check` run twice.
- With the working directory at `repo/crates/a` and only it trusted (`:trust`), the only trusted root holding
  the file is `repo/crates/a`. The walk cannot see `repo/Cargo.toml`, so the root is the crate, which is
  today's root. rust-analyzer still loads the workspace through `cargo metadata`; that is its own behaviour
  today (§ Security impact).
- A crate under `repo/` that `exclude` covers is rooted at itself, unless `members` names it literally.

**Fallback.** With no marker, the root is the bound. For a file under the working directory, when the working
directory is the innermost trusted root, that is the working directory: today's root.

**When roots are detected.** A root is found the first time a buffer is handed to a server, on the loop. The
walk is a few `stat`s per ancestor (at most depth × markers, about 80 for a ten-deep path) and at most one or
two small manifest reads. That is the same order of cost as the `canonicalize` that `file_trusted` already does
there. The result is cached in the buffer's `file_trust` entry, beside the trusted flag, under the same key
(buffer, path) and cleared by the same events (a trust change, the buffer's path changing). A marker created
after the first detection is not seen until the buffer's path changes or the session's trust changes; the
re-evaluation conditions say when to revisit this.

**A buffer whose server or URI changes.** This is new work: today's sync does not do it.

- **The check.** On each sync, the coordinator compares the `LspDoc`'s (`ServerId`, URI) with the pair the
  buffer maps to now. If either differs, it sends `didClose` to the old server and then `didOpen` to the new
  one, by the path #783 uses for a wiped buffer.
- **What it fixes.** This covers `:saveas` into another project. It also fixes `:saveas` within one root, where
  today the server keeps the old URI.
- **`:cd` causes no churn.** `:cd` rewrites buffer paths to relative ones (`app/ex_more.rs:179-210`).
  Re-detection from the new spelling canonicalizes to the same `LspRoot` and the same URI, so a `:cd` causes
  no close and reopen. Slice 2 tests this.

**Spawn.**

- The process runs with `current_dir(root)`, nvim's `cmd_cwd` default. A relative `PATH` entry is then
  resolved against the root, not against ruse's working directory, when the server itself starts programs.
- `initialize` carries `rootUri` and `workspaceFolders: [{uri, name}]` for the one root, and the client
  declares `workspace.workspaceFolders: true`.
- A `workspace/workspaceFolders` request is answered with that one folder. Today every server request is
  answered `null`, which means "no folder is open".
- No `didChangeWorkspaceFolders` is ever sent, because a server has one root.

**Trust gate unchanged.** A server still needs the session grant on the working directory (D-058), even for a
file under another listed root. #1010 separates these.

### R3. Spawn-failure bookkeeping (slice 2)

- **Missing binary, per kind.** A `Command::spawn` error of kind `NotFound` or `PermissionDenied` marks the
  kind missing for the session (`missing: HashSet<&'static str>`). The binary is the same for every root, so no
  other root retries it. One `lsp.spawn_failed` warning is shown, as today.
- **Failed start, per slot.** Any other spawn error is recorded on the slot (`Slot.failed`), and so is a
  process that exits or fails `initialize` before it answers (#773 reports the crash). That (kind, root) is not
  retried this session until #963. Other roots of the kind still start.
- **Trust clears both.** `:untrust` clears the missing set and the slots, as it clears `lsp_tried` today, so
  `:trust` tries again.

### R4. `:untrust` and supervision

- **`:untrust` stays "stop all" (#2005)** until #1010. Every server rested on the working directory's session
  grant, so every server goes. The slot key makes #1010's per-root revoke a filter: stop the slots whose root
  lies under the revoked root.
- **#963's state lives on the slot, (kind, root), and not on the `ServerId`.** That state is the restart count,
  the backoff deadline, the disabled flag and the crash history. The reasons:
  - **Not on the `ServerId`:** a restart mints a new `ServerId`. A counter on it would reset at every crash, and
    a crash loop would never reach the disable threshold (`stability-and-observability.md` §9: immediate, 1 s,
    5 s, disable on the 5th).
  - **Not per kind:** one root's broken `build.rs` would disable the kind for every healthy root. The missing
    binary is the exception: it is the same for every root, and so it stays per kind (R3).
  - **What a restart does:** it mints a new `ServerId`, registers new lanes, and reopens the slot's documents
    with `didOpen`. RFC-0044's `sent` belongs to the old id and is dropped. Replies, tasks and solicit windows
    of the old id are retired as for a server that ended (#2213).
  - **What #963 designs itself:** dropping and reaping the ended client, and waking on exit (SIGCHLD, kqueue
    `EVFILT_PROC`, pidfd), as noted on #963.
  - **A cost #963 must weigh:** a binary that crashes on every root (a broken install) crash-loops five times
    per root, 5 × N starts, before every slot is disabled. #963 may add a per-kind circuit breaker on top.
  - **Status (slice 3):** the per-component status of `stability-and-observability.md` §11.2 becomes per
    slot.

### R5. Cost and bounds (slice 2)

- **Per-kind cap: 8 live servers.** Today the number of servers is bounded by the seven kinds. Per-root
  servers would be bounded only by the number of projects the user opens files in. Each costs a process, two
  threads, up to 160 MiB of lane bounds and, for rust-analyzer, about 0.5 GiB resident. A cap of 8 per kind
  keeps the total bounded at 56 processes (INV-FAIL-BOUNDED; SCHED-004, whose first per-service budget this
  is).
  - **What counts:** slots of the kind whose process has not ended.
  - **Past the cap:** a new root's file is not served. The buffer gets a one-time notice, like
    `notice_outside_root` (`lsp_coordinator.rs:80`): `language servers: 8 rust-analyzer servers are running
    (one per project root); :checkhealth lists them`. Its LSP commands say the same. Serving the file from
    another root's server would be the bug this RFC fixes.
  - **Not a failure:** the refusal is re-checked on every sync and is not recorded on the slot, so the file is
    served once a slot frees. In slice 2 only `:untrust` frees slots; #963 may free ended ones.
- **Notice at 3.** The first time a kind's third concurrent server starts, the user is told, once a session
  per kind, with the per-root cost named. Two roots are the case #2006 asks for. A third usually means a
  directory of separate projects, where the notice explains the memory.
- **No idle stop.** A server is not stopped when its last document closes, matching nvim, because a restart
  re-indexes. #963 may add idle stop with supervision.
- **Kill-switch:** `RUSE_LSP_ROOT=cwd` maps every file to the slot (kind, working directory): today's
  behaviour, #2006 included. The server process runs in the working directory, as today. There is one slot per
  kind, so the cap and the notice never fire. This follows `RUSE_LSP_SYNC=full` (D-085), and `:checkhealth`
  names it while it is set.

## Reference Invariants

- **INV-TRUST-1:** strengthened. The root never lies above a trusted root holding the file: the innermost one
  for every marker group and the fallback, and the outermost one for the Cargo workspace search if Q6 is
  accepted. No
  server starts without the session grant, and the gate is unchanged. A server per root is what makes #1010's
  per-root revoke able to stop exactly what it revokes.
- **INV-FAIL-BOUNDED:** the per-kind cap keeps the number of processes and lanes bounded. One root's crash
  affects only its slot.
- **INV-SCHED-1:** each process keeps its own two lanes, keyed by `ServerId`.
- **INV-REMOTE-FIRST** (deferred, D-039): `LspRoot` is typed and opaque, and the detector runs over a probe that
  an agent can implement.
- **ID-003** (DR, not an INV): `ServerId` joins the `no_process_ids` scan.

## Failure modes & Recovery

| Failure | Effect | Recovery |
| --- | --- | --- |
| Wrong root detected (a marker the table misses) | The file is served with a project model that may not contain it, as today for every file outside the working directory | The fallback is no worse than today's; a config override of the markers later; `RUSE_LSP_ROOT=cwd` |
| Cargo step cannot decide (a manifest that does not parse, is too large or cannot be read) | Rooted at the crate; rust-analyzer finds the workspace itself; possibly a duplicate server | None needed for correctness; the cost is visible in `:checkhealth` |
| Missing binary | That kind is unavailable for the session, with one warning | Install it and `:untrust`/`:trust`, or restart |
| One root's server fails to start or crashes | That slot stops serving; other roots are unaffected | #963 (restart, backoff, disable); until then, as today |
| Cap reached | The new root is not served; its commands say why | `:untrust` then `:trust` frees the slots in slice 2; #963 may free ended ones; or raise the cap (Q1) |
| Root changes under a buffer | `didClose` on the old server, `didOpen` on the new | Built in |

## Security impact

The change narrows what a server is given:

- **Today:** a file under `~/other` makes the working directory's server load nothing of `~/other` except
  that file.
- **After slice 2:** a server is started *at* `~/other`, or at its project root inside it. That server runs
  `~/other`'s build scripts and proc-macros (rust-analyzer). The user listed `~/other` as trusted (#1933), so
  this is within the grant. The walk never climbs above it.
- **Not prevented:** a server may read outside its root on its own. For example, rust-analyzer rooted at a
  member crate runs `cargo metadata`, which reads the workspace manifest above it. That is today's behaviour
  and outside ruse's control; it is the reason the bound is a trusted root, not the root itself.
- **No new execution:** root detection runs no program and only reads files (`stat`, plus manifests up to
  1 MiB) inside a trusted root.

## Performance impact

- **Memory:** a process per extra root, about 0.5 GiB for rust-analyzer (measured), bounded by the cap. A
  session with one project is unchanged.
- **Main loop:** one walk per buffer on first service, cached. Slice 1 replaces string hashing with `u64`
  hashing on the request paths, which costs no more.
- **Startup of a second root:** a full server start (rust-analyzer: tens of seconds to settle on a real
  project; 39 s here under load for tiny crates, most of it the sysroot).

## Compatibility & Migration

- **No persisted state and no protocol commitment.** `ServerId` is process-local. `rootUri` and
  `workspaceFolders` are standard LSP fields that nvim sends.
- **Behaviour change** (slice 2), only for files outside the working directory or under a nested project
  marker:
  - A different `rootUri`, and a second server.
  - The process working directory becomes the root. Where the root is the working directory, nothing
    changes; it differs only for an extra root or a nested project.
  - A working directory holding several separate projects (say `~/code` with independent crates) gets a
    server per project it opens files in, where today one server rooted at `~/code` serves them all. This is
    the case the notice and the cap (R5) are for.
  - `RUSE_LSP_ROOT=cwd` maps every file to the slot (kind, working directory): today's behaviour, #2006
    included, with the server process in the working directory.
- **Text updates in slice 2:**
  - `spec/PRD.yaml` F-014: "one process per server" becomes "one process per (server, project root)".
  - `docs/design/lsp.md`: the trust-gate paragraph ("every server is started with it as `rootUri`"), and a new
    "Server identity and roots" section.
  - `spec/config-schema.yaml` `workspace.trusted_roots`: its description.
  - `docs/design/health-check.md`: the server rows.
  - `spec/dependencies.yaml:40` DEP-TOML: its `purpose` and `exit_strategy` widen from the config files to
    `Cargo.toml` parsing for the root walk.
- **D-058's text is unchanged.**

## Observability

- **`:checkhealth`** shows one row per server (kind, root, state, documents open), the env and sync rows
  labelled with the root, and the kill-switch row.
- **Logs** add `server_id` and `root` (a `path_id` hash) to every `lsp.*` event.
- **`lsp.root`** (debug) records each detection: the kind, which group matched (or `fallback`), and the root's
  `path_id`.

## Side effects

| Area | Effect |
| --- | --- |
| Trace and replay | None. LSP I/O is outside the determinism boundary (`lsp/mod.rs:4-6`), and `--replay` ignores it. No `ServerId` enters a trace, and the ID-003 scan enforces this |
| Remote (F-017, C-AGENT) | No remote LSP exists. The agent will run the same detector over its probe, and a remote `LspRoot` never equals a local one. `:untrust` must reach the agent (already noted in `lsp.md`) |
| Plugins (RFC-0003, deferred) | A future plugin API names a server by (kind, root), not by `ServerId`, which is process-local. GOV-005 (service sharing) sits on top of slots |
| Design requirements | ID-001 (a new session-scoped id; its scope is declared in its doc comment), ID-003 (scan), SCHED-004 (the cap is the first per-service budget), TRUST-002 (unchanged gate), XPLAT-002 (roots compared by canonical path; Windows not claimed), MULTI-005 (each server keeps its bounded lanes). The `spec/design-requirements.yaml` edits are listed per slice in § Slices |
| Profiles | Identical under the vim and emacs profiles. Roots come from paths, not from the input profile |
| macOS and Linux | `current_dir` and `canonicalize` behave the same on both. On macOS `/private/tmp` vs `/tmp` is handled by canonical paths; a case-variant spelling on a case-insensitive volume canonicalizes as `realpath` returns it, and slice 2 tests what it does. Process spawn is a `rust-macos`-sensitive path, so slice 2 waits for that job. Windows has no CI and is not claimed (R2) |

## Rollback

- **Slice 1** is an internal refactor, reverted with its PR.
- **Slice 2:** at run time, `RUSE_LSP_ROOT=cwd`. In code, reverting the slice-2 PR returns to one slot per kind
  with no data migration, because nothing is persisted.
- **Slice 3** (#963) keeps its own rollback.

## Alternatives

- **(b) `workspaceFolders` on one server per kind:** deferred (§ Options), with its trigger in § Re-evaluation
  conditions.
- **(c) The status quo plus a notice:** rejected.
- **`cargo metadata` or `cargo locate-project` for the Rust root:** rejected (§ Root detection).
- **Outermost trusted root as the bound for every marker:** rejected. A trusted `~` would root markerless files
  at `~/.git`. The Cargo workspace search alone may use it (Q6).
- **Roots compared by `(dev, ino)`:** rejected (R2). It joins different canonical spellings and recreates
  #2313.
- **Hard cap without a notice, or a notice without a cap:** a notice alone leaves the total unbounded, and a
  cap alone surprises the user at the 9th root without warning (Q1).

## Rejected approaches

- **Keying slots by kind alone and passing the root per request.** LSP has no per-request root: `rootUri` is
  fixed at `initialize`.
- **Reusing the client generation as the slot identity.** It changes per process, so supervision state on it
  resets at every restart (R4).

## Trade-offs

- **Memory against correctness and isolation:** about 0.5 GiB per extra rust-analyzer root, which (b) would
  save, in exchange for exact per-root revoke, per-root supervision and nvim parity.
- **A file walk against Cargo:** no program runs and the walk is cheap, but an unreadable manifest falls back
  to the crate directory and may start a duplicate server.
- **A cap:** the total is bounded, and the 9th project of one kind goes unserved.

## Risks

- The marker table misjudges a monorepo layout. TypeScript without a lockfile is the likely one: it falls
  through to `.git` or the bound, which is no worse than today.
- A user with many small projects under one trusted root meets the notice and the cap. That is the trigger to
  revisit (b) for that kind.

## Re-evaluation conditions

- Users hit the cap or the notice, or memory reports name a kind: revisit (b) for kinds that declare
  `workspace.workspaceFolders`, by mapping several slots to one `ServerId`.
- #1010 lands per-root trust: the session-grant prerequisite and "stop all" become per root.
- The config-driven server registry lands: markers and the cap become per-server config, and the kind key
  stops being `&'static str`.
- C-AGENT (remote LSP) lands: add the remote `LspRoot` variant, and run the detector agent-side.
- A marker created mid-session must be honoured without a path change: add a re-detect command, or a watcher
  hook (RFC-0043).

## Slices

| # | Issue | Milestone | Content | Acceptance and tests | Spec and doc updates |
| --- | --- | --- | --- | --- | --- |
| 1 | filed at acceptance | v0.2.14 | R1: `ServerId` (defined in `sched` or an ids module), slots keyed by (kind, working directory), every server key replaced: the client map, `LspDoc` and its uses in `doc_sync.rs`, `close_doc` and the `didClose` gating, `pending`/`solicits`, `ServerEdit`, `env_reports`, `Tasks`, and `LaneKey::Lsp` with its matches in `frame_gather.rs:479` and `listings.rs:231`; display-only lane labels; logs add `server_id` and `root` from the coordinator; today's uncanonicalized working-directory URI kept | **No behaviour change**, including for a symlinked working directory: every existing test passes unmodified except for type changes, and `:checkhealth` output is byte-identical for one root (rows sorted by (kind, root), labelled by kind while a kind has one slot). New tests: a respawn after `:untrust`/`:trust` gets a new `ServerId`, and a reply carrying the old (id, request) is dropped; two instances both numbering requests from 1 do not collide in `pending` or `solicits`; `no_process_ids` scans `ServerId` | `lsp.md` (identity). `spec/design-requirements.yaml`: ID-003 (`ServerId` in the scan's list), ID-001 (`ServerId`'s scope: session, process-local) |
| 2 | #2006 | v0.2.14 | R2, R3, R5: `LspRoot` by canonical path, the detector with its probe (`exists`, `read_small`, `canonicalize`), the per-kind marker table and Cargo step, the library-file rule, per-root spawn with `current_dir`, `workspaceFolders` in `initialize` and the request answered, the (`ServerId`, URI) check on each sync, missing per kind and failed per slot, cap and notice, `RUSE_LSP_ROOT=cwd` | **Detector unit tests on a fake probe:** each kind's groups and their order; the nearest marker within a group; `.git` as a directory and as a file; a marker above the bound ignored; fallback to the bound; a Cargo member gets the workspace root; Cargo's rule: the first non-excluding ancestor wins, `members` unchecked, `exclude` as a path prefix, a literal member overriding `exclude`, an implicit path-dependency member; `package.workspace`; the Cargo search above the innermost root and within an outer trusted root (if Q6 is accepted); a bad or oversized manifest; a library file (registry, toolchain, sysroot, GOMODCACHE, GOROOT) starts no server and goes to the most recently used live slot or none. **Coordinator tests with fake servers:** two trusted roots give two spawns, each `initialize` carrying its own canonical `rootUri` and `workspaceFolders`, with the process working directory at the root; a symlinked root gets the canonical URI (#2313); two files in one root give one spawn; a markerless file under the working directory gets the working directory, as today; a missing binary is not retried for a second root; a failed start in root A does not stop root B; `:untrust` stops both and returns 2; `:saveas` into another root, and within one root, sends `didClose` and then `didOpen`; `:cd` causes no close and reopen; the 9th root is refused with a once-per-buffer notice and served after `:untrust`/`:trust` frees slots; the 3rd root's notice shows once per kind; `RUSE_LSP_ROOT=cwd` gives one server per kind in the working directory. **macOS:** a case-variant path to the same root. **Smoke** (ignored, like `live_lsp_pipeline`): rust-analyzer on a two-member workspace plus a second trusted root | PRD F-014, `lsp.md`, `config-schema.yaml` `workspace.trusted_roots`, `health-check.md`, `spec/dependencies.yaml:40` (DEP-TOML purpose and exit_strategy); D-086 rollout. `spec/design-requirements.yaml`: XPLAT-002 (root comparison by canonical path, Windows not claimed), SCHED-004 (the per-kind cap is the first per-service budget) |
| 3 | #963 | v0.2.14 | R4: restart, backoff and disable on the slot; a new `ServerId` per restart; documents reopened; the ended client reaped; exit wake-up | A crash-looping fake server in root A is disabled after the threshold while root B's server of the same kind keeps serving; the restart count survives restarts; replies from the dead instance are dropped; `:checkhealth` shows each slot's state | `stability-and-observability.md` §9, and §11.2's per-component status becomes per slot; D-040 trigger recorded. `spec/design-requirements.yaml`: the status/supervision rows that §11.2 backs name the slot |

Slices 1 and 2 may land as one PR if the reviewer prefers, but slice 1 alone is a pure refactor and is easier to
review.

## Open questions

1. **Cap and notice.** A cap of 8 servers per kind and a notice at the third? Or no hard cap (nvim parity),
   relying on the notice?
   *Recommendation:* 8 and 3, for INV-FAIL-BOUNDED, given about 0.5 GiB per rust-analyzer, with R5's
   definitions:
   - only slots whose process has not ended count;
   - a refused file gets a once-per-buffer notice, and the refusal is re-checked on every sync;
   - only `:untrust` frees slots in slice 2;
   - the notice at 3 shows once a session per kind.
2. **Kill-switch.** `RUSE_LSP_ROOT=cwd`, following the `RUSE_LSP_SYNC=full` precedent, or none?
   *Recommendation:* an environment variable, per D-085's convention. It maps every file to the slot (kind,
   working directory), which is today's behaviour, #2006 included, with the process in the working directory.
   It stays until a per-server config key replaces it.
3. **`workspaceFolders`.** Send `workspaceFolders: [root]`, declare the capability and answer the request, as
   nvim does, or `rootUri` only?
   *Recommendation:* send `workspaceFolders: [root]`, declare `workspace.workspaceFolders` and answer
   `workspace/workspaceFolders`. Some servers (pyright, gopls) read the folders first, and today's `null`
   reply tells a server that no folder is open.
4. **Process working directory.** Use the root (nvim's default), or keep ruse's working directory?
   *Recommendation:* the root. Servers resolve relative configuration against it. A relative `PATH` entry then
   resolves against the root too.
5. **The session grant.** Does every server still need the working directory's session grant (D-058), even
   for a file under another listed root?
   *Recommendation:* yes, it stays required until #1010 brings per-root trust.
6. **The bound.** Should every marker walk stop at the innermost trusted root holding the file, or should the
   Cargo workspace search climb to the outermost?
   *Recommendation:* the Cargo workspace search may climb to the outermost trusted root holding the file;
   `.git` and the fallback stop at the innermost. Every directory the search climbs through is trusted, so
   INV-TRUST-1 holds. Example: with `RUSE_TRUSTED_WORKSPACES=~/code` and the working directory at
   `~/code/proj/crates/a`, the crate gets `~/code/proj` as its root, and its sibling member shares that server. With
   the innermost bound, each member would get its own rust-analyzer, each loading the whole workspace.

## Changes since review

### Revision 2 (independent review: NOT READY, 12 required changes)

The review found the design sound and asked for these changes to the text:

1. **The kill-switch is defined once:** it maps every file to (kind, working directory), and the process runs
   there.
2. **Library files** (toolchain and package caches) never spawn a root.
3. **The Cargo step follows Cargo's actual rule:** first non-excluding ancestor, `exclude` as a path prefix,
   a literal member overriding it, implicit members. No glob matching remains.
4. **The DEP-TOML amendment** is listed for slice 2.
5. **Roots compare by canonical path;** `(dev, ino)` is dropped (#2313). Slice 1 keeps today's URI, and Windows
   is not claimed.
6. **Q6** now presents the outermost bound for the Cargo search, and recommends it.
7. **The (`ServerId`, URI) check on each sync is new work.** `:saveas` within a root is fixed, `:cd` causes no
   churn, and "working directory" is defined.
8. **The cap's semantics are defined.**
9. **Slice 1's byte-identical `:checkhealth`** is defined, and the missed sites are listed.
10. **The DR edits** are listed per slice.
11. **The probe** uses `exists` and `canonicalize`.
12. **nvim is cited at the pinned v0.12.7.**

Nits taken: the generation's other uses, `server_id` logged from the coordinator, display-only lane labels,
`ServerId` defined in `sched`, the `cargo` cost marked as inferred, the sync counters on `LspClient`, relative
`PATH` entries, #963's 5 × N crash-loop cost, and a recommendation on every open question.

## D-record draft

See D-086 in `spec/DECISIONS.md`; it is open until accepted.

## Appendix: the probe

The driver is `ra_rss.py`, kept outside the repository. It starts each server with `CARGO_TARGET_DIR` set to a
scratch directory. It sends `initialize` (with `window.workDoneProgress`, and `workspaceFolders` for b_both),
then `initialized` and `didOpen` for the listed files, and answers every server request with `null`. It counts
`$/progress` begin and end events, and treats a server as settled after all tokens have ended and 5 s have
passed without a message. It then samples `ps -o rss` three times and sends `shutdown` and `exit`, killing any
server still running after 5 s. The crates are one-line libraries, `ws` (`[workspace] members = ["m1", "m2"]`)
and `solo`.
