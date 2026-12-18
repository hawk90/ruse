---
doc: rfc
project: ruse
title: "RFC-0050: Stop a language server without blocking the loop"
summary: >
  Every language-server stop inside a session (`:lsp stop`, `:lsp restart`, `:lsp disable`, `M-x
  eglot-reconnect`, `:untrust`, and the retirement of a server that ended) runs the blocking
  `lsp::client::stop` on the loop's thread. With a server that ignores `shutdown` the screen stays up,
  unpainted, and typed keys wait: measured at 0.51 s and 0.71 s, with a 2.9 s worst-case bound. This RFC
  makes the stop a non-blocking state machine that the loop drives. The `shutdown` reply arrives through
  the server's existing ingest lane, and each grace is a timer in `wake_ms`. A kind's new server is started
  only after its old process has ended or been given up on, because D-087 allows one live process per
  kind and lanes are keyed by kind. `:untrust` cuts the server off at once, and its process lives no
  longer than it does today. The quit path of #2421 finishes any stop still in flight, after the terminal
  is restored. Records D-092 (proposed).
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/lsp.md
  - ../../design/scheduler.md
  - ../../design/render-and-frontends.md
  - ../../invariants/reference-invariants.md
  - ../../../spec/DECISIONS.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0045-language-server-workspace-folders.md
  - ../accepted/RFC-0046-language-server-supervision.md
  - ../accepted/RFC-0049-invariant-choke-points.md
  - ../proposed/RFC-0006-remote-runtime.md
---

# RFC-0050: Stop a language server without blocking the loop

- **Status:** proposed
- **Author(s):** design agent for #2528 (Claude Opus 5.5), for the maintainer
- **Created:** 2026-12-18
- **Decision link:** D-092 (proposed; not yet in `spec/DECISIONS.md`)
- **Issue:** #2528 (milestone v0.2.16). It builds on #2421 (branch `fix/2421-quit-teardown-order`, not yet
  on `main`) and on #1016 and #2361.
- **Kind:** a fix of an existing rule, not a feature (the feature freeze holds). The rule comes from
  #2421: *the user never stares at a frozen screen while the editor does slow work.*

## Summary

`lsp::client::stop` (`apps/tui/src/lsp/client.rs:1146`) stops a server in these steps:
1. It sends `shutdown` and waits up to `SHUTDOWN_GRACE` (500 ms) for the reply.
2. It sends `exit`, closes the writer, and waits up to `writer::FLUSH_GRACE` (100 ms) for the flush.
3. `process::end_all` ends the process group: `EXIT_GRACE` (100 ms), then `SIGTERM` and `TERM_GRACE`
   (100 ms), then `SIGKILL` and a reap bounded by `reap::KILL_GRACE` (2 s).
4. It joins the reader thread, bounded by `READER_GRACE` (100 ms).

Every step sleeps on the calling thread. On quit, #2421 moves that wait after the terminal restore. Every
stop inside the session still runs it on the loop's thread.

This RFC splits `stop` into a non-blocking state machine, `ServerStop`, that the loop drives:
- **The reply** arrives on the server's ingest lane, whose pump already wakes the loop.
- **Each grace** is a deadline that the loop's timer takes from `LspCoordinator::wake_ms`.
- **Each process step** is a signal or a reap that does not wait.
- **The old blocking API** is kept as a loop over the same machine. Quit, `Drop` and panic unwinding use it.

A kind whose old server is still stopping does not spawn a new one until that stop is done. This keeps
D-087's "never more than one live process per kind", and its lanes close before the new ones register under
the same `LaneKey::Lsp(kind)`.

`:untrust` cuts the server off in the same pass. From then on the editor writes only `shutdown` and `exit` to
it, and nothing the server sends reaches a buffer or the screen. The process is ended within the same bound
as today.

## Motivation / Problem

### The rule and the evidence

A server that answers `shutdown` costs almost nothing to stop. A server that does not answer it freezes the
editor. Measured on 2026-12-18 with `target/debug/ruse`, a debug build of `main` from 2026-12-15 that
already has #1016 and #2395 but not #2421. A Python PTY driver answered DA1 and set the window to 24×80.
After the stop command it typed `iZQXW` in the same write and timed how long `ZQXW` took to appear on the
screen. Each row was run twice, and the two runs agreed to within 7 ms.

| Server behaviour | `:echo 1` | `:lsp stop` | `:lsp restart` | `:untrust` |
| --- | --- | --- | --- | --- |
| answers `shutdown` | — | 0.010 s | 0.013 s | — |
| ignores `shutdown`, exits on `exit` | 0.005 s | 0.51 s | 0.51 s | 0.51 s |
| ignores `shutdown`, `exit`, EOF and `SIGTERM` | — | 0.71 s | 0.72 s | 0.71 s |

The worst case is not measured. A process that `SIGKILL` cannot end (uninterruptible sleep) adds
`reap::KILL_GRACE` (2 s). That gives the bound already recorded in RFC-0046's blocking-cost amendment: about
2.9 s, with the 100 ms reader join included.

During the wait nothing is painted. The typed keys are not lost: they wait in the tty and are taken in once
the stop returns.

