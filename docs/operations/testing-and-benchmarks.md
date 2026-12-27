---
doc: testing-and-benchmarks
project: ruse
title: "ruse Testing & Benchmarking Strategy"
summary: >
  The strategy/reference for how ruse proves correctness and performance: a test taxonomy that fixes the
  FILE FORMATS for each layer (unit, property, differential parity, plugin-compat, protocol fixtures,
  platform matrix, TUI golden/visual-regression, fault-injection, end-to-end/dogfood, deterministic replay);
  the `tests/` directory layout and how `spec/PRD.yaml` `trace.verify` points into it so every feature is
  traceable to evidence; a p50/p95/p99 benchmarking methodology with per-stage latency budgets, a fixed
  baseline gating machine, and realistic-plugin-set measurement; and what the development model's "Proven"
  state requires as evidence per feature type. This doc defines formats + methodology + directory +
  traceability; the CI orchestration, gates, and budget numbers live in ci-cd-and-release.md.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ci-cd-and-release.md
  - development-model.md
  - ../anti-patterns/anti-patterns.md
  - ../design/render-and-frontends.md
  - ../design/stability-and-observability.md
  - ../parity/README.md
  - ../protocols/versioning-and-evolution.md
  - ../../spec/PRD.yaml
---

# ruse Testing & Benchmarking Strategy

> **One home per fact.** [ci-cd-and-release.md](ci-cd-and-release.md) owns *when* tests run (the CI/CD
> pipeline, the merge/release gates) and the *budget numbers* (§10). This doc owns *what the tests are* —
> the file formats, the directory, the traceability, and the benchmarking methodology. Where the two touch,
> this doc points at ci-cd rather than restating it. The development model
> ([development-model.md](development-model.md)) owns the readiness state machine ("Proven"); §5 here says
> which test kind is the evidence for which feature type.

Scope: this is a strategy/reference doc, not a tutorial. It fixes formats and methodology so that fixtures
written under `trace.verify` are uniform, machine-checkable, and don't rot into doc tables (guards
[anti-patterns](../anti-patterns/anti-patterns.md) OPS-8, TEST-2).

---

## v0 scope — measuring the two-crate editor ([D-042](../../spec/DECISIONS.md))

The full methodology (§3) is written for the whole platform (plugins, remote, render IR). This scopes it to
what the two-crate v0 ([D-039]) actually has, and — per RFC-0012's rule that perf choices are made *after*
measurement, never by intuition — fixes **what we measure first** before any optimization lands.

