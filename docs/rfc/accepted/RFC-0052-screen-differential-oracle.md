---
doc: rfc
project: ruse
title: "RFC-0052: A screen differential oracle against pinned nvim"
summary: >
  Slice A of #2103 grounded each render golden in a hand-run nvim v0.13.0 capture. This RFC makes that
  comparison mechanical for layout cases: a stdlib Python harness runs pinned nvim headless per screen fixture,
  reads its grid with `screenstring()` and its caret with `win_screenpos()` + `winline()`/`wincol()`, and a
  Rust test compares ruse's `Headless::screen()` frame with it (window rows and the caret), under the
  known-divergence ratchet the parity corpora use. Records D-095 (decided 2026-12-21: confirmed by the
  maintainer as proposed).
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../operations/testing-and-benchmarks.md
  - ../../operations/governance-model.md
  - ../../design/render-and-frontends.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/parity/upstreams.yaml
---

# RFC-0052: A screen differential oracle against pinned nvim

- **Status:** accepted 2026-12-21 by the maintainer, as recorded in D-095 (confirmed as proposed after
  independent review round 1, READY)
- **Author(s):** author agent for #2103 slice B (Claude Opus 5.5), for the maintainer
- **Created:** 2026-12-21
- **Decision link:** [D-095](../../../spec/DECISIONS.md) (decided)
- **Issue:** #2103 item 1 (milestone v0.2.16). Slice A is #2572.
- **Kind:** a test kind inside the existing parity architecture (D-043 pins, D-088 nvim tracks the latest
  release, the known-divergence ratchet). No product code changes; nothing in the editor depends on it.
- **Written after the fact:** the implementation (`test/2103-screen-oracle`) was built and reviewed before this
  RFC; every claim below describes what is built and tested on that branch.

<!-- code-blocks: illustrative — the snippets show fixture and corpus shapes; the canonical home is the code
(tools/parity/screen_oracle.py, apps/tui/tests/screen_parity.rs), per D-038. -->

## Summary

- **Problem.** Render goldens (`tests/terminal-matrix/golden/`) pin what ruse paints, and slice A checked each
  one against nvim by hand. Nothing checks mechanically that a layout case still matches nvim, or catches a
  case nobody wrote a golden for.
- **Decision.** `tools/parity/screen_oracle.py` captures pinned nvim's window rows and caret per fixture into
  `tests/parity/screen/fixtures/corpus.yaml`; `apps/tui/tests/screen_parity.rs` replays each fixture through
  ruse's headless session and fails on any divergence not listed, with an open issue, in
  `tests/parity/screen/known-divergences.txt`, and on a listed fixture that now matches.
