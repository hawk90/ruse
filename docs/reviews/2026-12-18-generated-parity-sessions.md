---
doc: review-2026-12-18-generated-parity-sessions
project: ruse
title: "Generated key sessions against the pinned nvim: divergence yield (2026-12-18)"
summary: >
  Spike #2505. Seeded, generated Vim key sessions over commands ruse implements were captured with the
  pinned nvim 0.13.0 oracle and replayed through ruse's real key path. About 1 session in 7 diverges on
  text, cursor, a register, the error or the mode. After shrinking and hand triage, the first 1,000
  sessions hold 20 mechanisms that neither the hand-written corpus nor the known-divergence list covers,
  and sessions 1,001-5,000 add 5 more. The yield is high enough to make generation a standing check
  (#904): a nightly job that publishes a report keyed by mechanism now, a replayed generated corpus as
  the PR gate once the large mechanisms are fixed. The mechanisms are filed as #2512-#2521.
audience: [maintainers, contributors, llm-agents]
status: final
related:
  - 2026-12-17-root-cause-reinvestigation.md
  - ../../tests/parity/vim/known-divergences.txt
  - ../../tools/parity/gen_sessions.py
---

> **Point-in-time report.** Not updated after merge. Working data (scratch corpora, reports, shrink rounds,
> the triage rules) was kept outside the repository; the tables below are its totals. HEAD for every
> measurement: `171f14a3` plus the spike's tool (`9d964d53`). Oracle: nvim v0.13.0 (pin
> `16d7f0183c82`).

# Generated key sessions against the pinned nvim (2026-12-18)

## Summary

- **The hypothesis holds.** Generated sessions find divergences the hand-written corpus (5,921 fixtures)
  and `known-divergences.txt` do not. In the first 1,000 sessions (seed 2505, grammar `g1`), 144 diverge on
  a core observable (text, cursor, `""`, `"0`, emsg, mode) and 314 more only on marks or numbered
  registers. Hand triage of the shrunk sessions gives **20 new mechanisms**, 4 known ones, 1 known rule
  at new sites, 2 oracle artifacts, 1 group related to open issues, and 2 more real divergences that the
  harness's own setup exposes.
- **Most of the yield is in a few large mechanisms.** Visual `H`/`M`/`L` do not move (31 sessions in
  1,000), Visual `p`/`P` with an empty register raise no E353 (25), and the change marks after an
  operator that changes nothing (65). The tail is long: 8 of the 20 appear one to three times.
- **The rate is stable and the mechanisms saturate slowly.** Over 5,000 sessions the divergence rate per
  1,000 is 458-483 (all observables) and 127-154 (core) in every block of 1,000. The core rate includes
  H1 (28 of the 717 core sessions, 3-6 per 1,000); without it, 138 per 1,000. Sessions 1,001-5,000
  (1,921 more divergent sessions, all shrunk) add 5 mechanisms, each reached 2-9 times in 5,000; 16 core
  and 100 mark-only sessions of the 5,000 are not triaged.
- **Cost is low.** Oracle capture takes 65-70 s per 1,000 sessions (8 nvim processes in parallel), replay
  through ruse about 1 s per 1,000, and shrinking 1.7-1.9 s per divergent session. No session in 5,000
  panicked or hung ruse.
