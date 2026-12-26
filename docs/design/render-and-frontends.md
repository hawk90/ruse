---
doc: render-and-frontends
project: ruse
title: "ruse Render Model & Frontend Separation"
summary: >
  How ruse separates a reusable core engine from thin frontends, splits Command (mutation) from Query
  (read), and lowers a single semantic Render Tree (paint IR) to multiple backends (ANSI, Kitty, SIXEL,
  GUI, Web). Includes the compatibility-vs-enhanced render profile (pinned per client-view), the full
  transformation pipeline, and the thin-app/engine split.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../architecture/architecture.md
  - ../protocols/versioning-and-evolution.md
  - ../invariants/reference-invariants.md
  - ../parity/terminal.md
---

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->

# ruse Render Model & Frontend Separation

ruse is structured as **core → command/query → render IR → multiple frontends**: a Rust core owns
document/edit/render, and TUI/GUI/Web/remote frontends sit on top.

## 1. Core / Frontend Separation

The core owns Document, Transaction, Command, Query, Undo, Anchor, Workspace. Frontends (TUI, GUI, Web,
Remote Client) sit on top.

```
Editor Core                    Frontends
├─ Document                    ├─ TUI
├─ Transaction                 ├─ GUI
├─ Command                     ├─ Web
├─ Query                       └─ Remote Client
├─ Undo
├─ Anchor
└─ Workspace
```

**Governing principle:** *the TUI is not the editor — it is the first client of the core.* Holding this
lets GUI/Web attach later without rewriting the core. (Invariant: core has no knowledge of a specific
frontend — see [architecture.md](../architecture/architecture.md) §3.1; guards CORE-6/8/18/20.)

## 2. Command / Query Separation (CQRS, applied at boundaries)

The core splits **mutation (Command)** from **read (Query)**.

| Command (mutation) | Query (read) |
| --- | --- |
| `insert_text`, `delete_range`, `change_selection`, `open_document`, `split_view` | `get_visible_lines`, `get_cursor_position`, `get_diagnostics`, `get_render_snapshot`, `get_available_commands` |

Plugins never touch the document directly:

```
Plugin → CommandRequest → Validation → Transaction → State update
```

