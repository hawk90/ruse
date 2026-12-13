---
doc: rfc
project: ruse
title: "RFC-0047: A per-milestone hygiene pass for tests, duplication, single responsibility and signatures"
summary: >
  Milestone reviews report duplication, test organisation and size only as observations, and the follow-ups
  pile up; nothing measures duplicate logic or which test levels a behaviour has. This RFC adds a bounded
  hygiene pass to every milestone, run over the files the milestone touched and the issues it closed, before
  its review report: test levels and gaps first, then duplicate logic by syntax tree (revue's `dupfind`,
  vendored as a tool-only crate), then single responsibility, then signatures, each grounded in Fowler's
  code-smell catalog. Small findings are fixed in the pass, large ones filed. The pass is report-only: it adds
  no gate and no ratchet bucket (a bucket is a gate and needs its own decision). A pilot over v0.2.14 is the
  evidence. Records D-089.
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

- **Status:** proposed (revision 2, after independent review round 1)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-13
- **Decision link:** [D-089](../../../spec/DECISIONS.md) (open)
- **Issues:** #2400 (v0.2.15). Folds in #921 (mutation testing, report-only) and #924 (coverage, report-only),
  both v0.2.16. Builds on D-076 (size is guidance, RFC-0036) and D-034 (dependency policy).

## Summary

Each milestone gets one **hygiene pass** between its last feature PR and its review report. The pass covers
the non-test, non-generated Rust files the milestone's merged PRs touched and the issues it closed, in a fixed
order:

1. **Tests:** a test-level table per closed issue and the missing corner cases;
2. **Duplicate logic:** `dupfind` (syn-normalized bodies) on the scope;
3. **Single responsibility:** clippy's measurement lints, `gov size_report` and change history on the scope;
4. **Signatures:** long parameter lists, bool parameters, tuples that should be named structs.

