---
doc: rfc
project: ruse
title: "RFC-0034: An editable command-line window as a bottom-docked member of the window list"
summary: >
  `q:`, `q/` and `q?` open a read-only list overlay today. RFC-0018 slice 4 promises a real editable Scratch
  buffer, but it does not say where the window sits, and the equal-tile flat layout cannot place it. This RFC
  re-measures nvim v0.12.6 and checks what the arena already has. It proposes a window that stays in the flat
  list but is docked at the bottom and left out of tiling, so index-keyed focus keeps working. A wiped Scratch
  buffer backs it, and the ordinary Vim engine edits it. `<CR>` runs the line through the prompt's accept
  path. E11 comes from an Ex allowlist plus a Workspace guard on buffer and focus switches. It reconciles
  RFC-0032's `'cedit'` slice with this window.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../accepted/RFC-0018-multi-buffer-arena.md
  - ../accepted/RFC-0032-cmdline-completion.md
  - ../accepted/RFC-0033-ex-command-line-front-end.md
  - ../../design/buffer-arena-and-global-state.md
  - ../../design/view-window-workspace.md
  - ../../design/input-engine.md
  - ../../../spec/PRD.yaml
  - ../../../spec/DECISIONS.md
---

# RFC-0034: An editable command-line window as a bottom-docked member of the window list

