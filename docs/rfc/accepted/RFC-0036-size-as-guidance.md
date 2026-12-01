---
doc: rfc
project: ruse
title: "RFC-0036: Function and file size as guidance, not a merge gate"
summary: >
  #1512 made two RA-STRUCT-005 size buckets (functions over 150 lines, files over 1,000 non-test lines)
  `gov ratchet` ceilings, so a size increase failed the build. This RFC retires that gate: the size scan stays
  as an advisory report in `gov check`, RA-STRUCT-005 becomes a review item, and splits go through refactor
  issues. Records D-076.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/parity/ratchet.yaml
  - ../../../spec/review-axes.yaml
  - ../../contributing/size-guidance.md
  - ../../reviews/2026-11-16-v0.2.1.md
---

# RFC-0036: Function and file size as guidance, not a merge gate

- **Status:** accepted: D-076 decided, accepted by the maintainer 2026-12-01 (#2027)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-01

## Premise

The v0.2.1 review cut non-test functions of 200+ lines from 28 to 0, and nothing stopped them from growing
back. #1476 (landed as #1512) added `tools/rusekit/arch/size_scan.py` and two `gov ratchet` buckets for
RA-STRUCT-005:

- `fn_over_150`: non-test functions over 150 lines (ceiling 18 at landing);
- `file_over_1000`: files over 1,000 non-test lines (ceiling 14 at landing).

A bucket above its ceiling failed `gov check`, `verify` and CI. The ceilings could only fall. Raising one
needed a reason in `raised.<bucket>`. The targets (functions under 100 lines, files under 800) were written
in `docs/contributing/size-ceilings.md`.

## What was observed

- The ceilings fell to `fn_over_150: 3` and `file_over_1000: 0`. That is near the floor, so almost any growth
  in an unrelated change fails the gate.
- In v0.2.10 a stacked LSP fix (#1927) had to move a module one commit earlier only to pass
  `file_over_1000` (#2027). The move served the count, not the fix.
- The three functions over 150 lines at the time of this RFC: `plan_cmd` in
  `crates/core/src/editor/planner/mod.rs` (169), `incr_number` in `crates/core/src/editor/planner/edit.rs`
  (161) and `Command::to_line` in `crates/core/src/command/line_form/encode.rs` (153). Whether each holds
  more than one responsibility is a review judgement. The line count does not decide it.

## Options

| Option | What happens | Consequences |
| --- | --- | --- |
| (a) Keep the ratchet | Unchanged. | Unrelated PRs keep stopping at the ceiling. Code keeps being split or moved to fit a number. |
| (b) Raise the ceilings | Higher numbers, still a gate. | Delays the same failure. Each raise needs a reason, which adds ceremony to unrelated PRs. |
| **(c) Advisory report + review item (chosen)** | The ratchet drops both buckets. `gov size_report` lists offenders as warnings in every `gov check` and never fails. RA-STRUCT-005 becomes `method: mixed`. A split goes through its own refactor issue. | Size no longer blocks a merge. Offenders stay visible on every run. A reviewer judges each one by responsibility. |
| (d) Remove the scanner entirely | The bucket, the scanner and its tests are deleted. | No measure is left for reviews or refactor issues. Bringing back the gate would mean rewriting the scanner. |

## Side effects

- Size can grow unchecked between milestone reviews. Mitigations:
  - `gov size_report` lists every offender in each `gov check` and `verify` run;
  - RA-STRUCT-005 is assessed at each milestone review;
  - a function or file worth splitting gets a refactor issue.
- `review_machine_unwired` stays at 136, because RA-STRUCT-005 is now `mixed`, not `machine`.

## Rollback

Re-add `fn_over_150` and `file_over_1000` to `spec/parity/ratchet.yaml` at the then-current counts. Restore
the size wiring in `tools/rusekit/gov/ratchet.py` (the #1512 diff). Set RA-STRUCT-005 back to
`method: machine, automated_by: ratchet`. `size_scan.py` is kept, so this is a small change.
