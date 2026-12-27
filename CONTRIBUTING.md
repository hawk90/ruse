# Contributing to ruse

ruse is a **spec-first** Rust TUI editor: the design (`spec/`, `docs/`) is the source of truth; code is a
reference implementation that proves it. Read [`spec/CONTEXT.md`](spec/CONTEXT.md) first. The dev process is
[`docs/operations/development-model.md`](docs/operations/development-model.md) (Spec-Gated Iterative
Development); GitHub mechanics (labels/milestones/settings) are in
[`github-workflow.md`](docs/operations/github-workflow.md); completion is
[`definition-of-done.md`](docs/operations/definition-of-done.md).

**New here?** Start at the [contributor hub](docs/contributing/README.md) — it routes you by persona and by
change type ([which process is my change?](docs/contributing/change-paths.md)). AI-assisted work is welcome
and tool-agnostic: [ai-assisted-development.md](docs/contributing/ai-assisted-development.md). Be kind:
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). Getting help: [SUPPORT.md](SUPPORT.md).

## Workflow (idea → merge)

1. **Idea.** Open a **[Discussion](https://github.com/hawk90/ruse/discussions)** (question / half-formed idea) or a **Feature/Bug issue** (actionable).
   Promote a Discussion to an issue once it is concrete. See "Discussions vs Issues" in the workflow doc.
2. **Clarifying.** The issue title is `type(scope): description` (the template prefills the type); a maintainer
   sets the release milestone. Titles carry *no* metadata beyond that prefix, and labels are few: see
   [github-workflow.md §1](docs/operations/github-workflow.md#1-labels-nature--only-what-has-a-reader-and-no-other-home).
3. **Decide if PRD/design is needed.** If the change touches product scope or a hard-to-reverse boundary,
   it needs a spec update *before* code: update [`spec/PRD.yaml`](spec/PRD.yaml) (product) and/or open an
   **RFC** (an `rfc(scope):` issue). Small, obvious changes skip straight to Ready.
4. **Ready.** Issue has clear acceptance criteria and required spec in place → Status **Ready**.
5. **Draft PR early.** Branch, push, open a **Draft PR** that references the issue with `Closes #NN`.
   Draft-early makes CI and discussion visible from the start.
6. **CI.** Required checks must pass (below).
7. **Review.** At least one review pass (code **and** spec consistency, boundaries, test evidence, doc
   drift, compatibility, perf assumptions). Required approvals are **0 for now** (solo-friendly).
8. **Proven.** Record the completion **evidence** (test/benchmark/demo/dogfood — see
   [definition-of-done.md](docs/operations/definition-of-done.md)); "compiles" is not Done.
9. **Squash-merge.** Merge with squash only (the repository allows nothing else). `Closes #NN` closes the
   issue, which advances its release milestone.
10. **Release notes.** Merged PRs under a milestone feed the release notes for that milestone.

### Design changes (extra loop)

An RFC (`rfc(scope):` issue) → decide → **update the spec**: record the choice in
[`spec/DECISIONS.md`](spec/DECISIONS.md) (a `D-*` record; add/refresh an RFC under
[`spec/templates/rfc.md`](spec/templates/rfc.md) when hard to reverse) **and** the affected spec file
(PRD / POLICY / capabilities / dependencies) → **split** the work into implementation issues → PRs.
Spec lands before or with the first implementation PR, never after.

## Branches

- `feat/<issue>-<name>` — product/platform capability (a Slice)
- `fix/<issue>-<name>` — bug fix
- `spec/<issue>-<name>` — normative spec change
- `rfc/<issue>-<name>` — architectural proposal
- `spike/<issue>-<name>` — time-boxed experiment

Short-lived; squash-merge only (the PR title is the durable changelog); delete the branch after merge.
Commit/PR-title types: `spec rfc feat fix refactor test bench docs build chore` (see
[github-workflow.md](docs/operations/github-workflow.md) §8).

## Keep PRs small

Draft early, keep the diff reviewable. **Split** a PR when it mixes any of:

- more than one product feature,
- architecture change **and** a persistence/protocol format change,
- a **new dependency** **and** a large change,
- large **generated** diff (codegen, lockfile churn) mixed with hand-written logic.

Land the split pieces behind a parent tracking issue (see issue dependencies in the workflow doc).

New files follow the [module layout and test-file conventions](docs/contributing/module-layout.md)
(`x/mod.rs` for a module with children; unit tests inline, in `tests.rs`, or in a `tests/` hub; integration
tests in `tests/<area>.rs` + `tests/<area>/`).

## Required checks

This is the full list (the README and the [quickstart](docs/contributing/quickstart.md) link here;
`AGENTS.md` § Verify before pushing repeats it for agents). Every PR:

```
python3 tools/spec-validate.py        # doc-system integrity — always
```

When a Rust-relevant path changes (the `detect` step in `.github/workflows/ci.yml`: `crates/`, `apps/`, `tests/`, `fuzz/`,
the Cargo files, `.cargo/`, the toolchain and lint configs, `deny.toml`, `ci.yml`, `spec/architecture.yaml`,
`spec/dependencies.yaml`), also:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Before pushing, run every CI step that has a local counterpart at once (the Lefthook pre-push hook runs the same command):

```
python3 tools/ruse.py verify --full
```

A step that already passed on the same inputs is not run again: it prints `cached (passed at <commit>, <age> ago)`,
with `<commit>+dirty` when the tree differed from that commit. The inputs are the worktree's tracked and untracked
files as on disk (and ignored `.rs` files a Rust test reads), minus each step's `cache_exclude` globs in
[`spec/verification.yaml`](spec/verification.yaml) (never a `.rs` file); the step's command; the versions of
the tools it runs, cargo's config files and, for cargo steps, `python3`; and the step's environment. A step does
not inherit yours: `verify` passes only the variables `step_env` in `spec/verification.yaml` lists (and the
step's `env_extra`), never `GIT_*`, with git's hook `PATH` prefix dropped, and keys exactly that, so a push and a
manual run share passes (#2783, #2789, `tools/rusekit/verify/stepenv.py`). A step that needs another variable
gets it by adding the name to `step_env.pass` or the step's `env_extra` in a reviewed change. The machine's own
state (tool versions behind `PATH` beyond the probed toolchain, git's, the shell's and the SDK's config) is not
keyed; a pass older than `cache_ttl_hours` (24) is not reused, and after changing the machine run with
`--no-cache`. `--no-cache` runs every
step; `--list` shows which would be cached. CI never uses the cache.

CI enforces these; run them locally before pushing. Development uses the toolchain pinned in
`rust-toolchain.toml`; the workspace must also build on its declared minimum, `rust-version` in `Cargo.toml`
(the `msrv` step of `python3 tools/ruse.py verify --full` checks it). Raise the minimum only in the PR that
needs a newer feature, and say which one. Branch protection on `main` requires the `gate`, `rust` and
`spec-validate` checks and requires the branch to be up to date with `main`, so rebase (or merge `main`) before
the last push. The repository allows squash merges only and deletes the head branch on merge. There is no merge
queue: GitHub offers it only to organization-owned repositories, and ruse is under a personal account.

## Git hooks (Lefthook)

Local enforcement mirrors CI so mistakes fail fast. Install once per clone:

```
brew install lefthook   # or your package manager
lefthook install
```

Then: **commit-msg** validates the subject against the type set above
([`tools/lint-commit-msg.py`](tools/lint-commit-msg.py)); **pre-commit** runs `spec-validate` + `docs check`
(and, when `*.rs` is staged, `cargo fmt --all`, re-staging the result); **pre-push** runs `ruse verify --full`. Config:
[`lefthook.yml`](lefthook.yml). Hooks are a convenience — CI remains the enforcement of record.

## New dependency?

Follow the dependency policy — do not add a crate ad hoc:

1. Read **D-034** in [`spec/DECISIONS.md`](spec/DECISIONS.md) (own semantics, wrap by default, tiers 0–4,
   budget by cost type; never hand-roll crypto/unicode/escape-parsing/SSH).
2. Add the entry to [`spec/dependencies.yaml`](spec/dependencies.yaml) with `allowed_layers`.
3. Fill the **"New dependency?"** section of the PR template (tier, usage, exit strategy, exposure).

## Security

Do **not** open a public issue for a vulnerability. See [`SECURITY.md`](SECURITY.md).
