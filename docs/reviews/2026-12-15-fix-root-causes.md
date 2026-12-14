---
doc: review-2026-12-15-fix-root-causes
project: ruse
title: "Root causes of the fix stream (2026-11-01 .. 2026-12-14)"
summary: >
  A point-in-time study of all 312 `fix` commits on main from 2026-11-01 to 2026-12-14. Each fix is
  classed by how it was found, which commit introduced it (blame), its primary cause and whether it
  repaired an earlier fix. It ranks five root causes (unenforced invariants, shared models built after
  their features, the parity bar, reproducer-scoped fixes, tests at the author's layer) with the fixes
  each explains. The cause classes are one reader's judgement, not cross-checked.
audience: [maintainers, contributors, llm-agents]
status: final
related:
  - ../contributing/ai-assisted-development.md
  - ../invariants/reference-invariants.md
---

> **Point-in-time report.** It is never updated afterwards. The per-fix working data (one record per fix)
> was kept outside the repository; the tables below are its totals.

# Root causes of the fix stream (2026-11-01 .. 2026-12-14)

Read-only study. Population: **all 312 `fix` commits** on origin/main since 2026-11-01 (no sampling), each joined
to its squash PR (679 merged PRs fetched in one `gh pr list` call) and to its closing issue(s)
(1,228 issues fetched in four date-range `gh issue list` calls). Working data and scripts were kept outside the repository.

## Verdict

**The code is not the main problem, and neither is the bar. The bugs come from the design method: rules are
written in docs but nothing in the code enforces them, and shared models are built after the features that
need them. AI authorship makes this worse in two ways you can measure:**

- The August code (453 commits in one month) shipped with claims it did not meet: data-loss bugs, a
  "done" feature that did not work, and infrastructure that was never wired up.
- Fixes are scoped to the issue's reproducer instead of to the rule, so one cluster gets patched several
  times within a day.

The high bar (nvim parity, hostile input, performance) explains about half of the fixes. It is a real cost,
but those fixes are not defects in the usual sense.

Each fix has one primary cause class, from reading the issue body and the PR:

| Cause class | All 312 | Product fixes (286, without f) |
| --- | --- | --- |
| (b) missing architectural invariant | **108 (35%)** | 38% |
| (a) spec gap: nvim/xterm/Emacs behaviour not written down, or the spec was wrong | **89 (29%)** | 31% |
| (c) local logic slip | 52 (17%) | 18% |
| (g) scope cut, shipped knowingly as a slice (mostly perf) | 23 (7%) | 8% |
| (d) symptom patching, as the primary label | 14 (4%) | 5% |
| (f) test, environment, deps or tooling | 26 (8%) | n/a |
| (e) semantic merge conflict | **0** | 0 |

- **Fix-on-fix** is not its own class, so it is counted separately. Line-level blame (`git blame -w -M`, then `-C -C` for moved code)
  says 120 product fixes changed lines last written by another fix, 76 of them within 3 days. Most of
  those are adjacent edits inside same-day bursts. I read the first 84 blame hits and the regression
  phrases in the issue text: **about 42 (15%) are real**, meaning an earlier fix was incomplete or
  regressed the same behaviour.
- **Strictness cost.** 139 of the 286 product fixes (49%) exist only because of the bar: 89 parity or spec
  gaps, 17 hostile-input bounds, 9 trust or filesystem hardening items, 16 perf items and 8 VT-conformance
  slips. The other 147 (51%) are defects any careful team would count as bugs. 84 of those 147 are (b),
  the missing-invariant class.
- **Origin.** 111 of 285 blamed product fixes (39%) sit in code written more than 45 days before the fix:
  104 of them in `feat` commits, almost all from August. Another 104 (36%) sit in code 3 days old or less.
  The median age is 23 days.
- **Discovery.** Not one fix in the population came from a user report. The discovery machinery finds
  everything:

| Found by | Fixes |
| --- | --- |
| Audits (the 2026-11-01 code and docs-versus-code review, #565-#1028, 460 issues; the 2026-11-30 hardening batch #1905-#1938; milestone review reports) | 132 (42%) |
| Found while fixing or implementing a neighbouring issue ("Found while fixing #N") | 92 (29%) |
| nvim, Emacs or vttest oracle | 43 (14%) |
| Independent review of the introducing PR | 14 (4%) |
| Benchmarks or profiles | 8 |
| Proptest or fuzz | 8 |
| CI or flaky failure | 6 |
| Dependency advisory | 7 |
| Planned perf follow-up | 2 |
| User report | **0** |

### Cause class against discovery source (all 312)

| Found by | a | b | c | d | e | f | g | Total |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Audit | 22 | 67 | 30 | 3 | 0 | 7 | 3 | 132 |
| Adjacent work | 26 | 27 | 14 | 10 | 0 | 2 | 13 | 92 |
| Oracle | 39 | 2 | 1 | 1 | 0 | 0 | 0 | 43 |
| PR review | 2 | 6 | 2 | 0 | 0 | 4 | 0 | 14 |
| Bench | 0 | 2 | 1 | 0 | 0 | 0 | 5 | 8 |
| Proptest or fuzz | 0 | 4 | 3 | 0 | 0 | 1 | 0 | 8 |
| Dependency or advisory | 0 | 0 | 0 | 0 | 0 | 7 | 0 | 7 |
| CI | 0 | 0 | 1 | 0 | 0 | 5 | 0 | 6 |
| Planned perf | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 2 |

Reading the table:
- The oracle finds spec gaps (a).
- Audits find missing invariants (b).
- "Found while fixing" is where symptom patching (d) and scope cuts (g) surface. In other words, each fix
  exposes the next special case of the same missing rule.

## The root causes, ranked by fixes explained

### 1. Invariants declared in docs, enforced nowhere in code. DESIGN (and PROCESS)

**Explains:** most of the 108 (b) fixes; the dated audit alone produced 67 (b) fixes.

**Evidence that the rule existed on paper while the code broke it:**
- `AGENTS.md` says all mutation goes through transactions. Yet issue #691 (fixed by #1045) records "Ex
  mutators bypass commit, so stale offsets corrupt files and panic".
- The anchor store existed, yet issue #686 (fixed by #1124) is titled "anchors have no production callers, so
  marks and cursors go stale".
- INV-ASYNC-ORDER says "every async response carries request ID + revision and stale results are dropped".
  Yet #1927 records that only `Completion` and `Resolve` carried a revision. Related fixes: #2011, #2014,
  #2028, #2324, #2330, #2360, #2431, #2444 (8 LSP-staleness fixes).
- F-007 acceptance 2 says folds are view-local, but folds were per-buffer (#2100, #2102, #2137, then #2198
  for anchor aliasing).
- F-022 was marked `done`, yet the replay differed with exit 0 (#1263, #1273).
- D-079 says "no wake is lost". #2288 (open) is a confirmed lost wake; #2415 is open to remove the claim.
  #2446 (open) is an LSP code-action reply that paints about 4 s late.
- 84 of the 460 audit issues have the form "Commitment: (doc) / Current state: (code differs)". The
  docs-versus-code audit produced 104 issues in total.
- `docs/invariants/reference-invariants.md` marks 11 of its 30 invariants as NOT YET or PARTLY enforced (four of the six NOT YET have no code yet
  to break them: no plugin host, no Stable tier).
  `spec/design-requirements.yaml` has 69 `partial` and 11 `todo` entries against 31 `done`.

**Remedy (design).** Move each rule from prose into one choke point:
- a type the code cannot get around;
- one `commit()` entry point;
- a `Stamped<T>` reply wrapper, which now exists in `lsp_coordinator/requests.rs`;
- a `debug_assert!` at the pass boundary.

Mark an invariant enforced only when a test or a gate proves the choke point is the only path. The
`no_unregistered_threads.rs` grep gate is the model to copy.

**Remedy (process).** The docs-versus-code audit should not be a one-off: make "Commitment / Current state"
a standing milestone check (RFC-0047's hygiene pass). Do not let a PRD feature become `done` while its
design doc promises behaviour that has no test.

### 2. Feature first, shared model later, so the model's rule gets patched consumer by consumer. DESIGN

**Explains:** about 70 fixes across six whack-a-mole clusters:

| Cluster (missing rule) | Fixes | Chain, with dates |
| --- | --- | --- |
| Child-process lifecycle: one spawn policy for signals, session, cloexec, env, SIGTERM then SIGKILL, bounded reap | 21 | #1758 → #1784 → #1791 → #1826, #1916 (11-28..11-30); #1823 → #1864 ("every child … not only the PTY", 93% blame on #1823, the next day in UTC); #1999 → #2008 → #2182 (cloexec, three tries); #2020 → #2425 |
| Display-row model: wrap, fold, conceal and image rows, plus per-window state | 15 | #2093/#2095 → #2105 → #2115 → #2119 → #2169; #2100 → #2137 → #2198; menus #2060 → #2125 → #2148 |
| Cell-width integrity: wide glyphs and combining marks in two grids | 8 | #1749 → #1806 → #1824 → #1861 → #1871 (terminal grid, 11-28..11-29); the same rule again in the render grid, #2061 |
| Invalid-UTF-8 byte tolerance | 10 | #1230 → #1242 → #1249 (11-05..11-06); #1266 → #1268, #1647, #1958 (perf regression from #1266), #1956, #2126, #1828 |
| Key routing through the engine (frontends must not finish commands outside `feed`) | 12 | #1065, #1066, #1067, #1074, #1096 (11-03); then #1574, #1575, #1594, #1600 |
| Emptied-buffer and final-newline position invariant | 8 | #1084, #1344 → #1345 → #1365, #1369 (fuzz), #1572 (regression from #1345) |

**Why the rule ended up spread out.** The 2026-11-01 audit already proposed the shared model. #820 says
"Fold and virtual-row arithmetic is derived separately in four places … Smallest change: a pure
`DisplayMap`".

The fixes did not build the model first. They came five weeks later, one consumer per PR, and each new
consumer was found "while fixing" the previous one. The `viewport::Lines` / `PaneLines` trait has since
become the single row model, so that cluster has converged.

Child processes are only partly converged:
- D-077 created `child_env::apply`, which is called at six spawn sites.
- `child_signals::reset_in_child` and `new_session` are still called by hand at each site: `shell.rs`,
  `clipboard.rs`, `lsp/client.rs`, `remote/client.rs`, and `pty.rs` with its own `forkpty` path.
- There is no single `spawn(ChildClass) -> Child` that applies the whole policy at once.

**Remedy (design).** For each cross-cutting concern, name the model and land it before or with its second
consumer:
- `spawn_child(class)` owns env, signals, session, cloexec and the teardown contract;
- `DisplayMap` / `Lines` is the only source of screen rows;
- one `Grid::put_cell` owns the wide-glyph rules for both `screen.rs` and `term_grid`;
- one byte-tolerant char/width API lives in core.

**Remedy (process).** When a fix's issue names a rule ("every child", "every window", "every request
kind"), its done-condition is that every call site goes through the rule. A grep or type gate proves it.
Fixing the reproducer alone does not count.

### 3. The parity spec is learned fixture by fixture. STRICTNESS-COST

**Explains:** the 89 (a) fixes; 39 of the 43 oracle-found fixes are (a).

- **Marks.** 13 fixes in two bursts set `'[ '] '. '< '>` per command: #1604, #1608 to #1611, #1629, #1655,
  #1660, #1668, #1679, #1680, then #2167 and #2306.
- **VT conformance.** 14 fixes: #1737 to #1762, and #1855 to #1860 from the vttest replay.
- **Others.** Ex grammar, curswant, undo grouping and `:s` flags.

The default change-mark logic has a choke point: `editor/commit.rs::set_change_marks`. But nvim's own
`'[`/`']` rules differ per operator, so about 75 `change_start` / `change_end` assignments now sit across
16 planner files. That spread is inherent to porting nvim; nobody forgot a rule.

These fixes are the price of the stated goal. They are caught early, by the oracle and not by users, and
they converge. **The remedy is mostly already in place**: oracle fixtures exist and nvim is pinned (D-088).

One design lever remains: port nvim's rule structurally (its `do_put` / `op_delete` mark assignments as
one table per operator) instead of matching fixture outputs. The RFC-0048 slice 1 anecdote (case fold,
then NFD, then the Kelvin sign: seven rounds until it switched to a structural rule) is the same pattern.
I could not verify the round count, because reviews happen off GitHub: PR #2450 has 0 GitHub reviews and
1 commit.

### 4. Fixes scoped to the reproducer, in high-throughput same-day bursts. PROCESS (AI-specific)

**Explains:** the ~42 real fix-on-fix cases (15%), plus most of the 92 "found while fixing" discoveries.

**Fixes per day.** The busiest days were 11-29 (38 fixes), 12-07 (37), 11-03 (34) and 11-28 (33). Inside
a burst, the next fix regularly corrects the previous one's lines:
- 11-29: #1823 → #1864; #1856 → #1861 → #1871; #1758 → #1784 → #1791 → #1826.
- 12-07: #2115 → #2119; #2060 → #2125 → #2148.

Each issue is precise and well evidenced, and each fix makes its reproducer pass. The general rule is
written down only in a later PR of the chain (issue #1796 → PR #1823 → issue #1819 → PR #1864). #1864's title is literally "every child starts with
default signals, not only the PTY".

**Remedy (process).**
- Before an agent fixes issue N in a cluster, it greps for the other sites of the same rule and lists them
  in the PR. A reviewer checks that list, not only the diff.
- Batch a cluster's issues into one design-first PR. The repo did this successfully with #1124 (anchors)
  and #1067 (one count/operator model).
- Slow the burst down. 30+ fixes per day across one subsystem leaves no time for the rule to surface before
  the next patch merges.

### 5. Tests sit at the layer the author wrote, not where the bug lives. PROCESS (AI-specific, moderate evidence)

**Explains:** a smaller and harder-to-count share. Explicit statements in the issue text:
- #602 / #1574: "Engine unit tests miss this because they bypass the coordinator".
- #604 / #1075: "Engine tests pass because they call the engine directly".
- #749: "a test pins the wrong claim".
- #756: "The `does_not_panic` test uses only 6 parens".
- #818 / #1140: "The existing tests start a multi-line node on row 0, which hides it".
- #692 / #1050: "no test covers a bracket range".

Fix commits then add a different kind of test:

| Test kind added | Fix commits (of 312) |
| --- | --- |
| Oracle fixture | 113 |
| PTY test | 64 |
| Proptest seed or regression | 31 |
| Unit test | 129 |

That is, a test at the integration seam the original change did not test.

**Remedy (process).** A feature's acceptance test runs through the real key path (Headless / PTY), not
through the engine call it implements. Proptests assert the invariants from root cause 1, not the
implementation's own outputs.

## What is not a problem (with evidence)

- **Semantic merge conflicts.** None found. Searching PR and issue text for rebase, conflict and
  parallel-branch wording turns up only trivial rebases (#1270, #1092: "the rebase keeps main's code").
  #1116's Linux CI failure after a rebase was caught before merge. The serial merge chain works.
- **Flakiness and environment.** 26 of 312 fixes (8%) are deps, CI, tooling or docs. Only 6 were found by
  CI failures. This is not what drives the count.
- **LSP "accretion" as a defect source.** Fix density per 1,000 non-test lines (size_scan):

  | Module | Fixes per 1,000 lines |
  | --- | --- |
  | `apps/tui/src/lsp` | 3.8 |
  | `app/lsp_coordinator` | 3.9 |
  | `persist` | 2.7 |
  | `app/session` | 8.7 |
  | `editor/planner` | 8.2 |
  | `term_grid` | 14.5 |
  | `app/dispatch` | 30.5 |
  | `input/mod` | 42.1 |
  | `editor/mod` | 84.4 |

  The densest files are hubs that most features must touch (Command enums, dispatch). They are not
  accreted LSP code. LSP fixes cluster on one missing rule (root cause 1, stamping), not on size.
- **Duplicated logic diverging.** It is real, but small:
  - Only 3 fixes are directly "two copies disagreed": #2017 (two frame readers), #2062 (hlsearch versus
    search case options) and #1086 (change versus delete tails).
  - Plus the two-grid wide-glyph rule (#1749 / #2061) and #820's four row derivations.
  - The RFC-0047 `dupfind` pilot found 9 candidates in 70k lines, of which v0.2.14 added 2.
- **The fix:feat ratio per milestone.** It reflects planning, not regressions:
  - v0.2.6: 15 of 16 fixes were audit-found.
  - v0.2.10: 17 of 18.
  - v0.2.11: 12 of 18.
  - v0.2.3: 11 of 18 were oracle-found.

  The milestones that did ship features have ratios of 1.2 to 3.5. On issue titles:

  | Milestone | v0.2.9 | v0.2.13 | v0.2.14 | v0.2.7 | v0.2.8 | v0.2.4 |
  | --- | --- | --- | --- | --- | --- | --- |
  | fix:feat | 1.2 | 2.0 | 3.0 | 3.0 | 3.3 | 3.5 |

- **"Bugs keep appearing" as a user-facing signal.** Zero user reports. 42% of fixes drain one audit
  backlog of August code: 460 issues filed on 2026-11-01, of which 137 are still open. The stream will
  shrink as that backlog drains. The fresh-code bug rate is what deserves watching (see Limits).
- **Independent PR review.** It is not useless, but it misses classes: it caught only 14 fixes (4%). For
  bugs in fresh code (≤14 days, 127 fixes), the bug was found by:

  | Found by | Fresh-code fixes |
  | --- | --- |
  | The next fix ("adjacent work") | 60 |
  | Audits | 32 |
  | Oracle | 16 |
  | PR review | 7 |
  | Fuzz | 6 |

  The review agents mostly miss "same rule, other site" bugs, which is exactly root cause 4. The snippet
  case confirms it: the #2359 review found #2441 and #2442 after merge, and #2442 dates back to #1017.

## AI-specific signals: found or not

| Signal | Found? | Evidence |
| --- | --- | --- |
| Whack-a-mole sequences | **Yes, strong** | The six chains in root cause 2; 30+ fixes per day on 11-28 and 11-29; 15% real fix-on-fix |
| Tests that only confirm the implementation | **Yes, moderate** | 7 explicit audit statements (#602, #604, #692, #749, #756, #818, #907); later fixes needed oracle or PTY tests in 113 / 64 commits |
| Overclaiming (doc or spec ahead of code, "done" features broken, unwired infrastructure) | **Yes, strong** | 84 "Commitment" issues; #1124, #1263, #1045, #2100; 11 of 30 invariants not or partly enforced; review reports still log RA-LLM-026 "doc/code drift: partial" in v0.2.14 |
| Data-loss bugs in the initial bulk code | **Yes** | 75 critical/high issues filed by the 11-01 audit; for example #1038 (`:wq` exits after a failed write), #1039 (an unreadable file opens blank and `:w` destroys it), #1041, #1042, #1044 |
| Duplicated logic diverging | Weak | See above |
| Large modules grown by accretion causing bugs | Not found | LSP density is low; the hubs are the hotspots |
| AI reviewers missing classes | Indirect only | Reviews are off GitHub; PR review found 4% of fixes, and 92 fixes were found "while fixing" a neighbour after review |
| Semantic merge conflicts from parallel agents | Not found | 0 |

## Limits of the study

- **Cause classes are my single reading.** Classes come from issue and PR text, about 170 characters of
  issue per fix plus the titles; nobody cross-coded them. (a) versus (b) is a judgement call for about 20
  fixes: per-operator marks could be called a missing invariant rather than a spec gap.
- **Audit commits bundle issues.** 25 or more audit-era commits close 4 to 10 issues each, but count once
  here.
- **Blame is approximate.**
  - It covers non-test `.rs` lines only, at most 6 files per commit, with deleted or modified lines and
    the line before a pure insertion as the target.
  - `-C -C` re-attribution resolved 92 of the 104 fixes first attributed to a refactor; 11 stay unresolved
    as refactors.
  - The "introducing commit" is the one owning the most blamed lines. That is a proxy, not proof of
    causation.
  - Fix-on-fix was confirmed by hand only for the first 84 blame hits, plus issue phrases such as "since
    #N" or "regression from".
- **Milestones.** Same-milestone origin is only computable where both PRs carry a milestone (177 fixes); 36
  of those are in the same milestone. Milestones are plans, so fix:feat per milestone is not a defect rate.
- **Discovery labels** come from each issue's "Found by/in/while" sentence. 69 issues had none and were
  labelled by hand from their bodies. "Audit" merges the 11-01 review, the 11-30 hardening batch and the
  milestone review reports.
- **Not measured.** The rate of new defects per feature line over time, which is the real "is it getting
  better" question. A follow-up could compute it: fixes whose introducing commit is newer than 11-15,
  divided by feat lines added since then. Review rounds per PR are not visible on GitHub. No cargo builds
  or runs were done.
