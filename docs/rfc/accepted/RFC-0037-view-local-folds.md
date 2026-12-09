---
doc: rfc
project: ruse
title: "RFC-0037: Folds and the fold options belong to the view, not the buffer"
summary: >
  ruse keeps folds and 'foldmethod'/'foldlevel'/'foldenable' per buffer (DocumentId), and only the focused
  pane shows folds at all. nvim keeps all of them per window, and per window per buffer across :edit/:buffer.
  This RFC verifies nvim's semantics with headless probes and compares three keyings: by ViewId,
  by (window, buffer), and a shared fold provider with per-view closed state. It recommends keying fold
  state by ViewId and moving the three fold options into the core's window-local WindowOptions. A copy follows its
  source and anchors at once. Which View a window gets back on :b follows nvim's most-recent wininfo entry once a
  core slice stamps hidden Views and keeps a closed window's View. The work lands in four slices, the first a
  session-side change after #841 that fixes the reported repro. Accepted 2026-12-07 with every
  recommendation (D-078): options in WindowOptions, hidden-View folds follow edits, a closed window's state kept.
  v0.2.11 takes slices 1 and 2; slices 3 and 4 and the related gaps are filed for later milestones.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/view-window-workspace.md
  - ../../design/render-and-frontends.md
  - ../../invariants/reference-invariants.md
  - ../../parity/vim.md
  - ../accepted/RFC-0018-multi-buffer-arena.md
  - ../accepted/RFC-0017-better-than-vanilla-defaults.md
  - ../../../spec/PRD.yaml
  - ../../../spec/DECISIONS.md
---

