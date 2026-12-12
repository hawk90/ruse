---
doc: buffer-arena-and-global-state
project: ruse
title: "Buffer arena — workspace-global state, dispositions, and kinds"
summary: >
  The field-level design behind RFC-0018/D-057: how editor-global state (registers, uppercase/global
  marks, the cross-buffer jumplist, the alternate file) moves from per-View `EditorState` to a
  Workspace-owned store lent in by the swap-trick, and how buffer `Disposition` + `BufferKind` are added.
  Specifies the contract (ownership split, algorithms, edge cases), not the concrete Rust types (D-038).
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../rfc/accepted/RFC-0018-multi-buffer-arena.md
  - view-window-workspace.md
  - positions-history.md
  - register-model.md
  - persistence-and-recovery.md
  - ../../spec/DECISIONS.md
---

# Buffer arena — workspace-global state, dispositions, and kinds

> **Status (2026-11-03).** RFC-0018 is accepted and D-057 amended (#508). Shipped: registers on the Workspace and
> `"#` (#1114), a buffer kept loaded and hidden when its last window closes (#1044), uppercase marks kept with
> their own buffer (#1103), and marks, the jumplist and the change list following edits as line anchors (#1124).
> Remaining: cross-buffer global marks (F-032), lowercase marks per buffer instead of per View (#636), jumplist
> entries as `(DocumentId, Anchor)`, `Disposition`/`BufferKind`, the retirement Effect, editable `q:`, and
> other-buffers completion. The Problem section below describes the code before these slices.

<!-- code-blocks: illustrative — concrete types live in crates/core/src/{workspace/mod.rs,editor/mod.rs,register.rs}
     and are the source of truth (D-038). Blocks here specify the CONTRACT, not the definition. -->

## Problem

The multi-buffer arena exists (`crates/core/src/workspace/`, F-007). What does not exist is the layer
that lets state be **shared across buffers** or **point into another buffer**. Concretely, three fields
that Vim/Emacs treat as editor-global are stored on `View` and cloned on `:split`:

- `registers: RegisterStore` (`View`, `crates/core/src/editor/mod.rs`)
- `named_marks: [Option<usize>; 26]` (a-z only, raw offsets)
- `jumps: Vec<usize>` / `jump_idx` (single-buffer offsets)

`:split` clones the whole `View` (`Workspace::split`), so these diverge between panes; and the
swap-trick (`crates/core/src/workspace/mod.rs`) only ever reconstitutes the **focused** `(Document, View)` into an
`EditorState`, so cross-buffer code has nowhere to stand. Buffers also have no lifecycle model
(no Listed/Unlisted/Hidden, no kind), so a special buffer (editable `q:`, picker results) has no home.

This blocks: uppercase/global marks (`mA`-`mZ`), the `"#` register, an editable `q:`, and cross-buffer
keyword completion. (`:ls`/`:bnext`/`:bprev`/`:bd` work, and the buffer and file pickers ship as overlays in
`apps/tui/src/ui/buffer_picker.rs` and `file_picker.rs`.)

## Goals

- **G1** Editor-global state is owned by the `Workspace`, reached by method/handle (INV-NO-GLOBAL-STATE),
  and lent into the transient `EditorState` per command via the extended swap-trick.
- **G2** Registers become global across buffers (fixes the split-clone divergence; Vim model, D-026).
- **G3** Uppercase/global marks and the cross-buffer jumplist are `(DocumentId, Anchor)` entries in the
  Workspace store (INV-ANCHOR; the C-POSHIST containers of D-027).
- **G4** Buffers gain a `Disposition` (Listed/Unlisted/Hidden) and a `BufferKind` (Ordinary/Scratch/
  NoFile/Interactive), enabling `'hidden'` semantics and special buffers.
- **G5** Buffer retirement is observable so frontend `DocumentId`-keyed maps prune deterministically.
- **G6** INV-DOC-VIEW, the two-crate boundary (D-039), INV-TXN/INV-UNDO are all preserved.

## Non-goals

- **Session save/restore** (mksession/shada) — the serialized form of the global store; deferred
  (view-window-workspace.md §8.3). Keeps this change internal (no persistent-format contract).
- **Multi-client scope** (D-012) — whether some registers become per-client; single workspace/client here.
- **Generational handles** (INV-HANDLE) — the `None`-hole + assert model is kept; hardening is separate. (D-081
  later decided never-reused ids instead of generations, with live-only arenas and private id fields.)
- **Recursive layout tree / tab pages** — layout stays the flat MVP list (`workspace/mod.rs` module docs).
- **The full multi-selection Selection set** (NAT-5, D-027) — orthogonal; not required here.

## Terminology

Uses the glossary (spec/PROJECT.md) and view-window-workspace.md terms (Buffer, View, Window, Buffer
list). New local terms:

- **Editor-global state** — state Vim/Emacs share across all buffers of one editor session: registers,
  uppercase/global marks, the alternate file. *Workspace-scoped*, not process-global.
- **Global store** — the illustrative name for the `Workspace`-owned aggregate holding editor-global state.
- **Cross-buffer position** — a position that names a buffer other than the one it is stored against:
  `(DocumentId, Anchor)`. Requires an anchor because the target buffer is editable while unfocused.

## Invariants

- **INV-DOC-VIEW** — no view-local state moves onto a Document; global state goes to the Workspace.
- **INV-NO-GLOBAL-STATE** — the global store is one component's owned state, reached by method, not an
  ambient singleton.
- **INV-ANCHOR** — cross-buffer positions are anchors in the target Document's store.
- **INV-HANDLE** — buffers/views/anchors referenced by typed id.
- **INV-BUFFER-KIND** — `BufferKind` selects the mutation contract.
- **INV-TXN / INV-UNDO** — unchanged.

## Proposed design

### Ownership: what is global vs. buffer-local

The dividing line follows Vim/Emacs semantics, not implementation convenience.

**Global (moves to the `Workspace` global store):**

| State | Today | Rationale |
|---|---|---|
| `RegisterStore` (unnamed, `a`-`z`, `"0`, `"1`-`"9`, `"-`, `"+`/`"*` mirror) | `Workspace.registers` (`workspace/mod.rs`), lent into `View.registers` (`editor/mod.rs`) for one command by the swap-trick (D-057 slice 2, #944) | Vim registers are global; D-026 "one shared store" |
| Uppercase/global marks `mA`-`mZ`, special globals | absent (`named_marks` a-z only) | Vim `mA`-`mZ` are global; D-027 `NamedMap` |
| Alternate buffer `alt` + `"#`/`"%` bridge | `alt` on Workspace (`workspace/mod.rs`); `"#` absent | one alternate per window-set; already partly here |
| Last search pattern / last Ex line (`"/`, `":`) | synced per-command (`set_special_registers`, `workspace/registers.rs`) | already effectively global; formalize |

**Buffer-local (stays on `View`, or per-Document):**

| State | Home | Rationale |
|---|---|---|
| cursor, mode, `top` (scroll), `curswant`, `anchor`, `caret` gravity | `View` | INV-DOC-VIEW; two views differ |
| lowercase marks `a`-`z` | `View` (per-buffer in Vim) | Vim `a`-`z` are buffer-local |
| Emacs `mark`, `last_visual` (`` `< ``/`` `> ``/`gv`) | `View` | region/selection is view/buffer-local |
| change list `changes`, `change_start/end` (`` `[ ``/`` `] ``), `last_insert` (`` `^ ``) | `View` | Vim change marks are buffer-local |
| replace/block-insert sessions, `auto_indent_pending` | `View` | transient per-session |
| indent/text_width/search_case config snapshot | `View` (until a config loader) | per-buffer overridable |

**Jumplist** is the nuanced one: Vim's jumplist is **per-window**, but each entry may point into another
file. So it stays per-View, but each entry becomes `(DocumentId, Anchor)` instead of a bare offset
(G3). This is Vim's model (and Helix's), decided as RFC-0018 OQ-4; nvim-oracle fixtures for cross-file
`CTRL-O` pin it when the slice lands.

### The extended swap-trick

Today (`Workspace::with_view`, `workspace/mod.rs`):

```rust
// illustrative
let view = self.views[vid].take();
let doc  = self.docs[slot].take();
let mut st = EditorState::from_parts(doc, view);
let effects = apply_command(&mut st, cmd);
let (doc, view) = st.into_parts();
self.docs[slot] = Some(doc);
self.views[vid] = Some(view);
```

After (the global store is lent in for the command's duration):

```rust
// illustrative — `global` is the Workspace-owned store, borrowed mutably per command
let view = self.views[vid].take();
let doc  = self.docs[slot].take();
let mut st = EditorState::from_parts(doc, view, &mut self.global);
let effects = apply_command(&mut st, cmd);
let (doc, view) = st.into_parts();   // returns the borrow; global stays in the Workspace
self.docs[slot] = Some(doc);
self.views[vid] = Some(view);
```

**Soundness:** ruse is single-threaded and runs one command at a time (D-002); no other buffer/view is
reachable during the command (other Views hold only ids), so a unique `&mut` to the one global store for
the command is sound — the same argument that makes today's `take()` swap sound. The `~20` sibling ops
(`substitute`, `global`, `delete_lines`, `yank_lines`, `join_lines`, `shift_lines`, `move_lines`,
`copy_lines`, `put_lines`, `read_lines`, `filter_lines`, `sort_lines`, `apply_edits`, the snapshot
readers, …) each take the same extra borrow. The planner/commit code reaches registers/marks through
`EditorState` accessors already; only the accessor's backing field changes owner.

### Cross-buffer marks and jumps

```rust
// illustrative Workspace API
fn set_global_mark(&mut self, name: char /* A-Z */, id: DocumentId, at: usize);
fn goto_global_mark(&self, name: char) -> Option<(DocumentId, usize)>; // resolves the anchor now
```

- `set_global_mark` creates an anchor in the target `Document`'s `AnchorStore` (INV-ANCHOR) and records
  `(DocumentId, AnchorId)` in the Workspace `NamedMap`.
- `goto_global_mark` resolves the anchor to a current offset; the **frontend** then `focus_buffer`s the
  target. When the entry has degraded to `(path, line, col)` because its buffer was wiped, the frontend opens
  the path and the entry re-attaches (below). Surviving a *restart* is session persistence (ShaDa), still
  out of scope.
- Retiring a `DocumentId` never leaves an entry dangling, and does not simply prune either (rule added at
  acceptance, RFC-0018 §Acceptance): each global mark and cross-buffer jumplist entry into a **named** buffer
  degrades to `(path, line, col)`, Vim's file mark with a file name; opening that path again re-attaches every
  degraded entry as an anchor in the new `Document` (`(line, col)` clamped into the new text); jumping to a
  degraded entry opens the file first. Entries into an **unnamed** buffer are dropped. The path match is the
  frontend's (`buffer_for_path`), because the core does no IO.
- `:marks` merges the focused View's lowercase marks with the Workspace uppercase marks.

### Buffer lifecycle: the listed bit + BufferKind

Amended by [D-081](../../spec/DECISIONS.md) ([RFC-0040](../rfc/accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md)
K-A): the parallel `Disposition { Listed, Unlisted, Hidden }` array is not built.

```rust
// illustrative — RFC-0040 R4; nvim 'buftype' names
enum BufferKind { Normal, NoFile, Terminal } // more variants as consumers arrive
```

- `BufferKind` is a field of the `Document` (RFC-0040 slice 3, landed with #945), so `Document::snapshot` can copy it
  (RFC-0039 slice 6); a kind change goes through the Document, as nvim's `'buftype'` is a buffer option.
- The *listed* bit stays on the workspace's buffer list (`buffer_order`): `buffers()` (`:ls`) lists it;
  `:ls!` and unlisted buffers come with the `:bdelete`/`:bunload` follow-up (RFC-0040 B2, B3).
- "Hidden" is derived (loaded, no window), as in nvim, not stored: `close_focused` and `:only` keep a buffer
  without a window loaded; `remove_buffer` wipes. The `E89`/unsaved guard stays with the caller.
- `NoFile` backs the editable `q:` buffer and picker-results buffers (RFC-0034's Scratch, D-075 as amended);
  it is exempt from `:w` (no `Files` entry). `Terminal` is the terminal/PTY kind (F-011).

### Retirement observability

Landed with RFC-0040 slice 2 (#945, D-081 R3): every retire path appends to a drained list instead of
returning (or emitting an `Effect` with) what it retired, since the frontend calls `remove_buffer`,
`close_focused`, `only` and `reload_focused` directly, outside `apply`.

```rust
// illustrative — crates/core/src/workspace/lifecycle.rs is canonical
enum Lifecycle { BufferWiped(DocumentId), ViewRetired(ViewId), Replaced { doc: DocumentId, reason: Replace } }
impl Workspace { fn take_lifecycle(&mut self) -> Vec<Lifecycle>; }
```

- `remove_buffer` records each View of the buffer as `ViewRetired`, then `BufferWiped`; `close_focused`,
  `close_windows_showing` and `only` record `ViewRetired`; `reload_focused` and `replace_snapshot` record
  `Replaced` (`Reload`, `Snapshot`).
- The session drains the list once per pass, before the frame, and after each Ex command (so a `+cmd` or a
  `|` command sees the result), and prunes every map it keys by a `DocumentId` or a `ViewId` in one place
  (`app/session/lifecycle.rs`): `Files` (with the no-file format and `'scrollback'`), highlighters,
  terminals, folds and fold anchors, journal writers and failures, `disk_changed`/`disk_warned`,
  `view_mode`, `buffer_used`, the `'readonly'` state, and the LSP coordinator's documents, trust cache and
  diagnostics. On `Replaced { Reload }` it drops the re-read buffer's folds (RFC-0040 R2 steps 2-4).
- A debug-build walker (`Session::assert_no_retired_ids`, after each drain and in the headless
  `assert_invariants`) panics on a map key that names a wiped buffer or a retired View; this includes the
  `Files` key with no live buffer.
- `remove_buffer` repoints each window through `view_for_buffer`, so a `:bd` reuses the replacement's hidden
  View instead of leaving one behind (RFC-0040 P16).
- LSP `didClose` on `BufferWiped` landed in v0.2.14 (#783). `Replaced { Reload }` (`:e!`) reaches the server as
  a ranged or full `didChange` of the new text, not as close and reopen (D-081, D-085 amendments).

### The unblocked features (consumer sketches)

- **`"#` register:** resolved like `"%`: `set_special_registers` gains an `alt_file` param the frontend
  fills from `alt` + `Files`. Read-only.
- **Editable `q:`/`q/`/`q?`:** a `Scratch` buffer seeded with history lines; `<CR>` on a line extracts it
  and runs it through the `:normal`/`:g` driven-command re-entry executor. Replaces `cmdwin.rs`'s
  read-only overlay.
- **Other-buffers completion:** `keyword_completion` iterates `buffer_order` (Listed) reading each
  `Document`'s bytes rather than only `focused()` (`Workspace::keyword_completion`).

## Failure modes

- Global mark/jump into a wiped buffer → resolve returns `None` → no-op/bell (Vim), never a panic.
- Retirement/map desync → surfaced by the lifecycle drain's debug walker (`assert_no_retired_ids`).
- `q:` malformed line → normal Ex typed-error path (status line).

## Recovery behavior

No new recovery surface. Buffer text still recovers via the existing journal/panic-hook path
(persistence-and-recovery.md, D-005/D-040). The global store is in-memory only (no persistence in scope).

## Security impact

None new (see RFC-0018 §Security). `q:` runs only user-edited, `<CR>`-confirmed lines; no new core IO.

## Performance impact

Register/mark access stays O(1) (field re-homed). Cross-buffer positions are anchors (bounded update cost,
INV-ANCHOR); global sets are small (bounded ~100). Other-buffers completion is O(listed bytes) per
completion *start*, not per keystroke; cache-able. Text store and parse/render hot paths unchanged (D-042).

## Compatibility impact

Internal only. `View` loses `registers`/global-mark/global-jump portions; `Workspace` gains the store;
`from_parts`/`into_parts` gain the borrow (`pub(crate)` seam, used by the swap-trick + oracle). Public
`apply_command`/`cursor()` unchanged. No persistent format. The parity oracle
(`apps/tui/tests/parity_compare.rs`) gets a test constructor providing a global store (registers-global is
*more* Vim-faithful).

## Observability

Retirement is a drained list of `Lifecycle` events (map-leak hook, RFC-0040 R3). `:ls`/`:marks`/`:registers`/`:jumps` snapshots continue via
the swap-trick; uppercase `:marks` and `:registers` reflect the global store post-migration.

## Alternatives

See RFC-0018 §Alternatives (per-View + sync; state on Document; process-global singleton; one big PR;
overlay-forever `q:`) — all rejected there with rationale.

## Rejected approaches

- **Global state on `Document`** → violates INV-DOC-VIEW.
- **Process-global singleton** → violates INV-NO-GLOBAL-STATE + D-002.
Do not re-litigate; the `Workspace` is the single owner.

## Migration strategy (slices)

1. **Slice 1 — buffer lifecycle + `"#` + other-buffers completion (no ownership move).** *Partly landed:* `"#`
   (#1114); a buffer whose last window closes stays loaded and hidden (#1044); retirement is observable as a
   drained `Lifecycle` list (RFC-0040 slice 2, #945); `BufferKind` is a Document field (RFC-0040 slice 3).
   Other-buffers completion remains.
   Add `Disposition`/`BufferKind`; make retirement disposition-aware and observable; wire `"#`; iterate
   `buffer_order` in `keyword_completion`. Unblocks `"#`, `'hidden'`, cross-buffer completion. No swap-trick signature change.
2. **Slice 2 — register store to the Workspace (the ownership move).**
   Move `RegisterStore` off `View`; extend `from_parts`/`into_parts` + the ~20 swap-trick ops to lend the
   global store; give the oracle a test constructor. Fixes the split-clone register-divergence bug. This is
   the reviewable core of D-057. **Landed (#944)** in a narrower form: the `Workspace` owns the store and the
   swap-trick lends it into the swapped-out `View` (`Workspace::lend`/`reclaim`), so `from_parts`/`into_parts`
   and the oracle's `EditorState` path are unchanged; a View at rest holds an empty store. Scope taken: one
   store per workspace (Vim), which answers the register-scope open question.
3. **Slice 3 — uppercase/global marks + cross-buffer jumplist.** *Partly landed:* uppercase marks with their own
   buffer (#1103); every mark, the jumplist and the change list carried through edits by line anchors (#1124).
   Cross-buffer `` `A ``, `(DocumentId, Anchor)` jumplist entries and the degrade-on-retirement rule remain.
   Add the Workspace `NamedMap` for `mA`-`mZ` as `(DocumentId, Anchor)`; convert jumplist entries to
   `(DocumentId, Anchor)`; wire `` `A ``/`:marks` merge; frontend `focus_buffer`-then-place. Optionally
   migrate lowercase marks to anchors.
4. **Slice 4 — editable `q:`/`q/`/`q?`.**
   A `Scratch` buffer seeded with history; `<CR>` extract-and-execute via the driven-command executor;
   replace the read-only overlay. Depends on slice 1 (BufferKind).

Each slice leaves the tree green and is independently shippable.

## Test strategy

- **Slice 1:** unit tests for `Disposition` filtering in `:ls`/`:ls!`; `'hidden'`/`:bd` retention;
  retirement returns the correct retired-id set; `"#` resolves to the alternate; completion pulls a keyword
  that exists only in another Listed buffer.
- **Slice 2:** the existing per-op swap-trick tests stay green; a new test: yank in buffer A, `:b B`, paste
  → text present (the divergence bug's regression test); split then yank in one pane → visible in the other
  pane (Vim). The parity oracle suite stays green.
- **Slice 3:** `mA` in file A, `:b B`, `` `A `` → focus returns to A at the marked position after edits to
  A while unfocused (anchor survival); jumplist `CTRL-O` crosses files; nvim-oracle fixtures for
  cross-file jumps.
- **Slice 4:** open `q:`, edit a line, `<CR>` runs the edited command; `<CR>` on an unedited history line
  reruns it; error line → status error; no infinite recursion on a `q:` line that opens `q:`.
- **Property tests:** global marks/jumplist entries never resolve into a retired buffer (retirement prunes);
  registers survive N random `:b` switches unchanged.

## Open questions

Resolved at acceptance (2026-11-03); the full text is RFC-0018 §Open questions, answered.

1. Lowercase marks are anchors: done (#1124). Per-buffer instead of per-View storage is #636.
2. Registers are workspace-global: done (#1114).
3. `q:` reuses the `:normal`/`:g` driven executor (the session key path, #1096), with nvim's E1292 refusal of a
   nested command-line window and the existing E192 `:normal` depth limit.
4. Jumplist per View, entries `(DocumentId, Anchor)` (Vim, Helix).
5. Generational handles: separate issue #973 (D-081: never-reused ids, no generations).
6. Buffer picker in scope; the file picker is a later consumer of CAP-FS/CAP-SEARCH.
