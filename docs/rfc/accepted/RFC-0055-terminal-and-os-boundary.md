---
doc: rfc
project: ruse
title: "RFC-0055: The boundary for the terminal and the OS"
summary: >
  Issue #2844 asks where the boundary between the editor and the host terminal and the OS should be. The
  maintainer asked whether "an adapter is the best choice". The RFC measures first. Of 72 closed fix issues at
  the host terminal and the OS, 35 are IO plumbing, 10 are semantic decode/encode, 7 are races, 3 are
  macOS-vs-Linux and 3 are terminal-family differences. The `:terminal` emulator's 27 are reported apart, as
  evidence that pure state machines test well. The RFC compares a fair ports-everywhere design (A′), a sans-IO
  core with ports (B), cfg modules (C) and the status quo (D), in design-pattern terms. It recommends B: a
  sans-IO protocol core (State machine, Table-driven profiles, a startup Factory); ports at the byte grain
  (a Tty byte source fed by real ttys, tty recordings or fault-injecting fakes); and Adapters on every effect
  that has a second implementation or must survive a hostile peer, each with a conformance suite run against
  the real adapter and the fake. Everything else is a contained function, held by an `arch deps` ratchet. The
  terminal matrix records; it does not gate. Accepted 2026-12-27 by the maintainer (D-098), with every
  recommendation (Q1-Q10) adopted as written.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/architecture.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/design-requirements.yaml
  - ../../invariants/reference-invariants.md
  - ../../contributing/module-layout.md
  - ../../operations/github-workflow.md
  - ../accepted/RFC-0005-terminal-capability.md
  - ../accepted/RFC-0030-own-tty-input-reader.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0049-invariant-choke-points.md
  - ../accepted/RFC-0054-findable-source-and-test-layout.md
  - ../proposed/RFC-0006-remote-runtime.md
---

# RFC-0055: The boundary for the terminal and the OS

