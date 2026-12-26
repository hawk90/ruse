# CI/CD Workflows

Implements [`docs/operations/ci-cd-and-release.md`](../../docs/operations/ci-cd-and-release.md). CI and CD
are separate; the release artifact is built once and reused by all channels; rollback re-publishes a prior
verified artifact.

| Workflow | Trigger | Purpose | Required check |
| --- | --- | --- | --- |
| [`spec-check.yml`](spec-check.yml) | PR / push | `spec validate`, docs hygiene, `gov check` (waivers, ratchet, parity corpus, perf baselines…), toolchain unit tests, **actionlint** over these workflows | `spec-validate` |
| [`change-policy.yml`](change-policy.yml) | PR | merge gate: re-derives change kind + blast radius from the diff vs the `ruse-gate:v1` block in the PR body (`dependabot[bot]` / `renovate[bot]` are auto-declared) | `gate` |
| [`ci.yml`](ci.yml) | PR / push / weekly / manual | Rust: fmt · clippy `-D warnings` · test · `arch deps`; heavy steps self-skip on PRs with no Rust-relevant change. `rust-macos` (advisory) repeats clippy + test on macOS. `rust-release` (advisory — push to `main`, weekly, `workflow_dispatch`, and PRs with a Rust-relevant change, #2265) runs `cargo test --workspace --release`, the profile shipped binaries use (#899) | `rust` |
| [`security.yml`](security.yml) | PR / push / weekly | `rustsec` advisory scan (PRs only when a Cargo manifest changed); CodeQL + secret scanning live in repo settings | — |
| [`labels.yml`](labels.yml) | push to `main` changing [`.github/labels.yml`](../labels.yml) / manual | applies the label file (creates, updates color/description; never deletes unlisted labels) | — |
| [`issue-titles.yml`](issue-titles.yml) | weekly / manual | `tools/lint-issue-titles.py` over the open issues: each title is `type(scope): description` with a §8 type ([github-workflow.md §1](../../docs/operations/github-workflow.md)); a failure files an issue through `scheduled-failure.yml` | — |
| [`perf.yml`](perf.yml) | nightly / manual | benches vs `spec/perf-baseline.yaml`; trend + warn only, never fails on regressions (D-019) | — |
| [`fuzz.yml`](fuzz.yml) | weekly / manual (**never on PRs**) | the deep tier (#920): the test suite with proptests at 16x cases (new regression lines uploaded on failure), and each cargo-fuzz target in `fuzz/` for 15 minutes on nightly (crash inputs uploaded) | — |
| [`oracle.yml`](oracle.yml) | weekly / manual / PRs changing it or `tools/parity/install_pin.py` | the oracle recapture (#904): installs the nvim and Emacs pinned in `spec/parity/upstreams.yaml` (URL + sha256), runs each oracle's `--selftest` and `--generate`, and fails when a recaptured corpus differs from the committed one (the diff is uploaded) | — |
| [`scheduled-failure.yml`](scheduled-failure.yml) | a run of `ci` / `fuzz` / `issue-titles` / `oracle` / `perf` / `security` completes (`workflow_run`) / manual test | when a **scheduled** run fails, opens one tracking issue per workflow or comments on the open one; the next successful scheduled run closes it (#1358). `issues: write` is granted to its one job, not the workflow. A new scheduled workflow must join its `workflows:` list | — |
| [`release.yml`](release.yml) | tag `v*` | **placeholder that fails on purpose** (#887) — build-once release (binaries + SHA256SUMS + SBOM + provenance) not implemented yet | — |

Required checks are produced by the PR's own copy of these workflows (`pull_request`). PRs changing
`.github/workflows/**`, `.github/actions/**` or the gate's code/policy (the path list is in
[`AGENTS.md`](../../AGENTS.md) "Change rules") are merged by the maintainer only; Renovate's automerge excludes
them (`renovate.json`, group "ci definitions"). `gate` is pinned to GitHub Actions (app 15368) like `rust` and
`spec-validate`.

Not yet as workflows (planned — see the ci-cd doc): `ci-full` (3-OS/integration/benchmarks), `compatibility`
(parity/plugin/protocol fixtures), `nightly` (WSL/tmux/SSH matrix, soak, fault-injection); fuzzing runs weekly
in `fuzz.yml`.

Notes:
- **Security (ci-cd §11):** every `uses:` is pinned by commit SHA with a `# vN` comment (Renovate's
  `github-actions` manager bumps both; `renovate.json`, `helpers:pinGitHubActionDigests`); least-privilege
  `GITHUB_TOKEN`, block deploy secrets on fork PRs, never feed untrusted PR/issue text into an agent step
  wired to shell/deploy.
- **Gotcha:** GitHub `${{ … }}` expressions are invalid inside YAML flow mappings `{ }` — use block style.
- Merge gates to add as the repo matures: parity fixtures (§3), plugin-compat (§4), protocol fixtures (§5),
  performance budgets (§10).
- **Gotcha:** `hashFiles()` is only valid in step-level fields, not a job-level `if:` — the whole run fails
  before any step. `actionlint` in `spec-check` now catches this class.
- **Toolchain:** `actions-rust-lang/setup-rust-toolchain` is used WITHOUT a `toolchain:` input so it reads the
  repo's `rust-toolchain.toml` — local rustup and CI then run the same pinned version. Pass `cache: false`
  (Swatinem/rust-cache is the cache) and `build-warnings: allow` (the action defaults to `deny`).
