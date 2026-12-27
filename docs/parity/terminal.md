---
doc: parity-terminal
project: ruse
title: "Parity: Terminal Capability (Input & Rendering)"
summary: >
  Terminal capability parity for a TUI-first editor: keyboard protocols (Kitty vs legacy
  modifyOtherKeys + ESC/Alt timeout), bracketed paste, synchronized output, truecolor detection,
  graphics protocols (Kitty/Sixel/iTerm) with degradation ladder, OSC 52, mouse/focus, TERM vs
  active probing + tmux passthrough, PTY vs ConPTY, and the grapheme-width problem. Escape
  sequences and detection/fallback cited from primary specs.
audience: [maintainers, contributors, llm-agents]
status: draft
source_of_truth: false
verified_against_upstream: false
related:
  - README.md
  - ../architecture/architecture.md
  - ../anti-patterns/anti-patterns.md
notation: "ESC=\\x1b; CSI=ESC [; OSC=ESC ]; DCS=ESC P; ST=ESC \\; DECSET/RST = CSI ? Pn h/l"
---

# Parity: Terminal Capability (Input & Rendering)

> **⚠️ NOT THE SOURCE OF TRUTH (D-043).** This file is hand-authored and has never been checked
> against a pinned upstream revision. The parity source is the machine-derived census in
> [`spec/parity/inventory/`](../../spec/parity/inventory/), generated from the SHA pins in
> [`spec/parity/upstreams.yaml`](../../spec/parity/upstreams.yaml). These tables survive as *human
> annotation* — reading, grouping and intent — and are migrating onto census IDs. Do not add rows
> here to record a newly discovered upstream feature: humans classify, they do not enumerate.


ruse is TUI-first, so terminal capability *is* product surface. The governing rule (architecture §6):
**never identify a terminal by `TERM` alone; actively probe, keep a per-capability confidence ledger,
degrade safely, and always allow user override.** Every item below has a detection method and a fallback;
these map directly to anti-patterns [TERMIN-*](../anti-patterns/anti-patterns.md) and
[TERMOUT-*](../anti-patterns/anti-patterns.md).

## TERM-KBD — Keyboard protocol
Source: kitty keyboard-protocol; xterm modifyOtherKeys; fixterms.

Retired as hand-authored rows in #91 — census-backed by the neovim `key_encoding` surface
(`src/nvim/tui/input.h` enum `KeyEncoding`, D-043). The three encoding regimes ARE the upstream fact:
`nvim.keyenc.kitty` (was TERM-KBD-1, kitty progressive enhancement), `nvim.keyenc.xterm`
(was TERM-KBD-3, modifyOtherKeys / XTMODKEYS), `nvim.keyenc.legacy` (was TERM-KBD-4, the ESC/Alt
timeout regime). Push/pop-on-exit (was TERM-KBD-2) is the set/reset LIFECYCLE of that surface, not a
separate fact. F-010 derives all four from `nvim.keyenc.*`; the negotiation is fenced by DA1 exactly
as `CSI ? u` `CSI c` in `tui_query_kitty_keyboard`.

