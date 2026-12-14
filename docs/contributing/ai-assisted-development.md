---
doc: ai-assisted-development
project: ruse
title: "ruse — AI-Assisted Development Policy"
summary: >
  ruse's tool-agnostic AI policy. ruse uses AI-assisted development actively, but NO specific AI tool is
  required to contribute. AI use is optional; the PR author understands and is responsible for every change;
  AI output is never test evidence or design rationale; unverified generated code is not merged. Contributors
  disclose significant AI assistance in the PR (scope, not full logs), never feed private code/credentials/PII
  to a tool, and own license/provenance. Includes the PR-template "AI assistance" block.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - README.md
  - change-paths.md
  - ../operations/definition-of-done.md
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

## Diagnose, don't re-delegate

When something fails — a test, a build, a subtle bug — **diagnose the failure yourself** rather than
repeatedly handing the unexplained failure back to an AI agent and hoping. Understanding the root cause is
the contribution; loops of "try again" without comprehension produce code the author cannot stand behind,
which by the rules above cannot be merged.