### Why the stop is synchronous today (premise)

The blocking stop was not chosen for its own sake. Each piece of today's code that it serves is a reason a
naive "fire and forget" would be wrong. That is why the options below are judged against them.

1. **It was the destructor.** `LspClient` stopped its server in `Drop` (`client.rs:1306`; docs/design/lsp.md:
   "Drop = shutdown/exit + reap + join"). #1016 added the bounded `shutdown` wait and `stop_all`, so that N
   servers share one grace. The stop is synchronous because a destructor is.
2. **One live process per kind, and lanes keyed by kind.**
   - RFC-0046's Reference Invariants (D-087) say: "There is never more than one live process per kind".
   - RFC-0046 also says *K*'s old lanes are closed before its new lanes register.
   - `LaneKey::Lsp(&'static str)` (`sched.rs:246`) is the kind, with no generation.
   - `register_lsp` (`sched.rs:484`) and `close_lsp` (`sched.rs:605`) work by kind.

   The restart is correct today only because `retire_together` returns after the old process has been reaped
   and its lanes closed (`supervisor/command.rs:271-284`). The next pass's `spawn_server`
   (`sync_poll/sync_phase.rs:245`) then registers fresh lanes.
3. **#2361: a lane closes only after its stop.** A closed egress lane's writer thread drops what is still
   queued, so `shutdown` and `exit` would never be written. `retire_client` (`supervisor.rs:346`),
   `retire_together` and `revoke_trust` (`trust.rs:69`) all close the lanes after the stop returns.
