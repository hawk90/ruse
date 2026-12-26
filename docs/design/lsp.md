---
doc: lsp
project: ruse
title: "Built-in LSP (F-014) — design"
summary: >
  Design of the built-in LSP client (F-014): the client and normalized model (CAP-LSP-COORD), the codec
  (CAP-LSP-CODEC), and the landed and planned slices.
audience: [maintainers, contributors, llm-agents]
status: draft
---

# Built-in LSP (F-014) — design

Status: **slices 1–7 landed** (local diagnostics + hover/goto + format + rename + completion + references + code-actions, cross-platform; orchestration in `app/lsp_coordinator.rs`). Owner capabilities:
`CAP-LSP-COORD` (client + normalized model), `CAP-LSP-CODEC` (`DEP-SERDE`); `DEP-LSP-SERVER`. Spec:
`spec/PRD.yaml` F-014.

## Why

`ruse` had tree-sitter highlighting but no language intelligence. F-014 wants a Language Service host that
manages LSP processes and **normalizes their results into one model the UI reads instead of raw protocol**.
Slice 1 delivers local **diagnostics**: spawn a server for the focused file, handshake, keep it in sync, and
render the errors/warnings it reports. It reuses the async seam the terminal work built (child process +
reader thread + `mpsc` + the gated `event::poll` loop) — but over stdio **pipes**, so it is cross-platform.

## The layers (`apps/tui/src/lsp/`)

```
 std::process (pipes)     reader thread              session (main loop)
 ┌───────────────┐  stdout ┌──────────────┐  Value   ┌──────────────────────────────┐
 │ rust-analyzer │────────▶│ codec: frame │──lane───▶│ LspClient.poll(): handshake, │
 │  (child)      │◀──stdin─│  + parse     │          │  reply to server requests,   │
 └───────────────┘   LspClient.send        │         │  collect publishDiagnostics  │
                                                       └───────────┬──────────────────┘
                                          protocol::to_diags(bytes) │  (UTF-16 → byte)
                                                       ┌───────────▼──────────────────┐
                                                       │ model: Diag (byte range) —    │
                                                       │  the ONLY thing the UI reads  │
                                                       └───────────────────────────────┘
```

