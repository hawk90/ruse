---
doc: rfc
project: ruse
title: "RFC-0033: A table-driven Ex command-line front end generated from nvim's ex_cmds.lua"
summary: >
  ruse resolves Ex command words through an 85-row abbreviation table that is maintained by hand. It splits a
  `:` line at `|` before it knows which command it holds, and accepts 10 of nvim's 24 modifiers. This RFC
  re-measures #609 on current main and records nvim v0.12.6's rules. It proposes one front-end stage in
  `apps/tui/src/input/` that parses a line the way nvim's `do_one_cmd` does: modifiers, range text, command
  lookup in a table generated from the pinned `ex_cmds.lua`, bang, and an argument whose `|` and `"` handling
  comes from the command's flags. The stage parses one command at a time and stays pure (string in, struct
  out), and #610's file-argument work lands on it too.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/parity/upstreams.yaml
  - ../../../spec/parity/inventory/neovim/ex_command.yaml
  - ../accepted/RFC-0020-ex-edits-in-the-trace.md
  - ../accepted/RFC-0013-lang-arg-translation-stage.md
  - ../../design/command-engine.md
  - ../../design/input-engine.md
---

# RFC-0033: A table-driven Ex command-line front end generated from nvim's ex_cmds.lua

- **Status:** accepted: D-074 decided (design), accepted by the maintainer 2026-11-30
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-30
- **Decision link:** [D-074](../../../spec/DECISIONS.md) (decided; recorded from [§ D-record draft](#d-record-draft))
- **Issues:** #609 (abbreviations, arguments, modifiers; 72 census items), #610 (file write/open variants and
  filename expansion; 27 census items, landing place in [§ Slice F](#slice-f-610-file-arguments-on-the-front-end))

<!-- Hard-to-reverse: this is command semantics. It decides how every typed `:` line is cut into commands,
     how a word resolves to a command, and which upstream fact ruse's command namespace is pinned to. -->

## Summary

The #609 audit (2026-11-02, code at `a206cc9`) described an Ex parser that matched literal spellings and had
no `|`, no modifiers and no bare `:N`. Most of that has been fixed since, in #1072, #1092, #1098, #1099 and
#1121 (see [§ 1](#1-re-verification-of-609-on-current-main)). The fixes are spread across three stages,
none of which knows what nvim's command table knows:

- `split_bar` cuts the line at `|` before it resolves the command. A hand-coded list decides which commands own
  their `|`.
- `strip_modifiers` knows 10 modifiers.
- `resolve_command_word` rewrites an abbreviation to one of 85 hand-entered canonical spellings. A chain of
  24 `else if` parsers then matches those spellings, and each parser checks its own `!`, count and trailing
  text.

This RFC measures the divergences those stages still cause (12 rows, two of them data-changing, [§ 1.2](#12-divergences-not-in-the-issue)).
It records nvim's ground truth and proposes this:

1. **One generated table.** All 557 nvim commands in `ex_cmds.lua` order, each with its flags and address type
   and its minimum abbreviation as checked by `fullcommand()`. The extractor that already builds the census
   inventory from the pinned `ex_cmds.lua` writes it into that inventory, and a checked-in Rust table is
   generated from the inventory.
2. **One front-end stage that is nvim-shaped and lazy.** It takes modifiers, range text, the command (nvim's
   `find_ex_command`), the bang, and an argument whose `|`/`"` boundary comes from the command's `TRLBAR`
   flag and nvim's own-bar exceptions. It returns the rest of the line unparsed, and the session parses that
   rest only after the first command has run.
3. **Slices**, each 1,500 lines or fewer. Slice 1a is the table and the resolver, with no behavior change.
   Slice 1b adds lazy `|` separation, `"` comments and address-only lines. Slice 1a also pins `:sig`/`:ca`
   against the table. A differential test against the legacy pipeline guards every slice.

## Motivation / Problem

### 1. Re-verification of #609 on current main

Method: main at `fcaa6377`. ruse was run through `ruse_tui::headless::Headless` (the real key path, typing
`:{line}<CR>`), using a scratch integration test that was deleted afterwards. nvim v0.12.6 (the pin in
`spec/parity/upstreams.yaml`) was run as `nvim --clean --headless -l` with each line passed to
`nvim_exec2()`, which runs it through `do_cmdline`. Both started from the same buffer with the cursor on line
1. The nvim column comes from the run. Error texts are compared without the `: {cmdline}` suffix that nvim
adds only for lines that were not typed.

| # | Claim in #609 | Status | Evidence (ruse vs nvim) |
| --- | --- | --- | --- |
| 1 | Prefixes rejected: `:write`, `:wr`, `:del`, `:clos`, `:ju`, `:bu 2`, `:su/a/b/` | **Fixed** (#1099) | All match nvim (`E32`, `E444`, the jumplist, `E86`, `b`). The table's 85 minima all equal nvim's `fullcommand()`; that was checked for every row. |
| 2 | No table-driven resolver equivalent to `fullcommand` | **Partially true** | `ex_cmd.rs::COMMANDS` covers only the 85 commands ruse implements. It is hand-entered and stores a `min` per row instead of nvim's first-match-in-table-order rule. A pin bump cannot detect drift. |
| 3 | `:sig` misroutes to a repeat-substitute | **Fixed** (#1072, #1099) | `E471: Argument required` in both. `is_substitute_with_flags` mirrors nvim's `one_letter_cmd`. |
| 4 | `:ca` is taken by `:codeaction` | **Partially true** | The misroute is gone (#1099: `RUSE_COMMANDS` lists only `codeaction`/`codeactions`). `:ca` now gives `E492`, but in nvim it is `:cabbrev` and lists abbreviations. ruse has no abbreviations. |
| 5 | No `:d {reg} {count}`, `:y {reg}`, `:j {count}`, `:> {count}`, `:put!` | **Fixed** (#463, #466 and #471 as base; #1098 and #1121 for count and register) | `:d a 2`, `:y a 2`, `:j 3`, `:> 2` and `:2put!` match. (`:>` indents with spaces because of ruse's `expandtab` default.) |
| 6 | `:r` with no argument | **Still true** | ruse: `E492: Not an editor command: read`; nvim: reads the current file (`E32` without a name). `ex/file.rs:261` lists bare `:r` as a documented non-goal. |
| 7 | `:earlier 5m` | **Still true** | ruse `E492`. Undo has no timestamps (#609 comment: moved to v0.2.1). |
| 8 | `:marks {arg}`, `:reg {arg}`, `:digraphs` definitions | **Still true** | All three give `E492` in ruse; nvim filters the lists or defines the digraph. |
| 9 | `:s` flags other than `g,i,I,c,n` and the count dropped | **Fixed** (#1121) | `r`, `e`, `p`, `l`, `#`, `&` and `:s/a/b/ 2` match. |
| 10 | `:sort` flags `x,b,o,l` ignored | **Fixed** (#1121) | All four sort as in nvim. |
| 11 | `:!!` runs a literal `!` | **Fixed** (#1072) | `E34: No previous command` in both. |
| 12 | Bare `:N`/`:$` are Unknown | **Fixed** (#1092, `ExRange::Goto`) | `:3`, `:$`, `:2,3`, `:+`, `:/b` and `:9` (clamped) match. Related forms still diverge: `:2\|`, `:\|` (row N4). |
| 13 | `:goto` absent | **Still true** | ruse `E492`. |
| 14 | `:print`, `:number`, `:list`, `:#`, `:=`, `:z` absent | **Fixed** (#1121) | All match. ruse's `:z` shows its listing in the pager. |
| 15 | `:iput` absent | **Still true** | ruse `E492`. |
| 16 | `:append`/`:insert`/`:change`, `:center`/`:left`/`:right`, `:retab`, `:uniq` | **Partially true** | `:retab` fixed (#1121). The other seven give `E492`. |
| 17 | `:smagic`, `:snomagic`, `:~`, `:@`; the `:startinsert` family | **Partially true** | `:startinsert`/`:startreplace`/`:startgreplace`/`:stopinsert` fixed (#1121). `:smagic`, `:snomagic`, `:~` and `:@a` give `E492`. |
| 18 | No modifier parses | **Partially true** | #1099 added `silent[!]`, `unsilent`, `verbose` and `noautocmd`; #1121 added `keepjumps`, `keeppatterns`, `keepalt` and `filter`; #1287 added `confirm`; #1234 made `keepmarks` a no-op. Still `E492`: `lockmarks`, `noswapfile`, `sandbox`, `browse`, `hide`, `tab`, the eight split modifiers, the count forms, the glued forms and the Visual-range form (rows N6–N8). |
| 19 | `\|` not parsed: `:d\|d` Unknown, `:s/a/b/\|d` swallows `\|d` as flags | **Fixed** (#1072; moved to `ex/split.rs` in #1419) | `:d\|d`, `:s/a/b/\|d`, `:s/a/b/ \| s/b/c/`, `:s/a/n/\|normal x` and `:g/b/d\|$d` all match. The split still happens *before* resolution (rows N1–N5). |

Census: the 72 items listed in #609 and the 27 in #610 are all still `status: unclassified` in
`spec/parity/inventory/neovim/ex_command.yaml` (the issue text says "Census `status` fields were not
changed").

### 1.2 Divergences not in the issue

The same probe found these. All come from the stage layout, not from a single parser.

| Id | Line | ruse | nvim | Cause |
| --- | --- | --- | --- | --- |
| N1 | `:terminal echo a\|cat` | split into `terminal echo a` and `cat` | one command (`:terminal` has no `TRLBAR`) | `split_bar`'s hard-coded own-bar list leaves out `terminal`, even though `parse_terminal`'s doc says `\|` is part of its argument |
| N2 | `:sort /a\|b/` on `b`,`x`,`a` | `E654: missing delimiter …: a` | no error; buffer unchanged (a bare `\|` is a literal bar in a magic pattern, so nothing matches and the sort keeps the order) | `split_bar` cuts inside the sort pattern (`:sort` has no `TRLBAR`) |
| N3 | `:"x`, `:2d\|"x` | `E492: Not an editor command: "x` | comment, no-op | no `"` handling; nvim's `separate_nextcmd` ends a `TRLBAR` argument at `"` |
| N3b | `:2y "\|put` | yanks line 2, then **runs the `:put`** (a line is added) | yanks line 2; `"\|put` is a comment, nothing is put | as N3. **Changes data.** |
| N4 | `:2d\|` / `:2\|` / `:\|` | `E492: Not an editor command: ` (empty) | no-op / prints line 2 / prints the current line | an empty piece is passed on as a command; nvim's `ex_range_without_command` handles it |
| N5 | `:silent! foo\|2d`, `:foo\|2d` | `:silent! foo\|2d` **silently deletes line 2** (the E492 is hidden and the line goes on); `:foo\|2d` names only `foo` | `foo\|2d` is the unknown command; `2d` never runs | splitting before lookup means an unknown command cannot own the rest of the line. **Changes data.** |
| N6 | Visual `:'<,'>silent d` | `E492: … 1,2silent d` | deletes the two lines | nvim's `parse_command_modifiers` hoists a leading `'<,'>` past the modifiers |
| N7 | `:silent!2d`, `:verbose2d`, `:2verbose 2d` | `E492` | run | `strip_modifiers` requires a blank after a modifier; nvim's `checkforcmd` only requires a non-letter and accepts a count before `:verbose`/`:tab` |
| N8 | `:keepj` (a modifier with no command) | `E492: Not an editor command: ` | no-op (`:keepj\|d` prints, then deletes) | as N4 |
| N9 | `:d`, backslash, bar, `d` (an escaped bar) | `E488: Trailing characters` | deletes one line, no error | nvim removes the backslash before an escaped bar for `TRLBAR` commands |
| N10 | `:noh x`, `:as x`, `:ju x`; `:2ascii` | `E492: Not an editor command: …` | `E488: Trailing characters` / `E481: No range allowed` | a literal-match parser returns `Unknown` where nvim derives the error from the command's flags |
| N11 | `:bd 1`, `:2bn`, `:bn 2`, `:1bp`, `:sp x`, `:vs x`, `:2sp`, `:1close`, `:enew!` | `E492` | run | the argument, count or bang forms these verbs accept are missing |

These are not parity divergences, but they bear on the design:

- **Census tooling bug.** `tools/parity/extract_neovim.py::_slug` strips `<` and `>`, so `:<` and `:>` both get
  the id `nvim.ex.empty` (`ex_command.yaml` lines 3930 and 3944: a duplicate id). #609's item list shows
  `nvim.ex.empty` once (filed as #1964). `_slug` serves every surface: changing it globally would rename 133
  `nvim.key.*` ids. Slice 1a therefore scopes the fix to `extract_ex_commands`, mapping only names that are
  exactly `<` or `>` to `nvim.ex.x3c`/`nvim.ex.x3e` (like the existing `x21`…`x7e`); no other id changes.
- **Double parse.** `execute_ex_one` parses the unresolved piece for the abandon gate, then
  `execute_ex_parsed` parses it again after range resolution. The front end's result can serve both.
- **Range kinds.** `app::ex_range` resolves every range as lines. nvim has 12 address types (below), and
  `:2bn`, `:3close` and `:2b` are counts or window and buffer numbers, not lines.

## 2. Premise: the Ex parser today

| Stage | Where | What it does | Knows the command? |
| --- | --- | --- | --- |
| Split | `input/ex/split.rs::split_bar` (eager, whole line) | Cuts at `\|`. Hard-coded own-bar commands: `:g`/`:v`, `:normal`, `:folddo*`, `:!`, `:r !`, `:w !`/`:up !`. `:s` is scanned past its pattern and replacement. `\|` never splits and keeps its backslash. | Partly: it guesses from the word's prefix (`is_prefix("global", 1)` …) |
| Modifiers | `input/ex_cmd.rs::strip_modifiers` | 10 modifiers, each followed by a blank or `:` | n/a |
| Range | `app/session/ex_line.rs::resolve_ex_line` → `app/ex_range.rs` (986 lines) | Resolves the range text to line numbers (marks, patterns, `;`, folds, backwards prompt); `:N` with no command goes to the line | No, every range is lines |
| Word | `input/ex_cmd.rs::resolve_command_word` | Rewrites the command word to a canonical spelling from `COMMANDS` (85 rows; `min` per row; checked equal to nvim). `RUSE_COMMANDS` (16 exact words) and `:s{flags}` stay as typed. | Yes, for implemented commands only |
| Parse | `input/ex.rs::parse_ex` (24 `else if` parsers over `ex.rs`, `ex_extra.rs`, `ex/*.rs`) | Literal spellings (`"close" \| "clos" \| "clo" \| "close!" …`); each parser has its own bang, count and trailing-text rules and its own `[0-9,%.$]` range scan (16 copies) | Each parser decides for itself |
| Run | `ex_line.rs::run_ex_pieces` / `execute_ex_parsed` | Applies the modifiers around the piece, expands `%`/`#`/`!` per variant (`expand_ex_args`), routes `Ex` → families → `ExCmd`/`Command` | n/a |

**Why it matches literal spellings.** ruse grew one verb at a time (`:join` #463, `:>` #466, `:put` #471, …).
Each was a closed parser, so it was natural to accept exactly the spellings tested. #1099 put a resolver in
front of the parsers instead of changing them, rewriting `:clos` to `close`. That kept every parser working
unchanged, but every parser still owns argument rules that nvim keeps in one table.

**What is reused.**

- `range_len` (range text skipping), `is_substitute_with_flags` (nvim's `one_letter_cmd`), the
  `:k{x}` rule in `parse_mark`, `filter_pattern`, `skip_unescaped` and `pattern::skip_regexp`. All are already
  nvim-shaped.
- All of `app/ex_range.rs` (range resolution needs the document, so it stays in `app`). The front end hands
  it the range text plus the command's address type.
- Every per-verb parser in `ex.rs`, `ex_extra.rs` and `ex/*.rs`. Slices 1a/1b keep them behind a bridge (§ 5.6).
- The modifier application in `run_ex_pieces` (keep/restore of patterns, alternate file and jumps; `hush`).
  The front end produces a wider `ExModifiers`, and the session applies it as today.
- The `Ex` AST and the single dispatcher `execute_ex_parsed` (#892, "every `Ex` variant has exactly one arm").

**The boundary that holds.** Today parsing is pure (`&str → Ex`) in `input/`, and execution is in
`app/session`. Document changes go through `run_ex` → `ExCmd` → transactions (RFC-0020 records them in the
trace as resolved commands). The proposal keeps that: the front end is a pure function in `input/`, and
nothing it returns touches the document. (AGENTS.md: input → semantic Command → editor; input engines never
mutate the document.)

## 3. nvim ground truth (v0.12.6, measured)

Sources: `src/nvim/ex_docmd.c` and `src/nvim/ex_cmds.lua` at the pinned revision `779c3696`
(`~/.cache/ruse-dev/parity/neovim`), plus runtime probes (`fullcommand()`, `nvim_exec2()`). The table facts
below come from loading `ex_cmds.lua` in `nvim -l` and calling `fullcommand()` on every prefix of every name.

### 3.1 The table and `find_ex_command`

- `ex_cmds.lua` lists **557 commands** in an order that matters. `gen_ex_cmds.lua` generates `cmdidxs1[c1]`
  (index of the first command starting with letter `c1`) and `cmdidxs2[c1][c2]` (offset for the second letter).
- `find_ex_command(eap, &full)`:
  1. `one_letter_cmd` exceptions. `k` followed by anything but `ee` is `:k` (`:ka` = `:k a`). `s` followed by
     `c`/`g`/`i`/`I`/`r` is `:substitute` with flags, except `:sc[riptnames]`, `:scs[cope]`, `:sre[wind]`,
     `:sim[alt]`, `:sig[n]`, `:sil[ent]`.
  2. Otherwise the word is the run of letters (`py` words also take digits). With no letter, one of
     ``@!=><&~#`` is the whole name.
  3. `d` + `l`/`p` where the rest spells a prefix of `delete` is `:delete` with the list/print flag (`:dl`,
     `:dell`, `:deletel`, `:dp`).
  4. A lowercase start begins at `cmdidxs1/2` and scans forward. The **first** name with the word as a prefix
     wins, so each command's minimum abbreviation is a consequence of the table order and is not stored
     anywhere. An uppercase start resolves to `CMD_Next` (the only built-in that starts with an uppercase
     letter); anything else is `CMD_bang`. `def` is forced unknown (#23149).
  5. With no built-in match and an uppercase start, user commands are searched (`find_ucmd`). Only these can
     be ambiguous: **E464** "Ambiguous use of user-defined command". Built-ins are never ambiguous, because
     the table order decides.
  6. No match: **E492** "Not an editor command: {text}". The text is the line *after the modifiers*, with the
     range kept and `|` included, because an unknown command cannot know where its argument ends:
     `:silent foo|2d` → `foo|2d`, `:2foo` → `2foo`, `:tab 2 foo` → `2 foo` (`after_modifier` in
     `do_one_cmd`).
- `fullcommand(name)` = skip `:`s and the range, run `find_ex_command`, return the full name or `""`. It is the
  oracle for the minima. Some measured values: `ca`→`cabbrev`, `sig`→`sign`, `si`→`substitute`, `sil`→`silent`,
  `keep`/`kee`→`keepmarks`, `ke`→`k`, `cl`→`clist`, `mar`→`mark`, `no`/`nor`→`noremap`, `go`→`goto`,
  `ce`→`center`, `le`→`left`, `ri`→`right`, `ip`→`iput`, `uni`→`uniq`, `sm`→`smagic`, `sno`→`snomagic`,
  `a`/`i`/`c`→`append`/`insert`/`change`, `tr`→`trewind`, `tru`→`trust`, `X`→`""`. All 16 `RUSE_COMMANDS` words
  (`fmt`, `ref`, `diag`, `rn`, `trace`, `inspect`, `config`, …) resolve to `""`, so none shadows an nvim
  command today.

### 3.2 Flags that decide the argument (`ex_cmds_defs.h`)

Counts over the 557 commands: `RANGE` 261, `BANG` 247, `NOTRLCOM` 154, `NEEDARG` 110, `XFILE` 95, `COUNT` 88,
`ZEROR` 58, `CMDARG` 57, `ARGOPT` 49, `DFLALL` 40, `REGSTR` 4.

- `!` without `BANG` → E477. A range without `RANGE` → E481. `NEEDARG` with no argument → E471. Leftover text
  for a command without `EXTRA` → E488. `COUNT` reads `:d 3` as a range of 3 lines from line2 (`0` → E939).
  `REGSTR` reads a register name first (a digit is a count when `COUNT` is also set). `ZEROR` allows line 0.
  `DFLALL` makes "no range" mean the whole file.
- `addr_type` decides what a range number means. Measured distribution: `ADDR_NONE` 296, `ADDR_OTHER` 103,
  `ADDR_LINES` 92, `ADDR_UNSIGNED` 31, `ADDR_TABS` 9, `ADDR_BUFFERS` 6, `ADDR_ARGUMENTS` 6, `ADDR_WINDOWS` 5,
  `ADDR_QUICKFIX_VALID` 4, `ADDR_TABS_RELATIVE` 2, `ADDR_QUICKFIX` 2, `ADDR_LOADED_BUFFERS` 1.

### 3.3 `|` and `"` (`separate_nextcmd`, `do_one_cmd`)

- nvim finds the command first and splits after. For a command with `TRLBAR`, `separate_nextcmd` ends the
  argument at an unescaped `|`, a newline, or a `"` that starts a comment (not for `NOTRLCOM`, not `:@"`).
  It removes the `\` before a `\|` (with `cpo-b` unset), and with `CTRLV` it skips the character after a
  `CTRL-V`. `:append`, `:change` and `:insert` never split.
- **125 of the 557 have no `TRLBAR`** and see `|` as part of their argument: `:global`, `:vglobal`, `:normal`,
  `:!`, `:terminal`, `:substitute`, `:&`, `:~`, `:smagic`, `:snomagic`, `:sort`, `:uniq`, `:sign`, `:=`,
  `:folddoopen`/`:folddoclosed`, `:command`, `:autocmd`, `:execute`, `:echo`, `:let`, `:lua`, `:help`,
  `:syntax`, `:match`, `:windo`/`:bufdo`/`:tabdo`/`:cdo`/…, and the modifier commands. Some of these
  (`:s`, `:&`, `:~`, `:sort`, `:uniq`, `:=`) scan for a `|` themselves after their own syntax (for `:s`,
  after the flags and count).
- `usefilter`: `:w !cmd`, `:r !cmd` and `:r!cmd` take `|` as part of the shell command. Only a newline ends
  one, as it does for `:!`, `:terminal`, `:g` and `:v`.
- Address only: `:3` goes to line 3, `:3|…` prints line 3 and goes on, `:|` prints the current line, and a
  range followed by `"` is a comment (`ex_range_without_command`). An empty command after `|` does nothing.
- Lazy: `do_cmdline` runs one `do_one_cmd` at a time, and each returns `nextcmd`. A command that fails stops
  the line.

### 3.4 Modifiers (`parse_command_modifiers`, `cmdmods[]`)

- There are 24 modifiers (with minimum lengths): `aboveleft`3, `belowright`3, `botright`2, `browse`3,
  `confirm`4, `filter`4, `hide`3, `horizontal`3, `keepalt`5, `keepjumps`5, `keepmarks`3, `keeppatterns`5,
  `leftabove`5, `lockmarks`3, `noautocmd`3, `noswapfile`3, `rightbelow`6, `sandbox`3, `silent`3, `tab`3
  (count), `topleft`2, `unsilent`3, `verbose`4 (count), `vertical`4.
- A leading `'<,'>` followed by a command is hoisted past the modifiers. `checkforcmd` needs only a non-letter
  after the name, so `:silent!2d` and `:verbose2d` are valid. `:silent!` takes the bang only when no blank comes
  between (`:silent !cmd` is `:silent` + `:!cmd`). `:filter` needs a pattern and a command. `:hide` is a
  modifier only when a command follows, and is `:hide` otherwise. `:N verbose` / `:verbose N` and `:tab N`
  take counts. A line that holds only modifiers is a no-op.

### 3.5 Generating ruse's table from the same source

`tools/parity/extract_neovim.py::extract_ex_commands` already reads the pinned `ex_cmds.lua` into
`spec/parity/inventory/neovim/ex_command.yaml` (`command`, `addr_type`). It stores no flags and no order. The
whole table (name, order, flag bits, `addr_type`) is upstream **fact**: the same kind of fact the census
already extracts under `upstreams.yaml`'s rule "we extract FACTS and never redistribute files". No nvim code is
copied. The minimum abbreviation is computed with nvim's own rule over the table order, and when an nvim at the
pinned version is on `PATH`, the extractor checks it against `fullcommand()`.

## 4. Decision criteria (fixed before the options)

| Id | Criterion | Why |
| --- | --- | --- |
| C1 | **Resolution fidelity.** For every word that resolves to a command ruse implements, the resolver gives the same command as nvim's `fullcommand()` at the pinned version, and no other word reaches a ruse parser. (Whether a word naming an *unimplemented* nvim command is recognized as that command has no observable effect under 5A; it matters only for 5B, completion and the census, which § 5.2 weighs separately.) | #609's core complaint; `:ca`/`:sig`-class misroutes, which #1099's `min` field already prevents |
| C2 | **Pin-bump drift is mechanical.** A new nvim pin changes the table only through a regenerated, reviewable diff, and a gate fails on staleness. | `upstreams.yaml` rule 1 (pin by SHA) |
| C3 | **One home for argument rules.** Bang, range, count, register, trailing text, `\|`, comments and the address type come from one table, not from 24 parsers. | N3, N4, N9, N10, N11 are all the same missing rule |
| C4 | **Boundary.** The front end is pure (`&str` in, data out) and lives in `input/`. Range resolution and execution stay in `app/`. The document changes only through `ExCmd`/`Command` transactions. | AGENTS.md; RFC-0020 |
| C5 | **No behavior regression** for any line that works today, shown by a differential test (§ 7), not argued. | Existing verbs must keep working |
| C6 | **No build-time upstream dependency.** CI and a fresh clone build without the nvim checkout, and nothing nvim-licensed ships. | `upstreams.yaml`, D-034 |
| C7 | **Census tie-in.** The table and the census cannot disagree about which nvim commands ruse implements. | Census `ex_command` is whole-surface locked (`gov parity_discovery`) |
| C8 | **Reviewable slices** of 1,500 hand-written lines or fewer, each with census items and tests. | Development model |

## 5. Options and recommendation

### 5.1 Q1: where the command table comes from

| Option | C1 | C2 | C3 | C6 | C7 | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| **A. Hand-maintained (today) + a `fullcommand()` check test** | only for rows present; first-match order is lost, so new rows need a hand-chosen `min` | test fails on drift but the fix is manual | no flags | ok | manual | rejected: keeps C3 open, and every new verb repeats the `min` measurement |
| **B. Generated: the extractor writes order/flags/addr_type/min into the census inventory, and `tools/parity/gen_ex_table.py` writes a new `ex_table.rs` in `apps/tui/src/input/` (`@generated`) from it; `gov check` fails if stale** | exact (nvim's algorithm over nvim's order) | regenerated with the pin, diff reviewed | yes | ok (checked-in Rust, facts only) | inventory is the single source | **recommended** |
| C. `build.rs` reads `ex_cmds.lua` at build time | exact | automatic | yes | **fails**: needs the nvim checkout at build | indirect | rejected |
| D. Generate the Rust table straight from `ex_cmds.lua`, bypassing the inventory | exact | yes | yes | ok | **two generators from one source** can disagree with the census | rejected in favor of B |

### 5.2 Q2: what the table covers

Both options below are generated (Q1 B) and both satisfy C1. #1099's `min` field already keeps a word that
belongs to another nvim command (`:ca`, `:sig`) away from ruse's parsers; the full table does not add to that.

| Option | What it is | What it buys | Verdict |
| --- | --- | --- | --- |
| **T1. All 557 nvim commands.** `{name, flags, addr_type, min}` in nvim order, plus a hand-owned `IMPLEMENTED` map from `CmdId` to the ruse family | nvim's first-match rule run over nvim's own order | C1–C3 and C7; a new family (slices 2–4, F) needs no table regeneration, only an `IMPLEMENTED` entry; 5B stays open (an unimplemented command can be named, `:ca` → `:cabbrev`) | **recommended** |
| T2. Implemented rows only, generated. The generator computes each row's `min` over the full nvim order and emits only the rows the generator is told are implemented (~100) | today's shape, with the hand measurement replaced | C1–C3 and C7 as T1: a test can check the implemented set against the inventory just as well, and the generated rows *are* the completion list, so there is no second source | viable; loses only two things: every new family needs a regeneration (the generator's implemented list changes with each verb), and 5B is closed |
| T0. Hand-maintained rows (today) | `COMMANDS` with hand-entered `min` | nothing new | rejected (Q1 A) |

T1 wins because what it costs is negligible: a static array of ~557 small structs (about 20 KB in the binary),
built at compile time, with no startup work and a scan bounded by the `cmdidxs` start. In return a family lands
without touching generated code, and 5B can still be chosen later. Under the recommended 5A, the 5B point has no
effect today.
- `RUSE_COMMANDS` stay outside nvim's namespace and match only their exact spelling. They are checked first,
  and the generator **fails** if any of them resolves to an nvim command at the pinned version. Today none does
  (§ 3.1). A future nvim built-in named `:format` would therefore be caught at the pin bump and never shadowed
  silently.

### 5.3 Q3: where `|` splitting sits

| Option | Behavior | Verdict |
| --- | --- | --- |
| P1. Eager split before resolution (today) | needs a guessed own-bar list; an unknown command cannot own the rest (N1, N2, N5) | rejected |
| **P2. Lazy, per command, after resolution (nvim's `do_one_cmd`)** | the front end returns `next: Option<&str>`; `run_ex_pieces` runs the first command, then parses `next` | **recommended** |
| P3. Eager split after resolving every piece up front | gives the same pieces as P2 today, but parses piece 3 before piece 1 has run | rejected |

**Why lazy.** Parsing a piece can depend on state that an earlier piece on the same line sets. In nvim,
`:set cpo+=b | …` changes how the next piece treats `\|`. User commands defined earlier on the line would change
lookup (if ruse admits them, D-039), and so would anything else that later reads options while parsing. P2 is
also exactly `do_one_cmd`'s contract (§ 3.3), so the oracle needs no reasoning about ordering. P3 would need a
proof that no parse reads mutable state; P2 makes that proof unnecessary.

**Where the unparsed rest lives.** It is held **per nesting level**, not in one session field. A `:` line
re-enters the loop from inside a command: `:normal :2d|3d<CR>` runs an inner line while the outer line's
rest waits, and each `:g` match runs its payload as a line. So the rest is a local of the `run_ex_line` frame
that is parsing it (today `run_ex_pieces`'s `pieces` iterator), and an inner line gets its own frame and its own
rest. When a frame has to stop for input, its rest moves into the object that stops it:

- **Nested lines run synchronously.** `:normal` feeds its keys in a synchronous pass (`normal_pass`), and #1650
  does not change that: its `View::typeahead` is only a flag that groups Insert-mode chars into one run for
  `'.`, with no queued batch. A `:` line inside the keys therefore runs to completion *inside* that pass, in its
  own frame, while the outer frame's rest stays a local that waits on the call stack. The same holds for each
  `:g` match. No continuation object is needed, and slice 1b has no ordering dependency on #1650.
- **A prompt in an inner frame.** The prompts (backwards range `SwapPrompt`, `'confirm'` `ChangedPrompt`, the
  `:s///c` loop) stop the frame that raised them. Today only that innermost frame's rest is saved
  (`pending: Vec<String>`), and the outer frames' rests are lost when the stack unwinds. Under this RFC the
  prompt saves **a stack of rests**, innermost first: `pending: Vec<String>` holds one unparsed rest per frame
  between the prompt and the typed line. When the prompt is answered, the innermost rest runs in a fresh frame,
  and when it finishes, the next outer rest runs, and so on. That is the order the synchronous stack would have
  used. Declining or quitting the `:s///c` loop (`n`, `l`, `q`, `<Esc>`) ends only that substitute: the
  stack of rests still runs. Measured in nvim 0.12.6 on `ax,b,ax,z`: `:s/a/b/c|$d` runs `$d` after `y`, `l`,
  `n`, `q` and `<Esc>`, and `:g/a/s/a/b/c|s/x/X/` answered `nn` still runs the payload's rest for each match.
  **Measured in slice 1b** (nvim 0.12.6, `i609_*` fixtures and headless probes); these replace the
  unmeasured parts of the rule above:
  - `SwapPrompt`: `y` runs the swapped command, its line's rest, then the outer rests. `n`, `<Esc>` and
    `CTRL-C` drop the command **and its own line's rest only**; the frames around it go on
    (`:exe "normal :2,1d|3d\<CR>n"|$d` still runs `$d`).
  - A prompt raised inside a `:normal` pass does **not** end the pass: the pass's next key answers it and the
    remaining keys still run (`:normal :2,1d|3d^My` swaps, runs `3d`, then the keys after `y`). A prompt the
    keys leave unanswered is declined by the pass's closing `<Esc>`, as `n`.
  - Inside a `:g`, nvim does not ask at all: a backwards range is `E16: Invalid range`.
  - A `:s///c` loop inside a `:g` keeps prompting for each remaining match and runs the payload's rest after
    each, inside the `:g`. ruse cannot resume a `:g` after the loop yet (#1978), so a loop a `:g` started
    keeps no rest at all (the behaviour before slice 1b) rather than running one once, outside the `:g`.
  - `CTRL-C` typed into the `:s///c` loop acts as `q` (the rest runs). A real interrupt (`got_int`) is not
    observable through the headless oracle; ruse leaves the loop's `CTRL-C` as before.
  - `ChangedPrompt` (`'confirm'` dialog) could not be measured headless (the dialog does not read the fed
    keys); ruse keeps today's rule: a successful answer runs the command and every rest, cancel drops them.
  Fixtures in slice 1b: `:s/a/b/c|$d` answered `y`, `n`, `q` and `<Esc>`; `:2,1d|2d` answered `y`, `n`, `<Esc>`;
  `:normal :2,1d|3d^M` answered `y`, `n` and unanswered; `:g/c/2,1d|1d`.
- **Fixtures for nesting:** `:normal :2d|3d<CR>` (the inner line runs both pieces), `:g/x/s/x/y/|s/y/z/` (the
  payload's bar belongs to the payload), and `:2d|normal x|3d`. `:normal` has no `TRLBAR`, so the last one
  runs `:2d` and then gives `:normal` the keys `x|3d`. `3d` is never an Ex command there.

`:g`'s per-line payload (`ex/substitute.rs:277`, `app/session/nested.rs:340`) and `:` completion (#613) switch
to the same front end.

### 5.4 Q4: where modifiers sit

The front end parses them first (before the range, as now), extended to all 24 (§ 3.4) with counts, glued
forms, the `'<,'>` hoist, modifier-only lines and the `:hide` rule. The front end returns an `ExModifiers`. The
session applies it around the command as `run_ex_pieces` does today. Modifiers that change editor state
(`keepjumps`, `lockmarks`) go through the trace as `ExCmd`s (RFC-0020 R6), as `ExCmd::KeepJumps` already does.

### 5.5 Q5: the message for a known command ruse does not implement

- **5A (recommended):** `E492: Not an editor command: {text}`, with `{text}` as nvim quotes it (§ 3.1 step 6:
  after the modifiers, range kept, `|` included). The E-number stays the same for the oracle, users' muscle memory and `:silent!` scripts.
- 5B: `E492: Not an editor command: ca (:cabbrev is not implemented in ruse)`: better than vanilla and honest,
  but it adds text that oracle comparisons have to ignore.
- Maintainer choice. 5B can be added later without changing anything else in this RFC.

### 5.6 The recommended pipeline

```
typed line ──► session::execute_ex(text)
                 rest = text
                 loop:
                   input::ex_front::parse_one(rest)            pure: &str → Front | FrontError
                     1. modifiers   (cmdmods table; '<,'> hoist; counts; glued)
                     2. range text  (range_len — unchanged; not resolved here)
                     3. address-only?  ""/"|"/'"' after the range → AddressOnly{print: bool}
                     4. command     (find_ex_command over ex_table.rs; RUSE_COMMANDS exact first)
                                    → Builtin(CmdId) | RuseOwn(&str) | Unknown(text after modifiers)
                     5. bang        (E477 unless BANG)
                     6. argument    TRLBAR → separate_nextcmd rules; own-bar commands → their scanner;
                                    usefilter (w !, r !, r!) → to end of line
                     → Front { mods, range: &str, addr_type, cmd, bang, arg: &str, next: Option<&str> }
                   app::ex_range::resolve(range, addr_type)    needs the document: stays in app
                   family parser(cmd, range, bang, arg) → Ex   (slices 1a/1b: via the bridge below)
                   abandon gate, expand (slice F: by XFILE), execute_ex_parsed → ExCmd/Command
                   stop on error/quit/prompt; else rest = next
```

**Characters, not bytes (#1642).** Since #1956 the command line can hold a raw byte as its Latin-1 char
(U+0080–U+00FF). The front end therefore walks `char`s, never bytes: the CTRL-V skip steps over one char, the
`"` and `|` checks compare chars, and "is a letter" for command words is `is_ascii_alphabetic`, so a Latin-1
char (`é`, `ÿ`, U+00A0) ends a word as nvim's `ASCII_ISALPHA` does. A byte-indexed scan would split a
multi-byte char or read `0xC3` as part of a word.

**The bridge (slices 1a/1b; removed family by family).** Until a family moves to the structured input, the front end rebuilds the
spelling the legacy parser expects: `{range}{canonical}{!}{arg}`, where `canonical` is today's
`COMMANDS.canonical`. It then calls `parse_ex` on that one command. Every legacy parser therefore sees exactly
the string it sees today, minus the `|` tail (§ 7, DT-2). Later slices move families to
`parse(cmd, range, bang, arg)` one at a time and delete their spelling tables.

## Guide-level explanation

What changes for a user, by slice:

- Slice 1a: nothing visible (the resolver is replaced; DT-1 proves it).
- Slice 1b: `:"note` is a comment, and `:2y "|put` no longer puts. `:2|` prints line 2. `:2d|` does not
  error. `:terminal make|tee log` passes the whole pipeline to the shell. `:sort /a|b/` no longer errors (as
  in nvim the bare `|` is literal, so on most buffers nothing matches and the order is kept). `:foo|2d` and
  `:silent! foo|2d` report `E492: Not an editor command: foo|2d` (hidden under `:silent!`) and do not delete.
- Slice 2: `:'<,'>silent d` from Visual mode, `:silent!2d`, `:2verbose set ts?`, `:lockmarks`, `:noswapfile e x`,
  and `:vertical split`/`:topleft split`.
- Slice 3: `:noh x` reports `E488` and `:2ascii` reports `E481`, as nvim does. `:bd 2`, `:3bn`, `:sp file`,
  `:2close`, `:enew!`, `:marks ab`, `:reg a` and `:goto 40` work.
- Slice 4: the missing text commands (`:center`, `:left`, `:right`, `:uniq`, `:smagic`, `:snomagic`, `:~`,
  `:iput`, `:append`, `:insert`, `:change`, `:@`).

## Reference-level explanation

### R1. The generated table

- The extractor (`extract_ex_commands`) adds generated fields to each `ex_command` item: `order` (0-based
  index in `ex_cmds.lua`), `flags` (a list of names, for example `[RANGE, BANG, TRLBAR, COUNT]`) and `min_abbrev`
  (int). `HUMAN_FIELDS` is unchanged, so classification survives regeneration as it does today. The slug fix
  gives `<`/`>` the ids `nvim.ex.x3c`/`nvim.ex.x3e`. It lives in `extract_ex_commands` and applies only to names
  that are exactly `<` or `>`; the shared `_slug` is unchanged, because it also builds the 133 `nvim.key.*` ids
  that contain `<…>` key notation.
- `min_abbrev` is computed by `find_ex_command`'s rule over `order` (with `one_letter_cmd` and `def`). When
  `nvim --version` equals the pinned `version_label`, every value is also checked with `fullcommand()`, and the
  run fails on any difference. Measured now: the 85 existing rows equal the algorithmic result.
- `tools/parity/gen_ex_table.py` writes a new `ex_table.rs` in `apps/tui/src/input/`:
  `pub(crate) static EX_TABLE: [ExDef; 557]` plus `pub(crate) enum CmdId`, a `@generated` header naming the pin
  SHA, and a content hash. `ruse gov check` gains `ex_table_sync`, which fails when the file differs from the
  inventory.
- The generator fails if a `RUSE_COMMANDS` word resolves to an nvim command (`fullcommand(word) != ""` by the
  table rule).

### R2. The resolver

`resolve(word_start: &str) -> (Resolved, usize)`. It returns `RuseOwn` for an exact `RUSE_COMMANDS` word
followed by a non-letter (or `-`, for `config-reload`). Otherwise it follows nvim § 3.1 steps 1–4 over
`EX_TABLE`. Uppercase words other than `N…`/`Next` are `Unknown`; there are no user commands. When user commands
come (plugin API, deferred by D-039), they must start with an uppercase letter (nvim E183) and resolve after
the built-ins, and E464 then becomes reachable. The resolver leaves that hook and nothing else.

### R3. Argument boundary

Applied per `CmdId`, in this order: `TRLBAR` (with `NOTRLCOM`, `CTRLV`, `:@"`), then the own-bar commands, which
use their existing scanners (`:s`/`:&`/`:~`/`:smagic`/`:snomagic` after flags and count; `:sort` after its
pattern; `:g`/`:v`/`:normal`/`:!`/`:terminal`/`folddo*` to the end), then `usefilter`. One of ruse's own rules is
kept: in a `:s` pattern a `\|` keeps its backslash. That matches nvim, because `:s` has no `TRLBAR`, so the
backslash-removal step never sees it.

### R4. Generic checks from flags (slice 3)

E477 (bang), E481 (range), E471 (`NEEDARG`), E488 (trailing text without `EXTRA`), E939/E16 (count), register
reading (`REGSTR`), `ZEROR` and `DFLALL`. They run in the front end before the family parser. A family parser
then sees only arguments that are well-formed in shape. Per-verb copies of these checks are deleted as each
family moves over.

### R5. Address types

`Front.addr_type` is passed to `app::ex_range`. Lines are resolved as today. For `ADDR_BUFFERS`, `ADDR_WINDOWS`
and `ADDR_OTHER`/`ADDR_UNSIGNED`, the number is passed through unresolved as a count (N11: `:2bn`, `:1close`,
`:3b`). `ADDR_TABS*`/`ADDR_ARGUMENTS`/`ADDR_QUICKFIX*` belong to commands ruse lacks. Their rows exist, so they
resolve, but they have no family.

## 6. Slices

Sizes count hand-written lines. The generated `ex_table.rs` (~600 lines) and inventory field additions are
reported apart. Every slice adds nvim oracle inputs to `tools/parity/fixtures/nvim/i609.jsonl` (or `i610.jsonl`)
before the fix, per AGENTS.md, and re-verifies its census items' premise on main first.

### Slice 1a: table and resolver, no behavior change (`feat/609-ex-table`, ~700)

- Extractor fields and the scoped slug fix (`<`/`>` only, in `extract_ex_commands`); `gen_ex_table.py`;
  `ex_table.rs`; `gov check ex_table_sync`; the `RUSE_COMMANDS` collision check.
- The resolver (R2) replaces `resolve_command_word`'s body. It still returns the canonical spelling, so
  `split_bar`, `strip_modifiers` and every parser are untouched. The old body moves to `#[cfg(test)] mod legacy`.
- **How `:sig` keeps E471.** Today it is a literal arm (`"sig" | "sign"`, `input/ex.rs:623`), and the generic
  `NEEDARG` check arrives only in slice 3a. Slice 1a adds a separate `STUB` set, next to `IMPLEMENTED` but not
  part of it, holding `CmdId::sign` and nothing else. A stub reads the table's `NEEDARG` bit for its command
  only. With no argument it gives `E471: Argument required`. With any argument it gives the same E492 as legacy,
  as `:sign list` does today. The literal arm is deleted. Because `sign` is not in `IMPLEMENTED`, slice 5's
  two-way C7 test does not force `nvim.ex.sign` to `targeted` (it can be `deferred`), and completion (SE5) does not
  offer `:sign`. In slice 3a the generic `NEEDARG` check covers every non-implemented row and `STUB` is deleted.
  The stub's error texts must equal legacy's byte for byte: DT-2 carries `:sig`, `:sign`, `:sig list` and
  `:sign list` (legacy: `E471: Argument required`, `E471: Argument required`,
  `E492: Not an editor command: sig list` and `E492: Not an editor command: sign list`).
  `:ca`/`:cabbrev`/`:cabbr…` resolve to `CmdId::cabbrev`, which is in neither set, and give E492 as today.
- Census items: pins for `.sign` and `.cabbrev` (routing only; neither command is implemented).
- Tests: DT-1 (expected diff: empty); every prefix of `sign`, `cabbrev`, `codeaction` and each `RUSE_COMMANDS`
  word; the `fullcommand()` property (`resolve(name[..min]) == name`, and `resolve(name[..min-1]) != name` where
  `min > 1`) over all 557 rows.

### Slice 1b: lazy `|`, `"` comments, address-only lines (`feat/609-ex-bar`, ~1,100)

- `input/ex_front.rs`: steps 2–4 and 6 of § 5.6, working on chars (§ 5.6). Modifiers stay on
  `strip_modifiers` until slice 2. Also the bridge, and the E492 text as nvim quotes it (§ 3.1 step 6).
- `run_ex_pieces` becomes a lazy `run_ex_line` frame holding its own rest (§ 5.3). The prompts hold the stack
  of rests (innermost first). The `:g` payload path and `split_bar`'s callers are moved over, and `split_bar`
  moves to `mod legacy`.
- **Acceptance tests, first:** the two data-changing rows, `:silent! foo|2d` (N5: line 2 must survive) and
  `:2y "|put` (N3b: nothing is put). Then N1–N4, N8 (as an address-only line), N9 and the nesting fixtures
  of § 5.3.
- Census items: `nvim.ex.global`, `.vglobal`, `.substitute`, `.sort`, `.terminal`, `.normal`, `.x21`, `.x26`,
  `.x3d`, `.print` (`:2|`), `.delete` (`"`, `\|`).
- Tests: DT-2 and DT-3 (§ 7); i609 fixtures for N1–N5, N3b and N9.

### Slice 2: modifiers to nvim's table (~900)

- All 24 entries of `cmdmods` (§ 3.4); `'<,'>` hoist; counts; glued forms; `:hide` modifier rule. (Slice 1b
  already makes a modifier-only line an address-only no-op.)
- Semantics. `lockmarks`: save mark line numbers before the command and restore them after, as an `ExCmd`
  through the trace. `noswapfile`: buffers opened by the command get no journal (`write_opts.swapfile`).
  `sandbox`: refuse commands with `MODIFY` and without `SBOXOK` (E48). The split modifiers (`aboveleft`,
  `belowright`, `topleft`, `botright`, `vertical`, `horizontal`, `leftabove`, `rightbelow`) apply to ruse's
  split family. `browse` is accepted with no effect (there is no GUI). `tab N` is accepted with no effect
  (ruse has no tab pages; see the open questions).
- Fixes N6 and N7. Census items: `nvim.ex.silent`, `.unsilent`, `.verbose`, `.noautocmd`, `.keepjumps`,
  `.keeppatterns`, `.keepalt`, `.keepmarks`, `.lockmarks`, `.noswapfile`, `.confirm`, `.filter`; also the
  census-only `.sandbox`, `.browse`, `.hide`, `.tab`, `.aboveleft`, `.belowright`, `.topleft`, `.botright`,
  `.vertical`, `.horizontal`, `.leftabove`, `.rightbelow`.

### Slice 3a: generic argument contract + buffer/window verbs (~1,200)

- R4 and R5; families `buffer`, `window`, `listing` moved off the bridge.
- Fixes N10 and N11. Census items: `.bdelete`, `.bnext`, `.bprevious`, `.buffer`, `.split`, `.vsplit`, `.close`,
  `.only`, `.enew`, `.nohlsearch`, `.ascii`, `.jumps`, `.checkhealth`.

### Slice 3b: listing arguments and the remaining argument forms (~1,000)

- `:marks {arg}`, `:reg`/`:di {arg}`, `:digraphs {char1}{char2} {number} …`, `:go[to] [N]`.
- Bare `:r`: reverse the "documented non-goal" only if the maintainer agrees (open question 2).
- Census items: `.marks`, `.registers`, `.display`, `.digraphs`, `.goto`, `.read`; re-verify `.yank`, `.join`,
  `.put`, `.z`, `.number`, `.list`, `.x23` and `.empty`→`.x3c`/`.x3e`, which are fixed today and only get pinned.

### Slice 4a: line-transform commands (~1,100)

- `:[range]ce[nter]/ri[ght]/le[ft] [width]`, `:[range]uniq[!] [flags] [/pat/]`, `:sm[agic]`/`:sno[magic]` (`:s`
  with the magic level fixed), `:~` (substitute with the last search pattern), `:[line]ip[ut][!] [x]`. Each
  emits a transaction through `ExCmd` (one undo step).
- Census items: `.center`, `.left`, `.right`, `.uniq`, `.smagic`, `.snomagic`, `.x7e`, `.iput`.

### Slice 4b: line-collecting and re-entering commands (~1,200)

- `:a[ppend]`, `:i[nsert]`, `:c[hange]`: the command line stays open and collects lines until a lone `.`
  (an input-engine state that produces `Ex::Append { lines }`, so the document still changes only through
  `ExCmd`). `:[addr]@{reg}` / `:*`: run a register as Ex lines through the same front end, the way `:normal`
  re-enters (command-engine § 7.3).
- Census items: `.append`, `.insert`, `.change`, `.x40`.

### Slice 5: census classification of `ex_command` (governance only, ~300 + YAML)

- The whole-surface lock means one PR classifies all of `ex_command` (528 `unclassified` items).
  `IMPLEMENTED` rows become `targeted`, cited by F-026 `trace.parity` (F-009 keeps its census-N/A note, or
  points to F-026). The rest become `deferred`/`unsupported` with reasons. Ratchet ceilings are set to the
  actual counts.
- A Rust test reads the inventory and fails both ways: an `IMPLEMENTED` command whose item is not `targeted`,
  or a `targeted` item with no `IMPLEMENTED` row (C7). `STUB` commands, if any remain, are not `IMPLEMENTED` and
  must not be `targeted`.

### Slice 5x: `:earlier`/`:later` time units (core, separate)

Needs a timestamp on undo states in `crates/core` (`Ns`, `Nm`, `Nh`, `Nf`). It is a core change with its own
review and gets only its row from this RFC. Census items: `.earlier`, `.later`.

### Slice F: #610 file arguments on the front end

#610's remaining work is argument handling that nvim keeps in flags. It therefore lands on this front end, not
beside it. **Depends on slices 1a, 1b and 3a.**

- `XFILE`/`FILES`/`FILE1` drive one expansion stage. It replaces `expand_ex_args`'s per-variant match: `%`, `#`,
  `#n` and `#<n` (the last needs the old-files list), and the backtick-free subset of nvim's `expand_filename`.
- `ARGOPT` (`++ff`, `++enc`, `++bin`, …) and `CMDARG` (`+cmd`) are parsed once in the front end. Today
  `ex/file.rs` parses them per verb.
- `BUFNAME` (`:b name`), and `usefilter` already handled by slice 1b.
- Then #610's verbs as table rows plus family parsers: `:vie[w]`/`:sv[iew]` (needs a readonly buffer flag),
  `:lcd`/`:lch[dir]`/`:tcd`/`:tch[dir]` (window-local cwd; `:tcd` waits for tab pages, see the open
  questions), `:ol[dfiles]` (needs persistent history: out of scope here), and `:file`'s `[Not edited]`.
- Census items (#610): `.cd`, `.chdir`, `.checktime`, `.drop`, `.edit`, `.ex`, `.exit`, `.file`, `.find`,
  `.lcd`, `.lchdir`, `.oldfiles`, `.pwd`, `.saveas`, `.sfind`, `.sview`, `.tcd`, `.tchdir`, `.update`, `.view`,
  `.visual`, `.wall`, `.wq`, `.wqall`, `.write`, `.xall`, `.xit`. Already verified working: `:write`, `:w`,
  `:e %`/`:e #` (E499/E194 as nvim). Still `E492`: `:lcd`, `:tcd`, `:view`, `:oldfiles`, `:sv`.

## 7. Side effects, mitigations and rollback

### 7.1 Differential tests (old resolution vs new)

The legacy pipeline (`split_bar` → `strip_modifiers` → `resolve_command_word` → `parse_ex`) moves unchanged into
`#[cfg(test)] mod legacy`: the resolver in slice 1a, `split_bar` in slice 1b. It is deleted in the first slice
after 3b, so it guards one milestone.

- **DT-1, word level.** The inputs: every prefix of every one of the 557 nvim names; every `RUSE_COMMANDS`
  word and its prefixes; `s`+{every ASCII letter}{0–2 more}, `k`+{letter}, `d`+{`l`,`p`} glued forms; the
  non-alpha names. For each, legacy `resolve_command_word` is compared with the new resolver projected to the
  canonical spelling. **Expected diff: empty**, because all 85 minima already match (§ 1). Any diff must be in
  an allowlist entry that names its nvim evidence.
- **DT-2, line level.** The inputs are a **committed corpus file**, a new `dt2_lines.txt` next to `ex_front.rs` in `apps/tui/src/input/`
  (one Ex line per line, escapes as in the jsonl fixtures). It is written by `tools/parity/collect_ex_lines.py`,
  which collects: the string arguments of `parse_ex("…")` and `split_bar("…")` calls in `apps/tui/**/*.rs`;
  `:…<CR>` runs in key strings passed to `Headless::keys` in `apps/tui/tests/*.rs`; the `:`-led keys of
  `tests/parity/vim/fixtures/corpus.yaml` and `tools/parity/fixtures/nvim/*.jsonl`; and the probe lines of this
  RFC (§ 1, § 1.2). A `tools/tests` unit test re-runs the collector and fails when the committed file is missing a
  line, so new tests feed the corpus. The Rust test reads the file, runs each line through both pipelines and
  requires equal `Vec<(ExModifiers, Ex)>`, except for an allowlist of intended changes, each keyed to an N-id and
  an i609 fixture: N1–N5, N3b, N8 and N9 in slice 1b; N6 and N7 in slice 2; N10 and N11 in slice 3a.
- **DT-3, property.** A proptest generator over ranges, modifiers, table-prefix words and argument tokens,
  including `|`, `"`, `\|`, `/pat|x/`, `CTRL-V`, and **chars from U+0080–U+00FF** (the Latin-1 chars that
  #1642/#1956 put on the command line for raw bytes), placed inside command words, after `CTRL-V` and next to
  `"`/`|`. Properties: the new pipeline never panics or slices inside a char; a Latin-1 char always ends a
  command word; for a line with no `|`, `"`, `\` or modifier, new == legacy; `next` is always a suffix of the
  input at a char boundary. A regression file is committed as evidence.
- The oracle corpus (`tests/parity/`) and `ex_messages.rs` stay green unchanged. The new i609 fixtures turn
  each N-row into a parity case.

### 7.2 Side effects

| Id | Effect | Mitigation |
| --- | --- | --- |
| SE1 | An unknown command swallows the rest of the line: `:foo\|2d` and `:silent! foo\|2d` no longer delete | nvim behavior; fixes a silent data change (N5); DT-2 allowlist; release note |
| SE2 | `"` starts a comment after `TRLBAR` commands: `:2y "\|put` drops the `:put` | nvim behavior (measured); fixes a data change (N3b); fixture |
| SE3 | `\|` loses its backslash for `TRLBAR` commands | nvim behavior; `:s`/`:sort`/`:g` are not `TRLBAR`, so their patterns are untouched (R3) |
| SE4 | E492 quotes the line after the modifiers, range kept, `\|` included (`:silent foo\|2d` → `foo\|2d`, `:2foo` → `2foo`, `:tab 2 foo` → `2 foo`) | nvim behavior (§ 3.1 step 6); `ex_messages.rs` updated; fixtures for all three |
| SE5 | `:` completion (#613) and the `:g` payload change source | completion offers `EX_TABLE` names **filtered by `IMPLEMENTED`** (never a command ruse lacks, and never a `STUB` such as `:sign`), plus `RUSE_COMMANDS` and the modifiers ruse honors; coordinate with the #613 RFC (in flight on `rfc/613-cmdline-completion`) |
| SE6 | ruse's own lowercase commands could collide with a future nvim built-in | the generator fails at the pin bump (R1) |
| SE7 | The census inventory gains generated fields; two ids change (`nvim.ex.empty` → `x3c`/`x3e`) | the slug fix is scoped to `extract_ex_commands` and to names exactly `<`/`>`, so no `nvim.key.*` id moves (a global `_slug` change would rename 133); #1964 tracks the duplicate; a full regen rewrites every surface, so unrelated surface files are restored before committing |
| SE8 | Per-command cost: a ≤557-entry scan from the `cmdidxs` start | negligible next to execution; no benchmark gate needed |

### 7.3 Rollback

Every slice is one squash-merged PR and reverts on its own. In slices 1a/1b the legacy parsers stay in place
behind the bridge, and the table is additive, so reverting 1b and then 1a restores today's behavior exactly.
Nothing here touches a persistent format, the trace (which records resolved commands, RFC-0020) or config, so no
rollback needs a migration.

**Limit.** Going back to the hand-maintained `COMMANDS` table (if the generated table itself is rejected) works
only **before slice 3a**. Until then every parser still takes the bridge's canonical spelling, and DT-1 proves
`COMMANDS` equivalent, so `ex_table.rs` can be deleted and `COMMANDS` restored from `mod legacy`. From 3a on,
families read flags (`NEEDARG`, `EXTRA`, `COUNT`, `addr_type`) from `EX_TABLE` and no longer have spelling
tables, so rolling back means reverting 3a and every later slice first. The decision to keep the generated table
should therefore be confirmed before 3a starts.

## Reference Invariants

- **INV-CMD-SEMANTIC** (depends): the front end yields data that a family turns into an `Ex` and then an
  `ExCmd`/`Command`. Nothing parses into a document mutation directly.
- **INV-TXN / INV-ORIGIN** (depends): every slice-4 text command edits through a transaction (one undo step).
- **RFC-0020 R5/R6** (depends): Ex edits are in the trace as resolved commands. State-changing modifiers
  (`keepjumps`, `lockmarks`) go through `ExCmd`.
- **New, proposed INV-EX-TABLE:** command-word resolution and per-command argument rules come only from the
  generated table of the pinned nvim, plus `RUSE_COMMANDS`, which must not resolve in that table. `gov check`
  enforces it with `ex_table_sync` and the collision check.

## Failure modes & Recovery

- Stale table after a pin bump: `ex_table_sync` fails in `gov check`, and the build stays green but CI is red.
  Recovery: re-run the extractor and generator, then review the diff.
- A command whose argument scanner is wrong (an own-bar command treated as `TRLBAR`, or the reverse): DT-2/DT-3
  and the i609 fixtures catch it, because the classes come from nvim's flags and are not hand-listed.
- A bridge mismatch (the rebuilt spelling differs from what the legacy parser expects): DT-2 catches it.

## Security impact

None new. Shell-taking commands (`:!`, `:w !`, `:r !`, `:terminal`) keep their argument to the end of the line,
as nvim does. That fixes N1, where `:terminal a|b` ran `b` as an Ex command instead of passing it to the shell.
`sandbox` (slice 2) adds a refusal path; it removes no check.

## Performance impact

Negligible (SE8). The double `parse_ex` per command (abandon gate + execution) becomes one front-end parse.

## Compatibility & Migration

Interactive behavior changes only where § 1.2 shows ruse diverging from nvim. There is no file, trace or config
format change. `ex_command.yaml` ids `nvim.ex.empty` → `nvim.ex.x3c`/`nvim.ex.x3e` (nothing classified refers
to them today).

## Observability

`gov check ex_table_sync` reports the pin SHA and content hash of `ex_table.rs`. The DT-2 allowlist is the list
of intended behavior changes, and each slice's PR body reports it.

## Alternatives

Q1 A/C/D, Q2 T2 (implemented rows only, generated), Q3 P1/P3, and Q5 5B are in § 5. Another option is a hand-written
recursive-descent parser for Vim's whole Ex grammar, which nvim does not have either (its grammar is the table
plus per-command code). It gains nothing over B and loses C1/C2.

## Rejected approaches

- `build.rs` over the nvim checkout (C6).
- An eager split, before or after resolution (§ 5.3): parsing a later piece can depend on state an earlier
  piece sets.
- Keeping `min` per row by hand (§ 5.2): it re-measures nvim manually for every verb, and nothing detects
  drift.

## Trade-offs

- A 557-row table where ~100 rows have families costs about 20 KB of static data and no startup work. It does
  not add misroute protection (#1099's `min` already gives that, and T2 keeps it). Over T2 it buys only this: a
  new family needs no table regeneration, and 5B stays open (§ 5.2).
- The bridge doubles a string per command for the length of one milestone, in exchange for an exact
  differential guarantee.

## Re-evaluation conditions

- nvim changes `find_ex_command`'s rule or the `ex_cmds.lua` format (the extractor fails).
- ruse adopts user commands or a plugin command namespace (D-039 lifted): R2's hook, E464 and the case rule
  need a design pass.
- A second upstream (Vim proper) becomes a parity target with a different table.

## Open questions

1. Q5: 5A (E492 verbatim, recommended) or 5B (E492 + "not implemented in ruse")?
2. Bare `:r` (re-read the current file below the cursor): keep it a non-goal or implement it in slice 3b?
3. `:tab N {cmd}` and `:tcd`: accept with no effect until tab pages exist, or E492 them?
4. Should slice 5 (census) run before slice 2, so that every later slice moves census items from `deferred` to
   `targeted` as it lands?
5. RFC and D numbers: RFC-0030/0031 and D-071/072 are taken by in-flight branches (`rfc/1118-…`,
   `rfc/1011-…`), and `rfc/613-cmdline-completion` is in flight with no number yet. This draft uses RFC-0033 /
   D-074. Renumber at merge if needed.

## D-record draft

Recorded in `spec/DECISIONS.md` as D-074 on acceptance (2026-11-30); the text there is authoritative.

```markdown
## D-074 — Ex command lines are parsed by a front end over a table generated from nvim's ex_cmds.lua · open
- **Decision:** ruse parses a `:` line one command at a time, as nvim's `do_one_cmd` does: modifiers (all 24 of
  `cmdmods`), range text, command lookup, bang, and an argument whose `|`/`"` boundary comes from the command's
  flags (`TRLBAR`, `NOTRLCOM`, `CTRLV`, `usefilter`, nvim's own-bar commands). The rest of the line is parsed only
  after the command has run. Command lookup follows `find_ex_command` over all 557 commands of the pinned
  `ex_cmds.lua` (first match in table order, `one_letter_cmd`, `d{l,p}`). The table (order, flags, addr_type,
  `fullcommand()`-checked minimum abbreviation) is extracted into the census inventory, and
  a new `ex_table.rs` in `apps/tui/src/input/` is generated from it and checked in; `gov check ex_table_sync` fails when
  stale. ruse's own commands (`RUSE_COMMANDS`) match by exact spelling and must not resolve in the pinned
  table. The front end is pure (`input/`); range resolution and execution stay in `app/`, and the document
  changes only through `ExCmd`/`Command` transactions. A known-but-unimplemented command reports `E492`
  (open: verbatim or with a "not implemented" suffix).
- **Rollout:** slices 1a (table, resolver; no behavior change), 1b (lazy `|`, `"` comments, address-only lines), 2 (modifiers), 3a/3b (argument
  contract from flags, address types, missing argument forms), 4a/4b (missing text commands), 5 (census
  classification of `ex_command`), F (#610 file arguments on the front end); each guarded by a differential test
  against the legacy pipeline, kept as `#[cfg(test)] mod legacy` for one milestone.
- **Re-evaluate if:** nvim changes `find_ex_command` or the `ex_cmds.lua` format; user or plugin commands
  are admitted (D-039 lifted); a second Ex upstream becomes a parity target.
- Refs: RFC-0033, #609, #610, #613, D-043,
  D-061 (RFC-0020), F-026, F-008, F-009.
```