- **Result at acceptance.** 57 layout fixtures; 52 match nvim v0.13.0 cell for cell; 5 are listed (#634 twice,
  #2092, #2573, #2579).

## Motivation / Problem

The render path is deterministic (`paint_frame` into a `screen::Screen` cell grid, testing-and-benchmarks.md
§1.7), and `Headless::screen()` paints the frame the binary would paint. Slice A's grounding showed that nvim's
headless grid can be read the same way: `screenstring()` per cell after `:redraw!`, a wide glyph's right half
read as `""`, and the caret from `win_screenpos(0)` + `winline()`/`wincol()` (`screenpos()` gives a tab's first
cell, not where the caret is). Doing that by hand per golden does not scale and is not re-run on a repin.

## Decision

### Driving nvim: headless `screenstring()`, not `--embed`

| | headless `screenstring()` (chosen) | `nvim --embed` + `nvim_ui_attach(ext_linegrid)` |
| --- | --- | --- |
| Dependencies | none: stdlib Python (D-034) | a msgpack-RPC client; Python's stdlib has none (a hand-rolled decoder or a new dev dependency) |
| Read | the composited default grid after `:redraw!`, synchronously after the keys | the redraw stream; asynchronous, wait for `flush` |
| Size | `'columns'`/`'lines'` in the probe (resizable headless) | `nvim_ui_attach`, `nvim_ui_try_resize` |
| Caret | `win_screenpos(0)` + `winline()`/`wincol()` | `grid_cursor_goto` |

One fresh `nvim --headless -u NONE -i NONE -n -V1` per fixture, the probe run from `-c` (not `-l`, #2332) and
answering in a file of its own, as `oracle.py` does. The pin check and the binary choice are imported from
`tools/parity/oracle.py` (`read_pin`, `nvim_binary`, `nvim_version`, `assert_pin`). The feed contract (#1622) is
`oracle.py`'s: one batch `nvim_feedkeys(keys, 'xt')` by default, or `"feed": "typed"`, one key per event-loop turn.
Its Lua is copied as text, because `oracle.py` is not edited by this work; `tools/tests/test_screen_oracle.py`
compares the two copies' code (comments and blank lines stripped) and fails when they drift.

### What is compared

- Every screen row but the last two (ruse's bar and its message line; nvim's global status line and command
  line), trailing blanks trimmed, a wide glyph's right half left out; and the caret cell, 0-based.
- After each `resize` step of a fixture, the same again at the new size (`Headless::resize` on the ruse side).
- Not compared: the bar's text, colours and faces (#2574), menus, pickers, images, conceal, and every ruse-only
  feature.

### The normalisation

nvim runs with:

- `laststatus=3` (one bar and `─` dividers, as ruse) and `scrolloff=3` (ruse's default);
- `splitright splitbelow` (the side ruse opens a split on), until #634;
- a `'foldtext'` that paints ruse's summary `▸ N lines: text` (`folds::summary`), until #637, so a closed fold is
  compared by its row, its width, its fill and the `>` at a wide-glyph edge (`scr_fold_wide_edge`), not by its
  words.

A fixture's `set` runs in both editors: nvim's `:set`, ruse's `Headless::set_options`. An option ruse refuses
there is reported as a divergence, not skipped.

### The evidence rules (enforced by the oracle)

- A fixture is an object with `name`, `lines`, `size` `[cols, rows]` (at least 12 columns, nvim's E594, and 3
  rows), `keys`, and optionally `set` (one `:set` line, no `|`), `feed: "typed"` and `resize` steps.
- `set` may not change an option the normalisation holds (`ls`, `ch`, `so`, `spr`, `sb`, long names included).
- A fixture with a tab, in its lines or typed by its keys, sets `'tabstop'`: ruse ships 4 (`editor.tab_width`),
  nvim 8.
- The keys must end in Normal mode with no error message (`v:errmsg`) in nvim, or the fixture is refused: a
  fixture that errs is a typo, not evidence.
- Every fixture is captured under both feeds; a batch fixture whose typed frames differ, or a typed one whose
  batch frames are the same, is refused (#1622). This runs in `--generate` and in `--selftest`.
- `--selftest` reproduces frames known without the harness (identity, wrap, wide glyphs, the caret on a tab, a
  20|20 `:vsplit`, a resize, the fold summary, an erring fixture refused), checks determinism across runs and
  feeds, and captures every fixture fresh: one that differs from the committed corpus is reported as stale.
By convention (the header of `tools/parity/fixtures/screen/i2103.jsonl`; not enforced by the oracle):

- Split fixtures keep every window at least `'winwidth'` 20 columns wide, or the case would compare #634.
- No message the keys give grows over the windows, except in a fixture about that. The oracle cannot see a
  message: headless nvim writes its messages to stdout, not to its grid, and the bar and message rows are not
  compared. A ruse message that grows over the windows shows as a divergence in the window rows
  (`scr_shortmess_t_fewer_lines`, #2579: nvim cuts a message as wide as the screen in the middle under the default
  `'shortmess'` T, as a terminal probe shows; ruse grows it to a hit-enter prompt).

### Layout

```text
tools/parity/screen_oracle.py                   the harness (--selftest, --generate)
tools/parity/fixtures/screen/i<issue>.jsonl     fixture inputs, one JSON object per line
tests/parity/screen/fixtures/corpus.yaml        generated, JSON-as-YAML, the pin recorded
tests/parity/screen/known-divergences.txt       `name # #<issue>: what differs`
apps/tui/tests/screen_parity.rs                 the ratchet test (parity_ratchet/mod.rs)
```

A fixture input line, for example:

```json
{"name": "scr_vsplit", "lines": ["..."], "size": [41, 8], "keys": ":vsplit<CR>$"}
```

## Rejected approaches

- **`--embed` now.** The dependency and the asynchronous read above; it stays the upgrade path if face
  comparison outgrows `nvim__inspect_cell`.
- **Comparing the whole screen.** The bar is ruse-only (`[win n/m]`, the mode); nvim has its ruler and command
  line there.
- **nvim at its own `'foldtext'`.** Every fold row would be listed under #637, which would hide its width and fill.
- **Masking fold rows instead.** It needs both sides to find the fold rows; the `'foldtext'` normalisation
  compares more with no masking code.

## Impact

- **Files:** the five above, plus `tools/tests/test_screen_oracle.py` (the harness's pure parts and the drift
  guard), `spec/DECISIONS.md` (D-095), `spec/CONTEXT.md`, testing-and-benchmarks.md §1.7 and
  governance-model.md ("The seven layers", the change layer's differential-testing row).
- **Gov:** `gov parity_oracle` gains a `neovim screen` axis: the corpus's recorded pin must match
  `spec/parity/upstreams.yaml`, and `--selftest` runs when the pinned nvim is present.
- **CI:** PR CI runs no nvim; the corpus is committed and `screen_parity.rs` replays it in well under a second.
  `divergence_issues.py` picks the new list up through its existing glob, so a cited issue that closes is reported.
- **Recapture:** the weekly `.github/workflows/oracle.yml` is a merge-gate path, so its new steps (`--selftest`,
  `--generate`, `git diff --exit-code` on the screen corpus) go to the maintainer (#2575).
- **Boundaries:** none. The test reads `Headless`'s existing API; no product code changes.

## Divergences found and follow-ups

| Fixture | Issue | What differs |
| --- | --- | --- |
| `scr_split_odd_rows` | #634 | odd window rows: nvim (`splitbelow`) gives the odd row to the new window; ruse to the first |
| `scr_vsplit_then_split` | #634 | ruse has no layout tree: three full-width windows instead of a nested split |
| `scr_resize_rows` | #2092 | a window that grows: nvim keeps the cursor's relative row (`scroll_to_fraction`); ruse does not |
| `scr_showbreak_cpo_n` | #2573 | `:set cpo+=n` is not supported |
| `scr_shortmess_t_fewer_lines` | #2579 | a message as wide as the screen: nvim cuts it (`'shortmess'` T) and keeps the windows; ruse grows it over them to a hit-enter prompt |

Follow-ups: #2573 (`'cpoptions'` flag `n`), #2579 (`'shortmess'` T), #2574 (faces: a small group table through `nvim__inspect_cell`),
#2575 (the weekly recapture), #2576 (record ruse's shipped defaults that differ from nvim's: `ts=4`, `so=3`, the
split side). A shared `nvim_probe.py` for `oracle.py` and this harness is not planned: the drift test covers the
copied feed, and sharing the code would mean editing `oracle.py`.

## Re-evaluation conditions

- When faces are compared (#2574), or if `nvim__inspect_cell` proves lossy (then `--embed`).
- When #634 lands: drop `'splitright'`/`'splitbelow'` and the 20-column rule.
- When #637 lands: drop the `'foldtext'` normalisation.
- On each nvim repin (D-088), as for the vim corpus: `--selftest` reports every fixture whose frame changed.
