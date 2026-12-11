---
doc: rfc
project: ruse
title: "RFC-0043: Watching open files: own native backends (FSEvents, inotify) behind a FileWatcher trait, the polling sweep as their fallback"
summary: >
  ruse notices a file changed on disk only when it looks: after an Ex or shell command, on `:checktime`, on
  focus gain and on a 4 s idle timer. The maintainer decided (#1012, 2026-12-11) a hybrid: open file buffers
  are watched by small own backends behind a subscription-shaped `FileWatcher` trait, on one scheduler lane,
  coalesced and debounced; an event only asks for a check, the stat+hash judge decides, and the sweep stays as
  the lost-event fallback. Revision 6, after three deeper studies, made FSEvents (one stream of file paths,
  an own std-only FFI) the macOS backend instead of kqueue, keeps inotify for Linux, and moves kqueue to a later
  BSD slice. It specifies the trait, the backends, mount verdicts, one budget and priority policy for every
  platform, the sweep periods (a 60 s safety sweep for watched files), and when and how an `'autoread'` reload
  lands: at the check with no input-quiet gate, as one transaction of per-hunk edits that carries the cursor,
  the viewport and the Insert positions, highlighted, with a warning when the first edit overlaps it, and
  deferred only while a state it cannot carry is pending. Today's reload breaks those states, so that slice
  ships first as a bug fix. Accepted 2026-12-11 (D-084) by the lead under the maintainer's delegation; its
  open questions were decided as recommended.
audience: [maintainers, contributors, llm-agents]
status: accepted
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

# RFC-0043: Watching open files: own native backends (FSEvents, inotify) behind a FileWatcher trait, the polling sweep as their fallback

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-084 decided (design). Accepted 2026-12-11 by the lead under the maintainer's
  delegation; its open questions were decided as recommended ([§ Open questions](#open-questions)). The
  backend choice was the maintainer's (#1012, "double-check and go with the recommendation"). Revision 10,
  after eight independent reviews, the maintainer's direction of 2026-12-11 and three deep-dive studies on Q2
  and Q3 ([§ Changes since review](#changes-since-review)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-11
- **Decision link:** [D-084](../../../spec/DECISIONS.md) (decided (design)). Builds on D-079 (RFC-0038:
  the watcher lane is its slice 6) and D-081 (RFC-0040, lifecycle events); refines the watcher half of
  `persistence-and-recovery.md` §5 and D-064's §8 sweep; amends nothing in D-034 (no new crate).
- **Issues:** #1012. Touches #2219 (cheaper sweep, independent), #2217 (NFD filename tests, split from
  XPLAT-005), #968/#1870 (RFC-0038 slices 1-3), #2204 (thread gate, latency bench), #2220 (waker), #668
  (remote watching, v0.3.7).

<!-- Hard-to-reverse: this fixes whether a dependency enters for file watching (its threads, licenses and fd
     use), the shape every later watcher consumer (remote agent, plugins, LSP didChangeWatchedFiles, a file
     tree) is written against, and a user-visible rule about when an 'autoread' reload may happen. -->

Evidence tags: **[code]** read at `main` `7404b4d4` (line numbers there) or on the local branch named;
**[measured]** run on this machine (Apple Silicon, macOS 27.2, APFS); **[study]** measured by the #1012
trade-off study, probe sources re-read but not re-run; **[cited]** read in a pinned or installed upstream
source; **[inferred]** reasoned, not observed.

## Summary

Open file buffers get an OS watch from an own backend: **FSEvents** on macOS (one stream of the open files'
paths, `kFSEventStreamCreateFlagFileEvents`, through an own std-only FFI: no fd per file, no re-arm after a
save), **inotify** on the parent directory on Linux. kqueue, measured and specified in revision 5, moves to a
later BSD slice. The backend sits behind a `FileWatcher` trait shaped as subscriptions of an owner to a file
reference, so that the remote agent, plugins and a future directory watcher can stand behind or beside it. One
pump thread, started through the scheduler, coalesces what the kernel reports per watched object over a
~100 ms quiet window and hands one bounded batch to the loop. An event never decides anything: it asks the
stat+hash judge (`persist::disk` for a local file), so lost, duplicated or spurious events cost at most a stat,
and the sweep stays as the lost-event fallback: every 4 s of input idleness for polled files and files on
filesystems not known to be local, every 60 s for natively watched ones on known-local types (today it wakes an idle editor every 4 s).
macOS network and FUSE mounts, Windows, BSD and subscriptions past a budget are polled; one budget and priority
policy covers every backend. W11/W12/E211 show at once.

An `'autoread'` reload lands at the check, in any mode and either profile, with no input-quiet gate. It is one
undoable transaction of **per-hunk** edits (the bounded Myers search of `persist/diff.rs`), so only the changed
lines are replaced; every View's cursor, first visible line, Visual anchor or Emacs mark and Insert-session
positions are carried with their text. The reloaded hunks in view are highlighted for 1.5 s with a message, and
a first edit within 1 s that overlaps them is warned about after it runs (`u` undoes it, then the reload). The
reload waits only while a key sequence is in flight or a state it cannot carry is pending: a macro or `@:`
replay, an open undo block or nested Ex line (`:normal`, `:g`), an armed block insert, a `:s///c` confirm loop.
That rule applies to every trigger and is a bug fix, because a reload today breaks those states and Insert's
stop points ([§ R6](#r6-when-a-reload-may-happen)). `files.watcher`: `native` (events + sweep), `poll` (sweep
only, the rollback), `off` (explicit triggers only). No crate is added; `notify` stays the candidate for
directory watching, decided in its own RFC.

## Motivation / Problem

### 1. Premise check on `main` (`7404b4d4`)

**How a change on disk is noticed today** [code]:

- `Session::check_disk(announce)` (`apps/tui/src/app/session/disk_watch.rs:58`) stats every file buffer's
  file through `persist::disk::check` and announces the first that newly differs: W11 (unmodified), W12
  (modified too), E211 (gone), the focused buffer first. With `'autoread'` an unmodified buffer whose file
  changed is re-read inline, in any mode, as one undoable change (`autoread`, `:122`;
  `Workspace::reload_undoable`, `crates/core/src/workspace/buffers.rs:187`).
- It runs after every Ex command, announcing only after an external one or `:checktime` (`ex_line.rs:297`);
  on `FocusGained`, in any mode (`event_loop.rs:709-712`); and on an idle timer 4000 ms after the last key and
  the last check (`idle_disk_check`, `disk_watch.rs:142`; `persist/journal.rs:58`), folded into the poll
  timeout (`disk_wake_ms`, `disk_watch.rs:211`; `frame.rs:644`). Both conditions reset
  only on a key or a check, so **an idle editor wakes every 4 s for as long as it is idle**, and a user who types
  without a 4 s pause gets no sweep at all (`disk_watch.rs:142-150`, `:211-219`).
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

### 2. What kqueue does [measured; now the BSD design, R2]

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

FSEvents with `FileEvents` on a file path, measured by the revision 6 study, needs none of this (R2): it saw
every save pattern and the next write without a re-arm, and the parent directory's replacement once the path
existed again. The kqueue findings stand for the BSD slice. A per-inode watch goes silent after the first rename-over and must be re-armed; the directory watch says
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
| 200 single-file watches one by one | 3.77 s; the 197th failed at the soft fd limit 256 (`notify` sets `WatchRoot`, ~16 fds per path, `notify-9.0.0/src/fsevent.rs:435-437` [revision 6 study]) | `notify-probe` [study] |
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
| W7 | No external change is lost while the user types; a reload breaks no state in flight and puts no edit on text the user did not see without saying so | maintainer direction; [§ R6](#r6-when-a-reload-may-happen) |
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
in the `pty_sched` test, branch `feat/968-worker-pool`, not merged). W4: the crate failed at the 197th watch under the soft
limit 256 [study]. W5: it detects no network mount (Zed does that in front of it). W9: the natural backend for
recursive directory trees.

### C. Own native backends for open files only

Revision 5: kqueue on macOS, inotify on Linux. Revision 6: **FSEvents** on macOS (own FFI to CoreServices,
std only), inotify on Linux, kqueue later for BSD. W1 by construction; W2 by watching paths (FSEvents) or
directories (inotify); W3 by starting the pump through the scheduler (FSEvents adds one OS thread ruse does
not spawn, R5); W4 by an own budget, and FSEvents costs no fds; W5 by own mount verdicts; W6: no crate (`libc`
is a direct dependency already, `apps/tui/Cargo.toml:61`; CoreServices is a system framework); W8 by
`files.watcher`. Cost: two backends to own and test, one of them FFI. W9 partly.

### D. Hybrid: C for open files now, a directory watcher (perhaps `notify`) later (decided)

C behind a trait whose shape lets the agent, plugins and a later tree watcher stand behind it
([§ Fit](#fit-with-ruses-long-horizon-commitments)); the sweep (A) covers what C does not.

### Summary

| | W1 | W2 | W3 | W4 | W5 | W6 | W7 | W8 | W9 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. polling only | yes | yes | yes | yes | yes | 0 | rule | yes | no |
| B. `notify` 9 | with the sweep | inside the crate | **no** | **no** | own detection needed | **+5-8 crates, 3 licenses** | rule | yes | yes |
| C. own, open files | yes | yes | yes (+1 owned thread; +1 OS thread on macOS) | yes | yes | 0 | rule | yes | partly |
| D. hybrid | yes | yes | yes | yes | yes | 0 now | rule | yes | yes, later |

W7 is a rule about reloads, independent of the backend.

## Recommendation (decided)

**D**, as the maintainer decided; the macOS backend inside it changed from kqueue to FSEvents in revision 6
on measured evidence (R2). The long-horizon check below found nothing that makes the hybrid wrong; it found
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
- **The agent judges and pushes.** For a remote buffer the agent holds the last-read/saved record (the stat
  and hash `persist::disk` keeps locally), judges each event on its own host and pushes the verdict
  (`Same` is never sent; `Changed`, `Gone`). This saves the client's request and the agent's reply per event, and
  ruse's own remote saves never raise W11, because the agent that wrote the file recorded it. The session calls
  the judge through one `Judge` seam per `FileRef` kind; `persist::disk` is the local one.
- **"Polled" remote files are polled by the agent** on its own host, at R5's sweep periods; the client never
  sweeps remote files one by one over the wire. The agent applies R5's cost model with its own host's limits;
  the client sends each subscription's priority rank (R5) so both ends agree which files are watched.
  **Each subscription carries its `Mode` and its rank:** the client sends `Act` or `NotifyOnly` (R1; the agent
  derives the sweep period from it, R5) and the R5 rank with every subscription, and sends them again when
  they change (focus moves, `editor.autoread` toggles).
- **Frames and transfers.** A verdict carries no file content; the reload's bytes travel as the remote buffer
  read does, within the protocol's 4 MiB frame cap (`remote/protocol.rs:18`) and, past it, by the chunked or
  delta transfer the remote runtime uses (anti-pattern REMOTE 13: no full re-transfer of large files). The hunk
  computation (R6) may run on the agent for that reason.
- **Remote verdicts wait like local ones.** A verdict is an async result stamped under D-080
  (`Stamped { doc, base }`): one that arrives `Behind` (the buffer changed since the baseline it judged) is dropped
  and judged again. One that arrives while an R6 deferring row holds enters the same reload-wanted set and, once
  the row clears, is judged afresh with a new round trip, never applied from the old verdict.
- **Disconnect = events lost.** On resume the client issues `Sweep(Resumed)` for that session's buffers
  (REM-WATCH-2), as an inotify overflow does locally. **After an agent restart** the client subscribes again
  and resends each buffer's baseline (the stat and hash of the text it last read or saved). A remote host
  without a working watcher reports its subscriptions as polled, shown as degraded (INV-CAP-DEGRADE).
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

**When a watch is armed: when something acts on or shows its event promptly.** That is the rule, not a profile
exception. The Vim and Native profiles act on every event (W11, W12, E211, `'autoread'`), so they arm for every
file buffer R5's priority allows, `'autoread'` off included: W11 is a non-blocking warning, and an earlier one
helps. The Emacs profile with `editor.autoread` off (auto-revert off) reloads nothing and says nothing between
commands, but ruse still shows the buffer's disk state in `[disk changed]` (not E211: the Emacs profile
announces nothing, `disk_watch.rs:94-96`; a check that finds the file gone clears the indicator today,
`:79-83`, and slice 1b keeps it set while the file is gone, in every profile), so it
arms its buffers in a **notify-only** mode: an event updates the disk state and the indicator and never reloads
or announces. That needs no extra thread (the pump runs for config anyway, below) and no idle wake-up, where
keeping the indicator current by a 4 s sweep would wake an idle Emacs session every 4 s; real Emacs runs no
watch and no timer there (`autorevert.el:615-688`), so notify-only does better than vanilla without acting
differently. Emacs stats synchronously at three points: the first edit (`insdel.c:2169-2174`,
`filelock.c:601-608`), a re-visit (`files.el:2617`) and a save (`files.el:6108`). ruse already does the last two
(`emacs_files/visit.rs:149`, `disk::conflicts`); the first-edit prompt (#2225) needs a synchronous stat at the
first edit whatever the watcher does: those three checks stay the real guard, and the watch only keeps the
indicator fresh. A notify-only buffer that cannot be watched natively (a polled mount, past the budget) is
swept every **60 s**, not 4 s (R5), for the same reason (Q4).
**The config subscriptions are not auto-revert**: they are ruse's own config service (#1152), act at once (a
config reload), and arm in every profile, so under `files.watcher = native` the pump runs in an Emacs session with
auto-revert off even with no file open. That is one parked thread instead of a 4 s idle wake-up for config, which
would bring back the wake-ups R5 removes; a 4 s config poll is therefore not the Emacs steady state.
With `editor.autoread` on, Emacs arms and the reload follows R6's per-profile predicate. That predicate reads
no core `Mode`: an Emacs session sits in core `Mode::Insert` for good after its first printable key
(`normal_keys.rs:427-428`), so a mode test would defer every Emacs reload forever. Only a pending prefix key
defers it; an active region or an open minibuffer does not, as in Emacs's `auto-revert-handler`, which tests
neither (`autorevert.el:817-845`, Emacs 31.1).

**3. Plugins and events (RFC-0003, INV-PLUGIN-NO-CORE).** A plugin sees handles, snapshots and events, never
internal types. The trait's owner is a `WatchOwner` (`Buffer(DocumentId)` now; `Plugin(id)`, `Lsp(server)`,
`Tree(view)` later), so a plugin subscription to a file is one more owner, and a directory subscription is
`watch_tree`. What plugins and Vim autocmds get is the **judged** event (`FileChanged { doc, state, reloaded, mode }`,
emitted after the check, R6), not kernel events, so a plugin cannot be flooded by a build directory and never
sees a false positive.

**4. Every platform the spec names.** CI runs Linux (required `rust`, ubuntu-24.04) and macOS (`rust-macos`,
not required) (`.github/workflows/ci.yml:26`, `:117`); F-011 targets Windows ConPTY (`spec/PRD.yaml:1005-1014`);
`architecture.md:664-678` names SSH, WSL ("do not equate WSL with Linux"), Docker/Podman; CAP-CONTAINER-REMOTE
covers containers and WSL as a remote provider. Per platform:

| Platform | Backend | Notes |
| --- | --- | --- |
| Linux, known-local types (ext4, btrfs, xfs, tmpfs, …) | inotify | per-user limits shared with every other program (R5); rare safety sweep |
| Linux overlayfs (containers) | inotify and the 4 s sweep | its layers may be on NFS, so not known local (R4) |
| Linux, network or cluster (NFS, SMB, AFS, Ceph, GPFS, Lustre), sshfs, other FUSE | inotify **and** the 4 s sweep | events for local writes only; other hosts' writes come from the sweep, and NFS attribute caching (up to 60 s, nfs(5)) can make even the stat stale; `:checkhealth` says so |
| Docker Desktop (virtiofs, gRPC FUSE) | inotify and the 4 s sweep | Docker Desktop injects host events into the VM (Docker blog p=25052; release notes 4.85, 4.100) [cited by the study] |
| Linux single-file bind mount | a watch on the file itself, the 4 s sweep, a `:checkhealth` warning | a parent-directory watch misses host writes, and a host atomic save is invisible inside (moby#15793) [cited by the study] |
| WSL2, Linux filesystem | inotify | as Linux |
| WSL2 `/mnt/c` (9P) | inotify and the 4 s sweep | Windows-side edits make no events (WSL#4739) [cited by the study] |
| macOS, local (APFS, HFS+, FAT/ExFAT via FSKit) | FSEvents, one stream | no fds per file; rare safety sweep (R2, R5) |
| macOS network (SMB, NFS, AFP, WebDAV) and macFUSE | polled | `MNT_LOCAL` false or a FUSE type name; FSEvents not measured there |
| Windows | polled now | a `ReadDirectoryChangesW` backend later; nvim 0.13 polls files on Windows so that an open handle does not stop the user renaming a parent folder (`_watch.lua:424-426`), which constrains that plan (R2) |
| FreeBSD, OpenBSD, NetBSD | polled now | a kqueue backend in a later slice, once CI runs a FreeBSD build (Q7) |
| Remote host via the agent | the agent's backend, judged on the agent | [§ 1](#fit-with-ruses-long-horizon-commitments) above |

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
| INV-SCHED-1 | the pump is started and owned by the scheduler (R5); on macOS CoreServices adds one OS work-queue thread ruse does not spawn, counted apart in the thread test |
| INV-FAIL-BOUNDED | budget, overflow → sweep, pump death → polled |
| INV-ASYNC-ORDER, D-080 | notices applied on the loop in delivery order; stale tokens dropped; the pool hash is `Stamped` and `Lag::Exact` (R5) |
| INV-NO-GLOBAL-STATE | the subscription table is the session's |
| INV-TXN, INV-UNDO, INV-ORIGIN | a reload is one undoable transaction with origin `Reload` (`document.rs:826-838`) |
| INV-CAP-DEGRADE | unwatchable → polled, shown in `:checkhealth` |
| INV-PLUGIN-NO-CORE | plugins get judged events only |
| LSP `didChangeWatchedFiles`, CAP-FILE-TREE-UI, search indexes | deferred to the directory-watching RFC (`watch_tree`) |

**6. Better than vanilla where it costs little.** No external change lost (a modified buffer gets W12 and a
refused save); no false W11 (own saves recorded; torn reads discarded); a reload keeps the cursor and the
Insert session on their text instead of their byte offset, and never lands inside a replay, a block insert,
a confirm loop or a half-typed command; only the changed hunks are replaced, shown, and an overlapping first edit
is warned about (nobody else highlights a reload);
`:checkhealth` says per file whether it is watched or polled and why, and how much of each budget is used.

## Guide-level explanation

- Another program changes a file you have open: about a tenth of a second after it stops writing, ruse
  looks. Only the changed lines are replaced; they are highlighted briefly, with a message, and your cursor and
  window stay on the same text. If your first edit within a second touches the changed lines, ruse says so
  after it runs; `u` undoes your edit, then the reload. Vim profile: an unmodified buffer is re-read (`'autoread'`), a modified one gets W12, a deleted file
  E211. Emacs profile: nothing changes unless `editor.autoread` is on, then the buffer is reverted.
- The re-read happens in any mode, Insert included, so you see the new text before your next key; the
  cursor and an Insert session stay on the same text when the change is elsewhere in the file. It waits only
  while a command is half typed (an operator or count waiting for its motion, an Emacs prefix), while a macro
  replays, while a block insert is armed or while `:s///c` asks; `[disk changed]` shows meanwhile. If the
  buffer was modified by then, you get W12 instead and a save without `!` is refused.
- Saving from ruse never produces a message.
- Files on Linux network, FUSE or 9P mounts are watched for local writes and checked every 4 s of idleness
  for the rest; on macOS network or FUSE mounts, on Windows or BSD, or beyond the budget they are checked as
  today (idle, focus, after commands). `:checkhealth` lists which and why.
- `files.watcher = "poll"`: no OS watch, today's triggers. `"off"`: also no idle sweep.

## Reference-level explanation

### R1. The trait

```rust
// A new `watch` module in apps/tui — frontend-only; the core stays IO-free (D-039).
pub(crate) enum FileRef { Local(PathBuf) /* , Remote { session, resource } with F-017 */ }
pub(crate) enum WatchOwner { Buffer(DocumentId), Config /* the layer files, `.ruse/`, the trust record (#1152) */
                             /* , Plugin(..), Lsp(..), Tree(..) later */ }

pub(crate) trait FileWatcher {
    /// Subscribe `owner` to changes of `file` in `mode` (replacing the owner's previous subscription). Never
    /// fails: a file the backend cannot watch comes back polled, with the reason.
    fn watch_file(&mut self, owner: WatchOwner, file: &FileRef, mode: Mode) -> Watch;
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

pub(crate) enum Mode { Act, NotifyOnly /* Emacs profile, auto-revert off (Fit 2) */ }
pub(crate) enum Watch { Native, Polled(PollReason) }
pub(crate) enum PollReason { Setting, Platform, Mount(FsKind), NotRegular, Budget(Limit), Error(io::ErrorKind) }
pub(crate) enum Notice { Check(WatchOwner), Sweep(SweepCause /* Overflow | PumpExited | Resumed */) }
```

Implementations: `Native` (the OS backend of the target), `Fake` (tests), later `Agent` (remote). Under
`poll`/`off` or on a target without a backend, `watch_file` returns `Polled(Setting|Platform)` and no
buffer watch runs (the config subscriptions follow their own rule, below). Under the Emacs profile with
`editor.autoread` off a buffer subscription is armed **notify-only** (Fit 2): `watch_file`'s `mode` is
`Mode::NotifyOnly`, and a `Check` for a notify-only owner runs the judge and updates the disk state and
`[disk changed]`, never the reload or a message. Buffer subscriptions are made where a
buffer's file is first read (`disk::saw`'s callers: open, `:e`, `:e!`, `:sav`, `:file`), re-armed after every
own save, and dropped on `Lifecycle::BufferWiped` (`app/session/lifecycle.rs:17`) and on a path change. Only
buffers shown in a window are armed first (R5). Only regular files are armed (`S_ISREG` after resolving
symlinks); a FIFO, device or directory is `Polled(NotRegular)`. **Config subscriptions** (`WatchOwner::Config`)
follow their own rule below.

**Config subscriptions watch for paths that may not exist.** `config::Stamp::of` (`config/reload.rs:34-57`)
stats five paths: `/etc/ruse/config.toml`, the user `config.toml`, `<root>/.ruse/config.toml`, the `.ruse`
**directory** and the trust record. Most are usually absent, and noticing one appear is the point. So a config
subscription does not watch its path; it watches the **nearest existing ancestor directory** and matches the
child path below it:

- **Key:** the canonicalized existing ancestor joined with the rest of the path as written (`canonicalize`
  fails on an absent path; on macOS `/etc` is a symlink to `/private/etc`, so the key is
  `/private/etc/ruse/config.toml`).
- **inotify:** a watch on that ancestor (shared with any buffer watch on it); an event whose name is the next
  component of the path (the file, or a directory on the way) matches.
- **FSEvents:** the ancestor's path in the one stream, with `FileEvents`; FSEvents reports events below a
  watched directory, and the pump drops any path that is not the subscription's path or a directory on the way.
  A watched ancestor such as `~/.config` may be busy with other programs' files: that costs callbacks in the pump,
  not loop passes. Whether a never-existing *file* path in the stream gets an event when it is created was not
  probed (revision 6's probes re-created paths that had existed), so the design does not rely on it.
- **A directory on the way appears** (`~/.config/ruse/` is created): the event names it, so the subscription
  re-arms at the new nearest ancestor and the path is checked (the file may have been created with it). A
  missed one is the sweep's (R5).
- **The path exists:** the subscription still watches its parent directory (it may be replaced by a rename),
  which also covers the `.ruse` directory itself.
- **Out of scope: a symlinked config file.** `Stamp::of` stats with `symlink_metadata` (`config/reload.rs:49`),
  so an edit to a symlinked config file's target is not seen today, and this RFC keeps that (it watches the
  link's directory). Tracked as #2231.

**`files.exclude` does not apply to open files.** Its globs (`.git`, `node_modules`, `target`,
`config-schema.yaml:175`) hide paths from the tree, search and directory watching, where a match saves work
nobody asked for. An open buffer is a file the user asked for by name (`.git/COMMIT_EDITMSG`, a generated file
under `target/`), and an unwatched one is still swept, so excluding it would only make its change arrive later.
`watch_tree` will apply the globs; R8 says so in the key's description.

**Tokens.** Each kernel registration carries a `u64` token never reused (as RFC-0040's ids): inotify `wd`
(watch descriptors are not reused within an instance until it wraps [cited, inotify(7)]); for FSEvents, which
reports paths, the pump maps a reported path to the token of the subscription that asked for it, through a
path → token table the loop hands it with each stream (re)start, **keyed by `std::fs::canonicalize`** (on
macOS `realpath`, which returns the on-disk case and the name as stored, as FSEvents reports it), not by the
path the user typed (`foo.RS` on a case-insensitive APFS volume, or a decomposed name, would never match). A
case-only rename by another program (`Foo.rs` → `foo.rs`) changes the canonical path, so its events find no
token until the sweep resolves the path again and restarts the stream; kqueue `udata` (BSD, later). The loop owns the
token → subscription table; the pump shares nothing else with it, and a token the loop no longer knows is
ignored.

### R2. Backends

**macOS: FSEvents, one stream of file paths** [measured, `deep/q3` probes, macOS 27.2]. One
`FSEventStreamCreate` stream over the resolved paths of every armed file, flags
`kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer`, latency 0.05 s, **no** `WatchRoot`,
scheduled on the run loop of the pump thread (`spawn_pump`, R5); the pump stops it with
`FSEventStreamStop`/`Invalidate`/`Release` and `CFRunLoopStop`. What the probes showed:

- With `FileEvents`, a watch on a **file path** saw every save pattern tried: in place, temp + rename, Vim
  `'backupcopy'` `no`, truncate + write, delete and re-create, `chmod`, `touch`, `git checkout`, append, ruse's
  own save. It saw the next write as well, with no re-arm, no fd per file and no directory watch. Without
  `FileEvents` a file path gets nothing.
- Event flags accumulate across coalesced events and are not reliable (a write after a re-create reports
  `Created|Modified|…`), so an event means only "check this path", which is this RFC's model anyway (W1).
- Latency from the write: 1-23 ms at stream latency 0 or 0.01; 40-63 ms at 0.05; at 0.05 with `NoDefer` the
  first event comes in 2-13 ms and five appends coalesce to two events. The pump's 100 ms debounce (R5) hides
  every one of these; kqueue's 0.1-1.5 ms buys nothing behind it.
- fds: 0 added at 1, 100, 1,000 or 5,000 paths (kqueue: 204 fds for 100 files in separate directories,
  `EMFILE` at 1,000 under the 256 soft limit).
- Idle: 0 wake-ups and ~0.02 ms CPU per 20 s, as kqueue.
- Limits: 4,096 paths per stream (4,097 fails to start) and 512 streams per process, so **one** stream. `WatchRoot`
  costs ~16 fds per path; `notify` 9 sets it (`notify-9.0.0/src/fsevent.rs:435-437`), which likely explains the
  study's failure at the 197th watch [reasoned].
- Changing the watched set means a new stream: 14-37 ms at 1,000 paths, on the pump thread. A stream started
  with `sinceWhen` = an earlier event id replays the gap (7 ms measured) and ends with `HistoryDone`.
- The parent directory renamed away or removed: silent until the path exists again, then the next change is
  seen at once (kqueue as revision 5 wrote it went blind until the sweep re-armed). E211 is the sweep's either
  way.
- Volumes: FAT32/ExFAT (FSKit) and HFS+ images work. On eject FSEvents says nothing, so **one kqueue
  `EVFILT_FS` registration** (system-wide `VQ_MOUNT`/`VQ_UNMOUNT`, no root) asks for a `Sweep(Mounts)` that
  re-runs R4 and checks every subscription; its kqueue fd joins the pump's run loop as a `CFFileDescriptor`
  source [reasoned, **unprobed**; see the FFI paragraph]. A path watch survives a remount. **Not tested:** SMB, NFS, macFUSE,
  `KernelDropped`; R4 polls the first three.
- Overflow: a stalled callback during 60,000 creations produced `UserDropped | MustScanSubDirs` (0x3). These
  flags come with the path under which events were lost. As a config subscription can watch a broad ancestor
  (the workspace root while `.ruse/` is absent, or `$HOME`), a `cargo build` under it must not force full
  sweeps: a `MustScanSubDirs` or `UserDropped` event becomes a sweep of **only the subscriptions whose target
  path lies under the flagged path** (or is it). That covers a flag above the watched path (file or ancestor)
  and a flag on the way from a watched ancestor to its target: with the ancestor `$HOME` watched while
  `~/.config` is absent, a burst that creates `~/.config/ruse/config.toml` and drops events flagged at
  `~/.config` sweeps that config subscription. None is swept if no target lies under the flagged path
  (`target/debug` never matches `.ruse/config.toml`); `KernelDropped` and `RootChanged` sweep everything. A
  change this rule misses is still found by the subscription's own sweep, 60 s at most (R5). Overflow sweeps are
  rate-limited to one per 2 s: flags arriving meanwhile merge (the union of flagged paths, a sticky "all" bit)
  into the next one.
- Threads: run-loop scheduling costs one own thread (the pump) plus one parked OS work-queue thread that
  CoreServices starts; scheduling on a run loop is deprecated since macOS 13 but works. A dispatch queue
  (`FSEventStreamSetDispatchQueue`) needs no own thread and one OS thread (Q3a).

**The FFI is own and std-only**: `#[link(name = "CoreServices", kind = "framework")]` and
`CoreFoundation`, a dozen `extern "C"` declarations (stream create/start/stop/invalidate/release,
`FSEventsGetCurrentEventId`, run loop get/run/stop, `CFArray`/`CFString` creation and release,
`CFFileDescriptor` for `EVFILT_FS`), no crate. Under D-034 it is recorded in `spec/dependencies.yaml` as a
system-framework link of DEP-WATCH (R8). Every `unsafe` block carries a `// SAFETY:` comment naming the
invariant it relies on (ownership of each CF object, the callback's context pointer outliving the stream, the
run loop's thread). The framework link adds dyld work at every start, watcher used or not: slice 2 measures
the startup delta (`hyperfine` on `ruse --version` and a headless open, with and without the link) and, if it is
above 1 ms, loads the frameworks lazily with `dlopen` at the first subscription. The `CFFileDescriptor` +
`EVFILT_FS` path is **unprobed**: slice 2 probes it first, and if it does not work, the mount notice falls back
to the sweep's `(dev, ino)` compare as on Linux. The
probe built and ran as 93 lines with 10 `unsafe` sites; a full backend is about 250-350 lines, all inside the
`watch` module's macOS file. `objc2-core-services` (+2 crates, Zlib/Apache/MIT, ~65,000 generated lines) and
`notify` 9 (+5 crates, CC0-1.0 and BSL-1.0 outside `deny.toml`, `WatchRoot`) were weighed and not taken (W6).

**Linux (inotify).** One `inotify_init1(IN_NONBLOCK | IN_CLOEXEC)` instance per session. Per distinct parent
directory of a resolved file: one watch (reference-counted on the loop; the same `wd` comes back for a
directory already watched), `IN_MODIFY | IN_CLOSE_WRITE | IN_ATTRIB | IN_CREATE | IN_DELETE | IN_MOVED_FROM |
IN_MOVED_TO | IN_DELETE_SELF | IN_MOVE_SELF | IN_ONLYDIR`. A file that is itself a mount point (a single-file
bind mount, detected when the file's device differs from its directory's) gets a watch on the file instead
(`IN_MODIFY | IN_CLOSE_WRITE | IN_ATTRIB | IN_DELETE_SELF | IN_MOVE_SELF`) and a `:checkhealth` warning, as a
host-side atomic save replaces the host inode and stays invisible inside (moby#15793). The pump waits in
`poll(2)` on the inotify fd and an `eventfd` the loop signals to stop it.

**Windows (later).** Polled now (`Polled(Platform)`). A `ReadDirectoryChangesW` backend (one directory handle
per directory, `FILE_SHARE_DELETE`) fits the same trait and R5's model, but an open directory handle stops the
user renaming an ancestor folder; nvim 0.13 polls files on Windows for exactly that reason (`_watch.lua:424-426`,
#43106). The Windows RFC weighs that against latency; this RFC does not decide it.

**BSD (later): kqueue.** Polled now. The kqueue design revision 5 specified for macOS moves here: per file an
`O_RDONLY | O_CLOEXEC` fd (`O_EVTONLY` is macOS-only), `EVFILT_VNODE`, `EV_CLEAR`, `NOTE_WRITE | NOTE_EXTEND |
NOTE_ATTRIB | NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`; per distinct parent directory one shared fd with
`NOTE_WRITE | NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`; the pump stopped by an `EVFILT_USER` trigger; R3's
kqueue re-arm rules; R5's fd budget. §2 holds its measurements. It ships once CI runs a FreeBSD build (Q7).

### R3. Re-arm on save, rename and delete

- **FSEvents (macOS):** nothing to re-arm. The stream watches paths, so a rename-over, a re-created file and a
  re-created directory are seen at the same path [measured]. A subscription's path changes (`:file`, `:saveas`,
  a buffer rename) and new or dropped subscriptions change the stream (R5, "stream restarts").
- **inotify (Linux):** no per-file re-arm; the directory watch reports entry names. `IN_DELETE_SELF`,
  `IN_MOVE_SELF` (the watch is removed explicitly with `inotify_rm_watch`, as the kernel does not drop it on a
  move) or `IN_IGNORED` on a directory: re-add a watch at the directory's path if it exists and check its
  subscriptions; else `Polled(Error)` until the sweep re-arms it.
- **kqueue (BSD, later):** `NOTE_DELETE`/`NOTE_RENAME`/`NOTE_REVOKE` on a file, or `NOTE_WRITE` on its directory,
  makes the loop stat each subscription of that directory against the `(dev, ino)` it armed and re-open a
  changed one; `NOTE_DELETE`/`NOTE_RENAME`/`NOTE_REVOKE` on the directory re-opens the directory at its path, or
  marks its subscriptions `Polled(Error)`; after an own save the session re-arms at once (§2's table).
- **Symlinks:** the watch is on the resolved file's path (FSEvents) or its directory and name (inotify), as the
  save writes through the link. A re-pointed link (the link changes, not the target) is not seen; the sweep,
  which resolves again, re-arms it.
- **The sweep re-arms.** Every sweep compares each armed subscription's resolved path and `(dev, ino)` for the
  file and the directory with what is there now and re-arms on a difference. This bounds any re-arm the events
  missed to one sweep period.

### R4. Mount verdicts

Before arming, `statfs(2)` on the resolved file's directory, cached with the subscription's directory:

- **macOS:** `f_flags & MNT_LOCAL` false → `Polled(Mount)`; also polled when `f_fstypename` names a FUSE
  filesystem (`macfuse`, `osxfuse`, `fuse*`), which may claim to be local [inferred]. `apfs` and `devfs`
  report `MNT_LOCAL` [measured, `kq2`]; FSEvents worked on FAT32, ExFAT and HFS+ disk images [measured,
  `deep/q3`], whose `MNT_LOCAL` the probe did not record (slice 2 checks it). FSEvents on a network mount is not measured, so it is not
  trusted there.
- **Linux: watch every filesystem that is not a pseudo filesystem; the sweep period comes from a list of
  filesystem types known to be local, and the remote-type list is for status only.** inotify on any of them
  reports what the local kernel does (on Docker Desktop more: it injects host events) and misses other hosts'
  writes, so a watch is always worth having; what differs is how soon the sweep must look for what the watch
  cannot see. **Known local** (the 60 s safety sweep, R5): ext2/3/4 `0xEF53`, xfs `0x58465342`, btrfs
  `0x9123683E`, tmpfs `0x01021994`, ramfs `0x858458F6`, f2fs `0xF2F52010`, zfs `0x2FC12FC1`, bcachefs
  `0xCA451A4E`, exfat `0x2011BAB0`, msdos/vfat `0x4D44`. **Everything else** keeps the 4 s sweep, among them
  overlayfs `0x794C7630` (its upper or lower layer may be on NFS; containers pay today's cost), NFS, SMB, FUSE,
  9P, Ceph, AFS, GPFS, Lustre and any shared-storage type not listed (ocfs2, gfs2, beegfs, orangefs). Emacs's
  own documentation warns that a file on a filesystem without change notification for other hosts' writes
  must not rely on notification alone (`autorevert.el:316-321`). The **remote-type list** names what
  `:checkhealth` reports as "watched (local writes only)": NFS `0x6969`, SMB `0x517B`, CIFS `0xFF534D42`, SMB2
  `0xFE534D42`, FUSE `0x65735546`, V9FS `0x01021997`, CEPH `0x00C36400`, AFS (kafs `0x6B414653`, OpenAFS
  `0x5346414F`), CODA `0x73757245`, GPFS `0x47504653`, Lustre `0x0BD00BD0`. Most values are `linux/magic.h`'s;
  GPFS and Lustre are out of tree [cited by the review, not re-read]. The pseudo filesystems (`proc` `0x9FA0`,
  `sysfs` `0x62656572`, `cgroup2` `0x63677270`, `debugfs` `0x64626720`, `tracefs` `0x74726163`) are
  `Polled(Mount)`: their files change without events.
- **Why a local list decides the period** (revision 6 had it backwards). A type missing from a remote list would
  silently get 60 s for another host's write; a type missing from the local list gets 4 s, which costs only
  wake-ups, today's behaviour. The local list fails toward the cheaper miss. On macOS the same test is
  `MNT_LOCAL` and not a FUSE name.
- **NFS attribute caching** (`actimeo`, up to 60 s, nfs(5)) can make the sweep's stat stale too; `:checkhealth`
  says so for NFS directories, and `:checktime` cannot do better than the client's cache.
- A `statfs` error → `Polled(Error)`.
- **The cache.** The verdict is cached per directory, keyed by the directory's `(dev, ino)`, and dropped with
  its last subscription, when the sweep's re-arm (R3) finds another `(dev, ino)` at the path, or on a
  `Sweep(Mounts)` (macOS `EVFILT_FS`; Linux has no cheap mount notice, so the sweep's `(dev, ino)` compare is
  it). It joins the cache inventory (R8).

### R5. Budget, priority, overflow, sweeps and the lane

**One budget model.** Each backend has a cost function from a new subscription to the units it consumes,
and a cap per unit; a subscription that would pass a cap, or that the kernel refuses for lack of a resource,
is `Polled(Budget(limit))`. Kernel refusals are always honoured whatever the cap says.

| Backend | Unit | Cost of a subscription | Cap | Kernel refusal | Shared with other programs? |
| --- | --- | --- | --- | --- | --- |
| FSEvents (macOS) | paths in the one stream | 1 | 4,096 (the per-stream limit [measured]) | the stream fails to start → every subscription polled, `Sweep(PumpExited)` | the daemon `fseventsd` is system-wide; no per-process fd cost |
| inotify (Linux) | instances | 1 per session (at the first subscription) | — | `EMFILE` from `inotify_init1` (`max_user_instances`, default 128 **per user**) | **yes**: every process of the user (VS Code, rust-analyzer, Dropbox, other ruse sessions) |
| inotify | watches | 1 if the directory is new (0 if already watched) | 256 directories (self-imposed, to leave the shared pool to others) | `ENOSPC` (`max_user_watches`, per user; 8192 on older kernels, scaled with RAM since 5.11) | **yes** |
| inotify | queue | — | — | `IN_Q_OVERFLOW` (`max_queued_events` 16384 per instance) → `Sweep` | no |
| `ReadDirectoryChangesW` (Windows, later) | handles | 1 if the directory is new | 256 directories | `ERROR_NOTIFY_ENUM_DIR` (buffer overflow) → `Sweep` for that directory | no |
| kqueue (BSD, later) | fds | 1 for the file + 1 if its directory is new | `min(256, RLIMIT_NOFILE soft / 4)`, read at start | `EMFILE`/`ENFILE` | the soft limit is per process |

**One priority policy for every backend** (Q3c). When the cap binds, subscriptions are armed in this order:
the focused buffer; other buffers shown in a window; modified buffers not shown (an early W12 is worth most
there); recently shown clean buffers, most recent first; last, buffers already known to have changed (their
state is decided until the user acts). Within the order, **marginal cost** decides: a subscription whose unit
is already paid (on Linux, a buffer whose directory is already watched) costs nothing and is always armed.
Promotion stats the file at once (a change missed while polled is caught then); demotion is lazy, only when a
higher-ranked subscription needs the slot. **Notify-only subscriptions** (Fit 2) rank below every `Act`
subscription, in the same order among themselves, and count against the same caps (4,096 FSEvents paths, 256
inotify directories). The rank is also what the client sends the remote agent (Fit 1).
When another program has used up the user's inotify instances or watches, ruse's subscriptions are polled
from the first one or from the refused directory on, `:checkhealth` names the limit
(`fs.inotify.max_user_instances` or `max_user_watches`), and nothing else degrades.

**`RLIMIT_NOFILE` is not raised.** It only mattered for kqueue's fd cost; FSEvents costs no fds and inotify's
limits are per user. Raising it would also be inherited by every child (the PTY, the shell, language servers,
the clipboard tool) unless each spawn path restored it, and a child using `select(2)` breaks on an fd ≥ 1024
[inferred]. The question returns with the BSD slice (Q3c).

**FSEvents stream restarts** (Q3b). The stream's path set is fixed at creation, so a subscription change
needs a new stream (14-37 ms at 1,000 paths, on the pump thread). The loop batches subscription changes per
pass and hands the pump the new path set; the pump takes the current event id at stop
(`FSEventsGetCurrentEventId`), stops the old stream and starts one with `sinceWhen` = that id, so only the
milliseconds between stop and start are replayed (the replay ends with `HistoryDone`); replaying from the last
event *seen* could replay hours of history after a long idle period. The loop then stats every subscription
once, which covers correctness whatever the replay shows. An unsubscribe does not restart: its path stays in the stream and its events find no
token (ignored) until the next restart for another reason. A burst of opens (`:args **/*.rs`) costs one
restart per loop pass, not per file.

**Overflow.** `IN_Q_OVERFLOW`, an FSEvents dropped or must-rescan flag (scoped to the subscriptions under its
path, R2), `ERROR_NOTIFY_ENUM_DIR`, a read or `kevent` error, or the pump exiting → `Notice::Sweep`: the loop
runs the per-subscription check over the affected subscriptions (all, unless scoped), and the sweep's re-arm
(R3). Overflow sweeps run at most once per 2 s; later causes merge into the pending one.

**Sweep periods** [code: `disk_watch.rs:142-150`, `:211-219`; `persist/journal.rs:58`]. Today one idle sweep
runs 4 s (`journal::IDLE`) after the last key and after the last check, so **an idle editor wakes every 4 s for
as long as it is idle**, and a user typing without a 4 s pause gets no sweep at all. This RFC:

- **decouples** the sweep from `journal::IDLE` (a journal constant, not a disk one) into its own constants;
- gives each subscription a period: a rare **safety sweep of 60 s** while natively watched on a filesystem
  known to be local (R4); **4 s** otherwise (polled, or watched on any other type); **60 s in every case for a
  notify-only subscription** (Emacs, auto-revert off, Fit 2), where nothing acts promptly on the result and the
  visit, save and first-edit checks are the guard. Emacs does not do this by
  default: `auto-revert-avoid-polling` is nil (`autorevert.el:313-325`), so Emacs polls every 5 s on top of
  notification unless the user opts in; the 60 s period is ruse's choice, made because the watch is trusted only
  where the filesystem is known local and every overflow already triggers a sweep. The sweep runs when the
  earliest due subscription is due, after the input-idle condition as today, and checks the subscriptions
  that are due;
- keeps the input-idle condition: the sweep still never runs during continuous typing, so a polled file is
  **not** "at most 4 s late" while the user types; focus gain, an Ex or shell command, `:checktime` and the
  before-save check still catch it. R9 says so.

**The config layer files** (#1152) are checked by the same sweep today: `check_disk` calls `watch_config`
first (`disk_watch.rs:58-61`, `config_apply.rs:133-139`), and the idle sweep runs whenever `config_paths` is set,
even with no file buffer (`:145`, `:212`); `config-model.md:400-404` promises the layer files are re-checked on
idle and calls that watcher-driven. They become subscriptions of their own, `WatchOwner::Config`: the layer
files, the `.ruse/` directory and the trust record, armed on their nearest existing ancestor directories (R1)
by the same backends and periods (an event reloads the config at once; the sweep is 60 s when natively watched
on a known-local filesystem, 4 s otherwise), so they set a sweep due time with no buffer open, in every
profile. **`files.watcher` does not govern them:** under `poll` and `off` they keep
today's 4 s idle check. That key is workspace-scoped and could be set by the very workspace layer whose changes
are being detected; `off` means "no watching of my files", not "stop noticing config changes", and a handful of
`lstat`s every 4 s is today's cost. Chosen over keeping a fixed 4 s for them in every mode, which would wake an
idle editor every 4 s forever and undo the fix above.

So an idle editor whose files and config are all watched natively on known-local filesystems wakes once a minute for
the disk, not every 4 s.

**The pump and its lane (RFC-0038 slice 6; needs slices 1 and 2).**

- **Started by the scheduler.** On `main`, `register_lane` records a lane and starts no thread
  (`apps/tui/src/sched.rs:281-298`; the PTY's threads are spawned in `pty.rs`, handed a `Pump`), and the #2204
  gate (`apps/tui/tests/no_unregistered_threads.rs`, `ALLOWED` at `:18`) fails a `thread::spawn` outside
  `sched.rs`/`sched/` unless `ALLOWED` names its file. The watcher's pump is started by
  a helper in `sched/` (`Scheduler::spawn_pump(key, name, body)`, which registers the lane and spawns
  `ruse-watch`), so no `ALLOWED` entry is needed and later pumps can use it too. On macOS the body runs the
  FSEvents run loop; CoreServices also starts one parked OS work-queue thread that ruse does not spawn (Q3a,
  Tests).
- **Lane key and close.** `LaneKey::Watch`, owner `None` (session-owned). On `main` `LaneKey` has only `Pty`
  and `owner()` returns a `DocumentId` (`sched.rs:169-182`); RFC-0038 slice 2 (`feat/968-lsp-lane`, no PR yet)
  makes it `Option<DocumentId>` for `LaneKey::Lsp`. Slice 2's `close_owner(doc)` cannot close a lane with no owner, so
  the scheduler gains `close_lane(key)`, called when the last subscription goes (the pump stops) and at exit.
- **Tick under the kill-switch.** `RUSE_SCHED=tick` makes `arm()` a no-op (`sched.rs:265-269`), so the loop
  polls each lane at its `tick()`; `LaneKey::Watch` ticks at 100 ms, as `LaneKey::Lsp`.
- **Wake.** Since #2227 (the #2220 fix, on `main`) a wake signals only a loop that is
  waiting for a key, at most once per wait. A burst still costs a pass per wait, so the pump debounces:
  it gathers tokens and delivers when no new event came for 100 ms, or 1 s after the first if events keep
  coming, then wakes once. A busy directory costs at most one pass per 100 ms quiet window, one per second
  under a continuous storm.
- **Bound and policy.** The pump collects **watched objects**, not names: FSEvents subscription tokens (a path
  the table does not know is dropped in the pump), inotify `wd`s (a directory). An inotify event's name is not
  kept; the loop expands a directory to its subscriptions and stats each, which is cheap and keeps the set
  bounded by the number of armed files plus directories. The lane holds at most one undelivered set; if the loop
  has not taken it, the pump merges into it (set union; an overflow flag sticks). That is not slice 2's
  `CoalesceLatest` (replace the entry of the same key, refuse past the bound): slice 2 adds a policy `MergeSet`
  to `Overflow` and to `scheduler.md` §10 for it. The pump never blocks and drops nothing that matters.

**Per-document cost on the loop.** A check is a stat; only a moved stat reads and hashes the file, and a
reload re-reads it and computes its hunks (R6), all on the loop and outside the 8 ms ingest budget. So:

- an event-triggered read for one document runs at most once per second; a document whose stat moves again
  inside that second is checked at its end (a log flushed every second is read once a second, not per write);
- the hunk search runs on the loop only for a changed middle of at most 1 MiB (R6 (E) 1, measured); larger,
  the reload is one head/tail edit until the pool exists;
- a file larger than `rj01::LARGE_FILE` (32 MiB, `persist/rj01.rs:60`) is event-checked by stat only; when it
  moved, the read, the hash and the hunk search run as a pool job (RFC-0038 slice 3, not yet on `main`; until
  it is, today's loop-side read stays for these files, as the sweep does it now). That is an async result
  under D-080's one freshness rule (`crates/core/src/stamped.rs`): the job returns `Stamped { doc, base, payload }`,
  `base` the document's revision when the job was queued and the payload the disk stat before and after the
  read, the hash, the bytes and the hunks. Its kind is `Lag::Exact`: `Current` applies it (the reload, still
  on the loop, R6 deciding when); `Behind` (the buffer changed meanwhile: a reload would now overwrite that
  change) and `Gone` (the buffer was wiped) drop it, and the next check judges again, giving W12 for a modified
  buffer; `Latest` keeps a slow older job from applying after a newer one. On top of the revision, the
  payload's stat must still be the file's stat at apply time, or the result is a torn or superseded read and
  "still moving" below applies. The drop counts join the `replies:` freshness rows of `:checkhealth`;
- the per-batch cost is recorded in `spec/perf-baseline.yaml` (Tests).

**"Still moving".** The check records the stat before and after the read. If they differ, a writer was still
writing: the result is discarded (no reload, no message) and the document is checked again 100 ms later,
doubling to 1.6 s, after which the sweep owns it. The deadline joins the scheduler's `wait_hint` as
`disk_wake_ms` does.

### R6. When a reload may happen

**What a reload of a clean buffer does to state in flight** [code]. `Workspace::reload_undoable`
(`crates/core/src/workspace/buffers.rs:187-213`) calls `Document::reload_tracked` (`crates/core/src/document.rs:826-838`):
one `Edit::lines_changed` transaction (the shared head and tail kept, the middle replaced, `edit.rs:58`) with
`sync_undo` before and after (`:832`, `:834`) and `mark_saved`. **Only the focused View's** marks, change list and jumplist are carried through that edit (`View::tracked`,
`view.rs:70-104`, gathered by `with_tracked` for the focused buffer only, `buffers.rs:197-199`); a document
that is not focused gets `reload_tracked(bytes, &mut [])` (`:201-202`), and every View of the document, the
focused one's cursor included, is only snapped afterwards (`:205-211`): another window on the buffer, a
split of the same buffer, a hidden buffer's View in the arena. Every cursor, the Visual anchor, the Emacs
mark and the Insert-session positions are only **clamped** into the new text (`snap_offsets`, `view.rs:19-62`),
so they keep their byte offset over different text. The Insert-session fields and the block insert are **per
View** (`block_insert`, `editor/mod.rs:159`; `insert_start`, `insstart`, `insstart_line`, `:277-291`; reset per
View at `view.rs:207`, `:236-239`), so a View that is not focused can hold them too. "Clean" matters: a buffer
whose undo state is not the saved one (`is_modified`, `document.rs:811-813`) is never reloaded (W12 instead), so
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
| An open undo block on the document: a `:normal` or `:g` line (`as_normal`, `nested.rs:223-229`; `:g` runs through it, `nested.rs:342-350`, `:420`), a replay's block until the pass after its last key, the recovery offer's synchronous group (`apply_recovery`, `dispatch/open.rs:194-208`) | `Document::undo_block` (`in_undo_block`, `document.rs:578`); inside it `Document::apply` forces `GroupHint::JoinPrev` (`:466-470`) | the check runs after every Ex command, nested ones too (`ex_line.rs:297`), so a nested `:checktime`, or an Ex command run by a replay's last key, reloads while the block is open: the reload's `sync_undo` (`:832`, `:834`) does not stop the forced join, so the reload becomes part of the block (its first change, if the block had none yet), the block's later changes join it, and `mark_saved` marks a node in the middle of the group; `:normal` also suspends the replay queue (`nested.rs:223`), so `Session::replaying` is false there | **breaks state** (one `u` takes back the reload and the user's edits together; the saved node sits inside a group) |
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
- **(d) Reload at the check, carrying what can be carried; defer only what cannot be carried or is in
  flight** (revision 5; kept as the base of (E) below). The reload lands when ruse looks (an event, focus gain, idle, `:checktime`), the frame shows
  the new text before the next key, and the positions follow their text:
  - **every View of the document**, shown or hidden (the arena keeps a hidden buffer's View), has its marks,
    change list, jumplist, cursor, Visual anchor and Emacs mark, and Insert-session positions (`insert_start`,
    `insstart`; `insert_col` and `insstart_line` re-derived) carried through the reload's edit. Today only the
    focused View's `tracked()` is (above): that is a **pre-existing bug**, the common watcher case (a change to
    a buffer in another window or a hidden one), fixed by slice 1a: the reload gathers every View's
    `tracked()` plus these fields. **A position goes with the byte it sits on.** `Edit::lines_changed` keeps a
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

**(E) Recommended (revision 6): (d)'s timing, a reload by hunks, the viewport carried, the change shown and an
overlapping first edit warned.** The maintainer reopened Q2 ("parity is the floor"); a study (`deep/q2`, sim
scripts reproduce the numbers) asked whether timing can remove the race between a reload and the user's next
key, and what decides the harm.

*Timing cannot remove the race* [modelled: `sim/race.py`, `race2.py`; human timing from Woods et al. 2015
(PMC4374455, simple RT ≈ 231 ms), the stop-signal consensus (Verbruggen et al. 2019, eLife 46323, SSRT 200-250 ms)
and Dhakal et al. CHI 2018 (mean inter-key interval 238.7 ms)]. With the reload at once, the next key was
planned against the old text in 27-64% of reloads that land while the user is active in the coding scenarios,
and 74-96% in the prose and `browse_repeat` scenarios (`race.out`). An input-quiet gate of 0.3-1 s lowers that
only to 18-53% and 39-81%, while turning 8-44% (normal typing) or 23-83% (fast typing) of clean
reloads into W12, because the user's next change lands first; a held key starves the gate for 12-22 s at p95.

*Overlap decides the harm* [measured on ruse's history, `sim/hunks.py`, 1,320 file changes]. Today's single
head/tail edit (`Edit::lines_changed`) replaces on average 30% of a changed file (median 10%, p90 87%); the
real changed hunks cover 2.7%. A checkout of `HEAD~20`: 42% against 4.5%. A `rustfmt` reflow: up to 85%
against 0.7-2.3%. Every position in the replaced middle loses its text (R6's carry rule), so the reload's
shape, not its timing, is what puts the user's next key on text they did not mean.

*What others do* [cited, `deep/q2` sources]: none gates on input quietness. nvim 0.13 debounces 100 ms, then
`:checktime` (`autoread.lua`), and handles `K_EVENT` even between an operator and its motion (`normal.c:1125`);
it restores the cursor and `topline` by line number (`fileio.c:3146`, `:3226-3227` in 0.12.7). Emacs 31.1 reverts
from `read_char`'s special events (`keyboard.c:3101-3110`) with a 2.5 s lockout after a notification
(`autorevert.el:697-781`), and has an optional diff-based revert (`revert-buffer-with-fine-grain`,
`files.el:7342-7385`). VS Code replaces by one prefix/suffix edit; Zed diffs and applies the diff
(`buffer.rs:1593-1660`, `:1720-1734`); JetBrains applies only at activation points and auto-merges when it can
(`canApplyMerge`); Helix does not detect. Nobody highlights a reload.

So (E) keeps (d)'s timing, with **no quiet gate**, and adds:

1. **A reload by hunks.** One transaction (`TransactionOrigin::Reload`, one undo step) with one edit per changed
   block of lines. The hunks come from the bounded Myers search ruse already has (`apps/tui/src/persist/diff.rs`:
   `MAX_D` 2,000 differing lines, `MAX_WORK` 20,000,000 steps, `MAX_LINES` 1,000,000, `:13-17`) over the lines
   between the shared head and tail, **cut on bytes first** (as `Edit::lines_changed` does, `edit.rs:58`), so only
   the changed middle is split into lines; when the search stops, the reload falls back to today's one
   `Edit::lines_changed`. **Cost, measured by the revision 6 review** (release build of `persist/diff.rs`, scratch
   `myb`): splitting a whole text into lines costs ~15 ms at 15 MiB and ~30 ms at 32 MiB, and the search alone
   23-46 ms when its bound stops it (100,000-490,000 lines, 1,500-2,000 changes); and on a 2.1 MiB middle of
   65,000 lines, 4 ms for 10 changes, 10 ms for 500, 20 ms for 999, 11-13 ms for 1,500-4,000 changes with the
   search stopped: 20 ms is over the 8 ms ingest budget, so 2 MiB (revision 7) was too high; `diff::unified` splits the
   whole text even when it then skips the search past `MAX_LINES`. So on the loop, the search runs only when the
   changed middle is at most **1 MiB** (`RELOAD_DIFF_ON_LOOP`); above it, until RFC-0038 slice 3's worker pool is
   on `main` (it is not: `feat/968-worker-pool`, no PR, checked 2026-12-11), the reload uses the single head/tail
   edit, which is today's behaviour and cost; once the pool lands, the search for a larger middle runs in the
   pool job with the read and hash (R5). R6's carry rule (head, middle, tail, the boundary gravity) applies **per hunk**: a
   position between two hunks is carried by the length change of the hunks above it. The diff is frontend code
   (`persist/`); the core gains `Workspace::reload_hunks(id, edits)` beside `reload_undoable`, taking the edit
   list and gathering every View's tracked positions itself, so the core stays IO-free (D-039).
2. **The viewport carried.** Each View's first visible line is carried like the cursor (`View::top` is a row
   index today, set by the frontend, `crates/core/src/editor/view.rs:735-743`); inside a hunk it keeps its line
   number, clamped. The window shows the same text after a reload above it; `H`/`M`/`L` target the same text.
   `skipcol` (the virtual columns of a wrapped top line scrolled out, `view.rs:822-829`) is kept when the top
   line is carried and reset to 0 when the top line falls in a hunk, since its line was replaced. Manual folds
   already follow edits by line anchors (`apps/tui/src/folds.rs:16`), so they follow the hunks; indent folds
   are recomputed per revision (cache C4).
   nvim restores `topline` by number (above); this diverges and gets a parity row.
3. **The change shown.** A reloaded hunk that intersects a visible window is highlighted for 1.5 s, or until the
   document next changes, or until `<C-l>`. The highlight is a decoration layer of its own in the painter,
   drawn under the selection and search layers, from the hunk anchors; its end is a deadline in the scheduler's
   `wait_hint` (RFC-0038 K2), so the frame that clears it is woken for, not polled. The message is `"{name}" reloaded: {n} change(s) (u undoes)` under
   Vim/Native and ``Reverting buffer `{name}'`` under Emacs (`autorevert.el:851`), at most one per document per
   second (R5's read bound). A config key (`files.reload_highlight_ms`, default 1500, 0 off) arrives with the
   highlight (`config-model.md` derives keys with their feature). Per-hunk reload and the viewport carry belong
   in slice 1b with the highlight; slice 1a is the bug fix alone.
4. **An overlapping first edit warned, never blocked.** The reloaded hunks are tracked as anchors. The first
   command that changes the document within 1 s after the frame that first showed the reload is checked, **if
   its transaction's origin is `UserInput` or `Macro`** (`transaction.rs:9-25`): a language server's edit or
   format, a plugin, a remote peer or another reload is not the user's aim and is never blamed on them. It warns
   if its change meets a reloaded hunk; or, for a command whose target was chosen by a count or a line motion
   (`3jdd`, `5x`, `dj`), if the span from the cursor's carried position to the change meets one (a search or
   mark motion, `Gdd`, `/pat<CR>x`, aims by content and is judged by its change alone); or, for an Ex range
   given by absolute line numbers, if the lines above the range do (`:10,20d` after lines were inserted above
   line 10; `:.d` is relative and is not warned). The command runs, then the warning shows with an RFC-0041
   code, `file.reload_overlap`: "the change touched text reloaded from disk {ms} ms before; u undoes it" (`C-/`
   under Emacs). `u` undoes the command; a second `u` undoes the reload. Nothing is blocked or discarded. A
   buffer hidden when it was reloaded was never shown, so its 1 s window opens at the first frame that shows
   it, and only if that comes within 1 s of the reload; otherwise no warning applies.
5. **Unchanged:** the deferral rows, the reload-wanted set and `FileChanged` firing once (R7); `FileChanged` may
   carry the hunk ranges. A deferred landing is shown and warned the same way.
6. **Open, with its own D-record later:** a 3-way merge into a **modified** buffer (the base is the text last
   read or saved, as JetBrains' `canApplyMerge`): it would retire the W12 cost of the deferral rows and of every
   modified buffer. Not in this RFC.

Rejected beside (a)-(c): **(e) an input-quiet gate** (wait until the user has paused 0.3-1 s): it lowers the
race only from 27-64% to 18-53% (coding) and from 74-96% to 39-81% (prose, browsing), turns 8-83% of clean reloads into W12, and starves for 12-22 s under a held
key. **(f) Swallow or confirm the first key after a reload:** about 12% false positives [modelled], decided by
timing rather than overlap, and it breaks a half-typed chunk of keys apart (`d` swallowed, `w` run).

**Uncertain, recorded:** the race constant τ and the key-stream model are modelled, not measured in an editor
(an opt-in local histogram of inter-command intervals would settle them); overlap is measured on ruse's own
commits as a proxy, and coding agents may overlap far more; the 1 s and 1.5 s constants are judgement; the Myers
cost is measured only in isolation (the review's `myb`), not on the reload path; slice 1b's bench times the
worst case at the 1 MiB loop bound and must keep it within the 8 ms ingest budget, or the bound drops.

**The predicate, per profile.** It reads no core `Mode` (the Emacs profile is in core `Mode::Insert` for good
after its first printable key, `normal_keys.rs:427-428`; profile tests feed that mode):

| Defers the reload of | Vim and Native profiles | Emacs profile | Why it cannot be carried |
| --- | --- | --- | --- |
| every document | a macro or `@:` replay in progress: keys queued (`Session::replaying`) **or its undo block not yet closed** (`Session::macro_undo` is `Some`: the block closes on the pass after the last key, `replay.rs:35-38`, so an Ex command as the last key, `@:` included, is still inside it) | the same, when keyboard macros come (none today) | a replay can switch buffers; its keys were recorded against the old text; its one undo block |
| the document holding it | an open undo block (`Document::in_undo_block()`) | the same | a reload inside it joins the block (`document.rs:466-470`) |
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
`autocmd.c:2724-2727`), and nvim 0.13.0's watcher too; (E) keeps that timing. These parts diverge and are
recorded by slices 1a (the deferral and carry) and 1b (the rest) per the parity process (#1907), justified in D-084 by the tables
and numbers above:

- a row in `docs/parity/neovim.md` "Deliberate divergences": *'autoread' reload during a replay, a block
  insert, a confirm loop or a half-typed command* | nvim reloads at the next check | ruse waits until the
  replay, block insert, `:s///c` loop or command ends; messages show at once | a reload there edits text the
  replay or command did not see, or lines never selected (RFC-0043 R6) | persistence-and-recovery §5;
- a row *cursor and Insert positions across an 'autoread' reload* | nvim restores the cursor's line and column
  (`fileio.c:3227-3228`) and leaves `Insstart` as it was [inferred: `buf_reload` does not touch it] | ruse carries the cursor and the Insert-session positions through
  the reload as marks, re-seating a session whose start was replaced | stop points and `'[` stay on their
  text | same;
- a row *the window across an 'autoread' reload* | nvim restores `topline` by number (`fileio.c:3226`) | ruse
  carries each window's first visible line with its text | the window shows the same text after a change
  above it | same;
- a row *how an 'autoread' reload edits the text* | nvim re-reads the whole buffer | ruse replaces only the
  changed hunks (bounded Myers; the head/tail edit as fallback), as one undo step | positions outside the
  hunks keep their text (30% to 2.7% of a file replaced, measured) | same;
- a row *showing an 'autoread' reload* | nvim shows nothing for a silent reload | ruse highlights the reloaded
  hunks in view for 1.5 s and says `"{name}" reloaded: {n} change(s) (u undoes)`, and warns after a first edit
  within 1 s that overlaps them | the user sees what changed and when an edit landed on it | same;
- `spec/PRD.yaml` F-008 notes (the `'autoread'` sentence near the #619 buffer-state note, `:804`): "…re-read
  as one undoable change of the changed hunks, carrying the cursor, the viewport and Insert positions,
  shown and warned on overlap; deferred during a replay, an open undo block, a block insert, a confirm loop or
  a half-typed command (RFC-0043)";
- `spec/config-schema.yaml` `editor.autoread` desc (`:145`): add "The reload carries the cursor and an Insert
  session with their text, and waits while a macro replays, a block insert is armed, `:s///c` asks or a command
  is half typed (D-084). The reload replaces only the changed lines and carries the window too."

**The judged event.** After each check the session emits `FileChanged { doc, state, reloaded, mode }` internally:
the hook point for `FileChangedShell`/`FileChangedShellPost` when ruse has autocmds, for Emacs's
`after-revert-hook`, and for plugin subscriptions (§ Fit 3). Nothing consumes it in this RFC's slices but the
`:checkhealth` counters and the tests.

### R7. `files.watcher`

| Value | OS watch | Idle sweep | After Ex/shell, `:checktime`, focus gain, before save |
| --- | --- | --- | --- |
| `native` (default) | yes, where R2-R5 allow (Emacs profile with `editor.autoread` off: buffer watches are notify-only) | 60 s for files watched natively on a known-local filesystem and for every notify-only buffer; 4 s for the rest (R5) | yes |
| `poll` | no | 4 s (today's triggers: the rollback) | yes |
| `off` | no | **config files only, 4 s** (R5) | yes |

`scope: workspace` as today; a change applies to subscriptions made after it. R6's rule holds under all three.
`RUSE_SCHED=tick` does not change it.

**The judged event fires once per change.** `FileChanged { doc, state, reloaded, mode }` (R6) is emitted once, at the
decision: when the check judges the change and acts on it (reloads, gives W12/E211, or with `'autoread'` off
gives W11) or, for a notify-only subscription, shows it (sets `[disk changed]`). **It fires for notify-only
subscriptions too**, carrying `mode: NotifyOnly`, so a plugin sees the change while ruse does not act on it. A change whose reload waits in the reload-wanted set emits nothing while it waits and emits once
when it is judged afresh, with the outcome of that judgement. A reload's event carries its hunk ranges (R6 (E)). It never fires both at the wait and at the
landing, as Vim's `FileChangedShell` fires once per change. `[disk changed]` meanwhile is status, not an event.

### R8. Spec and doc changes (made by the slices that ship them, AGENTS.md)

- Slice 1a: `docs/parity/neovim.md`'s deferral row, PRD F-008 notes and the `editor.autoread` desc (the deferral
  rows and the carry of every View); XPLAT-005 note; the stale PERSIST-001 note (`design-requirements.yaml`: "no
  mtime/hash check") corrected to #938's judge.
- Slice 1b: the parity rows for the reload by hunks, the viewport and the highlight and warning; the
  `editor.autoread` desc's sentence on hunks; `files.reload_highlight_ms` in `spec/config-schema.yaml` (int,
  default 1500, 0 off, scope user); the code `file.reload_overlap` in RFC-0041's table; the sweep constants split
  from `journal::IDLE`; `config-model.md`'s #1152 paragraph updated for `WatchOwner::Config` (watched, 60 s or
  4 s, and 4 s under `files.watcher` `poll`/`off`).
- Slice 2 also: `files.watcher` desc gets R7's table and loses "not yet runtime-wired" (`files.exclude` keeps it).
- Slice 2: the cache inventory (`query-and-snapshot.md` §8, RFC-0039 R3) gains two rows: **C7** the mount
  verdict per watched directory (key: the directory's `(dev, ino)`; invalidated when its last subscription goes,
  the sweep finds another `(dev, ino)` at the path, or a `Sweep(Mounts)`; bound: one per watched directory,
  within R5's budget; counted: hit a cached verdict, rebuild a `statfs`), and **C8** the subscription table (key:
  the owner, the resolved path, the file's and directory's `(dev, ino)`, `files.watcher`, the profile and
  `editor.autoread`; invalidated by `BufferWiped`, a path change, an own save, a setting change and the sweep's
  re-arm; bound: one entry per file buffer; counted: rebuild a re-arm or stream restart). Both are derived, so
  dropping either is safe (CACHE-003): the next sweep re-arms. `persist::disk`'s seen-table is **not** a cache
  and gets no row: it records what ruse last read or wrote, and dropping it would turn ruse's own saves into
  W11. `files.exclude`'s description says it applies to directory watching, not to open files (R1).
- Slice 2 also: **DEP-WATCH** `usage: own`, purpose "open-file watcher: own FSEvents FFI (macOS, std only) and
  inotify (Linux, `libc`) behind `FileWatcher` (D-084)", `alternatives: [notify 9 (wrapped; the
  directory-watching candidate, its own RFC), objc2-core-services (bindings), kqueue (own; BSD), polling sweep
  (own)]`, `exit_strategy: FileWatcher trait swap`, and a note that the macOS backend links the CoreServices and
  CoreFoundation system frameworks through an own FFI (no crate; D-034's record of a new link); **CAP-WATCHER** `implementation: own`, `prd: [F-008]`;
  `scheduler.md` (`LaneKey::Watch`, `MergeSet`, `spawn_pump`, `close_lane`, the CoreServices OS thread);
  `apps/tui/src/watch/**` and its tests join the platform-sensitive paths (`github-workflow.md` §6, AGENTS.md).
- Slice 3: XPLAT-005 evidence and status `partial` (NFD half: #2217); the Linux CI jobs (Tests).
- BSD slice: a FreeBSD `cargo check` step in CI first (Q7), then the kqueue backend.
- The acceptance PR (made): RFC-0038's slice table row 6 becomes "#1012 | **v0.2.19** | … | **needs 1, 2**" (slice 1's
  lanes and waker, slice 2's owner-less lane key and lane policies).

### R9. `:checkhealth`

A "files" section: the setting and backend; per file buffer `watched`, `watched (local writes only)` (a
remote-type filesystem), `polled (<reason>)`, with its filesystem type and sweep period; each budget unit in
use against its cap and the kernel limit it hit, if any (`max_user_watches`, `max_user_instances`, the 4,096-path
stream); a single-file bind mount warning; an NFS attribute-cache note; sweeps caused by overflow or mount
changes; FSEvents stream restarts; reloads deferred, done (by hunks or whole) and warned; and the plain
statement that the sweep waits for an input pause, so a polled file can be late while the user types.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? |
| --- | --- | --- | --- | --- |
| 0 | #1012 | v0.2.19 | this RFC, D-084 | — |
| 1a | new (bug) | v0.2.19, first | **the bug fix, no watcher**: reproducers written against today's code (block insert + focus gain; Insert after caret keys + idle reload, `CTRL-U` stop; a replay running past the idle period; a `:s///c` loop + focus gain; `:normal`/`:g` with a nested `:checktime`; a replay ending in `:checktime`; a reload of a buffer in a window that is not focused and of a hidden buffer, whose marks today are only snapped); the deferral predicate per profile; the nested after-Ex check moved to the end of the top-level line; the reload-wanted set; the carry of every View's marks, cursor, anchor, mark and Insert positions with the re-seat, through today's single head/tail edit; the parity row for the deferral; `pty_disk_changed.rs`'s trigger tests pinned to `files.watcher = poll` once slice 2 lands | yes |
| 1b | new | v0.2.19 | **the reload feature**: the reload by hunks (`Workspace::reload_hunks`, `persist/diff.rs` with the byte cut, the 1 MiB loop bound), the viewport carry with `skipcol`, the message, the highlight layer with `files.reload_highlight_ms`, the overlap warning (`file.reload_overlap`, an injectable clock on `Session`); `[disk changed]` kept set while the file is gone, in every profile (today a `Gone` check clears it, `disk_watch.rs:79-83`); the sweep constants split from `journal::IDLE` (the config files keep the 4 s sweep in 1b: `WatchOwner` exists only from slice 2, which gives them their watch and periods); their parity rows and spec notes | needs 1a |
| 2 | #1012 | v0.2.19 | `watch` module, trait, `Fake`, subscriptions, R5's priority and budget, per-document checks with the rate limit and still-moving re-check, the judged event, `files.watcher` wired; **FSEvents backend** (own FFI, one stream, restarts, `EVFILT_FS`); `spawn_pump`, `close_lane`, `MergeSet`, `LaneKey::Watch`; `:checkhealth` section; DEP-WATCH, CAP-WATCHER, platform-sensitive paths | needs 1 and RFC-0038 slices 1-2 (and #2220) |
| 3 | #1012 | v0.2.19 | inotify backend: directory watches, the single-file bind mount case, `IN_Q_OVERFLOW` → sweep, `EMFILE`/`ENOSPC` → polled, `f_type` status; Linux CI jobs and measurements (Q1); XPLAT-005 evidence | needs 2 |
| BSD | new | not scheduled | a FreeBSD `cargo check` in CI, then the kqueue backend (R2, R3, R5's fd budget, Q3c's `RLIMIT` question) | needs 2 and a CI runner |

Slice 3 may slip a release without harm: Linux keeps today's sweep. Windows has its own RFC (R2).

### Tests

- **R6 deferral and carry** (every platform, required CI; slice 1a), each with a changed file and a clean
  buffer, and each state-breaking case written first against today's code, where it must fail:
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
    window reloads at once; **a window that is not focused** on the reloaded buffer (a split, and another
    buffer's window focused) and **a hidden buffer**: their marks, change list, jumplist and cursor keep their
    text, where today they are only snapped (must fail on today's code);
  - *Emacs profile*, `editor.autoread` on: with no minibuffer, a change reloads (the profile sits in core
    Insert); with an active region, it reloads and the region keeps its text; with an open `C-x C-f` minibuffer,
    it reloads; with `C-x` pending, it waits for the command; with `editor.autoread` off, nothing reloads and
    nothing is said.
- **R6 (E)** (slice 1b unless noted; time-dependent ones use an injectable clock on `Session`):
  1. hunk carry: the file changes at line 2 (+3 lines) and at line 900; a cursor at line 450 ends on the same
     text, now at line 453;
  2. the middle rule per hunk, and the boundary at a hunk's first line;
  3. past `MAX_D`, and for a changed middle over 1 MiB, the reload falls back to one head/tail edit, still one
     undo step; a 30 MiB file whose middle is small runs the search on the middle only;
  4. viewport carry: 10 lines inserted above the window; the window shows the same text, and `H`/`M`/`L` target
     the same text;
  5. one `u` after a reload by hunks restores the old text exactly; the saved node is after the reload;
  6. the highlight shows only when a hunk is visible; it clears by time or at the next change; it is
     off at 0; it never shows for a hidden buffer;
  7. the message text per profile; at most one per document per second;
  8. the warning fires: the reload replaces the cursor line, `dd` 200 ms later warns; `u`, `u`;
  9. the warning's span: `3jdd` crossing an inserted hunk warns;
  10. an Ex range by line numbers: `:10,20d` after an insertion above line 10 warns; `:.d` does not;
  11. no warning: `dd` outside the hunks; after more than 1 s; motions only; a second command; an LSP format
      or a plugin edit over a hunk; `Gdd` and `/pat<CR>x` whose change misses the hunks, though the cursor
      crossed one; a buffer hidden at the reload and shown 2 s later;
  12. Insert: typing at a re-seated position inside a hunk warns once;
  13. Emacs: `C-k` on a reloaded line warns and names `C-/`; an active region does not defer;
  14. a deferred landing after `:s///c`: `dd` within 1 s warns;
  15. a replay started within 1 s that edits a hunk warns once; a replay in progress still defers;
  16. `FileChanged` fires once and carries the hunk ranges;
  17. (with #668) a remote verdict applied on the client reproduces 1, 4 and 8;
  18. no gate: a notice arriving between two Normal commands applies on the next pass.
- **Gone indicator** (slice 1b): under the Emacs profile a file deleted under a clean buffer sets `[disk changed]`
  at the next check with no E211 message, and later checks keep it set while the file stays gone; re-creating
  the file with the same bytes clears it. Under the Vim profile the same deletion gives E211 once and keeps the
  indicator set.
- **Config.** Slice 1b: a layer file edited with no buffer open is still reloaded by the 4 s sweep (no
  `WatchOwner` yet). Slice 2: under `native` an edit reloads at once by its event, with no buffer open and with
  every buffer natively watched; `/etc/ruse/config.toml`, the user `config.toml` and `.ruse/` created where
  they were absent (and their parent directories with them) are seen by the ancestor watch; on macOS the
  `/etc` → `/private/etc` symlink is resolved; under `poll` and `off` the config keeps the 4 s sweep; an Emacs
  session with auto-revert off and no file open runs the pump for config alone and wakes for the disk once a
  minute.
- **Unit, fake backend** (slice 2): a clean buffer re-reads, a modified one gets W12, a deletion E211; a
  duplicate event costs a stat; a lost event is found by the sweep; own saves (rename-over and in place) are
  silent; a token for a wiped buffer is ignored; `Sweep` checks all; a torn read is discarded and retried;
  the per-document rate limit holds; a file over `LARGE_FILE` hashes and diffs on the pool; the budget polls the
  excess in R5's priority order, promotes with a stat, demotes lazily and reports the kernel limit; the sweep
  period is 60 s for a native subscription on a known-local type and 4 s for any other (polled, overlayfs, NFS, an unknown type); `poll`/`off` arm
  nothing; under `off` the only idle deadline left is the config files' 4 s; the Emacs profile with `editor.autoread` off arms its buffers notify-only: an event sets `[disk changed]` and
  never reloads or announces, and **an Emacs session with a file open, auto-revert off and every subscription
  idle has no idle deadline under 60 s**, natively watched or polled; an FSEvents `MustScanSubDirs` under the
  workspace root (a `cargo build`) sweeps no subscription whose target is outside the flagged path; with the config
  watched on the ancestor `$HOME` while `~/.config` is absent, a `MustScanSubDirs` flagged at `~/.config` (on the
  way to `~/.config/ruse/config.toml`) sweeps that config subscription; notify-only subscriptions are polled
  before any `Act` one when the cap binds; `FileChanged` fires for a notify-only buffer with `mode: NotifyOnly`;
  and a burst of overflow
  flags sweeps at most once per 2 s.
- **Platform** (real kernel, temp dir; slices 2-3): rename-over, in place, truncate, append, delete,
  re-create, a symlinked file, **the parent directory renamed away and re-created, removed and re-created, and
  replaced by a rename** (a later write is seen once the path exists); a FIFO is `Polled(NotRegular)`;
  event-to-check under 250 ms after the last write; fds and threads back to baseline after many open/close
  cycles; a forced cap of 2 polls the third file. macOS: a stream restart from the last event id loses no
  change made during it; a forced `UserDropped` sweeps; an image volume mounted and ejected raises
  `Sweep(Mounts)`. Linux: an exhausted `max_user_watches` (a test-only cap) polls.
- **CI plan.** Linux runs in the required `rust` job, plus (slice 3) loopback NFS, `sshfs` to localhost, a
  single-file bind mount and a forced overflow (`fs.inotify.max_queued_events` lowered by `sysctl`), where the
  runner allows them. WSL2 and Docker Desktop are measured by hand and recorded in the appendix. **FSEvents runs
  only on macOS**: `rust-macos` is not required, so slice 2 adds `apps/tui/src/watch/**` and its test file to the
  platform-sensitive paths, which makes the lead wait for `rust-macos` on any PR touching them, and the
  maintainer's pre-push `verify --full` runs them on macOS. BSD: a FreeBSD `cargo check` step comes first (R8).
- **Gates:** the `no_unregistered_threads` test (#2204) passes with no new `ALLOWED` entry; the thread test of
  RFC-0038 slice 3 runs with `files.watcher = poll`, and a new case with a watched file asserts the threads ruse
  spawns (main, watchdog, `ruse-watch`: 3), and on macOS counts CoreServices' work-queue thread separately (it is
  the OS's, started by `FSEventStreamStart`); the `sched_latency` bench (#2204) gains "keys paint during a
  directory storm" (a script rewriting files beside an open one, key-to-paint p99 recorded).
- **Perf:** check cost per batch at 1, 100 and 1,000 watched buffers; disk wake-ups of an idle session with 100
  watched buffers (one per 60 s, none from events); stream restart time at 1,000 paths; the Myers search at the
  1 MiB loop bound and, once the pool exists, at the 32 MiB edge.

## Side effects and mitigations

- **One more thread** while any file is watched: owned by the scheduler, started with the first subscription,
  stopped with the last; folded into the loop's own `poll` once ruse owns its tty reader (RFC-0030, unmerged;
  on macOS the run loop or dispatch queue stays, Q3a). On macOS CoreServices adds one parked OS thread.
- **Busy directories** cost at most one pass per 100 ms quiet window and a stat per subscription there.
- **Per-user inotify limits** are shared: ruse takes one instance and at most 256 watches, and polls when
  others took the pool. FSEvents adds load to the system-wide `fseventsd`, as every Mac application does.
- **A reload while you are in Insert or have a selection.** The text changes under an open session, as in
  nvim; the frame shows it before the next key, the changed hunks are highlighted, and the cursor, viewport and
  session follow their text. A first edit that overlaps the change within 1 s is warned about after it runs.
- **A deferred reload can become W12.** While a replay runs, a block insert is armed, a `:s///c` loop asks, an
  undo block is open or a command is half typed, the reload waits; if the user then completes it, the buffer is
  modified and the reload is lost to W12 and a refused `:w`, the cost (a) pays everywhere, here confined to
  states that last milliseconds or that the user rarely leaves open (the 3-way merge, open item 6, would retire
  it). `[disk changed]` shows meanwhile.
- **The sweep slows for watched files** on known-local filesystems from 4 s to 60 s: a change the watch missed (a
  lost event that was not an overflow) is found up to a minute later instead of 4 s, unless a focus gain,
  command or `:checktime` comes first. That includes **E211**: a deletion the watch saw is reported at once,
  but where the watch is silent (FSEvents while the parent directory is gone, R2) the sweep's 60 s is the bound,
  not 4 s.
- **`files.watcher = off` now also stops the idle sweep of file buffers**, as its description always promised;
  the config files keep their 4 s idle check (R5).

## Rollback

`files.watcher = "poll"` (per user or workspace, no rebuild) restores today's triggers for file buffers; it does
not undo slices 1a and 1b, which change how every reload behaves under every trigger. Slice 1a is a bug fix and
stays. Slice 1b's highlight turns off with `files.reload_highlight_ms = 0`; the reload by hunks, the viewport
carry and the overlap warning have no switch: rolling them back is a revert of slice 1b, after which a reload
is today's single head/tail edit again with 1a's carry. A revert of slices 2-3 removes the watcher. No format,
protocol or persistent state changes.

## Reference Invariants

INV-SCHED-1, INV-FAIL-BOUNDED, INV-ASYNC-ORDER, INV-NO-GLOBAL-STATE, INV-TXN, INV-UNDO, INV-ORIGIN,
INV-CAP-DEGRADE, INV-PLUGIN-NO-CORE: how each is met is in [§ Fit 5](#fit-with-ruses-long-horizon-commitments).
Message codes and wording: RFC-0041 (D-082).

## Failure modes & Recovery

- **Events lost** (overflow → an immediate sweep; network FS, a missed re-arm): the sweep finds the change
  within its period of idleness (60 s native on a known-local type, 4 s otherwise) or at the next focus gain,
  command or `:checktime`, and re-arms.
- **Spurious or duplicate events:** a stat each; the judge says `Same`.
- **The pump exits** (or the FSEvents stream fails to start): its lane closes; the loop logs once, sweeps, and
  subscriptions are `Polled(Error)` until re-armed by the sweep.
- **A mount changes** (macOS `EVFILT_FS`): `Sweep(Mounts)` re-runs R4 and checks every subscription.
- **A torn read:** discarded (R5).
- **Pre-existing, not introduced:** `Seen::of` (`disk.rs:68`) pairs the hash of the bytes ruse wrote with a stat
  taken after the write returns; another writer in that window (microseconds) would be recorded as ruse's own.
  A follow-up, not fixed here.

## Security impact

None new beyond metadata ruse already stats. A workspace config can set `files.watcher = off` (scope
`workspace`, not `security_locked`): it removes the watch and the idle sweep of file buffers, never the config
files' own 4 s check (so the layer cannot hide its own changes) nor the before-save conflict check, so a save still never overwrites an external change silently.

## Performance impact

Revision 5 said "an idle editor with watched files does not wake"; that was false. Today the idle sweep wakes
an idle editor every 4 s for as long as it is idle (`disk_watch.rs:142-150`, `:211-219`). With this RFC, an idle
editor whose files are all natively watched on known-local filesystems wakes for the disk once a minute (the safety
sweep), and an event costs one batch, a stat per affected subscription and at most one read, hash and hunk
search per document per second. The hunk search runs on the loop only for a changed middle of at most 1 MiB;
a larger middle uses today's single head/tail edit until RFC-0038's worker pool exists, and then runs in the
pool job. Polled files and files on other types keep the 4 s idle sweep. The sweep itself is unchanged and is
being cut by #2219. The search's cost on the reload path is timed by slice 1b's bench (R6 (E) 1).

## Compatibility & Migration

No format or protocol change. `files.watcher` keeps its values and default; `off` gains its documented
meaning. R6 changes, under every trigger, how a reload edits the text (by hunks), what it shows, and where the cursor and an Insert session end up after a reload and
defers it during a replay, a block insert, a `:s///c` loop or a half-typed command.

## Observability

`watch.armed`, `watch.polled` (reason, limit), `watch.overflow`, `watch.pump.exited`, `watch.stream.restart`,
`watch.reload.deferred`, `watch.reload.hunks`, `watch.reload.overlap` through `tracing`; the `:checkhealth` section (R9).

## Alternatives

Options A-C above. **kqueue on macOS** (revision 5's backend): 0.1-1.5 ms latency against FSEvents' 2-63 ms,
hidden by the 100 ms debounce, at the cost of an fd per file and per directory (EMFILE at 1,000 files under the
256 soft limit), R3's re-arm logic and blindness after a directory rename until the sweep; it moves to the BSD
slice. **kqueue for the focused buffer only, FSEvents for the rest:** the latency gain is hidden by the
debounce and R3's re-arm comes back. **`objc2-core-services` bindings** for FSEvents: +2 crates and ~65,000
generated lines for a dozen calls. **A dispatch queue instead of a run loop** for FSEvents: no own thread, but
the stream's callbacks then run on an OS thread outside the scheduler (Q3a). **Debounce at a loop deadline**
(each event wakes the loop, which sets a deadline): simpler, but one pass per wait during a burst; kept as the
fallback if the pump's debounce is hard to test. **Name filtering in the pump on Linux** (a read-only snapshot
of watched names per `wd`): fewer stats, but shared state between pump and loop and a set bounded by names,
not by subscriptions. R6's (a)-(c), (e) and (f), with the reasons each was rejected, are in R6. **A list of remote types deciding the 60 s period** (revision 6): an unlisted shared-storage type would get
60 s silently; R4 now decides the period by a list of known-local types, and the remote list is for status.

## Rejected approaches

- **`notify` now (B):** crate-owned threads (W3), two licenses outside `deny.toml` (W6), `WatchRoot` and its
  failure at the soft limit (W4). The candidate for directory watching, decided in its own RFC.
- **Polling only (A) as the end state:** seconds of latency, or wake-ups for nothing.
- **Trusting events without the sweep:** anti-patterns REMOTE 12, XPLAT 5.
- **kqueue as the macOS backend:** fds per file, re-arm logic and a blind spot, for latency the debounce hides.
- **Reloading under every pending state as nvim does:** breaks a block insert, a replay and a `:s///c` loop,
  and leaves Insert's stop points on stale offsets (R6).
- **Deferring every pending action to Normal mode** (R6 (a)): W12 and a refused save in the common
  "Insert, switch away, checkout, come back, type" case; never reloads under the Emacs profile.
- **Reloading just before the first modifying command** (R6 (c)): the first edit lands on text no frame showed.
- **An input-quiet gate** (R6 (e)) and **swallowing or confirming the first key after a reload** (R6 (f)).
- **Raising `RLIMIT_NOFILE` at start:** a process-wide change inherited by every child; moot without kqueue.

## Trade-offs

- Two backends to own: FSEvents through an own FFI (unsafe code, tested only on the non-required macOS runner
  and the maintainer's machine) and inotify; kqueue later for BSD.
- +1 owned thread while files are watched (and one OS thread on macOS), until RFC-0030 for Linux.
- If the directory-watching RFC adopts a crate, open files may move onto it and this backend go: the trait is
  the exit strategy, not a promise to keep two implementations.
- Divergences from nvim, recorded in D-084 and the parity table: no reload during a replay, a block insert, a
  confirm loop, an open undo block or a half-typed command; the cursor, Insert positions and viewport carried
  with their text; a reload by hunks, highlighted, with an overlap warning.
- A watched file's lost event can wait up to the 60 s safety sweep.
- No directory watching yet: a new file beside an open one, a file tree, LSP `didChangeWatchedFiles`.

## Re-evaluation conditions

- **A directory-watching consumer is scheduled** (LSP registration, CAP-FILE-TREE-UI, a search index, the
  remote agent's tree): write that RFC; measure `notify` again against an own tree watcher behind `watch_tree`
  (FSEvents is recursive by nature, so macOS may need no crate there either).
- **Remote watching (#668) is designed:** implement `FileRef::Remote` and the agent judge as § Fit 1 describes.
- **ruse owns its tty reader** (RFC-0030, unmerged): fold the inotify fd into the loop's `poll`, drop the Linux
  pump.
- **Apple removes run-loop scheduling of FSEvents streams:** switch to the dispatch queue (Q3a).
- **Windows or BSD support is scheduled:** their backends behind the same trait and budget model.
- **The budget bites:** `:checkhealth` shows `Polled(Budget)` in normal use.
- **The modelled race numbers are measured** (an opt-in histogram of inter-command intervals) and contradict R6
  (E), or the overlap warning fires often in practice.

## Open questions

All nine (Q1, Q2, Q3a-Q3c, Q4-Q7) were decided by the lead under the maintainer's delegation on 2026-12-11, as
recommended below, after the eighth independent review found revision 9 READY; the maintainer delegated the
acceptance itself too (D-084 decided (design)). Q2's 3-way merge into a modified buffer stays a later D-record.

1. **Linux is not measured.** Every backend figure here is macOS. Slice 3 measures each save pattern, overflow
   recovery, an exhausted `max_user_watches`, the single-file bind mount, and WSL2 and Docker Desktop before it
   ships; *recommendation:* in its PR and this RFC's appendix.
2. **Where and how a reload lands.** *Recommendation:* (E): (d)'s timing with no quiet gate, a reload by hunks,
   the viewport carried, the change highlighted with a message, an overlapping first edit warned (R6). Its open
   parts: the 3-way merge into a modified buffer (its own D-record later); whether a long-open block insert or
   confirm loop should cancel itself on a pending reload (*recommendation:* wait); the modelled timing constants.
3. **(replaced by 3a-3c, revision 6)**
   - **3a. FSEvents scheduling:** the deprecated run loop on ruse's own pump thread (one own thread plus one
     parked OS thread; the pump owns the stream's lifetime) or a dispatch queue (no own thread; callbacks on an
     OS thread outside the scheduler). *Recommendation:* the run loop now, the dispatch queue as the exit if
     Apple removes it.
   - **3b. Stream restarts:** batch subscription changes per loop pass, restart from the last event id, stat
     every subscription after a restart, leave unsubscribed paths in the stream until the next restart.
     *Recommendation:* as R5 states; revisit if restarts show up in `:checkhealth` under normal use.
   - **3c. The shared budget and priority rule:** one priority order and marginal-cost rule for every backend,
     caps FSEvents 4,096 paths, inotify 256 directories, Windows 256 directories, BSD kqueue
     `min(256, soft / 4)`. *Recommendation:* as R5 states; `RLIMIT_NOFILE` is moot until the BSD slice.
4. **The Emacs profile without auto-revert:** *recommendation:* arm its buffers **notify-only** (an event
   updates the disk state and `[disk changed]`, never reloads), with the 60 s sweep for any it cannot watch; the
   pump runs anyway for config; the visit, save and first-edit checks (#2225, a synchronous stat) stay the
   guard. Rejected: no buffer watch with the 4 s sweep (an idle Emacs session would wake every 4 s); no buffer
   watch and no sweep (the indicator would go stale).
5. **The constants** (100 ms quiet, 1 s max, 1 read per document per second, re-check 100 ms → 1.6 s, the 60 s
   and 4 s sweeps, the 1 MiB loop bound of the hunk search, 1 s warning window, 1.5 s highlight, the caps): fixed, no config key but the highlight's, as
   nvim hard-codes 100 ms and Emacs its 2.5 s lockout; `emacs.auto_revert_interval` and
   `emacs.auto_revert_avoid_polling` arrive with an auto-revert feature, per `config-model.md`'s depth-first rule.
6. **Docker Desktop and WSL2 mounts:** *recommendation:* watch and keep the 4 s sweep (R4), measured by hand in
   slice 3.
7. **BSD:** poll until a FreeBSD `cargo check` runs in CI (recommended), then the kqueue backend.

## D-record draft

See `spec/DECISIONS.md` D-084 (decided (design)). The acceptance moved this RFC to `accepted/` and corrected
RFC-0038's row 6 (R8).

## Changes since review

Revision 10 is the acceptance. It folds in the eighth review's non-blocking points (revision 9 READY): Fit 2 no
longer claims the Emacs profile shows E211 (it announces nothing; slice 1b keeps `[disk changed]` set while the
file is gone, with a test); R2's overflow rule sweeps by the target path, so a flag on the way from a watched
ancestor to the target sweeps it (with a test; the subscription's sweep bounds a miss); R1's `watch_file` takes
the `Mode`; R5 ranks notify-only subscriptions below every `Act` one, within the same caps; R7 fires
`FileChanged` for notify-only subscriptions, carrying the mode; Fit 1 sends the mode and the rank with each
remote subscription; Fit 2's rule reads "acts on or shows its event promptly".

Revision 9 answers the seventh review of revision 8 (NOT READY: an Emacs session with auto-revert off woke every
4 s, its buffers being polled): such buffers are armed notify-only (Fit 2, R1, R5, R7, Q4, tests), with 60 s for
any that cannot be watched; overflow flags under a broad ancestor sweep only the subscriptions under the flagged
path, at most once per 2 s; the remaining "no watch" wording is limited to buffer watches; a symlinked config
file is out of scope (#2231).

Revision 8 answers the sixth review of revision 7 (NOT READY: two contradictions from `WatchOwner::Config`):

- `files.watcher = off` keeps the config files' 4 s check everywhere it is described (R7 table, the fake-backend
  test, Side effects, Security).
- Config subscriptions watch the nearest existing ancestor directory and match the path below it (most config
  paths are absent; one is a directory; `canonicalize` fails on absent paths; `/etc` is a symlink on macOS); a
  directory appearing on the way re-arms; config watching is profile-independent, so the pump runs for config
  alone under Emacs with auto-revert off, and Q4 says "no buffer watch".
- The loop bound of the hunk search drops to 1 MiB on the reviewer's 2.1 MiB numbers (20 ms at 999 changes);
  slice 1b's bench must keep the worst case at 1 MiB within 8 ms. Slice 1b keeps the config on the 4 s sweep
  (no `WatchOwner` before slice 2). Stale Performance text and front matter fixed.

Revision 7 answers the fifth review of revision 6 (NOT READY: four blocking findings), rebased on `main`
`7404b4d4` with every reference refreshed (`document.rs` after #2229; `sched.rs` and the thread gate now on
`main`; RFC-0038 slices 2 and 3 not merged):

- **Config files** (#1152): `WatchOwner::Config` subscriptions for the layer files, `.ruse/` and the trust
  record, with their own sweep due time; `files.watcher` does not govern them (4 s under `poll`/`off`).
- **Linux periods:** the 60 s sweep only for filesystem types known to be local; everything else 4 s; the
  remote list is status only (revision 6 had the miss direction backwards).
- **The carry premise was false outside the focused window:** `reload_undoable` carries only the focused
  View's `tracked()`; slice 1a fixes it for every View, with tests for a window that is not focused and a
  hidden buffer.
- **The hunk search's cost, measured by the reviewer:** byte cut before the line split; on the loop only for a
  changed middle up to 2 MiB; the worker pool is not on `main`, so larger middles keep today's single edit.
- The overlap warning is limited to `UserInput`/`Macro` origins and to count and line motions, has the code
  `file.reload_overlap`, and defines the hidden-buffer case; `skipcol` and folds across a reload; the highlight
  layer and its `wait_hint` deadline; FSEvents keys by `std::fs::canonicalize`; restarts from the current event
  id; D-034 items (dependencies record, startup delta, `SAFETY` comments, the unprobed `EVFILT_FS` path); the
  Emacs `auto-revert-avoid-polling` default corrected; the prose and browsing race numbers; slice 1 split into
  1a (bug fix) and 1b (feature) with an honest rollback; E211's 60 s bound; the stale Status line.

Revision 6 answers the maintainer's reopening of Q2 and Q3 ("think it through deeply"; parity is the floor),
with three studies (`deep/q2`, `deep/q3`, `deep/q4`):

- **Q2 → (E):** (d)'s timing kept with no quiet gate (modelled race numbers); a reload by hunks through
  `persist/diff.rs`'s bounded Myers search (measured overlap: 30% → 2.7% of a file); the viewport carried; the
  change highlighted with a message; an overlapping first edit warned, never blocked; (e) and (f) rejected; the
  3-way merge left open; 18 tests; the uncertain items recorded.
- **Q3 → FSEvents on macOS** through an own std-only FFI: one stream of file paths, no fds per file, no re-arm;
  one `EVFILT_FS` registration for mount changes; kqueue and its fd budget move to a BSD slice; one priority
  policy; Q3 replaced by Q3a-Q3c.
- **The idle wake-up claim was false** (the 4 s sweep wakes an idle editor): a 60 s safety sweep for native
  local watches, 4 s for the rest, decoupled from `journal::IDLE`; the sweep's input-idle condition stated.
- **Q4** restated as a rule ("arm when something acts promptly"); **mounts**: Linux watches every non-pseudo
  filesystem and keeps the 4 s sweep on remote types, the single-file bind mount gets a file watch;
  **remote**: the agent holds the baseline, judges and pushes, polls on its own host, re-subscribes after a
  restart; **CI plan**; **Windows** handle-lock note.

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
- **Revision 6 studies** (the lead's scratch `deep/`; [measured] on macOS 27.2 unless marked): `deep/q3`: C
  probes (`probe.c` save patterns, latency and fds for kqueue and FSEvents at stream latency 0/0.01/0.05, with
  and without `FileEvents`/`NoDefer`/`WatchRoot`; `nstreams.c` the 4,096-path and 512-stream limits; `drop.c`
  overflow flags; `evfs.c` `EVFILT_FS`; `mnt.c` volumes; `scale.sh` 1-5,000 paths) and `rsffi`, a 93-line Rust
  std-only FFI that ran; outputs under `deep/q3/out`. `deep/q2`: `sim/race.py`, `race2.py` (modelled race and
  gate numbers) and `sim/hunks.py` (overlap over 1,320 file changes of ruse's history and `rustfmt` reflows),
  with the Emacs, Zed and Dhakal sources read. `deep/q4-report.md`: the sweep, Q4, mounts and remote findings.
- **Upstream sources** [cited]: nvim 0.12.7 at `96097f57` (`fileio.c` `check_timestamps`, `edit.c:430-437`,
  `autocmd.c:2724-2727`); nvim 0.13.0 `runtime/lua/nvim/autoread.lua`; Emacs 31.1 `lisp/autorevert.el`,
  `lisp/userlock.el`, `src/filelock.c`; the study's copies of Zed `fs_watcher.rs`, Kakoune `main.cc` and
  `client.cc`, Helix `file_event.rs`, rust-analyzer `config.rs`.
- **Limits:** `launchctl limit maxfiles` → `256 unlimited`; `ulimit -n` in the probes' shell → 1048576;
  `kern.maxfilesperproc` → 122880.
