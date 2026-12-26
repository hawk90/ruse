---
doc: input-engine
project: ruse
title: "ruse Input Engine (C-INPUT)"
summary: >
  The input-engine subsystem BELOW the editing-language and the profiles: it defines the logical key-event
  model (typed keys; modifiers as Kitty 1+bitmask; Ctrl-I≠Tab), resolves key sequences with the two-timer
  timeout policy (mapping-timeout vs key-code-timeout, ambiguous-prefix waiting), runs the keymap resolution
  algorithm across the priority ABI (INV-PRIORITY, incl. the V-28 ordered minor-mode/text-span sub-list) with
  static conflict detection (INV-PROFILE-ISOLATION), holds the independent mode axes (input mode /
  operator-pending / count / register-prefix), and dispatches each resolved sequence either to a semantic
  Command (C-COMMAND) or into the editing-language engine (C-EDITLANG). Covers bracketed-paste (no keymaps on
  paste), IME composition (no transitions mid-compose), the terminal-buffer passthrough chord, and which-key
  prefix discovery.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../architecture/architecture.md          # §1 three profiles, BindingKey tuple, priority ABI
  - editing-language.md                       # C-EDITLANG (D-025) — sits ON TOP of this engine
  - register-model.md                         # C-REGISTER (D-026) — register-prefix axis feeds this
  - positions-history.md                      # C-POSHIST (D-027)
  - ../parity/terminal.md                     # TERM-KBD / TERM-PASTE / TERMIN-*
  - ../parity/vim.md                          # VIM-MAP (timeouts), VIM-MODE-6, VIM-CNT, VIM-REPEAT-DOT
  - ../invariants/reference-invariants.md     # INV-PRIORITY, INV-PROFILE-ISOLATION, INV-CMD-SEMANTIC
  - ../rfc/accepted/RFC-0004-input-profiles.md
  - ../../spec/parity/contracts/keymap-layers.yaml  # the SCOPE axis — the kernel keymap primitive (D-045)
  - ../../spec/parity/contracts/vim-style.yaml      # the Vim profile's own obligations (VS-OBL-1..4)
  - ../../spec/DECISIONS.md                    # D-008, D-025, D-002, D-043, D-045, D-046
notation: "See parity/terminal.md for escape-sequence notation (ESC/CSI/OSC …); this doc does not re-emit sequences."
---

<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->

# ruse Input Engine (C-INPUT)

`C-INPUT` is the mechanical layer that turns **decoded input events into a resolved binding**, and hands that
binding to whatever will execute it. It sits **below** two things this doc is careful not to re-specify:

- **Profiles** ([architecture.md §1](../architecture/architecture.md), [RFC-0004](../rfc/accepted/RFC-0004-input-profiles.md))
  supply the *grammar and keymaps* (Vim/Emacs/Native). C-INPUT is the engine those grammars run **on**.
- **The editing-language engine** `C-EDITLANG` ([editing-language.md](editing-language.md), D-025) *composes*
  `operator + count + motion|text-object` into a Range and emits a Transaction. **That is not this doc.** This
  doc **decodes input and resolves bindings**; when a resolved binding is an operator, C-INPUT feeds
  C-EDITLANG — it never composes ranges itself.

> **One-line boundary.** C-EDITLANG answers *"what change does `dw` make?"*. C-INPUT answers *"the bytes/keys
> just arrived — which binding is `d` then `w`, is the sequence complete or still a prefix, and who receives
> it?"*.

## Problem

The command layer is atomic and profiles are grammars, but nothing between the terminal and those layers is
specified. Getting that middle layer wrong reproduces the exact Neovim/vim-emulation footguns the parity
corpus exists to catch:

- **Key identity is lossy.** `Ctrl-I`/`Tab`, `Ctrl-M`/`Enter`, `Ctrl-[`/`Esc` are the *same byte* under legacy
  encodings ([terminal.md TERMIN-2/3/4](../parity/terminal.md)); a naive model cannot bind them separately.
- **Timeouts are conflated.** Emulators routinely collapse Vim's two independent timers — mapping-timeout
  (`timeoutlen`) and key-code-timeout (`ttimeoutlen`) — into one, breaking `Esc` latency or multi-key maps
  ([vim.md VIM-MAP-1](../parity/vim.md)).
- **Resolution order is ad hoc.** Without a fixed priority ABI, last-loaded plugins silently win and
  conflicts are undetectable ([architecture.md §1.4](../architecture/architecture.md), INV-PRIORITY).
- **Mode is modeled as one enum.** Cramming input-mode × operator-pending × count × register-prefix into one
  `EditorMode` explodes combinatorially ([editing-language.md "Mode axes"](editing-language.md)).
- **Paste and IME leak into the keymap.** Applying keymaps to pasted bytes is a correctness *and* security
  bug ([terminal.md TERM-PASTE-2 / TERMIN-5/6](../parity/terminal.md)); transitioning modes mid-IME-compose
  corrupts CJK input ([architecture.md §6.1](../architecture/architecture.md)).

## Goals

- A **typed key-event model** (`INPUT-EVENT`) rich enough to carry Kitty's `1+bitmask` modifiers, event
  types (press/repeat/release), and the disambiguations of [TERM-KBD-1/2/3](../parity/terminal.md) — so a
  profile can bind `Ctrl-I` and `Tab` to different commands.
- A **key-sequence resolver** (`INPUT-RESOLVE`) with an explicit **two-timer timeout policy** (`INPUT-TIMEOUT`)
  reproducing `timeoutlen`/`ttimeoutlen` and ambiguous-prefix waiting, plus `<nowait>`.
- The **priority-ABI resolution algorithm** (INV-PRIORITY) with the V-28 ordered minor-mode/text-span
  sub-list, and **static conflict detection** (INV-PROFILE-ISOLATION) at load time.
- **Independent mode axes** held as orthogonal state, read by context predicates and by the grammar driver.
- A clean **profile plug-in contract** (`INPUT-PROFILE`): dispatch resolves to a **Command** *or* drives
  **C-EDITLANG** — nothing else.
- Correct **bracketed-paste**, **IME-composition**, **terminal-buffer passthrough**, and **which-key**
  behavior — each with a cited terminal/parity obligation.

## Non-goals

