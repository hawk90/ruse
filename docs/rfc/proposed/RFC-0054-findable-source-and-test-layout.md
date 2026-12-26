---
doc: rfc
project: ruse
title: "RFC-0054: A findable source and test layout"
summary: >
  The tree is hard to search: 53 entries at the top of `apps/tui/src`, 42 at the top of `crates/core/src`,
  115 flat integration-test files, two module forms and three unit-test forms. This RFC makes findability the
  one criterion of the layout and treats paths as code: a folder is found by its name, code by its file name,
  and any file by at most two path segments. It prescribes `foo/mod.rs` kept thin, two unit-test forms, one
  test binary per behaviour area, domain folders for the source top level, naming rules for folders and
  files, one evolved checker plus one clippy lint as the only enforcement, and pure-move PRs to get there.
  Records D-097 (proposed). Amends D-096's rejection of merged test binaries.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../contributing/module-layout.md
  - ../../contributing/size-guidance.md
  - ../../operations/github-workflow.md
  - ../../operations/testing-and-benchmarks.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/architecture.yaml
  - ../../../tools/rusekit/docs/module_layout.py
  - ../accepted/RFC-0053-workspace-tests-under-nextest.md
  - ../accepted/RFC-0036-size-as-guidance.md
---

# RFC-0054: A findable source and test layout

