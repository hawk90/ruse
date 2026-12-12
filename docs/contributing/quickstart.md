---
doc: contributing-quickstart
project: ruse
title: "ruse — Contributor Quickstart"
summary: >
  Clone to first PR in a few steps: clone, validate the spec (python3 tools/spec-validate.py), run the
  required checks (CONTRIBUTING.md; python3 tools/ruse.py verify --full), pick a
  community/good-first-issue, branch feat/<issue>-<name>, open a Draft PR early with Closes #NN, satisfy the Definition
  of Done, and squash merge. Intentionally short.
audience: [maintainers, contributors, llm-agents]
status: draft
related:
  - README.md
  - change-paths.md
  - ../operations/definition-of-done.md
  - ../operations/github-workflow.md
---

# Contributor Quickstart

From zero to your first PR. For *which* change to make, see [change-paths.md](change-paths.md).

1. **Clone.**
   ```bash
   git clone <your-fork-url> ruse && cd ruse
   scripts/bootstrap.sh   # one-shot local setup: cargo fetch from Cargo.lock + Lefthook hooks
   ```

2. **Run the checks.** The full list, and when each applies, is
   [CONTRIBUTING.md § Required checks](../../CONTRIBUTING.md#required-checks); it should pass before you start.
   `tools/spec-validate.py` needs PyYAML (`pip install -e .` from the repo root declares it).

3. **Pick a `community/good-first-issue`.** Filter Issues for `community/good-first-issue` /
   `community/help-wanted` and the low-risk areas (`area/docs`, `area/infra`). See the First-time contributor persona in
   [README.md](README.md).

4. **Branch.** Use a short, prefixed name:
   ```bash
   git checkout -b feat/<issue>-<name>   # e.g. feat/42-status-line-clamp
   ```

5. **Open a Draft PR early.** Push and open a **Draft** PR that references the issue:
   ```
   Closes #NN
   ```
   Early Draft PRs get CI and feedback sooner.

6. **Satisfy the Definition of Done.** Behavior defined, tested, traced to a spec ID, documented without
   duplication, acceptance evidence recorded — see
   [../operations/definition-of-done.md](../operations/definition-of-done.md). Fill the PR **AI assistance**
   block ([ai-assisted-development.md](ai-assisted-development.md)).

7. **Squash merge.** Once approved and green, the PR is **squash merged** into one clean commit.
