---
doc: rfc
project: ruse
title: "RFC-0046: Language-server supervision: restart a crashed server per kind with backoff, fail it after five crashes, `:lsp restart`"
summary: >
  A language server that crashes stays dead for the rest of the session: `lsp_tried` blocks any respawn, and the
  ended client is never dropped. D-040 still defers the supervisor; RFC-0010 and the stability design name its
  parts (restart policy, backoff, crash count, disable threshold) but give only an example schedule.
  This RFC re-scopes the LSP supervisor alone and decides it, keyed per kind (D-086):
  (1) a crash is #773's rule (a non-zero exit code, or a signal other than SIGTERM), an error reply to
  `initialize`, or stdout at EOF with no exit within the exit grace; a spawn failure is never retried;
  (2) restart on the next pass, then after 1 s, 5 s and 15 s; the fifth crash puts the kind in `Failed` for the
  session;
  (3) the crash count decays by one per 3 minutes Ready;
  (4) the user sees the existing `lsp.server_crashed` for the first crash of a run only, and one new warning
  `lsp.server_disabled` when the kind fails; restarts are logged as `lsp.restarted`;
  (5) a restart drops and reaps the ended client outside the ingest, closes its lanes before new ones register,
  leaves no request, window or task of the old client behind, clears the kind's diagnostics (and in-flight
  diagnostic jobs), and reopens the documents with the copied folder list in `initialize` (amending RFC-0045's
  restart order);
  (6) `:lsp restart [key]` zeroes the count and restarts a running, recovering, stopped or failed kind;
  (7) per-kind states named after the stability design (`Starting`, `Ready`, `Recovering`, `Stopped`,
  `Failed { code }`) and a `:checkhealth` row; `:untrust` clears all of it.
  The Health Registry and `SystemHealth` stay deferred. nvim restarts nothing on a crash but starts a server again
  on the next file open of its filetype; Eglot reconnects when the server lasted more than 3 s.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/lsp.md
  - ../../design/health-check.md
  - ../../design/stability-and-observability.md
  - ../../design/scheduler.md
  - ../accepted/RFC-0010-stability-observability.md
  - ../accepted/RFC-0041-error-codes-and-reports.md
  - ../accepted/RFC-0045-language-server-workspace-folders.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/capabilities.yaml
---

