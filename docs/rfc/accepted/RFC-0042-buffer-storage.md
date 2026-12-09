---
doc: rfc
project: ruse
title: "RFC-0042: Buffer storage for large files: scans off the keystroke path first, then line-aligned blocks"
summary: >
  #1672 attributes 50-80 ms per keystroke on a 100 MB file to the whole-buffer copy of the flat
  `Arc<Vec<u8>>`. Measured, the copy is about 3 % of it: the rest is whole-buffer newline scans on the
  keystroke path, and removing nine of them in a prototype takes `x` on 100 MB from 76 ms to 2.7 ms with
  the storage unchanged. This RFC makes that the first slice, the only one scheduled, and records as the
  storage design an own store of line-aligned 16 KiB blocks under `Arc` (bytes, not UTF-8; persistent; no
  dependency), reached API first and representation last when RFC-0026's re-evaluation trigger fires, so
  every slice ships alone behind `Document::bytes()`. ropey and crop
  (UTF-8 only), a piece table and copy-on-write tricks are compared on measurements and rejected.
  Accepted 2026-12-09 (D-083); its nine open questions were decided by the lead under the maintainer's
  delegation, Q2 differently from the recommendation.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/anchor-store.md
  - ../../design/persistence-and-recovery.md
  - ../../design/query-and-snapshot.md
  - ../../operations/testing-and-benchmarks.md
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0008-document-model.md
  - ../accepted/RFC-0012-collapse-to-two-crate-editor.md
  - ../accepted/RFC-0023-per-transaction-journal.md
  - ../accepted/RFC-0025-file-encodings.md
  - ../accepted/RFC-0026-large-file-safety.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/dependencies.yaml
  - ../../../spec/perf-baseline.yaml
---