- **`codec.rs`** — JSON-RPC framing (`Content-Length` + body); `spawn_reader` parses frames off the server's
  stdout on a thread (mirrors `pty::spawn_reader`) into the server's scheduler lane, counted by
  `Content-Length` against its 128 MiB bound (RFC-0038 B4); `write_message` frames outgoing. A server's `Content-Length` is bounded (`MAX_FRAME_BYTES`, 64 MiB — LSP
  has no protocol cap and the 4 MiB remote budget is too small for real completion/diagnostic replies): an
  over-limit body is drained without allocating and skipped, so the stream stays in sync; a body that is not
  JSON is skipped too and logged as `lsp.frame_unparsed` (its length and how many so far, at the 1st, 2nd,
  4th, 8th … per server, never the body, #2367). `read_headers`
  (shared with `remote/protocol.rs`) matches header names case-insensitively; a missing or unparsable
  `Content-Length` is an `InvalidData` framing error — the body's end is unknown, so the reader thread stops
  rather than misreading later frames (#1929) and marks its end malformed (`ReaderEnd`): the server sent a
  malformed message, a crash with its own cause (below, #2367).
- **`protocol.rs`** — the minimal serde types we consume/produce; `to_diags(bytes, params)` converts an LSP
  `publishDiagnostics` into normalized byte-range diagnostics. Raw protocol never leaves `lsp/` (#1015): the
  request params the coordinator sends are built here (`*_params`, `execute_command_params`,
  `apply_edit_result`) and the replies it holds are parsed here (`parse_*`); what crosses `lsp/` unread (a
  request's params, a reply's result, a server request's id, a completion item's original JSON sent back to
  resolve, a code action's command arguments) is an `Opaque`, and an error reply is a typed `RpcError`. The
  type boundary is held by visibility: `Opaque`'s field is `pub(in crate::lsp)`, and so is every `lsp/`
  function that takes or returns a raw `Value` (the `lsp_dispatch` bench's two hidden entry points and the
  fuzz harness's `codec::read_frame` excepted). `apps/tui/tests/guards/lsp_boundary.rs` is a name-based gate on
  top: it fails when production code outside `lsp/` names `serde_json` (the remote agent's three files and
  the trust store, which are not LSP, excepted file by file).
- **`client.rs`** — `LspClient`: one server process; `spawn` (→ `None` if the binary is missing; the coordinator
  reports it once, `lsp.spawn_failed`, #773); the `initialize`→`initialized`→`didOpen` handshake (notifications before ready are
  queued); `take_one()` takes one message off the reader's lane (one scheduler slice) and `poll()` all of
  them (the kill-switch), each via the pure `classify`, **replying to server→client requests** so the
  server never blocks, and returns diagnostics; `did_open`/`did_change`; stopping is `ServerStop` (RFC-0050,
  D-092), a state machine that never sleeps. Its protocol half runs on the caller: `shutdown` to an
  initialized server, its reply awaited up to `SHUTDOWN_GRACE` (500 ms), then `exit`, written and the stdin
  closed (awaited up to the writer's `FLUSH_GRACE`, 100 ms, so the exit grace starts with `exit` in the pipe).
  Its process half is handed at `begin` to the reaper thread (`reap::end_server`, an absolute schedule; see
  `process.rs`). Last comes a join of the reader thread bounded to 100 ms (detached after that). Inside the
  session the coordinator steps each stop as a record without blocking (*Stopping a server inside the
  session*, below); the quit (`finish_all`) and the `Drop` of a client not stopped yet drive the same machine
  blocking. Servers stopped together (quit, `:untrust`, one `:lsp stop` of several) share each bound, so N
  servers cost one, not N (#1016). A debug build reads `RUSE_DEBUG_SHUTDOWN_GRACE_MS` in place of the
  shutdown grace, so an end-to-end test holds the stop on its server's reply (#2421). At quit the stop runs after the terminal is restored (`event_loop::teardown`, #2421),
  so its wait is not spent on a frozen editor screen. nvim 0.13 does not wait at quit (`exit_timeout` defaults to `false`) and leaves a
  detached server to end on its own; ruse ends the group before it exits (#1923), so it waits up front,
  bounded. Deviations: a server not yet initialized gets `exit` alone (nvim kills it at once), and `exit`
  also follows an error reply or the bound (nvim kills without it). It reads the server's `textDocumentSync`
  kind from the `initialize` result (the number form or the object form's `change`; `None` or nothing
  announced keeps full text, RFC-0044 Q1).
  Pending notifications coalesce: a held full-text `didChange` takes a later change for the same document in
  place, so a server that never answers `initialize` holds one copy per document (#1930); the coordinator
  sends no `didChange` before then (RFC-0044 2b-ii), except ahead of a request. A request made before
  `initialize` is answered is held too, in order, and sent once it is (#2366: the protocol allows none
  before the `initialize` result); a held change takes a later one in place only when no request is held
  after it, and a held request that is cancelled is dropped without a `$/cancelRequest` (the held changes
  it kept apart then merge, the newest kept, so the held texts stay in version order). nvim instead skips
  a client that is not initialized (`get_clients` lists only initialized ones), so the request fails with
  "not supported"; ruse answers it once the server is up.
- **`sync.rs`** — incremental sync (RFC-0044, D-085): the server's *view* of a buffer (without the final `\n`
  when `'endofline'` is off), the span between the last-sent view and the new one (4 KiB-chunk common prefix
  and suffix, snapped in both views to unit boundaries, never splitting a `\r\n`, and whole lines where a
  touched line holds an ill-formed subpart), its UTF-16 positions from the old snapshot's line index, the
  lone-`\r` checks, and the debug self-check that replays each ranged change as a server would.
- **`writer.rs`** — the outgoing side (#1930): every message is framed and queued for one writer thread per
  server, so the editor never blocks on a server that stops reading its stdin. The queue is bounded
  (`WRITE_QUEUE_BYTES`, 32 MiB; an empty queue takes one message of any size). A document's whole text
  (`didOpen`, a full `didChange`) is queued as a *deferred* item holding the snapshot and serialized by the
  writer thread at pop, which also scans it for a lone `\r`. Ranged `didChange` frames of one open generation
  (from a `didOpen` to its `didClose`) queue in order up to `min(text bytes, 1 MiB)`; the change past that cap
  removes them and queues one deferred full text, which later changes replace in place (RFC-0044 § 2c). A
  queued `didClose` drops its generation's `didChange` items; a queued `didOpen` is never replaced. A queued
  request also ends every document's generation (#2318): a later change, such as a heal's full text, never
  replaces or removes a change queued before it, so the server answers it against that text. A deferred
  item counts 0 against the bound while it backs the document's last-sent text, and its text once that is
  dropped (an orphan). A refused message marks the client degraded
  (logged once as `degrade` `component=lsp reason=write_queue_full`) and nothing more is sent to that server
  for the session: `LspClient::request` returns `None` (no pending entry, no task, #2248), and the requests
  already in flight are failed on the next pass as an error reply would fail them (a request the user made
  reports `… failed: language server stopped reading its input`, #2213, #773). Stopping only queues `shutdown`/`exit` and closes the queue (the
  thread closes the server's stdin once they are written); ending the server fails any write still blocked;
  the writer thread is never joined. It also stops at its next wake once its egress lane is cancelled
  (`close_lsp`, #2361), after writing what is already queued (a server whose stdout reached EOF may still
  read it), and refuses later messages; a client is stopped before its lanes close.
- **`process.rs`** — the server's process group (#1923). On Unix each server leads its own group
  (`process_group(0)`), so a wrapper script's real server and helpers that inherit its stdout are signalled
  with it. Teardown is the reaper thread's `reap::end_server` job (RFC-0050), on a schedule fixed when the stop
  begins, so no blocking step of the loop keeps a server alive: until the stop's watch ends (its shutdown,
  flush and exit graces; cut short once `exit` is written) it watches for the leader's exit without a
  signal, and at that exit sends `SIGKILL` to the group (so no helper survives) and reaps the leader;
  otherwise `SIGTERM` to the group, 100 ms (`TERM_GRACE`), `SIGKILL`, and the reap within `reap::KILL_GRACE`
  (2 s), else the zombie leaks. The job alone signals and reaps the pid; it takes the pid out of the registry
  just before the reap, and its end wakes the loop through a pump no lane owns. `check_exit` notices the
  server's exit without reaping it, so the group id stays ours until teardown, and never looks at a pid once
  its stop began. The rule for suspend (#988):
  servers are not in the editor's foreground job any more, so `signals::stop_process_group` sends `SIGTSTP` to
  every live server group before stopping its own group and `SIGCONT` once continued; they stop and continue
  with the editor as nvim's servers (which share its group) do. When the signal watchdog ends a stuck
  process, the server groups get `SIGHUP`. Off Unix the server is killed and waited for directly.
- **`model.rs`** — the UI-facing `Diag { start, end, severity, message }` and `lsp_pos_to_byte` (LSP positions
  are UTF-16 line/character — an emoji is 2 units; this walks a line's UTF-16 units to a byte offset).
- **`mod.rs`** — `server_for_ext` maps an extension to `(server key, launch Command, languageId)`, one
  process per server key (rust→rust-analyzer, py→pyright, ts/js→typescript-language-server, go→gopls,
  c/cpp/h→clangd, lua→lua-language-server; ts+js share one key, c+cpp share `clangd`). A missing binary is
  reported once a session and nothing else happens (#773). This hard-coded map is the seam a config-driven `language-servers` registry replaces later.
  `path_to_uri` / `uri_to_path` convert between paths and RFC 3986 `file://` URIs (percent-encoded via
  `DEP-PERCENT-ENCODING`; spaces, `%`, `#`, non-ASCII round-trip). Every server-supplied URI is decoded
  through `uri_to_path`, and diagnostics match a buffer open to a server by decoded path, not URI string.
  `uri_to_path` accepts only a local file (#1936): the `file` scheme, an empty or exactly `localhost`
  authority, then an absolute path. Any other URI is rejected: a goto or references jump to it reports
  "not a local file", the references picker leaves it out, and a rename, code action or server
  `workspace/applyEdit` that names such a file is declined whole and says so on the status line (`applyEdit`
  replies `applied: false` with `failedChange`; § Text-only edits apply whole, #2418).

## Client capabilities (#1014)

`initialize` advertises exactly what the client handles, per LSP 3.17 `ClientCapabilities`
(`protocol::client_capabilities`). Servers gate features on these: without `codeActionLiteralSupport`
rust-analyzer offers no code actions, and without `snippetSupport` no snippet items. Over-claiming is as
wrong as under-claiming: the server then sends shapes the client drops. nvim's
`vim.lsp.protocol.make_client_capabilities()` is the reference for the shape, not for the values. The
JSON is pinned by `client_capabilities_are_pinned` (`lsp/protocol.rs`); a feature PR that starts handling
a capability flips it in the code, this table and the pin together.

| Capability | Sent | Grounded in |
|---|---|---|
| `general.positionEncodings` | `["utf-16"]` | positions are UTF-16 everywhere (`sync::lsp_pos`, `model::LineStarts::lsp_pos_to_byte`); the reply's `positionEncoding` is not read |
| `workspace.applyEdit` | `true` | `client::classify` surfaces it; `deferred.rs` applies it when it answers a command the user ran (#1937) |
| `workspace.workspaceEdit.documentChanges` | `true` | `protocol::parse_workspace_edit` reads the versioned form; `workspace_edit.rs` checks the version (#1927) |
| `workspace.workspaceEdit.resourceOperations` | absent | ruse does not create, rename or delete files yet ([RFC-0048](../rfc/accepted/RFC-0048-lsp-resource-operations.md) slice 1): `parse_workspace_edit` keeps such an entry in order (`Change`), `resource_ops.rs` plans the edit whole (R3), and the edit is declined whole: the user is warned (`lsp.edit_refused`) with the change that failed a check, or the operations it names when none did, and a server `applyEdit` is replied `applied: false` with a `failureReason` (and `failedChange` when a check failed). Each kind is added by the slice that applies it (R7) |
| `workspace.workspaceEdit.failureHandling` | `"textOnlyTransactional"` | an edit with text only is checked whole, then applied whole or declined whole (`workspace_edit::check_workspace_edit`, then `apply_checked`, #2418, D-093); one with resource operations is checked whole, then runs in order and stops at the first failure with no rollback (RFC-0048 R4), the `abort` half. A declined edit replies `failedChange` with the index the server sent |
| `workspace.executeCommand` | `{}` (static) | `ex_requests.rs` sends it for a command-bearing code action |
| `workspace.workspaceFolders` | `true` (absent under `RUSE_LSP_ROOT=cwd`) | `client::take_one` answers `workspace/workspaceFolders` with the client's folder list; `LspClient::add_folder` sends `didChangeWorkspaceFolders` adds (RFC-0045, § Workspace folders) |
| `workspace.configuration`, `workDoneProgress`, `showMessage` | absent | `client::classify` answers other server requests with `null`, which is not a configuration result |
| `textDocument.synchronization` | `willSave`, `willSaveWaitUntil`, `didSave`: `false` | only `didOpen`/`didChange`/`didClose` are sent (`client.rs`, `writer.rs`); ranged `didChange` follows the server's `textDocumentSync` (`sync::SyncKind`, RFC-0044) |
| `textDocument.publishDiagnostics` | `relatedInformation: false` | `protocol::Converted` keeps range, severity and message; tags, `versionSupport`, `codeDescription`, `data` are not read |
| `completion.completionItem.snippetSupport` | `true` | `snippet::expand` renders a 3.17 snippet body (#785); `<Tab>`/`<S-Tab>` move over its tabstops (`app/snippet_session.rs`, #1017) |
| `completion.completionItem.resolveSupport.properties` | `documentation`, `additionalTextEdits` | only what may arrive late: resolve is lazy (sent on selection), and an accept waits a bounded time for the selected item's resolve in flight (#1018, § Completion docs, triggers and accept-time resolve), so a server (rust-analyzer's flyimport) may hold an item's auto-import back for resolve. `detail` would leave the pum's type column empty until resolved. `apply_resolve` merges all three when a server sends them anyway (`completion_resolve_support_matches_apply_resolve`); a resolved `command` is not run |
| `completion.completionItem.documentationFormat` | `["plaintext"]` | documentation is kept as text (`documentation_text`) and shown as is in the docs panel beside the pum (#1018), not rendered as Markdown |
| `completion.contextSupport` | `true` | `completion_params` sends `context`: `triggerKind` 2 with the `triggerCharacter` for a typed trigger character, else 1 (#1018) |
| `completion` `insertReplaceSupport`, `completionList.itemDefaults`, `labelDetailsSupport` | absent | the accept path replaces the typed identifier, not the item's range; item defaults are not merged |
| `hover.contentFormat` | `["plaintext"]` | the hover panel shows the text as is (`protocol::parse_hover`) |
| `definition.linkSupport` | `true` | `protocol::parse_location` reads `LocationLink` (`targetUri`, `targetSelectionRange`) |
| `references`, `formatting` | `{}` (static) | `ex_requests.rs` |
| `rename.prepareSupport` | `false` | no `textDocument/prepareRename` is sent |
| `codeAction.codeActionLiteralSupport` | every 3.17 base kind | `protocol::parse_code_actions` takes a literal of any kind with an inline edit and/or a command |
| `codeAction` `resolveSupport`, `dataSupport`, `disabledSupport`, `isPreferredSupport` | absent | no `codeAction/resolve` is sent; a disabled action would be offered as live |

Every `dynamicRegistration` is `false`: a `client/registerCapability` request gets the `null` reply.

Without `resourceOperations`, rust-analyzer fails a `codeAction` request whose answer needs a file
operation (for example "Create module" on an unresolved `mod m;`) with JSON-RPC error -32803
(`RequestFailed`); ruse shows it as a failed request (`code actions failed: …`, `lsp.request_failed`,
#773) rather than an empty list.

## Workspace trust gate (D-058)

Language servers execute workspace code (rust-analyzer runs `build.rs` + proc-macros), so the coordinator
spawns **nothing** until the workspace (the working directory) is trusted — INV-TRUST-1. Trust is user-owned:
`RUSE_TRUSTED_WORKSPACES` (an OS path list of absolute roots — the runtime stand-in for the user-scope
`workspace.trusted_roots` key; `apps/tui/src/config/trust.rs`) decides at startup, and `:trust` grants it for the
session. Untrusted: focusing a code buffer shows a one-time status notice, LSP commands (`:fmt`, `:rename`,
…) report the untrusted state, and no `spawn`/`didOpen` happens. The spawn itself needs the decision as a
value (#2477): `child::Spec::spawn_workspace` takes a `trust::Trusted`, which only `trust.rs` builds, at the
startup decision and at `:trust` (clippy bans its constructors elsewhere); the coordinator holds the one
token, and `:untrust` drops it.

Trust follows the file, not only the session (#1933). Trusting the working directory does not trust a file
elsewhere: many servers load the project configuration found next to the file they are given. So before a
buffer is handed to a server (spawn, `didOpen`, `didChange`), its canonical path must lie inside a trusted
root — the working directory, or one of the user's `workspace.trusted_roots` / `RUSE_TRUSTED_WORKSPACES`
roots (`trust::file_in_roots`; a file not created yet is placed by its parent directory, and a symbolic link
that cannot be resolved is in no root). The working
directory must still be trusted as well, since every server is started with it as `rootUri`. A project root
announced as a workspace folder (§ Workspace folders) is found by a walk that never looks above the innermost
trusted root holding the file, so no folder lies outside what the user trusted. A file outside
every trusted root gets a one-time "file outside the trusted workspace" notice per buffer, LSP commands on it
say the same, and no server sees it until its root is listed. The check is cached per buffer and path and
cleared when the trust decision changes. `:trust` still trusts the working directory only; trusting another
root from inside the session is the per-root trust of #1010.

Library files are the one exception (RFC-0045 R3, D-086 Q1, #2329). A goto into a dependency opens its
source; a file under a library location of its own kind goes to that kind's **running** server only:

| Kind | Library locations |
| --- | --- |
| rust-analyzer | `$CARGO_HOME/registry`, `$CARGO_HOME/git` (`CARGO_HOME` default `~/.cargo`); `$RUSTUP_HOME/toolchains` (`RUSTUP_HOME` default `~/.rustup`), which holds the sysroot sources |
| gopls | `$GOMODCACHE` (default `$GOPATH/pkg/mod` with `GOPATH`'s first entry, `GOPATH` default `~/go`); `$GOROOT` when set |

The locations are read from ruse's own environment at startup (`lsp/libraries.rs`); no program is run (no
`cargo`, `rustup` or `go env`). An empty variable counts as unset, a relative one or a location that does not
exist is none, and each is canonicalized once. From them come two sets, both canonical:

- **The routing set**: the locations minus those that hold the working directory or a trusted root, each
  dropped whole (so `GOROOT=/` routes nothing). A file whose own canonical path has a routing location of its
  own kind as a prefix is a library file: `..` out of a location, a symbolic link from inside one to
  elsewhere and a dangling link match nothing, and a `.c` file in a crate is not rust-analyzer's.
- **The protected set**: every location of any kind, minus only the subtrees of the working directory and
  the trusted roots that lie inside one (the user's own project inside a cache: a Go contributor in
  `$GOROOT/src`, a trusted crate in the registry). A trusted root that holds a cache (a trusted `~`) carves
  nothing out of it. A working directory or trusted root *equal to* a location carves out that whole cache:
  every file in it is Root, so servers start there, folders are added and server edits apply.

A library file is not walked, adds no folder and starts no server (a crash restart included: a library
document is reopened to a restarted server, but never restarts one); with no server of its kind running it is
not served, and an LSP command on it says so. The session grant is still required. A file in the protected set
that is not a library file (another crate of a registry whose location holds the working directory, a `.c`
file in a crate) is outside the trusted workspace even under a trusted root that holds it: no server start,
no walk, no folder add. So a trusted `~` does not make a dependency start a server or add its crate as a
folder, and a carved-out project keeps the trusted-root rule. A server edit (`workspace/applyEdit`, rename,
code action) never touches a file in the protected set: such an entry declines the edit whole, its file never
opened (`EditScope`, `Cause::Protected`, #2418). `RUSE_LSP_ROOT=cwd` turns the routing off (a library file is refused as
before); the protected placement and the edit rule stay on under it, as they only refuse.

- `:lsp restart` with only library documents open retires the server and starts none; the kind waits, due,
  for a project file.
- A buffer's place is cached by its path: a library file later replaced by a symbolic link to elsewhere is not
  re-checked until the buffer's path or the trust decision changes. Accepted: the trusted-root check caches
  the same way, and the swap needs write access to the user's own cache.
- gopls routing mirrors nvim-lspconfig's `gopls.lua` (the module cache and GOROOT reuse the running client)
  but is not measured against a real gopls; only rust-analyzer's case C was.

Revoking trust stops the servers (#2005). `:untrust` takes back the session grant and shuts down every running
server: each was started with the working directory as `rootUri`, so each lost its trust with it. The clients
are cut off in the command's own pass and stopped together in one stop record (RFC-0050): from then on
the editor sends them nothing of its own but `shutdown` and `exit`, and what they send is taken by the
record (a `workspace/applyEdit` declined, `applied: false`; other requests answered `null`, or the folder
list for `workspace/workspaceFolders`; notifications and other replies dropped), never applied or shown. Their scheduler
lanes close once the stop is done. Their requests in flight are dropped and their tasks cancelled, and what
the coordinator kept for them goes: the documents opened to them, their diagnostics, the completion pum, the
listed code actions, the replies not yet applied (goto, format, rename, references), stashed server
`workspace/applyEdit`s and their `:checkhealth` environment reports. The status says how many servers are
stopping (`…; 1 language server stopping`).
From then on no request reaches a server: `K`, `<C-]>`, `<C-x><C-o>`, `:fmt`, `:rename`, `:references` and
`:codeaction` each show the untrusted notice and send nothing (`focused_server` is `None` while untrusted),
and a code action picked from a list made before `:untrust` is refused whole, its edit as well as its
command. `K` and `<C-]>` otherwise fall through when a buffer has no
server; under the trust gate (an untrusted workspace, or a file outside the trusted roots) they are taken and
say why. `:trust` starts the servers again on the next focus of a code buffer, each with a fresh `didOpen`.

Shutting down was chosen over gating each request. A language server runs workspace code on its own, without
being asked (rust-analyzer re-runs `build.rs` and proc-macros when files change), so refusing requests would
leave that code running under a revoked grant; stopping the server is the only state equal to never having
trusted the workspace, the reading of INV-TRUST-1 adopted here. With no client left, a request path added
later has no server to reach, whether or not it checks the gate. The cost is that the servers' state
(indexes, caches) is lost and rebuilt on `:trust`; trust changes are rare and user-initiated. The teardown
does not block the loop (RFC-0050), and every server stopped shares each bound (#1016): the shutdown grace
(500 ms, spent only while a server has not answered `shutdown`), the flush grace (100 ms, spent only while a
server's stdin is full), then the exit and `SIGTERM` graces (100 ms each). The process half runs on the
reaper's own clock, so a server that ignores both `shutdown` and `exit` is gone within about 0.8 s of wall
time (0.7 s if it exits on `exit`; 2.8 s if `SIGKILL`'s delivery stalls) whatever the loop does next (a
`:untrust | !make`); one that answers is gone within its reply time plus at most about 300 ms. A `:trust`
during the stop starts each kind only once its old server is gone. A remote language server (F-017, through the agent) will need the revocation carried to
the agent, which must stop the servers it started for the root.

This gate is root-bound. The workspace *config* layer is additionally content-bound (D-062): the user-side
trust record also holds a hash of the workspace's `.ruse/` contents, and if they change after the grant the
workspace config is stale and not loaded until the user re-confirms
([config-model](config-model.md#workspace-trust--user-owned-and-content-bound-d-058-d-062)).

## Workspace folders (RFC-0045, D-086)

One process serves each server kind, as before; what changed is what it is told about the workspace
(slice 1, #2006).

- **`initialize`** sends `rootUri` from the **canonical** working directory (`LspCoordinator.cwd`, fixed at
  startup; `:cd` does not move it), the form document URIs take (#2313: with a symbolically linked working
  directory rust-analyzer published nothing; a file that does not exist yet keeps its path, made absolute
  against the working directory, so `./x.rs` is never `file://./x.rs`, #2323). It declares `workspace.workspaceFolders` and sends the working
  directory as the first folder; for a kind with adds, the project root of the file that starts the server
  follows when it differs (and, for pyright, lua-language-server and gopls, lies outside the working
  directory), as nvim sends the root in `initialize`. The server process runs in `LspCoordinator.cwd`, not
  wherever `:cd` went.
- **The folder list lives on `LspClient`**: deduplicated and compared by canonical path, appended to and,
  for rust-analyzer, never removed during the session (for the other kinds with adds, an ancestor add
  absorbs the folders below it; see below). `take_one` answers `workspace/workspaceFolders` with it
  (LSP 3.17: `null` means a single file, `[]` a workspace without folders). The client keeps whether the
  server declared `workspace.workspaceFolders.supported` and `changeNotifications` (`true` or a
  registration id) in its `initialize` result; a later dynamic registration is not honoured.
- **Adds, per kind, each enabled by a probe of its failing case** (`roots::adds_folders`): rust-analyzer,
  pyright, lua-language-server and gopls. typescript-language-server declares no folder support and finds
  `tsconfig.json` by walking up from the file, so a project under another trusted root works without an add;
  clangd declares none and finds `compile_commands.json` the same way (#2363). When a
  buffer is handed to the server, the walk finds its project root; when no announced folder
  equals it and the server takes folder changes, `workspace/didChangeWorkspaceFolders` adds it before the
  buffer's `didOpen`. Before `initialize` is answered the add is held as its own `Held::Folder` item ahead of
  the `didOpen`, kept by a `didClose` of another document, and sent in order once the server's support is
  known (dropped when it has none). For rust-analyzer the adding rule is "no folder equals it", not "outside
  every folder": the failing case's crate lies inside the working directory's folder. For pyright,
  lua-language-server and gopls it is "no folder announced or held holds it" (`roots::adds_nested`, D-086's
  amendment): a project under another trusted root, outside every folder, had its imports (pyright),
  `require`s (lua-language-server) and module (gopls) resolved only with the add in #2363's probe. pyright
  and lua-language-server serve a file in the innermost folder holding it, so an add for a nested marker
  (`scripts/requirements.txt`, `sub/.stylua.toml`) cut the file off from its repository's configuration and
  imports; gopls serves a nested module without an add. So that the list never nests whatever the order
  files are opened in, an add for these kinds that is an ancestor of announced folders removes them in the
  same `didChangeWorkspaceFolders` (`removed`); before `initialize` it takes the place of the first
  descendant add still held (so it still precedes that add's `didOpen`) and drops the others; the working
  directory's folder is never removed. pyright then clears the moved file's diagnostics until its next
  `didChange` (#2363's probe), so each document open to the server under a removed folder is sent again
  whole, at its next version, in the pass that removed it (#2434; reason `folders`): the text the server
  holds, so nothing changes but the version, and pyright publishes again. A copy another buffer displaced
  (#2323) is skipped, and so is an unfocused document with edits not yet sent and no last-sent text: its
  owed change goes at its next sync and republishes the diagnostics then. Each add logs `lsp.folder_added` (debug: the server, the marker group, the
  root as a `path_id`).
- **The walk** (`lsp/roots.rs`) runs over a probe of three operations (`exists`, `read_small`,
  `canonicalize`), so a test fakes the tree and a remote agent can run it where the files are. It starts at
  the file's directory and never looks above the innermost trusted root holding the file (the working
  directory or a `workspace.trusted_roots` root); with no marker the root is that bound. Marker groups are
  ordered per kind (nvim-lspconfig's lists); within a group the nearest directory wins and the first group
  with a hit decides. rust-analyzer's first group is the Cargo step, which follows Cargo's rule with no
  `cargo` process: the nearest `Cargo.toml` is the crate; its own `[workspace]` makes it the root; a
  `package.workspace` path names the root when it lies within the bound and has `[workspace]`; otherwise the
  first ancestor `[workspace]` up to the bound whose `exclude` does not cover the crate. As in Cargo's
  `is_excluded`, `exclude` and `members` entries are path prefixes, not globs: a `members` entry the crate
  lies under overrides `exclude` (the RFC's "literal member naming the crate" is its exact case), and
  `members` is not checked otherwise. A manifest that cannot be read (only a regular file is opened, never
  blocking on a FIFO), is over 1 MiB, does not parse (DEP-TOML) or resolves outside the bound gives the
  crate directory; a `package.workspace` path is checked against the bound before it is resolved. The
  result is cached per buffer and path beside the file-trust check and cleared with it.
- **A document whose file changes** (`:saveas`): each sync first checks the buffer's open document, before
  any other gate. It stays open only while the session is trusted, the file's kind is still the server's,
  the file lies inside a trusted root (or a library location of its kind) and its canonical URI is the one
  sent (made again only when the
  buffer's path changed). Otherwise `didClose` goes for the old URI and its diagnostics are dropped; the
  normal open path then walks the new path and `didOpen`s it where it qualifies (another kind's server for
  `.rs` → `.py`; nothing for a `.txt` or a file outside the trusted roots). `focused_server` also routes a
  request only for a buffer whose current file was found inside a trusted root and is open to its kind's
  server, so a request never names a URI the buffer left. `:cd` rewrites a buffer's path but not its
  canonical URI, so it sends nothing.
- **`:untrust`** stops every server and its list goes with it; after `:trust` the new server starts from the
  working directory and folders are added again as buffers are handed over.
- **Kill-switch `RUSE_LSP_ROOT=cwd`** (read at startup) returns to the behaviour before RFC-0045 except four
  things that stay: the canonical `rootUri`, the close and reopen of a document whose URI changed, the
  server process in `LspCoordinator.cwd`, and the protected library set (a file there is never given to a
  server, even under a trusted root, and no server edit touches it; § Workspace trust gate). No folder
  capability is declared, no `workspaceFolders` are sent, no folder is added, no library file is routed, and
  `workspace/workspaceFolders` is answered `null`. `:checkhealth` names it (WARN) while it is set.

This diverges from nvim on purpose: nvim-lspconfig starts a client per `root_dir`, and nvim adds folders only
on an explicit `add_workspace_folder`. ruse adds them automatically to one server, which saves a process
(about 0.5 GiB for rust-analyzer, measured) and indexing shared dependencies twice. Library files (Cargo,
rustup and Go caches) go to the running server without a folder (§ Workspace trust gate, slice 2, #2329), as
lspconfig's `rust_analyzer` and `gopls` reuse the running client for them and never start one.

The smoke check of slice 1 against a real rust-analyzer is manual (the unit and coordinator tests use
recording `sh` servers): case A (a crate two levels below the working directory, no `Cargo.toml` above it)
gets diagnostics, hover and definition; case A0 (one level below), whose needless add must cause no
workspace reload and no diagnostics flicker.

## Server environment (D-077)

A server inherits the editor's whole environment by default, as in nvim and every surveyed editor
([RFC-0035](../rfc/accepted/RFC-0035-child-process-environment.md)). `LspClient::spawn_with` builds it
through `child::Spec::spawn_workspace` (`child::env::apply_workspace`) under the user's policy:

- `lsp.env.drop` (default `[]`): name patterns the server does not inherit. `lsp.env.pass` (default `[]`):
  names kept even when a drop pattern matches. `PATH` is always kept. `*` matches any run; matching ignores
  ASCII case. Both keys are user/machine only (security-locked), `replace`, and read at startup.
- At spawn ruse reports, by name only, the received variables that look like credentials
  (`child::env::REPORT_SET`, 12 suffix/infix patterns) and the names `drop` held back. `:checkhealth` lists
  them per server (`WARN` while the user has not set either key); the `lsp.env` log event carries the two
  counts only.
- The first server in a session that receives such names shows one status notice (counts, no names).
  Setting either key in the user or machine config, even to `[]`, acknowledges it.

This narrows what a server is handed; it is not isolation. A server and the code it runs can still read
the user's files. OS sandboxing is researched in #2042
([spike report](../spikes/2042-lsp-sandbox.md)).

## Session integration + render

`LspCoordinator` (`apps/tui/src/app/lsp_coordinator/mod.rs`) keeps the clients by server key, the per-document
entry (uri, version, the revision last synced, the server key and client instance it was opened to, and the
text last sent: `lsp_coordinator/doc_sync.rs`), and the diagnostics. Each frame it syncs the **focused** file
buffer (spawn once, `didOpen` once per client instance, `didChange` on a change of revision or `'endofline'`):
one ranged change against the last-sent text, or full text when the server did not announce incremental sync,
`RUSE_LSP_SYNC=full` is set, there is no last-sent text (an unfocused document whose sync could not go drops it), the
text holds a lone `\r` or the last full text is still queued unscanned (`pending_scan`: it is replaced in
place), the in-session heal is due (a save after ranged
changes, or 500 ranged changes: then also before the next request about the document), or the change inserts at
least half the text (RFC-0044 R1, R7). Implementation refinement of RFC-0044 § 2c: a `didOpen` still queued is never
replaced, so a full text could only queue behind it; when the next change finds the `didOpen`'s lone-`\r` flag
unknown, the loop scans that text once (one byte pass, about 0.05-0.2 ms at 2 MiB) and publishes the flag,
which the writer then does not scan again, and the change goes ranged behind the `didOpen`. Nothing is built for a client that cannot answer; nothing is sent before
`initialize` is answered, and the pass that takes the reply syncs the edits made meanwhile (to every document
open to that server). A request about the focused document made before then holds its edits first, as one
full text, so it is stamped with the revision the server will hold when it answers and its reply is not
judged stale by those edits (#2366).

**Unfocused documents (#783).** A document open to a server but not focused whose `(revision, 'endofline')`
moved is synced too (`sync_moved`), by the same rules as the focused one (ranged against its last-sent text,
or full text): at the start of each pass (a `:bufdo`, an edit applied in another way), and right after a
multi-file `WorkspaceEdit` is applied (a rename, a code action's inline edit, a server `workspace/applyEdit`),
then for every document it changed, the focused one included, before the `applyEdit` reply or the action's
command goes. The server so never holds half of a multi-file edit and computes its next diagnostics and
requests against the text the user sees, as nvim (whose `on_lines` sends every attached buffer's change,
debounced) does. The bounds of D-085 (as amended by #783) hold:
- A document whose text did not move costs one revision compare per pass; one whose client cannot take a
  change now (not ready, cannot answer, another instance) one lookup more, and nothing is built for it. It is
  left to the R5 drop rule: its last-sent text is dropped, so the unfocused edit pins nothing, and its next
  sync sends full text (for a server that becomes ready, in the pass that takes its reply).
- One `sync_moved` call builds at most `RANGED_CAP` (1 MiB) of ranged frames in total, and none once the
  client's write queue holds half its 32 MiB bound. Past either, the remaining documents go as deferred full
  text (reason `burst`), which the writer thread builds and which counts 0 against the lane while it backs the
  last-sent text. A `:bufdo` over a thousand buffers or a rename across hundreds of files so neither spends the
  loop on spans nor fills the lane and degrades the client.
- Only a document still `Normal`, still mapped by its extension to the server it was opened to, and still
  inside a trusted root is synced.
- A save of an unfocused document only marks its heal due, which its next sync consumes: the unfocused sync
  never queues a heal's full text without a revision change, so it adds nothing to #2318.

**One copy per URI (#2323).** Two buffers can hold one URI open to one client instance (two spellings of a
file that did not exist when both were loaded, focused after it was created). The server is sent one
`didOpen` for it: the second buffer joins the copy and sends its whole text as a `didChange`. The copy follows
the buffer synced last; the others are marked displaced and send their whole text at their next sync (when
focused, or before a request about them), not from `sync_moved` unless their own text moved. The URI's
versions are shared, so they rise across the buffers, and a buffer wiped from a shared URI hands its
version to those left. A server edit for the URI is judged by the buffer whose text the server holds (the one
not displaced), and a command's window records that one version. With every one displaced (the holder was
wiped), no buffer has the text the server computed against: an entry for the URI is declined as stale whatever
its version, a `changes` entry with none included (#2583), never applied to the first buffer on the path. nvim
cannot reach this state (one buffer per file name, probed on v0.13.0); after a wipe it applies an edit to a
copy loaded from disk.

**Closing (#783, RFC-0040 D1).** When the session drains a `BufferWiped` event (`:bw`, `:bd`, an exited
terminal; `Session::drain_lifecycle`), `forget_buffer` drops the document's entry and sends `didClose` to the
client instance it was opened to (when that client can still answer, and no other buffer holds the same URI
open to it). The writer then drops the document's queued `didChange` items of that generation (RFC-0044 § 2c).
A file opened again is a new buffer, so it gets one `didOpen` after the `didClose`. A buffer wiped before its
server answered `initialize` was never seen open: its held `didOpen` and change are dropped and no `didClose`
goes. `:untrust` closes every document before the servers are shut down. Hiding a buffer closes nothing, as in
nvim (D1). `:e!` (`Replaced { Reload }`) is not a close and reopen: the document keeps its id, and the new
text reaches the server as a ranged or full `didChange` (D-081, D-085 amendments).

**Ingest.** After the sync phase, the coordinator takes in the clients' messages and stores the
diagnostics whose uri matches a buffer open to a server, focused or not (#778). Each server's reader and writer are scheduler lanes
(RFC-0038 slice 2, D-079): the reader queues each parsed message in a lane bounded by 128 MiB of frame bytes
(`NeverDrop`: a full lane holds the reader, so a flooding server waits on its own stdout and nothing is
dropped) and wakes the loop; the pass takes one message per slice within the 8 ms ingest budget it shares
with the terminals, so async diagnostics render without a keypress and an idle server costs no passes. The
`RUSE_SCHED=tick` kill-switch and non-Unix targets keep the 100 ms tick and take every queued message in one
pass. A `publishDiagnostics` is converted on the scheduler's worker pool (#2246, RFC-0038 § The latency
bound): the slice only matches its URI to a buffer and moves its params out; after the ingest the
pass's newest publish for each buffer is mapped against that buffer's snapshot on the worker, and the loop
stores the result when it drains the completion queue, only while the buffer is still at that revision
(D-080 `Exact`; one that moved on is carried through the edits since to the current text, #2355, a wiped
buffer drops it), and
only if no newer publish for the buffer came meanwhile. A publish for a file that no buffer open to a server
holds is freed on the worker too. The new set therefore paints on the worker's wake, one wake after the pass that read it (up to the
33 ms tick on non-Unix targets and under `RUSE_SCHED=tick`), where the inline conversion painted it in the same
frame. Any other message's slice moves what it keeps (a reply's result or
error, a server request's id and params) out of the message without a copy (#2252), and a completion reply
is read into the menu's items by moving each item's JSON into its item. A completion reply that passes the
checks of its kind (the latest request, `Exact`, its buffer in Insert mode) is read on the pool (#2353, task
kind `lsp completion`), and the loop opens the menu on the read items when it drains the result, if the request
is still the latest and its buffer in Insert mode, with the prefix typed by then: the menu shows one wake
later. What completion lets go (a reply that is superseded, stale or answers a forgotten request, a menu a
newer reply or a filter replaced, a closed menu, the items an accept left) goes to a trash the pass hands to
the pool to free, so nothing of a large reply is freed on the loop. For a 10,000-item reply the read is
~4.2 ms and the free ~6-11 ms on the worker; on the loop it is the slice (~2 µs) and the menu built and
filtered on the read items (0.22 ms, 0.41 ms for a prefix that keeps 1,111 of them; `lsp_dispatch`
`open/10k_completion`, load 20-25), under the ~2 ms bound. Before #2252 it was ~39 ms on the loop, ~15 ms
of it in the slice. Each request in flight is a scheduler task record (id, method, document, base revision, cancel token),
ended by its reply. **Cancellation (RFC-0038 slice 4, #1021).** A request is cancelled when a newer request
of its kind supersedes it (`LspKind::supersedes`: completion, `completionItem/resolve`, hover, goto), when
the completion menu it was for closes (dismissed, Insert mode left, another buffer focused), when it passes
its deadline (#2010), or when its buffer is wiped: its task is cancelled, its pending entry dropped, and the
server sent `$/cancelRequest` with its id while it can still take it (not one that ended or a degraded
client; that send can be the one that fills the 32 MiB write queue, and the client then degrades as for any
other send, #1930). Its reply, a result or a `RequestCancelled` (-32800) error, then finds nothing pending
and is dropped unseen, before the freshness rule. "Of its kind" spans every server and document; a future
fan-out of one request to several servers must cancel per batch. A wipe leaves a command
(`workspace/executeCommand`) alone: it acts on the workspace, and its window (#2249) does not hang on one
buffer. Format, rename, references, code actions and commands are never superseded.
A `RequestCancelled`, `ContentModified` or `ServerCancelled` error for a request still pending is logged and
never shown (below). **Divergences from nvim v0.13.0:** nvim's RPC layer drops only the
`RequestCancelled` acknowledgement (`runtime/lua/vim/lsp/rpc.lua:539-550`); `Client:cancel_request`
(`client.lua:909-911`) keeps the callback, so a result to a cancelled request still reaches nvim's handler,
whose own context check ignores it. ruse drops both, as nothing is pending. nvim cancels a superseded completion
(`lsp/completion.lua` `Context:cancel_pending`) and resolve, but not a superseded hover or goto, whose
replies it shows in turn; ruse cancels those too (`scheduler.md` §4, `LatestWins`), so a slow first hover
no longer flashes before the second. nvim sends no cancel when a buffer is wiped; ruse does, as the task
record's owner is gone. A completion is re-requested only for an `isIncomplete` list (#2362; Completion
live-filter below). Not built: a `didChange` debounce (nvim: 150 ms, `flags.debounce_text_changes`), as
measured against rust-analyzer (#2362; release build, a 40-key line typed through tmux on a loaded
machine): ruse sends one ranged `didChange` per key, about 280 bytes each, so 9 a second at 10 keys a second
and 17 at 20; a bracketed paste of 4.6 KB is one. rust-analyzer spent 1.7 s of CPU on the line typed at 10
keys a second and 0.12 s on the same line typed as one burst (39 changes at 75 a second): its work follows
the pauses it gets to analyse in, not the count of changes, so a debounce would save it little. Measured
again after #2318's writer and held-request rewrite (release build, rust-analyzer 0.3.3146, load 10-11, a
40-key line through tmux): one ranged `didChange` per key, 312 bytes each, 42 a second for a burst typed at
42 keys a second, 16 at 16 and 9 at 9; a 4.5 KB bracketed paste is one (4.9 KB). rust-analyzer's CPU for the
line was 0.42 s for the burst, 0.49 s and 0.46 s for the slower lines: the same with 40 changes in 1 s as
spread over 4.5 s, and about 13 KB/s on the pipe at most. Still no need for a debounce.

**Request deadlines (#2362).** Every kind declares a deadline (`LspKind::deadline`, no wildcard, so a new
kind such as `signatureHelp` or another goto must declare one): hover, goto, code actions, formatting,
completion and `completionItem/resolve` 10 s (`QUERY_DEADLINE`), references and rename 30 s
(`WORKSPACE_DEADLINE`), a command 120 s (#2010, below). Fixed constants, not configuration: they bound a
hang, not a speed, and no measured server comes near them. The clock starts when the request is made,
whether it went or is held before `initialize` (#2366), so a held request's time on the wire can be shorter
than its deadline: a server that never answers `initialize` is reported too, and a held request that times
out leaves the held queue unsent. Each pass, before its ingest, `LspCoordinator::expire` retires the due
requests: each is cancelled as above (`$/cancelRequest` if it went, reason `deadline`). A server whose
ingest lane still holds messages, which may hold the reply, keeps its due requests until the lane empties,
or until `LANE_GRACE` (5 s) past the deadline, so a flood that never lets the lane empty cannot hold a
timeout off for ever. A request still held was never written, so nothing queued can answer it: it expires
at its deadline whatever the lane holds, and is never written when the `initialize` reply is read (#2526). A command's edit window (#2249) closes by the same rule (one helper decides both), so
it closes in the pass that tells the user the command timed out: a `workspace/applyEdit` still queued then
is declined, as the message says. The user is shown `{label} timed out: no reply from <server> in <n> s`, a warning
with code `lsp.request_timeout`, for the newest due request of a server, once: a server shown as hung shows
no further timeout until it replies to anything, or its requests are retired with it, or it is started
anew (a restart, `:trust` after `:untrust`), or it answers `initialize` (a timeout of a request held while
it started does not hide its first one at work). Any reply clears the mark, a result or an error, including
the `RequestCancelled` error that the timeout's own `$/cancelRequest` provokes: so a server that is slow
but alive warns once per request the user makes, and only one that has gone silent is reported once. The
others are logged (`sched.task.cancelled`, reason `deadline`). A timeout that shows nothing takes the
request's progress echo (`renaming → x…`, `completing…`) off the line if the line still shows it.
Completion and resolve time out without a message, as their failures do: they are made as the user types
and the next key supersedes them. The loop's timer (`wake_ms`) includes every deadline, so the report shows
with no key typed. *Evidence* (rust-analyzer 0.3.3146 on this repository, 12 cores at load 19): sent right
after `didOpen`, while it loads, each kind answers in 24-229 ms; the first warm answers take up to 1.0 s
(hover) and 2.4-2.5 s for references and rename of `Workspace` and `DocumentId`; later ones under 50 ms.
10 s is 10 times the slowest cursor answer and 30 s 12 times the slowest workspace answer. **Divergence
from nvim v0.13.0 and Eglot (Emacs 31.1):** neither reports a hung server for these requests. nvim has no
client-side timeout for an async request (`Client:request`), so a hover, goto, references, rename or code
action to a hung server is never answered or reported. It waits only where it blocks the editor: a
synchronous `vim.lsp.buf.format()` (its default) and `vim.lsp.buf.selection_range()` wait 1 s
(`timeout_ms`, `runtime/lua/vim/lsp/buf.lua`); the format then cancels and warns `[LSP][<server>] timeout`.
An `async = true` format has no timeout unless `timeout_ms` is given, and then times out the same way.
Eglot's `eglot--request`, used for definition and references (xref), formatting, rename, code actions and
completion, passes `:timeout nil`, so jsonrpc sets no timer: Emacs waits synchronously until the reply or
`C-g` (completion also stops on input). Only its async requests (`eglot--async-request`: hover,
signatureHelp, documentHighlight, code-action hints, pulled diagnostics) get jsonrpc's
`jsonrpc-default-request-timeout`, 10 s, whose expiry is only logged in the events buffer, with no
`$/cancelRequest`. ruse never blocks on a request, so a hang there is visible to nobody unless ruse says
so: it reports and cancels it, better than either, at jsonrpc's 10 s. A slow server whose reply would come
after the deadline loses it: the user runs the request again.
`:checkhealth` lists the lanes, the bytes queued in them and the tasks. Render **underlines** the diagnostic ranges (via `paint_pane`'s new underline set +
`CellStyle.underline` from the terminal slice) and appends an `[E:n W:n]` count to the status line.

**Carried through the edits made during the conversion (#2355, #2428).** A set that comes back behind was
mapped against the text its publish was read at. It is carried to the current text (`Converted::carry`), as
its anchors carry a stored set through later edits: start `Bias::After`, end `Bias::Before`. The change is
read from the two texts first, their common prefix and suffix (`sync::raw_span`). The span is widened only
to character boundaries of both texts (a few bytes at each end), so a replaced character is inside it whole
even where the old and new characters share leading bytes (`é` to `è`), and no position lands inside a
character. It is not widened to the line rules the ranged `didChange` keeps (`sync::span`, RFC-0044):
those scan the lines the span touches.
- A diagnostic outside that span is carried through it: a line typed above moves it with its text. Text
  equal in both texts counts as unchanged, so a deletion undone during the conversion keeps its diagnostic,
  as nvim's extmark undo does.
- One with an end strictly inside it (text between two edits far apart, or text a change replaced) is
  replayed through the edits the document kept since the publish's text (`Document::edits_since`, RFC-0051,
  D-094), edit after edit, by the store's rule (`EditsSince::map`): it stays on its text, where nvim's
  extmark is. One the replay drops (its range came out empty, or its point's character went) is dropped
  (RFC-0051 Q3), as nvim's extmark is `invalid`.
- When the document no longer keeps those edits (more than 256 revisions, a list over 1 MiB, or across a
  re-read), one inside the span is mapped again from its published range against the current text, as
  every behind set was before #2355. Such a carry is logged (`lsp.carry_without_edits`).
- One whose non-empty range the change replaced whole is dropped, as the store drops one whose text is
  deleted. A point is carried over the character the store anchors it over (`model::point_span`) and is
  dropped when that character is deleted.

**The target rule (RFC-0051).** A carry's target is the text as it stands when the carry runs or is
submitted, and the edits since the publish's text are read from the same document at the same moment, by
one helper (`DiagJobs::target`). There are four such places: a carry whose job never ran (T1), a conversion
or carry that came back behind (T2), a carry over the drain's budget sent to the pool (T3, with the target it
was given), and a carry the pool refused, finished on the next drain (T4). A pool job holds the edits in its
closure beside its snapshot, never in its input, so a job that never ran or was refused gives back only the
set and the text it was mapped against, and its edits are read again with a fresh target. `carry` checks
that the edits start at the publish's text and end at the target (a debug assertion; in a release build a
mismatch falls back to the span).

**Progress (#2253).** A publish goes back to the pool once. When the edits outpace the worker (a paste,
key repeat, a macro), that carry comes back behind too. It is then carried to the current text on the
loop and stored at once, so a publish is stored by the second drain of its conversions instead of
being held back until input pauses. Only the carry runs on the loop, never the JSON decode, and only
within a budget per drain that every buffer in the drain shares: `LOOP_REMAP_BYTES` (1 MiB) of
`Converted::remap_cost`. That cost is the bytes of each line a position is on, once, plus 8 per position.
A set's positions are mapped in one walk (#2354): sorted by line and character, each line decoded once,
from its start up to its last position, so the cost is an upper bound. The `lsp_dispatch` bench
(2026-12-14, load average 25-37; PROVISIONAL, #2346) measures it:
- `remap/16_diags_on_1mib_line`: 0.62 ms for one 1 MiB line, ~0.59 ns per byte, so the budget is
  about 0.6 ms (before #2354 each position decoded its whole line: 33 ms, 32 MiB);
- `remap/100k_diags_on_short_lines`: 1.09 ms, ~5 ns per position;
- `remap/10k_diags_on_10k_lines`: 0.12 ms, at a cost of ~0.53 MiB, within the budget;
- `convert/1k_diags_on_1mib_line` (on the pool): 1.02 ms, from 1.96 s before #2354.

The carry charges its diff at one byte of `remap_cost` per 8 bytes of the longer text
(`DIFF_BYTES_PER_COST`): the diff reads at most the shorter one, ~0.04 ns per byte
(`carry/16_diags_on_16mib`: 0.65 ms), so the charge is about twice the cost. It also charges one position
per diagnostic carried, and `remap_cost` for those it maps again. A point's span comes from the line
index (`model::point_span`), so no line is scanned for it, here or when the store anchors it.
`carry/10k_diags_on_10k_lines`, past a line typed above them, reads 53 us; `carry/16_diags_on_one_7mib_line`, a
byte typed mid-line, reads 0.57 ms where the snapped span (`sync::span`) alone read 20.8 ms in the same
run (load average ~210: the run's `remap/16_diags_on_1mib_line` read 4.15 ms, so the carry was charged
~3.6 ms). A diagnostic replayed through the edits is charged 8 per list (`POSITION_COST`; the RFC measured
2.3-3.1 ns per position per list): `carry/10k_diags_through_16_edits` measures it. A carry that does not fit
what is left of the drain's budget (for one set alone, a text past ~8 MiB, whose diff charge alone is over
it) reads no text when the edits since are kept:
the whole set is replayed through them, within what is left (RFC-0051 Q7). This drops a diagnostic whose
deletion was undone during the conversion, as the store would, where the span keeps it. With no edits kept,
or a replay over what is left (D-094's note, #2253: not held back), the set is mapped again from its
published ranges instead, as before #2355.

A set over what is left of the budget goes back to the pool. A pathological set (many diagnostics on
very long lines) therefore still waits for input to pause, as every set did before #2253.

**The pool's fallbacks (#2357).** The loop never decodes a publish, and a carry runs on the loop only within
the drain's budget, also when the pool fails:
- **Refused** (its queue is full, no worker could start): the conversion is held, one per buffer (its
  newest publish), and handed to the pool again at the next drain. Raw params go against the text they
  were read at, and an edit made meanwhile is carried. A held carry is finished on the loop within the
  budget, as a carry that fell behind twice is. A newer publish replaces what is held.
- **Never ran** (its worker died on an earlier job, STAB-6): raw params go back to the pool, where the
  next job starts a new worker. A carry is finished on the loop within the budget, or goes back to the pool.
- A pool that cannot start a worker at all shows no new diagnostics until it can: every publish is held,
  and a newer one only replaces it.
- What a fallback lets go (the messages a refused job was to free, a held conversion a newer publish
  replaces, a result superseded or for a wiped buffer) is handed to the next job to free on the worker.
  A job that ran and panicked took its input with it and is not retried.

**Stored diagnostics follow edits (#778, RFC-0039 slice 4).** A set is stored when it is `Current`. At that
point each diagnostic gets two anchors in its document's anchor store (`lsp_coordinator/diag_store.rs`), as
manual folds do:
- its start, with `Bias::After`: text typed at the start goes before the diagnostic;
- its end, with `Bias::Before`: text typed at the end does not widen it.

The next publish for the buffer releases the old set's anchors. The anchor sweep carries the set through
every later edit at `O(A + E)` (INV-ANCHOR). Before a frame reads the sets, `follow_diagnostics` re-reads
the range of every set whose document moved: at the start of `ingest_pass`, before `:diagnostics`
lists them, and before `:codeaction` builds its `context.diagnostics`. A set whose document did not move costs one revision compare. So the underline, the count,
`:diagnostics` and a code action's `context.diagnostics` name the text the server meant. They do not
name the bytes that now stand where that text was.

A point (an empty range) stays a point. nvim widens an empty range to one column and clamps the column to
the line's last character (`set_position_extmarks`). ruse anchors a point the same way, over one
character:
- **mid-line:** the character it stands before, shown at its start;
- **at a non-empty line's end:** the line's last character, shown at its end. `A` and typing leave the
  point over that character, as in nvim;
- **on an empty line:** the line break (`\n` or `\r\n`);
- **at the end of the text after a line break:** nothing to cover. Only here do both anchors use
  `AnchorPolicy::Invalidate`, as nvim's extmarks carry `invalidate = true`.

These rules decide what is dropped:
- **Text deleted.** A diagnostic whose non-empty range is now empty (its text was deleted or replaced)
  is dropped, and its anchors are released. A point goes when the character it is anchored over is
  deleted:
  - `x` on it, or on a line's last character for a point at the line's end;
  - `dd` on its line, an empty line included, and a last line with no line break after it.
- **Set dropped while its buffer lives** (`:untrust`). Its anchors are released at the next follow.

**Re-read (`:e!`).** A re-read replaces the anchor store (RFC-0040 R2, D-081), so no anchor survives it.
Each set keeps the publish it came from, in LSP positions. When the session drains
`Lifecycle::Replaced { Reload }`, `reread_diagnostics` converts that publish again against the new text
and anchors it afresh. Positions past the end clamp, as a fresh publish's do. A follow that finds a set's
anchors gone before the drain does the same. This covers both `reload_focused` and, under `'undoreload'`,
`reload_focused_undoable` (#2187). nvim does the same: its `BufRead` handler calls `set_position_extmarks`
on the cached diagnostics. A diagnostic dropped by an edit before the re-read comes back, as in nvim,
whose cache keeps the published set. D-081 holds: the anchors are new ones, made from LSP positions.

The anchoring was checked by an ad hoc headless probe against nvim 0.13.0, the local build and now
the parity pin (`spec/parity/upstreams.yaml`). nvim's diagnostics carry `invalidate = true` extmarks
(`vim/diagnostic/_store.lua`, `set_position_extmarks`). The probe gave the same positions for these
cases: a line above, text at the start, text at the end, and the range deleted (nvim: the extmark is
`invalid`, not shown).

Recorded deviations:
- **Undo.** nvim restores an invalidated extmark when the deletion is undone, so the diagnostic shows
  again. ruse has released its anchors, so it stays dropped until the next publish or re-read. The server
  publishes for the undone text anyway.
- **Files no buffer has open.** nvim keeps a publish for a file no buffer holds; `vim.uri_to_bufnr`
  creates an unloaded buffer for it. ruse keeps diagnostics only for a buffer open to a server. Such a
  buffer is the one whose text the server is known to hold, synced as #783 describes. A publish for any
  other file is freed. The workspace-wide list stays on the remaining list (F-014).
- **The text a publish is read against.** nvim v0.13.0 converts a publish against the buffer's text
  when its handler runs (`diagnostic_lsp_to_vim`, `vim/lsp/diagnostic.lua`). Its extmarks then follow
  the later edits. It ignores the publish's `version` and advertises no `versionSupport`. ruse converts
  on the pool against the text the publish was read at and carries the set through the edits made
  during the conversion (#2355): through the span outside it, through each kept edit inside it (#2428,
  RFC-0051). The two agree for edits at one place and for edits far apart (the RFC's P1-P3, probed against
  nvim 0.13.0). Two differences remain:
  - **Undo inside the span (P5).** A diagnostic whose text was deleted and the deletion undone during the
    conversion, inside the span, is dropped; nvim restores its extmark. This is the store's "Undo"
    deviation above. When the carry does not fit what is left of the drain's budget (for one set alone, a
    text past ~8 MiB), the whole set is replayed, so this holds outside the span too.
  - **Text-equal outside the span.** Text equal in both texts outside the span counts as unchanged: a word
    deleted and retyped identically during the conversion keeps its diagnostic, where nvim invalidates the
    extmark. This is the price of keeping a deletion undone (P4) as nvim does.

  When the edits since are not used (past the document's bound, across a re-read, or when the whole-set
  replay does not fit the loop budget), a diagnostic inside the span is mapped again by its published position and may sit a line off until the next publish, as before.
  ruse also shows the set one or two worker wakes after the publish is read, where nvim shows it on
  arrival.

Still to come for slice 4:
- advertising `publishDiagnostics.versionSupport`;
- dropping a publish whose `version` is behind, which would replace the `Behind` remap above (the
  `initialize` capabilities belong with #1014). nvim v0.13.0 advertises no `versionSupport` and
  ignores `version`.

The diagnostic anchors sit in their own namespace, `anchor_ns::DIAGNOSTICS` (RFC-0040 slice 6, #942, with
#963): a full republish, a dropped set and a re-read clear the namespace in one call
(`Document::clear_anchors`), a diagnostic whose text is deleted still releases its own two, and the store's
anchors and the namespace's count are debug-asserted equal. RFC-0039 and RFC-0040 ordered slice 4 after
slice 6; slice 4 landed first, by the lead's decision, with its anchors in namespace 0 until then.

## Determinism boundary (F-022)

LSP I/O is external and non-deterministic: it is not recorded as `Command`s, and `--replay` ignores it. Diagnostics
are presentation state, layered over the buffer, not edits. Rename, formatting, completion and code actions do
edit, through `Workspace::apply_edits` as transactions with `TransactionOrigin::Lsp`.

## Request-response (slice 2)

`K` (hover) and `<C-]>` (goto-definition) established the request-response infra every later feature reuses:
`LspClient::request(method, params) -> id`; `poll()` returns a `Polled { diagnostics, responses: [(id,
Opaque)] }`; the session keys a pending map by `(serverKey, id)` to dispatch each reply. `byte_to_lsp_pos`
sends the cursor position; `parse_hover`/`parse_definition` normalize the cross-shape results. Hover renders in
the bottom **overlay-rows panel** (dismissed on the next key); goto jumps the cursor (same file → move; other
file → `open_file_into_buffer` then move), **deferred until after render** because opening a buffer mutates
`highlighters` which the frame's live `spans` borrow forbids. Every result left for after render (the goto, format
edits, a rename, a server's `workspace/applyEdit` and its status, the references and code-action pickers) makes
`post_render` ask the loop for another pass, which paints it at once: the frame that took the reply in was painted
before it applied, and nothing else would paint it until the next key or timer (4 s later, #2446). Goto is a jump (#948), as nvim's
`vim.lsp.buf.definition` is (its `:cfirst` sets the pcmark; an ad-hoc probe of nvim 0.13.0, the pinned
oracle now): the cursor it leaves goes on the requesting View's jumplist through the core's
`push_jump`, so `<C-o>` returns and `<C-i>` goes forward again, and the wanted column is set where it lands
(`j` keeps it). It runs as `ExCmd::Jump` (trace verb `ex_jump`), which always records the entry, as Vim's
`m'` does (an entry equal to the last is skipped; one on the cursor's line is folded when the list is
walked), and honours `:keepjumps`; to another file a jump to the cursor itself records the entry on the
requesting View before the open moves the focus, so a trace replays it.
Jumplist entries name no buffer yet, so `<C-o>` from the target does not cross back to the requesting file
(nvim's does); the way back is `<C-^>`, whose View then walks back with `<C-o>`. Cross-buffer entries are
#946.

**Reply freshness (#1927, D-080).** Each pending request records the buffer it was sent for and that
buffer's revision as last synced to the server (completion and resolve: the revision the request read its
position from), filled in `send`, and its place in the send order; each reply is `Stamped` with them and
judged by the core's one rule through `Stamped::admit`, the only way to a reply's payload (RFC-0049 slice 6,
#2481: the fields are private; a dropped payload comes back in `Admitted::Drop` only to be freed, which the
type does not yet enforce, #2591): `ruse_core::freshness` (`Current`, `Behind`, `Gone`), and its kind's `Lag`,
declared once in `LspKind::lag`:
hover is `Show` (position-free text, applied while behind, dropped once its buffer is closed); every other
reply is `Exact`, applied only while its buffer is unchanged since the request. Per reply kind, a reply older
than one already taken (a lower base, or an earlier request) is dropped (`Latest`). Where each kind is
judged: hover and references on arrival; completion and resolve after the drain (with their latest-request
gate); formatting, rename, goto and a solicited server `workspace/applyEdit` (its entries that name no
version, each by its own file, #2256, counted but not a `Stamped` reply) in `apply_pending`, at the moment of
application; a code action when it is picked, by the origin its list was stamped with (with none left, it is
dropped: `code action discarded: the request it came from is no longer known`). A formatting or rename reply
with no edits is judged on arrival; one with edits is held for the apply, and of two taken in one pass the
newer is held, the other dropped as superseded. A formatting reply applies only to the focused buffer it was computed for. Goto also needs the View
it was requested from to be live, focused and with its cursor at the requested byte (#948's freshness half):
a cursor motion or a window or buffer switch with no edit drops it, where nvim and Helix jump anyway
(positions-history.md); the user repeats it. A dropped formatting, rename, references or code-action reply
shows a "… discarded: the buffer changed since the request" status, and so does a goto dropped because its
buffer changed while its View still waits at the requested cursor (#948: the user is still waiting for the
jump); a goto dropped because the user moved on, a hover or a completion is silent. A dropped goto pushes no
jumplist entry. Every outcome is counted per kind (`FreshnessCounts`), and each drop is logged as
`query.stale_dropped` (debug). Within a `WorkspaceEdit`
(rename, code action, server `workspace/applyEdit`), a `documentChanges` entry whose
`textDocument.version` differs from the version last sent for that document (or whose buffer changed after
that send) declines the whole edit (#2418; it was skipped before): the status names the entry, and a server
`workspace/applyEdit` is replied `{applied: false, failureReason, failedChange}`. Every entry's version is
checked against the documents as they are before the edit, a second entry for the same document included. A
null or non-positive version (or the `changes` map form) names no version and is not checked, as in nvim.

**Failures the user is told about (#773, part of RFC-0041 slice 2's LSP codes).** A request the user made
(hover, goto, `:fmt`, `:rename`, `:references`, `:codeaction`, a picked action's command; `LspKind::label`)
that fails is reported as `<label> failed: <message>` (`hover`, `definition`, `formatting`, `rename`,
`references`, `code actions`, `command`), an error with code `lsp.request_failed`, in the same shape as
the `… discarded` and `command timed out` reports. It fails three ways: the server's error reply (its
`message`, or `error <code>` when it has none); the server exited or stopped reading its input while the
request was in flight (`language server exited` / `language server stopped reading its input`, the pass
that retires the server's requests, #2213, #2248); or the request was not sent, because its server had
already exited or stopped reading (`LspCoordinator::send_or_report`): the progress text (`formatting…`)
is then not shown, so nothing is left on the line that no reply will replace. When several requests in
flight fail together because their server went, one message is shown, for the newest the user made; every
one is logged. A benign cancel or race is logged and never shown: `RequestCancelled` (-32800),
`ContentModified` (-32801; the LSP spec says not to show it: `x` then `K` while the server re-analyses must
not show an error) and `ServerCancelled` (-32802), as nvim hides them (`runtime/lua/vim/lsp/handlers.lua`,
`rpc.lua`). A failure is logged once, as `lsp.request_failed` with the request's kind (its consumer name,
`lsp.formatting`), its JSON-RPC `rpc_code` (none when the server cannot answer) and, when it was shown,
`error_code`; a shown message gives no second `message` event (`Status::give_logged`). When the requests
fail because their server ended and the end is shown in the same pass, the two are one report (RFC-0041
`ErrorReport`, #2326, `Status::report_cause_logged`): the line shows the end alone, one row, as nvim 0.13
shows one message there and so that no hit-enter prompt takes the keys being typed, and the request's
failure is kept behind it as its own `:messages` entry; else the request's message comes alone when the
ingest retires it, and the end replaces it on the line when it is settled. A request the user
did not make by itself (completion's re-requests, `completionItem/resolve`) shows nothing when it fails,
and each such kind is logged the first time only (`quiet_failures`), so a failing server cannot flood the
message line or the log. A server that answers `initialize` with an error never becomes ready: it is a crash
(RFC-0046 R2), retired and restarted as one, and the user is told for the first crash of a run only,
`language server <key> failed to initialize: <message>`, with the same code. nvim shows an error reply as
`<client>: <code>: <message>`
(`runtime/lua/vim/lsp/handlers.lua`); ruse names the feature instead of the server and keeps the JSON-RPC
code in the log.

**A server that cannot start (#773, RFC-0041 N9).** A server whose program cannot be started (most often:
not installed) is reported once a session per server key (`spawn_failure_shown`, the N9 guard: "shown for
this key", not "a spawn was tried", RFC-0046 R2): `language server <key> failed to
start: <program> is not installed, not on PATH, or not executable` (nvim's N9 wording; the program's name,
never its path), a warning with code `lsp.spawn_failed`, which its `lsp.spawn_failed` event carries as
`error_code`. As the servers are a built-in map, not a list the user configured, this is a warning, and a
user without a language's server sees it once, the first time a file of that language is focused.

**A crashed server (#773, RFC-0046).** A server that exits on its own with a non-zero code, or by a signal
other than `SIGTERM`, is reported: `language server <key> quit with exit code <n> and signal <s>`, a warning
with code `lsp.server_crashed`, which the `lsp.exited` event carries as `error_code` and stays the one log
record. That is nvim's rule (`runtime/lua/vim/lsp/client.lua`, RFC-0041 N10): a clean exit or `SIGTERM`
(someone stopped it on purpose) is logged only, and a request in flight to it still reports `… failed:
language server exited`. A server whose stdout reached EOF and that did not exit within the 2 s exit grace
is a crash too: `language server <key> closed its output and did not exit`, same code, and `lsp.exited`
with `crashed = true` and no status. The reader usually sees the server's EOF a moment before the exit can
be seen, so after an EOF the loop's timer (`wake_ms`, `LspClient::exit_poll`) looks for the exit, 20 ms
first and then as far off as the time since the EOF (about 8 looks), the last at the end of the grace,
once per server, and the report shows with no key typed. The clock is the pass's (`check_exit(now)`), so a
test drives the grace without waiting.

The end of a client is recorded only once its cause is known and everything it wrote is in its lane: its
exit was seen and its reader reached EOF (or the exit grace ran out), or the grace ran out after the EOF
with no exit. At the EOF alone the client is only retired, as #2213 does; dropping it then would end its
process and lose the exit status. The coordinator, not `check_exit`, decides what is shown and writes the
`lsp.exited` record. The pass's `end_pass` then settles the client (RFC-0046 R6a): it takes in what is left
in the lane, fails the requests with one message and cancels their tasks, so no `pending`, `solicits` or
`LspRequest` task entry of the server survives (debug-asserted; a new client's request ids start at 1
against empty maps); it closes the server's lanes before any later pass registers a new client's under the
same `LaneKey` (once its stop is done); it moves the client into a stop record, which ends and reaps its
process group without blocking the loop (RFC-0050; a silent end is logged once, as `lsp.exited`, not again as
`lsp.stopped`); and it clears the diagnostics of every document the kind may
have published for (each of its `lsp_docs` entries, whichever client opened it, and the documents waiting
to be reopened), with their conversions in flight on the pool and the publishes the pass stashed from it
(nvim and Eglot clear them too). The edits the server asked for (`workspace/applyEdit`) that wait to be
applied are dropped, so no reply reaches a new client under the old request id. It keeps the client's
folder list and the documents that were open to it for the restart. `:lsp restart` retires a live client
through the same steps (`retire_client`).

**Supervision (RFC-0046, D-087).** Each kind has a state (`supervisor.rs`, after the stability design's
§11.1): `Starting`, `Ready { since }`, `Recovering { attempt, due }`, `Stopped`, `Failed { code }`; it is
also the spawn gate. A crash sets `Recovering` with a restart deadline from the backoff `[0, 1 s, 5 s,
15 s]`, by the count of crashes in the run: the first restarts on the next pass, and the fifth crash fails
the kind (`Failed { lsp.server_disabled }`, `language server <key> disabled after 5 crashes; :lsp restart
<key> to retry`, a warning). The count decays by one per full 3 minutes the kind was `Ready` (only the
current client's), applied when a crash is counted; a crash with the count at 0 starts a new run, and only
the first crash of a run is shown (`lsp.server_crashed` or the `initialize` error); the later ones of the run
are logged. The loop's timer (`wake_ms`) includes the next deadline, so no key is needed. `begin_pass`, before
the focused buffer's sync, starts each kind whose deadline is due again (`lsp.restarted` with `attempt`,
`delay_ms` and `manual`, once the spawn succeeded), when a document that was open to it still exists and passes the trust filter;
otherwise the kind waits, due, for the next sync of a file of its kind. The new client gets `initialize`
with the old client's folder list (RFC-0045's restart order), then `didOpen` with the current text of every
document that was open to it, the focused one first and the rest by id; a later sync sends only what moved
since. A request with no client says why from the state: `language server exited` (recovering), `language
server stopped; :lsp restart <key>` (stopped), `language server disabled; :lsp restart <key>` (failed). It
says so whether or not the buffer's document was ever opened to the kind (a server that died before its
`didOpen` is answered as one that died after, #2531); only a kind that never ran (no state, or `lsp.spawn_failed`)
leaves the buffer with no language server, so `K` falls through to `'keywordprg'`. A
clean exit or `SIGTERM` sets `Stopped`, logged only: no focus or deadline starts it again, but a file of its
kind read since it stopped (`:e`, `:e!`, a disk reload, an Emacs revert; `BufferFile::load`, stamped at each
read) does, with the old folders; `Failed` is never started by a load. A program that cannot be started sets
`Failed { lsp.spawn_failed }` (N9 shown once a session). `:checkhealth` has a `lsp server: <key>` row per kind
with state: `starting`; `ready; crash count <n> (<m> this session)`; `recovering: attempt <a>, next start in
<t>` or `recovering: attempt <a>, starting` (warn); `stopped: exited cleanly; :lsp restart <key>`; `failed:
disabled after 5 crashes (lsp.server_disabled); :lsp restart <key>` or `failed: <program> is not installed,
not on PATH, or not executable (lsp.spawn_failed)` (warn). While a kind's old server is being stopped the
row reads `stopping; then <state>` (not a warning), and a kind with no state left (`:untrust`) `stopping`. The clock is the pass's, so tests drive the
backoff and the decay without waiting. `:untrust` clears the states, the reopen lists and the command windows
(`solicits`) with the servers, so nothing restarts while untrusted. A server that sends a malformed message
(one that cannot be framed: no or a non-numeric `Content-Length`, an over-long header line, a non-UTF-8
header; a header line cut short by EOF is the stream's end, not a malformed message) is a crash too (#2367, #2326), recorded as soon as its reader stops, with no exit grace,
whether or not its process still runs: `language server <key> sent a malformed message` (Warning, code
`lsp.frame_error`) for the first crash of a run, its requests in flight failing with `language server sent
a malformed message`, logged once as `lsp.frame_error` (server, `error_code`) in place of `lsp.exited`.

**Stopping a server inside the session (RFC-0050, D-092).** No stop blocks the loop: `:lsp stop`,
`:lsp restart`, `:lsp disable`, `M-x eglot-reconnect`, `:untrust` and the retirement of a server that ended
each move the client into a stop record (`stopping.rs`) and return at once; typed keys paint while the
server takes its time. The record is a `ServerStop` begun with an unregistered scheduler pump, so the
reaper's wake at the job's end survives the close of the server's lanes. It is stepped first in each pass
(`begin_pass`, before the restarts), on its server's lane traffic (its lanes stay open, routed to the record:
the `shutdown` reply is noted, a `workspace/applyEdit` declined, other requests answered `null` (the folder
list for `workspace/workspaceFolders`), notifications and other replies dropped, nothing reaches a buffer or
the screen), and at its deadlines, which `wake_ms` adds to the loop's timer. A record that ends in the
ingest asks for the next pass at once (`released`). The pass that sees a record done closes its kinds'
lanes (#2361: only now, once `shutdown` and `exit` were written) and starts what waited on it. A kind a
record holds is *held* (D-087: one live process per kind, lanes keyed by kind): its restart is neither due
nor timed (`Supervised::due`/`wake`; the deadline is kept, not spent, so it is neither lost nor busy-waited),
a sync that would start it (R6c) notes the start on the record instead (with the file's load stamp: at the
record's end the start runs only if R6c still allows it, `may_spawn`, so a `:lsp stop` or `:lsp disable`
after the load is the user's last word), and `spawn_server` refuses it as a backstop (`lsp.spawn_held`, a warning that one of the gates was missed). The debug build asserts in
`Scheduler::register_lane` that no two lanes of a key and direction are open, and in `LspClient`'s `Drop`
that a client dropped inside the session was stopped first. The quit (`stop_servers`, after the terminal is
restored, #2421) finishes every record still in flight with the live servers, blocking and bounded; a
record keeps its own deadlines, so one past its shutdown grace does not wait it again. Deviations, judged
per D-088: nvim leaves a server that ignores `shutdown` running (`exit_timeout=false`) and starts a second
process for a buffer opened during a stop; ruse ends it on the reaper's schedule and holds the kind. Eglot's
`eglot-shutdown` is synchronous; ruse's `M-x eglot-reconnect` is not.

**`:lsp {sub} [name …]` (RFC-0046 R8, #2395).** nvim 0.13's four subcommands, each with any number of
names (server kinds, split at white space as nvim's `fargs`) or none for the focused buffer's; `:lsp` alone
is E471, another subcommand `E5800: Invalid :lsp subcommand: <sub>` (#2344). A success says nothing, as in
nvim. Each name that fails gives its own error, and they show as the rows of one message (RFC-0041
`ErrorReport`), as nvim echoes one per name (`supervisor/command.rs`).

- **`restart`.** A name with no state this session (unless its old server is still being stopped: after
  `:untrust` and `:trust` the restart hurries that stop, RFC-0050 Q3), or a disabled one, is
  `E5806: No active clients matching name: <key>`; no name and no state for the focused buffer's kind,
  `E5805: No clients attached to current buffer`. Untrusted, no server runs, which is nvim's case of no
  client: the untrusted notice says why, then E5805 or E5806 for each name, as the rows of one message
  (#2460; as `enable` gives the notice before its errors). `stop` and `disable`, which start nothing, give
  their errors alone, untrusted as trusted. Unlike nvim, a recovering, stopped or failed kind is
  accepted, as restarting it is the purpose. The count goes to 0; a live client is retired at once as the
  settle above does, its requests failing quietly (`language server restarted`, logged, not shown); a pending
  deadline is replaced; and the pass that sees the old server's stop done starts the kind and reopens its
  documents (`lsp.restarted` with `attempt = 0`, `manual = true`), with no key typed (RFC-0050). A spawn
  that fails shows N9 again.
- **`stop`.** The server is retired as `restart` retires it (`shutdown`, its reply, `exit`, bounded, #1016;
  the named servers stopped together, sharing one grace, before their lanes close, #2361; requests fail quietly with `language server stopped`) and the kind is `Stopped`: a file of its kind read
  after it starts it again (R6c), as a buffer nvim opens after a stop starts its client. With no name, the
  kind of the server the focused buffer is open to (nvim's clients attached to the buffer). A name with no
  server is E5806, no name with none E5805. Unlike nvim, a kind waiting out a restart backoff counts as
  running: stopping it cancels the restart. A kind whose server is still being stopped counts as running
  too, as nvim lists a stopping client: a second `stop`, `disable` or `restart` of it skips the rest of its
  shutdown grace (`exit` at once, RFC-0050 Q3, nvim's force-stop on a second `stop()`).
- **`disable`.** As `stop`, but the kind is `Disabled` (nvim's `vim.lsp.enable(name, false)`): nothing
  starts it this session, not a load, a sync, `:lsp restart` (E5806) nor `:untrust` and `:trust` (the one
  state `:untrust` keeps); a request says `language server disabled; :lsp enable <key>`, and `:checkhealth`
  `disabled by :lsp disable; :lsp enable <key>`. A name that is no server kind is `E5801: No client config
  named: <name>` (a `*` in it too); no name and no server for the focused buffer, `E5804: No configs with
  clients attached to current buffer`.
- **`enable`.** The kind may start again and, with no live server, is restarted as by `restart` (its
  documents reopened, or the next sync of one of its files starts it), as nvim starts an enabled config for
  the buffers of its filetype; a running kind, or one that never ran, is left as it is. Untrusted, the kinds
  are enabled all the same and the untrusted notice says nothing starts until `:trust`. A name that is no
  server kind is E5801. With no name, the focused buffer's kind by its file extension, which stands for
  nvim's `'filetype'` (ruse has none): no extension is `E5802: Current buffer has no filetype`, one no kind
  serves `E5803: No configs for filetype: <extension>`.

`:lsp ` completes the four subcommands, and `:lsp {sub} ` after each name the kinds it takes (nvim's
`complete_args`): `restart` the kinds with state but disabled, `stop` the running ones, `enable` the disabled
ones, `disable` every kind that is not. The Emacs profile reaches `restart` as `M-x eglot-reconnect` (Eglot's
name) for the focused buffer's kind, the first of the `eglot-*` names (#2339).

## Slicing

- **Slice 1 (landed):** local diagnostics for Rust; underline + status count; full-document `didChange`
  (incremental since RFC-0044 slice 1, #1020).
- **Slice 2 (landed):** hover (`K`) + goto-definition (`<C-]>`) + the request-response infra.
- **Slice 3 (landed):** format (`:fmt`) — `textDocument/formatting` → `TextEdit[]` → byte ranges →
  `Workspace::apply_edits` (core `EditorState::apply_edits`, one `TransactionOrigin::Lsp` undo group per F-005).
  **Each batch is an undo step of its own (#2350):** the undo group is synced before every LSP edit batch
  (recorded as `ex_undo_sync` in the trace), in every file it edits, so two batches with no key between
  them (two server `applyEdit`s, two `:fmt` replies) undo one at a time. One workspace edit's entries for one
  file are one step: the sync runs before that file's first entry only (#2561). Oracle (nvim 0.13.0, headless,
  `vim.lsp.util.apply_workspace_edit` and `nvim_buf_set_text` from scheduled callbacks): two edits in
  separate main-loop wakes are two undo blocks, two in one wake are one. Deviations: two batches ruse
  applies in one pass are still two steps; Emacs (`eglot--apply-text-edits` amalgamates one batch) joins two
  batches applied with no command between them until its 10 s `undo-auto` boundary timer runs, which the
  Emacs profile does not follow (one server reply is one undo step).
  **Edit order and refusal (#774):** LSP 3.17 § TextEdit: ranges never overlap, "However, it is possible
  that multiple edits have the same start position: multiple inserts, or any number of inserts followed by
  a single remove or replace edit. If multiple inserts have the same position, the order in the array
  defines the order in which the inserted strings appear in the resulting text." `apply_edits` joins the
  edits that share a start before the core's `EditList` (whose edits keep distinct starts, INV-TXN): the
  inserts there in array order, then the one edit that removes or replaces text from that start. nvim's
  `apply_text_edits` gives the same order (it sorts by start, ties by array index, and applies back to
  front). A replacement listed BEFORE an insert at its start is out of spec; ruse accepts it on purpose and
  still puts the insert first (an insert sits in the gap before the replaced bytes), where nvim applies the
  insert and then replaces bytes of it, corrupting the text. A completion lists its `additionalTextEdits`
  before the completed word, so an auto-import at the word's start lands before the word, as nvim's
  separate apply after inserting the word puts it. Two edits that remove text from one start, or any other
  overlap, refuse the file's whole batch (atomic, #716) — an explicit refusal, never an implied order
  (anti-patterns #15). A refusal (also out of range, a split UTF-8 character, or past the `MAX_APPLY_*`
  bounds) is not reported as success: a `WorkspaceEdit` (rename, code action, server `workspace/applyEdit`)
  with such a file is declined whole before any file changes (#2418), named in a warning with code
  `lsp.edit_refused` (`declined a server edit: change N (edit b.rs) has edits that overlap, run backwards,
  split a character or are too large`), a server `workspace/applyEdit` is replied `{applied: false,
  failureReason, failedChange}`, and a refused format or completion says `formatting refused` /
  `completion refused` with the same code.
  **One apply (#2563, D-093):** every server-supplied edit goes through `workspace_edit.rs`: a check builds a
  `Checked` edit (only that module can: `check_workspace_edit` for a `WorkspaceEdit`, `check_focused` for a
  formatting reply or a completion accept with its `additionalTextEdits`, the buffer `'modifiable'` and the
  batch one the core takes), and `apply_checked`, the only apply (`apply_lsp_edits` is a private fn of that module;
  tests reach it through a `#[cfg(test)]` wrapper, and a call from elsewhere does not compile), changes the buffers and gives W10 for each `'readonly'` buffer it changed that was unmodified
  and had not warned (`ReadOnly::warns_on_change`), after the reply's own report. So `:fmt` into a
  `'readonly'` buffer is applied with W10, as nvim v0.13.0's `vim.lsp.buf.format` does (probed: applied,
  `v:warningmsg` W10, none on a second format; a `'nomodifiable'` buffer errors `Buffer is not
  'modifiable'`, where ruse says `formatting refused`). A completion accept is checked and warned the same
  way; Insert mode on a `'readonly'` buffer has usually warned already.
  Verified end-to-end against real rust-analyzer (diagnostics + hover + formatting) in the `#[ignore]` smoke.
- **Slice 4 (landed):** rename (`:rename {new}` / `:rn {new}`) — `textDocument/rename` at the cursor →
  a `WorkspaceEdit` (`parse_workspace_edit` reads both the `changes` map and the `documentChanges` array;
  an edit with a create, rename or delete operation is planned and declined whole, #1014, RFC-0048) whose per-file edits are applied across **every**
  affected buffer. Each file is focused in turn (an already-open buffer is reused, else opened — deferred
  after render, like goto, since opening mutates `highlighters`), its UTF-16 edits are mapped to byte offsets
  against **its own** bytes, and applied as one `TransactionOrigin::Lsp` undo group (per-file undo: every
  entry of one edit for one file joins one undo step there, as nvim v0.13.0 makes them, #2561, D-093). Focus is
  restored afterwards; opened files become modified buffers the user saves (`:wa`). The smoke test extends to
  assert a real rust-analyzer rename returns a ≥2-edit `WorkspaceEdit`.
  **Name prompt (#1019):** a bare `:rename` / `:rn` asks for the name as nvim's `vim.lsp.buf.rename()` with
  no argument does: `vim.ui.input` with `New Name: ` and the `<cword>` as the default, which nvim's default
  `vim.ui.input` reads with `input()` on the command line. ruse opens the same kind of line: an `input()`
  prompt on its command line (`InputEngine::open_input`, `CmdLine::input`; `getcmdtype()` `@` in nvim) that
  shows the prompt text before the answer, starts with the default and the caret after it, and edits like any
  command line. `<CR>` renames to the answer (`Feed::InputDone` → the `:rename {new}` request); an empty
  answer or `<Esc>` renames nothing; `<BS>` on an empty answer does not abandon it and `<Tab>` types a tab
  (nvim 0.13.0 `input()`). A line still open when the prompt opens (a `gQ` Ex-mode line) is set aside and
  comes back when the prompt closes. The prompt remembers the buffer and cursor it was opened on, as nvim
  captures the buffer and window up front; if either moved before `<CR>`, nothing is renamed and the status
  says so. With
  no live server for the buffer (none for its type, an untrusted workspace, a file outside the trusted roots)
  the reason is shown and nothing is asked, as nvim asks only when a client can rename. The default is the
  `<cword>` because no `textDocument/prepareRename` is sent (`rename.prepareSupport` is `false`), so a server
  offers no `prepareProvider` and nvim takes the same path. Deviations: the prompt keeps no `@` history
  (`<Up>`/`<Down>` recall nothing), and a name the prompt gives may hold blanks, which `:rename {new}` refuses
  as a malformed command (the server validates the name either way). nvim's `input()` blocks, so in
  `:rn|w` the `:w` runs after the answer; ruse's prompt does not block the `:` line, so the rest of the line
  (`|w`) runs before the prompt is answered. Resource operations in a rename (create,
  rename, delete a file) are still declined whole (#1014): applying them is decided by
  [RFC-0048](../rfc/accepted/RFC-0048-lsp-resource-operations.md) (D-090). Slice 1 (#2365) parses them in
  order and plans the edit (see Resource operations below); slices 2-4 apply create, rename and delete.
- **Slice 5 (landed):** completion — the first **floating** overlay (a cursor-anchored popup menu / pum, vs
  the bottom-panel overlays). In Vim/Native **Insert** mode `<C-x><C-o>` (authentic Vim omni; a frontend
  two-key prefix `pending_omni`, gated to non-Emacs) requests `textDocument/completion`; `parse_completion`
  normalizes both `CompletionList`/`CompletionItem[]` (insert = `textEdit.newText` → `insertText` → `label`;
  snippet items keep their body, see Completion snippets). The pum is drawn into the cell grid at the cursor
  (`cursor_cell` anchor, flips above when it would overflow) — the existing diff emits it and repaints the
  covered cells on dismiss. `<C-n>/<C-p>`/`↓↑` move, `<CR>/<Tab>` accept (a single edit replacing the typed
  identifier prefix via `Workspace::apply_edits`, staying in Insert; the prefix is recomputed from the
  current bytes at accept time, so keys typed since the last reply are replaced too, #1932; `<C-y>` accepts too, #2522), `<C-e>` ends completion inserting nothing, `<Esc>` ends it and Insert mode, typing a non-word key dismisses (the key table, #2522, below). Verified
  end-to-end (the `live_lsp_pipeline` smoke asserts ≥1 real item).
- **Slice 6 (landed):** references (`:references` / `:refs` / `:ref`) — `textDocument/references` at the cursor
  → `parse_locations` (every `Location`/`LocationLink`; `parse_definition` is now `parse_locations(..).next()`)
  → a **references picker** (`ui/ref_picker.rs`, a `Picker<(uri,line,char)>` reusing the F-004/F-013 overlay
  infra) listing `relpath:line:col: text`, where `text` is the source line at the location with its leading
  spaces and tabs dropped (the quickfix window's `skipwhite`; trailing blanks stay, control characters show
  as spaces, and at most 200 characters are kept), as nvim's `vim.lsp.buf.references()` puts the line in each quickfix entry's text
  (`locations_to_items`) and the quickfix window drops the blanks (#1019). The line comes from the buffer
  holding the file when one is open (unsaved edits show, as nvim reads a loaded buffer), else from the file
  on disk. The lines are gathered per file in one walk over its bytes that stops after the last line asked
  for; an open buffer is read in place, and a file's bytes are dropped before the next file is read, so only
  the picked lines outlive the walk. Only a regular file of at most 8 MiB is read (a FIFO or device would
  block the editor), and a file that cannot be read shows the position alone. The reads are synchronous on
  the UI thread, once when the picker opens: a file on a stalled network mount can still block the editor,
  as opening it would. A server may name a file outside the trusted roots; its line is read for the row as
  nvim reads it. That is a low risk: nothing runs, the text is only shown, and a jump would open the file
  anyway. The query filters on
  the text too. Enter jumps to the selected location (same file → move; other file →
  `open_file_into_buffer` then move — the goto path, run INLINE in the picker's accept since the `spans` borrow
  is already released post-render); Esc closes. The picker is OPENED after render (setting it mid-frame would
  clash with `cmd_line`'s borrow — deferred via `pending_refs`, like `goto_jump`). Verified end-to-end.
- **Slice 7 (landed):** code-actions (`:codeaction`; `:ca` is nvim's `:cabbrev`, #609) — `textDocument/codeAction` at the cursor with a
  reconstructed `context.diagnostics` (the normalized `Diag`s overlapping the cursor, round-tripped to LSP via
  `Severity::to_lsp` + `byte_to_lsp_pos`, so the server offers their quickfixes alongside assists) →
  `parse_code_actions` (see Command code actions) → an **action picker** (`ui/action_picker.rs`, a `Picker<CodeAction>`) listing titles;
  Enter applies the selected action's `WorkspaceEdit` via the shared multi-file `apply_workspace_edit` (the
  same path as rename). An action whose edit creates, renames or deletes files stays in the picker (its edit
  is `WorkspaceEdit::Resources`): picking it plans the edit, runs neither its edit nor its command and warns
  `lsp.edit_refused` with the planner's reason, so the user learns why nothing happens (#1014, RFC-0048). The
  live smoke asserts an actionable code action comes back.
- **Coordinator (2026-08-20, #306):** all app-side LSP orchestration now lives in `app/lsp_coordinator.rs`
  (`LspCoordinator`) — the session loop just calls its methods. `lsp/` stays the pure client. Future LSP work
  goes in the coordinator. Module map (`app/lsp_coordinator/`, #2411): the root file holds the struct, its
  constructor, buffer forgetting and request targeting; `trust.rs` the trust gate and file placement
  (`:trust`/`:untrust`, `Place`, the project-root walk, the refusal notices); `requests.rs` `LspKind`, the
  pending table, send/cancel, the freshness rule's counters and the request tasks; `solicit.rs` the command
  windows and stashed server edits (#1937, #2249, #2256); `sync_poll.rs` the pass phases (pass state,
  phase order, deadlines and retirement), with `sync_poll/sync_phase.rs` the sync phase (spawn, `didOpen`,
  the moved-document check, the environment notice) and `sync_poll/ingest.rs` the reply dispatch and failure
  reports; `doc_sync.rs` the
  text sync; `supervisor.rs` server supervision; `completion.rs`, `diagnostics.rs` + `diag_store.rs`,
  `navigation.rs`, `ex_requests.rs`, `workspace_edit.rs` and `deferred.rs` one reply family each;
  `resource_ops.rs` the resource-operation planner (RFC-0048).
- **Diagnostics list (landed):** `:diagnostics` / `:diags` / `:diag` opens a picker (`ui/diag_picker.rs`) over
  the FOCUSED buffer's collected diagnostics — rows `line:col [E/W/I/H] message`; Enter jumps to the
  diagnostic's byte offset. No server round-trip (reads the already-stored model). *Workspace-wide* (all open
  buffers) needs a per-buffer bytes API to map each publish's UTF-16 ranges → that buffer's bytes (the
  coordinator only has the focused snapshot today) — deferred, as is multi-SOURCE merge (LSP + tree-sitter +
  compiler) by namespace.
- **Completion live-filter (landed):** while the pum is open, a word char / `<Backspace>` edits the buffer
  AND keeps the pum open. Once the edit syncs (`refilter` flag → `refilter_completion` in the pass's apply
  phase), a complete list is filtered by the new prefix on the client, from every item of the reply (a
  `<Backspace>` brings back the items a longer prefix hid), and nothing is sent; an `isIncomplete` list is
  filtered the same way and also asked for again (`triggerKind` 3, `TriggerForIncompleteCompletions`), one
  request per pass, which cancels the one in flight (#2362, as nvim's `vim.lsp.completion`; nvim also
  debounces that re-request by the server's round-trip time, which ruse does not: a typed burst already
  goes as one pass, #2184, a deviation recorded in [parity/neovim.md](../parity/neovim.md)). Until the
  reply replaces it, the menu shows the old items the new prefix keeps (#2459, as nvim v0.13.0's pum
  narrows while the re-request is in flight); a key that leaves none hides the menu, which stays live
  (a `<Backspace>` shows the items again and a reply opens it), as nvim hides its pum and goes on with
  completion. An incomplete reply that matches nothing opens the menu hidden in the same way.
- **The completion key table and its state (#2522):** one owner each. The state is the coordinator's:
  the menu (`completion`, nvim's Insert-mode completion, live while it exists, shown or hidden) and the
  latest reply's `isIncomplete` (`auto.incomplete`, nvim's `Context.isIncomplete`), which outlives the
  menu until completion ends (`<C-e>`, `<C-y>`, `<Esc>`, an accept, leaving Insert mode or the buffer,
  `<C-o>` too when its command comes in the same batch, or a complete reply), and until a reply to the
  latest request is not shown off its row, or fails (`reply_not_shown`): nvim's reply callback clears
  `Context.isIncomplete` before it checks the row. Only a shown reply sets it. The keys are one table, `on_completion_key`, the same whether the menu shows items or
  none, probed against nvim v0.13.0 (`completeopt=menuone,noinsert`): `<C-n>`/`<C-p>` move a shown
  selection and do nothing on a hidden menu; `<Down>`/`<Up>` move a shown selection only; `<C-e>` ends
  completion inserting nothing; `<CR>`/`<Tab>`/`<C-y>` accept a shown item, and `<C-y>` with nothing shown
  ends completion and is typed; `<Esc>` ends completion and
  Insert mode in one key; a keyword char or a `<Backspace>` (`<C-h>`) at or after the start live-filters;
  any other key ends the menu and goes on as typed. What a typed key asks of the server is nvim's
  `InsertCharPre` handler, `note_typed_key`: while the list is incomplete, a typed char (`<Tab>`, space,
  `.` included) asks again and the reply lists every item at an empty prefix (`foo.wi<Space>`); with the
  menu ended that goes on only under `lsp.completion.autotrigger`, as nvim's handler exists only with it.
  A delete or a cursor key under a request in flight asks again at the new text while the cursor stays on
  the request's row, since ruse drops a reply the buffer moved past (D-080) where nvim shows it; a reply
  dropped on that row is asked again for the same reason, and one dropped off it ends the context. The
  deviations left are recorded in [parity/neovim.md](../parity/neovim.md).
  A response is taken (`take_completion`) only when it is the LATEST request (`completion_req` id), the
  buffer is still at the revision it was requested at (D-080 `Exact`) and the buffer it was requested for
  (`completion_doc`) is focused and in Insert mode; leaving Insert (`<Esc>` before the reply) or focusing
  another buffer drops the in-flight request on the next tick (#1921, as nvim's `vim.lsp.completion` drops
  a reply outside Insert). A taken response is read on the pool (#2353); when the loop takes the read
  (`open_from`), the menu opens only if the request is still the latest, its buffer still focused in
  Insert mode, and the cursor still in the word it completes (the keyword run before the cursor starts
  where it did when the response was taken; keys typed into the word since refilter it, keys that left
  it drop the reply). The pum then refreshes against the prefix typed by then, preserving the selected
  item by label; no matches closes it, and so does an empty prefix at the trigger unless it follows a
  server trigger character (#1018). `ingest_completion` is the same checks and open done at once, for
  the tests without a pool. Non-word keys still dismiss.
- **Backspace and the completion start (#1998, intentional divergence from nvim):** the completion's start
  is the start of the keyword run (`\k*`, Vim's keyword class: XID letters, CJK, Hangul, not only ASCII;
  nvim's `\k*$` boundary, #2338) before the cursor, the span an accepted item
  replaces (recomputed from the bytes, #1932; `textEdit.range` is not used). `<Backspace>` live-filters
  while the cursor stays at or after that start: at the start itself the pum lists every item the server
  returns there, unfiltered. That is intentional, but a large server can return thousands of items at that
  point. A `<Backspace>` with the cursor AT the start would go before it, so the pum closes first and the
  key deletes as typed; past that point the items would replace text that is no longer the word they were
  requested for (`foo.wid` Backspaced to `foo` would otherwise offer to replace `foo`). nvim v0.12.7
  (`ins_compl_bs`) ends completion earlier, on any Backspace into the text typed before the trigger:
  `wid<C-x><C-o><BS><CR>` gives `wi` and a new line in nvim and `width` in ruse. ruse keeps filtering
  there because the items still have a word to replace, as completion UIs that filter as you type do;
  past the start both end completion. A keyword char live-filters whatever its script (#2338); any
  other key dismisses. Insert keyword completion (`i_CTRL-N`/`i_CTRL-P`, `<C-x><C-n>`,
  `<C-x><C-l>`) has no live filter: it is a cycle the engine ends on any key that is not a cycle key,
  Backspace included, so it never outlives a Backspace before the start, and the text a Backspace leaves
  matches nvim (fixtures `i1998_ctrl_n_bs*`). nvim keeps that completion going after a Backspace inside
  the completed word; ruse does not yet (#2336).
- **Completion snippets (landed, slice 1):** a snippet completion item (`insertTextFormat == 2`) keeps its
  raw body (`parse_completion` sets `CompletionItem.snippet`); accepting it runs the pure `lsp/snippet.rs`
  `expand(body, env) -> {text, cursor}` over the LSP 3.17 snippet grammar (`$N`/`${N:default}`/`$0`/choices/
  escapes/variables/transforms; a `${` nested more than `MAX_NESTING` = 64 levels deep is kept as literal text,
  so parser depth is bounded, #1925), inserts the plain `text`, and lands the cursor at the FIRST tabstop. A
  choice inserts its first option. A transform (`${N/re/fmt/opts}`, `${VAR/re/fmt/opts}`) is parsed and dropped
  (#785): a tabstop transform renders nothing (and is never filled, copied to or landed on, #2359), a
  variable transform renders the untransformed value
  (applying one needs a JavaScript-regex engine; nvim's `vim.snippet` drops variable transforms too, and its
  grammar refuses a tabstop transform). Variables read `env`, nvim's known set:
  `TM_SELECTED_TEXT` (always empty in Insert), `TM_CURRENT_LINE` with the replaced prefix removed,
  `TM_CURRENT_WORD` as nvim's `<cword>` (the word at the cursor, else the next word on the line, else the next
  non-blank run), `TM_LINE_INDEX`/`TM_LINE_NUMBER`, `TM_FILENAME`/`TM_FILENAME_BASE`/`TM_FILEPATH`, and
  `TM_DIRECTORY` as the full directory (the spec and nvim 0.13; nvim 0.12, the pinned oracle, gives the last
  component). An empty value falls back to the default. An unknown variable renders its default if it has
  one, else its NAME as a placeholder tabstop numbered one past the highest tabstop so far (the spec's rule,
  nvim's numbering; nvim also ignores a default there). Text that does not match the grammar (`${}`, `${1x}`,
  an unterminated transform or choice) renders literally from its `$`, as VS Code's parser backtracks.
  Parsing stays linear and never panics (proptest-covered): a transform's regex scan stops only at an
  unescaped `/` and its format scan at the next `/`, `$` or `}`, so each scan is tied to its own `/`s; a
  failure never re-parses a nested body. Text expanding past `MAX_EXPANSION` (1 MiB, e.g. `$TM_CURRENT_LINE`
  repeated over a minified line) inserts the raw body instead.
- **Completion snippets, slice 2 (landed, #1017): tabstop navigation.** `expand` also reports every tabstop's
  byte range in the text (`Expansion.tabstops`: a placeholder covers its default, a choice its first option,
  an unknown variable its name, a bare `$N` its mirror's copy (see Mirrors) or nothing; a nested one follows
  the placeholder holding it). An
  accept whose text has a numbered tabstop starts a snippet session (`app/snippet_session.rs`; the keys and
  mode changes in `app/session/snippet_keys.rs`): the coordinator only reports where the snippet went
  (`AcceptedSnippet`), and the session issues the mode commands, recorded, so a trace replays them. The
  snippet's range and each tabstop are byte anchors in their own namespace, `anchor_ns::SNIPPET` (RFC-0040
  R5); the session owns exactly that namespace in its buffer (the frame's leak check counts it) and clears
  it when it ends. The behaviour is nvim v0.13.0's `vim.snippet` (`runtime/lua/vim/snippet.lua`, probed with
  the pinned nvim):
  - **Landing.** The accept jumps to the first tabstop. A non-empty one is selected in Select mode with the
    cursor at its start (nvim feeds `<Esc>`, `v`, `o`, `CTRL-G`), and the black-hole register is armed
    (nvim's `<C-r>_`), so typing over a placeholder replaces it and leaves the registers alone. An empty
    tabstop is an Insert landing. The final tabstop is `$0`, or the snippet's end when the body has none;
    landing there leaves the cursor in Insert and ends the session. A body with no numbered tabstop starts
    no session (the cursor goes to `$0`, as in slice 1).
  - **Keys.** In Insert or Select, with no prefix pending, `<Tab>` goes to the next tabstop by number
    (`$1`, `$2`, …, then `$0`) and `<S-Tab>` to the previous; `<S-Tab>` at the first is not taken, as
    nvim's mapping then falls back to the key. A number with several occurrences lands on the first in the
    text. The completion pum keeps `<Tab>` while it is open (it accepts the item); nvim's mapping jumps even
    with its menu open, but nvim accepts with `<C-y>`, not `<Tab>`.
  - **The range invariant (#2441, #2442).** For a flat snippet (no nested tabstop, transform, repeated
    placeholder of one number, or undo within the session), after every key each tabstop's range is
    exactly the text that belongs to it in snippet order: the current tabstop holds what was typed in it, every other
    occurrence of its number a copy of that, and every other tabstop its own text, in its place between its
    neighbours. Text inserted at an offset two ranges share belongs to the one it was typed or copied into.
    Two parts keep it. *Gravity, for typing:* on each jump the anchors are made again with biases close to
    nvim's `Session:set_gravity`: every occurrence of the current number grows from both ends, except
    that one starting where an earlier one ends starts after the text typed there; any other tabstop's
    edge keeps its place up to the current tabstop's start and moves after it, and at that start it moves
    only when the tabstop comes after an empty occurrence there (`${1}${2:x}` with `a<Tab>q` is `aq`, as
    in nvim; an enclosing tabstop keeps the text). *Placement, for copies:* a mirror copy is an edit at the
    offsets the typing biases were chosen for, and a shared offset cannot be right for both, so after
    each copy the occurrences of the current number, and every tabstop with an edge where a copy starts
    or ends, are made again by snippet order (an edge where a copy ends goes past it; one where it starts
    stays before it unless its tabstop comes after that empty occurrence), and the cursor stays where the
    text was typed. Nesting, transforms, repeated placeholders and undo are outside what is checked:
    their ranges follow the same rules but carry no such guarantee. A model test (`snippet_keys::model`)
    drives random flat snippets (placeholders, empty
    tabstops, touching and separate mirrors, up to four numbers) with typed text, `<BS>`, `<Tab>` and
    `<S-Tab>`, and checks every occurrence against the text typed in its tabstop, and the cursor and mode.
  - **Mirrors (#2359).** A bare tabstop (`$N`, `${N}`) renders the text of the first placeholder (or
    choice) numbered `N`, before or after it in the body: `${1:foo} $1` and `$1 ${1:foo}` are `foo foo`
    (`expand` runs a second pass with the first pass's placeholder texts; with none, or an empty one, the
    mirror is empty). The jump lands on the first occurrence in the text, mirror or placeholder. After each
    key that changed the text, every other occurrence of the current number is set to the current
    tabstop's text, as nvim's `TextChanged`/`TextChangedI` handler does: one `ex_edits` batch, recorded, so
    a trace replays it, with the workspace's origin, so it joins the undo step of the text typed (nvim:
    `bar<Esc>u` gives back `foo foo` in one step). A bracketed paste is copied as typing is. Only the
    current number is copied: after `<Tab>` the
    old tabstop's mirrors keep their text (`${1:a} ${2:b} $1 $2` with `X<Tab>Y<S-Tab>Z` is `Z Y Z Y`).
    Text typed into a mirror itself is overwritten by the next copy, as in nvim. Occurrences that touch
    (`${1:a}$1$1`) keep apart and all take the text (`xy` gives `xyxyxy`, #2441), and so do empty mirrors
    at one offset and a tabstop between touching occurrences (the range invariant above; the cursor's
    placement is recorded). nvim loses the touching copies (`xya`), a deviation. A mirror that overlaps
    the current tabstop (inside its own placeholder, `${1:a$1}`) and a transform are not copied to, and a
    transform is never landed on (`${1/x/y/} ${1:foo}` selects `foo`). A number with more than
    `MAX_MIRRORS` (64) mirrors is not kept in sync at all, its mirrors keeping the text they were expanded
    with: each copy costs the key time, and the undo step space, in proportion to the mirrors, and a server
    item may repeat `$1` up to the expansion cap (about 500 000 times); real snippets repeat a name a
    handful of times. The anchor sweep reads each anchor's shift from summed deltas, so one batch of many
    edits costs it no more than one walk. Two
    things go beyond nvim, whose expand fails on them: two placeholders of one number (the first's text
    fills the mirrors, and the first is landed on; the second becomes a copy on the first key), and a
    mirror nested in a placeholder.
  - **Indentation (#2359).** The expanded text is laid out at the cursor line (`snippet::indent`), as
    nvim's `vim.snippet.expand` does: every line after the first starts with the cursor line's leading
    whitespace (the line without the replaced prefix, copied as it is), and with `'expandtab'` each Tab of
    the text becomes `'shiftwidth'` spaces (nvim's `append_to_snippet`; `if x {\n\t$1\n}` after `    foo`
    gives `    \t` and `    }`). The cursor and the tabstops move with their text: a tabstop at a line's
    start starts after the indent. A text the indent would grow past `MAX_EXPANSION` is inserted as it is.
  - **Highlights (#2359).** While the session lasts, every tabstop that covers text (placeholders,
    choices, mirrors) is painted in reverse video, the Visual selection's look, in every window on its
    buffer: nvim's `SnippetTabstop` and `SnippetTabstopActive` both link to `Visual` by default, so the
    current tabstop looks like the others there too. ruse has no `:highlight` groups to restyle them by;
    when it gets them, the two names are the ones to add. An empty tabstop shows nothing, as an empty
    extmark range does. The frame gathers the ranges from the session (`SnippetSession::highlights`) into
    the buffer's `DocDecor::snippet_hl`, sorted and merged, so a painted cell finds its range by binary
    search however many tabstops the snippet has.
  - **End.** Besides `$0`, the session ends after a key that leaves it not holding (nvim's autocommands): the
    focused buffer is another one (`BufLeave`), the mode is Normal outside an `i_CTRL-O` command
    (`ModeChanged` `i:n`/`s:n`: `<Esc>`, and a `<BS>` over a selected placeholder), in Insert or Select
    the cursor is outside the snippet or on no numbered tabstop (`CursorMovedI`: moving off the current
    one ends it), or the snippet's text is gone (its range empty after an undo, or its anchors replaced by
    `:e!`). One difference: after `<C-g>` (Select to Visual) and then `<Esc>`, nvim keeps the session (it
    ends only on `i:n` and `s:n`, not `v:n`); ruse ends it, as it ends on any return to Normal.
  - **Beyond nvim.** A tabstop nested in a placeholder (`${1:a ${2:b} c}`) is visited in turn, as VS Code
    does; once the placeholder holding it is typed over, its anchors sit inside the deleted text, so it is
    skipped. nvim keeps only the top-level tabstops (`expand` walks the top-level children) and did not
    expand that body in the probe.
  - **Deviations.** A choice (`${1|a,b|}`) shows its first option (slice 1), and the landing selects it;
    nvim inserts nothing and offers the options in a completion menu. A snippet accepted while another is
    active ends the outer session; nvim stacks sessions and resumes the outer one.
  - **Not done.** Tabstop transforms (`${1/re/fmt/}`), which show the tabstop's text through a
    JavaScript regex, stay dropped: they render nothing and are not copied to (nvim's grammar refuses them);
    the choice menu; nested sessions (see Deviations); and `<Tab>`/`<S-Tab>` yielding to a user mapping,
    which waits on user `:imap`/`:smap` (nvim's jump keys are default mappings a user can replace).
  - **Profiles.** Vim and Native only. The Emacs profile has no completion trigger (`<C-x><C-o>` is not an
    Emacs key and `on_omni_key` refuses it), so no snippet is ever accepted there and its `TAB` is
    unchanged. An Emacs snippet binding (yasnippet's `TAB`/`S-TAB` over fields) waits on
    an Emacs completion entry point.
- **Completion resolve (landed):** `completionItem/resolve` fills the extras servers omit for latency. The
  SELECTED pum item is lazily resolved (gated on it carrying a `data` field — the capability signal; no `data`
  ⇒ used as-is) when the pum opens / selection moves; the response (guarded by `resolve_req` id + revision +
  a still-valid index) merges `detail` + `documentation` +
  `additionalTextEdits` via the pure `apply_resolve` — which NEVER touches `insert`/`snippet` (no duplicate
  insert). On accept the item's `additionalTextEdits` (auto-import) are applied WITH the insert as
  one `Lsp` transaction (one undo step), the caret shift-corrected for imports landing above it. One
  `additionalTextEdits` entry that cannot be read (with the item or from its resolve) refuses the accept
  whole: nothing is inserted and the status says `completion refused: the server sent an additional edit
  that is not a well-formed text edit` (`lsp.edit_refused`), D-093's rule for a formatting reply (#2560).
  **Deviation from nvim v0.13.0** (probed): nvim inserts the word, then `apply_text_edits` throws on the bad
  edit before applying any, so the word stays without its import and an error is shown.
  `apply_resolve` + `ingest_resolve` are mock-tested. LSP 3.17 scopes `additionalTextEdits` to the completed
  document (a `TextEdit[]` with no URI), so there are no cross-file ones to apply: an edit elsewhere can
  only come from the item's `command` through a server `workspace/applyEdit`, and a completion item's
  `command` is not run (below).
- **Completion docs, triggers and accept-time resolve (landed, #1018).** Judged against nvim 0.13.0's
  `vim.lsp.completion` (`runtime/lua/vim/lsp/completion.lua`) and its `'completeopt'` `popup` info window
  (probed in tmux).
  - **Docs panel.** The selected item's `documentation` (with the item, or merged by its resolve) shows in a
    bordered box beside the pum (`chrome::paint_docs`), its top border on the pum's, as nvim's info window
    sits beside its menu: to the right when the text fits there or the right is the wider side, else to the
    left; wrapped by cell at the room left (nvim wraps its info window the same way) and cut at the text
    rows' bottom. Plain text, as advertised (`documentationFormat: plaintext`); a server's Markdown shows
    as its source text. Deviation: nvim's info is the `detail` (as a code block) above the documentation
    and its menu shows no `detail`; ruse's pum row already shows `detail`, so the panel holds the
    documentation alone, and an item with `detail` but no documentation shows no panel.
  - **Trigger characters.** `LspClient` keeps the server's `completionProvider.triggerCharacters` from its
    `initialize` reply. With `lsp.completion.autotrigger` (off by default, as nvim's `autotrigger`), a
    trigger character typed in the Vim profile's Insert mode arms a request (`note_typed_key`), sent by the
    next pass once the character is synced and only if the text before the cursor still ends with it
    (`send_typed_trigger`), with `context.triggerKind` 2. nvim waits 25 ms and keeps the latest of a burst;
    ruse's pass is the debounce. `<C-x><C-o>` sends `triggerKind` 1. An empty prefix right after any of the
    server's trigger characters lists every item, `<C-x><C-o>` included (`foo.<C-x><C-o>`, the #1998
    review); elsewhere an empty prefix at the trigger still closes. Deviation: nvim does not autotrigger
    while its pum shows a complete list (`on_insert_char_pre` returns), so `a.b<pum open>.` stays closed there; ruse
    closes the pum on the `.` as before and requests anew, so a member chain completes at each dot.
    Emacs profile: not affected (no completion entry point there).
  - **Accept waits for resolve.** nvim resolves at `CompleteDone` when the item carries no
    `additionalTextEdits` and applies the reply's edits whenever it arrives, as a separate change after
    any keys typed meanwhile, with no freshness check. ruse instead holds the accept. `<CR>`/`<Tab>` on
    an item that carries `data` and is unresolved first makes sure a resolve is out at the current
    revision: one in flight from an older revision (a key was typed after it went out) would fail the
    `Exact` check, so, like one never sent or one that failed, it is asked again (`pending_resolve`, sent
    by the next pass at the revision the hold freezes), as nvim resolves at accept. While that resolve is
    in flight or about to be sent (`resolve_due`), the accept sets `AutoState::held` to now + 500 ms
    (`RESOLVE_WAIT`; a debug build reads `RUSE_DEBUG_RESOLVE_WAIT_MS`), cancels a refilter request in
    flight (#1021) and sends none. While held, the event loop queues each event it reads (a resize
    aside) as read-ahead input (`breakcheck::push`), the one FIFO the CTRL-C check, the recovery prompt
    and the ingest's input check (#2237) already share, instead of handling it, and runs a pass per
    event. `post_render` finishes the accept (`finish_held_accept`) once the item is resolved (an
    `Exact`-fresh reply, the buffer unchanged since the keys are held), its resolve can no longer come
    (error, dropped, server gone), or the wait ran out, which accepts the item as it stands; if what ran
    before it in that pass (a goto, a server edit) left Insert mode or the buffer, the pum closes
    instead. A finished accept makes the loop run another pass before it reads a key, so the accept is
    painted at once and the queued input runs against a fresh frame (#1018 review), then goes in, in
    order. The word and the resolved edits are one transaction, so one undo step. A key that reaches the
    pum while held (a headless run, which feeds keys without the event loop) finishes the accept first.
  - **Replace mode.** nvim's `autotrigger` runs on `InsertCharPre`, which Replace mode fires too; ruse
    arms a trigger in Insert mode only, since its pum lives in Insert mode alone (a reply outside Insert
    is dropped, #1921). A deviation, not yet worth a Replace-mode pum.
  - **Not done here** (proposals): running a completion item's `command` (nvim's `exec_cmd` after the
    edits, the only route to a cross-file edit, which would then follow the server edit scope below; it
    needs `executeCommandProvider.commands` checked, rust-analyzer's are client-side
    `triggerParameterHints`); replacing from the item's `textEdit.range.start` (nvim's
    `adjust_start_col`); rendering Markdown documentation.
- **Command code actions (landed):** an action with a `command` (not just an inline edit) is now kept by
  `parse_code_actions`; accepting it applies any inline edit AND fires `workspace/executeCommand`. Its effect
  returns as a server→client `workspace/applyEdit` request, which the client now SURFACES (`Incoming::ApplyEdit`)
  instead of null-replying: the coordinator stashes it, applies the TEXT edits (`apply_workspace_edit`, one
  `Lsp` transaction per file) in `apply_pending`, then `respond`s `{applied}`. **Trust posture:** apply text
  edits only (an edit with file operations is planned and declined whole, #1014, RFC-0048), NO process execution, `executeCommand`
  fired ONLY for a user-selected action (never auto). The edit scope is below.
- **Server edit scope (#1937):** the client advertises `workspace.applyEdit: true` and applies a server
  `workspace/applyEdit` only when it answers a user action: an `executeCommand` the user triggered (a
  selected code action) has its window open on that server. **The window (#2249)** is per command and
  per client, kept on the coordinator across passes (`LspCoordinator::solicits`): it opens when the command
  is sent and outlives the command's reply, because a server may send the edit after its reply and the
  ingest budget (8 ms a pass, RFC-0038) may end a pass between the two. An edit is tied to the commands
  written to the server before it arrived (#2432): `applyEdit` names no request, so the tie is wire
  order. Each window records the count of messages the server's reader had queued when the command was
  written to the server's stdin, not when it was queued (#2526): a command is held until `initialize` is
  answered (#2366) and may wait in the write queue, so the writer thread reads the count just before it
  writes the command (`LspClient::request_stamped`, `Polled::written`, `Solicit::after`, which is unset,
  and answered by nothing, until then). Each edit carries its arrival index (`Polled::apply_edits`); an
  edit that arrived before a command was written was written by the server before it could read the
  command, so it never answers that command. A late edit of command A, still queued when the user
  runs command B, is judged by A's window and versions, not B's. Among the windows it can answer, an edit
  answers the oldest of its server not yet replied to (servers send a command's edit before its reply),
  else the oldest replied to without an edit. An edit that arrives after B was sent, while A's replied
  window is still open, is attributed by that order: nothing on the wire says which command it answers. A window closes after the poll (one message under the scheduler, every
  queued message under the `RUSE_SCHED=tick` drain-all ingest) in which both its reply (a result) has come
  and an edit has been taken in, in either order; after the poll that took an error reply (`Polled.errors`,
  which retires the request and reports a failed command: a failed command solicits nothing more); when
  its server is retired (`fail_requests`, a window with no request pending included); and, replied to
  without an edit, at the first pass start that finds its server's ingest lane empty
  (`LspCoordinator::expire`, run before the ingest, whatever the time). Closing after the poll keeps an
  edit that arrives in the same poll as an error reply (the drain-all ingest loses their order) answering
  the user. So a reply taken in during a pass keeps its window for the rest of that pass and for every
  later pass whose start finds the lane still holding messages: an edit the server wrote right behind its
  reply is queued behind it and still answers the user. **Remaining race:** a server that writes the edit
  in a later write of its own, after a pass start found its lane empty, has it declined as unsolicited.
  **Deadline (#2010):** a pending `executeCommand` is also retired, unanswered, 120 s after it was sent
  (`EXECUTE_COMMAND_DEADLINE`, unmeasured, RFC-0038's budget table; `LspKind::deadline` declares it per
  kind, the other kinds' since #2362, above): each pass, before its ingest, retires
  the due ones (`LspCoordinator::expire`, `sync_poll.rs`), cancels their tasks (`sched.task.cancelled`,
  reason `deadline`), closes their windows, and shows `command timed out: no reply from <server> in 120 s;
  a later edit from it is declined` as an error with code `lsp.request_timeout` (D-082, RFC-0041). The
  deadline applies only to a command never replied to. A command written to a server whose
  ingest lane still holds messages is not retired: its reply or edit may be queued there, arrived in time
  but unread (the shared ingest budget, a blocked or stopped loop); it expires in the first pass that finds
  the lane empty. An applyEdit taken in after that is unsolicited and declined; a late reply finds no
  pending entry and is dropped. **Freshness (#2256, D-080):** a command's window records, per document
  open to that server's client instance when the command was sent, the path its URI decodes to and the
  version last sent (`Solicit::sent`); a solicited edit carries the versions of the command it answers. An
  entry that names no version (the `changes` map, a null version, or one below 1) is judged by its own
  file (`workspace_edit::unversioned_fresh`): an entry for a document the server had open is given the
  version recorded for it and must still match, as a versioned entry must (`version_matches`: still the
  text last sent, at the version last sent or an earlier one only a heal followed (a heal sends the same
  text at a new version, #2318), and the buffer unchanged since), under `Exact` (RFC-0039's solicited `applyEdit` row;
  counted under the consumer `lsp.execute_command`). When any judged entry fails, the edit is declined
  whole (RFC-0039 OQ-3): the server is replied `{applied: false, failureReason: "an entry names no
  version, and its document changed since the revision the server had when the command was sent"}`, and
  the user is shown `declined a server edit: the buffer changed since the command was run; run it again`
  as a warning with code `lsp.edit_stale`. An unversioned entry for a file the server did not have open
  (not open in ruse, or opened after the command) is not judged, as nvim leaves it. A versioned entry is
  judged by its version (#1927), so an edit the server computed after the user's later changes
  still applies. A code action with an inline edit and a command syncs every document open to that server
  whose text moved (each file the inline edit changed, focused or not) before it sends the command (as
  nvim's `Client:request` flushes pending changes), so the command is computed against, and its window
  records, the text the user sees. **Divergence from nvim v0.13.0 (the pinned oracle,
  `spec/parity/upstreams.yaml`) and Helix:** both apply an unversioned server edit to the buffer as it is
  when it arrives (nvim `runtime/lua/vim/lsp/util.lua:407-418`, `apply_text_document_edit`, checks only a
  non-null version; Helix's `apply_text_edits` checks only `Some(version)`), so an edit computed against
  older text lands at stale positions; ruse declines it and
  the user reruns the action. The deadline lives on `Pending`, read from `Instant::now()` (passed in, so
  tests give the time), not on the task record with an injected clock as `scheduler.md` sketches. The loop's timer (`wake_ms`) includes the nearest
  deadline, so the report shows while the editor is idle. The server is sent `$/cancelRequest` (RFC-0038
  slice 4, #1021), as nvim's `request_sync` cancels on its timeout. A command's timeout is always shown, as
  an error; the other kinds' are warnings shown once per hung server (#2362, above). An unsolicited edit (nothing user-triggered pending) is declined — reply `{applied: false,
  failureReason}` and a one-line status notice — and nothing is opened. There is no confirm prompt yet
  (a follow-up). Every `WorkspaceEdit` (server applyEdit, rename, code action) also has a root check: an
  entry for a file outside the working directory and the user's trusted roots (`trust::file_in_roots`, the
  roots of the trust gate) declines the edit whole before any file is opened (#2418); an applyEdit so
  declined replies `applied: false` with the reason and `failedChange`. **No command allowlist:** the command a
  server offers in a code action is the server's own, run only when the user picks that action, so an
  allowlist of command names would only restate the server's list (and need upkeep per server) without
  narrowing what an edit may touch; the scope that matters — when an edit may arrive and which files it may
  change — is enforced by the user-action correlation and the root check instead. **Divergence from nvim
  0.12.6:** nvim's `workspace/applyEdit` handler applies every server edit, solicited or not, to any file
  the URI names, and replies `applied: true` unless applying throws. ruse declines an edit that answers no
  command the user ran and declines one that names a file outside the trusted roots, because the edited buffers become
  modified buffers a later `:wa` writes, and a server may compute edits from project configuration the
  user never reviewed.
- **Text-only edits apply whole (#2418, D-093, `failureHandling: "textOnlyTransactional"`):** a
  `WorkspaceEdit` with text only (a rename reply, a picked code action's inline edit, a solicited server
  `applyEdit`) is checked whole before any buffer changes, then applied whole. `check_workspace_edit` first
  runs the checks that need no buffer on every entry, so an edit they decline opens no file: a local file, inside
  a trusted root and outside the protected set (`text_target_in`, over the `FsProbe` the resource planner reads,
  so a remote agent can run it where the files are), a versioned entry at the version last sent, and no entry
for a URI only displaced buffers hold (#2583). Then each
  entry's buffer is found (the one whose text the server holds, #2323) or its file opened, and checked: it
  opened, it is `'modifiable'`, and its edits are a batch the core takes (`ruse_core::batch_applies`, the check `EditorState::apply_edits`
  makes, split out) against the text they will meet. For a file named by two entries, the second is checked
  against the text the first leaves, applied to a scratch `EditorState` with the same caret gravity. The first
  entry that fails declines the edit: nothing changes (a file opened before the failing entry stays open, as a
  buffer), the status says `declined a server edit: change N (edit src/b.rs) <why>` (`lsp.edit_refused`),
  and a server `applyEdit` is replied `{applied: false, failureReason, failedChange: N}`. A declined code
  action's command is not run. The apply phase (`apply_checked`) cannot meet a check-phase failure, as
  nothing else runs on the loop between the two; if it ever did, it stops there and says so (`abort`). An
  entry with no edits changes nothing and is not checked. A `TextEdit` without a `range` of whole-number
  positions or a string `newText` makes its entry unreadable (`Change::Malformed`), which declines the edit;
  a formatting reply with one is refused whole too. Every `documentChanges` entry keeps its place in the
  parse, so `failedChange` is the index the server sent (the `changes` map has no order: its URIs are taken
  sorted). Undo: one edit's entries for one buffer are one `Lsp`-origin undo step there, whatever their
  order or form (#2561, as nvim), and no step spans buffers. A `'readonly'` buffer does not decline the edit, as in nvim: it is edited, and each such buffer the
  edit changes that was itself unmodified and had not warned yet gives W10 (`ReadOnly::warns_on_change`, the rule a
  key's change follows; a file opened by the edit under `ruse -R` counts at once), after the edit's own report,
  so the status shows it; the key that picked a code action does not warn again. `'nomodifiable'` is also
  enforced in the core: `EditorState::apply_edits` refuses a batch to a
  buffer that is not modifiable, whichever buffer it targets. **Divergence from nvim v0.13.0:** nvim aborts on
  a thrown error (a `'nomodifiable'` buffer, a malformed edit) with earlier entries kept, skips a stale first
  entry and checks no later one, and judges W10 by the current buffer (`change_warning` tests
  `curbufIsChanged()`, so a non-current `'readonly'` buffer gives none once the current one is modified, also
  by an earlier entry of the same edit), where ruse judges the edited buffer; Eglot advertises `abort` and
  keeps earlier entries. ruse changes nothing unless it can change everything, as vscode-languageclient
  advertises. When `:untrust` cuts the servers off, each server `applyEdit` still queued is replied declined
  before its server is stopped.
- **Resource operations (RFC-0048 slice 1, #2365):** `parse_workspace_edit` returns the edit's ordered
  `Change`s (text, create, rename, delete with their options; an unknown `kind`, or an operation without its
  URI, is `Change::Invalid`; an unreadable text entry is `Change::Malformed`). A list with no resource operation
  is `WorkspaceEdit::Text` and takes the text path above. One with any is `WorkspaceEdit::Resources`: where a text
  edit is applied today (a rename reply after its freshness check, a picked code action, a solicited server
  `applyEdit` after its unversioned-entry check), `resource_ops.rs` plans it whole and declines it. The
  planner walks the changes in order over a virtual view (the disk through an `FsProbe`, plus what earlier
  changes create, move or remove, and the open buffers with their modified state, which a text change sets).
  Each path must be local; placed by `trust::PlacedPath` (the nearest existing ancestor's canonical path plus
  plain names, the final component not followed for a create, rename or delete); strictly inside the working
  directory or a trusted root and neither a root nor an ancestor of one; outside the protected library set
  (`Protected::holds_placed`, and for a rename source or a delete no location under it,
  `Protected::under`); not a symbolic link. Then R3's option table: an existing target with no option
  declines; `ignoreIfExists` is a no-op; `overwrite` declines on a modified buffer; a case-only (or NFC/NFD)
  rename of the same file is no conflict, a hard link is; a delete of a modified buffer, of a directory that
  is not empty without `recursive`, with a modified buffer under it, or past `DIR_DELETE_CAP` (10 000)
  entries declines; a create or rename target held by an unwritten buffer declines; a text change into a
  file that will not exist when it runs, or at a version the document no longer has, declines. The first
  failure is shown as `declined a server edit: change N (rename a → b) is outside the trusted workspace`
  (`lsp.edit_refused`) and replied with `failedChange: N` (the index the server sent, #2418). When every check passes the edit is still
  declined (slice 1 applies nothing), the status naming its operations. `Protected::holds` places a file
  under a missing directory by its nearest existing ancestor, which fixed its fail-open (R3.4).
  A path under a directory an earlier change renamed is placed by plain names (the new name is not on disk
  yet), so the view reads the backing path's components one by one and reports a symbolic link met on the
  way as a link: the change is refused, as the disk placement refuses the same path without the rename. A
  text change must pass every check of the text path (`workspace_edit::text_target_in`): the
  planner makes the same checks over its probe and overlay rather than calling it (it reads the real disk
  and knows no earlier change), and a parity test runs both over the same hostile targets to hold them in
  agreement. A dangling link is refused (#1933), and an unwritten buffer's file needs its directory. A NUL
  byte in a name (`%00`) is not a plain name. The overlay is keyed by bytes, and file systems
  differ in which spellings name one entry (case, Unicode normalization and more, by rules no client can
  know), so a path could reach a directory an earlier change moved under another spelling and follow a
  link inside it unseen. The planner folds no name, and does not ask `canonicalize` for a spelling (some
  file systems, Linux casefold directories among them, return the name as queried). It respells instead:
  a component strictly inside a root that is found on disk (directly, or inside a moved directory, where
  `lstat` may fold) takes the name its directory lists: the name sent if listed, else the listed name
  that is the same file (device and inode). Found but listed under no name (or its directory unreadable,
  or over `SPELL_LIST_CAP` names without the one sent), it declines. So every location the planner keys,
  walks or compares carries, per existing component, the listed spelling or an exact overlay key
  (`a → B`, `c → B/sub/c`, then `B/SUB/c/link/x.rs` walks `B/sub/c` and meets the link). The cost is one
  directory listing per existing component of each path the plan checks. Walking a path
  from the root, each component exists (on disk or through the overlay) or matches an overlay node byte
  for byte, until the first that does neither. Its parent is
  then known exactly; if that parent has a planned child directory (created or moved) other than it, the
  two might be one entry, and the change declines (`a → B` then `b/link/x.rs`; a moved directory inside a
  created one). A missing component under a parent with no planned child directory can alias nothing
  planned, since whatever exists was found: that holds on every file system, whatever its rules. Only
  ancestors are checked: a clash of two planned files (`New.rs`, `new.rs`) can only fail as `EEXIST`. The
  cost, on every platform and for ASCII names too: any two new sibling directories in one edit decline
  (`[create d1/x.rs, create d2/x.rs]`, `가/a.rs` and `나/a.rs`), and so does a moved directory with a new
  directory beside it (`[rename a → b, create c/x.rs]`). That is accepted: LSP edits rarely create two
  sibling directories at once (a rename moves one file or one module; an extract creates one file), and
  a declined edit changes nothing and names the change. New files beside each other, and paths inside a
  planned directory, plan as before.
  **Command window (#2249):** a solicited `applyEdit` with file operations uses up its command's window as
  a text-only one does, so a later `applyEdit` for the same command is declined as unsolicited. Under R9 that
  is the stricter and intended result: the server's intended state is not half applied.
  **Slice 2 must recheck, on the live disk, right before each syscall** (the preflight is advice, not a
  lock): a no-follow walk of every component from the held root, including inside a directory renamed
  earlier in the edit; dangling links; each buffer's modified state after the prompt; `O_EXCL` creates; NUL
  in names; names another spelling of an entry (the preflight declines a new directory beside a planned one,
  but a clash of two planned files, or with an entry another process made since, is met only on the live
  disk, as `EEXIST` or by the no-follow walk); and the cost on the UI thread (`DIR_DELETE_CAP` bounds a delete's walk, which is not measured).
- **Later:** the snippet choice menu (see slice 2's Not done);
  a docs side-panel; signature help; trigger-character auto-popup; resource-op renames (applying a
  `WorkspaceEdit`'s create/rename/delete file operations; it needs a design first: the trust boundary for
  each path, nvim's `overwrite`/`ignoreIfExists`/`recursive`/`ignoreIfNotExists` semantics and the open
  buffers of a renamed or deleted file, #2365; decided in
  [RFC-0048](../rfc/accepted/RFC-0048-lsp-resource-operations.md), D-090; slice 1, the parse and the
  planner, shipped: § Resource operations); `<C-o>`
  back across files after a cross-file goto (jumplist entries that name a buffer, #946); picker jumps
  (references, lines, diagnostics, marks, positions) that push the jumplist as a goto does (#2322); merge LSP with tree-sitter/compiler diagnostics by namespace; a quickfix UI; more languages (config-driven); incremental `didChange` ([RFC-0044](../rfc/accepted/RFC-0044-incremental-didchange.md), D-085: slice 1 shipped, #1020; next the core's change hint, #2307, and `utf-8` position negotiation, #2308); remote (C-AGENT); `C-SCHEDULER`.

## Verification

Pure unit tests are the CI coverage (a real server is not assumed present): codec frame round-trip + back-to-back
frames; `lsp_pos_to_byte` for ASCII / multibyte / astral (surrogate-pair) columns; `publishDiagnostics` →
byte-range `Diag`; the `classify` handshake/dispatch cases. Manual: open a `.rs` file with a real error under
`rust-analyzer` — the range underlines and the status shows `E:1`; fix it and it clears (proves `didChange`).
