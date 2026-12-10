---
doc: rfc
project: ruse
title: "RFC-0043: Watching open files: an own kqueue/inotify backend behind a FileWatcher trait, the polling sweep as its fallback"
summary: >
  ruse notices a file changed on disk only when it looks: after an Ex or shell command, on `:checktime`, on
  focus gain and on a 4 s idle timer. The maintainer decided (#1012, 2026-12-11) a hybrid after a trade-off
  study: open file buffers on local filesystems are watched by a small own backend (kqueue on the file and
  its parent directory on macOS, inotify on the parent directory on Linux) behind a subscription-shaped
  `FileWatcher` trait, on one scheduler lane, coalesced per document with a ~100 ms debounce; an event only
  asks for a check, `persist::disk`'s stat+hash stays the judge, and the existing sweep stays as the
  lost-event fallback. This RFC records that decision with its evidence and specifies the trait, the
  backends, re-arming after rename-over saves, mount detection, the fd/watch budget, overflow, the
  autoread rule (a reload waits for Normal mode), `files.watcher` and the slices. `notify` is deferred to a
  later directory-watching RFC.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../../design/persistence-and-recovery.md
  - ../../design/scheduler.md
  - ../../design/config-model.md
  - ../../architecture/design-requirements.md
  - ../../invariants/reference-invariants.md
  - ../../anti-patterns/anti-patterns.md
  - ../../operations/github-workflow.md
  - ../accepted/RFC-0017-better-than-vanilla-defaults.md
  - ../accepted/RFC-0023-per-transaction-journal.md
  - ../accepted/RFC-0038-central-scheduler.md
  - ../accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/dependencies.yaml
  - ../../../spec/capabilities.yaml
  - ../../../spec/config-schema.yaml
  - ../../../spec/design-requirements.yaml
---

# RFC-0043: Watching open files: an own kqueue/inotify backend behind a FileWatcher trait, the polling sweep as its fallback

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** proposed. Revision 1. The backend choice is **decided** by the maintainer (#1012, comment of
  2026-12-11: "double-check and go with the recommendation"); this RFC records it and specifies the design.
  What is still open is listed in [§ Open questions](#open-questions).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-11
- **Decision link:** [D-084](../../../spec/DECISIONS.md) (open, proposed here). Builds on D-079 (RFC-0038,
  the scheduler: a watcher lane is its slice 6) and D-081 (RFC-0040, lifecycle events); refines the watcher
  half of `persistence-and-recovery.md` §5 and D-064's §8 sweep; amends nothing in D-034 (no new crate).
- **Issues:** #1012. Touches #2219 (cheaper sweep, independent), #2217 (NFD filename tests, split from
  XPLAT-005), #968/#1870 (RFC-0038 slices 1-3).

<!-- Hard-to-reverse: this fixes whether a dependency enters for file watching (and so its threads, licenses
     and fd use), the shape every later watcher consumer (LSP didChangeWatchedFiles, a file tree, remote) is
     written against, and a user-visible rule about when an 'autoread' reload may happen. -->

Evidence tags: **[code]** read at `main` `c63bb864` (line numbers there) or, for the scheduler, on the local
branches named; **[measured]** run on this machine (Apple Silicon, macOS 27.2, darwin aarch64); **[study]**
measured by the #1012 trade-off study with probe sources whose code this RFC's author re-read but did not
re-run; **[cited]** read in a pinned or installed upstream source; **[inferred]** reasoned, not observed.

## Summary

Open file buffers on a local filesystem get an OS watch from an own backend: **kqueue** (`EVFILT_VNODE`) on
the file and on its parent directory on macOS, **inotify** on the parent directory, filtered by name, on
Linux. The backend sits behind a `FileWatcher` trait shaped as subscriptions (`watch_file(doc, path)` now,
`watch_tree(root, globs)` reserved for a later RFC). One pump thread reads the kernel queue, coalesces what
it reads per subscription over a ~100 ms quiet window, and hands the batch to the main loop through a
scheduler lane (RFC-0038). An event never decides anything: it asks for `persist::disk::check`, whose stat
and content hash stay the only judge, so lost, duplicated or spurious events cost at most a stat. The full
sweep that exists today (idle, focus, after Ex and shell commands, `:checktime`) stays as the lost-event
fallback. Network and FUSE mounts, Windows, and buffers past an fd/watch budget are polled by that sweep
only. An `'autoread'` reload of the buffer under the cursor waits until its window is back in Normal mode;
W11/W12/E211 may show at once. `files.watcher` gets its meaning: `native` (events + sweep, the default),
`poll` (sweep only, the rollback), `off` (explicit triggers only). No crate is added; `notify` stays the
candidate for directory/workspace watching, decided in its own RFC when one of those consumers is scheduled.

## Motivation / Problem

### 1. Premise check on `main` (`c63bb864`)

**How a change on disk is noticed today** [code]:

- `Session::check_disk(announce)` (`apps/tui/src/app/session/disk_watch.rs:58`) stats every file buffer's
  file through `persist::disk::check` and announces the first that newly differs: W11 (unmodified), W12
  (modified too), E211 (gone), the focused buffer first; with `'autoread'` (on by default) an unmodified
  buffer whose file changed is re-read at once as one undoable change (`autoread`, `:122`, through
  `Workspace::reload_undoable`, `crates/core/src/workspace/buffers.rs:187`).
- It runs after every Ex command, announcing only after an external one or `:checktime`
  (`ex_line.rs:297`); on `FocusGained` (`event_loop.rs:680`); and on an idle timer: 4000 ms after the last
  key and the last check (`idle_disk_check`, `disk_watch.rs:142`, `persist::journal::IDLE`,
  `persist/journal.rs:58`), whose deadline is folded into the loop's poll timeout (`disk_wake_ms`,
  `disk_watch.rs:211`; `frame.rs:641`).
