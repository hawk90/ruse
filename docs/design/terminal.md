---
doc: terminal
project: ruse
title: "Terminal buffer (F-011) — design"
summary: >
  Design of the terminal buffer (F-011, CAP-TERMINAL): the PTY (DEP-PTY) and VT parser (DEP-TERM-PARSER)
  layers, and the landed and planned slices.
audience: [maintainers, contributors, llm-agents]
status: draft
---

# Terminal buffer (F-011) — design

Status: **slices 1–2 landed** (unix VT grid), **2b partly** (scroll regions, insert/delete, Terminal-Normal
over the scrollback; mouse reporting is still to come). Slices 3/4 planned. Owner capability: `CAP-TERMINAL`,
dependencies `DEP-PTY` (libc/forkpty) + `DEP-TERM-PARSER` (the `vte` crate). Spec: `spec/PRD.yaml` F-011.

## Why

`ruse` needs a shell inside the editor. The hard part is not spawning a process — it is that a PTY child
emits output **with no keypress**, while the editor's event loop historically blocked on `event::read()` and
rendered once per key. F-011 is therefore architecture-defining: it introduces the first asynchronous input
source and the loop multiplexing that renders it. The feature is intentionally sliced so each PR is shippable.

## The async seam (slice 1)

```
 forkpty (libc)        reader / writer threads             session (main loop)
 ┌──────────┐ master fd ┌──────────────────────┐ Vec<u8>   ┌──────────────────────────────┐
 │ 'shell'  │────out───▶│ poll+read → SyncSend │─bounded──▶│ terminals: DocumentId →      │
 │ (child)  │           │  (64 chunks ≤ 4 KiB) │ channel   │   Terminal (drain, budgeted  │
 │          │◀───in─────│ poll+write ← queue   │◀──────────│   → ChunkParser → vte → Grid)│
 └──────────┘           │  (64 KiB bound)      │ keys,     │   grid replies → queue       │
                        └──────────────────────┘ replies   └──────────────────────────────┘
```