`nvim.keyenc.xterm` (#1118, RFC-0030 R6): as nvim 0.13.0 (`tui.c:2585-2595`, `:313-350`), once the probe's DA1
fence replies with no kitty reply ruse asks for modifyOtherKeys (`CSI > 4 ; 2 m`) and resets it
(`CSI > 4 ; 0 m`) on every exit path and before a suspend; not on an `xterm-kitty` family `$TERM` (nvim's
`terminfo_is_term_family`), VTE below 5400, `TERM=dumb` (ruse's own exclusion: nvim asks there too),
`RUSE_NO_KITTY`, under `RUSE_INPUT=crossterm`, or when ruse's reader fails to open (crossterm's parser, which reads
then, drops the keys; the reader opens before the probe, `events::open_reader`). The decoder reads `CSI 27 ; mods ; code ~` (xterm, tmux `extended-keys-format xterm`) and
`CSI code ; mods u` (tmux `csi-u`) as nvim's termkey and TUI read them (`driver-csi.c:143-150`,
`tui/input.c:317-345`, `keycodes.c:607-620`): `C-i`, `C-m` and `C-[` apart from Tab, Enter and Esc. Only an
ASCII letter is folded: with Ctrl it is lowercase and Shift gives the case (`C-S-a` from 65 or 97, and Ctrl on an
uppercase letter, is `<C-S-A>`); without Ctrl a shifted letter is uppercase (`S-a` is `A`, `M-S-a` is `<M-A>`).
Any other key keeps its Shift, from either source: kitty's unshifted base key (`CSI 49 ; 4 u` is `<M-S-1>`,
`CSI 228 ; 4 u` is `<M-S-ä>`) and tmux's shifted one (`S-!` is `<S-!>`). Shift on a non-letter is ignored except by mappings, as nvim:
Normal, Visual and Insert read `<S-!>`, `<S-&>` and `<S-Space>` as `!`, `&` and Space (`input::is_unmodified`),
and so do the command line and the pending-char readers (`f`/`t`, `r`, marks, registers). Not followed: nvim reads a fourth
parameter as nothing and `CSI 27 ; 5 ; 0 ~` as `<C-Space>`; ruse drops both alone (no terminal sends them).

**⚠️ TERMIN-2/3/4**: disambiguate `Ctrl+I`/Tab, `Ctrl+M`/Enter, `Ctrl+[`/Esc; report release/repeat. This
enables ruse's rich profile bindings (architecture §1) without the legacy timeout footgun. Always
pop/reset flags on exit (guards a common real-world corruption bug).

## TERM-PASTE — Bracketed paste (mode 2004)
Source: xterm paste64; cirw.in.
- Enable `CSI ? 2004 h`; content wrapped `ESC[200~`…`ESC[201~`. Detect via `DECRQM` (`CSI ? 2004 $ p`) or set-and-assume.

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-PASTE-2 | **Strip/neutralize escape sequences inside the paste payload** | L1 (security, SEC-5) | Equivalent | high |

<!-- TERM-PASTE-1 (distinguish paste from typed input) retired in #91 — census-backed by
     nvim.termmode.bracketedpaste (mode 2004, src/nvim/tui/tui_defs.h). F-010 derives it from there. -->
<!-- TERM-PASTE-2 is a ruse security requirement (SEC-5), not an upstream probe fact — it stays. -->


**⚠️ TERMIN-5/6**: do not treat paste as key input; do not apply keymaps to paste content (guards a
security + correctness bug — some terminals leak `ESC` through the brackets).

## TERM-SYNC — Synchronized output (mode 2026)
Source: contour vt-extensions.
- BSU `CSI ? 2026 h`, ESU `CSI ? 2026 l`. Detect via `DECRQM` (`CSI ? 2026 $ p`; ps 1/2 = supported, 0/no-reply = unsupported).

<!-- TERM-SYNC-1 (atomic frame updates) retired — census-backed by nvim.termmode.synchronizedoutput.
     F-006 derives it from there. -->

Gate behind detection so it never leaks as visible text (guards TERMOUT-9).

