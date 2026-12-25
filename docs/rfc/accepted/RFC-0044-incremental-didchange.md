---
doc: rfc
project: ruse
title: "RFC-0044: Incremental didChange: diff the last-sent text, queue ranged changes to a cap, build any full text off the loop"
summary: >
  ruse sends the whole document in every `textDocument/didChange`, built and serialized on the main loop
  each frame the revision changes. On a one-character edit that costs a 2.16 MB frame and 2.0-4.6 ms for a
  2 MiB buffer, and a 103 MB frame and 107-354 ms for 100 MB (measured, § Premise). D-080 Q6 gave #1020 its
  own design. This RFC decides five things:
  (1) the change source: a common prefix/suffix diff of the text last sent against the current one, bounded
  later by an O(1)-per-edit dirty-span hint from the core;
  (2) the writer: ranged changes queue per document up to a byte cap, and past the cap collapse into one full
  text that the writer thread serializes when it takes the frame;
  (3) the encoding: UTF-16, with negotiation as a follow-up;
  (4) the server's view: the `'endofline'` strip, the lossy UTF-8 decode and line breaks, snapped in both the
  old and the new text;
  (5) the lifetime of the held text.
  It also adds a kill-switch and a stalled-server and differential test. Revision 7, after five independent
  reviews. Accepted 2026-12-12 by the maintainer (D-085).
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/lsp.md
  - ../../design/scheduler.md
  - ../../design/query-and-snapshot.md
  - ../../design/remote-runtime.md
  - ../../design/health-check.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0039-query-layer-and-snapshots.md
  - ../accepted/RFC-0042-buffer-storage.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
---

# RFC-0044: Incremental didChange: diff the last-sent text, queue ranged changes to a cap, build any full text off the loop

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-085 decided (design). Accepted 2026-12-12 by the maintainer, with Q1-Q4 decided by
  the maintainer. Revision 7, after five independent reviews and the maintainer's user-first direction
  ([§ Changes since review](#changes-since-review)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-12
- **Decision link:** [D-085](../../../spec/DECISIONS.md) (decided (design)). It amends D-079's "LSP out 32 MiB with
  `didChange` coalescing" line. It answers D-080 Q6 ("#1020 gets its own design") without firing D-080's
  "#1020's own design adds an edit history" trigger (§ Options 1D argues why).
- **Issues:**
  - Closes #1020.
  - Touches #783, #1021, #1015, #911 and #963.
  - Follow-ups filed at acceptance: #2307 (slice 2, the 1D hint), #2308 (slice 3, `positionEncoding`
    negotiation) and #2309 (requests sent before `initialize` answers).

## Summary

Today every revision of the focused buffer reaches its language server as the whole text. A key on a 2 MiB file
serializes 2.16 MB on the main loop.

**What is kept.** Per open document and client, ruse keeps the server's view as last sent: the frame's
`DocumentSnapshot` (an `Arc`; the render pass already takes it) and the `'endofline'` flag it was sent with.

**What is sent.** When the revision or the flag changes, the coordinator finds the single changed span by
trimming the common prefix and suffix. It compares 4 KiB chunks, which costs 0.07-0.09 ms at 2 MiB and about
5 ms at 100 MB. It snaps the span so that both texts decode the same way outside it, and sends one ranged
change in UTF-16 positions when the server declared `textDocumentSync.change = Incremental`. A second slice
adds a dirty-span hint to the core: two integers per revision, updated in O(1) per edit. With it the compare
runs only inside the span (under 1 µs), and no whole-text compare remains on the key path.

**The writer.** Ranged changes queue in order, up to a per-document byte cap of `min(full text, 1 MiB)`. Past
the cap, every queued change for the document collapses into one *deferred* full text: an `Arc` snapshot that
the writer thread serializes when it takes the frame. So the main loop never builds a full `didChange`.

**Before `initialize` answers,** changes are not sent at all. `end_pass` syncs again in the pass the reply
arrives, diffing from the `didOpen` text.

**A degraded or ended client** gets no sync at all: no text is built for it.

**Full text is still sent when:**
- the server declares Full, None or nothing (a defensive choice, so an unknown server still gets the text;
  see Q1);
- the inserted bytes are at least half the new text's bytes;
- the document holds a lone `\r`;
- no last-sent text is held;
- the in-session heal is due, and something was sent ranged since the last full text (R7). It is due after
  a save. It is also due once 500 ranged changes have been sent, and then fires at the next sync or before
  the next request to that server for that document, whichever comes first;
- the kill-switch `RUSE_LSP_SYNC=full` is set.

`didOpen` stays full. Like every full text, it is built off the loop. No persisted state and no crate are
added.

## Motivation / Problem

### 1. Premise: why full sync exists, and what it costs (on `main` `e77643e2`)

**Why it is full today.** Slice 1 of the LSP design shipped "full-document `didChange`"
(`docs/design/lsp.md:142`, `:202`; F-014 in `spec/PRD.yaml:1079`) as the simplest correct sync. Incremental
`didChange` is listed under *Later* (`lsp.md:301`). Two later decisions build on full text:

- **D-079's writer** (`DECISIONS.md:1411`, "LSP out 32 MiB with `didChange` coalescing"; `lsp.md:58-63`;
  `lsp/writer.rs:7`, `:193`).
  - The out-lane is bounded at 32 MiB.
  - A full-text `didChange` replaces a queued one for the same document, and so does the pre-`initialize`
    list (`lsp/client.rs:43-46`, `:221`).
  - So a server that stops reading costs at most one queued copy of each document.
  - Coalescing is sound only because a full text supersedes every earlier change.
  - `coalesce_key` already exempts a ranged change (`writer.rs:191-192`), but nothing sends one.
- **D-080** (`DECISIONS.md:1492-1493`, RFC-0039 Q6) kept the incremental design out of the query layer. It
  ruled out the journal's change log (`change_log.rs:1-13`) as the source: that log has one consumer, is off
  unless a journal records, and is dropped to a checkpoint past its cap.

**Where the cost lands.** The full send runs in the paint pass's `ingest_pass`, through `begin_pass` and
`sync_focused` (`app/lsp_coordinator/sync_poll.rs:96`, `:268`):
- `String::from_utf8_lossy` of the view (`:323`) borrows when the text is valid UTF-8 and copies when it is
  not.
- `did_change_params` copies the text into a `serde_json::Value` (`lsp/protocol.rs:133`).
- `codec::write_message` serializes it with `to_vec` and copies it into the frame (`codec.rs:16-21`).
- The writer thread pops the frame and then writes it all (`writer.rs:75`, `:114`, `:175`). The server then
  parses it and replaces its copy.
- Under load, `sample` showed the main thread there on every key of `pty_lsp_writes`' 2 MiB file (#2070,
  comment of 2026-12-11).

