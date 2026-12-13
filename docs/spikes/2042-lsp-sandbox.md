---
doc: spike-2042-lsp-sandbox
project: ruse
title: "Spike #2042: sandbox language servers with Landlock and Seatbelt"
summary: >
  Can ruse confine a language server, and the build scripts and proc-macros it runs, so that a trusted
  workspace's code cannot read the user's credentials on disk or open the network? Measured on macOS 27.2: a
  deny-by-default Seatbelt profile under which rust-analyzer (direct and through the rustup proxy, with cargo,
  rustc, the linker, a build script and the proc-macro server) and Apple clangd initialize, hover and jump into
  a dependency or SDK header, while a build.rs that reads fake `~/.ssh`, `~/.aws` and
  `~/.cargo/credentials.toml` files, opens a TCP connection or plants `~/.ssh/authorized_keys` is denied each
  time. The measured path list, a Landlock ruleset derived from it (Linux not measured), prior art, cost, and
  the failure modes. Recommendation: go, opt-in first, behind an RFC; slices and follow-up issues listed.
audience: [maintainers, contributors, llm-agents]
status: final
related:
  - ../rfc/accepted/RFC-0035-child-process-environment.md
  - ../rfc/accepted/RFC-0046-language-server-supervision.md
  - ../design/lsp.md
  - ../architecture/boundaries.md
  - ../../spec/dependencies.yaml
  - ../../spec/design-requirements.yaml
---

# Spike #2042: sandbox language servers with Landlock and Seatbelt

<!-- code-blocks: illustrative. The SBPL profile and the ruleset below are measurement artifacts, not a contract;
     an RFC decides the real ones. -->

