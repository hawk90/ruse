---
doc: rfc
project: ruse
title: "RFC-0047: A per-milestone hygiene pass for tests, duplication, single responsibility and signatures"
summary: >
  Milestone reviews report duplication, test organisation and size only as observations, and the follow-ups
  pile up; nothing measures duplicate logic or which test levels a behaviour has. This RFC adds a bounded
  hygiene pass to every milestone, run over the files the milestone touched and the issues it closed, before
  its review report: test levels and gaps first, then duplicate logic by syntax tree (revue's `dupfind`,
  vendored as a tool-only crate), then single responsibility (clippy measurement lints and the size report),
  then signatures. Small findings are fixed in the pass, large ones filed. Everything is report-only plus the
  existing ratchet; no new hard gate. A pilot over v0.2.14 is the evidence. Records D-089.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../operations/development-model.md
  - ../../operations/review-axes.md
  - ../../contributing/size-guidance.md
  - ../accepted/RFC-0036-size-as-guidance.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/dependencies.yaml
  - ../../reviews/2026-12-11-v0.2.13.md
---

# RFC-0047: A per-milestone hygiene pass for tests, duplication, single responsibility and signatures

- **Status:** proposed
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-089](../../../spec/DECISIONS.md) (open)
- **Issues:** #2400 (v0.2.15). Folds in #921 (mutation testing, report-only) and #924 (coverage, report-only),
  both v0.2.16. Builds on D-076 (size is guidance, RFC-0036) and D-034 (dependency policy).

## Summary

Each milestone gets one **hygiene pass** between its last feature PR and its review report. The pass covers
the non-test Rust files the milestone's merged PRs touched and the issues it closed, in a fixed order:

1. **Tests:** a test-level table per closed issue and the missing corner cases;
2. **Duplicate logic:** `dupfind` (syn-normalized bodies) on the scope;
3. **Single responsibility:** clippy's measurement lints and `gov size_report` on the scope;
4. **Signatures:** long parameter lists, bool parameters, tuples that should be named structs.

The pass takes about a fifth of a milestone and at most one of the three fix-agent slots. A finding that fits
in one small PR is fixed in the pass; anything bigger becomes a refactor issue in the next milestone (SRP
splits are pre-approved refactor issues, D-076). The review report gets a **Hygiene** section with the
pass's counts, fixes and filed issues. All measurement is report-only; the existing `gov ratchet` may later
hold a count, and any new hard gate needs its own decision.

## Premise: why now

- **The review axes observe, they do not act.** The v0.2.13 report assessed RA-STRUCT (size, duplication)
  and test organisation; their follow-ups were filed forward. Filing is right for large work, but small
  duplicates and missing corner cases are cheaper to fix while the milestone's code is fresh than as an issue
  two milestones later.
- **Duplicate logic is not measured.** No ruse tool finds it. Text matching (jscpd-style) misses copies with
  renamed variables, which is how copies in this codebase usually look (pilot: `disk_idle` / `typeahead_paint`
  differ only in names).
- **Test levels are invisible.** ruse has six levels (unit, headless integration, PTY end to end, parity
  oracle, property, release profile). Which ones a behaviour has is answered today only by reading the PR.
  The pilot found two v0.2.14 behaviours whose end-to-end tests are `#[ignore]`d in the release-profile run
  and one parity fix with no oracle fixture.