## TERM-COLOR — Truecolor detection
Source: termstandard/colors; terminfo.dev.
- 24-bit SGR `CSI 38;2;r;g;b m`. `COLORTERM=truecolor|24bit` → certain; else `TERM` floor (`-256color`, `-direct`/`RGB`/`Tc`). Respect `NO_COLOR`.
- `NO_COLOR` (set and non-empty) drops every colour SGR in ruse's own `flush_diff` and keeps the attributes
  (bold, reverse, italic, ...), so a Visual selection stays reversed (#1808). crossterm's own NO_COLOR
  handling is turned off (`force_color_output(true)`): it writes SGR 0 in place of a colour, which cancels
  the attributes set before it.

| ID | Capability | Fallback chain | Target | Compat | Weight |
| --- | --- | --- | --- | --- | --- |
| TERM-COLOR-1 | Truecolor with detection | truecolor → 256 (nearest-color) → 16 → mono | L1 | Equivalent | high |

**⚠️ TERMOUT-8**: never assume true color always supported.

## TERM-GFX — Graphics protocols & degradation
Source: kitty graphics; sixel; iTerm2 1337.

| ID | Protocol | Transport | Detection | Target | Compat | Weight |
| --- | --- | --- | --- | --- | --- | --- |
| TERM-GFX-1 | Kitty graphics | `APC G <k=v>;<base64> ST` | transmit+query `i=<id>` → `Gi=<id>;OK` | L1 | Equivalent | med |
| TERM-GFX-2 | Sixel | `DCS q … ST` | DA1 reply contains `4` | L1 | Equivalent | low |
| TERM-GFX-3 | iTerm2 inline | `OSC 1337;File=…:<base64> BEL` | terminal identity (XTVERSION / `TERM_PROGRAM`) | L1 | Equivalent | low |
| TERM-GFX-4 | Pixel↔cell sizing | — | `CSI 14 t` (text-area px), `CSI 16 t` (cell px) | L1 | Equivalent | low |

**Degradation ladder (feature stays, quality drops)** — architecture §6.3:
```
native image → Unicode half-block preview (▀/▄) → ASCII mosaic → metadata placeholder → external open
```
**⚠️ TERMOUT-10/11/12/20**: plugins must NOT emit graphics sequences directly (host-mediated); detect via
DA1 + identity before emitting any binary payload (else garbage on screen); don't confuse pixel/cell size;
don't disable the whole feature when unsupported.

## TERM-OSC52 — Clipboard over the stream
Source: microsoft/terminal; vtdn.dev; tmux-yank-osc52.
- Set `OSC 52 ; c ; <base64> ST` (c=clipboard, p=primary). Get `OSC 52 ; c ; ? ST`.

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-OSC52-1 | Clipboard **write** over terminal (critical for remote/tmux) | L1 | Equivalent | high |
| TERM-OSC52-2 | Clipboard **read** — SECURITY: silent exfiltration; most terminals disable it | opt-in only, L2 | Equivalent | low |

TERM-OSC52-1 write landed as a fallback in #625 slice 1 (no tool, or SSH; tmux passthrough; 1 MiB bound;
[register-model.md §5](../design/register-model.md)); TERM-OSC52-2 read is not implemented.

**⚠️ SEC-7 / TERMIN**: never assume read works; write→OS-clipboard fallback; read requires explicit
confirmation/opt-in (architecture §10). This is Neovim's OSC-52 clipboard provider ([neovim.md](neovim.md) NVIM-PROV).