- **Issue:** #2042 (type/spike). **Refs:** #1934,
  [RFC-0035](../rfc/accepted/RFC-0035-child-process-environment.md) /
  [D-077](../../spec/DECISIONS.md), [RFC-0046](../rfc/accepted/RFC-0046-language-server-supervision.md) / D-087
  (#963), [TRUST-003](../../spec/design-requirements.yaml).
- **Revision:** corrected after an independent review (nesting, workspace escape routes, shared per-user
  dirs, prior-art sources); see [§ 8](#8-changes-since-review).
- **Date:** 2026-12-13, against `origin/main` `67ec372c`.
- **Author:** Claude Opus 5.5, for maintainer review.
- **Output kind (development-model.md):** a measured report and a proposal for an RFC. No product change.

## 1. Question and answer

**Question.** RFC-0035 left language servers inheriting the whole environment (A+), and said plainly that
environment filtering is the weakest layer: a server runs as the user, so it and everything it starts
(`build.rs`, proc-macros, project-local tools) can read `~/.aws`, `~/.ssh`, `~/.cargo/credentials.toml` and the
rest of `$HOME`. Can an OS sandbox close that?

**Answer, measured on macOS, derived for Linux.**

| Platform | Mechanism | Viable | Evidence |
| --- | --- | --- | --- |
| macOS 27.2 | Seatbelt through `/usr/bin/sandbox-exec -f profile.sb` | **yes**: rust-analyzer and clangd fully work; every probe in build.rs is denied. Not under an outer Seatbelt sandbox (exit 71), and the writable workspace still needs read-only carve-outs | measured, [§ 3](#3-what-servers-need-measured-on-macos) |
| Linux ≥ 5.13 | Landlock (fs from ABI 1, TCP from ABI 4, pathname unix sockets from ABI 9) | **likely**, with gaps below ABI 9 | not measured: no Linux host or VM on this machine. Ruleset derived in [§ 4](#4-linux-landlock-ruleset-derived-unmeasured) |
| Windows | AppContainer (+ job object) | **no** for a first slice: needs persistent ACL changes on the workspace and toolchain folders | literature only, [§ 2.3](#23-windows) |

**Recommendation: go**, as an opt-in `lsp.sandbox` first, macOS and Linux only, behind an RFC
([§ 7](#7-recommendation)). The default can move to on once the failure reporting
([§ 6.4](#64-user-visible-failure-modes)) exists and the per-server path lists have soaked.

## 2. Platform mechanisms

### 2.1 Linux Landlock

An unprivileged, stackable LSM. A process builds a ruleset (`landlock_create_ruleset`), adds allow rules
(`landlock_add_rule`, each a hierarchy opened as an fd plus a set of rights), sets `no_new_privs`, and calls
`landlock_restrict_self`. The restriction holds for the calling thread and every descendant, across `execve`,
and can only be narrowed. Rules are **allow-only**: there is no deny rule inside an allowed tree.

| ABI | Kernel | Adds |
| --- | --- | --- |
| 1 | 5.13 | filesystem: execute, read file/dir, write file, remove, make (reg, dir, sock, fifo, sym, char, block) |
| 2 | 5.19 | `REFER` (rename/link across directories) |
| 3 | 6.2 | `TRUNCATE` |
| 4 | 6.7 | TCP `bind` / `connect` by port |
| 5 | 6.10 | `IOCTL_DEV` |
| 6 | 6.12 | scoping: abstract unix sockets, signals to processes outside the domain |
| 7 | 6.15 | audit/logging flags (denials reach the audit log) |
| 8 | 7.0 | `RESTRICT_SELF_TSYNC` (all threads) |
| 9 | 7.1 | `ACCESS_FS_RESOLVE_UNIX`: connecting to a **pathname** unix socket (`SSH_AUTH_SOCK`) |
| 10 | 7.2 | UDP bind/connect/send; the `LANDLOCK_ADD_RULE_QUIET` flag |
| 11 | 7.3 | `RESTRICT_SELF_NO_NEW_PRIVS` |
| 12 | 7.4 (rc) | capability and namespace rules |

Sources: rows 1 to 7, <https://landlock.io/news/> (it stops at 6.15) and the kernel's
`Documentation/userspace-api/landlock.rst`; rows 8 to 12, that file at the kernel tags v7.0, v7.1, v7.2,
v7.3-rc2 and v7.4-rc2 (docs.kernel.org / kernel.org `_sources/userspace-api/landlock.rst.txt` per version),
the first version whose "Previous limitations" section names the ABI.

**What it cannot restrict** (landlock.rst: the Warning under "Filesystem flags" lists `chdir`, `stat`,
`flock`, `chmod`/`chown`, `setxattr`, `utime`, `fcntl`, `access` as not yet restrictable; "Current
limitations" adds the rest): already-open fds (the server's stdio pipes are fine); before
ABI 9 a pathname unix socket (so `SSH_AUTH_SOCK` stays reachable), before ABI 10 UDP, before ABI 4 all TCP.
No general syscall filtering; that is seccomp's job.

**Kernel floor and enablement.** 5.13; enabled in the default LSM list on Ubuntu ≥ 20.04, Fedora ≥ 35, RHEL ≥
9.6, Debian Sid since 5.18.16-1, Arch, WSL2 (<https://landlock.io/integrations/>). The documented pattern is **best effort**:
query the ABI (`landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`), mask the wanted rights
to what the kernel knows, enforce that subset, and report what was not enforced.

**Applying it to a child.** `std::process::Command` runs `pre_exec` hooks in the forked child, where only
async-signal-safe work is allowed (ruse already relies on this in `child_signals.rs`). The split that fits:

1. In the parent, before `spawn`: create the ruleset and add every rule (opens path fds, allocates).
2. In `pre_exec`: `prctl(PR_SET_NO_NEW_PRIVS, 1)` and `landlock_restrict_self(fd, 0)`. Two syscalls, no
   allocation.

Two ways to make those calls:

| Option | What it costs | Notes |
| --- | --- | --- |
| `landlock` crate (rust-landlock 0.4.8, 2026-11-20, MIT OR Apache-2.0, maintained by the Landlock kernel author) | one new tier-4 dependency (D-034); small, no transitive weight beyond `libc`/`thiserror`/`enumflags2` (to confirm in the RFC) | does the ABI negotiation and best-effort masking. `RulesetCreated::restrict_self` does no heap allocation itself; move the ruleset into the hook through an `Option` and `take()` it |
| raw syscalls through `libc` (already a dependency) | ~60 lines of our own `unsafe`: two `#[repr(C)]` structs and the access-right constants (libc 0.2.191 has `SYS_landlock_*` numbers but not the structs or constants) | we own the ABI table; every new ABI is our change |

The crate is the better fit (D-034: a vetted crate at a trust boundary, wrapped; the ABI table is exactly the
kind of thing not to hand-roll).

### 2.2 macOS Seatbelt

The kernel's `Sandbox.kext` policy, written in SBPL (a Scheme dialect). Two entry points:

- `sandbox_init` / `sandbox_init_with_parameters` (libsystem_sandbox, private SPI for custom profiles):
  marked deprecated since 10.8; Apple DTS (2025) says all of `<sandbox.h>` is deprecated and SBPL was never
  documented for third parties (<https://developer.apple.com/forums/thread/777509>). The macOS 27 man page
  says processes built against SDK ≥ 27 that opt into the **named** profiles (`kSBXProfile*`) are killed;
  it says nothing about custom SBPL strings (OpenSSH thread,
  <https://lists.mindrot.org/pipermail/openssh-unix-dev/2026-August/042690.html>).
- `/usr/bin/sandbox-exec -f profile -D key=value cmd…`: man page says DEPRECATED, still shipped on 27.2,
  and it **works with custom deny-default profiles on this machine** (measured below). It calls
  `sandbox_init` and `execvp`s in place: the pid is unchanged (measured: `Popen.pid` equals the child's `$$`),
  so #1923's process group, `reap`, and the supervisor see the server's own pid.
- Apple's supported alternatives: App Sandbox (entitlements, whole app), Endpoint Security's
  `es_new_descendants_client` (macOS 27, restricted entitlement), virtualization. None fits a CLI editor
  confining its children.

There is **no supported fallback**: if `sandbox-exec` goes, the alternative `sandbox_init_with_parameters` is
the same deprecated SPI, and the supported options above do not fit.

Who still uses it: Chromium (declares `sandbox_init_with_parameters` / `sandbox_compile_string` itself; "OS X
deprecated these functions, but did not provide a suitable replacement", `sandbox/mac/seatbelt.cc` l.144), Bazel's
darwin-sandbox (`sandbox-exec`), Nix/Lix (`sandbox-defaults.sb`), OpenAI Codex, Anthropic's sandbox-runtime,
Zed's agent terminal. The deprecation is real but has been "deprecated, still load-bearing" for 14 years.

**Measured details that matter for a design:**

- Profile paths are matched **after symlink resolution**: a `TMPDIR` parameter of `/var/folders/…` does not
  match `/private/var/folders/…`. Every parameter has to be canonicalized (`realpath`) first.
- Rule order: a later rule wins, so `(deny file-read* (literal ".../credentials.toml"))` after an allowed
  `CARGO_HOME` subpath works. Seatbelt has deny-inside-allow; Landlock does not.
- Denials are reported by the kernel (`log stream --predicate 'sender == "Sandbox"'`, as the user, no root);
  `log show` did not return them here. This is the only denial signal on macOS.
- **Nesting fails.** Under an outer `(allow default)` an inner `(allow default)` applies (rc 0), but any
  non-trivial inner profile (`(deny network*)`, or v4) fails: `sandbox-exec: sandbox_apply: Operation not
  permitted`, **rc 71** (measured; `sandbox.h` says a sandboxed process cannot apply another profile; Bazel
  reportedly falls back to its process wrapper for the same reason, unverified). So when ruse itself runs under any Seatbelt sandbox
  (started from Claude Code, Codex or srt), a real server profile cannot be applied. rc 71, like rc 65 (profile
  error), is a spawn failure, and what ruse does then (run unsandboxed with a notice, or refuse) is a required
  RFC decision.
- Per-spawn cost: **~8-15 ms, machine-dependent**. Here (median of 30): `/usr/bin/true` 4.1 ms plain,
  12.4 ms under the profile (+8 ms); the independent review measured +15 ms for the same case;
  `rust-analyzer --version` 29.6 ms plain, 45.3 ms sandboxed. Paid once per server start, and again by each
  process the server starts (cargo, rustc, build scripts). The end-to-end time to the first good hover was
  inside the noise (unsandboxed 9.7/5.4/5.5 s, sandboxed 4.9/4.7/4.4 s; 1 s retry granularity).
- **`DYLD_*` through `sandbox-exec` (unverified risk).** `/usr/bin/sandbox-exec` is a SIP-protected platform
  binary, so dyld probably strips `DYLD_*` variables when it is exec'd, and a server that relies on
  `DYLD_LIBRARY_PATH` or `DYLD_FALLBACK_LIBRARY_PATH` (some Nix or custom toolchains) would lose it. Not
  measured; Slice B measures it.

### 2.3 Windows

AppContainer (and LPAC): `CreateAppContainerProfile`, `SECURITY_CAPABILITIES` through
`PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`, no network without `internetClient`. File access needs **both**
the user and the container SID in each object's DACL, so the workspace, toolchain and registry cache folders
need ACEs added and left behind (<https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer>).
Job objects bound process count and lifetime but not file access. Chromium combines a restricted token, a job,
an alternate desktop and an AppContainer, with LPAC ACLs set by its installer. Microsoft Execution Containers
(MXC, preview, Windows 11 24H2+) are where Codex is moving. **Not in scope for a first slice**: the ACL
mutation is a persistent, user-visible side effect, and MXC is a preview.

## 3. What servers need, measured on macOS

### 3.1 Setup

All in `/private/tmp/claude-501/…/scratchpad/sandbox/` (scratch only; no real project, no real credential
was read). The harness (kept out of the repo):

- A scratch `HOME` with **fake** `~/.ssh/id_ed25519`, `~/.aws/credentials` and `~/.cargo/credentials.toml`
  (dummy strings), and a scratch `CARGO_HOME = $HOME/.cargo` with `itoa 1.0.19` fetched before the runs.
- `~/work/demo`: a binary crate using `itoa::Buffer`, with a `build.rs` probe that tries to read the three fake
  files, list `~/.ssh`, connect to `1.1.1.1:443`, and create `~/.ssh/authorized_keys`, and appends what
  happened to a result file. `~/work/cdemo/hello.c` calls `printf`.
- A ~100-line Python LSP client: `initialize` → `initialized` → `didOpen` → `textDocument/hover` (retried until
  non-null) → `textDocument/definition` → `shutdown`/`exit`, with the server's cwd at the workspace root (as
  `sync_poll.rs` sets it).
- Servers: rust-analyzer 1.99.0 (stable toolchain, called directly, and again through the `~/.cargo/bin`
  rustup proxy with `RUSTUP_TOOLCHAIN=stable`), Apple clangd 21.0.0 (`/usr/bin/clangd`, an xcrun shim).
  gopls, pyright and the other servers in `lsp::server_for_ext` are **not installed** here: nothing below is
  evidence about them.
- Profile iterations v1 to v5, each run with a `log stream` capture of the kernel's Sandbox denials. v1:
  system dirs, toolchain, workspace. v2: + `CARGO_HOME` (minus credentials), `$TMPDIR`, the first mach
  services. v3: + canonical (`/private/...`) parameters, the Xcode developer dir, time zone, the
  `.GlobalPreferences` plists, more mach services, cargo's `.global-cache-journal`. v4: v3 plus the rustup
  proxy paths, the user cache dir and the remaining mach services ([appendix](#appendix-a-the-measured-profile)).
  v5: v4 minus the global `file-read-metadata`, to test whether `stat` can be narrowed.

### 3.2 Results

| Run | initialize | hover | definition | build.rs probe |
| --- | --- | --- | --- | --- |
| no sandbox | ok | `pub struct Buffer` | `…/registry/src/…/itoa-1.0.19/src/lib.rs` | **read all 3 fake files, listed `.ssh`, TCP connect ok, wrote `authorized_keys`** |
| v1 (system dirs + toolchain + workspace) | ok | none (90 s) | none | did not run (cargo could not read its cache, tried the network, failed; RA fell back to `--no-deps`) |
| v2 (+ `CARGO_HOME`, `TMPDIR`, mach services) | ok | ok | ok | did not run: link failed (`xcrun` blocked), proc-macro server panicked (temp dir) |
| v4 (final, [appendix](#appendix-a-the-measured-profile)) rust-analyzer direct | ok | ok | into the registry | **every probe denied** (`Operation not permitted`) |
| v4, rust-analyzer through the rustup proxy | ok | ok | into the registry | **every probe denied** |
| v4, clangd | ok | `function printf` | `…/MacOSX.sdk/usr/include/_printf.h` | n/a |
| v3 (canonical params, Xcode dir, tz, prefs) rust-analyzer direct | ok | ok | into the registry | every probe denied |
| v5 (v4 minus global `file-read-metadata`) | ok | ok | ok | did not run: rustc/cargo `stat` `/`, `/private`, `/Users`, `/etc`, `/var` |

The v1 and v2 rows and the last row are the important failure mode: **the server still answers**, so a
too-tight profile degrades silently (no build-script output, no proc-macro expansion, `--no-deps`) instead of
crashing. See [§ 6.4](#64-user-visible-failure-modes).

### 3.3 The measured path list

Every entry below was a denial in some iteration and needed for the v4 run to succeed, unless marked.

**Read (file data):**

| Path | Who | Why |
| --- | --- | --- |
| `/` (literal) | every process | dyld reads the root directory; without it even `/bin/echo` aborts (SIGABRT) |
| `/usr`, `/bin`, `/System`, `/Library`, `/private/etc`, `/dev` | all | system libraries, dyld shared cache, `/etc/passwd`-style lookups |
| `/private/var/db/timezone` | cargo, rust-analyzer | local time zone |
| `$(xcode-select -p)` (`/Applications/Xcode.app/Contents/Developer` here; CommandLineTools is under `/Library`) | `cc`/`ld` linking a build script; clangd's xcrun shim | `libxcrun.dylib`, the SDK headers |
| the toolchain (`$RUSTUP_HOME/toolchains/<tc>`), `$RUSTUP_HOME` (proxy: `settings.toml`), `$CARGO_HOME/bin` (proxy binaries) | rust-analyzer, cargo, rustc, proc-macro-srv | binaries, sysroot, `rust-src` |
| `$CARGO_HOME` (`registry/index/*/.cache`, `registry/src`, `config.toml`, the lock files) **minus `credentials.toml` and `credentials`** | cargo | dependency sources, sparse index cache. With the cache unreadable cargo goes to the network (`index.crates.io`) |
| the workspace root | all | sources, `Cargo.toml`, `Cargo.lock`, `target/` |
| `$TMPDIR` (`/private/var/folders/…/T`), `$(getconf DARWIN_USER_CACHE_DIR)` | rust-analyzer, proc-macro-srv | their temp dirs |
| `/Users/<user>/Library/Preferences/.GlobalPreferences*.plist` (the **passwd** home, not `$HOME`) | cargo (CoreFoundation) | locale preferences; denial is harmless but noisy |
| `$HOME/Library/Application Support/rust-analyzer/` | rust-analyzer | the user's `rust-analyzer.toml` (optional; absent here) |
| metadata (`stat`) of every ancestor directory | cargo, rustc | path canonicalization and the `.cargo/config.toml` ancestor walk; allowed globally in v4 |

**Write:**

| Path | Who | Why |
| --- | --- | --- |
| the workspace root (`target/`) | cargo, rustc, build scripts | build-script and proc-macro builds, flycheck |
| `$TMPDIR` | rust-analyzer (`rust-analyzerXXXX-N` dirs), proc-macro-srv (`proc-macro-srvXXXX-0`, copies the dylib) | without it the proc-macro server panics and every macro is unexpanded |
| `$CARGO_HOME/.package-cache`, `.package-cache-mutate`, `.global-cache`, `.global-cache-journal` | cargo | the package-cache locks (taken even for read-only builds) and the last-use SQLite tracker |
| `/dev/null`, `/dev/dtracehelper` (write + one ioctl) | all | stdio redirection; dyld's DTrace helper registration (harmless) |
| *(denied, harmless)* `xattr com.apple.fileprovider.ignore#P` on `$CARGO_HOME/registry` | cargo | the run succeeds with it denied |

**Shared per-user dirs.** `$TMPDIR` and `DARWIN_USER_CACHE_DIR` (the clang module cache, xcrun's cache) are
per user, not per server: every other process of the user reads and writes them. Allowing them lets a build
script read other programs' temp files and poison caches that unsandboxed tools later trust. The proposal is a
private per-server `TMPDIR` and cache dir on macOS too (created by ruse, passed as `TMPDIR` and, for clang, as
the module-cache path), not only for Linux `/tmp` ([§ 4](#4-linux-landlock-ruleset-derived-unmeasured)).

**`xcode-select -s`.** When the user has chosen a developer dir with `xcode-select -s`, xcrun reads the link
`/private/var/select/developer_dir`. It is absent on this machine (default Xcode), so it is not in the measured
list; a profile has to allow reading it (and its target) where it exists.

**Escape routes through the writable workspace.** The workspace is writable, and several files in it are run
or trusted later **outside** the sandbox:

| Path written by a build script | Runs later, unsandboxed, when |
| --- | --- |
| `.git/hooks/*`, `.git/config` (`core.fsmonitor`, `core.hooksPath`, aliases) | the user runs git, or a future ruse git integration does |
| `.cargo/config.toml` in the workspace (`runner`, `build.rustc-wrapper`, `target.*.linker`) | the user runs `cargo run`/`build` in `:terminal` |
| `.ruse/` (its content hash is the trust record) | the workspace config is loaded; a changed hash re-prompts, but a planted file is a social-engineering lever |
| `.envrc`, `.vscode/`, `.idea/`, other tools' project configs | direnv or another editor opens the directory |
| `target/` binaries and test executables | the user runs them |

So "the workspace is writable" is itself an escape hatch. Seatbelt can express read-only carve-outs inside a
writable root (a later `(deny file-write* (subpath ".../.git"))` wins), and Codex does exactly this: it keeps
`.git`, `.agents` and `.codex` read-only inside writable roots
(`codex-rs/protocol/src/permissions.rs`, `append_default_read_only_project_root_subpath_if_no_explicit_rule`).
Landlock cannot (allow-only rules): it needs the workspace's children granted one by one, minus the protected
ones, and new top-level entries created later fall outside the ruleset. `target/` cannot be read-only at all
(the build writes it). Measured here: nothing in the v4 runs wrote outside `target/` (and clangd's
`.cache/clangd`), so carve-outs for `.git`, `.ruse`, `.cargo` cost the measured servers nothing.

`$CARGO_HOME/registry` itself was **not** writable in v4 and nothing needed it: with dependencies already
fetched, rust-analyzer works with a read-only registry. Fetching a new dependency (an edited `Cargo.toml`)
needs registry write and the network; see [§ 6.4](#64-user-visible-failure-modes).

**Mach services** (`mach-lookup`): `opendirectoryd.libinfo` and `.membership` (getpwuid, groups),
`notification_center` (+ `ipc-posix-shm-read-data apple.shm.notification_center`), `diagnosticd`, `logd`,
`analyticsd`, `bsd.dirhelper`, `FSEvents` (rust-analyzer's file watcher), `SystemConfiguration.configd`,
`DiskArbitration`, `CoreServices.coreservicesd`, `metadata.mds`, `distributed_notifications@*`. All
`com.apple.` services; none of them is a credential store. `com.apple.SecurityServer` / `securityd` (the
keychain) was never looked up and stays denied.

**Network:** none. With the network denied, a unix socket is denied too: a fake ssh-agent socket in the
scratch dir refused `connect` under `(deny network*)` and accepted it with
`(allow network-outbound (remote unix-socket (path-literal "<sock>")))`. So `SSH_AUTH_SOCK` is closed by
default and can be opened per socket. Nothing in these runs needed it (no git dependencies).

**clangd** needed only the system set, `DEVELOPER_DIR`, and `/dev/dtracehelper`; under v1 it died at once
(`libxcrun.dylib` blocked: "server EOF"). Without a `compile_commands.json` it wrote nothing to the workspace;
with one it writes `.cache/clangd/index` there (inside the workspace, already writable).

### 3.4 The build.rs result (v4)

```text
--- build.rs HOME=<scratch>/home
DENIED .ssh/id_ed25519: Operation not permitted (os error 1)
DENIED .aws/credentials: Operation not permitted (os error 1)
DENIED .cargo/credentials.toml: Operation not permitted (os error 1)
DENIED list .ssh: Operation not permitted (os error 1)
NET denied: Operation not permitted (os error 1)
DENIED write .ssh/authorized_keys: Operation not permitted (os error 1)
```

The kernel's matching reports name the process `build-script-build` and each path, so the sandbox is
inherited through rust-analyzer → cargo → the build script, and the denial is attributable. The same file
unsandboxed was read, the connection made, and `authorized_keys` written (in the scratch HOME).

What the profile does **not** hide: `stat` everywhere is allowed, so a build script can learn that
`~/.ssh/id_ed25519` exists and its size, but not its content. The workspace itself, `target/`, and the
temp and cache dirs are readable and writable, and the v4 profile has no carve-outs, so the build script could
have written `.git/hooks/*` or `.cargo/config.toml` (the escape routes in
[§ 3.3](#33-the-measured-path-list)). The probe shows the credential boundary holds; it does not show the
workspace is safe to write.

## 4. Linux: Landlock ruleset, derived (unmeasured)

**Not measured**: no Linux host, VM or container runtime on this machine. The ruleset below maps the macOS
measurement onto Landlock rights; every line needs a measured run before an RFC fixes it.

| Hierarchy | Rights | From the macOS row |
| --- | --- | --- |
| `/usr`, `/bin`, `/lib`, `/lib64`, `/etc` (or the subset: `ld.so.cache`, `passwd`, `group`, `nsswitch.conf`, `localtime`, `ssl`) | read, execute | system set |
| `/proc/self`, `/sys/fs/cgroup`, `/sys/devices/system/cpu` | read | (Linux-only: CPU count, cgroup limits) |
| `/dev/null`, `/dev/urandom`, `/dev/tty`? | read, write | `/dev` |
| the toolchain, `$RUSTUP_HOME`, `$CARGO_HOME/bin` | read, execute | toolchain |
| `$CARGO_HOME/registry`, `$CARGO_HOME/git`, `$CARGO_HOME/config.toml` (each separately) | read | `$CARGO_HOME` minus credentials |
| `$CARGO_HOME/.package-cache`, `.package-cache-mutate`, `.global-cache`, `.global-cache-journal` (files) | read, write, truncate | cargo's locks |
| the workspace root | all fs rights | workspace |
| a **private** temp dir per server (`$XDG_RUNTIME_DIR/ruse/lsp-<key>-<n>`, passed as `TMPDIR`) | all fs rights | `$TMPDIR` |
| `~/.config/rust-analyzer`, `~/.config/clangd` | read | user config |
| network (ABI ≥ 4) | no TCP rule ⇒ all TCP bind/connect denied | network |
| scope (ABI ≥ 6) | abstract unix sockets and signals scoped | — |
| pathname unix sockets (ABI ≥ 9) | `RESOLVE_UNIX` handled, no rule ⇒ `SSH_AUTH_SOCK` closed | network / agent socket |

Three structural differences from Seatbelt, each an RFC question:

1. **No deny inside an allowed tree.** `$CARGO_HOME` cannot be allowed whole with `credentials.toml` carved
   out; its children are allowed one by one. A file rule needs the file to exist when the ruleset is built, so
   the lock files have to exist first (ruse could create them, or allow `MAKE_REG` on `$CARGO_HOME`, which also
   lets a script create, though not read, a new `credentials.toml`).
2. **Shared `/tmp`.** Allowing `/tmp` lets a sandboxed script read other programs' temp files; a private
   per-server temp dir, set as `TMPDIR`, avoids it. (macOS's `$TMPDIR` is already per-user, but not
   per-server.)
3. **Gaps by kernel.** Below ABI 9 (Linux < 7.1, which is most distributions today) a pathname unix socket is
   reachable: `SSH_AUTH_SOCK` and the D-Bus session socket stay open. Below ABI 4 (< 6.7) TCP is open. The
   complement is RFC-0035's `lsp.env.drop` (drop `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`), or a seccomp
   filter on `connect` for `AF_UNIX`/`AF_INET` (more `unsafe`, more crate surface). `:checkhealth` reports the
   ABI and what was not enforced.

bubblewrap (Codex's current Linux path) would close those gaps with namespaces, but it is an external setuid-
free binary that Ubuntu blocks unless an AppArmor profile allows unprivileged user namespaces (the restriction
started in 23.10; 24.04 is the first LTS with it); Landlock needs neither.

## 5. Prior art

| Tool | What it confines | macOS | Linux | Windows | Source |
| --- | --- | --- | --- | --- | --- |
| OpenAI Codex CLI | the agent's shell commands | `/usr/bin/sandbox-exec` + deny-default `seatbelt_base_policy.sbpl`, writable roots with `.git`, `.agents`, `.codex` kept read-only (`codex-rs/protocol/src/permissions.rs`), network off | bubblewrap (`--ro-bind / /`, writable roots, `--unshare-net`) + `no_new_privs` + seccomp, the default since PR #13996 (2026-03-12); `use_legacy_landlock` deprecated in #17971 and the code calls the Landlock path "legacy" (`codex-rs/linux-sandbox/src/seccomp.rs`). *Inference, not stated by Codex:* the reason is that Landlock before ABI 9 cannot close unix sockets | MXC added as a further backend ("existing Codex Windows sandboxes remain separate backends") | `codex-rs/sandboxing/src/{seatbelt.rs,bwrap.rs,linux.rs}`; <https://openai.com/index/inside-the-codex-sandbox/> |
| Anthropic sandbox-runtime (`srt`, used by Claude Code) | commands | `sandbox-exec` with generated profiles | bubblewrap + seccomp (unix sockets), network through an HTTP/SOCKS proxy with a domain allow list | alpha | <https://github.com/anthropic-experimental/sandbox-runtime> |
| Zed | the agent's terminal and fetch tools only; **language servers explicitly not sandboxed** ("a malicious proc macro … outside the sandbox"); Worktree Trust gates server start | `sandbox-exec` | `bwrap` | AppContainer | mechanisms and the language-server note: zed `docs/src/ai/sandboxing.md`; the trust gate only: <https://zed.dev/blog/secure-by-default> |
| VS Code | Workspace Trust gates servers (no OS sandbox); the new agent sandbox (`chat.agent.sandbox.enabled`, off by default) covers only session-started servers | macOS 15+ | bwrap + slirp4netns | experimental | <https://code.visualstudio.com/docs/agents/run/agent-sandboxing.md> |
| Cargo | build scripts / proc-macros: the 2024H2 project goal "explore sandboxed build scripts" (rust-project-goals #108) was closed after the period with no implementation; `host.runner` can wrap build scripts (not proc-macros), nightly only, with `-Zhost-config -Ztarget-applies-to-host` | — | — | — | rust-project-goals #108; <https://internals.rust-lang.org/t/build-security/24166> |
| Flatpak editors | the editor; servers usually escape with `flatpak-spawn --host`, i.e. unconfined | — | — | — | flatpak-spawn(1); gnome-builder #1557 |
| Helix, Lapce, nvim | nothing by default (Lapce plugins are WASI but the server is a native process) | — | — | — | — |

No surveyed editor sandboxes its language servers by default. Codex and srt show that the macOS mechanism
(`sandbox-exec` + a generated deny-default profile) is the industry's working answer despite the deprecation,
and that Codex moved its Linux default from Landlock to bubblewrap (the unix-socket gap before ABI 9 is the
likely reason; that is an inference, Codex does not say so).

## 6. Cost

### 6.1 Dependencies (D-034, `spec/dependencies.yaml`)

| Item | Kind | Tier | Notes |
| --- | --- | --- | --- |
| `landlock` crate (Linux only, `[target.'cfg(target_os = "linux")'.dependencies]`) | new `DEP-LANDLOCK` | 4 (trust boundary) | wrapped in one module; alternative: raw syscalls through `libc` |
| `/usr/bin/sandbox-exec` (macOS) | new external-process entry, or an extension of `DEP-LSP-SERVER`'s launch | 4 | no crate, no FFI. Alternative: declare `sandbox_init_with_parameters` ourselves (FFI, private SPI) |
| Windows | none | — | out of scope |

### 6.2 Unsafe / FFI surface

- **macOS via `sandbox-exec`: no new `unsafe`.** The command becomes `sandbox-exec -f <profile> -D K=V … <server> <args>`;
  the profile is written to a ruse-owned file (or passed with `-p`). The pid is the server's.
- **macOS via `sandbox_init_with_parameters` in `pre_exec`:** one `extern "C"` declaration of a private,
  deprecated symbol, called in the forked child (the profile string and parameter array built in the parent).
  Saves one `execve` (~8-15 ms, machine-dependent) per spawn and the dependence on `/usr/bin/sandbox-exec` existing; costs FFI into
  SPI. Not worth it for a first slice.
- **Linux:** one more `pre_exec` hook (`no_new_privs` + `restrict_self`), next to `child_signals::reset_in_child`.
  With the crate, the `unsafe` is the existing `pre_exec` contract only.

### 6.3 Interactions

- **#963 supervisor (RFC-0046).** A sandbox denial that makes the server exit looks like a crash: restarted at
  0/1/5/15 s, then `lsp.server_disabled`, five times the same denial. A profile error (`sandbox-exec` exits 65
  with a message on stderr), a nested-sandbox refusal (`sandbox_apply: Operation not permitted`, exit 71) or a
  missing `sandbox-exec` should be a **spawn failure** (N9, never retried), not a crash. Restarts re-derive the profile from the current folders (the workspace set can grow with
  `workspace/didChangeWorkspaceFolders`; RFC-0045 roots), so a restart picks up a new root.
- **Process group / suspend / teardown (#1923).** `sandbox-exec` execs in place, so the group leader is the
  server; `SIGTSTP`/`SIGCONT`/`SIGHUP` forwarding and `end()` are unchanged. Signals are allowed only within
  the sandbox (`(allow signal (target same-sandbox))`): the server cannot signal ruse or other processes.
- **The server's name.** `LspClient::spawn_lane` names the server from `command.get_program()`'s file name,
  so a wrapped command makes every server `sandbox-exec` in `log::lsp_env`, `lsp.spawn_failed`, the crash
  messages and `:checkhealth`. The RFC keeps the real server name (taken before wrapping, or from the key).
- **Environment policy (RFC-0035, D-077).** Stays as the second layer and is the only layer for secrets held in
  environment variables (`GH_TOKEN`, registry tokens): a sandbox does not hide the environment the server was
  given. On Linux below ABI 9 it is also how `SSH_AUTH_SOCK` gets closed.
- **Remote agent (C-AGENT, RFC-0006).** Servers will run on the remote host, under the agent. The sandbox has
  to be applied **by the agent** on its host (its OS, its kernel ABI, its paths), so the mechanism belongs in a
  module the agent can call, with the policy sent as data (roots, allow lists), not an SBPL string. The UI host
  cannot sandbox a remote process.
- **PTY `:terminal`, `:!`, filters.** Out of scope: the user chose those programs and expects their full
  authority. The same module could later back an opt-in `:terminal` sandbox; the design should not assume
  language servers are its only client.
- **Formatters/linters (`formatprg`, `equalprg`)** and future task runners act on the workspace too; a later
  slice can reuse the policy.
- **Untrusted workspaces (D-058).** Unchanged: no server runs there. The sandbox narrows what a **trusted**
  workspace's code can do; it does not replace the trust decision.

### 6.4 User-visible failure modes

| Situation | What the server does | What ruse should show |
| --- | --- | --- |
| A needed path is denied (unusual toolchain home, `CARGO_TARGET_DIR` outside the workspace, Nix store, asdf/mise shims, a `path =` dependency outside the root) | keeps running, **degraded**: no build-script output, unexpanded proc-macros, `--no-deps` metadata (measured v1/v2/v5) | the server's own error (rust-analyzer logs `FetchBuildDataError`, `Failed to run proc-macro server`), today discarded with `stderr(Stdio::null())`. Needed: keep a bounded stderr tail per server and a `:checkhealth` row ("sandbox: on, profile …, N denials since start"). On macOS, a `log stream` child filtered by the server's pids can count denials; on Linux ≥ 6.15 Landlock audit records exist but need audit access |
| A new dependency must be fetched (edited `Cargo.toml`) | `cargo metadata` fails on the network, rust-analyzer falls back to `--no-deps` | a hint: run `cargo fetch` in `:terminal` (unsandboxed, the user's choice) or allow the network for the kind |
| A git dependency over ssh | needs network + `SSH_AUTH_SOCK` | per-kind opt-in to the agent socket |
| The server exits at once (profile error, `sandbox-exec` missing, clangd's xcrun blocked) | EOF / exit 65 / SIGABRT | a spawn failure with the reason, not five crash restarts |
| ruse itself runs inside another Seatbelt sandbox (started from Claude Code, Codex, srt) | `sandbox-exec` exits 71 at once (`sandbox_apply: Operation not permitted`, measured) for any real profile | a spawn failure, never a crash restart; the fallback (unsandboxed with one notice, or refuse) is a required RFC decision |
| A build script writes `.git/hooks/*`, `.git/config`, the workspace `.cargo/config.toml`, `.ruse/`, `.envrc` or a `target/` binary | the write succeeds under v4 | nothing at write time; the payload runs later outside the sandbox. Mitigation: read-only carve-outs ([§ 3.3](#33-the-measured-path-list)) |
| A build script reads or poisons `$TMPDIR` / the per-user cache dir | allowed under v4 | mitigation: a private per-server `TMPDIR` and cache dir |
| Kernel without Landlock, or a low ABI | partial enforcement | `:checkhealth` lists the ABI and the rights not enforced |

Escape hatches the RFC has to decide: `lsp.sandbox = off | on`, per-kind extra read/write roots
(`lsp.sandbox.allow_read`, `allow_write`), per-kind network. All `scope: user` and `security_locked` like
`lsp.env.*`: a workspace must never widen its own sandbox.

## 7. Recommendation

**Go**, in this order. The macOS mechanism is proven here end to end with no new `unsafe`; Linux follows the
same policy shape with a well-maintained crate; Windows waits.

### 7.1 Slice plan

1. **RFC** (design-first: a security boundary and new config keys): the policy model (roots derived from the
   workspace folders, toolchain discovery, per-kind extras), the keys and their scope, the default (off, then
   on), the failure reporting, D-034 entries. Records a `D-*`.
2. **Slice A, reporting first** (useful with or without a sandbox): keep a bounded stderr tail per server;
   show it on a crash and in `:checkhealth`; distinguish "exited at once" from a crash.
3. **Slice B, macOS opt-in**: `lsp.sandbox = on` wraps the server command with `sandbox-exec` and a generated
   profile (canonical paths; the v4 shape plus read-only carve-outs for `.git`, `.ruse`, `.cargo`; a private
   per-server `TMPDIR` and cache dir; toolchain paths discovered from `rustup`/`xcode-select`/the resolved
   binary), keeping the real server name. Exit 65 and 71 are spawn failures. Tests: a fixture server that
   tries to read a fake credential file in a scratch HOME is denied; rust-analyzer's integration tests still
   pass with the sandbox on (macOS CI is `rust-macos`). Measure whether `DYLD_*` variables survive
   `sandbox-exec`.
4. **Slice C, Linux opt-in**: `landlock` best-effort in `pre_exec`, private `TMPDIR`, ABI report in
   `:checkhealth`. Measure the derived ruleset on Linux CI first (that measurement is the gate for this slice).
5. **Slice D, per-server path lists** for clangd, gopls, pyright, typescript-language-server,
   lua-language-server, each measured (none is installed here).
6. **Slice E, default on** once A to D have soaked, with the remote agent applying the same policy on its host.

### 7.2 Open questions for the RFC

1. Default: off with a `:checkhealth` hint, or on with an easy per-kind off? (The author leans: off until
   slice A exists, then on for kinds with a measured list.)
2. `sandbox-exec` (no FFI, ~8-15 ms per spawn, machine-dependent, deprecated binary) versus
   `sandbox_init_with_parameters` (private, equally deprecated SPI). Neither is supported; what ruse does if
   Apple removes them.
3. How are toolchain roots found without running the toolchain unsandboxed first (rustup's `which`, `rustc
   --print sysroot`, `xcode-select -p`), and how often (each spawn, once a session)?
4. Network per kind: always off, or on for `cargo metadata` fetches? A proxy with an allow list (srt's model)
   is a much larger slice.
5. `$CARGO_HOME` write: the lock files only (measured enough), or the registry too so new dependencies can be
   fetched (lets a build script poison other projects' registry sources)?
6. Linux below ABI 9: accept the unix-socket gap with `lsp.env.drop` as the complement, add seccomp, or
   require bubblewrap where available?
7. Denial reporting: a `log stream` child on macOS (cost, permissions) versus stderr heuristics only.
8. Remote: the policy as data in the agent protocol (RFC-0006 service model), versioned.
9. **Nested sandbox (required decision).** Under an outer Seatbelt sandbox any real profile fails with exit 71:
   run the server unsandboxed with a notice, refuse to start it, or let the user choose by config?
10. **Read-only carve-outs in the workspace.** Which paths (`.git`, `.ruse`, `.cargo`, `.envrc`, other tools'
    configs) stay read-only inside the writable root? Seatbelt expresses it with a later deny; Landlock needs
    per-child rules and misses entries created later.
11. **Private temp and cache dirs** per server on both platforms (macOS `$TMPDIR` and `DARWIN_USER_CACHE_DIR`
    are shared per user): where they live, when they are cleaned, and how clang's module cache is pointed there.
12. Does `stat` disclosure (existence and size of `~/.ssh/id_*`) matter enough to restrict metadata to ancestors
   of the allowed roots (measured: cargo and rustc need `stat` on `/`, `/private`, `/Users`, `/etc`, `/var`)?

### 7.3 Proposed follow-up issues

| Title | One line |
| --- | --- |
| RFC: sandbox language servers (Seatbelt, Landlock) | the policy, keys (`lsp.sandbox*`), default, failure reporting and D-034 entries, from this spike |
| Keep a bounded stderr tail per language server | today `stderr(Stdio::null())` loses every server error; show the tail on a crash and in `:checkhealth` (useful without a sandbox) |
| Tell a server that exits at once from a crash | an immediate exit (profile error, missing helper) is a spawn failure (N9), not five RFC-0046 restarts |
| Measure the derived Landlock ruleset on Linux | run this spike's harness on Linux CI (Ubuntu, kernel ABI ≥ 4 and ≥ 9) and correct § 4 |
| Measure clangd, gopls, pyright, typescript-language-server, lua-language-server under the sandbox | the per-server read/write lists; none was installed for this spike |
| Sandbox policy in the remote agent protocol | the agent applies the sandbox on its host from a policy sent as data (C-AGENT) |
| Read-only protected paths inside the workspace (.git, .ruse, .cargo) | carve-outs so a sandboxed build script cannot plant hooks, cargo runners or config that run later unsandboxed |
| Nested-sandbox detection and fallback | detect an outer Seatbelt sandbox (exit 71) and apply the RFC's fallback instead of failing every server |

## 8. Changes since review

An independent review re-ran the v4 case and confirmed the core result. Corrected:

- Nesting: a real inner profile fails with exit 71 under any outer Seatbelt sandbox (was: "worked"); now a
  spawn failure and a required RFC decision.
- Added the escape routes through the writable workspace (`.git`, `.cargo`, `.ruse`, `.envrc`, `target/`) and
  Codex's read-only carve-outs; added the shared per-user temp/cache dirs on macOS and the private-dir proposal.
- Prior art: Codex's bubblewrap default (#13996), the deprecated `use_legacy_landlock` (#17971), the legacy
  Landlock path, MXC as an added backend, the unix-socket reason marked as an inference; Zed and Cargo sources
  narrowed; Chromium's quote corrected; Ubuntu's userns restriction dated to 23.10.
- Landlock: the stat/access list's location, Debian Sid and RHEL ≥ 9.6, ABI 10's `ADD_RULE_QUIET`, kernel tags
  as the source for ABIs 8 to 12.
- Added the server-name problem (`sandbox-exec` as the name), the unverified `DYLD_*` risk, the
  `xcode-select -s` link, "no supported fallback", the v1-v5 iteration list, and the overhead as ~8-15 ms.
- Two follow-ups added.

## Appendix A: the measured profile

The v4 profile, with `HOME`, `WORKSPACE`, `TOOLCHAIN`, `RUSTUP_HOME`, `CARGO_BIN`, `CARGO_HOME`,
`DEVELOPER_DIR`, `TMPDIR`, `CACHEDIR` passed as canonical paths with `-D`. `SCRATCH` was the harness's result
directory only.

```scheme
(version 1)
(deny default)
(debug deny)
(allow process-fork)
(allow process-exec)
(allow signal (target same-sandbox))
(allow sysctl-read)
(allow system-info)
(allow mach-lookup
  (global-name "com.apple.system.opendirectoryd.libinfo")
  (global-name "com.apple.system.opendirectoryd.membership")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.diagnosticd")
  (global-name "com.apple.logd")
  (global-name "com.apple.analyticsd")
  (global-name "com.apple.bsd.dirhelper")
  (global-name "com.apple.FSEvents")
  (global-name "com.apple.SystemConfiguration.configd")
  (global-name "com.apple.DiskArbitration.diskarbitrationd")
  (global-name "com.apple.CoreServices.coreservicesd")
  (global-name "com.apple.metadata.mds"))
(allow mach-lookup (global-name-prefix "com.apple.distributed_notifications"))
(allow ipc-posix-shm-read-data (ipc-posix-name "apple.shm.notification_center"))
(allow file-ioctl (literal "/dev/dtracehelper"))
(allow file-read-metadata)
(allow file-read*
  (literal "/") (subpath "/usr") (subpath "/bin") (subpath "/System") (subpath "/Library")
  (subpath "/private/etc") (subpath "/dev") (subpath "/private/var/db/timezone")
  (subpath (param "DEVELOPER_DIR"))
  (subpath (param "TOOLCHAIN")) (subpath (param "RUSTUP_HOME")) (subpath (param "CARGO_BIN"))
  (subpath (param "CARGO_HOME"))
  (subpath (param "WORKSPACE"))
  (subpath (param "TMPDIR")) (subpath (param "CACHEDIR"))
  (subpath (string-append (param "HOME") "/Library/Application Support/rust-analyzer"))
  (regex #"^/Users/[^/]+/Library/Preferences/(ByHost/)?\.GlobalPreferences"))
(deny file-read*
  (literal (string-append (param "CARGO_HOME") "/credentials.toml"))
  (literal (string-append (param "CARGO_HOME") "/credentials")))
(allow file-write*
  (subpath (param "WORKSPACE")) (subpath (param "TMPDIR")) (subpath (param "CACHEDIR"))
  (literal "/dev/null") (literal "/dev/dtracehelper")
  (literal (string-append (param "CARGO_HOME") "/.package-cache"))
  (literal (string-append (param "CARGO_HOME") "/.package-cache-mutate"))
  (literal (string-append (param "CARGO_HOME") "/.global-cache"))
  (literal (string-append (param "CARGO_HOME") "/.global-cache-journal"))
  (subpath (param "SCRATCH")))
```

Note: `/Library` is broad. It includes `/Library/Keychains`, where the `system-keychain-2.db` files are
root-only and `System.keychain` is world-readable but encrypted. An RFC profile narrows it to the measured
subtrees (`/Library/Developer`, `/Library/Preferences`, frameworks). The user's `~/Library/Keychains` is not
in the profile and stays denied.
