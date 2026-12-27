---
doc: scheduler
project: ruse
title: "ruse Background Scheduler (C-SCHEDULER)"
summary: >
  The single central scheduler that owns ALL background work (INV-SCHED-1). Defines Task metadata,
  coalescing + supersede-cancellation for only-latest-matters work, per-service/per-plugin CPU/memory/IO
  budgets (mechanism decided, numbers open — D-018), backpressure with bounded lanes, fairness
  (starvation + priority-inversion detection, cross-workspace + per-plugin quota), load-based feature
  degradation, and how off-main-thread jobs defer results to the single-threaded deterministic executor
  (D-002) without ever mutating editor state. Numbers here are TUNABLE placeholders per D-018.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../architecture/architecture.md            # §8 async/executor, §9 performance
  - ../architecture/design-requirements.md      # §5 SCHED, §17 PERFS
  - stability-and-observability.md              # supervisors §9, cancellation, status §11
  - editing-language.md                         # house style; =/! filter tasks (D-025)
  - ../invariants/reference-invariants.md       # INV-SCHED-1, INV-ASYNC-ORDER
  - ../../spec/DECISIONS.md                      # D-018, D-002, D-001, D-019, D-034, D-079
  - ../rfc/accepted/RFC-0038-central-scheduler.md # what v0 builds
---

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->

# ruse Background Scheduler (C-SCHEDULER)

> One editor, one scheduler. Neovim's slow-with-many-plugins failure is not any single plugin — it is that
> nobody owns the *sum* of background work. `C-SCHEDULER` is the one component that sees every parse, index,
> git refresh, search, LSP request, prefetch, and plugin job, and can therefore starve none of them, drop
> the redundant ones, and never let them outrank the cursor. This doc specifies the *mechanism*; the budget
> **numbers** are deliberately open (D-018) and marked TUNABLE.

## Problem

Background work in an editor is unbounded by nature: every keystroke can trigger a reparse, every save a
re-index, every focus change a git refresh, every plugin its own ambitions. If each producer schedules its
own threads and races the main loop, three things break: (1) interactive latency collapses under load;
(2) results race the document they were computed against and get applied stale; (3) resource use is the
uncontrolled *sum* of every plugin's appetite. Neovim shows the end state — "many plugins ⇒ slow" with no
single owner to blame or throttle.

`C-SCHEDULER` is the single owner of all background work (INV-SCHED-1, D-018). It must guarantee input and
render always win, collapse only-latest-matters duplicates, bound every queue, share fairly across
workspaces and plugins, degrade feature quality (not availability) under load, and hand results back to the
single-threaded deterministic executor (D-002) without any worker ever touching editor state.