# RFC-0042: Buffer storage for large files: scans off the keystroke path first, then line-aligned blocks

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-083 decided (design). Accepted 2026-12-09 (maintainer), open questions decided by
  the lead under delegation. Revision 2, after an independent review (§ Changes since review). Its open
  questions were decided by the lead under the maintainer's delegation on 2026-12-09
  ([§ Open questions](#open-questions)): Q2 differently from the recommendation. F stays the storage design,
  but only slice 1 (with #2172 and a shared `Session.initial`) is scheduled now; slices 2-6 wait for
  RFC-0026's re-evaluation trigger.
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-09
- **Decision link:** [D-083](../../../spec/DECISIONS.md) (decided). Amends the mechanism of D-042 (the `TextStorage` trait injected from the
  frontend) and the `DEP-ROPE` reservation; when slice 3 runs, replaces the `lines` field of RFC-0039's
  snapshot and its `DocumentSnapshot::line_starts()` (D-080) with the snapshot's `Text`; amends nothing in D-001, D-002, D-003, D-023, D-039, D-063,
  D-064 or D-067.
- **Issues:** #1672. Touches #1290 (RFC-0026 search slice, not on `main`), RFC-0039 slice 1 (#971, D-080),
  RFC-0038 slice 5 (D-079).

<!-- Hard-to-reverse: this fixes the representation of a Document's text (what every reader of the core
     is written against), whether a dependency enters the kernel's critical path (DEP-ROPE, D-042), and the
     shape of the text API that ~400 functions taking `&[u8]` migrate to. The storage itself stays private
     and reversible; the API and the decision not to depend on a rope crate are the hard parts. -->

Evidence tags: **[code]** read at `main` `aec2525b` (line numbers there); **[measured]** run on this machine
(Apple M2 Pro, 12 cores, 32 GB, macOS 27.2.1, rustc 1.100.1, release profile, the probes of
[§ Appendix](#appendix-probes); each figure is the median of three runs of the probe, each run itself a median
of 21 repetitions unless stated, with the spread of the three as `(lo-hi)`, and the 1-minute load average
recorded); **[bench]** a committed figure in `spec/perf-baseline.yaml`; **[cited]** read in a pinned upstream
(`spec/parity/upstreams.yaml`: nvim v0.12.7 `96097f57`) or in an accepted RFC; **[inferred]** reasoned from the
above, not observed. "MB" in a file size is 10^6 bytes; heap figures are MiB (a 100 MB text is 95.4 MiB).
"RFC-0038"/"D-079", "RFC-0039"/"D-080", "RFC-0040"/"D-081" and "RFC-0041"/"D-082" were proposals on
unmerged branches when this was written; all are accepted with this RFC. RFC-0030/0031 and D-071/072 are on
unmerged branches.
Figures marked "measured by the independent review" come from a non-author agent's probes on `main`
`0396a472` (one commit past `aec2525b`, no measured path touched), with its own texts of 60-100-byte lines.

## Changes since review

Revision 2 answers an independent review (verdict NOT READY, five must-fixes; the premise, the store table
and the call-site counts were verified by re-measurement).

- **M1, RSS growth attributed.** It is `EditList::apply_to`'s `with_capacity(buf.len())` (`edit.rs:241`): a
  growing edit reallocates the text to 2×, and macOS libmalloc keeps the freed large blocks resident. Filed
  as #2172. § Memory, Open question 9 and D-083 rewritten; "not attributed" removed.
- **M2, holders.** The 207 → 302 MiB step is the doubled capacity, not a held revision. The permanent second
  copy is `Session.initial` (`session.rs:157`, `:405`); commit's `entry_text` is a per-command local, not an
  insert session. § Memory, Motivation §3.3, K6, option B and D-083 restated; "3-4× during an edit" is
  [inferred].
- **M3, typing after slice 1.** `track_insert_start` runs once per Insert entry (`insert_state.rs:193`), not
  per key; the prototype's 10.4 ms was #2172. With the fix typing is 2.69 ms. Summary, § The prototype, R1's
  acceptance, the Guide-level text and Open question 2 corrected: F's case rests on files past about
  500 MB-1 GB and on held-version memory, not on 100 MB latency.
- **M4, missed scan.** `undo_target`'s `pos::raw::nth_line_start` (`editor/commit/placement.rs:123`, about
  25 % of `u`) added to §1 and R1; R1 takes in #2172.
- **M5, line-list regression at slice 4.** Recommended option (a): slice 3 moves the TUI `LineIndex`, the
  snapshot's `lines` (D-080), the report and the fold follower onto `Text` line lookups, and its gate counts
  whole line-list builds; slice 4 removes the carry only after that. Keeping a carried list is the fallback.
  R4, R6, the slices table, Side effects and D-083 updated.
- **Nice-to-haves.** N1 multi-transaction keys and composing carries (R1); N2 `push_change` compares
  `Document::line_of` (R1); N3 slice 3's size and parity risk (R6); N4 the scan grep given as a command (re-review: with `dispatch::line_count` and `pos::nth_line_start`), and
  the two `nth_line_start`s told apart (§1); N5 the per-block line-start cache made required (R3); N6
  `Headless` skips the paint, 0.26 ms (§1); N7 no RSS growth at 10 MB (§ Memory, R1); N8 the holders alive
  during `apply` named in option B.

## Summary

1. **The premise is mostly wrong, and the cheap fix is not storage.** On a 100 MB file of 80-byte lines,
   `x` through the real key path costs 76.9 ms (76.4-77.0) [measured]. The buffer copy
   (`EditList::apply_to`) is 2.1 ms of it. The rest is whole-buffer newline scans that run on every key
   whatever the storage: the TUI line index rebuild (38 ms), `count_newlines` in the fold follower and the
   `N fewer lines` report, `line_of` from byte 0 in the change list and `U`'s line tracker. Replacing nine
   such calls with the core's carried line index (a prototype, outside the repo) takes `x` to 2.66 ms
   (2.66-2.72) and `u` from 182 to 108 ms, with the flat buffer unchanged. With a two-line fix to
   `EditList::apply_to`'s capacity (#2172: a growing edit reallocates the new text to twice its size), typing
   goes from 78.1 to 2.69 ms [measured by the independent review]. **Slice 1 does this for every scan on
   the keystroke, insert and undo paths, takes in #2172, and shares `Session.initial` with the opening
   buffer.** It is the only slice scheduled now (Q2, decided 2026-12-09).
2. **After slice 1 the copy dominates what is left** (2.0 of 2.7 ms for `x` at 100 MB; 0.23 of 0.42 ms at
   10 MB), which is D-042's trigger for a storage change. But 2.7 ms is inside a frame: at 100 MB the case
   for a new store is not latency. It rests on files past about 500 MB-1 GB (the copy is linear, about
   20 ms at 1 GB [inferred]) and on memory: every holder of the text holds a whole copy (two at rest today,
   § Memory). The recommended store is **own, in the core, with
   no dependency: line-aligned blocks of at most 16 KiB of bytes under `Arc`**, nvim's memline in shape.
   Measured on the store alone at 100 MB: an edit with the previous version held costs 24 µs instead of
   2.0 ms, a line lookup 2-5 µs, the heap 96.3 MiB for 95.4 MiB of text, and holding an old version costs one
   block, not a copy. A line never spans blocks, so a line is always one contiguous `&[u8]`. **Decided
   (Q2, 2026-12-09): F is recorded as the storage design, and slices 2-6 start only when RFC-0026's
   re-evaluation trigger fires** (a large-file workload becomes a stated goal, or the per-edit cost on an
   edited file passes a frame budget). Neither holds today, and sharing `Session.initial` in slice 1 removes
   half of the at-rest memory argument.
3. **API first, representation last.** A core `Text` value type gets the target API (lines, slices that
   borrow inside a block, chunk iteration, a line index) while still holding today's single buffer; the
   keystroke-path consumers move onto it; only then does `Text` switch to blocks. `Document::bytes()`
   stays throughout, as a materialising escape hatch for the rare whole-buffer consumers (save, `:%s`, LSP
   full text). Every slice ships alone; the switch is private to one type and reverts alone. This order
   applies when slices 2-6 are triggered (Q2).
4. **Nothing persistent changes:** `Edit`/`EditList`/`BytePos`, the anchor store's Fenwick tree, undo
   payloads, RJ01 (schema 1.2 stays), the trace and the parity oracles are untouched; `LineMap`, inverse
   edits, tree-sitter input and search read through `Text`.
5. **Rejected on measurements:** ropey 1.6.1 and crop 0.4.3 (fast, but store `str`: ruse keeps invalid
   UTF-8 bytes as bytes, RFC-0025), a piece table (needs a balanced tree to stay fast; lines straddle
   pieces; its benefits need an mmap the IO-free core cannot do), and copy-on-write in place (at best 2×,
   and the holders of the text `Arc` alive during an edit defeat it).

## Motivation / Problem

### 1. Premise check on `main` (`aec2525b`)

**The representation** [code]. `Document.text: Arc<Vec<u8>>` (`crates/core/src/document.rs:42-45`); every
committed change builds a new `Vec` (`apply_inner`, `:370-371`: `inverse` then `apply_to`) and swaps it in
(`:381`); undo and redo do the same (`reapply`, `:839`, `:853`). `EditList::apply_to` is three
`extend_from_slice` calls into a fresh `Vec` (`edit.rs:240`). `Document::bytes()` (`:137`) hands out the
whole buffer; `text_arc()` (`:147`) an `Arc` clone; `DocumentSnapshot` holds the same `Arc`
(`snapshot.rs:41-45`). The core carries a line index through edits (`line_starts`, `:155-161`; carried by
`carried_line_starts`, `:922`) and the anchor store shifts ranks through a Fenwick tree (`anchor.rs:95-132`,
`Shifts`, since #1124).

**What one key costs** [measured]. The real key path (`ruse_tui::headless::Headless`, which runs the event
loop's frame work before every key), on files of 80-byte word lines, cursor on the middle line, a 100×30
terminal, no highlighting (`.txt`):

| step | 1 MB | 10 MB | 100 MB |
| --- | --- | --- | --- |
| `x` | 0.878 ms (0.869-0.897) | 7.81 ms (7.69-7.83) | 76.9 ms (76.4-77.0) |
| insert-mode `a` | 0.824 ms (0.822-0.828) | 7.03 ms (7.00-7.22) | 78.1 ms (78.1-78.3) |
| `u` (11 in a row) | 1.89 ms (1.88-1.92) | 17.6 ms (17.5-17.7) | 182 ms (181-183) |
| `j` (no edit) | 0.15 ms | 0.15 ms | 0.16 ms |
| RSS after open / after 21 `x` / after 11 `u` / after 21 typed chars | 8 / 10-12 / 11-13 / 11-14 MB | 44 / 45 / 45 / 45 MB | 398 / 399 / 1162 / 3165 MB |
| live heap (malloc `size_in_use`) at the same points, one run | — | — | 207 / 207 / 302 / 302 MiB |

Load average (1 min) 9.1-10.8 during these runs. `Headless` runs the frame work but not the paint; the paint
after an edit on 100 MB costs 0.26-0.28 ms (measured by the independent review), so leaving it out changes
nothing here. The independent review re-measured this table with its own texts (60-100-byte lines): `x`
78.5 ms, typing 78.9 ms, `u` 184 ms at 100 MB. The 100 MB `x` agrees with RFC-0026's PTY measurement
(80 ms, 318 → 419 MB) [cited]; nvim was about 0 ms there [cited, RFC-0026 table].

**Where it goes** [measured]. `sample` of the process looping `xP` on 100 MB (8,170 samples, 10 s), by the
function on top of the stack:

| share | function | the scan |
| --- | --- | --- |
| 40 % | `Session::pre_frame_for` | `LineIndex::refresh_for` rescans every byte on a new revision (`apps/tui/src/app/session/frame.rs:545-546`, `line_index.rs:35-48`): 38.5 ms (37.9-38.5) per rebuild at 100 MB [measured alone] |
| 31 % | `pos::count_newlines` | half from the fold follower's last-line count (`folds/anchored.rs:46-52`, runs with no folds too), half from the `N more/fewer lines` report (`app/report.rs:109-110` before the command, `:193-210` after it); 14.8 ms per whole-buffer count at 100 MB |
| 16 % | `View::push_change` | two `raw::line_of` scans from byte 0 to compare change-list lines (`crates/core/src/editor/view.rs:419-422`); 7.3 ms each at the middle of 100 MB |
| 7.5 % | `LineUndo::on_edit` | `line_of(pre, lo)` from byte 0 (`crates/core/src/line_undo.rs:59-62`, `:107`) |
| 5 % | `_platform_memmove` | **the buffer copy** (`apply_to`), 2.1 ms at 100 MB |

The `u` loop adds `Document::replay`'s scans (`document.rs:594`, `:597`, `:609`, `:612`, `:629`, `:631`:
`raw::line_of`, `undo_cursor::line_count` ×3, `undo_cursor::line_col` ×2) and `Entries::push`'s two
whole-text counts (`undo_cursor.rs:134`), and `undo_target`'s `pos::raw::nth_line_start` from byte 0
(`editor/commit/placement.rs:123`; about 25 % of a `u` in the slice-1 prototype, per the independent
review's `sample` of an `xu` loop). Entering Insert adds `track_insert_start`'s `raw::line_of`
(`editor/commit/insert_state.rs:199`), once per entry, not per typed key (`:193`).

**The prototype that settles it** [measured]. In a copy of `main` outside the repo, nine call sites were
changed to read the core's line index or to look only between two positions (§ Appendix, `s1`): the frame's
`LineIndex` copies `Document::line_starts()` instead of rescanning; the fold follower and the report count
lines from it; `run_resolved_cmd`'s `'foldopen'` line uses `Document::line_of`; `push_change` asks whether a
newline lies between the two positions; `LineUndo::on_edit` takes the line from the index. Storage unchanged:

| step | 1 MB | 10 MB | 100 MB |
| --- | --- | --- | --- |
| `x` | 0.147 ms (0.144-0.180) | 0.417 ms (0.407-0.421) | 2.66 ms (2.66-2.72) |
| insert-mode `a` | 0.150 ms (0.143-0.175) | 0.419 ms (0.414-0.427) | 10.4 ms (10.2-10.9) |
| `u` | 1.17 ms (1.12-1.60) | 10.2 ms (10.2-10.4) | 108 ms (108-108) |
| the same with #2172's capacity fix, 100 MB [measured by the independent review, load 16.6-17.7] | | | `x` 2.65 ms, typing **2.69 ms** (2.63-2.70), `u` 101 ms |

Load average 6.6-7.0. The 10.4 ms of typing in that build is the reallocation of #2172 (the copy done twice,
then page faults on a fresh 190 MiB block), not a scan: with the capacity fix typing costs the same as `x`.
(This RFC's first revision blamed `track_insert_start`; its profile looped `ia<Esc>`, which enters Insert on
every iteration.) `u` still runs the replay and `undo_target` scans above. So slice 1 is worth ~28× on `x` and
typing at 100 MB, and after it the copy is the largest remaining cost of an edit.

**The copy and the line index alone** [measured], per one-byte delete in the middle (`docpath` probe):

| | 1 MB | 10 MB | 100 MB |
| --- | --- | --- | --- |
| `Document::apply` | 0.024 ms | 0.233 ms | 2.01 ms (2.01-2.07) |
| of which `EditList::apply_to` (the copy) | 0.016 ms | 0.216 ms | 2.10 ms |
| `line_starts()` carried through the edit | 0.002 ms | 0.021 ms | 0.228 ms |
| `line_starts()` from scratch | 0.158 ms | 1.54 ms | 15.4 ms |
| TUI `LineIndex` rebuild | 0.379 ms | 3.81 ms | 38.5 ms |
| heap: text / text + core line starts | 1.0 / 1.2 MiB | 9.5 / 11.9 MiB | 95.4 / 119.2 MiB |

Load 14.4-16.3. The core line starts reserve `len / 32` entries (`document.rs:904`), 25 MB for 1.25 M lines
of 80 bytes; that is a separate, small fix (slice 1).

**Memory.** The RSS growth in the table is a bug in the flat store's copy, found by the independent review
and filed as **#2172** (filed in v0.2.14, moved to v0.2.13 with slice 1 by Q9) [measured there; code verified]. `EditList::apply_to` reserves
`buf.len()` (`crates/core/src/edit.rs:241`), so an edit that grows the text overflows on its last
`extend_from_slice`, and the `Vec` doubles to 190 MiB and copies again. The live heap's 207 → 302 MiB step
is that doubled block, not a held revision. The freed large blocks grow each time and cannot be reused, and
macOS libmalloc keeps them resident: after 21 typed characters `vmmap` shows `Malloc Large (empty)` at 2.9 G
resident in 62 regions, and the footprint does not drop over a 40 s pause. A shrinking edit (`x`) fits the
cached block of the same size, so `x` shows no growth. At 10 MB there is none either (44 → 45 MB), below the
allocator's threshold for this behaviour. This RFC's first revision missed it because its isolated loop
(`rssgrow`) reserved the exact size. With an exact reservation, RSS stays at 398-399 MB and the live heap at
207 MiB through `x`, `u` and typing. The fix is independent of D-083.

What stays alive at rest is **two copies**: the Document's text and `Session.initial`
(`apps/tui/src/app/session.rs:157`, cloned at `:405`), the base of a saved trace (`ex_exec/files.rs:61-68`)
[measured by the independent review's counting allocator: four 95 MiB allocations at open, two live]. Other
holders keep a whole revision for a while [code]: the frame's `text_arc` (`frame.rs:541`) until the frame
ends; commit's `entry_text` (`editor/commit.rs:598`), a local for one command; the wanted column
(`editor/want.rs:23-29`, filled at `editor/accessors.rs:212-219`) until the next motion; and, in the
binary (not in `Headless`), the journal writer's clean base (`persist/journal/writer.rs:222-237`) while the
buffer is modified. So memory is 2× the text at rest, and up to 3-4× while such holders overlap an edit
[inferred: the overlaps were not measured in the binary]. Under the flat store each holder is a whole copy;
with blocks each shares all blocks but the edited one, which is one of the two real arguments for F (Q2).

**Who reads the whole buffer** [measured by the compiler]. With `#[deprecated]` put on
`Document::bytes`, `text_arc`, `as_str`, `snapshot` and `DocumentSnapshot::bytes`/`as_str` in a scratch copy,
`cargo check --workspace` reports **210 production call sites** (201 `bytes()`, 8 `text_arc()`, 1 `as_str()`)
in 60 files: 103 in 23 core files, 107 in 37 TUI files; `EditorState::bytes()` (`accessors.rs:137`) adds 19.
`snapshot()` and the snapshot's readers have no production caller (as RFC-0039 found). Downstream, at least
277 core and 125 TUI function signatures take a `&[u8]` named `b`/`buf`/`bytes`/`text`/`old`/`new`/`hay`/`src`
(grep of single-line signatures, so a lower bound, and some of those are a line, not the buffer). The heavy
files are `editor/commit.rs` (21), `session/nested.rs` (11), `workspace/queries.rs`, `workspace/buffers.rs`,
`editor/substitute.rs`, `editor/line_cmds/insert.rs`, `session/ex_exec.rs` (8 each). Whole-buffer line scans
(`pos::line_of`, `raw::line_of`, `count_newlines`, `dispatch::line_count`, `nth_line_start`,
`undo_cursor::line_count`/`line_col`) appear on 183 lines, 174 outside `tests/` directories and definitions
(`git grep -nE '(raw::line_of|raw::nth_line_start|pos::nth_line_start|count_newlines|dispatch::line_count|undo_cursor::line_count|undo_cursor::line_col|pos::line_of)\(' -- '*.rs'`;
a lower bound, since a call through an imported name such as a bare `line_of(` is not counted, and in-file test
modules are). Two functions share the name `nth_line_start`: `pos::nth_line_start` (`pos.rs:158`) and
`pos::raw::nth_line_start` (`pos.rs:195`) scan from byte 0, while `Document::nth_line_start`
(`document.rs:181`) reads the carried index. In this RFC "a scan" is the former, "the index" the latter.

### 2. What other editors do [cited]

- **nvim v0.12.7** keeps a buffer as a tree of pointer blocks over data blocks (`src/nvim/memline.c:5-19`);
  a data block is one 4 KiB page (`MEMFILE_PAGE_SIZE`, `memfile.c:69`) holding whole lines with an index of
  their starts (`DataBlock.db_index`, `memline.c:131-143`), and "if a line is too big to fit in a single
  page, the block containing that line is made big enough to hold the line" (`memline.c:21-23`). Every reader
  asks for one line (`ml_get_buf`, `memline.c:1853`); the line being edited is a separate copy flushed back
  to its block (`ML_LINE_DIRTY`, `memline.c:1988`; `ml_flush_line`, `memline.c:2887`). So an edit costs one line plus one
  block, and an edit inside a 10 MB line copies the line: nvim measured 125 ms for `x` there [cited,
  RFC-0026]. The file's own comment: `"Mom, can we get ropes?" / "We have ropes at home."` (`memline.c:34-35`).
- **Emacs** keeps a gap buffer; RFC-0026 measured about 2 ms per `C-d` on 100 MB [cited].
- **Helix** uses ropey (char-indexed, UTF-8); Zed and xi wrote their own B-tree ropes [inferred: from their
  public repositories, not read for this RFC].

### 3. The problem

1. Every key on a large file pays several whole-buffer scans that do not depend on the storage (§1). They
   are the 50-80 ms.
2. After they go, every edit still pays an O(file) copy: 2.0 ms at 100 MB, linear in size, so about
   20 ms at 1 GB [inferred from the 0.022 / 0.233 / 2.01 ms series], past a 16 ms frame.
3. Every holder of the text holds a whole copy under the flat store: at rest the Document and
   `Session.initial` (2× the text [measured]), and while an edit or a frame runs, commit's `entry_text`, the
   frame's `text_arc`, the wanted column and, in the binary, the journal base (up to 3-4× [inferred]); nvim
   holds 133 MB for the same file [cited, RFC-0026]. (The RSS growth to 3 GB in §1 is a separate bug,
   #2172, not a holder.)
4. The API hands out the whole buffer as one slice, and 210 call sites plus ~400 functions are written
   against that, so any storage change is a migration, not a swap.

## Decision criteria (fixed before the options)

| # | Criterion | Why |
| --- | --- | --- |
| K1 | An edit's storage cost at 100 MB ≤ 0.1 ms, with the previous version held | an edit must stay far below a frame at the sizes the issue names; a snapshot, the anchor sweep's `old` and the holders in §1 hold the previous version |
| K2 | Stores arbitrary bytes, not only UTF-8 | a file no encoding takes is read as UTF-8 with its invalid bytes kept (`docs/design/persistence-and-recovery.md:448`; RFC-0025 `:165`, `:247`); offsets must stay the file's bytes for RJ01 and the trace |
| K3 | Byte offsets are the coordinate | `BytePos`, `Edit`, the anchors, undo payloads and RJ01 are bytes (D-042 seals the coordinate to bytes, D-063) |
| K4 | O(1) snapshot that later edits do not change | INV-QUERY-SNAPSHOT; RFC-0039 and RFC-0038 slice 5 read snapshots off the loop |
| K5 | A line is contiguous, and line ↔ byte lookup is O(log n) or a small constant | most readers are line-local (motions, render, `U`, indent, LSP columns); the line index replaces four scans |
| K6 | Memory near 1× the text, and holding an old version near free | §1 Memory: two whole copies at rest, more while holders overlap an edit |
| K7 | The core stays dependency-light, IO-free and thread-free | D-042 (keep the core dependency-free), D-034 (tier 3 critical review), D-039 |
| K8 | Reachable in slices behind today's API, each shippable, and revertible | 210 call sites (§1) |
| K9 | A very long line is no worse than today or nvim | RFC-0026's 10-17 MB lines |

## Options

All storage figures [measured] by the `store` probe on the same texts: a delete in the middle with the
previous version held ("edit"), typing one byte with it held ("type"), the edit after 10,000 scattered edits
("aged"), the heap after loading, a line lookup, and materialising the whole text ("to_vec"). Three runs,
load 22.7-29.8 (the machine was shared; an earlier set at load 5-9 agreed within 25 % for the stores that
did not change between the two sets).

| store | edit 1 / 10 / 100 MB | type, 100 MB | aged, 100 MB | heap, 100 MB | `line_start`, 100 MB | to_vec, 100 MB |
| --- | --- | --- | --- | --- | --- | --- |
| A. flat `Arc<Vec<u8>>` (today) | 30 µs / 324 µs / 2.04 ms (2.00-2.29) | 2.07 ms | 2.38 ms | 95.4 MiB | (carried index, 0.23 ms per edit) | 2.31 ms |
| B. flat, in place when unshared (`Arc::make_mut` + `splice`) | 29 µs / 315 µs / 3.72 ms; 1.18 ms unshared, 2.68 ms unshared at the file start | 11.4 ms | 3.50 ms | 95.4 MiB (190.8 after growth) | as A | 2.70 ms |
| C. ropey 1.6.1 | 0.5 / 0.5 / 0.5 µs | 0.5 µs | 0.6 µs | 108.3 MiB | < 0.1 µs | 3.66 ms |
| D. crop 0.4.3 | 0.3 / 0.3 / 0.3 µs | 0.3 µs | 0.3 µs | 99.0 MiB | < 0.1 µs | 3.51 ms |
| E. piece table, pieces in a `Vec`, a newline index per source | 0.6 / 0.2 / 0.2 µs | 0.8 µs | **64 µs** (O(pieces)) | 111.4 MiB | < 0.1 µs | 2.32 ms |
| F. line-aligned blocks, 4 KiB | 1.7 / 9.9 / 94 µs | 97 µs | 94 µs | 98.1 MiB | 1.7 µs | 4.85 ms |
| **F. line-aligned blocks, 16 KiB** | **1.3 / 2.3 / 24 µs** | **24 µs** | **24 µs** | **96.3 MiB** | **5.1 µs** | 4.24 ms |
| F. line-aligned blocks, 64 KiB | 4.9 / 3.5 / 7.3 µs | 7.3 µs | 7.4 µs | 95.6 MiB | 3.6 µs | 2.18 ms |

A one-line 10 MB file (the long-line case, `LONG=1`, load 21.9-23.5): an edit in the middle of the line costs
flat 282 µs, ropey 0.5 µs, crop 0.4 µs, piece table 0.3 µs, 16 KiB blocks 321 µs (the line is one block of its
own, copied when edited: the same O(line) as flat and as nvim).

Scanning every byte (count of `e`, 100 MB) costs the same through every store's chunks as through the flat
buffer (15-22 ms, within noise): iteration is not where any store loses.

### A. Keep the flat buffer (and stop after slice 1)

Slice 1 alone gives 2.7 ms per `x` at 100 MB. Fails K1 (2.0 ms at 100 MB, linear), K6 (each holder a copy)
and scales past a frame near 1 GB [inferred]. Costs nothing more. This is the fallback if D-083 rejects F, and
it is the state ruse stays in, with `Session.initial` shared, until RFC-0026's trigger starts slices 2-6 (Q2).

### B. Copy-on-write in place

`Arc::make_mut` edits in place when nothing else holds the `Arc`: 1.18 ms at 100 MB in the middle, 2.68 ms
at the start (a `memmove` of the tail), and the same 2-3.7 ms as A when anything holds it. Something always
does during `apply` [code]: commit's `entry_text` (`editor/commit.rs:598`) is a clone of the text `Arc` taken
before the command runs, and the frame's `text_arc` (`frame.rs:541`) can still hold the revision the frame
read; `Session.initial` is a separate `Vec`, so it does not block the in-place edit. Typing grows the `Vec` by doubling (11.4 ms per typed byte with the old version held,
190.8 MiB after 10,000 edits). At best 2×; fails K1, K4 (a snapshot pins a full copy) and K6.

### C. ropey 1.6.1

Fast (K1, K4, K5 met), but `Rope::from_str` takes a `&str`: fails **K2**. Escaping invalid bytes (as
`pattern::Hay` does for search) changes offsets, failing K3, RJ01 and the trace. Its API is char-indexed with
byte conversions (`byte_to_char` per edit). D-034 cost: 14,373 lines of source, 29 `unsafe` occurrences
(grep), two dependencies (`smallvec`, `str_indices`), no declared MSRV, last stable release 1.6.1 on
2023-10-18 with 2.0 in beta since 2025-08-02 (crates.io). Fails K7 for the core.

### D. crop 0.4.3

Byte-indexed and the fastest store measured, but `Rope::from(&str)`: fails **K2** as C. D-034 cost: 13,250
lines, 23 `unsafe` occurrences, one dependency (`str_indices`), MSRV 1.85, last release 2025-04-25. Fails K7.

### E. Piece table (own)

The original text stays one piece and edits add pieces. Fast while pieces are few; with pieces in a `Vec` an
edit is O(pieces) (64 µs after 10,000 scattered edits, growing), so a real one is a balanced piece tree (VS
Code's), which is a rope by another name. A line straddles pieces after any edit inside it, so K5's
contiguous line needs a copy. Its distinctive benefit, leaving the file's bytes untouched (load without a
copy, mmap), does not apply: ruse decodes and normalises at the persist boundary (RFC-0025, RFC-0024) and the
core is IO-free (D-039), so the original buffer is already a copy. Undo already stores edits (D-005). Heap
111.4 MiB (the per-source newline index).

### F. Line-aligned blocks (own, recommended)

The text is a sequence of blocks; a block holds whole lines, at most 16 KiB, allocated with 16 KiB capacity,
and a line longer than that is a block of its own, sized to the line (nvim's rule, §2). Blocks are `Arc`s; a
`Text` value is an `Arc`'d list of blocks plus a per-block index of byte length and newline count. An edit
copies the one block it touches if something else holds it (in place if not) and re-sums the index; an
edit that overflows a block re-cuts the touched range into blocks. A clone is two `Arc` bumps, so a snapshot,
the anchor sweep's `old` text, the wanted column, commit's `entry_text`, the journal base and the trace base (`Session.initial`) each cost one block
per later edit, not a copy. Meets K1-K8; K9 equals today and nvim. About 300 lines as a prototype
(`stores.rs`, `Chunked`), checked against a `Vec` over 2,000 random edits [measured]; a production version
with the API below and its tests is perhaps 800-1,200 lines [inferred].

The 16 KiB size: 4 KiB pays an O(blocks) index update (94 µs at 100 MB, 24,000 blocks); 64 KiB copies 64 KiB per
edit on small files (4.9 µs at 1 MB against 1.3 µs) and scans more for a line lookup inside a block (17 µs at
1 MB). 16 KiB is also the arm64 macOS page. The O(blocks) term (24 µs at 100 MB) becomes a Fenwick or B-tree
index if 1 GB matters (Re-evaluation).

### Summary

| | K1 edit | K2 bytes | K3 offsets | K4 snapshot | K5 lines | K6 memory | K7 core deps | K8 slices | K9 long line |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A flat | **no** (2.0 ms) | yes | yes | yes | yes (index) | **no** | yes | yes | = |
| B COW | **no** | yes | yes | **no** | yes | **no** | yes | yes | = |
| C ropey | yes | **no** | char API | yes | crosses chunks | 1.14× | **no** | yes | better |
| D crop | yes | **no** | yes | yes | crosses chunks | 1.04× | **no** | yes | better |
| E piece table | aged **no** | yes | yes | yes | **no** | 1.17× | yes | yes | better |
| **F blocks** | yes (24 µs) | yes | yes | yes | **yes** | 1.01× | yes | yes | = (as nvim) |

## Recommendation

**Slice 1 (scans off the keystroke path) now, and F (own line-aligned 16 KiB blocks) as the storage, reached
API first.** No new dependency: `DEP-ROPE` is re-pointed to the own store (§ R7).

**As decided (Q2, 2026-12-09):** slice 1, #2172 and the `Session.initial` share are scheduled now (v0.2.13).
F is recorded as the design that slices 2-6 build, and they start only when RFC-0026's re-evaluation trigger
fires: a large-file workload becomes a stated goal, or the per-edit cost on a file the user edits passes a
frame budget.

## Guide-level explanation

- `x` and typing on a 100 MB file: from 77-78 ms to about 2.7 ms after slice 1 with #2172's capacity fix
  [measured, prototype], and to under a millisecond after the storage slices, if they are triggered (Q2)
  [inferred from the component figures: 2.7 ms minus the 2.0 ms copy and the 0.23 ms carried index]. `u` follows once its remaining
  scans go [inferred: the prototype left the replay and `undo_target` scans, at 101-108 ms].
- Memory: one copy of the text at rest after slice 1, which shares `Session.initial` with the opening buffer
  (two today); after the storage slices, if triggered, about one copy while editing too, instead of more while
  holders overlap an edit (§1), plus a block per old version something holds.
- Nothing a user types or sees changes: same commands, same offsets, same journal and recovery, same parity.
  A very long line edits at the same speed as today (and as nvim).

## Reference-level explanation

### R1. Slice 1: no whole-buffer scan on the keystroke, insert and undo paths

Every whole-buffer scan reached by a key that does not itself need the whole buffer reads the core's index
instead: `Document::line_of`, `nth_line_start`, `line_starts().len()`, or a test between two positions.
The measured list (§1): `frame.rs:545-546` (the TUI index from `Document::line_starts`; this is RFC-0039 R1.2,
which lands first, Q8), `folds/anchored.rs:52`, `app/report.rs:109-110`, `:124-126`,
`:193-210`, `app/session/commands.rs:83`, `:270`, `editor/view.rs:419-422`, `line_undo.rs:107`,
`editor/commit/insert_state.rs:199` (once per Insert entry), `document.rs:594-631` (replay),
`undo_cursor.rs:134`, and `editor/commit/placement.rs:123` (`undo_target`'s `pos::raw::nth_line_start`,
about 25 % of a `u` in the prototype). The slice also takes in **#2172** (`EditList::apply_to` reserves the
exact new length, `edit.rs:241`; moved to v0.2.13, Q9) and makes `Session.initial` share the opening buffer
(an `Arc`) instead of cloning it (`app/session.rs:405`), so the text is held once at rest (Q2, Q9). The slice re-profiles `x`, `dd`, `p`, `u`,
`C-r`, `.`, insert-mode typing, `o`, and keys that make several transactions before a frame (a mapping or
`:normal` with several edits, `xP` as one key sequence) on 100 MB, and fixes what else shows above 1 % of a
key. The core's carry survives one transaction between reads (`carry_line_starts`, `document.rs:166-171`
keeps the starts and one `EditList`; RFC-0039 L1 notes it for `xP`): a second transaction with no read in
between drops them, and the next frame pays the 15 ms rebuild. The slice either makes carries compose
(keep a list of `EditList`s, or apply each to the carried starts at commit) or shows that the
multi-transaction keys stay under the target; recommended: compose, since it is O(lines) per transaction
only when the index was built. `View::push_change` compares `Document::line_of` of the two positions (two
O(log n) lookups); the prototype's test for a newline between them is O(distance), which after `G` is the
whole file. `line_starts_of` reserves by an estimate that does not over-reserve 2.5× (`document.rs:904`).
`LineUndo::on_edit` must not force a fresh index build per edit when nothing read the index (the carry keeps
only a built index, `document.rs:166-171`), so it reads the index only when armed.

Acceptance: on 100 MB through `Headless`, `x` and insert-mode typing under 3 ms (the prototype's 2.65 and
2.69 ms with the capacity fix [measured]) and `u` under 20 ms ([inferred] target: the prototype's 101 ms is
the replay and `undo_target` scans, which this slice removes, over a 2 ms copy); RSS after 21 typed
characters within 10 % of RSS after open (the #2172 check; at 10 MB the growth never appears, so the check
runs at 100 MB). A new bench `large_edit` among the TUI benches, recorded in `spec/perf-baseline.yaml`. No
change to behaviour: the parity corpus and the property tests unchanged.

### R2. `Text`: the core's text value

```rust
/// A Document's text: bytes (any bytes, INV-TEXT-TERMINATED as today), immutable once shared; a clone is O(1).
#[derive(Clone)]
pub struct Text { /* private: slice 2 one Arc<Vec<u8>>, slice 4 blocks + index */ }

impl Text {
    pub fn from_vec(bytes: Vec<u8>) -> Text;
    pub fn len(&self) -> usize;
    pub fn line_count(&self) -> usize;                    // as Document::line_starts().len()
    pub fn line_of(&self, at: BytePos) -> usize;          // O(log blocks + block)
    pub fn line_start(&self, line: usize) -> BytePos;     // clamped to len, as nth_line_start
    pub fn line(&self, line: usize) -> &[u8];             // with its '\n'; never spans blocks
    pub fn byte(&self, at: BytePos) -> Option<u8>;
    pub fn slice(&self, r: Range<usize>) -> Cow<'_, [u8]>; // borrowed inside one block
    pub fn chunks(&self, r: Range<usize>) -> impl Iterator<Item = &[u8]>;
    pub fn apply(&self, edits: &EditList) -> Text;       // the persistent edit
    pub fn to_vec(&self) -> Vec<u8>;                      // O(n), for the escape hatch
}
```

- Coordinates are `BytePos`/`usize` bytes (K3, D-063): no char or UTF-16 index enters the type.
- `apply` takes an `EditList` (disjoint, sorted, INV-TXN) and rebuilds only the blocks the edits touch; a
  `:%s` with 10 M edits touches every block once, O(n) as today.
- `Send + Sync` (plain `Arc` data), no interior mutability that a reader can observe, no IO, no threads (D-039).
- `Document` stores `Text`; `DocumentSnapshot` holds a `Text` clone (INV-QUERY-SNAPSHOT stays structural).

### R3. The representation (slice 4)

- Blocks of at most 16 KiB, allocated with that capacity (so an edit inside a block does not reallocate and
  the allocator's size class fits; the prototype's first version, without it, cost 25 % more heap).
- A block ends just after a `\n`, or at the text's end. A line longer than a block is one block of its own
  length (nvim, §2). So `line(n)` is always one borrowed slice.
- The index: per block, its byte length and newline count, summed; an edit updates the sums from the touched
  block on (O(blocks), 24 µs at 100 MB). **Each block caches its line starts** (built lazily on the first
  lookup inside it, dropped when the block is rebuilt): required, not optional. Without it a lookup scans
  inside the block, 2-5 µs [measured, the prototype has no cache] against about 50 ns for today's binary
  search [inferred], and a frame makes one lookup per visible line plus the cursor's; slice 4's bench counts
  line lookups per frame and gates them at today's cost within 2×.
- After an edit a block below a quarter full merges with a neighbour (the prototype does not merge; the slice
  adds it and a property test that block count stays within 2× of `len / 16 KiB + lines longer than a block`).
- An empty text is one empty block.

### R4. Document internals

- `apply_inner`/`reapply`: `inverse` reads the deleted ranges through `slice` (`edit.rs:258`); the new text
  is `self.text.apply(&edits)`; the `old` text for anchors and tracked positions is the previous `Text`
  clone (O(1)).
- **Anchors.** The Fenwick ranks (`anchor.rs:95-132`) are offsets and do not change. `LineMap`
  (`anchor.rs:632-700`) reads `old`/`new` by byte (`old.get(p)`) and finds lines by scanning around a position
  (`Lines::of`, `:666`); it reads through `Text::byte`/`line_of`/`line_start` instead, which with
  line-aligned blocks is a lookup plus a scan inside one line. The anchor-store design's "rope leaf metadata"
  option (`docs/design/anchor-store.md:283`) is not taken: anchors stay in their own store.
- **Undo.** Payloads stay `EditList`s (`pos`, `del`, `ins: Vec<u8>`), so RFC-0026's bound and cost model are
  unchanged. Replay's cursor and line math read the index (slice 1).
- **Line index.** After slice 1 the TUI `LineIndex` (`frame.rs:545-546`), the report and the fold follower
  read the core's whole `line_starts()` list on every revision, and RFC-0039's D-080 snapshot carries it as
  `lines: Arc<Vec<usize>>`. If slice 4 computed that list from the blocks, every revision would pay O(lines)
  again, the 15 ms per key at 100 MB that slice 1 removed. So, **recommended: slice 3 moves every
  whole-list consumer onto `Text` line lookups** (`line_count`, `line_of`, `line_start`): the TUI
  `LineIndex` becomes a thin wrapper over a `Text` clone (its `nth_line_start`/`line_of` forward to the
  text), the report and the fold follower ask `line_count`, and D-080's `lines` field is replaced by the
  snapshot's `Text` (which carries the index) when slice 3 reaches the snapshot. The materialisation
  counter counts **whole line-list builds** as well as `bytes()` copies, and slice 3's gate is zero of
  either per key. Only then does slice 4 remove the carry (`carried_line_starts`) and its `Vec`;
  `line_starts()` stays as an O(lines) escape hatch counted the same way. The alternative, keeping a carried
  `Vec<usize>` beside the blocks in slice 4, costs 8 bytes per line (10 MB at 100 MB of 80-byte lines) and
  an O(lines) carry per edit, which is what the blocks' index exists to remove; it is the fallback if slice
  3 stalls.
- **`bytes()` and `text_arc()`.** Kept. After slice 4, `bytes()` returns a contiguous copy materialised on
  first call after a change and cached per revision (`OnceLock`), O(n) once; `text_arc()` is replaced by
  `text()` returning a `Text` clone. A debug counter of materialisations lets tests assert that a key path
  makes none.

### R5. Consumers, by what they need

| consumer | today | after |
| --- | --- | --- |
| motions, text objects, operators, `U`, indent, `'.`/change list, the commit path (most of the 103 core sites) | `&[u8]` of the buffer, read near the cursor | `Text::line`/`slice`/`chunks` around the cursor (slice 3) |
| render, folds, the report, `LineIndex` (TUI) | rescans, `bytes()` | the core index and `line` (slices 1, 3) |
| search `/ ? n N * #` (`editor/search.rs:13-24`, `:60-65`: one `&str` haystack of the whole buffer via `pattern::Hay`) | whole buffer per search | RFC-0026 §2's stop-at-first-landing per-line scan (not on `main`: #1290 is closed, but `search_fwd` still collects `search_spans` of the whole buffer) over block chunks; a pattern that can match across lines extends the window through the next blocks until the match ends (slice 5) |
| tree-sitter (`highlight/cache.rs:191` `parser.parse(src, old)`, the `src` copy `:196-197`, `input_edit`'s prefix/suffix diff `:255`) | contiguous text, an O(file) copy and diff per revision | `parse_with_options` with a callback over `chunks` (tree-sitter 0.27.2 has it, RFC-0026 §3), `InputEdit`s from the change's `EditList` (no diff, no copy) (slice 6); highlighting is off above 32 MiB, so this matters below that |
| LSP: full-text `didChange` (`lsp/writer.rs:7`), `LineStarts` per reply (`lsp/model.rs:88-98`) | `bytes()`, rescans | materialise for the full text (already O(n) JSON); positions from `Text` lines and the core index (UTF-16 columns per line) |
| journal: base hash and Checkpoint (`persist/journal/writer.rs:222-237`, `:425`) | `Arc` of the clean text; `whole(...)` over `bytes()` | a `Text` clone (shares blocks); hash and write stream `chunks`; RJ01 bytes identical |
| save, `:w`, filters, `:sort`, `:g`, `:%s`, the trace's result hash | `bytes()` | `to_vec`/`chunks` (O(n), as today, once per command) |

### R6. The slices' order and gates

Slices 2-6 start only when RFC-0026's re-evaluation trigger fires (Q2, decided 2026-12-09); the order and
gates below apply then.

1. **Scans off the key path** (R1), with #2172 and the shared `Session.initial`. No storage change.
2. **`Text` with today's representation.** Document and snapshot hold `Text`; the API of R2 exists over one
   block; `bytes()` returns that block (no copy). Property tests: every `Text` operation equals the same
   operation on a `Vec<u8>` over random edits, both representations behind a test-only switch.
3. **Readers move.** The keystroke paths (commit, motions, operators, render, folds, report, `U`, indent,
   wanted column, commit's `entry_text`, journal base) read `Text`, not `bytes()`, and the whole-list line
   consumers (TUI `LineIndex`, the other panes' `PaneIndexes::refresh` (`line_index.rs:84`, refreshed per
   frame, not on the key path), the snapshot's `lines`, the report, the fold follower) read `Text`'s line
   lookups (R4). Gate: through `Headless`, `x`, `dd`, `p`, `u`, `C-r`, `.`, insert typing, `o`, `j`, `w`,
   `}` on 100 MB make **zero** materialisations and **zero** whole line-list builds (the R4 counter). Can be
   split by area; each part ships alone.
   Size and risk [inferred]: the 210 call sites and the `&[u8]` functions under them (277 core and 125 TUI
   signatures, a lower bound) are most of the work, about 3-5 PRs of 30-60 call sites each, larger than the
   store itself. The risk is parity: a motion rewritten from a whole-buffer slice to line reads can change a
   boundary case (the last line without `\n`, an empty buffer, CRLF), so each part runs the parity corpus and
   adds the slice-2 property test for any helper it replaces. A part that is not converted keeps working
   through `bytes()` (slower after slice 4, never wrong), so slice 4 waits only on the keystroke paths.
4. **Blocks.** `Text` switches to R3. Gate: `large_edit` bench at 1 / 10 / 100 MB and 1 GB; every edit row
   within 2× of its 1 MB value up to 100 MB; live heap after open ≤ 1.2× the text; the 10 MB one-line file no
   slower than today.
5. **Search over blocks** (with RFC-0026's search slice if it has not landed).
6. **Tree-sitter over blocks** (callback input, `InputEdit` from edits).

### R7. `spec/dependencies.yaml`: proposed change to DEP-ROPE (applied by the acceptance PR)

```yaml
  DEP-ROPE:      { purpose: "text storage: the flat buffer today; own line-aligned blocks when RFC-0026's trigger fires (D-083, RFC-0042); no crate", usage: own, tier: 3, criticality: critical, public_api_exposure: none, allowed_layers: [core], alternatives: [crop (byte-indexed; needs UTF-8-only buffers), ropey (char-indexed; UTF-8 only), piece tree], exit_strategy: "Text's representation is private to one type: switch back to one buffer, or to a crate if buffers become UTF-8 only", review: {security: required, performance: benchmark, compatibility: conformance-test} }
```

No new crate enters any `Cargo.toml`. D-042's "behind a `TextStorage` trait … injected from the frontend so
`editor-core` stays dependency-free" is replaced by a concrete core type: with no crate there is nothing to
inject, and a trait would put a generic or a `dyn` call on every byte a motion reads. D-042's sealing of
coordinates to byte offsets stays.

## Slices

| # | Issue | Milestone (proposed) | Scope | Shippable alone |
| --- | --- | --- | --- | --- |
| 1 | to file at acceptance | v0.2.13 | R1 (including `placement.rs:123` and composing carries); #2172's `apply_to` capacity (moved to v0.2.13, Q9); `Session.initial` shares the opening buffer; `large_edit` bench; `line_starts_of` reserve; lands after RFC-0039 slice 1 (#971), which takes the `LineIndex` part (Q8) | yes: 28× on `x` and typing at 100 MB measured in the prototype |
| 2 | to file on the trigger | on RFC-0026's trigger (Q2) | R2 over one block; property tests `Text` ≡ `Vec` | yes: no behaviour or cost change |
| 3 | to file on the trigger (may split) | after 2 | R5's keystroke-path readers onto `Text`; the whole-list line consumers (TUI `LineIndex`, `PaneIndexes::refresh`, D-080's snapshot `lines`, report, fold follower) onto `Text` line lookups; the counter of materialisations and whole line-list builds, and its zero-count test; 3-5 PRs [inferred], the largest and the parity-riskiest slice | yes: each area alone |
| 4 | to file on the trigger | after 3 | R3 blocks with the required per-block line-start cache; merge rule; remove the carry; perf-baseline rows incl. line lookups per frame; RSS check at 100 MB | yes: reverting it is one type |
| 5 | to file on the trigger (or #1290's successor) | after 4 | search over blocks | yes |
| 6 | to file on the trigger | after 4 | tree-sitter callback input and `InputEdit` from edits | yes |

Design-doc updates with the slices: `docs/design/anchor-store.md` (LineMap reads `Text`), query-and-snapshot.md
§2 (the snapshot's text is `Text`), `docs/operations/testing-and-benchmarks.md` (D-042's #1 and #4 resolved),
persistence-and-recovery.md (the journal base shares blocks). PRD, capabilities and config: no change (no
user-visible feature, no option; a block-size option is not offered).

### Tests

- Slice 1: the parity corpus and property tests unchanged; the `large_edit` bench.
- Slice 2: property test, random edit lists on random byte texts (invalid UTF-8 and long lines included):
  `Text` after the edits equals the `Vec`, and `line_of`/`line_start`/`line`/`slice`/`chunks` agree with the
  scans in `pos::raw`; a snapshot reads the same after later edits.
- Slice 3: the zero-materialisation test per key path.
- Slice 4: the slice-2 property tests run against blocks with a tiny block size (64 bytes) so every edit
  crosses boundaries; `assert_invariants` checks the block rules (ends after `\n`, size, merge bound); a
  `cargo-fuzz` target over `Text::apply` (#920's harness).

## Side effects and mitigations

- **A long line edits in O(line)**, as today and as nvim. Mitigation if it matters: let a long line span
  blocks (a byte rope); it costs `line()`'s guarantee (Re-evaluation).
- **Two representations during slices 2-3** only in tests (the switch); production runs one.
- **`bytes()` gets slower after slice 4 for the readers that remain** (one O(n) materialisation per revision,
  4.2 ms at 100 MB for 16 KiB blocks against today's free borrow). Slice 3's gate keeps them off the key path;
  the remaining ones (save, `:%s`, full-text LSP) are O(n) already.
- **More code in the kernel** (~1,000 lines [inferred]) that must be right; the property and fuzz tests are
  the mitigation, and the representation stays swappable.
- **RFC-0039's `Arc<Vec<usize>>` line index in the snapshot** (D-080, slice 1) is replaced by the snapshot's
  `Text` in slice 3 (R4), before slice 4 removes the carry, if slices 2-6 are triggered (Q2); until then it
  stays. RFC-0039 marks the field interim and has its slice 1 callers use `line_of`, `nth_line_start` and the
  line count, so slice 3 replaces one field and not its callers; RFC-0039 names #1672 as its re-evaluation
  condition. Its slice 1 proceeds unchanged and lands before this RFC's slice 1 (Q8).

## Rollback

- Slice 1: per call site, plain code.
- Slices 2-3: `Text` over one block is today's buffer; reverting a reader is local.
- Slice 4: switch `Text` back to one block; nothing outside the type changes; no persisted format depends on
  it (RJ01, trace, recovery unchanged), so no data migrates either way.

## Reference Invariants

- **INV-TXN** — unchanged: every change is a `Transaction`; `Text::apply` is reached only from
  `Document::apply_inner`/`reapply`.
- **INV-UNDO** — unchanged: payloads are `EditList`s; RFC-0026's bound unchanged.
- **INV-ANCHOR** — unchanged semantics; `LineMap` reads through `Text`.
- **INV-QUERY-SNAPSHOT** — strengthened: holding a snapshot costs a block per later edit, not a copy.
- **INV-TEXT-TERMINATED** — unchanged; `Text` holds the same bytes.
- **INV-POS-TYPED** — unchanged: `BytePos` at the boundary.
- **INV-DOC-VIEW** — unchanged: `Text` is Document state; the View holds none (the wanted column holds a
  `Text` clone as it holds an `Arc` today, `want.rs:24`).
- **INV-NO-GLOBAL-STATE** — no global allocator pool or cache.

## Failure modes & Recovery

- A bug in block bookkeeping would corrupt text: `assert_invariants` (debug, property and fuzz tests) checks
  the index against the blocks after every step; the journal replays `EditList`s, independent of blocks.
- Allocation failure during an edit: the edit builds new blocks before swapping, so a failed allocation leaves
  the old `Text` (D-040's atomic apply).
- A materialisation of a huge buffer can fail where today's borrow could not: only the escape-hatch readers
  materialise, and they already copy (save) or hold a second copy today.

## Security impact

None new. No dependency enters the core (D-034 review avoided). Memory per held revision drops from a copy
to a block, which narrows a memory-exhaustion path.

## Performance impact

Measured above. After slice 1, the only slice scheduled now: `x` and typing on 100 MB ≈ 2.7 ms, and the text
held once at rest. The expected end state after slice 4, if triggered [inferred]: `x` on 100 MB ≈ 0.5 ms (2.7 ms minus the copy and the
carried index), RSS ≈ 1.0-1.2× the text. Regressions to watch: a line lookup becomes 2-5 µs inside a block
instead of a binary search over a flat index (the required block line-start cache bounds it, R3), and the per-edit
O(blocks) index update (24 µs at 100 MB). Bench rows: `large_edit` (slice 1), `text_apply`/`text_lines`
(slice 2), re-recorded at slice 4; `edit_apply` and `line_math` re-recorded.

## Compatibility & Migration

No persisted format changes: RJ01 stays at schema 1.2 (`apps/tui/src/persist/rj01.rs:13-32`), the trace and
the recovery flow unchanged. The core API gains `Text` and keeps `bytes()`; `text_arc()` gives way to
`text()` in slice 3 (TUI-internal callers only: 6 in the TUI, 2 in the core).

## Observability

`:checkhealth` (if RFC-0039 slice 3's cache section lands) or `RUSE_LOG` at debug: block count, bytes,
materialisations per revision. The zero-materialisation test is the guard.

## Alternatives

A flat buffer after slice 1 (A), copy-on-write (B), ropey (C), crop (D), a piece table (E), each measured
above. Also considered without a probe:

- **Gap buffer** (Emacs): an edit moves the gap (O(distance)); a contiguous slice needs the gap moved out of
  the way; a snapshot needs a copy (fails K4). Emacs's regex search reads the two sides of the gap as two
  strings [inferred: not read in the pinned Emacs source].
- **A byte rope of our own** (blocks not line-aligned, B-tree index): better on huge lines, but no line is
  guaranteed contiguous, so every line reader needs `Cow`; reconsider if long-line editing becomes a goal.
- **Convert to a rope crate by escaping invalid bytes**: changes offsets (K3), so RJ01, the trace and the
  parity oracles would see other offsets than the file's bytes.

## Rejected approaches

- **ropey / crop in the core**: UTF-8 only (K2) and a dependency on the kernel's critical path (K7).
- **A `TextStorage` trait with the implementation injected from the frontend** (D-042's mechanism): needed
  only to keep a crate out of the core; with an own store it adds a generic or `dyn` cost on every read.
- **Switching storage first, readers later**: until readers move, every key would materialise the whole
  text (4.2 ms at 100 MB), slower than today's 2.0 ms copy and with a second copy in memory.
- **Fixing only the symptom with a larger large-file threshold or a degraded profile**: RFC-0026 already
  turns highlighting off past 32 MiB; the scans and the copy are on every edit.

## Trade-offs

- Own code instead of a maintained crate: about 1,000 lines to own, against UTF-8-only buffers and a crate in
  the kernel.
- Line-aligned blocks keep lines contiguous at the cost of O(line) edits in huge lines (equal to today and nvim).
- 16 KiB blocks: a little slower line lookup than a flat index, much cheaper edits and held versions.

## Re-evaluation conditions

- **Start slices 2-6** when RFC-0026's re-evaluation trigger fires: a large-file workload becomes a stated
  goal (for example editing files near 1 GB, or the memory of held versions), or the per-edit cost on a file
  the user edits passes a frame budget (Q2, decided 2026-12-09).
- Files of 1 GB and more become a goal: measure the O(blocks) index; move to a Fenwick or B-tree index.
- Editing inside lines over ~10 MB becomes a goal: let a line span blocks.
- ruse decides buffers are always valid UTF-8 (a change to RFC-0025): crop becomes a candidate again.
- RFC-0038's off-loop parse lands: the parse reads a `Text` snapshot (`Send + Sync`), already possible.
- The materialisation counter shows a key path back on `bytes()`.

## Open questions

All nine were decided by the lead under the maintainer's delegation on 2026-12-09, after a non-author audit
re-read the code at `main` `3136846b`. Q1 and Q3-Q9 follow the recommendation (Q8 fixes the order, Q9 moves
#2172 into v0.2.13); **Q2 is decided differently from this RFC's recommendation**, and the Status, Summary,
Recommendation, R1, R6, the slices table, Side effects, Performance impact and Re-evaluation conditions are
updated to match. The maintainer accepted the RFC on 2026-12-09 (D-083 decided).

1. **Slice 1 before and independent of the storage decision?** **Decided: yes, v0.2.13.** *Evidence:* the frame
   rebuilds the TUI index from `Document` per revision (`frame.rs:543-546`), and the prototype that reads the
   carried index takes `x` at 100 MB from 76.9 to 2.66 ms with the flat buffer unchanged. Decided by the lead
   under the maintainer's delegation, 2026-12-09.
2. **Adopt F now, or stop at A after slice 1?** **Decided, differently from the recommendation: F (line-aligned
   16 KiB blocks) is recorded as *the* storage design, but only slice 1, #2172 (exact capacity) and sharing
   `Session.initial` with the opening buffer (an `Arc`, not a clone) are scheduled now. Slices 2-6 start when
   RFC-0026's re-evaluation trigger fires**: a large-file workload becomes a stated goal, or the per-edit cost on
   a file the user edits passes a frame budget. *Evidence:* after slice 1 a 100 MB edit is about 2.7 ms, inside a
   frame, and the copy reaches 16 ms only near ~800 MB [inferred]; RFC-0026's accepted reopen condition
   (`RFC-0026-large-file-safety.md:399-401`) does not hold, since no PRD or capabilities goal names large-file
   editing beyond the 32 MiB degraded profile; half of the at-rest memory argument is `Session.initial`'s clone
   (`app/session.rs:405`), which a one-line share removes; and slices 2-3 are 3-5 PRs over ~400 signatures,
   carrying parity risk, that pay off only at slice 4. Decided by the lead under the maintainer's delegation,
   2026-12-09.
3. **Block size.** **Decided: 16 KiB**, confirmed by slice 4's bench including 1 GB when slice 4 runs.
   *Evidence:* the prototype's 4 / 16 / 64 KiB measurements in § F; it matters only once slice 4 runs. Decided by
   the lead under the maintainer's delegation, 2026-12-09.
4. **DEP-ROPE.** **Decided: keep the id, re-point it to `usage: own`** (R7); no crate. *Evidence:* DEP-ROPE exists
   with `exit_strategy: TextStorage trait swap` (`spec/dependencies.yaml:20`), and no rope crate is in any
   `Cargo.toml`. Decided by the lead under the maintainer's delegation, 2026-12-09.
5. **D-042's trait and injection.** **Decided: dropped for a concrete core type**; the byte-offset seal stays.
   *Evidence:* D-042 is the "keep the core dependency-free" record; with no crate there is nothing to inject.
   Decided by the lead under the maintainer's delegation, 2026-12-09.
6. **Long lines.** **Decided: line-aligned; a long line is one block, as nvim's memline.** *Evidence:* it keeps
   `line(n)` one contiguous `&[u8]` (K5), and K9 is equal to today and nvim. Decided by the lead under the
   maintainer's delegation, 2026-12-09.
7. **Keep `bytes()` public?** **Decided: yes**, documented as O(n) after slice 4 and guarded by the
   zero-materialisation test. *Evidence:* save, `:%s` and LSP full text need the whole buffer (R5). Decided by the
   lead under the maintainer's delegation, 2026-12-09.
8. **Order against RFC-0039 slice 1 (#971).** **Decided: RFC-0039's slice 1 lands first and takes the frame's
   `LineIndex` change; this RFC's slice 1 rebases on it.** *Evidence:* both rewrite the same carried line index
   and `frame.rs:545` (RFC-0039 R1.1 changes the carry to `OnceLock<Arc<Vec<usize>>>`), so they should not land
   in parallel. Decided by the lead under the maintainer's delegation, 2026-12-09.
9. **The RSS growth of §1.** **Decided: fix #2172 now, moved from v0.2.14 to v0.2.13 as part of slice 1, and share
   `Session.initial` with the opening buffer in the same slice** (no longer optional). *Evidence:* `apply_to`'s
   `Vec::with_capacity(buf.len())` (`edit.rs:240-241`) reserves the old length, so a growing edit doubles the
   Vec. Decided by the lead under the maintainer's delegation, 2026-12-09.

## D-record draft

See `spec/DECISIONS.md` D-083 (decided, design).

## Appendix: probes

All outside the repository, under the session scratch directory `storage1672/`, against a `git archive` of
`main` at `220e6cfd` (the only change on `main` between it and `aec2525b`, #2167, touches `undo_cursor.rs`'s
mark placement, not a measured path); release profile with `debug = 1`, rustc 1.100.1.

- **Texts.** `common.rs::text(mb)`: 80-byte lines of ten words, `NEEDLE` on the last line; `LONG=1` turns the
  newlines into spaces (one line).
- **`e2e`** (depends on `ruse-tui` by path): `Headless::visiting_sized(Vim, file, 100, 30)`, `{mid}G`, then
  21 × `x`, 11 × `u`, `i` + 21 × `a`, 21 × `j`, each key timed alone; RSS by `ps`, live heap by
  `malloc_zone_statistics`. Three runs per size. `LOOPX=<keys>` loops for `sample` (10 s, 1 ms interval).
- **`s1`**: the same, built against a copy of `main` with nine of R1's call sites changed (`line_index.rs`
  `refresh_from`, `frame.rs:545-546`, `folds/anchored.rs:52`, `app/report.rs` four sites,
  `session/commands.rs:270`, `editor/view.rs:419-422`, `line_undo.rs:107` with `document.rs:374`).
- **`docpath`** (depends on `ruse-core`): `Document::apply` of a one-byte delete in the middle, with and
  without the line index built; `EditList::apply_to`, `inverse`, `pos::line_of`, `count_newlines`, a fresh
  and a carried `line_starts()`, the TUI `LineIndex` rebuild.
- **`store`**: the prototype stores of § Options behind one trait (`stores.rs`); `store check` verifies each
  against a `Vec<u8>` after 2,000 random edits (deletes up to 200 bytes, inserts of `z`, `new\nline\n`, `\n`)
  and five line lookups.
- **`rssgrow`**: 50 typed bytes on 100 MB with the previous version held, RSS and live heap, flat, 16 KiB
  blocks, crop. Its flat store reserves the exact new length, unlike `apply_to`, which is why it did not
  reproduce #2172 (independent review).
- **Independent review's probes** (`rfc13/probe42/` in the session scratch directory): the same `Headless`
  path on main, on the slice-1 prototype, and on both with the `apply_to` capacity fix; a counting global
  allocator with backtraces (`attrib`); `vmmap` and `sample` of the 100 MB runs.
- **Call sites**: `#[deprecated]` on the six accessors (and on `EditorState::bytes`/`as_str`) in a scratch
  copy, `cargo check --workspace` (production) and `--all-targets`, warnings deduplicated by location.
- **Crates**: `cargo tree -e normal`, crates.io API for release dates and MSRV, `grep -rn unsafe src` and line
  counts of each crate's `src`.
