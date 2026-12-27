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

**Enforcement ladder (D-091, [RFC-0049](../rfc/accepted/RFC-0049-invariant-choke-points.md) R1).** An
invariant is held by one of four rungs, strongest first:

1. **T, a type.** Private fields with one constructor, an exhaustive match, a value the caller must `match`, a
   token only the owning module can build.
2. **C, one entry plus a gate.** A second path fails CI. The gate is the compiler first, otherwise clippy
   `disallowed-methods`, whose exemptions are `#[expect(clippy::disallowed_methods, reason = "INV-…: …")]`
   attributes on the sanctioned functions, with one canary per banned path; a source scan
   (`spec/architecture.yaml`) only where clippy cannot express the rule. Such a gate is a yes/no rule per
   site, not a D-076 count gate (RFC-0049 R4).
3. **A, a runtime assertion** at the pass boundary, in debug builds, on driven paths.
4. **X, a test** of the outcome.

T and C are choke points; A and X are evidence that the rule holds, not proof that no path goes around it.
Markers also use **E** (one entry, nothing proves it is the only path), **N** (no mechanism) and
**P** (paper: the subsystem does not exist), as RFC-0049's inventory does.

**Enforcement markers (RFC-0049 R2).** An italic marker right after the ID says how far the code is from the
rule, in the same shape as the `DEFERRED` marker:

- **No marker (enforced):** the rule holds at T or C, and a test plants a violation and sees it rejected (a
  compile-fail doctest, a planted-violation case, a canary). The entry names the choke point and the gate.
- ***(PARTLY ENFORCED — …)***: some paths hold at T or C and others do not, or the rule holds only below C
  (E, A or X). The marker names the rung of what holds and the missing gate, with its issue when filed.
- ***(NOT YET ENFORCED — …)***: no mechanism holds the rule, or its subsystem does not exist. It binds new
  code, but no design doc may cite it as enforced. Once the subsystem exists, the marker names the
  enforcement issue.