> **Code status (#891):** `C-SCHEDULER` is partly built (D-079, RFC-0038 slices 1-3), so INV-SCHED-1 is
> partly enforced: the terminals' PTY pumps and the language servers' pumps are scheduler lanes, the LSP
> requests in flight are task records, and the journal's base hash runs on the worker pool; parses are not
> scheduled yet (slice 5). See its marker in
> [reference-invariants.md](../invariants/reference-invariants.md) and [§ What v0 builds](#what-v0-builds-d-079).

### What v0 builds (D-079)

[RFC-0038](../rfc/accepted/RFC-0038-central-scheduler.md) (D-079) narrows this design for v0. The scheduler is
a `sched` module in `apps/tui` (`apps/tui/src/sched/mod.rs`), plain state the main loop owns; the core stays
IO-free (D-039). It owns **lanes**, not threads of its own: a blocking fd pump (PTY reader and writer, LSP
reader and writer) stays a std thread, spawned with a `Pump` (the session's waker and its lane's cancel
token) and registered as a lane with an owner, a direction, a bound and an overflow policy.

| Built (slice) | What |
| --- | --- |
| Lanes (1, 2) | `Pty(DocumentId)` × {ingest, egress}, owner = the terminal's buffer; `Lsp(server)` × {ingest, egress}, owner = the server (slice 2): its messages in a lane of 128 MiB of frame bytes, `NeverDrop` (the reader waits, the server's stdout fills), its writes `CoalesceLatest` |
| Wake-up (1, 2) | Unix: a pump sends, then sets a shared flag and rings the loop's doorbell only if the loop waits for a key, at most once per wait (#2220): one byte on ruse's tty reader's wake pipe (`signals::ring_loop`, RFC-0030 R4), or under `RUSE_INPUT=crossterm` a self-sent `SIGWINCH`; the wake and the tty are reported by one level-triggered wait, so neither hides the other, and no read of the tty blocks: the editor reads its own non-blocking open of it (#2525) (INV-WAKE, #2288, [below](#waking-and-tty-readiness-inv-wake-2288)); the loop clears the flag before it ingests and does not block while it is set; no tick, the loop blocks when nothing is queued and no timer is due. A language server's reader wakes the loop as a terminal's does; an exited server whose stdout is still open adds a timer for the rest of its 2 s retirement grace (#2213); a server whose stdout reached EOF while its exit is unseen adds a timer to look for the exit (and report a crash), 20 ms first and then backing off (the time since the EOF), for up to 2 s after that EOF, once per server (#773). Off Unix: the ticks stay (33 ms with a terminal, 100 ms with only a language server) |
| Ingest budget (1, 2, #2237) | 8 ms per pass shared by every lane, checked between slices (a PTY slice is 256 bytes, ended early once its escape sequences wrote 64 Ki cells (#2205); an LSP slice one message), round-robin from a cursor that advances one lane per pass, FIFO within a lane. Wake mode, once armed (the TUI loop; never headless), cuts it short after at least one step (RFC-0038 § Amendments, #2237): ready input (the CTRL-C check's read-ahead or unread bytes on the tty, `FIONREAD`, or an event crossterm already decoded after a read, asked at most every 250 µs; a failed check counts) ends the ingest, and the painted pass after a typed key (not a Release, not replayed; or a bracketed paste) ingests one step. Neither applies while a macro replay is pending. One key per pass is unchanged; a cut pass leaves the backlog set, so the next pass follows at once with the full budget |
| `wait_hint` (1) | zero while a pass left output queued, else the nearest timer, else block |
| Cancel tokens (1, 2) | tripped when the owner goes: a terminal's buffer wipe (the lifecycle drain); a window close does not end a terminal's job (nvim). A language server's lanes close when its stdout reaches EOF, or 2 s after its exit was seen while something else holds that stdout open (#2213) |
| Task records (2) | each LSP request in flight: id, kind (`lsp {method}`), document, base revision, cancel token; opened only for a request the client sent (#2248); ended by its reply, cancelled (token tripped, `sched.task.cancelled`) when its buffer is wiped (a command's, `workspace/executeCommand`, aside, #1021) or its server can no longer answer (it ended, or its client degraded, #1930), its pending request then retired as an error reply would be (#2213). The LSP coordinator holds them in a `sched::Tasks` |
| `$/cancelRequest` (4, #1021) | a request cancelled while its server can still answer is sent `$/cancelRequest` and its pending entry dropped, so its reply (a result or a `RequestCancelled` error) is dropped unseen: superseded by a newer request of its kind (completion, resolve, hover, goto; `LspKind::supersedes`), dismissed (the completion menu closed or Insert mode left), past its deadline (a command 120 s, #2010; hover, goto, code actions, formatting, completion and resolve 10 s, references and rename 30 s, #2362) or its buffer wiped (a command, `workspace/executeCommand`, aside). Reasons `superseded`, `dismissed`, `deadline`, `owner_gone` |
| `:checkhealth` (2) | a `scheduler` row (woken, or the kill-switch's tick as a WARN), one row per lane (policy, bound, bytes queued for an LSP lane) and a `tasks` row (running by kind, done, cancelled) |
| Log events (2) | `sched.lane.opened`/`closed` (kind, direction, policy or reason), `sched.task.cancelled` (kind, reason) |
| Kill-switch (1, 2) | `RUSE_SCHED=tick`, one release: the 33 ms and 100 ms ticks, the per-terminal drain budget and the drain of every server's messages in one pass, as before |
| Worker pool (3) | one worker thread (`ruse-sched-worker`), started by the first job, so an idle session keeps its 2 threads; jobs run one at a time in submission order. At most 64 jobs wait (`RejectNewest`: a refused job runs inline in its submitter). Each job is a task record of the scheduler's own (kind, document, base revision, cancel token); a wipe of its document cancels it, and a job whose token tripped before it starts is skipped. A job that panics ends the worker (no `catch_unwind`, STAB-6). The next drain notices after taking the results already queued; a job submitted before that finds the queue disconnected, is refused and runs inline in its submitter (its task ends as done), and the results queued but not drained are lost with the dead queue. Either way the jobs still in flight come back empty (the journal writer hashes itself) and the next job starts a new worker. Task ids are unique per registry (the LSP requests and the pool jobs each number from 1). First job: the journal's base hash of a large document (RFC-0023 §5), which had a thread per open |
| Diagnostics conversion (#2246) | a `publishDiagnostics` is converted on the pool, per RFC-0038 § The latency bound (one 10k-diagnostic message cost ~7 ms on the loop, plus 2-4 ms to free it). The loop matches the message's URI to the focused buffer and moves its raw params out (under 1 µs); after the pass's ingest the newest publish of the pass is one job (task kind `lsp diagnostics`) that reads the params and maps every range against the buffer's snapshot (3.4-7.6 ms on the worker, by load), and the messages the pass let go (other files, older publishes of the buffer) are freed on the worker with it. The drained result is stored only while the buffer is at the snapshot's revision (D-080 `Exact`); one whose buffer moved on is carried through the edits since to the current text (#2355), a job of its own, so the server's latest publish is not lost; a wiped buffer cancels it. Per buffer only the newest publish is stored (each publish is numbered on arrival), and a newer one cancels the older one's job. A refused conversion is not run inline (#2357): it is held, one per buffer, and handed to the pool again at the next drain. A job that never ran because its worker died goes back to the pool with the input it left (a new worker), or, for a carry, is finished on the loop within the drain's budget; one that panicked is not retried (STAB-6). The JSON decode never runs on the loop. Storing the set is ~0.1 ms |
| Completion read (#2353) | a completion reply that passes its kind's checks is read on the pool (task kind `lsp completion`), as the diagnostics conversion is: a 10,000-item reply cost ~4 ms to read and ~6-11 ms to free on the loop. The loop opens the menu on the read items when it drains the result, if the request is still the latest and its buffer in Insert mode, against the prefix typed by then (the menu shows one wake later); a newer reply cancels the older read. What completion lets go on the loop (a superseded or stale reply, a replaced or closed menu, the items an accept left) is moved to a trash that the pass hands to the pool as one job to free. A read returns its list as the pool result `Output::Completion`; the loop picks the completion jobs out by task before the diagnostics apply. The reply waits in the job's slot until the worker takes it, so a refused read, or one whose worker died before it ran, is read inline. |
| Completion queue (3) | bounded (64, `NeverDrop`: a full queue holds the worker); the worker wakes the loop after each result; the loop drains it after the lanes, in `seq` order (a result waits for every older one). A result whose task was cancelled, or whose consumer has moved on (the journal writer let that text go), is dropped as stale (`sched.completion.stale`). A risky operation's journal sync waits for a base hash still running (`Scheduler::wait`). Under the kill-switch and off Unix the tick runs while a job is in flight |
| Parse off the loop (5); watcher lane (6) | later |

#### Waking and tty readiness (INV-WAKE, #2288)

**Since RFC-0030 slice 2a (D-071)** the loop reads the terminal through ruse's own reader on Unix
(`terminal/input/reader.rs`): one level-triggered `poll(2)` (macOS `select(2)`) on the tty, a wake pipe and a
signal pipe, one read per readiness, the vendored decoder, and the escape deadline as a session timer
(`Session::poll_ms`; resolved at the timers step, `events::expire_due`). The doorbell (`signals::ring_loop`)
writes one byte to the wake pipe, so a scheduler or fatal-signal wake is never a resize and needs no event
source to exist first; ruse's own `SIGWINCH` handler writes the signal pipe, which the reader turns into a
resize (ignored while mode 2048 is on: the in-band report is the source, as nvim). `RUSE_INPUT=crossterm` is the
rollback switch (until slice 4): crossterm's `use-dev-tty` source and the self-sent `SIGWINCH`, as below. The
rest of this section is the history and the crossterm path.

The loop waits for a key and a wake in one call, crossterm's event source, so the source decides whether one
can hide the other. crossterm 0.29's default Unix source (mio) registers the tty and its `SIGWINCH` pipe
edge-triggered (kqueue `EV_CLEAR`, epoll `EPOLLET`) and returns from the middle of a poll's batch: when a
`SIGWINCH` (a scheduler wake, a fatal-signal wake or a real resize) is reported before the tty, it returns
`Resize` and the tty's readiness is gone until another byte arrives, so a typed key, `:q!` included, sits
unread (#2288; RFC-0038's #2220 amendment only narrowed the window). A deterministic test forces the
collision (`pty_sched.rs`, `a_key_ready_with_a_wake_in_one_wait_is_read`, through a debug-build hook).

**Chosen:** crossterm's other Unix source, `use-dev-tty`: it waits in `poll(2)` (on macOS `select(2)`,
through the `filedescriptor` crate, which avoids macOS `poll(2)` on character devices) on the same tty and pipe
at every wait, level-triggered, so whatever a wait leaves unread the next wait reports. One more crate
(`filedescriptor`, with `thiserror`; DEP-CROSSTERM); the wake path, the flag protocol and the event types are
unchanged. That source never polls at a zero timeout, so every terminal-event call goes through
`apps/tui/src/platform/terminal/events.rs` (`clippy.toml` bans `crossterm::event::{poll, read}` elsewhere), which asks
a non-blocking check with 50 µs instead. The ingest's input check (every 250 µs) and the typeahead paint hold
read the tty's `FIONREAD` first and ask crossterm (50 µs) only while a read may have left decoded events
behind it, so an idle check costs one `ioctl`.

**Weighed and not chosen:**
- A level-triggered check of the tty before each blocking wait, with crossterm's mio source kept: the check
  can see the unread key but nothing makes crossterm read it, since its tty edge never fires again (re-arming
  it needs its private registry; re-injecting the bytes with `TIOCSTI` can be turned off on Linux 6.2+, `dev.tty.legacy_tiocsti`); and its
  tty arm reads at most 1024 bytes per edge, which leaves the same hole with no signal at all.
- A waker off crossterm's signal path (a pipe in ruse's own `poll(2)` wait, with crossterm only reading):
  a real `SIGWINCH` still reaches crossterm's mio source, so the collision stays for resizes and fatal
  signals, and the 1024-byte hole stays.
- Patching crossterm (upstream PR or `[patch]`): declined by the maintainer for now (#2288, 2026-12-12).
- Ruse's own tty reader (RFC-0030, #1118): it would close this too, but it is the larger boundary that spike
  #1867 weighs; the source used here is crossterm's own and goes with it.

**What is guaranteed now.** When a wake and a key are ready in one wait, the source returns the key first and
the resize at the next wait, which then does not block; a key reported first no longer drops the signal
either. Linux (epoll) had the same loss: mio registers `EPOLLET` there, and crossterm runs the same
`try_read`; the `poll(2)` source is level-triggered on both kernels.

**No read blocks (#2525, RFC-0030 slice 0).** The guarantee is about the wait, and the wait is the only
place the loop blocks. crossterm's inner loop reads the tty until it decodes an event or a read returns
nothing; on a blocking fd, when the bytes ready were a lone partial escape sequence (`ESC [`, `ESC O`), that
read waited inside the decoder for the byte that would complete an event, and a wake or a resize was served
only then (on both sources). Before raw mode the terminal guard opens the terminal device again
(`ttyname(0)`, `O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC`, `st_rdev` checked) and puts that open on fd 0
(`terminal::tty::open_private`), as libuv's `uv_tty_init` does: the read returns `EAGAIN`, which crossterm's
`read_complete` takes as "nothing more" (`crossterm-0.29.0/src/event/source/unix/tty.rs:93`), and its loop
goes back to `poll`. The shell's open of the terminal (fd 1 and 2, the parent's) is never modified, so
nothing is restored on any exit; nvim instead sets `O_NONBLOCK` on that shared open and restores it, which
a SIGKILL leaks. A pty master is not reopened, and a failed reopen (a `TIOCEXCL` terminal, a removed node, a
name that now names another device) is logged as `degrade terminal tty_reopen` and leaves the blocking fd;
`RUSE_TTY_REOPEN=0` turns the reopen off at run time (the rollback, RFC-0030 § Rollback).

**A partial never costs a key (#2627, RFC-0030 R3).** Under ruse's reader a partial escape sequence resolves
as keys after the active profile's deadline from its last byte (`input.ttimeoutlen` under Vim and Native;
`emacs.read_key_delay`, at least 50 ms for two or more bytes, outside the Emacs editing keymap, and
`emacs.escape_sequence_timeout`, nil by default, inside it; at least 1 s for a reply in flight, under kitty and
for a marker prefix), and the key after it is read. The timer is one of the loop's timers, so it bounds the
wait like any other; nothing in the decoder holds a clock.

**What is not guaranteed.** Under `RUSE_INPUT=crossterm` a partial still holds its key: crossterm's parser has
no deadline, and the key after it can be lost (#2627's bug, the rollback switch's known cost).

Designed here but not built for v0: per-owner CPU/memory/IO/bandwidth budgets (§5), fairness weights, aging
and priority-inversion detection (§7), the degrade controller (§11), the WASM epoch hook (§8). The pass order
is a recorded divergence from §6 step 1: one key per pass, not all ready input first (RFC-0038 Q8). Since
#2184 a pass with a typed key already waiting holds its paint (and so its ingest), for at most 8 ms after the
last paint and only while the last painted message is still current: a burst paints about every 8 ms, not per
key (RFC-0038 § Amendments).

<!-- design-code-ack: Scheduler, LaneKey, Overflow — design ahead of code: RFC-0038's illustration is the whole v0 scheduler; slices 1-2 build the PTY and LSP lanes (`LaneKey::Lsp(server)` with a direction, as `Pty` has, for the illustration's `LspIn`) and the task records, which the LSP coordinator holds as a `sched::Tasks` rather than the `Scheduler`; slice 3 builds `pool` and the completion queue (the pool owns the queue's receiver, and the `Scheduler` keeps the pool jobs' own `Tasks` and a `seq` to task map); `live` comes with slice 4; the code also keeps the kill-switch `mode` and the pass's `backlog`. -->

## Goals

- **Total ownership.** No background work exists outside the scheduler — no per-plugin thread pools, no ad
  hoc `thread::spawn`, no nested async runtimes (INV-SCHED-1; design-requirements §5).
- **Input/render supremacy — structural, not best-effort.** User input and screen refresh are handled on the
  main loop and always outrank any background task.
- **Coalesce + supersede.** Duplicate per-document parse/index (and git-status, screen-refresh) requests
  collapse to the latest; superseded work is *cancelled*, not merely discarded (design-requirements §5).
- **Budgets.** Per-service and per-plugin CPU / memory / IO (and remote bandwidth) budgets, enforced by a
  mechanism whose numbers are tunable (D-018 open).
- **Fairness.** Detect starvation and priority inversion; share across workspaces; a per-plugin quota so one
  plugin cannot monopolize the pool.
- **Graceful degradation under load** (`full semantic index → current file → visible range`, INV-CAP-DEGRADE).
- **Deterministic hand-off.** Jobs are async producers that DEFER results to the main loop; stale results are
  dropped (INV-ASYNC-ORDER).

## Non-goals

- Not the async/event *contract* itself (that is architecture §8 / INV-ASYNC-ORDER) — this doc is the
  resource-control engine that lives under it.
- Not the transaction/undo model (D-001/INV-TXN) — the scheduler produces *requests* that flow through the
  normal transaction pipeline; it never writes documents.
- Not the supervisor/restart model for crashed services (stability §9) — the scheduler *drives* supervised
  services but restart policy lives there.
- **Not the final budget numbers.** Per-task priority/deadline/cost/budget specifics are open (D-018); this
  doc fixes the *shape* of the knobs and their enforcement, not their values.
- Not remote transport (D-031) — only the bandwidth-budget hook into it.

## Terminology

Glossary terms (Document, View, Workspace, Revision, Snapshot, Plugin) per
[spec/glossary.yaml](../../spec/glossary.yaml). New local terms:

- **Task** — one unit of background work with metadata; the scheduler's scheduling atom.
- **Job** — the actual computation a Task runs on a worker (`BackgroundJob`).
- **Owner** — the principal a Task's resource use is charged to: a core `ServiceId` or a `PluginId`.
- **Lane** — a bounded producer→scheduler channel with a fixed overflow policy (backpressure unit).
- **Class** — coarse urgency band: `Interactive` / `Background` / `IdleOnly`.
- **Completion** — a finished Job's result, queued for the main loop to drain and (if fresh) apply.
- **Degrade tier** — the current feature-quality level of a service under load.

## Invariants

Depends on (defined in [reference-invariants.md](../invariants/reference-invariants.md)):
**INV-SCHED-1** (central ownership; input/render outrank; coalesce + supersede),
**INV-ASYNC-ORDER** (deterministic executor; async results carry id+revision; stale dropped),
**INV-QUERY-SNAPSHOT** (workers read immutable snapshots, never live core objects),
**INV-CAP-DEGRADE** (degrade, don't disappear), **INV-FAIL-BOUNDED** (bound blast radius),
**INV-PLUGIN-NO-CORE** / **INV-PLUGIN-ISOLATED** (no direct core mutation; failures isolated),
**INV-TXN** / **INV-ORIGIN** (results apply as transactions with an origin), **INV-STATUS** (per-component
status), **INV-REMOTE-FIRST** (bandwidth is a first-class remote budget). This doc mints no new `INV-*`
(registry rule, D-021/D-022).

## Proposed design

### 1. Where the scheduler sits

```
 terminal reader thread ──key/paste──▶ [input lane: NeverDrop] ─┐
 file watcher / timers ─────────────────────────────────────────┤
                                                                 ▼
                                                    ┌────────────────────────┐
                                                    │  MAIN LOOP (1 thread)  │   D-002 deterministic
                                                    │  = the editor state    │   executor
                                                    │  owner. No lock.       │
                                                    └────────────────────────┘
                                submit(Task) ▲            │ drain completions ▲
                                             │            ▼ dispatch          │
                                     ┌───────────────────────────────────────────────┐
                                     │             C-SCHEDULER (main-loop side)        │
                                     │  admission · coalesce map · budgets · fairness  │
                                     │  degrade controller · lanes · completion queue  │
                                     └───────────────────────────────────────────────┘
                                                          │ hand Job + snapshot + cancel
                                                          ▼
                                     ┌───────────────────────────────────────────────┐
                                     │   SHARED bounded worker pool  (≈ N_cores-1)     │  no per-plugin pool
                                     │   + owned external procs (LSP/git) + WASM insts │  metered, not free
                                     └───────────────────────────────────────────────┘
```

The scheduler's *bookkeeping* (admission, coalesce map, budget accounting, fairness state, degrade tiers)
runs **on the main loop thread** — it is plain owned state, no `Arc<Mutex<_>>` (INV-NO-GLOBAL-STATE). Only
Job *execution* happens on worker threads. The worker pool is a single shared, bounded pool; plugins and
services do not own pools (INV-SCHED-1; architecture §9 "no duplicate per-plugin processes / unbounded
spawn").

### 2. Task metadata

```rust
/// Process-local, monotonic. Never persisted, never crosses a protocol (ID scoping, design-reqs §7).
pub struct TaskId(u64);

pub struct Task {
    pub id:            TaskId,
    pub key:           TaskKey,          // coalescing identity (§4)
    pub class:         Class,            // Interactive | Background | IdleOnly
    pub priority:      Priority,         // ordinal within class; lower = more urgent (§6)
    pub deadline:      Option<Deadline>, // monotonic Instant from the INJECTED clock (D-002/DET)
    pub cost:          CostEstimate,     // untrusted hint; actuals are metered (§5, Security)
    pub cancel:        CancelToken,      // cooperative + external hooks (§8)
    pub workspace:     WorkspaceId,      // fairness bucket (§7)
    pub document:      Option<DocumentId>,
    pub base_revision: Option<Revision>, // the revision the Job reads; stale-drop key (§9)
    pub owner:         Owner,            // budget + quota bucket (§5, §7)
}

pub enum Owner { Core(ServiceId), Plugin(PluginId) }

pub enum Class {
    Interactive, // a user is waiting: completion, hover, current-file on-type parse, search-as-you-type
    Background,  // proactive but user isn't blocked: workspace index, git refresh, prefetch
    IdleOnly,    // only when the loop is idle: full semantic index, cache prewarm, GC/compaction
}

pub struct CostEstimate { pub cpu: Millis, pub mem_peak: Bytes, pub io: IoClass }
pub enum   IoClass { None, Disk(Bytes), Net(Bytes) }   // Net = remote bandwidth (INV-REMOTE-FIRST)

pub struct Deadline(Instant);   // from Clock service; never `Instant::now()` in core (DET)
pub struct Priority(u8);        // per-class ordinal; aging (§7) computes an *effective* priority
```

Input and render carry **no** `Task` — they are not background work. They are drained by the main loop
*before* any background dispatch (§6), which is how INV-SCHED-1's "input + render always outrank background"
is made structural rather than a priority number that could be mis-tuned.

### 3. Jobs never touch editor state

```rust
pub trait BackgroundJob: Send + 'static {
    type Output: Send + 'static;
    /// Runs on a worker thread. MUST NOT reference editor state — only the snapshot in `cx`.
    /// MUST call `cx.cancel.checkpoint()?` at the documented granularity (§8).
    fn run(self, cx: &JobCx) -> Result<Self::Output, JobError>;
}

pub struct JobCx {
    pub cancel:   CancelToken,
    pub snapshot: SnapshotHandle,  // immutable, taken at submit (INV-QUERY-SNAPSHOT); carries base_revision
    pub meter:    BudgetMeter,     // charge CPU/IO as you go; also the ReDoS-style step budget (D-028)
}
```

A Job reads an immutable document/workspace **snapshot** (INV-QUERY-SNAPSHOT; architecture §3.3 "background
parsers read a snapshot"). It cannot see the text store, `View`, slotmap, or undo node (INV-PLUGIN-NO-CORE). Its
`Output` is a *value* (a parse tree, an index delta, a diagnostic set, a **transaction request**), never a
mutation. Completion hand-off (§9) is the only way that value re-enters editor state, and only through the
normal transaction/command path with an `origin` (INV-TXN/INV-ORIGIN).

Submission binds a main-loop continuation so the caller stays declarative:

```rust
// Runs on the MAIN LOOP when the completion is drained (§9). `ctx` is the editor state.
pub type OnComplete<T> = Box<dyn FnOnce(Result<T, JobError>, &mut MainCtx) + 'static>;

impl Scheduler {
    pub fn submit<J: BackgroundJob>(&mut self, task: Task, job: J, on_complete: OnComplete<J::Output>)
        -> Admission;   // Admitted(TaskId) | Coalesced(TaskId) | Rejected(Backpressure) (§4, §10)
}
```

### 4. Coalescing and supersede-cancellation (only-latest-matters)

```rust
pub struct TaskKey { pub kind: TaskKind, pub scope: TaskScope }
pub enum TaskScope { Document(DocumentId), Workspace(WorkspaceId), Global }
pub enum TaskKind { Parse, SemanticIndex, GitStatus, Search, Diagnostics, Hover, Completion,
                    Format, Prefetch, /* … non-exhaustive, owned per service */ }

pub enum CoalescePolicy {
    LatestWins,               // parse, index, git-status, screen-refresh: only the newest matters
    Debounce { window: Millis }, // collapse a watcher/keystroke storm into one submit
    Distinct,                 // every submission matters (save, run-tests, external filter =/!)
}
```

The scheduler keeps `live: HashMap<TaskKey, TaskId>` — the currently in-flight/queued task per key. On
`submit` of a `LatestWins` key:

```
if let Some(prev) = live.get(&key):
    if prev is Queued  -> replace it in place (new meta/job/continuation), keep or improve queue position
    if prev is Running -> prev.cancel.cancel(Superseded); enqueue new; live[key] = new.id
else: enqueue new; live[key] = new.id
```

This is where "cancel superseded, don't just discard" is enforced: a superseded Running task's
`CancelToken` is tripped **immediately**, so a worker mid-parse stops burning CPU at its next checkpoint
(§8) rather than finishing a result nobody will read. `Debounce` folds a burst (watcher events, on-type
edits) into a single trailing submit; the classic "unbounded parse requests for one document" anti-pattern
(architecture §8) cannot occur because the coalesce map holds at most one live task per `(kind, document)`.

### 5. Budgets (mechanism decided; numbers TUNABLE — D-018)

Every Task is charged to its `Owner`. Each owner has a `Budget`; the scheduler enforces it with **token
buckets** (rate) and **admission gates** (level):

```rust
pub struct Budget {
    pub cpu_ms_per_sec:   Millis, // token bucket: CPU-time granted per wall second
    pub mem_peak_bytes:   Bytes,  // ceiling on the owner's summed in-flight peak estimate
    pub io_bytes_per_sec: Bytes,  // disk IO token bucket
    pub bandwidth_bps:    Option<Bytes>, // remote only (INV-REMOTE-FIRST); charged on IoClass::Net
    pub max_concurrent:   u16,    // in-flight cap for this owner
}
// NUMBERS ARE PLACEHOLDERS. e.g. a "background" plugin might start at cpu=150ms/s, mem=64MiB,
// max_concurrent=2 — all TUNABLE, resolved by D-018 re-eval on F-011/F-014 real workloads.
```

Enforcement, on each dispatch decision (§6):

1. **CPU/IO rate** — a Task is eligible only if its owner's CPU (and IO, if `IoClass` non-`None`) bucket has
   tokens. The running Job's `meter.charge_cpu()` drains the bucket as it runs; when empty, that owner's
   remaining tasks stay `Queued` until refill. This throttles a hot owner without blocking others.
2. **Memory** — admit a Task only if `owner.in_flight_mem + task.cost.mem_peak ≤ budget.mem_peak_bytes`.
   Actual peak is sampled by the meter; sustained overshoot marks the owner `Degraded{Overbudget}` and
   throttles new admissions.
3. **Concurrency** — never exceed `max_concurrent` per owner and never exceed the global pool size.
4. **Bandwidth** — `IoClass::Net(bytes)` is charged against the remote `bandwidth_bps` bucket (design-reqs
   §5 "bandwidth budget in remote environments").

Cost estimates are **untrusted hints** (a plugin may lie); admission uses them for *ordering*, but the token
buckets meter **actuals**, so a lying estimate can never exceed the enforced ceiling (see Security).

### 6. The main-loop cycle: how input/render win, structurally

```
loop {
  1. DRAIN INPUT      pop all input-lane events (NeverDrop). key → command → transaction.   ── highest
  2. DRAIN COMPLETIONS pop a *bounded batch* of background completions; apply fresh, drop stale (§9).
  3. RENDER           if dirty, lower ONE coalesced frame (screen-refresh is a single pending-frame flag,
                      never a queue — a burst collapses to one paint).                       ── 2nd
  4. DISPATCH BG      refill budget buckets; admit Background tasks up to budgets + pool room; hand Jobs
                      to workers. Interactive-class tasks are admitted here too but ordered first.
  5. IDLE WORK        iff step 1 saw no input AND nothing is dirty AND no Interactive task is pending:
                      admit IdleOnly tasks; run degrade-recovery (§11).
  6. PARK             compute next wake from timers/deadlines; block on the input lane or the wake.
}
```

Because steps 1–3 always precede step 4, and because workers live on *separate* threads bounded to
`N_cores-1` (leaving the main-loop thread a core), background CPU can never preempt input handling or a
frame. `IdleOnly` work only exists in step 5 — the "idle-time vs interactive work" split is a cycle
position, not a fragile priority number.

**Ordering / fairness within a dispatch (step 4).** Eligible tasks (budget available, snapshot still fresh,
idle-gate satisfied) are ordered by:

```
(1) class            Interactive  <  Background  <  IdleOnly
(2) deadline         Earliest-Deadline-First among tasks that carry a Deadline
(3) effective prio   Priority after aging boost (§7)
(4) fairness vtime   Deficit Round Robin across (workspace → owner) as tie-break
```

### 7. Fairness: starvation, priority inversion, quotas

- **Cross-workspace + per-plugin fairness (DRR/WFQ).** Fairness state is a two-level Deficit Round Robin:
  first across `WorkspaceId`, then across `Owner` within a workspace. Each owner accrues a deficit
  proportional to its weight and spends it when its tasks run. One busy workspace or one greedy plugin
  therefore gets its *share*, not the whole pool. A **per-plugin quota** is just that plugin's DRR weight ×
  its `Budget.max_concurrent`.

- **Starvation detection (aging).** Each `Queued` task tracks `waited = now - enqueued_at`. If `waited`
  exceeds a per-class threshold (TUNABLE), its **effective priority** is boosted (aging) and a
  `sched.starvation` event is emitted with the owner/kind. Aging is bounded so a starved Background task
  eventually runs, but can never leapfrog Interactive class.

- **Priority-inversion detection.** A shared *single-flight resource* (one LSP process, one git worktree
  lock) is modeled as a serialized lane per `ServiceId`. When an Interactive task arrives for a service
  currently running a lower-priority Background task on that resource, the scheduler resolves the inversion
  by the resource's declared policy: **supersede** (if the background task is `LatestWins` — cancel it, run
  the interactive one) or **priority-inheritance** (let the background task finish but temporarily raise its
  effective priority so it can't itself be preempted by other background work). Either way a
  `sched.priority_inversion` event records it. This is the concrete answer to design-requirements §5
  "detect starvation and priority inversion."

### 8. Cancellation that actually stops computing

"A cancelled task must stop computing, not just discard its result." A `CancelToken` therefore has three
enforcement paths matched to the three kinds of worker:

```rust
pub struct CancelToken(Arc<CancelState>);          // cheap clone; shared with the running Job
impl CancelToken {
    pub fn is_cancelled(&self) -> bool;
    pub fn cancel(&self, reason: CancelReason);
    pub fn checkpoint(&self) -> Result<(), Cancelled>;  // call in hot loops; also decrements step budget
}
pub enum CancelReason { Superseded, DeadlineMissed, Shutdown, BudgetRevoked, Degraded, RevisionStale, UserAbort }
```

1. **In-process Rust jobs** (parse, index, search, regex) — cooperative. The job body calls
   `cx.cancel.checkpoint()?` at a documented granularity (per node / per line / per N match steps — the same
   step budget that bounds ReDoS, D-028). A job that never checks is a bug caught by the cancel-grace watchdog
   (below). *Shipped today, before the scheduler:* the synchronous commands that can run long on the main
   thread (a macro or `:normal` replay, a counted repeat, the `:g` marking pass, the `:s` scan, `:earlier` /
   `:later`) call the user-interrupt checkpoint `ruse_core::interrupt::breakcheck` once per step; the TUI's
   hook (`apps/tui/src/platform/terminal/breakcheck.rs`) polls the terminal for CTRL-C (`C-g` under Emacs) at most every
   20 ms, as nvim's `got_int` (#898). It is the `UserAbort` path in miniature.
2. **External processes** (LSP, git, formatters, `=`/`!` filter operators from D-025) — cancel closes stdin /
   sends the cancel request / on grace-timeout `SIGTERM` then `SIGKILL`. The process's CPU is metered and its
   slot freed. *Shipped today, before the scheduler:* the blocking shell-outs (`:!`, `:r !`, `:w !`, the
   `:{range}!` / `!` / `gq` / `=` filters, `apps/tui/src/platform/shell/mod.rs`) poll the same user-interrupt checkpoint
   while they wait; the shell runs in its own session, so in its own process group with no controlling
   terminal (`setsid`, as in nvim: a read of `/dev/tty` fails at once with ENXIO, #1837); CTRL-C sends
   `SIGTERM` to that group, then `SIGKILL` if the shell is still there after 2 s (nvim's `proc_stop` and
   `KILL_TIMEOUT_MS`), and reaps it (#855, #1748). `:!` and `:w !` then report `Interrupted`; a filter or
   `:r !` keeps what the command wrote before CTRL-C, as nvim's `do_filter` does with `'shelltemp'` on and
   off (the filtered lines are replaced by that partial output, removed when there was none, and one `u`
   restores them), and takes the interrupt as `do_filter` resets `got_int`, so a macro or `:g` running
   the filter goes on (#1747). Through a pipe, that output is exactly what the pipe holds once the shell
   is gone, taken at once by the interrupt itself (`FIONREAD`, under the lock the reader thread reads
   behind), so a starved reader thread loses nothing and a group member that ignores `SIGTERM` adds
   nothing it writes after that, as in nvim v0.13.0 (#2507). Like nvim, what such a member writes until
   the shell's exit (plus one reap poll of at most 2 ms; up to the 2 s grace when the shell traps
   `SIGTERM`) is kept; under `'shelltemp'` it is the output file as it is
   then. Neither a quiet window nor the pipe's EOF is waited for. **Deliberate improvement over nvim (#1787):** nvim stops at the shell, so a
   process in its group that ignores `SIGTERM` (`trap '' TERM`, a daemon-like helper) outlives the cancel
   (`children_kill_cb` skips a job that has exited). ruse watches the shell's exit with `waitid(WNOWAIT)`
   (Linux and macOS), returns as soon as it exits, and keeps its zombie unreaped until the 2 s grace runs
   out; then the reaper thread SIGKILLs whatever is left of the group and reaps the shell. The zombie holds
   the group id until that SIGKILL, so the signal cannot reach a reused id; a member that handles `SIGTERM`
   still gets the whole grace (`reap::end_group`). Like nvim, the wait blocks until the shell is gone, so a cancelled filter never
   races the buffer. Their output is capped (4 MiB, or 8× a filter's input), past which the command is ended
   the same way and the output reported truncated (a filter refuses it instead) (#855). The caps stay
   constants, not options: nvim has no cap at all, and an option would need the config loader, which does
   not exist yet (#1748). The wait-signal-kill-reap steps live in one helper, `apps/tui/src/platform/child/reap.rs`,
   shared with the terminal's PTY child and the clipboard tools (#1774). It signals a child only while
   `waitid(WNOWAIT)` still finds it unreaped (running or a zombie), and ruse puts SIGCHLD back to its
   default action at startup, so an ignored SIGCHLD handed down by a parent cannot make the kernel reap
   the children first (#1905).
3. **WASM plugin instances** (post-MVP, D-004/D-009) — `cancel` bumps the wasmtime **epoch** (fuel
   interruption), so a spinning guest is unwound at the next epoch boundary rather than trusted to poll.

**Cancel-grace watchdog.** After `cancel`, a task has a grace deadline (TUNABLE) to stop. If it doesn't
(ignored checkpoint / runaway process / stuck guest), the scheduler escalates: kill the process / unwind the
guest, mark the owner *misbehaving*, and hand it to the supervisor (stability §9) which applies
backoff/disable. The editor is never blocked waiting for a wedged job (INV-FAIL-BOUNDED).

### 9. Completion hand-off to the deterministic executor (INV-ASYNC-ORDER)

Workers do not call back into editor state. A finished Job pushes a `Completion` onto a bounded MPSC queue
that the main loop drains in step 2:

```rust
pub struct Completion {
    pub task_id:  TaskId,
    pub seq:      CompletionSeq,      // monotonic ordering sequence assigned at enqueue (DET/design-reqs §4)
    pub base_revision: Option<Revision>,
    pub result:   Result<Erased, JobError>,   // + the OnComplete continuation
}
```

Drain rule, on the main loop:

```
for c in completions.drain(batch_limit):     // batch_limit keeps step 2 bounded so input stays responsive
    if let Some(rev) = c.base_revision:
        if rev != document(c).revision():    // superseded by a newer edit
            drop c (stale); metric sched.completion.stale += 1; continue    // INV-ASYNC-ORDER
    run c.on_complete(result, &mut ctx)       // applies as a Transaction with an origin (INV-TXN/INV-ORIGIN)
```

Completions are drained in `seq` order (deterministic replay, D-002/DET; architecture §3.4 "stale results
are not applied"). This is the *only* place a background result influences editor state, and it is entirely
on the single-threaded executor — so no worker ever races the document (the Neovim re-entrancy trap,
architecture §8).

### 10. Backpressure: bounded lanes with fixed overflow policies

Every producer feeds the scheduler through a **lane** with a bounded capacity and a declared overflow
policy. There is no unbounded queue anywhere (design-requirements §5; architecture §8).

| Lane | Producer | Bound | Overflow policy | Rationale |
|---|---|---|---|---|
| **Input** | terminal reader | large ring | **NeverDrop** (back-pressures the tty, drops nothing; a paste is one bulk event) | key input is never lost, and a key that has arrived is read without another byte behind it (INV-WAKE, #2288), except a lone partial escape sequence, which waits for its next byte without blocking the loop (#2525; its deadline, #2627) |
| **PTY output** (built, D-079) | a `:terminal`'s reader thread | 64 chunks × 4 KiB | **NeverDrop** (the reader stops reading, the child blocks on a full PTY, #770) | a terminal's screen must not lose bytes |
| **PTY keys** (built, D-079) | the loop, for a `:terminal`'s writer thread | 64 KiB | **RejectNewest** (the keys are dropped with a notice; a grid reply silently, #1805) | a child that stopped reading never blocks the loop |
| **LSP in** (built, D-079) | a language server's reader thread | 128 MiB of frame bytes (2 × the largest frame) | **NeverDrop** (the reader waits; the server's stdout fills) | a dropped message desynchronises diagnostics and replies |
| **LSP out** (built, D-079; amended by D-085) | the loop, for a language server's writer thread | 32 MiB | ranged `didChange` frames of a document generation queue to `min(text bytes, 1 MiB)`, past which one **deferred** full text (serialized by the writer thread at pop) replaces them and takes later changes in place (RFC-0044 § 2c); a deferred text counts 0 while it backs the document's last-sent text, its bytes once orphaned; past the bound the client degrades (#1930) | a server that stopped reading never blocks the loop, and no full text is built on it |
| **Screen refresh** | render requests | 1 (a dirty flag) | **CoalesceLatest** | a burst collapses to one paint |
| **Parse / Index** | edits, watcher | 1 per `(kind,document)` | **CoalesceLatest** (LatestWins, §4) | only newest revision matters |
| **Git status** | fs events, focus | 1 per workspace | **CoalesceLatest** | latest-only |
| **Search / Completion** | typing | small | **CoalesceLatest** (query is the key) | only current query matters |
| **Logs / telemetry sink** | everything | bounded ring | **DropByLevel** (drop trace→debug→info first; keep warn/error/fatal) | never drop a failure record |
| **Generic background** | services/plugins | per-owner bounded | **RejectNewest → `Backpressure` typed error** | caller learns it's overloaded |

`RejectNewest` returns `Admission::Rejected(Backpressure)` (a typed error, INV-ERR-CLASS) so the submitter
degrades instead of blocking. Key input and failure logs are the two things that structurally cannot be
dropped; everything only-latest-matters is coalesced; everything else back-pressures with a signal.

### 11. Load-based degradation (INV-CAP-DEGRADE)

A per-service degrade tier is driven by a load controller, not by the service itself:

```rust
pub enum IndexTier { FullWorkspace, CurrentFile, VisibleRange }  // design-reqs §5 ladder

pub struct LoadController {
    tier: BTreeMap<ServiceId, IndexTier>,
    // load signals (all main-loop-observable):
    interactive_p95_ms: Millis,   // rolling p95 of Interactive completion latency
    budget_saturation:  f32,      // fraction of owners at their CPU ceiling
    queue_depth:        usize,
}
```

When load is high (interactive p95 over budget — D-019 — or sustained budget saturation), the controller
**steps each service's tier down** `FullWorkspace → CurrentFile → VisibleRange`, cancelling the now-excess
tasks (e.g. a full-workspace index task is `cancel(Degraded)`-ed; the service re-submits at `CurrentFile`).
When the loop goes idle (step 5) and signals recover, it steps tiers **back up**, with **hysteresis**
(separate up/down thresholds + a dwell time) so it doesn't flap. The feature never *disappears* — semantic
navigation still works on the visible range; it just covers less until headroom returns (INV-CAP-DEGRADE;
stability §7).

### 12. No per-plugin pools / no unbounded spawn — enforced, not requested

- Plugins and services obtain background execution **only** via `Scheduler::submit`. There is no
  `thread::spawn` in core or in a plugin host, and the WASM/process host (D-004) exposes no thread/timer
  primitive that bypasses the scheduler.
- A **dependency that spawns its own runtime or thread pool** (e.g. a crate that pulls in a nested Tokio or
  starts a rayon pool) oversubscribes cores and re-introduces nondeterminism — it *clashes* with the single
  executor. Policy (D-034): such a crate is either **wrapped behind an Adapter and driven on our shared
  pool**, or **run as an external process** with its own `Owner` budget. Nested async runtimes in core are
  forbidden; if a dep needs async IO it is driven on the one shared runtime. The dependency-gate CI (D-034
  cost types include *threads* and *native*) flags any dep that spawns, so this is caught before merge.

## Failure modes

- **Task ignores cancellation / keeps computing.** Mitigated by cooperative checkpoints with a step budget
  (§8); the cancel-grace watchdog then force-terminates (kill / epoch-unwind) and marks the owner
  misbehaving. A wedged job never blocks the editor (INV-FAIL-BOUNDED).
- **Dep spawns its own runtime/thread pool.** Adapter-or-external-process policy + CI thread-count gate
  (§12, D-034). Forbidden in core.
- **Worker panics.** Caught at the worker boundary (stability §8, panic policy); the Task becomes
  `Failed(code)`, the supervisor records + backs off/restarts (stability §9); never crosses to the main loop;
  editor keeps running (INV-PLUGIN-ISOLATED).
- **Result arrives stale** (document advanced past `base_revision`). Dropped deterministically at drain
  (§9) — designed behavior, counted as `sched.completion.stale`, not an error.
- **Overload.** Budgets saturate → degrade tier down (§11), not crash. Interactive latency stays protected
  because input/render precede dispatch (§6).
- **Deadline missed.** Task `cancel(DeadlineMissed)`; caller gets a typed timeout; degrade counter++.
- **Lane overflow.** `RejectNewest` → `Backpressure` typed error (§10); input and failure logs are exempt by
  policy.
- **Priority inversion / starvation.** Detected and resolved (supersede / inheritance / aging, §7), each with
  a log event.
- **Coalesce-map leak** (a key whose task vanished without clearing `live`). Guarded by an assert on
  completion/cancel that the key maps to the finishing id; a mismatch is an invariant violation (assert, not
  error — stability §1).

## Recovery behavior

- **Load subsides** → degrade tiers climb back with hysteresis (§11).
- **Repeatedly misbehaving owner** → supervisor disables it (stability §9); its budget/quota is reclaimed and
  redistributed to the remaining owners' DRR weights.
- **Shutdown** → `cancel(Shutdown)` broadcast; workers stop at checkpoints, external procs `SIGTERM`→`SIGKILL`
  on grace; the editor exits without waiting on background work (architecture §3.4 "background work does not
  block editor shutdown").
- **Crash** → scheduler state is process-local and fully reconstructable; nothing to persist or recover.
  After restart, services re-derive their tasks from current document/workspace state.

## Security impact

- **Resource-DoS containment.** Per-plugin CPU/mem/IO/bandwidth budgets + concurrency caps bound a buggy or
  malicious plugin's footprint (INV-PLUGIN-ISOLATED, INV-TRUST-1); it can degrade its *own* feature, not the
  editor.
- **Untrusted cost estimates.** Estimates only *order* work; token buckets meter actuals, so a lying estimate
  cannot exceed the enforced ceiling (§5).
- **No live core objects to workers.** Jobs get immutable snapshots and return values; a plugin job cannot
  reach into editor state (INV-PLUGIN-NO-CORE / INV-QUERY-SNAPSHOT).
- **Remote bandwidth budget** prevents a plugin from saturating the SSH link and starving interactive remote
  round-trips (INV-REMOTE-FIRST, D-031).

## Performance impact

- **Interactive latency is the protected metric** (design-requirements §17; D-019 p95/p99 budgets): input and
  render precede all dispatch (§6), workers leave the main-loop thread a core, and `IdleOnly` work only runs
  when nothing interactive is pending.
- **Coalescing** removes the O(edits) redundant reparses/reindexes (architecture §8/§9 "apply only the
  latest").
- **Bounded shared pool** avoids the thread explosion of per-plugin pools (architecture §9); DRR ordering is
  O(log n) per dispatch and admission is O(1) amortized.
- **Snapshot reads** keep Jobs off the main loop entirely — no lock, no blocking (INV-QUERY-SNAPSHOT).
- Benchmarks must run "with a **real plugin set**, not an empty editor" (design-requirements §17): interactive
  p95 under a saturating background index + git + LSP load is the headline gate.

## Compatibility impact

- The scheduler is an **Internal** API in the MVP (D-009); plugins reach it only through the host `submit`
  surface, never by spawning. Budget *numbers* are open (D-018) and can change without an API break —
  they're runtime config, not contract.
- Evolution is additive (INV-ADDITIVE): new `Class`/`TaskKind`/budget fields are added, not repurposed. The
  ordering rule (class → EDF → aged priority → fairness) is the stable contract; weights/thresholds are tunable.

## Observability

Task lifecycle **is** the metric/status source (design-requirements §5 "task states as metrics/status"):

```
Submitted ─▶ Queued ─▶ Running ─▶ Completed
               │  └──▶ Coalesced(into: TaskId)          Running ─▶ Failed(ErrorCode)
               └──▶ Rejected(Backpressure)              Running ─▶ Superseded ─▶ Cancelled(reason)
      Queued/Running ─▶ Cancelled(reason)
```

- **Metrics** (per `kind × owner × workspace`): queued/running gauges; wait-time and run-time p50/p95;
  counters for cancelled / superseded / stale-dropped / rejected / deadline-missed; per-owner budget
  saturation %; current degrade tier.
- **Status** (INV-STATUS): each service exposes `ServiceStatus` — `Ready` /
  `Degraded{reason: Overloaded|Overbudget}` / `Recovering` — into the Health Registry the status bar
  subscribes to (stability §11.4). Health carries **freshness** (`Index: CurrentFile, 300ms ago`).
- **Structured log events** (once, at the scheduler boundary — INV-ERR-CLASS): `sched.task.coalesced`,
  `sched.task.superseded`, `sched.starvation`, `sched.priority_inversion`, `sched.degrade`,
  `sched.completion.stale`, `sched.backpressure` — each with `owner`, `workspace_id`, `kind`, `task_id`,
  `waited_ms`, `run_ms`, `reason`.
- **Debug surface** (stability §14): `:debug scheduler` shows the live queue by class/owner, per-owner budget
  buckets, current degrade tiers, and the coalesce map — so "why is indexing slow?" is answered by
  inspection, not guesswork.

## Test strategy

- **Determinism/replay** (D-002/DET): with the injected clock and a seeded fairness/DRR state, task dispatch
  order and completion drain order are reproducible; a recorded event log replays to the same scheduling
  trace.
- **Property tests** (against invariants): coalescing keeps exactly the latest per key; every superseded task
  is `Cancelled` before its supersessor completes; a stale completion is never applied (INV-ASYNC-ORDER); no
  Job produces effects after `checkpoint()` returns `Cancelled` (cancel actually stops work).
- **Fault injection** (design-requirements §18): a job that ignores cancellation ⇒ watchdog escalates within
  grace; a dep that spawns a runtime ⇒ CI gate fails; overload ⇒ degrade ladder steps down then recovers with
  hysteresis; plugin panic ⇒ isolated + supervised.
- **Fairness/starvation**: N workspaces × M plugins saturating the pool ⇒ each owner's throughput within its
  weighted share; every Queued task's wait time bounded by the aging threshold.
- **Latency gate** (D-019): interactive p95/p99 under a real background load stays within budget on the fixed
  CI machine.

## Migration strategy

- **v0 (D-079, RFC-0038):** slice 1 makes the PTY pumps lanes, replaces the terminal tick with the wake-up
  and the per-terminal drain budget with the shared one, behind the `RUSE_SCHED=tick` kill-switch for one
  release; slices 2-6 follow ([§ What v0 builds](#what-v0-builds-d-079)).
- Land the mechanism now with **conservative fixed budgets** and a **single-worker fallback** flag; no MVP
  feature exercises the scheduler heavily (D-018 — first real users are post-MVP F-011 index / F-014 git /
  F-015). Ship a **kill-switch** that disables all `IdleOnly` work and pins every service to `CurrentFile`.
- Tune budgets and fairness weights against F-011/F-014 real workloads (D-018 re-evaluation), then promote the
  numbers from placeholders to defaults. The API shape (Task metadata, lanes, ordering rule) is stable across
  this; only the constants move.

## Alternatives

- **Per-service / per-plugin thread pools with a global semaphore.** Simpler to write, but no single owner
  sees the *sum*; fairness and coalescing become per-pool and can't be reasoned about globally. Rejected —
  violates INV-SCHED-1.
- **A general async runtime (Tokio) as the scheduler.** Gives spawning and IO for free, but its work-stealing
  scheduler is not deterministic, offers no per-owner CPU/mem budget or coalescing, and re-introduces the
  re-entrancy race the deterministic executor exists to avoid (architecture §8). We instead run one bounded
  pool + a deterministic main loop, and drive any async-IO dep on a single shared runtime.
- **Priority as a single global number (no classes).** One mis-tuned number could let background work outrank
  input. Rejected in favor of the structural class ordering + main-loop cycle position (§6), so input/render
  supremacy cannot be tuned away.

## Rejected approaches

- **Discard-on-supersede without cancel.** Lets a superseded parse run to completion and waste a core.
  Rejected: supersede *cancels* (§4/§8) — design-requirements §5 is explicit that the result-discard is not
  enough.
- **Workers mutate editor state under a lock.** Compiles, wrecks determinism and invites stale-result races
  (architecture §8, the Neovim trap). Rejected: workers read snapshots and defer via the completion queue
  (§9) — INV-ASYNC-ORDER / INV-QUERY-SNAPSHOT.
- **Unbounded queues with "we'll debounce later".** The exact accumulation failure INV-SCHED-1 forbids.
  Rejected: every lane is bounded with a declared overflow policy (§10).
- **Locking the budget numbers now.** Would stabilize unvalidated constants against D-018/D-010/APIX.
  Rejected: mechanism decided, numbers TUNABLE until real load exists.

## Trade-offs

- A central scheduler is more machinery than "just spawn a thread" and puts one component on the critical
  path of all background work. Accepted: it is the only place that can enforce input supremacy, coalescing,
  budgets, fairness, and deterministic hand-off *together* — the whole point of D-018/INV-SCHED-1
  (Architecture > Code).
- Cooperative cancellation asks every Job to poll checkpoints. Accepted: it's the only *safe* way to stop
  in-process CPU (you cannot safely kill a Rust thread mid-computation); the watchdog covers the ones that
  don't cooperate.
- Snapshots cost memory and a copy-on-write discipline. Accepted: it is the price of keeping workers off the
  main loop and results race-free.

## Open questions

- **Budget/priority/deadline numbers** (D-018): per-class CPU/mem/IO/bandwidth defaults; aging thresholds;
  degrade up/down hysteresis and dwell — all pending F-011/F-014 workloads.
- **Cost-estimate calibration**: whether estimates are learned (rolling actuals per `kind`) or declared, and
  how much they may bias ordering before actuals correct them.
- **Fairness granularity**: DRR across `(workspace, owner)` vs `(workspace, owner, kind)` — does a plugin's
  interactive vs background work need separate shares?
- **Interactive deadline source**: what sets the `Deadline` for an LSP completion/hover round-trip
  (frame-budget-derived vs fixed)?
- **`=`/`!` external-filter operators** (D-025 open): they run as `Distinct` external-process tasks — confirm
  their budget owner (the editing core vs a filter service) and their interaction with the single-transaction
  rule.
- **WASM epoch granularity** (post-MVP, D-004): epoch tick interval vs cancel latency vs overhead.

## Reference Invariants

This doc depends on (defined in [reference-invariants.md](../invariants/reference-invariants.md); not
redefined here):

> **Code status (#891):** INV-PLUGIN-NO-CORE, INV-PLUGIN-ISOLATED and INV-STATUS are not yet enforced in
> code; INV-SCHED-1 (RFC-0038 slices 1-3, all but the parse half) and INV-ERR-CLASS are only partly enforced. See their markers in
> [reference-invariants.md](../invariants/reference-invariants.md).

- **INV-SCHED-1** — all background work is centrally owned; input/render outrank background; duplicate
  per-document parse/index coalesced and superseded requests cancelled. (§1, §4, §6) — budget *specifics*
  open per D-018.
- **INV-ASYNC-ORDER** — single-threaded deterministic executor; async results carry id + revision; stale
  results dropped. (§6, §9)
- **INV-QUERY-SNAPSHOT** — workers read immutable snapshots, never live core objects. (§3)
- **INV-CAP-DEGRADE** — features degrade under load, they don't disappear. (§11)
- **INV-FAIL-BOUNDED** — a wedged/failed task is bounded; the editor is never blocked. (§8, Failure modes)
- **INV-PLUGIN-NO-CORE** / **INV-PLUGIN-ISOLATED** — no direct core mutation; worker/plugin failures isolated.
  (§3, §8, Failure modes)
- **INV-TXN** / **INV-ORIGIN** — background results re-enter state only as transactions with an origin. (§9)
- **INV-STATUS** — per-service scheduler status feeds the Health Registry. (Observability)
- **INV-REMOTE-FIRST** — remote bandwidth is a first-class budget. (§5)
- **INV-NO-GLOBAL-STATE** / **INV-ERR-CLASS** — scheduler bookkeeping is owned main-loop state, no global
  mutex; backpressure/overflow surface as typed errors. (§1, §10)

Related decisions: **D-018** (scheduler owns all background work; budgets open), **D-002** (deterministic
executor), **D-001** (transaction-only mutation), **D-019** (latency budgets gate CI), **D-034**
(dependency policy: no rogue runtimes), **D-028** (step-budget cancellation), **D-025** (`=`/`!` filter tasks).
