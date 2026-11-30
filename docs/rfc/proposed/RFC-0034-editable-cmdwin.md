---
doc: rfc
project: ruse
title: "RFC-0034: An editable command-line window in a bottom slot outside the flat window list"
summary: >
  `q:`, `q/` and `q?` open a read-only list overlay today. RFC-0018 slice 4 promises a real editable Scratch
  buffer, but it does not say where the window sits, and the flat window list cannot hold it. This RFC
  re-measures nvim v0.12.6 and checks what the arena already has. It proposes a cmdwin slot that the
  Workspace owns outside the flat list, with a wiped Scratch buffer that the ordinary Vim engine edits.
  `<CR>` runs the line through the prompt's accept path, and one gate gives E11. It reconciles RFC-0032's
  `'cedit'` slice with this window.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../accepted/RFC-0018-multi-buffer-arena.md
  - ../accepted/RFC-0032-cmdline-completion.md
  - ../../design/buffer-arena-and-global-state.md
  - ../../design/view-window-workspace.md
  - ../../design/input-engine.md
  - ../../../spec/PRD.yaml
  - ../../../spec/DECISIONS.md
---

# RFC-0034: An editable command-line window in a bottom slot outside the flat window list

- **Status:** proposed
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-30
- **Decision link:** D-075 (draft at [§ D-record draft](#d-record-draft); not yet in `spec/DECISIONS.md`)
- **Issues:** #947 (editable `q:`, `q/`, `q?`); RFC-0032 slice 5 (`'cedit'`)

<!-- Hard-to-reverse: this decides a second kind of window outside the layout list, the lifetime of a
     special buffer, and which commands the editor refuses while that window is open. -->

## Summary

`apps/tui/src/input/cmdwin.rs` is a read-only list overlay. RFC-0018 (D-057) and
`docs/design/buffer-arena-and-global-state.md` slice 4 promise "a `Scratch` buffer seeded with history" in its
place. They do not say which window shows that buffer. The layout is a flat list with one split direction and
equal tiles, and it cannot hold nvim's full-width bottom window of `'cmdwinheight'` rows. The slice 1 enums
it depends on (`BufferKind`, `Disposition`) are not built either. This RFC fixes the four open choices: where
the window lives, which buffer backs it, how `<CR>` runs a line, and where E11 is enforced. It also gives
slices of 1,500 lines or fewer. The recommendation is a single optional **cmdwin slot** on the `Workspace`,
outside `windows`. The slot holds a wiped `Scratch` buffer that the ordinary Vim engine edits. The frontend
lays it out by carving rows off the bottom of the text area. `<CR>` closes the slot and runs the line through
the accept path the `:`/`/` prompt already uses.

## Motivation / Problem

### 1. Premise check on `origin/main` (`86d49b9b`)

| Claim (issue #947, design doc) | Status on main | Evidence |
| --- | --- | --- |
| `cmdwin.rs` is a read-only list | **true** | `cmdwin.rs:1-13`; `feed_cmdline.rs:222-273` swallows every key except `j`/`k`/`<Up>`/`<Down>`/`G`/`<CR>`/`<Esc>`/`<C-c>` |
| The arena has a Scratch buffer kind | **false** | no `BufferKind`/`Disposition` type in `crates/`; INV-BUFFER-KIND is marked "NOT YET ENFORCED" (`docs/invariants/reference-invariants.md:77`); design-doc slice 1 says "The enums ... remain" |
| An unlisted buffer can be created | **false** | `Workspace::add_buffer` (`crates/core/src/workspace/buffers.rs:197`) always appends to `buffer_order`, so `:ls` lists it |
| A window can host the buffer at the bottom with its own height | **false** | `Workspace::split` sets ONE `SplitDir` for the whole flat list (`windows.rs:92`); `window_rects` (`apps/tui/src/ui/layout.rs:20`) tiles equal shares. A cmdwin added to the list re-tiles a `:vsplit` layout horizontally and gets `rows/n` rows, not `'cmdwinheight'` |
| Retirement is observable so DocumentId-keyed maps prune | **false** | design slice 1 lists "the retirement Effect" as remaining; a wiped Scratch buffer on every `q:` close needs it |
| `'cmdwinheight'`, `'cedit'` exist | **false** | names only in `input/nvim_options.rs:13,97`; census `nvim.opt.cmdwinheight`, `nvim.opt.cedit` open |
| RFC-0032 slice 5 (`'cedit'`) is built | **false** | no `cedit` reader in `apps/` |

So slice 4's prerequisite (slice 1) is unbuilt, and the window-hosting question is not answered anywhere. That
question touches the Window model (view-window-workspace.md keeps the layout flat; a layout tree is a non-goal
of RFC-0018). It is a boundary decision, so this RFC comes before any code.

The current overlay also diverges where it already works: `<Esc>` closes it (nvim: `<Esc>` in Normal mode
leaves the window open, row W9), and `<C-c>` closes it without running (nvim: it continues on the command line
with the line, row W7).

### 2. nvim v0.12.6 ground truth (measured)

`nvim --clean`, 80x24 tmux PTY, keys sent with `tmux send-keys`, screen captured. The captures are under the
author's scratch directory; the rows below are reproducible from the key strings given.

| # | Keys | Observed |
| --- | --- | --- |
| W1 | `:echo 1⏎ :echo 22⏎ q:` | A full-width window at the bottom, 7 rows (`winheight(0)`=7). The status line reads `[Command Line]` and the ruler reads `3,0-1`. The rows are `echo 1`, `echo 22` and an empty last line, each drawn after a `:` gutter column. The cursor is on the empty line, in Normal mode. The window above shrinks. |
| W2 | `q:` then `:echo [&bt,&ft,&bl,&bh,&swf]` | `nofile`, `vim`, `1` (listed), `wipe`, `0` (no swap). `bufname()` is `''` and the status shows `[Command Line]`. |
| W3 | `/foo⏎ ?bar⏎ q?` | The search ring with a `?` gutter. `getcmdwintype()` is `?` and `&ft` is `''` (`vim` only for `:`). `q/` is the same with `/`. |
| W4 | `:set cwh=3⏎ q:` | `winheight(0)`=3. |
| W5 | `:vsplit⏎ q:` | The two side-by-side windows stay; the cmdwin spans the full width below both. |
| W6 | `q:` `k$r3⏎` on `echo 22` | Runs `echo 23` in the previous window and closes the cmdwin. `histget(':',-1)` is `echo 23` and the `echo 22` entry stays. Reopening `q:` shows `echo 1`, `echo 22`, `echo 23` and an empty line: the edit is not kept, and the buffer is reseeded. |
| W6b | `q:` `iecho 42⏎` (Insert mode) | `<CR>` in Insert mode runs the line too (`42`). |
| W6c | `q:` `ibogus⏎` | The cmdwin closes, then `E492: Not an editor command: bogus`. |
| W6d | `ihello⎋ q/` `ill⏎` | The search runs in the previous window (col 3); `@/` and the newest `/` history entry are `ll`. |
| W7 | `:echo 1⏎ q: k <C-c>` | The cmdwin stays drawn. The command line shows `:echo 1` with the cursor at its end. `⏎` then runs it (`1`). |
| W7b | `:echo 5⏎ q: kA5 <C-c>` | The same from Insert mode, with the edited line (`:echo 55`). |
| W8 | `q: :q⏎`; `q: <C-w>c`; `q: :close⏎` | Each closes the cmdwin without running anything. `:q` itself enters the `:` history (`histget(':',-1)`=`q`). |
| W9 | `q: ⎋` | Nothing happens: still the cmdwin, in Normal mode. |
| W10 | `q:` then `:e foo`, `:new`, `:b1`, `:bd`, `:enew`, `:help`, `:tabnew`, `:wincmd w`, `<C-w>w` | Each gives `E11: Invalid in command-line window; <CR> executes, CTRL-C quits`, and the cmdwin stays. |
| W11 | `q:` then `:normal q:` | `E1292: Command-line window is already open`. |
| W12 | `:abc<C-f>` | Opens the cmdwin with `abc` as the last line, ruler `2,4`. That is Normal mode (`mode()`=`n`) with the cursor one past the end of the line. `X` then deletes `c`. `/foo<C-f>` opens the search window the same way. (RFC-0032 row E37 agrees.) |
| W13 | `q: :echo 1⏎ … :ls!` | `[Command Line]` is listed as `%a` while open. After `:q`, `:ls!` shows only buffer 1: the buffer is wiped. |
| W14 | `q:` `kyy :q⏎ p` | The yank reaches the unnamed register of the editor. Registers are shared. |
| W15 | `q:` `iecho 1⎋oecho 2⎋u` | Normal undo inside the window (`1 line less`). |
| W16 | `q:` `ise<Tab>` | A popup menu with `set`, `setfiletype`, `setglobal` and `setlocal`. The mode line reads `-- Command-line completion (^V^N^P) match 1 of 4`. `<C-x><C-v>` does the same. In a `q/` window `<Tab>` inserts a literal tab. |

Source reading, not measured: `open_cmdwin()` in nvim's `ex_getln.c` returns the cursor line to the
command-line code. The command-line code then accepts it as if it had been typed. This is why W6 adds the
line to history and why W6c shows the error after the window closes.

## Decision criteria (fixed before the options)

- **C1 parity:** each W row above is either matched or listed as a divergence under F-026.
- **C2 boundaries:** Input → `Command` → editor; all edits through transactions; Document does not know View
  (INV-DOC-VIEW); folds stay frontend-only.
- **C3 no layout rewrite:** the flat layout stays flat. A layout tree is a non-goal of RFC-0018 and would be
  its own RFC.
- **C4 one editor:** editing in the window is the Vim engine that edits every buffer. No second line editor.
- **C5 reversibility:** each slice can be reverted alone, and the overlay can come back until slice 1 removes it.
- **C6 size:** slices of 1,500 lines or fewer, tests included.

## Options and recommendation

### Q1. Where the window lives

| Option | C1 | C2 | C3 | C4 | Verdict |
| --- | --- | --- | --- | --- | --- |
| A. A member of `Workspace::windows` | fails W1/W4/W5: it re-tiles a vsplit and gets an equal share | ok | ok | ok | rejected |
| B. A layout tree with fixed-size leaves | ok | ok | **fails** | ok | rejected here (separate RFC if wanted) |
| C. **One optional cmdwin slot on `Workspace`, outside `windows`** | ok | ok | ok | ok | **recommended** |
| D. An `EditorState` owned by `InputEngine` (a nested editor) | W14 needs register lending outside the swap-trick | an input engine owning a document breaks "engines never mutate" | ok | partial | rejected |

Under C, the slot holds `{ view: ViewId, doc: DocumentId, kind: char, prev_focus: usize }`. While the slot is
set, `focused()` and the swap-trick resolve to its pair, so every existing key path edits the Scratch buffer.
`windows` and `focus` stay as they are. The frontend's `window_rects` lays out the flat list in
`text_rows - min(cwh, avail) - 1` rows and gives the slot the full width at the bottom, with its own status
line. Viewport math for the shrunken windows is the existing per-window scroll.

### Q2. Which buffer backs it

A `BufferKind::Scratch` buffer in the arena (design-doc slice 1, the `Scratch` variant only). It is seeded with
the ring's entries and an empty last line. It is wiped when the slot closes (W13), and it is exempt from `:w`,
the modified-buffer quit guard and the recovery journal. It is named `[Command Line]` for display.
`Disposition` follows nvim's measured value: listed while open (W2, W13). That differs from the design doc's
"Unlisted", and the doc is amended when this lands. Wiping it goes through the retirement path, so the
`DocumentId`-keyed frontend maps (highlighters, folds, line indexes) prune it.

### Q3. How `<CR>` runs the line

`<CR>` (Normal or Insert, W6/W6b) reads the cursor line, closes the slot (focus returns to `prev_focus`), and
returns it to the **prompt accept path** that `feed_cmdwin` uses today. That path pushes the line to the
matching ring and returns `Feed::ExecuteEx` or `submit_search`. This amends design-doc open question 3, which
said to use the `:normal`/`:g` driven executor. The line is a complete command line, not keys, and nvim
accepts it as typed (§2, source reading). The accept path already gives W6, W6c and W6d. E1292 (W11) is
checked where `q:` and `'cedit'` open the slot.

### Q4. Where E11 is enforced

One predicate, `Workspace::cmdwin_open()`, read by a single gate in the session. The gate sits at the window
and buffer verbs (`:e`, `:new`, `:split`, `:b*`, `:bd`, `:enew`, `:help`, `:tab*`, `:wincmd`, `<C-w>` except
`c`/`q`) before they run. `:q`, `:close` and `<C-w>c`/`<C-w>q` close the slot instead of the window or the
editor (W8). The command list comes from nvim's `EX_CMDWIN` flag in `ex_cmds.lua`, which RFC-0033's generated table
can carry once its slice 1a lands (RFC-0033 does not list that flag yet). Until then the gate uses a hand list that a test checks against that flag.

## Guide-level explanation

`q:` opens a window at the bottom of the screen, `'cmdwinheight'` rows tall, listing your `:` history with an
empty line last. Edit any line with the usual Vim keys and press `<CR>` to run it. `:q` closes the window and
runs nothing. `<C-c>` puts the line back on the command line so you can finish it there. `q/` and `q?` do
the same for searches. Commands that would leave the window, such as `:e`, `:b` or `<C-w>w`, give E11.

## Reference-level explanation

- **Core (`crates/core/src/workspace/`):** `BufferKind { Ordinary, Scratch }`. More variants come with their
  own consumers. Add `add_scratch_buffer(bytes, name)`, `open_cmdwin(kind, lines) -> Result<(), CmdwinError>`
  (E1292 when already open), `close_cmdwin() -> Option<DocumentId>` (the retired id),
  `cmdwin() -> Option<CmdwinInfo>`. `focused()`, `focused_doc_mut()` and the swap-trick go through the slot
  when it is set.
- **Frontend:** `InputEngine` keeps only the "cmdwin is open, kind K" flag that routes `<CR>` and `<C-c>`;
  every other key goes to the Vim engine unchanged. `window_rects` gains the slot rectangle. The kind glyph is
  a one-column gutter painted like the sign column. `'cmdwinheight'` (`editor.cmdwinheight`, default 7)
  joins `spec/config-schema.yaml`.
- **History:** the window never writes the ring; only the accept path does (W6). Ring size is unchanged.

## Slices

0. **Slice 0, core prerequisite (`feat/947-scratch-buffer`, ~450).** `BufferKind::Scratch`,
   `add_scratch_buffer`, wipe-on-close retirement that returns the retired id, and the `:w`/quit-guard/journal
   exemptions. Unit tests. No user-visible change. This is the `Scratch` part of design-doc slice 1.
1. **Slice 1, editable `q:`/`q/`/`q?` (`feat/947-cmdwin`, ~1,300).** The slot (Q1) and layout carve-off.
   Covers `'cmdwinheight'` (W4), the gutter and the `[Command Line]` status. Full Vim editing (W14, W15).
   `<CR>` from Normal and Insert through the accept path (W6-W6d). `:q`/`:close`/`<C-w>c` close (W8). `<Esc>`
   stays (W9). The E11 gate (W10) and E1292 (W11). Deletes the overlay (`cmdwin.rs` list,
   `cmdwin_rows`, the event-loop paint branch). Oracle fixtures in `tools/parity/fixtures/nvim/i947.jsonl` for
   W6/W6c/W6d buffer and history results; PTY tests for W1/W4/W5/W8/W9/W10 screens.
2. **Slice 2, `<C-c>` and `'cedit'` (~500).** `<C-c>` from Normal and Insert reopens the `:`/`/` prompt seeded
   with the cursor line, and the window stays drawn until the prompt ends (W7, W7b). RFC-0032 slice 5 lands
   here: the cedit key opens this window with the typed text as the last line and the cursor one past its end
   (W12). That needs the cursor allowed one past the end in Normal mode for this view, the way `'virtualedit'`
   `onemore` allows it. The census items `nvim.opt.cedit` and `nvim.opt.cmdwinheight` close here.
3. **Slice 3, completion and filetype (~600).** In a `:` window, Insert `<Tab>` and `<C-x><C-v>` complete the
   line through RFC-0032's Ex completer in the Insert popup (W16); a `/`/`?` window inserts a tab. `filetype`
   `vim` has no ruse grammar: until one exists, this is a recorded F-026 divergence (no highlighting in the
   window).

**Reconciling RFC-0032 slice 5.** RFC-0032 sends `'cedit'` to "the existing `q:` window", read-only until the
editable one lands (its § Re-evaluation conditions). If this RFC is accepted, slice 5 is built as slice 2
here, on the editable window. That avoids building cedit on the overlay and then moving it. If RFC-0032
slice 5 is built first, slice 2 here moves it from the overlay to the slot; it is the same work either way.

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| Every `focused()` caller now sees the cmdwin buffer while it is open (status line, LSP, disk watch, `%` register) | `Scratch` has no `Files` entry, so the path-keyed consumers (LSP, journal, disk watch) skip it as they skip `[No Name]`. A test opens `q:` with an LSP-attached file and asserts no `didChange` |
| A wiped buffer per `q:` leaks `DocumentId`-keyed frontend state | slice 0 returns the retired id; a debug assert flags a map key with no live buffer (design doc §Retirement) |
| Trace/replay sees cmdwin keys | keys are traced as keys, and the window is deterministic from the ring, so replay reproduces it. A replay test covers `q:` with an edit and `<CR>` |
| `<Esc>` no longer closes the window (user-visible change) | it is nvim's behavior (W9); the release note and the status hint say `:q` or `<C-c>` closes it |
| The windows above shrink and may scroll | the per-window scroll already keeps the cursor visible; a PTY test checks the original cursor line stays on screen |
| Emacs profile | `q:` is a Vim key; the Emacs profile does not open the slot. The gate is profile-neutral |

## Rollback

Slice 0 is additive (a new kind and constructor) and can stay even if later slices are reverted. Slice 1 is
one PR that adds the slot and deletes the overlay; reverting it restores `cmdwin.rs` as it is today. The slot is
one `Option` field on `Workspace`, and nothing persists it, so no format or migration is involved. Slices 2 and
3 revert alone.

## Reference Invariants

- **INV-DOC-VIEW:** the slot names a View and a Document; Document gains nothing.
- **INV-TXN / INV-UNDO:** cmdwin edits are ordinary transactions on an editable `Scratch` document (W15).
- **INV-BUFFER-KIND:** this RFC introduces its first enforced use (`Scratch`).
- **INV-NO-GLOBAL-STATE:** the slot is `Workspace`-owned, like the window list.
- **INV-HANDLE:** the slot's View and Document are retired together on close; nothing else may hold them.

## Failure modes & Recovery

A malformed line gives the normal Ex error after the window closes (W6c). A crash with the window open
recovers the file buffers only; the Scratch buffer is not journaled, and its contents are already in history.

## Security impact

None new. The window runs only lines that the user confirms with `<CR>`, through the same path as a typed
line (RFC-0018 §Security).

## Performance impact

Opening seeds at most one ring's lines (10,000, `history.rs` `DEFAULT_CAP`, as nvim's `'history'` default);
one buffer allocation per open. No hot-path change.

## Compatibility & Migration

No persistent format. Internal API grows (`Workspace` slot methods). User-visible: an editable window instead
of a list, and `<Esc>` no longer closes it.

## Observability

`:ls` shows `[Command Line]` while it is open (W13). The status line shows the `[Command Line]` name and ruler.

## Alternatives

Q1 options A, B and D above; keeping the overlay and adding line editing to it (RFC-0018 alternative 5).

## Rejected approaches

- **Overlay with its own line editor:** a second editor (C4); RFC-0018 already rejected it.
- **Flat-list member:** measured to fail W1, W4 and W5.
- **Driven `:normal` executor for `<CR>`:** feeds keys where nvim accepts a finished line; it needs a
  re-entry guard for a line that opens `q:`, which the accept path does not.

## Trade-offs

A second kind of window (the slot) is special-cased in layout and focus. In return the flat layout is left
alone, and the slot is the only place that knows about the cmdwin.

## Re-evaluation conditions

- A layout tree lands: the slot may become a fixed-height leaf.
- Another bottom-docked special window is proposed (a quickfix-style list, a `*Completions*` buffer,
  RFC-0032 R-E2): generalize the slot to "docked windows" then, not before.
- A Vim grammar lands: slice 3's filetype divergence closes.

## Open questions

1. Should `'cmdwinheight'` be user-only, or also allowed in the workspace config? Proposed: the same scope as
   other display options.
2. In slice 1, should the original window's cursor line be highlighted the way nvim keeps it? nvim does not
   highlight it beyond its normal drawing; proposed: no change.

## D-record draft

```markdown
## D-075 — The command-line window is a Workspace slot outside the flat window list · open

- Context: #947; RFC-0018 slice 4 promises an editable `q:` on a Scratch buffer but no window can host it
  (one split direction, equal tiles). RFC-0034 measures nvim v0.12.6.
- Decision: the Workspace owns one optional cmdwin slot (View + Scratch Document) outside `windows`. Focus and
  the swap-trick resolve to it while it is set. The frontend docks it full-width at the bottom,
  `'cmdwinheight'` rows tall. The buffer is listed while open and wiped on close. `<CR>` runs the cursor line
  through the `:`/`/` prompt accept path, not the `:normal` driven executor. One gate gives E11 for the window
  and buffer verbs.
- Consequences: the flat layout stays flat; RFC-0032 slice 5 (`'cedit'`) opens this window; the design doc's
  "Unlisted" and "driven executor" for `q:` are amended.
- Re-evaluate: a layout tree, or a second docked special window.
```
