---
doc: rfc
project: ruse
title: "RFC-0032: Command-line completion: extend the Ex completer, extract a shared engine when the minibuffer needs it"
summary: >
  #613 lists 25 census items for command-line completion. #1108 already ships nvim's default completion on the
  `:` line (Tab, S-Tab, CTRL-A/D/L/N/P, the popup menu), but nothing is settable, incsearch has no CTRL-G/T,
  `'cedit'` is fixed, and `M-x` has no completion. This RFC records nvim 0.12.6 and Emacs 31.1 ground truth,
  compares building a profile-neutral engine now (A) with extending the Ex completer and extracting the
  shared part when a second consumer arrives (F), and chooses F with a stated seam. The work is cut into
  nine slices.
audience: [maintainers, contributors, llm-agents]
status: accepted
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
  - ../accepted/RFC-0020-ex-edits-in-the-trace.md
  - ../accepted/RFC-0022-typed-positions-at-the-core-boundary.md
---

# RFC-0032: Command-line completion: extend the Ex completer, extract a shared engine when the minibuffer needs it

- **Status:** accepted 2026-11-30 (D-073 decided)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-30 (revised the same day after an independent review)
- **Decision link:** [D-073](../../../spec/DECISIONS.md)

<!-- Hard-to-reverse: the completion contract later sources plug into (EMACS-MINI-1 "single contract",
     command-engine.md CMD-4), the seam that keeps the Ex completer reusable by the Emacs minibuffer, and the
     Command shape that carries an incsearch step. -->

## Summary

