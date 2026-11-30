---
doc: rfc
project: ruse
title: "RFC-0032: One completion engine for the Vim command line and the Emacs minibuffer"
summary: >
  #613 lists 25 census items for command-line completion. #1108 already ships nvim's default completion on the
  `:` line (Tab, S-Tab, CTRL-A/D/L/N/P, the popup menu), but nothing is settable, incsearch has no CTRL-G/T,
  `'cedit'` is fixed, and `M-x` has no completion at all. This RFC makes the existing engine in
  `input/complete.rs` profile-neutral (sources, matching, ordering), puts the Vim wildmenu and the Emacs
  minibuffer on top of it as two drivers, records nvim 0.12.6 and Emacs 31.1 ground truth, and cuts the rest
  of the work into eight slices.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/input-engine.md
  - ../../design/command-engine.md
  - ../../parity/emacs.md
  - ../../../spec/PRD.yaml
  - ../../../spec/config-schema.yaml
  - ../../../spec/DECISIONS.md
  - ../accepted/RFC-0004-input-profiles.md
  - ../accepted/RFC-0014-emacs-input-profile.md
  - ../accepted/RFC-0017-better-than-vanilla-defaults.md
  - ../accepted/RFC-0027-cmdheight-shortmess-pager.md
---

# RFC-0032: One completion engine for the Vim command line and the Emacs minibuffer

- **Status:** proposed: D-073 (draft text in §D-record draft) open, waiting for the maintainer
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-30
- **Decision link:** D-073 (draft; not yet in `spec/DECISIONS.md`)

<!-- Hard-to-reverse: the completion contract that every later source (LSP, project files, help tags, user
     commands, M-x names) plugs into, and the boundary that keeps it free of input-profile knowledge
     (EMACS-MINI-1 "single contract", command-engine.md CMD-4). -->

## Summary

