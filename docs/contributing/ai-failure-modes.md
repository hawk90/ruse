---
doc: ai-failure-modes
project: ruse
title: "ruse — Known failure modes of AI-driven development"
summary: >
  A living catalog of the ways ruse's AI-driven development produces defects, kept for the maintainer to
  review and for agents to read before they fix or review. Each entry says what the failure is, the evidence
  (issue and PR numbers), how it shows up in practice, the countermeasure in force and how to re-measure it.
  It starts from the 2026-12-15 root-cause study of 312 fix commits and the cases seen while closing v0.2.15.
  Entries are hypotheses until their evidence says otherwise; each states how strong its evidence is.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ai-assisted-development.md
  - ../reviews/2026-12-15-fix-root-causes.md
  - ../invariants/reference-invariants.md
  - ../rfc/accepted/RFC-0047-milestone-hygiene-pass.md
---

# Known failure modes of AI-driven development

> **Living document.** Unlike the reports in `docs/reviews/`, this page is updated: add a case when a
> failure mode recurs, and move an entry to [Retired](#retired) when its re-measurement shows it gone.
> The point-in-time evidence is [../reviews/2026-12-15-fix-root-causes.md](../reviews/2026-12-15-fix-root-causes.md)
> (the "study" below). The rules that answer these modes are in
> [ai-assisted-development.md](ai-assisted-development.md#fix-the-rule-not-the-reproducer).

## The short answer

The question was: *do bugs keep appearing because of the design, or because AI-written code is poor?*
The study of every `fix` commit from 2026-11-01 to 2026-12-14 (312 commits) answers:

- **Mostly the design method, made worse by how agents work, not generally poor code.** Rules are written in
  docs but enforced nowhere in the code, and shared models are built after the features that need them.
- **About half of the product fixes (139 of 286) are the price of a very high bar** (nvim parity,
  hostile-input safety, performance). They are real work but not defects in the usual sense.
- **No fix came from a user report.** Audits (42%), neighbouring fixes (29%) and the nvim/vttest oracle
  (14%) found them. The fix count measures how hard the project looks as much as how much is broken.
- **Agent-specific failure modes are real and measurable**: fixes scoped to the reproducer, tests at the
  author's layer, claims ahead of the code, and numbers in agent reports that are wrong until checked.

| Id | Failure mode | Kind | Fixes explained (study) | Evidence strength |
| --- | --- | --- | --- | --- |
| [D1](#d1-invariants-written-in-docs-enforced-nowhere) | Invariants written in docs, enforced nowhere | Design | 108 (35%) | Strong |
| [D2](#d2-feature-first-shared-model-later) | Feature first, shared model later | Design | ~70, in six clusters | Strong |
| [S1](#s1-the-parity-spec-is-learned-fixture-by-fixture) | Parity spec learned fixture by fixture | Strictness cost | 89 (29%) | Strong |
| [P1](#p1-fixes-scoped-to-the-reproducer) | Fixes scoped to the reproducer | Process (agent) | ~42 real fix-on-fix (15%) | Strong |
| [P2](#p2-tests-at-the-authors-layer) | Tests at the author's layer, confirming the implementation | Process (agent) | 7 audit statements; 113 + 64 later test additions | Moderate |
| [P3](#p3-claims-ahead-of-the-code) | Claims ahead of the code (done, "no X is lost") | Process (agent) | 84 "Commitment vs Current state" issues | Strong |
| [P4](#p4-numbers-in-agent-reports-are-wrong-until-checked) | Numbers and citations in agent reports wrong until checked | Process (agent) | Cases below | Moderate |
| [P5](#p5-follow-ups-left-where-no-one-looks) | Follow-ups left where no one looks | Process | 2 cases | Weak (2 cases) |
| [P6](#p6-author-and-reviewer-share-blind-spots) | Author and reviewer share blind spots | Process (agent) | Indirect | Weak (hypothesis) |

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
  - display rows and per-window state, 15 (#2093/#2095 → #2105 → #2115 → #2119 → #2169);
  - key routing through the engine, 12;
  - invalid UTF-8 bytes, 10;
  - the position in an emptied buffer, 8;
  - wide glyphs in two grids (#1749 → … → #1871, then #2061).
  - The 11-01 audit (#820) already proposed one display map; the row model has since converged on
    `viewport::Lines`. Child spawning has only partly converged: each spawn site still calls
    `child_signals` by hand.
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
- **Countermeasure.** Working rule 1: before fixing one site, find every site of the same rule and fix the
  rule. When an author agent proposes follow-ups that share the rule it just fixed, it is sent back to close
  the cluster in the same PR.
- **Re-measure.** The study's fix-on-fix rate (blame on the fixed lines, then a read of each hit).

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
  while its replay differed); #2100 (folds per buffer while F-007 says view-local); D-079's "no wake is lost" against #2288;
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
- **Countermeasure.** #2464: `pr check` warns (report-only) on a Follow-ups item with no issue number.
- **Re-measure.** Unfiled follow-ups found by each milestone review.

### P6. Author and reviewer share blind spots

- **What (hypothesis).** The author and the reviewer are often the same model. A class of bug neither thinks
  of passes both.
- **Evidence.** Indirect only: independent PR review found 4% of fixes, against 42% for audits. The study
  could not measure whole classes reviewers missed, because review rounds are not recorded on GitHub.
- **Countermeasure.** Reviewers re-derive rather than read (mutants, recomputed numbers, oracle probes);
  different review lenses per milestone (the milestone review axes, the hygiene audit).
- **Re-measure.** Record review findings per PR, so a later study can see what reviews catch and miss.

## What is not a problem

The study found these not to be causes; recorded so they are not chased:

- **Semantic merge conflicts between parallel branches:** 0 of 312 fixes.
- **Duplicated logic:** real but small; 3 fixes came from two copies disagreeing.
- **Large LSP modules:** low fix density (3.8–3.9 per 1,000 non-test lines). Fixes concentrate in hub files
  every feature touches (`editor/mod` 84, `input/mod` 42 and `dispatch` 31 fixes per 1,000 non-test
  lines), which points back to D1/D2.
- **High fix-to-feature ratios per milestone:** those milestones were planned to drain the audit backlog
  (for example 15 of v0.2.6's 16 fixes were audit-found), not a regression rate.
- **Tests, CI, dependencies and tooling:** 8% of fixes; only 6 fixes were found by a CI failure.

## Open questions

- **Is fresh code getting better?** The study did not measure the defect rate of new code over time; that is
  the real test of the countermeasures. The next study should compare fixes whose introducing commit is
  under 45 days old, per milestone, before and after #2462.
- **Cause classes are one reader's judgement.** A second, independent classification of a sample would show
  how stable the shares are.

## Errata to the study

The study is a point-in-time report and is not edited after merge. These corrections apply to it:

- **Invariant count.** It says 11 of 30 invariants are NOT YET or PARTLY enforced. RFC-0049 counts 12 when
  the one DEFERRED invariant is included.
- **Audit examples cited as issues are PRs:** #1038, #1039, #1041, #1042 and #1044 are the PRs that fixed
  audit issues #842, #843, #846, #847 and #736.

## Retired

None yet.