ruse keeps the Ex completer it already has (`apps/tui/src/input/complete.rs`, #1108) and **extends it** for
the Vim-only slices: `'wildmode'`, `'wildoptions'`, the file options, incsearch CTRL-G/CTRL-T and
`'cedit'`. It does **not** build a profile-neutral engine before a second consumer exists. The Emacs `M-x`
completion (slice 6) is Emacs-only: its name table and its completion styles have no Vim user. The first
candidate source both profiles need is **file names**, when the Emacs `find-file` prompt moves onto
`CmdLine`. Slice 8 extracts the shared engine at that point.

To keep that extraction cheap and keep reuse unblocked, the RFC fixes a **seam** now (§2): the file policy
is a pure function over raw, unescaped names, with Ex escaping applied after it; case folding and the
longest-common-prefix helper take plain parameters, not Vim options or platform constants; and a seam test
keeps Ex knowledge out of those functions.

The work is cut into nine slices. Slice 1 makes `'wildmode'` (including `lastused`), `'wildmenu'`,
`'wildchar'` and `'wildcharm'` settable on top of today's behaviour, so it is useful alone.

## Motivation / Problem

### What exists today (code at `origin/main` fcaa6377)

| Piece | Where | What it does |
| --- | --- | --- |
| Ex completer | `apps/tui/src/input/complete.rs` (832 lines) | `context()` parses an Ex line the way nvim's `set_one_cmd_context` does (modifiers, range, command, the argument after the last `\|`) into an `Expand` context. `Completer` asks an ordered list of `CompletionSource`s (`CommandNames`, `FileNames`, `BufferNames`, `OptionNames`). `Completer::register` puts a new source first. `CompletionContext` is the trait the session implements for buffers, `%`/`#`, option values and the file system. Helpers: `longest_common` (CTRL-L), `list_columns` (CTRL-D), `parent_word` (`<Up>` in the file wildmenu), `escape_file`. |
| Wildmenu state | `apps/tui/src/input/cmdline.rs:43-69,144-200` | `CmdLine.wild: Option<Wild>` (original line, word span, items, selection, `files`), `listing` for CTRL-D, `start_wild`, `wild_step`, `wild_cancel`. |
| Key paths | `apps/tui/src/input/feed_cmdline.rs:53-156,348-373` | `cmdline_complete(WildKey, ctx)` implements nvim's defaults (`wildmode=full`, `wildoptions=pum`). `feed_wild` handles Tab, CTRL-N/P, `<Left>`/`<Right>`, CTRL-E/Y and `<Up>`/`<Down>` directory walking. Tab, S-Tab, CTRL-I, CTRL-D, CTRL-L and CTRL-A become `Feed::CmdlineComplete` only on a `:` line that is not `M-x` and not `=` (line 359). |
| Session glue | `apps/tui/src/app/session/keys.rs:559-570`, `app/session/cmdline_ctx.rs` | `ExCompletion` implements `CompletionContext` over the workspace. |
| Popup menu renderer | `apps/tui/src/ui/render/chrome.rs:43-120,203-254` | `paint_cmd_pum` paints nvim's `wildoptions=pum` menu above the line (min width 15, scrollbar, reverse-video selection). The CTRL-D listing is painted in columns above the line. |
| Tests | `apps/tui/tests/cmdline_completion.rs`, 29 `wild_*` oracle fixtures (`tools/parity/fixtures/nvim/02-legacy.jsonl`), unit tests in `complete.rs` | The fixtures copy the completed line into the buffer with `<Home>s/^/<End>/<CR>`, so the oracle can observe it. |
| `M-x` | `apps/tui/src/input/feed_cmdline.rs:275-282,546-556`; `input/emacs.rs:460,535` | `open_minibuffer` opens the same `CmdLine` with `mx: true`. `<CR>` resolves the name through `emacs_action_by_name` and then `emacs_command_by_name`. Both are `match` statements, so the set of names cannot be listed. TAB is not a completion key there (line 359 excludes `mx`). |
| Emacs file prompt | `apps/tui/src/app/session/emacs_files.rs:294` | `find-file`/`write-file` read a name through a separate `EmacsPrompt::ReadFile`, not `CmdLine`, with no completion. |
| `q:` | `apps/tui/src/input/cmdwin.rs`, `feed_cmdline.rs:193-273` | A read-only list of the history plus an empty last line. `<CR>` runs a line. Editing waits for a hostable editable buffer (PRD F-026 AC3). |
| Search command | `feed_cmdline.rs:663` | A `/`/`?` line becomes `Command::Search { op, count, pattern, backward, offset }`. |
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
6. **The completer is Ex-shaped.** `Item.text` is already escaped for an Ex argument (`FileNames` calls
   `escape_file`), and matching, case folding and ordering are inside each source. That is fine for the Vim
   slices. It matters only when the Emacs file prompt wants the same file listing without escaping (§2).

Two known divergences of the shipped code are filed separately as **#1963** (open): the file order under
`'fileignorecase'` (E28) and CTRL-L with the menu open (E16). This RFC does not fix them; slices 1 and 3 are
written against the fixed behaviour.

### Pieces that can be reused

- `context()`, the four sources, `longest_common`, `list_columns`, `parent_word` and `escape_file`, unchanged
  in behaviour.
- `CmdLine.wild` and `feed_wild`: slice 1 extends them, it does not replace them.
- `paint_cmd_pum` and the CTRL-D listing painter: the Vim pum and the Emacs completion listing.
- `glob_match` for `'wildignore'`.
- The oracle fixture trick `<Home>s/^/<End>/<CR>` for everything the line shows.
- `CmdLine` itself for `M-x` (NAT-4 asks exactly for this: "wires onto CmdLine").

### Census items

| Item | Slice |
| --- | --- |
| `nvim.key.cmdline.Tab`, `.S-Tab`, `.c_I`, `.c_A`, `.c_D`, `.c_L`, `.c_N`, `.c_P`, `.other` | 1 (they behave as nvim at the defaults since #1108, apart from #1963; slice 1 adds the `'wildmode'` paths and the census evidence) |
| `nvim.key.cmdline.x27wildcharx27`, `nvim.opt.wildchar`, `nvim.opt.wildmenu`, `nvim.opt.wildmode` | 1 |
| `nvim.opt.wildcharm` | 1 (option); the effect test waits for user command-line mappings (`keymap.cmdline` is read but not installed) |
| `VIM-B-EX-4` | 1. The ID has no definition anywhere in `spec/` or `docs/`; it exists only in the audit's issue text. This RFC reads it as "Ex command-line completion" from the issue. |
| `nvim.opt.wildoptions` | 2 (`pum`, empty, `tagfile`, `exacttext`), 9 (`fuzzy`) |
| `nvim.opt.wildignore`, `nvim.opt.wildignorecase`, `nvim.opt.fileignorecase`, `nvim.opt.suffixes` | 3 |
| `nvim.key.cmdline.c_G`, `nvim.key.cmdline.c_T` | 4 |
| `nvim.opt.cedit` | 5 |
| `EMACS-MINI-1`, `NAT-4` | 6 (`M-x`), 8 (the shared engine, the "single contract") |

## Evidence

Measured 2026-11-30 on macOS (APFS), so `'fileignorecase'` defaults to on. Harnesses:

- **nvim v0.12.6 `--clean --headless`**. Keys go through `nvim_feedkeys(…, 'xt')`, as the oracle does. A
  `cnoremap <expr> <F2>` returns `""` and records `getcmdline()`, `wildmenumode()`, `pumvisible()` and
  `cmdcomplete_info()` between keys, so the probe key changes nothing. An independent reviewer re-ran the
  `'wildmode'`, file and incsearch rows with a Vim-script harness and got the same results.
- **tmux 60x14** (`nvim --clean`, `emacs -Q -nw`) for what only the screen shows (the menu, the bar, the
  listings, the command-line window) and for rows marked **PTY-only**. Under `feedkeys` nvim is
  `ex_normal_busy`: it ignores the cedit key, and `<Esc>`/`<C-c>` after incsearch steps and a `^G` typed
  without `'incsearch'` give different results from a real terminal (E55, E56).

Fixture tree: `alpha.c alpha.o alpha.txt alphabet.md Alpine.rs alps/ beta/{b1,one.txt,two.o} .hidden x.bak x.c
x.h x.txt` plus a two-line `tags` file; a second tree `Élan.txt élan.md elan.c x.*` for Unicode case.
Cursor columns written `[line, col]` are **0-based** (`nvim_win_get_cursor`). "ruse today" is from the code
unless it says "test".

### Vim: keys and `'wildmode'`

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E1 | default (`full`, `pum,tagfile`) | `:e al<Tab>` | `e alpha.c`; menu open, item 0 selected; matches `alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o` | menu opens on item 0, but on macOS `FileNames` sorts byte-wise (`complete.rs:471`), so the order starts with `Alpine.rs` and the line becomes `e Alpine.rs` (#1963). Same as nvim where `'fileignorecase'` is off (Linux) |
| E2 | default | `<Tab><Tab><S-Tab>` after E1 | `alpha.txt`, `alphabet.md`, back to `alpha.txt` | same steps over ruse's order (#1963 on macOS) |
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
| E14 | buffers 1 `alpha.txt`, 2 `x.c`, 3 `alpha.c`, 4 `x.txt` opened about 1 s apart, current `x.c` | `:b <Tab>` | `wim=full:lastused`: `x.txt alpha.c alpha.txt x.c` (most recent other buffer first, the current one last). `full`: `alpha.txt x.c alpha.c x.txt` (buffer number). `wim=lastused` alone: inserts `x.txt`, **no menu**, and a second Tab changes nothing: a part with no `full`/`longest`/`list` only inserts the first match. Buffers used in the same second keep buffer-number order (one-second resolution). | buffer-number order only |
| E15 | default | `:e al<C-a>` | `e alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o` | same set (ruse's order on macOS, #1963) |
| E16 | default | `:e al<C-l>`; and `<Tab><C-l>` | `e alp`. In the menu: the line stays `e alpha.c`, the menu **stays open** and the selection is cleared | first: same. Second: the menu closes. Filed as #1963 |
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
| E28 | default (`fic` on) | `:e Al<Tab>` | matches ignore case; order is **case-folded**: `alpha.c alpha.txt alphabet.md Alpine.rs alps/ alpha.o`; the typed `Al` is replaced by `alpha.c` | byte-wise order. Filed as #1963 |
| E29 | `nofic` | `:e al<Tab>` | `Alpine.rs` not matched | n/a (`fic` is a constant) |
| E30 | `nofic wic` | `:e al<Tab>` | `Alpine.rs alpha.c alpha.txt alphabet.md alps/ alpha.o` (matched ignoring case, sorted byte-wise) | not settable |
| E31 | default `'suffixes'` (`.bak,~,.o,.h,.info,.swp,.obj`) | `:e x<Tab>` | `x.c x.txt x.bak x.h` | same |
| E32 | `su=` | `:e x<Tab>` | `x.bak x.c x.h x.txt` | not settable |
| E33 | `su=.c` | `:e x<Tab>` | `x.bak x.h x.txt x.c` (`x.c` demoted from second place to last) | not settable |
| E57 | `wig=*/beta/*` | `:e beta/<Tab>` | no match: the pattern matches the **full path** of every entry | not settable |
| E58 | `wig=beta/one.txt`; `wig=one.txt`; `wig=` the full path of `beta/one.txt` | `:e beta/<Tab>` | each gives `beta/b1 beta/two.o`: the pattern matches the name **as typed**, the **tail**, or the **full path** | not settable |
| E59 | `wig=beta/one.txt` | `:e ./beta/<Tab>` | `./beta/b1 ./beta/one.txt ./beta/two.o`: `./beta/one.txt` as typed does not match, nor does the full path | not settable |
| E60 | `wig=*.C`; `wig=*.C nofic`; `wig=*.C nofic wic` | `:e alpha.<Tab>` | `alpha.txt alpha.o` (`alpha.c` hidden: `'wildignore'` folds case under `'fileignorecase'`); `alpha.c alpha.txt alpha.o`; the same (`'wildignorecase'` does **not** fold `'wildignore'`) | not settable |
| E61 | second tree, default (`fic` on) | `:e él<Tab>`; `:e Él<Tab>` | both `élan.md Élan.txt`: case folding is **Unicode**, not ASCII-only | `starts_with_fic` uses `eq_ignore_ascii_case` (ASCII only) |
| E62 | second tree, `nofic` | `:e él<Tab>` | `élan.md` only (inserted directly) | n/a |

### Vim: `'wildchar'`, `'wildcharm'`, `'cedit'`, sources

| # | Setup | Keys | nvim 0.12.6 | ruse today |
| --- | --- | --- | --- | --- |
| E34 | `wc=<C-z>` | `:e al<C-z>`; `<Tab>`; `<S-Tab>` | CTRL-Z completes; Tab types a literal `^I`; S-Tab still completes (`alpha.o`) | Tab only |
| E35 | `cnoremap <F3> <Tab>` (also `cmap`) | `:e al<F3>` | types `^I`; a mapped Tab is not the wildchar | no user mappings |
| E36 | `wcm=<C-z>`, `cnoremap <F3> <C-z>`; or `wcm=<Tab>`, `cnoremap <F3> <Tab>` | `:e al<F3>` | completes (`alpha.c`, menu) | no user mappings |
| E37 | default (`cedit` = CTRL-F), PTY-only | `:abc<C-f>`; `/abc<C-f>` | opens `[Command Line]` with `abc` as the current last line, cursor after it; the `/` line opens the search window | CTRL-F is not the cedit key on the line |
| E38 | `cedit=<C-y>`; `cedit=`, PTY-only for the first | `:abc<C-y>`; `:abc<C-f>` | CTRL-Y opens the window; with an empty `'cedit'`, CTRL-F types `^F` | not settable |
| E39 | default | `:set wild<Tab>` | `wildchar wildcharm wildignore wildignorecase wildmenu wildmode wildoptions` | same (`OptionNames`) |
| E40 | default | `:set wim=<Tab>`; `:set wim=l<Tab>`; `:set wop=<Tab>`; `:set ve=<Tab>`; `:set wic=<Tab>` | `full longest list lastused noselect`; `longest list lastused`; `pum,tagfile` (the current value) then `fuzzy tagfile pum exacttext`; `block insert all onemore none NONE`; a boolean types `^I` | only `'foldmethod'` has values; boolean `^I` same |
| E41 | default | `:h wildmo<Tab>` | `h 'wildmode'` (help tag) | no `:help` |
| E42 | `command Foo …`, `command Foobar …` | `:Fo<Tab>` | `Foo Foobar` | no `:command` |
| E43 | default | `/al<Tab>` | nothing (no completion on a search line) | same |

### Vim: incsearch CTRL-G / CTRL-T

Buffer `x`, `foo 1`, `bar`, `foo 2`, `foo 3`; cursor on line 1 unless stated. The result is the cursor line
after `<CR>`, or `[line, col]` (0-based column) where the column matters.

| # | Keys | nvim 0.12.6 |
| --- | --- | --- |
| E44 | `/foo<CR>`; `/foo<C-g><CR>`; `/foo<C-g><C-g><CR>`; `/foo` + 3×`<C-g><CR>` | 2; 4; 5; 2 (wraps with `'wrapscan'`) |
| E45 | `/foo<C-g><C-g><C-t><CR>`; `…<C-t><C-t><C-t><CR>` | 4; 5 (4, 2, then wraps to 5) |
| E46 | `/foo<C-t><CR>` from line 1; from line 3: `/foo<C-t><CR>`, `/foo<C-t><C-t><CR>` | 2 (does not move); 4 (does not move); 2. The first CTRL-T from the first match does not move. So a step is **not** a search count: `3/foo` lands on 5 like two CTRL-G, but no count gives E46. |
| E47 | `?foo<C-g><CR>` from line 5 | 2 (CTRL-G steps in the search direction) |
| E48 | `nowrapscan`, `/foo` + 3×`<C-g><CR>` | the third step stays on line 5; `<CR>` gives `E385: Search hit BOTTOM without match for: foo` and leaves the cursor at `[5,3]` |
| E49 | `/foo<C-g><C-g><CR>` then read `@/` and `histget('/')` | both `foo` |
| E50 | `/foo<C-g><CR>n` | line 5 (`n` continues from the stepped match) |
| E51 | `/foo/e<C-g><CR>` | `[2,2]` (the `e` offset on the first match): with an offset typed, CTRL-G does not step |
| E52 | `d/foo<C-g><CR>` | deletes lines 1-3 (up to the stepped match on line 4) |
| E53 | `:s/foo/X/<CR>`; `:s/foo<C-g>/X/<CR>`; `:s/foo<C-g><C-g>/X/<CR>` | `E486` (line 1 has no `foo`); line 2 becomes `X 1`; line 4 changes, cursor on line 4. The step moves the cursor, and `:s` with no range runs on the line it moved to. |
| E54 | `:g/foo<C-g>/d<CR>` | every `foo` line deleted; the step does not change `:g` |
| E63 | `:clearjumps`, then `:s/foo<C-g>/X/<CR>` and `getjumplist()`; the same with `j:s/foo/X/<CR>`; `:s/foo<C-g><C-g>/X/<CR>` | single step: empty jumplist, the same as with no step (without `:clearjumps` both show `[1,0]`, from opening the file); two steps: a real terminal shows `[2,3]`, the first step's preview (PTY-only: the `feedkeys` harness shows none) |
| E55 | `noincsearch`, `/foo<C-g><CR>` — **PTY-only** | the line shows `/foo^G`; `<CR>` gives `E486: Pattern not found: foo^G`; the cursor stays on line 1 |
| E56 | `/foo<C-g><C-g><Esc>`; `/foo<C-g><C-c>` — **PTY-only** | the cursor goes back to line 1, column 0 in both. (The `feedkeys` harness reports `[4,3]`/`[4,4]` or `E486` here, which is the harness, not nvim.) |

### Emacs 31.1 `M-x` TAB (brief)

Defaults read with `emacs -Q --batch`: `completion-styles` `(basic partial-completion emacs22)`,
`completions-sort` `alphabetical`, `completions-format` `horizontal`, `completion-ignore-case` nil,
`completion-auto-help` t, `completion-cycle-threshold` nil, `read-extended-command-predicate` nil.

| # | Keys (`emacs -Q -nw` in tmux) | Emacs 31.1 |
| --- | --- | --- |
| M1 | `M-x forw TAB` | the input becomes `forward-` (the common prefix); no list yet |
| M2 | a second `TAB` | a `*Completions*` window: `Type M-RET on a completion to select it.`, `Type M-<down> or M-<up> to move point between completions.`, `14 possible completions:`, then names in horizontal columns, alphabetical, each with its binding in parentheses (`forward-char (C-f)`) |
| M3 | `M-x forward-wo TAB` | `forward-word` (unique match, inserted) |
| M4 | `M-x f-w TAB` | `basic` finds nothing, `partial-completion` matches; the input stays `f-w`. The number of matches depends on which libraries are loaded: 22 in `-Q -nw`, 24 for `(completion-all-completions "f-w" obarray #'commandp 3)` under `-Q --batch`. So slice 6 never compares against Emacs's full command set (see slice 6). |
| M5 | `M-x zzqq TAB` | ` [No match]` shown after the input for a moment |
| M6 | `M-x kill-r ?` | lists the 4 matches with bindings; the input does not change |

### Large directory (performance baseline)

A directory of 100 100 entries (100 000 files, 100 directories), warm cache, macOS APFS:

| Measure | Time |
| --- | --- |
| `os.scandir` with `d_type` (no stat) | 58-62 ms |
| `os.scandir` plus `stat` per entry (what today's `CompletionContext::read_dir` does: `metadata` for every entry, `complete.rs:106`) | 217-232 ms |
| nvim `getcompletion("d/f0999", "file")` (10 matches) | 75 ms |
| nvim `getcompletion("d/", "file")` (all 100 100) | 410 ms |

## Guide-level explanation

For a Vim user nothing changes until they set an option. `:set wildmode=longest:full,full`, `:set
wildoptions=` (the status-line bar), `:set wildignore=*.o`, `:set suffixes+=.log`, `:set wildchar=<C-z>` and
`:set cedit=<C-y>` behave as in nvim (E5-E40, E57-E62). `/foo<C-g>` steps to the next match while typing
(E44-E56). Each option also has a config key (see Compatibility).

For an Emacs user, `M-x forw TAB` completes to `forward-`, a second TAB lists the matches with their key
bindings, and `f-w TAB` finds `forward-word` through `partial-completion` (M1-M6). The listing appears above
the minibuffer, where the Vim CTRL-D listing appears. Later, `C-x C-f` completes file names with the same
file listing the Vim `:e` uses, without Ex escaping.

## Reference-level explanation

### 1. Where completion lives

In `apps/tui`, not in `crates/core`:

- Every candidate table is a tui table: Ex command names (`input/ex_cmd.rs`), the option tables
  (`input/nvim_options.rs`, `input/set_cmd/table.rs`), the `M-x` registries (`input/emacs.rs`), buffer file
  names (`app::dispatch::Files`).
- Completion mutates nothing in the document. It only rewrites the command line, which `InputEngine` owns
  (F-026).
- D-039 collapsed the workspace to two crates. A third crate is not justified by one module.

Under the chosen option F (§Alternatives), `complete.rs` stays the Ex completer and grows by slice. A
profile-neutral engine is extracted only in slice 8, when the Emacs `find-file` prompt becomes the second
consumer of file names.

### 2. The seam (kept from slice 1 on)

The lead's constraint is that nothing built for the Vim slices may block reuse by the Emacs minibuffer. The
seam is what makes slice 8's extraction a move, not a rewrite:

1. **Raw names first, escaping last.** Slice 3 splits `FileNames` into a pure function and an Ex adapter:

   ```rust
   /// Plain data, built by the caller from its own options. No option names inside.
   pub struct FilePolicy {
       pub fold_case: bool,         // match ignoring case ('fileignorecase' / 'wildignorecase')
       pub sort_folded: bool,       // order case-folded ('fileignorecase') or byte-wise
       pub ignore: Vec<String>,     // glob patterns ('wildignore'), see §4 for the match rule
       pub ignore_fold: bool,       // the patterns fold case ('fileignorecase' only, E60)
       pub demote: Vec<String>,     // suffixes sorted last ('suffixes')
       pub dirs_only: bool,
   }
   /// One entry, raw: the name as on disk (valid UTF-8, see §6), whether it is a directory.
   pub struct FileCandidate { pub name: String, pub is_dir: bool }

   /// List `dir`, keep the names that start with `prefix` under `policy`, drop ignored ones, order them.
   pub fn file_candidates(dir: &Path, typed_dir: &str, prefix: &str, policy: &FilePolicy,
                          ctx: &dyn CompletionContext) -> Vec<FileCandidate>;
   ```

   The Ex `FileNames` source calls `file_candidates` and then applies `escape_file`, the `/` for a
   directory and the typed directory. The Emacs prompt (slice 8) calls the same function and applies
   Emacs's own rules (no escaping).
2. **Helpers take plain parameters.** `longest_common(items, fold: bool)` replaces today's
   `longest_common(items, files: bool)` plus the platform constant. Case folding is one function,
   in two functions using Unicode simple case folding as nvim does (E61): `fold_eq(a, b)` for matching and
   the common prefix, and `fold_cmp(a, b) -> Ordering` for ordering (compare the folded strings, then the
   raw bytes to break ties, so the order is total and stable). Both are shared by matching, ordering and
   the common prefix.
3. **The state machine consumes `Item`s.** The `'wildmode'` machine (slice 1) and the displays (slice 2)
   take `Vec<Item>` and never call a source. Slice 8 changes what produces the `Item`s, not what consumes
   them, so slices 1-2 are not reworked.
4. **A seam test** (slice 3) asserts the files holding `file_candidates`, `FilePolicy`, `fold_eq`, `fold_cmp` and
   `longest_common` do not mention `escape_file`, `Expand`, `KeyCode`, `'wild`, `mx` or `emacs`.

### 3. The engine extracted in slice 8 (target shape)

Sketch of what slice 8 extracts. Names can change in review; the boundary cannot.

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->
<!-- design-code-ack: Matches — the design is ahead of the code: today's `complete::Matches` carries `pum_at` (a Vim display detail that stays in the Vim adapter), and the extracted engine's `Matches` adds `common` (slice 8). -->

```rust
/// A collection is named by a key that its SOURCE defines (`files::KEY`, `ex_commands::KEY`, …).
/// The engine only compares keys; it defines none and names no profile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SourceKey(pub &'static str);

/// One request: which collection, the word typed so far (already unescaped by the driver), and
/// source-specific arguments the source parses (`dirs_only`, an option name, …).
pub struct Query<'a> { pub key: SourceKey, pub word: &'a str, pub args: &'a [&'a str] }

/// A raw candidate. No Ex escaping, no display decoration.
pub struct Candidate {
    pub value: String,              // the real name, unescaped
    pub kind: Kind,                 // Plain | File | Dir
    pub annotation: Option<String>, // e.g. the key binding of an M-x command
    pub last_used: Option<u64>,
}

/// How to filter and order, built by a driver from its own options.
pub struct Policy {
    pub styles: Vec<Style>,         // tried in order; the first that matches anything wins
    pub fold_case: bool,
    pub order: Order,               // Source | Bytewise | CaseFolded | LastUsed | FuzzyScore
    pub files: Option<FilePolicy>,  // the §2 policy, for file collections
}
pub enum Style { Prefix, Substring, PartialCompletion, Emacs22, Fuzzy }

pub struct Matches { pub items: Vec<Candidate>, pub common: String }

pub trait Source {
    fn key(&self) -> SourceKey;
    fn candidates(&self, q: &Query<'_>, ctx: &dyn CompletionContext) -> Vec<Candidate>;
}
pub struct Engine { sources: Vec<Box<dyn Source>> }
impl Engine {
    pub fn register(&mut self, s: Box<dyn Source>);  // replaces the source with the same key
    pub fn complete(&self, q: &Query<'_>, p: &Policy, ctx: &dyn CompletionContext) -> Option<Matches>;
}
```

The boundary rule, enforced by the slice 8 test: `engine.rs` names no `SourceKey` value and none of
`escape_file`, `Expand`, `KeyCode`, `'wild`, `mx`, `emacs`, `completion-styles`. Keys live in the source
modules; each driver maps its own context to keys (the Vim driver maps `Expand::File` to `files::KEY`, the
Emacs driver maps the `find-file` prompt to the same key). `M-x` names stay an Emacs-only source with its own
key; nothing forces them into the engine, but they may use it.

### 4. Mapping options onto the completer

| Vim option | Where it acts |
| --- | --- |
| `'wildmode'` parts `full`, `longest`, `list`, `noselect`, `lastused`, combined with `:` | Vim state machine (slice 1). Tab number *n* uses part *n* (the last part repeats). `longest` inserts the common prefix; `list` shows the listing; `full` opens the menu on item 0; `noselect` opens it with no selection; `longest:full` inserts the prefix and opens the menu with no selection, and later Tabs on the same part do not select (E6). A part whose only flag is `lastused` inserts the first match and opens nothing (E14). |
| `'wildmode'` `lastused` | buffer order (slice 1): the most recently used other buffer first, the current buffer last, ties in buffer-number order, one-second resolution (E14). The times are a session map `DocumentId → last-used seconds`, updated when a buffer becomes current; the Document is untouched. |
| `'wildmenu'` off | the state machine inserts matches in turn with no menu (E5). |
| `'wildoptions'` `pum` / empty | display only (E20/E21). |
| `'wildoptions'` `fuzzy` | fuzzy matching and order (slice 9, E23); not for files, as nvim. |
| `'wildoptions'` `tagfile` | CTRL-D display for tags (E22). ruse has no tags, so it is accepted and listed as having no effect. |
| `'wildoptions'` `exacttext` | display only (E24). |
| `'wildignore'` | `FilePolicy.ignore`. A pattern ignores an entry if it matches **any** of: the name as typed (`beta/one.txt`, but not `./beta/one.txt`), the tail (`one.txt`), or the full path (E57-E59). Matched with `glob_match`. Under `'fileignorecase'` the match folds case (E60); `'wildignorecase'` does not change it (E60). If every match is ignored there is no match (E27). |
| `'fileignorecase'` | `fold_case` and `sort_folded` for files and buffers, Unicode folding (E28, E29, E61, E62). The order fix itself is #1963. |
| `'wildignorecase'` | `fold_case` for files, byte-wise order (E30). |
| `'suffixes'` | `FilePolicy.demote` (E31-E33). |
| `'wildchar'`, `'wildcharm'` | key recognition in the Vim key path only (E34-E36). |

| Emacs variable (defaults, Emacs 31.1) | Where it acts (slice 6, Emacs-only) |
| --- | --- |
| `completion-styles` `(basic partial-completion emacs22)` | the `M-x` matcher tries `basic`, then `partial-completion`, then `emacs22`; the first that matches wins (M4). |
| `completion-ignore-case` nil | exact case. |
| `completions-sort` `alphabetical` | byte-wise order. |
| `completions-format` `horizontal`, `completion-auto-help` t | the listing (M2). |
| `completion-cycle-threshold` nil | no cycling on TAB. |

These Emacs variables are fixed at their defaults in slice 6. Making them settable is not in #613.

### 5. Incsearch CTRL-G / CTRL-T and `'cedit'`

Neither is completion, but both are #613 census items on the same line.

**CTRL-G / CTRL-T (slice 4).** A step is not a search count (E46), so it cannot be folded into
`Command::Search.count`. The design:

- The `/`/`?` line keeps the steps as engine state: `CmdLine.search_step: Option<StepAnchor>`. The engine
  does not know the document, so the step is resolved by the frontend, which already runs the incsearch
  preview (`app/session/event_loop.rs:553-575`): on CTRL-G/CTRL-T the engine returns
  `Feed::IncsearchStep { forward: bool }`; the frontend finds the next or previous match from the current
  preview match with nvim's rules (wrap only with `'wrapscan'`, E44/E48; the first CTRL-T from the first
  match stays, E46; no step when an offset is typed, E51), and hands back the match start as a typed
  position (RFC-0022) through `InputEngine::set_search_step(pos)`. Without `'incsearch'` the key is typed
  (E55).
- On `<CR>` the search line becomes
  `Command::Search { op, count, pattern, backward, offset, from: Option<BytePos> }`, a new field (`BytePos`
  is the RFC-0022 byte position, `crates/core/src/pos.rs`).
  `from: Some(p)` means "the match that starts at `p` is the first match". Core checks that the pattern
  matches at `p` (if not, it searches as if `from` were `None`, so a stale step cannot land on a non-match),
  then applies `count - 1` further matches and the offset as today. `@/` and the history get the pattern
  only (E49), so `n` continues from where the cursor lands (E50). An operator uses the same motion
  (`d/foo<C-g>` deletes to line 4, E52).
- **The trace line.** The existing verb cannot take another field: `line_form/decode.rs:549` reads
  `search {op} {count} {fwd|bwd} {offset} {pattern...}`, and the pattern is the untrimmed rest of the line,
  so nothing can be appended or inserted. Slice 4 adds a **new verb**,
  `search_from {pos} {op} {count} {fwd|bwd} {offset} {pattern...}`, written only when `from` is `Some`; a
  search without a step is written as `search …` exactly as today. This is an additive change under
  RFC-0020 and INV-ADDITIVE: the trace stays **v1**, with no RFC-0020 version bump. Every trace written
  before slice 4 reads unchanged; an older ruse reading a newer trace that contains `search_from` reports
  `UnknownVerb` (`line_form.rs:353`), as it does for any verb it does not know. Replay of a `search_from`
  line is exact.
- **`:s` and the step (E53).** On a `:` line the step moves the cursor that the Ex command uses. The engine
  does not move it: `<CR>` returns `Feed::ExecuteExAt { at: BytePos, text }`, and the frontend first
  dispatches `Command::Ex(ExCmd::Place(at))` (the existing placement, `editor/ex_cmd/mod.rs:150`, trace verb
  `ex_place`) and then the Ex line, both through the normal dispatch and trace (INV-CMD-SEMANTIC).
  `Command::Move(_, Motion::GotoLine)` is not used: it is classified as a jump
  (`editor/commit/classify.rs:41-44`) and would add a jumplist entry that the step does not add in nvim.
  `:g` needs nothing special (E54).
- **The jumplist (E63).** Measured after `:clearjumps`: a single step (`:s/foo<C-g>/X/<CR>`) leaves the
  jumplist empty, as `j:s/foo/X/<CR>` does; the `[1,0]` entry seen without `:clearjumps` comes from opening
  the file at startup, not from `:s`. With two steps a real terminal records the first step's preview
  position (`[2,3]`); the `feedkeys` harness does not. The slice 4 fixture for E53 runs `:clearjumps` first
  and asserts an empty jumplist after a single step. `Place` records no jump, so ruse does not reproduce the
  two-step `[2,3]` entry: this is a recorded divergence under F-026 (an incsearch preview position, while
  the cursor, the buffer and a single step all match nvim). Re-evaluate if a `Place` variant that records a
  jump is ever added.
- `<Esc>` and `<C-c>` drop the step with the line; the cursor is where it was (E56).

**`'cedit'` (slice 5).** The cedit key on a `:`, `/` or `?` line opens the existing `q:` window with the
current line as its last entry and that entry selected (E37). An empty `'cedit'` types the key (E38). The
window stays read-only until the editable command-line window lands; that is F-026 AC3's existing
divergence, not a new one.

### 6. Names that are not UTF-8

`CompletionContext::read_dir` turns names into `String` with `to_string_lossy`, so a name with bytes that are
not UTF-8 completes today to a name with U+FFFD, which does not exist. #1642's rule (each such byte as its
Latin-1 char, `pattern::as_typed`, `docs/design/input-engine.md`) does not help here: `:e` does not map the
Latin-1 chars back to bytes, so it would also open a file that does not exist. Slice 3 therefore **leaves
such names out** of the candidates. This is a known divergence (nvim completes them and shows `<xx>`),
listed in F-026. It is re-evaluated when Ex file arguments can carry raw bytes.

### 7. Option state

The options are session state, like `incsearch_on` (`app/session.rs:229`). `'wildmode'`, `'wildoptions'`,
`'wildchar'`, `'wildcharm'`, `'wildmenu'` and `'cedit'` are read by `InputEngine` (it owns the keys), so
the session pushes them into the engine when they change, the way `'tildeop'` and `'history'` are pushed
(`InputEngine::set_tildeop`, `set_history_len`). `'wildignore'`, `'wildignorecase'`, `'fileignorecase'` and
`'suffixes'` are read through `CompletionContext` when a completion starts. `:set` validation copies nvim's
errors, measured with `--clean`: `E474: Invalid argument` for an unknown `'wildmode'` part (`wim=foo`), for
five parts (`wim=full,full,full,full,full`), for an unknown `'wildoptions'` flag and for `cedit=abc`;
`'wildchar'` and `'wildcharm'` take a key name such as `<C-z>` or a number, and `wc=foo` gives
`E521: Number required after =`.

### 8. Regression guard

- **Today's behaviour:** the 29 `wild_*` oracle fixtures and `tests/cmdline_completion.rs` stay green in every
  slice without edits (after #1963 lands, with its own changes).
- **New ground truth:** each slice adds `tools/parity/fixtures/nvim/i613.jsonl` fixtures for what the line,
  the buffer or the cursor shows (with `<Home>s/^/<End>/<CR>` for the line), and PTY tests for what only the
  screen shows and for the PTY-only rows (E37, E38, E55, E56), with the tmux captures above as expected rows.
- **The seam test** (§2.4) from slice 3, and the engine boundary test (§3) from slice 8.

## D-record

As proposed; the decided record is D-073 in `spec/DECISIONS.md`. Proposed text:

> ## D-073 — Command-line completion extends the Ex completer; the shared engine is extracted at its second consumer · proposed
> - **Decision:** Completion stays in `apps/tui`. The Vim-only work (`'wildmode'`, `'wildoptions'`, the file
>   options, incsearch CTRL-G/CTRL-T, `'cedit'`) extends today's Ex completer (`input/complete.rs`, #1108).
>   `M-x` completion is an Emacs-only source and matcher. A profile-neutral engine (sources keyed by a
>   `SourceKey` they own, one matcher under a `Policy`) is extracted when the Emacs `find-file` prompt becomes
>   the second consumer of file names. Until then a seam is kept: the file policy is a pure function over raw
>   names with Ex escaping applied after it, the case-folding and common-prefix helpers take plain
>   parameters, and a seam test keeps Ex knowledge out of them. An incsearch step is carried as
>   `Command::Search.from: Option<BytePos>`, traced with the additive verb `search_from` (the trace stays v1),
>   and on a `:` line as an `ExCmd::Place` dispatched before the Ex line, which is not a jump; the input
>   engine never moves the cursor. Every Vim behaviour copies nvim v0.12.6 and every Emacs
>   behaviour Emacs 31.1, as measured in RFC-0032. Full design: RFC-0032 (this document).
> - **Reason:** #613. Building the neutral engine first (option A) would move the 832-line completer and add
>   a layer in slice 3, for slices whose only consumer is the Vim command line, and would tie the rollback of
>   the Emacs slices to that move. The first source both profiles need is file names. EMACS-MINI-1 and
>   command-engine.md (CMD-4) ask for one completion contract; the extraction delivers it when there is a
>   second user to test it against.
> - **Re-evaluate if:** a second consumer appears earlier (LSP or project-file completion in both profiles,
>   the palette moving onto the completer); a plugin API exposes completion sources; or a second frontend
>   needs completion outside `apps/tui`.

## Reference Invariants

- **INV-PROFILE-ISOLATION:** Vim keys stay in the Vim key path and Emacs keys in the minibuffer path; no key is
  added to the other profile's key space. The seam test (§2.4) and the engine boundary test (§3) guard the
  shared parts.
- **INV-CMD-SEMANTIC / "input engines never mutate the document":** completion only rewrites the command
  line, which `InputEngine` owns. Incsearch steps become `Command::Search.from` or an `ExCmd::Place`
  dispatched by the frontend before the Ex line (§5); the input engine never moves the cursor itself.
- **"Document never depends on View":** buffer last-used times (`lastused`) are a session map, not Document
  state.
- **INV-ADDITIVE:** the trace gains the verb `search_from` and stays v1 (§5).
- No new invariant.

## Failure modes & Recovery

- **A large directory:** bounded as in §Performance; no cap on the number of entries, as nvim.
- **An unreadable directory:** empty, as today.
- **A name that is not UTF-8:** left out (§6).
- **A stale incsearch step** (the buffer changed under the line, for example by a timer or LSP edit): core
  checks that the pattern matches at `from` and otherwise searches normally (§5).
- **A bad option value:** `:set` refuses it with nvim's error and keeps the old value.
- **`'wildchar'` set to a key the terminal cannot send:** completion stays reachable through S-Tab and
  CTRL-D/CTRL-L/CTRL-A, as in nvim (E34).

## Security impact

None new. File completion already reads directories the user names. `'wildignore'` only hides names. No
candidate text reaches the terminal unescaped: the pum and listing painters already transcribe control
characters.

## Performance impact

The measured baseline is in §Evidence. Today's `read_dir` runs `metadata` (a `stat`) for every entry before
any filtering, which costs about 160 ms of the 220 ms on 100 100 entries. Slice 3:

- uses `DirEntry::file_type()` (no `stat`; a `stat` only for a symlink, to tell whether it points at a
  directory);
- filters by the typed prefix before anything else, so ignore globs, folding and sorting run only on the
  entries that match;
- adds a bench (`python3 tools/ruse.py bench`) on a generated 100 000-entry tree. Fixed millisecond budgets
  do not travel between machines (a reviewer's machine took 120 ms for nvim's 10-match case, against 75 ms
  here), so the budgets are **ratios to a baseline measured in the same run**: the baseline *B* is a raw
  `std::fs::read_dir` over the tree with `file_type()` per entry and nothing else. The bench fails when
  `:e d/f0999<Tab>` (10 matches) takes more than 2 × *B*, or `:e d/<Tab>` (all entries) more than 8 × *B*.
  On this machine *B* corresponds to the 58-62 ms `scandir` row, and nvim's own times are 1.25 × and
  about 6.8 × that, so the ratios leave nvim-level headroom. When `nvim` is on `PATH`, the bench also runs
  nvim's `getcompletion` on the same tree in the same run and reports both ratios, for information only.

`M-x` names are a static table of a few hundred entries.

## Compatibility & Migration

- No stored format changes beyond one additive trace verb. The new things are `:set` options, config keys,
  one `Command::Search` field (`from: Option<BytePos>`, `None` everywhere it is not set) and the trace verb
  `search_from`, written only when `from` is `Some` (§5). The trace stays v1 under RFC-0020 and
  INV-ADDITIVE: old traces read unchanged, and no RFC-0020 bump is needed.
- **Config keys** (`spec/config-schema.yaml`, `editor.*` group like `editor.incsearch`, `derives_from:
  [F-026]`): `editor.wildmode`, `editor.wildmenu`, `editor.wildoptions`, `editor.wildchar`,
  `editor.wildcharm`, `editor.wildignore`, `editor.wildignorecase`, `editor.fileignorecase`,
  `editor.suffixes`, `editor.cedit`. Each lands with its slice.
- **Defaults:** nvim's (`full`, `pum,tagfile`, Tab, CTRL-F, the `'suffixes'` list, `'fileignorecase'` per
  platform). RFC-0017 allows better-than-vanilla defaults; this RFC does not propose any (Open question 1).
- **PRD F-026:** each slice adds a note and updates AC3's "remain deferred" sentence. F-012 gets a note in
  slice 6. **`spec/capabilities.yaml`:** no change (CAP-VIM-PROFILE already lists F-026).
- **EMACS-MINI-1, NAT-4** (`spec/parity-backlog.yaml`): their reasons are rewritten in slice 6 (`M-x` on
  `CmdLine`) and slice 8 (the single contract).

## Observability

- `:set wildmode?` and the others report their values; `:verbose set` names where they were set.
- The `M-x` listing shows the number of matches, as Emacs does.
- No logging is added.

## Alternatives

### Decision criteria (fixed before the options)

1. **C1 Parity is measurable.** Every Vim behaviour can be pinned by an nvim fixture or a PTY capture, every
   Emacs behaviour by a capture or a batch-computed expected list.
2. **C2 Profile isolation.** No Vim key, option or escaping rule in what the Emacs profile runs, and the other
   way round (INV-PROFILE-ISOLATION).
3. **C3 Reuse is not blocked.** When the Emacs minibuffer needs something the Vim side has (file names first),
   it can call it without re-implementing it, at the time it needs it.
4. **C4 Cost before a second consumer.** Lines moved or added in slices that have only one consumer.
5. **C5 Risk to shipped behaviour.** How much of #1108's tested code a slice moves.
6. **C6 Slices.** Each slice is a reviewable PR of up to about 1500 lines that is useful alone.
7. **C7 Rollback coupling.** Reverting one slice forces reverting how many others.
8. **C8 No new dependency** (D-034).

### Placement and shape

| Option | C1 | C2 | C3 | C4 | C5 | C6 | C7 | C8 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. Build the profile-neutral engine first (slice 3 moves `complete.rs` behind it), two drivers | yes | yes, by a boundary test | yes | high: the 832-line move plus the engine layer before any Emacs use | medium: every source moves | yes, slice 3 near the limit | reverting slice 3 forces reverting slices 6-8 | yes |
| **F. Extend the Ex completer for slices 1-5; Emacs-only `M-x` (6); extract the engine when `find-file` needs files (8), with the §2 seam kept from slice 3 (chosen)** | yes | yes, by the seam test and later the boundary test | yes, through the seam: `file_candidates` is callable without escaping from slice 3 on | low: only the seam functions before slice 8 | low until slice 8, which moves only the file path | yes | reverting slice 8 forces nothing earlier; reverting slice 3 forces slice 8 | yes |
| B. Engine in `crates/core` | yes | yes | yes | high | high | slice 1 grows | harder: core API | yes |
| C. A second, separate completer for the Emacs minibuffer, no seam | yes | yes | **no**: file listing, ignore and case rules written twice | low | low | yes | none | yes |
| D. Put the minibuffer on the picker/palette (`ui/picker.rs`) | Emacs: no (`fuzzy_score` is neither `basic` nor `partial-completion`) | yes | partly | low | low | yes | none | yes |
| E. Call today's `Completer` from the minibuffer and strip the Ex escaping afterwards | no: unescaping is lossy (a name with a literal `\` cannot be told apart) | **no**: Ex contexts and escaping reach the Emacs path | yes | low | low | yes | none | yes |

**Decision: F.** A and F tie on C1, C2, C3, C6 and C8. F is better on C4, C5 and C7: the only work it spends
before the Emacs file prompt exists is the seam, which slice 3 needs anyway (the file policy has to be
written somewhere), and the big move happens once, in the slice that has a second user to test it against.
A would be right if several sources had to be shared early; the evidence says the first shared source is
files, and `M-x` names and styles are Emacs-only. The re-evaluation conditions in D-073 name the cases that
would bring the extraction forward.

### Display

| Option | Notes |
| --- | --- |
| **R1. Keep `paint_cmd_pum` for `wildoptions=pum` and add a status-line bar painter only for `wildoptions` without `pum` (chosen)** | nvim draws exactly these two (E20, E21). The pum is done and tested; only the bar is new (slice 2). |
| R2. Replace the pum with a new wildmenu line for everything | Loses nvim's default look (E21) and the shipped tests. |
| R3. Render the wildmenu in the picker overlay | Not what either editor shows. |
| **R-E1. Emacs listing through the CTRL-D listing painter (chosen for slice 6)** | Shows the same text as Emacs's `*Completions*` window (M2), in the place ruse already paints listings. |
| R-E2. A real `*Completions*` buffer in a window | Needs the editable secondary-buffer work that `q:` waits for. Re-evaluated when that lands. |

## Rejected approaches

- **Moving the engine to core (B):** completion does not touch the document; core would need the Ex,
  option and `M-x` tables or an injection layer for them.
- **A separate Emacs file completer (C):** the ignore, case and order rules would be written twice and drift.
- **Unescaping Ex output for Emacs (E):** lossy, and it routes Ex contexts into the Emacs path.
- **Folding an incsearch step into `Command::Search.count`:** E46 shows no count reproduces CTRL-T.
- **Letting the input engine move the cursor for E53:** it would break INV-CMD-SEMANTIC; the frontend
  dispatches `ExCmd::Place` instead.
- **A goto-line motion for E53:** it is a jump in ruse and adds a jumplist entry nvim does not add (E63).
- **Appending `from` to the `search` trace verb:** the pattern is the untrimmed rest of the line, so the
  line cannot be extended; a new verb is additive instead.
- **Completing non-UTF-8 names with #1642's Latin-1 rule:** `:e` would open a file that does not exist (§6).
- **Reusing the picker's `fuzzy_score` for `'wildoptions'` `fuzzy`:** its order is not nvim's (E23). Slice 9
  ports nvim's scorer instead.

## Trade-offs

- Under F, the Emacs `find-file` prompt has no completion until slice 8, and the "single contract" of
  EMACS-MINI-1 is complete only then.
- The seam costs a few functions with plain parameters in slice 3 that a Vim-only design would not need.
- The Emacs listing is not a real window in slice 6 (R-E1); `M-<down>`/`M-RET` in it are out of scope.
- `'wildoptions'` `tagfile`, help-tag and user-command completion are accepted with no effect until ruse has
  tags, `:help` and `:command`. `'wildcharm'` has no observable effect until user command-line mappings are
  installed. They are listed as such, not claimed.
- Non-UTF-8 file names are not completed (§6).

## Re-evaluation conditions

- **A second consumer appears before slice 8** (LSP or project-file completion in both profiles, the palette
  moving onto the completer): extract the engine then.
- **User mappings land** (`keymap.cmdline` installed): add the E35/E36 tests for `'wildcharm'`.
- **`:help` or `:command` lands:** add their sources (E41, E42).
- **An editable command-line window lands:** `'cedit'` opens it in place of the read-only list; R-E2 becomes
  possible.
- **Ex file arguments can carry raw bytes:** complete non-UTF-8 names (§6).
- **A plugin API exposes completion:** `Source` becomes a protocol; reopen D-073.
- **nvim changes the wildmenu** (for example the `wildtrigger()` auto-completion that 0.12 added): re-probe.

## Open questions

For the maintainer, in D-073:

1. **Defaults:** keep nvim's `wildmode=full` and `wildoptions=pum,tagfile` (recommended, it is what #1108
   ships), or use RFC-0017 for a better-than-vanilla default such as `longest:full,full`.
2. **Config keys:** one `editor.*` key per option (recommended), or only for `'wildmode'`, `'wildoptions'`
   and `'wildignore'`.
3. **Emacs listing:** R-E1 in slice 6 (recommended), or wait for R-E2.
4. **Issue split:** keep slices 1-3 on #613 and file slices 4 (incsearch), 5 (`'cedit'`), 6 and 8 (Emacs), 7
   (option values) and 9 (fuzzy) as their own issues in the same milestone (recommended: they touch
   different code).

## Slices

Each slice keeps `cargo test --workspace`, the 29 `wild_*` fixtures and the parity census green. Only slice 4
touches `crates/core` (the `Command::Search.from` field). Line counts are estimates including tests.

1. **Slice 1: `'wildmode'`, `'wildmenu'`, `'wildchar'`, `'wildcharm'` (Vim only, about 1400 lines).** Adds
   the options to `:set` (E474/E521 rules) and their `editor.*` keys; value completion for them (E40); the
   `'wildmode'` state machine with `full`, `longest`, `list`, `noselect`, `lastused` and `:` combinations
   (E5-E14), including the `lastused` order and the session's buffer last-used map; the `'wildchar'` key
   (E34; S-Tab and CTRL-I as measured). `'wildcharm'` is stored and documented as having no effect until user
   mappings exist. Tests: `i613.jsonl` fixtures for E5-E8, E12-E14, E34, E40; PTY tests for E9-E11 (the
   listing). Census: `nvim.key.cmdline.{Tab,S-Tab,c_I,c_A,c_D,c_L,c_N,c_P,other,x27wildcharx27}`,
   `nvim.opt.{wildmode,wildmenu,wildchar,wildcharm}`, `VIM-B-EX-4`. Useful alone:
   `:set wildmode=longest:full,full` and `:set wildmode=full:lastused` work. If slice 1 runs over about 1500
   lines, the `lastused` order and the buffer last-used map move to a slice 1b; until 1b lands, slice 1
   refuses `lastused` with E474 rather than accept a part it does not honour.
2. **Slice 2: `'wildoptions'` display (about 700 lines).** Adds the option (`pum`, `tagfile`, `exacttext`
   and `fuzzy` accepted; `fuzzy` matching is slice 9, `tagfile` has no effect without tags) and the
   status-line wildmenu bar for `wildoptions` without `pum`, with `<`/`>` scroll markers (E20). Tests: PTY
   captures of E20/E21. Census: `nvim.opt.wildoptions` (partial until slice 9).
3. **Slice 3: the file policy and the seam (about 1200 lines).** Builds on #1963 (case-folded order, CTRL-L
   in the menu). Adds `FilePolicy`, `file_candidates`, `fold_eq` and `fold_cmp` (Unicode, E61) and
   `longest_common(fold)` (§2) with the seam test; `'wildignore'` with the as-typed/tail/full-path rule and
   case folding (E25-E27, E57-E60), `'wildignorecase'`, settable `'fileignorecase'` (E29, E30, E62),
   `'suffixes'` (E31-E33), buffer names matched by full path, the non-UTF-8 rule (§6) and the large-directory
   changes and bench (§Performance). Tests: fixtures E25-E33, E57-E62 (E60/E61 set `'fileignorecase'`
   explicitly so they run on Linux too); the bench. Census: `nvim.opt.{wildignore,wildignorecase,
   fileignorecase,suffixes}`.
4. **Slice 4: incsearch CTRL-G / CTRL-T (about 700 lines).** `Feed::IncsearchStep`, the frontend's step
   resolution, `Command::Search.from` in core with the match check and the `search_from` trace verb,
   `Feed::ExecuteExAt` with `ExCmd::Place` for `:` lines, every
   rule of E44-E56. Tests: oracle fixtures E44-E54 (cursor and buffer state); PTY tests for E55 and E56; a
   trace round-trip test for `search_from`; the E53 fixture with `<C-o>` for E63. Census: `nvim.key.cmdline.{c_G,c_T}`.
5. **Slice 5: `'cedit'` (about 500 lines).** The option and key, opening the read-only `q:` list with the
   line as its last selected entry, for `:` and `/`/`?` (E37, E38). Tests: PTY tests only (§Evidence).
   Census: `nvim.opt.cedit`.
6. **Slice 6: `M-x` completion, Emacs-only (about 1300 lines).** Turns `emacs_command_by_name` and
   `emacs_action_by_name` into one table (name, command or action) so names cannot drift; the `M-x` source
   with bindings as annotations; the matcher with `basic` and `partial-completion` (and `emacs22` if it
   fits); TAB, `?`, ` [No match]` and the `N possible completions:` listing (R-E1) (M1-M6). **Expected rows
   are derived from ruse's own name list:** a script feeds that list as the collection to
   `emacs -Q --batch` (`try-completion`, `completion-all-completions` with the default styles) for each test
   input and writes the results to a fixture file; the unit and PTY tests read it. This avoids M4's
   library-dependent counts and the minibuffer hang that `tools/parity/oracle.py` documents. Census:
   `EMACS-MINI-1` (partial), `NAT-4`.
7. **Slice 7: option values (about 700 lines, Vim only).** Value completion for every option ruse
   implements, with nvim's value lists (E40). Help tags and user commands wait for `:help` and `:command`.
   Census: none new; it closes the #1108 leftovers listed in the issue's second comment.
8. **Slice 8: the shared engine and `find-file` completion (about 1400 lines).** Moves `find-file`/`write-file`
   onto `CmdLine`, extracts the §3 engine (`SourceKey`, `Query`, `Candidate`, `Policy`, `Engine`) with its
   boundary test, moves the Ex file source and the Emacs prompt onto it through `file_candidates`, and
   gives the Emacs side TAB completion of file names with the slice 6 driver. The Vim `Item`s and everything
   in slices 1-2 stay as they are (§2.3). Census: completes `EMACS-MINI-1`.
9. **Slice 9: fuzzy matching (about 700 lines).** A port of nvim's `fuzzy_match` scorer for `'wildoptions'`
   `fuzzy` (E23), not used for files, as in nvim. Emacs `flex` can reuse it later. Completes
   `nvim.opt.wildoptions`.

The order puts no split before slice 8, so nothing in slices 1-7 is reworked by it.

## Side effects, mitigations and rollback

### Rollback dependencies

| Revert | Also forces reverting | Why |
| --- | --- | --- |
| Slice 1 | 2 (the bar steps through the slice 1 state machine), 9 (uses `'wildmode'` parts) | consumers of the state machine |
| Slice 2 | 9 only for its `'wildoptions'` parsing | 9 reads `wop=fuzzy` |
| Slice 3 | 8 (calls `file_candidates`) | the seam |
| Slice 4 | none | nothing else produces or reads `from`. A revert keeps the field and the `search_from` decoder so traces recorded with them still read, and removes the keys and producers |
| Slice 5 | none | |
| Slice 6 | 8 (uses the Emacs driver) | |
| Slice 7 | none | |
| Slice 8 | none | earlier slices do not depend on the extracted engine |
| Slice 9 | none | |

### Side effects

| Side effect | Mitigation | Rollback |
| --- | --- | --- |
| The new options make the command line depend on session state pushed into `InputEngine` | One `WildConfig` struct pushed on `:set` and config load, like `set_tildeop`; a unit test checks the defaults equal today's constants | revert the slice; the constants come back |
| `Command::Search` gains `from` (core) | Defaults to `None`, so every existing producer is unchanged; core verifies the match at `from` | keep the field, remove the producers |
| E53 copies an nvim quirk (`:s` runs on the stepped line) | Copied on purpose, with a fixture and the E63 jumplist assertion, because users of `:s` with incsearch see it in nvim | drop `Feed::ExecuteExAt` only |
| A new trace verb `search_from` | Written only when a step was used; additive, trace stays v1 (§5) | keep the decoder for the verb, remove the producers |
| `M-x` TAB changes what TAB does in the minibuffer (today it is typed) | It is Emacs's behaviour; there is no case for a literal TAB in a command name | revert slice 6 (and 8) |
| The `M-x` name table must list every name the two `match` statements accept | A unit test resolves every table name and checks it against the old functions before they are removed | revert to the `match` statements |
| Slice 8 moves the file source | The 29 fixtures, `cmdline_completion.rs` and the slice 3 fixtures run unchanged | revert slice 8 alone |
| Non-UTF-8 names stop completing to a U+FFFD name | Listed in F-026 as a divergence | revert the filter in slice 3 |
| PTY tests are slower and timing-sensitive | They wait for the expected rows instead of sleeping, as the terminal tests do since #1947 | n/a |

No slice changes a stored format. Slice 4 adds a `Command` field and the additive trace verb
`search_from`; that is the only change outside `apps/tui`.

## Amendments

Corrections applied in place after acceptance, each from a probe of nvim v0.12.6:

- **Slice 1 (#613):** a typed `'wildcharm'` completes too: `command_line_execute` tests `s->c == p_wcm`
  without `KeyTyped` (`:set wcm=<C-x>` then `:set nu<C-x>` gives `set number`). Slice 1 therefore honours
  it instead of storing it with no effect (§4 and Trade-offs read "no observable effect until user
  mappings"); the E35/E36 mapping tests still wait for user mappings. nvim 0.12 also completes on a typed
  `CTRL-Z` whatever `'wildchar'` is (`|| s->c == Ctrl_Z`); that key is in no slice here and is listed as
  not yet done in F-026. The slice 1 fixtures use option and buffer names instead of the file tree: the
  oracle has no file tree, and the macOS file order is #1963's. A `list` or `noselect` part keeps a single
  match without inserting it (`wim=list:full`, `:set numberw<Tab>` leaves `numberw`), and a `list` listing
  stays on the screen under the menu a later Tab opens (E11).
