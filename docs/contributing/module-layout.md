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
- **Checked (P5)** over `src/`, `tests/` and `benches/`: N3 (a stem that is, starts with `<parent>_` or ends
  with `_<parent>`), N4 (the fixed list `util`, `utils`, `misc`, `common`, `helpers`, `helper`, `stuff`,
  `impl`, `base`, `shared`), N6 (non-test code files under `src/`, keyed by their module path, so
  `foo/mod.rs` is `parent/foo`) and N7 (a `_pty` or `_tests` suffix set aside first; `tests` never counts).
- A file's name and its main type agree (checked in review).

## Modules

- M1: a module with children is `foo/mod.rs`. **Checked (P1):** no `foo.rs` beside a `foo/` under `src/`,
  and every `.rs` under `src/` is declared by a `mod` (`P1 undeclared`).
- M2′: `mod.rs` and `lib.rs` hold declarations and data, and no behaviour. **Checked (`P1 behaviour`)** by
  count: `fn` bodies, `impl` blocks, `macro_rules!` and inline `mod {}`, comments and literals blanked. The
  files that hold behaviour today are ratchet rows; RFC-0054 slice 4 (#2829) moves it out.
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

Each entry at the top of a crate's `src/` is a row: its charter (what belongs, and what does not), and for a
folder the subfolders it holds. The reasons are in RFC-0054 R4.1, R4.2 and R4.4. A new module, area or crate
is placed by these rows (R4.3). **Checked (P4):** an entry with no row, or a subfolder its row does not list
(`tests/` hubs aside), fails, and so does a row that names nothing. Deeper folders are a review call (N1).

### `apps/tui/src`

| Entry | Charter | Subfolders |
| --- | --- | --- |
| `apps/tui/src/app/` | the session, the event loop, dispatch, the Ex executors, the CLI, `:checkhealth`. Not drawing, not OS calls | `dispatch`, `file_cmds`, `lsp_coordinator`, `session`, `set_exec` |
| `apps/tui/src/config/` | the config layers, their schema and reload, workspace trust. Not option semantics | |
| `apps/tui/src/highlight/` | styled spans and virtual lines for the window render, whatever the source: tree captures, Markdown, Org, search. Parses injected slices only to colour them | |
| `apps/tui/src/input/` | keys to `Command`s for every profile, and the macro key codec. Never editor state | `ex`, `feed`, `options` |
| `apps/tui/src/lsp/` | the language-server client | `libraries`, `roots`, `sync`, `writer` |
| `apps/tui/src/observe/` | logs, cache reports, debug overrides. Not user messages | |
| `apps/tui/src/persist/` | files on disk, the journal, crash recovery and the panic policy | `atomic`, `codec`, `fenc`, `journal`, `rj01` |
| `apps/tui/src/platform/` | the OS boundary: children, PTYs, shells, signals, the clipboard, the host terminal | `child`, `pty`, `shell`, `terminal` |
| `apps/tui/src/remote/` | the remote agent and its transports | |
| `apps/tui/src/sched/` | the one scheduler (D-079) | |
| `apps/tui/src/screen/` | the cell grid and its diff | |
| `apps/tui/src/syntax/` | the tree-sitter parse tree and the features that read it (grammars, indent); each takes `&Tree` from its caller. Colouring goes to `highlight/` | `indent` |
| `apps/tui/src/ui/` | drawing: renderers, pickers, messages and their codes, images, a window's geometry and view state | `image`, `line_layout`, `picker`, `render`, `window` |
| `apps/tui/src/vterm/` | the `:terminal` emulator | `buffer`, `grid` |
| `apps/tui/src/headless.rs` | a terminal-free session over the real key path | |
| `apps/tui/src/fuzz_entry.rs` | the entry points of the `cargo fuzz` targets, compiled only under `--cfg fuzzing` | |
| `apps/tui/src/lib.rs` | the crate root: module declarations and the test-support includes | |
| `apps/tui/src/main.rs` | the `ruse` binary, a shim over the library | |

### `crates/core/src`

| Entry | Charter | Subfolders |
| --- | --- | --- |
| `crates/core/src/text/` | the document layer: text, edits, transactions, undo, anchors, snapshots, revision records. Never `View`, `Workspace` or modes (INV-DOC-VIEW) | `document` |
| `crates/core/src/chars/` | the character model: width, case, classes | `cells` |
| `crates/core/src/register/` | the register store, the `"+` provider seam, the `"=` evaluator | |
| `crates/core/src/command/` | commands, their registry, keymap resolution, requested effects | `line_form` |
| `crates/core/src/motion/` | the geometry of the editing grammar | `findmatch`, `textobj` |
| `crates/core/src/editor/` | the editor state and the plan/commit pipeline | `cindent`, `commit`, `ex_cmd`, `format`, `line_cmds`, `planner`, `substitute` |
| `crates/core/src/pattern/` | the Vim-dialect regex abstraction (D-028) | |
| `crates/core/src/workspace/` | the buffers, views and windows of one editor, headless | |
| `crates/core/src/code.rs` | stable error codes (D-082) | |
| `crates/core/src/interrupt.rs` | the user-interrupt checkpoint | |
| `crates/core/src/stamped.rs` | stamped async results and the freshness rule (D-080). It names `Workspace`, so it is not in `text/` | |
| `crates/core/src/trace.rs` | command-level edit traces | |
| `crates/core/src/window_options.rs` | the window-local display and fold options | |
| `crates/core/src/lib.rs` | the crate root: module declarations and re-exports | |

## Moving files

Use `tools/layout_move.py` with a mapping under `tools/layout_moves/`, never by hand (RFC-0054 R6).

## `#[path]`

**Checked (P7):** `#[path]`, and `path =` inside `cfg_attr`, appears only at a site with a permanent row
below, keyed `<file> → <target>`. The sites are the crate roots and benches that include test support, and
one row across crates: tui reaches core's `tests/support/{proptest_cases,source_scan}.rs`, because core is the
dependency root and both files are std and proptest only (RFC-0054 R3.3). The area roots that include core's
files themselves are ratchet rows until `tests/support/mod.rs` includes them once.

## Exceptions

Permanent rows: path, rule, reason.

| Path | Rule | Reason |
| --- | --- | --- |
| `apps/tui/tests/vterm_osc_bound.rs` | P3 | installs a counting `#[global_allocator]`, so it is its own binary and runs alone (R3.5) |
| `apps/tui/tests/vterm_scrollback_heap.rs` | P3 | installs a counting `#[global_allocator]`, so it is its own binary and runs alone (R3.5) |
| `apps/tui/tests/vterm.rs` | P5 N7 | the `vterm` area root; it shares `vterm` with the two allocator binaries, which stay top-level targets (R3.5) |
| `apps/tui/tests/vterm_osc_bound.rs` | P5 N7 | a top-level target of its own (R3.5), named for its area |
| `apps/tui/tests/vterm_scrollback_heap.rs` | P5 N7 | a top-level target of its own (R3.5), named for its area |
| `crates/core/src/lib.rs → crates/core/tests/support/proptest_cases.rs` | P7 | the unit tests share the integration tests' proptest config (R3.3) |
| `apps/tui/src/lib.rs → apps/tui/tests/support/hygiene.rs` | P7 | the unit tests share the process hygiene of the integration tests (R3.3) |
| `apps/tui/src/lib.rs → apps/tui/tests/support/fake_lsp.rs` | P7 | the unit tests drive the same fake language server (R3.3) |
| `apps/tui/src/lib.rs → crates/core/tests/support/proptest_cases.rs` | P7 | the one cross-crate row: core is the dependency root, and the file is std and proptest only (R3.3) |
| `apps/tui/benches/disk_check.rs → apps/tui/tests/support/hygiene.rs` | P7 | a bench target cannot `use` the test support (R3.3) |
| `apps/tui/benches/frame_panes.rs → apps/tui/tests/support/hygiene.rs` | P7 | a bench target cannot `use` the test support (R3.3) |
| `apps/tui/benches/journal_replay.rs → apps/tui/tests/support/hygiene.rs` | P7 | a bench target cannot `use` the test support (R3.3) |
| `apps/tui/benches/sched_latency.rs → apps/tui/tests/support/hygiene.rs` | P7 | a bench target cannot `use` the test support (R3.3) |
| `apps/tui/benches/lsp_pos.rs → apps/tui/src/lsp/model.rs` | P7 | benches the crate-private position model without widening the public surface |
| `apps/tui/tests/support/hygiene.rs → apps/tui/tests/support/proc_probe.rs` | P7 | `hygiene.rs` is loaded as `support::hygiene` and by `#[path]` from `src/lib.rs` and the benches; only a `#[path]` resolves its child the same in all three |

Ratchet rows: path, rule, ceiling, generated. A count above its ceiling fails, and so does a file with no
row; `python3 tools/ruse.py docs check --write` lowers each ceiling to its count and removes the rows at 0, and
never adds one. A row that matches no violation fails. There are no glob rows.

<!-- module-layout ratchet: begin -->
| Path | Rule | Ceiling |
| --- | --- | --- |
| `apps/tui/benches/term_scroll.rs` | P5 N7 | 1 |
| `apps/tui/benches/term_slice.rs` | P5 N7 | 1 |
| `apps/tui/benches/term_snapshot.rs` | P5 N7 | 1 |
| `apps/tui/src/app/dispatch/mod.rs` | P1 behaviour | 25 |
| `apps/tui/src/app/dispatch/quit/mod.rs` | P1 behaviour | 5 |
| `apps/tui/src/app/dispatch/tests/mod.rs` | P1 behaviour | 2 |
| `apps/tui/src/app/file_cmds/edit/mod.rs` | P1 behaviour | 3 |
| `apps/tui/src/app/lsp_coordinator/completion/mod.rs` | P1 behaviour | 44 |
| `apps/tui/src/app/lsp_coordinator/completion/tests/mod.rs` | P1 behaviour | 15 |
| `apps/tui/src/app/lsp_coordinator/doc_sync/mod.rs` | P1 behaviour | 19 |
| `apps/tui/src/app/lsp_coordinator/mod.rs` | P1 behaviour | 21 |
| `apps/tui/src/app/lsp_coordinator/resource_ops/mod.rs` | P1 behaviour | 38 |
| `apps/tui/src/app/lsp_coordinator/supervisor/command/mod.rs` | P1 behaviour | 18 |
| `apps/tui/src/app/lsp_coordinator/supervisor/mod.rs` | P1 behaviour | 30 |
| `apps/tui/src/app/lsp_coordinator/supervisor/tests/mod.rs` | P1 behaviour | 51 |
| `apps/tui/src/app/lsp_coordinator/sync_poll/mod.rs` | P1 behaviour | 20 |
| `apps/tui/src/app/lsp_coordinator/tests/mod.rs` | P1 behaviour | 89 |
| `apps/tui/src/app/lsp_coordinator/workspace_edit/mod.rs` | P1 behaviour | 23 |
| `apps/tui/src/app/session/emacs_files/mod.rs` | P1 behaviour | 17 |
| `apps/tui/src/app/session/ex_line/exec/mod.rs` | P1 behaviour | 17 |
| `apps/tui/src/app/session/frame/mod.rs` | P1 behaviour | 22 |
| `apps/tui/src/app/session/intercepts/mod.rs` | P1 behaviour | 8 |
| `apps/tui/src/app/session/intercepts/normal_keys/mod.rs` | P1 behaviour | 14 |
| `apps/tui/src/app/session/keys/mod.rs` | P1 behaviour | 10 |
| `apps/tui/src/app/session/mod.rs` | P1 behaviour | 21 |
| `apps/tui/src/app/set_exec/mod.rs` | P1 behaviour | 26 |
| `apps/tui/src/config/mod.rs` | P1 behaviour | 8 |
| `apps/tui/src/highlight/mod.rs` | P1 behaviour | 8 |
| `apps/tui/src/highlight/tests/mod.rs` | P1 behaviour | 14 |
| `apps/tui/src/input/ex/cmd/mod.rs` | P1 behaviour | 13 |
| `apps/tui/src/input/ex/cmd/tests/mod.rs` | P1 behaviour | 3 |
| `apps/tui/src/input/ex/mod.rs` | P1 behaviour | 19 |
| `apps/tui/src/input/feed/normal/mod.rs` | P1 behaviour | 7 |
| `apps/tui/src/input/mod.rs` | P1 behaviour | 37 |
| `apps/tui/src/input/options/set/mod.rs` | P1 behaviour | 17 |
| `apps/tui/src/input/options/set/tests/mod.rs` | P1 behaviour | 6 |
| `apps/tui/src/input/tests/mod.rs` | P1 behaviour | 6 |
| `apps/tui/src/lib.rs` | P1 behaviour | 13 |
| `apps/tui/src/lsp/libraries/mod.rs` | P1 behaviour | 14 |
| `apps/tui/src/lsp/mod.rs` | P1 behaviour | 8 |
| `apps/tui/src/lsp/roots/mod.rs` | P1 behaviour | 23 |
| `apps/tui/src/lsp/sync/mod.rs` | P1 behaviour | 35 |
| `apps/tui/src/lsp/writer/mod.rs` | P1 behaviour | 39 |
| `apps/tui/src/persist/atomic/mod.rs` | P1 behaviour | 31 |
| `apps/tui/src/persist/atomic/tests/mod.rs` | P1 behaviour | 34 |
| `apps/tui/src/persist/codec/mod.rs` | P1 behaviour | 37 |
| `apps/tui/src/persist/fenc/mod.rs` | P1 behaviour | 9 |
| `apps/tui/src/persist/journal/mod.rs` | P1 behaviour | 33 |
| `apps/tui/src/persist/journal/writer/mod.rs` | P1 behaviour | 25 |
| `apps/tui/src/persist/mod.rs` | P1 behaviour | 6 |
| `apps/tui/src/persist/rj01/mod.rs` | P1 behaviour | 49 |
| `apps/tui/src/persist/rj01/tests/mod.rs` | P1 behaviour | 31 |
| `apps/tui/src/platform/child/env/mod.rs` | P1 behaviour | 9 |
| `apps/tui/src/platform/pty/mod.rs` | P1 behaviour | 42 |
| `apps/tui/src/platform/pty/tests/mod.rs` | P1 behaviour | 20 |
| `apps/tui/src/platform/shell/mod.rs` | P1 behaviour | 27 |
| `apps/tui/src/platform/terminal/caps/mod.rs` | P1 behaviour | 3 |
| `apps/tui/src/platform/terminal/decode/mod.rs` | P1 behaviour | 34 |
| `apps/tui/src/platform/terminal/decode/tests/mod.rs` | P1 behaviour | 15 |
| `apps/tui/src/platform/terminal/reader/mod.rs` | P1 behaviour | 23 |
| `apps/tui/src/sched/mod.rs` | P1 behaviour | 59 |
| `apps/tui/src/screen/mod.rs` | P1 behaviour | 16 |
| `apps/tui/src/syntax/indent/mod.rs` | P1 behaviour | 28 |
| `apps/tui/src/ui/line_layout/mod.rs` | P1 behaviour | 44 |
| `apps/tui/src/ui/picker/mod.rs` | P1 behaviour | 16 |
| `apps/tui/src/ui/render/mod.rs` | P1 behaviour | 19 |
| `apps/tui/src/ui/window/folds/anchored/mod.rs` | P1 behaviour | 7 |
| `apps/tui/src/ui/window/folds/indent/mod.rs` | P1 behaviour | 6 |
| `apps/tui/src/ui/window/folds/mod.rs` | P1 behaviour | 36 |
| `apps/tui/src/ui/window/folds/motion_keys/mod.rs` | P1 behaviour | 1 |
| `apps/tui/src/ui/window/view/mod.rs` | P1 behaviour | 15 |
| `apps/tui/src/vterm/buffer/mod.rs` | P1 behaviour | 32 |
| `apps/tui/src/vterm/grid/mod.rs` | P1 behaviour | 57 |
| `apps/tui/tests/guards.rs → crates/core/tests/support/source_scan.rs` | P7 | 1 |
| `apps/tui/tests/persist.rs → crates/core/tests/support/proptest_cases.rs` | P7 | 1 |
| `apps/tui/tests/session.rs → crates/core/tests/support/proptest_cases.rs` | P7 | 1 |
| `apps/tui/tests/trace.rs → crates/core/tests/support/proptest_cases.rs` | P7 | 1 |
| `apps/tui/tests/vim.rs → crates/core/tests/support/proptest_cases.rs` | P7 | 1 |
| `apps/tui/tests/vterm.rs → crates/core/tests/support/proptest_cases.rs` | P7 | 1 |
| `crates/core/src/chars/cells/mod.rs` | P1 behaviour | 43 |
| `crates/core/src/command/line_form/mod.rs` | P1 behaviour | 11 |
| `crates/core/src/command/mod.rs` | P1 behaviour | 5 |
| `crates/core/src/editor/cindent/indent/brace/mod.rs` | P1 behaviour | 12 |
| `crates/core/src/editor/cindent/indent/mod.rs` | P1 behaviour | 2 |
| `crates/core/src/editor/cindent/mod.rs` | P1 behaviour | 14 |
| `crates/core/src/editor/commit/mod.rs` | P1 behaviour | 21 |
| `crates/core/src/editor/ex_cmd/apply/mod.rs` | P1 behaviour | 7 |
| `crates/core/src/editor/ex_cmd/codec/mod.rs` | P1 behaviour | 32 |
| `crates/core/src/editor/ex_cmd/mod.rs` | P1 behaviour | 4 |
| `crates/core/src/editor/format/mod.rs` | P1 behaviour | 32 |
| `crates/core/src/editor/line_cmds/mod.rs` | P1 behaviour | 15 |
| `crates/core/src/editor/mod.rs` | P1 behaviour | 25 |
| `crates/core/src/editor/planner/insert/mod.rs` | P1 behaviour | 17 |
| `crates/core/src/editor/planner/mod.rs` | P1 behaviour | 28 |
| `crates/core/src/editor/substitute/mod.rs` | P1 behaviour | 23 |
| `crates/core/src/editor/tests/mod.rs` | P1 behaviour | 7 |
| `crates/core/src/lib.rs` | P1 behaviour | 3 |
| `crates/core/src/motion/findmatch/mod.rs` | P1 behaviour | 20 |
| `crates/core/src/motion/mod.rs` | P1 behaviour | 46 |
| `crates/core/src/motion/textobj/mod.rs` | P1 behaviour | 26 |
| `crates/core/src/pattern/mod.rs` | P1 behaviour | 27 |
| `crates/core/src/register/mod.rs` | P1 behaviour | 43 |
| `crates/core/src/text/document/mod.rs` | P1 behaviour | 123 |
| `crates/core/src/workspace/mod.rs` | P1 behaviour | 27 |
| `crates/core/src/workspace/tests/mod.rs` | P1 behaviour | 1 |
<!-- module-layout ratchet: end -->

## Adding a rule

An amendment to D-097, implemented in `tools/rusekit/docs/module_layout.py`. No new guard file.

## Re-measuring

`python3 tools/ruse.py docs check`.
