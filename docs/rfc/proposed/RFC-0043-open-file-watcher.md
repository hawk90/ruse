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
  and when an `'autoread'` reload may land: at the check, carrying the cursor and the Insert-session
  positions through it, except while a key sequence is in flight or a state the reload cannot carry is
  pending (a macro replay, an open undo block or nested Ex line, a block insert, a `:s///c` confirm loop). Code analysis shows today's reload
  breaks those states, so that slice ships first as a bug fix.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/persistence-and-recovery.md
  - ../../design/scheduler.md
  - ../../design/remote-runtime.md
  - ../../design/config-model.md
  - ../../design/query-and-snapshot.md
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

Evidence tags: **[code]** read at `main` `2afab6fc` (line numbers there) or on the local branch named;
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
`'autoread'` reload lands at the check, in any mode and either profile, and carries every view's cursor, the
Visual anchor or Emacs mark, and the Insert-session positions through its edit, re-seating a session whose
start the edit replaced at the cursor. It waits only while a key sequence is in flight (an operator, count or
prefix) or while a state it cannot carry is pending: a macro or `@:` replay, an open undo block or nested Ex
line (`:normal`, `:g`), an armed block insert, a `:s///c` confirm loop. That rule applies to every trigger and is a bug fix, because a reload today breaks those states
and Insert's stop points ([§ R6](#r6-when-a-reload-may-happen)). `files.watcher`: `native` (events + sweep),
`poll` (sweep only, the rollback), `off` (explicit triggers only). No crate is added; `notify` stays the
candidate for directory watching, decided in its own RFC.

## Motivation / Problem

### 1. Premise check on `main` (`2afab6fc`)

**How a change on disk is noticed today** [code]:

- `Session::check_disk(announce)` (`apps/tui/src/app/session/disk_watch.rs:58`) stats every file buffer's
  file through `persist::disk::check` and announces the first that newly differs: W11 (unmodified), W12
  (modified too), E211 (gone), the focused buffer first. With `'autoread'` an unmodified buffer whose file
  changed is re-read inline, in any mode, as one undoable change (`autoread`, `:122`;
  `Workspace::reload_undoable`, `crates/core/src/workspace/buffers.rs:187`).
- It runs after every Ex command, announcing only after an external one or `:checktime` (`ex_line.rs:297`);
  on `FocusGained`, in any mode (`event_loop.rs:698-701`); and on an idle timer 4000 ms after the last key and
  the last check (`idle_disk_check`, `disk_watch.rs:142`; `persist/journal.rs:58`), folded into the poll
  timeout (`disk_wake_ms`, `disk_watch.rs:211`; `frame.rs:644`).
- **Profiles** [code]: the Vim and Native profiles start with `'autoread'` on; the Emacs profile starts with it
  off, as Emacs's `auto-revert-mode` is off (`start_ui_opts`, `app/session.rs:389-398`, #619) and says
  nothing (`disk_watch.rs:94-96`); its `C-x C-f` on a changed file says "File … changed on disk.  C-x x g to
  load new contents" (`emacs_files/visit.rs:149`). `editor.autoread` can turn it on in either profile
  (`set_exec/config.rs:35`).
- **There is no OS watcher.** `files.watcher` is loaded but unread (`spec/config-schema.yaml:174`);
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
- The events are transport-neutral in kind (`Check`, `Sweep(cause)`), not in content: `WatchOwner::Buffer(
  DocumentId)` and the kernel tokens are process-local (ID-003). The agent runs the same backend code on the
  remote host (it is the same binary, `ruse agent`), keeps its own token table, and sends `Check(resource)`
  naming the F-017 resource and `Sweep(cause)`; the client maps a resource back to its local owners.
- **The judge runs where the file is.** For a remote buffer the stat and hash are the agent's (it has the
  bytes; shipping them to hash would defeat the point): the client sends "check `resource` against
  `(stat, hash)`", the agent answers `Same | Changed | Gone`. The session calls the judge through one
  `Judge` seam per `FileRef` kind; `persist::disk` is the local one.
- **Remote verdicts wait like local ones.** An agent's `Changed` reply is an async result stamped under D-080
  (`Stamped { doc, base }`): one that comes back `Behind` (the buffer changed since the request) is dropped and
  judged again. One that arrives while an R6 deferring row holds enters the same reload-wanted set and, once the
  row clears, is judged afresh with a new round trip, never applied from the old reply.
- **Disconnect = events lost.** On resume the client issues `Sweep(Resumed)` for that session's buffers
  (REM-WATCH-2), as an inotify overflow does locally. A remote host without a working watcher reports its
  subscriptions as polled, shown as degraded (INV-CAP-DEGRADE).