A marker cites its evidence and the decision that scopes the gap; remove it in the change that closes the gap
(#891). A fix whose root cause is an invariant names its `INV-*` and either
enforces it (T or C) or files the enforcement in the same milestone (RFC-0049 R7).

## State & Ownership

- **INV-DOC-VIEW** — A Document must not know about a View. Document ≠ View ≠ Window ≠ File; the same
  Document is openable in multiple Views, and view-local state is never stored in the Document.
  Gate (C): the `document` → `view` edge of `forbidden_module_edges` (`spec/architecture.yaml`), scanned by
  `ruse arch deps`; its planted-violation case is `TestForbiddenEdgesPlanted` (`tools/tests/test_architecture.py`, #2467).
  *Guards:* CORE-4, UI-6/7/8.
- **INV-NO-GLOBAL-STATE** — *(NOT YET ENFORCED — rung N: the rule holds today by review, and nothing stops a
  new global. The process-level statics hold process state (signal flags in `apps/tui/src/platform/signals.rs`, the log
  sink in `log.rs`, the reaper in `child/reap.rs`, the exit status in `app/dispatch/quit.rs`), and the thread-locals
  that carry editor state do so for one command or as a queue: the `'lisp'` scope of `%`
  (`crates/core/src/motion/findmatch/mod.rs:22`), the typeahead queue and the profile flag of the break check
  (`apps/tui/src/platform/terminal/breakcheck.rs:21-24`). No gate is planned (RFC-0049 § Inventory).)* There is no single global
  mutable editor state; components own their state and communicate by messages/handles, never by shared
  `Arc<Mutex<_>>` over everything.
  *Guards:* CORE-2/3.
- **INV-HANDLE** — *(PARTLY ENFORCED — rung T for the ids, C for keeping them out of persisted and protocol
  code (planted case at `apps/tui/tests/guards/process_ids.rs:243`), N for windows. `DocumentId`
  (`crates/core/src/text/document/mod.rs`) and `ViewId` (`crates/core/src/workspace/mod.rs`) count from 1 and are never
  reused, with private fields and declared scopes (D-081 slice 4, #973): a retired one resolves to `None` (the
  arenas hold live entries only, slice 5, #2186), and a typed buffer number becomes an id only through
  `Workspace::buffer`. `AnchorId` is generation-checked (`crates/core/src/text/anchor.rs`), and its generations
  survive `Document::replacing` (slice 1, #2198) and `:e!`'s undoable re-read (`Document::reread_undoable`,
  #2187), so an id from before `:e!` or a terminal snapshot never resolves after it. The `no_process_ids` scan
  (`apps/tui/tests/guards/process_ids.rs`) keeps these ids out of the journal, trace, LSP and remote code
  (ID-003). Not yet: windows are addressed by their index in the window list, which shifts on a close, and no
  state is keyed by window (RFC-0040 R1); `WindowId` comes with its first consumer (#2079).)* Long-lived
  references are stable IDs / typed handles, either never reused in their scope or generation-checked (D-081),
  never raw pointers or offsets; using a retired handle is an invariant violation (assert), never a different
  object.
  *Guards:* CORE-14, and see [stability §1](../design/stability-and-observability.md).

## Text & Position

- **INV-POS-TYPED** — Positions that cross the core's public API are typed by unit (byte / char / grapheme /
  UTF-16 column / screen cell); inside a function a position may be unwrapped for arithmetic. Line and column
  indices are named indices, not untyped coordinates (D-063, RFC-0022). Gate (C):
  `crates/core/tests/guards/usize_coords.rs` scans the core's `pub` API with an empty allowlist; planted-violation
  case at `:282`. *Guards:* TEXT-1/2.
- **INV-WIDTH** — *(PARTLY ENFORCED — rung C for the width table (RFC-0049 slice 8, #2503): `clippy.toml`,
  which every crate of the workspace reads, bans `UnicodeWidthChar::width`/`width_cjk` and
  `UnicodeWidthStr::width`/`width_cjk`; `crates/core/src/chars/cells/mod.rs`'s `char_cells` and `zero_width` carry the
  only `#[expect(clippy::disallowed_methods, reason = "INV-WIDTH: …")]`, and one canary per banned path
  (`crates/core/src/chars/cells/canary.rs`) is the planted violation. `apps/tui` also has no `unicode-width`
  dependency, so a call there does not compile until the dependency is added back, and the ban then flags
  it; DEP-UNICODE-WIDTH's `allowed_layers: [core]` records the rule but no tool checks it. The core's
  virtual columns (`editor/range.rs` `cluster_cells`), the screen (`screen.rs` `cluster_width`,
  `put_styled`), the window layout, the messages, bars, menus, the `:set` listing and the palette rows
  (`str_cells`), the terminal grid's glyphs (`term_grid/cells.rs` `glyph_cols`, `char_cols`, clusters placed as
  nvim's vterm places them) and the one-cell checks of `'fillchars'`, `'listchars'` and `'showbreak'`
  (`input/display_opts.rs`) all measure through `cells`. Not gated: a char or byte count used as a width
  (`format!` width, `.len()`), which no gate sees; the `:set` listing measured in bytes until review found it
  (#2503), and a sweep then found only numbers and ASCII labels padded that way. No gate is planned.)* The
  display width of text (how many screen cells a char, a grapheme cluster or a string takes) has one model,
  `ruse_core::cells`; the core's virtual columns, every frontend's paint and every width a frontend
  measures use it, so what is counted and what is painted agree (#1251, #2067). *Guards:* TERMOUT-3/4/5,
  TERM-WIDTH-1.
- **INV-CELL** — A wide glyph's two cells exist only as a pair: a glyph two columns wide in the core's width
  model (INV-WIDTH) is followed by its continuation, and a continuation follows such a glyph, on every screen
  and scrollback row (a 1-column terminal screen alone holds a wide glyph by itself). Gate (C, by visibility;
  RFC-0049 slice 4, #2478): each cell grid has one put, and no `&mut` to its storage is reachable from
  outside the put's module, so a write anywhere else does not compile. Planted in `term_grid.rs`: a write to
  `self.cells.rows[..]` and an in-place push onto a cell's text fail with E0616, a `GridCell { … }` literal
  with E0603 (the type is private), and an `IndexMut` handing out a `Row` with E0446.
  - The terminal grid's store is `apps/tui/src/vterm/grid/cells.rs`. `Cells::put` measures a glyph from its
    text (`Glyph`; the caller never passes a width), blanks the partner of each half it overwrites, writes a
    wide glyph with its continuation and refuses one with no room at the last column. Erase, ICH and DCH blank
    a span after cutting the pairs at its edges. Scrolls, the alternate screen and the scrollback's departing
    rows move whole rows or screens, and a resize blanks a glyph it cuts. A join (a combining mark, VS16)
    writes the joined glyph through the put. The cell types (`GridCell`, with no `Clone` or `Default`, and
    `Row`) are private to the module, so no signature outside it can name them (E0446, or
    `private_interfaces` under `-D warnings`); reads go through `Cells::visible`, `glyph_at` and `RowView`.
  - The painter's store is `apps/tui/src/screen/cells.rs` (`Cells::put`, behind `Screen::put_clean`): the
    frame's cells, private to the module, the one put that blanks an overwritten half's partner (#2054), and
    `set_bg`/`set_bold`, which change only a style.
  - What the compiler cannot see (what a store's own module hands out or calls, such as a `&mut String` into
    a cell's text, a wrapper or alias holding one, interior mutability, or a call out to a parent fn) is held
    by an allowlist, `apps/tui/tests/guards/cell_store.rs`, on both store files. It refuses a store that
    hands out mutation or reaches outward; the pair properties are the behavioural backstop. Each store
    declares exactly its pinned non-private API (parameter names aside), and each `&mut self` operation
    returns an owned value and is called (`cells.name(`) by the `apply` of its pair property; its `use` items
    are pinned, and `super`, `crate`, `extern`, `ruse_core` and `ruse_tui` appear nowhere else in its code
    (but `pub(crate)`/`pub(super)`), nor a leading `::` path but to `std`, `core` or `alloc`, so no path
    form written from within the store file reaches outside it; it has no trait
    impl, derives only `Debug` (and `Clone`/`Copy` on `Glyph`, `GlyphText`, `RowView`), no interior
    mutability, `static`, `mod`, `#[path]`, `macro_rules!` or macro but `assert!`/`debug_assert!`/`matches!`/
    `vec!`, and no `&mut`, `*mut` or `…Mut` type in a struct, enum, union or type alias. Each name a store
    imports has only its own definitions in the workspace (no twin in another namespace); the painter's value
    types (`Cell`, `Content`, `CellStyle`) keep their pinned definitions and have only their two pinned
    impls. `term_grid` and `screen` forbid `unsafe`. One plant per form. Known limits: the bodies of the
    imported fns (each gets no cell to write); a std trait the crate implements for a std type a store
    holds with a crate-local parameter; and an edit outside the store that shadows an allowed macro, aliases
    a crate (`extern crate … as`), generates items by macro, or adds a `#[path]` file outside `src`. It is
    reviewed in that file, the pair properties catch the write, and #2621 tracks closing the cheap ones.
    `every_store_operation_keeps_the_pairs` (in each store) drives every store
    operation at random, and `hostile_output_never_panics` (`term_grid.rs`) checks both terminal screens
    after arbitrary output and resizes.
  *Guards:* TERMOUT-3/4/5, TERM-WIDTH-1 (#782, #1734, #1785, #2054, #2609).
- **INV-ANCHOR** — *(PARTLY ENFORCED — rung T and X for the store: `AnchorStore`
  (`crates/core/src/text/anchor.rs:167`) keeps its anchors private, `AnchorId` is generation-checked, and
  `Document` carries every anchor through each change (`apply_change`, `:575`);
  `AnchorStore::assert_invariants` (`:477`) runs only under tests (see INV-UNDO). Rung E for the rest: a
  View's cursor and marks are `Tracked` byte positions (`anchor.rs:734`) that `EditorState::with_tracked`
  carries through each change, not store anchors, and nothing stops code from keeping a raw offset across an
  edit. The cost bound is not measured by any gate. Later: the store check at A in debug builds (RFC-0049 §
  Inventory, not yet filed).)* Long-lived positions (cursors, diagnostics, decorations) are anchors with a
  boundary **bias** (`Before | After`, anchor-store D-023) that survive edits, never raw offsets; anchor
  update cost is not O(anchors × edits).
  *Guards:* TEXT-4/5/6, PERF-6.
- **INV-TEXT-TERMINATED** — *(PARTLY ENFORCED — rung E and X. `Document::apply` keeps the final newline
  (`Document::keep_final_newline`, `crates/core/src/text/document/mod.rs`) only while its flag is on; the flag is off
  by default and `EditorState::with_tracked` (`crates/core/src/editor/mod.rs`) turns it on for one change from
  a caret-on-char view, so nothing proves every Vim change takes that path. The property test
  `vim_commands_keep_the_text_line_terminated` (`crates/core/tests/properties/invariants.rs`) checks the outcome. No
  assertion: the missing rung is a debug assertion in `Document::apply` for transactions run with the flag on
  (RFC-0049, a later slice, not yet filed). Scope reworded to RFC-0024 §4 by D-091 Q2.)* A file's text as read
  (open, `:e`, a reload, a recovery) is empty or ends in `\n`: the file's final newline is the buffer's
  `'endofline'`, applied on read and when text leaves the buffer. A change made through a caret-on-char view
  (Vim's line model) never leaves text that ended in `\n` without its final newline: the same transaction adds
  it back, so undo is exact. The Emacs profile (`BetweenChar` caret), whose buffer is bytes, and a change that
  bypasses `EditorState::with_tracked` (`Document::replacing`, and `reload_tracked` on a buffer that is not focused:
  `crates/core/src/workspace/buffers.rs:101`, `:207`, `:261`) keep their text as given. LSP and trace edits go
  through `with_tracked` (`EditorState::apply_edits`, `crates/core/src/editor/line_cmds/batch.rs:23`), and on
  the emptied buffer they end with the line's newline (`:60-68`, RFC-0024 §5). The empty text is the emptied
  (`ML_EMPTY`) buffer (D-065, RFC-0024 §2-§5).
  *Guards:* TEXT-12/13 (line model), F-008 byte-preserve.

## Transaction & Undo

- **INV-TXN** — *(PARTLY ENFORCED — rung C for every `Document` method that changes the text (RFC-0049 slice
  0c, #2475): `apply`, `apply_tracked`, `undo`, `redo`, `undo_chronological`, `undo_from`, `redo_from`,
  `chronological_from`, the `undo`/`redo`/`chronological`/`line_undo`/`retract` `_tracked` family,
  `reload_tracked`, `reread_undoable` and `replacing` are in `clippy.toml`'s `disallowed-methods`, with
  `Document::new`, `Transaction::new` and `DocumentMut::unguarded`. Rung T for replacing a live buffer's
  document whole (#2588): `Workspace::document_mut`, `Workspace::focused_doc_mut` and
  `EditorState::doc_mut` lend it as a `DocumentMut` (`crates/core/src/text/document/guard.rs`), which derefs to
  `&Document`, has no `DerefMut` and forwards only the mutators that change no text, and `EditorState`'s
  `doc` field is private (`EditorState::doc` reads it). An assignment, `mem::swap` or `mem::replace` through
  any of them, and `EditorState::new(..).doc`, do not compile (compile_fail doctests in `guard.rs`); the
  guard's escape to `&mut Document`, for tests that drive a document directly, is the banned
  `DocumentMut::unguarded`. Each sanctioned site carries
  `#[expect(clippy::disallowed_methods, reason = "INV-TXN: …")]` on its function: the delegating `Document`
  fns and the ones that build their own transaction (`line_undo_tracked`, `reload_tracked`,
  `reread_undoable`), `EditorState::new`, `apply_txn`, `apply_ex_edit`, `apply_planned_txn`,
  `on_the_emptied_line`, `UndoStep::take` and `line_undo_at` (`crates/core/src/editor/mod.rs`), and in
  `crates/core/src/workspace/buffers.rs` the new buffer (`add_buffer_of`) and the whole-text re-reads
  (sanctioned exceptions, INV-BUFFER-KIND, D-081). Unit tests are exempt
  at the crate roots, and the test and bench files that drive a bare `Document` carry a file-level `allow`.
  One canary per banned path (`crates/core/src/text/document/canary.rs`) is the planted violation and fails the
  build if a path stops resolving. The `txn_only_mutation` scan (`spec/architecture.yaml`) keeps only the
  `Transaction { … }` literal, which clippy cannot see. Rung T and A for each
  application: the text is private (`crates/core/src/text/document/mod.rs:100`), and a stale base is refused
  (`StaleBaseRevision`, `:526`). Rung C for the revision (RFC-0051, D-094): `RevisionLog`
  (`crates/core/src/text/revision_log.rs`) holds it in private fields, and its `advance` is the only way it moves:
  it bumps by one (a `debug_assert!` that it grows) and keeps the edit list that bump applied; no constructor
  takes an arbitrary revision, and the type is neither `Clone` nor `Default`. The source-scan test
  `crates/core/tests/guards/revision_log_sites.rs` allows a new log only in `Document::new` and a successor only in
  `Document::replacing`; it flags `&mut <expr>.log`, an assignment to a `.log` field, a moved `.log`, a
  `log` field in a second `Document` literal or pattern, a `Clone`/`Copy`/`Default` on the type, an
  alias or a second inherent impl of it, `#[path`, a `path =` inside `cfg_attr(` and `include!(` (source
  it cannot read; raw identifiers are read as plain ones), and, inside `revision_log.rs`, a write of
  `.revision` or `.floor` (an assignment or a compound one, through `.0` too, a `&mut` to it, or a method
  call on it other than a listed read such as `next`, #2577) outside `advance` and `restart`, with planted
  fixtures (`the_scan_catches_a_planted_violation`,
  `every_reviewed_way_around_the_gate_is_flagged`). `ruse-core` forbids `unsafe` code outside tests, which
  closes raw reads and writes of the log. The module's own writes of its lists and byte count rest on review
  and on a debug assertion that the kept lists end at the revision, which is what keeps the marker.)* Every mutation of an **editable Document** goes through a
  Transaction carrying `base_revision`; applying a transaction strictly increases the Document revision.
  Direct insert/delete scattered through the code is forbidden. **The edits since a revision compose**
  (RFC-0051): for every `base` that `Document::edits_since` answers, applying its lists in order to the text
  at `base` gives the current text; it answers `None`, never a wrong list, below its floor (the start, a
  `replacing`, a `reread_undoable`, or past the bound of 256 lists / 1 MiB of payload). The property tests
  `edits_since_composes_and_agrees_with_the_store` and `edits_since_composes_through_editor_commands`
  (`crates/core/tests/properties/invariants.rs`) and `a_lowered_bound_still_composes` (`document.rs`, the bound
  lowered) check it. *Guards:* TEXT-9/10; assert in [stability
  §1](../design/stability-and-observability.md).
- **INV-UNDO** — *(PARTLY ENFORCED — rung X, and A only under tests. `UndoHistory::assert_invariants`
  (`crates/core/src/text/undo.rs`) checks the history's shape, but it is reached only from unit tests, the
  `document_ops` and `key_session` fuzz targets and the headless test driver (`Headless::assert_invariants`,
  `apps/tui/src/headless.rs`, through `Workspace::assert_invariants`); no editor path runs it. Property tests
  (`crates/core/tests/properties/invariants.rs`) check undo round trips. The missing rung is that history check after each
  closed group in debug builds, its cost measured first (RFC-0049, a later slice, not yet filed).)* Every
  Transaction on an editable Document is undoable while it is within the undo bound (`'undolevels'` + 1 groups
  and the undo payload budget, D-067); the newest change always is, unless `'undolevels'` is negative (no undo,
  as nvim). Undo is recorded by logical unit (not per keystroke), and the undo history is itself consistent: one
  root (the oldest kept state), no orphaned parents, `seq` increasing with creation and never renumbered. No
  state within the bound is lost; branching loses nothing.
  *Guards:* TEXT-12/13.
- **INV-BUFFER-KIND** — *(PARTLY ENFORCED — rung T for the kinds that exist, N for the rest. the kind is a
  field of the Document (`BufferKind`, nvim `'buftype'` names: `Normal`, `NoFile`, `Terminal`;
  `crates/core/src/text/document/mod.rs`, D-081). `Terminal` replaces its text by snapshot, with no undo
  (`Workspace::replace_snapshot`), and the journal, the LSP coordinator and `:wa` / save-some-buffers read the
  kind. Streaming, generated and read-only kinds, and the large-file mode as a kind, are not built.)*
  **Ephemeral/append-only buffers** (terminal/PTY, streaming logs, generated output, and large-file/degraded
  mode) are an explicit exception to INV-TXN/INV-UNDO: they use a bounded or absent undo log and an append
  path that is not a full transaction. The large-file/degraded mode has no undo window of its own: it keeps
  the bound of every buffer (D-067), the incremental journal and highlighting off. A buffer's kind (editable /
  read-only / generated / streaming / interactive — see [parity/workspace.md](../parity/workspace.md))
  determines which mutation contract applies. *Guards:* the INV-TXN↔INV-UNDO contradiction for
  F-011/WS-5/COM-12 (V-4).
- **INV-ORIGIN** — Every mutation has an explicit origin (UserInput | Macro | Plugin | Lsp | AiAgent |
  RemotePeer | Reload).
  *Choke point and gate (rung T, #2476):* `Transaction::new` takes a `TransactionOrigin`, and neither type
  has a `Default` (`crates/core/src/text/transaction.rs`). Every record of a change carries one by type:
  `ChangeMeta.origin` is a `TransactionOrigin`, not an `Option`, built in one place (`Document::note_change`);
  `Document::replacing` takes the origin of the replace (`Reload` for `:e!` and a terminal snapshot); an undo
  node's edits and origin are one `Option<NodeChange>` (`crates/core/src/text/undo.rs`), so every undo, redo,
  `g-`/`g+` and retract step records the origin of the change it replays, in `ChangeMeta` and the journal's
  `ChangeEntry` alike. Planted violations: the `compile_fail` doctests on `ChangeMeta`
  (`crates/core/src/text/cause.rs`).
  *Guards:* observability, AI-review (SEC-15).

## Command & Input

- **INV-CMD-SEMANTIC** — *(PARTLY ENFORCED — rung T for typed arguments: the `Command` enum
  (`crates/core/src/command/mod.rs:250`) and `ExCmd` (`crates/core/src/editor/ex_cmd/mod.rs:58`); rung C for
  decoupling from keys: the `input` → `frontend` edge of `forbidden_module_edges` (`spec/architecture.yaml`),
  its planted-violation case in `TestForbiddenEdgesPlanted` (`tools/tests/test_architecture.py`, #2467). Rung E for stable ids: the registry
  (`crates/core/src/command/registry.rs:129`) names only no-argument commands (`:10-12`), 28 ids against 146 `Command`
  variants and the Ex commands, with uniqueness tested (`:299`); nothing requires a command to have an id.)* A
  Command is semantic: it has a stable, namespaced ID, typed arguments, and is decoupled from any keybinding
  or command-line string. Keymaps resolve *onto* commands.
  *Guards:* CMD-1/6/7/8.
- **INV-PROFILE-ISOLATION** — *(PARTLY ENFORCED — rung X. The static conflict check
  `LayerStack::conflicts` (`crates/core/src/command/keymap.rs`) runs only as a unit test,
  `apps/tui/src/input/tests/keymap_check.rs`, over the Vim namespace tables, the Emacs layer stack and its `C-x`
  map, and the Native leader menu. The Vim Normal, Visual and operator-pending keys are a grammar in code, not
  a table, so the check does not cover them (`input/tests/chord.rs` pins them per key instead). No gate is planned
  (RFC-0049 § Inventory).)* Bindings from different input profiles never share a key space; a real
  conflict requires same profile + same sequence + overlapping context + same priority, and is detected
  statically. *Guards:* PROFILE-1/4/5.
- **INV-PRIORITY** — *(PARTLY ENFORCED — rung T and X for the scope axis (`LayerStack::push` keeps the stack
  sorted by rank and refuses a duplicate rank or id, `crates/core/src/command/keymap.rs:249-268`), N for provenance.
  the scope axis is the layer stack in `crates/core/src/command/keymap.rs`; the provenance axis has nothing to order
  yet: only built-in bindings exist, and the `keymap.*` config tables other than `keymap.lang` are read but
  not installed (`spec/config-schema.yaml`).)* Key resolution follows two ordered axes, never one flat tier
  list (D-046). **Scope** (decided, D-045): the key is offered to the active keymap **layers** by descending
  rank — temporary state → active view → buffer-local — stopping at the first layer that binds, or at a
  `sealed` layer, whose own `unmatched_key` policy then applies. **Provenance** (principle locked, ordering
  open per D-008): among bindings *within the winning layer*, workspace → user → plugin-explicit →
  plugin-suggested → built-in. Plugins cannot force global keys, and a plugin never installs a layer — only
  bindings into one. *Guards:* PROFILE-3/6/7.

- **INV-CMD-PATH** — A resolved `Command` reaches the editor through one path, the frontend's command path,
  which applies the rewrite steps and the side effects every path needs (the special registers, `.`'s fold
  and indent steps) in one coded order. The choke point is `apps/tui/src/app/session/commands.rs`
  (RFC-0049 slice 7, #2502): `Session::dispatch_resolved(cmd, via)` runs the chain's ten steps in order
  (closed folds, 'foldopen', 'formatprg'/'equalprg', 'indentkeys', the tree rewrite, hlsearch, the special
  registers, the run with its report, the re-indent, the fold opening), and the `Via` (`Typed`, `Repeat`,
  `Plain`) names which of them apply; `dispatch_repeat` runs a counted repeat; `Editing::step` runs a
  `Step` of the session's own (a mode change, a placement, the register armed), a type that admits no
  command that changes the text (an undo too goes through the path: `:earlier`/`:later` run their
  `g-`/`g+` steps with none of the chain's steps, through `Session::time_travel`, which takes a
  `TimeTravel` only the Ex line can build, so no key owner reaches it).
  Rung C: `Editing::run`, the one call of the executor, is private to that module (compiler), and clippy
  bans the executors under it, `dispatch::run_cmd`, `run_cmd_reported`, `run_repeat`, `Workspace::apply`
  and the core's `apply_command` (`clippy.toml`), with `#[expect(clippy::disallowed_methods, reason =
  "INV-CMD-PATH: …")]` on the command path's own functions in `commands.rs` and `dispatch.rs` and on the
  core's own callers of `apply_command` (`Workspace::apply`, a trace replay, `:join`, `:>`); one canary per
  banned path (`apps/tui/src/app/dispatch/canary.rs`) is the planted violation. Integration tests and
  benches that drive a bare `EditorState` or walk the core's undo with `Workspace::apply` take a file-level
  `allow`. An Ex edit is not a `Command`: it goes through `run_ex` (RFC-0020,
  D-061), and the end of every `:` line refreshes the special registers' slots (#2271).
  *Guards:* CMD-1.

- **INV-KEY-ROUTE** — A key reaches the editor through one chain, `on_key` → `route` → `route_key`: the
  macro layer, then the intercepts in a fixed order, then the input engine. Each intercept returns a
  decision, `Pass` or `Own` with the commands its key resolved to, and runs none itself; `route_key`'s one
  finishing point (`finish_owned`, `app/session/route.rs`) runs them through the command path
  (INV-CMD-PATH), and the steps after every input (`after_input`) follow. A bracketed paste's commands go
  through the same `finish_owned` and `after_input`. Whether the engine waits for the key as its own
  argument (`InputEngine::waits_for_argument`: a find, mark or register char, the command line, an Insert
  `CTRL-V`/`CTRL-K`/`CTRL-R`/`CTRL-G` prefix, an Emacs prefix key, `ESC` meta or `C-u` argument) is read once
  per key, and the boundary owners (Emacs View mode, the completion popup, the snippet `<Tab>`, the Normal
  and Insert chords, `H`/`M`/`L`) are not offered a key it waits for. Exempt: an intercept may still
  change the buffer through Ex (`&` as `:&&`, `ex_repeat_substitute`; `CTRL-Z` as `:stop`, `run_ex_line`; a placement
  through `place_cursor`; a completion's accepted edits through `run_ex`), since an Ex edit is not a `Command` (RFC-0020); and it may take an
  `Editing::step`, which admits no command that changes the text.
  An intercept chooses its `Via` by review, not by type: `Act::Run(undo, Via::Plain)` compiles and stays on
  the path (the registers step) but skips 'foldopen'.
  *Choke point and gate (rung C, RFC-0049 slices 5a-5b, #2479 #2480):* the owners live in
  `apps/tui/src/app/session/intercepts/mod.rs` and `intercepts/`, beside `emacs_files/view_mode.rs` and
  `snippet_keys.rs`; the `key-intercepts` → `command-path` edge of `forbidden_module_edges`
  (`spec/architecture.yaml`, `ruse arch deps`) forbids them a call of `.run(`, `.run_reported(`,
  `dispatch_resolved(`, `dispatch_repeat(`, `run_resolved_cmd(`, `finish_owned(` or `feed_engine(`
  (clippy cannot ban a method by caller module), with a planted case per pattern in
  `TestForbiddenEdgesPlanted` (`tools/tests/test_architecture.py`).
  *Guards:* CMD-1, PARITY.

## Plugin & Extension

- **INV-PLUGIN-NO-CORE** — *(NOT YET ENFORCED — rung P: no plugin host or extension surface exists; F-016 is
  planned.)* A Plugin cannot mutate Core state directly and never receives internal types (Rope, View,
  slotmap, undo node, renderer). It sees only handles, snapshots, commands, events, typed UI models, and
  capabilities. *Guards:* PLUGIN-1/2/3, CORE-15.
- **INV-PLUGIN-ISOLATED** — *(NOT YET ENFORCED — rung P: no plugin host or extension surface exists; F-016 is
  planned.)* A Plugin fails independently; a plugin panic/timeout never terminates the editor and never
  crosses an FFI/host boundary. *Guards:* PLUGIN-4/5, [stability
  §6/§8](../design/stability-and-observability.md).
- **INV-PROTOCOL-VERSIONED** — *(NOT YET ENFORCED — rung P: no plugin host or extension surface exists; F-016
  is planned.)* The extension surface is a versioned protocol (WASM/external process), never a Rust
  dynamic-library ABI; API, command IDs, config schema, and profiles are all versioned with deprecation
  windows. *Guards:* PLUGIN-1/14, ECO-2, CMD-6.

## Capability, Remote, Terminal

- **INV-CAP-DEGRADE** — *(PARTLY ENFORCED — rung T for the ledger's shape: each row carries its value,
  `Source` and `Confidence` (`apps/tui/src/platform/terminal/caps/ledger.rs:87-121`), and a user override outranks a probe by
  `Source`'s order. Rung E and X for its use: the ledger is built once (`detect_capabilities`,
  `apps/tui/src/platform/terminal/caps/detect.rs:12`) with `TERM` only as a low-confidence hint (`:46`), tested in
  `capabilities.rs:313-401`; nothing proves that a feature reads the ledger rather than the environment, and
  each feature's fallback is its own code (`log::degrade`, `log.rs:552`). No gate is planned (RFC-0049 §
  Inventory).)* An unsupported capability degrades (lower quality / fewer features), it does not disappear;
  capability is a confidence ledger with user override, never a bare bool, and never inferred from `TERM`
  alone. *Guards:* TERMOUT-11/15/17, TERMIN-1.
- **INV-TERM-RESTORE** — *(PARTLY ENFORCED — rung T for the restore: the terminal guard
  (`apps/tui/src/platform/terminal/guard.rs`) arms one precomputed record (the pushed modes popped, the alternate screen
  left, the cursor shown, and the cooked termios it read before raw mode), and every exit path takes it by one
  atomic swap, so it runs exactly once: the guard's drop, a suspend, a failed enter, the panic hook
  (`recover.rs`), the signal watchdog (`signals.rs`) and the crash-signal handler (`signals::on_crash`: SIGABRT,
  which `abort()` raises, the faults and the other signals whose default action ends the process, #2527). The
  crash handler restores only once the signal is sure to end the process: a previous handler that returns with
  its own action in place leaves the restore armed and the crash handler installed again
  (`a_returning_previous_handler_keeps_the_restore_armed`, `signals.rs`). Rung C for raw mode: `clippy.toml`
  bans `crossterm::terminal::{enable_raw_mode, disable_raw_mode}` outside the guard, with a canary each
  (`guard.rs`); the guard enters and leaves raw mode through them, since crossterm's decoder reads its own
  raw-mode flag (a `\n` byte is Ctrl-J only while it is set), and `normal_ctrl_h_ctrl_j_and_ctrl_n_are_motions`
  (`pty_chords.rs`) fails when the flag is left off. Rung E for the alternate screen and the pushed modes: only
  the guard writes them, which nothing checks (clippy's `disallowed-types` does not see a unit struct used as a
  value). Rung X: `Editor::assert_restored` (`apps/tui/tests/support/mod.rs`) checks the alternate screen left,
  every set mode reset, the key encoding popped (modifyOtherKeys `CSI > 4 ; 0 m` after `CSI > 4 ; 2 m`, RFC-0030
  R6, #1118; the kitty `CSI < u` after `CSI > 3 u`) and the termios out of raw mode after SIGTERM, SIGHUP, SIGINT, SIGABRT, SIGSEGV, SIGQUIT,
  SIGUSR1 and a real `abort()` (`pty_lifecycle.rs`) and a quit after two resumes (`pty_suspend.rs`);
  `every_crash_signal_gets_the_restore_handler` (`signals.rs`) checks the handler on every crash signal against
  a list of its own. Not held: SIGKILL (and the kernel's out-of-memory kill) runs nothing in the process; only a
  process outside it could restore the terminal. The editor's input fd is its own open of the terminal
  (`terminal::tty::open_private`, RFC-0030 slice 0, #2525): its `O_NONBLOCK` dies with the process, and the
  shell's open is never modified, so the record has nothing to hold for it, SIGKILL included
  (`the_shells_terminal_stays_blocking_after_the_editor_ends`, `pty_tty_reopen.rs`).)* Every way
  the process ends hands the terminal back as it was found: raw mode off, the alternate screen left, the cursor
  shown, and every mode the editor pushed (keyboard protocol, bracketed paste, mouse, focus and resize reports)
  popped. One owner arms and runs the restore; no other code enters or leaves those modes. *Guards:*
  TERMIN-2/3/4, TERMIN-9/10, stability §6.
- **INV-REMOTE-FIRST** — *(DEFERRED by [D-039] / RFC-0012 — downgraded from an active invariant to a deferred
  design commitment; ruse is a terminal modal editor first, and "remote-first from day one" is xi-editor's
  failed shape. Re-boundary trigger: ≥2 months of local dogfooding. Retained here for when it is re-earned as
  a new invariant.)* The client/remote boundary is a first-class type distinction (local path ≠ workspace
  path) present from the start, not bolted on; remote runtime and client negotiate versions and never assume
  identical builds. *Guards:* CORE-19, REMOTE-1/3/7/11.

## Failure & Observability

- **INV-ERR-CLASS** — *(PARTLY ENFORCED — rung C for its gated parts (the crate-root clippy denies, the
  `catch_unwind` ban in `clippy.toml`, `gov rust_discipline`), T for `ErrorCode`, N for context chains and
  reports. typed `Result` errors vs `debug_assert!` is live and a merge gate (D-040, D-041); the stable
  `ErrorCode` (D-082) exists since RFC-0041 slice 1 (`crates/core/src/code.rs`, #2207); context chains and
  reports are later slices.)* Expected failures are typed errors (with stable `ErrorCode`); impossible states
  are assertions; the two are never interchanged. Errors gain context while propagating and are logged once,
  at ownership boundaries. *Guards:* stability §1–§4; SEC.
- **INV-FAIL-BOUNDED** — *(PARTLY ENFORCED — rung C for not hiding a panic: clippy bans
  `std::panic::catch_unwind` (`clippy.toml`) and `gov rust_discipline` rejects `panic = "abort"` (D-041). Rung
  E and X for the core-failure path: one panic hook (`apps/tui/src/persist/recover.rs:132-150`) writes every modified
  buffer to its recovery journal and restores the terminal before the previous hook runs, tested in
  `recover.rs`. Rung N for external failure as one rule: each reader and lane bounds itself, and some
  whole-file reads have no bound (`read_to_end` in `persist/journal.rs:333` and
  `persist/journal/rescue.rs:34`; `fs::read_to_string` in `config/boot.rs:65` and `ui/file_picker.rs:81`).
  Later, after measuring: bounded-read helpers (RFC-0049 § Inventory, not yet filed).)* System stability means
  bounding each error's blast radius, not hiding errors. Core-invariant failure triggers a recovery snapshot
  and safe shutdown; external failure degrades only.
  *Guards:* stability §6/§7.
- **INV-STATUS** — *(NOT YET ENFORCED — rung P: the multi-component Health Registry is deferred by D-040; no
  per-component status state machine exists. `:checkhealth` (`apps/tui/src/app/health.rs`) is a pure report built
  from a snapshot, not a subscribed registry.)* Status is a per-component state machine with restricted
  transitions; overall health is an aggregate; the UI (status bar) only renders a subscribed Health Registry
  and never owns the state.
  *Guards:* UI, stability §11.
- **INV-ASYNC-ORDER** — *(PARTLY ENFORCED — rung T for the policy: every `LspKind` declares its `Lag` in an
  exhaustive match (`apps/tui/src/app/lsp_coordinator/requests.rs`), and D-080's rule is one function
  (`freshness`, `crates/core/src/stamped.rs`). Rung C for its use, by visibility (RFC-0049 slice 6, #2481):
  `Stamped`'s fields are private and `Stamped::admit(self, ws, lag, &mut Latest, &mut FreshnessCounts) ->
  Admitted<T>` (`Apply`, `Rebase`, `Drop`) is the one consuming accessor, applying steps 1-4 in one call;
  `Latest::admit` is private to it; `freshness()` stays as a probe that gives no payload. The compile-fail
  doctest on `Stamped` plants a read of the payload past the rule and sees it rejected. Every LSP reply and
  every diagnostics conversion (`Lag::Rebase`, per buffer) reaches its payload only through `admit`
  (`LspCoordinator::admit`); a picked code action with no origin is dropped. So the rule runs and is counted
  for every result; honouring the verdict rests on the consumer, as `Admitted::Drop` hands the payload back
  to be freed (an opaque discard is #2591). What stays at E: the TUI stamps
  (a request's revision, recorded in `send`/`send_at`), so the stamp itself is not proved (not T); and a
  solicited server `workspace/applyEdit` is judged per entry by document version, not by a `Stamped`, and only
  counted under the consumer (`count_unstamped`, #2256).)* Observable ordering is
  preserved by a single-threaded deterministic executor; arbitrary async events are never funneled directly
  into the state machine; every async response carries a request ID + revision and stale results are dropped.
  Two exceptions (D-080): a `Show` payload with no positions into the text (hover) is applied when behind, and
  a `Rebase` payload (a value that re-derives the changed span, a syntax tree) is carried to the current text
  first; every other payload with positions is `Exact` and is dropped when behind. A behind diagnostics set
  is the `Rebase` idea applied to a notification: it is carried to `Current` before it is stored, through
  the span outside it and through `Document::edits_since` inside it, the edits read with the carry's target
  snapshot (RFC-0051, D-094). *Guards:* ASYNC-1/6/9/17.

---

## Protocol & Evolution

- **INV-CONTRACT-FIRST** — *(PARTLY ENFORCED — rung X: of the three contracts in `spec/contracts/`, only
  `CONTRACT-PERSISTENCE` is `active`, with conformance tests (`apps/tui/tests/persist/journal_roundtrip.rs`,
  `journal_torn_write.rs`); `gov contracts` (`tools/rusekit/gov/contracts.py`) checks each contract file's
  integrity, not that a change to an internal type leaves a contract alone. That is review. No gate is planned
  (RFC-0049 § Inventory).)* Contracts are defined independently of implementation types; changing an internal
  Rust type is not, by itself, an API change. *Guards:* SPEC, ECO-1/17.
- **INV-ADDITIVE** — *(PARTLY ENFORCED — rung X for the one versioned format: the RJ01 journal reader skips
  fields and record kinds of a newer minor version and stops at an unknown major
  (`apps/tui/src/persist/rj01/mod.rs:1095`, `:1111`), and the legacy RJS0 journal is still read
  (`persist/rjs0.rs`). Plugin and remote protocols are declared contracts only (`spec/contracts/`). Review
  otherwise; no gate is planned (RFC-0049 § Inventory).)* Compatible evolution is additive; readers handle
  unknown variants/fields/capabilities gracefully; breaking changes require a major bump. *Guards:* ECO-2/3,
  APIX.
- **INV-PROMOTION** — *(NOT YET ENFORCED — rung P: no API has a Stable tier yet, so the rule has nothing to
  gate.)* No API reaches Stable without ≥2 independent users and a migration strategy.
  *Guards:* APIX-1.

## Render

- **INV-RENDER-IR** — *(NOT YET ENFORCED — rung P: D-014 is deferred by D-039; there is no Render Tree. The
  TUI paints a cell grid and diffs it to escape sequences (`apps/tui/src/screen/mod.rs`); the semantic Render-Tree
  IR is post-MVP (`spec/PRD.yaml` F-006 notes).)* All output is produced by lowering a single semantic Render
  Tree; no view or plugin emits backend-specific bytes (escape sequences, GPU calls) directly. *Guards:*
  TERMOUT-10, PLUGIN-8/9, RIR-*.
- **INV-RENDER-PROFILE** — *(PARTLY ENFORCED — rung T for the pinned ledger with one client: it is a private
  field of `TermGuard` (`apps/tui/src/platform/terminal/guard.rs:14-16`), probed once when the terminal is entered
  (`:170`), and the paint reads it once (`app/session/event_loop.rs:509`). Rung X: a suspend does not probe
  again (`:56`), asserted by `a_suspend_restores_stops_and_enters_again` (`guard.rs:347-361`). Rung E for
  "nothing else probes": `detect_capabilities` is `pub(crate)` (`terminal/capabilities.rs:12`) and only
  convention keeps a second caller away. There is no compatibility or enhanced profile value and only one
  client-view, so the multi-client half has nothing to hold (remote deferred, D-039). No gate is planned
  (RFC-0049 § Inventory).)* A render profile (compatibility | enhanced) is pinned per **client-view** and not
  switched mid-session on probe noise; with multiple clients, each client-view lowers the shared Render Tree
  at its own tier. *Guards:* RENDER-1/3.
- **INV-QUERY-SNAPSHOT** — *(PARTLY ENFORCED — rung T for `DocumentSnapshot` (`crates/core/src/text/snapshot.rs`,
  from `Document::snapshot`, `crates/core/src/text/document/mod.rs:1155`): only `&self` readers and no owned inner
  buffer, tested in `crates/core/tests/properties/invariants.rs:872` and `vertical_slice.rs:384`. Not a boundary:
  in-process code reads the live `Document` by shared borrow (`Workspace::document`), and no decoration
  provider exists to bound. No gate is planned (RFC-0049 § Inventory).)* Queries return immutable
  snapshots/DTOs, never live mutable core objects; any per-redraw decoration provider is bounded to a
  visible-range snapshot and runs outside the paint critical section. *Guards:* CMD-14/15, PLUGIN-2.

- **INV-REPAINT** — *(PARTLY ENFORCED — rung T for the steps after the paint: each returns `Repaint`
  (`apps/tui/src/app/repaint.rs:13`, `#[must_use]` at `:11`): `LspCoordinator::apply_pending`
  (`app/lsp_coordinator/deferred.rs:39`) and `Session::post_render`'s steps (`app/session/frame.rs:652`), and
  every caller `match`es it: the loop (`app/session/event_loop.rs:263`), `Headless::settle` and
  `Headless::screen` (`apps/tui/src/headless.rs:317`, `:466`). A dropped arm does not compile, a bare call is
  `unused_must_use`, and `let _ =` is denied by clippy (`clippy::let_underscore_must_use` at
  `event_loop.rs:5`, `frame.rs:7`, `headless.rs:310`, `:441`). The gather (`app/session/frame_gather.rs:31`)
  runs the ingest before every read it paints. The frame's layout comes before it: `ingest_pass` (`:552`)
  compares the layout inputs the ingest can change, named in one place (`LayoutInputs`, `:970`: each window's
  sign column, and a shown Terminal-Normal terminal whose grid changed), before and after (`:590`), and
  reports a change once as `Repaint::Soon`: the loop reads input already waiting without blocking, then
  lays out and paints again, so output that changes the layout every pass does not starve the keys (rung
  E). The ingest must not change an input by itself every pass: a terminal takes one size per pass, the
  largest of its windows, as nvim's does (`resize_terminals`, `:445`), and a resize to its own size is a
  no-op (`term_buffer.rs:412`, tested by `a_resize_to_the_same_size_is_a_no_op`, `:728`); a shorter window
  on it shows the grid rows that keep the cursor in view, as nvim's `adjust_topline_cursor` does
  (`grid_top`, `ui/render.rs:87`; `a_shorter_window_on_a_terminal_keeps_its_prompt_in_view`,
  `apps/tui/tests/vterm/keys.rs:464`, which also pins the largest size). Rung X:
  `apps/tui/tests/screen/repaint.rs` (a server edit declined, the references picker, a hover, a sign column and
  Terminal-Normal output, each painted with no further key within `wake_paint_bound`),
  `an_idle_terminal_in_two_windows_makes_no_passes` (`apps/tui/tests/lifecycle/sched_wakeup.rs:149`: at most one pass a
  second and no `SIGWINCH` while idle), and the unit tests
  `a_picker_opened_after_the_paint_asks_for_another_pass` (`app/session.rs:786`), the gate for the picker
  step, which its PTY case does not hold alone (another wake can paint the picker), and
  `an_ingest_repaint_is_reported_once` (`:807`). The mutants are recorded in the #2469 commits, not as
  committed planted cases. Not covered: a new layout input that the ingest can change must join
  `LayoutInputs`, and nothing enforces that, nor that the ingest cannot change it every pass by itself.)*
  A change to what the screen shows is painted without waiting for further input: every step that runs after a frame's
  paint reports whether it changed the screen, and the loop paints again before it blocks when it did. The frame's
  gather ingests first and then reads what it paints; the layout, read before the ingest, is laid out again when the
  ingest changed one of its inputs.
  *Guards:* SCHED-002 (screen refresh outranks background work).

## Scheduler

- **INV-SCHED-1** — *(PARTLY ENFORCED — rung C for threads (`apps/tui/tests/guards/threads.rs`,
  planted case at `:163`), T and X for the lanes and the pool, N for parse coalescing. D-079's `sched` module
  (`apps/tui/src/sched/mod.rs`, RFC-0038 slices 1-3) owns each `:terminal`'s PTY reader and writer and each
  language server's reader and writer as lanes with a bound, an overflow policy and a cancel token (a
  terminal's tripped by its buffer's wipe), wakes the loop instead of a tick on Unix, and feeds their output
  within one per-pass ingest budget; the LSP requests in flight are task records, cancelled when their buffer
  is wiped (`$/cancelRequest` is slice 4). CPU jobs run on its worker pool (`sched/pool.rs`, one worker
  started by the first job), the journal's base hash first, and come back through a bounded completion queue
  drained on the loop in `seq` order; a job whose buffer is wiped is skipped, or its result dropped as stale.
  Slices 1-3 make it true for v0's scope (RFC-0038 § Reference Invariants) except its parse half: nothing
  coalesces or cancels parses yet (slice 5). Stale LSP replies are dropped by revision (INV-ASYNC-ORDER). v0
  scope (D-079): "background work" is work the session starts that outlives the command that started it. Out
  of scope: process infrastructure (the signal watchdog, the child reaper), command-scoped helpers joined or
  abandoned before their command returns (the shell filter's feeder and reader in `apps/tui/src/platform/shell/`, the
  non-Unix clipboard reader), and `ruse ssh`'s probe. "No unregistered thread" is gated by
  `apps/tui/tests/guards/threads.rs` (#2204): a `thread::spawn` or `thread::Builder` outside `sched/`
  fails unless its file is on the test's allowlist, which names each site and why; the journal hash left it
  with slice 3, and the LSP reader and writer with #2221, which starts them through `sched::Pump::spawn` on
  the lane's pump.)* All background work is owned by a central scheduler; user input and screen refresh always
  outrank background tasks; duplicate per-document index/parse requests are coalesced and superseded requests
  cancelled. *Guards:* SCHED-1/3/4/8. (D-079 settles the v0 pass order, ingest budget and lane bounds;
  per-owner budgets, fairness weights and deadlines stay open — D-018.)

- **INV-WAKE** — *(PARTLY ENFORCED — rung X for the wake flags: `Waker::wake` and `Scheduler::sleep`
  (`apps/tui/src/sched/mod.rs:145`, `:705`) store one flag then load the other (`SeqCst`), so a pump's wake is
  either seen by the loop before it blocks or signals it, and `a_wake_racing_the_sleep_is_never_lost`
  (`apps/tui/src/sched/tests.rs:283`) races them. Rung C for the entry: every terminal event is asked for
  through `apps/tui/src/platform/terminal/events.rs` (`next` `:160`, `read` `:120`, `open` `:70`; `input_waiting`
  `:317`, asked by the ingest's input check and the typeahead paint hold, reads `FIONREAD`, then ruse's
  decoder's queue, or asks crossterm only after a read may have left decoded events), and `clippy.toml:70-71`
  bans `crossterm::event::{poll, read}` everywhere else, with a canary each (`events.rs:370`); the entry never
  asks crossterm with a zero timeout, which its level-triggered source would answer without looking. Rung X
  for the source (RFC-0030 R4, D-071): on Unix the loop reads through ruse's own reader
  (`terminal/input/reader.rs`), one level-triggered `poll(2)` (macOS `select(2)`, `wait_ready` `:303`, `:331`)
  on the tty, a wake pipe and a signal pipe at every wait, and one read per readiness (`read_once` `:178`); the
  doorbell (`signals::ring_loop`) writes the wake pipe, so a wake is never a resize, and when a key and a wake
  are ready in one wait the key is returned and the wake pipe stays readable for the next
  (`a_key_and_a_wake_together_give_the_key_then_the_wake`, `terminal/input/reader/tests.rs`). Under
  `RUSE_INPUT=crossterm` (the rollback switch) the wake is a self-sent `SIGWINCH`, reported by crossterm's
  level-triggered Unix source (`use-dev-tty`, `apps/tui/Cargo.toml:65`); the edge-triggered mio source dropped
  the tty behind a signal (#2288). `a_key_ready_with_a_wake_in_one_wait_is_read`
  (`apps/tui/tests/lifecycle/sched_wakeup.rs:624`) forces a wake and a key into one wait through a debug-build hook
  (`RUSE_DEBUG_COLLIDE_DIR`, `app/session/event_loop.rs:862`) and fails on the mio source;
  `a_key_right_behind_a_sigwinch_is_read` (`:578`) does it with real signals under load. No static check sees
  the Cargo feature; the test is the gate RFC-0049 R3 chose for this rule (slice 3, #2288). Off Unix there is
  no waker (tick mode). Rung X for the read: no read of the terminal blocks once the bytes in hand are
  consumed. Before raw mode the guard puts a private `O_NONBLOCK` open of the terminal device on fd 0
  (`terminal::tty::open_private`, libuv's `uv_tty_init` rule, RFC-0030 slice 0, #2525), so a read returns
  `EAGAIN` and the reader goes back to its wait; `a_partial_escape_sequence_does_not_block_a_resize`
  (`apps/tui/tests/terminal/reopen.rs`) fails without it. Rung X for a partial: a partial escape sequence holds
  neither the loop nor its key. The session's escape timer (RFC-0030 R3: `terminal/input/deadline.rs`, the
  reader's `escape_wake`, `Session::poll_ms`, the timers step's `events::expire_due`) resolves it after the
  profile's deadline from its last byte, and the key after it is read (#2627,
  `the_key_typed_after_a_lone_partial_is_never_lost`, `apps/tui/tests/terminal/reader.rs`); only the Emacs
  editing keymap's nil (`emacs.escape_sequence_timeout`, the default) waits for the next byte, by design, as
  Emacs does. A hang-up (EOF, `EIO`, `ENXIO`) ends the session through the normal exit path, never a spin
  (`a_hang_up_without_sighup_ends_the_session`). Rung C for the reader against `std::io::stdin` only:
  `clippy.toml` bans it (a blocking read, and a buffer `poll` cannot see); `tty::stdin_is_terminal` (an
  `isatty`) and `ruse agent`'s stdio carry the `#[expect]`, with a canary in `tty.rs` (#2633). Rung E for the
  other paths to fd 0 (`libc::read(0, …)`, `File::from_raw_fd(0)`, an `fcntl` on it): review only; the
  terminal is read through `terminal::tty::fd()`. `rustix` is not a direct dependency, so
  `rustix::stdio::stdin` is not reachable. `RUSE_TTY_REOPEN=0`, or a failed reopen (logged `degrade terminal
  tty_reopen`), leaves the shell's blocking open on fd 0, as before
  (`the_off_switch_keeps_the_shells_open_and_says_so`). Not held under `RUSE_INPUT=crossterm`: crossterm's
  parser keeps a partial with no deadline, and the key after it can be lost (#2627's bug, the rollback
  switch's known cost until slice 4 removes it).)*
  The event loop
  never blocks while there is work it must take: a wake from background work and the readiness of user input
  are each either seen before the loop waits or end its wait, and neither hides the other.
  *Guards:* SCHED-002 (user input outranks background work), INV-SCHED-1.

## Child Processes

- **INV-CHILD** — *(PARTLY ENFORCED — rung C for "no other code spawns, signals or reaps a child" and for
  the spawn policy (#2468, #2470-#2472): clippy bans `std::process::Command::{new, spawn, output, status}`,
  `std::process::Child::{kill, wait, try_wait, wait_with_output}`, `CommandExt::{pre_exec, before_exec}` and
  `libc::{fork, forkpty, posix_spawn, posix_spawnp, system, popen, execve, execvp, execv, execl, execle,
  execlp, kill, killpg, waitpid, wait, waitid, wait4}`, plus the Linux-only `libc::{vfork, clone, execvpe,
  fexecve, sigqueue, daemon}` and the macOS-only `libc::execvP` (`clippy.toml:17-59`; denied at
  `apps/tui/src/lib.rs:13`, `crates/core/src/lib.rs:21`). `CommandExt::exec` is not banned: it replaces this
  process and makes no child. The whole policy has one owner, `apps/tui/src/platform/child/`: a child starts only
  through `child::Spec::spawn(ChildClass)` (`:!` shells, clipboard tools and their `PATH` probe, the remote
  agent), `Spec::spawn_workspace` (language servers) or `child::pty::spawn` (the `:terminal` fork), each of
  which applies its class's signal reset, own session or group, environment and stdio (`child/spec.rs`, its
  table); `Spec` never hands out its `Command`. Stdio by class (#2474): a stdin or stdout the caller leaves
  unset is null, and stderr is the class's (null; the `Transport` class's is a pipe its client drains to
  headless `ruse ssh`'s stderr) unless the caller gives a `Sink`. What a caller may name is typed
  (`child::Io`: null or a pipe to the editor; `Source`, `Sink`: that or a pipe end or file it owns), so
  `Stdio::inherit`, std's default and a `Stdio` made from the editor's own streams cannot be named, and no
  child inherits the editor's terminal by default. A deliberately duplicated terminal fd (a `File` or
  `PipeWriter` from a dup of fd 0-2, or `/dev/tty` opened) is not prevented by type; no production site
  does it (#2597). Every operation on a running child goes through its
  `ChildHandle`, which never hands out a `Child` or a pid to signal by; the ending operations take the
  handle, so a reaped child is never signalled through it. `reap`'s pid functions are private to `child/`
  (visibility; tests, exempt from the ban, reach them). The sanctioned calls carry
  `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` in `child/` (`spec.rs`, `pty.rs`,
  `reap.rs`, `signals.rs`) and on three named sites outside it that signal no child: the self-signal
  (`signals::ring_loop`, `signals.rs:82`: the loop's doorbell under `RUSE_INPUT=crossterm`, RFC-0030 R4; ruse's
  reader takes a pipe byte instead), the own-group stop (`signals.rs:485`) and the journal owner's liveness
  probe (`persist/journal/owner.rs:121`). Unit tests are exempt at the crate root
  (`apps/tui/src/lib.rs:21-27`), and eleven integration-test and bench files by a file-level `allow`. One canary
  per banned path (`apps/tui/src/platform/child/canary.rs`) is the planted violation and fails the build when a path
  stops resolving. The live process groups suspend and the watchdog signal (`child::groups`, #2472) hold the
  `Workspace` class; a leader leaves them under their lock before any reap (`reap::try_reap`), and a pass
  holds the lock across its check and its kill. Not proven: the `cfg(not(unix))` branches of `ChildHandle`
  (`child/spec.rs`), as no CI job runs clippy on Windows. The teardown's shape (SIGTERM first, SIGKILL
  last, a bounded reap) is per escalation, each named in `child/reap.rs` (`SHELL`, `TRANSPORT`), at its site
  (`clipboard::TOOL_END`; `pty::HANGUP`, which sends SIGHUP before SIGTERM) or in `reap::end_server` (language servers, RFC-0050), and checked by
  each site's tests, not by a gate: the remote agent's end (`ChildHandle::end_agent`, #2474) waits for its
  own exit, then sends its group SIGTERM, then SIGKILL, then reaps it within `KILL_GRACE`; however the
  leader exits, what is left of its group is SIGKILLed before the leader is reaped, as `reap::end_group`
  does for a cancelled shell command (`remote/client.rs` tests, by the reap trace and a member's FIFO).
  `reap::wait_or_end` (the clipboard tools) leaves the group of a leader that exited by itself alone: a
  tool may fork the process that serves the selection.)* Every child
  process the editor starts goes through one spawn policy and one teardown: it starts with every signal at its
  default action and none blocked, leads its own session or process group, gets its environment and stdio by
  its class (D-077), and is ended by SIGTERM to its group, then SIGKILL, then a reap bounded by a deadline. No
  other code spawns, signals or reaps a child. Close-on-exec is not part of this rule: it is set where each fd
  is created (RFC-0049 § Inventory).
  *Guards:* XPLAT-003, SEC (a child inherits no signal state or terminal it should not).

## Trust

- **INV-TRUST-1** — *(PARTLY ENFORCED — rung T for the workspace's children (#2477): a language server, the
  only child run on the workspace's behalf, starts only through `child::Spec::spawn_workspace`, which takes a
  `trust::Trusted`. Its field is private to `apps/tui/src/config/trust.rs`, it is neither `Clone` nor `Copy`, and its
  two constructors are the user's decisions, each banned by clippy (`clippy.toml`) outside its one site:
  `Trusted::at_startup` (`RUSE_TRUSTED_WORKSPACES`, `workspace.trusted_roots`; `load_startup`,
  `app/session/event_loop.rs`) and `Trusted::by_command` (`:trust`, `grant_trust`,
  `app/lsp_coordinator/trust.rs`), with one canary each in `trust.rs`. `LspCoordinator` holds
  `Option<Trusted>`; `:untrust` drops it. The other children are not the workspace's: the programs a
  config could name for them (`editor.shell*`, `formatprg`, `equalprg`) are `security_locked`, so a
  workspace layer never sets them (`spec/config-schema.yaml`). Rung E for the rest: a buffer's file is given
  to a server only inside a trusted root (`trust::file_in_roots`, `app/lsp_coordinator/trust.rs`), and the
  `.ruse/` config layer loads only under a recorded trust hash (`config/load.rs`), each a predicate its
  consumer calls. Plugin and AI principals, capability gating and AI review have no subsystem yet (F-016,
  F-020).)* No code executes before a workspace-trust decision;
  principals (core/official-plugin/third-party-plugin/workspace-repo/remote/terminal-output/AI) carry
  distinct trust levels; new permissions are never auto-approved; side effects are capability-gated; AI
  changes are reviewed before apply.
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
