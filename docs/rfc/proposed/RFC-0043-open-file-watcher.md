---
doc: rfc
project: ruse
title: "RFC-0043: Watching open files: an own kqueue/inotify backend behind a FileWatcher trait, the polling sweep as its fallback"
summary: >
  ruse notices a file changed on disk only when it looks: after an Ex or shell command, on `:checktime`, on
  focus gain and on a 4 s idle timer. The maintainer decided (#1012, 2026-12-11) a hybrid after a trade-off
  study: open file buffers on local filesystems are watched by a small own backend (kqueue on macOS,
  inotify on Linux) behind a subscription-shaped `FileWatcher` trait, on one scheduler lane, coalesced and
  debounced; an event only asks for a check, the stat+hash judge decides, and the existing sweep stays as
  the lost-event fallback. This RFC records that decision with its evidence, checks it against ruse's
  long-horizon commitments (remote agent, both profiles, plugins, every target platform), and specifies the
  trait, the backends, re-arming, mount detection, one resource-budget model for every platform, the lane,
  and the rule that an `'autoread'` reload never lands under a pending user action, which code analysis
  shows breaks state today (block insert, Insert stop points), so its slice ships first as a bug fix.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/persistence-and-recovery.md
  - ../../design/scheduler.md
  - ../../design/remote-runtime.md
  - ../../design/config-model.md
  - ../../architecture/design-requirements.md
  - ../../invariants/reference-invariants.md
  - ../../anti-patterns/anti-patterns.md
  - ../../operations/github-workflow.md
  - ../../parity/neovim.md
  - ../../parity/remote.md
  - ../accepted/RFC-0003-plugin-api.md
  - ../accepted/RFC-0023-per-transaction-journal.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md
  - ../accepted/RFC-0041-error-codes-and-reports.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/capabilities.yaml
  - ../../../spec/config-schema.yaml
  - ../../../spec/design-requirements.yaml
---

# RFC-0043: Watching open files: an own kqueue/inotify backend behind a FileWatcher trait, the polling sweep as its fallback

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** proposed. Revision 2, after an independent review (NOT READY) and the maintainer's direction of
  2026-12-11 ([§ Changes since review](#changes-since-review)). The backend choice is **decided** (#1012,
  "double-check and go with the recommendation"); this RFC records it and specifies the design. What is
  still open is in [§ Open questions](#open-questions).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-11
- **Decision link:** [D-084](../../../spec/DECISIONS.md) (open, proposed here). Builds on D-079 (RFC-0038:
  the watcher lane is its slice 6) and D-081 (RFC-0040, lifecycle events); refines the watcher half of
  `persistence-and-recovery.md` §5 and D-064's §8 sweep; amends nothing in D-034 (no new crate).
- **Issues:** #1012. Touches #2219 (cheaper sweep, independent), #2217 (NFD filename tests, split from
  XPLAT-005), #968/#1870 (RFC-0038 slices 1-3), #2204 (thread gate, latency bench), #2220 (waker), #668
  (remote watching, v0.3.7).

<!-- Hard-to-reverse: this fixes whether a dependency enters for file watching (its threads, licenses and fd
     use), the shape every later watcher consumer (remote agent, plugins, LSP didChangeWatchedFiles, a file
     tree) is written against, and a user-visible rule about when an 'autoread' reload may happen. -->

Evidence tags: **[code]** read at `main` `c63bb864` (line numbers there) or on the local branch named;
**[measured]** run on this machine (Apple Silicon, macOS 27.2, APFS); **[study]** measured by the #1012
trade-off study, probe sources re-read but not re-run; **[cited]** read in a pinned or installed upstream
source; **[inferred]** reasoned, not observed.

## Summary

Open file buffers on a local filesystem get an OS watch from an own backend: **kqueue** (`EVFILT_VNODE`) on
the file and on its parent directory on macOS, **inotify** on the parent directory on Linux. The backend
sits behind a `FileWatcher` trait shaped as subscriptions of an owner to a file reference, so that the
remote agent, plugins and a future directory watcher can stand behind or beside it. One pump thread, started
through the scheduler, reads the kernel queue, coalesces what it reads per watched object over a ~100 ms quiet
window and hands one bounded batch to the loop. An event never decides anything: it asks the stat+hash
judge (`persist::disk` for a local file), so lost, duplicated or spurious events cost at most a stat, and the
sweep that exists today (idle, focus, after Ex and shell commands, `:checktime`) stays as the lost-event
fallback. Network, FUSE and 9P mounts, Windows, BSD and subscriptions past a resource budget are polled by
that sweep; one budget model with a per-backend cost covers every platform. W11/W12/E211 show at once. An
`'autoread'` reload never lands under a pending user action in the window showing the buffer (a text-entry
session, Visual or Select, a pending operator or count, the command line): it waits for Normal mode. That
rule applies to every trigger and is a bug fix, because a reload today breaks a pending block insert and
Insert's stop points ([§ R6](#r6-when-a-reload-may-happen)). `files.watcher`: `native` (events + sweep),
`poll` (sweep only, the rollback), `off` (explicit triggers only). No crate is added; `notify` stays the
candidate for directory watching, decided in its own RFC.

## Motivation / Problem

### 1. Premise check on `main` (`c63bb864`)

**How a change on disk is noticed today** [code]:

- `Session::check_disk(announce)` (`apps/tui/src/app/session/disk_watch.rs:58`) stats every file buffer's
  file through `persist::disk::check` and announces the first that newly differs: W11 (unmodified), W12
  (modified too), E211 (gone), the focused buffer first. With `'autoread'` an unmodified buffer whose file
  changed is re-read inline, in any mode, as one undoable change (`autoread`, `:122`;
  `Workspace::reload_undoable`, `crates/core/src/workspace/buffers.rs:187`).
- It runs after every Ex command, announcing only after an external one or `:checktime` (`ex_line.rs:297`);
  on `FocusGained`, in any mode (`event_loop.rs:679-682`); and on an idle timer 4000 ms after the last key and
  the last check (`idle_disk_check`, `disk_watch.rs:142`; `persist/journal.rs:58`), folded into the poll
  timeout (`disk_wake_ms`, `disk_watch.rs:211`; `frame.rs:641`).
- **Profiles** [code]: the Vim and Native profiles start with `'autoread'` on; the Emacs profile starts with it
  off, as Emacs's `auto-revert-mode` is off (`start_ui_opts`, `app/session.rs:379-388`, #619) and says
  nothing (`disk_watch.rs:94-96`); its `C-x C-f` on a changed file says "File … changed on disk.  C-x x g to
  load new contents" (`emacs_files/visit.rs:149`). `editor.autoread` can turn it on in either profile
  (`set_exec/config.rs:35`).
- **There is no OS watcher.** `files.watcher` is loaded but unread (`spec/config-schema.yaml:171-174`);
  `DEP-WATCH` names no crate (`spec/dependencies.yaml:23`); `CAP-WATCHER` is `implementation: wrapped`,
  `runtime: both`, with no implementation (`spec/capabilities.yaml:28`); XPLAT-005 is `todo`.
- **The judge** [code]: `Seen::check` (`persist/disk.rs:85`) compares a stat (len, mtime, inode, device) with
  the last and, only when it moved, reads and hashes the file. Every read and save records what ruse saw
  (`disk::saw`, `:121`; open, save, `:e`, `:w`, `:sav`, revert, autoread, the start file, headless), so ruse's
  own save never raises W11.
- **How ruse saves** [code]: by default a sibling temp `.<name>.ruse-tmp-<pid>-<rand>` (`atomic/temp.rs:24`)
  renamed over the target, then a directory fsync (`atomic.rs:3-8`); in place for hard links, owners or xattrs
  it cannot reproduce, an unwritable directory or `'backupcopy'` `yes` (`:10-15`, `:29-31`); through symlinks
  (`:33-34`). **A normal save gives the path a new inode.**
- **The language server** [code]: `initialize` advertises `workspace.applyEdit` and no
  `didChangeWatchedFiles` (`lsp/protocol.rs:65-77`), so rust-analyzer watches the workspace itself
  (`ra-config.rs:2392-2396` [cited]). No shipped feature needs directory watching.

### 2. What the kernel does [measured]

An own probe (`kq2` and `kq2 --bin dirs`, [§ Appendix](#appendix-probes)): kqueue `EVFILT_VNODE` on `f.txt`
and its directory, both `O_EVTONLY`, `EV_CLEAR`, `NOTE_WRITE | DELETE | RENAME | ATTRIB | EXTEND` (`| REVOKE` in
the directory cases):

| Step | Events |
| --- | --- |
| ruse-style save: temp written, renamed over `f.txt` | `dir:WRITE file:DELETE` |
| a later in-place write, watch not re-armed | *(none)* |
| re-open and re-register `f.txt`, then write | `file:WRITE\|ATTRIB\|EXTEND` |
| a sibling file created | `dir:WRITE` |
| that sibling rewritten in place | *(none)* |
| directory renamed away, re-created at its path with `f.txt` | `dir:RENAME`; then a write to the new `d/f.txt`: *(none)* |
| directory removed, re-created with `f.txt` | `file:DELETE dir:WRITE\|DELETE`; then a write: *(none)* |
| another directory renamed over it | `file:DELETE dir:WRITE\|DELETE`; then a write: *(none)* |

A per-inode watch goes silent after the first rename-over and must be re-armed; the directory watch says
when. A directory watch fires on entry changes only, so in-place writes of neighbours are not noise. When
the **directory itself** is renamed or replaced, only its own `NOTE_RENAME`/`NOTE_DELETE` reports it, and both
old fds then stay silent: the directory watch needs those flags, and the directory must be re-opened at its
path. (With `NOTE_WRITE` alone on the directory, the review's probe saw no event at all for the
rename-away case, as the file keeps its inode under the old directory.) inotify on the parent directory
reports entry names, so a rename-over needs no per-file re-arm [cited, inotify(7)]; it does not see a write
through a hard link in another directory, which kqueue's per-vnode watch does [inferred].

### 3. What other editors do [cited]

- **nvim 0.12.7** (the oracle pin, `96097f57`): no watcher, no idle timer. `check_timestamps`
  (`src/nvim/fileio.c`) runs on focus gain (`autocmd.c:2724-2727`, at most once per 2 s), after shell
  commands, and from the Insert loop when `need_check_timestamps` is set (`edit.c:430-437`): an `'autoread'`
  reload can land mid-insert. It checks only buffers shown in a window (`b_nwindows > 0`). It fires
  `FileChangedShell`/`FileChangedShellPost` (`spec/parity/inventory/neovim/event.yaml:409-417`).
- **nvim 0.13.0** (installed): watches `'autoread'` buffers with `vim._watch`, 100 ms debounce, then
  `:checktime` for the buffer, in any mode (`runtime/lua/nvim/autoread.lua:10`, `:130-150`).
- **Emacs 31.1**: `auto-revert-mode`, `global-auto-revert-mode` (both off by default) and
  `auto-revert-tail-mode` use file notifications and also poll every `auto-revert-interval` (5 s) unless
  `auto-revert-avoid-polling` (`lisp/autorevert.el:147`, `:286`, `:313-327`, `:396`, `:440`, `:505`); a revert
  says "Reverting buffer" (`:851`). Without auto-revert, Emacs asks on the first modification of a buffer whose
  file changed (`ask-user-about-supersession-threat`, `lisp/userlock.el:158`, called from `src/filelock.c:833`).
- **Zed** polls 9P, NFS, CIFS/SMB and FUSE by `statfs` `f_type` on Linux, **except virtiofs**, which it
  detects through `/proc/self/mountinfo` and watches natively, and WSL drvfs paths (`fs_watcher.rs:286-420`).
- **Kakoune** stats every `fs_check_timeout` (500 ms), compares size and a murmur3 hash (`main.cc:511`,
  `client.cc:398-420`); the study reports Normal mode only (caller not in the copied sources).
- **Helix** has no external-change detection; `file_event.rs` forwards its own writes to language servers.

### 4. The trade-off study's measurements [study, macOS aarch64]

| Fact | Value | Source |
| --- | --- | --- |
| `notify` 9.0.0 new crates (macOS, FSEvents backend) | +5 (`notify`, `notify-types`, `xxhash-rust`, `objc2-core-foundation`, `objc2-core-services`); +8 with `notify-debouncer-full` | its `Cargo.toml` and lockfile [code, re-checked against ruse's `Cargo.lock`] |
| Licenses outside `deny.toml`'s allow list | `CC0-1.0` (`notify`), `BSL-1.0` (`xxhash-rust`), `ISC` (`inotify-sys`) | `deny.toml:11-19` [code] |
| Threads with one `notify` watcher on macOS | 1 → 4-6, crate-owned | `notify-probe` [study] |
| 200 single-file watches one by one | 3.77 s; the 197th failed at the soft fd limit 256 | `notify-probe` [study] |
| macOS launchd soft fd limit | 256 (`launchctl limit maxfiles` → `256 unlimited`) | [measured] |
| A sweep check (canonicalize + stat) per file | 11.2-12.7 µs; a stat alone ~2.2 µs | `sweep.rs` [study]; #2219 |
| inotify | `IN_Q_OVERFLOW` drops events (`max_queued_events` 16384); no events for changes made by another host on NFS/SMB | inotify(7) [cited] |
| WSL2 `/mnt/c`, Docker Desktop bind mounts on Apple Silicon | drop events | [study] |

## Decision criteria (fixed before the options)

| # | Criterion | Why |
| --- | --- | --- |
| W1 | A lost, duplicated or spurious event never causes a wrong reload or message, nor a missed change for longer than the sweep period | `persistence-and-recovery.md` §5; anti-patterns REMOTE 12 ("trusting file-watcher events with no full-rescan fallback"), ASYNC 12 ("no debounce on watcher event storms"), XPLAT 5 ("assuming the file watcher reports every change accurately") |
| W2 | ruse's own saves (rename-over and in place) neither raise W11 nor silence the watch | §1, §2 |
| W3 | Every thread is started and owned by the scheduler; no dependency owns threads it cannot see | INV-SCHED-1, D-079, the #2204 gate |
| W4 | Bounded resource use on every platform, with a defined fallback past the bound and no harm to other programs sharing per-user limits | INV-FAIL-BOUNDED; macOS fd limit; inotify per-user limits |
| W5 | Correct on filesystems that deliver no events (network, FUSE, 9P) | §3, §4 |
| W6 | Dependency cost under D-034 | D-034, `deny.toml` |
| W7 | No external change is lost while the user types, and no reload lands under a pending user action | maintainer direction; [§ R6](#r6-when-a-reload-may-happen) |
| W8 | A rollback that needs no rebuild | `files.watcher` |
| W9 | The same trait and event model serve the remote agent, plugins and a directory watcher | CAP-WATCHER `runtime: both`; F-017; RFC-0003; CAP-FILE-TREE-UI |

## Options

### A. Better polling only

Keep the sweep, make it cheaper (#2219) and shorter. W1-W6 and W8 hold (no thread, no fds). Latency stays
the period, and a short period wakes an idle editor for nothing (RFC-0038 K2). Kept as the fallback of
every other option; #2219 lands independently.

### B. `notify` 9.0.0 (wrapped)

W6 fails (+5-8 crates, three licenses outside `deny.toml`). W3 fails: 4-6 crate-owned threads on macOS
[study], unregistrable, against RFC-0038's two-thread idle test (`an_idle_session_has_two_threads_and_a_large_open_starts_the_worker`
in the `pty_sched` test, branch `feat/968-worker-pool`). W4: the crate failed at the 197th watch under the soft
limit 256 [study]. W5: it detects no network mount (Zed does that in front of it). W9: the natural backend for
recursive directory trees.

### C. Own kqueue/inotify backend for open files only

W1 by construction; W2 by the directory watch and re-arm; W3 by starting the pump through the scheduler; W4
by an own budget; W5 by own mount detection; W6: `libc` only, already a direct dependency
(`apps/tui/Cargo.toml:61`); W8 by `files.watcher`. Cost: two backends to own and test. W9 partly.

### D. Hybrid: C for open files now, a directory watcher (perhaps `notify`) later (decided)

C behind a trait whose shape lets the agent, plugins and a later tree watcher stand behind it
([§ Fit](#fit-with-ruses-long-horizon-commitments)); the sweep (A) covers what C does not.

### Summary

| | W1 | W2 | W3 | W4 | W5 | W6 | W7 | W8 | W9 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. polling only | yes | yes | yes | yes | yes | 0 | rule | yes | no |
| B. `notify` 9 | with the sweep | inside the crate | **no** | **no** | own detection needed | **+5-8 crates, 3 licenses** | rule | yes | yes |
| C. own, open files | yes | yes | yes (+1 owned thread) | yes | yes | 0 | rule | yes | partly |
| D. hybrid | yes | yes | yes | yes | yes | 0 now | rule | yes | yes, later |

W7 is a rule about reloads, independent of the backend.

## Recommendation (decided)

**D**, as the maintainer decided. The long-horizon check below found nothing that makes it wrong; it found
three things the trait must not bake in (local paths, local fds, a buffer as the only owner), and they are
fixed in R1.

## Fit with ruse's long-horizon commitments

**1. Remote runtime (F-017, CAP-REMOTE-RUNTIME, #668 in v0.3.7).** F-017's summary says the agent "supervises
remote fs/watch" (`spec/PRD.yaml:1247-1250`); REM-WATCH-1 asks for remote-side watching with exclusions and a
polling fallback, REM-WATCH-2 for a full rescan after watcher gaps, REM-RESUME-1/2 for re-attach after
disconnect (`docs/parity/remote.md:91-104`); `remote-runtime.md` says "watcher unavailable → polling +
degraded status". The design fits as follows:

- The trait names a **file reference**, not a path or an fd (R1): `FileRef::Local(path)` now,
  `FileRef::Remote { session, resource }` with F-017's path/URI identity later. No kernel handle crosses it.
- The events are transport-neutral: `Check(subscription)` and `Sweep(cause)`. The agent runs the same
  backend code on the remote host (it is the same binary, `ruse agent`) and sends exactly these over the wire.
- **The judge runs where the file is.** For a remote buffer the stat and hash are the agent's (it has the
  bytes; shipping them to hash would defeat the point): the client sends "check `resource` against
  `(stat, hash)`", the agent answers `Same | Changed | Gone`. The session calls the judge through one
  `Judge` seam per `FileRef` kind; `persist::disk` is the local one.
- **Disconnect = events lost.** On resume the client issues `Sweep(Resumed)` for that session's buffers
  (REM-WATCH-2), as an inotify overflow does locally. A remote host without a working watcher reports its
  subscriptions as polled, shown as degraded (INV-CAP-DEGRADE).
- Ids: subscription tokens are process-local and never cross the wire (ID-003); the protocol names resources.

**2. Both profiles as first-class.** What each needs from the watcher:

| Need | Vim profile (nvim 0.12.7) | Emacs profile (Emacs 31.1) | Design |
| --- | --- | --- | --- |
| Reload of an unmodified buffer | `'autoread'` (on), per buffer in nvim | `auto-revert-mode` / `global-auto-revert-mode` (off), per buffer or global | `editor.autoread` (global in ruse); arm watches for buffers whose reload or announcement is on |
| Tell the user | W11/W12/E211 (on) | nothing until visit or edit; "Reverting buffer" when auto-revert reverts | Vim: messages at once. Emacs: no message; with `editor.autoread` on, Emacs's "Reverting buffer `…`" |
| Hooks | `FileChangedShell`, `FileChangedShellPost` | `after-revert-hook`, `file-notify` callbacks | a judged event after each check (R6), the hook point for both; ruse has no autocmds yet |
| Logs that grow | — | `auto-revert-tail-mode` | not covered: a tail mode is its own feature; the watcher's per-document rate limit (R5) keeps a growing log cheap meanwhile |
| On the first edit of a changed buffer | — (W12 at the check) | asks (`ask-user-about-supersession-threat`) | not built today; the judged state the watcher keeps fresh is what that prompt needs (follow-up) |
| Before a save | refused without `!` (ruse, #938) | asks "changed since visited or saved" | unchanged: `disk::conflicts` |

Profile defaults: **Vim/Native arm watches for every file buffer shown in a window** (messages and autoread
both need them). **Emacs arms watches only when `editor.autoread` is on** (auto-revert on), as Emacs uses file
notification only under auto-revert; otherwise the sweep keeps `[disk changed]` and the visit message
current and no thread runs (Q4). Under Emacs with `editor.autoread` on, the reload follows R6 (the profile is
modeless, so only an active minibuffer over the buffer or a pending prefix defers it).

**3. Plugins and events (RFC-0003, INV-PLUGIN-NO-CORE).** A plugin sees handles, snapshots and events, never
internal types. The trait's owner is a `WatchOwner` (`Buffer(DocumentId)` now; `Plugin(id)`, `Lsp(server)`,
`Tree(view)` later), so a plugin subscription to a file is one more owner, and a directory subscription is
`watch_tree`. What plugins and Vim autocmds get is the **judged** event (`FileChanged { doc, state, reloaded }`,
emitted after the check, R6), not kernel events, so a plugin cannot be flooded by a build directory and never
sees a false positive.

**4. Every platform the spec names.** CI runs Linux (required `rust`, ubuntu-24.04) and macOS (`rust-macos`,
not required) (`.github/workflows/ci.yml:26`, `:117`); F-011 targets Windows ConPTY (`spec/PRD.yaml:1005-1014`);
`architecture.md:664-678` names SSH, WSL ("do not equate WSL with Linux"), Docker/Podman; CAP-CONTAINER-REMOTE
covers containers and WSL as a remote provider. Per platform:

| Platform | Backend | Notes |
| --- | --- | --- |
| Linux (local ext4/btrfs/xfs/tmpfs, overlayfs in a container) | inotify | per-user limits shared with every other program (R5) |
| Linux network home (NFS/SMB/AFS), sshfs, FUSE incl. virtiofs | polled | Zed watches virtiofs natively; ruse polls it (host-side edits on Docker Desktop drop events [study]); Q6 |
| WSL2, Linux filesystem | inotify | as Linux |
| WSL2 `/mnt/c` (9P) | polled | `V9FS` magic |
| macOS (APFS, HFS+) | kqueue | fd budget (R5) |
| macOS network (SMB/NFS/AFP/WebDAV) and macFUSE | polled | `MNT_LOCAL` false, or a FUSE type name |
| Windows | polled now | a `ReadDirectoryChangesW` backend later behind the same trait; its costs are in R5's model |
| FreeBSD/OpenBSD/NetBSD | polled now | kqueue fits (`O_RDONLY` instead of `O_EVTONLY`), but no CI (Q7) |
| Remote host via the agent | the agent's backend | [§ 1](#fit-with-ruses-long-horizon-commitments) above |

**5. Design requirements and invariants the watcher touches.**

| Item | How |
| --- | --- |
| XPLAT-005 (watcher loss/duplication tolerated) | met: events arm a check; sweep fallback; tests with a fake backend. NFD half is #2217 |
| XPLAT-002 (symlink/UNC/WSL paths modelled) | partly: watch the resolved file's directory and name; a re-pointed link is the sweep's; WSL `/mnt/c` polled |
| PERSIST-001 (externally observed file version tracked) | met by `persist::disk` since #938; the watcher keeps it fresh. Its registry note ("no mtime/hash check") is stale: R8 fixes it |
| CACHE-001 (each cache names its invalidation source) | the watcher becomes a named invalidation source for the disk state; a search index or file tree uses `watch_tree` later |
| SCHED-003 (coalesce duplicates) | events coalesced per watched object and per document |
| ID-003 (no process-local id in a protocol) | tokens stay local; the agent protocol names resources |
| RIR-004 (stable resource handles, not raw paths) | `FileRef` is the handle seam |
| INV-SCHED-1 | the pump is started and owned by the scheduler (R5) |
| INV-FAIL-BOUNDED | budget, overflow → sweep, pump death → polled |
| INV-ASYNC-ORDER | notices applied on the loop in delivery order; stale tokens dropped |
| INV-NO-GLOBAL-STATE | the subscription table is the session's |
| INV-TXN, INV-UNDO, INV-ORIGIN | a reload is one undoable transaction with origin `Reload` (`document.rs:785-796`) |
| INV-CAP-DEGRADE | unwatchable → polled, shown in `:checkhealth` |
| INV-PLUGIN-NO-CORE | plugins get judged events only |
| LSP `didChangeWatchedFiles`, CAP-FILE-TREE-UI, search indexes | deferred to the directory-watching RFC (`watch_tree`) |

**6. Better than vanilla where it costs little.** No external change lost while typing (W12 at Normal, a
refused save); no false W11 (own saves recorded; torn reads discarded); no reload under a pending action;
`:checkhealth` says per file whether it is watched or polled and why, and how much of each budget is used.

## Guide-level explanation

- Another program changes a file you have open: about a tenth of a second after it stops writing, ruse
  looks. Vim profile: an unmodified buffer is re-read (`'autoread'`), a modified one gets W12, a deleted file
  E211. Emacs profile: nothing changes unless `editor.autoread` is on, then the buffer is reverted.
- While you are in the middle of something in that buffer (typing, a selection, an operator or count waiting
  for its motion, the command line), the re-read waits until you are back in Normal mode; `[disk changed]`
  shows meanwhile. If you typed in the meantime, you get W12 instead and a save without `!` is refused.
- Saving from ruse never produces a message.
- Files on network, FUSE or 9P mounts, on Windows or BSD, or beyond the budget are checked as today (idle,
  focus, after commands). `:checkhealth` lists which and why.
- `files.watcher = "poll"`: no OS watch, today's triggers. `"off"`: also no idle sweep.

## Reference-level explanation

### R1. The trait

```rust
// A new `watch` module in apps/tui — frontend-only; the core stays IO-free (D-039).
pub(crate) enum FileRef { Local(PathBuf) /* , Remote { session, resource } with F-017 */ }
pub(crate) enum WatchOwner { Buffer(DocumentId) /* , Plugin(..), Lsp(..), Tree(..) later */ }

pub(crate) trait FileWatcher {
    /// Subscribe `owner` to changes of `file` (replacing the owner's previous subscription). Never fails: a
    /// file the backend cannot watch comes back polled, with the reason.
    fn watch_file(&mut self, owner: WatchOwner, file: &FileRef) -> Watch;
    fn unwatch(&mut self, owner: WatchOwner);
    /// Re-register on what is at the file's path now (after an own save, a re-created file or directory).
    fn rearm(&mut self, owner: WatchOwner);
    /// On the loop: what the pump delivered since the last call.
    fn drain(&mut self, out: &mut Vec<Notice>);
    /// The budget in use and the subscriptions polled, for `:checkhealth`.
    fn health(&self) -> WatchHealth;
    // Reserved for the directory-watching RFC; not built here:
    // fn watch_tree(&mut self, owner: WatchOwner, root: &FileRef, globs: &Globs) -> Result<Watch, Unsupported>;
}

pub(crate) enum Watch { Native, Polled(PollReason) }
pub(crate) enum PollReason { Setting, Platform, Mount(FsKind), NotRegular, Budget(Limit), Error(io::ErrorKind) }
pub(crate) enum Notice { Check(WatchOwner), Sweep(SweepCause /* Overflow | PumpExited | Resumed */) }
```

Implementations: `Native` (the OS backend of the target), `Fake` (tests), later `Agent` (remote). Under
`poll`/`off`, on a target without a backend, or under the Emacs profile with `editor.autoread` off,
`watch_file` returns `Polled(Setting|Platform)` and nothing runs. Buffer subscriptions are made where a
buffer's file is first read (`disk::saw`'s callers: open, `:e`, `:e!`, `:sav`, `:file`), re-armed after every
own save, and dropped on `Lifecycle::BufferWiped` (`app/session/lifecycle.rs:17`) and on a path change. Only
buffers shown in a window are armed first (R5). Only regular files are armed (`S_ISREG` after resolving
symlinks); a FIFO, device or directory is `Polled(NotRegular)`.

**Tokens.** Each kernel registration carries a `u64` token never reused (as RFC-0040's ids): kqueue `udata`;
inotify `wd` (watch descriptors are not reused within an instance until it wraps [cited, inotify(7)]). The
loop owns the token → subscription table; the pump shares nothing but the kernel fd and its lane, and a token
the loop no longer knows is ignored.

### R2. Backends

**macOS (kqueue).** Per armed file: an `O_EVTONLY | O_CLOEXEC` fd on the resolved file, `EVFILT_VNODE`,
`EV_CLEAR`, `NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB | NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`. Per distinct
parent directory: one fd shared by its files (reference-counted), `NOTE_WRITE | NOTE_DELETE | NOTE_RENAME |
NOTE_REVOKE`. `O_EVTONLY` does not hold a volume busy for unmount. The loop registers on the pump's kqueue
(`kevent` with a changelist; allowed while the pump waits in `kevent` on it); the pump is stopped by an
`EVFILT_USER` trigger from the loop.

**Linux (inotify).** One `inotify_init1(IN_NONBLOCK | IN_CLOEXEC)` instance per session. Per distinct parent
directory of a resolved file: one watch (reference-counted on the loop; the same `wd` comes back for a
directory already watched), `IN_MODIFY | IN_CLOSE_WRITE | IN_ATTRIB | IN_CREATE | IN_DELETE | IN_MOVED_FROM |
IN_MOVED_TO | IN_DELETE_SELF | IN_MOVE_SELF | IN_ONLYDIR`. The pump waits in `poll(2)` on the inotify fd and
an `eventfd` the loop signals to stop it.

**Windows, BSD, other targets:** no backend now; every file is `Polled(Platform)`. A Windows backend
(`ReadDirectoryChangesW` on one directory handle per directory, opened with `FILE_SHARE_DELETE` so the user
can still delete or rename it) fits the same trait and R5's model.

### R3. Re-arm on save, rename and delete

- **kqueue, file:** `NOTE_DELETE`/`NOTE_RENAME`/`NOTE_REVOKE` on a file, or `NOTE_WRITE` on its directory,
  makes the loop stat each subscription of that directory against the `(dev, ino)` it armed; a different
  inode is re-armed (close, re-open at the path) and checked; a missing file keeps the directory watch (so its
  re-creation is seen) and is checked (E211 is the judge's call). After an own save the session calls
  `rearm` itself, so a rename-over by ruse does not wait for the directory event.
- **kqueue, directory:** `NOTE_DELETE`/`NOTE_RENAME`/`NOTE_REVOKE` on the directory (§2: the only signal
  when the directory is renamed or replaced): re-open the directory at its path; if it exists, re-arm it and
  every file subscription in it and check them all; if not, the subscriptions become `Polled(Error)` and the
  sweep re-arms them when the path comes back.
- **inotify:** no per-file re-arm. `IN_DELETE_SELF`, `IN_MOVE_SELF` (the watch is removed explicitly with
  `inotify_rm_watch`, as the kernel does not drop it on a move) or `IN_IGNORED` on a directory: re-add a watch
  at the directory's path if it exists and check its subscriptions; else `Polled(Error)` as above.
- **Symlinks:** the watch is on the resolved file (kqueue) or the resolved file's directory and name (inotify),
  as the save writes through the link. A re-pointed link (the link changes, not the target) is not seen; the
  sweep, which resolves again, re-arms it.
- **The sweep re-arms.** Every sweep compares each armed subscription's `(dev, ino)` for the file and the
  directory with what is at the path and re-arms on a difference. This bounds any re-arm the events missed to
  one sweep period.
- `:file`, `:saveas` and a buffer rename call `watch_file` with the new reference.

### R4. Mount detection

Before arming, `statfs(2)` on the resolved file's directory, cached with the directory's watch:

- **macOS:** `f_flags & MNT_LOCAL` false → `Polled(Mount)`; also polled when `f_fstypename` names a FUSE
  filesystem (`macfuse`, `osxfuse`, `fuse*`), which may claim to be local [inferred]. `apfs` and `devfs`
  report `MNT_LOCAL` [measured].
- **Linux:** `f_type` in { NFS `0x6969`, SMB `0x517B`, CIFS `0xFF534D42`, SMB2 `0xFE534D42`, FUSE `0x65735546`
  (sshfs, Docker Desktop file sharing, virtiofs), V9FS `0x01021997` (WSL2 `/mnt/c`), CEPH `0x00C36400`, AFS
  (kafs `0x6B414653`, OpenAFS `0x5346414F`), CODA `0x73757245` } → `Polled(Mount)`. The values are
  `linux/magic.h`'s; NFS, SMB, CIFS, SMB2, FUSE and V9FS match Zed's list (`fs_watcher.rs` [cited]); unlike Zed,
  virtiofs is polled (Q6).
- A `statfs` error → `Polled(Error)`.

### R5. Budget, overflow, cost and the lane

**One budget model.** Each backend has a cost function from a new subscription to the units it consumes,
and a cap per unit; a subscription that would pass a cap, or that the kernel refuses for lack of a resource,
is `Polled(Budget(limit))`. Kernel refusals are always honoured whatever the cap says.

| Backend | Unit | Cost of a subscription | Cap | Kernel refusal | Shared with other programs? |
| --- | --- | --- | --- | --- | --- |
| kqueue (macOS, BSD later) | fds | 1 for the file + 1 if its directory is new | `min(256, RLIMIT_NOFILE soft / 4)`, read at start (64 at macOS's 256) | `EMFILE`/`ENFILE` | the soft limit is per process; `ENFILE` is system-wide |
| inotify (Linux) | instances | 1 per session (at the first subscription) | — | `EMFILE` from `inotify_init1` (`max_user_instances`, default 128 **per user**) | **yes**: every process of the user (VS Code, rust-analyzer, Dropbox, other ruse sessions) |
| inotify | watches | 1 if the directory is new | 256 directories (self-imposed, to leave the shared pool to others) | `ENOSPC` (`max_user_watches`, per user; 8192 on older kernels, scaled with RAM since 5.11) | **yes** |
| inotify | queue | — | — | `IN_Q_OVERFLOW` (`max_queued_events` 16384 per instance) → `Sweep` | no |
| `ReadDirectoryChangesW` (Windows, later) | handles | 1 if the directory is new | 256 directories | `ERROR_NOTIFY_ENUM_DIR` (buffer overflow) → `Sweep` for that directory | no |

When another program has used up the user's inotify instances or watches, ruse's subscriptions are polled
from the first one or from the refused directory on, `:checkhealth` names the limit (`fs.inotify.max_user_instances`
or `max_user_watches`), and nothing else degrades. A freed unit promotes a polled subscription: buffers shown
in a window first (nvim checks only those), then the most recently shown; when the focus moves to a polled
buffer and the cap is reached, the least recently shown armed buffer that no window shows is demoted.

**Fixed budget vs raising `RLIMIT_NOFILE`.** Raising the soft limit at start (towards the hard limit, capped
by `kern.maxfilesperproc` on macOS, as `setrlimit` refuses `RLIM_INFINITY` there) would let kqueue watch more.
Its risks: every child inherits the raised limit unless each spawn path restores it (the PTY's `forkpty`, the
shell, language servers, the clipboard tool, the reaper's children), and a child that uses `select(2)` breaks
on an fd ≥ 1024 [inferred]; a missed spawn path is a silent behavior change in user programs. It helps only
kqueue (inotify's limits are per user, not per process). **Recommendation: the fixed budget**, with the cap
read from the soft limit so a user who raises `ulimit -n` gets more; revisit if `Polled(Budget)` shows up in
practice (Q3).

**Overflow.** `IN_Q_OVERFLOW`, `ERROR_NOTIFY_ENUM_DIR`, a `kevent`/`read` error, or the pump exiting →
`Notice::Sweep`: the loop runs the per-document check over every file buffer, and the sweep's re-arm (R3).

**The pump and its lane (RFC-0038 slice 6; needs slices 1 and 2).**

- **Started by the scheduler.** `register_lane` starts no thread (`sched.rs:370-389` on `feat/968-worker-pool`),
  and the #2204 gate (the `no_unregistered_threads` test on `test/2204-sched-latency-gate`) fails a
  `thread::spawn` outside `sched.rs`/`sched/` unless `ALLOWED` names its file. The watcher's pump is started by
  a helper in `sched/` (`Scheduler::spawn_pump(key, name, body)`, which registers the lane and spawns
  `ruse-watch`), so no `ALLOWED` entry is needed and later pumps can use it too.
- **Lane key and close.** `LaneKey::Watch`, owner `None` (session-owned, as slice 2's `LaneKey::Lsp`, whose
  `owner()` returns `Option<DocumentId>`). Slice 2's `close_owner(doc)` cannot close a lane with no owner, so
  the scheduler gains `close_lane(key)`, called when the last subscription goes (the pump stops) and at exit.
- **Tick under the kill-switch.** `RUSE_SCHED=tick` makes `arm()` a no-op (`sched.rs:354-358`), so the loop
  polls each lane at its `tick()`; `LaneKey::Watch` ticks at 100 ms, as `LaneKey::Lsp`.
- **Wake.** After #2220 (`fix/2220-waker-key-starvation`, `29c311a8`) a wake signals only a loop that is
  waiting for a key, at most once per wait. A burst still costs a pass per wait, so the pump debounces:
  it gathers tokens and delivers when no new event came for 100 ms, or 1 s after the first if events keep
  coming, then wakes once. A busy directory costs at most one pass per 100 ms quiet window, one per second
  under a continuous storm.
- **Bound and policy.** The pump collects **watched objects**, not names or paths: kqueue file and directory
  tokens, inotify `wd`s (a directory). An inotify event's name is not kept; the loop expands a directory to
  its subscriptions and stats each, which is cheap (one stat per subscription in a directory with activity)
  and keeps the set bounded by the number of armed files plus directories. The lane holds at most one
  undelivered set; if the loop has not taken it, the pump merges into it (set union; an overflow flag sticks).
  That is not slice 2's `CoalesceLatest` (replace the entry of the same key, refuse past the bound): slice 2
  adds a policy `MergeSet` to `Overflow` and to `scheduler.md` §10 for it. The pump never blocks and drops
  nothing that matters.

**Per-document cost on the loop.** A check is a stat; only a moved stat reads and hashes the file, and a
reload re-reads it, all on the loop and outside the 8 ms ingest budget. So:

- an event-triggered read for one document runs at most once per second; a document whose stat moves again
  inside that second is checked at its end (a log flushed every second is read once a second, not per write);
- a file larger than `rj01::LARGE_FILE` (32 MiB, `persist/rj01.rs:60`) is event-checked by stat only; when it
  moved, the read and hash run as a pool job (RFC-0038 slice 3) and the result comes back stamped with the
  stat it was taken against; the reload itself stays on the loop, as today's sweep does it;
- the per-batch cost is recorded in `spec/perf-baseline.yaml` (Tests).

**"Still moving".** The check records the stat before and after the read. If they differ, a writer was still
writing: the result is discarded (no reload, no message) and the document is checked again 100 ms later,
doubling to 1.6 s, after which the sweep owns it. The deadline joins the scheduler's `wait_hint` as
`disk_wake_ms` does.

### R6. When a reload may happen

**What a reload of a clean buffer does to state in flight** [code]. `reload_undoable` replaces the text by one
`Edit::lines_changed` transaction (`document.rs:785-796`, with `sync_undo` before and after); marks, the change
list and the jumplist are carried through the edit (`View::tracked`, `view.rs:70-104`); every view's cursor
and the Insert-session positions are only **clamped** into the new text (`snap_offsets`, `view.rs:19-62`), not
carried, so they keep their byte offset over different text. "Clean" matters: a buffer modified by typing is
never reloaded (W12 instead), so the cases below are those where nothing has been typed in the session yet,
or the session returned to the saved text.

| State in flight in the window showing the buffer | Held as | After a reload | Verdict |
| --- | --- | --- | --- |
| Normal mode | cursor: raw byte offset; marks, changes, jumps: tracked | the cursor keeps its offset, possibly on another line (nvim keeps the line) | surprise (follow-up: keep the cursor's line) |
| Insert, caret not moved since entry | `insert_start`, `insstart` = the cursor (raw) | all three keep the same offset; typing continues there | surprise only |
| Insert after caret keys (still clean) | `insstart`, `insert_col`, `insstart_line` raw (`editor/mod.rs:270-290`), apart from the cursor | `CTRL-U`/`CTRL-W`/`<BS>` stop at a stale `insstart` (`planner/insert.rs:228-233`, `:573-577`); `'fo'` `l` judges a stale line; `'[`/`']` bracket from a stale `insert_start` (`commit.rs:395-401`) | **breaks state** (wrong edit extent, wrong marks) |
| Block insert armed (`CTRL-V` … `I`/`A`/`c`) | `BlockInsert { insert_start, top_left, top_line_start, top_len, … }` raw (`editor/action.rs:63-80`) | on `<Esc>` the typed text is replicated below a stale top line, into lines the user never selected | **breaks state** (edits unselected lines) |
| Replace / Virtual Replace | as Insert, plus `replace_stack` | clean only before the first replaced char: as Insert | as Insert |
| Insert completion (`CTRL-N`) | `Completion { applied, base }` | unreachable: a completion modifies the buffer | — |
| Count or operator pending | in the input engine, no positions | the motion runs from the clamped cursor over new text, after a repaint | surprise |
| Visual / Select | the anchor raw (clamped); `'<`/`'>` tracked | the selection now covers other text (visible) | surprise |
| Command line from that window | the range resolves at execution; `'<,'>` tracked | runs on the new text | surprise |
| Terminal mode | the focused buffer is a terminal, not a file buffer | other buffers are not under an action | — |
| Emacs profile, region active or minibuffer open | the mark raw (clamped) | the region covers other text | surprise |

Undo is not broken: the reload is its own step between what came before and what follows; `.` replays typed
commands, not positions.

**The rule (chosen from the table, not from parity).** A reload of a document **waits while the focused
window shows it with an action pending**: a text-entry session (Insert, Replace, Virtual Replace, a block
insert armed), Visual or Select, an operator or count pending, the command line opened from that window, or
(Emacs) an active minibuffer or prefix. The two state-breaking rows require it; the surprise rows are covered
because the cost is the same (one flag) and a reload under any pending action changes what the action will do.
While it waits, `[disk changed]` shows and no W11 is given (with `'autoread'` a change is silent); on the
first pass that finds no action pending, the document is checked afresh and reloaded. If it was modified in the
meantime, `'autoread'` no longer applies and W12 shows. Buffers not under the pending action reload at once.

**Scope: every trigger.** The breakage is not the watcher's: today's focus gain and idle timer reload in any
mode (§1), so a pause of 4 s inside a block insert, or a focus switch, corrupts the edit now. The rule applies
to watch events, focus gain, the idle sweep and `:checktime` alike (a `:checktime` from `i_CTRL-O` runs with a
session pending and defers too). **Slice 1 is therefore a bug fix that ships first and alone**, with a
reproducer written against today's code. Defense in depth (a follow-up issue): carry `insert_start`, `insstart`
and `BlockInsert`'s offsets through edits as marks are.

**Messages** (W11/W12/E211) show at once in any mode: they change no state. Their codes and wording are
RFC-0041's.

**Parity.** This diverges from nvim 0.12.7, which reloads in Insert mode (`edit.c:430-437`, `autocmd.c:2724-2727`),
and from nvim 0.13.0's watcher. It is justified in D-084 by the table above, and recorded by slice 1 per the
parity process (#1907):

- a row in `docs/parity/neovim.md` "Deliberate divergences": *'autoread' reload during a pending action* |
  nvim reloads at the next check in any mode, Insert included | ruse defers the reload of the buffer under a
  pending action (Insert/Replace, block insert, Visual/Select, operator or count, command line) to Normal mode;
  messages show at once | a reload under a pending action breaks a block insert and Insert's stop points
  (RFC-0043 R6) | persistence-and-recovery §5;
- `spec/PRD.yaml` F-008 notes (the `'autoread'` sentence near the #619 buffer-state note): "…re-read as one
  undoable change, deferred while the buffer has a pending action (RFC-0043)";
- `spec/config-schema.yaml` `editor.autoread` desc (`:145`): add "A reload of the buffer under a pending action
  (Insert, Visual, an operator, the command line) waits for Normal mode (D-084)."

**The judged event.** After each check the session emits `FileChanged { doc, state, reloaded }` internally:
the hook point for `FileChangedShell`/`FileChangedShellPost` when ruse has autocmds, for Emacs's
`after-revert-hook`, and for plugin subscriptions (§ Fit 3). Nothing consumes it in this RFC's slices but the
`:checkhealth` counters and the tests.

### R7. `files.watcher`

| Value | OS watch | Idle sweep (4 s) | After Ex/shell, `:checktime`, focus gain, before save |
| --- | --- | --- | --- |
| `native` (default) | yes, where R2-R5 allow (Emacs profile: only with `editor.autoread`) | yes (the fallback) | yes |
| `poll` | no | yes | yes (today's triggers: the rollback) |
| `off` | no | **no** | yes |

`scope: workspace` as today; a change applies to subscriptions made after it. R6's rule holds under all three.
`RUSE_SCHED=tick` does not change it.

### R8. Spec and doc changes (made by the slices that ship them, AGENTS.md)

- Slice 1: `docs/parity/neovim.md`, PRD F-008 notes and `editor.autoread` desc as in R6; `files.watcher` desc
  gets R7's table and loses "not yet runtime-wired" (`files.exclude` keeps it); XPLAT-005 note; the stale
  PERSIST-001 note (`design-requirements.yaml`: "no mtime/hash check") corrected to #938's judge.
- Slice 2: **DEP-WATCH** `usage: own`, purpose "open-file watcher: own kqueue (macOS) and inotify (Linux)
  backends behind `FileWatcher` (D-084)", `alternatives: [notify 9 (wrapped; the directory-watching
  candidate, its own RFC), polling sweep (own)]`, `exit_strategy: FileWatcher trait swap`; **CAP-WATCHER**
  `implementation: own`, `prd: [F-008]`; `scheduler.md` (`LaneKey::Watch`, `MergeSet`, `spawn_pump`,
  `close_lane`); `apps/tui/src/watch/**` and its tests join the platform-sensitive paths
  (`github-workflow.md` §6, AGENTS.md).
- Slice 3: XPLAT-005 evidence and status `partial` (NFD half: #2217).
- The acceptance PR: RFC-0038's slice table row 6 becomes "#1012 | **v0.2.19** | … | **needs 1, 2**" (slice 1's
  lanes and waker, slice 2's owner-less lane key and lane policies).

### R9. `:checkhealth`

A "files" section: the setting and backend; per file buffer `watched` or `polled (<reason>)`; each budget
unit in use against its cap and the kernel limit it hit, if any (`max_user_watches`, `max_user_instances`,
`RLIMIT_NOFILE`); sweeps caused by overflow; reloads deferred and done.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? |
| --- | --- | --- | --- | --- |
| 0 | #1012 | v0.2.19 | this RFC, D-084 | — |
| 1 | new (bug) | v0.2.19, first | **R6's rule for today's triggers**: the reproducer (block insert + focus gain; Insert after caret keys + idle reload; `CTRL-U` stop), the deferral, the parity row and spec notes; `pty_disk_changed.rs`'s trigger tests pinned to `files.watcher = poll` once slice 2 lands | yes: a bug fix with no watcher |
| 2 | #1012 | v0.2.19 | `watch` module, trait, `Fake`, subscriptions, per-document checks with the rate limit and still-moving re-check, the judged event, `files.watcher` wired; kqueue backend; `spawn_pump`, `close_lane`, `MergeSet`, `LaneKey::Watch`; `:checkhealth` section; DEP-WATCH, CAP-WATCHER, platform-sensitive paths | needs 1 and RFC-0038 slices 1-2 (and #2220) |
| 3 | #1012 | v0.2.19 | inotify backend: directory watches, `IN_Q_OVERFLOW` → sweep, `EMFILE`/`ENOSPC` → polled, `f_type` detection; Linux measurements (Q1); XPLAT-005 evidence | needs 2 |

Slice 3 may slip a release without harm: Linux keeps today's sweep.

### Tests

- **R6** (every platform, required CI; slice 1): with a changed file and a clean buffer, a block insert
  armed (`CTRL-V jj I`) survives a `FocusGained` and an idle reload: `<Esc>` replicates onto the selected rows
  only; after caret keys in Insert, `CTRL-U` stops where it would without the reload; Visual, operator-pending
  and command-line cases defer; typing in between yields W12 at `<Esc>`; a non-focused buffer reloads at once;
  `:checktime` via `i_CTRL-O` defers. Each written first against today's code (the state-breaking ones must
  fail there).
- **Unit, fake backend** (slice 2): a clean buffer re-reads, a modified one gets W12, a deletion E211; a
  duplicate event costs a stat; a lost event is found by the sweep; own saves (rename-over and in place) are
  silent; a token for a wiped buffer is ignored; `Sweep` checks all; a torn read is discarded and retried;
  the per-document rate limit holds; a file over `LARGE_FILE` hashes on the pool; the budget polls the excess,
  promotes on focus, and reports the kernel limit; `poll`/`off` arm nothing and `off` drops the idle deadline;
  the Emacs profile arms nothing until `editor.autoread` is on.
- **Platform** (real kernel, temp dir; slices 2-3): rename-over, in place, truncate, append, delete,
  re-create, rename-away, a hard-link write (kqueue), **the parent directory renamed away and re-created, removed
  and re-created, and replaced by a rename** (§2's three rows: the file is watched again and a later write is
  seen), a symlinked file; a FIFO is `Polled(NotRegular)`; event-to-check under 250 ms after the last write;
  fds and threads back to baseline after many open/close cycles; a forced cap of 2 polls the third file;
  Linux: an exhausted `max_user_watches` (a test-only cap) polls. Linux runs in the required `rust` job.
  **kqueue runs only on macOS**: `rust-macos` is not required, so slice 2 adds `apps/tui/src/watch/**` and its
  test file to the platform-sensitive paths, which makes the lead wait for `rust-macos` on any PR touching
  them, and the maintainer's pre-push `verify --full` runs them on macOS.
- **Gates:** the `no_unregistered_threads` test (#2204) passes with no new `ALLOWED` entry; the thread test of
  RFC-0038 slice 3 runs with `files.watcher = poll` and a new case asserts 3 threads (main, watchdog,
  `ruse-watch`) with a watched file; the `sched_latency` bench (#2204) gains "keys paint during a directory
  storm" (a script rewriting files beside an open one, key-to-paint p99 recorded).
- **Perf:** check cost per batch at 1, 100 and 1,000 watched buffers; idle passes with 100 watched buffers
  (zero without events).

## Side effects and mitigations

- **One more thread** while any file is watched: owned by the scheduler, started with the first subscription,
  stopped with the last; folded into the loop's own `poll` once ruse owns its tty reader (RFC-0030,
  unmerged). The idle-thread baseline with a watched file is 3.
- **Busy directories** cost at most one pass per 100 ms quiet window and a stat per subscription there.
- **Per-user inotify limits** are shared: ruse takes one instance and at most 256 watches, and polls when
  others took the pool.
- **A deferred reload** where nvim would reload at once; `[disk changed]` shows meanwhile.
- **`files.watcher = off` now also stops the idle sweep**, as its description always promised.

## Rollback

`files.watcher = "poll"` (per user or workspace, no rebuild) restores today's triggers. A revert of slices 2-3
removes the watcher; slice 1 is a bug fix and stays. No format, protocol or persistent state changes.

## Reference Invariants

INV-SCHED-1, INV-FAIL-BOUNDED, INV-ASYNC-ORDER, INV-NO-GLOBAL-STATE, INV-TXN, INV-UNDO, INV-ORIGIN,
INV-CAP-DEGRADE, INV-PLUGIN-NO-CORE: how each is met is in [§ Fit 5](#fit-with-ruses-long-horizon-commitments).
Message codes and wording: RFC-0041 (D-082).

## Failure modes & Recovery

- **Events lost** (overflow, network FS, a missed re-arm): the sweep finds the change within 4 s of idleness or
  at the next focus gain, command or `:checktime`, and re-arms.
- **Spurious or duplicate events:** a stat each; the judge says `Same`.
- **The pump exits:** its lane closes; the loop logs once, sweeps, and subscriptions are `Polled(Error)` until
  re-armed by the sweep.
- **A torn read:** discarded (R5).
- **Pre-existing, not introduced:** `Seen::of` (`disk.rs:68`) pairs the hash of the bytes ruse wrote with a stat
  taken after the write returns; another writer in that window (microseconds) would be recorded as ruse's own.
  A follow-up, not fixed here.

## Security impact

None new beyond metadata ruse already stats. A workspace config can set `files.watcher = off` (scope
`workspace`, not `security_locked`): it removes the watch and the idle sweep, never the before-save conflict
check, so a save still never overwrites an external change silently.

## Performance impact

An idle editor with watched files does not wake. A change costs one batch, a stat per affected subscription
and at most one read and hash per document per second (on the pool past 32 MiB). The sweep is unchanged and is
being cut by #2219.

## Compatibility & Migration

No format or protocol change. `files.watcher` keeps its values and default; `off` gains its documented
meaning. R6 changes when a reload happens during a pending action, under every trigger.

## Observability

`watch.armed`, `watch.polled` (reason, limit), `watch.overflow`, `watch.pump.exited`, `watch.reload.deferred`
through `tracing`; the `:checkhealth` section (R9).

## Alternatives

Options A-C above. **Debounce at a loop deadline** (each event wakes the loop, which sets a deadline): simpler,
but one pass per wait during a burst; kept as the fallback if the pump's debounce is hard to test. **Watching
only the directory on macOS** (no per-file fd): halves fds, but misses in-place writes (§2), the commonest
external edit. **Name filtering in the pump on Linux** (a read-only snapshot of watched names per `wd`):
fewer stats, but shared state between pump and loop and a set bounded by names, not by subscriptions.
**Fixing R6's breakage by carrying the Insert positions through the reload** instead of deferring: fixes the
two breaking rows but not the surprises; recommended as defense in depth, not instead.

## Rejected approaches

- **`notify` now (B):** crate-owned threads (W3), three licenses outside `deny.toml` (W6), its own failure at
  the soft limit (W4). The candidate for directory watching, decided in its own RFC.
- **Polling only (A) as the end state:** seconds of latency, or wake-ups for nothing.
- **Trusting events without the sweep:** anti-patterns REMOTE 12, XPLAT 5.
- **Reloading under a pending action as nvim does:** breaks a block insert and Insert's stop points (R6).
- **Raising `RLIMIT_NOFILE` at start:** a process-wide change inherited by every child, for kqueue only (R5).

## Trade-offs

- Two backends to own, kqueue tested only on the non-required macOS runner and the maintainer's machine.
- +1 owned thread while files are watched, until RFC-0030.
- If the directory-watching RFC adopts a crate, open files may move onto it and this backend go: the trait is
  the exit strategy, not a promise to keep two implementations.
- A divergence from nvim's reload timing, recorded in D-084 and the parity table.
- No directory watching yet: a new file beside an open one, a file tree, LSP `didChangeWatchedFiles`.

## Re-evaluation conditions

- **A directory-watching consumer is scheduled** (LSP registration, CAP-FILE-TREE-UI, a search index, the
  remote agent's tree): write that RFC; measure `notify` again against an own tree watcher behind
  `watch_tree`.
- **Remote watching (#668) is designed:** implement `FileRef::Remote` and the agent judge as § Fit 1 describes.
- **ruse owns its tty reader** (RFC-0030, unmerged): fold the kernel fd into the loop's `poll`, drop the pump.
- **Windows or BSD support is scheduled:** their backends behind the same trait and budget model.
- **The budget bites:** `:checkhealth` shows `Polled(Budget)` in normal use.

## Open questions

1. **Linux is not measured.** Every figure here is macOS. Slice 3 measures each save pattern, overflow
   recovery, an exhausted `max_user_watches`, and WSL2 and Docker before it ships; *recommendation:* in its PR
   and this RFC's appendix.
2. **Which actions defer.** R6 defers under every pending action; the minimum the analysis requires is a
   text-entry session (Insert/Replace/block insert). *Recommendation:* every pending action (same cost, no
   surprise).
3. **Fixed budget or a raised `RLIMIT_NOFILE`** (R5). *Recommendation:* the fixed budget, read from the soft
   limit.
4. **The Emacs profile without auto-revert:** arm no watches (recommended: as Emacs, no thread) or watch to
   keep `[disk changed]` fresh between sweeps?
5. **The debounce and rate constants** (100 ms quiet, 1 s max, 1 read per document per second, re-check
   100 ms → 1.6 s, 256-directory inotify cap): fixed, no config key, revisited with slice 2-3 measurements.
6. **virtiofs:** poll it (this RFC) or watch it natively as Zed does? *Recommendation:* poll until slice 3
   measures host-side edits under Docker Desktop.
7. **BSD:** poll until a CI runner exists (recommended), or compile kqueue untested.

## D-record draft

See `spec/DECISIONS.md` D-084 (open; this PR adds it as proposed). The acceptance PR marks it decided, moves
this RFC to `accepted/`, and corrects RFC-0038's row 6 (R8).

## Changes since review

Revision 2 answers the independent review (NOT READY) and the maintainer's direction of 2026-12-11 ("double-check
the design first; nvim doing it is not the answer"; "handle not only macOS but the others too"; check the fit
with the project's long-horizon commitments):

- **R6 rewritten from first principles:** a table of what a reload does to each pending state, read in code;
  two rows break state today (a block insert; Insert stop points after caret keys); the rule defers under every
  pending action, for every trigger; slice 1 becomes a bug fix that ships first; the parity divergence is
  recorded per #1907 (neovim.md row, PRD F-008 note, `editor.autoread` desc) and justified in D-084, not via
  RFC-0017.
- **Emacs profile:** `autoread` is off there (`session.rs:379-388`); R6 and R7 say what `editor.autoread` on
  does and that no watch is armed without it (Q4).
- **One budget model for every platform** (R5): kqueue fds, inotify instances and watches shared per user,
  Windows handles; kernel refusals → polled; fixed budget vs raising `RLIMIT_NOFILE` compared.
- **Bounded Linux set:** the pump collects directories (`wd`s), not names.
- **macOS directory watch** includes `NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`, re-opens at the path; the sweep
  re-arms by `(dev, ino)`; three directory-replacement rows measured (§2) and tested.
- **The pump vs the code:** started by `sched/`'s `spawn_pump` (the #2204 gate), `close_lane(key)` for an
  owner-less lane, `LaneKey::Watch` tick under `RUSE_SCHED=tick`, the #2220 waker, `MergeSet` instead of a
  misnamed `CoalesceLatest`, a `sched_latency` storm case.
- **Long-horizon fit** (new section): remote agent (`FileRef`, judge where the file is, sweep on resume), both
  profiles, plugins (`WatchOwner`, judged events), every platform, the DRs and invariants touched, better than
  vanilla.
- Also: per-document read rate limit and `LARGE_FILE` on the pool; `pty_disk_changed.rs` pinned to `poll`;
  symlinks on Linux; `S_ISREG` only; Zed's virtiofs exception; AFS magic `0x6B414653` (kafs) added;
  `IN_MOVE_SELF` removes the watch; RFC-0041 instead of INV-STATUS; R8 moves RFC-0038 row 6 to v0.2.19; the
  temp name carries the pid; the stale PERSIST-001 note.

## Appendix: probes

- **`kq2`** (this RFC's author, [measured]): Rust with `libc` 0.2.191 only, debug build, APFS temp directory.
  `src/main.rs`: `f.txt` and its directory opened `O_EVTONLY | O_CLOEXEC`, registered `EVFILT_VNODE`,
  `EV_ADD | EV_CLEAR`, `NOTE_WRITE | DELETE | RENAME | ATTRIB | EXTEND`, drained with a 150 ms timeout after
  each step; `statfs` on `/`, the temp directory and `/dev` → `apfs`, `apfs`, `devfs`, all `MNT_LOCAL`.
  `src/bin/dirs.rs`: the same with `NOTE_REVOKE`, for a directory renamed away / removed / replaced by a
  rename, each re-created with `f.txt`, then a write to the new file. Output: §2's last three rows.
- **The study's probes** ([study], re-read, not re-run): `kq-probe` (nine save patterns, a symlink, fd cost at
  200 and 5,000 files), `kq-probe/src/bin/sweep.rs`, `notify-probe` (save patterns, threads via `ps -M`,
  1/20/30/200 watches), `notify-probe/src/bin/storm.rs`.
- **Upstream sources** [cited]: nvim 0.12.7 at `96097f57` (`fileio.c` `check_timestamps`, `edit.c:430-437`,
  `autocmd.c:2724-2727`); nvim 0.13.0 `runtime/lua/nvim/autoread.lua`; Emacs 31.1 `lisp/autorevert.el`,
  `lisp/userlock.el`, `src/filelock.c`; the study's copies of Zed `fs_watcher.rs`, Kakoune `main.cc` and
  `client.cc`, Helix `file_event.rs`, rust-analyzer `config.rs`.
- **Limits:** `launchctl limit maxfiles` → `256 unlimited`; `ulimit -n` in the probes' shell → 1048576;
  `kern.maxfilesperproc` → 122880.
