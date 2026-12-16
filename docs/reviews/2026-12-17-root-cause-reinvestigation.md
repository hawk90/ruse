---
doc: review-2026-12-17-root-cause-reinvestigation
project: ruse
title: "Root causes of defects, re-investigated on five independent axes (2026-12-17)"
summary: >
  A second, blind root-cause study of ruse's defects, done on five axes by separate agents (code quality,
  mutation testing, design, defect density, harness) and then synthesised and re-checked against git and
  GitHub. Verdict: the code is not "AI slop"; the largest share of fixes is the cost of the parity and
  terminal/OS bar; the root that turns that bar and the design's duplicated rules into defects is the
  process (verification that lagged generation, reproducer- and file-scoped briefs, a review loop that
  creates, defers and cannot measure defects under heavy machine load). Compares the result with the
  2026-12-15 study and ranks changes to ai-failure-modes.md, RFC-0049 and the harness.
audience: [maintainers, contributors, llm-agents]
status: final
related:
  - 2026-12-15-fix-root-causes.md
  - ../contributing/ai-failure-modes.md
  - ../contributing/ai-assisted-development.md
  - ../rfc/accepted/RFC-0049-invariant-choke-points.md
  - ../invariants/reference-invariants.md
---

> **Point-in-time report.** Not updated after merge. Working data (CSV, scripts, mutant logs) was kept
> outside the repository; the tables below are its totals. HEAD for every measurement: `b2ad0270`.

# Root causes of defects, re-investigated (2026-12-17)

## Summary

- **Not AI slop.** 16 randomly stratified files: 6.8 instances per KLOC (6.2 minor) and 0.68 material
  issues per KLOC, at or below a careful-human baseline; no `unwrap` debt, no speculative abstraction, no
  no-op tests. Mutation testing found 0 dead or cosmetic survivors in 49. Complexity proxies do not predict
  fix density (partial ρ −0.11 to −0.17 after size). Confidence: moderate; the human baseline is a
  judgement.
- **The bar is the largest share of fix volume** (nvim/Emacs parity and VT/POSIX semantics): about half of
  product fixes on two independent classifications. It is the input, not the defect mechanism.
- **Design explains roughly 20-30% of product fixes**, concentrated in render, LSP and terminal: one rule or
  one piece of state at several sites (cell width at ≥5 sites; wide-glyph pairing in two grids; last search
  pattern in four copies), a `Session` hub of 82 fields that holds key decoding and a command-rewrite chain
  bypassed by 46 direct `ed.run` calls, and ordering protocols kept as statement order. Confidence: moderate
  (single raters; two raters agreed on 2 of 7 shared commits).
- **The root is the process (inferred).** Generation outran verification (452 commits in August; 232 bug issues filed on
  a single audit day, 2026-11-01). Briefs scoped to a reproducer or fenced by file (9 of 17 sampled briefs
  never ask for other sites; 38 of 114 fence files off). Review is the strongest layer (42 of 66 changes fail
  their first review) but it also produces defects: 11 of 19 later-round findings are regressions made by
  the previous round's fix, and 5 of 8 traced escapes were flagged-low or deferred findings (3 of them have
  already returned as bugs).
- **"A rule implemented at several sites" is both**: its state is a design defect (no single owner, no
  choke point), its genesis and persistence are a process defect (a second site was added, or a fix landed
  at one site, without anyone asking where else the rule lives). The design fix stops new sites; the
  process fix stops the next one being written before the design fix lands.
