---
doc: rfc
project: ruse
title: "RFC-0050: Stop a language server without blocking the loop"
summary: >
  Every language-server stop inside a session (`:lsp stop`, `:lsp restart`, `:lsp disable`, `M-x
  eglot-reconnect`, `:untrust`, and the retirement of a server that ended) runs the blocking
  `lsp::client::stop` on the loop's thread. With a server that ignores `shutdown` the screen stays up,
  unpainted, and typed keys wait: measured at 0.51 s and 0.71 s, with a bound of about 2.9-3.0 s. This RFC
  splits the stop in two. The protocol half (`shutdown`, its reply, `exit`) becomes a non-blocking state
  machine that the loop drives: the reply arrives on the server's ingest lane and each grace is a `wake_ms`
  timer. The process half (watching for the exit, then `SIGTERM`, `SIGKILL` and the reap) moves to the
  existing reaper thread, where it runs to an absolute deadline that no blocking step on the loop can
  extend. A kind's restart waits until its old stop is done, because D-087 allows one live process per kind
  and lanes are keyed by kind. That gate sits where restarts are scheduled, so it neither loses a restart nor
  spins the loop. `:untrust` cuts the server off at once and bounds its process at 2.8 s of wall time.
  The quit path of #2421 finishes any stop still in flight. Records D-092 (decided 2026-12-18). Revision 4, after three
  independent review rounds (NOT READY: 14, 8, then 2 findings).
audience: [maintainers, contributors, llm-agents]
status: accepted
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

