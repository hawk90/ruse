---
doc: docs-index
project: ruse
title: "ruse — Documentation Hub (Specification-first)"
summary: >
  Entry point and philosophy for the ruse documentation set. ruse is designed as a specification with
  a reference implementation, not as "an editor written in Rust." Architecture, invariants, protocols,
  anti-patterns, and parity are first-class, language-independent artifacts; code proves them. This hub
  defines the spec-first philosophy, the RFC process, the stable glossary, the build order, and the
  document map.
audience: [maintainers, contributors, llm-agents]
status: draft
---

# ruse — Documentation Hub

> **Two layers.** [`spec/`](../spec/PROJECT.md) is the **maintained source of truth for state** (vision,
> requirements, enforced rules, decisions — minimal, LLM-first, YAML-where-it's-state). This `docs/` tree is
> the **reference/detail layer**: long-form design, parity research, and the full anti-pattern catalog that
> spec IDs point into. One fact, one home — *state* lives in `spec/`; *explanation/research* lives here.
> Start at [`spec/CONTEXT.md`](../spec/CONTEXT.md) for the compact context pack.

## Philosophy: Architecture > Code

The goal of ruse is **a design that remains a reference even after the implementation language changes.**
People study Git's object model, LLVM's SSA/passes, SQLite's pager/B-tree, Redis's single-threaded event
loop, and Linux's "everything is a file" — not the host language's syntax. ruse aims to be that kind of
project: if in 20 years Rust gives way to something else, a re-implementation should still follow this
design. **The Rust implementation is a *reference implementation* — a proof of the design, not its source.**

The maturity ladder:

```
Specification → Reference Architecture → Reference Implementation → Production Implementation
```

Consequences that shape everything here:
- **Stable terminology** (glossary below) is treated like paper terminology — it should not drift for years.
- **Reference Invariants** ([invariants/reference-invariants.md](invariants/reference-invariants.md)) are
  language-independent rules; every RFC restates the invariants it enforces.
- Design documents come **before** code. For a project this large (roughly "Neovim + Helix + Emacs +
  VSCode Remote + Zed, redesigned"), writing production code too early means throwing most of it away as
  the design shifts. Avoid the opposite failure too — *analysis paralysis* — by using the RFC process to
  make decisions final and move on.

## RFC Process

Hard-to-reverse decisions are captured as RFCs (as in Rust, Swift, Kubernetes): ~3–10 pages, each ending
with **Alternatives / Rejected Ideas / Trade-offs** + a **Reference Invariants** section, so a debate isn't
re-litigated later. `rejected/` matters as much as `accepted/`. **The RFC index, status, and process live in
[`docs/rfc/README.md`](rfc/README.md)** (single home); small changes go in PR descriptions, not RFCs.

## Stable Glossary (paper terminology)

Canonical glossary is single-homed in [`spec/glossary.yaml`](../spec/glossary.yaml) (machine-managed,
multi-language) — see [`spec/PROJECT.md` §Terminology](../spec/PROJECT.md). Fixed vocabulary across all
docs/RFCs; never rename a term id.

## Build Order (avoid building the final product first)

A solo/small-team effort must not aim at the final product on the first pass. Sequence:

```
0. RFCs
1. core               (Document, Transaction, Command, Query, Anchor, Undo, Registers)  # Command is kernel (ARCH-LAYER-001)
2. input-engine       (Vim first; operator/motion composition)                          # depends on Command → must follow stage 1
3. tui-client         (Render IR, ANSI/Unicode, terminal capability)
4. workspace          (buffers, save/recovery — LOCAL only, no remote)                  # F-007/F-008 need this before plugins/remote
5. plugin-api
6. remote-runtime
7. GUI
8. Marketplace
9. AI
```

> Machine-checkable ordering is `spec/PRD.yaml` component `build_stage`/`depends_on`; this prose is the
> narrative view. The current crate layout is in [`README.md`](../README.md) (D-039).

Render backends specifically sequence: (1) Semantic Render Tree → (2) ANSI/Unicode backend → (3) virtual
terminal tests → (4) Kitty image backend → (5) remote protocol → (6) GUI backend. Do **not** implement
ANSI + Kitty + SIXEL + GUI + Web all at once.

## Document Map

Current docs (this set) map onto the spec-first structure as follows:

Reorganized by *kind* (holistic): cross-cutting architecture/governance, per-subsystem design specs, and
reviews are separate folders.

| Area | Location |
| --- | --- |
| **Vision / hub** | this file · [`spec/PROJECT.md`](../spec/PROJECT.md) |
| **Architecture & governance** | [architecture/](architecture/architecture.md) — [architecture](architecture/architecture.md) (deep map), [design-requirements](architecture/design-requirements.md) (20 long-horizon domains; DR-* status in [../spec/design-requirements.yaml](../spec/design-requirements.yaml)), [design-requirements-registry](architecture/design-requirements-registry.md) (the rules for that registry), [design-charter](architecture/design-charter.md) (governance), [boundaries](architecture/boundaries.md) (state / authority / process / trust boundaries and what survives a restart, one table each) |
| **Subsystem design specs** | [design/](design/editing-language.md): one document per subsystem; the folder is the list |
| **Invariants** | [invariants/reference-invariants.md](invariants/reference-invariants.md) |
| **Protocols** | [protocols/versioning-and-evolution.md](protocols/versioning-and-evolution.md) |
| **Parity** | [parity/README.md](parity/README.md) → vim, neovim, emacs, terminal, remote, native-style, workspace, plugin-ecosystem, roadmap, common |
| **Anti-patterns** | [anti-patterns/anti-patterns.md](anti-patterns/anti-patterns.md) |
| **Operations** | [operations/](operations/ci-cd-and-release.md) — [development-model](operations/development-model.md), [definition-of-done](operations/definition-of-done.md), [change-workflow](operations/change-workflow.md), [testing-and-benchmarks](operations/testing-and-benchmarks.md), [github-workflow](operations/github-workflow.md), [ci-cd-and-release](operations/ci-cd-and-release.md), [spec-validate](operations/spec-validate.md), [review-axes](operations/review-axes.md), [governance-model](operations/governance-model.md), [adopting-governance](operations/adopting-governance.md), [manual-test-checklist](operations/manual-test-checklist.md) |
| **Contributing** | [contributing/](contributing/README.md) — [hub](contributing/README.md), [change-paths](contributing/change-paths.md), [ai-assisted-development](contributing/ai-assisted-development.md), [quickstart](contributing/quickstart.md), [module-layout](contributing/module-layout.md), [size-guidance](contributing/size-guidance.md) (+ root [CONTRIBUTING](../CONTRIBUTING.md) / [SUPPORT](../SUPPORT.md) / [CODE_OF_CONDUCT](../CODE_OF_CONDUCT.md) / [SECURITY](../SECURITY.md)) |
| **Reviews** | [reviews/verification.md](reviews/verification.md) (point-in-time design-verification report) · one dated report per milestone, `reviews/YYYY-MM-DD-vX.Y.Z.md` ([cadence](operations/review-axes.md#cadence)): [2026-11-08 v0.1.9](reviews/2026-11-08-v0.1.9.md) |
| **Spikes** | [spikes/](spikes/2042-lsp-sandbox.md): one measured report per spike issue, `spikes/<issue>-<name>.md` ([development-model](operations/development-model.md) Spike); [#2042 language-server sandbox](spikes/2042-lsp-sandbox.md) |
| **RFCs** | [rfc/README.md](rfc/README.md) — `proposed/`, `accepted/`, `rejected/`; the index and lifecycle are there |

> Convention for all docs here: English, LLM-agent-parseable (frontmatter, stable headings/IDs, tables,
> cross-references).
