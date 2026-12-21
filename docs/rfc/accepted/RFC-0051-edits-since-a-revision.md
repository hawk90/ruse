---
doc: rfc
project: ruse
title: "RFC-0051: The edits since a revision, kept by the document"
summary: >
  A diagnostics publish whose conversion comes back `Behind` is carried to the current text through one span:
  the common prefix and suffix of the two texts (#2355). With edits far apart made during one conversion, a
  diagnostic between them is mapped again by its published position and can land a line off. Probes show this
  in three scenarios, and nvim 0.13.0 moves each extmark through each edit. This RFC proposes that each
  Document keep a bounded ring of the edit lists it applied, one per revision bump, and answer
  `edits_since(revision)`. The diagnostics carry keeps the span for what lies outside it and replays the edits
  for what lies inside. Past the bound, the span is used, as today. Records D-094 (decided 2026-12-21:
  accepted by the maintainer for v0.2.16, Q1-Q7 as recommended).
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/lsp.md
  - ../../design/anchor-store.md
  - ../../design/query-and-snapshot.md
  - ../../invariants/reference-invariants.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../accepted/RFC-0007-transaction-engine.md
  - ../accepted/RFC-0023-per-transaction-journal.md
  - ../accepted/RFC-0039-query-layer-and-snapshots.md
  - ../accepted/RFC-0042-buffer-storage.md
  - ../accepted/RFC-0044-incremental-didchange.md
---

# RFC-0051: The edits since a revision, kept by the document

- **Status:** accepted 2026-12-21 by the maintainer for v0.2.16, Q1-Q7 decided as recommended (revision 4,
  after independent review rounds 1-3: NOT READY with 12, then 5 findings, then READY with 3 low findings
  folded in; see [Changes since review](#changes-since-review) and [Decisions](#open-questions))
- **Author(s):** author agent for #2428 (Claude Opus 5.5), for the maintainer
- **Created:** 2026-12-19
- **Decision link:** [D-094](../../../spec/DECISIONS.md) (decided)
- **Issue:** #2428 (milestone v0.2.16). Found while fixing #2355 (PR #2431, v0.2.15).
- **Kind:** a fix of a recorded deviation. It needs a new core API, which is a document/transaction boundary
  change, so this RFC and its record come first (AGENTS.md § Change rules).
- **Baseline:** written at `dcadf40a`, rebased onto `949bd684` (#2418 merged). File:line citations were
  rechecked at `949bd684`: of the cited files only `deferred.rs` moved (cited at its new lines).

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

## Summary

`Converted::carry` (`apps/tui/src/lsp/protocol.rs:284`) carries a set that was mapped against the text its
publish was read at (revision R) to the text as it now stands (revision N). It reads the change between the
two texts as one span: their common prefix and suffix (`sync::raw_span`, `apps/tui/src/lsp/sync.rs:266`).
The core keeps no list of the edits between R and N, so the span is all the carry can see. A diagnostic
outside the span is carried exactly. A diagnostic with an end strictly inside it is mapped again from its
published LSP range against the text at N. When the span holds two edits far apart, that position names
different text.

This RFC proposes the following:

1. **The core.** Each `Document` keeps a bounded ring of the edit lists it applied, one entry per revision
   bump, and answers `edits_since(base) -> Option<EditsSince>`. `None` means the revisions since `base` are
   not all kept. The revision and the ring move together in one private type, `RevisionLog`, whose
   `advance` is the only way the revision moves: the choke point, at rung C on D-091's ladder (private
   fields plus a source-scan gate on where a log is made).
2. **The first consumer: the diagnostics carry.** A diagnostic outside the span is carried through the
   span, exactly as today. A diagnostic inside the span is carried through each kept edit list with the
   anchor store's rule (start `Bias::After`, end `Bias::Before`, a point over its character). When
   `edits_since` answers `None`, the span path of today runs unchanged. The edits are always read together
   with the carry's target snapshot.

The ring records about 62 ns per transaction, which is 0.01-0.6% of an apply, measured. It holds at most
256 entries and 1 MiB of edit payload per document. It adds no mutation path, does not depend on View, and
is never persisted. Revision 4 answers independent review rounds 1-3 (12, 5 and 3 findings, the last READY; see
[Changes since review](#changes-since-review)); Q1-Q7 are open.

## Motivation / Problem

### The premise, probed

**ruse (`origin/main` at `dcadf40a`).** An ad hoc unit test (not committed) was put in the `ruse-tui` crate,
because `lsp` is `pub(crate)`. The text is `aa\nbb\ncc\ndd\nee\n`. A publish names lines 0, 2 and 4, each
`(l,0)-(l,2)`, and is converted against that text with `Converted::from_value`. Edits are then applied to
the `Document` through transactions, and the result is carried with `Converted::carry(from, to)`. It is
compared with a replay of each transaction's `EditList` through `ruse_core::anchor::map_byte` (start
`Bias::After`, end `Bias::Before`), which is the anchor store's per-edit rule.

| Scenario | Text after | Span carry (today) | Per-edit replay |
| --- | --- | --- | --- |
| P1. One transaction, two edits: `//\n` typed above `bb`, `X` at the start of `ee` | `aa //bb cc dd Xee` | L0 `aa`, **L2 `bb`**, L4 `ee` | L0 `aa`, L2 `cc`, L4 `ee` |
| P2. Two transactions: `//\n` at the top, then `X` at the start of `ee` | `// aa bb cc dd Xee` | **L0 `//`**, **L2 `bb`**, L4 `ee` | L0 `aa`, L2 `cc`, L4 `ee` |
| P3. Two transactions: line `aa` deleted, then `X` at the start of `ee` | `bb cc dd Xee` | **L0 `bb`**, **L2 `dd`**, L4 `ee` | L0 gone, L2 `cc`, L4 `ee` |
| P4. `dd` on `aa`, then `u` | the original text | L0 `aa`, L2 `cc`, L4 `ee` | **L0 gone**, L2 `cc`, L4 `ee` |
| P5. `dd` on `cc`, `u`, then P2's two edits | `// aa bb cc dd Xee` | **L0 `//`**, **L2 `bb`**, L4 `ee` | L0 `aa`, **L2 gone**, L4 `ee` |

(Lines are shown separated by spaces. The cells show the text each diagnostic ends up covering. Bold marks a
result that differs from nvim.)

P2 also shows a case the issue did not name. A diagnostic at the very start of the first edit (L0, at byte
0, where `//\n` was typed) has its end inside the span, so it too is mapped again and lands on the new
line. The in-tree test `a_carry_follows_the_edit_and_falls_back_inside_it`
(`apps/tui/src/app/lsp_coordinator/diagnostics.rs:697`) already pins P1's fallback onto `bb` as the
accepted behaviour (its `c_fallback`). It is the committed repro, and the implementation PR changes its
expectation.

**nvim 0.13.0 (the pin, `~/.cache/ruse-dev/parity/nvim-v0.13.0`, installed with
`tools/parity/install_pin.py neovim --install`).** The probe is a headless `-l` script (see
[Appendix A](#appendix-a-the-nvim-probe)). It does the following:
- sets the same three diagnostics with `vim.diagnostic.set`, which plants `invalidate = true` extmarks in the
  namespace's `location_ns` (`vim/diagnostic/_store.lua:47-108`);
- applies the same edits;
- reads each extmark with `nvim_buf_get_extmark_by_id(..., {details = true})`, which is what
  `get_logical_pos` reads (`vim/diagnostic/_shared.lua:45-63`).

`vim.diagnostic.get` returns the cached positions, not the extmarks, so it is not the right reader.

| Scenario | nvim 0.13.0 extmarks |
| --- | --- |
| P1 (`vim.lsp.util.apply_text_edits`, one call) | L0 `(0,0)-(0,2)` `aa`, L2 `(3,0)-(3,2)` `cc`, L4 `(5,1)-(5,3)` `ee` |
| P2 (two `nvim_buf_set_text`) | L0 `(1,0)-(1,2)` `aa`, L2 `(3,0)-(3,2)` `cc`, L4 `(5,1)-(5,3)` `ee` |
| P3 | L0 `(0,0)-(0,0)` **invalid**, L2 `(1,0)-(1,2)` `cc`, L4 `(3,1)-(3,3)` `ee` |
| P4 (`normal! dd`, `undo`) | L0 `aa`, L2 `cc`, L4 `ee`, all valid: the undo restored L0's extmark |
| P5 | L0 `aa`, L2 `cc` (restored), L4 `ee` |

**Reading.**
- The per-edit replay matches nvim in P1-P3, on every diagnostic.
- The span carry is a line off in P1-P3 and P5 for each diagnostic whose end is inside the span. It also
  keeps a deleted diagnostic (P3's L0) on the line that took its place.
- In P4 the span carry matches nvim and the per-edit replay does not. nvim restores an invalidated extmark
  when the deletion is undone (the extmark undo), and the replay drops it. The anchor store also drops it:
  a stored set's anchors would drop L0 in P4 too. This is the "Undo" deviation already recorded in
  `docs/design/lsp.md` § Recorded deviations. A pure per-edit replay would therefore regress P4 against
  today's span. This is why the recommendation keeps the span for what lies outside it
  ([Recommendation](#recommendation)).
- P5 still differs after the recommendation: L2 is inside the span and its deletion was undone. That is the
  same recorded "Undo" deviation, now confined to a diagnostic whose text was deleted and then restored
  while its publish was converting.

**How often.** The edits must land during one conversion of one publish. A conversion takes milliseconds,
and up to a few drains when the pool is behind. The cases that hit it are a macro, a mapping, `:g` or `:s`
across the file, an LSP rename or format applied while a publish converts, and a paste plus a keystroke
elsewhere. The wrong position lasts until the server's next publish, which most servers send after the
`didChange` the edit causes. Servers that check only on save do not, so it lasts until the next save. The
severity is low; the defect is a wrong position, not lost data.

### Why the current choice exists

#2355 (PR #2431, v0.2.15) fixed a worse bug: every `Behind` set was mapped again by LSP position, so a
single line typed above moved every diagnostic. The fix needed nothing from the core. Two texts are enough
to find one span, and one span is exact for edits at one place, which is the common case: typing, or one
paste during a conversion of a few milliseconds. A list of the edits since a revision is a new core API, so
it needed an RFC (AGENTS.md: design-first for the document/transaction boundary). The fix therefore shipped
the span, recorded the deviation (`docs/design/lsp.md` § The text a publish is read against) and filed
#2428.

## Every consumer, with file:line

**Verdict key:**
- **First** is the consumer this RFC changes.
- **Later** is a natural reader, out of scope here, with the issue or re-evaluation that would add it.
- **No** means it already moves per edit, or reads no positions.

| # | Consumer | Where (at `dcadf40a`) | How it crosses edits today | Verdict |
| --- | --- | --- | --- | --- |
| C1 | LSP diagnostics, a conversion that comes back `Behind` | `apps/tui/src/app/lsp_coordinator/diagnostics.rs:411-436` (first `Behind` goes back to the pool as a carry; a carry `Behind` too runs `carry_here`, `:460`); `apps/tui/src/lsp/protocol.rs:174` (`carry_diag`), `:215` (`carry_pos`), `:284` (`carry`), `:302` (`carry_inner`), `:313` (`raw_span`); `apps/tui/src/lsp/sync.rs:266` | One span from the two texts; a diagnostic with an end inside it is mapped again by its LSP range | **First** |
| C2 | The pool's fallbacks: a refused or held carry | `diagnostics.rs` `retry_deferred` (`DiagInput::Carry(conv, from)`, finished by `carry_here`) | Same as C1 | **First** (same code path) |
| C3 | Stored diagnostics after they are stored | `apps/tui/src/app/lsp_coordinator/diag_store.rs:112-127` (`create_anchors_in(DIAGNOSTICS, …)`, start `Bias::After`) | Anchors in the document's store, swept per transaction (`crates/core/src/document.rs:582`, `AnchorStore::apply_change`, `crates/core/src/anchor.rs:575`) | No |
| C4 | Semantic tokens, inlay hints, code lens, document highlight | Not implemented: no `LspKind` for them (`apps/tui/src/app/lsp_coordinator/requests.rs:47-58`, an exhaustive match, so a new kind must declare its `Lag`) | none | **Later.** They would be `Lag::Rebase` (D-080), which no consumer uses today: `Verdict::Rebase` is declared (`crates/core/src/stamped.rs:81-111`) and matched nowhere outside it |
| C5 | Other LSP replies with positions: goto, format, rename, references, code action, resolve, executeCommand's `applyEdit` | `requests.rs:47-58` (`Lag::Exact`); `deferred.rs:246-262` (`admit_unversioned`) | Dropped when `Behind` (D-080) | **Later**, if a kind moves to `Rebase` (its own decision) |
| C6 | Hover | `requests.rs:49` (`Lag::Show`) | Applied as is; no positions | No |
| C7 | Marks, jumplist, change list, Visual marks (View state) | `Tracked` carried by `Document::apply_tracked` (`document.rs:464`) and `track_change` (`:497`); Views at rest by `pin_tracked` (`:476`) | Per transaction, synchronously, through `LineMap` (`anchor.rs:865`) | No |
| C8 | Anchors (manual folds, diagnostics, every namespace) | `document.rs:582` (fresh change), `:1201` (`reapply`: undo, redo, `g-`, `g+`); folds `apps/tui/src/folds/anchored.rs:1-20` | Per transaction, `O(A + E)` sweep (INV-ANCHOR) | No |
| C9 | The core's own line-start carry | `document.rs:110` (`line_starts_before`), `:283` (`carry_line_starts`), `:1260` (`MAX_CARRIED = 32`) | Already clones each `EditList` since the last line-start build, up to 32 | **Later** (Q5): it could read the ring and drop its own clone |
| C10 | Incremental `didChange` | `apps/tui/src/app/lsp_coordinator/doc_sync.rs:353` (`sync::span(old, new)`) | One span between the last-sent text and the new one (RFC-0044, D-085) | **Later**. The server receives the right text either way; per-edit `contentChanges` (nvim's `on_bytes` path) would only narrow the ranges. That is RFC-0044's decision to reopen, not this one |
| C11 | Tree-sitter incremental reparse | `apps/tui/src/highlight/cache.rs:294-320` (`input_edit`: common prefix and suffix) | One `InputEdit` per reparse | **Later**. One coarse edit is correct for tree-sitter and costs only reuse. Per-edit `InputEdit`s need each edit's inserted text, which the ring keeps |
| C12 | Recovery journal (RJ01) | `apps/tui/src/persist/journal/writer.rs:206-212` (`record_changes`, `drain_changes`); `crates/core/src/change_log.rs:116` (`ChangeLog`, cap 4096 entries / 8 MiB, `:77`) | Its own log: forward and inverse lists and the undo-tree move, recorded only for journaled buffers, **drained** (emptied) after each command; overflow means `Checkpoint` | No (it has its own log). **Later**, option E: it could become a reader of the ring by its own cursor (D-064 territory) |
| C13 | Change metadata (the diagnostic log) | `crates/core/src/cause.rs:63` (`ChangeMeta`), `document.rs:1116` (`note_change`); drained at `apps/tui/src/app/session/chain.rs:72` | Metadata only (cause, revisions, origin), no edits | No |
| C14 | Remote agent protocol | `apps/tui/src/remote/agent.rs:50-60`: `initialize`, `fs/readFile`, `fs/writeFile`, `fs/stat`, `fs/list` | No document state crosses the wire | No. A reconnect delta (MULTI-006, partial: contract only, not implemented) would need edits since a point across the wire. The ring is process-local, bounded and session-scoped (revisions are session-scoped, D-081), so it is not that log; what a wire carries is RFC-0006's contract to decide |
| C15 | Plugin API | Deferred (D-039, SCOPE-003: no SDK); RFC-0003 (`docs/rfc/accepted/RFC-0003-plugin-api.md:117`): plugins see handles, snapshots and events, never core types (INV-PLUGIN-NO-CORE) | none | **Later**. A change event like nvim's `nvim_buf_attach` `on_bytes` would read the ring; the API itself stays internal |
| C16 | Persisted state (session, undo file) | Not persisted: revisions are session-scoped (D-081) | none | No. The ring is memory only |

So there is one consumer now (C1 and C2, one code path). There are five plausible later readers (C4, C5,
C9, C10, C11), plus two that belong to other decisions (C12 to D-064, C14 to RFC-0006).

## What the core stores today

These are the facts each option rests on, read at `dcadf40a`.

- **Revision bumps.** A `Document`'s revision moves at exactly four sites (`revision.next()`):
  - `replacing` (`document.rs:164`): a new `Document` with a fresh anchor store; `:e!` and the terminal
    snapshot;
  - the empty-transaction path of `apply_inner` (`:533`);
  - the committed path of `apply_inner` (`:574`), after `keep_final_newline` (`:555`), so the list applied
    may be longer than the one given;
  - `reapply` (`:1199`), one bump per list re-applied. Its callers are `replay` (`:810`: `u`, `C-r`, `g-`,
    `g+`, and `:earlier`/`:later`, which are N `g-`/`g+` steps, `apps/tui/src/app/session/ex_line.rs:987`)
    and `retract_tracked` (`:724`, `:736`), which takes back a line a command made and left unchanged
    (`crates/core/src/editor/mod.rs:479`).

  Both profiles reach these the same way. The Emacs `undo` is `Command::Undo`
  (`apps/tui/src/input/emacs.rs:586`), the same `Document::undo`. `U` is a fresh transaction. `reload_tracked`
  and `reread_undoable` go through `apply_tracked`.

  `revision` is a private field of `Document`, so these four sites are the only writers, but nothing ties a
  write of `revision` to any other per-change work: each site bumps it by hand.
- **`:e!` under `'undoreload'`** (`reread_undoable`, `document.rs:975-1000`). It applies the re-read as one
  transaction through `apply_tracked`, then **retires every anchor** (`anchors.successor()`, `:996-997`;
  D-081: no anchor outlives a re-read). A stored diagnostics set then finds its anchors gone and is converted
  again from its published positions (`diag_store.rs:146-162`).
- **The undo tree** (`crates/core/src/undo.rs:100-120`). Each node holds its `forward` and `inverse`
  `EditList` and the `result_revision` of the apply that made it. It does not record:
  - the revisions of navigations: an undo makes a new revision and points `current` at an old node;
  - empty transactions;
  - which revision a node was current at.

  It is bounded by `'undolevels'` + 1 groups and 256 MiB (`UndoLimits`, `:34-82`), trimmed oldest-first
  (`:431`). Under `'undolevels'` -1 it keeps nothing.
- **The journal's `ChangeLog`** (`change_log.rs:116`). It records one `ChangeEntry` per revision bump, with
  forward, inverse, origin, kind and cause. It records only after `record_changes(true)`, and only the
  journal turns that on (`writer.rs:210`). It is drained (emptied) after each command, and past its cap it
  drops everything and answers `Checkpoint`.
- **`line_starts_before`** (`document.rs:110`). The edit lists since the last line-start build, cloned, up
  to 32, used to carry the line starts instead of rescanning (RFC-0042 R1).

## Decision criteria (fixed before the options)

1. **Exactness inside the span.** A diagnostic inside the span is carried to where an anchor planted at R
   would be at N, which is nvim's extmark position for P1-P3. Outside the span the carry stays today's
   text-equality rule (see [Remaining deviations](#remaining-deviations)).
2. **No regression.** Every diagnostic that today's span carries exactly is carried to the same place
   (P4 included).
3. **Bounded.** Memory and time per document have a fixed ceiling, and passing it degrades to today's
   behaviour, never to an error (INV-FAIL-BOUNDED).
4. **Boundaries.** Document does not depend on View. All mutation still goes through transactions. The new
   state is recorded at one choke point inside `Document`, never by a caller, with a rung on D-091's ladder
   (RFC-0049).
5. **Cheap on the hot path.** The per-transaction cost is negligible against an apply, measured.
6. **One mechanism other readers can use** (C4, C9-C11), rather than a diagnostics-only fix.

## Options

### Measurements

All measurements use a release build on the author's machine (Apple silicon, load average 3.3-4.6),
2026-12-19. They come from an ad hoc test in `crates/core/tests` (not committed) and are PROVISIONAL, as
#2346's numbers are. The text is 40-byte lines.

| Measurement | Result |
| --- | --- |
| `Document::apply` of one typed byte, 108 KB / 1.4 MB / 14.5 MB text | 10.7 us / 29.8 us / 439 us (the flat text is copied per apply) |
| One ring record: clone a one-byte `EditList`, `Arc::new`, push and pop a 256-entry `VecDeque` | 61-68 ns: **0.57% / 0.23% / 0.014%** of those applies |
| `size_of`: `Edit` / `EditList` / `Arc<EditList>` | 40 / 24 / 8 bytes. A one-byte entry is about 100 bytes on the heap (Arc header 16, list 24, one `Edit` 40, its 1-byte `ins` allocation, the ring slot 16) |
| `map_byte` of D positions through K one-edit lists (option A's carry) | 100 x 16: 5 us; 10k x 16: 403 us; 10k x 256: 6.6 ms; 100k x 256: 58 ms. That is **2.3-3.1 ns per position per list** |
| Option C: plant 2 anchors per diagnostic, then one typed byte on 14.5 MB | 1k: 25 us; 10k: 87 us; 100k: 1.41 ms to plant. The apply is 399-411 us with them against 404-407 us without, within noise |
| Today's span diff, from `docs/design/lsp.md` (`carry/16_diags_on_16mib`) | 0.65 ms for 16 MiB, ~0.04 ns per byte |

### A. A bounded ring of change sets in core, per document, keyed by revision (recommended)

`Document` gains a ring of `Arc<EditList>`, one entry per revision bump, pushed by the one function that
moves the revision (`RevisionLog::advance`, see the Recommendation), which the bump sites in `apply_inner`
and `reapply` call. The ring is cleared by `replacing`, which makes a
new `Document`. Revisions are contiguous within one `Document`, so the entry for `base` is found by
subtraction in O(1). `edits_since(base)` clones K `Arc`s, oldest first.

- **Memory.** At most 256 entries and 1 MiB of payload. Payload is `EditList::payload_bytes`
  (`crates/core/src/edit.rs:205-213`), the cost model of the undo bound and the change log: per edit,
  `size_of::<Edit>()` (40 bytes) plus its inserted bytes. That is about 26 KiB of overhead plus at most
  1 MiB per edited document. It is small against the undo tree's default 256 MiB, which holds the same
  lists.
- **What the cap gives up.** Because each edit counts 40 bytes, a list of more than about 26,000 edits is over
  1 MiB alone: a `:%s` with more than ~26k matches clears the ring, and a carry across it falls back to the
  span, where nearly every diagnostic is inside. That is today's behaviour for that case, no worse. The size
  is checked (`payload_bytes`, `O(E)` with no copy) **before** the list is cloned, so an over-cap list costs
  no `O(payload)` clone.
- **Time.**
  - Per transaction: 61-68 ns.
  - Per lookup: K `Arc` clones.
  - Per carry: 2.3-3.1 ns per position per list, and only for positions inside the span (see the
    Recommendation).
  - On the loop, the carry is charged to the drain's existing budget (`LOOP_REMAP_BYTES`) at
    `POSITION_COST` per position per list. A set over the budget goes to the pool, as today.
- **Bound exceeded.**
  - The oldest entries leave first, so `edits_since(base)` for a `base` older than the oldest kept answers
    `None`.
  - A single list over the byte cap clears the ring, so no answer spans it.
  - The caller then runs today's span carry.

  A paste over 1 MiB is one edit at one place, which the span carries exactly anyway.
- **Undo, redo and the redo branch.** The ring is chronological, not a tree. An undo is the edit list
  `reapply` applied, recorded like any other, so `u`, `C-r`, `g-`, `g+`, `:earlier`, `:later` and
  `retract_tracked` need no special case. Which branch
  `C-r` would take, and a trim of the undo tree, do not matter to it. `'undolevels'` -1 does not empty it.
  The one undo-specific behaviour is nvim's extmark restore on undo (P4, P5), which no position replay can
  give. Keeping the span outside it handles P4 (see the Recommendation).
- **Both profiles.** One code path: both profiles' edits and undos reach the same `advance`.
- **Fits the criteria.** 1 (P1-P3 exact), 2 (with the span kept outside), 3, 4, 5 and 6 (the lists keep
  their inserted text, so C10 and C11 could use them later).

### B. Walk the undo tree or transaction log that exists

The undo nodes hold the same lists, so no new storage would be needed. But the tree cannot answer "since
revision R":
- a navigation's revision is not recorded;
- an empty transaction is not a node;
- a node's `result_revision` is only the revision of its first apply.

To answer, the tree would need a log of (revision, node, direction) per bump, which is option A with the
payload held elsewhere. The tree is also bounded by a user option (`'undolevels'` 0 keeps one level, -1
none), so the answer would depend on undo settings. Reading the tree from the LSP layer would also widen
`UndoHistory`'s public surface for a non-undo purpose.

The journal's `ChangeLog` is the one existing log keyed by revision, but it does not fit either:
- it records only when the journal turned it on;
- it is drained (emptied) per command by its one reader;
- it holds inverses the carry does not need.

Making it a multi-reader log is option E.

- **Memory.** None new (the undo tree), or the change log's 2x payload.
- **Time.** A path search per lookup.
- **Bound.** `'undolevels'`.
- **Fails.** Criterion 3, because the bound depends on the user's undo settings, and criterion 4's spirit,
  because it would be a second reader of undo internals.

**Rejected.**

### C. Per-consumer anchors planted at send time, moved with every transaction

This is the extmark model. Anchors cost almost nothing to keep (the sweep is `O(log^2 A)` plus the anchors
touched: the measured apply did not move with 200k anchors). But an anchor can only be planted at the
*current* revision, at a known byte, and the problem is getting the bytes at the right time:
- **Diagnostics are unsolicited.** There is no send time. Their bytes are known only after the pool decodes
  and maps the publish against R (#2246 moved that off the loop: 7 ms for 10k diagnostics). By then the
  document is at N, and an anchor planted at N for a byte of R is the bug itself.
- **Plant at read time instead.** The loop would have to decode the publish when it reads it. That is the
  pre-#2246 inline conversion, a latency regression RFC-0038 rejected. nvim does exactly this, converting
  in the handler on the main thread.
- **For a request** (C4: inlay hints for the visible range), the reply's positions are unknown at send time.
  Planting one line anchor per line of the requested range would locate lines, but not a character inside a
  line that an edit changed. For a whole-document request it means one anchor per line of the file, at every
  request.

- **Memory.** 2 anchors per position (~48 bytes each in the store).
- **Time.** 1.41 ms to plant 200k.
- **Bound.** None needed.
- **Fails.** Criterion 1 for diagnostics, unless #2246 is reverted.

**Rejected** for this problem. It remains how a *stored* result follows later edits (C3, C8).

### D. Leave it, or refine the span

D0 is to leave it as is: the deviation stays recorded, and the next publish heals it. D1 is a multi-hunk diff
inside the span: a line diff of the two texts between the span's ends, mapping each diagnostic through the
hunk it falls in.
- **D1 is not exact.** A diff finds *a* shortest edit script, not *the* edits made. With repeated lines (a
  typed line equal to its neighbour, a blank line), the hunk boundaries and so the bias at them can differ
  from nvim's.
- **D1 costs reading the whole span**, which with edits at the top and bottom of a file is the whole file,
  plus `O((N+M) D)` diff work. The span carry today reads only the bytes up to the first difference from
  each end.
- **D1 needs a diff** (an own implementation, or a crate under D-034).

- **Memory.** None (D0, D1).
- **Time.** D1 is `O(text)` per carry.
- **Bound.** None.
- **D0 fails criterion 1**, but only within one conversion and until the next publish. **D1 fails
  criterion 1** in the repeated-line cases.

**Not recommended**, but D0 is the honest alternative if the maintainer judges the severity too low for a new
core API (Q1).

### E. Generalise the journal's change log into a multi-reader log

One log would serve the journal (by draining up to a revision) and the carry (by reading since a revision),
and the journal's `Checkpoint` would become "`edits_since` answered `None`". It is attractive for keeping
one record of edits, but:
- it changes the journal's source, which is the persistence boundary of D-064 / RFC-0023;
- it would keep inverses and kinds for every document, not only journaled ones;
- the journal must never lose an entry between drains, which is a different bound from a carry's.

**Deferred.** Option A's ring is shaped so the journal could later read it by its own cursor. That would be
its own RFC.

### Summary table

| Option | Memory per document | Time | Past the bound | Undo/redo, redo branch | Profiles | Criteria met |
| --- | --- | --- | --- | --- | --- | --- |
| **A. Ring in core** | ≤ 256 entries, ≤ 1 MiB payload (~26 KiB + payload) | 62 ns per transaction; 2.3-3.1 ns per position per list, only inside the span | `None`, then today's span | Chronological; undo is one more list; branch and trim irrelevant. P4 kept by the span outside it | One path | 1-6 |
| B. Undo tree / log | none new (tree) | path search; needs a revision log anyway | `'undolevels'` decides | Tree has no navigation revisions | One path | fails 3, 4 |
| C. Anchors at send | 2 anchors per position | 1.4 ms per 100k planted | none | Store rule (no restore) | One path | fails 1 (diagnostics have no send time) |
| D0. Leave | 0 | 0 | n/a | n/a | n/a | fails 1 |
| D1. Multi-hunk diff | 0 | `O(text)` per carry | n/a | n/a | n/a | fails 1 (repeated lines) |
| E. Journal log, multi-reader | 2x payload, all documents | as A | as journal | as A | One path | 1-5; touches D-064 |

## Recommendation

**Option A, with the span kept for what lies outside it.**

### The core API (illustrative)

```rust
// A new core module (`revision_log`) and crates/core/src/document.rs. Names are proposals.

/// A document's revision and the edit lists that advanced it. The fields are private to this module,
/// and no constructor takes an arbitrary revision: a log starts at `Revision::ZERO` (`new`) or one past
/// another log (`successor`), and only `advance` moves it after that (the choke point; its rung is C,
/// see below). It derives neither `Clone` nor `Default`: a copy or a default would be a second way to
/// make a log.
pub(crate) struct RevisionLog {
    revision: Revision,
    /// The oldest base the ring can answer from: the start revision, or where it was last cleared.
    floor: Revision,
    lists: VecDeque<Arc<EditList>>,
    bytes: usize,
}

impl RevisionLog {
    /// A log at `Revision::ZERO` with nothing kept (`Document::new`).
    pub(crate) fn new() -> RevisionLog;
    /// An empty log one revision past this one, `floor` at its start (`Document::replacing`), as
    /// `AnchorStore::successor` is for the anchors. It consumes the old log, as `replacing` consumes
    /// `prev`, so no stale copy can step a revision backwards.
    pub(crate) fn successor(self) -> RevisionLog;
    pub(crate) fn revision(&self) -> Revision;
    /// Bump the revision by one and keep `applied` (the list as applied, empty for an empty
    /// transaction). The size is checked before the clone; past the cap the oldest lists leave,
    /// and a list over the byte cap alone clears the ring and sets `floor` to the new revision.
    pub(crate) fn advance(&mut self, applied: &EditList) -> Revision;
    /// Forget every kept list: `floor` becomes the current revision (a re-read, Q6).
    pub(crate) fn restart(&mut self);
    pub(crate) fn since(&self, base: Revision) -> Option<EditsSince>;
}

/// The edit lists a document applied after `base()`, oldest first, up to `result()`: applying them in
/// order to the text at `base()` gives the text at `result()`.
pub struct EditsSince {
    base: Revision,
    lists: Vec<Arc<EditList>>,
}

impl EditsSince {
    pub fn base(&self) -> Revision;
    pub fn result(&self) -> Revision;
    pub fn lists(&self) -> &[Arc<EditList>];
    /// Where a byte anchor at `o` (in the text at `base()`) is now, and whether some list deleted a span
    /// it lay strictly inside: the store's per-edit rule, `map_byte_inside`, list after list.
    pub fn map(&self, o: BytePos, bias: Bias) -> (BytePos, bool);
}

impl Document {
    /// `Some` when every revision bump since `base` is kept (empty at the current revision); `None` for
    /// a `base` below the floor or above the current revision.
    pub fn edits_since(&self, base: Revision) -> Option<EditsSince>;
}
```

The fixed rules:

- **One choke point, rung C (D-091, RFC-0049).** `Document`'s `revision: Revision` field becomes
  `log: RevisionLog`. The four bump sites of today become:
  - `apply_inner`'s empty path: `advance(&EditList::default())`, so the revisions stay contiguous;
  - `apply_inner`'s committed path: `advance(&txn.edits)` with the list *after* `keep_final_newline`;
  - `reapply`: `advance(edits)` (every `replay` step and `retract_tracked`);
  - `replacing`: `prev.log.successor()`, an empty log one past `prev`'s revision, `floor` at its start.

  Today `starting_at(id, initial, revision, anchors)` serves both `Document::new` and `replacing`
  (`document.rs:153-192`). It takes the log as a parameter instead: `Document::new` passes
  `RevisionLog::new()`, and `replacing` passes `prev.log.successor()`. So each log is made at one of those two
  public constructors, which are the scan's allowed sites.

  What the type gives, and what it does not:
  - `RevisionLog` derives neither `Clone` nor `Default`, and `successor` takes `self`, so no copy of an old
    log exists to step a revision backwards.
  - The fields are private to the `revision_log` module, so nothing in `Document` can assign
    `log.revision` or push without bumping: `advance` does both, and it bumps by `next()`. INV-TXN's "a
    successful apply strictly advances the revision", a `debug_assert!` at each site today
    (`document.rs:577`), becomes a property of `advance`.
  - No constructor takes an arbitrary `Revision` (`Revision(pub u64)` can be built anywhere, so a
    `new(at)` would let a revision move with no push, even backwards).
  - The type cannot stop `Document` from replacing its whole log: `self.log = RevisionLog::new()` inside
    `Document` compiles, resets the revision and keeps nothing. That hole is what the gate closes, so
    the invariant's rung is **C**, not T.

  **The gate** is a source-scan test in `crates/core/tests`, modelled on `no_usize_coords.rs` and its shared
  `source_scan` module (blanking literals and test spans). Over `crates/core/src`, outside the allowed sites,
  it fails on:
  - any `RevisionLog::new(`;
  - any `log.successor(` (not a bare `.successor(`, which would also match `anchors.successor()` at
    `document.rs:996` and in `replacing`);
  - any assignment to a `log` field, and any explicit `&mut <expr>.log` (which covers
    `std::mem::swap(&mut a.log, &mut b.log)` and `mem::replace`);
  - a `Clone` or `Default` on `RevisionLog`: a `derive` naming either, or an `impl` of either for it.

  The allowed sites are `RevisionLog::new()` in `Document::new` and `prev.log.successor()` in
  `Document::replacing`. Its `ALLOWED` list can only shrink, as `no_usize_coords.rs`'s does. The planted
  violation is a unit test of the scanner: a fixture source with one more `RevisionLog::new()` in another
  function must fail. A `compile_fail` doctest was considered and rejected: a doctest compiles as an
  external crate, so it fails on the `pub(crate)` path (E0603) whether or not the field is private, and
  plants nothing. Making the type `#[doc(hidden)] pub` only to plant a field write would prove Rust's
  privacy, not the hole that remains.

  None of this makes INV-TXN as a whole enforced: `apply`, `undo`, `redo`, `replacing`, `reload_tracked` and
  `reread_undoable` stay public, which is RFC-0049's #2475.
- **The floor.** `floor` is the revision the log was made at, or the revision at the last clear (an over-cap
  list or `restart`). `since(b)`:
  - `b == revision`: `Some(empty)`;
  - `b > revision`: `None`, after a debug assertion, as `freshness` treats a future base;
  - `b < floor`, or `b` older than the oldest kept list: `None`;
  - otherwise the lists from `b` on.
- **The bound** is 256 entries and 1 MiB of payload. Payload is `EditList::payload_bytes` (40 bytes per edit
  plus its inserted bytes). These are constants, not options (Q2). It is checked before the clone.
- **`:e!` under `'undoreload'` restarts the log (Q6).** `reread_undoable` retires every anchor after its step
  (D-081); it also calls `restart`, so no `EditsSince` spans a re-read, as no anchor does. A `Behind` carry
  across it falls back to the span, and the stored set is converted again from its published positions,
  as today.
- **Read-only and `Send`.** `EditsSince` shares the lists by `Arc`, so a carry can take it to the pool.
- **`map` is the store's byte rule, invalidation included.** It returns the offset and the `inside` flag of
  `map_byte_inside` (`anchor.rs:722` drops that flag; the store keeps it for `AnchorPolicy::Invalidate`).
  The diagnostics carry needs the flag for a point at the end of the text, which the store anchors with
  `Invalidate`.

### The diagnostics carry (slice 2)

`Converted::carry` works in four steps:
1. It computes the span as today.
2. A diagnostic outside the span is carried through it as today (`Carried::At`, `Carried::Gone`). Its
   surrounding bytes are the same in both texts, which is what keeps P4.
3. A diagnostic inside the span is carried through `EditsSince` with the store's rule:
   - start `Bias::After`, end `Bias::Before`;
   - a point over the span `model::point_span` gives it in the text at R, which the conversion already
     holds;
   - dropped when the carried range is empty or reversed, or when an `Invalidate` point's flag is set, as
     the store drops them.
4. With `None`, a diagnostic inside the span is mapped again by its published range, as today.

**The edits travel with the target, never with the input.** A carry's target is the snapshot `now` taken
when the carry is run or submitted, and the pool's fallbacks take it later than the carry was built. So
`DiagInput::Carry` keeps only `(conv, from)`, as today, and the edits are read from the same `&Document` in
the same place as `now`, through one helper, `carry_target(doc, from) -> (DocumentSnapshot,
Option<EditsSince>)`. `carry` checks `es.base() == from.revision()` and `es.result() == to.revision()` (a
debug assertion; in release a mismatch is treated as `None`). The sites that take a target, at `dcadf40a`:

| Site | Where | What runs |
| --- | --- | --- |
| T1 | `diagnostics.rs:394-396` | The job never ran (#2357): `carry_here` against a fresh `now` |
| T2 | `diagnostics.rs:411-436` | A conversion or carry came back `Behind`: `carry_here` (a second `Behind`), or a carry submitted to the pool against `now` (`:428`) |
| T3 | `diagnostics.rs:472-479` | `carry_here` over the loop budget: submitted to the pool against `now` (`:478`) |
| T4 | `diagnostics.rs:495-507` | `retry_deferred` (a refused carry held, #2357): `carry_here` against a fresh `now` |

A pool job therefore receives `(conv, from, now, edits)`, all read at its submission. The edits live in the
job's closure (beside `now`, as `DiagJob` holds the job's snapshot), never in `DiagInput`. So when a job
never ran (T1) or a refused carry was held (T4), only `DiagInput::Carry(conv, from)` comes back: the edits
the job held are dropped with it, and the site reads them again with a fresh `now` through the helper. Stale
edits cannot return with the input.

**Over the loop budget (Q7).** Today `carry_here` (`diagnostics.rs:472-475`) maps the whole set again by its
published ranges whenever `carry_within` does not fit the drain's budget (the diff alone, for a text past
~8 MiB, or the carry's whole charge), which is worse than the span. With `Some(edits)` the replay reads no
text: it costs `POSITION_COST` per diagnostic per list. Slice 2
replays the whole set through the edits there (no span, so a P4-type deletion undone inside a text past
~8 MiB is dropped, as the store would), and maps again by published range only with `None`, as today.
(D-094's note, 2026-12-21: a whole-set replay that does not fit what is left of the budget falls through to
that remap too, rather than to the pool.)

The loop's charge adds `POSITION_COST` per replayed diagnostic per list to `Converted::carry_within`'s cost.

### Remaining deviations

After this RFC, two differences from nvim remain, both recorded in `docs/design/lsp.md`:
- **Undo restore inside the span (P5).** A diagnostic whose text was deleted and the deletion undone while
  its publish converted is dropped; nvim restores the extmark. This is the store's existing "Undo"
  deviation.
- **Text-equal means unchanged, outside the span.** The span carry treats any region whose bytes are equal in
  both texts as untouched. A word deleted and retyped identically during a conversion (`ciw` and the same
  word) keeps its diagnostic in ruse, where nvim invalidates the extmark. Today's carry does the same; this
  RFC keeps it, because it is the price of keeping P4.

### Acceptance criteria

1. **Composition** (core, proptest in `crates/core/tests/properties.rs`). For random sequences of
   transactions (with `keep_final_newline` on and off), empty transactions, `u`, `C-r`, `g-`, `g+`,
   `:earlier`/`:later` steps, `retract_tracked` (through an editor command that makes a line and leaves it),
   `U`, `reload_tracked` and `reread_undoable`, and for every `base` that `edits_since` answers `Some` for,
   applying the lists in order to the text at `base` gives the current text.
2. **Store agreement** (core, proptest, same operations). A byte position carried with `EditsSince::map`
   equals, offset and invalidation, the resolution of an anchor of the same bias and policy planted at
   `base` and swept by the store (INV-ANCHOR). `reread_undoable` needs no exclusion: it restarts the log, so
   no answer spans it, just as no anchor survives it.
3. **Bound and floor.**
   - `edits_since` answers `None` below the floor: before the oldest kept list, before a list over the byte
     cap, after `replacing`, and before a `reread_undoable`.
   - It answers `Some(empty)` at the current revision.
   - A unit test lowers the cap to show each case, and one shows that an over-cap list is not cloned.
4. **Diagnostics, nvim's positions.** P1, P2 and P3 give the nvim column of the table above, inside the span.
   The test `a_carry_follows_the_edit_and_falls_back_inside_it` changes its `c_fallback` to `cc`'s bytes.
5. **No regression.**
   - P4 keeps L0, except on the over-budget path (a text past ~8 MiB carried on the loop, Q7), where the
     whole-set replay drops it and today's remap by published position keeps it.
   - Every diagnostic outside the span is carried as today (a property test against the span-only carry).
   - With the ring disabled (`None`), the carry equals today's.
6. **The target rule.** At each of T1-T4, a test edits the document between the carry's construction and its
   run, and the carry lands on nvim's position (a stale `EditsSince` would not compose).
7. **Mutants killed.** Each must be killed:
   - the list recorded before `keep_final_newline` (criterion 1);
   - `advance` bumping without pushing (criterion 1);
   - `reapply` passing a different list than it applied (criteria 1, 2);
   - `restart` not called in `reread_undoable` (criterion 3);
   - the floor not set when an over-cap list clears the ring (criterion 3);
   - the `inside` flag dropped from `map` (criterion 2);
   - the outside-span rule dropped (P4 fails);
   - `Bias::After`/`Before` swapped in the inside carry (criterion 4);
   - `EditsSince` read when the carry is built instead of with its target (criterion 6);
   - a `None` treated as `Some(empty)`;
   - the over-budget path mapping again with `Some` (Q7's test).

   The rung-C planted test is the scanner's fixture (one extra `RevisionLog::new()` fails it).
8. **Cost.** In the `edit_apply` and `anchor_apply` benches (`crates/core/benches`), the apply does not
   regress beyond noise. `lsp_dispatch` gains `carry/10k_diags_through_16_edits`, and the existing
   `carry/*` cases do not regress.
9. **Docs.** `docs/design/lsp.md` § Recorded deviations: the "text a publish is read against" entry is
   replaced by the two [remaining deviations](#remaining-deviations) and names this ring.
   `docs/design/anchor-store.md` or `docs/design/query-and-snapshot.md` gains a short section on
   `edits_since`, and `docs/invariants/reference-invariants.md` records the rung (Q4).

### Side effects

- **Memory.** Every edited document holds up to ~26 KiB plus 1 MiB more, also when no language server is
  attached. With 100 heavily edited buffers that is up to ~100 MiB worst case. Q2 offers two variants that
  avoid it: opt-in per document, or a ring kept only while a reader holds a base.
- **Three records of the same edits.** The undo tree, `line_starts_before` (when a lookup came between) and
  the journal's `ChangeLog` (journaled buffers) already hold them; the ring adds a fourth. Two follow-ups
  (Q5) remove copies: `line_starts_before` reads the ring (its clone goes), and `UndoNode` holds its
  `forward` list as an `Arc<EditList>` the ring shares (the ring's clone goes, PERFS-003). The second changes
  the undo tree's storage and its byte accounting (a list the ring still holds outlives an undo trim by at
  most the ring's bound), so it is weighed separately rather than folded into slice 1.
- **The cap gives up large `:%s`.** A list of more than ~26k edits clears the ring (40 bytes per edit), so a
  carry across it uses the span, as today.
- **A new public core API.** It is internal to the editor (`ruse-core` is not a plugin surface:
  INV-PLUGIN-NO-CORE, D-039).
- **A diagnostic deleted during a conversion is now dropped** when it lies inside the span (P3's L0).
  Today it stays on the line that took its place. This matches nvim (invalid) and the store.

### Rollback

- **Slice 2** (the consumer) is reverted alone: the carry goes back to span-only, because the `None` path is
  today's code and stays.
- **Slice 1** (the core ring) is inert without a reader.
- **Disabling** without a revert means setting the entry cap to 0, after which `edits_since` answers `None`
  everywhere.

No format, protocol or persisted state changes, so nothing needs migrating back.

### Boundary impact

- **Document does not depend on View.** The ring is `Document` state, recorded at `Document`'s own bump
  sites, and read by `&self`. No View, window or frontend type enters `crates/core/src/document.rs`.
- **All mutation goes through transactions.** The ring records what a transaction (or a re-applied undo
  list) did. It adds no mutation path, and its lists are never applied back to the document. The four
  revision sites stay where they are and now go through `RevisionLog::advance` (or `new`).
  `spec/architecture.yaml`'s `txn_only_mutation` scan does not move.
- **D-080's freshness rule** is unchanged: a diagnostics result is still `Current`, `Behind` or `Gone`. This
  gives the `Behind` carry, the rule's `Rebase` idea applied to a notification, an exact mechanism.
- **D-081.** Revisions stay session-scoped, and the ring is never persisted or sent on a wire.

## Guide-level explanation

A user types a line at the top of a file and, in the same moment, a macro edits its last line, while the
language server's diagnostics are being converted. Today a diagnostic in the middle of the file can show one
line up until the server publishes again. After this change it stays on the text the server meant, as in
nvim. Nothing else is visible: no option, no command, no message.

## Reference-level explanation

- **Entry.** The `i`-th kept list took the text from `oldest + i` to `oldest + i + 1`, where `oldest` is the
  revision before the oldest kept list. Entries are contiguous by construction (`advance` is the only push
  and bumps by one), as the change log's entries are by assertion (`change_log.rs:162-169`).
- **Lookup.** `edits_since(b)` is `RevisionLog::since(b)` with the floor rules above; otherwise the lists
  from `b - oldest` on.
- **Bound accounting.** Payload is `EditList::payload_bytes()`: per edit, `size_of::<Edit>()` plus its
  inserted bytes, as the undo and change-log bounds count (`edit.rs:205-213`). Entries count every bump, empty
  ones included.
- **Order with the other per-change work.** `advance` runs where the revision is bumped today, after the
  text is replaced and before `anchors.apply_change`. A panic before it leaves the document unchanged, because the
  committed path is atomic up to the text swap, as today.

## Reference Invariants

- **INV-TXN.** No new mutation path. Its "the revision strictly advances" clause moves from a `debug_assert!`
  per site into `RevisionLog::advance`, and the constructors take no arbitrary revision; the remaining hole
  (a whole log replaced inside `Document`) is gated at rung C. The public `Document` mutators stay
  RFC-0049's #2475.
- **INV-ANCHOR.** `EditsSince::map` is the store's byte rule with its invalidation flag. Acceptance criterion
  2 ties them with a property test.
- **INV-FAIL-BOUNDED.** The ring is bounded, and passing the bound degrades to the span.
- **INV-ASYNC-ORDER / D-080.** A `Behind` diagnostics set is still never stored before it is carried to
  `Current`.
- **INV-QUERY-SNAPSHOT.** `EditsSince` is immutable shared data, like a snapshot.
- **INV-PLUGIN-NO-CORE.** The API is not exposed to plugins.
- **Introduced (proposed, Q4).** "`edits_since(b)` composes": applying its lists to the text at `b` gives
  the current text, for every `b` it answers. Its choke point is `RevisionLog::advance`, at rung C on D-091's
  ladder: private fields and the constructors leave `advance` as the only way to move a log, and the
  source-scan test allows a new log only in `Document::new` and `Document::replacing`, with a planted
  fixture; acceptance
  criteria 1 and 2 are the property tests.

## Failure modes & Recovery

- **The ring does not cover R** (a macro of more than 256 transactions during one conversion, or a paste over
  1 MiB). The span carry runs, as today, and is counted (see Observability).
- **A bug in the ring** (a missing entry). Composition breaks: the debug assertion on contiguity fires, and
  the property test fails. In release the carry would be wrong until the next publish, the same exposure as
  today's fallback.
- **Undo restore** (P5) and **text-equal outside the span**: see [Remaining deviations](#remaining-deviations).
- **A stale `EditsSince`** (read before a later target): `carry` checks `base` and `result` against the two
  snapshots; a mismatch is a debug assertion and, in release, the span fallback.

## Security impact

None. No input crosses a trust boundary. The ring holds text the user already has in the buffer, in memory
only. It is not logged (STAB-003) and not persisted.

## Performance impact

Measured above: +61-68 ns per transaction (0.01-0.6% of an apply), and 2.3-3.1 ns per inside diagnostic per
list on a carry, charged to the existing loop budget. Memory is bounded at about 26 KiB plus 1 MiB per edited
document.

## Compatibility & Migration

There is nothing to migrate. No file format, wire format or option changes. The only visible change is
diagnostic positions after a `Behind` carry.

## Observability

The carry's existing counters (`diag_dropped`, the `lsp.diagnostics` freshness counts) are kept. Slice 2 adds
a count of carries that found no edits (`edits_since` answered `None`), so `:checkhealth` or the log can show
how often the bound is passed. That number would justify a different bound (Re-evaluation).

## Alternatives

Options B-E above.

## Rejected approaches

- **B (the undo tree)** has no record of navigation revisions, and its bound is a user option.
- **C (anchors at send time)**: diagnostics have no send time, and planting at read time reverts #2246.
- **D1 (a multi-hunk diff)** is not exact with repeated lines, costs `O(text)` per carry, and needs a diff.
- **A pure per-edit replay without the span** regresses P4: it drops a diagnostic whose deletion was undone,
  which today's span keeps.

## Trade-offs

- The ring buys exactness inside the span for a fixed memory cost on every edited document. That is paid
  whether or not a language server is attached, unless Q2 picks a variant.
- The ring adds a fourth record of the edits until Q5's follow-ups remove copies.
- The cap gives up `:%s` with more than ~26k matches, which falls back to the span.
- P5 (undo restore inside the span) and text-equal outside it stay deviations. Fixing P5 would need nvim's
  extmark undo, which is a change to the anchor store and undo together and out of scope.

## Re-evaluation conditions

- The `None` count shows the bound passed in real use: raise the bound, or make it scale with the pending
  carries.
- A second reader lands (C4 semantic tokens or inlay hints as `Rebase`, C10, C11): confirm that the bound
  suits it.
- The journal moves to a multi-reader log (option E).
- The anchor store gains undo restore (closing P5 and the stored-set "Undo" deviation together).
- Remote document sync or reconnect (RFC-0006, MULTI-006) needs edits across a wire: that is a separate
  contract.

## Slices

1. **Core:** `RevisionLog` as the one revision writer, `Document::edits_since`, `EditsSince::map`, the
   `reread_undoable` restart, the source-scan gate with its planted fixture, and the property and unit tests
   (acceptance criteria 1-3 and the core mutants). Only `crates/core` changes.
2. **LSP:** the diagnostics carry, with the inside replay, the outside span, the `None` fallback, the target
   rule at T1-T4 and the over-budget replay (Q7). Acceptance criteria 4-9, `docs/design/lsp.md`, and
   `spec/PRD.yaml` F-014. It touches `apps/tui/src/lsp/protocol.rs` and
   `apps/tui/src/app/lsp_coordinator/diagnostics.rs`; #2418, which held those paths, has merged (949bd684).
3. **Follow-ups (Q5), filed on v0.2.17, not in this work:** `line_starts_before` reads the ring (#2568);
   `UndoNode` shares its `forward` list with the ring (#2569).

Slices 1 and 2 can be one PR (one feature, about 400 lines).

## Spec updates the implementation will make

| File | Change |
| --- | --- |
| `spec/PRD.yaml` | F-014's comment block (the `#2355` lines, `:1182-1184`) gains `#2428`: a set is carried through each edit made during its conversion. No new acceptance criterion is needed unless the maintainer wants one stated; the parity line about extmarks already covers it |
| `spec/capabilities.yaml` | None. `CAP-EDIT-CORE` (Document/Transaction) and `CAP-DIAGNOSTICS` already cover it |
| `spec/config-schema.yaml` | None. The bound is a constant, not an option (Q2) |
| `docs/invariants/reference-invariants.md` | INV-TXN gains the composition clause with its marker: rung C at `RevisionLog::advance`, the source-scan test and its planted fixture, the property tests (Q4). INV-ASYNC-ORDER's `Rebase` sentence names `Document::edits_since` as the carry's source |
| `spec/DECISIONS.md` | D-094 becomes decided, with the slices in its Rollout |
| `spec/CONTEXT.md`, `docs/rfc/README.md` | D-094 moves from open to decided; this RFC moves to `accepted/` |
| `docs/design/lsp.md` | The deviation becomes the two remaining ones (P5, text-equal outside the span); § Carried through the edits names the ring, the target rule and the over-budget replay |
| `docs/parity/neovim.md` | Only if the deviation is listed there (at `dcadf40a` it is recorded in `lsp.md` only) |

## Open questions

**Resolved.** The maintainer accepted this RFC on 2026-12-21 for v0.2.16 and decided Q1-Q7 as recommended:

| Q | Decision |
| --- | --- |
| Q1 | Do it (option A), in v0.2.16 (#2428) |
| Q2 | Always on, with constants (256 entries, 1 MiB) |
| Q3 | An inside diagnostic the replay drops is dropped |
| Q4 | A clause of INV-TXN at rung C: `RevisionLog::advance` plus the source-scan gate with its planted fixture |
| Q5 | Both copies filed on v0.2.17: `line_starts_before` reads the ring (#2568); the undo node shares its list with the ring (#2569) |
| Q6 | `:e!` under `'undoreload'` restarts the log (clears the ring) |
| Q7 | Over the loop budget with edits, the carry replays the whole set |

The questions as they were put to the maintainer:

- **Q1. Do it, or leave it (D0)?** Recommended: do it (A), in v0.2.16 with #2428 if the maintainer counts it
  as a fix of a recorded deviation under the freeze, else in v0.2.17. D0 is defensible: the defect is a wrong
  position within one conversion, healed by the next publish.
- **Q2. Always on, opt-in, or kept only while a base is held?** Recommended: always on with constants (256
  entries, 1 MiB). It is one behaviour for every document, at a measured negligible time cost, and the later
  readers (C9 line starts, C11 tree-sitter) read every edit of every document anyway. The variants:
  - *opt-in per document*, as the journal's `record_changes` works: nothing for documents with no server, but
    a switch every later reader must also turn on;
  - *held base*: the ring records only while a reader holds a minimum base (`hold_edits(base) -> token`,
    released by the coordinator when the conversion is stored, superseded or dropped). Idle documents hold
    nothing and there is no user-facing switch; a leaked hold costs at most the cap. The cost is a release
    on every path the pool's fallbacks take (#2357 has five), and it buys little once C9 or C11 holds a base
    permanently.
- **Q3. A diagnostic inside the span that the replay drops: drop, or map again by its published range?**
  Recommended: drop. That is the store's rule and nvim's `invalid`. Mapping it again would put P3's L0 on
  `bb`, which is today's wrong answer.
- **Q4. The composition rule's home and rung.** Recommended: a clause of INV-TXN at rung C: `RevisionLog`'s
  private fields, its constructors (`new` at zero, a consuming `successor`) and no `Clone`/`Default` leave
  `advance` as the only way a log
  moves, and a source-scan test (like `no_usize_coords.rs`) allows a new log only in `Document::new` and
  `Document::replacing`, with a planted fixture as D-091's violation; acceptance criteria 1-2 are the property tests.
  Rung T is not claimed: `Document` could still replace its whole log, which only the scan catches. The
  alternative is a new
  `INV-EDITS-SINCE` at the same rung. It is a property of how the revision moves, not a new boundary.
- **Q5. Remove the duplicate copies now, or file them?** Recommended: file both for the next milestone:
  `line_starts_before` reading the ring (touches RFC-0042's carry), and `UndoNode` sharing its `forward`
  list with the ring as an `Arc<EditList>` (touches the undo tree's storage and the D-067 byte accounting).
  Slices 1 and 2 stand without them.
- **Q6. `:e!` under `'undoreload'`: restart the log, or keep it?** Recommended: restart it in
  `reread_undoable`, next to the anchor retirement. It matches D-081 (nothing survives a re-read) and the
  store (a stored set is converted again from its published positions), so acceptance criterion 2 holds
  with no exclusion. Keeping it would let a `Behind` carry cross a re-read exactly, but then the carry and
  the store would disagree across `:e!`, and criterion 2 would need an exclusion.
- **Q7. `carry_here` over the loop budget with `Some(edits)`: replay the whole set, or map it again as
  today?** Recommended: replay. It reads no text (`POSITION_COST` per diagnostic per list) and is exact
  except for a deletion undone during the conversion in a text past ~8 MiB (dropped, as the store would).
  Mapping again by published range is the bug this RFC fixes. With `None` it maps again, as today. A third
  option, sending the carry back to the pool for the span plus replay, is rejected: this path runs only for
  a carry that came back `Behind` twice, and #2253 requires that one to finish on the loop, so a set is not
  held back while edits outpace the worker.

## Changes since review

**Round 1 (NOT READY, 12 findings; the premise, 14 references and the costs were reproduced).**

| # | Finding | Resolution |
| --- | --- | --- |
| 1 | D-091 not met: three record sites, no choke point or rung | `RevisionLog::advance` is the only revision writer and ring push, rung T, `compile_fail` planted test; Q4 and the mutant list updated; INV-TXN no longer said to be enforced here |
| 2 | Carry target revision: `now` taken later than the carry is built at four sites | The edits travel with the target (T1-T4 listed), one helper, `base`/`result` checked; criterion 6 and a mutant |
| 3 | `carry_here` over budget remaps by published range | Slice 2 replays with `Some`; Q7 |
| 4 | `:e!` under `'undoreload'` retires anchors, so store agreement fails | Q6: restart the log there (recommended); noted under What the core stores |
| 5 | Text-equal outside the span differs from nvim beyond undo | Criterion 1 holds inside the span; [Remaining deviations](#remaining-deviations) names it |
| 6 | `payload_bytes` counts 40 bytes per edit | Wording fixed; ~26k edits fill 1 MiB |
| 7 | A large `:%s` clears the ring; clone before the check | Size checked before the clone; the cap's give-up stated; undo sharing weighed in Side effects and Q5 |
| 8 | Q2 lacks a held-base variant | Added to Q2 |
| 9 | `retract_tracked`, `:earlier`/`:later` reach `reapply` | Listed; in the proptest operations |
| 10 | C14 cited ID-003; MULTI-006 is partial | D-081 cited; MULTI-006 partial |
| 11 | No floor for an empty or cleared ring | `floor` defined with the lookup rules |
| 12 | `map_byte` drops the invalidation flag | `map` returns `(BytePos, bool)` from `map_byte_inside`; criterion 2 checks both |

**Round 2 (NOT READY, 5 findings; round 1's 12 confirmed addressed, the target sites, the helper's borrows and
the restart at `:e!` confirmed on `origin/main`).**

| # | Finding | Resolution |
| --- | --- | --- |
| 1 | The `compile_fail` doctest fails on the `pub(crate)` path (E0603), so it plants nothing | Option (b): a rung-C source-scan test like `no_usize_coords.rs` allows a new log only in `starting_at` and `replacing`, with a planted fixture; the doctest is rejected with the reason; the rung is stated as C in the rules, Reference Invariants, Q4 and D-094 |
| 2 | Monotonicity is not a type rule: `new(any Revision)` could move the revision backwards | The sketch now has `new()` at `Revision::ZERO` and `successor(&self)` for `replacing`, mirroring `AnchorStore::successor`; the remaining hole (a whole log replaced) is the scan's |
| 3 | Where the pool job's edits live | In the job's closure beside `now`, never in `DiagInput`; T1 and T4 drop them and read them again through the helper |
| 4 | The over-budget replay drops a P4 diagnostic that today's remap keeps; Q7 omits "send to the pool" | The exception is in the "No regression" criterion; Q7 names the pool alternative and rejects it (#2253: a second `Behind` finishes on the loop) |
| 5 | Rebase onto `origin/main`; D-094 after D-093 | Rebased onto `949bd684`; D-094 follows D-093; "lands after #2418" now says #2418 has merged |

**Round 3 (READY, 3 low findings folded in).**

| # | Finding | Resolution |
| --- | --- | --- |
| 1 | The scan misses `mem::swap(&mut a.log, …)`; `.successor(` also matches `anchors.successor()` | The scan flags any `&mut <expr>.log` and matches `log.successor(`; `RevisionLog` derives neither `Clone` nor `Default`, and the scan checks that |
| 2 | `successor(&self)` with a `Clone` lets a stale copy step backwards | `successor(self)` consumes the log, as `replacing` consumes `prev` |
| 3 | `starting_at` serves both constructors, so it is not a precise allowed site | `starting_at` takes the log; the allowed sites are `Document::new` and `Document::replacing` |

## Appendix A: the nvim probe

Run with `nvim --headless --clean -l probe.lua`, using the pinned binary from
`python3 tools/parity/install_pin.py neovim --install`.

```lua
local function run(name, edit)
  local buf = vim.api.nvim_create_buf(true, false)
  vim.api.nvim_set_current_buf(buf)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, {'aa','bb','cc','dd','ee'})
  local ns = vim.api.nvim_create_namespace('p'..name)
  local d = {}
  for _, l in ipairs({0,2,4}) do
    table.insert(d, {lnum=l, col=0, end_lnum=l, end_col=2, message='L'..l, severity=1})
  end
  vim.diagnostic.set(ns, buf, d)
  vim.cmd('let &l:undolevels = &l:undolevels') -- close the undo block before the edits
  edit(buf)
  local lns = vim.diagnostic.get_namespace(ns).user_data.location_ns
  for _, g in ipairs(vim.diagnostic.get(buf, {namespace=ns})) do
    local m = vim.api.nvim_buf_get_extmark_by_id(buf, lns, g._extmark_id, {details=true})
    print(g.message, m[1], m[2], m[3].end_row, m[3].end_col, m[3].invalid and 'INVALID' or '')
  end
end
run('P1', function(buf) vim.lsp.util.apply_text_edits({
  {range={start={line=1,character=0},['end']={line=1,character=0}}, newText='//\n'},
  {range={start={line=4,character=0},['end']={line=4,character=0}}, newText='X'}}, buf, 'utf-16') end)
run('P2', function(buf) vim.api.nvim_buf_set_text(buf, 0, 0, 0, 0, {'//', ''})
  vim.api.nvim_buf_set_text(buf, 5, 0, 5, 0, {'X'}) end)
run('P3', function(buf) vim.api.nvim_buf_set_lines(buf, 0, 1, false, {})
  vim.api.nvim_buf_set_text(buf, 3, 0, 3, 0, {'X'}) end)
run('P4', function() vim.api.nvim_win_set_cursor(0, {1,0}); vim.cmd('normal! dd'); vim.cmd('undo') end)
run('P5', function(buf) vim.api.nvim_win_set_cursor(0, {3,0}); vim.cmd('normal! dd'); vim.cmd('undo')
  vim.api.nvim_buf_set_text(buf, 0, 0, 0, 0, {'//', ''}); vim.api.nvim_buf_set_text(buf, 5, 0, 5, 0, {'X'}) end)
vim.cmd('qa!')
```
