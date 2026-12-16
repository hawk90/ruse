---
doc: ai-assisted-development
project: ruse
title: "ruse — AI-Assisted Development Policy"
summary: >
  ruse's tool-agnostic AI policy. ruse uses AI-assisted development actively, but NO specific AI tool is
  required to contribute. AI use is optional; the PR author understands and is responsible for every change;
  AI output is never test evidence or design rationale; unverified generated code is not merged. Contributors
  disclose significant AI assistance in the PR (scope, not full logs), never feed private code/credentials/PII
  to a tool, and own license/provenance. Includes the PR-template "AI assistance" block, the working rules
  for fixes ("fix the rule, not the reproducer") and the harness rules for agent-run work (rule-first briefs,
  a probe for every low-rated or untested correctness finding and an issue plus a PR-body line for every
  deferral, a machine load cap, a per-round review log).
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - README.md
  - change-paths.md
  - ../operations/definition-of-done.md
  - ai-failure-modes.md
  - ../reviews/2026-12-15-fix-root-causes.md
  - ../reviews/2026-12-17-root-cause-reinvestigation.md
---

# AI-Assisted Development Policy

> **ruse uses AI-assisted development actively, but NO specific AI tool is required to contribute.**

This policy is deliberately **tool-agnostic**. It does not endorse, require, or forbid any particular AI
tool. It governs *responsibility and evidence* — not which keys you press.

## Rules

- **AI use is optional.** Contributing without any AI tool is fully supported and equally welcome.
- **The PR author understands and is responsible for every change** in the PR, regardless of how it was
  produced.
- **AI output is not test evidence or design rationale.** A passing claim from a model proves nothing; only
  real tests, benchmarks, and reasoning in the PR/spec count (see
  [../operations/definition-of-done.md](../operations/definition-of-done.md)).
- **Unverified generated code is not merged.** If the author cannot explain and has not verified it, it does
  not land.
- **Disclose significant AI assistance scope in the PR** using the block below. **Full prompt/conversation
  logs are not required** — scope is.
- **Never input private code, credentials, or PII to an AI tool.**
- **The author owns license and provenance responsibility** for any AI-assisted contribution.

> **AI may multiply implementation capacity; it does not replace engineering judgment.**

## What actually matters

The goal is not to police *whether* AI was used. The questions that gate a merge are:

