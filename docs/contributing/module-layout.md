---
doc: module-layout
project: ruse
title: "ruse — Module Layout and Test-File Conventions"
summary: >
  The prescribed source and test layout of crates/core and apps/tui (RFC-0054, D-097): findability is the one
  criterion. A module with children is `foo/mod.rs`; unit tests are inline in a leaf, `foo/tests.rs`, or a
  hub `foo/tests/mod.rs` + `<topic>.rs`; integration tests are one binary per area, `<crate>/tests/<area>.rs`
  over `<crate>/tests/<area>/`. Covers RA-STRUCT-025 and RA-STRUCT-026.
audience: [maintainers, contributors, llm-agents]
status: active
related:
  - README.md
  - size-guidance.md
  - ../operations/testing-and-benchmarks.md
  - ../rfc/accepted/RFC-0054-findable-source-and-test-layout.md
  - ../../spec/review-axes.yaml
---

# ruse — Module Layout and Test-File Conventions

The one criterion is findability. A folder is found by its name, code by its file name, and any file by at
most two path segments (F1). Paths are code. The rules and their reasons are in
[RFC-0054](../rfc/accepted/RFC-0054-findable-source-and-test-layout.md) (D-097); this file is the short form,
and `python3 tools/ruse.py docs check` enforces the path-shaped rules marked **checked**.

## Naming

- N1: a folder is a domain noun with a charter.
- N2: a file is named for one concept and reads as `parent::file`.
- N3: no stutter: a file does not repeat its folder's name.
- N4: no generic names (`util`, `helpers`, `common`, `base`, …); `tests/support/` is the exception.
- N5: test files are named for the behaviour; `_pty` only tells two of one topic apart.
- N6: no two code files share a `parent/file`.
- N7: three siblings that share a `_` token in the same position form a folder; N7 wins over depth.
- A file's name and its main type agree (checked in review).

## Modules

- M1: a module with children is `foo/mod.rs`. **Checked (P1):** no `foo.rs` beside a `foo/` under `src/`.
- M2′: `mod.rs` and `lib.rs` hold declarations and data, and no behaviour (RFC-0054 slice 4; not checked yet).
- M3: a leaf is `foo.rs`.

## Unit tests

- U1: inline in a leaf: `#[cfg(test)] mod tests { use super::*; … }` at the end of the file.
- U2: `foo/tests.rs` in a directory module, declared `#[cfg(test)] mod tests;`.
- U3: a hub, `foo/tests/mod.rs` + `<topic>.rs`; a hub's shared helpers go in a file named for what they are.
- U4: test-only files are under a `tests/` directory or are named `tests.rs`. **Checked (P2):** no
  `*_tests.rs`, `test.rs` or `unit_tests` under `src/`.
- A leaf test module over 300 lines is a split trigger, not a gate.

## Integration tests

- `<crate>/tests/<area>.rs` holds one inline `mod <area> { mod <file>; … }` over the files of
  `<crate>/tests/<area>/`, with the area table of RFC-0054 R3.2 giving each area a charter. The root is
  named for its area, so no `main.rs` repeats; a crate root resolves `mod` relative to `tests/`, so the
  wrapper is what keeps `#[path]` off every member.
- `tests/support/` is the one helper folder; `tests/fixtures/` holds data.
- Integration proptest configs come from `proptest_cases::beside`, so seeds sit beside their file.
  Cross-crate helpers live in core's `tests/support/`.
- **Checked (P3):** `<crate>/tests/` holds only area roots `<area>.rs` with their folder `<area>/`,
  `support/`, `fixtures/`, seed files and the rows below; no `main.rs` anywhere under it.

## Source

The folder tables, with charters, are RFC-0054 R4.1 and R4.2 (`apps/tui/src`) and R4.4 (`crates/core/src`).
A new module, area or crate is placed by them (R4.3).

## Moving files

Use `tools/layout_move.py` with a mapping under `tools/layout_moves/`, never by hand (RFC-0054 R6).

## Exceptions

Permanent rows: path, rule, reason.

| Path | Rule | Reason |
| --- | --- | --- |
| `apps/tui/tests/term_grid_osc_bound.rs` | P3 | installs a counting `#[global_allocator]`, so it is its own binary and runs alone (R3.5) |
| `apps/tui/tests/term_grid_scrollback_heap.rs` | P3 | installs a counting `#[global_allocator]`, so it is its own binary and runs alone (R3.5) |

## Adding a rule

An amendment to D-097, implemented in `tools/rusekit/docs/module_layout.py`. No new guard file.

## Re-measuring

`python3 tools/ruse.py docs check`.