## TERM-MOUSE — Mouse & focus
Source: xterm ctlseqs.
- Tracking `1000/1002/1003`; **SGR 1006** preferred (`CSI < btn;col;row M/m`); focus events mode `1004` (`CSI I`/`CSI O`).

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-MOUSE-2 | Focus events (backlogged #91 — mode 1004 is SET-only in neovim, never DA1-queried). ruse sets it from the capability ledger (env hint or DECRQM reply, `RUSE_NO_FOCUS` override) and runs the disk check on `CSI I` (#1220); tmux needs `focus-events on` | L1 | Equivalent | med |

<!-- TERM-MOUSE-1 (SGR-1006 mouse) retired in #91 — census-backed by nvim.termmode.mousesgrext (1006)
     plus the nvim.termmode.mousebuttonevent/mouseanyevent probe pair (1002/1003). F-010 derives it there. -->


**⚠️ TERMIN-9/10 + hygiene**: distinguish focus vs key events; mouse is optional; **disable all
mouse/focus modes on exit** (else the shell is flooded with raw sequences — common bug).

## TERM-PROBE — TERM vs active probing & multiplexer passthrough
Source: terminfo.dev; xterm ctlseqs; tmux passthrough.
- `TERM` only asserts a terminfo entry exists, not runtime truth. Probes: **DA1** (`CSI c`, universal → used
  as an ordering **fence**), **DA2** (`CSI > c`), **XTVERSION** (`CSI > 0 q` → name+version), **DECRQM**/`DECRQSS`.
- Recommended: env scan → prior; fire queries + DA1 fence; update per-capability confidence ledger.
- tmux/screen passthrough: wrap `ESC P tmux ; <payload, every ESC doubled> ESC \`; needs `allow-passthrough on`.

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-PROBE-2 | Confidence ledger + user override per capability (backlogged #91 — ruse-ADAPTED, no upstream denominator) | L1 | Adapted | med |
| TERM-PROBE-3 | Multiplexer (tmux/screen) passthrough handling (backlogged #91 — needs a mux census surface) | L2 | Equivalent | low |

<!-- TERM-PROBE-1 (active probing with a DA1 fence) retired in #91 — it IS the neovim term_mode surface
     (src/nvim/tui/tui_defs.h enum TermMode): the DECRQM private modes whose support is proven by reply
     order against a trailing DA1, exactly the "no arbitrary timeout" mechanism. F-010 derives the probe
     mechanism from the nvim.termmode.* set. TERM-PROBE-2 (the confidence ledger) is ruse's own ADAPTATION
     — F-010 acceptance #2 — so it has no upstream fact to census; it stays tracked in the backlog. -->


**⚠️ TERMIN-1/13, TERMOUT-14/15/16/17**: don't judge by `TERM`; don't hardcode tmux; capability is not a
few bools; provide safe fallback + user override.

## TERM-PTY — Unix PTY vs Windows ConPTY
Source: warp.dev; microsoft/terminal; deepwiki ConPTY.

| Aspect | Unix PTY | Windows ConPTY | ruse note |
| --- | --- | --- | --- |
| Fidelity | byte-transparent | **reinterprets grid then re-emits VT** (reorders/drops sequences) | don't assume round-trip fidelity on Windows |
| Resize | `TIOCSWINSZ` + `SIGWINCH` | `ResizePseudoConsole()` | drive resize via platform API, not just SIGWINCH |
| Raw mode | `termios` | console mode flags (`ENABLE_VIRTUAL_TERMINAL_*`) | — |

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-PTY-1 | Unix PTY backend | L1 | Equivalent | high |
| TERM-PTY-2 | Windows ConPTY backend (prefer canonical SGR; don't rely on exotic sequence passthrough) | L1 | Equivalent | med |

## TERM-WIDTH — Grapheme width (the wcwidth problem)
Source: jquast/wcwidth; UAX #11/#29; unicode L2/16027.
- No shared authoritative width function; terminals disagree → cursor desync + corruption.
- EAW F/W = 2 cols; **Ambiguous (A)** = 1 or 2 (locale/terminal); emoji/ZWJ clusters render 2/4/N; VS16 flips
  width inconsistently; regional indicators double-width despite Neutral class; combining marks = width 0.

| ID | Capability | Target | Compat | Weight |
| --- | --- | --- | --- | --- |
| TERM-WIDTH-1 | Grapheme-cluster width model matching the terminal (pinned Unicode version + correction tables) | L1 | Equivalent | high |
| TERM-WIDTH-2 | Configurable East-Asian-Ambiguous handling; cursor-position resync (`CSI 6 n`) | L2 | Equivalent | med |
| TERM-WIDTH-3 | OSC 66 / grapheme-width negotiation where available | L2 | Equivalent | low |

**⚠️ TERMOUT-3/4/5/6/7**: never compute width by char count; handle EAW/emoji/combining marks; don't equate
cursor position with logical text position. This ties to the text engine's byte/char/grapheme distinction
([../architecture/architecture.md](../architecture/architecture.md) §3.2; guards TEXT-2).

---

## Capability Ledger (summary)
ruse maintains a runtime capability ledger, each entry `{value, source: env|terminfo|probe|user, confidence}`,
with a **user override** always winning. Never a bare `bool` (guards TERMOUT-15). Probe order: env → terminfo
prior → active queries fenced by DA1 → update ledger. Every renderer/input path reads the ledger, not `TERM`.
