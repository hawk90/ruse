---
doc: rfc-index
project: ruse
title: "ruse RFC Index"
summary: >
  Index of ruse RFCs and their lifecycle (proposed/ → accepted/ when the linked D-* record is decided;
  rejected/ kept forever). RFCs are only for hard-to-reverse decisions (save format, plugin protocol, command
  semantics, document/transaction boundary, remote protocol, compatibility policy). Each follows
  spec/templates/rfc.md and ends with Alternatives / Rejected approaches / Trade-offs / Re-evaluation +
  Reference Invariants. Small changes go in PR descriptions, not RFCs.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../README.md
  - ../../spec/DECISIONS.md
  - ../../spec/templates/rfc.md
---

# ruse RFC Index

An RFC records *why*; the design docs record *how* (linked, not duplicated); the compact decision lives in
[`spec/DECISIONS.md`](../../spec/DECISIONS.md).

## Lifecycle

| Folder | Holds | Moves when |
| --- | --- | --- |
| `proposed/` | RFCs whose decision is still open | a new RFC starts here ([`spec/templates/rfc.md`](../../spec/templates/rfc.md)) |
| `accepted/` | RFCs whose `D-*` record in `spec/DECISIONS.md` is `decided` (including `decided (design)` and decided-but-deferred) | `git mv` from `proposed/` in the PR that marks the `D-*` record decided; set the RFC's `status: accepted` |
| `rejected/` | RFCs the maintainer turned down, kept forever so decisions are not re-litigated | `git mv` when rejected; the index row says what replaced it |

An RFC with more than one linked decision moves only when every one of them is decided; one open decision keeps
it in `proposed/`. An accepted RFC that a later decision supersedes or defers stays in `accepted/`, and its index
row says which decision did it. Each RFC is in exactly one row below.

