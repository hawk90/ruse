---
doc: rfc
project: ruse
title: "RFC-0049: Enforce reference invariants at one choke point each"
summary: >
  A study of all 312 fix commits since 2026-11-01 found that 108 (35%) come from architectural invariants
  that are written in docs but enforced nowhere in code, so each call site must remember the rule. This RFC
  inventories every INV-* and the seven recurring rules the study names, each checked against the code at
  78a8a2d5. It sets an enforcement ladder (type, then one entry plus a gate proving it is the only path, then
  a debug assertion, then a test) and defines what the ENFORCED and PARTLY ENFORCED markers mean. It picks
  the gate per invariant from measured options, and explains why a correctness gate is not the size or
  ratchet gate that D-076 and RFC-0047 R8 forbid. It orders the work into slices (child spawn, repaint,
  stamped LSP replies, the lost wake, key routing first), and adds a process rule for fixes whose root cause
  is an unenforced invariant. Records D-091 (open).
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../invariants/reference-invariants.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/architecture.yaml
  - ../../contributing/ai-assisted-development.md
  - ../accepted/RFC-0036-size-as-guidance.md
  - ../accepted/RFC-0047-milestone-hygiene-pass.md
  - ../accepted/RFC-0035-child-process-environment.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0039-query-layer-and-snapshots.md
---

# RFC-0049: Enforce reference invariants at one choke point each

- **Status:** proposed
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-15
- **Decision link:** [D-091](../../../spec/DECISIONS.md) (open)
- **Issues:** #2463 (this RFC, v0.2.16). The implementation issues are listed in [Slices](#slices). They are
  filed after acceptance, not before. The process rule builds on #2462 (`docs/2462-fix-the-rule`), which
  adds the study report and the working rules to `docs/contributing/ai-assisted-development.md`.

## Summary

