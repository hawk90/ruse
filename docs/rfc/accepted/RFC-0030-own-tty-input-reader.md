---
doc: rfc
project: ruse
title: "RFC-0030: ruse owns the Unix tty input reader"
summary: >
  crossterm 0.29 reads the terminal with a blocking read inside its decoder, so a lone partial escape
  sequence (`ESC [`, `ESC O`) blocks the event loop (#2525, INV-WAKE) and then drops the key that follows it.
  It has no escape timeout, drops the modifyOtherKeys form `CSI 27 ; mods ; code ~` (#1118), drops the
  in-band resize report ruse asks for, and spins on EOF. Its parser is private, so no wrapper can fix these.
  This RFC measures five options and proposes: first (v0.2.17) read a private, non-blocking open of the tty
  under crossterm, as libuv's `uv_tty_init` does (nvim instead sets the shared fd non-blocking and restores it,
  which leaks on SIGKILL), which closes #2525's loop block; then, in the same milestone, on Unix ruse reads
  the tty itself and decodes it with crossterm 0.29's parser vendored and patched, with the escape deadline
  a session timer set in each profile's own config (Vim and Native: the Vim options `ttimeout`/`ttimeoutlen`;
  Emacs: `emacs.read_key_delay`, Emacs's `read-key-delay`, and `emacs.escape_sequence_timeout`, nil by default,
  so the editing keymap holds a partial as Emacs's `read-key-sequence` does). It still produces crossterm
  `Event`s. crossterm keeps raw mode, output, Windows, and a run-time rollback switch (`RUSE_INPUT=crossterm`)
  that slice 4 (#2765) removes. The maintainer decided Q1-Q5 on 2026-12-22: every slice but the last in v0.2.17.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/config-schema.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/design-requirements.yaml
  - ../../invariants/reference-invariants.md
  - ../accepted/RFC-0005-terminal-capability.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0049-invariant-choke-points.md
  - ../../design/scheduler.md
  - ../../design/input-engine.md
  - ../../parity/terminal.md
  - ../../architecture/architecture.md
---

# RFC-0030: ruse owns the Unix tty input reader

- **Status:** accepted 2026-12-22 by the maintainer, Q1-Q5 decided (§ Decisions), after five independent review
  rounds (READY at round 5; see the "Changes since review round" sections).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-11-29 (draft, `35ee1924`, against `e306c1be`). **Revised:** 2026-12-22, against
  `84ed977f`, for #2525. The revision adds the premise, the measured options, the criteria, the side effects
  and the rollback that spike #1867 asked for, and replaces the decoder's construction (vendor, not rewrite).
- **Decision link:** D-071 (decided 2026-12-22). Amends how D-034's "never hand-roll escape-parsing" applies to terminal
  input.

<!-- Hard-to-reverse: it moves the tty input boundary from a dependency into ruse, and it amends a D-034
     rule. After it, every byte the terminal sends on Unix is decoded by code ruse maintains. -->
<!-- code-blocks: illustrative — the concrete types shown are NOT normative; the canonical home is code (internal types) or spec/contracts/ (cross-boundary), per D-038. -->

Evidence tags: **[probed]** run on this machine (macOS, 2026-12-22) and recorded in the Verification record;
**[read]** read in source at the cited line; **[upstream]** read on GitHub or crates.io on 2026-12-22;
**[draft-probe]** probed for the 2026-11-29 draft and not re-run.

## Summary

Two steps, one direction.

1. **Slice 0, v0.2.17, closes #2525.** At startup ruse opens the terminal's device again (`ttyname(0)`,
   `O_RDWR | O_NOCTTY | O_NONBLOCK`) and puts that open on fd 0 with `dup2`. crossterm keeps reading fd 0, but
   now its inner read returns `EAGAIN` instead of blocking, which its loop already handles, so it goes back to
   its `poll` and serves the wake or the resize. The shell's open of the terminal, shared with fd 1 and 2 and
   with the parent shell, is not touched, so nothing has to be restored on any exit path, SIGKILL included.
   This is libuv's `uv_tty_init` rule (`src/unix/tty.c:166-207`), which node's stdin uses. nvim does not do it
   on Unix: it reads fd 0 through `uv_pipe_open`, which sets `O_NONBLOCK` on the shared description, and restores
   blocking on stop and suspend (`tui.c:772`, `:1821`, `:1837`); after a SIGKILL the shell keeps a non-blocking
   fd (probed by the review). Slice 0 is better than nvim here.
2. **Slices 1-3, also v0.2.17 (the root-cause milestone), close #1118, #2627 and the rest.** On Unix ruse reads
   that fd itself, once per readiness, and decodes it with crossterm 0.29's own parser, vendored under its MIT
   licence and patched. The decoder holds no clock: when it holds a partial sequence, the session arms a timer,
   and on expiry the decoder resolves the partial as keys. The deadline is profile-scoped config, as #619 shapes
   every profile setting (Vim options for Vim and Native, `emacs.*` variables for Emacs):
   - **Vim and Native:** `input.ttimeoutlen` (50 ms) and `input.ttimeout` (on), nvim 0.13.0's `'ttimeoutlen'` and
     `'ttimeout'`, set with `:set ttm` and `:set [no]ttimeout`.
   - **Emacs:** while the editing keymap (`feed_emacs`, outside the minibuffer) reads a key sequence, a partial
     waits for its tail with no deadline, as Emacs 31.1's `read-key-sequence` (no Emacs variable bounds that wait;
     `emacs.escape_sequence_timeout`, ruse's own key, is nil by default). Every other reader, the `M-x` minibuffer,
     prompts and pickers included, resolves a lone `ESC` after `emacs.read_key_delay` (10 ms), Emacs's
     `read-key-delay`, the one Emacs variable that resolves an ESC ambiguity (`read-key`, `subr.el:3601`), and a
     longer partial (`ESC [`, `ESC O`, …) after at least 50 ms, so a split arrow key does not cancel a picker. Ruse takes a bare Esc there as
     a cancel, as `read-key`'s callers take it at once; Emacs's own minibuffer, `y-or-n-p` and `read-char-choice`
     would hold it: a deliberate deviation.

   It adds `CSI 27 ; m ; c ~`, the in-band resize report, modified F3 and hang-up. A self-pipe replaces the self-sent SIGWINCH as the loop's doorbell. The startup probe reads through
   the same decoder, so `caps/typeahead.rs` goes. Then ruse requests modifyOtherKeys where nvim does.

The decoder still produces `crossterm::event::Event`, so the 51 files that use crossterm's event types do not
change. crossterm keeps raw mode, output, `terminal::size`, all input on Windows, and the whole Unix input path
behind `RUSE_INPUT=crossterm`, a run-time rollback switch, never the default, that slice 4 (#2765) removes no earlier than one milestone after the reader ships.

## Motivation / Problem

### 1. Premise: why crossterm reads the tty today, and what changed

- **Why it was chosen.** D-034: "never hand-roll crypto/unicode/escape-parsing/SSH"; use vetted crates for
  solved problems. `DEP-CROSSTERM` (`spec/dependencies.yaml:35`): the TUI's terminal backend (raw mode, key
  events, render), `usage: wrapped`, alternatives `termion` and own termios+ANSI. It also covers the Windows
  console. Its stated exit strategy, a `TerminalBackend` trait, does not exist in code; `crossterm::event` types
  are used in 51 files of `apps/tui/src` **[read]** (grep, `84ed977f`).
- **What changed since the draft (2026-11-29).**
  - #2288 moved ruse to crossterm's `use-dev-tty` source (`apps/tui/Cargo.toml:62-65`, D-079 amended): a
    level-triggered `poll(2)`/`select(2)` loop (`crossterm-0.29.0/src/event/source/unix/tty.rs:102-202`)
    instead of the edge-triggered mio one, which lost tty readiness behind a SIGWINCH.
  - RFC-0049 made `apps/tui/src/terminal/events.rs` the one entry for terminal events (INV-WAKE, rung C;
    `clippy.toml` bans `crossterm::event::{poll, read}` elsewhere). The reader therefore has one call site to
    replace, not five.
  - The maintainer declined patching crossterm (upstream PR or `[patch]`) for #2288 "for now" (2026-12-12,
    `docs/design/scheduler.md` § Weighed and not chosen).
  - Upstream became active again **[upstream]**: about 25 commits merged in December 2026, most of them fixes, including the
    modifyOtherKeys decode (#1182, for crossterm #1180). None is released: the last release is 0.29.0
    (2025-04-05), and master carries breaking changes (`fix!:` #1101, #1036) for a future 0.30.
  - Spike #1867 (v0.2.18) fixed its decision criteria before measuring and listed the mitigations an owned
    reader needs. This revision does the spike's V2 (upstream) and V3 (other crates) and takes its criteria
    and mitigations. Its V1 byte table is partly done (tmux, **[draft-probe]**); V4 (who needs the keys) is
    answered by #1118 and the Vim/Emacs default maps (`C-i`/Tab, `C-m`/Enter, `C-[`/Esc are distinct in both
    editors' key models), not re-measured.

### 2. The defects crossterm's reader causes today

| # | Defect | Issue | Evidence |
| --- | --- | --- | --- |
| D1 | A lone partial (`ESC [`, `ESC O`) blocks the loop: no wake, no resize, no repaint, no LSP reply is served until a byte arrives that **completes an event** | #2525 (v0.2.17) | **[probed]** ruse: after `i` then `ESC [`, a resize painted 0 bytes in 2 s (3601 bytes with no partial); after one more byte `x`, still 0, since `ESC [ x` is no event and the loop reads again. Same for `ESC O`. **[read]** `tty.rs:147-165`: the inner `loop` calls `read` until an event or `read_count == 0`, and a blocking fd returns 0 only at EOF |
| D2 | The key after a lone partial is lost with it | #2627 (closes in v0.2.17) | **[probed]** `A`, `ESC [`, then `x`, `y`, `z` 200 ms apart: ruse gives `oneyz` (`ESC [ x` is an invalid CSI; `parse.rs` errors and `Parser::advance` clears the buffer, `tty.rs:262-266`). nvim 0.13.0 resolves the partial after 50 ms: `ESC O` then `xyz` gives `xyz` above `one` (Esc, then `O`) |
| D3 | No escape timeout: a split sequence is decided by where a `read` happened to end | TUX-002, architecture §6.1 | **[probed]** `ESC`, gap, `OAX` in Insert: nvim joins at 0 and 30 ms (Up), splits at 200 ms; ruse splits at 30 ms already. Emacs 31.1 joins `ESC`, gap, `[A` at 30, 300 and 1500 ms; ruse's Emacs profile splits at 0, 30 and 300 ms. **[read]** `parse.rs:35-42`: only the `more` flag of one read decides a lone ESC |
| D4 | modifyOtherKeys `CSI 27 ; m ; c ~` is dropped, so ruse never asks for it and xterm or tmux users cannot tell `C-i` from Tab, `C-m` from Enter, `C-[` from Esc | #1118 (closes in v0.2.17), #772, #1117 | **[read]** `parse.rs:641-654` (no `27` arm); `caps/sequences.rs:20-23`, `caps/mod.rs:37-40` (never requested). Fixed on crossterm master (#1182), unreleased **[upstream]** |
| D5 | The in-band resize report `CSI 48 ; rows ; cols ; ph ; pw t` (mode 2048, which ruse turns on when DECRQM confirms it, `caps/sequences.rs:38`) is dropped | — | **[read]** `parse.rs:206` sends a final `t` to `parse_csi_modifier_key_code`, which has no `t` arm (`:388`). nvim decodes it (`tui/input.c:721-741`) and ignores SIGWINCH while the mode is on (`tui.c:822-830`) |
| D6 | Modified F3, `CSI 1 ; m R`, is read as a cursor-position report and never returned | — | **[read]** `parse.rs:205`; `event::read` filters internal events |
| D7 | EOF spins: a tty whose other side is gone keeps `poll` readable and `read` returns 0, and `event::poll` returns "timed out" forever at 100 % CPU | — (upstream PR #1067, open since 2026-07) | **[probed]** master closed with SIGHUP ignored: 2.0 s of CPU in 2 s, `poll` kept returning `false`. ruse survives only because a hang-up usually also sends SIGHUP (`signals.rs:10-15`, the watchdog) |
| D8 | Three decoders read the same bytes: crossterm's, the probe's reply scanner (`caps/probe.rs`) and `caps/typeahead.rs` (303 lines, a hand copy of crossterm's legacy rules for keys typed during the probe) | #1013, #1745, #1789 | **[read]**. The probe also reads through `std::io::Stdin` (`terminal/capabilities.rs:150`), whose own buffer can hold bytes that crossterm never sees; not probed |
| D9 | The loop's doorbell is a self-sent SIGWINCH (`sched.rs:172`, `signals.rs:48`, `:125`), so a wake and a real resize are one signal, and the wake needs crossterm's source to exist first (`events::open`) | D-079 amendment #2220 ("the race a real resize has always had remains … ruse's own tty reader removes it") | **[read]** |

D1 is the rule #2525 names; D2 and D3 are its other half (the partial costs a key, not only time). D4 is #1118.
D5-D9 are found by reading and only D7 is probed.

### 3. The invariants this touches

- **INV-WAKE** (`docs/invariants/reference-invariants.md:537-558`): "The event loop never blocks while there is
  work it must take: a wake from background work and the readiness of user input are each either seen before
  the loop waits or end its wait, and neither hides the other." Its annotation says "Not held: crossterm reads
  the tty fd blocking, so a lone partial escape sequence (`ESC [`, `ESC O`) blocks its `read` until the next
  byte" (#2525). The probe above sharpens it: until a byte that completes an event. #2525's rule: nothing inside
  an input read may block once the bytes in hand are consumed.
- **INV-TERM-RESTORE** (new; pending #2527 PR, branch `fix/2525-terminal-lifecycle`, `ca569749`): "Every way
  the process ends hands the terminal back as it was found: raw mode off, the alternate screen left, the cursor
  shown, and every mode the editor pushed … popped. One owner arms and runs the restore; no other code enters or
  leaves those modes." Its guard arms one precomputed record, run once by an atomic swap on every exit path
  (drop, suspend, failed enter, panic hook, signal watchdog, crash-signal handler), and it is "not held" for
  SIGKILL. Consequence for this RFC: anything the reader changes about the terminal must either be in that
  record or be invisible outside the process. A file-status flag on the shell's open of the terminal is neither
  restorable on SIGKILL nor private, which rules out option (a1) below. The same branch adds
  the module `terminal::tty` (`fd()`: stdin when it is a terminal, else `/dev/tty`), the natural home of
  slice 0.

## Decision criteria (fixed before the options)

| Id | Criterion |
| --- | --- |
| C1 | INV-WAKE: no read blocks once the bytes in hand are consumed; a wake, a resize, a timer and a key are each served at the next wait. |
| C2 | A partial never costs a key or a stall. Under Vim and Native it resolves after `input.ttimeoutlen` (nvim: `'ttimeoutlen'` 50, `'ttimeout'` on); under Emacs it waits for the tail however late while the keymap reads a key sequence (Emacs 31.1's `read-key-sequence`), and resolves after `emacs.read_key_delay` (Emacs's `read-key-delay`) everywhere else, the minibuffer, prompts and pickers included (ruse's deliberate deviation from Emacs, which holds a lone ESC in `y-or-n-p`, `read-char-choice` and the minibuffer too: Esc cancels where ruse binds it; rounds 1-2). Each profile's setting lives in that profile's config (#619's shape; the maintainer's Q4). The deadline is a session timer that the scheduler's wait sees (`Session::poll_ms`), not a clock inside the reader. |
| C3 | INV-TERM-RESTORE and F-010 acceptance 3 ("no parent-shell corruption"): nothing the reader changes is visible to the parent shell or to another fd, on any exit, SIGKILL and suspend included. |
| C4 | Decodes what ruse asks for: kitty `CSI u` (as today), modifyOtherKeys `CSI 27` (#1118), bracketed paste (one `Paste`, no deadline inside), SGR mouse, focus, in-band resize (2048), modified F3; replies (DA1, DECRQM, kitty flags, later DCS/OSC) kept apart from keys. |
| C5 | A hang-up (EOF, EIO, ENXIO) ends the session through the normal exit path; no spin. |
| C6 | Windows keeps working; it has no CI (`.github/workflows/` has only ubuntu and macOS jobs), so it must not depend on new code. |
| C7 | No consumer churn: the event vocabulary stays crossterm's until #958 (owned key vocabulary) moves it in one place; the remote agent, `ruse ssh` and the headless harness are unaffected. |
| C8 | Rollback at run time, without a rebuild, until slice 4 (#2765; the maintainer's Q3; D-034: Cargo features only for platform splits; precedent `RUSE_SCHED=tick`, D-079 Q3). |
| C9 | D-034 cost: no heavy dependency, licence compatible with ruse's MIT, reviewable size. |
| C10 | Testable below a PTY: a pure, total, fuzzed decoder; a differential test against crossterm's reader on a recorded corpus with every difference declared. |
| C11 | v0.2.17 (feature freeze, "one owner per rule") gets a fix for #2525's loop block without waiting for a boundary decision. |
| C12 | Key-to-paint latency (`sched_latency`) no worse than crossterm's path; an idle loop stays at 0 % CPU. |

## Options

### (a) Keep crossterm and make the tty non-blocking

crossterm's `read_complete` already maps `WouldBlock` to "0 bytes, stop reading" (`tty.rs:88-99`), so with a
non-blocking fd its inner loop ends and it returns to its `poll`, whose timeout and SIGWINCH pipe then work.

- **(a1) `fcntl(0, F_SETFL, O_NONBLOCK)`.** **[probed]** with a 60-line spike on crossterm 0.29
  (`use-dev-tty`, macOS): after `ESC [`, the resize came out at once (the blocking control served it only when a
  later key completed an event); `x` was still lost; `y` decoded. But the flag lives on the open file
  description, which fd 0 shares with fd 1 and 2 and with the parent shell: the shell's next command saw
  `O_NONBLOCK` set after the spike exited normally, and `fcntl` on fd 0 set it on fd 1 too, so a large frame
  write could fail with `EAGAIN`. It would have to be undone on every exit path and on suspend, and cannot be
  on SIGKILL. **Fails C3.**
- **(a2) Reopen the device privately.** `open(ttyname(0), O_RDWR | O_NOCTTY | O_NONBLOCK)`, then `dup2` onto
  fd 0. **[probed]** same input behaviour as (a1); the parent shell saw a blocking fd; fd 1 stayed blocking;
  fd 0 was non-blocking. termios is per device, so raw mode set through fd 0 or fd 1 is the same. This is
  libuv's `uv_tty_init` rule (`src/unix/tty.c:166-207`: reopen only a slave, by `ttyname_r`, with `O_NOCTTY`; on
  failure fall back to blocking), as node's stdin uses it **[read]**. **nvim is (a1), not (a2):** on Unix its
  input stream is `uv_pipe_open` on fd 0 (`src/nvim/event/stream.c:66-71`; the `uv_tty_init` branch at `:55-65`
  is `#ifdef MSWIN`), which sets `O_NONBLOCK` on the shared description; nvim puts it back on stop and on suspend
  (`tui.c:772`, `:1821`, `:1837`, "normalize stream (#2598)") and reopens only its output fd (`tui.c:615`)
  **[read]**. The review probed nvim 0.13.0 under SIGKILL: the shell's description stayed non-blocking. So
  (a2) is stricter than nvim: it has nothing to restore. Cost: about 40 lines in
  `terminal/tty.rs`, plus making the probe's read (`terminal/capabilities.rs:150`) read the fd directly and treat
  `EAGAIN` as "nothing yet". Meets C1, C3, C6-C9, C11. **Does not meet** C2 (D2 and D3 stay: the partial is
  still held inside crossterm with no deadline, and the next key is still lost), C4 (D4-D6), C5 (D7 probed the
  same with the reopened fd).

### (b) Keep crossterm's parser, own the read

**Not possible as a dependency.** The parser is `pub(crate)` in 0.29 (`parse.rs:26`, module
`event::sys` is `pub(crate)`, `event.rs:126`) and still on master (`parse.rs:26` at `c3bf41d9`)
**[read]**/**[upstream]**. There is no byte-level API: a caller sees only `Event`s, after the drop. A shim that
feeds crossterm through a private PTY still has crossterm's blocking inner read on that PTY. The only way to
reuse the parser is to copy it, which is option (c2).

### (c) A ruse-owned Unix reader and decoder

- **(c1) Write the decoder against crossterm's rules** (the draft's B1): a new table-driven decoder,
  estimated 1.5-2k lines with tests. Rejected by the maintainer (Q2): it starts from a different decoding than
  ruse ships and has nothing to diff against but crossterm's rules as read.
- **(c2) Vendor crossterm 0.29.0's parser and patch it** (recommended; chosen, Q2). `parse.rs` is 864 non-test lines plus
  a 640-line test module, MIT, the same licence as ruse. Vendored at 0.29.0, the decoder starts byte-for-byte
  equal to what ruse decodes today, so the differential test starts with an empty difference list, and every
  change after that is one reviewed patch with its test. Upstream fixes are ported one by one, starting with
  #1182 (`CSI 27`, the same normalisation as the draft's rule N1: master `parse.rs:609-640` re-parses it as
  `CSI c ; m u`). Master is not vendored whole: #1036 (Ctrl with `\ ] ^ _`) and the other `fix!:` changes
  alter key shapes that ruse's engines map today (#603), so each is judged as a declared difference.
- Both (c1) and (c2) share the reader (R4), the timer (R3), the probe (R5) and the request (R6). They meet
  C1-C5 and C7-C12; C6 holds because Windows keeps crossterm. Cost: one boundary moves into ruse (Trade-offs).

### (d) Another maintained crate

| Crate | Licence, size, upkeep **[upstream]** | Input it gives **[read]** | Verdict |
| --- | --- | --- | --- |
| `termina` 0.4.0 (helix-editor) | MIT OR MPL-2.0; 97 KB, 8.5k lines; deps bitflags, parking_lot, rustix, signal-hook, windows-sys; 2026-08-31 | A public `Parser` (`parse(bytes, maybe_more)`, `pop`, `parse.rs:64-121`); reads once per readiness and returns `UnexpectedEof` at EOF (`event/source/unix.rs:109-121`), so no D1 and no D7. But no `CSI 27` (`parse.rs:631-642`), no deadline (`ESC [` stays `Ok(None)` whatever `maybe_more` says, `parse.rs:265-269`), and its own `Event` type | A good reader, a decoder with D2-D6 still open. Adopting it means its types in 51 files or an adapter, a second terminal crate next to crossterm (or replacing crossterm's output too), and patches it does not have. More change than (c2) for less |
| `termwiz` 0.23.3 (wezterm) | MIT; 400 KB crate, 106k lines; **34 required direct deps** (pest, fancy-regex, phf, sha2, terminfo, nix, …); last release 2025-03-20 | A public `InputParser` with `maybe_more` and an explicit flush (`input.rs:1452-1461`); decodes `CSI 27` (tests at `input.rs:1644`) | Fails C9 on weight alone |
| `vt-push-parser` 0.16.0 | Apache-2.0 OR MIT; 38 KB; deps: hex; 48k downloads; one maintainer; 2026-10-22 | A VT tokenizer (output grammar, like vte); `idle()` resolves `ESC`, `ESC <intermediate>` and SS3, not a CSI in progress (`lib.rs:643-674`); keys are still the caller's to build; `ESC P` opens a DCS | A tokenizer, not a key decoder; the same objection as vte (B2 below) |
| `vte` 0.15 (in tree, DEP-TERM-PARSER) | — | Output grammar: `ESC P/X/]/^/_` open strings that swallow the input after them (`vte-0.15.0/src/lib.rs:340-360`) | Rejected (draft B2, unchanged) |

### (e) Fix it upstream

**[upstream]**, crossterm-rs/crossterm on 2026-12-22:

| Defect | Upstream state |
| --- | --- |
| D1 | Issue #1223 (open, filed 2026-12-10 by another user, the same analysis as #2525); PR #1225 (open, one review): read once per readiness, both sources. Fixes D1, not D2 |
| D2, D3 | Issue #993 (open since 2025-05). PR #1201 (a timeout) was closed by its own author on 2026-12-06: "it can't be done cleanly without timing heuristics". Issue #1199 closed as its duplicate. No timeout is planned |
| D4 | Fixed on master by #1182 (2026-12-20); unreleased |
| D7 | PR #1067 (open since 2026-07, nine comments, no review) |
| D9-class | #1173 (open), PRs #1179, #1181, #1230 (open): the mio wake-first loss that #2288 found |
| Parser API | No issue or PR found that makes the parser public |

Even with every open PR merged, D2, D3 and D5 stay, the release date is not ruse's, and a git or `[patch]`
dependency was declined for #2288. Upstreaming remains worth doing for D1 and D7 (and costs ruse nothing), but
it cannot be the fix.

### Summary against the criteria

| | C1 wake | C2 partial | C3 restore | C4 decode | C5 hang-up | C6 Win | C7 no churn | C8 rollback | C9 cost | C10 test | C11 v0.2.17 | C12 latency |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| a1 fcntl | yes [probed] | no | **no** [probed] | no | no | yes | yes | yes | yes | n/a | yes | = |
| a2 reopen | yes [probed] | no | yes [probed] | no | no [probed] | yes | yes | yes | yes | n/a | **yes** | = |
| b parser API | — | — | — | — | — | — | — | — | — | — | — | — (impossible) |
| c1 rewrite | yes | yes | yes | yes | yes | yes | yes | yes (env) | ~2k lines | yes | no | to measure |
| **c2 vendor** | yes | yes | yes | yes | yes | yes | yes | yes (env) | ~0.9k vendored + patches | yes, diff starts empty | no | to measure |
| d termina | yes | no | yes | no | yes | yes | no | yes | +1 terminal crate | partly | no | ? |
| d termwiz | needs a2 | yes (flush) | needs a2 | yes | ? | yes | no | yes | **no** | yes | no | ? |
| e upstream | when released | no | — | partly | when merged | yes | yes | — | yes | — | no | = |

## Recommendation

**a2 first, then c2, both in v0.2.17** (the maintainer's Q1 and Q2). a2 is the smallest change that satisfies #2525's rule (C1) without breaking C3, it has a
precedent in libuv (nvim does the weaker a1 with a restore), and c2's reader needs exactly that fd anyway, so it is not throwaway work. c2 then
closes D2-D9 and #1118 with a decoder whose starting behaviour is the one ruse ships today. Send PR-sized
fixes upstream (D1's #1225 review, D7) in parallel; they change nothing for ruse but shrink the gap if ruse ever
returns to crossterm's reader.

## Fit with ruse's long-horizon commitments

- **Profiles.** Each profile's escape wait is set in that profile's own config, as #619 does for every
  profile setting (`files.*` Vim options for Vim and Native, `emacs.*` variables for Emacs;
  `docs/design/config-model.md`). Vim and Native: `input.ttimeout`/`input.ttimeoutlen`, the 50 ms deadline, as
  nvim. Emacs: Emacs 31.1 holds a lone ESC in its keymap readers (`read-key-sequence`, the minibuffer, `y-or-n-p`,
  `read-char-choice`), and no variable bounds that wait (R3); only `read-event` takes it at once, and `read-key`
  resolves it after `read-key-delay`, 0.01 s, an idle timer that returns the keys read so far
  (`lisp/subr.el:3601`, `:3637-3665`; the review probed it as "at once"). Under the Emacs profile the hold is
  scoped (R3): no deadline while the editing keymap reads a key sequence outside the minibuffer (`ESC` stays the
  meta prefix, `input/mod.rs:321`, and a split sequence joins however late, **[probed]**), unless the user sets
  `emacs.escape_sequence_timeout`; `emacs.read_key_delay` for the `M-x` minibuffer and every consumer that takes
  a bare Esc as cancel, as `read-key` does. That second half is a deliberate better-than-vanilla
  deviation: in ruse a bare Esc cancels where ruse binds it (the minibuffer's cancel is `feed_cmdline.rs:360`, which
  `C-g` also reaches, `:342`), and a prompt never sits on a lone Esc.
  Under Emacs the loop still never blocks (C1): only the key waits. The Emacs `echo-keystrokes` echo
  (`ESC-` after 1 s) is not implemented in ruse; when it is, the decoder's `pending()` tells the echo area that
  a prefix waits without giving up the byte.
- **Better than vanilla, cheaply.** (1) The deadline is a session timer, so a partial never delays a repaint, an
  LSP reply or a resize, under either profile; and the private open leaves the shell's fd alone even on SIGKILL,
  which nvim does not. (2) A
  reply in flight (DCS/OSC while a query is out) waits at least 1 s, as nvim 0.13.0 does (`tui/input.c:901-902`,
  "Like Vim 'osctimeoutlen'"), so a slow `ssh` link does not turn a reply's tail into keys. (3) A hang-up journals
  and exits even when no SIGHUP comes (D7).
- **Platforms.** macOS and Linux take the owned reader; `select(2)` on macOS as crossterm's `use-dev-tty` source
  does (termina's `event/source/unix.rs:175-176`: macOS `poll(2)` does not work on `/dev/tty` fds). FreeBSD and the other Unixes are
  compile-only, as today. **Windows keeps crossterm** (C6): its console delivers input records, not the VT grammar
  unless VT input mode is on, and ruse has no Windows CI. WSL2 is Linux. In containers and over `ssh`, split
  sequences are common, which is what the deadline is for.
- **Remote.** RFC-0006 puts the UI local and execution remote, so the reader is always the local client's. The
  remote agent (`ruse agent`) reads a framed pipe (`app/cli.rs:239`), never a tty; `ruse ssh`'s transport child
  gets no terminal (INV-CHILD: `child::Spec` stdio by class, never the editor's tty). Neither changes.
- **Headless and tests.** `headless.rs` feeds `KeyEvent`s directly and is unaffected. The pure decoder adds a
  byte-level test seam that needs no PTY (fuzz, proptest, differential).
- **Plugin API.** Plugins see commands and, later, #958's owned key vocabulary; never bytes. The decoder's output
  type is the one place that changes when #958 lands (C7).
- **DRs.** TUX-002 ("ambiguity timeout configurable per profile"; `status: partial`) is met by R3 with
  profile-scoped keys, re-checked against the maintainer's Q4: the Vim and Native profiles read
  `input.ttimeout`/`input.ttimeoutlen` (`:set`), the Emacs profile reads `emacs.read_key_delay` and
  `emacs.escape_sequence_timeout`; no key is read by both, and no global key picks a policy across profiles.
  TUX-001 (capabilities negotiated once, never switched mid-session) holds: the key encoding is still decided at
  the probe. SCHED-002 (input and redraw never blocked by background work) is what D1 breaks today. TUX-003 (escape
  wrapping by nesting depth) is unchanged; the deadline is what makes nested `ssh`/`tmux` input reliable.
  DET-002 (replayable inputs) is unchanged: the trace records commands, not bytes.
- **Invariants.** INV-WAKE becomes held for input (R3, R4), with its rung C choke point unchanged
  (`terminal::events`). INV-TERM-RESTORE gains one row: `CSI > 4 ; 0 m` in the guard's record (R6). INV-CHILD is
  untouched (the self-pipe replaces two self-signals).
- **Other RFCs that wait on this one.** D-079 (RFC-0038) re-evaluates "when ruse owns the Unix tty reader: waker,
  then a Unix `poll` reactor for the pumps"; D-084 (RFC-0043) folds the Linux inotify pump into the loop's poll
  then. This RFC delivers the waker change (R4) and leaves the reactor and the watcher fold to those RFCs.

## Guide-level explanation

- **v0.2.17 (slice 0).** A stray `ESC [` or `ESC O` (Alt-`[`, Alt-Shift-O, or a sequence cut by the network) no
  longer freezes the screen: resizes, language-server replies and terminal output keep painting. The partial
  itself still waits for the next key, as today.
- **v0.2.17 (slices 1-3), Vim and Native profiles.** A lone Esc waits up to 50 ms (`input.ttimeoutlen`, `:set ttm`) for
  more bytes, as in nvim; a partial then resolves as keys (Alt-`[`, or Esc then `O`) and the key after it is no
  longer lost. Under the kitty protocol Esc arrives as `CSI 27 u` and never waits. `:set ttimeoutlen=0` or
  `:set nottimeout` resolves a partial at once (nvim's meaning of `nottimeout`).
- **Emacs profile.** While editing (the keymap reads a key sequence, outside the minibuffer), `ESC` is the meta
  prefix and a split escape sequence is joined however late, as in Emacs; `emacs.escape_sequence_timeout` (ruse's
  own key, nil by default; milliseconds) bounds that wait for a user who wants one. In the `M-x` minibuffer, a
  prompt, a picker or the `--More--` pager, a lone Esc cancels after `emacs.read_key_delay` (10 ms, Emacs's
  `read-key-delay`). Emacs itself would hold it there; ruse deliberately lets Esc cancel where it binds it.
  `:set ttm` and `input.ttimeoutlen` do not apply under the Emacs profile.
- **xterm, and tmux with `extended-keys on`.** `C-i`, `C-m`, `C-[`, `C-S-a`, `M-x` and `C-Space` reach ruse as
  distinct keys, as under the kitty protocol; unmapped, `C-i` still acts as Tab, `C-m` as Enter, `C-[` as Esc.
- **Resize** also comes in-band on terminals that confirm mode 2048. **A hang-up** journals and exits even without
  SIGHUP.
- **If anything regresses (until slice 4, #2765):** `RUSE_INPUT=crossterm` restores crossterm's reader for the event loop
  (and with it the old behaviour: no deadline, no modifyOtherKeys); it is a rollback switch, not a mode, and slice 4
  removes it; `RUSE_TTY_REOPEN=0` turns off slice 0's private open; `RUSE_NO_KITTY=1` still forces the legacy encoding.

## Reference-level explanation

### R0. A private, non-blocking open of the terminal (slice 0)

**Merge order:** slice 0 lands after the #2527 PR, which adds `terminal::tty` and INV-TERM-RESTORE's guard record;
it extends that module and relies on that record being the only restore. `terminal::tty` gains `open_private()`,
called once by the guard before raw mode:

- Only when fd 0 is a terminal (`isatty`) whose `ttyname` resolves, and not under `RUSE_TTY_REOPEN=0` (a run-time
  off switch for slice 0, read once). As libuv, only a slave is reopened (`uv__tty_is_slave`); a pty master or a
  failed `open` (a `TIOCEXCL` terminal, a removed node) leaves fd 0 as it is, logs
  `log::degrade("terminal", "tty_reopen", reason)`, and ruse runs blocking as today.
- `open(path, O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC)`; then `fstat(new).st_rdev` must equal
  `fstat(0).st_rdev` (the name still names fd 0's device), else close it and fall back as above; then
  `dup2(new, 0)`, `close(new)`. The original description
  stays on fd 1 and 2 and in the parent; it is never modified. The reopened one dies with the process, so neither
  INV-TERM-RESTORE's record nor suspend has anything to undo.
- `cli.rs:168-180` already refuses to start unless stdin and stdout are terminals, so the editor never runs on
  `tty::fd()`'s `/dev/tty` branch; slice 0 leaves that branch as it is.
- The probe's `StdinSource` (`terminal/capabilities.rs:116-151`) reads `tty::fd()` with `libc::read` instead of
  `std::io::Stdin` (whose buffer bypasses `poll`), and returns `Ok(None)` on `EAGAIN`.
- `events::input_waiting`'s `FIONREAD` already uses `tty::fd()`.

### R1. Where the reader lives and what it returns

`terminal::input` in the `ruse` app, Unix only: `decode.rs` (pure), `reader.rs` (IO). `terminal::events` stays
the one entry (INV-WAKE rung C) and dispatches by `input_source()`, read once from `RUSE_INPUT` at startup:

```rust
pub(crate) enum InputSource { Ruse, Crossterm } // Ruse by default on Unix; Crossterm off Unix and under RUSE_INPUT=crossterm
pub(crate) fn next(timeout: Option<Duration>) -> io::Result<Option<Event>>;     // as today
pub(crate) fn pending() -> Pending;          // None | Escape | Utf8 | Paste | Reply: what the decoder holds
pub(crate) fn expire();                      // resolve a held partial (R3)
```

`Event` stays `crossterm::event::Event` (C7). The `clippy.toml` ban on `crossterm::event::{poll, read}` stays;
`events.rs` keeps its `#[expect]`s for the fallback path.

### R2. The decoder

`Decoder::feed(&mut self, bytes)`, `Decoder::pop(&mut self) -> Option<Event>`, `Decoder::pending(&self)`, and
`Decoder::expire(&mut self)`. No clock, no IO, total (never panics), bounded buffer.

**Construction.** `decode/vendored.rs` is crossterm 0.29.0's `src/event/sys/unix/parse.rs` with its test module,
under crossterm's MIT notice, kept as a `LICENSE` file beside the vendored module (the DEP-DUPFIND precedent,
`tools/dupfind/LICENSE`) and named in the file's header, adapted only to build `crossterm::event` types from
outside the crate (`InternalEvent` becomes a ruse enum). A pristine copy (only that adaptation) stays in the test
tree as the differential oracle (Tests). The decoder **assumes raw mode**: 0.29 asks crossterm's private
`is_raw_mode_enabled()` for `\n` (`parse.rs:99`, and in `CSI u` text `:552`) and reads it as Enter outside raw mode; the reader runs only
while the guard holds raw mode, so the vendored code always takes the raw branch (`\n` is Ctrl-J). The patches, each a
separate commit with its tests:

| Patch | Input | Result | Source of the rule |
| --- | --- | --- | --- |
| P1 | `CSI 27 ; m ; c ~` | the `KeyEvent` of `CSI c ; m u` (rule N1) | crossterm #1182 (master `parse.rs:609-640`); nvim termkey `driver-csi.c:143-150` |
| P2 | `CSI 48 ; rows ; cols ; ph ; pw t` | `Resize(cols, rows)` | nvim `tui/input.c:721-741` |
| P3 | `CSI 1 ; m R` with no cursor-position query outstanding | F3 with modifiers | crossterm reads every `CSI … R` as a report (`parse.rs:205`) |
| P4 | an error | drops the bytes of the bad sequence only, never a following byte that starts a new one (TUX-2, `pty_input.rs:168`) | D2 |
| P5 | `expire()` while `pending()` is `Escape` | a lone `ESC` → Esc; `ESC` + bytes → Alt + the first byte, the rest fed again as fresh input; a `CSI`/`SS3` prefix → Alt-`[` / Alt-`O` plus the rest | nvim's `termkey_getkey_force` (`tui/input.c:436-439`, timer `tinput_timer_cb` `:474-486`) |
| P7 | `ESC` followed by a key that is itself an escape (`ESC ESC`, `ESC ESC [ A`) | Depends on the reader (R3), told to the decoder with the deadline. **Any reader but the Emacs editing keymap** (Vim, Native, and every non-editing reader under Emacs): Alt plus that key, `ESC ESC` → Alt-Esc, `ESC ESC [ A` → Alt-Up, as nvim's termkey (`termkey.c:897-945`, at the pin); the Vim session splits an Alt key into Esc + key anyway (`app/session/keys.rs:36-42`). **The Emacs editing keymap** (with or without `emacs.escape_sequence_timeout`): the first `ESC` is released as a plain Esc, and an `ESC` that follows a released `ESC` is released plain as well, unless `[` or `O` follows it (erratum, #2673: this sentence first said the second `ESC` is fed again as fresh input, but fed again it merges with a following `:` into Alt-`:`, crossterm's own `ESC` + key rule, and `feed_emacs` would read Esc, Alt-`:` as the `M-:` this row rules out). So `feed_emacs`'s meta prefix (`feed_emacs.rs:24-30`) builds the keys: `ESC ESC :` → Esc, Esc, `:` (Emacs: `M-ESC :` through esc-map), `ESC ESC [ A` → Esc, Up (M-Up), and `ESC ESC ESC x` → Esc, Esc, Esc, `x` (Emacs 31.1 reads `[27 27 27]`, `keyboard-escape-quit`, then a plain `x`). While a query of its kind is out (P6, erratum #2680), an `ESC` then `P`, `]` or `_` waits one byte for a reply's first byte, after a released `ESC` too. Alt does not stack, so termkey's merge would turn `ESC ESC :` into one `M-:` there | 0.29 emits one Esc and drops the second byte (`parse.rs:77`) |
| P6 | replies (`CSI ? … u`, `CSI ? … c`, `CSI ? … $ y`, `CSI row ; col R` while a query is out; DCS/OSC/APC strings only while a query whose reply is that kind of string is out, erratum #2680) | routed to the probe sink (R5), dropped otherwise | `caps/probe.rs` |

N1 has one unverified shape, unchanged from the draft: whether a real xterm sends `C-S-a` as codepoint 97 or 65
(tmux sends 97, **[draft-probe]**). If 65, slice 1 folds a shifted letter to lowercase, which is the kitty path's shape.
Erratum (slice 3, #1118): N1 is nvim 0.13.0's reading, probed through its TUI for xterm's, tmux's and kitty's
bytes, and holds in both forms: termkey takes the codepoint as sent (`driver-csi.c:143-150`, `:186-220`) and
`extract_modifiers` (`keycodes.c:607-620`) folds Shift into an ASCII letter only. So only an ASCII letter is folded:
with Ctrl it is lowercase with Shift held when Shift was held or the letter was uppercase (`CSI 27 ; 5 ; 65 ~` is
`<C-S-A>` too); without Ctrl it is uppercase, with Shift, whenever Shift was held or it was uppercase (`S-a` is
`A`, `M-S-a` `<M-A>`). Any other key keeps its codepoint and its Shift, whichever source: kitty's unshifted base key
(`CSI 49 ; 4 u` is `<M-S-1>`, `CSI 228 ; 4 u` `<M-S-ä>`, crossterm's reading unchanged) and tmux's shifted one
(`CSI 27 ; 2 ; 33 ~` is `<S-!>`, which runs as `!`). tmux 3.8a sends `S-a` as `CSI 27 ; 2 ; 97 ~` and, in format
`csi-u`, `CSI 97 ; 2 u`, so the `CSI c ; m u` form is normalised alike (no alternate codepoint, no functional key),
and the differential's P1 class covers a `CSI … u` key of an ASCII letter with a modifier held. Shift on a
non-letter is ignored except by mappings, as nvim (`nnoremap !` does not fire on `<S-!>`, Normal runs it as `!`):
every reader that means "the bare key" asks `input::is_unmodified` (no modifier, or Shift alone on a char).
Erratum (slice 3, #1118, R6): the reader opens before the probe, not in `events::open` after it: `TermGuard::enter`
calls `events::open_reader` once `tty::open_private` has run, and the modifyOtherKeys request follows the reader
that is actually open (`events::ruse_reads`), so a reader that fails to open falls back to crossterm with no
request. `events::open` (`event_loop.rs`) then only opens crossterm's source when crossterm reads. The §2 row D9
(line 131), R4's prose (line 539) and R7's table (line 576), which name `events::open` as where the reader opens,
read as this.

Strings outside a query: `ESC P` is Alt-P at once, as crossterm reads it today. nvim's termkey always opens a
string on `ESC P`, `ESC ]`, `ESC _` and forces Alt plus the rest when it is not terminated in time
(`driver-csi.c:931-947` at 0.12.6, **[draft-probe]**). Gating strings on an outstanding query gives the same
keys without the wait and cannot swallow input when no query is out. **Author's decision** (technical, not a
question for the maintainer): gate on an outstanding query. Erratum (#2680): gate each kind on an outstanding
query whose reply is that kind (`Queries::{dcs, osc, apc}`), so the probe's `CSI`-only batch opens no string
window at all; every query ruse sends is listed with its window and a sample reply (`caps::probe::queries`),
and `p6_every_query_ruse_sends_draws_a_reply` fails for a query whose reply `opens_reply` refuses.

### R3. The escape deadline is a session timer

- After each read that leaves the decoder holding a partial (`pending()` is not `None`), the session records
  `partial_since: Instant`, **restarting it on every such read**, as nvim stops and restarts its timer on each read
  (`tui/input.c:897-904`): the deadline runs from the last byte, not from the partial's first byte.
  `Session::poll_ms` (`app/session/frame.rs:738-749`) gains one timer, `escape_wake_ms()`, the time left since then; the scheduler's `wait_hint` already takes the minimum of the timers. At the
  timers step of the pass (D-079: timers → ingest → paint → one key), a timer due calls `events::expire()`, and
  the resolved keys are read like any other.
- **How long.** The profile's deadline (the next bullet), raised to at least 1000 ms (nvim 0.13.0, `tui/input.c:902`, "Like Vim 'osctimeoutlen'") when the partial cannot
  be a user's key:
  - a reply in flight (`pending()` is `Reply`);
  - any partial while the key encoding is kitty (a lone Esc is `CSI 27 u` and Alt-`[` is `CSI 91 ; 3 u` there, so
    `ESC [ …` is always a sequence);
  - a partial longer than `ESC [` that is a prefix of a marker of a mode ruse turned on: `CSI 200 ~` (2004),
    `CSI <` (1006), and `CSI M` only when 1006 is off (ruse turns on SGR, `caps/sequences.rs:35`). Focus reports
    (`CSI I`/`CSI O`) are complete at three bytes, so they have no longer prefix. Without this a paste opener
    split after its `2` would resolve as Alt-`[` and the paste would run as typed keys.

  The residue is declared: under a legacy encoding, a paste opener cut after `ESC` or after `ESC [` resolves as
  keys after the deadline (as nvim, `tui/input.c:549-551`; crossterm only for the cut after `ESC`, #993). `Utf8` and `Paste` have no deadline (`a_utf8_char_split_across_reads_is_one_char`, `pty_input.rs:63-70`, pins that ruse waits for the rest of a character;
  a paste is one event).
- **The deadline, per profile, from that profile's config** (the maintainer's Q4; #619's shape: Vim options for
  Vim and Native, `emacs.*` variables for Emacs, one engine reading whichever the active profile owns):
  - **Vim and Native:** `input.ttimeoutlen` for every reader, 0 when `input.ttimeout` is off (nvim forces at once,
    `tui/input.c:901`). The `emacs.*` keys below are not read.
  - **Emacs, the editing keymap:** while the next key goes to the editing keymap's key-sequence reader,
    `feed_emacs` (`input/feed_emacs.rs:28`, ESC as meta), outside the minibuffer, the deadline is
    `emacs.escape_sequence_timeout`, which is nil (`-1`) by default: no timer, the partial waits for its tail as
    in Emacs's `read-key-sequence`. **No Emacs variable governs this wait** (Emacs 31.1, probed and read):
    `read-key-sequence` has no timeout for an `input-decode-map` prefix (a split `ESC`|`[A` joins at 1500 ms,
    D3); an apropos of every variable matching `esc`, `escape`, `decode-map`, `key-seq`, `timeout` or `delay`
    finds only `esc-map`, `input-decode-map` (keymaps), `read-key-delay` (`read-key` only, below),
    `xterm-query-timeout` and `xterm-query-redisplay-timeout` (`term/xterm.el`, the wait for a reply to a
    terminal query, not for a key) and `set-transient-map-timeout` (a transient map's idle exit). So
    `emacs.escape_sequence_timeout` is ruse's own key, named `emacs.*` because only the Emacs profile reads it,
    and its desc says it has no Emacs counterpart. Its shape is Emacs's for a wait that can be unbounded
    (`xterm-query-timeout`: "Can be nil to mean no timeout"), in integer milliseconds with `-1` as nil, since the
    schema has no float type (precedent: `emacs.backup_by_copying_when_privileged_mismatch`, `-1` is nil).
  - **Emacs, every other reader:** `emacs.read_key_delay`, default 10 ms. It mirrors Emacs's `read-key-delay`
    (`lisp/subr.el:3601`, 0.01 s, "Fast enough for 100Hz repeat rate"), the one Emacs variable that resolves an
    ESC ambiguity: `read-key` arms an idle timer of that length and, once a key is in, returns the keys read so
    far instead of waiting for the rest of an escape sequence (`subr.el:3637-3665`). Ruse's readers that take a
    bare Esc as a cancel read a key the way `read-key`'s callers do, so they wait as `read-key` waits. This is
    every consumer but the editing keymap, the `M-x` minibuffer included: `feed_emacs.rs:20-21` hands every key
    to `feed_cmdline` while it is open, whose bare-Esc arm (`feed_cmdline.rs:360`, also reached by `C-g`,
    `:342`) cancels it; holding Esc there would break `M-x` cancel. Ruse's deliberate deviation from Emacs,
    which holds a lone ESC in `y-or-n-p`, `read-char-choice` and the minibuffer too: Esc cancels where ruse binds
    it. `input.ttimeout`/`input.ttimeoutlen` are not read under the Emacs profile.
    **Declared floor (review round 4):** `emacs.read_key_delay` applies as is only to a lone `ESC`, so Esc-cancel
    stays fast. A partial of two or more bytes (`ESC [`, `ESC O`, any longer CSI or SS3 prefix) waits at least
    50 ms (nvim's `ttimeoutlen`, a fixed floor here, since `input.ttimeoutlen` is not read under Emacs). Emacs
    uses 0.01 s only inside `read-key`; its pickers and prompts hold a lone ESC, so without the floor an arrow
    `ESC [ B` split past 10 ms by ssh, Wi-Fi or a mobile link would read as Esc, cancel the picker, and then
    self-insert `[B` into the buffer. The 1 s floors above still apply on top.

  The session knows which reader takes the next key, because it routes the key; it tells the reader through
  `events::set_reader(Reader, Option<Duration>)` (the reader, for P7, and its deadline, `None` for nil) before
  each wait. When the deadline changes while a partial is held (a picker or prompt opens on a timer or an LSP
  reply while an Emacs-editing `ESC` waits), the timer is armed from the later of the change and the last byte,
  so the held partial resolves the new deadline after that, never at once and never unbounded.
  Every consumer that takes a bare Esc before or instead of the editing keymap (grep `KeyCode::Esc` in
  `apps/tui/src`, non-test hits at `84ed977f`; slice 2a re-greps), so gets a deadline under every profile:
  the `M-x` minibuffer (`input/feed_cmdline.rs:360` with `cl.mx`), `:terminal` mode (`pty.rs:86`, `:91` encode Esc
  for the child; as nvim's `:terminal`, which waits `ttimeoutlen` like every other mode), `ui/picker.rs:138`, `app/abandon.rs:307`, `ui/message.rs:242` (`--More--`), `ui/prompts.rs:96`,
  `app/lsp_coordinator/completion.rs:488`, `ui/recovery.rs:77`, `:93`, `:601`, `app/session/ex_line.rs:231`,
  `input/wildmode.rs:482`. The Vim-profile engine consumers (`input/vim.rs:227`, `:249`,
  `input/feed_normal/selection.rs:28`, `input/feed_insert.rs:702`, `input/unmatched.rs:70`,
  `input/feed_cmdline.rs:151` (the command-line window) and `:360` without `cl.mx`) read
  `input.ttimeoutlen`. Synthesised Escs (`app/session/nested.rs:190`, `app/session/keys.rs:49`, the `C-[`/`C-c` aliases in
  `feed_insert.rs`, `feed_cmdline.rs`, `feed_normal.rs:48`) never reach the reader. Without this scoping a picker or
  prompt under the Emacs profile would sit on a lone Esc until the next key.
- Under `RUSE_INPUT=crossterm` there is nothing to expire (the partial is inside crossterm); the keys are inert
  and `:checkhealth` says so.

Four schema keys, proposed (R8), two per profile: `input.ttimeoutlen` (int, default 50, min 0) and
`input.ttimeout` (bool, default true), Vim and Native profiles, with `:set ttimeoutlen`/`ttm` and
`:set [no]ttimeout` and nvim's meanings; `emacs.read_key_delay` (int ms, default 10, min 0) and
`emacs.escape_sequence_timeout` (int ms, default -1 = nil, min -1), Emacs profile. TUX-002's "configurable per
profile" is each profile's own keys, not a global policy key (the maintainer rejected `input.escape_hold`, Q4),
and not an Emacs default of `input.ttimeout` off: nvim's `nottimeout` means "resolve at once"
(`tui/input.c:901`), the opposite of Emacs's hold. The keys are new config in a feature-freeze milestone; they are
recorded as a freeze exception because they follow from the defect fix (a deadline must have a length, and
TUX-002 makes it the profile's), not from a feature request (Slices). **Declared deviation:** nvim's
`ttimeoutlen=-1` means "use `timeoutlen`"; ruse has no `timeoutlen` until #629, so `min: 0` and `-1` is refused
with the range error until then. These take `nvim.opt.ttimeout` and
`nvim.opt.ttimeoutlen` out of #629's lot; `timeout`/`timeoutlen` (mappings) stay there.

### R4. The reader

- It reads `tty::fd()` (R0's private non-blocking open) **once per readiness**, up to 4 KiB, and feeds the decoder.
  `EAGAIN` ends the read; `EINTR` retries. One `poll(2)` (macOS: `select(2)`) waits on the tty, the signal pipe
  and the wake pipe, with the session's timeout.
- **Hang-up.** `read` returns 0, or fails with `EIO` or `ENXIO`: the reader returns `ErrorKind::UnexpectedEof`,
  and the loop takes the path a pending SIGHUP takes (`recover::rescue_on_exit`, the guard's restore, exit status
  1, reason `input_eof` in the log). The watchdog in `signals.rs` stays for long-running commands.
- **Resize.** On Unix, crossterm's source is never created any more, and it was crossterm that registered SIGWINCH
  (`tty.rs:68-76`). `signals.rs` installs a SIGWINCH handler with `sigaction` (as it already does for SIGTERM,
  SIGHUP, SIGINT and the crash signals) that writes one byte to the signal pipe; the reader returns
  `Resize` from `crossterm::terminal::size()`. While mode 2048 is on, SIGWINCH is ignored and `CSI 48 … t` is the
  source, as in nvim.
- **Wakes.** `sched::Pump::wake` (`sched.rs:162-172`) and `signals::on_signal`/`on_crash` (`signals.rs:48`,
  `:125`) write to the wake pipe instead of raising SIGWINCH, so a wake is never a resize and needs no event source
  to exist first; `events::open` and its dummy poll (`event_loop.rs:28-31`) go. Under `RUSE_INPUT=crossterm` they
  keep the self-sent SIGWINCH.
- **Readiness.** `input_waiting` asks the decoder (`pop` queue non-empty) and `FIONREAD`; the `NOW` 50 µs poll and
  the `MAYBE_HELD` mark go with crossterm's private queue.

### R5. The probe reads through the decoder

`terminal::capabilities` sends the query batch and pulls events from the reader, with the reply sink armed, until
the DA1 fence or `PROBE_DEADLINE`. Keys and pastes typed meanwhile come out as ordinary events and are queued in
order. `caps/typeahead.rs` is deleted; `ProbeParser`'s reply classification moves into the sink, its ledger logic
stays in `caps/probe.rs`. Later queries (XTGETTCAP, DECRQSS, OSC 11, a cursor resync) use the same sink.

### R6. Requesting modifyOtherKeys

- **Ledger.** Once the probe is fenced with no kitty reply, `KeyEncoding` becomes `Xterm` (`Source::Probed`,
  `Confidence::Assumed`), unless `$TERM` is in the kitty family, `$VTE_VERSION` is below 5400 (nvim
  `tui.c:2585-2595`), `RUSE_NO_KITTY` is set (`caps/mod.rs:105`), or the reader is crossterm's. A fence that never
  arrives keeps `Legacy`.
- **`TERM=dumb` is a ruse-only exclusion.** nvim sends the request on `dumb` and `vt100` too **[draft-probe]**;
  ruse skips `dumb` (a dumb terminal prints the bytes), sends it on `vt100`.
- **Sequences.** `enter` pushes `CSI > 4 ; 2 m` where the kitty push goes; `exit` writes `CSI > 4 ; 0 m`, and the
  INV-TERM-RESTORE record carries it to every exit path (nvim `tui.c:318-350`).
- A terminal that ignores the request keeps sending legacy bytes, which still decode; no confirmation is needed
  (E1). tmux 3.8 does not answer XTQMODKEYS **[draft-probe]**.

### R7. Every site of the rule "read the terminal's input"

By grep of `apps/tui/src` at `84ed977f` (`crossterm::event::{poll,read}`, `io::stdin()`, `STDIN_FILENO`,
`/dev/tty`, `SIGWINCH`), plus the pending #2527 branch:

| Site | Today | After |
| --- | --- | --- |
| `terminal/events.rs` (`open` `:44`, `read` `:57`, `next` `:71`, `input_waiting` `:136`, `tty_has_input` `:156`) | crossterm | dispatch (R1); slice 0 unchanged |
| `terminal/tty.rs` (#2527) | picks fd 0 or `/dev/tty` | + `open_private` (R0) |
| `terminal/capabilities.rs:116-151` (`StdinSource`) | `poll` + `std::io::Stdin::read` | slice 0: `libc::read` on `tty::fd()`, `EAGAIN` = nothing; slice 2b: the reader (R5) |
| `terminal/guard.rs:103`, `:173` (`caps::typeahead::decode`) | replays probe typeahead | slice 2b: removed |
| `caps/typeahead.rs`, `caps/probe.rs` | second and third decoders | slice 2b: deleted / sink only |
| `app/session/event_loop.rs:28-31` (`events::open`), `:837` (`events::next`), `:863-870` (debug collide hook) | crossterm | dispatch; `open` goes; the collide hook writes the wake pipe |
| `breakcheck.rs:47`, `:90`; `ui/recovery.rs:463` | through `events` | unchanged |
| `sched.rs:162-172`; `signals.rs:48`, `:125` | self-sent SIGWINCH | wake pipe (crossterm fallback: unchanged) |
| `app/cli.rs:175` (stdin must be a tty), `:239` (`ruse agent` stdio) | — | unchanged |
| `child/signals.rs`, `shell.rs`, `pty.rs:620` | children's SIGWINCH and `/dev/tty` | unchanged (not the editor's input) |

### R8. Spec and doc changes (made by the slices that ship them, AGENTS.md; written here as proposed)

- **`spec/config-schema.yaml`** (slice 2a):
  ```yaml
  input.ttimeoutlen:  { type: int,  default: 50,   min: 0, scope: user, merge: replace, security_locked: false, derives_from: [F-010, F-003, F-013], desc: "Vim ttimeoutlen/ttm, Vim and Native profiles (the Emacs profile uses emacs.read_key_delay and emacs.escape_sequence_timeout): milliseconds a partial terminal key sequence waits after its last byte before it is read as keys. 50 as nvim; nvim's -1 (use 'timeoutlen') is not supported until #629. Unix; at least 1000 ms for a reply in flight, any partial under the kitty encoding, and a prefix of a paste or mouse marker (RFC-0030 R3). Runtime-set via :set ttm." }
  input.ttimeout:     { type: bool, default: true,         scope: user, merge: replace, security_locked: false, derives_from: [F-010, F-003, F-013], desc: "Vim ttimeout, Vim and Native profiles (the Emacs profile uses emacs.*): whether a partial terminal key sequence waits input.ttimeoutlen; off resolves it at once (nvim's meaning). ON as nvim. Unix. Runtime-set via :set ttimeout." }
  emacs.read_key_delay: { type: int, default: 10, min: 0, max: 10000, scope: user, merge: replace, security_locked: false, derives_from: [F-010, F-012], desc: "Emacs read-key-delay, Emacs profile only: milliseconds a lone ESC waits after it before it is read as Esc, in every reader but the editing keymap (the M-x minibuffer, prompts, pickers, --More--, :terminal), which take a bare Esc as a cancel as read-key's callers do. 10 as Emacs (0.01 s; milliseconds because the schema has no float). A partial of two or more bytes (ESC [, ESC O, a longer CSI or SS3 prefix) waits at least 50 ms there, so a split arrow key never cancels a picker. Unix; at least 1000 ms for a reply in flight, any partial under the kitty encoding, and a prefix of a paste or mouse marker (RFC-0030 R3)." }
  emacs.escape_sequence_timeout: { type: int, default: -1, min: -1, max: 10000, scope: user, merge: replace, security_locked: false, derives_from: [F-010, F-012], desc: "No Emacs counterpart (ruse's own key; Emacs's read-key-sequence has no such wait), Emacs profile only: milliseconds a partial terminal key sequence waits after its last byte while the editing keymap reads a key sequence outside the minibuffer; -1 is nil, the default: no timeout, the partial waits for its tail as in Emacs (ESC stays the meta prefix). Unix (RFC-0030 R3)." }
  ```
- **`spec/PRD.yaml` F-010** (slice 2a): acceptance `F-010.AC5`: "A partial escape sequence never blocks the event
  loop; it resolves as keys after the active profile's deadline from its last byte: `input.ttimeoutlen` under the
  Vim and Native profiles; under the Emacs profile, in every reader but the editing keymap,
  `emacs.read_key_delay` for a lone ESC and at least 50 ms for a partial of two or more bytes, and `emacs.escape_sequence_timeout` (nil by default: it waits for its tail) while the editing keymap reads a key
  sequence outside the minibuffer; at least 1 s for a reply in flight, under the kitty encoding, and for a prefix
  of a paste or mouse marker; and the key after it is never lost." `trace.parity` gains `nvim.opt.ttimeout`,
  `nvim.opt.ttimeoutlen`; F-012's Emacs-variable list (if it keeps one) gains `read-key-delay`.
  Slice 3: F-010's modifyOtherKeys note (`nvim.keyenc.xterm` is already traced) loses its "not requested" caveat.
  Slice 0: no PRD change (a fix of existing behaviour, INV-WAKE).
- **`spec/capabilities.yaml`:** no change. No capability covers terminal input (CAP-TERMINAL is the `:terminal`
  PTY); the PRD component `C-TERMINAL` ("Terminal platform (input+capability)") is the owner.
- **`spec/design-requirements.yaml`** (slice 2a): TUX-002 evidence gains `terminal/input/decode.rs`, the R3
  timer and the per-profile keys (`input.ttimeout`/`input.ttimeoutlen` for Vim and Native, `emacs.read_key_delay`
  and `emacs.escape_sequence_timeout` for Emacs); status `done` once the CTRL-\ CTRL-N half and the timeout both
  hold.
- **`spec/dependencies.yaml`** (slice 1), proposed:
  - `DEP-CROSSTERM.purpose` gains: "On Unix the event reader is ruse's (`terminal::input`, D-071); crossterm keeps raw
    mode, output, size, Windows input and the `RUSE_INPUT=crossterm` fallback. ruse's decoder builds crossterm
    `Event` values, so a crossterm upgrade that changes `Event`/`KeyEvent` is a decoder change too."
  - A new `DEP-TERM-INPUT-PARSER`: `{ purpose: "terminal input decoder: crossterm 0.29.0's src/event/sys/unix/parse.rs, vendored (MIT) into the terminal::input::decode module and patched (D-071, RFC-0030 R2); upstream fixes ported one by one; MIT notice in a LICENSE file beside the module (as tools/dupfind/LICENSE); crossterm advisories and fixes watched by hand at each crossterm release", usage: own, tier: 3, criticality: high, public_api_exposure: none, allowed_layers: [], alternatives: [crossterm's reader (RUSE_INPUT=crossterm), termina's Parser, termwiz's InputParser], exit_strategy: "the decoder is private to terminal::input; RUSE_INPUT=crossterm switches back at run time", review: {security: required, compatibility: differential} }`.
  - `DEP-TERM-PARSER.purpose` notes that it covers the output grammar only.
- **`docs/invariants/reference-invariants.md`**: slice 0 rewrites INV-WAKE's "Not held" clause to "a partial holds
  its key, not the loop (#2525)"; slice 2a removes it and cites the PTY tests; slice 3 adds `CSI > 4 ; 0 m` to
  INV-TERM-RESTORE's record.
- **`docs/design/scheduler.md`** § What is not guaranteed (#2525): updated by slice 0; the SIGWINCH waker text by
  slice 2a. **`docs/parity/terminal.md`**: TERM-KBD and the `nvim.keyenc.xterm` gap paragraph, slice 3.

## Slices

| Slice | Milestone | Issue | Content | Depends on |
| --- | --- | --- | --- | --- |
| **0** | **v0.2.17** | #2525 (closes) | R0: private non-blocking tty open (libuv's `uv_tty_init` rule), `RUSE_TTY_REOPEN=0` off switch; probe reads the fd directly; INV-WAKE and scheduler.md text. Behaviour: the loop never blocks on a partial; the partial still holds its key | merges after the #2527 PR (`terminal::tty`, INV-TERM-RESTORE's record); not D-071 |
| 1 | v0.2.17 | #2667 | R2: vendored decoder (and its pristine copy) + P1-P7, pure, no wiring; ported crossterm tests; the `typeahead.rs` tests; `tty_decode` fuzz target; split-invariance and never-panic proptests; the differential harness and corpus; `DEP-TERM-INPUT-PARSER` | D-071 accepted |
| 2a | v0.2.17 | #2627 (closes; D2), new for D3, D5-D7, D9; TUX-002 | R1, R3, R4: the reader, default-on, with `RUSE_INPUT=crossterm` as the rollback switch, the session timer, the four profile-scoped keys (`input.ttimeoutlen`/`input.ttimeout`, `emacs.read_key_delay`/`emacs.escape_sequence_timeout`; a feature-freeze exception), hang-up, the signal and wake pipes, in-band resize, F3 | 1 |
| 2b | per issue | #2680 (#1745-class) | R5: the probe through the decoder; `typeahead.rs` deleted | 2a |
| 3 | per issue | #1118 (closes; moved from v0.2.18) | R6: request modifyOtherKeys; real-tmux test; `tmux` in the Linux test job | 2a |
| 4 | per issue: no earlier than one after 2a ships | #2765 | remove `RUSE_INPUT=crossterm` and crossterm's Unix event path (the maintainer's Q3: a rollback switch only); if a reader regression is open then, this slice decides whether the switch stays one more milestone | 2a shipped in v0.2.17 |

**Milestone (the maintainer's Q1): slices 0-3 in v0.2.17, slice 4 (#2765) no earlier than one milestone after the reader ships.** v0.2.17 is the root-cause
milestone ("one owner per rule"), and every slice up to 3 is the root fix of one rule, not an interim: slice 0 makes
no read block (#2525), slices 1-2a make a partial never cost a key or wait unbounded (#2627, TUX-002), 2b leaves one
decoder for the terminal's bytes (D8), and 3 lets ruse ask for the keys it can now decode (#1118, moved from v0.2.18).
So #2525, #2627 and #1118 close in v0.2.17; #1867 closes with this RFC's acceptance (its V2 and V3 are done here).
**Merge order:** slice 0 lands after the #2527 PR and before D-071 is accepted if it is ready first (it changes no
dependency boundary); slices 1-3 need D-071 accepted and land in order 1, 2a, then 2b and 3. **Feature-freeze
exception:** v0.2.17 is under the feature freeze (no `feat` work until it ships). Slice 2a's four config keys and
slice 3's modifyOtherKeys request are user-visible, but each follows from the defect fix (a deadline must have a
length and TUX-002 makes it the profile's; #1118 is a key ruse drops today), so they are recorded as a freeze
exception, decided by the maintainer on 2026-12-22. Slices 2a and 3 are `feat` PRs (the four keys; the
modifyOtherKeys request, #1118 is a `feat` issue) admitted to v0.2.17 by that recorded exception, with the spec
entries of R8 in the same PRs; they are not relabelled `fix`. Slices 0, 1 and 2b are `fix`/`refactor`.
Slice 4 (#2765) lands no earlier than one milestone after the reader ships default-on.

**Acceptance actions** (the coordinator's, when this RFC is accepted; also listed in D-071):
1. Add one line to the v0.2.17 milestone description recording the feature-freeze exception: "Freeze exception
   (RFC-0030/D-071, maintainer 2026-12-22): slices 2a (escape-deadline keys) and 3 (modifyOtherKeys, #1118) are
   `feat` PRs admitted to this milestone."
2. Move #1118 and #2627 to v0.2.17.
3. Close #1867 (its V2 and V3 are done here; the decision is D-071).
4. Edit the v0.2.18 milestone description, which still says the tty-reader decision is made there.
5. Move this RFC to `accepted/`, mark D-071 decided and apply the D-034 amendment (Proposed records); done in the
   acceptance PR. Actions 1-4 are the coordinator's, on GitHub.

### Tests

- **Slice 0.** PTY: after `i` and `ESC [`, a TIOCSWINSZ resize repaints within 1 s (fails on `84ed977f`: 0 bytes in
  2 s); the same for `ESC O`. PTY: ruse under `sh -c 'ruse …; check-fd-flags'` killed with SIGKILL leaves the
  shell's fd 0 blocking. Mutant: drop `O_NONBLOCK` from the reopen and the first test fails; `fcntl` on fd 0 instead
  of the reopen and the second fails. A unit test of the `st_rdev` check and of `RUSE_TTY_REOPEN=0`. Linux by
  `workflow_dispatch` before the PR (macOS probed here). (Needs a cargo build; not run for this RFC.)
- **Slice 1.** Every crossterm 0.29 parser test, vendored. `typeahead.rs`'s tests, ported. A table test per patch.
  **The proptests are the PR gate:** feeding any split of a byte string and then `expire()` gives the events of
  feeding it whole and then `expire()`; never panics; the buffer stays bounded. `fuzz/fuzz_targets/tty_decode.rs`
  (the `keys_decode.rs` pattern) is added in-tree, but it runs only in the weekly fuzz workflow, and adding it to
  `.github/workflows/fuzz.yml`'s matrix is a merge-gate path (#1922): that one-line edit goes to the maintainer.
  **Differential, in process:** the pristine vendored copy (R2: crossterm 0.29.0 with only the type adaptation) is
  the oracle. A corpus of recorded bytes (the tmux table, the V1 terminals as they are recorded, every
  `pty_input.rs` input, kitty, mouse, paste, focus, the DA1/DECRQM replies) runs through pristine and patched, each
  fed whole and at every split point; every difference must fall in a declared input class: `CSI 27 ; … ~` (P1),
  `CSI 48 ; … t` (P2), `CSI 1 ; m R` with no query out (P3), a byte after an invalid sequence (P4), a partial
  followed by `expire()` (P5), replies while a query is out (P6), `ESC` followed by an escaped key (P7; the patched decoder runs under both
  reader kinds, any other reader merging to Alt and the Emacs editing keymap releasing a plain Esc first). Any other difference fails.
  **Smoke, PTY:** a few corpus entries, each written whole to a PTY in its own child process (crossterm's event
  source is a process singleton), read with crossterm's public `event::read`, equal pristine's output for the
  entries whose events crossterm returns (it filters internal events), which shows that pristine is crossterm.
- **Slice 2a.** PTY, Vim profile: `ESC`, 30 ms, `OA` gives Up; 200 ms gives Esc and `O`; `A`, `ESC [`, `x` keeps the
  `x` (D2, #2627); `ESC [ 2`, 200 ms, `00~text` then `CSI 201 ~` is one paste (the marker wait); under kitty a
  split `ESC [` waits 1 s. Emacs profile, editing: `ESC ESC :` gives Esc, Esc, `:` (`M-ESC :`, not `M-:`), and
  `ESC ESC ESC x` gives Esc, Esc, Esc, then `x` (erratum, #2673: this first said `M-ESC`, then `M-x`; Emacs 31.1
  reads `[27 27 27]`, `keyboard-escape-quit`, then a plain `x`); Vim profile: `ESC ESC [ A` is Alt-Up, split by the session
  into Esc + Up. A picker opened on a timer while an Emacs-editing `ESC` is held resolves it `emacs.read_key_delay` after the
  picker opens. Emacs profile: `ESC`, 300 ms, `[A` gives Up while editing; with `emacs.escape_sequence_timeout` 100,
  `ESC`, 300 ms, `[A` gives `M-[` then `A`; a lone Esc in a picker and at `--More--` cancels after
  `emacs.read_key_delay`; in a picker, `ESC [`, 30 ms, `B` moves the selection (the 50 ms floor for a partial of
  two or more bytes), not a cancel plus `[B`; `input.ttimeoutlen` set to 0 changes nothing under Emacs, and `emacs.read_key_delay`
  changes nothing under Vim (the keys are profile-scoped). Vim: `ttimeoutlen=0` resolves at once. Hang-up without SIGHUP
  (the draft's setup: the PTY slave on fd 0-2 but not the controlling tty; macOS gives EOF **[draft-probe]**): exit
  status 1, reason `input_eof`, not a signal death. In-band resize where the test terminal confirms 2048. The whole
  PTY suite (suspend, resize, probe, CTRL-C, paste, INV-WAKE collide tests `pty_sched.rs:567`, `:615`) passes on
  both readers: CI runs it twice, once with `RUSE_INPUT=crossterm`. **Latency:** `sched_latency` gains
  `<n>_yes_crossterm` cases (as `_tick`), and the reader must not raise p50 or p99 key-to-paint; an idle loop's CPU
  stays 0 (one blocked `select`/`poll`).
- **Slice 3.** Flip `modify_other_keys_is_never_requested` (`pty_input.rs:141`) to "requested where nvim requests
  it", and `an_undecodable_modify_other_keys_key_drops_only_itself` (`:168`) to "decodes as `C-u`/`C-w`". A real-tmux
  test (`extended-keys on`, both formats, `send-keys C-i Tab C-m M-x C-S-a`), skipped with a logged reason when tmux
  is absent.

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| ruse maintains an input decoder that crossterm maintained (permanent upkeep) | Vendored, not rewritten: it starts equal to today's decoding and changes by reviewed patches; upstream fixes are ported (a re-check per crossterm release, in the D-071 re-evaluate list) |
| A decoder bug drops or misreads keys for everyone on Unix | `RUSE_INPUT=crossterm` at run time; the differential corpus with a declared difference list; fuzz and proptests; the full PTY suite on both readers in CI |
| Esc under the Vim profile gains up to 50 ms on legacy and xterm terminals | nvim's default; `:set ttm=0` or `nottimeout`; none under kitty (`CSI 27 u`) |
| Under the Emacs profile a prompt, picker or the `M-x` minibuffer resolves a lone `ESC` after 10 ms (Emacs's `read-key-delay`); an arrow key split by a slow link would read as Esc (cancel) and `[A` | Only a lone `ESC` takes 10 ms: a partial of two or more bytes waits at least 50 ms (R3, round 4); `emacs.read_key_delay` raises the lone-ESC wait; the 1 s floor covers kitty, markers and replies; the editing keymap is unaffected (nil). Residue: a split right after the lone `ESC` byte, past 10 ms, still cancels |
| Four config keys land under the v0.2.17 feature freeze | Recorded as a freeze exception (Slices): each follows from the defect fix and TUX-002; no other feature is added |
| Unix and Windows take different input paths | Windows is crossterm's whole path, as today; documented in `:checkhealth` and `docs/parity/terminal.md`; no Windows CI exists to regress |
| Coupling to crossterm's `Event` shape | Recorded in DEP-CROSSTERM; a crossterm upgrade runs the differential test; #958 later moves the vocabulary |
| The reopen (slice 0) fails on an exclusive or unusual tty | libuv's fallback: keep fd 0 blocking, log `tty_reopen` once; behaviour is today's |
| fd 0 is no longer the shell's description | Nothing reads it but the editor: children get null stdio (INV-CHILD); `:suspend` hands the device back and the shell's description was never changed |
| Interaction with recently fixed paths (#2288 level-triggered wake, #2220 wake rule, #2527 restore) | The collide tests and the lifecycle tests run on both readers; the wake pipe removes the resize/wake ambiguity those fixes worked around |
| Existing PTY tests encode "a split joins whatever the gap": `a_csi_key_split_across_reads_decodes_as_one_key` (`pty_input.rs:51`) writes `ESC [` and `B` as two chunks, paced by the harness (`wait_input_taken`, plus `LINUX_SPLIT_GAP` 40 ms on Linux, `tests/support/mod.rs:304`), which can straddle a 50 ms deadline; the debug input log (`RUSE_DEBUG_INPUT_LOG`, `events.rs`) assumes a lone ESC is read the moment its read ends, which under Emacs, while editing, it never is | Slice 2a: those tests set `ttimeoutlen` high (they test joining, not timing), new timed tests cover the deadline, and the input log notes a held partial (a distinct byte) so `wait_esc_read` (`tests/support/mod.rs:478-493`) knows the editor took the ESC; run under both readers |

## Rollback

- **Slice 0:** `RUSE_TTY_REOPEN=0` at run time keeps fd 0 as the shell's description (blocking, today's
  behaviour); a revert of the commit is also accepted. Nothing persists, no format changes.
- **Slices 1-3:** `RUSE_INPUT=crossterm` for a session, at run time (C8); a rollback switch only, never a
  default or a supported mode (the maintainer's Q3). It brings back crossterm's reader for the
  event loop and the SIGWINCH doorbell, and stops the modifyOtherKeys request. The startup probe is not switched:
  from slice 2b it always reads through ruse's decoder (it runs before the event loop, on the fd directly), and the
  keys typed during it are queued as events for whichever reader the loop then uses; `typeahead.rs` is not
  restored. It is an env var, not a config key or Cargo feature (D-034; the D-079 precedent), and slice 4
  (#2765) removes it no earlier than one milestone after the reader ships (kept one more milestone only if a reader regression is open then). A full revert of slices 2a-3 restores `84ed977f`'s behaviour
  (2b's revert brings `typeahead.rs` back); the vendored decoder can stay unused.

## Reference Invariants

- **INV-WAKE**: held for input after slice 0 (the loop) and slice 2a (the key); the choke point stays
  `terminal::events`.
- **INV-TERM-RESTORE**: the reader changes no terminal state outside the guard's record; slice 3 adds `CSI > 4 ; 0 m`
  to it. Slice 0's reopen is private to the process.
- **INV-CAP-DEGRADE**: the keyboard ladder stays kitty → modifyOtherKeys → legacy plus timeout (RFC-0005 §5).
- **Input → semantic Command** (AGENTS.md): the reader emits events only; it never touches the document.
- **INV-CHILD**: the self-pipe replaces two self-signals; no child is signalled.

## Failure modes & Recovery

- **A decoder bug.** `RUSE_INPUT=crossterm`; `RUSE_NO_KITTY=1` forces legacy; an undecodable sequence drops only
  itself (P4).
- **A terminal mis-implements modifyOtherKeys.** Add it to R6's exclusions; the env overrides cover the rest.
- **A crash or signal while modifyOtherKeys is on.** INV-TERM-RESTORE's record resets it.
- **A hang-up.** The normal exit path (R4); the watchdog still covers a stuck command.
- **The reopen fails.** Today's blocking behaviour, logged (R0).

## Security impact

A paste stays one `Paste` event and never runs as keys (TERM-PASTE-2, SEC-5). Replies are taken only while a
query is outstanding, so typed text is never mistaken for a reply outside a query window (erratum, #2680: inside
an OSC query's window, a user's `Alt-]`, a digit, text and `C-g` (BEL) is read as an OSC reply, declared in
`Queries`; ruse sends no OSC query yet, and nvim's termkey reads it as an OSC at any time). The decoder is total and its buffer bounded;
fuzzed. The reopen uses `O_NOCTTY`, so it can never acquire a controlling terminal, and `O_CLOEXEC`.

## Performance impact

One `poll`/`select` and at most one `read` per wake-up, the same as crossterm's `use-dev-tty` source, minus its
`filedescriptor` wrapper and `signal-hook` pipe, and minus the 50 µs `NOW` polls of `input_waiting`. The decoder
is crossterm's (linear per sequence). Measured by `sched_latency` (Tests).

## Compatibility & Migration

No persisted format or protocol changes. Behaviour changes: the Vim-profile Esc wait (≤ 50 ms, configurable); the Emacs-profile Esc wait outside the
editing keymap (10 ms, configurable), and none inside it (today a split sequence there splits, D3);
distinct Ctrl and Alt keys under xterm and tmux; the in-band resize; modified F3; exit on hang-up without SIGHUP.

## Observability

`:checkhealth` (`health.rs`) gains `term: input-reader` (ruse or crossterm, and why) and `term: key-encoding`
(kitty, xterm or legacy, with its source). A dropped unknown sequence is logged once per final byte
(`log::degrade("terminal", "unknown_csi", …)`); a resolved partial at `debug` level. The slice 0 reopen logs its
failure once.

## Alternatives

Measured above: (a1), (a2), (b), (c1), (c2), (d) termina / termwiz / vt-push-parser / vte, (e). Other decisions:

- **Event vocabulary.** C1 (recommended): crossterm's `Event`, no consumer changes. C2: ruse's own `InputEvent` now;
  that is #958's move, with its own cost.
- **Escape deadline.** D1 (chosen): one deadline as a session timer, its length from the active profile's own
  keys (R3; the maintainer's Q4). D1' (rejected, Q4): the same timer with a global policy key,
  `input.escape_hold` (`profile|deadline|keymap`), over `input.ttimeoutlen` for every profile. D2: 50 ms for
  every reader under every profile (diverges from Emacs's key-sequence reader, probed). D2': no deadline under Emacs
  at all (freezes ruse's prompts and pickers on a lone Esc; review round 1). D3: none (today; diverges from both).
- **When to request modifyOtherKeys.** E1 (chosen, Q5): nvim's rule, a blind request (R6). E2: only after XTQMODKEYS confirms (tmux
  3.8 does not answer). E3: by `$TERM` (architecture §6.1 says not to).

## Rejected approaches

- **(a1) `O_NONBLOCK` on the shell's description**: leaks to the parent shell and to stdout (probed); unrestorable on
  SIGKILL (C3).
- **(b) A byte-level wrapper around crossterm's reader**: the parser and the bytes are private.
- **termwiz**: 34 required dependencies for one parser (C9).
- **vte or vt-push-parser as the tokenizer**: output grammar; `ESC P/X/]/^/_` would swallow typed input.
- **Two readers on one fd** (crossterm for keys, ruse for replies): they would race for the bytes.
- **Waiting for upstream**: the timeout was abandoned upstream by its author; the rest has no release date.
- **(c1) A fresh decoder** (the maintainer's Q2): it starts from a decoding ruse does not ship and has no pristine
  copy to diff against; c2 starts byte-for-byte equal and changes by declared patches.
- **An opt-in reader first** (Q3): a reader nobody runs proves nothing; default-on with a rollback switch.
- **A global `input.escape_hold` key** (Q4): it made a Vim option (`ttimeoutlen`) govern the Emacs profile and put
  one profile's policy in a key both read; profile settings belong in the profile's config (#619).
- **E2, modifyOtherKeys only after XTQMODKEYS** (Q5): tmux 3.8 does not answer it, so tmux users would never get it.

## Trade-offs

- ruse owns about 0.9k vendored lines plus patches and a reader of a few hundred lines; in return it can fix input
  bugs itself, and the decoder is pure, fuzzed and differential-tested.
- The Vim-profile Esc gains up to 50 ms on non-kitty terminals, as in nvim.
- Unix and non-Unix take different input paths; the non-Unix path stays compile-only, as now.

## Re-evaluation conditions

- crossterm releases a reader that reads once per readiness, takes a deadline from the caller, decodes `CSI 27` and
  reports EOF, or makes its parser public: compare the upkeep of c2 with going back (the fallback makes that a
  one-line default change).
- #958 lands: the decoder's output type moves with it.
- A GUI frontend or Windows support becomes a goal: the Windows reader is then decided on its own.
- A terminal family misbehaves under modifyOtherKeys: R6's exclusions, or E2.
- Each crossterm release, and any crossterm advisory: a manual check of its parser fixes and advisories against
  the vendored copy (there is no automatic advisory feed for vendored code).

## Decisions (user, 2026-12-22)

The maintainer decided the five open questions on 2026-12-22, on one principle: every choice is the root fix, not
an interim, and accepted the RFC the same day; D-071 records these decisions.

1. **Milestone: every slice in v0.2.17 but slice 4.** Slices 0, 1, 2a, 2b and 3 ship in v0.2.17, the root-cause
   milestone; #2525, #2627 and #1118 close there. The new config keys follow from the defect fix and are recorded
   as a feature-freeze exception. Slice 0 still lands after the #2527 PR. Slice 4 stays in v0.2.19 (Slices).
2. **c2.** crossterm 0.29.0's parser, vendored and patched; c1 is a rejected alternative, and the D-034 amendment
   names the vendored decoder only (Proposed records).
3. **Default-on.** The reader is the default from slice 2a; `RUSE_INPUT=crossterm` is a rollback switch only, removed
   in v0.2.19 (Rollback, slice 4).
4. **Profile-scoped config, not a global key.** Profile settings belong in the profile's config, as #619 shapes
   them (Vim options for Vim and Native, `emacs.*` variables for Emacs). `input.escape_hold` is dropped. Vim and
   Native: `input.ttimeout`/`input.ttimeoutlen` (`:set ttimeout`, `:set ttm`). Emacs: `emacs.read_key_delay`,
   mirroring Emacs's `read-key-delay` (the one Emacs variable that resolves an ESC ambiguity), for every reader but
   the editing keymap, and `emacs.escape_sequence_timeout`, ruse's own key with no Emacs counterpart (no Emacs
   variable bounds `read-key-sequence`'s wait), nil by default, so the editing keymap holds as Emacs does (R3, R8).
   TUX-002 re-checked: each profile's ambiguity timeout is configured in its own keys (Fit).
5. **E1.** modifyOtherKeys is requested blindly, as nvim does (R6).

No question is left open for the maintainer.

**Author's decisions** (technical; recorded, not asked):
- Strings (`ESC P`, `ESC ]`, `ESC _`) are decoded only while a query is outstanding (R2); otherwise `ESC P` is Alt-P
  at once, as crossterm reads it today.
- Mouse: ruse turns on modes 1002, 1003 and 1006 (`caps/sequences.rs:35`) and drops every `Event::Mouse`
  (`event_loop.rs:811`); the decoder keeps decoding mouse reports, and routing stays #1839 (v0.2.18).
- The residual ambiguity of a paste opener cut after `ESC` or `ESC [` under a legacy encoding is declared, not
  solved (R3; nvim `tui/input.c:549-551`; crossterm #993).

## Proposed records

- **D-071** (decided 2026-12-22) is in `spec/DECISIONS.md`.
- **D-034 amendment** (applied to D-034 on acceptance, 2026-12-22):
  "**Amended by D-071:** 'never hand-roll escape-parsing' does not forbid owning the terminal's *input* grammar on
  Unix, where no vetted crate exposes a parser that meets ruse's input rules (INV-WAKE, the per-profile escape
  deadline) at an acceptable D-034 cost (termwiz does, with 34 required dependencies). ruse's input decoder is
  crossterm 0.29.0's parser, vendored under its licence and patched, kept total, property-tested on every PR and
  fuzzed weekly, and differential-tested against the pristine vendored copy on a recorded corpus with every
  difference in a declared input class. The output grammar (vte, DEP-TERM-PARSER) and every other escape parser
  stay under the rule." (c2 only, the maintainer's Q2; the c1 variant of earlier revisions is dropped.)
- **`spec/dependencies.yaml`, PRD, config-schema, design requirements**: R8, applied by the slices.

## Changes since review round 1 (2026-12-22, NOT READY; premise and direction held)

1. nvim is (a1) with a restore, not (a2): Summary, (a2), Recommendation, Fit, D-071 and the Verification record now
   credit a2 to libuv's `uv_tty_init` and record nvim's SIGKILL leak.
2. Emacs's hold is scoped to the keymap reader (R3 hold policy, with every bare-Esc consumer listed); C2, the
   Guide, D1/D2' and F-010.AC5 follow.
3. TUX-002's per-profile setting is `input.escape_hold` (R3, R8); Q4 reworded. Deviation from the reviewer's
   suggestion (a per-profile `input.ttimeout`), with the reason: it would invert nvim's `nottimeout`.
4. A partial waits at least 1 s under kitty and as a prefix of a paste, mouse or focus marker; the `ESC [` residue
   is declared (crossterm #993).
5. The deadline restarts at each read that leaves a partial (`tui/input.c:897-904`).
6. The decoder assumes raw mode (`parse.rs:99`, `:552`).
7. The differential oracle is the pristine vendored copy in process, by input class, plus a PTY smoke test.
8. P7 for `ESC ESC`.
9. Proptests are the PR gate; the fuzz matrix edit goes to the maintainer (#1922).
10. Rollback says the probe reads through ruse's decoder under either reader; `typeahead.rs` is not restored.
11. The D-034 amendment says "at an acceptable D-034 cost" and has a c1 variant; `DEP-TERM-INPUT-PARSER` names
    its LICENSE file, `review:` fields and the manual advisory watch (also in D-071 and Re-evaluation).
12. `RUSE_TTY_REOPEN=0`; 13. the `st_rdev` check; 14. the unreachable `/dev/tty` line dropped; 15. #2627 cited;
16. `ttimeoutlen=-1` deviation and `derives_from` F-012, F-013; 17. questions aligned with D-071, strings and mouse
    made author's decisions; 18. slice 0 merges after the #2527 PR.

## Changes since review round 2 (2026-12-22, NOT READY; `input.escape_hold` and the records verified)

1. The `M-x` minibuffer gets the deadline (the reviewer's recommendation, option a); under Emacs no deadline applies only
   while the key goes to `feed_emacs` outside the minibuffer. R3, the Guide, C2, F-010.AC5, Fit and D-071 updated.
2. The deadline in the minibuffer, prompts and pickers is described as ruse's deliberate deviation (Emacs holds a
   lone ESC there; only raw `read-event`/`read-key` take it at once). Summary, Fit, Guide, C2, D-071.
3. Consumers: `:terminal` mode (`pty.rs:86`, `:91`) and `input/unmatched.rs:70` added; the list is stated as the
   non-test hits at `84ed977f`, re-grepped by slice 2a.
4. `input.escape_hold`'s desc: `keymap` applies only to the Emacs engine and equals `deadline` elsewhere; `deadline`
   reworded.
5. Marker rule: focus dropped; `CSI M` only when 1006 is off.
6. Residue restated (cut after `ESC` or `ESC [`; nvim `input.c:549-551`; crossterm only after `ESC`).
7. P7 is termkey's rule: `ESC` + key = Alt + key (`ESC ESC` → Alt-Esc, `ESC ESC [ A` → Alt-Up); the Emacs profile
   sees the same `M-ESC`; the differential class renamed.
8. `event/stream.c` cited as `:55-65` (MSWIN) and `:66-71` (Unix `uv_pipe_open`).
9. F-010.AC5 and the `input.ttimeoutlen` desc name the at-least-1-s cases.

## Changes since review round 3 (2026-12-22, NOT READY on P7 under Emacs; round-2 fixes verified)

1. P7 depends on the hold: termkey's Alt merge under `deadline`; under the Emacs `keymap` hold an `ESC` before an
   `ESC` is released as a plain Esc so `feed_emacs`'s meta prefix builds `M-ESC` (`ESC ESC :` is `M-ESC :`, not
   `M-:`; `ESC ESC [ A` is still M-Up). Slice 2a tests for `ESC ESC :` and `ESC ESC ESC x`; the differential class
   runs under both holds; D-071 updated.
2. R3: switching the hold from `keymap` to `deadline` with a partial held arms the timer from the later of the
   switch and the last byte.
3. The author's-decision residue bullet now reads "after `ESC` or `ESC [`".

## Changes since the user's decisions (2026-12-22)

1. Q1: slices 0-3 move to v0.2.17 (the root-cause milestone); #2525, #2627 and #1118 close there; slice 4 stays in
   v0.2.19; the config keys and the modifyOtherKeys request are a recorded feature-freeze exception; slice 0 still
   merges after the #2527 PR. Summary, D2/D4 rows, Recommendation, Guide, the slice table and its paragraph
   (now "Milestone"), D-071.
2. Q2: c2 only. The c1 variant of the D-034 amendment and of `DEP-TERM-INPUT-PARSER` is dropped; c1 stays in Options
   as measured and is listed in Rejected approaches.
3. Q3: default-on; `RUSE_INPUT=crossterm` is a rollback switch only, removed by slice 4 in v0.2.19. C8, Summary,
   Guide, Rollback, slice 4, D-071.
4. Q4: `input.escape_hold` is dropped. The deadline comes from the active profile's own keys (R3): Vim and Native
   read `input.ttimeout`/`input.ttimeoutlen` (desc "Vim and Native profiles", `derives_from` F-003 and F-013, no
   longer F-012); Emacs reads `emacs.read_key_delay` (mirrors Emacs's `read-key-delay`, `subr.el:3601`, 10 ms) in
   every reader but the editing keymap, and `emacs.escape_sequence_timeout` (no Emacs counterpart, nil by
   default) in the editing keymap. Emacs 31.1 was checked for a variable that bounds `read-key-sequence`'s wait;
   there is none (R3, Verification record). `events::set_hold(Hold)` becomes `events::set_reader(Reader, deadline)`;
   P7 depends on the reader, not on a policy value. R3, R8 (schema, F-010.AC5, TUX-002 evidence), C2, Fit, Guide,
   Tests, Side effects, Compatibility, Alternatives (D1'), Rejected approaches, D-071.
5. Q5: E1 marked chosen (Alternatives, Rejected: E2).
6. "Open questions" became "Decisions (user, 2026-12-22)"; D-071 stays open until this RFC is accepted.

## Changes since review round 4 (2026-12-22; Q4 shape, Emacs sources, TUX-002, D-071 and slices verified)

1. `emacs.read_key_delay` (10 ms) applies only to a lone `ESC`; a partial of two or more bytes waits at least 50 ms
   in the non-editing readers under Emacs, so a split arrow key never cancels a picker and self-inserts `[B`
   (the reviewer's recommendation). R3, Summary, the key's desc, F-010.AC5, Side effects, and a slice 2a picker test.
2. Slices 2a and 3 are `feat` PRs admitted by the recorded freeze exception (the freeze is "no `feat` work until
   v0.2.17 ships", `docs/reviews/2026-12-21-v0.2.16.md:227`), not relabelled `fix`.
3. Acceptance actions listed (Slices, D-071): the v0.2.17 exception line, #1118 and #2627 to v0.2.17, #1867 closed,
   the v0.2.18 description edited.
4. `max: 10000` on both `emacs.*` keys.

## Verification record

Checked on `84ed977f` with crossterm 0.29.0 (`~/.cargo/registry`), nvim 0.13.0 (the pin, `16d7f018`; sources
`tui/input.c`, `tui/tui.c`, `tui/termkey/driver-csi.c`, `event/stream.c` read at the pin), Emacs 31.1, libuv
`src/unix/tty.c` (default branch), termina 0.4.0, termwiz 0.23.3, vt-push-parser 0.16.0 (crate sources), crossterm
master `c3bf41d9`. Probes on macOS (Darwin 27.2) with a ruse debug binary built on 2026-12-22 (crossterm 0.29,
`use-dev-tty`) and a 60-line crossterm spike; scripts were in the author's scratchpad and are summarised here.

**[probed]**
- nvim 0.13.0 `--clean`: `ttimeout` on, `ttimeoutlen=50`, `timeoutlen=1000`.
- Split `ESC` | gap | `OAX` in Insert on `one/two` (`jA` first): nvim 0 ms `oneX` (Up), 30 ms `oneX`, 200 ms
  `one/AX/two` (Esc, `O`); ruse 0 ms `oneX`, 30 ms `one/AX/two`, 200 ms `one/AX/two`.
- Emacs 31.1 `-nw -Q`, `C-n`, `ESC` | gap | `[A`, `X`: 30, 300, 1500 ms all `Xone/two` (Up). ruse
  `RUSE_PROFILE=emacs`: 0, 30, 300 ms all `one/AXtwo`.
- #2525: ruse in Insert, partial, then TIOCSWINSZ: no partial 3601 bytes painted in 2 s; `ESC [` 0; `ESC O` 0; after
  one more `x`, still 0. nvim with `ESC [`: the partial resolved by its timer (painted, then more after `x`).
- Key loss: `A`, partial, `x`, `y`, `z` 200 ms apart, Esc, `:wq`: ruse `oneyz` for both partials; nvim `one` for
  `ESC [` (Alt-`[` leaves Insert; `[x`, `yz` are Normal-mode keys) and `xyz/one` for `ESC O`.
- crossterm spike, `ESC [` then resize, then `x`, `y`, `q`: blocking fd: `y` and `Resize` together when `y` arrived,
  `x` lost; `fcntl` and reopen: `Resize` at once, `x` lost, `y` and `q` decoded. Shell's next command after exit:
  `O_NONBLOCK` set after `fcntl`, clear after the reopen.
- `fcntl(0, O_NONBLOCK)` in a PTY child makes fd 1 non-blocking too; reopen + `dup2` leaves fd 1 blocking and fd 0
  non-blocking.
- EOF: the PTY master closed with SIGHUP ignored: the spike used 2.0 s of CPU in 2 s and `event::poll(500 ms)` kept
  returning `false`, on the blocking and the reopened fd alike.

**[read]** crossterm 0.29.0 `tty.rs:68-76, 88-99, 102-202, 246-270`; `parse.rs:26, 35-42, 137-214, 388, 619-661`;
`event.rs:121-127`; `Cargo.toml` features. ruse: every site in R7; `Cargo.toml:62-65`; `cli.rs:168-180`;
`caps/sequences.rs:20-63`; `caps/mod.rs:37-40, 105`; `signals.rs:1-50, 118-125`; `sched.rs:162-172`;
`frame.rs:738-749`; `event_loop.rs:762-850`; `nvim_options.rs` (ttimeout/ttm known, unimplemented). nvim:
`tui/input.c:133-134, 436-439, 474-486, 880-904`; `tui.c:310-350, 822-830, 2585-2595`; `driver-csi.c:138-150`;
`event/stream.c:46-71` (the `uv_tty_init` branch, `:55-65`, is `#ifdef MSWIN`; Unix takes `uv_pipe_open`, `:66-71`); `tui/input.c:549-551`; `termkey/termkey.c:897-945`, `tui.c:615`, `:772`,
`:1821`, `:1837`. libuv `src/unix/tty.c:166-207`. crossterm 0.29.0 `parse.rs:77` (`ESC ESC`), `:99`, `:552`
(`is_raw_mode_enabled`). ruse's bare-Esc consumers: the grep listed in R3. termina, termwiz, vt-push-parser as cited in (d).

**[probed] and [read] for the maintainer's Q4 (Emacs 31.1, Homebrew `31.1_1`, its `lisp/` sources):** `emacs -Q
--batch` apropos of the variables matching `esc`, `escape`, `decode-map`, `key-seq`, `timeout` and `delay`: none
bounds `read-key-sequence`'s wait for an `input-decode-map` prefix; the candidates were `esc-map`,
`input-decode-map`, `read-key-delay` (0.01, no doc string, defined in `subr.el`), `xterm-query-timeout` (2, "Seconds
to wait for an answer from the terminal. Can be nil to mean \"no timeout\"") and `xterm-query-redisplay-timeout`
(0.2) in `term/xterm.el`, and `set-transient-map-timeout`. `lisp/subr.el:3601` `(defvar read-key-delay 0.01)`;
`:3603-3609` `read-key`'s doc: "When there's an ambiguity because the key looks like the prefix of some sort of
escape sequence, the ambiguity is resolved via `read-key-delay'"; `:3637-3665` the idle timer that throws the keys
read so far. With D3's probe (a split `ESC`|`[A` joins at 1500 ms under `-nw -Q`), that is the evidence for R3's
"no Emacs variable governs this wait".

**[upstream]** crossterm releases and commits; issues #993, #1173, #1180, #1199, #1223; PRs #1067, #1182, #1201,
#1225; crates.io metadata for each crate in (d).

**[draft-probe], 2026-11-29, not re-run:** the tmux 3.8 byte table (`extended-keys on`; `CSI 27;5;105~` for `C-i`
after `CSI > 4 ; 2 m` in format `xterm`, `CSI 105;5u` in format `csi-u`; nothing extended before the request); nvim
0.12.6 sending `CSI > 4 ; 2 m` after a DA1 with no kitty reply, including on `TERM=dumb` and `vt100`; tmux 3.8 not
answering XTQMODKEYS; termkey's `ESC P i a b` → `<M-P>`, `ab`; macOS giving EOF and no SIGHUP when the slave is not
the controlling tty.

**Probed by the independent review (round 1, scripts in the coordinator's scratchpad, not re-run by the
author):** nvim 0.13.0 makes the shell's shared description `O_NONBLOCK` while running and leaves it so after
SIGKILL; the a2 reopen leaves it blocking while running and after SIGKILL; Emacs 31.1's `read-event` and
`read-key` return a lone ESC at once, while `read-key-sequence`, the minibuffer, `y-or-n-p` and `read-char-choice`
hold it.

**Unverified:** Linux behaviour of the reopen (POSIX semantics; libuv relies on it on Linux; slice 0 runs Linux CI
by `workflow_dispatch` before its PR); a real xterm's codepoint for `C-S-a` (N1); the macOS CI runners having tmux;
the Windows console's VT input mode; whether `std::io::Stdin`'s buffer in the probe has ever lost bytes (D8).