- **Byte-level decoding and capability probing.** The escape-sequence parser, Kitty/legacy detection, the
  DA1-fenced probe, and the confidence ledger live in `C-TERMINAL` ([terminal.md](../parity/terminal.md),
  D-015). C-INPUT *consumes* the normalized events C-TERMINAL produces; it owns the **event vocabulary**, not
  the wire format (see [§Input-source boundary](#input-source-boundary)).
- **Operator/motion composition, promotion, dot-repeat, `g@`.** All in [C-EDITLANG](editing-language.md)
  (D-025). C-INPUT only accumulates the pending operator/count and forwards keys.
- **The register/kill-ring and marks/jumplist data models.** [C-REGISTER](register-model.md) (D-026) and
  [C-POSHIST](positions-history.md) (D-027). C-INPUT only holds the *register-prefix pending state* (the
  `"a` waiting to name the next operator's register).
- **Command semantics and the command registry.** [C-COMMAND](../architecture/architecture.md) / INV-CMD-SEMANTIC.
- **Running Vimscript / real Vim mappings' `<expr>` evaluator body** — non-goal per [vim.md VIM-SCRIPT](../parity/vim.md);
  `<expr>`-style bindings resolve to a *host-evaluated* callback returning a key sequence or command, not a
  Vimscript interpreter.

## Terminology

Uses the glossary in [spec/PROJECT.md] and the invariants registry. Local terms:

- **KeyEvent** — one logical key press/repeat/release with modifiers and (for Kitty text-reporting) associated
  text. The input vocabulary, produced by an input source.
- **KeySequence** — an ordered list of KeyEvents (`d`, then `w`; `Space`, `g`, `s`). The `sequence` field of
  the `BindingKey` tuple ([architecture.md §1.3](../architecture/architecture.md)).
- **Mode axes** — the four orthogonal state variables (§Mode axes), not one enum.
- **Pending state** — the transient accumulation (partial sequence, count digits, register prefix,
  operator-pending) that is the resolver's top-priority tier.

## Invariants

C-INPUT depends on and enforces:

> **Code status (#891):** INV-PRIORITY is only partly enforced. See its marker in
> [reference-invariants.md](../invariants/reference-invariants.md).

- **INV-PROFILE-ISOLATION** — bindings from different profiles never share a key space; a real conflict is
  `same profile + same sequence + overlapping context + same priority`, detected **statically**.
- **INV-PRIORITY** — resolution follows the fixed priority ABI; plugins cannot force global keys. (Tiers
  **provisional** per D-008 open; the *principles* are locked.)
- **INV-CMD-SEMANTIC** — a resolved binding names a semantic command (or drives C-EDITLANG which emits one);
  bindings never carry behavior inline.
- **INV-ASYNC-ORDER** ([D-002](../../spec/DECISIONS.md)) — input is delivered to the single-threaded
  deterministic executor; timers and paste do not race the state machine.
- **INV-TRUST-1** — input capability is gated; a plugin cannot seize global input (see Security impact).

No new `INV-*` is minted here (registry rule, D-022). New local IDs below (`INPUT-*`) are section/boundary
anchors for cross-reference, not invariants.

## Proposed design

### Pipeline overview

```
 input source (C-TERMINAL: bytes → events; future: GUI, RPC :normal)
        │  normalized KeyEvent | Paste | Compose | Focus  (INPUT-EVENT)
        ▼
 ┌──────────────────────── C-INPUT ────────────────────────────────┐
 │  mode axes  ──────────────┐                                      │
 │  (input/op-pending/       │  read by predicates + grammar driver │
 │   count/register-prefix)  │                                      │
 │                           ▼                                      │
 │  INPUT-RESOLVE: gather candidates by priority ABI (INV-PRIORITY) │
 │       → evaluate context predicates → longest-match             │
 │       → INPUT-TIMEOUT (timeoutlen / ttimeoutlen / nowait)       │
 │                           │                                      │
 │        ┌──────────────────┴───────────────────┐                 │
 │  dispatch = Command                     dispatch = Operator      │
 │  (INV-CMD-SEMANTIC)                     (feed C-EDITLANG)         │
 └───────────│──────────────────────────────────│─────────────────┘
             ▼                                    ▼
         C-COMMAND                            C-EDITLANG  (composes range,
      (typed args → Transaction)              emits ONE Transaction — D-025)
```

Bracketed **Paste** and IME **Compose** events **bypass INPUT-RESOLVE entirely** (§Paste, §IME).

### Input-source boundary {#input-source-boundary}

`INPUT-EVENT` is the abstraction that keeps C-INPUT independent of the terminal — the input analogue of the
render IR boundary (INV-RENDER-IR). Any **input source** lowers its raw stream into the same event vocabulary:

| Source | Lowers | Notes |
| --- | --- | --- |
| `C-TERMINAL` | escape/UTF-8 bytes → KeyEvent/Paste/Compose/Focus | owns Kitty vs legacy decode + the [terminal.md](../parity/terminal.md) ledger; C-INPUT never sees a byte |
| GUI frontend (future) | native key/IME events → same | no escape parsing; still emits the same Compose events |
| `:normal` / `:global` / macro / RPC | synthetic KeySequence → same | the "drivable as a library" re-entry ([editing-language.md §Command→input re-entry](editing-language.md), V-9); runs on the deterministic executor, guarded against re-entrant mutation |

Because C-INPUT owns the vocabulary and the sources depend on it (not the reverse), there is no crate cycle:
`C-TERMINAL` (tui stage) implements a producer against the `C-INPUT` (input stage) event contract.

### Key-event model (INPUT-EVENT)

A KeyEvent is a typed struct, never a raw byte or char. Sketch:

```rust
pub struct KeyEvent {
    pub key: Key,               // typed key identity (below)
    pub mods: Mods,             // bitflags: SHIFT|ALT|CTRL|SUPER|HYPER|META|CAPS_LOCK|NUM_LOCK
    pub event: KeyEventType,    // Press | Repeat | Release  (Kitty event-types; TERM-KBD-1)
    pub text: Option<SmolStr>,  // Kitty "report associated text" — the produced graphemes, if any
}

pub enum Key {
    Char(char),                 // a produced character key ('a', '가', '1')
    Named(NamedKey),            // Enter, Tab, Escape, Backspace, F(1..=35), arrows, Home, KP_*, Media…
    // Tab and Enter and Escape are DISTINCT Named variants — never Char('\t')/('\r')/('\x1b').
}
```

**Kitty modifiers = `1 + bitmask` ([TERM-KBD-1](../parity/terminal.md)).** The wire encoding (`CSI unicode ; 1+bitmask u`)
is decoded by C-TERMINAL into `Mods` bitflags; C-INPUT works only with the decoded flags. This is what lets a
profile bind `Shift+Enter`, `Ctrl+Alt+j`, and key **release/repeat** — impossible under legacy encodings.

**Disambiguation ([TERMIN-2/3/4](../parity/terminal.md)) is a first-class property of `Key`, not a mods hack:**

| Chord | Legacy byte | ruse KeyEvent (Kitty on) |
| --- | --- | --- |
| `Ctrl-I` | `0x09` | `Key::Char('i')`, `mods=CTRL` |
| `Tab` | `0x09` | `Key::Named(Tab)`, `mods=∅` |
| `Ctrl-M` | `0x0D` | `Key::Char('m')`, `mods=CTRL` |
| `Enter` | `0x0D` | `Key::Named(Enter)`, `mods=∅` |
| `Ctrl-[` | `0x1B` | `Key::Char('[')`, `mods=CTRL` |
| `Escape` | `0x1B` | `Key::Named(Escape)`, `mods=∅` |

When Kitty is unavailable, C-TERMINAL reports the ambiguous form (`Key::Named(Tab)` for `0x09`, etc.) and
records low confidence; a binding that *distinguishes* `Ctrl-I` from `Tab` is then **unsatisfiable** and the
resolver documents it as degraded rather than silently mis-firing — an [INV-CAP-DEGRADE](../invariants/reference-invariants.md)
consequence surfaced at the input layer.

### Key-sequence resolution (INPUT-RESOLVE) and timeout policy (INPUT-TIMEOUT)

The resolver maintains a **pending KeySequence**. On each KeyEvent it appends and classifies the sequence
against the active candidate set (built per §Priority ABI) into exactly one of:

1. **Complete + unique** — a binding matches and nothing longer can. → dispatch immediately.
2. **Prefix-only** — no binding matches yet, but bindings exist for which this is a strict prefix. → wait for
   more keys (arm the mapping-timer).
3. **Ambiguous** — a binding matches now **and** this is also a strict prefix of a longer binding
   (`<leader>g` = "Git menu" while `<leader>gs` = "git stage"). → arm the **mapping-timer**; if it fires,
   dispatch the shorter match; if a key arrives first, re-classify.
4. **Dead** — no match and no longer prefix. → the sequence cannot resolve; flush per the profile's
   *unmatched* policy (Vim: type the keys as input in Insert mode / beep in Normal; Emacs: `key is undefined`).

**Two independent timers ([VIM-MAP-1](../parity/vim.md)) — the distinction is normative, not cosmetic:**

| Timer | Governs | Vim option | Applies to |
| --- | --- | --- | --- |
| **Mapping-timeout** (`INPUT-TIMEOUT`/map) | how long to wait on an **ambiguous multi-key binding** before taking the shorter match | `timeout` / `timeoutlen` (~1000 ms) | KeySequences (bindings) |
| **Key-code-timeout** (`INPUT-TIMEOUT`/kc) | how long to wait to see if bytes form **one physical key** (legacy `Esc`-prefixed / `Alt` chords) | `ttimeout` / `ttimeoutlen` (~25–50 ms) | *belongs to C-TERMINAL's* decode of `Alt+C ≡ ESC c` ([TERM-KBD-4](../parity/terminal.md)) |

The key-code timeout is a **decode** concern: under legacy encoding, `ESC` then `c` within `ttimeoutlen` is
one `Alt+c` KeyEvent, else two events (`Escape`, then `c`). C-TERMINAL applies it while lowering bytes.
**Under the Kitty protocol this timer is eliminated** — disambiguation reports `Alt` in the bitmask, so
`Esc`-latency footguns vanish ([TERM-KBD-4](../parity/terminal.md)). The mapping timeout is a **binding**
concern and lives here in C-INPUT, over already-decoded KeyEvents. Keeping them in separate layers is what
prevents the classic "made `Esc` laggy to support a two-key map" bug.

- **`<nowait>`** on a binding removes it from ambiguity: if it is complete, dispatch without arming the
  mapping-timer even when longer bindings share the prefix.
- **`<expr>`** bindings resolve to a host callback (not a Vimscript body — Non-goals) that returns keys or a
  command id; the result re-enters the resolver.

### Priority resolution — two axes, not one tier list (INV-PRIORITY) {#priority-abi}

A binding's identity is the tuple `BindingKey{ profile, sequence, context, layer, provenance }`
([architecture.md §1.3](../architecture/architecture.md)). The last two fields replace the single `priority`
integer this doc previously carried, because **the eight-tier priority ABI was one list answering two
questions** (D-046):

- **Scope** — *is this keymap consulted at all, and when?* Old tiers 1–3. **Decided** (D-045): this is an
  ordered stack of keymap **layers**, specified in
  [`spec/parity/contracts/keymap-layers.yaml`](../../spec/parity/contracts/keymap-layers.yaml).
- **Provenance** — *within one layer, whose binding wins?* Old tiers 4–8. **Principle locked, ordering still
  open** (D-008), because no upstream census can attest who *registered* a binding; it waits on F-016.

Resolution for the pending sequence:

1. **Filter by active profile.** Only the active profile's bindings are even loaded (INV-PROFILE-ISOLATION) —
   an Emacs binding never enters a Vim resolver.
2. **Walk the layer stack by descending rank** (the scope axis). The first layer that **binds** the sequence
   resolves it. A layer marked `sealed` stops the walk whether or not it bound the key, and that layer's own
   `unmatched_key` policy applies. Vim Style is a **depth-1 sealed** stack (eight namespaces, exactly one
   active, selected by editor state); Emacs Style is **depth-9 unsealed**, selected by what the buffer is;
   a derived map (`Select = Normal + diff`) is **depth-2** and may be collapsed at build time (KL-OBL-6).
   C-INPUT's own pending state (§Mode axes) is the top-rank layer — that is why operator-pending outranks
   everything, and it is a *layer* rather than a hardcoded early-return.
3. **Evaluate context predicates.** Within a layer, keep only bindings whose `ContextExpression`
   (`view.kind == 'text' && input.mode == 'normal'`) holds against the current active-view + mode-axis state
   (evaluated by `C-CONTEXT`). Distinct contexts are **not** a conflict — this is what makes "most conflicts
   disappear" ([architecture.md §1.3](../architecture/architecture.md)).
4. **Provenance decides survivors, longest-match breaks the rest.** Among the candidates left in the winning
   layer, the highest provenance tier wins (workspace → user → plugin-explicit → plugin-suggested →
   built-in); ties resolve by longest sequence (feeding the ambiguity classification above). C-INPUT treats
   the provenance ordering as **data, not a frozen contract** — it is the half of D-008 still open.

**Why the split matters here and not only in the decision record.** Old tier 3 came with a hand-written
exception (V-28): "not flat — stacked minor modes are an *ordered* sub-list, and text-span/overlay keymaps
rank just above the major-mode map." Under the layer stack that exception **dissolves**: a sub-list member is
just another layer. The Emacs census is what forced this — **613 of its 1,952 keyboard bindings live in
major-mode maps**, so tier 3 alone was being asked to hold a nine-deep stack while tiers 4–8 held one rank
each. A resolver built from the flat list would have grown that sub-list as a special case in exactly the
place the general primitive belongs.

**Static conflict detection (INV-PROFILE-ISOLATION).** At keymap **load/registration** time (off the input
hot path), C-INPUT flags any pair that is `same profile + same sequence + overlapping context + same layer +
same provenance`. On a real conflict it **keeps the new binding disabled** and surfaces the resolution prompt
(Keep / Replace / Reassign / Context-scope — [architecture.md §1.2](../architecture/architecture.md)); it does
**not** let the last-loaded plugin win. Context-overlap is decided by the predicate algebra in `C-CONTEXT`
(satisfiability of `ctx_a ∧ ctx_b`), so `text`-vs-`git-status` bindings are provably non-overlapping. Note the
sharpened definition of "same priority": two bindings in *different layers* are never a conflict, because the
stack already orders them — a plugin binding `<C-n>` into the popup layer does not conflict with the user's
`<C-n>` in the buffer layer, and previously that pair looked like a tier collision.

### Mode axes — independent state, not one enum {#mode-axes}

C-INPUT holds mode as **four orthogonal axes** ([editing-language.md "Mode axes"](editing-language.md);
avoids the `EditorMode` combinatorial explosion). Profiles that don't use an axis leave it at its unit value.

| Axis | Values (Vim surface) | Owner of *transitions* | Read by |
| --- | --- | --- | --- |
| **input mode** | Normal / Insert / Visual{char,line,block} / Replace / Select / Cmdline / Terminal-job | profile grammar driver | context predicates (`input.mode`), resolver |
| **operator-pending** | none / `Pending{op, count1}` | set here on operator dispatch; consumed by **C-EDITLANG** | tier-1 priority; which-key |
| **count** | count-buffer (digits `[1-9][0-9]*`, leading `0` is the motion `0`) | accumulated here | multiplied `count1 × count2` **inside C-EDITLANG** (VIM-CNT) |
| **register-prefix** | none / `"x` pending | accumulated here on `"`; consumed by the next operator/put | passed as `RegisterId` to C-EDITLANG / put command ([register-model.md](register-model.md)) |

Crucial split of responsibility: C-INPUT **accumulates** operator-pending, count, and register-prefix as
pending state and **routes** them; it does **not** apply them. The moment a motion/text-object completes the
operator-pending sequence, C-INPUT hands `{operator, count1, count2, register, motion-keys}` to C-EDITLANG,
which performs promotion, builds the Range, and emits the single Transaction (D-025). `<Esc>` clears all
pending axes (aborts operator-pending with no change).

#### v0 status — the TUI `InputEngine` (SHIPPED)

The v0 frontend engine (`apps/tui/src/input/mod.rs`) implements a slice of this: Vim, Emacs and Native profiles
(`input/vim.rs`, `emacs.rs`, `native.rs`) over the keymap primitive, with no timers or priority ABI. It holds the
axes **orthogonally**, as the model
requires, rather than as ad-hoc booleans with implicit precedence (the anti-pattern this doc's Problem names).
Three transient axes plus sticky repeat state:

- **count** — `u32`, the accumulating numeric prefix.
- **operator-pending** — `Option<OpPending{op, count}>` (`d`/`c`/`y`), with the register prefix selected through
  `Awaiting::RegisterSelect`.
- **key-expectation** — `Awaiting::{ Nothing | FindTarget | TextObjectChar | GSecond | ReplaceChar | … }`: a single
  enum, so awaiting two things at once is **unrepresentable** (the concrete leak the ad-hoc booleans risked).

`feed` resolves in one **fixed precedence**, so the hierarchy is explicit, not encoded in statement order:
**input-mode** (Insert consumes text) → **the key-expectation tier** (a pending `FindTarget`/`TextObjectChar`
resolves first) → **base keys** (count, operators, motions, actions, and the shared `f`/`;`/`,` initiators that
work in Normal *and* Visual while preserving the operator axis, so `dfx` composes). Every non-`Pending`
outcome runs through `reset()`, and this is **enforced by a property test** (`no_pending_state_ever_leaks`):
over random key/mode sequences, no partial command ever leaks past a completed/ignored/mode-open outcome, and
`TextObjectChar` never holds without an operator. A second property pins `feed` determinism.

**That ladder in the model above (D-045).** Each Vim namespace is a layer in `VimProfile` (`input/vim.rs`) that
declares its `unmatched_key` (`crates/core/src/command/keymap.rs`, [vim-style.yaml](../../spec/parity/contracts/vim-style.yaml)
VS-OBL-1), so a miss in an `open` namespace is not funnelled into one `Feed::Ignored`. The pending state and
key-expectation tiers are still engine code ahead of the layer lookup; §Priority resolution above is the target.

**v0 Command-line mode (VIM-MODE-7)** (PRD F-026). The `:`/`/` line is owned by the engine (`input/cmdline.rs`).

- **Command-line is a real input-mode**, the `Cmdline` value already listed in the Mode-axes table above — one
  mode owner. It carries a *prompt* (`:` ex vs `/`/`?` search), the line buffer and a caret (a char index).
- **The engine routes it**, like Insert: a `Cmdline` branch turns keys into command-line edits; `<CR>` dispatches
  the ex/search command; `<Esc>` and `C-c` abort, `C-j` runs the line, and no unbound chord appends its letter
  (#599). The line editor (`:help cmdline-editing`, #612) is the pure `CmdLine` in `input/cmdline.rs`:
  `<Left>`/`<Right>`, `<Home>`/`<End>` = `C-b`/`C-e`, `<S-Left>`/`<C-Left>` and `<S-Right>`/`<C-Right>` (by
  space-separated word), `<BS>`/`C-h` and `<Del>` around the caret (on an empty line they abandon it, #811),
  `C-u`/`C-w` before the caret, `<Insert>` overstrike, `C-v`/`C-q` literal or numeric-code entry (`C-v <CR>`
  types `^M`), `C-k` digraphs, and `C-r {reg}` / `C-r C-r {reg}` / `C-r C-o {reg}` / `C-r C-w` / `C-r C-a` /
  `C-r C-l` (the frontend reads the register or buffer text and splices it at the caret). `<S-Up>`/`<S-Down>` and
  `<PageUp>`/`<PageDown>` walk history unfiltered like `C-p`/`C-n`; `<Up>`/`<Down>` filter by the text before the
  caret. The Emacs `M-x` minibuffer shares the editor with Emacs keys (`C-g` quits; `C-a`/`C-e`/`C-b`/`C-f`/`C-d`/
  `C-k`). The frontend only renders the prompt + buffer (control chars as `^X`) + caret.
- **Precedence** stays the fixed ladder (input-mode → key-expectation tier → base keys); `Cmdline` sits at
  the input-mode level beside Insert, so it is total and testable by the same no-leak property.
- **Buffer bytes that are not UTF-8 (#1642, decided and built).** The command line stays a `String`; no byte
  command line and no private escape in it. nvim v0.12.6 (`--clean`) does not splice the raw byte for
  `C-r C-w` / `C-r C-a` / `C-r C-l`: it feeds the text char by char, so byte 0xFF of `foo<ff>bar` arrives as the
  Latin-1 char `ÿ` (U+00FF, UTF-8 `c3 bf`). That is what `getcmdline()`, the display (`fooÿbar`, not `<ff>`),
  `histget(':')`, `@:`, a `:s` replacement (it writes `c3 bf`) and an `:e` file name hold. The pattern still
  finds the byte because nvim's NFA engine decodes a byte that is not UTF-8 as the char of its value, so a
  literal `ÿ` takes byte 0xFF — except as the char a match starts with, which nvim skips to by its UTF-8 form
  (`:s/<C-r><C-w>/` on `<ff>bar` is E486). So the frontend splices `pattern::as_typed` (each such byte as its
  Latin-1 char) and the regex front-end owns the matching rule ([vim-regex.md](vim-regex.md), "Text that is
  not UTF-8"). Chosen over the alternatives because it is what nvim holds: splicing the engine's escape char
  (U+10FF80-U+10FFFF) would match the leading byte nvim misses and leak the raw byte into a replacement, `@:`
  and history, and a `Vec<u8>` command line would change every cmdline consumer for no nvim-visible gain.
  Not covered (follow-up): the literal pastes `C-r C-r C-w` / `C-r C-o C-w` and `C-r {reg}` of a register
  holding a raw byte, where nvim does put the byte itself on the line (shown `<ff>`, kept in history); ruse
  splices the register's U+FFFD replacement there.

**Shipped:** command-line & search **history** (`:help cmdline-history`, #452). The engine owns
two SEPARATE rings — `:` ex lines and `/`+`?` search patterns (Vim keeps them apart; `/` and `?` share the
search ring) — populated on `<CR>` (empty ignored; an immediate repeat is de-duplicated by moving it to the
most-recent slot). The prompt recalls with `<Up>`/`<Down>` (PREFIX-FILTERED by the draft typed before the
walk) and `<C-p>`/`<C-n>` (RAW ring, unfiltered — the nvim-verified distinction); `<Down>` past the newest
restores the typed draft. The ring + recall walk live in a pure, unit-tested `CmdHistory`/`HistWalk`
(`apps/tui/src/input/history.rs`). `q:`/`q/`/`q?` open a read-only history window (`input/cmdwin.rs`; editable
in [buffer-arena-and-global-state.md](buffer-arena-and-global-state.md) slice 4, #947), and incsearch highlights
through `apps/tui/src/syntax/highlight/search.rs` (it ignores `ignorecase`/`smartcase`, #824).

**Shipped:** command-line **completion** (`:help cmdline-completion`, #613) at nvim v0.12.6's defaults
(`wildmode=full`, `wildoptions=pum`). `apps/tui/src/input/complete.rs` reads the `:` line before the caret into
an `Expand` context (modifiers, range, command word, then the argument after the last command-separating `|`)
and asks an ordered list of `CompletionSource`s — Ex command names, file/directory names (`%`/`#`, escaping,
`'suffixes'` last), buffer names, `:set` option names and values; more register with `Completer::register`.
The engine has no buffers or options, so `<Tab>`/`<S-Tab>`/`CTRL-D`/`CTRL-L`/`CTRL-A` surface as
`Feed::CmdlineComplete` and the session answers with a `CompletionContext`; the wildmenu itself (cycling,
`CTRL-E`/`CTRL-Y`, `<Up>`/`<Down>` over directories) is `CmdLine` state. Where nothing completes, `<Tab>` is typed
literally (`:s/a/<Tab>`); the `/` line completes nothing.

**Shipped:** `'wildmode'`, `'wildmenu'`, `'wildchar'` and `'wildcharm'` (RFC-0032 slice 1, D-073). They live on
the engine (`InputEngine::wild_options`, `input/wildmode.rs`), pushed by `:set` and the `editor.wild*` config
keys. The state machine copies nvim's `command_line_wildchar_complete`: the first wildchar expands the word with
the first `'wildmode'` part and keeps the matches in `CmdLine.wild` (with or without the menu shown, nvim's
`xp_numfiles` > 0); each later wildchar uses the next part (the last repeats) to list them once, insert their
common part or step to the next. `CTRL-N`/`CTRL-P`/`<S-Tab>` step through kept matches and open the menu under
`'wildmenu'`; `<Left>`/`<Right>`/`CTRL-E`/`CTRL-Y` act on them only while the menu or a `list` listing is shown.
The machine consumes the sources' `Item`s and never asks a source (RFC-0032 §2.3). `lastused` passes a flag to
the buffer source, which orders by a session map of when each buffer was last current (`Session::buffer_used`,
seconds, stamped while no command line is open), the current buffer last. `'wildchar'`/`'wildcharm'` are nvim
key codes (`input/key_option.rs`); a typed `'wildcharm'` completes too, as in nvim v0.12.6. A wildchar that
finds nothing to complete types itself if it is `<Tab>` or a printable key; another `<Tab>` on the `:` line
types `^I`.

**Shipped:** `c_CTRL-R_=` (#1593) on the `:` and `/` lines. The engine sets the open line aside in
`CmdLine::outer` and opens the `=` prompt (`ExprTarget::Cmdline`). `<CR>` puts the line back and surfaces the
expression as `Feed::CmdlineInsertExpr` (an empty one is the last expression, shared with `"=` and
`i_CTRL-R_=`). The session evaluates it with `ruse_core::eval_expr` and splices the result at the caret as
typed, or shows the `ExprError` message `"=` shows. `<Esc>`/`CTRL-C`, and `<BS>` on the empty prompt, put the
line back unchanged, with the operator a `/` line carries. `CTRL-R =` at the `=` prompt is ignored, as in nvim.

**Deferred:** the `'wildoptions'`/`'wildignore'` options (RFC-0032 slices 2-3), nvim 0.12's `c_CTRL-Z`,
incsearch `c_CTRL-G`/`c_CTRL-T`, `M-x` completion, `c_CTRL-R_CTRL-F`/`_CTRL-P` on the `:` line, the expression prompt's history,
`c_CTRL-^`, the `'digraph'` `{char1} <BS> {char2}` form, and the full INPUT-RESOLVE timeout/priority machinery
above.

### How a profile plugs in (INPUT-PROFILE)

A profile supplies three things and nothing more:

1. **Keymap tables** — `BindingKey` tuples resolving onto a **dispatch target**.
2. **A grammar driver** — a small state machine that owns *input-mode* transitions and decides, for a resolved
   binding, which dispatch target applies (e.g. Vim's `d` in Normal → operator; `d` in Insert → literal text).
3. **Mode-axis definitions** — which axes it uses and their value sets (Emacs uses input-mode + prefix as a
   pending sequence; it does not use operator-pending/count the Vim way).

A resolved binding has exactly **two** dispatch outcomes — this is the whole contract between C-INPUT and the
layers above:

```rust
pub enum Dispatch {
    Command { id: CommandId, args: TypedArgs },   // → C-COMMAND (INV-CMD-SEMANTIC)
    Operator { op: OperatorId },                  // → set operator-pending; hand off to C-EDITLANG
}
```

- **`Command`** covers everything atomic: motions-as-cursor-moves (no pending operator), `:w`, `p`/put,
  `editor.delete_selection` (the Emacs/Native **sibling** path where a selection already exists —
  [editing-language.md §7](editing-language.md)), palette actions, plugin commands. C-INPUT calls C-COMMAND
  with typed args; the command flows through the normal transaction pipeline.
- **`Operator`** is the *only* thing that engages C-EDITLANG: it sets the operator-pending axis, then
  subsequent keys are resolved (still through INPUT-RESOLVE, now at tier-1 priority) as a motion/text-object
  whose *keys* are forwarded to C-EDITLANG for composition. C-INPUT does not know what range `w` produces —
  that is C-EDITLANG's job.

This is the precise line between the two docs: **C-INPUT decodes + resolves + routes; C-EDITLANG composes.**

### Bracketed paste — keymaps are NOT applied {#paste}

Paste arrives as a **distinct event**, never as KeyEvents ([TERM-PASTE-1](../parity/terminal.md),
[TERMIN-5/6](../parity/terminal.md)). C-TERMINAL brackets the payload (mode `2004`) and emits
`InputEvent::Paste(text)`. Mode 2004 goes on before the startup capability probe (unless `RUSE_NO_PASTE`)
and is turned off again if the ledger does not keep it, so a paste made while the probe reads the terminal is
marked too: the probe's typeahead (`caps::typeahead::decode`, #1013) replays a `CSI 200 ~ … CSI 201 ~` span
as one paste event, not as keys (#1745). A paste still open when the DA1 fence ends the probe is read on to
its end code, bounded by 1 s without a byte and 10 s in all; its text is not cut at the 4 KiB cap on typed
keys, only at a 64 MiB memory bound past which the rest of the paste is read and dropped (#1789). C-INPUT:

- **Bypasses INPUT-RESOLVE and the mode axes entirely** — no keymap, no operator-pending consumption, no
  count. A pasted `d` is the letter `d`, not the delete operator.
- Routes the payload as a **single text-insert Command** (one Transaction) at the cursor in an insert-capable
  mode, or into the command-line/search buffer if that is focused. Per mode, as nvim v0.12.6's `vim.paste`
  (#600, `InputEngine::paste`): Insert → `Command::InsertPaste`, part of the insert session (one undo step,
  `.` replays it); Replace → `Command::ReplacePaste` (overwrite); Normal → `a{text}<Esc>`, recorded as that
  change; Visual/Select → delete the selection, insert where it was, back to Normal; command line → the first
  line only; Terminal → the PTY child (bracketed only if the child set mode 2004); Emacs →
  `Command::EmacsPaste` (`xterm-paste`: kill-new + yank). CRLF and lone CR become LF. A picker or `:s///c`
  loop declines a paste with a message; a paste is not captured by a macro recording.
- Treats the payload as **untrusted**: escape sequences inside it are stripped/neutralized by C-TERMINAL
  before the event reaches C-INPUT ([TERM-PASTE-2](../parity/terminal.md), SEC-5) — some terminals leak `ESC`
  through the brackets, so C-INPUT additionally never re-interprets paste text as events even if it contains
  control bytes. Today `input::paste_text` drops ESC and the C1 controls (U+0080–U+009F) from every paste
  (nvim inserts them literally). A read holding only
  the ESC of `CSI 200 ~` still decodes as the Esc key: that needs the key timeout of #629.

### IME composition — no transitions mid-compose {#ime}

Composition (CJK/dead-keys) is a **Compose event stream**, not KeyEvents ([architecture.md §6.1](../architecture/architecture.md)):

```
Compose::Start → Compose::Update(preedit) … → Compose::Commit(text) | Compose::Cancel
```

While a composition is active, C-INPUT is in a **compose-guard**:

- **No mode-axis transitions and no keymap resolution.** Keys feeding the IME must not trigger operators,
  counts, or mode changes. Only `Compose::Commit(text)` produces input — routed like paste, as a text-insert
  Command (respecting the current insert-capable mode).
- `Compose::Update(preedit)` is handed to the renderer as pre-edit decoration (via the query/render path), not
  to the resolver.
- `Compose::Cancel` drops the pre-edit with no state change. `Esc` during compose cancels the composition
  first; it does **not** fall through to a mode change until composition has ended.

### Terminal-buffer passthrough chord {#passthrough}

Inside a PTY-backed terminal buffer (input-mode `Terminal-job`), keys must reach the child process, yet the
user still needs an escape route to the editor's prefix keys ([architecture.md §6.1](../architecture/architecture.md):
"provide an escape route… do not hardcode tmux/screen passthrough"). C-INPUT models this as a **configurable
passthrough chord** (Vim surface: `C-w`, then a Terminal-Normal command; Neovim's `C-\ C-n`):

- In `Terminal-job` mode the tier-2 (active-view) keymap for the terminal widget claims almost the whole key
  space and forwards KeyEvents to the PTY writer as encoded bytes.
- The **single** reserved chord is resolved by C-INPUT *before* forwarding and switches the input-mode axis to
  `Terminal-Normal`, where the normal editor keymaps apply again. The chord is a binding like any other (not
  hardcoded), so it is user-rebindable and profile-specific.
- Nothing about tmux/screen is special-cased here; multiplexer passthrough is a C-TERMINAL output concern
  ([TERM-PROBE-3](../parity/terminal.md)).

### Which-key / prefix discovery {#which-key}

Prefix discovery reuses the resolver's candidate set — it is not a second keymap. When the pending sequence is
a **prefix** (classification 2/3 above) and either the mapping-timer's discovery delay elapses or the user
requests it, C-INPUT emits a **query snapshot** (INV-QUERY-SNAPSHOT) of the continuations: for each candidate
whose sequence extends the pending prefix, `{next-key, label, group?}`, already filtered by profile + priority
+ context. The status line / popup renders it (via the render path — C-INPUT emits no bytes, INV-RENDER-IR).
Because it is the *same* candidate set the resolver would use, which-key can never disagree with what a key
actually does. Operator-pending and register-prefix pending states are surfaced the same way (what motions/
text-objects are valid after `d`, what registers after `"`).

## Failure modes

- **Dead sequence (classification 4).** No match, no longer prefix → flush per the profile's unmatched policy
  (typed as input / beep / `key is undefined`); pending axes cleared. Never a silent hang.
- **Real static conflict.** New binding kept **disabled** until the user resolves; the resolver keeps using the
  existing binding meanwhile (safe default — [architecture.md §1.2](../architecture/architecture.md)).
- **Unsatisfiable disambiguation (Kitty absent).** A binding that distinguishes `Ctrl-I`/`Tab` etc. is marked
  degraded (INV-CAP-DEGRADE); it does not mis-fire on the ambiguous byte.
- **Unknown context predicate / stale profile version.** Binding is **inert** (additive-reader tolerance,
  INV-ADDITIVE), not a resolver crash.
- **Plugin attempts a forced global key.** Rejected by the priority ABI (INV-PRIORITY); plugin may only
  *suggest* or bind within its own view.
- **Partial/malformed byte stream.** Handled in C-TERMINAL (parser does not stall — [terminal.md](../parity/terminal.md));
  C-INPUT only ever sees well-formed events, so a malformed sequence cannot wedge the resolver.

## Recovery behavior

- `<Esc>` (or the profile's cancel) is a **universal reset**: clears pending sequence + all mode axes,
  aborts operator-pending with no change, cancels an in-flight compose (compose first, then mode). This is the
  guaranteed escape hatch out of any pending state.
- A resolver in a stuck prefix after the mapping-timeout is impossible by construction — the timer forces a
  terminal classification (dispatch shorter / flush dead).
- Because input runs on the deterministic executor (INV-ASYNC-ORDER, D-002), a timer firing and a key arriving
  are ordered, never racing; recovery is deterministic and replayable (supports differential tests).

## Security impact

- **Input capability is gated (INV-TRUST-1).** A plugin cannot register a global key or observe the raw input
  stream; it *suggests* bindings (user-accepted) or owns keys inside its own view. No keylogging surface.
- **Paste is untrusted (SEC-5).** Keymaps are never applied to paste; embedded escapes are stripped
  ([TERM-PASTE-2](../parity/terminal.md)); paste cannot invoke commands.
- **`<expr>`/host callbacks** run under the same trust principal as their source (user config vs plugin) and
  cannot escalate by being bound to a key — command side effects remain capability-gated
  ([RFC-0004 Security](../rfc/accepted/RFC-0004-input-profiles.md)).
- The passthrough chord is the *only* key that crosses from a PTY child back to the editor, so a program
  running in a terminal buffer cannot spoof editor commands via its output.

## Performance impact

- **Conflict detection is static** (load time), off the per-keystroke path.
- **Resolution is O(pending-length × candidates-in-winning-tier)**, not a full keymap re-index per keystroke;
  candidate sets are indexed by `(profile, first-key)` and context predicates evaluate against a small
  active-view state.
- **No per-profile command duplication** ([architecture.md §9](../architecture/architecture.md)): one command,
  many input surfaces; C-EDITLANG is the only per-grammar cost and is shared by Vim/Native.
- **Mode axes are small enums/ints**, not boxed state; pending state is a short `SmallVec` of KeyEvents.
- Timers are scheduled on the executor, not busy-waited.

## Compatibility impact

- Directly enables the [vim.md](../parity/vim.md) input-side checklist items: `timeoutlen` vs `ttimeoutlen`
  (VIM-MAP-1), operator-pending as a transient state (VIM-MODE-6), count multiplication routing (VIM-CNT),
  and the input half of dot-repeat (VIM-REPEAT-DOT — C-INPUT records the driving key sequence; C-EDITLANG owns
  the change-intent).
- Enables the rich Kitty-based bindings ([TERM-KBD-1/2/3](../parity/terminal.md)) without the legacy Esc-timeout
  footgun; degrades cleanly when only legacy encoding is available.
- Profiles are **versioned packages** ([architecture.md §11.1](../architecture/architecture.md)); the
  provisional priority tiers (D-008 open) may change before F-003/F-016 **without** a profile major bump,
  precisely because they are documented as not-yet-stable.

## Observability

- The status line renders the **current input-mode, active prefix, operator-pending, count, and register-prefix**
  ([architecture.md §7](../architecture/architecture.md)) from a subscribed snapshot (INV-STATUS) — C-INPUT
  never draws.
- **Introspection**: key→command-as-currently-bound and command→binding (Emacs-style live help); the resolved
  tier and the winning `BindingKey` are inspectable, so "why did this key do that?" is answerable.
- Disabled bindings and conflict decisions are **visible**, not hidden.
- Every dispatched sequence carries an origin (`UserInput` | `Macro` | `Plugin` | `RemotePeer`) into the
  transaction (INV-ORIGIN), so replayed/driven input is traceable.

## Alternatives

1. **Decode bytes inside C-INPUT.** Rejected — couples the resolver to terminal quirks and blocks a future GUI
   source; the `INPUT-EVENT` boundary keeps decode in C-TERMINAL (mirrors INV-RENDER-IR for output).
2. **One `EditorMode` enum instead of axes.** Rejected — combinatorial explosion (Insert×op-pending×count×…);
   the four-axis model is the same reasoning [editing-language.md](editing-language.md) adopts.
3. **A single unified timeout.** Rejected — conflates binding-ambiguity (`timeoutlen`) with physical-key
   decode (`ttimeoutlen`), reproducing the "Esc is laggy" emulator bug (VIM-MAP-1).
4. **Trie/automaton compiled across all tiers at once.** Rejected for now — flattening the priority tiers
   (especially the V-28 ordered sub-list) into one automaton loses the tier semantics and static
   conflict-detection granularity; per-tier candidate gathering keeps the ABI legible. (Revisit if the
   per-keystroke cost is ever measured as hot.)
5. **Let the resolver compose operator+motion itself.** Rejected — that *is* C-EDITLANG (D-025); duplicating it
   in the input layer re-creates the coupling D-025 exists to remove.

## Rejected approaches

- **Applying keymaps to paste** ([TERMIN-5/6](../parity/terminal.md)) — a correctness+security bug; paste
  bypasses resolution entirely.
- **State transitions during IME compose** ([architecture.md §6.1](../architecture/architecture.md)) — corrupts
  CJK input; the compose-guard forbids it.
- **Last-loaded-plugin-wins** ([architecture.md §1.2](../architecture/architecture.md)) — replaced by static
  conflict detection + user resolution (INV-PROFILE-ISOLATION).
- **Plugins forcing global keys** — rejected by INV-PRIORITY; suggest-only, or own-view-only.
- **Hardcoding tmux/screen passthrough** — the passthrough chord is an ordinary rebindable binding; multiplexer
  handling stays in C-TERMINAL.
- **Modeling `Tab`/`Enter`/`Esc` as `Char('\t'/'\r'/'\x1b')`** — loses the `Ctrl-I`/`Ctrl-M`/`Ctrl-[`
  distinction (TERMIN-2/3/4); `Named` variants are distinct from control-char `Char`s.

## Trade-offs

- **An explicit event vocabulary + input-source indirection is more than "read a keycode".** Accepted: it is
  the only structure that supports Kitty richness today and a GUI/RPC source tomorrow without rewriting the
  resolver.
- **Two timers add state.** Accepted and deliberate — collapsing them is the specific footgun being avoided.
- **Provisional *provenance* tiers (D-008, still open) create temporary ambiguity.** Accepted: locking
  unvalidated tiers is worse (D-010); the *principles* (isolation, user-override, no forced global keys,
  static detection) are enough to be safe now. Narrowed by D-046 — the scope half of the old eight-tier list
  is no longer provisional, so this ambiguity now covers five tiers instead of eight.
- **Two ordering axes (scope + provenance) are more machinery than one priority integer.** Accepted, and it
  is a cost paid in the resolver's data model, not at runtime: the walk is still one pass down the stack. The
  alternative — keep one integer — is what produced V-28, a hand-written "this tier is secretly a sub-list"
  exception carried in prose because the model had nowhere to put it (D-046).
- **The layer stack is general enough to express profiles ruse does not ship.** Accepted deliberately. The
  Helix census (`role: reference`, not a compatibility target) shows a depth-2 derived map, and the model
  absorbs it for free; a disjoint router would need a bespoke inheritance feature or 301 duplicated bindings.
  Generality bought with no extra mechanism is not speculative generality.
- **The Command-vs-Operator dispatch split means the input layer knows "this key is an operator".** Accepted:
  it is the minimal knowledge needed to route to C-EDITLANG; the engine still owns all range/promotion logic.

## Reference Invariants

- **INV-PRIORITY** — resolution descends the layer stack, then provenance picks within a layer (D-045, D-046);
  plugins cannot force global keys. (Provenance order provisional — D-008 open.)
- **INV-PROFILE-ISOLATION** — profiles never share a key space; real conflicts (`same profile + sequence +
  overlapping context + priority`) are detected statically.
- **INV-CMD-SEMANTIC** — a resolved binding names a semantic command (or drives C-EDITLANG, which emits one);
  no behavior inline in bindings.
- **INV-ASYNC-ORDER** (D-002) — input, timers, paste, and compose are ordered by the single-threaded
  deterministic executor.
- **INV-CAP-DEGRADE** — Kitty-dependent disambiguation degrades (marked unsatisfiable) rather than mis-firing
  when only legacy encoding is present.
- **INV-QUERY-SNAPSHOT / INV-RENDER-IR** — which-key and status render from snapshots; C-INPUT emits no bytes.
- **INV-TRUST-1 / INV-ORIGIN** — input capability is gated; every dispatch carries an origin.
- (Registry: [reference-invariants.md](../invariants/reference-invariants.md). No new `INV-*` minted here.)

## Migration strategy

The two-timer policy and the rest of `INPUT-RESOLVE` land against the Vim profile first. The provisional priority tiers are finalized once F-003 (this
engine) and F-016 (real plugins) exist (D-008 re-evaluation).

## Test strategy

- **Differential (parity corpus, TEST-2):** `timeoutlen`/`ttimeoutlen` boundary behavior; ambiguous-prefix
  resolution (`<leader>g` vs `<leader>gs`); `<nowait>`; `Ctrl-I`≠`Tab` etc. under Kitty and the degraded
  fallback under legacy; operator-pending routing and `<Esc>` abort.
- **Property:** resolution is deterministic and terminating for any KeyEvent stream (no stuck prefix past the
  timer); pending axes always cleared by the universal reset; paste/compose never invoke a command.
- **Static-analysis tests:** conflict detector flags exactly `same profile + sequence + overlapping context +
  priority` and *not* mutually-exclusive contexts; priority-tier ordering incl. the V-28 sub-list resolves as
  specified.
- **Security:** pasted payloads containing `d`, `:q!`, and raw `ESC` never resolve as keys/commands; a terminal
  child's output cannot trigger the passthrough chord.
- **Executor ordering:** timer-fire vs key-arrival interleavings are replayable (INV-ASYNC-ORDER).

## Open questions

- **Exact mapping-timer values and the which-key discovery delay** (separate from `timeoutlen`?) — tune on real
  use (ties D-008 re-evaluation).
- **The provisional provenance tiers** (esp. plugin-explicit vs plugin-suggested) — **open per D-008**;
  cannot be validated pre-F-016. *(The tier-3 ordered sub-list, V-28, is no longer part of this question:
  D-046 moved it to the scope axis, where a sub-list member is just another layer.)*
- **Whether provenance can ever reorder layers** rather than bindings within one (e.g. a plugin that must
  install a whole layer above the user's). If it can, the two axes are not independent and D-046 needs a
  joining rule.
- **`<expr>`/host-callback contract** — argument surface and re-entrancy limits for a callback that returns
  keys vs a command (must not re-enter mid-transaction; INV-ASYNC-ORDER).
- **Legacy-degrade UX** — how prominently to surface an unsatisfiable disambiguation binding to the user
  (silent-degrade vs warn).
- **Select-mode / `vmap` coverage** ([vim.md VIM-MAP-1](../parity/vim.md)) — how the input-mode axis exposes
  the Visual+Select duality to context predicates without a fifth axis.
- **`:normal`/`:global` re-entry depth** and interaction with the pending mode axes when driven input arrives
  while interactive pending state exists (coordinate with [editing-language.md](editing-language.md) V-9).
