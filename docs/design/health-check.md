---
doc: health-check
project: ruse
title: "Runtime health check — `:checkhealth` (F-030 / CAP-HEALTHCHECK)"
summary: >
  Design of the user-facing runtime self-check (F-030): which subsystems `:checkhealth` probes and how
  it reports them.
audience: [maintainers, contributors, llm-agents]
status: draft
---

# Runtime health check — `:checkhealth` (F-030 / CAP-HEALTHCHECK)

## Why

ruse's *project* self-verification is strong — `ruse verify`, `gov check` (auto-discovered
`tools/rusekit/gov/*.py`), the parity oracles, `pr check`. But the *running editor* has no user-facing
diagnostic: a user who hits "why isn't syntax highlighting on?" or "which input profile am I in?" has
only the log. Neovim solves this with `:checkhealth` — a command that reports the editor's runtime
health in an OK / WARN / ERROR list. F-030 is that analogue for ruse.

## What it reports (first slice)

Only things ruse can meaningfully check *today* (no plugins / LSP / providers yet — those report as they
land):

| check | OK when | WARN/absent when |
|---|---|---|
| input profile | a profile is active (Vim / Emacs), with its caret gravity (OnChar / BetweenChar) | — (always present) |
| terminal capabilities | the detected ledger (truecolor, synchronized-output, …) | a capability is absent/degraded |
| syntax grammar | a tree-sitter grammar is available for the current buffer's extension | no grammar for this file type |
| buffers | N buffers open | — |
| trace / replay | command-trace recording status | — |
| recovery journal (RFC-0023 §8) | the journal directory, and per file buffer its size, last sync age and failed writes, then its path | no state directory (WARN), the buffer's last journal write failed (WARN), a session that does not journal (absent) |
| cache: *name* (RFC-0039 R3) | one row per cache of the inventory ([query-and-snapshot.md §8](query-and-snapshot.md)): entries, bytes, hits, misses, rebuilds | — (informational: a cache is never wrong to hold or drop) |
| anchors: *buffer* (RFC-0040 R5) | the focused buffer's live anchors per namespace (unowned, folds, global, diagnostics, snippet) | — (informational) |
| replies: *kind* (D-080) | per language-server reply kind that had a reply: applied current, shown behind, rebased, dropped stale | — (informational) |
| lsp sync: *server* (RFC-0044) | per started language server: how it takes `didChange` (incremental, naming `RUSE_LSP_SYNC=full` as the way back to full text; or whole text, with the kind the server announced), the ranged changes and the full sends by reason (`kind`, `kill_switch`, `no_sent`, `wide_span`, `lone_cr`, `queued_cap`, `pending_scan`: the last full text still queued and unscanned, replaced in place; `heal`; `burst`: an unfocused sync past its per-pass budget, #783; `folders`: a document sent again after its folder was absorbed, #2434), the full texts the writer thread built, the bytes sent, and the pinned bytes of orphaned queued texts | the `RUSE_LSP_SYNC=full` kill-switch is set (WARN) |
| lsp root (RFC-0045 R4) | — (shown only while set) | the `RUSE_LSP_ROOT=cwd` kill-switch is set (WARN): every server has the working directory as its root and no workspace folders |
| lsp folders: *server* (RFC-0045) | per started language server with a folder list: its workspace folders, each relative to the working directory (`.` for it) or `~`-abbreviated, and whether the server takes folder changes (unknown until it answered `initialize`; without them no folder is added after start) | — (informational; no row under the kill-switch) |
| lsp server: *server* (RFC-0046 R9) | per language server kind with a state, its supervision: `starting`; `ready; crash count <n> (<m> this session)` (the count after decay); `stopped: exited cleanly; :lsp restart <key>`; `disabled by :lsp disable; :lsp enable <key>` (#2395) | `recovering: attempt <a>, next start in <t>` or `recovering: attempt <a>, starting` (WARN); `failed: disabled after 5 crashes (lsp.server_disabled); :lsp restart <key>` or `failed: <program> is not installed, not on PATH, or not executable (lsp.spawn_failed)` (WARN) |
| scheduler (RFC-0038 slices 2-3) | woken by its lanes (Unix), or polling on a tick where no waker exists; one `lane:` row per lane (`pty 3 in`, `lsp rust-analyzer out`) with its overflow policy, bound and, for a language server's lanes, the bytes queued; a `pool` row (its one worker, not started until the first job, jobs in flight, results dropped as stale); a `tasks` row with the LSP requests and pool jobs in flight by kind and how many ended done or cancelled | the `RUSE_SCHED=tick` kill-switch is set (WARN) |

Each row is `Status { Ok | Warn | Absent }` + a one-line human reason — the ok/warn/error shape Neovim uses.

## Architecture — pure builder, thin command

The core stays IO-free (INV): the check logic is a **pure function** in the frontend,

```
fn report(inputs: HealthInputs) -> HealthReport
```

where `HealthInputs` is a plain snapshot (active profile, caret gravity, terminal-cap ledger, current
file extension + the set of supported grammars, buffer count, trace status). This is fully unit-testable
with no terminal. `:checkhealth` (`Ex::CheckHealth`) gathers the snapshot from the running frontend and
renders `HealthReport` into the message area — a thin wiring layer over the tested
builder. This keeps the risk off the session loop (which has thin test coverage) and in a covered pure module.
As built (#938), `:checkhealth` lists one `OK` / `WARN` / `n/a` line per check in the view-only listing (the
message area ruse has for multi-line output, as `:print` uses) and leaves the one-line summary on the status
line.

## Non-goals (first slice)

Provider/LSP/plugin health (nothing to check yet — they report as they land); remote-runtime health
(F-017); a governance-side `ruse doctor` aggregator (that's a tooling concern, separate from the runtime
command). Injection/fold grammar health rides on F-015 #4.