**Measured.** The probe is in § Appendix:
- Release build, serde_json 1.0.157 (the workspace's pin), the same framing as `codec.rs`.
- The text is a synthetic Rust-like line with `é` and `🦀`, repeated; the edit is a one-character insert.
- Each value is the median of 31 runs (2 MiB) or 5-9 runs (100 MB). Runs were taken on a shared macOS host at
  load average 74-156, so the ranges are wide.

| Buffer | Path | Frame bytes | Main-loop time |
| --- | --- | --- | --- |
| 2 MiB | full text (today) | 2,159,629 | 2.0-4.6 ms |
| 2 MiB | one ranged change, bytewise diff | 251-253 | 0.79-1.27 ms |
| 2 MiB | one ranged change, 4 KiB-chunk diff | 251-253 | 0.10-0.11 ms (diff 0.07-0.09) |
| 2 MiB | one ranged change, diff bounded by a 1D hint | 251-253 | diff < 0.001 ms |
| 100 MB | full text (today) | 102,970,575 | 107-354 ms |
| 100 MB | one ranged change, bytewise diff | 253-255 | 32-57 ms |
| 100 MB | one ranged change, 4 KiB-chunk diff | 253-255 | 4.5-8.1 ms (diff 4.6-6.7) |
| 100 MB | one ranged change, diff bounded by a 1D hint | 253-255 | diff < 0.001 ms |
| 32 MiB / 100 MB | slice compare of two equal texts (15 runs, re-measured) | — | 1.30-1.44 / 3.75-4.19 ms min-median (one 27 ms outlier at 100 MB) |
| any | queue an `Arc` snapshot for the writer to serialize (1a) | — | < 0.001 ms |

The full path's time excludes two costs: the writer's pipe write and the server's parse. Both are proportional
to the frame. No LSP path checks file size: RFC-0026's large-file profile does not mention LSP. Files over 32
MiB get no highlighting (`dispatch/open.rs:259`), but they do get a language server.

**Holding the last-sent text needs no new snapshot.** The frame takes the focused buffer's snapshot once
(`session/frame.rs:565`). That is where the line-start carry or rescan and the lazy `AnchorIndex` are paid. The
same snapshot is handed to `begin_pass` (`frame_gather.rs:507-512`), so keeping it as the last-sent text is
one `Arc` clone per sent revision.

### 2. What other editors do [cited]

This is evidence, not authority. Each choice below is argued from what is better for the user: stability,
fewer surprises, working with more real servers, less latency and memory. nvim's choices and the LSP spec's
defaults are supporting data.

Neovim v0.12.7 (`spec/parity/upstreams.yaml:82`):
- **Sync kind.** It normalizes `textDocumentSync` with LSP defaults. When the field is absent it uses
  `{openClose = false, change = None}` (`runtime/lua/vim/lsp/protocol.lua:654-665`).
- **Gating.** It sends `didChange` by `change`, and `didOpen`/`didClose` only when `openClose` is true.
- **Kill-switch.** It downgrades Incremental to Full when `flags.allow_incremental_sync` is false
  (`_changetracking.lua:66-72`). That flag is per client and defaults to true.
- **Previous text.** It keeps a copy of the buffer's lines as of the last `didChange` (`CTBufferState.lines`,
  `:32`).
- **Change computation.** It builds one change per `on_lines` event in `incremental_changes` (`:85-125`). The
  edited line range comes from the event, and `sync.compute_diff` narrows it within the first and last lines.
- **Debounce.** Changes queue per buffer under `debounce_text_changes` (`pending_changes`, `:34`, `:369`).
- **Encodings.** It advertises `general.positionEncodings = {'utf-8', 'utf-16', 'utf-32'}` (`protocol.lua:347`).

This RFC's choices are judged on the measured table above and on R5's memory accounting, not on what another
client does.

### 3. The problem

Five decisions are needed:
1. Where the change comes from.
2. How ranged frames coexist with a coalescing, bounded writer whose thread may be blocked mid-frame, and what
   to send before the server's sync kind is known.
3. The position encoding.
4. How to reproduce exactly the text the server holds: the `'endofline'` strip (`sync_poll.rs:316-322`) and the
   lossy UTF-8 decode.
5. The lifetime of the held text.

A wrong range does not fail loudly. The server's copy silently diverges, and every later diagnostic, edit and
completion is computed against the wrong text.

## Decision criteria (fixed before the options)

1. **Hot-path payload:** bytes built, serialized and written per keystroke on a 2 MiB buffer, including the
   pipe and the server's parse.
2. **Main-loop cost:** time per synced revision at 2 MiB and at 100 MB, compared with the 8 ms ingest budget
   (D-079). Also, whether a whole-text pass stays on the key path. D-083 slice 1 bans those and lists
   "full-text LSP" only as a `Document::bytes()` escape hatch.
3. **Correctness under coalescing:** after every send, the server's copy equals the buffer's server view. This
   must hold when frames are queued, coalesced, refused (degrade) or held before `initialize`, when the writer
   is blocked mid-frame, and across undo, redo, `:e!`/reload replacement and `'endofline'` flips.
4. **Reversibility:** whether it adds a core API, persisted state, a dependency or a protocol commitment, and
   whether a kill-switch returns to today's behaviour at runtime.
5. **Fit with D-080 and D-083:** whether it fires D-080's re-evaluation, and whether it survives D-083's
   blocks (slices 4 and 6).

## Options

### Decision 1: where the change comes from (and two non-replacement options)

**1a. Keep full text, serialize it off the loop.** The client queues an `Arc` snapshot plus the eol flag. The
writer thread runs `from_utf8_lossy`, `json!` and framing when it pops the item, so coalescing serializes only
the latest text.
- *Main loop:* about 0 (< 1 µs measured).
- *Payload:* unchanged. A full 2.16 MB per key reaches the pipe and the server, and the serialization (2.0-4.6
  ms) still burns a core, now the writer's.
- *Cost:* small, inside `lsp/writer.rs`. Reversible.
- *D-079 / D-080:* none.
- **Not adopted alone, because it fixes the main loop but not criterion 1. Combined:** it becomes the
  fallback frame of Decision 2 (2c).

**A. Diff the last-sent view against the current one (recommended, slice 1).**
- *How it works:* keep the last-sent snapshot and eol flag. Trim the common prefix and suffix of the two views
  in 4 KiB chunks, and send one change.
- *Payload:* one change. Two distant edits within one frame (a `:s` over a range, a format, a multi-cursor
  edit) become one change spanning both, up to the size rule (§ R1).
- *Cost:*
  - Time: the scan in the table.
  - Memory: § R5.
- *Reversible:* yes. No core change, nothing persisted, and a kill-switch.
- *D-080:* adds no history; it reuses the snapshot and its line index.
- *D-083:* the compare is a whole-text pass on the key path. It does less work than the full send it replaces,
  which D-083 lists as an escape hatch, but it is not zero; 1D removes it. Under D-083's blocks (slice 4),
  equal `Arc` blocks compare by pointer, so the diff becomes O(blocks).

