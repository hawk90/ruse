---
doc: rfc
project: ruse
title: "RFC-0054: A findable source and test layout"
summary: >
  The tree is hard to search: 53 entries at the top of `apps/tui/src`, 42 at the top of `crates/core/src`,
  115 flat integration-test files, two module forms and three unit-test forms. This RFC makes findability the
  one criterion of the layout and treats paths as code: a folder is found by its name, code by its file name,
  and any file by at most two path segments. It prescribes `foo/mod.rs` holding declarations and data but no
  behaviour, two unit-test forms, one test binary per area, domain folders with charters, naming rules N1-N7,
  and one evolved checker as the enforcement. It gets there by scripted moves (`git mv` plus a derived rewrite)
  driven by one mapping file per slice. Accepted 2026-12-26 by the maintainer (D-097), with Q1-Q20 resolved
  under delegation; implementation is tracked in #2819 (slices #2820-#2830). Amends D-096's rejection of merged
  test binaries.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../contributing/module-layout.md
  - ../../contributing/size-guidance.md
  - ../../operations/github-workflow.md
  - ../../operations/testing-and-benchmarks.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/architecture.yaml
  - ../../../tools/rusekit/docs/module_layout.py
  - ../../../tools/rusekit/gov/proptest_seeds.py
  - RFC-0053-workspace-tests-under-nextest.md
  - RFC-0036-size-as-guidance.md
---

# RFC-0054: A findable source and test layout