- **There is no OS watcher.** `files.watcher` is loaded and type-checked but nothing reads it
  (`spec/config-schema.yaml:171-174`, `apps/tui/src/config/schema.rs:579`); `DEP-WATCH` names no crate
  (`spec/dependencies.yaml:23`); `CAP-WATCHER` is `implementation: wrapped` with no implementation
  (`spec/capabilities.yaml:28`); XPLAT-005 is `todo` (`spec/design-requirements.yaml:1326-1339`).
- **The judge** [code]: `persist::disk::Seen::check` (`persist/disk.rs:85`) compares a stat (len, mtime,
  inode, device) with the last one and, only when it moved, reads and hashes the file; mtime alone never
  counts. Every read of a buffer's file and every save records what ruse saw (`disk::saw`, `:121`; call
  sites in `dispatch/open.rs:151`, `dispatch/save.rs:58`, `file_cmds/{edit,save,write,target}.rs`,
  `emacs_files/revert.rs:57`, `disk_watch.rs:129`, `event_loop.rs:145`, `headless.rs:134`), so **ruse's own
  save never raises W11**: after a save the check finds the stat it recorded, or the bytes it wrote.
- **How ruse saves** [code]: by default a sibling temp file (`.<name>.ruse-tmp-<rand>`) is renamed over the
  target and the directory is fsynced (`persist/atomic.rs:3-8`); it writes in place instead for hard-linked
  files, unreproducible owners or xattrs, an unwritable directory, or `'backupcopy'` `yes` (`:10-15`, `:29-31`).
  A symlinked target is written through (`:33-34`). **So a normal save gives the path a new inode.**
- **The language server** [code]: ruse's `initialize` advertises `workspace.applyEdit` and no
  `workspace.didChangeWatchedFiles` (`lsp/protocol.rs:65-77`), so rust-analyzer watches the workspace itself
  (`FilesWatcher::Server` unless the client registers dynamically; `ra-config.rs:2392-2396` [cited]).
  Directory watching for LSP is therefore not needed by any shipped feature.
- **'autoread' mid-insert today** [code]: `FocusGained` calls `check_disk(true)` in any mode
  (`event_loop.rs:679-682`), and `check_disk` reloads a clean buffer inline, so a clean buffer in Insert
  mode (entered, nothing typed yet) is re-read under the cursor on focus gain. The idle timer can do the same
  after 4 s without a key in Insert mode.

### 2. What the kernel does on a ruse save [measured]

An own probe (`kq2`, [§ Appendix](#appendix-probes)): a kqueue `EVFILT_VNODE` watch (`O_EVTONLY`,
`EV_CLEAR`, `NOTE_WRITE|DELETE|RENAME|ATTRIB|EXTEND`) on `f.txt` and on its directory, then a ruse-style
save (write `.f.txt.ruse-tmp-1`, rename it over `f.txt`):

| Step | Events |
| --- | --- |
| rename-over save | `dir:WRITE file:DELETE` |
| a later in-place write to `f.txt`, watch not re-armed | *(none)* |
| re-open and re-register `f.txt`, then write | `file:WRITE\|ATTRIB\|EXTEND` |
| a sibling file created in the directory | `dir:WRITE` |
| that sibling rewritten in place | *(none)* |

A per-inode watch goes silent after the first rename-over: it must be re-armed on the new inode, and the
directory watch is what says when. A directory watch fires on entry changes only, so in-place writes of
neighbours are not noise. The study's probe (`kq-probe`, [study]) adds the other save patterns (truncate,
append, touch, chmod, delete+recreate, rename-away, a write through a second hard link, a symlink) with the
same conclusion. Linux inotify on the parent directory reports the name with each event (`IN_MOVED_TO` for a
rename-over), so it needs no re-arm [cited, inotify(7)]; it does not see a write through a hard link that
lives in another directory, which kqueue's per-vnode watch does [inferred].

### 3. What other editors do [cited]

- **nvim 0.12.7** (the oracle pin) has no watcher and no idle timer: `check_timestamps`
  (`src/nvim/fileio.c`) runs on focus gain (`autocmd.c:2719-2727`, at most once per 2 s), after shell
  commands, and when the input loop finds `need_check_timestamps` set, **including in Insert mode**
  (`edit.c:430-437`). An `'autoread'` reload can happen mid-insert.
- **nvim 0.13.0** (installed here) watches the files of `'autoread'` buffers with `vim._watch` and a
  100 ms debounce, then runs `:checktime` for the buffer (`runtime/lua/nvim/autoread.lua:10`, `:130-150`), in
  any mode; it re-creates the watch after a rename.
- **Emacs 31.1** `auto-revert-mode` uses file notifications *and* polls every `auto-revert-interval` (5 s)
  unless `auto-revert-avoid-polling` is set, which its docstring says breaks files on network filesystems
  (`lisp/autorevert.el:147`, `:286`, `:301-327`).
- **Zed** polls paths on 9P (WSL drvfs), NFS, CIFS/SMB and FUSE, detected by `statfs` `f_type` on Linux
  (`fs_watcher.rs:286-380`).
- **Kakoune** stats the buffer's file every `fs_check_timeout` (500 ms) and compares size and a murmur3 hash
  before offering a reload (`main.cc:511`, `client.cc:398-420`); the study reports the timer runs in Normal
  mode only (its caller is not in the copied sources; not re-read here).