Steps 2-4 look for the code smells of Fowler's *Refactoring* (2nd ed., 2018), adapted to Rust in the
[Smell catalog](#smell-catalog). The pass takes about a fifth of a milestone and at most one of the three
fix-agent slots. A finding that fits in one small PR is fixed in the pass; anything bigger becomes an issue
in the next milestone (a split is a refactoring with its own issue, D-076). The review report gets a
**Hygiene** section with the pass's counts, fixes and filed issues.

**The pass is report-only.** It fails nothing and adds no `gov ratchet` bucket: a ratchet bucket fails
`gov check`, `verify` and CI when its count rises, so it is a gate, the kind D-076 removed for size. Adding one
needs its own `D-*`.

## Motivation / Problem

- **The review axes observe, they do not act.** The v0.2.13 report assessed RA-STRUCT (size, duplication)
  and test organisation; their follow-ups were filed forward. Filing is right for large work, but small
  duplicates and missing corner cases are cheaper to fix while the milestone's code is fresh than as an issue
  two milestones later.
- **Duplicate logic is not measured.** No ruse tool finds it. Text matching (jscpd-style) misses copies with
  renamed variables, which is how the copies the pilot found look (`disk_idle` / `typeahead_paint` differ
  only in names).
- **Test levels are invisible.** ruse has six levels (unit, headless integration, PTY end to end, parity
  oracle, property, release profile). Which ones a behaviour has is answered today only by reading the PR.
  The pilot found two v0.2.14 behaviours whose end-to-end tests are `#[ignore]`d in the release-profile run
  and one parity fix with no oracle fixture.
- **No shared vocabulary for "does several jobs".** Reviews name problems ad hoc. Fowler's smell catalog
  gives each one a name, a detection hint and the refactorings that answer it.
- **The tools exist next door.** The sibling project revue runs "tests PR, then duplicates + SRP PR" per unit
  (#1833 there; e.g. `9b6c59a7` then `602a8295`), with `tools/dupfind` (405 lines, syn) and
  `scripts/mutants.sh` (cargo-mutants on changed lines, report-only).

### Prior art

- Martin Fowler, *Refactoring: Improving the Design of Existing Code*, 2nd ed. (2018), chapter 3 (the smells)
  and the refactoring catalog (refactoring.com/catalog): the names used in the Smell catalog below.
- Adam Tornhill, *Your Code as a Crime Scene* (2015) and *Software Design X-Rays* (2018): hotspots (change
  frequency × size) and change coupling from version-control history; used here for Divergent Change and
  Shotgun Surgery.
- revue #1833 and its `tools/dupfind`, `scripts/mutants.sh`: the per-unit tests-then-refactor rhythm.
- Related work in ruse: #2401 (v0.2.17), a dictionary of word families for naming; Mysterious Name is left to it.

## Guide-level explanation

For a maintainer closing a milestone:

1. Merge the milestone's last feature or fix PR.
2. Run the scope recipe ([below](#scope-recipe)) and the four steps on it. Each step gives a short list of
   candidates.
3. Read each candidate. Mark it fix (one small PR), file (an issue in the next milestone) or false positive.
4. One fix agent works the fix list until the budget is spent; the rest is filed.
5. Write the review report; its Hygiene section records the scope, the commands, the counts and the
   test-level table.

Nothing in the pass blocks another PR. A contributor sees it only as `test` and `refactor` PRs at the end of
a milestone and as filed refactor issues.

## Evidence: the v0.2.14 pilot

Measured 2026-12-13 on `927f8822` (`main`; v0.2.14 has one open issue, #1015). Read-only: no code changed.

### Scope recipe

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

**Threshold: `--block 80`, logic only, scope-filtered.** At 60 the list (94) is longer than a pass can read.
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
  tree suppress it at the item, so `-W` reports nothing. The pass counts the `allow` attributes instead.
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
  of the milestone (a refactor issue, not a pass fix).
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

### 5. Mutation testing cost (estimated, not run)

`cargo mutants --list --in-diff` on the v0.2.14 non-test diff: **6,248 mutants**, of which 3,708 are in the
generated `input/ex_table.rs`. Without generated files: **2,540** (app 1,041, lsp 794, ui 121, core editor 90).
Cost references:

- ruse #921: a stratified sample of 564 mutants took 29 min at `-j 6` locally (about 3 s wall per mutant);
- revue `scripts/mutants.sh`: 25 mutants per shard ran 25-31 min per CI runner (about 1.1 runner-minutes
  per mutant), so revue raised a shard to 40 and capped a PR at 4 shards.

The whole milestone diff is therefore about 2 h at `-j 6` on an idle machine, or about 45 runner-hours at
revue's CI rate. A pass cannot afford that; a pass-time sample capped at about 300 mutants on the closed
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

### Not measured

jscpd and similarity-rs are not installed on the pilot machine and were not run. Their comparison with dupfind
is not measured; the claim that text matching misses renamed copies rests on D2 (identical but for names) and
on jscpd's documented token matching, not on a run.

## Smell catalog

Fowler's 24 smells (2nd ed., ch. 3), adapted to Rust. The pass covers 23: it does not judge names (Mysterious
Name), which #2401 settles once for the project. "Signal" is what the pass runs or counts; "reading only"
means no cheap signal exists and the pass looks only when another signal points at the code. All rows are
report-only: a signal nominates code, a reader decides.

| Smell | Rust adaptation | Signal in ruse | Fowler refactorings | Mode |
| --- | --- | --- | --- | --- |
| Mysterious Name | a function, type or field whose name does not say what it does | none: **out of the pass**, deferred to #2401 (a dictionary of word families for naming, v0.2.17) | Change Function Declaration, Rename Variable, Rename Field | out of scope |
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

The pass's four steps map to it: step 2 is Duplicated Code and Alternative Classes; step 3 is Long Function,
Large Class, Divergent Change, Shotgun Surgery and Insider Trading; step 4 is Long Parameter List, Data Clumps,
Primitive Obsession and Temporary Field. The "reading only" smells are looked for in code another signal
already nominated, not tree-wide.

## Decision criteria (fixed before the options)

1. Findings must turn into fixes or filed issues, not only observations.
2. Bounded cost: a pass never takes over a milestone, and never blocks feature PRs.
3. No new merge gate without its own decision (D-076: a near-floor ceiling blocks unrelated PRs).
4. Reuse existing tools (revue's, clippy, `gov size_report`, git history) before writing new ones; any new
   crate follows D-034.
5. The result is reproducible: the commands and thresholds are written down, and the report records them.

## Options

| Option | What happens | Against the criteria |
| --- | --- | --- |
| A. Status quo | Review axes observe; follow-ups filed. | Fails 1: small findings wait milestones. |
| B. Continuous CI gates (dupfind, clippy lints, mutation, coverage fail a PR) | Each PR fails on a new duplicate or lint. | Fails 2 and 3: thresholds near the floor block unrelated PRs, the D-076 failure; mutation per PR costs runner-hours. |
| C. Per-milestone hygiene pass, report-only (proposed) | One bounded pass before the review report fixes the small findings and files the rest. | Meets 1-5. A duplicate can live until the milestone ends. |
| C+. C plus a report-only dupfind per PR | dupfind (seconds) prints the PR's new candidates in the PR check output; nothing fails. | Meets 1-5 and shows a copy while its author is still there. Costs a CI step on a merge-gate path (`.github/workflows/**`) and risks warnings nobody reads. A follow-up once the pass has calibrated the threshold. |
| D. As C, with text-based duplicate detection (jscpd) | No Rust tool to add. | Not measured here. Token-based text matching does not normalize identifiers by default, so D2-like copies depend on its settings. |
| E. As C, with similarity-rs (tree-sitter, tree edit distance) | An external binary instead of dupfind. | Not measured (not installed; revue #1833 left the comparison open). dupfind found real candidates on revue and ruse. Kept as a re-evaluation option. |

**How dupfind is adopted** (within C):

| Way | For | Against |
| --- | --- | --- |
| **Vendor `tools/dupfind/` (proposed)** | Reproducible from the repo; ruse can add `--paths` and the `@generated` skip; reviewed like any code; 405 lines. | Four tooling crates to keep current; CI and Renovate wiring are merge-gate paths (Slice 1). |
| Install revue's at a pinned revision, run as an external process | D-034 runs mature tool ecosystems as external processes (as the RFC does for cargo-mutants); no crate in ruse. | dupfind is not a mature ecosystem: a 405-line script in a sibling repo, unpublished, so "pinned" means a git revision of another project that ruse's contributors cannot rely on; ruse's changes would need to land in revue first. |

## Recommendation

**C**, with dupfind vendored; C+ as a later, separate decision. The pilot shows a pass finds real, cheap fixes
(D1-D4, D6-D9: eight small refactors, three of them removing copies v0.2.14 added), a split candidate with
three independent signals (`lsp_coordinator.rs`) and real test-level gaps (G1-G4) that the review report would
only have observed.

## Reference-level explanation

### R1. When

After the milestone's last feature or fix PR merges and before its review report is written. The pass's own
PRs merge into the same milestone. The review report is written on the commit after them and reports the
pass (R5).

### R2. Scope

- **Files:** the non-test `.rs` files under `crates/*/src` and `apps/*/src` that the milestone's merged PRs
  changed and that still exist. Out: test files (`tests.rs`, `*_tests.rs`, `tests/`) and generated files
  (an `@generated` header: today `input/ex_table.rs`, `case_tables.rs` and `char_class_table.rs`).
- **Issues:** the milestone's issues closed by a PR that changed library code (not docs-only, RFC-only,
  CI-only or bench-only).
- Tools run on the whole source tree and are filtered to candidates with at least one side in scope, so a
  copy of out-of-scope code is still found.
- The recipe is the [Scope recipe](#scope-recipe).

### R3. Order

1. **Tests** (the test-level table and corner cases; mutation sample, R7). First, because the later steps
   change code: a refactor without a test for the behaviour it moves is not safe.
2. **Duplication** (`dupfind`; Duplicated Code, Alternative Classes).
3. **Single responsibility** (clippy `too_many_lines`, `cognitive_complexity`, `struct_excessive_bools`;
   `gov size_report`; hotspots and change coupling from git history).
4. **Signatures** (the `too_many_arguments` allow count, `fn_params_excessive_bools`, bool parameters,
   positional tuples and primitives standing for domain values, found by reading).

### R4. Budget

- About 20% of a milestone's PRs or agent time, whichever is the measure in use (Q1).
- At most **one** of the three fix-agent slots; the other two keep working on the next milestone's issues.
- A finding whose fix does not fit in one small PR (about 300 changed lines, one concern) is filed, not
  fixed. A split of a file or type is always filed: D-076 makes a split a refactoring with its own issue.
- When the budget is spent, everything left is filed. A pass never delays the milestone's release beyond the
  review report.

### R5. Outputs

- **Fixed in the pass:** test additions (corner cases, missing levels), small duplicate merges, small
  signature changes. Commit types `test`, `refactor`; one concern per PR.
- **Filed:** refactor issues for splits and large merges, `test` issues for missing levels that need
  infrastructure. They go to the **next** milestone (the follow-up rule).
- **Review report:** a new **Hygiene** section with:
  - the scope (PR count, file count, line count) and the exact commands and thresholds;
  - per step: candidates found / fixed / filed / judged false positive (the counts add up to the candidates
    found), with a NEW column for copies the milestone added, and the smell name for each;
  - the test-level table (U, H, P, O, Q, R per closed issue) and the gaps;
  - the top hotspots and change-coupled pairs;
  - the mutation sample's kill rate when one ran.
  The RA-STRUCT and test-organisation axes cite this section as their evidence instead of a separate
  measurement.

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
  in `gov check` and `verify`, which a pass-time tool must not slow). It computes the scope (R2), runs dupfind,
  the clippy lints and the history query, counts the allow attributes and prints the Hygiene section's
  tables. A `ruse.py` subcommand can follow later; `tools/ruse.py` is a merge-gate path.
- `cargo-mutants` and `cargo-llvm-cov` run as external tools (not vendored), their versions named in the
  driver's help text.

### R7. Mutation testing (#921) and coverage (#924)

- **#921** keeps its plan (scheduled, report-only, `--test-workspace=true`). The pass reuses it: a sample of
  at most about 300 mutants on the changed lines of the closed issues' files, the survivors read as candidate
  missing tests in step 1. A full milestone diff (2,540 mutants in the pilot) is not a pass-time job.
- **#924** adds a report-only coverage run; the pass reads its per-file figures for the scope as one more
  input to the test-level table. Coverage never gates.
- Both stay in v0.2.16; the pass works without them until they land (step 1 is then table + reading).

### R8. Report-only

- Everything in the pass is **report-only**: no step fails a PR, `gov check`, `verify` or CI.
- The pass adds **no `gov ratchet` bucket**. A bucket fails `gov check` and `verify` when its count rises
  (`tools/rusekit/gov/ratchet.py`), so it is a gate. D-076 removed the size buckets because they blocked
  unrelated PRs. A bucket for a pass count (for example the `too_many_arguments` allow count, 33) needs its own
  `D-*` that answers D-076's objection.
- Any other new gate (CI failure on a duplicate, a lint, a kill rate or a coverage figure) also needs its own
  `D-*`.

## Reference Invariants

Mints no `INV-*`. The pass changes no runtime behaviour; refactors in it keep every invariant in
[reference-invariants.md](../../invariants/reference-invariants.md) and the architecture boundaries in
AGENTS.md (input → `Command` → editor; mutation only through transactions).

## Failure modes & Recovery

- **The pass eats the milestone.** The budget (R4) and the file-don't-fix rule bound it; an overrun is visible
  in the Hygiene section's counts.
- **A refactor in the pass changes behaviour.** Step 1 runs first; each refactor PR goes through the normal
  verify, parity and release-profile CI.
- **Noise.** A threshold that yields more candidates than a reader can judge is reported with its count and
  raised in the next pass, with the reason recorded.

## Security impact

None at runtime. `dupfind` parses ruse's own sources; its four crates are tooling only and reach no shipped
binary. Whether `cargo-deny` and Renovate cover the tool's lock file is decided in Slice 1 (merge-gate paths).

## Performance impact

None at runtime. Pass cost: dupfind and the history query run in seconds; the clippy lint run took 1 min 28 s
on a loaded machine; a 300-mutant sample is about 15 min at `-j 6` (#921's rate).

## Compatibility & Migration

None. The review report gains a section; earlier reports are not edited (they are point-in-time).

## Observability

The Hygiene section of each review report is the record. Its counts give the trend across milestones.

## Side effects

- The review report is written a little later in the milestone (after the pass's PRs).
- One fix-agent slot works on old code for part of the milestone instead of new issues.
- A crate under `tools/` that `cargo fmt --all` and the workspace clippy do not reach (it is outside the
  workspace). Slice 1 adds its own check or documents the absence.
- Old duplicates in touched files are surfaced together with new ones; the NEW column separates them.

## Rollback

Delete the Hygiene section from the development model and the review-axes cadence, delete `tools/dupfind/`
and `DEP-DUPFIND`, and mark D-089 superseded. Fixes made by past passes stay; they are ordinary refactors.

## Alternatives

Options A, B, C+, D and E, and the external-process way of adopting dupfind, above.

## Rejected approaches

- **Continuous gates (B):** rejected for the reasons D-076 recorded for size; a gate is a separate decision.
- **A ratchet bucket as part of the pass:** it is a gate (R8).
- **Running the full milestone mutation diff in the pass:** 2,540 mutants is hours locally and tens of
  runner-hours in CI.

## Trade-offs

A per-milestone pass leaves a duplicate or a missing test in place until the milestone ends, in exchange for
never blocking a feature PR and for judging candidates by reading instead of by threshold.

## Re-evaluation conditions

- Two consecutive passes find nothing to fix: lengthen the cadence (every other milestone).
- Passes regularly exceed the budget: tighten the scope (changed hunks instead of changed files).
- similarity-rs, jscpd or another tool, measured on the same scope, finds clearly more real candidates:
  replace dupfind.
- Two passes with a stable dupfind threshold: consider C+ (report-only per PR) as its own decision.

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
2. **The driver script** (R6): scope from a milestone name, the tables of R5.
3. **The first real pass** on v0.2.15, with D1-D9 and G1-G4 from this pilot (Q3).
4. #921 and #924 as planned (v0.2.16); the pass picks them up when they land (R7).

## Open questions

- **Q1.** Budget unit: 20% of a milestone's PRs, or of agent time? (Recommendation: PRs; it is countable.)
- **Q2.** Scope by changed files (as piloted) or by changed hunks? Files surface old copies in touched files
  (D4-D9); hunks would miss a new copy of old code. (Recommendation: files, with the NEW column.)
- **Q3.** Should the pilot's fixes (D1-D4, D6-D9), D5's judgment, the `lsp_coordinator.rs` split and gaps
  G1-G4 be filed now into v0.2.15, or wait for the first real pass? (Recommendation: file now.)
- **Q4.** The `struct_excessive_bools` count (34) is high; should the pass judge every in-scope struct, or
  only new ones? (Recommendation: only structs the milestone added or grew.)

## Changes since review

Round 1 (independent review, NOT READY, 1 blocking):
- **Blocking:** "report-only + ratchet" contradicted D-076. The pass now adds no ratchet bucket; a bucket is a
  gate with its own `D-*` (Summary, R8, D-089, development-model.md).
- All 28 block pairs classified (9 candidates, 14 false-positive pairs); the R5 counts add up.
- The test-level table covers every library-code PR of the milestone (27 rows).
- Generated files excluded from the pilot scope (126 files, 69,991 lines; no other count changed); R2 names
  all three.
- Slice 1 names its merge-gate paths and the `fuzz/` precedent.
- Options C+ (report-only dupfind per PR) and dupfind as an external process added; jscpd and similarity-rs
  marked not measured.
- "Pre-approved" removed: D-076 makes a split a refactoring with its own issue.
- Template section names; a Guide-level explanation; the Scope recipe.
- Added at the maintainer's request: the Smell catalog (Fowler) and the history measurement (Tornhill);
  Mysterious Name is out of the pass, deferred to #2401.

## D-record draft

See D-089 in `spec/DECISIONS.md` (open).