- Ids: subscription tokens, `WatchOwner` and `DocumentId` are process-local and never cross the wire
  (ID-003); the protocol names resources (`FileRef::Remote`'s resource), as the judge request above does.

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
current and no thread runs (Q4). Under Emacs with `editor.autoread` on, the reload follows R6's per-profile
predicate. That predicate reads no core `Mode`: an Emacs session sits in core `Mode::Insert` for good after its
first printable key (`normal_keys.rs:427-428`), so a mode test would defer every Emacs reload forever. Only a
pending prefix key defers it; an active region or an open minibuffer does not, as in Emacs's
`auto-revert-handler`, which tests neither (`autorevert.el:817-845`, Emacs 31.1).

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
| CACHE-001, CACHE-003 (each cache names its invalidation source; dropping one is safe) | the mount verdict and the subscription table join the inventory as C7 and C8 (R8); `persist::disk`'s seen-table is a record, not a cache; a search index or file tree uses `watch_tree` later |
| SCHED-003 (coalesce duplicates) | events coalesced per watched object and per document |
| ID-003 (no process-local id in a protocol) | tokens stay local; the agent protocol names resources |
| RIR-004 (stable resource handles, not raw paths) | `FileRef` is the handle seam |
| INV-SCHED-1 | the pump is started and owned by the scheduler (R5) |
| INV-FAIL-BOUNDED | budget, overflow → sweep, pump death → polled |
| INV-ASYNC-ORDER, D-080 | notices applied on the loop in delivery order; stale tokens dropped; the pool hash is `Stamped` and `Lag::Exact` (R5) |
| INV-NO-GLOBAL-STATE | the subscription table is the session's |
| INV-TXN, INV-UNDO, INV-ORIGIN | a reload is one undoable transaction with origin `Reload` (`document.rs:785-796`) |
| INV-CAP-DEGRADE | unwatchable → polled, shown in `:checkhealth` |
| INV-PLUGIN-NO-CORE | plugins get judged events only |
| LSP `didChangeWatchedFiles`, CAP-FILE-TREE-UI, search indexes | deferred to the directory-watching RFC (`watch_tree`) |

**6. Better than vanilla where it costs little.** No external change lost (a modified buffer gets W12 and a
refused save); no false W11 (own saves recorded; torn reads discarded); a reload keeps the cursor and the
Insert session on their text instead of their byte offset, and never lands inside a replay, a block insert,
a confirm loop or a half-typed command;
`:checkhealth` says per file whether it is watched or polled and why, and how much of each budget is used.

## Guide-level explanation

- Another program changes a file you have open: about a tenth of a second after it stops writing, ruse
  looks. Vim profile: an unmodified buffer is re-read (`'autoread'`), a modified one gets W12, a deleted file
  E211. Emacs profile: nothing changes unless `editor.autoread` is on, then the buffer is reverted.
- The re-read happens in any mode, Insert included, so you see the new text before your next key; the
  cursor and an Insert session stay on the same text when the change is elsewhere in the file. It waits only
  while a command is half typed (an operator or count waiting for its motion, an Emacs prefix), while a macro
  replays, while a block insert is armed or while `:s///c` asks; `[disk changed]` shows meanwhile. If the
  buffer was modified by then, you get W12 instead and a save without `!` is refused.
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

**`files.exclude` does not apply to open files.** Its globs (`.git`, `node_modules`, `target`,
`config-schema.yaml:175`) hide paths from the tree, search and directory watching, where a match saves work
nobody asked for. An open buffer is a file the user asked for by name (`.git/COMMIT_EDITMSG`, a generated file
under `target/`), and an unwatched one is still swept, so excluding it would only make its change arrive later.
`watch_tree` will apply the globs; R8 says so in the key's description.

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
  (kafs `0x6B414653`, OpenAFS `0x5346414F`), CODA `0x73757245`, GPFS `0x47504653`, Lustre `0x0BD00BD0` } →
  `Polled(Mount)`. Most values are `linux/magic.h`'s; GPFS and Lustre are out of tree, taken from their
  vendors' headers [cited by the review, not re-read]. NFS, SMB, CIFS, SMB2, FUSE and V9FS match Zed's list
  (`fs_watcher.rs` [cited]); unlike Zed, virtiofs is polled (Q6).
- A `statfs` error → `Polled(Error)`.
- **A list of remote types, not of local ones.** An allowlist of local types (ext4, xfs, btrfs, tmpfs,
  overlayfs, f2fs, zfs, bcachefs, …) was weighed. A miss costs little either way, because the sweep runs for
  every subscription whatever the verdict: a remote type missing from the denylist is watched natively, sees
  local writes and gets remote writes from the sweep, as a polled one would, only `:checkhealth` says
  `watched`; a local type missing from an allowlist is polled, which costs every user of it the latency this
  RFC exists to remove. The denylist fails toward the cheaper miss. `:checkhealth` prints the `f_type` (Linux)
  or `f_fstypename` (macOS) of each polled or watched directory, so a missing remote type is reportable.
