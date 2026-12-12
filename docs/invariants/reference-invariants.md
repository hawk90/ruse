---
doc: reference-invariants
project: ruse
title: "ruse Reference Invariants"
summary: >
  Language-independent invariants that define ruse as a design, not as a Rust program. These are the
  paper-terminology rules meant to hold across any reference or production implementation (Rust today,
  something else in 20 years). Each RFC/design doc restates the invariants it enforces. Invariants are
  first-class artifacts: code is only a proof of them.
audience: [maintainers, contributors, llm-agents, implementers-in-any-language]
status: draft
related:
  - ../architecture/architecture.md
  - ../design/stability-and-observability.md
  - ../anti-patterns/anti-patterns.md
---

# ruse Reference Invariants

> These invariants are ruse's language-independent rules — a concrete implementation is a *proof* of them,
> not their source. (For the "Architecture > Code" philosophy behind this, see
> [docs/README.md §Philosophy](../README.md).)

Each invariant is language-independent, testable, and referenced by ID from RFCs, PRDs, POLICY, and
anti-patterns. **This file is the single registry for `INV-*` IDs:** design docs may *reference* invariant
IDs but must not privately define new ones — a new invariant is added here in the same change (enforced by
`spec validate`, D-022). Design docs' local "Reference Invariants" sections list the IDs they depend on;
they do not mint new numbering.

