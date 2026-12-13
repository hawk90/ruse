---
doc: rfc
project: ruse
title: "RFC-0040: Ids, anchors and buffer lifetimes: never-reused handles, anchor generations across a reload, observable retirement"
summary: >
  Four audit issues (#973, #942, #945, #949) and one bug (#2074) ask how the core names buffers, views,
  windows, anchors and changes, and how their ends are seen. This RFC checks each claim against the code,
  measures what the current model costs, and probes nvim v0.12.7 for the user-visible parts. It recommends
  keeping buffer and view ids monotonic and never reused, as nvim's buffer numbers and window ids are,
  and declaring each id's scope instead of adding generations to them. Anchor generations survive
  Document::replacing, which fixes the :e! alias. Retirement becomes a drained list of lifecycle events.
  BufferKind lives on the Document, so RFC-0039 slice 6 can snapshot it. Anchors get nvim-style namespaces.
  A session-local cause number is stamped on each change, for the log only. A minimal first slice fixes
  #2074 alone. Accepted 2026-12-09 (D-081); its ten open questions were decided by the lead under the
  maintainer's delegation, each as recommended.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/anchor-store.md
  - ../../design/buffer-arena-and-global-state.md
  - ../../design/view-window-workspace.md
  - ../../design/stability-and-observability.md
  - ../../design/persistence-and-recovery.md
  - ../../invariants/reference-invariants.md
  - ../../anti-patterns/anti-patterns.md
  - ../accepted/RFC-0008-document-model.md
  - ../accepted/RFC-0018-multi-buffer-arena.md
  - ../accepted/RFC-0034-editable-cmdwin.md
  - ../accepted/RFC-0037-view-local-folds.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/design-requirements.yaml
  - ../../../spec/perf-baseline.yaml
---

# RFC-0040: Ids, anchors and buffer lifetimes: never-reused handles, anchor generations across a reload, observable retirement

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-081 decided (design). Accepted 2026-12-09 (maintainer), open questions decided by
  the lead under delegation. Revision 5, after an independent review and three re-reviews
  ([§ Changes since review](#changes-since-review)). Its open questions were decided by the lead under the
  maintainer's delegation on 2026-12-09, each as recommended ([§ Open questions](#open-questions)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-09
- **Decision link:** [D-081](../../../spec/DECISIONS.md) (decided). Amends the wording of INV-HANDLE and of D-075 (`Scratch` → `NoFile`, the
  retirement "Effect" → a drained list), and the normative texts that call `DocumentId`/`ViewId`/`WindowId`
  generation-checked ([§ Texts amended](#texts-amended)). Narrows
  [stability-and-observability.md](../../design/stability-and-observability.md) §5 and
  [persistence-and-recovery.md](../../design/persistence-and-recovery.md) §2 and §6 for v0, and changes the
  buffer-lifecycle sketch of [buffer-arena-and-global-state.md](../../design/buffer-arena-and-global-state.md).
  Narrows #2137's fold drop on a re-read to the windows showing the buffer (R2). It amends nothing in D-001,
  D-002, D-003 or D-039.
- **Issues:** #973 (handles, WindowId, ID scopes), #942 (anchor owners, ordered index, resolve trace), #945
  (buffer disposition, kind, observable retirement), #949 (transaction ids and the correlation chain), #2074
  (fold anchors alias after `:e!`). Touches RFC-0034 slice 0 (#947), RFC-0037 slice 4 (#2079), #951, and
  [RFC-0038](RFC-0038-central-scheduler.md) (D-079) and [RFC-0039](RFC-0039-query-layer-and-snapshots.md)
  (D-080).

<!-- Hard-to-reverse: this fixes what a DocumentId and a ViewId promise (never reused, or generation-checked),
     which every frontend map, the buffer number users type, RFC-0039's `Gone` rule and RFC-0038's lane keys
     rely on; where a buffer's kind lives (the Document, which the snapshot copies); how the frontend learns
     that something died; and whether the core carries a correlation id. -->

Evidence tags used below: **[code]** read at `main` `80a00aee`; **[measured]** run on this machine (Apple M2 Pro,
darwin arm64, rustc 1.100.1, release profile; probes in [§ Appendix](#appendix-probes)); **[bench]** a committed
figure in `spec/perf-baseline.yaml`; **[probed]** headless nvim v0.12.7 (`nvim -u NONE -i NONE --headless`);
**[cited]** read in a pinned upstream source (`spec/parity/upstreams.yaml`: nvim `96097f57`, Helix `a05c151b`);
**[inferred]** reasoned from the above, not observed. When this was written, "RFC-0038", "D-079",
"RFC-0039" and "D-080" meant proposals on unmerged branches; all are accepted with this RFC.

## Summary

The core names five kinds of thing: buffers (`DocumentId`), views (`ViewId`), windows (an index into a flat
list), anchors (`AnchorId`) and changes (a document's `Revision`). The audit issues ask for generation-checked
handles, a `WindowId`, declared ID scopes, anchor owners, a buffer kind and disposition, a retirement signal,
and a transaction id with a correlation chain to the frame.

The premise check finds five facts that change the shape of the answer.

1. **Buffer and view ids are never reused.** `add_buffer` takes `docs.len() + 1` and `push_view` takes
   `views.len()`, and neither arena ever shrinks [code]. A stale id finds an empty slot, never another
   buffer. This is nvim's model: buffer numbers and window ids only grow, and a wiped one is never handed out
   again [probed B1, W2]. `DocumentId` is also the buffer number users type (`:b 3`, `:ls`, E86). So a
   generation would add nothing to safety, and reusing slots would change buffer numbers.
2. **The cost is the empty slots, and one leak.** A retired View keeps its 4,984-byte slot for the rest of the
   session: 10,000 `:split`/`:close` cycles grow the process from 2.7 MB to 54 MB [measured]. Separately,
   `remove_buffer` gives each window a *new* View of the replacement buffer, so every `:bd` leaves one hidden
   View behind. Each command then pins every hidden View's marks, so after 1,000 `:bd` a motion costs 278-427
   µs instead of 0.8 µs [measured].
3. **The anchor alias in #2074 is real in the core, and still reachable in the TUI.** `Document::replacing`
   (`:e!`, a terminal snapshot) builds a fresh `AnchorStore` whose slots and generations restart at zero. The
   probe reproduces it through the core API: an anchor id from before `:e!` resolves to a different, newer
   anchor after one is created [measured M2]. nvim's extmark ids keep counting across `:e!` [probed X2b].
   For folds on `:e!` the TUI already forgets every View's fold anchors (#2137), so that path is closed. The
   terminal snapshot path and `:g` are not, and an aliased id passed to `remove_anchors` deletes *another
   owner's* anchor (P11, P12).
4. **#2137 drops hidden windows' folds on a re-read; nvim keeps them.** A window that was away keeps its own
   folds, minus those past the new end [probed F1, F2]. This RFC narrows #2137 to the windows showing the buffer.
5. **Several issue claims are stale** (P4, P7, P8, P10 in part, P14, P17): for example the anchor store has
   been offset-ordered with a Fenwick tree since PR #1124, and `len` is O(1) (#942's "sorts on every apply");
   the stability doc already says v0 records no transaction id (#949).

**Recommendation.**

- **Handles.** `DocumentId` and `ViewId` stay monotonic and never reused. Their fields become private, and
  each id type declares its scope. INV-HANDLE accepts "never reused" as an alternative to "generation-checked".
  The arenas keep only live entries, and `remove_buffer` reuses a hidden View. `WindowId` comes with its
  first consumer (#2079).
- **Anchors.** Generations survive `Document::replacing`. On `:e!`, folds in windows showing the buffer are
  dropped, as #2137 already does and nvim does; hidden Views forget their fold anchors but keep their ranges
  that still fit the new text, re-anchored at the replace so they keep following edits (nvim F1, F2;
  RFC-0037 Q2). Anchors gain nvim-style namespaces: a
  `u16` in the slot, which costs no memory [measured]. They allow per-owner counts, a leak check and a
  clear-by-namespace. The resolve trace is deferred.
- **Lifetimes.** The workspace records lifecycle events (buffer wiped, View retired, buffer replaced), and
  the frontend drains them once per pass. One prune pass replaces today's five polls and covers seven maps
  that nothing prunes. The same events drive LSP `didClose` in v0.2.14. `BufferKind` is a field of
  `Document`, with nvim `'buftype'` values (`Normal`, `NoFile`, `Terminal`).
- **Changes.** The transaction id is `(DocumentId, result Revision)`, which already exists. A session-local
  `Cause` number from the frontend is stamped on each change entry, and the frame logs the causes it shows.
  There is no clock in the core and no journal format change.

## Motivation / Problem

### 1. Premise check on `main` (`80a00aee`)

| # | Issue claim | Status | Evidence |
| --- | --- | --- | --- |
| P1 | #973: `ViewId` and `DocumentId` are bare indexes | true | `ViewId(pub usize)` (`crates/core/src/workspace/mod.rs:48`); `DocumentId(pub u64)` (`crates/core/src/document.rs:28`). Both fields are public; the frontend builds `DocumentId(n)` from a typed `:b n` (`apps/tui/src/app/session/ex_line.rs:763`) |
| P2 | #973: retired slots are holes, only anchors use generations | true | `docs: Vec<Option<Document>>`, `views: Vec<Option<View>>` (`workspace/mod.rs:100`, `:102`); retirement writes `None` (`workspace/windows.rs:134`, `:153`, `:186`; `workspace/buffers.rs:360`, `:364`); `AnchorId { slot, gen }` (`crates/core/src/anchor.rs:59-66`) |
| P3 | #973 (implied): a stale id can alias a live one | **false for buffers and views** | ids come from `docs.len() + 1` (`buffers.rs:198`) and `views.len()` (`mod.rs:325-331`, `windows.rs:114`), and no arena shrinks, so an id is never handed out twice (`mod.rs:333`: "never reused"; `assert_invariants` checks slot `i` holds id `i + 1`, `mod.rs:386-397`). **True for anchors** across `Document::replacing` (P11) |
| P4 | #973: `close_focused` retires a document without retiring hidden views naming it (`workspace.rs:854-869`) | **stale** | `close_focused` now retires only the View; the buffer stays loaded and hidden (`windows.rs:123-140`, #736, #1044) |
| P5 | #973: no ID type declares a scope; nothing stops a process-local id leaving the process | true | no scope in any id's doc comment; ID-001/002/003 are `partial` (`spec/design-requirements.yaml:688-733`). By grep, no `DocumentId`, `ViewId` or `AnchorId` appears in `apps/tui/src/persist/` (outside tests), `apps/tui/src/lsp/` or `crates/core/src/trace.rs` today; nothing enforces it |
| P6 | #973: no `WindowId` | true | `Window { view: ViewId }`, windows addressed by index (`mod.rs:62-65`, `windows.rs:44-46`) |
| P7 | #942: `anchor.rs:183-196` sorts on every apply | **stale** | since PR #1124 (after #1122 measured the per-edit rebuild) the order is re-sorted only after inserts or removes (`stale`), edits shift ranks through a Fenwick tree (`anchor.rs:96-132`, `:381-399`, `:427-541`); `anchor_apply/store/100000` 2.1 µs vs 4.2 ms before [bench, `spec/perf-baseline.yaml:24-29`] |
| P8 | #942: `len` and `is_empty` scan all slots | **stale** | `slots.len() - free.len()` (`anchor.rs:283-291`) |
| P9 | #942: an anchor has no owner, no resolve trace | true | `Anchor { offset, track, policy, invalidated, rank }` (`anchor.rs:77-87`); no trace |
| P10 | #945: `close_focused`/`remove_buffer` return bool; only terminals are pruned | **partly stale** | both return `bool` (`windows.rs:126`, `buffers.rs:328`). Pruning is by five polls: terminals against `ws.buffers()` per frame (`session/frame_gather.rs:436-438`), journal writers against `doc_is_live` (`session/frame.rs:251-256`), fold state against `view_is_live` (`session/view_folds.rs:146-163`), `disk_changed`/`disk_warned` against `files` on each disk check (`session/disk_watch.rs:90-93`), and highlighters at each delete site (`ex_exec/files.rs:126`, `keys.rs:421`, `shell.rs:182`). Never pruned on retirement (no `.remove`/`.retain` on a delete path, by grep; `journal_failed` only on a later successful write, `disk_watch.rs:293`): `buffer_used`, `view_mode`, `journal_failed` (`app/session.rs:173-251`), `lsp_docs`, `diagnostics` (`app/lsp_coordinator.rs:162-164`), `nofile_fmt` (`app/write_opts.rs:330`), `scrollback.local` (`app/set_exec/scrollback.rs:23`). No `didClose` is ever sent (no `didClose` in `apps/tui/src`) |
| P11 | #2074: `Document::replacing` restarts anchor slots and generations | **true, reproduced** | `starting_at` builds `AnchorStore::new()` (`document.rs:94-124`); callers `reload_focused` (`:e!`, `buffers.rs:85-104`) and `replace_snapshot` (Terminal-Normal, `buffers.rs:114-159`). M2: the old id resolves to `None` after `:e!`, then to the new anchor's offset once one is created, and `old == new`. **In the TUI, folds on `:e!`/`:e`/`:find` are already safe:** `ViewFolds::edit_reloading` (#2137, `21964367`; `session/view_folds.rs:97-143`, called at `ex_exec/files.rs:321`, `:385`) forgets the fold state and fold anchors of every View on the buffer before a new anchor can be made. **Still exposed:** `replace_snapshot` bypasses `edit_reloading`, so a terminal buffer's fold anchors survive a snapshot as dead or aliased ids; and `:g` (P12). The second hazard is deletion: `Anchored::release` (`folds/anchored.rs:110-114`) and `:g`'s batched `remove_anchors` (`nested.rs:433-435`) remove whatever their ids name, so an aliased id deletes another owner's anchor |
| P12 | #2074 (related): `:g` holds anchor ids across the commands it runs | true | `nested.rs:421-440` resolves `start`/`end` per line; it checks `focused_buffer() == doc_id`, which still holds after `:e!` [code]. Whether `:g` can run `:e!` in ruse was **not run** |
| P13 | #949: `Transaction` holds base revision, edits, origin, group hint only | **mostly true** | also `cursor` and `undo_entry` now (`crates/core/src/transaction.rs:32-49`); no id, correlation, command id or timestamp. `TransactionOrigin` variants carry no payload (`:8-25`) |
| P14 | #949: stability §5/:74 claims v0 records the metadata | **stale** | the v0 scope now says a `Transaction` carries "no id, correlation, command or timestamp" (`docs/design/stability-and-observability.md:88-89`) |
| P15 | #949: no idle timer closes an undo group; LSP batches break by origin only | true | no idle path in `undo.rs`; persistence §6 promises "an idle timeout closes the group" and grouping "by correlation" (`persistence-and-recovery.md:654-660`) |
| P16 | (found) every `:bd` leaks a hidden View | **true, measured** | `remove_buffer` repoints each window with `push_view(replacement)` (`buffers.rs:349-356`), not `view_for_buffer`, so the window's previous hidden View of the replacement stays. RFC-0037 lists this as C2 of slice 4 (#2079, v0.3.1) as a parity item; LEAK: 1,000 cycles leave 1,001 live Views |
| P17 | (found) INV-BUFFER-KIND says the terminal keeps its grid outside any Document | **stale** | Terminal-Normal writes the grid into a Document by `replace_snapshot` (`session/term_normal.rs:20`, `:39`, `:54`, #1007) |
| P18 | (found) #2137 says nvim clears every window's folds on a re-read | **partly false** | `view_folds.rs:97-100` drops the folds of hidden Views too. F1 and the review's re-probe F2: a window away from the buffer keeps its folds, except those past the new end [probed] |

### 2. Measurements

| # | What | Result |
| --- | --- | --- |
| S1 | `size_of` | `Document` 624 B, `View` 4,984 B, `Option<_>` the same (niche); `DocumentId` 8 B, `AnchorId` 8 B [measured] |
| MEM | peak RSS after N `split` + `close_focused` cycles | N = 0: 2.7 MB; N = 10,000: 54.0 MB, so about 5.1 KB per retired View, the slot size [measured] |
| M1s | `Workspace::apply` (one `w`/`b` motion) after N split/close cycles | 0.79-0.99 µs (N = 0), 0.87 (100), 1.2 (1,000), 8.5-8.6 (10,000): about 0.8 ns per empty slot, from `lend`'s scan of every View slot (`mod.rs:206`) [measured] |
| LEAK | live Views after N `add_buffer` + `focus_buffer` + `remove_buffer` cycles | 101 after 100, 1,001 after 1,000; one is shown [measured] |
| M1 | the same motion after N such cycles | 0.81-0.83 µs (0), 28-29 µs (100), 278-427 µs (1,000), 1.4-2.4 ms (3,000). `lend` pins each hidden View's marks and cursor into the document and takes them back (`mod.rs:202-219`, `:250-266`) [measured; two runs] |
| M2 | #2074 through `Workspace::reload_focused` | old line anchor at byte 4; after `:e!` `None`; after one new anchor at 15, the old id resolves to 15 and equals the new id [measured] |
| M3 | removing every anchor of a store (free + generation bump), the cost of retiring them | 1,000: 2.8-4.3 µs; 100,000: 0.22-0.23 ms; 400,000: 0.98-1.08 ms (2.2-2.9 ns per anchor) [measured] |
| M4 | `Document::replacing` of a 4 MB, 100,000-line text | 0.2-0.3 µs (the move, no scan) [measured] |
| L1 | anchor slot layout (struct copied field for field from `anchor.rs:77-107`) | `Anchor` 16 B, `Slot` 24 B with 4 B of padding; a `u16` beside `gen` keeps `Slot` at 24 B; inside `Anchor` it grows `Slot` to 32 B [measured] |
| B0 | committed anchor figures | `anchor_apply/store/1000` 1.1 µs, `/100000` 2.1 µs, `/400000` 2.5 µs; `g_normal/100000` 289 µs [bench, dev profile, `spec/perf-baseline.yaml:24-31`] |

### 3. nvim and Helix

Every probe ran headless in nvim v0.12.7 ([§ Appendix](#appendix-probes)). The oracle pin is v0.12.7
(`spec/parity/upstreams.yaml`, nvim `96097f57`).

| # | Scenario | nvim result |
| --- | --- | --- |
| B1 | three buffers 1-3, `:bwipeout` 1 and 2, a new buffer | **4**: numbers are never reused. After `:%bwipeout!` the next buffer is 5 [probed]. Source: `buf->b_fnum = top_file_num++` (`buffer.c:2051`), looked up through a map (`buffer.c:2052`, `:935`) [cited] |
| B2 | `:bdelete` a file buffer, then `:b N` | after `:bd` the buffer exists, unlisted and unloaded (`1u-`); `:b 1` brings it back as buffer 1, loaded [probed] |
| B3 | `:bunload` | listed, unloaded (`1L-`) [probed] |
| B4 | leave an unmodified buffer with `'nohidden'` / `'hidden'` | unloaded but listed / stays loaded [probed] |
| B5 | a file buffer with `'bufhidden'` = hide / unload / delete / wipe, left with `:e other` under `'nohidden'` | listed and loaded (`:ls!` `h`) / listed, unloaded / unlisted, unloaded (`u`) / gone [probed, p4]. `'bufhidden'=unload` on a modified buffer refuses the switch [probed, p1] |
| B6 | `'buftype'` values | `nofile`, `nowrite`, `acwrite`, `quickfix`, `help`, `prompt` settable; `terminal` refused (E474) [probed] |
| W1-W2 | window ids | p5 (clean: `:only`, two `:split`, close both, `:split`): 1001, 1002, 1003; after closing 1002 and 1003 the next split is **1004**. p1 (an earlier step of the same script had used 1001): 1000, 1002, 1003, next **1004**; `win_id2win(1002)` = 0; `winnr` of 1000 moves from 3 to 2 [probed]. The review's own run: 1000-1002, close two, next 1003. `new_wp->handle = ++last_win_id` (`window.c:5478`) [cited] |
| W3 | tab page handles | closed 2, next 3: never reused [probed] |
| X1 | extmark ids | 1, 2; delete 2; next is **3** [probed]. `id = ++*ns` per buffer and namespace (`extmark.c:61-62`) [cited] |
| X2 | `:e!` on a modified buffer with extmarks | extmarks kept at their row/col; the next new id is 4: **ids keep counting across `:e!`** [probed] |
| X5, X8 | extmark on row 3, file shrinks to 1 line (X5) or gains a line above (X8), `:e!` | stays at `{2,1}` (X5) and at row 3 (X8): extmarks keep their position, they do not follow a diff [probed] |
| X6, X7 | `:bwipeout` / `:bdelete` then `:e` again | new number, no extmarks (X6); same number, no extmarks (X7) [probed] |
| F1 | manual folds in w1, w2 (both on the buffer) and w3 (away), `:e!` in w1 | **w1's and w2's folds are gone**; w3 returns with its stored folds [probed] |
| F2 | w2 (folds 2-3 and 6-7) away; the file is rewritten to 3 lines; `:e!` in w1; w2 returns | the 2-3 fold is kept (closed), the 6-7 fold is gone [probed p5; also the review's probe] |
| C1 | `b:changedtick` across `:e!` | 6 → 8: continues [probed] |
| D1 | `nvim_buf_attach` callbacks | `on_detach` fires for `:bunload`, `:bdelete`, `:bwipeout` and `:e!`; not for hiding [probed]. LSP sends `textDocument/didClose` from `on_detach` (`runtime/lua/vim/lsp/client.lua:1365-1398`, `lsp.lua:972-977`) [cited] |
| U1, U2 | `:e!` then `u` | with `'undoreload'` (default 10000 lines) `u` restores the typed text; with `'undoreload'=0` it does not [probed] |
| N1 | undo-group breaks | `u_sync` callers in `src/nvim` include no timer or idle path; outside Insert mode each typed key syncs (`getchar.c:1284-1288`) [cited] |

**Helix 25.07.1** [cited]: `DocumentId(NonZeroUsize)` is monotonic (`helix-view/src/editor.rs:1738-1741`) in a
`BTreeMap` (`:1073`); `ViewId` (a window) is a generational `slotmap` key (`helix-view/src/lib.rs:41-42`,
`tree.rs:14`). Neither reuses a live id; Helix has no user-visible buffer number.

### 4. The problem

- A stale buffer or view id cannot alias today, but the types allow anyone to make one (`DocumentId(n)` is
  public), and nothing says how far an id may travel.
- Empty slots and leaked hidden Views make long sessions slower and larger (MEM, M1).
- Anchor ids alias across `:e!` and terminal snapshots (#2074), and nvim pins this: its extmark ids keep
  counting. #2137 closes the `:e!` fold path in the TUI by forgetting; the terminal snapshot and `:g` stay
  open, and an aliased id can delete another owner's anchor.
- The frontend learns of deaths by five polls. Seven maps are polled by nobody, and an action that must happen
  once per death (LSP `didClose`, RFC-0038's lane cancellation) cannot be driven by a poll that only answers
  "alive now?".
- There is no buffer kind, so the snapshot (RFC-0039 slice 6), the journal and the LSP cannot ask "is this a
  file buffer?".
- Nothing connects a key press to the changes it made and the frame that showed them.

## Decision criteria (fixed before the options)

1. **Parity:** user-visible numbers and lifetimes match the probes (B1, W1-W3, X1-X2, F1, D1), or the RFC
   records the departure.
2. **Boundaries:** the core stays IO-free, clock-free and thread-free (D-039, D-002). The Document never
   depends on a View (D-003). Folds stay frontend state (D-078).
3. **Safety:** no handle can silently name a different object than the one it was issued for.
4. **Cost:** no per-command work grows with the number of objects ever created, only with live ones.
5. **Slice 1 ships alone** and fixes #2074 without the other slices.
6. **Reversibility:** no persisted format changes in v0.2.13.

## Options

### Handles (#973)

| Option | What | Safety | Cost | Parity |
| --- | --- | --- | --- | --- |
| **H-A (recommended)** | monotonic, never-reused `DocumentId` and `ViewId` with private fields; arenas hold live entries only (an id-sorted `Vec`, binary search) | stale id → `None`, never another object; a debug assert where an id must be live | scans and memory proportional to live objects (MEM and M1s go away) [inferred]; ~29 index sites in `crates/core/src/workspace/` and 56 id constructions repo-wide, most in tests [code] | buffer numbers as nvim (B1); `ViewId` has no nvim counterpart |
| H-B | generational slot handles `{slot, gen}` with slot reuse (Helix's `ViewId`, ruse's `AnchorId`) | stale id → gen mismatch | O(1) lookup, no holes; but a buffer number must then be a second field, or numbers are reused | reused buffer numbers diverge from B1 unless a separate counter is kept |
| H-C | keep holes, box the entries (`Vec<Option<Box<View>>>`) | as today | hole 8 B instead of 4,984 B; one allocation per View; growth stays linear | as today |
| H-D | documentation only (declare scopes, amend INV-HANDLE) | as today | MEM and M1s stay | as today |

H-B solves a problem ruse does not have (reuse) and creates one it does not want (reused buffer numbers). H-C is
the cheapest memory fix but leaves the scans linear in history. H-A is nvim's shape (counter plus map) and
Helix's for documents.

### Anchor generations across `Document::replacing` (#2074)

| Option | What | Cost | Covers |
| --- | --- | --- | --- |
| **A-1 (recommended)** | `replacing` takes the old store and keeps its slot table with every anchor removed and every generation bumped (a "successor" store) | O(slots), 2.2-2.9 ns per anchor (M3); 0.23 ms for 100,000 anchors | every holder: folds, `:g`, later diagnostics |
| A-2 | an epoch in `AnchorId`, bumped per `replacing` | O(1) at replace; `AnchorId` 8 → 12 B; one more compare per resolve | every holder |
| A-3 | the TUI forgets fold anchors on a re-read (what #2137 does today for `:e`/`:e!`/`:find`) | none in core | folds on a re-read only; not terminal snapshots, `:g` (P12) or later holders |
| A-4 | make `:e!` an undoable `Reload` transaction (as `'autoread'` already is, `document.rs:737-748`), so anchors follow the line diff | a diff per `:e!` | `:e!` only, not terminal snapshots; also fixes U1. But anchors would follow content, where nvim's extmarks keep their position (X8) |

A-1 matches X2b (ids keep counting) at the cost of one pass over the slots, which a reload already dwarfs (it
reads the file). A-4 is a separate parity question (U1) and is filed as a follow-up, not decided here.

### How the frontend learns of a death (#945)

| Option | What | Notes |
| --- | --- | --- |
| **R-A (recommended)** | the workspace appends `Lifecycle` events (`BufferWiped`, `ViewRetired`, `Replaced`) wherever it retires or replaces; the frontend drains them once per pass, as it drains `take_beep`/`take_refused` (`mod.rs:302-316`) | catches every path, including those the frontend calls directly (`remove_buffer`, `close_windows_showing`, `only`); bounded by the number of deaths since the last drain |
| R-B | an `Effect` returned from `apply` (RFC-0034's wording) | `remove_buffer`, `close_focused`, `only` and `reload_focused` are called directly, not through `apply`, so they would need their own return values anyway |
| R-C | return values only (`remove_buffer -> Retired`) | every caller must forward them; a missed caller leaks |
| R-D | keep polling | cannot drive a once-per-death action (`didClose`, lane cancel); seven maps stay unpruned |

### Buffer kind and disposition (#945)

- **K-A (recommended):** `BufferKind` is a field of `Document`, with nvim's `'buftype'` names: `Normal` (''),
  `NoFile`, `Terminal`, plus more variants as consumers arrive (`NoWrite`, `AcWrite`, `Help`, `Prompt`,
  `Quickfix`). Where it lives matters: the view-window-workspace table puts "kind" on the Document
  (`docs/design/view-window-workspace.md:178`), and `Document::snapshot` (`document.rs:818-826`) can copy a
  Document field, but it cannot reach the workspace. The *listed* bit stays on the workspace's buffer list.
  "Hidden" is derived (loaded, no window), as in nvim (B4), so it is not stored.
- K-B: the design doc's `Disposition { Listed, Unlisted, Hidden }` and `BufferKind { Ordinary, Scratch, NoFile,
  Interactive }` in parallel workspace arrays. "Hidden" is not a state in nvim. It is the result of
  `'hidden'`/`'bufhidden'` on leaving (B4, B5), and a parallel array cannot reach the snapshot.

The unloaded state (nvim's `:bdelete`/`:bunload`: number kept, Document freed, B2-B3) and `'bufhidden'` are a
later slice. ruse's `:bd` keeps wiping until then, a recorded divergence (`:b N` after `:bd N` gives E86 in
ruse, `ex_line.rs:768`, and reloads in nvim, B2; ruse side **not run**).

### Anchor owners (#942)

- **N-A (recommended):** namespaces. `AnchorNs(u16)` is allocated by the frontend, as
  `nvim_create_namespace` is, and stored beside the generation in the slot, at no memory cost (L1). The store
  gains `count(ns)` and `clear(ns)` (`nvim_buf_clear_namespace`). The core never learns what "fold" means.
- N-B: an owner enum in the core (`Fold`, `Global`, `Diagnostic`). That puts frontend concepts into the core
  (folds are frontend-only, D-078) and needs a core change for each new owner.
- The **resolve trace** (which edit moved an anchor) has no consumer and no open bug that needs it; it is
  deferred. A `cfg(debug_assertions)` hook can be added when one does.

### Correlation (#949)

- **C-A (recommended):** the transaction id is `(DocumentId, result Revision)`. Revisions strictly increase
  per document, also across `replacing` (#687, C1 in nvim), so the pair is unique in a session. `ChangeEntry`
  (`change_log.rs:40-51`) already carries the result revision; the log is per Document, so the pair is the
  log's owner plus that field. The frontend numbers each input it handles (a key, a
  paste, an LSP message, a timer, a PTY chunk) with a session-local `Cause(u64)` and sets it on the workspace,
  as it sets the origin (`mod.rs:224-226`). The core stamps it on each `ChangeEntry`. The frame counts itself
  and logs, at `debug`, the `(doc, revision)` pairs it painted and the newest cause. Nothing is persisted.
- C-B: stability §5's full `TransactionMetadata` (`TransactionId`, `CorrelationId`, `CommandId`, timestamp)
  on `Transaction`. The id duplicates `(doc, revision)`. A timestamp sampled in the core breaks D-002
  determinism and replay; the journal writer already stamps wall time per record (`persist/rj01.rs:128-134`).
  `CommandId` is #951's question (namespaced command ids, D-006).
- C-C: nothing. Then "why did this byte change?" stays unanswerable from the log.

**Undo grouping:** persistence §6's "an idle timeout closes the group" has no nvim counterpart (N1) and no
consumer; this RFC removes it from the doc. Grouping "by correlation" for LSP edits is not needed today,
because one code action is one transaction, and a typed key between two actions already syncs (`Document::sync_undo`)
[inferred]. It is re-evaluated with multi-transaction server edits.

## Recommendation

H-A, A-1, R-A, K-A, N-A, C-A, in the slices below. In short: ids that are never reused (nvim's model)
instead of generations; generations that survive a reload only where slots are reused (anchors); deaths as
drained events; the kind on the Document; namespaces as owners; a cause number for the log.

## Guide-level explanation

Users see four changes, all small:

- After `:e!`, manual folds in windows that show the buffer are still gone, as today (#2137) and in nvim (F1).
  A window that was away now keeps the folds that still fit the new text, as in nvim (F1 w3, F2); today
  #2137 drops them.
- `:bd` no longer slows later commands, and long split/close sessions stop growing (P16, MEM).
- With LSP (v0.2.14), `:bd` and `:e!` close the document on the server, as nvim does (D1).
- `RUSE_LOG_LEVEL=debug` logs which input caused which change and which frame showed it.

Buffer numbers keep their current behaviour: they are never reused (B1).

## Reference-level explanation

### R1. Ids and their scopes (#973, ID-001)

```rust
/// A buffer. Session scope: never reused within a process; shown to the user as the buffer number.
/// Never persisted or sent (ID-003).
pub struct DocumentId(NonZeroU64);      // private; `number()` for display, `Workspace::buffer(n)` to look up
/// A View. Session scope, never reused, never shown or persisted.
pub struct ViewId(NonZeroU64);
/// An anchor. Document scope: generation-checked; the slot table outlives `Document::replacing` (R2).
pub struct AnchorId { slot: u32, gen: u32 }
/// An anchor namespace. Session scope; allocated by the frontend (R4).
pub struct AnchorNs(u16);
/// A change cause. Session scope; logged, never persisted (R6).
pub struct Cause(NonZeroU64);
```

| Id | Scope | Reuse | May appear in |
| --- | --- | --- | --- |
| `DocumentId` | session | never | memory; the UI as a number (`:ls`, `:b`, E86) |
| `ViewId` | session | never | memory |
| window | session | — (index; `WindowId` with #2079) | memory |
| `AnchorId` | one document's store | slot reuse, generation-checked | memory |
| `Revision` | one `DocumentId` | never (continues across `replacing`) | memory; RJ01 records, where it is scoped to one journal (D-064) |
| `MonotonicSeq` (undo node) | one document's history | never | memory; RJ01 |
| `Cause` | session | never | memory; the diagnostic log |
| file path, URI | workspace | — | journal, trace, LSP, remote |

INV-HANDLE is reworded: "a long-lived handle is either never reused in its scope or generation-checked; using a
retired handle is an assert, never a different object." A source-scan test (`no-process-ids`, like D-063's
`no-usize-coords`) fails if `DocumentId`, `ViewId`, `AnchorId`, `AnchorNs` or `Cause` is named in
`apps/tui/src/persist/` (outside tests), `apps/tui/src/lsp/`, `apps/tui/src/remote/` or
`crates/core/src/trace.rs`. ID-003's evidence moves to that test.

**Arenas.** `docs` and `views` become `Vec<(Id, T)>` sorted by id (ids only grow, so a push keeps the order);
lookup is a binary search over live entries; retiring removes the entry. `doc_slot` goes. Every walk in the
workspace (`lend`, `view_for_buffer`, `remove_buffer`, `reload_focused`) then costs live objects only.

**The leak.** `remove_buffer` repoints through `view_for_buffer` (RFC-0037's C2), so a `:bd` reuses the hidden
View of the replacement. This is the same change #2079 lists. It moves earlier because P16 measures a
per-command cost, and #2079's later reuse rule (own View, then the most recent) only changes which hidden View
is picked.

**`WindowId`.** No caller needs a window identity that outlives its View today. RFC-0034 uses a `ViewId` as its
return target, and RFC-0037 slice 4 keeps `last_views` on the `Window` itself. `WindowId(NonZeroU32)`, counting
from 1000 like `win_getid()` (W1), is added by the first slice that keys anything by window. Its scope row is
reserved above.

### R2. Anchor generations survive `Document::replacing` (#2074)

```rust
impl AnchorStore {
    /// The store a replacement Document starts with: no live anchor, every slot free, every generation
    /// bumped, so no id issued before can resolve or alias. O(slots).
    pub(crate) fn successor(self) -> AnchorStore;
}
impl Document {
    pub fn replacing(prev: Document, initial: impl Into<Vec<u8>>) -> Document; // takes id, revision, store
}
```

`reload_focused` and `replace_snapshot` already have the old Document at hand (`buffers.rs:88-92`, `:125-126`).
Every old id then resolves to `None`, so `:g` skips a line whose anchors are gone (`nested.rs:437-440`), and
`Anchored::release` or `:g`'s batched `remove_anchors` can no longer delete another owner's anchor through an
aliased id (P11). The anchor-store doc §6 ("detach and re-anchor on reload") stays a design for session
restore. For a reload, owners decide, as below.

**Folds** (pins #2074's open behaviour against F1 and F2). A dead fold anchor must not stay in the fold
state: `assert_fold_invariants` asserts that every fold anchor of every View, hidden ones included, is live
(`session/frame.rs:507-515`). The order at a replace is fixed, in four steps:

1. **Follow and re-anchor, before the replace.** A hidden View's stored ranges move only when `follow` runs
   against the Document its anchors live in (`reconcile_folds`, `session/frame.rs:101`, `:126`;
   `ViewFolds::copy`, `view_folds.rs:61`). So every View on the buffer first `follow`s its folds against the
   **old** Document and then `anchor`s them there: the two calls `copy` makes (`view_folds.rs:61-62`), as
   `reconcile_folds` does too (`frame.rs:126-130`). Without the follow, a hidden fold at 5-6 whose anchors say
   3-4 after a `:1,2d` through another window would be filtered and re-anchored at the stale 5-6. The
   re-anchor is needed because `follow` (`folds/anchored.rs:42-66`) matches folds to their anchors by the
   *stored* range and leaves the `Anchored` unchanged: a followed range no longer matches its key, and a second
   follow can match it to *another* fold's stored range.
2. **Replace.** Every View on the buffer then **forgets** its fold anchors (they are dead, so they are dropped,
   not released).
3. **Drop, shift, filter** the followed ranges by the table below.
4. **Re-anchor at the replace itself**, against the new Document: build a `LineIndex` at its current revision
   and call `Anchored::anchor`, as `ViewFolds::copy` does for a split (`view_folds.rs:57-61`).

The kept folds of a hidden View thus sit on the lines they had followed to, and keep following edits through
other windows, as RFC-0037 Q2 requires (`view_folds.rs:1-4`); `follow` drops a fold whose lines are later
deleted. No fold is left unanchored while its View is hidden.

Where step 1 runs: `edit_reloading` runs it before `edit` (`view_folds.rs:102-115`), so it also runs when the
command does not re-read (`:e other.txt`). A follow alone would then be wrong: with hidden folds 3-4 and 5-6,
a `:1,2d` elsewhere and `:e other.txt`, the stored ranges become 1-2 and 3-4 while the `Anchored` keys stay
3-4 and 5-6; the next reconcile follows again, the moved 3-4 matches the 3-4 key, and one fold is lost when
the View is shown. Follow plus re-anchor is idempotent: the keys match the ranges again, so the next
reconcile's follow is a no-op. When the command does re-read, the extra anchors die at the replace under A-1
and step 2 forgets them. The three snapshot sites run
it before `replace_snapshot` (`session/term_normal.rs:20`, `:39`, `:54`); the shift by `dropped` needs the
followed ranges as its input too.

| Replace | Views a window shows on the buffer | Hidden Views on the buffer |
| --- | --- | --- |
| re-read (`:e`, `:e!`, `:find`) | folds dropped, as #2137 does today (F1) | **keep their fold ranges that still fit the new text**; a fold ending past the new last line is dropped (F2); the kept ranges are re-anchored at the replace |
| terminal snapshot, `dropped` lines gone from the top | ranges shift up by `dropped`, as `replace_snapshot` already shifts each View's cursor and top (`buffers.rs:129-159`), so a fold stays on the same text; a fold that starts above the new first line or ends past the new last line is dropped; the rest are re-anchored at the replace | the same |

Why at the replace, not when the View is next shown: a kept range with no anchors does not follow edits. A
hidden View keeps 2-3 after `:e!` to a 3-line file; the shown window runs `:2,3d`, leaving one line; another
window runs `:b N`, and `view_for_buffer` reuses the hidden View; `reconcile_folds` (`session/frame.rs:118-131`)
then anchors 2-3 on a one-line buffer, because a default `Anchored` has `rev: None` and skips `follow`
(`anchored.rs:43`), and nothing clamps. `folds::assert_invariants` ("fold outside a N-line buffer",
`folds.rs:419-421`) would panic under `Headless` (`headless.rs:416`), and a release build would draw an
out-of-range fold. Re-anchored at the replace, the 2-3 fold's anchors follow `:2,3d` and the fold is dropped.

The hidden-View column **reverses part of #2137**, which drops hidden Views' folds and says nvim clears every
window's folds on a re-read (`view_folds.rs:97-100`). F1 and F2 (and the review's re-probe) show that nvim keeps
an away window's folds that fit. Dropping the ones past the end keeps #2077's walker
(`folds.rs:417-421`, "fold outside a N-line buffer") from firing for hidden Views at the replace, and
re-anchoring keeps it from firing after later edits. Slice 1 changes `forget_doc` (`view_folds.rs:121-143`) to
this rule. Slice 2 can move only steps 2-4 onto the drained `Replaced` event: by the time the event is drained
the old Document is gone, so step 1 stays at the call sites (or needs a pre-replace hook, which this RFC does
not add). ruse's hidden View plays the part of nvim's
per-window `wininfo` folds for a buffer a window has left; the analogy stops at Q2: nvim leaves those folds on
their old line numbers, ruse moves them with edits. nvim was **not probed** for folds in a terminal buffer; the
snapshot row keeps folds on the same text, which is what the cursor shift already does.

### R3. Lifecycle events (#945, retirement)

```rust
pub enum Lifecycle {
    BufferWiped(DocumentId),                       // remove_buffer
    ViewRetired(ViewId),                           // close_focused, close_windows_showing, only, remove_buffer
    Replaced { doc: DocumentId, reason: Replace }, // reload_focused (Reload), replace_snapshot (Snapshot)
}
impl Workspace { pub fn take_lifecycle(&mut self) -> Vec<Lifecycle>; }
```

- The session drains it once per pass, before the frame, and runs **one** prune over every
  `DocumentId`/`ViewId`-keyed map (P10's list, plus `Files`, highlighters, terminals, fold state, journal
  writers, `disk_changed`/`disk_warned`). The five polls become this pass.
- A debug walker (beside `assert_fold_invariants`, `session/frame.rs:490-510`) asserts that no frontend map
  holds a retired id. RFC-0034's "debug assert on a `Files` key with no live buffer" is this walker.
- In v0.2.14 the LSP coordinator sends `didClose` on `BufferWiped`, and `didClose` + `didOpen` (or a full
  `didChange`) on `Replaced { Reload }`, matching D1. RFC-0038's `Pty(DocumentId)` lane cancel and its
  view-scoped task cancel consume `BufferWiped` and `ViewRetired`.
- The list holds the deaths since the last drain, and has no assert: a caller that never drains (core tests,
  benches, the MEM run's 10,000 split/close cycles) keeps a list of a few bytes per death (about 160 KB for
  10,000 [inferred from the enum size]). The session drains every pass.

RFC-0034 slice 0 asks for "the retirement Effect". This RFC delivers it as this drain, for the reason under
R-B. D-081 amends D-075's wording (`Effect` → a drained list, `Scratch` → `NoFile`).

### R4. Buffer kind (#945, INV-BUFFER-KIND)

```rust
pub enum BufferKind { Normal, NoFile, Terminal }    // nvim 'buftype' '', nofile, terminal
impl Document { pub fn kind(&self) -> BufferKind; pub fn set_kind(&mut self, k: BufferKind); }
// workspace: add_buffer_of(kind, bytes, name); the listed bit on the buffer list.
```

- `Terminal` is set where the terminal buffer is created (`ex_exec/shell.rs:143`). The journal, the LSP
  coordinator and the quit guard read the kind instead of `terminals.contains_key`.
- `NoFile` is RFC-0034's Scratch (nvim's cmdwin has `'buftype'` `nofile`). This RFC proposes the `'buftype'`
  name, so `:set buftype?` maps one to one.
- `Document::snapshot` copies `kind`: this is **RFC-0039 slice 6**, and with K-A it is one field and one line
  in `snapshot.rs`.
- INV-BUFFER-KIND's marker becomes "partly enforced: `Terminal` replaces its text by snapshot, with no undo
  (`replace_snapshot`)"; the stale "outside any Document" sentence goes (P17).

### R5. Anchor namespaces (#942)

```rust
impl Document {
    pub fn create_anchor_in(&mut self, ns: AnchorNs, at: BytePos, bias: Bias, policy: AnchorPolicy) -> AnchorId;
    pub fn anchor_count(&self, ns: AnchorNs) -> usize;    // O(1): a count per namespace
    pub fn clear_anchors(&mut self, ns: AnchorNs) -> usize; // O(A)
}
```

Namespace 0 is "unowned" (today's callers until each migrates). Folds, `:g` and (v0.2.14) diagnostics each
allocate one. The leak check: for each namespace, the store's count equals what its owner holds (the fold
walker already lists fold anchors, `frame.rs:507-512`). `:checkhealth` shows the counts. The anchor-store
doc's "Observability" section is amended to say this, and that the resolve trace is deferred.

*Amendment (slice 6, #942):* `Document::anchor_count()` stays the total over every namespace (an existing
caller reads it); the per-namespace count is `anchor_count_in(ns)`. `clear_anchors` is `O(slots)`.

### R6. Cause and frame (#949)

```rust
impl Workspace { pub fn set_cause(&mut self, c: Cause); }   // beside set_origin; pure data
// ChangeEntry gains `cause: Option<Cause>`; RJ01 does not write it (no format change).
```

The session numbers each input it handles, sets it before running it, and counts frames. Three `debug` events
go through `apps/tui/src/log.rs`: `input` (cause, kind of input, never the key text), `change` (cause, doc
path id, base and result revision, origin) and `frame` (frame number, the newest cause, and the
`(doc, revision)` pairs painted). They follow the log's privacy rules (`log.rs:10-16`). Stability §5 and
persistence §2 are amended: the v0 chain is cause → `(doc, revision)` → frame. `command_id` waits for #951,
and the timestamp stays the journal writer's.

*Amendment (slice 7, #949; D-081's #949 amendment):* the `change` event does not come from `ChangeEntry`. The
change log records only while a journal writer has turned it on (`record_changes`, off by default), so only
journaled buffers have entries: not the unnamed or a scratch buffer, not under `'noswapfile'` or
`'updatecount'` 0, not without a state directory or in a session without rescue. A chain read from it would stop
there silently. Instead each `Document` keeps a change-metadata record of its own, `ChangeMeta { cause,
base_revision, result_revision, origin }` with no edits, one per revision bump; `origin` is `None` for a
`Document::replacing` (a re-read or a terminal snapshot, which is no transaction). It is off by default (a change
pays one branch), switched on for every buffer but a terminal's by `Workspace::record_change_meta` while the log
wants `debug` events (a terminal's lines are no edit, and a streaming one would flood the log), and bounded at `CHANGE_META_CAP` (1024) entries between drains, past which changes are counted and
logged as `change.dropped`. The session drains it once per pass and again before each painted frame
(`apps/tui/src/app/session/chain.rs`); a buffer wiped before the drain hands its record to the workspace, so a
change made by the input that wipes it is still logged. `ChangeEntry.cause` is still stamped, as above, and RJ01 still does not
write it. The workspace keeps the cause and stamps it on every buffer (`set_cause`), including one made later.
The inputs numbered are a key (`key`, `replayed_key`), a paste, one event-loop pass (`pass`: the lanes' PTY and
server output, the LSP edits applied after the paint, timers) and the idle disk look (`disk`); a language
server's messages are numbered per pass, not per message. The disk look is numbered on the idle timer and on
focus gain. A key, a paste and a disk look log their `input` at once; a pass logs its `input` only just before
its first `change`, and a `frame` is logged only when a change was logged since the last logged frame, so an idle
or streaming loop (`RUSE_SCHED=tick`, a terminal's output) adds no lines. The frame is counted where the paint
gathers its input (`with_frame_input`), not in the event loop; its number counts every painted frame.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? | Size [inferred] |
| --- | --- | --- | --- | --- | --- |
| **1** | #2074 | v0.2.13 | R2: `AnchorStore::successor`, `Document::replacing(prev, …)`; R2's four steps: every View on the buffer follows and re-anchors its folds against the old Document before the replace (in `edit_reloading` before `edit`, and before each `replace_snapshot`); then `forget_doc` narrowed to R2's table (shown Views dropped as today; hidden Views forget dead anchors, keep the ranges that fit, drop the rest, and are re-anchored at the replace through a `LineIndex`); the terminal snapshot path does the same, shifting ranges by `dropped`; core test reproducing M2 (no alias after `:e!` or a snapshot, no cross-owner removal); TUI tests for F1, F2, a snapshot, R2's `:e!` → `:2,3d` → `:b N` sequence, and follow-before-replace (hidden fold, `:1,2d` through another window, `:e!`: the kept fold is on the followed lines), and no-re-read (hidden folds 3-4 and 5-6, `:1,2d` elsewhere, `:e other.txt`, show: both folds survive at 1-2 and 3-4) | **yes** | S |
| 2 | #945 (retirement) | v0.2.13 | R3: `Lifecycle` and `take_lifecycle`; the one prune pass and the debug walker; slice 1's fold drop moves onto `Replaced { Reload }`; `remove_buffer` through `view_for_buffer` (P16) with a test that 1,000 `:bd` leave one hidden View; a bench `workspace/apply_after_bd_1000` | yes | M |
| 3 | #945 (kind) | v0.2.13 | R4: `BufferKind` on `Document`, terminal buffers marked; journal, quit guard and LSP read it; INV-BUFFER-KIND marker; **unblocks RFC-0039 slice 6** | yes | S |
| 4 | #973 (closes it) | v0.2.13 | R1: private id fields, `number()`/`buffer(n)`, scope doc comments, INV-HANDLE marker (its wording changed at acceptance), ID-001/002/003 evidence, the `no-process-ids` scan | yes | S-M |
| 5 | #2186 (split from #973) | v0.2.13 or v0.2.14 | R1 arenas: live-only `Vec<(Id, T)>`; MEM and M1s re-measured | yes | M |
| 6 | #942 | v0.2.14 | R5: namespaces, counts, `clear_anchors`, the leak walker, `:checkhealth`; folds and `:g` migrate; diagnostics (RFC-0039 slice 4, which lands after this slice and slice 1) start in their own namespace | yes | S-M |
| 7 | #949 | v0.2.14 | R6: `Cause`, `ChangeEntry.cause`, the three log events, doc amendments (stability §5, persistence §2 and §6). *As landed:* the `change` events come from a `ChangeMeta` record on with the log, not from the journal's change log (R6 amendment) | yes | S |

**#973** closes with slice 4. Its acceptance ("generation-checked `DocumentId`, `ViewId`, `WindowId`") is
restated as "never reused or generation-checked", and its `WindowId` part moves to #2079 (the acceptance PR
edits both issues). Slice 5 gets its own issue (#2186).

Follow-ups filed by the acceptance PR (next milestone, per the follow-up rule): `:e!` undoable under
`'undoreload'` (U1); `:bdelete`/`:bunload` keep the number and unload (B2, B3), with `:ls!` and `'bufhidden'`. `WindowId`
moves to the existing #2079.

### What v0.2.14 (LSP) needs

- **Slice 2:** `didClose` on wipe, close and reopen on `:e!` (D1). Without it, a wiped buffer stays open on the
  server, and `lsp_docs`/`diagnostics` keep its entry (P10).
- **Slice 3:** the coordinator skips `NoFile` and `Terminal` buffers by kind, not by "has a file".
- **Slice 1:** diagnostics stored as anchors (RFC-0039 slice 4) must not resolve through an id from before `:e!`.
- **Slice 6:** diagnostics get a namespace, so a republish clears them in one call and the walker sees a leak.
- **R1's guarantee**, not a slice: RFC-0039's `Gone` (`freshness(ws, doc, base)`) and goto's "requesting
  View still live" guard are exact only if ids are never reused. That is true today, and slice 4 writes it down.

### How RFC-0039 slice 6 is unblocked

RFC-0039 slice 6 is "`DocumentSnapshot` carries `BufferKind`, needs #945". With K-A the kind is a `Document`
field, so slice 6 is `kind: self.kind` in `Document::snapshot` (`document.rs:818-826`) and a getter on
`DocumentSnapshot` (`snapshot.rs:41-45`). It can land in slice 3's PR or right after it. Under K-B (a parallel
workspace array) it would need the workspace to pass the kind into every `snapshot()` call. That is one more
reason for K-A.

### Interactions

- **RFC-0034 slice 0** (#947, v0.2.18) needs a Scratch kind and the retirement signal: slices 2 and 3 provide
  both (`NoFile`, the drain). D-075's "Effect" and "Scratch" are reworded then.
- **RFC-0037 slice 4** (#2079, v0.3.1): C2 moves to slice 2 here; its hide stamps and retention rule are
  unchanged. Retained hidden Views become `ViewRetired` events when the sweep retires them.
- **RFC-0038** (D-079): `LaneKey::Pty(DocumentId)` and the view-scoped cancel read slice 2's events; a
  never-reused `DocumentId` cannot key a new terminal's lane by mistake.

## Test plan

- Slice 1: the M2 scenario as a core unit test, for both `reload_focused` and `replace_snapshot`; a proptest of
  random create/remove/replace sequences that checks no id issued before a replace resolves after it;
  `Workspace::assert_invariants` gains "no anchor id resolves across a replace" through that proptest. A TUI test
  of F1 (w1, w2 lose folds; w3 keeps them) and F2 (w3 keeps 2-3, loses 6-7); a terminal-snapshot test in which
  no fold anchor is left dead and folds shift by `dropped` (`assert_fold_invariants` passes); and R2's
  sequence: hidden View keeps 2-3 after `:e!` to a 3-line file, the shown window runs `:2,3d`, another window
  runs `:b N` onto the hidden View, and no fold lies outside the one-line buffer (the #2077 walker stays quiet
  in `Headless`); and follow-before-replace: a hidden View folds 5-6, another window runs `:1,2d`, then `:e!`
  reloads text that still has those lines; the hidden View's kept fold is 3-4 (the followed lines), not 5-6.
  The same with a terminal snapshot that drops lines: the shift applies to the followed range. And the
  no-re-read case: a hidden View folds 3-4 and 5-6, another window runs `:1,2d`, then `:e other.txt` (wrapped
  by `edit_reloading`, no re-read); when the View is shown again both folds survive, at 1-2 and 3-4. The TUI tests are the pin: the oracle cannot
  drive a file re-read (#2137), so there is no nvim fixture.
- Slice 2: every retire path emits exactly its events (property test over random workspace ops); the debug
  walker runs in the session property tests; the leak test (1,000 `:bd`, one hidden View); the new bench.
- Slice 3: the snapshot carries the kind; a terminal buffer is `Terminal`; the journal skips it.
- Slice 4: the scan test; `:b N` and E86 unchanged.
- Slice 5: MEM and M1s re-run: flat in N.
- Slice 6: counts per namespace after random edits; `clear_anchors` frees exactly its namespace.
- Slice 7: a key that edits two buffers (`:bufdo`, if available, or an LSP workspace edit) logs one cause on
  both changes; no log field carries text.

## Every behavioural claim and its evidence

| Claim | Evidence |
| --- | --- |
| buffer and view ids are never reused in ruse | code (`buffers.rs:198`, `mod.rs:325-334`, `:386-397`); not a runtime probe |
| nvim never reuses buffer numbers, window ids or tab handles | probed B1, W2, W3; cited `buffer.c:2051`, `window.c:5478` |
| a retired View costs ~5 KB for the session | measured MEM, S1 |
| empty slots cost ~0.8 ns each per command | measured M1s |
| every `:bd` leaks a hidden View, and commands slow linearly with them | measured LEAK, M1; cause by code reading (`buffers.rs:349-356`, `mod.rs:202-214`) |
| anchor ids alias after `:e!` | measured M2 (core API). The TUI fold path on `:e!` is closed by #2137 (code reading, `view_folds.rs:97-143`); the snapshot and `:g` paths by code reading; **not run** |
| an aliased id passed to `remove_anchors` deletes another owner's anchor | code reading (`anchor.rs:229-240` matches slot and generation only); **not run** |
| nvim keeps an away window's folds that fit after `:e!`, drops those past the end | probed F1, F2 |
| `:g` can hold ids across an `:e!` it runs | code reading only; **not run** |
| nvim keeps extmark ids counting and extmark positions across `:e!` | probed X2, X2b, X5, X8 |
| nvim drops manual folds of windows showing the buffer on `:e!`; an away window keeps its own | probed F1 |
| nvim detaches buffer listeners (LSP `didClose`) on unload, delete, wipe and `:e!`, not on hide | probed D1; cited `client.lua:1365-1398` |
| nvim's `:e!` is undoable under `'undoreload'` | probed U1, U2 |
| ruse's `:e!` discards undo | code reading (`buffers.rs:82-104`); **not run** |
| ruse's `:b N` after `:bd N` gives E86 | code reading (`ex_line.rs:762-769`); **not run** |
| nvim has no idle undo-group break | cited (callers of `u_sync`); not probed |
| a namespace `u16` beside the generation is free | measured L1 on a field-for-field copy of the structs; on the real type, `Slot` is 24 B with the namespace (`the_namespace_costs_no_memory`, `anchor.rs`, 64-bit targets) |
| one code action is one transaction, so LSP grouping by correlation is not needed today | **inferred**, not checked against every LSP edit path |
| the per-namespace count is O(1) | by construction in slice 6: a counter per namespace in a vector indexed by its number, updated on insert, remove and clear (`AnchorStore::count`); the `anchor_apply` bench shows no change on the edit path |
| the live-only arena makes `lend` cost proportional to live Views | **measured** in slice 5 (#2186): a motion after 10,000 split/close cycles 0.79-0.84 µs (7.6-8.1 before), 0.80-0.82 at N = 0 either way; peak RSS 3.0 MB at N = 10,000 (54.0 before) |
| `'bufhidden'` hide/unload/delete/wipe give listed+loaded / listed+unloaded / unlisted+unloaded / gone | probed B5 with file buffers (p4). A first probe with `:enew` buffers (p1) showed `unload` as unlisted; it is discarded, since `:enew` buffers are not the case `:help 'bufhidden'` describes |

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| `DocumentId(n)` stops compiling outside the core (about 50 lines naming `DocumentId(`, 47 outside comments, and 6-7 naming `ViewId(`, most in tests) | `Workspace::buffer(n)` and a `#[cfg(test)]` constructor; mechanical |
| `DocumentId(0)` is a sentinel in non-test code (`line_index.rs:30`, `highlight/search.rs:43`), and the first View is `ViewId(0)` (`workspace/mod.rs:180`), which `NonZeroU64` forbids | the two sentinels take an `Option<DocumentId>` or a dedicated constant; `ViewId` counts from 1 |
| hidden Views now keep folds across a re-read, reversing part of #2137 | nvim does (F1, F2); folds past the new end are dropped, so #2077's walker holds |
| `Document::replacing`'s signature changes | two callers, both in `buffers.rs` |
| folds of a window away during `:e!` come back (a change from #2137) | it is nvim's behaviour (F1, F2); `docs/parity/vim.md` VIM-FOLD notes it |
| a frontend that forgets to drain `take_lifecycle` grows a list | the debug bound; the session drains once per pass |
| a namespace per owner must be allocated before use | namespace 0 keeps today's callers working until each migrates |
| `ChangeEntry` grows by 16 B | the change log is bounded (`change_log.rs:69-77`) |

## Rollback

Each slice reverts alone. Slice 1 is two core functions and one TUI call site. Slice 2's drain can be removed
and the polls restored. Slice 3's field can be removed (RFC-0039 slice 6 would go with it). Slice 4 restores the
public fields. Slice 5 restores the hole arenas. No slice changes a persisted format, so no migration is
needed either way.

## Reference Invariants

- **INV-HANDLE** (amended): never reused in its scope, or generation-checked. `AnchorId` generations survive
  `Document::replacing`.
- **INV-ANCHOR** (depends): positions stay anchors; a reload retires them, and owners decide.
- **INV-BUFFER-KIND** (partly enforced by slice 3): the kind is on the Document.
- **INV-DOC-VIEW** (kept): the kind and the anchor namespaces live on the Document; the lifecycle list lives on
  the workspace; folds stay in the TUI (D-078).
- **INV-ASYNC-ORDER** (depends): RFC-0039's `Gone` relies on never-reused `DocumentId`s.
- **INV-ORIGIN** (kept): `Cause` sits beside the origin; it does not replace it.
- **INV-NO-GLOBAL-STATE** (kept): the counters live on the `Workspace` and the session, not in statics.

## Failure modes & Recovery

- A stale `DocumentId`/`ViewId` resolves to `None`; where liveness is required (`pane`, `focused`) it stays an
  assert, as today.
- A stale `AnchorId` after a reload resolves to `None`; `resolve` (the panicking form) on one is an
  INV-HANDLE assert, as for a removed anchor.
- An undrained lifecycle list is a debug assert, not a leak in release beyond its entries.
- Nothing here touches the journal, so recovery is unchanged.

## Security impact

None new. The `no-process-ids` scan guards ID-003. The log events carry no text, paths or key contents
(`log.rs` privacy rules).

## Performance impact

Slice 1 adds O(anchor slots) per reload (M3: 0.23 ms per 100,000 anchors), next to a file read. Slice 2
removes the leak (M1: up to 427 µs per command after 1,000 `:bd`). Slice 5 removes ~5 KB per retired View and
the per-slot scan (MEM, M1s). Slice 6 adds no memory per anchor (L1) and one counter update per insert and
remove. Slice 7 adds one `u64` store per change, and log calls that cost a branch when logging is off
(`log.rs:26-28`).

## Compatibility & Migration

No persisted format changes: RJ01, the trace and config are untouched. The core API changes
(`DocumentId` construction, `Document::replacing`) are internal to the workspace's two crates. Buffer numbers
behave as before.

## Observability

The lifecycle drain, the namespace counts (`:checkhealth`) and the three `debug` log events are the
observability this RFC adds. The resolve trace is deferred (N-A).

## Alternatives

H-B, H-C, H-D; A-2, A-3, A-4; R-B, R-C, R-D; K-B; N-B; C-B, C-C (§ Options).

## Rejected approaches

- **Generational `DocumentId` with slot reuse (H-B).** It would reuse buffer numbers (B1 says nvim never
  does), or need a second counter for the number.
- **Dropping only fold anchors on `:e!` (A-3).** It leaves `:g` and later holders aliasing.
- **"Hidden" as a stored disposition (K-B).** In nvim it is derived (B4, B5); storing it creates a state that
  can disagree with the windows.
- **A timestamp or transaction counter in the core (C-B).** The first breaks determinism (D-002); the second
  duplicates `(doc, revision)`.
- **An idle undo-group break.** nvim has none (N1).

## Trade-offs

- Never-reused ids cost a binary search per lookup over live objects (tens) instead of an index. That is far
  below the 0.8 µs of a motion [inferred], and it is re-measured in slice 5.
- Retiring every anchor on reload loses positions an owner might have carried, which nvim's extmarks keep (X2,
  X5, X8). No current owner wants them: folds follow nvim (F1, F2: dropped where shown, kept on line numbers where hidden), and the LSP republishes diagnostics after
  `didOpen`.
- `BufferKind` on the Document means a kind change goes through the Document, not the buffer list. nvim's
  `'buftype'` is also a buffer option.

## Re-evaluation conditions

- A second client or a remote peer needs ids across a process boundary (ID-003): then a persistent id
  (`ResourceId`, RFC-0008 §4) is designed, never these.
- The number of live Views or buffers reaches thousands (binary search, slice 5).
- An anchor owner wants positions kept across a reload (then carry by line, as nvim's extmarks do).
- Persistent undo or an audit trail is designed: then `Cause` may join RJ01 as a minor version.
- An LSP edit spans several transactions in one document: then grouping by `Cause` is reconsidered.

## Open questions

All ten were decided by the lead under the maintainer's delegation on 2026-12-09, each as recommended, after
a non-author audit re-read the code at `main` `3136846b` and probed nvim 0.12.7. The maintainer accepted
the RFC on 2026-12-09 (D-081 decided).

1. **`WindowId` now or with its first consumer?** **Decided: with its first consumer** (#2079, v0.3.1, or the
   layout tree); the `WindowId` part of #973 moves with that issue. *Evidence:* no `WindowId` type exists in any
   `.rs` on `main`. Decided by the lead under the maintainer's delegation, 2026-12-09.
2. **Live-only arenas (slice 5) in v0.2.13, or later?** **Decided: v0.2.13 if slices 1-4 land with time left,
   else v0.2.14.** *Evidence:* `add_buffer` uses `docs.len()+1` (`workspace/buffers.rs:198`) and `push_view`
   `views.len()-1` (`workspace/mod.rs:330`), so the arenas never shrink, but the leak needs thousands of cycles
   (MEM: 54 MB at 10,000). Decided by the lead under the maintainer's delegation, 2026-12-09.
3. **Pull RFC-0037's C2 into slice 2?** **Decided: yes.** *Evidence:* `remove_buffer` calls
   `self.push_view(replacement)` (`buffers.rs:353`), a new View per `:bd`, a measured per-command cost (M1).
   Decided by the lead under the maintainer's delegation, 2026-12-09.
4. **On `Document::replacing`, retire anchors or keep them clamped as nvim?** **Decided: retire** (A-1).
   *Evidence:* the anchor store's only owners are TUI folds (`view_folds.rs`, `folds/anchored`) and `:g`
   (`nested.rs:403`); marks are View `Tracked`, not anchors, and no owner wants a clamped byte offset into new
   text. Decided by the lead under the maintainer's delegation, 2026-12-09.
5. **Folds on `:e!`.** **Decided: yes**: windows showing the buffer drop their folds; hidden Views keep the
   ranges that fit, followed before the replace and re-anchored at it; a terminal snapshot shifts them by
   `dropped`. *Evidence:* nvim 0.12.7 probe: after `:e!` in a second window, that window's folds are gone, while
   the hidden window keeps `foldclosed(3)=3` and `foldclosed(6)=6` (F1, F2). Decided by the lead under the
   maintainer's delegation, 2026-12-09.
6. **`BufferKind` names.** **Decided: nvim's `'buftype'` names (`NoFile`)**; D-081 amends D-075's wording.
   *Evidence:* the parity target is nvim, and RFC-0034's slice 0, which needs the kind, lands only in v0.2.18.
   Decided by the lead under the maintainer's delegation, 2026-12-09.
7. **The retirement signal.** **Decided: a drained list** (R-A). *Evidence:* `remove_buffer` is called directly
   from the TUI (`session/keys.rs:420`, `ex_exec/shell.rs:181`, `ex_exec/files.rs:121`), outside any `Effect`,
   so an `Effect` would miss them. Decided by the lead under the maintainer's delegation, 2026-12-09.
8. **Persist `Cause` in RJ01?** **Decided: no**, until persistent undo or an audit trail asks for it.
   *Evidence:* no consumer exists, and RJ01 schema 1.2 is unchanged by every sibling RFC. Decided by the lead
   under the maintainer's delegation, 2026-12-09.
9. **The resolve trace (#942).** **Decided: defer**; #942 closes with namespaces and counts. *Evidence:* no bug
   asks for it. Decided by the lead under the maintainer's delegation, 2026-12-09.
10. **`:bd` parity.** **Decided: a follow-up issue in the next milestone.** *Evidence:* nvim 0.12.7 probe: after
    `:bdelete`, `bufexists=1 listed=0 loaded=0`, so nvim keeps the number unloaded, which needs a Document-less
    buffer-list entry, its own design. Decided by the lead under the maintainer's delegation, 2026-12-09.

**Ordering with the sibling RFCs** (the lead's implementation order, 2026-12-09; the siblings are accepted with
this one, D-079 to D-083): slice 1 (#2074) goes first, in parallel with RFC-0039's and RFC-0041's slice 1; slice 2
lands before RFC-0038's slice 1 where possible, so its lanes are cancelled from the drain and not from today's
wipe path; slice 3 lands with RFC-0039's slice 6; RFC-0039's slice 4 (diagnostics as anchors, v0.2.14) lands
after slices 1 and 6 here, so diagnostics are born in their own namespace rather than migrated.
*As landed:* RFC-0039's slice 4 (#778) landed before slice 6, an inversion by the lead's decision; its anchors
sat in namespace 0 until the #963 work moved them into the diagnostics namespace slice 6 allocated (#942).

## Texts amended

The acceptance PR rewords the id texts below (INV-HANDLE included) and adds D-075's amendment line; the entries
tied to a slice (the INV-BUFFER-KIND marker: slice 3; buffer-arena "Buffer lifecycle" and "Retirement
observability": slice 2; ID-001/002/003 evidence: slice 4; anchor-store Observability: slice 6; stability §5, persistence §2 and §6: slice 7) are amended by that slice. Each says, today, that buffer, view or window ids are generation-checked (or
describes a freed generation), or promises what this RFC narrows. The list was checked by grep for
`generation`/`Generational` near `DocumentId`, `ViewId` and `WindowId` in `docs/`; a text the grep missed is
amended the same way when found:

- `docs/invariants/reference-invariants.md` INV-HANDLE (R1 wording) and INV-BUFFER-KIND (P17, R4).
- Accepted RFC-0008: lines 9, 48, 83-85, 254-255 and 270 ("generation-checked typed handle"): reworded to "never
  reused or generation-checked", with a note pointing at D-081.
- `docs/design/view-window-workspace.md:146-147` (INV-HANDLE as applied to `DocumentId`/`ViewId`/`WindowId`), the `WindowId(Generational)` / `ViewId(Generational)` sketch at
  `:185-187`, and `:352`, `:384-386`, `:454`, `:680`, `:703`, `:842`, `:977`.
- Accepted RFC-0002 (`RFC-0002-workspace-architecture.md`): `:106`, `:150`.
- Accepted RFC-0010 `:89`, `:191`, `:254`; accepted RFC-0018 `:77`, `:258`, `:382` (generational handles as
  #973); accepted RFC-0037 `:261`, `:567`.
- `spec/ARCHITECTURE.md:62`, `docs/architecture/architecture.md:157` ("generational arena") and
  `docs/architecture/design-requirements.md:101` (narrative).
- `docs/design/query-and-snapshot.md:124`, `:189` (`doc: DocumentId, // typed handle w/ generation`).
- `docs/design/stability-and-observability.md` §1 (`:160`), the v0 scope (`:49`), §7 (`:342`) and §5 (R6).
- Not amended: `register-model.md` (`SlotId`) and `positions-history.md` (anchors, entries) speak of other
  handles, which stay generational.
- `docs/design/anchor-store.md:82` (INV-HANDLE; `:243` is about `AnchorId`, which stays generational) and its
  "Observability" section (R5).
- `docs/design/persistence-and-recovery.md` §2 (the `TransactionMetadata` sketch) and §6 (idle break, grouping
  by correlation).
- `docs/design/buffer-arena-and-global-state.md` `:69`, `:310` (generational handles as #973), "Buffer
  lifecycle" and "Retirement observability" (K-A, R3).
- D-075's wording (`Scratch` → `NoFile`, the retirement `Effect` → a drained list), as an amendment line.
- `spec/design-requirements.yaml` ID-001/002/003 evidence.

## Changes since review

Revision 2 answers the independent review of revision 1 (four must-fixes; the options stand):

- **M1, #2137.** P11 and the Summary now say the TUI's `:e!` fold path is already closed by
  `ViewFolds::edit_reloading`, and name what stays open (terminal snapshots, `:g`) and the cross-owner deletion
  hazard (`Anchored::release`, `:g`'s batched `remove_anchors`). Slice 1 no longer adds a drop. It narrows
  #2137 for hidden Views, says that this reverses part of #2137 (P18, with F1 and the new F2 probe), and
  specifies the hidden-View rule: forget anchors (so `assert_fold_invariants` holds), keep the ranges that fit,
  drop the rest (#2077's walker), re-anchor when shown (superseded in revision 3: at the replace); the same on a terminal snapshot.
- **M2, pruning.** `disk_changed`/`disk_warned` are pruned by `check_disk` (`disk_watch.rs:90-93`): five polls,
  seven unpruned maps, in the Summary, §4, P10, R3 and D-081.
- **M3.** P5's claim that `apps/tui/src/remote/protocol.rs` is missing is removed; it exists.
- **M4.** [§ Texts amended](#texts-amended) lists RFC-0008, view-window-workspace, stability §1, anchor-store and
  D-075.
- Also: which slice closes #973 and where `WindowId` goes; the Fenwick tree is PR #1124's; `ChangeEntry` has no
  `DocumentId`; the `DocumentId(0)` sentinels and `ViewId(0)` against `NonZeroU64`; the construction counts; no
  debug bound on the lifecycle list (tests never drain); no `i2074.jsonl` (the oracle cannot drive a re-read);
  the Summary's stale-claim count; the W1 probe steps; RFC-0039 cited at `0e84ec93`.

### Revision 3 (re-review)

- **N1.** Kept fold ranges are re-anchored at the replace (a `LineIndex` as in `ViewFolds::copy`), not when the
  View is next shown, so hidden folds follow edits (RFC-0037 Q2) and the `:e!` → `:2,3d` → `:b N` sequence
  cannot bring back #2077's panic; that sequence is a slice 1 test. The "[inferred] re-anchored at the next
  reconcile" line is gone. R2's table, slice 1, Q5 and D-081 say so.
- **N2.** § Texts amended adds `query-and-snapshot.md:124`, `:189`; `view-window-workspace.md:352`, `:384-386`, `:454`,
  `:680`, `:703`, `:842`, `:977`; RFC-0002 `:106`, `:150`; RFC-0010, RFC-0018, RFC-0037 and
  `spec/ARCHITECTURE.md:62` (found by a grep for `generation` near the id names);
  `buffer-arena-and-global-state.md:69`, `:310`; "every" is dropped.
- Also: on a terminal snapshot fold ranges shift by `dropped`, like the cursor; the hidden View vs nvim's
  `wininfo` analogy; the construction counts.

### Revision 4 (re-review 2)

- **Ordering.** R2 now runs four steps: follow every View's folds on the buffer against the old Document before
  the replace (in `edit_reloading` before `edit`; before each `replace_snapshot`), then replace and forget,
  then drop/shift/filter, then re-anchor. Slice 2 moves only the after-replace steps onto the drained
  `Replaced` event. Slice 1 gains the follow-before-replace test. D-081 says the same.

### Revision 5 (re-review 3)

- **Step 1 re-anchors.** `follow` leaves the `Anchored` keyed by the old ranges, so step 1 is now follow *and*
  re-anchor against the old Document (the two calls `copy` makes). This makes it idempotent when
  `edit_reloading` runs it for a command that does not re-read. The "harmless" claim is gone. Slice 1 gains the
  `:e other.txt` test; D-081 says the same.

## D-record draft

See `spec/DECISIONS.md` D-081 (decided, design).

## Appendix: probes

- **nvim** (`p1.lua` to `p5.lua`; `nvim -u NONE -i NONE --headless -c 'luafile pN.lua' -c 'qa!'`, with
  `'hidden'` on unless stated). Each test makes buffers with text, so `:enew` does not reuse an empty buffer
  (the first run of B1 did, and is discarded). It reads state through `nvim_list_bufs`, `buflisted`,
  `nvim_buf_is_loaded`, `win_getid`, `win_id2win`, `nvim_buf_get_extmark_by_id`, `foldlevel` inside
  `nvim_win_call`, `b:changedtick`, and `nvim_buf_attach` with `on_detach`/`on_reload`. The `:checktime` reload
  in `p2.lua` fired no callback (the file's mtime did not change within the second), so `on_reload` is cited from
  source (`fileio.c:3211`, `buffer_updates.c:150-190`), not probed.
- **Core** (`idprobe`, a scratch binary depending on `crates/core` by path, release profile): `size_of` for S1;
  `Workspace::apply` of alternating `Move(1, WordFwd)`/`Move(1, WordBack)` on a 100-line buffer, median of 15
  samples of 500 commands, after N `split(Horizontal)` + `close_focused` cycles (M1s) or N `add_buffer` +
  `focus_buffer` + `remove_buffer` cycles (M1; two runs reported as a range); live Views counted with
  `view_is_live` over every id issued (LEAK); peak RSS from `/usr/bin/time -l` (MEM); M2 as described in §2;
  `Document::remove_anchors` over every line anchor of a store (M3, median of 7); `Document::replacing` of a 4 MB
  text (M4, median of 7).
- **Layout** (L1): `rustc -O` on a copy of `Bias`, `AnchorPolicy`, `LineGravity`, `Track`, `Anchor` and
  `Slot` from `anchor.rs:18-107`, printing `size_of`.
- **Helix** sources at `a05c151b` and **nvim** sources at `96097f57`, from `ruse parity fetch`.