# RFC-0037: Folds and the fold options belong to the view, not the buffer

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-078 decided (design), accepted by the maintainer 2026-12-07 with every recommendation
  ([§ Decision](#decision))
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-07
- **Decision link:** [D-078](../../../spec/DECISIONS.md) (decided)
- **Issues:** Refs #881 (v0.2.11: acceptance, slices 1 and 2); slice 3 #2078 (v0.2.12), slice 4 #2079 (v0.3.1),
  the per-window global option copy #2080 (v0.3.1), indent-fold open state #2081 (v0.2.12), `:new`/`:vnew` #2082
  (v0.3.1); touches #1003, #820, #841. The window-local fold options were first raised in #1151 (no longer open)
- **Revision:** 4, after three independent reviews (slices 1-3 and the keying judged ready at revision 3) ([§ Changes since review](#changes-since-review))

<!-- Hard-to-reverse: this fixes where fold state lives (TUI keyed by ViewId vs a new WindowId vs a shared
     provider), which every fold command, the scroll/caret/paint walkers and the option layer read. It also
     moves three options into the core's WindowOptions, a core type the TUI and tests construct. -->

## Summary

Today ruse keeps six `HashMap<DocumentId, _>` fields on the TUI `Session`: the folds, their line anchors,
`'foldmethod'`, `'foldlevel'`, `'foldenable'` and the indent-recompute revision
(`apps/tui/src/app/session.rs:188-200`). Two windows on one buffer share one fold set. Only the focused pane
gets folds when painting (`app/session/frame.rs:224-228`, `ui/render/window.rs:799-800`). The specs say otherwise:
F-007 acceptance 2 says "View-local state (cursor, folds, selection) stays in the view", the F-007 comment says
"#1141 folds (view-local, frontend …)" (`spec/PRD.yaml:690`, `:720`), and
`docs/design/view-window-workspace.md` §1.1 commits view-local fold state.

The headless probes below confirm that nvim 0.12.7 keeps folds and all three fold options per window.
`:split` copies them, `:edit`/`:buffer` keeps each window's own fold state per buffer (nvim's `wininfo`), and
an edit through one window moves the manual folds of every window on the buffer.

**Recommendation: option A.** Key fold state by `ViewId` in the TUI, and move `'foldmethod'`, `'foldlevel'` and
`'foldenable'` into the core's `WindowOptions`, beside `'foldcolumn'`. ruse's View arena already keeps one resident View per
(buffer, window that left it) and reuses it on `:b`, so ViewId keying gets most of nvim's `wininfo` behaviour
for free. Two rules close the remaining gap. First, a copy always brings the source up to date and anchors at
once. Second, a core slice (slice 4) makes the arena choose the View that nvim's most-recent `wininfo` entry
would name, for the cursor and the folds together. A shared indent-fold provider (option C) stays an option for later. Nothing in A blocks it.

## Motivation / Problem

### 1. Premise check on `origin/main` (`228f71f9`)

| Claim | Status | Evidence |
| --- | --- | --- |
| Folds are keyed by buffer | true | `session.rs:191` `folds: HashMap<DocumentId, Vec<Fold>>`; lookups go through `folds::for_buffer(folds, ws.focused_buffer())` (`folds.rs:532-536`, `normal_keys.rs:31-35`) |
| Fold anchors and the three options are keyed by buffer | true | `session.rs:193-200`; `set_exec/fold.rs:11-75` reads and writes `fold_method`/`foldlevel`/`foldenable` by `buf` |
| `:setlocal`/`:setglobal` are honoured for fold options | **false** | `set_exec.rs:330-332` calls `put_fold(opt, val, on, buf)` without the `level`; every level writes the buffer's one value |
| Unfocused panes show no folds | true | `frame.rs:224-228` (scroll pass) and `ui/render/window.rs:799-800` (painter) pass `&[]` for every pane but the focused one; the comment says "slice 1 collapses only the FOCUSED pane's folds" |
| Only the focused buffer's folds are reconciled per frame | true | `frame.rs:18-69` (`reconcile_folds` reads `ws.focused_buffer()`); `assert_fold_invariants` checks only it (`frame.rs:395-416`) |
| The issue's repro diverges | true by code reading (not re-run in ruse here; the issue reproduced it through a PTY). nvim result probed: P3 | `:split`, `zfj`, `C-w w`, `jx` on `1 2 3 4`: the fold made in window 2 is the buffer's fold, so `j` in window 1 steps over it |
| The current keying was a deliberate design | **no**: it was a slice-1 simplification | `folds.rs:1-10` says "the session owns the `Vec<Fold>` per view", the field comment says "per-buffer, not per-window", and the render comment calls focused-only "slice 1" |

**Why per-buffer keying exists.** The fold feature (#1141, then #1140's anchored folds) shipped while the TUI had
one place that knew "the current buffer": `ws.focused_buffer()`. `DocumentId` was the stable key on hand.
`ViewId` existed (`crates/core/src/workspace/mod.rs:48`), but the TUI never needed it before. Folds also need the buffer's line index,
and until #1186 only the focused buffer had one. So "per buffer, focused pane only" was the cheapest slice that
let the fold commands, scroll and paint agree. No decision record chose it. The docs listed above chose the
opposite.

### 2. nvim semantics (headless probes, nvim v0.12.7)

Every probe ran in `nvim -u NONE -i NONE --headless` and read the state with `foldclosed()`,
`foldclosedend()`, `foldlevel()` and `vim.wo.*` inside `nvim_win_call` for each window
([§ Appendix](#appendix-probes)). `w1` is the first window, `w2` its split.

| # | Scenario | nvim result |
| --- | --- | --- |
| P3 | issue repro: `1 2 3 4`, `:split`, `zfj`, `C-w w`, `jx` | text `1 "" 3 4`: window 1 has no fold, so `j` lands on line 2 |
| P5a, Q1a | `:2,3fold`, `:6,8fold`, `zo` on 6, `:split` (or `:vsplit`) | w2 has both folds, 2-3 closed and 6-8 open: **split copies each fold's open/closed state** |
| P1, P8e, R3, U1 | `:split` copies `'foldlevel'`, `'foldmethod'`, `'foldenable'` | w2 starts with w1's values, including a `:setlocal` one (R3: `:set fdl=2`, `:setlocal fdl=5`, split, w2 fdl=5; U1: `zn`, split, w2 `nofoldenable`) |
| Q1b-e | in w2: `zo`, `zc`, `zR`, `zE` | w1 unchanged after each; `zR` changes w2's `'foldlevel'` only |
| P2d | `zM` in w2 | w1 unchanged |
| P12, U2 | `zn` (or `zN`) in w2 | w2's `'foldenable'` changes; w1 keeps its own |
| P13 | `:7,9fold` in w1 after the split | w2 has no fold |
| P4a | w1 fold 5-7, w2 (its own fold 2-3) deletes line 1 | w1's fold moves to 4-6, w2's to 1-2: **an edit through any window moves every window's manual folds** |
| P4b | w2 opens a line inside w1's fold | w1's fold grows to 4-7 |
| Q6a-b | w2 deletes all of w1's fold lines, then `u` | w1's fold is gone and undo does not bring it back |
| Q2a | `:set sw=2`, split, `:setlocal fdm=indent` in w1 | w1 has indent folds, w2 (manual) has none |
| P8b | `:setlocal fdm=expr foldexpr=…` in w2 | w2 has expr folds, w1 keeps its indent folds |
| Q2b-c | indent folds, `zo` in w1, split, `zo` on another fold in w3 | each window's open/closed state is its own |
| Q2d-f | indent folds, then edits through w3 (on a folded line, `O` above a fold, `O` inside one) | w1's opened fold **stays open** and moves with its lines; nvim keeps per-fold state across the recompute |
| P6a | w1 fold 2-3, w2 fold 6-8, w2 `:enew` then `:b A` | w2 gets **its own** 6-8 back, not w1's |
| P6b, Q3, P10 | sole window: `:b B` (or `:enew`) then `:b A` (or `:e #`) | the window's folds come back, each with the open/closed state it left with |
| Q7 | the same with indent folds and one fold opened | the opened fold is still open |
| S1-S4 | w1 and w2 both leave A, then return in either order | each window gets its own folds and cursor back, whichever returns first |
| P5c, T3, W1-W3 | a window with no history of A (a `:new` window) does `:b A` | it copies the **most recently used `wininfo` entry** for A: that window's live folds if it still shows A, the stored copy otherwise, **closed windows included**. W1: w1 (first in layout) shows 2-3, w2 left A last and came back with 6-8: the new window gets 6-8. W2: w2 is a split clone that never left A, so it has no entry yet: a new window split from w2 gets w1's 2-3. W3: w2 (6-8) is closed while showing A, and w1 still shows 2-3: the new window gets 6-8 |
| P11 | w1 left A (fold 4-6); `:new`, `:b A` | the new window gets w1's left-behind folds (the same rule) |
| H1 (X1, Y1) | w1 (2-3, cursor 9) leaves A, then w2 (6-8, cursor 4) leaves A; a new window (`:new`, or `:split` of a window on another buffer) does `:b A` | 6-8, cursor 4: the window that left **last**, folds and cursor together |
| H2 (X2, Y2) | w1 (2-3, c9) leaves A, then w2 (6-8, c4) is **closed** while on A; a new window does `:b A` | 6-8, cursor 4: the closed window's state wins over the older hidden one |
| Z1, Z2 | w1 leaves A (2-3, c9); w2, a split of w1 now on B, does `:b A`, then changes to 6-8, c4; then w1 returns to A, while w2 still shows A (Z1) or after w2 left again (Z2) | w2 first gets 2-3, c9. w1 later gets **2-3, c9** back in both cases: borrowing an entry **copies** it, and the owner keeps its own |
| F1 | w1 shows A (fold 2-3, cursor 9) and never left it; a new window does `:b A` | folds 2-3, cursor **1** |
| F2 | w1 left A at line 9, came back, is now at line 3; a new window does `:b A` | cursor **9**: the most recent entry's cursor is the one stored when its window left, while its folds are live (C3 in the review) |
| L1-L3 | w1 left A at line 9, then w2 left A at line 4; `:ls` in w1, in w2, in a new window | line 9, 4, 4: `:ls` reads the current window's own entry, else the most recent |
| W4 | `:5,7fold`, then `:split \| 1d` in one Ex line | both windows end at 4-6: the copy follows an edit made in the same command |
| P7 | w2 (fold 6-8) leaves A; w1 deletes lines 1-2; w2 returns to A | w2's fold is still at **6-8**, now on different text: a window's stored folds do not follow edits made while it was away |
| Q4a-c, R1-R2, R4-R6 | `:setlocal fdm=indent` then a new buffer in the window | the new buffer gets the window's *global* copy (manual). Back on A it is indent again. `:set` writes both copies. `:setglobal fdm=indent` leaves the current window and reaches the next new buffer |
| W5a-c | `:setglobal fdm=indent` in w1, then a new buffer in w2, `:new` from w2, `:new` from w1 | manual, manual, indent: **the global copy is per window** (`w_allbuf_opt`), copied on a split; it is not workspace-wide |
| T1-T2 | `zR` | writes the window's local `'foldlevel'` only, so the next new buffer in that window gets the global copy |
| Q5, W3 | close w2 | w1 keeps its folds. w2's folds do **not** die: they stay in A's `wininfo` list as its most recent entry, and a later new window on A copies them (W3) |

The oracle is pinned to v0.12.6 (`spec/parity/upstreams.yaml:82-83`), and #2056 moves it to v0.12.7. These
probes ran on v0.12.7 only (P-U by the author; the review's M/C/G/V probes and W1-W5 re-run by the author). The fold and `wininfo` code they exercise (`fold.c`, `buffer.c:get_winopts`) predates
both, so a difference is unlikely, but it was **not probed on v0.12.6**.

### 3. The problem

Two windows on one buffer cannot fold independently. A fold made in one window changes motions and operators in
the other (P3), and the unfocused window never shows its folds. `:setlocal foldmethod=indent` changes every
window on the buffer. `:setglobal` changes the current buffer. Neither matches nvim, F-007 acceptance 2, or the
design docs.

## Decision criteria (fixed before the options)

1. **nvim parity** on the probed scenarios (P/Q/R/S/T above), each as an oracle fixture where the oracle can see
   it.
2. **Boundaries:** fold state stays in the frontend (AGENTS.md; INV-DOC-VIEW). The core may hold option *values*
   (it already holds `'foldcolumn'`), never fold ranges or open/closed bits.
3. **Size of slice 1:** it fixes the reported repro without touching the render walkers that #820/#841 are
   rewriting.
4. **Cost:** per-edit and per-frame work grows at most linearly with the number of views on a buffer.
5. **Reversibility:** no persisted format changes, so each slice can be reverted alone.

## Options

### A. Key fold state by `ViewId` (recommended)

One `FoldState { folds, anchors, rev }` per `ViewId` in a `HashMap<ViewId, FoldState>` on `Session`. Every lookup
that today does `folds.get(&ws.focused_buffer())` becomes `fold_state(ws.focused_view())`. Rendering looks up each
pane's own view.

- **`:split`** clones the source View in core (`workspace/windows.rs:92-105`). The TUI copies the source view's
  `FoldState` under the new `ViewId` with the **copy rule** below. Five call sites go through one `Session`
  helper: `ex_line.rs:703,707` (`:split`, `:vsplit`), `normal_keys.rs:593,596` (`C-w s`, `C-w v`) and
  `ex_exec/files.rs:244` (`:sfind`).
- **Copy rule** (split, and a fresh View copying another's state): first `follow` the source's anchors to the
  document's current revision, using a line index built for that revision (not the frame's, which may be older
  inside one command), then clone it and anchor the clone at once, while the helper holds `&mut Document`. A copy
  left to anchor on the next frame would miss an edit made in the same command (`:split | 1d`, W4). An
  unfocused source's ranges are stale until it is followed: its anchors moved and its `Vec<Fold>` did not.
- **`:e`/`:b`**: `Workspace::view_for_buffer` (`workspace/buffers.rs:217-241`) already reuses a resident View for
  the buffer that no other window shows. Its `FoldState` comes with it, as nvim's `wininfo` (P6a, P6b, Q3, P10,
  P11).
- **Which View a window gets on `:e`/`:b`** (H1, H2, S3, Z1, Z2, P5c, W1-W3). nvim picks the window's own
  `wininfo` entry for the buffer, else a **copy** of the most recently used entry: the window that left the buffer
  last, closed windows included. The entry it copies stays with its owner (Z1, Z2). That entry supplies the cursor
  **and** the folds (X1, X2). In ruse the arena chooses: `view_for_buffer` reuses the **lowest-index** hidden View
  of the buffer, taking it from whichever window left it, and creates a fresh View only when every View of it is
  on screen (`buffers.rs:224-231`). A hidden View nearly always exists, because a split clone that moves to another
  buffer stays hidden. So the lowest-index rule decides the common case, and H1, H2, S3, Z1 and Z2 diverge today,
  for the cursor as much as for folds. This is a core rule, so slice 4 (its own core issue, Q3) changes it for both:
  - `Window` gains `last_views: Vec<(DocumentId, ViewId)>`, the View the window last showed per buffer. It is a
    `Vec`, not a new crate (D-034). `Window` then loses `Copy`, which changes `only()`'s
    `let kept = self.windows[self.focus]` and similar by-value copies: mechanical.
  - The Workspace keeps a `hide_seq: u64` counter and a stamp per View slot, set **where the core hides a View**
    (`focus_buffer`, `close_focused`, `close_windows_showing`, `only`), not by diffing frames.
  - `view_for_buffer(window, buffer)` picks, in order:
    1. the window's own `last_views` View, if it is live and hidden (S3, Z1, Z2). No other window ever takes it,
       so "hidden" holds whenever it is live;
    2. else a **clone** of the buffer's most recently stamped View, shown or hidden, closed windows' included
       (H1, H2, W1, W3, P11). The core clones the cursor and the window options. The TUI copies the folds by the
       copy rule. The original stays with its owner, as nvim copies a `wininfo` entry;
    3. else, when no window has ever left the buffer, a fresh View at line 1, whose folds the TUI copies from the
       lowest live `ViewId` of the buffer, the one that first showed it (F1, W2). A never-shown View that
       `add_buffer` made is reused here instead of creating another.

    `Workspace::most_recent_view(doc)` names the source for steps 2 and 3.
  - **Retention, which answers Q6.** A hidden View is kept while a live window's `last_views` names it, or while it
    is its buffer's most recently stamped View. A closing window's View therefore stays as that most recent View
    (H2, W3), and its other hidden Views are retired when nothing names them. The bound is windows × buffers plus
    one per buffer, as `wininfo` is bounded. The wipe path (`close_windows_showing` before `remove_buffer`) keeps
    nothing, since `remove_buffer` retires every View of the buffer at once. Once RFC-0034 docks the command-line
    window as a window, its View is never kept.
  - **C1, the never-shown View.** The View `add_buffer` pushes for a new buffer (`buffers.rs:209`) is hidden,
    unstamped and named by no window. The retention sweep keeps it until a window has shown it, since step 3
    reuses it. The sweep runs **after** `view_for_buffer` has picked, so it never retires the View being installed.
  - **C2, `remove_buffer`.** `:bd`/`:bw` repoint each window that showed the removed buffer to a replacement with
    a bare `push_view` (`buffers.rs:349-355`). Slice 4 routes that through `view_for_buffer(window, replacement)`,
    so the window gets its own or the most recent View of the replacement, as nvim does through `wininfo`.
  - `buffer_cursor_line` (`buffers.rs:286-297`, the `:ls` line, today the lowest-index View) switches to the
    focused window's own View of the buffer (shown or in `last_views`), else `most_recent_view` (L1-L3).
  - Every probed ordering then matches except F2. When the most recent View is still shown, step 2 clones its
    **current** cursor, while nvim uses the cursor stored when that window last left the buffer. Matching it would
    mean keeping a leave-time cursor anchor per View, so F2 is a recorded divergence. Orders beyond the probes
    (several closed windows, long histories) are **unverified**. Only the newest closed entry can be the most
    recent, and a closed window cannot be current, so no reasoned case separates nvim's full list from this
    retention rule.

  Until slice 4, slice 1 keeps today's reuse rule. A fresh View copies the first window in layout order that shows
  the buffer, and a closed window's folds are dropped. H1, H2, S3, Z1, Z2, W1, W3 and F2 are recorded divergences in
  `docs/parity/vim.md` VIM-FOLD, and the oracle fixtures for them land with slice 4.
- **Edits through another window** (P4, Q6): every View's anchors live in the shared Document, so they follow
  every edit. Each shown pane runs `Anchored::follow` in `pre_frame`, a no-op while its document revision is
  unchanged. A hidden View follows when it is next shown.
- **Fold options** move into `ruse_core::WindowOptions` (`crates/core/src/window_options.rs`). The core does not
  interpret them, as with `'foldcolumn'` today. From the existing window-option path
  (`workspace/view_state.rs:96-113`, `set_exec/values.rs`) they get split copying and three option levels. That path
  **is not fully nvim's**, though. nvim keeps a global copy per window (`w_allbuf_opt`), and ruse keeps one
  workspace-wide `window_defaults`. A verification run in ruse (comment on #881, 2026-12-07) found what that
  changes. `:setlocal` then `:enew` does **not** leak: the new buffer's View takes the global copy, and `:b#`
  restores the local value, as in nvim (R1, Q4a-b). The gap is that `:set` (and `:setglobal`) in one window
  reaches the next buffer opened in **another** window (W5; `:set number` or `foldcolumn=2` in w2, then `:enew`
  in w1). The rarer path that creates a View when every View of the buffer is on screen copies the focused
  View's local values (`workspace/buffers.rs:231-238`). The fold options inherit both behaviours once they move,
  so A does not claim parity on R4, R6 or W5 until #2080 lands (Q5). The fold-option part of today's gap
  (buffer-keyed `'foldmethod'`/`'foldlevel'`: w2 `:setlocal fdm=indent` changes w1, and `:set fdm=indent` then
  `:enew` gives manual) is fixed by slice 3 (#2078). The TUI's `put_fold` keeps the side effects
  (re-apply `'foldlevel'`, renest on a method change) against the focused view's `FoldState`.
- **Indent folds** are recomputed per view whose `'foldmethod'` is indent, at a new document revision.
- **Retired Views** (`:close`, `:only`, `:bw`; after slice 4 also hidden Views the retention rule lets go): a `pre_frame` pass
  drops the `FoldState` of every key whose View is retired and releases its anchors when the document still
  exists. Hidden Views that are still live keep their state. The core needs **two** read-only accessors:
  `Workspace::view_is_live(ViewId)`, true for hidden Views too (a `Pane` names only shown Views, so it cannot
  tell hidden from retired), and a pane-to-`ViewId` accessor for slice 2 (`Pane` has no id today; the only
  public `ViewId` sources are `focused_view()` and `split()`). The fold invariant walker checks that every key
  names a live View.

Costs (by reading; nothing was benchmarked for this RFC, and no cargo build was run):

- **Anchors:** 3 line anchors per manual fold per View. The per-edit cost is `O(log A)` plus the anchors on the edited
  lines: 1.1 µs at 1 000 anchors, 2.5 µs at 400 000 (`spec/perf-baseline.yaml:27-29`, `anchor_apply/store`).
  Two splits with 100 folds each hold 600 anchors, which is noise. `create_line_anchor` only invalidates a lazy
  index (`document.rs:210-213`, `:896-898`), so re-anchoring is linear.
- **Indent recompute:** `compute_indent_folds` is `O(lines)` plus the `O(F²)` de-duplication that #841 records. A buffer
  shown in V indent-method windows recomputes V times per revision, against once today. That multiplies an existing
  cost by the split count. It is **unmeasured**, and #841's fold index is the place to measure it.
- **Code churn:** about 50 lookup sites in 15 files (the triage's list) change their key from `focused_buffer()`
  to `focused_view()`. The change is mechanical.

Side effects:

- A ViewId-keyed map relies on `ViewId` slots never being reused. Today they are not: `push_view` appends, and a retired slot
  stays a `None` hole (`workspace/mod.rs:9-11`). When generational handles land (INV-HANDLE, post-MVP), the
  retire pass above is what keeps a reused slot from inheriting old folds. (D-081 decided that `ViewId`s are never
  reused, so no slot is reused; the retire pass still drops the retired View's state.)
- Hidden Views keep their anchors, so they also keep following edits (see open question Q2).
- ruse's View reuse picks the lowest-index hidden View for the buffer, not the one *this* window left. In S3
  (both windows left A, w2 returns first) ruse would give w2 w1's View, with w1's folds **and cursor**. That is a
  core divergence that predates this RFC, shared with the cursor. A fixes it only once `view_for_buffer`
  prefers the window's own last View (slice 4, which needs no `WindowId`: see "Which View" above).

### B. Key by (window, buffer), a `wininfo` table

Mirror nvim: a table of `(WindowId, DocumentId) → FoldState`, saved when a window leaves a buffer and restored when
it returns.

- ruse has no stable window identity. A `Window` is a slot in a `Vec`, and inserting a split shifts the indices
  (`workspace/windows.rs:100-103`). B needs a new core `WindowId`. `view-window-workspace.md` §2 plans one for
  the layout tree, but it does not exist.
- For folds, B duplicates what the View arena already does, which is to keep a per-buffer View when a window
  leaves it. The one case where B is closer to nvim (S3) is a cursor divergence too. The fix for both is in
  `view_for_buffer`, not in the fold key. So B is A plus a second, fold-only copy of the reuse logic.
- Matching P7 (stale folds) falls out of B naturally, because the stored folds are line numbers. Whether that is
  wanted is open question Q2.

Cost: a new core identity type and its lifecycle, and about the same 50 TUI sites as A. It conflicts with
§2's future `WindowId` if that is designed differently. **Not recommended.**

### C. Shared fold provider for computed folds, per-view closed state and manual folds

`view-window-workspace.md` §1.1 allows a document-scoped provider: indent (later expr, marker, tree-sitter)
ranges are computed once per `(DocumentId, revision, tabstop, shiftwidth)`, and each View keeps only its
open/closed bits and its manual folds.

- It saves the V× indent recompute of A. That matters only when two or more windows on one buffer use a computed
  method. It is unmeasured, and likely small next to the paint.
- It needs a mapping from the old fold tree to the new one, so that a View's open/closed bits survive the recompute.
  nvim does this (Q2d-f), and ruse does not today: `frame.rs:33-36` resets toggles on every edit. A needs that
  mapping too, per view. C makes it explicit, but does not avoid it.
- More moving parts: cache invalidation on `:set ts`/`sw`, and a key per option set.

C is **compatible with A**: a `FoldState` that takes computed ranges as input does not care whether they came from
a per-view call or a shared cache. **Deferred**: adopt it when a second computed method lands (tree-sitter folds,
F-016/NVIM-TS-5) or when a measurement shows the V× recompute matters.

### D. Keep per-buffer keying, and fix the docs instead

Rejected. It fails criterion 1 (P3, P1, P8, Q1), keeps `:setlocal` wrong, and reverses a commitment made in four
documents (F-007 acceptance 2, INV-DOC-VIEW, ARCH-OWN-001, view-window-workspace §1.1).

## Recommendation

**A**, with the fold options in `WindowOptions`, and C kept open behind the `FoldState` seam. Against the
criteria: A meets 1 except H1, H2, S3, Z1, Z2, W1 and W3 until slice 4, F2 after it, P7 (Q2), and the per-window global option copy
(Q5). It meets 2: only option values and View-reuse bookkeeping enter the core. It meets 3: slice 1 below
touches no render walker. 4 is linear in views; after slice 4 the hidden Views are bounded like `wininfo`. 5
holds, since every slice is a revert.

**Docs to reconcile.** `view-window-workspace.md` §1 sketches `folds: FoldState` as a field of the core `View`
(`:179` table, `:197` struct). This RFC puts the state in a TUI side table keyed by `ViewId`, following AGENTS.md
("Folds are frontend-only state"). The View still owns its folds logically, since the key is its id, but the
storage is not on the core struct. The acceptance PR updated §1: the struct sketch drops `folds` and adds a
note pointing at D-078. §1.1 gains the copy rule. §3 `retire_view`/`free_view` notes that the TUI's retire pass
releases fold anchors. OQ-1 is answered by slice 4 if Q6 is accepted: a closing window's View is kept hidden while
it is its buffer's most recent View.

## Guide-level explanation

After this change, each window has its own folds, as in Vim:

- `:split` (or `:vsplit`, `C-w s`, `C-w v`) gives the new window a copy of the current window's folds, each fold
  open or closed as it was, and the current window's `'foldmethod'`, `'foldlevel'` and `'foldenable'`.
- `zf`, `zo`, `zc`, `zR`, `zM`, `zE`, `zn` and `:set foldlevel` change only the current window.
- Editing in any window moves every window's manual folds with their lines. Deleting a fold's lines deletes
  that fold in every window.
- `:setlocal foldmethod=indent` sets this window only; `:setglobal` sets what new windows and new buffers start
  with; `:set` does both. Until Q5's fix lands, the global copy is workspace-wide, not per window as in nvim.
- Leaving a buffer with `:e`/`:b` and coming back restores the folds the window had for that buffer.
- After slice 4: a window that opens a buffer it has not shown before gets a copy of the cursor and folds of the
  window that most recently left or closed on that buffer. That window keeps its own. If no window has left the
  buffer yet, the new window starts at line 1 with the folds of the window that first showed it.
- Every pane shows its own folds, focused or not.

## Reference-level explanation

```rust
// apps/tui: illustrative
pub(crate) struct FoldState {
    folds: Vec<Fold>,             // manual and/or computed ranges, open/closed per fold
    anchors: folds::Anchored,     // manual folds pinned to the Document (#819)
    rev: Option<Revision>,        // the revision computed folds were last derived at
}
// Session
folds: HashMap<ViewId, FoldState>,
// core, slice 4: Window { view, last_views: Vec<(DocumentId, ViewId)> }; Workspace { hide_seq: u64, hidden_at: Vec<u64> }
```

- **Lookup:** `Session::fold_state(vid)` / `fold_state_mut(vid)`. The focused path passes
  `ws.focused_view()`, and the render path passes each pane's id.
- **Split:** `Session::split_window(dir)` calls `ws.split(dir)`, then copies the source `FoldState` by the copy
  rule (follow, clone, anchor now). All five split sites call it. The new View carries no hide stamp: in nvim a
  split clone has no `wininfo` entry until it leaves the buffer (W2).
- **New View for a buffer:** when a `ViewId` with no entry first shows a buffer, it copies a source by the copy
  rule: after slice 4, the View `ws.most_recent_view(doc)` names (the clone source of step 2, or the first View for
  step 3). Before it, the first window in layout order showing the buffer.
  With no source it starts empty. The copy happens at the first reconcile after the View appears, before the next
  key is read. The source is followed first, so an edit made in the same command as the `:b` is already in the copy.
- **Reconcile (`pre_frame`):** for each shown pane: (a) if `'foldmethod'` is indent and the document revision
  moved, recompute from the pane's document bytes and the View's `tabs()`/`shift_width()`, then apply
  `'foldlevel'`/`'foldenable'`; (b) otherwise run `Anchored::follow`, re-anchoring if needed. Then, for the focused
  view only, open the folds at the cursor in Insert/Replace (nvim's `foldOpenCursor` is `curwin` only). Last,
  run the retire pass.
- **Options:** `WindowOptions { foldmethod: String, foldlevel: i64, foldenable: bool, .. }` (typed values as the
  sibling `foldcolumn`). `put_fold` takes the `OptionLevel` and writes through `ws.update_window_options(level, …)`,
  then re-applies to the focused view's `FoldState` when the local value changed. `zr`/`zm`/`zR`/`zM` write the
  local copy only (T1). The fold options have no `spec/config-schema.yaml` keys today: they are runtime `:set`
  only, unlike `'foldcolumn'` (`render.foldcolumn`). Config keys stay out of scope.
- **Headless/parity:** `headless.rs:315-343` (`fold_lines`, `folds`) reads the focused view's state, which is
  what the oracle reads in the current window.

## Slices

| Slice | Scope | Files (main) | Size | Order |
| --- | --- | --- | --- | --- |
| **1** (#881, v0.2.11) | `FoldState` keyed by `ViewId`; the copy rule at all five split sites; a fresh View copies the first window showing its buffer; retire pass; invariant walker per view. Options stay per buffer and render stays focused-pane-only (interim semantics below). Fixes the repro (P3), split copy (P5a, Q1a, W4), independence (Q1b-e, P2, P13), cross-window edits (P4, Q6), and P5c when one window shows the buffer. H1, H2, S3, W1 and W3 stay divergent until slice 4 | `app/session.rs`, `session/{frame,keys,normal_keys,normal_keys/z_fold,commands,nested,ex_line,event_loop,ex_exec/files}.rs`, `app/fold_cmds.rs`, `folds.rs`, `headless.rs`; core `Workspace::view_is_live` | M (mechanical) | **after #841 merges** (or rebased onto it): `fix/841-fold-index` changes `folds.rs` and `normal_keys.rs` |
| **2** (#881 with #1003, v0.2.11) | every pane paints and scrolls with its own folds | core pane-to-`ViewId` accessor, `session/frame.rs` (scroll pass), `ui/render/window.rs`, `ui/window_view.rs` | S-M | after #820 and #841; coordinate with #1003 (below) |
| **3** (#2078, v0.2.12) | fold options into `WindowOptions`; `:setlocal`/`:setglobal` honoured; per-view indent recompute with each View's own `'foldlevel'`; `zr`/`zm` local | `crates/core/src/window_options.rs`, `app/set_exec{,/fold,/values}.rs`, `session/frame.rs`, `normal_keys/z_fold.rs`, `cmdline_ctx.rs`; spec: `spec/PRD.yaml` (F-026 comment "the fold options stay per buffer", F-007 comment), `spec/parity/inventory/neovim/option.yaml` (`nvim.opt.foldenable`/`foldlevel`/`foldmethod` are `scope: win`, unclassified, so classify them), `docs/parity/vim.md` VIM-FOLD; `spec/config-schema.yaml` unchanged (no keys, out of scope) | M | after 1 |
| **4** (#2079, v0.3.1) | which View a window gets on `:e`/`:b`, for cursor and folds: `Window.last_views: Vec<…>` (`Window` loses `Copy`); hide stamps set where the core hides a View; `view_for_buffer` order (own, else a clone of the most recent, else fresh); the retention rule (Q6; nothing kept on the wipe path, never the docked cmdwin; C1 never-shown View kept, sweep after the pick); C2 `remove_buffer` repoints through `view_for_buffer`; `buffer_cursor_line` reads the own View, else the most recent; `most_recent_view` for the TUI fold copy. See "Which View" under option A. Fixes H1, H2, S3, Z1, Z2, W1, W3, L1-L3; F2 stays a recorded divergence | `crates/core/src/workspace/{mod,buffers,windows}.rs`, `app/session/frame.rs` (copy source) | M (core) | after 1; its own core issue (Q3) |

**Interim semantics after slice 1, before slice 3.** Folds are per view, but `'foldmethod'`, `'foldlevel'` and
`'foldenable'` are still one value per buffer. `zR`/`zM`/`zr`/`zm`/`zn`/`zN` and `:set fdl` in w2 change the
buffer's value. `:set fdl?` in w1 then reports w2's value. w1's folds are re-closed or re-opened by that level the
next time they are re-applied: at once for a level change, and at the next edit under the indent method. Slice 3
changes this again, when each View applies its own level. The slice-1 fixtures avoid these cases.

Out of scope, filed separately: indent folds keeping per-fold open/closed state across edits (Q2d-f; #2081,
v0.2.12); the per-window global option copy for every window option (Q5; #2080, v0.3.1); `:new`/`:vnew`/`C-w n`
(#2082, v0.3.1). Option C's shared provider stays deferred with no issue.

### Interaction with #1003 (unfocused panes lose syntax, conceal and image blocks)

Both issues share one root: render inputs are built for the focused pane only (`FrameCtx` carries one `folds`,
one `conceal`, one `virt_lines`, gated by `i == f.ws.focus()` at `window.rs:786-800`). Slice 2 and #1003 should
introduce **one** per-pane input record together (folds, conceal, virtual lines, highlight spans), not two
parallel lookups. Whichever lands first adds the record, and the other adds fields to it. Folds do not depend on
#1003's highlighter work. But conceal and virtual lines change row counts the same way folds do, so the per-pane
`PaneLines` that #820 makes the single source must take all of them per pane. #1003 stays out of this RFC's scope.

## Test plan

Oracle fixtures (`tools/parity/fixtures/nvim/i881.jsonl`, `"folds": true`). The oracle records folds for the
**current window** only (`tools/parity/oracle.py:129-137`), so each fixture ends with the focus in the window it
observes, using `C-w w` as needed. Generate them against the pin in force when the slice lands. #2056 moves it to
v0.12.7, and the probes here ran on v0.12.7.

| Fixture | Keys (on `1`…`10` unless noted) | Slice |
| --- | --- | --- |
| `fold_win_issue_repro` | `1 2 3 4`: `:split<CR>zfj<C-w>wjx` (text, cursor) | 1 |
| `fold_win_split_copies_state` | `:2,3fold<CR>:6,8fold<CR>6Gzo:split<CR>` | 1 |
| `fold_win_zo_other_window` | `:2,3fold<CR>:split<CR>2Gzo<C-w>w` | 1 |
| `fold_win_zE_other_window` | `:2,3fold<CR>:split<CR>zE<C-w>w` | 1 |
| `fold_win_zR_other_window` | `:2,3fold<CR>:split<CR>zR<C-w>w` (fold state only: the oracle does not record option values) | 3 (in slice 1 zR still writes the buffer's level, which re-applies to w1) |
| `fold_win_edit_moves_other` | `:5,7fold<CR>:split<CR>zEggdd<C-w>w` | 1 |
| `fold_win_delete_drops_other` | `:5,7fold<CR>:split<CR>5Gzo3dd<C-w>w` | 1 |
| `fold_win_split_bar_edit` | `:5,7fold<CR>:split \| 1d<CR>` then `<C-w>w` (observe each window in two fixtures) | 1 |
| `fold_win_reuse_last_left` | H1 via `:split` (ruse has no `:new`): `:2,3fold<CR>9G:split<CR>zE:6,8fold<CR>4G<C-w>w:enew<CR><C-w>w:enew<CR>:split<CR>:b1<CR>` (folds and cursor; buffer number per the harness) | 4 |
| `fold_win_reuse_closed` | H2 via `:split`: `:2,3fold<CR>9G:split<CR>zE:6,8fold<CR>4G<C-w>w:enew<CR><C-w>w:close<CR>:split<CR>:b1<CR>` | 4 |
| `fold_win_setlocal_indent` | `a`/`  b`/`  c`/`d`/`  e`/`  f`: `:set sw=2<CR>:split<CR>:setlocal fdm=indent<CR><C-w>w` | 3 |
| `fold_win_split_copies_fdm` | same lines: `:set sw=2<CR>:setlocal fdm=indent<CR>:split<CR>` | 3 |
| `fold_win_buffer_roundtrip` | `:2,3fold<CR>:6,8fold<CR>6Gzo:enew<CR>:b#<CR>` | 1 |
| `fold_win_split_buffer_roundtrip` | `:2,3fold<CR>:split<CR>zE:6,8fold<CR>:enew<CR>:b#<CR>` | 1 |

ruse implements no `:new`, `:vnew` or `C-w n` (they exist only in the generated `ex_table.rs`; `ex.rs` maps
`split` and `enew`). So the probes' `:new` cases are written with `:split` from a window on another buffer, which
nvim treats the same way (Y1, Y2 match X1, X2). W1 and W3 need a third window that never showed the buffer
while it is on screen elsewhere. They become session tests in slice 4, and oracle fixtures once a `:new` issue
lands. `:new` is not a prerequisite for any slice.

The oracle records no option values, so `:setlocal`/`:setglobal` fixtures check only the fold state those
values produce. Option values themselves are tested with `apps/tui/tests/set_options.rs`.

Not observable by the oracle, so tested in ruse:

- Slice 2: the unfocused pane paints a closed fold as one row. Unit tests in `ui/render/window_tests.rs`, and a
  `session_intercepts` scenario that splits, folds and switches focus, then checks the other pane's rows.
- Retire pass: `:close`, `:only` and `:bw` drop retired Views' states and release their anchors. After slice 4,
  a View the retention rule keeps holds its state, and one it lets go is dropped. Session unit test plus the
  invariant walker.
- Slice 4: W1 (a clone of the View that left last), W3 (a clone of a closed window's View), Z1/Z2 (the owner
  gets its own View back after another window borrowed the buffer), F1 (a fresh View starts at line 1), the
  `:ls` line (L1-L3), the hide stamps set at each core hide site, retention bounds, the wipe path, and `only()`
  with the non-`Copy` `Window`. Core workspace tests and session tests. Z1 can also be an oracle fixture:
  `:2,3fold<CR>9G:enew<CR>:split<CR>:b1<CR>zE:6,8fold<CR>4G<C-w>w:b1<CR>` (focus on w1; ruse's split is below,
  so check the `<C-w>w` target in the harness).
- Copy rule: a split taken while the source's ranges are stale (an unfocused source after edits) lands on the
  moved lines. Session unit test.
- P7, if Q2 chooses "follow": a session test that the returning window's fold moved with its lines. The
  divergence is recorded in `docs/parity/vim.md` VIM-FOLD, not in `known-divergences.txt`, which is only for
  divergences an open issue will fix.
- S3 (slice 4): a core workspace test that each window gets its own View back.
- The existing 185 `fold_*` fixtures (`02-legacy.jsonl`, 22 of them `fold_scroll_*`) must stay green after
  every slice. None splits a window, so they check that nothing single-window regressed.

## Every behavioural claim and its evidence

| Claim | Probed? |
| --- | --- |
| nvim folds are window-local; zo/zc/zR/zM/zE/zn/zN in one window leave another | yes: P2, P12, U2, Q1b-e |
| `:split`/`:vsplit` copy folds with per-fold open/closed state | yes: Q1a, P5a |
| `:split` copies the three fold options, including `:setlocal` values | yes: P1, R3, P8e, U1 |
| edits through one window move or drop the other windows' manual folds; undo does not restore | yes: P4a-b, Q6a-b |
| `foldmethod` indent/expr per window | yes: Q2a, P8b |
| indent-fold open state is per window and survives edits | yes: Q2b-f |
| `:e`/`:b` away and back restores the window's own folds (wininfo) | yes: P6a-b, Q3, Q7, P10, S1-S4 |
| a window with no history of A copies A's most recent `wininfo` entry (live if shown, stored otherwise, closed windows included) | yes: W1-W3 (re-run of the review's M1, M4, C1-C2), P5c, P11, T3 |
| the most recent entry supplies the cursor as well as the folds, also when that window was closed | yes: X1, X2, Y1, Y2 (H1, H2) |
| a `:split` of a window on another buffer behaves like `:new` for these cases | yes: Y1, Y2 against X1, X2 |
| ruse reuses the lowest-index hidden View, so H1/H2/S3 diverge today | by code reading (`buffers.rs:224-231`); **not run** |
| ruse has no `:new`/`:vnew`/`C-w n` | by code reading (`ex.rs:625`, `:654`; `ex_table.rs` only); **not run** |
| borrowing the most recent entry copies it; the owner gets its own back | yes: Z1, Z2 (re-run of the review's probe6) |
| a fresh window starts at line 1 when no window left the buffer; else at the most recent entry's leave-time cursor | yes: F1, F2 (re-run of the review's probe7) |
| `:ls` reads the current window's own entry, else the most recent | yes: L1-L3 |
| `wininfo` orderings beyond the probes (several closed windows, long histories) | **unverified**; slice 4's retention rule matches every probed case except F2 (recorded) |
| a split followed by an edit in one command moves both windows' folds | yes: W4 (the review's V11) |
| the per-window global option copy (`:setglobal` stays in the window and its splits) | yes: W5a-c (the review's G1-G3), R1, R4 |
| ruse: `:setlocal` then `:enew` shows the global value and `:b#` restores the local one (no leak) | yes: run in ruse through `Headless` by a non-author verifier (#881 comment, 2026-12-07) |
| ruse: `:set` in w2 reaches the next buffer opened in w1; `:setlocal fdm=indent` in w2 changes w1 | yes: same verification run |
| ruse copies the *local* window options into a View created when every View of the buffer is on screen | by code reading (`buffers.rs:231-238`); **not run** |
| a closed window's folds survive in nvim | yes: W3, Q5 corrected |
| stored folds of a window away from the buffer do not follow edits | yes: P7 |
| `:setlocal` / `:set` / `:setglobal` of a window option across a new buffer | yes: Q4a-c, R1-R2, R4-R6 |
| `zR` writes the local `'foldlevel'` only | yes: T1-T2 |
| the same results on the pinned v0.12.6 | **unverified** (probed on v0.12.7) |
| ruse's issue repro still diverges | by code reading; **not re-run** in ruse for this RFC |
| ruse's `view_for_buffer` gives w2 w1's View in S3 | by code reading (`buffers.rs:224-230`, lowest index wins); **not run** |
| ruse's `:setlocal`/`:setglobal` fold options ignore the level | by code reading (`set_exec.rs:330-332`); **not run** |
| A's per-view indent recompute costs V× | by reading; **unmeasured** |
| anchor cost per edit is `O(log A)`, 1.1-2.5 µs | measured earlier (`spec/perf-baseline.yaml:27-29`), not re-measured |
| Emacs (outline/hideshow) hides text per buffer, through overlays seen in every window | **unverified**, not probed. No Emacs-profile fold command exists in ruse today, so it does not bear on this decision |

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| Splits stop sharing folds, a user-visible change | it is the nvim behaviour and what F-007 promises. PRD F-007/F-026 comments updated in slices 1 and 3 |
| A stale `ViewId` key once slots are reused | the retire pass plus an invariant check that every key is a live View |
| Anchors held by hidden Views (after slice 4, bounded by windows × buffers plus one per buffer) | `O(log A)` per edit; released when the View retires or on `:bw` |
| Slice 4 keeps a closed window's View, and the hidden Views join the arena loops (`lend` pins, option updates) | bounded as above; slice 4 switches `buffer_cursor_line` to the own-else-most-recent View, which matches nvim's `:ls` (L1-L3) |
| The `:set`-reaches-other-windows divergence (Q5) covers three more options after slice 3 | documented in `docs/parity/vim.md`; fixed for all window options by #2080 |
| `WindowOptions` gains three fields, so every struct literal in core tests changes | they get `Default` values (manual, 0, true). Mechanical |
| Render shows folds in unfocused panes before #820 unifies the walkers | slice 2 waits for #820/#841 |

## Rollback

Each slice reverts alone. Slice 1 is TUI-only. Slice 3's core fields can be removed with the TUI maps restored.
No fold state is persisted (no `:mkview`/session files read or write folds), so there is no migration either way.

## Reference Invariants

- **INV-DOC-VIEW:** fold state stays out of the Document. Anchors are the existing mechanism, owned by the TUI.
- **INV-ANCHOR:** manual folds follow edits by line anchors, now per View.
- **INV-HANDLE:** `ViewId` keys must not outlive their View (the retire pass).
- **ARCH-OWN-001**, anti-pattern 8 ("storing view-local state in the document").

## Failure modes & Recovery

A leaked `FoldState` (a View retired without the pass) costs memory and a few anchors, and the invariant walker
reports it in debug builds. A missing entry for a live View means no folds, which is the same as today for a new View.

## Security impact

None.

## Performance impact

See option A: linear in the views on a buffer. The indent recompute is the one unmeasured multiplier. A bench in
#841's fold-index work should cover V=1 and V=3.

## Compatibility & Migration

No persisted data. Behaviour changes only with two or more windows on one buffer, or with `:setlocal`/`:setglobal`
fold options.

## Observability

None new. `:set fdm?`/`fdl?`/`fen?` report the current window's value.

## Alternatives

B and C above. D is rejected.

## Rejected approaches

- **D (keep per buffer):** contradicts F-007 and the nvim behaviour probed in P3, P1, P8 and Q1.
- **Fold ranges or open/closed bits in the core `View`:** violates the frontend-only fold rule (AGENTS.md). Option
  values in `WindowOptions` are not fold state; `'foldcolumn'` is the precedent.

## Trade-offs

A gives up nvim's stale-fold quirk (P7) unless Q2 says otherwise. Slice 4 keeps Views by a retention rule instead
of nvim's full per-(window, buffer) list, and clones a shown source's current cursor (F2). Until slice 4 it also
keeps the View-reuse divergences (H1, H2, S3, Z1, Z2, W1, W3), and until the Q5 issue it keeps
the window-option divergence. In exchange it adds no core identity type and reuses the View arena's lifecycle.

## Re-evaluation conditions

- A stable `WindowId` lands with the layout tree (view-window-workspace §2): revisit B for the reuse rule.
- A second computed fold method (tree-sitter, expr, marker): revisit C.
- A measurement showing the per-view indent recompute is significant: revisit C.
- Generational `ViewId`s: re-check the retire pass. (D-081: `ViewId`s stay never reused, not generational.)
- A fixture shows a `wininfo` ordering the retention rule gets wrong, or F2 matters in practice: keep more, or a
  leave-time cursor anchor.

## Open questions

- **Q1. Where do the three fold options live?** (a) core `WindowOptions`, beside `'foldcolumn'`; (b) TUI
  `FoldState`, plus a TUI global copy for `:setglobal`. *Recommend (a).* (b) re-implements split copying and
  option levels, which the core already does for every other window option. With (a), the fold options are fixed
  together with the rest when the Q5 issue makes the global copy per window.
- **Q2. P7: should a hidden View's folds follow edits made while it was away?** nvim leaves them at their old
  line numbers, on different text. (a) follow (the anchors already do this, so it costs nothing) and record an
  intentional divergence in `docs/parity/vim.md`; (b) match nvim by snapshotting line numbers on hide.
  *Recommend (a)*: nvim's behaviour comes from `foldMarkAdjust` walking only the windows that show the buffer,
  and reproducing it means extra code to move folds onto the wrong text (RFC-0017, better than vanilla). The one
  case where nvim's stale copy comes out ahead is **H2u**: the fold's lines are deleted while its window is away,
  then undone before it returns. nvim's copy is back on the right lines. With anchors the fold is gone, as it is
  in nvim for a window that showed the deletion (Q6a-b).
- **Q3. Slice 4, which View a window gets on `:e`/`:b`** (own last View, then the most recently hidden, then
  fresh; hide stamps; `last_views` on `Window`). It changes cursor restore too (H1, H2, S3). File it as its own
  core issue in the next milestone, or fold it into this RFC's slices? *Recommend its own issue.* It is a core
  View-reuse rule, and folds only inherit it.
- **Q4. Ship slice 1 before slice 2?** In between, the unfocused pane shows no folds, as today, but the focused
  pane's folds are its own, with the interim option semantics above. *Recommend yes*: slice 1 fixes the reported
  repro and waits only on #841, not on #820.
- **Q5. The per-window global option copy.** nvim keeps a global copy per window (W5), while ruse has one
  workspace-wide copy, so `:set` in one window reaches the next buffer opened in another. `:setlocal` does not
  leak in ruse (verified). This is true of every window option, not only the fold ones. No ordering constraint
  with computed fold methods follows from it; an earlier draft's claim to that effect is withdrawn. (a) A separate core issue for all window options, in the next milestone, with
  the fold options inheriting the fix; (b) fold slice 3 fixes it for all window options. *Recommend (a)*: it
  changes `Workspace::window_defaults` and `view_for_buffer` for some twenty options, which is not fold work.
  Until then it is a documented divergence.
- **Q6. A closed window's state (nvim keeps it in `wininfo`; H2, W3).** (a) Slice 4's retention rule keeps the
  closing window's View hidden while it is its buffer's most recent View. Others clone it, and H2 and W3 match,
  cursor included. (b) Retire it as today and record H2 and W3 as divergences. *Recommend (a)*. Cursor and folds then
  come from the same window, as in nvim (X2). It is bounded like `wininfo`, and it answers view-window-workspace
  OQ-1 narrowly.

## Decision

Accepted by the maintainer on 2026-12-07, with every recommendation:

| Question | Decision |
| --- | --- |
| Q1 | `'foldmethod'`, `'foldlevel'` and `'foldenable'` live in the core's per-window `WindowOptions` (slice 3, #2078) |
| Q2 | a hidden View's folds **follow** edits by their anchors. This is an intentional divergence (RFC-0017 style), recorded in `docs/parity/vim.md` VIM-FOLD with the H2u undo trade-off |
| Q3 | slice 4 is its own core issue (#2079, v0.3.1) |
| Q4 | slice 1 lands first (after #841), and slice 2 with #1003. Both are in v0.2.11 |
| Q5 | the per-window global option copy is its own issue for all window options (#2080, v0.3.1) |
| Q6 | a closed window's state is kept: its View stays hidden while it is its buffer's most recent View (slice 4) |

Also filed: indent-fold open state across edits (#2081, v0.2.12), and `:new`/`:vnew`/`C-w n` (#2082, v0.3.1).

## Changes since review

Revision 4 answers the third review (slices 1-3 and the keying ready; slice 4 text to fix):

- R1: slice 4 no longer moves another window's hidden View. Step 2 clones the most recent View (cursor and
  options in core, folds by the TUI copy rule), and the owner keeps its own (Z1, Z2 re-probed and matched).
  The one-close-kept-View rule becomes a retention rule bounded like `wininfo`. F1 matches. F2 (a shown source's
  current cursor instead of its leave-time one) is a recorded divergence. "Matches every probed ordering" is
  replaced by "every probed ordering except F2".
- R2: slice 4 switches `buffer_cursor_line` to the focused window's own View, else the most recent (L1-L3
  probed).
- Optional items taken: nothing is kept on the wipe path; a docked command-line window's View is never kept.

Revision 3 answered the second review (NOT READY, close; all eight earlier changes confirmed):

- N1: the hidden-View reuse path decides the common case. H1 and H2 are probed (X1, X2, Y1, Y2, with cursors)
  and recorded. Slice 4 now picks the most recently hidden View (hide stamps set at the core hide sites, not by
  frame diff) and keeps a closing window's View (Q6), which fixes H1 and H2 for folds and cursor. The TUI-only
  `fold_mru`/detached record of revision 2 is dropped.
- N2: ruse has no `:new`. The `:new` fixtures are rewritten with `:split` from another buffer (Y1, Y2), moved to
  slice 4, or made session tests. The record left slice 1, which keeps today's reuse rule.
- N3: `last_views` is a `Vec`, not `SmallVec` (no new core crate). `Window` losing `Copy` is named.

Revision 2 answered the first review (NOT READY, option A judged sound):

1. The P5c/T3 rule is corrected to nvim's most-recent `wininfo` entry (W1-W3). ruse approximates it with one
   record per buffer, and the residue is recorded as a divergence.
2. Q5 is corrected: a closed window's folds survive in nvim. Detached retention, one per buffer, is proposed (Q6;
   replaced in revision 3 by slice 4's close-kept View).
3. The copy rule (follow the source, clone, anchor at once) is added, with the `:split | 1d` fixture (W4).
4. The parity claim for the window-option path is dropped. The per-window global copy is Q5, a separate issue.
5. There are five split sites (`:sfind`) and two core accessors (`view_is_live` including hidden Views, and
   pane-to-`ViewId`).
6. Slice 4 gets a mechanism: `last_views` on the core `Window`, with no `WindowId`.
7. The deviation from `view-window-workspace.md` §1's `View { folds }` sketch is stated, and §1, §1.1, §3 and
   OQ-1 updates are planned.
8. #1151 is closed, so slice 3 needs a new follow-up issue. Slice 1 is sequenced after #841, the slice-1
   interim option semantics are stated, the fixture no longer claims option values the oracle cannot see, and
   slice 3 lists the inventory, PRD and config-schema scope.

## D-record draft

Recorded as D-078 in `spec/DECISIONS.md` (decided (design)).

## Appendix: probes

nvim v0.12.7, `nvim -u NONE -i NONE --headless -c 'luafile <probe>.lua' -c 'qa!'`. Each scenario starts from
`:only!`, `:enew!`, `bufhidden=hide`, ten lines `1`…`10`, `foldmethod=manual foldlevel=0 foldenable` and `zE`. The
reader for window `w`:

```lua
local function folds(w)
  return vim.api.nvim_win_call(w, function()
    local r, lv, n, l = {}, {}, vim.api.nvim_buf_line_count(0), 1
    while l <= n do
      local c = vim.fn.foldclosed(l)
      if c ~= -1 then table.insert(r, c .. '-' .. vim.fn.foldclosedend(l)); l = vim.fn.foldclosedend(l) + 1
      else l = l + 1 end
    end
    for i = 1, n do table.insert(lv, vim.fn.foldlevel(i)) end
    return 'closed[' .. table.concat(r, ',') .. '] lv[' .. table.concat(lv, '') .. '] fdm=' .. vim.wo.foldmethod
      .. ' fdl=' .. vim.wo.foldlevel .. ' fen=' .. tostring(vim.wo.foldenable)
  end)
end
```

Recorded output (abridged to the lines cited):

```text
P3  issue repro text={ "1", "", "3", "4" }
P4a dd line1 in w2: w1 closed[4-6] | w2 closed[1-2]
P4b o inside w1-fold from w2: w1 closed[4-7] | w2 closed[1-2]
P5a vsplit copies: w2 closed[3-5]
P5c :new then :b A (w1 shows A live): w3 closed[3-5]
P6a w2 :enew then :b A: w1 closed[2-3] | w2 closed[6-8]
P7  stale wininfo (w2 fold 6-8, 2 lines deleted above while away): w2 closed[6-8]
Q2a setlocal fdm=indent in w1 (sw=2): w1 closed[2-3,5-6] fdm=indent | w2 closed[] fdm=manual
P8b fdm=expr in w2: w1 fdm=indent | w2 closed[1-3] fdm=expr
P11 w1 left A (fold 4-6), new window w3 :b A: w3 closed[4-6]
P12 zn in w2: w1 closed[2-4] | w2 closed[] fen=false
P13 fold made in w1 after split: w1 closed[7-9] | w2 closed[]
Q1a split: w1 closed[2-3] lv[0110011100] | w2 closed[2-3] lv[0110011100]   (6-8 open in both)
Q1b zo 2 in w2: w1 closed[2-3] | w2 closed[]
Q1c zc 6 in w2: w1 closed[2-3] | w2 closed[6-8]
Q1d zR in w2: w1 closed[2-3] fdl=0 | w2 closed[] fdl=1
Q1e zE in w2: w1 closed[2-3] lv[0110011100] | w2 lv[0000000000]
Q2b zo 2 in w1, split -> w3: w1 closed[5-6] | w3 closed[5-6]
Q2c zo 5 in w3: w1 closed[5-6] | w3 closed[]
Q2d edit line 6 in w3: w1 closed[5-6] | w3 closed[]
Q2e O on line 1 in w3: w1 closed[6-7] | w3 closed[]
Q3  :enew, :b A keeps per-fold open state: closed[2-3] lv[0110011100]   (6-8 still open)
Q4a setlocal fdm=indent on A, :enew -> fdm=manual
Q4b back on A -> fdm=indent
Q4c :set fdm=indent on A, :enew -> fdm=indent
Q6a w2 deletes 5-7 (= w1 fold lines): w1 closed[] lv[0000000]
Q6b undo: w1 closed[] lv[0000000000]
Q7  indent, zo 2, :enew, :b A: closed[5-6]
R1  setlocal nu; enew (new buf) -> nu=false
R2  set nu; enew -> nu=true
R3  set fdl=2, setlocal fdl=5, split -> w2 fdl=5
R4  ... then enew in w2 -> fdl=2
R5  setglobal fdm=indent -> cur fdm=manual
R6  ... then enew -> fdm=indent
S3  w2 returns to A first: w2 closed[6-8] cursor=4
S4  then w1 returns: w1 closed[2-3] cursor=9
T1  zR -> local fdl=1 global fdl=0
T2  then new buffer in the window -> fdl=0
T3  w1 fold 2-3, w2 fold 6-8 (split from w1), new w3 from w1 :b A -> closed[2-3]
U1  zn, split -> w2 fen=false foldclosed(2)=-1
U2  zN in w2 -> w2 foldclosed(2)=2 w1 fen=false
W1  w1 2-3 (layout first), w2 6-8 (left A last, MRU); :new from w1, :b A -> closed[6-8]
W2  w1 2-3, w2 (split clone, never left A) 6-8; :new from w2, :b A -> closed[2-3]
W3  w2 (6-8) closed while showing A, w1 shows A 2-3; :new, :b A -> closed[6-8]
W4  :5,7fold, :split | 1d -> w1 closed[4-6] | w2 closed[4-6]
W5a setglobal fdm=indent in w1; new buffer in w2 -> manual
W5b :new from w2 -> manual
W5c :new from w1 -> indent
X1  w1 left A first (2-3,c9), w2 last (6-8,c4); new window :b A -> closed[6-8] cursor=4
X2  w1 left A (2-3,c9), then w2 (6-8,c4) closed on A; new window :b A -> closed[6-8] cursor=4
Y1  as X1, the new window a :split of a window on B -> closed[6-8] cursor=4
Y2  as X2, the new window a :split of a window on B -> closed[6-8] cursor=4
Z1a w2 :b A -> closed[2-3] cursor=9
Z1b w1 returns while w2 shows A -> closed[2-3] cursor=9
Z2  w2 left A after borrowing; w1 leaves and returns -> closed[2-3] cursor=9
F1  w1 on A c9, never left; new window :b A -> closed[2-3] cursor=1
F2  w1 left A at c9, back, now c3; new window :b A -> closed[] cursor=9
L1  :ls in w1 (left A at 9; w2 left later at 4) -> line 9
L2  :ls in w2 -> line 4
L3  :ls in a new window -> line 4
```
