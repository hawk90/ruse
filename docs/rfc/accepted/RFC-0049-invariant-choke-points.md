---
doc: rfc
project: ruse
title: "RFC-0049: Enforce reference invariants at one choke point each"
summary: >
  A study of all 312 fix commits since 2026-11-01 found that 108 (35%) come from architectural invariants
  that are written in docs but enforced nowhere in code, so each call site must remember the rule. This RFC
  inventories every INV-* and the recurring rules the study names, each checked against the code at
  78a8a2d5, with the fixes each proposed choke point would have stopped. It sets an enforcement ladder (type,
  then one entry plus a gate proving it is the only path, then a debug assertion, then a test) and defines
  the markers. The default gate is clippy `disallowed-methods`, whose exemptions are `#[expect]` attributes
  that carry an INV reason and move with the code; a source scan is used only where clippy cannot express
  the rule. It explains why a per-site correctness gate is not the count gate that D-076 and RFC-0047 R8
  forbid, orders the work (child spawn, repaint, the lost wake first), and adds a process rule for fixes
  whose root cause is an unenforced invariant. Records D-091 (decided). Amended 2026-12-17 (#2501, after the
  blind re-investigation #2492): 108 is a class label, and the expected benefit is the inventory's own
  total, ~44 fixes stopped (14%); two recurring rules (the frontend command path, one width model), a
  brief-side clause in R7 and a two-rater re-evaluation condition are added. Amended 2026-12-18 (#2468):
  slice 1a errata, and the INV-CHILD ban list extended (`system`, `popen`, the `exec*` and `wait*`
  families, `before_exec`). Amended 2026-12-22 (#2503, #2588): slice 8 and INV-TXN's replace hole, as
  built; (#2478): slice 4, INV-CELL, as built.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../invariants/reference-invariants.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/architecture.yaml
  - ../../../spec/design-requirements.yaml
  - ../../reviews/2026-12-17-root-cause-reinvestigation.md
  - ../../contributing/ai-assisted-development.md
  - ../accepted/RFC-0024-line-terminated-text.md
  - ../accepted/RFC-0035-child-process-environment.md
  - ../accepted/RFC-0036-size-as-guidance.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0039-query-layer-and-snapshots.md
  - ../accepted/RFC-0047-milestone-hygiene-pass.md
  - ../proposed/RFC-0006-remote-runtime.md
---

# RFC-0049: Enforce reference invariants at one choke point each

- **Status:** accepted 2026-12-15 by the maintainer, Q1-Q5 decided as recommended (revision 6, after four
  independent review rounds and a double-check review; see [Changes since review](#changes-since-review));
  amended 2026-12-17 by #2501 ([Amendments](#amendments))
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-15
- **Decision link:** [D-091](../../../spec/DECISIONS.md) (decided)
- **Issues:** #2463 (this RFC, v0.2.16). The implementation issues are listed in [Slices](#slices). They are
  filed after acceptance. The process rule builds on #2462, which adds the study
  (`docs/reviews/2026-12-15-fix-root-causes.md`) and the working rules in
  `docs/contributing/ai-assisted-development.md`.

## Summary

[reference-invariants.md](../../invariants/reference-invariants.md) holds 30 language-independent rules.
Most are enforced, if at all, by each caller remembering them. The root-cause study
(`docs/reviews/2026-12-15-fix-root-causes.md`, added by #2462) traces 108 of 312 fixes since 2026-11-01 to
such rules. About 70 of them form clusters in which a rule was patched one consumer at a time.

**Amended by #2501** ([§ Amendments](#amendments)): 108 is the study's class label, not the share these
choke points address. The expected benefit is the inventory's own total: about 44 fixes (14% of 312) that
a choke point would have stopped.

This RFC decides five things:

1. **An inventory.** It covers every `INV-*`, and every recurring rule the study names that has no `INV-*`
   yet. For each it records:
   - how the rule is enforced today;
   - the fixes that the proposed choke point **would have stopped**;
   - where the choke point should live.

   Every row was checked against `origin/main` at `78a8a2d5`.
2. **An enforcement ladder** and the meaning of the markers ([R1](#r1-the-enforcement-ladder),
   [R2](#r2-what-the-markers-mean)).
3. **The gate.**
   - By default: clippy `disallowed-methods`, with each sanctioned site exempted by
     `#[expect(clippy::disallowed_methods, reason = "INV-…: …")]` on its function.
   - A declarative source scan only where clippy cannot express the rule.

   This is a yes/no correctness rule per site, not a count, so it does not conflict with D-076 or RFC-0047 R8
   ([R4](#r4-why-an-invariant-gate-is-not-a-d-076-gate)).
4. **The order.** First come INV-CHILD (11 fixes it would have stopped), then INV-REPAINT (#2446) and
   INV-WAKE (#2288), two open user-visible defects. Then INV-CELL, INV-KEY-ROUTE and INV-ASYNC-ORDER's
   consumption gate.
5. **A process rule.** When a fix's root cause is an unenforced invariant, the fix PR either enforces the
   invariant or files the enforcement issue in the same milestone, and the reviewer brief asks which.

## Premise: why the current approach exists

- **Invariants were written first, as a design registry, on purpose.** The registry says "code is only a
  proof of them". D-022 made it the single place where `INV-*` IDs are minted. Enforcement was left to the PR
  that implemented each rule.
- **Markers came later, and in prose** (#891). No tool reads them. The v0.2.14 review rated RA-ARCH-037
  ("Invariant enforcement level") `partial`: "The markers are still prose"
  ([2026-12-13-v0.2.14.md](../../reviews/2026-12-13-v0.2.14.md)).
- **Gates exist only where a decision asked for one.** They use four mechanisms:
  - clippy, under D-041's "one rule, one mechanism, the most accurate one" (`clippy.toml`; crate-root
    `#![deny(…, clippy::disallowed_methods)]` in `apps/tui/src/lib.rs:13` and `crates/core/src/lib.rs:21`);
  - `tools/rusekit/gov/rust_discipline.py`;
  - `spec/architecture.yaml`'s `forbidden_module_edges` and `txn_only_mutation` (#983), run by
    `ruse arch deps`;
  - three Rust scan tests: `no_unregistered_threads.rs` (#2204), `lsp_raw_boundary.rs` and
    `no_usize_coords.rs`.

  No rule says when an invariant gets one.
- **Gates were then constrained.** D-076 retired the size ratchet because a ceiling near its floor stopped
  unrelated PRs. RFC-0047 R8 asks any new gate for "its own `D-*` that answers D-076". This RFC is that
  `D-*` for invariant gates.

## Motivation / Problem

- **108 of 312 fixes (35%) are class (b), "missing architectural invariant"** (the study's cause table).
  Every (b) fix maps to a row of the [inventory](#inventory) or to the unmapped list below it.
  **Amended by #2501** ([§ Amendments](#amendments)): 108 is a class label; the choke points would have
  stopped about 44 (14%) by the inventory's own count.
- **The rule existed on paper while the code broke it.**
  - #1045: Ex edits bypassed the commit path.
  - #1124: anchors had no production callers.
  - #1927: only `Completion` and `Resolve` carried a revision.
  - #2288 (open): D-079's "no wake is lost" is violated.
  - #2446 (open): a code-action picker paints about 4 s late.
- **Rules were patched one consumer at a time.** #1823 fixed the PTY child's signals. The same day, #1864's
  title was "every child starts with default signals, not only the PTY".
- **Markers.** The registry marks 11 of its 30 invariants `NOT YET` or `PARTLY` (12 with the `DEFERRED`
  INV-REMOTE-FIRST), as the study says. The inventory finds six more whose code does not hold the rule as
  written: INV-TEXT-TERMINATED, INV-ASYNC-ORDER, INV-UNDO, INV-ORIGIN, INV-PROFILE-ISOLATION and
  INV-TRUST-1.

## Decision criteria (fixed before the options)

1. **Fixes stopped.** The mechanism must stop the bug class, not only the next reproducer.
2. **Proof of the only path.** "Enforced" means a machine check fails when a new path around the choke point
   appears.
3. **No collateral blocking (D-076).** A gate fails only a PR that adds a path around its rule. It never fails
   one because an unrelated count moved, and a move-only or split PR passes without an edit to the gate.
4. **One rule, one mechanism (D-041).**
5. **Cheap to run.** No new CI job, and cost is measured.
6. **Reversible per invariant.**
7. **Merge-gate paths stay with the maintainer** (AGENTS.md, #1922). Preference goes to mechanisms that need
   no per-invariant edits there.

## Options

| Option | What happens | Against the criteria |
| --- | --- | --- |
| A. Change nothing | The registry stays prose. | Fails 1 and 2. The study's (b) fixes came after their rules were written. |
| B. Process only (#2462's rules) | Agents search for other sites and file enforcement; reviewers check. | Meets 3-7, fails 2. It is needed anyway, beside C. |
| C. **One choke point per invariant, gate chosen per invariant (proposed)** | The ladder (R1), markers (R2), gates (R3), order (R6) and process (R7). | Meets 1-7, provided each gate keeps to R4's conditions. |
| D. A ratchet bucket per invariant | `gov ratchet` counts violations, allowed only to fall. | Fails 3: D-076's gate. |
| E. Runtime assertions only | `debug_assert!` at pass boundaries. | Fails 2: driven paths only. Kept as rung A. |
| F. One large enforcement refactor | Everything in one milestone. | Fails 6: big-bang (RFC-0047's anti-pattern). |

## Recommendation

Adopt **C together with B**: B is #2462 plus [R7](#r7-process-rule).

## Guide-level explanation

**For a contributor fixing a bug.** Name the invariant the bug broke. Then:

- At rung T or C, fix it at the choke point.
- Lower, raise the rung in this PR or file `fix(<scope>): enforce INV-… at <choke point>` in the same
  milestone.

The PR body says which.

**For a contributor adding a feature.** A `std::process::Command::new` outside `child/` fails clippy with
`use of a disallowed method … : INV-CHILD: spawn through child::Spec`. Call that instead. A real new
sanctioned site carries `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` on its function, and
the reviewer reads the reason. Moving the function moves the attribute with it.

**For a reviewer.** Which invariant does this change touch, at which rung? Did the PR keep it, raise it, or
file the work?

## Inventory

**Rungs.**

| Rung | Meaning |
| --- | --- |
| T | a type |
| C | one entry, proven the only path by a gate |
| E | one entry, nothing proves it is the only path |
| A | a runtime assertion |
| X | a test only |
| N | none |
| P | paper (the subsystem does not exist) |

**What "Stopped" counts.** The fixes whose bug is a path around the proposed choke point. With the choke
point and its gate in place, the bug could not have been written, or would have failed the gate. Fixes in
the same tag that the choke point would not have stopped are listed after "not:".

These are judgements from each fix's title and PR text. The study's per-fix data (its cause class and tag
per fix) is not in the repository. The study's tables are the committed evidence, and every PR number below
can be checked with `git log`. All file references are to `78a8a2d5`.

### Registered invariants (30)

| Invariant | Today | Evidence | Stopped | Choke point (target) and gate |
| --- | --- | --- | --- | --- |
| INV-DOC-VIEW | C | `forbidden_module_edges` document → view (`spec/architecture.yaml:26-36`, 9 files) | 0. Not: #2100 #2102 #2104 #2105 #2114 #2137, view state kept per buffer in `apps/tui`, outside the core rule | Holds for the core; RFC-0037 moved folds to `ViewId`. No new gate |
| INV-NO-GLOBAL-STATE | N (holds by structure) | 38 process-level statics in 24 files (signals, log, reaper, temp names); none hold editor state | 0 | None |
| INV-HANDLE | T, X (PARTLY, marked) | Private `DocumentId`/`ViewId(NonZeroU64)`, `checked_add` (`document.rs:61-66`); `AnchorId` generation-checked; generations `wrapping_add` (`anchor.rs:257`) | 0 | Keep; `WindowId` with #2079 |
| INV-POS-TYPED | C | `crates/core/tests/no_usize_coords.rs` (core `pub` API, empty allowlist, planted violation `:282`) | 0 | Keep |
| INV-ANCHOR | T, X | `AnchorStore::assert_invariants` (`anchor.rs:477`) only from tests | 0 (#1124 #1153 #1169 #2198 built or repaired the store) | Later: the store check at A in debug builds |
| INV-TEXT-TERMINATED | X, scoped narrower than the registry says | `with_tracked` sets `keep_final_newline` from the view's caret gravity for every edit it runs, so the rule holds for caret-on-char (Vim) views only (`editor/mod.rs:399-409`, citing RFC-0024 §4); the flag is off by default (`document.rs:202`); `keep_final_newline` returns early unless the text already ends in `\n` (`:650`); no assertion; property test `properties.rs:190-210` | 0. Not: #1084 #1365 #1369 #1563 #1572 (positions on the emptied buffer, a different rule); #1344 #1345 (RFC-0024 itself); #1297 (folds) | First align the registry with RFC-0024 §4 ([Q2](#open-questions)), then assert (A) in `Document::apply` for governed transactions |
| INV-TXN | C, with gaps | Private `text` (`document.rs:99`); `StaleBaseRevision` (`:513`); `debug_assert!` that the revision grows (`:577`); `txn_only_mutation` scan (`architecture.yaml:56-60`), which misses `Document::undo`/`redo`/`replacing`/`reload_tracked`/`reread_undoable` and `Document::apply` (`pub`, `:457`) | 1: #1045 | `EditorState::apply_txn` (`editor/mod.rs:394`) for edits. The whole-text replacements in `workspace/buffers.rs` (`:101`, `:130`, `:207`, `:258`, `:261`: reload, `:e!`, terminal snapshot) are **sanctioned exceptions** (INV-BUFFER-KIND, D-081): they run inside `with_tracked` or build a new `Document`. Gate: clippy on those `Document` methods (R3) |
| INV-UNDO | A (test-only callers), X | `UndoHistory::assert_invariants` (`undo.rs:862`) is called only from tests, fuzz targets and `headless.rs:509` | 1: #1116 | Later: the history check after each closed group in debug builds, cost measured first |
| INV-BUFFER-KIND | T (PARTLY, marked) | `BufferKind` field | 0 | Keep |
| INV-ORIGIN | T, with holes | No `Default` for `TransactionOrigin`/`Transaction` (`transaction.rs:8`, `:32`); `ChangeMeta.origin` is `None` for `Document::replacing` (`document.rs:175`); undo replay falls back to `UserInput` (`:1188`, `:1200`) | 0 | Origin required in `ChangeMeta` (T) |
| INV-CMD-SEMANTIC | T, C | `Command` enum; `forbidden_module_edges` input → frontend | 0 | Keep |
| INV-PROFILE-ISOLATION | X | `LayerStack::conflicts` (`keymap.rs:298-324`) only in `#[cfg(test)] mod keymap_check`; the Vim grammar is not covered | 0 | Marker `PARTLY` |
| INV-PRIORITY | E, X (PARTLY, marked) | `LayerStack::push` errors (`keymap.rs:250-268`) | 0 | Keep |
| INV-PLUGIN-NO-CORE, INV-PLUGIN-ISOLATED, INV-PROTOCOL-VERSIONED | P (NOT YET) | No plugin host | 0 | With F-016 ([Whole project](#whole-project-check)) |
| INV-CAP-DEGRADE | N (not verified in depth) | No test names it | 0 | None now |
| INV-REMOTE-FIRST | DEFERRED (D-039) | | 0 | |
| INV-ERR-CLASS | C for its gated parts (PARTLY, marked) | clippy denies; `gov rust_discipline` | 0 | Keep |
| INV-FAIL-BOUNDED | N as one rule | Lanes are bounded; each reader bounds itself. 76 `read_to_end`/`read_to_string` uses (39 in integration tests) and 63 `fs::read_to_string` | 2: #1756 #1795 (unbounded reads). Not: the other 15 bounds fixes (parsers, lanes, timeouts, arithmetic) | Later, and only after measuring: bounded-read helpers. A clippy ban would cover `Read::read_to_end`/`read_to_string` and `std::fs::read`/`read_to_string`; most hits read config and test files, which are not hostile, so the helper's scope is the first question |
| INV-STATUS | P (NOT YET) | | 0 | |
| INV-ASYNC-ORDER | E | Requests stamp in `send`/`send_at` (`requests.rs:187-236`); each kind's `Lag` is an exhaustive match (`:47-59`). But the TUI builds every `Stamped` itself with `Stamped::new` (`ingest.rs:301-335`, `lsp_coordinator.rs:1661`) and uses `Stamped<()>` as a freshness probe (`ingest.rs:286`, `diagnostics.rs:370`); each handler calls `admit` itself; fields are `pub` (`stamped.rs:27-31`); a code action with no origin skips the check (`ex_requests.rs:157`). `publishDiagnostics` ignores the publish's `version` (`lsp/protocol.rs:436`); a `Behind` conversion is carried forward, not dropped (`diagnostics.rs` module doc) | 1: #2028. Not: #2011 (dropped by mode and focus, not by revision), #2014 (the prefix is recomputed at accept; the menu stays open across edits on purpose, #1998), #2444 (outgoing order), #2324 (close and goto), #2330 #2360 #2431 (deliberate carries) | **C at best, not T**: the TUI stamps, so a private payload cannot prove the stamp. One consuming accessor, `Stamped::admit(self, ws, lag, &mut Latest, &mut FreshnessCounts) -> Admitted<T>` (`Apply`, `Rebase`, `Drop`), keeping D-080's `Rebase`, `Latest` and the counters; fields private; `freshness()` stays for probes. Diagnostics keep their carry; stamping by publish version is **dropped** from this RFC (it needs the text the server saw and risks #2360/#2431) |
| INV-CONTRACT-FIRST, INV-ADDITIVE | N (review) | `gov contracts` checks contract integrity only | 0 | None |
| INV-PROMOTION, INV-RENDER-IR | P (NOT YET) | | 0 | |
| INV-RENDER-PROFILE | N (not verified in depth) | | 0 | None now |
| INV-QUERY-SNAPSHOT | X | Two test files name it | 0 | None now |
| INV-SCHED-1 | C for threads (PARTLY, marked) | `no_unregistered_threads.rs` (per-file counts; it blanks only a literal `#[cfg(test)]`, as R3 notes) | 0 | Keep |
| INV-TRUST-1 | E | `trust::is_trusted`/`file_in_roots` are predicates each consumer calls | 1: #2030 (server trust at spawn). Not: #2022 #2031 #2321 (edit and URI checks), #1195 #1995 #1996 #2003 #2004 (file-system hardening) | A `Trusted` token only `trust.rs` builds, required by the workspace child class (T) |

### Recurring rules without an `INV-*` (proposed IDs)

| Rule (proposed ID) | Today | Evidence | Stopped | Choke point (target) and gate |
| --- | --- | --- | --- | --- |
| Child spawn and teardown: signal reset, own session or group, environment by class, stdio by class, SIGTERM then SIGKILL, bounded reap (`INV-CHILD`) | E for the environment, N for the rest | Six production sites. Each calls the env builder, but the signal reset, session or group, and teardown are per site. Gaps:<br>- the clipboard `has()` probe (`clipboard.rs:479-490`) has no signal reset, no group and an unbounded `.status()`;<br>- the agent transport (`remote/transport.rs`, spawned at `remote/client.rs:61`) has no own group, so ssh's children are not signalled; its `Drop` (`:299-301`) sends SIGKILL with no SIGTERM first, then a `wait()` with no deadline (prompt after SIGKILL, unbounded for a process in uninterruptible sleep, which `reap` gives up on);<br>- LSP ends its servers with its own bounded, group-wide escalation (`lsp/process.rs:115`). That is consolidation, not a bug, but `reap.rs` calls itself "the one place".<br>No gate | 11: #1758 #1783 #1784 #1791 #1823 #1825 #1826 #1864 #1879 #1939 #2020. Not: #1999 #2008 #2182 (close-on-exec at fd creation, see below), #1875 (a class's `TERM` value), #1878 #1916 (process signal setup), #2300 (LSP lanes), #1770 (`:!` cancel), #1827 (exit status), #2425 (shutdown protocol; it needs the multi-child end below) | `child::Spec`, a newtype over `std::process::Command` that **does not expose the inner `Command`**. It has builders for arguments, directory and per-class stdio, and `Spec::spawn(ChildClass) -> ChildHandle` applies the whole policy. Also:<br>- `ChildHandle::end(&Escalation)` and `child::end_all(&[ChildHandle], …)` through `reap`;<br>- **`ChildHandle` never exposes its `std::process::Child` or its pid for signalling.** `reap` moves under `child/`, and its pid-based functions (`signal`, `wait`, `end`, `end_group`, `wait_or_end`, `end_in_background`) become visible only there. Today four unbounded `child.wait()` calls exist (`remote/client.rs:301`, `clipboard.rs:468`, `shell.rs:619`, `lsp/client.rs:1085`), and `reap::signal` is called by pid from `lsp/process.rs:72` (`signal_each`);<br>- the PTY's `fork` path moves into `child::pty`.<br>Gate: clippy (R3) and visibility, proven on Unix. No Windows clippy job exists, so the `cfg(not(unix))` branches are not proven by the gate, and two of the four unbounded waits above are Windows-only (`clipboard.rs:468`, `lsp/client.rs:1085`). Without the teardown half the rule is rung E for teardown, and only 6 of the 11 fixes are stopped (#1758 #1784 #1825 #1826 #1939 are teardown) |
| Repaint after a state change (`INV-REPAINT`) | N | No dirty flag or type. A pass paints unless held for typeahead or macro replay (`painter.due(hold, now)`, `event_loop.rs:224-241`). `post_render` (`frame.rs:645-689`) runs after the paint and applies LSP edit batches, the applyEdit status and the refs and code-action pickers; it returns a plain `bool`, used only for #1018's held accept (`event_loop.rs:245-253`). Its other changes wait for the next key, wake or timer | 0 merged; #2446 open | `post_render` and every post-paint step return `Repaint` (`Now` or `Settled`), which the loop **`match`es**. A `match`, not `#[must_use]` alone, because `let _ =` defeats `#[must_use]`; `#![deny(clippy::let_underscore_must_use)]` in the loop's modules closes that too. A PTY test with a tight bound |
| LSP request staleness | see INV-ASYNC-ORDER | | | |
| Ex / commit mutation path | see INV-TXN | | | |
| The wake and readiness rule (`INV-WAKE`) | X for the flag protocol, N for tty readiness | `Waker::wake`/`Scheduler::sleep` (`sched.rs:141-163`, `:696-703`); the store-then-load race is tested 20 000 times (`sched/tests.rs:267`). tty readiness is unprotected (#2288). The PTY tests send an Esc every 2 s (`pty_lsp_writes.rs:51`, `pty_lsp_faults.rs:66`). `sched.rs:16` still says "No wake is lost" (#2415) | 1: #2227. Not: #2055 (perf). Open: #2288 (a hang) | A wake that does not share crossterm's signal path, or a level-triggered tty check before each blocking wait (#2288 weighs them). Proof: a deterministic collision test (X); the structure is the choke point |
| UTF-8 tolerance of buffer bytes (`INV-BYTES`) | E | Text is `Arc<Vec<u8>>` (`document.rs:99`). Helpers exist (`cells::glyphs`, `cells.rs:372`; `motion::boundary::char_len_at`), but callers decode for themselves: 41 non-test `from_utf8_lossy` sites (7 core, 34 tui) after comments, strings and test items are blanked, many not on buffer text; `String::from_utf8(..).ok()` drops non-UTF-8 clipboard text (`core/clipboard.rs:70`) | 8 (about 5 to 8): #1242 #1249 #1266 #1268 #1579 #1647 #1828 #2126. #1266 and #2126 (render as `<xx>`) count only if the view owns display cells, and #1828 only if the clipboard path reads through it. Not: #1248 (recovery), #1956 (parity) | One byte-tolerant view of buffer text in core; the gate scope is designed in its slice. Later: cost L |
| Key routing through the engine (`INV-KEY-ROUTE`) | E | One chain: `on_key` → `route_key` (`session/route.rs:66`, `:304-338`), with `feed_engine` (`keys.rs:487`) last. `:normal` uses it. But:<br>- each intercept yields to a pending engine on its own, and the completion popup does not check (`completion.rs:421`);<br>- intercepts run commands outside `feed` (`normal_keys.rs:452-517`, `:574`; `keys.rs:382`, `:427`; `normal_keys/normal_chord.rs:113`);<br>- the Emacs profile's view mode does the same (`emacs_files/view_mode.rs:50`, `:68`);<br>- paste bypasses the key path (`route.rs:157`).<br>`keys.rs` holds both the intercepts and the finishing point (`feed_engine`; `run_fed`, `:734`) | 6: #1065 #1066 #1096 #1574 #1575 #1594. Not: #1062 #1067 #1074 #1103 (engine grammar and replay), #1183 #1600 (parity) | Intercepts move out of `keys.rs` into an `intercepts/` module and return a decision (`Pass` or `Own(commands)`). One finishing function in `route_key` runs the commands and checks the engine's pending state once, for Vim and for Emacs (its `C-u` argument and `C-x` prefix). Gate: the declarative scan forbids `.run(` in `intercepts/` and `emacs_files/view_mode.rs` (clippy cannot ban a method by caller module) |
| Wide-glyph cell integrity (`INV-CELL`) | C in `screen.rs` (private `cells`, writes through `put_clean` → `unpair`, `:158`, `:201`); E/X in `term_grid.rs` (no single put; width from `UnicodeWidthChar`, `:874`, not core `cells`) | Property test `term_grid_conformance.rs:841-856` | 7 (4 to 7, by design): #1749 #1763 #1806 #1824 #1861 #1871 #2061. The combining-mark joins (#1763 #1861 #1871) count only if the single `put` owns joins as well as widths. Not: #2072 #2083 #2124 (width model), #2122 (fold summary) | One private-cell `put` in `term_grid` using the core width model (visibility). vttest and the conformance fixtures guard behaviour |
| Display rows (`INV-ROWS`) | E | `trait Lines` (`viewport.rs:8`) is used by scroll and `zz`/`zt`/`zb`; the window paint (`ui/render/window.rs:341-350`), caret (`caret.rs:28-45`) and screen motions (`screen_motion.rs:77`) compute rows themselves | 5 (4 to 5): #2093 #2095 #2115 #2119 #2169. #2093 (painting after a line) counts only if the window paint reads rows from `Lines`. Not: #2150, #2060 #2125 #2148 (popup windows) | `Lines` the only row source; `line_layout` visible only to it (visibility). Later |

**Not mapped to an invariant.** These (b) fixes have no rule to attach to:

- data loss: 7 (#1038 #1039 #1041 #1042 #1044 #1051 #1054, all from the 2026-11-02 audit);
- duplicated logic: 3 (#1086 #2017 #2062);
- terminal I/O: 2 (#1768 #1836);
- cache: 1 (#2139).

**Close-on-exec is not part of INV-CHILD.** Its fixes (#1999 #2008 #2182) were fds created without the flag.
A spawn-time sweep needs `close_range` or `closefrom` in `pre_exec`, and macOS has neither: this machine's
SDK headers declare only `posix_spawn`'s `POSIX_SPAWN_CLOEXEC_DEFAULT`, which std's `pre_exec` path does not
use. The rule stays at fd creation, as `pty.rs:467` (`O_CLOEXEC`) and `signals.rs:162` (`FD_CLOEXEC`) do. A
candidate gate, clippy on `libc::pipe`/`libc::dup`/`libc::open` in favour of close-on-exec forms, is left for
a later study.

**Amended by #2501** ([§ Amendments](#amendments)): two recurring rules are added, the frontend command path
(`INV-CMD-PATH`) and one width model (`INV-WIDTH`).

## Reference-level explanation

### R1. The enforcement ladder

1. **T, a type.** Examples: private fields with one constructor; an exhaustive match; a value the caller must
   `match`; a token only the owning module can build.
2. **C, one entry plus a gate.** A second path fails CI (R3).
3. **A, a runtime assertion** at the pass boundary. Debug builds, driven paths only.
4. **X, a test** of the outcome.

T and C are choke points. A and X are evidence that the rule holds, not proof that no path goes around it.

### R2. What the markers mean

- **No marker (enforced):** the rule holds at T or C, and a test plants a violation and sees it rejected (a
  compile-fail doctest, or a planted-violation case as in `no_usize_coords.rs:282`). The entry names the
  choke point and the gate.
- **PARTLY ENFORCED:** some paths hold at T or C and others do not, or the rule holds only at A or X. The
  marker names what holds and the missing gate.
- **NOT YET ENFORCED:** no mechanism holds the rule, or its subsystem does not exist. Once the subsystem
  exists, the marker names the enforcement issue.

Slice 0a marks INV-TEXT-TERMINATED, INV-ASYNC-ORDER, INV-UNDO, INV-ORIGIN, INV-PROFILE-ISOLATION and
INV-TRUST-1 as `PARTLY`.

### R3. The gate: measured options, chosen per invariant

Measured 2026-12-15, at a load average of about 180 on 12 CPUs, with a probe crate under the pinned toolchain
(`rust-toolchain.toml`: 1.100.1, clippy 0.1.100; 1-4 s per run). The round-1 probes ran on 1.99.0 and were
repeated on 1.100.1. There were no workspace builds.

| Mechanism | What it catches (measured) | Tests | Cost | Path |
| --- | --- | --- | --- | --- |
| Type or visibility | Exact | n/a | None | Ordinary code |
| clippy `disallowed-methods` | Resolved paths: an aliased `use … as C; C::new`, a function pointer, a call in a local macro, a method on a `Command` returned by a helper (`c.spawn()`), and `child.kill()`. A crate's own method by path (`gateprobe::doc::Doc::undo` flagged, a same-named `Flags::undo` not) | `#![cfg_attr(test, allow(clippy::disallowed_methods, reason = …))]`, placed after the crate-root `#![deny(…)]`, exempts unit tests while the lib pass still flags production code. Integration tests and benches need a file-level allow: 9 files for INV-CHILD (spawns: `agent_client.rs`, `agent_mock_ssh.rs`, `pty_trace_replay.rs`, `trace_replay_ex.rs`, `support/mod.rs`; `libc::kill`: `pty_suspend.rs:152`, `pty_lsp_writes.rs:73`, `pty_lsp_faults.rs:106`, `:148`, `:201`, `benches/sched_latency.rs:241-244`), up to 15 test, bench and fuzz files for the `Document` methods | Inside the required clippy job: no added CI time | `clippy.toml`, the crate roots |
| `#[expect(…, reason = "INV-…")]` at a sanctioned site | `#[expect]` fails under `-D warnings` when its lint no longer fires (a stale exemption); `clippy::allow_attributes_without_reason` fails an exemption with no reason | n/a | None | Ordinary code |
| Declarative scan (`spec/architecture.yaml`) | Line regex. **It blanks only a literal `#[cfg(test)]`** (`tools/rusekit/arch/source_scan.py:31`), so `#[cfg(all(test, unix))]` items stay visible (`child_signals.rs:102`, `:112`, `:124`, `:150`; `signals.rs`): 12 `Command::new` hits in `apps/tui/src` against 7 with those blanked. `apps/tui/tests/source_scan/mod.rs:121` has the same gap. Keyed by file path | Skipped | `ruse arch deps`: 6.4 s wall, 1.6 s CPU over 527 files | YAML, `tools/rusekit/arch` (not merge-gate paths) |
| Rust scan test | As the declarative scan, plus per-site counts | Skipped | A test binary | `apps/tui/tests/` |

**The default is clippy.** It is exact, it follows the code through moves and splits (the exemption is an
attribute on the function), and it costs nothing extra. Use a source scan only for rules clippy cannot
express, such as "no call of X from module Y". The scan's test blanking first learns `cfg(all(test, …))`
(slice 0b).

**The exemption rule** (slice 0b, in `tools/rusekit/arch`).

- **Reasons.** Every `allow` or `expect` that names `clippy::disallowed_methods` or
  `clippy::disallowed_types` carries `reason = "INV-<id>: …"`, where `<id>` is in the registry.
- **`expect`, not `allow`.** Outside test crates and the crate-root `cfg_attr(test, …)`, it is an `expect`,
  so a stale one fails.
- **No group bypass.** On 1.100.1, `#[allow(clippy::style)]`, `#[allow(clippy::all)]` and
  `#[expect(clippy::style)]` each silence the ban (probe). So does `#[allow(warnings)]` (or `expect`, inner
  or outer) wherever the crate root does not deny the lint by name: test crates, the `ruse` binary,
  `tools/dupfind` (probe, #2467 review). The check rejects group-level `allow` or `expect` of
  `clippy::style`, `clippy::all` and `warnings` in production code.
- **No renamed names.** With `renamed_and_removed_lints` allowed, the old names `clippy::disallowed_method`
  and `clippy::disallowed_type` silence the ban without a warning (probe). The check treats the old names
  as the ban and rejects an `allow` or `expect` of `renamed_and_removed_lints` in production code.
- **One function, not a scope.** An exemption on a `mod`, `impl` or `trait` exempts everything in it. The
  check rejects a ban exemption on one in production code.
- **Test code by name is test code.** The scans skip `tests.rs` and `*_tests.rs` files by name. The check
  requires each such file under `src/` to be declared by a test-only `mod` (or by test code), and rejects a
  production `#[path]` module into a test crate's tree (#2467 review).
- **Readable attributes.** In production code the check rejects an attribute that is a macro metavariable
  (`#[$m]`) and an `allow`, `expect` or `cfg_attr` with a `$` outside a string (`allow($l)`,
  `allow(clippy::$g)`, `allow($($l)*)`, `cfg_attr(all(), $a)`): the lint they name is not in the text.
- **No module-wide exemptions.** The check rejects inner `#![allow|expect(clippy::disallowed_*)]`, except the
  crate-root `cfg_attr(test, …)`.
- **OS-specific sites.** The check accepts `#[cfg_attr(<os>, expect(…))]`. An `#[expect]` over a call cfg'd
  to one OS is unfulfilled on the other (probe), and that would turn macOS clippy red on `main`, which
  `rust-macos`, not a required check, would not stop at merge.
- **By content, not by file.** The check finds attributes by content. This replaces the first draft's "files
  that `clippy.toml` names", which named nothing.

**Canaries against inert gates.** A `clippy.toml` path that no longer resolves, for example after a method
rename or a libc reorganisation, gives only a warning ("does not refer to a reachable function"), even under
`-D warnings` (probe). The ban would then silently stop. So each banned path gets one canary: an item with
`#[expect(clippy::disallowed_methods, reason = "INV-…: canary")]` that makes exactly that call. If the path
stops resolving, the expectation is unfulfilled and the build fails (probe). The canaries are also the
planted-violation tests that R4 condition 3 asks of a clippy gate. A path that exists on one OS only (Linux
`clone`) gets a `cfg`'d canary.

**What the gate does not see.**
- **Windows.** No CI job runs clippy on Windows, so the `cfg(not(unix))` branches are not proven by the gate.
- **Exemptions outside the attribute text** (#2467 review). The check reads attributes as written. It does
  not expand macros, so code a macro (or a proc macro) generates is not read; in production code it rejects
  the metavariable forms above, so a `macro_rules!` there cannot build an exemption. Four configuration
  paths can silence a ban for a whole crate: a `[lints]` or `[workspace.lints]` table in a `Cargo.toml`,
  `rustflags` with `-A`/`--cap-lints` in a `.cargo/config.toml`, `CLIPPY_CONF_DIR` or `CLIPPY_ARGS` in its
  `[env]`, and a second `clippy.toml` or `.clippy.toml` (it replaces the root one for its crate). The check
  rejects each of these in the repository, lint names spelled with `-` or `_`, dot directories included
  (`.git` and `.claude` aside). It cannot see the `RUSTFLAGS`, `CLIPPY_CONF_DIR` or `CLIPPY_ARGS`
  environment variables of the process, or a configuration outside the repository; CI sets none of them
  except `--cfg fuzzing` for the fuzz build.
- **Fuzz.** `fuzz/` is compiled, never linted (`ci.yml`'s "Fuzz targets compile"), so it gets no allows: an
  `#[expect]` there would never be checked.
- **dupfind.** `tools/dupfind` has no `clippy.toml` of its own and inherits the root one; CI lints it
  (`ci.yml:102`). A ban therefore applies there too.

clippy's own `allow_attributes_without_reason` is not used crate-wide: it would demand reasons on 42 unrelated
`#[allow]`s (53 in 34 files today, 11 with reasons).

**Per invariant:**

| Invariant | Gate | Why |
| --- | --- | --- |
| INV-CHILD | clippy: `std::process::Command::{new, spawn, output, status}`, `std::process::Child::{kill, wait, try_wait, wait_with_output}`, `std::os::unix::process::CommandExt::pre_exec`, `libc::{fork, vfork, forkpty, execve, execvp, posix_spawn, posix_spawnp, kill, killpg, waitpid}`, and `libc::clone` on Linux (a path that does not resolve on macOS warns there; its canary is `cfg`'d). Plus visibility: `reap`'s pid functions are private to `child/`.<br>`#[expect]`s sit in `child/` and on five named sites outside it, each signalling no child:<br>- self-SIGWINCH: `signals.rs:43`, `:116`, `sched.rs:162`;<br>- the own-group stop, `kill(0, SIGTSTP)`: `signals.rs:238`;<br>- the `kill(pid, 0)` liveness probe of another session's journal owner: `persist/journal/owner.rs:121`.<br>Reasons: `INV-CHILD: self-signal`, `own-group stop`, `liveness probe` | Exact, method calls included. `child::Spec` never hands out its `Command`, and `ChildHandle` never hands out its `Child`, so neither spawn nor teardown can happen elsewhere. **Why the five exemptions and not dropping `libc::kill` from the ban:** with `kill` unbanned, any module could signal a child by a pid read from a log or `/proc`, and teardown would be back to rung E. The five sites are stable and categorically not child management, so each `#[expect]` documents why it is not a path around the rule |
| INV-TXN | clippy: the `Document` methods `apply`, `apply_tracked`, `undo`, `redo`, `undo_from`, `redo_from`, `undo_tracked`, `redo_tracked`, `undo_chronological`, `chronological_from`, `chronological_tracked`, `line_undo`, `line_undo_tracked`, `reload_tracked`, `reread_undoable`, `replacing`, and `Transaction::new`. So 0c removes none of the live scan's coverage (`architecture.yaml:56-60` forbids `*_tracked` today). clippy also flags calls inside `ruse-core`, so the `#[expect]`s sit on:<br>- **each delegating `Document` fn:** `undo` → `undo_from` → `undo_tracked` and its redo and chronological siblings, `line_undo` (`document.rs:888`), `reread_step` (`:1030`, which calls `apply_tracked` at `:1032`), and the three `Transaction::new` sites (`:907`, `:960`, `:986`);<br>- **each `EditorState` mutator:** `apply_txn`, `with_tracked`, the three `Transaction::new` sites (`editor/mod.rs:425`, `:462`, `:629`), `UndoStep`'s apply (`:608-616`), and `line_undo_at` (`:639-643`);<br>- **the `buffers.rs` replacements.**<br>`txn_only_mutation` keeps only its `Transaction {` literal pattern, which clippy cannot see | Exact. The first draft's regex `\.redo\(` would have matched the flag getter `self.ed.ws.redo()` (`keys.rs:794`) and failed `main` |
| INV-REPAINT | Type: a `match` on `Repaint` in the loop, plus `#![deny(clippy::let_underscore_must_use)]` in `event_loop.rs` and `frame.rs`, plus a PTY test | Compiler |
| INV-ASYNC-ORDER | Visibility: private fields, `admit` the one consuming accessor (C) | The stamp itself stays the TUI's job, so not T |
| INV-WAKE | Structure plus a deterministic test | Timing; no static check |
| INV-KEY-ROUTE | Scan: `.run(` in `intercepts/` and `view_mode.rs` | A "who calls" rule clippy cannot express |
| INV-TRUST-1 | Type: `Trusted` | Compiler |
| INV-CELL, INV-ROWS | Visibility | Compiler |
| INV-TEXT-TERMINATED, INV-UNDO | A plus existing tests | The outcome is cheap to check |
| INV-BYTES, INV-FAIL-BOUNDED | Designed in their slices | Scope first |

### R4. Why an invariant gate is not a D-076 gate

D-076 removed a gate that failed on a **count** moved by unrelated work. The ceiling was arbitrary, and
passing meant bending the code to the number. An invariant gate differs:

- **It is a yes/no rule per site.** Each exemption is an attribute on a function, with an INV reason (for INV-TXN that is about fifteen functions in two files, every one a delegation or a mutator). There is no budget and
  no ratchet.
- **Who it fails.** It fails a PR that adds a path around the rule, the PR that would start the next fix
  chain.
  - A PR that only **moves** a sanctioned function passes with clippy: the `#[expect]` moves with it.
  - Under a path-keyed scan (INV-KEY-ROUTE, and `no_unregistered_threads.rs` today), a move-only PR can fail.
    Its message must then name the one-line edit (the new path), so the fix is mechanical. That residue is
    why clippy is the default.
- **Passing it is the fix:** call the choke point.
- **Precedent:** `txn_only_mutation` (#983), `no_unregistered_threads.rs` (#2204), `lsp_raw_boundary.rs`,
  `no_usize_coords.rs` and D-041's clippy denies are live gates of this kind.

**Conditions.** An invariant gate must:

1. Name an `INV-*`.
2. Be yes/no per site, with exemptions as attributes on functions, each with a reason, and never a number to stay under.
3. Have a planted-violation test.
4. Fix a false positive in the gate, never by contorting code.
5. Be re-evaluated after two false positives in a milestone.

### R5. Registry and tooling changes (slices 0a, 0b)

- **0a, docs and spec.**
  - The ladder and marker wording go into the registry header.
  - The six markers are added.
  - INV-TEXT-TERMINATED is realigned with RFC-0024 §4 ([Q2](#open-questions)).
  - `INV-CHILD`, `INV-REPAINT` and `INV-WAKE` are minted, with `spec/CONTEXT.md` (`gov context_digest` R2).
    `INV-KEY-ROUTE`, `INV-CELL`, `INV-BYTES` and `INV-ROWS` are minted with their slices.
- **0b, tools.**
  - The exemption-reason check.
  - `cfg(all(test, …))` blanking in `tools/rusekit/arch/source_scan.py` and in
    `apps/tui/tests/source_scan/mod.rs`.
  - Planted-violation cases in `tools/tests/`.

### R6. Order

Ranked by fixes stopped and open user-visible defects, against cost and risk. A live defect ranks above
history at equal cost. Platform-sensitive slices wait for `rust-macos` (AGENTS.md §6).

| Rank | Invariant | Stopped | Open defect | Cost | Risk | Milestone |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | INV-CHILD | 11 (+1 trust) | 3 gaps (clipboard probe, agent teardown, agent group) | S for the gate (1a), then M over 1b-1f | Platform (fork, signals, reaping) | v0.2.16 |
| 2 | INV-REPAINT | 0 | #2446 | S | Low | v0.2.16 |
| 3 | INV-WAKE | 1 | #2288, a hang | M-L | Platform (kqueue, epoll) | v0.2.16 if [Q3](#open-questions) moves #2288 |
| 4 | INV-CELL | 7 | none known | M | VT conformance (vttest fixtures guard) | v0.2.17 |
| 5 | INV-KEY-ROUTE | 6 | completion popup ignores a pending engine | M, 2 PRs | PTY intercept suites | v0.2.17 |
| 6 | INV-ASYNC-ORDER consumption gate | 1 | code action with no origin | M | LSP tests | v0.2.17 |
| 7 | INV-TXN clippy ban, INV-ORIGIN | 1 | none | S-M, S | Low | v0.2.17 (Q5) |
| later | INV-BYTES (8, L), INV-ROWS (5, M), INV-FAIL-BOUNDED (2, M), INV-TEXT-TERMINATED (after Q2), INV-UNDO | | | | | v0.2.18+ |

The first draft ranked INV-ASYNC-ORDER third and INV-KEY-ROUTE fifth, on tag counts of 8 and 12. Recounted
as fixes stopped, they are 1 and 6.

### R7. Process rule

#2462's rule 2 reads: "name the invariant the bug broke; if nothing enforces it, enforce it or file that in
the same milestone". This RFC adds:

- **"Enforce"** means raising the invariant to T or C (R1), with a gate under R3 and R4.
- **A fix PR whose root cause is an invariant** names the `INV-*` and states one of:
  - enforced here (rung, gate);
  - enforcement filed as #N (`fix(<scope>): enforce INV-… at <choke point>`, same milestone);
  - already enforced; the fix is at the choke point.
- **The reviewer brief** asks for that line and checks it against the registry.
- **The milestone review** reports RA-ARCH-037 as a count per rung, report-only (RFC-0047 R8).
- **The brief** (amended by #2501, [§ Amendments](#amendments)) states the rule and its scope, and a file
  fence never excludes a site of the rule: the author lists the fenced sites and the lead resolves them.

## Whole-project check

- **Remote (D-039 defers it; RFC-0006).** The agent will spawn language servers and shells on the remote
  host. It is the same binary (`transport::local_command` runs `current_exe`), so `child::Spec` and its clippy
  gate cover it. Its stdio policy is per class:
  - the `Transport` class keeps an inherited stderr in headless `ruse ssh` (`app/cli.rs:251-283`), because
    ssh's authentication and host-key errors and the agent's logs reach the user there (`transport.rs:7`;
    RFC-0006 sends agent logs to stderr);
  - under the TUI, stderr goes to a pipe drained into the log, so it cannot draw over the screen. That
    drain is a reader thread, so it must be registered under INV-SCHED-1 (a lane, or an entry in
    `no_unregistered_threads.rs` with its reason). This is a rule for that future change: today the agent
    runs only headless.

  The first draft's "no inherited stderr" is withdrawn. Remote LSP replies keep INV-ASYNC-ORDER through the
  same `admit`.
- **Both profiles.**
  - INV-KEY-ROUTE covers the Emacs view mode and the Emacs engine's pending state (`C-u`, the `C-x` prefix).
  - INV-TEXT-TERMINATED is Vim-only by RFC-0024 §4 (Q2).
  - INV-REPAINT and INV-WAKE are profile-independent.
- **Platforms.**
  - INV-CHILD: fork, `login_tty` and signal masks differ between macOS and Linux (AGENTS.md's `forkpty`
    hazard).
  - INV-WAKE: #2288 is kqueue's edge trigger; epoll must be checked too.
  - Close-on-exec has no spawn-time sweep on macOS (above).
  - Windows: the clipboard's `where` probe goes through `child::Spec` too; signal steps are Unix-only, as
    `reap` is today.
- **Plugin API (F-016).** Plugins will spawn processes and register key intercepts:
  - a plugin process is a `ChildClass` (environment, trust and teardown by class), reached through a host
    capability that calls `child::Spec`;
  - a plugin intercept returns the same `Pass`/`Own(commands)` decision, finished by the same function.

  INV-PLUGIN-NO-CORE and INV-PLUGIN-ISOLATED then sit on these choke points rather than beside them.
- **Design requirements.**
  - SPEC-002 ("invariants per core concept", partial): this RFC is its enforcement half.
  - SCHED-002 ("user input and screen refresh always outrank background work", partial): INV-REPAINT and
    INV-WAKE are two of its preconditions.
  - DET-002 ("async results recorded as ordered replayable events", partial): `admit` is where an outcome
    is decided, so it is where a replay would record it.
  - XPLAT-003 ("process signal semantics abstracted", partial): `child::Spec` and `reap` are that
    abstraction.
  - STAB-005 (minimal crash path) is unchanged.

## Reference Invariants

- **Changes the marker semantics** for every `INV-*` (R2).
- **Proposes** `INV-CHILD`, `INV-REPAINT`, `INV-WAKE` (slice 0a), and `INV-KEY-ROUTE`, `INV-CELL`,
  `INV-BYTES`, `INV-ROWS` (with their slices).
- **Changes no runtime behaviour by itself.** Each slice keeps INV-TXN and input → `Command` → editor.

## Failure modes & Recovery

- **A gate has a false positive.** Fix the gate; a second one in a milestone triggers re-evaluation.
- **An exemption has no reason or goes stale.** It fails the reason check, or `#[expect]`'s unfulfilled
  lint.
- **A slice regresses behaviour.** One PR per slice, with PTY tests, and `rust-macos` where
  platform-sensitive. Each slice reverts alone.
- **The inventory goes stale.** It is a snapshot at `78a8a2d5`; the markers are the live record.

## Security impact

Positive:

- Every child gets a reset signal mask, its own group, and stdio by class.
- The agent's ssh children are signalled with their group.
- The workspace class requires a `Trusted` token.

No new surface.

## Performance impact

- The gates cost nothing at runtime.
- clippy runs in the existing job.
- The scan grows by the reason check, well under a second of CPU.
- Assertions are debug-only. INV-UNDO's is measured before it lands.

## Compatibility & Migration

None user-visible. Code that spawns, mutates a document or finishes a key uses the choke point; the lint
message names it.

## Observability

- The markers name rung and gate.
- RA-ARCH-037 is reported as a count per rung.
- Lint messages carry the INV id and the function to call instead.

## Side effects

- One concept (the ladder) and one attribute form (`#[expect(…, reason = "INV-…")]`) for contributors.
- Integration tests that spawn processes or drive `Document` directly carry one file-level `#![allow]` each.
  That is 9 files for INV-CHILD (spawns and `libc::kill`) and up to 15 for `Document`.
- The `Transport` class keeps an inherited stderr in headless mode (above). Under the TUI, agent stderr moves
  to the log, so ssh errors must be surfaced from the log as messages.
- The inventory drifts from the code; the markers do not.
- Agents may over-apply R7 to class (c) slips. It applies only when a reviewer can name the invariant.

## Rollback

- **Per invariant:** remove its `clippy.toml` entries and exemption attributes (or its scan entry), revert
  its type change, and restore its marker.
- **Whole RFC:**
  - restore the registry header's marker wording;
  - drop the reason check and R7;
  - mark D-091 superseded.

  The choke points (`child::Spec`, `Repaint`, `admit`) are ordinary code and stay.

## Alternatives

Options A, B, D, E and F above. For the mechanism:

- A declarative scan as the default, as the first draft proposed: rejected. It blanks only a literal
  `#[cfg(test)]`, misses method calls on returned values, and keys exemptions by file path, so a move-only PR
  fails.
- A Rust scan test per invariant: kept only for threads.

## Rejected approaches

- **A ratchet per invariant:** a count gate (D-076).
- **Assertions instead of choke points:** no proof of the only path.
- **One big refactor:** not reversible per invariant.
- **Stamping diagnostics by publish version:** dropped. It needs the text the server saw, and it risks the
  carries of #2360 and #2431.
- **Close-on-exec at spawn:** no portable sweep on macOS.

## Trade-offs

- clippy needs file-level allows in integration tests that legitimately do what the gate forbids.
- The scan that remains (INV-KEY-ROUTE) is path-keyed and regex-based. Its messages name the edit.
- Fixes-stopped counts are judgements by title and PR text. The rows list the PR numbers so they can be
  re-judged.

## Re-evaluation conditions

- **A gate has two false positives in a milestone:** fix it or demote the invariant to `PARTLY`.
- **A gate blocks a PR that adds no path around the rule:** remove it and record why.
- **The next fix study finds (b) fixes at an invariant marked enforced:** reopen that row.
- **clippy gains caller-scoped bans** (or dylint becomes acceptable under D-034): move INV-KEY-ROUTE off the
  scan.
- **macOS gains `closefrom`, or std spawns through `posix_spawn` with `POSIX_SPAWN_CLOEXEC_DEFAULT`:** revisit
  close-on-exec at spawn.
- **The next fix study** (added by #2501) counts "fixes stopped" with two raters on a shared sample; the
  inventory's counts are re-judged against it.

## Slices

Each slice below becomes one implementation issue, filed after acceptance; the issue numbers are added
when they are filed. Milestones follow Q5.

| Slice | Issue | Milestone |
| --- | --- | --- |
| 0a | #2466 `docs(invariants): ladder, markers and INV-CHILD/REPAINT/WAKE (RFC-0049 slice 0a)` | v0.2.16 |
| 0b | #2467 `build(arch): INV exemption-reason check and cfg(all(test)) blanking (RFC-0049 slice 0b)` | v0.2.16 |
| 1a | #2468 `fix(tui): enforce INV-CHILD with a clippy gate on today's sites (RFC-0049 slice 1a)` | v0.2.16 |
| 2 | #2469 `fix(tui): enforce INV-REPAINT with a Repaint value every post_render caller handles (RFC-0049 slice 2)` | v0.2.16 |
| 3 | #2288 and #2415 (already filed): INV-WAKE | v0.2.16 |
| 1b | #2470 `refactor(tui): move reap, child_signals and child_env into child/ (RFC-0049 slice 1b)` | v0.2.16 if time, else v0.2.17 |
| 1c | #2471 `refactor(tui): child::Spec and ChildHandle at every spawn site (RFC-0049 slice 1c)` | v0.2.16 if time, else v0.2.17 |
| 1d | #2472 `refactor(tui): one process-group registry in child/ for suspend and the watchdog (RFC-0049 slice 1d)` | v0.2.16 if time, else v0.2.17 |
| 1e | #2474 `fix(remote): end the agent with SIGTERM then SIGKILL and a bounded reap; stderr by class (RFC-0049 slice 1e)` | v0.2.16 if time, else v0.2.17 |
| 0c | #2475 `fix(core): enforce INV-TXN with clippy on the Document mutators (RFC-0049 slice 0c)` | v0.2.17 |
| 0d | #2476 `fix(core): require an origin in ChangeMeta (RFC-0049 slice 0d)` | v0.2.17 |
| 1f | #2477 `fix(lsp): a Trusted token for workspace children (RFC-0049 slice 1f)` | v0.2.17 |
| 4 | #2478 `fix(tui): enforce INV-CELL with one private put in term_grid (RFC-0049 slice 4)` | v0.2.17 |
| 5a | #2479 `refactor(tui): key intercepts return a decision finished in one place (RFC-0049 slice 5a)` | v0.2.17 |
| 5b | #2480 `fix(tui): enforce INV-KEY-ROUTE with a scan, and route paste through it (RFC-0049 slice 5b)` | v0.2.17 |
| 6 | #2481 `fix(lsp): Stamped::admit as the one consuming accessor (RFC-0049 slice 6)` | v0.2.17 |
| 7 | #2502 `fix(tui): enforce INV-CMD-PATH at dispatch_resolved (RFC-0049 slice 7)` (added by #2501) | v0.2.17 |
| 8 | #2503 `fix(core): enforce INV-WIDTH with one width model in cells (RFC-0049 slice 8)` (added by #2501) | v0.2.17 |

The slices in detail:

- **0a.** Registry: wording, markers, the INV-TEXT-TERMINATED realignment with an erratum note at RFC-0024
  §1 ([Q2](#open-questions)), and the first IDs. Docs and spec.
- **0b.** Tools: the exemption-reason check, `cfg(all(test, …))` blanking in both scanners, and planted
  violations.
- **0c.** INV-TXN: the clippy entries (including the four `*_tracked` names the live scan forbids), about
  fifteen `#[expect]`s on the delegating `Document` fns and `EditorState` mutators plus the `buffers.rs`
  replacements, up to 15 test and bench allows, and `txn_only_mutation` narrowed to the struct literal.
  Size S-M.
- **0d.** INV-ORIGIN: the required origin in `ChangeMeta`.
Slice 1 is **gate first, consolidate later**. The gate lands at size S and stops new spawners at once. Each
later move into `child/` leaves an `#[expect]` unfulfilled, and the build then forces its deletion, so the
exemption list can only shrink.

- **1a. INV-CHILD gate.**
  - The `clippy.toml` entries (R3).
  - `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` on today's sites:
    - the six spawn sites;
    - the five `kill` sites that signal no child;
    - `reap.rs`'s pid functions;
    - `child_signals.rs`'s `pre_exec` calls (`:24`, `:46`);
    - `lsp/process.rs`'s signalling.
  - The crate-root `cfg_attr(test, …)`.
  - The integration-test allows.
  - One canary per banned path (R3).

  Size S. Platform-sensitive only in that macOS clippy must pass: use `cfg_attr(<os>, expect(…))` for
  OS-specific sites.
- **1b. Pure move.** `reap.rs`, `child_signals.rs` and `child_env.rs` move into `child/`, with no change in
  behaviour.
  - `child_signals.rs` belongs there because its production `pre_exec` calls (`:24`, the signal reset; `:46`,
    `setsid`) are part of the spawn policy, and `pre_exec` is banned elsewhere.
  - `child_env.rs` moves too, so the whole policy lives in one module.
  - The moved `#[expect]`s become one module's.
- **1c. `Spec` and `ChildHandle`, and the sites move.** `reap`'s pid functions become private to `child/`.
  - `ChildHandle` carries every operation the sites use today through `reap` by pid:
    - `peek`/`exited` (`pty.rs:248`, `:255`, `:684`; `lsp/client.rs:603`);
    - `end_in_background`, with the process-wide `hurry_background` and `finish_background` (`pty.rs:441`,
      `:456`, `:457`);
    - `end_group` (`shell.rs:753`);
    - `wait_or_end` and `end` (`clipboard.rs:270-300`);
    - a cancellable `wait(deadline, breakcheck)` (`shell.rs:684`).

    Only the `fork` itself moves to `child::pty`.
  - `LspClient`'s `#[cfg(not(unix))]` branches (`lsp/client.rs:605`, `try_wait`; `:1084-1085`, `kill` and
    `wait`) also go through `ChildHandle`.
  - Moving the sites onto `Spec::spawn(ChildClass)` already gives the clipboard probe and the agent their
    signal reset and own group, and the probe its bound.
  - Each site's `#[expect]` from 1a is deleted as it goes unfulfilled.

  Platform-sensitive.
- **1d. The group registry.** A registry of live process groups in `child/` replaces `lsp/process.rs`'s
  `LIVE`. It is non-blocking and allocates nothing, but it is **not for use from a signal handler**: `try_lock`
  is not async-signal-safe, and like `LIVE` it is called from the watchdog thread, not from a handler.
  - Children register by class at spawn.
  - `child::groups::{stop_all, continue_all, hang_up_all}` serve the suspend path (`signals.rs:229` →
    `stop_all`, then `SIGCONT`) and the watchdog (`signals.rs:179` → `hang_up_all`).
  - **Ordering.** A leader leaves the registry, under its lock, before any reap of it. That covers
    `ChildHandle::end`, `child::end_all`, the background reaper and `end_group`. The signalling side holds
    the lock across both its check that the leader is still registered and the `kill`, so a pid is never
    signalled after its reap could have freed it for reuse.
  - **Contention.** A failed `try_lock` skips the signal, as `LIVE` does today (`lsp/process.rs:66`).
  - **No allocation** on the signalling path.
  - **Membership, by class.**
    - `stop_all` and `continue_all` cover the `Workspace` class (language servers) only, as today.
    - `:terminal` jobs and `:!` shells keep running while the editor is suspended, which matches nvim.
      Registering them would be a behaviour change, and this RFC does not make it.
    - `hang_up_all` covers the same class: language servers, as today (#1923). A `:terminal` job is hung up
      by its PTY master closing, and a `:!` shell runs within its command.
- **1e.** INV-CHILD behaviour that the moves do not give:
  - the agent's `Drop` escalation: SIGTERM, then SIGKILL, then a bounded reap;
  - stderr by class;
  - LSP's `end_all` moves onto `child::end_all`.

  Platform-sensitive.
- **1f.** INV-TRUST-1: the `Trusted` token. The workspace class takes it, which is a new `ChildClass` shape
  (D-077's classes are unchanged in meaning).
- **2.** INV-REPAINT. It builds on the #2446 fix (local branch `fix/2446-lsp-paint-and-snippets`, commit
  `a61e1414`, unmerged), which already has `post_render` report `accepted || has_deferred()` and has the
  loop run another pass. Slice 2 turns that `bool` into `Repaint` and makes all three callers handle it:
  - the event loop's `match` (`event_loop.rs:245-253`);
  - `app/session.rs:768`;
  - `headless.rs:311`, which ignores the value today.

  It also adds the lint and a PTY test with a tight bound.
- **3.** INV-WAKE: #2288 and #2415 ([Q3](#open-questions)). Platform-sensitive.
- **4.** INV-CELL, v0.2.17.
- **5a.** INV-KEY-ROUTE, v0.2.17: move the intercepts out of `keys.rs`, add the decision type, and one
  finishing point with the pending check for both profiles.
- **5b.** INV-KEY-ROUTE gate, v0.2.17: its scan entry, and paste through the finishing point.
- **6.** INV-ASYNC-ORDER, v0.2.17: `admit` as the one consuming accessor, private fields, and the
  code-action origin.

Later: INV-BYTES, INV-ROWS, INV-FAIL-BOUNDED, INV-TEXT-TERMINATED's assertion, INV-UNDO's assertion.

## Open questions

All five decided by the maintainer at acceptance (2026-12-15), each as recommended:

1. **Q1, the default mechanism: decided, clippy.** `disallowed-methods` with `#[expect(…, reason = "INV-…")]`
   exemptions and one canary per banned path. A declarative scan is used only where clippy cannot express
   the rule (INV-KEY-ROUTE).
2. **Q2, INV-TEXT-TERMINATED: decided, reword.** The registry is reworded to RFC-0024 §4's scope (caret-on-char
   views). An erratum note at RFC-0024 §1 points to §4 (slice 0a). The rule is then asserted for governed
   transactions (a later slice).
3. **Q3, #2288: decided, moved to v0.2.16** (it is there now).
4. **Q4, the new IDs: decided, separate IDs:** `INV-CHILD`, `INV-REPAINT`, `INV-WAKE` (slice 0a), then
   `INV-KEY-ROUTE`, `INV-CELL`, `INV-BYTES`, `INV-ROWS` with their slices.
5. **Q5, the v0.2.16 scope: decided, the smaller scope.**
   - v0.2.16: 0a, 0b, 1a (the gate first), 2 and 3, then 1b-1e if there is time.
   - v0.2.17: 0c, 0d and 1f, with 4-6.

## Changes since review

Round 1 (independent review, NOT READY). Each claim was checked against the code or a probe crate before
acting on it.

- **M1, the clippy test exemption.** Confirmed by probe: `cfg_attr(test, allow)` after the deny exempts unit
  tests, the lib pass still flags production code, and method calls (`.spawn()`, `.kill()`) are flagged. Five
  integration-test files need allows. clippy is now the default (R3, Q1, D-091). The regex `Child::kill` is
  gone.
- **M2, `blank_test_items` matches only a literal `#[cfg(test)]`.** Confirmed (`source_scan.py:31`; 12 hits
  against 7). The import ban is dropped. `child::Spec` does not expose its `Command`. Slice 0b fixes the
  blanking in both scanners.
- **M3, "Fixes" recounted as fixes stopped, and R6 re-ranked.**
  - KEY-ROUTE 6 and ASYNC-ORDER 3, as the reviewer said (ASYNC-ORDER became 1 in round 2).
  - Trust: 1 (#2030).
  - CHILD: 11. The reviewer's four exclusions plus close-on-exec (3), #1770, #1827 and #2425.
- **M4, ASYNC-ORDER is C at best.** Confirmed: the TUI calls `Stamped::new` and probes with `Stamped<()>`.
  `admit` keeps `Rebase`, `Latest` and the counters. Stamping diagnostics by publish version is dropped.
- **M5, INV-TXN widening.** Confirmed: `buffers.rs` calls `replacing`, `reread_undoable` and
  `reload_tracked`, and `keys.rs:794` is a flag getter. The reloads are sanctioned exceptions. The widening
  moves to clippy, which resolves `Document::redo` exactly (probe: a same-named method was not flagged).
- **M6, KEY-ROUTE layout.** Confirmed: the split into `intercepts/`, Emacs view mode and pending state, and
  `normal_keys/normal_chord.rs:113`. One reviewer citation corrected: `run_fed` is at `keys.rs:734`, not
  `:740`.
- **M7, slices split.** 0 → 0a-0d, 1 → 1a-1d, 5 → 5a-5b.
- **m1, path-keyed allows.** Exemptions are now attributes that move with the code. The check is by
  attribute content. R4's wording is corrected for path-keyed scans.
- **m2, close-on-exec.** Confirmed: no `closefrom` or `close_range` in the macOS SDK. Removed from INV-CHILD.
- **m3, agent stderr.** Confirmed (`transport.rs:7`, `cli.rs:251-283`). The policy is per class, with a side
  effect noted.
- **m4.** Added the [Whole-project check](#whole-project-check).
- **m5, INV-FAIL-BOUNDED.** Confirmed: 76 and 39, plus 63 `fs::read_to_string`. Deferred with scope as the
  first question.
- **Low items.** All confirmed and applied:
  - "every pass paints" corrected (typeahead and macro hold);
  - `let _ =` closed by a `match` plus `let_underscore_must_use`;
  - Q2's flag scope;
  - LSP `end_all` called consolidation;
  - the agent `Drop` wording;
  - 41 `from_utf8_lossy` sites;
  - 527 files;
  - the marker count aligned with the committed study (11, 12 with DEFERRED; the first draft's "13" came
    from an earlier draft of the study);
  - `recs2.json` is no longer cited as evidence.

Double-check review (ACCEPT-WITH-CHANGES, probed on the pinned 1.100.1 toolchain). Each item was checked
with a probe crate on 1.100.1 or against the code:

- **Inert gates.** Confirmed: a stale path warns only. Canaries are added, and they double as the planted
  violations.
- **Group bypass.** Confirmed: `allow(clippy::style)`, `allow(clippy::all)` and `expect(clippy::style)` all
  bypass the ban. The reason check rejects them and inner module-wide exemptions, and accepts
  `cfg_attr(<os>, expect)`. Confirmed: a bare `expect` over a Linux-only call is unfulfilled on macOS.
- **Gate first.** Adopted. Slice 1 is now 1a (gate) → 1b (pure move) → 1c (`Spec`, `ChildHandle`, sites) →
  1d (group registry) → 1e (behaviour) → 1f (`Trusted`).
- **Slice 2.** Confirmed the three `post_render` callers, and the #2446 branch's `a61e1414`
  (`has_deferred`, another pass); slice 2 builds on it.
- **Q5.** The smaller v0.2.16 is adopted as the recommendation.
- **Q2.** The RFC-0024 §1 erratum is added.
- **Windows, fuzz, dupfind.** Noted (R3, the INV-CHILD row).
- **`vfork`, `clone`.** Added.
- **Wording.** D-091's revision is updated, the registry is renamed "not for use from a signal handler", and
  the probe toolchain is recorded.

Round 4 (independent review, READY with nits): slice 1a moves `child_signals.rs` (its `pre_exec` calls)
and `child_env.rs` under `child/`, states the group registry's ordering and its class membership, and routes
`LspClient`'s non-Unix branches through `ChildHandle`.

Round 3 (independent review, NOT READY, two design blockers). Each finding was checked against the code:

- **Blocker 1, `libc::kill`.** Confirmed: five production uses are not child management (`signals.rs:43`,
  `:116`, `:238`, `sched.rs:162`, `persist/journal/owner.rs:121`). Other `kill(pid, 0)` hits
  (`clipboard.rs:768`, `:773`, `lsp/client.rs:1400`, `lsp_coordinator.rs:3307`) are inside test items.
  Chosen: named `#[expect]`s outside `child/` rather than unbanning `kill`, so teardown stays at C (R3
  table).
- **Blocker 2, suspend and watchdog.** Confirmed: `signals.rs:229` and `:179` reach `stop_all` and
  `hang_up_all` through `signal_each` → `reap::signal` over the static `LIVE` with `try_lock`. Slice 1a now
  has a signal-safe group registry in `child/` with the same properties.
- **`ChildHandle` operations.** Confirmed at every cited site, plus `shell.rs:684`'s cancellable
  `reap::wait`. They are listed in 1a.
- **INV-TXN.** `Document::reread_step` (`document.rs:1030`, calling `apply_tracked` at `:1032`) added to
  the exemptions.
- **Allows.** 9 integration-test and bench files, not 5. R3 and Side effects updated.

Round 2 (independent review, NOT READY, short edits). Each finding was checked against the code:

- **MAJOR-1.** Confirmed: the live scan forbids `undo_tracked`, `redo_tracked`, `chronological_tracked` and
  `line_undo_tracked`. All four were added to the clippy list, so 0c removes no coverage.
- **MED-1.** Confirmed: clippy flags in-crate calls. The exemptions are now listed: each delegating
  `Document` fn, each `EditorState` mutator, and the replacements. The "named sites" wording in R3, R4 and
  D-091 is fixed, and 0c is re-sized. One reviewer citation was off: `line_undo` is at `document.rs:888`, not
  `:889`; `:641` is inside a `with_tracked` closure, but its exemption goes on the enclosing `line_undo_at`
  either way.
- **MED-2.** Confirmed: four unbounded `wait()`s and `reap::signal` called by pid from `signal_each`.
  `ChildHandle` never exposes its `Child`, `reap`'s pid functions are private to `child/`, and clippy bans
  `Child::{kill, wait, try_wait, wait_with_output}` and `libc::{kill, killpg, waitpid}` outside it. The count
  stays 11 under that design, and the row says it would be 6 without it.
- **LOW-1.** Confirmed from the fix messages: #2011 drops by mode and focus, and #2014 recomputes the
  prefix. ASYNC-ORDER now stops 1 (#2028), in the row, R6 and D-091.
- **LOW-2.** 1a now carries the probe's and the agent's reset and group; 1b keeps the agent escalation,
  stderr by class and `end_all`.
- **LOW-3.** The INV-SCHED-1 registration of a future stderr drain is noted.
- **Counts.** CELL, ROWS and BYTES now show their ranges and the fixes that depend on the slice design.

## Amendments

### #2501: the expected benefit, two recurring rules, the brief (2026-12-17)

**Found** by the blind root-cause re-investigation
([2026-12-17-root-cause-reinvestigation.md](../../reviews/2026-12-17-root-cause-reinvestigation.md), #2492),
measured at `b2ad0270`. It re-classified fixes on five independent axes without reading this RFC (its
Method lists the breaches of that blindness). The accepted text above is unchanged except for the marked
pointers; this section is normative where it differs.

1. **The expected benefit (Summary, Motivation).** 108 (35%) is the first study's class label for "missing
   architectural invariant", not the share these choke points address. The inventory's own total of
   "Stopped" is about 44 fixes in the accepted inventory, 14% of 312 (37 at the low ends of the CELL, ROWS
   and BYTES ranges); INV-WIDTH below adds 3 on one rater's reading. The
   second study's sequence count is 13-15%, and it puts all design causes at 20-30% of product fixes
   (moderate confidence). The order (R6) and the decision are unchanged: they were ranked by fixes stopped,
   not by 108.
2. **New recurring rule: the frontend command path (`INV-CMD-PATH`, proposed).** A row of its own, not a
   scope extension of INV-KEY-ROUTE: INV-KEY-ROUTE is about how a key reaches the engine, this is about
   how a resolved `Command` reaches the editor once the engine has produced it.

   | Rule (proposed ID) | Today | Evidence | Stopped | Choke point (target) and gate |
   | --- | --- | --- | --- | --- |
   | A resolved command runs through one finishing function, which applies the rewrite chain and the side effects every command path needs (special registers, `.` repeat) (`INV-CMD-PATH`) | E | `dispatch_resolved` (`app/session/commands.rs:205`) has one caller; 46 direct `ed.run` calls in 13 `app/session*` files bypass it (not every bypass is a defect). The `"/` register is synced on one path only (`cmdline_ctx.rs:108`); `.` re-implements fold and indent steps (`keys.rs:819-846`) | Not counted (the second study gives evidence, not a count): 0db6be1f (#2176); open #2271 (Ex commands that search leave `"/` stale) | `dispatch_resolved` (or its successor) as the one path; the gate is designed in its slice, beside INV-KEY-ROUTE's intercept scan (5b). Slice 7: #2502 (v0.2.17) |

3. **New recurring rule: one width model (`INV-WIDTH`, proposed).** The display width of text is computed
   at five or more sites: `cells.rs`, `editor/range.rs::cluster_cells`, `input/display_opts.rs`,
   `term_grid` (`UnicodeWidthChar`), and the stale public `pos.rs::byte_to_cell` (`:108`, unused in
   production, documented as the renderer's). #1266 declared one model; #2072, #2083 and #2124 then fixed
   sites one at a time. INV-CELL's row lists those three under "Not" (width model), so a row of its own:

   | Rule (proposed ID) | Today | Evidence | Stopped | Choke point (target) and gate |
   | --- | --- | --- | --- | --- |
   | Every display-width computation uses core's one width model (`INV-WIDTH`) | E | Five or more sites, above | 3: #2072 #2083 #2124 (the second study's reading, one rater) | Core `cells` as the only width function; `byte_to_cell` removed or routed through it. INV-CELL's single `put` (slice 4) consumes it. Gate designed in its slice. Slice 8: #2503 (v0.2.17) |

   For items 2 and 3: each ID enters the registry (docs/invariants/reference-invariants.md), with its
   marker, in its slice (#2502, #2503).

4. **R7, a brief-side clause.** The brief states the rule and its scope, and a file fence never excludes a
   site of the rule: the author lists the fenced sites and the lead resolves them. The second study found 9
   of 17 sampled fix briefs never ask for other sites and 38 of 114 fence files off. The rule is
   [ai-assisted-development.md § How agent work is run](../../contributing/ai-assisted-development.md#how-agent-work-is-run),
   harness rule 1.
5. **Re-evaluation.** The next fix study counts "fixes stopped" with two raters on a shared sample: the two
   raters of the second study agreed on 2 of 7 shared commits, and its shares are ±10 points at best.
6. **R6, the order: no change.** INV-CHILD first is supported by the second study (#1823 → #1864 in its
   random sample).

### #2468: slice 1a errata and the INV-CHILD ban list (2026-12-18)

**Found** while landing slice 1a (#2468) and in its independent review, against the code at `171f14a3` and
`libc` 0.2.191. Normative where it differs from the text above.

1. **R3, the test allows.** Eleven integration-test and bench files take INV-CHILD's file-level allow, not nine (`pty_sched.rs` joined when #2511 added a `kill` to order its SIGWINCH count):
   `apps/tui/tests/system_replay.rs` also spawns (it imports `Command as Proc` and runs the binary).
2. **R3, Linux-only paths.** `libc::vfork` is Linux-only, like `libc::clone` (it does not resolve on macOS).
   Linux-only entries carry `allow-invalid = true` in `clippy.toml` and a Linux-only canary.
3. **Changes since review, Round 4.** The move of `child_signals.rs` and `child_env.rs` under `child/` is
   slice 1b (#2470), as § Slices says, not 1a.
4. **R3, the INV-CHILD ban list, extended.** The list above left spawn and reap paths open. Added:
   `CommandExt::before_exec` (the deprecated alias of `pre_exec`); `libc::{system, popen, execv, execl,
   execle, execlp, wait, waitid, wait4}`; Linux-only, `libc::{execvpe, fexecve, sigqueue, daemon}`; and,
   macOS-only, `libc::execvP`. `reap::peek`
   (`libc::waitid`) takes an `#[expect]` with `reap`'s other pid functions. `CommandExt::exec` stays unbanned:
   it replaces the process and makes no child. `libc` 0.2.191 has no `wait3`.
5. **R3, the own-group stop.** `kill(0, SIGTSTP)` (`signals.rs`) reaches the editor's whole group, which
   today includes the agent and any in-flight clipboard probe (neither has a group of its own until #2471);
   it is a sanctioned exemption, but not "signalling no child".
6. **1a, `lsp/process.rs`'s signalling.** It has no banned call (it goes through `reap::signal`), so it takes
   no `#[expect]`, which would be unfulfilled; the gap closes when `reap`'s pid functions are private to
   `child/` (#2471).

### #2470-#2472: slices 1b-1d, as built (2026-12-21)

Slices 1b, 1c and 1d landed in one PR at the maintainer's direction (each commit reverts alone, newest
first). Normative where it differs from § Slices and R3.

1. **Names.** `reap.rs`, `child_signals.rs` and `child_env.rs` became `child::reap`, `child::signals` and
   `child::env`. Callers were updated; no re-export of the old paths was kept.
2. **Two spawn entry points, not one.** `Spec::spawn(ChildClass)` serves `Shell`, `Helper` and `Transport`.
   A language server starts through `Spec::spawn_workspace(policy, outer)`, which returns the environment
   report beside the handle (the report is made whether or not the server starts) and puts the leader in
   the group registry; it is also where 1f's `Trusted` token goes. A `:terminal` job is forked by
   `child::pty::spawn(argv, slave)`.
3. **`child::pty` takes the fork's preparation too.** Not "only the fork": the argv, the `Terminal`
   environment, the exec candidates and the empty mask are built there, so the PTY child's whole policy
   sits in `child/`. The PTY (master, threads) stays in `crate::pty`.
4. **`reap`'s privacy is a module boundary.** `child::reap` is private outside tests; under `cfg(test)` it
   is `pub(crate)`, so unit tests (exempt from the ban) keep reaching the pid functions and the trace.
5. **`ChildHandle::id()`** returns the pid as `u32` for logs and for telling children apart. It cannot be
   used to signal or reap: the calls that would are banned outside `child/`.
6. **The ending operations take the handle** (`end`, `wait_or_end`, `end_group`, `end_in_background`,
   `kill_and_wait`), and `wait` marks the handle reaped once it returns a status, so a reaped child is never
   signalled through its handle. `end_server` marks it handed to the reaper. A PTY reader looks at the exit
   through a look-only `ExitWatch`.
7. **The agent until 1e.** `ChildHandle::kill_and_wait` keeps the agent's teardown as it was (SIGKILL, then
   an unbounded wait), now to its own group. The SIGTERM-first, bounded end is 1e (#2474).
8. **1d, contention.** Only `hang_up_all` skips on a failed `try_lock`, as `LIVE` did. Suspend
   (`stop_all`, `continue_all`) waits for the lock: a skipped `SIGTSTP` or `SIGCONT` would break #988, and
   every holder keeps the lock for a bounded time.
9. **1d, ordering.** `reap::try_reap` is the one place a child is reaped. It peeks the child (`waitid` with
   `WNOWAIT`) and, once it has exited, calls `groups::leave` under the registry's lock before its
   `waitpid`. The reaper's server job no longer unregisters by hand. A server SIGKILLed by its end stays a
   member until that reap; a pass that meets it is harmless, as `reap::signal` peeks the leader first and
   skips one that is no longer held. A pass signals only through `reap::signal_member`, which takes the
   registry's guard and signals only a listed pid; `reap::signal` is private to `reap`, so neither a pass
   that let the lock go nor a pid reused by another of our children can be signalled by the registry
   (type and visibility). Only contrived misuse stays: `reap::end` or `end_group` called from inside
   `child/` with a hand-built escalation, which rests on review.
10. **The `PATH` probe's bound.** `clipboard::has` waits `PROBE_TIMEOUT` (2 s), then ends the probe by
   `TOOL_END` (`SIGTERM`, 100 ms, `SIGKILL`, a reap within `KILL_GRACE`, 2 s): about 4.1 s at worst.

### #2474: slice 1e, as built (2026-12-21)

Normative where it differs from § Slices and R3.

1. **1e, the agent's end.** `ChildHandle::kill_and_wait` (Unix) and `reap::kill_and_wait` are gone.
   `ChildHandle::end_agent(exit_grace)` waits for the agent's own exit (the client has sent `shutdown` and
   closed its stdin: 1 s while the connection is live, none once it broke), then runs `child::TRANSPORT`:
   `SIGTERM` to its group, `SIGKILL` 1 s later, a reap within `KILL_GRACE` (2 s), else it is given up on.
   Whenever the leader is seen exited (by itself or on a signal), what is left of its group is SIGKILLed
   while its zombie still holds the group id, and only then is it reaped (`reap::wait_or_end_group`): no
   member outlives the leader's end, the rule `reap::end_group` keeps for a cancelled shell command (review
   round 1; before, an agent that exited by itself left its group unsignalled). Off Unix it is
   `wait_or_kill`.
2. **1e, stdio by class.** `Spec` applies it at spawn: a stdin or stdout the caller leaves unset is null
   (std would inherit the editor's terminal), and stderr is the class's: null for `Shell`, `Helper` and the
   workspace class, a pipe for `Transport`. What a caller may name is typed: `child::Io` (null, or a pipe
   to the editor), `child::Source` for stdin and `child::Sink` for stdout and stderr (that, or a pipe end or
   file it owns), sealed, so `Stdio::inherit`, std's default and a `Stdio` made from the editor's own
   streams cannot be named; a deliberately duplicated terminal fd (a dup of fd 0-2, `/dev/tty`) is not
   prevented by type (#2597). The `:!` runner gives its output pipe.
3. **1e, the agent's stderr is drained, not inherited.** § Whole-project check kept it inherited in
   headless mode. Since 1c the agent leads its own process group, so ssh writing to the terminal is a
   background group's write, which `stty tostop` stops with `SIGTTOU` (probed: a child of a PTY session
   in its own group stopped with signal 22 on its first write). The client copies the pipe to the
   editor's stderr on a thread (`remote::client::drain_stderr`, listed in `no_unregistered_threads.rs`),
   and its drop waits for the copy, bounded, so ssh's error is printed before `ruse ssh`'s verdict. Under
   a TUI the copy would go to the log, as the check says. A headless CTRL-C ends `ruse ssh` alone, not
   ssh (not in the terminal's foreground group), and no drop runs; ssh is left to its pipes closing.
4. **1e, `end_all`: not built.** RFC-0050 (#2528) already moved the language servers' end into
   `child::reap::end_server`, a reaper-thread job per server that shares each grace across servers stopped
   together; that is the one owner this item asked for, so no `child::end_all` was added.

### #2477: slice 1f, as built (2026-12-21)

1. **The token.** `trust::Trusted` has a private field, is neither `Clone` nor `Copy`, and is built
   only by `Trusted::at_startup` (the startup decision: `RUSE_TRUSTED_WORKSPACES`,
   `workspace.trusted_roots`) and `Trusted::by_command` (`:trust`). Both constructors are banned by clippy
   (`disallowed-methods`) outside their one site each (`load_startup`, `grant_trust`), with a canary per
   path in `trust.rs`. `Spec::spawn_workspace` takes `&Trusted`, and the coordinator holds
   `Option<Trusted>`, so `:untrust` drops the only one. The workspace children are the language servers
   only: the programs a config names for the other children (`editor.shell*`, `formatprg`, `equalprg`) are
   `security_locked` keys a workspace layer never sets (`spec/config-schema.yaml`).

### #2503 and #2588: slice 8 (INV-WIDTH) and INV-TXN's replace hole, as built (2026-12-22)

Landed in one PR (one commit per issue). Normative where it differs from § Slices, R3 and the #2501 amendment.

1. **INV-WIDTH, the gate.** The width table has one entry: `crates/core/src/cells.rs`, whose `char_cells`
   and `zero_width` are the only functions that ask `unicode-width`. `clippy.toml` bans
   `unicode_width::UnicodeWidthChar::{width, width_cjk}` and `unicode_width::UnicodeWidthStr::{width,
   width_cjk}`, each with a canary in `crates/core/src/cells/canary.rs`; every crate of the workspace reads
   that `clippy.toml`, so the ban covers the frontends too (rung C). `apps/tui` no longer depends on
   `unicode-width`, so a call there does not compile until the dependency is added back (DEP-UNICODE-WIDTH's
   `allowed_layers: [core]` records the rule; `tools/rusekit` checks only that the crate names exist). A
   char or byte count used as a width is outside any gate; the registry entry stays `PARTLY` for it.
2. **INV-WIDTH, the sites.** `pos.rs::byte_to_cell` was removed by #2496. The TUI's direct sites were routed:
   the terminal grid's glyph width (`term_grid.rs` `print`, `remap`, REP), the painter's lone-mark test
   (`ui/render.rs`), the one-cell checks of `'fillchars'`, `'listchars'` and `'showbreak'`
   (`input/display_opts.rs`), and the conformance test's wide-cell check. Two duplicates of `str_cells`
   (`ui/message.rs` `cells`, `ui/line_layout.rs` `str_width`) now call it. Review found two more, measured
   by bytes or chars: the `:set` listing (`input/set_cmd/show.rs`; nvim keeps `showbreak=↪↪↪` in a 20-cell
   column) and the palette's columns (`ui/palette.rs`); both measure with `str_cells` now. The grid's
   join test skips UAX #29 for two chars of a plain run and runs it on a stack buffer otherwise, which keeps
   non-ASCII output within about 10% of the per-char width it replaced (`benches/term_scroll.rs`
   `text_*`).
3. **INV-WIDTH, what changed for the user** (each against nvim v0.13.0, probed 2026-12-22):
   - the terminal grid places grapheme clusters as nvim's vterm does (`utf_iscomposing`,
     `utf_ClusterInfo_len`): `🏳` and a lone `🇰` are two columns (unicode-width said one, and the screen,
     which paints with the core's model, then blanked the glyph), `🇰🇷` and `👨‍👩` are one glyph, `❤️` widens its
     glyph to two columns;
   - `'fillchars'` and `'listchars'` take a lone combining mark and refuse `🏳` and `🇰` (E1512), and
     `'showbreak'` is checked by cluster: a `<Tab>` and `❤️` are refused (E595), `1️⃣` and `>` with U+0301
     taken (two screen-oracle fixtures, `tools/parity/fixtures/screen/i2503.jsonl`).
4. **INV-TXN, the replace hole (#2588).** `Workspace::document_mut`, `Workspace::focused_doc_mut` and the new
   `EditorState::doc_mut` lend a `DocumentMut` (`crates/core/src/document/guard.rs`): `Deref<Target =
   Document>`, no `DerefMut`, and forwarders for the mutators that change no text. `EditorState`'s `doc`
   field is private (`EditorState::doc` reads it). An assignment, `mem::swap` or `mem::replace` through any
   of them, and `EditorState::new(..).doc`, no longer compile (compile_fail doctests). The guard's way back to
   `&mut Document`, for tests that drive a document directly, is `DocumentMut::unguarded`, added to the
   existing INV-TXN `disallowed-methods` list with a canary: one ban, not a second mechanism.

### #2502: slice 7, INV-CMD-PATH as built (2026-12-22)

1. **The one path.** `app/session/commands.rs` is the command path. `Session::dispatch_resolved(cmd, via)`
   runs the ten steps in one coded order: closed folds, the 'foldopen' decision, 'formatprg'/'equalprg',
   'indentkeys' (before, and the indenter), the tree rewrite, hlsearch, the special registers, the run
   (with its report or not), the re-indent, the fold opening. `Via` names which steps a path takes:
   `Typed` (a typed key, the palette) all; `Repeat { first }` (`.` and a counted Insert's repeats) the folds
   and registers for its first command only, then the indent steps and the report, replacing the copy
   `repeat_fed` kept, and the fold opening nvim does for a key whoever typed it (a shift's, `op_shift`;
   entering Insert, `edit()`) but not 'foldopen'; `Plain` (an Insert chord, a paste, an Emacs View key) the
   special registers only and no report. The `g-`/`g+` steps of `:earlier`/`:later` take none of the
   steps (a private `Steps::NONE`, no `Via`, so no input can run a command with none), and
   `Session::time_travel` applies 'foldopen' once at its end for a typed line (`u_undo_end`); it takes a
   `TimeTravel` whose fields are private to `ex_line.rs`, so only the Ex line reaches it. It reads the live document, not the frame's snapshot, so a command after another in the same
   key sees its edit. `dispatch_repeat` runs a counted repeat; `sync_registers` refreshes the slots.
2. **The session's own steps.** A mode change or a placement is not an editing command:
   `Editing::step(Step)` runs it, and `Step` (`Normal`, `Insert`, the Visual and Select kinds, `Terminal`,
   `Register(None)`, `Lines(n, down)`, `ToByte(n)`, …) admits no command that changes the text. (An
   `Undo` step was dropped in review round 1: an intercept could undo through it past the path.) The 48
   `ed.run` sites listed at `b1cd2fc6` are either the path (`Via`) or a `Step`.
3. **The gate, rung C.** `Editing::run` and `run_reported` are private to `commands.rs` (the compiler);
   clippy bans `dispatch::run_cmd`, `run_cmd_reported`, `run_repeat`, `Workspace::apply` and the core's
   `apply_command` (`clippy.toml`), with `#[expect(reason = "INV-CMD-PATH: …")]` on the path's own
   functions in `commands.rs` and `dispatch.rs`, on the core's own callers of `apply_command`
   (`Workspace::apply`, a trace replay, `:join`, `:>`), and one canary per banned path
   (`app/dispatch/canary.rs`). The tests and benches that drive a bare `EditorState` or walk the core's
   undo with `Workspace::apply` take a file-level allow. The planted
   `ws.apply` and `run_cmd` calls fail clippy; a planted `ed.run` fails to compile.
4. **Ex lines.** An Ex edit is not a `Command` (RFC-0020, `run_ex`); the end of every `:` line refreshes
   the special registers (`run_ex_line`), so a `:s`, `:g`, `:v`, `:sort /pat/` or `:/pat/` range leaves
   its pattern in `"/` (nvim 0.13.0, `tools/parity/fixtures/nvim/i2271.jsonl`; #2271). A `:trace save` line
   is in its own trace only by that refresh (`":`), which comes after the save.
5. **Found by routing.** `H`/`M`/`L` under an operator, `zp`/`zP` and `zy` ran without the report and the
   folds step: `5GdL` now reports `6 fewer lines`, `y2jzp` `3 more lines` and `Vjjzy` `3 lines yanked`, as
   nvim does (`report_messages.rs`). `.` on a closed fold opens it after a shift or an insert, as nvim
   does and ruse did not; a typed `:earlier`/`:later` opens it under 'foldopen' `undo`; and the fold
   opened is the one the cursor is in after the edit, the folds carried through it first (`o` just above
   a closed fold leaves it closed). An undo or redo that changes nothing (`u`, `C-r`, `g+`,
   `:later`) opens no fold; `g-` and `:earlier` open it even at the oldest state; `U` opens none. nvim 0.13.0,
   `tools/parity/fixtures/nvim/i2502.jsonl`.

### #2479: slice 5a, the key decisions as built (2026-12-22)

1. **The decision.** `app/session/intercepts.rs` holds `Decision` (`Pass`, or `Own(Vec<Act>)`) and `Act`:
   `Run(cmd, via)` through the command path, `Resolve(cmd)` for the palette's command (the session's own
   answers, a search, then the path, as a typed key's command), and `Scroll(key)` for `i_<PageDown>`, whose
   undo break runs before its scroll. `Session::intercept` offers the key to the owners in the order
   `route_key` had (Emacs View mode, the popup, the prompts, the picker, the snippet `<Tab>`, a terminal
   buffer, `zf`, `z`, `C-w`, the Normal chords, the Insert chords, `H`/`M`/`L`), and `route_key` runs an
   `Own` in `finish_owned` or feeds a `Pass` to the engine. The popup, prompts, picker and terminal moved
   from `keys.rs` to `intercepts/overlays.rs` and `intercepts/terminal.rs`, and `normal_keys.rs` (with
   `normal_chord.rs` and `z_fold.rs`) to `intercepts/`. Emacs View mode moved from `route` into the chain,
   after the macro layer, which takes no Emacs key.
2. **The one wait check.** `InputEngine::waits_for_argument` is the one definition of "the engine waits for
   this key": `Pending::Argument` (which holds the command line, an Emacs prefix key and `ESC` meta), an
   Emacs `C-u` argument, or an Insert prefix that reads the next key (`CTRL-V`, `CTRL-K`, `CTRL-R`,
   `CTRL-G`); the `CTRL-X` submode is not one, as its next key is the omni key. `key_ctx` reads it once
   (`KeyCtx::waits`); the boundary owners do not get a key it waits for. It replaces
   `InputEngine::emacs_idle`. Fixed by it: a completion menu that opens while the engine waits (a reply
   landing after `CTRL-V` or `C-u`) took the key, so `CTRL-V CTRL-N` cycled the menu and left `CTRL-V`
   pending, and `C-u C-n` cycled it and left the argument for the next command.
3. **Steps inside an owner.** An owner may still call `Editing::step` (a mode change or placement, not a
   command): the terminal escape before it fills the terminal's lines, `{count}zz`, Visual `zf`'s
   `<Esc>`, `CTRL-Z` from Visual before `:stop`. A held completion accept is finished before any owner,
   waiting engine or not (`finish_held_accept_on_key`).
4. **Not moved.** The owners keep their family checks (`KeyCtx::chord`, `cancels_op`, `Pending::Bracket`
   for `[z`, `Pending::Base` for a terminal's `i`), which say which keys a family takes at a boundary; the
   wait check says only that no boundary owner takes an argument. The snippet module stays where it is,
   with its `<Tab>` owner returning a bool the chain wraps.

### #2480: slice 5b, the INV-KEY-ROUTE gate and paste, as built (2026-12-22)

1. **The scan.** The `key-intercepts` → `command-path` edge of `forbidden_module_edges` scans
   `intercepts.rs`, `intercepts/**`, `emacs_files/view_mode.rs` and `snippet_keys.rs` (its `<Tab>` owner)
   for `.run(`, `.run_reported(`, `dispatch_resolved(`, `dispatch_repeat(`, `run_resolved_cmd(`,
   `finish_owned(` and `feed_engine(`; `TestForbiddenEdgesPlanted` plants one line per pattern. A planted
   `ed.run` in `z_fold.rs` fails `ruse arch deps`. `Editing::step`, `run_ex` (an Ex edit) and the engine's
   own `feed` stay allowed: they run no `Command`.
2. **The finishing point.** `finish_owned` moved from `intercepts.rs` to `route.rs`, beside `route_key`, so
   the scanned module holds no call of the path. The steps `route` ran after `route_key` (the snippet
   mirrors, Emacs's read-only message, a window key's Ex command, the terminal buffer's mode) are one
   function, `after_input`.
3. **Paste.** `on_paste` turns the engine's paste `Feed` into acts (`Act::Repeat` added for a counted
   Insert) and runs them through `finish_owned`, then `after_input`. Fixed by it: Emacs refused a paste into
   a read-only buffer with Vim's E21 instead of `Buffer is read-only: #<buffer f.txt>`
   (`emacs_files.rs`). A paste into a terminal buffer, or with a picker or prompt open, still returns
   before the engine, as before.

### #2478: slice 4 (INV-CELL), as built (2026-12-22)

Normative where it differs from § Slices and R3.

1. **The choke point.** The terminal grid's cells live in a store, `apps/tui/src/term_grid/cells.rs`, whose
   storage (`Cells`, `GridCell`, `ScrollRow`) is private to that module; `GridCell` and `Row` are private
   types, and `GridCell` has no `Clone` or `Default`. Every
   cell write there goes through one of two primitives that keep the pair: `Cells::put`, the one put of a
   glyph, and a span blank that first cuts the pairs its edges split. The put takes a `Glyph`, whose width
   is measured from its text by the core's model (INV-WIDTH) inside the store, so no caller supplies a
   width. It blanks the partner of each half it overwrites, writes a wide glyph with its continuation, and
   refuses one at the last column of a screen wider than one column; a 1-column screen holds it alone.
   Erase, ICH and DCH are store operations on the span blank. Scrolls (rotating row handles), the alternate
   screen's switch and restore (whole screens), RIS (a fresh screen) and the scrollback's departing rows
   (a prefix that ends at or after a continuation) move whole rows or screens; resize is the store's
   `remap`, which blanks a glyph it cuts; DECALN puts `E` cell by cell. HT and the other tab controls write
   no cell. The joins own their width too, as the inventory asked: a combining mark or VS16 writes the
   joined glyph through the put.
2. **The gate.** The rule is that no `&mut` to the storage is reachable from outside the store's module.
   The compiler holds most of it (visibility, R3's table): a write outside the store fails to compile
   (planted in `term_grid.rs`: `self.cells.rows = alt.cells.rows`, E0616; an in-place `text.push`, E0616; a
   `GridCell { … }` literal, E0451 and, since the type became private, E0603), and since the cell types are private, a handout that names them does
   too (an `IndexMut` with `Output = Row`, E0446; a `pub(super) fn` returning `&mut Vec<Row>`,
   `private_interfaces`). What it cannot see is a handout of a public type that reaches the storage (an
   `IndexMut` with `Output = String` into a cell's text compiles) or a field made `pub`. Round 1 of review
   found the first scan read only return types and a literal `&mut` (an `IndexMut` plant compiled a
   pair-breaking write with the gate green), so the cell types became private and the scan a denylist of
   handout forms. Round 2 found that a denylist cannot be complete: a type alias of `&'a mut String`, a
   `-> impl fmt::Write + '_`, a wrapper struct holding a `&mut String`, `Cell`/`RefCell`, `impl fmt::Write
   for Cells`, `include!` and a macro defined outside all wrote a cell from `print` with it green. So
   `apps/tui/tests/term_grid_cell_store.rs` holds `cells.rs` by an allowlist: its non-private declarations
   are exactly a pinned API (`STORE_API`, token for token), whose mutating operations (`put`, `erase`,
   `blank_row`, `scroll_up`, `scroll_down`, `insert_blanks`, `delete_cells`, `take_departing`) each return
   an owned value and are each driven by `every_store_operation_keeps_the_pairs`; `remap` takes `&self` and
   returns a new store. It has no trait impl; derives are `Debug`, and `Clone`/`Copy` only on `Glyph`,
   `GlyphText` and `RowView`; no interior mutability, `static`, `mod`, `#[path]`, `macro_rules!` or macro
   but `assert!`/`debug_assert!`/`matches!`; no `&mut`, `*mut` or `…Mut` type in any struct, enum, union or
   type alias. `term_grid` is `#![forbid(unsafe_code)]`, so no cast turns a read handout into a write. Each
   form has a plant, and each of the reviewer's plants fails to compile or fails the gate. Round 3 found
   three holes of the same class. The painter's grid (`screen.rs`), C by visibility, was held only by the
   round-1 denylist (a `pub type` alias of `&mut Content`, `impl fmt::Write for Screen` and a `&mut Cell`
   wrapper compiled with it green), so its cells and put moved into `screen/cells.rs` under the same
   allowlist and a pair property of its own, and `screen` forbids `unsafe`. A store body could pass a cell's
   `&mut` text to a parent fn (`super::hook`), so each store's `use` items are pinned and no other path
   leaves the file (`super`, `crate`, `ruse_core`, `ruse_tui`), and the painter's value types (`Cell`,
   `Content`, `CellStyle`) have only their pinned impls in the crate. The "driven by `apply`" check matched
   a name in a comment, so `apply` is read with comments and literals blanked and a call counts only as the
   tokens `cells.name(`. Round 4 reopened the outbound call by path forms the first-segment rule missed
   (`self::super::hook`, a leading `::ruse_core::`, `extern crate ruse_core as rc`), and found a pinned
   import's name reusable in another namespace (`trait cluster_width` with a blanket impl, `fn CellStyle`)
   and the value types' fields unpinned. So `super`, `crate`, `extern`, `ruse_core` and `ruse_tui` may not
   appear in a store's code outside its pinned `use` items and `pub(crate)`/`pub(super)`, a leading `::` path
   roots only at `std`, `core` or `alloc` (so no path form written from within the store file leaves it), each imported name has only its own definitions in the workspace,
   and `Cell`, `Content` and `CellStyle` keep pinned definitions. The gate refuses a store that hands out
   mutation or reaches outward; the pair properties are the behavioural backstop. Known limits: the bodies of
   the imported fns (each gets no cell to write); a std trait the crate implements for a std type a store
   holds with a crate-local parameter; and an edit outside the store that shadows an allowed macro, aliases a
   crate (`extern crate … as`), generates items by macro, or adds a `#[path]` file outside `src`. It is
   reviewed in that file, the pair properties catch the write, and #2621 tracks closing the cheap ones.
3. **The defect it closed (#2609).** A join pushed the mark onto the cell's text in place and decided from
   the width `last_glyph` remembered whether the glyph grew. Leaving the alternate screen kept
   `last_glyph`'s `(0, 0, 2)` from a wide glyph written there, over the main screen's one-column `❤`, so a
   VS16 made `❤️` (two columns) without its continuation. Neither the restore nor VS16 at the last column
   alone: the width the write used did not come from the text. The put now measures it, and `last_glyph`
   keeps only the position; the join reads the glyph's width from the cells.
4. **Evidence.** `every_store_operation_keeps_the_pairs` (`cells.rs`) drives every store operation at
   random sizes; `hostile_output_never_panics` checks both screens (the stashed main screen too). Both ran
   20,480 cases (`RUSE_PROPTEST_SCALE=40`).

## D-record draft

See D-091 in `spec/DECISIONS.md` (decided; amended 2026-12-17).