- **The cache.** The verdict is cached per watched directory, keyed by the directory's `(dev, ino)`, and
  dropped with the directory watch or when the sweep's re-arm (R3) finds another `(dev, ino)` at the path (a
  mount over it changes the device). It joins the cache inventory (R8).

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
  moved, the read and hash run as a pool job (RFC-0038 slice 3). That is an async result under D-080's one
  freshness rule (`crates/core/src/stamped.rs`): the job returns `Stamped { doc, base, payload }`, `base` the
  document's revision when the job was queued and the payload the disk stat before and after the read, the
  hash and the bytes. Its kind is `Lag::Exact`: `Current` applies it (the reload, still on the loop, R6 deciding
  when); `Behind` (the buffer changed meanwhile: a reload would now overwrite that change) and `Gone` (the
  buffer was wiped) drop it, and the next check judges again, giving W12 for a modified buffer; `Latest` keeps
  a slow older job from applying after a newer one. On top of the revision, the payload's stat must still be
  the file's stat at apply time, or the result is a torn or superseded read and "still moving" below applies.
  The drop counts join the `replies:` freshness rows of `:checkhealth`;
- the per-batch cost is recorded in `spec/perf-baseline.yaml` (Tests).

**"Still moving".** The check records the stat before and after the read. If they differ, a writer was still
writing: the result is discarded (no reload, no message) and the document is checked again 100 ms later,
doubling to 1.6 s, after which the sweep owns it. The deadline joins the scheduler's `wait_hint` as
`disk_wake_ms` does.

### R6. When a reload may happen

**What a reload of a clean buffer does to state in flight** [code]. `Workspace::reload_undoable`
(`crates/core/src/workspace/buffers.rs:187`) calls `Document::reload_tracked` (`crates/core/src/document.rs:785-796`):
one `Edit::lines_changed` transaction (the shared head and tail kept, the middle replaced, `edit.rs:58`) with
`sync_undo` before and after (`:791`, `:793`) and `mark_saved`. Marks, the change list and the jumplist are
carried through that edit (`View::tracked`, `view.rs:70-104`); every view's cursor, the Visual anchor, the Emacs
mark and the Insert-session positions are only **clamped** into the new text (`snap_offsets`, `view.rs:19-62`),
so they keep their byte offset over different text. The Insert-session fields and the block insert are **per
View** (`block_insert`, `editor/mod.rs:159`; `insert_start`, `insstart`, `insstart_line`, `:277-291`; reset per
View at `view.rs:207`, `:236-239`), so a View that is not focused can hold them too. "Clean" matters: a buffer
whose undo state is not the saved one (`is_modified`, `document.rs:770-772`) is never reloaded (W12 instead), so
the cases below are those where nothing has been changed since the last save or read.