- **Recommendation for #904:** a nightly generated-session job, not a PR gate yet (see
  [Recommendation](#recommendation-for-904)).

## Method

| Step | What | Where |
| --- | --- | --- |
| Generate | Seeded sessions of 2-8 units from a grammar (below), each ending in `<Esc>`; buffers of 1-6 lines | `tools/parity/gen_sessions.py gen` |
| Capture | `oracle.run_neovim` per session (one nvim process; the `failed` probe is skipped, it is not compared) | `gen_sessions.py capture` |
| Replay | An ignored test reads the scratch corpus from `RUSE_PARITY_CORPUS` and writes every fixture's diffs to `RUSE_PARITY_REPORT`, through the same `fixture_diffs` as `parity_ruse_vs_neovim_oracle` | `parity_generated_corpus_report` in `apps/tui/tests/parity_compare.rs` |
| Shrink | Round 0: the shortest unit prefix that still diverges; then greedy rounds dropping one unit, one line or one count, then one word of a line, keeping a candidate only if its signature is unchanged; at most 24 rounds | `gen_sessions.py shrink` |
| Bucket | Signature = the differing fields (core fields if any, else marks/registers) x the kind of the last unit | `gen_sessions.py buckets` |
| Triage | Hand rules over the shrunk sessions, each backed by a probe (below) | scratch, not committed |

Session setup, both sides:

- **Disk sessions.** Each session edits its lines as a file (`disk`, #2187), so `u` starts from an empty
  undo history on both sides and no setup leaves `.`, `'^` or an undo entry behind.
- **nvim's factory tab options** (`set tabstop=8 shiftwidth=8 noexpandtab`) on both sides; ruse ships
  `ts=4 sw=4 et`. A first run without this setup had 257 core divergences per 1,000 instead of 144, the
  difference being `>`/`<`/`=` and tab columns: option defaults, not the editing language. The spike
  sets these on ruse *after* the file visit, while the committed corpus aligns nvim to ruse's defaults
  instead; the late `:set` is what exposes H1 (the column kept from the visit is not recomputed). A later
  grammar should set options before the visit, and keep H1 as its own fixture.
- **Observed:** text, cursor, `""`, `"0`, emsg, mode on every session, and marks, `"1`-`"9`/`"-` and the
  Visual area (`observe: marks, regs, visual`).
- **Dropped before counting:** nvim's `:edit` sets `'[`/`']` over the lines read (probed:
  `nvim -u NONE f.txt` gives `'[` = 1,0 and `']` = last line); ruse's visit sets neither. A session whose
  only diffs are those two marks (87 in 1,000) is not counted; the divergence itself is listed as a new
  mechanism below.

Reproduce (scratch directory of your choice):

```sh
python3 tools/parity/gen_sessions.py gen --seed 2505 --count 1000 --out $D/s.jsonl
python3 tools/parity/gen_sessions.py capture $D/s.jsonl $D/c.json --jobs 8
python3 tools/parity/gen_sessions.py replay $D/c.json $D/r.json
python3 tools/parity/gen_sessions.py shrink $D/c.json $D/r.json $D/shrunk.json --jobs 8
python3 tools/parity/gen_sessions.py buckets $D/shrunk.json
```

`gen` is deterministic: the same seed and count write byte-identical sessions, and the first 1,000 of a
5,000-session run are the 1,000-session run.

## Command surface (grammar `g1`)

Taken from three sources: the Vim engine's key handling (`apps/tui/src/input/feed_normal/`,
`input/operator.rs`, `input/ex_table.rs`), the census (`spec/parity/inventory/neovim/mode_key.yaml`: its
`unsupported` items are excluded; `deferred` there means classification deferred, not unimplemented), and
the committed corpus, which exercises every family below (substring counts over its 5,921 fixtures, e.g.
`dd` 155, `gv` 36, `<C-a>` 90, `:s/` 166, `norm` 171). `scenario_classes.py` and `known-divergences.txt`
were read for the families the corpus already checks. Nothing ruse reports as unimplemented (E492, a
refused `:set`) is in the grammar.

| Family | Generated |
| --- | --- |
| Motions | `h j k l w b e W B E ge gE 0 ^ $ _ gg G + - { } ( ) % \| H M L <CR> <BS> <Space>`, `f t F T` + char; optional count |
| Operators | `d c y < > gu gU g~ =` over a motion (with an inner count), a text object or a mark (`'a`, `` `a ``); optional register and count |
| Doubled | `dd cc yy >> << guu gUU g~~ ==` |
| Text objects | `iw aw iW aW is as ip ap i( a( i) a) ib ab i{ a{ i} a} iB aB i[ a[ i] a] i< a< i> a> i" a" i' a' i` a` it at` |
| Simple changes | `x X D C S s ~ J gJ p P Y gp gP r{c}` |
| Insert | `i a I A o O gI` + a short run (ASCII, a space, CJK, a combining mark, `<BS>`, `<C-w>`, `<CR>`, `<C-u>`) + `<Esc>` |
| Repeat, undo | `.` (with a count), `u`, `<C-r>`, `U` |
| Marks | `ma mb mc`, `'a`, `` `a `` |
| Visual | `v V <C-v>` + 1-3 motions or a text object, then `d x y c < > ~ u U J gJ r p P D X Y C S R o <Esc>`, block `I A $A`; optional register |
| Search | `/w<CR> ?w<CR> n N * #` |
| Numbers | `<C-a> <C-x>` with a count |
| Ex | `:s` (patterns incl. `\w\+`, `^`, `$`, `&`, `\U&`), `:d`, `:m`, `:t`, `:j`, `:>`, `:<`, `:y`, `:normal[!]` with ranges `N`, `N,M`, `%`, `.,+1`, `$` (numbers may pass the end) |

Never generated: `ZZ ZQ :q Q gQ q: ! K <C-z> <C-]>`, macros (`q`, `@`), `:g`, shell, file and window
commands. Buffers: 1-6 lines of ASCII words, punctuation, blank and empty lines, leading spaces and tabs,
wide characters (CJK, Hangul, fullwidth) and combining marks (U+0301, U+0303, U+0308).

One grammar quirk: a count followed by the motion `0` reads as one number (`2` + `0` = `20`), so a few
sessions carry counts the grammar did not choose. They are valid Vim input and were kept.

## Results

### Rates

| Sessions | Divergent (any observable) | Core observable | Only `'[ ']` after `:edit` (dropped) | Panics / timeouts |
| --- | --- | --- | --- | --- |
| 1-1,000 | 458 | 144 | 87 | 0 |
| 1,001-2,000 | 482 | 140 | 70 | 0 |
| 2,001-3,000 | 482 | 152 | 76 | 0 |
| 3,001-4,000 | 474 | 127 | 80 | 0 |
| 4,001-5,000 | 483 | 154 | 96 | 0 |
| **5,000** | **2,379 (476 / 1,000)** | **717 (143 / 1,000)** | 409 | 0 |

### Buckets (1,000 sessions, fully shrunk and triaged)

The mechanical signature (fields x last unit kind) gives 209 distinct buckets for the 458 divergent
sessions; most are the same mechanism reached through a different last command. Triage merges them into
mechanisms. Every core session is classified; 11 of 314 mark-only sessions are not.

| Class | Mechanisms | Sessions (core / marks-only) |
| --- | --- | --- |
| New | 20 | 119 / 112 |
| Known (open issue or known-divergence entry) | 4 | 19 / 36 |
| Known rule, new sites (#1665) | 1 | 0 / 52 |
| Related to open issues, not probed one by one (#1646, #1649) | 1 | 0 / 19 |
| Oracle artifact | 2 | 1 / 84 |
| Harness-exposed (real, reached only through the session's `:set`) | 1 | 5 / 0 |
| Not triaged | - | 0 / 11 |

A session counts for mechanism 1 only when removing its `H`/`M`/`L` changes nvim's core result; in the
others (11 of the first 1,000, 44 of the next 4,000) `H`/`M`/`L` is a no-op there, and the session was
re-replayed without it and classified on what remains (most are mechanisms 2, 11, 12 or a `'<`/`'>`
diff).

Per 1,000 sessions: **119 sessions hit a new mechanism on a core observable**, 231 on any observable.
The harness-exposed mechanisms (H1, H2 below) are counted apart: H1 is reached only through the session's
`:set`, H2 only in the sessions dropped before counting.

### Saturation (5,000 sessions)

All 2,379 divergent sessions of the 5,000 were shrunk (the 1,921 of sessions 1,001-5,000 in 3,321 s) and
classified with the same rules, extended for the 5 mechanisms found after session 1,000.

| Sessions | Mechanism classes seen (new, known, artifact, related, harness-exposed) |
| --- | --- |
| 1,000 | 30 |
| 2,000 | 33 |
| 3,000 | 34 |
| 4,000 | 34 |
| 5,000 | 35 |

| Class, 5,000 sessions | Core sessions | Mark-only sessions |
| --- | --- | --- |
| New | 567 (113 / 1,000) | 526 |
| Known | 105 | 416 (#1665 rule 225, #1961 181, #1657 10) |
| Related (#1646, #1649) | 0 | 130 |
| Oracle artifact | 1 | 490 |
| Harness-exposed (H1) | 28 | 0 |
| Not triaged | 16 | 100 |

Mechanism 1 over 5,000: 133 core and 3 mark-only sessions.

The 5 mechanisms found after session 1,000 first appear at sessions 1,216, 1,363, 1,930, 2,053 and 4,302,
and none is reached more than 9 times in 5,000. A 1,000-session run finds the mechanisms that matter
most; each further 1,000 finds about one rare one.

### Known

| Mechanism | Sessions | Reference |
| --- | --- | --- |
| `u`/`<C-r>` restore the cursor to where it was (nvim 0.13) | 12 | #2332 (undo cursor group) |
| `.` after a Visual operator re-makes the area (nvim 0.13) | 7 | #2332 (Visual-repeat group) |
| `'[` after Insert `<C-w>`/`<C-u>` | 33 | #1961 |
| `'^` after `u`/`<C-r>` | 3 | #1657 |
| `'.`/`']` at the start of the change (gp at the line end) | 52 | #1665 (item 1 already covers `']` for `~`, `g~`, `gu`, `gU`); new sites: `<C-a>`/`<C-x>` (`'.` on `42` → `43`: nvim col 0, ruse col 1) and `p`/`P` |
| `'<`/`'>` after the area's lines are deleted, or the Visual cursor at a line end | 19 | related to #1646, #1649; not probed one by one |

### Oracle artifacts

| Artifact | Sessions | Evidence |
| --- | --- | --- |
| `'.` after an Insert run: the oracle feeds all keys as one typeahead batch, where nvim puts `'.` on the run's start; typed interactively it is on the last inserted char, as in ruse | 84 | #1622 (`cm_insert_typed_run`) |
| A default mapping after a failed command in the same batch does not run: `fxY` on `" "` leaves `""` empty in the oracle; fed as two chunks (`fx`, then `Y`), nvim yanks `" "` | 1 | probed; cf. #1622 |

### New mechanisms, with proposed issue titles

Each was probed: the minimal session through the oracle and ruse (`probe` rows), and the ones marked
"Vim" also in Vim 9 (`vim -u NONE -es`) or in nvim with the keys fed as separate typed chunks (closer to
interactive typing than the oracle's single batch). "ruse ≠ nvim" quotes the comparator.

| # | Proposed issue title | Sessions (core / marks) | Minimal case (lines, keys) | ruse ≠ nvim | Probe |
| --- | --- | --- | --- | --- | --- |
| 1 | fix(vim): H, M and L do not move the cursor in Visual mode | 31 / 0 | `["one","two","three"]`, `VLd` | text `["two","three"]` ≠ `[""]`; reg `"one\n"` ≠ `"one\ntwo\nthree\n"` | oracle, chunks; `vL`, `<C-v>L`, `VH`, `vM` alike; Normal-mode `L` matches; real binary in a PTY: `VLd` leaves `two\nthree`, `vLd` `ne\ntwo\nthree`, `GVHd` `one\ntwo`, `dL` deletes all |
| 2 | fix(vim): Visual p and P with an empty register do not raise E353 | 25 / 0 | `["abc"]`, `vp` | emsg `""` ≠ `E353` (the area is still deleted on both) | oracle, chunks |
| 3 | fix(core): '[ '] and '. after a change that changes nothing or fails, as nvim | 0 / 65 | `["",""]`, `gUU`; `[""]`, `dgg` | `'] unset` ≠ `[1,0]` (nvim sets `'[ ']` though nothing changed); `'.` set ≠ unset (ruse sets `'.` though nothing changed) | oracle, chunks |
| 4 | fix(core): '[ after o and O lands after the autoindent; nvim puts it at column 0 | 0 / 25 | `["\t"]`, `O1<Esc>` | `'[ [1,1]` ≠ `[1,0]` | oracle |
| 5 | fix(vim): '[ '] after = and == differ from nvim | 0 / 19 | `["  "]`, `==` | `'] [1,0]` ≠ `[1,1]` | oracle |
| 6 | fix(vim): g~ gu gU < > over an empty motion at column 0 still act in Vim | 10 / 0 | `["baz"]`, `g~0` (also `g~h`, `gU\|`, `>h`, `<\|`) | text `baz` ≠ `Baz`; `>h`: `baz` ≠ `\tbaz` (`dh`, `d0` do nothing on both) | oracle, Vim |
| 7 | fix(core): an empty yank leaves the register unset; Vim writes an empty charwise register | 9 / 0 | `[""]`, `yh` (also `Y`, `cea b<C-u>1`) | reg `""/` ≠ `""/charwise` | oracle, Vim, nvim `:normal` |
| 8 | fix(core): U restores after = but not after case operators, unlike nvim | 9 / 0 | `["camelCase"]`, `guuU`; `["  a"]`, `==U` | `camelcase` ≠ `camelCase`; `  a` ≠ `a` (Vim's `U` does not undo `==`) | oracle, chunks, Vim |
| 9 | fix(core): a change that fails or changes nothing is an undo step in nvim (judge: follow or record a deviation) | 8 / 0 | `["x",""]`, `ddxu`; `[""]`, `ixy<Esc>pu` | text `["x",""]` ≠ `[""]`; `""` ≠ `["xy"]` (nvim: "0 changes; before #2") | oracle, chunks |
| 10 | fix(vim): the cursor after > < = keeps the motion's column under 'nostartofline' | 5 / 0 | `["42"]`, `>$`; `[" ño"]`, `l<\|`; `["snake_case","to"]`, `2=$` | cursor `[1,0]` ≠ `[1,2]` | oracle |
| 11 | fix(core): a combining mark is its own character for Visual r, `<Space>` and :s \w | 6 / 0 | `["é"]`, `vrz`; `["ño"]`, `<Space>`; `["café"]`, `:s/\w\+/-/g` | `zz` ≠ `z`; cursor `[1,1]` (inside the char) ≠ `[1,3]`; `-́` ≠ `-` | oracle, chunks (`l` and `rz` already match) |
| 12 | fix(vim): the Visual cursor does not rest on the end-of-line position | 4 / 0 | `["x","y"]`, `jv<BS>y`; `[" 中x"]`, `?x<CR>vw<Esc>` | reg `"x\ny"` ≠ `"\ny"`; `'> [1,4]` ≠ `[1,5]` | oracle, chunks; same family as #1649 (`$<BS>`, `$ge` in a block) |
| 13 | fix(core): '] past the last line after a counted >> or << | 0 / 3 | `["",""]`, `5>>` | `'] [3,0]` (no line 3) ≠ `[2,0]` | oracle |
| 14 | fix(vim): a backwards Ex range past the end gives E16 before the swap prompt | 3 / 0 | `["x"]`, `:4,2d<CR><Esc>` | emsg `E16` ≠ `""` (nvim asks first; `y` then gives E16, #2332 notes the prompt) | oracle |
| 15 | fix(vim): a count or target past the buffer's end or start does not fail the command | 3 / 0 | `["abc"]`, `C1<Esc>2.`; `["", " (x)"]`, `j$=3B` | `11` ≠ `1` (`2C` itself fails on both); `(x)` ≠ ` (x)` (`j$y2B` matches) | oracle; in 5,000 also `5y_`, `c2_`, `3D`, `3cc` then `.`, `5g~gE` (21 sessions) |
| 16 | fix(core): deleting several empty lines registers one line | 2 / 0 | `["",""]`, `:%d<CR>` (also `:.,+1d`) | reg `"\n"` ≠ `"\n\n"` (`dj`, `2dd`, `Vjd` match) | oracle, nvim `:normal` |
| 17 | fix(vim): an operator followed by CTRL-W swallows the next key | 1 / 0 | `["ab"]`, `y<C-w>x` | text `ab` ≠ `b` | oracle |
| 18 | fix(vim): d{count}$ that ends on an empty line is not made linewise | 1 / 0 | `["bar",""]`, `d2$` | reg `"bar\n"/charwise` ≠ `"bar\n\n"/linewise` | oracle, nvim `:normal` |
| 19 | fix(vim): S and cc on an empty line overwrite the unnamed register | 1 / 0 | `[" "]`, `VdSa b<Esc>` | reg `"\n"` ≠ `" \n"` | oracle, nvim `:normal` |
| 20 | fix(vim): {count}v without a previous Visual area does not select count characters | 1 / 0 | `["baz end bar"]`, `3vU` | `Baz end bar` ≠ `BAZ end bar` | oracle, nvim `:normal` |
| 21 | fix(vim): :j that joins nothing: :N,Nj joins two lines, :j on the last line moves the cursor | 0 / 0 (9 in 5,000) | `["a","b"]`, `:1,1j<CR>`; `[" "]`, `:$j<CR>`; `["ab "]`, `$:j<CR>` | `["a b"]` ≠ `["a","b"]` (`:1j` joins on both); cursor `[1,1]` ≠ `[1,0]`; `[1,0]` ≠ `[1,2]` | oracle |
| 22 | fix(vim): ~ on a last character without case leaves the cursor past the line end | 0 / 0 (5 in 5,000) | `[" "]`, `~`; `["(","ab"]`, `~` | cursor `[1,1]` ≠ `[1,0]` (`$~` on `ab` matches) | oracle |
| 23 | fix(vim): an operator with `<Space>` from an empty line does nothing; nvim wraps to the next line | 0 / 0 (2 in 5,000) | `["", " "]`, `d<Space>` (also `d3<Space>`, `3><Space>`) | text `["", " "]` ≠ `[" "]`, reg `""/` ≠ `"\n"/linewise`; `3><Space>`: `" "` ≠ `"\t "` | oracle; the linewise result is the exclusive-linewise rule of 18 |
| 24 | fix(vim): e and E do not move onto a trailing empty last line | 0 / 0 (3 in 5,000) | `["x",""]`, `e` (also `E`, `VeJ`) | cursor `[1,0]` ≠ `[2,0]` (`W` matches) | oracle |
| 25 | fix(vim): {count}O with autoindent keeps the indent on the lines left empty | 0 / 0 (2 in 5,000) | `[" "]`, `3O漢<CR><Esc>` | `[" 漢"," ",...]` ≠ `[" 漢","",...]` (`Oa<CR><Esc>` matches) | oracle |
| H1 | fix(vim): the column kept from opening a file is not recomputed after :set tabstop | 5 / 0 | `["\tab","abcdefghij"]`, `:set ts=2<CR>j` | cursor `[2,3]` ≠ `[2,1]` (`l:set ts=2<CR>hj` matches) | oracle; reached in the sessions through their `:set` setup |
| H2 | fix(core): opening a file does not set '[ '] over the lines read | 87 sessions dropped | any file; `nvim -u NONE f.txt` | `'[`, `']` unset ≠ `[1,0]`, `[N,0]` | nvim direct |

Mechanisms 1, 2 and 3 are 121 of the 231 new-mechanism sessions. Five mechanisms (16-20) are reached
once or twice in 1,000 sessions, and 21-25 not at all: a hand-written corpus would need a reason to look
there; the generator does not.

### Filed

Each new mechanism and H1/H2 is filed as a rule-level issue in v0.2.17, which meets #2505's "Done when"
(each new bucket has an issue or is recorded as an oracle artifact):

| Issue | Rule | Mechanisms |
| --- | --- | --- |
| #2512 | Visual cursor motions and areas | 1, 12, 20 |
| #2513 | Visual put with an empty register | 2 |
| #2514 | change marks | 3, 4, 5, 13, H2 |
| #2515 | an empty or failed change | 6, 7, 9 (defaults to following nvim, recorded there as a decision), 16, 19 |
| #2516 | `U` | 8 |
| #2517 | the cursor at line and buffer edges | 10, 18, 22, 23, 24, 25 |
| #2518 | counts and ranges past the end | 14, 15, 21 |
| #2519 | combining marks | 11 |
| #2520 | operator + CTRL-W | 17 |
| #2521 | the column kept after `:set ts` | H1 |

Already filed before this spike (cross-reference, not refiled):

| Issue | Covers here |
| --- | --- |
| #2332 | undo cursor and Visual repeat (Known); plan item 1 is adjacent to 14 (the backwards-range prompt) |
| #1961 | `'[` after Insert `<C-w>`/`<C-u>` |
| #1657 | `'^` after `u`/`<C-r>` |
| #1665 | `'.`/`']` at the change start; only `<C-a>`/`<C-x>` and `p`/`P` are new sites |
| #1646, #1649 | `'<`/`'>`; mechanism 12 is the #1649 family |
| #1622 | the batched-typeahead oracle artifact |
| #1658 | adjacent to 4 (`'[` after `o`/`O`) |

No existing issue was found for the other mechanisms or for H1/H2.

### What the generator does not see

- Triage is rule-based (the rules stay outside the repository). In 1,000 sessions 11 mark-only sessions
  are not classified; in 5,000, 16 core and 100 mark-only. The 19 (130) related to #1646/#1649 were not
  probed one by one.
- Each session gets one mechanism. Shrink round 0 keeps the shortest prefix whose signature only
  overlaps the full session's, and later rounds keep that signature, so a session reaching two mechanisms
  is counted for one: per-mechanism counts are lower bounds.
- The oracle's own blind spots carry over: one typeahead batch (#1622), the `failed` flag is not
  compared, and the window is the headless 80x24 (so `H`/`M`/`L` reach the whole buffer).
- Mechanism 1 was probed through `Headless`, the binary's key path (#895), and confirmed by the review
  with the real binary in a PTY.
- The grammar has no macros, `:g`, folds, windows, registers `"*`/`"+`, options other than the tab
  setup, or file types.

## Cost

| Step | Wall time | Note |
| --- | --- | --- |
| Generate | < 1 s per 1,000 | |
| Capture (oracle) | 65-70 s per 1,000 | 8 nvim processes; load average 8-10 on 12 cores |
| Replay (ruse) | ~1 s per 1,000 | 6 threads, test binary already built |
| Shrink | 1.7-1.9 s per divergent session | 853 s for 458 sessions (1-1,000); 3,321 s for 1,921 (1,001-5,000); 24 rounds each |
| Triage | hours, by hand | the expensive step; rules reusable for later runs |

## Recommendation for #904

**Worth it, as a nightly job that publishes a report keyed by mechanism; not yet as a PR gate.**

- **Yield:** 20 new mechanisms from 1,000 sessions and 5 more from the next 4,000, 3 of them large
  (Visual `H`/`M`/`L`, Visual put E353, change marks after a no-op change). The hand-written corpus is not adequate for these: it checks what its
  author thought to check.
- **Why not a PR gate now:** 476 of 1,000 sessions diverge today. A per-session ratchet would list
  hundreds of names, each tied to a mechanism only by hand triage, and a fix to one mechanism would
  invalidate many entries at once. Running the oracle on every PR also needs the pinned nvim on CI.
- **Shape:**
  1. Nightly: a fresh seed and 1,000 sessions. The job installs the pinned nvim
     (`tools/parity/install_pin.py neovim --install`). Every divergent session must be shrunk before it
     can be matched to a mechanism: an unshrunk session's signature says little, and 209 signatures
     made about 30 mechanisms. The budget, from this run's numbers: capture 65-70 s, replay ~1 s, shrink
     ~475 sessions x 1.7-1.9 s = 13-15 min, all with 8 processes on 12 cores; about 15-17 min in all, and
     roughly 2-3x that (30-50 min) on a 4-vCPU runner. 2,000 sessions double it (about 30 min on 12
     cores) and, per the saturation table, add about one rare mechanism. The job then matches the shrunk
     sessions against committed mechanism rules (each with its issue) and publishes a report: counts per
     known mechanism and the unmatched sessions. It files nothing; a person triages the unmatched ones and
     files one issue per mechanism.
  2. Once the large mechanisms are fixed, commit a fixed-seed generated corpus of 1,000 sessions beside the
     hand-written one and replay it in `parity_compare` on every PR (about 1 s; no nvim needed on CI),
     with its own known-divergence list. That is the PR gate. Fixing mechanisms 1 and 2 alone takes the
     core rate from 144 to about 88 per 1,000 (56 sessions), still too many names for a hand-kept list;
     the gate is practical when that list is in the tens.
  3. Grow the grammar per milestone (macros, `:g`, registers, options), bumping `GRAMMAR_VERSION`.
- **Triage needs a rule:** the oracle artifacts here (#1622 batching, default mappings after a failure)
  make 84 of the 314 mark-only divergences in the first 1,000 (about a quarter); the nightly report
  should set known artifacts apart before a person reads it.