- **PTY** (`apps/tui/src/platform/pty/mod.rs`, unix-only): `UnixPty::spawn(argv)` uses `libc::forkpty` — the argv `CString`s are
  built in the parent so nothing between fork and exec allocates (async-signal-safety; the editor may already
  be multi-threaded). Before `execve` the child puts every signal back to its default action and empties
  its signal mask (#1796), as libuv does for an nvim job: an ignored signal and the mask survive exec, and
  the Rust runtime ignores SIGPIPE, so `yes | head` would otherwise never kill its producer. The shell-outs,
  the filters, the clipboard tools, language servers and the remote agent spawn through
  `std::process::Command`, which resets only SIGPIPE and the mask, so a signal ignored when ruse started
  (`nohup`) would still reach them; a `pre_exec` hook makes the same async-signal-safe reset there (#1819).
  The shell-outs and the filters also start in a new session (`ChildClass::Shell`, `setsid`,
  #1837), so they have no controlling terminal: a read of `/dev/tty` fails at once instead of stopping on
  `SIGTTIN`, as nvim's `:!` does, and the shell leads the process group a CTRL-C cancel signals.
  Both paths share `apps/tui/src/platform/child/signals.rs`; the PTY fork itself is `child::pty::spawn`, and every
  other child starts through `child::Spec::spawn` (INV-CHILD, #2471).
  A dedicated reader thread reads the master in chunks of at most `pty::READ_CHUNK` (4 KiB) and sends
  them over a bounded `sync_channel` of `pty::CHANNEL_CHUNKS` (64) chunks, so a flooding child queues at
  most 256 KiB ahead of the editor (#770, #1759); on a full channel the reader waits (re-checking every
  10 ms whether to stop), the kernel's PTY buffer fills, and the child blocks in `write`. The channel
  disconnects on EOF (child exit). `Drop` closes the outgoing queue and the wake pipe, which wakes the
  reader's and the writer's `poll` even while another process still holds the slave open, joins both
  threads, closes the master, hangs up the child's process group (`SIGHUP`), and hands it to one
  process-wide reaper thread (`apps/tui/src/platform/child/reap.rs`, shared with the shell-outs and
  the clipboard tools, #1774), so closing a terminal (`:bd!`) never waits on the child (#1775). As in nvim (`proc_stop`, `children_kill_cb`, `KILL_TIMEOUT_MS`), the reaper sends `SIGTERM` to a child still there after 2 s and `SIGKILL` after 2 s more (#1788), reaps it (`waitpid`), and gives up after 2 s
  more (an unkillable zombie leaks rather than holding the reaper). At exit the editor waits for the reaper
  (`pty::finish_reaping`) so no child outlives it.
  **This exit wait is a deliberate divergence from nvim (#1788, recorded by #1907).** nvim v0.12.6 does not
  signal or wait for a PTY job at exit: `proc_teardown` (`event/proc.c`) only closes its handles, so the
  child gets the kernel's hangup and nothing more. Measured with `nvim --clean --headless`: a `jobstart`
  PTY child running `trap '' HUP TERM` is still alive after `:qa!`, which returns at once (a non-PTY job,
  by contrast, gets `SIGTERM` and nvim waits up to 2 s before `SIGKILL`). ruse ends PTY children at exit,
  but with nvim's own bound for a non-PTY job (#1910): `finish_reaping` first tells the reaper
  (`reap::hurry_background`) to cut every `SIGHUP` grace still running to at most 100 ms
  (`pty::EXIT_HANGUP_GRACE`), so a child still there gets `SIGTERM` almost at once, then `SIGKILL` 2 s
  later. A child that ignores `SIGHUP` and `SIGTERM` holds the quit for about 2 s (4 s at most, for one that
  `SIGKILL` cannot end); before #1910 it was about 4 s (6 s at most). The 100 ms only lets a
  child already hung up act on it, so one that exits on `SIGHUP`, as shells do, is reaped without ever
  seeing `SIGTERM` and costs no wait. Closing a terminal before exit (`:bd!`) keeps the full schedule above.
  The reason for killing at all: such a child keeps running with no
  terminal and no owner (a dev server holding its port, a watcher writing files), and the user who quit has
  no buffer left to find or stop it. Like
  #1793, this is cheap to reverse (one call in `app/cli.rs`), so it is recorded here and in
  [../parity/neovim.md](../parity/neovim.md) (NVIM-TERM), not as a `D-*` decision.
  A failure after `forkpty` (the master clone, the reader
  thread spawn) drops the half-built PTY, so the child is still hung up and reaped (#1754).
  Writes never block the event loop (#1805): `Pty::write` appends to a bounded outgoing queue
  (`pty::WRITE_QUEUE`, 64 KiB; a write into an empty queue is taken whatever its size, so one large paste
  still goes through) and a writer thread drains it into the non-blocking master whenever `poll` reports it
  writable. A write that would overflow the queue fails with `WouldBlock`, all or nothing: a child that stops
  reading (a stopped job, a program that floods queries and ignores the replies) fills the queue instead of
  freezing the editor. `Terminal::send` (keys, pastes) then drops the bytes and the loop shows `terminal
  input dropped: the program is not reading it`; `Terminal::reply` (the grid's answers to the child's
  queries, #1780) drops them silently. nvim queues without a bound (libuv), so it shows no such notice.
  `Drop` closes the queue and wakes the writer with the reader.
  `Pty` is a trait so a future Windows ConPTY impl (slice 3) slots in without touching the session.
- **Child environment** (`apps/tui/src/platform/child/env/mod.rs`, `ChildClass::Terminal`; #1804, #1934): the child
  talks to the grid, not to the terminal ruse runs in, so it does not inherit the outer `TERM` (`tmux-256color`, `xterm-kitty`, ...). As
  nvim 0.12.6 does for `:terminal` (`create_environment`, `eval/funcs.c`), it gets `TERM=xterm-256color`:
  the grid implements that entry's cursor, erase, insert/delete, scroll-region, alt-screen and 256-color
  SGR sequences, and the key encoder sends its keys. It gets `COLORTERM=truecolor` because the grid keeps
  24-bit SGR colors and the renderer always paints them (nvim sets it when `'termguicolors'` is on). It
  gets `RUSE_PID=<the editor's pid>` as the nested-instance marker. `RUSE` is reserved for a server
  address (#1907): nvim's `NVIM` holds `v:servername`, a socket path (checked on v0.12.6: a `jobstart` child
  sees `$NVIM` equal to `v:servername`), and what reads it connects to it (nvr; `--remote-ui` refuses to
  attach a `:terminal` child to its parent; the log names a child `c/<parent>`). Putting a pid in `RUSE`
  now would make every such consumer of a future ruse server parse two kinds of value, so ruse has no
  `RUSE` until it has a server, and the child does not inherit one either (it would name another
  instance). Migration from v0.2.7/v0.2.8, which set `RUSE=<pid>`: a script that tests `$RUSE` for nesting
  tests `$RUSE_PID`.
  `COLUMNS`, `LINES`, `TERMCAP` and `COLORFGBG` describe the outer terminal and are dropped, as nvim drops
  them; every other variable is inherited. The same builder gives every other child (`:!` and the filters,
  the clipboard tools, the remote transport, language servers) the editor's environment unchanged; which
  variables a language server should receive is still open (#1934). The one part of `xterm-256color` the
  grid does not implement yet is mouse reporting (`kmous`); `indn`/`rin`, `smir`/`rmir`, `rep`, `flash` and
  `dim`/`blink`/`invis` are covered (#1844, below). The environment, `KEY=VALUE` strings
  (`apps/tui/src/platform/pty/execve.rs`) and the `PATH` candidates for `argv[0]` are built before the fork; the child tries `execve` on each candidate in turn, as `execvp`
  would.
- **Terminal state** (`apps/tui/src/vterm/buffer/mod.rs`): a session-side `Terminal` owns the PTY, the receiver,
  a `ChunkParser` and a VT `Grid` with a **bounded** scrollback. `feed_slice()` feeds one 256-byte slice of
  pending output through the `ChunkParser` (which drives `vte`, which drives the grid; a partly fed chunk is
  kept for the next slice), then writes the grid's queued replies to the child (#770, #1759, #1780). A
  slice ends early, before its next escape sequence, once its sequences wrote 64 Ki cells (`SLICE_CELLS`,
  #2205): a scroll writes a row of blanks, but one 4-byte `CSI 2 J` writes the whole screen, so 256 bytes of
  erases, IL/DL, SU/SD, DECALN or RIS cost 13-42 times a scroll slice on a 100×400 grid. The grid counts
  the cells its bulk operations write (DECALN's and REP's text cells 16 each); where a slice ends changes no
  cell (the slicing property). A slice overshoots by at most one sequence, a screen of cells (a floor that
  grows with the grid), except ED 3, which frees the whole scrollback at once: counted, so the rest of its
  slice ends, but bounded by `'scrollback'` (#2345). The
  scheduler calls it within its shared per-pass budget (below); under the `RUSE_SCHED=tick` kill-switch,
  `drain()` feeds slices within the old per-terminal `DRAIN_BUDGET` (64 KiB or 8 ms a tick) instead.
  The `[Process exited N]` notice (nvim's text, #1818: `N` is the exit code, or 128 plus the signal that
  killed the child) is drawn once the output backlog has drained and the child has exited. It is not grid
  text (#1834): as nvim 0.12.7 sets it, an overlay extmark, the grid keeps it (`Grid::exit_notice`) with the
  line below the cursor's (the last line when the cursor is on the bottom row), and the renderer paints it
  over that line in Terminal mode and in Terminal-Normal, so it never enters the scrollback, the
  Terminal-Normal text or a yank, and the cursor stays put. `is_running()` (asked by
  `confirm-kill-processes`) reports the child itself: `UnixPty::has_exited` checks it with `waitid(WNOWAIT)`
  and leaves the zombie for the reaper, so an exited child with output still queued no longer counts as
  running (#1738).
  As nvim's default `TermClose` handler does (v0.12.6), a terminal started without a command closes when
  its shell exits 0 and its argv (with `argv[0]` looked up on `PATH`, as nvim records it) still reads as
  `'shell'`: `Session::close_exited_terminals`, at the start of each frame, closes every window showing it
  but the last (`Workspace::close_windows_showing`), which shows the alternate buffer, else the next one,
  else a new empty one, and removes the buffer. A non-zero exit or a terminal started with `{cmd}` keeps
  the buffer and its notice (#1818). nvim draws the notice as overlay virtual text (an extmark); ruse
  writes it into the grid after the last output.
- **Loop multiplex** (`apps/tui/src/sched/mod.rs`, D-079, RFC-0038 slice 1; the event loop in
  `apps/tui/src/app/session/event_loop.rs`, the poll timeout in `session/frame.rs`): each terminal's PTY
  reader and writer are scheduler lanes owned by its buffer. On Unix the reader, after it queues a chunk,
  wakes the loop (a shared flag, then a self-sent `SIGWINCH` that crossterm reports as a resize, at most
  one per pass), so the loop blocks in `event::read()` while nothing arrives and no timer is due: an idle
  terminal costs no passes. Each pass, before the paint, the scheduler feeds the terminals' output slice by
  slice within one 8 ms budget shared by all of them, round-robin from a start that rotates each pass; when
  the budget stops it with output still queued, the next poll uses a zero timeout, so the loop feeds again
  at once while each pass still reads a ready key first (#770, #1740). Under a flood a key does not wait
  for a whole budget (#2237, RFC-0038 § Amendments): ready input ends the ingest after at least one step
  (checked at most every 250 µs), and the pass after a typed key ingests one step, so the key paints after
  about two frames plus two steps (the prototype measured a p99 of 2.5-10 ms); neither applies during a macro
  replay. The reader also wakes the loop when
  the child exits: after EOF it waits for the exit status, so `[Process exited N]` and the close on exit
  (#1818) need no tick; a child that exits while another process still holds the PTY open is noticed
  within 250 ms (the reader's exit watch). Wiping the buffer trips the lanes' cancel token; closing a
  window does not end the job (nvim). `RUSE_SCHED=tick` (one release) restores the 33 ms tick and the
  per-terminal budget. A language server's reader is a lane in the same pass and budget (RFC-0038 slice
  2), so it no longer polls on Unix either.

## VT grid model (slice 2)

Terminal output lands in a **VT screen grid** (`apps/tui/src/vterm/grid/mod.rs`): a `rows × cols` matrix of styled cells with a cursor, implementing
`vte::Perform`; `Terminal::drain` feeds raw PTY bytes to it through `ChunkParser` (`term_grid/chunk.rs`, #1765),
which never ends a `vte` call inside a UTF-8 sequence (vte 0.15 loses bytes there), marks a lone 0x80..0x9F
byte so the grid prints U+FFFD for it (#1750), and bounds an OSC (below), so a stream split anywhere gives
the grid what one feed gives. Coverage: printable +
wrap + CR/LF/BS/TAB; cursor `CUP`/`CUU`/`CUD`/`CUF`/`CUB`/`CNL`/`CPL`/`CHA`/`VPA` + save/restore (`DECSC`/`SCOSC` save the position, the pen,
DECOM and the charsets, as VT510 and xterm list them; `DECRC`/`SCORC` with nothing saved home the cursor and
reset those, #1803; `CUU`/`CUD` stop at a scroll margin the cursor
starts at or inside of, as VT510 and xterm do; libvterm does so only under DECOM; `CNL`/`CPL` are
`CUD`/`CUU` then column 0, #1821); `SGR` (16 + bright
colors, truecolor, bold/dim/italic/underline/blink/reverse/conceal; `22` ends bold and dim, as in
libvterm); erase `ED`/`EL`; **alt-screen** (`?1049h/l` — stash/restore
the main screen) so vim/htop don't corrupt it; `IND`/`NEL`/`RI` scrolling (each, like LF, cancels a pending
wrap); `?7` DECAWM (reset, a printable at the right margin overwrites the last column; a wrap already armed
and a wide glyph that does not fit still wrap, as in libvterm; a combining mark joins the cell last written
while the cursor still sits on it, #1822); a combining mark joins the last glyph only while the cursor is on
that glyph's row between its first column and the column just past it, and otherwise prints as a lone glyph
one column wide at the cursor, which the painter draws on a space (libvterm, #1830); a glyph is a grapheme
cluster, as nvim v0.13.0's vterm places it (`utf_iscomposing`, `utf_ClusterInfo_len`): a char that continues the
last glyph's cluster (a flag's second regional indicator, a char after a zero-width joiner, a variation
selector) joins it under the same cursor rule, and the glyph is as wide as the core's one width model
(`ruse_core::cells`, INV-WIDTH, #2503) says, the model the screen paints it with: `🏳`, a lone `🇰`, `🇰🇷` and `❤️`
two columns, `1️⃣` one; a glyph a VS16 widens is written again two wide, on the next row when the right margin
leaves it one column (every cell write goes through the grid's one put, which measures the glyph from its
text and keeps a wide glyph's halves a pair, INV-CELL, #2478, #2609); `?25` cursor visibility; settable tab
stops (`HTS`, `TBC` 0/3, `CHT`, `CBT`; every 8 columns after `RIS`; a resize keeps the stops on kept columns
and gives new columns the default stops, as libvterm does); `DECALN` (`ESC # 8`: fill with `E`, reset the
scroll region, home the cursor, as DEC and xterm do). Any other `ESC` with intermediates (DEC line size, S7C1T/
S8C1T, G2/G3 designators, `ESC % G`) is ignored, never run as the plain final byte (#1792); `DECOM` (`?6`:
addressing relative to the scroll region); the DEC special graphics charset (#1802, `term_grid/charset.rs`):
`ESC ( 0` / `ESC ) 0` designate it into G0 / G1 (any other final designates ASCII), SO / SI select G1 / G0,
and 0x60..0x7E print as libvterm maps them (`q` → `─`, `x` → `│`, ...). Each screen keeps its own charsets:
the alternate screen starts with the main screen's, and leaving it restores the main screen's, as xterm's
`?1049` does (libvterm keeps one set for both). Rows the main screen scrolls off its top (by LF, IND or SU, with
no scroll region or one that starts at row 0, so a status line kept below the region does not stop it, as
in libvterm, #1851) accumulate in a bounded scrollback (`ED 3` clears it), readable oldest first through
`Grid::scrollback` / `scrollback_row` (Terminal-Normal reads it, below); a row keeps the width it scrolled off
with. Its bound is `'scrollback'` (#1847, `Grid::set_scrollback_max`, 1..=1000000); `Grid::dropped_rows`
counts the rows that left its top (a full scrollback, a lower bound, `CSI 3 J`). The grid
acts on no OSC but answers OSC 10/11 queries (below); `ChunkParser` (`term_grid/chunk.rs`) hands vte at most 1 MiB of one OSC body (tmux's bound) and drops the rest up to the
terminator, so a child that opens an OSC and never ends it cannot grow ruse's memory (#1779).

**Answers to the child's queries (#1780, `term_grid/reply.rs`).** The grid answers from its own state and a
fixed ruse identity, never by forwarding the outer terminal's answers: DA1 `CSI ? 61 ; 22 c` (VT100 class,
ANSI colour; libvterm adds 52, which the grid does not act on), DA2 `CSI > 0 ; V ; 0 c` (V = ruse's version as
`major*10000 + minor*100 + patch`), DSR 5 `CSI 0 n`, CPR `CSI row ; col R` (relative to the scroll region under
DECOM, as VT510 and xterm report it; libvterm reports the absolute row), DECRQM for the DEC modes the grid
tracks (`?1`, `?5`, `?6`, `?7`, `?25`, `?47`/`?1047`/`?1049`, `?2004`; any other DEC mode answers 0, "not
recognized") and for ANSI mode 4, IRM (any other ANSI mode answers 0; xterm answers ANSI DECRQM this way,
libvterm not at all), and OSC 10/11 `?` with the default colours ruse's UI assumes (nvim's dark `Normal`,
`rgb:e0e0/e2e2/eaea` on `rgb:1414/1616/1b1b`), ended with the query's own BEL or ST. An OSC cut at the cap is
never answered. Not answered: DA3, XTGETTCAP (the grid keeps no terminfo to answer from), XTVERSION,
DECRQSS and the kitty keyboard query (the grid speaks no kitty key protocol). The answers wait in a queue
bounded at 4 KiB (a reply that does not fit is dropped whole); `Terminal::drain` writes it to the PTY after
each drain tick.

**Conformance evidence.** `apps/tui/tests/vterm/conformance.rs` holds per-control fixtures and the
chunk-split properties; `term_grid_replies.rs` the query answers. `term_grid_vttest.rs` replays a recorded
vttest 2.7 (20251205) run of menu 1 (cursor movements) and menu 2 (screen features) at 24x80 and compares every
screen's text with what nvim `:terminal` (libvterm) shows for the same bytes (#1752).
`python3 tools/parity/vttest_record.py` records and regenerates the fixture. Every screen of menus 1 and 2 matches
but one, listed in the test's `KNOWN_DIVERGENT` with its cause: in 2.15 libvterm's DECSC does not save the
charsets, and the grid restores them as the VT100 and xterm do. A screen the grid gets wrong is listed there
the same way, and must keep differing until fixed.

**The rest of `xterm-256color` (#1844),** checked against libvterm (nvim 0.12.6 `:terminal`) by the
conformance fixtures:

- **SU / SD** (`CSI n S` / `CSI n T`, terminfo `indn`/`rin`) scroll the scroll region by `n` (0 counts as 1)
  whatever the cursor row, and keep the cursor and a pending wrap. SU on the main screen, with a region
  that starts at row 0, sends the rows to the scrollback, as a LF at the bottom margin does. Five parameters (xterm's mouse highlight tracking)
  scroll by the first, as libvterm does.
- **IRM** (`CSI 4 h` / `CSI 4 l`, `smir`/`rmir`): a printable first shifts the rest of the line right by
  its width (cells past the margin are lost, a wide glyph cut there is blanked whole); a combining mark
  inserts nothing. RIS resets it. Two differences from libvterm, both following xterm: a wide glyph makes
  room for two columns (libvterm makes room for one and overwrites the next cell), and SM / RM apply every
  mode they list (libvterm reads only the first). DECSTR resets it (below).
- **REP** (`CSI n b`, `rep`; `term_grid/rep.rs`) writes the last printed glyph `n` more times with the
  current pen: the glyph is the last one printed whatever came between (CR, moves, controls), with its
  combining marks and as the charset mapped it. The copies overwrite even under IRM and stop at the right
  margin, arming the pending wrap there, as libvterm does. `n` counts glyphs, as ECMA-48 and xterm do
  (libvterm counts columns); REP before anything was printed does nothing (libvterm loops forever, which
  hangs nvim 0.12.6).
- **DECSTR** (`CSI ! p`, soft reset, #1850; sent by `tput init` / `reset`) resets IRM, DECOM, DECAWM (to
  set), DECTCEM (to visible), DECCKM, DECKPAM, bracketed paste, the scroll margins, the SGR pen, the
  charsets (G0/G1 to ASCII, SI) and the DECSC state, and keeps the screen, the cursor position, a pending
  wrap, the alternate screen and DECSCNM, as libvterm does; any parameter is ignored. Two differences
  from libvterm, following the VT510 manual's DECSTR table: the saved cursor is reset (DECRC then homes,
  as with nothing saved; libvterm keeps it) and the tab stops are kept (libvterm restores the default
  stops). libvterm also reports `?5` reset after DECSTR while it keeps painting the screen reversed.
- **DECSCNM** (`?5`, `flash`) is a grid flag: `paint_grid` flips the reverse attribute of every cell, blanks
  included, as libvterm's `vterm_screen_get_cell` does, so a reversed cell shows normal. RIS clears it.
- **Dim, blink, conceal** (SGR 2 / 5 / 8, off by 22 / 25 / 28) are `CellStyle` fields. nvim 0.12.6 maps
  them to `HL_DIM`/`HL_BLINK`/`HL_CONCEALED` and its TUI sends SGR 2/5/8 to the host terminal (seen in a
  tmux pane running nvim); `flush_diff` does the same, so the host terminal draws them as it draws them
  for nvim (a host that ignores blink shows steady text). Rapid blink (SGR 6) is ignored, as in libvterm.

`screen::Cell` gained a `CellStyle` (bg + bold/underline/italic, and dim/blink/conceal for the grid, on top
of fg/reverse); `flush_diff` emits the extra SGR lazily. The renderer paints a terminal window from its grid (`paint_grid`) and places the terminal's
cursor at the grid cursor (hidden when the app hides it, e.g. vim). Resize (`Terminal::resize`) reallocates the
grid **and** `ioctl(TIOCSWINSZ)`s the PTY so the child reflows.

The terminal is a first-class workspace buffer: `:te[rminal] [{cmd}]` creates an empty placeholder `Document`
named as nvim names it, `term://{cwd}//{pid}:{cmd}` (the cwd with `~` for the home directory; `{cmd}` is
the command as typed, or without one only the shell's program as exec found it on `PATH`, so `'shell'`
`sh -l` gives `:/bin/sh`, #1832), focuses it, enters `Mode::Terminal`. The child is `'shell'` alone, or with a
command `'shell'` `'shellcmdflag'` `{cmd}`, both options split into words as nvim's `shell_build_argv` does
(`shell::Shell::argv`, #628); `%`/`#` in `{cmd}` expand, `|` is part of it, and an empty `'shell'` is E91.
The options are the config keys `editor.shell` (default `$SHELL`, else `sh`) and `editor.shellcmdflag`
(default `-c`), set at runtime with `:set sh` / `:set shcf`; both are `security_locked`, so a workspace
config cannot set them (INV-TRUST-1).
The shell-outs (`:!`, `:r !`, `:w !`, the filters, `'formatprg'`/`'equalprg'`) run through the same argv.

**Shell quoting, redirection and temp files (#1815).** The rest of nvim's shell family, probed in nvim
v0.12.6 with a `'shell'` script that logs its argv, shapes the command line (`shell::Shell::ex_line`, then
`Shell::argv`); all five are config keys (`editor.shellquote`, `editor.shellxquote`, `editor.shellxescape`,
`editor.shellredir`, `editor.shelltemp`), `security_locked` like `editor.shell`:

| Option | Default (Unix) | `:!` | `:r !` | `:w !` | `:{range}!`, `gq`/`=` filters | `:terminal {cmd}` |
|---|---|---|---|---|---|---|
| `'shellquote'` | empty | `Q{cmd}Q` | `Q{cmd}Q` | `Q{cmd}Q` | `Q{cmd}Q` | not used |
| `'shellxquote'` | empty | around all | around all, redirection included | around all | around all | around the command |
| `'shellxescape'` | empty | `^` before each listed character, with `'sxq'` `(` only | the same, the redirection's too | the same | the same | the same |
| `'shelltemp'` | off | pipes always | output from a temp file | input from a temp file | both | not used |
| `'shellredir'` | `>%s 2>&1` for sh-like shells and fish, `>&` for csh/tcsh, else `>` | not used | with `'stmp'` only | not used | with `'stmp'` only | not used |

Off `'shelltemp'` (the default) the command goes to the shell as typed, in `'shellquote'`, and stdout and
stderr are both read (nvim reads two pipes, ruse one, so their order is the order written) whatever
`'shellredir'` says. With it the line is nvim's `make_filter_cmd`: `(Q{cmd}Q) < {in}` followed by the
redirection, ` {srr}` with `%s` the output file (`%%` a `%`), or ` {srr} {out}` when there is no `%s`
(fish gets `begin; …; end` for the parentheses); `'shellxquote'` then wraps that whole line, `(` adding `)`
and `"(` adding `)"`. The files are `0` and `1` in a fresh owner-only (`0700`) directory under the system
temp directory, made with `mkdir` so it never reuses a name, and removed afterwards. The output file is read
back up to the same cap as a pipe; a redirection that writes no file is nvim's `E485: Can't read file` and
changes nothing. What the command still wrote to the pipe (its stderr under `'shellredir'` `>`) is shown on
the status line before the line count, where nvim shows it above the prompt. `'shellredir'`'s default is
derived from `'shell'`'s name (after the last `/`, up to the first space) once the config is installed, as
nvim derives it after its startup files; `:set shell` later leaves it, and `:set srr&` restores the derived
value. A `%` that starts neither `%s` nor `%%`, or a second `%s`, is E1577. `system()` (which in nvim takes
`'shellxquote'` but not `'shellquote'`) and nvim's `pwsh` command forms are not implemented.

Modes are per-view (VS-OBL-1): `Mode::Terminal` forwards keys to the PTY;
`CTRL-\ CTRL-N` drops to `Mode::TerminalNormal`, the normal grammar over the terminal's lines (below);
`i`/`a`/`A` resume Terminal unless they are the argument of a pending command (`"a`, `fa`).
Terminal-Normal belongs to the engine's Normal family, so a count, operator or register survives between
keys there as in Normal (`2k`, `y2k`, `"ayy`, #1781); a resume drops any count or register typed before it.
`CTRL-\ CTRL-O` (#1733) drops to Terminal-Normal for one command: the engine records a
`Suspended { resume: Terminal }` return address (the `i_CTRL-O` construct) and keeps the count, register and
operator alive between keys, and the session resumes Terminal once the engine is back at a clean boundary
with no session prefix, command line or selection open. So `yy`, `3yk`, `"ayy`, `<Esc>`, `:cmd<CR>` and
`v…<Esc>` each return to Terminal mode, as in nvim 0.12.6 (mode `ntT`, then `t`). `CTRL-\ CTRL-N` in
Terminal-Normal stays there and ends a one-shot without resuming, and so does `CTRL-C`, bare or after a
count, register, operator or `v` (#1831); focus leaving the terminal ends it too. Leaving a selection on a
terminal buffer (`<Esc>`, `CTRL-C`) lands in Terminal-Normal, not Normal, as nvim shows `nt` there.
Once the child exits (`[Process exited N]` is drawn), a key in Terminal mode other than the `CTRL-\` prefix
closes the terminal buffer and is used up, as nvim 0.12.6 wipes it (#1816): each window showing it moves to
the alternate or next buffer, in Normal mode. `CTRL-\ CTRL-N` still leaves it open in Terminal-Normal.

**Terminal-Normal's lines (#1007 slice 1).** Entering Terminal-Normal (`CTRL-\ CTRL-N`, `CTRL-\ CTRL-O`, or focusing
a terminal window outside Terminal mode) fills the terminal's document with a read-only snapshot
(`term_buffer::snapshot`, read through `Grid::scrollback()` / `RowView`): one line per scrollback row, oldest
first, then one per screen row, each ending after its last written cell (a written space stays, an unwritten
cell does not; a wide glyph's right half adds nothing), as nvim 0.12.6's terminal buffer holds them. So
motions, counts, yanks, `/` and Visual run over the scrollback. The cursor starts on the grid's cursor (on the
line's last char when it sits past the text) and the window on the screen rows, so nothing jumps. The document
is `'nomodifiable'` (a change is E21) and the snapshot is `Workspace::replace_snapshot`, a fresh saved
`Document` under the same id with no undo step, never a transaction. Output keeps arriving: before each frame
the grid of a terminal some window shows re-snapshots when it changed, every view keeps its line and column,
and one on the last line follows the new last line, as nvim's does. A terminal no window shows keeps its last
snapshot (#2270): it takes one when a window shows it again (before that frame paints) or when a command
focuses it mid-pass (each command of a `:`-line, each key of a `:normal`), with the total of the lines dropped
meanwhile, so its views land where the skipped snapshots would have put them. This diverges from nvim, whose
hidden terminal buffer keeps growing ([parity/neovim.md](../parity/neovim.md#nvim-term--terminal)). Terminal mode drops the lines again (the grid paints there, and the next
Terminal-Normal snapshots afresh). A window paints the grid in Terminal mode or while the document is empty,
else the document, styled with the cells' colours (`Terminal::snapshot_spans`). Once the scrollback is full,
each re-snapshot passes `replace_snapshot` the lines dropped since the last one
(`Terminal::dropped_since_snapshot`), and every view not following the last line moves its cursor and top
line up by as many, so the cursor stays on its text, or lands on line 1 once its text is gone, as in nvim.

**`'scrollback'` (#1847).** As nvim 0.12.6 has it (`nvim --clean`): buffer-local, `-1`..`1000000` (below -1
or above the maximum is E474), default `-1` everywhere. A new `:terminal` takes the global value, 10000 when
it is negative and 1 when it is 0. On a live terminal a value below 1 is 1000000, and `:set` writes that to the
global value too; a lower value drops the oldest rows at once, a higher one keeps what is there. Other buffers
keep their local value, which sizes nothing. The terminal holds its own value (the grid's bound); the file
registry holds the global value and the other buffers' (`app/set_exec/scrollback.rs`). Config key:
`editor.scrollback`.

Memory (#1853): a row that scrolls off keeps its cells up to the last one that is not a blank in the default
pen (`term_grid/scrollback.rs`, `ScrollRow`), and `RowView` pads it back to the width it had with such
blanks, so every reader sees the full row. A `GridCell` is 40 bytes (a compile-time assert), a written
cell's text is one heap allocation (16-32 bytes as the allocator rounds it), and a row's handle is 32
bytes. So a row costs its text, not the screen's width: 10000 rows of 10-cell lines hold 4.7 MB counted
(`tests/vterm_scrollback_heap.rs`) at 80 or 200 columns, where they held 32.6 MB and 80.7 MB with full
rows. At the 1000000 maximum, short lines take about 0.5 GB; a row written to its last column at 80
columns takes 4.5-5.8 KB, so the worst case is 4.5-5.8 GB at 80 columns and 2.5 times that at 200. Rows
are allocated only as output scrolls them off, so that bound is reached only by that much output.

A forwarded key is encoded as xterm sends it (`pty::encode_key`, #784), shaped by the key modes the child set
and the grid records (`term_grid::KeyModes`, #1743; one set for both screens, reset by RIS): **DECCKM**
(`?1h`) sends the unmodified cursor keys and Home/End as `SS3 A`..`D`/`H`/`F` (a modified one keeps
`CSI 1;<mod>`), as nvim's `:terminal` does; **modifyOtherKeys** (`CSI > 4 ; n m`, off by `CSI > 4 m`,
`CSI > 4 n`) sends a chord as `CSI 27;<mod>;<code>~`, at level 1 only a Ctrl chord the legacy bytes cannot
tell apart (`C-1`, `C-S-a`, `C-M-a`) plus a modified Enter or Tab, at level 2 every modified char, Enter,
Tab, Backspace and Esc (Shift alone is in the char; Shift-Tab stays `CSI Z`). nvim's `:terminal` ignores
modifyOtherKeys, so these follow xterm. **DECKPAM**/**DECKPNM** (`ESC =`/`ESC >`) are recorded but change
no key: the host terminal reports keypad keys as the plain keys. The kitty keyboard protocol is not
supported. The outer terminal's own encoding does not reach the child: ruse asks the terminal it runs in for
modifyOtherKeys where nvim does (RFC-0030 R6, #1118) and decodes its `CSI 27 ; m ; c ~` and `CSI c ; m u` keys
into the same key events the kitty protocol gives, so `C-i` arrives apart from Tab and is encoded for the child
by the child's modes as any other key (`0x09` unless the child asked for modifyOtherKeys).

**Slice 2b (partly landed):** scroll regions (`DECSTBM`) + insert/delete line (`IL`/`DL`) + insert/delete/erase
char (`ICH`/`DCH`/`ECH`) are in, so region-scrolling apps (less, vim, git log, tmux) render correctly. Still
deferred: mouse reporting, sixel; the scrollback is read in Terminal-Normal (above). A bracketed paste in Terminal or
Terminal-Normal mode goes to the child (#600): ESC and C1 controls are dropped, and it is wrapped in
`CSI 200 ~`/`CSI 201 ~` only when the child enabled mode 2004 (tracked by the grid). Once the child has
exited, a paste is dropped without a message and, unlike a key, does not close the terminal (nvim 0.12.6,
#1832).

## Determinism boundary (F-022)

Terminal input and output are **external and non-deterministic**: terminal keystrokes are not recorded as
`Command`s and never mutate a `Document`, and `--replay` ignores terminals. The trace/replay contract covers
editor edits only — a terminal buffer's document is empty, or in Terminal-Normal holds a read-only snapshot
that is not an edit (no transaction, no undo step, nothing recorded, #1007).

## Slicing

- **Slice 1 (landed, #290):** line-mode, unix, no new deps. `:terminal` + async output + Terminal/Terminal-Normal.
- **Slice 2 (landed):** VT grid — `screen::Cell` gained bg + bold/underline/italic (+ `flush_diff` SGR); the
  `term_grid::Grid` model + the `vte` parser (`DEP-TERM-PARSER`) + `paint_grid`; resize via `TIOCSWINSZ`.
  Unlocks full-screen TUIs (vim/htop).
- **Slice 2b (partly landed):** scroll regions + IL/DL/ICH/DCH/ECH in `term_grid.rs`; Terminal-Normal over the
  scrollback (#1007 slice 1); remaining = mouse reporting.
- **Slice 3:** Windows ConPTY behind the `Pty` trait; grid re-emission without byte round-trip assumptions.
- **Slice 4:** fold the reader into the `C-SCHEDULER` deterministic executor (`docs/design/scheduler.md`),
  honoring INV-SCHED-1 / INV-ASYNC-ORDER.
