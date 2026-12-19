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
  for what lies inside. Past the bound, the span is used, as today. Records D-094 (open).
audience: [maintainers, contributors, llm-agents]
status: proposed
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

- **Status:** proposed (revision 1, awaiting an independent review, then the maintainer)
- **Author(s):** author agent for #2428 (Claude Opus 5.5), for the maintainer
- **Created:** 2026-12-19
- **Decision link:** [D-094](../../../spec/DECISIONS.md) (open: Proposed, pending RFC-0051 acceptance)
- **Issue:** #2428 (milestone v0.2.16). Found while fixing #2355 (PR #2431, v0.2.15).
- **Kind:** a fix of a recorded deviation. It needs a new core API, which is a document/transaction boundary
  change, so this RFC and its record come first (AGENTS.md § Change rules).
- **Baseline:** `origin/main` at `dcadf40a`. File:line citations are at that commit.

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
   not all kept.
2. **The first consumer: the diagnostics carry.** A diagnostic outside the span is carried through the
   span, exactly as today. A diagnostic inside the span is carried through each kept edit list with the
   anchor store's rule (start `Bias::After`, end `Bias::Before`, a point over its character). When
   `edits_since` answers `None`, the span path of today runs unchanged.

The ring records about 62 ns per transaction, which is 0.01-0.6% of an apply, measured. It holds at most
256 entries and 1 MiB of edit payload per document. It adds no mutation path, does not depend on View, and
is never persisted.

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
| C5 | Other LSP replies with positions: goto, format, rename, references, code action, resolve, executeCommand's `applyEdit` | `requests.rs:47-58` (`Lag::Exact`); `deferred.rs:220-236` (`admit_unversioned`) | Dropped when `Behind` (D-080) | **Later**, if a kind moves to `Rebase` (its own decision) |
| C6 | Hover | `requests.rs:49` (`Lag::Show`) | Applied as is; no positions | No |
| C7 | Marks, jumplist, change list, Visual marks (View state) | `Tracked` carried by `Document::apply_tracked` (`document.rs:464`) and `track_change` (`:497`); Views at rest by `pin_tracked` (`:476`) | Per transaction, synchronously, through `LineMap` (`anchor.rs:865`) | No |
| C8 | Anchors (manual folds, diagnostics, every namespace) | `document.rs:582` (fresh change), `:1201` (`reapply`: undo, redo, `g-`, `g+`); folds `apps/tui/src/folds/anchored.rs:1-20` | Per transaction, `O(A + E)` sweep (INV-ANCHOR) | No |
| C9 | The core's own line-start carry | `document.rs:110` (`line_starts_before`), `:283` (`carry_line_starts`), `:1260` (`MAX_CARRIED = 32`) | Already clones each `EditList` since the last line-start build, up to 32 | **Later** (Q5): it could read the ring and drop its own clone |
| C10 | Incremental `didChange` | `apps/tui/src/app/lsp_coordinator/doc_sync.rs:353` (`sync::span(old, new)`) | One span between the last-sent text and the new one (RFC-0044, D-085) | **Later**. The server receives the right text either way; per-edit `contentChanges` (nvim's `on_bytes` path) would only narrow the ranges. That is RFC-0044's decision to reopen, not this one |
| C11 | Tree-sitter incremental reparse | `apps/tui/src/highlight/cache.rs:294-320` (`input_edit`: common prefix and suffix) | One `InputEdit` per reparse | **Later**. One coarse edit is correct for tree-sitter and costs only reuse. Per-edit `InputEdit`s need each edit's inserted text, which the ring keeps |
| C12 | Recovery journal (RJ01) | `apps/tui/src/persist/journal/writer.rs:206-212` (`record_changes`, `drain_changes`); `crates/core/src/change_log.rs:116` (`ChangeLog`, cap 4096 entries / 8 MiB, `:77`) | Its own log: forward and inverse lists and the undo-tree move, recorded only for journaled buffers, **drained** (emptied) after each command; overflow means `Checkpoint` | No (it has its own log). **Later**, option E: it could become a reader of the ring by its own cursor (D-064 territory) |
| C13 | Change metadata (the diagnostic log) | `crates/core/src/cause.rs:63` (`ChangeMeta`), `document.rs:1116` (`note_change`); drained at `apps/tui/src/app/session/chain.rs:72` | Metadata only (cause, revisions, origin), no edits | No |
| C14 | Remote agent protocol | `apps/tui/src/remote/agent.rs:50-60`: `initialize`, `fs/readFile`, `fs/writeFile`, `fs/stat`, `fs/list` | No document state crosses the wire | No. A reconnect delta (MULTI-006, todo) would need edits since a point across the wire. The ring is process-local and bounded, and revisions must not go on a wire (ID-003), so it is not that log. RFC-0006 decides that |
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
  - `reapply` (`:1199`), one bump per undo node re-applied by `u`, `C-r`, `g-` and `g+`.

  Both profiles reach these the same way. The Emacs `undo` is `Command::Undo`
  (`apps/tui/src/input/emacs.rs:586`), the same `Document::undo`. `U` is a fresh transaction. `reload_tracked`
  and `reread_undoable` go through `apply_tracked`.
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

1. **Exactness.** A diagnostic's carried position equals where an anchor planted at R would be at N, which is
   nvim's extmark position for P1-P3.
2. **No regression.** Every diagnostic that today's span carries exactly is carried to the same place
   (P4 included).
3. **Bounded.** Memory and time per document have a fixed ceiling, and passing it degrades to today's
   behaviour, never to an error (INV-FAIL-BOUNDED).
4. **Boundaries.** Document does not depend on View. All mutation still goes through transactions. The new
   state is recorded inside `Document`'s own bump sites, never by a caller.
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

`Document` gains a ring of `(base revision, Arc<EditList>)`, one entry per revision bump. Entries are pushed
at the three bump sites inside `apply_inner` and `reapply`. The ring is cleared by `replacing`, which makes a
new `Document`. Revisions are contiguous within one `Document`, so the entry for `base` is found by
subtraction in O(1). `edits_since(base)` clones K `Arc`s, oldest first.

- **Memory.** At most 256 entries and 1 MiB of payload (`EditList::payload_bytes`, the cost model of the undo
  bound and the change log). That is about 26 KiB of overhead plus at most 1 MiB per edited document. It is
  small against the undo tree's default 256 MiB, which holds the same lists.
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
  `reapply` applied, recorded like any other, so `u`, `C-r`, `g-` and `g+` need no special case. Which branch
  `C-r` would take, and a trim of the undo tree, do not matter to it. `'undolevels'` -1 does not empty it.
  The one undo-specific behaviour is nvim's extmark restore on undo (P4, P5), which no position replay can
  give. Keeping the span outside it handles P4 (see the Recommendation).
- **Both profiles.** One code path: both profiles' edits and undos reach the same three bump sites.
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
// crates/core/src/document.rs (and a small module for the ring). Names are proposals.

/// The edit lists a document applied after `base`, oldest first: one per revision bump, so
/// applying them in order to the text at `base` gives the text now.
pub struct EditsSince {
    lists: Vec<Arc<EditList>>,
}

impl EditsSince {
    pub fn lists(&self) -> &[Arc<EditList>];
    pub fn is_empty(&self) -> bool;
    /// Where a byte anchor at `o` (in the text at `base`) is now: `anchor::map_byte` through each list.
    pub fn map(&self, o: BytePos, bias: Bias) -> BytePos;
}

impl Document {
    /// `Some` (empty when `base` is the current revision) when every revision bump since `base` is kept;
    /// `None` past the bound, across a replace, or for a `base` above the current revision.
    pub fn edits_since(&self, base: Revision) -> Option<EditsSince>;
}
```

The fixed rules:

- **Recorded inside `Document` only.** Three pushes:
  - the empty-transaction path of `apply_inner` (an empty list, so the revisions stay contiguous);
  - the committed path, with the list *after* `keep_final_newline`;
  - `reapply`.

  `replacing` starts a new, empty ring. No caller records anything, so no edit can bypass it (INV-TXN's choke
  point is also this one).
- **The bound** is 256 entries and 1 MiB of payload. These are constants, not options (Q2). When pushing
  passes either limit, the oldest entries leave, and a single list over 1 MiB clears the ring.
- **Read-only and `Send`.** `EditsSince` shares the lists by `Arc`, so a carry can take it to the pool.
- **`map` is exactly the store's byte rule.** It is `anchor::map_byte` (`anchor.rs:722`) applied list after
  list. A property test checks it against anchors planted at `base` (see acceptance criterion 2).

### The diagnostics carry (slice 2)

When a conversion comes back `Behind` (`diagnostics.rs:411`), the loop reads
`edits_since(job.snap.revision())` from the document and sends it with the carry
(`DiagInput::Carry` gains it). `Converted::carry` then works in four steps:
1. It computes the span as today.
2. A diagnostic outside the span is carried through it as today (`Carried::At`, `Carried::Gone`). Its
   surrounding bytes are the same in both texts, which is what keeps P4.
3. A diagnostic inside the span is carried through `EditsSince` with the store's rule:
   - start `Bias::After`, end `Bias::Before`;
   - a point over the span `model::point_span` gives it in the text at R, which the conversion already
     holds;
   - dropped when the carried range is empty or reversed, as the store drops one whose text is deleted.
4. With `None`, a diagnostic inside the span is mapped again by its published range, as today.

The loop's charge adds `POSITION_COST` per inside diagnostic per list to `Converted::carry_within`'s cost.

### Acceptance criteria

1. **Composition** (core, proptest in `crates/core/tests/properties.rs`). For random sequences of
   transactions, empty transactions, `u`, `C-r`, `g-`, `g+`, `U`, `reload_tracked` and `reread_undoable`,
   and for every `base` that `edits_since` answers `Some` for, applying the lists in order to the text at
   `base` gives the current text.
2. **Store agreement** (core, proptest). A byte position carried with `EditsSince::map` equals the
   resolution of an anchor of the same bias planted at `base` and swept by the store (INV-ANCHOR).
3. **Bound.**
   - `edits_since` answers `None` for a `base` older than the oldest kept entry, for one before a list over
     the byte cap, and after `replacing`.
   - It answers `Some(empty)` at the current revision.
   - A unit test lowers the cap to show each case.
4. **Diagnostics, nvim's positions.** P1, P2 and P3 give the nvim column of the table above. The test
   `a_carry_follows_the_edit_and_falls_back_inside_it` changes its `c_fallback` to `cc`'s bytes.
5. **No regression.**
   - P4 keeps L0.
   - Every diagnostic outside the span is carried as today (a property test against the span-only carry).
   - With the ring disabled (`None`), the carry equals today's.
6. **Mutants killed.** Each must be killed:
   - the list recorded before `keep_final_newline`;
   - `reapply` not recorded;
   - the empty-transaction entry not recorded;
   - the outside-span rule dropped (P4 fails);
   - `Bias::After`/`Before` swapped in the inside carry;
   - a `None` treated as `Some(empty)`.
7. **Cost.** In the `edit_apply` and `anchor_apply` benches (`crates/core/benches`), the apply does not
   regress beyond noise. `lsp_dispatch` gains `carry/10k_diags_through_16_edits`, and the existing
   `carry/*` cases do not regress.
8. **Docs.** `docs/design/lsp.md` § Recorded deviations: the "text a publish is read against" entry narrows
   to the undo-restore case (P5) and names this ring. `docs/design/anchor-store.md` or
   `docs/design/query-and-snapshot.md` gains a short section on `edits_since`.

### Side effects

- **Memory.** Every edited document holds up to ~26 KiB plus 1 MiB more, also when no language server is
  attached. With 100 heavily edited buffers that is up to ~100 MiB worst case. Q2 offers the opt-in variant,
  in which only documents open to a server keep the ring.
- **Three records of the same edits.** The undo tree, `line_starts_before` (when a lookup came between) and
  the journal's `ChangeLog` (journaled buffers) already hold them; the ring adds a fourth. Q5's slice moves
  `line_starts_before` onto the ring, which removes its clone. Then the per-transaction clone is not new:
  it replaces one that is already paid whenever a frame reads the line starts between edits.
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
  list) did. It adds no mutation path, and its lists are never applied back to the document. INV-TXN's
  sites are unchanged. `spec/architecture.yaml`'s `txn_only_mutation` scan does not move.
- **D-080's freshness rule** is unchanged: a diagnostics result is still `Current`, `Behind` or `Gone`. This
  gives the `Behind` carry, the rule's `Rebase` idea applied to a notification, an exact mechanism.
- **D-081.** Revisions stay session-scoped, and the ring is never persisted or sent on a wire.

## Guide-level explanation

A user types a line at the top of a file and, in the same moment, a macro edits its last line, while the
language server's diagnostics are being converted. Today a diagnostic in the middle of the file can show one
line up until the server publishes again. After this change it stays on the text the server meant, as in
nvim. Nothing else is visible: no option, no command, no message.

## Reference-level explanation

- **Entry.** `(base: Revision, list: Arc<EditList>)`, with `result = base.next()`. Entries are contiguous:
  each entry's `base` is the previous entry's `result`, as the change log's entries are (`change_log.rs:162-169`
  debug-asserts this).
- **Lookup.** `edits_since(b)`:
  - `b == revision`: `Some(empty)`.
  - `b > revision`: `None`, after a debug assertion, as `freshness` treats a future base.
  - `b < oldest kept base`, or `b` before a clearing gap: `None`.
  - Otherwise, the entries from `b - oldest` on.
- **Bound accounting.** Payload is `EditList::payload_bytes()` (the inserted bytes, as the undo and change-log
  bounds count). Entries count every bump, empty ones included.
- **Order with the other per-change work.** The push happens after the text is replaced and the revision
  bumped, next to `anchors.apply_change`. A panic before it leaves the document unchanged, because the
  committed path is atomic up to the text swap, as today.

## Reference Invariants

- **INV-TXN.** Unchanged: the ring observes transactions and adds no path.
- **INV-ANCHOR.** `EditsSince::map` is the store's byte rule. Acceptance criterion 2 ties them with a
  property test.
- **INV-FAIL-BOUNDED.** The ring is bounded, and passing the bound degrades to the span.
- **INV-ASYNC-ORDER / D-080.** A `Behind` diagnostics set is still never stored before it is carried to
  `Current`.
- **INV-QUERY-SNAPSHOT.** `EditsSince` is immutable shared data, like a snapshot.
- **INV-PLUGIN-NO-CORE.** The API is not exposed to plugins.
- **Introduced (proposed, Q4).** "`edits_since(b)` composes": applying its lists to the text at `b` gives
  the current text, for every `b` it answers. This could be a new ID (`INV-EDITS-SINCE`) or a clause under
  INV-TXN, guarded by acceptance criteria 1 and 2.

## Failure modes & Recovery

- **The ring does not cover R** (a macro of more than 256 transactions during one conversion, or a paste over
  1 MiB). The span carry runs, as today, and is counted (see Observability).
- **A bug in the ring** (a missing entry). Composition breaks: the debug assertion on contiguity fires, and
  the property test fails. In release the carry would be wrong until the next publish, the same exposure as
  today's fallback.
- **Undo restore** (P5). The diagnostic is dropped where nvim restores it. This is recorded, and it is the
  store's existing deviation.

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
  whether or not a language server is attached, unless Q2 picks opt-in.
- The ring adds a fourth record of the edits until Q5's slice removes `line_starts_before`'s copy.
- P5 (undo restore inside the span) stays a deviation. Fixing it would need nvim's extmark undo, which is a
  change to the anchor store and undo together and out of scope.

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

1. **Core:** the ring, `Document::edits_since`, `EditsSince::map`, and the property and unit tests
   (acceptance criteria 1-3). Only `crates/core` changes.
2. **LSP:** the diagnostics carry, with the inside replay, the outside span and the `None` fallback.
   Acceptance criteria 4-8, `docs/design/lsp.md`, and `spec/PRD.yaml` F-014. It touches
   `apps/tui/src/lsp/protocol.rs` and `apps/tui/src/app/lsp_coordinator/diagnostics.rs`, so it lands after
   #2418.
3. **Optional (Q5):** `line_starts_before` reads the ring and drops its own clone (`crates/core` only).

Slices 1 and 2 can be one PR (one feature, about 400 lines).

## Spec updates the implementation will make

| File | Change |
| --- | --- |
| `spec/PRD.yaml` | F-014's comment block (the `#2355` lines, `:1182-1184`) gains `#2428`: a set is carried through each edit made during its conversion. No new acceptance criterion is needed unless the maintainer wants one stated; the parity line about extmarks already covers it |
| `spec/capabilities.yaml` | None. `CAP-EDIT-CORE` (Document/Transaction) and `CAP-DIAGNOSTICS` already cover it |
| `spec/config-schema.yaml` | None. The bound is a constant, not an option (Q2) |
| `docs/invariants/reference-invariants.md` | INV-ASYNC-ORDER's `Rebase` sentence names `Document::edits_since` as the carry's source. A new `INV-EDITS-SINCE` entry, or a clause in INV-TXN (Q4) |
| `spec/DECISIONS.md` | D-094 becomes decided, with the slices in its Rollout |
| `spec/CONTEXT.md`, `docs/rfc/README.md` | D-094 moves from open to decided; this RFC moves to `accepted/` |
| `docs/design/lsp.md` | The deviation narrows to P5; § Carried through the edits names the ring |
| `docs/parity/neovim.md` | Only if the deviation is listed there (at `dcadf40a` it is recorded in `lsp.md` only) |

## Open questions

- **Q1. Do it, or leave it (D0)?** Recommended: do it (A), in v0.2.16 with #2428 if the maintainer counts it
  as a fix of a recorded deviation under the freeze, else in v0.2.17. D0 is defensible: the defect is a wrong
  position within one conversion, healed by the next publish.
- **Q2. Always on, or opt-in?** Recommended: always on with constants (256 entries, 1 MiB). It is simpler
  and has one behaviour for every document, at a measured negligible time cost. Opt-in, as the journal's
  `record_changes` works, would cost nothing for documents with no server, but it adds a switch that a later
  reader (C9, C11) would have to turn on too.
- **Q3. A diagnostic inside the span that the replay drops: drop, or map again by its published range?**
  Recommended: drop. That is the store's rule and nvim's `invalid`. Mapping it again would put P3's L0 on
  `bb`, which is today's wrong answer.
- **Q4. The new rule's home:** a new `INV-EDITS-SINCE`, or a clause in INV-TXN? Recommended: a clause in
  INV-TXN, enforced by the property test. It is a property of the transaction log, not a new boundary.
- **Q5. Move `line_starts_before` onto the ring in this work (slice 3), or file it?** Recommended: file it
  for the next milestone. It removes the duplicate clone but touches RFC-0042's carry, and slices 1 and 2
  stand without it.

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