# RFC-0046: Language-server supervision: restart a crashed server per kind with backoff, fail it after five crashes, `:lsp restart`

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted 2026-12-13 by the maintainer, revision 3. The lead set the policy choices after the
  premise check on #963 and decided Q1-Q5 after the first review
  ([§ Changes since review](#changes-since-review)). At acceptance the maintainer reversed Q4: the Emacs profile
  gets `M-x eglot-reconnect` in slice 3, as the first of the `eglot-*` family (#2339).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-087](../../../spec/DECISIONS.md) (decided). On acceptance:
  - an amendment line is recorded on D-040, re-scoping the LSP supervisor only;
  - RFC-0045's restart order is amended (R6);
  - the #2326 edits listed in [§ Coordination](#coordination-with-2326) are made.
- **Issues:** #963 (v0.2.14). Touches #773 (crash reporting, shipped), #2006 / D-086 (per-kind servers and their
  folders), #2326 (retiring a server after an `initialize` error: this RFC takes that part into v0.2.14), #2010
  (request deadlines), #2213 / #2248 (retirement and the exit grace), #2249 (edit windows).
  - **Follow-ups in the next milestone:** waking the loop on a child's exit (SIGCHLD, kqueue `EVFILT_PROC`,
    pidfd); the remaining `:lsp` subcommands.
  - **Emacs profile:** `M-x eglot-reconnect` reaches R8 (slice 3). It is the first of the `eglot-*` family that
    #2339 (v0.2.15) completes for the other LSP commands.

## Summary

Today a language server that crashes is reported once (#773, `lsp.server_crashed`) and then nothing happens:
`lsp_tried` (`sync_poll.rs:440`) refuses to spawn the kind again, so hover, goto, diagnostics and the rest stay
off for the whole session unless the user quits. The ended `LspClient` also stays in the map. Its process stays
an unreaped zombie, and its threads live until quit (#963 comment 1).

This RFC adds a supervisor for language servers only, keyed per kind as D-086 requires.
- A crashed server is restarted on the next pass, then after 1 s, 5 s and 15 s.
- A fifth crash puts the kind in `Failed` for the session, with one warning saying how to retry:
  `:lsp restart <key>`. The count decays by one for every 3 minutes the server stays Ready.
- A restart retires the ended client outside the ingest: its requests, edit windows and tasks go, and it is
  dropped and reaped. Its lanes close before the new client's register, and its diagnostics are cleared.
- The kind's documents are reopened with the folders it had.
- A server that exits cleanly is `Stopped`. It is never restarted automatically, but the next file the user
  loads of that kind starts it, as nvim's FileType autocmd does.
- `:checkhealth` shows the per-kind state, and `:untrust` clears it.

## Motivation / Problem

- **A crash costs the session.** The realistic case is rust-analyzer running out of memory on a large
  workspace, where the kernel's OOM killer ends it with SIGKILL. rust-analyzer survives a proc-macro panic: the
  proc-macro server is a separate process. clangd can also crash on a malformed compile database. Each turns LSP
  off until the editor restarts, and the editor holds unsaved buffers, splits and undo history the user does not
  want to lose.
- **Commitments.** RFC-0010 §6: "an LSP crash restarts while editing continues", under a supervisor with
  "restart policy, backoff, crash count, disable threshold" and "escalating restart so a crash loop cannot eat
  CPU". `stability-and-observability.md` §6 says "LSP crash: restart; editing continues". §9 gives an *example*
  schedule (now, 1 s, 5 s, disable at the 5th, with the 4th missing). D-040 deferred the supervisor to the LSP
  slice. Its re-evaluation trigger fired when `apps/tui/src/lsp/` shipped, but D-040's 2026-12-09 amendment
  re-scoped only `ErrorCode` and says "the supervisor … stay[s] deferred". RFC-0041 item 4 reserves codes for
  "the supervisor's status (#963: `Failed { code }`, restart and disable notices)" without naming them.
  RFC-0045 § "#963" fixes a restart order. Nothing decides the schedule, the reset, what the user sees, or a
  manual command. Those are what this RFC decides.
- **Leaks.** An ended client is retired (#2213: its requests fail, and `end_pass` closes its lanes) but never
  dropped, so its process is not reaped (#963 comment 1). A restarted client starts `next_id` at 1
  (`client.rs:185`). `pending`, `solicits` and the `LspRequest` task records are keyed by `(server, request id)`
  (`lsp_coordinator.rs:323-325`, `sched/tasks.rs:23, 105, 133`), so any entry that outlived the old client would
  collide with the new one's ids (#963 comment 3).

## Evidence

### What nvim does (v0.12.7, the pin in `spec/parity/upstreams.yaml`)

- **No restart of the crashed client.** `Client:_on_exit` (`runtime/lua/vim/lsp/client.lua:1427-1470`) detaches
  every attached buffer and deletes the client. It reports `Client %s quit with exit code %s and signal %s` only
  for a non-zero code or a signal other than 0 and 15 (#773's rule). A restart happens there only if
  `_handle_restart` was set by a manual restart.
- **A new client on the next file open of the filetype.** `vim.lsp.enable` installs one `FileType` autocmd
  (`runtime/lua/vim/lsp.lua:646`). Its callback, `lsp_enable_callback` (`lsp.lua:520-568`), calls `vim.lsp.start`
  for each enabled config that can start on the buffer. After a crash, the next `:e` of a file of that filetype,
  or any newly opened one, starts a new server. A crashed server is therefore dead only until the user loads a
  file, not until `:lsp restart`. Moving between buffers already loaded fires no `FileType` and starts nothing.
  The new client is attached only to the buffer that fired the event. Other buffers that were attached to the
  crashed client stay without a server until they are reloaded.
- **Diagnostics are cleared at exit.** `_on_detach` ends with `vim.diagnostic.reset(namespace, bufnr)`
  (`client.lua:1398-1399`) for each attached buffer.
- **Manual restart.** `:lsp restart [client_name]` (`runtime/lua/vim/_core/ex_cmd.lua:126-131`) calls
  `Client:_restart` (`client.lua:927-945`). That stops the client and, on its exit, starts a new one with the
  same config and re-attaches the old client's buffers, each with `didOpen` and the current text. Without a name
  it restarts the clients attached to the current buffer.
  - **Errors at the pin carry no number:** `No clients attached to current buffer` (`ex_cmd.lua:107`),
    `No active clients named '%s'` (`:116`) and `Invalid subcommand '%s'` (`:161`).
  - **nvim 0.13 numbers them** E5805, E5806 and E5800 (measured on a local 0.13.0). This RFC maps those three
    conditions to two ruse codes (R8).
  - **`:lsp` with no argument** gives E471 (`ex_cmds.lua:1674`, `NEEDARG`).
  - **An exited client cannot be restarted** this way, because `get_clients` no longer finds it.
- **No backoff and no limit.** Every `FileType` event of the filetype starts a server, whatever its history.

### What Emacs does (Eglot, emacs-31.1, the pin)

- **Automatic reconnect, guarded by uptime.** `eglot-autoreconnect` defaults to 3 (`lisp/progmodes/eglot.el:444-450`):
  "only autoreconnect if the previous successful connection attempt lasted more than that many seconds".
  `eglot--on-shutdown` (`eglot.el:1472-1508`) reconnects on any shutdown the user did not request: a crash, and
  also a clean exit (only `eglot--shutdown-requested` suppresses it). It either warns "Reconnecting after
  unexpected server exit." and calls `eglot-reconnect`, or warns "Not auto-reconnecting, last one didn't last
  long." (`:1502-1508`).
- **Manual reconnect.** `M-x eglot-reconnect` (`eglot.el:1712`).
- **Cleanup.** The same hook turns `eglot--managed-mode` off in every managed buffer (`eglot.el:1474-1478`),
  which removes the server's Flymake diagnostics, and drops its list-only diagnostics (`:1491-1496`).

### What ruse does (on `e0f02b01`)

- **Exit detection.** `LspClient::check_exit` (`client.rs:483-497`) records the exit and logs `lsp.exited`. Today
  it also decides whether the exit is shown (`client.rs:491-493`). It keeps a crash (`is_crash`,
  `client.rs:790-793`) for `report_crashes` (`sync_poll.rs:713-724`). `exit_poll` (`client.rs:258`) and
  `grace_left` (`:247`) feed `wake_ms` (`sync_poll.rs:317`).
- **Retirement (#2213, #2248).** An ended client is retired once it is `settled` (its reader reached EOF, or the
  exit was seen more than `EXIT_GRACE`, 2 s, ago; `client.rs:241-243`).
  - `retire` (`sync_poll.rs:168-189`) takes in its last messages, calls `fail_requests`, and pushes the key onto
    `pass.closing`.
  - `end_pass` closes those lanes (`sync_poll.rs:353-355`).
  - `fail_requests` (`sync_poll.rs:246`) drops the key's `solicits`, fails its `pending` entries with one message
    and cancels their tasks.
  - The client itself is never removed.
- **The pass structure.** The ingest runs with `self.lsp` swapped out (`poll_clients`, `sync_poll.rs:557`).
  `register_lsp` (`sched.rs:459`) registers both lanes under `LaneKey::Lsp(server)`, the same key for every client
  of a kind.
- **An `initialize` error** is reported once as `language server <key> failed to initialize: <message>`
  (`lsp.request_failed`, `sync_poll.rs:581-591`). The server is not retired (#2326).
- **`revoke_trust`** (`lsp_coordinator.rs:449-479`) forgets every buffer, clears `pending` (but not `solicits`),
  cancels each server's tasks, closes its lanes and clears `lsp` and `lsp_tried`. Each client's `Drop`
  (`client.rs:815-845`) queues `shutdown`/`exit`, ends the process group (`process::end`) and waits up to 100 ms
  for the reader thread.
- **`forget_buffer`** (`lsp_coordinator.rs:603-611`) removes a buffer's diagnostics and forgets its
  diagnostics jobs (`diag_jobs.forget`).
- **The fake-server harness** (`lsp_coordinator.rs:272`, `fake_server` at `:3283`) starts an `sh -c` script as
  the server, which is what the tests below need.

## Decision criteria (fixed before the options)

1. A crash must not cost the session's LSP when the cause is transient.
2. A crash loop must be bounded in CPU, memory and messages. rust-analyzer costs about 0.5 GiB per process
   (RFC-0045), so a loop must not keep many alive.
3. The user is told what matters once, with a stable code (D-082), and is never flooded.
4. Deterministic tests: the backoff clock is injected, and no test sleeps for a real backoff.
5. Per kind, as D-086 decided. No new crate, and no Health Registry.

## Options

- **A. nvim's: no automatic restart; a new server on the next file load of the kind; `:lsp restart`.** Parity,
  and small. It only half meets criterion 1:
  - The server comes back only when the user loads a file, and only for that file.
  - Every other buffer of the kind stays without diagnostics until it is reloaded.
  - Until the user loads a file, every request reports "language server exited".
  - Nothing bounds a server that crashes on every start: each file load starts it again.
- **B. Eglot's: reconnect if the last connection lasted more than N seconds, else stop.** One rule, no counter.
  It stops at the first quick crash (a server that crashes 2 s into indexing is never retried). With a
  long-lived server it allows an unbounded number of restarts, clean exits included.
- **C. Escalating backoff, a decaying crash count, a failure threshold, a restart on load for a stopped kind,
  plus `:lsp restart`** (the stability design §9, completed). Meets every criterion at the cost of a small state
  machine per kind.

## Recommendation

**C.** It keeps what nvim does: a stopped server starts again when the user loads a file of its kind, and
`:lsp restart` exists. It adds what nvim leaves to the user:
- after a crash every buffer of the kind gets its server back, not only a reloaded one;
- the user does not need to reload a file to get there;
- a crash loop is bounded.

Eglot shows that restarting automatically is an accepted editor behaviour, and the escalation and the threshold
bound what its uptime guard leaves open.

## Guide-level explanation

You are editing Rust and rust-analyzer is killed for running out of memory. The message line shows the warning
it shows today: `language server rust-analyzer quit with exit code 0 and signal 9`.
- The server is started again at once, and its diagnostics vanish until the new server publishes. Hover and goto
  work again as soon as it has started.
- If it keeps crashing, ruse waits 1 s, then 5 s, then 15 s before trying again, and shows nothing more.
- On the fifth crash it gives up for the session and says so once:
  `language server rust-analyzer disabled after 5 crashes; :lsp restart rust-analyzer to retry`.
- An LSP command after that says `hover failed: language server disabled; :lsp restart rust-analyzer`.

`:lsp restart` (the focused buffer's server) or `:lsp restart rust-analyzer` stops the server if it runs and
starts it again with a count of 0. That works even after the kind has failed.
- `:checkhealth` shows each server's state: `ready`, `recovering: attempt 2, next start in 1.0 s`,
  `failed: disabled after 5 crashes`.
- Every 3 minutes a server stays ready takes one crash off its count.
- A server that exited cleanly on its own is left stopped. Opening or re-reading a file of its kind starts it
  again.

## Reference-level explanation

### R1. Scope (amends D-040)

D-087 re-scopes the **LSP supervisor** only.
- The multi-component Health Registry, the `SystemHealth` aggregate, the diagnostic bundle and trace propagation
  stay deferred under D-040.
- INV-STATUS stays not enforced. The per-kind state (R7) is data the coordinator owns and `:checkhealth` reads.
  It is not a registry, and the status line shows nothing new.
- Terminals, the remote runtime and plugins are not supervised by this RFC.

### R2. What is a crash

A **crash** of kind *K* is one of:

1. **Its process exits with a non-zero code or a signal other than 0 and 15.** This is `is_crash`, #773's rule
   and nvim's N10 condition. It applies whether or not `initialize` was answered.
2. **It answers `initialize` with an error reply.** The client is retired at once, which takes over that part of
   #2326 ([§ Coordination](#coordination-with-2326)).
3. **Its stdout reached EOF and no exit was seen within the exit grace** (`exit_poll` gives up after
   `EXIT_GRACE`, 2 s). The server stopped talking and is not known to have ended. Dropping it ends its process
   group (R6), and the crash is counted. Its first-of-run text is
   `language server <key> closed its output and did not exit`, under the same code `lsp.server_crashed`.

These are **not** crashes:

- **A clean exit (code 0) or SIGTERM.** The kind goes to `Stopped` and is logged only, as today. It is never
  restarted automatically. It starts again on R6b's load rule or on `:lsp restart`.
- **A spawn failure** (the program is missing, not on `PATH`, or not executable). It is never retried.
  - It is reported with N9 (`lsp.spawn_failed`) at most once a session per key, by a guard that records
    *N9 shown for this key*, not "a spawn was tried". `lsp_tried` is set on a successful spawn too.
  - The kind goes to `Failed { code: lsp.spawn_failed }`, with no `lsp.server_disabled` message.
  - A spawn that fails during an automatic restart is handled the same way. This covers a binary removed after a
    good first start: the N9 guard is still clear then, so N9 is shown.
  - `:lsp restart` retries the spawn, and if that fails, N9 is shown again because the user asked.
- **A degraded server** (it stopped reading its input: a queue refusal). It is alive, and #2010's deadline
  reports the symptom. It is not supervised (decided, Q3).

### R3. The schedule

| Crash (count after it) | Action |
| --- | --- |
| 1 | restart on the next pass (deadline = now) |
| 2 | restart after 1 s |
| 3 | restart after 5 s |
| 4 | restart after 15 s |
| 5 | `Failed { code: lsp.server_disabled }` for the session |

The constants are `BACKOFF = [0, 1 s, 5 s, 15 s]` and `FAIL_AT = 5`, with no config key (decided, Q1). A crash
loop costs at most 4 restarts in about 21 s plus four `initialize` times, with one live process at a time.

The delay is a **deadline** `due = crash_seen + BACKOFF[count - 1]` stored in the kind's state. `wake_ms` takes it
as one more candidate beside `grace_left`, `exit_poll` and the request deadlines (`sync_poll.rs:317-335`).
- A deadline already due gives 0 ms, so the loop runs the next pass at once.
- The restart itself happens in that next pass, not in the pass that saw the crash (R6).

### R4. Decay

The count **decays by one for every full 3 minutes the server stays `Ready`**, Ready meaning `initialize` was
answered with a result.
- **When it is applied:** the decay is computed when a crash is seen and when `:checkhealth` shows the count:
  `count = count.saturating_sub(ready_for / 180 s)`. Only the Ready time of the client that just crashed counts.
- **Cost:** nothing needs a timer or a wake for it.
- **Run:** a **run** starts with a crash seen at a count of 0 after decay. That crash is the one shown (R5).

**What it bounds, honestly.**
- **Total crashes:** at most `4 + (the session's Ready time) / 3 min` before the kind fails.
  - A pattern of quick crashes separated by short Ready spells fails within a few cycles. For example, 4 crashes
    then 4 minutes Ready gains 4 and loses 1 per cycle.
  - Under R4's first draft (a reset to 0 after 3 minutes) that pattern looped forever.
- **Rate:** crashes can continue for the session at most at one per 3 minutes of Ready time.
  - So a server killed for memory every 4 minutes is restarted every 4 minutes for as long as it keeps doing it.
  - Each of those crashes starts a new run and shows its warning. That repeated message is the user's signal to
    act: `:lsp restart` will not help, but closing a project or raising memory will.
- **A hard total cap** (fail after N crashes a session whatever the Ready time) would end that loop too. It is
  not adopted: a server that gives 4 good minutes between crashes is still worth having.

### R5. What the user sees and what is logged

The coordinator, not `check_exit`, decides whether a crash is shown and with which code.
- `check_exit` keeps recording the exit and returns the status.
- The `lsp.exited` and `lsp.request_failed` log records of a supervised crash are written by the coordinator's
  crash handler, after decay and counting, so each carries the code it was shown with (D-082: one record, on the
  owner's event).

| Event | Message line | Log record |
| --- | --- | --- |
| First crash of a run (exit) | `language server <key> quit with exit code <n> and signal <s>`, Warning, `lsp.server_crashed` (unchanged, N10) | `lsp.exited` with `error_code = lsp.server_crashed` |
| First crash of a run (EOF, no exit) | `language server <key> closed its output and did not exit`, Warning, `lsp.server_crashed` | `lsp.exited` (`crashed = true`, no status) with `error_code` |
| First crash of a run (`initialize` error) | `language server <key> failed to initialize: <message>`, Error, `lsp.request_failed` (unchanged) | `lsp.request_failed` (`kind = lsp.initialize`) with `error_code` |
| Later crashes of the run | nothing | the same events with no `error_code` |
| Each restart (automatic or manual) | nothing | new `lsp.restarted` (info): `server`, `attempt` (1-4, 0 for manual), `delay_ms`, `manual` |
| The 5th crash | `language server <key> disabled after 5 crashes; :lsp restart <key> to retry`, Warning, **`lsp.server_disabled`** (new) | that crash's event carries `error_code = lsp.server_disabled`; no second record |

A request the user makes on a buffer of kind *K* while *K* has no client that answers is not sent. It is reported
as `lsp.request_failed` (`<feature> failed: <reason>`, no new code), with the reason chosen by state:

| State | Reason |
| --- | --- |
| `Recovering`, waiting for the deadline (no client) | `language server exited` (today's text, `silent_reason`) |
| `Recovering`, spawned and not Ready | as `Starting` today: the request waits for `initialize` like any request to a starting server |
| `Stopped` | `language server stopped; :lsp restart <key>` |
| `Failed` | `language server disabled; :lsp restart <key>` |

### R6. Restart: retire, drop, clear, reopen

**R6a. At the crash.** Retirement (`retire`, once the client is `settled`) and the end of the client are two
steps, because `settled()` is true at reader EOF (`client.rs:241-243`). That usually comes before `check_exit` has
seen the exit. Dropping the client then would run `process::end` (`process.rs:113-123`: a 100 ms wait, then TERM
and KILL), which throws the exit status away. A clean exit, a crash and EOF without an exit could then not be
told apart, R2's case 3 could never fire, and a server about to exit 101 could be TERMed and counted as no crash.
So:

- **Retire as today.** At EOF the client is retired as today: its requests fail and its lanes close in
  `end_pass` (#2213). It stays in `self.lsp`, and `exit_poll` keeps waking the loop to look for the exit.
- **Record the end only once its cause is known.** The pass records `pass.crashed.push((key, cause))` only when
  one of these holds. Cases 1 and 2 are recorded by `begin_pass` after its `check_exit(now)` loop
  (`sync_poll.rs:142`), which `exit_poll` wakes: after the EOF retirement K has no lanes, so the ingest never
  visits it again. Case 3 is recorded by the ingest.
  1. `check_exit(now)` saw the exit: a crash or a clean exit, by `is_crash`;
  2. `eof_at + EXIT_GRACE <= now` with no exit seen (failure case 3);
  3. an `initialize` error was taken in (failure case 2).
- **A clean exit takes the same path,** with the cause `Clean`, and ends in `Stopped`.
- **Act in `end_pass`.** The ingest runs with `self.lsp` swapped out (`sync_poll.rs:557`), so neither recorder
  acts on the cause itself. Everything below happens in `end_pass`, after the swap is restored:

1. **Fail and cancel.** `fail_requests(key, reason)` drops *K*'s `solicits`, fails its `pending` entries with one
   message (#773), and cancels their tasks. Then `tasks.cancel_server(key)` cancels any remaining `LspRequest`
   record of *K*.
   - For a crash the reason is `language server exited`, as today.
   - For a manual restart (R8) the reason is `language server restarted`, and the failures are quiet: logged, not
     shown.
2. **Invariant: nothing of the old client survives.** After step 1, no `pending`, `solicits` or `LspRequest` task
   entry keyed by *K* remains. A `debug_assert!` checks the three maps before the drop. That is why no generation
   key is needed: the new client's request ids start at 1 against empty maps. `revoke_trust` gets the same
   treatment: it clears `solicits` too, which it misses today.
3. **Copy out** the client's folder list (D-086: it lives on `LspClient`) and the set of documents open to it
   (`lsp_docs` entries with `server == K` and the client's generation).
4. **Close the lanes, then drop.** `sched.close_lsp(key)` for *K*, as `end_pass` does for `pass.closing`
   (`sync_poll.rs:353-355`). Then the client is removed from `self.lsp` and dropped.
   - `Drop` queues `shutdown`/`exit` (harmless to a dead process), ends the process group, which also ends any
     grandchild holding stdout (#2213), reaps it, and joins the reader for up to 100 ms.
   - Because this happens in `end_pass` of the pass that saw the crash, the old lanes are closed before any later
     pass's `register_lsp` registers the new client's lanes under the same `LaneKey::Lsp(K)` (`sched.rs:459`).
5. **Clear diagnostics.** For every buffer that was open to *K*, remove its diagnostics, call
   `diag_jobs.forget(id)` so a `publishDiagnostics` conversion still in flight on the pool is dropped
   (`forget_buffer` does both, `lsp_coordinator.rs:609-610`), and drop *K*'s publishes taken in this pass from
   `drained.publishes`.
   - The ingest tags each stashed publish with its server key for this.
   - Stale diagnostics from a dead server would otherwise stay anchored (#778) and look current, and a late job
     or a stashed publish would bring them back.
   - nvim (`client.lua:1398-1399`) and Eglot (`eglot.el:1474-1478`) also clear them.
6. **Count and decide** (R2-R5), log the record, and set the state: `Recovering { attempt, due }`, `Stopped` or
   `Failed { code }`.

**R6b. The restart.** In a later pass's `begin_pass`, before `sync_focused`, each kind in
`Recovering { due <= now }` is restarted if three things hold:
- the workspace is trusted;
- at least one document from R6a step 3 still exists;
- that document still passes the trust filter (INV-TRUST-1, #1933).

The restart:

1. **Spawn.** The spawn runs in `LspCoordinator.cwd` under the D-077 environment policy, and `register_lsp`
   registers its lanes.
2. **`initialize` carries the copied folder list.** `spawn_with` already takes an `Option<Vec<Folder>>`
   (`client.rs:114-116`). The canonical working directory stays `rootUri` and the first folder. Under the
   `RUSE_LSP_ROOT=cwd` kill-switch the restart passes `None`, as the first start does (D-086).
   - This is simpler than re-adding the folders afterwards, and it works for a server that declares
     `workspaceFolders.supported` without `changeNotifications`.
   - It **amends RFC-0045 § "#963"**, which said `initialize` with the working directory and then the folders
     re-added.
   - D-086's other rules are unchanged: the list stays on `LspClient`, and folders are deduplicated and never
     removed.
3. **Reopen.** Send `didOpen` for each document with its current text and a fresh `LspDoc` (RFC-0044: the
   version and the last-sent text are per generation). The focused document goes first, then the rest by
   `DocumentId`.
   - **The `reopen` list.** The documents from R6a step 3 are kept per kind as
     `Supervised.reopen: Vec<DocumentId>`, from the crash until each document is opened to the new client, so
     the list carries over across passes. A document wiped meanwhile is removed from it (`forget_buffer`).
   - **This is new machinery.** Today only the focused buffer, and buffers whose text moved (#783), are synced
     to a server. Reopening every unfocused document at a restart walks the `reopen` list through the RFC-0044
     path under the existing per-pass budget (`moved_budget`, `doc_sync.rs`). What the budget defers stays on
     the list for later passes.

If no document remains at the deadline, *K* stays `Recovering` with its deadline passed, and the next sync of a
file of kind *K* spawns it with that file. A `Failed` kind is never spawned by focus or load.

**R6c. A stopped kind and file loads.** A `Stopped` kind is spawned again when the user loads a file of that kind:
- `:e`, `:e!` or `:edit <file>`;
- a file named at startup;
- `:split <file>`, `:new <file>`, `:find`;
- any path that reads a file into a buffer.

This is nvim's `FileType` behaviour (`lsp.lua:520-568`). Focusing a buffer already loaded does not start it, as
moving between loaded buffers fires no `FileType` in nvim. The load paths mark the document "loaded" for the
coordinator, a new hook. The coordinator's next sync of a marked document of a `Stopped` kind spawns it, with a
count of 0, and reopens that kind's other documents as R6b does.

**`Failed` is not restarted by a load.**
- A kind failed after 5 crashes would restart its crash loop on every `:e`, with no backoff and no message after
  the first.
- A kind failed on a spawn would repeat the spawn on every load, for a binary that is still missing.
- The `lsp.server_disabled` message names the one way back, `:lsp restart`, and the request failures repeat it.

### R7. State per kind

The names follow `stability-and-observability.md` §11.1 (`ServiceStatus`):

```rust
enum ServerState {
    Starting,                                   // spawned by first use, `initialize` not answered
    Ready { since: Instant },                   // `initialize` answered with a result
    Recovering { attempt: u32, due: Instant },  // crashed; restart due at `due`, or restarted and not Ready yet
    Stopped,                                    // exited cleanly or by SIGTERM; never restarted automatically
    Failed { code: ErrorCode },                 // `lsp.server_disabled` or `lsp.spawn_failed`
}
struct Supervised {                                      // HashMap<String /* kind */, Supervised>
    state: ServerState,
    crashes: u32,          // the decaying count (R4)
    session_crashes: u32,  // every crash this session, for `:checkhealth` (R9)
    reopen: Vec<DocumentId>, // documents still to reopen to the new client (R6b)
}
```

- **Departures from §11.1, recorded:**
  - `Degraded` is not used: a degraded server is not supervised (Q3).
  - The crash edge goes `Ready → Recovering` directly, where §11.1 draws `Degraded → Recovering`.
  - §11.1's `Recovering → Failed` is the 5th crash. The lead's draft name `Disabled { code }` is replaced by
    §11.1's `Failed { code }`, and the user-facing word stays "disabled" (the code `lsp.server_disabled`).
- **The spawn gate.** This map replaces `lsp_tried` as the spawn gate: a key with an entry is spawned only as R6b
  or R6c allow. `lsp_tried` becomes the N9 guard ("N9 shown for this key", R2).
- **A restarted server** stays `Recovering { attempt }` until it is Ready, so `:checkhealth` shows the run. For
  requests it behaves as `Starting` (R5).
- **Logging.** Transitions are logged by R5's events. No separate state-change event is added (D-082's
  one-record rule).

### R8. `:lsp restart [key]`

- **Parse.** `:lsp` is already in the Ex table (`ex_table.rs:283`, `EXTRA | NEEDARG`). With no argument it gives
  E471, as in nvim.
  - `restart` is the only subcommand.
  - Any other gives `Invalid subcommand '<sub>'` (Error, **`lsp.bad_subcommand`**), nvim's v0.12.7 text.
  - That includes nvim's `stop`, `enable` and `disable`. That is a **temporary divergence**: nvim accepts them,
    and the follow-up issue adds them (decided, Q2).
- **Target.** With a key: that kind. With none: the focused buffer's kind.
  - If the workspace is untrusted, the untrusted notice is shown, as for every LSP command (#2005).
  - If the key has no state (never started this session), the error is `No active clients named '<key>'`.
  - With no key and no server for the focused buffer, it is `No clients attached to current buffer`.
  - Both are Errors with **`lsp.no_client`**, using nvim's texts. nvim 0.13's E5805 and E5806 are both "no
    client", so one ruse code covers both. E5800 maps to `lsp.bad_subcommand`.
  - **Unlike nvim**, a `Recovering`, `Stopped` or `Failed` kind is accepted, because restarting it is the
    purpose.
- **Effect.** The count goes to 0 and the kind is spawned now. A live client is retired first, as in R6a steps
  1-5: its in-flight requests fail quietly with the reason `language server restarted`. This is not a crash: no
  message is shown, and `lsp.restarted` is logged with `manual = true` and `attempt = 0`.
  - In `Recovering`, the pending deadline is dropped.
  - The spawn and reopen run in the next pass, exactly as R6b, with no wait.
  - If the spawn fails, N9 is shown and the state is `Failed { lsp.spawn_failed }`.
- **Completion.** `:lsp ` completes `restart`, and `:lsp restart ` completes the keys that have state, as nvim's
  `lsp_complete` does.
- **The Emacs profile** reaches it as `M-x eglot-reconnect` (Eglot's name, `eglot.el:1712`). `M-x` resolves
  only Emacs command names (`feed_cmdline.rs:450-460`), so the name is added to that table and runs R8 for the
  focused buffer's kind, with the same errors. Without it a failed kind could not be re-enabled from the Emacs
  profile at all (Q4, decided by the maintainer). It is the first of the `eglot-*` family; #2339 adds the rest.

### R9. `:checkhealth`

One row per kind with state, `lsp server: <key>`:

| State | Text | Level |
| --- | --- | --- |
| Starting | `starting` | OK |
| Ready | `ready; crash count <n> (<m> this session)` (`n` after R4's decay; `m` every crash of the kind this session) | OK |
| Recovering | `recovering: attempt <a>, next start in <t>`, or `recovering: attempt <a>, starting` | WARN |
| Stopped | `stopped: exited cleanly; :lsp restart <key>` | OK |
| Failed (crashes) | `failed: disabled after 5 crashes (lsp.server_disabled); :lsp restart <key>` | WARN |
| Failed (spawn) | `failed: <program> is not installed, not on PATH, or not executable (lsp.spawn_failed)` | WARN |

The `<t>` is computed against the clock `:checkhealth` is given, so a test reads a fixed text.

### R10. `:untrust` and re-trust

`:untrust` (`revoke_trust`) drops every client, as today, and also clears `solicits` (R6a step 2) and the
supervisor map. Clearing the map cancels every backoff deadline. Nothing restarts while untrusted, because R6b
checks trust at the deadline and no entry survives. Re-trusting starts fresh: there is no entry, the count is 0,
and the next focus spawns as at startup.

### R11. The clock and the wake

- **The clock is injected.** The supervisor's entry points take `now: Instant`: `on_crash(key, cause, now)`,
  `restart_due(now)` and `wake_ms(now)`. That is how `expire(now, …)` (`sync_poll.rs:212`) already works for
  #2010. The session passes `Instant::now()`, and the tests pass synthetic instants.
- **The client's exit clock is injected too.** `LspClient::check_exit(now)`, `exit_poll(now)`,
  `grace_left(now)` and `settled(now)` take `now`, and `eof_at` and `exited_at` are stamped with it, not with
  `Instant::now()` (`client.rs:491, 497` today). Otherwise R6a's grace (case 3) could only be tested by waiting a
  real 2 s.
- **Exits are still seen through `exit_poll` (#773).** On Unix the loop gets no wake on the exit itself when a
  grandchild keeps stdout open (#963 comment 2). This RFC keeps `exit_poll` timing. Waking on a child's exit
  (SIGCHLD, kqueue `EVFILT_PROC`, pidfd) is a follow-up issue in the next milestone.

## Reference Invariants

- **INV-FAIL-BOUNDED:** a crash costs at most 4 automatic restarts per run, and decay bounds the crashes of a
  session to `4 + Ready time / 3 min`. There is never more than one live process per kind.
- **Blocking cost:** retiring a client blocks the loop in `Drop`.
  - About 100 ms for a crashed server: the process is already gone, and only the reader join waits.
  - About 300 ms for a live one (manual restart): `process::end` waits up to its exit and term graces, 100 ms
    each, then the reader join.
  - Up to 2 s in the worst case: `reap::KILL_GRACE` for a process that survives SIGKILL's delivery.
  - That cost is paid once per restart and is the same `Drop` that `:untrust` pays today.
  - *Amended 2026-12-13 (#1016, `SHUTDOWN_GRACE`):* stopping a live server now waits up to 500 ms for its
    `shutdown` reply before `exit`, and up to 100 ms (`FLUSH_GRACE`) for the writer to put `exit` in the pipe.
    A live server that ignores `shutdown` and `exit` costs about 800 ms (500 + 100 exit + 100 term + up to
    100 reader join; 900 ms with its stdin full), and up to about 2.9 s with `reap::KILL_GRACE`. One that
    answers costs its reply time plus at most about 300 ms. Servers stopped together (quit, `:untrust`)
    share each bound, so N servers cost one, not N.
  - *Amended 2026-12-19 (RFC-0050, D-092, #2528):* no stop inside the session blocks the loop any more. A
    retired client moves into a stop record that the loop steps (its `shutdown` reply read off its lane, its
    graces as timer deadlines), and the reaper thread ends its process on its own schedule; the bounds above
    are now how long the server may live, not how long the loop waits. Only the quit waits, after the terminal
    is restored (#2421). The kind's restart waits for the old stop, so the two invariants below hold as
    before.
- **No overlap across a restart:** no `pending`, `solicits` or `LspRequest` task entry of *K* survives the old
  client's drop (debug-asserted), and *K*'s old lanes are closed before its new lanes register.
- **INV-TRUST-1:** no restart while untrusted, and no document outside the trusted roots is reopened. `:untrust`
  cancels every deadline.
- **INV-STATUS:** unchanged and still not enforced. The per-kind state is not a Health Registry, and the status
  line shows nothing new.
- **INV-ERR-CLASS / D-082:** each shown failure has one code and one log record. `lsp.restarted` is an event name,
  not an error code.
- **D-086:** state is per kind, and a restarted server gets the kind's folder list.

## Failure modes & Recovery

| Failure | Behaviour |
| --- | --- |
| A server crashes on every start (a bad config) | 5 crashes in about 21 s plus init times; one message at the first crash and one at the failure |
| A server crashes on one file's `didOpen` | it crashes again after each reopen and fails after 5; `:lsp restart` after closing the file recovers |
| A server runs out of memory every few minutes | every crash after 3 Ready minutes is a new run: reported and restarted at once (R4's honest bound) |
| A server exits cleanly on its own | `Stopped`; the next file load of its kind, or `:lsp restart`, starts it |
| The binary is removed mid-session | the restart's spawn fails: N9 once (the guard is "shown", not "tried"), `Failed { lsp.spawn_failed }` |
| stdout closes and the process never exits | counted as a crash at the end of the exit grace; `Drop` ends the group |
| A crash while untrusted, or `:untrust` during a backoff | nothing restarts, and the state is cleared |
| The user edits during a backoff | the edits stay in the buffer; `didOpen` at the restart carries the current text |

## Security impact

A restart runs the same program under the same trust grant and environment policy (D-077) as the first start.
It never escalates. `:untrust` cancels all restarts. Logs carry the server key, numbers and codes, never paths
or text (the stability privacy default).

## Performance impact

A restart reuses the startup path, so rust-analyzer re-indexes (seconds, and about 0.5 GiB) on each restart.
That bound is why the threshold is 5. Reopening unfocused documents is spread over passes by the existing budget
(R6b). Retiring a client blocks the loop for R6a's `Drop` cost. The per-pass cost is one map lookup per kind and
one more `wake_ms` candidate. Nothing changes for a session without crashes.

## Compatibility & Migration

- **Visible changes:**
  - a crashed server comes back;
  - a failed kind shows one new warning;
  - `:lsp restart` exists;
  - `:checkhealth` gains rows;
  - a crashed server's diagnostics are cleared (today they stay);
  - an `initialize` error is retired and retried;
  - a cleanly stopped server comes back on the next file load.
- **PRD F-014:** the criterion "and the server is not restarted (#773, RFC-0041 N10)" is replaced (below).
- No config key and no saved-state change. Rollback is per slice, below.

## Observability

- New event `lsp.restarted`.
- `lsp.exited` and `lsp.request_failed` for a supervised crash are written by the coordinator, carrying
  `lsp.server_crashed` on the first crash of a run and `lsp.server_disabled` on the failing one.
- The new `:checkhealth` rows are described in R9.
- `stability-and-observability.md` lists `lsp.restarted` in its v0 event list.

## Side effects

| Side effect | Mitigation |
| --- | --- |
| A server that crashes on a given file crashes 5 times before it fails | about 21 s plus init times; one message at the start and one at the failure; then off until `:lsp restart` |
| A periodic out-of-memory crash loops for the session | each crash is reported (a new run); R4 states the bound; a hard cap was rejected |
| Diagnostics disappear at a crash | nvim and Eglot do the same; stale diagnostics from a dead server would mislead more |
| A restart costs a re-index and a `Drop` of up to about 800 ms (900 ms with its stdin full; about 2.9 s worst; about 300 ms plus its reply time for a server that answers `shutdown`; amended #1016) | bounded by the threshold and the decay |
| An `initialize` error is now retired and retried | it was a dead server; retrying covers a transient cause and the threshold covers a permanent one |

## Rollback

Each slice reverts alone. Reverting slice 2 returns to "not restarted" (slice 1's drop and reap can stay).
Reverting slice 3 removes `:lsp restart`, and a failed kind then stays off for the session, as a crashed one does
today.

## Alternatives

Options A and B above. Also considered:
- **A sliding crash window** (for example 5 crashes in 5 minutes) instead of decay. Rejected: more state for
  about the same bound.
- **R4's first draft, a reset to 0 after 3 Ready minutes.** Replaced by decay, which bounds the total and not
  only the rate.

## Rejected approaches

- **Going quiet about a repeated crash after the first run** (for example, an out-of-memory kill every 4 minutes,
  R4). Rejected: each run warns once, as nvim and Eglot warn on every unexpected exit, because each crash costs
  the user a re-index and the cause is theirs to fix. `:checkhealth`'s Ready row shows the session total
  (`ready; crash count 0 (7 this session)`), so the pattern is visible without a new message.
- **Restart on a clean exit.** A server that exits 0 was told to, or chose to. nvim and #773 treat it as not a
  failure. Eglot does reconnect on one, and ruse instead starts it on the next file load, as nvim does.
- **Restart a failed kind on a file load.** That would restart the crash loop with no backoff (R6c).
- **Retry a spawn failure.** A missing binary does not appear by waiting, and retrying would repeat N9.
- **Keying requests by client generation.** Not needed once nothing of the old client survives its drop (R6a
  step 2). The generation keys would have added a field to three maps for a state the invariant rules out.
- **A supervisor for every component now.** Terminals have their own lifecycle, and the remote runtime and
  plugins do not exist yet. Building the registry before they do is the over-design D-040 warned against.
- **Keeping the crashed server's diagnostics until the new server publishes.** They describe text the dead
  server last saw, and a restart can take seconds.
- **A hard cap of crashes per session.** It would fail a server that is useful between rare crashes (R4).

## Trade-offs

- Differs from nvim, which restarts nothing on a crash and leaves other buffers without a server until they are
  reloaded. Matches Eglot's direction with a bound Eglot lacks.
- The schedule is fixed in code, with no tuning until a user needs it.
- One count per kind, so one bad file can fail the kind for every file (D-086's one server per kind).

## Risks

- **A server that hangs without exiting** is not detected. RFC-0010's health check and timeout are not in this
  RFC. #2010's request deadline reports the symptom, and `:lsp restart` is the remedy.
- **A server that crashes after `didOpen` of the focused file** costs 5 re-indexes before it fails.
- **The load hook (R6c)** must cover every path that reads a file into a buffer. A missed path means a stopped
  server does not come back on that path, which is today's behaviour, not a regression.

## Re-evaluation conditions

- A user needs a different schedule or threshold (add `lsp.restart` config keys, CFG).
- A hang detector is needed (health check, RFC-0010).
- The remote runtime (C-AGENT) runs servers remotely: supervision moves to the agent.
- A second supervised component (plugins, remote) appears: lift R7 into the Health Registry and `SystemHealth`
  (D-040).
- The nvim pin moves to 0.13 or later: correct `lsp.no_client` and `lsp.bad_subcommand` to the E5805/E5806 and
  E5800 numbers under D-082's correction rule. Splitting `lsp.no_client` in two follows nvim's split.

## Slices

| Slice | Issue | Content | Spec and doc edits |
| --- | --- | --- | --- |
| 1 | #963 | retire, drop and reap an ended client in `end_pass` (lanes closed first); the no-survivor invariant with its `debug_assert!`; `revoke_trust` clears `solicits`; clear a crashed server's diagnostics, its in-flight jobs and its stashed publishes; the `ServerState` map replacing `lsp_tried` as the gate, with the N9 guard as "shown"; the crash log moved to the coordinator. No restart yet: a crash goes straight to `Failed`, a clean exit to `Stopped` | lsp.md (crash paragraph); PRD F-014 (diagnostics cleared) |
| 2 | #963 | R2-R7 and R9-R11: the EOF-without-exit crash, the `initialize` error retired, the schedule, decay, the restart with the folder list in `initialize`, reopening unfocused documents, the load hook for `Stopped`, `lsp.server_disabled`, `lsp.restarted`, the `:checkhealth` row, `:untrust` | lsp.md, health-check.md, stability-and-observability.md (event list; §9's example points here); RFC-0045 amendment; PRD F-014; codes.rs; D-040 amendment line; #2326 edits; CONTEXT.md |
| 3 | #963 | R8: `:lsp restart [key]`, its errors and completion; `M-x eglot-reconnect` in the Emacs profile | PRD F-014; capabilities.yaml; codes.rs |
| follow-up | new, next milestone | wake the loop on a child's exit (SIGCHLD / `EVFILT_PROC` / pidfd) | scheduler.md |
| follow-up | new, next milestone | `:lsp stop`, `:lsp enable`, `:lsp disable` | — |
| follow-up | #2339, v0.2.15 | the rest of the `eglot-*` family for the Emacs profile's LSP commands | — |

Slices 1-3 may land as one PR if review allows. All are in v0.2.14 with #963.

### Spec edits (drafts)

- **PRD F-014.** Replace the last clause of the crash criterion, and add the following:
  - "A language server that crashes (a non-zero exit code or a signal other than SIGTERM, an error reply to
    `initialize`, or closed output with no exit within 2 s) is restarted for its kind on the next pass, then after
    1 s, 5 s and 15 s. Its first crash of a run is reported (code lsp.server_crashed), and later ones are logged.
    The fifth crash disables the kind for the session with one warning (code lsp.server_disabled). Each 3 minutes
    a server stays ready takes one crash off its count. A server that exits cleanly is not restarted until a file
    of its kind is loaded. A server that cannot be spawned is not retried (RFC-0046, D-087, #963)."
  - "A restarted server gets `initialize` with its kind's workspace folders, then `didOpen` with the current text
    of each document that was open to it. Requests in flight to the crashed server fail as reported, and nothing
    of the old server outlives it. Its diagnostics are cleared at the crash (RFC-0046, RFC-0045)."
  - "`:lsp restart [server]` restarts the named server, or the focused buffer's, zeroing its crash count and
    re-enabling a disabled server. An unknown server or subcommand is an error (codes lsp.no_client,
    lsp.bad_subcommand). A request to a disabled or stopped server says how to restart it (RFC-0046)."
  - "`:checkhealth` shows each language server's state (starting, ready, recovering, stopped, failed).
    `:untrust` stops every server and cancels every pending restart (RFC-0046, INV-TRUST-1)."
- **`capabilities.yaml`:** no new row. CAP-LSP-COORD (`prd: [F-014]`) gains the supervisor in its title:
  "LSP client/coordinator + supervisor + Language Service model". CAP-PROCESS stays the general supervisor, still
  infra and unbuilt.
- **`config-schema.yaml`:** nothing (no key, Q1).
- **`codes.rs`:** three new rows. The severity in brackets is the message kind each is shown with; the table does
  not store it.
  - `LSP_SERVER_DISABLED = "lsp.server_disabled"` (Warning);
  - `LSP_NO_CLIENT = "lsp.no_client"` (Error);
  - `LSP_BAD_SUBCOMMAND = "lsp.bad_subcommand"` (Error).

  The count test's tuple goes from `(126, 3, 6, 6)` to `(126, 3, 6, 9)` (`codes.rs:181-184`).
- **Parity census:** `nvim.ex.lsp` stays `unclassified`. Classifying it would lock the whole `ex_command`
  surface: 557 items, 528 of them unclassified. F-014's criterion cites RFC-0046, not a parity id.

### Coordination with #2326

This RFC pulls "retiring a server after an `initialize` error" into v0.2.14 (R2 case 2). On acceptance:

- **D-082's 2026-12-12 amendment:** in "`ErrorReport`, `lsp.frame_error` and retiring a server after an
  `initialize` error remain, as #2326 (v0.2.15)", drop the retirement clause and add "retiring a server after an
  `initialize` error ships with #963 (RFC-0046, v0.2.14)".
- **RFC-0041's slice table, row 2 (`RFC-0041-error-codes-and-reports.md:507`)** and item 2 (`:535-545`): the same
  change, "what remains of this item (`lsp.frame_error`, `ErrorReport`)".
- **#2326's body:** the lead removes the `initialize`-retirement item and links RFC-0046. This RFC does not edit
  the issue.

## Tests

All tests are deterministic and count- and event-based.
- **Fake servers:** `fake_server` scripts that crash on cue and end on stdin EOF. For example,
  `exec sh -c 'read l; exit 101'`, or a script that answers `initialize` and exits when the test writes a marker
  file.
- **No sleeps:** synthetic `Instant`s drive the clock, and no test sleeps for a backoff.
- **PTY tests** keep `HANG_GUARD` at 60 s.

1. **Unit, the schedule.** `on_crash` at counts 1-5 gives delays 0, 1, 5 and 15 s, then `Failed`. `wake_ms(now)`
   is 0 for a due deadline. `restart_due(t + 999 ms)` is false at count 2, and `restart_due(t + 1 s)` is true.
2. **Unit, decay.** Count 3 and Ready for 7 minutes, then a crash: the count is 2 (3 - 2 + 1). Count 1 and Ready
   for 3 minutes, then a crash: a new run, reported. Four quick crashes and 4 minutes Ready, repeated: `Failed`
   within the second cycle.
3. **Coordinator, the restart.** A script that crashes once is restarted on the next pass.
   - From the fake's stdin log: the new process gets `initialize` with the old folder list, then `didOpen` with
     the edited text, for the focused and an unfocused document.
   - The old pid is reaped (`process::exited`).
   - The in-flight requests fail with one message.
   - The old diagnostics are gone.
4. **Lane and task isolation across a restart.**
   - After the crash pass, `sched` has no `LaneKey::Lsp(K)` lanes until the restart pass registers new ones.
   - `pending`, `solicits` and the `LspRequest` tasks of *K* are empty before the drop (the `debug_assert!`
     holds).
   - A reply with id 1 from the new client reaches the new request.
5. **A diagnostics job in flight at the crash.** A `publishDiagnostics` conversion queued on the pool, and a
   publish stashed in the crash pass, are both dropped. The buffer shows no diagnostics until the new server
   publishes.
6. **The failure.** A script that always crashes is spawned 5 times (it appends to a file the test counts).
   Exactly one `lsp.server_crashed` and one `lsp.server_disabled` are in the history, and no sixth spawn happens
   at `t + 1 h`, by focus or by a load. A hover then says `language server disabled; :lsp restart rust-analyzer`.
7. **`initialize` error.** It counts as a crash, the client is retired, and the message is shown at the first
   crash only.
8. **EOF without exit.** A script that closes stdout and sleeps. At `eof_at + 1999 ms` nothing is recorded and
   the client stays retired in the map. At `eof_at + EXIT_GRACE` (injected clock, no real wait) it is counted as
   a crash, its group is ended, and the text names closed output.
8a. **The cause is known before the drop.** A script that closes stdout, then exits 101 a moment later: it is
   counted as a crash (`lsp.server_crashed`, exit code 101), not TERMed. The same script exiting 0 ends in
   `Stopped` with no message. Both are driven by `check_exit(now)` with the exit made visible before the grace.
9. **Clean exit.** `Stopped`, and no restart at `t + 1 h` or on focus. An `:e` of a file of that kind spawns it
   once and reopens the other documents.
10. **The vanished binary.** A good first start, then the binary is removed and the server crashes: the restart's
    spawn fails, N9 is shown once (the guard was not set by the good start), and the state is
    `Failed { lsp.spawn_failed }`.
11. **`:untrust` during a backoff.** No spawn at the deadline, and the map and `solicits` are empty. After
    `:trust`, the next focus spawns with a count of 0.
12. **`:lsp restart`.**
    - It re-enables a failed kind (one spawn) and zeroes the count.
    - It restarts a live server: the old pid is reaped and in-flight requests fail quietly, logged and not
      shown.
    - During a backoff it spawns on the next pass with a count of 0, and the old deadline never fires a second
      spawn.
    - The three errors give their codes, and `:lsp` with no argument gives E471.
13. **`:checkhealth`.** The row text for each state against a fixed clock.
14. **PTY (one test).** A fake server that crashes once: the warning shows with no key typed, and hover works
    after the restart. `HANG_GUARD` 60 s.

## Open questions

None. All five were decided by the lead on 2026-12-13:

- **Q1:** no config key.
- **Q2:** `:lsp stop`, `enable` and `disable` are a follow-up.
- **Q3:** degraded servers are not supervised, but EOF without an exit within the grace is a crash.
- **Q4:** the lead dropped `M-x eglot-reconnect`; the maintainer restored it at acceptance (an Emacs-profile
  user must be able to re-enable a failed kind). It lands in slice 3 as the first `eglot-*` command; #2339 adds
  the rest.
- **Q5:** `Stopped` is kept, the states are aligned with §11.1 (`Failed { code }`), a stopped kind restarts on
  a file load, and a failed one does not.

## Changes since review

Revision 2 answers the first independent review (NOT READY: the policy was sound, the restart mechanics had
gaps) and the lead's decisions on it:

1. **The nvim premise is corrected.** nvim's `FileType` autocmd starts a server again on the next file load
   (`lsp.lua:520-568`, `:646`). The Evidence section, Option A and D-087's divergence line say so. A `Stopped`
   kind now follows that rule (R6c).
2. **Pass placement, lanes and tasks.** The ingest only records the crash. The retire, the drop and the lane close
   happen in `end_pass`, and the close precedes the next pass's `register_lsp`. "Restart in the same pass" became
   "on the next pass", with `wake_ms` returning 0 for a due deadline.
3. **No generation keys.** They are replaced by the no-survivor invariant (`fail_requests`,
   `tasks.cancel_server`, a `debug_assert!`). `revoke_trust` now also clears `solicits`.
4. **Diagnostics stay cleared.** `diag_jobs.forget` runs per buffer, and *K*'s publishes stashed in the pass are
   dropped.
5. **Request reasons by state.** R5 no longer contradicts R7: a request waiting out the backoff is told "exited",
   a restarted server not yet ready behaves as Starting, and `Stopped` and `Failed` give recovery hints. No new
   code.
6. **The N9 guard** is "shown for this key", with a test for a binary that vanishes after a good start.
7. **Decided:**
   - Q1-Q5, as listed above;
   - EOF without exit counted as a crash;
   - decay instead of a reset, with an honest bound;
   - the folder list sent in `initialize` (amending RFC-0045);
   - quiet failures on a manual restart;
   - crash logging moved to the coordinator;
   - the `Drop` cost stated;
   - #2326 coordination.
8. **Revision 3 (the re-review):**
   - R6a records the end only once its cause is known: an exit seen, the grace run out, or an `initialize`
     error. EOF alone no longer drops the client, which would have TERMed it and lost its status.
   - `check_exit`, `exit_poll`, `grace_left` and `settled` take an injected `now`.
   - The `reopen` list is named, and the kill-switch passes `None` folders.
   - `:checkhealth` shows the session's crash total, and quieting repeated runs is rejected.
   - Tests 8 and 8a are added.
9. **Smaller fixes:**
   - `expire`'s location;
   - the census count;
   - OOM as the realistic crash;
   - Eglot's reconnect on a clean exit;
   - Eglot's cleanup lines;
   - three nvim numbers mapped to two codes;
   - the severity note in the codes list;
   - slice 1's `Failed`;
   - reopening unfocused documents named as new machinery;
   - `:lsp restart` during a backoff;
   - the temporary divergence for nvim's other subcommands.

## D-record draft

See D-087 in `spec/DECISIONS.md` (open).