1. **Who decided the design?** (A human contributor must own the design decision.)
2. **Can the author explain the code?** (If you cannot explain it, it is not ready.)
3. **How was it verified?** (Concrete evidence, not a model's assurance.)

## PR-template "AI assistance" block

Include this block in every PR. Pick one disclosure line and fill the fields if applicable. `ruse pr check`
(the `change-policy` job) fails a PR body that ticks neither line or both; Renovate and Dependabot are exempt
(#2266).

```markdown
### AI assistance
- [ ] No significant AI assistance
- [ ] AI-assisted
  - Tool:            <tool / model, or "unspecified">
  - Scope:           <what the AI helped with — e.g. drafting tests, refactor, boilerplate>
  - Human verification performed: <how you verified — tests run, manual review, reasoning checked>
```

## Fix the rule, not the reproducer

A study of every `fix` commit from 2026-11-01 to 2026-12-14
([../reviews/2026-12-15-fix-root-causes.md](../reviews/2026-12-15-fix-root-causes.md), #2462) found two
causes that come from how agents work, beside the design cause (invariants written in docs but enforced
nowhere). The living catalog of these failure modes is [ai-failure-modes.md](ai-failure-modes.md):

- **Fixes scoped to the reproducer.** The next fix in a burst corrects the previous one, and the general
  rule surfaces only in a later PR of the chain (#1864: "every child … not only the PTY"). About 15% of
  fixes repaired an earlier, incomplete fix.
- **Tests at the author's layer.** Later fixes had to add oracle fixtures or PTY tests because the first
  test sat where the code was written, not where the bug lived (#602, #604); others pinned the wrong
  claim (#749).

A blind re-investigation on five axes
([../reviews/2026-12-17-root-cause-reinvestigation.md](../reviews/2026-12-17-root-cause-reinvestigation.md),
#2492) found the code itself not sloppy, the parity and terminal bar the largest share of fixes (40-50%),
design 20-30%, and the process the root (inferred, not measured as a share). It moved part of the
reproducer scoping from the author to **the brief** (9 of 17 sampled fix briefs never ask for other sites;
38 of 114 briefs fence files off), and measured the review loop: the strongest layer, but later rounds are mostly
regressions made by the previous round's fix, most traced escapes were findings rated low or deferred, and
the machine ran at a median load of ~87 on 12 cores. The [harness rules](#how-agent-work-is-run) below
answer those.

So every fix, by a person or an agent, follows these rules. They are review practices, not gates
(RFC-0047 R8, D-076): nothing here fails a PR, and no kill rate or count is a target.

1. **Find every site of the rule.** Before fixing one call site, search for every other site of the same
   rule (the same check, the same conversion, the same lifecycle step). Fix the rule; a fix that covers
   only the reproducer names the sites it leaves and why.
2. **Name the invariant.** Say which invariant the bug broke (an `INV-*` in
   [../invariants/reference-invariants.md](../invariants/reference-invariants.md), or a rule stated in the
   PR). If nothing in the code enforces it (a type, a single entry point, an assertion, a guard test),
   the PR enforces it or files that work in the current or next milestone.
3. **Test where the bug lives.** A behaviour the user sees gets a PTY or oracle test; a cross-component
   rule gets a test through the coordinator, not the engine alone. The author shows that the new test
   fails on a mutant of the fixed logic (a hand edit, or `cargo mutants` on the changed lines), not only
   on the old code.
4. **Evidence with every done-claim.** A `status: done`, a "no X is lost" in a `D-*`, or a doc stating
   behaviour lands with the test or measurement that shows it, in the same PR.
5. **Reviewers check 1-4.** The reviewer reruns or varies the author's mutant when the tests look like
   they only confirm the implementation, and reports the result in the review.

## How agent work is run

Adopted by the maintainer on 2026-12-17 (#2501) from the re-investigation's ranked changes (its ranks 1, 2,
3 with the suite half of rank 4, and 6; the whole-diff re-review is not adopted). They apply when a lead
agent briefs author and reviewer agents, and to a person doing the same.
Like the rules above they are practices, not gates (RFC-0047 R8, D-076): no check fails a PR on them.
Failure modes they answer: [P1, P7, P8, P9](ai-failure-modes.md).

1. **Rule-first briefs.** The lead's brief states the rule being applied and its full scope (which
   checks, conversions or lifecycle steps it covers), not only the reproducer or a case list. Before
   editing, the author lists every site of the rule (by grep, by type, by caller), **including sites in files
   fenced off for other agents**, and sends the list with its work; a fenced site goes back to the lead, who
   resolves it (widens the fence, sequences the work, or files it). The reviewer checks the list against
   its own search, and a site missing from it is a missed-site finding. Asking is not sufficient alone
   (#2163 asked and still missed a site, #2292), which is why the reviewer checks.
2. **Severity and deferral.** A correctness finding rated low, or suspected but not tested, gets a probe
   (a test or a run that would show it, written by the author or run by the reviewer) before the reviewer
   says READY. The probe either confirms it (fix it, or defer it as below) or refutes it (record the
   refutation in the review log). A deferred finding needs an issue in the current or next milestone and
   a line naming that issue in a `### Follow-ups` section of the PR body (a convention; #2464, open, would
   have `pr check` warn on an item with no issue number). A deferral without both is not a deferral; the
   finding is open.
3. **Machine load cap.** At most **two agents run cargo build or test at once** on one machine, whatever
   else runs; the others wait for a slot. Each running agent bounds its parallelism to half the cores:
   `CARGO_BUILD_JOBS` and `RUST_TEST_THREADS` at most `ncpu / 2` (6 on a 12-core machine). The pre-push
   `ruse verify --full` counts as a build. The lead schedules the slots. In exchange, briefs no longer
   forbid suites for load: **each fix round runs the affected suites** (the crate's tests, and the
   PTY, oracle or integration suites of the touched area) before it goes back to review, and the author
   reports what it ran. The cap does not fix timing-fragile tests: PTY timing flakes occurred even at
   load 8-10.
4. **Per-round review log.** Each review round leaves one structured record in the PR body, under a
   `### Review log` heading: one row per finding, with the round, the finding, its kind, its severity
   and the outcome (fixed, with the commit; deferred, with the issue number; or refuted, with the probe).
   Each round also leaves a verdict line above its rows:
   `Round N: READY | NOT READY (reviewer: <agent/person>)`. A round with no findings records only that line.
   Kinds:
   - **COR**, correctness: the code does the wrong thing;
   - **MS**, missed site: another site of the same rule is not covered;
   - **RG**, regression from the previous round: a defect introduced by an earlier round's fix;
   - **TG**, test gap: the behaviour is right but no test would catch it breaking;
   - **DOC**, doc: a doc, comment, spec status or claim that disagrees with the code.

   Severity is the reviewer's rating (high, medium, low). The log is the measurement for rules 1-3: a later
   study reads it instead of mining session transcripts.

   ```markdown
   ### Review log
   Round 1: NOT READY (reviewer: independent review agent)
   | Round | Finding | Kind | Severity | Outcome |
   | --- | --- | --- | --- | --- |
   | 1 | `foo` misses the tab case | COR | medium | fixed in 1a2b3c4 |

   Round 2: NOT READY (reviewer: independent review agent)
   | Round | Finding | Kind | Severity | Outcome |
   | --- | --- | --- | --- | --- |
   | 2 | the round-1 fix breaks `bar` | RG | high | fixed in 5d6e7f8 |

   Round 3: READY (reviewer: independent review agent)
   ```

## Diagnose, don't re-delegate

When something fails — a test, a build, a subtle bug — **diagnose the failure yourself** rather than
repeatedly handing the unexplained failure back to an AI agent and hoping. Understanding the root cause is
the contribution; loops of "try again" without comprehension produce code the author cannot stand behind,
which by the rules above cannot be merged.
