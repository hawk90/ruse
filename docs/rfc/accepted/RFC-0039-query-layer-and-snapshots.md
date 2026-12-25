---
doc: rfc
project: ruse
title: "RFC-0039: The query layer and snapshots: one line index, one freshness rule, inventoried caches"
summary: >
  query-and-snapshot.md promises a Query trait with a six-entry catalog, a DocumentSnapshot that carries a line
  index, diagnostics, syntax and buffer kind, stamped async results with one freshness rule, and caches with
  complete keys. No Query trait exists; DocumentSnapshot carries none of the promised fields and has no
  production caller; the line starts are computed by four separate scans; each LSP reply kind guards its own
  freshness, two not at all; and the caches are undocumented and unmeasured. This RFC measures what runs today, compares keeping ad-hoc caches under one
  freshness rule, a memoising Query engine keyed by revision, and salsa, and recommends the first: the core
  snapshot carries the core's carried line index (and buffer kind once it exists), one `Stamped<T>` rule
  classifies every async result, every cache is inventoried with a complete key, counters and a
  cached-versus-fresh test, and the Query trait and catalog wait for a reader that crosses a thread,
  plugin or remote boundary. Accepted 2026-12-09 (D-080); its seven open questions were decided by the lead
  under the maintainer's delegation (Q2 with `versionSupport` in slice 4; Q6: #1020 gets its own design).
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/query-and-snapshot.md
  - ../../design/scheduler.md
  - ../../design/lsp.md
  - ../../architecture/architecture.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0012-collapse-to-two-crate-editor.md
  - ../accepted/RFC-0037-view-local-folds.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/design-requirements.yaml
  - ../../../spec/perf-baseline.yaml
---

# RFC-0039: The query layer and snapshots: one line index, one freshness rule, inventoried caches

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-080 decided (design). Accepted 2026-12-09 (maintainer), open questions decided by
  the lead under delegation. Revision 3, after an independent review and a re-review
  ([§ Changes since review](#changes-since-review)). Its open questions were decided by the lead under the
  maintainer's delegation on 2026-12-09 ([§ Open questions](#open-questions)): Q2 adds `versionSupport` to
  slice 4, and Q6 gives #1020 its own design.
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-09
- **Decision link:** [D-080](../../../spec/DECISIONS.md) (decided). Narrows [query-and-snapshot.md](../../design/query-and-snapshot.md) for v0;
  amends nothing in D-001, D-002, D-003 or D-039.
- **Issues:** #970 (Query trait, engine, six-entry catalog), #971 (snapshot carries line index, diagnostics,
  syntax and kind), #972 (stamped async results, one freshness rule), #975 (cache inventory, complete keys,
  metrics, differential test). Touches #778, #948, #1020, #1021 (v0.2.14), #942, #945, #973 (v0.2.13) and
  [RFC-0038](RFC-0038-central-scheduler.md) (#968, D-079).

<!-- Hard-to-reverse: this fixes what the core's DocumentSnapshot carries (a core type every background job,
     LSP mapping and later plugin/remote reader is written against), the one rule by which an async result
     is applied, rebased or dropped, and whether ruse adopts a query engine (own or salsa) under which every
     derived value would then have to be expressed. -->

