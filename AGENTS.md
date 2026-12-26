# AGENTS.md — working notes for coding agents

Tool-agnostic. Rules here are operational shortcuts; the normative sources are `spec/` (state, YAML) and
`docs/` (prose). When this file disagrees with them, they win — fix this file.

## Orientation

- Spec-first Rust TUI editor targeting Vim/Neovim/Emacs parity. Workspace: `crates/core` (kernel: document,
  transaction, undo, anchors, registers, editing grammar) and `apps/tui` (the `ruse` binary: input engines,
  rendering, terminal, LSP, remote).
- Process: [CONTRIBUTING.md](CONTRIBUTING.md) → [docs/operations/development-model.md](docs/operations/development-model.md).
  AI policy: [docs/contributing/ai-assisted-development.md](docs/contributing/ai-assisted-development.md).
- `spec/CONTEXT.md` is a hand-maintained digest and can lag; trust
  `spec/PRD.yaml`, `spec/capabilities.yaml`, `spec/phases.yaml`, `spec/DECISIONS.md` over it.
- Releases: GitHub Milestones are named by release version and mirror `spec/phases.yaml` one-way (D-037, D-059);
  unmarked intermediate versions between phases size the releases (D-060).
- Long-horizon design requirements (DR-*): status lives in `spec/design-requirements.yaml` (rules:
  [docs/architecture/design-requirements-registry.md](docs/architecture/design-requirements-registry.md)); `docs/architecture/design-requirements.md` is narrative only.
- Invariants: [docs/invariants/reference-invariants.md](docs/invariants/reference-invariants.md).
  Anti-patterns: [docs/anti-patterns/anti-patterns.md](docs/anti-patterns/anti-patterns.md).

## Verify before pushing

```sh
python3 tools/spec-validate.py
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 tools/ruse.py verify --full                     # what pre-push (lefthook) runs; the same steps as CI
```

`verify` skips a step that passed on the same inputs and prints `cached (passed at <commit>, <age> ago)`;
`--no-cache` runs every step (#2783, key in `tools/rusekit/verify/cache.py`). Machine state is not keyed, only
bounded by `cache_ttl_hours` (24 h): after changing tools or their config, run `--no-cache`. A step sees only the
variables `step_env` in `spec/verification.yaml` lists, never `GIT_*`; a test that needs another adds it there
(#2789).

`python3 tools/ruse.py --help` lists the rest (classify, impact, pr check, bench, gov check).

## Change rules

- Squash-merge only. Branch `feat|fix|spec|rfc|spike/<issue>-<name>`; commit/PR-title type from
  `spec rfc feat fix refactor test bench docs build chore` (enforced by `tools/lint-commit-msg.py`).
- Fix the rule, not the reproducer: find every site of the rule, name the invariant and enforce it or file
  its enforcement, test where the bug lives, and show a mutant the test kills
  ([docs/contributing/ai-assisted-development.md](docs/contributing/ai-assisted-development.md), #2462).
- Agent-run work ([§ How agent work is run](docs/contributing/ai-assisted-development.md#how-agent-work-is-run), #2501):
  briefs state the rule and its scope, and the author lists every site (fenced files included) before editing;
  a low-rated or untested correctness finding gets a probe before READY, a deferral an issue (current or next
  milestone) and a PR-body line; at most 2 agents run cargo build/test at once (`CARGO_BUILD_JOBS`,
  `RUST_TEST_THREADS` ≤ ncpu/2), and each fix round runs the affected suites; each review round is logged in
  the PR body.
- One feature per PR. Design-first for anything touching scope or a hard-to-reverse boundary: RFC +
  `D-*` record in `spec/DECISIONS.md`, landing before or with the first implementation PR.
- A user-visible feature updates `spec/PRD.yaml`, `spec/capabilities.yaml`, and `spec/config-schema.yaml`
  in the same PR when they are affected — not only the design doc. Drift here has bitten before.
- New crate → D-034 policy + `spec/dependencies.yaml` entry first.
- Merge-gate paths: never merge (or `--admin`) a PR whose diff touches `.github/workflows/**`, `.github/actions/**`,
  `.github/CODEOWNERS`, `renovate.json`, `spec/change-kinds.yaml`, `tools/ruse.py`, `tools/rusekit/__init__.py`,
  `tools/rusekit/change/**` or `tools/rusekit/{repo,contract,model,render}.py`; a PR's own workflows produce its
  required checks, so these go to the maintainer (#1922). Renovate does not automerge them either.
- `rust-macos` is not required. Wait for it before merging only when the diff touches a platform-sensitive path
  (`src/platform/**`, the scheduler's waker in `src/sched`, `src/vterm/buffer`, `src/persist/**`, `lsp/process.rs`,
  `remote/transport.rs`, the PTY/suspend/agent-client integration tests (the `lifecycle`, `terminal`, `vterm` and
  `remote` test areas), the shell-spawning tests `session/resource_bounds.rs` and `cmdline/shell_options.rs`,
  `.github/`); the exact list is in
  [docs/operations/github-workflow.md](docs/operations/github-workflow.md) §6. A `cancelled` job is never a pass:
  either the branch moved (`cancel-in-progress`; a newer run exists on the branch) or no macOS runner was acquired
  (no runner name, no steps, annotation "The job was not acquired by Runner", ends ~15 min after it was queued).
  Re-run the second (`gh run rerun <run-id> --job <job-id>`).
- `rust-release` (the release-profile suite) is not required either; it runs on every Rust-relevant PR, and a
  merge waits for it to pass unless the same failure is already on `main` (github-workflow.md §6, #2265).
- A red `security.yml` on `main` does not block merges (it is diff-independent: new advisories land in the
  database); the advisory fix merges next, ahead of the queue.
- Docs are written in English and structured for agents to parse, whatever language the chat is in.

## Architecture boundaries to preserve

- Input → semantic `Command` → editor. Input engines (`vim`, `emacs`, `cmdline`, `repeat`) produce
  commands; they never mutate the document directly.
- All document mutation goes through transactions (revision + origin); Document never depends on View.
- Folds are frontend-only state.

## Testing and parity

- Behavior parity is checked against real Neovim/Emacs via oracle fixtures; when fixing a divergence,
  capture the oracle ground truth first, then fix (see `tests/parity/` and `tools/parity/`). New nvim
  fixture inputs go to `tools/parity/fixtures/nvim/i<issue>.jsonl`, not `oracle.py` (rule atop `oracle.py`).
  Oracle versions are pinned in `spec/parity/upstreams.yaml`; the nvim pin follows the latest nvim release
  (D-088). nvim is evidence, not authority: a repin is its own reviewed change, and each behaviour group it
  changes is judged and either adopted (a known divergence until fixed) or recorded as a deviation. If
  `oracle.py` refuses the local nvim as off its pin (PATH ahead of or behind it), run
  `python3 tools/parity/install_pin.py neovim --install`: the pinned release goes beside it and the oracle
  tools use it.
- Property tests guard core invariants; a proptest regression file is evidence — commit it.
- Platform hazard: `forkpty` signatures differ between macOS and Linux; clippy-clean on one is not proof for
  the other — check CI on both.