- **Status:** proposed
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-26
- **Decision link:** D-097 (proposed)
- **Measured at:** `28e1a8f0` (`main`, 2026-12-26). `45f8a34f` (#2814), on `main` since, adds and deletes no file.

<!-- Hard-to-reverse: the layout is the module path every `use`, grep, stack trace, quarantine key, spec
     `verify:` path and test name carries. Moving it touches most files once, and every open branch
     conflicts with it. Undoing it costs the same again. -->

<!-- Paths: a path written in full (`apps/…`, `crates/…`) exists today. A proposed path is written
     crate-relative (`src/platform/pty/`, `tests/lsp/main.rs`) and does not exist yet. -->

## Summary

The maintainer's problem: "finding folders and finding code are both hard. The flat layout is unbearable."
Breakage during the move is accepted. This RFC sets one criterion for the layout, **findability**, and
derives every rule from it.

0. **Paths are code (R0).** `src/platform/pty/spawn.rs` is `crate::platform::pty::spawn` in every `use`,
   grep and stack trace. Folder and file names follow naming rules (N1-N6) and get the same review as
   identifiers. Acceptance criterion F1: every file is found by a fuzzy finder with at most two path
   segments (`pty spawn`).
1. **Module form (R1).** A module with children is `foo/mod.rs`. The `mod.rs` is **thin**: module docs,
   attributes, `mod` and `use` declarations only. Code lives in named files. A leaf module stays one
   `foo.rs`. clippy's `self_named_module_files` enforces the form. The thin rule is the one custom check.
2. **Unit tests (R2).** Two forms: inline `#[cfg(test)] mod tests { … }` in a leaf file, or, in a directory
   module, `foo/tests.rs` or a hub `foo/tests/mod.rs` + `foo/tests/<topic>.rs`. The 78 `*_tests.rs` files
   and the `input/unit_tests` hub are renamed.
3. **Integration tests (R3).** One binary per behaviour area: `tests/<area>/main.rs` declares
   `mod <file>;`. 115 `apps/tui/tests` targets become 14 binaries, and 11 `crates/core/tests` targets
   become 5. Test names gain an `<file>::` prefix inside an `<area>` binary. Every site that keys on a test,
   binary or path name is listed (R7). This step lands after RFC-0053's switch to nextest.
4. **Source top level (R4).** `apps/tui/src` goes from 53 entries to 17: 13 domain folders and 4 files.
   `crates/core/src` goes from 42 entries to 14. The folders are named for domains, not for a dependency
   layering. The module graph has one cycle of 23 of the 40 `apps/tui` modules, so a layering is not
   claimed and not enforced.
5. **Enforcement (R5).** One existing clippy lint, plus `module_layout.py` evolved from counting claims to
   "a file outside an allowed place is an error". It has one exception table, with a reason on each row.
   No other new guard. A new rule kind needs an amendment to D-097.
6. **Mechanics (R6).**
   - Pure-move PRs, one area per PR, each listed in a new `.git-blame-ignore-revs`.
   - Each PR proves its `--list` set unchanged, modulo the documented prefix.
   - Each waits for `rust-macos`.
   - Order: integration tests, then one PR per source area (folder, form and unit tests together, so each
     file moves once), then the thin extraction, then `crates/core`.
   - Rollback is a revert.

## Motivation / Problem

### What the tree looks like today

Measured at `28e1a8f0`; the commands are in [§ Evidence](#evidence-and-re-measuring).

| Measure | Value |
| --- | --- |
| Entries at the top of `apps/tui/src` | 53 (34 `.rs` files, 19 directories; 40 modules plus `lib.rs`, `main.rs`) |
| Entries at the top of `crates/core/src` | 42 (33 `.rs` files, 9 directories; 37 modules plus `lib.rs`) |
| Integration-test targets | 126: 115 `apps/tui/tests/*.rs` (122 entries in the folder with helpers, fixtures and regression files), 11 `crates/core/tests/*.rs` |
| Test binaries in `cargo test --workspace` | 129 (126 + two lib unit-test binaries + the `ruse` bin) |
| Module directories under `src/` | 87: 16 `x/mod.rs` and 71 `x.rs` + `x/` (67 non-test, 4 test-only) |
| `mod.rs` files in the repo | 19: the 16 above plus 3 integration-test helpers (`support/`, `source_scan/`, `parity_ratchet/`) |
| Directory-module files that hold items (`fn`, `impl`, `struct`, …) | 79 of 87, 51 227 lines (about 42 100 outside their inline test modules) |
| Unit-test forms | 161 inline `mod tests { … }`, 38 `tests.rs`, 78 `*_tests.rs` (36 beside the module, 42 under a hub), hubs named `tests` (3) and `unit_tests` (1) |
| `.rs` files under the two `src/` trees | 576, up to 5 directories below `src/` (11 files at depth 5) |

**Why it is this way.**
- `module-layout.md` was written as a description, not a prescription (#1689). It records the majority
  form, `x.rs` + `x/` (the form the Rust book uses), and forbids moving the 16 older `x/mod.rs` directories
  "so the history of the file is not churned for layout alone" (L2).
- Integration tests are flat because Cargo builds each `tests/*.rs` as its own target. One file per target
  was the default nobody chose against.
- RFC-0053 considered merging the test binaries (its option c) and rejected it. Its grounds were run time
  and isolation, not findability.
- Top-level modules were added one feature at a time: F-011 added `pty`, `term_grid` and `term_buffer`,
  and F-031 added `graphics`, `image_files` and `image_format`. No rule said where a new module goes.

**What it costs.**
- **Folders are not found by name.** `apps/tui/src` lists `pty.rs`, `pty/`, `term_grid.rs`, `term_grid/`,
  `term_buffer.rs`, `term_buffer/` and `terminal/` as seven entries. Three domains are among them: the
  host terminal (`terminal/`), the `:terminal` emulator (`term_grid`, `term_buffer`) and the OS
  pseudo-terminal (`pty`). Nothing groups them.
- **Code is not found by file name.**
  - `apps/tui/src/app/lsp_coordinator.rs` is 4846 lines of code and inline tests, beside a directory of 13
    children.
  - A module's code sits in `foo.rs`, outside the folder that holds its children. Moving the module takes
    two moves.
- **Tests are not found by what they test.**
  - 49 of 115 integration files start with `pty_`, which names the harness, not the behaviour. The LSP tests
    are `pty_lsp_*.rs`, between `pty_large_file.rs` and `pty_messages.rs`.
  - Unit tests come in three forms. A topic suite is `ui/render/caret_tests.rs` beside the code, or
    `editor/tests/registers_tests.rs` under a hub, or `input/unit_tests/*`.

### Why now

- The maintainer asked for it, and accepted the breakage.
- RFC-0053's nextest switch (slice 2) removes the main cost RFC-0053 found in merging test binaries:
  shared process state between tests. Under nextest each test is its own process, whatever binary it is in
  (§ R3.4).
- The tree grows by about 15 files a milestone. Each file added under the old rules is one more to move.

## R0. Paths are code

**The path is the module path.** A file `src/platform/pty/spawn.rs` is `crate::platform::pty::spawn` in every
`use`, in every grep for that path, and in every stack trace and test name. An integration test
`tests/lsp/cancel.rs` is the test `cancel::<fn>` in the binary `lsp`, and that is what nextest prints, what
the quarantine list keys on and what a spec `verify:` line cites. So folder and file names follow the same
naming rules as identifiers, and review treats a rename like an API rename.

### Naming rules

| # | Rule | Check |
| --- | --- | --- |
| N1 | A folder is a domain noun: `pty`, `lsp`, `persist`, `vterm`. It reads as the subject of every file in it. | review |
| N2 | A file is named for the one concept or type it holds, and reads correctly as `parent::file`: `pty::spawn`, `journal::writer`, `vterm::grid`. | review |
| N3 | No stutter: a file does not repeat its folder's name. `pty/pty_spawn.rs` is `pty/spawn.rs`, and `format/format_lines.rs` is `format/lines.rs`. | checker (R5): a file stem that starts with `<parent>_` or ends with `_<parent>` |
| N4 | No generic names: `util`, `utils`, `misc`, `common`, `helpers`, `helper`, `stuff`, `impl`, `base`, `shared`. The one exception is `support/` under `<crate>/tests/`, whose role is defined (shared integration-test helpers, R3.3). | checker (R5): a fixed list |
| N5 | A test file is named for the behaviour it covers (`cancel.rs`, `torn_write.rs`), never by a number or harness alone (`tests2.rs`, `pty.rs`). The harness appears only as a suffix that tells two files of one topic apart: `completion.rs` (headless) and `completion_pty.rs` (real binary). | review; `*_tests.rs` is a checker error (R2) |
| N6 | Two files of one crate do not share their last two segments (`parent/file`). A shared basename is fine when the parents differ: `lsp/client.rs` and `remote/client.rs`. | checker (R5) |

**Name and content agree.** When a file's main type is `Grid`, the file is `grid.rs`, as in `vterm::grid::Grid`.
This stays a **review rule**, not a check. A cheap check was measured and is too noisy. Of the 440 non-test
code files, 228 declare a public `struct`, `enum` or `trait`. Only 112 of those 228 have one whose snake-case
name matches the file stem or contains it as a prefix or suffix. The other 116 hold functions, several small
types, or a type named for its role. A check would flag all 116, and an exemption list that long is the lint
sprawl R5 avoids.

### F1: the acceptance criterion

**Every file is found with at most two path segments typed into a fuzzy finder** (`pty spawn`, `lsp cancel`,
`vterm grid`). Every row of the layout tables in R3 and R4 is checked against F1. The rules above serve it:
- the thin `mod.rs` rule (R1) means no code is found only as `mod.rs`;
- N3 and N4 make each segment informative;
- N6 makes the last two segments unique for code files.

A test topic file is found by module plus topic (`editor registers` finds `editor/tests/registers.rs`). Two
hubs may share a topic name, as `editor` and `workspace` share `registers` today.

### Violations today, and what the move PRs rename

Measured over `crates/core` and `apps/tui` (`src/`, `tests/`, `benches/`):

| Rule | Violations | Rename in |
| --- | --- | --- |
| N3 stutter (in `src/`) | 2: `crates/core/src/editor/format/internal_format.rs` → `format/internal.rs`, `crates/core/src/editor/format/format_lines.rs` → `format/lines.rs` | the `crates/core` PR |
| N3 stutter that a move creates | 49 `pty_*`, 7 `vim_*`, 6 `term_grid_*`, 4 `file_*`, 3 `screen_*`, 3 `no_*`, 3 `agent_*`, 2 each of `trace_*`, `set_*`, `session_*`, `journal_*`, `emacs_*` in `apps/tui/tests`; the prefix is dropped where it names the area (table R3.2) | each test-area PR |
| N3 stutter in `*_tests.rs` (`tests/registers_tests.rs`) | 42 topic files under a hub | the PR of the module's area |
| N4 generic | 1: `apps/tui/src/input/feed_normal/base.rs` → `feed_normal/grammar.rs` (it holds `base_grammar`, the per-family router) | the `input` PR |
| N5 | 78 `*_tests.rs`; the hub `apps/tui/src/input/unit_tests` → `input/tests/` | the PR of the module's area |
| N6 (two-segment collisions) | 2: `lsp/writer/tests.rs` and `persist/journal/writer/tests.rs`; `editor/tests/registers_tests.rs` and `workspace/tests/registers_tests.rs`. Both are test files, covered by F1's module-plus-topic rule, so they are not renamed | none |
| Shared basenames with different parents | 14 in `crates/core`, 26 in `apps/tui` (for example `client.rs`, `codec.rs`, `cells.rs`) | none: N6 allows them |

Renames are moves. They go in the same pure-move commits as the folder changes (R6), never in a separate
rename-only pass.

## R1. Module form: `foo/mod.rs`, kept thin

**M1. A module with children is `foo/mod.rs` + `foo/<child>.rs`.**
- **Enforced by clippy `self_named_module_files`.** It is a restriction lint, present in the pinned
  toolchain: `cargo clippy --explain self_named_module_files` reads "Checks that module layout uses only
  `mod.rs` files". It flags `src/stuff.rs` beside `src/stuff/`.
- **Where it is enabled.** `[lints.clippy] self_named_module_files = "deny"` in both crates' `Cargo.toml`.
  `apps/tui/Cargo.toml` already has a `[lints.rust]` table beside it. Set this way, the lint covers every
  target of the package: lib, bin, integration tests and benches. A crate-root `#![deny]` would cover only
  its own target.
- **Its twin**, `mod_module_files`, enforces the opposite form (R1 alternatives).
- **The `#[path]` includes** (`apps/tui/src/lib.rs` → `../tests/support/hygiene.rs`, and the benches) are
  expected to pass: no `support.rs` sits beside `tests/support/`. The first clippy run of slice 1 confirms
  it.

**M2. A `mod.rs` is thin.** It holds only:
- inner doc comments (`//!`) and comments;
- inner attributes (`#![…]`), and outer attributes on the declarations below;
- `mod` / `pub mod` / `pub(crate) mod` declarations, without a body;
- `use` / `pub use` / `pub(crate) use` declarations.

Nothing else: no `fn`, `impl`, `struct`, `enum`, `union`, `trait`, `type`, `const`, `static`,
`macro_rules!`, macro invocation, or inline `mod x { … }` (so no inline test module either). `lib.rs` follows
the same rule; `main.rs` holds `fn main` and nothing more.

**Why an item rule and not a line cap.**
- A line cap (say 40 lines) lets a 30-line `fn` through, and fails a long module doc that is exactly what a
  `mod.rs` is for (`apps/tui/src/lib.rs` has 32 lines of docs, comments and crate attributes before its first `mod`).
- The item rule is exact. It needs no number to tune.
- It is checkable with the comment and string blanking `tools/rusekit` already has
  (`rust_discipline.strip_comments_strings`): every remaining top-level line starts with `mod`, `pub`
  followed by `mod` or `use`, `use`, `#`, or is blank or a brace continuation of a `use` tree.

**One known wrinkle.** A `macro_rules!` that children use by textual scope (defined before `mod child;`)
moves to a child and is re-exported (`pub(crate) use name;`). The extraction PR checks for it.

**M3. A leaf module stays one file, `foo.rs`.** A module becomes a directory only when it has a child, and
a test file counts as a child (R2).

**Why `mod.rs` (the maintainer's direction), against the alternatives:**

| | `foo/mod.rs`, thin (chosen) | `foo.rs` + `foo/` (today's majority, `mod_module_files`) | `foo/mod.rs` with code (no thin rule) |
| --- | --- | --- | --- |
| The folder is the whole module | yes: one entry in the parent's listing, one `git mv` | no: two entries, two moves | yes |
| Code found by file name | yes: `mod.rs` holds no code | yes: `foo.rs` names it | no: code in N files named `mod.rs` |
| Moves to reach it | 71 directory renames, plus extracting code from 79 module files | 16 `mod.rs` renames | 71 |
| clippy lint | `self_named_module_files` | `mod_module_files` | `self_named_module_files` |
| Custom check needed | the thin rule | none | none |

- **Pros:**
  - the folder is the unit of search, of review and of a move;
  - the parent's listing shows each module once;
  - `mod.rs` becomes a table of contents, so an editor full of `mod.rs` tabs never hides code.
- **Cons:**
  - it goes against the form most Rust code uses today;
  - the thin extraction moves about 42 100 lines out of 79 files. That is a refactor, not a pure move:
    private items the parent kept for its children become `pub(super)`, and the extraction can split a type's
    `impl` across files;
  - it needs one custom check.
- **The cheaper alternative**, banning `mod.rs`, keeps today's majority form and needs 16 renames. It
  fails the maintainer's goal that the folder is the module: the module's code stays outside its folder.

**The extraction is its own slice (R6, slice 4)**, after the moves. Each module file gives its code to named
files, for example `src/platform/pty/spawn.rs`, `src/platform/pty/resize.rs`. Until a module's extraction
lands, it is a ratchet row in the exception table (R5). Ratchet rows are removed and never added.

## R2. Unit tests: two forms

**U1. In a leaf file, tests are inline**: `#[cfg(test)] mod tests { use super::*; … }` at the end of the
file, whatever their size.

**U2. In a directory module, tests are out of line**: `foo/tests.rs`, declared by `#[cfg(test)] mod tests;`
in `foo/mod.rs`. A thin `mod.rs` cannot hold an inline test module, and its children keep their own inline
tests.

**U3. A hub, when a module's tests split by topic:** `foo/tests/mod.rs` (thin, under M2) and
`foo/tests/<topic>.rs` (`editor/tests/registers.rs`). Shared test helpers of the hub go in a file named for
what they are (`decode/tests/pristine.rs`, the unpatched parser). Under M1 the hub itself is
`tests/mod.rs`, not `tests.rs` + `tests/`.

**U4. Test-only files live under a `tests/` directory or are named `tests.rs`.** That is the whole test-path
rule.

**The threshold.** Moving a leaf's tests out turns the leaf into a directory (M1). The thin rule then forces
its code into a named file too. So the threshold for leaving U1 is the module split, not the test size:
- A leaf whose inline test module passes **300 lines**, or outgrows the code it tests, is a **refactor
  trigger**: split the module into a directory with named files and a `tests.rs`. Like the size guidance of
  RFC-0036 (D-076), it is not a gate.
- Today 25 leaves have an inline test module over 300 lines. The largest are
  `apps/tui/src/lsp/client.rs` (1358), `apps/tui/src/app/lsp_coordinator/diagnostics.rs` (951) and
  `apps/tui/src/lsp/protocol.rs` (948).
- A `tests.rs` becomes a hub (U3) once it covers two topics, or passes about 500 lines (guidance).

**What moves.**
- The 17 directory modules with an inline test module move it to `foo/tests.rs`: a pure move.
- The 36 `<topic>_tests.rs` beside a module go to `foo/tests/<topic>.rs` under a new hub.
- The 42 under a hub drop the suffix.
- `input/unit_tests.rs` + `input/unit_tests/` becomes `input/tests/`.
- The 3 test-only files with other names move under their module's `tests/`:
  - `apps/tui/src/input/keymap_check.rs`;
  - `apps/tui/src/persist/atomic/fault.rs`;
  - `crates/core/src/editor/ex_cmd/samples.rs`, which stays `pub(crate)` for `command/tests.rs`.

**Basename duplication.** 38 files are named `tests.rs` today, and more will be. That is accepted: F1 finds
them as `<module> tests`, and a hub with topic files is preferred once a suite is large.

**Reconciling the path-based test detection.** Six sites decide "is this test code?" by path:

| Site | Rule today | After U4 |
| --- | --- | --- |
| `tools/rusekit/arch/size_scan.py:48` | a `tests`/`benches` segment, `tests.rs`, `test.rs`, `*_tests.rs` | a `tests`/`benches` segment or `tests.rs` |
| `tools/rusekit/arch/source_scan.py` `_TEST_FILE` | `tests.rs`, `*_tests.rs` | `tests.rs` or a `tests/` segment |
| `tools/dupfind/src/main.rs:381` (`--tests`, #2813) | `tests.rs`, `*_tests.rs`, a `tests` segment | a `tests` segment or `tests.rs` |
| `apps/tui/tests/debug_hook_guards.rs:232` | `/tests/` or `is_test_file` | same predicate |
| `apps/tui/tests/no_process_ids.rs:166` | a `tests` component | unchanged |
| `apps/tui/tests/source_scan/mod.rs` | (its scan roots) | unchanged |

- The `*_tests.rs` clauses stay until the last such file is renamed, then go in that PR. After that the R5
  checker refuses any new `*_tests.rs`, so the dropped clause cannot miss one.
- dupfind `--tests` treats a file under a `tests/` directory as test code. So the hubs' topic files, which
  lose the suffix, stay covered.

## R3. Integration tests: one binary per area

### R3.1 The form

- `<crate>/tests/<area>/main.rs` declares `mod <file>;` for each file of the area, and Cargo
  auto-discovers it as the test target `<area>`. Today no `[[test]]` table exists, and none is needed.
- A file's inner attributes stay valid as module attributes. That covers 61 `#![cfg(unix)]` and 27
  `#![allow(…)]` lines. No crate-only inner attribute is used: none of `#![feature]`, `#![no_main]` or
  `#![recursion_limit]` appears.
- Test names gain the file as a prefix. `pty_lsp_cancel`'s `fn a_wiped_buffers_hover_in_flight_is_cancelled_before_its_didclose` becomes
  `cancel::a_wiped_buffers_hover_in_flight_is_cancelled_before_its_didclose` in the binary `lsp`, which
  nextest names by its binary id `ruse-tui::lsp`.
- `<crate>/tests/` holds only:
  - area folders, each with a `main.rs`;
  - `support/`, the one helper folder (R3.3);
  - `fixtures/`;
  - the proptest regression files beside their sources.

### R3.2 The areas

Areas are named for the **behaviour family** a spec, an issue or a user names, not for the harness. The
same noun as the source folder is used where one exists (`lsp`, `remote`, `vterm`). Whether a test drives
the real binary on a PTY or the headless session is how it tests, not what. The harness shows only in the
`_pty` suffix of N5.

**`apps/tui/tests`: 115 files, 14 areas.**

| Area | Files (today → in the area) | n |
| --- | --- | --- |
| `cmdline` | `cmdline_completion` → `completion`; `pty_cmdline_completion` → `completion_pty`; `pty_wildmode` → `wildmode`; `pty_ex_specials` → `ex_specials`; `global_ex` → `global`; `set_census`; `pty_options` → `set_census_pty` (the #1151 census pieces only the binary shows); `set_options`; `shell_options` | 9 |
| `emacs` | `emacs_files` → `files`; `pty_emacs_files` → `files_pty`; `pty_emacs_visit` → `visit`; `emacs_parity_compare` → `parity` | 4 |
| `files` | `buffer_state`; `file_commands` → `commands`; `file_encodings` → `encodings`; `pty_file_encoding` → `encodings_pty`; `file_formats` → `formats`; `file_roundtrip` → `roundtrip`; `fs_faults`; `write_options`; `pty_backup` → `backup`; `pty_quit_policy` → `autowrite`; `pty_readonly` → `readonly`; `pty_large_file` → `large_file`; `large_edit`; `pty_disk_changed` → `disk_changed`; `journal_roundtrip`; `journal_torn_write`; `persist_roundtrip` → `crash_roundtrip`; `pty_autosave` → `autosave`; `pty_recovery` → `recovery_prompt` | 19 |
| `guards` | `debug_hook_guards` → `debug_hooks`; `lsp_raw_boundary` → `lsp_boundary`; `no_process_ids` → `process_ids`; `no_stray_scratch_dirs` → `scratch_dirs`; `no_unregistered_threads` → `threads`; `term_grid_cell_store` → `cell_store`; `test_children_end` → `children_end` | 7 |
| `lifecycle` | `pty_e2e` → `e2e`; `pty_lifecycle` → `signals`; `suspend`; `pty_suspend` → `suspend_pty`; `pty_interrupt` → `interrupt`; `pty_quit` → `quit`; `cli_startup` → `cli`; `pty_config` → `config`; `pty_config_safe` → `config_safe`; `pty_sched` → `sched_wakeup` | 10 |
| `lsp` | `pty_lsp_cancel` → `cancel`; `pty_lsp_command_edits` → `command_edits`; `pty_lsp_completion` → `completion`; `pty_lsp_diagnostics` → `diagnostics`; `pty_lsp_faults` → `faults`; `pty_lsp_frames` → `frames`; `pty_lsp_rename_refs` → `rename_refs`; `pty_lsp_restart` → `restart`; `pty_lsp_roots` → `roots`; `pty_lsp_stop` → `stop`; `pty_lsp_trust` → `trust`; `pty_lsp_writes` → `writes` | 12 |
| `messages` | `ex_messages` → `ex_print`; `messages_history` → `history`; `report_messages` → `report`; `pty_messages` → `long_message`; `pty_pager` → `pager`; `pty_shortmess` → `shortmess` | 6 |
| `remote` | `agent_client` → `agent`; `agent_mock_ssh` → `mock_ssh`; `agent_ssh` → `live_ssh` | 3 |
| `screen` | `render_goldens` → `goldens`; `screen_lines` → `lines`; `screen_parity` → `parity`; `screen_scroll` → `scroll`; `pty_wrap` → `wrap`; `pty_images` → `images`; `pty_repaint` → `repaint`; `pty_invalid_bytes` → `invalid_bytes` | 8 |
| `session` | `session_intercepts` → `intercepts`; `pty_intercepts` → `intercepts_pty`; `session_fuzz` → `fuzz`; `scenarios`; `resource_bounds`; `paste` | 6 |
| `terminal` (the host terminal) | `pty_input` → `input`; `pty_chords` → `chords`; `pty_tty_reader` → `reader`; `pty_tty_reopen` → `reopen`; `caps_probe` | 5 |
| `trace` | `trace_replay_ex` → `ex_replay`; `trace_save_check` → `save_check`; `pty_trace_replay` → `binary_replay`; `system_replay` | 4 |
| `vim` | `dot_repeat`; `filter_undo`; `lang_arg_e2e` → `lang_arg`; `register_model` → `registers`; `search_history`; `typeahead_marks` → `typeahead`; `undo_bound`; `vim_failed_curswant` → `failed_curswant`; `vim_failed_dot` → `failed_dot`; `vim_last_line_delete` → `last_line_delete`; `vim_line_undo` → `line_undo`; `vim_marks_registers_curswant` → `marks_registers`; `vim_pending_grammar` → `pending_grammar`; `vim_special_keys` → `special_keys`; `parity_compare` → `parity`; `pty_filter_screen_op` → `filter_screen_op` | 16 |
| `vterm` (the `:terminal` emulator) | `term_grid_conformance` → `conformance`; `term_grid_osc_bound` → `osc_bound`; `term_grid_replies` → `replies`; `term_grid_scrollback_heap` → `scrollback_heap`; `term_grid_vttest` → `vttest`; `pty_terminal_keys` → `keys` | 6 |

Total: 9 + 4 + 19 + 7 + 10 + 12 + 6 + 3 + 8 + 6 + 5 + 4 + 16 + 6 = 115.

**`crates/core/tests`: 11 files, 5 areas.**

| Area | Files | n |
| --- | --- | --- |
| `document` | `change_log`; `change_meta`; `vertical_slice` | 3 |
| `editor` | `editor_spine` → `spine`; `grapheme_conformance` → `graphemes`; `long_line_columns` | 3 |
| `guards` | `no_usize_coords` → `usize_coords`; `revision_log_sites` | 2 |
| `pattern` | `pattern_oracle` → `oracle`, with `pattern_oracle/cases.rs` → `cases` | 1 (+1 module) |
| `properties` | `properties` → `invariants`; `reference_model` | 2 |

**F1 check:** every row is found as `<area> <file>` (`lsp cancel`, `files torn_write`, `vterm vttest`).

**Judgment calls the maintainer may want to change** (each a one-row move):
- `buffer_state` is in `files`, since it is about leaving changed buffers (the write prompts);
- `paste` is in `session`, since it drives `Session::on_paste`;
- `large_edit` is in `files` (buffer storage, RFC-0042);
- `test_children_end` is in `guards`: its subject is test hygiene, though it runs children.

### R3.3 Shared helpers

- `tests/support/` stays where it is. A directory without `main.rs` is not a target.
  - `src/lib.rs` and four benches include `support/hygiene.rs` and `support/fake_lsp.rs` by `#[path]`.
    Those includes keep their paths.
  - Each area `main.rs` declares `#[path = "../support/mod.rs"] mod support;` once. This is one exception
    row (R5): one `#[path]` per area root, to one target.
  - The 60 files with `mod support;` and the 17 with `#[path = "support/hygiene.rs"] mod hygiene;` change
    that line to `use crate::support;` (or `use crate::support::hygiene;`). That is a declaration edit, not
    logic (R6).
- `apps/tui/tests/source_scan/mod.rs` and `apps/tui/tests/parity_ratchet/mod.rs` become
  `support/source_scan.rs` and `support/parity_ratchet.rs`. Then `support/` is the only helper folder.
  - `crates/core/tests/no_usize_coords.rs` and `revision_log_sites.rs` include `source_scan` by a
    cross-crate `#[path]`. Their new include sits in `tests/guards/main.rs` of `crates/core`, with one
    exception row.
- `support/mod.rs` holds the PTY harness code today. Under M2 it becomes thin in slice 4, like any module.

**Alternative: a `ruse-test-support` crate.** It would remove every `#[path]` and give the helpers a real
crate boundary. Against it:
- a new crate needs D-034 policy and a `spec/dependencies.yaml` entry;
- the helpers lose access to the test crate's `CARGO_BIN_EXE_ruse`, which only integration-test targets
  see;
- `src/lib.rs`'s unit tests use the same hygiene module.

Not now (Q5).

### R3.4 The shared-process hazard

- **Under nextest** (D-096, required from slice 2 on) each test is its own process, whatever binary it is
  in. Merging binaries changes nothing for the gate.
- **Under plain `cargo test`**, the tests of one area share one process. That covers the weekly
  `cargo test --workspace` job D-096 adds and a contributor's hand run. Today they share a process only
  with the tests of their own file.

What changes for each kind of process-wide state:

| State | Today | Merged, under `cargo test` | Decision |
| --- | --- | --- | --- |
| Environment and working directory | measured: **no test mutates them** (`set_var`, `remove_var`, `set_current_dir` in `apps/tui/tests` and `crates/core/tests`: 3 matches, all string literals inside `no_stray_scratch_dirs.rs`'s scanner self-tests, lines 830-846) | — | none. `no_stray_scratch_dirs.rs` only scans for those calls, so it goes in `guards` with the other scanners, with no separate binary |
| The statics RFC-0053 R2 lists (`PTSNAME` lock, `TestDir` sweep, journal state home, `RUSE_TEST_PID` lifelines) | shared within one file's binary | shared across an area's files | none. Each was built to be shared by the tests of one process, and a binary today already mixes many tests (`scenarios.rs` alone has 1579 lines of them) |
| Signal dispositions | integration tests signal the editor child, not themselves | — | none |
| A test that aborts or overflows its stack | ends its file's binary | ends its area's binary, under `cargo test` only | accepted. Under nextest it ends one test. The weekly job reports the abort, and nextest names it |
| Self-re-running tests (`current_exe()` with `--exact <name>`) | names are bare or crate-relative literals | **names change**: see below | fixed in the move PR, at every site |

**Self-re-running tests name themselves by string**, so a move changes the string they need:

| Site | What it spells | Fails loudly if wrong? |
| --- | --- | --- |
| `apps/tui/tests/pty_tty_reader.rs:326-329` | three bare test names | yes: asserts `3 passed` |
| `apps/tui/tests/test_children_end.rs:66-68` (`copy(name, …)`, callers at l. 189 and l. 273) | bare `probe_inner`, `probe_children` | yes, but slowly: no `passed` assertion; the parent waits up to its 60 s hang guard for a pid file the probe writes, then fails |
| `apps/tui/src/child/spec.rs:702` | `child::spec::tests::…` | yes: `1 passed` |
| `apps/tui/src/child/groups.rs:135` | `child::groups::tests` | yes: `run_probe` asserts `1 passed` |
| `apps/tui/src/pty/lifecycle_tests.rs:32` | `pty::lifecycle_tests` | yes |
| `apps/tui/src/signals.rs:519` | `signals::tests::{probe}` | yes: `1 passed` |
| `apps/tui/src/terminal/input/decode/tests/smoke_tests.rs:72` | `terminal::input::decode::tests::smoke_tests::smoke_child` | yes: `1 passed` |

**The rule (fix the rule, not the reproducer):** a test that re-runs itself derives its name from
`module_path!()`, with the crate segment stripped, plus the function name. A literal is not used. Each move
PR converts the sites it moves. A copy that matches no test runs 0 tests and exits 0, so each site keeps or
gains an `N passed` assertion (`test_children_end.rs` gains one, instead of failing only at its 60 s hang guard). The mutant that proves it: leave one name stale, and the test fails.

### R3.5 Expected benefit, to be measured

- 126 integration binaries become 19 (14 + 5). Fewer binaries means fewer links after a library change and
  less disk under `target/`.
- RFC-0053 (c) **estimated** the relink of all 115 `apps/tui/tests` binaries at about 37 CPU-s, about 6 s
  of wall time at 6 jobs. It did not measure the relink.
- The first move PR measures:
  - the test build time, cold and after a one-line library change;
  - the `target/debug/deps` size;
  - the nextest wall time;
  before and after, on the same tree.
- **No number is claimed here.** The decision rests on findability, not on speed.

### R3.6 Sequencing

After RFC-0053 slice 2 (the nextest switch, #2791), so the gate runs every test in its own process from
the first merged binary on. D-096 rejected merging the binaries on run-time and isolation grounds. Under
nextest the isolation ground no longer applies to the gate, and this RFC does not claim the run-time
gain. **D-097 amends D-096's "Rejected" line**: merging stays rejected as a speed measure, and it is adopted
for findability.

## R4. The source top level: domain folders

### R4.1 `apps/tui/src`: 53 entries → 17

| Module today | Proposed | Why |
| --- | --- | --- |
| `app/` | `src/app/` | stays |
| `headless.rs` | stays a root file | the terminal-free frontend; 64 `ruse_tui::headless` imports in tests and benches |
| `input/` | `src/input/` | stays: the `input → frontend` scan keys on `crate::input` (below) |
| `keys.rs` | `src/input/keys.rs` | the macro key codec over `KeyEvent` (D-055); its non-test code names only `crate::input` and `crossterm::event`, so the input scan still passes |
| `lsp/` | `src/lsp/` | stays |
| `remote/` | `src/remote/` | stays |
| `persist/` | `src/persist/` | stays: `spec/change-kinds.yaml` keys on its paths (R7) |
| `config.rs` + `config/` | `src/config/` | stays |
| `trust.rs` | `src/config/trust.rs` | workspace trust is decided with the workspace config (D-058, D-062) |
| `sched.rs` + `sched/` | `src/sched/` | stays: the one scheduler (D-079) |
| `child.rs` + `child/` | `src/platform/child/` | OS boundary: the sanctioned child path (INV-CHILD) |
| `pty.rs` + `pty/` | `src/platform/pty/` | OS pseudo-terminal |
| `shell.rs` + `shell/` | `src/platform/shell/` | shell-outs |
| `signals.rs` | `src/platform/signals.rs` | process signals |
| `clipboard.rs` | `src/platform/clipboard.rs` | the OS clipboard provider |
| `breakcheck.rs` | `src/platform/breakcheck.rs` | the terminal side of the interrupt |
| `terminal/` | `src/platform/terminal/` | the host terminal: guard, tty, events, input decoding |
| `caps/` | `src/platform/caps/` | host terminal capability probe (F-010) |
| `term_grid.rs` + `term_grid/` | `src/vterm/grid/` | the `:terminal` VT grid (`vterm::grid::Grid`) |
| `term_buffer.rs` + `term_buffer/` | `src/vterm/buffer/` | the `:terminal` buffer state |
| `highlight.rs` + `highlight/` | `src/syntax/highlight/` | tree-sitter highlighting |
| `indent.rs` + `indent/` | `src/syntax/indent/` | tree-sitter indentation |
| `org.rs` | `src/syntax/org.rs` | Org line scanner for rich rendering |
| `ui/` | `src/ui/` | stays: renderers and pickers |
| `screen.rs` + `screen/` | `src/ui/screen/` | the cell grid and its diff |
| `graphics.rs` | `src/ui/graphics.rs` | Kitty graphics lowering |
| `image_files.rs` | `src/ui/image/files.rs` | rename: `ui::image::files` |
| `image_format.rs` | `src/ui/image/format.rs` | rename: `ui::image::format` |
| `folds.rs` + `folds/` | `src/view/folds/` | view-local fold state (frontend-only, D-078) |
| `viewport.rs` | `src/view/viewport.rs` | the window's viewport |
| `scroll.rs` | `src/view/scroll.rs` | scroll commands over screen rows |
| `line_index.rs` | `src/view/line_index.rs` | the line index the frame reads |
| `anchor_ns.rs` | `src/view/anchor_ns.rs` | the frontend's anchor namespaces, used by folds |
| `log.rs` | `src/observe/log.rs` | structured logging (D-040) |
| `recover.rs` | `src/observe/recover.rs` | crash recovery and the panic policy |
| `codes.rs` | `src/observe/codes.rs` | the TUI error codes (D-082) |
| `health.rs` | `src/observe/health.rs` | `:checkhealth` |
| `cache.rs` | `src/observe/cache.rs` | what every cache reports (RFC-0039 R3) |
| `debug_env.rs` | `src/observe/debug_env.rs` | debug duration overrides |
| `fuzz_entry.rs` | stays a root file | `cfg(fuzzing)` entry points; the `fuzz/` workspace imports `ruse_tui::fuzz_entry` |
| `lib.rs`, `main.rs` | root | crate roots |

The top level becomes:
- 13 folders: `app`, `config`, `input`, `lsp`, `observe`, `persist`, `platform`, `remote`, `sched`,
  `syntax`, `ui`, `view` and `vterm`;
- 4 files: `headless.rs`, `fuzz_entry.rs`, `lib.rs` and `main.rs`.

All 40 modules are assigned. **F1:** `pty spawn`, `vterm grid`, `observe log`, `config trust` and
`image format` each name one path.

**The three "terminal" domains get three names.** `platform/terminal` is the host terminal. `vterm` is the
`:terminal` emulator. `platform/pty` is the OS pseudo-terminal. Today they are `terminal/`, `term_grid` +
`term_buffer`, and `pty`, side by side.

**These folders are not a dependency layering.**
- The non-test `crate::<module>` edges between the 40 top-level modules form one strongly connected
  component of 23 modules. Comments, strings and test items were blanked with `tools/rusekit`'s scanners.
- The cycle spans `app`, `ui`, `lsp`, `child`, `sched`, `pty`, `signals`, `log` and others. Examples: `ui`
  names `app`, and `child` names `lsp`.
- So `platform` does not sit "below" `ui`, and no folder-direction rule is proposed. That would be a new
  guard, failing on the day it lands.
- A layering is a separate design, reopened when the cycle is broken (Re-evaluation).

**Checked against `spec/architecture.yaml` and the invariants.** `python3 tools/ruse.py arch deps` passes
today.

| Rule | Keys on | Effect of R4.1 |
| --- | --- | --- |
| `input → frontend` scan | `apps/tui/src/input/**/*.rs`, forbid `crate::(?!input\b)` | `input/` stays, so the paths are unchanged. `keys` joins it, and its non-test code names `crate::input` only, so it passes. A move into a folder under `input` would break the regex; none is proposed |
| `key-intercepts → command-path` scan | `apps/tui/src/app/session/intercepts/**`, three more files under `app/session/` | unchanged, as `app/` stays |
| `document → view`, `kernel → terminal-backend` | `crates/core/src/…` | R4.2 |
| `txn_only_mutation` | `crates/*/src/**`, `apps/*/src/**`, two allow paths in core | unchanged for `apps/tui`; R4.2 for core |
| INV-DOC-VIEW, "Folds are frontend-only state" | `crates/core`, and folds staying in the frontend | `view/folds` stays in `apps/tui` |
| INV-CHILD, INV-TRUST-1, INV-CMD-PATH (clippy `disallowed-methods`) | `clippy.toml` paths `ruse_tui::trust::Trusted::*`, `ruse_tui::app::dispatch::*` | `trust` moves, so its two paths become `ruse_tui::config::trust::Trusted::*`. clippy warns on a path that resolves to nothing (`allow-invalid` is set only on the platform-specific `libc` rows), so a stale path is loud |

### R4.2 `crates/core/src`: 42 entries → 14 (Q7)

| Module today | Proposed | Why |
| --- | --- | --- |
| `document`, `anchor`, `edit`, `transaction`, `undo`, `undo_cursor`, `line_undo`, `snapshot`, `pos` | `src/text/` | the document layer; these are exactly the 9 files of the `document → view` scan |
| `revision_log`, `change_log`, `cause` | `src/text/` | document-layer records; each passes the `document → view` forbid list today (probed) |
| `cells`, `casemap`, `case_tables`, `charclass`, `char_class_table` | `src/chars/` | the character model: width, case, classes |
| `register`, `clipboard`, `expr` | `src/register/` | the register store, the `"+` provider seam, the `"=` evaluator |
| `command/`, `registry`, `keymap`, `effect` | `src/command/` | the command layer: commands, their registry, keymap resolution, the effects they request |
| `motion/`, `textobj`, `findmatch` | `src/motion/` | the geometry of the editing grammar: motions, text objects, `%` |
| `editor/`, `info`, `keyword` | `src/editor/` | INFO builders and `[i` lookup are editor features |
| `pattern/`, `workspace/` | stay | |
| `code`, `interrupt`, `stamped`, `trace`, `window_options` | stay root files | crate-wide: error codes, the interrupt checkpoint, the freshness rule, the trace, window options |
| `lib.rs` | root | |

- **`stamped` stays out of `text/`.** Probed: it names `crate::workspace` and `Workspace`, which the
  `document → view` scan forbids.
- **The gain.** The scan's 9-path list becomes one glob, `src/text/**/*.rs`. A new document-layer file is
  then scanned without anyone adding it. Today a file left off the list is not scanned at all.
- **The cost.** Public paths change:
  - at least 139 direct `ruse_core::<module>` references to moving modules in `apps/tui`,
    `crates/core/tests`, the benches and `fuzz/` (83 of them `pos`, 40 `cells`), plus grouped
    `use ruse_core::{…}` trees;
  - 21 `clippy.toml` paths (`ruse_core::document::Document::*` and three more);
  - the 9 scan paths and the 2 `txn_only_mutation` allow paths in `spec/architecture.yaml`.
- **Order.** It goes last (R6), so the `apps/tui` moves do not also chase core paths.

## R5. Enforcement that does not sprawl

The maintainer's concern: structure lints keep growing and cause problems. The rule here is two mechanisms,
fixed in number.

1. **clippy `self_named_module_files`** (M1), an existing lint, set to `deny` in both crates.
2. **One custom check: `tools/rusekit/docs/module_layout.py`**, which already runs in
   `python3 tools/ruse.py docs check`. It moves from counting the doc's claims to placing files: **a file
   outside an allowed place is an error.** Its rules, all path-shaped:
   - **P1 (M2):** a `mod.rs` or `lib.rs` holds only the M2 forms.
   - **P2 (R2):** under `src/`, no `*_tests.rs`, `test.rs` or `unit_tests`. A file declared under
     `#[cfg(test)]` sits under a `tests/` directory or is `tests.rs`.
   - **P3 (R3):** `<crate>/tests/` holds only area folders with a `main.rs`, `support/`, `fixtures/` and
     regression files. No `tests/*.rs`.
   - **P4 (R4):** each crate's `src/` top level holds only the entries of the doc's layout table.
   - **P5 (N3, N4, N6):** no stutter, no generic name, no two-segment collision between code files.
   - **P6:** a proptest regression file names a source file that exists. Under `<crate>/proptest-regressions/`
     it mirrors `src/`, so `persist/diff.txt` is for `src/persist/diff.rs`. Beside a test it is
     `<stem>.proptest-regressions`. A move that forgets one loses its seeds silently, because proptest only
     reads the file it expects.

   It keeps the tallies that `module-layout.md` cites. A tally only warns, as today.
3. **One exception table**, in `docs/contributing/module-layout.md`. The checker reads it.

   | Path (glob allowed) | Rule | Reason | Until |
   | --- | --- | --- | --- |
   | `apps/tui/tests/*/main.rs` | `#[path]` to `../support/mod.rs` | the shared helpers of every area (R3.3) | permanent |
   | `apps/tui/src/app/**/mod.rs` | P1 | not yet thin | #issue of slice 4 |

   - Every row has a reason.
   - A row is either permanent, with the reason it cannot comply, or a ratchet with an issue.
   - Ratchet rows are only removed, and a glob row lists one area at a time.
   - The checker fails on a row that matches no file. A stale exception is an error, as in
     `debug_hook_guards.rs`'s `ALLOWED`.

**How a rule gets added.**
- A new rule **kind** (P7, or a new N rule) is an amendment to D-097: a dated line in `spec/DECISIONS.md`
  with its reason, its count of current violations and its rename plan, and an amendment section in this
  RFC. It lands with its code in `module_layout.py`.
- A new **guard file** for layout is never added. Layout rules live in the one checker.
- A new top-level folder is a row in the layout table, reviewed in the PR that adds it. No amendment is
  needed, since P4 reads the table.
- An exception is a row, reviewed like code.

**What is not adopted:**
- a dependency-direction rule between folders (R4.1);
- a name-content check (R0);
- a folder entry cap. A folder over about 20 entries is a regroup trigger (guidance, as RFC-0036 does for
  size). Today these are over it: `apps/tui/src/input` (36), `apps/tui/src/app/session` (26),
  `apps/tui/src/ui` (23) and `apps/tui/src/app` (21). They are regrouped by the same rules in their
  area's PR, or filed.

## R6. Move mechanics

- **A pure-move commit** contains `git mv` plus only the edits a move needs to compile and pass:
  - `mod`, `use` and `#[path]` lines;
  - module paths in `use` trees and in `crate::`/`ruse_tui::`/`ruse_core::` paths;
  - test-name strings (R3.4);
  - path strings in tables and specs (R7).

  No logic, no signature change, no behaviour change. The thin extraction (slice 4) is **not** a pure move,
  and it is not listed as one.
- **`.git-blame-ignore-revs`** does not exist today; slice 1 creates it.
  - GitHub's blame view honours a file of that name at the repository root.
  - Local `git blame` needs `git config blame.ignoreRevsFile .git-blame-ignore-revs`.
    `scripts/bootstrap.sh` prints that line, as it does for other setup.
  - Under squash merge, the commit that lands is the squash, so its hash is known only after the merge.
    Each move PR therefore adds the **previous** move PR's squash hash. A one-line `chore` PR adds the last.
  - A move PR stays move-only, so its squash commit is the move.
- **One area per PR**, merged when no other open PR touches those paths. Open branches are listed with
  `gh pr list` and checked against the area's paths before the PR opens, and again before it merges.
- **The proof that no test is lost or gained:**
  1. `cargo nextest list --workspace --message-format json` (or `cargo test --workspace -- --list
     --format terse`), before and after.
  2. Map the before list through the PR's rename table: binary `<old>` → `<area>`, test `<name>` →
     `<file>::<name>`, and for unit tests the module path change.
  3. Diff the two lists. The diff is empty, and the PR body shows the counts.

  The same lists give the ignored-test count, checked against `gov quarantine`.
- **`rust-macos`:** every move PR waits for it. Each touches paths that `github-workflow.md` §6 names, or
  will name (R7).
- **Rollback** is a revert of the move commit. It is pure, so the revert is too. The previous names come
  back with it, quarantine keys and spec paths included.

**Order, and why it differs from "integration tests → unit tests → src layers":**

| Slice | What | Why here |
| --- | --- | --- |
| 1 | `apps/tui/tests` areas, one or two per PR, then `crates/core/tests`; `.git-blame-ignore-revs`; the R3.4 name rule | Nothing imports a test file but `support/` and the `#[path]` includes, so this is the lowest-risk move. It builds the `--list` proof tooling first. After RFC-0053 slice 2 |
| 2 | `module_layout.py` P1-P6 with ratchet rows for everything not yet moved, `self_named_module_files` with ratchet rows, and the doc rewrite (Appendix A) | The rules are checked before the bulk moves, so each later PR removes ratchet rows rather than adding rules |
| 3 | One PR per `apps/tui/src` area: the folder move (R4.1), the `mod.rs` form (M1), the unit-test form (R2) and the renames, together | **Each file moves once.** Unit tests first, then folders, would move every `*_tests.rs` twice and churn blame twice |
| 4 | The thin extraction, one area per PR (`refactor`, not in `.git-blame-ignore-revs`) | Real refactors. Private items become `pub(super)`. Each PR runs the full suite |
| 5 | `crates/core/src` (R4.2), if Q7 is accepted | Its public paths ripple into `apps/tui`, so once, last |

Slice 3's PR order follows the open-PR load: the areas with the fewest open branches first.

## R7. Every site that keys on a name

A move changes every path, binary name and test name it touches. These are the sites, with what keys on
what. "Loud" means a stale entry fails a check; "silent" means it does not.

| Site | Keys on | Count today | Stale is |
| --- | --- | --- | --- |
| `tests/quarantine.yaml` (`tools/rusekit/gov/quarantine.py`) | `<file>::<fn>` | 6 entries: 2 in integration files (`agent_ssh.rs`, `parity_compare.rs`), 4 in `src/` files | loud: a stale entry fails `gov quarantine` |
| `spec/PRD.yaml` `verify:` | file paths | 40 occurrences of `apps/tui/tests/…` paths, on 16 `verify:` lines (18 with `crates/core/tests`) | loud for done features: spec-validate 5d' |
| `spec/design-requirements.yaml` evidence | `path::fn` | 19 `apps/tui/tests` paths | warn: `docs check` source paths |
| `spec/POLICY.yaml` `evidence_tests` | file paths | 2 (`no_usize_coords.rs`, `revision_log_sites.rs`) | loud: spec-validate |
| `spec/contracts/persistence-format.yaml` | file paths | 2 (`journal_roundtrip.rs`, `journal_torn_write.rs`) | warn |
| `spec/change-kinds.yaml` (**merge-gated**) | `^apps/tui/src/persist/(rj01\|rjs0)\.rs$`, `persist/journal(\.rs\|/)`, `remote/protocol\.rs$` | 3 patterns | **silent**: under M1, `rj01.rs` becomes `rj01/mod.rs` and stops matching. The persist PR widens the pattern to `(rj01\|rjs0)(\.rs$\|/)`. It goes to the maintainer |
| `spec/verification.yaml` | comments only (`no_stray_scratch_dirs.rs`) | 1 | — |
| `spec/architecture.yaml` scans | `apps/tui/src/input/**`, `app/session/intercepts/**`, core paths | 4 + 9 + 2 | **silent** for a scan path that matches nothing (the scan reports fewer files and passes); loud for a moved `txn_only_mutation` allow path (the mutation then counts as outside it). The PR compares `ruse arch deps`'s per-scan file counts before and after |
| `clippy.toml` `disallowed-methods` | `ruse_tui::trust::*`, `ruse_tui::app::dispatch::*`, `ruse_core::document::*` | 2 + 3 + 18 (+ `editor`, `transaction`, `workspace`) | loud: clippy warns on an unresolved path, and `-D warnings` fails |
| Live docs citing `apps/tui/tests/*.rs` | paths | 55 unique paths in `docs/` and `spec/` outside dated records (78 unique repo-wide, 238 occurrences in 74 files) | warn: `docs check` lists them, and the PR fixes every warning |
| `docs/operations/github-workflow.md` §6, `AGENTS.md` (rust-macos list) | `apps/tui/src/{pty,signals,child,sched,terminal,term_buffer,persist,clipboard,shell}…`, `lsp/process.rs`, `remote/transport.rs`, "the PTY, suspend and agent-client integration tests", `resource_bounds.rs`, `shell_options.rs` | 1 list, in 2 places | silent: prose. It becomes `src/platform/**`, `src/sched/**`, `src/vterm/buffer/**`, `src/persist/**`, `lsp/process.rs`, `remote/transport.rs`, and the test areas `lifecycle`, `terminal`, `vterm`, `remote`, plus `session/resource_bounds.rs` and `cmdline/shell_options.rs`. `platform/**` also brings in `caps` and `breakcheck`, which are not platform-sensitive today. One glob is simpler, and the cost is a `rust-macos` wait on their changes |
| CI workflows (`--test <name>`) | binary names | 0 in `.github/` | — |
| `tools/parity/gen_sessions.py:369` | `--test parity_compare` | 1 | loud: cargo fails on an unknown target |
| `tools/parity/vttest_record.py:18`, `tools/parity/pattern_oracle.py:52`, `docs/design/vim-regex.md`, `docs/operations/testing-and-benchmarks.md` | `--test term_grid_vttest`, `--test pattern_oracle` in prose | 4 | silent: prose |
| `tools/rusekit/verify/run.py` `_failed_targets`, `tools/tests/test_verify.py` | parses `--test <x>` generically | 0 names | — |
| RFC-0053's example `binary(pty_e2e)` and its slice-2 `.config/nextest.toml` | binary names | 1 example; the config has no binary filter (R3: no test groups) | the example is in a dated record. `testing-and-benchmarks.md` gets the `binary(lifecycle)` form |
| `apps/tui/tests/support/`, `parity_ratchet/`, `source_scan/` | `mod support;` in 60 files, `#[path]` in 17; `mod parity_ratchet;` in 3, `mod source_scan;` in 6; the cross-crate `#[path]` in 2 core tests | — | loud: compile errors |
| `apps/tui/src/lib.rs:152,166`, `apps/tui/benches/{disk_check,frame_panes,journal_replay,sched_latency}.rs`, `apps/tui/benches/lsp_pos.rs:19` (`../src/lsp/model.rs`) | `#[path]` | 7 | loud: compile errors. Unchanged while `support/` and `lsp/` stay |
| `apps/tui/tests/fixtures/` | `CARGO_MANIFEST_DIR` joins | — | unchanged: `fixtures/` stays |
| Proptest regression files | the source path | 25: 5 beside integration tests, 20 under `<crate>/proptest-regressions/` mirroring `src/` | **silent**: moved with their source in the same commit, and P6 then checks it |
| `.github/workflows/fuzz.yml:36` (collects new seeds) | `*.proptest-regressions` | 1 glob | unaffected by the moves. It does not collect the 20 `proptest-regressions/**/*.txt` files today, which is an existing gap to be filed, not this RFC's |
| Guards that list or scan test paths | `debug_hook_guards.rs` (`ALLOWED`, `SUPPORT`, `SELF`), `no_stray_scratch_dirs.rs` (`REQUIRED`, `HUNG_UP`, `CWD_CHANGERS`, `BIN_NAMERS`, `FRAME_WRITERS`, `SELF`, `BIN_SPAWNER`, `FRAME_BUILDER`), `no_process_ids.rs` (`SCANNED`), `source_scan/mod.rs` | paths | — | `debug_hook_guards` and `no_process_ids` are loud (stale-entry and `exists` checks). `no_stray_scratch_dirs`'s tables are checked per table in the `guards` PR |
| `tools/tests/test_verify_cache.py:745-751` (the walker table), `tools/rusekit/verify/cache.py:92` | file paths of Rust walkers | 4 rows (l. 745-751) | loud: the test fails when a walker is missing from the table |
| `tools/tests/test_size_scan.py`, `tools/tests/test_inv_exemptions.py`, `tools/dupfind/src/main.rs` tests | synthetic paths | — | unaffected: they test the predicate (R2) |
| Self-re-running tests | test names | 7 sites (R3.4) | mostly loud, see R3.4 |
| `apps/tui/tests/fixtures/lsp/scripted_server.py`, `fuzz/fuzz_targets/key_session.rs`, `tests/parity/*/known-divergences.txt`, `tools/parity/fixtures/nvim/*.jsonl` | paths in comments | 12 files | silent: prose. The PR's grep catches them |
| `use ruse_tui::<module>` in tests, benches, `fuzz/` | public module paths | `headless` 64 (stays), `persist` 25 (stays), `term_grid` 11, `input` 8, `shell` 5, `remote` 5, `fuzz_entry` 5, `screen`, `line_index`, `keys`, `highlight`, `child`, `caps` 2 each, `folds` 1 | loud: compile errors |
| Out of repo: agent briefs, memory notes, `chain-pr.sh` | paths, binary names | — | silent. Updated with slice 1 |

## Reference Invariants

- **None changes.** The layout carries no behaviour.
- The scans that enforce INV-DOC-VIEW, INV-KEY-ROUTE and the input boundary (`spec/architecture.yaml`) key
  on paths. R4 keeps their paths, or makes them a glob (R4.2). Each move PR shows the scan's file counts in
  `ruse arch deps` unchanged, or grown only by the files the glob newly covers.
- INV-CHILD, INV-TRUST-1, INV-CMD-PATH and INV-TXN's clippy bans key on module paths (`clippy.toml`). A
  stale path is a clippy warning, so it is loud.

## Failure modes & Recovery

| Failure | Caught by | Recovery |
| --- | --- | --- |
| A test is lost or doubled in a move | the `--list` diff (R6) | fix in the PR |
| A self-re-running test runs 0 tests | its `N passed` assertion (R3.4) | derive the name from `module_path!()` |
| A proptest seed file is left behind | P6 | `git mv` it |
| A `change-kinds.yaml` pattern stops matching | nothing automatic; R7 lists it | the persist PR widens it; maintainer merge |
| An open PR conflicts with a move | the open-PR check before merge (R6) | merge one, rebase the other |
| A rule turns out wrong | review of a later PR | amend D-097 (R5), or revert the move |

## Security impact

None. No code path, permission or dependency changes. `.git-blame-ignore-revs` only changes blame output.

## Performance impact

- Run time: none intended. Under nextest the tests run as before.
- Build time and disk: expected to drop (126 → 19 integration binaries); measured in slice 1 (R3.5).

## Compatibility & Migration

- **No user-facing change.**
- **Contributors:**
  - `cargo test -p ruse-tui --test pty_e2e` becomes `--test lifecycle`, and nextest's `binary(pty_e2e)`
    becomes `binary(lifecycle) & test(/^e2e::/)`;
  - `git log --follow` and GitHub's rename detection follow a pure move;
  - blame skips the moves after the `git config` line.
- **Open branches** conflict with each area's move. One area per PR and the open-PR check bound it.

## Rollback

- **Per slice.** A revert of the move PR. Pure moves revert cleanly. A later PR that edited a moved file
  makes the revert conflict, which is the normal cost of reverting any change.
- **The checker** (slice 2) reverts with its doc. With no rules, the tree is unconstrained again, as
  today.
- **How long it stays cheap.** Each later PR writes against the new paths, so reverting after a milestone
  costs as much as the move did. The decision is reversible in principle. In practice it is permanent after
  slice 3, which is why it is an RFC.

## Whole-project lens

- **Both profiles (Vim, Emacs):** test areas `vim` and `emacs` keep both parity harnesses. No source change.
- **Both build profiles:** the `cfg_attr(not(debug_assertions), ignore)` tests keep their attributes, as
  module items. `rust-release` sees the same `--list` set.
- **Platforms:**
  - the 61 `#![cfg(unix)]` test files keep their gating as module attributes;
  - `#[cfg(unix)] pub(crate) mod pty;` moves into `platform/mod.rs`;
  - every move PR waits for `rust-macos` (R6).
- **Remote:** `remote/` keeps its name in `src/` and gets a test area of the same name.
- **Plugin API:** deferred (D-039), but the layout gives it a place: a future `plugin/` folder is a table
  row (R5).
- **Fuzz** (a separate workspace): it imports `ruse_tui::fuzz_entry`, which stays at the root.
- **dupfind** (a separate workspace): its `--tests` predicate is reconciled (R2). The `self_named_module_files`
  lint is not set there; it is out of scope.
- **Design requirements:**
  - OPS-003 (quarantine) keys change, and the check stays loud;
  - DET-006 (seeds) is guarded by P6;
  - CONTRIB-001 (onboarding) is helped by F1;
  - XPLAT-005: no change.

## Observability

- `docs check` prints the checker's errors (P1-P6) and the ratchet's remaining rows.
- The remaining rows are the progress of slice 4.

## Alternatives

| Option | For | Against | Verdict |
| --- | --- | --- | --- |
| (a) This RFC | one criterion; one checker; the folder is the module; tests found by behaviour | one large move, about 42 100 lines extracted in slice 4, every branch conflicts once | recommended |
| (b) Keep `x.rs` + `x/`, ban `mod.rs` (`mod_module_files`) | the majority form today; 16 renames | the module's code stays outside its folder; two entries per module | not the maintainer's direction (R1) |
| (c) `mod.rs` without the thin rule | no extraction; no custom check | code found in files all named `mod.rs`: fails F1 | rejected |
| (d) Integration areas by harness (`pty/`, `pty/lsp/`, `headless/`) | mirrors how the test runs; PTY-only areas gate `cfg(unix)` once | LSP, files and Emacs tests split by harness; a reader looks for the behaviour; `pty/lsp/` is 3 segments | rejected (Q4) |
| (e) One integration binary (`tests/suite/main.rs`, areas as modules) | the fewest links; `support` needs no `#[path]` | `--test <area>` is gone (only a filter); one abort ends the whole suite under `cargo test`; 3-4 segment paths | rejected: areas keep `--test lsp` and F1 |
| (f) Group by layer with a dependency rule | catches a cycle | the graph has one 23-module cycle today; a new guard failing at once | rejected now (Re-evaluation) |
| (g) Only rename, do not move (fix N3-N5, keep the folders) | small | the 53-entry top level and 115 flat tests stay | rejected: it misses the problem |

## Rejected approaches

- **A line cap for thin `mod.rs`.** It lets a short `fn` through and fails long module docs (R1).
- **A name-content check.** 116 of 228 type-holding files would be flagged (R0).
- **A layout guard per rule.** Each rule is a P-rule of the one checker (R5).
- **Unit tests before source folders.** Every `*_tests.rs` would move twice (R6).
- **Rewriting dated records** (`docs/reviews/`, accepted RFCs, `spec/DECISIONS.md`) to the new paths. They
  quote the tree as it was, and `docs check` already skips them.
- **Root `pub use` aliases for moved public modules** (`pub use platform::shell;`). That gives two names
  for one module, the opposite of findability. Call sites are updated instead.

## Trade-offs

- **Gained:**
  - folders found by name, and code found by file name;
  - tests found by behaviour;
  - one place for every new file, checked;
  - the INV-DOC-VIEW scan as a glob (if Q7);
  - fewer test binaries, by an amount to be measured.
- **Paid:**
  - one large move, and conflicts with every open branch, once per area;
  - the slice-4 extraction, a real refactor of 79 files;
  - test names one segment longer;
  - one more rule set to learn, written down in one doc and checked by one checker.

## Re-evaluation conditions

- The module graph's 23-module cycle is broken. Then reopen a dependency direction between folders (f).
- A folder passes about 20 entries. Regroup it under the same rules.
- The checker's exception table grows past its ratchet rows with permanent rows that keep coming. That
  suggests a rule is wrong; amend it.
- A test needs its own process under `cargo test` (a custom harness, a process-wide mutation that cannot be
  locked). It gets its own area binary with one file, as an exception row.
- nextest is rolled back (RFC-0053 § Rollback). The shared-process table of R3.4 is then reviewed again
  against the merged binaries.

## Open questions

Each with a recommendation. The maintainer accepts or changes each.

1. **Q1 — module form.** `foo/mod.rs` everywhere, enforced by `self_named_module_files`. Or ban `mod.rs`
   (b). **Recommend `mod.rs`** (the accepted direction): the folder is the module.
2. **Q2 — thin rule.** The item rule (M2), checked by `module_layout.py` P1, with ratchet rows per area
   until slice 4 extracts the code. Or a line cap. **Recommend the item rule** with area-glob ratchet rows.
3. **Q3 — unit-test threshold.** A leaf keeps its tests inline at any size. A test module over 300 lines is
   a split trigger (guidance), and a directory module uses `tests.rs` or a hub. Or a hard line threshold
   that forces leaves to become directories. **Recommend the guidance.** A hard threshold forces 25 leaves
   into directories with invented code-file names.
4. **Q4 — integration areas.** By behaviour, 14 + 5 binaries (R3.2), or by harness (d). **Recommend by
   behaviour**, and the maintainer checks the four judgment calls under the table.
5. **Q5 — shared helpers.** One `#[path = "../support/mod.rs"]` per area root, plus the two cross-crate
   `source_scan` includes, as exception rows. Or a `ruse-test-support` crate. **Recommend `#[path]`**: no
   new crate, and the binary path stays available.
6. **Q6 — the name `observe/`** for `log`, `recover`, `codes`, `health`, `cache`, `debug_env`.
   `diagnostics` would collide with LSP diagnostics (`ui/diag_picker.rs`), and `stability` does not fit
   `codes` or `cache`. **Recommend `observe`**; `ops` is the alternative.
7. **Q7 — `crates/core`.** Regroup it (R4.2) as slice 5, or keep its 42-entry top level as the public API it
   is. **Recommend regrouping**, last. The `text/` glob closes the unscanned-new-file gap of INV-DOC-VIEW,
   and the 42 entries have the same findability problem.
8. **Q8 — order.** Integration tests, then one PR per source area with form and unit tests together, then
   extraction, then core (R6). Or the brief's order (integration, unit, src). **Recommend R6's order**:
   each file moves once.
9. **Q9 — the name `vterm/`** for the `:terminal` emulator (`term_grid` → `vterm/grid`, `term_buffer` →
   `vterm/buffer`), against keeping `term_grid`/`term_buffer` as two folders. **Recommend `vterm`.** It is
   one domain with one name, distinct from the host `platform/terminal`.
10. **Q10 — self-re-running tests.** Names derived from `module_path!()`, with an `N passed` assertion at
    every site, converted in the move PRs (R3.4). **Recommend yes.** It is the rule behind 7 sites that a
    move breaks.

## Slice plan

0. **This RFC** and D-097 (proposed). Docs only.
1. **Integration tests** (after RFC-0053 slice 2):
   - one PR per one or two `apps/tui/tests` areas, `guards` first: it runs no PTY, and its tables of other
     files' paths are then edited in one place by each later PR;
   - then `crates/core/tests`;
   - each PR carries the R7 rows for its files, the R3.4 conversions and the `--list` proof, and waits for
     `rust-macos`;
   - the first PR creates `.git-blame-ignore-revs` and measures R3.5.
2. **The checker:** P1-P6, the exception table with ratchet rows, `self_named_module_files` at `deny` with
   the remaining `x.rs` + `x/` modules as ratchet rows, the rewritten `module-layout.md` (Appendix A), and
   the R2 path predicates.
3. **`apps/tui/src` areas**, one PR each:
   - `platform` (child, pty, shell, signals, clipboard, breakcheck, terminal, caps);
   - `vterm`;
   - `syntax`;
   - `ui` (+ screen, graphics, image);
   - `view`;
   - `observe`;
   - `config` (+ trust; the `clippy.toml` paths);
   - `input` (+ keys, `unit_tests`, `feed_normal/grammar.rs`);
   - `persist` (+ the `change-kinds.yaml` pattern; merge-gated, so to the maintainer);
   - `lsp`, `remote`, `sched`, `app`.

   Each PR moves its folder, converts it to `mod.rs` form, moves its unit tests to R2, renames, and removes
   its ratchet rows for M1, P2 and P4.
4. **Thin extraction**, one area per PR. Each removes its P1 ratchet row.
5. **`crates/core/src`** (Q7), one PR. `spec/architecture.yaml` and `clippy.toml` change in it.

## Evidence and re-measuring

Run at the repo root, at `28e1a8f0`.

```sh
ls apps/tui/src | wc -l; ls crates/core/src | wc -l                                  # 53, 42
ls apps/tui/src/*.rs | wc -l; ls -d apps/tui/src/*/ | wc -l                          # 34, 19
cargo metadata --format-version 1 --no-deps -q | python3 -c 'import json,sys,collections
for p in json.load(sys.stdin)["packages"]:
    print(p["name"], collections.Counter(k for t in p["targets"] for k in t["kind"]))'
                                                                   # ruse-core test 11; ruse-tui test 115
git ls-files '*mod.rs' | wc -l                                                       # 19
for d in $(find crates/*/src apps/*/src -mindepth 1 -type d); do
  if [ -f "$d/mod.rs" ]; then echo mod; elif [ -f "$d.rs" ]; then echo x; fi; done | sort | uniq -c   # 16 mod, 71 x
find crates/*/src apps/*/src -name tests.rs | wc -l                                  # 38
find crates/*/src apps/*/src -name '*_tests.rs' | wc -l                              # 78 (36 beside, 42 under a hub)
grep -rlE '^\s*mod tests\s*\{' crates/*/src apps/*/src | wc -l                       # 161
ls apps/tui/tests/*.rs | sed 's/_.*//' | sort | uniq -c | sort -rn | head -3         # 49 pty, 7 vim, 6 term
git grep -n -E "(set_var|remove_var|set_current_dir)\(" -- apps/tui/tests crates/core/tests   # 3, all literals
git grep -n -E '"--exact"' -- apps crates                                            # the self-re-run sites
git grep -o -E "apps/tui/tests/[a-z_0-9]+\.rs" | wc -l                               # 238
git ls-files | grep -c proptest-regressions                                          # 25
python3 tools/ruse.py arch deps                                                      # PASS; scan file counts
cargo clippy --explain self_named_module_files | head -2
```

Measured with short Python scripts over the same tree (comments, strings and test items blanked with
`rusekit.gov.rust_discipline.strip_comments_strings` and `rusekit.arch.source_scan.blank_test_items`):
- the directory-module files holding items (79, 51 227 lines; about 42 100 outside their inline tests);
- the inline test module sizes (161; 48 over 200 lines, 32 over 300; of the leaves, 25 over 300);
- the strongly connected component of the non-test top-level module graph (23 of 40);
- the N3/N4/N6 violations;
- the name-content match (112 of 228);
- the `document → view` forbid list run over the core candidates for `text/` (`stamped` fails it;
  `revision_log`, `change_log` and `cause` pass).

## Appendix A: the replacement `module-layout.md`

The text below replaces `docs/contributing/module-layout.md` in slice 2, together with the checker. It is not
in force while D-097 is proposed: the current file describes the tree as it is, and `docs check` measures
that.

> **Module layout and test files.** One criterion: findability. A folder is found by its name, code by its
> file name, any file by at most two path segments (F1). Paths are code: the path is the module path.
>
> **Naming.**
> - N1: a folder is a domain noun.
> - N2: a file is named for the one concept it holds, and reads as `parent::file`.
> - N3: no stutter.
> - N4: no generic names (list); `tests/support/` is the one exception.
> - N5: test files are named for the behaviour; `_pty` only tells two files of one topic apart.
> - N6: no two code files of one crate share `parent/file`.
> - A file's main type and its name agree (review).
>
> **Modules.**
> - M1: a module with children is `foo/mod.rs` (clippy `self_named_module_files`).
> - M2: `mod.rs` and `lib.rs` hold only docs, comments, attributes, `mod` and `use` declarations.
> - M3: a leaf is `foo.rs`.
>
> **Unit tests.**
> - U1: inline in a leaf.
> - U2: `foo/tests.rs` in a directory module.
> - U3: hub `foo/tests/mod.rs` + `foo/tests/<topic>.rs` for several topics.
> - U4: test-only files live under `tests/` or are `tests.rs`.
> - A leaf test module over 300 lines is a split trigger.
>
> **Integration tests.** `<crate>/tests/<area>/main.rs` + `<file>.rs`, areas by behaviour (table);
> `tests/support/` the one helper folder, included by `#[path]` from each area root; `tests/fixtures/`.
>
> **Source top level.** The table of allowed top-level entries per crate (R4); a new folder is a new row.
>
> **Exceptions.** One table: path (glob), rule, reason, permanent or until an issue. Ratchet rows only
> shrink; a row matching nothing is an error.
>
> **Adding a rule.** An amendment to D-097; the rule goes into `tools/rusekit/docs/module_layout.py`; no
> new guard file.
>
> **Re-measuring.** `python3 tools/ruse.py docs check`.