ruse keeps the completion engine it already has (`apps/tui/src/input/complete.rs`, #1108) in `apps/tui`
and splits it into two layers:

- **The engine** (profile-neutral): candidate **sources** (Ex commands, options and their values, files,
  buffers, and later help tags, user commands and `M-x` names), plus one **matcher** that filters and orders
  candidates under a **policy** (match style, case rule, ignore globs, demoted suffixes, order). It knows
  nothing about keys, escaping, `'wildmode'` or `completion-styles`.
- **Two drivers**: the Vim wildmenu (Ex-line parsing, file-name escaping, the `'wildmode'` state machine,
  the popup menu or status-line bar) and the Emacs minibuffer (`minibuffer-complete` on TAB, the
  `*Completions*` listing, `[No match]`). Each driver turns its own options into a policy and calls the same
  engine.

The work is cut into eight slices. Slice 1 makes `'wildmode'`, `'wildmenu'` and `'wildchar'` settable on
top of today's behaviour, so it is useful alone. Emacs `M-x` completion is slice 6.

## Motivation / Problem

### What exists today (code at `origin/main` fcaa6377)

| Piece | Where | What it does |
| --- | --- | --- |
| Completion engine | `apps/tui/src/input/complete.rs` (832 lines) | `context()` parses an Ex line the way nvim's `set_one_cmd_context` does (modifiers, range, command, the argument after the last `\|`) into an `Expand` context. `Completer` asks an ordered list of `CompletionSource`s (`CommandNames`, `FileNames`, `BufferNames`, `OptionNames`). `Completer::register` puts a new source first. `CompletionContext` is the trait the session implements for buffers, `%`/`#`, option values and the file system. Helpers: `longest_common` (CTRL-L), `list_columns` (CTRL-D), `parent_word` (`<Up>` in the file wildmenu), `escape_file`. |
| Wildmenu state | `apps/tui/src/input/cmdline.rs:43-69,144-200` | `CmdLine.wild: Option<Wild>` (original line, word span, items, selection, `files`), `listing` for CTRL-D, `start_wild`, `wild_step`, `wild_cancel`. |
| Key paths | `apps/tui/src/input/feed_cmdline.rs:53-156,348-373` | `cmdline_complete(WildKey, ctx)` implements nvim's defaults (`wildmode=full`, `wildoptions=pum`). `feed_wild` handles Tab, CTRL-N/P, `<Left>`/`<Right>`, CTRL-E/Y and `<Up>`/`<Down>` directory walking. Tab, S-Tab, CTRL-I, CTRL-D, CTRL-L and CTRL-A become `Feed::CmdlineComplete` only on a `:` line that is not `M-x` and not `=` (line 359). |
| Session glue | `apps/tui/src/app/session/keys.rs:559-570`, `app/session/cmdline_ctx.rs` | `ExCompletion` implements `CompletionContext` over the workspace. |
| Popup menu renderer | `apps/tui/src/ui/render/chrome.rs:43-120,203-254` | `paint_cmd_pum` paints nvim's `wildoptions=pum` menu above the line (min width 15, scrollbar, reverse-video selection). The CTRL-D listing is painted in columns above the line. |
| Tests | `apps/tui/tests/cmdline_completion.rs`, 29 `wild_*` oracle fixtures (`tools/parity/fixtures/nvim/02-legacy.jsonl`), unit tests in `complete.rs` | The fixtures copy the completed line into the buffer with `<Home>s/^/<End>/<CR>`, so the oracle can observe it. |
| `M-x` | `apps/tui/src/input/feed_cmdline.rs:275-282,546-556`; `input/emacs.rs:460,535` | `open_minibuffer` opens the same `CmdLine` with `mx: true`. `<CR>` resolves the name through `emacs_action_by_name` and then `emacs_command_by_name`. Both are `match` statements, so the set of names cannot be listed. TAB is not a completion key there (line 359 excludes `mx`). |
| Emacs file prompt | `apps/tui/src/app/session/emacs_files.rs:294` | `find-file`/`write-file` read a name through a separate `EmacsPrompt::ReadFile`, not `CmdLine`, with no completion. |
| `q:` | `apps/tui/src/input/cmdwin.rs`, `feed_cmdline.rs:193-273` | A read-only list of the history plus an empty last line. `<CR>` runs a line. Editing waits for a hostable editable buffer (PRD F-026 AC3). |
| Glob matcher | `apps/tui/src/persist/backup.rs:564` `glob_match` | Vim file patterns (`*`, `?`, `[...]`, `\`), used today for `'backupskip'`. |
| Fuzzy scorer | `apps/tui/src/ui/picker.rs:14` `fuzzy_score` | The picker's scorer. It is not nvim's `fuzzy_match`. |

### Why the issue still looks open

The issue text was written by the 2026-11-02 audit at `a206cc9`, before #1108. Its second comment says what
#1108 shipped. So the premise "there is no completion yet" is **out of date** for the default Vim keys.
What is really missing (confirmed in the code above):

1. **Nothing is settable.** `'wildmode'`, `'wildmenu'`, `'wildoptions'`, `'wildchar'`, `'wildcharm'`,
   `'wildignore'`, `'wildignorecase'`, `'fileignorecase'`, `'suffixes'` and `'cedit'` are names in
   `input/nvim_options.rs` only. The defaults are constants (`complete.rs:345` `file_ignore_case`, `:411`
   `SUFFIXES`).
2. **Incsearch has no CTRL-G/CTRL-T.**
3. **`'cedit'` does not open the command-line window from the line.**
4. **`M-x` has no completion,** and its names cannot be listed (both registries are `match` arms).
5. **Source gaps:** value completion exists only for `'foldmethod'` (`complete.rs:336`), buffer names are not
   matched by full path, and there are no help tags or user commands. ruse has no `:help` and no `:command`
   (`input/ex_cmd.rs` has neither), so those two sources have nothing to complete yet.
6. **The engine is Ex-shaped.** `Item.text` is already escaped for an Ex argument (`FileNames` calls
   `escape_file`). An Emacs file prompt must not escape. Matching, case folding and ordering are inside each
   source, so the minibuffer cannot reuse them with a different policy.

The completion engine was built for the `:` line only because #1108 was scoped to nvim's defaults. The
census items for the options and for `M-x` were left for "later", which is this RFC.

### Pieces that can be reused

- `context()`, the four sources, `longest_common`, `list_columns`, `parent_word` and `escape_file`: unchanged
  in behaviour. They move behind the new boundary (slice 3 and slice 6).
- `CmdLine.wild` and `feed_wild`: become the Vim driver's state. Slice 1 extends them, it does not replace them.
- `paint_cmd_pum` and the CTRL-D listing painter: the Vim pum and the Emacs completion listing.
- `glob_match` for `'wildignore'`.
- The oracle fixture trick `<Home>s/^/<End>/<CR>` for everything the line shows.
- `CmdLine` itself for `M-x` (NAT-4 asks exactly for this: "wires onto CmdLine").

### Census items

The 25 items, and the slice that closes each:

| Item | Slice |
| --- | --- |
| `nvim.key.cmdline.Tab`, `.S-Tab`, `.c_I`, `.c_A`, `.c_D`, `.c_L`, `.c_N`, `.c_P`, `.other` | 1 (already behave as nvim at the defaults since #1108; slice 1 adds the `'wildmode'` paths and the census evidence) |
| `nvim.key.cmdline.x27wildcharx27`, `nvim.opt.wildchar`, `nvim.opt.wildmenu`, `nvim.opt.wildmode` | 1 |
| `nvim.opt.wildcharm` | 1 (option); effect test waits for user command-line mappings (`keymap.cmdline` is read but not installed) |
| `VIM-B-EX-4` | 1. The ID has no definition anywhere in `spec/` or `docs/`; it exists only in the audit's issue text. This RFC reads it as "Ex command-line completion" from the issue. |
| `nvim.opt.wildoptions` | 2 (`pum`, empty, `tagfile`, `exacttext`), 8 (`fuzzy`) |
| `nvim.opt.wildignore`, `nvim.opt.wildignorecase`, `nvim.opt.fileignorecase`, `nvim.opt.suffixes` | 3 |
| `nvim.key.cmdline.c_G`, `nvim.key.cmdline.c_T` | 4 |
| `nvim.opt.cedit` | 5 |
| `EMACS-MINI-1`, `NAT-4` | 6 |

## Evidence

Measured 2026-11-30 on macOS, so `'fileignorecase'` defaults to on. Two harnesses were used:

- **nvim v0.12.6 `--clean --headless`**. Keys go through `nvim_feedkeys(…, 'xt')`, as the oracle does. A
  `cnoremap <expr> <F2>` returns `""` and records `getcmdline()`, `wildmenumode()`, `pumvisible()` and
  `cmdcomplete_info()` between keys, so the probe key changes nothing.
- **tmux 60x14** (`nvim --clean`, `emacs -Q -nw`) for what only the screen shows: the menu, the bar, the
  listings and the command-line window. `'cedit'` can only be measured here: under `feedkeys` nvim is
  `ex_normal_busy` and ignores the cedit key.

The fixture tree is `alpha.c alpha.o alpha.txt alphabet.md Alpine.rs alps/ beta/ .hidden x.bak x.c x.h x.txt`
plus a two-line `tags` file. "ruse" is the current behaviour, from the code unless it says "test".

### Vim: keys and `'wildmode'`

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E1 | default (`full`, `pum,tagfile`) | `:e al<Tab>` | `e alpha.c`; menu open, item 0 selected; matches `alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o` | same line and menu (test); the **order** differs, see E28 |
| E2 | default | `<Tab><Tab><S-Tab>` after E1 | `alpha.txt`, `alphabet.md`, back to `alpha.txt` | same |
| E3 | default | `:e al<S-Tab><S-Tab>` | `alpha.o` (last, sel 5), then `alps/` | same |
| E4 | default | `:e alph` + 5×`<Tab>` | the four matches, then back to `e alph` with no selection | same |
| E5 | `nowildmenu` | `:e al` + 3×`<Tab>` | `alpha.c`, `alpha.txt`, `alphabet.md`; no menu (`wildmenumode()` 0) | not settable |
| E6 | `wim=longest:full` | `:e al` + 3×`<Tab>` | every Tab leaves `e alp`, menu shown with **no** selection; further Tabs do not select (tmux confirms) | not settable |
| E7 | `wim=longest:full,full` | `:e al<Tab><Tab>` | `e alp` + menu, then `e alpha.c` selected | not settable |
| E8 | `wim=longest,full` | `:e al` + 3×`<Tab>` | `e alp` with no menu; `alpha.c` menu sel 0; `alpha.txt` | not settable |
| E9 | `wim=list:longest` | `:e al<Tab>` | `e alp` and the matches listed in columns above it; no menu; more Tabs do the same | not settable |
| E10 | `wim=longest,list` | `:e al<Tab><Tab>` | `e alp`, no list; then the list | not settable |
| E11 | `wim=list:full` | `:e al<Tab><Tab>` | list shown, line stays `e al`; then `e alpha.c` with the menu | not settable |
| E12 | `wim=full,full` | `:e al<Tab><Tab>` | same as `full` | not settable |
| E13 | `wim=noselect:full` | `:e al` + 3×`<Tab>` | menu with no selection, line `e al`; then `alpha.c`, `alpha.txt` | not settable |
| E14 | buffers 1 `alpha.txt`, 2 `x.c`, 3 `alpha.c`, 4 `x.txt` opened about 1 s apart, current `x.c` | `:b <Tab>` | `wim=full:lastused`: `x.txt alpha.c alpha.txt x.c` (most recent other buffer first, the current one last). `full`: `alpha.txt x.c alpha.c x.txt` (buffer number). `wim=lastused` alone: inserts `x.txt`, no menu, a second Tab changes nothing. Buffers used in the same second keep buffer-number order (the timestamp has one-second resolution). | buffer-number order only |
| E15 | default | `:e al<C-a>` | `e alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o` | same |
| E16 | default | `:e al<C-l>`; and `<Tab><C-l>` | `e alp`. In the menu: the line stays `e alpha.c`, the menu **stays open** and the selection is cleared | first: same. Second: `feed_wild` closes the menu (`_ => cl.wild = None`) and then runs CTRL-L. Divergence by code reading, to confirm in slice 1 |
| E17 | default | `:e al<C-d>`; and `<Tab><C-d>` | list in columns, line unchanged. In the menu: the menu closes and the current text's matches are listed | same |
| E18 | default | `:e al<C-n>`; and `<Tab><C-n><C-p><C-p>` | without a menu CTRL-N is history (line unchanged with no history); in the menu: `alpha.txt`, `alpha.c`, then `e al` with no selection | same |
| E19 | default | `:e al<C-i>` | same as Tab | same |

### Vim: `'wildoptions'`

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E20 | `wop=` | `:e al<Tab><Tab>` | no popup (`pumvisible()` 0, `wildmenumode()` 1). The status line is replaced by the bar `alpha.c  alpha.txt  alphabet.md  Alpine.rs  alps/  >`, selected item highlighted, `>` when more follow; Tab moves along it | no bar renderer |
| E21 | default | `:e al<Tab>` | menu box above the command line, aligned with the completed word, `alpha.o` on the row next to the status line | same (`paint_cmd_pum`) |
| E22 | `tags=./tags` | `:tag al<C-d>` | with `tagfile`: header `tagname kind file`, rows `alpha    v alpha.c`, `alphabet f alpha.txt`. With `wop=pum`: `alpha     alphabet` | ruse has no `:tag` |
| E23 | `wop=pum,fuzzy` | `:set wlm<Tab>` | `wildmenu wildmode wildcharm` (fuzzy score order) | prefix only |
| E24 | `wop=pum,exacttext` | `:e al<Tab>` | same as E1 (`exacttext` only changes what is shown for regex-like matches) | n/a |

### Vim: files, case and order

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E25 | `wig=*.o,*.c` | `:e al<Tab>` | `alpha.txt alphabet.md Alpine.rs alps/` | not settable |
| E26 | `wig=*.txt,*.c,*.o,*.md,*.rs` | `:e al<Tab>` | only `alps/` left: inserted with no menu | not settable |
| E27 | `wig=*.txt,*.c,*.o,*.md` | `:e alpha.<Tab>` | every match ignored: no completion, line unchanged | not settable |
| E28 | default (`fic` on) | `:e Al<Tab>` | matches ignore case; order is **case-folded**: `alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o`; the typed `Al` is replaced by `alpha.c` | matches ignore case, but `FileNames` sorts byte-wise (`complete.rs:471`), so `Alpine.rs` would come first. **Divergence (code reading)**, fixed in slice 3 |
| E29 | `nofic` | `:e al<Tab>` | `Alpine.rs` not matched | n/a (`fic` is a constant) |
| E30 | `nofic wic` | `:e al<Tab>` | `Alpine.rs alpha.c alpha.txt alphabet.md alps/ alpha.o` (matched ignoring case, sorted byte-wise) | not settable |
| E31 | default `'suffixes'` (`.bak,~,.o,.h,.info,.swp,.obj`) | `:e x<Tab>` | `x.c x.txt x.bak x.h` | same |
| E32 | `su=` | `:e x<Tab>` | `x.bak x.c x.h x.txt` | not settable |
| E33 | `su=.txt` | `:e x<Tab>` | `x.bak x.c x.h x.txt` (`x.txt` demoted) | not settable |

### Vim: `'wildchar'`, `'wildcharm'`, `'cedit'`, sources

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E34 | `wc=<C-z>` | `:e al<C-z>`; `<Tab>`; `<S-Tab>` | CTRL-Z completes; Tab types a literal `^I`; S-Tab still completes (`alpha.o`) | Tab only |
| E35 | `cnoremap <F3> <Tab>` (also `cmap`) | `:e al<F3>` | types `^I`; a mapped Tab is not the wildchar | no user mappings |
| E36 | `wcm=<C-z>`, `cnoremap <F3> <C-z>`; or `wcm=<Tab>`, `cnoremap <F3> <Tab>` | `:e al<F3>` | completes (`alpha.c`, menu) | no user mappings |
| E37 | default (`cedit` = CTRL-F) | `:abc<C-f>`; `/abc<C-f>` | opens `[Command Line]` with `abc` as the current last line, cursor after it (tmux); the `/` line opens the search window | CTRL-F is not the cedit key on the line |
| E38 | `cedit=<C-y>`; `cedit=` | `:abc<C-y>`; `:abc<C-f>` | CTRL-Y opens the window; with an empty `'cedit'`, CTRL-F types `^F` | not settable |
| E39 | default | `:set wild<Tab>` | `wildchar wildcharm wildignore wildignorecase wildmenu wildmode wildoptions` | same (`OptionNames`) |
| E40 | default | `:set wim=<Tab>`; `:set wim=l<Tab>`; `:set wop=<Tab>`; `:set ve=<Tab>`; `:set wic=<Tab>` | `full longest list lastused noselect`; `longest list lastused`; `pum,tagfile` (the current value) then `fuzzy tagfile pum exacttext`; `block insert all onemore none NONE`; a boolean types `^I` | only `'foldmethod'` has values; boolean `^I` same |
| E41 | default | `:h wildmo<Tab>` | `h 'wildmode'` (help tag) | no `:help` |
| E42 | `command Foo …`, `command Foobar …` | `:Fo<Tab>` | `Foo Foobar` | no `:command` |
| E43 | default | `/al<Tab>` | nothing (no completion on a search line) | same |

### Vim: incsearch CTRL-G / CTRL-T

Buffer `x`, `foo 1`, `bar`, `foo 2`, `foo 3`; cursor on line 1 unless stated. Result is the cursor line after
`<CR>` (`[line, col]` where the column matters).

| # | Keys | nvim 0.12.6 |
| --- | --- | --- |
| E44 | `/foo<CR>`; `/foo<C-g><CR>`; `/foo<C-g><C-g><CR>`; `/foo` + 3×`<C-g><CR>` | 2; 4; 5; 2 (wraps with `'wrapscan'`) |
| E45 | `/foo<C-g><C-g><C-t><CR>`; `…<C-t><C-t><C-t><CR>` | 4; 5 (4, 2, then wraps to 5) |
| E46 | `/foo<C-t><CR>` from line 1; from line 3: `/foo<C-t><CR>`, `/foo<C-t><C-t><CR>` | 2 (does not move); 4 (does not move); 2. The first CTRL-T from the first match does not move. |
| E47 | `?foo<C-g><CR>` from line 5 | 2 (CTRL-G steps in the search direction) |
| E48 | `nowrapscan`, `/foo` + 3×`<C-g><CR>` | the third step stays on line 5; `<CR>` gives `E385: Search hit BOTTOM without match for: foo` and leaves the cursor at `[5,3]` |
| E49 | `/foo<C-g><C-g><CR>` then read `@/` and `histget('/')` | both `foo` |
| E50 | `/foo<C-g><CR>n` | line 5 (`n` continues from the stepped match) |
| E51 | `/foo/e<C-g><CR>` | `[2,2]`: with an offset typed, CTRL-G does not step |
| E52 | `d/foo<C-g><CR>` | deletes lines 1-3 (up to the stepped match on line 4) |
| E53 | `:s/foo<C-g>/X/<CR>` | line 2 becomes `X 1`: the step moved the cursor, and `:s` with no range ran on that line |
| E54 | `:g/foo<C-g>/d<CR>` | every `foo` line deleted; the step does not change `:g` |
| E55 | `noincsearch`, `/foo<C-g>` | types `^G` into the pattern |
| E56 | `/foo<C-g><C-g><Esc>` | cursor back on line 1 |

### Emacs 31.1 `emacs -Q -nw`, `M-x` TAB (brief)

Defaults read with `--batch`: `completion-styles` `(basic partial-completion emacs22)`, `completions-sort`
`alphabetical`, `completions-format` `horizontal`, `completion-ignore-case` nil, `completion-auto-help` t,
`completion-cycle-threshold` nil, `read-extended-command-predicate` nil.

| # | Keys | Emacs 31.1 |
| --- | --- | --- |
| M1 | `M-x forw TAB` | the input becomes `forward-` (the common prefix); no list yet |
| M2 | a second `TAB` | a `*Completions*` window: `Type M-RET on a completion to select it.`, `Type M-<down> or M-<up> to move point between completions.`, `14 possible completions:`, then names in horizontal columns, alphabetical, each with its binding in parentheses (`forward-char (C-f)`) |
| M3 | `M-x forward-wo TAB` | `forward-word` (unique match, inserted) |
| M4 | `M-x f-w TAB` | `basic` finds nothing, `partial-completion` matches: `22 possible completions:` (`faceup-write-file`, `find-file-other-window (C-x 4 C-f)`, …); input stays `f-w` |
| M5 | `M-x zzqq TAB` | ` [No match]` shown after the input for a moment |
| M6 | `M-x kill-r ?` | lists the 4 matches with bindings; the input does not change |

## Guide-level explanation

For a Vim user nothing changes until they set an option. `:set wildmode=longest:full,full`, `:set
wildoptions=` (the status-line bar), `:set wildignore=*.o`, `:set suffixes+=.log`, `:set wildchar=<C-z>` and
`:set cedit=<C-y>` all behave as in nvim (E5-E40). `/foo<C-g>` steps to the next match while typing (E44-E56).
Each option also has a config key (see Compatibility).

For an Emacs user, `M-x forw TAB` completes to `forward-`, a second TAB lists the matches with their key
bindings, and `f-w TAB` finds `forward-word` through `partial-completion` (M1-M6). The completion listing
appears above the minibuffer, in the area where the Vim CTRL-D listing appears.

A future source (LSP symbols, project files, help tags once `:help` exists) is written once and is
available to both profiles.

## Reference-level explanation

### 1. Where the engine sits

**In `apps/tui`, as a new module directory `input/complete/` (split from today's
`complete.rs`), not in `crates/core`.** Reasons:

- Every candidate table is a tui table: Ex command names (`input/ex_cmd.rs`), the option tables
  (`input/nvim_options.rs`, `input/set_cmd/table.rs`), the `M-x` registries (`input/emacs.rs`), buffer file
  names (`app::dispatch::Files`).
- Core is the editing kernel (document, transactions, registers, the editing grammar). Completion mutates
  nothing in the document. It only rewrites the command line, which `InputEngine` owns (F-026).
- D-039 collapsed the workspace to two crates. A third crate is not justified by one module.

The rule that matters is the boundary inside `input/complete/`. The engine part must not name a profile,
a key, an option name, or an escaping rule. A test enforces this (see §7).

### 2. Engine API (profile-neutral)

Sketch. Names can change in review; the split cannot.

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->
<!-- design-code-ack: Matches — the design is ahead of the code: today's `complete::Matches` carries `pum_at` (a Vim display detail that moves to the Vim driver), and the engine's `Matches` adds `common` (slice 3). -->

```rust
/// What is being completed. The driver decides this; the engine never parses a line.
pub enum Collection<'a> {
    ExCommand,
    Option { bool_only: bool },
    OptionValue { name: &'static str },
    File { dirs_only: bool },
    Buffer,
    HelpTag,          // source added when `:help` exists
    UserCommand,      // source added when `:command` exists
    EmacsCommand,     // the M-x names
    Arg { command: &'a str },
}

/// One request: the collection and the word typed so far, already UNESCAPED by the driver.
pub struct Query<'a> { pub collection: Collection<'a>, pub word: &'a str }

/// A raw candidate. No Ex escaping, no display decoration.
pub struct Candidate {
    pub value: String,             // the real name (a file name as on disk, unescaped)
    pub kind: Kind,                // Plain | File | Dir
    pub annotation: Option<String>,// e.g. the key binding of an M-x command
    pub last_used: Option<u64>,    // for `lastused`; None when the source has no such notion
}

/// How to filter and order. Built by a driver from its own options.
pub struct Policy {
    pub styles: Vec<Style>,        // tried in order; the first that matches anything wins (Emacs rule;
                                   // Vim passes exactly one style)
    pub case: Case,                // Exact | Fold
    pub ignore: Vec<String>,       // glob patterns, File only ('wildignore')
    pub demote: Vec<String>,       // suffixes sorted last, File only ('suffixes')
    pub order: Order,              // Source | Bytewise | CaseFolded | LastUsed | FuzzyScore
}

pub enum Style { Prefix, Substring, PartialCompletion, Emacs22, Fuzzy }

pub struct Matches {
    pub items: Vec<Candidate>,
    pub common: String,            // the longest common completion of `word` under the policy
                                   // (Vim CTRL-L / `longest`, Emacs try-completion)
}

pub trait Source {
    /// The candidates of `q.collection`, or None when this source does not serve it.
    fn candidates(&self, q: &Query<'_>, ctx: &dyn CompletionContext) -> Option<Vec<Candidate>>;
}

pub struct Engine { sources: Vec<Box<dyn Source>> }
impl Engine {
    pub fn register(&mut self, s: Box<dyn Source>);        // as today: a later source goes first
    pub fn complete(&self, q: &Query<'_>, p: &Policy, ctx: &dyn CompletionContext) -> Option<Matches>;
}
```

`CompletionContext` stays as it is, with two additions: buffer last-used times (slice 3) and the `M-x`
binding lookup (slice 6).

Matching rules that nvim applies per collection stay with the Vim driver's choice of `Style`: buffer names
use `Substring` (nvim matches anywhere, as `BufferNames` does today), everything else `Prefix`. `:set` short
option names (`ts` matches `tabstop`) stay inside the option source, because they are not a match style: the
source returns the candidates whose long or short name fits, and the policy's prefix test is done on the
name that fitted. Help-tag ordering (nvim's own heuristic) will be `Order::Source`, with the source sorting.

### 3. The two drivers

**Vim driver** (`input/complete/vim.rs` plus today's `feed_cmdline.rs` and `cmdline.rs` state):

1. `context()` (unchanged) turns the Ex line into a `Collection` and a word span.
2. It unescapes the word, builds the `Policy` from the options (table below) and calls `Engine::complete`.
3. It turns each `Candidate` into today's `Item { text, pum, list }`: `escape_file` for files, the `/` for a
   directory, the directory typed before the tail.
4. The `'wildmode'` state machine (§4) decides what the key does with the matches.
5. Display: `paint_cmd_pum` when `'wildoptions'` has `pum`, the status-line bar (E20) when it does not, the
   CTRL-D painter for `list`.

**Emacs driver** (`input/complete/minibuffer.rs`, `M-x` first, the file prompt later):

1. The prompt kind gives the `Collection` (`M-x` → `EmacsCommand`); the whole minibuffer text is the word.
   No escaping.
2. The policy comes from the Emacs variables (table below).
3. TAB (`minibuffer-complete`): no match → ` [No match]` (M5); one match → insert it (M3); several → insert
   `common` if it is longer (M1), else show the listing (M2); `?` always lists (M6).
4. The listing: `N possible completions:` and the candidates with their `annotation` in columns, painted by
   the CTRL-D painter above the minibuffer. Emacs uses a `*Completions*` window; a real window waits for the
   buffer arena work that `q:` also waits for. This is a documented divergence of the first Emacs slice.

### 4. Mapping options onto the engine

| Vim option | Engine / driver |
| --- | --- |
| `'wildmode'` parts `full`, `longest`, `list`, `noselect`, combined with `:` | Vim driver state machine. Tab number *n* uses part *n* (the last part repeats). Each part is a set of flags: `longest` inserts `Matches.common`; `list` shows the listing; `full` opens the menu on item 0; `noselect` opens it with no selection; `longest:full` inserts `common` and opens the menu with no selection, and later Tabs that use the same part do not select (E6). |
| `'wildmode'` `lastused` | `Policy.order = LastUsed` for `Collection::Buffer` (E14): the most recently used other buffer first, the current buffer last, ties in buffer-number order. |
| `'wildmenu'` off | the state machine inserts matches in turn with no menu (E5). |
| `'wildoptions'` `pum` / empty | display only (E20/E21). |
| `'wildoptions'` `fuzzy` | `Policy.styles = [Fuzzy]`, `order = FuzzyScore` (E23); not for files, as nvim. |
| `'wildoptions'` `tagfile` | display of CTRL-D for tags (E22). ruse has no tags, so it is accepted and listed as having no effect. |
| `'wildoptions'` `exacttext` | display only (E24). |
| `'wildignore'` | `Policy.ignore`, matched with `glob_match` against the candidate name. If every match is ignored, there is no match (E27). |
| `'fileignorecase'` | `Policy.case = Fold` and `order = CaseFolded` for files and buffers (E28/E29). |
| `'wildignorecase'` | `Policy.case = Fold` for files with `order = Bytewise` (E30). |
| `'suffixes'` | `Policy.demote` (E31-E33). |
| `'wildchar'`, `'wildcharm'` | key recognition in the Vim driver only (E34-E36). |

| Emacs variable (defaults, Emacs 31.1) | Engine / driver |
| --- | --- |
| `completion-styles` `(basic partial-completion emacs22)` | `Policy.styles = [Prefix, PartialCompletion, Emacs22]`, the first that matches wins (M4). |
| `completion-ignore-case` nil | `Policy.case = Exact`. |
| `completions-sort` `alphabetical` | `Policy.order = Bytewise` for `EmacsCommand`. |
| `completions-format` `horizontal`, `completion-auto-help` t | Emacs driver listing (M2). |
| `completion-cycle-threshold` nil | no cycling on TAB. |

These Emacs variables are fixed at their defaults in slice 6. Making them settable is not in #613.

### 5. Incsearch CTRL-G / CTRL-T and `'cedit'`

Neither is completion, but both are #613 census items on the same line.

- **CTRL-G / CTRL-T** (slice 4): the engine's `/`/`?` line keeps a *step* count, positive or negative. The
  frontend's incsearch preview (`app/session/event_loop.rs:553-575`) already finds the match for the typed
  pattern; it now finds the match that is *step* matches further in the search direction, with the rules of
  E44-E56: wrap only with `'wrapscan'`; the first CTRL-T from the first match does not move (E46); no step
  when an offset is typed (E51); without `'incsearch'` the key is typed (E55). On `<CR>` the search starts
  from the stepped match, so `d/foo<C-g>` and `n` use it (E50, E52). `@/` and the history hold the pattern as
  typed (E49). On a `:s`/`:g` line, E53 is copied (the step moves the cursor that `:s` uses).
- **`'cedit'`** (slice 5): the cedit key on a `:`, `/` or `?` line opens the existing `q:` window with the
  current line as its last entry and that entry selected (E37). An empty `'cedit'` types the key (E38). The
  window stays read-only until the editable command-line window lands; that is F-026 AC3's existing
  divergence, not a new one.

### 6. Option state

The options are session state, like `incsearch_on` (`app/session.rs:229`). `'wildmode'`, `'wildoptions'`,
`'wildchar'`, `'wildcharm'`, `'wildmenu'` and `'cedit'` are read by `InputEngine` (it owns the keys), so
the session pushes them into the engine when they change, the way `'tildeop'` and `'history'` are pushed
(`InputEngine::set_tildeop`, `set_history_len`).
`'wildignore'`, `'wildignorecase'`, `'fileignorecase'` and `'suffixes'` are read through
`CompletionContext` when a completion starts. `:set` validation copies nvim's errors, measured with `--clean`:
`E474: Invalid argument` for an unknown `'wildmode'` part (`wim=foo`), for five parts
(`wim=full,full,full,full,full`), for an unknown `'wildoptions'` flag and for `cedit=abc`; `'wildchar'` and
`'wildcharm'` take a key name such as `<C-z>` or a number, and `wc=foo` gives `E521: Number required after =`.

### 7. Regression guard

- **Boundary test:** a unit test in `input/complete/` asserts the engine files do not mention `'wild`,
  `escape_file`, `KeyCode`, `mx` or `emacs`. Crude, but it fails the PR that crosses the line.
- **Today's behaviour:** the 29 `wild_*` oracle fixtures and `tests/cmdline_completion.rs` stay green in every
  slice without edits; slice 3's refactor is behaviour-preserving except E28.
- **New ground truth:** each slice adds `tools/parity/fixtures/nvim/i613.jsonl` fixtures for what the line
  shows (with `<Home>s/^/<End>/<CR>`), and PTY tests for what only the screen shows (menu, bar, listing,
  command-line window), with the tmux captures above as expected rows.

## D-record draft

Not added to `spec/DECISIONS.md` by this PR. Proposed text:

> ## D-073 — Command-line completion is one profile-neutral engine with a Vim and an Emacs driver · proposed
> - **Decision:** Completion stays in `apps/tui` (`input/complete/`). Its engine is profile-neutral: sources
>   return raw candidates for a `Collection`, and one matcher filters and orders them under a `Policy`
>   (match styles, case rule, ignore globs, demoted suffixes, order). The engine knows no key, option name,
>   escaping rule or profile. The Vim wildmenu (Ex-line context, file-name escaping, the `'wildmode'` state
>   machine, popup menu or status-line bar) and the Emacs minibuffer (`minibuffer-complete`, the completion
>   listing, `[No match]`) are drivers that build a `Policy` from their own options and call the same engine.
>   A new source is written once and serves both profiles. Every Vim behaviour copies nvim v0.12.6 and every
>   Emacs behaviour copies Emacs 31.1, as measured in RFC-0032. The work lands in the eight slices of
>   RFC-0032. Full design: RFC-0032 (`docs/rfc/proposed/RFC-0032-cmdline-completion.md`;
>   the link is written relative to `spec/` when this record is added there).
> - **Reason:** #613. #1108 built nvim's default completion for the `:` line only, with matching and escaping
>   inside the sources, so neither the options nor `M-x` could reuse it. EMACS-MINI-1 and command-engine.md
>   (CMD-4) ask for one completion contract.
> - **Re-evaluate if:** a plugin API exposes completion sources (the `Source` trait becomes a protocol); the
>   palette (`ui/palette.rs`) is moved onto the engine; or a second frontend needs completion outside
>   `apps/tui`.

## Reference Invariants

- **INV-PROFILE-ISOLATION:** the engine has no keys. Vim keys stay in the Vim driver, Emacs keys in the Emacs
  driver; no key is added to the other profile's key space. The boundary test in §7 guards the engine.
- **INV-CMD-SEMANTIC / "input engines never mutate the document":** completion only rewrites the command
  line, which `InputEngine` owns. Incsearch stepping changes the preview and the search start, and the
  search still runs as today's `Command` (slice 4). `:s` in E53 runs through the existing Ex dispatch.
- **"Document never depends on View":** the buffer last-used time for `lastused` is workspace state next to
  the buffer list, not Document state.
- No new invariant.

## Failure modes & Recovery

- **A large directory:** `read_dir` is synchronous today, as in nvim. Completion of a directory with 100 000
  entries is slow but bounded by the file system. No cap is added; it is measured in slice 3 (§Performance).
- **An unreadable directory:** empty, as today.
- **A bad option value:** `:set` refuses it with nvim's error and keeps the old value.
- **`'wildchar'` set to a key the terminal cannot send:** completion stays reachable through S-Tab and
  CTRL-D/CTRL-L/CTRL-A, as in nvim (E34).
- **A source that panics:** no new handling; sources are in-process code like today.

## Security impact

None new. File completion already reads directories the user names. `'wildignore'` only hides names. No
candidate text reaches the terminal unescaped: the pum and listing painters already transcribe control
characters.

## Performance impact

- Matching is a linear pass over the candidates plus a sort, as today. `PartialCompletion` and `Fuzzy` are
  linear per candidate.
- `M-x` names are a static table of a few hundred entries.
- Slice 3 adds a bench (`python3 tools/ruse.py bench`) for `:e <Tab>` over 10 000 files, to confirm the policy
  layer costs nothing visible next to `read_dir`.

## Compatibility & Migration

- No stored format changes. The new things are `:set` options and config keys.
- **Config keys** (`spec/config-schema.yaml`, `editor.*` group like `editor.incsearch`, `derives_from:
  [F-026]`): `editor.wildmode`, `editor.wildmenu`, `editor.wildoptions`, `editor.wildchar`,
  `editor.wildcharm`, `editor.wildignore`, `editor.wildignorecase`, `editor.fileignorecase`,
  `editor.suffixes`, `editor.cedit`. Each lands with its slice.
- **Defaults:** nvim's (`full`, `pum,tagfile`, Tab, CTRL-F, the `'suffixes'` list, `'fileignorecase'` per
  platform). RFC-0017 allows better-than-vanilla defaults; this RFC does not propose any (Open question 1).
- **PRD F-026:** each slice adds a note and updates AC3's "remain deferred" sentence. F-012 gets a note in
  slice 6. **`spec/capabilities.yaml`:** no change (CAP-VIM-PROFILE already lists F-026).
- **EMACS-MINI-1, NAT-4** (`spec/parity-backlog.yaml`): their reasons are rewritten in slice 6 to point at the
  shared engine.

## Observability

- `:set wildmode?` and the others report their values; `:verbose set` names where they were set.
- The `M-x` listing shows the number of matches, as Emacs does.
- No logging is added.

## Alternatives

### Decision criteria (fixed before the options)

1. **C1 Parity is measurable.** Every Vim behaviour can be pinned by an nvim fixture or a PTY capture, every
   Emacs behaviour by a capture.
2. **C2 Profile isolation.** No Vim key, option or escaping rule in what the Emacs profile uses, and the other
   way round (INV-PROFILE-ISOLATION).
3. **C3 One contract.** A source written once serves both profiles (EMACS-MINI-1, CMD-4).
4. **C4 Reuse.** #1108's sources, state, renderer and 29 fixtures are kept, not rewritten.
5. **C5 Slices.** Each slice is a reviewable PR of up to about 1500 lines that is useful alone.
6. **C6 Reversibility.** A wrong choice can be undone inside `apps/tui` without touching core or a stored
   format.
7. **C7 No new dependency** (D-034).

### Engine placement and shape

| Option | C1 | C2 | C3 | C4 | C5 | C6 | C7 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **A. Profile-neutral engine in the tui module `input/complete/`, two drivers (recommended)** | yes | yes, by the boundary test | yes | yes | yes | yes | yes |
| B. Engine in `crates/core` | yes | yes | yes | no: the candidate tables (Ex, options, `M-x`) are tui tables and would have to move or be injected | slice 1 grows | harder: core API | yes |
| C. A second engine for the Emacs minibuffer | yes | yes | **no**: two contracts | partly | yes | yes | yes |
| D. Put the minibuffer on the picker/palette (`ui/picker.rs`) | Emacs: no (`fuzzy_score` is neither `basic` nor `partial-completion`) | yes | partly | no | yes | yes | yes |
| E. Keep `complete.rs` as is and add `if mx` branches | yes | **no**: Ex escaping and options leak into the Emacs path | yes | yes | yes | yes | yes |

### Display

| Option | Notes |
| --- | --- |
| **R1. Keep `paint_cmd_pum` for `wildoptions=pum` and add a status-line bar painter only for `wildoptions` without `pum` (recommended)** | nvim draws exactly these two (E20, E21). The pum is done and tested; only the bar is new (slice 2). |
| R2. Replace the pum with a new wildmenu line for everything | Loses nvim's default look (E21) and the shipped tests. |
| R3. Render the wildmenu in the picker overlay | Not what either editor shows. |
| **R-E1. Emacs listing through the CTRL-D listing painter (recommended for slice 6)** | Shows the same text as Emacs's `*Completions*` window (M2), in the place ruse already paints listings. |
| R-E2. A real `*Completions*` buffer in a window | Needs the editable secondary-buffer work that `q:` waits for. Re-evaluated when that lands. |

## Rejected approaches

- **Moving the engine to core (B):** completion does not touch the document; core would need the Ex,
  option and `M-x` tables or an injection layer for them.
- **A separate Emacs engine (C):** it contradicts EMACS-MINI-1's single contract, and every later source would be
  written twice.
- **`if mx` branches in today's code (E):** Ex escaping is in the sources, so the Emacs file prompt would get
  backslashes in file names.
- **Reusing the picker's `fuzzy_score` for `'wildoptions'` `fuzzy`:** its order is not nvim's (E23). Slice 8
  ports nvim's scorer instead.

## Trade-offs

- The engine/driver split is one more layer for a feature that works today at the defaults. It pays for
  itself at the first shared source (slice 6).
- The Emacs listing is not a real window in slice 6 (R-E1); `M-<down>`/`M-RET` in it are out of scope.
- `'wildoptions'` `tagfile` and help-tag and user-command completion are accepted with no effect until ruse
  has tags, `:help` and `:command`. They are listed as such, not claimed.
- `'wildcharm'` can be set in slice 1 but has no observable effect until user command-line mappings are
  installed.

## Re-evaluation conditions

- **User mappings land** (`keymap.cmdline` installed): add the E35/E36 tests for `'wildcharm'`.
- **`:help` or `:command` lands:** add their sources (E41, E42).
- **An editable command-line window lands:** `'cedit'` opens it in place of the read-only list; R-E2 becomes
  possible.
- **A plugin API exposes completion:** `Source` becomes a protocol; reopen D-073.
- **The palette moves onto the engine:** the one-contract goal of CMD-4 is complete.
- **nvim changes the wildmenu** (for example the `wildtrigger()` auto-completion that 0.12 added): re-probe.

## Open questions

For the maintainer, in D-073:

1. **Defaults:** keep nvim's `wildmode=full` and `wildoptions=pum,tagfile` (recommended, it is what #1108
   ships), or use RFC-0017 for a better-than-vanilla default such as `longest:full,full`.
2. **Config keys:** one `editor.*` key per option (recommended), or only for `'wildmode'`, `'wildoptions'`
   and `'wildignore'`.
3. **E28 (case-folded file order on macOS):** fix it in slice 3 (recommended), or file it now as its own bug
   in the next milestone.
4. **E16 (CTRL-L inside the menu):** fix it in slice 1 (recommended) once a fixture confirms it.
5. **Emacs listing:** R-E1 in slice 6 (recommended), or wait for R-E2.
6. **Issue split:** keep slices 1-3 on #613 and file slices 4 (incsearch), 5 (`'cedit'`), 6-7 (`M-x`) and 8
   (fuzzy) as their own issues in the same milestone (recommended: they touch different code).

## Slices

Each slice keeps `cargo test --workspace`, the 29 `wild_*` fixtures and the parity census green. None touches
`crates/core`. Line counts are estimates including tests.

1. **Slice 1: `'wildmode'`, `'wildmenu'`, `'wildchar'`, `'wildcharm'` (Vim driver only, about 1200 lines).**
   Adds the options to `:set` (E474 rules) and their `editor.*` keys; value completion for them (E40); the
   `'wildmode'` state machine with `full`, `longest`, `list`, `noselect` and `:` combinations (E5-E13, E16);
   `lastused` is accepted and orders nothing until slice 3; the `'wildchar'` key (E34; S-Tab and CTRL-I as
   measured). `'wildcharm'` is stored and documented as having no effect until user mappings exist. Tests:
   `i613.jsonl` fixtures for E5-E13, E16, E34, E40; PTY tests for E9-E11 (the listing). Census:
   `nvim.key.cmdline.{Tab,S-Tab,c_I,c_A,c_D,c_L,c_N,c_P,other,x27wildcharx27}`, `nvim.opt.{wildmode,wildmenu,
   wildchar,wildcharm}`, `VIM-B-EX-4`. Useful alone: `:set wildmode=longest:full,full` works.
2. **Slice 2: `'wildoptions'` display (about 700 lines).** Adds the option (`pum`, `tagfile`, `exacttext`
   and `fuzzy` accepted; `fuzzy` matching is slice 8, `tagfile` has no effect without tags) and the
   status-line wildmenu bar for `wildoptions` without `pum`, with `<`/`>` scroll markers (E20). Tests: PTY
   captures of E20/E21. Census: `nvim.opt.wildoptions` (partial until slice 8).
3. **Slice 3: the engine split and the file policy (about 1500 lines).** Moves `complete.rs` to
   `input/complete/{engine,sources,vim}.rs`: sources return raw `Candidate`s, the Vim driver escapes; adds
   `Policy`, the matcher and the boundary test; adds `'wildignore'` (`glob_match`), `'wildignorecase'`,
   `'fileignorecase'` (settable; fixes E28), `'suffixes'`, buffer names matched by full path, and buffer
   last-used times for `lastused` (E14). Tests: fixtures E14, E25-E33 (E28 runs only where
   `'fileignorecase'` is on, or with it set explicitly); the bench. Census: `nvim.opt.{wildignore,
   wildignorecase,fileignorecase,suffixes}`. If it runs over budget, `lastused` and full-path buffers move to a
   slice 3b.
4. **Slice 4: incsearch CTRL-G / CTRL-T (about 600 lines).** The step count on the search line and in the
   preview, the search start on `<CR>`, every rule of E44-E56. Tests: fixtures E44-E56 (all are cursor or
   buffer state, so the oracle sees them). Census: `nvim.key.cmdline.{c_G,c_T}`.
5. **Slice 5: `'cedit'` (about 500 lines).** The option and key, opening the read-only `q:` list with the
   line as its last selected entry, for `:` and `/`/`?` (E37, E38). Tests: PTY tests only (the oracle cannot
   open the window under `feedkeys`, §Evidence). Census: `nvim.opt.cedit`.
6. **Slice 6: `M-x` completion (about 1300 lines).** Turns `emacs_command_by_name` and
   `emacs_action_by_name` into one table (name, command or action) so names cannot drift; the
   `EmacsCommand` source with bindings as annotations; the Emacs driver with TAB, `?`, ` [No match]`, the
   `N possible completions:` listing (R-E1) and the styles `basic` and `partial-completion` (M1-M6); `emacs22`
   lands here if it fits, else in slice 7. Tests: PTY tests with M1-M6 as expected rows; unit tests for the
   styles against `completion-all-completions` results captured with `emacs --batch` (a pure function, so it
   avoids the minibuffer hang that `tools/parity/oracle.py` documents). Census: `EMACS-MINI-1`, `NAT-4`.
7. **Slice 7: more sources (about 900 lines).** Value completion for every option ruse implements, with
   nvim's value lists (E40), and the Emacs file prompt (`find-file`) moved onto `CmdLine` with `Collection::
   File` and no escaping. Help tags and user commands wait for `:help` and `:command`. Census: none new;
   it closes the #1108 leftovers listed in the issue's second comment.
8. **Slice 8: fuzzy matching (about 700 lines).** A port of nvim's `fuzzy_match` scorer as `Style::Fuzzy`
   for `'wildoptions'` `fuzzy` (E23), not used for files, as in nvim. Emacs `flex` can reuse it later.
   Completes `nvim.opt.wildoptions`.

## Side effects, mitigations and rollback

| Side effect | Mitigation | Rollback |
| --- | --- | --- |
| Slice 3 moves 832 lines; a behaviour change could hide in the move | The 29 fixtures and `cmdline_completion.rs` run unchanged; E28 is the only intended change and gets its own fixture | revert slice 3; slices 1-2 do not depend on the split |
| The new options make the command line depend on session state pushed into `InputEngine` | One `WildConfig` struct pushed on `:set` and config load, like `set_tildeop`; a unit test checks the defaults equal today's constants | revert the slice; the constants come back |
| E28 changes file order on macOS (case-folded) | It is nvim's order; noted in the PRD and the release note | `:set nofileignorecase` |
| `M-x` TAB changes what TAB does in the minibuffer (today it is typed) | It is Emacs's behaviour; there is no case for a literal TAB in a command name | revert slice 6; the name table refactor can stay |
| The `M-x` name table must list every name the two `match` statements accept | A unit test resolves every table name and checks it against the old functions before they are removed | revert to the `match` statements |
| E53 copies an nvim quirk (`:s` runs on the stepped line) | Copied on purpose, with a fixture, because users of `:s` with incsearch see it in nvim | drop that rule only |
| PTY tests are slower and timing-sensitive | They wait for the expected rows instead of sleeping, as the terminal tests do since #1947 | n/a |

The whole RFC rolls back slice by slice: no slice changes a stored format or `crates/core`, so reverting a slice
PR restores the earlier behaviour exactly.