- **Status:** proposed (revised after independent review: Q1 now A′, Q3/Q4 specified, slices resized)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-30
- **Decision link:** D-075 (draft at [§ D-record draft](#d-record-draft); not yet in `spec/DECISIONS.md`)
- **Issues:** #947 (editable `q:`, `q/`, `q?`); RFC-0032 slice 5 (`'cedit'`)

<!-- Hard-to-reverse: this decides a window attribute that tiling skips, the lifetime of a special buffer, and
     which commands and focus moves the editor refuses while that window is open. -->

## Summary

`apps/tui/src/input/cmdwin.rs` is a read-only list overlay. RFC-0018 (D-057) and
`docs/design/buffer-arena-and-global-state.md` slice 4 promise "a `Scratch` buffer seeded with history" in its
place. They do not say which window shows that buffer. The layout is a flat list with one split direction and
equal tiles. It cannot place nvim's full-width bottom window of `'cmdwinheight'` rows. The slice 1 enums the
cmdwin depends on (`BufferKind`, `Disposition`) are not built either.

This RFC settles four open choices: where the window lives, which buffer backs it, how `<CR>` runs a line,
and where E11 is enforced. It also gives slices of 1,500 lines or fewer.

The recommendation is **A′**: the cmdwin is an ordinary `Window` in `Workspace::windows`, always last, with a
`docked_bottom(height)` attribute. `window_rects` leaves a docked window out of tiling. Because the window
stays in the list, the 32 frontend sites that key on the `ws.focus()` index keep working unchanged. A wiped
`Scratch` buffer backs the window, and the ordinary Vim engine edits it. `<CR>` closes the window first and
then hands the line to the accept path that the `:`/`/` prompt already uses. E11 has two layers: an Ex
allowlist taken from nvim's `EX_CMDWIN` flag, and a Workspace guard on every buffer and focus switch.

## Motivation / Problem

### 1. Premise check on `origin/main` (`86d49b9b`)

| Claim (issue #947, design doc) | Status on main | Evidence |
| --- | --- | --- |
| `cmdwin.rs` is a read-only list | **true** | `cmdwin.rs:1-13`; `feed_cmdline.rs:222-273` swallows every key except `j`/`k`/`<Up>`/`<Down>`/`G`/`<CR>`/`<Esc>`/`<C-c>` |
| The arena has a Scratch buffer kind | **false** | no `BufferKind`/`Disposition` type in `crates/`; INV-BUFFER-KIND is marked "NOT YET ENFORCED" (`docs/invariants/reference-invariants.md:77`); design-doc slice 1 says "The enums ... remain" |
| An unlisted buffer can be created | **false** | `Workspace::add_buffer` (`crates/core/src/workspace/buffers.rs:197`) always appends to `buffer_order`, so `:ls` lists it |
| A window can sit at the bottom with its own height | **false** | `Workspace::split` sets ONE `SplitDir` for the whole flat list (`windows.rs:92`); `window_rects` (`apps/tui/src/ui/layout.rs:20`) tiles equal shares. A plain list member re-tiles a `:vsplit` layout horizontally and gets `rows/n` rows, not `'cmdwinheight'` |
| Buffers can be retired | **true** | `remove_buffer` (`buffers.rs:311`) sets the buffer's arena slots to `None` |
| Retirement is observable, so frontend `DocumentId`-keyed maps prune | **false** | no retirement `Effect` exists; design-doc slice 1 lists it as remaining. A Scratch buffer wiped on every `q:` close needs it, or highlighter, fold and line-index entries leak |
| `'cmdwinheight'`, `'cedit'` exist | **false** | names only in `input/nvim_options.rs:13,97`; census `nvim.opt.cmdwinheight`, `nvim.opt.cedit` open |
| RFC-0032 slice 5 (`'cedit'`) is built | **false** | no `cedit` reader in `apps/` |
| Per-window frontend state is keyed by the focus index | **true** | 32 reads of `ws.focus()` outside tests: `ui/render.rs` (185, 271), `ui/render/window.rs` (6, 784-846), `ui/render/status.rs:46`, `app/session/normal_keys.rs` (5, 193-263), `normal_chord.rs`, `scroll.rs` (4, from 86), `route.rs:298`, `frame.rs` (2), `nested.rs` (2), `ex_exec.rs` (2), `ex_exec/shell.rs`, `term_normal.rs:23`, `set_exec/display.rs:104`, `abandon.rs:269`, `trace_check.rs` (41, 60) |
| ruse draws one status line per window | **false** | one global status bar (`ui/render/status.rs`) and divider rows between panes (`render/chrome.rs` `draw_separators`), as nvim's `'laststatus'` 3 |

So slice 4's prerequisite (slice 1) is unbuilt, and nothing answers where the window goes. That question
touches the Window model: view-window-workspace.md keeps the layout flat, and a layout tree is a non-goal of
RFC-0018. It is a boundary decision, so this RFC comes before any code.

The current overlay also diverges where it already works. `<Esc>` closes it, but in nvim `<Esc>` in Normal
mode leaves the window open (W9). `<C-c>` closes it without running, but in nvim it continues on the command
line with the line (W7).

### 2. nvim v0.12.6 ground truth (measured)

`nvim --clean`, 80x24 tmux PTY, keys sent with `tmux send-keys`, screen captured. The captures are in the
author's scratch directory; each row can be reproduced from its key string. `a.txt` and `b.txt` are new,
unsaved buffers.

| # | Keys | Observed |
| --- | --- | --- |
| W1 | `:echo 1⏎ :echo 22⏎ q:` | A full-width window at the bottom, 7 rows (`winheight(0)`=7). Its status line reads `[Command Line]` and the ruler reads `3,0-1`. The rows are `echo 1`, `echo 22` and an empty last line, each after a `:` gutter column. The cursor is on the empty line, in Normal mode. The window above shrinks. |
| W2 | `q:` then `:echo [&bt,&ft,&bl,&bh,&swf]` | `nofile`, `vim`, `1` (listed), `wipe`, `0` (no swap). `bufname()` is `''`, and the status shows `[Command Line]`. |
| W2b | `q:` then `:echo [&foldenable,&foldmethod,&foldcolumn]` | `0`, `manual`, `0`: the window has no folds. |
| W3 | `/foo⏎ ?bar⏎ q?` | The search ring with a `?` gutter. `getcmdwintype()` is `?` and `&ft` is `''` (`vim` only for `:`). `q/` is the same with `/`. |
| W4 | `:set cwh=3⏎ q:` | `winheight(0)`=3. |
| W5 | `:vsplit⏎ q:` | The two side-by-side windows stay; the cmdwin spans the full width below both. |
| W6 | `q:` `k$r3⏎` on `echo 22` | Runs `echo 23` in the previous window and closes the cmdwin. `histget(':',-1)` is `echo 23`, and the `echo 22` entry stays. Reopening `q:` shows `echo 1`, `echo 22`, `echo 23` and an empty line. The edit is not kept: the buffer is reseeded. |
| W6b | `q:` `iecho 42⏎` (Insert mode) | `<CR>` in Insert mode runs the line too (`42`). |
| W6c | `q:` `ibogus⏎` | The cmdwin closes, then `E492: Not an editor command: bogus`. |
| W6d | `ihello⎋ q/` `ill⏎` | The search runs in the previous window (col 3); `@/` and the newest `/` history entry are `ll`. |
| W6e | `:e a.txt⏎ :e b.txt⏎ q:` `iecho 1⏎` then `:echo [@#, @.]` | `['a.txt', 'echo 1']`. The alternate file is unchanged by the round trip, and Insert-mode `<CR>` left Insert properly (`".` is set). |
| W7 | `:echo 1⏎ q: k <C-c>` | The cmdwin stays drawn. The command line shows `:echo 1` with the cursor at its end. `⏎` then runs it (`1`). |
| W7b | `:echo 5⏎ q: kA5 <C-c>` | The same from Insert mode, with the edited line (`:echo 55`). |
| W8 | `q: :q⏎`; `q: <C-w>c`; `q: :close⏎` | Each closes the cmdwin without running anything. `:q` itself enters the `:` history (`histget(':',-1)`=`q`). |
| W9 | `q: ⎋` | Nothing happens: still the cmdwin, in Normal mode. |
| W10 | `q:` then `:e foo`, `:new`, `:b1`, `:bd`, `:enew`, `:help`, `:tabnew`, `:only`, `:args`, `:wincmd w`, `<C-w>w` | Each gives `E11: Invalid in command-line window; <CR> executes, CTRL-C quits`, and the cmdwin stays. |
| W10b | `:e a.txt⏎ :e b.txt⏎ q:` then `<C-^>`; then `<C-o>` | Each gives E11. |
| W10c | `q:` then `:cd /tmp` | Allowed: prints `/private/tmp`. |
| W10d | `q:` then `:w`; then `:w /tmp/x` | `E382: Cannot write, 'buftype' option is set`. With a file name the write succeeds (`[New] 1L, 1B written`). |
| W11 | `q:` then `:normal q:` | `E1292: Command-line window is already open`. |
| W12 | `:abc<C-f>` | Opens the cmdwin with `abc` as the last line, ruler `2,4`. That is Normal mode (`mode()`=`n`) with the cursor one past the end of the line. `X` then deletes `c`. `/foo<C-f>` opens the search window the same way. RFC-0032 row E37 agrees. |
| W13 | `q:` then `:ls!` | `1 #a "[No Name]"` and `2 %a "[Command Line]"`: listed while open, and the previous buffer reads `#a`. After `:q`, `:ls!` shows only buffer 1: the cmdwin buffer is wiped. |
| W13b | `:e a.txt⏎ :e b.txt⏎ q: :ls⏎` | `a.txt` is `h`, `b.txt` is `#a`, `[Command Line]` is `%a`. After `:q`, `:ls` shows `a.txt` as `#h` and `b.txt` as `%a` again. |
| W14 | `q:` `kyy :q⏎ p` | The yank reaches the editor's unnamed register: registers are shared. |
| W15 | `q:` `iecho 1⎋oecho 2⎋u` | Normal undo works inside the window (`1 line less`). |
| W16 | `q:` `ise<Tab>` | A popup menu with `set`, `setfiletype`, `setglobal` and `setlocal`. The mode line reads `-- Command-line completion (^V^N^P) match 1 of 4`. `<C-x><C-v>` does the same. In a `q/` window `<Tab>` inserts a literal tab. |

Source reading, not measured:

- `open_cmdwin()` in nvim's `ex_getln.c` returns the cursor line to the command-line code. That code then
  accepts the line as if it had been typed. This is why W6 adds the line to history and why W6c shows the
  error after the window closes.
- In the pinned `ex_cmds.lua`, 305 of the 554 command entries carry `EX_CMDWIN`. `write`, `cd`, `quit`,
  `close`, `normal`, `set`, `ls` and `wincmd` have it. `edit`, `buffer`, `bnext`, `only`, `args`, `new`,
  `help` and `tabnew` do not. `wincmd` has the flag but `:wincmd w` gives E11 (W10), so a runtime check on
  window and buffer switches backs up the flag.

## Decision criteria (fixed before the options)

- **C1 parity:** each W row is either matched or listed as a divergence under F-026.
- **C2 boundaries:** Input → `Command` → editor; all edits go through transactions; Document does not know
  View (INV-DOC-VIEW); folds stay frontend-only.
- **C3 no layout rewrite:** the flat layout stays flat. A layout tree is a non-goal of RFC-0018 and would
  need its own RFC.
- **C4 one editor:** the window is edited by the Vim engine that edits every buffer. No second line editor.
- **C5 reversibility:** each slice can be reverted alone. The overlay can come back until the slice that
  removes it.
- **C6 size:** slices of 1,500 lines or fewer, tests included.
- **C7 focus addressing:** the 32 index-keyed `ws.focus()` sites (§1) keep naming the focused window without
  a per-site redirect. Every site that is changed is listed.
- **C8 async safety:** a window that closes on its own while the cmdwin is open cannot leave focus or the
  return target dangling. A terminal exit, a reload or a wipe are examples.

## Options and recommendation

### Q1. Where the window lives

| Option | C1 (W1/W4/W5) | C3 | C4 | C7 | C8 | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| A. A plain member of `Workspace::windows` | **fails**: re-tiles a vsplit, gets an equal share | ok | ok | ok | ok | rejected |
| A′. **A member of `windows`, always last, marked `docked_bottom(height)`; `window_rects` leaves it out of tiling** | ok | ok | ok | **ok**: it has an index, so `focus()` names it | ok with a `ViewId` return target (below) | **recommended** |
| B. A layout tree with fixed-size leaves | ok | **fails** | ok | ok | ok | rejected here (a separate RFC if wanted) |
| C. An optional slot on `Workspace`, outside `windows` | ok | ok | ok | **fails**: all 32 sites would address `windows[focus]`, the wrong pane. Scrolling, `zz`, cursor placement, highlights, folds and signs would act on the window above | ok | rejected |
| D. An `EditorState` owned by `InputEngine` | ok | ok | partial | fails as C does | ok | rejected: an input engine that owns a document breaks "engines never mutate" (C2) |

Measured rows W1, W4 and W5 come from geometry, not from list membership. A′ moves the difference into
`window_rects` and leaves addressing alone.

**A′ in detail.**

- `Window` gains `dock: Option<Dock>`, where `Dock::Bottom { rows: u16 }` is the only variant. At most one
  docked window exists, and it is always the last entry of `windows`. `assert_invariants` checks both.
- `Workspace::open_docked(view, rows) -> usize` pushes the docked window and focuses it.
  `close_docked() -> Option<DocumentId>` removes it and returns the retired Scratch id. While a docked
  window exists, `split` inserts before it. In practice E11 blocks every way to reach `split` from the cmdwin.
- `window_rects(cols, text_rows, windows)` tiles only the undocked windows. It tiles them in
  `text_rows - rows - 1` rows, where `rows = min('cmdwinheight', text_rows - 2)`. The docked window gets the
  full width below one divider row. With `:vsplit` the columns keep their split, and the docked window spans
  under all of them (W5).
- `draw_separators` draws the tiling dividers among the undocked rectangles as it does now. It adds one
  horizontal divider above the docked rectangle.
- **Index-keyed sites (C7):** none of the 32 change meaning, because the cmdwin has a real index.
- **Window-list walkers.** These are reviewed in slice 1. Each one either reads a new `tiled_count()` (the
  undocked windows) or cannot be reached while a dock exists:

  | Site | What it counts | With a dock |
  | --- | --- | --- |
  | `core/workspace/windows.rs:112` `close_focused` | refuses the last window (`len() <= 1`) | counts `tiled_count()`; refuses the dock itself, which only `close_docked` closes |
  | `core/workspace/windows.rs:134` `close_windows_showing` | loops while `len() > 1` | loops while `tiled_count() > 1` and skips the dock, so the last tiled window is repointed, not closed |
  | `core/workspace/windows.rs:158` `only` | keeps the focused window | returns 0 while a dock exists; `:only` is E11 anyway (W10) |
  | `ui/render/status.rs:45-46` `[win N/M]` | `focus() + 1` of `window_count()` | `M` is `tiled_count()`; the tag is left out while the dock is focused |
  | `app/abandon.rs:182,185` `:q`/`:close` leave a window or the editor | `window_count() > 1` | not reached: the session routes `:q`/`:close` in the cmdwin to `close_docked` first (W8) |
  | `app/abandon.rs:269` other modified windows | walks every index | skips the dock (a `Scratch` is never "modified" for the quit guard) |
  | `app/session/normal_keys.rs:583` `{count}<C-w>w` | `focus_window(n - 1)` | refused by the focus rule (E11, W10) |
  | `app/session/ex_exec.rs:128` scroll height | `window_count() == 1` | `tiled_count() == 1`; the cmdwin's own height comes from its rect |
  | `app/session/ex_exec/files.rs:238` "file already shown" search | `0..window_count()` | not reached: E11 by the allowlist |
  | `app/session/ex_exec/listings.rs:50` health `buffers:` | `window_count()` | unchanged (it reports windows; the dock counts while open) |
  | `headless.rs:684` test helper | `0..window_count()` pane search | unchanged (its tests open no dock) |
  | `window_buffers()` consumers | every window | unchanged; consumers skip `Scratch` |

- **Close paths keep a tiled window (C8).** The close paths switch to `tiled_count()`. The alternative, closing
  the dock first, would drop the user's edit in the cmdwin just because a background terminal exited. The core
  invariant is "a dock exists only with at least one tiled window", checked in `assert_invariants`. A terminal
  exit (`close_exited_terminals`, `ex_exec/shell.rs:170-183`) runs `close_windows_showing` and then
  `remove_buffer`. If the terminal was in the last tiled window, that window is repointed to the alternate or a
  new empty buffer, as today, and the dock stays.
- **Return target (C8):** the docked window stores `prev: ViewId`, not an index. On close, focus goes to the
  window that shows `prev`. If that window closed meanwhile, focus goes to the last tiled window, the nearest
  equivalent of nvim's `wp == NULL` fallback. The invariant above guarantees that one exists.

**The status line (rendering).** ruse has no per-window status lines. It draws one global bar and divider
rows, like nvim's `'laststatus'` 3. The cmdwin needs nothing new. The bar describes the focused window, which
is the cmdwin, so it shows the buffer name `[Command Line]` and its ruler. The divider above the docked window
is the ordinary horizontal divider. nvim at `'laststatus'` 2 draws a `[No Name]` status line for the window
above (W1). ruse does not, and that is the existing `'laststatus'` divergence, not a new one. The kind glyph is
a one-column gutter painted in the sign-column slot. The cmdwin view has folds disabled (W2b) and no signs.

### Q2. Which buffer backs it

A `BufferKind::Scratch` buffer in the arena (design-doc slice 1, the `Scratch` variant only).

- It is seeded with the ring's entries and an empty last line, and wiped when the window closes (W13).
- `:w` without a file name gives E382 (W10d). `:w {file}` writes, as in nvim. The modified-buffer quit guard
  and the recovery journal skip it.
- It is named `[Command Line]` for display.
- `Disposition` follows nvim: listed while open (W2, W13). The design doc says "Unlisted"; that line is
  amended when this lands.
- Wiping it emits the new retirement Effect (slice 0), so the frontend's `DocumentId`-keyed maps
  (highlighters, folds, line indexes) prune it.
- The docked window's view is installed directly. It does not go through `focus_buffer`, which would record
  the alternate. The open path saves `alternate()`, sets it to the previous buffer while the window is open
  (W13 and W13b show it as `#`), and restores the saved value on close (W6e).

### Q3. How `<CR>` runs the line

`InputEngine` cannot read the Scratch buffer, and history lives in the engine. So `<CR>` is a round trip
through the session:

1. In the cmdwin, `<CR>` (Normal or Insert, W6, W6b) makes the engine return `Feed::CmdwinAccept`. The engine
   tracks only the open kind (`:`, `/` or `?`).
2. The session handles `CmdwinAccept`. In Insert mode it first applies the ordinary Insert-exit command, so
   the insert's undo group closes and `".` is set as nvim sets it (W6e). It then reads the cursor line from
   the focused Scratch document and calls `close_docked()`. That restores focus to `prev` and the saved
   alternate, then retires the buffer. Last, it calls `engine.accept_cmdwin_line(kind, line)`.
3. `accept_cmdwin_line` is today's accept code moved out of `feed_cmdwin`. It pushes the line to the matching
   ring and returns `Feed::ExecuteEx(line)` or `submit_search(..)`, which the session dispatches as a typed
   line. An empty line runs nothing.

The window closes **before** execution, so ranges, `%` and searches apply to the previous window (W6d), and
an error appears after the window is gone (W6c). This amends design-doc open question 3, which said to use the
`:normal`/`:g` driven executor: the line is a finished command line, not keys (§2, source reading). E1292
(W11) is checked where `q:` and `'cedit'` open the window.

### Q4. Where E11 is enforced

nvim's rule is default-deny: a command without `EX_CMDWIN` gives E11. ruse enforces it in two layers.

1. **Ex allowlist.** While a docked cmdwin is open, the Ex dispatcher refuses any command whose table row lacks
   `EX_CMDWIN`. The rows come from RFC-0033's table generated from `ex_cmds.lua`. **That table must carry
   the `EX_CMDWIN` flag;** RFC-0033's flag list does not name it yet, and this RFC asks slice 1a to add it.
   If this RFC's slice 2 lands before RFC-0033 slice 1a, a temporary generated list of the 305 flagged names
   is used. A test checks it against the pinned `ex_cmds.lua`. This gives `:only`, `:args`, `:e`, `:b`, `:bd`
   and `:help` E11 (W10), while `:cd` and `:w` pass (W10c, W10d).
2. **Workspace guard: a docked window pins focus.** Commands that carry the flag can still switch windows
   (`:wincmd w`), and many switches are not Ex commands at all. So `Workspace` enforces one generic rule: **a
   docked window pins focus.** While a dock exists, no method may change the focused window or the buffer it
   shows, except `close_docked`. Core knows nothing about the cmdwin, history or E11.
   - The focus movers return `#[must_use] Result<_, Refused::FocusPinned>`. They are `focus_buffer`,
     `cycle_buffer`, `focus_window`, `focus_next`/`focus_prev` and `split`. Today `focus_buffer` returns a
     `bool` that callers may ignore. The `Result` makes the compiler list every caller, and each one must
     handle the refusal.
   - `remove_buffer` of a buffer other than the dock's stays allowed, because a terminal exit needs it. It
     repoints tiled windows in place and never moves focus. `remove_buffer` of the dock's own buffer is refused
     (`:bd`, or `:b N` naming it).
   - The session maps `FocusPinned` to E11 for moves the user starts. These are `<C-^>` and cross-buffer
     `<C-o>`/`<C-i>` (W10b), `gf`, `<C-]>`, `'A`, the `<C-w>` moves including `{count}<C-w>w`, LSP goto
     definition, and a mouse focus change if one is handled.

   **Code that moves focus temporarily.** Three sites move focus and then move it back:
   - `apply_workspace_edit` (`lsp_coordinator.rs:708-751`) serves rename, code-action apply and server
     `workspace/applyEdit`. It focuses each file, applies that file's edits, then refocuses the original
     buffer. If a focus move were refused and the edits applied anyway, they would land in the Scratch buffer.
     **Chosen: the whole of `apply_pending` (`lsp_coordinator.rs:294-337`) waits until the dock closes.**
     One rule covers every LSP result that `apply_pending` applies, not only the ones that move focus:
     - **Format edits** (`pending_edits`) apply to the *focused* document without moving focus, so the focus
       rule would never fire. A format response that arrives after `q:` would write into the Scratch buffer.
       Deferring the whole function keeps them queued until focus is back on the buffer they were requested
       for.
     - **Rename, code-action and server `workspace/applyEdit` edits** (`pending_rename`,
       `pending_server_edits`, the selected action's edit) stay queued. The server's `{applied}` reply waits
       with them.
     - **`goto_jump`** is not deferred: `open_docked` drops it. A goto requested before `q:` and applied after
       the cmdwin line ran would jump out of context. Applied inside the dock it would give a late E11.
       Dropping it matches a goto the user has abandoned by opening another window.
     - Everything still queued runs on the first `apply_pending` after `close_docked`.
     - The alternative, keying format edits by the `DocumentId` they were requested for, was not chosen. It
       fixes format edits only, and every new kind of pending result would need the same care. "Nothing in
       `apply_pending` runs while a dock exists" is one check at the top of the function.
     - Deferral is safe because file buffers cannot change while focus is pinned. Every edit then targets the
       Scratch buffer, and `<CR>` closes the dock before it runs anything. The one other writer is the disk
       watcher: `autoread` in `disk_watch.rs` reloads a changed file with `reload_undoable` (line 131), and it
       does so without a focus change. **Disk reload is deferred too while a dock exists.** The check sits in
       `autoread` itself, so the periodic watcher and a user-run `:checktime` both leave the change for the
       next check after `close_docked`. So a deferred LSP edit still applies to the text the server
       saw, and a reload is never applied under an edit that is waiting.
     - The reply waits as long as the user stays in the cmdwin. If a server times out its `applyEdit`, it
       reports a failure and the user re-runs the action. That case is a re-evaluation condition.
     - Applying the edits by `DocumentId` without a focus change was rejected for now. It needs a new core
       edit path for a document that is not focused, and a trace rule for it: RFC-0020 R6 records only the
       focused document.
   - `write_new_file` (`emacs_files.rs:423-449`) focuses the buffer to write, then restores focus. It is
     Emacs-profile only, and the Emacs profile opens no dock. It still handles the `Result` like every caller:
     on a refusal it writes nothing and reports why.
   - The open helper (`dispatch/open.rs:69,129`) is used by `apply_workspace_edit` (deferred, above), by `:e`
     (E11 by the allowlist) and by LSP goto (E11 by the guard).

   The other focus movers are `session/keys.rs:264`, `ex_line.rs:653,686`, `ex_exec/files.rs:241`,
   `ex_exec/shell.rs:148` (`:terminal`, which the allowlist also refuses), `normal_keys.rs:584` and
   `buffer_picker.rs:48`. Each reports the refusal.

## Guide-level explanation

`q:` opens a window at the bottom of the screen, `'cmdwinheight'` rows tall. It lists your `:` history with an
empty line last. Edit any line with the usual Vim keys and press `<CR>` to run it in the window you came from.
`:q` closes the window and runs nothing. `<C-c>` puts the line back on the command line so you can finish it
there. `q/` and `q?` do the same for searches. Commands and keys that would leave the window give E11. Those
include `:e`, `:b`, `:only`, `<C-^>` and `<C-w>w`.

## Reference-level explanation

- **Core (`crates/core/src/workspace/`):**
  - `BufferKind { Ordinary, Scratch }`; more variants come with their own consumers.
  - `add_scratch_buffer(bytes, name)`.
  - The retirement Effect.
  - `Window::dock`, `open_docked`, `close_docked`, `tiled_count`, `docked()`.
  - The generic rule "a docked window pins focus": `#[must_use] Result<_, Refused::FocusPinned>` on every
    focus mover, and `remove_buffer` refused for the dock's own buffer.
  - `open_docked` refuses a second dock, which the session reports as E1292.
- **Frontend:**
  - `InputEngine` keeps only the open kind, plus `Feed::CmdwinAccept` and `accept_cmdwin_line`. Every other
    key goes to the Vim engine unchanged.
  - `window_rects` and `draw_separators` handle the dock.
  - The kind gutter.
  - `'cmdwinheight'` (`editor.cmdwinheight`, default 7) joins `spec/config-schema.yaml`.
- **History:** the window never writes the ring; only the accept path does (W6).

## Slices

Sizes include tests.

0. **Slice 0, Scratch buffer and retirement Effect (core, ~500).**
   - `BufferKind::Scratch` and `add_scratch_buffer`.
   - The retirement Effect, with frontend map pruning and the debug assert.
   - The E382 behavior for `:w` and the quit-guard/journal exemptions.
   - No user-visible change.
1. **Slice 1, docked window and focus guard (~1,400; the `Result` change touches about 12 callers).**
   - `Window::dock`, `open_docked`/`close_docked` with the `ViewId` return target.
   - `tiled_count` and the window-list walkers reviewed above; `window_rects` and `draw_separators` for the
     dock.
   - The "a docked window pins focus" rule, the `Result` on every focus mover, and every caller handling it.
   - `apply_pending` and the disk-reload check deferred while a dock exists; `open_docked` drops a pending
     goto.
   - The alternate save/restore.
   - Unit tests plus a layout snapshot test. There is no user-visible entry point yet; tests open the dock
     directly. Planned tests:
     - A terminal exit closes the last tiled window while a dock is open. The tiled window is repointed, the
       dock stays, and `close_docked` returns focus to that window.
     - An LSP rename response arrives while a dock is open. No edit lands in the Scratch buffer. The edits
       apply to the files after `close_docked`, and the server reply is sent then.
     - An LSP format response arrives while a dock is open. The Scratch buffer is unchanged, and the format
       edits apply to the file's buffer after `close_docked`.
     - A file changes on disk while a dock is open. It is reloaded only after `close_docked`.
     - The window-list walkers in the Q1 table, as one table-driven test: one row per walker with a dock
       present, so the slice stays under 1,500 lines.
2. **Slice 2, editable `q:`/`q/`/`q?` (~1,300).**
   - `q:` opens a docked Scratch window: seeding, `'cmdwinheight'` (W4), the gutter, the `[Command Line]`
     name.
   - `Feed::CmdwinAccept`, with the Insert exit and close-then-execute (W6 to W6e).
   - `:q`/`:close`/`<C-w>c` close it (W8); `<Esc>` stays (W9).
   - The Ex allowlist (W10, W10c, W10d) and E1292 (W11).
   - Deletes the overlay: the `cmdwin.rs` list, `cmdwin_rows` and the event-loop paint branch.
   - Oracle fixtures in `tools/parity/fixtures/nvim/i947.jsonl` for the buffer, history and register results
     of W6, W6c, W6d and W6e. PTY tests for the screens of W1, W4, W5, W8, W9, W10 and W10b.
3. **Slice 3, `<C-c>` and `'cedit'` (~500).**
   - `<C-c>` from Normal and Insert reopens the `:`/`/` prompt seeded with the cursor line. The window stays
     drawn until the prompt ends (W7, W7b).
   - RFC-0032 slice 5 lands here. The cedit key opens this window with the typed text as the last line and
     the cursor one past its end (W12). That needs the cursor allowed one past the end in Normal mode for
     this view, as `'virtualedit'` `onemore` allows.
   - The census items `nvim.opt.cedit` and `nvim.opt.cmdwinheight` close here.
4. **Slice 4, completion and filetype (~600).**
   - In a `:` window, Insert `<Tab>` and `<C-x><C-v>` complete the line through RFC-0032's Ex completer in the
     Insert popup (W16). A `/`/`?` window inserts a tab.
   - ruse has no grammar for `filetype` `vim`. Until one exists, the window has no highlighting, recorded as
     an F-026 divergence.

**Reconciling RFC-0032 slice 5.** RFC-0032 sends `'cedit'` to "the existing `q:` window", which stays
read-only until the editable one lands (its § Re-evaluation conditions). If this RFC is accepted, RFC-0032
slice 5 is built as slice 3 here, on the editable window. That avoids building cedit on the overlay and then
moving it. If RFC-0032 slice 5 is built first, slice 3 here moves it from the overlay to the docked window.
The work is about the same either way.

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| Every `focused()` caller sees the Scratch buffer while the cmdwin is open (status bar, LSP, disk watch, `%` register) | `Scratch` has no `Files` entry, so path-keyed consumers (LSP, journal, disk watch) skip it as they skip `[No Name]`. A test opens `q:` over an LSP-attached file and asserts no `didChange` |
| Code that walks `windows` treats the dock as a tile | walkers are reviewed in slice 1. `tiled_count` replaces `window_count` where "user windows" is meant. `assert_invariants` keeps the dock last and unique |
| A window closes on its own while the cmdwin is open | close paths count `tiled_count()`, so a tiled window always remains, and the return target is a `ViewId` with a fallback (C8). A slice 1 test covers a terminal exit that closes the last tiled window |
| An LSP result arrives while the cmdwin is open | the whole of `apply_pending` waits until the dock closes, and so does the server's `applyEdit` reply. A pending goto is dropped when the dock opens. Slice 1 tests cover a rename and a format response |
| A file changes on disk while the cmdwin is open | the reload check is deferred until the dock closes. A slice 1 test covers it |
| A wiped buffer per `q:` leaks `DocumentId`-keyed frontend state | the slice 0 retirement Effect, plus the debug assert from the design doc's §Retirement |
| The alternate file changes | it is saved and restored around the window (W6e, W13b) |
| Trace and replay see cmdwin keys | keys are traced as keys, and the window is deterministic from the ring. `trace_check.rs` records `(focused_view, focus)`, and both stay valid because the dock has an index. A replay test covers `q:` with an edit and `<CR>` |
| `<Esc>` no longer closes the window (user-visible) | nvim's behavior (W9). The release note and the status hint say `:q` or `<C-c>` closes it |
| The windows above shrink and may scroll | the per-window scroll already keeps the cursor visible. A PTY test checks the original cursor line stays on screen |
| Emacs profile | `q:` is a Vim key. The guard and the dock are profile-neutral, and the Emacs profile never opens a dock today |

## Rollback

- Slice 0 is additive (a kind, a constructor and an Effect), and it stays useful without the cmdwin.
- Slice 1 adds an attribute that no user path sets until slice 2. Reverting it alone is a local change to
  `Window`, `window_rects` and the guard.
- Slice 2 adds `q:` on the dock and deletes the overlay. Reverting it restores `cmdwin.rs` as it is today.
- Nothing persists a dock, so no format or migration is involved.
- Slices 3 and 4 revert alone.

## Reference Invariants

- **INV-DOC-VIEW:** the dock is a `Window` attribute; Document gains nothing.
- **INV-TXN / INV-UNDO:** cmdwin edits are ordinary transactions on an editable `Scratch` document (W15).
- **INV-BUFFER-KIND:** this RFC introduces its first enforced use (`Scratch`).
- **INV-NO-GLOBAL-STATE:** the dock and the guard are `Workspace`-owned.
- **INV-HANDLE:** the dock's View and Scratch Document are retired together on close. The return target is a
  `ViewId` that is validated before use.

## Failure modes & Recovery

- A malformed line gives the normal Ex error after the window closes (W6c).
- A refused switch reports E11 and changes nothing.
- A crash with the window open recovers the file buffers only. The Scratch buffer is not journaled, and its
  contents are already in history.

## Security impact

None new. The window runs only lines that the user confirms with `<CR>`, through the same path as a typed
line (RFC-0018 §Security).

## Performance impact

Opening seeds at most one ring's lines: 10,000, `history.rs` `DEFAULT_CAP`, the same as nvim's `'history'`
default. That is one buffer allocation per open. The guard is one branch per focus or buffer switch. No
hot-path change.

## Compatibility & Migration

No persistent format. The internal API grows (`Window::dock`, the guard and the Effect). User-visible: an
editable window replaces the list, and `<Esc>` no longer closes it.

## Observability

`:ls` shows `[Command Line]` as `%a` and the previous buffer as `#a` while the window is open (W13, W13b). The
status bar shows the `[Command Line]` name and ruler.

## Alternatives

The other Q1 options (A, B, C and D above). Keeping the overlay and adding line editing to it was RFC-0018's
alternative 5.

## Rejected approaches

- **A slot outside the window list (option C, this RFC's first draft):** it fails C7. Each of the 32
  index-keyed sites would need a redirect, and one that is missed acts on the wrong pane.
- **An overlay with its own line editor:** a second editor (C4); RFC-0018 already rejected it.
- **A plain list member:** measured to fail W1, W4 and W5.
- **The driven `:normal` executor for `<CR>`:** it feeds keys where nvim accepts a finished line. It also
  needs a re-entry guard for a line that opens `q:`, which the accept path does not.
- **An E11 denylist:** nvim is default-deny, and a denylist drifts as commands are added.

## Trade-offs

Layout and the window-list walkers gain one special case, a docked window that tiling skips. In return the flat
layout stays flat and focus addressing is unchanged. The dock attribute is general enough for a later
bottom-docked window.

## Re-evaluation conditions

- A layout tree lands: the dock may become a fixed-height leaf.
- Another bottom-docked window is proposed, such as a quickfix-style list or a `*Completions*` buffer
  (RFC-0032 R-E2). Then decide whether more than one dock may exist.
- A Vim grammar lands: slice 4's filetype divergence closes.
- RFC-0033's table lands without `EX_CMDWIN`: the temporary generated list stays until it is added.
- A language server times out a deferred `workspace/applyEdit`: apply the edits by `DocumentId` without a focus
  change, with a trace rule for documents that are not focused.

## Open questions

1. Should `'cmdwinheight'` be user-only, or also allowed in the workspace config? Proposed: the same scope as
   the other display options.
2. Resolved at re-review: the guard lives on `Workspace` as the generic rule "a docked window pins focus",
   with no cmdwin knowledge in core. The session maps the refusal to E11.

## D-record draft

```markdown
## D-075 — The command-line window is a bottom-docked member of the flat window list · open

- Context: #947; RFC-0018 slice 4 promises an editable `q:` on a Scratch buffer, but the equal-tile flat
  layout cannot place it. RFC-0034 measures nvim v0.12.6.
- Decision:
  - A `Window` may carry `dock: Bottom { rows }`. At most one dock exists, it is the last entry of `windows`,
    and `window_rects` leaves it out of tiling, so index-keyed focus is unchanged.
  - The cmdwin is a docked window over a Scratch buffer. The buffer is listed while open and wiped on close
    through a retirement Effect.
  - `<CR>` closes the window first, restoring focus to a `ViewId` return target and the saved alternate file.
    It then runs the line through the `:`/`/` prompt accept path, not the `:normal` driven executor.
  - E11 is an `EX_CMDWIN` allowlist plus a generic core rule, "a docked window pins focus". Every focus
    mover returns a `#[must_use]` Result, and the session maps the refusal to E11.
  - `apply_pending` (LSP edits) and disk reload wait until the dock closes; a pending goto is dropped.
  - Close paths count only tiled windows, so a tiled window always remains.
- Consequences:
  - RFC-0033's table carries `EX_CMDWIN`.
  - RFC-0032 slice 5 (`'cedit'`) opens this window.
  - The design doc's "Unlisted" and "driven executor" for `q:` are amended.
- Re-evaluate: a layout tree, or a second docked window.
```
