---
doc: github-workflow
project: ruse
title: "ruse — GitHub Operating Model"
summary: >
  How ruse represents the Spec-Gated Iterative Development model on GitHub: the load-bearing principle
  (Label = nature, Milestone = release, issue open/closed = state), a small label set synced from
  .github/labels.yml in which every label has a reader, milestones named by release version, no maintained Project field structure, issue
  dependencies, Discussions-vs-Issues, automation, and branch/PR/commit conventions. The process definitions are
  canonical in development-model.md; this is the GitHub mechanics.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - development-model.md
  - definition-of-done.md
  - ci-cd-and-release.md
  - ../../CONTRIBUTING.md
---

# ruse — GitHub Operating Model

> **Load-bearing principle:** **Label = *nature* · Milestone = *release*.** Never mix the two; never stuff
> metadata into issue **titles** beyond the conventional type prefix.

The **process** (work-item types, Status meanings, stage gates, DoD) is defined once in
[development-model.md](development-model.md) — this doc only maps it onto GitHub. Labels are single-homed in
[`.github/labels.yml`](../../.github/labels.yml). The [`labels`](../../.github/workflows/labels.yml) workflow
applies that file on every push to `main` that changes it (and on manual dispatch): it creates missing labels and
updates colors and descriptions, and it never deletes a label the file does not list. Add or change a label in the
file, not in the UI.

## 1. Labels (nature) — only what has a reader and no other home

Two rules decide whether a label exists:

1. **A label has a reader.** Something uses it: a template or workflow that sets it, or a query someone runs.
   [`.github/labels.yml`](../../.github/labels.yml) names that reader beside each label. A label nothing reads
   is not kept "in case": it drifts unapplied and makes every other label less trustworthy.