[reference-invariants.md](../../invariants/reference-invariants.md) holds 30 language-independent rules.
Most are enforced, if at all, by each caller remembering them. The root-cause study
(`docs/reviews/2026-12-15-fix-root-causes.md`, added by #2462) traces 108 of 312 fixes since
2026-11-01 to such rules. About 70 of them form clusters in which a rule was patched one consumer at a time.

This RFC decides five things:

1. **An inventory.** For each `INV-*`, and for each recurring rule the study names that has no `INV-*` yet,
   it records how the rule is enforced today, the fixes it explains, and where its choke point should live.
   Every row was checked against `origin/main` at `78a8a2d5`. The study's own claims were not trusted.
2. **An enforcement ladder.** In order of preference:
   - (T) a type that makes the wrong state unrepresentable;
   - (C) a single entry plus a gate that proves it is the only path;
   - (A) a debug assertion;
   - (X) a test.

   An invariant counts as enforced, with no marker in the registry, only at rung T or C, and only with a
   test that plants a violation.
3. **The gate, chosen per invariant** from measured mechanisms: the compiler (type or visibility), clippy
   `disallowed-methods`, a declarative source scan in `spec/architecture.yaml`, or a Rust scan test. An
   invariant gate checks a yes/no correctness rule at each site. It is not a count, which is why it does not
   conflict with D-076 or RFC-0047 R8 ([R4](#r4-why-an-invariant-gate-is-not-a-d-076-gate)).
4. **The order.** Five slices for v0.2.16, ranked by fixes explained, cost and risk:
   - one `spawn(ChildClass)`;
   - a repaint request the event loop cannot drop;
   - a `Stamped` reply whose payload is reachable only through the freshness check;
   - closing #2288's lost wake;
   - key routing through one finishing point.
5. **A process rule.** When a fix's root cause is an unenforced invariant, the fix PR either enforces the
   invariant or files the enforcement issue in the same milestone, and the reviewer brief asks which.

## Premise: why the current approach exists

- **Invariants were written first, as a design registry, on purpose.** The registry says "code is only a
  proof of them" and calls itself language-independent. D-022 made it the single place where `INV-*` IDs are
  minted (`spec validate`). Writing the rule down before the code existed was the point; how each rule would
  be enforced was left to the PR that implemented it.
- **Markers came later, and in prose** (#891). `NOT YET ENFORCED` and `PARTLY ENFORCED` say how far the code
  is from a rule. No tool reads them. The v0.2.14 review rated RA-ARCH-037 ("Invariant enforcement level")
  `partial`: "The markers are still prose; `gov context_digest` checks ids, not markers"
  ([2026-12-13-v0.2.14.md](../../reviews/2026-12-13-v0.2.14.md), RA-ARCH-037).
- **Gates exist, but only where a decision asked for one.** They were added one at a time and use four
  different mechanisms:
  - clippy for the stability table, under D-041's "one rule, one mechanism, the most accurate one":
    `clippy.toml`, and the crate-root `#![deny(clippy::unwrap_used, …, clippy::disallowed_methods)]` in
    `apps/tui/src/lib.rs` and `crates/core/src/lib.rs`;
  - `tools/rusekit/gov/rust_discipline.py` for what clippy cannot see;
  - `spec/architecture.yaml`'s `forbidden_module_edges` and `txn_only_mutation` (#983), run by
    `ruse arch deps`;
  - three Rust scan tests: `apps/tui/tests/no_unregistered_threads.rs` (INV-SCHED-1, #2204),
    `apps/tui/tests/lsp_raw_boundary.rs` (F-014) and `crates/core/tests/no_usize_coords.rs` (INV-POS-TYPED).

  No rule says when an invariant must get one.
- **Gates were then constrained.** D-076 retired the size ratchet because a ceiling near the floor stopped
  unrelated PRs. RFC-0047 R8 made the hygiene audit report-only, and requires any new gate to have "its own
  `D-*` that answers D-076". This RFC is that `D-*` for invariant gates.

## Motivation / Problem

The study's findings that this RFC acts on are listed below. Each was re-checked against `recs2.json`, the
study's per-fix data, and against the code.

- **108 of 312 fixes (35%) are class (b), "missing architectural invariant".** Every (b) fix carries one tag,
  and the [inventory](#inventory) maps each tag to one rule. Grouped by rule:

  | Rule | (b) fixes |
  | --- | --- |
  | child processes | 15 |
  | bounds | 15 |
  | trust | 9 |
  | LSP staleness | 8 |
  | bytes | 8 |
  | data loss | 7 |
  | per-window state | 6 |
  | key routing | 10 |
  | final newline | 6 |
  | cell width | 7 |
  | anchors | 4 |
  | display rows | 3 |
  | duplicates | 3 |
  | wake | 2 |
  | terminal I/O | 2 |
  | cache | 1 |
  | undo | 1 |
  | commit path | 1 |
  | **Total** | **108** |
- **The rule existed on paper while the code broke it.**
  - #1045: Ex edits bypassed the commit path.
  - #1124: anchors existed but had no production callers.
  - #1927: only `Completion` and `Resolve` carried a revision. Eight staleness fixes followed: #2011, #2014,
    #2028, #2324, #2330, #2360, #2431, #2444.
  - #2288 (open): D-079's "no wake is lost" is violated.
  - #2446 (open): a code-action picker paints about 4 s late.
- **Rules were patched one consumer at a time.** Child processes, 21 fixes: #1823 fixed the PTY child's
  signals, and the same day #1864 was titled "every child starts with default signals, not only the PTY".
  Close-on-exec took three tries (#1999, #2008, #2182).
- **A correction to the study.** The study says 13 of the 30 invariants carry a marker. The registry has 12:
  5 `PARTLY` (HANDLE, BUFFER-KIND, PRIORITY, ERR-CLASS, SCHED-1), 6 `NOT YET` (PLUGIN-NO-CORE,
  PLUGIN-ISOLATED, PROTOCOL-VERSIONED, STATUS, PROMOTION, RENDER-IR) and 1 `DEFERRED` (REMOTE-FIRST). The
  inventory below finds six more whose code does not hold the rule as written. They carry no marker today:
  INV-TEXT-TERMINATED, INV-ASYNC-ORDER, INV-UNDO, INV-ORIGIN, INV-PROFILE-ISOLATION and INV-TRUST-1.

## Decision criteria (fixed before the options)

1. **Fixes explained.** The mechanism must stop the bug classes the study counts, not only the next
   reproducer.
2. **Proof of the only path.** "Enforced" means a machine check fails when a new path around the choke point
   appears. A reviewer remembering the rule is not enough.
3. **No collateral blocking (D-076).** A gate must fail only a PR that adds a path around its rule. It must
   never fail a PR because an unrelated count moved.
4. **One rule, one mechanism (D-041).** Each rule gets the most accurate mechanism available, and two tools
   do not check the same rule.
5. **Cheap to run.** No new CI job, and no step that adds minutes. Cost is measured, not guessed.
6. **Reversible per invariant.** Each gate can be removed alone, by deleting its entry, its test and its
   marker change.
7. **Merge-gate paths stay with the maintainer** (AGENTS.md, #1922). Preference goes to mechanisms that do
   not need `.github/**`, `tools/ruse.py` or `tools/rusekit/change/**` edits per invariant.

## Options

| Option | What happens | Against the criteria |
| --- | --- | --- |
| A. Change nothing | The registry stays prose. Audits and the oracle keep finding the next site. | Fails 1 and 2. The study's 108 (b) fixes came after the rules were written. Its fix-on-fix chains (#1823 → #1864; #1999 → #2008 → #2182) show that review alone missed the other sites. |
| B. Process only (#2462's working rules, no gates) | Agents search for other sites and file enforcement work; reviewers check. | Meets 3-7. Fails 2: still remembered by hand. Needed anyway, as the companion of C. |
| C. **One choke point per invariant, with a gate chosen per invariant (proposed)** | The ladder (R1) and markers (R2), a gate per rule (R3), slices in rank order (R6), and the process rule (R7). | Meets 1-7, provided each gate keeps to R4's conditions. |
| D. One generic "invariant linter" with a ratchet bucket per invariant | `gov ratchet` counts violations per invariant and allows them only to fall. | Fails 3: a ratchet is D-076's gate. A count near its floor blocks unrelated PRs. |
| E. Runtime assertions only | `debug_assert!` at each pass boundary. | Fails 2: an assertion fires only on the paths a test drives, and release builds do not run it. It is useful as rung A beside a choke point, not instead of one. |
| F. One large enforcement refactor | Every invariant at once, in one milestone. | Fails 6, and is the "big-bang" anti-pattern of RFC-0047. The slices of C are independent. |

## Recommendation

Adopt **C together with B**: B is #2462 plus [R7](#r7-process-rule).

## Guide-level explanation

**For a contributor fixing a bug.** Name the invariant the bug broke. Look it up in the inventory below or in
the registry. Then do one of the following:

- If it is at rung T or C, your fix belongs at the choke point. The gate already stops a new path around it.
- If it is lower, either raise it in this PR (a type, or one entry plus its gate entry) or file
  `fix(<scope>): enforce INV-… at <choke point>` in the same milestone.

The PR body says which.

**For a contributor adding a feature.** The gate tells you when you go around a rule. For example, a
`Command::new` outside `child/` fails `ruse arch deps` with a message that names `INV-CHILD` and the function
to call instead. The fix is to call that function. If the site really is a new sanctioned path, add an
`allow` entry with its reason, and the reviewer reads it.

**For a reviewer.** The brief asks two questions (R7):

- Which invariant does this change touch, and at which rung is it?
- Did the PR keep it, raise it, or file the work to raise it?

## Inventory

Rungs: **T** type · **C** one entry, proven the only path by a gate · **E** one entry, nothing proves it is the
only path · **A** runtime assertion · **X** test only · **N** none · **P** paper (nothing to enforce yet:
the subsystem does not exist).

"Fixes" counts the study's records (`recs2.json`) under the tags mapped to the row. The listed numbers are
the fix PRs; (b) means class "missing invariant". All file references are to `78a8a2d5`.

### Registered invariants (30)

| Invariant | Today | Evidence | Fixes | Choke point (target) and gate |
| --- | --- | --- | --- | --- |
| INV-DOC-VIEW | C | `forbidden_module_edges` document → view (`spec/architecture.yaml:26-36`, 9 files) | 6 (b): #2100 #2102 #2104 #2105 #2114 #2137. Per-window state kept per buffer, in the TUI, outside the scanned files | Holds for the core. The fixes were view state keyed by buffer in `apps/tui`; RFC-0037 moved folds to `ViewId`. No new gate; review |
| INV-NO-GLOBAL-STATE | N (holds by structure) | 38 process-level statics in 24 files (signals, log, reaper, temp names); none hold editor state | 0 | None proposed |
| INV-HANDLE | T, X (PARTLY, marked) | `DocumentId`/`ViewId(NonZeroU64)` private, `checked_add` (`document.rs:61-66`); `AnchorId` generation-checked (`anchor.rs:65-68`); generations use `wrapping_add` (`anchor.rs:257`) | 4, shared with INV-ANCHOR | Keep. `WindowId` with #2079 |
| INV-POS-TYPED | C | `crates/core/tests/no_usize_coords.rs`: `pub` fns and fields in core, empty allowlist, planted-violation test (`:282`) | 0 | Keep |
| INV-ANCHOR | T, X | Private `AnchorId`; `AnchorStore::assert_invariants` (`anchor.rs:477`) called only from tests | 4 (b): #1124 #1153 #1169 #2198 | Keep. Later: call the store check at A in debug builds |
| INV-TEXT-TERMINATED | X, conditional | `keep_final_newline` rewrites a transaction (`document.rs:646-681`), but the flag is off by default (`:202`) and turned on only around Vim (caret-on-char) commands (`editor/mod.rs:407-409`); no assertion; property test `properties.rs:190-210` | 8: #1084 #1297 #1344 #1345 #1365 #1369 #1563 #1572 (6 b) | `Document::apply` asserts the rule (A) for every transaction it governs. The scope needs a decision first ([Q2](#open-questions)) |
| INV-TXN | C, with gaps | Private `text` (`document.rs:99`); `StaleBaseRevision` typed error (`:513`); `debug_assert!` that the revision grows (`:577`); `txn_only_mutation` scan (`architecture.yaml:56-60`) | 1 (b): #1045 | `EditorState::apply_txn` (`editor/mod.rs:394`; Ex edits reach it through `apply_ex_edit`, `:419`, from 11 call sites). Widen the scan to `.undo(`, `.redo(`, `replacing(`, `reload_tracked(` and `reread_undoable(`, which it misses today; `Document::apply` stays `pub` only for tests |
| INV-UNDO | A (test-only callers), X | `UndoHistory::assert_invariants` (`undo.rs:862`) is called only from tests, fuzz targets and `headless.rs:509`; `debug_assert!` on the parent (`undo.rs:334`) | 6: #1116 (b), #1270 #1607 #1634 #1666 (parity), #2084 | Call the history check after each closed group in debug builds (A). Needs a measured cost first |
| INV-BUFFER-KIND | T (PARTLY, marked) | `BufferKind` field | 0 | Keep |
| INV-ORIGIN | T, with holes | `TransactionOrigin` and `Transaction` have no `Default` (`transaction.rs:8`, `:32`); `ChangeMeta.origin` is `None` for `Document::replacing` (`document.rs:175`); undo replay falls back to `UserInput` (`:1188`, `:1200`) | 0 | Make the origin required in `ChangeMeta` (T) |
| INV-CMD-SEMANTIC | T, C | `Command` enum; `forbidden_module_edges` input → frontend (`architecture.yaml:44-50`) | 0 | Keep |
| INV-PROFILE-ISOLATION | X | `LayerStack::conflicts` (`keymap.rs:298-324`) runs only in `#[cfg(test)] mod keymap_check`; the Vim grammar is not a table and is not covered (`keymap_check.rs:12-14`) | 0 (#1562 is class c) | Marker `PARTLY` (slice 0); no gate now |
| INV-PRIORITY | E, X (PARTLY, marked) | `LayerStack::push` errors on `DuplicateRank`/`DuplicateId` (`keymap.rs:250-268`) | 0 | Keep |
| INV-PLUGIN-NO-CORE | P (NOT YET) | No plugin host | 0 | Designed with F-016 |
| INV-PLUGIN-ISOLATED | P (NOT YET) | No plugin host | 0 | Designed with F-016 |
| INV-PROTOCOL-VERSIONED | P (NOT YET) | No plugin host | 0 | Designed with F-016 |
| INV-CAP-DEGRADE | N (not verified in depth) | `caps/` module; no test names the rule | 0 (#1769 is class c) | None now |
| INV-REMOTE-FIRST | DEFERRED (D-039) | | 0 | |
| INV-ERR-CLASS | C for its gated parts (PARTLY, marked) | clippy denies and `disallowed-methods` (`catch_unwind`); `gov rust_discipline` (`Result<_, String>`, `panic = "abort"`) | 0 | Keep |
| INV-FAIL-BOUNDED | N as one rule; per-site bounds | Lanes are bounded (INV-SCHED-1); each reader bounds itself | 17 (bounds, 15 b): #1052 #1061 #1122 #1756 #1759 #1795 #1820 #1865 #1918 #1953 #1993 #2015 #2019 #2021 #2024 #2173 #2310 | Bounded-read helpers, with clippy `disallowed-methods` on `std::io::Read::read_to_end`/`read_to_string` outside them. Not measured on the tree; a later slice |
| INV-STATUS | P (NOT YET) | No health registry (D-040) | 0 | |
| INV-ASYNC-ORDER | E | All requests stamp in `send`/`send_at` (`requests.rs:187-236`); each kind's `Lag` is an exhaustive match (`requests.rs:47-59`, T for the declaration). But each handler calls `admit` itself; `Stamped`'s fields are `pub` (`stamped.rs:27-31`); a code action with no origin skips the check (`ex_requests.rs:157`); `publishDiagnostics` ignores the publish's `version` (`lsp/protocol.rs:436`) and is stamped when it arrives (`diagnostics.rs:273`) | 8 (b): #2011 #2014 #2028 #2324 #2330 #2360 #2431 #2444 | `Stamped` fields private to core; the payload reachable only through `Stamped::admit(&ws, Lag) -> Option<T>` (T, by visibility across the crate boundary). Diagnostics stamped by the version they answer |
| INV-CONTRACT-FIRST | N (review) | `gov contracts` checks contract integrity, not this rule | 0 | None |
| INV-ADDITIVE | N (review) | | 0 | None |
| INV-PROMOTION | P (NOT YET) | | 0 | |
| INV-RENDER-IR | P (NOT YET) | | 0 | |
| INV-RENDER-PROFILE | N (not verified in depth) | | 0 | None now |
| INV-QUERY-SNAPSHOT | X | Two test files name it | 1 (b): #2139 | None now |
| INV-SCHED-1 | C for threads (PARTLY, marked) | `no_unregistered_threads.rs`: per-file site counts with reasons | 0 tagged; the wake rule is its own row | Keep |
| INV-TRUST-1 | E | `trust::is_trusted` and `trust::file_in_roots` are predicates that each consumer calls | 9 (b): #2022 #2030 #2031 #2321 (trust decision); #1195 #1995 #1996 #2003 #2004 (file-system hardening) | `ChildClass::Workspace` takes a `Trusted` token that only `trust.rs` can build (T), in the child slice |

### Recurring rules without an `INV-*` (proposed IDs; minted at acceptance)

| Rule (proposed ID) | Today | Evidence | Fixes | Choke point (target) and gate |
| --- | --- | --- | --- | --- |
| Child spawn and teardown: signals, session/group, close-on-exec, environment, stdio, SIGTERM then SIGKILL, bounded reap (`INV-CHILD`) | E for environment, N for the rest | Six production sites. Each calls the env builder (`child_env::apply`/`build`/`apply_workspace`), but the signal reset, session/group and teardown are per site. Gaps found: the clipboard `has()` probe (`clipboard.rs:479-490`) has no signal reset, no group and an unbounded `.status()`; the agent transport (`remote/transport.rs:21`, `:41`) has no own group and inherits stderr, and its `Drop` (`remote/client.rs:299-301`) sends SIGKILL at once and waits without a bound; LSP ends its servers by its own escalation (`lsp/process.rs:115`) beside `reap.rs`, whose header says it is "the one place"; close-on-exec is explicit only in the PTY (`pty.rs:467`). No gate | 21 (15 b): #1758 #1770 #1783 #1784 #1791 #1823 #1825 #1826 #1827 #1864 #1875 #1878 #1879 #1916 #1939 #1999 #2008 #2020 #2182 #2300 #2425 | `child::spawn(ChildClass, …) -> ChildHandle` applies the whole policy; `ChildHandle::end(&Escalation)` goes through `reap`. Gate: a `choke_points` scan (R3) |
| Repaint after a state change (`INV-REPAINT`) | N | No dirty flag or type: every loop pass paints (`event_loop.rs:224-241`). `post_render` (`frame.rs:645-689`) runs after the paint and applies LSP edit batches, the applyEdit status and the refs and code-action pickers; it returns a plain `bool`, only for #1018's held accept (`event_loop.rs:245-253`). Its other changes wait for the next key, wake or timer | 0 merged; #2446 open (about 4 s late) | `post_render` and every post-paint step return a `#[must_use]` `Repaint` value that the loop must match (T); a PTY test with a tight bound |
| LSP request staleness stamping | see INV-ASYNC-ORDER | | 8 | INV-ASYNC-ORDER row |
| Ex / commit mutation path | see INV-TXN | | 1 | INV-TXN row |
| The wake and readiness rule (`INV-WAKE`) | X for the flag protocol, N for tty readiness | `Waker::wake` / `Scheduler::sleep` (`sched.rs:141-163`, `:696-703`); the store-then-load race is tested 20 000 times (`sched/tests.rs:267`). tty readiness is not protected: #2288's self-SIGWINCH and the tty edge can arrive in one kqueue batch, and crossterm returns `Resize` without reading the tty. The PTY tests work around it with an Esc every 2 s (`pty_lsp_writes.rs:51`, `pty_lsp_faults.rs:66`). `sched.rs:16` still says "No wake is lost" (#2415 open) | 2 (b): #2055 #2227; #2288 open | A wake that cannot share crossterm's signal path, or a level-triggered tty check before every blocking wait (#2288 weighs them). Proof: a deterministic collision test (X); the structure is the choke point |
| UTF-8 tolerance of buffer bytes (`INV-BYTES`) | E | The text is `Arc<Vec<u8>>` (`document.rs:99`). Shared helpers exist (`cells::glyphs`, `cells.rs:372`; `motion::boundary::char_len_at`), but callers decode for themselves: non-test `from_utf8_lossy` has 62 sites (11 in core, 51 in tui), and `String::from_utf8(..).ok()` drops non-UTF-8 clipboard text (`core/clipboard.rs:70`) | 10 (8 b): #1242 #1248 #1249 #1266 #1268 #1579 #1647 #1828 #1956 #2126 | One byte-tolerant view of buffer text in core. A scan scoped to the consumers of buffer text (not every `from_utf8_lossy`, most of which decode other input). Later slice: cost L |
| Key routing through the engine (`INV-KEY-ROUTE`) | E | One chain: `on_key` → `route_key` (`session/route.rs:66`, `:304-338`), with `feed_engine` last; `:normal` uses it (`nested.rs:101`). Each intercept yields to a pending engine on its own, and the completion popup does not check at all (`completion.rs:421`). Intercepts run commands outside `feed` through `ed.run` (`normal_keys.rs:452-517`, `keys.rs:382`, `:427`, `view_mode.rs:47`, `normal_chord.rs:110`). Paste bypasses the key path (`route.rs:157`) | 12 (10 b): #1062 #1065 #1066 #1067 #1074 #1096 #1103 #1183 #1574 #1575 #1594 #1600 | Intercepts return a decision (`Pass` or `Own(commands)`) and one finishing function in `route_key` runs it; the pending-state check happens there once. Gate: a scan that forbids `.run(` in the intercept files |
| Also named by the study: wide-glyph cell integrity (`INV-CELL`) | C in `screen.rs` (private `cells`, all writes through `put_clean` → `unpair`, `:158`, `:201`); E/X in `term_grid.rs` (no single put; writes in `write_glyph`, `split_wide`, `cut_wide_at`, `screen_alignment`, `remap`; width from `UnicodeWidthChar` (`:874`), not core `cells`) | Property test `term_grid_conformance.rs:841-856` | 11 (7 b): #1749 #1763 #1806 #1824 #1861 #1871 #2061 #2072 #2083 #2122 #2124 | One private-cell `put` in `term_grid` with the core width model. Later slice |
| Also named by the study: display rows (`INV-ROWS`) | E | `trait Lines` (`viewport.rs:8`, `PaneLines`) is used by scroll, `zz`/`zt`/`zb` and topline. The window paint (`ui/render/window.rs:341-350`), caret placement (`caret.rs:28-45`) and screen motions (`screen_motion.rs:77`) still compute rows themselves | 9 (3 b): #2060 #2093 #2095 #2115 #2119 #2125 #2148 #2150 #2169 | `Lines` the only row source; `line_layout` visible only to it. Later slice |

**Not mapped to an invariant.** Some (b) fixes have no rule to attach to:

- data loss: 7 (#1038 #1039 #1041 #1042 #1044 #1051 #1054);
- duplicated logic: 3 (#1086 #2017 #2062);
- terminal I/O: 2 (#1768 #1836).

A candidate rule for data loss is "a modified buffer is never discarded without consent". It is not
proposed here: its seven fixes are all from one audit day (2026-11-02), and none came after.

## Reference-level explanation

### R1. The enforcement ladder

The ladder sets the order of preference. Higher rungs are better.

1. **T: a type.** The compiler rejects the wrong state. Examples:
   - private fields with one constructor;
   - an exhaustive match with no wildcard;
   - a `#[must_use]` value (an error under `-D warnings`);
   - a token type only the owning module can build.
2. **C: one entry plus a gate.** One function is the path, and a machine check fails CI when a second path
   appears (R3).
3. **A: a runtime assertion** at the pass boundary (`debug_assert!`). It checks only the paths that tests and
   debug runs drive.
4. **X: a test**, a property or PTY test of the rule's outcome.

T and C are choke points. A and X are evidence that the rule holds. They do not show that no path goes around
it.

### R2. What the markers mean

The registry's marker rules change as follows. The wording goes into the registry header in slice 0.

- **No marker (enforced):** the rule holds at rung T or C, and a test plants a violation and sees it rejected.
  That test is a compile-fail doctest for T, or a planted-violation case for C (as `no_usize_coords.rs:282`
  does). The registry entry names the choke point and the gate.
- **PARTLY ENFORCED:** some paths hold at T or C and others do not, or the rule holds only at A or X. The
  marker names the part that holds and the missing gate.
- **NOT YET ENFORCED:** the rule binds new code, but no mechanism holds it, or the subsystem does not exist.
  A `NOT YET` entry whose subsystem exists names its enforcement issue.

Under these rules, slice 0 marks INV-TEXT-TERMINATED, INV-ASYNC-ORDER, INV-UNDO, INV-ORIGIN,
INV-PROFILE-ISOLATION and INV-TRUST-1 as `PARTLY`, each with what holds and what does not. Two more are
recorded as not verified in depth: INV-CAP-DEGRADE and INV-RENDER-PROFILE.

### R3. The gate: measured options, chosen per invariant

**Measured on 2026-12-15**, with load average about 180 on 12 CPUs:

| Mechanism | What it catches | Tests | Cost | Path |
| --- | --- | --- | --- | --- |
| Type or visibility | Exact. The compiler, across a module or crate boundary | n/a | None | Ordinary code |
| clippy `disallowed-methods` / `-types` | Resolved paths. A probe crate (clippy 0.1.99) caught `use std::process::Command as C; C::new`, a function pointer `let f = Command::new`, and a call inside a local macro. A function-level `#[allow]` exempts exactly that function | No test exemption exists for these lints (clippy has `allow-*-in-tests` only for unwrap, expect, panic, dbg and print). `Command::new` occurs 52 times in 17 `src` files, most of them in test modules (6 production spawn sites), and 7 times in 5 integration-test files; each would need an `#[allow]` | No added CI time: it runs inside the required clippy job | `clippy.toml` (not a merge-gate path) |
| Declarative scan (`spec/architecture.yaml`, `tools/rusekit/arch/source_scan.py`) | Line regex with comments, strings and test code skipped. It misses an alias unless the import itself is forbidden, which a pattern on `std::process::…Command` does | Skipped by design | All of `ruse arch deps`: 6.4 s wall, 1.6 s CPU (523 files, 224k lines); `rg Command::new` over the same tree: 0.07 s | YAML (not a merge-gate path); the engine already exists |
| Rust scan test (`no_unregistered_threads.rs` pattern) | Same precision as the declarative scan, plus per-file site counts with reasons | Skipped by `source_scan::blank_tests` | A test binary to compile and link. Not measured here: no workspace builds at this load | `apps/tui/tests/` |
| Runtime assertion | Driven paths only | n/a | Debug builds only | Ordinary code |

The workspace-wide count of what clippy would flag was not measured: a cold workspace clippy at this load was
judged too costly. Slice 1 records the count.

**Rule for choosing.** Prefer the compiler. Use clippy when the forbidden item is an exact path that test code
does not use. Use the declarative scan when tests do use it, or when the rule is about where a name appears.
Keep a Rust scan test only where per-site counts with reasons are the point (threads).

**`choke_points` in `spec/architecture.yaml`** generalizes `txn_only_mutation`. Each entry has the fields
`invariant`, `paths`, `allow` (file, why), `forbid` (regexes) and `hint` (the function to call instead).
`txn_only_mutation` moves into it unchanged. One more check is added: `#[allow(clippy::disallowed_methods)]`
and `#[allow(clippy::disallowed_types)]` may appear only in the files that `clippy.toml`'s entries name, so a
clippy ban cannot be bypassed silently. Every entry gets a planted-violation case in `tools/tests/`.

**Per invariant:**

| Invariant | Gate | Why this one |
| --- | --- | --- |
| INV-CHILD | `choke_points`: forbid `std::process::…Command`, `Command::new`, `libc::fork`, `forkpty`, `posix_spawn` and `Child::kill` outside `child/` and `reap.rs` | Test code spawns processes (about 50 test sites), so clippy would need dozens of `#[allow]`s. Forbidding the import catches aliases |
| INV-REPAINT | Type (`#[must_use]` enum) + PTY test | Compiler-exact; no scan needed |
| INV-ASYNC-ORDER | Visibility (private `Stamped` fields in core; `admit` the only accessor) | The core/TUI crate boundary makes it exact |
| INV-WAKE | Structure + deterministic test | The rule is about timing; no static check can see it |
| INV-KEY-ROUTE | `choke_points`: forbid `.run(` in the intercept files | Regex on a call is enough there; the intercepts are a known file set |
| INV-TXN | `choke_points` (the existing scan, widened) | Already live |
| INV-TEXT-TERMINATED | A in `Document::apply`, plus the existing property test | The outcome is cheap to check after each transaction |
| INV-TRUST-1 | Type (`Trusted` token) | Compiler-exact |
| INV-FAIL-BOUNDED | clippy `disallowed-methods` on unbounded reads, with test allows | Exact path; few test uses expected. Measured in its slice |
| INV-CELL, INV-ROWS, INV-BYTES | Visibility for cells and rows; a scoped scan for bytes | Each in its own later slice |

### R4. Why an invariant gate is not a D-076 gate

D-076 removed a gate that failed on a **count** moved by unrelated work. The ceiling was arbitrary, and the
way to pass was to bend the code to the number. RFC-0047 R8 keeps the same line for duplicates and lints.

An invariant gate differs on each of these points:

- **It is a yes/no rule per site, not a count.** Its allowlist names sanctioned sites and their reasons. It
  has no budget, and nothing ratchets.
- **Only a PR that adds a path around the rule can fail it.** That PR is exactly the one that would start the
  next fix chain. An unrelated PR cannot move it.
- **The way to pass is the fix itself:** call the choke point. A real new sanctioned path is a reviewed
  `allow` entry with a reason.
- **Precedent.** Live gates of this kind already exist and have not drawn D-076's complaint:
  - `txn_only_mutation` (#983);
  - `no_unregistered_threads.rs` (#2204);
  - `lsp_raw_boundary.rs`;
  - `no_usize_coords.rs`;
  - D-041's clippy denies.

An invariant gate must meet these **conditions**, so that it cannot drift into a count gate:

1. It names an `INV-*` from the registry.
2. It is yes/no per site. Its allowlist holds named sites with reasons, never a number to stay under. A
   per-file site count, as in `no_unregistered_threads.rs`, equals the sites that file holds, with each
   reason.
3. It has a planted-violation test.
4. A false positive is fixed in the gate, never by contorting the code.
5. Two false positives in one milestone trigger re-evaluation of that gate (see Re-evaluation).

### R5. Registry changes at acceptance (slice 0)

Slice 0 is docs and spec only:

- the ladder and marker wording (R1, R2) go into the registry header;
- the six markers from R2 are added;
- `INV-CHILD`, `INV-REPAINT`, `INV-WAKE` and `INV-KEY-ROUTE` are minted, in the same change that adds them
  to `spec/CONTEXT.md` (`gov context_digest` R2). `INV-BYTES`, `INV-CELL` and `INV-ROWS` are minted with
  their slices;
- the `choke_points` schema is added, with `txn_only_mutation` migrated, plus the allow-attribute check.

### R6. Order

Each candidate is scored on the fixes it explains (F), the cost of the slice (S < M < L) and its risk. A
platform-sensitive slice waits for `rust-macos` (AGENTS.md).

| Rank | Slice | F | Cost | Risk | Notes |
| --- | --- | --- | --- | --- | --- |
| 1 | INV-CHILD: `child::spawn(ChildClass)` + `ChildHandle::end` + gate; `Trusted` token for `Workspace` | 21 (+4 trust) | M (6 sites, 3 known gaps) | Platform-sensitive (fork, signals, reaping) | The largest cluster. Fixes the three gaps found (clipboard probe, agent teardown and stderr, LSP's second escalation) |
| 2 | INV-REPAINT: a `#[must_use]` `Repaint` from `post_render` and the post-paint steps | #2446 open | S | Low | Closes #2446 and removes a 9 s wait in `pty_lsp_command_edits.rs` |
| 3 | INV-ASYNC-ORDER: private `Stamped`, `admit` the only accessor; drop a code action with no origin; stamp diagnostics by version | 8 | M | Medium (LSP tests) | The diagnostics version may split into its own issue if it needs a didChange history |
| 4 | INV-WAKE: #2288 (cause, deterministic test, fix) and #2415 | 2 + open hang | M-L | Platform-sensitive (kqueue, epoll) | #2288 is milestoned v0.2.18 today ([Q3](#open-questions)) |
| 5 | INV-KEY-ROUTE: intercepts return a decision; one finishing point; completion popup checks pending; scan | 12 | M | Medium (PTY intercept suites) | |
| 6 | INV-TXN scan widening; INV-ORIGIN required origin | 1 | S | Low | Cheap; can ride with slice 0 |
| later | INV-TEXT-TERMINATED assertion (after Q2) · INV-CELL · INV-ROWS · INV-BYTES · INV-FAIL-BOUNDED read helpers · INV-UNDO assertion at A | 8 / 11 / 9 / 10 / 17 / 1 | S / M / M / L / M / S | | v0.2.17 or later, ranked again with the next study |

INV-FAIL-BOUNDED explains the most fixes after INV-CHILD (17). It ranks low because it has no single choke
point: every external reader bounds itself. A helper plus a clippy ban narrows that, but its cost is
unmeasured.

### R7. Process rule

#2462 writes the working rules into `docs/contributing/ai-assisted-development.md`. Its rule 2 is "name the
invariant the bug broke; if nothing enforces it, enforce it or file that in the same milestone". This RFC adds
what "enforce" means, and where the work is recorded:

- **"Enforce"** means raising the invariant to rung T or C under R1, with a gate under R3 and R4.
- **A fix PR whose root cause is an invariant** names the `INV-*` in its body and states one of:
  - "enforced here (rung, gate)";
  - "enforcement filed as #N", where #N is titled `fix(<scope>): enforce INV-… at <choke point>` and sits in
    the same milestone;
  - "already enforced; this fix is at the choke point".
- **The reviewer brief** asks for that line and checks it against the inventory.
- **The milestone review** reports RA-ARCH-037 as a count of invariants per rung. This is report-only
  (RFC-0047 R8): the count is not a target.

## Reference Invariants

- **Depends on and changes the meaning of the markers of** every `INV-*` in the registry (R2).
- **Proposes** `INV-CHILD`, `INV-REPAINT`, `INV-WAKE`, `INV-KEY-ROUTE` (minted in slice 0), and `INV-BYTES`,
  `INV-CELL`, `INV-ROWS` (minted with their slices).
- **Changes no runtime behaviour by itself.** Each slice keeps INV-TXN and the input → `Command` → editor
  boundary.

## Failure modes & Recovery

- **A gate has a false positive.** It is fixed in the gate (condition 4), and a second one in a milestone
  triggers re-evaluation.
- **A gate is bypassed by an `#[allow]`.** The allow-attribute check (R3) fails.
- **A slice regresses behaviour**, for example child teardown on macOS. Each slice is one PR with its PTY
  tests and waits for `rust-macos` when platform-sensitive. It is reverted on its own.
- **The inventory goes stale.** It is a snapshot at `78a8a2d5`. The registry's markers are the live record,
  and the milestone review re-counts the rungs.

## Security impact

Positive:

- INV-CHILD gives every child a reset signal mask, its own group, close-on-exec, and no inherited stderr
  (today the agent transport's child inherits stderr, `remote/transport.rs`).
- The `Trusted` token makes INV-TRUST-1's spawn check a type.

No new attack surface.

## Performance impact

- No runtime cost from the gates.
- `ruse arch deps` grows by one regex pass per `choke_points` entry, about 0.1 s of CPU each, against its
  current 1.6 s.
- The rung-A assertions run in debug builds only. INV-UNDO's is measured before it lands.

## Compatibility & Migration

None user-visible. Code that spawns a process, mutates a document or finishes a key must use the choke point.
The gate message names it.

## Observability

- The registry's markers name each rung and gate.
- The milestone review's RA-ARCH-037 reports the count per rung.
- Gate failures print the invariant and the `hint`.

## Side effects

- One more concept for contributors (the ladder). It is short, and the gate message points at the fix.
- `spec/architecture.yaml` grows a section. `tools/rusekit/arch/source_scan.py` grows by the entry loop and
  the allow-attribute check; this is not a merge-gate path.
- The inventory will drift from the code. It is dated and not maintained; the markers are.
- Agents may over-apply the process rule to class (c) slips. The rule applies only when the root cause is an
  invariant that a reviewer can name.

## Rollback

- **Per invariant:** delete its `choke_points` entry, or revert its type change, and restore its marker. No
  other invariant is affected.
- **Whole RFC:** delete the `choke_points` section, moving `txn_only_mutation` back to its own key; restore
  the registry header's marker wording; drop R7 from the reviewer brief; mark D-091 superseded. The choke
  points themselves (`child::spawn`, `Repaint`, private `Stamped`) are ordinary code and stay.

## Alternatives

Options A, B, D, E and F above. Also considered for the gate mechanism:

- **clippy for everything:** rejected per invariant where tests use the item (R3 table).
- **A Rust scan test per invariant:** kept only for threads, where per-site counts are the point. The
  declarative scan already exists, needs no test binary, and runs in the `dependency-check` step of
  `spec/verification.yaml` that `verify` and CI already run.

## Rejected approaches

- **A ratchet bucket per invariant (D):** a count gate (D-076).
- **Assertions instead of choke points (E):** they cannot prove the only path.
- **One enforcement refactor across every invariant (F):** big-bang, and not reversible per invariant.

## Trade-offs

- The arch scan is regex-based. It misses a path that names nothing it forbids, for example a call through a
  re-export under a new name. Forbidding the import narrows that. Where the compiler can hold a rule (T), the
  RFC uses it instead.
- The inventory spends effort on rules with zero fixes. They are listed so the registry's claims are honest,
  not to schedule work.

## Re-evaluation conditions

- **A gate produces two false positives in one milestone:** fix the gate or demote the invariant to `PARTLY`.
- **A gate blocks an unrelated PR** (one that adds no path around the rule): this RFC's R4 argument failed
  for that gate. Remove it and record why.
- **The next fix study finds (b) fixes at an invariant marked enforced:** the choke point leaks. Reopen that
  row.
- **A Rust-native tool offers reliable path-level bans with test exemption** (a clippy option or dylint):
  reconsider the declarative scan for INV-CHILD.

## Slices

These are filed after acceptance, in v0.2.16 unless noted.

0. Registry and gate schema (R5), plus slice 6's INV-TXN scan widening and the INV-ORIGIN change if small.
   Docs, spec and `tools/rusekit/arch`.
1. INV-CHILD: `child::spawn(ChildClass)`, `ChildHandle::end`, the `Trusted` token for `Workspace`, and its
   `choke_points` entry. Platform-sensitive.
2. INV-REPAINT: the `#[must_use]` `Repaint` value; closes #2446; a PTY test with a tight bound.
3. INV-ASYNC-ORDER: private `Stamped` fields, `admit`, the code-action origin, and diagnostics stamped by
   version (may split).
4. INV-WAKE: #2288 and #2415 ([Q3](#open-questions)). Platform-sensitive.
5. INV-KEY-ROUTE: the intercept decision type, one finishing point, the completion-popup pending check, and
   its `choke_points` entry.

Later (v0.2.17+, ranked again): INV-TEXT-TERMINATED (after [Q2](#open-questions)), INV-CELL, INV-ROWS,
INV-BYTES, INV-FAIL-BOUNDED, the INV-UNDO assertion.

## Open questions

1. **Q1, where gates live.** The recommendation is the `choke_points` section of `spec/architecture.yaml`, run
   by `ruse arch deps`, beside `txn_only_mutation`. The alternative is a Rust scan test per invariant, as for
   threads: one place per gate, at the cost of a test binary.
2. **Q2, INV-TEXT-TERMINATED's scope.** The registry says a transaction never leaves non-empty text without
   its final newline. The code keeps the rule only for Vim (caret-on-char) commands (`editor/mod.rs:407-409`).
   It is off by default (`document.rs:202`), so Emacs edits and non-command edits are not held to it. Either
   qualify the invariant to the Vim profile's commands, or enforce it for every transaction. Recommended:
   qualify it. Emacs lets a buffer lose its final newline, and `require-final-newline` acts at save. Then
   assert it (A) for the transactions it governs.
3. **Q3, #2288 in v0.2.16.** It is milestoned v0.2.18 today. Slice 4 needs it moved. Recommended: move it.
   It is a hang in the input path, and the closing slices of #2415 depend on it.
4. **Q4, the new IDs.** The proposed names are `INV-CHILD`, `INV-REPAINT`, `INV-WAKE`, `INV-KEY-ROUTE`
   (slice 0) and `INV-BYTES`, `INV-CELL`, `INV-ROWS` (later). Alternatively, fold INV-WAKE into INV-SCHED-1
   and INV-KEY-ROUTE into INV-CMD-SEMANTIC. Recommended: separate IDs, because each has its own choke point
   and gate.

## D-record draft

See D-091 in `spec/DECISIONS.md` (open).
