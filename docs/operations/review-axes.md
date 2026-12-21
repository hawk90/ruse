---
doc: operations-review-axes
project: ruse
title: "Review Axes — the inspection rubric"
summary: >
  How ruse's review-axis catalog works: a machine-checkable list of the dimensions a review should cover,
  tagged by assessment method and priority tier, validated as part of the single verification entry point.
audience: [maintainers, contributors, llm-agents]
status: draft
---

# Review Axes

`spec/review-axes.yaml` is the durable catalog of **what a review of ruse should check** — 566 axes across 20
domains plus a `RUSE` domain of 10 cross-cutting P0 priorities. It captures the *questions* (definitions),
never the *answers*: a point-in-time assessment lives in a dated report under `docs/reviews/`, one per
milestone (see [Cadence](#cadence)).

## Model

- **Method** — each axis is honest about how it can be assessed: `machine` (a tool/test/CI gate decides),
  `llm` (an LLM rubric assesses from the repo), `manual` (human judgement), `mixed`. Only ~24% are
  `machine`; the rest are judgement. This is deliberate — it exposes the **spec-vs-enforcement gap**
  (`RA-RUSE-001`) instead of hiding it.
- **Tier** — `P0` (ruse-critical, the `RUSE` domain — check first) · `P1` core correctness/architecture ·
  `P2` quality · `P3` long-horizon/polish.
- **Inheritance** — a domain sets `default_method`/`default_tier`; an axis overrides only when it differs.
  Adding an axis is one line.
- **Stable IDs** — `RA-<DOMAIN>-NNN`. Never rename or renumber (`RA-LLM-013`). `refs:` cross-link related
  axes; the `RUSE` axes add a sharpened `q:` question and `refs:` into the domains they summarize.

## Tool

`tools/review_axes.py` (reference implementation):

```
python3 tools/review_axes.py                 # validate the catalog (structure + refs); exit 1 on error
python3 tools/review_axes.py --stats         # counts by domain/tier/method + machine-automatable share
python3 tools/review_axes.py --list --tier P0 --domain ARCH --method machine
python3 tools/review_axes.py --json          # fully-resolved catalog as JSON (generated view; not committed)
```

The catalog is validated as part of [`spec-validate`](spec-validate.md) (imported, not shelled out) so
there is a **single verification entry point** (`RA-CICD-002`): `python3 tools/spec-validate.py` reports
`review-axes=<n>` and fails on any duplicate id, bad enum, malformed id, or dangling `ref`. The catalog thus
dogfoods its own rules (`RA-LLM-013/014/015/016`) — the review system reviews itself.

## Running a review

1. Pick a scope — usually **P0 first** (`--list --tier P0`), then the domains relevant to the change.
2. For `machine` axes, wire or run the gate; for `llm`/`manual`, assess against the repo. `gov review_coverage`
   only reports how many `machine` axes have no `automated_by` checker (advisory); `gov ratchet` holds that
   count to a ceiling (`review_machine_unwired`), so it can fall but not rise (#887).
3. Record findings in a **dated report** under `docs/reviews/` (id + verdict + evidence), never back into
   the catalog. Keep the JSON view (`--json`) out of git — regenerate on demand to avoid drift.

## Cadence

One dated report per release milestone, written when the milestone closes (#989):

- **Path:** `docs/reviews/YYYY-MM-DD-vX.Y.Z.md`: the close date and the milestone's version name.
- **Scope:** every P0 axis, plus the axes of the domains the milestone touched most. The report states
  its scope at the top.
- **Content:** each axis gets a verdict (`pass` / `partial` / `fail` / `needs maintainer` /
  `not assessable`) and one line of evidence (file:line, PR, test, or command output). The report also
  has:
  - a summary with counts and the top risks;
  - a milestone summary: what shipped, and what moved to a later milestone and why;
  - follow-ups: a proposed issue for each real gap;
  - a **Hygiene** section (D-089): the end-of-milestone audit (layer B,
    [development-model.md](development-model.md), "Code hygiene in two layers"; RFC-0047 R5): its scope and
    commands, found = fixed + filed + accepted + false positive per step, the test-level table, hotspots and
    pattern candidates. The duplication and test-organisation axes cite it as their evidence.

  Security-relevant findings go to a private advisory, not into the report.
- **Lifecycle:** a report records one point in time and is never edited after it lands. The next
  milestone writes a new one.

Reports so far: [2026-11-08 v0.1.9](../reviews/2026-11-08-v0.1.9.md), the first; [2026-11-16 v0.2.0](../reviews/2026-11-16-v0.2.0.md); [2026-11-16 v0.2.1](../reviews/2026-11-16-v0.2.1.md); [2026-11-23 v0.2.2](../reviews/2026-11-23-v0.2.2.md); [2026-11-24 v0.2.3](../reviews/2026-11-24-v0.2.3.md); [2026-11-28 v0.2.4](../reviews/2026-11-28-v0.2.4.md); [2026-11-28 v0.2.5](../reviews/2026-11-28-v0.2.5.md); [2026-11-28 v0.2.6](../reviews/2026-11-28-v0.2.6.md); [2026-11-29 v0.2.7](../reviews/2026-11-29-v0.2.7.md); [2026-11-29 v0.2.8](../reviews/2026-11-29-v0.2.8.md); [2026-11-30 v0.2.9](../reviews/2026-11-30-v0.2.9.md); [2026-12-01 v0.2.10](../reviews/2026-12-01-v0.2.10.md); [2026-12-07 v0.2.11](../reviews/2026-12-07-v0.2.11.md); [2026-12-08 v0.2.12](../reviews/2026-12-08-v0.2.12.md); [2026-12-11 v0.2.13](../reviews/2026-12-11-v0.2.13.md); [2026-12-13 v0.2.14](../reviews/2026-12-13-v0.2.14.md), the first with a Hygiene section ([RFC-0047](../rfc/accepted/RFC-0047-milestone-hygiene-pass.md), D-089); [2026-12-14 v0.2.15](../reviews/2026-12-14-v0.2.15.md), the first audit by RFC-0047's R2 scope; [2026-12-21 v0.2.16](../reviews/2026-12-21-v0.2.16.md). The undated
[verification.md](../reviews/verification.md) is the design-verification report from before code was
written; it stays as is.

## Per-PR hygiene (layer A, D-089)

Every PR review also reads the PR's new and changed code against RFC-0047's smell
checklist (clean as you code), as one report-only axis added to `spec/review-axes.yaml` (domain `MAINT`, tier P2,
`method: llm`; RFC-0047 Slice 2): new code is free of the catalog's smells, and any litter-pickup sits in its
own `refactor` commit. The reviewer (human or reviewer agent) reads it; the author may note it under the PR
body's Validation section. It is never a required checkbox and never fails a PR.

## Extending

Add an axis: one `{ id, title }` line under the right domain (override `method`/`tier`/add `refs` if
needed). Add a domain: a new block with `id`, `title`, `default_method`, `default_tier`, `axes`. Re-run
`spec-validate` — new ids are checked immediately.
