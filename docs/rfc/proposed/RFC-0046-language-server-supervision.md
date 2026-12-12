---
doc: rfc
project: ruse
title: "RFC-0046: Language-server supervision: restart a crashed server per kind with backoff, disable it after five crashes, `:lsp restart`"
summary: >
  A language server that crashes stays dead for the rest of the session: `lsp_tried` blocks any respawn, and the
  ended client is never dropped. D-040 still defers the supervisor; RFC-0010 and the stability design name its
  parts (restart policy, backoff, crash count, disable threshold) but give only an example schedule.
  This RFC re-scopes the LSP supervisor alone and decides it, keyed per kind (D-086):
  (1) a crash is #773's rule (a non-zero exit code, or a signal other than SIGTERM), plus a crash or an error
  reply during `initialize`; a spawn failure is never retried;
  (2) restart at once, then after 1 s, 5 s and 15 s; the fifth crash disables the kind for the session;
  (3) the crash count returns to 0 once the server has stayed Ready for 3 minutes;
  (4) the user sees the existing `lsp.server_crashed` for the first crash of a run only, and one new warning
  `lsp.server_disabled` when the kind is disabled; restarts are logged as `lsp.restarted`;
  (5) a restart clears the kind's diagnostics, drops and reaps the ended client, and reopens the documents in
  RFC-0045's order (`initialize`, folders, `didOpen`);
  (6) `:lsp restart [key]` resets the count and re-enables the kind;
  (7) a per-kind state enum and a `:checkhealth` row; `:untrust` clears all of it.
  The Health Registry and `SystemHealth` stay deferred. nvim does not restart a crashed client; Eglot does,
  when the server lasted more than 3 s.
audience: [maintainers, contributors, llm-agents]
status: proposed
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

# RFC-0046: Language-server supervision: restart a crashed server per kind with backoff, disable it after five crashes, `:lsp restart`

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** proposed. Its policy choices were set by the lead (2026-12-13) after the premise check on #963;
  [§ Open questions](#open-questions) lists what is left.
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-087](../../../spec/DECISIONS.md) (open). On acceptance an amendment line is recorded on
  D-040, re-scoping the LSP supervisor only.
- **Issues:** #963 (v0.2.14). Touches #773 (crash reporting, shipped), #2006 / D-086 (per-kind servers and their
  folders), #2326 (`initialize` error retirement: this RFC takes that part), #2010 (request deadlines), #2213
  (exit grace). A follow-up issue in the next milestone covers waking the loop on a child's exit (SIGCHLD,
  kqueue `EVFILT_PROC`, pidfd).

## Summary