- **Status:** accepted 2026-12-18 by the maintainer, Q1-Q4 decided as recommended (revision 4, after four
  independent review rounds; see [Changes since review](#changes-since-review))
- **Author(s):** design agent for #2528 (Claude Opus 5.5), for the maintainer
- **Created:** 2026-12-18
- **Decision link:** [D-092](../../../spec/DECISIONS.md) (decided)
- **Issue:** #2528 (milestone v0.2.16). It builds on #2421 (branch `fix/2421-quit-teardown-order`, not yet
  on `main`) and on #1016, #2361 and #2288 (INV-WAKE, merged in #2534).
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

This RFC splits the stop in two, along the line between what needs the loop and what does not.

- **The protocol half needs the loop.** It writes to the client, reads its lane and answers what the server
  sends. It becomes `ServerStop`, a non-blocking state machine that the loop steps:
  - the `shutdown` reply arrives on the server's ingest lane, whose pump already wakes the loop;
  - the shutdown and flush graces are deadlines that `LspCoordinator::wake_ms` adds to the loop's timer.
- **The process half does not need the loop.** Watching for the exit, then `SIGTERM`, `SIGKILL` and the
  reap, is handed at `begin` to the reaper thread that `reap.rs` already runs for terminals and shell
  commands.
  - It runs to an absolute deadline, so a blocking step on the loop (a `:!make`, a filter, a slow write)
    cannot keep the server alive.
  - When it ends, the reaper wakes the loop through the scheduler's pump.

A kind whose old server is still stopping is not restarted until that stop is done. The gate sits where
restarts are scheduled (`Supervised::due` and `restart_wake`), not only at the spawn. So a gated restart
neither loses its due time nor makes the timer fire on every pass. The records are stepped at the start of
each pass, before `restart_due`, so the pass that sees a stop finish also starts the restart.

`:untrust` cuts the server off in the same pass: from then on the editor writes only `shutdown` and `exit` to
it, and nothing the server sends reaches a buffer or the screen. Its process is ended within 2.8 s of wall
time, whatever the loop does meanwhile.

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
`reap::KILL_GRACE` (2 s). That gives about 2.9 s, with the 100 ms reader join included, and about 3.0 s when
the server's stdin is full and the flush wait runs out too. RFC-0046's blocking-cost amendment
(`RFC-0046-language-server-supervision.md:538-541`) gives 900 ms for the stdin-full case before
`KILL_GRACE` and "up to about 2.9 s" with it.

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
   - `register_lsp` (`sched.rs:484`) and `close_lsp` (`sched.rs:605`) work by kind, and `register_lane`
     (`sched.rs:456`) does not check for a duplicate.

   The restart is correct today only because `retire_together` returns after the old process has been reaped
   and its lanes closed (`supervisor/command.rs:271-284`). The next pass's `restart_due`
   (`supervisor.rs:511`) then calls `restart`, and `spawn_server` (`sync_poll/sync_phase.rs:245`) registers
   fresh lanes.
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
| S1 | `supervisor/command.rs:280` `retire_together` | `restart_kinds` (`:107`) ← `restart_cmd` (`:58`) ← `:lsp restart` (`session/ex_line.rs:679`) and `M-x eglot-reconnect` (`session/emacs_files.rs:170`); `stop_kinds` (`:255`) ← `stop_cmd` (`:132`, `:lsp stop`) and `disable_cmd` (`:162`, `:lsp disable`) | old process gone before the next pass's restart (2); lanes closed after the stop (3) |
| S2 | `trust.rs:92` `revoke_trust` | `session/config_apply.rs:83` `change_config_trust(false)` ← `:untrust` | process ended on return (4); lanes after the stop (3); a later `:trust` spawns fresh (2) |
| S3 | `lsp_coordinator.rs:552` `Drop for LspCoordinator`; on the #2421 branch, `stop_servers()` called by `event_loop::teardown` | quit, a fatal signal, an I/O error, a panic's unwind, a headless session | no server outlives the editor (5); runs after the terminal restore (#2421) |

Callers of `LspClient::drop` on a client that was not stopped (the `Drop` runs `stop`):

| # | Site | Reached from | Cost today |
| --- | --- | --- | --- |
| S4 | `supervisor.rs:357` `retire_client` (`drop(client)`) | `settle_ends` (`supervisor.rs:322`) in `end_pass`, for each settled end (`LspClient::end`, `client.rs:372-381`) | It depends on the cause. **`End::Exit`** (the process exited): about 0-100 ms. `end_all`'s exit wait returns at once, the zombie leader is reaped at once after the group's `SIGTERM`/`SIGKILL`, and the reader join takes up to 100 ms. **`End::Silent`** (stdout reached EOF and no exit was seen within `EXIT_GRACE`) and **`End::Malformed`** (the reader stopped at a malformed frame, whether or not the process exited): the process may still be running. `ended()` is true, so no `shutdown` is sent, but `exit`, the flush wait and the whole of `end_all` run. That costs about 0.3 s for a process that ignores `exit` and `SIGTERM`, and up to about 2.3 s when it also survives `SIGKILL`'s delivery. |
| S5 | `stop` itself, through `Drop` after `stop_all` | every client that `stop_all` stopped | none (`stopped` is set) |
| S6 | a coordinator's `lsp` map dropped by a panic's unwind or a test | panic, unit tests | the panic hook has already restored the terminal (#866) |

The issue lists `retire_client`. It covers S4, which is the only in-session site where the server may already
be gone. The `Silent` and `Malformed` causes show that it can also block for the full escalation.

Paths that depend on the server being **fully gone when the call returns**:
- **The restart's spawn order.** `restart_kinds` sets `Recovering { due: now }`. The next pass's `restart_due`
  sets `due: None` *before* it calls `restart` (`supervisor.rs:526-530`), and `restart` calls
  `spawn_server`. It relies on premise 2. A gate placed only in `spawn_server` would lose the restart:
  `due` is already `None`, so the kind waits for a sync of a file of its kind, which may never come (for
  example, `:lsp restart K` typed in a buffer of another kind). Keeping `due: Some(now)` instead would make
  `wake_ms` return `Some(0)` on every pass (`sync_poll.rs:403`) and spin the loop for the whole stop. The
  gate therefore has to sit at `due` (see (A)).
- **`:lsp stop`/`:lsp disable` followed by a load of a file of the kind.** RFC-0046 R6c starts a `Stopped`
  kind again on the next sync.
- **`:lsp enable` after `:lsp disable`.** `enable_kind` (`command.rs:233`) calls the kind idle when
  `!self.lsp.contains_key(key)`. A stopping client that is no longer in the map looks idle, so the kind
  becomes due. The `held` gate on `due` is what keeps it from being spawned over.
- **`:untrust` then `:trust`.** `grant_trust` clears the gate, and the next sync spawns.
- **The lanes' close after the stop** (premise 3), at S1, S2 and S4.
- **The quit teardown on the #2421 branch.** `stop_servers()` then `drop(s)`. `cli::run` then calls
  `pty::finish_reaping()` and exits. Nothing after `stop_servers()` waits for a server.
- **Suspend and the watchdog** through `process::LIVE` (premise 6). A server stays registered until it is
  reaped.
- **`:checkhealth`'s scheduling rows.** `queued` (`lsp_coordinator.rs:505`, read by
  `session/ex_exec/listings.rs:244`) looks a lane's queue up in `self.lsp`. A stopping kind's lanes, still
  open, would show no queue.
- **`:untrust`'s message.** `change_config_trust` (`config_apply.rs:84-88`) reports "N language servers
  stopped".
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
| N4 | A stopping client is never reused. A buffer of the same filetype opened during the stop starts a **second** server process while the first still runs. | **probed** twice: in this RFC's first probe, and again by the reviewer's `rev2528/p5.lua` (`p5.out`: `N4: started=3 second alive=true third alive=true`). Source: `lsp.lua:123-124`, where `reuse_client_default` skips `client:is_stopped()` | **Reject.** D-087 allows one live process per kind, and lanes are keyed by kind. In ruse the new server of a kind waits for the old one's stop to finish. |
| N5 | A second `stop()` on a stopping client force-stops it (`rpc.terminate()`). `:lsp stop` still lists a stopping client (`get_clients` gives 1), so typing `:lsp stop` again kills it. | **probed with one client** by the reviewer's `rev2528/p5.lua`. Its `p5.out` reads: `after 1st stop alive=true clients=1`, then `after 2nd stop alive=false started=1`. The first probe for this RFC stopped two clients at once and is not cited for this row. Source: `client.lua:943-950` | **Adopt (Q3).** A second `:lsp stop`, `:lsp disable` or `:lsp restart` on a kind whose server is stopping skips the rest of its shutdown grace: `exit` goes out at once and the escalation follows. This gives an impatient user a key that works, where E5806 would say the server is not there. |
| N6 | At quit, with a numeric `exit_timeout` over 100 ms, nvim shows "Waiting Ns for LSP exit (Press Ctrl-C to force exit)" while it waits. | source only (`lsp.lua:1180-1212`). Not probed: it is not adopted, and quit is #2421's | Noted. #2421 restores the terminal before the wait instead. |
| E1 | Emacs 31.1 Eglot: `eglot-shutdown`, and so `eglot-reconnect`, is **synchronous**. It prints "Asking SERVER politely to terminate", waits up to 1.5 s for the reply, then `jsonrpc-shutdown` waits for the process. | **probed here** in `emacs --batch -Q`: with a server that ignores `shutdown`, `eglot-shutdown` returned after 2.12 s with the process dead. Source: `eglot.el:1437-1460`, `:1712-1723`. Redisplay during the wait in an interactive frame was not probed. | Eglot is option B's shape. Ruse's Emacs profile reaches the same coordinator code as the Vim profile (`EglotReconnect` → `restart_cmd`), so it takes this RFC's asynchronous stop. This is better than vanilla (RFC-0017) and is recorded as a deviation from Eglot. |

The probe scripts are not committed (they are probes, not oracle fixtures). The nvim probes are headless
`luafile`s that configure `vim.lsp.config('fake', …)`. The server is a Python stdio server that logs every
method and its pid. The Emacs probe runs `eglot` on the same server in `--batch`.

## Decision criteria (fixed before the options)

1. **The rule.** No in-session stop leaves the loop blocked on an unpainted screen. Keeping the loop
   responsive is better than painting a wait.
2. **No weaker guarantee.**
   - After `:untrust` the server is cut off at once, and its process lives no longer than today, in wall
     time, whatever the loop does next.
   - A restart is never lost and never runs two processes of a kind at once.
   - Quit still leaves no server behind.
3. **The invariants.** INV-WAKE, INV-REPAINT and INV-CHILD are not weakened, and INV-SCHED-1 gets no new
   unregistered thread.
4. **Testable by events.** Each guarantee is proved by an order of events, an injected clock (RFC-0046 R11),
   a held reply or `reap::trace` events. Wall time is never the evidence.
5. **Size.** The change fits v0.2.16 next to #2421, in a small number of slices, and is reversible.

## Guide-level explanation

What the user sees, in either input profile:

- `:lsp stop`, `:lsp disable`, `:lsp restart`, `M-x eglot-reconnect` and `:untrust` return at once. The
  next key is taken and painted in the next frame, whatever the server does.
- A server that answers `shutdown` is gone within its reply time, as today. A server that does not is gone:
  - within 0.7 s if it exits on `exit`;
  - within 0.8 s if it needs `SIGTERM` or `SIGKILL`;
  - within 2.8 s if `SIGKILL` cannot end it at once. The editor stays usable meanwhile.
  - `:checkhealth` lists the kind as `stopping` until then.
  - Its lanes' queues are still shown in the scheduling rows.
- `:lsp restart` on such a server starts the new one once the old one is gone, with no key needed. Running
  it twice, or running `:lsp stop` again, does not wait out the grace a second time: the old server is told
  `exit` at once (Q3).
- `:untrust` reports "N language servers stopping". From that moment nothing the server sends reaches a
  buffer, a diagnostic or the screen. A `:!make` typed right after it does not keep the server alive: the
  server's end runs on its own clock.
- Quitting with a stop in flight works as #2421 made it: the terminal is restored first, then every server is
  finished.

## Options

### (A) The loop drives the protocol; the reaper ends the process (recommended)

**The protocol half, on the loop.** `ServerStop` owns the clients it stops. Its phases:

```text
Asking   { shutdown id, until: begin + SHUTDOWN_GRACE }  -- `shutdown` queued (`exit` alone if not ready)
Flushing { until: + FLUSH_GRACE }                        -- `exit` queued, writer closed
Ending   { look: the job's own schedule end + margin }  -- left only when the job's done flag is set
Joining  { until: reaped + READER_GRACE }                -- the reader thread checked, never joined blocking
Done
```

The record moves on when one of these arrives:
- the reply, through the server's ingest lane, whose pump already wakes the loop;
- the end of a grace, through `ServerStop::next_deadline()`, which `LspCoordinator::wake_ms` adds to the
  loop's timer (`Session::poll_ms`, `session/frame.rs:740`);
- the reaper job's end, through a wake handle that no lane owns:
  - **Chosen:** an unregistered `sched.pump()` (`sched.rs:448`), minted for the job and never passed to
    `register_lane`. Its cancel token is therefore never tripped, and `Pump::wake` is already `pub(crate)`.
  - **Not chosen:** making `Waker::wake` (`sched.rs:147`, private) `pub(crate)`. That would widen the
    scheduler's API for one caller.
  - **Why not a lane's pump:** for S4, `end_pass` closes an ended server's lanes (`pass.closing`,
    `sync_poll.rs:233-235`, `:440-443`) before `settle_ends` retires it, and a cancelled pump wakes nobody
    (`sched.rs:212-215`);
- `Ending`'s look deadline. **Reaching it is a wake only: it never ends the stop.** `Ending` is left only when
  the job's done flag is set.
  - The first look comes at the end of the schedule the job was actually given, with the debug-raised graces
    included: `begin` + watch + `TERM_GRACE` + `KILL_GRACE`, plus a margin of `READER_GRACE`.
  - After that, the look is re-armed every `READER_GRACE` until the flag is set.
  - Even if the job's wake were lost, a restart held behind the stop therefore never waits for a key.
  - Releasing the gate on a deadline instead would let a second process of the kind start while the first may
    still run (D-087). `register_lane` would not see it, because the old record's lanes are closed by then.

`step(now)` never sleeps. `take_one` (and `take_all` in tick mode) sends a stopping kind's lane traffic to
its record. That traffic is handled as `shutdown_settled` handles it today:
- the reply is noted;
- a `workspace/applyEdit` is declined (`applied: false`, "the language server is being stopped");
- any other request is answered as `take_one` answers it;
- a notification is dropped.

The record holds its lanes open and closes them at `Done`, keeping #2361's order. `queued` reads a stopping
kind's queue from its record, so `:checkhealth` still shows it.

**The process half, on the reaper.** At `begin`, each server's leader is handed to `reap`'s reaper thread as
a new job kind, `reap::end_server`, with an absolute schedule:

| Until | What the job does |
| --- | --- |
| `begin + SHUTDOWN_GRACE + FLUSH_GRACE + EXIT_GRACE` (0.7 s) | Watches for the leader's exit without signalling. On exit, it `SIGKILL`s the group (helpers left in it, `end_all`'s rule) and then reaps the leader. |
| then | `SIGTERM` to the group, and `TERM_GRACE` (0.1 s). |
| then | `SIGKILL` to the group, and `KILL_GRACE` (2 s) to reap, else give up. The zombie leaks, as today. |

