---
doc: change-workflow
project: ruse
title: "ruse — Change Workflow (Classify → Impact → Plan → Approve → Execute → Verify → Reconcile → Merge)"
summary: >
  The layer above Git Flow for a spec-first, AI-paired project: before an agent starts, the change declares
  its kind and blast radius, and the required documents/verification/approval follow from that kind. A human
  owns Approve and Merge; the AI amplifies Plan and Execute; scripts verify the result independently. This
  documents the single entry point `python3 tools/ruse.py` and its P0 subcommands, the Change Contract
  ($(git rev-parse --git-path ruse/work)/<id>/change.yaml, inside .git), and how classification can only raise risk, never lower it.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - ../contributing/change-paths.md
  - ../contributing/ai-assisted-development.md
  - ../../spec/change-kinds.yaml
  - ../../spec/templates/change.yaml
  - ../../spec/DECISIONS.md
  - spec-validate.md
---

# Change Workflow

Git Flow answers *how code lands*. It does not answer *what kind of change this is, and therefore what
process it needs*. Treating an architecture change and a typo the same way is either too heavy (everything
becomes an RFC) or too dangerous (an AI silently reshapes the architecture through a stream of "small" PRs).
This workflow sits above Git Flow and picks the right process from the change's declared kind.

```
idea / bug / requirement
      ↓
Classify → Impact → Plan → Approve → Execute → Verify → Reconcile → Merge
```

**The division of responsibility is fixed:** the AI may do **Plan** and **Execute**; a human owns **Approve**
and **Merge**; **Verify** is scripts, not a model's assurance. A model saying "tests pass" is not evidence
(see [ai-assisted-development.md](../contributing/ai-assisted-development.md)).

## One command

Contributors remember one command; everything else is behind it.

```bash
python3 tools/ruse.py <command>
```

| Command | What it does |
| --- | --- |
| `change start --issue <id> --kind <k> --area <crate>` | Scaffold `$(git rev-parse --git-path ruse/work)/<id>/` (the Change Contract) |
| `change classify [--base <ref>] [--files ...] [--kind <k>]` | Compute the **minimum** required kind from the diff |
| `impact --from <ID>` / `impact --changed` | What a spec ID or the diff ripples into |
| `context build --issue <id>` / `context check` | Task-scoped context pack for an AI + staleness lock |
| `plan validate [path]` | Check a plan covers every required perspective |
| `verify --changed` / `verify --full` | Run only the checks the diff needs; record real evidence; skip a step that passed on the same inputs (`--no-cache` runs it) |
| `spec validate` / `spec generate` | Reference checker + change-workflow extensions / (P1) generator |
| `pr render` / `pr check` | Generate the PR body / run the merge gate |
| `status` | Show the active change workspace |

## Change kinds (the risk ladder)

The authoritative taxonomy is [spec/change-kinds.yaml](../../spec/change-kinds.yaml) — one fact, one home.
It mirrors the human one-minute guide in [change-paths.md](../contributing/change-paths.md).

| Kind | Risk | Required process |
| --- | --- | --- |
| `docs-editorial` | 0 | direct PR (CI only) |
| `docs-semantic` | 1 | link the spec/Decision ID; PR |
| `build` | 1 | PR; CI stays green; no spec/Decision artifact |
| `implementation` | 2 | Issue + one observable acceptance condition |
| `spec` | 2 | Issue + spec diff (spec lands before/with the first impl PR) |
| `architecture` | 3 | RFC + impact analysis + human approval; Decision when hard to reverse |
| `contract` | 3 | RFC + compatibility/migration + separate review |

**Load-bearing rule:** the classifier may **raise** the required risk above what the author declared; it may
**never lower** it. Declaring `docs-editorial` while touching `spec/ARCHITECTURE.md` **fails**. Declaring
`architecture` for a one-line README change only **warns**. Whether a docs edit is editorial or semantic —
and whether something is "really" an architecture change — stays a human judgment; the tool only forces a
floor when a path is unambiguously high-risk, and hard-fails a hand-edit of a generated file (ENG-DOC-001).
Gate policy is one of those paths (#884): every machine-read `spec/*.yaml` (waivers, ratchet ceilings, the
verify registry, fitness thresholds, perf baselines, the parity census and oracle pins) is at least `spec`,
`spec/architecture.yaml` is `architecture`, the contracts in `spec/contracts/` are `contract`, lint /
toolchain config (`clippy.toml`, `rust-toolchain.toml`) and `scripts/` are `build`, and `tests/` and `fuzz/`
(oracle fixtures included) are `implementation`. Code that implements a stability boundary
(`contract_triggers` in `change-kinds.yaml`: the RJ01/RJS0 record code, `persist/journal.rs` and `persist/journal/`,
`remote/protocol.rs`) only **warns** when the contract leaves the matching `contracts.*` flag unset, because
a refactor of format code need not change the format.

