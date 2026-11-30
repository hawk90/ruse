---
doc: rfc
project: ruse
title: "RFC-0035: An environment policy for child processes, by who chose the program"
summary: >
  Every child ruse starts inherits the editor's whole environment; only `:terminal` children have their
  outer-terminal variables replaced. This RFC measures what nvim, VS Code, Helix, Zed, eglot and lsp-mode
  hand a language server, and what rust-analyzer and clangd need under `env -i`. It proposes one environment
  builder for all six spawn sites, keyed by a child class. Programs the user runs (`:terminal`, `:!`,
  filters, clipboard tools, the ssh transport) keep inheriting. Programs that act for the workspace
  (language servers, later workspace tools) inherit minus a default drop list of credential-shaped names.
  The user config's `lsp.env.drop` and `lsp.env.pass` patterns adjust it, and pass wins over drop.
audience: [maintainers, contributors, llm-agents]
status: proposed
related:
  - ../accepted/RFC-0021-workspace-config-boundary.md
  - ../proposed/RFC-0006-remote-runtime.md
  - ../../design/lsp.md
  - ../../design/config-model.md
  - ../../design/stability-and-observability.md
  - ../../invariants/reference-invariants.md
  - ../../../spec/design-requirements.yaml
  - ../../../spec/config-schema.yaml
  - ../../../spec/PRD.yaml
  - ../../../spec/DECISIONS.md
---

# RFC-0035: An environment policy for child processes, by who chose the program