- **Helix** has no external-change detection; its `file_event.rs` forwards the file events the editor raises
  itself (its own writes) to language servers as `didChangeWatchedFiles`.

### 4. The trade-off study's measurements [study, macOS aarch64]

| Fact | Value | Source |
| --- | --- | --- |
| `notify` 9.0.0 new crates (macOS: FSEvents backend) | +5 (`notify`, `notify-types`, `xxhash-rust`, `objc2-core-foundation`, `objc2-core-services`); +8 with `notify-debouncer-full` (`file-id`, `rustc-hash`) | its `Cargo.toml` and lockfile [code, re-checked against ruse's `Cargo.lock`] |
| Their licenses outside `deny.toml`'s allow list | `CC0-1.0` (`notify`), `BSL-1.0` (`xxhash-rust`), `ISC` (`inotify-sys` on Linux) | `deny.toml:11-19` [code] |
| Threads with one `notify` watcher on macOS | 1 → 4-6, owned by the crate | `notify-probe` [study] |
| 200 single-file watches added one by one | 3.77 s; the 197th failed at the soft fd limit 256 | `notify-probe` [study] |
| macOS default soft fd limit for launchd-started processes | 256 (`launchctl limit maxfiles` → `256 unlimited`) | [measured] |
| A check sweep (canonicalize + stat) per file | 11.2-12.7 µs; a stat alone ~2.2 µs | `sweep.rs` [study]; #2219 |
| inotify | events dropped on `IN_Q_OVERFLOW` (default `max_queued_events` 16384); no events for changes made by another host on NFS/SMB | inotify(7) [cited] |
| WSL2 `/mnt/c`, Docker Desktop bind mounts on Apple Silicon | drop events | [study] |

## Decision criteria (fixed before the options)

| # | Criterion | Why |
| --- | --- | --- |
| W1 | A lost, duplicated or spurious event can never cause a wrong reload, a wrong message, or a missed change for longer than the sweep period | `persistence-and-recovery.md` §5; anti-patterns REMOTE 12 ("trusting file-watcher events with no full-rescan fallback"), ASYNC 12 ("no debounce on watcher event storms") and XPLAT 5 ("assuming the file watcher reports every change accurately") |
| W2 | ruse's own saves (rename-over and in place) neither raise W11 nor silence the watch | `atomic.rs`; §2 |
| W3 | Every thread is a registered scheduler lane; no dependency owns threads the scheduler cannot see | INV-SCHED-1, D-079, `spec/dependencies.yaml` header ("a dep that spawns its own thread pool must be flagged") |
| W4 | Bounded fd and watch use, with a defined fallback past the bound | macOS soft limit 256; inotify `max_user_watches`; INV-FAIL-BOUNDED |
| W5 | Correct on filesystems that deliver no events (network, FUSE, 9P) | §3, §4 |
| W6 | Dependency cost under D-034 (crates, licenses, threads) | D-034, `deny.toml` |
| W7 | A watch event does not disturb typing: no reload under an active insert | maintainer decision; §1 |
| W8 | A rollback that needs no rebuild | `files.watcher` |
| W9 | The trait serves later consumers (directory watching for LSP, a file tree, remote) without changing its users | CAP-FILE-TREE-UI `requires: CAP-WATCHER`; RFC-0006 |

## Options

### A. Better polling only

Keep the sweep, make it cheaper (#2219: no canonicalize per check) and shorter (e.g. 1 s while idle).

- W1, W2, W5, W6, W8 hold; W3 trivially (no thread). W4 holds.
- Latency stays the sweep period; a shorter period wakes an idle editor for nothing (RFC-0038 K2: with
  nothing arriving the loop does not wake). At 1,000 buffers a sweep is ~12 ms [study] before #2219.
- Kept: it is the fallback in every other option, and #2219 lands independently.

### B. `notify` 9.0.0 (wrapped)

- W6 fails today: +5-8 crates and three licenses `deny.toml` does not allow.
- W3 fails: on macOS the FSEvents backend runs 4-6 crate-owned threads [study] that cannot be registered as
  lanes; RFC-0038's idle-thread test pins 2 threads for an idle session
  (`an_idle_session_has_two_threads_and_a_large_open_starts_the_worker`, the `pty_sched` integration test on
  branch `feat/968-worker-pool`).
- W4: the 197th single-file watch failed at the soft limit 256 [study]; the failure is the crate's, not a
  budget ruse sets.
- W5: `notify` does not detect network mounts; Zed does that itself in front of it (§3).
- W9: it is the natural backend for recursive directory watching, where FSEvents' per-tree streams pay off.

### C. Own kqueue/inotify backend for open files only

- W1 by construction (events only arm a check; the sweep stays). W2 by the parent-directory watch and a
  re-arm (§2). W3: one pump thread, registered. W4: an own budget. W5: own mount detection. W6: no crate
  (`libc`, already in the tree). W8: `files.watcher`.
- Cost: ~2 platform backends to own and test; Windows not covered (polled).
- W9 only partly: `watch_tree` is not built.

### D. Hybrid: C for open files now, B considered for directory watching later (decided)

C's design behind a trait whose shape (`watch_file`, `watch_tree`) lets a later RFC put `notify`, or an own
FSEvents/inotify tree watcher, behind `watch_tree` without touching the users of `watch_file`. The sweep
(A) is the fallback for everything C does not cover.

### Summary

| | W1 | W2 | W3 | W4 | W5 | W6 | W7 | W8 | W9 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| A. polling only | yes | yes | yes (no thread) | yes | yes | 0 | rule needed | yes | no |
| B. `notify` 9 | yes with the sweep | re-arm inside the crate | **no** (4-6 unregistered threads) | **no** (crate fails at 256) | needs own detection | **+5-8 crates, 3 licenses** | rule needed | yes | yes |
| C. own, open files | yes | yes (dir watch + re-arm) | yes (+1 registered thread) | yes (own budget) | yes (own detection) | 0 | rule needed | yes | partly |
| D. hybrid (C now, B later for trees) | yes | yes | yes | yes | yes | 0 now | rule needed | yes | yes, later |

W7 is a rule about the reload, independent of the backend ([§ R6](#r6-w11w12e211-and-autoread)).

## Recommendation (decided)

**D**, as the maintainer decided on 2026-12-11. It is the only option that meets W3 and W6 today, it keeps
the sweep that W1 needs anyway, and it defers the one case `notify` is good at (recursive trees) to the RFC
that schedules a consumer for it.

## Guide-level explanation

- Another program changes a file you have open: within about a tenth of a second after it stops writing,
  ruse looks. An unmodified buffer is re-read (`'autoread'`, on by default); a modified one gets W12; a
  deleted file gets E211. Before, this waited for an Ex command, focus, `:checktime` or 4 s of idleness.
- If you are typing in that buffer (Insert, Replace, Visual or Select mode, an operator or a command line
  pending), the re-read waits until you are back in Normal mode. A message may appear at once.
- Saving from ruse never produces a message, as today.
- Files on NFS/SMB/sshfs/9P/FUSE mounts, on Windows, or beyond the watch budget are checked as today (idle,
  focus, after commands). `:checkhealth` says, per file, whether it is watched or polled and why.
- `files.watcher = "poll"` turns the OS watch off and keeps today's behavior; `"off"` also stops the idle
  sweep, so files are looked at only after Ex/shell commands, on focus gain, `:checktime` and before a save.

## Reference-level explanation

### R1. The trait

```rust
// A new `watch` module in apps/tui — frontend-only; the core stays IO-free (D-039).
pub(crate) trait FileWatcher {
    /// Watch the file `path` for buffer `doc` (replacing any watch `doc` had). Never fails: a path the
    /// backend cannot watch is returned as polled, with the reason.
    fn watch_file(&mut self, doc: DocumentId, path: &Path) -> Watch;
    /// Drop `doc`'s watch (buffer wiped, path changed, or a name change through `:file`/`:saveas`).
    fn unwatch(&mut self, doc: DocumentId);
    /// Re-register `doc` on the file now at its path (after an own save, or a re-created file).
    fn rearm(&mut self, doc: DocumentId);
    /// Called by the lane's consumer on the loop: what the pump delivered since the last call.
    fn drain(&mut self, out: &mut Vec<Notice>);
    // Reserved for the directory-watching RFC; not built here:
    // fn watch_tree(&mut self, root: &Path, globs: &Globs) -> Result<TreeWatch, Unsupported>;
}

pub(crate) enum Watch { Native, Polled(PollReason) }
pub(crate) enum PollReason { Setting /* poll|off */, Platform, Mount(FsKind), Budget, Error(io::ErrorKind) }
pub(crate) enum Notice {
    /// Something happened to `doc`'s file or its directory entry: run the check for it.
    Check(DocumentId),
    /// Events may have been lost (queue overflow, a backend error): run the full sweep.
    Sweep(SweepCause),
}
```

The session holds one `Box<dyn FileWatcher>`: `Native` (the OS backend of the build target) or `Fake` (tests).
`Poll` is not a backend: under `poll`/`off`, or on a target without a backend, `watch_file` returns
`Polled(Setting|Platform)` and nothing runs. Subscriptions are made where `disk::saw` is first called for a
buffer (open, `:e`, `:e!`, `:saveas`, `:file`), re-armed after every own save, and dropped on
`Lifecycle::BufferWiped` (RFC-0040's drain, `app/session/lifecycle.rs:17`) and on a path change.

**Tokens, not fds.** Each subscription gets a `u64` token that is never reused (as RFC-0040's ids). The pump
reports tokens (kqueue `udata`; inotify `(wd, name)` mapped on the loop); the loop owns the token → document
table, so the pump shares nothing with the loop but the kernel fd and its lane. A token for a subscription
that was dropped is ignored, so an fd number reused after `close` can never point an event at the wrong
buffer.

### R2. Backends

**macOS (kqueue).** Per watched file: an `O_EVTONLY | O_CLOEXEC` fd on the file (resolved through symlinks,
as the save writes through them) with `EVFILT_VNODE`, `EV_CLEAR`, `NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB |
NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`. Per distinct parent directory: one more fd, shared by every
watched file in it (reference-counted), with `NOTE_WRITE` (entry added, removed or renamed). `O_EVTONLY`
does not keep a volume busy for unmount. Registration (`kevent` with a changelist) is made by the loop on
the pump's kqueue; the kernel allows that while the pump waits in `kevent` on the same queue. The pump is
stopped by an `EVFILT_USER` event the loop triggers. BSD targets compile the same backend with `O_RDONLY`
instead of `O_EVTONLY` (macOS-only), but ruse has no BSD CI; until it does, they are polled (Q5).

**Linux (inotify).** One `inotify_init1(IN_NONBLOCK | IN_CLOEXEC)` instance per session. Per distinct parent
directory: one watch (`inotify_add_watch` returns the same `wd` for a directory already watched, so it is
reference-counted per directory) with `IN_MODIFY | IN_CLOSE_WRITE | IN_ATTRIB | IN_CREATE | IN_DELETE |
IN_MOVED_FROM | IN_MOVED_TO | IN_DELETE_SELF | IN_MOVE_SELF | IN_ONLYDIR`. Events carry the entry name; the loop
maps `(wd, name)` to the subscriptions for that name and drops the rest. The pump waits in `poll(2)` on the
inotify fd and an `eventfd` the loop signals to stop it.

**Windows and other targets:** no backend; every file is `Polled(Platform)`.

### R3. Re-arm on save, rename and delete

- **kqueue:** a `NOTE_DELETE`/`NOTE_RENAME`/`NOTE_REVOKE` on a file, or a `NOTE_WRITE` on its directory,
  makes the loop stat each subscription of that directory against the `(dev, ino)` it armed; a different
  inode is re-armed (close the old fd, open the path again) and gets a `Check`; a missing file keeps its
  directory watch only (so its re-creation is seen) and gets a `Check` (E211 is the judge's call). After an
  own save the session calls `rearm(doc)` itself, so a rename-over by ruse does not depend on the
  directory event arriving first.
- **inotify:** nothing to re-arm per file. `IN_DELETE_SELF`/`IN_MOVE_SELF` on the directory itself, or
  `IN_IGNORED`, means the directory went: its subscriptions are re-added on their path's new parent if it
  exists, else they become `Polled(Error)` until the next sweep re-arms them.
- **Both:** `:file`, `:saveas` and a buffer rename call `watch_file` with the new path. A symlink that is
  re-pointed (the link changes, not the target) is not seen by a watch on the target; the sweep finds it.

### R4. Mount detection

Before arming, `statfs(2)` on the resolved file's directory:

- **macOS:** `f_flags & MNT_LOCAL` is false → `Polled(Mount)`. Also polled when `f_fstypename` names a FUSE
  filesystem (`macfuse`, `osxfuse`, `fuse*`), which may claim to be local [inferred]. Measured: `apfs` and
  `devfs` report `MNT_LOCAL` [measured].
- **Linux:** `f_type` in { `NFS_SUPER_MAGIC` 0x6969, `SMB_SUPER_MAGIC` 0x517B, `CIFS` 0xFF534D42, `SMB2`
  0xFE534D42, `FUSE_SUPER_MAGIC` 0x65735546 (sshfs, Docker Desktop's file sharing), `V9FS` 0x01021997 (WSL2
  `/mnt/c`), `CEPH` 0x00C36400, `AFS` 0x5346414F, `CODA` 0x73757245 } → `Polled(Mount)`. The values are
  `linux/magic.h`'s; the first five match Zed's list (`fs_watcher.rs` [cited]) and `libc` 0.2.191 for the ones
  it defines.
- A `statfs` error → `Polled(Error)`. Detection is per directory and cached with its watch.

### R5. Budget, overflow and the lane

**Budget.** kqueue costs one fd per file plus one per directory; ruse also holds fds for terminals, language
servers and journals. The backend takes at most `min(256, RLIMIT_NOFILE soft / 4)` fds (64 at macOS's
default 256), read at start. inotify costs one watch per directory against the per-user `max_user_watches`
and one instance against `max_user_instances` (128 per user); `ENOSPC`/`EMFILE` from the kernel is the
budget. Past it, a new subscription is `Polled(Budget)`. Priority: a buffer shown in a window is armed
before one that is not (nvim checks only buffers in a window, `fileio.c` `check_timestamps`); when the focus
moves to a polled buffer, the least recently shown armed buffer that is not shown is demoted to make room.
A freed slot promotes the most recently shown polled buffer. Polled buffers keep today's sweep.

**Overflow.** inotify `IN_Q_OVERFLOW`, a `kevent`/`read` error, or the pump dying → `Notice::Sweep`: the
loop runs today's `check_disk(true)` over every file buffer and, on kqueue, compares every armed inode with
its path's and re-arms those that differ. Nothing is
inferred from which events did arrive.

**The pump and the lane (RFC-0038 slice 6).** One thread, `ruse-watch`, spawned through
`Scheduler::register_lane` with `LaneKey::Watch`, owner `None` (session-owned, as the LSP lanes of slice 2,
whose `LaneKey::owner` returns `Option<DocumentId>`), started by the first native subscription and stopped
with the last. It reads the kernel queue into a set of tokens (coalescing per subscription) and delivers the
set when no new event arrived for 100 ms, or 1 s after the set's first event if events keep arriving, then
calls `Pump::wake`. The lane holds at most one undelivered set: if the loop has not taken the previous one,
the pump merges into it (`CoalesceLatest`, the union of tokens; the overflow flag sticks). The set's size is
bounded by the subscription count, so the lane is bounded and the pump never blocks or drops. Debouncing in
the pump, not at a loop deadline, means a burst of N events wakes the loop once, not up to N times: with the
interim SIGWINCH waker each wake costs crossterm a `/dev/tty` open and an ioctl (RFC-0038 § The interim
waker). The loop maps tokens to documents (a directory event expands to its subscriptions) and runs the
check for each.

**"Still moving".** The check for a document records the stat before and after `persist::disk::check` reads
the file. If they differ, a writer was still writing (an in-place writer truncates, then writes): the result
is discarded (no reload, no message) and the document is checked again at a loop deadline 100 ms later,
doubling to 1.6 s, after which the idle sweep owns it. The deadline joins `poll_ms` / RFC-0038's
`wait_hint` as `disk_wake_ms` does.

### R6. W11/W12/E211 and autoread

- A `Check` runs the same per-document logic as the sweep, with `announce = true`: W11/W12/E211 show at
  once, in any mode, as nvim shows them (Emacs profile: no messages, as today).
- **A reload waits for Normal mode.** If the document to re-read is the focused window's buffer and that
  window is not in Normal mode with no pending operator, count or command line (Insert, Replace, Visual,
  Select, Operator-pending, Cmdline), the reload is recorded as pending, the `[disk changed]` flag stays,
  no W11 is shown for it (with `'autoread'` a change is silent, as today), and the reload runs on the first pass that finds the window back in Normal mode, after a fresh check.
  If the buffer became modified meanwhile (the user typed), `'autoread'` no longer applies and W12 shows
  then. Other buffers reload at once (Q3). The Emacs profile is modeless (its view starts in `Mode::Normal` and its keys do
  not leave it, `normal_keys.rs:377`), so it reloads at once, as `auto-revert-mode` does; whether an open
  minibuffer defers it is slice 1's to pin [inferred].
- This rule applies to **every** trigger, not only to watch events: focus gain and the idle timer stop
  reloading mid-insert too (§1). It is a **recorded divergence from nvim** 0.12.7 and 0.13.0, which both
  reload in Insert mode (§3), justified under RFC-0017: a reload under an active insert moves text under the
  insert's start and its repeat, and a watcher makes it likely instead of rare. A test pins it.
- Own saves: `saw()` runs right after the write in the same loop turn, before the lane is drained, so the
  check that the save's own events cause finds the recorded stat and stays silent (W2).

### R7. `files.watcher`

| Value | OS watch | Idle sweep (4 s) | After Ex/shell, `:checktime`, focus gain, before save |
| --- | --- | --- | --- |
| `native` (default) | yes, where R2-R5 allow | yes (the fallback) | yes |
| `poll` | no | yes | yes (today's triggers: the rollback) |
| `off` | no | **no** | yes |

`scope: workspace` as today; a change takes effect for subscriptions made after it, and `:set`-style
runtime changes are not offered (the key has no Vim option). `RUSE_SCHED=tick` (RFC-0038's kill-switch)
does not change it; the watcher lane uses whatever wake-up the scheduler runs.

### R8. Spec changes (made by the slices that ship them, AGENTS.md)

- `spec/dependencies.yaml` **DEP-WATCH**: `usage: own` now; purpose "open-file watcher: own kqueue (macOS)
  and inotify (Linux) backends behind `FileWatcher` (D-084)"; `alternatives: [notify 9 (wrapped; the
  candidate for directory watching, its own RFC), polling sweep (own)]`; `exit_strategy: FileWatcher trait
  swap`. It becomes `wrapped` if and when the directory-watching RFC adopts a crate.
- `spec/capabilities.yaml` **CAP-WATCHER**: `implementation: own`, `prd: [F-008]` (external-change detection
  is part of C-PERSIST, `persistence-and-recovery.md` §5).
- `spec/config-schema.yaml` **files.watcher**: the description gets R7's table; the "not yet runtime-wired"
  note goes for this key (`files.exclude` keeps it).
- `spec/design-requirements.yaml` **XPLAT-005**: the "watcher event loss/duplication is handled" acceptance
  gets the slice tests as evidence; the status becomes `partial` (the NFD half is #2217) and the note says
  so.
- `docs/design/persistence-and-recovery.md` §5's "As built" note, `docs/design/scheduler.md` (the
  `Watch` lane), and RFC-0038's slice table row 6: "needs 1" becomes **"needs 1, 2"** (the lane needs
  slice 1's lanes and waker and slice 2's session-owned lane key and `CoalesceLatest`).
- `docs/operations/github-workflow.md` §6 and AGENTS.md: `apps/tui/src/watch/**` joins the
  platform-sensitive paths.

### R9. `:checkhealth`

A "files" section: the setting; the backend; per file buffer `watched` or `polled (<reason>)`; fds or
watches in use against the budget; sweeps caused by overflow since start.

## Slices

| Slice | Issue | Milestone | Content | Ships alone? |
| --- | --- | --- | --- | --- |
| 0 | #1012 | v0.2.19 | this RFC, D-084 | — |
| 1 | #1012 | v0.2.19 | `watch` module: trait, `Notice`, the fake backend; subscriptions on open/rename/save/wipe; per-document checks; the still-moving re-check; **the reload-waits-for-Normal rule for every trigger**; `files.watcher` wired (`poll` = today, `off` drops the idle sweep; `native` = `poll` until slice 2); `:checkhealth` files section; config-schema, XPLAT-005 note | yes: no OS code |
| 2 | #1012 | v0.2.19 | kqueue backend (macOS): pump on a `Watch` lane, parent-dir watch, re-arm, `MNT_LOCAL`, fd budget; DEP-WATCH and CAP-WATCHER updated; platform-sensitive path added | needs 1 and RFC-0038 slices 1-2 |
| 3 | #1012 | v0.2.19 | inotify backend (Linux): directory watch by name, `IN_Q_OVERFLOW` → sweep, `ENOSPC` → poll, `f_type` detection; XPLAT-005 evidence | needs 2's lane code |

If the milestone is tight, slice 3 may slip to the next release without harm: Linux keeps today's sweep.

### Tests

- **Unit, with the fake backend** (every platform, required CI): an event for a clean buffer re-reads it;
  for a modified one shows W12; a deletion shows E211; a duplicate event costs nothing; a lost event is
  found by the sweep; an own save (rename-over and in place) shows nothing; a token for a wiped buffer is
  ignored; `Sweep` checks every buffer; the still-moving re-check discards a torn read and retries; the
  budget polls the excess and promotes on focus; `files.watcher` `poll`/`off` arm nothing and `off` drops the
  idle deadline.
- **The autoread rule** (every platform): a clean focused buffer in Insert mode whose file changed is not
  re-read until `<Esc>`; typing in between turns it into W12; a non-focused buffer is re-read at once; the
  same holds for a `FocusGained` event and for the idle trigger.
- **Platform tests** (real kernel, a temp dir): rename-over, in place, truncate, append, delete, re-create,
  rename-away, a write through a hard link (kqueue only), the parent directory removed; event-to-check under
  250 ms after the last write; the pump thread starts with the first watch and stops with the last (thread
  count back to baseline); fds back to baseline after many open/close cycles; a forced budget of 2 polls the
  third file. Linux runs them in the required `rust` job (ubuntu). **kqueue runs only on macOS**: `rust-macos`
  is not a required check, so slice 2 adds `apps/tui/src/watch/**` and its test file to the
  platform-sensitive list (`github-workflow.md` §6), which makes the lead wait for `rust-macos` on any PR that
  touches them, and the maintainer's pre-push `verify --full` runs them on macOS for every PR.
- **Thread baseline:** with a file open and `files.watcher = native`, an idle session has **3** threads (main
  loop, signal watchdog, `ruse-watch`). RFC-0038's `an_idle_session_has_two_threads_and_a_large_open_starts_the_worker`
  asserts 2 with `a.txt` open; slice 2 runs that test with `files.watcher = poll` and adds the 3-thread case.
- **Latency/perf:** `spec/perf-baseline.yaml` gets the check cost per event batch at 1, 100 and 1,000 watched
  buffers, and an idle-pass count with 100 watched buffers (no passes without events).

## Side effects and mitigations

- **One more thread** while any file is watched (W3: registered, but the idle baseline moves from 2 to 3).
  Mitigation: started lazily, stopped with the last watch; folded into the loop's own `poll` once ruse owns
  its tty reader (D-071, RFC-0030, unmerged), which removes it.
- **Wake-ups from a busy directory** (a build writing next to an open file): at most one wake per 100 ms
  quiet window, at most one per second under a continuous storm; each costs a stat per subscription in that
  directory.
- **fds:** up to 64 at macOS's default limit. Past the budget, files are polled, as today.
- **A reload under the cursor waits** where nvim would reload at once; the `[disk changed]` flag shows until
  it happens.
- **`files.watcher = off` now also stops the idle sweep**, a meaning the key's description promised but nothing
  implemented.

## Rollback

`files.watcher = "poll"` restores today's detection (the same triggers, no OS watch), per user or per
workspace, without a rebuild; the reload-waits-for-Normal rule of slice 1 stays, as it applies to every trigger.
A full revert is a revert of slices 2-3 (slice 1's mode rule stands on its own). No file format, protocol or
persistent state changes.

## Reference Invariants

- **INV-SCHED-1** — the watcher pump is a registered lane; no unregistered thread is added.
- **INV-FAIL-BOUNDED** — a lost event costs at most one sweep period; an overflow costs one sweep; a full
  fd/watch budget falls back to polling.
- **INV-ASYNC-ORDER** — notices are applied on the loop, in the order delivered; a stale token is dropped.
- **INV-NO-GLOBAL-STATE** — the token table is the session's; the pump shares only its kernel fd and lane.
- **INV-TXN** — a reload re-enters as one undoable transaction (`reload_undoable`), as today.
- **INV-STATUS** — W11/W12/E211 keep their wording and codes (RFC-0041).

## Failure modes & Recovery

- **Events lost** (overflow, network FS, a kernel quirk): the sweep finds the change within 4 s of idleness,
  or at the next focus gain, Ex/shell command or `:checktime`.
- **Spurious or duplicate events:** one stat each; the judge says `Same`.
- **The pump dies:** its lane disconnects; the loop logs it once, sends itself `Sweep`, and every
  subscription becomes `Polled(Error)` until the next `watch_file`.
- **A torn read:** discarded by the still-moving re-check (R5).
- **Pre-existing, not introduced:** `Seen::of` (`disk.rs:68`) pairs the hash of the bytes ruse wrote with a
  stat taken *after* the write returns; another writer between the two would be recorded as ruse's own and
  missed until the file's stat moves again. The window is microseconds; noted for a follow-up, not fixed
  here.

## Security impact

None new beyond reading file metadata ruse already stats. A workspace config can set `files.watcher = off`
for its files (scope `workspace`, not `security_locked`), which removes the OS watch and the idle sweep; the before-save
conflict check (`disk::conflicts`) is unaffected, so a save can still never silently overwrite an external
change.

## Performance impact

An idle editor with watched files does not wake (no event, no pass). A change costs one batch, one stat per
affected subscription and, when the stat moved, one read and hash of that file. The sweep's cost is
unchanged and is being cut by #2219.

## Compatibility & Migration

No format or protocol change. `files.watcher` keeps its values and default; `off` gains its documented
meaning. The reload-waits-for-Normal rule changes a timing users of the focus/idle triggers may have seen.

## Observability

`watch.armed`, `watch.polled` (with the reason), `watch.overflow`, `watch.pump.exited` through `tracing`;
the `:checkhealth` files section (R9).

## Alternatives

Options A-C above. Also: **debounce at a loop deadline** instead of in the pump (each event wakes the loop,
which sets a 100 ms deadline): simpler, but a burst of N events can cost up to N wakes (bounded by one per
pass) and, with the SIGWINCH waker, N `/dev/tty` opens. Kept as the fallback if pump-side coalescing proves
hard to test. **Watching only the parent directory on macOS too** (no per-file fd): halves fds, but a kqueue
directory watch does not report in-place writes (§2), the most common external edit.

## Rejected approaches

- **`notify` now (B):** crate-owned threads the scheduler cannot register (W3), three licenses outside
  `deny.toml` (W6), and its own failure at the macOS soft limit (W4). It stays the candidate for
  directory/workspace watching, decided in its own RFC.
- **Polling only (A) as the end state:** latency stays seconds, or an idle editor wakes for nothing.
- **Trusting events without the sweep:** anti-patterns REMOTE 12 and XPLAT 5; inotify overflow, network FS and
  WSL2/Docker mounts lose events (§4).
- **Reloading mid-insert as nvim does:** a reload moves text under the insert's start, and a watcher turns a
  rare case into a common one.

## Trade-offs

- Two backends to own, one tested only on the non-required macOS runner and the maintainer's machine.
- +1 thread while files are watched, until D-071.
- A divergence from nvim's reload timing (recorded in D-084).
- No directory watching: a file created next to an open one, or a file tree, is not covered.

## Re-evaluation conditions

- **A directory-watching consumer is scheduled** (LSP `didChangeWatchedFiles` registration, CAP-FILE-TREE-UI,
  a remote session's watcher): write the directory-watching RFC; measure `notify` again (threads, licenses,
  limits) against an own FSEvents/inotify tree watcher behind `watch_tree`.
- **D-071 is accepted** (ruse owns its tty reader): fold the kqueue/inotify fd into the loop's `poll`, drop the
  pump thread.
- **Windows support** is scheduled: a `ReadDirectoryChangesW` backend, or `notify`'s, behind the same trait.
- **The budget bites:** `:checkhealth` reports `Polled(Budget)` in normal use, or users report a soft limit
  below 256.

## Open questions

1. **Linux inotify is not measured.** Every figure here is macOS. Slice 3 must measure event delivery for
   each save pattern, `IN_Q_OVERFLOW` recovery, and the WSL2 and Docker cases before it ships;
   *recommendation:* slice 3 records them in its PR and in this RFC's appendix.
2. **The fd soft limit in real terminals.** launchd's default is 256 (§4), but a shell started by a terminal
   may raise it (the shell these probes ran in reports 1,048,576). Should ruse raise its own soft limit at start (and
   restore it for children, `child_env`), or keep the fixed budget? *Recommendation:* keep the budget of
   R5; revisit if `Polled(Budget)` shows up in practice.
3. **Which buffers wait for Normal mode.** R6 defers only the focused window's buffer; the alternative defers
   every reload while the focused window is not in Normal mode (simpler; but a `:terminal` in Terminal mode
   would hold every other buffer's reload). *Recommendation:* the focused buffer only.
4. **`reload_undoable` mid-insert.** Is a reload under an active insert merely surprising, or does it break
   state (the insert's start mark, `.` repeat, the undo group the insert is building)? If it breaks state,
   R6 is a bug fix for today's focus/idle triggers and slice 1 should ship first and alone;
   *recommendation:* slice 1 writes the test against today's code first and reports what it finds.
5. **BSD.** Compile the kqueue backend for FreeBSD/OpenBSD/NetBSD (with `O_RDONLY`), or poll them until a
   CI runner exists? *Recommendation:* poll.
6. **The debounce constants** (100 ms quiet, 1 s max, re-check 100 ms → 1.6 s): nvim 0.13 uses 100 ms;
   *recommendation:* fixed constants, no config key, revisited with slice 2's measurements.

## D-record draft

See `spec/DECISIONS.md` D-084 (open; this PR adds it as proposed). The acceptance PR marks it decided, moves
this RFC to `accepted/`, and applies R8's spec changes that are not slice work (RFC-0038's row 6).

## Appendix: probes

- **`kq2`** (this RFC's author, [measured]): a Rust program with `libc` 0.2.191 only, debug build, run on
  APFS in a temp directory. It opens `f.txt` and its directory with `O_EVTONLY | O_CLOEXEC`, registers
  both (`EVFILT_VNODE`, `EV_ADD | EV_CLEAR`, `NOTE_WRITE | NOTE_DELETE | NOTE_RENAME | NOTE_ATTRIB |
  NOTE_EXTEND`), and after each step drains with a 150 ms `kevent` timeout. Steps and output are §2's table.
  `statfs` on `/`, the temp directory and `/dev` reported `apfs`, `apfs`, `devfs`, all `MNT_LOCAL`.
- **The study's probes** ([study], sources re-read, not re-run): `kq-probe` (kqueue, nine save patterns, a
  symlink, and fd cost at 200 and 5,000 files), `kq-probe/src/bin/sweep.rs` (canonicalize + stat per file at
  10-5,000 files), `notify-probe` (`notify` 9.0.0 with its default macOS backend: the same save patterns,
  thread count via `ps -M`, 1/20/30/200 single-file watches on one watcher) and `notify-probe/src/bin/storm.rs`
  (events and CPU for N sibling rewrites, file-only vs parent-directory watch).
- **Upstream sources** [cited]: nvim 0.12.7 at `96097f57` (`src/nvim/fileio.c` `check_timestamps`,
  `edit.c:430-437`, `autocmd.c:2719-2727`); nvim 0.13.0 `runtime/lua/nvim/autoread.lua` (Homebrew install);
  Emacs 31.1 `lisp/autorevert.el`; and the study's copies of Zed `fs_watcher.rs`, Kakoune `main.cc` and
  `client.cc`, Helix `file_event.rs`, rust-analyzer `config.rs`.
- **Limits:** `launchctl limit maxfiles` → `maxfiles 256 unlimited`; `ulimit -n` in the shell the probes ran in →
  1048576; `sysctl kern.maxfilesperproc` → 122880.
