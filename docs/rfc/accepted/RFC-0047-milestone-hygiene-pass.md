---
doc: rfc
project: ruse
title: "RFC-0047: Code hygiene in two layers: clean as you code per PR, and an end-of-milestone audit"
summary: >
  Milestone reviews report duplication, test organisation and size only as observations; nothing measures
  duplicate logic or which test levels a behaviour has. This RFC sets code hygiene in two report-only layers.
  Layer A, per PR: clean as you code (new and changed code held to a Fowler smell checklist, litter-pickup only
  in touched functions and in separate refactor commits, preparatory refactoring first in the milestone that
  needs it). Layer B, end of milestone: an audit, not a cleanup phase, that measures (tests, duplicate logic by
  syntax tree with revue's vendored `dupfind`, single responsibility, signatures, patterns), triages and files;
  it judges new code strictly and old code only as a Tornhill hotspot, and fixes only small, tested,
  behaviour-preserving items. No gate and no ratchet bucket. A pilot over v0.2.14 is the evidence. Records D-089.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../operations/development-model.md
  - ../../operations/review-axes.md
  - ../../contributing/size-guidance.md
  - ../accepted/RFC-0036-size-as-guidance.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/dependencies.yaml
  - ../../reviews/2026-12-11-v0.2.13.md
---

# RFC-0047: Code hygiene in two layers: clean as you code per PR, and an end-of-milestone audit

- **Status:** accepted 2026-12-13 by the maintainer (revision 3: two layers, after independent review rounds
  1-3 and the maintainer's rework); Q1 decided as recommended (three milestones, top 5)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-089](../../../spec/DECISIONS.md) (decided)
- **Issues:** #2400 (v0.2.15). Folds in #921 (mutation testing, report-only) and #924 (coverage, report-only),
  both v0.2.16. Builds on D-076 (size is guidance, RFC-0036) and D-034 (dependency policy).

## Summary

Code hygiene in ruse works in **two layers**, both report-only:

- **Layer A, per PR (continuous): clean as you code.** A PR's new and changed code is held to the
  [Smell catalog](#smell-catalog), as a review axis (report-only, judged by the reviewer). Litter-pickup is
  allowed only inside functions the PR already changes, in a separate `refactor` commit (two hats).
  Preparatory refactoring of an area goes first in the milestone that will work there (example: #2411, the
  `lsp_coordinator.rs` split, scheduled at the start of v0.2.15).
- **Layer B, end of milestone: a hygiene audit, not a cleanup phase.** Between the milestone's last feature PR
  and its review report: measure, triage, file. In order: tests (a test-level table per closed issue) →
  duplicate logic (`dupfind`) → single responsibility (clippy measurement lints, size, Tornhill hotspots) →
  signatures → patterns (a smell that a design pattern would answer, or a pattern to remove; filed only). The audit judges the milestone's new and changed code strictly, and old code only where it is a
  hotspot. Only small, behaviour-preserving, already-tested fixes (about 300 lines, one concern) are made in
  the audit, at most one PR per step; everything else is filed. The review report gets a **Hygiene** section.

**Nothing here is a gate.** The audit adds no `gov ratchet` bucket: a bucket fails `gov check`, `verify` and
CI when its count rises, so it is a gate, the kind D-076 removed for size. Adding one, or any other gate, needs
its own `D-*`.

## Motivation / Problem

- **The review axes observe, they do not act.** The v0.2.13 report assessed RA-STRUCT (size, duplication)
  and test organisation; their follow-ups were filed forward with no rule for which ones matter.
- **Duplicate logic is not measured.** No ruse tool finds it. Text matching (jscpd-style) misses copies with
  renamed variables, which is how the copies the pilot found look (`disk_idle` / `typeahead_paint` differ
  only in names).
- **Test levels are invisible.** ruse has six levels (unit, headless integration, PTY end to end, parity
  oracle, property, release profile). Which ones a behaviour has is answered today only by reading the PR.
  The pilot found two v0.2.14 behaviours whose end-to-end tests are `#[ignore]`d in the release-profile run
  and one parity fix with no oracle fixture.
- **No shared vocabulary for "does several jobs".** Reviews name problems ad hoc. Fowler's smell catalog
  gives each one a name, a detection hint and the refactorings that answer it.
- **A scheduled cleanup phase would be the wrong answer.** The first draft of this RFC proposed one (a fixed
  share of each milestone). Its open questions (how big a budget; files or hunks; which structs) were symptoms
  of that framing, answered below by the two layers and the hotspot rule.
- **The tools exist next door.** The sibling project revue runs "tests PR, then duplicates + SRP PR" per unit
  (#1833 there; e.g. `9b6c59a7` then `602a8295`), with `tools/dupfind` (405 lines, syn) and
  `scripts/mutants.sh` (cargo-mutants on changed lines, report-only).

### Prior art

- Martin Fowler, *Refactoring: Improving the Design of Existing Code*, 2nd ed. (2018): the smells (ch. 3),
  self-testing code as the prerequisite for refactoring, the "two hats", and the refactoring catalog
  (refactoring.com/catalog).
- Martin Fowler, "Workflows of Refactoring" (2014): preparatory, comprehension and litter-pickup refactoring
  happen inside feature work; planned refactoring is a sign the others were not done enough.
- Michael Feathers, *Working Effectively with Legacy Code* (2004): characterization tests before changing
  code that lacks them.
- Sandi Metz, "The Wrong Abstraction" (2016): duplication is far cheaper than the wrong abstraction.
- Don Roberts's Rule of Three, as quoted in Fowler, *Refactoring* (ch. 2): refactor at the third occurrence.
- Andrew Hunt and David Thomas, *The Pragmatic Programmer*, 20th anniversary ed. (2019): DRY is about
  knowledge, not about text.
- Gamma, Helm, Johnson and Vlissides, *Design Patterns* (1994): the pattern names.
- Joshua Kerievsky, *Refactoring to Patterns* (2004): a pattern is introduced only when a smell motivates it;
  refactoring goes to, towards or away from a pattern.
- rust-unofficial, *Rust Design Patterns* (online book): Rust idioms, patterns and anti-patterns.
- Adam Tornhill, *Your Code as a Crime Scene* (2015): hotspots (change frequency × size) and change coupling
  from version-control history.
- SonarQube, "Clean as You Code": quality is judged on new code; old code is not a backlog to clear.
- revue #1833 and its `tools/dupfind`, `scripts/mutants.sh`: the per-unit tests-then-refactor rhythm.
- Related work in ruse: #2401, a dictionary of word families for naming; Mysterious Name is left to it.

## Guide-level explanation

**For a contributor (layer A).** Write the PR. Before review, read its new and changed code against the
smell catalog. A smell in code you wrote is fixed in the PR. A smell you notice inside a function you already
change may be cleaned up, in its own `refactor` commit, never mixed with the behaviour change. Anything
bigger becomes an issue. Nothing fails if you skip it; the reviewer notes it.

**For a maintainer closing a milestone (layer B).**

1. Merge the milestone's last feature or fix PR.
2. Run the scope recipe ([R2 recipe](#r2-recipe)): the milestone's new and changed code, plus the hotspots.
3. Run the five steps. Each gives a short list of candidates.
4. Triage each candidate: fix now (small, behaviour-preserving, already tested), file, or accept (with the
   reason, e.g. short incidental likeness rather than duplicated knowledge).
5. At most one fix PR per step (none for patterns); the rest is filed. Record recurring ruse idioms for
   the patterns catalog.
6. Write the review report; its Hygiene section records the scope, the commands, the counts, the triage and
   the test-level table.

## Evidence: the v0.2.14 pilot

Measured 2026-12-13 on `927f8822` (`main`; v0.2.14 has one open issue, #1015). Read-only: no code changed.

### Scope recipe (pilot only)

This is the recipe the pilot ran: every file a PR touched, one milestone of history. It is the scope R2
replaces (§7); the audit's own recipe is [R2's](#r2-recipe).

```sh
# 1. The milestone's merged PRs and their files (gh caps files per PR at 100; the largest here had 49).
gh pr list --state merged --search "milestone:v0.2.14" -L 200 \
  --json number,title,files,closingIssuesReferences > prs.json
# 2. Scope: non-test, non-generated .rs files under crates/core/src and apps/tui/src that still exist.
python3 - <<'EOF'
import json, os
paths = {f['path'] for p in json.load(open('prs.json')) for f in p['files']}
def keep(q):
    b = os.path.basename(q)
    return (q.endswith('.rs') and q.startswith(('apps/tui/src/', 'crates/core/src/'))
            and b != 'tests.rs' and not b.endswith('_tests.rs') and '/tests/' not in q
            and os.path.exists(q) and '@generated' not in open(q).read(600))
open('scope.txt', 'w').write('\n'.join(sorted(q for q in paths if keep(q))))
EOF
# 3. Duplicates on the whole tree, then keep candidates with one side in scope and a `logic` tag.
dupfind crates/core/src apps/tui/src --block 80 > dup.txt
#    filter: a WHOLE group, NEAR pair or BLOCK pair is kept when any of its paths is in scope.txt and its
#    line starts with "[logic]" (the vendored tool gets this as --paths, R6).
#    Then test helpers (#2803): `#[test]`/`#[proptest]` cases and macro bodies left out, default --block 80.
#    A whole-tree report, unscoped: #2803's baseline and its trend per milestone, not a scope finding.
dupfind --tests apps/tui/tests crates apps/tui/src > dup-tests.txt
# 4. Measurement lints (library code only; #[cfg(test)] is not compiled with --lib).
nice cargo clippy -p ruse-tui -p ruse-core --lib --message-format=short -- -A clippy::all \
  -W clippy::too_many_lines -W clippy::cognitive_complexity -W clippy::struct_excessive_bools \
  -W clippy::fn_params_excessive_bools -W clippy::too_many_arguments
# 5. History: per commit since the previous review report, the files it changed (keep those in scope.txt);
#    count commits per file (hotspots, with size_scan's non-test lines) and per file pair (change coupling).
git log --name-only --format=@@%s 09f46ed3..927f8822
```

**Scope.** 46 merged PRs in milestone v0.2.14, 65 closed issues. **126 files, 69,991 lines** (in-file
`#[cfg(test)]` modules included in the line count). Three generated files the PRs touched are excluded:
`input/ex_table.rs`, `case_tables.rs`, `char_class_table.rs` (the nvim repin regenerated them); excluding them
changed no duplicate or lint count below. The range since the v0.2.13 report (`09f46ed3..927f8822`) is 49
commits, 282 files, +34,675 / −4,082.

### 1. Duplicate logic (`dupfind`)

`dupfind crates/core/src apps/tui/src` (4,758 functions), filtered to the scope and to `logic` bodies:

| `--block` | Block pairs (all) | Touching scope | Logic, touching scope |
| --- | --- | --- | --- |
| 60 (revue's default) | 340 | 163 | 94 |
| **80 (proposed)** | 117 | 57 | **28** |
| 100 | 48 | 22 | 8 |
| 150 | 12 | 5 | 2 |

Whole-body groups touching scope: 2 (both `data`); near-miss pairs touching scope: 8 (1 `logic`, the CRC pair
of D4).

**Threshold: `--block 80`, logic only, scope-filtered.** At 60 the list (94) is longer than an audit can read.
At 100 it is short but loses a real four-copy helper whose blocks are 80-95 tokens (D1). At 80 the 28 pairs
fit one reader's sitting. Whole and near-miss thresholds stay at revue's defaults
(`--whole 40 --near-tokens 60 --near 0.7`).

**All 28 block pairs, classified** (NEW = a copy added in v0.2.14). 14 pairs are 9 candidates; 14 are false
positives.

| # | Candidate | Pairs | Copies | NEW | Outcome |
| --- | --- | --- | --- | --- | --- |
| D1 | Line bounds around a byte (`rposition('\n')` / `position('\n')`) | 6 | `line_undo.rs::bounds_at`, `term_normal.rs::normal_cursor`, `lsp_coordinator/completion.rs::snippet_line`, `lsp/sync.rs::ill_formed_lines` | 2 of 4 | fix: `ruse_core::pos::line_start` / `line_end` already exist |
| D2 | Debug-only duration override from `RUSE_DEBUG_*_MS` | 1 | `disk_watch.rs::disk_idle`, `event_loop.rs::typeahead_paint` (a third shape in `completion.rs`, `RESOLVE_WAIT`) | 2 of 2 | fix: one helper |
| D3 | View re-snap after a reload | 1 | `workspace/buffers.rs`: `reload_focused`, `reload_focused_undoable`, `reload_undoable` | 1 of 3 | fix |
| D4 | CRC-32 table builder | 1 | `persist/rj01.rs::crc32c` (Castagnoli), `persist/rjs0.rs::crc32_update` (IEEE) | 0 | fix, after G4's tests |
| D5 | Reload a buffer from disk (read, `saw`, `read_format`, `reload_undoable`, bump `reloads`/`load`) | 1 | `disk_watch.rs::autoread`, `emacs_files/revert.rs::revert_now` | 0 | judge: they differ in backup and journal handling; file if not trivially shared |
| D6 | Linewise-Visual macro line-run cursor placement | 1 | `nested.rs::nested_key`, `replay.rs::next_queued` | 0 | fix |
| D7 | cindent setup (split lines, parse `'cinoptions'`, build the env) | 1 | `editor/view.rs`: `View::c_indent`, `View::c_key_reindents` | 0 | fix (three lines; low value) |
| D8 | Line index of a pane's document (focused, cached, or built) | 1 | `frame_gather.rs`: `hlsearch_spans`, `refresh_doc_highlights` | 0 | fix |
| D9 | Pattern options from `:s`/`:g` flags (`i`/`I` over `'ignorecase'`/`'smartcase'`) | 1 | `line_cmds/global.rs::global_substitute`, `substitute.rs::substitute_preview` | 0 | fix: one function, so the two cannot disagree |

| False positive | Pairs | Why |
| --- | --- | --- |
| `OptionHost::get` / `put` arms (`set_exec.rs`) | 3 | one match arm per option group |
| `ex_cmd/codec.rs` `decode_line_edit` / `decode_text_replace` | 2 | parallel codec shapes over different fields |
| `ex_cmd/codec.rs` `option_name` | 1 | a name table |
| `encode_insert`, `encode_mark` (`line_form/encode.rs`) vs `cmdline.rs::literal_text` | 2 | arms mapping variants to string literals |
| `parse_put` / `parse_sort` / `parse_substitute` | 3 | the Ex argument parsers' shared prefix |
| `listings.rs` `ex_marks` / `ex_registers` | 1 | the same picker-opening shape over different snapshots |
| `chrome.rs::draw_separators` | 1 | the two directions |
| `EmacsProfile::new` | 1 | keymap tables |

Pilot tally for the Hygiene section: 28 block pairs + 1 near pair → 9 candidates (8 fix, 1 judge), 14 false
positive pairs; the near pair is D4. The file-level scope also brings in old copies inside touched files
(D4-D9); the NEW column is what the milestone added.

### 2. Single responsibility and signatures (clippy measurement lints)

One run, `nice`, on a loaded machine (load average about 280): 1 min 28 s.

| Lint (clippy default threshold) | Whole lib | In scope (28 of 126 files) |
| --- | --- | --- |
| `too_many_lines` (100 code lines) | 39 | 16 |
| `struct_excessive_bools` (more than 3) | 34 | 17 |
| `cognitive_complexity` (25) | 8 | 2 (`input/ex.rs:618` 33, `input/feed_cmdline.rs:321` 28) |
| `too_many_arguments` (7) | 0 reported | 0 reported; 8 `#[allow]` in 7 scope files, 1 added in v0.2.14 (`lsp/client.rs::did_open`) |
| `fn_params_excessive_bools` | 0 | 0 |

- **`too_many_arguments` is invisible to the lint run.** All 33 `#[allow(clippy::too_many_arguments)]` in the
  tree suppress it at the item, so `-W` reports nothing. The audit counts the `allow` attributes instead.
- Largest in scope: `input/emacs.rs:218` (171 code lines), `ui/render.rs:258` (123), `input/ex.rs:618` (119),
  `editor/substitute.rs:190` (118), `app/session/keys.rs:21` (115).
- `gov size_report` (150 lines, own counting) lists 5 functions and 6 files; in scope:
  `lsp_coordinator/doc_sync.rs::sync_doc_as` (159; clippy: 144), `lsp_coordinator.rs` (1,138 lines),
  `sync_poll.rs` (1,061), `term_grid.rs` (1,056), `ex_line.rs` (1,003), `document.rs` (1,317).
- Struct bools in scope include `Session` (two), `LspCoordinator`, `lsp::Client`, `EditorState` and
  `Workspace`: candidates for a flags type or an enum, judged per struct.

### 3. Change history: hotspots and change coupling (Tornhill)

From `git log --name-only --format=@@%s 09f46ed3..927f8822` (49 commits), restricted to scope files: a
file's count is the commits that list it, a pair's the commits that list both (every commit counted, however
many files it touches). Size is non-test lines from `tools/rusekit/arch/size_scan.py`. Seconds to compute.

| Hotspot (commits × non-test lines) | Commits | Lines |
| --- | --- | --- |
| `app/lsp_coordinator.rs` | 17 | 1,138 |
| `app/lsp_coordinator/sync_poll.rs` | 13 | 1,061 |
| `lsp/client.rs` | 11 | 923 |
| `app/session/frame.rs` | 10 | 865 |
| `log.rs` | 10 | 606 |

| Change coupling (commits touching both) | Together | Of (each) |
| --- | --- | --- |
| `lsp_coordinator.rs` ↔ `lsp_coordinator/sync_poll.rs` | 13 | 17 / 13 |
| `lsp_coordinator.rs` ↔ `lsp/client.rs` | 10 | 17 / 11 |
| `sync_poll.rs` ↔ `lsp/client.rs` | 10 | 13 / 11 |
| `lsp_coordinator.rs` ↔ `lsp_coordinator/completion.rs` | 8 | 17 / 8 |
| `lsp_coordinator.rs` ↔ `log.rs` | 8 | 17 / 10 |
| `sync_poll.rs` ↔ `log.rs` | 8 | 13 / 10 |

- **Divergent Change signal:** `lsp_coordinator.rs` changed for 17 of the range's commits, for unrelated
  issues (supervision, cancellation, diagnostics, workspace folders, rename, completion). It is also over
  1,000 lines, on the size report and holds a `struct_excessive_bools` struct: the strongest split candidate
  of the milestone (a refactor issue, not an audit fix).
- **Shotgun Surgery signal:** the PRs touching most scope files were #2348 (30 files), #2324 (24), #2330 (19),
  #2299 (18) and #2384 (15). Large features touch many files legitimately; the signal is a small fix that
  touches many. None of the five is a small fix, so nothing is filed from it here.
- `log.rs` co-changes with the LSP files because new LSP events add log codes: expected coupling, not a smell.

### 4. Test levels of the issues v0.2.14 closed with code

Levels: **U** unit (in-crate), **H** headless integration (`*/tests/*.rs`, not `pty_`), **P** PTY end to end
(`pty_*.rs`), **O** parity oracle fixture, **Q** property test (proptest), **R** runs in the release-profile
suite (`rust-release`). Read from each squash commit's added `#[test]`s and fixtures. Every PR of the
milestone that changed library code is listed (27); docs, RFC, CI and bench-only PRs are not.

| Issue (PR) | Behaviour | U | H | P | O | Q | R | Tests added |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| #2176 (#2281) | `"/` set on a failed search | | ✓ | | | | ✓ | 1 (11 cases) |
| #2157 group (#2299) | `:s`, `'.`, E870/E212, `zz` | ✓ | ✓ | ✓ | ✓ | | ✓ | 9 |
| #2213, #2248 (#2300) | retire a stopped server's lanes, tasks, requests | ✓ | | | | | ✓ | 4 |
| #2156 (#2306) | `:s///n` sets `'[` `']` | ✓ | | | ✓ | | ✓ | 1 |
| #2010, #2305 (#2310) | executeCommand deadline | ✓ | | | | | ✓ | 3 |
| #1020 (#2316) | incremental didChange | ✓ | | | | ✓ | ✓ | 29 |
| #2237 (#2319) | ready input cuts the ingest | ✓ | | | | | ✓ | 6 |
| #2005, #2249, #2256 (#2321) | command edits judged per file; `:untrust` stops servers | ✓ | | | | | ✓ | 8 |
| #2187, #783, #948 (#2324) | `:e!` undoable, wiped docs closed, goto is a jump | ✓ | ✓ | | ✓ | ✓ | ✓ | 24 |
| #773, #774, #785 (#2327) | LSP failure reports, same-spot inserts, snippets | ✓ | | | | ✓ | ✓ | 27 |
| #778, #1014, #2328 (#2330) | diagnostics kept and anchored, honest capabilities | ✓ | | | | | ✓ | 10 |
| #2313 (#2334) | workspace folders, crate roots | ✓ | | | | | ✓ | 39 |
| #1998, #2165, #2177 (#2341) | completion closes past its start; parity setup | ✓ | ✓ | | ✓ | | partly (1 test returns early in release) | 3 |
| #942 (#2342) | anchor namespaces | ✓ | ✓ | | | ✓ | ✓ | 4 + properties |
| #2270 (#2343) | snapshot a hidden terminal only when shown | ✓ | | | | | ✓ | 5 + bench |
| #963 (#2348) | LSP supervision | ✓ | | ✓ | | | ✓ | 24 |
| #2184 (#2349) | hold the paint while typed keys wait | ✓ | | ✓ | | | **PTY ignored** | 7 |
| #2205 (#2351) | a PTY slice ends on the cells it writes | ✓ | | | | | ✓ | 5 + bench |
| #949 (#2352) | inputs, changes and frames linked by a Cause | ✓ | ✓ | ✓ | | ✓ | ✓ | 18 |
| #2252 (#2356) | LSP replies moved, not cloned | ✓ | | | | | ✓ | 1 + bench |
| #2253 (#2360) | diagnostics stored while edits outpace the remap | ✓ | | | | | ✓ | 3 + bench |
| #1017 (#2364) | snippet tabstops | ✓ | | ✓ | | ✓ | ✓ | 16 |
| #1021 (#2369) | cancel superseded and wiped requests | ✓ | | | | | ✓ | 2 |
| #2221 (#2370) | LSP pumps on their lane's Pump | ✓ | | | | | ✓ | 1 (note 1) |
| #1019 (#2384) | rename prompt, reference lines | ✓ | ✓ | ✓ | | | ✓ | 9 |
| #2329 (#2385) | dependency sources on the running server | ✓ | | | | | ✓ | 17 |
| #1018 (#2390) | completion docs panel, resolve wait | ✓ | | ✓ | | | **PTY partly ignored** | 10 |

Note 1: #2370 also edits the headless `no_unregistered_threads.rs`, but only removes allowlist entries; no
headless test exercises the pumps, so H is not ticked.

Gaps seen by reading:

- **G1. Release-profile end to end is skipped for #2184 and #1018.** The PTY tests in `pty_sched.rs` (3) and
  `pty_lsp_completion.rs` (2) depend on `RUSE_DEBUG_TYPEAHEAD_PAINT_MS` / `RUSE_DEBUG_RESOLVE_WAIT_MS` and are
  `#[cfg_attr(not(debug_assertions), ignore)]`. The release constant (`TYPEAHEAD_PAINT = sched::BUDGET`) is
  covered only by unit tests. #2341's `search_keys_near_the_end_read_no_whole_buffer` returns early in release.
- **G2. #2176 has no oracle fixture.** The 11 expectations in `session_intercepts.rs` are hand-written. A
  failing pattern in `:s/zzz/x/` and `:g/zzz/` is not among them.
- **G3. Unit-only LSP behaviours.** 13 of the 27 rows have only unit tests, 10 of them LSP: e.g. #1021 (2
  tests), #2300, #2310, #2321, #2329, #2253, #2370. #1021 has no case with a request in flight when its server
  restarts (#963).
- **G4. The duplicates in §1 have uneven tests.** `crc32_update` (RJS0) and `crc32c` (RJ01) are each tested
  through their format only; merging them (D4) needs a known-answer test per polynomial first.

**G3 closure (#2412).** Each unit-only LSP row above now has a PTY test, or a reason the unit test is the
right level. The new tests are in `apps/tui/tests/pty_lsp_*.rs` and run the real binary against
`tests/fixtures/lsp/scripted_server.py`. That server gained `--message-log`, `--hold-hover`, `--folders`,
`--diagnose` and `--command-edit`. Every wait is a hang guard on the server's log or on the screen. **Fails
when** names the change that was made to the PR's code, run against the test, and reverted (#2412).

| Row (PR) | Test, or why the unit level | Fails when |
| --- | --- | --- |
| #1021 (#2369) | `pty_lsp_cancel.rs`: a completion superseded by `<C-x><C-o>` and one dismissed by Esc are each cancelled with their id, and their late replies open no menu. A hover in flight when `:bd!` removes its buffer is cancelled before `didClose`. **The #963 case** (`pty_lsp_restart.rs`, `a_hover_in_flight_when_its_server_crashes_is_forgotten_with_it`): a hover is in flight when its server crashes. The restarted server is sent no `$/cancelRequest`, answers hovers, and `:checkhealth` lists no task running. | no cancel on supersede in `send_at`; none in `close_completion`; none in `forget_buffer`; `fail_requests_as` keeps the pending requests (debug: the R6a assertion; release: a cancel reaches the new server) |
| #2213, #2248 (#2300) | The #963 case above: the crashed server's request is failed and its task cancelled (`tasks: none running`). The EOF wait (a reply written just before the exit) and `EXIT_GRACE` (a helper holding stdout) stay unit tests. Each needs the exit to land between a reply and the reader's EOF, an order a PTY test cannot set. | `fail_requests_as` keeps the pending requests |
| #2010, #2305 (#2310) | **Unit level.** The deadline is 120 s and has no override. The unit tests pass explicit `Instant`s, both for the expiry and for a reply queued before it. A PTY test would wait 120 s, or need a new `RUSE_DEBUG_*` duration override in `requests.rs` (a test seam, not added here). | (none: no test added) |
| #2005, #2249, #2256 (#2321) | `pty_lsp_trust.rs`: `:untrust` sends the server `shutdown` and says why; an edit made meanwhile starts nothing; `:trust` opens the edited text on a new server, which answers a hover. `pty_lsp_command_edits.rs`: a code action's command, picked in the picker, gets an unversioned server edit. It applies to an unchanged buffer (`applied: true`). On a buffer typed in after the command it is declined whole (`applied: false` with a reason). An edit split from its reply across passes stays a unit test: only the 8 ms ingest budget splits them. | `revoke_trust` does not stop the clients; `admit_unversioned` is skipped (the edit applies) |
| #778, #1014, #2328 (#2330) | `pty_lsp_diagnostics.rs`: a publish for a hidden buffer is kept and counted once that buffer is shown. It follows a line opened above it, and goes when its text is deleted, with no publish since. #1014 (the client capabilities) stays a unit test: `initialize`'s capabilities are one JSON value built by one function, and the unit test asserts it whole. #2328 fixed a test. | `submit_publishes` drops publishes for an unfocused buffer; `DiagStore::follow` does nothing |
| #2313 (#2334) | `pty_lsp_roots.rs`: `initialize` gives the canonical working directory as `rootUri` and first folder, plus the starting file's crate. A file in a second crate has its crate added (`didChangeWorkspaceFolders`) before its `didOpen`. The walk's cases (Cargo `exclude`/`members`, symlinks, bounds, bad or oversized manifests) stay unit tests on a fake probe: they are a pure function of the tree. | no folder add before `didOpen` (`sync_phase.rs`) |
| #2252 (#2356) | **Unit level.** The PR moves a reply's parts instead of cloning them, with no behaviour change. Every `pty_lsp_*` test reads its replies through `classify`. The unit test checks what only the code can see: ids stay paired, and each part is moved out. | (none: no test added) |
| #2253 (#2360) | **Unit level.** The bug needs an edit to land while a conversion is on the pool, twice in a row. The unit test orders the drain and the pool; from a PTY that order is timing, not something the test can set. | (none: no test added) |
| #2221 (#2370) | **Unit level, plus a source-scan guard.** The change is structural: the LSP reader and writer start through their lane's `Pump`. The source scan `no_unregistered_threads.rs` checks the allowlist, and every `pty_lsp_*` test runs both threads. | (none: no test added) |
| #2329 (#2385) | `pty_lsp_roots.rs`: with `CARGO_HOME` outside the workspace, a registry file is given to the running rust-analyzer (one start, one more `didOpen`) and a hover on it is answered. A registry file alone starts no server, and `:references` says why. The protected-file rules (server edits skip cache files; `..` and symlinks out of a location) stay unit tests with injected `Libraries`. | `Libraries::from_env` returns no location (both tests fail: the file is refused as outside) |

#2316 and #2327 are LSP rows that also have property tests, so they are not unit-only and are outside G3.

### 5. Mutation testing cost (estimated, not run)

`cargo mutants --list --in-diff` on the v0.2.14 non-test diff: **6,248 mutants**, of which 3,708 are in the
generated `input/ex_table.rs`. Without generated files: **2,540** (app 1,041, lsp 794, ui 121, core editor 90).
Cost references:

- ruse #921: a stratified sample of 564 mutants took 29 min at `-j 6` locally (about 3 s wall per mutant);
- revue `scripts/mutants.sh`: 25 mutants per shard ran 25-31 min per CI runner (about 1.1 runner-minutes
  per mutant), so revue raised a shard to 40 and capped a PR at 4 shards.

The whole milestone diff is therefore about 2 h at `-j 6` on an idle machine, or about 45 runner-hours at
revue's CI rate. An audit cannot afford that; an audit-time sample capped at about 300 mutants on the closed
issues' files can, and so can per-PR runs on changed lines (#921's scope).

### 6. Cheap smell counts (scope, non-test lines)

One method for every row: the number of **lines** (not occurrences) matching a Python regex, over the lines
`size_scan` does not mark as test code, in the 126 scope files.

| Signal | Regex | Lines | Files |
| --- | --- | --- | --- |
| `static` items | `^\s*(pub(\([^)]*\))?\s+)?static\s` | 17 | 10 |
| `thread_local!` | `thread_local!` | 2 | 2 |
| `OnceLock` / `LazyLock` | `\b(OnceLock\|LazyLock)\b` | 13 | 6 |
| `Cell` / `RefCell` | `\b(RefCell\|Cell)\b` | 21 | 13 |
| `unimplemented!` / `todo!` | `\b(unimplemented\|todo)!` | 0 | 0 |
| `#[allow(dead_code)]` | `allow\(dead_code\)` | 6 | 4 |

Each needs reading (most `OnceLock`s are tables built once, e.g. D2 and D4).

### 7. Pilot triage (what was done with the findings)

Triaged by the maintainer on 2026-12-13, by the rules of R5 and the Anti-patterns section.

| Finding | Outcome |
| --- | --- |
| D1 line bounds | filed #2404 (v0.2.16) |
| D2 debug duration override | filed #2405 (v0.2.16) |
| D3 view re-snap, D5 reload from disk | filed together, #2406 (v0.2.16) |
| D4 CRC-32 tables, G4 known-answer tests | filed together, #2407 (v0.2.16): tests first |
| D6 macro line-run cursor | filed #2408 (v0.2.16) |
| D7 cindent setup | **accepted, not filed**: three lines of incidental setup (split, parse, build the env), not a rule the two callers must keep in step |
| D8 pane line index | filed #2409 (v0.2.16) |
| D9 pattern options from flags | filed #2410 (v0.2.20) |
| `lsp_coordinator.rs` split (hotspot, size, bools) | filed #2411 (v0.2.15) as **preparatory** refactoring, before v0.2.15's LSP work |
| G1 release-profile PTY gaps | added to #2391 |
| G2 #2176 oracle fixture | filed #2413 (v0.2.20) |
| G3 unit-only LSP behaviours | filed #2412 (v0.2.15) |

**What the pilot taught about scope.** The pilot's scope was every file a PR touched. Of the 9 duplicate
candidates, 5 (D4, D6-D9) hold no line the milestone changed: they surfaced only because a PR happened to
touch the file. (D5's copies were changed by #2348, so it is new-code work under R2.) Under R2 they would be reported only if their files were hotspots. The one hotspot that matters
(`lsp_coordinator.rs`) needed preparatory refactoring, not an end-of-milestone fix.

### Not measured

jscpd and similarity-rs are not installed on the pilot machine and were not run. Their comparison with dupfind
is not measured; the claim that text matching misses renamed copies rests on D2 (identical but for names) and
on jscpd's documented token matching, not on a run.

## Smell catalog

Fowler's 24 smells (2nd ed., ch. 3), adapted to Rust. It is layer A's checklist for new and changed code and
layer B's lens. Both cover 23: neither judges names (Mysterious Name), which #2401 settles once for the
project. "Signal" is what the audit runs or counts; "reading only" means no cheap signal exists and the
audit looks only when another signal points at the code. All rows are report-only: a signal nominates code, a
reader decides. Patterns that answer a smell are in [Patterns](#patterns-toward-and-away-from).

| Smell | Rust adaptation | Signal in ruse | Fowler refactorings | Mode |
| --- | --- | --- | --- | --- |
| Mysterious Name | a function, type or field whose name does not say what it does | none: **out of both layers**, deferred to #2401 (a dictionary of word families for naming) | Change Function Declaration, Rename Variable, Rename Field | out of both layers |
| Duplicated Code | same logic, renamed identifiers | `dupfind` (whole, near, block; §1) | Extract Function, Slide Statements, Pull Up Method | report + fix small |
| Long Function | a `fn` over 100 code lines or of high complexity | clippy `too_many_lines`, `cognitive_complexity`; `gov size_report` (§2) | Extract Function, Replace Temp with Query, Decompose Conditional, Split Loop | report; split = issue |
| Long Parameter List | 7+ parameters | count of `#[allow(clippy::too_many_arguments)]` (33; §2) | Introduce Parameter Object, Preserve Whole Object, Remove Flag Argument | report |
| Global Data | `static`, `thread_local!`, process-wide `OnceLock` / `LazyLock` | regex count (§6) | Encapsulate Variable | judge |
| Mutable Data | interior mutability (`Cell`, `RefCell`, `Mutex` statics) shared beyond one owner | regex count (§6) | Encapsulate Variable, Split Variable, Separate Query from Modifier | judge |
| Divergent Change | one module changed for many unrelated reasons | git history: files changed by the most commits / issues in the milestone (§3) | Split Phase, Move Function, Extract Class | report; split = issue |
| Shotgun Surgery | one change spread over many modules | git history: change coupling of file pairs; small fixes touching many files (§3) | Move Function, Move Field, Combine Functions into Class, Inline Function | report |
| Feature Envy | a method that mostly reads another type's fields | reading only | Move Function, Extract Function | judge |
| Data Clumps | the same group of values passed together (e.g. `(doc, view, cursor)`) | reading, guided by the `too_many_arguments` allows | Extract Class, Introduce Parameter Object | judge |
| Primitive Obsession | bare `usize` / `String` / `serde_json::Value` for domain values (ids, positions, protocol data) | reading only; ruse examples: typed positions (D-063), #1015 (raw protocol `Value`s outside `lsp/`) | Replace Primitive with Object (a newtype), Replace Type Code with Subclasses (an enum) | judge |
| Repeated Switches | the same enum matched in many places with parallel arms | reading only; a syn count of `match` arms per enum across files is a possible later signal (not built) | Replace Conditional with Polymorphism (a trait or a method on the enum) | judge |
| Loops | a hand loop where an iterator chain says it | reading only (clippy's style lints cover the mechanical cases already) | Replace Loop with Pipeline | judge |
| Lazy Element | a function, module or type that adds nothing | reading only | Inline Function, Inline Class, Collapse Hierarchy | judge |
| Speculative Generality | generics, traits or hooks with one user | `#[allow(dead_code)]` count (§6); single-impl traits by reading | Collapse Hierarchy, Inline Function, Remove Dead Code | judge |
| Temporary Field | an `Option` field set only in one mode of the struct | reading; `struct_excessive_bools` hits often sit beside it (§2) | Extract Class, Introduce Special Case (an enum of states) | judge |
| Message Chains | `a.b().c().d()` across ownership layers | reading only | Hide Delegate, Extract Function, Move Function | judge |
| Middle Man | a type whose methods only forward | reading only | Remove Middle Man, Inline Function | judge |
| Insider Trading | two modules reaching into each other's `pub(crate)` internals | change coupling (§3) points at the pair; reading decides | Move Function, Move Field, Hide Delegate | judge |
| Large Class | a struct with many fields or a large `impl` block | `struct_excessive_bools` (§2); file size from `gov size_report`; a field / `impl` count via syn is a possible later signal (not built) | Extract Class, Extract Superclass (a trait), Replace Type Code with Subclasses | report; split = issue |
| Alternative Classes with Different Interfaces | two types doing the same job with different method names | `dupfind` near-miss pairs across types | Change Function Declaration, Move Function, Extract Superclass (a shared trait) | judge |
| Data Class | a struct of `pub` fields whose logic lives elsewhere | reading only | Encapsulate Record, Move Function | judge (often fine in Rust: plain data is idiomatic) |
| Refused Bequest | a trait impl whose methods are `unimplemented!()`, `todo!()` or no-ops | regex count of `unimplemented!`/`todo!` (0 in scope; §6); no-op impls by reading | Push Down Method, Replace Superclass with Delegate (split the trait) | judge |
| Comments | a comment that explains what unclear code does | reading only | Extract Function, Change Function Declaration, Introduce Assertion | judge |

The audit's steps map to it: step 2 is Duplicated Code and Alternative Classes; step 3 is Long Function,
Large Class, Divergent Change, Shotgun Surgery and Insider Trading; step 4 is Long Parameter List, Data Clumps,
Primitive Obsession and Temporary Field; step 5 asks which pattern, if any, answers a smell found. The
"reading only" smells are looked for in code another signal already nominated, not tree-wide.

## Patterns: toward, and away from

Design patterns are a means to fix a smell, never a goal. Following Kerievsky, *Refactoring to Patterns*
(2004), a pattern is introduced only when a smell from the catalog above motivates it, and a refactoring may go
**to** a pattern, **towards** it (partly, as far as the smell needs), or **away from** it (removing a pattern
that a function or an enum would do: over-engineering is a smell too). The pattern names are those of Gamma,
Helm, Johnson and Vlissides, *Design Patterns* (1994), where they fit, and of the rust-unofficial *Rust Design
Patterns* book for Rust-specific forms.

| Smell | Candidate pattern | Rust form, and when it fits |
| --- | --- | --- |
| Repeated Switches | Strategy / State (GoF), or enum dispatch | A **closed** set of variants that ruse owns: an `enum` with methods (one `match` per operation, the compiler checks exhaustiveness). An **open** set (plugins, user-supplied behaviour): a trait and trait objects or generics. Going away from a trait to an enum is a valid refactoring when the set turns out closed. |
| Long Parameter List; many optional settings at construction | Parameter Object; Builder | A named struct first (Introduce Parameter Object). A builder only when there are many optional fields with defaults and several call sites; otherwise `Default` plus struct-update syntax. |
| Primitive Obsession | Newtype | A tuple struct over the primitive (`BytePos`; typed positions, RFC-0022 / D-063; #1015, merged in #2402, wraps raw protocol values in an `Opaque` type kept inside `lsp/`). |
| Temporary Field; bools as state (`struct_excessive_bools`) | State; Typestate | An `enum` whose variants carry the fields valid in that state (illegal states unrepresentable). Typestate (a type parameter per state) only when the state is known at compile time and the API is small. |
| Cleanup needed on every path | RAII guard | A type whose `Drop` restores the state (e.g. the terminal guard in `apps/tui/src/terminal/guard.rs`). |
| Duplicated request handling; undo/replay of actions | Command (GoF) | ruse already has it: input engines produce semantic `Command`s that the editor executes (AGENTS.md, architecture boundaries). New actions join that layer; a parallel one is a smell. |
| Repeated walks over one tree | Visitor | Only for a stable tree (syn-style `Visit`); for trees that still change, a `match` is cheaper to keep correct. |
| Callback webs; Shotgun Surgery around notifications | Observer | Channels and events, and the scheduler's lanes (RFC-0038, D-079), rather than registered callbacks that borrow shared state. |
| Loops | Iterator | Iterator adapters (Replace Loop with Pipeline). |
| Conversion functions scattered by name (`to_x`, `x_from_y`) | Conversion traits | `From` / `TryFrom` (and `AsRef`) so conversions are found where the type is. |
| Speculative Generality (a public trait with one intended implementer); extension of foreign types | Sealed trait; extension trait | A sealed trait to keep a trait closed; an extension trait to add methods to a foreign type without a wrapper. |

**Rust anti-patterns the audit looks for** (rust-unofficial *Rust Design Patterns*, "Anti-patterns", plus
two general ones):

- **Deref polymorphism:** implementing `Deref` to emulate inheritance. Answer: explicit delegation or a trait.
- **Clone to satisfy the borrow checker:** a `.clone()` whose only purpose is to end a borrow. Answer:
  restructure the borrows (split the struct, take the field, the swap trick). #2252 (moving LSP replies
  instead of cloning them) is a v0.2.14 example of the fix.
- **`#![deny(warnings)]` in source:** makes the build depend on the compiler's next lint. ruse denies
  specific lints at the crate roots and in CI flags instead.
- **Inheritance emulation via traits:** a trait hierarchy mirroring a class tree, with default methods
  overridden piecemeal. Answer: composition and enums.
- **Pattern-itis (speculative generality in pattern form):** a GoF structure (factory, abstract strategy,
  visitor) where a function or an `enum` suffices. Answer: refactor away from the pattern.

### A living catalog of ruse's own idioms

The audit also records recurring **ruse-specific idioms** it sees, for a living catalog at
`docs/contributing/patterns.md` (to be created, Slice 5). Candidates the pilot and the project's history show:
the coordinator per subsystem (`LspCoordinator`), the swap trick for splitting borrows of `Session`,
frontend-only view state (folds, D-078), the debug-only `RUSE_DEBUG_*` override (D2, which also shows an idiom
needs one helper once it recurs).

Each entry gives: the problem; the ruse form; where it is used (paths); when **not** to use it. An idiom
enters the catalog only after it appears in **three or more places** (Rule of Three) and its entry is reviewed
in a PR. The catalog is guidance for layer A, never a gate.

## Decision criteria (fixed before the options)

1. Findings must turn into fixes or filed issues, not only observations.
2. Refactoring happens where it pays: inside the feature work that needs it (Fowler 2014), not in a
   scheduled phase.
3. Never refactor without tests, and never in the same step as a behaviour change (Fowler 2018; Feathers).
4. No new merge gate without its own decision (D-076: a near-floor ceiling blocks unrelated PRs).
5. Reuse existing tools (revue's, clippy, `gov size_report`, git history) before writing new ones; any new
   crate follows D-034.
6. The result is reproducible: the commands and thresholds are written down, and the report records them.

## Options

| Option | What happens | Against the criteria |
| --- | --- | --- |
| A. Status quo | Review axes observe; follow-ups filed. | Fails 1. |
| B. Continuous CI gates (dupfind, clippy lints, mutation, coverage fail a PR) | Each PR fails on a new duplicate or lint. | Fails 4: thresholds near the floor block unrelated PRs, the D-076 failure; mutation per PR costs runner-hours. |
| C. A scheduled cleanup phase (this RFC's first draft: about 20% of each milestone) | The end of each milestone fixes what it finds within a budget. | Fails 2: a "refactoring sprint" / "hardening phase"; it fixes old code because a PR touched its file, and its budget invites filling. |
| **D. Two layers, report-only (proposed)** | Layer A: clean as you code per PR, preparatory refactoring first in a milestone. Layer B: an end-of-milestone audit that measures, triages and files; it fixes only small, tested items. | Meets 1-6. |
| D+. D plus a report-only dupfind per PR | dupfind (seconds) prints the PR's new candidates in the PR check output; nothing fails. | Gives layer A a tool. Costs a CI step on a merge-gate path (`.github/workflows/**`) and risks warnings nobody reads. A follow-up once the audit has calibrated the threshold. |
| E. As D, with text-based duplicate detection (jscpd) | No Rust tool to add. | Not measured here. Token-based text matching does not normalize identifiers by default, so D2-like copies depend on its settings. |
| F. As D, with similarity-rs (tree-sitter, tree edit distance) | An external binary instead of dupfind. | Not measured (not installed; revue #1833 left the comparison open). dupfind found real candidates on revue and ruse. Kept as a re-evaluation option. |

**How dupfind is adopted** (within D):

| Way | For | Against |
| --- | --- | --- |
| **Vendor `tools/dupfind/` (proposed)** | Reproducible from the repo; ruse can add `--paths` and the `@generated` skip; reviewed like any code; 405 lines. | Four tooling crates to keep current; CI and Renovate wiring are merge-gate paths (Slice 1). |
| Install revue's at a pinned revision, run as an external process | D-034 runs mature tool ecosystems as external processes (as the RFC does for cargo-mutants); no crate in ruse. | dupfind is not a mature ecosystem: a 405-line script in a sibling repo, unpublished, so "pinned" means a git revision of another project; ruse's changes would need to land in revue first. |

## Recommendation

**D**, with dupfind vendored; D+ as a later, separate decision. The pilot shows the audit finds real
duplicates (9 candidates: 8 filed in 7 issues, 1 accepted), a split candidate with three independent signals that needed
preparatory refactoring (#2411), and test-level gaps (G1-G4) the review report would only have observed. It
also shows why a touched-file scope is wrong (§7).

## Anti-patterns the audit must avoid

| Anti-pattern | Source | Guard in this RFC |
| --- | --- | --- |
| A scheduled cleanup phase ("refactoring sprint", "hardening phase") | Fowler, "Workflows of Refactoring" (2014): planned refactoring signals the other workflows were not done enough | Layer A does refactoring inside feature work; layer B is an audit that files, with a per-item cap instead of a budget (R4) |
| Mixing hats (refactoring and behaviour change in one step) | Fowler, *Refactoring* 2nd ed. (2018), "two hats" | Litter-pickup in its own `refactor` commit; audit fixes in `refactor` PRs that change no behaviour (R5) |
| Refactoring without tests | Fowler 2018 (self-testing code); Feathers (2004), characterization tests | Tests are step 1; a refactor is made in the audit only on code that is already tested, otherwise tests are filed first (e.g. #2407: G4's tests before D4) |
| The wrong abstraction / premature DRY | Metz, "The Wrong Abstraction" (2016); Roberts's Rule of Three (in Fowler, ch. 2); Hunt and Thomas, *The Pragmatic Programmer* 20th anniv. ed. (2019): DRY is about knowledge | Only duplicated knowledge is merged, even at two copies when they must not disagree (D6, D8, D9); data tables and short incidental likeness are false positives or accepted (D7) |
| Metric fixation (Goodhart's law: a measure that becomes a target stops measuring) | Goodhart's law | Counts are reported, never targets; no score goal for duplicates, lints, mutation kill rate or coverage (R8) |
| Pattern-itis: a pattern as a goal, or GoF structure where a function or enum suffices | Kerievsky (2004); rust-unofficial *Rust Design Patterns* | Patterns come last in the order, only to answer a smell; refactoring away from a pattern counts; a pattern introduction is always a filed issue (R4) |
| Rust anti-patterns: Deref polymorphism, clone to satisfy the borrow checker, `#![deny(warnings)]`; plus a general one, inheritance emulation via traits | rust-unofficial *Rust Design Patterns* (the first three) | Listed in [Patterns](#patterns-toward-and-away-from); the audit reports them in new code and hotspots |
| Big-bang rewrite / large planned refactoring | Fowler 2014; Feathers 2004 | Splits are filed issues done incrementally; a split an area's work needs is preparatory refactoring at the start of that milestone (#2411) |
| Ratchet gates that block unrelated PRs | D-076 (RFC-0036) | No ratchet bucket, no gate (R8) |
| Clearing a legacy backlog because a file was touched | SonarQube "Clean as You Code"; Tornhill (2015) | New and changed code is judged strictly; old code only when it is a hotspot (R2) |

## Reference-level explanation

### R1. When

- **Layer A:** in every PR, as part of review (`docs/operations/review-axes.md`). The reviewer (a human, or a
  reviewer agent whose brief lists the axis) reads the diff's new and changed code against the smell catalog.
  The author may say what was checked under the PR body's **Validation** section; `pr check` may at most print
  a reminder note. It is never a required checkbox, never a PR-template field that must be filled, and never a
  failing check.
- **Layer A's cost.** It adds no review step, no CI job and no agent run: it is a checklist inside the
  independent review every PR already gets (the reviewer brief lists the axis), judged only on the PR's new and
  changed code. Its signals are cheap or free: reading the diff; optionally a `dupfind` run on the tree, which
  takes seconds. The clippy measurement lints, the hotspot query and mutation runs are not run per PR; they
  belong to layer B. Bound: layer A should add no review round of its own and no more than a few minutes per
  review; the milestone's review report records any PR where it did (Re-evaluation conditions).
- **Layer B:** after the milestone's last feature or fix PR merges and before its review report. Its fix PRs
  merge into the same milestone; the review report is written after them and reports the audit (R5).
- **Preparatory refactoring:** an area the next milestone will work in, when the audit or a hotspot shows it
  needs restructuring, is filed into that milestone and scheduled first (#2411 in v0.2.15).

### R2. Scope

- **New and changed code, judged strictly** (clean as you code): the functions, types and tests the
  milestone's merged PRs added or changed, in non-test, non-generated `.rs` files under `crates/*/src` and
  `apps/*/src`. Generated files (an `@generated` header: today `input/ex_table.rs`, `case_tables.rs`,
  `char_class_table.rs`) are out. A tool finding is in scope when one side of it is new or changed code (the
  NEW column of §1).
- **Old code, only as a hotspot.** Old code is examined when its file is among the top 5 hotspots (commits
  × non-test lines) over the last three milestones; inside a hotspot, its complexity hits are read first
  (defined below). It is never examined only because a PR touched its file.
- **Structs:** `struct_excessive_bools` is judged for structs the milestone added or grew, and in hotspots.
  The Rust answer is usually an enum of states, not a flags struct (Fowler: Remove Flag Argument, Replace Type
  Code with Subclasses → an enum).
- **Issues:** the milestone's issues closed by a PR that changed library code.
- Tools run on the whole tree, so a new copy of old code is still found.
- The pilot's recipe ([Scope recipe (pilot only)](#scope-recipe-pilot-only)) used touched files and one
  milestone's history, the scope this section replaces (§7).

#### R2 recipe

Until the driver script (Slice 3) exists, by hand. `PREV` is the commit of the last review report, `OLD` the
commit of the review report three milestones back (e.g. for v0.2.14: `PREV` = the v0.2.13 report, `OLD` = the
v0.2.11 report):

```sh
PREV=$(git log -1 --format=%H -- docs/reviews/2026-12-11-v0.2.13.md)
OLD=$(git log -1 --format=%H -- docs/reviews/2026-12-07-v0.2.11.md)
# 1. New and changed lines: the + side of each hunk, per file (non-test, non-generated .rs under */src).
git diff -U0 "$PREV"..HEAD -- 'crates/*/src/*.rs' 'apps/*/src/*.rs' | grep -E '^(\+\+\+ b/|@@)'
#    "@@ -a,b +c,d @@" marks lines c..c+d-1 of the new file as new or changed (d = 0: a pure deletion).
# 2. Run dupfind and the clippy lints on the whole tree (Scope recipe steps 3-4).
#    A dupfind candidate is new code when one of its line spans (file:start-end) intersects a changed range.
#    A clippy hit is new code when the function it names (its span from tools/rusekit/arch/size_scan.py)
#    intersects a changed range; a struct hit, when the struct's span does.
# 3. Hotspots over the window: commits per file, times non-test lines.
git log --name-only --format=@@%h "$OLD"..HEAD -- 'crates/*/src/*.rs' 'apps/*/src/*.rs'
#    score(file) = (commits listing the file) x (non-test lines from size_scan.scan_source); generated
#    files left out; the top 5 by score are the hotspots.
```

**Complexity hits** (what is examined inside a hotspot): the functions in a hotspot file that clippy reports
as `too_many_lines` (over 100 code lines) or `cognitive_complexity` (over 25), and its structs reported as
`struct_excessive_bools`. They do not change the hotspot ranking; they say where in a hotspot to read first.

### R3. Order, and why

1. **Tests** (the test-level table and corner cases; a mutation sample, R7). First because refactoring needs
   self-testing code (Fowler 2018) and code without tests gets characterization tests before it changes
   (Feathers 2004).
2. **Duplication** (`dupfind`; Duplicated Code, Alternative Classes). Before the structure steps because a
   merge changes which functions are long and where they live; and it is the step most prone to the wrong
   abstraction, so it is judged while the candidates are fresh and small.
3. **Single responsibility** (clippy `too_many_lines`, `cognitive_complexity`, `struct_excessive_bools`;
   `gov size_report`; hotspots and change coupling). Splits are the largest changes, so they are mostly filed
   as preparatory refactoring.
4. **Signatures** (the `too_many_arguments` allow count, `fn_params_excessive_bools`, bool parameters,
   positional tuples and primitives standing for domain values). After steps 2-3 because the parameter
   objects worth introducing follow from where the code ends up (Data Clumps often disappear with a split).
5. **Patterns** ([Patterns](#patterns-toward-and-away-from)): for the smells steps 2-4 found, whether a
   pattern answers one (to or towards), or a pattern in the code is over-engineering (away from); and Rust
   anti-patterns. Last because a pattern is a means to fix a smell, never a goal (Kerievsky 2004). Recurring
   ruse idioms are noted for the living catalog.

### R4. Size cap (no budget)

- There is **no percentage budget**: a budget is a cleanup phase's sizing (Anti-patterns).
- The audit fixes an item only if it is small (about 300 changed lines, one concern), changes no behaviour and
  its code is already tested. At most **one** fix PR per step.
- Introducing or removing a pattern is never done in the audit: it is always a filed refactor issue.
- Everything else is filed: into the milestone that will work in the area (preparatory, first) or else the
  next milestone. A split of a file or type is always filed (D-076 makes a split a refactoring with its own
  issue).

### R5. Outputs

- **Layer A:** the reviewer's note against the smell checklist; litter-pickup as separate `refactor` commits.
- **Layer B fixed:** test additions (corner cases, missing levels) and small refactors, as `test` and
  `refactor` PRs; one concern per PR, no behaviour change in a `refactor` PR.
- **Layer B filed:** refactor issues (preparatory ones into the milestone that needs them), `test` issues
  for missing levels.
- **Accepted:** a candidate judged not worth changing, with its reason (e.g. a short incidental likeness, not
  duplicated knowledge; a data table).
- **Review report, Hygiene section:**
  - the scope (new and changed code; the hotspots examined) and the exact commands and thresholds;
  - per step: candidates found = fixed + filed + accepted + false positive, with the smell name and whether
    each copy is new;
  - the test-level table (U, H, P, O, Q, R per closed issue) and its gaps;
  - the top hotspots and change-coupled pairs;
  - pattern candidates (to, towards or away from) with the smell each answers, and idioms noted for the
    catalog;
  - the mutation sample's kill rate when one ran (reported, never a target).
  The RA-STRUCT and test-organisation axes cite this section as their evidence.

### R6. Tool adoption

- **Vendor revue's `dupfind` as `tools/dupfind/`** (Slice 1): a standalone crate with its own `[workspace]`
  and lock file, excluded from the root workspace like `fuzz/`. Changes from revue's copy: the crate name,
  the doc header (#2400), skipping `@generated` files, and a `--paths FILE` filter that keeps candidates
  touching listed files.
- **D-034:** one `spec/dependencies.yaml` entry, `DEP-DUPFIND`, `usage: tooling`, `tier: 0`,
  `allowed_layers: [any-dev]`, covering `syn` (full, visit), `proc-macro2` (span-locations), `quote` and
  `walkdir`, as `DEP-LIBFUZZER` covers `fuzz/`. Never linked into `ruse` or `ruse-core`; exit strategy:
  delete `tools/dupfind/`.
- **Driver:** a script outside `tools/ruse.py` and outside `tools/rusekit/gov/` (every `gov` checker runs
  in `gov check` and `verify`, which an audit tool must not slow). It computes the scope (R2: changed
  functions from the milestone's diff, hotspots from history), runs dupfind, the clippy lints and the history
  query, counts the allow attributes and prints the Hygiene section's tables. `tools/ruse.py` is a merge-gate
  path; a subcommand there can follow later.
- `cargo-mutants` and `cargo-llvm-cov` run as external tools (not vendored), their versions named in the
  driver's help text.

### R7. Mutation testing (#921) and coverage (#924)

- **#921** keeps its plan (scheduled, report-only, `--test-workspace=true`). The audit reuses it: a sample of
  at most about 300 mutants on the changed lines of the closed issues' files; survivors are candidate missing
  tests in step 1. A full milestone diff (2,540 mutants in the pilot) is not an audit-time job.
- **#924** adds a report-only coverage run; the audit reads its per-file figures for the scope.
- Neither figure is a target or a gate. Both stay in v0.2.16; the audit works without them until they land.

### R8. Report-only

- Nothing in either layer fails a PR, `gov check`, `verify` or CI.
- No `gov ratchet` bucket is added. A bucket fails `gov check` and `verify` when its count rises
  (`tools/rusekit/gov/ratchet.py`), so it is a gate; D-076 removed the size buckets because they blocked
  unrelated PRs. A bucket for any count here needs its own `D-*` that answers D-076.
- Counts are reported, never targets (Goodhart's law): no goal number for duplicates, lints, kill rate or
  coverage.

## Reference Invariants

Mints no `INV-*`. Neither layer changes runtime behaviour; refactors keep every invariant in
[reference-invariants.md](../../invariants/reference-invariants.md) and the architecture boundaries in
AGENTS.md (input → `Command` → editor; mutation only through transactions).

## Failure modes & Recovery

- **Layer A is skipped under pressure.** It is report-only by design; the audit's NEW column shows what
  slipped through, and the review report records it.
- **The audit grows into a cleanup phase.** The per-item cap and one-PR-per-step limit (R4) bound it; the
  Hygiene section's fixed count shows any drift.
- **A refactor changes behaviour.** Tests come first; a `refactor` PR changes no behaviour and goes through
  the normal verify, parity and release-profile CI.
- **Noise.** A threshold that yields more candidates than a reader can judge is reported with its count and
  raised in the next audit, with the reason recorded.

## Security impact

None at runtime. `dupfind` parses ruse's own sources; its four crates are tooling only and reach no shipped
binary. Whether `cargo-deny` and Renovate cover the tool's lock file is decided in Slice 1 (merge-gate paths).

## Performance impact

None at runtime. Audit cost: dupfind and the history query run in seconds; the clippy lint run took 1 min 28 s
on a loaded machine; a 300-mutant sample is about 15 min at `-j 6` (#921's rate).

## Compatibility & Migration

None. The review report gains a section; earlier reports are not edited (they are point-in-time).

## Observability

The Hygiene section of each review report is the record. Its counts give the trend across milestones.

## Side effects

- Reviewers read new code against a checklist (layer A); a little more review per PR.
- The review report is written after the audit's few fix PRs.
- A crate under `tools/` that `cargo fmt --all` and the workspace clippy do not reach (it is outside the
  workspace). Slice 1 adds its own check or documents the absence.
- Old code outside hotspots keeps its smells until a PR works there (by design: clean as you code).

## Rollback

Delete the hygiene sections from the development model and the review-axes doc, delete `tools/dupfind/` and
`DEP-DUPFIND`, and mark D-089 superseded. Fixes made by past audits stay; they are ordinary refactors.

## Alternatives

Options A, B, C, D+, E and F, and the external-process way of adopting dupfind, above.

## Rejected approaches

- **Continuous gates (B):** rejected for the reasons D-076 recorded for size; a gate is a separate decision.
- **A scheduled cleanup phase with a budget (C):** an anti-pattern (Fowler 2014); replaced by the two layers.
- **A ratchet bucket as part of the audit:** it is a gate (R8).
- **Examining every touched file:** surfaces old code by accident (§7); replaced by new code plus hotspots.
- **Running the full milestone mutation diff in the audit:** 2,540 mutants is hours locally and tens of
  runner-hours in CI.

## Trade-offs

Old code outside hotspots keeps its smells until someone works there; in exchange, refactoring effort follows
the code that changes, nothing blocks a PR, and candidates are judged by reading rather than by threshold.

## Re-evaluation conditions

- Layer A measurably slows PRs (it adds review rounds, or more than a few minutes per review, across a
  milestone, as recorded in the review report): cut it back to the reviewer's judgment on smells alone (no
  checklist), or drop it and keep the milestone audit only.
- Two consecutive audits find nothing new to file: layer A is working; consider auditing every other
  milestone.
- The audit regularly fills its one-PR-per-step cap with items that should have been layer A: strengthen
  layer A (D+, a per-PR dupfind report).
- similarity-rs, jscpd or another tool, measured on the same scope, finds clearly more real candidates:
  replace dupfind.

## Slices

1. **Vendor dupfind** (#2400's remaining done-when): `tools/dupfind/`, the root `exclude`, `DEP-DUPFIND`, the
   `--paths` filter and the `@generated` skip. Not every part is a normal merge:
   - a CI compile/clippy check for it goes in `.github/workflows/**` (the `fuzz/` precedent: #1330 added the
     fuzz compile check at `ci.yml` "Fuzz targets compile", mirrored by the `fuzz-check` step of
     `spec/verification.yaml`);
   - its path's change kind goes in `spec/change-kinds.yaml` (as `^fuzz/` has one);
   - Renovate coverage of its `Cargo.toml` is `renovate.json`;
   these three are merge-gate paths (AGENTS.md): that part goes to the maintainer. The crate, the
   `dependencies.yaml` entry and the root `exclude` can merge without them, with a `spec/verification.yaml`
   step if that suffices.
2. **The layer A review axis:** one entry in `spec/review-axes.yaml`, domain `MAINT` (Maintainability), tier
   `P2`, `method: llm` (the domain's defaults), e.g. `RA-MAINT-024` "Clean as you code: new and changed code is
   free of the smell catalog's smells; litter-pickup is in separate refactor commits". See R1 for where it is
   read.
3. **The driver script** (R6): changed functions and hotspots from a milestone name, the tables of R5.
4. **The first audit** on v0.2.15.
5. **`docs/contributing/patterns.md`**, the living catalog of ruse idioms: created when the first idiom has
   three uses and a reviewed entry (problem, ruse form, where used, when not to use).
6. #921 and #924 as planned (v0.2.16); the audit picks them up when they land (R7).

## Open questions

None. Q1 (hotspot window and size) was decided at acceptance as recommended: the top 5 hotspots over the last
three milestones, revisited after the first two audits.

## Changes since review

Round 1 (independent review, NOT READY, 1 blocking):
- **Blocking:** "report-only + ratchet" contradicted D-076. No ratchet bucket; a bucket is a gate with its own
  `D-*` (Summary, R8, D-089, development-model.md).
- All 28 block pairs classified (9 candidates, 14 false-positive pairs).
- The test-level table covers every library-code PR of the milestone (27 rows).
- Generated files excluded from the pilot scope (126 files, 69,991 lines); R2 names all three.
- Slice 1 names its merge-gate paths and the `fuzz/` precedent.
- Options for a per-PR dupfind report and dupfind as an external process; jscpd and similarity-rs marked not
  measured.
- Template section names; a Guide-level explanation; the Scope recipe.
- Added at the maintainer's request: the Smell catalog (Fowler) and the history measurement (Tornhill);
  Mysterious Name is out of the pass, deferred to #2401.

Round 2 (READY, nits): co-change recounted over every commit; one counting method for the smell counts;
#2370's headless tick moved to a note.

Rework at the maintainer's request (revision 3):
- The scheduled cleanup phase with a 20% budget is replaced by two layers: clean as you code per PR, and an
  end-of-milestone audit with a per-item cap (R1, R4). Former Q1 (budget unit) is answered by the cap.
- Scope: new and changed code strictly, old code only as a hotspot (R2). Former Q2 (files or hunks) and Q4
  (which structs) are answered by it.
- Former Q3: the pilot's findings are triaged and filed (§7).
- The Anti-patterns section, the cited sources, and the justification of the step order (R3).
- A fifth step, patterns (Kerievsky): smell → pattern → Rust form, Rust anti-patterns, and a living catalog of
  ruse idioms entered by the Rule of Three.

Round 3 (NOT READY, 2 blocking, doc accuracy): #2404-#2409 are in v0.2.16; the pilot's recipe is labelled
pilot-only and R2 gets its own recipe (changed lines from `git diff -U0`, the three-milestone hotspot window,
"complexity hits" defined); D5 is not counted as untouched (#2348 changed its copies); the Rule of Three is
attributed to Don Roberts (in Fowler), DRY-as-knowledge to *The Pragmatic Programmer* (2019), and
inheritance emulation is marked a general anti-pattern; layer A says where the axis is read and that it never
fails or must be ticked; D7 is accepted as incidental likeness, not by copy count.

Acceptance (2026-12-13, the maintainer): Q1 decided as recommended. Answering the concern "won't a review on
every PR be slow?": layer A's cost and its bound are stated in R1, with a re-evaluation condition.

## D-record draft

See D-089 in `spec/DECISIONS.md` (decided).