- **Status:** accepted 2026-12-26 by the maintainer, after four independent review rounds (READY in round 4).
  - The maintainer delegated every open question, and made their own calls on M2′, on `highlight` and
    `syntax/`, on the test-support crate and on the move method.
  - Q1-Q20 are resolved in [§ Resolved questions](#resolved-questions).
  - D-097 is `decided`, and D-096 carries the "Amended 2026-12-26" bullet (R3.6).
- **Implementation:** tracking issue #2819. Slices: 0(a) #2820, 0(b) #2821, 0(c) #2822, 0(d) #2823,
  0(e) #2824, 1 #2825, 2 #2826, 3 #2827, 3b #2828, 4 #2829, 5 #2830.
- **Author(s):** Claude Opus 5.5, for maintainer review.
- **Created:** 2026-12-26.
- **Decision link:** D-097 (decided).
- **Measured at:** `28e1a8f0` (`main`, 2026-12-26). `45f8a34f` (#2814), on `main` since, adds and deletes no
  file.

<!-- Hard-to-reverse: the layout is the module path every `use`, grep, stack trace, quarantine key, spec
     `verify:` path and test name carries. Moving it touches most files once, and every open branch
     conflicts with it. Undoing it costs the same again. -->

<!-- Paths: a path written in full (`apps/…`, `crates/…`) exists today. A proposed path is written
     crate-relative (`src/platform/pty/`, `tests/lsp.rs`) and does not exist yet. -->

## Summary

The maintainer's problem: "finding folders and finding code are both hard. The flat layout is unbearable."
Breakage during the move is accepted. This RFC sets one criterion for the layout, **findability**, and
derives every rule from it.

0. **Paths are code (R0).**
   - `src/platform/pty/spawn.rs` is `crate::platform::pty::spawn` in every `use`, grep and stack trace.
   - Folder and file names follow naming rules N1-N7. N7 says that three siblings sharing a name token form
     a folder. It is checkable, and it is also how the tree grows.
   - The acceptance criterion F1: every file is found by a fuzzy finder with at most two path segments
     (`pty spawn`).
1. **Module form (R1).**
   - A module with children is `foo/mod.rs`. Under M2′ it holds declarations and data definitions, and **no
     behaviour**.
   - Behaviour lives in named child files, which keep access to the parent's private fields.
   - A leaf stays one `foo.rs`.
   - The checker enforces the form by path. clippy's `self_named_module_files` is switched on per crate once
     that crate is clean, as a second guard.
2. **Unit tests (R2).**
   - There are two forms: inline in a leaf, or `foo/tests.rs` (or a hub `foo/tests/mod.rs` + `<topic>.rs`)
     in a directory module.
   - The 78 `*_tests.rs` files and the `input/unit_tests` hub are renamed.
3. **Integration tests (R3).**
   - There is one binary per area: `tests/<area>.rs` wraps the files of `tests/<area>/` in `mod <area> {}`. 115 targets become 14
     binaries, and 11 become 5.
   - An area takes its source folder's name where one exists.
   - The shared proptest config (`proptest_cases`, kept in core) keeps seed files beside each test.
   - Every site that keys on a test, binary or path name is listed (R7).
   - Self-re-running tests are fixed first, in their own PR.
   - This lands after RFC-0053's switch to nextest.
4. **Source top level (R4).**
   - `apps/tui/src` goes from 53 entries to 18: 14 folders with charters, plus 4 files.
   - Every folder that would exceed 20 entries gets a second-level table.
   - `crates/core/src` goes from 42 entries to 14.
   - The folders are domains, not a dependency layering. A warn-only folder back-edge tally in
     `ruse arch deps` is the trigger for a later layering or crate split.
5. **Enforcement (R5).**
   - `module_layout.py` evolves into "a file outside an allowed place is an error". Its exceptions are
     generated per-file rows with a measured ceiling, and they fail on growth.
   - The seed rule extends the existing `gov proptest_seeds`.
   - No other new guard is added. A new rule kind amends D-097.
6. **Mechanics (R6).**
   - Fix-the-rule PRs come first.
   - Each slice is one mapping file (`old → new`). A tested script (`tools/layout_move.py`) runs `git mv`
     row by row, derives the module-path map, writes the new `mod` declarations, cuts inline tests out, and
     rewrites every reference.
   - `cargo check` finds the residue, which is fixed by hand.
   - Each move PR has two commits: a content-identical rename, then the mechanical fixes.
   - When `main` moves, the script is re-run, not rebased.
   - Rollback is a revert.

## Motivation / Problem

### What the tree looks like today

Measured at `28e1a8f0`; the commands are in [§ Evidence](#evidence-and-re-measuring).

| Measure | Value |
| --- | --- |
| Entries at the top of `apps/tui/src` | 53 (34 `.rs` files, 19 directories; 40 modules plus `lib.rs`, `main.rs`) |
| Entries at the top of `crates/core/src` | 42 (33 `.rs` files, 9 directories; 37 modules plus `lib.rs`) |
| Integration-test targets | 126: 115 `apps/tui/tests/*.rs` (the folder has 122 entries with helpers, fixtures and seed files), 11 `crates/core/tests/*.rs` |
| Test binaries in `cargo test --workspace` | 129 (the 126, plus the two lib unit-test binaries and the `ruse` bin) |
| Module directories under `src/` | 87: 16 `x/mod.rs` and 71 `x.rs` + `x/` (16 in `crates/core`, 55 in `apps/tui`; 4 of the 71 test-only) |
| `mod.rs` files in the repo | 19: the 16 above plus 3 integration-test helpers (`support/`, `source_scan/`, `parity_ratchet/`) |
| Directory-module files with behaviour (`fn`, `impl`, macro) outside test items | 79 of 87 |
| Unit-test forms | 159 files with an inline `mod tests { … }`, 38 `tests.rs`, 78 `*_tests.rs` (36 beside the module, 42 under a hub), hubs named `tests` (3) and `unit_tests` (1) |
| `.rs` files under the two `src/` trees | 576, at most 4 directories below `src/`: 5 path segments with the file (11 files) |

**Why the tree is this way.**
- `module-layout.md` was written as a description, not a prescription (#1689).
  - It records the majority form, `x.rs` + `x/`, which is the form the Rust book uses.
  - It forbids moving the 16 older `x/mod.rs` directories "so the history of the file is not churned for
    layout alone" (L2).
- Integration tests are flat because Cargo builds each `tests/*.rs` as its own target.
- RFC-0053 rejected merging the test binaries (its option c) on run-time and isolation grounds, not on
  findability.
- Top-level modules were added one feature at a time, and no rule said where a new module goes or when
  siblings become a folder. For example, F-011 added `pty`, `term_grid` and `term_buffer`, and F-031 added
  `graphics`, `image_files`, `image_format` and `org`.

**What it costs.**
- **Folders are not found by name.** `apps/tui/src` lists seven entries across three domains (the host
  terminal, the `:terminal` emulator and the OS pseudo-terminal): `pty.rs`, `pty/`, `term_grid.rs`,
  `term_grid/`, `term_buffer.rs`, `term_buffer/` and `terminal/`.
- **Code is not found by file name.** `apps/tui/src/app/lsp_coordinator.rs` holds 4846 lines of code and
  inline tests, beside a directory of 13 children. A module's code sits outside the folder that holds its
  children.
- **Ownership is hidden behind a name.** The tree-sitter parse tree is owned by `highlight`
  (`CachedHighlight`), and the indent engine reaches it through `CachedHighlight::tree`.
- **Tests are not found by what they test.**
  - 49 of 115 integration files start with `pty_`, which names the harness, not the behaviour.
  - Unit tests come in three forms.
- **The second level is flat too.**
  - `apps/tui/src/input` has 36 module stems, `app/session` 27, `ui` 23 and `app` 21.
  - `ui` holds ten `*_picker.rs` files side by side.

### Why now

- The maintainer asked for it and accepted the breakage.
- RFC-0053's nextest switch (slice 2) runs each test in its own process, whatever binary it is in. That
  removes the main cost RFC-0053 found in merging the binaries (R3.5).
- The tree grows by about 15 files a milestone. Each file added under the old rules is one more to move.

## R0. Paths are code

**The path is the module path.**
- `src/platform/pty/spawn.rs` is `crate::platform::pty::spawn` in every `use`, grep, stack trace and test
  name.
- `tests/lsp/cancel.rs` is the test module `cancel` in the binary `lsp`. That is what nextest prints, what the
  quarantine list keys on, and what a spec `verify:` line cites.

So folder and file names follow the same naming rules as identifiers, and review treats a rename like an API
rename.

### Naming rules

| # | Rule | Check |
| --- | --- | --- |
| N1 | A folder is a domain noun (`pty`, `lsp`, `persist`, `vterm`) with a one-line charter: what belongs in it, and what does not (R4). | review; the charter is a table row |
| N2 | A file is named for the one concept or type it holds, and reads correctly as `parent::file` (`pty::spawn`, `journal::writer`, `vterm::grid`). | review |
| N3 | No stutter: a file does not repeat its folder's name. `pty/pty_spawn.rs` becomes `pty/spawn.rs`; `format/format_lines.rs` becomes `format/lines.rs`. | checker P5: a stem that starts with `<parent>_` or ends with `_<parent>` |
| N4 | No generic names: `util`, `utils`, `misc`, `common`, `helpers`, `helper`, `stuff`, `impl`, `base`, `shared`. The one exception is `support/` under `<crate>/tests/`, whose role is defined (R3.3). | checker P5: a fixed list |
| N5 | A test file is named for the behaviour it covers (`cancel.rs`, `torn_write.rs`), never by a number or a harness. The harness appears only as the suffix `_pty`, to tell two files of one topic apart (`completion.rs` runs headless, `completion_pty.rs` runs the real binary). | review; `*_tests.rs` is a P2 error |
| N6 | Two code files of one crate do not share their last two segments (`parent/file`). A shared basename with a different parent is fine (`lsp/client.rs`, `remote/client.rs`). | checker P5 |
| N7 | **Three or more siblings whose stems share the same `_` token in the same position (all first, or all last) form a folder named for the token, and drop it from their names.** A one-token stem counts for both positions (`ex` joins `ex_cmd`; `picker` joins `*_picker`). A `_pty` (N5) or `_tests` suffix is set aside before the last token is read, and `tests` never counts. | checker P5 |

**N7 is the extension rule.**
- A third `*_picker.rs` is the signal to make `picker/`. No reviewer has to judge it; the checker names the
  group.
- Groups that share no token are review calls under N1. An example is the `:set` option files in `input`
  (R4.2).

**A file's name and its contents agree.** When a file's main type is `Grid`, the file is `grid.rs`
(`vterm::grid::Grid`).
- This stays a **review rule**.
- A check was measured and would be too noisy. Of the 440 non-test code files, 228 declare a public
  `struct`, `enum` or `trait`.
- Only 112 of those have such a type whose snake-case name contains the file stem as the whole name, a prefix
  or a suffix. A check would flag the other 116.

### F1: the acceptance criterion

**Every file is found with at most two path segments typed into a fuzzy finder** (`pty spawn`, `lsp cancel`,
`window folds`). Every row of the R3 and R4 tables is checked against F1:
- M2′ puts no behaviour in a `mod.rs`.
- N3 and N4 keep each segment informative.
- N6 keeps the last two segments unique for code files.
- A test topic file is found by its module plus its topic (`editor registers`).
- Depth stays at most 4 directories below `src/` (5 segments with the file), as it is today. N7 wins over this
  guidance: a group N7 forms is made even where it adds a level, and a group that would pass the limit is
  split by content instead.

### Violations today, and where they are renamed

Measured over `crates/core` and `apps/tui` (`src/`, `tests/`, `benches/`):

| Rule | Violations | Renamed in |
| --- | --- | --- |
| N3 (in `src/`) | 2: `crates/core/src/editor/format/internal_format.rs` → `format/internal.rs`, `crates/core/src/editor/format/format_lines.rs` → `format/lines.rs` | the `crates/core` PR |
| N3 that a move creates | in `apps/tui/tests`: 49 `pty_*`, 7 `vim_*`, 6 `term_grid_*`, 4 `file_*`, 3 `screen_*`, 3 `no_*`, 3 `agent_*`, and 2 each of `trace_*`, `set_*`, `session_*`, `journal_*`, `emacs_*` (table R3.2) | each test-area PR |
| N3 in `*_tests.rs` under a hub (`tests/registers_tests.rs`) | 42 | the module's area PR |
| N4 | 2: `apps/tui/src/input/feed_normal/base.rs` (holds `base_grammar`, the per-family router) → `feed/normal/grammar.rs`; `apps/tui/src/app/session/ex_helpers.rs` → `session/ex_line/report.rs`, named for what it holds (the shared line-count report and `:r` text; amended 2026-12-26, R4.2) | the `input` and `app` PRs |
| N5 | 78 `*_tests.rs`; the hub `apps/tui/src/input/unit_tests` → `input/tests/` | the module's area PR |
| N6 | 2 pairs, both test files (`lsp/writer/tests.rs` and `persist/journal/writer/tests.rs`; `editor/tests/registers_tests.rs` and `workspace/tests/registers_tests.rs`); F1's module-plus-topic rule covers them | none |
| N7 | 8 groups (R4.2) | the folder's area PR |

Renames are moves. They go in the same move PRs as the folder changes (R6).

## R1. Module form: `foo/mod.rs`, with no behaviour in it

**M1. A module with children is `foo/mod.rs` + `foo/<child>.rs`.**
- **The checker owns M1 (P1).** It checks by path, with exact per-file ratchet rows (R5).
- **clippy's `self_named_module_files` comes later, per crate.** It exists in the pinned toolchain:
  `cargo clippy --explain self_named_module_files` reads "Checks that module layout uses only `mod.rs`
  files". It cannot be the primary guard, for two reasons:
  - It is emitted from `check_crate`, so the only `allow` is crate-wide. A ratchet of not-yet-moved modules
    cannot be expressed in it.
  - It matches folder names across the crate. A `#[path]` include under `tests/support/` gives it a `tests`
    folder, so it can then report a `tests.rs` elsewhere in the crate.
- **When it is turned on.** In a crate's `[lints.clippy]`, once that crate has no `x.rs` + `x/` left: after
  slice 3 for `apps/tui`, after slice 5 for `crates/core`. If its `#[path]` false positive shows up then, it
  stays off, and P1 alone owns M1.
- **Why it is then a second guard, not a duplicate.**
  - P1 sees files on disk, including an orphan `.rs` that no `mod` declares.
  - clippy sees what the compiler loaded, including `cfg`'d and `#[path]` modules.
  - It costs no code.

**M2′. A `mod.rs` holds declarations and data, and no behaviour.**

It may contain:
- inner doc comments (`//!`) and comments;
- attributes;
- `mod` declarations without a body;
- `use` and `pub use`;
- data definitions: `struct`, `enum`, `union`, `type`, `const`, `static`, and `trait` declarations whose
  items are signatures only.

It may not contain:
- `fn`, `impl`, `macro_rules!`, or a macro invocation (`include!` included);
- an inline `mod x { … }`, so no inline test module either;
- a trait default method body.

`lib.rs` follows the same rule. `main.rs` holds `fn main` and nothing else.

- **Why data stays and behaviour goes.**
  - A child module sees its parent's private items. So an `impl Foo` in `foo/ops.rs` reads `Foo`'s private
    fields without `pub(super)`.
  - This is the split used in the v0.2.1 SRP splits (#1349-#1356): child modules, not sibling files.
  - Moving the types out too (M2) would make fields `pub(super)` across siblings, which is the leakage
    rejected on 2026-08-19.
- **What it costs, measured.**
  - The behaviour in the 79 module files is about 25 300 lines: the brace-depth extent of their top-level
    `fn`, `impl` and macro items.
  - Under M2, about 42 100 non-test lines would move.
- **How it is checked: by statement, not by line start.**
  - Comments, strings and test items are blanked first (`rust_discipline.strip_comments_strings`,
    `source_scan.blank_test_items`).
  - Each top-level item is then read up to its `;` or matching `}`.
  - So `#[inline] fn f() {}` on one line, and an inline `mod x {}`, are both caught.
- **Public paths are kept.** A public item that moves to a child is re-exported from the `mod.rs` it left
  (`pub use ops::replay;`), so its path does not change.
- **A `macro_rules!` used by children through textual scope** moves to a child, and is re-exported with
  `pub(crate) use name;`.

**M3. A leaf module stays one file, `foo.rs`.** It becomes a directory only when it gets a child. A test file
counts as a child (R2).

| | `foo/mod.rs` + M2′ (chosen) | `foo.rs` + `foo/` (`mod_module_files`) | `foo/mod.rs` with code |
| --- | --- | --- | --- |
| The folder is the whole module | yes: one entry, one move | no: two entries, two moves | yes |
| Behaviour found by file name | yes | yes | no: it sits in files all named `mod.rs` |
| Moves | 71 directory renames, plus the behaviour of 79 module files into named children | 16 renames | 71 |
| Privacy | kept (data stays in the parent) | kept | kept |

- **For:** the folder is the unit of search, review and move, and `mod.rs` becomes a table of contents plus
  the types.
- **Against:**
  - It goes against the form most Rust code uses today.
  - Extracting about 25 300 lines is a refactor, not a move (slice 4).

## R2. Unit tests: two forms

- **U1. A leaf file keeps its tests inline:** `#[cfg(test)] mod tests { use super::*; … }`, at the end of the
  file, whatever their size.
- **U2. A directory module keeps them out of line:** `foo/tests.rs`, declared by `#[cfg(test)] mod tests;`.
- **U3. Tests that split by topic go in a hub:**
  - `foo/tests/mod.rs` (under M2′) plus `foo/tests/<topic>.rs`, as in `editor/tests/registers.rs`;
  - a hub's shared helpers go in a file named for what they are (`decode/tests/pristine.rs`);
  - a hub is due when a `tests.rs` covers two topics or passes about 500 lines (guidance).
- **U4. Test-only files live under a `tests/` directory or are named `tests.rs`.** That is the whole test-path
  rule.

**The threshold is the module split, not the test size.**
- Moving a leaf's tests out turns the leaf into a directory, and M2′ then sends its behaviour to a named child
  too.
- So a leaf whose inline test module passes 300 lines, or outgrows its code, is a **refactor trigger** to
  split the module. It is not a gate (RFC-0036, D-076).
- 25 leaves are over 300 today. The largest are `apps/tui/src/lsp/client.rs` (1358),
  `apps/tui/src/app/lsp_coordinator/diagnostics.rs` (951) and `apps/tui/src/lsp/protocol.rs` (948).

**What moves:**
- The 17 directory modules that have an inline test module move it to `foo/tests.rs`.
- The 36 `<topic>_tests.rs` files that sit beside a module go to `foo/tests/<topic>.rs`.
- The 42 that sit under a hub drop the suffix.
- `input/unit_tests` becomes `input/tests/`.
- Three test-only files with other names move under their module's `tests/`:
  - `apps/tui/src/input/keymap_check.rs`;
  - `apps/tui/src/persist/atomic/fault.rs`;
  - `crates/core/src/editor/ex_cmd/samples.rs`, which stays `pub(crate)` for `command/tests.rs`.
- The 38 `tests.rs` basenames are accepted, because F1 finds them as `<module> tests`.

**The test-path predicate.** Eight sites decide by path whether a file is test code. U4 reduces them to one
rule: a `tests` path segment, or a file named `tests.rs`.
- The `*_tests.rs` clauses stay until the last such file is renamed, and are removed in that PR.
- Guard self-tests that encode the old rule are flagged for hand review, not rewritten blindly:
  - `no_unregistered_threads.rs:292` uses `"apps/tui/src/pty/lifecycle_tests.rs"` as a test-file example. The
    string pass would rewrite it to `…/pty/tests/lifecycle.rs`, which is still a test file under the new rule,
    but the self-test then checks the new predicate instead of the suffix.
  - `lsp_raw_boundary.rs:132` uses `new_tests.rs`, a planted name that exists only to hit the suffix clause.
  - **The rule:** the move script lists every string it rewrites inside a guard's own self-tests, and the PR
    body reviews each one.
- P2 refuses any new `*_tests.rs`.

| Site | Today | After U4 |
| --- | --- | --- |
| `tools/rusekit/arch/size_scan.py:48` | a `tests`/`benches` segment, `tests.rs`, `test.rs`, `*_tests.rs` | a segment or `tests.rs` |
| `tools/rusekit/arch/source_scan.py` `_TEST_FILE` | `tests.rs`, `*_tests.rs` | `tests.rs` or a `tests/` segment |
| `tools/rusekit/arch/exemptions.py:123, 217-238` (`test_name_errors`) | reuses `_TEST_FILE` | **widens with it.** The INV exemption check then trusts every file under a `src/**/tests/` directory as test code. Its trust gate (a file skipped by name must be declared under a test `cfg`) reuses the same regex, so it widens too. The PR that widens it plants a production file under `src/x/tests/` and shows that the check rejects it |
| `tools/dupfind/src/main.rs:381` (`--tests`, #2813) | `tests.rs`, `*_tests.rs`, a `tests` segment | a segment or `tests.rs` |
| `tools/rusekit/gov/design_code.py:167` | skips `/tests/` and `*_test.rs` | unchanged. Hub topic files are skipped as non-design surface, which is the intent |
| `apps/tui/tests/debug_hook_guards.rs:232` | `/tests/` or `is_test_file` | the same predicate |
| `apps/tui/tests/no_process_ids.rs:166` | a `tests` component | unchanged |
| `apps/tui/tests/source_scan/mod.rs:374-377` `is_test_file` (users: `lsp_raw_boundary.rs:67`, `no_unregistered_threads.rs:106`) | `tests.rs` or `*_tests.rs`; no `tests/` segment | a `tests` segment or `tests.rs`, in slice 2. Without the change, the INV guards would scan hub topic files as production code: after U3 those files lose the suffix, and they carry no `#[cfg(test)]` of their own |

## R3. Integration tests: one binary per area

### R3.1 The form

- **Layout.** The area root `<crate>/tests/<area>.rs` holds one inline module named for the area,
  `mod <area> { mod <file>; … }`, whose children resolve to the files of `<crate>/tests/<area>/`. Cargo
  auto-discovers the root as the target `<area>` and treats no file under `tests/<area>/` as a target, so no
  `[[test]]` table is needed.
  - **Why `<area>.rs`, not `<area>/main.rs` (amended 2026-12-26, D-097):** the root is named for its area;
    no repeated `main.rs`. Fourteen files all named `main.rs` would repeat the findability problem R1 removes.
  - **Why the inline wrapper:** a crate root resolves `mod <file>;` relative to `tests/`, not `tests/<area>/`,
    so without it every member would need its own `#[path]`. The children of an inline `mod <area> {}`
    resolve under `tests/<area>/`, with no `#[path]`. A group inside an area (`cmdline/set/`) is a plain
    `mod set;` there.
  - `support` and `source_scan` sit beside the roots, so the roots declare them, outside the wrapper, with
    a plain `mod`; members reach them as `crate::support`.
- **Attributes.** Inner attributes stay valid as module attributes: 61 `#![cfg(unix)]` and 27 `#![allow(…)]`.
  No crate-only attribute is used.
- **Test names.** A test gains its area and file as a prefix. In `pty_lsp_cancel.rs`, the test
  `a_wiped_buffers_hover_in_flight_is_cancelled_before_its_didclose` becomes
  `lsp::cancel::a_wiped_buffers_hover_in_flight_is_cancelled_before_its_didclose`. It runs in the binary nextest
  names `ruse-tui::lsp`.
- **What `<crate>/tests/` holds (P3):**
  - for each area of the area table, its root `<area>.rs` and its folder `<area>/`;
  - `support/`;
  - `fixtures/`;
  - seed files, each beside its source.

  A new `tests/foo.rs` needs a row in the table, with its charter.

### R3.2 The areas

- An area takes its source folder's name where one exists: `lsp`, `remote`, `persist`, `screen`, `vterm`,
  `terminal`, `session`, `trace`.
- Otherwise it is named for the behaviour family that a spec or an issue names: `vim`, `emacs`, `cmdline`,
  `messages`, `lifecycle`, `guards`.
- An area is never named for the harness.

**`apps/tui/tests`: 115 files, 14 areas.**

| Area | Charter | Files (today → in the area) | n |
| --- | --- | --- | --- |
| `cmdline` | the command line: completion, wildmenu, Ex specials, `:g`, `:set`. Not what a command does to files | `cmdline_completion` → `completion`; `pty_cmdline_completion` → `completion_pty`; `pty_wildmode` → `wildmode`; `pty_ex_specials` → `ex_specials`; `global_ex` → `global`; `shell_options`; `set/` (N7: `set_census` → `set/census`, `pty_options` → `set/census_pty` (the #1151 census pieces only the binary shows), `set_options` → `set/options`) | 9 |
| `emacs` | the Emacs profile | `emacs_files` → `files`; `pty_emacs_files` → `files_pty`; `pty_emacs_visit` → `visit`; `emacs_parity_compare` → `parity` | 4 |
| `guards` | source scans and test-hygiene gates that read the tree or police the tests themselves. Not behaviour | `debug_hook_guards` → `debug_hooks`; `lsp_raw_boundary` → `lsp_boundary`; `no_process_ids` → `process_ids`; `no_stray_scratch_dirs` → `scratch_dirs`; `no_unregistered_threads` → `threads`; `term_grid_cell_store` → `cell_store`; `test_children_end` → `children_end` | 7 |
| `lifecycle` | the real binary's process life: start, flags, config load, signals, suspend, interrupt, quit, the scheduler's wake-up | `pty_e2e` → `e2e`; `pty_lifecycle` → `signals`; `suspend`; `pty_suspend` → `suspend_pty`; `pty_interrupt` → `interrupt`; `pty_quit` → `quit`; `cli_startup` → `cli`; `pty_config` → `config`; `pty_config_safe` → `config_safe`; `pty_sched` → `sched_wakeup` | 10 |
| `lsp` | language servers, seen from the editor | `pty_lsp_cancel` → `cancel`; `pty_lsp_command_edits` → `command_edits`; `pty_lsp_completion` → `completion`; `pty_lsp_diagnostics` → `diagnostics`; `pty_lsp_faults` → `faults`; `pty_lsp_frames` → `frames`; `pty_lsp_rename_refs` → `rename_refs`; `pty_lsp_restart` → `restart`; `pty_lsp_roots` → `roots`; `pty_lsp_stop` → `stop`; `pty_lsp_trust` → `trust`; `pty_lsp_writes` → `writes` | 12 |
| `messages` | the message area: reports, history, pager, `'shortmess'` | `ex_messages` → `ex_print`; `messages_history` → `history`; `report_messages` → `report`; `pty_messages` → `long_message`; `pty_pager` → `pager`; `pty_shortmess` → `shortmess` | 6 |
| `persist` | files and their life on disk: buffers, writes, encodings, formats, backups, the journal, recovery | `buffer_state`; `file_commands` → `commands`; `file_encodings` → `encodings`; `pty_file_encoding` → `encodings_pty`; `file_formats` → `formats`; `file_roundtrip` → `roundtrip`; `fs_faults`; `write_options`; `pty_backup` → `backup`; `pty_quit_policy` → `autowrite`; `pty_readonly` → `readonly`; `pty_large_file` → `large_file`; `large_edit`; `pty_disk_changed` → `disk_changed`; `journal_roundtrip`; `journal_torn_write`; `persist_roundtrip` → `crash_recovery`; `pty_autosave` → `autosave`; `pty_recovery` → `recovery_prompt` | 19 |
| `remote` | the remote agent and its transports | `agent_client` → `agent`; `agent_mock_ssh` → `mock_ssh`; `agent_ssh` → `live_ssh` | 3 |
| `screen` | what a frame shows: goldens, layout, scroll, wrap, images, repaint | `render_goldens` → `goldens`; `screen_lines` → `lines`; `screen_parity` → `parity`; `screen_scroll` → `scroll`; `pty_wrap` → `wrap`; `pty_images` → `images`; `pty_repaint` → `repaint`; `pty_invalid_bytes` → `invalid_bytes` | 8 |
| `session` | the session's key routing, paste, scenarios, fuzzing, resource bounds | `session_intercepts` → `intercepts`; `pty_intercepts` → `intercepts_pty`; `session_fuzz` → `fuzz`; `scenarios`; `resource_bounds`; `paste` | 6 |
| `terminal` | the host terminal: byte decoding, chords, the tty reader, the capability probe | `pty_input` → `input`; `pty_chords` → `chords`; `pty_tty_reader` → `reader`; `pty_tty_reopen` → `reopen`; `caps_probe` | 5 |
| `trace` | saved traces and their replay | `trace_save_check` → `save_check`; `replay/` (N7: `trace_replay_ex` → `replay/ex`, `pty_trace_replay` → `replay/binary`, `system_replay` → `replay/system`) | 4 |
| `vim` | the Vim profile's editing grammar and its nvim parity | `dot_repeat`; `filter_undo`; `lang_arg_e2e` → `lang_arg`; `register_model` → `registers`; `search_history`; `typeahead_marks` → `typeahead`; `undo_bound`; `vim_failed_curswant` → `failed_curswant`; `vim_failed_dot` → `failed_dot`; `vim_last_line_delete` → `last_line_delete`; `vim_line_undo` → `line_undo`; `vim_marks_registers_curswant` → `marks_registers`; `vim_pending_grammar` → `pending_grammar`; `vim_special_keys` → `special_keys`; `parity_compare` → `parity`; `pty_filter_screen_op` → `filter_screen_op` | 16 |
| `vterm` | the `:terminal` emulator: VT grid conformance, replies, bounds, keys | `term_grid_conformance` → `conformance`; `term_grid_replies` → `replies`; `term_grid_vttest` → `vttest`; `pty_terminal_keys` → `keys`. `term_grid_osc_bound` and `term_grid_scrollback_heap` stay their own binaries, `tests/vterm_osc_bound.rs` and `tests/vterm_scrollback_heap.rs`: each installs a counting `#[global_allocator]` and must run alone (R3.5; amended 2026-12-26) | 4 (+2 standalone) |

Total: 9 + 4 + 7 + 10 + 12 + 6 + 19 + 3 + 8 + 6 + 5 + 4 + 16 + 6 = 115.

**`crates/core/tests`: 11 files, 5 areas.**

| Area | Charter | Files | n |
| --- | --- | --- | --- |
| `document` | the document layer: change log, change metadata, the vertical slice | `change_log`; `change_meta`; `vertical_slice` | 3 |
| `editor` | the editor spine and its column and grapheme rules | `editor_spine` → `spine`; `grapheme_conformance` → `graphemes`; `long_line_columns` | 3 |
| `guards` | source scans of `crates/core` | `no_usize_coords` → `usize_coords`; `revision_log_sites` | 2 |
| `pattern` | the Vim-pattern oracle | `pattern_oracle` → `oracle`, with `pattern_oracle/cases.rs` → `cases` | 1 + 1 module |
| `properties` | property and reference-model tests of the kernel | `properties` → `invariants`; `reference_model` | 2 |

**F1:** every row is found as `<area> <file>`.

**Placement calls**, decided as placed (Q4):
- `buffer_state` → `persist`: the write prompts of leaving a buffer.
- `paste` → `session`: `Session::on_paste`.
- `large_edit` → `persist`: buffer storage (RFC-0042).
- `test_children_end` → `guards`: test hygiene.

### R3.3 Shared helpers

- **`tests/support/` is each crate's one helper folder.** Cargo takes only `tests/*.rs` and `tests/*/main.rs` as targets, so no folder here is one.
  - In `apps/tui`, `tests/support/` stays where it is. `src/lib.rs` (for `hygiene.rs` and `fake_lsp.rs`) and
    four benches (for `hygiene.rs`) include it by `#[path]`, and keep those paths.
  - In `crates/core`, `tests/common/` (a generic name, N4) becomes `tests/support/`.
  - Each area root declares `mod support;` once. P7 lists every
    permitted `#[path]` site (R5).
  - The 60 files with `mod support;` and the 14 with `#[path = "support/hygiene.rs"] mod hygiene;` change
    that line to `use crate::support;` or `use crate::support::hygiene;`.
  - `apps/tui/tests/parity_ratchet/mod.rs` becomes `support/parity_ratchet.rs`.
- **Helpers shared across crates live in core, the dependency root.** There are two, both std (and proptest)
  only:
  - `proptest_cases.rs` (#2807, PR #2817, open at writing), which core's tests and `src/lib.rs` already
    include, and which tui includes by `#[path]` on that branch;
  - `apps/tui/tests/source_scan/mod.rs`, which `crates/core/tests/no_usize_coords.rs:20` and
    `revision_log_sites.rs:37` include today across crates. That is the reverse direction, so it moves to
    core's `tests/support/source_scan.rs`.

  tui reaches both through one module in its `tests/support/mod.rs`, plus the `proptest_cases` include in
  `apps/tui/src/lib.rs`. Every cross-crate include then points from tui to core, the way the dependency
  already runs. That is P7's one cross-crate row (R5).
- **A `ruse-test-support` dev-dependency crate stays deferred** (the maintainer's call).
  - **Why the tui→core includes do not trip the trigger.**
    - The includes follow an existing dependency: tui already depends on core.
    - The included files need nothing beyond std and proptest, a dev-dependency both crates already have.
    - A crate would add a workspace member, a D-034 entry and a `dependencies.yaml` row for two files that
      need no new dependency.
  - **The trigger, restated** so it is checkable:
    - a helper is needed by a crate that does not already depend on the helper's home crate (a frontend
      crate beside `apps/tui`, for example);
    - or a shared helper needs more than std and a dev-dependency that every consumer already has (`hygiene`
      and `fake_lsp` need tui's binary and its process probes).
  - **Then:** the crate first needs a D-034 policy line and a `spec/dependencies.yaml` entry (AGENTS.md:
    new crate). The binary path comes from the caller's `env!("CARGO_BIN_EXE_ruse")`, which a support crate
    cannot read itself.

### R3.4 Proptest seeds keep their place

**What proptest does today.**
- proptest 1.12's default is `FileFailurePersistence::SourceParallel("proptest-regressions")`.
- Its `resolve` is in `proptest-1.12.0/src/test_runner/failure_persistence/file.rs:336-375`, read in
  `~/.cargo/registry`. It walks up from the source to the first directory holding a `lib.rs` or `main.rs`,
  then writes `<that dir's parent>/proptest-regressions/<path below it>.txt`.
- When no such directory exists, it falls back to `WithSource`, which writes `<source>.proptest-regressions`
  beside the file.
- No `lib.rs` or `main.rs` sits above `apps/tui/tests/session_fuzz.rs` today, so it falls back. Its seeds are
  `apps/tui/tests/session_fuzz.proptest-regressions`.

**What breaks after R3.**
- Were the root `tests/session/main.rs` (the first draft), `tests/session/fuzz.rs` would write to
  `tests/proptest-regressions/fuzz.txt`. The area segment is lost.
- Same-stem files in different areas would share one file: `completion` (`cmdline`, `lsp`) and `parity`
  (`emacs`, `screen`, `vim`).
- The 5 existing seed files would silently stop being read.

**The decision: the shared `proptest_cases` helper persists beside the test.**
- **The helper.** It is the existing `proptest_cases.rs`: on PR #2817 it sits at
  core's `tests/common/proptest_cases.rs`, and R3.3 moves it to core's `tests/support/`.
  - It keeps `cases(n)` as it is: `RUSE_PROPTEST_SCALE` scales the cases and the reject budget, and `..base`
    keeps every other field of `ProptestConfig::default()`. So the fuzz workflow's deep-properties job, which
    sets `RUSE_PROPTEST_SCALE` and `PROPTEST_CASES` (`fuzz.yml:23-24`), behaves as before.
  - It gains `beside(n)`, which is `cases(n)` with
    `failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions")))`.
  - **Integration tests** use `beside(n)`.
  - **`src/` unit tests** keep `cases(n)` through `crate::test_cases`, and so keep proptest's default
    `SourceParallel` (below).
  - **`beside(n)` changes only where seeds are written, never how many cases run.** It inherits #2817's
    scaling decision unchanged. That includes #2817 putting `trace_save_check` (64) and `journal_roundtrip`
    (48) under `RUSE_PROPTEST_SCALE` on purpose. The measured 16× deep-tier cost and its criterion are in
    #2817's PR body; this RFC makes no new scaling change.
  - **Dead code.** `beside` is unused in the two lib unit-test builds, and some area binaries leave items of
    core's `tests/support/` unused.
    - Each include carries a scoped `#[allow(dead_code, reason = "shared test support; not every binary uses
      every helper")]` on the `mod` item, not crate-wide, so `clippy -D warnings` stays quiet.
    - `beside` carries no `cfg` of its own, so one file serves every caller.
- **Every config under `tests/`.** There are 11 files: 10 persist seeds, and 1 does not. 5 have committed
  seeds:

| File today | Config | Seed today | Seed after |
| --- | --- | --- | --- |
| `apps/tui/tests/journal_roundtrip.rs:113` | inline, 48 cases | none | `tests/persist/journal_roundtrip.proptest-regressions` when one is found |
| `apps/tui/tests/register_model.rs:236` | `cases(n)` copy | none | `tests/vim/registers.proptest-regressions` |
| `apps/tui/tests/resource_bounds.rs:412` | `cases(n)` copy | none | `tests/session/resource_bounds.proptest-regressions` |
| `apps/tui/tests/session_fuzz.rs:198` | `cases(n)` copy | `apps/tui/tests/session_fuzz.proptest-regressions` | `tests/session/fuzz.proptest-regressions` |
| `apps/tui/tests/term_grid_conformance.rs:893` | `cases(n)` copy | `apps/tui/tests/term_grid_conformance.proptest-regressions` | `tests/vterm/conformance.proptest-regressions` |
| `apps/tui/tests/trace_replay_ex.rs:435` | inline, `failure_persistence: None` on purpose | none | none (it keeps `None`, over `cases(64)`) |
| `apps/tui/tests/trace_save_check.rs:215` | inline | `apps/tui/tests/trace_save_check.proptest-regressions` | `tests/trace/save_check.proptest-regressions` |
| `crates/core/tests/change_log.rs:18` | `cases(n)` copy | none | `tests/document/change_log.proptest-regressions` |
| `crates/core/tests/change_meta.rs:17` | `cases(n)` copy | none | `tests/document/change_meta.proptest-regressions` |
| `crates/core/tests/properties.rs:23` | `cases(n)` copy | `crates/core/tests/properties.proptest-regressions` | `tests/properties/invariants.proptest-regressions` |
| `crates/core/tests/reference_model.rs:24` | `cases(n)` copy | `crates/core/tests/reference_model.proptest-regressions` | `tests/properties/reference_model.proptest-regressions` |

  Without `beside`, the default would put all of these under `<crate>/tests/proptest-regressions/<file>.txt`,
  where `invariants.txt`, `reference_model.txt` and the tui files lose their area.
- **Each seed file moves with its source** in the same mapping (R6), to the new stem.

**The check extends the existing `gov proptest_seeds`.** `tools/rusekit/gov/proptest_seeds.py` already maps
each seed to its source and fails on an orphan. It is extended, not joined by a new rule, so that it also
fails on:
- a seed under `<crate>/tests/proptest-regressions/`, which is never read under the helper;
- a `*.proptest-regressions` file under `src/`, which is never read under `SourceParallel`;
- a `proptest!` block under `<crate>/tests/` whose config does not come from `proptest_cases::beside`
  (`trace_replay_ex.rs`'s `None` is a listed exception).

**Source seeds keep proptest's default.** These are the 19 files at `<crate>/proptest-regressions/<path>.txt`.
- **The rename rule.** A source seed is named for the file that holds its `proptest!` block, with `.rs`
  replaced by `.txt`. So it follows that block, not the module:
  - `apps/tui/proptest-regressions/term_grid.txt` belongs to the inline tests of `apps/tui/src/term_grid.rs`.
    Slice 3 cuts those tests out to `src/vterm/grid/tests.rs` (R6.2, step 3), so the seed becomes
    `proptest-regressions/vterm/grid/tests.txt`.
  - `apps/tui/proptest-regressions/keys.txt` stays with a leaf whose tests stay inline, so it becomes
    `proptest-regressions/input/keys.txt`.
- **Where the rule is applied.** The move script applies it from the new location of each block (R6.2, step 3), and
  the orphan check catches a seed left behind.

**#2815 needs nothing more from R3.** That issue is that the fuzz workflow uploads only seeds that sit beside
a target.
- Integration seeds stay `*.proptest-regressions` beside their test, which `fuzz.yml`'s glob collects today.
- #2815's fix adds `proptest-regressions/**/*.txt`, for the source seeds.

### R3.5 The shared-process hazard

Under nextest (D-096) each test is its own process, so merging binaries changes nothing for the gate. Under
plain `cargo test` (the weekly job, and hand runs), an area's tests share one process.

| State | Today | Merged, under `cargo test` | Decision |
| --- | --- | --- | --- |
| Environment, working directory | **no test mutates them**: `set_var`, `remove_var` and `set_current_dir` in both `tests/` trees give 3 matches, all string literals in `no_stray_scratch_dirs.rs`'s scanner self-tests (l. 830-846) | — | none |
| The statics RFC-0053 R2 lists (`PTSNAME` lock, `TestDir` sweep, journal state home, `RUSE_TEST_PID` lifelines) | shared within one file's binary | shared across an area | none: each is built to be shared within one process |
| Signal dispositions | integration tests signal the editor child, not themselves | — | none |
| A test that aborts or overflows its stack | ends its file's binary | ends its area's binary (under `cargo test` only) | accepted: nextest isolates it |
| Self-re-running tests | names are literals | names change | slice 0 (below) |

**Self-re-running tests name themselves by string.** There are 11 sites, found by grepping `--exact` and
every `run_probe` caller's literal:

| Site | Spells |
| --- | --- |
| `apps/tui/src/child/spec.rs:702` | `child::spec::tests::…` |
| `apps/tui/src/child/groups.rs:135` | `child::groups::tests` (`run_probe`) |
| `apps/tui/src/child/reap.rs:1205` | `child::reap::tests` (`run_probe`) |
| `apps/tui/src/child/reap.rs:1258` | `child::reap::tests` (`run_probe`) |
| `apps/tui/src/pty/lifecycle_tests.rs:32` | `pty::lifecycle_tests` (`run_probe`) |
| `apps/tui/src/pty/lifecycle_tests.rs:519` | `pty::lifecycle_tests::a_later_child_inherits_no_master_probe` |
| `apps/tui/src/app/lsp_coordinator/supervisor/lifecycle_tests.rs:146` | `app::lsp_coordinator::supervisor::lifecycle_tests` (`run_probe`) |
| `apps/tui/src/signals.rs:520` | `signals::tests::{probe}` |
| `apps/tui/src/terminal/input/decode/tests/smoke_tests.rs:72` | `terminal::input::decode::tests::smoke_tests::smoke_child` |
| `apps/tui/tests/pty_tty_reader.rs:326-329` | three bare names |
| `apps/tui/tests/test_children_end.rs:68` | its callers' bare `probe_inner`, `probe_children` (l. 189, 273) |

- **The rule (fix the rule, not the reproducer):**
  - A test that re-runs itself derives its name from `module_path!()`, with the crate segment stripped, plus
    the function name.
  - The copy asserts `N passed`. Today 10 sites assert it; `test_children_end.rs` fails only after its 60 s
    hang guard, waiting for a pid file.
- **Slice 0 converts all 11 in one PR, before any move.** The PR carries a mutant: a stale name makes the test
  fail.

### R3.6 Benefit, sequencing, and D-096

- **The benefit is measured, not claimed.**
  - 126 integration binaries become 19 (14 + 5).
  - RFC-0053 (c) **estimated** about 37 CPU-s, without measuring it, to relink all 115 `apps/tui/tests`
    binaries.
  - Slice 1 measures, before and after, on one tree:
    - the test build, cold and after a one-line library change;
    - the rebuild after a one-file edit inside one area;
    - the `target/debug/deps` size;
    - the nextest wall time.
  - **No number is claimed.** The decision rests on findability.
  - The counts slice 1 recorded, and the build numbers it did not, are in
    [§ R3.6 measurements](#r36-measurements-slice-1-recorded-2026-12-27).
- **Sequencing:** after RFC-0053 slice 2 (#2791).
- **D-096.**
  - D-096 rejected merging the binaries on run-time and isolation grounds. Under nextest the isolation
    ground no longer holds for the gate, and this RFC claims no run-time gain.
  - The acceptance PR adds a bullet to D-096: "**Amended <date> (RFC-0054 accepted, D-097):** merging the
    integration-test binaries stays rejected as a speed measure, and is adopted for findability, one binary
    per area".

## R4. The source top level: domain folders with charters

### R4.1 `apps/tui/src`: 53 entries → 18

The 40 top-level modules map into 14 folders, plus 4 root files (`headless.rs`, `fuzz_entry.rs`, `lib.rs`,
`main.rs`).

The "Crate candidate" column is measured over non-test `crate::<module>` edges, with comments, strings and
test items blanked. It says whether the folder could leave the crate today, or which edges block it.

| Folder | Charter (belongs / does not belong) | Modules today | Crate candidate / blocking edges |
| --- | --- | --- | --- |
| `src/app/` | the session, the event loop, dispatch, the Ex executors, the CLI, `:checkhealth`. Not drawing, not OS calls | `app/`, `health` | no: 35 edges into 11 folders |
| `src/config/` | the config layers, their schema and reload, workspace trust. Not option semantics | `config`, `trust` | blocked: `config→child`, `config→codes`, `config→input`, `config→persist` |
| `src/highlight/` | produces styled spans and virtual lines for the window render, whatever the source: tree captures, a line scanner or a search. It parses injected slices only to colour them; it does not own the buffer's tree (after slice 3b) | `highlight/` (without `grammars`), `org` | blocked: `highlight→cache`, `highlight→log`, `highlight→screen`, `org→screen` |
| `src/input/` | keys to `Command`s for every profile, and the macro key codec. Never editor state (architecture scan) | `input/`, `keys` | **candidate**: no edge out |
| `src/lsp/` | the language-server client | `lsp/` | blocked: `lsp→child`, `lsp→trust`, `lsp→sched`, `lsp→log`, `lsp→debug_env`, `lsp→image_files` |
| `src/observe/` | logs, cache reports, debug overrides. Not user messages | `log`, `cache`, `debug_env` | blocked: `log→app`, `log→codes`, `log→persist` |
| `src/persist/` | files on disk, the journal, crash recovery and the panic policy | `persist/`, `recover` | blocked: `persist→input`, `persist→log`, `persist→sched`, `recover→log`, `recover→terminal` |
| `src/platform/` | the OS boundary: children, PTYs, shells, signals, the clipboard, the host terminal | `child`, `pty`, `shell`, `signals`, `clipboard`, `terminal/` (with `breakcheck`, and `caps/` merged with `terminal/capabilities.rs` into `terminal/caps/`) | blocked: `child→lsp`, `child→trust`, `child→sched`, `child→log`, `clipboard→graphics`, `pty→sched`, `pty→term_grid`, `signals→recover`, `terminal→log` |
| `src/remote/` | the remote agent and its transports | `remote/` | blocked: `remote→child`, `remote→lsp` |
| `src/sched/` | the one scheduler (D-079) | `sched` | blocked: `sched→lsp`, `sched→pty`, `sched→signals`, `sched→log` |
| `src/screen/` | the cell grid and its diff | `screen` | **candidate**: no edge out |
| `src/syntax/` | the tree-sitter parse tree and the language features that read it: the grammar table, parsing, indentation. A feature takes `&Tree` from its caller; only `syntax::tree` (slice 3b) owns the tree. One that only colours text goes to `highlight/` | `highlight/grammars.rs`, `indent` | **candidate**: no edge out (neither names a `crate::` path) |
| `src/ui/` | drawing: renderers, pickers, messages and their codes, images, a window's geometry and view state | `ui/`, `graphics`, `image_files`, `image_format`, `codes`, `folds`, `viewport`, `scroll`, `line_index`, `anchor_ns` | no: 14 edges |
| `src/vterm/` | the `:terminal` emulator | `term_grid`, `term_buffer` | `vterm/grid` is a **candidate** (only `term_grid→screen`); `vterm/buffer` is blocked: `→highlight`, `→input`, `→pty`, `→sched` |

**F1:** `pty spawn`, `vterm grid`, `observe log`, `config trust`, `window folds`, `syntax grammars`,
`syntax indent`, `highlight markdown`, `highlight org`, `highlight search`, `caps ledger` and `caps detect` each
name one path.

**`syntax/` and `highlight/` are split by role.** The roles were measured by reading
`apps/tui/src/highlight.rs`, `apps/tui/src/highlight/cache.rs`, `apps/tui/src/highlight/grammars.rs`,
`apps/tui/src/org.rs` and `apps/tui/src/indent.rs`.

| File today | Role | Goes to |
| --- | --- | --- |
| `apps/tui/src/highlight/grammars.rs` | maps an extension to a grammar, a highlights query and an injections query. Also holds `nvim_indenter`, an indent fact that `app/indent_keys.rs:170` reads through `highlight::nvim_has_indenter` | `syntax/grammars.rs`, together with `nvim_has_indenter` |
| `apps/tui/src/highlight.rs` | `Highlight` holds the `Parser` (`Parser::new`, l. 101) and the compiled queries. It turns captures into spans, including injection subparses (l. 217) | the parser stays until slice 3b; the capture walk goes to `highlight/captures.rs` |
| `apps/tui/src/highlight/cache.rs` | `CachedHighlight` owns the `Tree` (l. 48) and the last source, reparses incrementally (`input_edit`, l. 234), and exposes `tree()` and `tree_matching()` (l. 109, 116). It is also the span cache that dispatches to the capture walk, to `markdown_decorations` or to `crate::org::decorations` | `highlight/cache.rs`; tree ownership leaves it in slice 3b |
| `apps/tui/src/highlight/markdown.rs` | a tree walk that produces rich decorations (F-031) | `highlight/markdown.rs` |
| `apps/tui/src/org.rs` | a line scanner that produces rich decorations and never reads the tree (F-031 slice 4). Its only user is `highlight/cache.rs:217` | `highlight/org.rs` |
| `apps/tui/src/highlight/search.rs` | `CachedSearch`, regex match spans for hlsearch, used by `app/session/frame_gather.rs` and `headless.rs`. No tree | `highlight/search.rs` |
| `apps/tui/src/highlight/faces.rs` | maps a capture name to a `CellStyle` | `highlight/faces.rs` |
| `apps/tui/src/indent.rs`, `apps/tui/src/indent/python.rs` | the tree-aware indenter. It takes a `&Tree` argument and names no `crate::` path. `app/indent_keys.rs:28-30` fetches the tree with `hl.tree()` or `hl.tree_matching()` and passes it in | `syntax/indent/` |

- **Why not one `syntax/` folder for all of it.** A "parse tree" charter cannot hold `org` (a line scanner) or
  `search` (regex spans). Those two are inputs to the render, not users of the tree.
- **Why the capture walk becomes `captures.rs` and not `syntax.rs`.** `highlight/syntax.rs` would read as
  `highlight::syntax` beside `crate::syntax`, and F1 typing `syntax` would match both.
- **The tree can be separated.**
  - A tree is made from a `Parser` set to a grammar's language (`highlight.rs:101`), the previous `Tree`, and
    the previous source (`cache.rs:48-53`, `input_edit` at l. 297). Nothing else in `CachedHighlight` feeds
    the parse.
  - `tree_matching` needs only the tree, the last source and `input_edit`.
  - So a `syntax::tree` type can hold all of it: a parser, a tree and the last source, with `reparse`, `tree`
    and `tree_matching`.
  - `highlight` then reads the tree from that type. `app/indent_keys.rs` asks `syntax` for the tree, not
    `highlight`.
  - The injection subparsers (`highlight.rs:217`) parse slices only to colour them, so they stay in
    `highlight`.
- **That extraction is a refactor, not a move.** It is slice 3b, tracked in #2828.

**The interim until slice 3b.** Measured:

| Interim | New folder edges | Back-edges into the SCC | `syntax/` charter true? | F1 for the grammar list |
| --- | --- | --- | --- | --- |
| `grammars.rs` → `syntax/` now (chosen) | `highlight→syntax` (`grammar_for`, `injections_for`, `ext_for_injection_language`) and `app→syntax` (`nvim_has_indenter`; `app→indent` exists already) | 0: `syntax` has no edge out, so it cannot join a cycle | yes for the grammar table and indent. The tree is owned by `highlight/cache.rs` until 3b, when "owns" becomes true | `syntax grammars` |
| `grammars.rs` stays in `highlight/` | none | 0 | `syntax/` holds only `indent` | `highlight grammars` until 3b, then a second move |

- **The choice.** Both options give zero back-edges. Moving now means `grammars.rs` moves once, not twice.
  The file also already holds an indent fact (`nvim_indenter`).
- **The cost.** Its items go from `pub(super)` to `pub(crate)`, and `app` stops reaching an indent fact
  through `highlight`.
- **The cycle check.** The reviewer's folder-graph script, with `syntax` and `highlight` as separate folders,
  gives the 11-folder SCC unchanged and without `syntax`.

**F-031 (rich rendering) is one family in two folders, by role, and each charter says so.**
- **Decorations** (spans, conceal and virtual lines from the text) live in `highlight/`: `markdown.rs` and
  `org.rs`, with the `VirtLine` type in `highlight/mod.rs`.
- **Pixels** live in `ui/image/`:
  - `graphics.rs` is the Kitty protocol lowering. It also holds `base64` and `wrap_tmux`, which
    `platform/clipboard` uses.
  - `files.rs` is the regular-file reader, from `image_files`.
  - `format.rs` holds the magic numbers and sizes, from `image_format`.
- **The frame step** that places image blocks is `ui/render/image.rs`, beside the other render steps.
- **F1:** each piece is found as `highlight markdown`, `highlight org`, `image graphics`, `image files` or
  `render image`.
- **The family's map.** `docs/design/rich-rendering.md` keeps the file map of the whole family, updated in the
  `highlight` PR.

**Other placements:**
- `keys` → `input/keys.rs`. Its non-test code names only `crate::input` and `crossterm::event`, so the input
  scan still passes.
- `trust` → `config/trust.rs`. Trust is decided with the workspace config (D-058, D-062).
- `term_grid` → `vterm/grid/`, and `term_buffer` → `vterm/buffer/`.
- `screen` stays a folder of its own, not inside `ui`. Inside `ui`, it would add the edges `highlight→ui` and
  `vterm→ui`.
- `health` → `app/health.rs`. It reads `child`, `lsp`, `persist` and `terminal`.
- `recover` → `persist/recover.rs`. It journals unsaved work.
- `codes` → `ui/codes.rs`, beside `ui/message.rs`, whose lines start with them.
- `breakcheck` → `platform/terminal/breakcheck.rs`.
- `caps/` and `terminal/capabilities.rs` → `platform/terminal/caps/`. Today two names cover one feature (F-010):
  - `caps/` is the pure ledger, sequences and reply parser;
  - `terminal/capabilities.rs` writes the probe to the tty and reads the replies (it names `crate::caps`).

  Merged, `capabilities.rs` becomes `caps/detect.rs`. `ruse_tui::caps` (2 test uses) becomes
  `ruse_tui::platform::terminal::caps`.
- `terminal/input/` is flattened into `platform/terminal/` (`reader/`, `deadline.rs`, `decode/`), so the
  top-level name `input` is not repeated. The deepest file is then
  `src/platform/terminal/decode/tests/<topic>.rs`, 4 directories below `src/`.
- `folds`, `viewport`, `scroll`, `line_index`, `anchor_ns` and `window_view` → `ui/window/`, with
  `window_view` becoming `ui/window/view/`.
  - There is no top-level `view/`, because `View` in `crates/core` is the core type of INV-DOC-VIEW.

**The three "terminal" domains get three names:** `platform/terminal` (the host terminal), `vterm` (the
`:terminal` emulator) and `platform/pty` (the OS pseudo-terminal).

**These folders are not a dependency layering.**
- The non-test edges among the 14 folders form one strongly connected component of 11 folders: `app`,
  `config`, `highlight`, `lsp`, `observe`, `persist`, `platform`, `remote`, `sched`, `ui` and `vterm`.
- That component has 46 folder edges at `28e1a8f0` (47 on the moved tree, as the `ruse arch deps` tally
  counts them), made of 79 module edges. `input`, `screen` and `syntax` are outside it.
- At module level, 23 of the 40 modules form one cycle.
- So no folder-direction rule is proposed: it would be a new guard that fails the day it lands.
- The trigger for a layering or a crate split is a warn-only tally in `ruse arch deps`. It prints the
  folder-level SCC, with its size and edge count, and it is not a gate.

**Checked against `spec/architecture.yaml` and the invariants.** `python3 tools/ruse.py arch deps` passes
today. No scan keys on the `highlight`, `indent` or `org` paths.

| Rule | Keys on | Effect of R4 |
| --- | --- | --- |
| `input → frontend` scan | `apps/tui/src/input/**/*.rs`, forbids `crate::(?!input\b)` | `input/` stays, and `keys` joins it and passes. The R4.2 subfolders stay under `input/` |
| `key-intercepts → command-path` scan | `apps/tui/src/app/session/intercepts/**`, `apps/tui/src/app/session/intercepts.rs`, `apps/tui/src/app/session/emacs_files/view_mode.rs`, `apps/tui/src/app/session/snippet_keys.rs` | **changes.** Under M1, `intercepts.rs` becomes `intercepts/mod.rs`. The explicit path then matches nothing, silently, while the glob still covers the file. The `app` PR's path rewrite removes the entry |
| `document → view`, `kernel → terminal-backend`, `txn_only_mutation` | `crates/core/src/…` | see R4.4 |
| INV-DOC-VIEW, "Folds are frontend-only state" | core, and folds in the frontend | folds stay in `apps/tui` (`ui/window/folds`) |
| INV-CHILD, INV-TRUST-1, INV-CMD-PATH (clippy `disallowed-methods`) | `clippy.toml` paths `ruse_tui::trust::Trusted::*`, `ruse_tui::app::dispatch::*` | the trust paths become `ruse_tui::config::trust::Trusted::*`. Loud: each path has a canary (`apps/tui/src/trust.rs`, `apps/tui/src/app/dispatch/canary.rs`) that fails the build when the path stops resolving |

### R4.2 Second-level folders

R4.1 alone was simulated on the tree. It would leave `input` with 37 entries, `app/session` with 27, `ui`
with 26 and `app` with 21.

| Folder | Today | After | Groups |
| --- | --- | --- | --- |
| `src/input/` | 36 stems (+ `keys`) | 20 | **`ex/`** (N7): `ex`, `ex_cmd` → `ex/cmd/`, `ex_extra` → `ex/extra`, `ex_resolve` → `ex/resolve`, `ex_table` → `ex/table`. **`feed/`** (N7): `feed_cmdline`, `feed_emacs`, `feed_insert`, `feed_normal` → `feed/{cmdline, emacs, insert, normal}`. **`options/`** (by N1; no shared token): `display_opts` → `display`, `nvim_options` → `nvim_names`, `key_option` → `key`, `cpoptions`, `set_cmd` → `set/`. **`tests/`**: from `unit_tests`, `chord_tests`, `keymap_check` |
| `src/input/ex/` | 17 entries, plus 4 | 20 | its `*_tests.rs` go to `ex/tests/`, where the four `*_parse` topics form `ex/tests/parse/` (N7). `dt2_lines.txt` stays |
| `src/app/` | 21 stems (+ `health`) | 19 | `ex_more`, `ex_print`, `ex_range` join `session/ex_line/` (below; amended 2026-12-26) |
| `src/app/session/` | 26 stems | 21 (20 stems, plus the `mod.rs` M1 adds) | **`ex_line/`** (N7, amended 2026-12-26): `ex_exec` → `ex_line/exec/`, `ex_line` → `ex_line/pipeline`, `ex_helpers` → `ex_line/report` (N4), and `app/`'s `ex_print` → `ex_line/print`, `ex_range` → `ex_line/range`, with `ex_more` split by concern (N2) into `ex_line/{alt_file, dirs, filter, put}` (`show_rows` joins `print`). One folder, not `app/ex/` and `app/session/ex/` beside `input/ex/`: three folders named `ex` broke two-segment findability (F1). **`keys/`** (by N1): `keys` → `keys/mod.rs`, `snippet_keys` → `keys/snippet`, `route` → `keys/route`. `intercepts/` stays a sibling, so `intercepts/normal_keys/*.rs` keeps its depth. **`frame/`**: `frame` → `frame/mod.rs`, `frame_gather` → `frame/gather`. **`tests/`**: from `cache_tests`, `config_defaults_tests`. The key-intercepts scan lists `apps/tui/src/app/session/snippet_keys.rs` explicitly; it becomes `app/session/keys/snippet.rs` (rewritten, R6), and `intercepts/**` is unchanged |
| `src/ui/` | 23 stems | 15 (with `image/`, `codes`, `window/`) | **`picker/`** (N7): the ten `*_picker` files → `picker/{action, buffer, diag, digraph, file, line, marks, pos, refs, register}` (`ref` is a Rust keyword, so `ref_picker` → `refs`; amended 2026-12-26), with `picker.rs`'s behaviour in a child named for it. **`image/`**: `graphics`, `files`, `format` |

**N7 over the whole proposed tree finds 8 groups**, all listed above:
- `ui`: `*_picker` (10);
- `input`: `ex_*` (5) and `feed_*` (4);
- `input/ex/tests`: `*_parse` (4);
- `app` and `app/session`: `ex_*` (3 each), folded into one `app/session/ex_line/` (amended 2026-12-26);
- `apps/tui/tests`: `cmdline`'s `set_*` (3), which becomes `cmdline/set/`, and `trace`'s `*_replay` (3), which
  becomes `trace/replay/` (R3.2).

The run uses the same-position rule over the current `src/` trees of both crates, the proposed test areas of
both crates, and the proposed top-level and grouping folders. Two near misses show why the position matters:
- In core's `text/`, `undo`, `undo_cursor` and `line_undo` share `undo`. That is 2 in first position
  (`undo`, `undo_cursor`) and 2 in last (`undo`, `line_undo`), so the rule does not fire.
- If positions were mixed, it would fire on those three, and the folder would split the undo log from its
  cursor rule for no reader's gain.

No other folder has three siblings sharing a token in the same position. Depth stays at most 4 directories
below `src/`.

### R4.3 The extension rules, and a walk-through

- **A new top-level module** goes in the folder whose charter covers it. If none does, it is a new folder
  with a charter row; P4 fails until the row exists.
- **A new test file** goes in the area whose charter covers it. A new area is a row of the area table (P3),
  named after its source folder where one exists.
- **A third sibling sharing a token** makes the folder (N7), and P5 names the group.
- **A new crate** (under `apps/` or `crates/`):
  1. Its D-034 policy and `spec/dependencies.yaml` entry come first (AGENTS.md).
  2. Its `src/` follows R1, R2 and R4 from its first commit, with its own table and charters in
     `module-layout.md`.
  3. Its `tests/` follows R3.
  4. Its `[lints.clippy]` sets `self_named_module_files = "deny"` from day one, since there is nothing to
     ratchet.

**Acceptance test: a newcomer places five things by rule alone.**
1. **A DAP debug client (a new top-level module).**
   - No charter covers it: `lsp` is for language servers, and `platform` is the OS boundary.
   - So it gets a new folder `src/dap/` (a noun, N1) with the charter "the debug-adapter client", a P4 row,
     and the test area `tests/dap/`.
2. **`:mksession` tests (a new area or not).**
   - A session file is a file on disk, which `persist`'s charter covers.
   - So they go in `tests/persist/mksession.rs`, with no new area.
3. **A third overlay that shares a token.**
   - Given `ui/hover_menu.rs` and `ui/code_menu.rs`, a new `ui/signature_menu.rs` makes N7 fire on `*_menu`,
     and P5 names the group.
   - The three files become `ui/menu/{hover, code, signature}`.
4. **Two language features.**
   - A tree-sitter folding provider reads the tree, so `syntax/`'s charter puts it at `src/syntax/folding/`.
     - It takes `&Tree` from its caller, as `indent` does.
     - Before slice 3b, `app` fetches the tree from `highlight`'s cache and passes it in, so the provider
       names no `crate::highlight` path, and `syntax` gains no edge out and no cycle.
     - After 3b, `app` gets the tree from `syntax::tree`.
   - A colour-literal swatch only produces spans, so `highlight/`'s charter puts it at
     `src/highlight/colors.rs`.
5. **A GUI frontend (a new crate).**
   - The new crate gets its D-034 policy and `dependencies.yaml` entry first.
   - Then it gets `src/` with its own charter rows, `tests/<area>.rs` + `tests/<area>/`, and the clippy lint on.
   - When it needs `hygiene`, it is the second consumer, and `ruse-test-support` becomes due (R3.3).
   - It depends on the library named `ruse-tui` for the editor core it shares (`headless`, `app`), since
     that is where those live.
     - Whether a frontend-neutral library is split out of `apps/tui` first is a separate crate decision
       (D-034 and its own RFC).
     - The layout rules place the new crate's files either way.

### R4.4 `crates/core/src`: 42 entries → 14

| Folder or file | Charter | Modules today |
| --- | --- | --- |
| `src/text/` | the document layer: text, edits, transactions, undo, anchors, snapshots, revision records. Never `View`, `Workspace` or modes (INV-DOC-VIEW) | the 9 files the scan lists (`document`, `anchor`, `edit`, `transaction`, `undo`, `undo_cursor`, `line_undo`, `snapshot`, `pos`), plus `revision_log`, `change_log` and `cause`, each of which passes the scan's forbid list today (probed) |
| `src/chars/` | the character model: width, case, classes | `cells`, `casemap`, `case_tables`, `charclass`, `char_class_table` |
| `src/register/` | the register store, the `"+` provider seam, the `"=` evaluator | `register`, `clipboard`, `expr` |
| `src/command/` | commands, their registry, keymap resolution, requested effects | `command/`, `registry`, `keymap`, `effect` |
| `src/motion/` | the geometry of the editing grammar | `motion/`, `textobj`, `findmatch` |
| `src/editor/` | the editor state and the plan/commit pipeline | `editor/`, `info`, `keyword` |
| `src/pattern/`, `src/workspace/` | they stay | |
| root files | crate-wide rules | `code`, `interrupt`, `stamped`, `trace`, `window_options`, `lib.rs` |

- **`stamped` stays at the root.** It names `Workspace` (probed), which the `text/` scan forbids.
- **The gain.** The `document → view` scan's 9-path list becomes `src/text/**/*.rs`. A new document-layer file
  is then scanned without anyone adding it by hand.
- **The cost:**
  - at least 139 direct `ruse_core::<module>` references to moving modules (83 to `pos`, 40 to `cells`),
    plus grouped `use ruse_core::{…}` trees;
  - 21 `clippy.toml` paths, which are loud through their canaries;
  - the 9 scan paths and the 2 `txn_only_mutation` allow paths;
  - two generator outputs (R7).

  All of these are rewritten by the move script (R6).
- **It moves last** (slice 5).

## R5. Enforcement that does not sprawl

The maintainer is concerned that structure lints keep growing and cause problems. So the enforcement is fixed
at three pieces:

1. **`tools/rusekit/docs/module_layout.py`**, which `python3 tools/ruse.py docs check` already runs. It evolves
   from counting claims to "a file outside an allowed place is an error". Its rules are path-shaped:
   - **P1 (M1, M2′):** a module with children is `foo/mod.rs`. A `.rs` under `src/` that no `mod` declares is
     an error (this reuses `exemptions._declarations`). `mod.rs` and `lib.rs` hold no behaviour, checked by
     statement.
   - **P2 (R2):** there is no `*_tests.rs`, `test.rs` or `unit_tests` under `src/`. A file declared under
     `#[cfg(test)]` sits under `tests/` or is named `tests.rs`.
   - **P3 (R3):** `<crate>/tests/` holds only the area roots `<area>.rs` and folders `<area>/` of the area
     table, `support/`, `fixtures/` and seed files. No `main.rs` under `tests/`.
   - **P4 (R4):** each crate's `src/` top level, and each charted folder, holds only what its table lists.
   - **P5 (N3, N4, N6, N7):** no stutter, no generic name, no two-segment collision, and no ungrouped token
     triple.
   - **P7:** `#[path]` appears only at these sites.
     - Inside one crate:
       - `crates/core/src/lib.rs`, pointing at `../tests/support/proptest_cases.rs`;
       - `apps/tui/src/lib.rs`, pointing at `hygiene` and `fake_lsp`;
       - the four benches, pointing at `hygiene`;
       - `apps/tui/benches/lsp_pos.rs`, pointing at `src/lsp/model.rs`.
     - **Across crates, exactly one row:** tui → core's `tests/support/{proptest_cases,source_scan}.rs`.
       Its sites are `apps/tui/src/lib.rs` and tui's `tests/support/mod.rs`. The reason: core is the
       dependency root, and both files are std and proptest only (R3.3).

   The seed rule extends `gov proptest_seeds` instead (R3.4).

   **As implemented (#2826, 2026-12-27).** These readings are not new rule kinds:
   - P1 behaviour counts, in each `mod.rs` and `lib.rs` under `src/`, the `fn` bodies, `impl` blocks,
     `macro_rules!`, inline `mod {}` and item-position macro invocations outside a `fn` body (`include!`,
     `thread_local!`, `proptest!`). Nested `fn`s and the items of an inline `mod tests {}` count too: M2′
     forbids the behaviour wherever it sits in the file, and a count that skipped them would not move when
     a test hub grows.
   - P4 reads the doc's Source tables: one row per top-level entry of each crate's `src/`, with a charter and,
     for a folder, the subfolders it holds. A subfolder its row does not list fails (`tests/` hubs aside);
     deeper folders stay a review call (N1). So a new subfolder of a charted folder edits its row in the same
     change, and the R4.2 second-level folders are not checked.
   - P5 reads `src/`, `tests/` and `benches/`. N6 keys a code file by its module path, so `foo/mod.rs` is
     `parent/foo`, and test files are left out.
   - P7 rows are keyed `<file> → <target>`, one per site. `tests/support/hygiene.rs` became
     `hygiene/mod.rs`, so its child `proc_probe` resolves without a `#[path]` from every loader. Six area
     roots (`guards`, `persist`, `session`, `trace`, `vim`, `vterm`) include core's support files themselves
     instead of through `tests/support/mod.rs`; they are ratchet rows, removed by #2866.
   - The crates are the workspace members of the root `Cargo.toml`, so a new crate is checked from its first
     commit (R4.3).
   - The ratchet at slice 2 holds 105 rows: 96 `P1 behaviour` (#2829), 6 `P7` (#2866), and 3 `P5 N7`
     (`apps/tui/benches/term_{scroll,slice,snapshot}.rs`, #2867, which also owns the `scripts/bootstrap.sh`
     blame hint of R6.4). The move left no M1, test-path, placement or N3/N4/N6 row. A count must equal its
     ceiling (below it fails until `docs check --write`), and a new row or a raised ceiling fails against
     the merge base unless the base has no ratchet block at all (this slice's own landing); a later rule
     kind's seeded rows are reviewed with its D-097 amendment. With no base it fails in CI and warns locally.
2. **clippy `self_named_module_files`**, per crate, once that crate is clean (R1). It is a second guard that
   costs no maintenance.
3. **A warn-only tally** in `ruse arch deps` of the folder-level SCC (R4.1). It is a measurement, not a guard.

**Exceptions come in two kinds**, both in `docs/contributing/module-layout.md`:
- **Permanent rows, written by hand:** the path, the rule, and the reason it cannot comply. P7's site list is
  the only expected set.
- **Ratchet rows, generated:** one row per file per rule, with its measured count as a ceiling. For example:
  `apps/tui/src/app/lsp_coordinator.rs | P1 behaviour | 118 items`.
  - `docs check --write` regenerates the rows, and can only lower a ceiling.
  - A count above its ceiling fails, and so does a new file that has no row.
  - A row whose count reaches 0 is removed. A row that matches no file fails.
  - There are no glob rows.
  - At slice 2 there is one row per violating file, about 320 rows estimated from today's counts: 71 M1, 79
    behaviour, 81 test-path, about 60 top-level placement, 3 naming and 29 N7 members.
  - Each slice-3 and slice-4 PR deletes its area's rows.

**How a rule is added.**
- A new rule **kind** (P8, N8) is an amendment to D-097. It needs:
  - a dated line in `spec/DECISIONS.md` with its reason, its current violation count and its rename plan;
  - an amendment section in this RFC.

  It lands together with its code in `module_layout.py`.
- No layout guard file is ever added.
- A new folder, area or crate is a table row (R4.3).

**Not adopted:**
- a folder dependency-direction gate (R4.1);
- a name-content check (R0);
- an entry cap. A folder over about 20 entries is a trigger to regroup it (guidance, as in RFC-0036). After
  R4.2, only `app/session` (24) is over it.

## R6. Move mechanics: one mapping, everything derived

The maintainer's requirement: a move is fast, safe and cheap in tokens, and no one edits files one by one. So
each move PR is produced by a tested script from one mapping file. Only the compiler's residue is fixed by
hand.

### R6.1 The script and the mapping files

- **Location.**
  - The script is `tools/layout_move.py`, with its tests in `tools/tests/test_layout_move.py`.
  - The mappings are `tools/layout_moves/<slice>.tsv`, one per move PR (`tests-guards.tsv`, `tui-platform.tsv`,
    …).
  - None of these paths is merge-gated. The gated `tools/` paths are `tools/ruse.py`,
    `tools/rusekit/__init__.py`, `tools/rusekit/change/**` and `tools/rusekit/{repo,contract,model,render}.py`.
  - The script is not wired into `ruse.py`, so it never touches a gated file. It runs as
    `python3 tools/layout_move.py <map>`, like `tools/phase_sync.py`.
- **Why the mappings live in `tools/`, not in the RFC folder.**
  - A mapping is the script's input, and the script's tests pin its format.
  - After the move, the mapping stays as a machine-readable record of `old → new` for every path. A reader of
    an old issue can resolve an old path with one grep.
  - The RFC folder holds dated prose, which is never rewritten.
- **Format.** One row per file: `old<TAB>new`, both repo-relative.
  - A directory row (the tui crate's `src/pty/` to `src/platform/pty/`) maps every file below it.
  - A file row overrides a directory row.
  - A `.proptest-regressions` seed is mapped beside its source. A `proptest-regressions/**.txt` seed follows
    its `proptest!` block, by the rename rule of R3.4.
  - Rows are derived from the R3 and R4 tables. The tables are the decision, and the mapping is their exact
    form.

### R6.2 The steps, in a dedicated worktree on fresh `main`

The old tree stays available as the reference throughout: it is `main` itself, read with `git show main:…`.

1. **Validate the mapping.** Nothing is written when any of these holds:
   - an `old` path does not exist;
   - two rows resolve one source file to two targets;
   - two source files resolve to one target;
   - a target already exists outside the mapping;
   - a file under a mapped directory is left unmapped;
   - a `mod.rs`/`x.rs` pair would collide under M1.

   **Every file is mapped exactly once:** the resolved list must equal, as a multiset, `git ls-files` under the
   mapped roots. The script prints the list, its size and a SHA-256 of it, so a re-run on the same `main` is
   checkably the same move.
2. **Move: `git mv`, one per resolved row.**
   - This replaces copy-then-delete, which the maintainer first proposed, and gives the same result. Each
     `git mv` refuses a missing source or an existing target, so nothing is copied twice or left behind.
     The index then holds exactly the renames, so the commit is R100 by construction, with no delete step to
     get wrong and no copy to compare.
   - After the last row, the script checks that no file is left under a mapped old directory.
3. **Cut inline unit tests, where a leaf became a directory module (U2).**
   - The statement scanner (the M2′ checker's, R1) finds the `#[cfg(test)] mod tests { … }` item.
   - Its body goes, unindented, to `foo/tests.rs`, and the item is replaced by `#[cfg(test)] mod tests;`.
   - The `proptest-regressions/<old>.txt` of a `proptest!` block inside it is renamed by R3.4's rule, for
     example `term_grid.txt` → `vterm/grid/tests.txt`.
   - The same step renames `*_tests.rs` to `tests/<topic>.rs`.
   - This step writes content, so it belongs to commit 2. Commit 1 holds only the `git mv` renames.
4. **Commit 1: the pure move.**
   - **Check:** `git diff --name-status -M100% HEAD~1 HEAD` prints only `R100` lines, one per resolved row,
     and its count equals the list.
   - The tree does not compile at this commit, as expected.
5. **Commit 2: the mechanical rewrite**, derived from the same mapping.
   - **The module-path map.** Each moved file's old and new module path, from the mapping and the `mod`
     declarations. For example, `crate::pty` → `crate::platform::pty`, and `ruse_tui::term_grid` →
     `ruse_tui::vterm::grid`.
   - **The declarations.**
     - Each new grouping folder (`platform/`, `vterm/`, `ui/picker/`, …) gets a generated `mod.rs` under M2′,
       holding its child `mod` declarations and nothing else.
     - Each child keeps the visibility and attributes of its old declaration (`pub`, `pub(crate)`,
       `#[cfg(unix)]`, `#[cfg(test)]`, doc comments).
     - The grouping module's own declaration takes the widest visibility among its children. It carries
       `#[cfg(unix)]` when every child is unix-only.
     - The old parent loses the moved declarations.
     - `pub use` is generated only where an item's path is kept on purpose (the M2′ extraction, slice 4).
       In-repo consumers are rewritten rather than aliased, so there is no root `pub use` (§ Rejected
       approaches).
   - **References, by a token-aware pass, not `sed`.**
     - **Which tokens it reads.** A path is `crate`, `self`, `super`, a crate name, or a **bare first
       segment**, followed by `::ident` segments, at an identifier boundary. The pass never edits inside an
       identifier or a longer path (`ruse_tui::ptyx`).
     - **How a bare first segment resolves.** It must name a module the current file declares (`mod
       feed_cmdline;`), or one it brings in by `use` (as `use feed_cmdline::…` does in `input/mod.rs`).
       Any other bare segment is left alone.
     - **How each path is rewritten.**
       - It is resolved to an absolute old module path, then mapped by longest prefix.
       - It is written back as `crate::…`. It stays relative when both ends stayed inside one moved subtree.
     - **Grouped `use` trees** (`use crate::{pty, term_grid::Grid}`) are parsed and split by their new roots.
       A tree the parser cannot handle is reported and left for the residue.
     - **Comments count.** Module paths in `///` and `//!` comments are rewritten too. That covers the 214
       intra-doc links of the form ``[`crate::…`]`` in 208 lines, plus `super::` links.
     - **Strings count when they are paths.** In `tests/`, crate-relative `"src/…"` strings and repo-relative
       `"apps/…"` / `"crates/…"` strings are rewritten when they name a mapped file. Other strings are not
       touched.

     The pass covers:
     - `crate::…`, `super::…` and `pub(in crate::…)` in `src` (96 `pub(in …)` and 122 `super::super` today);
     - `ruse_tui::…` and `ruse_core::…` in `tests`, `benches` and `fuzz`;
     - `#[path]`, `include_str!` and `include_bytes!` arguments, re-relativized from the file's new location
       (6 include sites today, 4 of them `../`-relative);
     - `clippy.toml` paths;
     - file-path citations in `spec/**`, `docs/**` (outside dated records), `AGENTS.md`, `CONTRIBUTING.md`
       and comments;
     - the path-keyed tables of R7:
       - generator `OUT` paths, `size_scan.py` `EXEMPT_FILES` and `check.py` `SRC_REF_ALLOW`;
       - `architecture.yaml` scan paths and the `quarantine.yaml` keys;
       - the guard tables, including the crate-relative ones;
       - the `rust-macos` path list.
     - the merge-gated `spec/change-kinds.yaml`. Because the pass rewrites it, that PR goes to the
       maintainer (R6.4).
   - **Macro bodies.**
     - Measured: no `macro_rules!` body names a `super::` or `crate::` path today (10 definitions in 7 files).
     - The bodies name items bare, which resolve at the call site: `each_picker!` names `Overlay::…`, and
       `fault!` names `FAULT` and `Step`.
     - So the pass does not enter macro bodies. A call site that moves away from those names is residue.
6. **Compiler-driven residue.** `cargo check --workspace --all-targets` runs once, and only the errors it
   reports are fixed by hand. The expected kinds:
   - visibility aimed at a parent that changed, such as `pub(super)` items reached by a former sibling (for
     example, `grammars`' items become `pub(crate)`);
   - `macro_rules!` textual-scope order, where a macro must be declared before the `mod` that uses it, and the
     generated declaration order differs;
   - a macro call site that moved away from the bare names its body uses;
   - `use super::*` glob imports in tests, which now see a different parent;
   - `use` trees the parser reported;
   - paths built in strings or macros that the pass cannot see.

   The residue goes into commit 2, and is also saved as a patch (R6.4). A residue kind that recurs across
   slices becomes a script rule, with a test.
7. **Verify.**
   - `cargo nextest list --workspace --message-format json` runs before and after. The before list, mapped
     through the module-path map, must equal the after list, and the ignored count must match
     `gov quarantine`.
   - Then the intra-doc link check runs (R6.3), followed by `python3 tools/ruse.py verify --full`.

### R6.3 What makes a missed rewrite loud

- **The slice-0 PRs run before any move:**
  - `source_scan` fails on a scan path that matches no file;
  - generators assert that their output path exists;
  - `gov proptest_seeds` fails on a misplaced seed;
  - the self-re-running tests use `module_path!()`;
  - broken intra-doc links fail. `[lints.rustdoc] broken_intra_doc_links = "deny"` goes in **each crate's**
    `Cargo.toml`: `apps/tui/Cargo.toml` beside its existing `[lints.rust]` table, and `crates/core/Cargo.toml`.
    The per-crate tables mirror the per-crate clippy plan (R1).
    - The root `Cargo.toml` is a virtual manifest, and a `[lints]` table there fails to parse (probed in
      round 3: cargo exits 101).
    - `[workspace.lints]` would bind only crates that set `lints.workspace = true`, and that key cannot sit
      beside `apps/tui`'s local `[lints.rust]`.
    - A `cargo-doc` verification step runs `cargo doc --workspace --no-deps --document-private-items`.
      `--document-private-items` is required because most links sit on private items.
    - The PR shows the lint is applied: a planted broken link fails the step on its first run.
- **The `cargo-doc` step needs a CI twin.** `tools/tests/test_ci_registry.py` requires every
  `spec/verification.yaml` step to run in CI, so the step needs a matching `ci.yml` step.
  - `.github/workflows/**` is merge-gated, so that slice-0 PR goes to the maintainer.
  - No step environment change is needed: the lint level lives in the crates' `Cargo.toml`, not in
    `RUSTDOCFLAGS`.
- **Code paths** fail to compile.
- **`clippy.toml` paths** fail through their canaries.
- **`quarantine.yaml` and PRD `verify:` paths** fail `gov quarantine` and `spec-validate`.
- **Guard tables** fail their own tests when a pinned file is missing:
  - `term_grid_cell_store.rs` (14 path strings, including `VALUE_TYPE_IMPLS` at l. 461-463 and the
    `src/screen.rs` branch at l. 518);
  - `no_unregistered_threads.rs` (16);
  - `lsp_raw_boundary.rs` (13);
  - `no_usize_coords.rs` (3, all fixture names).
- **`change-kinds.yaml`** is the one silent consumer left. It is merge-gated; the script rewrites it, and the
  persist PR lists the diff for the maintainer.

### R6.4 Squash merge, rebase, blame

- **Squash merge folds the two commits into one on `main`.**
  - The two commits exist for review, and for the R100 check.
  - On the squashed diff, `git diff -M --name-status origin/main...HEAD` must show every resolved row as a
    rename at git's default 50% similarity; a row that does not pair fails.
  - Rows under 90% are reported, not failed. A short `mod.rs` whose declarations changed, or a file that lost
    its inline tests to `tests.rs`, can fall under 90% and still be the same file.
  - The squash hash is what goes into `.git-blame-ignore-revs`.
- **`.git-blame-ignore-revs`** does not exist today; slice 1 creates it.
  - GitHub's blame view honours a file of that name at the repository root.
  - Local blame needs `git config blame.ignoreRevsFile .git-blame-ignore-revs`; `scripts/bootstrap.sh`
    prints that line.
  - Each move PR adds the previous move's squash hash, and a final one-line `chore` PR adds the last one.
- **When `main` moves, the move is re-run, not rebased.**
  - Re-run the script on fresh `main` in a fresh worktree, then `git apply` the saved residue patch. A hunk
    that fails is redone by hand.
  - A rebase of a mass rename re-conflicts on every file another PR touched. A re-run starts from the new
    contents.
- **One area per PR.** A move PR merges when no open PR touches its paths. `gh pr list` is checked before the
  PR opens and again before it merges.
- **Waits and gates.**
  - Every move PR waits for `rust-macos`.
  - Merge-gated diffs go to the maintainer: `spec/change-kinds.yaml` in the persist PR, the `ci.yml` step in
    slice 0 (e), and `.github/workflows/fuzz.yml` if a slice touches it. No slice is planned to touch
    `fuzz.yml`: #2815's fix is its own PR.
- **Rollback:** revert the squash commit.

### R6.5 Slices

| Slice | What | Why here |
| --- | --- | --- |
| 0 (#2820-#2824) | **Fix-the-rule PRs and the move script, before any move:**<br>(a) #2820: the 11 self-re-running sites move to `module_path!()`, with `N passed` assertions and a mutant (R3.5);<br>(b) #2821, after #2817: `proptest_cases::beside` with `WithSource`, used by every integration config; `proptest_seeds` extended (R3.4);<br>(c) #2822: `source_scan` fails when a non-glob scan path matches no file, and each generator asserts its output path exists before writing (R7);<br>(d) #2823: `tools/layout_move.py` with its tests: mapping validation, exactly-once `git mv`, the R100 check, the inline-test cut with the seed rename, and the token-aware rewrite on fixture trees (identifier boundaries, bare first segments, `use` trees, `super::`, doc links, `"src/…"` strings, `#[path]`, `include_str!`), plus declaration generation;<br>(e) #2824: the intra-doc link check: `[lints.rustdoc]` in `apps/tui/Cargo.toml` and `crates/core/Cargo.toml`, the `cargo-doc` verification step (proven by a planted broken link) and its `ci.yml` twin (maintainer-merged) | Every silent break in R7 is loud, and the move tool is tested, before the first move |
| 1 (#2825) | The `apps/tui/tests` areas, one or two per PR, `guards` first (it needs no PTY), then `crates/core/tests`, with core's `common/` → `support/` and `source_scan` moved to core (R3.3). Also `.git-blame-ignore-revs` and the R3.6 measurement | Nothing imports a test file except `support/`. After RFC-0053 slice 2 |
| 2 (#2826) | The checker (P1-P5, P7), the generated ratchet, the rewritten `module-layout.md` (Appendix A), the R2 predicates, and the `arch deps` tally | Rules are checked before the bulk moves, so later PRs only delete rows |
| 3 (#2827) | One PR per `apps/tui/src` folder of R4.1, each carrying its R4.2 groups, its unit-test cut (R6.2 step 3) and its renames. Then the clippy lint for `apps/tui` | Each file moves once |
| 3b (#2828) | `syntax::tree`: tree ownership leaves `highlight/cache.rs` (R4.1), and `app/indent_keys.rs` gets the tree from `syntax`. A `refactor`, tracked in #2828 | A behaviour change, kept out of the moves |
| 4 (#2829) | The M2′ extraction, one area per PR (`refactor`). Moving `impl Cell` out of `screen/mod.rs` changes the file the INV-CELL guard pins (`term_grid_cell_store.rs`, `VALUE_TYPE_IMPLS` and the l. 518 branch), so that PR updates the pin and shows the guard still rejects a planted second `impl Cell` | A real refactor, with the full suite per PR |
| 5 (#2830) | `crates/core/src` (R4.4), then its clippy lint | Its public paths ripple into `apps/tui`, so it moves once, last |

## R7. Every site that keys on a name

"Loud" means a stale entry fails a check. "Silent" means it does not, and slice 0 makes it loud where it can.
"Rewritten" means the R6 script rewrites it from the mapping.

| Site | Keys on | Count today | Stale is |
| --- | --- | --- | --- |
| `tests/quarantine.yaml` (`gov quarantine`) | `<file>::<fn>` | 6 entries: 2 in integration files, 4 in `src/` | loud; rewritten |
| `spec/PRD.yaml` `verify:` | paths | 40 occurrences of `apps/tui/tests/…` on 16 `verify:` lines (18 with `crates/core/tests`) | loud for done features (spec-validate 5d'); rewritten |
| `spec/design-requirements.yaml` | `path::fn` | 19 `apps/tui/tests` paths | warns (`docs check`); rewritten |
| `spec/POLICY.yaml` `evidence_tests` | paths | 2 | loud (spec-validate); rewritten |
| `spec/contracts/persistence-format.yaml` | paths | 2 | warns; rewritten |
| `spec/change-kinds.yaml` (**merge-gated**) | `^apps/tui/src/persist/(rj01\|rjs0)\.rs$`, `persist/journal(\.rs\|/)`, `remote/protocol\.rs$` | 3 | **silent**: once `rj01/mod.rs` exists, `rj01.rs` stops matching. The persist PR widens the pattern to `(rj01\|rjs0)(\.rs$\|/)` and goes to the maintainer |
| `spec/architecture.yaml` scan paths | `input/**`, `app/session/…` (l. 56-57), core's 9 + 2 | — | **silent** for a non-glob path that matches nothing (`intercepts.rs`, R4.1). Rewritten; slice 0 (c) makes it loud |
| `clippy.toml` `disallowed-methods` | `ruse_tui::trust::*`, `ruse_tui::app::dispatch::*`, `ruse_core::document::*` and three more | 2 + 3 + 21 | loud (canaries); rewritten |
| Generators with hard-coded outputs | `tools/parity/case_tables.py:44` (`crates/core/src/case_tables.rs`), `tools/parity/char_classes.py:34` (`char_class_table.rs`), `tools/parity/gen_ex_table.py:29` (`input/ex_table.rs`), `tools/parity/collect_ex_lines.py:28` (`input/ex/dt2_lines.txt`) | 4 | **silent**: a stale path writes a stray file. Rewritten; slice 0 (c) asserts the path exists, and P1 flags an undeclared `.rs` |
| `tools/rusekit/arch/size_scan.py:29-34` `EXEMPT_FILES`, `EXEMPT_FNS` | paths | 4 (`case_tables.rs`, `input/set_cmd/table.rs`, `ex_cmd/samples.rs`, `input/emacs.rs`) | silent (a stale exemption stops exempting; size is guidance); rewritten |
| `tools/rusekit/docs/check.py:52-54` `SRC_REF_ALLOW` | `(file, path)` | 3 | silent (a stale row is unused); rewritten |
| `tools/rusekit/arch/exemptions.py:96, 123, 217-238` | the test-path predicate | — | the trust check widens with it (R2) |
| `tools/rusekit/gov/design_code.py:167` | `/tests/` | — | unchanged by intent (R2) |
| Live source-path citations | `apps/…` and `crates/…` paths in `docs/`, outside dated records and proposed RFCs | 354 citations in 33 files, plus 256 in `spec/` outside `DECISIONS.md`; 55 unique `apps/tui/tests/*.rs` paths among them | warns (`docs check` lists them); rewritten |
| `docs/operations/github-workflow.md` §6, `AGENTS.md` | the `rust-macos` path list | 1 list, in 2 places | silent (prose); rewritten. It becomes `src/platform/**`, `src/sched/**`, `src/vterm/buffer/**`, `src/persist/**`, `lsp/process.rs`, `remote/transport.rs`, the test areas `lifecycle`, `terminal`, `vterm` and `remote`, plus `session/resource_bounds.rs` and `cmdline/shell_options.rs` |
| `docs/design/rich-rendering.md` | the F-031 file map | — | silent (prose); rewritten |
| CI workflows' `--test` | binary names | 0 | — |
| `tools/parity/gen_sessions.py:369` | `--test parity_compare` | 1 | loud (unknown target) |
| `tools/parity/vttest_record.py:18`, `tools/parity/pattern_oracle.py:52`, `docs/design/vim-regex.md`, `docs/operations/testing-and-benchmarks.md` | `--test` names in prose | 4 | silent (prose); a binary-name map is part of the area mapping |
| RFC-0053's `binary(pty_e2e)`; slice 2's `.config/nextest.toml` | binary names | 1 example; the config has no binary filter | the example is a dated record. `testing-and-benchmarks.md` gets `binary(lifecycle)` |
| `support/`, `parity_ratchet/`, `source_scan/`, core's `common/` | `mod support;` in 60 files; the `hygiene` `#[path]` in 14; `mod parity_ratchet;` in 3; `mod source_scan;` in 6; core→tui `#[path]` in 2 (reversed to tui→core, R3.3); `proptest_cases` includes on #2817 (core `src/lib.rs`, 4 core tests, tui `src/lib.rs`, 7 tui tests) | — | loud (compile); rewritten |
| `apps/tui/src/lib.rs:152,166`, the four benches, `apps/tui/benches/lsp_pos.rs:19` | `#[path]` | 7 | loud; re-relativized |
| `include_str!` / `include_bytes!` | file-relative paths | 6 | loud (compile); re-relativized |
| `apps/tui/tests/fixtures/` | `CARGO_MANIFEST_DIR` joins | — | unchanged |
| Proptest seeds | the source path | 24: 5 beside integration tests, 19 under `<crate>/proptest-regressions/` | silent today; loud after slice 0 (b); mapped with their sources |
| `.github/workflows/fuzz.yml:36` | `*.proptest-regressions` | 1 glob | unaffected; #2815 adds the source seeds |
| Guards that list or scan test paths | `debug_hook_guards.rs` (`ALLOWED`, `SUPPORT`, `SELF`), `no_stray_scratch_dirs.rs` (`REQUIRED`, `HUNG_UP`, `CWD_CHANGERS`, `BIN_NAMERS`, `FRAME_WRITERS`, `SELF`, `BIN_SPAWNER`, `FRAME_BUILDER`), `no_process_ids.rs` (`SCANNED`), `source_scan/mod.rs` | — | rewritten. `debug_hook_guards` and `no_process_ids` are loud; `no_stray_scratch_dirs` is checked per table in the `guards` PR |
| Guards with path strings | `term_grid_cell_store.rs` (14 crate-relative `"src/…"` strings, including `VALUE_TYPE_IMPLS` l. 461-463 and the `src/screen.rs` branch at l. 518), `no_unregistered_threads.rs` (16 repo-relative), `lsp_raw_boundary.rs` (13 repo-relative), `no_usize_coords.rs` (3 fixture names) | 46 | loud (each guard fails on a missing pinned file); rewritten, including the crate-relative strings. Slice 4's `impl Cell` move changes what `term_grid_cell_store.rs` pins (R6.5) |
| Intra-doc links | ``[`crate::…`]`` in `///` and `//!` | 214 in 208 lines | loud after slice 0 (e) (`cargo doc`, `broken_intra_doc_links = "deny"`); rewritten |
| `tools/tests/test_verify_cache.py:745-751`, `tools/rusekit/verify/cache.py:92` | Rust walker paths | 4 rows | loud; rewritten |
| Self-re-running tests | test names | 11 (R3.5) | fixed in slice 0 (a) |
| `fuzz/fuzz_targets/*.rs` | `ruse_tui::fuzz_entry`, `headless`, `keys::decode`, `persist::rj01::replay` | 4 paths | loud through the `fuzz-check` verify step; rewritten |
| Paths in comments: `apps/tui/tests/fixtures/lsp/scripted_server.py`, `fuzz/fuzz_targets/key_session.rs`, `tests/parity/*/known-divergences.txt`, `tools/parity/fixtures/nvim/*.jsonl` | paths | 12 files | silent (prose); rewritten |
| `use ruse_tui::<module>` in tests and benches | public paths | `headless` 64 (stays), `persist` 25 (stays), `term_grid` 11, `input` 8, `shell` 5, `remote` 5; `screen`, `line_index`, `keys`, `highlight`, `child`, `caps` 2 each; `folds` 1 | loud (compile); rewritten |
| Outside the repo: agent briefs, memory notes, `chain-pr.sh` | paths, binary names | — | silent; updated with slice 1, and resolvable through `tools/layout_moves/` |

## Reference Invariants

- **None changes.** The layout carries no behaviour.
- **The scans behind INV-DOC-VIEW, INV-KEY-ROUTE and the input boundary key on paths.** R4 keeps those paths
  or makes them a glob (R4.4). Each move PR shows `ruse arch deps`'s per-scan file counts unchanged, or grown
  only by the files a glob newly covers.
- **The clippy bans behind INV-CHILD, INV-TRUST-1, INV-CMD-PATH and INV-TXN key on module paths.** They are
  loud through their canaries.

## Failure modes & Recovery

| Failure | Caught by | Recovery |
| --- | --- | --- |
| A file is unmapped, double-mapped or left behind | the script's mapping validation and exactly-once `git mv` (R6.2) | fix the mapping and re-run |
| A doc link goes stale | the `cargo-doc` step (slice 0 (e)) | fix the rewrite rule |
| Commit 1 changes content | the `R100` check | re-run the script |
| A test is lost or doubled | the `--list` diff (R6.2) | fix it in the PR |
| A self-re-running test runs 0 tests | its `N passed` assertion (slice 0) | — |
| A seed file is left behind or misplaced | `gov proptest_seeds` (R3.4) | map it, and re-run |
| A scan path or generator output goes stale | slice 0 (c) | fix the mapping or the rewrite rule |
| A `change-kinds.yaml` pattern stops matching | R7 lists it; the persist PR changes it | maintainer merge |
| An open PR conflicts with a move | the open-PR check | merge one first, then re-run the move script (R6.4) |
| A rule turns out wrong | review | amend D-097, or revert |

## Security impact

None. No code path, permission or dependency changes.

## Performance impact

- **Run time:** no change intended.
- **Build time and disk:** measured in slice 1 (R3.6), including the per-area rebuild.

## Compatibility & Migration

- **No user-facing change.**
- **For contributors:**
  - `--test pty_e2e` becomes `--test lifecycle`;
  - `binary(pty_e2e)` becomes `binary(lifecycle) & test(/^e2e::/)`;
  - blame skips the moves once the `git config` line is set;
  - an old path is resolved through `tools/layout_moves/`.
- **Open branches** conflict once per area.

## Rollback

- **Per slice:** revert the move PR. Slice 0's fixes stay, since they are correct under either layout.
- **The checker:** reverts with its doc.
- **How long a revert stays cheap.** Every later PR writes against the new paths. The move is reversible in
  principle and permanent in practice after slice 3, which is why it is an RFC.

## Whole-project lens

- **Profiles:** test areas `vim` and `emacs` keep both parity harnesses.
- **Build profiles:** `cfg_attr(not(debug_assertions), ignore)` stays on the items, so `rust-release` sees the
  same `--list` set.
- **Platforms:**
  - 61 `#![cfg(unix)]` test files keep their gating.
  - `#[cfg(unix)]` module declarations move with their attributes into `platform/mod.rs` and `vterm/mod.rs`.
  - Every move waits for `rust-macos`.
- **Remote:** `remote/` keeps its name, both in `src/` and as a test area.
- **Plugin API (deferred, D-039):** a future plugin host is a new crate, under R4.3.
- **Fuzz:** its four public paths are covered (R7), and `fuzz-check` is loud.
- **dupfind:** its `--tests` predicate is reconciled (R2).
- **Design requirements:**
  - OPS-003: the quarantine keys change, and the check stays loud.
  - DET-006: guarded by R3.4.
  - CONTRIB-001: served by F1 and R4.3.
  - XPLAT-005: no change.

## Observability

- `docs check` prints the P-rule errors and the remaining ratchet rows. The row count is slice 4's progress.
- `ruse arch deps` prints the folder SCC tally.
- `layout_move.py` prints the resolved list, its SHA-256 and its residue report.

## Alternatives

| Option | For | Against | Verdict |
| --- | --- | --- | --- |
| (a) This RFC | one criterion; one checker; folders found by name, behaviour by file name, tests by behaviour; a checkable extension rule; scripted moves | one large move; the slice-4 extraction; every branch conflicts once | adopted |
| (b) `x.rs` + `x/`, with `mod.rs` banned | the majority form; 16 renames | the module's code sits outside its folder | rejected (Q1) |
| (c) `mod.rs` with code | no extraction | behaviour is found only as `mod.rs`, which fails F1 | rejected |
| (d) M2: no data in `mod.rs` either | the simplest rule to state | types leave their owner and fields become `pub(super)` across siblings (rejected 2026-08-19); about 42 100 lines move instead of about 25 300 | rejected (Q2) |
| (e) Test areas by harness (`pty/`, `pty/lsp/`) | mirrors how a test runs | LSP, persist and Emacs tests split by harness; paths need 3 segments | rejected (Q4) |
| (f) One integration binary | the fewest links | `--test <area>` is gone; one abort ends the suite under `cargo test`; deeper paths | rejected |
| (g) Layers with a dependency gate | catches cycles | there is one 11-folder SCC today, so the gate fails at once | rejected now; the tally is the trigger |
| (h) A `ruse-test-support` crate now | no `#[path]` | a new crate with one consumer | deferred to its trigger (Q5) |
| (i) Rename only, no moves | small | the 53-entry top level and the flat tests stay | rejected |
| (j) Moves by `git mv` and hand edits | no tool to write | slow, token-heavy, error-prone across about 600 files; a rebase re-conflicts on every file | rejected (Q15) |

## Rejected approaches

- **A line cap for `mod.rs`.** It lets a short `fn` through, and it fails long module docs.
- **A name-content check.** It would flag 116 of the 228 type-holding files.
- **A layout guard per rule.** Every rule is a P-rule of the one checker. The seed rule extends the existing
  seed checker.
- **Glob ratchet rows.** Per-file generated ceilings fail on growth; a glob does not.
- **Unit tests before source folders.** Every `*_tests.rs` would move twice.
- **Rewriting dated records.** They quote the tree as it was.
- **Root `pub use` aliases for moved modules.** They give one module two names. Instead, in-repo consumers are
  rewritten.
- **Renaming `highlight` to `syntax`.** `highlight` keeps its name.
- **One `syntax/` folder holding all of highlight.** Its parse-tree charter would be false for `org` and
  `search` (Q11).
- **A top-level `view/`.** It collides with core's `View` (INV-DOC-VIEW).
- **A naive `sed` over paths.** It edits inside identifiers and longer paths, and it cannot split `use` trees
  (R6.2).
- **Rebasing a move PR.** A re-run on fresh `main` is cheaper and exact (R6.4).

## Trade-offs

**Gained:**
- folders found by name, behaviour by file name, tests by behaviour;
- one checked place for every new file, and a checkable rule for growth;
- tree ownership named by a folder;
- the INV-DOC-VIEW scan as a glob;
- silent breaks made loud by slice 0;
- moves that are reproducible, reviewable as data, and cheap to redo;
- fewer test binaries, by an amount to be measured.

**Paid:**
- one large move, with conflicts once per area;
- the move script and its tests;
- a refactor of the behaviour in 79 files, plus the `syntax::tree` extraction;
- test names one segment longer;
- one rule set, kept in one doc and checked by one checker.

## Re-evaluation conditions

- **The folder SCC tally falls, or a folder's blocking edges reach zero.** Reopen a layering gate, or a crate
  split for that folder.
- **A folder passes about 20 entries.** Regroup it by N7, or by charter.
- **Permanent exception rows keep coming.** A rule is wrong: amend it.
- **A test needs its own process under `cargo test`.** Give it a one-file area, with a P3 row.
- **nextest is rolled back.** Review R3.5 again.
- **A second crate consumes the test helpers.** Create `ruse-test-support` (R3.3).
- **The residue of a slice stays large.** Add script rules before the next slice.

## Resolved questions

On 2026-12-26 the maintainer delegated every question, and made some calls directly; those are marked. Each
question is decided as follows.

1. **Q1. Module form:** `foo/mod.rs` everywhere. The folder is the module (the maintainer's direction).
2. **Q2. `mod.rs` content: M2′ (maintainer's call).** Declarations and data, no behaviour. This keeps privacy
   without `pub(super)`, and moves about 25 300 lines instead of about 42 100.
3. **Q3. Unit-test threshold:** a leaf keeps its tests inline at any size, and 300 lines is a split trigger. A
   hard threshold would force 25 leaves into directories with invented names.
4. **Q4. Test areas:** by behaviour, named after the source folder where one exists: 14 + 5 binaries, with the
   four placement calls as listed. That is how a reader looks for a test.
5. **Q5. Shared helpers (maintainer's call):** one `#[path]` per area root now. `ruse-test-support` waits for a
   second consuming crate; one consumer does not pay for a crate.
6. **Q6. `observe/`** holds `log`, `cache` and `debug_env`. `diagnostics` would collide with LSP diagnostics.
   `health` and `recover` go where their dependencies put them.
7. **Q7. `crates/core`:** regrouped, last. The `text/` glob closes the gap where a new file goes unscanned,
   and its 42 entries have the same problem.
8. **Q8. Order:** slice 0 comes first (the rule fixes and the move script). Then tests, the checker, one PR
   per source folder, the tree extraction, the M2′ extraction, and core. Each file moves once.
9. **Q9. `vterm/`** holds the `:terminal` emulator: one domain with one name, distinct from
   `platform/terminal`.
10. **Q10. Self-re-running tests:** `module_path!()` plus an `N passed` assertion, in slice 0, at all 11
    sites. That rule removes a break that every move would otherwise hit.
11. **Q11. `syntax/` and `highlight/` are split by role.** The maintainer called `highlight`'s name; the split
    is measured in R4.1.
    - `syntax/` holds the parse tree and the features that read it: `grammars.rs` now, `indent/`, and `tree`
      from slice 3b. A feature takes `&Tree` from its caller; only `syntax::tree` owns the tree, so no feature
      reaches into `highlight` and no cycle forms before 3b.
    - `highlight/` keeps its name and stays at the top level. It "produces styled spans for the window render,
      whatever the source": `captures`, `markdown`, `org`, `search`, `faces`, `cache`.
    - The reason is the measured roles. `org` is a line scanner and `search` is regex spans, so a parse-tree
      charter cannot hold them. The tree is a separate thing that `indent` also needs
      (`app/indent_keys.rs:28-30`), and today it is hidden under `highlight`.
    - It adds no back-edge (`syntax` names no `crate::` path), touches no architecture-scan path, and passes
      N1-N7.
12. **Q12. Proptest seeds:** `proptest_cases::beside(n)`, which is `WithSource` over the shared `cases(n)`, is
    used by all 10 persisting integration configs, and checked by `gov proptest_seeds`.
    - Source unit tests keep `SourceParallel`, with the block-follows rename rule.
    - Reason: proptest's default would drop the area segment and merge same-stem seeds.
    - `cases(n)` stays as it is, so `RUSE_PROPTEST_SCALE` and `PROPTEST_CASES` keep fuzz.yml's deep tier
      working.
13. **Q13. Interim before the tree extraction:** `grammars.rs` goes to `syntax/` in the move PR.
    - Both interim options have zero back-edges.
    - Moving now moves the file once, not twice.
    - The file already holds an indent fact (`nvim_indenter`).
    - The cost is `pub(super)` → `pub(crate)` on its three functions and its table.
14. **Q14. F-031's home:** one family in two folders, by role, and each charter says so.
    - The decorations go in `highlight/` (`markdown`, `org`).
    - The pixels go in `ui/image/` (`graphics`, `files`, `format`), and the frame step in `ui/render/image.rs`.
    - `docs/design/rich-rendering.md` keeps the file map.
    - Reason: the decorations are cached and keyed with the other spans in `highlight/cache.rs`. The pixel
      code is terminal output, and `platform/clipboard` also uses `graphics`. One F-031 folder would mix span
      production with escape-byte lowering.
15. **Q15. Move method (maintainer's call, refined):** one mapping file drives every edit.
    - It runs in a dedicated worktree on fresh `main`, as two commits: a `git mv` per row (R100 by
      construction), then the mechanical rewrite, the inline-test cut and the compiler-driven residue.
    - It uses `git mv` instead of copy-then-delete. The result is the same, and `git mv` refuses a missing
      source or an existing target, which leaves no copy to compare and no delete step to get wrong. The
      mapping, the exactly-once check and the re-run property are unchanged.
    - When `main` moves, the script is re-run, not rebased.
    - Reasons: hand edits across about 600 files are slow, cost tokens and miss sites. A script that is
      tested once is reused by every slice, and its output is checkable: every file exactly once, R100, and an
      empty `--list` diff.
16. **Q16. Script and mapping location:**
    - The script is `tools/layout_move.py`, tested in `tools/tests/`.
    - The mappings are `tools/layout_moves/<slice>.tsv`.
    - Reasons: the mapping is the script's input, pinned by its tests, and it stays as the `old → new` record.
      It is outside every merge-gated path, and it does not touch `tools/ruse.py`.
17. **Q17. Cross-crate test helpers:** they live in core, the dependency root. `proptest_cases` and
    `source_scan` (moved from tui) go in core's `tests/support/`, and tui reaches them through one
    `#[path]` row. `ruse-test-support` stays deferred.
    - Reason: the includes follow an existing dependency, and the files need only std and proptest.
    - The restated trigger (R3.3) is a consumer without that dependency, or a helper that needs more.
18. **Q18. N7's positions:** the shared token must be in the same position, and a one-token stem counts for
    both positions.
    - Reason: mixed positions would fire on core's `undo`/`undo_cursor`/`line_undo` and split one feature.
    - The rerun finds 8 groups, including `trace/replay/`.
    - N7 wins over the depth guidance.
19. **Q19. The squash check:** every resolved row must pair as a rename at git's default 50%, and rows under
    90% are reported.
    - Reason: exempting `mod.rs`/`lib.rs` by name would hide a real loss in those files.
    - A short `mod.rs` that gains declarations, or a file that loses its inline tests, can legitimately fall
      under 90%.
20. **Q20. Capability detection:** `caps/` and `terminal/capabilities.rs` merge into `platform/terminal/caps/`
    (with `detect.rs`).
    - Reason: they are one feature (F-010), split between parsing and tty IO under two names. F1 then finds
      both as `caps …`.

## Review log

**Round 1 (independent review, 2026-12-26): NOT READY.** The direction holds and the counts mostly verified.

Must-fix findings, and their fixes:
1. **Proptest seeds under R3.** proptest 1.12's `SourceParallel` was read. It walks up to the first `lib.rs`
   or `main.rs`, so a `tests/<area>/main.rs` drops the area segment.
   - Added R3.4, the `WithSource` helper, and the `proptest_seeds` extension in place of P6.
   - #2815 stays compatible.
2. **`self_named_module_files` cannot carry ratchet rows.** It is crate-level, and it has a `#[path]` false
   positive.
   - P1 now owns M1 by path.
   - The lint is enabled per clean crate, as a second guard (R1).
3. **The second level stayed flat.**
   - Added N7, which is checkable and is the extension rule.
   - Added the R4.2 tables, and the 7 groups N7 finds on the proposed tree.
4. **R7 missed consumers.**
   - Added the generators, `size_scan.py:29-34`, `docs/check.py:52-54`, `exemptions.py` (the widened trust),
     `design_code.py:167` and `architecture.yaml:56`.
   - Re-measured the live citation counts: 354 in 33 docs files, plus 256 in `spec/`. The review's 415 in 42
     used another scope.
   - Added the fuzz paths and slice 0 (c).
5. **There are 11 self-re-run sites, not 7.** All 11 are listed and fixed in slice 0 (a).

Should-fix findings, all taken:
- M2′, with the maintainer's call.
- Generated per-file ratchet rows, and P7 for `#[path]`.
- The `ruse-test-support` trigger.
- Placements:
  - `screen` gets its own folder.
  - `health` → `app`, `recover` → `persist`, `codes` → `ui`, `breakcheck` → `platform/terminal`.
  - `terminal/input` is flattened.
  - `ui/window/` replaces `view/`.
  - `syntax/` and `highlight/` are split by role, and the interim is measured (Q11, Q13).
  - F-031 is placed as one named family (Q14).
- The crate-candidate column, and the warn-only SCC tally.
- Charters, P3's area table, the src-name rule for areas, the new-crate rule, and the walk-through.
- The D-096 amendment bullet.
- The per-area rebuild measurement.

Nits, all fixed:
- 159 inline test files; the earlier 161 counted modules, not files.
- 24 seed files, 19 of them mirrored.
- 14 `hygiene` includes.
- `clippy.toml` paths are loud through their canaries.
- The fuzz crate's four paths.
- `fuzz.yml` named as merge-gated.

**The maintainer's additions during round 1** (not findings): the copy-then-swap move and the fully derived
rewrite (R6, Q15, Q16).

**Round 2 (independent review, 2026-12-26): NOT READY.** One must-fix, eight should-fix and five nits.

Must-fix:
1. **The seed plan covered 5 configs; there are 11 files under `tests/`, 10 of them persisting.**
   - All 11 are now listed, with their seed paths before and after (R3.4).
   - The helper is #2817's `proptest_cases.rs`. It gains `beside(n)` and keeps `cases(n)` and its
     environment behaviour.
   - Measured: #2817 is open, not on `origin/main` (`45f8a34f`), so slice 0 (b) follows it.
   - P7 has one cross-crate row. The `source_scan` include is reversed so that both helpers live in core.
   - The `ruse-test-support` trigger is restated (Q17).

Should-fix:
2. **N7.**
   - Now defined by position (Q18), and rerun over both `src/` trees, the test areas and core.
   - The rerun adds `trace/replay/`. N7 is stated to win over depth.
3. **The squash check.** Every row must pair as a rename at 50%, and rows under 90% are reported (Q19).
4. **The token pass.**
   - It now resolves bare first segments through the file's `mod` and `use` items.
   - `super::` in macro bodies was measured at **0**: no `macro_rules!` body names a `super::` or `crate::`
     path (10 definitions in 7 files). The 4 files the review names were not reproduced by this measure: 6
     files contain both a `macro_rules!` and a `super::`, but never inside a body.
   - Bare names in macro bodies are listed as residue.
5. **Intra-doc links.**
   - The pass rewrites module paths in doc comments (214 links).
   - Slice 0 (e) adds `[lints.rustdoc] broken_intra_doc_links = "deny"` and a `cargo-doc` step with
     `--document-private-items`. Round 3 corrected where the lint goes: each crate's `Cargo.toml`, not the
     virtual root.
   - `test_ci_registry.py` requires a `ci.yml` twin for that step, which is merge-gated. A `Cargo.toml` lint
     needs no `RUSTDOCFLAGS` or `step_env` change.
6. **The unit-test cut** is a named script step (R6.2 step 3), with the seed rename rule (R3.4).
7. **Guard path strings.**
   - `term_grid_cell_store.rs`, `no_unregistered_threads.rs`, `lsp_raw_boundary.rs` and `no_usize_coords.rs`
     are added to R7 and R6.3. Measured: 14, 16, 13 and 3 path strings.
   - The pass rewrites `"src/…"` strings, and slice 4 notes the INV-CELL pin.
8. **The `syntax` rule.**
   - A feature takes `&Tree` from its caller, and walk-through case 4 is fixed.
   - `highlight`'s charter now reads "parses injected slices only to colour them".
9. **`app/session`.** It is regrouped as `keys/` (with `snippet` and `route`), `frame/` and `ex/`, with
   `intercepts` left as a sibling.
   - Measured: 26 stems become 20, plus the `mod.rs` M1 adds: 21 entries (corrected in round 3).
   - The key-intercepts scan's explicit `snippet_keys.rs` path is rewritten.

Nits:
- Depth is now worded as 4 directories below `src/` (5 segments with the file).
- `git mv` replaces copy-then-delete (Q15).
- A generated grouping `mod.rs` derives its visibility from its children, and takes `#[cfg(unix)]` when
  every child is unix-only.
- `caps` is merged (Q20).
- Case 5 notes the `ruse-tui` library dependency.

**Round 3 (independent review, 2026-12-26): NOT READY.** One must-fix, two should-fix and three nits.

Must-fix:
1. **`[lints.rustdoc]` cannot go in the workspace root.** The root is a virtual manifest, and the reviewer
   probed it: cargo fails to parse the manifest (rc=101). `[workspace.lints]` would also need opt-in, which
   clashes with `apps/tui`'s local `[lints.rust]`.
   - The table now goes in each crate's `Cargo.toml` (R6.3, slice 0 (e)).
   - The first run of the `cargo-doc` step shows that a planted broken link fails it.

Should-fix:
2. **`source_scan::is_test_file` was missing from the R2 predicate table.** It is now in the table, and moves
   to the `tests`-segment rule in slice 2.
   - The guard self-test fixtures that encode the old suffix rule are flagged: `no_unregistered_threads.rs:292`
     and `lsp_raw_boundary.rs:132`.
   - The move script now lists every string it rewrites inside a guard's self-tests, for review.
3. **Deep-tier counts.** `beside(n)` inherits #2817's scaling decision unchanged. The RFC points to #2817 for
   the measured 16× cost.

Nits:
- The `app/session` count is now 21.
- The dead-code plan is a scoped `#[allow(dead_code, reason = …)]` on each support include.
- D-097 names #2817 as the prerequisite of slice 0 (b).

**Round 4 (independent review, 2026-12-26): READY.** The maintainer accepted the RFC on the delegated terms.
It moved to `accepted/`, D-097 became `decided`, D-096 was amended, and the slices were filed as #2820-#2830
under #2819.

## Slice plan

Tracking issue: #2819.

0. **Fix-the-rule PRs, the tested move script, and the intra-doc link check** (R6.5, slice 0): (a) #2820,
   (b) #2821 (after #2817), (c) #2822, (d) #2823, (e) #2824. Part (e) touches `ci.yml` and goes to the
   maintainer.
1. **Integration-test areas** (#2825), after RFC-0053 slice 2.
2. **The checker** (#2826), the generated ratchet, the doc rewrite (Appendix A), and the `arch deps` tally.
3. **One move PR per `apps/tui/src` folder** of R4.1 (#2827), with that folder's R4.2 groups.
   - The `persist` PR is merge-gated (`change-kinds.yaml`).
   - After the last of them, turn on the clippy lint for `apps/tui`.

   3b. **The `syntax::tree` extraction** (#2828).
4. **The M2′ extraction** (#2829), one area per PR.
5. **`crates/core/src`** (#2830), then its clippy lint.

## Evidence and re-measuring

Run at the repo root, at `28e1a8f0`.

```sh
ls apps/tui/src | wc -l; ls crates/core/src | wc -l                                  # 53, 42
cargo metadata --format-version 1 --no-deps -q | python3 -c 'import json,sys,collections
for p in json.load(sys.stdin)["packages"]:
    print(p["name"], collections.Counter(k for t in p["targets"] for k in t["kind"]))'
                                                                   # ruse-core test 11; ruse-tui test 115
git ls-files '*mod.rs' | wc -l                                                       # 19
find crates/*/src apps/*/src -name tests.rs | wc -l                                  # 38
find crates/*/src apps/*/src -name '*_tests.rs' | wc -l                              # 78
grep -rlE '^\s*mod tests\s*\{' crates/*/src apps/*/src | wc -l                       # 159
ls apps/tui/tests/*.rs | sed 's/_.*//' | sort | uniq -c | sort -rn | head -3         # 49 pty, 7 vim, 6 term
git grep -n -E "(set_var|remove_var|set_current_dir)\(" -- apps/tui/tests crates/core/tests   # 3 literals
git grep -n -E 'run_probe\(|"--exact"' -- apps crates                                # the 11 sites
git grep -c '#\[path = "support/hygiene.rs"\]' -- apps/tui/tests | wc -l             # 14
git ls-files | grep -c proptest-regressions; git ls-files | grep -c 'proptest-regressions/'   # 24, 19
git grep -o -E "(apps|crates)/[a-z_]+/(src|tests|benches)/[A-Za-z0-9_./-]*[A-Za-z0-9_]" -- docs \
  ':!docs/reviews' ':!docs/rfc/accepted' ':!docs/rfc/rejected' ':!docs/rfc/proposed' | wc -l   # 354 (33 files)
git grep -n 'crate::' -- apps/tui/src/indent.rs apps/tui/src/indent apps/tui/src/highlight/grammars.rs  # comments only
git grep -n 'tree_matching\|hl.tree()\|crate::org\|nvim_has_indenter' -- apps/tui/src             # tree and grammar users
git grep -n -E 'include_(str|bytes)!\(' -- apps/tui/src crates/core/src                          # 6 sites
git grep -o '\[`crate::' -- apps/tui/src crates/core/src | wc -l                                 # 214 doc links
git grep -l 'macro_rules!' -- apps/tui/src crates/core/src | xargs grep -l 'super::'             # 6 files, none in a body
git grep -n 'ProptestConfig' -- apps/tui/tests crates/core/tests                                 # the 11 config files
git ls-tree -r --name-only origin/main | grep -c proptest_cases.rs                              # 0 until #2817
grep -oE '"[a-z_/]+(\.rs|/)"' apps/tui/tests/term_grid_cell_store.rs | wc -l                     # 14 (16, 13, 3 for the others)
git grep -c 'pub(in ' -- apps/tui/src crates/core/src | awk -F: '{s+=$2} END{print s}'            # 96
git grep -c 'super::super' -- apps/tui/src crates/core/src | awk -F: '{s+=$2} END{print s}'       # 122
sed -n 336,375p ~/.cargo/registry/src/*/proptest-1.12.0/src/test_runner/failure_persistence/file.rs
python3 tools/ruse.py arch deps
cargo clippy --explain self_named_module_files | head -2
```

Further measurements used short Python scripts over the same tree. Each script first blanked comments,
strings and test items with `rust_discipline.strip_comments_strings` and `source_scan.blank_test_items`.
- **M2′ cost:** the behaviour in the 79 module files is about 25 300 lines (the brace-depth extent of
  top-level `fn`, `impl` and macro items), out of about 42 100 non-test lines.
- **Inline test sizes:** 25 leaves are over 300 lines.
- **Cycles:**
  - the module SCC is 23 of 40 modules;
  - the folder SCC under R4.1 is 11 of 14 folders, with 46 folder edges and 79 module edges;
  - each folder's out-edges were listed.
- **Naming scans:** N3, N4, N6 and N7.
- **Name-content match:** 112 of 228.
- **Scan fit:** the `document → view` forbid list, checked against the `text/` candidates.

### R3.6 measurements (slice 1, recorded 2026-12-27)

Taken from the #2832 PR body: its base `main` against the move, squashed as `1c851a95` (parent `7779f06a`).

| Metric | Before | After |
| --- | --- | --- |
| test targets (`cargo test --workspace`; integration binaries plus the lib and bin unit tests) | 129 | 24 |
| integration binaries in `apps/tui/tests` | 115 | 16 (14 areas and the 2 allocator binaries, R3.5) |
| integration binaries in `crates/core/tests` | 11 | 5 |
| `apps/tui/tests` top-level entries | 118 | 32 |
| tests listed by `cargo test --workspace -- --list` | 4557 | 4559 (the 2 added by #2820 and #2821) |

**Not measured.** #2832 recorded none of the four build numbers R3.6 asks for: the test build cold and after a
one-line library change, the rebuild after a one-file edit inside one area, the `target/debug/deps` size, and
the nextest wall time. The "before" tree for these can still be rebuilt from `7779f06a`. R3.6 claims no number,
so the decision does not depend on them.

## Appendix A: the replacement `module-layout.md`

The text below replaces `docs/contributing/module-layout.md` in slice 2, together with the checker. Until
that PR merges, the current file holds.

> **Module layout and test files.**
>
> The one criterion is findability. A folder is found by its name, code by its file name, and any file by at
> most two path segments (F1). Paths are code.
>
> **Naming.**
> - N1: a folder is a domain noun with a charter.
> - N2: a file is named for one concept and reads as `parent::file`.
> - N3: no stutter.
> - N4: no generic names; `tests/support/` is the exception.
> - N5: test files are named for the behaviour; `_pty` only tells two apart.
> - N6: no two code files share a `parent/file`.
> - N7: three siblings that share a token in the same position form a folder; N7 wins over depth.
> - A file's name and its main type agree (checked in review).
>
> **Modules.**
> - M1: a module with children is `foo/mod.rs`.
> - M2′: `mod.rs` and `lib.rs` hold declarations and data, and no behaviour.
> - M3: a leaf is `foo.rs`.
>
> **Unit tests.**
> - U1: inline in a leaf.
> - U2: `foo/tests.rs` in a directory module.
> - U3: a hub, `foo/tests/mod.rs` + `<topic>.rs`.
> - U4: test-only files are under `tests/` or are `tests.rs`.
> - A leaf test module over 300 lines is a split trigger.
>
> **Integration tests.**
> - `<crate>/tests/<area>.rs` + `<area>/<file>.rs`, with an area table that gives each area a charter.
> - `tests/support/` is the one helper folder.
> - Integration proptest configs come from `proptest_cases::beside`. Cross-crate helpers live in core's
>   `tests/support/`.
>
> **Source.** The folder tables, with charters, for each crate. A new module, area or crate is placed by them
> (RFC-0054 R4.3).
>
> **Moving files.** Use `tools/layout_move.py` with a mapping under `tools/layout_moves/`, never by hand
> (RFC-0054 R6).
>
> **Exceptions.**
> - Permanent rows: path, rule, reason.
> - Generated ratchet rows: file, rule, ceiling. A row fails on growth and is removed at 0.
>
> **Adding a rule.** An amendment to D-097, implemented in `tools/rusekit/docs/module_layout.py`. No new guard
> file.
>
> **Re-measuring.** `python3 tools/ruse.py docs check`.