| State in flight in any View of the buffer, or in the session | Held as | After a reload today | Verdict |
| --- | --- | --- | --- |
| Normal mode | cursor: raw byte offset; marks, changes, jumps: tracked | the cursor keeps its offset, possibly on another line | surprise |
| Insert, caret not moved since entry | `insert_start`, `insstart` = the cursor (raw) | all three keep the same offset; typing continues there, wherever that now is | surprise |
| Insert after caret keys (still clean) | `insstart`, `insert_col`, `insstart_line` raw (`editor/mod.rs:277-291`), apart from the cursor | `CTRL-U`/`CTRL-W`/`<BS>` stop at a stale `insstart` (`planner/insert.rs:230`, `:573`); `'fo'` `l` judges a stale line; `'[`/`']` bracket from a stale `insert_start` (`commit.rs:395`) | **breaks state** (wrong edit extent, wrong marks) |
| Block insert armed (`CTRL-V` … `I`/`A`) | `BlockInsert { insert_start, top_left, top_line_start, top_len, … }` raw (`editor/action.rs:68`) | on `<Esc>` the typed text is replicated below a stale top line, into lines the user never selected | **breaks state** (edits unselected lines) |
| Replace / Virtual Replace | as Insert, plus `replace_stack` | clean only before the first replaced char (the stack is empty): as Insert | as Insert |
| Insert completion (`CTRL-N`) | `Completion { applied, base }` | unreachable: a completion modifies the buffer | — |
| A macro or `@:` replay in progress (`@{reg}`, `@:`, a count of them) | the replay queue; one undo block per replay (#1496) | each replayed key runs a full loop pass, the idle check and the frame before the next key (`event_loop.rs:221-238`; queued keys first, `replay.rs:20-40`), so a reload lands between two replayed keys: the rest of the replay runs on text it was not recorded against and that no frame showed (a replay paints less often, `replay.rs:12-13`); a replay that had brought the buffer back to its saved state has its one undo block cut in two by the reload's `sync_undo` | **breaks state** (wrong text edited; undo block split) |
| `:s///c` confirm loop | `Confirm { subs, answers }`: the matches found on the old text, the answers so far (`ui/prompts.rs:29-44`); the buffer is untouched until the loop ends | the loop ends by running the `:s` again with the answers (`prompts.rs:116-117`), so each answer lands on whatever match now has its index | **breaks state** (answers applied to other matches) |
| An open undo block on the document: a `:normal` or `:g` line (`as_normal`, `nested.rs:221-228`; `:g` runs through it, `nested.rs:342-350`, `:420`), a replay's block until the pass after its last key, the recovery offer's synchronous group (`apply_recovery`, `dispatch/open.rs:194-208`) | `Document::undo_block` (`in_undo_block`, `document.rs:555`); inside it `Document::apply` forces `GroupHint::JoinPrev` (`:443-446`) | the check runs after every Ex command, nested ones too (`ex_line.rs:297`), so a nested `:checktime`, or an Ex command run by a replay's last key, reloads while the block is open: the reload's `sync_undo` (`:791`, `:793`) does not stop the forced join, so the reload becomes part of the block (its first change, if the block had none yet), the block's later changes join it, and `mark_saved` marks a node in the middle of the group; `:normal` also suspends the replay queue (`nested.rs:221`), so `Session::replaying` is false there | **breaks state** (one `u` takes back the reload and the user's edits together; the saved node sits inside a group) |
| Count, operator, register or prefix pending (`2d`, `"a`, `g`, `[`, Insert's `CTRL-R`/`CTRL-O`/`CTRL-X`, an Emacs `C-x`/`M-g`/`C-u` prefix) | in the input engine (`InputEngine::pending`, `input/mod.rs:502`), no positions | the rest of the command, typed against the old text before a repaint could be read, runs from a clamped cursor on new text | **edits unseen text** (the key is in flight) |
| Visual / Select; Emacs region active | the anchor or mark raw (clamped); `'<`/`'>` tracked | the selection covers other text, repainted before the next key | surprise |
| Command line or Emacs minibuffer open | the typed line; ranges resolve at execution; `'<,'>` tracked | the line runs on the new text, which the frame behind it shows | surprise |
| Terminal mode | the focused buffer is a terminal, not a file buffer | other buffers are not under an action | — |

Five rows break state today and are a bug, under today's triggers (focus gain, the idle timer, `:checktime`
from `i_CTRL-O`, a `:checktime` inside `:normal`, `:g` or at the end of a replay); the watcher would make them
likely, as its notices drain on every pass. Undo is **not** untouched, contrary to revision 2: the replay row
splits its undo block and the undo-block row joins the reload into one. A reload under a clean Insert
session splits nothing the session typed (it typed nothing: the buffer is at its saved node); the session's
later typing is one step after the reload.