- **Status:** proposed. Slice 1 (the shared builder, no behavior change) is approved for v0.2.10. The
  language-server default is an **open decision** between A, A+ and D2 ([§ Open decision](#open-decision)).
  Revised after an independent review; see [§ Changes since review](#changes-since-review)
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-01
- **Decision link:** D-077 (draft in [§ D-record draft](#d-record-draft); not yet in `spec/DECISIONS.md`)
- **Issues:** #1934; TRUST-003 (`spec/design-requirements.yaml`)

<!-- Hard-to-reverse: this decides what every language server sees in its environment, and the config keys and
     matching rules users will write against. Narrowing the default later breaks users who relied on it;
     widening it later is cheap. -->

## Summary

ruse starts children at six sites. All of them inherit the editor's environment. Only the `:terminal` child
has a few outer-terminal variables replaced or dropped (`apps/tui/src/pty/child_env.rs`). TRUST-003 asks for
an environment-forwarding policy and is `partial` because none exists.

This RFC measures three things.

- **What other editors hand a language server.** All six surveyed inherit everything and let the user add
  variables per server. None removes any by default.
- **What real servers need.** rust-analyzer (with cargo and the sysroot) and Apple clangd load a project
  under a completely empty environment once the binary is found. The variables matter only in four cases:
  the user has set them to a non-default value (`HOME`, `RUSTUP_HOME`, `DEVELOPER_DIR`); a dependency fetch
  needs the ssh agent (`SSH_AUTH_SOCK`); a fetch needs a token kept only in the environment (`GH_TOKEN`, a
  registry token); or they change the build (`RUSTFLAGS`).
- **How well name patterns separate credentials from toolchain variables.** A 12-pattern set matches all 20
  conventional secret-valued names and 4 of 87 documented toolchain names. All 4 are registry tokens. It
  also matches 2 of 12 named non-secrets.

The author's recommendation is **D2, a policy keyed by who chose the program**. The maintainer has not
decided the language-server default yet: A, A+ and D2 are open ([§ Open decision](#open-decision)). What
is decided is slice 1. One builder, `child_env::build(class, outer, policy)`, serves every site, and every
class still inherits exactly as today. Under D2 the classes would differ as follows:

- **User-run children** inherit, as today. These are `:terminal`, `:!`, the filters, `formatprg`/`equalprg`,
  the clipboard tools and their `PATH` probe, and the ssh transport. `:terminal` keeps its replaced `TERM`,
  `COLORTERM` and `RUSE_PID`.
- **Workspace-acting children** are language servers today, and workspace-configured tools later. They
  inherit minus the names that match `lsp.env.drop`, whose default is the 12 patterns. A name that matches
  `lsp.env.pass` is kept even when it also matches a drop pattern. `pass` is empty by default, and `PATH`
  is always kept.

`pass = ["*"]` restores today's behavior in one line. `drop = ["*"]` plus a `pass` list gives a strict allow
list. Both keys are `scope: user`, `merge: replace` and `security_locked`. So a workspace can never set them,
and a machine config can pin them through the existing replace-key pin.

## Motivation / Problem

### 1. Premise check on `origin/main` (`8e3b3108`)

| Claim (issue #1934) | Status on main | Evidence |
| --- | --- | --- |
| `:terminal` children inherit everything except the replaced or dropped outer-terminal variables | true | `pty/child_env.rs:42-60` (`child_env`), called at `pty.rs:272` |
| Language servers inherit everything | true | `lsp/mod.rs:49` (`Command::new(bin)`), spawned at `lsp/client.rs:39-48` with no `env_clear`/`env_remove` |
| `:!` and the filters inherit everything | true | `shell.rs:593` (`run`) |
| Clipboard tools inherit everything | true | `clipboard.rs:241` (`spawn`) |
| "four spawn sites" | **six**: the issue misses the remote transport and the clipboard's `PATH` probe | `remote/transport.rs:21` (`local_command`) and `:40` (`ssh_command`); `clipboard.rs:472-488` (`has`, `sh -c "command -v …"`, or `where` on Windows) |
| No config keys can be read yet (as stated in this RFC's brief) | **false**: the loader exists | `apps/tui/src/config.rs` (#614). `workspace.trusted_roots` is read from the user layer (`app/session/event_loop.rs:347`) |
| A language server runs only in a trusted workspace | true | D-058. `lsp_coordinator/sync_poll.rs:63-70`, test `untrusted_workspace_never_spawns_a_language_server` |
| A workspace config can name an executable | false | every executable key (`editor.shell`, `formatprg`, `equalprg`) is `security_locked` with `scope: user`. The server table is hard-coded (`lsp/mod.rs:27-52`) |

So today the only children that act for the workspace are the language servers. Their commands come from
ruse's own table, and they spawn only after the user trusts the root.

### 2. What other editors hand a language server (measured from source)

| Editor (version or commit) | Default environment | User control | Source |
| --- | --- | --- | --- |
| nvim 0.12.6 (pinned, `spec/parity/upstreams.yaml`) | the whole environment, plus `NVIM=<servername>` and minus `NVIM_LISTEN_ADDRESS` | `cmd_env` is merged over the inherited set. `vim.lsp` does not expose `clear_env` | `runtime/lua/vim/lsp/_transport.lua:51-60` (no `clear_env` passed); `runtime/lua/vim/_core/system.lua:271-300` (`base_env`, `setup_env`); `lsp/client.lua:62-70` (`cmd_env`) |
| VS Code (`vscode-languageserver-node` `67f50bf1`) | the extension host's whole environment | `ServerOptions.options.env` is merged over it | `client/src/node/main.ts:296-310` (`getEnvironment`) |
| Helix (`ffcec2ed`) | the whole environment | per-server `environment` in `languages.toml` | `helix-lsp/src/client.rs:230-231` (`Command::new(cmd).envs(server_environment)`) |
| Zed (`7bd9ab53`) | the whole environment, plus a login shell's environment loaded in the project directory (direnv included) | per-adapter `env` | zed `lsp/src/lsp.rs:539-543` (`.envs(binary.env)`); zed `project/src/environment.rs:198-242` |
| Emacs 31.1 eglot | `process-environment`, which is everything | the user let-binds `process-environment` | `lisp/progmodes/eglot.el:1859-1867` (`make-process` with no `:environment`) |
| lsp-mode (`a8b09789`) | `process-environment` | per-client `:environment-fn` is appended | `lsp-mode.el:7998-8009` (`lsp--compute-process-environment`) |

No surveyed editor filters by default. Zed passes *more* than its own environment. Two tools outside
editors do default to allow lists. OpenSSH's client sends only `LANG LC_*` (`/etc/ssh/ssh_config:55`,
`SendEnv`). sudo resets the environment to a kept set (`env_reset`/`env_keep`, sudoers(5)). Those two cross a
host or user boundary. A language server runs as the same user on the same host.

### 3. What real servers need (measured)

The probes ([§ Appendix](#appendix-probes)) each run under `env -i` plus a named set of the caller's
variables. Values were never printed. Toolchain: rustup with rust-analyzer and cargo 1.100.0, Apple clangd
21.0.0, node 26.13.1 through a mise shim, gh, macOS. **Not installed, so not measured:** gopls, go, pyright,
basedpyright, typescript-language-server and lua-language-server. Nothing below is evidence about Go or
Python servers.

| Probe | `env -i` (nothing) | `PATH` only | `PATH HOME` | base set¹ |
| --- | --- | --- | --- | --- |
| `rust-analyzer --version` (absolute path, rustup proxy) | ok | ok | ok | ok |
| `cargo metadata` (what rust-analyzer runs) | ok | ok | ok | ok |
| `rust-analyzer analysis-stats` (loads the workspace and the sysroot: 1.47 M lines of std) | ok | ok | ok | ok |
| `clangd --check=hello.c` (`#include <stdio.h>`, SDK found through xcrun) | ok | ok | ok | ok |
| `node --version` through a mise shim | **fails** ("No version is set for shim") | ok | ok | ok |
| `rust-analyzer --version` by **name** | **fails** (`No such file or directory`) | ok | ok | ok |

¹ `PATH HOME USER LOGNAME SHELL LANG TMPDIR`.

The table shows that the toolchains measured here derive their homes on their own (rustup and cargo fall
back to the passwd entry when `HOME` is unset), and that `PATH` is needed to *find* a program. When a
variable *is* set, it is honored, so dropping one the user relied on changes the server's result:

| Variable | Result | Consequence |
| --- | --- | --- |
| `HOME=<empty dir>` | rust-analyzer: "rustup could not choose a version … no default is configured" | a user whose toolchain lives in a relocated home depends on it being passed |
| `RUSTUP_HOME=<empty dir>` | the same error | the same: `RUSTUP_HOME` and `CARGO_HOME` must be passed when set |
| `DEVELOPER_DIR=<missing>` | clangd: "xcrun: error: missing DEVELOPER_DIR path" | the same for `DEVELOPER_DIR` and `SDKROOT` |
| no `SSH_AUTH_SOCK` | `ssh-add -l` exits 2 (agent unreachable); with it, it exits 0 | a cargo or go dependency fetched over ssh fails |
| `RUSTFLAGS` differs from the user's | `cargo check` re-checks the crate under a second fingerprint. Diagnostics follow the server's `cfg`, not the user's | silent divergence from the user's builds |
| registry dependency in `Cargo.toml` | `cargo metadata` resolves it against the registry index | a private registry needs its token (`CARGO_REGISTRIES_<name>_TOKEN`) when the token is given only through the environment |
| `GH_TOKEN` set to a placeholder | `gh auth status` uses it and fails (exit 1, the output names `GH_TOKEN`). Unset, gh falls back to the stored login (exit 0 on the measuring machine). `gh help environment`: the variable "takes precedence over previously stored credentials" | `gh auth git-credential`, a common git credential helper, works the same way. A git-over-HTTPS dependency (cargo with `net.git-fetch-with-cli`, or `go` for `GOPRIVATE` modules) loses access when the token exists only in the environment. With a stored login nothing changes |

Not measured, documented upstream: cargo honors `HTTPS_PROXY`, `https_proxy` and `http_proxy` (cargo book,
`http.proxy`). Go reads `GOPATH`, `GOFLAGS`, `GOPROXY`, `GOPRIVATE`, `GONOSUMDB` and `GOAUTH`
(`go help environment`), and `go` fetches run git, so they meet the credential-helper row above. Pyright
finds the interpreter as `python` on `PATH`, which is how an activated virtualenv reaches it.

### 4. How well name patterns separate credentials (measured)

The pattern probe ([§ Appendix](#appendix-probes)) matches the drop set case-insensitively against four
lists:

- 87 documented toolchain, locale, proxy, ssh and XDG names;
- 23 conventional credential names that common CLIs document. They are split by what the value is: 20 hold
  a secret, 2 hold a path to a file (`GOOGLE_APPLICATION_CREDENTIALS`, `KUBECONFIG`), and 1 holds a URL
  that may embed one (`DATABASE_URL`);
- 12 named non-secrets that look credential-shaped: `TOKENIZERS_PARALLELISM`, `GPG_KEY`, `KEYBOARD`,
  `SSH_AUTH_SOCK`, `STARSHIP_SESSION_KEY`, `PYTHON_KEYRING_BACKEND`, `GNUPGHOME`, `GIT_AUTHOR_NAME`,
  `GIT_ASKPASS`, `SSH_ASKPASS`, `PASSWORD_STORE_DIR` and `CARGO_REGISTRIES_<name>_CREDENTIAL_PROVIDER`;
- the measuring machine's live environment (76 names; only the count is reported).

The drop set is `*TOKEN`, `*SECRET*`, `*PASSWORD`, `*PASSWD`, `*PASSPHRASE`, `*_CREDENTIALS`, `*_KEY`,
`*_KEY_ID`, `*APIKEY*`, `*API_KEY*`, `*_AUTH` and `*_PAT`.

| List | Matched | Names |
| --- | --- | --- |
| secret-valued credentials (20) | 20 | all |
| path-valued credentials (2) | 1 | `GOOGLE_APPLICATION_CREDENTIALS` is matched. `KUBECONFIG` is not |
| URL-valued (1) | 0 | `DATABASE_URL` |
| toolchain (87) | 4 | `CARGO_REGISTRY_TOKEN`, `CARGO_REGISTRIES_<name>_TOKEN`, `NPM_TOKEN` and `NODE_AUTH_TOKEN`: all are secrets, needed only for a private registry |
| named non-secrets (12) | 2 | `GPG_KEY` (a key fingerprint; official Python container images set it) and `STARSHIP_SESSION_KEY` (a prompt's session id) |
| live environment (76) | 2 | not listed. Neither is used by any toolchain |

The first draft used `*TOKEN*`, `*PASSWORD*`, `*PASSWD*` and `*PASSPHRASE*`, which also matched
`TOKENIZERS_PARALLELISM` and `PASSWORD_STORE_DIR`. Every secret-valued name in the list *ends* with these
words, so the set now uses suffixes; the secret count is unchanged at 20 of 20. `*CREDENTIAL*` was narrowed
to `*_CREDENTIALS` earlier, because it matched cargo's `…_CREDENTIAL_PROVIDER` configuration.
`SSH_AUTH_SOCK` matches none of the patterns, on purpose: it names a socket, and dependency fetches need it.

The suffix narrowing has a cost: a secret whose name has the word in the *middle* is no longer dropped.
Terraform's per-host tokens, `TF_TOKEN_<host>` (for example `TF_TOKEN_app_terraform_io`), were matched by
`*TOKEN*` and are not matched by `*TOKEN`. They are not in the 20-name list, so the 20/20 count does not
show the loss. A user who has them adds `"TF_TOKEN_*"` to a restated `lsp.env.drop` (§Guide). Adding
`*_TOKEN_*` to the default would also catch them without `TOKENIZERS_PARALLELISM`. That is left for
review, because no other measured name needs it.

### 5. The problem

Language servers in a trusted workspace run the project's code: `build.rs`, proc-macros and project plugins
(D-058). They also receive every variable the user exported for unrelated tools, such as a cloud token
exported for a deploy CLI. They do not need those variables (§3). Nothing in ruse says which variables a
child gets, and the six spawn sites can drift apart.

What an environment policy can and cannot do: it controls what is *handed* to a child. A server that runs
as the user can still read files in `$HOME`. This RFC hands each child what it needs. It does not sandbox
anything.

## Decision criteria (fixed before the options)

- **C1 nothing measured breaks without a stated reason:** every probe in §3 behaves the same under the
  default, except where the user's only credential is a token in the environment. That case is named, and
  the user can see it (C7) and fix it in one line.
- **C2 minimal hand-over:** a language server does not receive credential-shaped variables unless the user
  says so. That includes credentials a server's own toolchain could use, because those also reach every
  `build.rs` and proc-macro that the toolchain runs.
- **C3 user-run parity:** `:terminal` and `:!` behave as in nvim, inheriting minus the outer-terminal
  variables that are already dropped. Behavior parity for these stays a tested property.
- **C4 user-owned:** only the user or machine layer sets the policy. A workspace can never change it
  (INV-TRUST-1, CFG-LOCK-001), and a machine value pins it.
- **C5 one builder:** all six sites build their environment through one function, so they cannot drift.
- **C6 reversible in one line:** a user can restore today's full inheritance without a code change.
- **C7 diagnosable:** when the policy removes a name, the user can see which one (never its value).
- **C8 small:** slices of 1,500 lines or fewer, tests included.

## Options

Each option is described for language servers. For `:terminal` and `:!` every option keeps today's
inheritance (C3); D1 and D2 also spell out the other classes.

| Option | What reaches the server | What breaks (measured, §3–§4) | Migration | Rollback |
| --- | --- | --- | --- | --- |
| **A** inherit all; configurable `drop`/`pass`, empty default | everything | nothing | none | none needed |
| **B** default drop of credential-shaped patterns; `pass` rescues | everything except names matching the 12 patterns (20/20 secret-valued names) | fetches whose only credential is an env token: private registries (4/87 toolchain names), and git-over-HTTPS through an env-reading credential helper (`GH_TOKEN`, `GITHUB_TOKEN`) | the affected user adds one `pass` entry | `pass = ["*"]` |
| **C** allow list: a base set plus a toolchain set, with per-server additions | only listed names | every set variable not on the list: relocated `RUSTUP_HOME`/`CARGO_HOME`/`HOME`, `DEVELOPER_DIR`, `SSH_AUTH_SOCK`, `RUSTFLAGS` and proxies, unless listed. Version-manager variables (mise, asdf, pyenv, nix, direnv) are open-ended | every user who has set a toolchain variable that is not on the list must find it | a `pass = ["*"]`-style escape |
| **D1** trust-tiered: trusted roots inherit, untrusted get the allow list | trusted: everything | nothing, because nothing spawns in an untrusted root (D-058) | none | none |
| **A+** inherit all, and report: `:checkhealth` lists the credential-shaped names (the 12 patterns) each server received, and a one-time notice points at it | everything | nothing | none; a user who wants fewer names adds `drop` patterns | none needed |
| **D2** class-keyed: user-run inherit; workspace-acting get B; C is a configuration of the same two keys | as B for servers; everything for user-run children | as B | as B | `pass = ["*"]` |

**A** meets C1, C3–C6 and C8 but not C2: by default it changes nothing for servers, which is the problem
in §5. It is nvim's behavior.

**B** meets C1 (no probe in §3 uses a matched name except the env-only-token rows, which C1 names), C2 and
C6. Its cost is env-only tokens. rust-analyzer runs `cargo metadata`, which resolves registry dependencies
(§3), so a private-registry token kept only in the environment is a case a language server really hits.
So is git over HTTPS for a private dependency. ruse does not show `window/showMessage` yet, so the
failure shows only as a workspace that does not load, and C7 needs the diagnostics in §Observability.

**C** fails C1. All six surveyed editors pass these variables, and §3 shows that each one changes the result
when it is set. A list long enough to pass them is open-ended: every new toolchain and version manager would
need an entry, and each miss is a silent divergence from the user's shell. C still makes sense for a user
who wants it, and D2 expresses it with the same two keys (§Guide).

**D1** has no consumer. An untrusted workspace spawns no server at all, so the trusted tier is everyone who
runs a server, and the policy for servers would be A. Trust says *whether* workspace code runs. It is a poor
proxy for *what* that code receives once it runs.

**D2** keys the policy on who chose the program, the principal of INV-TRUST-1. The user types `:!`, opens
`:terminal` and sets `formatprg`. ruse picks the clipboard tool and the ssh transport for the user's own
action. A language server is started because the *workspace* has files of a language, and it runs the
workspace's code. The policy follows that line. It does not follow the trust bit, which is the same for
every running server.

## Open decision

The maintainer approved slice 1 (the shared builder with no behavior change) for v0.2.10 and left the
language-server default open. The three candidates are:

| Candidate | Servers receive by default | Breaks | The user sees |
| --- | --- | --- | --- |
| **A** inherit (nvim, and every surveyed editor) | everything | nothing | nothing |
| **A+** inherit, and report | everything | nothing | a one-time notice the first time a server starts with credential-shaped names (names only), and the list in `:checkhealth`. Opt-in `lsp.env.drop` |
| **D2** drop patterns (this RFC's recommendation below) | everything except the 12 patterns' matches | env-only fetch tokens until passed (§3) | `:checkhealth` lists what was held back. `pass = ["*"]` restores A |

A+ meets every criterion except C2, and it makes C2 something the user can see and act on. It shares
slice 2a, the keys and the diagnostics with D2. Only the default list differs: A+ has an empty `drop` and
reports matches against the 12 patterns. So A+ can later become D2 by changing one default, and the
reverse is also possible.

## Recommendation (author's; not decided)

**D2, with B as the default for the workspace-acting class and an empty default `pass`.**

- It is the only option that meets C1 through C8 together. A breaks C2, C breaks C1, and D1 is A in practice.
- It diverges from nvim only for language servers, where nvim has no default either way: `cmd_env` adds
  variables but never removes them. The maintainer has accepted a divergence where the result is better.
- **No default `pass`.** The first draft passed cargo's registry tokens by default. That hands the token to
  rust-analyzer, to cargo, and to every dependency's `build.rs` and proc-macro that cargo runs. With no
  per-server keys, it would also reach clangd, pyright, gopls and every other server. These are exactly the
  variables §5 is about. A user who keeps a private-registry token only in the environment opts in with
  one line (§Guide). A user whose token is in `~/.cargo/credentials.toml` or a credential provider needs
  nothing.
- The default can be widened later without breaking anyone: removing a drop pattern only hands over more.
  Narrowing it later would break users. So the default starts narrow on credentials and wide on everything
  else.

## Guide-level explanation

Nothing changes for `:terminal`, `:!`, the filters, `formatprg`/`equalprg` or the clipboard.

A language server starts with the editor's environment, minus variables whose names look like credentials.
`:checkhealth` lists which names were held back (names only):

```
lsp: environment
  OK   rust-analyzer: 2 variables held back by lsp.env.drop: AWS_SECRET_ACCESS_KEY, GITHUB_TOKEN
```

To hand one back, add it to `lsp.env.pass` in the user config (`~/.config/ruse/config.toml`):

```toml
[lsp.env]
pass = ["CARGO_REGISTRIES_MYCORP_TOKEN"]   # pass wins over drop
```

Both keys *replace* their default. To add a drop pattern, restate the list. `:inspect config lsp.env.drop`
shows the current list:

```toml
[lsp.env]
drop = ["*TOKEN", "*SECRET*", "*PASSWORD", "*PASSWD", "*PASSPHRASE", "*_CREDENTIALS", "*_KEY", "*_KEY_ID",
        "*APIKEY*", "*API_KEY*", "*_AUTH", "*_PAT", "DATABASE_URL"]
```

Today's behavior (inherit everything) is `pass = ["*"]`. A strict allow list is:

```toml
[lsp.env]
drop = ["*"]
pass = ["HOME", "USER", "LANG", "LC_*", "TMPDIR", "CARGO_*", "RUSTUP_*", "RUSTFLAGS", "SSH_AUTH_SOCK"]
```

`PATH` is always kept: it is how the server's program is found. A workspace's `.ruse/config.toml` cannot set
either key. A value in the machine config (`/etc/ruse/config.toml`) pins the key over the user's.

## Reference-level explanation

### Child classes and what each receives

| Class | Sites | Environment |
| --- | --- | --- |
| `Terminal` | `pty.rs:272` (`:terminal`) | inherit; drop `COLUMNS LINES TERMCAP COLORFGBG RUSE`; set `TERM=xterm-256color`, `COLORTERM=truecolor`, `RUSE_PID=<pid>` (unchanged, #1804, #1907) |
| `Shell` | `shell.rs:593` (`:!`, `:r !`, `:w !`, `:{range}!`, `formatprg`, `equalprg`) | inherit (unchanged) |
| `Helper` | `clipboard.rs:241` (pbcopy, wl-copy, xclip, xsel, …) and `clipboard.rs:472-488` (`has`: `sh -c "command -v …"` or `where`) | inherit (unchanged; needs `DISPLAY`, `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, and the same `PATH` as the tool it probes) |
| `Transport` | `remote/transport.rs:21,40` (`ruse agent`, `ssh … ruse agent`) | inherit (unchanged; ssh needs `SSH_AUTH_SOCK` and forwards only its own `SendEnv`). The remote side's policy belongs to RFC-0006 and the `remote.*` keys |
| `Workspace` | `lsp/mod.rs:49` → `lsp/client.rs:39` (language servers); later, any program a workspace config or a workspace task starts | inherit minus `lsp.env.drop` matches, unless `lsp.env.pass` matches; `PATH` always kept |

### Matching

- A pattern is a variable name in which `*` matches any run of characters, possibly empty (sudoers'
  `env_keep` syntax). No other wildcard exists.
- Matching is ASCII case-insensitive, so `*_TOKEN` also matches `github_token`.
- For a `Workspace` child, a name is kept if it is `PATH` (ASCII case-insensitive, so Windows' `Path` too),
  or it matches any `pass` pattern, or it matches no `drop` pattern. Otherwise it is dropped.
- A name or value that the OS cannot take (`=` or NUL in the key, NUL in the value) is skipped as `envp`
  skips it today.
- A valid pattern is non-empty and holds no `=` and no NUL.

### Config keys (added to `spec/config-schema.yaml` in slice 2b)

```yaml
  # ---- lsp environment (security-sensitive: forwarding; RFC-0035, D-077) ----
  lsp.env.drop: { type: list, default: ["*TOKEN", "*SECRET*", "*PASSWORD", "*PASSWD", "*PASSPHRASE", "*_CREDENTIALS", "*_KEY", "*_KEY_ID", "*APIKEY*", "*API_KEY*", "*_AUTH", "*_PAT"], scope: user, merge: replace, security_locked: true, derives_from: [F-014], desc: "Name patterns (* wildcard, ASCII case-insensitive) of variables a language server does not inherit, unless lsp.env.pass matches. PATH is always kept. :terminal, :! and the clipboard tools are not affected. A layer's list replaces the default; a machine value pins it. A workspace can never set it (INV-TRUST-1)." }
  lsp.env.pass: { type: list, default: [], scope: user, merge: replace, security_locked: true, derives_from: [F-014], desc: "Name patterns a language server inherits even when lsp.env.drop matches them; [\"*\"] inherits everything (nvim's behavior). A machine value pins it. A workspace can never set it (INV-TRUST-1)." }
```

**Why `replace` and not `set-union`.** `config/merge.rs` pins a machine value only for `Merge::Replace`
keys. A `set-union` list folds every layer, so a user layer could add `"*"` to `pass` over an
administrator's value. `replace` also makes the whole effective list come from one layer, which is what
`:inspect config` can show: `Effective` holds a single `source`. The cost is that a user who wants one more
drop pattern restates the list. Like `emacs.revert_without_query`, a `replace` list key gets its default
from the consumer, not from `list_default`, so the default list lives once, in `child_env`, and a test keeps
it equal to the schema.

**A finding outside this RFC.** `docs/design/config-model.md:127` says a machine value pins *every*
`security_locked` key. The code pins only `replace` keys, so a locked `set-union` key such as
`workspace.trusted_roots` is not pinned. This RFC does not depend on the gap, because it uses `replace`. It
should be filed in the next milestone, where either the doc is corrected or the loader pins locked lists.

The values are read when a server spawns. A reload changes the next spawn; a running server keeps the
environment it started with, as in every surveyed editor.

### The builder

`apps/tui/src/pty/child_env.rs` moves up to a top-level module, `crate::child_env`, because it is no longer
PTY-only:

```rust
pub enum ChildClass { Terminal { pid: u32 }, Shell, Helper, Transport, Workspace }
pub struct EnvPolicy { drop: Vec<Pattern>, pass: Vec<Pattern> }   // from lsp.env.*
pub struct ChildEnv { pub vars: Vec<(OsString, OsString)>, pub dropped: Vec<OsString> } // names only
pub fn build(
    class: ChildClass,
    outer: impl IntoIterator<Item = (OsString, OsString)>,
    policy: &EnvPolicy,
) -> ChildEnv;
pub fn apply(cmd: &mut std::process::Command, env: &ChildEnv); // env_clear() + envs(vars)
```

Every `Command` site calls `apply`, so every site sets its environment explicitly. Because `PATH` is always
in `vars`, `std::process::Command` looks the program up on the same `PATH` as today: std searches the
child's `PATH` once the environment has been replaced.

### Platforms

- `build`, `apply`, `ChildClass`, `EnvPolicy` and the matcher use only `OsString` and `str` comparison. They
  compile on every target, as `shell.rs`, `lsp` and `clipboard.rs` do today.
- A name that is not valid Unicode is compared through `to_string_lossy`, so it can match `*` but never a
  named pattern.
- `envp` and `exec_candidates` use `OsStrExt`/`OsStringExt` and serve only the fork path in `pty.rs`. They
  stay `#[cfg(unix)]`, as `pty` is.
- On Windows, variable names are case-insensitive, and the matcher already is. `PATH` matches `Path`.
  `SystemRoot` and the other variables a Windows process needs match no default pattern, so they pass.
  Tests that build non-UTF-8 names are `#[cfg(unix)]`. The rest run on every target.

## Slices

Slice 1 is approved for v0.2.10 (#1934). Slices 2a and 2b wait on the open decision. Under A+ they keep
the same scope, with an empty default `drop` and a notice.

| Slice | Content | Size (est.) | Behavior change |
| --- | --- | --- | --- |
| 1 | Move `child_env` to a top-level module with `ChildClass`, `build` and `apply` (platform gating as above). Route all six sites through it. `Workspace` uses an empty policy (inherit). Unit tests per class | ~350 lines | none (refactor). Tests assert that `Shell`, `Helper`, `Transport` and `Workspace` with an empty policy equal the outer environment |
| 2a | Loader: a per-key item validator for `Ty::List` (`schema.rs` and `parse.rs`). A list with an invalid item is rejected whole with `config.invalid_value` and falls back to the layer below. The first user is the pattern rule in §Matching. Tests in `config/tests.rs` | ~150 lines | none until 2b declares the keys |
| 2b | `EnvPolicy` and the matcher. The two keys in `spec/config-schema.yaml` and the `SCHEMA` mirror, with a schema-equality test for the default list. Hand the policy from the session's `Config` to `LspCoordinator`, which holds no config today, at construction and on reload. Read it at spawn (`sync_poll.rs`). Add the `lsp.env_dropped` event to `log.rs` and to the event catalog in `docs/design/stability-and-observability.md`. Add a new LSP section to `health.rs` (it has none) with per-server dropped names. Make `:inspect config` (`config/inspect.rs`) print the effective built-in default for both keys when no layer sets them, instead of `(schema default)` with no value. A `replace` list's default lives in the consumer (`child_env`), so the loader does not hold it. End-to-end test with a fake server. Docs: `docs/design/lsp.md` (an environment section), `docs/design/config-model.md` (the `forwarding` category names these keys), and the F-014 divergence note in `spec/PRD.yaml`. TRUST-003 set to `done` | ~650 lines | servers lose the default-dropped names |

### Tests

- Unit (`child_env` tests):
  - a name on the drop list is absent from a `Workspace` child, and present again when `pass` matches it;
  - `PATH` survives `drop = ["*"]`, and so does `Path`;
  - matching ignores ASCII case;
  - `TOKENIZERS_PARALLELISM` and `PASSWORD_STORE_DIR` pass under the default;
  - the default drop list equals the schema's;
  - `Terminal` still receives `PATH`, `HOME` and the replaced `TERM` (the issue's criterion);
  - every non-`Workspace` class equals the outer environment.
- Loader (2a): a list item `""` or `"A=B"` rejects the whole value (`config.invalid_value`), and the layer
  below wins. A machine value for `lsp.env.pass` pins it over a user value.
- End-to-end: a fake language server, `sh -c 'env > "$OUT"; cat >/dev/null'`, spawned through
  `LspClient::spawn` with the default policy over an outer environment that holds `RUSE_TEST_TOKEN`,
  `CARGO_REGISTRIES_X_TOKEN`, `SSH_AUTH_SOCK` and `RUSTUP_HOME`. The first two are absent; the other two are
  present. With `pass = ["CARGO_REGISTRIES_*_TOKEN"]` the second is present too. This follows the existing
  fake-server pattern (`lsp_coordinator.rs:914`) and is `#[cfg(unix)]`, as that test's `sh` is.
- Config: `.ruse/config.toml` setting `lsp.env.pass` is dropped with `config.locked_key_ignored`.

### TRUST-003

With slice 2b, acceptance item "An env-forwarding policy exists" is met. Status goes from `partial` to
`done`. Evidence adds the `crate::child_env` tests and the end-to-end test. The note is replaced with
"Children get their environment from one builder by class; language servers inherit minus `lsp.env.drop`
(RFC-0035)".

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| A server that needs a dropped name fails quietly: ruse does not show `window/showMessage`, and server stderr goes to `/dev/null` | the `lsp.env_dropped` log event and `:checkhealth` name the held-back variables. The release note shows the one-line `pass` fix |
| A private-registry token kept only in the environment (`CARGO_REGISTRIES_<name>_TOKEN`, `NPM_TOKEN`) is dropped, so rust-analyzer cannot load a workspace that depends on that registry | `pass` the name. Tokens in `~/.cargo/credentials.toml` or a credential provider are unaffected |
| A git-over-HTTPS dependency whose only credential is `GH_TOKEN`/`GITHUB_TOKEN`, read by an env-reading credential helper (measured with `gh`, §3), fails to fetch. This covers cargo git dependencies and, unmeasured, gopls/`go` fetches of `GOPRIVATE` modules | the same diagnostics; `pass` the name. A stored helper login is unaffected |
| A user's direnv `.envrc` exports a token that a server needs | the same diagnostics. `pass` the name |
| False positives on non-secrets (measured, §4: `GPG_KEY`, `STARSHIP_SESSION_KEY`; and any other `*_KEY` that names a key id or a setting) | no measured server needs them; `pass` one if needed |
| `GOOGLE_APPLICATION_CREDENTIALS` is matched although its value is a path | intended: the file it names holds a key, and a server's build has no use for it. `pass` it if a build needs it |
| Secrets that are not in a credential-shaped name still pass: `DATABASE_URL`, `KUBECONFIG`, proxy URLs with embedded credentials | stated in the docs. `drop` them by name; the default does not guess from values |
| Secrets with the credential word mid-name still pass after the suffix narrowing (§4): Terraform's `TF_TOKEN_<host>` | stated in the docs. Add `"TF_TOKEN_*"` to a restated `lsp.env.drop` |
| A server reads credentials from disk (`~/.aws`, `~/.cargo/credentials.toml`) | out of scope (§5). The policy covers the environment, not files |
| A future workspace task runner forgets the class | the task runner's design must use `ChildClass::Workspace`; listed under Re-evaluation |

## Rollback

- User: `lsp.env.pass = ["*"]` restores full inheritance for servers.
- Code: slice 2b reverts alone (servers inherit again). Slice 2a is a loader capability with no other user
  yet, and it reverts alone. Slice 1 is a refactor that reverts alone.
- No persisted format. The two keys stay in the schema as inert, or are removed under a `manual` migration
  entry.

## Reference Invariants

- **INV-TRUST-1:** principals carry distinct trust levels. This RFC applies that to the environment: the
  workspace principal's children get the policy, the user's own commands do not. Both keys are
  `security_locked` (CFG-LOCK-001).
- **INV-TRUST-1 / D-058:** unchanged. The policy applies only after the trust gate has let a server start.
- The architecture boundaries in AGENTS.md are untouched: this is frontend process plumbing; no `Command`
  and no Document change.

## Failure modes & Recovery

- An invalid pattern (empty, or holding `=` or NUL) makes the whole list a `config.invalid_value` (slice
  2a). The key falls back to the layer below (CFG-SAFE-001), and in the end to the default, so a typo never
  turns the policy off.
- An environment too large for the OS fails the spawn as today (`lsp.spawn_failed`).

## Security impact

Language servers stop receiving secret-valued variables with credential-shaped names by default: all 20
conventional names measured. No credential is passed by default, including the ones a server's own toolchain
could use. A token the user passes on purpose reaches that server and everything it runs (`build.rs`,
proc-macros), and, until per-server keys exist, every other server too. The docs say this next to `pass`.
Secrets are still readable through files a server can open as the user, so the gain is a smaller
hand-over, not isolation. A workspace cannot change the policy. No change for user-run children.

## Performance impact

One pass over the environment per spawn (about 100 names × 12 patterns). Spawns happen once per server.
Negligible.

## Compatibility & Migration

User-visible: servers no longer see credential-shaped variables. nvim divergence, recorded under F-014: nvim
passes every variable to a server, plus `NVIM`. `:terminal` and `:!` keep parity. No config migration; the
keys are new.

## Observability

- `lsp.env_dropped` (info): the server and the dropped *names*, never values. One event per spawn. Added to
  the event catalog in `docs/design/stability-and-observability.md`.
- `:checkhealth`, a new `lsp` section: the same names per running server.
- `:inspect config lsp.env.drop` shows the effective list: the built-in default when unset (slice 2b), else
  the list from the one layer that set it (both keys are
  `replace`).

## Alternatives

A, B, C and D1 above. Also considered: resolving `PATH` lookup on the editor's environment and then passing
the child no `PATH`. It was not adopted, because servers start their own toolchains (cargo, go, node) by
name. Another option was `set-union` keys with a loader change so that a machine layer pins locked lists.
It was not adopted here, because `replace` gives the pin with no loader change.

## Rejected approaches

- **C as the default:** it fails C1. Each set toolchain variable that is not listed silently changes the
  server's result (§3), and the list is open-ended. It stays available as a configuration.
- **D1 (trust-tiered):** it has no consumer while untrusted workspaces spawn nothing (D-058).
- **A default `pass` of cargo registry tokens (first draft):** it hands the policy's target to every
  `build.rs` and proc-macro, and to every server.
- **Value-based detection** (entropy or a known token prefix): it guesses from values, it is not
  explainable in `:checkhealth`, and it costs more than names. Not needed for the 20/20 result.
- **Per-server keys now:** there is no server registry yet (`server_for_ext` is hard-coded). Per-server
  `env` set or drop arrives with the registry.
- **Dropping outer-terminal variables for servers:** servers run on pipes, and no probe was affected.

## Trade-offs

Servers diverge from every surveyed editor by default. In return, credentials exported for other tools stay
with those tools. Users whose fetch credential lives only in the environment make one `pass` entry. This
covers a private-registry token or a git token read by a credential helper. Once passed, that token reaches
every server and the code each one runs. Restating a 12-item list to add one drop pattern is the cost of a
pinnable `replace` key. The pattern set is a naming convention, not a guarantee: it misses secrets in URLs,
paths and unusual names, and it holds back a few non-secrets named `*_KEY`.

## Re-evaluation conditions

- A server registry lands: add per-server `env` (set, drop, pass), as nvim, Helix and Zed have. A
  registry token can then be passed to rust-analyzer alone.
- Workspace tasks, workspace formatters or plugins start programs: they use `ChildClass::Workspace`, and
  the keys may move from `lsp.env.*` to a wider namespace (`child.env.*`) with a `rename` migration.
- The loader pins locked `set-union` lists (the config-model finding above): the keys may become
  `set-union`, so a user can add a pattern without restating the list.
- ruse shows `window/showMessage`: the diagnostics may point at `:checkhealth` directly.
- RFC-0006 decides the remote agent's environment: `Transport` may gain its own policy there.
- Reports of a broken server traced to a default pattern: remove that pattern. Widening is non-breaking.

## Open questions

0. **The language-server default: A, A+ or D2** ([§ Open decision](#open-decision)). Slices 2a and 2b
   wait on it. Slice 1 does not.
1. Resolved in this revision: the default `pass` is empty. Is the cost acceptable? An env-only
   private-registry or git token breaks rust-analyzer's workspace load until the user adds one `pass`
   entry. The alternative is to pass cargo's registry tokens by default, which sends them to every
   server and the code each one runs, until per-server keys exist.
2. Should the namespace be `lsp.env.*` now (the issue's proposal, one consumer) or `child.env.*` (ready for
   workspace tools)? Proposed: `lsp.env.*` now, renamed by migration when a second consumer exists.
3. `:!` and `:terminal` get no `RUSE` server address, while nvim children get `NVIM`. That is unchanged
   here and stays with #1907.

## Changes since review

An independent review of `1324e105` returned NOT READY with nine defects. All nine are addressed:

1. **Machine pin.** The keys are now `merge: replace`, which `config/merge.rs` pins. The
   `config-model.md:127` contradiction for locked `set-union` keys is recorded as a finding for the next
   milestone.
2. **Spawn sites.** There are six: the clipboard's `has()` probe is added to `Helper` and to every count.
3. **List-item validation.** Slice 2a adds a per-key list-item validator to the loader. §Failure modes
   now depends on it.
4. **`:inspect config`.** With `replace` keys, the effective list comes from one layer. The per-pattern
   source claim is removed.
5. **Default `pass`.** It is now empty. The trade-off is stated in §Recommendation, §Security impact,
   §Trade-offs and Open question 1.
6. **Git credential helpers.** Measured with `gh` (§3) and added to the side effects. Go is marked
   unmeasured.
7. **Slice 2 work items.** Slice 2b now lists the `LspCoordinator` plumbing, the new `health.rs` LSP
   section, the event catalog, the PRD F-014 note and `config-model.md`.
8. **Cross-platform.** §Platforms covers gating, non-UTF-8 names, and the case of `PATH`/`Path`.
9. **Counts and false positives.** The counts separate secrets, paths and URLs. The patterns are narrowed
   to suffixes (`TOKENIZERS_PARALLELISM` and `PASSWORD_STORE_DIR` no longer match). `GPG_KEY` and
   `STARSHIP_SESSION_KEY` are listed as remaining false positives.

A re-review asked for three more text fixes:

- **R1.** Slice 2b now includes the `:inspect config` change, so the command prints the built-in default
  of a `replace` list key that no layer sets.
- **R2.** C1 and C2 were reworded *after* the options were first scored. Fixing the default `pass` (defect
  5) showed that the original C1 ("every probe behaves the same") hid the env-only-token break, and that
  the original C2 ("credentials it does not need") let a toolchain's own token through. The new wording
  names both. Re-scored against the new wording, the result does not change: A still fails C2; B and D2
  meet C1 (the break is named, diagnosable and fixed in one line) and C2; C still fails C1; D1 is still A.
- **R3.** §4 and the side effects now name `TF_TOKEN_<host>` as no longer dropped after the suffix
  narrowing, and say how a user adds it.

## D-record draft

To be recorded in `spec/DECISIONS.md` as D-077 on acceptance.

```markdown
## D-077 — Child processes get their environment by class; language servers drop credential-shaped names · decided (design)

- Context: #1934, TRUST-003. RFC-0035 measures nvim 0.12.6, VS Code, Helix, Zed, eglot and lsp-mode (all
  inherit everything) and rust-analyzer/clangd under `env -i` (they need only `PATH` to be found;
  relocated homes, `SSH_AUTH_SOCK`, env-only fetch tokens and `RUSTFLAGS` matter when set).
- Decision:
  - One builder, `crate::child_env` in `apps/tui`, builds the environment at all six spawn sites from a
    `ChildClass`.
  - `Terminal`, `Shell`, `Helper` and `Transport` children inherit; `:terminal` keeps its replaced `TERM`,
    `COLORTERM` and `RUSE_PID` and its dropped outer-terminal variables.
  - `Workspace` children (language servers; later workspace-started tools) inherit minus names matching
    `lsp.env.drop` (default: 12 credential-shaped suffix/infix patterns), unless `lsp.env.pass` matches
    (default: empty). `PATH` is always kept. `*` wildcard, ASCII case-insensitive.
  - Both keys are `scope: user`, `merge: replace`, `security_locked`; a machine value pins them. A list
    with an invalid pattern falls back to the layer below. Dropped names (never values) go to the log and
    to `:checkhealth`.
- Consequences: TRUST-003 is met. Servers diverge from nvim (F-014). `pass = ["*"]` restores inheritance.
  Env-only fetch tokens need an explicit `pass`.
- Re-evaluate: a server registry (per-server env), a second workspace-acting spawner (namespace), locked
  `set-union` pinning in the loader, RFC-0006 (remote agent environment).
```

## Appendix: probes

Run on 2026-12-01 (macOS, rustup with cargo 1.100.0, Apple clangd 21.0.0, node 26.13.1 through mise, gh).
Each probe copies only the named variables from the caller and reports ok, an exit status or the first
error line. No values are printed.

```sh
# §3 matrix: SET is "", "PATH", "PATH HOME" or "PATH HOME USER LOGNAME SHELL LANG TMPDIR".
args=(); for n in $SET; do args+=("$n=${!n}"); done
env -i "${args[@]}" "$(command -v rust-analyzer)" --version
env -i "${args[@]}" "$(command -v cargo)" metadata --format-version 1 --no-deps --manifest-path p/Cargo.toml
env -i "${args[@]}" "$(command -v rust-analyzer)" analysis-stats --skip-inference p   # "Database loaded"
env -i "${args[@]}" /usr/bin/clangd --check=hello.c                 # "All checks completed, 0 errors"
env -i "${args[@]}" "$(command -v node)" --version                  # a mise shim
env -i rust-analyzer --version                                      # lookup by name, no PATH

# Values that are set are honored.
env -i PATH="$PATH" HOME="$PWD/empty" rust-analyzer --version
env -i PATH="$PATH" RUSTUP_HOME="$PWD/empty" rust-analyzer --version
env -i DEVELOPER_DIR=/nonexistent /usr/bin/clangd --version
env -i PATH="$PATH" HOME="$HOME" ssh-add -l; echo $?                # 2 without SSH_AUTH_SOCK, 0 with it
env -i PATH="$PATH" HOME="$HOME" GH_TOKEN=placeholder gh auth status; echo $?   # 1, names GH_TOKEN
env -i PATH="$PATH" HOME="$HOME" gh auth status; echo $?            # 0 (stored login)
for f in --cfg=userflag "" ; do RUSTFLAGS="$f" cargo check; done    # "Checking p" again under a new flag
CARGO_NET_OFFLINE=true cargo metadata --format-version 1            # resolves deps against the index
```

The pattern probe is `fnmatch.fnmatchcase(name.upper(), pattern)` over the §4 drop set, applied to the four
lists in §4 (only the count for the live environment).