2. **A label repeats no fact that has another home.** Type and area are the issue title's `type(scope):` (§8);
   the release is the milestone (§3); state is open/closed (§2); feature and requirement status is `spec/`.
   Two homes for one fact disagree within weeks: before this rule (2026-12-25), 403 of 487 open issues had no
   `type/*` label, and `bug` and `type/bug` split one type between them.

   One exception: `bug` stays beside the title's `fix(`, because GitHub's title search matches words anywhere
   in the title (`in:title fix` finds "a fix for …" too) and cannot select a prefix, so "the open bugs" has no
   other exact query. A title-derived label would remove the second home (#2774).

| Label | Reader |
| --- | --- |
| `bug` | the bug and performance templates; `scheduled-failure.yml` once #2773 lands; the `label:bug` query |
| `needs/decision` | the maintainer's decisions queue, `label:needs/decision` |
| `needs/design` | the design template; `label:needs/design`, issues not yet Ready |
| `dependencies` | Renovate (`renovate.json`) and Dependabot |
| `source/<audit>` | one audit's follow-through (`label:source/audit-2026-12`); deleted once its issues close |
| `area/*` | none: set on PRs by the path labeler until #2773 removes it |

A `source/*` label records where a batch of issues came from, for that batch's follow-through only; it lives
until the batch is closed. A new label needs its reader first, in the same change to `labels.yml`.

**Issue titles** follow the commit-subject rule of §8 — `type(scope): description` with a type from the §8
table — without the 72-character cap. The issue templates prefill the type;
[`tools/lint-issue-titles.py`](../../tools/lint-issue-titles.py) checks every open issue (it reads GitHub,
not the diff, so it is run after filing, not by `verify`). Close a duplicate or rejected issue with GitHub's
close reason (*duplicate*, *not planned*), not a label.

**Not labels:** `type/*`, `area/*`, `impact/*`, `priority/*`, `status/*`, `size/*`, `target/*`, `parity`. A
label retired by this rule stays on the issues and PRs it was applied to and is not applied again; a retired label
that was never applied is deleted. `scheduled-failure.yml` still applies `type/bug`, `area/infra` and
`impact/reliability` until #2773 points it at `bug`, so none of those is deleted before then.

## 2. State and Projects

There is no maintained GitHub Project and no Project field structure. State lives in three places:

- **Release:** the issue's milestone (§3).
- **Open / closed:** an issue closes when the PR that names it with `Closes #NN` squash-merges.
- **Spec state:** feature and requirement status lives in `spec/` (`PRD.yaml`, `capabilities.yaml`,
  `design-requirements.yaml`), checked by `spec-validate`, not in GitHub fields.

The work-item Status names in development-model.md (`Inbox` … `Done`) describe the process; they are not tracked
as a field.

## 3. Milestones = releases (not sprints)

Milestones are named by release version (`v0.1.0`, ...) and mirror `spec/phases.yaml` one-way through
`ruse phase sync` (D-037, D-059). The phase goal is the exit condition. A milestone answers "which release",
not "which feature" (the title's scope says that, §1).

Intermediate version milestones between phases (`v0.1.1`, ...) keep each release a plannable size (D-060). They
are created by hand, carry no `ruse-phase` marker, and hold issues only; `spec/phases.yaml` still owns features.

Intermediate milestones get renumbered, so a live doc names unshipped work by its issue (`slice 4 (#2765)`), never
by a milestone version; shipped history and dated records keep the version they were written with. Renumbered on
2026-12-25 (old → new): v0.2.18 → v0.2.22, v0.2.19 → v0.2.23, v0.2.20 → v0.2.24, v0.2.21 → v0.2.25,
v0.2.22 → v0.2.26, v0.2.23 → v0.2.20, v0.2.24 → v0.2.21; v0.2.18 and v0.2.19 are new.

## 4. Issue dependencies

A **Slice** is the smallest mergeable behavior; a big Capability is a **parent** issue with a tasklist of
Slices (or GitHub native issue dependencies):

```md
### feat(remote): Remote Workspace MVP  (parent)
- [ ] #NN Agent bootstrap
- [ ] #NN Handshake
- [ ] #NN Filesystem
- [ ] #NN Watcher / Search / PTY / Reconnect / LSP host
```

Tasks attach to a Slice (checklist inside it), never as standalone roadmap items (development-model.md).

## 5. Discussions vs Issues

- **[Discussions](https://github.com/hawk90/ruse/discussions)** — questions (Q&A), half-formed ideas (Ideas),
  "should we…", open design chatter.
- **Issues** — anything **actionable**: reproducible bug, approved Capability/Slice, approved RFC/Spike.
- **Promote** a Discussion to an Issue once concrete (scope + acceptance evidence known).

The repository Wiki is disabled (D-035).

## 6. Repository settings

- Squash merge only (merge commits and rebase merges are off); the head branch is deleted on merge.
- Branch protection on `main` requires the `gate`, `rust` and `spec-validate` checks and requires the branch to be
  up to date with `main`. There is no merge queue: GitHub offers it only to organization-owned repositories
  (see [ci-cd-and-release.md](ci-cd-and-release.md) §13).
- All three required checks are pinned to the GitHub Actions app (app 15368). Under `pull_request` they are produced
  by the PR's own copy of the workflows, so a PR whose diff touches `.github/workflows/**`, `.github/actions/**`,
  `.github/CODEOWNERS`, `renovate.json`, `spec/change-kinds.yaml`, `tools/ruse.py`, `tools/rusekit/__init__.py`,
  `tools/rusekit/change/**` or `tools/rusekit/{repo,contract,model,render}.py` is merged by the maintainer, never
  by an agent or other automation (#1922). Renovate's automerge excludes these paths (`renovate.json`, group
  "ci definitions").
- `rust-macos` (`cargo test --workspace` on `macos-latest`) is **not** a required check (maintainer decision
  2026-12-01, #2037). A merge waits for it only when the diff touches a platform-sensitive path:
  `apps/tui/src/pty.rs`, `apps/tui/src/pty/**`, `apps/tui/src/signals.rs`, `apps/tui/src/child.rs`,
  `apps/tui/src/child/**` (the spawn policy and the reaper, #2470), `apps/tui/src/sched.rs`,
  `apps/tui/src/sched/**` (the Unix waker, a self-sent `SIGWINCH`; #2220 was macOS-only, #2264),
  `apps/tui/src/terminal/**`, `apps/tui/src/term_buffer*`, `apps/tui/src/persist/**`, `apps/tui/src/clipboard.rs`,
  `apps/tui/src/shell.rs`, `apps/tui/src/shell/**`, `apps/tui/src/lsp/process.rs`, `apps/tui/src/remote/transport.rs`,
  the PTY, suspend and agent-client integration tests under `apps/tui/tests/`, the shell-spawning integration tests
  `apps/tui/tests/resource_bounds.rs` (it interrupts a running `:{range}!` filter) and
  `apps/tui/tests/shell_options.rs` (`:!`, `:r !`, `:w !`, `:terminal`), or `.github/**`. Every other PR
  relies on the local pre-push `verify --full` (the full suite on the maintainer's macOS machine) and on `main`'s
  own `rust-macos` runs as the backstop.
- A `cancelled` `rust-macos` job is not a pass, and has one of two causes. Tell them apart on the job page or with
  `gh api repos/{owner}/{repo}/actions/jobs/<job-id>` (`runner_name`, `steps`, `created_at`, `started_at`) and the
  job's annotations:
  - **The branch moved:** the workflow's `concurrency: cancel-in-progress` stopped it after a push or an "update
    branch". It has a runner and steps, and a newer run exists for the same branch. Wait for the run on the new head.
    (v0.2.10-v0.2.11: these ended 0-12 min after they started, inside `cargo test` or before any step.)
  - **No runner was acquired:** `runner_name` is empty, there are no steps, `started_at` equals `created_at` (the
    queue time), and the annotation reads "The job was not acquired by Runner of type hosted even after multiple
    attempts". It ends about 15 min after it was queued (v0.2.12: #2137, #2146, #2148, each 15 min 1 s). Whether
    `timeout-minutes` or GitHub's own acquisition limit ended it is not known, so do not assume the timeout counts
    only from a runner's start. Re-run the job (`gh run rerun <run-id> --job <job-id>`); for a platform-sensitive
    PR, wait for the re-run to pass before merging.

  `timeout-minutes` stays at 15 (the longest passing run took 12 min 52 s).
- `rust-release` (`cargo test --workspace --release`) is **not** a required check either. It runs on push to
  `main`, weekly, on demand, and on every PR whose diff the `rust` job finds Rust-relevant (#2265). A merge of
  such a PR waits for it to pass, because neither `rust` nor the local `verify --full` builds the release
  profile: from #2216 to #2262 a debug-only test kept `main` red on it while every PR was green. If the same
  failure is already on `main`, it does not hold the PR back; the fix merges next, as for `security.yml` below.
  A `cancelled` run is read as for `rust-macos` above.
- A red `security` workflow (`security.yml`, the rustsec `advisory` job) on `main` does not block merges: it is
  diff-independent, since a new advisory in the database turns it red with no change in the repository (2026-12-07
  09:31-11:45 UTC, 11 merges, until #2130). Instead the advisory fix merges next, ahead of the queue.

## 7. Automation

- Path-based `area/*` labels on PRs via [`.github/labeler.yml`](../../.github/labeler.yml): retired by §1 (a
  PR's area is its title scope) and removed with the workflow (#2773).
- Labels synced from [`.github/labels.yml`](../../.github/labels.yml) by the `labels` workflow (never deletes).
- Release notes: [`.github/release.yml`](../../.github/release.yml) lists every merged PR in one group. It cannot
  group by title type and no label carries a PR's type, so the squash-merge title (`type(scope): …`) is what
  tells a reader the kind of change.

> "Proven" is a human/CI transition (evidence obtained), not an automated one — a PR merges only after its
> Evidence is recorded (definition-of-done.md).

## 8. Branches · PRs · Commits

**Branches** (short-lived; `main` always validation-green): `feat/<issue>-<name>` · `fix/<issue>-<name>` ·
`spec/<issue>-<name>` · `rfc/<issue>-<name>` · `spike/<issue>-<name>`.

**One PR = one kind of change**: a spec change · an RFC/decision · a spike result · a vertical Slice · a bug
fix · a mechanical refactor. Never combine a spec change + big refactor + new feature. **Squash-merge**; the
PR title is the durable changelog entry. PR checklist = [definition-of-done.md](definition-of-done.md).

**Commit / PR-title types** (Conventional-ish, ruse subset):

| Type | Meaning |
| --- | --- |
| `spec` | normative state change (spec/) |
| `rfc` | architectural proposal / RFC |
| `feat` | product/platform capability |
| `fix` | defect fix |
| `refactor` | behavior-preserving structural change |
| `test` | automated verification |
| `bench` | performance evidence |
| `docs` | supporting explanation / research |
| `build` | Cargo / CI / toolchain |
| `chore` | maintenance |

Write **why**, not the filename. Bad: `update document.rs`. Good:
`fix(core): reject transactions based on stale revisions`.