Evidence tags used below: **[code]** read at `main` `8ff7fbbf`; **[measured]** run on this machine (Apple M2 Pro,
darwin arm64, 12 cores, rustc 1.100.1, release profile; probes in [§ Appendix](#appendix-probes)); **[bench]** a
committed figure in `spec/perf-baseline.yaml`; **[cited]** read in a pinned upstream source
(`spec/parity/upstreams.yaml`: nvim v0.12.7 `96097f57`, Helix 25.07.1 `a05c151b`); **[inferred]** reasoned from
the above, not observed. When this was written, "RFC-0038" and "D-079" meant the proposal on the unmerged
branch `rfc/968-central-scheduler`; both are accepted with this RFC ([RFC-0038](RFC-0038-central-scheduler.md)).

## Summary

ruse already has most of what a query layer is for, spread over ad-hoc pieces: an `Arc` text that makes a
snapshot O(1), a revision that every cache keys on, a core line index carried through edits, and per-kind
guards that drop stale LSP replies. What it lacks is one of each. The line starts are computed four times
over (the core's carried index, the TUI `LineIndex`, its per-pane copies and fallbacks, the LSP `LineStarts`);
`DocumentSnapshot` exists but no production code takes one; every LSP reply kind decides freshness its own
way, and three (goto, references, diagnostics) do not check at all; and nobody can list the caches, see their size,
or prove a cache hit equals a fresh computation.

This RFC recommends **Option A: keep the purpose-built caches, put them under one freshness rule, one shared
line index and one inventory**:

1. The core `DocumentSnapshot` carries the buffer id and the core's carried line index as an `Arc<Vec<usize>>`
   (and `BufferKind` once #945 lands). The field is interim: callers go through `line_of`, `nth_line_start`
   and the line count, so a later storage (RFC-0042, D-083) replaces it without touching them. Syntax and diagnostics are **not** core snapshot fields: both are
   produced in the TUI (tree-sitter is frontend-only, `DEP-TREESITTER`), and they are stamped values the
   frontend owns.
2. One `Stamped<T>` type and one rule, `freshness(doc, base)`, classify every async result; each payload kind
   declares one of three lag policies (exact, rebase, show). The LSP coordinator's per-kind guards route
   through it.
3. Every cache is listed with its inputs and invalidation, keys every input it depends on, counts hits,
   misses, rebuilds and bytes, and has a differential test (cached equals fresh).
4. The `Query` trait, `QueryEngine` and the six-entry catalog (#970) are **deferred** until a reader crosses a
   thread, plugin or remote boundary with view state; D-080 records the trigger.

A memoising query engine keyed by revision (Option B) and salsa (Option C) are rejected: the two caches that
matter (the syntax tree, the line index) are incremental from their previous value, which revision-keyed
memoisation does not model, and salsa costs +225 KiB and 13 new crates for a dependency graph one level deep.

## Motivation / Problem

### 1. Premise check on `main` (`8ff7fbbf`)

**The snapshot** [code]. `DocumentSnapshot` holds `revision`, `text: Arc<Vec<u8>>` and `anchors:
Arc<AnchorIndex>` (`crates/core/src/snapshot.rs:41-45`). `Document::snapshot()` (`document.rs:818`) clones two
`Arc`s; the anchor index is frozen lazily, on the first snapshot after a change (`anchor_index: OnceLock`,
`document.rs:49`; `rebuild_index` only resets it, `:896-898`). One claim in #971 is out of date: the index is
not rebuilt per commit (that changed with #1124). And the snapshot is not used for anything: grep finds no
production caller of `Document::snapshot()`: its callers are `crates/core/tests/vertical_slice.rs:391` and
`tests/reference_model.rs:307`. The TUI's "snapshot" is a convention, a `(Revision, Arc<Vec<u8>>)` pair taken
with `text_arc()` in six places (`app/session/frame.rs:541`, `:231`, `:244`, `app/dispatch.rs:486`,
`app/session/nested.rs:70`, `persist/journal/writer.rs:222`). `AnchorIndex::resolve` is a linear search
(`snapshot.rs:28-30`) with no production caller (#942 covers an ordered index).

**Line starts, computed four ways** [code]:

| # | Where | Built | Cost per new revision |
| --- | --- | --- | --- |
| L1 | `Document::line_starts` (`crates/core/src/document.rs:155`) | lazily on first read after a change; if the previous revision's starts were built, carried through the last edit list (`carry_line_starts` `:166`, `carried_line_starts` `:922`), else a 64-byte-mask scan (`line_starts_of` `:903`) | carried: 18 µs at 100,000 lines; full: 653 µs [measured]. The carry survives one transaction between reads (`carry_line_starts` keeps the starts only if they were built), so a key that makes two transactions (`xP`) pays the full scan |
| L2 | TUI `LineIndex::refresh_for` (`apps/tui/src/line_index.rs:35-48`), keyed `(DocumentId, Revision)`, one for the focused buffer (`Session::line_idx`, `app/session.rs:154`) | a byte-by-byte rescan of the whole text on every revision change, from `pre_frame_for` (`frame.rs:545-546`) | 1.38 ms at 100,000 lines [measured]; `line_index/refresh/100000` 1.32 ms [bench] |
| L3 | TUI `PaneIndexes` (`line_index.rs:78-100`) and `own_idx` fallbacks built inside a frame when no index matches (`frame_gather.rs:229`, `:284`, `:500`; `ui/render/window.rs:718`, `:938`; `app/session/view_folds.rs:58`; `app/session/nested.rs:28`) | the same rescan, per other buffer shown, and per fallback | 1.38 ms each at 100,000 lines [inferred from L2] |
| L4 | LSP `LineStarts::new` (`apps/tui/src/lsp/model.rs:88-98`) | a rescan per reply that maps positions (`lsp/protocol.rs:39`, `lsp_coordinator/workspace_edit.rs:21`, `completion.rs:198`) | same scan shape as L2 [inferred] |

So a keystroke in a 100,000-line buffer pays a full rescan in L2 (≈1.4 ms) where the core could carry its own
index in ≈18 µs, and another per extra buffer or fallback. The core index (L1) is read by Ex line commands
and `:s` (`editor/line_cmds.rs:176`, `editor/substitute.rs:166-172`, `app/ex_range.rs:182`,
`app/dispatch.rs:503`) but not by render.

**Caches** [code]. Every cache below lives in the TUI; the core has none besides L1 and the anchor index.

| Cache | Key | Invalidated by | Bounded / pruned | Missing from the key or the lifecycle |
| --- | --- | --- | --- | --- |
| C1 `CachedHighlight` per `DocumentId` (`app/session.rs:151`; `highlight/cache.rs:16-46`) | tree: `Revision` (`rev`); spans: `(Revision, visible ranges)` (`:40`) | a new revision reparses incrementally from the previous tree, the edit found by diffing the old and new bytes (`input_edit`, `:255-279`); `set_image_rows` clears the key by hand (`:142-147`) | one per highlighted buffer; removed where a buffer is replaced or dropped (`dispatch/open.rs:240`, `:268`; `session/keys.rs:421`; `ex_exec/files.rs:126`, `:195`) | `image_rows` is an input but not in the key; `src` keeps a byte copy of the last parsed text, an O(file) copy per revision (`:196-197`) |
| C2 `CachedSearch` (focused pane, `session/event_loop.rs:398`; per shown buffer, `:400`) | `(DocumentId, Revision, visible range, pattern, (magic, ignorecase, smartcase))` (`highlight/search.rs:22-28`); compiled regex keyed by pattern and options | key mismatch | per-buffer map pruned to the shown buffers (`frame_gather.rs:200`) | complete for what it reads [inferred] |
| C3 `LineIndex` / `PaneIndexes` | `(DocumentId, Revision)` | key mismatch | pane map pruned to shown buffers (`frame.rs:29-31`) | duplicate of L1 |
| C4 indent folds per `ViewId` (`fold_rev`, `app/session.rs:214`) | `(DocumentId, Revision)` | revision change recomputes; `:set fdm` clears (`set_exec/fold.rs:32`) | pruned with retired Views (`view_folds.rs:148`) | `'shiftwidth'`, `'tabstop'` and `'vartabstop'` are inputs of the indent level (`folds/indent.rs:14-24`) but not in the key, and only `'foldmethod'` clears it. nvim v0.12.7 recomputes indent folds when they change (`src/nvim/option.c:2658-2667`) [cited]; ruse keeps the old levels until the next edit. **Confirmed** by the independent review's headless probe against `nvim --clean` (`:set sw=2` after `sw=4`: nvim levels 0,2,2,4,4,0, ruse stays 0,1,1,2,2,0), filed as #2159 (v0.2.14) |
| C5 `ImageFiles` (`image_files.rs:116-120`) | path, file stamp | stamp change | bytes released per frame (`:156-160`); path entries never removed | unbounded by path count (small entries) |
| C6 LSP `diagnostics` per `DocumentId` (`app/lsp_coordinator.rs:164`) | none: converted to byte offsets against the focused buffer's bytes **at arrival** (`sync_poll.rs:157-162`, `lsp/protocol.rs:38-56`) | the next publish replaces them | publishes for an unfocused buffer are dropped (#778) | the publish's `version` is ignored; offsets do not follow edits (#778) |

None reports a size or a hit rate (CACHE-006 `todo`), and the only cached-versus-fresh checks are two fixed
examples (`line_index.rs` `matches_the_shared_pos_helpers`; `highlight/search.rs`
`cached_search_matches_and_bounds_to_viewport`), not a property over edits (CACHE-004 `partial`).

**Freshness of async results** [code]. Every LSP request records `Origin { doc, rev }`, the revision the
server last saw (`lsp_coordinator.rs:102-112`, recorded in `send`, `:325-345`). What each reply does with it:

| Reply | Check today | Source |
| --- | --- | --- |
| completion, resolve | latest request id **and** request revision equal to the current one | `LspKind::Completion(Revision)`, `Resolve(Revision, usize)` (`lsp_coordinator.rs:86`, `:92`); `completion.rs:79-80`, `:131` |
| format, rename, code action, solicited `workspace/applyEdit` | `Origin::is_current` at apply, after render (#1927); per-file `documentChanges` versions | `lsp_coordinator/deferred.rs:70`, `:81`; `ex_requests.rs:148`; `lsp/protocol.rs:156-171` (`sync_poll.rs:224-232` only stashes) |
| goto definition | **none**: the origin is recorded and never read | `sync_poll.rs:224` stashes, `deferred.rs:39` jumps (#948) |
| references | **none**: locations go to a picker | `sync_poll.rs` `References` arm |
| hover | none (display only) | `sync_poll.rs:221` |
| `publishDiagnostics` | **none** (table row C6) | #778 |

There is no in-process async result yet: tree-sitter parses on the main loop (`highlight/cache.rs:191`), so
the tree is always current. RFC-0038 slice 5 would move the parse off the loop; its completions need this
rule.

**Measured costs** [measured, bench]:

| What | 10,000 lines (0.4 MB) | 100,000 lines (4 MB) |
| --- | --- | --- |
| core `line_starts` carried after a 1-byte insert (L1) | 1.9 µs | 18 µs |
| core `line_starts` full scan (L1) | 67 µs | 653 µs |
| TUI `LineIndex` rescan (L2, L3) | 130 µs | 1.38 ms |
| `Document::apply`, 1-byte insert (the O(file) copy, D-042) | 12 µs | 103 µs |
| `snapshot()` again, no change | 0.04 µs | 0.04 µs |
| first `snapshot()` after an edit, 1,000 / 10,000 line anchors (index freeze) | 4.7 / 43 µs | 4.9 / 44 µs |
| prefix/suffix diff of two snapshots, one byte apart (the `input_edit` scan without its line math) | 212 µs | 2.14 ms |
| a whole frame, 1 pane, `xP` on a **20,000-line** `.rs` (two incremental reparses) [bench] | `frame_panes/1_pane_edit` 77.7 ms (20,000 lines) | — |
| one incremental reparse after a 1-byte edit [bench] | `highlight_incremental/10000` 10 ms | — |

**[inferred]** The per-edit frame cost is dominated by the tree-sitter reparse, not by anything a query layer
caches: 77.7 ms per `xP` on 20,000 lines against ≈0.13 ms for the TUI line rescan of that
file (the scan follows bytes; the fixture is 352,000 bytes, about the 0.4 MB that took 130 µs here; the
re-review measured 127.8 µs). No option below makes a parse cheaper; moving it
off the loop is RFC-0038 slice 5. What this RFC buys is correctness (one freshness rule, #778, #948), one line
index instead of four, and caches that can be listed and tested.

### 2. What other editors do [cited]

- **nvim v0.12.7** applies `publishDiagnostics` without reading its `version`
  (`runtime/lua/vim/lsp/diagnostic.lua:263-267`, `handle_diagnostics` `:237`) and keeps each diagnostic's
  position in an extmark, so later edits move it (`runtime/lua/vim/diagnostic.lua:458-465`, `:676`).
  Semantic tokens, in contrast, are applied only for the current document version
  (`runtime/lua/vim/lsp/semantic_tokens.lua:93`, `:114`).
- **Helix 25.07.1** drops a `publishDiagnostics` whose version is not the document's
  (`helix-view/src/handlers/lsp.rs:297-299`) and maps stored diagnostics through every change set
  (`helix-view/src/document.rs:1457-1475`).

Both keep diagnostics moving with edits after they are accepted; they differ only on a publish that is behind
the buffer (nvim: apply against the current text; Helix: drop and wait for the republish).

- **Go to definition and references**: nvim v0.12.7 `get_locations` (`runtime/lua/vim/lsp/buf.lua:216-285`)
  and Helix 25.07.1 `goto_single_impl` (`helix-term/src/commands/lsp.rs:880-935`) jump to (or list) a late
  reply with no version or cursor check. ruse's own design says the opposite: positions-history.md commits
  that a stale go-to-definition result "arriving after the user moved" is dropped and pushes no jumplist entry
  (`docs/design/positions-history.md:184`, `:698`). R2 follows ruse's design and records the departure.

### 3. The problem

1. **No single freshness rule.** Six reply kinds, four behaviours; goto, references and diagnostics are
   unchecked (#948, #778), hover is display-only. The
   next producers (RFC-0038's pool jobs, v0.2.14's cancellation and debounce) would add more.
2. **Four line indexes.** A keystroke rescans the whole buffer once per index that is not the core's, though
   the core already carries one in about 1 % of the time.
3. **A snapshot type nobody uses**, whose design (query-and-snapshot.md §2) puts a tree-sitter tree and LSP
   diagnostics into a core type, which `DEP-TREESITTER` (`allowed_layers: []`, frontend-only) and D-042 (core
   dependency-free) forbid.
4. **Caches that cannot be listed, measured or proved.** CACHE-001/002/004/006 are `partial` or `todo`; C1
   and C4 have inputs outside their key.
5. **A catalog with no reader that needs it.** The six queries serve the render, palette and plugin
   boundaries. D-039 deferred the plugin and remote boundaries and the render IR; the render reads the
   workspace on the main thread, which query-and-snapshot.md itself allows ("Alternatives": direct getters are
   fine for main-thread readers). #970 asks to record this with a D-* if the layer is not wanted before
   plugins.

## Decision criteria (fixed before the options)

| # | Criterion | Why |
| --- | --- | --- |
| K1 | The core stays pure, IO-free and thread-free; no frontend type (tree-sitter, LSP JSON) enters it | D-039, D-042, `DEP-TREESITTER` |
| K2 | INV-DOC-VIEW: a document snapshot holds no View state; folds stay frontend state | D-003, D-078 |
| K3 | One rule decides whether an async result is applied, rebased or dropped, and every result is stamped | INV-ASYNC-ORDER, #972 |
| K4 | No O(file) work per keystroke that an existing incremental structure already avoids | D-042, D-019 (input-to-render p99 16 ms) |
| K5 | Every cache keys every input it reads, reports its size, and a test proves a hit equals a fresh value | CACHE-001, -002, -004, -006 |
| K6 | Incremental reuse of the previous value stays possible (the tree-sitter tree, the carried line index) | the two largest derived values are incremental today |
| K7 | Dependency cost under D-034 | D-034, `spec/dependencies.yaml` header |
| K8 | A first slice ships alone, with a plain revert | #971 |
| K9 | v0.2.14 (LSP) can build on it: position mapping, reply freshness, diagnostics that follow edits | #778, #948, #1021 |

## Options

### A. Purpose-built caches under one freshness rule, one line index and one inventory (recommended)

Keep each cache as the data structure its job needs, and add what they share: the snapshot's line index, the
`Stamped<T>` rule, a `CacheStats` record per cache with complete keys, and a differential test. Defer the
`Query` trait and engine.

- K1: everything added to the core is plain data (`Arc<Vec<usize>>`, `Stamped<T>`, an enum). K2: the snapshot
  gains no View field; fold caches stay keyed by `ViewId` in the TUI. K3: yes. K4: the TUI rescans go (L2-L4
  read the snapshot's starts). K5: yes, slice 3. K6: untouched. K7: no crate. K8: slice 1 is core plus the
  TUI index swap. K9: slices 1, 2 and 4.
- Cost: no single place answers "what does the editor know about buffer X at revision N"; each cache keeps
  its own struct. **[inferred]** That is what the inventory and the `CacheStats` record are for.

### B. A `Query` trait with memoised entries keyed by revision (own engine)

Build query-and-snapshot.md §1 and §4 with memoisation: `QueryEngine::get::<Q>(key)` looks up `(Q, DocumentId,
Revision, params)` in a memo table and recomputes on a miss. The six catalog entries become `Query` impls
returning owned DTOs; render, palette and LSP read through the engine.

- K1, K2, K7: can hold (own code, engine in the TUI or in core). K3: the engine stamps results by
  construction. K5: one memo table gives sizes and a single differential harness.
- **K6 fails for the two incremental caches.** A memo keyed by revision computes a value from the
  snapshot at that revision. The tree-sitter tree is computed from *the previous tree* plus the edit
  (`highlight/cache.rs:183-191`); the core line index from *the previous index* plus the edit list
  (`document.rs:922`). Both would need an escape hatch to the previous revision's entry, which is the
  ad-hoc cache again, behind an engine.
- K4: neutral. **[inferred]** Owned DTOs for `get_visible_lines` copy the visible text per frame (a few KB),
  cheap next to a frame's 0.17-0.55 ms [bench `frame_panes`].
- K8, the decisive point: the engine has one consumer today, the render on the main thread, which
  query-and-snapshot.md exempts (the K6 point alone could be met by leaving L1 inside `Document` and
  memoising the rest). Its other consumers (plugins, remote, the decoration provider) are deferred by D-039. Building it
  now is a boundary before its second consumer, the failure RFC-0012 records (xi-editor).

### C. An incremental-computation framework: salsa

Make document text a salsa input and every derived value a tracked function; salsa memoises, tracks
dependencies and recomputes only what changed (with early cutoff when a recomputed value is equal).

- K7 [measured]: salsa 0.28.7 with `macros` and `inventory` (without `inventory` the probe panics at start:
  "ingredient ... was not registered") and without `rayon`: a stripped release binary of 590,848 bytes against
  359,984 for an empty one that prints its argument count, **+225 KiB** (the independent review measured
  +243 KiB against `fn main(){}`, 342,112 bytes), a 5.0 s cold build (timed without `inventory`). Of its 31 crates, 13 are new to ruse's
  `Cargo.lock` (`salsa`, `salsa-macros`, `salsa-macro-rules`, `boxcar`, `crossbeam-queue`, `crossbeam-utils`,
  `hashlink`, `intrusive-collections`, `inventory`, `portable-atomic`, `rustc-hash`, `thin-vec`,
  `allocator-api2`), and three would be second versions (`parking_lot` 0.13, `parking_lot_core` 0.10,
  `lock_api` 0.5 against ruse's 0.12, 0.9, 0.4). `inventory` registers ingredients through link-time
  constructors that run before `main`. salsa describes itself as "experimental" (crates.io summary).
- K1: if queries live in core, salsa becomes a core dependency, against D-042's "keep core dep-free" (three
  crates today: two Unicode tables and `regex`). If they live in the TUI, the core's line index cannot use it.
- **Duplicate state and K6.** salsa inputs are set through `&mut Database` setters, so every document's text
  would be mirrored into the database and kept in sync after each transaction: a second copy of state that
  must never drift, not a second way to change the document (D-001 still holds). salsa recomputes a tracked function from its inputs; it has no "previous value plus edit" step
  [inferred from its API: tracked functions are pure in their inputs], so the incremental parse and the
  carried line index stay outside it, as in B.
- K3: salsa revisions are the database's, not per document; ruse's stale-drop is per document revision
  [inferred].
- Value: ruse's derived data is one level deep (text → line starts; text → tree → spans; text + pattern →
  matches; text + options → indent folds). Early cutoff pays off on deep graphs (a compiler's name
  resolution and type checking), not here [inferred].

### Summary

| | K1 | K2 | K3 | K4 | K5 | K6 | K7 | K8 | K9 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. caches + rule + index + inventory | yes | yes | yes | yes | yes (slice 3) | yes | 0 crates | yes | yes |
| B. own memo engine | yes | yes | yes | neutral | yes | **no** (tree, line index) | 0 crates | one consumer, exempt | yes |
| C. salsa | **no** if in core | yes | partial | neutral | yes | **no** | +225 KiB, +13 crates, +3 duplicate versions | no | yes |

## Recommendation

**A.** It meets every criterion, adds no dependency, and replaces the four line indexes with the one the core
already carries. B and C would put an engine around values whose cost is in incremental reuse that a
revision-keyed memo cannot express, for a consumer set that D-039 deferred. The `Query` trait and catalog are
not rejected; they wait for their trigger ([§ Re-evaluation conditions](#re-evaluation-conditions)).

## Guide-level explanation

Nothing a user sees changes, except:

- Typing in a very large buffer stops paying a full rescan of the text per keystroke for the line index
  (≈1.4 ms at 100,000 lines, more per extra buffer shown).
- (v0.2.14, slice 4) Diagnostics follow edits instead of staying at stale offsets, and a publish for a buffer
  that is not focused is kept.
- (slice 2) A go-to-definition or references reply that arrives after the buffer changed, or (goto) after
  the cursor moved or another window took focus, is dropped, as positions-history.md commits; nvim and Helix jump anyway.
- `:checkhealth` gains a cache section: each cache, its entries, bytes, hits, misses and rebuilds.

## Reference-level explanation

### R1. The core snapshot (#971, narrowed)

```rust
// crates/core/src/snapshot.rs — plain data; Send + Sync, asserted by a compile-time test.
#[derive(Clone)]
pub struct DocumentSnapshot {
    id: DocumentId,
    revision: Revision,
    text: Arc<Vec<u8>>,
    lines: Arc<Vec<usize>>,     // Document::line_starts at this revision (carried, R1.1)
    anchors: Arc<AnchorIndex>,
    // kind: BufferKind,        // with #945; not before
}
impl DocumentSnapshot {
    pub fn line_of(&self, at: BytePos) -> usize;          // O(log n)
    pub fn nth_line_start(&self, line: usize) -> BytePos;  // O(1), clamped to the end
    pub fn line_count(&self) -> usize;
    pub fn line_starts(&self) -> &[usize];                 // interim; new callers use the three above
}
```

1. **R1.1 One line index.** `Document::line_starts` becomes `OnceLock<Arc<Vec<usize>>>` (not `Arc<[usize]>`:
   `Arc::from(Vec)` copies, 17.4 µs at 100,000 lines by the independent review, about the carry's own cost;
   `document.rs:42-44` keeps the text as `Arc<Vec<u8>>` for the same reason); `carried_line_starts` reads
   the previous `Arc` and builds the next one, so a held snapshot never blocks the carry. It stays lazy:
   a run of edits with no reader between pays nothing (a macro replay between two painted frames), and the
   next read pays one scan (653 µs at 100,000 lines) instead of one per edit.
2. **R1.2 The TUI reads it.** `LineIndex` becomes a wrapper over the snapshot's `Arc<Vec<usize>>` (refresh is an
   `Arc` clone); `PaneIndexes` and every `own_idx` fallback (table L3) take the shown document's snapshot;
   `lsp::model::LineStarts` borrows the starts of the snapshot it maps against. The `line_index` bench is
   re-recorded against the carried path. The `lines` field is interim (decided 2026-12-09, see
   [§ Open questions](#open-questions)): RFC-0042 (D-083) records a storage that replaces it, so the callers slice 1
   adds or rewrites use `line_of`, `nth_line_start` and `line_count`, not the raw `line_starts()` slice.
3. **R1.3 Not in the core snapshot**: `syntax` (a `tree_sitter::Tree`, frontend-only) and `diagnostics`
   (produced by the TUI's LSP coordinator). They are frontend-owned values stamped with the revision they
   describe (R2). query-and-snapshot.md §2 is amended to say so. `ViewSnapshot` and `WorkspaceSnapshot` are not
   built (no reader, R4).
4. **R1.4 Memory.** A held snapshot pins its text and its line starts (8 bytes a line: 0.8 MB at 100,000
   lines). Slice 4 adds two anchors per diagnostic to the document's anchor store; they join the anchor-index
   freeze of the first snapshot after an edit (≈4.4 µs per 1,000 anchors: 2,000 diagnostics ≈ 18 µs)
   [measured rate, inferred total].
5. **R1.5 Doc comments.** `snapshot.rs:5-7` and `:14` still say the anchor index is built per commit; slice 1
   corrects them to the lazy freeze. Holders today are the frame (dropped each pass) and, with RFC-0038, at most one job per
   `(document, job kind)`, the coalescing rule of scheduler.md §4.

### R2. Stamped results and the one freshness rule (#972)

```rust
// crates/core — plain data, no threads, no IO.
pub struct Stamped<T> { pub doc: DocumentId, pub base: Revision, pub payload: T }

pub enum Freshness { Current, Behind, Gone }

/// The one rule. `Gone`: the document was retired. A `base` above the current revision is an
/// invariant violation (revisions only grow, also across a reload, #687): debug-assert, then `Gone`.
pub fn freshness(ws: &Workspace, doc: DocumentId, base: Revision) -> Freshness;

/// What a payload kind does when it is `Behind`; declared once per kind, never per call site.
pub enum Lag {
    Exact,   // edits, jumps, locations: apply only when Current, else drop
    Rebase,  // a value the consumer re-derives over the changed span (a syntax tree): carry, else drop
    Show,    // no positions into the text (hover text): apply as is
}
```

Ingest, on the main loop, for every async result:

1. `freshness(doc, base)`: `Gone` → drop. `Current` → apply.
2. `Behind` → the kind's `Lag`: `Exact` → drop; `Rebase` → carry the positions from the snapshot at `base`
   to the current one if the consumer still holds the `base` snapshot, else drop; `Show` → apply.
3. Per consumer key (a request kind, or `(document, job kind)`), a result whose `base` is below the one
   already applied is dropped: the highest `base` wins, ties go to the later request (`seq` or request id).
4. Every drop and rebase is counted (`stale_dropped`, `rebased`, `current`, the counters query-and-snapshot.md
   "Observability" names) and logged once at the boundary.

**Rebase is by diff, not by history, and therefore only for values that re-derive the changed span.** A
consumer that declares `Rebase` keeps the `base` snapshot it requested against and computes the single
changed span between it and the current text: a position before the span stays, one after it shifts by the
length change, one inside clamps to the span's edge. Several edits collapse into **one** span: with edits at
line 10 and line 90,000, every position between them is inside the span and clamps. That is harmless for a
syntax tree, because `tree.edit` marks the span and the next parse re-derives it (the method `CachedHighlight`
uses today, `input_edit`, `highlight/cache.rs:255-279`), and wrong for positions a user sees. So `Rebase` is
limited to consumers that re-derive the changed span; diagnostics, locations and edits are never `Rebase`. No
per-document edit history is added to the core. The cost is the prefix/suffix scan, 2.14 ms at 4 MB
[measured], once per rebased result.

**This replaces query-and-snapshot.md §3's "Rebasable through anchors"** (#972's wording). That design
converts a raw-offset payload to anchors at `base_revision` "using the snapshot for that revision" and lets
the anchor store carry it; but anchors created now move only with *later* edits, so carrying positions from
an older revision needs the edits in between. The core holds edit lists (the undo tree, and the journal's
change log, `change_log.rs`), but neither is addressable by revision for this: the undo tree is keyed by
node, and the change log is a single-consumer drain that is off unless a journal records. Diagnostics get the anchor half
without the rebase: accepted at `Current`, then stored as anchors that follow every later edit (slice 4).
Rebasing a `Behind` payload through the edits is re-evaluated with #1020, which needs the same history.

**`Show` narrows INV-ASYNC-ORDER.** The invariant says stale results are dropped
(`reference-invariants.md:147-149`). `Show` applies a `Behind` result, which is sound only for a payload with
no positions into the text (hover's text); `Rebase` applies a `Behind` result too, but only after carrying
it to the current text, and only for a value that re-derives the changed span. Every other payload with
positions is `Exact`; the acceptance PR adds that sentence (both exceptions) to the invariant.

**What is re-requested after a drop** (#972 "stale re-requested"): diagnostics, by the server's next publish
after the `didChange` ruse sends anyway; completion, by the existing refilter re-request (`completion.rs`);
goto, references, format, rename and code actions, by the user repeating the command (as today for format and
rename, the `STALE_FORMAT`/`STALE_RENAME` warnings); a parse, by the scheduler's coalesced re-submission
(RFC-0038 slice 5).

Policies for the consumers that exist:

| Result | Base | Lag | Change from today |
| --- | --- | --- | --- |
| completion, resolve | request origin | `Exact` + latest id | none (the rule replaces `Completion(Revision)` checks) |
| format, rename, code action, solicited `applyEdit` | request origin (for `applyEdit`: per file, the version the server had when its `executeCommand` was sent, #2256) | `Exact` | none (#1927 routed through the rule); an `applyEdit` entry that names no version is judged by that recorded version of its own file, a versioned entry by its own version (#2256) |
| goto definition | request origin, plus the requesting `ViewId` and its cursor byte | `Exact`, and dropped unless the requesting View is still live **and** focused **and** its cursor is still at the requested byte | **new** (#948): a revision check alone misses "the user moved" without an edit (positions-history.md:698), and a cursor check alone misses a window or buffer switch (`C-w w` with no edit: the jump would land in the other window, since `deferred.rs:39-60` places the *focused* cursor). The focus-and-cursor check is part of the `Goto` kind's declaration (its `Lag` entry), so slice 2's "every `LspKind` has a `Lag`" check covers it. A departure from nvim and Helix, which jump anyway (§2); Q3 decided |
| references | request origin | `Exact` | **new**: locations into the text, so not `Show`; nvim and Helix list a late reply anyway (§2) |
| hover | request origin | `Show` | none (position-free text) |
| `publishDiagnostics` | the revision recorded when the published `version` was sent; only the latest is kept (`lsp_docs`, `lsp_coordinator.rs:162`), so an older version is `Behind`; a publish without `version` is `Current` at arrival | `Exact` at ingest; the accepted set is stored as anchors and then follows edits (slice 4) | **new** (#778). Slice 4 also advertises `textDocument.publishDiagnostics.versionSupport: true`; today `initialize` sends only `relatedInformation` (`lsp/protocol.rs:69`), so most publishes carry no `version` and the drop would rarely apply. A stated departure from nvim, which ignores `version` (Q2 decided) |
| tree-sitter parse off the loop (RFC-0038 slice 5) | the job's snapshot | `Rebase` (`tree.edit` with the diff, as today) | new consumer |

query-and-snapshot.md's open questions are answered: **OQ-2** the one view-sensitive consumer (goto) carries
its cursor in its payload, so `ViewSnapshot.view_seq` is not built; **OQ-3** an `Exact` payload is applied whole or dropped whole, never a
subset; a `Rebase` payload maps each position on its own.

### R3. Cache inventory, complete keys, metrics, differential test (#975)

- **Inventory.** query-and-snapshot.md gains the cache table of [§ 1](#1-premise-check-on-main-8ff7fbbf)
  (C1-C6 plus L1 and the anchor index): source, key, invalidation, bound, owner. A new cache adds its row in
  the PR that adds it.
- **Complete keys.** C1 keys `image_rows` instead of clearing by hand; C1 keeps the previous snapshot
  instead of a byte copy of the text (`cache.rs:196-197`); C4 keys the options its indent levels read. CACHE-002's
  acceptance "Keys include profile, capability and schema version" is reworded to "keys include every input
  the value reads, named": no in-memory cache reads the profile, the only capability input is `image_rows`,
  and no cache is persisted, so a schema version has nothing to key [code].
- **Metrics.** A `CacheStats { entries, bytes, hits, misses, rebuilds }` per cache, read by a `:checkhealth`
  cache section and by `cache.*` `tracing` events (rate-limited; never the replay trace, D-040/D-041).
- **Differential test.** One property test drives random edits, undos, scrolls, pattern and option changes,
  and checks after each step that every cache's answer equals a fresh computation from the current snapshot
  (CACHE-004: a hit never changes the result). It replaces neither existing example test.

### R4. What is deferred: the Query trait, engine and catalog (#970)

`Query`, `QueryEngine`, `ViewSnapshot`, `WorkspaceSnapshot`, the six catalog entries and the decoration
provider (query-and-snapshot.md §1, §4, §6) are not built in v0. The render, palette and LSP code keep reading
the workspace on the main thread, which query-and-snapshot.md permits. #970 is retargeted to the milestone of
the first trigger in [§ Re-evaluation conditions](#re-evaluation-conditions); C-QUERY stays `planned` in
`spec/PRD.yaml`. Its test strategy items that need no engine move to the slices here: the snapshot
immutability property and the `Send + Sync` check (slice 1), the out-of-order stamped-results property
(slice 2), the flat-timing snapshot bench (slice 1).

### R5. Dependence on RFC-0038

| This RFC | Needs from RFC-0038 | If RFC-0038 changes |
| --- | --- | --- |
| slices 1, 3 | nothing | unaffected |
| slice 2 (`Stamped`, `freshness`, LSP guards) | nothing: LSP replies are already dispatched on the main loop (`sync_poll.rs:209-245`) | unaffected; RFC-0038 slice 3's drain calls `freshness` (its Determinism bullet already names #972's rule) |
| slice 4 (diagnostics anchored) | nothing; its `LspIn` lane (slice 2) changes where the publish is read, not how it is classified | unaffected |
| slice 5 (`Rebase` for an off-loop parse) | the worker pool and completion queue (RFC-0038 slice 3) and the parse job (its slice 5). **The dependency runs both ways**: RFC-0038's slice 5 needs this RFC's slices 1 and 2 (D-079), not "#971 (`syntax` in the snapshot)"; under R1.3 there is no `syntax` in the core snapshot, so it needs this RFC's slice 1 (#971, the `DocumentSnapshot` with lines, which the job reads) and slice 2 (#972, a `Stamped<Tree>` the TUI holds) | if D-079 keeps parsing on the loop (its fallback: time-slicing, as nvim), the tree is always `Current` and slice 5 is dropped; if D-079 is rejected (its Option A), the rule still applies wherever a thread hands a result to the loop |

**The matching edit in RFC-0038** is made: its Slices table row 5 ([RFC-0038](RFC-0038-central-scheduler.md))
reads "needs RFC-0039 slices 1 (#971, a `DocumentSnapshot` with lines) and 2 (#972, a `Stamped<Tree>` held in
the TUI)"; its last column ("needs 3, #971, #972") is unchanged.

RFC-0038's question 5 is decided for a `sched` module in `apps/tui` (lead, 2026-12-09); `Stamped` and
`freshness` stay core data (Q7 decided) and the TUI scheduler calls them.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? |
| --- | --- | --- | --- | --- |
| 0 | #970 | v0.2.13 | this RFC, D-080; on acceptance #970 is retargeted (R4) | — |
| 1 | #971 | v0.2.13 | R1 (before RFC-0042's slice 1): `Arc<Vec<usize>>` line starts, `id` and `lines` on `DocumentSnapshot`, `LineIndex` over the snapshot, L3 fallbacks and L4 removed; property test (a snapshot reads the same after later edits; its lines equal a fresh scan), compile-time `Send + Sync`, the `snapshot.rs:5-7`/`:14` doc comments (R1.5), a bench of `snapshot()` flat across 1 KB to 4 MB and of the carried index; re-record `line_index` in `spec/perf-baseline.yaml`; update query-and-snapshot.md's `DocumentSnapshot` design-code-ack to the fields it adds (§2 itself is amended at acceptance, Q4) | yes |
| 2 | #972 | v0.2.13 | R2: `Stamped`, `Freshness`, `Lag`, `freshness`; the LSP coordinator's completion, resolve, origin, goto and references checks go through it (#948's freshness half, with goto's focus-and-cursor guard); out-of-order property test (highest `base` applied, `Exact` stale dropped, `Show` kept) | yes |
| 3 | #975 | v0.2.13 | R3: inventory, complete keys for C1 and C4, `CacheStats` and `:checkhealth` section, the differential property test; CACHE-001/002/004/006 evidence and the CACHE-002 rewording in `spec/design-requirements.yaml` | yes |
| 4 | #778 | v0.2.14 | diagnostics stamped by publish version, stored per document as anchors (frontend-owned, in the document's anchor store as fold anchors are, `folds/anchored.rs`), kept for unfocused buffers, released on wipe; `initialize` advertises `publishDiagnostics.versionSupport: true` (Q2) | needs 2; lands after RFC-0040's slices 1 and 6 |
| 5 | #2185 (RFC-0038 slice 5) | per issue | the off-loop parse reads a `DocumentSnapshot` and returns `Stamped<Tree>` with `Lag::Rebase` | needs 1, 2 and RFC-0038 slice 3 |
| 6 | #971 (`kind`) | with #945 | `DocumentSnapshot` carries `BufferKind` | needs #945 (RFC-0040's slice 3) |

**What v0.2.14 (LSP) needs from this RFC:** slice 1 (positions map against the snapshot's line starts, no
rescan per reply), slice 2 (one rule for every reply; #1021's cancellation drops in-flight requests whose
result would be dropped anyway), slice 4 (#778, with `versionSupport`). Incremental `didChange` (#1020) needs
the edits between two sent versions, which this RFC does not add: Q6 decided that #1020 gets its own design in
v0.2.14 and does not reuse the journal's change log.

### Tests

- Slice 1: a proptest of random edits, undos and redos that takes snapshots along the way and checks each
  still reads its own text, revision and lines; `lines == line_starts_of(text)` after each step (the existing
  `document.rs` carried-index proptest extended to the snapshot); `static_assertions`-style compile check
  without a new crate (`fn assert_send_sync<T: Send + Sync>() {}`).
- Slice 2: out-of-order `Stamped` results under random edits; the reply kinds each tested at `Current`,
  `Behind` and `Gone`; goto dropped after a cursor move with no edit, after `C-w w` to another window with no
  edit, after its View is retired, and applied when nothing moved.
- Slice 3: the differential property test (R3).
- Benches: `snapshot()` flat across document sizes; `line_index` carried vs scanned; `frame_panes` unchanged
  or better.

## Side effects and mitigations

- **Goto and references replies dropped while typing or moving** (slice 2). A user who types or moves the
  cursor after asking for a definition loses the jump, as positions-history.md commits and as completion
  already behaves; nvim and Helix jump (§2). Mitigation: none needed
  [inferred]; the request can be repeated.
- **Diagnostics behind the buffer are dropped** (slice 4; Q2 decided `Exact`, with `versionSupport` advertised). Under continuous
  typing a server that publishes after each change is always one version behind, so no diagnostic appears
  until a pause [inferred from Helix's drop rule and how often servers publish; not observed]. The alternative is nvim's apply-as-current (positions
  placed against text the server did not see); `Rebase` is not offered for diagnostics (R2); Q2.
- **A held snapshot pins line starts** as well as text (R1.4).
- **The `line_index` bench changes meaning**: it measured the TUI rescan; after slice 1 it measures the
  carried index. The old figure stays in the baseline comment.

## Rollback

Slices 1-3 are internal: a revert of the slice PR restores the TUI index, the per-kind guards and the
unlisted caches. No file format, config key or protocol changes. Slice 4 changes when diagnostics show; a
revert restores today's offsets.

## Reference Invariants

- **INV-QUERY-SNAPSHOT** — the snapshot stays immutable and value-typed; slice 1 adds the property test the
  design doc names. The decoration-provider half stays with the deferred catalog.
- **INV-ASYNC-ORDER** — every async result carries a `Stamped` base; one rule drops or rebases; the highest
  base wins per consumer. `Show` and `Rebase` narrow "stale results are dropped" (R2); the acceptance PR
  states both in the invariant.
- **INV-DOC-VIEW** — the snapshot carries no View state; fold caches stay per `ViewId` in the TUI (D-078).
- **INV-ANCHOR** — accepted diagnostics are anchors (slice 4).
- **INV-POS-TYPED** — snapshot readers take and return `BytePos` for byte positions, and `usize` for line
  indices and the line-start slice, as `Document::line_of`/`nth_line_start`/`line_starts` do (D-063).
- **INV-FAIL-BOUNDED** — caches report their size; held snapshots are bounded by RFC-0038's coalescing.
- **INV-SCHED-1** — consumed: off-loop jobs read snapshots (slice 5).

## Failure modes & Recovery

- **A cache disagrees with a fresh computation**: the differential test fails in CI; at runtime, clearing a
  cache is always safe (CACHE-003) because every cache is derived.
- **A result stamped with a future revision**: debug assertion, treated as `Gone` in release.
- **A consumer forgets to stamp**: the type does not let it reach `freshness`; review checks that every
  `LspKind` has a `Lag` (a `match` without a wildcard).

## Security impact

None new. Untrusted LSP positions still pass through the same mapping; `Exact` keeps a server from editing a
buffer state it did not see.

## Performance impact

Per single-transaction keystroke on a 100,000-line buffer: the line index costs ≈18 µs carried instead of
≈1.38 ms rescanned, once per index the TUI held [measured]; a two-transaction key (`xP`) pays one 653 µs
scan instead; the first snapshot after an edit adds the anchor-index freeze
(≈4.4 µs per 1,000 anchors) [measured], which nothing pays today because nothing takes a snapshot. After
slice 1 the frame takes one per edit, so a buffer with 10,000 anchors pays ≈44 µs an edit frame; if that
shows, the TUI reads the line starts without freezing the anchors (an `Arc` getter on `Document`). The
tree-sitter reparse, which dominates an edit frame (77.7 ms per `xP` on 20,000 lines [bench]), is unchanged.

## Compatibility & Migration

No user-visible format or key. query-and-snapshot.md is amended (§2 by R1.3; §3 by R2: `Stamped` carries
`doc` and `base` with the request id in the consumer's key, `Freshness` is `Current`/`Behind`/`Gone` with a
per-kind `Lag` in place of `Current`/`Stale`/`Rebasable`, and rebase is by diff for span-re-deriving consumers
only, not through anchors; §4 and §6 by R4; OQ-2 and OQ-3) when D-080 is
decided; the cache inventory (R3) lands with slice 3. The PRD `depends_on: [C-QUERY]` edges (C-COMMAND, C-RENDER, C-LSPHOST, F-004, F-009, F-031;
`spec/PRD.yaml:50-65`, `:540`, `:888`, `:1375`) stay: what they consume, snapshots and the freshness rule, is
C-QUERY's v0 scope (R1-R3), and the deferred catalog is a later part of the same component; its `design-code-ack` for `DocumentSnapshot` is updated to the fields slice 1 adds.

## Observability

`cache.*` events and the `:checkhealth` cache section (slice 3); `query.stale_dropped`, `query.rebased`,
`query.current` counters per consumer (slice 2).

## Alternatives

Options B and C above; also "no rule, fix #778 and #948 one by one" (A without slice 2): rejected because the
off-loop parse and v0.2.14's cancellation would each add a sixth and seventh check.

## Rejected approaches

- **salsa (C)**: every document mirrored into the database and kept in sync, no model for incremental reuse
  of the previous value, a core dependency against D-042 if placed in core, and +225 KiB, 13 new crates and 3 duplicate
  versions for a one-level dependency graph.
- **A memoising engine now (B)**: same K6 failure; one consumer, which the design doc exempts.
- **Tree-sitter trees and LSP diagnostics in the core snapshot** (query-and-snapshot.md §2 as written):
  violates `DEP-TREESITTER` and D-042.
- **Rebase by a per-document edit history** (or through anchors, query-and-snapshot.md §3): adds core state
  and memory, and today's only `Rebase` consumer (a tree) is served by the diff. Re-evaluated with #1020.

## Trade-offs

- No single engine to ask "everything about buffer X at revision N"; the inventory and counters stand in.
- Rebase by diff is O(file) per rebased result (2.14 ms at 4 MB) where an edit history would be O(edits), and
  it is lossy between distant edits, so it serves only span-re-deriving values.
- Diagnostics behind the buffer are dropped under `Exact` (Q2), a stated departure from nvim.
- C-QUERY stays `planned` for a release cycle that calls itself "queries".

## Re-evaluation conditions

- **A reader crosses a boundary with view state**: a plugin host (C-PLUGIN, D-039 trigger), a remote client
  (RFC-0006), or a background job that needs cursor or viewport. Then build `Query`, `QueryEngine` and the
  catalog (#970), with `ViewSnapshot`.
- **The derived-data graph deepens**: a value computed from two or more other derived values that changes
  often (semantic tokens over the tree and LSP, a symbol index). Then measure B against A on it.
- **Rebase by diff shows in a profile**: more than ~1 ms per frame on a normal file, or #1020's own design
  (Q6) adds an edit history anyway. Then rebase through the edits.
- **The flat text store is replaced** (#1672; RFC-0042/D-083 records a line-aligned block store, built on RFC-0026's trigger): line starts and
  snapshots move onto it, and the interim `lines` field goes.

## Open questions

All seven were decided by the lead under the maintainer's delegation on 2026-12-09, after a non-author audit
re-read the code at `main` `3136846b` and probed nvim 0.12.7. Q2 carries an added condition and Q6 had no
author recommendation; the body above is updated to match both. The maintainer accepted the RFC on 2026-12-09
(D-080 decided).

1. **Defer #970** (R4)? **Decided: defer** the `Query` trait, engine and catalog until a reader crosses a
   thread, plugin or remote boundary with view state. *Evidence:* no such reader exists; plugin, remote and
   render-IR were deferred by D-039, and render, palette and LSP run on the main loop. Decided by the lead under
   the maintainer's delegation, 2026-12-09.
2. **Diagnostics behind the buffer.** **Decided: drop (`Exact`) and anchor the accepted set at `Current`, as
   proposed, on the condition that slice 4 also advertises `textDocument.publishDiagnostics.versionSupport:
   true`.** Without it the rule rarely applies: a publish without `version` is `Current`. Dropping is a
   deliberate, stated departure from nvim, which ignores `version`. *Evidence:* ruse's initialize sends only
   `publishDiagnostics: { relatedInformation: false }` (`lsp/protocol.rs:66-72`); nvim 0.12.7
   `on_publish_diagnostics` passes the publish to `handle_diagnostics` without reading `version`
   (`runtime/lua/vim/lsp/diagnostic.lua:263-267`). Decided by the lead under the maintainer's delegation,
   2026-12-09.
3. **Goto and references.** **Decided: `Exact`, with goto's focus-and-cursor guard**, as positions-history.md
   commits. A noted alternative, not chosen: target the requesting View (nvim's `win`) instead of dropping on
   a focus change. *Evidence:* `positions-history.md:698-699` already commits to dropping a stale go-to-def;
   nvim's `get_locations` jumps into the requesting window (`lsp/buf.lua:272-283`), and the focus clause is
   needed only because ruse's deferred path moves the focused cursor (`deferred.rs:39-60`). Decided by the lead
   under the maintainer's delegation, 2026-12-09.
4. **Syntax and diagnostics out of the core snapshot** (R1.3). **Decided: yes; the acceptance amends
   query-and-snapshot.md §2.** *Evidence:* `DEP-TREESITTER` has `allowed_layers: []`, frontend-only
   (`spec/dependencies.yaml:21`), tree-sitter is only in `apps/tui/Cargo.toml`, and diagnostics are produced in
   the TUI coordinator. Decided by the lead under the maintainer's delegation, 2026-12-09.
5. **CACHE-002 wording** (R3). **Decided: "every input the value reads, named".** *Evidence:* no cache is
   persisted (no cache under `apps/tui/src/persist/`), so a schema version has nothing to key, and no in-memory
   cache reads the profile (`highlight/cache.rs`, `line_index.rs`). Decided by the lead under the maintainer's
   delegation, 2026-12-09.
6. **Incremental `didChange` (#1020).** The RFC gave no recommendation. **Decided: #1020 gets its own design
   (v0.2.14); it does not reuse the journal's change log.** *Evidence:* `change_log.rs:1-13`: one consumer,
   drained after each command, off unless a journal records, and dropped to a checkpoint past its cap, so it
   may lose the contents #1020 needs; a second consumer would change D-064's contract. Decided by the lead under
   the maintainer's delegation, 2026-12-09.
7. **Where `Stamped` and `freshness` live.** **Decided: the core.** *Evidence:* `freshness` reads a core type
   (`Workspace`) and is plain data, and RFC-0038's scheduler (D-079), in `apps/tui`, calls core data from the
   TUI. Decided by the lead under the maintainer's delegation, 2026-12-09.

**Cross-RFC notes** (the lead, 2026-12-09; the siblings RFC-0038, RFC-0040, RFC-0041 and RFC-0042 are accepted
with this one, D-079 to D-083):

- **`lines` is interim.** RFC-0042 (D-083) records a block store that replaces the snapshot's `lines: Arc<Vec<usize>>`
  and `line_starts() -> &[usize]` when its slices 2-6 are triggered. So slice 1's new callers (the `LineIndex`
  wrapper, the LSP `LineStarts`, the frame) call `line_of`, `nth_line_start` and the line count, not the raw
  slice; a later storage change then replaces one field, not its callers.
- **Order.** Slice 1 lands before RFC-0042's slice 1 (both rewrite the carried line index and `frame.rs`);
  slice 4 lands after RFC-0040's slices 1 (no anchor alias after `:e!`) and 6 (namespaces), so diagnostics are
  born in their own namespace; slice 6 lands with RFC-0040's slice 3 (`BufferKind`); slice 5 lands with
  RFC-0038's slice 5.

## Changes since review

Revision 2 answers the independent review of revision 1 (five must-fixes; Option A stands):

- **M1, RFC-0038 slice 5**: R5 and D-080 say its "needs #971 (`syntax` in the snapshot)" becomes this RFC's
  slices 1 and 2, and name the line to change in RFC-0038 (`:492` at `ec460fe4`).
- **M2, rebase by diff**: R2 states that one span collapses several edits and clamps the positions between
  them, limits `Rebase` to values that re-derive the span (a syntax tree), withdraws it as an option for
  diagnostics (open question 2), and lists query-and-snapshot.md §3 among the amendments, since it replaces
  §3's "Rebasable through anchors".
- **M3, references**: `Exact`, not `Show` (they are locations); `Show` is position-free only, and the RFC says
  it narrows INV-ASYNC-ORDER's "stale results are dropped".
- **M4, goto**: §2 adds nvim's `get_locations` and Helix's `goto_single_impl`, which jump on a late reply;
  `Exact` is a recorded departure backed by positions-history.md, and goto's payload carries the requesting
  View's cursor so cursor motion without an edit also drops it (open question 3).
- **M5, indent-fold key**: the C4 row cites the confirmed divergence, #2159, with `'vartabstop'`.
- **Re-review (revision 3)**: goto is dropped unless the requesting View is still live, focused and at the
  requested cursor byte (a window switch with no edit passed revision 2's guard); the `Show` sentence names
  `Rebase` as the second exception; §3's history argument names the undo tree and change log; the 20,000-line
  rescan is ≈0.13 ms (bytes, not lines).
- Also: the format, rename and code-action checks cited where they run (`deferred.rs:70`, `:81`,
  `ex_requests.rs:148`), references added to the table of checks; `Arc<Vec<usize>>` in place of `Arc<[usize]>`
  (no copy); the carry survives one transaction, so `xP` pays a full scan; the 77.7 ms frame is a 20,000-line
  figure; which dropped kinds are re-requested; slice 1 fixes `snapshot.rs`'s stale doc comments; slice 4's
  anchors and the freeze cost; the PRD `depends_on: [C-QUERY]` edges stay; salsa's cost restated as duplicate
  synced state, not a second write path; salsa's size against both empty baselines.

## D-record draft

See `spec/DECISIONS.md` D-080 (decided, design).

## Appendix: probes

All at `main` `8ff7fbbf`, `cargo run --release`, outside the repository.

- **Line starts and snapshots** (`qprobe`, a scratch binary depending on `crates/core` by path): a buffer of
  `"    let value = compute(x, y) + offset;\n"` repeated 10,000 and 100,000 times (the `line_index` bench's
  text); median of 50 runs each of: the TUI scan (`line_index.rs:39-46` copied verbatim), a fresh
  `Document::line_starts()`, `line_starts()` after a 1-byte insert mid-file with the previous starts built,
  `Document::apply` of that insert, `snapshot()` twice after an edit with 0, 1,000 and 10,000 line anchors,
  and the `input_edit` prefix/suffix scan (`highlight/cache.rs:255-270` without `point_at`) on two texts one
  byte apart. The first run of the 10,000-line row read 265 µs for the TUI scan (warm-up); the second run's
  figures are reported.
- **salsa** (`salsa_probe`): salsa 0.28.7, `default-features = false`, features `macros, inventory`, one
  `#[salsa::input]` and one `#[salsa::tracked]` function, set and read twice; `strip = true`; compared with an
  empty `main` under the same profile; crates counted with `cargo tree -e normal`, new crates checked against
  ruse's `Cargo.lock`. Without `inventory` the probe built (538,656 bytes) and panicked at start.
- **Upstreams**: nvim v0.12.7 and Helix 25.07.1 sources from `ruse parity fetch`, at the pins in
  `spec/parity/upstreams.yaml`.