- **Status:** accepted 2026-12-27 by the maintainer ("RFC-0055 권장안대로 승인", accepted as recommended),
  after three independent review rounds (NOT READY in rounds 1 and 2, READY in round 3).
  - Every recommendation, Q1-Q10, is adopted as written; see [§ Resolved questions](#resolved-questions).
  - D-098 is `decided`. § Changes since review round 1 and § Changes since review round 2 map the review
    findings.
- **Author(s):** Claude Opus 5.5, for maintainer review.
- **Created:** 2026-12-27.
- **Decision link:** D-098 (decided), in `spec/DECISIONS.md`.
- **Issue:** #2844 (milestone v0.2.18), widened 2026-12-27: "The RFC must not assume the answer."
- **Measured at:** code `97947fae` (`7779f06a` plus the commits that carried RFC-0054's layout moves, so
  `apps/tui/src/platform/` exists). The issue data is from GitHub on 2026-12-27.
- **Re-pinned at:** `main` `dd283720` (#2847). Between the two commits #2847 changed none of the cited lines:
  the files it touched that this RFC cites are `decode/mod.rs` (below line 97; `expire` stays at `:307`) and
  `fuzz_entry.rs` (cited by count only). The census is re-measured: `platform/terminal/deadline.rs` is new,
  so the inside-`platform/` row is 23 files and 170 `cfg` sites; the outside row, the ratchet's input, is
  unchanged.

<!-- Hard-to-reverse: the boundary shape decides where every future platform line goes, the type of the
     Session (generic over a platform bundle, or concrete), what a test of an upper layer may assume, and what
     the remote agent and a GUI frontend plug into. A port, once taken, spreads through every caller's
     signature. -->
<!-- code-blocks: illustrative. The types shown are NOT normative; the canonical home is code (D-038). -->
<!-- Paths: a path written in full (`apps/…`) exists at the measured commit. A proposed path is written
     crate-relative (`src/platform/fs/`) and does not exist yet. -->

**Naming.** In this RFC, **tty recording** means bytes recorded from a real terminal. It is not the command
trace of RFC-0020 and RFC-0028 (`crates/core/src/trace.rs`, `apps/tui/tests/trace/`).

Evidence tags:
- **[measured]** counted by a script in [§ Evidence](#evidence-and-re-measuring), at the measured commit.
- **[probed]** run on this machine (macOS, Darwin 27.2) on 2026-12-27.
- **[replayed]** fed through ruse's decoder and crossterm 0.29's in a worktree that is not committed (§ 5).
- **[read]** read in source at the cited line.
- **[reasoned]** argued from mechanism, not run.
- **[memory]** from the author's knowledge, not checked here.

## Summary

**The premise.** The maintainer said two things.
- "terminal/os는 어차피 계속 버그 터지는 곳임 adapter같은 패턴으로 해야하고 설계가 필요 함": the terminal
  and the OS keep breaking, and they need a pattern like adapters, and a design.
- "adapter가 최선의 선택일까?": is an adapter the best choice?

They later added: "패턴들이 하나만 쓰는것도 아니고 여러개 복합적으로 써야 할곳도 있고". Patterns are not
used one at a time, and some places need several combined.

The data confirms the first statement. The second depends on which kind of bug keeps breaking. The third is
the form of the answer.

**What breaks at the host terminal and the OS (H + O, 72 issues)** [measured]:

| | a plumbing | b semantic | c platform | d terminal family | e race | f other | total |
| --- | --- | --- | --- | --- | --- | --- | --- |
| H host terminal | 5 | 9 | 0 | 3 | 1 | 5 | 23 |
| O OS effects | 30 | 1 | 3 | 0 | 6 | 9 | 49 |
| **H + O** | **35 (49 %)** | **10** | **3** | **3** | **7** | **14** | **72** |

Two areas are reported apart:
- **G**, the `:terminal` emulator's grid (`vterm/grid`), had 27 issues: 25 semantic, 1 race, 1 other. It is
  evidence for one technique, not part of the boundary's bug load.
- **D**, 26 domain bugs filed under a platform scope, is noise and is excluded.

**What that says.**
1. **The OS breaks on plumbing.** 30 of 49 OS issues are plumbing.
   - 12 of the 30 are a **hostile or faulty peer**. The criterion: upper code blocked, hung or grew without
     bound because another party (a child, a server, the agent, a tool, a file) stalled, flooded, never read,
     never replied, ignored a signal, or was a special file. The issues are #770, #771, #854, #869, #1735,
     #1775, #1805, #1919, #1923, #1930, #1931 and #2528. #2474 (the agent's end, an RFC-0049 enforcement
     slice) is borderline and not counted. #2361 (a writer thread ignoring its own cancel) is internal, not a
     peer.
   - The rest are wrong syscalls, fd flags or signal dispositions in the real adapter. #1796 and #1926 are
     examples. #1914, the macOS-only `waitid` case, is class (c).
2. **The host terminal breaks on meaning.** 12 of 23 are semantic or family bugs (b + d). Some of them live
   in the consumers, not in the decoder: #603 (the `'\'` compare) and #681 (`is_bare`).
3. **Pure state machines test well.** `vterm/grid` is a pure state machine. 9 of its 25 semantic bugs were
   found by replaying vttest recordings against the pinned nvim.
4. **Platform and family differences are rare**: 6 of 72, or 12 counting runner-ups. Gating every change on
   a matrix buys little. Recording from the matrix buys a lot.

**The recommendation is B,** a combination of patterns per seam. It absorbs the fair parts of the adapter
design:
- **The protocol.** Decode, negotiation and encode are a sans-IO **State machine**. Terminal-family facts are
  **Table-driven profiles**. One startup **Factory** chooses the reader, the profile and the clipboard.
- **Ports at the byte grain.** A `TtyBytes` **Adapter/Port** has three implementations: the real tty, tty
  recordings (made by a recorder tool) and fault-injecting fakes. Headless is fed bytes through the real
  decoder, so the consumer bugs #603 and #681 are reachable without a PTY.
- **Adapters where they earn it.** An effect gets an Adapter when it has a second implementation, or when
  upper code must survive a hostile peer: fs, child streams, the pty, the clipboard, and the session clock.
  Every Adapter has a conformance suite run against the real adapter on macOS and Linux and against the fake.
- **Everything else** is **Composition** (a pure decision, a thin contained shell) plus the existing
  **Observer** and **RAII guard** shapes. Signals and the waker are examples.
- **Enforcement** is an `arch deps` ratchet: 46 files and 315 sites today, ceilings that only go down.
- **The matrix** records tty recordings; it does not gate a change.

**Patterns organise; they do not verify.** No Adapter, Strategy or Factory would have caught #772: the
decoder had no `CSI 27` arm. No `Pty` port would have caught #1914: the fake would have encoded Linux's
`waitid`. Two things catch bugs:
- replay of tty recordings, at the decoder and through Headless;
- conformance suites run against the real adapters, on both CI OSes.

## Guide-level explanation

What a contributor does under this RFC:
- **Fixing how a key or reply is read.** Record the terminal with `tools/tty_record/record.py` (or ask the
  maintainer to). Add the `.rec` file under `apps/tui/tests/fixtures/tty/<family>/`. Fix the decoder until
  the replay matches the `expect` line. If the bug was in a consumer (a key compare), add a Headless test
  that feeds the same recording's bytes.
- **Adding a terminal-family fact** (a width, a passthrough limit, whether to request a mode). Add a row to
  the profile table and cite the recording that shows it. Do not add an `if term.starts_with(…)`.
- **Adding OS code.** Put it under `src/platform/`. If it is an effect with a second implementation, or one
  whose peer can stall, flood or lie, it goes behind its port. Add a case to that port's conformance suite,
  run on the real adapter and on the fake. Otherwise, write a plain function there. The `arch deps` ratchet
  fails the PR if a `cfg(unix)`, a `libc::` or a `crossterm::terminal` call appears anywhere else.
- **Testing upper-layer behaviour.** Use Headless, fed by notation or by recorded bytes, with the fakes:
  - an in-memory `Fs`, so `:w` and the journal work;
  - a scripted `ChildStreams`, so a language server or a filter can be stubborn on purpose;
  - `MemClipboard`;
  - a manual clock.
  
  Spawn the binary on a PTY only to test the platform itself.
- **What a user sees:** nothing directly. Fewer terminal-specific regressions, and `:checkhealth` names the
  profile row and the recordings behind each assumed fact.

## Motivation / Problem

### 1. Premise: why change at all

- **What exists.**
  - RFC-0054 gave the OS boundary a folder: `apps/tui/src/platform/` with `child`, `pty`, `shell`, `signals`,
    `clipboard` and `terminal/`.
  - RFC-0030 gave the host-terminal decoder a pure core (`platform/terminal/decode/mod.rs:1-9`).
  - RFC-0049 gave the child path one choke point (INV-CHILD).
  - The folder is a *place*, not a *boundary*. Nothing stops a file outside it from calling `libc::`, and
    nothing says what crosses it ([§ 3](#3-leak-census)).
- **What keeps breaking.** 72 of 554 closed fix issues (13 %) are at the host terminal or the OS
  ([§ 2](#2-bug-history)).
- **What it costs to test today** [measured]. `apps/tui/tests` has 1030 tests; 418 of them are in files that
  spawn the binary on a PTY. Of those 418:
  - **127 test upper-layer behaviour**: `session` 50, `messages` 27, `cmdline` 17, `trace` 12, `screen` 11,
    `emacs` 8, `vim` 2.
  - **63 are `persist`.**
  - They need a PTY because Headless lacks a file, the journal, the clipboard, language servers and a
    working directory of its own (`headless.rs:11-22`).
  - **At least 14 load or timing flake issues** exist: #918, #1110, #1225, #1294, #1619, #1913, #1946,
    #2094, #2110, #2136, #2285, #2297, #2497, #2530.
    - About 3-5 of them are PTY tests of upper-layer behaviour (#1110, #1294, #1913, #2136). Under B, those
      can move to Headless.
    - #918, #1619, #2297 and #2497 are not PTY tests.
    - The platform ones (for example #2094, #2110, #2285, #2530) stay on a PTY under B.
  - **The harness leaked the runner's terminal:** #2794 (a test-spawned editor inherited the runner's
    controlling terminal) led to #2800 (the size is read from `/dev/tty`, not the editor's tty).
- **The remote fs semantics have forked.** #2845 is filed: the agent writes files without temp, fsync and
  rename (`remote/agent.rs:120-137`). It is fixed on its own by one call to `persist::atomic::save`; S4 then
  makes `Fs` a port.
- **What is open.** v0.2.23 holds 47 issues; about 38 are terminal or OS issues
  ([§ Slices](#slices-and-what-waits-for-them)). Each fix today picks its own place and test style.
- **Why decide now.** The upper layers are being changed fast (the maintainer: "위쪽은 … 빠르게 빠르게
  개발하고 고치는게 맞을듯", the upper layers should be developed and fixed fast). Every `cfg(unix)` in
  `app/` and every `crossterm::terminal` call in `ui/` raises the cost of any later boundary. And every
  behaviour test that has to be a PTY test is slow and flaky.
- **When no change would be right.** That would need three things: the plumbing bugs caught by today's PTY
  tests, the upper layers testable without a PTY, and no second implementation planned. The second and third
  are false (above, and K5).

### 2. Bug history

**Selection** [measured].
- `gh issue list --state closed --search 'fix in:title' --limit 1000` returned 556 issues; 554 of them start
  with `fix(`.
- A scope or title-keyword filter (`select_issues.py`) gave 112.
- Reading the `tui`, `render`, `session` and `lsp` lists, plus a body-keyword pass, added 16 (for example
  #1775, #1930, #2627, #681, #1069, #1808).
- 5 were excluded as not being defect reports at the boundary: #750 (core undo), #1927 (LSP revisions),
  #2468 (an enforcement slice), and #2786 and #2794 (test harness).
- 125 remain. The table is in `classification.md`, generated by `classify.py`.

**Areas:**
- **H**: the host terminal (input decode, output encode, caps and probe, restore).
- **O**: OS effects (process, signals, pty fd, fs, clipboard, waker, remote transport). This includes
  `vterm/buffer`, which does IO: it uses `mpsc`, `Instant` and `UnixPty` (`vterm/buffer/mod.rs:11-14`,
  `:101`). Its plumbing bugs #770, #1805, #1738 and #2507 are counted here.
- **G**: the `:terminal` emulator's grid (`vterm/grid`, a pure state machine). Reported apart.
- **D**: domain logic under a platform scope. Excluded from the headline.

**Classes:**
- **(a) plumbing**: an fd, a pipe, a misused syscall, a blocking call on the loop, a signal disposition, a
  restore path.
- **(b) semantic decode/encode.**
- **(c) macOS vs Linux.**
- **(d) terminal family.**
- **(e) race or timing.**
- **(f) other**: a policy or parity choice, a cache, performance.

Each issue gets one primary class and at most one runner-up.

**Totals** [measured]:

| Count | a | b | c | d | e | f | total |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **H + O, primary** (headline) | 35 | 10 | 3 | 3 | 7 | 14 | 72 |
| H + O, primary or runner-up | 39 | 14 | 6 | 6 | 10 | 15 | — |
| G (`vterm/grid`), primary | 0 | 25 | 0 | 0 | 1 | 1 | 27 |
| D (excluded), primary | 0 | 0 | 0 | 0 | 0 | 26 | 26 |

**Examples per class (H + O).**
- **(a)**:
  - #854: `:{range}!` deadlocks above 128 KiB, because stdin is written before stdout is read.
  - #1796: the pty child starts with SIGPIPE ignored. Rust ignores SIGPIPE, the setting survives `execve`,
    and `forkpty`+`execvp` does not reset it.
  - #2525: a lone `ESC [` blocks the loop inside crossterm's blocking read.
- **(a), hostile peer:**
  - #1930: a language server that stops reading blocks `write_all` on the loop.
  - #1919: an agent that never replies blocks `read_message`.
  - #869: a FIFO argument blocks startup.
- **(b)**:
  - #772 / #1118: modifyOtherKeys `CSI 27 ; m ; c ~` is requested and then dropped.
  - #1745: a paste during the startup probe is replayed as keys, because a second decoder ignored
    `ESC [200~`.
  - #681: crossterm reports `Q` with SHIFT, and the consumer `is_bare` wants no modifiers. Runner-up (d):
    this is the legacy encoding's shape.
- **(c)**:
  - #1914: macOS `waitid(…WNOWAIT)` reports a stopped child as exited.
  - #867: non-UTF-8 argv, which is valid on Linux.
  - #874: `wl-copy` chosen without a Wayland session.
- **(d)**:
  - #1004: a Sixel reply outranks Kitty.
  - #830: the width of ZWSP, VS16 and flags.
  - #1006: the Kitty diacritics table diverges from upstream.
- **(e)**:
  - #2288: a self-sent SIGWINCH swallows tty readiness (edge-triggered mio).
  - #2007: a spawn on another thread inherits the pty master before `FD_CLOEXEC` is set.
  - #868: a shared temp name.
- **(f)**:
  - #600: the loop kept only `Key` events, so pastes were dropped. Round 1 called this (b); it is routing.
  - #1788: SIGTERM policy versus nvim.
  - #838: the kitty image cache.

**Ambiguity, stated.**
- 21 rows carry a runner-up class, and 2 are marked `?` (#545, #600).
- Round 3 added #777 (the probe window was 50 ms in total, so replies after it were lost over SSH; H, e)
  and #936 (a failed directory fsync was discarded and the save reported written; O, a). The selection had
  found both and the table had skipped them.
- (a) includes the restore-path bugs (#786, #866, #2527), where "lifecycle" would be fairer.
- #2220 and #2288 (e or a), and #2525 (a or b), could go either way. Moving them shifts a class by 2 at
  most. No conclusion changes.
- The "how found" scan (`found_by.py`) is keyword-based and crude. All 9 replay finds are in G, and they are
  **vttest-vs-nvim screen differentials** (`tools/parity/vttest_record.py`), not host-tty recordings.

**What each class needs.**

| Class | Prevented by construction by | Detected before release by | Not helped by |
| --- | --- | --- | --- |
| a plumbing, wrong syscall or flag | one choke point per effect (INV-CHILD shows the shape) | a conformance suite on the real adapter, on both OSes | a fake (it has no fd) |
| a plumbing, hostile peer | a non-blocking shape with a deadline in the upper code | a **fault-injecting fake** (stalls, floods, never reads, never replies), plus the same case on the real adapter | a happy-path fake |
| b semantic, in the decoder | one decoder for every reader; bounded pure state | replaying tty recordings at the decoder; proptests; fuzzing | a trait (the meaning lives behind it) |
| b semantic, in a consumer | a normalised key vocabulary (#958) | replaying tty recordings **through Headless** (byte-fed) | a decoder-only replay; hand-built `KeyEvent`s |
| c platform | containment (one file owns the difference) | the real-adapter suite on both OSes | a fake (it encodes one OS's belief) |
| d terminal family | family facts as reviewed rows, each citing a recording | a recording from that family | a per-change matrix gate |
| e race | a structural rule (a level-triggered wait, atomic `O_CLOEXEC`) | stress runs; a deterministic scheduler (zed's, § 7) | a fake without concurrency |

### 3. Leak census

**Platform conditionals and OS calls in non-test source** [measured] (`leak_census.py`; test items,
`tests.rs` and `tests/` are skipped). `crates/core` has none of these sites. The `kernel → terminal-backend`
edge bans `libc::`, `std::{fs,net,process}` and crossterm there (`spec/architecture.yaml:36-42`). It does not
ban `cfg(unix)`; core simply has none.

| Where | Files | `cfg(unix\|windows\|target_os\|not(unix))` | `libc::` | `std::os::{unix,fd}` |
| --- | --- | --- | --- | --- |
| inside `apps/tui/src/platform/` | 23 | 170 | 415 | 24 |
| **outside it** | **46** | **184** | **96** | **35** |

**Outside `platform/`, by folder:**

| Folder | Sites |
| --- | --- |
| `persist` | 152 |
| `app` | 89 |
| `lsp` | 31 |
| `ui` | 13 |
| `config` | 8 |
| `observe` | 6 |
| `sched` | 4 |
| `vterm` | 4 |
| `remote` | 3 |
| `lib.rs` | 2 |
| `fuzz_entry.rs` | 2 |
| `input` | 1 |

**The largest files:**

| File | Sites | Note |
| --- | --- | --- |
| `persist/atomic/reason.rs` | 30 | |
| `persist/atomic/mod.rs` | 26 | |
| `persist/atomic/xattr.rs` | 25 | 10 `target_os` |
| `lsp/client.rs` | 22 | |
| `app/session/frame/gather.rs` | 18 | |
| `persist/journal/owner.rs` | 17 | |
| `app/session/emacs_files/memory.rs` | 15 | |
| `app/session/event_loop.rs` | 12 | |

**Why each `cfg` outside `platform/` exists** (`cfg_reasons.py`, a heuristic over the next three lines):

| Reason | Sites |
| --- | --- |
| pty / `:terminal` availability | 62 |
| fs | 67 |
| child processes | 22 |
| signals or the waker | 16 |
| other | 80 |

In `app` and `ui`, 54 of 85 are the pty gate. Examples: the `terminals` map at `app/session/mod.rs:329`, and
the two `TermViews` types at `ui/render/mod.rs:42` and `:45`. That gate is a runtime capability written as a
build-time branch. XPLAT-006 (`partial`) asks for exactly that split.

**Upper modules that name `platform::`** [measured] (`platform_callers.py`):

| Module | References |
| --- | --- |
| `app` | `terminal` 21, `shell` 12, `signals` 8, `child` 7, `clipboard` 3, `pty` 2 |
| `lsp` | `child` 8 |
| `sched` | `pty` 4, `signals` 1 |
| `config` | `child` 2 |
| `remote` | `child` 2 |
| `ui` | `signals` 2, `terminal` 2 |
| `persist` | `terminal` 1 |
| `vterm` | `pty` 1 |

In the other direction, `platform/` names `sched`, `vterm`, `lsp`, `persist`, `config`, `observe` and `ui` 18
times in 9 files. This is an approximate grep that does not skip test items. RFC-0054 lists these as
"blocked" edges.

**crossterm outside `platform/`** [measured]:
- 69 non-test files name crossterm.
- 48 use `crossterm::event` types. This is the key vocabulary; #958 replaces it.
- 13 use `crossterm::style` (41 mentions). This is the SGR writer.
- 6 use `crossterm::terminal` or `crossterm::cursor`. Examples:
  - `ct_terminal::size()`, an ioctl, is called once per loop pass at `app/session/event_loop.rs:252` and
    once per paint at `:634`. #2800 is open on it.
  - `ui/recovery.rs:22`.
- `DEP-CROSSTERM`'s exit strategy, "TerminalBackend trait" (`spec/dependencies.yaml:35`), does not exist
  [read].

**The clock** [measured]: `Instant::now` appears in 32 non-test files, and there is no clock seam (no
`trait Clock`). Timing flakes (#2297, #2507, #2533) and the deadline logic (RFC-0030 R3) read the wall clock
directly.

**Windows** [measured]: the grep pattern `cfg!?\(not\(unix\)\)` matches 63 times in `apps/tui/src`, test
files included: 43 outside `platform/` and 20 inside.
There is no Windows CI job.

### 4. The ports that exist today

| Seam | Where | Implementations | Role |
| --- | --- | --- | --- |
| `Pty` | `platform/pty/mod.rs:154` (`write`, `resize`) | `UnixPty` | the `DEP-PTY` exit strategy; ConPTY planned |
| `Clipboard` | `crates/core/src/register/clipboard.rs:20` (`Box<dyn>` in `Workspace`) | `NoClipboard`, `MemClipboard`, `SystemClipboard` | a real port with a fake |
| `Setup` | `platform/terminal/guard.rs:93` | live, a test double | a test seam for the unwind order (#786) |
| `ProbeSource` | `platform/terminal/caps/detect.rs:109` | `StdinSource`, canned replies | a test seam for the probe |
| `FsProbe` | `app/lsp_coordinator/resource_ops/mod.rs:37` | `LocalFs`, a double | a planner's view of the fs (RFC-0048) |
| `Probe` | `lsp/roots/mod.rs:17` | `LocalProbe`, a double | a root walk's view of the fs (RFC-0045) |
| the decoder | `platform/terminal/decode/mod.rs` | — | sans-IO; the IO is in `reader/` |

**Headless is a hand-built fake, not a byte-fed one** [read]. `parse_keys` (`headless.rs:778-905`) builds
`KeyEvent`s from Vim notation by hand, imitating crossterm's legacy folding (`<C-\>` becomes `CTRL-4`, an
uppercase letter carries SHIFT). It never calls `Decoder`. RFC-0030 says so: "`headless.rs` feeds `KeyEvent`s
directly" (`RFC-0030-own-tty-input-reader.md:303`).
- #603 and #681 taught the project to make that fake more faithful, by hand.
- A fake written by hand is exactly as faithful as its author's belief. That belief was wrong twice before it
  was fixed.
- The lesson is not "no fakes". It is that the fake's input should be bytes through the real decoder, so its
  fidelity comes from recordings.

### 5. Counterfactual and replay

**The replay** [replayed]. Recordings were made with `probe_tmux_extkeys.sh` on tmux 3.8a, macOS, with
`-f /dev/null` and `extended-keys on`. Each `read(2)` is kept as one line with its time.
- `tmux-xterm.rec` and `tmux-csi-u.rec`: the application asks `CSI > 4 ; 2 m` (as nvim does), and tmux is
  sent `C-h C-i C-S-a M-x BTab C-Enter`.
- `tmux-partial.rec`: `A`, then a lone `ESC [`, then `x`, `y`, `z`, 200 ms apart, written raw (#2627's
  input). tmux delivered `1b 5b` as one read.

Each recording was fed read by read into two decoders:
- **crossterm 0.29's own loop.** This is `decode/tests/pristine.rs`'s `Parser`, the decoder ruse shipped
  before RFC-0030, with `more = false` as a short read gives.
- **Today's `Decoder`.** It expires a held escape when the next read is more than 50 ms away, as the session
  timer does under Vim's `'ttimeoutlen'`.

The probe is `replay/recordings.rs.txt` (copied in as `recordings.rs`), built in a worktree at `97947fae`
that was not committed.

**Results** [replayed] (`replay/results.txt`; the probe ran at 12:31, at a load of 6.1):

| Recording | crossterm 0.29's loop (what ruse shipped before RFC-0030) | today's `Decoder` |
| --- | --- | --- |
| `tmux-xterm.rec` (`CSI 27 ; m ; c ~`) | **0 events, 6 parse errors: every key dropped** (#772 / #1118) | `C-h`, `C-i`, `C-S-a`, `M-x`, `S-Tab`, `C-Enter`: all 6 |
| `tmux-csi-u.rec` (`CSI c ; m u`) | all 6 | all 6 |
| `tmux-partial.rec` (`A`, `ESC [`, `x`, `y`, `z`) | `A`, `y`, `z`: **`x` lost**, 1 parse error (#2627) | `A`, `Alt-[` (the held `ESC [` resolved at the deadline), `x`, `y`, `z` |

- Both bugs are reproduced from real bytes on the old decoder, and both are fixed on today's.
- A recording therefore detects them at the decoder grain.
- How a resolved `ESC [` is then read (`Alt-[`, or Esc followed by `[` as nvim does) is the session's and
  the profile's business (RFC-0030 R3). This probe does not judge it.

**The bytes themselves** [probed]:
- `extended-keys-format xterm` gives `ESC[27;5;104~ ESC[27;5;105~ ESC[27;6;97~ ESC[27;3;120~ ESC[27;2;9~ ESC[27;5;13~`.
- `csi-u` gives `ESC[104;5u ESC[105;5u ESC[97;6u ESC[120;3u ESC[9;2u ESC[13;5u`.
- tmux's man page says `C-S-a` is reported "as `^[[27;6;65~`". The bytes say 97. The vendored decoder's
  comment (`decode/vendored.rs:771-775`) records xterm 407 sending 65 and tmux sending 97, and the decoder
  folds the two together.

**Counterfactual, re-scored** for five host-terminal bugs and three OS bugs. "Byte-fed Headless" means
recorded bytes through the real `Decoder` into `Session::on_key`, asserted at the command level.

| Bug | Mechanism | Replay at the decoder | Replay through byte-fed Headless | A port with a hand-built fake | A port with a fault-injecting or recorded fake |
| --- | --- | --- | --- | --- | --- |
| #772 / #1118 | the decoder had no `CSI 27` arm | **yes** [replayed] | yes [reasoned] | no | yes, if it is fed recordings (= byte-fed) [reasoned] |
| #2627 | a lone partial costs the next key | **yes** [replayed] | yes [reasoned] | no | yes, a split-read fault [reasoned] |
| #603 | legacy `0x1c` → `Ctrl+4`; the consumer compares to `'\'` | **no**: the decoder output is crossterm's correct legacy event [reasoned] | **yes**: CTRL-\ CTRL-N must leave Terminal mode [reasoned] | no: the fake emits the author's `Ctrl+\` | yes, if byte-fed [reasoned] |
| #681 | crossterm puts SHIFT on `Q`; `is_bare` wants none | **no** [reasoned] | **yes**: `qaxqQ` must replay [reasoned] | **no, worse**: the hand-built `ch('Q')` hid it | yes, if byte-fed [reasoned] |
| #1745 | the probe's own decoder ignores `ESC[200~` | yes, through the probe path; prevented by one decoder for every reader [reasoned] | — | no | yes [reasoned] |
| #2525 | a blocking read inside the decode loop | no: a replay never blocks; prevented by the sans-IO split [reasoned] | no | no | **yes**: a `TtyBytes` fake that stalls mid-sequence, if the reader is tested through it [reasoned] |
| #1914 (OS) | macOS `waitid(WNOWAIT)` reports a stopped child | — | — | no: the fake encodes Linux | no; **the conformance suite on the real reaper on macOS catches it** [reasoned] |
| #1930 (OS, hostile peer) | `write_all` to a server that stopped reading | — | — | no | **yes**: a `ChildStreams` fake that never reads [reasoned] |

**What follows.**
1. **Replay at the decoder alone is not enough.** Two of the five host-terminal bugs were in consumers. The
   byte-grain seam into Headless is needed. That seam is a **port**: a byte source with a real, a recorded
   and a faulty implementation. This is the fair part of the adapter instinct, and B takes it.
2. **For hostile-peer plumbing, the fake is useful only if it injects the fault.** For wrong-syscall
   plumbing, only the real adapter's conformance suite helps.

### 6. Hot paths: what dyn would cost

**Not measured; the figures here are [reasoned].**
- Round 2's run reported 0.93-0.94 ns for all three calls, but the `dyn` call had been devirtualised: the asm
  called `Real::ready` directly. That figure is withdrawn.
- The fixed probe, `dyn_vs_static.rs.txt`, passes the trait object through `black_box` and marks `dynamic`
  `#[inline(never)]`. Its asm now has an indirect `blr` in `dynamic` [read].
- It was not run under a valid load. The 1-minute load stayed above 8 for 30 minutes (it reached 37-106),
  and a run under that load is not evidence. `run_dvs_when_quiet.sh` re-runs it; fd 0 is `/dev/null` in that
  script, so the `poll(2)` call returns ready at once.
- **The reasoned figure:** an indirect call through a vtable that the branch predictor has learned costs
  about the same as a direct call that is not inlined: a few ns at most. A `poll(2)` syscall costs
  microseconds. These are textbook magnitudes, not measurements on this machine.

`ruse bench sched_latency` was not run.

**Per loop pass**, `app/session/event_loop.rs` calls the platform 8-9 times and makes 2-4 syscalls [read]:

| Call | Line | Kind |
| --- | --- | --- |
| `signals::pending` | :235 | atomic |
| `signals::take_stop_request` | :241 | atomic |
| `Osc52Out::flush_to` | :249 | |
| `ct_terminal::size` | :252 | ioctl, every pass; again per paint at `:634` |
| `events::expire_due` | :254 | |
| `hold_for(…, breakcheck::tty_ready)` | :259-265 → `:953` | already an indirect call through `fn() -> bool` |
| `events::set_profile` | :822 | |
| `events::next` | :835 | `poll` + `read` |
| the paint's `write` | | |

**The cost**:
- A `dyn` call costs about what a direct call that is not inlined costs, a few ns, and a syscall about 1000 times more [reasoned]. The `dyn` call's real cost is the inlining it prevents [reasoned].
- The idle p99 key-to-paint is 2.46-2.61 ms (`spec/perf-baseline.yaml:371-373`).
- Ten `dyn` calls per key add well under 1 µs, even at 10-50 ns a call, under 0.05 % of that [reasoned].
- A per-cell `dyn` (about 20 000 per 100x200 frame) would cost 20-60 µs, under 3 %. It is the wrong grain
  anyway: B encodes a frame in pure code and hands the platform one buffer.
- **Dyn versus generics is not a criterion. The grain is.**

### 7. What other editors do

**nvim 0.13.0** [read] (pin `16d7f01`):
- **Input** is a sans-IO decoder: `termkey_push_bytes` (`src/nvim/tui/input.c:857`), then `tk_getkeys`
  (`:441-445`).
- **Processes are a port with a tagged-union adapter.** `Proc` dispatches on `kProcTypeUv` or `kProcTypePty`
  to spawn (`src/nvim/event/proc.c:71-77`) and to stop (`:226-238`). The pty variant is ConPTY on Windows.
  The streams (`event/rstream.c`, `event/wstream.c`) run over a pipe, a socket or a pty alike.
- **The TUI is a client of the UI protocol** (`src/nvim/ui_client.c:174-180`: `tui_start`, then
  `ui_client_attach`). The TUI is one frontend behind a protocol. This is the GUI's and remote's seam, not
  the OS's.
- **Terminal families** are both code branches and data:
  - `patch_terminfo_bugs` (`src/nvim/tui/tui.c:2202`) has 18 family booleans and 25 `if (`.
    `augment_terminfo` (`:2461`) has 15 more. Some cite only an issue number, for example `// #9364` at
    `:2409`.
  - `src/nvim/tui/terminfo_builtin.h` is generated data: 16 built-in entries (ansi, ghostty, iterm, linux,
    putty, rxvt, screen, st, tmux, vte, xterm, win32con, conemu, …).

**Emacs 31.1** [read] (pin `a360712`):
- `lisp/term/` has 32 per-family files; `tmux.el` (25 lines) inherits `xterm.el` (1410 lines).
- Input decode is a table: `xterm-function-map` (`lisp/term/xterm.el:252`).
- Capabilities are a list, probed when the value is `check`: `xterm-extra-capabilities` (`:40`, `:987-1008`).

**zed's GPUI** [memory]:
- Tests run on a `TestPlatform` with a deterministic `TestDispatcher` seeded per run. It interleaves tasks in
  a seeded random order and can replay a failing seed.
- This is the strongest known answer to class (e). Adopting it would mean every background task runs through
  an executor ruse controls. Today they are threads and pumps (RFC-0038). That is a different and larger
  RFC.
- Not adopted here. The (e) count (7 of 72) does not pay for it yet; § Re-evaluation names the trigger.

**Summary.** All three keep decoding free of IO. nvim puts processes and streams behind ports, and uses
both branches and generated data for terminal families. Emacs uses data and small per-family modules. zed
puts the whole platform behind a test double, including its scheduler. These are evidence, not authority
(D-088).

## Decision criteria (fixed before the options)

| Id | Criterion |
| --- | --- |
| K1 | **Prevention by class**, over H + O (a 35, b 10, c 3, d 3, e 7): what the option prevents by construction or detects before release. |
| K2 | **Upper-layer test speed and fidelity**: an upper-layer behaviour test runs in-process, with no PTY or child process, and sees what the real platform delivers. Today 127 such tests and 63 persist tests run on a PTY (§ 1). |
| K3 | **Migration size**: files, sites and PRs, and whether each slice ships value alone. |
| K4 | **Hot-path cost** (§ 6). |
| K5 | **Remote**: the agent runs OS effects on another host (RFC-0006, F-017; deferred by D-039). The client must not fork semantics. Today `remote/agent.rs:120-137` writes with `std::fs::write` (no temp, no rename, no fsync). A local save is `persist::atomic::save` (`persist/atomic/mod.rs:240`, PERSIST-006). Filed as #2845. |
| K6 | **The parked GUI frontend** (D-039). |
| K7 | **The plugin API** (deferred, D-004, D-039). |
| K8 | **Both input profiles** (Vim/Native and Emacs): one decoder, profile-scoped deadlines (RFC-0030 R3). |
| K9 | **DR-\* fit**: XPLAT-001, -003, -006; TUX-001..004; TRUST-003; DET-001, -002; PERSIST-006; CONTRIB-002; SCHED-002; MULTI-005; RIR-001, -002. |
| K10 | **Reversibility.** |

## Options

### A′. Ports and adapters everywhere (the fair version)

Round 1 assessed a strawman: fakes that skip the decoder. The fair version keeps what makes adapters work.

**Shape.**
- A port for every effect:
  - `TtyBytes`, at the byte grain: read, poll, size;
  - `TermOut`;
  - `Signals`, `Waker`, `Clock`;
  - `ChildStreams`, `Pty`, `Fs`, `Clipboard`.
- Each port has a real adapter and fakes. The fakes are **fed tty recordings** where bytes flow, and
  **inject faults** where a peer can stall, flood or lie.
- Real-adapter conformance suites are kept, on both OSes.
- `Session` holds a `Platform` bundle: generic, or `Box<dyn …>` per port.
- **In pattern terms:** an Adapter/Port on every seam, plus Null Object (headless and dumb), and a
  recorder tool.

**Assessment.**
- **K1, prevention.**
  - (b): the byte-grain `TtyBytes` fed by recordings catches decoder and consumer bugs alike (§ 5).
  - (a), hostile peer: fault-injecting fakes catch them.
  - (a), wrong syscall, and (c): the conformance suites catch them.
  - (d): recordings catch them.
  - (e): `Waker` and `Signals` fakes do not reproduce races. Only a deterministic scheduler would (§ 7).
  - **On (a)-(d), A′ prevents as much as B.**
- **K2, upper-layer tests.** Fast and faithful, the same as B.
- **K3, migration size.** B plus four ports B does not take:
  - `Signals`: 11 references in `app`, `sched` and `ui`.
  - `Waker`: `sched`.
  - `Clock`: 32 files.
  - `TermOut`: 13 `crossterm::style` files and the painter.
  - [reasoned] 10-14 PRs against B's 8-11.
- **K4, hot path.** Negligible.
- **K5, remote.** As B. The extra ports are local by nature: the TUI's signals, waker and output are on the
  user's host.
- **K6, GUI.** `TermOut` is terminal-shaped; a GUI does not use it. The GUI needs #958 and a render IR.
- **K7, plugins.** As B.
- **K8, profiles.** Neutral.
- **K9, DRs.** XPLAT-003 ("signal semantics abstracted") is met by the `Signals` port.
- **K10, reversibility.** Each port is narrow; undoing one is a revert of its slice.

**What a `Signals` or `Waker` port would have caught.** The (a) and (e) bugs there are #857, #1793, #1905,
#2220 and #2288. All of them are in the real handler or in the wait's structure. A fake `Signals` delivers a
signal the way its author believes it arrives, and the bugs were where that belief was wrong:
- a SIGWINCH swallowing readiness (#2288);
- a disposition left from startup (#1905).

[reasoned] The fake adds a seam that tests the *loop's response* to a signal. Today
`signals::pending`/`take_stop_request` (`event_loop.rs:235`, `:241`) are flags the loop polls, which a test
can already set.

### B. A sans-IO protocol core, ports at the byte grain, and Adapters where they earn it

**Shape.**
1. **The terminal protocol core** is a State machine: bytes to events, state to bytes, no IO and no clock.
   - **Decode** exists (RFC-0030). Its reply side (`Queries`, `pop_reply`) is staged for RFC-0030 slice 2b
     (#2680).
   - **Negotiation** is a state machine: env hints and probe replies in, the ledger out. `caps/detect.rs:37`
     is already "pure in its inputs".
   - **Encode**: mode push and pop, the SGR writer (RFC-0031, #1868) and the restore record
     (`caps::sequences::exit`, used at `guard.rs:142`, already pure).
2. **Table-driven profiles.** Terminal-family facts that probes cannot learn are rows, each citing a
   recording (R2). The branches at `caps/mod.rs:42-64` become rows. A difference that normalisation can
   erase stays in the decoder, for example the 65-versus-97 fold (`vendored.rs:771-786`).
3. **A startup Factory.** One `platform::factory` replaces three selectors and returns the session's platform
   value:
   - the reader (`events.rs:67-78`);
   - the caps (`detect.rs:12`);
   - the clipboard tool (`clipboard.rs:148`; #874 was a bug in this selector).
4. **Ports at the byte grain.** `TtyBytes` has three implementations:
   - the real tty (`reader/`, `tty.rs`);
   - a tty recording, made by the recorder tool `tools/tty_record` (it runs inside the target terminal);
   - a fault-injecting fake: split reads, stalls mid-sequence, EOF, EIO.
   
   Headless gains `feed_bytes`, which goes through the real `Decoder`. `parse_keys` becomes notation →
   legacy bytes → `Decoder`, so every Headless key goes through the decoder (Q6).
   - **The key boundary.** The decoder holds a lone ESC until the deadline (`decode/mod.rs:1-9`, `expire` at
     `:307`). An `ESC` followed by more bytes decodes as Alt (`vendored.rs:134-156`). Feeding `<Esc>j` as one
     byte run would therefore give `Alt-j`.
   - So the notation path feeds **each notation key's bytes, then calls `expire()`**, and never splits inside
     one key: `<M-x>` is `ESC x`, fed together.
   - `feed_bytes` takes its boundaries from a recording's read lines and timestamps. It calls `expire()`
     where the next read is later than the profile's deadline, as the replay probe does (§ 5).
5. **Adapters on effects that meet the port rule** (R4). The rule is: *a second implementation exists or is
   planned, **or** upper code must survive a hostile or faulty peer.*
   - `Fs`: local, the agent, and an in-memory fake with faults (ENOSPC, EXDEV, a failing fsync, special
     files).
   - `ChildStreams`: a local child, the agent, and a scripted fake that never reads, never replies or
     floods.
   - `Pty`: Unix, ConPTY, the agent, and a fake that floods or never reads.
   - `Clipboard`: exists; it gains a fake that stalls.
   - `Clock`: a session clock for the deadlines and idle timers, with real and manual implementations (Q5).
6. **Everything else is Composition.** A contained function under `src/platform/`: signals, the waker, pid
   liveness, xattrs, fsync. The pty availability becomes a capability value, not a `cfg` gate.
7. **INV-PORT-CONFORM.** Every Adapter's conformance suite runs against the real adapter on macOS and Linux.
   Every fake passes it with its faults off. Its fault cases run on the real adapter where the OS can
   produce them.

**In pattern terms:** a State machine plus Table-driven profiles plus a Factory for the protocol; an
Adapter/Port at the byte grain, with recordings, Null Object and fault-injecting fakes; Adapters on five
effects; Composition, Observer and RAII guard elsewhere.

**Assessment.**
- **K1, prevention.**
  - (b): one decoder, recordings replayed at the decoder and through byte-fed Headless (§ 5).
  - (a), hostile peer: the 12 issues map to `ChildStreams` (#854, #1923, #1930, #2528), `Pty` (#770, #771,
    #1775, #1805), `Fs` (#869, #1931), `Clipboard` (#1735) and the agent link (#1919, through
    `ChildStreams`). Each gets a fault-fake case.
  - (a), wrong syscall, and (c): choke points plus conformance suites on both OSes.
  - (d): recordings and rows.
  - (e): as today.
- **K2, upper-layer tests.** Headless with `Fs`, `ChildStreams`, `MemClipboard` and a manual clock closes
  the gaps that force behaviour tests onto a PTY (`headless.rs:11-22`). [reasoned] Most of the 127 upper
  tests and the behaviour part of the 63 persist tests can move. The PTY suite then shrinks toward the
  platform's own tests. Of the 14 flake issues, only the 3-5 upper-layer PTY ones are of a kind B removes.
- **K3, migration size.** [reasoned] 8-11 PRs (§ Slices).
- **K4, hot path.** Negligible. The per-pass ioctl goes: the size arrives as a `TtyBytes` event.
- **K5, remote.** The agent calls the same `platform::fs` on its host. The client's `Fs` and `ChildStreams`
  pick local or agent. Decode is always local.
- **K6, GUI.** The protocol core is TUI-only by design. A GUI reuses the OS Adapters and needs #958 plus a
  render IR, like nvim's UI-protocol client (§ 7). B makes neither harder, and S3 moves the crossterm types
  to the edge.
- **K7, plugins.** `ChildStreams` and `Fs` are where a capability check on a plugin's effect would sit
  (TRUST-001, -002).
- **K8, profiles.** One decoder. Recordings are replayed under both readers' deadline kinds, as
  `differential.rs` does.
- **K9, DRs.**
  - XPLAT-001: the rows plus a contained `platform/`.
  - XPLAT-003: signals are contained functions with a conformance suite; see D-098 (`spec/DECISIONS.md`) for why that
    meets it.
  - XPLAT-006: the capability value.
  - DET-002: recordings are replayable inputs.
  - PERSIST-006: covers the agent too.
  - CONTRIB-002: the ratchet.
- **K10, reversibility.** Medium-low. Recordings and replays are additive, the moves are reverts, and each
  port is narrow.

### C. `cfg` modules with no traits

**Shape.** Every `cfg`, `libc` and `std::os::unix` site moves into `src/platform/*` as a plain function.
There are no ports and no fakes. **In pattern terms:** Composition only.

**Assessment.**
- **K1, prevention.** (c) is contained. (a) is helped only by choke points. Neither (b) nor hostile peers
  are helped.
- **K2, upper-layer tests.** Unchanged: 127 upper-layer tests stay on a PTY.
- **K3, migration size.** 46 files and about 315 sites, in 3-5 PRs.
- **K5, remote.** No help; the agent would get a seam ad hoc.
- **K9, DRs.** XPLAT-006 is not met.
- **K10, reversibility.** Easy.

### D. Status quo

**Assessment.**
- **K1, prevention.** Today's mix: the pure decoder, vttest-vs-nvim for the grid, INV-CHILD, the PTY suite,
  and hand-written byte literals.
- **K2, upper-layer tests.** A hand-built Headless fake, plus PTY tests with their flakes.
- **K3, migration size.** 0.
- **The cost of standing still.**
  - The census grows (46 files today; the trend was not measured).
  - Family branches drift: `caps/mod.rs:38-41` still says crossterm "cannot decode" `CSI 27`, which the
    vendored decoder now decodes.
  - The remote fs semantics stay forked (#2845).

### Comparison

| | A′ ports everywhere (fair) | **B** | C cfg modules | D status quo |
| --- | --- | --- | --- | --- |
| K1 b semantic (10 H+O; G 25) | byte-fed: yes | **byte-fed: yes** | no | partly |
| K1 a hostile peer (12) | fault fakes | **fault fakes** | no | PTY tests |
| K1 a wrong syscall (23) and c (3) | conformance on both OSes | **conformance on both OSes** | containment | `rust-macos` |
| K1 d (3) | recordings | **recordings + rows** | no | literals |
| K1 e (7) | no (fakes have no race) | as today | as today | as today |
| K2 upper-layer tests | fast, faithful | **fast, faithful** | PTY | PTY + hand fake |
| K3 migration | 10-14 PRs | 8-11 PRs | 3-5 PRs | 0 |
| K4 hot path | negligible | negligible; one ioctl per pass removed | none | — |
| K5 remote | yes | yes | no | forked |
| K6 GUI | `TermOut` unused by a GUI | neutral | none | — |
| K9 XPLAT-003 | port | contained + conformance | contained | partial |
| K10 reversibility | medium | medium-low | easy | — |

**The honest A′ vs B difference** is four ports: `Signals`, `Waker`, `Clock` and `TermOut`.
- **Clock**: B takes it, as a session clock (Q5).
- **Size**: B takes it inside `TtyBytes`.
- **Signals and Waker**: B does not take them. They have one implementation per host, and their bugs were in
  the real handler or the wait's structure (A′'s assessment). The loop already reads them as flags a test
  can set.
- **TermOut**: no new port for the output sink; it stays a `Write` (already a port), with a stalled-tty lifecycle case. The encoder writes one buffer to a `Write` (a `Stdout` in the binary, a
  `Vec<u8>` in tests). Rule (2) still applies, because a paused tmux pane or ssh backpressure is a peer that
  can stall the sink.
  - **No stall bug is on file.** No issue in the 72 is a stalled tty write. #1997 (idle writes) is a
    different bug.
  - **nvim blocks too.** It writes with `uv_write` and then runs its private write loop until the write
    completes (`src/nvim/tui/tui.c:2688-2692`, the loop made at `:613`) [read]. Its editor core, however,
    runs in another process, behind the UI protocol (`ui_client.c:174-180`). In ruse, one process means a
    stalled sink stalls the loop.
  - **B accepts the stall for the screen.** The user cannot see output while the terminal is paused anyway.
    It does not accept a stall that loses work or never exits. That is the stalled-tty lifecycle case (#2851, unverified today), a real PTY test in
    `tests/lifecycle` (R4 row "output sink", slice S3):
    - **Setup.** The test spawns the real binary, so no fake can be injected. The harness stops draining the
      pty master until the pty buffer fills, then sends SIGTERM or SIGHUP.
    - **Requirement 1.** The journal file exists within the watchdog's `GRACE` (1 s, `signals.rs:32`) plus a
      margin.
    - **Requirement 2.** The process exits within N s. So the watchdog's terminal-restore write must be
      bounded or non-blocking.
    - **Why it can fail today** [reasoned, unverified]. The handlers use `SA_RESTART` (`signals.rs:139`),
      so the loop's blocked `write` is restarted and never sees the flag. The watchdog journals first
      (`signals.rs:7-8`), but its restore goes to the same stalled tty and could block forever.

Everything else in A′ is in B.

## Pattern map

**Vocabulary** (one meaning each in this RFC):

| Pattern | Meaning here |
| --- | --- |
| **Adapter/Port** | a trait the upper layer calls, with ≥ 2 implementations (real adapters, fakes) |
| **Strategy** | interchangeable behaviour chosen per session or per call, behind one interface or enum |
| **Factory** | the one startup place that picks implementations from the environment and caps |
| **Composition** | a functional core with an imperative shell: pure code decides, a thin shell does the IO |
| **State machine (sans-IO)** | bytes or events in, events or bytes out; no IO, no clock, bounded state |
| **Table-driven profile** | per-family facts as data rows, read by code with no per-family branch |
| **Decorator** | a wrapper with the same interface that adds behaviour. Not used in B: the recorder is a separate tool, not an in-process tee (R3) |
| **Null Object** | an implementation that does nothing, safely (no clipboard, dumb terminal, headless) |
| **Observer** | many producers signal one consumer without knowing it (the waker, event fan-in) |
| **RAII guard** | a value whose `Drop` undoes its constructor on every exit path |

**Per module or seam.** "Today" cites code at the measured commit; "New" is what B adds.

| Module / seam | Pattern(s) | Why this combination | Today | New in B |
| --- | --- | --- | --- | --- |
| `platform/terminal/decode` | **State machine** | 9 of 23 H bugs are (b); a pure decoder is replayable and fuzzable (`decode/mod.rs:1-9`); its split-invariance fixed the #2627 class [replayed] | yes (RFC-0030) | the recording replay (R3) |
| `platform/terminal/caps` (`detect`, `ledger`, `sequences`) | **State machine** (negotiation) + **Table-driven profile** (the key encoding is ledger data the decoder reads, not a Strategy) | the (d) bugs #1004, #830, #2752; the `if` chains (`caps/mod.rs:42-64`) drifted (`:38-41`); the probe is "pure in its inputs" (`detect.rs:37`) | half-pure; branches | `negotiate.rs`, `profiles.rs` (R2) |
| startup selection (`events::choose`, `detect_capabilities`, `SystemClipboard::detect`) | **Factory** | three ad hoc selectors (`events.rs:67-78`, `detect.rs:12`, `clipboard.rs:148`); #874 was a selector bug | 3 selectors | one `platform::factory` with a tested choice table (S2) |
| tty input (`reader/`, `tty.rs`) | **Adapter/Port** `TtyBytes` (real, recording, faulty) + **Composition** around the decoder + **Observer** (the wake and winch pipes, `reader/mod.rs:44-60`) | the (a) bugs at the tty (#2525, #2633) need a faulty fake; the consumer (b) bugs need recorded bytes in Headless (§ 5) | IO only, no port | the port (S1) |
| `platform/terminal/events` | **Strategy** (ruse or crossterm reader, `events.rs:15-18`) | RFC-0030's rollback switch (C8) | until #2765 | none; one implementation after #2765 |
| `platform/terminal/guard` (`TermGuard`) | **RAII guard** + **Composition** (pure restore bytes, `guard.rs:142`) | the restore-path bugs #786, #857, #866, #2527; one owner; `Drop` at `guard.rs:407` | yes | the bytes move into `encode/` (S3) |
| `platform/pty` + `vterm/buffer` | **Adapter/Port** (`Pty`, `pty/mod.rs:154`) + **RAII guard** + a fault fake | ConPTY and the agent are planned; #770, #1805, #1738 and #2507 were in the real path, and #770 and #1805 are hostile-peer bugs | port, one impl | widened port, fault fake, conformance |
| `platform/child`, `platform/shell` | **Composition** (a pure `Spec`, `child/spec.rs:199`) + **Adapter/Port** `ChildStreams` + a scripted fake | INV-CHILD prevents #1796, #1819 and #1837; the hostile-peer bugs #854, #1923, #1930 and #2528 need a fake that never reads or replies | choke point, no port | `ChildStreams` (S4) |
| `platform/signals` | **Observer** (flags the loop polls, `event_loop.rs:235`, `:241`; pipes via `signals.rs:92`) + **Composition** | one implementation per host; its bugs #1793 and #857 are in the real handler | yes | contained; no port |
| the waker (`sched::Waker`, `sched/mod.rs:115`; `Pump::wake`, `:186`) | **Observer** | the (e) bugs #2220 and #2288 were fixed by structure, not an interface | yes | — |
| the session clock | **Adapter/Port** `Clock` (real, manual) | 32 files call `Instant::now`; the flakes #2297, #2507 and #2533; the deadline (RFC-0030 R3) | none | Q5 (S4) |
| persist fs (`atomic/`, `journal/owner.rs`) | **Adapter/Port** `Fs` + **Composition** (a pure save plan) + a fault fake | 152 sites; the remote fork (#2845); #864, #865, #935 and #936 are in the real adapter; #869 and #1931 are hostile files | inline `libc` | `platform::fs` + `Fs` (S4) |
| the clipboard (`crates/core/src/register/clipboard.rs:20`) | **Adapter/Port** + **Null Object** (`NoClipboard`) + **Strategy** (tool, OSC 52, none; chosen by the Factory) | already the model port | yes | conformance (#1735, #1736) |
| `remote/transport` | **Factory** (`local_command`, `ssh_command`, `transport.rs:21`, `:34`) | every transport is a child whose stdio is the wire | yes | — |
| the remote agent's fs (`remote/agent.rs:83-160`) | **Adapter** (the agent side of `Fs`) | today it is a second save (`agent.rs:120-137`), #2845 | separate | calls `platform::fs` |
| `vterm/grid` | **State machine** | 25 (b); 9 of them found by vttest-vs-nvim replay | yes | — |
| Headless (`headless.rs:83`) | **Null Object** (no file, journal, clipboard or LSP, `headless.rs:11-22`) + a hand-built key fake (`headless.rs:778-905`) | the #603 and #681 lesson; it becomes byte-fed through the real decoder, with the port fakes | hand fake | `feed_bytes`; `Fs`, `ChildStreams` and clock fakes (S1, S4) |
| the GUI frontend (parked, D-039) | **Adapter** behind an owned key vocabulary (#958) and a render IR (RIR-001, -002), like nvim's UI client (`ui_client.c:174-180`) | its seam is input and render, not the OS | — | out of scope |
| a dumb terminal (`TERM=dumb`, #1011) | **Null Object** (a row with every capability off) + **Table-driven profile** | a row, not branches | branches | a row (S2) |
| tty recording (`tools/tty_record`) | a **recorder tool** run inside the target terminal (not a Decorator of `TtyBytes`) | an in-process tee would record what users type; a separate tool records only its scripted keys | a probe script | S1 |

**What patterns do not buy.** A pattern organises seams: where a bug can live, and what can be swapped. It
does not verify. #772 would have passed through any Adapter, Strategy or Factory unchanged, and #1914 through
a perfect `Pty` port. Two things verify:
- replay of tty recordings, at the decoder and through byte-fed Headless;
- conformance suites run against the real adapters on each CI OS, and against the fakes.

**Each pattern's test strategy** (INV-PORT-CONFORM):

| Pattern | Test strategy | Example |
| --- | --- | --- |
| Adapter/Port | one conformance suite run against the real adapter on macOS and Linux; every fake passes it with its faults off; its fault cases run on the real adapter where the OS can produce them | `Fs`: today's `tests/persist/fs_faults.rs` and `crash_recovery.rs` against `platform::fs`, the agent and the in-memory fake |
| State machine | recording replay (whole and at every split) + proptest (split-invariance, bounded state) + fuzzing; optionally a differential decode against nvim's termkey as a no-terminal oracle | `decode/tests/{differential,props}.rs`, `tty_decode` fuzzing, vttest-vs-nvim |
| Table-driven profile | every row's recording ids exist, and replaying them supports the row | `profiles.rs` test (S2) |
| Factory | a test of its choice table: each (env, caps reply) row gives the expected implementations | `events::choose`'s cases; the `TERM`/`COLORTERM` matrix (`detect.rs:238-420`) |
| Recorder tool | a recording round trip: record on a pty with known bytes, replay, get the same events | `tools/tty_record` self-test (S1) |
| Strategy | the same behaviour suite for each strategy | the PTY suite under `RUSE_INPUT=crossterm` (#2711) until #2765 |
| Null Object | upholds the port's contract with no effect | `NoClipboard`; Headless `:w` → `E32` |
| Observer | a collision test: nothing is lost when producer and consumer race | the INV-WAKE collision (`event_loop.rs:848-880`) |
| RAII guard | every exit path restores: drop, panic, signal, suspend, a failed enter | `guard.rs` unwind (#786), `tests/lifecycle/*` |
| Composition | the core gets unit tests and proptests; the shell gets its Adapter's or module's conformance suite | `child::Spec` tests + INV-CHILD canaries |

## Recommendation

**B**, which absorbs the fair parts of A′: **a sans-IO core, ports at the byte grain, and fault-injecting
fakes.**

**The main evidence:**
1. **Plumbing is the largest class** (35 of 72). Its two kinds need opposite tools.
   - Hostile peers (12) need fault-injecting fakes behind a port.
   - Wrong syscalls and flags need the real adapter's conformance suite. A fake cannot have them (#1914).
2. **Semantic bugs live in the decoder and in its consumers.** Replay at the decoder caught #772 and #2627
   [replayed], but not #603 or #681. A byte-grain port that feeds recordings through Headless would catch
   all four (§ 5) [reasoned for #603 and #681].
3. **Pure state machines test well.** `vterm/grid` is replayable, and 9 of its 25 (b) bugs were found by
   replay.
4. **Ports pay where a second implementation exists.** The remote fs semantics have already forked (#2845).
5. **Dyn costs nothing at the right grain** (§ 6). Scope is decided by need.

**Answer to the maintainer** ("adapter가 최선의 선택일까?", is an adapter the best choice?):
- **Yes at the byte grain and at every peer that can misbehave.** That is the adapter instinct, kept, with
  fakes that are recordings or that inject faults.
- **No new port for signals and the waker.** They have one implementation each, and their bugs live in the
  real code.
- **No new port for the output sink;** it stays a `Write` (already a port), with a stalled-tty lifecycle case (#2851).
- **In pattern terms, the answer is a combination per seam** ("여러개 복합적으로", several combined):
  - State machine + Table-driven profile + Factory for the protocol;
  - Adapter + Null Object + recordings + fault fakes at the byte grain and the five effects;
  - Composition elsewhere.

## Reference-level explanation

### R1. The terminal protocol core (sans-IO)

- **Where.** `apps/tui/src/platform/terminal/`:
  - `decode/` (exists);
  - `negotiate.rs`, the pure part of `caps/detect.rs`;
  - `encode/` (S3), absorbing `caps/sequences.rs`.

  `reader/` and `tty.rs` keep the IO, behind `TtyBytes`.
- **INV-PROTOCOL-PURE** (new): "The code that turns terminal bytes into events, events and state into
  terminal bytes, and replies into capabilities holds no IO, no clock and no global state; its state is
  bounded."
  - `decode/` meets it today.
  - `caps/detect.rs` meets it apart from `env()` and the probe source, which move to the Factory.
  - The restore bytes are already pure (`guard.rs:142` → `caps::sequences::exit(&ledger)`).
- **Enforcement.** A forbidden edge in `spec/architecture.yaml`. `from: terminal-protocol` covers
  `decode/**`, `negotiate.rs` and `encode/**`. It forbids:
  - `std::(fs|net|process|io::(stdin|stdout|stderr))`;
  - `std::time::(Instant|SystemTime)`;
  - `libc::`;
  - `crate::platform::terminal::(tty|reader|events)`.

### R2. Family profiles as data

```rust
// illustrative
pub(crate) struct Profile {
    pub id: &'static str,                 // "tmux", "kitty", "apple-terminal", "vte", "xterm", "dumb"
    pub matches: Signal,                  // Term("tmux*") | TermProgram(..) | Env("TMUX") | Xtversion(..)
    pub facts: &'static [(Capability, CapValue)],
    pub recordings: &'static [&'static str],
}
```

- A row is a hint (`Source::EnvHint`). A probe reply outranks it, and a user override outranks both
  (INV-CAP-DEGRADE, `ledger.rs:87-121`).
- What normalisation erases stays in the decoder: the modifyOtherKeys fold, kitty's base key versus xterm's
  shifted key, and legacy C0 punctuation. A profile holds only what ruse must *send* and what bytes cannot
  tell: widths, image limits, passthrough.

### R3. Tty recordings

- **Where.** `apps/tui/tests/fixtures/tty/<family>/<id>.rec`, text.
- **Format, version 1** (illustrative). It is a multi-step dialogue that keeps read boundaries and timing,
  with segments per key:

```text
format: ruse-tty-rec 1
terminal: tmux 3.8a                         # name + version (XTVERSION reply when one came)
outer: Apple Terminal 2.15                  # what tmux ran in, if relevant
os: macOS 27.2
env: { TERM: tmux-256color, TMUX: set }
config: { extended-keys: on, extended-keys-format: csi-u }
pins: tmux 3.8a                             # the matrix pin this recording satisfies (R6)
recorded: 2026-12-27 tools/tty_record/record.py <rev>
--- steps (ms since start; > = ruse wrote, < = one read(2) the terminal delivered, @ = a key the recorder pressed)
0    > 1b 5b 3e 34 3b 32 6d                 # CSI > 4 ; 2 m
3    > 1b 5b 63                             # DA1
9    < 1b 5b 3f 36 32 3b 34 63              # reply
700  @ <C-h>
706  < 1b 5b 31 30 34 3b 35 75
913  @ <C-S-a>
934  < 1b 5b 39 37 3b 36 75
--- output (optional): written bytes, then the caret report (CPR) the terminal gave
w 61 cc 81 1b 5b 36 6e   < 1b 5b 31 3b 32 52
--- expect: per @ step, in Vim notation (independent of crossterm types, #958); a known divergence is declared
<C-h> <C-S-a>
```

- **Recorder.** `tools/tty_record/record.py` generalises `probe_tmux_extkeys.sh` and `dump_tty.py`.
  - A small raw-mode reader runs inside the target terminal and writes each read with its time. It is a
    separate tool, not a tee inside ruse.
  - Keys are pressed by the terminal's own scripting where it exists:
    - tmux `send-keys`;
    - kitty `kitten @ send-key` (not `send-text`, which bypasses key encoding);
    - xterm via `xdotool`;
    - Apple Terminal via AppleScript.
    
    Otherwise a person types a printed list.
  - It records only its scripted keys.
- **Replay.** `platform/terminal/decode/tests/recordings.rs`:
  - at the decoder: whole, at every split, under both deadline kinds;
  - through Headless's `feed_bytes`, asserting at the key and, for named consumer cases, at the command.
  - Pure, on both CI OSes.
- **Coverage check.** Every mode that `caps::sequences` (later `encode/`) can send has at least one
  recording with a reply to it, from at least one family that supports it.

### R4. OS effects and the port rule

**The port rule.** An effect gets an Adapter/Port when **(1)** a second implementation exists or is planned,
**or (2)** upper code must survive a hostile or faulty peer (stalls, floods, never-reading, never-replying,
special files). Under (2), the fake injects the fault. Every other effect is a contained function.

| Effect | Form | Rule | Real adapter(s) | Fakes | Conformance suite (real, both OSes; every fake with faults off) |
| --- | --- | --- | --- | --- | --- |
| tty input bytes | **`TtyBytes`** | 1 (recordings) + 2 (split, stall, EOF) | `reader/`, `tty.rs` | recording; faulty | #2525 stall, #2627 split, EOF/EIO (C5 of RFC-0030), #2633 the tty fd |
| fs | **`Fs`** | 1 (agent) + 2 (FIFO, special files) | `platform::fs`; `remote::AgentFs` | in-memory with faults | `tests/persist/fs_faults.rs` + `crash_recovery.rs`; #864, #865, #869, #935, #936, #1931 |
| child streams | **`ChildStreams`** | 1 (agent) + 2 (never reads, never replies, floods) | `platform::child` (INV-CHILD); agent | scripted | #854, #1796, #1819, #1837, #1923, #1930, #2528, #2737; #1919 for the agent link |
| pty | **`Pty`** (widened) | 1 (ConPTY, agent) + 2 (flood, never reads) | `UnixPty` | flooding; non-reading | #770, #771, #1805, #1914 |
| clipboard | **`Clipboard`** (exists) | 1 + 2 (a tool that stalls) | `SystemClipboard`, `Osc52Out` | `MemClipboard`; stalling | #1735, #1736, #874 |
| session clock | **`Clock`** (Q5) | 2 (timing flakes) | `Instant` | manual | deadlines, idle timers |
| output sink | `Write` (already a port; no new one) | 2 (a paused pane or ssh backpressure stalls it) | `Stdout` | `Vec<u8>` (tests) | the stalled-tty lifecycle case (#2851): a real PTY test, slice S3 |
| signals, waker, size | functions (signals, waker); size is a `TtyBytes` event | neither | — | — | `tests/lifecycle/*` |
| pid liveness, xattr, fsync | functions in `src/platform/{process,fs}/` | neither, alone | — | — | macOS and Linux probes |

**The pty capability.** `platform::pty::available()`, and `Option<Terminals>` in the session, replace the 62
`cfg` gates.

### R5. Enforcement: the `arch deps` rule `platform_containment`

The rule, in `spec/architecture.yaml`, is read by `tools/rusekit/arch/source_scan.py`:

```yaml
platform_containment:
  paths: ["apps/tui/src/**/*.rs"]
  allow: ["apps/tui/src/platform/**"]
  forbid: ['cfg!?\s*\(\s*(not\s*\(\s*)?(any\s*\(|all\s*\()?\s*(unix|windows|target_os|target_family)',
           '\blibc::', '\bnix::', 'std::os::(unix|fd)\b',
           'crossterm::(terminal|cursor|execute|queue|tty)\b', '\bct_terminal::']
  ceilings: { <file>: <count>, … }   # generated from today's census; only ever lowered
```

**Semantics.**
- **Errors:** a count above its ceiling, or a hit in a file with no row.
- **Notes:** a count below its ceiling. `arch deps --tighten` rewrites the row.
- Test code is blanked, as `source_scan.blank_test_items` does.
- This is RFC-0054 R5's shape.
- `crossterm::style` is a separate rule, owned by S3.

**Today's rows** [measured]. The crossterm patterns add rows for `ui/render/{flush,caret,mod}.rs`,
`ui/recovery.rs` and `app/session/{mod,event_loop}.rs` when the rule lands.

| File (non-test code) | cfg | libc | std::os | Ceiling |
| --- | --- | --- | --- | --- |
| `persist/atomic/reason.rs` | 2 | 28 | 0 | 30 |
| `persist/atomic/mod.rs` | 14 | 7 | 5 | 26 |
| `persist/atomic/xattr.rs` | 10 | 13 | 2 | 25 |
| `lsp/client.rs` | 21 | 0 | 1 | 22 |
| `app/session/frame/gather.rs` | 18 | 0 | 0 | 18 |
| `persist/journal/owner.rs` | 6 | 11 | 0 | 17 |
| `app/session/emacs_files/memory.rs` | 4 | 11 | 0 | 15 |
| `app/session/event_loop.rs` | 4 | 8 | 0 | 12 |
| `persist/backup.rs` | 7 | 1 | 4 | 12 |
| `persist/mod.rs` | 2 | 6 | 3 | 11 |
| `app/session/ex_line/exec/shell.rs` | 8 | 0 | 1 | 9 |
| `app/session/mod.rs` | 8 | 0 | 0 | 8 |
| `config/trust.rs` | 4 | 1 | 3 | 8 |
| `persist/disk.rs` | 6 | 0 | 2 | 8 |
| `persist/journal/naming.rs` | 5 | 1 | 2 | 8 |
| `lsp/mod.rs` | 4 | 0 | 2 | 6 |
| `observe/log.rs` | 3 | 1 | 2 | 6 |
| `persist/atomic/temp.rs` | 4 | 0 | 2 | 6 |
| `ui/render/mod.rs` | 5 | 0 | 0 | 5 |
| `app/session/ex_line/exec/files.rs` | 2 | 2 | 1 | 5 |
| `persist/journal/mod.rs` | 2 | 1 | 2 | 5 |
| `app/session/keys/route.rs` | 4 | 0 | 0 | 4 |
| `sched/mod.rs` | 4 | 0 | 0 | 4 |
| `persist/journal/clock.rs` | 1 | 3 | 0 | 4 |
| `ui/render/window.rs` | 3 | 0 | 0 | 3 |
| `ui/image/files.rs` | 1 | 1 | 1 | 3 |
| `app/lsp_coordinator/resource_ops/mod.rs` | 2 | 0 | 1 | 3 |
| `lsp/process.rs` | 3 | 0 | 0 | 3 |
| `remote/agent.rs` | 1 | 1 | 1 | 3 |
| `lib.rs` | 2 | 0 | 0 | 2 |
| `fuzz_entry.rs` | 2 | 0 | 0 | 2 |
| `ui/render/caret.rs` | 2 | 0 | 0 | 2 |
| `app/health.rs` | 2 | 0 | 0 | 2 |
| `app/session/lifecycle.rs` | 2 | 0 | 0 | 2 |
| `app/session/intercepts/mod.rs` | 2 | 0 | 0 | 2 |
| `app/session/frame/mod.rs` | 2 | 0 | 0 | 2 |
| `app/session/keys/mod.rs` | 2 | 0 | 0 | 2 |
| `vterm/mod.rs` | 2 | 0 | 0 | 2 |
| `app/cli.rs` | 1 | 0 | 0 | 1 |
| `app/session/escape.rs` | 1 | 0 | 0 | 1 |
| `app/session/nested.rs` | 1 | 0 | 0 | 1 |
| `app/session/ex_line/pipeline.rs` | 1 | 0 | 0 | 1 |
| `app/session/ex_line/exec/listings.rs` | 1 | 0 | 0 | 1 |
| `input/complete.rs` | 1 | 0 | 0 | 1 |
| `vterm/buffer/mod.rs` | 1 | 0 | 0 | 1 |
| `vterm/grid/mod.rs` | 1 | 0 | 0 | 1 |
| **46 files** | **184** | **96** | **35** | **315** |

### R6. The matrix's role

- **Record, do not gate.** The matrix is the list of environments the corpus must have a recording from.
- **Each terminal is pinned**, the way `spec/parity/upstreams.yaml` pins nvim and Emacs: `spec/tty-matrix.yaml`
  holds the version per family and OS.
- A replay test **warns** when a family's newest recording is older than its pin. It does not fail.

| Family | Config | macOS | Linux | Recordable here today |
| --- | --- | --- | --- | --- |
| xterm | legacy; modifyOtherKeys 2 | XQuartz `xterm` | xterm | not probed (`/opt/X11/bin/xterm` exists) |
| tmux | `extended-keys-format xterm` and `csi-u` | 3.8a | yes | **yes, recorded** (§ 5) |
| kitty | keyboard flags 1, 3 | yes | yes | no (not installed) |
| VTE | GNOME Terminal | — | yes | no |
| Apple Terminal | default | yes | — | the person types the list |
| dumb | `TERM=dumb`, no replies | yes | yes | yes |

- **Recording happens when:**
  - an issue names a family;
  - a PR changes what ruse *requests*;
  - a pin changes;
  - and once per minor release, by the maintainer.
- **CI** never records, and replays everything.
- **Gating** is unchanged: `rust-macos` for platform-sensitive paths (`docs/operations/github-workflow.md`
  §6). After S4 that list reduces toward `src/platform/**`.

## Reference Invariants

- **Depends on:** INV-WAKE, INV-TERM-RESTORE, INV-CHILD, INV-CAP-DEGRADE, INV-RENDER-PROFILE and
  INV-REMOTE-FIRST (deferred; K5 keeps the door open).
- **Introduces:**
  - **INV-PROTOCOL-PURE** (R1, rung C via the forbidden edge).
  - **INV-PLATFORM-CONTAIN** (R5, rung C with ceilings, ratcheted to 0).
  - **INV-PORT-CONFORM** (R4): every port has one conformance suite. It runs against its real adapter on each
    CI OS. Every fake passes it with its faults off. Its fault cases run on the real adapter where the OS can
    produce them. Rung T. Its text lands with S1 (`TtyBytes`, the first port).
  - INV-PROTOCOL-PURE's text lands with S2 (its forbidden edge); INV-PLATFORM-CONTAIN's with S0.

## Failure modes & Recovery

- **A recording goes stale.** The pin warning fires (R6). The old recording stays while ruse supports that
  version.
- **A profile row is wrong.** A probe outranks it, and a user override outranks both.
- **A fake passes where the real adapter fails.** INV-PORT-CONFORM runs the same suite on the real adapter,
  and every fake passes it with its faults off.
- **A fault fake is too kind.** Its fault cases also run on the real adapter where the OS can produce the
  fault: a full pipe, a FIFO, a child that ignores SIGHUP.
- **The ratchet blocks a needed site.** Put it in `platform/`, or raise the ceiling in the same PR with a
  reason, reviewed as an exemption (RFC-0049 R3).

## Security impact

- The agent's fs path comes under the local save rules (#2845, #1931).
- `ChildStreams` is the one place for the spawn policy (RFC-0035), local or remote.
- Recordings hold only scripted keys. The recorder is a separate tool, not a tee inside ruse, so it never
  sees a user's session. It refuses free typing and records no clipboard or OSC 52 content.
- TRUST-003 is unchanged.

## Performance impact

- **Per key:** nothing measurable (§ 6: a `dyn` call is a few ns, [reasoned]; the probe awaits a quiet run). The per-pass `size()` ioctl (`event_loop.rs:252`) is removed.
- **Per frame:** one buffer, built in pure code.
- **Tests:**
  - Replay is pure: about 200 recordings × every split point is about 40 000 decoder runs, under a second
    [reasoned].
  - Moving upper-layer tests off the PTY makes them faster and less flaky [reasoned].
- **To measure:** `ruse bench sched_latency` for S3 and S4, at load below 8.

## Compatibility & Migration

### Slices and what waits for them

The slices are filed under #2844 as #2870-#2874 (S0 #2870, S1 #2871, S2 #2872, S3 #2873, S4 #2874). They land as **bundle PRs per wave** (the maintainer: "PR 잦으면
너무 안좋으니깐 뭉치는건 어때? 한번에 올리자"; frequent PRs are bad, so bundle them and upload at once).
Pure moves and merge-gated changes stay in their own PRs.

| Slice | Content | Patterns | After | Milestone | PRs [reasoned] | Rollback |
| --- | --- | --- | --- | --- | --- | --- |
| **S0** | `platform_containment` + ceilings (R5); INV-PLATFORM-CONTAIN; amend `DEP-CROSSTERM`'s exit strategy (S8) | — | — | v0.2.23 | 1 | delete the rule |
| **S1** | the recording format, `tools/tty_record`, `TtyBytes` (real, recording, faulty), `Headless::feed_bytes` (boundaries from the recording's reads) and `parse_keys` through `Decoder` (`expire()` after each notation key; never split inside a key); replay (R3); INV-PORT-CONFORM text (with `TtyBytes`, its first port); tmux both formats (have), dumb, Apple Terminal, xterm on macOS; Linux by the maintainer; `spec/tty-matrix.yaml` | Adapter/Port, recorder tool, State machine | S0, for the ratchet only | v0.2.23 | 2 | delete the corpus, the port and the test; the decoder is untouched |
| **S2** | `negotiate.rs` + `profiles.rs` (R2); `caps/mod.rs:42-64` → rows; the startup Factory; INV-PROTOCOL-PURE edge and text | State machine, Table-driven profile, Factory | RFC-0030 slice 2b (#2680, merged in #2847; the probe through the decoder) | v0.2.23 | 1-2 | revert; the ledger API is unchanged |
| **S3** | `encode/`: the SGR writer, mode push and pop, restore bytes; `crossterm::{terminal,cursor,style}` out of `ui/` and `app/`; size from `TtyBytes`; the stalled-tty lifecycle case (#2851) and a bounded or non-blocking restore write | Composition, RAII guard | RFC-0031 merged (#1011's branch, unpushed); if RFC-0031 is rejected, S3 is encode-only (mode push and pop, restore bytes, size; crossterm's SGR writer stays) | v0.2.24 | 2 | revert; crossterm output stays underneath |
| **S4** | containment moves + `Fs`, `ChildStreams`, widened `Pty`, `Clock` (if Q5) + fault fakes + conformance suites (R4); the pty capability; Headless fakes; move upper tests off the PTY | Adapter/Port, Composition, Null Object | S1 | v0.2.24-v0.2.25 | 3-5, by effect | revert per PR; content-identical renames first (RFC-0054 R6) |

**Total:** 9-12 PRs, or 4-5 bundles. Round 1's 6-9 was low.

**DR status changes per slice:**
- S0: CONTRIB-002 gains evidence; it stays `partial`.
- S2: XPLAT-001 `partial → done`, if the rows plus the contained folder are accepted as the managed list.
- S4:
  - XPLAT-006 `partial → done` (the capability value);
  - XPLAT-003 `partial → done` (D-098);
  - PERSIST-006's agent path is covered;
  - MULTI-005: the fault fakes test the backpressure.

**v0.2.23 (47 open), by slice:**
- **S1:**
  - #1118 needs xterm and tmux recordings before ruse requests modifyOtherKeys. Note: #1118 goes ahead on nvim
    probes (decided after acceptance, see #2871); S1 records its xterm and tmux traces afterwards.
  - #2841 needs a recorded reply.
  - #2770 and #2771 move into the replay and `TtyBytes` fault tests.
- **S2:** #627, #1011, #1869, #1868 (measured per family).
- **S4:** #2597 (escalation constructor); #2737 (a `pipe_cloexec` choke point; it can be fixed now, and S4
  adds the conformance case).
- **No wait:**
  - #2765 proceeds as RFC-0030 slice 4 decided. Recordings help as evidence but are not a gate, so RFC-0030
    Q3 is not amended. #2711 and #2712 go with it.
  - #2752 and #2753 are direct fixes; their facts become rows later in S2.
  - The vterm grid issues: #2750, #2749, #2614, #2612, #2603, #1854, #2490, #2293, #1786, #1895, #1896.
  - Clipboard: #2756, #1900, #1899, #1840, #1841.
  - Mouse: #1839, #1842, #1846.
  - #2800 (move into `platform::terminal::tty`; S0's ratchet then holds it); #2631; #2632.
  - #2709, #2710, #2754, #2751, #2639, #2634, #2648, #2241, #2258, #2755.

### Rollback

Each slice reverts alone. Nothing is a wire or file format except the recording format, which is test data
with a version line.

## Observability

- `arch deps` prints each file's count against its ceiling.
- `:checkhealth` (`app/health.rs`) names the matched profile row and its recording ids.

## Alternatives

- **A′, C and D** are above.
- **E. A `ruse-platform` crate.** It would give the compiler's force. Deferred: RFC-0012 chose two crates,
  and the ratchet plus RFC-0054's back-edge tally are the triggers (§ Re-evaluation).
- **F. termwiz or another full terminal library.** RFC-0030 measured and rejected it (34 required
  dependencies).
- **G. zed-style deterministic dispatch for every task.** Deferred (§ 7).

## Rejected approaches

- **Hand-built fakes as the main test input for the terminal.** #603 and #681. Fakes are fed recordings or
  inject faults.
- **A matrix gate on every change.** It catches the rarest classes at the highest cost.
- **Ports for signals and the waker.** They have one implementation, their bugs live in the real code, and
  the loop already reads signals as flags a test can set.
- **A new port for the output sink.** Rejected: no new port for the output sink; it stays a `Write` (already a port), with a stalled-tty lifecycle case (#2851).

## Trade-offs

- **Three kinds of boundary** (a pure core, ports, contained functions) instead of one. The choice for new
  code is mechanical:
  - byte meaning goes to the core;
  - the port rule's (1) or (2) means a port;
  - otherwise it is a function in `platform/`.
- **Recordings are manual work** for the families CI cannot run. It is bounded: on demand, plus once per
  minor release.
- **Rows are less flexible than nvim's branches.** A fact that needs logic stays code in `negotiate.rs`,
  with a recording id beside it.

## Re-evaluation conditions

- **After 50 more H + O fixes:** if (a) or (c) bugs land in upper layers that a `Signals` or `Waker` port
  would have isolated, add that port.
- **When a GUI or Windows support is scheduled:** revisit `TermOut` and Windows `cfg`.
- **If the ratchet's ceilings stop falling for two milestones,** or `platform/ → upper` edges grow: consider
  a `ruse-platform` crate.
- **If race bugs pass 10 % of new H + O fixes:** consider deterministic dispatch (§ 7).

## Resolved questions

On 2026-12-27 the maintainer accepted every recommendation as written ("RFC-0055 권장안대로 승인"). Each
question is kept with its options; the *Resolved* line is the decision.

- **Q1. The port rule.**
  - Options: (1) only a second implementation; (1) or (2) a hostile peer (B); or every effect (A′).
  - *Resolved (as recommended):* (1) or (2). The 12 hostile-peer bugs need fault fakes, and the A′ extras buy no bug
    class.
- **Q2. Where the profile rows live.**
  - Options: Rust (`caps/profiles.rs`), or `spec/terminal-profiles.yaml`.
  - *Resolved (as recommended):* Rust, checked by a test against the recording ids.
- **Q3. Recording cadence and pins.**
  - Options: on demand plus once per minor release with `spec/tty-matrix.yaml` pins and a staleness
    warning; or on a calendar.
  - *Resolved (as recommended):* the first.
- **Q4.** Settled before acceptance, moved to § 1: #2845 is fixed on its own; S4 makes `Fs` a port.
- **Q5. A clock seam.**
  - The facts: `Instant::now` is called in 32 files, with no clock seam, and there are timing flakes (#2297,
    #2507, #2533).
  - Options: a session `Clock` port (real, manual) for the deadlines and idle timers only; a crate-wide ban
    on `Instant::now`; or nothing.
  - *Resolved (as recommended):* the session port, without a ban. Measurement code keeps `Instant`.
- **Q6. Byte-fed Headless.**
  - Options: (a) `parse_keys` becomes notation → legacy bytes → `Decoder`, with `expire()` after each
    notation key's bytes and no split inside a key (`<M-x>` = `ESC x`), plus `feed_bytes` for recordings,
    with boundaries from the recording's reads and timestamps; or (b) keep the hand-built `KeyEvent`s and
    add `feed_bytes` beside them.
  - *Resolved (as recommended):* (a). One path, and the #603 and #681 kind of drift cannot recur. Without the
    per-key `expire()`, `<Esc>j` would decode as `Alt-j`.
- **Q7. The fault-injection criterion as part of INV-PORT-CONFORM.** Every fake passes the suite with
  its faults off, and its fault cases run on the real adapter where the OS can produce them.
  - *Resolved (as recommended):* yes.
- **Q8. RFC-0030 ordering.**
  - S2 waits for #2680. Should #2765 wait for S1's recordings?
  - *Resolved (as recommended):* no. Keep RFC-0030 Q3 as decided; recordings are evidence, not a gate.
- **Q9. `DEP-CROSSTERM`'s exit strategy** (`spec/dependencies.yaml:35`, "TerminalBackend trait", which
  does not exist).
  - *Resolved (as recommended):* amend it in S0 to "the `TtyBytes` port (input) and the pure encoder (output);
    crossterm keeps raw mode and Windows input".
- **Q10. Windows.** There is no Windows CI. The 63 `cfg(not(unix))` sites (43 outside `platform/`, 20
  inside) are untested.
  - Options: delete the stubs (Unix only, stated); add a `cargo check --target x86_64-pc-windows-msvc` job
    so they at least compile; or keep the status quo.
  - *Resolved (as recommended):* add the check job and move the stubs into `platform/` in S4. Deleting them would close
    ConPTY's door for little gain.

## D-098

The decision record is D-098 in [`spec/DECISIONS.md`](../../../spec/DECISIONS.md), `decided` 2026-12-27.

## Changes since review round 1

Superseded by round 2 where they differ; kept as the record.

| Finding | Change |
| --- | --- |
| M1 | The headline is H + O (70), with G and D apart; `vterm/buffer`'s IO is placed under O; "vterm is pure" is narrowed to `vterm/grid`; G's 9 finds are named as vttest-vs-nvim differentials; #2468 excluded; #600 → f. |
| M2 | § 4: Headless is a hand-built fake (`headless.rs:778-905`, RFC-0030:303); K2 rewritten. |
| M3 | The byte-grain seam (`TtyBytes`, `Headless::feed_bytes`); § 5 re-scored with a Headless column. |
| M4 | A′ is the fair version; the honest A′-vs-B difference and the answer are stated. |
| M5 | The port rule's second criterion; the hostile-peer count (9); PTY cost (127 + 63 tests, 14 flake issues, #2794 → #2800); the Headless gaps that fakes close. |
| M6 | § 5 replay, [replayed]; every other counterfactual cell is tagged [reasoned]. |
| M7 | § D-098 record in D-097's shape. |
| S1 | Clock row, R4 row, Q5. |
| S2 | zed in § 7 [memory]. |
| S3 | nvim's ports and UI client; terminfo data. |
| S4 | R3 format v1: dialogue, reads, output, per-key segments, coverage check; kitty `send-key`. |
| S5 | R6 pins and the staleness warning. |
| S6 | Slice order, milestones, PR count, slices as issues under #2844. |
| S7 | #2752, #2753 and #2765 are moved to "no wait". |
| S8 | `DEP-CROSSTERM` (Q9, S0); XPLAT-003; DR status per slice. |
| S9 | "trace" → "tty recording". |
| S10 | Questions revised (Q4 cites #2845; Q5 #2631 dropped; clock, Headless, fault, ordering, DEP added; Q10 Windows). |
| S11 | Guide-level explanation added; evidence placement below. |
| Nits | #1914 is class c; `size()` per pass and per paint; the kernel edge's scope stated; "tests in files that…"; #681's runner-up is (d); line pins re-pinned at merge; nvim termkey differential named. |

## Changes since review round 2

| Finding | Change |
| --- | --- |
| M-a | The probe is fixed (trait object through `black_box`, `dynamic` `#[inline(never)]`; the asm has an indirect `blr`). The load stayed above 8, so it was not re-measured: the round-2 figure is withdrawn and § 6 is [reasoned]. The run script uses fd 0 = `/dev/null`. |
| M-b | The key boundary: `expire()` after each notation key's bytes, never a split inside one key; `feed_bytes` takes boundaries from the recording (R-shape item 4, S1, Q6, D-098). |
| S-a | The hostile-peer criterion is stated; #771, #1735 and #1775 added (9 → 12); #2474 borderline, #2361 internal. |
| S-b | #777 (H, e) and #936 (O, a) classified: H + O 70 → 72, a 34 → 35, e 6 → 7. |
| S-c | Flakes: ≥ 14 load or timing issues, about 3-5 of them upper-layer PTY tests. |
| S-d | The output sink is already a `Write` port; rule (2) applies; the stall is accepted for the screen, with a stalling-sink lifecycle case (nvim blocks the same way, `tui.c:2688-2692`). |
| S-e | Probes renamed `.rs.txt`; docs-check reads only `.md` (`check.py:155-156`); no `tools/` fallback. |
| S-f | D-098 heading ends `· open`. |
| S-g | The recorder is a separate tool; "Decorator" dropped from B. |
| S-h | INV-PORT-CONFORM: fakes pass with faults off; fault cases run on the real adapter where the OS can produce them. |
| S-i | INV text per slice (CONTAIN S0, PURE S2, CONFORM S1); S3 is encode-only if RFC-0031 is rejected. |
| Post-READY S1-S2 | The stalled-tty case is a real PTY test (#2851) with two requirements, an R4 row and slice S3; "resumed sink repaints" dropped; one output-sink phrase everywhere. |
| Post-READY S3, nits | Counts 125, runner-ups 21 and `?` 2; status round 3; Q4 moved to § 1; INV-PORT-CONFORM wording in the test table and failure modes; scripts exit at high load. |
| Nits | Grid "no (a)" credit dropped; signals 11 references; #603/#681 catch tagged [reasoned]; key encoding is data, not a Strategy; Q4 is settled (#2845 filed); `traces/` → `recordings/`; the Windows grep pattern stated. |

## Evidence and re-measuring

**Where it is.** The scripts and data are in [`docs/rfc/evidence/RFC-0055/`](../evidence/RFC-0055/README.md);
run them from that folder.
- docs-check reads only `.md` files: `docs/**/*.md` and `spec/**/*.md` (`tools/rusekit/docs/check.py:155-156`).
  The `.py`, `.json`, `.sh`, `.txt` and `.rec` files are not checked by it.
- The Rust probes are named `.rs.txt`, because a `.rs` path sets the change kind to implementation
  (`spec/change-kinds.yaml:102`). To run one, copy it to a `.rs` name first.
- The raw issue list is not committed; it is re-fetched with the command below. `candidates.json` is
  committed without the issue bodies.

| Script / file | What it does | Run |
| --- | --- | --- |
| `closed_fix_raw.json` (not committed) | the raw closed fix issues | `gh issue list --state closed --search 'fix in:title' --limit 1000 --json number,title,body,closedAt` |
| `select_issues.py` | the selection (112) | `python3 -I select_issues.py closed_fix_raw.json candidates.json` |
| `classify.py`, `classification.md` | the 125 rows and the totals (headline H + O) | `python3 -I classify.py [closed_fix_raw.json] [--table]` |
| `found_by.py` | how each was found (crude) | `python3 -I found_by.py closed_fix_raw.json classify.py` |
| `leak_census.py` | the per-file conditionals and OS calls | `python3 -I leak_census.py <repo>` |
| `cfg_reasons.py` | why each `cfg` exists (heuristic) | `python3 -I cfg_reasons.py <repo>/apps/tui/src` |
| `platform_callers.py` | upper modules that name `platform::` | `python3 -I platform_callers.py <repo>/apps/tui/src` |
| `dump_tty.py`, `probe_tmux_extkeys.sh`, `recordings/*.rec` | the tmux recordings (§ 5) | `sh probe_tmux_extkeys.sh <dir>/recordings` |
| `replay/recordings.rs.txt`, `replay/run_when_quiet.sh`, `replay/results.txt` | the replay probe (§ 5) and its output | `sh replay/run_when_quiet.sh <worktree> <target-dir>`: waits for load < 8, then `cargo test -p ruse-tui --lib -- …recordings --nocapture` |
| `dyn_vs_static.rs.txt`, `run_dvs_when_quiet.sh` | dyn vs generic vs `poll(2)` (§ 6); not yet run at load < 8 | `sh run_dvs_when_quiet.sh` (waits for load < 8, else exits; fd 0 = `/dev/null`) |
