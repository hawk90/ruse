---
doc: rfc
project: ruse
title: "RFC-0044: Incremental didChange: diff the last-sent text, fall back to full text on any doubt"
summary: >
  ruse sends the whole document in every `textDocument/didChange`, built and serialized on the main loop
  each frame the revision changes. On a one-character edit that is a 2.16 MB frame and 2.0-4.6 ms for a
  2 MiB buffer, and a 103 MB frame and 107-354 ms for 100 MB (measured, § Premise). D-080 Q6 gave #1020 a
  design of its own. This RFC decides four things. (1) Where the change comes from: a common prefix/suffix
  diff of the text last sent against the current text, so no edit history is added to the core. (2) How
  incremental frames meet D-079's coalescing writer: send an incremental change only when no `didChange`
  for the document is still queued, and otherwise send full text, which replaces every queued one.
  (3) Position encoding: UTF-16 stays, and negotiation is a follow-up. (4) The server's view: the
  `'endofline'` strip and the lossy UTF-8 view, with snapping rules and a full-text fallback. It also adds
  a kill-switch and a differential test.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/lsp.md
  - ../../design/scheduler.md
  - ../../design/query-and-snapshot.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0039-query-layer-and-snapshots.md
  - ../accepted/RFC-0042-buffer-storage.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
---

# RFC-0044: Incremental didChange: diff the last-sent text, fall back to full text on any doubt

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** proposed. D-085 is open.
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-12
- **Decision link:** [D-085](../../../spec/DECISIONS.md) (open). It would amend D-079's "LSP out 32 MiB with
  `didChange` coalescing" line. It answers D-080 Q6 ("#1020 gets its own design") without firing D-080's
  "#1020's own design adds an edit history" trigger.
- **Issues:** #1020 (closes). Touches #783, #1021, #1015 and #911. Files a follow-up for `positionEncoding`
  negotiation.

## Summary

Today every revision of the focused buffer reaches its language server as the whole text. A key on a 2 MiB file
serializes 2.16 MB on the main loop. This RFC keeps, per open document, the server's view as last sent: the
`DocumentSnapshot` (an `Arc`, no copy) and its `'endofline'` flag. On a revision change, the coordinator
finds the single changed span by trimming the common prefix and suffix, the same method the tree-sitter cache
uses to derive its `InputEdit` (`highlight/cache.rs:297`). It compares in 4 KiB chunks, which is memcmp-speed:
0.07-0.09 ms at 2 MiB and about 5 ms at 100 MB. It sends that span as one ranged content change, in UTF-16
positions, when the server declared `textDocumentSync.change = Incremental`.

Full text is still sent in these cases:
- the server declared Full;
- `initialize` has not been answered;
- a `didChange` for the document is still queued in the writer, and the full text then replaces it;
- the span is at least half the text;
- the document holds a lone `\r`;
- the kill-switch `RUSE_LSP_SYNC=full` is set.

`didOpen` stays full. No core API, persisted state or crate is added.

## Motivation / Problem

### 1. Premise: why full sync exists, and what it costs (on `main` `e21c5dc2`)

**Why it is full today.** Slice 1 of the LSP design shipped "full-document `didChange`"
(`docs/design/lsp.md:142`, `:202`) as the simplest correct sync. Incremental `didChange` is listed under
*Later* (`lsp.md:301`). Two later decisions build on full text:

- **D-079's writer (`DECISIONS.md:1411`, "LSP out 32 MiB with `didChange` coalescing"; `lsp.md:58-63`;
  `lsp/writer.rs:7`, `:193`).** The out-lane is bounded at 32 MiB. A full-text `didChange` replaces a queued
  one for the same document. The pre-`initialize` queue does the same (`lsp/client.rs:43-46`, `:221`). So a
  server that stops reading costs at most one copy of each document, not one per key. Coalescing is sound
  only because a full text supersedes every earlier change. `coalesce_key` already exempts a ranged change
  (`writer.rs:191-192`), but nothing sends one.
- **D-080 (`DECISIONS.md:1492-1493`, RFC-0039 Q6).** The incremental design was not folded into the query
  layer, and the journal's change log (`change_log.rs:1-13`) was ruled out as its source. That log has a
  single consumer, is off unless a journal records, and is dropped to a checkpoint past its cap.