Today a language server that crashes is reported once (#773, `lsp.server_crashed`) and then nothing happens:
`lsp_tried` (`sync_poll.rs:440`) refuses to spawn the kind again, so hover, goto, diagnostics and the rest stay
off for the whole session unless the user quits. The ended `LspClient` also stays in the map. Its process stays
an unreaped zombie, and its threads live until quit (#963 comment 1).

This RFC adds a supervisor for language servers only, keyed per kind as D-086 requires. A crashed server is
restarted at once, then after 1 s, 5 s and 15 s. A fifth crash disables the kind for the session, with one
warning saying how to retry: `:lsp restart <key>`. A server that has stayed Ready for 3 minutes starts again from
a count of 0. A restart drops and reaps the ended client and clears its diagnostics. It then reopens the kind's
documents in the order RFC-0045 fixed. The per-kind state is shown by `:checkhealth`, and `:untrust` clears it.

## Motivation / Problem

- **A crash costs the session.** rust-analyzer can crash on a bad proc-macro or run out of memory. clangd can
  crash on a malformed compile database. Each turns LSP off until the editor restarts, and the editor holds
  unsaved buffers, splits and undo history the user does not want to lose.
- **Commitments.** RFC-0010 §6: "an LSP crash restarts while editing continues", under a supervisor with
  "restart policy, backoff, crash count, disable threshold" and "escalating restart so a crash loop cannot eat
  CPU". `stability-and-observability.md` §6 says "LSP crash: restart; editing continues". §9 gives an *example*
  schedule (now, 1 s, 5 s, disable at the 5th, with the 4th missing). D-040 deferred the supervisor to the LSP
  slice. Its re-evaluation trigger fired when `apps/tui/src/lsp/` shipped, but D-040's 2026-12-09 amendment
  re-scoped only `ErrorCode` and says "the supervisor … stay[s] deferred". RFC-0041 item 4 reserves codes for
  "the supervisor's status (#963: `Failed { code }`, restart and disable notices)" without naming them.
  RFC-0045 § "#963" fixes the restart order. Nothing decides the schedule, the reset, what the user sees, or a
  manual command. Those are what this RFC decides.
- **Leaks.** An ended client is never dropped, so its process is not reaped (#963 comment 1). A restarted client
  starts `next_id` at 1 (`client.rs:185`), while `pending` is keyed by `(server key, request id)`
  (`lsp_coordinator.rs:323`), so ids would collide across a restart (#963 comment 3).

## Evidence

### What nvim does (v0.12.7, the pin in `spec/parity/upstreams.yaml`)

- **No automatic restart.** `Client:_on_exit` (`runtime/lua/vim/lsp/client.lua:1427-1470`) detaches every
  attached buffer. It reports `Client %s quit with exit code %s and signal %s` only for a non-zero code or a
  signal other than 0 and 15 (#773's rule), and deletes the client. A restart happens only if `_handle_restart`
  was set by a manual restart.
- **Diagnostics are cleared at exit.** `_on_detach` ends with `vim.diagnostic.reset(namespace, bufnr)`
  (`client.lua:1398-1399`) for each attached buffer.
- **Manual restart.** `:lsp restart [client_name]` (`runtime/lua/vim/_core/ex_cmd.lua:126-131`) calls
  `Client:_restart` (`client.lua:927-945`). That stops the client and, on its exit, starts a new one with the
  same config and re-attaches the old client's buffers, each with `didOpen` and the current text. Without a name
  it restarts the clients attached to the current buffer. Its errors at the pin carry no number:
  `No clients attached to current buffer` (`ex_cmd.lua:107`), `No active clients named '%s'` (`:116`) and
  `Invalid subcommand '%s'` (`:161`). nvim 0.13 numbers these E5805, E5806 and E5800 (measured on a local
  0.13.0). `:lsp` with no argument gives E471 (`ex_cmds.lua:1674`, `NEEDARG`). nvim cannot restart a client
  that has already exited, because `get_clients` no longer finds it.
- **No backoff and no disable**, since there is nothing automatic to bound.

### What Emacs does (Eglot, emacs-31.1, the pin)

- **Automatic reconnect, guarded by uptime.** `eglot-autoreconnect` defaults to 3 (`lisp/progmodes/eglot.el:444-450`):
  "only autoreconnect if the previous successful connection attempt lasted more than that many seconds". On an
  unexpected shutdown `eglot--on-shutdown` either warns "Reconnecting after unexpected server exit." and calls
  `eglot-reconnect`, or warns "Not auto-reconnecting, last one didn't last long." (`eglot.el:1502-1508`).
- **Manual reconnect.** `M-x eglot-reconnect` (`eglot.el:1712`).
- **Cleanup.** The same shutdown hook drops the server's Flymake diagnostics (`eglot.el:1491-1496`).

### What ruse does (on `e0f02b01`)

- `LspClient::check_exit` (`client.rs:483-497`) records the exit, logs `lsp.exited` and keeps a crash
  (`is_crash`, `client.rs:790-793`) for `report_crashes` (`sync_poll.rs:713-724`). `exit_poll` (`client.rs:258`)
  feeds `wake_ms` (`sync_poll.rs:317`), so a crash is reported with no key typed.
- An `initialize` error is reported once as `language server <key> failed to initialize: <message>`
  (`lsp.request_failed`, `sync_poll.rs:581-591`). The server is not retired (#2326).
- `revoke_trust` (`lsp_coordinator.rs:449-479`) cancels each server's tasks, closes its lanes and clears `lsp` and
  `lsp_tried`. Each client's `Drop` sends `shutdown`/`exit`, ends the process group and reaps it.
- The fake-server harness (`lsp_coordinator.rs:272`, `fake_server` at `:3283`) starts an `sh -c` script as the
  server, which is what the tests below need.

## Decision criteria (fixed before the options)

1. A crash must not cost the session's LSP when the cause is transient.
2. A crash loop must be bounded in CPU, memory and messages. rust-analyzer costs about 0.5 GiB per process
   (RFC-0045), so a loop must not keep many alive.
3. The user is told what matters once, with a stable code (D-082), and is never flooded.
4. Deterministic tests: the backoff clock is injected, and no test sleeps for a real backoff.
5. Per kind, as D-086 decided. No new crate, and no Health Registry.

## Options

- **A. nvim's: no automatic restart, add `:lsp restart`.** Parity, smallest change. Fails criterion 1: the user
  must notice the crash and type the command, and until then every request reports "language server exited".
- **B. Eglot's: reconnect if the last connection lasted more than N seconds, else stop.** One rule, no counter.
  It stops at the first quick crash (a server that crashes 2 s into indexing is never retried), and with a
  long-lived server it allows an unbounded number of restarts.
- **C. Escalating backoff, a crash count, a disable threshold and a reset after a stable period, plus
  `:lsp restart`** (the stability design §9, completed). Meets every criterion at the cost of a small state
  machine per kind.

## Recommendation

**C.** ruse differs from nvim for the user's sake. In nvim a crashed server is dead until the user notices and
types `:lsp restart`, and in ruse today it is dead for the session. Eglot shows that restarting automatically is
an accepted editor behaviour. The escalation and the threshold bound the loop that both nvim's manual model and
Eglot's uptime guard leave unbounded. `:lsp restart` keeps nvim's manual path and is the way back from a
disabled kind.

## Guide-level explanation

You are editing Rust and rust-analyzer crashes. The message line shows the warning it shows today:
`language server rust-analyzer quit with exit code 101 and signal 0`. The server is started again at once. Its
diagnostics vanish when it crashes and come back when the new server publishes. Hover and goto work again as
soon as it has started. If it keeps crashing, ruse waits 1 s, then 5 s, then 15 s before trying again, and shows
nothing more. On the fifth crash it gives up for the session and says so once:
`language server rust-analyzer disabled after 5 crashes; :lsp restart rust-analyzer to retry`.

`:lsp restart` (the focused buffer's server) or `:lsp restart rust-analyzer` stops the server if it runs and
starts it again, with a clean count, even when it was disabled. `:checkhealth` shows each server's state:
`ready`, `recovering (attempt 2, next start in 1.0 s)`, `disabled after 5 crashes`. A server that ran well for 3
minutes and then crashes starts from a count of 0 again, and its crash is reported again.

## Reference-level explanation

### R1. Scope (amends D-040)

D-087 re-scopes the **LSP supervisor** only. The multi-component Health Registry, the `SystemHealth` aggregate,
the diagnostic bundle and trace propagation stay deferred under D-040. INV-STATUS stays not enforced. The
per-kind state (R7) is coordinator-owned data that `:checkhealth` reads, not a registry, and the status line
shows nothing new. Terminals, the remote runtime and plugins are not supervised by this RFC.

### R2. What is a crash

A **crash** of kind *K* is one of:

1. the server's process exits with a non-zero code or a signal other than 0 and 15 (`is_crash`, #773's rule,
   nvim's N10 condition), whether or not `initialize` was answered;
2. the server answers `initialize` with an error reply. The client is retired at once, which takes over that
   part of #2326.

These are **not** crashes:

- **A clean exit (code 0) or SIGTERM.** The kind goes to `Stopped`, is not restarted, and is logged only, as
  today. `:lsp restart` starts it again.
- **A spawn failure** (the program is missing, not on `PATH`, or not executable). It is never retried. It is
  reported once a session per key with `lsp.spawn_failed` (N9, as today), and the kind goes to
  `Disabled { code: lsp.spawn_failed }` with no `lsp.server_disabled` message (N9 already said it). A spawn that
  fails during an automatic restart is handled the same way. `:lsp restart` retries the spawn, and if that
  fails, N9 is shown again because the user asked.
- **A server that stopped reading its input** (`degraded`, a queue refusal). It is not supervised here (Q3).

### R3. The schedule

| Crash (count after it) | Action |
| --- | --- |
| 1 | restart in the same pass (delay 0) |
| 2 | restart after 1 s |
| 3 | restart after 5 s |
| 4 | restart after 15 s |
| 5 | `Disabled { code: lsp.server_disabled }` for the session |

Constants `BACKOFF = [0, 1 s, 5 s, 15 s]` and `DISABLE_AT = 5`. They are not configurable: nvim and Eglot expose
no schedule, and a config key can come when a user needs one (Q1). The worst case is 4 restarts in about 21 s
plus four `initialize` times, with one live process at a time.

The delay is a **deadline** `due = now + BACKOFF[count - 1]` stored in the kind's state. `wake_ms` takes it as
one more candidate beside `grace_left`, `exit_poll` and the request deadlines (`sync_poll.rs:317-335`), so the
loop wakes for it with no key typed.

### R4. The reset

The count returns to 0 once the server has stayed `Ready` for **3 minutes**, Ready meaning `initialize` was
answered with a result. It is applied lazily: when a crash is seen and `now - ready_since >= 180 s`, the count is
set to 0 before this crash is counted. `:checkhealth` applies the same rule when it shows the count. Nothing
needs a timer or a wake for it. This is simpler than a sliding window and gives the same answer for the case it
targets: a long-lived server that crashes rarely is never disabled, and a server that cannot stay up for 3
minutes runs out of restarts within 5 crashes. A **run** is the crashes from a count of 0 to the next reset,
disable or manual restart.

### R5. What the user sees and what is logged

| Event | Message line | Log (D-082: one record, on the owner's event) |
| --- | --- | --- |
| First crash of a run (exit) | `language server <key> quit with exit code <n> and signal <s>`, Warning, `lsp.server_crashed` (unchanged, N10) | `lsp.exited` with `error_code = lsp.server_crashed` |
| First crash of a run (`initialize` error) | `language server <key> failed to initialize: <message>`, Error, `lsp.request_failed` (unchanged) | `lsp.request_failed` (`kind = lsp.initialize`) with `error_code` |
| Later crashes of the run | nothing | `lsp.exited`, or `lsp.request_failed`, with no `error_code` |
| Each restart | nothing | new `lsp.restarted` (info): `server`, `attempt` (1-4, 0 for a manual restart), `delay_ms`, `manual` |
| The 5th crash | `language server <key> disabled after 5 crashes; :lsp restart <key> to retry`, Warning, **`lsp.server_disabled`** (new) | the 5th crash's `lsp.exited` / `lsp.request_failed` carries `error_code = lsp.server_disabled` instead of logging a second record |

A request made while the kind is `Recovering` or `Disabled` is not sent and reports
`<feature> failed: language server exited`, as #773 does for an ended server (`LspClient::silent_reason`). This
adds no new text.

### R6. Restart: drop, fail, clear, reopen

When a crash of *K* is seen:

1. **Fail the pending requests** of *K*'s client as #773 does (`… failed: language server exited`, one message for
   requests that fail together). Cancel *K*'s tasks (`tasks.cancel_server`) and close its lanes
   (`sched.close_lsp`).
2. **Copy out the folder list** (D-086: it lives on `LspClient`) and the set of documents open to it
   (`lsp_docs` entries with `server == K` and the client's generation).
3. **Drop the client.** `Drop` sends `shutdown`/`exit` (harmless to a dead process), ends the process group,
   which also ends any grandchild holding stdout (#2213), and reaps it. The #2213 exit grace is not waited for: a
   crashed server's queued frames are moot, because its diagnostics are cleared and its requests failed.
4. **Clear *K*'s diagnostics** for every buffer that was open to it, as nvim (`client.lua:1398-1399`) and Eglot
   do. Stale diagnostics from a dead server would otherwise stay anchored (#778) and look current.
5. **Key requests by generation.** `pending`, and the solicit windows of #2249, are keyed by
   `(server key, client generation, request id)`, so a restarted client's ids starting at 1 cannot collide
   (#963 comment 3).

At the deadline, *K* is restarted if the workspace is trusted, the state is `Recovering`, and at least one
document from step 2 still exists and still passes the trust filter (INV-TRUST-1, #1933). The restart follows
RFC-0045 § "#963":

1. Spawn in `LspCoordinator.cwd` under the D-077 environment policy, with a new client generation.
2. Send `initialize` exactly as a first start would: the canonical working directory as `rootUri` and first
   folder, plus, for rust-analyzer, the root of the first document reopened (D-086).
3. Re-add the rest of the copied folder list with `didChangeWorkspaceFolders`, held as `Held::Folder` until
   `initialize` answers, and only if the new server declares folder change notifications. This is D-086's
   folder rule.
4. Send `didOpen` for each document with its current text and a fresh `LspDoc` (RFC-0044: the version and the
   last-sent text are per generation), the focused document first, then by `DocumentId`.

If no document remains at the deadline, *K* stays `Recovering` with its deadline passed, and the next focus of a
file of kind *K* spawns it at once with that file. A disabled kind is never spawned by focus.

### R7. State per kind

```rust
enum ServerState {
    Starting,                                         // spawned, `initialize` not answered
    Ready { since: Instant },                         // `initialize` answered with a result
    Recovering { attempt: u32, due: Instant },        // crashed; restart due at `due`, or started and not Ready yet
    Stopped,                                          // exited cleanly or by SIGTERM; not restarted
    Disabled { code: ErrorCode },                     // `lsp.server_disabled` or `lsp.spawn_failed`
}
struct Supervised { state: ServerState, crashes: u32 }   // HashMap<String /* kind */, Supervised>
```

`Stopped` is in addition to the four states set by the lead (Starting, Ready, Recovering{attempt},
Disabled{code}). A clean exit needs a state that is neither a failure nor ready. This map replaces `lsp_tried`
as the spawn gate: a key with an entry is not spawned by focus except as R6 allows. `lsp_tried` keeps only N9's
once-a-session guard. A restarted server that has not answered `initialize` stays `Recovering { attempt }` (not
`Starting`) until it is Ready, so `:checkhealth` shows the run.

Transitions are logged by the events in R5. No separate state-change event is added (D-082's one-record rule).

### R8. `:lsp restart [key]`

- **Parse.** `:lsp` is already in the Ex table (`ex_table.rs:283`, `EXTRA | NEEDARG`). With no argument it gives
  E471, as in nvim. `restart` is the only subcommand. Any other gives `Invalid subcommand '<sub>'` (Error,
  **`lsp.bad_subcommand`**), nvim's v0.12.7 text. That includes nvim's `stop`, `enable` and `disable`, which are
  follow-ups (Q2).
- **Target.** With a key: that kind. With none: the focused buffer's kind. If the workspace is untrusted, the
  untrusted notice is shown as for every LSP command (#2005). If the key has no state (never started this
  session) the error is `No active clients named '<key>'`; with no key and no server for the focused buffer it
  is `No clients attached to current buffer`. Both are Errors with **`lsp.no_client`**, nvim's texts. **Unlike
  nvim**, a `Disabled` or `Stopped` kind is accepted, because restarting it is the purpose.
- **Effect.** The count goes to 0. A live client is dropped as in R6 steps 1-5 (a manual restart is not a crash:
  no message, `lsp.restarted` with `manual = true`, `attempt = 0`). The kind is spawned now and reopened as in R6.
  If the spawn fails, N9 is shown and the state is `Disabled { lsp.spawn_failed }`.
- **Completion.** `:lsp ` completes `restart`; `:lsp restart ` completes the keys that have state, as nvim's
  `lsp_complete` does.
- **Emacs profile.** `M-x` resolves only the Emacs command names (`feed_cmdline.rs:450-460`), so an Emacs-profile
  user cannot reach `:lsp restart`. `M-x eglot-reconnect` (Eglot's name, `eglot.el:1712`) runs the same restart for
  the focused buffer's kind (Q4).

### R9. `:checkhealth`

One row per kind with state, `lsp server: <key>`:

| State | Text | Level |
| --- | --- | --- |
| Starting | `starting` | OK |
| Ready | `ready; crashes this run: <n>` (`n` after R4's reset rule) | OK |
| Recovering | `recovering: attempt <a>, next start in <t>` or `starting again` | WARN |
| Stopped | `stopped: exited cleanly; :lsp restart <key>` | OK |
| Disabled (crashes) | `disabled after 5 crashes (lsp.server_disabled); :lsp restart <key>` | WARN |
| Disabled (spawn) | `not started: <program> is not installed, not on PATH, or not executable` | WARN |

The `<t>` is computed against the clock `:checkhealth` is given, so a test reads a fixed text.

### R10. `:untrust` and re-trust

`:untrust` (`revoke_trust`) drops every client (as today) and clears the supervisor map, which cancels any backoff deadline with
it. Nothing restarts while untrusted, because R6 checks trust at the deadline and no entry survives. Re-trusting
starts fresh: no entry, count 0, and the next focus spawns as at startup.

### R11. The clock and the wake

The supervisor's entry points take `now: Instant` as a parameter (`on_crash(key, now)`, `due(now)`,
`restart_due(now)`), the way `expire(now, …)` does for #2010 (`lsp_coordinator.rs:2480`). The session passes
`Instant::now()` and the tests pass synthetic instants. `wake_ms(now)` includes the deadlines. The exit is still
seen through `exit_poll` (#773). On Unix the loop gets no wake on the exit itself when a grandchild keeps stdout
open (#963 comment 2). Fixing that with SIGCHLD, kqueue `EVFILT_PROC` or a pidfd is a follow-up issue in the next
milestone, and this RFC keeps `exit_poll` timing.

## Reference Invariants

- **INV-FAIL-BOUNDED:** a server crash costs at most 5 restarts per run and never more than one live process per
  kind. Editing never waits for a restart.
- **INV-TRUST-1:** no restart while untrusted, and no document outside the trusted roots is reopened. `:untrust`
  cancels every deadline.
- **INV-STATUS:** unchanged and still not enforced. The per-kind state is not a Health Registry, and the status
  line shows nothing new.
- **INV-ERR-CLASS / D-082:** each shown failure has one code and one log record. `lsp.restarted` is an event name,
  not an error code.
- **D-086:** state is per kind, and a restart re-adds the kind's folders before `didOpen`.

## Failure modes & Recovery

| Failure | Behaviour |
| --- | --- |
| A server crashes on every start (a bad config) | 5 crashes in about 21 s plus init times, one message at the first crash and one at the disable |
| A server crashes on one file's `didOpen` | it crashes again after each reopen and is disabled after 5; `:lsp restart` after closing the file recovers |
| A server crashes rarely in a long session | every crash after 3 Ready minutes starts a new run, is reported, and is restarted at once |
| The binary is removed mid-session | the restart's spawn fails: N9 once, `Disabled { lsp.spawn_failed }` |
| A crash while untrusted, or `:untrust` during a backoff | nothing restarts, and the state is cleared |
| The user edits during a backoff | the edits stay in the buffer; `didOpen` at the restart carries the current text |

## Security impact

A restart runs the same program under the same trust grant and environment policy (D-077) as the first start.
It never escalates. `:untrust` cancels all restarts. Logs carry the server key, numbers and codes, never paths
or text (the stability privacy default).

## Performance impact

A restart reuses the startup path, so rust-analyzer re-indexes (seconds, and about 0.5 GiB) on each restart.
That bound is why the threshold is 5. The per-pass cost is one map lookup per kind and one more `wake_ms`
candidate. Nothing changes for a session without crashes.

## Compatibility & Migration

- **Visible changes:** a crashed server comes back; a disabled kind shows one new warning; `:lsp restart` exists;
  `:checkhealth` gains rows; diagnostics of a crashed server are cleared (today they stay).
- **PRD F-014:** the criterion "and the server is not restarted (#773, RFC-0041 N10)" is replaced (below).
- No config key and no saved-state change. Rollback per slice: below.

## Observability

New event `lsp.restarted`. `lsp.exited` and `lsp.request_failed` carry `error_code = lsp.server_disabled` on the
disabling crash. The new `:checkhealth` rows are described in R9. `stability-and-observability.md` lists
`lsp.restarted` in its v0 event list.

## Side effects

| Side effect | Mitigation |
| --- | --- |
| A server that crashes on a given file crashes 5 times before it is disabled | about 21 s plus init times; one message at the start and one at the disable; then off for the session |
| Diagnostics disappear at a crash | nvim and Eglot do the same; stale diagnostics from a dead server would mislead more |
| A restart costs a re-index | bounded by the threshold; a long-lived server's rare crash costs one re-index |
| An `initialize` error is now retired and retried | it was a dead server; retrying covers a transient cause and the threshold covers a permanent one |

## Rollback

Each slice reverts alone. Reverting slice 2 returns to "not restarted" (slice 1's drop and reap can stay).
Reverting slice 3 removes `:lsp restart` and leaves a disabled kind off for the session, as today's crashed one.

## Alternatives

Options A and B above. Also considered: a sliding crash window (for example 5 crashes in 5 minutes) instead of
the Ready-time reset. It is rejected as more state for the same result.

## Rejected approaches

- **Restart on a clean exit.** A server that exits 0 was told to, or chose to. nvim and #773 treat it as not a
  failure.
- **Retry a spawn failure.** A missing binary does not appear by waiting, and retrying would repeat N9.
- **A supervisor for every component now.** Terminals have their own lifecycle, and the remote runtime and
  plugins do not exist yet. Building the registry before they do is the over-design D-040 warned against.
- **Keeping the crashed server's diagnostics until the new server publishes.** They describe text the dead
  server last saw, and a restart can take seconds.

## Trade-offs

- Differs from nvim, which has no automatic restart. Matches Eglot's direction with a bound Eglot lacks.
- The schedule is fixed in code, with no tuning until a user needs it.
- One count per kind, so one bad file can disable the kind for every file (D-086's one server per kind).

## Risks

- **A server that hangs without exiting** is not detected. RFC-0010's health check and timeout are not in this
  RFC. #2010's request deadline reports the symptom, and `:lsp restart` is the remedy.
- **A server that crashes after `didOpen` of the focused file** costs 5 re-indexes before it is disabled.

## Re-evaluation conditions

- A user needs a different schedule or threshold (add `lsp.restart` config keys, CFG).
- A hang detector is needed (health check, RFC-0010).
- The remote runtime (C-AGENT) runs servers remotely: supervision moves to the agent.
- A second supervised component (plugins, remote) appears: lift R7 into the Health Registry and `SystemHealth`
  (D-040).
- nvim adds an automatic restart, or the pin moves to ≥ 0.13: correct `lsp.no_client` / `lsp.bad_subcommand` to
  E5805/E5806/E5800 under D-082's correction rule.

## Slices

| Slice | Issue | Content | Spec and doc edits |
| --- | --- | --- | --- |
| 1 | #963 | drop and reap an ended client; key `pending` and the solicit windows by generation; clear a crashed server's diagnostics; the `ServerState` map replacing `lsp_tried` as the gate (no restart yet: a crash goes straight to `Stopped`) | lsp.md (crash paragraph); PRD F-014 (diagnostics cleared) |
| 2 | #963 | R2-R7 and R9-R11: the schedule, the reset, the restart in RFC-0045's order, `lsp.server_disabled`, `lsp.restarted`, the `:checkhealth` row, `:untrust` | lsp.md, health-check.md, stability-and-observability.md (event list, and §9's example points here); PRD F-014; codes.rs; D-040 amendment line; CONTEXT.md |
| 3 | #963 | R8: `:lsp restart [key]`, its errors and completion; `M-x eglot-reconnect` | PRD F-014; capabilities.yaml; codes.rs |
| follow-up | new, next milestone | wake the loop on a child's exit (SIGCHLD / `EVFILT_PROC` / pidfd) | scheduler.md |
| follow-up | new, next milestone | `:lsp stop`, `:lsp enable/disable` (Q2) | — |

Slices 1-3 may land as one PR if review allows. All are in v0.2.14 with #963.

### Spec edits (drafts)

- **PRD F-014**, replacing the last clause of the crash criterion and adding these:
  - "A language server that crashes (a non-zero exit code or a signal other than SIGTERM, or an error reply to
    `initialize`) is restarted for its kind at once, then after 1 s, 5 s and 15 s; its first crash of a run is
    reported (code lsp.server_crashed), later ones are logged; the fifth crash disables the kind for the session
    with one warning (code lsp.server_disabled); a server that stayed ready for 3 minutes starts a new run; a
    server that exits cleanly or cannot be spawned is not restarted (RFC-0046, D-087, #963)."
  - "A restarted server gets `initialize`, the kind's workspace folders, then `didOpen` with the current text of
    each document that was open to it; requests in flight to the crashed server fail as reported; its
    diagnostics are cleared at the crash (RFC-0046, RFC-0045)."
  - "`:lsp restart [server]` restarts the named server, or the focused buffer's, resetting its crash count and
    re-enabling a disabled server; an unknown server or subcommand is an error (codes lsp.no_client,
    lsp.bad_subcommand) (RFC-0046)."
  - "`:checkhealth` shows each language server's state (starting, ready, recovering, stopped, disabled), and
    `:untrust` stops every server and cancels every pending restart (RFC-0046, INV-TRUST-1)."
- **`capabilities.yaml`:** no new row. CAP-LSP-COORD (`prd: [F-014]`) gains the supervisor in its title:
  "LSP client/coordinator + supervisor + Language Service model". CAP-PROCESS stays the general supervisor, still
  infra and unbuilt.
- **`config-schema.yaml`:** nothing (no key, Q1).
- **`codes.rs`:** three new rows, `LSP_SERVER_DISABLED = "lsp.server_disabled"` (Warning), `LSP_NO_CLIENT =
  "lsp.no_client"` and `LSP_BAD_SUBCOMMAND = "lsp.bad_subcommand"` (Errors). The count test's tuple goes from
  `(126, 3, 6, 6)` to `(126, 3, 6, 9)` (`codes.rs:181-184`).
- **Parity census:** `nvim.ex.lsp` stays `unclassified`. Classifying it would lock the whole 529-item
  `ex_command` surface. F-014's criterion cites RFC-0046, not a parity id.

## Tests

All tests are deterministic and count- and event-based. They use `fake_server` scripts that crash on cue and end
on stdin EOF (`exec sh -c 'read l; exit 101'`, or answer `initialize` and then exit on a marker file the test
writes). Synthetic `Instant`s drive the clock, and no test sleeps for a backoff. PTY tests keep `HANG_GUARD` at
60 s.

1. **Unit, the schedule:** `on_crash` at counts 1-5 gives delays 0, 1, 5, 15 s and then `Disabled`. `wake_ms(now)`
   returns the deadline. `restart_due(now + 999 ms)` is false and `restart_due(now + 1 s)` is true.
2. **Unit, the reset:** Ready at `t`, a crash at `t + 179 s` counts 2, a crash at `t + 180 s` counts 1 (a new run,
   reported again).
3. **Coordinator, the restart:** a script that crashes once is restarted. The new process gets `initialize`, the
   folder add (when the fake declares the capability) and `didOpen` with the edited text, in that order, read
   from the fake's stdin log. The old pid is reaped (`process::exited`). Pending requests fail with one message.
   The old diagnostics are gone.
4. **Coordinator, the disable:** a script that always crashes is spawned 5 times (counted by a file the script
   appends to). Exactly one `lsp.server_crashed` and one `lsp.server_disabled` are in the history, and no sixth
   spawn happens at `now + 1 h`.
5. **Generation keys:** a reply with id 1 from the old generation is not matched to the new client's id 1.
6. **`initialize` error:** counts as a crash and is shown at the first only.
7. **Clean exit and spawn failure:** neither restarts. A spawn failure gives `Disabled { lsp.spawn_failed }` and
   one N9.
8. **`:untrust` during a backoff:** no spawn at the deadline, and the map is empty. After `:trust`, the next focus
   spawns with count 0.
9. **`:lsp restart`:** re-enables a disabled kind (one spawn), resets the count, and restarts a live server (old
   pid reaped). The three errors give their codes. E471 with no argument.
10. **`:checkhealth`:** the row text for each state against a fixed clock.
11. **PTY (one test):** a fake server that crashes once. The warning shows with no key typed, and hover works
    after the restart. `HANG_GUARD` 60 s.

## Open questions

1. **A config key for the schedule or the threshold?** Recommendation: none now (nvim and Eglot expose none);
   add `lsp.restart.*` when a user asks.
2. **`:lsp stop`, `:lsp enable`, `:lsp disable`?** Recommendation: a follow-up issue. `stop` is the natural
   partner (nvim has it), but not needed for #963.
3. **Supervise a degraded server** (stopped reading its input, a queue refusal)? Recommendation: not now. It is
   alive, and #2010's deadline reports the symptom. Revisit with a hang detector.
4. **The Emacs profile's way in.** `M-x` does not reach Ex commands, so without a name a disabled kind cannot be
   re-enabled in the Emacs profile. Recommendation: `M-x eglot-reconnect` in slice 3, mapped to the focused
   buffer's restart (no key argument, as Eglot's).
5. **`Stopped` as a fifth state** (R7)? Recommendation: keep it. A clean exit is neither a failure nor ready.

## D-record draft

See D-087 in `spec/DECISIONS.md` (open).