4. **`:untrust` must take the server away (#2005, RFC-0046 R10, INV-TRUST-1).** The doc of `revoke_trust`
   says: "a server runs workspace code on its own, so refusing its requests alone would not stop it". The
   blocking stop gives a simple guarantee: when `:untrust` returns, the process group has been ended.
5. **Quit must leave no server behind (#1923).** Ruse ends each server's process group before it exits. On
   the #2421 branch, `event_loop::teardown` restores the terminal and then calls
   `LspCoordinator::stop_servers()`. The `Drop` of the coordinator is the fallback for a panic's unwind
   and for headless sessions.
6. **The process registry.** `process::LIVE` holds each server's group until `end_all` reaps it. Suspend
   (`SIGTSTP`/`SIGCONT`) and the fatal-signal watchdog (`SIGHUP`) reach a server through that registry.

### Sites (every one, fenced files included)

Callers of `lsp::client::stop_all`. `lsp::process::stop_all` is a different function: it forwards
`SIGTSTP` for a suspend and is out of scope.

| # | Site | Reached from | What it relies on |
| --- | --- | --- | --- |
| S1 | `supervisor/command.rs:280` `retire_together` | `restart_kinds` (`:107`) ← `restart_cmd` (`:58`) ← `:lsp restart` (`session/ex_line.rs:679`) and `M-x eglot-reconnect` (`session/emacs_files.rs:170`); `stop_kinds` (`:255`) ← `stop_cmd` (`:132`, `:lsp stop`) and `disable_cmd` (`:162`, `:lsp disable`) | old process gone before the next pass's spawn (2); lanes closed after the stop (3) |
| S2 | `trust.rs:92` `revoke_trust` | `session/config_apply.rs:83` `change_config_trust(false)` ← `:untrust` | process ended on return (4); lanes after the stop (3); a later `:trust` spawns fresh (2) |
| S3 | `lsp_coordinator.rs:552` `Drop for LspCoordinator`; on the #2421 branch, `stop_servers()` called by `event_loop::teardown` | quit, a fatal signal, an I/O error, a panic's unwind, a headless session | no server outlives the editor (5); runs after the terminal restore (#2421) |

Callers of `LspClient::drop` on a client that was not stopped (the `Drop` runs `stop`):

| # | Site | Reached from | Cost today |
| --- | --- | --- | --- |
| S4 | `supervisor.rs:357` `retire_client` (`drop(client)`) | `settle_ends` (`supervisor.rs:322`) in `end_pass`, for a server that crashed or exited | about 0-100 ms. The process has already exited, so `end_all`'s exit wait returns at once and the zombie leader is reaped at once. Then the group gets its `SIGTERM`/`SIGKILL` and the reader join waits up to 100 ms. Up to 2 s more if a helper's reap stalls. |
| S5 | `stop` itself, through `Drop` after `stop_all` | every client that `stop_all` stopped | none (`stopped` is set) |
| S6 | a coordinator's `lsp` map dropped by a panic's unwind or a test | panic, unit tests | the panic hook has already restored the terminal (#866) |

The issue lists `retire_client`. It covers S4, and it is the only in-session site where the server is
already gone.

Paths that depend on the server being **fully gone when the call returns**:
- **The restart's spawn order** (`restart_kinds` → `Recovering { due: now }` → `restart_due` →
  `spawn_server`). It relies on premise 2.
- **`:lsp stop`/`:lsp disable` followed by a load of a file of the kind.** RFC-0046 R6c starts a `Stopped`
  kind again on the next sync.
- **`:lsp enable` after `:lsp disable`.** `enable_kind` (`command.rs:233`) calls the kind idle when
  `!self.lsp.contains_key(key)`. A stopping client that is no longer in the map would look idle and be
  spawned over.
- **`:untrust` then `:trust`.** `grant_trust` clears the gate, and the next sync spawns.
- **The lanes' close after the stop** (premise 3), at S1, S2 and S4.
- **The quit teardown on the #2421 branch.** `stop_servers()` then `drop(s)`. `cli::run` then calls
  `pty::finish_reaping()` and exits. Nothing after `stop_servers()` waits for a server.
- **Suspend and the watchdog** through `process::LIVE` (premise 6). A server stays registered until it is
  reaped.
- **Tests.**
  - `STOP_BATCHES` (`client.rs`) counts the batches of each synchronous stop.
  - `supervisor/tests.rs`, `supervisor/lifecycle_tests.rs`, `supervisor/command/tests.rs`,
    `folder_tests.rs`, `doc_sync/tests.rs`, and the `revoke_trust` test in `lsp_coordinator.rs:3911`
    assert on the state right after the call.
  - The PTY tests are `pty_lsp_restart.rs`, `pty_lsp_trust.rs` and `pty_lsp_faults.rs`.

Paths that do **not** depend on it:
- **The root and folder bookkeeping.** `detach_client` (`supervisor.rs:366`) copies the folder list into
  `Supervised.folders` and the open documents into `reopen` before any stop. `revoke_trust` clears
  `file_trust`, `doc_roots` and the supervised folders itself. The new client's `initialize` carries the
  copied list (RFC-0045, D-086). None of this reads the old process.
- **Failing requests, cancelling tasks and clearing diagnostics.** These are done by `detach_client` before
  the stop.
- **The `lsp.stopped` log record.** It moves later in time, and its content does not change.

## Evidence from nvim v0.13.0 and Emacs 31.1 (evidence, not authority: D-088)

The pin is `spec/parity/upstreams.yaml` (nvim `16d7f018`, v0.13.0). The local `nvim` is v0.13.0, and Emacs is
31.1. Source lines refer to `runtime/lua/vim/lsp/client.lua` and `lsp.lua` of the pinned runtime.

| # | Behaviour | How known | Judgement |
| --- | --- | --- | --- |
| N1 | `Client:stop` is asynchronous: typed text echoes about 15 ms after `:lsp stop`, and nothing is printed. | probed in the #2421 review (`client.lua:931-969`) | **Adopt.** Ruse's stop becomes asynchronous and stays silent on success, as `:lsp stop` already is. |
| N2 | With the default `exit_timeout=false`, a server that ignores `shutdown` keeps running until nvim quits. Even then nvim does not kill it (a detached group). | probed in the #2421 review | **Reject.** Ruse ends a stopped server's group within the bounded escalation, inside the session too (#1923, #1016). A server the user stopped should not keep running workspace code and holding memory and locks for the rest of the session. The shutdown grace still gives a server time to finish its writes, which is nvim's own concern (`client.lua:923`: "Forcing shutdown while a server is busy writing out project or index files can lead to file corruption"). |
| N3 | `:lsp restart` starts the new client only from the old client's exit handler, so a server that never exits is never restarted. | probed in the #2421 review (`client.lua:976-990`, `_handle_restart` run from the exit handler at `:1559`) | **Adopt the order, reject the consequence.** The new server starts only after the old process ends. Ruse's escalation always ends the stop: by the process's exit, by its reap after `SIGKILL`, or by giving up after `KILL_GRACE`, the case where the zombie leaks, as today. So a restart is late by at most the stop's bound and never lost. |
| N4 | A stopping client is never reused. A buffer of the same filetype opened during the stop starts a **second** server process while the first still runs. | **probed here.** A Python server that ignores `shutdown`; `:lsp stop fake`, then `:edit b.fake`: two server pids alive at once. Source: `lsp.lua:124`, `reuse_client_default` skips `client:is_stopped()` | **Reject.** D-087 allows one live process per kind, and lanes are keyed by kind. In ruse the new server of a kind waits for the old one's stop to finish. |
| N5 | A second `stop()` on a stopping client force-stops it (`rpc.terminate()`). `:lsp stop` still lists a stopping client (`get_clients` gives 1), so typing `:lsp stop` again kills it. | **probed here.** After the second `:lsp stop fake` the first server's pid was gone, with neither `exit` nor EOF in its log. Source: `client.lua:943-950` | **Adopt (Q3).** A second `:lsp stop`, `:lsp disable` or `:lsp restart` on a kind whose server is stopping skips the rest of its shutdown grace: `exit` goes out at once and the escalation follows. This gives an impatient user a key that works, where E5806 would say the server is not there. |
| N6 | At quit, with a numeric `exit_timeout` over 100 ms, nvim shows "Waiting Ns for LSP exit (Press Ctrl-C to force exit)" while it waits. | source only (`lsp.lua:1180-1212`). Not probed: it is not adopted, and quit is #2421's | Noted. #2421 restores the terminal before the wait instead. |
| E1 | Emacs 31.1 Eglot: `eglot-shutdown`, and so `eglot-reconnect`, is **synchronous**. It prints "Asking SERVER politely to terminate", waits up to 1.5 s for the reply, then `jsonrpc-shutdown` waits for the process. | **probed here** in `emacs --batch -Q`: with a server that ignores `shutdown`, `eglot-shutdown` returned after 2.12 s with the process dead. Source: `eglot.el:1437-1460`, `:1712-1723`. Redisplay during the wait in an interactive frame was not probed. | Eglot is option B's shape. Ruse's Emacs profile reaches the same coordinator code as the Vim profile (`EglotReconnect` → `restart_cmd`), so it takes this RFC's asynchronous stop. This is better than vanilla (RFC-0017) and is recorded as a deviation from Eglot. |

The probe scripts are not committed (they are probes, not oracle fixtures). The nvim probe is a headless
`luafile` that configures `vim.lsp.config('fake', …)`. The server is a Python stdio server that logs every
method and its pid. The Emacs probe runs `eglot` on the same server in `--batch`.

## Decision criteria (fixed before the options)

1. **The rule.** No in-session stop leaves the loop blocked on an unpainted screen. Keeping the loop
   responsive is better than painting a wait.
2. **No weaker guarantee.** After `:untrust` the server is cut off at once, and its process lives no longer
   than it does today. A restart never runs two processes of a kind at once. Quit still leaves no server
   behind.
3. **The invariants.** INV-WAKE, INV-REPAINT and INV-CHILD are not weakened, and INV-SCHED-1 gets no new
   unregistered thread.
4. **Testable by events.** Each guarantee is proved by an order of events, an injected clock (RFC-0046 R11)
   or a held reply. Wall time is never the evidence.
5. **Size.** The change fits v0.2.16 next to #2421, in a small number of slices, and is reversible.

## Options

### (A) The loop drives a non-blocking stop

`stop` becomes a state machine, `ServerStop`, that owns the clients it stops. Its phases:

```text
Asking   { shutdown id, until: now + SHUTDOWN_GRACE }   -- `shutdown` queued (or `exit` alone if not ready)
Flushing { until: now + FLUSH_GRACE }                   -- `exit` queued, writer closed
Ending   { step: Exit | Term | Kill, until }            -- EXIT_GRACE, then SIGTERM + TERM_GRACE, then SIGKILL + KILL_GRACE
Joining  { until: now + READER_GRACE }                  -- the reader thread is checked, never joined blocking
Done
```

The record moves on when one of these arrives:
- the reply, through the server's ingest lane, whose pump already wakes the loop (INV-WAKE's proven path);
- the end of a grace, through `ServerStop::next_deadline()`, which `LspCoordinator::wake_ms` adds to the
  loop's timer (`Session::poll_ms`, `session/frame.rs:740`);
- the leader's exit, found by `reap::peek` at the next deadline (polling as `exit_poll` does; a wake on
  `SIGCHLD` is RFC-0046's follow-up).

`step(now)` never sleeps. `end_pass` steps every record. `take_one` sends a stopping kind's lane traffic to
its record. That traffic is handled as `shutdown_settled` handles it today:
- the reply is noted;
- a `workspace/applyEdit` is declined (`applied: false`, "the language server is being stopped");
- any other request is answered as `take_one` answers it;
- a notification is dropped.

The record holds its lanes open and closes them when it reaches `Done` (#2361 kept).

`stop_all` and `LspClient::drop` stay blocking. They run the same machine with `sleep` until the next
deadline, so the quit, the unwind and the tests share one escalation.

**The restart order.** `spawn_server`, the only spawn site, refuses kind *K* while a record of *K* is not
`Done`. The kind keeps its state (`Recovering { due }`, or `Stopped`, which a later load restarts), and the
pass after `Done` spawns it. `enable_kind`'s idle check counts a stopping record as not idle. So:
- the new server starts after the old process exits, as N3;
- when the old process never exits, the new server starts when the stop gives up on it, which N3 never
  does;
- there are never two processes of *K* (D-087), and *K*'s old lanes close before its new ones register
  (RFC-0046).

The delay is the stop's own cost:

| Old server | Restart delay |
| --- | --- |
| answers `shutdown` | about 0 |
| ignores `shutdown` | about 0.5-0.8 s |
| survives `SIGKILL`'s delivery | about 2.9 s at most |

**What `:untrust` guarantees at once,** before the command returns, in the same pass:
- `trusted = false`, and every piece of coordinator state for the servers is gone (as today).
- Every client is detached into a record. Nothing but `shutdown` and `exit` is written to it again: the
  record owns the client privately, so no other code can reach it (the choke point).
- Nothing the server sends reaches a buffer, a diagnostic or the screen: edits are declined and notifications
  dropped.
- No server spawns while the workspace is untrusted. After `:trust`, each kind spawns only once its old
  record is `Done`.
- The process lives at most the stop's bound, the same bound as today. Q2 asks whether `:untrust` should
  skip the 500 ms shutdown grace.

**Quit (#2421).** `stop_servers()` moves every live client into a record and finishes every record, old and
new, with the blocking driver after the terminal restore. A record that is already past its shutdown grace
does not wait again. Stops that overlap share each grace, as #1016's batches do now.

**Per-axis effects of (A):**

| Axis | Effect |
| --- | --- |
| INV-WAKE | No new wake source. The reply comes on an existing lane, and the graces are timers in `wake_ms`, like #2010's deadlines and #773's `exit_poll`. A stop adds a handful of timer passes, about 5 over its life, and one pass per message. |
| INV-REPAINT | Nothing new to paint: a successful stop is silent (N1). `:untrust`'s message is given in the command's pass, as today. The `:checkhealth` row shows `stopping` until `Done`, in the same pass it changes. No new post-paint step, so rung T is untouched. |
| INV-CHILD | No new banned call. Signals go through `process::signal_each` → `reap::signal`. The exit check is `reap::peek`. The non-blocking reap needs `reap::try_reap` (`reap.rs:105`, private today) made `pub(crate)`, which is inside the sanctioned module. LSP keeps its own escalation in `lsp/process.rs`, a gap already recorded under INV-CHILD that RFC-0049 slices 1b-1d (#2470, #2471, #2472, v0.2.17) close. The steps the machine names map one to one onto a `ChildHandle` escalation. |
| INV-SCHED-1 | No thread. The stop runs on the loop. |
| INV-TRUST-1 | Kept, with the immediate cut-off above. |
| Remote | No language server runs remotely today (the agent serves only `fs.readFile`, and remote LSP is RFC-0006's, deferred by D-039). A future remote server's stop is a protocol exchange with network round trips, which this design already does not wait on. A ruse session run over `ssh` behaves as a local one. |
| Input profiles | One code path. Vim `:lsp stop/restart/disable`, `:untrust` and Emacs `M-x eglot-reconnect` all reach `restart_cmd`, `stop_kinds` or `revoke_trust`. |
| Plugin API | None exists (deferred by D-039). A later API would observe the per-kind `Stopping` state (an `LspDetach`-like event at `Done`). Nothing here fixes its shape. |
| Quit (#2421) | Order unchanged: restore, rescue, `stop_servers()` (finishing every record), drop, reap. The bound is unchanged. |
| Suspend, `:!`, fatal signal | A record keeps its group in `process::LIVE` until it is reaped, so CTRL-Z stops it and the watchdog hangs it up. A grace that runs out while the editor is suspended or in `:!` is acted on at the next pass. `continue_all` has already sent `SIGCONT` by then. |

**Cost.** A `ServerStop` type in `lsp/client.rs`, about 200 lines replacing `stop`'s body and the waits. A
`stopping` list on the coordinator with routing in `take_one`, `take_all`, `wake_ms` and `end_pass`. A gate
in `spawn_server` and `enable_kind`. The sites S1, S2 and S4 call `begin` instead of the blocking stop. The
synchronous unit tests need a "settle the stop" helper.

### (A′) As (A), with the process phase on the reaper thread

The `Asking` and `Flushing` phases stay on the loop. `Ending` is handed to `reap`'s reaper thread with an LSP
escalation.

| | |
| --- | --- |
| **For** | It moves LSP onto the sanctioned teardown now. |
| **Against** | The reaper reaps an exited leader at once. `end_all` instead always sends `SIGKILL` to the group first, so helpers die with it. The reaper would need `hand_off_exited`'s hold for every LSP job. |
| | The restart gate needs to know when the reap happens, so the reaper must wake the loop (a `Waker` in its `Job`). That is a new wake source. |
| | The reaper's graces run on real time, so the restart gate's tests lose the injected clock. |
| **Verdict** | Better done by #2471/#2472 when `ChildHandle` exists. (A)'s phases are named so that this move is mechanical. |

### (B) A painted "stopping language servers…" before the blocking stop

The command sets the status and queues the stop. The loop paints the frame and then runs the stop as a
post-paint step that returns `Repaint::Now`. This is Eglot's shape (E1).

| Axis | Effect |
| --- | --- |
| The rule | Half met: the wait is shown, but the loop is still blocked for up to the bound (0.5-0.7 s measured, 2.9 s worst). Keys wait and cannot cancel. Two restarts in a row cost twice. |
| INV-WAKE | The loop is busy, not waiting, for the whole stop. That breaks the spirit of "never blocks while there is work it must take" for its duration. |
| INV-REPAINT | Adds a post-paint step. It must return `Repaint`, which rung T enforces. |
| INV-CHILD | Unchanged. |
| Restart order and `:untrust` | Unchanged: synchronous. |
| Remote | A future remote stop would block on network round trips. |
| Profiles | Same for both. |
| Quit | Unchanged. |
| Cost | Small: one slice. The message flashes for about 10 ms with a well-behaved server. |

### (C1) A stopper thread per stop

`stop_all(clients)` moves to a spawned thread, and the loop learns of its end through a `Waker`. This is
small in code. However:
- it is a new thread kind outside `sched/`, which fails `no_unregistered_threads` (INV-SCHED-1) unless
  allowlisted or made a lane;
- the pool is wrong for it: a 2.9 s blocking job would hold the single worker and stall diagnostics mapping;
- `close_lsp` is the loop's, so the lanes still close on the loop;
- tests run on real time only.

The restart gate and the `:untrust` cut-off are the same as (A).

### (C2) No shutdown grace for in-session stops

Send `shutdown` and `exit` back to back and end the group at once, like nvim's `force=true`. The block shrinks
to about 0.2 s for a stubborn server but is still there, and the worst case stays `KILL_GRACE`. It also gives
up #1016's purpose, which is to let a server flush its index. It does not meet the rule on its own.

### Options table

| | Rule (1) | Guarantees (2) | Invariants (3) | Event tests (4) | Size (5) |
| --- | --- | --- | --- | --- | --- |
| **A** loop-driven stop | met: loop free | kept; restart late by at most the bound; `:untrust` cut-off at once | no new wake, thread or banned call | yes, injected clock and held reply | 2 slices |
| A′ reaper phase | met | kept | new reaper wake; moves INV-CHILD forward | partly (reaper on real time) | 2 slices + reaper changes; better with #2471 |
| B painted block | half: shown, still blocked | kept | INV-WAKE spirit broken during the stop | yes (paint order) | 1 slice |
| C1 stopper thread | met | kept | INV-SCHED-1 allowlist entry | real time only | 1-2 slices |
| C2 zero grace | not met | `:untrust` faster, index flush lost | unchanged | — | small |

## Recommendation

Adopt **(A)**.
- It is the only option that meets the rule fully without a new thread or wake source.
- It keeps every guarantee the blocking stop gave, including the restart order (N3's order without its
  "never").
- Its tests run on events and an injected clock.

(A′) is recorded as the shape #2471/#2472 move to. (B) is rejected because it leaves the loop blocked. It
would remain the fallback if (A) had to be rolled back.

### Side effects

- **A restart is visibly later** with a server that ignores `shutdown`, by up to the bound. During that time
  the kind has no client. A request made then (a hover) behaves as it does while a crashed kind waits out
  its backoff (`Recovering`): `send_at` finds no client and nothing is sent.
- **Two quick `:lsp restart`s coalesce** into one spawn. The second finds no live client, and the kind is
  already `Recovering { due: now }`. A second command on a stopping kind escalates its stop if Q3 is
  adopted.
- **Timing moves.** `lsp.stopped` is logged at `Done`, not in the command's pass. `STOP_BATCHES` counts
  `begin` batches.
- **`:checkhealth` gains a transient state:** `stopping` (OK level).
- **The loop runs a few more passes during a stop** (timers). It runs none when no stop is in flight, so
  `an_idle_terminal_in_two_windows_makes_no_passes` is unaffected.

### Rollback

- **Slice 1** (the machine) changes no behaviour. `stop_all` and `Drop` become drivers over it, and
  reverting it restores the old body.
- **Slice 2** switches the sites. Reverting it puts S1, S2 and S4 back on the blocking driver and removes the
  gate, which is today's behaviour exactly.
- No data, protocol, config or file format changes, so nothing needs migrating.
- If (A) shows a defect that cannot be fixed in time, (B) can be put in its place on the same sites: a
  painted status, then the blocking driver.

### Slices

| Slice | Scope | Files | Milestone |
| --- | --- | --- | --- |
| 0 | #2421 merges, bringing `RUSE_DEBUG_SHUTDOWN_GRACE_MS` and `scripted_server.py --answer-shutdown-on`. Prerequisite. | — | v0.2.16 |
| 1 | `ServerStop` state machine with an injected clock. The `stop_all` and `Drop` drivers. `reap::try_reap` made `pub(crate)`. The non-blocking group steps in `lsp/process.rs` (`end_all` becomes a driver over them). Unit tests T1-T3. No behaviour change. | `lsp/client.rs`, `lsp/process.rs`, `reap.rs` | v0.2.16 |
| 2 | The coordinator's `stopping` records: routing in `take_one`, `take_all`, `wake_ms` and `end_pass`. The spawn gate in `spawn_server` and `enable_kind`. Sites S1, S2 and S4 call `begin`. `stop_servers()` finishes every record. The `:checkhealth` `stopping` row. Q3's escalation. Tests T4-T11. Docs: `docs/design/lsp.md` (stop section); `render-and-frontends.md` (drop the "(#2528)" sentence); RFC-0046's blocking-cost amendment line; the D-087 amendment line; `spec/CONTEXT.md`. | `app/lsp_coordinator/{supervisor.rs, supervisor/command.rs, trust.rs, sync_poll.rs, sync_poll/sync_phase.rs, lsp_coordinator.rs}`, `app/session/frame_gather.rs` (tick-mode drain), `tests/pty_lsp_*.rs`, `tests/fixtures/lsp/scripted_server.py` | v0.2.16 |

Slice 2 is one PR because the rule is one rule. Switching some sites and not others would leave the rule
half-enforced. No PRD, capabilities or config-schema entry changes: no option is added and no capability
changes meaning. If the `:checkhealth` row's states are listed in `spec/capabilities.yaml`, slice 2 updates
that list.

### Tests (events, not wall time)

Unit tests use the injected clock (RFC-0046 R11) and the coordinator's `fake_server` seam.

| ID | Proves | Mutant it kills |
| --- | --- | --- |
| T1 | `ServerStop` with a client whose server does not reply: `step(now)` keeps it `Asking` for every `now < until`. At `until` it queues `exit` and closes the writer. A reply in the lane moves it on at the next `step` whatever `now` is. | `exit` sent before the grace; reply ignored |
| T2 | The `Ending` steps: no `SIGTERM` before `EXIT_GRACE` on the synthetic clock, `SIGKILL` after `TERM_GRACE`, `Done` only once the leader is reaped. The `reap::trace` events give the order. | signal order swapped; `Done` before the reap |
| T3 | `next_deadline()` is the earliest open grace, and `wake_ms` includes it. | timer omitted (the stop would stall until a key) |
| T4 | Restart gate: `restart_kinds` with a server held on `shutdown` makes the kind due, but `spawn_server` makes no process until the record is `Done`. Then exactly one is spawned, and the lanes of *K* are registered once. | the gate removed: two processes of *K* (debug assertion on one live pid per kind) |
| T5 | `enable_kind` after `disable` with a stop in flight does not spawn until `Done`. | the idle check reads only `self.lsp` |
| T6 | `:untrust` with a server held on `shutdown`: in the command's pass the coordinator holds no client, the server is sent nothing but `shutdown` (then `exit`), a `publishDiagnostics` it sends meanwhile stores nothing, and an `applyEdit` gets `applied: false`. | lane traffic routed to the ingest as for a live client |
| T7 | `stop_servers()` finishes a record already in flight and a live client in one batch. A record past its grace adds no second `shutdown` wait (checked by `STOP_BATCHES` and the methods log). | a record forgotten at quit |

PTY tests are held on events: `RUSE_DEBUG_SHUTDOWN_GRACE_MS` is raised to `HANG_GUARD`, and the server answers
`shutdown` only once the test creates `go`.

| ID | Proves | Mutant it kills |
| --- | --- | --- |
| T8 | For each of `:lsp stop`, `:lsp restart`, `:lsp disable`, `:untrust`, and `M-x eglot-reconnect` in the Emacs profile: once the methods log shows `shutdown`, the test types `iTYPED`/`TYPED` and waits for it on the screen *before* creating `go`. Then it creates `go` and waits for `exit` in the methods log. | the blocking stop: `TYPED` cannot appear until `go`, so the wait reaches `HANG_GUARD` |
| T9 | Restart order: the shim appends `start <pid>` to a shared log, and the server appends `exit <pid>`. After T8's echo, before `go`, the log holds one `start`. After `go` it reads `start A … exit A … start B`. | spawn not gated: `start B` before `exit A` |
| T10 | Quit while a stop is in flight: `:lsp stop`, then `:q` while held. `ESC [?1049l` comes before the server's mark (#2421's assertion). The test creates `go` after it. The editor exits 0 and the server's pid is gone after the exit. | records dropped at quit: the pid survives |
| T11 | Q3 (if adopted): a second `:lsp stop` while held. `exit` reaches the methods log without `go`. | the escalation not wired |

The mutants are run by hand at each slice's review round and recorded in the PR bodies, as RFC-0049's slices
record theirs.

## Reference-level explanation

```rust
// lsp/client.rs (slice 1). Names are illustrative.
pub(crate) struct ServerStop { stops: Vec<Stopping>, phase: Phase }  // owns the clients
impl ServerStop {
    pub(crate) fn begin(clients: Vec<LspClient>, grace: Duration, now: Instant) -> ServerStop;
    pub(crate) fn step(&mut self, now: Instant);          // never sleeps
    pub(crate) fn next_deadline(&self) -> Option<Instant>;
    pub(crate) fn take_one(&mut self, key: &str) -> Step; // lane traffic while stopping
    pub(crate) fn hurry(&mut self, now: Instant);         // Q3: skip the rest of the shutdown grace
    pub(crate) fn is_done(&self) -> bool;
    pub(crate) fn kinds(&self) -> impl Iterator<Item = &'static str>;
}
pub fn stop_all(clients) { let mut s = ServerStop::begin(..); while !s.is_done() { s.step(now); sleep_until(s.next_deadline() or 2 ms) } }
```

- The client's `stopped` flag is set at `begin`, so a `Drop` after it does nothing.
- One `begin` takes a batch, so N servers share each grace as #1016 requires. Records begun at different
  times keep their own deadlines.
- `Phase::Ending` keeps the pids registered in `process::LIVE` until each is reaped or given up on. The
  give-up leaks the zombie, as `end_all` does today.
- On non-Unix targets the `Ending` phase is `Child::kill` and `wait`. This is the existing cfg path, not
  proven by CI (INV-CHILD), and is unchanged.

Coordinator (slice 2):
- `stopping: Vec<ServerStop>`.
- `LaneKey::Lsp(k)` traffic goes to the live client of *k*, else to the record holding *k*.
- `end_pass` steps every record. A record that reaches `Done` closes its kinds' lanes and is dropped.
- `wake_ms` adds `next_deadline()`.
- `spawn_server(k)` returns early while any record holds *k*. The kind's state is untouched, so the pass
  after `Done` spawns it. The wake for that pass is the record's last deadline.
- `running(k)`, used by `:lsp stop` and completion, counts a stopping *k* as running so that Q3 can escalate.
  `:lsp restart` treats it as restartable.

## Reference Invariants

- **INV-FAIL-BOUNDED (RFC-0046):** "never more than one live process per kind". Kept by the spawn gate, with a
  debug assertion in `spawn_server` that no record of *K* is in flight.
- **RFC-0046 "No overlap across a restart":** *K*'s old lanes close at `Done`, before the new ones register.
- **INV-TRUST-1:** no spawn while untrusted. `:untrust`'s cut-off is immediate and its process bound is
  unchanged.
- **INV-WAKE:** no new wake source (lane pump and `wake_ms` timers).
- **INV-REPAINT:** no new post-paint step. What changes is painted in its pass.
- **INV-CHILD:** no new banned call. The escalation stays in `lsp/process.rs` until #2471/#2472.
- **INV-SCHED-1:** no new thread.
- **#1923:** no server outlives the editor. `stop_servers()` finishes every record.
- **The rule (#2421, #2528):** no in-session stop blocks the loop. Enforced by a type: the sites hold no
  `LspClient` to drop, because `detach_client` hands it straight to `ServerStop::begin`. T8 is the
  end-to-end gate.

## Failure modes & Recovery

| Failure | Behaviour |
| --- | --- |
| Server never answers `shutdown` | `exit` after the grace, then the escalation. The editor stays responsive throughout. |
| Server survives `SIGKILL` (uninterruptible sleep) | given up after `KILL_GRACE`, the zombie leaked (as today). The record reaches `Done`, so a restart proceeds. |
| Server floods its lane while stopping | the lane's bound and the ingest budget apply as for a live server. Notifications are dropped. |
| Restart typed during a stop | coalesced. The new server spawns after `Done`. |
| `:trust` typed during `:untrust`'s stop | the spawn waits for `Done`. |
| Quit during a stop | finished by `stop_servers()` after the terminal restore, bounded as today. |
| Panic during a stop | the unwind drops the coordinator, whose `Drop` finishes every record. The terminal has already been restored by the hook. |
| Suspend during a stop | the server is stopped with the editor. A grace that runs out meanwhile is acted on after `SIGCONT`. |

## Security impact

`:untrust`:
- The server is cut off in the command's own pass: nothing but `shutdown`/`exit` is written to it, and
  nothing it sends is applied or shown.
- Its process ends within the same bound as today (0.5-0.7 s measured for a misbehaving server, 2.9 s worst).
- What changes is that the editor no longer freezes while that happens.
- Q2 offers a shorter bound for `:untrust` only.

## Performance impact

- No sleep on the loop.
- About 5 timer passes and one pass per lane message for each stop.
- The quit's bound is unchanged.

## Compatibility & Migration

- There is no user-visible change except the absence of the freeze and the `stopping` row.
- There is no config, wire format or file change.
- Recorded deviations (D-088):
  - from nvim: N2 (ruse ends the server), N4 (no second process) and N3's consequence (ruse always
    restarts);
  - from Eglot: E1 (asynchronous).

## Observability

- `lsp.stopped` is logged at `Done`.
- `:checkhealth` shows `stopping`.
- `sched_lane_closed` with reason `server_gone` at `Done`, as today.

## Alternatives

(A′), (B), (C1) and (C2) are compared above.

## Rejected approaches

- **(B) as the fix.** The loop stays blocked. It is kept only as the rollback fallback.
- **(C1).** A new unregistered thread kind for work that the loop can drive without blocking.
- **(C2).** It shrinks the freeze but does not remove it, and it loses #1016's flush time.
- **nvim's N2 and N4.** Each breaks a ruse guarantee: #1923 and D-087 respectively.

## Trade-offs

A restart after a hung server is late by up to the bound. Without the gate, the restart would overlap two
processes of a kind (nvim's N4). That is cheaper in latency and wrong for ruse's lanes and D-087.

## Re-evaluation conditions

- **`ChildHandle` lands (#2471/#2472).** Move `Ending` to it, as (A′).
- **A wake on a child's exit lands (RFC-0046 follow-up).** Replace the `Ending` polls with it.
- **Remote language servers (RFC-0006).** The stop becomes protocol messages to the agent. The phases stay.
- **Lanes become keyed by client generation.** Revisit the gate against N4's overlap. D-087 would still forbid
  it.

## Open questions

- **Q1. (A) or (B)?** Recommended: (A).
- **Q2. Should `:untrust` keep the 500 ms shutdown grace, or send `exit` at once** (bound about 0.2 s for a
  stubborn server)? Recommended: keep it. The server is already cut off, and the grace protects its index
  files (N2's note). Choose "at once" if trust revocation should outrank the server's own files.
- **Q3. Should a second stop or restart of a stopping kind escalate at once (nvim N5)?** Recommended: yes. The
  alternative is E5806, which says the server is gone while it still runs.
- **Q4. Milestone: v0.2.16 (the issue's) or v0.2.17?** Recommended: v0.2.16, after #2421 merges. Slice 2 is
  one PR.

## D-record draft

See the proposed D-092 paragraph in the PR body. It is added to `spec/DECISIONS.md` with the RFC's PR, not in
this draft commit.