A PR that ships a slice of an accepted RFC moves that slice from "Not yet shipped" to "Shipped" on the decision's
line in [`spec/CONTEXT.md`](../../spec/CONTEXT.md), and marks it done in the `D-*` Rollout and the index row below.
Name each unshipped slice by its issue. `gov context_digest` (R3) fails when a commit message on `HEAD`
closes an issue the digest still lists as not yet shipped, or when the current branch's open PR closes it
(`closingIssuesReferences`). It warns, naming the line, when GitHub records the issue as closed by another change:
fix the line then. The GitHub lookups run locally only (CI has no token, #2776), and their result depends on
GitHub's state at run time; `pr check` reading the PR body's `Closes #<n>` before the first push would make it
deterministic (#2777).

## Proposed

| RFC | Title | Decisions | Waiting on | Design detail |
| --- | --- | --- | --- | --- |
| [RFC-0006](proposed/RFC-0006-remote-runtime.md) | Remote Runtime & Agent | D-011/024/029/030/031/032 | D-024 (version skew) and D-032 (debug backend detail) are open; D-039 defers remote | [remote-runtime](../design/remote-runtime.md), [parity/remote](../parity/remote.md) |

RFC-0031 and D-072 are reserved by an unmerged draft (colour depth and dumb terminals, #1011), on the local branch
`rfc/1011-colour-depth-and-dumb-terminals` (not pushed); it is not listed until it merges.

## Accepted

| RFC | Title | Decisions | Note | Design detail |
| --- | --- | --- | --- | --- |
| [RFC-0001](accepted/RFC-0001-project-vision.md) | Project Vision & Non-Goals | D-020, D-021 | D-039 deferred the remote-first commitment; `spec/PROJECT.md` holds the current vision | [spec/PROJECT.md](../../spec/PROJECT.md), [design-charter](../architecture/design-charter.md) |
| [RFC-0002](accepted/RFC-0002-workspace-architecture.md) | Workspace Architecture | D-003 | | [architecture §7](../architecture/architecture.md), [parity/workspace](../parity/workspace.md) |
| [RFC-0003](accepted/RFC-0003-plugin-api.md) | Plugin API & Lifecycle | D-004, D-009, D-010 | deferred by D-039 | [architecture §4](../architecture/architecture.md), [protocols](../protocols/versioning-and-evolution.md) |
| [RFC-0004](accepted/RFC-0004-input-profiles.md) | Input Profiles & Command Layer | D-006, D-008 | D-008 narrowed by D-046 | [architecture §1–2](../architecture/architecture.md), [parity](../parity/README.md) |
| [RFC-0005](accepted/RFC-0005-terminal-capability.md) | Terminal Capability | D-015 | | [parity/terminal](../parity/terminal.md), [architecture §6](../architecture/architecture.md) |
| [RFC-0007](accepted/RFC-0007-transaction-engine.md) | Transaction Engine | D-001 | recovery journal refined by D-064 (RFC-0023) | [architecture §3](../architecture/architecture.md), [stability](../design/stability-and-observability.md) |
| [RFC-0008](accepted/RFC-0008-document-model.md) | Document Model & Coordinates | D-003, D-023 | typed-position boundary set by D-063 (RFC-0022) | [architecture §3](../architecture/architecture.md) |
| [RFC-0009](accepted/RFC-0009-render-model.md) | Render Model & Frontends | D-014, D-015 | render IR deferred by D-039; D-054 scopes a second tier | [render-and-frontends](../design/render-and-frontends.md), [parity/terminal](../parity/terminal.md) |
| [RFC-0010](accepted/RFC-0010-stability-observability.md) | Stability & Observability | D-016 | v0 scope narrowed by D-040; D-017 (PII) still open | [stability-and-observability](../design/stability-and-observability.md) |
| [RFC-0011](accepted/RFC-0011-layer-axis-terminology.md) | Layer-axis terminology (build_stage / architecture_tier) | D-036 | | [glossary](../../spec/glossary.yaml), [spec-validate](../operations/spec-validate.md) |
| [RFC-0012](accepted/RFC-0012-collapse-to-two-crate-editor.md) | Collapse to a two-crate terminal modal editor | D-039 | | [spec/PROJECT.md](../../spec/PROJECT.md) |
| [RFC-0013](accepted/RFC-0013-lang-arg-translation-stage.md) | Lang-Arg translation stage | D-048 | | [input-engine](../design/input-engine.md) |
| [RFC-0014](accepted/RFC-0014-emacs-input-profile.md) | The Emacs input profile (F-012) | D-049 | | [register-model](../design/register-model.md), [positions-history](../design/positions-history.md) |
| [RFC-0015](accepted/RFC-0015-emacs-caret-gravity.md) | Caret gravity (Emacs point is between-character) | D-050 | | [emacs-cursor-and-mark-fidelity](../design/emacs-cursor-and-mark-fidelity.md) |
| [RFC-0016](accepted/RFC-0016-emacs-command-divergence.md) | Emacs-vs-Vim command divergence = distinct Commands | D-051 | | [emacs-cursor-and-mark-fidelity](../design/emacs-cursor-and-mark-fidelity.md) |
| [RFC-0017](accepted/RFC-0017-better-than-vanilla-defaults.md) | Better-than-vanilla defaults at the frontend layer | D-056 | | [config-model](../design/config-model.md) |
| [RFC-0018](accepted/RFC-0018-multi-buffer-arena.md) | Multi-buffer arena and workspace-global state | D-057 | | [buffer-arena-and-global-state](../design/buffer-arena-and-global-state.md) |
| [RFC-0019](accepted/RFC-0019-version-named-milestones.md) | Version-named milestones | D-059 | | [spec/phases.yaml](../../spec/phases.yaml) |
| [RFC-0020](accepted/RFC-0020-ex-edits-in-the-trace.md) | Ex edits are recorded in the trace as resolved commands | D-061 | amended by D-069 (RFC-0028) | [command-engine §7.3](../design/command-engine.md) |
| [RFC-0021](accepted/RFC-0021-workspace-config-boundary.md) | The workspace config boundary (keymaps, `.ruse/` ownership, content-bound trust) | D-062 | | [config-model](../design/config-model.md) |
| [RFC-0022](accepted/RFC-0022-typed-positions-at-the-core-boundary.md) | Positions are typed at the core boundary | D-063 | | [reference-invariants](../invariants/reference-invariants.md) |
| [RFC-0023](accepted/RFC-0023-per-transaction-journal.md) | Per-transaction recovery journal (RJ01), state-dir location, three-way recovery | D-064 | amended by D-066 (RFC-0025: Amendment 2, schema 1.2) | [persistence-and-recovery](../design/persistence-and-recovery.md) |
| [RFC-0024](accepted/RFC-0024-line-terminated-text.md) | Line-terminated buffer text, the final newline as `'endofline'` | D-065 | | [persistence-and-recovery](../design/persistence-and-recovery.md) |
| [RFC-0025](accepted/RFC-0025-file-encodings.md) | File encodings at the persist boundary ('fileencoding', ++enc, C-x RET f) | D-066 | approved 2026-11-28 | [persistence-and-recovery](../design/persistence-and-recovery.md) |
| [RFC-0026](accepted/RFC-0026-large-file-safety.md) | Large-file safety: bounded undo, stop-at-first-match search, a highlight budget | D-067 | approved 2026-11-28 | [persistence-and-recovery](../design/persistence-and-recovery.md) |
| [RFC-0027](accepted/RFC-0027-cmdheight-shortmess-pager.md) | The message area: 'cmdheight', 'shortmess' flags and one pager for listing output | D-068 | approved 2026-11-28 | [render-and-frontends](../design/render-and-frontends.md) |
| [RFC-0028](accepted/RFC-0028-trace-exact-text-and-result-hash.md) | Exact free text and a result hash in the trace (amends RFC-0020) | D-069 | approved 2026-11-28 | [command-engine §7.3](../design/command-engine.md) |
| [RFC-0029](accepted/RFC-0029-spec-test-links.md) | Acceptance criteria and capabilities are linked to the tests that prove them | D-070 | approved 2026-11-28 | [spec-validate](../operations/spec-validate.md) |
| [RFC-0030](accepted/RFC-0030-own-tty-input-reader.md) | ruse owns the Unix tty input reader (#2525 loop block, escape deadline, modifyOtherKeys, in-band resize, hang-up) | D-071 | accepted 2026-12-22 by the maintainer, Q1-Q5 decided (slices 0-3 in v0.2.17, c2 vendored parser, default-on with a rollback switch until slice 4 (#2765), profile-scoped escape keys, E1); amends D-034 | [scheduler](../design/scheduler.md), [input-engine](../design/input-engine.md), [parity/terminal](../parity/terminal.md) |
| [RFC-0032](accepted/RFC-0032-cmdline-completion.md) | Command-line completion: extend the Ex completer, extract a shared engine when the minibuffer needs it | D-073 | approved 2026-11-30 | [input-engine](../design/input-engine.md) |
| [RFC-0033](accepted/RFC-0033-ex-command-line-front-end.md) | A table-driven Ex command-line front end generated from nvim's ex_cmds.lua | D-074 | approved 2026-11-30; lands in slices 1a–5 and F | [input-engine](../design/input-engine.md), [command-engine §7.3](../design/command-engine.md) |
| [RFC-0034](accepted/RFC-0034-editable-cmdwin.md) | An editable command-line window as a bottom-docked member of the window list | D-075 | approved 2026-11-30; lands in slices 0–4; wording amended by D-081 (RFC-0040) | [buffer-arena-and-global-state](../design/buffer-arena-and-global-state.md), [view-window-workspace](../design/view-window-workspace.md) |
| [RFC-0035](accepted/RFC-0035-child-process-environment.md) | An environment policy for child processes, by who chose the program | D-077 | approved 2026-12-07 (A+); slices 1 (#2026), 2a (#2045) and 2b (#2048) shipped | [lsp](../design/lsp.md), [config-model](../design/config-model.md) |
| [RFC-0036](accepted/RFC-0036-size-as-guidance.md) | Function and file size as guidance, not a merge gate | D-076 | approved 2026-12-01 | [size-guidance](../contributing/size-guidance.md) |
| [RFC-0037](accepted/RFC-0037-view-local-folds.md) | Folds and the fold options belong to the view, not the buffer | D-078 | approved 2026-12-07; slices 1-2 in v0.2.11 (#881, #1003), 3 (#2078) in v0.2.12, 4 #2079 | [view-window-workspace](../design/view-window-workspace.md) |
| [RFC-0038](accepted/RFC-0038-central-scheduler.md) | The central scheduler: one owner, one wake-up, bounded lanes | D-079 | approved 2026-12-09, open questions decided by the lead under delegation; slices 1 (#1870) and 2-3 (#968) in v0.2.13, 4 (#1021, #2010) in v0.2.14, 6 (#1012), 5 (#2185) later | [scheduler](../design/scheduler.md), [query-and-snapshot](../design/query-and-snapshot.md), [terminal](../design/terminal.md) |
| [RFC-0039](accepted/RFC-0039-query-layer-and-snapshots.md) | The query layer and snapshots: one line index, one freshness rule, inventoried caches | D-080 | approved 2026-12-09, open questions decided by the lead under delegation (Q2 with `versionSupport` in slice 4; Q6: #1020 gets its own design); slices 1 (#971), 2 (#972) and 3 (#975) in v0.2.13, 4 (#778) in v0.2.14, 5 (#2185) with RFC-0038's slice 5, 6 (#2228) in v0.2.13, shipped; the Query engine (#970) deferred | [query-and-snapshot](../design/query-and-snapshot.md), [scheduler](../design/scheduler.md) |
| [RFC-0040](accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md) | Ids, anchors and buffer lifetimes: never-reused handles, anchor generations across a reload, observable retirement | D-081 | approved 2026-12-09, open questions decided by the lead under delegation; slices 1 (#2074), 2-3 (#945), 4 (#973) and 5 (#2186, shipped by #2236) in v0.2.13, 6 (#942) and 7 (#949) in v0.2.14 | [anchor-store](../design/anchor-store.md), [buffer-arena-and-global-state](../design/buffer-arena-and-global-state.md), [view-window-workspace](../design/view-window-workspace.md) |
| [RFC-0041](accepted/RFC-0041-error-codes-and-reports.md) | Stable error codes, error reports and context chains | D-082 | approved 2026-12-09, open questions decided by the lead under delegation; slice 1 (#964) in v0.2.13, 2 (#773, #963) in v0.2.14, 3 (#2239) and 4 (#2240) later, 5 with a plugin API | [stability-and-observability](../design/stability-and-observability.md), [lsp](../design/lsp.md) |
| [RFC-0042](accepted/RFC-0042-buffer-storage.md) | Buffer storage for large files: scans off the keystroke path first, then line-aligned blocks | D-083 | approved 2026-12-09, open questions decided by the lead under delegation (Q2 differently: blocks are the design, but only slice 1 with #2172 and a shared `Session.initial` is scheduled, in v0.2.13; slices 2-6 wait for RFC-0026's trigger) | [anchor-store](../design/anchor-store.md), [persistence-and-recovery](../design/persistence-and-recovery.md) |
| [RFC-0043](accepted/RFC-0043-open-file-watcher.md) | Watching open files: own native backends (FSEvents, inotify) behind a FileWatcher trait, the polling sweep as their fallback | D-084 | approved 2026-12-11 by the lead under the maintainer's delegation, open questions decided as recommended; slices 1a (#2233, the reload bug fix, first), 1b (#2234), 2 (FSEvents) and 3 (inotify) (#1012); BSD (kqueue) unscheduled; RFC-0038's row 6 moved with slice 2 | [persistence-and-recovery §5](../design/persistence-and-recovery.md), [scheduler](../design/scheduler.md) |
| [RFC-0044](accepted/RFC-0044-incremental-didchange.md) | Incremental didChange: diff the last-sent text, queue ranged changes to a cap, build any full text off the loop | D-085 | accepted 2026-12-12 by the maintainer, Q1-Q4 decided by the maintainer; slice 1 #1020 in v0.2.14; slices 2 (#2307, the 1D hint) and 3 (#2308, `positionEncoding`) | [lsp](../design/lsp.md), [scheduler](../design/scheduler.md) |
| [RFC-0045](accepted/RFC-0045-language-server-workspace-folders.md) | Language-server workspace folders: one server per kind, each opened file's project root added as a folder | D-086 | accepted 2026-12-13 by the maintainer, Q1-Q2 decided by the maintainer; slices 1 (#2006, rust-analyzer adds only) and 2 (#2329) in v0.2.14 | [lsp](../design/lsp.md) |
| [RFC-0046](accepted/RFC-0046-language-server-supervision.md) | Language-server supervision: restart per kind with backoff, fail after five crashes, `:lsp restart` | D-087 | accepted 2026-12-13 by the maintainer, Q4 reversed (`M-x eglot-reconnect` in slice 3); amends D-040 for the LSP supervisor only and RFC-0045's restart order; slices 1-3 (#963) in v0.2.14; blocking cost amended (#1016) | [lsp](../design/lsp.md), [health-check](../design/health-check.md), [stability-and-observability](../design/stability-and-observability.md) |
| [RFC-0047](accepted/RFC-0047-milestone-hygiene-pass.md) | Code hygiene in two layers: clean as you code per PR, and an end-of-milestone audit | D-089 | accepted 2026-12-13 by the maintainer, Q1 decided as recommended (hotspots: top 5 over three milestones); layer A adds no review step, CI job or agent run; slices: dupfind vendoring (#2400) shipped; the layer A axis, the driver, the first audit in v0.2.15, the patterns catalog | [development-model](../operations/development-model.md), [review-axes](../operations/review-axes.md) |
| [RFC-0048](accepted/RFC-0048-lsp-resource-operations.md) | LSP resource operations: create, rename and delete files from a workspace edit, checked whole first | D-090 | accepted 2026-12-13 by the maintainer, Q1-Q6 decided as recommended (`failureHandling` unadvertised, unifying text-only edits a v0.2.16 follow-up, since amended by D-093: text-only edits apply whole, `textOnlyTransactional` advertised; no prompt for create or rename; 10 000-entry delete cap; `EXDEV` fails; no undo command; `workspace.fileOperations` out of scope); slices: parse and plan, create, rename, delete, remote (with F-017) | [lsp](../design/lsp.md) |
| [RFC-0049](accepted/RFC-0049-invariant-choke-points.md) | Enforce reference invariants at one choke point each | D-091 | accepted 2026-12-15 by the maintainer, Q1-Q5 decided as recommended (clippy as the default gate with canaries; INV-TEXT-TERMINATED reworded with an RFC-0024 §1 erratum; #2288 moved to v0.2.16; separate new IDs; the smaller v0.2.16: 0a, 0b, 1a, 2, 3, then 1b-1e); slices #2466 (0a), #2467 (0b), #2468 (1a), #2469 (2), #2288 (3), #2470 (1b), #2471 (1c), #2472 (1d), #2474 (1e), #2475 (0c), #2476 (0d), #2477 (1f), #2478 (4), #2479 (5a), #2480 (5b), #2481 (6); amended 2026-12-17 (#2501): the benefit is ~44 fixes stopped (14%) in the accepted inventory, not 108; rows INV-CMD-PATH (slice 7, #2502) and INV-WIDTH (slice 8, #2503) proposed, in v0.2.17; a brief-side R7 clause; amended 2026-12-18 (#2468): the INV-CHILD ban list extended, slice 1a errata | [reference-invariants](../invariants/reference-invariants.md), [architecture.yaml](../../spec/architecture.yaml) |
| [RFC-0050](accepted/RFC-0050-async-server-stop.md) | Stop a language server without blocking the loop: the loop drives the protocol, the reaper ends the process | D-092 | accepted 2026-12-18 by the maintainer, Q1-Q4 decided as recommended (option A; `:untrust` keeps the 500 ms grace; a second stop escalates; v0.2.16 after #2421, all of slice 2 to v0.2.17 if not ready at the cut); slices 1 and 2 (#2528) | [lsp](../design/lsp.md), [scheduler](../design/scheduler.md) |
| [RFC-0051](accepted/RFC-0051-edits-since-a-revision.md) | The edits since a revision, kept by the document: a bounded ring, read by the diagnostics carry | D-094 | accepted 2026-12-21 by the maintainer for v0.2.16, Q1-Q7 decided as recommended (always on, 256 lists / 1 MiB; an INV-TXN clause at rung C via `RevisionLog::advance` and a source-scan gate; an inside diagnostic the replay drops is dropped; `:e!` clears the ring; over the loop budget the carry replays); slices 1-2 (#2428); follow-ups #2568, #2569 in v0.2.17 | [lsp](../design/lsp.md), [anchor-store](../design/anchor-store.md) |
| [RFC-0052](accepted/RFC-0052-screen-differential-oracle.md) | A screen differential oracle against pinned nvim: headless `screenstring()`, window rows and the caret, under the known-divergence ratchet | D-095 | accepted 2026-12-21 by the maintainer (confirmed as proposed); #2103 slice B in v0.2.16; follow-ups #2573, #2574, #2575, #2576, #2579 | [testing-and-benchmarks](../operations/testing-and-benchmarks.md) |
| [RFC-0053](accepted/RFC-0053-workspace-tests-under-nextest.md) | Run the workspace tests under nextest: a process per test, doctests as their own step, no retries, leaks fail | D-096 | accepted 2026-12-26 by the maintainer, Q1-Q7 decided as recommended (1 s leak window, revisited after #2792; `deep-properties` switches too, at the core count; verify fails on a stale `RUST_TEST_THREADS`; 0.9.152 pinned, Renovate bumps; 2× the cores in `rust`, `rust-macos`, `rust-release`; a weekly `cargo test --workspace` job; leaks fail from the switch on); Q8 (a run from a real terminal) gates slice 2; slices 1 #2786 (root fix, before the switch), 2 the switch (#2791, merge-gated), 3 #2792 | [testing-and-benchmarks](../operations/testing-and-benchmarks.md) |
| [RFC-0054](accepted/RFC-0054-findable-source-and-test-layout.md) | A findable source and test layout: paths are code, `mod.rs` without behaviour, two unit-test forms, one test binary per area, domain folders, scripted moves | D-097 (amends D-096) | accepted 2026-12-26 by the maintainer, Q1-Q20 resolved under delegation (the maintainer's own calls on M2′, `highlight` and `syntax`, the test-support crate, the move method); tracking #2819; slices #2820 (0a), #2821 (0b, after #2817), #2822 (0c), #2823 (0d), #2824 (0e, merge-gated), #2825 (1, after RFC-0053 slice 2), #2826 (2), #2827 (3), #2828 (3b), #2829 (4), #2830 (5) | [module-layout](../contributing/module-layout.md) |
| [RFC-0055](accepted/RFC-0055-terminal-and-os-boundary.md) | The boundary for the terminal and the OS: a sans-IO protocol core, ports at the byte grain and where a peer can misbehave, contained functions elsewhere, an `arch deps` ratchet; the matrix records, it does not gate | D-098 | accepted 2026-12-27 by the maintainer, Q1-Q10 decided as recommended (port rule (1) or (2); profile rows in Rust; recordings on demand and per minor release; a session `Clock`; byte-fed Headless; fault cases in INV-PORT-CONFORM; no stub deletion, a Windows check job); tracking #2844; slices #2870 (S0), #2871 (S1), #2872 (S2), #2873 (S3), #2874 (S4) (S0-S2 v0.2.23, S3 v0.2.24, S4 v0.2.24-v0.2.25); evidence in [`evidence/RFC-0055/`](evidence/RFC-0055/README.md) | [input-engine](../design/input-engine.md) |

## Rejected (do-not-relitigate)

| RFC | Title | Replaced by |
| --- | --- | --- |
| [RFC-R001](rejected/RFC-R001-rust-dylib-plugin-abi.md) | Rust dynamic-library plugin ABI | WASM / versioned protocol (D-004, RFC-0003) |

New hard-to-reverse decisions get a new RFC in `proposed/` via [`spec/templates/rfc.md`](../../spec/templates/rfc.md).