- **The tools exist next door.** The sibling project revue runs "tests PR, then duplicates + SRP PR" per unit
  (#1833 there; e.g. `9b6c59a7` then `602a8295`), with `tools/dupfind` (405 lines, syn) and
  `scripts/mutants.sh` (cargo-mutants on changed lines, report-only). Reusing them costs one vendoring slice.

## Evidence: the v0.2.14 pilot

Measured 2026-12-13 on `927f8822` (`main`; v0.2.14 has one open issue, #1015). Read-only: no code changed.

**Scope.** 46 merged PRs in milestone v0.2.14 (`gh pr list --state merged --search "milestone:v0.2.14"`),
65 closed issues. Their non-test `.rs` files under `apps/tui/src` and `crates/core/src` that still exist:
**129 files, 83,131 lines** (in-file `#[cfg(test)]` modules included in the line count). The range since the
v0.2.13 report (`09f46ed3..927f8822`) is 49 commits, 282 files, +34,675 / −4,082.

### 1. Duplicate logic (`dupfind`)

`dupfind crates/core/src apps/tui/src` (4,758 functions), then kept only candidates with at least one side in
scope and only `logic` (not `data`) bodies:

| `--block` | Block pairs (all) | Touching scope | Logic, touching scope |
| --- | --- | --- | --- |
| 60 (revue's default) | 340 | 163 | 94 |
| **80 (proposed)** | 117 | 57 | **28** |
| 100 | 48 | 22 | 8 |
| 150 | 12 | 5 | 2 |

Whole-body groups touching scope: 2 (both `data`); near-miss pairs touching scope: 8 (1 `logic`).

**Threshold: `--block 80`, logic only, scope-filtered.** At 60 the list (94) is longer than a pass can read.
At 100 it is short but loses a real four-copy helper whose blocks are 80-95 tokens (line bounds, below). At 80
the 28 pairs fit one reader's sitting and reduce to the six candidates below (several pairs are the same
copies seen from different sides); whole and near-miss thresholds stay at revue's defaults
(`--whole 40 --near-tokens 60 --near 0.7`).

Real candidates after reading both sides (NEW = a copy added in v0.2.14):

| # | Candidate | Copies | NEW | Proposed outcome |
| --- | --- | --- | --- | --- |
| D1 | Line bounds around a byte (`rposition('\n')` / `position('\n')`) | `line_undo.rs::bounds_at`, `term_normal.rs::normal_cursor`, `lsp_coordinator/completion.rs::snippet_line`, `lsp/sync.rs::ill_formed_lines` | 2 of 4 | fix in pass: `ruse_core::pos::line_start` / `line_end` already exist |
| D2 | Debug-only duration override from `RUSE_DEBUG_*_MS` | `disk_watch.rs::disk_idle`, `event_loop.rs::typeahead_paint` (a third shape in `completion.rs`, `RESOLVE_WAIT`) | 2 of 2 | fix in pass: one helper |
| D3 | View re-snap after a reload | `workspace/buffers.rs`: `reload_focused`, `reload_focused_undoable`, `reload_undoable` | 1 of 3 | fix in pass |
| D4 | CRC-32 table builder | `persist/rj01.rs::crc32c` (Castagnoli), `persist/rjs0.rs::crc32_update` (IEEE) | 0 | fix in pass: one `table(poly)` |
| D5 | Reload a buffer from disk (read, `saw`, `read_format`, `reload_undoable`, bump `reloads`/`load`) | `disk_watch.rs::autoread`, `emacs_files/revert.rs::revert_now` | 0 | judge: they differ in backup and journal handling; file if not trivially shared |
| D6 | Linewise-Visual macro line-run cursor placement | `nested.rs::nested_key`, `replay.rs::next_queued` | 0 | fix in pass |

Read and left as false positives: `OptionHost::get`/`put` match arms (`set_exec.rs`), the `ex_cmd/codec.rs`
`decode_*` shapes, the Ex argument parsers' prefixes (`parse_put` / `parse_sort` / `parse_substitute`),
`draw_separators`' two directions and the `EmacsProfile::new` keymap tables. The file-level scope also brings
in old copies inside touched files (D4-D6); the NEW column is what the milestone itself added.

### 2. Single responsibility and signatures (clippy measurement lints)

One run, `nice`, on a loaded machine (load average about 280): 1 min 28 s.

```sh
cargo clippy -p ruse-tui -p ruse-core --lib -- -A clippy::all -W clippy::too_many_lines \
  -W clippy::cognitive_complexity -W clippy::struct_excessive_bools \
  -W clippy::fn_params_excessive_bools -W clippy::too_many_arguments
```

| Lint (clippy default threshold) | Whole lib | In scope (28 of 129 files) |
| --- | --- | --- |
| `too_many_lines` (100 code lines) | 39 | 16 |
| `struct_excessive_bools` (more than 3) | 34 | 17 |
| `cognitive_complexity` (25) | 8 | 2 (`input/ex.rs:618` 33, `input/feed_cmdline.rs:321` 28) |
| `too_many_arguments` (7) | 0 reported | 0 reported; 8 `#[allow]` in 7 scope files, 1 added in v0.2.14 (`lsp/client.rs::did_open`) |
| `fn_params_excessive_bools` | 0 | 0 |

- **`too_many_arguments` is invisible to the lint run.** All 33 `#[allow(clippy::too_many_arguments)]` in the
  tree suppress it at the item, so `-W` reports nothing. The pass counts the `allow` attributes instead.
- Largest in scope: `input/emacs.rs:218` (171 code lines), `ui/render.rs:258` (123), `input/ex.rs:618` (119),
  `editor/substitute.rs:190` (118), `app/session/keys.rs:21` (115).
- `gov size_report` (150 lines, own counting) lists 5 functions and 6 files; in scope:
  `lsp_coordinator/doc_sync.rs::sync_doc_as` (159; clippy: 144), `lsp_coordinator.rs` (1,138 lines),
  `sync_poll.rs` (1,061), `term_grid.rs` (1,056), `ex_line.rs` (1,003), `document.rs` (1,317).
- Struct bools in scope include `Session` (two), `LspCoordinator`, `lsp::Client`, `EditorState` and
  `Workspace`: candidates for a flags type or an enum, judged per struct.

### 3. Test levels of the issues v0.2.14 closed with code

Levels: **U** unit (in-crate), **H** headless integration (`apps/tui/tests/*.rs`, not `pty_`), **P** PTY end
to end (`pty_*.rs`), **O** parity oracle fixture, **Q** property test (proptest), **R** runs in the
release-profile suite (`rust-release`). Read from each squash commit's added `#[test]`s and fixtures.

| Issue (PR) | Behaviour | U | H | P | O | Q | R | Tests added |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| #2176 (#2281) | `"/` set on a failed search | | ✓ | | | | ✓ | 1 (11 cases) |
| #2157 group (#2299) | `:s`, `'.`, E870/E212, `zz` | ✓ | ✓ | ✓ | ✓ | | ✓ | 9 |
| #2187, #783, #948 (#2324) | `:e!` undoable, wiped docs closed, goto is a jump | ✓ | ✓ | | ✓ | ✓ | ✓ | 24 |
| #1020 (#2316) | incremental didChange | ✓ | | | | ✓ | ✓ | 29 |
| #2237 (#2319) | ready input cuts the ingest | ✓ | | | | | ✓ | 6 |
| #773, #774, #785 (#2327) | LSP failure reports, same-spot inserts, snippets | ✓ | | | | ✓ | ✓ | 27 |
| #942 (#2342) | anchor namespaces | ✓ | ✓ | | | ✓ | ✓ | 4 + properties |
| #963 (#2348) | LSP supervision | ✓ | | ✓ | | | ✓ | 24 |
| #2184 (#2349) | hold the paint while typed keys wait | ✓ | | ✓ | | | **PTY ignored** | 7 |
| #2205 (#2351) | a PTY slice ends on the cells it writes | ✓ | | | | | ✓ | 5 + bench |
| #949 (#2352) | inputs, changes and frames linked by a Cause | ✓ | ✓ | ✓ | | ✓ | ✓ | 18 |
| #1017 (#2364) | snippet tabstops | ✓ | | ✓ | | ✓ | ✓ | 16 |
| #1021 (#2369) | cancel superseded and wiped requests | ✓ | | | | | ✓ | 2 |
| #1019 (#2384) | rename prompt, reference lines | ✓ | ✓ | ✓ | | | ✓ | 9 |
| #2329 (#2385) | dependency sources on the running server | ✓ | | | | | ✓ | 17 |
| #1018 (#2390) | completion docs panel, resolve wait | ✓ | | ✓ | | | **PTY partly ignored** | 10 |

Gaps seen by reading:

- **G1. Release-profile end to end is skipped for #2184 and #1018.** The PTY tests in `pty_sched.rs` (3) and
  `pty_lsp_completion.rs` (2) depend on `RUSE_DEBUG_TYPEAHEAD_PAINT_MS` / `RUSE_DEBUG_RESOLVE_WAIT_MS` and are
  `#[cfg_attr(not(debug_assertions), ignore)]`. The release constant (`TYPEAHEAD_PAINT = sched::BUDGET`) is
  covered only by unit tests.
- **G2. #2176 has no oracle fixture.** The 11 expectations in `session_intercepts.rs` are hand-written. A
  failing pattern in `:s/zzz/x/` and `:g/zzz/` is not among them.
- **G3. Unit-only LSP behaviours.** #1021 (2 tests), #2329, #2253 (3 tests) and #2205 have no headless or PTY
  test. #1021 has no case with a request in flight when its server restarts (#963).
- **G4. The duplicates in §1 have uneven tests.** `crc32_update` (RJS0) and `crc32c` (RJ01) are each tested
  through their format only; merging them (D4) needs a known-answer test per polynomial first.

### 4. Mutation testing cost (estimated, not run)

`cargo mutants --list --in-diff` on the v0.2.14 non-test diff: **6,248 mutants**, of which 3,708 are in the
generated `input/ex_table.rs` (regenerated by the nvim repin). Without generated files: **2,540** (app 1,041,
lsp 794, ui 121, core editor 90). Cost references:

- ruse #921: a stratified sample of 564 mutants took 29 min at `-j 6` locally (about 3 s wall per mutant);
- revue `scripts/mutants.sh`: 25 mutants per shard ran 25-31 min per CI runner (about 1.1 runner-minutes
  per mutant), so revue raised a shard to 40 and capped a PR at 4 shards.

The whole milestone diff is therefore about 2 h at `-j 6` on an idle machine, or about 45 runner-hours at
revue's CI rate. A pass cannot afford that at the end of a milestone; per-PR runs on changed lines (as revue
does), or a pass-time sample capped at about 300 mutants on the closed issues' core files, can.

## Decision criteria (fixed before the options)

1. Findings must turn into fixes or filed issues, not only observations.
2. Bounded cost: a pass never takes over a milestone, and never blocks feature PRs.
3. No new merge gate without its own decision (D-076's lesson: a near-floor ceiling blocks unrelated PRs).
4. Reuse existing tools (revue's, clippy, `gov size_report`) before writing new ones; any new crate follows
   D-034.
5. The result is reproducible: the commands and thresholds are written down, and the report records them.

## Options

| Option | What happens | Against the criteria |
| --- | --- | --- |
| A. Status quo | Review axes observe; follow-ups filed. | Fails 1: small findings wait milestones. |
| B. Continuous CI gates (dupfind, clippy lints, mutation, coverage on every PR) | Each PR fails on a new duplicate or lint. | Fails 2 and 3: thresholds near the floor block unrelated PRs, the D-076 failure; mutation per PR costs runner-hours. |
| C. Per-milestone hygiene pass, report-only + ratchet (proposed) | One bounded pass before the review report fixes the small findings and files the rest. | Meets 1-5. Duplicates can live until the milestone ends. |
| D. As C, with text-based duplicate detection (jscpd) | No Rust tool to vendor. | Fails the measurement: renamed copies are the common case here (D2 differs only in names). |
| E. As C, with similarity-rs (tree-sitter, tree edit distance) | An external binary instead of a vendored crate. | Untried on revue or ruse (revue #1833 left the comparison open); dupfind already found real candidates on both. Kept as a re-evaluation option. |

## Recommendation

**C**, with dupfind vendored. The pilot shows a pass finds real, cheap fixes (D1-D4, D6: five small
refactors, three of them removing copies v0.2.14 added) and real test-level gaps (G1-G4) that the review report would
only have observed.

## Reference-level explanation

### R1. When

After the milestone's last feature or fix PR merges and before its review report is written. The pass's own
PRs merge into the same milestone. The review report is written on the commit after them and reports the
pass (R5).

### R2. Scope

- **Files:** the non-test `.rs` files under `crates/*/src` and `apps/*/src` that the milestone's merged PRs
  changed and that still exist. Test files (`tests.rs`, `*_tests.rs`, `tests/`) and generated files
  (`@generated` header: `ex_table.rs`, `case_tables.rs`) are out.
- **Issues:** the milestone's issues closed by a PR with code (not docs-only, RFC-only or CI-only).
- Tools run on the whole source tree and are filtered to candidates with at least one side in scope, so a
  copy of out-of-scope code is still found.

### R3. Order

1. **Tests** (the test-level table and corner cases; mutation sample, R7). First, because the later steps
   change code: a refactor without a test for the behaviour it moves is not safe.
2. **Duplication** (`dupfind`).
3. **Single responsibility** (clippy `too_many_lines`, `cognitive_complexity`, `struct_excessive_bools`;
   `gov size_report`).
4. **Signatures** (the `too_many_arguments` allow count, `fn_params_excessive_bools`, bool parameters and
   positional tuples found by reading).

### R4. Budget

- About 20% of a milestone's PRs or agent time, whichever is the measure in use.
- At most **one** of the three fix-agent slots; the other two keep working on the next milestone's issues.
- A finding whose fix does not fit in one small PR (about 300 changed lines, one concern) is filed, not
  fixed. Splits of files or types are always filed (D-076: SRP splits start as refactor issues).
- When the budget is spent, everything left is filed. A pass never delays the milestone's release beyond the
  review report.

### R5. Outputs

- **Fixed in the pass:** test additions (corner cases, missing levels), small duplicate merges, small
  signature changes. Commit types `test`, `refactor`; one concern per PR.
- **Filed:** refactor issues for splits and large merges, `test` issues for missing levels that need
  infrastructure. They go to the **next** milestone (the follow-up rule).
- **Review report:** a new **Hygiene** section with:
  - the scope (PR count, file count, line count) and the exact commands and thresholds;
  - per step: candidates found / fixed / filed / judged false positive, with a NEW column for copies the
    milestone added;
  - the test-level table (U, H, P, O, Q, R per closed issue) and the gaps;
  - the mutation sample's kill rate when one ran.
  The RA-STRUCT and test-organisation axes cite this section as their evidence instead of a separate
  measurement.

### R6. Tool adoption

- **Vendor revue's `dupfind` as `tools/dupfind/`** (first implementation slice): a standalone crate with its
  own `[workspace]` and lock file, excluded from the root workspace like `fuzz/`. Changes from revue's copy:
  the crate name, the doc header (#2400), skipping `@generated` files, and a `--paths FILE` filter that keeps
  candidates touching listed files.
- **D-034:** one `spec/dependencies.yaml` entry, `DEP-DUPFIND`, `usage: tooling`, `tier: 0`,
  `allowed_layers: [any-dev]`, covering `syn` (full, visit), `proc-macro2` (span-locations), `quote` and
  `walkdir`, as `DEP-LIBFUZZER` covers `fuzz/`. Never linked into `ruse` or `ruse-core`; exit strategy:
  delete `tools/dupfind/`.
- **Driver:** a script outside `tools/ruse.py` and outside `tools/rusekit/gov/` (every `gov` checker runs
  in `gov check` and `verify`, which a pass-time tool must not slow). It computes the scope from the milestone
  (R2), runs dupfind and the clippy lints, counts the allow attributes and prints the Hygiene section's tables.
  A thin `ruse.py` subcommand can follow later; `tools/ruse.py` is a merge-gate path.
- `cargo-mutants` and `cargo-llvm-cov` run as external tools (not vendored), pinned by version in the
  driver's help text, like the oracle binaries.

### R7. Mutation testing (#921) and coverage (#924)

- **#921** keeps its plan (scheduled, report-only, `--test-workspace=true`). The pass reuses it: a sample of
  at most about 300 mutants on the changed lines of the closed issues' files, the survivors read as candidate
  missing tests in step 1. A full milestone diff (2,540 mutants in the pilot) is not a pass-time job.
- **#924** adds a report-only coverage run; the pass reads its per-file figures for the scope as one more
  input to the test-level table. Coverage never gates.
- Both stay in v0.2.16; the pass works without them until they land (step 1 is then table + reading).

### R8. Report-only versus enforced

- Everything in the pass is **report-only**.
- After two passes, a count that has fallen may be held by `gov ratchet` (it can fall, not rise), as
  `review_machine_unwired` is. Candidates: the `too_many_arguments` allow count (33), in-scope logic
  duplicate pairs at `--block 80`. Each needs the ceiling not to be near its floor (D-076).
- A new hard gate (CI failure on a duplicate, a lint, a kill rate or a coverage figure) needs its own `D-*`.

## Reference Invariants

Mints no `INV-*`. The pass changes no runtime behaviour; refactors in it keep every invariant in
[reference-invariants.md](../../invariants/reference-invariants.md) and the architecture boundaries in
AGENTS.md (input → `Command` → editor; mutation only through transactions).

## Failure modes & Recovery

- **The pass eats the milestone.** The budget (R4) and file-don't-fix rule bound it; an overrun is visible in
  the Hygiene section's counts.
- **A refactor in the pass changes behaviour.** Step 1 runs first; each refactor PR goes through the normal
  verify, parity and release-profile CI.
- **Noise.** A threshold that yields more candidates than a reader can judge is reported with its count and
  raised in the next pass, with the reason recorded.

## Security impact

None at runtime. `dupfind` parses ruse's own sources; its four crates are tooling only and reach no shipped
binary. They are covered by the existing supply-chain checks when Renovate or `cargo-deny` read the tool's
lock file (implementation slice decides whether `deny.toml` covers it).

## Performance impact

None at runtime. Pass cost: dupfind on the whole tree runs in seconds; the clippy lint run took 1 min 28 s
on a loaded machine; a 300-mutant sample is about 15 min at `-j 6` (#921's rate).

## Compatibility & Migration

None. The review report gains a section; earlier reports are not edited (they are point-in-time).

## Observability

The Hygiene section of each review report is the record. Its counts give the trend across milestones.

## Side effects

- The review report is written a little later in the milestone (after the pass's PRs).
- One fix-agent slot works on old code for part of the milestone instead of new issues.
- A vendored crate under `tools/` that `cargo fmt --all` and the workspace clippy do not reach (it is outside
  the workspace); the vendoring slice adds its own fmt/clippy step to `verify` or documents its absence.
- Old duplicates in touched files are surfaced together with new ones; the NEW column separates them.

## Rollback

Delete the Hygiene section from the development model and the review-axes cadence, delete `tools/dupfind/`
and `DEP-DUPFIND`, and mark D-089 superseded. Fixes made by past passes stay; they are ordinary refactors.

## Alternatives

Options A, B, D and E above.

## Rejected approaches

- **Continuous gates (B):** rejected for the reasons D-076 recorded for size; a gate is a separate decision.
- **Text-based duplicate detection (D):** misses renamed copies, the common case in the pilot.
- **Running the full milestone mutation diff in the pass:** 2,540 mutants is hours locally and tens of
  runner-hours in CI.

## Trade-offs

A per-milestone pass leaves a duplicate or a missing test in place until the milestone ends, in exchange for
never blocking a feature PR and for judging candidates by reading instead of by threshold.

## Re-evaluation conditions

- Two consecutive passes find nothing to fix: lengthen the cadence (every other milestone).
- Passes regularly exceed the budget: tighten the scope (changed hunks instead of changed files).
- similarity-rs or another tool finds clearly more real candidates on the same scope: replace dupfind.
- A ratcheted count stays flat for three milestones: consider whether it is worth a gate (own decision).

## Slices

1. **Vendor dupfind** (#2400's remaining done-when): `tools/dupfind/`, root `exclude`, `DEP-DUPFIND`, the
   `--paths` filter and `@generated` skip, a fmt/clippy step for it.
2. **The driver script** (R6): scope from a milestone name, the tables of R5.
3. **The first real pass** on v0.2.15, with the fixes D1-D4 and D6 and the gaps G1-G3 from this pilot filed
   into v0.2.15 or v0.2.16 by the follow-up rule.
4. #921 and #924 as planned (v0.2.16); the pass picks them up when they land (R7).

## Open questions

- **Q1.** Budget unit: 20% of a milestone's PRs, or of agent time? (Recommendation: PRs; it is countable.)
- **Q2.** Scope by changed files (as piloted) or by changed hunks? Files surface old copies in touched files
  (D4-D6); hunks would miss a new copy of old code. (Recommendation: files, with the NEW column.)
- **Q3.** Should the pilot's fixes (D1-D4, D6) and gaps (G1-G3) be filed now into v0.2.15, or wait for the
  first real pass? (Recommendation: file now; the pilot found them.)
- **Q4.** The `struct_excessive_bools` count (34) is high; should the pass judge every in-scope struct, or
  only new ones? (Recommendation: only structs the milestone added or grew.)

## D-record draft

See D-089 in `spec/DECISIONS.md` (open).