- **Machine load is a cross-cutting harness defect**: median load ~87 on 12 cores (219 readings), perf
  baselines had to be marked provisional (#2346), and briefs forbid full test runs. Separately, 5.5% of
  mutant "kills" were PTY timing flakes even at load 8-10, so the suite's timing tests are fragile before
  any oversubscription.
- **What does not hold**: the 2026-12-15 figure "108 (35%) from unenforced invariants" should not be read
  as the share choke points would remove (RFC-0049's own inventory: ~44, 14%); "review found 4% of
  fixes" as evidence that review misses classes (pre-merge findings are invisible to git); any effect of
  the model switch (fully confounded with period).

## Method

| Axis | Question | Population and sample | Rater |
| --- | --- | --- | --- |
| 1 Code quality | Is the code sloppy? | 425 non-test `.rs` files; 16 drawn by fix-density stratum × size, seed 20261217; read in full | 1 |
| 2 Mutants | Do tests constrain the code? | `cargo mutants` 27.1.0 on 5 files (top and bottom by `fix(` count, 300-1500 lines); 278 mutants, all 56 survivors classified | 1 |
| 3 Design | Do boundaries hold; where is truth duplicated? | Boundary scans (`ruse arch deps`); 359 fix commits, every 6th (n=60) plus hotspot sets (23+35+27+15) | 1 |
| 4 Density | Where do defects concentrate; what predicts them? | 359 fix commits, 482 files, 100 modules; `git blame -w -M -C` on 310 blamable fixes; 30 random fixes read in full | 1 |
| 5 Harness | What do brief, review, CI and gates catch or cause? | 66 review cycles Dec 11-14 (24 hand-classified), 114 author briefs (17 hand-coded), Actions runs Dec 12-14, 209 issues ≥ Dec 8 | 1 |

**Blindness and its breaches.** Axis agents and the synthesiser were told not to open the 2026-12-15 study,
ai-failure-modes.md, RFC-0049, D-089..D-091, the "Fix the rule" section, or agent memory. Breaches, all
disclosed by the agents:
- Every agent had `AGENTS.md` auto-loaded, which contains the "Fix the rule, not the reproducer" bullet.
- Axis 1 and the synthesiser also had the one-line memory index in context ("unenforced invariants +
  reproducer-scoped fixes").
- Axis 3 read `reference-invariants.md`, whose ladder and markers came from RFC-0049 (#2488).
- Axis 5 saw fragments of post-study briefs. Review cycles after 2026-12-14T14:57 UTC (C23, C24) were primed
  to look for missed sites; they are flagged and reported separately.
- Axis 4's mistake kind M3 ("one rule at several sites") resembles the bullet; weigh it with that in mind.

## Findings per axis

### Axis 1: code quality

- 40 instances in 5,851 non-test lines; 4 material (table in [Defects found in passing](#defects-found-in-passing)).
- Rates by fix-density stratum (none/low/mid/high): all instances 4.7 / 7.3 / 7.0 / 8.8 per KLOC; material
  counts 1 / 0 / 3 / 0 (0.67 / 0 / 1.76 / 0 per KLOC). Material issues do not rise with fix density; the high stratum (`log.rs`, `reap.rs`, `interrupt.rs`) is the cleanest.
- The visible agent signature is **comment density with delivery history** (12-35% of production lines; up
  to 39 issue references in one file) and **cross-module inconsistency** (E-codes as literals beside the
  `codes.rs` registry; `~`/`$HOME` expansion written 4+ times with different behaviour), the marks of many
  authors without an owner.
- 2 of 4 material issues were introduced by fix commits (d7dbf0bb #2327, 56e3a27a #1344): a local copy
  instead of reusing core, and an insertion that split a doc comment from its function. Weak (n=4).

### Axis 2: mutation testing

| File | `fix(` commits | Score (corrected) |
| --- | --- | --- |
| `crates/core/src/editor/mod.rs` (+ tui tests) | 58 | 0.97 |
| `apps/tui/src/input/mod.rs` | 42 | 0.87 (excl. equivalents) |
| `apps/tui/src/app/session.rs` | 72 | 0.63 (n=8) |
| `apps/tui/src/health.rs` | 0 | 0.96 |
| `apps/tui/src/app/session/emacs_files.rs` | 0 | 0.56 |

- No relation between fix count and test strength; both high-fix files are residues of split monoliths
  (`session.rs` 6,584 → 681 lines between a3b6faff and a4984ed9; `editor/mod.rs` 4,877 → 652).
- 46 of 49 non-equivalent survivors are test gaps; 27 sit in one Emacs-profile file whose flows
  (save-as inside `save-some-buffers`, `y-or-n-p` alternatives, `~` abbreviation) have no test. 0 are dead
  code. Gaps elsewhere are compound guards tested only all-true/all-false.
- The nvim parity oracle is the strongest constraint: it kills 3 of 4 core survivors that core unit tests miss.
- **9 of 164 tui "kills" (5.5%) were flakes** from timing-based PTY tests, at load 8-10 (`--jobs 3`), not
  under the lead sessions' load of ~87; all 7 re-run were missed.

### Axis 3: design

- The four stated boundaries hold and three are machine-checked (`ruse arch deps`). Defects do not come from
  boundary violations. The txn scan misses public untracked `Document` mutators (`document.rs:228`,
  `705-1051`; tracked as #2475).
- Duplicated truth with git evidence of one-site fixes: cell width (eeaa3c46 #1266 declared one model;
  then 20b83867 #2124, 1979c38c #2083, 0f3ec67a #2072); wide-glyph pairing (75f7cccf #1749 → b419bd4a #1806
  → e3cc93d1 #1824 in `term_grid`, then 7e71d068 #2061 in `screen.rs`, then 2b002376 #2122); last search
  pattern (f598aef5 #2062, f3e17ef8 #2161, 0db6be1f #2176; #2271 still open); headless vs binary loop (a4191f45 #1201, b2ad0270).
- `Session`: 82 fields, fan-out 46, about a quarter of `KeyCode` matching, 64 engine methods called 140
  times, undo grouping at ~14 sites. `dispatch_resolved` (`commands.rs:205`) has one caller.
- Ordering protocols: `Repaint` (#2491) and the lifecycle walker were added after fix clusters; `Stamped`
  exists but is not yet enforced (public fields, per-handler `admit`: rung E).
- **Spec drift**: features F-011, F-012, F-014, F-015, F-030, F-031, F-032 are `planned` though largely
  built (their epics #575, #578, #579, #594 are still open), and all 25 components carry an explicit
  `status: planned`. `spec-validate` checks `trace.verify` paths only for `done`, so built features are
  exempt; the PRD header (lines 15-17) allows missing paths for non-`done` items.
- Shares (even sample, n=51 product fixes): design 22%, parity 33%, terminal/OS 18%, code slip 27%
  (24% after V7 re-codes 7e71d068 and 7d44a4af as design).

### Axis 4: defect density

- Fixes/KLOC is uncorrelated with module size (ρ −0.03, n=100). Terminal/PTY modules run at 3-6× the large
  modules (`term_buffer` 38.9, `pty` 27.7, `term_grid` 20.2 per KLOC).
- Churn and feat count predict density after size (partial ρ +0.37, +0.32); branch tokens, branch density
  and nesting do not (−0.11, −0.17, −0.16).
- Fix-of-fix: 90 of 310 blamed fixes (29%) against 29% of production lines written by fixes: base rate. 6 of
  30 sampled are genuine. Median introduction-to-fix lag 20 days.
- 232 of 429 bug-labelled issues were created on 2026-11-01. The August build (286 feats) is the largest
  defect stock: 85 of its fixes landed in November.
- Random 30: missed case of a reference rule 10, simplified model or scale assumption 6, rule at several
  sites 4, ordering 2, own-algorithm edge 2, plain slip 2, platform 1, not a defect 3. Discovery: 11 found
  while fixing a neighbour, 6 profiling, 4 oracle, 3 audit, 3 review.
- Model trailer: August 452 commits (451 Opus 4.8, 1 "Opus 5", 3f17d819); October 10 Fable 5.1, 8 Opus 5.5,
  1 Opus 4.8 (effcf4aa); November-December 681 Opus 5.5 (689 Opus 5.5 in all). Model and period cannot be
  separated.

### Axis 5: harness

- First independent review: NOT READY 42 of 66 (64%). Round 1 of 24 hand-classified cycles: ~74 findings
  (COR 31, DOC 15, MS 10, TG 8). Later rounds: 19 findings, **RG 11, MS 6**.
- Escapes (8 traced): flagged-low or deferred 5. Three returned as bugs: E1 #2246 → #2253 → #2431; E4 #1018
  (nit ignored; same rule broken again at sibling sites) → #2446 → #2483 → #2491; E5 #2221 → #2361 → #2425. Two are deferred and still open:
  E7 #2322, E8 #2345. Missed 2, test written in review flaked on main 1 (`cancelled_held_requests_merge_the_changes_they_kept_apart`,
  run 49357499661, no issue).
- 30 issues filed Dec 8-16 say a review found them; 18 still open.
- CI, Dec 12-14: of 8 PR failures, 2 were real: one catch (a Unicode data bump, failing 2 runs, #2429); of 7 main failures, 3 were one
  flaky test that escaped review of #963 (#2403). No CI failure caught a defect a reviewed PR introduced.
  Governance gates (`pr check`, `classify`) caught metadata only (25 FAILs).
- Briefs: 74 of 114 have a premise check; 38 fence files off for parallel agents; ≥21 forbid full test runs
  for load; of 17 hand-coded pre-study fix briefs, 11 are case lists or reproducers and 9 never ask for other
  sites. The #2163 brief did ask, and review still found a missed site (#2292).
- Mutation checks in review began Dec 12 (19 of 51, then 9 of 16 briefs). They produce test-gap findings but
  surfaced none of the 6 MS or 11 RG later-round findings.

## Verification results

Re-checked by the synthesiser against git, `gh` and the raw data.

| # | Claim | Result | What was run |
| --- | --- | --- | --- |
| V1 | Wide-glyph rule fixed site by site, `screen.rs` 9 days after `term_grid` | **Confirmed** | `git log` on the 5 shas; #1749 closed #782 (Nov-1 audit, `term_grid` only); the sibling #2054 was filed 2026-12-06 |
| V2 | Six per-window fixes on 2026-12-07 show a retrofit | **Confirmed, reframed** | PR links: #2100, #2102 → #881; #2104 closes #2089 (perf, 12-06) and is the implementation of #1003; #2105 → #1003; #2114 → #2086 (12-06); #2137 → #2077 (12-06). 4 of 6 implement the Nov-1 audit issues #881 and #1003; #2114 and #2137 follow issues filed 12-06. One day's sweep of one single-window assumption, not repeated misses |
| V3 | 232 of 429 bug issues created 2026-11-01 | **Confirmed** | `gh issue list --state all` (429; 232 on 11-01, 45 on 11-03) |
| V4 | Model fully confounded with period | **Confirmed** | `git log --format=%(trailers)`: Aug 451 Opus 4.8 + 1 Opus 5; Oct 10 Fable 5.1 + 8 Opus 5.5 + 1 Opus 4.8; Nov-Dec 681 Opus 5.5 |
| V5 | PRD built features `planned`; verify check skipped | **Confirmed** | parsed `spec/PRD.yaml`: 18 `done`, 14 `planned` features; all 25 components explicit `status: planned` (lines 42-68). Known: #1028 (closed) raised both directions and closed with "keep the PRD done statuses", no action on the planned side; #923 (open, v0.2.17) tracks dangling verify paths; #2278 (open) the components. Missing verify paths for non-`done` items are allowed by the header |
| V6 | Later review rounds are mostly fix-introduced regressions | **Confirmed, concentrated** | recounted the 24-cycle table: RG 11, MS 6, DOC 1, TG 1. C22 (7 rounds) holds 3 RG + 5 MS, C24 (primed) 2 RG. Without both: RG 6 of 9 in 8 cycles; 7 of the 10 cycles with later-round findings contain an RG |
| V7 | Design shares: axis 3 22%, axis 4 40% | **Weakened; converge on ~25%** | re-read 10 of axis 4's sample: #1236, #1295, #1887 are perf/scale fixes, #1980 is an RFC slice typed `fix`, so design ≈ 8/30. Axis 3 codes 7e71d068 and 7d44a4af as C though its own §2 cites them as duplicated truth: corrected 13/51 (25%); 14/51 if 2cb421c7 is coded design as axis 4 does. Of 7 commits both raters coded (6 in the even sample: af07f945, a24c9a50, 8edccf1d, 2cb421c7, 6a720f1d, f35f6924; plus 8f535995), they agree on 2 (af07f945, a24c9a50): 2 of 7 shared commits (2 of 6 in the even sample) |
| V8 | Churn and feats predict density; complexity does not | **Complexity confirmed; churn weakened** | re-ran Spearman on `files.csv`: all files (n=482) partial ρ(fix, churn \| LOC) 0.37, feat 0.32. Excluding split residues (lines added/LOC ≥ 4) and ploc < 50, n=378: 0.30, 0.23. Files born after 11-01 with ploc ≥ 50, n=308: 0.20, 0.08. Branch and depth stay ≤ 0 throughout |
| V9 | 64% fail the first review | **Confirmed** | recounted first verdicts: NR 42, R 23, unknown 1 |
| V10 | Machine heavily oversubscribed | **Confirmed** | grep of load averages in the three lead transcripts: n=219, median 87, p90 246, max 361; `hw.ncpu` 12 |
| V11 | `cword` duplicates core with different classes | **Confirmed (structure)** | `completion.rs:795-813` uses `is_alphanumeric() \|\| '_'`; core `workspace/queries.rs:87` delegates to the nvim-verified `motion::cword_under_cursor`. nvim result not re-run |
| V12 | ~48 direct `ed.run` bypass the rewrite chain | **Confirmed (46 in 13 files)** | grep in `app/session*`, tests excluded; 1 caller of `dispatch_resolved`. Not every bypass is a defect |
| V13 | August shipped with little verification | **Weakened** | 36 of 286 August feats mention the oracle (12.6%), against 19 of 91 since November (21%): verification existed but was narrow |

## Conclusion

**Weights.** The categories overlap and do not sum to 100%: a parity fix (the bar) can also be a missed
site (process) or a duplicated rule (design). The measured rows are proximate classes of product fixes from
the fix-commit classifications; the process row is not a fix class and is not measured as a share.

| Cause | Weight | Confidence | Root or symptom |
| --- | --- | --- | --- |
| Domain bar: parity breadth, VT/xterm, POSIX process semantics | 40-50% of fixes (axis 3 P+T 51%; axis 4 M1+M5 37%) | Strong | Input. Becomes a defect through the process (behaviour never ported, found months later) |
| Design: duplicated truth, `Session` hub, implicit protocols, single-window model | 20-30% (V7) | Moderate | Co-root in render, LSP, terminal; elsewhere the accumulated product of the process |
| Code-level slips | 10-25% (axis 4 13%; axis 3 24-27%) | Moderate | Ordinary bugs, not slop-shaped |
| "AI slop" (bloat, defensive noise, speculative abstraction) | ~0-5% | Moderate-strong | Not a cause |
| Process / harness | Not a fix class; inferred, not measured, as the mechanism behind most of the bar's and design's defects (late verification, one-site fixes) and directly measured only inside the review loop (RG 11/19, 5/8 escapes) | Low-moderate | **Root** (inferred) |

**Why process is the root.**
1. The defect stock is mostly August code verified narrowly and audited in bulk three months later (V3,
   V13; axis 4's introduction × fix month table).
2. Duplicated rules were not designed in: they accreted when a second site was written or a fix landed at
   one site (the `cword` copy was introduced by a fix; #1823 → #1864; #1749 → #2061). Briefs make this
   likely: they are reproducer-scoped and file-fenced.
3. The review loop creates defects (RG 11 of 19), defers real ones (5 of 8 escapes) and runs under
   about 7× oversubscription (median load ~87 on 12 cores) that makes perf baselines untrustworthy
   and pushes briefs to forbid full test runs; timing tests flake even at load 8-10.

**"A rule at several sites" is both.** The state is a design defect: no type or entry point owns the rule.
The cause is a process defect: nothing at authoring or review time asks for the other sites. Design-only
remedies (choke points) stop the rule from being broken again but cover ~14% of fixes; process-only remedies
have no proof that a site is not missed (#2163 asked and still missed one). Both are needed.

**What the evidence does not support.**
- That code-generation quality is the main cause, or that complex code is where defects are.
- That the model switch changed the defect rate, or that injection per change is falling (weak, censored,
  confounded with detection intensity).
- That CI or governance gates catch code defects today (none in the window).
- Precise cause shares: inter-rater agreement was 2 of 7 shared commits (2 of 6 in the even sample).
- That hub-file fix density (per KLOC) measures today's code: split residues inherit pre-split history.
- That parallel merges lose code (an audit of the mechanical v0.2.13 resolutions found none).
- That reviewer false positives are a material cost (little evidence; weak search).

## Comparison with the 2026-12-15 study

| Topic | 2026-12-15 | This study | Change |
| --- | --- | --- | --- |
| Code quality | Not the main problem | Same, on independent measures (V8, mutants) | Agree |
| The bar | 139/286 (49%) | 40-50% | Agree |
| Unenforced invariants | 108 (35%), rank 1, DESIGN (and PROCESS) | Design 20-30%; choke points stop ~44 (14%) by RFC-0049's own count; axis 3's sequence count 13-15% | Differ in size |
| Feature-first shared model | ~70 fixes, six clusters | Confirmed (V1); the multi-window cluster was one sweep (V2) | Agree, nuance |
| Duplicated logic | "Real but small, 3 fixes" | 12 duplicate-truth sites; 5 with git histories of one-site fixes (width, wide-glyph, last search, per-window, child teardown); 2 since unified (e306c1be, 5f5005ad) | Differ: same mechanism as D2 |
| Reproducer-scoped fixes | Agent behaviour, 15% fix-on-fix | Fix-on-fix at base rate (29%/29%), 6/30 genuine; **the brief itself narrows scope** | Agree on effect, differ on locus |
| Review | Found 4% of fixes; misses classes | Strongest layer (64% NOT READY); creates RG and defers findings | Differ: 4% is a git-visibility artifact |
| Flakiness, CI, env | "Not a problem" (8% of fixes) | Not a fix-count driver, but corrupts gate signals (5.5% flaky mutant kills at load 8-10; #2346 at load ~200) | Differ |
| Hub density | `editor/mod` 84, `input/mod` 42 per KLOC | Inflated by split history (V8) | Differ |
| Spec drift | "Overclaiming" (claims ahead of the code) | Also claims behind code: built features `planned`, exempt from the verify check | Extends |
| Machine load, deferral, fix rounds | Not covered | Measured harness defects | New |

### Changes to `docs/contributing/ai-failure-modes.md`

1. **Overview table, row D1, "Fixes explained"**: keep "108 (35%)" as the class count but add that it should
   not be read as the share choke points would remove: "a choke point would have stopped ~44 (14%)
   (RFC-0049 inventory); second study 13-15%".
2. **P3 Evidence** (where #2100 is cited; the 12-15 study's D2 table cites #2100 → #2137 → #2198):
   note that 4 of the 6 per-window fixes of 12-07 implement the Nov-1 audit issues #881 and #1003 and #2114,
   #2137 follow issues filed 12-06: one day's sweep, not repeated misses. **D2 Evidence**: keep the child and
   cell chains (confirmed); add the width model (#1266 → #2072, #2083, #2124).
3. **P1 What and Evidence**: add "the brief itself": 9 of 17 sampled briefs never ask for other sites;
   38 of 114 fence files off for parallel agents; "minimal"/"focused" in 14. Countermeasure: rule-first briefs
   (see below).
4. **P6**: replace the "4% of fixes" evidence (pre-merge findings never reach git) with the measured loop:
   64% NOT READY, ~3 findings per first review, misses concentrated in MS and flagged-low findings.
5. **New entries**: P7 "Fix rounds introduce regressions" (11 of 19); P8 "Deferred or low-rated review
   findings return as bugs" (5 of 8 escapes; 18 of 30 review-found issues open); P9 "Machine load corrupts
   test and perf signal" (median load 87 on 12 cores; #2346; separately 5.5% flaky mutant kills at load 8-10; ≥21 briefs forbid full runs);
   P10 "Generation outruns verification" (452 August commits; 232 issues on 11-01), or fold it into P3.
6. **"What is not a problem"**: drop "Duplicated logic: real but small" (it contradicts D2); qualify "Tests,
   CI…: 8%" with the gate-signal effect and the untracked main flake; qualify the hub-density bullet with the
   split-history caveat.
7. **Open questions**: record that a second classification was done: design 20-30% against 35-38%, and two
   raters agreed on 2 of 7 shared commits (2 of 6 in the even sample); "is fresh code getting better" stays open (censored, confounded).

### Changes to RFC-0049

1. **Summary and Motivation, first bullet**: state the expected benefit as the inventory's own total (~44
   fixes stopped, 14%), and call 108 a class label, not the share the choke points address.
2. **Inventory, new recurring rule**: the frontend command path (`dispatch_resolved` vs 46 direct `ed.run`
   in 13 files; special registers synced only on one path, 0db6be1f #2176 and the open #2271; `.` re-implementing fold and
   indent steps, `keys.rs:819-846`). Either a row of its own or a scope extension of INV-KEY-ROUTE.
3. **Inventory, INV-CELL or a new width row**: the width model sits at ≥5 sites (`cells.rs`,
   `range.rs::cluster_cells`, `input/display_opts.rs`, `term_grid`, stale `pos.rs:108 byte_to_cell`);
   #2072, #2083, #2124 are listed under INV-CELL's "Not". A one-width-model row would stop them.
4. **R7 Process rule**: add a brief-side clause: the brief states the rule and its scope, and a file fence
   never excludes a site of the rule (the author lists fenced sites and the lead resolves them).
5. **Re-evaluation conditions**: the next study counts "fixes stopped" with two raters on a shared sample.
6. **R6 Order**: no change; INV-CHILD first is supported (#1823 → #1864, axis 4 sample).

## Recommended changes, ranked by expected defect reduction per cost

| Rank | Change | Targets (evidence) | Cost | Verdict |
| --- | --- | --- | --- | --- |
| 1 | **(b) Rule-first briefs**: the lead states the rule and its scope; the author first lists all sites (grep/type), fenced ones included, before editing; the reviewer checks the list | MS 10/74 R1 + 6/19 later; M3 4/30; fix-of-fix 6/30; #1749 → #2061; #1823 → #1864 | Near zero | Adopt. Not sufficient alone (#2163) |
| 2 | **Severity and deferral policy**: a correctness finding rated Low or "suspected, not tested" gets a probe before READY; a deferral needs an issue in the current or next milestone and a line in the PR | 5 of 8 escapes; 3 returned as bugs (E1, E4, E5), 2 deferred and open (E7, E8) | Low | Adopt |
| 3 | **Machine load cap**: a global limit on concurrent cargo build/test (e.g. 2 agents; `CARGO_BUILD_JOBS`), so fix rounds can run the full suite | RG 11/19 under no-full-run briefs; median load ~87; #2346; #2297. (The 5.5% flaky kills occurred at load 8-10, so a cap alone does not fix timing tests; see 5) | Low-medium | Adopt; prerequisite for 4, 6 and 9 |
| 4 | **Fix-round discipline**: each round's fix runs the affected suites, and the re-review reads the whole diff, not the delta | RG 11/19 | Low | Adopt with 3 |
| 5 | **Flaky-test policy**: any red test on `main` gets an issue in the same session; a re-run is not a pass; quarantine needs an issue; #918 (open since 11-01, v0.2.22) moves up | E6 has no issue; E3 failed 6 runs before #2403 | Low | Adopt |
| 6 | **(c) Per-round review log**: one structured record per round (finding, kind COR/MS/RG/TG/DOC, severity, fixed/deferred#) in the PR body or a JSONL | Studies cannot see reviews (4% artifact; axis 5 had to mine transcripts); deferrals invisible | Low | Adopt; it is the measurement for 1, 2, 4 |
| 7 | **Port the reference rule, not the reproducer**, with a fixture matrix per ported nvim function at authoring time | M1 10/30, the largest mistake kind; V13 | Medium | Adopt for parity work |
| 8 | **RFC-0049 choke points** (under way) | ~44 fixes (14%) | Medium-high | Continue; add rows 2-3 above |
| 9 | **(a) `cargo mutants --in-diff`** | TG 8/74; 46/49 survivors are test gaps | High runtime (6-50 min per file, 63 min for the three tui files, at load 8-10); 5.5% flaky kills even at that load; a kill-rate threshold is a count gate under D-076 | Report-only, core crate first, after rank 3. Not a blocking gate: it found none of the 17 MS/RG findings and cannot see untouched code (the `emacs_files.rs` gaps) |
| 10 | **PRD status sync**: features largely built but `planned` move to `active`; the verify-path check covers `active` (with #923) | V5 | Low | Adopt; small direct effect, removes false assurance |

## Defects found in passing

| Defect | Evidence | Issue |
| --- | --- | --- |
| `expand()` skips `used` chars where `used` is bytes: `${é}xyz` → `Vyz` | `apps/tui/src/persist/backup.rs:537-558`; reproduced standalone; from 27b701e3 (#1285) | None found |
| Snippet `TM_CURRENT_WORD` uses its own `cword` (`is_alphanumeric`), not core's Vim classes: `API를` vs nvim `API` | `apps/tui/src/app/lsp_coordinator/completion.rs:795-813`; from d7dbf0bb (#2327) | None found |
| `with_write_opts` drops `Err(UnknownEncoding)`; correct only while callers call `enc_opt()` first | `apps/tui/src/app/file_cmds/opts.rs:48-54` | None found |
| Rustdoc of `info_status` sits on `writes_final_newline` | `apps/tui/src/app/session/commands.rs:656-662`; 56e3a27a (#1344) | None found |
| `pos.rs::byte_to_cell` is public, unused in production, and its doc says the renderer uses it | `crates/core/src/pos.rs:103-108` | None found |
| Test added in review flaked on main (`Option::unwrap()` on `None`, `client.rs:1723`) | `cancelled_held_requests_merge_the_changes_they_kept_apart`, run 49357499661 at 3fe208ee | None found |
| 4 Emacs PTY tests fail deterministically when `TMPDIR` is long (prompt wraps in 80 columns) | `pty_emacs_files::query_about_changed_file_off_only_tells` and 3 others | None found |
| Test runs leave ~100 `ruse-*` scratch dirs in `TMPDIR` | axis 2 baseline | #2202 (open, v0.2.16) |
| Untested: Emacs profile `autoread` off; save-as inside `save-some-buffers`; `y-or-n-p` alternatives | surviving mutants `session.rs:411-414`, `emacs_files.rs:361,428,285-288` | None found |
| Largely built features `planned`, so exempt from the verify-path check (allowed by the PRD header for non-`done`) | `spec/PRD.yaml` | #1028 (closed, no action on the planned side); #923 (verify paths); #2278 (components) |
| `Document` public untracked mutators not covered by the txn scan | `crates/core/src/document.rs:228`, `705-1051` | #2475 |
| Ex commands that search leave the `"/` register stale (same rule as 0db6be1f #2176) | `cmdline_ctx.rs:108` sync on one path | #2271 (open, v0.2.20) |
| `terminals_stale` in neither `forget_buffer` nor `assert_no_retired_ids` (self-prunes) | `session.rs`, `lifecycle.rs:50,73`, `term_normal.rs:42` | None found; low severity |

## Limits

- Every classification is single-rater; the two raters who overlapped agreed on 2 of 7 shared commits (2 of 6
  in the even sample). Shares are ±10 points at best.
- Axis 1 drew 15 of 16 files from `apps/tui`; axis 2 ran 5 files under load 8-10; axis 5's CI window is about
  4 days and its hand sample 24 cycles, 2 of them primed.
- Fix counts by path inherit pre-split history; renames were followed, splits were not.
- Model, period, detection intensity and the 11-01 audit are confounded; no rate-over-time claim is strong.
- Blindness was partial (see Method). The synthesiser's own V7 re-rating was done after reading both
  classifications, so it is not independent either.
- No nvim run was repeated; nvim results quoted from axis reports.