**Three ways to place a deferred reload** (the review's B3). Deferring has a cost the rows above do not show:
a reload deferred past the user's next change can no longer happen, because the buffer is no longer clean.
The common case is: enter Insert, switch to another window, `git checkout`, come back, type. A deferred reload
becomes W12 at the next check and `:w` is refused (#938); the user's typing now sits on a stale base, and the
way out is `:e!` (losing the typing) or `:w!` (losing the checkout) or a manual merge. Judged by user data
safety (no user text lost, no edit applied to text the user did not see), least surprise and better than
vanilla:

- **(a) Defer every pending action until Normal mode** (revision 2). Safe for state, but it turns the common
  case into W12, a refused save and a manual merge, for an Insert session or a command line that can last
  minutes. Under the Emacs profile, which sits in core Insert, it never reloads at all. **Rejected.**
- **(b) Defer only the state-breaking rows** (moved-caret Insert, block insert, replay). Better, but moving the
  caret inside Insert (arrows, `CTRL-O` motions, the mouse) is ordinary, so the common case still hits W12
  whenever the user moved before switching away. Deferral is the wrong repair for that row: its positions can be
  carried. **Rejected as stated; kept for the rows that cannot be carried.**
- **(c) Run the deferred check just before the first modifying command, then re-seat the Insert positions at
  the cursor.** It never loses the reload, but it lands it at the worst moment: in the same pass as the key
  that edits, after the user aimed at the old text and before any frame shows the new one, so the first edit
  goes onto text the user never saw. It needs a "will this command modify" answer before the command runs,
  which the `Command` boundary does not give, and it puts a stat, read and hash on the key path. Once the
  positions can be carried, deferring a long-lived state protects nothing and only hides the new text.
  **Rejected.**
- **(d) Recommended: reload at the check, carrying what can be carried; defer only what cannot be carried or
  is in flight.** The reload lands when ruse looks (an event, focus gain, idle, `:checktime`), the frame shows
  the new text before the next key, and the positions follow their text:
  - every View of the document has its cursor, its Visual anchor and Emacs mark, and its Insert-session
    positions (`insert_start`, `insstart`; `insert_col` and `insstart_line` re-derived) carried through the
    reload's edit (`View::tracked`). **A position goes with the byte it sits on.** `Edit::lines_changed` keeps a
    head `[0, h)` that ends at a line start and a tail `[t, old_len]`, and replaces `[h, t)`. A position
    `p < h` is unchanged; `p >= t` (end of file included) is carried by the length difference, so with a pure
    insertion (`h == t`) a position at `h` moves down with its line; `h <= p < t` is in the **middle**, its bytes
    replaced, so a position exactly at the start of the first changed line counts as middle;
  - a cursor, Visual anchor or Emacs mark in the middle keeps its line and column, clamped to the new text, as
    nvim restores the cursor's line and column and checks it (`buf_reload`, `fileio.c:3146`, `:3227-3228`), so a
    selection keeps its shape instead of collapsing onto the edit boundary. At `p == h` that rule and the head
    rule give the same offset (the same line, column 0); the difference is the next point;
  - a session whose `insert_start` or `insstart` lies in the middle (at `h` included: the line it began on was
    replaced) is **re-seated at the cursor**, as if Insert began there (`insert_jumped` cleared);
  - it **waits** while a deferring row of the predicate below holds. The wait is held in a per-document
    **reload-wanted set** on the session: a check that finds a change while a row holds (a watcher notice
    consumed then, the idle sweep, focus gain, `:checktime`, a remote agent's verdict) adds the document to it;
    `Lifecycle::BufferWiped` removes it. On the first pass in which no row holds, every document in the set is
    judged afresh (a new stat, and read and hash if it moved) and reloaded if still clean (W12 if not). Without
    the set, a notice consumed during the wait would be lost until the next sweep, up to ~4 s of idleness;
  - Replace adds nothing: clean means its stack is empty.

**The predicate, per profile.** It reads no core `Mode` (the Emacs profile is in core `Mode::Insert` for good
after its first printable key, `normal_keys.rs:427-428`; profile tests feed that mode):

| Defers the reload of | Vim and Native profiles | Emacs profile | Why it cannot be carried |
| --- | --- | --- | --- |
| every document | a macro or `@:` replay in progress: keys queued (`Session::replaying`) **or its undo block not yet closed** (`Session::macro_undo` is `Some`: the block closes on the pass after the last key, `replay.rs:35-38`, so an Ex command as the last key, `@:` included, is still inside it) | the same, when keyboard macros come (none today) | a replay can switch buffers; its keys were recorded against the old text; its one undo block |
| the document holding it | an open undo block (`Document::in_undo_block()`) | the same | a reload inside it joins the block (`document.rs:443-446`) |
| every document, until the top-level line ends | a nested Ex line: inside `:normal` (`normal_depth > 0`) or `:g` (`global_busy`) | the same, if the profile runs them | the nested line's keys and commands were written against the text the top-level line saw |
| the document of any View holding it | an armed block insert (`block_insert` is `Some`) | not reachable | its geometry names lines; carrying offsets cannot keep "the selected rows" |
| the document `:s` runs on | a `:s///c` confirm loop (`Session::confirm` is `Some`) | the same, when `query-replace` comes (none today) | its answers are tied to the matches found on the old text |
| the focused window's document | a key sequence in flight: `!InputEngine::at_clean_boundary()` (`input/mod.rs:523`) apart from the command line and command window, or an Insert prefix (`CTRL-R`, `CTRL-V`, `CTRL-K`, `CTRL-O`, and the `CTRL-X` completion submode awaiting its selector, `feed_insert.rs:26`) | a pending prefix or argument (`C-x`, `C-c`, `M-g`, `C-u`, `M-`*digits*): the same engine query | nothing to carry, but the rest of the command was typed against the old text |
| — (reloads at once) | Normal, Insert, Replace, Visual, Select, the command line, Terminal | everything else, including an active region and an open minibuffer (as `auto-revert-handler`) | carried, or holds no positions |

The cost of the deferral rows is small and recorded: a replay and a key in flight last milliseconds to a
second; a block insert or a confirm loop can be left open, and if the user then completes it the buffer is
modified and W12 replaces the reload (Side effects, Q2).

**Nested after-Ex checks.** The check after an Ex command (`ex_line.rs:297`) does not run inside a nested line:
inside `:normal` or `:g` it records that a check is wanted (and whether it announces, OR'd across the nested
commands), and `run_ex_line` runs that check once when the top-level line has ended and `as_normal` has closed
its block. The undo-block row alone would cover the focused document; the nested row also covers another
buffer a `:normal` switched to, whose block `as_normal` did not open. Its messages wait those milliseconds too.

**Scope: every trigger.** The rule applies to watch events, focus gain, the idle sweep and `:checktime` alike
(a `:checktime` from `i_CTRL-O` has `CTRL-O` in flight and defers until its command ends). **Slice 1 is
therefore a bug fix that ships first and alone**, with reproducers written against today's code.

**Messages** (W11/W12/E211) show at once in any state: they change no text. Their codes and wording are
RFC-0041's.

**Parity.** nvim 0.12.7 reloads at the check in any mode, Insert included (`edit.c:430-437`,
`autocmd.c:2724-2727`), and nvim 0.13.0's watcher too; (d) keeps that timing. Two parts diverge and are
recorded by slice 1 per the parity process (#1907), justified in D-084 by the table above:

- a row in `docs/parity/neovim.md` "Deliberate divergences": *'autoread' reload during a replay, a block
  insert, a confirm loop or a half-typed command* | nvim reloads at the next check | ruse waits until the
  replay, block insert, `:s///c` loop or command ends; messages show at once | a reload there edits text the
  replay or command did not see, or lines never selected (RFC-0043 R6) | persistence-and-recovery §5;
- a row *cursor and Insert positions across an 'autoread' reload* | nvim restores the cursor's line and column
  (`fileio.c:3227-3228`) and leaves `Insstart` as it was [inferred: `buf_reload` does not touch it] | ruse carries the cursor and the Insert-session positions through
  the reload as marks, re-seating a session whose start was replaced | stop points and `'[` stay on their
  text | same;
- `spec/PRD.yaml` F-008 notes (the `'autoread'` sentence near the #619 buffer-state note, `:804`): "…re-read
  as one undoable change, carrying the cursor and Insert positions; deferred during a replay, a block insert,
  a confirm loop or a half-typed command (RFC-0043)";
- `spec/config-schema.yaml` `editor.autoread` desc (`:145`): add "The reload carries the cursor and an Insert
  session with their text, and waits while a macro replays, a block insert is armed, `:s///c` asks or a command
  is half typed (D-084)."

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

**The judged event fires once per change.** `FileChanged { doc, state, reloaded }` (R6) is emitted once, at the
decision: when the check judges the change and acts on it (reloads, gives W12/E211, or with `'autoread'` off
gives W11). A change whose reload waits in the reload-wanted set emits nothing while it waits and emits once
when it is judged afresh, with the outcome of that judgement. It never fires both at the wait and at the
landing, as Vim's `FileChangedShell` fires once per change. `[disk changed]` meanwhile is status, not an event.

### R8. Spec and doc changes (made by the slices that ship them, AGENTS.md)

- Slice 1: `docs/parity/neovim.md`, PRD F-008 notes and `editor.autoread` desc as in R6; `files.watcher` desc
  gets R7's table and loses "not yet runtime-wired" (`files.exclude` keeps it); XPLAT-005 note; the stale
  PERSIST-001 note (`design-requirements.yaml`: "no mtime/hash check") corrected to #938's judge.
- Slice 2: the cache inventory (`query-and-snapshot.md` §8, RFC-0039 R3) gains two rows: **C7** the mount
  verdict per watched directory (key: the directory's `(dev, ino)`; invalidated when its watch is dropped or the
  sweep finds another `(dev, ino)` at the path; bound: one per watched directory, within R5's budget; counted:
  hit a cached verdict, rebuild a `statfs`), and **C8** the subscription table (key: the owner, the resolved
  path, the file's and directory's `(dev, ino)`, `files.watcher`, the profile and `editor.autoread`; invalidated
  by `BufferWiped`, a path change, an own save's re-arm, a setting change and the sweep's re-arm; bound: one
  entry per file buffer; counted: rebuild a re-arm). Both are derived, so dropping either is safe (CACHE-003):
  the next sweep re-arms. `persist::disk`'s seen-table is **not** a cache and gets no row: it records what ruse
  last read or wrote, and dropping it would turn ruse's own saves into W11. `files.exclude`'s description says
  it applies to directory watching, not to open files (R1).
- Slice 2 also: **DEP-WATCH** `usage: own`, purpose "open-file watcher: own kqueue (macOS) and inotify (Linux)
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
| 1 | new (bug) | v0.2.19, first | **R6's rule for today's triggers**: reproducers (block insert + focus gain; Insert after caret keys + idle reload, `CTRL-U` stop; a replay running past the idle period; a `:s///c` loop + focus gain; `:normal`/`:g` with a nested `:checktime`; a replay ending in `:checktime`), the nested after-Ex check moved to the end of the top-level line, the carrying of cursor, anchor, mark and Insert positions with the re-seat, the deferral predicate per profile, the parity rows and spec notes; `pty_disk_changed.rs`'s trigger tests pinned to `files.watcher = poll` once slice 2 lands | yes: a bug fix with no watcher |
| 2 | #1012 | v0.2.19 | `watch` module, trait, `Fake`, subscriptions, per-document checks with the rate limit and still-moving re-check, the judged event, `files.watcher` wired; kqueue backend; `spawn_pump`, `close_lane`, `MergeSet`, `LaneKey::Watch`; `:checkhealth` section; DEP-WATCH, CAP-WATCHER, platform-sensitive paths | needs 1 and RFC-0038 slices 1-2 (and #2220) |
| 3 | #1012 | v0.2.19 | inotify backend: directory watches, `IN_Q_OVERFLOW` → sweep, `EMFILE`/`ENOSPC` → polled, `f_type` detection; Linux measurements (Q1); XPLAT-005 evidence | needs 2 |

Slice 3 may slip a release without harm: Linux keeps today's sweep.

### Tests

- **R6** (every platform, required CI; slice 1), each with a changed file and a clean buffer, and each
  state-breaking case written first against today's code, where it must fail:
  - *defers:* a block insert armed (`CTRL-V jj I`) survives a `FocusGained` and an idle reload: `<Esc>`
    replicates onto the selected rows only, then W12; a block insert armed in a View that is not focused holds
    the reload of its document; **a replay** (`@q` whose keys move before they edit, and `@:`) with a change
    landing between two replayed keys (a test hook drains a notice there; for today's code, a replay running
    past the idle period) edits the text it was recorded against and leaves one undo block, then the reload or
    W12 follows; a `:s///c` loop with a `FocusGained` applies the answers to the matches shown; `d` then a
    notice then `w` deletes the old word; `:checktime` via `i_CTRL-O` waits for the `CTRL-O` command;
    **`:normal :checktime^M…`** (and `@a` running it) and **`:g/pat/checktime`** whose early lines changed
    nothing do not reload inside the line: the reload follows the line, as its own undo step, `u` after it
    restores the old text, and the saved node is the reload's; **a replay whose last key runs `:checktime`**
    (`@a` ending in it, and `@:` repeating it) leaves the replay's one undo block whole and reloads on the next
    pass; with a change landing while `CTRL-X` waits for its selector, the reload waits;
  - *reloads at once and carries:* Insert with the caret not moved, the change above the caret: typing lands on
    the same text; Insert after caret keys, the change above: `CTRL-U` stops where it would without the reload
    and `'[`/`']` bracket the typed text; the change covering `insstart`: the session is re-seated at the cursor;
    Visual: the selection covers the same text; **boundaries**: with the cursor, `insstart` or the Visual
    anchor exactly at the start of the first changed line, the cursor and anchor keep their line and column 0
    and the session is re-seated; with a pure insertion above, they move down with their line; an anchor inside
    the changed lines keeps its line and column; the command line: runs on the new text; a buffer in another
    window reloads at once; `u` after the reload restores the old text in one step;
  - *Emacs profile*, `editor.autoread` on: with no minibuffer, a change reloads (the profile sits in core
    Insert); with an active region, it reloads and the region keeps its text; with an open `C-x C-f` minibuffer,
    it reloads; with `C-x` pending, it waits for the command; with `editor.autoread` off, nothing reloads and
    nothing is said.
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
- **A reload while you are in Insert or have a selection.** The text changes under an open session, as in
  nvim; the frame shows it before the next key, and the cursor and session follow their text. A user who
  expected ruse to hold the text until `<Esc>` (revision 2's rule) sees it change earlier.
- **A deferred reload can become W12.** While a replay runs, a block insert is armed, a `:s///c` loop asks, an
  undo block is open or a command is half typed, the reload waits; if the user then completes it, the buffer is modified and the
  reload is lost to W12 and a refused `:w`, the cost (a) pays everywhere, here confined to states that last
  milliseconds or that the user rarely leaves open. `[disk changed]` shows meanwhile, so a user who leaves a
  block insert or a confirm loop open sees why.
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
meaning. R6 changes, under every trigger, where the cursor and an Insert session end up after a reload and
defers it during a replay, a block insert, a `:s///c` loop or a half-typed command.

## Observability

`watch.armed`, `watch.polled` (reason, limit), `watch.overflow`, `watch.pump.exited`, `watch.reload.deferred`
through `tracing`; the `:checkhealth` section (R9).

## Alternatives

Options A-C above. **Debounce at a loop deadline** (each event wakes the loop, which sets a deadline): simpler,
but one pass per wait during a burst; kept as the fallback if the pump's debounce is hard to test. **Watching
only the directory on macOS** (no per-file fd): halves fds, but misses in-place writes (§2), the commonest
external edit. **Name filtering in the pump on Linux** (a read-only snapshot of watched names per `wd`):
fewer stats, but shared state between pump and loop and a set bounded by names, not by subscriptions.
R6's (a), (b) and (c), with the reasons each was rejected, are in R6. **An allowlist of local filesystem
types** instead of R4's list of remote ones: a missing local type would be polled, a missing remote one is
watched and swept anyway, so the denylist fails toward the cheaper miss (R4).

## Rejected approaches

- **`notify` now (B):** crate-owned threads (W3), three licenses outside `deny.toml` (W6), its own failure at
  the soft limit (W4). The candidate for directory watching, decided in its own RFC.
- **Polling only (A) as the end state:** seconds of latency, or wake-ups for nothing.
- **Trusting events without the sweep:** anti-patterns REMOTE 12, XPLAT 5.
- **Reloading under every pending state as nvim does:** breaks a block insert, a replay and a `:s///c` loop,
  and leaves Insert's stop points on stale offsets (R6).
- **Deferring every pending action to Normal mode** (revision 2, R6 (a)): W12 and a refused save in the common
  "Insert, switch away, checkout, come back, type" case; never reloads under the Emacs profile.
- **Reloading just before the first modifying command** (R6 (c)): the first edit lands on text no frame showed.
- **Raising `RLIMIT_NOFILE` at start:** a process-wide change inherited by every child, for kqueue only (R5).

## Trade-offs

- Two backends to own, kqueue tested only on the non-required macOS runner and the maintainer's machine.
- +1 owned thread while files are watched, until RFC-0030.
- If the directory-watching RFC adopts a crate, open files may move onto it and this backend go: the trait is
  the exit strategy, not a promise to keep two implementations.
- Two divergences from nvim, recorded in D-084 and the parity table: no reload during a replay, a block
  insert, a confirm loop or a half-typed command; the cursor and Insert positions carried with their text.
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
2. **Where a reload lands.** (a) defer every pending action to Normal mode; (b) defer only the state-breaking
   rows; (c) reload just before the first modifying command; (d) reload at the check, carrying the cursor,
   anchor, mark and Insert positions, and defer only a replay, a block insert, a `:s///c` loop, an open undo
   block or nested Ex line, and a half-typed command. *Recommendation:* (d). Its cost: a reload under an open Insert session or selection, and W12 when
   the user completes one of the four deferred states after a change (R6, Side effects). One sub-question: a
   block insert or confirm loop left open for long could cancel itself on a pending reload instead of waiting;
   *recommendation:* wait, as cancelling discards what the user set up.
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

Revision 3 answers the re-review of revision 2 (NOT READY: B1-B3 and seven smaller points) and is rebased on
`main` `2afab6fc` (line references refreshed):

- **Revision 5 (READY review of revision 4, non-blocking):** the undo-block row's `open.rs` reference is
  `apply_recovery`'s group, not a `CTRL-O` one; R6 names the per-document reload-wanted set (fed by notices and
  checks consumed during a wait, cleared by `BufferWiped`, judged afresh when the row clears); Fit 1 sends
  remote verdicts through the same set and the D-080 freshness rule; R7 says `FileChanged` fires once per change.
- **Revision 4 (re-review of revision 3, B1'):** a reload inside an open undo block joins it, since
  `Document::apply` forces `JoinPrev` there, and two paths slipped past the predicate: a nested Ex line
  (`:normal`, `:g`, whose `as_normal` also suspends the replay queue) and an Ex command as a replay's last key
  (the block closes a pass later). New deferring rows: an open undo block (every profile), the replay's block
  until closed, and nested after-Ex checks moved to the end of the top-level line; tests for `:normal` with a
  nested `:checktime`, a `:g`, and a replay ending in `:checktime`. Also: the boundary rule ("a position goes
  with the byte it sits on"; the start of the first changed line is middle), the Visual anchor and Emacs mark
  follow the cursor's line-and-column rule, and Insert's `CTRL-X` submode joins the in-flight prefixes.
- **B1, macro replay:** a reload between two replayed keys runs the rest of the replay on new text and can cut
  its one undo block (#1496); revision 2's "Undo is not broken" was false and is withdrawn. A replay in progress
  defers every reload; tests added.
- **B2, the Emacs profile:** it sits in core `Mode::Insert` for good, so revision 2's mode-based rule would have
  deferred every Emacs reload forever. The predicate now reads no mode and is given per profile; an active region
  and an open minibuffer reload at once, as Emacs's `auto-revert-handler` does; Emacs tests added.
- **B3, the cost of deferral:** a deferred clean buffer becomes W12 and a refused `:w` once the user types.
  Options (a) defer all, (b) defer the breaking rows, (c) reload before the first modifying command, and (d)
  reload at the check carrying positions and defer only what cannot be carried are compared in R6; (d) is
  recommended, the others kept as rejected with their reasons. New state-breaking row found: the `:s///c`
  confirm loop.
- The large-file pool hash is a D-080 `Stamped` result applied as `Lag::Exact` (R5); the mount verdict and the
  subscription table join the cache inventory as C7 and C8 (R8).
- The remote wire names resources, not `WatchOwner`/`DocumentId` (ID-003, Fit 1).
- The predicate is over every View of the document (the Insert and block-insert fields are per View).
- Names: `Workspace::reload_undoable` calls `Document::reload_tracked`.
- R4 adds GPFS and Lustre and records why a remote-type denylist beats a local-type allowlist.
- `files.exclude` does not apply to open-file watches (R1).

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
