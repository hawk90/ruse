---
doc: ai-failure-modes
project: ruse
title: "ruse — Known failure modes of AI-driven development"
summary: >
  A living catalog of the ways ruse's AI-driven development produces defects, kept for the maintainer to
  review and for agents to read before they fix or review. Each entry says what the failure is, the evidence
  (issue and PR numbers), how it shows up in practice, the countermeasure in force and how to re-measure it.
  It starts from the 2026-12-15 root-cause study of 312 fix commits and the cases seen while closing v0.2.15,
  revised by the blind 2026-12-17 re-investigation on five axes (#2492, #2501). Entries are hypotheses until
  their evidence says otherwise; each states how strong its evidence is.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ai-assisted-development.md
  - ../reviews/2026-12-15-fix-root-causes.md
  - ../reviews/2026-12-17-root-cause-reinvestigation.md
  - ../invariants/reference-invariants.md
  - ../rfc/accepted/RFC-0047-milestone-hygiene-pass.md
---

# Known failure modes of AI-driven development

> **Living document.** Unlike the reports in `docs/reviews/`, this page is updated: add a case when a
> failure mode recurs, and move an entry to [Retired](#retired) when its re-measurement shows it gone.
> The point-in-time evidence is [../reviews/2026-12-15-fix-root-causes.md](../reviews/2026-12-15-fix-root-causes.md)
> (the "study" below) and the blind re-investigation
> [../reviews/2026-12-17-root-cause-reinvestigation.md](../reviews/2026-12-17-root-cause-reinvestigation.md)
> (the "second study"), which re-measured it on five independent axes. The rules that answer these modes are in
> [ai-assisted-development.md](ai-assisted-development.md#fix-the-rule-not-the-reproducer).

## The short answer

The question was: *do bugs keep appearing because of the design, or because AI-written code is poor?*
The study of every `fix` commit from 2026-11-01 to 2026-12-14 (312 commits), re-measured by the blind second
study (2026-12-17), answers:

- **Not generally poor code.** Both studies agree. The second measured it independently: 0.68 material
  issues per 1,000 lines in 16 files drawn at random by fix-density stratum, no dead or cosmetic mutant
  survivors, and complexity does not predict fix density. Confidence moderate (the human baseline is a judgement).
- **About half of the product fixes are the price of a very high bar** (nvim parity, VT/POSIX semantics,
  hostile-input safety, performance): 139 of 286 in the study, 40-50% in the second. They are real work, the
  input rather than the defect mechanism.
- **Design explains roughly 20-30% of product fixes** in the second study (moderate confidence; its two
  raters agreed on 2 of 7 shared commits), against 35-38% in the first: rules and state kept at several sites
  with no owner, concentrated in render, LSP and terminal.
- **The root is the process (inferred, not measured as a share; low-moderate confidence).** Generation
  outran verification ([P10](#p10-generation-outruns-verification)); briefs scoped work to a reproducer or a
  file fence ([P1](#p1-fixes-scoped-to-the-reproducer)); the review loop is the strongest layer but also
  creates regressions, defers findings that return as bugs, and runs under heavy machine load
  ([P7](#p7-fix-rounds-introduce-regressions)-[P9](#p9-machine-load-corrupts-test-and-perf-signal)).
  "A rule at several sites" is both: its state is a design defect, its genesis a process defect.
- **No fix came from a user report.** Audits (42%), neighbouring fixes (29%) and the nvim/vttest oracle
  (14%) found them. The fix count measures how hard the project looks as much as how much is broken.
- **Agent-specific failure modes are real and measurable**: fixes scoped to the reproducer, tests at the
  author's layer, claims ahead of the code, and numbers in agent reports that are wrong until checked.

| Id | Failure mode | Kind | Fixes explained (study) | Evidence strength |
| --- | --- | --- | --- | --- |
| [D1](#d1-invariants-written-in-docs-enforced-nowhere) | Invariants written in docs, enforced nowhere | Design | 108 (35%) as a class count; not the share choke points would remove: a choke point would have stopped ~44 (14%) (RFC-0049 inventory); second study 13-15% | Strong (mechanism); the share moderate |
| [D2](#d2-feature-first-shared-model-later) | Feature first, shared model later | Design | ~70, in six clusters | Strong |
| [S1](#s1-the-parity-spec-is-learned-fixture-by-fixture) | Parity spec learned fixture by fixture | Strictness cost | 89 (29%) | Strong |
| [P1](#p1-fixes-scoped-to-the-reproducer) | Fixes scoped to the reproducer, and briefs that scope them so | Process (agent, brief) | ~42 real fix-on-fix (15%); second study 6 of 30 sampled | Strong |
| [P2](#p2-tests-at-the-authors-layer) | Tests at the author's layer, confirming the implementation | Process (agent) | 7 audit statements; 113 + 64 later test additions | Moderate |
| [P3](#p3-claims-ahead-of-the-code) | Claims ahead of the code (done, "no X is lost") | Process (agent) | 84 "Commitment vs Current state" issues | Strong |
| [P4](#p4-numbers-in-agent-reports-are-wrong-until-checked) | Numbers and citations in agent reports wrong until checked | Process (agent) | Cases below | Moderate |
| [P5](#p5-follow-ups-left-where-no-one-looks) | Follow-ups left where no one looks | Process | 2 cases | Weak (2 cases) |
| [P6](#p6-author-and-reviewer-share-blind-spots) | Author and reviewer share blind spots | Process (agent) | Indirect | Weak (hypothesis) |
| [P7](#p7-fix-rounds-introduce-regressions) | Fix rounds introduce regressions | Process (review loop) | 11 of 19 later-round review findings | Moderate (24 cycles, one rater) |
| [P8](#p8-deferred-or-low-rated-review-findings-return-as-bugs) | Deferred or low-rated review findings return as bugs | Process (review loop) | 5 of 8 traced escapes; 3 returned | Moderate (8 escapes) |
| [P9](#p9-machine-load-corrupts-test-and-perf-signal) | Machine load corrupts test and perf signal | Process (harness) | Not a fix class | Strong for the load; moderate for its effect |
| [P10](#p10-generation-outruns-verification) | Generation outruns verification | Process | Not a fix class; the August defect stock | Inferred (low-moderate) |

## Design

### D1. Invariants written in docs, enforced nowhere

- **What.** A rule every call site must remember by hand: "all mutation goes through `commit`", "every LSP
  reply is checked against the revision it was asked at", "a state change asks for a repaint", "every child
  starts with default signals". Nothing in the code (a type, a single entry point, an assertion, a guard
  test) stops a new call site from forgetting it, so each new feature can break it again.
- **Evidence.**
  - Issue #691 (fixed by #1045): Ex mutators bypassed `commit`, so stale offsets corrupted files and panicked,
    while `AGENTS.md` says all mutation goes through transactions.
  - Issue #686 (fixed by #1124): the anchor store existed but had no production callers.
  - #1927: only Completion and Resolve carried a revision (INV-ASYNC-ORDER); eight staleness fixes followed.
    Since #2028 every request is stamped in one place; RFC-0049 found the reply side still open (public
    `Stamped` fields, each handler checking for itself).
  - #2446 (open; fix in review): results applied after render asked for no repaint, so the code-action picker and the `applyEdit`
    status painted about 4 s late, at the idle timer. The fix's audit found the
    same gap in goto, format, rename, `applyEdit` and the references picker.
  - #2288 (open): D-079 says no wake is lost; a self-sent SIGWINCH wake can swallow tty readiness.
  - `reference-invariants.md` marks 11 of its 30 invariants NOT YET or PARTLY enforced (four of the six NOT
    YET have no code yet to break them).
  - 84 audit issues have the form "Commitment (doc) / Current state (code differs)".
- **How it shows up.** A fix lands at one call site; weeks later another feature adds a call site and the
  same bug returns under a new issue number.
- **Countermeasure.** [RFC-0049](../rfc/accepted/RFC-0049-invariant-choke-points.md) (accepted; D-091; slices from v0.2.16): one choke point per rule, and a gate
  that proves it is the only path. Working rule 2 in
  [ai-assisted-development.md](ai-assisted-development.md#fix-the-rule-not-the-reproducer): a fix names the
  invariant it restores and enforces it or files the enforcement.
- **Re-measure.** Count the `INV-*` marked NOT YET or PARTLY; count fixes per milestone whose cause is an
  invariant already listed.

### D2. Feature first, shared model later

- **What.** Several features each grow their own version of a concept (a display row, a child process, a
  key route) before a shared model exists. The concept's rule is then patched consumer by consumer.
- **Evidence.** Six clusters, about 70 fixes:
  - child-process lifecycle, 21 fixes (#1758 → #1784 → #1791 → #1826; #1823 → #1864; the cloexec chain
    #1999 → #2008 → #2182);
  - display rows and per-window state, 15 (#2093/#2095 → #2105 → #2115 → #2119 → #2169) (the per-window
    fixes of 2026-12-07, #2105 among them, were one sweep of the audit issues #881 and #1003, not repeated
    misses; see P3);
  - key routing through the engine, 12;
  - invalid UTF-8 bytes, 10;
  - the position in an emptied buffer, 8;
  - wide glyphs in two grids (#1749 → … → #1871, then #2061).
  - Second study (confirmed by git): the child and cell chains above, and the width model, declared once by
    #1266 and then fixed site by site (#2072, #2083, #2124); it still lives at five or more sites. The last
    search pattern is kept in four copies (#2062, #2161, #2176; #2271 open). Duplicated truth and
    feature-first models are one mechanism: a second site was written, or a fix landed at one site, without
    anyone asking where else the rule lives.
  - The 11-01 audit (#820) already proposed one display map; the row model has since converged on
    `viewport::Lines`. Child spawning has only partly converged: each spawn site still calls
    `child::signals` by hand.
- **Countermeasure.** Slices of the invariant RFC (for example one `spawn(ChildClass)`); preparatory
  refactoring scheduled first in the milestone that works in the area (RFC-0047 R1).
- **Re-measure.** Fixes per cluster per milestone; a cluster with no new fix for two milestones is converged.

## Strictness cost

### S1. The parity spec is learned fixture by fixture

- **What.** ruse aims at nvim and Emacs behaviour. The exact rules (`'[ ']` marks, VT conformance, Ex
  parsing, undo, `:s`) are not written anywhere ruse can read; the oracle reveals them one fixture at a time.
- **Evidence.** 89 fixes (29%): 13 for the change marks, 14 for VT conformance, and many Ex, undo and `:s`
  details. These are caught early by the oracle, before any user, and they converge.
- **Not a defect in the usual sense.** It is the cost of the bar. It turns into P1 only when a fix copies
  one fixture's answer instead of nvim's rule. Example: #2436 (v0.2.16) — the first fix covered only a
  leading Unicode blank; nvim's rule is "the Ex parser skips ASCII blanks only, everywhere", which also
  covers `:2<NBSP>d` and `:d<NBSP>`.
- **Countermeasure.** Port nvim's rule, cite its source function (for example `skipwhite`), and test the rule
  across positions, not the one reproducer.

## Process: how agents work

### P1. Fixes scoped to the reproducer

- **What.** An agent fixes exactly the case in the issue. The next case of the same rule becomes a new issue,
  then a new fix that sometimes corrects the previous one. The general rule appears only late in the chain.
  The second study puts part of the cause in **the brief itself**: the lead's brief hands the author a
  reproducer or a case list and fences files off for parallel agents, so the author is never asked where
  else the rule lives.
- **Evidence.**
  - Issue #1796 → PR #1823 → issue #1819 → PR #1864 ("every child starts with default signals, not only the
    PTY").
  - Bursts of up to 38 fixes in one day (11-29); about 42 fixes (15%) repaired an earlier, incomplete fix.
  - RFC-0048 slice 1 (#2365): PR #2450 reports seven independent review rounds. Case folding, Unicode
    normalization (NFD, Hangul, kana) and look-alike characters (the Kelvin sign, long s) were patched as the
    reviews found them, until a structural rule (respell from the directory listing; decline a new directory
    beside a planned one) replaced the special cases. The rounds are not recorded on GitHub.
  - Session observation (2026-12-15, not recorded on GitHub): the first fix for #2436 covered only a leading
    Unicode blank and proposed `:2<NBSP>d` and `:d<NBSP>` as follow-ups; the first fix for #2441 and #2442
    proposed two more snippet anchor cases as follow-ups. Both shared the rule just fixed, and both authors
    were sent back to close the cluster in the same PR.
  - Second study, the briefs: of 17 hand-coded pre-study fix briefs, 9 never ask for other sites and 11 are
    case lists or reproducers; 38 of 114 author briefs fence files off for parallel agents; "minimal" or
    "focused" appears in 14. The #2163 brief did ask, and review still found a missed site (#2292), so asking
    is not sufficient alone. Fix-on-fix runs at the base rate (90 of 310 blamed fixes, 29%, against 29% of
    lines written by fixes); 6 of 30 sampled are genuine.
- **Countermeasure.** Working rule 1: before fixing one site, find every site of the same rule and fix the
  rule. When an author agent proposes follow-ups that share the rule it just fixed, it is sent back to close
  the cluster in the same PR. Harness rule 1, [rule-first briefs](ai-assisted-development.md#how-agent-work-is-run):
  the lead states the rule and its full scope, the author lists every site (fenced files included) before
  editing, and the reviewer checks the list.
- **Re-measure.** The study's fix-on-fix rate (blame on the fixed lines, then a read of each hit); missed-site
  (MS) findings per review round in the [review logs](ai-assisted-development.md#how-agent-work-is-run).

### P2. Tests at the author's layer

- **What.** The test is written where the code was written (the engine, a pure function), not where the bug
  lives (the coordinator, the PTY, the oracle). Or it confirms the implementation instead of pinning the rule.
- **Evidence.**
  - #602, #604: engine tests pass because they bypass the coordinator.
  - #749: a test pinned the wrong claim.
  - Later fixes had to add oracle fixtures (113 commits) and PTY tests (64).
  - v0.2.15 close-out: the first version of the `raw_span` characterization tests (branch for #2451) let six
    hand-made mutants through, including loops that check only one of the two texts, although a test's name
    said "both texts". The independent review caught it; seven added asserts kill all six.
- **Countermeasure.** Working rule 3: test where the bug lives, and show a mutant the new test kills.
- **Re-measure.** RFC-0047's test-level table per milestone (U, H, P, O, Q, R per closed issue).

### P3. Claims ahead of the code

- **What.** A spec status, a decision or a doc states behaviour the code does not yet have.
- **Evidence.** 84 "Commitment vs Current state" audit issues; issue #690 (fixed by #1263: F-022 marked `done`
  while its replay differed); #2100 (folds per buffer while F-007 says view-local; of the six per-window fixes
  of 2026-12-07, four implement the 11-01 audit issues #881 and #1003, and #2114 and #2137 follow issues filed
  on 12-06: one day's sweep of one single-window assumption, not repeated misses); D-079's "no wake is lost" against #2288;
  #2415 (a doc still claims no key is lost while #2288 is open). The 11-01 audit filed 75 critical or high
  issues against the August bulk code, for example issue #842 (fixed by #1038: `:wq` exits after a failed write) and
  issue #843 (fixed by #1039: an unreadable file opens blank and `:w` destroys it).
- **Countermeasure.** Working rule 4: a done-claim lands with its evidence in the same PR.
- **Re-measure.** RA-LLM-026 (doc/code drift) in each milestone review.

### P4. Numbers in agent reports are wrong until checked

- **What.** An agent's report states counts, titles and citations with the same confidence whether they are
  right or not.
- **Evidence (this round alone).**
  - The root-cause study said 13 of 30 invariants were unenforced; the count is 11, and four of those have no
    code yet to break them.
  - It quoted issue titles under the numbers of the PRs that fixed them (#1045 for issue #691, #1124 for
    issue #686).
  - The first draft of the working rules cited #2451 for a claim #2451 does not support.
  - The v0.2.15 review draft misdescribed two oracle fixture files and overclaimed "no test paints the
    snippet highlight" (a PTY test does paint it; none asserts it).
  - The fact-check of this page found more of the same: the study and the first draft of this page cited
    PRs #1038, #1039 and #1263 as if they were the audit issues (#842, #843, #690), and this page's first draft gave
    fix densities per 1,000 lines as if they were fix counts.
  - All were caught by an independent review agent that re-derived the figures from git and GitHub. The
    drafts were corrected before merge and are not kept; see [Errata to the study](#errata-to-the-study)
    for what the merged study still says.
- **Countermeasure.** Every report, RFC and design claim gets a non-author review that recomputes the numbers
  and opens each citation before it lands. Behavioural claims are probed against nvim and the code before
  they are presented.
- **Re-measure.** Findings per independent review that are factual errors (counts, citations), per milestone.

### P5. Follow-ups left where no one looks

- **What.** A known gap is written in an unchecked box of a closed issue, or a PR body's Follow-ups section,
  and never filed.
- **Evidence.** v0.2.15 review: #2459 was an unchecked box on the closed #2362; #2460 was listed only in
  #2430's body.
- **Countermeasure.** #2464 (open, not yet shipped): `pr check` to warn (report-only) on a Follow-ups item
  with no issue number. Harness rule 2: a deferred review finding needs an issue and a PR-body line.
- **Re-measure.** Unfiled follow-ups found by each milestone review.

### P6. Author and reviewer share blind spots

- **What (hypothesis).** The author and the reviewer are often the same model. A class of bug neither thinks
  of passes both.
- **Evidence.** Indirect only. The first study's "independent PR review found 4% of fixes" is withdrawn as
  evidence: findings fixed before merge never reach git as `fix` commits. The second study measured the loop
  from session transcripts instead: 42 of 66 changes (64%) failed their first independent review, with about
  3 findings per first review (~74 in 24 hand-classified cycles); what escaped concentrates in missed sites
  and in findings rated low or deferred ([P8](#p8-deferred-or-low-rated-review-findings-return-as-bugs)).
  Review is the strongest layer; whole classes both sides miss are still not measured.
- **Countermeasure.** Reviewers re-derive rather than read (mutants, recomputed numbers, oracle probes);
  different review lenses per milestone (the milestone review axes, the hygiene audit).
- **Re-measure.** The per-round [review log](ai-assisted-development.md#how-agent-work-is-run) in each PR body
  (harness rule 4), so a later study can see what reviews catch and miss.

### P7. Fix rounds introduce regressions

- **What.** The fix for one review round's findings introduces a new defect that the next round finds (or
  that escapes). Later rounds are mostly the loop correcting itself.
- **Evidence.** Second study, 24 hand-classified review cycles (2026-12-11 to 12-14): 19 findings in rounds
  after the first, 11 of them regressions made by the previous round's fix (RG) and 6 missed sites. Concentrated:
  one 7-round cycle holds 3 RG and 5 MS; without it and the one primed cycle, RG is 6 of 9 in 8 cycles, and 7
  of the 10 cycles with later-round findings contain an RG. Many briefs forbade full test runs for machine
  load ([P9](#p9-machine-load-corrupts-test-and-perf-signal)), so a round's fix could run only the tests it
  touched (not measured per round). Mutation checks in review found none of the 17 MS or RG findings.
- **Countermeasure.** Harness rule 3: a machine load cap, and with it each fix round runs the affected
  suites before re-review. Harness rule 4 records RG findings per round.
- **Re-measure.** RG findings per later round, from the review logs, per milestone.

### P8. Deferred or low-rated review findings return as bugs

- **What.** A reviewer flags a correctness concern as low severity, or as suspected but untested, or the
  author defers it; it merges, and later returns as a bug.
- **Evidence.** Second study, 8 traced escapes: 5 were flagged-low or deferred findings. Three returned as
  bugs: #2246 → #2253 → #2431; #1018 (a nit ignored; the same rule broken again at sibling sites) → #2446 →
  #2483 → #2491; #2221 → #2361 → #2425. Two are deferred and open (#2322, #2345). Of 30 issues filed
  2026-12-08 to 12-16 that say a review found them, 18 were open at the second study's HEAD (`b2ad0270`).
- **Countermeasure.** Harness rule 2: a correctness finding rated low, or suspected but untested, gets a
  probe before READY; a deferral needs an issue in the current or next milestone and a line in the PR body.
- **Re-measure.** Escapes traced to a flagged-low or deferred finding per milestone; deferrals in review logs
  with no issue.

### P9. Machine load corrupts test and perf signal

- **What.** Parallel agents building and testing on one machine oversubscribe it. Timing tests flake, perf
  baselines cannot be trusted, and briefs then forbid full test runs, which feeds P7.
- **Evidence.** Second study: load averages read in three lead sessions, n=219, median 87 on 12 cores (p90
  246, max 361); perf baselines had to be marked provisional (#2346); at least 21 of 114 briefs forbid full
  test runs for load. Separately, 9 of 164 tui mutant "kills" (5.5%) were PTY timing flakes even at load 8-10,
  so the timing tests are fragile before any oversubscription: a cap alone does not fix them. A test written
  in review flaked on `main` with no issue
  (`cancelled_held_requests_merge_the_changes_they_kept_apart`, run 49357499661).
- **Countermeasure.** Harness rule 3: at most two agents build or test at once, each with bounded jobs.
- **Re-measure.** Load averages sampled during agent sessions; flaky PTY failures on `main` per milestone.

### P10. Generation outruns verification

- **What (inferred).** Code is generated faster than it is verified, so the defect stock is found months
  later in bulk, by audits and neighbouring fixes, rather than at authoring time.
- **Evidence.** August: 452 commits, 286 of them features; 85 of its fixes landed in November. 232 of 429
  bug-labelled issues were created on one audit day, 2026-11-01. Median introduction-to-fix lag 20 days.
  Weakened by V13 of the second study: 36 of 286 August features (12.6%) mention the oracle, against 19 of 91
  since November (21%), so verification existed but was narrow. The process as the root is inferred from
  this, not measured as a share; model and period are fully confounded, so no model effect can be read.
- **Countermeasure.** None of its own. Working rules 1 and 3, the parity oracle and the harness rules act
  on the verification side.
- **Re-measure.** Fixes whose introducing commit is under 45 days old, per milestone (see
  [Open questions](#open-questions)).

## What is not a problem

The study found these not to be causes; recorded so they are not chased:

- **Semantic merge conflicts between parallel branches:** 0 of 312 fixes.
- **Large LSP modules:** low fix density (3.8–3.9 per 1,000 non-test lines). Fixes concentrate in hub files
  every feature touches (`editor/mod` 84, `input/mod` 42 and `dispatch` 31 fixes per 1,000 non-test
  lines), which points back to D1/D2. Caveat (second study): those densities are inflated by split history.
  `editor/mod.rs` and `session.rs` are residues of split monoliths whose pre-split fixes stay on the
  residue, so per-1,000-line density there does not measure today's code.
- **High fix-to-feature ratios per milestone:** those milestones were planned to drain the audit backlog
  (for example 15 of v0.2.6's 16 fixes were audit-found), not a regression rate.
- **Tests, CI, dependencies and tooling:** 8% of fixes; only 6 fixes were found by a CI failure. Not a
  fix-count driver, but not harmless either: they corrupt gate signals (5.5% flaky mutant kills at load 8-10;
  perf baselines provisional at load ~200, #2346; see [P9](#p9-machine-load-corrupts-test-and-perf-signal)),
  and a test added in review flaked on `main` with no issue filed. No CI failure in 2026-12-12 to 12-14
  caught a defect a reviewed PR introduced.

The first study's "duplicated logic: real but small, 3 fixes" is withdrawn: it contradicts
[D2](#d2-feature-first-shared-model-later), and the second study found 12 duplicate-truth sites, 5 with git
histories of one-site fixes.

## Open questions

- **Is fresh code getting better?** Neither study measured the defect rate of new code over time; that is
  the real test of the countermeasures. The second study found the question still open: recent fixes are
  censored (bugs not yet found) and confounded with the model, the period and detection intensity. The next
  study should compare fixes whose introducing commit is under 45 days old, per milestone, before and after
  #2462.
- **Cause classes are one reader's judgement.** A second classification was done (2026-12-17): design 20-30%
  against the first study's 35-38%, and the two raters agreed on 2 of 7 shared commits (2 of 6 in the even
  sample). Shares are ±10 points at best; the next study should use two raters on a shared sample.

## Errata to the study

The study is a point-in-time report and is not edited after merge. These corrections apply to it:

- **Invariant count.** It says 11 of 30 invariants are NOT YET or PARTLY enforced. RFC-0049 counts 12 when
  the one DEFERRED invariant is included.
- **Audit examples cited as issues are PRs:** #1038, #1039, #1041, #1042 and #1044 are the PRs that fixed
  audit issues #842, #843, #846, #847 and #736.
- **"108 (35%)" is a class count** (fixes whose cause is a missing invariant), not the share that choke
  points would remove: RFC-0049's own inventory counts ~44 (14%) that a choke point would have stopped, and
  the second study's sequence count is 13-15%.
- **"Independent PR review found 4% of fixes"** does not show that review misses classes: review findings
  fixed before merge are invisible to git. See [P6](#p6-author-and-reviewer-share-blind-spots).

## Retired

None yet.