**Per-keystroke cost has these hot spots** (#876 adds another per-frame buffer copy). Naming them (with code homes) so a regression
localizes to one, and so the storage question is not confused with the others. The numbers and the wins that
changed #2, #3 and #4 follow below.

| # | Hot spot | Where | Cost |
| --- | --- | --- | --- |
| 1 | `EditList::apply_to` builds a fresh `Vec`, then the anchor index is rebuilt | `crates/core/src/{edit,document}.rs` | O(n) per edit |
| 2 | Tree-sitter parse: incremental against the kept `Tree`, query bounded to the viewport; the `InputEdit` comes from an O(n) byte diff | `apps/tui/src/highlight/cache.rs` | O(n) diff + reparse of the edit + O(viewport) query |
| 3 | Per-byte color vec, bounded to the viewport | `apps/tui/src/ui/render/mod.rs` | O(viewport) for the colour vec; paint still walks every grapheme above `top` (#840) |
| 4 | Line-start index, cached per revision | `apps/tui/src/ui/window/line_index.rs` | O(n) per edit, O(log n) lookup per frame |

**Hypothesis (to confirm with numbers, not assert):** at daily-driver sizes (hundreds–thousands of lines) a
full buffer copy is tens of µs — negligible — so the *felt* latency is dominated by **#2 (re-parse) and #3
(render)**, not #1 (buffer). A rope's `O(log n)` edit only pays off at MB scale. If the baseline confirms
this, the storage rewrite is **not** the first move.

**The v0 benchmark set** (criterion, `default-features = false`; percentiles per §3.1) isolates the two
pure, terminal-free costs whose comparison answers the hypothesis:

- `crates/core/benches/edit_apply.rs` — a single mid-buffer insert on N = {100, 1k, 10k, 100k} lines (#1).
- `apps/tui/benches/highlight_parse.rs` — one full `spans()` re-parse on the same N (#2).

`render` (#3) is terminal-coupled and has no bench of its own. The
end-to-end input→render budget (§3.2, target < 16 ms) is the sum a human feels.

**Optimization order (measure-first applies to *tradeoff* choices, not to every step):**
1. **(A) highlight caching** — recompute `spans()` only when the revision changed; a no-op frame becomes
   free. No tradeoff (pure removal of wasted work) — justified without a benchmark.
2. **(B) viewport render + scroll** — a **missing feature / correctness gap** (a file taller than the screen
   cannot be edited today), not an optimization. Needed for dogfood regardless of numbers.
3. **(C) incremental tree-sitter** (keep the `Tree`, `tree.edit()` + re-parse) and **(D) incremental line
   index** — real tradeoffs; **gated on the baseline** showing #2/#4 dominate.

**Storage is deferred behind a seam, not chosen now.** *(Amended by D-083,
[RFC-0042](../rfc/accepted/RFC-0042-buffer-storage.md): the seam is a concrete core type `Text`, not a trait
injected from the frontend; its line-aligned block store waits for RFC-0026's trigger, and the byte-offset seal
stays.)* `Arc<Vec<u8>>` (flat bytes) stays until a benchmark
shows buffer mutation actually dominates (MB files). When it does, the swap goes behind a `TextStorage`
trait that seals the coordinate model to **byte offsets** (Edit/EditList/anchor/undo/snapshot already speak
bytes; a rope's char/line coordinates must never leak past the trait). The concrete rope/gap-buffer impl is
**injected from the frontend** so `ruse-core` takes no storage crate (its `[dependencies]` are
`unicode-segmentation`, `unicode-width` and `regex`); the trait alone lives in core. Rope vs an own
gap buffer (amortized `O(1)` for the cursor-local edits a modal editor makes) is itself a measured choice at
that point — neither is in the build today.

### v0 baseline

Captured on adoption so later slices prove they helped and cannot silently regress (absolute numbers are one
dev machine's — a relative baseline, not a budget; the budget numbers live in ci-cd §10). Reproduce with
`cargo bench`.

| N (lines) | #1 apply (p50) | #2 re-parse (p50) | ratio #2/#1 |
| --- | --- | --- | --- |
| 100 | 0.59 µs | 794 µs | ~1350× |
| 1 000 | 18.8 µs | 7.98 ms | ~425× |
| 10 000 | 25.3 µs | 82 ms | ~3200× |
| 100 000 | 1.13 ms | 841 ms | ~740× |

**The hypothesis holds decisively:** the full re-parse (#2) is **~400–3200× the buffer cost (#1)**. At 10 000
lines a single keystroke pays ~82 ms of re-parse *per frame* (≈12 fps, plainly laggy) against ~25 µs of
buffer copy. So a rope would shave ~µs off a cost that is already three orders of magnitude below the one a
human feels: **storage is confirmed the wrong first move.** The wins are **(A) caching** (skip the re-parse
on frames where nothing changed) and **(C) incremental tree-sitter** (re-parse only the edited region) —
exactly where the next slices go.

#### Win (C) landed — incremental parse + viewport-bounded query (F-015 #3)

`apps/tui/src/highlight/mod.rs` was rewritten off `tree_sitter_highlight` (which re-parses internally each
call and hides the `Tree`) onto raw `tree_sitter`: it keeps the previous `Tree`, computes the `InputEdit`
from a prefix/suffix diff of old vs new bytes, and reparses with `parser.parse(src, Some(&old_tree))`. It
also bounds the highlights query to the **visible byte range** (`QueryCursor::set_byte_range`) — the real
lever, since the parse is cheap but walking the whole document's captures is O(buffer). Per-keystroke cost
(`highlight_incremental`, 1-byte edit against a primed tree, ~50-line viewport):

| N (lines) | full re-parse | incremental + viewport | speed-up |
| --- | --- | --- | --- |
| 1 000 | ~7.5 ms | **~1.2 ms** | ~6× |
| 10 000 | ~77 ms | **~10 ms** | ~7.5× |

At daily-driver sizes (≤1k lines) the per-keystroke syntax cost is now well within a frame. Correctness is
pinned by `incremental_matches_full_parse_across_edits` (incremental spans must equal a full parse across
an edit sequence). **Remaining lever:** the `InputEdit` is derived by an O(buffer) byte-diff, which is the
residual cost at 10k+ lines; threading the actual edit deltas from the core `commit` (INV-TXN) would make
it O(edit). Query-driven folds and indents are unbuilt; [spec/PRD.yaml](../../spec/PRD.yaml) F-015 owns the
remaining scope and status.

#### hlsearch spans cached (F-009) — measured, not assumed

The hlsearch/incsearch highlight ran a full-buffer Vim regex (compile + `find_all`) every frame while a
search was active. `CachedSearch` keys it on `(revision, viewport, pattern)` (`search_hl` bench):

| N (lines) | `full_buffer` (old, per frame) | `cached_hit` (idle frame) | `cached_miss` (scroll/edit) |
| --- | --- | --- | --- |
| 1 000 | 37 µs | 4.3 ns | 2.1 µs |
| 10 000 | 351 µs | 4.3 ns | 2.4 µs |
| 100 000 | 3.35 ms | — | 2.3 µs |

**Honest read:** the regex is far cheaper than a tree-sitter parse (37 µs vs 7.5 ms at 1k), so at
daily-driver sizes the old cost was minor (~0.2 % of a frame) — the "same severe class as the highlighter"
framing was an over-claim corrected by measuring. The real wins are (1) **idle frames** — cursor motion /
mode switches now cost 4.3 ns instead of a full regex, and (2) **large files** — the viewport-bounded miss
is ~2.3 µs *regardless of buffer size* vs the old O(n) 3.35 ms at 100k lines. Measure before claiming.

#### Every other perf claim, re-measured (`line_math`, `input_dispatch`, `edit_apply`)

Auditing my own claims with benches rather than analogy:

- **Refactor perf-neutrality (`edit_apply`, post-decomposition):** 581 ns / 10.1 µs / 25.7 µs at
  100 / 1k / 10k lines — unchanged from before `plan()`/`commit` were decomposed and before the DRY
  line-math extraction. The refactors are perf-neutral (Rust inlines the extracted free fns/methods).
  `edit_apply` also covers the `anchor_index` rebuild, so that eager-rebuild is measured here too.
- **Input dispatch (`input_dispatch`):** a 9-key Normal sequence is ~1.34 µs (~150 ns/key). feed_impl's
  decomposition is negligible, and dispatch is human-rate (once per keystroke, never per frame) anyway.
- **Line math (`line_math`) — a claim that was only PARTLY right.** `line_of`/`line_start` (what `row_col`
  runs, once per pane per frame) and `nth_line_start` (the viewport range):

  | N (lines) | `line_of` (cursor at end) | `nth_line_start` (last line) |
  | --- | --- | --- |
  | 1 000 | 6.6 µs | — |
  | 10 000 | 61 µs | — |
  | 100 000 | 623 µs | 2.13 ms |

  "O(pos), fine at daily sizes" is TRUE at ≤10k lines (≤61 µs) but FALSE at 100k: `row_col` is ~0.6–1.2 ms
  and the viewport's `nth_line_start` is ~2.1 ms — and the F-015 viewport work calls `nth_line_start`
  **twice per pane per frame** (vis-start + vis-end), so a 100k-line buffer scrolled near the bottom pays
  several ms/frame just to compute the viewport range. Irony noted: the syntax query is viewport-bounded,
  but the viewport COMPUTATION is O(n). This is exactly D-042's deferred **(D) incremental line index** —
  now measurement-justified for large-file support, still correctly deferred if the target stays
  daily-driver sizes (≤10k = fine). The line index is the next real perf lever, not storage.

#### Win (D) landed — revision-cached line index (`line_index` bench)

`apps/tui/src/ui/window/line_index.rs` (`LineIndex`) caches the line-start byte offsets, rebuilt only on a revision
change (sound per INV-TXN); `render` refreshes it once per frame and does `line_of` / `nth_line_start`
as binary search / array index. Measured vs the O(n) `pos` scan it replaces on the hot path:

| Op @ 100k lines | `pos::` (old, per frame) | `LineIndex` (new) |
| --- | --- | --- |
| `line_of` (cursor row) | 623 µs | 12.6 ns (~49 000×) |
| `nth_line_start` (viewport) | 2.13 ms | 0.32 ns (~6.6 M×) |
| `refresh` (rebuild) | — | 1.32 ms, **once per EDIT**, not per frame |

The O(n) cost moves from per-FRAME to per-EDIT (a revision change), amortized like the buffer copy
`edit_apply` already pays. A 100k-line buffer scrolled near the bottom went from ~4 ms/frame (2×
`nth_line_start`) to sub-ns per-frame lookups. This was measured before claiming — the lesson from #130.

#### The harness caught a bad bench (`ruse bench --check`, #133)

First use of the perf harness flagged `highlight_parse/1000` at 2.6× the baseline. Not noise: the full-
parse bench had been rewritten to build a fresh `CachedHighlight` (and recompile the tree-sitter query,
~12 ms) EVERY iteration, so "full parse" measured query-build + parse (~20 ms), while the incremental
bench built the query once — an unfair comparison inflating the win. Fixed by reusing one highlighter and
`clear()`-ing its tree per iteration: `highlight_parse/100` dropped 12.9 ms → 0.8 ms (pure parse), and
`/1000` returned to ~8 ms, matching the baseline and the honest ~6× incremental win. Exactly what the
harness is for — it caught a measurement defect the eye missed.

---

## 1. Test taxonomy — the layers and their formats

The layer *scopes* and *run-on* schedule are defined in [ci-cd-and-release.md §2](ci-cd-and-release.md)
(L1 Unit, L2 Property, L3 Compatibility, L4 Platform, L5 End-to-end). This section adds the missing half:
the **on-disk format** each kind takes, so a fixture author has one shape to follow. A directory marked
*(planned)* does not exist yet; the "Lives in" cell then says where those tests are today.

| Kind | ci-cd layer | Lives in | Format |
| --- | --- | --- | --- |
| Unit | L1 | in-crate `#[test]`, `crates/core/tests/`, `apps/tui/tests/` | Rust test functions; table-driven where inputs enumerate |
| Property | L2 | `crates/core/tests/properties/invariants.rs`, `reference_model.rs`; `apps/tui/tests/session/fuzz.rs` and others; shrunk failures in the `*.proptest-regressions` beside them | `proptest` generators + shrink; invariants below |
| Differential parity | L3 | `tests/parity/<profile>/fixtures/corpus.yaml` | Declarative YAML fixture (§1.3), optional stock-editor oracle |
| Plugin-compat | L3 | `tests/plugin-compat/<api>-<fixture>/` *(planned; no plugin API yet, F-016)* | WASM built with a **previous** SDK + expectation manifest |
| Protocol fixtures | L3 | `tests/protocol-fixtures/<version>/`, `.../malformed/` *(planned)*; today the LSP frame decoder is fuzzed (`fuzz/fuzz_targets/lsp_frames.rs`) | Versioned golden payloads + malformed/unknown-variant cases |
| Platform matrix | L4 | `tests/terminal-matrix/` (goldens only); `tests/remote-scenarios/` *(planned)*; today the `apps/tui/tests/pty_*.rs` PTY tests and `agent_client.rs` / `agent_ssh.rs` / `agent_mock_ssh.rs` (a mock `ssh` on `PATH`) | Scenario scripts run under each PTY/host driver |
| TUI golden / visual-regression | L4 (subset L3) | `tests/terminal-matrix/golden/`, checked by `apps/tui/tests/screen/goldens.rs` | Cell-grid snapshot (§1.7) |
| Fault-injection | nightly | `tests/fault-injection/` *(planned)*; today `apps/tui/tests/persist/fs_faults.rs`, `journal_torn_write.rs`, `resource_bounds.rs` | Scenario + injected fault + expected graceful outcome |
| End-to-end / dogfood | L5 | `tests/e2e/` *(planned)*; today `apps/tui/tests/lifecycle/e2e.rs`, `scenarios.rs` and the other `pty_*.rs` | Launch→edit→save→restart→recover scripts |
| Deterministic replay | cross-cutting | `tests/replay/` *(planned)*; today `apps/tui/tests/trace/replay/system.rs`, `trace_replay_ex.rs`, `pty_trace_replay.rs`; saved failures in `*.proptest-regressions` and `fuzz/corpus/` | Semantic-event log → expected final document state |

### 1.1 Unit (L1)

Smallest deterministic checks on a single contract: Document, Transaction, Anchor, key parser, command
resolver, register/kill-ring, capability ledger. Prefer **table-driven** functions so a new case is a data
row, not a new function. Unit tests assert on **stable identifiers** — error *codes*
([stability-and-observability.md §2.1](../design/stability-and-observability.md)), command IDs, revisions —
never on whole human-facing strings (which are not contracts).

### 1.2 Property (L2)

Generative tests that assert an **invariant** holds over a generated space, with shrinking to a minimal
counterexample. The four load-bearing invariants (from [ci-cd-and-release.md §2](ci-cd-and-release.md),
guarding [anti-patterns](../anti-patterns/anti-patterns.md) TEST-5/6/7):

- **Undo round-trip** — for any edit sequence, `apply` then `undo` restores the exact prior document
  (bytes + revision relationship). Anchors valid before are valid after. (`crates/core/tests/properties/invariants.rs`.)
- **Anchor-transform invariants** — for any edit and any anchor set, transformed anchors respect affinity
  and never point outside the document; cost is not O(anchors × edits). (`crates/core/tests/properties/invariants.rs`,
  `crates/core/src/text/anchor.rs`.)
- **Transaction atomicity** — a transaction applies fully or not at all; a failed transaction leaves no
  partial mutation and does not advance the revision (guards CMD-16, upholds INV-TXN).
- **Serialization round-trip** — `decode(encode(x)) == x` for every serializable contract (document,
  journal record, protocol message, config). Feeds §1.6 versioning.

Each failing case **must be reduced to a saved deterministic fixture** (§1.10), never left as a seed.

#### v0 status — SHIPPED (`crates/core/tests/properties/invariants.rs`)

The property layer is **live** for the v0 semantic core (the first mechanized test-quality layer beyond
example tests). Seven invariants run under `proptest` (a dev-dependency, not linked into the core crate):

- **UTF-8 / cursor-boundary safety** — no command sequence, from any buffer, ever produces invalid UTF-8 or
  leaves the cursor off a char boundary / out of bounds. (The headline totality property.)
- **Undo/redo round-trip** — full undo restores the initial buffer, full redo the edited buffer, regardless
  of undo-group coalescing.
- **Trace replay determinism** — recording a command sequence and replaying it on the same initial document
  reproduces the exact final state, and survives a serialize→parse round-trip (the RFC-0012 trace pillar).
- **Edit inverse identity** — `inverse(apply(buf))  == buf` for any in-range edit list (the undo substrate).
- **EditList canonical form** — a constructed list is sorted and pairwise disjoint (touching allowed).
- **Transaction atomicity** — a rejected transaction (stale base revision / out-of-range edit) leaves bytes
  **and** revision exactly unchanged; a successful one strictly advances the revision (INV-TXN / F-001).
- **Anchor-transform in-bounds** — after any in-range edit, every still-live anchor resolves inside the
  document, never past the end (INV-ANCHOR totality).

**This layer paid for itself immediately** — on first run it caught two latent core panics that every example
test had missed:

1. A stale Visual-mode selection anchor (a raw byte offset) sliced out of bounds when an edit shrank the
   buffer under it → `EditorState::commit` now clamps the anchor each step (totality; the edit-tracking
   anchor position is deferred to D-027).
2. `EditList::inverse` panicked on *touching* forward edits — the inverse touches too, but `from_sorted`
   demanded a strict gap, and a pure-delete-then-touch collapsed two inverse edits onto one position →
   `inverse` now merges same-position inverse edits and `from_sorted` allows touching (matching `new`);
   `new` also drops no-op edits so they can't seed the collision.

**Reference models, the invariant walker, the deep tier and fuzzing (#906, #909, #920).**

- **Invariant walker.** `Workspace::assert_invariants` (with `EditorState`, `Document`, `View`, `UndoHistory`
  and `AnchorStore` parts) checks the whole editor state and panics on the first broken rule: the undo
  tree's structure, the anchor store's order and bounds, the saved state and a frozen snapshot index, every
  view position inside the text on a char boundary, window, view and buffer-list consistency, and no
  positions left pinned. The command-sequence property, `session_fuzz` (after every key) and the fuzz
  targets call it, so every random test checks the whole state, not only the buffer.
- **Reference model** (`crates/core/tests/properties/reference_model.rs`). A naive cell model (bytes and anchors in one
  list) runs next to `Document` through random transactions, undo, redo, saves, anchor creation and removal
  and snapshots, and must agree on the bytes, each anchor's offset and `invalidated` flag (bias and
  span-delete policy, touching edits applied left to right, #758), and the modified flag at the save point.
  A second model keeps the text as lines and each mark as `(line, column)` and applies whole-line inserts
  and deletes (both `dd` forms), `o` and in-line edits, undo and redo by what they mean to lines (#906): the
  document's line anchors, plain `Tracked` positions and the restorable ones (`uh_namedm` swap) must agree
  with it for `Drop`, `Keep` and `Cursor`.
- **Registers** (`apps/tui/tests/vim/registers.rs`). Random yanks, deletes, puts, motions and undos through
  the headless key path against a shadow model of `:help registers` (`"0`, the `"1`-`"9` ring, `"-`, named
  and appended registers, `"_`). The model was checked against nvim v0.12.6 on 300 random sessions.
- **Keymaps** (`apps/tui/src/input/tests/keymap_check.rs`). The static conflict check of ENG-PROFILE-001
  (#1130): no key is bound twice in one table and no prefix is hidden behind a plain binding, over the
  Vim namespace layers, the Emacs tiers and `C-x` map, and the Native leader menu.
- **Shadow consumers.** The line index refreshed by `(buffer, revision)` equals the `pos` scan after any
  edit/undo/redo run (`line_index.rs`). Manual folds follow edits by line anchors (#819): a fold model
  property (`session_fuzz.rs`) marks the lines in a fold through random `dd`/`o`/`O`/`p`/`P`/`J` and the
  fold must span the marked lines, and the walker checks every fold set (in range, manual flat, indent
  nested) and every fold anchor (`Headless::assert_invariants`).
- **Unicode.** The cursor rests on an extended grapheme cluster boundary after any motion and after `x`,
  `<BS>`, typing and undo over wide, combining, ZWJ, flag and jamo text (`properties.rs`); `session_fuzz`
  types and starts from the same pieces. It found `e`/`E`/`de`, `t`/`T`, `g_`, `<BS>` and the phantom-line
  clamp stepping by code point (fixed with oracle fixtures, #909). The UCD's `GraphemeBreakTest-18.0.0.txt`
  (`tests/unicode/`) runs through the position conversions, `l`/`h`/`$`, `x`, the word motions and `f`/`t`
  (`grapheme_conformance.rs`) and through the painter and caret column (`render.rs`); it found `f` landing
  on a combining mark inside a cluster (#909).
- **File round trip.** `apps/tui/tests/persist/roundtrip.rs` opens and writes back, through the real binary,
  every file in `apps/tui/tests/fixtures/files/` (line-ending mixes, BOMs, no final newline, lone CR, NUL,
  invalid UTF-8, UTF-16, Latin-1, a long line); `persist/encoding.rs` holds the pure property.
- **Deep tier.** Every scaled proptest takes its case count from the one `cases(n)`
  (`crates/core/tests/support/proptest_cases.rs`, std and proptest only; `crate::test_cases` in both libs,
  `#[path]` elsewhere), which scales the cases and the reject budget by `RUSE_PROPTEST_SCALE`. PRs run the
  base counts; the weekly `fuzz.yml` runs the suite at 16x and uploads any new regression line. A
  `proptest!` block with no config reads `PROPTEST_CASES` (4096 there) instead. Left unscaled on purpose,
  for their cost, are `app/session/tests/cache.rs` and `app/lsp_coordinator/workspace_edit/tests.rs` (#2807).
- **Coverage-guided fuzzing.** `fuzz/` is a separate cargo-fuzz workspace (excluded from the root build,
  `DEP-LIBFUZZER`) with targets for keystroke sessions, document operations, key decoding, trace parsing,
  journal replay, the terminal grid and the LSP framing; `fuzz.yml` runs each for 15 minutes weekly on
  nightly. Each target has a committed seed corpus, `fuzz/corpus/<target>/`: a handful of named seeds, each
  kept by `cargo fuzz cmin`; the SHA-1-named inputs a run adds stay untracked (#1319). A PR with a Rust
  change also runs the advisory `fuzz-smoke` job of `ci.yml`: every target built with ASan as `fuzz.yml`
  builds it and run for 20 seconds from its seeds. A crash input is reduced and committed as a regression
  test or proptest seed.

Still deferred: the O(A+E) cost bound as a performance property, and the fault-injection and
replay-corpus layers.

### 1.3 Differential parity — `tests/parity/<profile>/*.yaml`

Vim/Emacs/Native behavior is encoded as **executable fixtures**, not doc tables
([ci-cd-and-release.md §3](ci-cd-and-release.md); guards OPS-8, TEST-2/3; [parity/README.md](../parity/README.md)
weights parity % by usage). This doc fixes the full fixture schema — a superset of the §3 example, adding the
assertion fields the Definition of Done requires (cursor/register/mode/undo/error-timing):

```yaml
name: vim-delete-inner-word
profile: vim                 # vim | emacs | native
parity: [VIM-OP-1, VIM-TOBJ-1]   # parity IDs this fixture is evidence for (back-link to PRD trace.parity)
tags: [operator, text-object]

initial:
  text: "hello world"
  cursor: 1                  # coordinate model per docs/design/positions-history.md
  mode: normal
  registers: {}              # vim registers; emacs fixtures use `kill_ring: [...]`
  selection: null

input:
  profile: vim
  keys: ["d", "i", "w"]      # semantic key sequence, not raw bytes

expected:
  text: " world"
  cursor: 0
  mode: normal
  registers: { '"': "hello", '-': "hello" }   # OR kill_ring: ["hello"] for emacs
  selection: null
  undo:
    groups: 1                # one undo group produced by the whole d-i-w (guards TEXT-12/13)
  error: null               # OR error: { code: "...", timing: after-motion }

oracle:                     # OPTIONAL — differential check against a stock editor
  tool: vim                 # vim | nvim | emacs (version pinned in the runner)
  compare: [text, cursor, registers]   # which fields must match the oracle; others are ruse-defined
```

Semantics of the assertion fields (a fixture asserts **all present** fields, not just final text):

- **text / cursor / mode** — final document text, cursor position, and input mode.
- **registers / kill-ring** — vim register contents by name, or the emacs kill-ring stack; asserting the
  *unnamed*, *yank*, and numbered registers separately is how register semantics are pinned (guards VIM-9).
- **selection** — selection *shape* (characterwise/linewise/blockwise, anchor+head), not just a range.
- **undo.groups** — how many undo groups the sequence produced; this is the contract that a compound edit is
  one undo step, distinct from the transaction count (guards TEXT-12/13; F-005 `undo-grouping`).
- **error / error.timing** — whether an error is raised and **when** in the sequence (e.g. a motion that
  fails mid-operator). Error *timing* is a behavioral contract, not an afterthought.

**Oracle-based differential testing** (`oracle:` block): where ruse claims stock-editor parity and no
hand-authored `expected` is worth maintaining, drive a pinned stock `vim`/`nvim`/`emacs` in a harness on the
same `initial` + `keys` and assert the listed fields match. Use it to *generate* and *police* expectations,
not for ruse-specific behavior (Native profile, ruse extensions) — those keep an explicit `expected`
(guards PAR-6, SPEC-6: do not substitute an external project as the spec).

#### v0 status — SHIPPED (nvim differential oracle, `tools/parity/oracle.py` + `tests/parity/vim/fixtures/corpus.yaml`)

The Neovim half is live and is the primary way the Vim input engine is now built and policed. Notes that
generalize to any oracle:

- **Oracle = pinned binary, black-box.** `tools/parity/oracle.py` runs the pinned `nvim` (`--headless -u NONE
  -i NONE -n -V1`, the probe run from `-c` with its path in `RUSE_ORACLE_PROBE` and its answer written to a
  file of its own; not `-l`, whose `silent_mode` makes nvim 0.13 fail a backwards range with E493 instead of
  asking to swap it, #2332); that `nvim` must equal the census pin (`version_label` in
  [spec/parity/upstreams.yaml](../../spec/parity/upstreams.yaml)) and its version is recorded in every run.
  The oracle tools (`oracle.py`, `extract_neovim.py`, `case_tables.py`, `char_classes.py`,
  `pattern_oracle.py`, `gov parity_oracle`) run the nvim that `oracle.nvim_binary()` picks: `RUSE_NVIM` when
  set, else the pinned release installed side by side, else `nvim` from PATH.
- **The pin follows the latest nvim release (D-088).** When the machine's nvim differs from the pin (a
  Homebrew upgrade ahead of a repin, #2208, or a PATH nvim behind it), install the pinned release beside it:
  `python3 tools/parity/install_pin.py neovim --install` downloads the release tarball for the platform
  (`install_url[_macos_arm64|_macos_x86_64]` in `upstreams.yaml`), checks its sha256, and unpacks it into
  `${XDG_CACHE_HOME:-~/.cache}/ruse-dev/parity/nvim-<version_label>/`, shared by every worktree.
  `oracle.py --selftest` then names the pinned version. The case and character-class tables
  (`case_tables.py`, `char_classes.py`) are generated from that release binary (#2333): it bundles its own
  utf8proc, where Homebrew's build links the system one, and the two answer differently for some code points.
- **Repin procedure** (one reviewed change per nvim release, D-088). nvim is evidence, not authority: every
  behaviour group the new release changes is judged and either adopted, each changed fixture then a known
  divergence citing the judging issue until ruse is fixed, or recorded as a deviation.
  1. In `upstreams.yaml`, set `revision` to the tag's peeled `^{}` commit, `version_label`, and every
     `install_url*` / `install_sha256*` from the release's published digests
     (`gh api repos/neovim/neovim/releases/tags/<tag>`).
  2. `install_pin.py neovim --install`, then `fetch.py`, `extract_neovim.py` (and `gen_ex_table.py`),
     `oracle.py --generate` and `--selftest`, `coverage.py`, `pattern_oracle.py`, `case_tables.py` and
     `char_classes.py`. Discard the regeneration noise of the pins that did not move (Vim, Emacs, Helix).
  3. Diff the corpus against the previous one; account for every changed expectation in
     `tests/parity/vim/known-divergences.txt` (or the pattern oracle's `known(n)`), classify any new census
     item so `gov parity_discovery` passes, and record the judgment in a D-record or the judging issue.
  The 0.13.0 repin (#2332) changed 148 of 5808 expectations (the earlier `-l` probe: 168 of
  5774); its judgment table and its one recorded deviation are in D-088.
  **Non-corruption is the load-bearing property** (three prior harnesses corrupted their own first
  observation): feed keys with `nvim_feedkeys(...,'xt')` then read state via the API AFTER — never through a
  call that itself mutates. The `t` feeds the keys **as typed** (#901): untyped keys are flushed after a
  failed command, never reach a `q` recording, and an untyped `<Esc>` runs a command line instead of
  abandoning it, so an untyped oracle records behaviour no user sees. **The typed feed (#1622):** fed in one
  batch, nvim sees every later key as typeahead, and where that changes the answer the batch result is an
  oracle artifact (an Insert takes typeahead as one run, so `'.` lands on the run's first char; a command
  that leaves `State` stale reads as `mode i`). Such a fixture carries `"feed": "typed"`: its keys are typed
  one per event-loop turn (`nvim_input`, with 'inccommand' off, a preview ruse does not have) and read once
  nvim waits for input again. An artifact is fixed there, never listed in `known-divergences.txt`:
  `oracle.py --selftest` and `--generate` fail on a listed batch fixture whose typed answer differs and on a
  typed fixture whose batch answer is the same, and the ratchet fails on an entry whose reason calls itself
  an artifact. `oracle.py --selftest` (identity + determinism + hand-verified known ops) GATES
  the corpus; `gov parity_oracle` runs it when a pinned nvim is present and otherwise verifies corpus
  integrity only (nvim-optional, so CI without nvim stays green). The weekly `oracle.yml` workflow (#904)
  closes that gap. It installs the nvim and Emacs pinned in `spec/parity/upstreams.yaml` (release URL and
  sha256), runs both selftests, recaptures both corpora and fails on any difference from the committed
  ones. It is not a required check.
- **Fixture inputs are data, not code (#1590).** The human-authored half of each fixture (`name`, `lines`,
  `keys`, and optional `setup`, `file`, `observe`, `folds`, `topline`, `bytes`, `feed`) lives in
  `tools/parity/fixtures/nvim/*.jsonl`: one JSON object per line, `#` comment lines and blank lines allowed.
  JSON strings keep tabs, ESC and other control bytes, trailing spaces and a `bytes` fixture's Latin-1 chars
  exactly; write control and invisible chars as `\uXXXX`. **Append rule:** new fixtures go to
  `i<issue>.jsonl` for their issue (create it if needed), so parallel PRs do not append to one file; the
  `NN-legacy.jsonl` files hold the fixtures that predate the split and are edited in place but never
  appended to. `oracle.py` loads `NN-*.jsonl` by name, then `i<issue>.jsonl` by issue number, and refuses
  any other file name; the corpus keeps that order.
- **Every `expect` is ORACLE-CAPTURED, never hand-written.** For v0 the corpus uses a compact JSON-in-YAML
  form (`{name, lines, keys, expect:{text,cursor,registers…}}`) rather than the full schema above.
- **Config-dependent ops** (indent `>>`, etc.) carry a per-fixture `setup` ex-command so nvim runs under
  ruse's defaults (e.g. `set shiftwidth=4 expandtab`) — cross-default comparison is invalid; match config or
  the fixture lies.
- **Errors are observed as numbers, not text (#901).** Each fixture's `expect` carries `emsg`, the E-number
  of the last error message the keys raised (`v:errmsg`, cleared first; `""` for none), and `failed`, whether
  any command failed, an error or a Normal-mode beep (seen in a second process as Vim flushing untyped keys
  queued after the failure; best effort, a failure inside a macro replay is missed). `emsg` is compared
  against the E-number of the last error ruse put on the status line (`Headless::emsg`); `failed` is
  captured only, since ruse has no bell. Error fixtures assert the state after the failure too, usually by
  typing a key after it.
- **Mode, marks, registers, the Visual area and undo (#900).** Every fixture records `mode`
  (`nvim_get_mode()`); `nvim_feedkeys(.., 'x')` ends Insert mode and drops an armed operator once the keys run
  out, so what it tells apart is Normal, Visual, Select and the command line. Four more are recorded only
  where a fixture observes them, by its `observe` list or by its group (`OBSERVE_GROUPS` in `oracle.py`), so
  the corpus stays reviewable:
  - `marks`: a-z, `<`, `>`, `[`, `]`, `.`, `^` as `[line, col0]`, with `visualmode()`. Column -1 is MAXCOL, a
    linewise end whose column is not compared. The `'.` that `nvim_buf_set_lines` sets is dropped when the
    keys changed nothing.
  - `regs`: `"1`-`"9` and `"-`.
  - `visual`: in Visual mode, the kind and the fixed end (`getpos('v')`).
  - `undo`: the text after each `:undo` back to where the keys started. Only fixtures under `UNDO_SETUP`
    record it; its undo break makes the walk stop there. ruse walks `Command::Undo` the same way.

  The existing fields regenerate byte-identically; only the new ones are added.
- **Coverage by scenario class.** `python3 tools/parity/scenario_classes.py` tags each fixture with the
  classes its keys touch (motion, operator x motion, text object, Visual, Insert, Ex, register, macro, undo,
  marks, search, counts, error, multibyte, edge buffers, dot-repeat, config) and names the thin ones;
  `--list CLASS` prints a class's fixtures. The tagging reads the keys heuristically; it does not run them.
- **A divergence is allowed only when it is listed (#883).** `apps/tui/tests/vim/parity.rs` types each
  fixture's keys into the headless session (the real key path, #895), `emacs_parity_compare.rs` resolves
  each command by name and also types its default binding (ratcheted separately in
  `tests/parity/emacs/known-key-divergences.txt`); each reports verified-vs-divergent, then
  checks the run against the committed `tests/parity/<editor>/known-divergences.txt`. It FAILS on a
  divergent fixture that is not listed (a regression, or a new fixture ruse does not match yet) and on a
  listed fixture that now verifies (delete the line), so the list only shrinks. The list is the work-list;
  adding to it is a reviewed change with a reason, never a way to silence a regression.

**Differential session fuzzing (#904).** Every fixture above is a hand-chosen case. `tools/parity/diff_fuzz.py` generates sessions instead, runs each
in the pinned nvim and in ruse, and minimises each divergence to a fixture line. It is a finder, not a gate:
nothing it does changes the corpus or fails a build.
`diff_fuzz.py` is the bounded entry point (find and minimise in one run); `gen_sessions.py` is the
step-by-step corpus and bucket report of the #2505 spike, for runs of thousands of sessions. The two run under
different setups (`gen_sessions.py` sets nvim's factory `tabstop=8 shiftwidth=8 noexpandtab` on both sides,
`diff_fuzz.py` ruse's defaults), so their divergence counts are not comparable; for minimising, `diff_fuzz.py`'s
ddmin supersedes `gen_sessions.py shrink`.

```sh
python3 tools/parity/diff_fuzz.py --seed 904 --cases 200 --budget-s 60   # about a minute; --seed omitted = from the clock
python3 tools/parity/diff_fuzz.py --seed 904 --observe regs,marks,visual   # also compare marks and the Visual area
python3 tools/parity/diff_fuzz.py --ruse-bin <the built vim test binary>    # skip cargo; --json FILE keeps the record
```

- **Cases.** Case *i* of a seed is the *i*-th session of `random.Random(seed)` over the `gen_sessions.py`
  grammar (#2505): 2-8 commands over a 1-6 line buffer (ASCII, blanks, tabs, wide and combining characters):
  motions with counts and `f`/`t`, operators over motions, text objects and marks, doubled operators, simple
  changes, registers, Insert runs, `.`, `u`/`<C-r>`/`U`, marks, Visual char/line/block with their operators,
  search, `<C-a>`/`<C-x>` and short Ex lines. The same seed gives the same cases in any run length. The run
  refuses to start if the grammar types a key the census (`spec/parity/inventory/neovim/mode_key.yaml`) marks
  `unsupported` in the mode it is typed in: Normal, its `g` keys (`mode_key.normal.g`), after an operator
  (`operator_pending`), Visual, Insert, text objects and the command line (`cmdline`). Macros, `:g`, windows,
  shell and file commands are not generated.
- **Same options on both sides.** Each case edits its lines as a file (`disk`), so the undo history starts
  empty on both sides, under `setup` `set tabstop=4 shiftwidth=4 expandtab scrolloff=5`: nvim is set to the
  shipped defaults ruse deliberately keeps apart from nvim ([parity/neovim.md](../parity/neovim.md), #2576),
  and the comparator gives ruse Vim's factory search case, as for every fixture.
- **Comparison.** nvim runs through `oracle.run_neovim` (the self-tested oracle) under the feed a user's
  typing gives (#2558: the batch answer unless it is a typeahead artifact). ruse runs through the ignored
  `parity_generated_corpus_report` test, which replays a scratch corpus with the ratchet's own
  `fixture_diffs`, so a finding is exactly what the committed corpus would report. Compared by default:
  text, cursor, mode, the error, `""`, `"0`, `"1`-`"9` and `"-`. Marks are opt-in (`--observe marks`):
  their divergences today are open issues and batch-feed artifacts.
- **Minimising.** Each divergence class (the fields that differ × the kind of the last command) gives its
  smallest session, which ddmin reduces over its commands, then its buffer lines, then its keys one by one
  (the final `<Esc>` kept, a combining mark kept with its base, and a candidate whose keys join into another
  key, such as `<lt>` or `<F1>`, dropped unless the session already typed that span, such as `<2i>`), then the
  words of its lines; the four stages repeat until a pass removes nothing. Only a candidate that differs on the
  same fields is kept; triage checks the cause. Each round's candidates of all classes are one batch: one
  oracle pool and one ruse run.
- **Bounds.** Comparison stops at `--cases` or half of `--budget-s`, minimising at the budget (a class cut
  off is printed as `partial`). The budget is checked between rounds, so the last round can overshoot it by
  one round's time. `--max-minimise` (8) classes are minimised; the rest are listed. Building the test binary
  is not counted: `cargo test --no-run` is a no-op on a fresh build. `--jobs` (half the CPUs, at most 6)
  bounds the nvim processes and the replay threads; cargo builds with at most half the CPUs.
- **Hangs and crashes.** A replay gets 10 s per session per thread plus a margin. One that hangs or exits
  non-zero is bisected down to the session that does it, which is reported as a `timeout` or `crash`
  divergence (a finding of its own); the run goes on.

**From a finding to a fixture and an issue.** Each minimised class prints its diffs and a fixture line:

1. Check it is ruse's, not the harness's: run the fixture's keys in `nvim -u NONE` by hand (or the oracle
   with `"feed": "typed"`), and read the Vim help for the command. A difference that only the batch feed
   shows is an oracle artifact (#1622), never a finding.
2. Search the open issues and `tests/parity/vim/known-divergences.txt` for the rule. A known rule gets the
   fixture as a new site on its issue; a new one gets an issue in the next milestone, titled by the rule,
   not the keys.
3. Put the line in `tools/parity/fixtures/nvim/i<issue>.jsonl`, renamed `i<issue>_<what>`, run
   `python3 tools/parity/oracle.py --generate`, and list the fixture in `known-divergences.txt` with
   `# #<issue>: reason` until the fix lands (the ratchet then fails until the line goes).

**Fixture taxonomy — ATOMIC then COMPOSITE (do both):**

- **Atomic** — one operation (`dw`, `di(`, `3x`). Pins per-op correctness; found e.g. the `di(` forward-scan
  and count-not-applied bugs.
- **Composite** — a 6–20 keystroke *editing session* (`ciwX<Esc>w.`, `"ayiw$"ap`, `vjdp`). These test
  **cross-command state** — dot-repeat chains, named-register reuse, count accumulation, mode transitions —
  which atomic fixtures structurally cannot reach. **Composite fixtures find INTERACTION bugs**: they
  surfaced that dot-repeat (`.`) was entirely unimplemented, that named registers (`"a`) mis-parse, and a
  charwise-multiline paste cursor bug — none visible to single-op tests. **A corpus of only atomic fixtures
  gives false confidence; composite coverage is required, not optional.**

### 1.4 Plugin-compat — `tests/plugin-compat/`

Ecosystem-stability gate ([ci-cd-and-release.md §4](ci-cd-and-release.md); guards ECO-9, TEST-13/14, and
Critical-15 #15). Each fixture is a directory holding a **WASM plugin built with a previous SDK** plus an
expectation manifest:

```
tests/plugin-compat/
├── api-v1-minimal/         plugin.wasm (built w/ SDK v1.0)  +  expect.yaml
├── api-v1-git-view/
├── api-v1-language-service/
├── api-v1-remote-provider/
└── api-v1-media-view/
```

`expect.yaml` asserts the cross-version contract: command registration succeeds, declared events are
received, transaction requests are honored, capability negotiation resolves. On every core PR the host is
built with the **current** SDK and each old-SDK plugin is loaded: **if an existing fixture breaks, merge is
blocked.** New API surface may be added additively; existing fixtures may not regress. Old-SDK artifacts are
committed as opaque binaries (or built from a pinned SDK tag) so "previous" is reproducible.

### 1.5 Protocol fixtures — `tests/protocol-fixtures/`

The remote, plugin, render-IR, diagnostic, and command-descriptor schemas are long-lived contracts
([ci-cd-and-release.md §5](ci-cd-and-release.md), [versioning-and-evolution.md](../protocols/versioning-and-evolution.md)).
Three fixture families:

```
tests/protocol-fixtures/
├── v1.0/          golden payloads (canonical serialized messages for each schema)
├── v1.1/
└── malformed/     truncated / type-mismatched / out-of-range payloads
```

Required assertions (the additive-evolution rules):

- **Backward read** — the current decoder reads every `v1.0/` golden payload.
- **Unknown enum variant** — an unrecognized variant is tolerated (ignored/deferred), not fatal.
- **Missing optional field** — decodes with the documented default.
- **Ignored new capability** — an old peer ignores an added capability without error.
- **Malformed** — every `malformed/` payload yields a *typed* protocol error (code), never a panic or
  silent accept.

Golden payloads are **frozen once published** — a changed byte is a breaking-change signal.

### 1.6 Platform matrix — `tests/terminal-matrix/`, `tests/remote-scenarios/`

L4, run on main/nightly (WSL/tmux/SSH are not per-PR — hard to reproduce on hosted runners,
[ci-cd-and-release.md §1](ci-cd-and-release.md)). A scenario is written once and executed under each driver:

- **Terminal drivers** — Unix PTY, Windows ConPTY, tmux (passthrough), WSL, SSH.
- Each driver runs the same scripted session and asserts input parsing (partial escape sequences, bracketed
  paste, query-response vs user input; guards TERMIN-14/15/16), capability probing, and — where visual — a
  cell-grid golden (§1.7).
- **Remote scenarios** (`tests/remote-scenarios/`) — first-connect bootstrap, reconnect/resume, SSH-drop
  recovery, path translation (guards TEST-9/10/11, REMOTE-8/9).

**Status.** No driver and no scenario format exist yet: `tests/terminal-matrix/` holds only `golden/`, the
headless cell-grid goldens of §1.7, which run on every PR with the crate tests. PTY behavior is tested by
`apps/tui/tests/pty_*.rs` on the CI host's own PTY (Linux and macOS).

### 1.7 TUI golden / visual-regression

The render path is a deterministic transformation ([render-and-frontends.md §5](../design/render-and-frontends.md));
golden tests snapshot the end of it. What exists (#905, #2103):

```
keys → Headless session → gather (Session::with_frame_input) → paint_frame → screen::Screen cell grid → golden text
```

- **No separate Render Tree or virtual terminal.** The paint IR is the `screen::Screen` cell grid: `paint_frame`
  writes cells (a grapheme cluster, a continuation cell for a wide glyph's right half, a style) and does no IO.
  `Headless::screen` gathers and paints a frame exactly as the event loop does, at the session's size, on a
  terminal without graphics, and repeats the pass while the post-render asks for one (INV-REPAINT). The flush to
  escape sequences is tested apart: the redraw-equals-repaint property (`ui/render/tests/flush.rs`) replays the
  diff bytes through the VT emulator (`term_grid.rs`) and compares grids.
- **The snapshot format** (`headless.rs` `golden`), one file per golden, `tests/terminal-matrix/golden/<name>.txt`:
  1. one line per screen row, `NN|` then the row's clusters; a wide glyph's right half is left out (its width
     is implied by the cluster), trailing blanks are trimmed;
  2. `caret R,C` (0-based screen cell) or `caret hidden`;
  3. `styles`, then a legend of the frame's non-default styles, each a letter in order of first use
     (`a: fg=DarkGrey`, with `bg=`, `bold`, `underline`, `italic`, `reverse`, `dim`, `blink`, `conceal`), then for
     each row with a styled cell `NN|` and one letter per cluster of that row's text (`.` the default style).
  Not recorded: a per-cell width column, raw escape sequences (TERMOUT-2, RENDER-2), images (the goldens paint
  with graphics off).
- **Running.** `apps/tui/tests/screen/goldens.rs` drives each case through the real key path (`Headless::keys`,
  `Headless::resize` for a terminal resize) and compares the frame with its file. After a deliberate change,
  regenerate with `RUSE_UPDATE_GOLDENS=1 cargo test -p ruse-tui --test screen goldens` and review the diff.
- **Grounding.** Each golden is checked against pinned nvim (`spec/parity/upstreams.yaml`) for the same keys and
  size: `nvim --clean --headless`, `screenstring()` per cell after `:redraw!`, the caret from `win_screenpos()` +
  `winline()`/`wincol()` (`screenpos()` gives a tab's first cell, not the caret). nvim runs with its defaults but
  for `'laststatus'` 3 (ruse's one bar and `─` dividers) and `'scrolloff'` 5 (ruse's default, `editor.scrolloff`);
  a golden that sets `'tabstop'` or another option sets it in both. The test's doc comment states the nvim
  evidence. The ruse-only goldens have no nvim counterpart and are exempt: `picker`, `image_placeholders`,
  `image_unfocused`'s image band, and the bar's text past nvim's `'statusline'` (`NORMAL`, `[win n/m]`). A golden
  that pins a frame differing from nvim without a recorded deviation is listed in
  `tests/terminal-matrix/golden/known-divergences.txt` (`name # #<issue>: what differs`, the same format as the
  parity lists), by one rule per cause: every golden that splits is listed under #634 for the new window's side and
  size (nvim's are compared at its defaults; with `'splitright'` / `'splitbelow'` the side matches, not the odd
  row). `render_goldens.rs` fails on an entry that names no golden, names one twice or cites no issue, and
  `tools/parity/divergence_issues.py` checks the cited issue is open.
- **Case classes** (TERMOUT-3/4/5, TERMOUT-13) and their goldens: wide CJK at a pane edge (`wide_edge`,
  `fold_wide_edge`, `menu_over_wide`); combining marks, emoji ZWJ, modifier, flag, keycap and VS15/VS16 sequences
  at pane edges and under wrap (`graphemes`); East Asian ambiguous width under `'ambiwidth'` single
  (`ambiwidth_single`; `double` is not built, #672); tabs (`tabs_ts8`, `tabs_list`, `tabs_lcs_three`); resize,
  before and after, with wrap reflow, split ratios and the caret (`resize_wrap*`, `resize_vsplit_*`,
  `resize_split_*`); the first row of a window that starts inside its top line (`skip_marker*`, with `precedes`
  after `'showbreak'` and over a wide glyph); the bar's `<`
  cut (`status_cut`, `status_cut_wide`). A tabline golden waits for tab pages (#633).
- **Screen differential oracle** (#2103 item 1, D-095). The grounding above, made mechanical for layout cases:
  `tools/parity/screen_oracle.py` runs pinned nvim headless per fixture of `tools/parity/fixtures/screen/i<issue>.jsonl`
  (`lines`, `size` `[cols, rows]`, `keys`, and optionally `set`, `feed: typed`, `resize` steps), reads every
  cell with `screenstring()` and the caret as above, and writes `tests/parity/screen/fixtures/corpus.yaml`;
  `apps/tui/tests/screen/parity.rs` replays each fixture through `Headless::with_size` + `set_options` + `keys`
  (+ `resize`) and compares the window rows (all but the bar and message rows, trailing blanks trimmed) and the
  caret, under the ratchet of `tests/parity/screen/known-divergences.txt` (`parity_ratchet/mod.rs`: an
  unlisted divergence and a listed fixture that now matches both fail; `divergence_issues.py` checks each cited
  issue is open). nvim runs `'laststatus'` 3, `'scrolloff'` 5 (ruse's default; `test_screen_oracle.py` fails when the two drift), `'splitright'`/`'splitbelow'` and a `'foldtext'`
  painting ruse's summary (#637); split fixtures keep windows at least 20 columns wide (#634); a fixture with a
  tab sets `'tabstop'`. A fixture whose keys err or end outside Normal mode in nvim is refused, and every
  fixture is captured under both feeds so no feed artifact is recorded (#1622). The oracle cannot see a message
  (headless nvim writes them to stdout, not to its grid); a ruse message that grows over the windows shows as a
  divergence in the window rows (`scr_shortmess_t_fewer_lines` pins that `'shortmess'` `T` keeps it on its row,
  #2579). The cases: wrap and `nowrap` (with
  `'sidescroll'`, `'sidescrolloff'`), `'showbreak'` (with `'number'`, and `'cpoptions'` `n` with each gutter column, `'breakindent'`, `'list'`, folds, the screen motions and smooth scrolling, #2573), `'linebreak'` and `'breakat'`,
  `'breakindent'` and `'breakindentopt'`, closed folds, `:split`/`:vsplit`, `'number'`/`'relativenumber'`/
  `'numberwidth'`, `'list'` with `'listchars'`, `'tabstop'`, `'display'`, the skip-row marker, wide glyphs under
  wrap, and single-window resizes. PR CI runs no nvim: the corpus is committed. Regenerate with
  `python3 tools/parity/screen_oracle.py --selftest && python3 tools/parity/screen_oracle.py --generate` and
  review the diff; `gov parity_oracle` checks the corpus's pin. Faces are not compared yet (#2574), and the
  weekly recapture in `oracle.yml` waits on the maintainer (#2575).
- **Not yet:** per-profile snapshots (compatibility vs enhanced, [render-and-frontends.md §4](../design/render-and-frontends.md),
  INV-CAP-DEGRADE: images degrade to placeholder bands, which `image_placeholders` covers for the no-graphics
  case only) and face comparison in the screen differential (#2574).

### 1.8 Fault-injection — `tests/fault-injection/` (planned)

The directory does not exist yet. Today the fault cases are crate tests: `apps/tui/tests/persist/fs_faults.rs`
(filesystem failures and hostile paths; a full disk is not simulated), `journal_torn_write.rs` (a journal cut
mid-write) and `resource_bounds.rs`.

Inject a failure and assert **graceful, bounded** behavior ([ci-cd-and-release.md §12](ci-cd-and-release.md);
validates [stability-and-observability.md §6-7,§13](../design/stability-and-observability.md); guards
TEST-8, PERSIST-4). Fault set: **disk full, permission loss, process crash, packet loss, truncated
journal.** A fixture pairs a scenario with an injected fault and the expected outcome expressed as a *typed
error code + recovery action + no data loss* — e.g. a truncated recovery journal replays the valid prefix
and stops, never replaying corrupt tail (F-008 `truncated-journal`; guards PERSIST-4). The assertion is on
the recovery *contract* (state machine transition + error code), not on log text.

### 1.9 End-to-end / dogfood (L5)

Full lifecycle: **launch → edit → save → restart → recover** ([ci-cd-and-release.md §2](ci-cd-and-release.md)).
Plus a **dogfood corpus** — real editing sessions of the ruse repo itself, replayed nightly as a soak test.
E2E complements, never replaces, the lower layers (guards TEST-1: not "only UI tests").

#### v0 status — SHIPPED (system level: the binary as a process)

Two layers now drive the whole vertical, not just in-library units:

- **`apps/tui/tests/trace/replay/system.rs`** spawns the **real compiled `ruse` binary** (`CARGO_BIN_EXE_ruse`)
  through its headless `--replay` entry (F-022) and asserts on **stdout + exit code** — argument parsing,
  trace/file IO, the core replay pipeline, and every FAILURE path (missing args, unreadable inputs,
  malformed trace, and a base-hash mismatch that must be *rejected*, not misapplied). This is the only
  test that exercises the finished binary as a process.
- **`apps/tui/tests/vim/lang_arg.rs`** drives the **real input engine + core together** exactly as
  `app/session/event_loop.rs::run` composes them (keystroke → Lang-Arg translate → `Feed` → `Command` → edit), covering the
  F-027 vertical the inline `feed` unit tests cannot reach (translated edits on a real document,
  dot-repeat replaying the translated char, and the adversarial "and to nothing else" boundary at the
  document level).
- **`ruse_tui::headless::Headless`** (#895) is a terminal-free session over the binary's real key path: it
  owns the same `Session` `app/session/event_loop.rs::run` drives and feeds keys through `Session::on_key` (macro layer,
  session prefixes and chords, pickers, `H`/`M`/`L`, the input engine, the Ex dispatch), running the per-frame
  work (`pre_frame`, `post_render`) before every key, macro-replayed keys included. Keys are Vim notation,
  decoded as crossterm decodes a legacy terminal (`<C-\>` is `CTRL-4`, uppercase carries `SHIFT`). Tests read
  the buffer, cursor, mode, mark, registers and status message. `apps/tui/tests/session/intercepts.rs`
  repeats the `pty_intercepts.rs` cases through it in microseconds; the PTY file stays as the check that the
  binary wires the same path.
- **`apps/tui/tests/session/fuzz.rs`** is the **full-stack keystroke fuzzer**: random Vim keystroke
  sessions (up to 140 keys) driven through the headless session, so every key takes the real key path. It asserts the load-bearing kernel invariants after EVERY key (valid UTF-8, cursor
  on a char boundary) and that a full undo of any session restores the initial buffer; a separate
  monotonic-alphabet variant (no in-session `u`/CTRL-R) asserts the full undo↔redo round trip. This is the
  first test to fuzz the COMPOSED stack over long sessions — where mode × operator × register × dot ×
  undo-grouping interactions live. (It already surfaced one finding — see below.)
- **`apps/tui/tests/session/scenarios.rs`** is a curated set of realistic multi-step sessions, typed through the
  headless session (no hand mirror of the `Session` key path), with exact end-states — dot-repeat × count, named-register yank/paste, visual + operator, search → change → `n` →
  `.`, substitute + undo grouping, blockwise-insert replication + undo, and multi-window buffer sharing —
  each a readable regression guard for a known-tricky cross-feature interaction. All pass, i.e. the
  compound behaviours match Vim, not just the single ops the oracle corpus covers.

**Fuzzer finding (FIXED):** the session fuzzer showed that `i`…`CTRL-O u` (undo via the Insert one-shot)
dropped to **Normal** mode instead of returning to Insert — the undo/redo command plans hardcoded
`mode: Mode::Normal`, clobbering the KL-OBL-5 one-shot resume. Fixed by making undo/redo PRESERVE Insert
(they restore document state, not mode; the engine only reaches them from Normal or from Insert via
`i_CTRL-O`, so preserving Insert is correct and Normal is unchanged). Regression tests:
`crates/core/src/editor/` `undo_via_insert_one_shot_returns_to_insert` + `undo_from_normal_stays_in_normal`.
This is the loop working as intended — the fuzzer found a real parity edge and it was closed.

**PTY layer (#896):** the *live-terminal* path runs the real binary on a pseudo-terminal
(`apps/tui/tests/support/mod.rs`: scratch `HOME`, explicit environment, bounded waits). It asserts on disk
contents, exit status and terminal teardown, not on screen scraping:

- **`apps/tui/tests/lifecycle/e2e.rs`** — edit/save/quit, failed writes, recovery prompts, signals.
- **`apps/tui/tests/session/intercepts_pty.rs`** — the session's key intercepts end to end (the same cases run
  headless in `session_intercepts.rs`).
- **`apps/tui/tests/terminal/input.rs`** — raw input decoding: escape sequences and UTF-8 split across reads,
  ESC-as-Alt (Vim: `<M-x>` = `<Esc>x`; Emacs: ESC is the meta prefix), kitty keyboard keys and release events,
  and bracketed paste chunked at the start/stop codes, a 64-byte boundary, CRLF and a 24 KiB burst.
- **`apps/tui/tests/lifecycle/cli.rs`** — `--help`, `--version`, usage errors (exit 2), `--`, and the
  one-line refusal without a terminal on stdin or stdout (exit 1).

The TERM/COLORTERM capability matrix is a pure unit test of the detection order
(`terminal/capabilities.rs`, env passed as a function). CI also `cargo install`s the binary and runs
`--version` from the install prefix. Still manual: the rendered screen itself (§1.7 TUI golden).

### 1.10 Deterministic replay — `tests/replay/` (planned)

The directory does not exist yet. Today the replay tests are `apps/tui/tests/trace/replay/system.rs`,
`trace_replay_ex.rs` and `pty_trace_replay.rs`; shrunk property failures are committed as
`*.proptest-regressions` beside their tests, and the fuzz seeds live in `fuzz/corpus/`.

The replay log is a **semantic-event log** (commands + origins), *not* the raw keyboard byte stream and *not*
the debug log ([stability-and-observability.md §5](../design/stability-and-observability.md); guards DET-1,
DET-2). Replaying the same log against the same starting state must reproduce the **identical final document
state** (revision + bytes) — determinism is a contract (results must not depend on async completion order,
DET-3; timestamps are injected, not sampled).

- **Fuzz failures are saved as replay fixtures.** Every property/fuzz counterexample (§1.2) is reduced and
  committed here as a permanent regression, so a fix is proven by a replay, not by a raised `sleep()`
  (guards DET-4, TEST-20).
- The replay corpus is also the **real command-sequence replay corpus** the DoD requires (§5; guards
  TEST-21).

#### v0 status — SHIPPED (determinism at the process boundary)

`apps/tui/tests/trace/replay/system.rs` asserts the DET-1 contract on the real binary: the **same trace against
the same base reproduces identical final bytes** across runs, and a trace whose recorded `doc_hash` does
not match the file is **rejected** (`TraceError::HashMismatch`) rather than run against the wrong base —
the failure mode this contract exists to forbid. Fuzz-counterexample-as-fixture (DET-4) remains future.

---

## 2. `tests/` directory layout & traceability

`tests/` holds today: `tests/parity/{vim,emacs}/` (the oracle corpora `fixtures/corpus.yaml` and the
`known-divergences.txt` lists), `tests/terminal-matrix/golden/` (render goldens for `render_goldens.rs`),
`tests/unicode/` (the Unicode `GraphemeBreakTest` data for `grapheme_conformance.rs`) and `tests/quarantine.yaml`
(the `#[ignore]` register, #1320). Other tests live next to the code (table above). The tree below is the target
layout. A `planned` feature's `trace.verify` in `spec/PRD.yaml`
may point into it; a `status: done` feature's `trace.verify` names the real test files that prove it (crate
tests, inline test modules, the parity corpus), and `spec-validate` fails when one does not resolve (#886).

```
tests/
├── unit/                 L1 — per-contract deterministic checks
├── property/             L2 — proptest invariants (§1.2)
├── integration/          L3/L4 — cross-component scenarios
├── parity/               L3 — differential fixtures
│   ├── vim/              fixtures/corpus.yaml (live); operator-motion.yaml, text-objects.yaml, registers.yaml,
│   │                     undo-tree.yaml, search-substitute.yaml, ... (trace.verify targets)
│   ├── emacs/            fixtures/corpus.yaml (live); kill-ring.yaml, prefix-keys.yaml, universal-arg.yaml (targets)
│   ├── native/           modal-text.yaml, leader-discovery.yaml
│   └── expected/         oracle-captured / shared expectations
├── plugin-compat/        L3 — old-SDK WASM fixtures (§1.4)
├── protocol-fixtures/    L3 — v1.0/ v1.1/ malformed/ (§1.5)
├── terminal-matrix/      L4 — golden/ (live, §1.7); the PTY/ConPTY/tmux/WSL/SSH drivers (§1.6) are planned
├── remote-scenarios/     L4 — connect/resume/disconnect (§1.6)
├── fault-injection/      nightly — disk-full/perm-loss/crash/packet-loss/truncated-journal (§1.8)
├── replay/               deterministic replay corpus + saved fuzz failures (§1.10)
├── e2e/                  L5 — lifecycle + dogfood (§1.9)
└── benches/              performance benchmarks (§3)   # may live at repo root as benches/
```

### Traceability — every `mvp`/`must` feature → fixtures

The chain is `F-* → trace.parity (parity IDs) → trace.design (design doc) → trace.verify (fixtures here)`
([development-model.md](development-model.md) "traceability chain"; enforced by `spec-validate`'s DoD rule —
every `stage: mvp` / `priority: must` feature must resolve `trace.design` and carry non-empty `acceptance`).
Each feature's `trace.verify` paths and stage live in [spec/PRD.yaml](../../spec/PRD.yaml). Below is the dominant
test *kind* that is its evidence. **A feature is not Proven until these fixtures exist and pass** (§5).

| Feature | Evidence kind |
| --- | --- |
| F-001 Transactional editing | Property + Unit |
| F-002 Document & coordinate model | Property + Unit |
| F-003 Keymap layer router + Vim profile | Differential parity |
| F-004 Semantic command engine + palette | Unit + Integration |
| F-005 Undo/redo grouping | Parity + Unit |
| F-006 TUI rendering (ANSI/Unicode) | Unit + TUI golden |
| F-007 Buffers/views/windows/splits | Integration + Unit |
| F-008 File open/save/crash recovery | Fault-injection + Unit |
| F-009 Search & substitute | Differential parity |
| F-010 Terminal capability detection | Unit + Platform |
| F-011 PTY-backed terminal buffer | Platform matrix |
| F-012 Emacs input profile | Differential parity |
| F-013 Native input profile | Differential parity (explicit expected) |
| F-014 Built-in LSP (local+remote) | Integration |
| F-015 Tree-sitter highlighting | Integration + Property |
| F-016 Plugin protocol + host | Integration + Plugin-compat |
| F-017 Remote client/runtime (SSH) | Remote scenarios (fault-injection) |
| F-018 GUI frontend | TUI/render golden (cross-frontend) |
| F-019 Extension marketplace | Plugin-compat + reproducibility |
| F-020 AI agent integration | Integration (preflight) |
| F-021 Debugger (DAP + location) | Integration |
| F-022 Command traces & deterministic replay | Unit + Property |
| F-023 Operators, motions & dot-repeat | Differential parity |
| F-024 Insert namespace | Differential parity |
| F-025 Visual + Select namespaces | Differential parity |
| F-026 Command-line namespace | Differential parity |
| F-027 Lang-Arg namespace | Differential parity |
| F-028 Text objects | Differential parity |
| F-029 Registers / kill-ring | Differential parity |
| F-030 Runtime health check | Unit |
| F-031 Rich in-buffer rendering | Property + Unit |
| F-032 Multi-buffer arena | Unit + Property |

> `spec-validate` checks that every `trace.verify` and `trace.contract` path of a `status: done` feature
> **resolves to a real file**, and that a done feature's `trace.verify` is not empty (#886). A done feature
> with a dangling `verify` path fails CI — the machine-checkable form of "no evidence, not Proven." Paths of
> `planned` features name where the proof will live and are not checked.

---

## 3. Benchmarking methodology

Performance is a **merge gate**, not a vibe ([ci-cd-and-release.md §10](ci-cd-and-release.md), which owns the
budget *numbers* and the gate wiring). This section owns the *methodology* — how to measure so the numbers
mean something. It is the "don't" mirror of [anti-patterns](../anti-patterns/anti-patterns.md) PERFS.

### 3.1 Percentiles, not averages

Report and gate **p50 / p95 / p99** for every latency benchmark; **never a single average** (guards PERFS-3).
A mean hides the tail that users actually feel. The gate is on p95/p99 as defined in ci-cd §10.

### 3.2 Per-stage latency budgets

Latency is attributed to the transformation pipeline stages
([render-and-frontends.md §5](../design/render-and-frontends.md)), so a regression localizes to a stage
rather than "the editor got slow":

```
input → command → transaction → render
 (parse)  (resolve)  (apply)      (lower + diff + emit)
```

Each stage carries its own budget; the **end-to-end input-to-render** budget is the sum the user feels.
The **canonical budget numbers live in [ci-cd-and-release.md §10](ci-cd-and-release.md)** (e.g.
input-to-render p99, startup p95 vs baseline, idle CPU). Any per-stage split introduced here is
**provisional** until promoted into ci-cd §10 as the single home:

| Stage | Metric | Budget |
| --- | --- | --- |
| input → command | key/escape parse + resolve, p99 | *provisional — set in ci-cd §10* |
| command → transaction | apply + inverse + anchor transform, p99 | *provisional* |
| transaction → render | render-tree build + cell diff, p99 | *provisional* |
| **input → render (end-to-end)** | **p99** | **see ci-cd §10 (target < 16 ms)** |

**The end-to-end number is measured, not summed** (`apps/tui/benches/sched_latency.rs`, RFC-0038, #2204): the
bench-profile `ruse` on a PTY of 50x200 and 100x400 cells, idle and with 1 or 3 `:terminal` windows flooding
with `yes` (shown, or `_hidden`: no window shows them, #2270), types one key at a time into an editing window
and stamps the key's write and the arrival of the first output after which the screen (parsed by ruse's own VT
grid) shows it. Each case prints its p50/p99/max in criterion's line shape, so `ruse bench` reads the p99 and
`ruse bench --check` compares it to `spec/perf-baseline.yaml`. It is a **recorded baseline with the nightly trend + warn**, not a hard PR gate:
the numbers are machine-relative and D-019 gates only on a fixed machine (§3.4), which does not exist yet; a
p99 past 16 ms prints a warning line.

### 3.3 What to measure (the benchmark set)

Covers the ci-cd §10 set — cold startup, empty-buffer latency, 10 MB file open, insert latency, scroll frame
time, plugin activation, remote round-trip, memory after 100 files — with these methodology rules:

- **Cold vs warm start** — measure both; report separately (guards PERFS-1: judging speed by startup alone,
  and PERFS-2: hiding cost in lazy loading — so measure **first-use latency**, not just startup).
- **Benchmark with a REAL plugin set, not an empty editor.** The Neovim failure mode is "fast empty, slow
  once plugins accumulate" ([ci-cd-and-release.md §10](ci-cd-and-release.md)). A representative plugin set
  (the plugin-compat fixtures, §1.4) is loaded for the gating benchmarks. An empty-editor number is a
  best-case reference, not the gate.
- **Memory: peak vs steady-state** — report both. Peak catches allocation spikes; steady-state catches leaks
  (memory after 100 files opened/closed should return near baseline).
- **Large-file + 10 MB open** — Rope/render performance is measured on large fixtures, never only small ones
  (guards PERFS-5, TEXT-7, PERF-4).
- **Allocation / allocation-count regression** — track allocation *count* and bytes, not just wall time; an
  allocation-count jump is an early regression signal even when latency looks flat.
- **Startup regression** — a dedicated benchmark (guards TEST-18); gated per ci-cd §10 (`startup p95 >
  baseline + N%`).

### 3.4 The fixed baseline machine

Benchmarks are noisy, so the **gate runs on a fixed baseline machine**, and the split matches
[ci-cd-and-release.md §10](ci-cd-and-release.md):

- **PR = trend comparison + warning** (hosted runners are too noisy to gate).
- **main / nightly = gate on the fixed baseline machine.**
- The baseline is **never updated from a developer's personal machine** (guards OPS-5). A baseline change is
  a reviewed commit with its own justification.

### 3.5 Keep observability under optimization

Optimization must not delete error context, IDs, or debug surfaces to win a benchmark (guards PERFS-4,
PERFS-6). Debug builds and release builds both retain enough context for incident analysis; the
transformation pipeline stays dumpable (§3.2).

---

## 4. Test hygiene rules

- **No sleep-based flaky fixes.** A flaky async test is fixed by making the wait deterministic (await the
  event / advance a controlled clock / drive the scheduler), never by adding or raising `sleep()` (guards
  TEST-20, DET-4, OPS-1). Retry-only is also banned as a "fix."
- **Assert on codes and IDs, not sentences** — error codes, command IDs, revisions, status enum states
  ([stability-and-observability.md §2.1,§11.1](../design/stability-and-observability.md)).
- **Quarantine carries an expiry + owner** ([ci-cd-and-release.md §13](ci-cd-and-release.md)); a muted test
  is a tracked debt, not a silent skip. The list is machine-checked; see "Test quarantine" below.
- **Integer overflow is a bug in every profile.** Release builds wrap silently (no `overflow-checks`), so
  arithmetic on user-sized inputs (counts, columns, offsets) saturates or checks explicitly rather than
  relying on the debug-only panic; the suite also runs under `--release` on Rust PRs, `main` and weekly (`rust-release`,
  [ci-cd-and-release.md §1](ci-cd-and-release.md), #899).
- **A test that needs a debug-only hook is guarded for the release profile** (#2391). A hook is what a
  release build reads as nothing: a `RUSE_DEBUG_*` environment variable (read under
  `#[cfg(debug_assertions)]`) or `ruse_core::pos::scan_meter`. A test that uses one, directly or through a
  helper, carries `#[cfg_attr(not(debug_assertions), ignore = "<the hook> exists only in debug builds")]`
  (`rust-release` lists it as ignored, with why) or a `cfg(debug_assertions)` on it or its module; a body
  that returns early in release (`if !cfg!(debug_assertions) { return; }`) passes silently and is refused.
  Gate: `apps/tui/tests/guards/debug_hooks.rs` scans the test code of `apps/tui` and `crates/core`; its
  allow-list names the tests that use a hook only to make a debug run stricter and hold without it, with
  why.
- **Golden/protocol payloads are frozen once published** — a changed byte is a signal, reviewed as a
  breaking change, not silently re-recorded.
- **A test leaves nothing behind** (#2023, #2311, #2552, #2553). One owner: `apps/tui/tests/support/hygiene/mod.rs`,
  shared by the unit tests (`crate::TestDir`), the integration tests and the benches.
  - Its `proc_probe` (`tests/support/hygiene/proc_probe.rs`, #2807) is the one definition of `HANG_GUARD`,
    `wait_until`, `thread_cpu`, `threads(pid)`, `gone_now`/`gone_within` and `assert_shutdown_then_exit`:
    `crate::…` in unit tests, `support::…` or `hygiene::proc_probe::…` elsewhere. A pid is gone only when
    `kill(pid, 0)` fails with `ESRCH`; `EPERM` is a live process.
  - Every scratch directory is a `TestDir` (or a `TestFile`, one file in its own). It is fresh (made with
    `create_dir`, so a leftover of an earlier run with the same pid is never reused), short
    (`/tmp/ruse-{tag}-{pid}-{n}` on Unix, so a socket in it fits `sun_path` and its width is the same in
    every environment), and removed on drop, also when a test left it read-only. Where `/tmp` is not a
    writable dir it falls back to the OS temp dir; `RUSE_TEST_TMP` names another base (a host whose `/tmp` is
    noexec). Any base must keep the path within 80 bytes, which `TestDir::new` asserts.
  - A dir a killed run left (its drop never ran) is swept by the next run's first `TestDir::new`
    (`sweep_stale`): only a dir of a `TestDir`'s name, not a link, owned by this user, whose pid is not this
    process's and names no process (`ESRCH`). The product's `'shelltemp'` dir (`ruse-shell-…`) is never
    taken for one.
  - Every child a test starts ends when its test process ends, however it ends (SIGKILL, a step timeout, a
    fail-fast abort), by one mechanism: it watches its parent and the test. A script on a PTY dies with the
    hangup a dead test's PTY gives it. A script on pipes gets no hangup: one that would wait past its test
    (a long `sleep`, a poll for a file or a log line, a script that ignores SIGHUP) waits with
    `UNTIL_ORPHANED` or checks `ALIVE` in its poll. Both watch `$PPID` and the test named by `RUSE_TEST_PID`,
    which the PTY harness sets on the editor, so a grandchild (a language server, a `:!` shell) ends with the
    test even when the process between them lingers. The Python scripted server watches the same two
    (`watch_test`). A copy of the test binary a test re-runs is spawned directly (so a `pre_exec`'s signal
    dispositions survive: a shell that execs it may reset them, as dash does SIGCHLD) and then tethered
    (`spawn_tethered`, `output_tethered`): a detached shell watcher SIGKILLs it when the test is gone.
  - Every `sh`-scripted fake language server is built by `FakeServer` (`apps/tui/tests/support/fake_lsp.rs`;
    `crate::FakeServer` in unit tests): it answers a request only after it read it (`after`, then
    `reply`, which refuses to come first), runs the same under dash (a background reader dups stdin first;
    the script never ends in its reader), and waits only with a lifeline.
  - Check: `apps/tui/tests/guards/children_end.rs` SIGKILLs a test copy running one child of each kind and
    asserts that every one is gone and its dir is swept.
  - Gate: `apps/tui/tests/guards/scratch_dirs.rs` scans every `.rs` file in the repository. It fails a
    hand-built temp base (`temp_dir`, `CARGO_TARGET_TMPDIR`, `"TMPDIR"`, `"TMP"`, `"TEMP"`, `"/tmp…"`,
    `"/private/tmp…"`, `"/var/tmp…"`) outside its allow-list. It also fails a script that ignores SIGHUP
    (`trap '' … HUP`, by name or number, or `nohup`), loops forever (`while :`, `while true`,
    `until false`), polls (a loop that sleeps) or sleeps 10 s or more without `UNTIL_ORPHANED`, `ALIVE` or a
    `kill -0`, outside the PTY-hosted files it names with their counts. And it fails an `sh` frame
    (`printf` and `Content-Length` in one string) outside `fake_lsp.rs`, but for its named exceptions. Python
    tools use the standard `tempfile` module, which is fresh by construction; each use removes what it made.

### Test quarantine — `tests/quarantine.yaml` (#1320)

Every `#[ignore]`d Rust test is a quarantine entry. `python3 tools/ruse.py gov quarantine` (run by `gov check`,
so by `verify` and CI) enforces it:

| Rule | Fails when |
|---|---|
| Listed | An `#[ignore]` under `crates/` or `apps/` has no entry. Entries are keyed `<repo-relative file>::<fn name>`. |
| Cited | The attribute is a bare `#[ignore]`, or its `#[ignore = "..."]` reason does not cite the entry's issue as `#<n>`. |
| Live | An entry names no `#[ignore]`d test. Removing the `#[ignore]` means removing the entry. |
| Complete | An entry lacks `test`, `reason`, `issue` (an issue number), `owner` or `expires` (`YYYY-MM-DD`). |
| Expiring | `expires` is before today. It warns within 14 days of the date. |

- **Issue.** It names the open issue that ends the quarantine: fix the test, replace it, or give it a CI job.
  The checker does not ask GitHub whether the issue is open, so the check stays offline and deterministic. When
  that issue closes, the entry and the `#[ignore]` go with it.
- **Owner.** `maintainer` until the project has more than one. The owner renews or removes the entry.
- **Renewal.** At expiry, fix the test, or move `expires` forward in a PR that says why the test is still
  ignored. A renewal is a reviewed change, never a silent bump.
- **Scope.** Manual probes (timing printouts, tests that need rust-analyzer or an SSH host) are quarantined
  too. "Not run in CI" is the debt being tracked, whatever the reason.
- Format: `#[ignore = "<why>; quarantined in tests/quarantine.yaml (#<issue>)"]`.

---

## 5. What "Proven" requires

The development model ([development-model.md](development-model.md)) treats support/readiness as an
**evidence-based state** — "support is a **test result**, not a doc claim"
([ci-cd-and-release.md §9](ci-cd-and-release.md)). The Definition of Done requires *"Tests pass: differential
parity + property + unit"* plus a resolving `trace` and an adversarial review. This section maps **feature
type → the test kind that is its evidence**. A feature reaches "Proven" only when the mapped evidence exists
under `trace.verify` and passes.

| Feature type | Primary evidence (must exist to be Proven) | Supporting |
| --- | --- | --- |
| Editing core (Document/Transaction/Anchor/Undo) | **Property** — undo round-trip, anchor invariants, transaction atomicity, serialization round-trip | Unit |
| Input profile behavior (Vim/Emacs/Native) | **Differential parity** fixtures asserting text+cursor+mode+registers/kill-ring+selection+undo+error-timing | Oracle diff (Vim/Emacs), unit |
| Command/palette | **Unit** (registry, resolution) + **integration** (context filtering) | Parity where key-driven |
| Rendering / frontend | **TUI golden** (cell grid, per profile, wide/emoji/combining/resize) | Unit render-diff, property |
| Persistence / recovery | **Fault-injection** (truncated journal, disk full, crash) | Unit save-atomic |
| Terminal / platform | **Platform matrix** (PTY/ConPTY/tmux/WSL/SSH) + capability-ledger unit | Golden |
| Plugin / ecosystem | **Plugin-compat** (old-SDK WASM) + **protocol fixtures** | Integration isolation |
| Remote | **Remote scenarios** (connect/resume/disconnect) — a fault-injection family | Protocol fixtures |
| Anything with no explicit test yet | **Oracle-based differential testing** against a pinned stock editor (§1.3) where a stock analogue exists | — |

Two rules the model insists on:

1. **No sleep-based flaky fixes** count as evidence — a "passing" test stabilized with `sleep()` is not
   proof (§4; DET-4).
2. **A real command-sequence replay corpus** (§1.10, `tests/replay/`) is required evidence for the editing
   core, and fuzz counterexamples become permanent replay fixtures — proof is a reproducible replay, not a
   patched symptom (guards TEST-21, DET-1/2).

Where a feature claims stock-editor parity but has no hand-authored fixture, **oracle-based differential
testing is the evidence** (§1.3) — but only for behavior that genuinely mirrors the stock tool; ruse-specific
behavior always keeps an explicit `expected` (guards SPEC-6, PAR-6).

---

## Open questions

1. **Oracle availability.** Versions are pinned in [spec/parity/upstreams.yaml](../../spec/parity/upstreams.yaml).
   How are the oracles provided in CI, and how do we handle oracle behavior that is itself a bug we intentionally diverge from?
   (A per-fixture `oracle.compare` allowlist is the current escape hatch — is that enough?)
2. **`spec-validate` `trace.verify` resolution.** Decided (#886): it hard-fails a dangling `verify` or
   `contract` path of any `status: done` feature, whatever its stage; `planned` paths are not checked. (§2.)
3. **Golden snapshot format & churn.** Cell-grid text vs a structured (grapheme,width,style) record — which
   minimizes noisy diffs while still catching width/combining bugs? How are intentional golden updates
   reviewed so they aren't rubber-stamped (guards TERMOUT-2)?
4. **Baseline machine identity.** What is the physical/virtual gating machine, who owns it, and what is the
   promotion procedure for a new baseline number into ci-cd §10?
5. **Per-stage budget numbers.** The §3.2 per-stage split is provisional — what are the actual input→command,
   command→transaction, transaction→render p99 budgets, and do they belong in ci-cd §10 or a shared budget
   table referenced by both?
6. **Old-SDK artifact reproducibility.** Are plugin-compat WASM fixtures committed as opaque binaries, or
   rebuilt from a pinned SDK tag in CI? Trade-off: repo weight/LFS vs build-time reproducibility.
7. **Corpus storage.** The dogfood + large-file + replay corpora can grow large; do they live in-repo, in
   Git LFS, or a separate corpus repo (per [render-and-frontends.md §7](../design/render-and-frontends.md)
   "keep large corpora in a separate repo or Git LFS")?
8. **Cross-frontend golden parity (F-019).** When a GUI backend arrives, is the Render Tree the shared
   golden (assert both TUI and GUI lower the *same* IR identically), or does each frontend keep its own
   snapshot? (`unit/render-ir-shared` implies the former.)
