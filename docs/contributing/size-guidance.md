---
doc: size-guidance
project: ruse
title: "ruse — Function and File Size Guidance"
summary: >
  The size guidance for non-test Rust code (RA-STRUCT-005): aim for functions under 100 lines and files
  under 800 non-test lines. Size is not a merge gate (D-076). `gov size_report` lists functions over 150
  lines and files over 1,000 non-test lines as advisory refactor candidates; a split goes through its own
  refactor issue, along a responsibility.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - README.md
  - module-layout.md
  - ../../spec/review-axes.yaml
  - ../../spec/DECISIONS.md
  - ../reviews/2026-11-16-v0.2.1.md
---

# ruse — Function and File Size Guidance

## Targets

| Unit | Target | Listed as a refactor candidate above |
| --- | --- | --- |
| Function (from its `fn` line to its closing brace) | under 100 lines | 150 lines |
| File (non-test lines) | under 800 lines | 1,000 lines |

The target is what new and refactored code aims for. Neither number blocks a merge (D-076).

## Not a gate

- Size is guidance and a refactor trigger, never a merge gate. A PR is not stopped, and code is not moved or
  split, only to keep a count under a number.
- A split follows a responsibility. It is refactoring work and runs through its own issue, one per file or
  function, not inside an unrelated fix or feature.
- RA-STRUCT-005 ("Module size") is a review item (`method: mixed` in
  [`spec/review-axes.yaml`](../../spec/review-axes.yaml)): the report gives the numbers, and a reviewer
  judges whether a long function or file hides more than one responsibility.

## The advisory report

- `python3 tools/ruse.py gov size_report` (part of `gov check` and `verify`) lists every function over
  150 lines and every file over 1,000 non-test lines as a warning (`path:line name size`). It always
  passes.
- When a listed function or file should be split, file a refactor issue for it. When a change makes code
  cross a threshold, say why in the PR, or file the refactor issue.

## What is measured

- Non-test `.rs` files under `crates/` and `apps/`. Files under a `tests/` or `benches/` directory, and
  files named `tests.rs`, `test.rs` or `*_tests.rs`, are skipped.
- Lines of a `#[cfg(test)]` module do not count toward the file, and its functions are not measured.
- Comments, strings and char literals are blanked first, so a brace inside them does not move a function's
  end.
- The scanner is `tools/rusekit/arch/size_scan.py`.

## Allowed above the target

- **Exhaustive dispatches** whose length is their variant list: one `match` over an enum with one short
  arm per variant. Splitting it would hide the exhaustiveness check, not reduce complexity. The report
  still lists it.
- **Data tables** are left out of the report by name, with a reason, in `EXEMPT_FILES` / `EXEMPT_FNS` of
  the scanner: `crates/core/src/chars/case_tables.rs` (generated case tables), `apps/tui/src/input/options/set/table.rs`
  (the `:set` option table), `crates/core/src/editor/ex_cmd/tests/samples.rs` (the Ex sample table) and
  `EmacsProfile::new` in `apps/tui/src/input/emacs.rs` (the Emacs binding table).