A failed `git diff` (a base ref that is not fetched, a shallow clone) is an error, never "0 changed files"
(#885): `classify`, `verify`, `pr check` and `pr render` stop and say which git command failed.

## The Change Contract

`change start` scaffolds a small, **local** agreement at `$(git rev-parse --git-path ruse/work)/<id>/change.yaml`
(template: [spec/templates/change.yaml](../../spec/templates/change.yaml)). That directory is inside `.git`,
one per worktree, and is never committed — only the final RFC / Decision / PRD change / PR is permanent.
The contract declares the kind, the affected spec IDs (`CAP-*`/`F-*`/`C-*`/`INV-*`/`D-*`), the crates,
whether a stability boundary is crossed, the `allow_paths` / `forbid_paths` blast radius, and the closing
evidence. It is not a prompt — it is the set of permissions and verification conditions the implementer
(human or agent) works within.

> **Where the tooling writes (D-062).** `.ruse/` at a workspace root belongs to the product: it holds only
> committed project configuration (e.g. `.ruse/config.toml`), and ruse never writes local or per-user state
> into a repository. So the ruse repo's development tooling keeps per-change state in
> `$(git rev-parse --git-path ruse/work)/` (inside `.git`, per worktree) and the upstream-source cache in
> `${XDG_CACHE_HOME:-~/.cache}/ruse-dev/` (shared across worktrees; `parity fetch` locks per upstream).
> A checkout that still has the pre-D-062 `.ruse/work/` or `.ruse/cache/` gets it moved to the new
> location by the first `ruse` command run there (it prints each move); an id present in both places
> stops the command until you keep one.

**Set the contract with flags, not by hand.** The contract file sits inside `.git`, where some editors and
sandboxed agents cannot write, so every field an author fills is a command-line flag. You can pass them to
`change start` and amend later with `change set`:

```bash
python3 tools/ruse.py change start --issue 42 --kind implementation --area core --goal "..." \
    --allow crates/core/ --allow docs/design/anchor-store.md --forbid spec/DECISIONS.md \
    --spec-ref C-TRANSACTION --spec-ref INV-TXN --non-goal "no UI change" --rfc RFC-0021 --decision D-062
python3 tools/ruse.py change set --issue 42 --allow tools/              # append to allow_paths
python3 tools/ruse.py change set --issue 42 --replace --allow tools/    # replace allow_paths
```

| Flag | Field |
| --- | --- |
| `--allow PATH` / `--forbid PATH` | `allow_paths` / `forbid_paths` (repeatable) |
| `--spec-ref ID` | `affected.*`, chosen by prefix: `CAP-*` → capabilities, `F-*`/`C-*` → requirements, `INV-*` → invariants, `D-*` → decisions (repeatable) |
| `--non-goal TEXT` | `non_goals` (repeatable) |
| `--rfc ID` / `--decision ID` | `artifacts.rfc` / `artifacts.decision` (scalars) |
| `--persistent-format` / `--protocol` / `--public-api` (and `--no-…`) | `contracts.*`: the change crosses that stability boundary; `pr check` then holds it to kind `contract`. `public_api` means a surface code outside this workspace depends on: the plugin host API and the contracts in `spec/contracts/`. The Rust items of `ruse_core` (types, and traits such as `Clipboard`) are not: the crate is `publish = false`, its one consumer is `apps/tui` in the same workspace, it sits on the `Internal` rung of the promotion ladder, and INV-CONTRACT-FIRST says changing an internal Rust type is not by itself an API change ([../protocols/versioning-and-evolution.md](../protocols/versioning-and-evolution.md), architecture.md §4.1). So #1736 (`Clipboard::set` from `&str` to `&[u8]`) is `public_api: false` and needs no compatibility review |
| `--migration REF` | `artifacts.migration`: where old data's migration is decided (an RFC section, a `D-*`, a PR), or `none`; required by `pr check` when `contracts.persistent_format` is set |
| `--compat-reviewed REF` | `artifacts.compat_reviewed`: where the compatibility review is recorded (an RFC section, a review, a PR); required by `pr check` for kind `contract`, which fails without it (#887) |
| `--kind KIND` / `--goal TEXT` | `kind` / `goal` (`change set` only; `change start` has its own `--kind` / `--goal`) |

List flags **append**, and duplicates are skipped. With `change set --replace`, each list flag you pass
replaces its list, and lists you do not mention are kept. Scalars always replace. `--area` fills
`affected.crates`. It seeds `allow_paths` with `crates/<c>/` **only when `change start` gets no `--allow`**:
explicit `--allow` paths are the whole blast radius, so a docs-only change declared with `--area core`
does not silently allow `crates/core/` (`pr check` fails any file outside `allow_paths`). The template's
comments are preserved. A
field that was hand-edited into a different shape is rewritten through YAML, and a warning says so.

```
$(git rev-parse --git-path ruse/work)/<id>/
├── change.yaml       # the contract
├── plan.md           # Planner output (plan validate checks completeness)
├── context.md        # context build output (what to read)
├── context-lock.json # source hashes → context check detects staleness
├── impact.json       # impact --out record
└── evidence.json     # verify records real command results here
```

### The gate: local preflight vs. the CI gate of record

The work directory is local and uncommitted **on purpose**, and CI never trusts it — a self-reported `evidence.json` cannot be a
merge gate (it is trivially fabricated). So the gate is two-tier:

- **Local `ruse pr check`** — a *preflight*: it reads your local work directory and tells you whether the gate will pass.
  Convenience, not authority.
- **CI `change-policy` job** — the *gate of record* ([`.github/workflows/change-policy.yml`](../../.github/workflows/change-policy.yml)).
  It reads only the author's DECLARED contract from the `ruse-gate:v1` block that `ruse pr render` embeds in
  the PR body, then **re-derives** the observed kind + blast radius from the real diff and relies on the
  re-run verify jobs (`spec-check.yml`) for evidence:
  `ruse pr check --pr-body <body> --base origin/<base>`. Nothing on the contributor's machine is trusted.
  This job does not see those jobs' results, so it records no evidence check of its own; its output names
  the required jobs (`rust`, `spec-validate`) that enforce the evidence instead (#887).

The author declares; CI verifies against the diff. Under-declaring the kind, or straying outside
`allow_paths`, fails in CI regardless of what the local run reported.

## Typical flows

**Typo / editorial docs** — the light path:

```bash
python3 tools/ruse.py change start --issue fix-typo --kind docs-editorial
python3 tools/ruse.py verify --changed
```

**Feature slice / implementation:**

```bash
python3 tools/ruse.py change start --issue 123 --kind implementation --area core --goal "..."
# edit change.yaml: affected IDs, allow_paths
python3 tools/ruse.py context build --issue 123     # what to read (bounded)
python3 tools/ruse.py impact --issue 123 --out "$(git rev-parse --git-path ruse/work)/123/impact.json"
# ... implement within allow_paths ...
python3 tools/ruse.py verify --changed               # records evidence.json
python3 tools/ruse.py pr render --issue 123 > pr.md
python3 tools/ruse.py pr check --issue 123           # the gate
```

**Architecture / contract change** — never "refactor X to Y" straight to an agent. First
`impact --from <ID>` to compute the direct + transitive blast radius, write an **RFC** (status
`proposed` → `provisional` → `accepted` → `implemented`; do not mark `accepted` before a vertical slice
proves it), get human approval, then implement. `pr check` requires the RFC and recorded impact.

## What is automated vs. human

**Scripts (never miss):** changed paths, spec-ID reference resolution, declared-vs-observed kind, generated
file edits, blast-radius escape, missing evidence, dependency direction (P1), public-API/protocol diff (P1).

**Humans (decide meaning):** whether a change is truly architectural, whether a trade-off is sound, whether
to freeze something as a public contract, whether the implementation evidence is sufficient, and final
approval + merge.

## AI roles

Do not let one AI session plan, implement, and self-review — it rationalizes its own decisions. Split the
roles: **Planner** (read-only, writes the plan), **Implementer** (codes within the approved `allow_paths`),
**Reviewer** (fresh context, reports but does not edit), **Verifier** (scripts, not a model), **Human**
(approval, architecture, merge). The tool is model-agnostic; what matters is that the same session does not
own plan + implement + final review.

## Status & roadmap

Implemented (P0): the entry point, `change start`/`classify`, `impact`, `context build`/`check`,
`plan validate`, `verify`, `spec validate` extensions, `pr render`/`check`.

Implemented (P1): `docs check` (anchor / frontmatter / normative-leak hygiene, complementary to
spec-validate) and `arch deps` / `dependency-check` (spec/dependencies.yaml `allowed_layers` placement +
crate dependency-cycle detection; enforces an explicit `crate_layers:` direction map if one is added to
spec/dependencies.yaml; the source rules of spec/architecture.yaml; and RFC-0049 R3's INV exemption rule).
Both are wired into `verify`.

`verify` caches passes (#2783, `tools/rusekit/verify/cache.py`). A step's key hashes:

- every tracked and untracked-not-ignored file of the worktree as it is on disk (bytes, kind, executable bit,
  tracked or not), plus every ignored `.rs` file that `apps/tui/tests/no_stray_scratch_dirs.rs` reads (its walk
  skips `target` and dot directories), minus the step's `cache_exclude` globs in `spec/verification.yaml`; a
  `.rs` file is never excluded, and a path not listed means a rerun, never a skip;
- the step's command;
- the versions of the tools it runs: `rustc -vV`, `cargo -vV` (under a `+toolchain` the command names) and
  `python3 --version` for a cargo step, `cargo deny --version`, `actionlint -version`, and the interpreter and
  PyYAML for a Python step; for a cargo step also `$CARGO_HOME/config{,.toml}` and `.cargo/config{,.toml}` in
  the root and every directory above it;
- the step's environment, which is all a step sees (#2789, `tools/rusekit/verify/stepenv.py`): `verify` builds it
  from its own environment, keeping only the names and `*` prefixes in `step_env.pass` of `spec/verification.yaml`
  and the step's `env_extra`; `GIT_*` never passes, and `PATH` loses its leading entries equal to
  `git --exec-path` (git prepends one for a hook), and is otherwise keyed as a string, so two shells whose `PATH`
  differs (an agent harness adds a per-session directory holding its own `rm`) do not share passes. The key holds the whole built environment except `step_env.unkeyed`
  (`CARGO_BUILD_JOBS`, `CARGO_TERM_*`: speed and output only). The tool probes run in it too. So a pre-push hook
  and a manual run build the same environment and share passes, whether git is git's own binary or macOS's
  `/usr/bin/git` xcrun shim (its `SDKROOT`, `CPATH` and `LIBRARY_PATH` are not passed), and a variable a step
  might read but the list leaves out (`TERM`, `TMUX`, `SSH_*`, `DISPLAY`, `NO_COLOR`, `CC`, `CFLAGS`,
  `XDG_CONFIG_HOME`, `LC_TERMINAL`, `MISE_*`, …) cannot change a result the key does not see: steps run as on a CI runner, which sets none
  of them. A step that needs another variable gets it in a reviewed change to `spec/verification.yaml`: add it
  to `step_env.pass` (every step) or to that step's `env_extra`; a `pass` name that changes neither pass nor
  fail may also go in `step_env.unkeyed` (it covers `pass` names only);
- HEAD, for a `cache_head` step. A `no_cache` step always runs.

The machine's own state is not keyed: tool versions behind `PATH` beyond the probed toolchain (`git`, `sh`,
`cc`, `perl`, …), git's, the shell's and the SDK's config, and anything else a test reads at run time, which is
an open set no probe list closes. What the build reads outside the tree is closed only as far as cargo tracks
it: cargo's dep-info names only registry sources, which `Cargo.lock` pins, and the probed toolchain, but the C
compiler and the SDK the cc-built crates (the tree-sitter grammars) compile against are machine state, and
dep-info does not track them either. Machine state is bounded by
`cache_ttl_hours` in `spec/verification.yaml` (24): a pass that old is a miss, never a hit. After changing the
machine (a git, Xcode or shell config update), run `verify --no-cache`. Local `verify` is a pre-flight check; CI,
which never uses the cache, is the authority.

Only a pass is stored, under `$(git rev-parse --git-common-dir)/ruse/verify-cache/`, shared by every worktree, and
only when the step's key is the same after the run as before it (an edit made and reverted while one step runs is
not seen). A skipped step prints `cached (passed at <commit>, <age> ago)` (`<commit>+dirty` when the tree differed
from it) and its evidence record says `"cached": true` with the original duration and `cached_age_s`. Entries
past 30 days are deleted; the TTL is enforced at lookup, since every worktree shares the directory and its
registry may set another TTL. `--no-cache` runs every step (and still
stores the passes). CI never uses the cache.

`verify` fails safe (#888): a missing or malformed `spec/verification.yaml` fails it, a step the diff needs
whose tool (`cargo`) is missing fails it instead of being skipped, and a changed file no scope rule
recognises selects every scope. `arch deps` fails without PyYAML, its policy files or `cargo metadata`.

Deferred (P1+, reported as "not built yet" by `verify`): `public-api-diff` and `protocol-compat` (need a
git baseline and a real protocol surface; until then a `contract` change attests its review with
`--compat-reviewed`), and the `spec generate`
derived-artifact generator (tracked by D-022). These raise the floor of what `verify --full` and `pr check`
can enforce as the reference implementation grows.