**Where the cost lands.**
- `LspCoordinator::sync_focused` (`app/lsp_coordinator/sync_poll.rs:268`) runs in the paint pass.
- It builds `String::from_utf8_lossy` of the buffer (`:323`). This borrows when the text is valid UTF-8, and
  allocates a copy otherwise.
- `did_change_params` copies the text into a `serde_json::Value` (`lsp/protocol.rs:133`).
- `codec::write_message` serializes it with `to_vec` and copies it again into the frame (`codec.rs:16-21`).
- The writer thread writes the whole frame, and the server parses and replaces its copy.
- Under load, `sample` showed the main thread in `Painter::paint → ingest_pass →
  LspCoordinator::sync_focused → LspClient::did_change` on every key of `pty_lsp_writes`' 2 MiB file
  (#2070, comment of 2026-12-11).

**Measured** (probe in § Appendix):
- Setup: release build, serde_json 1.0.157 (the workspace's pin), and the same framing as `codec.rs`. The text
  is a synthetic Rust-like line with `é` and `🦀`, repeated. The edit is a one-character insert.
- Each figure is the median of 31 runs (2 MiB) or 5-9 runs (100 MB). Three runs were taken on a shared macOS
  host at load average 74-91, so the ranges are wide.

| Buffer | Path | Frame bytes | Main-loop time |
| --- | --- | --- | --- |
| 2 MiB | full text (today) | 2,159,629 | 2.0-4.6 ms |
| 2 MiB | one ranged change, bytewise diff (as `highlight/cache.rs:297`) | 251-253 | 0.79-1.27 ms |
| 2 MiB | one ranged change, 4 KiB-chunk diff | 251-253 | 0.10-0.11 ms (diff 0.07-0.09) |
| 100 MB | full text (today) | 102,970,575 | 107-354 ms |
| 100 MB | one ranged change, bytewise diff | 253-255 | 32-57 ms |
| 100 MB | one ranged change, 4 KiB-chunk diff | 253-255 | 4.5-8.1 ms (diff 4.6-6.7) |
| 100 MB | memcmp of two equal texts (the floor of any diff) | — | 3.6-5.0 ms |

The full path's time excludes two costs: the writer thread's pipe write of the same bytes, and the server's
parse. Both are proportional to the frame. No LSP path checks file size: RFC-0026's large-file profile does not
mention LSP, so a 100 MB file pays the full row on every key.

### 2. What other editors do [cited]

Neovim v0.12.7 (the pinned oracle, `spec/parity/upstreams.yaml:82`):
- It reads `textDocumentSync.change` and treats it as None when absent (`runtime/lua/vim/lsp/_changetracking.lua:66-72`).
- It downgrades Incremental to Full when `flags.allow_incremental_sync` is false, which is a per-client
  kill-switch that defaults to true.
- It keeps a copy of the previous lines per client group (`state.lines`, `:87-125`). It computes one change
  from the `on_lines` line range, narrowed by `sync.compute_diff` within the first and last changed lines.
- Changes are queued per buffer under `debounce_text_changes` (`pending_changes`, `:34`, `:369`).
- It advertises `general.positionEncodings = {'utf-8', 'utf-16', 'utf-32'}` (`protocol.lua:347`).

So nvim also holds the previous text and diffs it; it only narrows the diff with the edited line range it gets
from `on_lines`.

### 3. The problem

The decisions needed are:
1. The source of the change.
2. How ranged frames coexist with a coalescing, bounded writer, and what to send before the server's sync
   kind is known.
3. The position encoding.
4. How to reproduce exactly the text the server holds: the `'endofline'` strip (`sync_poll.rs:316-322`) and
   the lossy UTF-8 view.

A wrong range does not fail loudly. The server's copy silently diverges, and every later diagnostic, edit and
completion is computed against the wrong text.

## Decision criteria (fixed before the options)

1. **Hot-path payload:** bytes built, serialized and written per keystroke on a 2 MiB buffer.
2. **Main-loop cost:** time per synced revision at 2 MiB, and at 100 MB, compared with the 8 ms ingest budget
   (D-079) and D-083 slice 1's rule of no whole-buffer scan on the key path.
3. **Correctness under coalescing:** the server's copy equals the buffer's server view after every send. This
   must hold when frames are queued, coalesced, refused (degrade) or held before `initialize`, and across undo,
   redo, `:e!`/reload replacement and `'endofline'` flips.
4. **Reversibility:** whether it adds a core API, persisted state, a dependency or a protocol commitment, and
   whether a kill-switch can return to today's behaviour at runtime.
5. **Fit with D-080 and D-083:** whether it fires D-080's re-evaluation, and whether it survives D-083's
   block store (slices 4 and 6).

## Options

### Decision 1: where the change comes from

**A. Diff the last-sent view against the current one (recommended).**
- *How it works:* the coordinator keeps the last-sent `DocumentSnapshot`, which is an `Arc` of the text with
  its line index (D-080 slice 1), plus the `'endofline'` flag it was sent with. On a revision change it
  trims the common prefix and suffix of the two views and sends one change.
- *Payload:* one change. Two distant edits within one frame, such as a `:s` over a range, a format or a
  multi-cursor edit, become one change spanning both, up to the size rule in § R1.
- *Cost:*
  - Time: memcmp-speed scan (table above).
  - Memory: it pins one older text, only between an edit and the next sync. That is the same revision the
    tree-sitter cache already pins (`highlight/cache.rs:49-52`), so it usually costs nothing extra.
- *Reversible:* yes. No core change, nothing persisted, and the kill-switch exists.
- *D-079:* only the coalescing line (Decision 2).
- *D-080:* adds no edit history, so its trigger does not fire. It reuses its snapshot and line index.
- *D-083:* this is a whole-text compare on the per-revision path. It is less work than the full send it
  replaces, which D-083 already names as a `Document::bytes()` escape hatch. With D-083's blocks (slice 4),
  equal `Arc` blocks compare by pointer, so the diff becomes O(blocks).

**B. A frontend edit log.**
- *How it works:* the coordinator collects each revision's `EditList` from a new core accessor.
- *Core work:* today the Document keeps up to 32 recent lists only for its line-start carry, and the next line
  read consumes them (`document.rs:106-109`, `:1048-1051`). B needs a second, per-consumer copy, with an
  overflow rule (fall back to full). It must also cover every path that bumps a revision: undo, redo,
  chronological moves, `U`, `Document::replacing`.
- *Payload:* exact; one change per edit.
- *Ordering:* one list's edits, sent in descending position, stay valid in sequence.
- *Positions:* a later list's positions are in an intermediate text that no longer exists. Their UTF-16
  columns need either that text (pin a snapshot per revision, or replay) or an edit-list composition back to
  the last-sent text (new core code).
- *Cost:*
  - Time: O(edits × line), no scan.
  - Memory: one log per synced document.
- *Reversible:* medium. It is a core API, though plain data that D-039 allows.
- *D-080:* fires its trigger ("#1020's own design adds an edit history (then rebase through edits)").

**C. A revision-addressable edit history in the core**, shared with D-080's rebase and D-083 slice 6
(`InputEdit` from edits).
- *Payload:* exact.
- *Cost:* the largest change. It needs its own RFC and the D-080 re-evaluation, and it stores history across
  documents.
- *Reversible:* low, because consumers start depending on it.
- *Hot path:* fixes it no better than A at 2 MiB (0.1 ms against about 0.0 ms).

### Decision 2: the writer's coalescing, and before `initialize`

**2a. Never coalesce ranged changes.** This is what `coalesce_key` does today.
- Each key queues about 250 bytes, in order.
- A server that stops reading fills 32 MiB (about 130,000 keys) and the client degrades for the session.
  Today such a server holds one copy per document and degrades only on a large burst.
- Correct, but it trades bounded memory per document for a growing queue.

**2b. Merge to full (recommended).** Two rules:
- A ranged change is sent only when no `didChange` for its document is queued, either in the writer or in the
  pre-`initialize` list. Otherwise the client sends the full text.
- A full-text `didChange` removes every queued `didChange` for its document, ranged or full. Today it
  removes only a queued full one.

Why it is sound:
- A full text supersedes all earlier changes, and versions still rise.
- An unqueued earlier change has already been taken by the writer thread, so order is kept.
- A race where the writer takes the queued frame between the check and the push only makes the client send
  full text where a ranged change would have done.

Cost and effects:
- One full serialization when the server falls behind, which is exactly when it is slow anyway.
- The per-document bound stays one full copy plus nothing else.
- D-079's line is amended (D-085); its budget is unchanged.

**Before `initialize`, 2b-i (recommended):** send full text, as today. The sync kind is unknown until the
reply, and the pre-`initialize` list then holds `didOpen` plus at most one full `didChange`. The first change
after the reply diffs against that full text. **2b-ii:** hold changes until the reply and diff from the
`didOpen` text. This saves one full frame per document, once per session, but needs a deferred queue.

### Decision 3: position encoding

**3a. UTF-16 only (recommended).**
- This is today's behaviour. `LineStarts` and `byte_to_lsp_pos` already count UTF-16 units, with each
  ill-formed sequence as one U+FFFD unit (`lsp/model.rs:107-160`).
- A ranged change needs at most two columns, each O(line).
- No effect on other mappings.

**3b. Negotiate `general.positionEncodings` (`utf-8` first, as nvim does) and honour the server's
`positionEncoding`.**
- UTF-8 columns are byte offsets, so they are cheaper and exact on invalid bytes.
- But the encoding becomes a per-client parameter of every mapping: diagnostics, hover, goto, every edit
  kind, completion.
- One missed site corrupts edits.
- This is broader than #1020. Recommended as a follow-up issue, with a test that runs each mapping under both
  encodings.

### Decision 4: the server's view (`'endofline'`, invalid UTF-8, line breaks)

The server holds `from_utf8_lossy(view)`, where `view` drops the final `\n` when `'endofline'` is off. Three
hazards follow:
- A prefix/suffix boundary can fall inside a UTF-8 sequence, or between `\r` and `\n`. LSP cannot address the
  latter: "a position … that denotes `\r|\n`" is invalid (nvim `sync.lua:1-20`).
- An edit next to an ill-formed sequence can change how the unchanged bytes decode. For example, inserting
  `\x82\xAC` after a lone `\xE2` turns U+FFFD into `€`.
- LSP counts a lone `\r` as a line break, but ruse's mapping counts only `\n` (`model.rs:110-114`). Positions
  after a lone `\r` are off on any path, but full text heals the server's copy and ranged changes would not.

**4a. Full text whenever either view is not valid UTF-8.**
- Simple, but it needs a validity check per revision. That costs O(n) unless tracked, as the check inside
  `from_utf8_lossy` already is.
- A file with one invalid byte never gets incremental sync.

**4b. Snap the span, then decide (recommended).**
- Diff the two *views*, not the buffers, so an `'endofline'` flip is just an edit at the end.
- Widen the span outward to UTF-8 boundaries, and out of any `\r\n` pair.
- If the lines the span touches hold an ill-formed sequence, widen it to whole lines. A `\n` is never part of a
  multibyte or ill-formed subpart, so whole lines decode the same way alone as in the full text. The inserted
  text is then the lossy decode of those lines, and the columns come from the existing lossy-aware counter.
- A document with a lone `\r` gets full text. The flag is set by the scan on every full send, including
  `didOpen`. A ranged send checks only the inserted bytes and the byte on each side of the span. Once set,
  the flag clears only at the next full send's scan.

**4c. Map lossy offsets through the whole text.** Rejected: it needs an O(n) decode on every send, and it is
the hardest option to get right.

### Summary

| Criterion | 1A diff | 1B frontend log | 1C core history |
| --- | --- | --- | --- |
| Payload (2 MiB, one key) | ~250 B | ~250 B | ~250 B |
| Main loop, 2 MiB | 0.10 ms | ~0 (+ log upkeep) | ~0 |
| Main loop, 100 MB | ~5 ms (memcmp floor 3.6-5.0) | ~0 | ~0 |
| Correct under coalescing | with 2b | with 2b | with 2b |
| Core API added | none | yes | yes, large |
| D-080 trigger | no | fires | fires |
| Under D-083 blocks | O(blocks) by pointer | unchanged | unchanged |
| Reversible | kill-switch, revert one PR | revert core + TUI | RFC-sized |

## Recommendation

- **Decision 1: A.** Diff the last-sent view with a 4 KiB-chunk compare. It takes the 2 MiB key from 2.0-4.6
  ms and 2.16 MB to 0.1 ms and about 250 B, with no core change. At 100 MB it replaces 107-354 ms with about
  5 ms. That is inside the 8 ms budget but not free, so it is a re-evaluation trigger (below). B and C are what
  D-083 slice 6 or a D-080 rebase-through-edits would justify. They are not needed to remove today's hot path.
- **Decision 2: 2b with 2b-i.** Ranged only when nothing is queued for the document; a full send replaces every
  queued change; full text before `initialize`. Amends D-079's coalescing line; the bound is unchanged.
- **Decision 3: 3a.** UTF-16 now; `positionEncoding` negotiation is a follow-up issue.
- **Decision 4: 4b.** Diff the views, snap to UTF-8 and `\r\n` boundaries, widen to whole lines around an
  ill-formed sequence, and send full text while the document holds a lone `\r`.

## Guide-level explanation

Nothing changes for the user except speed: a key on a large file no longer costs a whole-file `didChange`.
`:checkhealth`'s LSP section shows, per server, the negotiated sync kind and the counts of ranged and full
`didChange` sends, with the reason for each full send. `RUSE_LSP_SYNC=full`, read at startup, restores
today's behaviour for one release. It is the counterpart of nvim's `flags.allow_incremental_sync = false`.

## Reference-level explanation

### R1. The coordinator

Each `lsp_docs` entry grows from `(uri, version, rev)` to also hold `sent: Option<Sent>`, where
`Sent { snap: DocumentSnapshot, eol: bool, lone_cr: bool }`.

On a revision change:
1. Build the new view.
2. Ask the client for the sync kind and whether a change for the URI is queued.
3. If the kind is Incremental, nothing is queued, the kill-switch is off, `sent` is `Some` and
   `!sent.lone_cr`, compute the span (R2).
4. If the new text of the span is less than half of the new view, send one ranged change. Otherwise send full
   text.

`sent` is replaced after every send, ranged or full. `forget_buffer` drops it, as it drops the entry today. A
document that is not focused keeps its `sent`. If it was edited meanwhile, the next sync diffs from it, which is
still exact. #783's didClose and re-open path must reset `sent` with the entry.

### R2. The span

```rust
// illustrative
let (a, old_end, new_end) = common_span_chunked(old_view, new_view); // 4 KiB slice compares, then bytes
let (a, old_end, new_end) = snap(old_view, new_view, a, old_end, new_end); // UTF-8 boundary; not inside \r\n;
                                                                           // whole lines around ill-formed bytes
let start = lsp_pos(old_view, a);      // LineStarts of sent.snap + lossy-aware UTF-16 column, O(line)
let end   = lsp_pos(old_view, old_end);
let text  = String::from_utf8_lossy(&new_view[a..new_end]);
```

The span is one range in the text the server holds, so it is valid on its own. A step produces only one
change, so the ordering rule ("each range is relative to the text after the previous change") is satisfied
trivially. `common_span_chunked` is shared with `highlight/cache.rs`'s `input_edit`, which gets the same
speed-up (0.8-1.3 ms to 0.07-0.09 ms at 2 MiB, per the bytewise and chunked diff rows above).

### R3. The client and writer (raw protocol stays in `lsp/`, #1015)

- `initialize`'s result is read for `textDocumentSync`, in either the number form or the object form's
  `change`, into `SyncKind { None, Full, Incremental }` inside `lsp/`.
- Absent and `None` keep today's behaviour (full text is sent). This is Open question 1.
- `LspClient::did_change` takes a `Change::{Full(text), Range { start, end, text }}` built by the coordinator
  from bytes. The JSON shape is built in `protocol.rs`.
- The writer tags every `didChange` frame with its URI.
- `Writer::has_queued_change(uri)` answers rule 2b.
- A full frame removes every queued frame with that tag.
- The pre-`initialize` list follows the same rule.

### R4. Tests (slice 1)

- **Unit tests** of the span: multi-edit steps (a `:s`-like two-site change), multibyte and astral columns,
  CRLF text with an edit next to `\r\n`, an ill-formed byte next to the edit, an `'endofline'` flip, undo and
  redo, and a whole-buffer replace (`:e!`) that falls back to full by the size rule.
- **A proptest:** random edits, undos and eol flips over text drawn from ASCII, `é`, `🦀`, `\r\n` and lone
  invalid bytes.
  - It applies each ranged change to `lossy(old_view)` with an *independent* position decoder. That decoder
    is written in the test and follows the LSP rules, including `\r` and `\r\n` line breaks.
  - It checks the result equals `lossy(new_view)`.
- **Writer tests:** a ranged frame is never dropped; a full frame removes queued ranged and full frames for its
  URI only; `has_queued_change` across the race.
- **The differential test:** a scripted server applies every received change to its own copy and compares it
  with the buffer after the run. It uses the fake-server pattern of `client.rs`' tests and
  `tests/pty_lsp_writes.rs`, or #911's peer if that has landed first. It runs once announcing Incremental and
  once announcing Full; the Full server must receive only full text.
- **Existing tests stay unchanged.** `pty_lsp_writes`' 2 MiB file and `client.rs`' coalescing tests run
  against a server announcing `{}`. Under Open question 1 that still means full text, so they keep their
  meaning.

## Reference Invariants

- INV-TXN (`reference-invariants.md`): unchanged. The sync reads snapshots and never mutates.
- INV-QUERY-SNAPSHOT: unchanged. The held `sent` is an immutable snapshot.
- INV-FAIL-BOUNDED: the writer's 32 MiB bound and the per-document memory (one full copy) are kept by 2b.
- INV-TRUST-1: unchanged. Nothing is sent for an untrusted file, and `sent` is never created for one.
- New behaviour, recorded in D-085 rather than as a new INV: after each `didChange` the server's copy equals
  `lossy(view)` at the sent version. The differential test and the proptest are its evidence.

## Failure modes & Recovery

| Failure | Effect | Recovery |
| --- | --- | --- |
| A span bug | The server's copy diverges silently | The proptest and differential test; the kill-switch; any full send resynchronizes |
| A server mis-applies ranged changes | Wrong diagnostics | `RUSE_LSP_SYNC=full`; report |
| Writer full | Degrade, as today (D-079) | Unchanged |
| A lone `\r` | Full sends while present | None needed |
| Server restarts (#963) | New `didOpen`, `sent` reset | Unchanged path |

## Security impact

None new. The same text reaches the same server, in smaller pieces. Trust gating (INV-TRUST-1) is unchanged.

## Performance impact

- At 2 MiB a key costs about 0.1 ms and about 250 B, against 2.0-4.6 ms and 2.16 MB.
- At 100 MB it costs about 5 ms, against 107-354 ms plus a 103 MB pipe write and server parse.
- The diff speed-up also applies to the tree-sitter cache's `input_edit`.
- Memory is unchanged in the steady state. One older revision is pinned between an edit and the next sync, the
  same one the highlighter pins.

## Compatibility & Migration

LSP 3.x requires servers to accept the kind they declare. Servers declaring Full or nothing see no change. No
config key, persisted state or crate is added. The kill-switch environment variable is temporary and is
removed one release after slice 1, as `RUSE_SCHED=tick` was for RFC-0038.

## Observability

- Counters per client: ranged sends, full sends by reason (`kind_full`, `before_ready`, `queued`,
  `wide_span`, `lone_cr`, `kill_switch`, `no_sent`) and bytes sent. They are shown in `:checkhealth`'s LSP
  section next to the lanes.
- A debug event `lsp.sync_full {reason}` is logged once per reason per document.

## Alternatives

1B, 1C, 2a, 2b-ii, 3b, 4a and 4c are covered under § Options. A per-key debounce (#1021) is complementary: a
debounced sync diffs across several revisions and sends one change.

## Rejected approaches

- **Reusing the journal's change log:** D-080 Q6. It has a single consumer, is off unless a journal records,
  and drops its contents.
- **Mapping lossy offsets through the whole text (4c):** O(n) per send.
- **Never coalescing (2a):** a non-reading server grows the queue to the degrade bound one key at a time.

## Trade-offs

A whole-text compare stays on the per-revision path, about 5 ms at 100 MB. In exchange there is no new history.
Two distant edits within one frame are sent as one wider change; the size rule caps this at a full send.

## Re-evaluation conditions

- D-083's block store lands (slice 4): the diff should compare blocks by pointer. If slice 6 (`InputEdit` from
  edits) lands, switch to that edit source (1B or 1C) for both consumers.
- The diff shows above ~1 ms a frame on a normal file in a profile (D-080's threshold), or a large-file
  workload becomes a goal (RFC-0026's trigger).
- D-080 adopts rebase-through-edits: share that history (1C).
- A server is reported wrong under ranged sync, or the kill-switch is needed in practice.
- #1021's debounce or a remote LSP (C-AGENT) changes when or where changes are built.
- The `positionEncoding` follow-up lands: the span's columns use the negotiated encoding.

## Slices

| # | Issue | Milestone | Content | Closes / touches |
| --- | --- | --- | --- | --- |
| 1 | #1020 | v0.2.14 | R1-R4: sync kind read, held view, chunked span with snapping, writer rule 2b, kill-switch, counters, tests; `lsp.md` updated; `input_edit` shares the chunked span | closes #1020; touches #783 (resets `sent` on its didClose/re-open), #1015 (raw values stay in `lsp/`), #911 (peer, if landed) |
| 2 | follow-up (filed at acceptance) | next milestone | `general.positionEncodings` negotiation; every mapping parameterized; both encodings under test | — |

#1021 (debounce) and #783 (unfocused sync, `didClose`) are independent. Whichever lands second adapts to the
held `sent`.

## Open questions

1. **A server that declares no `textDocumentSync`, or `None`:** keep sending full text (today, recommended for
   slice 1), or send nothing (the LSP default, as nvim does)? Sending nothing is a behaviour change for servers
   that omit the field, so it is recommended as its own issue.
2. **The size rule's threshold** (half the text): or always ranged unless the span is the whole text?
   Recommended: half, because the bytes are similar and the server does less work on a full replace.
3. **The kill-switch:** an environment variable for one release (recommended, as `RUSE_SCHED=tick`), or a
   config key `lsp.sync`, which would need a `spec/config-schema.yaml` entry?

## D-record draft

See D-085 in `spec/DECISIONS.md`. It is open until accepted.

## Appendix: the probe

A standalone release binary depending only on serde_json 1.0.157. Abridged:

```rust
// illustrative
fn full(text: &[u8]) -> usize {           // today: lossy + json! copy + to_vec + frame
    let t = String::from_utf8_lossy(text);
    let msg = json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{
        "textDocument":{"uri":"file:///big.rs","version":2},"contentChanges":[{"text": &*t}]}});
    let mut f = Vec::new(); write_message(&mut f, &msg); f.len()
}
fn diff_chunked(old: &[u8], new: &[u8]) -> (usize, usize, usize) {
    const C: usize = 4096;
    let max = old.len().min(new.len());
    let mut p = 0;
    while p + C <= max && old[p..p + C] == new[p..p + C] { p += C; }
    while p < max && old[p] == new[p] { p += 1; }
    let mut s = 0;
    while s + C <= max - p && old[old.len()-s-C..old.len()-s] == new[new.len()-s-C..new.len()-s] { s += C; }
    while s < max - p && old[old.len()-1-s] == new[new.len()-1-s] { s += 1; }
    (p, old.len() - s, new.len() - s)
}
// incremental: diff_chunked, two (line, UTF-16 column) positions via a line-start binary search,
// json! of one ranged change, the same framing. Text: the line
// `    fn frobnicate(&mut self, x: usize) -> Option<"str"> { self.map.get(&x).cloned() } // héllo 🦀`
// repeated to 2 MiB and to 100 MB; one `x` inserted at the middle and 10 bytes from the end.
```