**1D. A dirty-span hint (recommended, slice 2, combined with A).**
- *How it works:* the core records two integers per revision bump. For an `EditList` (sorted, disjoint,
  positions in the text before it), `lo` is the first edit's `pos`, and `suf = len_before - (last.pos +
  last.del)`: the bytes after the last edit's end, which stay unchanged at the end of the text.
- *Every revision bump records:* a fresh transaction, undo, redo, chronological moves (`g-`/`g+`), `U` and
  `Document::reapply`. `Document::replacing` (`:e!`, reload, terminal snapshots) records "unknown". A bump with
  no record is a bug the proptest catches: it compares the hint against the unbounded diff after random
  undo/redo/`U` sequences.
- *Storage:* a bounded ring per Document, for example 64 entries of `(Revision, lo, suf)`.
- *Folding:* a consumer folds the entries newer than its base revision: `lo = min(lo_i)`, `suf = min(suf_i)`.
  This is valid because the bytes before `lo` and the last `suf` bytes are unchanged through every step. A
  base older than the ring, or a `Document::replacing`, answers "unknown", and A's full compare runs.
- *Cost:*
  - Time: O(edits) per transaction to record (two `min`s each), O(k) to fold. The diff inside the bounds took
    under 1 µs at both sizes.
  - Memory: about 1.5 KiB per Document.
- *Reversible:* yes. It is a plain-data core API (D-039 allows it). A works without it.
- *D-080 (confirmed by the maintainer at acceptance, 2026-12-12):* its trigger does not fire. The trigger is about an edit history to "rebase through edits". The
  hint records no edits and cannot carry a position; it only bounds where text may have changed. It does give,
  in O(k), the same prefix/suffix span D-080's `Rebase` computes by diff, so a later `Rebase` consumer could
  read it. That is a reuse the maintainer should confirm, not a dependency.
- *D-083:* with it, no whole-text compare remains on the key path. The tree-sitter `input_edit` could read it
  too.

**B. A frontend edit log.**
- *How it works:* the coordinator collects each revision's `EditList` from a new core accessor.
- *Core work:* today the Document keeps up to 32 lists only for its line-start carry, and the next line read
  consumes them (`document.rs:106-109`, `:1048-1051`). B needs a second, per-consumer copy with an overflow
  rule, covering undo, redo, chronological moves, `U` and `Document::replacing`.
- *Payload:* exact.
- *Positions:* a later list's positions are in an intermediate text that no longer exists. Their UTF-16
  columns need that text or an edit-list composition (new core code).
- *Reversible:* medium.
- *D-080:* fires its trigger.
- **Rejected for now.** 1D bounds the diff at the same cost with two integers instead of edit payloads.

**C. A revision-addressable edit history in the core**, shared with D-080's rebase and D-083 slice 6.
- *Payload:* exact.
- *Cost:* the largest, with its own RFC and the D-080 re-evaluation.
- *Reversible:* low.
- **Rejected for now.** It is revisited with D-083 slice 6.

### Decision 2: the writer, and before `initialize`

The writer pops a frame before writing it (`writer.rs:75`, `:175`). A frame the thread is blocked on is no
longer "queued".

**2a. Never coalesce ranged changes.** Ranged changes queue in order. A server that stops reading fills 32 MiB,
about 130,000 keys, and the client degrades for the session. That is correct, but the per-document bound
becomes the whole lane.

**2b. Ranged only when nothing is queued for the document; otherwise eager full text (revision 1's
recommendation, withdrawn).**
- While the writer is blocked on frame k, key k+1 queues a ranged frame, and every later key finds a queued
  frame and builds full text on the main loop.
- Measured (§ Appendix, stall probe): the `didOpen` of a 2 MiB file was in flight, the server was stalled
  400 ms, and 120 keys came at 16 ms. 2b built 16 full texts on the main loop (80 ms in all) and sent 4.3 MB.
  Today's path built 120 (1,156 ms) and sent 210 MB.
- The effect sustains itself and depends on the platform's pipe size.

**2c. Ranged changes queue up to a cap; past it, collapse into one deferred full text (recommended).**
- *Scope:* merging and the cap tally are scoped to one *open generation* of a URI. The generation runs from
  a `didOpen` to its `didClose`, and each `didOpen` starts a new one. A queued `didClose` or `didOpen` for the
  URI ends merging into any item queued before it. So a queue of [deferred full, `didClose`, `didOpen`] for one
  URI is never rewritten across the close, and the reopened document's changes start a new tally behind the
  `didOpen`.
- *Rules:* every choice below (enqueue ranged, collapse, or replace a deferred item) is made by the writer
  **under its queue lock**, with the change's new snapshot and eol flag in hand (R3: `Change::Range` carries
  them).
  - Ranged frames for a document generation queue in order while the tally stays within
    `cap = min(full view bytes, 1 MiB)`. The tally counts only queued, unpopped ranged bytes of that
    generation. As with the lane itself, an empty tally takes one ranged message of any size, so a 1.5 MB
    paste into a 10 MB file goes ranged (1.5 MB) and not as 11.5 MB of full text.
  - The next change past the cap removes every queued `didChange` of that generation and queues one deferred
    full item (1a): an `Arc` snapshot, the eol flag and the version, serialized by the writer thread at pop.
  - While a deferred full item of the generation is queued, further changes replace its snapshot, eol flag
    and version in place. Without the eol flag, `:set noeol` while an item is queued would send the old final
    newline under the new version. Each replacement also updates `sent` (R1 step 4) and resets the item's
    lone-`\r` flag to unknown.
  - *A Full change* (the heal, `sent = None`, a wide span, a lone `\r`, the kill-switch) is handled under the
    same lock.
    - If a deferred `didChange` item of the generation is queued, the Full change replaces it.
    - Otherwise it removes the generation's queued ranged `didChange` items and enqueues one deferred item at
      the back with the next version.
  - *A queued deferred `didOpen` is never replaced or merged into.* Only `didChange` items are replaceable,
    and later changes queue behind the `didOpen`. Rewriting it would resend version 1 with newer text, and
    `version_matches` (`workspace_edit.rs:147`) would then refuse workspace edits for the document.
  - *Versions stay monotonic:* every full send, collapse, heal or replacement carries the next `didChange`
    version, and an item is only ever replaced by a newer version of itself.
  - *A queued `didClose`* removes the queued `didChange` items of the generation it ends. The server is about
    to drop that text, so sending it is wasted work, and the pinned snapshots are freed at once.
  - *The race this makes safe:* a deferred item may be popped between the coordinator's diff and the offer.
    The Range was computed against `sent`, and `sent` is that popped item's snapshot, so queuing the Range
    behind it is correct. If the item is still queued, the Range is discarded and the item takes the new
    snapshot.
  - *Lone `\r` with deferred text:* the writer scans the snapshot for a lone `\r` at pop, before it writes,
    and publishes the result through the item's shared flag (unknown, clear or set). `sent.lone_cr` is that
    same shared flag (R1). While it is unknown, the main loop treats it as set and sends full text, which only replaces
    the still-queued item, so no full text is built on the loop.
- *Why it is sound:*
  - A full text supersedes all earlier changes, and versions still rise.
  - A frame already popped was written in order.
  - The deferred item is built from the snapshot of the newest version.
- *Cost:*
  - Main loop: never a full serialization.
  - Server: receives at most `cap` of ranged frames before one full text.
  - Memory per document: at most `cap` plus one pinned snapshot.
  - Stall probe, 120 keys: 0 full texts, 2.9-5.8 ms on the main loop in all, 2.2 MB sent (the `didOpen` plus
    120 ranged frames).
  - Collapse path (cap lowered to 16 KiB, 5,000 keys at 1 ms, 400 ms stall): 191 keys chose full and only
    replaced the queued item; 1 full text was built, on the writer, and 0 on the loop. The main loop spent
    142.5 ms in all, 0.03 ms a key, at load average 247. The server received 5.5 MB in 4,744 messages.
  - A variant with 2b's trigger plus deferred full text built 1 full text on the writer and sent 4.3 MB.
- *D-079:* its coalescing line is amended (D-085). Lane accounting, maintainer decision (2026-12-12):
  - *The item backing the current `sent` counts 0.* `sent` always equals that deferred item's snapshot (each
    replacement updates both), so the item pins nothing extra; it is bounded by one snapshot per document.
    Counting it at view size would refuse a collapse on a file over 32 MiB whenever anything else is queued,
    and the client would degrade.
  - *An orphaned item counts in full.* When `sent` is dropped while the item is still queued (the unfocused
    drop, R5, or `forget_buffer`), its bytes are added to the lane's refusal tally as *pinned bytes*, shown in
    `:checkhealth`. The recount itself never refuses anything, but later sends are refused past the 32 MiB
    bound, and D-079's degrade applies.
  - *Leaving the tally:* a replacement that makes an orphaned item back `sent` again removes its pinned bytes
    from the refusal tally, and so does the pop that takes it to be written. Without both, the tally would
    leak and degrade a healthy client.
  - *Why both rules:* without them, a stalled server plus repeated `:bw` and `:e` grows memory by one file
    size per cycle and never degrades, which breaks D-079 and INV-FAIL-BOUNDED. A queued `didClose` also
    drops the generation's queued `didChange` items, as above.
- *Request order:* a full `didChange` collapsed to the back of the queue passes requests already queued
  behind the frames it replaced, which was already true of today's coalescing. 2c's in-place replacement also
  puts newer text ahead of requests queued after the item. Both are harmless for edits and positions: every
  request carries the revision last synced when it was sent, and edit-producing replies are `Exact` (D-080),
  so a reply computed on newer text is dropped. A hover (`Show`) may show a reply computed on the newer text;
  that is its declared lag.

**Before `initialize`.**
- **2b-i: full text, as today.** The pending list holds `didOpen` plus at most one full `didChange`. Each key
  during the server's startup builds a full text on the main loop (2.0-4.6 ms at 2 MiB). For rust-analyzer
  startup takes seconds, so that is hundreds of keys.
- **2b-ii: skip, then diff (recommended).** While `!ready`, `sync_focused` sends no `didChange` and leaves
  `last_rev` alone. `become_ready` flushes the pending `didOpen` first (`client.rs:310-319`), so order holds.
  This needs no deferred queue and saves every full build during startup. It pins the `didOpen` text until the
  reply (§ R5).
  - *The re-sync after the reply:* `become_ready` is dispatched at `client.rs:294`, inside `take_one` (`:278`),
    after `sync_focused` in the same pass (`sync_poll.rs:109-110`). The loop then blocks with no timer
    (`app/session/event_loop.rs:682-693`, `frame.rs:643-654`), so without help the server would stay on the `didOpen`
    text until the next key or message.
  - *Fix:* `end_pass` syncs the focused document again when a client became ready during the pass. It
    already holds the frame's snapshot. The re-sync applies only when the focused document already has an
    entry for that client, which was opened while trusted. It skips the spawn and trust path, because the
    client already exists and its file was trusted at `didOpen`. That path is the only one that needs `status`
    (`sync_focused` takes it for trust notices), which `end_pass` does not have. The alternative, `wake_ms()` returning `Some(0)` while a ready client
    has an unsynced focused document, costs one more pass.
  - *Side effect:* requests sent during startup are stamped with the `didOpen` revision. After an edit during
    startup, their `Exact` replies are dropped; they were computed against text the user no longer has.
    Separately, requests sent before `initialize` answers already bypass the pending list (`client.rs:173`)
    and reach the server before `initialized`. That pre-existing protocol violation is filed as its own issue
    at acceptance.

### Decision 3: position encoding

**3a. UTF-16 only (recommended).**
- It works with every server: UTF-16 is the one encoding every server must accept, so no server can get
  positions it does not understand.
- It adds no risk to what already works. Every mapping counts UTF-16 units today, with each ill-formed
  sequence as one U+FFFD unit (`lsp/model.rs:107-160`).
- A ranged change needs two columns, each O(line). That is too small for a user to notice on ordinary
  source, but O(n) on a single-line minified file, where the span is a large share of the text anyway.

**3b. Negotiate `general.positionEncodings`, `utf-8` first.**
- *User benefit:* exact columns on lines with invalid bytes, where UTF-16 counting can only approximate, and
  slightly cheaper column math. nvim advertises utf-8 first, which is evidence that servers handle it.
- *User risk:* the encoding becomes a per-client parameter of every mapping (diagnostics, hover, goto, every
  edit kind, completion). One missed site would corrupt edits the user applies.
- Planned as a follow-up issue, so that risk is taken in a change of its own with both encodings under test.

### Decision 4: the server's view, in both the old and the new text

The server holds `from_utf8_lossy(view)`, where `view` drops the final `\n` when `'endofline'` is off. A span
`[a, old_end)` → `[a, new_end)` is correct only if the text outside it decodes to the same characters in both
views. That means the same chars, the same U+FFFDs and the same line breaks.

Define a **unit** as what `utf8_chunks` yields: a valid character, or a maximal invalid subpart. Each subpart is
one U+FFFD, as in `model.rs:107-160`.

**4a. Full text whenever either view is not valid UTF-8.** This needs a validity pass per revision, and a file
with one invalid byte never gets incremental sync.

**4b. Snap in both views (recommended).** Diff the two *views*, not the buffers, so an `'endofline'` flip is
an edit at the end. Then widen the span until all of these hold in **both** the old and the new view:
- `a`, `old_end` and `new_end` are unit boundaries.
- No boundary splits a `\r\n` pair. This covers deleting the `\n` of an old `\r\n`, and inserting a `\n` after
  a `\r` or a `\r` before a `\n`.
- If a line the span touches holds an ill-formed subpart in either view, the span covers whole lines of both
  views. A `\n` is never inside a multibyte character or an invalid subpart, so whole lines decode alone the
  same way they decode in the full text. Inserting `\x82\xAC` after a lone `\xE2` re-decodes its line from
  U+FFFD to `€`, and that line is sent whole.

Further rules:
- The inserted text is `from_utf8_lossy(new_view[a..new_end])`.
- Columns come from the snapshot's line lookup (`line_of`, `nth_line_start`, `snapshot.rs:132`, `:140`) and the
  existing lossy-aware UTF-16 count over one line.
- **Lone `\r`.** LSP counts a lone `\r` as a line break; ruse's mapping counts only `\n` (`model.rs:110-114`).
  That is a pre-existing position divergence on every path, but full text heals the server's copy and ranged
  changes would not. A document with a lone `\r` therefore gets full text. It is rare: CRLF and CR files are
  normalized to LF at load (`persist/encoding.rs`), so a lone `\r` means a mixed-ending file or a stray byte.
  - A full scan on every full send, including `didOpen`, sets the flag.
  - A ranged send checks the inserted bytes and one byte on each side of the span in both views.
  - Once set, the flag clears only at the next full send's scan.

**4c. Map lossy offsets through the whole text.** Rejected: O(n) per send.

### Decision 5: the lifetime of the last-sent text

`lsp_docs` is keyed by `DocumentId` alone (`lsp_coordinator.rs:206`). A server is spawned once per key
(`sync_poll.rs:299`, through `lsp_tried`), and an exited server is not restarted (`client.rs:258`, "no restart
yet"). Retiring one (`sync_poll.rs:147-172`) leaves the `lsp_docs` entries in place.

**5a. Keep `sent` in `lsp_docs` under the document id only.** If a client is ever replaced (#963) the next sync
would diff against a text the new server never saw. Rejected.

**5b. `sent` belongs to one (document, client instance) pair (recommended).**
- The entry records the server key and the client generation it was opened with. Every spawn bumps
  `client_gen`; an entry with a stale generation means `didOpen` to the new client.
- Entries are dropped only when a client is removed from `lsp` or replaced. `retire` keeps the client in the
  map (`sync_poll.rs:155-160`), and the ingest retires a client that cannot answer on every pass once its lane
  is dry (`:207-229`). If retiring dropped the entries, `sync_focused` would rebuild a full `didOpen` on the
  loop every pass, only for `send` to refuse it.
- While `!client.answers()` (degraded or ended, `client.rs:210-212`), the sync is a no-op: no `didOpen`, no
  `didChange`, no text built.
- `forget_buffer` drops the document's entry (as today).
- `sent` is updated when the frame was queued (`Sent::Queued`), held pending, or merged into a queued
  deferred item by a snapshot replacement. A refusal (`Full`, the degrade) or `Closed` leaves it untouched, and
  `answers()` then turns false, so nothing more is sent.

## Summary table

| Criterion | 1a off-loop full | A diff | A + 1D hint | 1B frontend log | 1C core history |
| --- | --- | --- | --- | --- | --- |
| Payload (2 MiB, one key) | 2.16 MB to pipe and server | ~250 B | ~250 B | ~250 B | ~250 B |
| Main loop, 2 MiB | < 1 µs (+2.0-4.6 ms on the writer) | 0.10 ms | < 0.01 ms | ~0 + log upkeep | ~0 |
| Main loop, 100 MB | < 1 µs (+107-354 ms on the writer) | ~5 ms | < 0.01 ms | ~0 | ~0 |
| Whole-text pass on the key path (D-083) | on the writer thread | yes (memcmp) | no | no | no |
| Correct under a blocked writer | yes | with 2c | with 2c | with 2c | with 2c |
| Core API added | none | none | ring of bounds | edit log | history |
| D-080 trigger | no | no | no | fires | fires |
| Reversible | yes | kill-switch, revert one PR | drop the API; A stays | revert core + TUI | RFC-sized |

## Recommendation

1. **Decision 1:** A in slice 1, plus 1D in slice 2.
   - A takes the 2 MiB key from 2.0-4.6 ms and 2.16 MB to about 0.1 ms and about 250 B, with no core change.
   - 1D then removes the last whole-text compare from the key path (about 5 ms at 100 MB).
   - 1a is adopted only as the fallback frame of 2c.
2. **Decision 2:** 2c, with a cap of `min(full view, 1 MiB)` and a deferred full item past it; 2b-ii before
   `initialize`.
3. **Decision 3:** 3a. `positionEncoding` negotiation is a follow-up.
4. **Decision 4:** 4b. Snap in both views, widen to whole lines around ill-formed subparts, full text on a lone
   `\r`.
5. **Decision 5:** 5b. `sent` belongs to one (document, client instance) pair and updates only when a frame was
   queued or held.

## Guide-level explanation

Nothing changes for the user except speed: a key on a large file no longer costs a whole-file `didChange`.

`:checkhealth`'s LSP rows show per server:
- the negotiated sync kind;
- the counts of ranged and full `didChange` sends, the full ones by reason;
- the bytes sent.

`RUSE_LSP_SYNC=full`, read at startup, restores today's behaviour (a WARN in `:checkhealth` while set).
It gives a user whose server mis-applies ranged changes a way back that needs no rebuild and no config change,
named after what it does. While sync is incremental, `:checkhealth`'s LSP row always names the variable, so a
user who suspects the sync finds the switch where they look. It stays until a per-server config key replaces
it (Q3), so a way back always exists.

## Reference-level explanation

### R1. The coordinator

The `lsp_docs` entry gains `server` (the key), `client_gen`, `heal_due: bool` and `sent: Option<Sent>`, where
`Sent { snap: DocumentSnapshot, eol: bool, lone_cr: CrFlag, ranged_since_full: u32 }`. `CrFlag` is one
shared tri-state (unknown, clear, set): a full send creates it unknown and shares it with the deferred item,
whose writer sets it at pop; a ranged send keeps clear only if its span check finds no lone `\r`. The sync runs when `(revision, eol)` changes, or when the heal is due (R7) even if the revision has not
moved. Today toggling `'endofline'` alone sends nothing until the next edit; keying on both fixes that
pre-existing gap.

On a change:
1. If `!client.answers()`, do nothing (Decision 5). If `!client.ready()`, send nothing and keep `last_rev`
   (2b-ii); `end_pass` re-syncs once the client becomes ready.
2. Choose full text if any of these holds:
   - the kind is not Incremental;
   - the kill-switch is set;
   - `sent` is `None`;
   - `sent.lone_cr` is set or unknown (unknown only replaces the still-queued item, so nothing is built on
     the loop);
   - the in-session heal is due (`heal_due`, or `ranged_since_full` has reached 500; R7). It is consumed by
     this send. When the count reaches 500 with no further change, the heal is sent before the next request
     to that server for that document instead (R7).

Every full send resets `ranged_since_full` to 0. That covers the collapse past the cap, a wide span, a lone
`\r`, `sent = None`, the heal and the kill-switch.
3. Otherwise compute the span (R2). Use full text if the span's **inserted bytes** (`new_end - a` in the new
   view) are at least half the new view's bytes. That is the single size metric; a pure deletion, including
   deleting everything, has zero inserted bytes and goes ranged.
4. Hand the change to the client (R3). Set `sent` to the frame's snapshot when the change was queued, held
   pending, or merged into a queued deferred item (a snapshot replacement); not on a refusal.

### R2. The span

```rust
// illustrative
let (a, old_end, new_end) = match doc_hint(sent.snap.revision()) {     // 1D, slice 2; None in slice 1
    Some((lo, suf)) => trim_within(old_view, new_view, lo, suf),
    None => common_span_chunked(old_view, new_view),                     // 4 KiB slice compares, then bytes
};
let (a, old_end, new_end) = snap_both(old_view, new_view, a, old_end, new_end); // § Decision 4b
let start = lsp_pos(&sent.snap, a);        // line_of / nth_line_start + lossy UTF-16 column over one line
let end   = lsp_pos(&sent.snap, old_end);
let text  = String::from_utf8_lossy(&new_view[a..new_end]);
```

A step sends one change, as a range in the text the server holds. The ordering rule ("each range is relative
to the text after the previous change") then holds by construction: across queued frames because they are
sent in order, and within a frame trivially.

### R3. The client and writer (raw protocol stays in `lsp/`, #1015)

- `initialize`'s result is read for `textDocumentSync`, in the number form or the object form's `change`, into
  `SyncKind { None, Full, Incremental }` inside `lsp/`. `None` and absent keep full text (Q1, ruse's choice).
- `LspClient::did_change` takes `Change::{Full { snap, eol }, Range { start, end, text, snap, eol }}` and
  returns whether it was queued, held or merged. A Range carries the new snapshot and eol flag because the
  writer may need them at decision time: to collapse past the cap, or to replace a queued deferred item. JSON
  is built in `protocol.rs`; a `Full` change is serialized by the writer thread.
- The writer makes the enqueue, collapse or replace choice under its queue lock (§ Decision 2c).
- `didOpen` is a deferred item too, serialized at pop, so its 107-354 ms at 100 MB also leaves the loop. The
  pre-`initialize` pending list holds the same item type, and `become_ready` flushes it first.
  - Its lone-`\r` scan (Decision 4b) now also happens at pop, through the item's `CrFlag`.
  - Trust (INV-TRUST-1) is checked before the item is made, as today. No item exists for an untrusted
    file.
- Queue items carry their document URI, its open generation and their size. A deferred item's size is the
  bytes it alone pins (§ Decision 2c). A per-(URI, generation) tally answers 2c's cap. A queued `didClose` or
  `didOpen` closes the generation for merging.
- A deferred item carries the shared `CrFlag` (R1), which the writer sets at pop, before it writes the frame.
  Every snapshot replacement resets it to unknown.
- A deferred item counts 0 against the lane's refusal tally while it backs the current `sent`. Once `sent` is
  dropped, its bytes count in the tally as pinned bytes (§ Decision 2c). A queued `didClose` drops the
  generation's queued `didChange` items.
- Only deferred `didChange` items are replaceable. A deferred `didOpen` never is.

### R4. Tests

- **Span (unit):**
  - multi-edit steps (a two-site `:s`);
  - multibyte and astral columns;
  - CRLF text with an edit that deletes the `\n` of a `\r\n`, inserts a `\n` after a `\r`, or inserts a `\r`
    before a `\n`;
  - an ill-formed subpart next to the edit in either view (`\xE2` + insert `\x82\xAC`);
  - an `'endofline'` flip with no other edit;
  - undo and redo;
  - a whole-buffer replace (`:e!`) falling back by the size rule;
  - delete-all going ranged.
- **Proptest:**
  - random edits, undos and eol flips over text drawn from ASCII, `é`, `🦀`, `\r\n`, lone `\r` and lone
    invalid bytes;
  - each ranged change is applied to `lossy(old_view)` with an *independent* LSP position decoder, written in
    the test and counting `\n`, `\r\n` and `\r` as breaks;
  - the result must equal `lossy(new_view)`.
- **Writer:**
  - ranged frames are kept in order up to the cap;
  - the change past the cap collapses to one deferred full item, built from the newest snapshot;
  - a deferred item is replaced, not duplicated, and each replacement updates `sent`;
  - other documents' frames are untouched;
  - a queue of [deferred full, `didClose`, `didOpen`] for one URI: a later change is queued after the
    `didOpen` in a new tally and never rewrites the item before the close;
  - a deferred item's lone-`\r` flag is published as set or clear at pop, before its bytes are written;
  - a deferred item that only re-holds a pinned snapshot counts 0 bytes against the lane bound, so a
    collapse on a file over 32 MiB is accepted while other frames are queued.
- **Stalled server:** a fake server stops reading after the `didOpen` while keys arrive. Count full sends by
  reason (`queued_cap`) and assert none were built on the main loop and the server's copy matches once it reads
  again.
- **Differential:**
  - a scripted server applies every received change to its own copy and compares it with the buffer;
  - it uses the fake-server pattern of `client.rs`' tests and `tests/pty_lsp_writes.rs`, or #911's peer if
    landed first;
  - it runs once announcing Incremental and once Full; the Full server must receive only full text.
- **Client lifetime:**
  - a degraded client and an ended client: over several passes with edits, neither a `didOpen` nor a
    `didChange` is built (count the text builds, not only the sends);
  - replacing a client (test-only spawn of a new generation for the same key, as #963 would) makes the next
    contact a `didOpen` to the new client;
  - a refused frame leaves `sent` unchanged.
- **Startup:** while the reply is withheld, keys send no `didChange`. The reply then arrives with no
  further key or message, and one ranged change, relative to the `didOpen` text, must still reach the server
  (the `end_pass` re-sync).
- **Heal:**
  - a save with no edit sends nothing;
  - a save after ranged changes sends exactly one full text, with no new revision;
  - a save of an unfocused document heals at its next sync;
  - after the 500th ranged change, a format request: one full text reaches the server before the request;
  - after the 500th ranged change, the next edit sends full text.
- **Deferred `didOpen`:** queued before `initialize` answers, flushed first from the pending list by
  `become_ready`, and never replaced by a later change.
- **Lane accounting:**
  - an orphaned deferred item (its `sent` dropped) counts in the refusal tally, and a later send past the
    bound degrades;
  - repeated `:bw` and `:e` against a stalled server keeps memory bounded;
  - an orphaned item that backs `sent` again after a replacement, and an orphaned item that is popped, both
    leave the refusal tally where it was before the orphaning; a healthy client never degrades from it;
  - a queued `didClose` drops the generation's queued `didChange` items.
- **Writer Full cases:** a Full change with ranged items queued enqueues one deferred item with the next
  version. A Full change with a deferred `didChange` queued replaces it. Versions stay monotonic.
- **Debug self-check:** a deliberately wrong span is caught.
- **Existing tests are unchanged.** `pty_lsp_writes` and `client.rs`' coalescing tests run against a server
  announcing `{}`, which keeps full text under Q1.

### R5. Memory

- **Focused document after a sync:** `sent` is the frame's snapshot, the text the Document also holds, so no
  extra.
- **Between an edit and the next sync:** one older text is pinned. Below 32 MiB, for a language with a
  tree-sitter grammar, that is the same revision the highlighter pins (`highlight/cache.rs:49-52`). There is
  no grammar for ts/tsx, C++ or Lua (the `GRAMMARS` table, `highlight/grammars.rs:17`, looked up by `grammar_for`, `:87-92`), so there it is extra memory. Above 32
  MiB there is no highlighter, so a 100 MB file holds 100 MB extra for the length of one frame.
- **Before `initialize` (2b-ii):** the `didOpen` text stays pinned until the reply, about one extra copy per
  document during startup.
- **A document edited while unfocused** (a rename, a `:bufdo`) would pin its last-sent text indefinitely. At
  each pass, an entry whose document is not focused and whose revision has moved since `sent` drops `sent`.
  The next focus then sends full text. #783's unfocused sync, when it lands, replaces this with a ranged send.
- **2c queue:** at most `cap` (≤ 1 MiB) of ranged frames plus one pinned snapshot per document.

### R6. Remote

Per `remote-runtime.md:31`, the server runs on the remote side. With the 4 MiB client↔agent budget
(`MAX_FRAME_BYTES`), a full `didChange` of a file over 4 MiB cannot cross at all.

Incremental sync is therefore necessary for remote, but not sufficient. These still produce a full frame
above 4 MiB for such a file:
- `didOpen`;
- the `sent = None` refocus;
- a lone `\r`;
- the cap collapse;
- a Full, None or absent server;
- the kill-switch;
- the in-session heal (R7).

This is recorded as a constraint on C-AGENT: the agent must hold the text itself (the client sends edits, the
agent builds the server's frames), or the transport must chunk large frames. `sent` stays client-side, and
the writer rule (2c) moves to the transport's outgoing queue.

### R7. Runtime mitigations for a diverged copy

A diverged server copy is not only wrong diagnostics. Completion, rename, format and code-action edits are
computed on the server's text and land at wrong byte positions in the user's buffer. They pass `Exact`,
because the revision matches. Tests are the first line of defence; two runtime ones follow:
- **Debug self-check:** in debug builds, every ranged change is applied to `lossy(old view)` with an
  independent decoder and compared with `lossy(new view)`. A mismatch panics in tests and logs
  `lsp.sync_mismatch` otherwise.
  - It is O(n) per send, about 1.5 ms at 2 MiB in a debug build, so it is debug only.
  - It runs only for views up to 8 MiB, so a debug run on a huge file is not slowed per key.
  - `pty_lsp_writes`' 2 MiB tests are unaffected: their server announces `{}` and so gets full text (Q1),
    and no ranged change is checked.
- **In-session heal (maintainer decision, 2026-12-12):** a full resync, built off the loop as a deferred item
  (1a). The bound is "the next save or 500 ranged changes, whichever comes first".
  - *Save trigger:* the coordinator has no save signal today, so the save path sets `heal_due` on the
    document's entry. The next sync of that document consumes it, even if the revision has not moved.
  - *What counts as a save:* `:w`, `:wa`, `'autowriteall'` idle saves and saves of unfocused documents. An
    unfocused document heals when it is next synced.
  - *When it fires:* only when `ranged_since_full > 0`. A save with nothing ranged since the last full send
    sends nothing, so an idle autosave of a 100 MB file does not resend 103 MB.
  - *Count trigger (maintainer decision, 2026-12-12; no timer):* once `ranged_since_full` reaches N = 500,
    the heal fires at the next sync of the document or before the next request is sent to that server for
    that document, whichever comes first. In both cases the full text is built off the loop.
    - *What the pre-request heal sends:* `sent.snap` again, as full text at the next version. That is the text
      the server already should hold, so `last_rev`, the request's base revision, stays correct. `lsp_docs`'
      version bumps, because `version_matches` reads it.
    - *The gate:* the pre-request heal obeys R1 step 1. Nothing is sent while the client is not ready or not
      answering.
    - *Why this point:* a diverged copy harms the user through replies to requests (completion, format,
      rename, code action) and through pushed `publishDiagnostics`. Every request now goes out after the
      heal, through the same lock and generation rules, so its positions are computed on healed text.
      Diagnostics are not requested; they heal at the next sync, which is the next edit.
    - ruse has no idle pass: after a key's pass the loop blocks with no timer, and `wake_ms` covers only the
      exit grace. Adding a timer would buy nothing the request trigger does not.
  - *Why N = 500:* one full send per 500 ranged ones adds about 4.3 KiB per key at 2 MiB. That is about 0.2 %
    of today's 2,159,629 bytes per key. It costs no main-loop time, because the frame is built at pop. 500 is
    a heuristic: no divergence rate was measured. It is revisited if the self-check or the heal ever find a
    divergence.
  - ruse advertises `didSave: false` (`protocol.rs:114`) and sends no `didSave`, so the save itself tells the
    server nothing. The full send is what heals.

## Reference Invariants

- INV-TXN: unchanged. The sync reads snapshots and never mutates.
- INV-QUERY-SNAPSHOT: unchanged. `sent` is an immutable snapshot.
- INV-FAIL-BOUNDED: the 32 MiB lane, the per-document cap and the unfocused-drop rule bound what is held.
- INV-TRUST-1: unchanged. Nothing is sent for an untrusted file, and `sent` is never created for one.
- New behaviour, recorded in D-085 rather than as a new INV: after each `didChange` the server's copy equals
  `lossy(view)` at the sent version. The proptest, the differential test and the stalled-server test are its
  evidence.

## Failure modes & Recovery

| Failure | Effect | Recovery |
| --- | --- | --- |
| A span bug | Server copy diverges silently. Diagnostics are wrong, and completion, rename, format and code-action edits land at wrong byte positions in the user's buffer: they pass `Exact` because the revision matches | Tests; the debug self-check; the in-session heal at the next save or after 500 ranged changes (R7); the kill-switch |
| A server mis-applies ranged changes | The same as a span bug | The heal (R7); `RUSE_LSP_SYNC=full`, named in `:checkhealth`; a per-server key is a follow-up |
| Server stops reading | Ranged frames up to the cap, then one deferred full item | It reads again; or the lane bound degrades as today (D-079) |
| Client degraded or ended | The sync is a no-op; entries are kept while it stays in the map | A replacement (none today, #963) has a new generation and starts with `didOpen` |
| Lone `\r` | Full sends while present | None needed |

## Security impact

None new. The same text reaches the same server, in smaller pieces. Trust gating (INV-TRUST-1) is unchanged.

## Performance impact

- **2 MiB key:** about 0.1 ms and about 250 B, against 2.0-4.6 ms and 2.16 MB.
- **100 MB key:** about 5 ms with A, under 0.01 ms with 1D, against 107-354 ms plus a 103 MB pipe write and
  server parse.
- **A stalled server:** no full text is built on the main loop.
- **Tree-sitter `input_edit`:** not part of this RFC. Its cost is dominated by three O(n) newline counts in
  `point_at` (`cache.rs:325-331`, through `pos.rs:238-249`), not by its diff. Measured on the whole path at 2
  MiB it is 1.7-2.1 ms today, and 0.56-1.8 ms with the chunked diff. The chunked diff and 1D may serve it
  later, with `point_at` moved to the line index; that is its own issue.

## Compatibility & Migration

Declared kinds of the configured servers (`lsp/mod.rs:29-49`), probed on this host with an `initialize`
and empty client capabilities:
- rust-analyzer 1.99.0: `{"openClose": true, "change": 2, "save": {}}`, Incremental;
- Apple clangd 21.0.0: `{"change": 2, "openClose": true, "save": true}`, Incremental;
- pyright, typescript-language-server, gopls and lua-language-server are not installed here and were not
  probed. They are expected to declare Incremental, to be confirmed at slice 1's smoke run.

Servers declaring Full, None or nothing see no change: full text, sent as today. No config key, persisted
state or crate is added. The kill-switch stays until a per-server config key replaces it (Q3).

Slice 1's acceptance includes a smoke run against at least rust-analyzer (manual, or CI where a server is
available), because the differential test uses only a fake server. The smoke run edits a 2 MiB file and
checks the diagnostics against a full-sync run.

## Observability

- Counters per client: ranged sends, full sends by reason (`kind`, `kill_switch`, `no_sent`, `wide_span`,
  `lone_cr`, `queued_cap`), and bytes sent.
- `:checkhealth` lists them beside the lanes, with the pinned bytes of § Decision 2c. While sync is
  incremental the row names `RUSE_LSP_SYNC=full`; while it is set, it shows as WARN (`health-check.md`).
- Reasons also count `heal` (R7). The debug self-check logs `lsp.sync_mismatch`.
- A debug event `lsp.sync_full {reason}` is logged once per reason per document.

## Alternatives

1a, 1B, 1C, 2a, 2b, 2b-i, 3b, 4a, 4c and 5a are covered under § Options. A debounce (#1021) is
complementary: a debounced sync diffs across several revisions and sends one change.

## Rejected approaches

- **The journal's change log:** D-080 Q6.
- **2b's eager fallback:** it builds a full text on the main loop on every key while the writer is blocked
  (stall probe).
- **Mapping lossy offsets through the whole text (4c):** O(n) per send.
- **Never coalescing (2a):** the per-document bound becomes the whole lane.

## Trade-offs

- Until slice 2, a whole-text compare (memcmp-speed) stays on the per-revision path.
- Two distant edits within one frame become one wider change, capped by the size rule.
- A slow server receives up to `cap` of small frames before a full text.
- The unfocused-drop rule sent full text on refocus after an unfocused edit until #783 landed; since then an
  unfocused edit is synced at once, and the drop applies only when that sync cannot go (D-085 amendment).

## Risks

- **Generation scoping was untested in practice until #783 landed.** Before it nothing sent `didClose`, so the
  (URI, generation) scoping of 2c was exercised only by its writer test; #783's close and reopen path now
  exercises it (`doc_sync` tests).
- **The memory claims depend on today's flat store.** D-083 slice 4 (blocks) needs the diff and the deferred
  serialization redone over blocks: the diff compares block pointers, and the writer serializes from blocks.
- **Main-loop cost until slice 2.** About 5 ms and about 200 MB of memory traffic per key on a 100 MB file,
  from the two-sided compare.
- **D-080's second trigger** ("rebasing by diff shows above ~1 ms a frame"): the compare measured about 5 ms
  at 100 MB and about 1.4 ms at 32 MiB. That is evidence for the trigger, although tree-sitter is off above
  32 MiB. Slice 2 (1D) removes the compare from the key path.

## Design requirements

- MULTI-005 (backpressure so a slow client cannot block the runtime, bounded client queues): 2c keeps each
  document's queued bytes within the cap plus one pinned snapshot, and the main loop never builds a full frame
  for a slow server.
- The change is identical under the vim and emacs profiles. Sync reads the Document's snapshots and the
  server's view, not the input profile.

## Re-evaluation conditions

- D-083 slice 4 (blocks): compare blocks by pointer. Slice 6 (`InputEdit` from edits): revisit 1B/1C for both
  consumers.
- D-080 adopts rebase-through-edits: share that history (1C). If a `Rebase` consumer reads the 1D hint,
  record it.
- A server is reported wrong under ranged sync, the kill-switch is needed in practice, or the heal (R7) or the
  debug self-check finds a divergence.
- #1021's debounce, #963's restart or remote LSP (C-AGENT) change when, where or for which client changes are
  built.
- The `positionEncoding` follow-up lands: the span's columns use the negotiated encoding.
- A real server is shown to misbehave because ruse syncs a document it declared None or absent for (Q1):
  errors shown to the user, or wasted CPU on huge files. Then honour the declaration for that server, or for
  all.

## Slices

| # | Issue | Milestone | Content | Spec and doc updates | Closes / touches |
| --- | --- | --- | --- | --- | --- |
| 1 | #1020 | v0.2.14 | R1-R5 and R7: sync kind read; `sent` per (document, client) with the unfocused drop; sync keyed on (revision, eol); A with 4b snapping; writer 2c with deferred full items (including `didOpen`); 2b-ii; the debug self-check and the in-session heal; kill-switch; counters; all R4 tests; acceptance includes a smoke run against at least rust-analyzer | `spec/PRD.yaml:1079` (F-014 "full-document didChange"); `lsp.md:58-63` (coalescing), `:142` (session sync), `:202` (slice list), `:301` (Later); `health-check.md` (counters, kill-switch WARN); `scheduler.md` (the LSP out-lane rule); D-079 amendment line | closes #1020; touches #783 (its `didClose` drops `sent`, its unfocused sync replaces the drop), #1015, #911, #963 (a restart drops the client's entries) |
| 2 | #2307 | per issue | 1D: the core's per-revision bounds ring and fold API, read by R2 | `query-and-snapshot.md` (the hint), D-085 rollout | — |
| 3 | #2308 | per issue | `general.positionEncodings` negotiation; every mapping parameterized; both encodings under test | `lsp.md`, F-014 | — |

#1021 (debounce) is independent. Whichever of #1021 and slice 1 lands second adapts to the held `sent`.
Filed at acceptance besides the slices: #2309, requests sent before `initialize` answers bypass the pending
list (`client.rs:173`), a pre-existing protocol violation.

## Open questions

1. **None or absent `textDocumentSync`.** Maintainer decision (2026-12-12): ruse keeps sending `didOpen`,
   full-text `didChange` and `didClose` to such a server.
   - *Scope:* the two probed servers (rust-analyzer, clangd) declare Incremental, with `openClose: true`.
     pyright, typescript-language-server, gopls and lua-language-server are expected to, to be confirmed at
     the slice 1 smoke run (§ Compatibility). The rule is defensive.
   - *Why:* an unknown or future server that omits or misdeclares the capability still gets the text, and
     sending text a server does not use costs the user nothing visible.
   - *Evidence:* the LSP spec reads None or absent as "do not sync", with `openClose` defaulting to false, and
     nvim follows it (`protocol.lua:654-665`). This is ruse's choice, made for the user.
   - *Re-evaluate if* a real server misbehaves because of it (§ Re-evaluation conditions).
2. **Size metric.** Maintainer decision (2026-12-12): full text when the inserted bytes are at least half the
   new view, one metric on the sent text's bytes; an empty insertion (delete-all) goes ranged. *Why:* past
   half, a full replace costs the server about the same to receive and less to apply.
3. **Kill-switch.** Maintainer decision (2026-12-12): the environment variable `RUSE_LSP_SYNC=full`.
   - *Why:* a user hit by a server bug gets a way back at once, with no config schema to learn.
   - It is **not** removed after one release. It stays until a per-server config key replaces it, so users
     always have a way back.
   - `:checkhealth`'s LSP row names it while sync is incremental.
4. **2c's cap.** Maintainer decision (2026-12-12): fixed at `min(full view, 1 MiB)`, not scaled with the 32 MiB
   lane bound. *Why:* the cap bounds the replay work per document (about 4,000 single-key frames), and a full
   text of 1 MiB or less costs about the same to send. Revisit only if the counters show `queued_cap` in
   practice.

All four are decided; D-085 was accepted on 2026-12-12.

## Changes since review

Revision 7 answers the double check of revision 6 (`a7e9708b`).
- **The N heal is redefined (maintainer decision).** ruse has no idle pass, so the heal fires at the next
  sync or before the next request to that server for that document, whichever comes first, with no timer.
  The summary, R1, R7, the tests and D-085 agree.
- **Every full send resets `ranged_since_full`.**
- **Pinned bytes leave the refusal tally** when a replacement makes an orphaned item back `sent` again, and
  when the item is popped. A test covers both.

### Revision 6

Revision 6 answers the double check of revision 5 (`d52a2819`):
1. **The heal has a trigger.** A save sets `heal_due`, and the next sync consumes it even with no new
   revision. It fires only if something was sent ranged since the last full text, and it covers `:wa`,
   `'autowriteall'` and unfocused saves.
2. **N = 500:** the share is corrected to about 0.2 %. Per the maintainer, the heal also fires on the next
   idle pass at N. 500 is stated as a heuristic.
3. **Removed** "a save already makes most servers re-read the file": ruse sends no `didSave`.
4. **Lane accounting, maintainer decision:** orphaned pinned bytes count in the refusal tally, and a queued
   `didClose` drops the generation's queued `didChange` items.
5. **Q1 scope:** only two servers were probed; the other four are to be confirmed at the smoke run.
6. **2c writer cases:** a Full change with ranged items queued, a deferred `didOpen` that is never replaced,
   and monotonic versions.

Also: the grammar citation is corrected, the R4 tests are added, the `didOpen` lone-`\r` scan and trust
order are stated, D-085's Remote line is fixed, and the self-check is measured (1.5 ms at 2 MiB in debug)
and gated at 8 MiB.

### Revision 5

Revision 5 answers a fresh independent double check of revision 4 (`96d20b3b`):
1. **Range carries the text.** `Change::Range` carries the new snapshot and eol flag. The writer makes the
   enqueue, collapse or replace choice under its queue lock, and the popped-item race is spelled out.
2. **Replacement updates eol** as well as the snapshot and version.
3. **One flag type:** `CrFlag`, a shared tri-state, used in R1, 2c and R3.
4. **R6** says incremental sync is necessary, not sufficient, for remote, and records the C-AGENT constraint.
5. **User impact and runtime mitigations:** the failure table states that wrong edits land in the user's
   buffer. Added R7: a debug self-check, and the maintainer's in-session heal at `:w` and on refocus after
   500 ranged changes.
6. **Kill-switch:** always named in `:checkhealth`, and kept until a per-server key replaces it.
7. **Remaining nvim/spec-as-reason:** § 2's yardstick removed. Q1's scope is stated (no configured server is
   affected; defensive). The compatibility claim is replaced by the probed declared kinds, plus a smoke run
   in slice 1's acceptance.

Citations fixed: `client.rs:294`/`:278`, `snapshot.rs:132`/`:140`, `app/session/event_loop.rs`. The memcmp
row is re-measured (15 runs, min/median, outlier noted). All the nits are taken: the empty-tally rule, the
recount outside the refusal tally, the grammar gap, O(line) on minified files, LF normalization, the
`end_pass` entry condition, the 2b-ii side effect with the `client.rs:173` issue, D-080's second trigger,
deferred `didOpen`, MULTI-005 and the profiles, and a Risks section.

### Revision 4

Revision 4 applies the maintainer's direction of 2026-12-12: user convenience comes first, and nvim and the
LSP spec are evidence, not authority. Every choice argued from "nvim does" or "the spec default is" is
restated as a user benefit: § 2's framing, 3a and 3b, the kill-switch, Q1 and the size and cap rationales.
- Q1 is decided as ruse's choice: keep syncing servers that declare None or nothing. The parity slice became
  a re-evaluation trigger.
- Q2-Q4 are recorded as maintainer decisions with their rationale.
- Nits taken:
  - lane accounting (0, bounded by the pinned snapshot, recomputed when `sent` drops);
  - the lone-`\r` flag resets on each replacement;
  - the `end_pass` re-sync skips the spawn and trust path;
  - D-085's "Lifetime" drops "only".

### Revision 3

Revision 3 answers the second review of revision 2 (`173a8f0d`), which confirmed the direction, the stall
probe, the ordering, the versions and the snapshot claims.
1. **Dead or degraded clients:** Decision 5 no longer drops entries on `retire`, which runs every pass for a
   client that cannot answer. Entries go only when a client is removed or replaced (a new `client_gen`). The
   sync is a no-op while `!client.answers()`. Added a test that neither `didOpen` nor `didChange` is built.
2. **2c across a close:** merging and the cap tally are scoped to a URI's open generation, and a queued
   `didClose` or `didOpen` ends merging into earlier items. Added a writer test for [deferred full,
   `didClose`, `didOpen`].
3. **Lone `\r` with deferred text:** the writer scans at pop, before writing, and publishes the flag through
   the item; the loop reads "unknown" as set. `sent` also updates on each snapshot replacement (R1 step 4).
4. **Startup re-sync:** `end_pass` syncs again when a client became ready during the pass, so the change
   reaches the server with no further key. The Startup test asserts it.

Nits taken:
- The collapse path is measured (cap lowered to 16 KiB, 5,000 keys), and the probe now parses frames, so a
  `Content-Length` header split across reads counts once.
- The request-reordering note covers in-place replacement and hover's `Show`.
- A deferred item counts against the lane at the bytes it alone pins.
- 1D records on every revision-bumping path, with the fold formula.
- D-080's trigger is "proposed; maintainer to confirm".
- Q4 is answered.

### Revision 2

Revision 2 answers the independent review of revision 1 (`55babf62`). The review confirmed the premise, the
diff equivalence and the lossy whole-line claim.
1. **Options:** added 1a (full text serialized off the loop) and 1D (dirty-span hint), measured both, and put
   them in the table. 1a is combined as 2c's fallback frame; 1D is slice 2.
2. **Writer:** 2b's cost claim was wrong, because the writer pops before writing. It was measured with a
   stalled-server probe and withdrawn for 2c (a cap plus a deferred full item). A stalled-server test was
   added.
3. **Lifetime:** added Decision 5. `sent` belongs to one (document, client) pair, and updates only on a queued
   or held frame. The failure row about #963 was corrected: there is no restart path today.
4. **Memory:** corrected in R5. An unfocused edit pins the text (now dropped), and nothing is shared above
   32 MiB.
5. **Snapping:** now holds in both views. Units are defined as `utf8_chunks` output, as in `model.rs`.
6. **`input_edit`:** the speed-up claim was overstated (`point_at` dominates). Measured and dropped from the
   slices.
7. **`Document::snapshot()`:** shown to be paid by the frame already (`frame.rs:565` → `begin_pass`).
8. **Startup:** 2b-ii re-costed and adopted.
9. **Slices:** the table now lists the spec and doc updates.
10. **Q1:** reframed as a recorded divergence with a parity follow-up. Q2 and Q3 take the maintainer's answers.

Nits taken: request reordering under coalescing (Decision 2), the sync keyed on (revision, eol), remote (R6),
D-083 status (criterion 2, Decision 1), R2's line lookups, and the nvim citations.

## D-record draft

See D-085 in `spec/DECISIONS.md`; it is open until accepted.

## Appendix: the probes

Standalone release binaries depending only on serde_json 1.0.157.

```rust
// illustrative: abridged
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
// 1D: trim only inside [lo, len - suf) as the hint gives it; asserted equal to the unbounded diff.
// Text: `    fn frobnicate(&mut self, x: usize) -> Option<"str"> { self.map.get(&x).cloned() } // héllo 🦀`
// repeated to 2 MiB and to 100 MB; one `x` inserted at the middle and 10 bytes from the end.
//
// Stall probe: a real `std::io::pipe`; the server thread sleeps 400 ms, then reads, pausing 4 ms per MiB,
// and parses Content-Length frames (a header split across reads counts once). The 2 MiB didOpen frame is
// queued first; then 120 keys at 16 ms. Per rule: the full texts chosen, built on the main loop or on the
// writer, the main loop's total, the bytes and messages the server received. Two runs, rev 2 / rev 3:
//   today: 120 full, 120 on the loop, 1,155.6 / 667.5 ms, 209.5 / 226.8 MB (105 messages)
//   2b eager: 16 / 17 full, all on the loop, 80.0 / 78.1 ms, 4.3 MB
//   2b + deferred full: 21 / 20 chosen, 0 on the loop, 1 on the writer, 2.9 / 3.2 ms, 4.3 MB
//   2c (cap min(full, 1 MiB)) + deferred full: 0 full, 3.5 / 5.8 ms, 2.2 MB in 121 messages
//   2c collapse path (cap 16 KiB, 5,000 keys at 1 ms): 191 chosen full (each only replaced the queued item),
//     1 built on the writer, 0 on the loop; 142.5 ms on the loop in all (load average 247); 5.5 MB in 4,744
//     messages
```
