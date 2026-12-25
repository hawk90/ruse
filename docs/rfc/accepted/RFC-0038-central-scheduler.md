---
doc: rfc
project: ruse
title: "RFC-0038: The central scheduler: one owner, one wake-up, bounded lanes"
summary: >
  D-018 locks one central scheduler for all background work and leaves its budgets open until F-011 and F-014
  give real load. Both shipped without it: each subsystem runs its own threads, and the event loop learns of
  their output by polling every 33 ms (terminal) or 100 ms (language server). This RFC measures what runs
  today, compares per-subsystem threads, a central scheduler on threads, tokio and a mio/poll reactor, and
  recommends a central scheduler on the main loop that keeps blocking std-thread pumps behind bounded lanes,
  wakes the loop instead of polling, and shares one ingest budget per pass. It settles the D-018 numbers that
  current load can justify, names the ones that stay open, and slices the work so the PTY fold (#1870) ships
  first. Accepted 2026-12-09 (D-079); its eight open questions were decided by the lead under the
  maintainer's delegation, each as recommended.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/scheduler.md
  - ../../design/query-and-snapshot.md
  - ../../design/terminal.md
  - ../../design/view-window-workspace.md
  - ../../architecture/architecture.md
  - ../../invariants/reference-invariants.md
  - ../../operations/ci-cd-and-release.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/design-requirements.yaml
---

# RFC-0038: The central scheduler: one owner, one wake-up, bounded lanes

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-079 decided (design). Accepted 2026-12-09 (maintainer), open questions decided by
  the lead under delegation ([§ Open questions](#open-questions)). Revision 3, after an independent review and a re-review
  ([§ Changes since review](#changes-since-review)). Its open questions were decided by the lead under the
  maintainer's delegation on 2026-12-09 ([§ Open questions](#open-questions)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-09
- **Decision link:** [D-079](../../../spec/DECISIONS.md) (decided). Settles part of D-018's open budgets; narrows how
  [scheduler.md](../../design/scheduler.md) is built for v0; amends nothing in D-002 or D-034.
- **Issues:** #968 (central scheduler, coalescing, supersede cancel), #1870 (PTY reader and writer into
  C-SCHEDULER, F-011 slice 4). Touches #1021, #963, #1316 (v0.2.14) and #970, #971, #972 (query layer).

<!-- Hard-to-reverse: this fixes how every background producer reaches the main loop (lanes, one wake-up,
     one per-pass ingest budget), whether an async runtime enters the binary, and which D-018 numbers become
     defaults. Every later producer (LSP requests, parsing, a watcher, git, plugins) is written against it. -->

Evidence tags used below: **[code]** read at `main` `8ff7fbbf`; **[measured]** run on this machine (darwin
arm64, 12 cores, release build of `8ff7fbbf`; scripts in [§ Appendix](#appendix-probes)); **[cited]** read in a
pinned upstream source; **[inferred]** reasoned from the above, not observed.

## Summary

ruse already behaves like a single-threaded executor with helper threads: one main loop owns all editor
state, and each background producer is a thread that hands data over a channel. What it lacks is an owner. No
component knows what is running; the loop cannot be woken by a producer, so it polls (33 ms with a terminal,
100 ms with a language server); each terminal gets its own 8 ms drain budget, so the per-pass cost grows with
the number of terminals; the language server's inbound channel is unbounded; and nothing can cancel work
that was superseded.

This RFC recommends **Option B: a central scheduler that lives on the main loop and owns lanes, not threads
of its own**. Producers that block on a file descriptor (PTY reader and writer, LSP reader and writer) stay
std threads, but each is registered as a scheduler lane with an owner, a bound, an overflow policy and a
cancel token. A producer that makes its lane non-empty wakes the loop once; the loop drains lanes within one
shared per-pass budget, in a fixed, fair order, and then paints. CPU jobs (journal hashing first, tree-sitter
later) run on a small worker pool owned by the scheduler and return as completions stamped with their base
revision. No new crate is added. The wake-up is Unix-only until ruse owns its input reader: on Unix a
self-sent SIGWINCH (audited below) stands in until then, and other targets keep today's ticks. tokio is
rejected; a mio/poll reactor is kept as an internal swap for the Unix pumps. "RFC-0030" and "D-071" below
mean the proposal on the unmerged branch `rfc/1118-own-tty-input-reader` (#1118, milestone v0.2.17); neither
is on `main`.

## Motivation / Problem

### 1. Premise check on `main` (`8ff7fbbf`)

**What runs off the main thread today** [code], production code only (test-only spawns in `recover.rs`,
`expr.rs`, `snippet.rs`, `persist/mod.rs` tests and `lsp/writer.rs` tests are excluded):

| # | Thread | Where | Lifetime | Hands data to the loop by | Bound |
| --- | --- | --- | --- | --- | --- |
| T1 | `pty-reader` | `apps/tui/src/pty.rs:546-572` | one per `:terminal` | `sync_channel(CHANNEL_CHUNKS)` (`pty.rs:345`), drained in `frame_gather.rs:445-446` | 64 chunks × 4 KiB (`pty.rs:160-162`) |
| T2 | `pty-writer` | `apps/tui/src/pty.rs:603-640` | one per `:terminal` | mutex + condvar queue from the loop (#1805) | 64 KiB (`pty.rs:168`) |
| T3 | LSP reader | `apps/tui/src/lsp/codec.rs:97-99` | one per server | `mpsc::channel()` (`lsp/client.rs:91`), `try_recv` loop in `client.rs:160-195`, called from `app/lsp_coordinator/sync_poll.rs:130` | **none** (count unbounded; one frame up to 64 MiB, `codec.rs:23`) |
| T4 | LSP writer | `apps/tui/src/lsp/writer.rs:112` | one per server, never joined | mutex queue; full-text `didChange` coalesced per URI (`writer.rs:7`, `:186-189`) | 32 MiB (`writer.rs:22`) |
| T5 | `ruse-journal-hash` | `apps/tui/src/persist/journal/writer.rs:24` | one per large document open, joins | `JoinHandle::is_finished` polled | one |
| T6 | `ruse-signal-watchdog` | `apps/tui/src/signals.rs:166` | process | a pipe; acts only when the main thread is stuck | n/a |
| T7 | `reaper` | `apps/tui/src/reap.rs:324` | process, started on first use | `mpsc::channel` of jobs | n/a |
| T8 | shell feeder and reader | `apps/tui/src/shell.rs:627`, `:638` | one `:!`/filter; the command waits on them | `mpsc::channel`, `recv_timeout` with breakcheck | output capped (4 MiB / 8× input) |
| T9 | clipboard reader | `apps/tui/src/clipboard.rs:419` | non-Unix only, one read | channel with deadline | `cap` |
| T10 | `ruse-agent-read` / `-write` | `apps/tui/src/remote/client.rs:93-99` | `ruse ssh` probe only (`app/cli.rs:269`), no editing session | `sync_channel(16)` | 16 frames |

**On the main thread** [code]: tree-sitter parsing (`highlight/cache.rs:191`), measured at 77 ms for a full
parse and 10 ms incremental on a 10,000-line file (`spec/perf-baseline.yaml:89-93`); the VT parse of PTY
output inside `Terminal::drain` (`term_buffer.rs:261-273`); JSON decoding is on T3, but every reply is
dispatched on the loop. Timers (journal sync, disk check, auto-save, message expiry) are deadlines folded
into the poll timeout (`frame.rs:633-645`, `disk_watch.rs:43`, `:201`, `:211`). There is no file watcher
(#1012 is open; `Cargo.toml` has no watcher crate).

**How the loop learns of background output** [code]: it does not get woken. `next_key` blocks in
crossterm's `event::poll`/`event::read` (`event_loop.rs:574-608`), which watches only the tty and SIGWINCH.
`Session::poll_ms` (`frame.rs:620-647`) turns that into a poll: 0 ms while a terminal has a backlog (#1740),
else `TERM_TICK_MS` = 33 ms with any terminal open (`frame.rs:701`), else `LSP_TICK_MS` = 100 ms with any live
server (`frame.rs:705`), else the nearest timer deadline, else block forever. Each pass then drains *every*
terminal with its own `DRAIN_BUDGET` (64 KiB or 8 ms, `term_buffer.rs:36-39`; loop at
`frame_gather.rs:445`) and polls every LSP client. Nothing a background thread does can wake the loop. The one existing
wake-up is in the signal handlers: `kill(getpid(), SIGWINCH)` (`signals.rs:43`, `:116`), which crossterm turns
into a resize event.

**Cancellation** [code]: superseded LSP replies are dropped by id and revision
(`lsp_coordinator/completion.rs`, `workspace_edit.rs:162`), but `$/cancelRequest` is never sent (grep: 0
hits). User-interrupt cancellation exists for synchronous work (`ruse_core::interrupt::breakcheck`, the
shell-out group kill, `reap.rs`) — that is the foreground path, not background work.

**Measured** [measured], release build, a PTY of 120×40, a fresh `HOME`, `/bin/sh` as `'shell'`:

| Scenario | Threads | CPU over 20 s (beyond start-up) | Involuntary context switches per s (wake-up proxy) |
| --- | --- | --- | --- |
| `ruse a.txt`, idle | 2 | 0.00 s | ~0.5 |
| `:terminal`, shell idle at its prompt | 4 | 0.22 s (≈1.1 %) | ~36 |
| `a.c` with clangd, idle | 4 | 0.11 s (≈0.6 %) | ~32 |
| `:terminal` running `yes` | 4 | ≈82 % of a core | n/a |
| `C-\ C-n :qa!` under the `yes` flood, to process exit | — | — | 106-116 ms over 3 runs |

The thread counts match the table: +2 per terminal or server (reader and writer). **[inferred]** The second
idle thread is the signal watchdog (T6), not crossterm (its mio source runs on the caller's thread); the
idle-terminal row is the 33 ms tick, about 30 passes a second with nothing to show. **[inferred]** The clangd row is higher
than the 10 per second the 100 ms tick predicts; clangd's start-up traffic inside the window is the likely
cause, not verified. macOS reports context switches per process, not per cause, so the third column is a
proxy, not a wake-up count. The quit row shows #770 is fixed: keys get through a flood; about 100 ms of it
is `pty::EXIT_HANGUP_GRACE` at exit **[inferred]** from `terminal.md`'s exit sequence.

### 2. What other editors do [cited]

- **nvim 0.12.7** runs one libuv loop on the main thread. Language servers are spawned through
  `vim.system` (`runtime/lua/vim/lsp/_transport.lua:51`), which is `uv.spawn` on that loop
  (`runtime/lua/vim/_core/system.lua`). Tree-sitter parsing is asynchronous since 0.11 by time-slicing *on the
  main loop*, 3 ms per slice (`runtime/lua/vim/treesitter/languagetree.lua:49`, `:595`; `news-0.11.txt:326`).
  LSP text changes are debounced 150 ms by default (`runtime/lua/vim/lsp/_changetracking.lua:137`, `:142`),
  and completion cancels its pending requests (`runtime/lua/vim/lsp/completion.lua:76-89`, `:605`).
- **nvim terminal jobs and windows** (probed, `--clean --headless`, [§ Appendix](#appendix-probes)): a
  `:terminal` job keeps running after its window shows another buffer (`jobwait` → -1, still running), and
  ends when the buffer is wiped (`jobwait` → -3, no such job). A window close is not a job cancel.

### 3. The problem

D-018's re-evaluation trigger ("set budgets when F-011/F-014 provide real load") has fired: both features
shipped (#968). What the load shows is not a throughput problem — the threads are few and cheap — but four
ownership gaps:

1. **No wake-up.** Output reaches the screen up to 33 ms (terminal) or 100 ms (language server) late, and an
   idle terminal costs about 30 empty passes a second.
2. **Budgets per producer, not per pass.** With N flooding terminals a pass spends up to N × 8 ms before the
   next key read **[inferred]** from `frame_gather.rs:445`; nothing bounds the LSP side of a pass.
3. **One unbounded queue.** The LSP inbound channel (`client.rs:91`) can grow without limit while the loop is
   busy.
4. **No cancellation and no inventory.** Superseded requests run to completion on the server; closing a buffer
   relies on each subsystem's `Drop`; nothing can list what is running (#771, #783 are leaks of this kind).

## Decision criteria (fixed before the options)

| # | Criterion | Why |
| --- | --- | --- |
| K1 | Input and render outrank background work by construction, not by tuning | INV-SCHED-1, SCHED-002 (P0) |
| K2 | Async output is painted within one frame of arriving; with nothing arriving, the loop does not wake | D-019 (input-to-render p99 16 ms, `ci-cd-and-release.md` §10); idle CPU gate |
| K3 | Every queue between a producer and the loop is bounded and has a declared overflow policy | scheduler.md §10, MULTI-005 |
| K4 | Superseded or orphaned work can be cancelled, and the cancel reaches the work | SCHED-003, #1021 |
| K5 | Results are applied only on the main loop, in a defined order, stale ones dropped | D-002, INV-ASYNC-ORDER |
| K6 | The hardened process semantics stay intact: no dependency reaps children or installs a SIGCHLD handler; non-blocking PTY writes; group kills | #1787, #1905, #1923, #1805 |
| K7 | Dependency cost under D-034 (threads, transitive crates, binary size, compile time) | D-034, `spec/dependencies.yaml` header |
| K8 | Non-Unix targets work with the same design: the pumps (ConPTY, F-011 slice 3; LSP pipes, which build for `not(unix)` today) and the wake-up, judged separately | F-011; `lsp/client.rs` `cfg(not(unix))` paths |
| K9 | A first slice ships on its own, with a kill-switch back to today's behavior | #968, #1870, scheduler.md Migration |

## Options

### A. Keep per-subsystem threads; amend D-018

Leave each subsystem as it is; bound the LSP channel and add `$/cancelRequest` in the LSP code; replace
D-018's "one central scheduler" with "each subsystem bounds itself".

- K1 holds by today's construction (SCHED-002 notes). K2 fails: no wake-up exists, so the ticks stay. K3 and
  K4 can be patched per subsystem. K6-K8 hold. K9 trivially.
- Cost: none now. But D-018 is a locked principle (`decided (principle)`), and SCHED-001..005, MULTI-005,
  INV-SCHED-1, C-SCHEDULER (F-011, F-014, F-015 `depends_on`) would all need rewording. The next producers
  (watcher #1012, git, parse off-thread) would each invent bounds, budgets and cancellation again — the
  failure D-018 exists to prevent.

### B. A central scheduler on the main loop, std-thread pumps behind lanes (recommended)

The scheduler is plain state owned by the main loop (no lock, INV-NO-GLOBAL-STATE). It owns:

- **Lanes**: one per producer (`Pty(DocumentId)`, `LspIn(server)`, ...), each with an owner, a bound, an
  overflow policy and a cancel token. The policies are scheduler.md §10's: `NeverDrop` (back-pressures the
  producer, drops nothing), `CoalesceLatest`, `RejectNewest`. A blocking fd pump (T1-T4) is a std thread
  that writes into its lane.
- **One waker** (Unix): after a pump sends into its lane, it sets an atomic flag; only the call that flips
  the flag false→true signals the loop. The loop clears the flag *before* it drains. That ordering is the
  lost-wake guard: any send after the clear either is seen by the drain or flips the flag again. Until ruse
  owns its tty reader (RFC-0030, unmerged), the signal is the `kill(getpid(), SIGWINCH)` the signal
  handlers already use (`signals.rs:43`), audited in [§ The interim waker](#the-interim-waker-sigwinch-audited);
  with that reader it is its wake pipe. On Unix the ticks go. **Off Unix there is no waker**: SIGWINCH does
  not exist and crossterm's Windows `Waker` is `pub(crate)` (`crossterm-0.29.0/src/event/sys/windows/waker.rs:7`),
  so non-Unix targets keep `LSP_TICK_MS` (and a terminal tick when ConPTY lands) until ruse owns its input
  reader there too.
- **One per-pass ingest budget**, shared by all lanes, visited round-robin from a rotating start, so one
  terminal cannot take another's share and N terminals cost one budget, not N.
- **A worker pool** for CPU jobs (size 1 at first), a **completion queue** drained on the loop in sequence
  order, and **task records** (id, kind, owner, document, base revision, cancel token) so `:checkhealth` and
  `sched.*` log events can say what runs.

K1: between two key reads a pass spends at most the ingest budget plus one slice plus one frame; the slice
bound is derived in [§ The latency bound](#the-latency-bound-k1-d-019) (a 256-byte PTY slice of scrolling
output is ~0.1 ms since #1807). K2: on Unix, woken on arrival and painted that pass, no wake when idle; off Unix, as today. K3: every lane
has a bound; the LSP inbound one becomes bounded. K4: cancel tokens per task; `$/cancelRequest` is one
consumer (v0.2.14). K5: completions drained on the loop in `seq` order. K6: nothing changes in how children
are spawned, signalled or reaped. K7: no new crate, no new thread (the pumps exist; the pool's one worker
starts on the first job and replaces T5's spawn-per-hash, so an idle session stays at 2 threads). K8: pumps
yes (threads are how ConPTY's anonymous pipes are read anyway, see D); wake-up no, ticks kept off Unix. K9:
slice 1 replaces the terminal tick alone; the kill-switch restores the tick.

Cost: two threads per terminal and per server stay (4 measured with one of either). **[inferred]** Thread
count is not a cost that shows at this scale; it would at tens of servers or terminals.

### C. An async runtime (tokio)

Run a tokio runtime (current-thread, to keep D-002) and make the PTY, LSP and timer producers async tasks,
reading raw fds through `AsyncFd` and keeping ruse's own spawn, signal and reap code.

- K2 and K3 come from the runtime (wakers, bounded `mpsc`). K5 holds only on a current-thread runtime driven
  by the main loop; a multi-thread runtime's work stealing breaks the deterministic order (scheduler.md
  Alternatives).
- **K1 and K9: the runtime must own the park point.** The main loop would have to become the runtime's
  driver, so crossterm's blocking read has to move into it (crossterm's `event-stream` feature, or ruse's own
  reader from RFC-0030). The first slice is therefore the whole I/O layer — tty input, PTY, LSP and timers —
  and the kill-switch would be two I/O stacks.
- K6 holds if ruse does not enable `process`: that feature's child wait uses a SIGCHLD listener and an
  orphan queue that reaps (`tokio-1.54.1/src/process/unix/mod.rs:141`, `orphan.rs:95`, `reap.rs:72`)
  [cited], which ruse's unreaped-zombie group kill (#1787, `reap::end_group`) and default SIGCHLD (#1905)
  rule out. Without it, tokio does not touch SIGCHLD.
- K7 [measured], stripped release scratch binaries, a current-thread `main` that sleeps 1 ms:
  `rt,time,sync,macros` 466,448 bytes (+121 KiB over the empty 342,704), new to ruse's tree `tokio` and
  `tokio-macros`; with `net` (what `AsyncFd` needs) 483,568 bytes (+138 KiB), plus `socket2`.
  `pin-project-lite`, `mio` and `libc` are already in the tree. The independent review measured the same
  sets at about 17 KiB less each (+104 KiB and +121 KiB); the gap comes from the two test `main`s, not from
  `macros`, which adds nothing to the binary. The blocking pool (`spawn_blocking`, `tokio::fs`) defaults
  to 512 threads (`runtime/builder.rs:324`) but is configurable (`max_blocking_threads`) and unused by
  `AsyncFd`, so it is a review flag (`spec/dependencies.yaml` header), not a blocker.
- K8: no gain over B **[inferred]**: ConPTY's anonymous pipes are not overlapped handles, so tokio on
  Windows would read them on blocking threads too.

The deciding costs are the first two bullets, not size: C replaces the park point and the whole I/O layer
to obtain the wake-up that B gets from a flag and a signal, and gains nothing on Windows.

### D. A mio / `poll(2)` reactor on the main thread

Register the PTY masters, the LSP pipes and a wake pipe in one `poll`, and do the reads and non-blocking
writes on the main thread, as nvim's libuv loop does.

- K2 natively; K3 by construction (read only what the budget allows — the kernel buffer is the bound). K5 and
  K6 hold (mio has no process support and installs no handler).
- K1 needs the tty in the same `poll`. crossterm owns the tty fd and its own mio `Poll`; ruse cannot add fds to
  it (`crossterm-0.29.0/src/event/source/unix/mio.rs`: `TTY_TOKEN`, `SIGNAL_TOKEN`; a `WAKE_TOKEN` only with
  `event-stream`, which ruse does not enable). So D depends on ruse owning the Unix tty reader (RFC-0030 /
  D-071, unmerged branch).
- K7 [measured]: `mio` 1.2.5 is already in the tree with `os-poll`; D needs `os-ext` (`unix::pipe`,
  `SourceFd`) as well: +17.6 KiB on an empty binary, 1.2 s cold build. Or plain `libc::poll`, which the
  RFC-0030 branch plans for the tty. No new crate.
- K8 fails: mio on Windows registers sockets and *named* pipes only (`mio-1.2.5/src/sys/windows/`:
  `named_pipe.rs`, `tcp.rs`, `udp.rs`; no anonymous-pipe or console source) [cited]. ConPTY would need threads
  anyway, so ruse would carry two pump implementations.
- LSP framing moves onto the main thread and must become incremental (today `read_frame` blocks on T3); a
  64 MiB reply would be decoded on the loop unless it is handed to a worker.
- K9: the first slice must replace T1-T4 together with the tty reader.

D is what B's lanes make possible later: a lane does not care whether a thread or the loop's own `poll` fills
it. See [§ Re-evaluation conditions](#re-evaluation-conditions).

### E. An input-reader thread; one channel is the loop's only park point

scheduler.md §1 draws this: a terminal reader thread feeds an input lane, and the main loop blocks on one
channel (or condvar) that every producer, input included, can signal. It needs no crate and no signal, and
it works on Windows too. It fails on how crossterm reads [cited, code]:

- **crossterm's reader is a global mutex held across the blocking read.** `event::read` and `event::poll`
  lock `INTERNAL_EVENT_READER` (`crossterm-0.29.0/src/event.rs:150-153`) and hold it for the whole read
  (`read_internal`, `:276-281`). Every other input call on the main thread would wait on that lock while the
  reader thread is parked: `breakcheck`'s `event::poll(Duration::ZERO)` (`breakcheck.rs:47-48`, the CTRL-C
  path for long commands) and the recovery prompt's `event::read` (`ui/recovery.rs:463`). Both would have to
  read from the channel instead, so the thread becomes the sole reader of the tty.
- **It cannot be stopped.** Without `event-stream`, crossterm exposes no way to wake a blocked read, so the
  thread stays in `read(2)` across the terminal hand-over of `:suspend`/CTRL-Z (`event_loop.rs:113-121`,
  `signals.rs:216-238`) and can take bytes typed for the shell between leaving raw mode and the stop.
  **[inferred]** Shell-outs are not exposed: `:!` children run in their own session with no controlling
  terminal (#1837), so they never read the tty.
- **It keeps crossterm's reader defects, on a thread**: the EOF/EIO spin (`signals.rs:11`) would burn a core
  off the main thread, unseen by the loop's signal checks.

Once the thread is the sole reader, interruptible and EOF-aware, it is RFC-0030's own reader, which puts the
park point on the main loop (`poll(2)` on fd 0 plus a wake pipe) and makes the thread unnecessary. So E
collapses into "wait for D-071", and the SIGWINCH waker is the interim.

### Summary

| | K1 | K2 | K3 | K4 | K5 | K6 | K7 | K8 | K9 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. threads, amend D-018 | yes | **no** | patch | patch | yes | yes | 0 | yes | yes |
| B. scheduler + thread pumps | yes (B2 bound) | Unix; ticks elsewhere | yes | yes | yes | yes | 0 crates, 0 new threads | pumps yes, waker no | yes |
| C. tokio (`AsyncFd`, no `process`) | after the I/O rewrite | yes | yes | yes | current-thread only | yes | +2-3 crates, +121-138 KiB | no gain | **no** |
| D. mio/poll reactor | after D-071 | yes | yes | yes | yes | yes | +feature, +18 KiB | **no** | **no** |
| E. input-reader thread | yes | yes | yes | yes | yes | yes | 0 crates, +1 thread | yes | **no** (reader lock, no way to stop the read) |

## Recommendation

**B.** It is the only option that meets every criterion today, it adds no dependency, and it keeps D open as
an internal change for Unix. It also matches what the code already is: a single-threaded executor with
helper threads. What B adds is the owner — lanes with bounds, one wake-up, one budget, cancel tokens, a task
inventory — not a new execution model.

## Settling D-018's budgets

D-018 left "per-task priority/deadline/cost/budget specifics" open until real load. The load that exists is
two producer kinds (PTY, LSP), one owner class (core services: no plugin host, D-039; no remote session), and
one CPU job (the journal hash). That justifies these numbers and no others:

| # | Budget | Value | Evidence | Status |
| --- | --- | --- | --- | --- |
| B1 | Pass order | due timers → ingest completions and lanes within B2 → paint → wait for one key (or a paste) → handle it → next pass | today's order (`event_loop.rs:107-147`: idle checks, `pre_frame_for` which drains terminals and LSP, paint, `next_key`, `on_key`) with ingest made bounded and shared. **A recorded divergence from scheduler.md §6 step 1**, which drains all ready input before anything else: see below | settled (Q8 decided: one key per pass; since #2184 typed keys already waiting hold the paint up to 8 ms, [§ Amendments](#amendments)) |
| B2 | Per-pass ingest budget and slice | **8 ms wall time, shared by all lanes**, checked between slices. A PTY slice stays 256 bytes (`DRAIN_SLICE`); an `LspIn` slice is one message. Since #2205 a PTY slice also ends on the cells it writes ([§ Amendments](#amendments)). | see "The latency bound" below | settled; today the budget is per terminal |
| B3 | Wake-up | event-driven; with no lane data and no timer due, the loop blocks (0 wake-ups) | removes `TERM_TICK_MS`/`LSP_TICK_MS` (`frame.rs:701-705`); idle-terminal row in §1 | settled |
| B4 | Lane bounds | PTY out 64 × 4 KiB, `NeverDrop` (#770); PTY in 64 KiB, `RejectNewest` with the notice (#1805); LSP out 32 MiB, `CoalesceLatest` for full-text `didChange`, else degrade (`writer.rs`); **LSP in: 128 MiB of frame bytes (2 × `MAX_FRAME_BYTES`, counted from each frame's `Content-Length` as the reader queues it), `NeverDrop`** | the first three exist and are tested; the LSP-in bound is a choice, so one maximal frame always fits behind another. The queue holds parsed `serde_json::Value`s, whose heap is a multiple of the frame bytes **[inferred]**, so the real memory bound is that multiple of 128 MiB | settled (Q2 decided: 128 MiB of frame bytes) |
| B5 | Lane order | round-robin from a cursor that advances one lane per pass; FIFO within a lane | fairness between terminals; determinism (K5) | settled |
| B6 | Worker pool | 1 worker, started on the first job (an idle session keeps 2 threads), until a second CPU job kind exists | one CPU job today (T5) | settled for now |
| B7 | Cancel grace for in-process jobs | a job checks its token at least every 3 ms of work | nvim's parse slice (3 ms) [cited]; tree-sitter's `progress_callback` can stop a parse (`tree-sitter-0.27.2/binding_rust/lib.rs:217-231`) | settled as a rule; first used by the parse slice |
| — | Per-owner CPU/memory/IO/bandwidth token buckets, DRR fairness weights, aging thresholds, priority inversion, degrade tiers and hysteresis, deadlines per request kind | — | there is one owner class and no remote session: nothing to divide fairly, no bandwidth to share | **open** — re-evaluate when the plugin host (C-PLUGIN), a remote session, or a second CPU-job owner exists |
| — | LSP request deadlines (#2010, #2362) and change debounce (#2362) | `workspace/executeCommand`: 120 s, unmeasured (#2010). Hover, goto, `codeAction`, formatting, completion and `completionItem/resolve`: 10 s; references and rename: 30 s (#2362, `LspKind::deadline`); fixed, not configurable. The debounce: none | The executeCommand bound: nvim and VS Code have neither the applyEdit gate (#1937) nor a timeout; a slow `go mod`, a cold tsserver or a jdtls import can take tens of seconds; any finite bound meets the goal (the gate's window is not open forever); revisit on the first report. The other kinds (#2362): neither reference reports a hung server. nvim has no client-side timeout for an async request; it waits only where it blocks, a synchronous `vim.lsp.buf.format()` or `selection_range()` (1 s), and an async format only when given `timeout_ms`. Eglot (Emacs 31.1) runs definition, references, formatting, rename, code actions and completion synchronously with `:timeout nil` (no timer; `C-g` cancels), and only its async requests (hover, signatureHelp, documentHighlight, code-action hints) get jsonrpc's 10 s, expiring into its log. ruse blocks on nothing, so a hang is otherwise unseen: the deadline is better than either, at jsonrpc's 10 s. rust-analyzer 0.3.3146 on this repository (12 cores, load 19): sent right after `didOpen`, while it loads, every kind answers in 24-229 ms (formatting the slowest, the others empty); the first warm answers take 8 ms (codeAction) to 1.0 s (hover), and 2.4-2.5 s for references and rename of `Workspace` and `DocumentId` (72-136 KB replies); later ones under 50 ms. So 10 s is 10 times the slowest cursor answer and 30 s 12 times the slowest workspace one: a reply that late is a hung server. Completion and resolve expire silently (they are re-requested as the user types). The debounce: nvim debounces 150 ms; measured against rust-analyzer and not built ([lsp.md](../../design/lsp.md), Cancellation) | executeCommand **settled** (unmeasured); `$/cancelRequest` shipped with #1021; the other kinds' deadlines **settled** (#2362, measured); the debounce **not built** (#2362, measured) |

**What "background work" means** (scope of INV-SCHED-1 for v0, made explicit): work the session starts that
outlives the command that started it. Out of scope, and why:

- **Process infrastructure** — the signal watchdog (T6) must run while the main thread is stuck, and the
  reaper (T7) must outlive any buffer; neither can be owned by the loop they guard.
- **Command-scoped helpers** — the shell feeder/reader (T8) and the non-Unix clipboard reader (T9) are joined
  or abandoned before the command returns; the user is waiting, as in nvim's blocking `:!`. They are
  foreground work with breakcheck, not background work.
- **`ruse ssh`'s probe** (T10) runs without an editing session; a remote session (RFC-0006, deferred by
  D-039) registers its lanes when it exists.

This conflicts with INV-SCHED-1's current annotation, which lists "shell filters (`apps/tui/src/shell.rs`)"
among the ad-hoc background threads (`reference-invariants.md:179-182`). Q7 is decided: the acceptance PR
rewrites that annotation to the scope above.

### The latency bound (K1, D-019)

Between two key reads a pass costs: due timers, then ingest (B2 plus the overshoot of one slice), then one
frame. The pieces [code, measured, inferred as marked]:

- **A PTY slice is small.** Since #1807 (#1739) the grid scrolls by rotating row handles and clones no cell
  (`term_grid.rs:569-574`). The committed bench feeds 10,000 lines of `y\r\n` into a 50×200 grid with
  scrollback in 8.31 ms (`spec/perf-baseline.yaml:133-142`, `term_scroll/full_screen_10k_lines`, bench
  profile), about 0.6-0.8 µs a line, so a 256-byte slice of `y\n` (128 scrolls) is about 0.1 ms. The comment
  at `term_buffer.rs:32-42` that says ~9 ms a slice and ~100 µs a line predates #1807 and is stale; slice 1
  corrects it. **[inferred]** The expensive bytes are no longer scrolls but sequences that *write* many cells
  (ED/EL fills, IL/DL inside a region, SU/SD); slice 1 benches worst-case 256-byte slices of those, measured
  in cells written, and the bound below is confirmed by that bench, not by this estimate.
- **An `LspIn` slice is one whole message dispatch** (diagnostics conversion against the snapshot,
  `workspace/applyEdit`), and its cost is not bounded by anything today: JSON decoding is on T3, but
  dispatch is on the loop. Slice 2 measures a 10,000-diagnostic publish; if one message costs more than
  ~2 ms, its conversion moves to the pool in slice 3. Until then the bound below holds for PTY lanes, and an
  LSP lane adds one message.
- **A frame** with scrolling and up to four panes is 0.17-0.55 ms (`spec/perf-baseline.yaml` `frame_panes`,
  bench profile); an edit that reparses a 20,000-line file is 72-80 ms (`frame_panes/*_edit`), already over
  16 ms without any background work. That is slice 5's problem (parse off the loop), not B2's.

Worst case for a key under a PTY flood on a 50×200 grid: 8 ms + ≈ 0.1 ms (one slice) + 0.17-0.55 ms (one
frame) ≈ 8.5-9 ms **[inferred]**, plus one LSP message when an `LspIn` lane is active; inside D-019's 16 ms
with ~7 ms left for handling the key. The latency gate (Tests) checks it.

**Corrected by #2237** ([§ Amendments](#amendments)): this bound counts one ingest, but a key typed during a
pass is read only after that pass paints, and the next pass ingests a full budget before it paints the key.
Measured, the wait is the rest of the current pass plus one more pass, p99 18-20 ms. The amendment ends the
ingest when input is ready and gives the pass after a key one step.

**One key per pass (B1) and typeahead.** scheduler.md §6 step 1 drains *all* ready input before ingest and
paint. ruse reads one key per pass today (`next_key`, `event_loop.rs:574-608`), and B1 keeps that: changing
it changes when the screen is painted during typeahead and macro replay, which is out of scope here. The cost
is recorded: under a flood, k keys already queued take k × (ingest + frame), ≈ k × 9 ms by the bound above
(since #2237, k × (snapshot + one step + frame) for typed keys, [§ Amendments](#amendments)),
where nvim handles typeahead before it redraws. Without background data, ingest is ~0 and the cost is k
frames, as today. Q8 is decided: one key per pass stays, and draining ready input first (capped, so output
still paints) is a follow-up issue for v0.2.14.

**Amended by #2184** ([§ Amendments](#amendments)): one key per pass stays, but a pass with a typed key
already waiting holds its paint, for at most 8 ms after the last one, so a burst paints every 8 ms instead
of once per key.

## Guide-level explanation

Nothing visible changes except timing:

- On Unix, output from a `:terminal` or a language server is painted in the pass it arrives in, not up to
  33 ms or 100 ms later, and an idle editor stops waking about 30 times a second with a terminal open, or 10
  with a language server. Other targets keep today's ticks.
- Several terminals flooding at once share one budget, so typing stays as responsive with three as with one.
- `:checkhealth` gains a scheduler section: lanes, their owners, queued bytes, tasks running, and how many
  were cancelled or dropped as stale.
- `RUSE_SCHED=tick` (diagnostic, not a config key) restores today's tick polling and per-terminal budgets
  for one release, in case the wake-up misbehaves on some terminal.

## Reference-level explanation

```rust
// A new `sched` module in the ruse-tui crate — frontend-only; editor-core stays pure and IO-free (D-039).
pub(crate) struct Scheduler {
    lanes: Vec<LaneSlot>,            // registration order; `cursor` rotates the start each pass
    cursor: usize,
    tasks: HashMap<TaskId, TaskRecord>,
    live: HashMap<TaskKey, TaskId>,  // LatestWins coalescing (scheduler.md §4)
    completions: Receiver<Completion>, // bounded; drained in `seq` order
    pool: Pool,                       // 1 worker, started lazily (B6)
    waker: Waker,                     // Unix: SIGWINCH now, the own reader's pipe later; elsewhere: none
    budget: Duration,                 // B2, 8 ms
}

pub(crate) struct LaneSlot { key: LaneKey, owner: Owner, cancel: CancelToken, rx: LaneRx, policy: Overflow }
pub(crate) enum LaneKey { Pty(DocumentId), LspIn(ServerKey) /* Watcher, Git later */ }
pub(crate) enum Overflow { NeverDrop, CoalesceLatest, RejectNewest } // scheduler.md §10 names

impl Scheduler {
    /// Called once per pass after the key. Visits lanes from `cursor`, hands each chunk to its consumer
    /// (Terminal::feed, LspClient::ingest) until `budget` is spent; returns whether anything changed.
    pub fn ingest(&mut self, s: &mut Session, clock: &dyn Clock) -> bool;
    /// The poll timeout: `Some(0)` if a lane still holds data, else the nearest timer, else `None` (block).
    pub fn wait_hint(&self, timers: &Timers) -> Option<Duration>;
}
```

- **Waking (normative order).** A pump (1) sends into its lane, then (2) calls `waker.wake()`, which swaps an
  `AtomicBool` to true (`swap`, `AcqRel`) and signals only if it was false. The loop (a) clears the flag
  (`store(false, Release)`), then (b) drains. A send that (b) misses happened after (a), so its (2) either
  finds the flag false and signals, or finds it true because another producer set it after (a) — and that
  producer's signal, sent after (a), is still pending. Either way the loop wakes: no wake is lost, and there
  is at most one signal per pass. The channel supplies the happens-before for the data itself. A `std::sync::mpsc` channel cannot report "was empty", so the flag,
  not the channel, decides. The SIGWINCH wake arrives as `Event::Resize`, which `next_key` already treats as a
  pass (`event_loop.rs:604`). Off Unix, `wake()` does nothing and `wait_hint` keeps the ticks.
  **Amended by #2220** ([§ Amendments](#amendments)): the signal goes only to a loop that waits for a key,
  at most once per wait; a busy loop sees the flag and does not block.
- **Budget slicing.** A lane yields at most one slice at a time; the clock is checked between slices, so a
  pass overshoots B2 by at most one slice (about 0.1 ms for a PTY lane, one message for an LSP lane)
  ([§ The latency bound](#the-latency-bound-k1-d-019)).
- **Determinism.** The grid a terminal ends with is independent of how its bytes were split across passes
  (the VT parser is a stream parser); this is the property test #1870 asks for. Completions carry a `seq`
  assigned at enqueue and a `base_revision`; the freshness rule is #972's `Stamped<T>` once it lands, and
  today's per-kind guards until then.
- **Cancellation.** A lane's token is tripped when its owner goes: a terminal buffer wiped (`:bd!`), a server
  stopped. Following nvim (§2), closing a *window* does not end a terminal's job; view-scoped tasks (a
  hover, a visible-range parse) are cancelled when their View is retired (`view-window-workspace.md` §3). For
  external processes the token's effect is the existing `Drop` path (hang-up, reaper); for LSP requests it is
  `$/cancelRequest` (v0.2.14).
- **Inventory.** Every lane and task appears in `Scheduler` until it ends; `sched.task.*`, `sched.lane.*`
  log events through the existing `tracing` facade (DEP-TRACING), never into the replay trace (D-040/D-041).

### The interim waker: SIGWINCH, audited

The waker makes a self-sent SIGWINCH frequent (up to one per pass) where today it is rare (a real resize, a
fatal signal, a stop request). It lasts at least until v0.2.17, the milestone of #1118 (RFC-0030 / D-071,
unmerged), and longer if that is not accepted. What was checked [code, cited]:

- **A real resize is not disturbed.** ruse ignores the `Resize` payload (`event_loop.rs:604`) and reads
  `ct_terminal::size()` every pass (`event_loop.rs:127`), so a spurious wake costs one extra pass.
- **Children are not disturbed.** `kill(getpid(), SIGWINCH)` is directed at ruse only. A `:terminal` child
  learns of a size only through `TIOCSWINSZ`, which ruse issues only when the grid size changes
  (`term_buffer.rs:288-296`). A nested ruse inside `:terminal` sees nothing.
- **EINTR in other threads.** signal-hook installs its handler with `SA_RESTART`
  (`signal-hook-registry-1.4.9/src/lib.rs:187`). `poll` is not restarted, so every `poll` loop must retry:
  the PTY pumps do (`pty.rs:523-528`), `woken_within` only ends a 10 ms sleep early (`pty.rs:476-479`), and
  the clipboard and capability-probe reads handle EINTR (`clipboard.rs:340`,
  `terminal/capabilities.rs:138`). Nothing found that misbehaves; slice 1 re-greps `poll(` and `read(` for
  EINTR handling as part of its review.
- **A wake read ahead of a key** (missed by this audit; #2220, [§ Amendments](#amendments)). crossterm 0.29's
  `try_read` returns `Resize` for a poll that reported the signal without reading the tty in that turn
  (`crossterm-0.29.0/src/event/source/unix/mio.rs`, the `SIGNAL_TOKEN` arm), and mio registers the tty
  edge-triggered (`EV_CLEAR` on kqueue, `EPOLLET` on epoll; `mio-1.2.5/src/sys/unix/selector/`), so a key
  in the same poll result is not reported again until more input arrives. A real resize has always had this
  race; a wake that signals whenever the flag was clear made it happen every pass under a flood.
- **Per-wake cost.** On SIGWINCH crossterm calls `terminal::size()`: it opens `/dev/tty` and runs
  `TIOCGWINSZ` (`crossterm-0.29.0/src/terminal/sys/unix.rs:70-78`), and if that fails it *spawns `tput`*
  (`:97-104`). An `Err` from there propagates through `event::poll()?` (`event_loop.rs:582`) and ends the
  session. A real resize takes the same path today; the waker makes it frequent. Mitigations: at most one
  wake per pass (the flag), the `RUSE_SCHED=tick` kill-switch, and **[inferred]** `/dev/tty` and the ioctl
  succeed for as long as the session's own terminal exists.
- **Off Unix** there is no SIGWINCH: see B's waker bullet.

### F-011 acceptance 3

`spec/PRD.yaml` F-011 acceptance 3 reads "PTY output is processed asynchronously off the main loop without
blocking editing", and #1870 says slice 1 meets it through C-SCHEDULER. B keeps the VT parse on the loop
(`Terminal::drain`, `term_buffer.rs:261-273`): the grid is read by every paint, and moving the parse to a
worker would need a grid hand-off per frame. Slice 1 therefore amends the acceptance text in the same PR
(AGENTS.md: a user-visible feature updates PRD with it) to what is built and tested: "PTY output is read off
the main loop and fed to the grid in bounded slices within the scheduler's per-pass budget, so it never
blocks editing." Moving the parse off the loop stays possible later behind the same lane.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? |
| --- | --- | --- | --- | --- |
| 0 | #968 | v0.2.13 | this RFC, D-079 | — |
| 1 | #1870 | v0.2.13 | `sched` module with lanes, the Unix waker, B2's shared budget, `wait_hint`; correct the stale slice-cost comment at `term_buffer.rs:32-42` and bench worst-case 256-byte slices (cells written: ED/EL, IL/DL in a region, SU/SD); PTY reader and writer become `Pty` lanes; `TERM_TICK_MS` and per-terminal `DRAIN_BUDGET` go; `RUSE_SCHED=tick` kill-switch; buffer wipe trips the lane token; slicing-invariance property test; amend F-011 acceptance 3 (§ F-011 acceptance 3); fix F-011's `verify` paths (`tests/integration/pty-unix`, `conpty-windows` do not exist); update scheduler.md (what v0 builds, `NeverDrop` for producer lanes) | yes: the smallest change that removes the terminal tick |
| 2 | #968 | v0.2.13 | LSP reader becomes a bounded `LspIn` lane (B4); `LSP_TICK_MS` goes on Unix (kept elsewhere); a bench of one large diagnostics publish; task records for LSP requests (id, kind, document, base revision, cancel token) without yet sending `$/cancelRequest`; `:checkhealth` scheduler section | yes |
| 3 | #968 | v0.2.13 | worker pool (1) and completion queue; the journal base hash (T5) is its first job; `seq`-ordered drain | yes |
| 4 | #1021 | v0.2.14 | `$/cancelRequest` from cancelled LSP tasks (shipped with #1021); request deadlines (#2010, `executeCommand`). The `didChange` debounce on the `CoalesceLatest` lane and the other kinds' deadlines moved to #2362 (v0.2.15), to be measured first: the deadlines shipped there, the debounce was measured and not built | needs 2 |
| 5 | new | v0.2.14 or later | tree-sitter parse as a pool job on a `DocumentSnapshot`, cancel through `progress_callback`, result through #972's freshness rule; needs RFC-0039 slices 1 (#971, a `DocumentSnapshot` with lines) and 2 (#972, a `Stamped<Tree>` held in the TUI) | needs 3, #971, #972 |
| 6 | #1012 | per issue | the file watcher's events arrive on a `CoalesceLatest`/debounced lane (RFC-0043 slice 2, D-084) | needs 1, 2 |

Slices 1-3 make C-SCHEDULER exist for F-011 and F-014; slice 5 is the "duplicate parse coalesced, superseded
cancelled" half of INV-SCHED-1.

### Tests

- #770 and #1805 regressions pass unchanged: `pty.rs` `a_flood_fills_the_bounded_channel_and_then_blocks`,
  `term_buffer.rs` `a_drain_tick_is_bounded_by_the_byte_budget`, `..._time_budget`,
  `a_backlog_is_reported_only_while_output_stays_queued`, `pty/lifecycle_tests.rs`
  `a_child_that_never_reads_does_not_block_writes`, `queued_writes_reach_a_child_that_reads_later`,
  `fds_threads_and_children_return_to_baseline`. `frame.rs` `a_terminal_backlog_polls_without_waiting_a_tick`
  is rewritten against `wait_hint` (same assertion: a backlog means a zero wait).
- New: a property test that any split of a byte stream across passes yields the same grid; a test that three
  flooding terminals spend one B2 per pass (an injected clock); a test that a woken loop paints output
  without a key; a PTY end-to-end test that an idle `:terminal` makes no passes over 1 s (counted by a debug
  counter); LSP-in back-pressure with a scripted peer (#911).
- Latency gate (D-019): key-to-paint p99 under a `yes` flood in one and in three terminals, on 50×200 and
  100×400 grids, recorded in `spec/perf-baseline.yaml`; a bench of worst-case 256-byte PTY slices per grid size.
- `fds_threads_and_children_return_to_baseline` pins that an idle session has 2 threads (the pool worker
  starts lazily).
- #2237 ([§ Amendments](#amendments)): `sched/tests.rs` `ready_input_ends_an_armed_ingest_after_its_first_step`
  (an injected source; at most one check per 250 µs), `a_typed_key_pass_feeds_one_step`,
  `an_unarmed_or_replaying_ingest_never_polls_and_keeps_the_budget`; `session/event_loop.rs`
  `a_typed_key_marks_one_step_and_a_release_or_replayed_key_does_not` (a replay that starts clears the mark,
  a bracketed paste sets it) and `a_replay_clears_the_mark_and_keeps_the_full_budget` (with input the CTRL-C
  check read ahead), and `the_session_ingest_feeds_one_step_after_a_typed_key_and_stops_on_ready_input` (the
  session's own ingest pass on a terminal lane, armed as the loop arms it). The latency gate above covers
  both rules: re-measured 2026-12-12 (load 7-22), waker p99 2.3-4.4 ms, max 11.8 ms (`spec/perf-baseline.yaml`).

## Side effects and mitigations

- **SIGWINCH as a waker** costs crossterm a `/dev/tty` open and an ioctl per wake, with a `tput` spawn and a
  session-ending error on failure ([§ The interim waker](#the-interim-waker-sigwinch-audited)). Mitigation: at
  most one wake per pass, the kill-switch, and replacement by the own reader's wake pipe (RFC-0030, unmerged;
  not before v0.2.17).
- **Non-Unix keeps the ticks.** Windows LSP output still waits up to 100 ms; a ConPTY terminal will need a
  tick until ruse owns a Windows input reader.
- **Spurious wakes on a real resize** are harmless: a resize is already a pass.
- **The pump threads still exist**, so INV-SCHED-1's "no ad-hoc `thread::spawn`" becomes "no *unregistered*
  thread": every pump is spawned through `Scheduler::register_lane`. A grep-gate (`thread::spawn` and
  `thread::Builder` outside `sched/`, the watchdog, the reaper and command-scoped helpers) keeps it so.
- **LSP back-pressure** (B4 `NeverDrop`) can stall a server that floods ruse while the loop is stuck. That is the
  same trade #770 made for terminals; dropping LSP messages would desynchronise diagnostics.

## Rollback

Slice 1-3 are internal. `RUSE_SCHED=tick` restores the old wait and budgets for one release. A full revert
is a revert of the slice PRs; no file format, config key or protocol changes.

## Reference Invariants

- **INV-SCHED-1** — made true for v0 by slices 1-3, with the scope above; the parse half lands in slice 5.
- **INV-ASYNC-ORDER** — completions drained on the loop in `seq` order; stale ones dropped by base revision.
- **INV-QUERY-SNAPSHOT** — pool jobs read `DocumentSnapshot`s only (slice 5).
- **INV-FAIL-BOUNDED** — a stuck pump or a flooding producer costs at most B2 per pass.
- **INV-NO-GLOBAL-STATE** — scheduler state is owned by the session; only the waker flag is shared.
- **INV-TXN** — background results re-enter as commands/transactions, as today.

## Failure modes & Recovery

- **A wake is lost** (signal coalesced by the kernel): the next timer or key pass drains the lane; with
  `RUSE_SCHED=tick` the tick returns. The flag is cleared before ingest, so a wake during ingest is not lost.
- **A pump thread dies**: its lane disconnects; the consumer sees the end as today (`[Process exited N]`,
  `lsp.exited`).
- **A pool job ignores its token**: it finishes and its result is dropped as stale; the watchdog of
  scheduler.md §8 is deferred until a job can run long (slice 5).

## Security impact

None new. Bounded LSP-in removes a memory-growth path a hostile or broken server has today.

## Performance impact

Fewer passes (idle terminal ~30/s → 0); a hard per-pass ingest bound independent of the number of producers;
the journal hash reuses one worker instead of a thread per large open. Measure with the latency gate above.

## Compatibility & Migration

No user-visible format or key. `TERM_TICK_MS`, `LSP_TICK_MS` and the per-terminal use of `DRAIN_BUDGET` go.
scheduler.md is updated in slice 1 to mark which sections v0 builds (lanes, waker, budget, completions,
cancel tokens, inventory) and which stay designed-only (owner budgets, DRR, aging, degrade controller, WASM
epoch).

## Observability

`sched.lane.opened`/`closed`, `sched.task.cancelled`, `sched.completion.stale`, `sched.budget.exhausted`
(rate-limited) via `tracing`; the `:checkhealth` section of slice 2.

## Alternatives

Options A, C and D above; also "time-slice parsing on the main loop as nvim does" for slice 5 — kept as the
fallback if a worker-thread parse costs more in snapshot copies than it saves (decided by slice 5's bench).

## Rejected approaches

- **tokio (C)**: the runtime must own the loop's park point, so crossterm's read moves into it and the first
  slice is the whole I/O layer; it gains nothing for ConPTY; and it buys the wake-up B gets from a flag and a
  signal. (Its size, +121-138 KiB and 2-3 crates without `process`, is not the reason.)
- **An input-reader thread (E)**: crossterm holds its global reader lock across the blocking read, a blocked
  read cannot be interrupted for the suspend hand-over, and once fixed it is RFC-0030's reader, which needs no
  thread.
- **Amending D-018 away (A)**: leaves the ticks and lets each next producer reinvent bounds and cancels.
- **Per-producer budgets** (today's `DRAIN_BUDGET` per terminal): cost grows with the number of producers.

## Trade-offs

- B keeps two threads per terminal and per server where D would keep none. Accepted until a measurement
  shows thread count matters.
- One key per pass costs typeahead under a flood k × (ingest + frame), since #2237 k × (snapshot + one step +
  frame) for typed keys (Q8). Since #2184 typed keys already waiting hold the paint up to 8 ms: k keys cost k
  pre-frames and a frame per 8 ms.
- Non-Unix targets keep the ticks.
- The SIGWINCH waker is a borrowed mechanism. Accepted as interim; D-071 removes it.
- One shared budget can delay a quiet terminal behind a noisy one by one pass. Round-robin bounds that delay
  to one pass per lane.

## Re-evaluation conditions

- **D-071 is accepted** (RFC-0030, unmerged branch): switch the waker to the tty reader's wake pipe; then
  measure whether moving the Unix pumps into the same `poll` (Option D) is worth it.
- **Thread count matters**: more than ~8 servers or terminals in normal use, or a thread-count regression in
  `fds_threads_and_children_return_to_baseline`.
- **A plugin host, a remote session, or a second CPU-job owner**: settle the open per-owner budgets and
  fairness (scheduler.md §5, §7, §11).
- **The 8 ms budget is wrong**: the latency gate shows key-to-paint p99 above 16 ms under a flood while a
  frame stays under 1 ms, or one LSP message dispatch costs more than ~2 ms.

## Open questions

All eight were decided by the lead under the maintainer's delegation on 2026-12-09, each as this RFC
recommends, after a non-author audit re-read the code at `main` `3136846b` and probed nvim 0.12.7. The
maintainer accepted the RFC on 2026-12-09 (D-079 decided). Line numbers below are at `37dbbcef` (after #2171
split `event_loop.rs`).

1. **B2 = 8 ms total, or 8 ms per producer kind?** **Decided: 8 ms total**, shared by all lanes. *Evidence:*
   today each terminal gets its own 8 ms (`term_buffer.rs:36-39`) and `LspClient::poll` drains without a bound
   (`lsp/client.rs:176`); per-kind would allow 16 ms of ingest plus a frame, over the 16 ms key target, while
   B5's round-robin already stops a PTY flood from starving LSP. Decided by the lead under the maintainer's
   delegation, 2026-12-09.
2. **LSP-in bound: 128 MiB of frame bytes `NeverDrop`, or a frame count?** **Decided: 128 MiB of frame bytes,
   `NeverDrop`.** *Evidence:* one frame can be 64 MiB (`codec.rs:23` `MAX_FRAME_BYTES`), so a count sets no
   memory bound; the channel is unbounded today (`client.rs:91`), and dropping a message breaks the protocol.
   Decided by the lead under the maintainer's delegation, 2026-12-09.
3. **Kill-switch form.** **Decided: the `RUSE_SCHED=tick` environment variable for one release**, no
   config-schema key. *Evidence:* the diagnostic and capability off-switches are already env vars outside
   config-schema (`RUSE_NO_KITTY`, `RUSE_NO_MOUSE`, `RUSE_NO_PASTE`, `RUSE_NO_FOCUS`, `RUSE_GRAPHICS`); a key
   that lives one release is schema churn. Decided by the lead under the maintainer's delegation, 2026-12-09.
4. **Waker before D-071.** **Decided: the self-sent SIGWINCH now**, until ruse owns its tty reader.
   *Evidence:* `Resize` is a no-op pass (`event_loop.rs:683`, the catch-all arm), the size is re-read every pass (`:217`),
   `TIOCSWINSZ` is sent only from `Terminal::resize` (`term_buffer.rs:288-296`), and signal-hook 1.4.9 uses
   `SA_RESTART`; the cost is one extra `/dev/tty` open+ioctl per wake. Decided by the lead under the
   maintainer's delegation, 2026-12-09.
5. **Where the scheduler lives.** **Decided: a new `sched` module in `apps/tui`.** The acceptance PR adds a note
   to C-SCHEDULER saying where it lives. *Evidence:* D-039 keeps the core pure and IO-free, every producer is
   TUI code, and `build_stage: kernel` does not force the crate (C-CONFIG is `kernel` yet lives in
   `apps/tui/src/config/`). Decided by the lead under the maintainer's delegation, 2026-12-09.
6. **#1870's "closing a View cancels its work".** **Decided: as nvim, a terminal's job ends with its buffer,
   not its window.** *Evidence:* nvim 0.12.7 probe: after `:close` of a terminal's only window
   `jobwait([j],0)` is `[-1]` (running); after `:bwipeout!` it is `[-3]` (gone). Decided by the lead under the
   maintainer's delegation, 2026-12-09.
7. **INV-SCHED-1 wording.** **Decided: the acceptance PR rewrites the invariant's annotation** to the v0 scope
   in [§ Settling D-018's budgets](#settling-d-018s-budgets). *Evidence:* `reference-invariants.md:179-182`
   names `shell.rs` as ad-hoc background work, which the scope excludes; the invariant is what readers check,
   so a stale one contradicts D-079. Decided by the lead under the maintainer's delegation, 2026-12-09.
8. **Typeahead.** **Decided: keep one key per pass (B1); draining ready input first is a follow-up issue in
   v0.2.14.** *Evidence:* the loop paints and then reads one key (`event_loop.rs:217-233`), a replay already
   skips paints (`:517-525`), and the cost appears only under a flood (k keys ≈ k × 9 ms); changing paint
   timing is outside a scheduler RFC. Decided by the lead under the maintainer's delegation, 2026-12-09.
   Amended by #2184 ([§ Amendments](#amendments)): typed keys already waiting hold the paint up to 8 ms.

**Ordering with the sibling RFCs** (the lead's implementation order, 2026-12-09; RFC-0039 to RFC-0042 are accepted
with this one, D-080 to D-083): slice 1 lands after RFC-0040's slice 2 (the buffer lifecycle drain) where possible, so the
"wipe trips the lane token" rule is written once; slice 6 lands after slice 1; slice 4 (deadlines, #2010) lands
with or before RFC-0041's slice 2 (`lsp.request_timeout`), both in v0.2.14; slice 5 lands with RFC-0039's slice
5 (off-loop parse), after RFC-0039's slices 1 and 2.

## Changes since review

Revisions 2 and 3 answer the independent review of revision 1 (seven must-fixes) and its re-review (R1,
folded into M3 below; its nits: E's "no" moved from K1 to K9, the waker's wording and memory orderings, the
tokio size gap attributed to the test `main`s):

- **M1, no waker off Unix**: K8 now judges pumps and the wake-up separately; non-Unix keeps the ticks
  (`LSP_TICK_MS`, and a terminal tick for ConPTY) until ruse owns an input reader there; slice 2 drops the LSP
  tick on Unix only.
- **M2, the input-reader-thread waker**: added as option E and rejected on crossterm's reader lock, the
  suspend hand-over and the reader defects; the SIGWINCH audit is recorded
  ([§ The interim waker](#the-interim-waker-sigwinch-audited)), with its duration (at least until v0.2.17).
  RFC-0030 and D-071 are cited as an unmerged branch throughout.
- **M3, the latency bound**: § The latency bound re-derives K1 from the `term_scroll` bench: since #1807 a
  256-byte PTY slice is about 0.1 ms, so the slice stays 256 bytes; an LSP slice is one message, measured in
  slice 2. Worst case ≈ 8.5-9 ms plus one LSP message (corrected by #2237). (Revision 2 cut slices by scrolled cells, from the
  stale `term_buffer.rs` comment; the re-review found it, and revision 3 drops the cut.)
- **M4, tokio cost**: re-measured with the features ruse would use (`AsyncFd`, no `process`): +121-138 KiB,
  2-3 crates, no SIGCHLD listener; the blocking pool is configurable. The rejection rests on the park point,
  the first slice and K8.
- **M5, status word**: D-079 is `· open`; the README row lists open questions 7 and 8.
- **M6, one key per pass**: recorded as a divergence from scheduler.md §6 step 1, with its typeahead cost;
  open question 8.
- **M7, F-011 acceptance 3**: slice 1 amends the acceptance text to the bounded on-loop feed
  ([§ F-011 acceptance 3](#f-011-acceptance-3)).
- Also: D-039 (not D-042) for the IO-free core; the LSP-in bound counts frame bytes, the memory is a multiple;
  the pool worker starts lazily; the waker's send-then-flag order is normative; policies use scheduler.md
  §10's names (`NeverDrop`); the INV-SCHED-1 annotation conflict is named; `app/lsp_coordinator/sync_poll.rs`;
  the tokio size figures state the `main` used.

## Amendments

### #2220: a wake signals only a loop that waits (2026-12-11)

**Found** by the latency harness (#2204, `apps/tui/benches/sched_latency.rs`) on macOS: with one or three
`:terminal` windows running `yes`, the first key painted and the next one never did. Instrumented: ~110
passes/s, ~80 self-sent `SIGWINCH`/s and as many resizes read, and at every resize the tty held unread input
(a `poll(2)` probe on fd 0 said readable at 936 of 976 resizes in one run) while the key count stayed frozen.

**Cause.** The macOS PTY delivers less than a pass ingests, so the lane ran dry every pass and the 8 ms budget
never ended one: the pass cleared the flag, the next send signalled, and the `SIGWINCH` was pending while the
loop ingested and painted. A key typed meanwhile became ready after the signal, so the next poll reported both,
signal first; crossterm returned the resize and dropped the tty readiness, which its edge-triggered
registration does not report again until more input arrives ([§ The interim waker](#the-interim-waker-sigwinch-audited)).
Slice 1's claim (`sched.rs`, `Scheduler::ingest`) that "under a sustained flood no SIGWINCH is sent" held
only while the budget ended every pass.

**Rule now** (`apps/tui/src/sched.rs`, normative): (1) a pump sends; (2) it sets `pending`, then swaps
`sleeping` to false and signals only if it was true. The loop (a) clears `pending`, (b) drains; before it
waits for a key, (c) it sets `sleeping`, then reads `pending`: if set, it takes `sleeping` back (a swap) and
waits zero, unless a pump took it first (then that pump's signal is on its way and the loop blocks for it);
(d) after the wait it clears `sleeping`. (2) and (c) are each a store then a load, all `SeqCst`, so at least
one side sees the other: no wake is lost. Only the swap that takes `sleeping` signals, so there is at most one
signal per wait and none while the loop is busy.

**What it guarantees, and what is left.** No signal is pending through a pass the loop spends busy, so a key
typed during a pass is read at the next poll. Two narrow windows remain, both the race a real resize has
always had: a key that arrives in the microseconds between a signal reaching a waiting loop and the loop's
poll collecting it, and a wake that takes `sleeping` just as the wait ends for a key (its signal then lands in
the next pass). In each, the key is read with the next input. Measured on macOS (debug build, a `yes`
terminal beside an Insert window): no key stuck over 300 bursts of 10 keys at 7, 13 and 41 ms gaps; the
harness's waker cases paint every key (numbers in `spec/perf-baseline.yaml`). Only ruse's own tty reader
(RFC-0030, D-071) removes the windows: its wake pipe is not a signal.

**Not done, and why.** Draining every ready input event per pass (Q8) would not help: the key was not behind
the resize in crossterm's queue, it was unread in the tty. A self-pipe beside the tty cannot be added to
crossterm's poll, and a level-triggered `poll(2)` of ruse's own on the tty and a pipe would need its own
`SIGWINCH` handler chained ahead of crossterm's (a new direct dependency or raw `sigaction` chaining):
larger than this fix, and RFC-0030 replaces both. The 8 ms budget and one key per pass are unchanged.

### #2288: the event source is level-triggered (2026-12-18)

**Found** as a hang under load (#2070, #2288): typed keys, `:q!` included, sat unread for over 60 s until
one more byte arrived. **Cause** (confirmed): the collision #2220 narrowed but could not close. crossterm's
mio source returns `Resize` for the signal token and drops the rest of that poll's batch, and the tty's
edge-triggered registration (kqueue `EV_CLEAR`, epoll `EPOLLET`) never reports it again. A debug-build hook
that puts a wake and a key into one wait (`RUSE_DEBUG_COLLIDE_DIR`, `apps/tui/tests/pty_sched.rs`
`a_key_ready_with_a_wake_in_one_wait_is_read`) failed in each of four runs on the mio source (macOS).

**Rule now.** ruse builds crossterm with `use-dev-tty` on Unix: its other event source, which waits in
`poll(2)` (macOS: `select(2)`) on the tty and the `SIGWINCH` pipe at every wait, level-triggered. The waker,
its flag protocol and the self-sent `SIGWINCH` are unchanged; a wake and a key in one wait are both read,
the key first. Not covered: crossterm reads the tty fd blocking, so a lone partial escape sequence (`ESC [`,
`ESC O`) holds its `read` until the next byte, and a wake meanwhile is served only then (#2525, older than
#2288). The two windows #2220 left are closed by the same change, and so is a real resize's. That
source never polls at a zero timeout, so terminal events go through `apps/tui/src/terminal/events.rs`
(clippy bans the crossterm calls elsewhere; a non-blocking check waits 50 µs) and rule 1's input check
(#2237) reads the tty's `FIONREAD`, asking crossterm only while a read may have left decoded events. #2220's "Not done" weighed ruse's own
`poll(2)` beside crossterm's; crossterm's own `poll(2)` source needs no handler of ruse's. Options weighed:
scheduler.md § Waking and tty readiness. D-079 amended.

### #2237: ready input ends the ingest; the pass after a typed key ingests one step (2026-12-11)

**Found** by D-079's own trigger. The latency harness (#2204) records key-to-paint p99 of 18.0-19.8 ms under a
`yes` flood, and up to 38.4 ms on the busiest run (`spec/perf-baseline.yaml` `sched_latency`), above 16 ms.
#2205 blamed cell-writing slices, but a `yes` flood only scrolls.

**Measured** (#2237, bench profile, macOS, load 4-7). Each pass phase and each key carried timestamps on one
clock. The harness sends keys in legacy encoding, since a PTY harness answers no capability probe, so these
numbers say nothing about Release events (see Rule 2).
- One pass under a flood, at 50×200 / 100×400:
  - ingest: 8.04 / 8.06 ms (about 109 slices of 0.074 ms / about 55 of 0.14 ms). That is scroll cost, as
    [§ The latency bound](#the-latency-bound-k1-d-019) assumed.
  - the Terminal-Normal snapshot (`refresh_terminal_lines`, one terminal): 0.79 / 1.43 ms.
  - the frame: 0.10 / 0.28 ms.
  - the whole pass: about 9.0 / 9.95 ms.
- Per key at 100×400, p50 / p99:
  - waiting for the current pass to end: 4.1 / 9.9 ms.
  - the next pass: snapshot 1.43 / 1.60, ingest 8.07 / 8.14, frame 0.28 / 0.35 ms.
  - total: 14.0 / 19.8 ms.

**Cause.** The wait is `U(0, P) + P` for a pass of length `P`, not one budget:
- The loop reads a key only after the pass paints (`event_loop.rs`: `pre_frame_for`, then `paint`, then
  `post_render`, then `next_key`).
- The ingest stops only on the budget (`sched.rs`, `Scheduler::ingest`).
- The pass that paints the key first ingests a full budget (`frame_gather.rs`: `ingest_pass` inside the paint).

The p99 is about two passes. (The p50 wait is a little under `P/2`, because a macOS flood can let the loop
sleep between passes.) Cheaper slices would raise throughput without moving it, so #2205 is a cost per slice,
not this latency.

Two facts bound where the rules below act:
- Only a pass that paints ingests, because the ingest runs inside the paint. During a macro replay, `Painter::due`
  paints once per `REPLAY_PAINT` (100 ms), and passes that do not paint ingest nothing.
- `:normal` runs all its keys inside one `on_key` (`nested.rs`, `normal_pass_keys`), so it adds no passes.

**Rule now.** These rules apply in wake mode, and only once `Scheduler::arm` has run. Headless sessions, the
benches and tests that call the ingest directly never poll the tty. `RUSE_SCHED=tick` and the non-Unix ticks
are unchanged. Normative:

1. **Ready input ends the ingest.** Between steps, at most once per 250 µs of ingest, the loop asks whether
   input is ready: an event already read ahead by the CTRL-C check (`breakcheck`), or crossterm's `poll` with
   a zero timeout.
   - When input is ready, the ingest ends, after at least one step, as it does when the budget runs out.
   - Not while a replay is pending (`Session::replaying`): `next_key` takes the queued key first, so the ready
     input could not be read sooner, and the CTRL-C check's read-ahead holds every event typed during the
     replay until it ends.
   - A `poll` error also ends it; a persistent error recurs at `next_key`'s poll, which handles it as today.
   - **Liveness:** every painted pass ingests at least one step, so continuous input (a held key, an
     unbracketed paste, mouse motion) lowers the ingest to one step per pass, never to zero. At 100×400 a pass
     is about 2 ms of fixed cost, so the floor is about 500 slices/s **[inferred]**; producers block on the
     `NeverDrop` lanes meanwhile.
   - crossterm keeps an event it has parsed in its own queue for the next `read`, so the check does not lose,
     reorder or duplicate events.
   - What ends an ingest early:
     - Any event counts, including mouse motion (where any-motion tracking is on), focus reports and resizes.
       Those cost throughput only, because the loop then ignores them.
     - A scheduler wake counts too. Since #2220 that is rare: the narrow window that amendment leaves, and the
       `SIGWINCH` that the fatal-signal and stop-signal handlers send.
   - Polling every 250 µs instead of once per pass narrows #2220's window, where a signal and a key come out of
     one poll; it opens no new one.
2. **The pass after a typed key ingests one step**: one PTY slice or one LSP message, from the rotating start.
   - A typed key is marked by the session when `next_key` yields a key with `from_replay` false whose kind is
     not Release. That covers terminal input, input the CTRL-C check read ahead, a prompt answer and the
     second half of a split Alt chord. The session also marks one when `next_key` handles a bracketed paste
     (`Event::Paste`).
   - A key Release (the kitty protocol's event types, flags 3) and a key with `from_replay` true (macro
     replay) set no mark. A replay that starts clears the mark, so a typed `@q` does not cut the replay's
     first painted pass to one step.
   - The next ingest in wake mode reads and clears it. Tick mode clears it without reading it.
   - Output still queued keeps the backlog flag set, so the next pass follows at once with the full budget.
   - A replay's painted passes keep the full budget, since neither rule applies while a replay is pending, so
     a long macro under a flood does not starve the lanes even with input typed meanwhile.
3. **Unchanged:** one key per pass (B1, Q8), and the 8 ms budget for every other pass. Draining all ready
   typeahead stays with #2184; under these rules, k queued typed keys cost k × (snapshot + one step + frame).

**Bound now.** A typed key waits, at most, for:
- the rest of the current pass outside its ingest: a key typed during `pre_frame` waits for it, and a key typed
  after the ingest waits for that pass's gather, frame and `post_render`;
- or, within the ingest, up to 250 µs to the next check plus the step in flight;
- then the key itself;
- then the next pass's snapshot of each changed Terminal-Normal terminal, one step and a frame.

So it is two frames and two snapshot refreshes, plus at most two steps and 250 µs. Measured with the
prototype, which implements both rules (p50 / p99 / max):

| Case | Load | p50 / p99 / max | Note |
| --- | --- | --- | --- |
| 1_yes/50×200 | 4.3 | 1.41 / 2.47 / – ms | max not recorded |
| 3_yes/50×200 | 4.3 | – / 2.3 / – ms | p50 and max not recorded |
| 1_yes/100×400 | 4.3 → 24.8 | 5.06 / 62.4 / 143 ms | 36 keys over 16 ms; snapshot max 125 ms |
| 3_yes/100×400 | 4.3 → 24.8 | 4.58 / 42.2 / 68 ms | |
| 1_yes/100×400 | 10-12, steady | 2.6-2.7 / 4.5-7.3 / 7.7-47 ms | re-run, 3 runs of 400 keys (2026-12-12) |
| 3_yes/100×400 | 10-12, steady | 2.7-2.8 / 4.4-10.3 / 6.3-28.6 ms | re-run, 3 runs of 400 keys (2026-12-12) |

The prototype marks every key that reaches `on_key` and does not check the CTRL-C read-ahead; for the bench
(legacy keys, no replay, no prompts, no paste) that is the same as the rules above.

The load rose from 4.3 to 24.8 during the first 100×400 block. Every other run's snapshot maximum was about
3 ms, against 125 ms there. The re-run at a steady load of 10-12 (12 cores) gives p99 4.4-10.3 ms
over three runs, inside D-019's 16 ms **[measured]**. One key in 1,200 per case went over 16 ms
**[measured]**. So the first block's 42-62 ms p99 is attributed to the rising load, not to the rules
**[inferred]**. Each slow key was still painted by the second pass **[measured]**. The pass logs put the 47 ms
key in one 48 ms frame (normally 0.3 ms), and the 28.6 ms key in a 16 ms snapshot (normally 1.5 ms) plus a
10 ms frame **[measured]**: phases stretched by CPU contention, not slice cost **[inferred]**. The bound above
counts CPU time; a descheduled loop exceeds it.

For a cell-writing flood the bound is two of #2205's slices, two 1.5 ms snapshots and two frames. #2205's
idle estimate of about 4 ms a slice at 100×400 puts that near 12 ms **[inferred]**. That is inside D-019's
16 ms on an idle machine, but not under load, so #2205 stays open.

**Each half alone.** Each rule removes one of the two passes. Prototyped, measured at load 4.0-4.4, p99:

| | 50×200 | 100×400 |
| --- | --- | --- |
| Rule 1 alone | 10.2 ms | 11.8 ms |
| Rule 2 alone | 10.1 ms | 11.9 ms |

**Cost.**
- **Throughput.** The budget is not a rate cap: a pass that stops early leaves the backlog flag set, and the
  next pass starts at once. A key costs about one extra pass of fixed overhead (snapshot, gather, frame;
  about 1-2 ms at 100×400), not a budget. Measured at 50×200:
  - baseline, at 32 keys/s: 12,086 slices/s, with 89% of the loop spent ingesting;
  - prototype, at 55 keys/s: 8,962 slices/s, with 81% spent ingesting.
  - That is about a quarter less flood throughput while typing. Shorter passes run the snapshot more often,
    so #2270 reduces this cost too.
- **Polling.** A zero-timeout `poll` is one syscall per check, at most four per millisecond of ingest.
- **Back-pressure** holds: the PTY out lane is `NeverDrop`, and a producer blocks.

**Alternatives.**
- **A smaller budget**, for example 2 ms: about 1.8 ms of fixed overhead per pass at 100×400 would leave the
  ingest about half of each pass, and a key would still wait two passes.
- **Painting the key before the next ingest**, without rule 1: that is rule 2 alone, about 10-12 ms p99.
- **ruse's own tty reader** (RFC-0030): rule 1's check would become a read of its channel, and crossterm's
  `poll` would go. The rules stay; only the source of "ready" changes, and so does that of any later input
  source (a remote session's input, a plugin host).

**Tests** (added to § Tests by the implementing PR):
- With an injected "input ready", the ingest ends after its first step.
- A typed-key pass feeds exactly one step.
- A key Release and a replayed key set no typed-key mark.
- A replay's painted pass keeps the full budget, with input read ahead by the CTRL-C check pending.
- An unarmed (headless) session never polls.
- The latency gate covers 1 and 3 terminals at 50×200 and 100×400, p99 under 16 ms.

**Rollback.** `RUSE_SCHED=tick` goes back to the ticks, not to wake mode without these rules. To keep the
waker and drop the rules, revert the implementing PR.

**Left to the implementing PR.** It updates the text that describes the pass:
- `docs/design/scheduler.md` (the "Ingest budget" row);
- `spec/CONTEXT.md` (the D-079 line: "an 8 ms per-pass ingest budget … one key per pass");
- `docs/design/terminal.md` (the flood and latency lines);
- SCHED-002's notes in `spec/design-requirements.yaml`;
- the `Scheduler::ingest` doc comment;
- the `sched_latency` baseline.

**Not done.** The snapshot refresh runs every pass, once for each changed Terminal-Normal terminal: about
2.5 ms with three terminals. It is the largest cost left in the bound and is filed separately (#2270).

### #2205: a PTY slice also ends on the cells it writes (2026-12-13)

**Found** by slice 1's own bench (`term_slice`), as § The latency bound asked: since #1807 a slice of scrolls
costs about its rows' blanks, but one 4-byte `CSI 2 J` writes a whole screen, so 256 bytes of ED, IL/DL in a
region or SU/SD cost 6-9 times a scroll slice at 50×200 and 13-42 times at 100×400, and 256 bytes of DECALN
(`ESC # 8`, a `String` allocated per cell) 100-400 times. Under #2237 a key waits for up to two slices, so at
100×400 two ED slices (about 4 ms each idle) put a cell-writing flood near 12 ms idle and past 16 ms under load
(§ #2237 above).

**Rule now** (`ChunkParser::advance_slice`, `term_grid/chunk.rs`, normative): a PTY slice is still at most
256 bytes (`DRAIN_SLICE`), and it also ends once the grid's bulk operations wrote `SLICE_CELLS` (64 Ki) cells.
The grid counts the cells it erases, blanks (a scroll's or IL/DL's row), shifts (ICH/DCH), switches (RIS, the
alternate screen) or fills with text (DECALN and REP, 16 each, for the allocation); a printable counts nothing,
since it costs a byte of its own. The slice is fed in pieces that each start at an ESC and checked between
pieces, so it overshoots by at most one sequence plus the C0 controls in that piece. One sequence is at most
a screen of cells, a floor that grows with the grid (one ED at 200×800 is 160k cells); DECALN writes a screen
of text cells, counted 16 times each. **The exception is ED 3** (`CSI 3 J`), which frees the whole scrollback
in one sequence: it counts a screen-width row per scrollback row, so the rest of its slice ends, but its own
cost is bounded by `'scrollback'`, not by a screen; making it cheap is #2345. The first piece is always fed,
so a slice always progresses. 64 Ki cells is about one scroll slice at 100×400 (128 rows of 400 blanks,
51,200 cells), and plain text with its line feeds is never cut (a piece runs from ESC to ESC); this is not
revision 2's cut by scrolled cells.

**What it guarantees.** VT behaviour is unchanged: where a slice ends changes no cell (the slicing property
test now also ends slices on a cell bound of 1-300, and a grid test checks ED/EL/IL/DL/SU/SD with wide glyphs
and regions with a one-cell bound). Measured (`term_slice`, bench profile, load 190-250 on 12 cores, so
upper bounds; the ratio is to the same run's scroll slice): at 100×400 a cell-writing slice went from 13-42
times a scroll slice (DECALN about 400 times) to 0.1-3.5 times; at 50×200 to at most 1.8 times. Numbers in
`spec/perf-baseline.yaml` `term_slice`.

**Cost.** One `ChunkParser::advance` per ESC in a slice; `sgr_text` (an escape sequence every 4 bytes, no bulk
write), run back to back, read 22/12 µs after and 42/23 µs before, so no cost shows at that load.

### #2184: typed keys already waiting hold the paint (2026-12-13)

**Found.** Q8 kept one key per pass, and every pass painted, so a burst of typed keys (an unbracketed paste,
a key repeat that outruns the frames, keys typed while a command ran) paid one frame each: 200 frames for 200
keys, measured below.

**nvim** (v0.12.7, the pin, `96097f57`) [cited, probed]:
- The loop reads the next key without flushing while one is available: `state.c:59-60` (`vpeekc() != NUL
  || typebuf.tb_len > 0` → `safe_vgetc()`). Only with no input does it `update_screen()` and `ui_flush()`
  before blocking (`state.c:66-79`). `vpeekc` peeks with a zero wait (`getchar.c:2920-2929`), and `inchar`
  flushes only before a blocking or long wait (`getchar.c:3034`, `:3094`).
- A Normal-mode command still draws into the grid each time (`normal.c:1473` → `normal_redraw` →
  `update_screen`, `:1374`), so the screen state a next key reads is current. The terminal is written only on
  the `flush` event (`api/ui.c:900` `remote_ui_flush`; `tui/tui.c:1591` `tui_flush`). Insert mode skips even
  the draw while a key waits (`edit.c:1390-1394` `ins_redraw`), and the autocompletion trigger too
  (`edit.c:160`, `:537`, `:1257`).
- **No bound.** No count and no time. `'lazyredraw'` skips the draw only for keys that were not typed
  (`drawscreen.c:428-431`, `!KeyTyped`). The input buffer (~16 KiB, `os/input.c:34-38`) bounds the bytes
  queued, not the drain. Deferred events (job output, LSP callbacks, the `:terminal` refresh) run only when no
  key is available (`state.c:61`), so typeahead holds them for as long as it lasts.
- Probed on an 80x24 PTY: 200 keys written at once are one frame; `:ls<CR><CR>x` written at once has the
  hit-enter prompt take the `<CR>`, and `x` deletes on the line it was on; `50GztLx<C-f>HxMx` changes the
  same lines written at once as typed one key at a time.

**Rule now** (normative; the TUI loop, `event_loop.rs` `hold_for`, `Painter::due`):
1. **A pass holds its paint for typeahead** when all of these hold:
   - no macro replay is pending (a replay keeps its own hold, a paint every 100 ms);
   - the status message is the one the last painted frame laid out;
   - the last painted frame laid out no hit-enter or `-- More --` prompt: the next key answers it, and a
     paging key (`<Space>`, `j`, `b`) keeps it up without a new message, so the key after it needs it too;
   - input is ready, as rule 1 of #2237 reads it: the split Alt chord's key half, an event the CTRL-C check
     read ahead, or crossterm's zero-timeout `poll`;
   - less than 8 ms (B2) has passed since the last paint. This is checked first: a pass past it paints
     anyway, so it does not poll, and keys typed one at a time pay no poll.
2. **What a held pass keeps:** the timers, the pre-frame (snapshot, scroll, folds; image blocks and conceal
   counted as for a painted frame), the reparse of the focused buffer's syntax tree that the paint would do
   (the tree-aware indent reads it; the headless key path does the same), the post-render and the key.
   **What it skips:** the rest of the gather (the other highlights, the LSP sync phase), the ingest that runs
   inside it (#2237's fact: only a pass that paints ingests), the render and the terminal write.
3. **A request syncs first.** A language-server request (hover, goto, completion, `:fmt`, `:rename`,
   `:references`, `:codeaction` and its command) sends the focused buffer's change first when the server's
   copy lags it (`LspCoordinator::request_target`), as nvim flushes its pending changes before every
   request. Without it a request from a held key would go ahead of the `didChange` for the keys before it,
   at a position in text the server has not seen. The same held for a macro replay's unpainted passes.
4. **Unchanged:** one key per pass (B1), #2237's two rules for painted passes, the replay hold, and bracketed
   paste (one event, then a pass that holds only if more input waits).

**Judged against nvim.** Draining is nvim's behaviour and is right on its merits: a burst's intermediate
frames are never seen, and each costs a gather, a render and a write, plus under a flood a lane step and a
Terminal-Normal snapshot. ruse deviates in three places:
- **Bounded, where nvim is not:** a burst paints at least every 8 ms plus one pass. ruse feeds the lanes only
  in painted passes, so an unbounded drain would stall terminal and LSP output for as long as input keeps
  coming; with the bound a continuous burst still feeds them at least one step per paint. A burst that
  follows a quiet moment paints its first key at once (the last paint is more than 8 ms old).
- **A new message, or a prompt on screen, paints before the next key.** ruse decides the hit-enter and
  `-- More --` prompts while painting (`Pager`), where nvim's `wait_return` asks synchronously. The next key
  answers that prompt in both editors; ruse shows the prompt for one frame where nvim shows nothing, and
  paints once per paging key while `-- More --` is up.
- **Normal mode does not draw per key.** A held pass lays the windows out (the pre-frame), which is what a
  screen-reading key (`H`, `M`, `L`, `zt`, a scroll over wrapped lines) reads, and reparses the focused
  buffer's tree, which the indent reads; the headless key path tests run keys the same way. What a held
  pass skips (the other highlights, the LSP sync phase, the lanes) is caught up by the next paint, at most
  8 ms later, except that a request syncs its document itself (rule 3).

The other keys the issue named need no paint between them in either editor: a key that opens the command
line or a prompt (the line and the answer are session and engine state), Insert-mode completion (its
request goes out per key; its reply arrives through the lanes), and a key that waits for a character (`f`,
`r`, `m`: engine state).

**Measured** (bench profile, `sched_latency/burst_*`: 200 keys written to the PTY at once in Insert mode,
20 bursts per case; before and after built from the same tree and run minutes apart, macOS, load 205-240 on
12 cores, so the spread between runs is wide). p50 to the last key's paint, one value per run, and frames per
burst:

| Case | Before | After |
| --- | --- | --- |
| burst_0_yes/50×200 | 47-139 ms (5 runs), 199-200 frames | 18-27 ms (4 runs), p50 3-4 frames, max 10 |
| burst_1_yes/50×200 | 393-1,081 ms (3 runs), 200 frames | 48-52 ms (2 runs), p50 5-6 frames, max 22 |
| burst_0_yes/100×400 | 182-364 ms (3 runs), 200 frames | 22-58 ms (3 runs), p50 3-5 frames, max 9 |
| burst_1_yes/100×400 | 1,125-2,352 ms (3 runs), 200 frames | 96-155 ms (3 runs), p50 7-8 frames, max 30 |

The pinned nvim paints such a burst in one frame (the 80x24 probe above).

**Cost.** Keys typed one at a time find no input waiting, so their passes paint as before. What a pass within
8 ms of the last paint adds is the readiness check: one zero-timeout `poll` (a pass past it no longer polls;
the measurement below predates that). The cost is unsettled and to be re-measured on an idle machine
(#2346); the burst numbers above are provisional with it. Single keys typed into the 50×200 Insert window as
`sched_latency` types them (5-24 ms apart), first output chunk after each key, release builds alternated in
blocks of 100 keys at load 210-240: p50 1.54 / 1.96 ms before, 2.12 / 2.33 ms after, and 1.68 / 2.41 ms for a
build that polls but never holds (two runs of 400 and 500 keys). The after build matches the poll-only one,
so the difference, if real, is that syscall on an oversubscribed machine; it is within the spread between
runs. The `sched_latency` per-key cases, alternated the same way, were noisier still: one round put
`0_yes/50×200` at p50 0.89 ms before and 6.4 ms after, where earlier runs of each spread over 0.6-2.2 and
3.3-5.0 ms; re-measure on a quiet machine before reading a trend into them. A key that arrives while the pass
before it runs can wait up to 8 ms more for its paint, as part of a burst.

**Tests:** `session/event_loop.rs` `a_burst_of_ready_keys_paints_once_per_hold_and_its_last_key` (an injected
clock: frames for N waiting keys, the 8 ms bound between paints), `only_a_held_pass_skips_its_paint`,
`a_pass_holds_for_waiting_typed_keys_while_the_painted_frame_stands`; `tests/pty_sched.rs`
`a_burst_of_typed_keys_paints_few_frames_in_order` (200 keys written at once paint 1-3 frames with the hold
lifted by the debug build's `RUSE_DEBUG_TYPEAHEAD_PAINT_MS`, land in order, and a hit-enter prompt raised
inside a burst takes its next key), `a_more_prompt_takes_each_key_of_a_burst` (`<Space><Space>q` written at
`-- More --`), `a_burst_indents_by_the_tree_it_typed` (`fn f() {<CR>x` written at once indents `x`);
`lsp_coordinator/doc_sync/tests.rs` `a_request_goes_after_the_changes_no_pass_synced` (an edit, then `K`
with no pass between: the recording server reads `didChange` before hover). The `sched_latency/burst_*`
cases record the burst (provisional, #2346).

**Rollback.** Revert the implementing PR; nothing else depends on it.

## D-record draft

See `spec/DECISIONS.md` D-079 (decided, design).

## Appendix: probes

All at `main` `8ff7fbbf`, release build (`cargo build --release --bin ruse`), darwin arm64.

- **Threads, CPU and context switches**: a Python script forks ruse in a PTY (120×40) under `/usr/bin/time -l`
  with a fresh `HOME` and `RUSE_TRUSTED_WORKSPACES` set to the scratch directory, waits for the scenario to
  settle, counts threads with `ps -M`, holds 10 s and 30 s, sends SIGTERM, and reads the rusage; the 20 s rows
  are the 30 s run minus the 10 s run. Scenarios: open `a.txt`; `:terminal` (opens in Terminal mode); `a.c`
  (clangd from Xcode); `:terminal` then `yes<CR>`.
- **Quit under flood**: as above, `yes<CR>` for 3 s, then `C-\ C-n` and `:qa!<CR>`; time to `waitpid`.
- **Dependency cost**: scratch crates in a temp directory with `strip = true`, `cargo build --release
  --offline`: empty `main` (342,704 bytes); `mio` 1.2.5 `os-poll`+`os-ext` with one pipe registered (360,304
  bytes, 1.2 s); `tokio` 1.54.1 current-thread, a `main` that sleeps 1 ms: `rt,time,sync,macros` 466,448
  bytes, `rt,time,sync,net,macros` 483,568 bytes. Revision 1 measured `rt,io-util,process,time,sync,macros,net`
  with a `main` that also spawns and awaits `true`: 590,768 bytes, 5.4 s cold, 16 crates (the review got
  573,168 bytes for the same features; the `main` differed). That set is not one ruse would use (`process`
  is ruled out by K6).
- **nvim terminal job vs window** (nvim 0.12.7):
  `nvim --clean --headless -c 'terminal sleep 30' -c 'let j=b:terminal_job_id' -c enew -c 'sleep 200m'
  -c 'let r1=jobwait([j],0)[0]' -c 'bwipeout! #' -c 'sleep 300m' -c 'let r2=jobwait([j],0)[0]' ...` →
  `r1 = -1` (running), `r2 = -3` (no such job).