**Enforcement status.** An invariant with no marker is enforced by today's code (a test, an assert, or the
type structure holds it). Otherwise an italic marker right after the ID says how far the code is from it, in
the same shape as the `DEFERRED` marker: *(NOT YET ENFORCED — …)* means the code has no mechanism for it
yet, so it binds new code but no design doc may cite it as enforced; *(PARTLY ENFORCED — …)* names the part
that holds and the part that does not. The marker cites the evidence and the decision that scopes the gap;
remove it in the change that closes the gap (#891).

## State & Ownership

- **INV-DOC-VIEW** — A Document must not know about a View. Document ≠ View ≠ Window ≠ File; the same
  Document is openable in multiple Views, and view-local state is never stored in the Document.
  *Guards:* CORE-4, UI-6/7/8.
- **INV-NO-GLOBAL-STATE** — There is no single global mutable editor state; components own their state and
  communicate by messages/handles, never by shared `Arc<Mutex<_>>` over everything.
  *Guards:* CORE-2/3.
- **INV-HANDLE** — *(PARTLY ENFORCED — `DocumentId` (`crates/core/src/document.rs`) and `ViewId`
  (`crates/core/src/workspace/mod.rs`) count from 1 and are never reused, with private fields and declared
  scopes (D-081 slice 4, #973): a retired one resolves to `None` (the arenas hold live entries only, slice 5,
  #2186), and a typed buffer number becomes an id only through `Workspace::buffer`. `AnchorId` is generation-checked (`crates/core/src/anchor.rs`), and its
  generations survive `Document::replacing` (slice 1, #2198) and `:e!`'s undoable re-read
  (`Document::reread_undoable`, #2187), so an id from before `:e!` or a terminal snapshot never resolves after it. The `no_process_ids` scan (`apps/tui/tests/no_process_ids.rs`) keeps these ids out
  of the journal, trace, LSP and remote code (ID-003). Not yet: windows are addressed by their index in the
  window list, which shifts on a close, and no state is keyed by window (RFC-0040 R1); `WindowId` comes with
  its first consumer (#2079).)* Long-lived references are stable IDs / typed
  handles, either never reused in their scope or generation-checked (D-081), never raw pointers or offsets;
  using a retired handle is an invariant violation (assert), never a different object.
  *Guards:* CORE-14, and see [stability §1](../design/stability-and-observability.md).

## Text & Position

- **INV-POS-TYPED** — Positions that cross the core's public API are typed by unit (byte / char / grapheme /
  UTF-16 column / screen cell); inside a function a position may be unwrapped for arithmetic. Line and column
  indices are named indices, not untyped coordinates (D-063, RFC-0022). *Guards:* TEXT-1/2.
- **INV-ANCHOR** — Long-lived positions (cursors, diagnostics, decorations) are anchors with a boundary
  **bias** (`Before | After`, anchor-store D-023) that survive edits, never raw offsets; anchor update cost
  is not O(anchors × edits).
  *Guards:* TEXT-4/5/6, PERF-6.
- **INV-TEXT-TERMINATED** — A Document's text is empty or ends in `\n`. The file's final newline is the
  buffer's `'endofline'`, applied on read and when text leaves the buffer; a transaction never leaves non-empty
  text without its final newline; the empty text is the emptied (`ML_EMPTY`) buffer (D-065, RFC-0024).
  *Guards:* TEXT-12/13 (line model), F-008 byte-preserve.

## Transaction & Undo

- **INV-TXN** — Every mutation of an **editable Document** goes through a Transaction carrying
  `base_revision`; applying a transaction strictly increases the Document revision. Direct insert/delete
  scattered through the code is forbidden. *Guards:* TEXT-9/10; assert in [stability §1](../design/stability-and-observability.md).
- **INV-UNDO** — Every Transaction on an editable Document is undoable while it is within the undo bound
  (`'undolevels'` + 1 groups and the undo payload budget, D-067); the newest change always is, unless
  `'undolevels'` is negative (no undo, as nvim). Undo is recorded by logical unit (not per keystroke), and the
  undo history is itself consistent: one root (the oldest kept state), no orphaned parents, `seq` increasing
  with creation and never renumbered. No state within the bound is lost; branching loses nothing.
  *Guards:* TEXT-12/13.
- **INV-BUFFER-KIND** — *(PARTLY ENFORCED — the kind is a field of the Document (`BufferKind`, nvim
  `'buftype'` names: `Normal`, `NoFile`, `Terminal`; `crates/core/src/document.rs`, D-081). `Terminal` replaces
  its text by snapshot, with no undo (`Workspace::replace_snapshot`), and the journal, the LSP coordinator and
  `:wa` / save-some-buffers read the kind. Streaming, generated and read-only kinds, and the large-file mode as a
  kind, are not built.)* **Ephemeral/append-only buffers** (terminal/PTY, streaming logs, generated output,
  and large-file/degraded mode) are an explicit exception to INV-TXN/INV-UNDO: they use a bounded or absent
  undo log and an append path that is not a full transaction. The large-file/degraded mode has no undo window
  of its own: it keeps the bound of every buffer (D-067), the incremental journal and highlighting off. A buffer's kind
  (editable / read-only / generated / streaming / interactive — see [parity/workspace.md](../parity/workspace.md))
  determines which mutation contract applies. *Guards:* the INV-TXN↔INV-UNDO contradiction for F-011/WS-5/COM-12 (V-4).
- **INV-ORIGIN** — Every mutation has an explicit origin (UserInput | Macro | Plugin | Lsp | AiAgent |
  RemotePeer). *Guards:* observability, AI-review (SEC-15).

## Command & Input

- **INV-CMD-SEMANTIC** — A Command is semantic: it has a stable, namespaced ID, typed arguments, and is
  decoupled from any keybinding or command-line string. Keymaps resolve *onto* commands.
  *Guards:* CMD-1/6/7/8.
- **INV-PROFILE-ISOLATION** — Bindings from different input profiles never share a key space; a real
  conflict requires same profile + same sequence + overlapping context + same priority, and is detected
  statically. *Guards:* PROFILE-1/4/5.
- **INV-PRIORITY** — *(PARTLY ENFORCED — the scope axis is the layer stack in
  `crates/core/src/keymap.rs`; the provenance axis has nothing to order yet: only built-in bindings exist,
  and the `keymap.*` config tables other than `keymap.lang` are read but not installed
  (`spec/config-schema.yaml`).)* Key resolution follows two ordered axes, never one flat tier list (D-046).
  **Scope** (decided, D-045): the key is offered to the active keymap **layers** by descending rank —
  temporary state → active view → buffer-local — stopping at the first layer that binds, or at a `sealed`
  layer, whose own `unmatched_key` policy then applies. **Provenance** (principle locked, ordering open per
  D-008): among bindings *within the winning layer*, workspace → user → plugin-explicit → plugin-suggested
  → built-in. Plugins cannot force global keys, and a plugin never installs a layer — only bindings into
  one. *Guards:* PROFILE-3/6/7.

## Plugin & Extension

- **INV-PLUGIN-NO-CORE** — *(NOT YET ENFORCED — no plugin host or extension surface exists; F-016 is planned.)*
  A Plugin cannot mutate Core state directly and never receives internal types
  (Rope, View, slotmap, undo node, renderer). It sees only handles, snapshots, commands, events, typed UI
  models, and capabilities. *Guards:* PLUGIN-1/2/3, CORE-15.
- **INV-PLUGIN-ISOLATED** — *(NOT YET ENFORCED — no plugin host or extension surface exists; F-016 is planned.)*
  A Plugin fails independently; a plugin panic/timeout never terminates the
  editor and never crosses an FFI/host boundary. *Guards:* PLUGIN-4/5, [stability §6/§8](../design/stability-and-observability.md).
- **INV-PROTOCOL-VERSIONED** — *(NOT YET ENFORCED — no plugin host or extension surface exists; F-016 is planned.)*
  The extension surface is a versioned protocol (WASM/external process), never
  a Rust dynamic-library ABI; API, command IDs, config schema, and profiles are all versioned with
  deprecation windows. *Guards:* PLUGIN-1/14, ECO-2, CMD-6.

## Capability, Remote, Terminal

- **INV-CAP-DEGRADE** — An unsupported capability degrades (lower quality / fewer features), it does not
  disappear; capability is a confidence ledger with user override, never a bare bool, and never inferred
  from `TERM` alone. *Guards:* TERMOUT-11/15/17, TERMIN-1.
- **INV-REMOTE-FIRST** — *(DEFERRED by [D-039] / RFC-0012 — downgraded from an active invariant to a deferred
  design commitment; ruse is a terminal modal editor first, and "remote-first from day one" is xi-editor's
  failed shape. Re-boundary trigger: ≥2 months of local dogfooding. Retained here for when it is re-earned as
  a new invariant.)* The client/remote boundary is a first-class type distinction (local path ≠ workspace
  path) present from the start, not bolted on; remote runtime and client negotiate versions and never assume
  identical builds. *Guards:* CORE-19, REMOTE-1/3/7/11.

## Failure & Observability

- **INV-ERR-CLASS** — *(PARTLY ENFORCED — typed `Result` errors vs `debug_assert!` is live and a merge
  gate (D-040, D-041); the stable `ErrorCode` (D-082) exists since RFC-0041 slice 1 (`crates/core/src/code.rs`, #2207); context
  chains and reports are later slices.)* Expected failures are typed errors (with stable `ErrorCode`); impossible states are
  assertions; the two are never interchanged. Errors gain context while propagating and are logged once,
  at ownership boundaries. *Guards:* stability §1–§4; SEC.
- **INV-FAIL-BOUNDED** — System stability means bounding each error's blast radius, not hiding errors.
  Core-invariant failure triggers a recovery snapshot and safe shutdown; external failure degrades only.
  *Guards:* stability §6/§7.
- **INV-STATUS** — *(NOT YET ENFORCED — the multi-component Health Registry is deferred by D-040; no
  per-component status state machine exists. `:checkhealth` (`apps/tui/src/health.rs`) is a pure report
  built from a snapshot, not a subscribed registry.)* Status is a per-component state machine with restricted transitions; overall health is an
  aggregate; the UI (status bar) only renders a subscribed Health Registry and never owns the state.
  *Guards:* UI, stability §11.
- **INV-ASYNC-ORDER** — Observable ordering is preserved by a single-threaded deterministic executor;
  arbitrary async events are never funneled directly into the state machine; every async response carries a
  request ID + revision and stale results are dropped. Two exceptions (D-080): a `Show` payload with no
  positions into the text (hover) is applied when behind, and a `Rebase` payload (a value that re-derives the
  changed span, a syntax tree) is carried to the current text first; every other payload with positions is
  `Exact` and is dropped when behind. *Guards:* ASYNC-1/6/9/17.

---

## Protocol & Evolution

- **INV-CONTRACT-FIRST** — Contracts are defined independently of implementation types; changing an
  internal Rust type is not, by itself, an API change. *Guards:* SPEC, ECO-1/17.
- **INV-ADDITIVE** — Compatible evolution is additive; readers handle unknown variants/fields/capabilities
  gracefully; breaking changes require a major bump. *Guards:* ECO-2/3, APIX.
- **INV-PROMOTION** — *(NOT YET ENFORCED — no API has a Stable tier yet, so the rule has nothing to gate.)*
  No API reaches Stable without ≥2 independent users and a migration strategy.
  *Guards:* APIX-1.

## Render

- **INV-RENDER-IR** — *(NOT YET ENFORCED — D-014 is deferred by D-039; there is no Render Tree. The TUI
  paints a cell grid and diffs it to escape sequences (`apps/tui/src/screen.rs`); the semantic Render-Tree
  IR is post-MVP (`spec/PRD.yaml` F-006 notes).)* All output is produced by lowering a single semantic Render Tree; no view or plugin
  emits backend-specific bytes (escape sequences, GPU calls) directly. *Guards:* TERMOUT-10, PLUGIN-8/9,
  RIR-*.
- **INV-RENDER-PROFILE** — A render profile (compatibility | enhanced) is pinned per **client-view** and not
  switched mid-session on probe noise; with multiple clients, each client-view lowers the shared Render
  Tree at its own tier. *Guards:* RENDER-1/3.
- **INV-QUERY-SNAPSHOT** — Queries return immutable snapshots/DTOs, never live mutable core objects; any
  per-redraw decoration provider is bounded to a visible-range snapshot and runs outside the paint critical
  section. *Guards:* CMD-14/15, PLUGIN-2.

## Scheduler

- **INV-SCHED-1** — *(PARTLY ENFORCED — D-079's `sched` module (`apps/tui/src/sched.rs`, RFC-0038 slices 1-3)
  owns each `:terminal`'s PTY reader and writer and each language server's reader and writer as lanes with
  a bound, an overflow policy and a cancel token (a terminal's tripped by its buffer's wipe), wakes the loop
  instead of a tick on Unix, and feeds their output within one per-pass ingest budget; the LSP requests in
  flight are task records, cancelled when their buffer is wiped (`$/cancelRequest` is slice 4). CPU jobs run
  on its worker pool (`sched/pool.rs`, one worker started by the first job), the journal's base hash first,
  and come back through a bounded completion queue drained on the loop in `seq` order; a job whose buffer
  is wiped is skipped, or its result dropped as stale. Slices 1-3 make it true for v0's scope (RFC-0038
  § Reference Invariants) except its parse half: nothing coalesces or cancels parses yet (slice 5). Stale
  LSP replies are dropped by revision (INV-ASYNC-ORDER).
  v0 scope (D-079): "background work" is work the session starts that outlives the command that started it. Out of scope: process infrastructure (the signal watchdog, the child reaper), command-scoped
  helpers joined or abandoned before their command returns (the shell filter's feeder and reader in
  `apps/tui/src/shell.rs`, the non-Unix clipboard reader), and `ruse ssh`'s probe. "No unregistered thread"
  is gated by `apps/tui/tests/no_unregistered_threads.rs` (#2204): a `thread::spawn` or `thread::Builder`
  outside `sched/` fails unless its file is on the test's allowlist, which names each site and why; the
  journal hash left it with slice 3, and the LSP reader and writer stay on it, lane pumps still started
  with a bare `thread::spawn` until a follow-up moves the spawn under `sched/`.)*
  All background work is owned by a central scheduler; user input and screen refresh
  always outrank background tasks; duplicate per-document index/parse requests are coalesced and superseded
  requests cancelled. *Guards:* SCHED-1/3/4/8. (D-079 settles the v0 pass order, ingest budget and lane bounds; per-owner budgets, fairness weights and deadlines stay open — D-018.)

## Trust

- **INV-TRUST-1** — No code executes before a workspace-trust decision; principals (core/official-plugin/
  third-party-plugin/workspace-repo/remote/terminal-output/AI) carry distinct trust levels; new permissions
  are never auto-approved; side effects are capability-gated; AI changes are reviewed before apply.
  *Guards:* TRUST-1/4/5/6, SEC-2/15.

## How Invariants Are Used

1. **RFCs restate them.** Every RFC's "Reference Invariants" section lists the INV-IDs it depends on or
   introduces (see [docs/README.md](../README.md) RFC process).
2. **Anti-patterns map to them.** Each anti-pattern is a concrete way to break one or more invariants; the
   `Guards:` lines above are the cross-reference.
3. **Tests assert them.** Property/differential tests are written against invariants (e.g. INV-TXN: revision
   strictly increases; INV-ANCHOR: anchors survive random edit sequences) — see anti-patterns TEST-*.
4. **They outlive the language.** A future re-implementation in another language is conformant iff it
   upholds these invariants, regardless of internal structure.