Queries return a **snapshot / DTO**, never a live mutable object — this raises stability (a stale/aliased
mutable handle can't corrupt core state).

> **Do not over-apply CQRS.** Turning every getter into a message adds complexity. Apply the strong form
> only at **mutation, remote, and plugin boundaries**; in-process reads can stay direct.
> (Guards CMD-14/15, PLUGIN-2/3; upholds INV-CMD-SEMANTIC, INV-PLUGIN-NO-CORE.)

## 3. Common Render IR (Semantic Render Tree)

ruse places a **common paint IR before any output backend**. Plugins and views produce semantic nodes;
backends lower them per capability.

```
Semantic View
    ↓
Render Tree (paint IR)        ← this is the stable, versioned contract
    ↓
Frontend Lowering
    ├─ ANSI Cell Grid
    ├─ Kitty Image
    ├─ SIXEL
    ├─ GUI GPU
    └─ Web Canvas
```

```rust
pub enum RenderNode {
    Text(TextNode),
    Image(ImageNode),
    Table(TableNode),
    Tree(TreeNode),
    Diff(DiffNode),
    Overlay(OverlayNode),
}
```

**Plugins emit `ImageNode`, never a Kitty escape sequence.** The TUI backend then lowers by capability:

```
Kitty            → real image
plain terminal   → Unicode preview
low-capability   → image-info placeholder
```

This is the same degradation ladder as the terminal parity doc ([parity/terminal.md](../parity/terminal.md)
TERM-GFX) and is a **core product differentiator**: features degrade in quality, never disappear
(INV-CAP-DEGRADE; guards TERMOUT-10/11, PLUGIN-8/9).

The Render Tree carries a `schemaVersion` and evolves additively — see
[protocols/versioning-and-evolution.md](../protocols/versioning-and-evolution.md).

## 4. Compatibility Path vs Enhanced Path (pinned per client-view)

Two renderer tiers, chosen once and held:

| Compatibility Renderer | Enhanced Renderer |
| --- | --- |
| ANSI, Unicode, 256 colors, legacy keyboard | true color, Kitty keyboard, synchronized output, inline images |

**Key rule:** rather than mixing features and getting an unstable screen, **pin a render profile per
client-view.** Once `terminal profile = compatible` is decided for a client-view, it uses the ANSI/Unicode
path stably even if a later capability probe result wobbles — the backend does **not** keep switching.

> **Multi-client (verification V-13):** the profile is pinned per **client-view**, not per session/document —
> so two clients of differing capability (e.g. Kitty + a plain terminal) attached to the same document each
> lower the *shared Render Tree* at their own tier. Multi-client attach itself is post-MVP and gated by
> **DECISIONS D-012**; per-client-view pinning is the mechanism that makes it coherent.

On unsupported elements or runtime failure, the document is pinned to the compatibility path. (Guards the
RENDER anti-pattern "flipping render backend mid-session"; upholds INV-CAP-DEGRADE.)

Selection logic: probe capabilities ([parity/terminal.md](../parity/terminal.md) TERM-PROBE) → decide tier
→ record in the capability ledger with a user override → **freeze for the client-view**. Re-evaluate only
on explicit events (resize to a new terminal, user override change, reconnect).

> **Suspend and resume (#988, slice 1):** `:sus[pend][!]`, `:st[op][!]`, Normal/Visual CTRL-Z (Vim, Native)
> and `C-z` / `C-x C-z` `suspend-frame` (Emacs) suspend to the shell as nvim v0.12.6's `tui_suspend` does:
> the terminal guard (`terminal/guard.rs`, `TermGuard::suspend`) pops every mode it pushed (focus reports,
> mouse, bracketed paste, Kitty keyboard flags, …), leaves the alternate screen and raw mode, and stops the
> process group with `kill(0, SIGTSTP)` (`signals::stop_process_group`); nothing is printed. Language servers lead
> their own process groups (#1923), so each live server group is sent `SIGTSTP` first and `SIGCONT` on resume:
> they still stop and continue with the editor. On SIGCONT (the
> shell's `fg`) it enters raw mode and the alternate screen again and pushes the same modes from the frozen
> ledger, which is **not** probed again; the event loop then repaints every cell at the terminal's current size
> and clears a non-error message, as nvim's redraw does. Without `!`, `'autowrite'` writes the changed buffers
> first (nvim's `autowrite_all`); CTRL-Z runs `:stop` after dropping an armed operator and count and ending
> Visual (`nv_suspend`); Emacs saves nothing. As in nvim, the files are not checked again on resume. A group
> the kernel does not let stop (an orphaned one, e.g. `exec ruse` as a session leader) returns at once and
> just redraws.
>
> **External SIGTSTP (#1793), a deliberate divergence from nvim:** a raw terminal never sends SIGTSTP, so it
> only comes from outside (`kill -TSTP`, a job-control tool). nvim v0.12.6 ignores it (its TUI stays running);
> Vim 9.1 suspends as for CTRL-Z, the terminal restored first, as `:stop!` (no `'autowrite'`). ruse follows
> Vim: `signals.rs` catches SIGTSTP with an async-signal-safe handler that sets a flag and wakes the loop
> (SIGWINCH), and the loop suspends through `TermGuard::suspend`. `signals::stop_process_group` puts SIGTSTP
> back to its default action for its `kill(0, SIGTSTP)` and handles it again once continued. A SIGTSTP
> ignored when ruse started stays ignored (Vim's `ignore_sigtstp`).
> The reason (recorded by #1907): a SIGTSTP from outside is a job-control request to stop, and the sender
> (a shell, a supervisor) waits for the process to stop; Vim and ordinary POSIX programs honour it, and
> handling it, rather than leaving the default action, is what restores the outer terminal first. In nvim
> v0.12.6 the server's handler (`os/signal.c`, `on_signal`) only runs `autowrite_all()` when
> `'autowriteall'` is set and the TUI process keeps running (checked: `kill -TSTP` on `nvim --clean` in tmux
> leaves it in state `S`, not `T`). The divergence is cheap to reverse (one handler), so it is recorded here
> and in [../parity/neovim.md](../parity/neovim.md) (NVIM-TERM), not as a `D-*` decision.
>
> **`'autowrite'` / `'autowriteall'` before a suspend (#1908), the rule:** a user-initiated suspend (`:sus`,
> `:st`, Normal/Visual CTRL-Z) without `!` writes every changed buffer that has a file, is not `'readonly'`,
> when `'write'` is on, if `'autowrite'` or `'autowriteall'` is set (`'autowriteall'` implies `'autowrite'`;
> nvim v0.12.6's `ex_stop` → `autowrite_all`, `abandon.rs` `Leaves::Shell`). `:sus!` / `:st!` write nothing.
> The write says `"a.txt" 1L, 7B written`, which the redraw on resume clears (nvim's `v:statusmsg` keeps it).
> A buffer without a file, a `'readonly'` one and `'nowrite'` are skipped without a message. A write that
> fails (a mode-444 file with `'noreadonly'`: E505; a deleted file in a read-only directory: E212) reports
> the error, keeps the buffer changed, and the suspend still happens: nothing is lost and nothing blocks.
> An external SIGTSTP writes nothing, whatever the options say: Vim 9.1's `sig_tstp` only sets `got_tstp`,
> and `RealWaitForChar` then calls `ex_stop` with `forceit = TRUE`, which skips `autowrite_all`
> (`os_unix.c`). nvim's server handler instead writes when `'autowriteall'` is set, without suspending; ruse
> keeps Vim's rule, because it suspends as Vim does.
> Measured (`nvim --clean` 0.12.6 in tmux, file content and `v:statusmsg` / `v:errmsg` after `fg`): `aw` or
> `awa` with `:suspend`, `:stop` or CTRL-Z wrote (`written`, `'modified'` off); `:suspend!`, `:stop!`, `:st!`
> and neither option wrote nothing; a file opened mode 444 (nvim sets `'readonly'`) was skipped silently;
> with `:set noro` it failed with E505 and suspended; a deleted file in a mode-555 directory failed with E212
> and suspended; `'nowrite'` wrote nothing. `kill -TSTP` to the TUI process wrote nothing under any option;
> to the server (`nvim --embed`) it wrote under `awa` only, and neither process stopped. Vim 9.1 under
> `kill -TSTP` with `aw` or `awa` wrote nothing. Not measured: the "written" message between the write and
> the terminal being restored (the alternate screen is left at once), and a suspend with several changed
> buffers whose writes fail partway (`ex_write_all` reports the last error, as `:wa` does).
> Known gap, not part of #1908: ruse does not set `'readonly'` when it opens a file it cannot write, as nvim
> does, so that autowrite reports E505 and suspends where nvim skips the buffer without a message.

> **Exit teardown order (#2421):** the session's end is one function, `teardown` in
> `apps/tui/src/app/session/event_loop.rs`, called whatever ended the loop (a quit: `:q`, `:qa`, `:wq`, `ZZ`,
> `:cq`, Emacs `C-x C-c`; a fatal signal; an I/O error). The exit kind is decided first, as the loop ends
> (`app::exit::Exit::decide`): normal, or by the fatal signal pending then. Deciding takes the exit lock, so
> the signal watchdog stands down for the whole teardown, and a signal that arrives later (a CTRL-C typed
> while the servers stop, the terminal cooked again) neither journals nor re-raises; `CTRL-\` is ignored from
> then on. A `:q!` stays a normal exit that writes no journal, and `:cq N` keeps its status. Then, in a fixed
> order rather than the drop order of `run`'s locals: (1) the terminal guard restores the terminal (modes
> popped, the alternate screen left, raw mode off); (2) a signal or an I/O error journals every modified
> buffer; (3) the language servers are stopped (`LspCoordinator::stop_servers`: `shutdown`, its grace, `exit`,
> the end of each group, up to a few seconds for a server that ignores `shutdown`, #1016); (4) the rest of the
> session drops, its terminals handing their children to the reaper that `cli::run` awaits. So no wait runs on
> a frozen editor screen. A panic restores the terminal in its hook before the unwind drops the session
> (#866); a suspend restores it before it stops (above); `:!` never leaves the alternate screen. Tested by
> order in one output stream, not by time (`apps/tui/tests/lsp/faults.rs`: a server marks the terminal
> when it reads `shutdown`, after `ESC [?1049l`; CTRL-C and `CTRL-\` typed while the stop is held on the
> server's reply, debug-only `RUSE_DEBUG_SHUTDOWN_GRACE_MS`, leave `:q!`'s status 0 and no journal). A
> server stopped inside the session (`:lsp stop`/`restart`/`disable`, `:untrust`) does not wait on the loop at
> all (RFC-0050, `docs/design/lsp.md`); a stop still in flight at the quit is finished after the restore.

## 5. The Transformation Pipeline (each stage dumpable)

The editor is a multi-stage transformation system; every intermediate result must be inspectable:

```
Input
  → Semantic Command        (:debug keymap / :debug command)
    → Transaction           (:debug transactions)
      → Document State       (:debug document — revision, ranges)
        → Semantic Render Tree   (:debug render-tree)
          → Terminal-specific Output  (:debug capabilities + lowering)
```

Benefit: when something looks wrong, you don't say "the terminal is weird" — you localize precisely:

```
Command:      OK
Transaction:  OK
Document rev: OK
Render Tree:  OK
Kitty lowering: placement is wrong   ← found it
```

Debug surfaces are **product features**, not ad-hoc logging — specified in
[stability-and-observability.md](stability-and-observability.md) §Debug-Surfaces.

## 6. Thin App + Reusable Engine

Keep apps thin so the TUI doesn't become a monolith; the engine is reusable.

```
ruse-core (crates/core)   ruse-tui (apps/tui)        GUI (future, F-018)
├─ document               ├─ terminal input          ├─ native window
├─ command                ├─ ANSI rendering          ├─ GPU rendering
├─ transaction, undo      ├─ clipboard               └─ OS integration
└─ registers, anchors     ├─ LSP, remote, persistence
                          └─ process bootstrap
```

`crates/core` is IO-free and reusable. `apps/tui` holds everything that does IO, so it is not thin today; a
second frontend is what would force more of it into a shared crate (D-039).

## 7. Structural Guardrails

- **No too-wide monorepo.** A root that mixes core, web studio, browser/IDE extensions, mobile, npm,
  samples, and generated outputs becomes unmanageable. ruse splits strictly early (`crates/ apps/
  extensions/ sdk/ tests/ docs/ tools/`) and keeps sample outputs / large corpora in a separate repo or
  Git LFS.
- **Too many backends early.** Follow the render sequencing under Build Order in [../README.md](../README.md).
- **Folder ≠ crate.** Two crates (D-039); `document/transaction/command/anchor` are modules inside `core`
  until a real boundary demands a split. (Guards CORE-11/12/13.)

## v0 — TUI viewport & vertical scroll (SHIPPED, not the deferred IR above)

> Sections 1–7 describe the **deferred** multi-frontend render-IR architecture (paused per RFC-0012 until a
> second frontend is actually started). This section is the **live v0**: the single `ruse` TUI binary
> renders a plain `Document` directly, with no IR. Folds (`apps/tui/src/ui/window/folds/mod.rs`) and virtual rows
> ([rich-rendering.md](rich-rendering.md)) adjust the row walk on top of this model.

**The frontend computes the viewport.** The core stays IO-free (INV-DOC-VIEW): it knows nothing of columns,
terminal size, or the scroll rule. The viewport is a single `top` offset (the first visible buffer line) stored
per View (`View.top`, so two Views of one buffer scroll independently) and recomputed each frame by the
frontend viewport pass from the cursor's row.

**Line layout (#615, #616).** `ui/line_layout.rs` lays out one buffer line as nvim v0.12.6's
`charsize_regular` does: every grapheme gets a size in virtual columns that includes what the screen inserts
for it (the `>` filler for a wide glyph that does not fit in a row's last cell, the `'showbreak'` /
`'breakindent'` head of each continuation row, the `'linebreak'` padding), so with `'wrap'` a cell's virtual
column is `row × width + col`. `'list'` / `'listchars'` decide what tabs, spaces, nbsp and the line end show.
A character nvim does not print shows transcribed, one cell per character, never raw (#1181): `^X` for a C0
control and `^?` for DEL (`<xx>` under `'display'` `uhex`), `<xx>` for a C1 control, `<xxxx>` for the format
and bidi-control characters nvim's `utf_printable` refuses. `Screen::put_styled` transcribes too, so no
control byte from a buffer, a file name or a message ever reaches the terminal. The Ex print commands (`:p`,
`:l`, `:nu`) and the command-line caret count those transcriptions' cells too (#1269), and `:print` writes a
byte that is not UTF-8 as the Latin-1 char of its value (`ÿ` for 0xFF), as nvim's `msg_prt_line` does. The window's gutter
(`'foldcolumn'` with nvim's `fill_foldcolumn` marks, `'signcolumn'` with the diagnostics' `E`/`W`/`I`/`H`,
then `'number'` / `'relativenumber'` / `'numberwidth'`) narrows the text area; `ui/window_view.rs` resolves a window's options
(window-local on its View, global-local over the session's globals) into a `WinView` per frame, which the
viewport pass, the painter and the key handlers share. The layout is unit-tested against 528 nvim screens.

**Scroll-to-cursor.** Before each draw, `viewport::update_topline` (nvim's `update_topline` without
'smoothscroll': `scroll_cursor_top` / `scroll_cursor_bot` / `scroll_cursor_halfway`) moves `top` so the cursor
line shows whole with `'scrolloff'` rows of context, counting wrapped rows and a closed fold as one row; a jump
further than about half a window centres the cursor line, and `'scrolljump'` is the least it scrolls. A cursor
line taller than the window shows from the row that keeps the cursor on screen (nvim's `curs_columns`
`w_skipcol`, kept on the View as `skipcol`). Without `'wrap'` the window
scrolls sideways (`View.leftcol`): nvim's `curs_columns` with `'sidescroll'` / `'sidescrolloff'`, plus
`zh` / `zl` / `zH` / `zL` / `zs` / `ze`. The screen-line motions `gj` / `gk` / `g0` / `g^` / `gm` / `g$` are
resolved by the frontend in these rows (nvim's `nv_screengo`) and handed to the engine as a `go`-style byte
target, so operators compose and the trace replays them.

**Scroll keys.** `scroll.rs` ports nvim's `move.c` scroll commands over the same rows: `CTRL-E` / `CTRL-Y`
(`scroll_redraw`, `scrollup`, `scrolldown`), `CTRL-D` / `CTRL-U` by the window's `'scroll'` and
`CTRL-F` / `CTRL-B` by a page less nvim's overlap (`pagescroll`, `scroll_with_sms`, `get_scroll_overlap`), with
the `'scrolloff'` correction (`cursor_correct`, `cursor_correct_sms`). As in nvim the page commands scroll by
rows with `'smoothscroll'` switched on and then put the top line back on a line boundary, so over wrapped
lines the view and the cursor move by different amounts. With `'smoothscroll'` the top line can start inside
a line (`skipcol`), marked `<<<`. A scroll that nvim marks `VALID_TOPLINE` is kept by the next frame until
the cursor or the text moves. Known gap: after a scroll that lands short of nvim's wanted column (the
`CTRL-U` screen column on a shorter line), a later `j` / `G` aims at the landing column, because the core has
no command that sets the wanted column alone.

**Rendering.** `render` paints each window's lines from `top` through the layout, the last line that does not
fit as `'display'` says (`lastline` `@@@`, `truncate`, or `@` rows), and places the terminal cursor on the
cursor's cell (a tab's last cell in Normal mode, as nvim). Rows after the last line show `'fillchars'` `eob`
(`~`); a closed fold's row is filled with `fold`; `vert` / `horiz` draw the split dividers. `'cursorline'`
(`'cursorlineopt'` `line` / `screenline` / `number`), `'cursorcolumn'` and `'colorcolumn'` are background
overlays at virtual columns, as nvim places them: on the row of a wrapped line that holds that column, and on
no row past the line's last. `'statuscolumn'` is not supported: its value is an expression language
(`%{...}` evaluates Vimscript), and running Vimscript is a non-goal; `:set stc=...` says
`option not supported`.

**The bottom rows (#1275, D-068, RFC-0027 §1).** `ui/layout.rs` `BottomLayout` splits the screen into the
windows, the bar and `'cmdheight'` message rows below it (global, default 1 as nvim, `E487` below 0,
`render.cmdheight`). At N ≥ 1 the bar has its own row, the windows get `rows − 1 − N` rows as nvim's do with
`'laststatus'` 2, and the command line opens on the first message row; its wildmenu popup and `c_CTRL-D`
listing sit just above that row, over the bar, as nvim's do. A message shows on the message rows when it
wraps to at most N rows, a last row that fills the width taking one more, empty row (nvim with
`'noshowcmd'`: 80 cells fit `ch=2`, not `ch=1`). A longer file message is cut at its start to N rows less
one cell (`'shortmess'` `t`); any other grows up over the bar and the windows, with a blank row above it and
the rows above that left in place, to the hit-enter prompt or `-- More --` on the last row. A height that
leaves the windows no row is clamped to `rows − 2` when set (nvim's `:set ch=30` reads 22) and again every
frame, so a smaller screen narrows only the layout. At 0 the bar is the last row and shares it with the
message, as described next; ruse's 0 is not nvim's (which asks for `<CR>` after every message).

**`'shortmess'` (#1677, D-068, RFC-0027 §2).** `app/shortmess.rs` holds the value (global, default
`ltToOCF` as nvim, `render.shortmess`) on `Files`, next to the file messages it words. Every nvim v0.12.6
flag is taken (`ACFIOSTWacfilmnoqrstwx`, the removed `f i n x` too) and `:set` treats it as a flag list (the
last of a flag given twice is kept); any other character is `E539: Illegal character <x>`. In effect:
`l` (`3L, 12B` for `3 lines, 12 bytes`), `m` (`[+]` for `[Modified]` in CTRL-G), `r` (`[RO]` for
`[readonly]` in CTRL-G and the edit message), `w` (`[w]`/`[a]` for `written`/`appended`), `a` (all four),
`W` (no verb after a write), `F` (no file info when a file is edited or a buffer entered: `:e`, `:e!`, `:b`,
`:bn`, `:e #`, CTRL-^ and the start file; without it the edit message is nvim's `"f.txt" [readonly][noeol][dos]
3L, 12B` / `"g.txt" [New]`, and entering a loaded buffer gives CTRL-G's file info), `t` (a too-long file
message is cut at its start; without it the message waits at the hit-enter prompt) and `I` (no startup line
`ruse — :q to quit`, ruse's stand-in for nvim's intro screen; a recovery note or a config notice is kept).
`:r file` follows `l`. The other flags have no effect: ruse gives none of their messages (no search-wrap
`W`, no search count, no `recording @a`, no completion messages).

**Long messages at `'cmdheight'` 0 (#1222).** The last row is both the status bar and the message area: the
message follows the mode, name and flags. A message that does not fit in the rest of that row is not cut. It is shown the way
nvim v0.12.6 shows a message longer than its command line (probed in a PTY at 80x24, `:help hit-enter`):
wrapped at any cell across the rows above, and `Press ENTER or type command to continue` on the last row
(`ui/message.rs`). `<CR>`, `<NL>`, `<Space>` and `CTRL-C` clear it and are used up; any other key clears it
and then runs as typed, `<Esc>` and `:` included. nvim's `wait_return` puts those keys back the same way. A
file message (`"name" 3L, 12B written`, `"name" [New]`) is cut at its start with `<` instead, as nvim's
default `'shortmess'` flag `t` does; when the bar's mode and name alone are wider than the screen, the file
message is cut to the whole row and the prefix is left out (#1235).

**Paging and history (#1235).** A message taller than the screen is paged from its top with nvim's
`-- More --` keys (`:help more-prompt`, probed at 80x24): `<CR>`/`<NL>`/`j`/`<Down>` one row,
`d` half a screen, `<Space>`/`f`/`<PageDown>`/`CTRL-F` a screen, `G` the end; `<BS>`/`k`/`<Up>`,
`u`, `b`/`<PageUp>`/`CTRL-B` and `g` back; `q`/`<Esc>`/`CTRL-C` end it, `:` ends it and opens the command
line, and any other key shows the key help after `-- More --`. The last page ends at the hit-enter prompt,
where `b`/`k`/`u`/`g`/`<Up>`/`<PageUp>` scroll back and `j`/`d`/`f`/`<Down>`/`<PageDown>` are ignored.
Every message is given with a kind where it is set (`app/messages.rs`: error, warning, info, echo); errors
fail the command, and all but echoes are kept in the history `:[count]mes[sages]` shows and
`:[count]mes[sages] clear` trims, sized by `'messagesopt'` `history:` (default 500). What nvim keeps and does
not keep is listed at the top of `app/messages.rs`. A command's line-count report (`3 fewer lines`, `3 lines
yanked`, `3 lines >ed 1 time`, `3 substitutions on 2 lines`) is given only when its count is more than
`'report'` (default 2), with nvim's wording; `app/report.rs` lists them (#1276).

**Output rows and the one pager (#1678, D-068, RFC-0027 §3–§4).** Every multi-row output goes through the
pager above; no listing opens a view-only overlay. `Status::output` gives a listing below the typed command
line, as nvim v0.12.6 does for `:ls` (one row per buffer in nvim's columns, `  1 %a   "f.txt"` and `line N`
at column 40), `:set`/`:set all`, `:g//p`, `:checkhealth` and `:inspect config`; the print commands (`:p`,
`:nu`, `:l`, `:#`, `:z`), `:set ts? sw?`, `:messages` and `[I` (the file name, then a row per match) start on
the command line's row instead, one row needing no prompt. `:!{cmd}` and `:w !{cmd}` show the typed line,
a row per output line (a trailing newline leaves a blank row, no output is one blank row) and
`shell returned N` on its own row, from their end, not paged on the way out; the hit-enter prompt scrolls
back into them. Output is capped at 10 000 rows with a `(N more lines)` row. The typed row counts toward the
`'cmdheight'` rows (`:ls` with one buffer fits `ch=2`). A command line that ran and gave no message stays on
the message row (`:set ts=4`, `/def`), at N ≥ 1 only; one closed with `<Esc>` leaves it empty. `g<` shows
the last output again from its end, once: the rows of the last message, the typed command line first when
one gave it; after `q` at `-- More --` only the rows that were on the screen; a one-row message shows
nothing. `'more'` (default on, `render.more`): off, there is no `-- More --`, the last page shows above a
hit-enter prompt that does not scroll back, and output is not kept for `g<`. The interactive pickers
(`:reg`, `:marks`, `:jumps`, `:changes`, `:dig`, `:diagnostics`) stay, as D-068 decided. Differences from
nvim:
- At `'cmdheight'` 0 the message shares the row with the bar, so a message that would fit nvim's row, but
  not the space left after a long file name, also asks for `<CR>`.
- `'messagesopt'` `wait:{n}` without `hit-enter` (RFC-0027 §5, slice 4) shows output that would ask for
  `<CR>` with no prompt, on the prompt's row too, and clears it after `n` ms, as nvim's does; nvim blocks
  for those `n` ms, ruse takes keys meanwhile. `progress:` is checked and has no effect (ruse gives no
  progress messages).
- `g<` keeps nvim's rules for what it shows, not its message scrollback: nvim sometimes shows a tall output
  again on a second `g<` and adds a typed line run after it; ruse shows the last output once. A hidden
  buffer's `:ls` line is where its cursor was left; for a buffer shown in another window nvim gives the line
  the window last left it at (often 0), ruse the cursor line of a view kept for it.
- Without `'shortmess'` `F`, an edit message too long for the row is cut at its start with `<` (`t`), where
  nvim cuts it in the middle with `...` (`T`).
- There is no undo/redo report (`1 more line; before #2  0 seconds ago`), nor the `3 lines changed` /
  `indented` / `filtered` reports of `g~`, `=` and `!`. A Visual put over a charwise selection reports the
  net line change, where nvim counts the lines the put itself added.
- The pickers above stay interactive where nvim prints a list (`:reg` in nvim: the typed line, `Type Name
  Content`, a row per register).

## Reference Invariants (this doc)

- **INV-RENDER-IR** — All output is produced by lowering a single semantic Render Tree; no view or plugin
  emits backend-specific bytes (escape sequences, GPU calls) directly. (Guards TERMOUT-10, PLUGIN-8/9.)
- **INV-RENDER-PROFILE** — A render profile (compatibility | enhanced) is pinned per client-view and not
  switched mid-session on probe noise. (Guards RENDER anti-patterns; upholds INV-CAP-DEGRADE.)
- **INV-QUERY-SNAPSHOT** — Queries return immutable snapshots/DTOs, never live mutable core objects.
  (Guards CMD-14/15.)
- Reaffirms **INV-DOC-VIEW** (core knows no frontend) and **INV-CAP-DEGRADE** (features degrade, not vanish).

## Alternatives / Rejected Ideas / Trade-offs

- **Rejected: frontends talk to the document model directly.** Fast initially; couples every frontend to
  core internals and blocks GUI/Web/remote. → command/query boundary + render IR.
- **Rejected: each view/plugin emits its own terminal escapes.** Produces unstable screens and blocks
  capability degradation. → single Render Tree + backend lowering.
- **Rejected: dynamically pick the best renderer per element.** Visual instability; hard to reason about. →
  pin one profile per client-view.
- **Trade-off:** an IR + lowering layer adds indirection and a schema to version. Accepted: it is the
  substrate for multi-frontend parity, capability degradation, and per-stage debuggability — the point of
  the architecture.
- **Trade-off:** CQRS at boundaries adds message types. Accepted only at mutation/remote/plugin edges;
  in-process reads stay direct to avoid over-design.