- The job owns every signal and the reap of that pid. The loop never signals or reaps it, so no second party
  races the reap and no recycled pid can be signalled.
- **When the loop writes `exit`**, it cuts the job's watch to `min(watch, now + FLUSH_GRACE + EXIT_GRACE)`
  (a per-pid hurry). So a server that answers `shutdown` early but ignores `exit` gets `SIGTERM` about 0.2 s
  after its reply, as today, not at the absolute 0.7 s. `ServerStop::hurry` (Q3, and quit) writes `exit` at
  once and makes the same cut.
- **Just before it reaps the leader, the job removes the pid from `process::LIVE`**, as `end_all` does today.
  So suspend's `SIGTSTP`/`SIGCONT` and the watchdog's `SIGHUP` never reach a reaped pid, which another
  process may reuse, however long the loop is blocked (process.rs:17-18's rule).
  - **Locking.** `LIVE` now has a second writer, the reaper thread, so a reader can find it locked. Today every
    reader goes through `signal_all`, which returns without signalling anyone when `try_lock` fails.
  - With the reaper's `lock()`, a lock held at the moment of a CTRL-Z would skip `SIGTSTP` (breaking #988) or
    `SIGCONT` (the servers stay stopped and their requests time out).
  - So suspend and continue (`process::stop_all`/`continue_all`, called on the loop thread from
    `signals.rs:245`, `:259`) take `lock()`. The reaper holds the lock only for a `retain`, so the wait is
    bounded.
  - `try_lock` stays only for the watchdog's `hang_up_all`, which may run while the main thread is stuck
    holding the lock.
- **The job's end** sets an `Arc<AtomicBool>` that the record reads, then wakes the loop through its
  unregistered pump.
- **A hurry** (the per-pid cut and Q3) is sent through the reaper's inbox as a message that is not a job. It
  does not raise `PENDING`, so `finish_background` never waits for a job that will never end.
- A polite server that exits on `exit` is reaped as soon as it exits. A server the loop never gets to write
  `exit` to, because a `:!make` blocked the loop, is still ended on the job's schedule.

This replaces `process::end_all`. `stop_all` and `LspClient::drop` stay blocking: they run the same protocol
machine with sleeps until each deadline and wait for the jobs. So quit, unwinding and tests share one
escalation, and it lives in the sanctioned teardown module.

**The restart gate.** A kind *K* whose stop is not `Done` is *held*:
- `Supervised::due` and `wake` (`supervisor.rs:144`, `:149`) take a `held` argument and report a held kind as
  not due and with no timer. `restart_due` and `restart_wake` pass `self.stopping`'s kinds. So `due` stays
  `Some(t)`, the restart is not lost, and no `Some(0)` timer spins the loop.
- **The records are stepped at the start of `begin_pass`**, before `restart_due` (`sync_poll.rs:176`). The
  pass in which a record reaches `Done` is therefore the pass that starts *K*. The wake for that pass is the
  reaper job's pump wake, `Ending`'s look deadline, or the record's last deadline when `Joining` ends it.
- A record that reaches `Done` anywhere else (`end_pass`, the ingest) sets `released`. `wake_ms` returns
  `Some(0)` once for it, so the restart never waits for a key (INV-WAKE).
- `released` is set by `&mut` code (`step` from `end_pass` or the ingest). `wake_ms` takes `&self`, so it only
  reads the flag, and `begin_pass` clears it.
- `:lsp enable` goes through `due`. `enable_kind` (`command.rs:233`), the only way out of `Disabled`, is left
  as it is: it sets `Recovering { attempt: 0, due: Some(now) }`, and the `held` gate on `due` keeps it until
  `Done`. If it returned early for a held kind, `:lsp enable` would be lost.
- R6c spawns through the sync, not through `due`. When that spawn is held, the request is noted on the record
  (`then_start: K`), and at `Done` the kind is made due now (`Recovering { attempt: 0, due: Some(now) }`).
  - For a `Stopped` kind this means the restart is logged with attempt 0, which `restart` records as
    `manual = true` (`lsp.restarted`, `supervisor.rs:542-547`). The user's load asked for it, so this is
    accepted.
  - When `:untrust` has removed the kind's entry meanwhile, `then_start`'s `supervised.get_mut` finds nothing
    and does nothing. That is harmless: after `:trust`, the next sync starts the kind.
  - Amended in slice 2 (review): the note carries the load stamp that asked, and at `Done` the start runs only
    if `may_spawn(K, load)` still holds. A `:lsp stop` of K after the load (also one after `:untrust` and
    `:trust`, which recreates a `Stopped` entry) stamps `stopped_at` at or past it, and stays the last word.
    A held kind with no state (after `:untrust` and `:trust`) is restartable: `:lsp restart K` hurries its
    stop instead of giving E5806.
- `spawn_server` keeps a backstop that refuses a held kind and logs it. The debug assertion that proves one
  process per kind sits in `Scheduler::register_lane` (see Reference Invariants), not in `spawn_server`, where
  it would be tautological.

So the new server starts after the old process ends, as N3. When the old process never exits, it starts when
the job gives up, which N3 never does. There are never two processes of *K* (D-087), and *K*'s old lanes close
before its new ones register (RFC-0046).

| Old server | Restart delay |
| --- | --- |
| answers `shutdown` | its reply time + about 0 |
| ignores `shutdown` | about 0.5-0.8 s |
| survives `SIGKILL`'s delivery | about 2.9 s at most |

**What `:untrust` guarantees at once,** before the command returns, in the same pass:
- `trusted = false`, and every piece of coordinator state for the servers is gone (as today).
- Every client is detached into a record. Nothing but `shutdown` and `exit` is written to it again: the record
  owns the client privately, so no other code can reach it.
- Nothing the server sends reaches a buffer, a diagnostic or the screen: edits are declined and notifications
  dropped.
- No server spawns while the workspace is untrusted. After `:trust`, each kind spawns only once its old
  record is `Done`.
- The process lives at most 0.8 s of wall time (0.7 s if it exits on `exit`), or 2.8 s with a process that
  survives `SIGKILL`'s delivery.
  This holds whatever the loop does next (`:untrust | !make`, `:%!`, a slow write), because the reaper's
  schedule does not depend on passes.
- During a suspend the server is stopped with the editor (`SIGTSTP`) and runs no code. Its schedule's clock
  keeps running, so it is acted on as soon as the server is continued.
- Q2 asks whether `:untrust` should skip the 500 ms shutdown grace.

**`:untrust`'s message** becomes "N language servers stopping": the servers are cut off but not yet gone.

**Dropping a `ServerStop` before `Done`.** `impl Drop for ServerStop` drives the protocol to its end blocking
(bounded, as `stop_all`) and waits for its jobs. Independently, the reaper job ends the processes even if the
record's drop never runs (`mem::forget`, an abort). So #1923 does not depend on the drop. `LspClient::stopped`
is set at `begin` as today, so the client's own drop does nothing more.

**Quit (#2421).** `stop_servers()` moves every live client into a record, `hurry`s none, drives every record,
old and new, with the blocking driver, and waits for every job. It runs after the terminal restore. A record
that is already past its shutdown grace does not wait again. Stops that overlap share each grace, as #1016's
batches do now. `cli::run`'s `pty::finish_reaping()` then finds those jobs done.

**Off Unix.** There is no reaper there (`reap.rs` is `cfg(unix)`). `Ending` runs on the loop: one
`Child::kill`, then `Child::try_wait` at each pass until it reports the exit. That call is allowed by the
non-Unix `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` and is not proven by CI
(INV-CHILD). The bound there is counted in passes. This is a stated exception.

**Per-axis effects of (A):**

| Axis | Effect |
| --- | --- |
| INV-WAKE (merged text, #2534: "a wake from background work and the readiness of user input are each either seen before the loop waits or end its wait, and neither hides the other") | No new wake mechanism. The reply comes on an existing lane. The graces are `wake_ms` timers, like #2010's deadlines and #773's `exit_poll`. The reaper job wakes through an unregistered pump that no lane owns, so closing the server's lanes cannot cancel it. `Waker::wake` is the path rung X proves (`a_wake_racing_the_sleep_is_never_lost`). `Ending`'s re-armed look deadline covers a lost wake. The `released` one-shot makes the pass after a stop's end certain. A stop adds a handful of timer passes and one pass per message. A held kind adds no timer. |
| INV-REPAINT | Nothing new to paint after a frame: a successful stop is silent (N1). `:untrust`'s message is given in the command's pass, as today. The `:checkhealth` row shows `stopping` until `Done`. No new post-paint step, so rung T is untouched. |
| INV-CHILD | Better than today. LSP's teardown moves from its own `process::end_all` onto `reap`'s reaper, the sanctioned teardown: `SIGTERM` to the group, then `SIGKILL`, then a reap bounded by a deadline. `end_server` is a job kind inside `reap.rs` and moves with it in #2470. No `reap` function is widened, and `try_reap` stays private, as #2470's narrowing wants. The exception is the non-Unix `try_wait` above. |
| INV-SCHED-1 | No new thread. The reaper is process infrastructure, out of D-079's v0 scope by name. |
| INV-TRUST-1 | Kept, with the immediate cut-off and the pass-independent bound above. |
| Remote | No language server runs remotely today (the agent serves only `fs.readFile`, and remote LSP is RFC-0006's, deferred by D-039). A future remote server's stop is a protocol exchange with network round trips, which this design already does not wait on. A ruse session run over `ssh` behaves as a local one. |
| Input profiles | One code path. Vim `:lsp stop/restart/disable`, `:untrust` and Emacs `M-x eglot-reconnect` all reach `restart_cmd`, `stop_kinds` or `revoke_trust`. |
| Plugin API | None exists (deferred by D-039). A later API would observe the per-kind `stopping` state (an `LspDetach`-like event at `Done`). Nothing here fixes its shape. |
| Quit (#2421) | Order unchanged: restore, rescue, `stop_servers()` (finishing every record and job), drop, reap. The bound is unchanged. |
| Suspend, `:!`, fatal signal | A stopping server's group stays in `process::LIVE` until the reaper job reaps it, so CTRL-Z stops it and the watchdog hangs it up, and no reaped pid stays registered. A shell-out does not extend the process's life (reaper schedule). It delays only the loop's protocol steps and the restart. |

**Cost.**
- A `ServerStop` type in `lsp/client.rs`, about 200 lines replacing `stop`'s body and the waits.
- In `reap.rs`: an `end_server` job (a no-signal watch step that `SIGKILL`s the group on the leader's exit,
  a per-pid hurry, the `LIVE` removal before the reap, and a completion flag with a wake through an unregistered pump; hurries that do not count in `PENDING`; `lock()` in `process::stop_all`/`continue_all`).
  `process::end_all` is removed.
- On the coordinator: a `stopping` list, with routing in `take_one`, `take_all`, `queued`, `wake_ms`,
  `begin_pass` and `end_pass`.
- The `held` gate in `Supervised::due`/`wake`, the `then_start` note, and the backstop in `spawn_server`.
- The sites S1, S2 and S4 call `begin` instead of the blocking stop.
- The synchronous unit tests need a "settle the stop" helper.

### (A-loop) As (A), with the process half on the loop too

This was revision 1's (A). `Ending` polled `reap::peek` at its deadlines and signalled from the loop.

The review showed its bound is counted in passes. Any blocking step after `:untrust`, such as `:untrust |
!make`, a filter or a slow write, keeps the server alive for the step's whole length. Avoiding that would mean
finishing the records at every point where the loop blocks: five shell call sites (`dispatch.rs:125`,
`ex_exec/shell.rs:48`, `:80`, `:205`, `file_cmds/write.rs:186`), plus every slow write. That is a rule with no
choke point. It also needs a non-blocking reap on the loop, which competes with #2470's narrowing of `reap`.
Rejected in favour of (A).

### (B) A painted "stopping language servers…" before the blocking stop

The command sets the status and queues the stop. The loop paints the frame and then runs the stop as a
post-paint step that returns `Repaint::Now`. This is Eglot's shape (E1).

| Axis | Effect |
| --- | --- |
| The rule | Half met: the wait is shown, but the loop is still blocked for up to the bound (0.5-0.7 s measured, 2.9-3.0 s worst). Keys wait and cannot cancel. Two restarts in a row cost twice. |
| INV-WAKE | The loop is busy, not waiting, for the whole stop. That breaks the spirit of "never blocks while there is work it must take" for its duration. |
| INV-REPAINT | Adds a post-paint step. It must return `Repaint`, which rung T enforces. |
| INV-CHILD | Unchanged. |
| Restart order and `:untrust` | Unchanged: synchronous. |
| Remote | A future remote stop would block on network round trips. |
| Profiles | Same for both. |
| Quit | Unchanged. |
| Cost | Small: one slice. The message flashes for about 10 ms with a well-behaved server. |

### (C1) A stopper thread per stop

`stop_all(clients)` runs on a thread, which `sched::Pump::spawn` could register as a lane's pump so that
INV-SCHED-1 holds. The loop learns of its end through the pump's wake. Held-reply PTY tests work for it as for
(A).

It still needs all of (A)'s loop-side work, because that work belongs to the loop:
- the routing of the lane's traffic (a server request during the grace must be answered by the coordinator's
  rules);
- the restart gate at `due`;
- the lane close at the end (`close_lsp` is the loop's).

What it saves is only the protocol state machine, and it pays for that with a thread per stop and a second
owner of the client during the grace. Rejected: (A) does the same with no new thread.

### (C2) No shutdown grace for in-session stops

Send `shutdown` and `exit` back to back and end the group at once, like nvim's `force=true`. The block shrinks
to about 0.2 s for a stubborn server but is still there, and the worst case stays `KILL_GRACE`. It also gives
up #1016's purpose, which is to let a server flush its index. It does not meet the rule on its own.

### Options table

| | Rule (1) | Guarantees (2) | Invariants (3) | Event tests (4) | Size (5) |
| --- | --- | --- | --- | --- | --- |
| **A** loop protocol + reaper process | met: loop free | kept; `:untrust` bound in wall time; restart late by at most the bound, never lost | no new wake mechanism or thread; INV-CHILD improved | yes: injected clock, held reply, `reap::trace` | 2 slices |
| A-loop (revision 1) | met | `:untrust` bound counted in passes (blocking steps extend it) | no new wake or thread | yes | 2 slices + choke points that do not exist |
| B painted block | half: shown, still blocked | kept | INV-WAKE spirit broken during the stop | yes (paint order) | 1 slice |
| C1 stopper thread | met | kept | thread per stop (registered via `Pump::spawn`) | yes | (A)'s loop work + a thread |
| C2 zero grace | not met | `:untrust` faster, index flush lost | unchanged | — | small |

## Recommendation

Adopt **(A)**.
- It is the only option that meets the rule fully with no new thread or wake mechanism.
- It keeps every guarantee the blocking stop gave. The restart order is N3's order without its "never".
  `:untrust`'s process bound holds in wall time.
- Its tests run on events, an injected clock and the reaper's trace.

(B) is rejected because it leaves the loop blocked. It would remain the fallback if (A) had to be rolled back.

### Side effects

- **A restart is visibly later** with a server that ignores `shutdown`, by up to the bound. During that time
  the kind has no client. A request made then (a hover) behaves as it does while a crashed kind waits out its
  backoff (`Recovering`): `send_at` finds no client and nothing is sent.
- **Two quick `:lsp restart`s coalesce** into one spawn. The second finds no live client, and the kind is
  already due. With Q3 the second also hurries the stop. It is wired in `restart_kinds` and `stop_kinds`,
  because `retire_together` finds no live client to retire.
- **Timing moves.** `lsp.stopped` is logged at `Done`, not in the command's pass. `STOP_BATCHES` counts
  `begin` batches.
- **`:checkhealth` gains a transient state:** `stopping` (OK level).
- **`:untrust`'s message** says "stopping" instead of "stopped".
- **The loop runs a few more passes during a stop** (timers and the job's wake). It runs none when no stop is
  in flight, and none for a held kind, so `an_idle_terminal_in_two_windows_makes_no_passes` is unaffected.

### Rollback

- **Slice 1** (the machine and the reaper job) changes no site: every stop still blocks the loop. `stop_all`
  and `Drop` become drivers over it. Reverting it restores `stop`'s body and `end_all`.
- **Slice 2** switches the sites. Reverting it puts S1, S2 and S4 back on the blocking driver and removes the
  gate, which is today's behaviour exactly.
- No data, protocol, config or file format changes, so nothing needs migrating.
- If (A) shows a defect that cannot be fixed in time, (B) can be put in its place on the same sites: a
  painted status, then the blocking driver.

### Slices

| Slice | Scope | Files | Milestone |
| --- | --- | --- | --- |
| 0 | #2421 merges, bringing `RUSE_DEBUG_SHUTDOWN_GRACE_MS` and `scripted_server.py --answer-shutdown-on`. Prerequisite. | — | v0.2.16 |
| 1 | `ServerStop`, the protocol state machine with an injected clock, and its `Drop`. The `reap::end_server` job (watch step, group kill on exit, per-pid hurry, `LIVE` removal before the reap, completion flag and a wake through an unregistered `sched.pump()`; hurries kept out of `PENDING`) and `lock()` for `LIVE` in `process::stop_all`/`continue_all` (`hang_up_all` keeps `try_lock`). The reaper's `LIVE` guard covers only the `retain`, through a scoped helper `process::unregister` called from `reap`, and it is dropped before any `signal` or `try_reap`. Suspend's `lock()` bound depends on this, and the slice-1 review checks it. `stop_all` and `LspClient::drop` become blocking drivers. `process::end_all` is removed. The non-Unix `try_wait` `Ending`. The `register_lane` debug assertion. Tests T1-T3, T14, T17. No site changes, so every stop still blocks, but three things move: the quit's escalation runs on the job's absolute schedule (the same bounds); a pid leaves `LIVE` at the reaper's reap; and LSP jobs now count in the reaper's pending count that `finish_background` waits for. `reap.rs` and the quit path are platform-sensitive (github-workflow.md §6), so the merge waits for `rust-macos`. | `lsp/client.rs`, `lsp/process.rs`, `reap.rs`, `sched.rs` | v0.2.16 |
| 2 | The coordinator's `stopping` records: stepped first in `begin_pass`; routing in `take_one`, `take_all` and `queued`; `wake_ms` and the `released` one-shot; the `held` gate in `Supervised::due`/`wake`; `then_start`; the `spawn_server` backstop. Sites S1, S2 and S4 call `begin`. `stop_servers()` finishes every record. `:checkhealth` `stopping`. `:untrust`'s "stopping". Q3's hurry in `stop_kinds`/`restart_kinds`. The `LspClient::drop` debug assertion, which lands with the S4 switch: in slice 1 it would fire on `retire_client`'s `drop(client)` (`supervisor.rs:357`). Tests T4-T13, T15, T16. Docs: `docs/design/lsp.md` (stop section); `render-and-frontends.md` (drop the "(#2528)" sentence); RFC-0046's blocking-cost amendment line; the D-087 amendment line; `spec/CONTEXT.md`. | `app/lsp_coordinator/{supervisor.rs, supervisor/command.rs, trust.rs, sync_poll.rs, sync_poll/sync_phase.rs, sync_poll/ingest.rs, lsp_coordinator.rs}`, `app/session/config_apply.rs`, `tests/pty_lsp_*.rs`, `tests/fixtures/lsp/scripted_server.py` | v0.2.16 |

Slice 2 is one PR because the rule is one rule. Switching some sites and not others would leave the rule
half-enforced. No PRD, capabilities or config-schema entry changes: no option is added and no capability
changes meaning. If the `:checkhealth` row's states are listed in `spec/capabilities.yaml`, slice 2 updates
that list.

### Tests (events, not wall time)

Unit tests use the injected clock (RFC-0046 R11), the coordinator's `fake_server` seam, and `reap::trace`.

| ID | Proves | Mutant it kills |
| --- | --- | --- |
| T1 | `ServerStop` with a client whose server does not reply: `step(now)` keeps it `Asking` for every `now < until`. At `until` it queues `exit` and closes the writer. A reply in the lane moves it on at the next `step` whatever `now` is. | `exit` sent before the grace; reply ignored |
| T2 | The `end_server` job, by `reap::trace` events: a leader that exits during the watch step gets `SIGKILL` to its group and is reaped, with no `SIGTERM`. A leader that does not exit gets `SIGTERM`, then `SIGKILL`, then a reap or a give-up. `hurry` moves the first signal up. | group kill skipped on exit (a helper survives); signal order swapped |
| T3 | `next_deadline()` is the earliest open grace, and `wake_ms` includes it. | timer omitted (the stop would stall until a key) |
| T4 | Restart gate: `restart_kinds` with a server held on `shutdown` leaves the kind `Recovering { due: Some(t) }` across passes. No process is spawned until `Done`, then exactly one. | gate only in `spawn_server`: `due` is cleared and no restart follows |
| T5 | `:lsp enable` after `:lsp disable` with a stop in flight leaves the kind `Recovering { due: Some(t) }` and does not spawn until `Done`. Then it spawns with no key typed. | the `held` gate removed from `due` |
| T6 | `:untrust` with a server held on `shutdown`: in the command's pass the coordinator holds no client, the server is sent nothing but `shutdown` (then `exit`), a `publishDiagnostics` it sends meanwhile stores nothing, an `applyEdit` gets `applied: false`, and the message reads "1 language server stopping". | lane traffic routed to the ingest as for a live client |
| T17 | The job's wake survives the lane close: begin a stop, `close_lsp` the kind's lanes (as `end_pass` does for S4), let the job end (a server that exits on `exit`). The scheduler's wake flag (`WakeState::pending`) is then set. This test alone kills the mutant "the job wakes through the server's lane pump". T16 covers that mutant and the look deadline together. | the job's pump is the lane's (cancelled) |
| T7 | `stop_servers()` finishes a record already in flight and a live client. A record past its grace adds no second `shutdown` wait (checked by `STOP_BATCHES` and the methods log). | a record forgotten at quit |

PTY tests are held on events: `RUSE_DEBUG_SHUTDOWN_GRACE_MS` is raised to `HANG_GUARD`, and the server answers
`shutdown` only once the test creates `go`. The reaper's watch step is raised with the same debug variable, so
the job does not `SIGTERM` the held server.

| ID | Proves | Mutant it kills |
| --- | --- | --- |
| T8 | For each of `:lsp stop`, `:lsp restart`, `:lsp disable`, `:untrust`, and `M-x eglot-reconnect` in the Emacs profile: once the methods log shows `shutdown`, the test types `iTYPED`/`TYPED` and waits for it on the screen *before* creating `go`. Then it creates `go` and waits for `exit` in the methods log. | the blocking stop: `TYPED` cannot appear until `go`, so the wait reaches `HANG_GUARD` |
| T9 | Restart order: the shim appends `start <pid>` to a shared log, and the server appends `exit <pid>`. After T8's echo, before `go`, the log holds one `start`. After `go` it reads `start A … exit A … start B`, with no key typed after `go`. | spawn not gated: `start B` before `exit A` (and the `register_lane` assertion fires) |
| T10 | Quit while a stop is in flight: `:lsp stop`, then `:q` while held. `ESC [?1049l` comes before the server's mark (#2421's assertion). The test creates `go` after it. The editor exits 0 and the server's pid is gone after the exit. | records dropped at quit: the pid survives |
| T11 | Q3 (if adopted): a second `:lsp stop` while held. `exit` reaches the methods log without `go`. | the hurry not wired |
| T12 | No busy passes while a restart is held. The debug-build pass counter (`RUSE_DEBUG_PASS_FILE`, which `pty_sched.rs:184`'s idle test reads) does not grow between two marks taken while the stop is held with the reaper's watch step raised. | `due: Some(now)` kept without the `held` gate: `wake_ms` is `Some(0)` every pass |
| T13 | `:lsp restart rust-analyzer` typed in a buffer of another kind (a `.txt` buffer focused). After `go`, `start B` appears with no key typed. | `due` cleared before the gate: no restart until a `.rs` sync |
| T14 | A `ServerStop` dropped mid-flight (unit test: begin, then drop while `Asking`). The `reap::trace` shows the pid reaped, and the drop returned only after the protocol ended. | `Drop for ServerStop` removed: no reap event before `HANG_GUARD` |
| T15 | Restart, then open a second `.rs` file during the stop, then `:untrust`, then `:trust`. With one `go` at the end, exactly one server process runs (the start log has `start A`, `exit A`, then one `start`). No `register_lane` assertion fires. | the R6c spawn not held, or `then_start` kept across `:untrust` |
| T16 | A crash whose leader keeps running. The server closes its stdout and keeps running, ignoring `SIGTERM`, so the end is `End::Silent`. The kind's restart is held behind the stop until the job reaps the leader after `SIGKILL`. The new server starts (`start B` in the log) with no key typed. | the job wakes through the server's own `Pump`, which `end_pass` has cancelled, and `Ending` has no fallback deadline: `start B` waits for a key, so the wait reaches `HANG_GUARD` |

The mutants are run by hand at each slice's review round and recorded in the PR bodies, as RFC-0049's slices
record theirs.

## Reference-level explanation

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

```rust
// lsp/client.rs (slice 1). Names are illustrative.
pub(crate) struct ServerStop { stops: Vec<Stopping>, phase: Phase, flush: Duration, look: Instant } // each Stopping owns its reap::ServerJob
impl ServerStop {
    pub(crate) fn begin(clients: Vec<LspClient>, grace: Duration, now: Instant, wake: Option<Pump>) -> ServerStop; // None: a blocking driver
    pub(crate) fn begin_for(clients: Vec<(String, LspClient)>, grace: Duration, now: Instant, wake: Option<Pump>) -> ServerStop; // slice 2: each client with its kind
    pub(crate) fn step(&mut self, now: Instant);          // never sleeps
    pub(crate) fn next_deadline(&self) -> Option<Instant>;
    pub(crate) fn take_one(&mut self, kind: &str) -> Step; // lane traffic while stopping
    pub(crate) fn queued(&self, kind: &str) -> Option<(usize, usize)>;
    pub(crate) fn holds(&self, kind: &str) -> bool;       // slice 2: the held gate
    pub(crate) fn hurry(&mut self, now: Instant);         // Q3 and quit: `exit` now, the job's watch cut
    pub(crate) fn is_done(&self) -> bool;
    pub(crate) fn kinds(&self) -> impl Iterator<Item = &str>;
}
impl Drop for ServerStop { fn drop(&mut self) { /* drive to Done, blocking, bounded */ } }

// reap.rs (slice 1): the job owns every signal and the reap of `pid`.
pub(crate) fn end_server(pid: libc::pid_t, watch_until: Instant, wake: Option<Pump>) -> ServerJob; // unregistered pump, or None // done flag + hurry
```

- **Where the pump comes from.** The loop's sites (S1, S2, S4) pass `Some(sched.pump())`, which is never
  registered.
- **The blocking drivers pass `None`.** These are `stop_all`, `LspClient::drop`, `Drop for ServerStop`, and
  #2421's `stop_servers` and the coordinator's `Drop`. They have no `Scheduler`, and `Pump::detached` exists
  only under `cfg(test)`. They wait on the job's done flag instead of a wake.

- The client's `stopped` flag is set at `begin`, so a `Drop` after it does nothing. The processes do not
  depend on that drop: the job ends them.
- One `begin` takes a batch, so N servers share each grace as #1016 requires. Records begun at different times
  keep their own deadlines.
- `process::LIVE` keeps each pid until the job is about to reap it, so suspend and the watchdog reach a
  stopping server and never a reaped one.
- If the reaper thread cannot be started, `end_server` falls back as `end_in_background` does: the escalation
  runs on the caller's thread, bounded. That is today's blocking cost, and it is logged.

Coordinator (slice 2):
- `stopping: Vec<StopRecord>`, each a `ServerStop` and its `then_start` kinds (as built in slice 2,
  `app/lsp_coordinator/stopping.rs`).
- `begin_pass` steps every record first, before `restart_due`. A record that reaches `Done` closes its kinds'
  lanes, applies its `then_start` (the kind becomes due now) and is dropped.
- `LaneKey::Lsp(k)` traffic goes to the live client of *k*, else to the record holding *k*. `queued(k)`
  likewise.
- `wake_ms` adds `next_deadline()`, and `Some(0)` once after a record reaches `Done` outside `begin_pass`
  (`released`).
- `Supervised::due(now, held)` and `wake(now, held)`: a held kind is neither due nor timed.
- `spawn_server(k)` refuses a held *k*: it logs, notes `then_start`, and returns.
- `running(k)`, used by `:lsp stop` and completion, counts a stopping *k* as running, so that Q3's second stop
  is accepted and hurries the record. `:lsp restart` treats it as restartable and hurries it too.

## Reference Invariants

- **INV-FAIL-BOUNDED (RFC-0046):** "never more than one live process per kind".
  - Kept by the `held` gate at `due`/`wake`, the `then_start` note and the `spawn_server` backstop.
  - Proven by a debug assertion in `Scheduler::register_lane` (`sched.rs:456`): no open lane has the same
    `LaneKey` and `Dir`.
  - Mutant: remove the gate. T9 and T15 then trip the assertion, because the new client registers
    `LaneKey::Lsp(k)` while the record still holds it.
- **The rule (#2421, #2528): no in-session stop blocks the loop.**
  - Gate (A, by RFC-0049's ladder): a debug assertion in `LspClient::drop` that the client is stopped, unless
    the thread is panicking or a blocking driver's scope is open. The drivers are `stop_all`,
    `Drop for ServerStop` and `stop_servers`; each opens the scope (a thread-local) while it runs.
  - The assertion is compiled out of unit tests (`cfg(not(test))`), where clients are dropped directly. The
    debug binary the PTY tests run has it.
  - Mutant: put `drop(client)` back in `retire_client` (S4). `pty_lsp_restart.rs`'s crash test then
    panics in the editor.
  - T8 is the end-to-end gate.
- **RFC-0046 "No overlap across a restart":** *K*'s old lanes close at `Done`, before the new ones register.
- **INV-TRUST-1:** no spawn while untrusted. `:untrust`'s cut-off is immediate, and its process bound holds in
  wall time.
- **INV-WAKE:** no new wake mechanism. The new callers of the proven `Waker` path are the reaper job, through an
  unregistered pump that no lane close can cancel, and the `released` one-shot. `Ending`'s re-armed look covers a
  lost wake.
- **INV-REPAINT:** no new post-paint step. What changes is painted in its pass.
- **INV-CHILD:** LSP's teardown moves onto `reap`, the sanctioned teardown. No new banned call. The non-Unix
  `try_wait` is a stated exception.
- **INV-SCHED-1:** no new thread.
- **#1923:** no server outlives the editor. `stop_servers()` finishes every record and job, and the jobs end
  the processes even without the records.

## Failure modes & Recovery

| Failure | Behaviour |
| --- | --- |
| Server never answers `shutdown` | `exit` after the grace, then the job's escalation. The editor stays responsive throughout. |
| Server survives `SIGKILL` (uninterruptible sleep) | given up after `KILL_GRACE`, the zombie leaked (as today). The record reaches `Done`, so a restart proceeds. |
| Server floods its lane while stopping | the lane's bound and the ingest budget apply as for a live server. Notifications are dropped. |
| Restart typed during a stop | coalesced, and the stop hurried (Q3). The new server spawns after `Done`. |
| `:trust` typed during `:untrust`'s stop | the spawn waits for `Done`. |
| The loop blocks during a stop (`:!make`, a filter, a slow write) | the process ends on the job's schedule regardless. Only the protocol steps and the restart wait for the loop. |
| Quit during a stop | finished by `stop_servers()` after the terminal restore, bounded as today. |
| Panic during a stop | the unwind drops the coordinator, and `Drop for ServerStop` finishes every record. The terminal has already been restored by the hook. The jobs end the processes regardless. |
| Suspend during a stop | the server is stopped with the editor. A deadline that runs out meanwhile is acted on after `SIGCONT`. |
| No reaper thread can be started | the job's escalation runs on the caller's thread, bounded (today's cost), and is logged. |

## Security impact

`:untrust`:
- The server is cut off in the command's own pass: nothing but `shutdown`/`exit` is written to it, and nothing
  it sends is applied or shown.
- Its process ends within 0.8 s of wall time, or 2.8 s when `SIGKILL`'s delivery stalls. This holds whatever
  the loop does next, because the reaper runs the schedule. Today the bound is the same, but it is paid with a
  frozen screen.
- Off Unix the bound is counted in passes (the stated exception).
- Q2 offers a shorter bound for `:untrust` only.

## Performance impact

- No sleep on the loop.
- About 5 timer passes, one pass per lane message, and one job wake for each stop. None while a kind is held.
- The quit's bound is unchanged.

## Compatibility & Migration

- There is no user-visible change except:
  - the absence of the freeze;
  - the `stopping` row;
  - `:untrust`'s "stopping".
- There is no config, wire format or file change.
- Recorded deviations (D-088):
  - from nvim: N2 (ruse ends the server), N4 (no second process) and N3's consequence (ruse always restarts);
  - from Eglot: E1 (asynchronous).

## Observability

- `lsp.stopped` is logged at `Done`.
- `:checkhealth` shows `stopping` and the stopping kind's lane queues.
- `sched_lane_closed` with reason `server_gone` at `Done`, as today.
- A refused spawn of a held kind is logged.

## Alternatives

(A-loop), (B), (C1) and (C2) are compared above.

## Rejected approaches

- **(A-loop).** Its process bound is counted in passes, and keeping it in wall time needs choke points that do
  not exist.
- **(B) as the fix.** The loop stays blocked. It is kept only as the rollback fallback.
- **(C1).** It needs all of (A)'s loop work and adds a thread per stop.
- **(C2).** It shrinks the freeze but does not remove it, and it loses #1016's flush time.
- **A gate only in `spawn_server`.** It loses the restart, or spins the loop if `due` is kept (review finding 1).
- **nvim's N2 and N4.** Each breaks a ruse guarantee: #1923 and D-087 respectively.

## Trade-offs

A restart after a hung server is late by up to the bound. Without the gate, the restart would overlap two
processes of a kind (nvim's N4). That is cheaper in latency and wrong for ruse's lanes and D-087.

The process half on the reaper gives up the injected clock for those steps. They are proved by `reap::trace`
events instead, as `reap.rs`'s own tests are.

## Re-evaluation conditions

- **`ChildHandle` lands (#2471/#2472).** `end_server` becomes its escalation, and nothing else changes.
- **A wake on a child's exit lands (RFC-0046 follow-up).** Replace the job's watch polling with it.
- **Remote language servers (RFC-0006).** The stop becomes protocol messages to the agent. The phases stay.
- **Lanes become keyed by client generation.** Revisit the gate against N4's overlap. D-087 would still forbid
  it.

## Open questions

None. All four were decided by the maintainer on 2026-12-18, each as recommended:

- **Q1 (decided by the maintainer, 2026-12-18):** option (A). The loop drives the protocol half, and the reaper
  ends the process.
- **Q2 (decided by the maintainer, 2026-12-18):** `:untrust` keeps the 500 ms shutdown grace. Its process bound
  holds in wall time through the reaper's schedule.
- **Q3 (decided by the maintainer, 2026-12-18):** a second stop or restart of a stopping kind escalates at once,
  wired as `ServerStop::hurry` in `stop_kinds` and `restart_kinds`.
- **Q4 (decided by the maintainer, 2026-12-18):** v0.2.16, after #2421 merges. Slice 2 lands as one PR, and if
  it is not ready at the cut, all of slice 2 moves to v0.2.17.

## Changes since review

Revision 2 answers an independent review of revision 1 (`b12c2d16`), which returned NOT READY with 14 findings.
Option A stands. This revision was rebased onto `6105cb6b`, which includes #2534 (INV-WAKE).

| # | Finding | Outcome |
| --- | --- | --- |
| 1 | COR high: a gate in `spawn_server` loses the restart (`due` cleared at `supervisor.rs:526-530`) or spins the loop (`Some(0)` at `sync_poll.rs:403`) | Gate moved to `Supervised::due`/`wake` (`held`). `due` is kept, no timer while held, and `spawn_server` is only a backstop. T4, T12, T13. |
| 2 | COR high (INV-WAKE): no pass guaranteed after `Done` | Records are stepped first in `begin_pass`, before `restart_due`. A `Done` elsewhere sets the `released` one-shot `Some(0)`. The reaper job wakes the loop through `Pump`. |
| 3 | COR medium: a `ServerStop` dropped before `Done` leaks its processes | `impl Drop for ServerStop` drives the stop to `Done`, and the reaper job ends the processes regardless. T14. |
| 4 | RG medium: "enforced by a type" overstated; tautological assertion | Replaced by two debug assertions with mutants: `register_lane` (no duplicate key and direction) and `LspClient::drop` (stopped, or a driver scope, or panicking). |
| 5 | MS medium: S4 understated | S4's row now separates `Exit` from `Silent`/`Malformed`, whose process may still run: about 0.3 s, up to about 2.3 s. |
| 6 | MS (security) medium: the `:untrust` bound is counted in passes | The process half moved to the reaper with an absolute schedule. The bound is now stated in wall time, and suspend is addressed. A-loop is recorded as rejected for this reason. |
| 7 | TG medium: missing tests | T12 (no busy passes), T13 (restart from another kind's buffer, no key), T14 (mid-flight drop), T15 (restart, open, `:untrust`, `:trust`), each with its mutant. |
| 8 | MS low: do not widen `try_reap` | No `reap` function is widened. The loop never reaps; the reaper job does. |
| 9 | MS low: off Unix `Child::wait` blocks | Off Unix, `Ending` uses `try_wait` per pass under the INV-CHILD `expect`, stated as an exception. |
| 10 | MS low: `queued` shows nothing for a stopping kind; `:untrust` says "stopped" | `queued` reads the record. The message becomes "N language servers stopping" (T6). |
| 11 | DOC: worst case | About 2.9-3.0 s, citing RFC-0046's 900 ms stdin-full case. |
| 12 | DOC: N5 probe stopped two clients | N5 cites the reviewer's one-client `rev2528/p5.lua`/`p5.out`. N4 cites both probes. |
| 13 | DOC: template sections, README row, D-092 | Guide-level explanation added. README Proposed row, D-092 (open) in `spec/DECISIONS.md`, and a `spec/CONTEXT.md` open-questions line added in this branch. |
| 14 | DOC: the case against C1 was partly wrong | C1 rewritten: held-reply tests and `Pump::spawn` work for it. It is rejected because it still needs (A)'s loop work and adds a thread. |

### Round 2

The round-2 review of `abb29a2a` and `e5c8ac24` returned NOT READY with eight findings. It kept the reaper
split.

| # | Finding | Outcome |
| --- | --- | --- |
| R2-1 | COR high (INV-WAKE): for S4 the job's wake goes nowhere, because `end_pass` cancels the lanes' pumps before `settle_ends`, and `Ending` has no deadline | The job wakes through a `Waker` clone that no lane owns (`Scheduler::waker()`). `Ending` has a fallback deadline at the end of the job's schedule. T16: a crash whose leader keeps running reaches `Done` and restarts with no key typed. (superseded in revision 4: an unregistered `sched.pump()`; a look deadline that only wakes) |
| R2-2 | COR med-high: an early return in `enable_kind` loses `:lsp enable` | The held clause is removed from `enable_kind`, and the `held` gate on `due` covers it. The premise sentence is reworded. T5's mutant is now "the `held` gate removed from `due`". |
| R2-3 | COR (process) medium: slice 1's `LspClient::drop` assertion fires on S4 | The assertion moves to slice 2, with the S4 switch. |
| R2-4 | COR medium: a reaped pid stays in `LIVE` | The job removes the pid from `LIVE` just before it reaps it, as `end_all` does. The sentences are corrected. |
| R2-5 | MS low: a server that replies early but ignores `exit` gets `SIGTERM` late | Writing `exit` cuts the job's watch to `min(watch, now + FLUSH_GRACE + EXIT_GRACE)`, which keeps today's timing. |
| R2-6 | DOC low: slice 1 does change behaviour | Reworded: no site changes, but the quit's escalation timing, how long a pid stays in `LIVE` and the reaper's pending count all move. The merge waits for `rust-macos`. |
| R2-7 | DOC low: 0.7 s and 0.8 s | One set everywhere: 0.7 s if the server exits on `exit`, 0.8 s with `SIGTERM`/`SIGKILL`, 2.8 s if `SIGKILL` stalls. |
| R2-8 | DOC low: three unstated details | Stated: `then_start` gives attempt 0, logged as `manual = true`; `released` is cleared in `begin_pass`, because `wake_ms` takes `&self`; `then_start` after `:untrust` does nothing, and that is harmless. |

### Round 3

The round-3 review of `688155be` returned NOT READY on two short points (R3-1, R3-2). It added a test finding,
an ordering finding and two API notes.

| # | Finding | Outcome |
| --- | --- | --- |
| R3-1 | COR medium: with the reaper as a second writer of `LIVE`, `signal_all`'s `try_lock` can skip SIGTSTP or SIGCONT | Suspend and continue take `lock()` on the loop thread. `try_lock` stays only in the watchdog's `hang_up_all`. The sentence that cited `try_lock` as the reason this is safe is replaced. |
| R3-2 | COR/DOC low-medium: `Ending.until` must not end the stop | `Ending` is left only on the job's done flag. Its look deadline is a wake only: derived from the graces the job was given (debug-raised ones included) plus `READER_GRACE`, then re-armed every `READER_GRACE`. The text says why: releasing early allows a second process of the kind (D-087), which `register_lane` would not see. |
| R3-3 | TG low: a test for the wake on its own | T17: after `close_lsp`, the job's end sets the scheduler's wake flag. |
| R3-4 | PTY test order | T15 now comes before T16. |
| API | `Waker::wake` is private; a hurry must not raise `PENDING` | The job uses an unregistered `sched.pump()`; `Waker::wake` stays private. Hurries are inbox messages that are not jobs and do not count in `PENDING`. Both are folded into slice 1. |

### Round 4: READY

The round-4 review of `5679f9ae` returned READY, with three low findings. They are folded in:
- `begin` and `end_server` take an `Option<Pump>`, and the blocking drivers pass `None`.
- The superseded parts of the round-2 row are marked.
- In slice 1 the reaper's `LIVE` guard covers only the `retain`.

### Accepted

The maintainer accepted the RFC on 2026-12-18, deciding Q1-Q4 as recommended (see [Open questions](#open-questions)).
