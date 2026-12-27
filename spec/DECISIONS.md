---
doc: decisions
project: ruse
title: "ruse — Decisions (D-*)"
summary: >
  Registry of hard-to-reverse decisions, each with Decision · Reason · Re-evaluation condition and a
  stable D-* ID. Small refactors and implementation choices live in Git history, not here. Decisions are
  never deleted — a superseded one is kept and marked, replaced by a new ID.
audience: [maintainers, contributors, llm-agents]
status: canonical
related:
  - PROJECT.md
  - ARCHITECTURE.md
  - ../docs/rfc/README.md
---

# Decisions

> Only decisions that are **hard to reverse**. Small refactors/impl choices live in Git commits/PRs, not
> here. Each: Decision · Reason · Re-evaluation condition. Status: `decided` | `open`. Never delete a
> decision — supersede it with a new ID and mark the old `superseded`. IDs are stable (`D-xxx`).

## D-001 — Transaction is the only path to document change · decided
- **Decision:** Every mutation goes through a Transaction (base revision + origin); no direct edits.
- **Reason:** Undo, traceability, crash consistency, deterministic replay all depend on it.
- **Re-evaluate if:** a measured hot-path allocation cost proves prohibitive and can't be pooled.
- Refs: INV-TXN, ENG-TXN-001.

## D-002 — Core is a single-threaded deterministic executor · decided
- **Decision:** Preserve observable ordering with a deterministic executor; async producers defer to it.
- **Reason:** Neovim's re-entrancy pain; replay/testability; avoid stale-result races.
- **Re-evaluate if:** profiling shows the single loop is the dominant bottleneck for interactive latency.
- Refs: INV-ASYNC-ORDER, ARCH-EXEC-001.

## D-003 — Document ≠ View ownership · decided
- **Decision:** Document owns text/revision; View owns cursor/selection/viewport; one buffer, many views.
- **Reason:** Enables splits, GUI/remote frontends, and avoids state corruption.
- **Re-evaluate if:** never expected; would require a new invariant.
- Refs: INV-DOC-VIEW, ARCH-OWN-001.

## D-004 — Plugins use WASM/process protocol, not a Rust dylib ABI · decided (DEFERRED by D-039)
- **Decision:** Extension transport is a versioned protocol over WASM or an external process.
- **Reason:** Rust ABI is unstable; need crash isolation and a language-independent SDK.
- **Re-evaluate if:** a stable native-component ABI with isolation becomes established.
- Refs: INV-PROTOCOL-VERSIONED, ENG-PLUG-001.

## D-005 — Save & recovery journal + undo model · decided (design) / open (tuning)
- **Decision:** Distinct Document/Saved/Disk/Journal-position revisions (dirty derived, not a bool);
  append-only transaction journal (checksum + schema version + inverse-edit + metadata) with truncated-
  journal recovery; atomic save (temp+rename, dir fsync, permission/encoding/line-ending preserved); 3-way
  crash recovery (current/disk/recoverable) that never auto-overwrites the original; undo grouping by
  TransactionOrigin; a chronological index over the branching undo tree for `g-`/`g+`/`:earlier Nf`;
  ephemeral/streaming buffers exempt (INV-BUFFER-KIND). Full design:
  [persistence-and-recovery.md](../docs/design/persistence-and-recovery.md). Resolves V-4/V-5.
- **Open (tuning):** large-file incremental-journal thresholds; recovery retention window numbers.
- **Re-evaluate:** finalize numbers at F-008 implementation.
- Refs: [persistence-and-recovery.md](../docs/design/persistence-and-recovery.md), design-requirements.md §3,
  INV-TXN, INV-UNDO, INV-BUFFER-KIND.

## D-006 — Command IDs are stable, namespaced contracts · decided
- **Decision:** Namespaced IDs (`core.*`, `org.example.*`) with alias + deprecation windows on change.
- **Reason:** Configs, keymaps, macros, and other plugins depend on them.
- **Re-evaluate if:** never for meaning; only additively.
- **Note 2026-12-11 (#951); the decision itself is unchanged.** The 16 built-in ids shipped before the namespace
  rule (`editor.undo`, `file.save`, ...) are renamed to `core.editor.*` / `core.file.*` with no alias window:
  no config, keymap, `:command`, M-x, trace, journal or plugin contract bound them; only the palette's fuzzy
  search showed them. The alias + deprecation window applies to every rename from here on.
- Refs: INV-CMD-SEMANTIC, ENG-CMD-001.

## D-007 — Parity levels are graded and weighted · decided
- **Decision:** L1 feature / L2 interaction / L3 config-plugin-compat; per-feature Exact/Equivalent/Adapted/
  Unsupported/Intentionally-different; L3 (running Vimscript/Elisp) is a non-goal. Parity % weighted by usage.
- **Reason:** "hjkl works = Vim compatible" is meaningless; avoid shallow feature inflation.
- **Re-evaluate:** per-feature as parity CI matures.
- Refs: docs/parity/README.md, docs/architecture/design-requirements.md §2.

## D-008 — Profile > plugin keymap priority · decided (principle) / open (exact tiers) · NARROWED by D-046
- **Decision (principle, locked):** profiles are isolated (never share a key space); user overrides beat
  plugin bindings; plugins cannot force global keys; real conflicts are detected statically.
- **Open (do not lock yet):** the exact ordering of the **provenance** tiers (workspace → user →
  plugin-explicit → plugin-suggested → built-in; esp. the last two) — those cannot be validated until an
  input engine and real plugins exist. *(D-046 narrowed this: former tiers 1-3 were never a provenance
  question at all and are now the D-045 scope axis, decided on census evidence. Only tiers 4-8 remain here.)* Locking them now would violate
  D-010/APIX ("don't stabilize the unvalidated"). Treat the current ordering as provisional.
- **Reason:** predictable conflicts + user control are safe now; fine-grained tiers are not.
- **Re-evaluate:** finalize tiers once F-003 (input) and F-016 (plugins) exist.
- Refs: INV-PROFILE-ISOLATION, INV-PRIORITY, ENG-PROFILE-001. (V-12)

## D-009 — Built-in extension API before public plugin API; no WASM in MVP · decided
- **Decision:** MVP uses an internal extension API; the public WASM/process plugin host lands post-MVP once
  real built-ins (git, search) have validated the surface.
- **Reason:** Don't stabilize an unproven API; official features dogfood it first.
- **Re-evaluate:** promote APIs to Stable only after ≥2 independent users (ENG-PROTO-001).
- Refs: F-016, docs/architecture/design-requirements.md §24.

## D-010 — Stable-API promotion requires 2 independent users · decided
- **Decision:** Internal→Experimental→Preview→Stable ladder; ≥2 independent implementations before Stable.
- **Reason:** The biggest risk is stabilizing a wrong abstraction.
- **Re-evaluate if:** never expected.
- Refs: INV-PROMOTION, docs/protocols/versioning-and-evolution.md.

## D-011 — Client ⁄ Workspace-runtime boundary is first-class · decided (DEFERRED by D-039)
- **Decision:** Local path ≠ workspace path (typed); remote runtime negotiates version; boundary present
  from the start (even single-TUI).
- **Reason:** Retrofitting remote is the classic failure.
- **Re-evaluate if:** never expected.
- Refs: INV-REMOTE-FIRST, ARCH-LAYER-001.

## D-012 — Multiple clients per workspace · open
- **Direction:** Design so cursor/viewport/mode are client/view-local; decide optimistic vs authoritative
  sequencing before enabling.
- **Open:** whether v1.x enables multi-client at all.
- **Re-evaluate:** before F-017 hardening.

## D-013 — Offline / reconnect policy · open
- **Open:** on remote disconnect — continue editing, go read-only, or local journal + conflict resolution.
- **Re-evaluate:** before F-017.

## D-014 — Semantic View vs Render IR boundary · decided (DEFERRED by D-039)
- **Decision:** Plugins see the semantic view model; the low-level Render IR is backend-neutral (not the
  union of backends); backend-specific bits isolated in a capability namespace.
- **Reason:** Prevent the IR from becoming an unbounded legacy DOM.
- **Re-evaluate:** as GUI backend arrives (F-018).
- Refs: INV-RENDER-IR, ENG-RENDER-001.

## D-015 — Terminal capability fallback + pinned render profile · decided
- **Decision:** Active probe → confidence ledger + user override; render profile pinned per client-view;
  images degrade, never disappear.
- **Reason:** Screen stability; TERM alone is unreliable.
- **Re-evaluate:** on explicit renegotiation events (resize/reconnect/override).
- Refs: INV-CAP-DEGRADE, ENG-RENDER-001.

## D-016 — Status / Error / Panic are separate · decided
- **Decision:** Error = event (typed, coded); Status = per-component state machine; Panic = invariant
  violation captured only at boundaries.
- **Reason:** Debuggability; bounded blast radius.
- **Re-evaluate if:** never expected.
- Refs: INV-ERR-CLASS, ENG-ERR-001, ENG-OBS-001.

## D-017 — Log PII / redaction policy · open
- **Direction:** Designate never-log fields by default; diagnostic bundles redact by default with preview.
- **Open:** exact field list and retention windows.
- **Re-evaluate:** before any telemetry/diagnostic-export ships.

## D-018 — Background scheduler owns all background work · decided (principle) / open (budgets) · budgets SETTLED by D-079
- **Decision (principle, locked):** all background work goes through one central scheduler; input + render
  always outrank background; duplicate per-document index/parse is coalesced and superseded work cancelled.
- **Open (do not lock yet):** per-task priority/deadline/cost/budget *specifics* — no MVP feature exercises
  the scheduler (first users are post-MVP F-011/F-014/F-015), and budgets must be tuned on real workloads.
- **Reason:** the ownership principle prevents the Neovim "plugins accumulate → slow" failure; the numbers
  can't be validated pre-workload.
- **Re-evaluate:** set budgets when F-011/F-014 provide real load.
- **Settled by D-079 (2026-12-09):** the trigger fired (F-011 and F-014 shipped); D-079 sets the v0 budgets (pass
  order, one per-pass ingest budget shared by all lanes, lane bounds). Per-owner budgets, fairness and aging stay
  open there, not here.
- Refs: INV-SCHED-1, ENG-ASYNC-001. (V-12, V-16)

## D-019 — Performance latency budgets exist and gate CI · decided
- **Decision:** Per-stage p95/p99 budgets; PR trend + warn, main/nightly gate on a fixed machine.
- **Reason:** Prevent silent regressions.
- **Re-evaluate:** budgets revised with data.
- Refs: ENG-PERF-001, docs/operations/ci-cd-and-release.md §10.

## D-020 — 1.0 scope / non-goals · decided (revisable)
- **Decision:** Vim Style leads; TUI-first; no GUI/Web/Marketplace/WASM-host/collab in v1 (see PROJECT.md
  Non-goals).
- **Reason:** Accepting too much future at once blurs core semantics.
- **Re-evaluate:** after MVP ships and real user feedback exists.

## D-021 — Doc system + authoring format · decided
- **Decision:** `spec/` = state source of truth, `docs/` = prose reference; CONTEXT.md and `.context/*` are
  generated (hand-maintained until the generator exists).
- **Authoring format:** author everything human-side; machine artifacts are **generated**, not hand-kept.
  Test: a thing whose entries are **records with fields** (query/patch) is authored **YAML** (PRD, POLICY,
  context-profiles, glossary); a thing you **read as prose/checklist** is authored **Markdown**
  (anti-patterns, invariants, parity, architecture prose). No JSON is hand-authored — if a runtime needs
  JSON (e.g. `glossary.json`), the generator emits it from the YAML source.
- **Glossary:** canonical = `spec/glossary.yaml` (multi-language); the human table + `glossary.json` are
  generated.
- **Anti-patterns / invariants / parity stay Markdown**; their ID sets are machine-extractable so
  `spec validate` checks cross-references (POLICY `refs:`, invariant `Guards:`) resolve.
- **Reason:** one fact one home; comments/readability where humans author; unambiguous JSON only where a
  machine consumes — as a generated artifact.
- **Re-evaluate:** when `xtask` is built, flip generated files to generated-only.
- Refs: ENG-DOC-001, D-022.

## D-022 — Build the spec-context generator (`xtask`) · open
- **Direction:** A tool that (a) **generates** CONTEXT.md, `.context/*.md`, the human glossary table +
  `glossary.json`, and an `anti-patterns.index.*` (id→category→label) from the YAML/MD sources; and (b) runs
  `spec validate`: YAML syntax/schema, duplicate IDs, dangling `depends_on`, component layer violations,
  policy cycles, expired exceptions, illegal status transitions, and **cross-reference resolution** — every
  `INV-*`, `ENG-*`, `D-*`, `F-*`/`C-*`, anti-pattern `CATEGORY-n`, and parity ID referenced anywhere must
  resolve to a real definition (IDs extracted from the Markdown registries).
- **Open:** implementation once the repo exists.
- **Re-evaluate:** first coding milestone.

## D-023 — Positions are anchor-based · decided
- **Decision:** Long-lived positions (cursors, decorations, diagnostics, marks) are anchors with affinity/
  gravity that survive edits; never raw offsets. Coordinates are typed (byte/char/grapheme/cell).
- **Reason:** Foundational for F-002; extmark-stability parity; charter decision #04 had no D-entry (V-19).
- **Re-evaluate if:** never expected.
- Refs: INV-ANCHOR, INV-POS-TYPED, ENG-POS-001, F-002.

## D-024 — Remote protocol version-skew policy · open
- **Direction:** Client and runtime negotiate a compatible protocol version (not commit-pinned); bundle/
  offline-cache compatible runtime builds or negotiate down; additive evolution (INV-ADDITIVE).
- **Open:** the supported skew range and downgrade behavior (charter #13 had no D-entry — V-19).
- **Re-evaluate:** before F-017.
- Refs: INV-ADDITIVE, REM-VERSION-1.

## D-025 — Editing-language composition engine · decided (design) / open (details)
- **Decision:** A first-class core subsystem (`C-EDITLANG`) composes operator + count + (motion|text-object)
  into a typed `Range{kind, inclusivity}` with the exclusive→inclusive→linewise promotion, emits ONE
  Transaction, records a re-parameterizable **change-intent** for dot-repeat, and supports plugin-registrable
  operators (`g@`). `editor.delete_selection` is a *sibling* (selection→Range), not the generalization.
  Full design: [editing-language.md](../docs/design/editing-language.md). Resolves V-1/V-7/V-9.
- **Open (details):** blockwise operator semantics (ragged-right/virtual columns); `=`/`!` external-filter
  outcome; `ChangeIntent` serialization when a macro contains `.`.
- **Re-evaluate:** finalize details as F-003 reaches L2.
- **Narrowed by D-047:** this engine composes into the D-047 kernel primitive `(selection-set, operation)`;
  the `change-intent` here IS that primitive's `operation`, and `Range{kind}` rides on its Selection. D-047
  does not supersede this entry — it names the primitive this engine targets.
- Refs: [editing-language.md](../docs/design/editing-language.md), vim.md VIM-OP/VIM-MOT-PROMOTE/VIM-REPEAT-DOT,
  INV-CMD-SEMANTIC, INV-ANCHOR, INV-TXN, D-047.

## D-026 — Unified register / kill-ring model · decided (design)
- **Decision:** One shared store (`C-REGISTER`) reproduces BOTH surfaces exactly: typed slots (char/line/
  block governing paste geometry) + numbered shift-ring (`"1`–`"9`, `"0` yank-only, `"-` small-delete) +
  named/special slots; the Emacs kill ring is a **view/policy** over the same store with consecutive-kill
  **coalescing** and a transient post-yank **yank-pop** state; OS-clipboard + OSC-52 bridge. Full design +
  per-surface mapping tables + differential tests: [register-model.md](../docs/design/register-model.md).
  Resolves V-2.
- **Re-evaluate:** adjust as Vim/Emacs register parity (F-003/F-012 L2) is implemented.
- Refs: [register-model.md](../docs/design/register-model.md), vim.md VIM-REG, emacs.md EMACS-KILL, common.md COM-11.

## D-027 — Positions-history model (marks / jumplist / mark-ring / selections) · decided (design)
- **Decision:** One subsystem (`C-POSHIST`) over the D-023 anchor store reproduces every surface via
  **pluggable membership + traversal policies** across three containers (NamedMap / Ring / CursoredList) +
  the live selection Set: Vim jumplist (per-view cursored list; membership = `NavMeta.is_jump`, so `n` is a
  jump / `j` isn't) + `m{a-z}` buffer-local, `m{A-Z}` global-persistent, special marks; Vim changelist
  (`g;`/`g,`); Emacs per-buffer mark ring + global mark ring with pop-rotate; Helix/Kakoune selection sets.
  Point-rings and selection-sets coexist because **every entry is a `Selection`** (a set of anchor-based
  carets) and a bare cursor is a degenerate one-caret collapsed selection — so single→multi-selection
  (NAT-5) needs **no type rewrite** (design-requirements §4). Global marks/bookmarks persist as
  re-anchorable `Detached` coordinates (ties D-005). Full design:
  [positions-history.md](../docs/design/positions-history.md). Resolves V-6.
- **Open (details):** exact `is_jump`/`push-mark` command sets; jumplist end/count edge cases; changelist↔undo
  interaction; selection-history depth/bindings for Native — see doc Open questions.
- **Re-evaluate:** finalize details as Vim marks (F-003 L2) and Native multi-selection (NAT-5) are implemented.
- Refs: [positions-history.md](../docs/design/positions-history.md), vim.md VIM-MARK-1, emacs.md EMACS-REGION-2,
  native-style.md NAT-5, INV-ANCHOR. (V-6)

## D-028 — Vim regex dialect strategy · decided (design)
- **Decision:** Option (a). A `Regex` abstraction (`C-REGEX`) with a magic-aware Vim-dialect **front-end**
  that parses any surface pattern into a ruse-owned regex IR, and **pluggable engines**: a wrapped Rust
  `regex` **DefaultEngine** (linear, ReDoS-free) for internal/LSP/fast paths, and an **owned Vim-dialect
  engine** (Pike-VM/NFA + bounded-backtracking) for `\zs`/`\ze`, lookbehind `\@<=`/`\@<!`, backrefs, and
  magic levels `\v \V \m \M`. `'gdefault'` handled at the substitute-command layer; capability-first engine
  router; ReDoS step-budget → typed `BudgetExceeded` + scheduler cancellation. Full design:
  [vim-regex.md](../docs/design/vim-regex.md). Resolves V-8.
- **Open (details):** none since the 2026-11-03 amendment; OQ-1..6 are answered in the doc.
- **Amended 2026-11-03 (#996) — state as built; the decision itself is unchanged.** The Vim front-end is a port
  of nvim's `regexp.c` reader (#692, PR #1050) that lowers straight to Rust `regex` syntax; the IR and router are
  not built. The wrapped `regex` engine is the only engine, and the shapes it is trusted to match like nvim are
  the ones the differential oracle certifies (`tools/parity/pattern_oracle.py` → `crates/core/tests/pattern_oracle*`:
  553 rows at `87d7ca4`, 522 agree, 27 rejected as unsupported, 4 known divergences; per-class table in
  vim-regex.md §Current state). That table is the §7 fast-path allow-list, grown by tests instead of starting
  empty. Unsupported atoms (lookaround, backrefs, position atoms, `\&`, `~`, `\Z`, `[=a=]`) are rejected with
  `RegexError::Unsupported`, never faked. The one knowing approximation is `\<`/`\>` lowered to Rust word
  boundaries; interim fix (#745): at the pattern edges, drop them from the Rust pattern, post-check the match
  boundary with Vim's `utf_class` rule and retry from the next position; mid-pattern stays `known` until the
  owned engine. The owned Vim engine remains the plan for the residual (lookaround, backrefs, position atoms,
  mid-pattern `\<`/`\>`, `\&`, `~`), scheduled later (#1128). Answers: OQ-1 the allow-list is the oracle class table;
  OQ-2 budgets tie to the CTRL-C checkpoint (`crates/core/src/interrupt.rs`, #1122) plus a step budget for the
  future backtracker, numbers set by bench; OQ-3 `MatchCtx` is needed only by the owned engine; OQ-4 the ripgrep
  bridge translates from the IR independently; OQ-5 `\=` defers to D-025; OQ-6 no new invariant
  (INV-FAIL-BOUNDED + INV-SCHED-1).
- **Re-evaluate:** as F-009 Vim search reaches L2.
- Refs: [vim-regex.md](../docs/design/vim-regex.md), vim.md VIM-SEARCH-1, DEP-REGEX, F-009.

## D-029 — Remote connection is built-in, not a plugin · decided
- **Decision:** The SSH connector + agent bootstrap are **Built-in Services**; users run `editor ssh host`
  with no local Remote package. Host picker/status may be a bundled UI; special providers (AWS SSM, K8s,
  VPN) are third-party plugins.
- **Reason:** plugin-ization would hurt discoverability, couple connection to plugin-load success, break
  safe-mode/recovery, and make the client/runtime protocol hostage to a 3rd-party API.
- **Re-evaluate if:** never expected for the SSH path.
- Refs: [remote-runtime.md](../docs/design/remote-runtime.md), INV-REMOTE-FIRST.

## D-030 — Remote Agent = headless workspace runtime, auto-bootstrapped, no sudo · decided
- **Decision:** The Agent is a supervisor of workspace-local services (fs/watch, search, git, LSP, debug,
  PTY, port-forward, toolchain discovery) — not a file daemon. First connect auto-installs it: detect OS/
  arch → client uploads the version-matched bundle over SSH → checksum → atomic install under `$HOME` →
  run `--stdio`. No sudo; versioned side-by-side; never overwrite a running agent; offline-first (client
  ships bundles). Missing external tools degrade, they don't fail install.
- **Reason:** real remote dev needs toolchain-adjacent execution; offline-first avoids remote-download
  failures.
- **Re-evaluate:** add selective download + local cache after the offline-first path works.
- Refs: [remote-runtime.md](../docs/design/remote-runtime.md), INV-CAP-DEGRADE, INV-TRUST-1.

## D-031 — Remote transport: SSH stdio + multiplexed framed protocol first · decided (persistent socket later)
- **Decision:** Start with SSH stdio + a per-service multiplexed framed protocol (no listening ports).
  stdout is protocol-only (logs via messages/stderr). Evolve to a persistent socket later for fast
  reconnect / multi-client / task survival / session sharing.
- **Reason:** no firewall/port setup, auth delegated to SSH, clean lifecycle, simple to debug.
- **Re-evaluate:** when reconnect/multi-client/background-indexing demands it.
- Refs: [remote-runtime.md](../docs/design/remote-runtime.md), D-024.

## D-032 — Debug uses a location model; DAP backend first, GDB/MI later · open (backend detail)
- **Direction:** Model `DebugSession{ui_location, adapter_location, debugger_location, target_location,
  source_map, executable, symbols, transport}` — debugger and target locations are independent (remote
  process / container+gdbserver / board+OpenOCD). Common Debug Service over a **DAP** backend first; add a
  **GDB/MI** native backend later for embedded/FPGA/firmware. Language results normalize into a Language
  Service model (no raw-LSP passthrough to UI).
- **Open:** whether GDB/MI is pulled forward if the target audience is systems/firmware devs.
- **Re-evaluate:** before F-021 (debugger).
- Refs: [remote-runtime.md](../docs/design/remote-runtime.md) §Debug.

## D-033 — Two classification axes (delivery + implementation), distinct from architecture layers · decided
- **Decision:** Classify capabilities on two independent axes, neither equal to the code architecture:
  **product/delivery** = Base | Official Pack | Third-party; **implementation source** = Own | Wrapped |
  Direct | External-tool. Decompose each feature (engine/UI/adapter) rather than dropping it in one cell. The
  middle delivery tier is named **Official Pack** (not "ad hoc"). Data lives in
  [`spec/capabilities.yaml`](../spec/capabilities.yaml); framework in
  [delivery-and-dependencies.md](../docs/design/delivery-and-dependencies.md). awesome-neovim is a feature
  inventory, not an architecture to copy.
- **Reason:** avoids the wrong conclusions "plugin list = architecture" and "Base = build everything ourselves".
- **Re-evaluate:** as packs/ecosystem mature.
- Refs: [delivery-and-dependencies.md](../docs/design/delivery-and-dependencies.md), architecture.md ARCH-LAYER-001.

## D-034 — Dependency & implementation-source policy · decided
- **Decision:** We own domain **semantics/contracts** (Document/Command/Transaction/Remote/Plugin/Scheduler/
  Render/Profile), not all code. External crates are welcome but **wrapped behind an Adapter** by default so
  their types never reach the public domain API; trivial deps stay Direct; mature tool ecosystems run as
  **external processes**. Deps are tiered 0–4 (tooling→trust-boundary) with tier-scaled review; budget is by
  **cost type** (compile/binary/startup/alloc/threads/transitive/native/unsafe/supply-chain), not crate count.
  Cargo features are for big platform/distribution splits only — per-user enablement is **runtime activation**.
  Never hand-roll crypto/unicode/escape-parsing/SSH. Source is not permanent (crate→Own or reverse) as long as
  external types don't spread. Data: [`spec/dependencies.yaml`](../spec/dependencies.yaml).
- **Reason:** "small ⇒ self-implement" and "crate exists ⇒ import" are both wrong; control the meaning + failure
  boundaries, use vetted crates for solved problems.
- **Re-evaluate:** per dependency at review; promote CI dependency-gate (Cargo.lock report, banned-in-core,
  license, advisory, unsafe/size deltas).
- **Amended 2026-12-22 (RFC-0030 accepted, D-071).** 'Never hand-roll escape-parsing' does not forbid owning the
  terminal's *input* grammar on Unix, where no vetted crate exposes a parser that meets ruse's input rules
  (INV-WAKE, the per-profile escape deadline) at an acceptable D-034 cost (termwiz does, with 34 required
  dependencies). ruse's input decoder is crossterm 0.29.0's parser, vendored under its licence and patched, kept
  total, property-tested on every PR and fuzzed weekly, and differential-tested against the pristine vendored copy
  on a recorded corpus with every difference in a declared input class. The output grammar (vte, DEP-TERM-PARSER)
  and every other escape parser stay under the rule.
- Refs: [delivery-and-dependencies.md](../docs/design/delivery-and-dependencies.md), INV-CONTRACT-FIRST, INV-PLUGIN-NO-CORE.

## D-035 — Documentation strategy: repo docs over Wiki; Discussions for Q&A · decided
- **Decision:** Authoritative docs live **in the repository** (`spec/` state + `docs/` prose) and pass through
  `spec-validate` / PR review / branch protection. **GitHub Discussions** hosts questions, ideas, and early
  design chatter (promoted to Issue/RFC once scoped). **GitHub Wiki is NOT used as an authoritative source** —
  it is a separate `.wiki.git` repo outside our validation, so it would become a third doc layer that drifts
  from `spec/`/`docs/` and that `spec-validate` can't check (violates "one fact, one home"). If a Wiki is ever
  added, it is **community-maintained + non-normative** (recipes / terminal-compat reports / platform quirks),
  each page banner-marked "non-normative; authoritative spec is in spec/ & docs/". Long-term, publish `docs/`
  via mdBook/GitHub Pages so the site *is* the repo docs (no separate authoritative copy).
- **Reason:** avoid a third drifting doc layer; keep all normative docs inside the enforced validation loop.
- **Re-evaluate:** only if real users repeatedly need a community-writable, non-normative space.
- Refs: [../docs/contributing/README.md](../docs/contributing/README.md), ENG-DOC-001, D-021.

## D-036 — Disambiguate the "layer" axes (build_stage / architecture_tier) · decided
- **Decision:** Rename the two spec fields that literally spell "layer": PRD component `layer` →
  `build_stage`, capabilities `architecture_layer` → `architecture_tier`. Values unchanged; `runtime` and
  `trust` already unambiguous; `product_layer` and `dependencies.yaml` `allowed_layers` left for a later pass.
- **Reason:** "layer" named four independent axes (tier / build-stage / runtime-location / trust-domain); the
  shared key invited invalid cross-axis conclusions by humans and LLMs — costlier now that the project is
  multi-contributor.
- **Re-evaluate if:** a rename of `product_layer`/`allowed_layers` proves worth the churn.
- Refs: RFC-0011, [../docs/rfc/accepted/RFC-0011-layer-axis-terminology.md](../docs/rfc/accepted/RFC-0011-layer-axis-terminology.md), ENG-DOC-001.

## D-037 — Delivery phases as a spec-owned axis synced to GitHub · decided
- **Decision:** A repo's delivery milestones live in `phases.yaml` — an ordered phase ladder that REFINES the
  coarse PRD F-* `stage` (mvp/post-mvp/future), validated in spec-validate (partition + no cross-stage). GitHub
  Milestones are a one-way generated MIRROR via `ruse phase sync` (idempotent, dry-run by default), never the
  gate of record. Phase ids are slugs, not `P0/P1` (that vocabulary is methodology-rollout priority in the
  governance model). Intra-phase implementation order is derived from `depends_on`, not stored.
- **Reason:** the "when does it ship" axis existed only as prose (roadmap.md) and drifted from capabilities; a
  structured, validated source with generated mirrors removes the drift and is a portable governance methodology.
- **Re-evaluate if:** phases need per-feature (not per-phase) granularity, or a non-GitHub tracker is adopted.
- Refs: `phases.yaml`, [../docs/operations/governance-model.md](../docs/operations/governance-model.md), [../docs/parity/roadmap.md](../docs/parity/roadmap.md), D-021, D-022.

## D-038 — Design-doc code is non-normative; types live in code / spec/contracts · decided
- **Decision:** A design doc specifies the CONTRACT — invariants (INV-*), field semantics, algorithms,
  edge-case rules — not the concrete type. The authoritative home for a concrete type is **code** (internal
  in-memory types) or **`spec/contracts/`** (cross-boundary formats/protocols). A design doc that shows code
  marks it illustrative with a `code-blocks: illustrative` banner pointing at the real source; no fact is
  hand-synced across a doc and code. Enforced by `ruse gov design_code` (warn-only now — the doc↔code
  consistency check that extracts a block and diffs it against the real type succeeds it once the reference
  implementation exists).
- **Reason:** hand-written structs in prose are a drift liability — when the code or the design changes,
  nobody chases the copies (the exact "when do you update them all?" trap). SSOT + generated/checked
  derivations (D-021/D-022) applied to design-doc code.
- **Re-evaluate if:** a generator makes doc type-blocks derivable FROM code (rustdoc extraction) — then they
  may return as generated, never hand-written.
- Refs: [../docs/operations/governance-model.md](../docs/operations/governance-model.md), `tools/rusekit/gov/design_code.py`, D-021, D-022.

## D-039 — Collapse to a two-crate terminal modal editor; defer remote/plugin/render boundaries · decided
- **Decision:** ruse is, first and only, a **terminal-based modal text editor**. The workspace collapses to
  two crates — `editor-core` (pure, IO-free) and `ruse` (the crossterm TUI binary) — via same-process
  function calls, **no RPC/process split**. The remote/plugin/render boundaries are **deferred** (not
  deleted): their stub crates are removed and their design docs kept as notes, reintroduced only when an
  explicit re-boundary trigger fires (RFC-0012 §Re-evaluation). `spec/review-axes.yaml` is **frozen** at 566
  axes — a manual checklist, never a merge gate — until a product need reopens it. Command-level edit
  **traces** (record/replay/share) are a first-class product feature, designed with the input engine.
  Governance stays as the *dogfooded methodology*, secondary to the editor.
- **Deferred by this decision (paused; triggers in RFC-0012):** INV-REMOTE-FIRST (downgraded from an active
  invariant to a deferred commitment), D-011/D-029/D-030/D-031 (remote), D-004/D-009 (plugin protocol),
  D-014/D-015 (render IR). They remain recorded — the thinking is retained — but do not constrain v0.
- **Reason:** the planned architecture was xi-editor's (core/frontend RPC seam + remote-first + versioned
  protocol), and xi-editor failed at exactly that shape (Raph Levien's retrospective). Boundaries drawn
  before a second consumer are unverified commitments; a wrong boundary costs more to remove than an absent
  one costs to add. The repo's own RA-RUSE-003/004 already say this. Over-invest in semantics
  (transaction/undo/trace) which cannot be fixed later; under-invest in structure (crate boundaries,
  protocols) which is normal to fix later.
- **Re-evaluate if:** a re-boundary trigger fires (RFC-0012 §Re-evaluation) — then that boundary returns as
  its own RFC + crate.
- Refs: [../docs/rfc/accepted/RFC-0012-collapse-to-two-crate-editor.md](../docs/rfc/accepted/RFC-0012-collapse-to-two-crate-editor.md), RA-RUSE-003, RA-RUSE-004, D-004, D-011, D-014.

## D-040 — v0 stability/observability scope: assert-vs-error + panic-recovery + tracing; supervisor/health deferred · decided
- **Decision:** For the two-crate v0 editor ([D-039]), the [stability-and-observability](../docs/design/stability-and-observability.md)
  contract is scoped (see its "v0 scope" section). **Live:** the three failure classes / assert-vs-error
  discipline (`debug_assert!` for internal invariants; typed `Result` errors for expected failures);
  loss-safe preflight (`Document::apply` is atomic — no partial state); external-failure graceful degrade
  (tree-sitter/IO drop feature level, never crash); a panic hook that saves `<file>.ruse-recovered` then
  unwinds (NO `catch_unwind`-swallow, NO blanket `panic=abort`); and structured `tracing` logging
  (frontend, `RUSE_LOG`) kept SEPARATE from the replay `Trace`. **Deferred to the LSP/async slice:** the
  `ErrorCode` ecosystem API, the service supervisor, the multi-component Health Registry (INV-STATUS state
  machine + `SystemHealth`), the diagnostic bundle, and distributed transaction-ID trace propagation —
  they need the failure-prone components v0 lacks.
- **Reason:** the stability doc assumes the full architecture (plugins/LSP/remote/supervisor); building it
  all now is the "pattern names first is over-design" the doc itself warns against, and pre-speccing
  unbuilt boundaries (RFC-0012). Scope to what the 2-crate editor actually has so v0 code is built against
  the real contract — heeding anti-patterns STAB-1/2/5/6 and TRACE-1.
- **Re-evaluate if:** the LSP/async or plugin slice lands — then the supervisor, health registry, and
  `ErrorCode` API are re-scoped live with their boundary.
- **Amended 2026-12-09 (RFC-0041 accepted, D-082).** The LSP slice landed (#963), so the `ErrorCode` part is
  re-scoped by D-082: every message-line error and warning carries a stable code (the Vim number where nvim gives
  one, else a dotted ruse name), and a TUI `ErrorReport` carries context chains. The supervisor, health registry,
  diagnostic bundle and trace propagation stay deferred here.
- **Amended 2026-12-13 (RFC-0046 accepted, D-087).** The supervisor is decided for language servers only: per-kind
  restart with backoff, failure after five crashes, `:lsp restart`. The Health Registry, `SystemHealth` and a
  supervisor for any other component stay deferred here.
- Refs: [../docs/design/stability-and-observability.md](../docs/design/stability-and-observability.md), RFC-0012, D-039, INV-ERR-CLASS, INV-FAIL-BOUNDED, INV-STATUS.

## D-041 — The assert/error/log discipline is a merge gate, not a review convention · decided
- **Decision:** The [stability](../docs/design/stability-and-observability.md) "v0 decision table" (which of
  `debug_assert!`/`expect` · typed `Result` · `tracing` · `Trace` applies to a given situation) is enforced
  mechanically at merge. **One rule → one mechanism → the most accurate one** (no rule enforced twice):
  every AST-expressible rule is clippy's, and the checker owns ONLY what clippy structurally cannot see.
  **(1) clippy** (the required `rust` check), configured once via crate-root `#![deny]` + `clippy.toml`:
  `print_stdout`/`print_stderr` (diagnostics go through `tracing`; headless CLI carries a commented
  `allow`), `clippy::unwrap_used` (a non-test `.unwrap()` — `allow-unwrap-in-tests` exempts tests), and
  `disallowed-methods = [catch_unwind]` (STAB-6). **(2) the `ruse gov rust_discipline` checker** — the two
  clippy cannot express: `Result<_, String>` (§2, a specific generic argument) and `panic = "abort"` in a
  manifest (STAB-5, a Cargo profile, not Rust).
- **Reason:** the project dogfoods its governance; a rule that lives only in a design doc rots into a
  review-time habit. The code already satisfied both layers at adoption (0 non-test `unwrap`, 7 justified
  `expect`, 0 banned patterns), so the gate carries no annotation debt — it only catches future drift. The
  set is deliberately narrow (no blanket `unwrap`/`panic` ban) to avoid the process-over-implementation
  anti-pattern (RA-RUSE-003) — it targets only the failure modes §1/§2/§8 name.
- **Re-evaluate if:** a sanctioned `catch_unwind` boundary lands (LSP/async slice) — extend the allowlist;
  or clippy gains a native lint that subsumes a checker rule.
- Refs: [../docs/design/stability-and-observability.md](../docs/design/stability-and-observability.md), D-040, RFC-0012, INV-ERR-CLASS, STAB-2, STAB-5, STAB-6, TRACE-1, RA-RUSE-003.

## D-042 — Perf is measure-first: benchmark, then optimize #2/#3 before storage; keep core dep-free · decided
- **Decision:** The per-keystroke cost is O(n) in four independent places (see the [testing-and-benchmarks]
  (../docs/operations/testing-and-benchmarks.md) "v0 scope"): #1 buffer copy+reindex, #2 full tree-sitter
  re-parse per frame, #3 full render (no viewport), #4 line-index rebuild. A criterion baseline
  (`edit_apply` for #1, `highlight_parse` for #2) is captured BEFORE optimizing. Order: **(A) highlight
  caching** (recompute spans only on revision change — no tradeoff, no benchmark needed) and **(B) viewport
  render + scroll** (a missing feature / correctness gap, not an optimization) land first; **(C) incremental
  tree-sitter** and **(D) incremental line index** are gated on the baseline showing #2/#4 dominate. The text
  store stays flat `Arc<[u8]>`; a rope/gap-buffer swap is deferred until a benchmark shows buffer mutation
  actually dominates (MB files), and then goes behind a `TextStorage` trait that seals coordinates to **byte
  offsets**, with the concrete impl **injected from the frontend** so `editor-core` stays dependency-free.
- **Reason:** ropey is not in the build (core has no `[dependencies]`), so "keep ropey" was never the
  question — and at daily-driver sizes a buffer copy is tens of µs while a full re-parse/redraw dominates, so
  a storage rewrite is the wrong first move (RFC-0012: decide perf *after* measurement; anti-patterns PERFS).
  Measure-first applies to *tradeoff* choices (C/D/storage); a pure-win cache (A) and a missing feature (B)
  do not wait on numbers. Sealing coordinates in `TextStorage` keeps a future rope's char/line model from
  leaking into Edit/anchor/undo semantics — the part [D-039] says to churn carefully.
- **Re-evaluate if:** the baseline contradicts the hypothesis (buffer #1 dominates at daily-driver sizes), or
  files routinely reach MB scale — then storage moves up and `TextStorage` + a measured rope-vs-gap-buffer
  choice lands.
- **Amended 2026-12-09 (RFC-0042 accepted, D-083).** The `TextStorage` trait injected from the frontend is
  replaced by a concrete core value type `Text` (no crate, so nothing to inject); the sealing of coordinates to
  byte offsets stays. Measure-first stands: only D-083's slice 1 (whole-buffer scans off the keystroke path) is
  scheduled; its block store waits for RFC-0026's trigger.
- Refs: [../docs/operations/testing-and-benchmarks.md](../docs/operations/testing-and-benchmarks.md), [../docs/design/render-and-frontends.md](../docs/design/render-and-frontends.md), RFC-0012, D-039, DEP-ROPE.

## D-043 — Parity is a machine-derived census of pinned upstreams; humans classify, never enumerate · decided
- **Decision:** `docs/parity/*.md` loses source-of-truth status. The source becomes
  `spec/parity/inventory/<editor>/*.yaml`, generated by `tools/parity/extract_*.py` from upstreams pinned by
  **peeled commit SHA** in [spec/parity/upstreams.yaml](parity/upstreams.yaml) and materialised into a
  gitignored cache (upstream files are never vendored: ruse is MIT, Vim ships under the Vim license, Emacs
  under GPL-3.0 — we extract facts, not files). Three rules bind it: **(1) discovery strict / classification
  lazy** — every item in the declared census scope must be enumerated at the pin (blocking), while
  `status: unclassified` is a legitimate resting state; **(2) classification is locked at SURFACE
  granularity** — a surface is opened whole or not at all; **(3) source of record is per item type, not
  uniform** — options come from runtime introspection, ex-commands from the static table, per-mode keys from
  `runtime/doc/index.txt`, and behaviour only from execution. `verified` is reserved for an item a
  differential fixture proved against the pinned oracle; corroboration between two documents is
  `attestation`, not verification. Enforced by `ruse gov parity_discovery`; counts and their **method** are
  recorded in [spec/parity/coverage.yaml](parity/coverage.yaml).
- **Reason:** every prior governance gate validated the spec's *internal* consistency — parity_coverage
  (parity → PRD), capability_coverage (ruse-native surface), design_backing (depth) — so nothing could see
  outside `spec/`. A hand-authored catalog of 211 IDs reported 100% coverage while omitting an entire
  dimension of the Vim input model: modes were tabulated as *transitions* (enter/exit keys) rather than as
  the eight disjoint keymap namespaces `runtime/doc/map.txt` declares, so the unmatched-key policy, state
  ownership and return semantics had nowhere to live and `C-INPUT` grew a three-axis state machine with
  Insert as a special case. Because ruse's constitution puts spec above implementation, a wrong parity item
  does not stay a documentation bug — it hardens into a wrong requirement. The first Neovim census found
  **1,788 items at v0.12.4** against those 211, which is the size of the gap the old gate could not express.
  Per-item-type sourcing is empirical, not stylistic: `nvim_get_commands({builtin:true})` returns 1 item
  (documented but unimplemented), while options agree exactly between runtime and static table.
- **Re-evaluate if:** the oracle layer proves unworkable — three harnesses were prototyped and three corrupted their own first
  observation (`vim -es` reports the harness's Ex mode from `mode()`; `emacs --batch` hangs forever on
  `read-from-minibuffer`; `execute-kbd-macro` under `--batch` silently empties the buffer on a plain `M-d`),
  so `oracle_selftest` gates the fixture corpus and `undo` is comparable vim↔nvim only. (The Emacs
  *denominator*, listed here as blocking when this decision was taken, was resolved by **D-044**; the Emacs
  *oracle* remains blocked and still needs a pty-hosted `emacs -nw` — the two were separate problems and
  only the second was ever about batch mode.)
- **Amended 2026-12-27 (#2576) — rule (2) has one exception.** The `neovim/option` surface is opened item by
  item, and only by the default ratchet of `ruse gov parity_discovery`, until #2840 classifies it whole. The
  ratchet compares ruse's default of every option it can see (a config key's, else the `:set` table's) with
  the pin's, and an option whose defaults differ must be `intentionally-different`, with its row in
  `docs/parity/neovim.md`. On that surface an item may be classified only where the ratchet compares it, or
  when the checker's `RATCHET_LISTED` names it with its record (`splitbelow`/`splitright`, which have no
  option yet, #2836). Every other surface keeps rule (2) unchanged. Why: the ratchet has to classify the
  deviations it finds, and under rule (2) that meant classifying all 379 options at once. The lock's
  concern, an omission hiding in the part nobody looked at, does not apply here, because the ratchet looks
  at every option with a ruse default.
- Refs: [parity/upstreams.yaml](parity/upstreams.yaml), [parity/coverage.yaml](parity/coverage.yaml), [../docs/parity/README.md](../docs/parity/README.md), D-007, D-033, D-044, F-003, C-INPUT, VIM-MODE-6.

## D-044 — The Emacs census baseline is the scope list itself; its commands are derived, not enumerated · decided
- **Decision:** the Emacs denominator that D-043 left blocking is resolved as follows. The baseline is
  **`emacs -Q --batch` plus `require` of exactly the libraries in `census_scope.include`** — the load set IS
  the scope list, so it is deterministic and reviewable, and widening it means editing a list that already
  requires a per-path reason. The **command** surface has *no independent denominator*: it is DERIVED from
  `key_binding` (a command reachable from no bound key in an in-scope keymap is not a parity surface), and
  every item carries `derived_from: key_binding` to keep that visible. Emacs surfaces are `R`-primary
  (`keymap`, `key_binding`, `command`, `option`, `hook`) with one `D`-primary exception, `keymap_tier`,
  because no runtime call returns the active-keymap precedence as an ordered list. Since an `R`-primary
  census has no tree to diff against, each generated document declares `derived_from: runtime-binary` +
  `binary_version`, and `ruse gov parity_discovery` FAILS when that version does not match the pin's
  `version_label`; the build is not byte-identical to the pinned commit and says so
  (`binary_identity: unverified-build`). Pseudo-events (`<menu-bar>`, `<tool-bar>`, mouse, `<remap>`) are
  enumerated, never dropped — discovery is strict — but carry `event_class` so a family claiming *keyboard*
  parity selects `key` alone. Every binding also carries `namespace_group` ∈ {core, minibuffer, major-mode}.
- **Reason:** D-043 recorded three candidate baselines differing by multiples (`emacs -Q` + mapatoms = 3,011
  commands; `(interactive` across the tree = 12,087; defcustom = 9,371) and concluded no number was
  defensible. Both halves were the wrong question. The three candidates were three guesses at "how much
  Emacs is Emacs" — a question `census_scope.include` already answers — and "how many commands exist" is
  unanswerable *because* a command nobody can reach is not a surface. Asking instead which commands a key
  reaches yields one number, 803. The check that this cut is honest rather than convenient is that every
  Emacs surface then lands beside its Neovim counterpart instead of dwarfing it: core keyboard namespaces
  1,106 vs `mode_key` 708, minibuffer 233 vs `cmdline` 59, commands 803 vs `ex_command` 557, options 434 vs
  374, hooks 106 vs `event` 141. Editor semantics is about the same size in both editors, which the 12k
  figure made impossible to see. Two guards earned their place immediately: the load-failure check caught
  that `indent.el`/`paragraphs.el` carry no `provide` form and cannot be required (a silent short
  denominator), and the basename-set scope replaced a regex because elisp treats `(` and `|` as literals, so
  a PCRE-shaped pattern would have censused zero and looked successful.
- **Consequence:** the census produced a structural finding, not just counts. **613 keyboard bindings live
  in major-mode maps and have no Vim counterpart at all** — Vim selects a namespace by editor STATE, Emacs
  by what the BUFFER is. That is recorded as CONCEPT-KEYMAP-DISPATCH, and unlike the other entries in
  `concepts/irreconcilable.yaml` it resolves toward **absorption**: the layered model strictly contains the
  disjoint one, so a router built layered yields Vim's eight namespaces as the depth-1 case.
- **Re-evaluate if:** ruse targets Emacs *applications* rather than Emacs editor semantics (Org, Magit,
  Gnus), at which point the scope exclusions — not the baseline — are what must change, and the question
  becomes substrate adequacy rather than parity (HOLE-SUBSTRATE-UNTESTED); or the pinned tree is fetched and
  `S`-corroboration contradicts an `R`-derived surface.
- Refs: [parity/upstreams.yaml](parity/upstreams.yaml), [parity/families.yaml](parity/families.yaml), [parity/concepts/irreconcilable.yaml](parity/concepts/irreconcilable.yaml), D-043, F-016, C-INPUT.

## D-045 — Keymap resolution is one ordered layer stack; Vim's eight namespaces are its depth-1 case · decided
- **Decision:** `C-INPUT` resolves a key against an ORDERED STACK OF KEYMAP LAYERS, consulted highest-rank
  first until one binds. Each layer carries its own `unmatched_key` policy, its own owned state, and a rank;
  a layer may declare `sealed`, meaning resolution stops there instead of falling through. The three input
  profiles are then configurations of one mechanism, not three mechanisms:
  **Vim Style** installs its eight namespaces as eight `sealed` layers of which exactly one is active,
  selected by editor state — a depth-1 stack, which is what makes VS-OBL-1..4 remain literally true.
  **Emacs Style** installs the nine-tier stack (`overriding-terminal-local-map` → … → `global-map`)
  unsealed, selected by what the buffer is. **Derived maps** (one mode = another plus a diff) are a depth-2
  stack `[override, base]`, which may be collapsed at build time as an optimisation but is not a separate
  feature. `config-schema` `keymap.<namespace>` ×8 stay exactly as they are: they are the Vim profile's layer
  overlays, and an Emacs profile adds its own keys rather than renaming these.
- **Reason:** the layered model strictly CONTAINS the other two, so building it costs one implementation and
  building the disjoint one costs two. That is not an aesthetic claim — it is what three censuses show.
  Neovim's `map.txt` declares eight disjoint namespaces (`nvim.mapmode.*`, 8 items). Emacs's precedence stack
  is nine tiers (`emacs.keymaptier.*`), and **613 of its 1,952 keyboard bindings live in major-mode maps** —
  a tier Vim's model has no seat for at all, because Vim selects a namespace by editor STATE while Emacs
  selects one by what the BUFFER is. Helix arrived independently at a third arrangement: `Select` is
  `normal.clone()` + `merge_nodes(overrides)`, 301 inherited bindings under a 33-binding diff. Read
  carelessly that is a third dispatch model; read correctly the merge is BUILD-TIME, so at dispatch each
  Helix mode is one flat map — Vim's depth-1 case again, and in layer terms simply a depth-2 stack collapsed
  early. A disjoint router must either duplicate those 301 bindings or grow a bespoke inheritance feature;
  a layered router expresses it for free. No oracle is required to take this decision: all three facts are
  structural, attested by the census at each pin, and none of them is a behavioural claim.
- **Consequence:** F-003 is restated as the layer router with the Vim profile as its first configuration.
  `crates/core/src/editor.rs` `Mode { Normal, Insert, Visual { line } }` is the shape this replaces — three
  variants for eight namespaces is why `apps/tui/src/input.rs` handles Insert as an `if mode == Mode::Insert`
  early return ahead of a single `Feed::Ignored` fallthrough, i.e. one `closed/ignore` policy standing in for
  five `open` ones. The cost of adopting the layer model rises sharply once F-003 ships a disjoint router,
  which is why the decision is taken now rather than when the Emacs profile is scheduled (F-016, ecosystem).
- **Re-evaluate if:** a profile needs resolution that is not a total order over layers — the known candidate
  is Vim's Lang-Arg, which TRANSLATES a key and re-dispatches rather than binding it (CONCEPT-LANG-ARG,
  still `pending`); if re-dispatch cannot be expressed as a layer that rewrites and yields, the stack needs a
  second mechanism and this decision is incomplete rather than wrong.
- Refs: [parity/concepts/irreconcilable.yaml](parity/concepts/irreconcilable.yaml), [parity/contracts/keymap-layers.yaml](parity/contracts/keymap-layers.yaml), [parity/contracts/vim-style.yaml](parity/contracts/vim-style.yaml), D-043, D-044, F-003, F-016, C-INPUT, C-EDITLANG.

## D-046 — Keymap priority is TWO axes (scope, provenance), not one eight-tier list · decided
- **Decision:** the "priority ABI" of [architecture §1.4](../docs/architecture/architecture.md) is split into
  two independent axes, and `C-INPUT` resolves them in this order:
  1. **Scope** — *which keymaps are consulted at all, and in what order.* This is D-045's ordered layer
     stack, and it absorbs ABI tiers **1–3** (temporary state → active widget/view → buffer-local mode)
     as three ranks of one stack. Old tier 3's V-28 "ordered sub-list, not flat" stops being a special
     case: sub-list members are simply more layers.
  2. **Provenance** — *when two sources bind the same key **within one layer**, whose binding wins.*
     This is ABI tiers **4–8** (workspace → user → plugin-explicit → plugin-suggested → built-in), and it
     stays exactly as D-008 left it: principle locked, exact ordering open.
  A binding therefore carries a `(layer, provenance)` pair. Resolution walks layers by rank (D-045); within
  the layer that binds, provenance decides the winner; `unmatched_key` and `sealed` are properties of the
  layer, never of a provenance tier.
- **Reason:** the one-list form makes the two questions look like one, and that is why the *whole* of D-008
  has been open since it was written. Tiers 1–3 are now attested by three censuses — Neovim's eight
  namespaces, Emacs's nine buffer-selected tiers, Helix's derived mode — and need no plugin to validate.
  Tiers 4–8 are about who *registered* a binding, a question no upstream census can answer and which
  genuinely waits on F-016. Splitting the axes lets the evidence-backed half close now instead of being
  held open by the half that cannot be validated yet. It also removes a live hazard: two models of one
  mechanism existed in the spec — `keymap-layers.yaml` (rank/sealed/unmatched_key) and the priority ABI
  (eight tiers) — neither citing the other, so F-003 would have implemented whichever its author read first.
- **Consequence:** INV-PRIORITY is restated over the two axes rather than the flat tier list; D-008 is
  narrowed to provenance only and remains `open` there. `keymap-layers.yaml` gains the provenance field as
  a declared NON-goal of the layer primitive, so the contract is explicit about the axis it does not own.
  Static conflict detection (INV-PROFILE-ISOLATION) is unchanged and now has a sharper definition of
  "same priority": same layer **and** same provenance tier.
- **Re-evaluate if:** a real profile needs provenance to reorder *layers* rather than bindings within one —
  e.g. a plugin that must install a whole layer above the user's. That would make the axes interdependent
  and this split would need a joining rule rather than two independent orders.
- Refs: D-008 (narrowed), D-045, INV-PRIORITY, INV-PROFILE-ISOLATION,
  [parity/contracts/keymap-layers.yaml](parity/contracts/keymap-layers.yaml),
  [../docs/design/input-engine.md](../docs/design/input-engine.md), F-003, F-016, C-INPUT.

## D-047 — The kernel editing primitive is (selection-set, operation); Vim is its resolve-first case · decided
- **Decision:** the kernel editing-language primitive (`C-EDITLANG`) is a pair **(selection-set, operation)** — where the `operation` carries D-025's re-parameterizable **change-intent** (operator + count + motion/text-object) and the `selection-set` is D-027's `Selection` (anchor-based carets, each carrying `Range{kind, inclusivity}`). It is NOT a bare *resolved* pair and NOT an operator-with-pending-motion state machine. Operator-pending is the window in which the change-intent is named but its selection not yet RESOLVED — a deferred, possibly-invisible selection build, not a flag on one shared state machine (evil-mode ships exactly this). The two grammars are two policies over the one primitive: the **Vim profile** resolves the selection from the motion, applies the operation, and drops the selection; the **selection-first profile** establishes the selection first and PERSISTS it across the operation. `CONCEPT-OP-PENDING` is `unified` on this primitive. **D-047 does not supersede D-025/D-027 — it names the primitive their engines compose into**, so the recipe (dot-repeat), the count channel, and the linewise/blockwise kind are all carried by the pair, not discarded by it.
- **Reason:** F-003 ships in the MVP and `input.rs` must rewire operator-pending; without the primitive fixed, op-pending is re-baked as a flag on the one shared state machine — the exact defect the census (D-043) was built to expose. The primitive is decidable now because it is a DESIGN choice that strictly contains both grammars, and its Vim column is verifiable against the usable nvim oracle.
- **Evidence asymmetry (explicit, not laundered):** the Vim column of the observables OBS-BARE-MOTION and OBS-SELECTION-PERSISTENCE is observed against nvim. The selection-first column is NOT — Helix is `role: reference` (`prd: []`, no compatibility promise), and the observables' own `needs_oracle` fields record that a keymap census cannot encode what a motion does to a live selection. That runtime observation stays open as `HOLE-SELECTION-BEHAVIOUR`; no fixture claims the selection-first column verified. D-047 commits ruse's primitive plus the Vim default on observed evidence and records the selection-first side as documented-only reference.
- **Consequence:** fixes C-EDITLANG's primitive STRUCTURE and unblocks `C-INPUT` (operator-pending) + `F-003`'s keymap router — `input.rs` may rewire operator-pending as a deferred change-intent that RESOLVES to a selection, never a flag. Because the change-intent (D-025) is retained unresolved, **Vim dot-repeat replays it** (re-runs the motion at the new cursor); that is not deferred. `D-EDITLANG-DOT-REPEAT` is therefore scoped to the **selection-first** repeat semantics only (last edit re-applied per current selection), which the Vim primitive does not need. **Count** has a home — it is part of the change-intent; only its cross-profile SEMANTICS (multiplier vs prefix-arg) stay `CONCEPT-COUNT-VS-PREFIX` (pending, profile-scoped), so D-047 fixes the count CHANNEL, not its interpretation. **Kind** (charwise/linewise/blockwise) lives on the Selection (D-025 `Range{kind}`), so register-type round-trips. `FAM-EDIT-SELECTION` verification and the Helix oracle remain open (`HOLE-SELECTION-BEHAVIOUR`).
- **Re-evaluate if:** a built Helix oracle observes selection-first behavior the primitive cannot express without a phantom stage (it turns out NOT to contain both grammars); OR `CONCEPT-COUNT-VS-PREFIX` resolves toward a count/prefix input that is neither part of the change-intent nor the selection — a third dispatch channel the pair cannot carry.
- Refs: D-025 (change-intent this primitive carries), D-027 (the Selection type), D-043, D-045, D-046, [parity/concepts/irreconcilable.yaml](parity/concepts/irreconcilable.yaml), [parity/contracts/vim-style.yaml](parity/contracts/vim-style.yaml), C-EDITLANG, C-INPUT, F-003, F-023, OBS-BARE-MOTION, OBS-SELECTION-PERSISTENCE.

## D-048 — Lang-Arg is a pre-dispatch translation stage, not a resolution layer · decided
- **Decision:** Vim's Lang-Arg (`lmap`, the 8th keymap namespace, `nvim.mapmode.lang`) is realised as a
  **translation stage that runs BEFORE keymap resolution** (accepting RFC-0013), not as a layer in the
  D-045 stack. When the active context is Lang-Arg-eligible — **Insert, Command-line, or a command
  reading a single character** (`f`/`t`/`F`/`T`/`r`) — a decoded key is looked up in the active language
  map; if it maps, the mapped key **replaces** the input and is dispatched **as literal input, exactly
  once** (never re-translated). Everywhere else the stage is inert, so `d` stays `d` (acceptance #2). This
  answers D-045's own re-evaluation trigger (KL-Q-LANG-ARG): a layer that TRANSLATES-and-yields would make
  `resolve` non-total; a pre-dispatch stage keeps `resolve` **total** (it is a preprocessor that always
  yields a concrete key, never a partial resolution) and the work **bounded** (INV-FAIL-BOUNDED: one
  lookup, one substitution — a cyclic map `a→b`, `b→a` cannot loop because the RHS is literal). Terminal
  IME composition is a **different, disjoint mechanism** (acceptance #3): it delivers composed TEXT on the
  paste/IME no-keymap path, which never enters the stage — so a given unit of input is translated by AT
  MOST ONE of {terminal IME, lmap}, never both. Runtime population is `:lmap`/`:lunmap`; `i_CTRL-^` toggles
  the map (one boolean for MVP). `keymap.lang` is the persistent form (already in `config-schema`); no
  config-file loader is built (none exists for any `keymap.*` key yet).
- **Reason:** `C-INPUT`/F-027 promised the namespace but D-045 had no re-dispatch stage where a translation
  layer could sit, and the terminal may already apply an IME — the tension recorded as CONCEPT-LANG-ARG
  (`pending`, blocked F-027, the last MVP feature). Modelling it as a resolution layer that yields was
  rejected precisely because it breaks totality and invites unbounded re-dispatch (the hazard D-045
  flagged); a pre-dispatch stage contains the feature without touching the layer stack (`keymap.rs`
  `resolve` is unchanged). Deferring to the terminal IME entirely was rejected because `lmap` is a targeted
  parity namespace that works without any terminal IME (over SSH, in tests).
- **Re-evaluate if:** a profile needs a multi-key RHS whose intermediate keys must themselves re-enter
  resolution (not just be queued literally), or the per-context iminsert/imsearch model proves that one
  global boolean is observably wrong — either would extend the stage, not overturn the pre-dispatch shape.
- Refs: [../docs/rfc/accepted/RFC-0013-lang-arg-translation-stage.md](../docs/rfc/accepted/RFC-0013-lang-arg-translation-stage.md), D-045, D-046, [parity/concepts/irreconcilable.yaml](parity/concepts/irreconcilable.yaml), [parity/contracts/keymap-layers.yaml](parity/contracts/keymap-layers.yaml), INV-FAIL-BOUNDED, C-INPUT, F-027, nvim.mapmode.lang.

## D-049 — The Emacs profile: prefix-arg is profile-scoped, mark-ring is a C-POSHIST container · decided
- **Decision:** Emacs Style (F-012) is a CONFIGURATION of decided machinery, not a second engine (accepting
  RFC-0014). Two pending tensions are resolved:
  - **CONCEPT-COUNT-VS-PREFIX → profile-scoped.** The kernel carries ONE raw prefix value on the D-047
    change-intent (`prefix: None | Numeric(i64) | Raw(u32)`, `Raw(n)` = `C-u`×n = 4ⁿ). The **Vim profile**
    folds it into the engine multiplier (`count1 × count2`, unchanged); the **Emacs profile** passes it
    OPAQUE to the resolved command via the Context, which interprets it (`C-u C-f` repeats; `C-u C-SPC`
    pops the mark — no repetition, which a Vim count could never express). One channel, two interpretation
    policies; INV-CMD-SEMANTIC holds (the command's identity is unchanged, only the argument's reading).
  - **CONCEPT-POSITION-HISTORY → unified on C-POSHIST (D-027).** The Emacs mark ring is a per-buffer
    `Ring<Selection>` (pop-rotate: `C-SPC` push, `C-u C-SPC` pop), the global mark ring a global
    `Ring<Selection>`, and Vim's jumplist a `CursoredList` — one anchor-backed `Selection` primitive with
    different membership/traversal policies. The mark IS the region anchor (Emacs's dual role), a
    one-caret degenerate selection (NAT-5), so the two never drift.
  - **Keymap** is D-045's ordered layer stack in its Emacs arrangement: the nine `emacs.keymaptier.*` tiers,
    unsealed, buffer-selected; `C-x`/`C-c` are prefix keymaps the router resolves INTO. `M-x` reuses the
    C-COMMAND registry (F-004). Kill ring is D-026's view over C-REGISTER.
- **Reason:** F-012 was NOT-READY only on these two `pending` concepts; both became decidable because the
  substrate that decides them already shipped (D-047 fixed the count CHANNEL, D-027 the position-history
  containers), so what remained was a per-profile POLICY, not a kernel shape. Deciding them now, before the
  profile hardens, is the point of the risk register (irreconcilable.yaml).
- **Re-evaluate if:** a real command needs a prefix argument that is neither the Vim multiplier nor an
  opaque Emacs value (a third interpretation the channel cannot carry); or a position-history surface needs
  a container beyond {NamedMap, Ring, CursoredList}.
- Refs: [../docs/rfc/accepted/RFC-0014-emacs-input-profile.md](../docs/rfc/accepted/RFC-0014-emacs-input-profile.md), D-045, D-026, D-027, D-047, RFC-0004, [parity/concepts/irreconcilable.yaml](parity/concepts/irreconcilable.yaml), INV-CMD-SEMANTIC, INV-PROFILE-ISOLATION, F-012, C-COMMAND, C-POSHIST.

## D-050 — Caret gravity: the Emacs profile's caret is between-character, not Vim's on-character · decided
- **Decision:** A caret's rest-relative-to-text is a View-local **`CaretGravity{OnChar, BetweenChar}`**
  policy selected by the input profile, orthogonal to `Mode`. **Vim/Neovim = `OnChar`** (Normal-mode caret
  rests ON a char; line/buffer end = last char). **The Emacs profile = `BetweenChar`** (Emacs point; end =
  the slot after the last char, as Vim Insert already does). The Normal-mode on-character clamps in
  `commit()`/`plan`/motion — chiefly the edit clamp that pulls point off the after-last slot, plus the
  horizontal-motion end clamp and the `curswant` end column — are gated on `CaretGravity::OnChar`, so the
  Vim path stays byte-identical and the Emacs profile stops landing one column short on edits.
- **Reason:** The Emacs parity comparator (`apps/tui/tests/emacs_parity_compare.rs`) against pinned
  emacs-30.2 shows ~half its divergences trace to this single cause: the Emacs profile drives the core in
  `Mode::Normal`, so Vim's on-char edit clamp fires on Emacs edits it should not govern. Modelling the
  difference as a *property the profile selects* (gravity), not `Mode::Insert` reuse (which drags in
  blockwise-insert / replace-stack / dot-repeat / undo-grouping) and not an `is_emacs_profile` boolean in
  the core (which encodes identity where the property belongs), is the only shape that stays correct as more
  profiles and frontends consume the caret. Acceptance = the caret-family fixtures flip divergent→verified
  with the Vim/Neovim comparator + full suite unchanged.
- **Re-evaluate if:** a profile needs a THIRD caret model (e.g. a full `virtualedit=all` free caret past
  line end); or gravity must vary WITHIN a profile by mode in a way `Mode` + `CaretGravity` cannot jointly
  express.
- Refs: [../docs/rfc/accepted/RFC-0015-emacs-caret-gravity.md](../docs/rfc/accepted/RFC-0015-emacs-caret-gravity.md), [../docs/design/emacs-cursor-and-mark-fidelity.md](../docs/design/emacs-cursor-and-mark-fidelity.md), D-049, D-003, RFC-0004, RFC-0014, INV-DOC-VIEW, INV-PROFILE-ISOLATION, F-012.

## D-051 — An Emacs operation that diverges from its Vim counterpart is a distinct Command, not a profile-gated shared one · decided
- **Decision:** When an Emacs-profile command differs from the Vim command it superficially resembles in
  **more than caret gravity** — a different edit-vs-yank policy, a different motion target, or a mark
  side-effect — model it as its own `Command` variant that the Emacs registry (`emacs_command_by_name` /
  the key bindings) maps onto, rather than adding a profile/`is_emacs` signal to `View` and branching shared
  planners on it. The core stays profile-agnostic: a `Command` carries its full semantics (D-047), and the
  PROFILE is expressed by WHICH commands its keymap resolves to (D-049 "Emacs is a configuration"). Caret
  gravity (D-050) remains the one exception — it is a genuine cross-cutting caret PROPERTY, not per-command.
  Established by `DeleteForward` (Emacs `delete-char`/`C-d`, no kill-ring write) and extended to `EmacsYank`
  (paste + set the mark at the insertion start) and `EmacsBufferEdge` (absolute buffer start/end + push the
  mark) — all three differ from Vim `x`/`p`/`gg`/`G` in target, cursor, or mark.
- **Reason:** Family 3 of the parity comparator needed `yank` and the buffer jumps to set/push the Emacs
  mark. They route through Vim-SHARED commands (`Paste`, `Move(GotoLine/LastLine)`), so a profile signal on
  `View` was one option — but these ops also diverge in TARGET (Emacs buffer jumps go to absolute 0/len, not
  Vim's first-non-blank line) and CURSOR, so they are genuinely different commands, not the same command
  under a flag. Distinct commands keep the divergence in the command layer (where D-047 already puts
  semantics), keep every shared planner branch-free, and avoid encoding profile identity in the core. The
  `View` mark field is already Emacs-only, so no Vim command reads or writes it.
- **Re-evaluate if:** the count of Emacs-only command variants grows large enough that a profile signal +
  shared-planner gating would materially cut duplication (a scaling threshold, not a correctness one); then
  introduce the signal and collapse the variants, superseding this.
- Refs: [../docs/rfc/accepted/RFC-0016-emacs-command-divergence.md](../docs/rfc/accepted/RFC-0016-emacs-command-divergence.md), [../docs/design/emacs-cursor-and-mark-fidelity.md](../docs/design/emacs-cursor-and-mark-fidelity.md), D-047, D-049, D-050, D-026, D-027, INV-CMD-SEMANTIC, F-012.

## D-052 — Conceal is presentation-only with reveal-at-point; default off, auto-markers for prose · decided
- **Decision:** In rich in-buffer rendering (F-031), **conceal hides a buffer range from layout but never
  mutates the document** (INV-DOC-VIEW): selection, yank, and operators act on the buffer bytes, not the
  concealed display (you copy the raw `**`/`[[…]]`). An element is **revealed** (its markup shown, editable)
  iff the caret lies within the element's grammar-node extent — practically, reveal every concealable range on
  the caret's source line (Vim `concealcursor` unset on the current line; Emacs org markers appear when point
  is on them). A search hit (`n`/`N`) or a diagnostic span inside a concealed range **force-reveals** that
  element regardless of the caret. Horizontal motion steps over an un-revealed concealed range to its far
  edge; vertical motion keeps a **display** goal column (`goal_col: CellCol`). Config `render.conceal =
  off | markers | full`, **default `off` globally, auto-`markers` for `.md`/`.org`** buffers, resolved through
  the config/census path (D-042), user-overridable per buffer.
- **Reason:** A code editor must show raw bytes by default (surprise-free), so conceal is opt-in and prose-only
  by default. Reveal-at-point is the one rule that makes editing rendered markup bearable (you can always get
  at the syntax under the caret); modelling conceal as presentation-only keeps the document hash invariant
  across render frames (F-031 acceptance #2) and keeps every mutation path (yank/operator/undo) reasoning about
  bytes, not display. A display goal column (not the legacy char column) is required for `j`/`k` to behave
  across lines whose concealed/virtual content differs — this also fixes the pre-existing char-vs-cell column
  split (motions counted char columns while the caret was drawn in cell columns). Acceptance = the F-031
  conceal/reveal/yank fixtures + the P1–P6 layout-coordinate property tests.
- **Re-evaluate if:** reveal-on-caret-*line* proves too eager in dense prose (fall back to reveal-on-*element*
  only); or a filetype needs a third caret-over-conceal policy that `conceallevel` + reveal-extent cannot
  express.
- Refs: [../docs/design/rich-rendering.md](../docs/design/rich-rendering.md), D-042, D-054, INV-DOC-VIEW, F-031, CAP-DECORATION.

## D-053 — Inline graphics is a capability ladder (Kitty > Sixel > iTerm2 > None), lowered with degradation · decided
- **Decision:** Inline images (F-031) are detected as a **ledger ladder** `Capability::InlineGraphics =
  {Kitty > Sixel > iTerm2 > None}`, not a bool, extending the F-010 capability ledger (RFC-0005). Detection:
  **Kitty** graphics via an `APC _G` transmit-and-query, **Sixel** via the DA1 reply param `4`, **iTerm2** via
  the `$TERM_PROGRAM` env-hint; precedence UserOverride > Probed > EnvHint > Default (the existing ledger rule),
  with `RUSE_GRAPHICS=off|kitty|sixel|iterm2` as the override. **When several are present, prefer the highest
  rung (Kitty first);** Kitty is the first protocol implemented, Sixel second. Cell pixel size (to size an
  image to N cells) is queried with `CSI 14 t`/`CSI 16 t` on the DA1-fenced batch. The tier is **pinned per
  client-view** (INV-RENDER-PROFILE); an image lowers **real image → Unicode preview → labelled placeholder**
  along the degradation ladder (INV-CAP-DEGRADE), and a runtime lowering failure falls to the compatibility
  rung rather than tearing the screen. Untrusted image bytes are decoded in a size-bounded step (dimensions
  bounded before allocation — no decode-bomb OOM).
- **Reason:** Terminal graphics support is genuinely fragmented ("works some places, not others"), which is
  precisely the case INV-CAP-DEGRADE exists for: the feature degrades in quality, never disappears. Modelling
  it as a ledger ladder (like `KeyEncoding`) rather than a bool lets detection, precedence, override, and
  per-client-view pinning reuse the exact F-010 machinery, and keeps a plain terminal fully usable (placeholder
  with alt+dimensions). Kitty-first because it is the most capable and widely supported modern protocol; Sixel
  second for legacy breadth. Acceptance = F-031 acceptance #3 (same buffer, two profiles: real image vs
  placeholder).
- **Re-evaluate if:** a fourth protocol appears, or the GUI backend (F-018) makes native raster the primary
  path and the terminal ladder becomes one lowering among several.
- Refs: [../docs/design/rich-rendering.md](../docs/design/rich-rendering.md), [../docs/rfc/accepted/RFC-0005-terminal-capability.md](../docs/rfc/accepted/RFC-0005-terminal-capability.md), [../docs/rfc/accepted/RFC-0009-render-model.md](../docs/rfc/accepted/RFC-0009-render-model.md), D-015, INV-CAP-DEGRADE, INV-RENDER-PROFILE, F-031, F-010, CAP-GRAPHICS.

## D-054 — A second render tier reactivates only the TUI-local layout pass, not the full render IR · decided
- **Decision:** Rich in-buffer rendering (F-031) is a second render **tier within the one TUI**, not a second
  frontend — so it is an RFC-0012 re-boundary trigger that reintroduces **only** a TUI-local **layout pass**
  (buffer bytes + decorations → display cells) plus the **decoration model** (the in-line facet of RFC-0009's
  Semantic View Model). The backend-neutral, serializable, `schemaVersion`-carrying **multi-frontend Render
  Tree stays deferred** until a real second frontend (GUI, F-018). The layout pass is an internal lowering
  step, **not** the versioned wire IR; the decoration model is a strict subset of the eventual IR, so this
  forecloses nothing. Recorded as RFC-0009 Addendum A.
- **Reason:** The full multi-frontend IR earns its serialization/versioning/backend-neutrality cost only when a
  second backend exists to lower it (RFC-0012's deferral rationale). But conceal/virtual-text/images cannot be
  built without *some* layer between bytes and cells — today `paint_pane` and `cursor_cell` each re-derive
  layout from raw bytes and would drift the moment a byte range is hidden or a virtual cell inserted.
  Introducing just the layout pass (single-frontend, TUI-local) unblocks F-031 without resurrecting the
  deferred machinery or smuggling in an unbounded DOM (D-014's fear). Acceptance = F-031 ships on the layout
  pass while the multi-frontend tree remains unbuilt; the slice-0 identity refactor proves the pass is a pure
  reshaping (byte-for-byte identical output with conceal off — P6).
- **Re-evaluate if:** the GUI backend (F-018) lands — then §§1–7 reactivate in full and the layout pass is
  re-expressed as the TUI lowering of the shared Render Tree; superseding this requires superseding it together
  with the RFC-0009 deferral, never editing the addendum alone.
- Refs: [../docs/rfc/accepted/RFC-0009-render-model.md](../docs/rfc/accepted/RFC-0009-render-model.md), [../docs/rfc/accepted/RFC-0012-collapse-to-two-crate-editor.md](../docs/rfc/accepted/RFC-0012-collapse-to-two-crate-editor.md), [../docs/design/rich-rendering.md](../docs/design/rich-rendering.md), D-014, D-052, D-053, INV-RENDER-IR, INV-DOC-VIEW, F-031, F-018, CAP-DECORATION.

## D-055 — Vim macros record RAW KEYSTROKES into the shared a-z registers, replayed by re-feeding the input engine · decided
- **Decision:** Macro recording (`q{a-z}` … `q`) captures the literal `KeyEvent` stream and stores it as **raw
  bytes** in the SAME named a-z registers as yank/paste (`register.rs`); replay (`@{a-z}`) reads those bytes,
  decodes them back to `KeyEvent`s, and **re-feeds the input engine** as if the keys were re-typed. Macros are a
  DISTINCT mechanism from dot-repeat and the F-022 command trace, both of which record RESOLVED `Command`s
  (`ChangeIntent`/`Feed::Replay`, `recorded: Vec<Command>`) — the wrong granularity, since a macro must replay
  mode changes, counts, insert-mode text, and partial-then-completed sequences verbatim. The keystroke stream is
  the ONLY faithful unit. Raw keys ride the frontend (a session record buffer + a replay key-queue drained
  before `event::read()`); a small new core accessor `EditorState::set_register_raw(name, bytes)` lets the
  frontend write the shared register (today `registers()` is read-only). A key ↔ bytes codec
  (`apps/tui/src/keys.rs`) is new: `pty::encode_key` is one-way and lossy, so it cannot be reused.
- **Reason:** Recording keystrokes (not commands) makes a macro containing `.` re-feed the literal `.` key,
  resolving against whatever the last change is at REPLAY time — which is exactly Vim's behaviour and directly
  answers the open concern noted at D-025 ("ChangeIntent serialization when a macro contains `.`"): there is no
  ChangeIntent to serialize, so the concern dissolves. Sharing the a-z registers (rather than a private macro
  store) preserves the Vim identity that a register is one thing: `"ap` pastes a macro's keys as text, and
  yanked text can be executed as a macro — parity a separate store would break. The codec's slice-1 alphabet
  (printable UTF-8; Esc/CR/Tab/BS; Ctrl-a..z) covers the vast majority of real macros; arrows/Fn/Alt encode to a
  reserved, decode-tolerant escape so extending the alphabet later is backward-compatible.
- **Re-evaluate if:** registers gain cross-session PERSISTENCE (a serialized register format would need to pin
  the raw-key byte encoding as a stable on-disk contract — promoting this from architecture to a persistent
  format/contract decision); or if a non-keystroke frontend (GUI, F-018) needs to record macros without a
  `KeyEvent` stream, at which point the recording unit is re-examined at the command/intent layer.
- Refs: [../docs/design/macros.md](../docs/design/macros.md), [../docs/rfc/accepted/RFC-0004-input-profiles.md](../docs/rfc/accepted/RFC-0004-input-profiles.md), D-025, D-026, F-003, F-029, CAP-VIM-PROFILE.

## D-056 — ruse ships better-than-Vim interactive defaults at the frontend/Workspace layer; the engine keeps the Vim factory default · decided
- **Decision:** Where a Vim default persists only for backwards-compatibility that ruse has no legacy of
  (no `.vimrc` ecosystem, no script corpus to protect), ruse may ship the better interactive default —
  BUT the change lives in the **frontend / Workspace layer**, never in the engine (`EditorState::new` /
  `View::fresh`). The engine keeps the Vim factory value so the differential parity oracle, which drives
  `EditorState` directly (`apps/tui/tests/parity_compare.rs`), keeps measuring true Vim parity. First
  applied: `editor.ignorecase` + `editor.smartcase` ship ON (the most widely recommended vimrc pair),
  installed by the frontend via `Workspace::set_default_search_case`, which also propagates to every buffer
  created afterward (`:e`/`:split`/reload), not just the first. Runtime-overridable (`:set noic`/`:set
  noscs`). The config-schema `default:` field records the SHIPPED default (true); the engine default (false)
  is the oracle baseline.
- **Reason:** The 2026-08-23 "better-than-vanilla" audit found several Vim defaults whose original rationale
  (slow-terminal redraws, script/`&`-flag compatibility, first-vi least-surprise) is obsolete for a new
  editor with no compatibility debt. Adopting the better default is a real UX win, but flipping the ENGINE
  default would make the parity oracle measure ruse-vs-ruse instead of ruse-vs-Vim, destroying the evidence
  that the Vim profile is faithful. Splitting "engine = provable Vim baseline" from "shipped profile = the
  defaults a human gets" preserves both: the oracle stays honest, the user gets the good defaults. The
  Workspace-level seam (not per-buffer `:set` at startup) is what makes the default hold across new buffers.
- **Re-evaluate if:** a config-file loader lands (then the shipped defaults move into the default profile it
  reads, and this becomes "the profile layer sets them" rather than a hardcoded frontend call); or if a
  divergence is proposed whose vanilla rationale still applies (muscle-memory / current script compat), in
  which case it does NOT qualify under this decision and stays at the Vim default.
- Refs: [../docs/rfc/accepted/RFC-0017-better-than-vanilla-defaults.md](../docs/rfc/accepted/RFC-0017-better-than-vanilla-defaults.md), D-043, D-049, F-009, C-CONFIG.

## D-057 — Editor-global state is owned by the Workspace, not the per-View EditorState; buffers gain disposition + kind · decided (design)
- **Decision:** The buffer ARENA already exists (F-007, `crates/core/src/workspace.rs`: a `Workspace`
  owning many `Document`s/`View`s by `DocumentId`/`ViewId`, a listed `buffer_order`, an `alt` buffer, and
  working `:e`/`:ls`/`:b`/`:bnext`/`:bd`/`:split`). What this decision adds is the CROSS-BUFFER layer.
  **(1) Editor-global state moves to the `Workspace`.** State that Vim/Emacs treat as global-to-the-editor —
  the register store, uppercase/global marks `mA`-`mZ`, the alternate-file `"#`/`"%` bridge, and the
  cross-buffer portion of the jumplist — moves OUT of `View`/`EditorState` (today: `View.registers`
  `editor/mod.rs:167`, `View.named_marks` a-z-only `:233`, `View.jumps` single-buffer offsets `:255`,
  CLONED on `:split` at `workspace.rs:802` — an admitted Vim-parity bug) into a `Workspace`-owned global
  store, LENT into the transient `EditorState` for one command's duration by the extended swap-trick
  (`from_parts`/`into_parts` gain a `&mut` to the store). Buffer-LOCAL state (cursor, mode, scroll,
  selection, lowercase marks `a`-`z`, Emacs `mark`, change list, per-view config) stays on `View`
  (INV-DOC-VIEW). **(2) Cross-buffer positions are anchors.** Uppercase/global marks and jumplist entries
  become `(DocumentId, Anchor)` (D-023/INV-ANCHOR; the C-POSHIST `NamedMap`/`Ring` containers of D-027), so
  a position into an unfocused, editable buffer survives edits. **(3) Buffers gain a `Disposition`
  {Listed, Unlisted, Hidden} and a `BufferKind` {Ordinary, Scratch, NoFile, Interactive}** (the enums
  already specified in view-window-workspace.md §8.1 / INV-BUFFER-KIND), enabling Vim `'hidden'` and the
  special buffers the editable `q:` and pickers need; retirement becomes observable so frontend
  `DocumentId`-keyed maps prune in lockstep. This unblocks `mA`-`mZ`/global marks, the `"#` register,
  buffer/file pickers, an editable command-line window (`q:`/`q/`/`q?`, replacing the read-only overlay in
  `apps/tui/src/input/cmdwin.rs`), and the "other buffers" completion source (`keyword_completion` iterating
  `buffer_order` instead of only `focused()`). Sliced: (1) lifecycle + `"#` + completion, (2) registers→
  Workspace, (3) global marks/jumplist, (4) editable `q:`. Full design:
  [buffer-arena-and-global-state.md](../docs/design/buffer-arena-and-global-state.md).
- **Reason:** the five features share one root cause — state Vim/Emacs share across all buffers is trapped
  inside a single `View`, and the swap-trick only ever reconstitutes the FOCUSED `(Document, View)`, so
  cross-buffer code has nowhere to stand and no way to point into another buffer. Fixing ownership ONCE in
  the arena unblocks all five and simultaneously fixes the register-divergence bug the split-clone ships.
  Putting the state on a `Document` (violates INV-DOC-VIEW) or in a process-global singleton (violates
  INV-NO-GLOBAL-STATE + the D-002 single-executor) are the two wrong shapes; the `Workspace` is the single
  legitimate owner, and "editor-global" here means workspace-SCOPED, which INV-NO-GLOBAL-STATE permits.
- **Open (design):** none since the 2026-11-03 amendment below. Proposed as: lowercase-marks→anchors timing;
  exactly which registers are global vs. buffer-local; `q:` re-entry; per-View vs. single jumplist;
  generational handles (INV-HANDLE); the file picker's read boundary.
- **Amended 2026-11-03 (#508, RFC-0018 accepted).** The maintainer follows this design as written.
  *Shipped:* registers on the Workspace, lent by `Workspace::lend`/`reclaim` with `from_parts`/`into_parts`
  unchanged, and `"#` (#1114); a buffer whose last window closes stays loaded and hidden (#1044); uppercase
  marks, kept with their own buffer (#1103); marks, special marks, the jumplist and the change list carried
  through edits as line anchors by nvim's `mark_adjust` rule (#1124). *Remaining:* cross-buffer global marks
  (F-032); lowercase marks per buffer rather than per View (#636); jumplist entries `(DocumentId, Anchor)`;
  `Disposition`/`BufferKind`; the retirement Effect; editable `q:`; other-buffers completion.
  *Answers:* (1) lowercase marks are anchors (done, #1124); (2) registers are workspace-global (done, #1114);
  (3) `q:` runs its line through the `:normal`/`:g` driven executor (the session key path, #1096), refusing a
  nested command-line window with nvim's E1292 and keeping `:normal`'s E192 depth limit; (4) the jumplist is
  per View with `(DocumentId, Anchor)` entries, as in Vim and Helix; (5) generational handles are a separate
  issue, #973; (6) the buffer picker is in scope, the file picker is a later consumer of CAP-FS/CAP-SEARCH.
  *Added rule:* when a named buffer is retired, its global marks and cross-buffer jumplist entries degrade to
  `(path, line, col)` (Vim's file mark with a file name) instead of being pruned, and re-attach as anchors
  when that path is opened again; entries into an unnamed buffer are dropped.
- **Re-evaluate if:** a second client is enabled (D-012) — some registers/marks may need a client-scope
  split; or session persistence (mksession/shada) lands — the global store gains a serialized on-disk form,
  promoting the register/mark byte encoding to a persistent-format CONTRACT decision (as D-055 notes for
  macros), superseding the "internal only" stance here.
- Refs: [../docs/rfc/accepted/RFC-0018-multi-buffer-arena.md](../docs/rfc/accepted/RFC-0018-multi-buffer-arena.md),
  [../docs/design/buffer-arena-and-global-state.md](../docs/design/buffer-arena-and-global-state.md),
  [../docs/design/view-window-workspace.md](../docs/design/view-window-workspace.md),
  D-003, D-023, D-026, D-027, D-039, D-055, INV-DOC-VIEW, INV-NO-GLOBAL-STATE, INV-ANCHOR, INV-HANDLE,
  INV-BUFFER-KIND, F-007, F-032, C-VIEW, C-WORKSPACE, C-POSHIST, C-REGISTER, CAP-BUFFER-ARENA.

## D-058 — Workspace trust gates language-server spawning; untrusted by default, granted only by the user · decided
- **Decision:** A language server executes workspace code (rust-analyzer runs `build.rs` and proc-macros;
  other servers load project plugins/config), so ruse spawns **no** language server until the user trusts
  the workspace (root = the working directory). A workspace is **untrusted by default**. Trust is granted
  only by the USER principal, never by anything inside the workspace: `:trust` trusts it for the current
  session (not persisted), and the user-scope `workspace.trusted_roots` list (absolute roots; a root and
  everything under it, compared after canonicalization) trusts it at startup — runtime-wired via the
  `RUSE_TRUSTED_WORKSPACES` OS path list until a config loader exists. While untrusted, focusing a buffer
  with a known server shows a one-time status notice and LSP commands say why they cannot run; nothing is
  spawned. Implementation: `apps/tui/src/trust.rs` (decision) + `LspCoordinator` (gate, `:trust`).
- **Reason:** INV-TRUST-1 ("no code executes before a workspace-trust decision") and DR-TRUST-2 (trust
  decision before opening a workspace) were violated: opening a `.rs` file auto-started rust-analyzer, so
  cloning and opening a hostile repo ran its build script. Default-deny with an explicit, user-owned grant is
  the standard posture (VS Code Restricted Mode, Neovim `vim.secure`/`exrc` trust); a blocking modal prompt
  at startup was rejected for now because the TUI has no startup-prompt flow outside crash recovery and a
  status notice + `:trust` keeps the gate non-intrusive. Session-only `:trust` avoids inventing a persisted
  trust-store format before the config loader (C-CONFIG) lands.
- **Re-evaluate if:** the config loader lands (read `workspace.trusted_roots` from the user layer, and decide
  whether `:trust` should offer to persist the grant); workspace config, tasks, plugins or a remote root start
  executing workspace code (they must sit behind the same decision — per-root trust, view-window-workspace.md
  §8.4); or users ask for an interactive prompt on first open.
- Refs: INV-TRUST-1, ENG-TRUST-001, F-014, CAP-LSP-COORD, [../docs/design/lsp.md](../docs/design/lsp.md), [../docs/design/config-model.md](../docs/design/config-model.md).

## D-059 — GitHub Milestones are named by release version · decided
- **Decision:** Every phase in `spec/phases.yaml` carries a `version` (`vX.Y.Z`, strictly increasing), and
  `ruse phase sync` titles its GitHub Milestone with that version: `core-editing` v0.1.0, `usable-vim-tui`
  v0.2.0, `ide-grade` v0.3.0, `ecosystem` v1.0.0, `breadth` v2.0.0. Phases stay the spec axis and milestones
  stay a one-way mirror; this amends only the mirror's title in D-037.
- **Reason:** the user directed version-based milestones, because a slug does not say which release a feature
  ships in. The mapping keeps the roadmap's meaning of 1.0 (`ide-grade` + `ecosystem`), so v1.0.0 completes
  with `ecosystem` and `ide-grade` is the v0.3.0 step toward it.
- **Re-evaluate if:** a release needs features from more than one phase, or phases and tagged releases diverge.
- Refs: D-037, `spec/phases.yaml`, `tools/phase_sync.py`, [../docs/parity/roadmap.md](../docs/parity/roadmap.md).

## D-060 — Intermediate release milestones between phases · decided
- **Decision:** GitHub may carry version milestones between phase milestones (for example `v0.1.1` to `v0.1.9`
  before `v0.2.0`) to keep each release a plannable size. They have no `ruse-phase` marker, so `ruse phase sync`
  neither owns nor reports them. They hold issues only; features still belong to phases in `spec/phases.yaml`,
  and each phase milestone stays the release that completes its phase. This amends the one-milestone-per-phase
  mirror of D-037 and D-059.
- **Reason:** the audits left 231 open issues on v0.2.0, too many to plan or finish as one release. Adding phases
  does not fit, because a phase must own PRD features and most of these issues are bugs and tests.
- **Re-evaluate if:** intermediate milestones need gating, or tagged releases stop following them.
- Refs: D-037, D-059, `spec/phases.yaml`, `tools/phase_sync.py`.

## D-061 — Ex edits are recorded in the trace as resolved semantic commands · decided (design)
- **Decision:** Every Ex edit is recorded in the command trace as resolved commands (command-engine.md §7.3).
  Pure edits (`:s` and its repeats `&`/`g&`/`:&`, `:d`, `:m`, `:t`, `:sort`, `:j`, `:>`/`:<`, `:retab`, `:pu`)
  record as one `Command::Ex(ExCmd)` with RESOLVED 1-based line numbers and the literal pattern, replacement and
  effective flags used, never the address text or "the last pattern"; `:s///c` records the user's answers.
  IO-dependent edits record the bytes the frontend obtained as data (`ReadText { after_line, bytes }` for `:r
  file`/`:r !cmd`, `FilterReplace { range, bytes }` for `:{range}!cmd`), so the core stays IO-free (D-039) and
  replay never reads a file or spawns a process. `:g/pat/normal` and `:normal` record as a `Begin`/`End` group
  of their resolved children (the Commands its keys produced plus its per-line cursor placement), and replay
  opens one undo block per group as the live command does; `:g` with a core payload (`d`, `s`) records as one
  command holding the lines it marked, because live it runs as one transaction, not as children (#1105). Non-edit Ex (`:w`, `:e`, `:cd`, …) is not
  recorded, except `:set` of an option the core reads while editing (for example `ts`, `sw`, `et`, `tw`, `ic`,
  `scs`); those options' values are also written at the start of the trace. The format stays `v1` with
  additive verbs; older traces parse and replay unchanged. Full design:
  [RFC-0020](../docs/rfc/accepted/RFC-0020-ex-edits-in-the-trace.md).
  **Amended (#1134, RFC-0020 R6):** the rule is general. Any core state the session writes outside `run_cmd`
  that a later command reads is recorded as an `ExCmd`: LSP edit lists as `ex_edits` (external input as data,
  replayed through the same `apply_edits`), the `:keepjumps` switch as `ex_keepjumps`, and register contents no
  recorded command produced (the `"/ ": ". "%` syncs, clipboard reads, raw macro writes) as `ex_register`. The
  trace start also writes the registers that already hold a value.
- **Reason:** Ex edits call `Workspace` ops straight from `Session::execute_ex_one`, and `&`/`g&` return before
  `run_cmd`, so none of them reach the trace: a session that used `:s`, `:g` or `:sort` replays to a different
  document and reports success. Recording raw Ex text would re-resolve history, cursor and IO at replay time;
  one variant per verb would scatter Ex across the key-command namespace with no home for groups; an effect-only
  `EditList` would drop registers, marks and cursor behaviour and stop the corpus testing Ex at all.
- **Re-evaluate if:** a trace `v2` or session persistence lands; Ex parsing moves into the core; or another
  frontend path is found mutating outside `run_cmd` (the rule then becomes general).
- Refs: [RFC-0020](../docs/rfc/accepted/RFC-0020-ex-edits-in-the-trace.md),
  [command-engine.md](../docs/design/command-engine.md), RFC-0012, D-001, D-006, D-025, D-039, INV-CMD-SEMANTIC,
  INV-ADDITIVE, INV-TXN, F-009.

## D-062 — The workspace config boundary: user-only keymaps, product-owned `.ruse/`, content-bound trust · decided (design)
- **Decision:** Three rules for what a workspace contributes and how it is trusted.
  (1) **Keymaps (#1026):** `keymap.*` stay `scope: user` in `spec/config-schema.yaml`; a workspace, even a
  trusted one, cannot add or change active key bindings. Projects contribute COMMANDS (trust- and
  capability-gated; project commands are #647) and may declare SUGGESTED bindings, which enter the existing
  plugin-suggested, opt-in tier: they appear only as hints in which-key and the palette and take effect only
  when the user opts in. Relaxing this needs a new D-*.
  (2) **`.ruse/` ownership (#987):** `.ruse/` at a workspace root belongs to the PRODUCT and holds only
  committed project configuration (e.g. `.ruse/config.toml`); ruse never writes local or per-user state into a
  user's repository. The ruse repo's own development tooling moves out of `.ruse/`: per-change contracts to
  `$(git rev-parse --git-path ruse/work)` (inside `.git`, per worktree, never committed) and the upstream-source
  cache to `${XDG_CACHE_HOME:-~/.cache}/ruse-dev/` (shared across worktrees). The tooling migration is #1137.
  (3) **Content-bound trust (adopted from Helix):** trust is stored on the user side, never in the repository,
  and records with the trusted root a hash of the workspace's `.ruse/` contents; if they change after the grant,
  the workspace config is treated as untrusted (stale) and is not loaded until the user re-confirms. This amends
  D-058 for the config layer; the D-058 language-server gate stays root-bound. Full design:
  [RFC-0021](../docs/rfc/accepted/RFC-0021-workspace-config-boundary.md).
- **Reason:** a binding invokes a command, so a project rebinding common keys is a confused-deputy risk; trust
  means "may run this repo's tools", not "may rewire my keys"; keys are muscle memory and per-profile
  (INV-PROFILE-ISOLATION). Precedent: VS Code keybindings are application-scoped (user file only); Zed limits
  project settings to editor behaviour and language tooling and keeps `vim_mode` user-only. A shared `.ruse/`
  would mix committed project config with never-committed per-user state (precedent: `.helix/`, `.zed/` hold
  project config only). A root-only grant lets a later pull or branch switch load config the user never saw
  (Helix workspace trust; helix-editor/helix#9514).
- **Re-evaluate if:** project commands (#647) and project views exist and users ask for view-local project
  bindings; re-confirmation on every `.ruse/` change proves noisy; or a workspace contributes config the loader
  reads from outside `.ruse/` (it must then be hashed too).
- Refs: [RFC-0021](../docs/rfc/accepted/RFC-0021-workspace-config-boundary.md), D-058, D-046, D-008, #1026,
  #987, #1137, #647, INV-TRUST-1, INV-PROFILE-ISOLATION, INV-PRIORITY, CAP-LSP-COORD, F-014,
  [config-model.md](../docs/design/config-model.md), [change-workflow.md](../docs/operations/change-workflow.md).

## D-063 — Positions are typed at the core boundary · decided (design)
- **Decision:** A byte position that crosses the public API of `crates/core` (`pub` functions and methods,
  `pub` fields, `Command`/`ExCmd`/`Edit`/`Transaction` payloads) is a `BytePos`. Char, grapheme, UTF-16 and
  screen-cell positions keep their own types where they cross. Inside a function a position may be unwrapped
  to `usize` for arithmetic. Line and column numbers are named indices (`line`, `col`, `vcol`, `row`) and stay
  `usize`. A source-scan test (`no-usize-coords`) fails on a `pub` core signature or field whose name says
  position but whose type is a bare `usize`, with an explained allow-list that can only shrink. The trace
  text format is unchanged. INV-POS-TYPED and F-002 acceptance 4 are amended to this boundary rule. Full
  design: [RFC-0022](../docs/rfc/accepted/RFC-0022-typed-positions-at-the-core-boundary.md).
- **Reason:** #889: the invariant claimed untyped coordinates never occur, while about 130 `pub` core
  functions passed positions as `usize`, so review trusted a guard that did not exist. Units mix at
  boundaries (frontend, LSP, renderer), and that is where types pay. Typing single-unit arithmetic inside
  motions adds noise and no safety. Weakening the claim to "bytes are canonical" would drop the guard where it
  matters.
- **Re-evaluate if:** a bug mixes line or column units (then type `col`/`vcol`); or a second consumer of
  `ruse-core` appears (a plugin host or GUI).
- Refs: [RFC-0022](../docs/rfc/accepted/RFC-0022-typed-positions-at-the-core-boundary.md), RFC-0008, D-023,
  INV-POS-TYPED, ENG-POS-001, F-002, #889.

## D-064 — The recovery journal is per-transaction RJ01 in the state dir · decided (design)
- **Decision:** Refines D-005. The journal is a stream of `RJ01` records (layout of persistence-and-recovery.md
  §2, CRC32C, `schema_ver` = major.minor): a Header (owner pid/host/start time, path, file format, base), a
  Checkpoint or, above 32 MiB, a `DiskBase` (length + SHA-256 of the disk file), one Edit record per applied
  change with forward and inverse edits and metadata, Meta save-points and fsync Markers. The core exposes a
  bounded drainable change log and does no I/O; the frontend writes it, synced after 4000 ms idle, 200
  changes, or before a risky operation, never per keystroke. Journals live in `$XDG_STATE_HOME/ruse/journal/`
  (`0700`/`0600`), named `<basename>.<path hash>.rj`, not next to the file. A clean buffer, `:q!`, `:bd!` and
  `:e!` delete the journal; discard from the recovery prompt archives it (14 days, 20 per path). Recovery
  offers recover / diff / edit the disk file / discard / quit, or open read-only when a live owner holds it;
  a recovered buffer is the disk text plus one change, so it is modified and undoable. The status line adds
  `[journal!]` and `[disk changed]` only. Legacy `RJS0` sidecars are read once and archived. Full design:
  [RFC-0023](../docs/rfc/accepted/RFC-0023-per-transaction-journal.md).
- **Reason:** #932/#933/#938: the shipped snapshot journal has no version, metadata or inverse edits, loses up
  to N changes on a hard kill, writes into the project tree, and recovery is two-way with a destructive
  discard. Neovim's state-dir swap and Vim's `updatetime`/`updatecount` batching are the standard answers.
- **Re-evaluate if:** persistent undo is designed (compaction must keep the tree); multi-client or remote
  journals arrive (Header gains a peer identity); measured sync cost or loss window contradicts the defaults.
- Refs: [RFC-0023](../docs/rfc/accepted/RFC-0023-per-transaction-journal.md), D-005, D-034, RFC-0007,
  INV-ADDITIVE, INV-TXN, INV-UNDO, INV-BUFFER-KIND, INV-TRUST-1, PERSIST-003/005/007/009, F-008, #932, #933,
  #938.

## D-065 — Buffer text is line-terminated; the final newline is 'endofline' · decided (design)
- **Decision:** A Document's text is empty or ends in `\n` (INV-TEXT-TERMINATED). The file's final newline is
  only `'endofline'`, set on read and applied when text leaves the buffer (write, pipe, filter, byte counts);
  the Document keeps the final newline through every transaction; the empty text is Vim's `ML_EMPTY` buffer,
  which a command that adds lines treats as one empty line. Full design:
  [RFC-0024](../docs/rfc/accepted/RFC-0024-line-terminated-text.md). Approved by the maintainer 2026-11-15,
  with the Emacs profile's final-newline behaviour left to its own design (RFC-0024 Trade-offs).
- **Reason:** #1298/#730: bytes that mirror the file cannot tell one empty line from two without a final
  newline, or an emptied buffer from one empty line. Vim keeps lines plus `'eol'`; the line-terminated text is
  that model with every core line function unchanged (43 sites), where a flag in the line model would touch all.
- **Re-evaluate if:** the Emacs profile's done-decision (F-012) needs the final newline as undoable text; a
  second frontend or a remote peer must share the text byte-for-byte with the file.
- Refs: [RFC-0024](../docs/rfc/accepted/RFC-0024-line-terminated-text.md), D-005, D-064, RFC-0007, INV-TXN,
  INV-UNDO, F-001, F-008, F-012, #730, #1298.

## D-066 — File encodings are decoded at the persist boundary with encoding_rs behind ruse's name table · decided (design)
- **Decision:** A file's encoding is part of its `FileFormat` in the frontend (apps/tui persist); a
  read decodes to UTF-8 before line-ending detection and a write encodes after it, so the core keeps its UTF-8
  byte text (invalid bytes allowed) and gains no dependency. Codecs: `encoding_rs` (DEP-ENCODING, wrapped)
  for the WHATWG sets, hand-written ISO-8859-1, UTF-16 encoding and UTF-32, all chosen through ruse's own name
  table, never `Encoding::for_label`, so `latin1` is ISO-8859-1 (not windows-1252) and `utf-16` is
  big-endian. Detection: `'fileencodings'` in order, no guessing; the default is `ucs-bom,utf-8`, a recorded
  divergence from nvim's `ucs-bom,utf-8,default,latin1` (maintainer's decision: a stray byte must not turn a
  UTF-8 file, such as Korean text, into Latin-1 mojibake); when every entry fails the file reads as UTF-8 with
  its invalid bytes kept and shown `<xx>`, as today, so read then write reproduces the bytes. Latin-1 and
  legacy files are listed in `files.fileencodings` (Korean: `ucs-bom,utf-8,cp949`) or read with `++enc`.
  Undecodable bytes in a forced `++enc` read are kept (`++bad=keep`, a recorded divergence from nvim's `?`),
  and a character the encoding cannot hold fails the write with E513 for every encoding, before
  any file is opened (nvim writes a substitute byte for its built-in encodings). `:w ++enc=` leaves `'fenc'`; `++enc` does not stick. The Emacs
  profile: `C-x RET f`/`c`/`r`, `emacs.prefer_coding_system` (default utf-8; read list `ucs-bom`, the preferred
  system, `utf-8`, with no `latin1`), and Emacs's
  `select-safe-coding-system` switch on save. RJ01 1.2 appends the encoding name to Header and Meta format
  records. Status line `[{fenc}]` when not UTF-8. Full design:
  [RFC-0025](../docs/rfc/accepted/RFC-0025-file-encodings.md). Approved by the maintainer 2026-11-28 with every
  recommendation of the RFC (the `fileencodings` default, `++bad=keep`, E513 for every encoding, the Emacs read
  list).
- **Reason:** #1292: a Latin-1, Shift_JIS, EUC-KR or UTF-16 file shows as invalid bytes; nvim v0.12.6 and
  Emacs 31.1 both decode them (42 probed cases in RFC-0025). RFC-0008 §6 already puts the encoding beside the
  Document. iconv is absent on Windows and unsafe FFI; the `encoding` crate is unmaintained.
- **Re-evaluate if:** an encoding `encoding_rs` lacks is needed (EBCDIC, ISO-2022-KR, strict EUC-KR writes);
  a second frontend or remote peer reads files itself; measured decode cost on large files is material.
- Refs: [RFC-0025](../docs/rfc/accepted/RFC-0025-file-encodings.md), RFC-0008, RFC-0017, RFC-0023, D-034,
  D-042, D-056, D-064, D-065, F-008, DEP-ENCODING, #1292.

## D-068 — The message area is a bar row plus 'cmdheight' rows; listing output goes through one pager · decided (design)
- **Decision:** The bottom of the screen is the bar (ruse's one global status line) plus
  `'cmdheight'` message rows, each value meaning what it means in nvim v0.12.6. At N ≥ 1 the bar has its own
  row above N rows of messages and command line, and the windows get rows − 1 − N. At 0 the bar is the last
  row and shows the message after its prefix. That is today's layout, not nvim's `ch=0` policy of a hit-enter
  prompt for every message. A negative value gives E487, and a value that leaves no window row is clamped to
  rows − 2. `'shortmess'` (default `ltToOCF`, E539 on an unknown flag) accepts every nvim flag. A flag takes
  effect on every message ruse gives that it names (`l m r w a W F t`, and `I` for the startup line). The
  others are listed as having no effect until a feature adds their message, and that feature honours them.
  Multi-row output (`:!`, `:w !`, `:ls`, every view-only `show_rows` listing, `:messages`) goes through the
  #1274 `-- More --` pager, with the typed command as its first row, `g<` (the last output, once) and
  `'more'`. Interactive pickers (`:reg :marks :jumps :changes :dig`) stay. The Emacs profile's growing echo
  area is a separate design. Full design: [RFC-0027](../docs/rfc/accepted/RFC-0027-cmdheight-shortmess-pager.md).
- **Approved by the maintainer 2026-11-28** (every RFC recommendation):
  - The default `'cmdheight'` is 1, nvim's and Emacs's layout; 0 keeps today's shared row.
  - `F` is in the default `'shortmess'` as in nvim, so `:e` gives no file message.
  - `:reg :marks :jumps :changes :dig` stay interactive pickers.
  - `'messagesopt'` `wait:` is implemented.
  - Config keys `render.cmdheight`, `render.shortmess` and `render.more`.
  - The pager slices (3–4) move off #1275 into their own issue.
- **Reason:** #1275. The shared last row costs every message the cells of the bar's prefix and needs the
  `CutRow` special case (#1235). `:!` output is joined with ` | `, `:ls` is one row, and view-only listings
  open an overlay instead of the pager. `'cmdheight'`, `'shortmess'` and `'more'` are only names. Probed
  against nvim v0.12.6 (`--clean`, headless and in an 80x24 PTY) and Emacs 31.1 (`-Q`). The evidence table is
  in RFC-0027.
- **Re-evaluate if:**
  - ruse gains tabpages: `'cmdheight'` becomes tabpage-local.
  - ruse gains `'showcmd'`: the last-row width becomes `v:echospace`.
  - nvim's ui2 replaces the legacy message grid upstream.
  - The Emacs-profile echo-area design needs the layout per profile.
- Refs: [RFC-0027](../docs/rfc/accepted/RFC-0027-cmdheight-shortmess-pager.md), RFC-0009, RFC-0017, D-056,
  F-006, INV-DOC-VIEW, INV-CMD-SEMANTIC, #1275, #1274, #1235, #1222.

## D-067 — Large-file safety: bounded undo, stop-at-first-match search, a highlight budget · decided (design)
- **Decision:** Undo is bounded for every editable buffer by `'undolevels'` (default 1000; nvim keeps
  `'undolevels'` + 1 groups) and an undo payload budget (256 MiB). Past either, whole groups are
  dropped oldest first by re-rooting the tree (nvim's `u_freeheader`, sibling branches go with it); the
  current group is never dropped, so the newest change stays undoable; `seq` is never renumbered; the bound
  reads only options and edit payloads, so `--replay` stays deterministic. RJ01 replay and recovery are
  unaffected (replay applies forward edits and never reads the tree). `/ ? n N * # gn` stop at the first
  landing and poll `interrupt::breakcheck`. Highlighting is bounded by `'redrawtime'` (2000 ms) for a parse
  or query, by `'synmaxcol'` (3000) on a long line, with the query range cut to the visible bytes. The Emacs
  profile asks the large-file question for the startup file; the Vim profile asks nothing. Full design and
  measurements: [RFC-0026](../docs/rfc/accepted/RFC-0026-large-file-safety.md).
- **Approved by the maintainer 2026-11-28** (every RFC recommendation): the 256 MiB byte budget; a ruse-only
  reparse rule on top of `'redrawtime'` (three edits in a row whose reparse takes over 250 ms switch
  highlighting off); `'undolevels'` 0 (the Vi toggle) in slice 1; the Emacs undo variables stay unoffered (a
  recorded divergence: they trim at garbage collection and drop the newest change). Out of scope: the O(file)
  copy per edit, which is a rope / piece-table decision of its own (D-003, DEP-ROPE).
- **Re-evaluate if:** a large-file workload becomes a stated goal (rope / piece table, D-003); persistent undo
  is designed (its rebuild must apply the bound); the budget fires on normal files.
- Refs: [RFC-0026](../docs/rfc/accepted/RFC-0026-large-file-safety.md), D-005, D-064, RFC-0007, RFC-0008,
  INV-UNDO, INV-BUFFER-KIND, INV-FAIL-BOUNDED, F-005, F-008, F-009, F-015, COM-12, #1289, #1290.

## D-069 — The trace writes free text exactly and records the replay result's hash · decided (design)
- **Decision:** Amends D-061 / RFC-0020 R5. A command is written in today's plain form if and
  only if that line has no `\n` and `from_line` reads it back as the same command. Otherwise it is written as
  `line_hex <hex of the line>`, and the reader parses the decoded line without trimming it. So `search_next `
  (an empty pattern) stays plain, and old traces decode as before. `:trace save` refuses a trace unless
  `Trace::from_text(&t.to_text()) == Ok(t)`. A parse error (for example `TooLarge`) is the existing
  `Refusal::NoReplay(e)`, and a different trace is a new `Refusal::NotExact { line }`, naming the first line
  that reads back differently. That also catches losses that move only the cursor, which its text
  comparison cannot. It then writes `result_hash=<FNV-1a of the replayed buffer text>` in the header.
  `Trace::replay` checks the hash and returns `ResultMismatch`. `ruse --replay` exits 1 with nothing on
  stdout, as it does for `HashMismatch`, and the message names the opt-out (delete the token), since later parity fixes make old traces mismatch on
  purpose. A trace without the token is not checked. The format stays `v1`: the rule "grows by verbs only"
  becomes "grows by verbs, and by header tokens a `v1` reader ignores". `parse_header` ignores unknown
  tokens, and no token may start with `v`. Slices 1 (the structural check) and 2 (`line_hex`) land together.
  Full design: [RFC-0028](../docs/rfc/accepted/RFC-0028-trace-exact-text-and-result-hash.md).
- **Approved by the maintainer 2026-11-28** (every RFC recommendation):
  - Exact text: a conditional `line_hex` record, written only when the plain line does not read back as the
    same command (no per-verb hex twins, no `v2` quoting).
  - The hash covers the replayed buffer text only (no cursor token, no state digest).
  - Algorithm: FNV-1a 64, the existing `doc_hash`; no new dependency in `core`.
  - Recorded as a `result_hash=` header token, filled by `:trace save` after its check.
  - On a mismatch `--replay` fails like `HashMismatch` (exit 1, nothing on stdout), naming the opt-out.
  - The format stays `v1`; RFC-0020's "grows by verbs only" gains "and by header tokens a `v1` reader ignores".
- **Reason:** #721 and #1264. `from_text` and `from_line` trim each line (`trace.rs:149`, `line_form.rs:314`),
  and eight encoders write free text raw, so `SearchNext("foo ")` reads back as `SearchNext("foo")` and a `\n`
  splits the line. The save-time check replays the in-memory trace and compares only the text, so it misses
  this. Probed: `/foo ` gives byte 13 live and byte 8 from the text, with the same text. The trace records
  no result, so a later build that replays an old trace to another document exits 0. Measured: 0 committed
  trace files, and 0 inline test traces change.
- **Re-evaluate if:** a trace `v2` or session persistence lands (fold `line_hex` into its quoting; make the
  hash mandatory); `Command` free text becomes bytes; traces become a trust input (the hash must become a
  signature).
- Refs: [RFC-0028](../docs/rfc/accepted/RFC-0028-trace-exact-text-and-result-hash.md), RFC-0020, RFC-0012,
  D-061, D-034, D-039, F-022, DET-003, INV-ADDITIVE, INV-FAIL-BOUNDED, DEP-CRYPTO-HASH, #721, #1264.

## D-070 — Acceptance criteria and capabilities are linked to the tests that prove them · decided (design)
- **Decision:** Each PRD acceptance criterion gets a permanent id `F-NNN.ACk` (`{id, text}` items), k being
  its current 1-based position frozen at conversion, then never renumbered or reused; the existing positional
  prose refs (39, 25 with a feature id in 20 files) are checked against their criterion's text and rewritten
  to `F-0NN.ACN` in code and living docs (a bare `acceptance #N` gets its feature by hand); historical records
  (DECISIONS.md, accepted RFCs) stay as written. A Rust test is linked
  only on the test: a `// covers: <F-NNN.ACk | CAP-*>` line directly above a `#[test]`/`#[tokio::test]` fn,
  collected by a scanner. The spec side carries only non-Rust evidence: a criterion's `verify` may name a
  parity fixture as `path#fixture-name`, which must exist and not be a known divergence. `gov check` FAILS a
  marker that cites an unknown id or binds to a non-test or `#[ignore]` fn; a CI slice later cross-checks the
  runnable `cargo test -- --list` on both platforms. Every criterion of every `status: done` feature is linked
  or waived; the criteria not yet linked when this lands carry `waiver: legacy-unlinked (#1321)` in PRD.yaml,
  and the `acceptance_unlinked` bucket in `spec/parity/ratchet.yaml` counts those marks and may only fall.
  Capabilities are covered through their `prd:` features or a `covers: CAP-*` marker. Measurements and
  options: [RFC-0029](../docs/rfc/accepted/RFC-0029-spec-test-links.md).
- **Approved by the maintainer 2026-11-28** (every RFC recommendation): criterion ids `F-NNN.ACk` with k the
  current position frozen at conversion (1A); Rust links only as test-side `// covers:` markers, spec-side
  refs only for corpus fixtures, and a named fixture counts as a criterion link (2A); a static gate in
  `gov check` now and a `cargo test -- --list` cross-check in CI later (3B); the done rule for every done
  feature with per-criterion `legacy-unlinked` waivers counted by the `acceptance_unlinked` ratchet (4A);
  capabilities covered through `prd:` or `covers: CAP-*`, the capability `status` field deferred to slice 5
  (5A). Left open for the slice that needs them: whether a non-legacy (hand-reviewed) waiver is allowed, and
  whether design requirements join (after #1705).
- **Re-evaluate if:** a proc-macro or test-harness crate is admitted for another reason (an attribute form
  becomes free); nextest or stable libtest JSON is adopted (per-test pass evidence becomes cheap); the spec
  generator (D-022, #982) lands.
- Refs: [RFC-0029](../docs/rfc/accepted/RFC-0029-spec-test-links.md), D-022, D-033, D-034, RA-TEST-030,
  RA-RUSE-010, #1321, #1705, #989, #886, #884.

## D-071 — ruse owns the Unix tty input reader: a private non-blocking open first, then crossterm's parser vendored with a scheduler-owned escape deadline · decided
- **Context:** #2525 (v0.2.17): crossterm 0.29's Unix reader calls a blocking `read` inside its decoder, so a
  lone partial escape sequence (`ESC [`, `ESC O`) blocks the event loop until a byte completes an event
  (INV-WAKE), and the key after the partial is then dropped (#2627). The same reader has no escape timeout (TUX-002),
  drops modifyOtherKeys `CSI 27 ; m ; c ~` (#1118), the in-band resize report and modified F3, and spins on EOF.
  Its parser is `pub(crate)` (0.29 and master). Upstream: `CSI 27` fixed on master, unreleased since 0.29.0
  (2025-04); the read-once PR (#1225) and the EOF PR (#1067) open; a timeout abandoned by its own author (#1201).
  Spike #1867's criteria and mitigations are taken in.
- **Decision (accepted by the maintainer 2026-12-22, Q1-Q5 decided; RFC-0030 READY after five independent review rounds):**
  - **Slice 0 (v0.2.17, #2525, independent of this decision's boundary):** ruse reopens its terminal device
    (`ttyname(0)`, `O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC`) onto fd 0, as libuv's `uv_tty_init` does (nvim
    does not: on Unix it sets `O_NONBLOCK` on the shared fd 0 and restores it on stop and suspend, which leaks on
    SIGKILL); it merges after the #2527 PR (`terminal::tty`, INV-TERM-RESTORE), checks `st_rdev`, and has a
    run-time off switch, `RUSE_TTY_REOPEN=0`. crossterm's inner read then returns `EAGAIN` instead of blocking. The shell's
    open file description (shared with fd 1-2 and the parent) is never modified, so nothing needs restoring on
    any exit (INV-TERM-RESTORE), SIGKILL included; `fcntl(0, O_NONBLOCK)` was probed to leak to the parent and
    to stdout and is rejected.
  - **Slices 1-3 (also v0.2.17, the root-cause milestone; #2627 and #1118 close there):** on Unix ruse reads that fd once per readiness and decodes it with crossterm
    0.29.0's `parse.rs`, vendored (MIT) and patched: `CSI 27` (as crossterm #1182), `CSI 48 … t`, modified F3, an
    error drops only its own bytes, `ESC` + an escaped key is Alt + that key (termkey's rule) except in the Emacs editing keymap, where the
    first `ESC` is a plain Esc so the meta prefix builds `M-ESC`, `expire()` resolves a held partial as keys (as nvim's forced getkey), replies
    routed to the probe sink. The decoder holds no clock: the escape deadline is a session timer seen by the
    scheduler's wait, restarted at each read that leaves a partial; at least 1 s for a reply in flight, any partial
    under kitty, and a prefix of a paste or mouse marker. Its length is profile-scoped config, as #619 shapes every
    profile setting: Vim and Native read `input.ttimeoutlen` 50 / `input.ttimeout` on (nvim 0.13.0's options);
    Emacs reads `emacs.read_key_delay` (10 ms, mirroring Emacs's `read-key-delay`) for a lone ESC, and a floor of
    50 ms for a partial of two or more bytes, in the `M-x` minibuffer, prompts, pickers and `:terminal` mode, a deliberate deviation from Emacs (which holds a lone ESC in
    `y-or-n-p`, `read-char-choice` and the minibuffer): Esc cancels where ruse binds it; and
    `emacs.escape_sequence_timeout` (ruse's own key, no Emacs counterpart; nil by default, so a partial waits for
    its tail as Emacs 31.1's `read-key-sequence`) while the editing keymap (`feed_emacs`, outside the minibuffer)
    reads a key sequence. These four keys (slice 2a) and the modifyOtherKeys request (slice 3, #1118) are `feat` PRs admitted to
    v0.2.17 by a recorded feature-freeze exception: they follow from the fix. Hang-up (EOF, EIO,
    ENXIO) exits through the normal path. A signal pipe and a wake pipe replace the self-sent SIGWINCH. The probe
    reads through the decoder (`caps/typeahead.rs` goes). Then `KeyEncoding::Xterm` is requested as nvim does
    (`CSI > 4 ; 2 m`, blindly, reset in INV-TERM-RESTORE's record), except on `TERM=dumb`.
  - The decoder emits `crossterm::event::Event`; crossterm keeps raw mode, output, size, Windows input, and the
    whole Unix input path behind `RUSE_INPUT=crossterm`, a run-time rollback switch, never the default, removed
    in v0.2.19 (slice 4).
  - **Amends D-034:** "never hand-roll escape-parsing" does not forbid owning the terminal's input grammar on
    Unix, where no vetted crate exposes a parser that meets these rules at an acceptable D-034 cost, by
    crossterm 0.29.0's parser vendored and patched, property-tested, fuzzed and differential-tested against its
    pristine copy; the output grammar (vte) and other parsers stay under the rule.
- **The maintainer's decisions (2026-12-22):** slices 0-3 in v0.2.17,
  slice 4 in v0.2.19, slice 0 after the #2527 PR; vendor (c2), not a rewrite (c1); default-on, the fallback a
  rollback switch only; profile-scoped deadline keys, no global `input.escape_hold`; nvim's blind
  modifyOtherKeys request (E1), not XTQMODKEYS-confirmed. Strings only while a query is outstanding, and mouse
  routing left to #1839, are the author's technical calls.
- **Acceptance actions:** a line in the v0.2.17 milestone description recording the freeze exception; #1118 and
  #2627 moved to v0.2.17; #1867 closed; the v0.2.18 description no longer says the tty-reader decision is made
  there; the D-034 amendment applied (done with the acceptance, below D-034).
- **Re-evaluate:** if crossterm releases a reader that reads once per readiness, takes a caller's deadline,
  decodes `CSI 27` and reports EOF, or a public parser; when #958 moves the key vocabulary; when a GUI or Windows
  input becomes a goal; when a terminal family misbehaves under modifyOtherKeys; at each crossterm release, and
  on any crossterm advisory, a manual check of its parser fixes and advisories against the vendored copy.
- Refs: [RFC-0030](../docs/rfc/accepted/RFC-0030-own-tty-input-reader.md), D-034, D-079, D-084, D-091, RFC-0005,
  RFC-0038, RFC-0049, F-010, TUX-002, INV-WAKE, INV-TERM-RESTORE, #2525, #2627, #1118, #1867, #2527, #2288, #772, #1117,
  #1745, #1013, #958, #629.

## D-073 — Command-line completion extends the Ex completer; the shared engine is extracted at its second consumer · decided (design)
- **Decision:** Completion stays in `apps/tui`. The Vim-only work (`'wildmode'`, `'wildoptions'`, the file
  options, incsearch CTRL-G/CTRL-T, `'cedit'`) extends today's Ex completer (`input/complete.rs`, #1108).
  `M-x` completion is an Emacs-only source and matcher. A profile-neutral engine (sources keyed by a
  `SourceKey` they own, one matcher under a `Policy`) is extracted when the Emacs `find-file` prompt becomes
  the second consumer of file names. Until then a seam is kept: the file policy is a pure function over raw
  names with Ex escaping applied after it, the case-folding and common-prefix helpers take plain
  parameters, and a seam test keeps Ex knowledge out of them. An incsearch step is carried as
  `Command::Search.from: Option<BytePos>`, traced with the additive verb `search_from` (the trace stays v1),
  and on a `:` line as an `ExCmd::Place` dispatched before the Ex line, which is not a jump; the input
  engine never moves the cursor. Every Vim behaviour copies nvim v0.12.6 and every Emacs behaviour Emacs
  31.1, as measured in RFC-0032. The work lands in RFC-0032's nine slices. Full design:
  [RFC-0032](../docs/rfc/accepted/RFC-0032-cmdline-completion.md).
- **Accepted by the maintainer 2026-11-30.** The RFC's open questions take its recommendations unless a
  slice reopens them: nvim's defaults (`wildmode=full`, `wildoptions=pum,tagfile`); one `editor.*` config
  key per option; the Emacs completion listing through the CTRL-D listing painter in slice 6 (a real
  `*Completions*` window later); slices 1-3 stay on #613 and slices 4-9 are filed as their own issues.
- **Reason:** #613. Building the neutral engine first (option A) would move the 832-line completer and add
  a layer in slice 3, for slices whose only consumer is the Vim command line, and would tie the rollback of
  the Emacs slices to that move. The first source both profiles need is file names. EMACS-MINI-1 and
  command-engine.md (CMD-4) ask for one completion contract; the extraction delivers it when there is a
  second user to test it against.
- **Re-evaluate if:** a second consumer appears earlier (LSP or project-file completion in both profiles,
  the palette moving onto the completer); a plugin API exposes completion sources; or a second frontend
  needs completion outside `apps/tui`.
- Refs: [RFC-0032](../docs/rfc/accepted/RFC-0032-cmdline-completion.md), D-039, D-063, D-069, #613, #1108,
  #1963, #1642.

## D-074 — Ex command lines are parsed by a front end over a table generated from nvim's ex_cmds.lua · decided (design)
- **Decision:** ruse parses a `:` line one command at a time, as nvim's `do_one_cmd` does: modifiers (all 24 of
  `cmdmods`), range text, command lookup, bang, and an argument whose `|`/`"` boundary comes from the command's
  flags (`TRLBAR`, `NOTRLCOM`, `CTRLV`, `usefilter`, nvim's own-bar commands). The rest of the line is parsed only
  after the command has run, and each nesting level (`:normal`, `:g`) keeps its own rest. Command lookup follows
  `find_ex_command` over all 557 commands of the pinned `ex_cmds.lua` (first match in table order,
  `one_letter_cmd`, `d{l,p}`). The table (order, flags, addr_type, `fullcommand()`-checked minimum abbreviation)
  is extracted into the census inventory, and a generated `ex_table.rs` in `apps/tui/src/input/` is checked in.
  `gov check ex_table_sync` fails when that file is stale. ruse's own commands (`RUSE_COMMANDS`) match by exact
  spelling and must not resolve in the pinned table. The front end is pure (`input/`) and walks chars, not bytes.
  Range resolution and execution stay in `app/`, and the document changes only through `ExCmd`/`Command`
  transactions. A known-but-unimplemented command reports `E492`, quoting the line after the modifiers.
  Measurements and options: [RFC-0033](../docs/rfc/accepted/RFC-0033-ex-command-line-front-end.md).
- **Accepted by the maintainer 2026-11-30, with the RFC's recommended options: T1 (the full generated table), 5A (nvim's exact E492 text), lazy `|` per `do_one_cmd`.** Left open for the slices that need them:
  - whether E492 for a known-but-unimplemented command gets a "not implemented in ruse" suffix (5B);
  - bare `:r`;
  - `:tab` and `:tcd` while ruse has no tab pages;
  - whether the census slice runs before slice 2.
- **Rollout:** slices 1a (table, resolver; no behavior change), 1b (lazy `|`, `"` comments, address-only lines),
  2 (modifiers), 3a/3b (argument contract from flags, address types, missing argument forms), 4a/4b (missing text
  commands), 5 (census classification of `ex_command`), F (#610 file arguments on the front end). Each slice is
  guarded by a differential test against the legacy pipeline, which is kept as `#[cfg(test)] mod legacy` for one
  milestone. Going back to the hand-maintained table is possible only before slice 3a.
- **Re-evaluate if:** nvim changes `find_ex_command` or the `ex_cmds.lua` format; user or plugin commands are
  admitted (D-039 lifted); a second Ex upstream becomes a parity target.
- Refs: [RFC-0033](../docs/rfc/accepted/RFC-0033-ex-command-line-front-end.md), #609, #610, #613, #1642,
  #1964, D-043, D-061 (RFC-0020), F-026, F-008, F-009.

## D-075 — The command-line window is a bottom-docked member of the flat window list · decided (design)
- **Decision:** a `Window` may carry `dock: Bottom { rows }`. At most one dock exists, it is the last entry of
  `Workspace::windows`, and `window_rects` leaves it out of tiling, so the index-keyed focus (`ws.focus()`) is
  unchanged. The editable `q:`/`q/`/`q?` window is a docked window, `'cmdwinheight'` rows tall, over a
  `BufferKind::Scratch` buffer seeded with the history ring. The buffer is listed while open and wiped on close
  through a retirement Effect. `<CR>` (Normal or Insert) closes the window first: focus returns to a `ViewId`
  target and the saved alternate file is restored. The line then runs through the `:`/`/` prompt accept path,
  not the `:normal` driven executor. E11 is an allowlist over the `CMDWIN` flag of the generated Ex table, plus
  one generic core rule, "a docked window pins focus": every focus mover returns a `#[must_use]` Result, and the
  session maps the refusal to E11. While a dock exists, the whole of LSP `apply_pending` and disk reload
  (`autoread`) wait until it closes, and `open_docked` drops a pending goto. Close paths count only tiled
  windows, so a tiled window always remains. Measurements and options:
  [RFC-0034](../docs/rfc/accepted/RFC-0034-editable-cmdwin.md).
- **Accepted by the maintainer 2026-11-30, with the RFC's recommended options: A′ (a docked member of the window list, not a slot outside it), the generic "a docked window pins focus" guard in `Workspace`, and deferring all of `apply_pending` plus disk reload while docked.** Left open for the slices that need them:
  - whether `'cmdwinheight'` may be set from the workspace config.
- **Rollout:** slices 0 (Scratch buffer kind, retirement Effect, E382), 1 (docked window, the focus rule and its
  callers, deferrals), 2 (editable `q:`/`q/`/`q?`, replacing the read-only overlay), 3 (`<C-c>` and `'cedit'`,
  RFC-0032 slice 5), 4 (completion in the window; `filetype` `vim` stays a divergence). Reverting slice 2
  restores the overlay.
- **Re-evaluate if:** a layout tree lands; a second docked window is proposed; a language server times out a
  deferred `workspace/applyEdit` (then apply edits by `DocumentId`).
- **Amended 2026-12-09 (RFC-0040 accepted, D-081).** The buffer kind is `BufferKind::NoFile` (nvim's
  `'buftype'` name), not `Scratch`, and the retirement is a drained list of lifecycle events, not an `Effect`.
- Refs: [RFC-0034](../docs/rfc/accepted/RFC-0034-editable-cmdwin.md), #947, D-057 (RFC-0018), D-073
  (RFC-0032), D-074 (RFC-0033), D-061 (RFC-0020), F-026, F-032.

## D-076 — Function and file size is guidance and a refactor trigger, not a merge gate · decided
- **Decision:** `gov ratchet` no longer holds the two size buckets of RA-STRUCT-005 that #1512 added
  (`fn_over_150`, non-test functions over 150 lines; `file_over_1000`, files over 1,000 non-test lines). Size
  never blocks a merge. `tools/rusekit/arch/size_scan.py` stays and feeds `gov size_report`, an advisory
  report in `gov check` that lists those functions and files as refactor candidates and always passes.
  RA-STRUCT-005 becomes a review item (`method: mixed`, no `automated_by`). A split is refactoring work with
  its own issue, one per file or function. The targets (functions under 100 lines, files under 800) stay as
  guidance in [docs/contributing/size-guidance.md](../docs/contributing/size-guidance.md). This supersedes the
  gate part of #1512; its measure is kept. Options and rollback:
  [RFC-0036](../docs/rfc/accepted/RFC-0036-size-as-guidance.md).
- **Accepted by the maintainer 2026-12-01** (#2027).
- **Reason:** a line-count ceiling stops an unrelated PR at an arbitrary number and pushes code to be split to
  fit the count rather than along a responsibility. In v0.2.10 a stacked LSP fix had to move a module one
  commit earlier only to pass `file_over_1000`. Splitting already runs through refactor issues, which choose
  the boundary by responsibility.
- **Re-evaluate if:** the report's lists grow release over release while no refactor issues are filed for
  them, or a review finds size hiding defects that a review item does not catch.
- Refs: [RFC-0036](../docs/rfc/accepted/RFC-0036-size-as-guidance.md), #2027, #1512, #1476, RA-STRUCT-005,
  `spec/parity/ratchet.yaml`, `tools/rusekit/gov/size_report.py`.

## D-077 — Child processes get their environment by class; language servers inherit and report credential-shaped names · decided (design)

- **Context:** #1934, TRUST-003. RFC-0035 measures nvim 0.12.6, VS Code, Helix, Zed, eglot and lsp-mode (all
  inherit everything) and rust-analyzer/clangd under `env -i` (they need only `PATH` to be found;
  relocated homes, `SSH_AUTH_SOCK`, env-only fetch tokens and `RUSTFLAGS` matter when set).
- **Decision:**
  - One builder, `crate::child_env` in `apps/tui`, builds the environment at all six spawn sites from a
    `ChildClass` (slice 1, #2026).
  - `Terminal`, `Shell`, `Helper` and `Transport` children inherit; `:terminal` keeps its replaced `TERM`,
    `COLORTERM` and `RUSE_PID` and its dropped outer-terminal variables.
  - `Workspace` children (language servers; later workspace-started tools) inherit minus names matching
    `lsp.env.drop` (default: empty), unless `lsp.env.pass` matches (default: empty). `PATH` is always kept.
    `*` wildcard, ASCII case-insensitive.
  - ruse reports, per server, the received names that match 12 built-in credential-shaped patterns: in
    `:checkhealth` (names) and the `lsp.env` log event (counts only), and in a once-per-session notice until
    either key is set by the user or machine layer. Never values.
  - Both keys are `scope: user`, `merge: replace`, `security_locked`: a machine value pins each key on its
    own (enforcing a drop list needs both pinned), and an edit takes effect at the next editor start. A
    list with an invalid pattern falls back to the layer below, and finally to inheriting everything.
- **Accepted by the maintainer 2026-12-07** (A+ chosen 2026-12-01). Rollout: slice 1 (#2026, done), 2a (loader
  list-item validation, #2045, done), 2b (keys, report, notice, `:checkhealth`, log event, docs; #2048, done).
- **Consequences:** TRUST-003 is met (slice 2b, #2048). Servers keep nvim's environment by default (F-014); the report is an
  addition. Credentials exported for other tools reach servers until the user sets `lsp.env.drop`.
  Environment filtering is not isolation; the sandbox spike is #2042.
- **Re-evaluate if:** #2042 (sandbox), a decision to default `lsp.env.drop` to the 12 patterns (the RFC's D2), a
  server registry (per-server env), a second workspace-acting spawner (namespace), locked `set-union`
  pinning in the loader, RFC-0006 (remote agent environment).
- Refs: [RFC-0035](../docs/rfc/accepted/RFC-0035-child-process-environment.md), #1934, #2026, #2042, #2002,
  TRUST-003, F-014, D-058, INV-TRUST-1.

## D-078 — Folds and the fold options belong to the view: fold state keyed by ViewId, fold options in WindowOptions · decided (design)
- **Context:** #881. Folds, their anchors and `'foldmethod'`/`'foldlevel'`/`'foldenable'` were keyed by `DocumentId`,
  and only the focused pane showed folds. F-007 acceptance 2 and `view-window-workspace.md` §1.1 commit them as
  view-local. RFC-0037 probes nvim 0.12.7: folds and the three options are per window; `:split` copies them; an
  edit through any window moves every displaying window's manual folds; `:e`/`:b` restore the window's own
  `wininfo` entry, else a copy of the most recent one, closed windows included.
- **Decision:**
  - The TUI keeps one `FoldState` (folds, line anchors, computed-fold revision) per `ViewId`. Every pane
    reconciles, scrolls and paints its own folds. Retired Views drop their state and release their anchors.
  - Every copy (`:split`, `:vsplit`, `C-w s`/`v`, `:sfind`, a fresh View) follows the source's anchors to the
    current revision, clones it and anchors the clone at once.
  - A hidden View's folds **follow** edits made while it is away. This is an intentional divergence from nvim's
    stale line numbers (RFC-0017 style), recorded in `docs/parity/vim.md` VIM-FOLD. The trade-off is H2u: a
    deletion undone before the window returns loses the fold, where nvim's copy survives.
  - `'foldmethod'`, `'foldlevel'` and `'foldenable'` move into the core's per-window `WindowOptions`, beside
    `'foldcolumn'`. Fold ranges and open/closed bits stay frontend-only.
  - Which View a window gets on `:e`/`:b` is a core rule, for cursor and folds. It picks the window's own hidden
    View (`Window.last_views`), else a clone of the buffer's most recently hidden View, else a fresh View. A
    closed window's View stays hidden while it is its buffer's most recent View. `:ls` reads the own View, else
    the most recent. F2 (a shown source's current cursor is cloned) is a recorded divergence.
  - A shared provider for computed folds stays deferred behind the `FoldState` seam.
- **Accepted by the maintainer 2026-12-07** with every recommendation. Rollout:
  - v0.2.11: this acceptance, slice 1 (ViewId keying and the copy rule, after #841), and slice 2 (per-pane folds,
    with #1003);
  - v0.2.12: slice 3 (#2078, fold options window-local; done) and indent-fold open state across edits (#2081, done);
  - v0.3.1: slice 4 (#2079, View reuse), the per-window global option copy for all window options (#2080), and
    `:new`/`:vnew`/`C-w n` (#2082).
- **Consequences:**
  - Splits stop sharing folds, and unfocused panes show their own.
  - Until #2078 (done), the fold options stayed per buffer under per-view folds (interim semantics in the RFC).
  - Until #2079, View reuse takes the lowest-index hidden View (H1, H2, S3, Z1, Z2, W1, W3 recorded).
  - Until #2080, `:set` in one window reaches the next buffer opened in another. `:setlocal` does not leak (verified).
  - `view-window-workspace.md` §1 keeps the View as the logical owner, but the storage is a TUI table.
- **Re-evaluate if:** a stable `WindowId` lands with the layout tree, a second computed fold method (tree-sitter,
  expr, marker), a measurement of the per-view indent recompute, generational `ViewId`s, or a fixture the slice-4
  retention rule gets wrong.
- Refs: [RFC-0037](../docs/rfc/accepted/RFC-0037-view-local-folds.md), F-007, F-026, INV-DOC-VIEW, INV-ANCHOR,
  INV-HANDLE, ARCH-OWN-001, D-034, RFC-0017, #881, #1003, #820, #841, #2056, #2078, #2079, #2080, #2081, #2082.

## D-079 — A central scheduler on the main loop owns background work through bounded lanes, one wake-up and one per-pass budget · decided (design)
- **Context:** #968, #1870. D-018's trigger fired: F-011 and F-014 shipped with per-subsystem threads (PTY
  reader/writer, LSP reader/writer), an unbounded LSP inbound channel, no cancellation, and an event loop that
  polls every 33 ms (terminal) or 100 ms (language server) because no thread can wake it. Measured on
  `8ff7fbbf`: 2 threads idle, 4 with one terminal or one server; an idle `:terminal` costs ~1 % CPU and ~36
  context switches/s against ~0 idle. RFC-0038 compares per-subsystem threads, a scheduler on threads, tokio,
  a mio/poll reactor and an input-reader thread.
- **Decision:**
  - A scheduler owned by the main loop (a new `sched` module in `apps/tui`, no lock; the core stays pure and
    IO-free, D-039) owns every background producer as a **lane** (owner, bound, overflow policy with
    scheduler.md's names, cancel token). Blocking fd pumps stay std threads, spawned only through the
    scheduler. No async runtime; no new crate.
  - **Wake-up, Unix only:** a pump sends into its lane, then swaps an atomic flag to true and signals only if
    it was false; the loop clears the flag before it drains, so no wake is lost. The signal is a self-sent
    SIGWINCH (audited in RFC-0038) until ruse owns the tty reader (RFC-0030, unmerged branch
    `rfc/1118-own-tty-input-reader`, #1118 in v0.2.17), then that reader's wake pipe. On Unix `TERM_TICK_MS`
    and `LSP_TICK_MS` go; with nothing arriving and no timer due the loop blocks. Non-Unix targets keep the
    ticks (crossterm's Windows waker is private).
  - Budgets settled (D-018): pass order timers → ingest → paint → one key (a recorded divergence from
    scheduler.md §6, which drains all input first); **8 ms ingest per pass shared by all lanes** (was 8 ms per
    terminal), round-robin from a rotating start, FIFO within a lane; a PTY slice stays 256 bytes (about
    0.1 ms of scrolling since #1807, bench `term_scroll`), so a key under a flood waits ≈ 8.5-9 ms on a
    50×200 grid plus one LSP message; an LSP slice is one message, measured in slice 2. Lane bounds: PTY out 64 × 4 KiB
    `NeverDrop`, PTY in 64 KiB `RejectNewest`, LSP out 32 MiB with `didChange` coalescing, **LSP in 128 MiB of
    frame bytes `NeverDrop`** (was unbounded). A 1-worker pool, started lazily, for CPU jobs; in-process jobs
    check their cancel token at least every 3 ms of work.
  - Still open: per-owner CPU/memory/IO/bandwidth budgets, fairness weights, aging, priority inversion and
    degrade tiers (one owner class exists; re-evaluate with a plugin host, a remote session or a second
    CPU-job owner); LSP deadlines and debounce (v0.2.14).
  - INV-SCHED-1's v0 scope: work that outlives the command that started it. The signal watchdog, the reaper,
    and command-scoped helpers (shell feeder/reader, non-Unix clipboard reader) are out of scope.
  - A terminal's lane ends with its buffer, not its window (nvim 0.12.7 keeps the job of a hidden terminal);
    view-scoped tasks end when their View is retired.
  - F-011 acceptance 3 is amended in slice 1 to a bounded on-loop feed: PTY output is read off the main loop
    and fed to the grid within the per-pass budget.
- **Accepted by the maintainer 2026-12-09**; its open questions were decided by the lead under the maintainer's
  delegation, each as recommended:
  Q1 the ingest budget is 8 ms total, not per kind; Q2 the LSP-in bound is 128 MiB of frame bytes, `NeverDrop`;
  Q3 the kill-switch is the `RUSE_SCHED=tick` env var for one release, no config key; Q4 the SIGWINCH waker
  ships now, until ruse owns the tty reader; Q5 the scheduler is a `sched` module in `apps/tui`, noted on
  C-SCHEDULER in `spec/PRD.yaml` at acceptance; Q6 a terminal's job ends with its buffer, not its window; Q7
  INV-SCHED-1's annotation is rewritten to the v0 scope at acceptance; Q8 one key per pass stays, and draining ready
  input first is a v0.2.14 follow-up issue. Order: slice 1 after RFC-0040's slice 2 where possible; slice 4
  with or before RFC-0041's slice 2; slice 5 with RFC-0039's slice 5.
- **Rollout:** slice 1 PTY lanes, Unix waker, shared budget, kill-switch, F-011 acceptance 3 (#1870,
  v0.2.13); slice 2 LSP-in lane, task records, `:checkhealth` section (#968); slice 3 worker pool and
  completion queue, journal hash first (#968); slice 4 `$/cancelRequest` and the `executeCommand` deadline
  (#1021, #2010, v0.2.14; the debounce and the other kinds' deadlines moved to #2362, v0.2.15, which shipped the deadlines and measured the debounce, not built); slice 5 tree-sitter parse off the loop (after #971, #972); slice 6 file watcher lane (#1012).
- **Re-evaluate if:** ruse owns the Unix tty reader (RFC-0030; waker, then a Unix `poll` reactor for the
  pumps); thread count matters (more than ~8 servers or terminals, or a thread-count regression); a plugin
  host, remote session or second CPU-job owner exists; the latency gate shows key-to-paint p99 above 16 ms
  under a flood; an LSP message dispatch costs more than ~2 ms.
- **Amended 2026-12-11 (#2220) — the wake-up rule; the rest is unchanged.** A pump sets the flag and signals
  only if the loop waits for a key, at most once per wait (the loop marks itself sleeping before it polls and
  does not block if the flag is already set); it no longer signals whenever the flag was clear. A `SIGWINCH`
  pending while the loop was busy came out of crossterm's next poll ahead of a key typed meanwhile, and
  crossterm's edge-triggered tty registration did not report that key again until more input arrived: under a
  flood that drains dry every pass (macOS), keys starved. The race a real resize has always had remains, in
  narrow windows; ruse's own tty reader (RFC-0030) removes it. RFC-0038 § Amendments.
- **Amended 2026-12-12 (#2237) — the budget rule, wake mode only; the rest is unchanged.** Accepted under the
  maintainer's delegation 2026-12-12, after an independent review to READY.
  - **Why:** the trigger "key-to-paint p99 above 16 ms under a flood" fired (18-20 ms). A key typed during a
    pass waits for the rest of that pass, and then for a whole next pass that ingests a full 8 ms budget
    before painting it. The ≈ 8.5-9 ms above counted one ingest; the measured wait is about two passes.
  - **Rule 1:** in wake mode, once the scheduler is armed, ready input ends a pass's ingest after at least
    one step. Ready input is the CTRL-C check's read-ahead or a zero-timeout crossterm `poll`, checked at most
    every 250 µs. Any event counts. Not while a replay is pending. Every painted pass still ingests at least
    one step, so continuous input lowers the ingest to one step per pass, never to zero.
  - **Rule 2:** the pass after a typed key ingests one step. A typed key is a key with `from_replay` false
    that is not a Release (terminal input, the read-ahead, a prompt answer, an Alt chord's tail), or a
    bracketed paste; a replay that starts clears the mark. Queued output keeps the next pass immediate, and a
    replay's painted passes keep the full budget.
  - **Unchanged:** one key per pass; the 8 ms budget for every other pass; tick mode.
  - **Measured** (prototype, `yes` flood):
    - 50×200 at load ~4: p99 2.47 ms.
    - 100×400 at a steady load of 10-12, three runs: p99 4.4-10.3 ms; max 6-47 ms, the max from CPU
      contention stretching one phase (a 48 ms frame), not a third pass.
    - Either rule alone: p99 ~10-12 ms.
    - Flood throughput while typing: about a quarter lower (12,086 → 8,962 slices/s at 50×200).
  - **Left open:** the Terminal-Normal snapshot that runs every pass (#2270) and the cost of cell-writing slices
    (#2205). RFC-0038 § Amendments.
- **Amended 2026-12-12 (D-085, #1020) — the LSP out lane; the rest is unchanged.** "LSP out 32 MiB with
  `didChange` coalescing" now reads: ranged `didChange` frames of a document generation queue to
  `min(text bytes, 1 MiB)`, past which one deferred full text (serialized by the writer thread) replaces them
  and takes later changes in place; a deferred text counts 0 while it backs the document's last-sent text
  and its bytes once orphaned, and a refusal past the 32 MiB bound degrades the client as before.
- **Amended 2026-12-13 (#2205) — the PTY slice; the rest is unchanged.** "A PTY slice stays 256 bytes" now
  reads: at most 256 bytes, and it ends early, before its next escape sequence, once the grid's bulk operations
  (erases, row blanks, ICH/DCH, RIS, the alternate screen; DECALN and REP weighted for their allocation) wrote
  64 Ki cells (`SLICE_CELLS`). A cell-writing slice cost 13-42 times a scroll slice at 100×400 (bench
  `term_slice`, RFC-0038 § Amendments) and a key waits for up to two slices (#2237). A slice overshoots by at
  most one sequence: a screen of cells, a floor that grows with the grid (DECALN a screen of text cells,
  weighted 16), except ED 3, which frees the whole scrollback at once, bounded by `'scrollback'` (counted, so
  the rest of its slice ends; making it cheap is #2345). Where a slice ends changes no cell. RFC-0038
  § Amendments.
- **Amended 2026-12-13 (#2184) — typeahead holds the paint (Q8's follow-up); the rest is unchanged.**
  - **Rule:** in the TUI loop, a pass holds its paint while a typed key already waits (the Alt chord's key
    half, the CTRL-C check's read-ahead, or a zero-timeout crossterm `poll`), no replay is pending, the
    status message is the one the last painted frame laid out and that frame laid out no hit-enter or
    `-- More --` prompt, and less than 8 ms (B2) has passed since the last paint (checked first, so a pass
    past it does not poll). A held pass runs the timers, the pre-frame (windows laid out as for a painted
    frame), the focused buffer's syntax refresh (the tree-aware indent reads it), the post-render and its
    key, and skips the gather, its ingest, the render and the write. A language-server request syncs its
    document first when the server's copy lags, as nvim flushes changes before every request.
  - **Why:** nvim v0.12.7 reads every waiting key before it flushes (`state.c:59-79`), unbounded; a burst of
    200 keys paid 200 frames here (p50 to the last key's paint 47-364 ms idle, 0.4-2.4 s beside a `yes`
    terminal). The 8 ms bound exists because ruse feeds the lanes only in painted passes; the message guard
    because ruse decides the hit-enter and `-- More --` prompts while painting.
  - **Unchanged:** one key per pass (B1), #2237's rules for painted passes, the replay hold, bracketed paste.
  - **Measured:** 200 frames → 3-8 per burst; p50 18-58 ms idle, 48-155 ms beside a `yes` terminal (bench
    profile, load 205-240, provisional). RFC-0038 § Amendments.
  - **Unsettled:** the cost to keys typed one at a time (one zero-timeout `poll` per pass within 8 ms of a
    paint) could not be told from noise at that load; it is to be re-measured on an idle machine (#2346).
- **Amended 2026-12-13 (#1021):** slice 4's `$/cancelRequest` shipped; the debounce and the other kinds'
  deadlines moved to #2362, to be measured first. The rest is unchanged.
- **Amended 2026-12-14 (#2362):** every LSP request kind has a fixed deadline, measured against rust-analyzer:
  10 s for hover, goto, code actions, formatting, completion and resolve, 30 s for references and rename
  (a command keeps 120 s). A request past it is cancelled and reported once per unresponsive server;
  completion and resolve silently. The `didChange` debounce was measured and not built. RFC-0038's budget
  table.
- **Amended 2026-12-18 (#2288, #2415, RFC-0049 slice 3) — the event source behind the wake; the rest is
  unchanged.** "So no wake is lost" above now also holds for the tty: the loop waits for keys and wakes in
  crossterm's level-triggered Unix source (the `use-dev-tty` feature: `poll(2)`, on macOS `select(2)` through
  the `filedescriptor` crate, on the tty and the `SIGWINCH` pipe at every wait) instead of its edge-triggered
  mio source, which returned `Resize` for a signal reported first in a batch and dropped the tty's readiness,
  so a typed key, `:q!` included, sat unread until another byte (#2288; #2220 above only narrowed it). The
  wake is still the self-sent `SIGWINCH`; when it and a key are ready in one wait, the key is read first and
  the wake at the next wait, which then does not block. Not covered: a lone partial escape sequence (`ESC [`,
  `ESC O`) still blocks crossterm's read of the tty until the next byte, wakes included (#2525). That source never polls at a zero timeout, so terminal
  events go through `apps/tui/src/terminal/events.rs` (a non-blocking check waits 50 µs; `clippy.toml` bans
  `crossterm::event::{poll, read}` elsewhere), and rule 1's input check (and #2184's paint hold) reads
  `FIONREAD`, asking crossterm only while a read may have left decoded events. One new transitive crate, `filedescriptor` (with `thiserror`; DEP-CROSSTERM). Proven by
  `pty_sched.rs` `a_key_ready_with_a_wake_in_one_wait_is_read`, which forces the collision through a
  debug-build hook (`RUSE_DEBUG_COLLIDE_DIR`) and fails on the mio source. INV-WAKE; scheduler.md
  § Waking and tty readiness.
- Refs: [RFC-0038](../docs/rfc/accepted/RFC-0038-central-scheduler.md), D-002, D-018, D-019, D-034, D-039,
  INV-SCHED-1, INV-ASYNC-ORDER, INV-QUERY-SNAPSHOT, SCHED-001, SCHED-002, SCHED-003, MULTI-005, F-011, F-014,
  #968, #1870, #770, #1740, #1805, #1021, #2010, #1012, #1118, #970, #971, #972, #2220, #2237, #2184, #2270,
  #2205, #2204, #2362, #2288, #2415.

## D-080 — The query layer for v0: the core snapshot carries the line index, one freshness rule stamps every async result, caches are inventoried; the Query engine waits for a boundary · decided (design)
- **Context:** #970, #971, #972, #975. query-and-snapshot.md promises a `Query` trait with a six-entry
  catalog, a `DocumentSnapshot` with lines, diagnostics, syntax and kind, `Stamped<T>` with one freshness
  rule, and caches with complete keys. On `8ff7fbbf`: `DocumentSnapshot` (revision, text, anchors) has no
  production caller; line starts are computed four ways (the core's index carried through edits, 18 µs at
  100,000 lines; the TUI `LineIndex`, its per-pane copies and fallbacks, and the LSP `LineStarts`, each a
  1.38 ms rescan); each LSP reply kind checks freshness its own way, and goto, references and diagnostics
  not at all (#948, #778); six TUI caches have no inventory, size or cached-versus-fresh test. RFC-0039 compares ad-hoc caches
  under one rule, an own memoising query engine, and salsa (measured +225 KiB, 13 new crates).
- **Decision:**
  - The core `DocumentSnapshot` gains the buffer id and the core's carried line index (`Arc<Vec<usize>>`,
    still built lazily), and `BufferKind` once #945 lands. The TUI `LineIndex`, its fallbacks and the LSP
    `LineStarts` read it. Syntax trees and diagnostics are not core snapshot fields: they are frontend-owned,
    stamped values (tree-sitter is frontend-only, D-042 keeps the core dependency-free).
  - One rule for every async result: `Stamped { doc, base, payload }`; `freshness(doc, base)` is `Current`,
    `Behind` or `Gone`; each payload kind declares `Exact` (edits, jumps, locations: only when current),
    `Rebase` (only for a value that re-derives the changed span, a syntax tree: the single prefix/suffix span
    between the `base` snapshot and now clamps positions between distant edits) or `Show` (position-free,
    hover; this narrows INV-ASYNC-ORDER's "stale results are dropped" to payloads with positions); per
    consumer the highest base wins. Goto and references become `Exact`; goto is also dropped unless the
    requesting View is still live, focused and at the requested cursor byte (part of the `Goto` kind's
    declaration) (positions-history.md; nvim 0.12.7 and Helix 25.07.1 jump anyway); diagnostics are
    `Exact` at ingest and then stored as anchors that follow edits (v0.2.14, #778). This replaces
    query-and-snapshot.md §3's "Rebasable through anchors".
  - Every cache is listed with its inputs, invalidation and bound, keys every input it reads, reports
    entries, bytes, hits, misses and rebuilds (`:checkhealth`, `cache.*` events), and is covered by one
    cached-equals-fresh property test.
  - The `Query` trait, `QueryEngine`, `ViewSnapshot`, `WorkspaceSnapshot`, the six-entry catalog and the
    decoration provider are deferred (D-039 deferred their plugin, remote and render-IR readers); #970 is
    retargeted. No salsa, no own memo engine: the tree-sitter tree and the line index are incremental from
    their previous value, which revision-keyed memoisation does not model.
  - Core additions are plain data (no threads, no IO, D-039); the snapshot holds no View state (D-003); folds
    stay frontend state (D-078).
- **Accepted by the maintainer 2026-12-09**; its open questions were decided by the lead under the maintainer's
  delegation:
  Q1 #970 is deferred; Q2 diagnostics behind the buffer are dropped (`Exact`) and the accepted set anchored at
  `Current`, on the condition that slice 4 advertises `textDocument.publishDiagnostics.versionSupport: true`
  (today `initialize` sends only `relatedInformation`), a stated departure from nvim, which ignores `version`;
  Q3 goto and references are `Exact` with goto's focus-and-cursor guard (alternative noted, not chosen: target
  the requesting View, nvim's `win`, instead of dropping on a focus change); Q4 syntax and diagnostics stay out
  of the core snapshot and query-and-snapshot.md §2 is amended; Q5 CACHE-002 reads "every input the value
  reads, named"; Q6 #1020 gets its own design (v0.2.14) and does not reuse the journal's change log (single
  consumer, may drop its contents); Q7 `Stamped` and `freshness` live in the core.
- **Interim `lines`:** the snapshot's `lines: Arc<Vec<usize>>` and `line_starts()` are interim; RFC-0042's
  block store replaces them when its slices 2-6 are triggered. Slice 1's new callers use `line_of`,
  `nth_line_start` and the line count, not the raw slice.
- **Rollout:** slice 1 snapshot line index (#971, v0.2.13, before RFC-0042's slice 1); slice 2
  `Stamped` and the rule, LSP guards and goto (#972, v0.2.13); slice 3 cache inventory, keys, counters,
  differential test (#975, v0.2.13); slice 4 anchored diagnostics and `versionSupport` (#778, v0.2.14, after
  RFC-0040's slices 1 and 6); slice 5 `Rebase` for an off-loop parse (with RFC-0038 slice 5); slice 6
  `BufferKind` in the snapshot (with #945, RFC-0040's slice 3).
- **Depends on:** nothing in RFC-0038 for slices 1-4; slice 5 needs RFC-0038's worker pool and completion
  queue, whose drain applies this rule (D-079). The other way round, RFC-0038's slice 5 (off-loop parse) needs this RFC's
  slices 1 and 2 (a `DocumentSnapshot` with lines, a `Stamped<Tree>` held in the TUI) in place of "#971
  (`syntax` in the snapshot)"; RFC-0038 was changed to match.
- **Re-evaluate if:** a reader crosses a thread, plugin or remote boundary with view state (then build the
  catalog, #970); the derived-data graph deepens (a value derived from several often-changing derived values);
  rebasing by diff shows above ~1 ms a frame, or #1020's own design adds an edit history (then rebase through
  edits); the flat text store is replaced (#1672, RFC-0042).
- Refs: [RFC-0039](../docs/rfc/accepted/RFC-0039-query-layer-and-snapshots.md), D-001, D-002, D-003, D-018,
  D-019, D-034, D-039, D-042, D-063, D-078, D-079, RFC-0038, INV-QUERY-SNAPSHOT, INV-ASYNC-ORDER,
  INV-DOC-VIEW, INV-ANCHOR, CACHE-001, CACHE-002, CACHE-004, CACHE-006, C-QUERY, #970, #971, #972, #975, #778,
  #948, #1020, #1021, #942, #945, #973, #1672.

## D-081 — Ids, anchors and buffer lifetimes: never-reused handles, anchor generations across a reload, drained lifecycle events, the kind on the Document · decided (design)
- **Context:** #973, #942, #945, #949, #2074. On `80a00aee`: `DocumentId` and `ViewId` are public-field indexes
  that are never reused (the arenas only grow), and `DocumentId` is the buffer number users type; nvim v0.12.7
  never reuses buffer numbers, window ids or extmark ids either. A retired View keeps a 4,984-byte slot (10,000
  split/close cycles: 2.7 → 54 MB), and every `:bd` leaks a hidden View that each later command pins (1,000
  `:bd`: a motion 0.8 µs → 278-427 µs). `Document::replacing` (`:e!`, terminal snapshots) restarts anchor
  generations, so an old anchor id aliases a new anchor (#2074, reproduced in the core); #2137 already forgets
  every View's fold anchors on `:e`/`:e!`/`:find`, but terminal snapshots and `:g` stay exposed, and an aliased
  id passed to `remove_anchors` deletes another owner's anchor. Retirement is seen by five polls; seven frontend
  maps are never pruned and no LSP `didClose` is sent. There is no buffer kind. #942's "sorts on
  every apply" and #949's "the doc claims v0 records the metadata" are stale. Full design and measurements:
  [RFC-0040](../docs/rfc/accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md).
- **Decision:**
  - `DocumentId` and `ViewId` stay monotonic and never reused, with private fields; each id type declares its
    scope (session, document, never persisted); INV-HANDLE reads "never reused in its scope, or
    generation-checked". A source scan keeps process-local ids out of the journal, trace, LSP and remote code
    (ID-003). The arenas hold live entries only. `remove_buffer` reuses a hidden View (RFC-0037's C2, moved
    earlier). `WindowId` (counting from 1000, as `win_getid()`) comes with its first consumer.
  - `AnchorStore` generations survive `Document::replacing`: every old id resolves to `None`. On any replace
    every View on the buffer first follows and re-anchors its folds against the old Document, so the step is
    idempotent when no re-read happens (at the call sites: in
    `edit_reloading` before the edit, before each `replace_snapshot`), then forgets its dead fold anchors. On a
    re-read, windows showing the buffer drop their
    folds (as #2137 does); hidden Views keep the fold ranges that fit the new text and drop those past its end
    (nvim F1, F2), and the kept ranges are re-anchored at the replace so they keep following edits (RFC-0037
    Q2). This narrows #2137, which drops hidden Views' folds too. On a terminal snapshot every View keeps the
    ranges that fit, shifted up by the dropped lines like the cursor. The drained `Replaced` event can carry
    only the after-replace steps; the follow stays before the replace.
  - The workspace records `Lifecycle` events (`BufferWiped`, `ViewRetired`, `Replaced { reason }`); the frontend
    drains them once per pass, prunes every id-keyed map in one place, asserts in debug builds that none holds a
    retired id, and (v0.2.14) sends LSP `didClose`, and close-and-reopen on `:e!`. This is RFC-0034's
    "retirement Effect".
  - `BufferKind` is a `Document` field with nvim `'buftype'` names (`Normal`, `NoFile`, `Terminal`; more with
    consumers); the snapshot copies it (RFC-0039 slice 6). The listed bit stays on the buffer list; "hidden" is
    derived, not stored.
  - Anchors get frontend-allocated namespaces (`AnchorNs(u16)` in the slot, no memory cost), with per-namespace
    counts and clear, as nvim's extmark namespaces. The resolve trace is deferred.
  - The transaction id is `(DocumentId, result Revision)`. A session-local `Cause` from the frontend is stamped
    on each change entry and logged at `debug` with the frame that shows it; nothing is persisted, the core reads
    no clock, and persistence §6's idle undo break is removed (nvim has none).
- **Accepted by the maintainer 2026-12-09**; its open questions were decided by the lead under the maintainer's
  delegation, each as recommended:
  Q1 `WindowId` comes with its first consumer (#2079); Q2 live-only arenas in v0.2.13 if time allows, else
  v0.2.14; Q3 C2 moves into slice 2; Q4 anchors are retired on a reload, not kept clamped; Q5 the `:e!` fold rule
  as proposed (shown windows drop, hidden Views keep the ranges that fit); Q6 `'buftype'` names (`NoFile`); Q7 a
  drained list, not an `Effect`; Q8 `Cause` is not persisted in RJ01; Q9 the resolve trace is deferred; Q10
  `:bd`/`:bunload`/`'bufhidden'` parity is a next-milestone follow-up issue. Order: RFC-0039's slice 4 (D-080)
  lands after slices 1 and 6 here; slice 3 lands with RFC-0039's slice 6; slice 2 before RFC-0038's slice 1
  (D-079) where possible. As landed, RFC-0039's slice 4 (#778) came before slice 6, an inversion: diagnostic
  anchors sit in namespace 0 until the #963 work moves them into their namespace (#942).
- **Rollout:** v0.2.13: slice 1 anchor generations across a reload and the `:e!` fold rule (#2074,
  ships alone); slice 2 lifecycle events, one prune pass, the `:bd` View leak (#945); slice 3 `BufferKind` (#945);
  slice 4 id scopes and privacy (closes #973; its `WindowId` part moves to #2079); slice 5 live-only arenas (#2186). v0.2.14: slice 6 anchor
  namespaces (#942); slice 7 `Cause` and the log chain (#949; shipped, from a `ChangeMeta` record, below). Follow-ups: `:e!` undoable under `'undoreload'`;
  `:bdelete`/`:bunload` keep the number and unload.
- **Amends:** D-075's wording (`Scratch` → `NoFile`; the retirement `Effect` → a drained list); INV-HANDLE; and
  the texts that call `DocumentId`/`ViewId`/`WindowId` generation-checked, listed in RFC-0040 § Texts amended:
  accepted RFC-0002, RFC-0008, RFC-0010, RFC-0018 and RFC-0037; `view-window-workspace.md` (INV-HANDLE, the
  `Generational` sketch and its uses); `stability-and-observability.md` `:49`, `:160`, `:342`;
  `anchor-store.md:82`; `query-and-snapshot.md:124` and its `DocumentSnapshot` sketch; `buffer-arena-and-global-state.md:69`, `:310`; `spec/ARCHITECTURE.md:62`.
- **Depends on:** nothing. RFC-0039 (D-080) slice 6 and its `Gone` rule, and RFC-0038 (D-079) lane and
  view-task cancellation, read this
  decision's kind, events and never-reused ids.
- **Re-evaluate if:** an id must cross a process boundary (then a persistent `ResourceId`, RFC-0008); live Views
  or buffers reach thousands; an anchor owner needs positions kept across a reload; persistent undo or an audit
  trail is designed; an LSP edit spans several transactions in one document.
- **Amended 2026-12-12 (#783) — the LSP side of `Replaced { Reload }`; the rest is unchanged.** `BufferWiped`
  sends LSP `didClose` as decided. `:e!` does not close and reopen the document on its server: it reaches the
  server as a ranged or full `didChange` of the new text (D-085's #783 amendment).
- **Amended 2026-12-13 (#949) — where the `change` events come from; the rest is unchanged.** The journal's
  change log records only for journaled buffers (a journal writer turns it on), so a chain read from it would
  stop silently at the unnamed buffer, `'noswapfile'` and every session without a journal. Each `Document`
  instead keeps a change-metadata record (`ChangeMeta`: cause, base and result revision, origin; no edits, so
  nothing is cloned), off by default at one branch per change, on for every buffer but a terminal's while the
  log wants `debug`, bounded at 1024 entries between drains with a dropped count; a wiped buffer hands its
  record on. The session drains it each pass and logs `change`; a pass's `input` is logged only before its
  first change and a `frame` only after a change, so an idle or streaming loop logs nothing. The frame is
  counted where the paint gathers its input. `ChangeEntry.cause` is still stamped and
  still not written by RJ01; the `Cause` stays session-local, logged and never persisted. RFC-0040 R6's
  amendment has the detail.
- Refs: [RFC-0040](../docs/rfc/accepted/RFC-0040-ids-anchors-and-buffer-lifetimes.md), D-001, D-002, D-003,
  D-023, D-039, D-040, D-057, D-063, D-064, D-075, D-078, RFC-0008, RFC-0018, RFC-0034, RFC-0037, INV-HANDLE,
  INV-ANCHOR, INV-BUFFER-KIND, INV-DOC-VIEW, INV-ASYNC-ORDER, INV-ORIGIN, ID-001, ID-002, ID-003, CORE-14, #973,
  #942, #945, #949, #2074, #2079, #2137, #2077, #947, #951.

## D-082 — Every error and warning on the message line carries a stable code: the Vim number where nvim gives one, a ruse name where it does not · decided (design)
- **Context:** #964. D-016 and RFC-0010 promise typed errors with stable codes and context chains; D-040 deferred
  the `ErrorCode` API to the LSP or plugin slice, and that trigger fired when `apps/tui/src/lsp/` shipped (#963).
  Measured on `8edccf1d`: 125 distinct Vim E-numbers in non-test literals (all nvim v0.12.7 help tags), recovered
  from the text by three parsers (`log.rs:124`, `headless.rs:570`, `labels.rs:101`); about 16 error call sites pass
  a literal with no code and 4 print a fake `E:`; no error type has `source()`; LSP spawn failure and server exit are
  only logged. nvim numbers no LSP or Lua failure. RFC-0041 compares Vim numbers only, a ruse namespace mapped to
  Vim numbers, one code per condition, a parsed code on the message line, an `ErrorReport` with links, and
  `thiserror`/`anyhow`/`snafu`/`miette`.
- **Decision:**
  - `ErrorCode` (pure data in `ruse-core`): `E<n>`/`W<n>` when nvim v0.12.7 gives that number for the condition,
    else a dotted ruse name `<area>.<name>`; the six `config.*` codes are adopted unchanged. The type, the core's
    constants and table live in the core module `code` (`ruse_core::code::E486`); the TUI's in a module `codes`;
    `lsp.*`-style names stay out of the core.
  - Every `Kind::Error` and `Kind::Warning` message on the message line (`Status`) carries a code; `Info`/`Echo` do
    not; an invariant violation never does (D-016, STAB-2), and Vim's internal-error numbers (`E315` family) are never
    used. The CLI's stderr lines and exit statuses are out of scope. `ExprError::code()` is the model core accessor.
  - `ErrorReport` (TUI): links (code, kind, text), cause first, plus log-only context fields (static strings,
    numbers, hashes). `Status` shows the links as the rows of one message (RFC-0027's hit-enter prompt when they
    exceed `'cmdheight'`, as nvim shows `E54`, `E476` and the prompt) and keeps one `:messages` entry per link; the
    last link's code is the `emsg`. A failure is logged once: by its owner's existing event (`lsp.*`,
    `save.failed`, `journal.failed`) with a `code` field, else by one `message` event per report. Error codes and
    log event names are separate lists. The core returns codes and texts, never reports (D-039).
  - Ruse codes are not printed in message text. No new crate.
  - Stability: a code is never reused; until a plugin API exists it may be removed, and a Vim number corrected by a
    parity fix; with a plugin API the table becomes additive-only.
  - Namespaces: plugin error codes take their D-006 reverse-DNS namespace when slice 5 exports the table; core
    codes stay `area.name` with no prefix, because the code space also holds Vim numbers and the `config.*` codes
    are already documented stable.
- **Accepted by the maintainer 2026-12-09**; its open questions were decided by the lead under the maintainer's
  delegation, each as RFC-0041 recommends: Q1 code space C (B with aliases on a plugin API); Q2 slice 1 in v0.2.13; Q3
  one table per crate, checked as one set; Q4 dotted ruse codes, `config.*` kept, plugin codes reverse-DNS (above);
  Q5 nvim's shapes for LSP text, settled in slice-2 review; Q6 no Emacs condition symbol per code now; Q7 warnings
  share the space; Q8 combined messages split in slice 3 with the hit-enter prompt, oracle fixtures first; Q9
  `Status` is not renamed, a doc comment instead; Q10 a code is never reused, and is removable or correctable until
  a plugin API, then additive-only. Order: slice 2 lands with or after RFC-0038's slice 4 (#2010, D-079).
- **Rollout:** slice 1 code beside the text in `Status`/`History`, two parsers deleted, no visible change
  (#964, v0.2.13); slice 2 `ErrorReport` and `lsp.*` codes, server failures shown (with #773, #963, v0.2.14); slice 3
  Vim chains as rows, `E212` and `E870` texts (fixed first by #2163, v0.2.14) as coded links, fake `E:` and `Debug` messages coded; slice 4 core error
  codes on `ExprError::code()`'s model, `Status::error` requires a code; slice 5 (plugin API) export to `spec/contracts/`, additive-only gate.
- **Amends:** D-040's deferral of the `ErrorCode` API (re-scoped: its LSP trigger fired); an amendment line is
  recorded on D-040.
- **Re-evaluate if:** a plugin API or the remote protocol exposes codes (aliases, additive-only); Vim reuses a
  number; more than about 10 error types need `source()` or `thiserror` enters the tree; the Emacs profile needs
  codes users see.
- **Amended 2026-12-12 (#773) — slice 2's LSP part, as shipped; the rest is unchanged.** `lsp.request_failed`,
  `lsp.server_crashed` and `lsp.spawn_failed` are shown (`lsp.request_timeout` shipped with #2010). Departures
  from the text above and RFC-0041: (1) an owner's event carries the shown code in a field named `error_code`,
  not `code`, because `lsp.exited` already uses `code` for the exit code; (2) `lsp.request_failed` names the
  request by `kind` (its consumer name, `lsp.formatting`), not `method`, the name the freshness counters and
  tasks already use; (3) a single-link message is given by `Status::give_logged` (shown and kept, no `message`
  event) in place of `ErrorReport` / `report_logged` for now; (4) the N10 text ships as `language server <key>
  quit with exit code <n> and signal <s>` (the server key, not nvim's `Client <name>`, and no log-file hint),
  an error reply as `<feature> failed: <message>` (the shape of ruse's other LSP reports, the JSON-RPC code
  logged as `rpc_code`), and N9 as `language server <key> failed to start: <program> is not installed, not on
  PATH, or not executable`, a warning; `RequestCancelled`, `ContentModified` and `ServerCancelled` are logged,
  never shown, as nvim does. `ErrorReport` and `lsp.frame_error` remain, as #2326 (v0.2.15); retiring a server
  after an `initialize` error ships with #963 (RFC-0046, D-087, v0.2.14).
- **Amended 2026-12-14 (#2326, #2367) — `ErrorReport` and `lsp.frame_error`, as shipped.** `ErrorReport` (TUI,
  `app/messages.rs`) holds the links (each a coded `Msg`), cause first, each kept as its own `:messages` entry.
  How the line shows them depends on what gave them: a failure the user just typed (`:lsp stop x y`, one error
  per name) shows every link as a row with the last link's kind and code (`Status::report`, one `message`
  event with every code), as nvim does with its hit-enter prompt; a failure that happened on its own (a
  server's end and the request it failed, in one pass) shows its cause alone, one row, with no prompt to take
  the keys being typed, as nvim 0.13 shows one message there (`Status::report_cause_logged`, no `message`
  event, as the owners log each link). `Status::give_logged` stays as the one-link form. Context fields are
  not built: every LSP failure is logged by its owner's event, which carries them. A server that sends a
  message that cannot be framed (no or a non-numeric `Content-Length`, an over-long header line, a
  non-UTF-8 header; a header cut short by EOF is the stream's end) is a crash shown as
  `language server <key> sent a malformed message` (Warning, code `lsp.frame_error`), logged once as
  `lsp.frame_error` with `server` and `error_code`.
- Refs: [RFC-0041](../docs/rfc/accepted/RFC-0041-error-codes-and-reports.md), D-016, D-017, D-034, D-039, D-040,
  D-041, D-006, RFC-0027, INV-ERR-CLASS, INV-STATUS, INV-ADDITIVE, STAB-002, ENG-ERR-001, F-014, #964, #773, #963,
  #2010, #949, #911, #2162, #2163.

## D-083 — Buffer storage for large files: whole-buffer scans leave the keystroke path first; the text becomes own line-aligned 16 KiB blocks, API first and representation last · decided (design)
- **Context:** #1672. A key on a 100 MB file costs 76.9 ms (`x`), 78.1 ms (typing) and 182 ms (`u`) through the
  real key path; the flat `Arc<Vec<u8>>` copy is 2.1 ms of an `x`. The rest is whole-buffer newline scans that
  run whatever the storage (the TUI line index rebuild, `count_newlines` in the fold follower and the line
  report, `line_of` from byte 0 in the change list, `U`, insert start and undo replay). A prototype that reads
  the core's carried line index at nine of them takes `x` to 2.66 ms and `u` to 108 ms, storage unchanged;
  with #2172's fix (`EditList::apply_to` reserves `buf.len()`, so a growing edit reallocates the text to 2×,
  and macOS libmalloc keeps the freed large blocks resident: RSS 398 MB → 3.2 GB after 21 typed characters on
  100 MB) typing is 2.69 ms too. The copy is then most of an edit (2.0 of 2.7 ms), inside a frame at 100 MB
  but linear (about 20 ms at 1 GB, inferred). Every holder of the text is a whole copy: at rest the Document
  and `Session.initial` (2× the text, measured), and during an edit or frame commit's `entry_text`, the
  frame's `text_arc`, the wanted column and, in the binary, the journal base. 210 production call sites
  read the whole buffer (`Document::bytes`/`text_arc`/`as_str`, compiler-counted). RFC-0042 measures a flat
  buffer, copy-on-write in place, ropey 1.6.1, crop 0.4.3, a piece table and line-aligned blocks on 1, 10 and
  100 MB.
- **Decision:**
  - Slice 1: no whole-buffer scan on the keystroke, insert and undo paths (including `undo_target`'s
    `nth_line_start` from byte 0); they read `Document::line_of`, `nth_line_start` or `line_starts()`, and
    carries compose across several transactions before a read. Takes in #2172 (moved to v0.2.13) and shares
    `Session.initial` with the opening buffer (an `Arc`, not a clone), so the text is held once at rest. No
    storage change.
  - Scheduling (decided by the lead, 2026-12-09, differently from RFC-0042's recommendation): the block store
    below is THE storage design, but only slice 1 is scheduled now. Slices 2-6 start when RFC-0026's
    re-evaluation trigger fires: a large-file workload becomes a stated goal, or the per-edit cost on a file the
    user edits passes a frame budget.
  - The text becomes a core value type `Text`: bytes (any bytes, not only UTF-8), immutable once shared, O(1)
    clone; byte offsets stay the coordinate. Its representation is line-aligned blocks of at most 16 KiB under
    `Arc` with a per-block length and newline-count index; a block ends after a `\n`; a line longer than a
    block is a block of its own (nvim's memline rule), so a line is always one contiguous slice.
  - API first, representation last: `Text` lands over today's single buffer; the keystroke-path readers move
    to it, and so do the whole-list line consumers (the TUI `LineIndex`, RFC-0039's snapshot `lines`, the
    report, the fold follower), onto `Text` line lookups (gate: no whole-buffer materialisation and no
    whole line-list build on those paths); then `Text` switches to blocks, each with a required line-start
    cache, and the carried line-start list goes.
    `Document::bytes()` stays as a materialising escape hatch for save, `:%s`, filters and full-text LSP.
  - Unchanged: `Edit`/`EditList`/`BytePos`, the anchor store and its Fenwick ranks, undo payloads and
    RFC-0026's bound, RJ01 (schema 1.2), the trace. `LineMap`, inverse edits, search and tree-sitter input read
    through `Text`.
  - No crate: DEP-ROPE is re-pointed to `usage: own`; D-042's `TextStorage` trait injected from the frontend
    is replaced by the concrete core type (D-042's byte-offset seal stays). The core stays IO-free and
    thread-free (D-039); the Document still knows no View (D-003).
- **Rejected:** ropey and crop (store `str`; ruse keeps invalid UTF-8 bytes, RFC-0025; a dependency on the
  kernel's critical path), a piece table (O(pieces) without a balanced tree; lines straddle pieces; its
  load-without-copy benefit needs an mmap the IO-free core cannot do), copy-on-write in place (at best 2×,
  defeated by the held `Arc`s), switching storage before readers move (every key would materialise the text).
- **Accepted by the maintainer 2026-12-09**; its open questions were decided by the lead under the maintainer's
  delegation:
  Q1 slice 1 goes first, independent of the rest, in v0.2.13; Q2, differently from the recommendation: blocks
  are recorded as the storage design, but only slice 1, #2172 and the `Session.initial` share are scheduled now,
  and slices 2-6 wait for RFC-0026's trigger (after slice 1 a 100 MB edit is about 2.7 ms; no PRD goal names
  large-file editing beyond the degraded profile; half the at-rest memory is `Session.initial`, removed by the
  share; slices 2-3 are 3-5 parity-risky PRs that pay off only at slice 4); Q3 16 KiB blocks, confirmed by slice
  4's 1 GB bench; Q4 DEP-ROPE re-pointed to `usage: own`; Q5 D-042's trait dropped, its byte-offset seal kept; Q6
  a long line stays one block; Q7 `bytes()` kept; Q8 RFC-0039's slice 1 (D-080) lands first and takes the
  `LineIndex` change, and slice 1 here rebases on it; Q9 #2172 moves to v0.2.13 as part of slice 1. RFC-0039's
  snapshot `lines` (D-080) stays until slice 3 runs, then is replaced by the snapshot's `Text` (keeping a carried
  list in slice 4 is the fallback); RFC-0039 marks it interim, and its callers use line lookups, not the raw
  slice.
- **Rollout:** slice 1 scans off the key path, #2172 and the `Session.initial` share (v0.2.13,
  after RFC-0039's slice 1); on RFC-0026's trigger: slice 2 `Text` over one buffer with property
  tests; slice 3 keystroke-path readers and whole-list line consumers onto `Text` with a
  zero-materialisation, zero-line-list-build test (3-5 PRs); slice 4 blocks; slice 5 search over blocks; slice 6 tree-sitter callback input and
  `InputEdit` from edits.
- **Amends:** D-042's `TextStorage` trait injected from the frontend (replaced by a concrete core type; the
  byte-offset seal stays; an amendment line is recorded on D-042), and DEP-ROPE (`usage: own`, re-pointed at
  acceptance).
- **Re-evaluate if:** RFC-0026's trigger fires (start slices 2-6); files of 1 GB become a goal (a Fenwick or
  B-tree block index); editing inside lines over
  ~10 MB becomes a goal (lines span blocks); buffers become UTF-8 only (crop is a candidate again); a key path
  is found materialising the whole text again.
- Refs: [RFC-0042](../docs/rfc/accepted/RFC-0042-buffer-storage.md), D-001, D-003, D-005, D-023, D-034, D-039,
  D-042, D-063, D-064, D-065, D-066, D-067, DEP-ROPE, D-079, D-080, RFC-0039, RFC-0038, INV-TXN,
  INV-UNDO, INV-ANCHOR, INV-QUERY-SNAPSHOT, INV-TEXT-TERMINATED, INV-POS-TYPED, INV-DOC-VIEW, #1672, #1290,
  #971, #2172.

## D-084 — Open files are watched by own native backends (FSEvents, inotify) behind a FileWatcher trait; the sweep stays the fallback; a reload lands by hunks, carries positions and waits only for what it cannot carry · decided (design)
- **Decision:** File buffers get an OS watch from an own backend behind a subscription-shaped `FileWatcher`
  trait (an owner subscribes to a file reference: `watch_file` now, `watch_tree` reserved; no local path or fd
  in the trait, so the remote agent and plugins fit). **macOS: FSEvents**, one stream of the open files' paths
  with `FileEvents | NoDefer`, latency 0.05 s, no `WatchRoot`, through an own std-only FFI to CoreServices: it
  saw every save pattern measured with no fd per file and no re-arm (revision 6; kqueue, revision 5's macOS
  backend, needed fds per file and directory, re-arming, and hit `EMFILE` at 1,000 files); one kqueue
  `EVFILT_FS` registration reports mount changes. **Linux: inotify** on parent directories (a file watch for a
  single-file bind mount). kqueue moves to a later BSD slice, after a FreeBSD build in CI. One pump thread,
  started and owned by the scheduler (`LaneKey::Watch`, RFC-0038 slice 6, needs slices 1 and 2), delivers one
  bounded batch after 100 ms without events (1 s at most); on macOS CoreServices adds one OS thread. An event
  only asks the stat+hash judge, which runs where the file is (the remote agent holds the baseline, judges and
  pushes verdicts). The sweep stays the lost-event fallback, decoupled from `journal::IDLE`: 60 s of idleness for
  files natively watched on a filesystem type known to be local (Linux: a list of local types; macOS:
  `MNT_LOCAL` and not FUSE), 4 s for everything else, so an unlisted shared-storage type errs toward 4 s (today
  the sweep wakes an idle editor every 4 s). The config layer files, `.ruse/` and the trust record (#1152) are
  `WatchOwner::Config` subscriptions with the same periods, armed on the nearest existing ancestor directory of
  each path (most are absent until created; `.ruse` is a directory) and matched by name, in every profile;
  `files.watcher` does not govern them (4 s under `poll`/`off`), as a workspace layer must not be able to stop
  the detection of its own changes. At most one event-triggered read per document per second; the hunk search runs on the loop only for a changed middle
  of at most 1 MiB, cut on bytes first (measured: a line split costs ~30 ms at 32 MiB, the bounded search
  23-46 ms, and 20 ms on a 2.1 MiB middle with 999 changes, over the 8 ms ingest budget; slice 1b's bench must
  keep the 1 MiB worst case within it); larger, the reload is today's single head/tail edit until RFC-0038's worker pool is on `main`;
  past 32 MiB the read, hash and hunk search then run on the pool as a D-080 `Stamped` result applied only while
  current (`Lag::Exact`). One
  budget and priority policy for every backend (focused > shown > modified hidden > recent clean > known
  changed; marginal cost first; stat on promotion, demote lazily); caps FSEvents 4,096 paths, inotify 256
  directories; `RLIMIT_NOFILE` is not raised; macOS polls non-`MNT_LOCAL` and FUSE mounts; Linux watches every
  non-pseudo filesystem, the remote-type list for status only; `files.exclude` does not apply to open files. A
  watch is armed only when something acts on or shows its event promptly: under the Emacs profile with auto-revert off
  buffers are armed notify-only (an event updates the disk state and `[disk changed]`, never reloads or
  announces; `FileChanged` still fires, carrying the mode; ranked below every acting subscription, within the
  same caps), with a 60 s sweep for any that cannot be watched, so an idle Emacs session never wakes every 4 s
  (real Emacs runs no timer there; its visit, save and first-edit checks stay the guard); the config
  subscriptions arm in every profile. FSEvents overflow flags sweep only the subscriptions whose target lies under the flagged
  path, a flag on the way from a watched ancestor to its target included (a build under a watched ancestor
  sweeps nothing else), at most once per 2 s. A symlinked config file's
  target stays unwatched (#2231). W11/W12/E211 show at once (the Vim profile); `[disk changed]` stays set while a file is gone. **An `'autoread'` reload lands at the check, in any mode, with no
  input-quiet gate, as one transaction of per-hunk edits** (bounded Myers, `persist/diff.rs`; the head/tail edit
  as fallback); it carries **every View's** (shown or hidden) marks, change list, jumplist, cursor, first visible line,
  Visual anchor, Emacs mark and Insert-session positions through each hunk (today only the focused View's
  marks are carried and every other View is only snapped: a pre-existing bug slice 1a fixes) (a position goes with the byte it sits on; a replaced cursor, anchor, mark or
  viewport keeps its line and column; a session whose start was replaced is re-seated at the cursor). Reloaded
  hunks in view are highlighted for 1.5 s with a message; the first change within 1 s by the user (origin
  `UserInput` or `Macro`) that meets a reloaded hunk, or crosses one by a count or line motion, is warned about
  after it runs (`file.reload_overlap`), never blocked (`u` undoes it, then the reload). A gate cannot remove the
  race (modelled: the next key planned against old text in 27-64% of active reloads at once when coding and
  74-96% in prose and browsing, 18-53% and 39-81% behind a 0.3-1 s quiet gate, which also turns 8-83% of clean reloads into W12); overlap decides the harm (measured on
  ruse's history: the head/tail edit replaces 30% of a changed file on average, the real hunks 2.7%). **It waits
  only while** a macro or `@:` replay runs or its undo block is still open (every document), the document has an
  open undo block (a reload inside one is forced to join it, `Document::apply`), a nested Ex line (`:normal`,
  `:g`) runs (its after-Ex check moves to the end of the top-level line), a block insert is armed in any View of
  the document, a `:s///c` confirm loop asks, or a key sequence is in flight in the focused window (a count,
  operator, register, Insert prefix or `CTRL-X` submode, Emacs prefix). A change found meanwhile (a local check
  or a remote verdict) waits in a per-document reload-wanted set and is judged afresh when the row clears; the
  judged `FileChanged` event fires once per change, at that decision, with the hunk ranges. The predicate reads
  no core mode, so it holds for both profiles (the Emacs profile sits in core Insert); an Emacs region or
  minibuffer does not defer, as in `auto-revert-handler`. Justified by code, not by parity: today's reload
  clamps positions instead of carrying them, so a block insert replicates into lines never selected, a replay
  runs its rest on unseen text and can cut its undo block (#1496), a reload inside an open undo block joins it
  and leaves the saved node inside a group, a confirm loop applies its answers to other matches, and Insert's
  stop points and `'[` go stale (RFC-0043 R6); this happens today, so that slice ships first as a bug fix. nvim
  0.12.7 reloads at the check in Insert too (`edit.c:430-437`) and restores the cursor and top line by number;
  the deferral, the carrying, the reload by hunks, the highlight and the warning diverge and are recorded in
  `docs/parity/neovim.md`'s deliberate divergences. `files.watcher`: `native` = events + sweep (default),
  `poll` = the 4 s sweep only (the rollback), `off` = explicit triggers only. No crate: DEP-WATCH becomes
  `usage: own`.
- **Rejected:** `notify` 9.0.0 now (+5-8 crates; CC0-1.0 and BSL-1.0 outside `deny.toml`; crate-owned threads
  against INV-SCHED-1; `WatchRoot`, failed at the 197th watch under the 256 soft limit); `objc2-core-services`
  bindings (+2 crates, ~65,000 generated lines for a dozen calls); kqueue as the macOS backend, also for the
  focused buffer only (the 100 ms debounce hides its latency gain); polling only; events without a sweep;
  reloading under every pending state; deferring every pending action to Normal mode (W12 and a refused save in
  the common "Insert, switch away, checkout, come back, type" case; never reloads under Emacs); reloading
  before the first modifying command (that edit lands on text no frame showed); an input-quiet gate (the numbers
  above; a held key starves it for 12-22 s at p95); swallowing or confirming the first key after a reload (~12%
  false positives, timing- rather than overlap-based, splits half-typed key chunks); a list of remote types
  deciding the 60 s period (an unlisted shared-storage type would get 60 s silently); raising `RLIMIT_NOFILE` at start (inherited by every child; moot without kqueue).
- **Accepted 2026-12-11** by the lead under the maintainer's delegation; RFC-0043's open questions (Linux
  unmeasured; where and how a reload lands; 3a FSEvents on the pump's run loop; 3b stream restarts; 3c the shared
  budget and priority; the Emacs profile without auto-revert notify-only; constants; Docker Desktop and WSL2
  mounts; BSD) were decided as recommended. Still open: the 3-way merge into a modified buffer (a later
  D-record). The race model and the overlap proxy are modelled or measured on ruse's own history, not in an
  editor.
- **Rollout:** v0.2.19: slice 1a (the reload bug fix, no watcher) first, then 1b (reload by hunks, carry,
  highlight, warning, sweep periods), 2 (the `watch` module and FSEvents; needs RFC-0038 slices 1-2 and #2220;
  RFC-0038's row 6 moves to v0.2.19, needs 1, 2) and 3 (inotify); BSD (kqueue) unscheduled.
- **Re-evaluate:** when a directory-watching consumer is scheduled (LSP `didChangeWatchedFiles`, a file
  tree, a search index, the remote agent's tree): its own RFC, `notify` measured again; when remote watching
  (#668) is designed; when ruse owns its tty reader (RFC-0030, unmerged; fold the Linux pump into the loop's
  poll); when Apple drops run-loop scheduling of FSEvents; when Windows or BSD is scheduled; when measured
  inter-command intervals contradict the race model.
- Refs: [RFC-0043](../docs/rfc/accepted/RFC-0043-open-file-watcher.md), D-034, D-039, D-064, D-079, D-081,
  D-080, D-082, RFC-0038, RFC-0039, RFC-0003, F-008, F-017, DEP-WATCH, CAP-WATCHER, XPLAT-005, PERSIST-001, INV-SCHED-1,
  INV-FAIL-BOUNDED, INV-CAP-DEGRADE, ID-003, #1012, #1496, #668, #2204, #2217, #2219, #2220, #2225.

## D-085 — Incremental didChange: diff the last-sent text, queue ranged changes to a cap, build any full text off the loop · decided (design)
- **Context:** #1020. Each revision of the focused buffer goes to its server as the whole text, built and
  serialized on the main loop (`sync_poll.rs:323`, `protocol.rs:133`). A one-character edit costs a
  2,159,629-byte frame and 2.0-4.6 ms on 2 MiB, and a 103 MB frame and 107-354 ms on 100 MB (measured under
  load, RFC-0044 § Premise); `sample` showed it on every key of `pty_lsp_writes` (#2070). The server's
  `textDocumentSync` is not read. D-080 Q6 gave #1020 its own design and ruled out the journal's change log.
- **Decision (RFC-0044 revision 7):**
  - **Source:**
    - Keep the last-sent server view per (document, client): the frame's `DocumentSnapshot` (an `Arc`; the
      render pass already takes it) and its `'endofline'` flag.
    - Send the single common-prefix/suffix span between that view and the current one, found by a 4 KiB-chunk
      compare (0.07-0.09 ms at 2 MiB, about 5 ms at 100 MB).
    - Slice 2 bounds the compare with a core dirty-span hint, about 1 µs. The hint is a bounded ring of
      per-revision `(lo, suf)` bounds, recorded in O(1) per edit; it records no edits and carries no
      positions. D-080's trigger does not fire (confirmed by the maintainer at acceptance).
  - **Writer (amends D-079's "LSP out 32 MiB with `didChange` coalescing"):**
    - Ranged changes queue in order, up to `min(full view, 1 MiB)` per document open generation. A queued
      `didClose` or `didOpen` ends merging into earlier items. The cap is fixed, not scaled with the 32 MiB
      lane (Q4, maintainer decision 2026-12-12): it bounds the replay work per document (about 4,000 single-key frames), and a
      full text of 1 MiB or less costs about the same to send. Revisit only if the counters show
      `queued_cap` in practice.
    - Past that cap, every queued `didChange` of the generation collapses into one deferred full item: an `Arc`
      snapshot that the writer thread serializes when it takes the frame. The writer also scans that snapshot
      for a lone `\r` before writing. Later changes replace its snapshot, eol flag and version, and each
      replacement updates `sent`. The enqueue, collapse or replace choice is made under the writer's queue
      lock, with the new snapshot and eol flag that each ranged change carries. An empty tally takes one
      ranged change of any size. `didOpen` is a deferred item too.
      `sent` always equals the item's snapshot, so the item counts 0 against the lane, bounded instead by
      one pinned snapshot per document. If `sent` is dropped while it is queued, its bytes count in the
      lane's refusal tally as pinned bytes (maintainer decision 2026-12-12); the recount refuses nothing
      itself, but later sends past the bound degrade as D-079 says. The pinned bytes leave the tally when a
      replacement makes the item back `sent` again, or when the item is popped. A queued `didClose` drops the queued
      `didChange` items of the generation it ends.
    - A Full change (heal, no `sent`, wide span, lone `\r`, kill-switch) under the same lock replaces a queued
      deferred `didChange` item, or removes the generation's ranged items and enqueues one deferred item with
      the next version. A deferred `didOpen` is never replaced or merged into. Versions stay monotonic. Its shared
      tri-state lone-`\r` flag (the same type `sent` holds) resets to unknown on each replacement.
    - The main loop never builds a full `didChange`. A stalled-server probe built 0 full texts against
      today's 120.
    - Before `initialize` answers, no `didChange` is sent; `end_pass` re-syncs in the pass the reply
      arrives, diffing from the `didOpen` text, without the spawn/trust path.
  - **Encoding:** UTF-16, the one encoding every server must accept, so positions work with every server and
    nothing that works today is put at risk. `positionEncoding` negotiation (exact columns on invalid bytes)
    is a follow-up with both encodings under test.
  - **The server's view:**
    - Diff the `'endofline'`-stripped views, and key the sync on (revision, eol).
    - Snap the span in both the old and the new view to `utf8_chunks` units and out of `\r\n` pairs.
    - Widen it to whole lines where either view has an ill-formed subpart.
    - Send full text while the document holds a lone `\r`, or when the inserted bytes are at least half of
      the new view (a deletion goes ranged).
  - **Lifetime:**
    - `sent` belongs to one (document, client instance) pair. Entries are dropped only when a client is
      removed or replaced; a new spawn bumps `client_gen`, and a stale generation means a `didOpen`.
    - The sync is a no-op while the client does not answer (degraded or ended), so nothing is built for it.
    - It updates when a frame is queued, held, or merged (a snapshot replacement); a refusal or `Closed`
      ends sends as today.
    - It is dropped when the revision moves while the document is unfocused, and the refocus sends full text.
      (Narrowed by the #783 amendment below.)
  - **None or absent `textDocumentSync` (Q1, maintainer decision 2026-12-12):** ruse keeps sending
    `didOpen`, full-text `didChange` and `didClose`. The two probed servers (rust-analyzer, clangd) declare
    Incremental; pyright, typescript-language-server, gopls and lua-language-server are expected to, to be
    confirmed at the slice 1 smoke run. The rule is defensive: an unknown server that omits or misdeclares the capability still gets the text, and text a server does not use
    costs the user nothing visible. This is
    ruse's choice; the LSP spec's default and nvim (which send nothing) are evidence, not authority.
  - **Kill-switch:** `RUSE_LSP_SYNC=full` (Q3, maintainer decision 2026-12-12). It is a way back for a user
    whose server mis-applies ranged changes, with no rebuild and no config change. `:checkhealth` names it
    while sync is incremental. It is not removed after a release; it stays until a per-server config key
    replaces it.
  - **Runtime mitigations (maintainer decision 2026-12-12):** a diverged copy puts server edits (completion,
    rename, format, code actions) at wrong positions in the user's buffer, and they pass `Exact`.
    - A debug-build self-check applies each ranged change and compares the result.
    - An in-session heal sends a full resync, built off the loop. It runs at the next sync after a save
      (`:w`, `:wa`, `'autowriteall'`, unfocused saves), where a save sets `heal_due` and the sync consumes it
      even with no new revision. Once 500 ranged changes have been sent, it also runs at the next sync or
      before the next request to that server for that document, whichever comes first (maintainer decision
      2026-12-12, no timer). A diverged copy harms the user only through a reply, and every request then
      goes out after the heal. It fires only if something was sent ranged since the last full text, and
      every full send resets the count.
    - The bound is the next save or 500 ranged changes, whichever comes first. 500 adds about 0.2 % of
      today's per-key bytes at 2 MiB and is a heuristic; no divergence rate was measured.
  - **Remote:** incremental sync is necessary but not sufficient for the 4 MiB client↔agent budget, since
    `didOpen`, collapses, heals and full-sync servers still send full frames. C-AGENT must hold the text
    agent-side or chunk frames.
  - **Evidence:** a smoke run against at least rust-analyzer in slice 1's acceptance; a proptest with an independent LSP position decoder; a scripted-server differential test,
    once Incremental and once Full; a stalled-server test counting full sends by reason; a client-lifetime
    test.
- **Decided questions:** Q1-Q4 are maintainer decisions of 2026-12-12: Q1 keep syncing None/absent servers;
  Q2 full text when the inserted bytes are at least half the new view (a deletion goes ranged); Q3 the
  environment variable; Q4 the fixed cap.
- **Accepted by the maintainer 2026-12-12.**
- **Amended 2026-12-12 (#783) — the unfocused drop rule; the rest is unchanged.** Prior acceptance: RFC-0044
  R5 (§ Memory, "#783's unfocused sync, when it lands, replaces this with a ranged send") and the slice table
  row of #1020 ("touches #783 … its unfocused sync replaces the drop").
  - **Rule:** a document open to a server and not focused whose `(revision, 'endofline')` moved is synced by
    the focused document's rules (ranged against `sent`, or full text): at each pass start, and right after a
    multi-file `WorkspaceEdit` is applied (rename, code action, server `applyEdit`, the focused document
    included, before the `applyEdit` reply or the action's command). `sent` is dropped only when that sync
    cannot go (the client not ready, cannot answer, or another instance); such a document costs one lookup
    per pass and nothing more.
  - **Budget:** one such sync builds at most `RANGED_CAP` (1 MiB) of ranged frames in total, and none once the
    client's write queue holds `WRITE_QUEUE_BYTES / 2`; past either, the remaining documents go as deferred
    full text (reason `burst`), built off the loop and counted 0 against the lane while it backs `sent`. A
    `:bufdo` over a thousand buffers so cannot fill the 32 MiB lane and degrade the client.
  - **Heal:** a save alone does not heal an unfocused document; its next sync does. The unfocused sync never
    queues a full text without a revision change (#2318).
  - **Close:** a wiped buffer (`BufferWiped`) is sent `didClose` (D-081); a file opened again is one
    `didOpen` after it. `:e!` (`Replaced { Reload }`) reaches the server as a ranged or full `didChange` of
    the new text, not as close and reopen: the document keeps its id and its server's generation, and the
    new revision is synced as any other change.
- **Rollout:** slice 1 #1020 (v0.2.14, shipped); slice 2 the 1D hint #2307 (v0.3.0); slice 3 `positionEncoding`
  #2308 (v0.3.0). Filed alongside: #2309 (requests sent before `initialize` answers).
- **Amends:** D-079's "LSP out 32 MiB with `didChange` coalescing": ranged changes queue to a per-document
  cap, past which one deferred full item replaces them; orphaned pinned bytes count in the refusal tally.
- **Re-evaluate if:** D-083's blocks land (compare blocks by pointer) or its slice 6 gives an edit source;
  D-080 adopts rebase-through-edits; a server misbehaves under ranged sync; #1021's debounce, #963's restart
  or a remote LSP changes where or for which client changes are built; a real server misbehaves because ruse
  syncs a document it declared None or absent for (errors shown to the user, wasted CPU on huge files).
- Refs: [RFC-0044](../docs/rfc/accepted/RFC-0044-incremental-didchange.md), D-079, D-080, D-083, D-039,
  D-058, RFC-0038, RFC-0039, RFC-0042, F-014, INV-FAIL-BOUNDED, INV-QUERY-SNAPSHOT, INV-TRUST-1, #1020, #783,
  #1015, #1021, #911, #963, #2070, #2307, #2308, #2309.

## D-086 — One language server per kind; each opened file's project root is added to it as a workspace folder · decided (design)
- **Context:** #2006, #2313. Every server is keyed by its kind and started with the working directory as
  `rootUri` (`lsp_coordinator.rs:350`, `sync_poll.rs:789`, `protocol.rs:104-116`), with no workspace folders.
  Measured against rust-analyzer stable (RFC-0045 § Evidence), a crate two levels below the working directory
  with no `Cargo.toml` above it gets no diagnostics, hover or definition. The subdirectory and one-level
  layouts work, and a registry file works on the wire but is refused by ruse's own trust filter (#1933). The
  same server serves the deep crate fully once `didChangeWorkspaceFolders` adds its root.
- **Decision (RFC-0045 revision 4):**
  - **One server per kind, as today.** Revision 2's server per (kind, root) (`ServerId`, slots, cap, notice) is
    dropped: no measured case needs a second process, which costs about 0.5 GiB for rust-analyzer (measured).
  - **Folders:** `initialize` sends `rootUri` from the canonical working directory (closing #2313 there),
    `workspaceFolders` with that folder (plus the spawning file's root for a kind with adds, per the
    amendment below), and declares
    `workspace.workspaceFolders`. The folder list lives on `LspClient`; the coordinator only appends to it, and
    the client answers `workspace/workspaceFolders` with it (LSP 3.17: `null` means a single file, `[]` a
    workspace without folders). The process runs in `LspCoordinator.cwd`.
  - **Adds, rust-analyzer only in slice 1** (the one kind measured; another kind's adds wait for a probe of its
    failing case, so nothing that works today changes): when a file is handed to the server, a per-kind marker
    walk finds its project root,
    bounded by the innermost trusted root holding the file. The walk's Cargo step follows Cargo's rule: the
    first ancestor `[workspace]` whose `exclude` (a path prefix) does not cover the crate, a literal member
    overriding `exclude`, `members` unchecked, parsed with DEP-TOML and no `cargo` subprocess. If no announced
    folder equals the root and the server declared `workspaceFolders.supported` and `changeNotifications`, the
    root is added with `didChangeWorkspaceFolders` before the file's `didOpen` (held as its own `Held::Folder`
    before `initialize` answers). Dynamic registration of folder changes is not honoured. Folders compare by
    canonical path, are deduplicated, and are not removed during the session.
  - **Moved documents:** each sync compares a document's (kind, URI) with the current one; a changed URI
    (`:saveas`) sends `didClose` and then `didOpen`, walking the new path first. `:cd` changes nothing.
  - **Library files** (Cargo registry and git caches, rustup toolchains and the sysroot, GOMODCACHE, GOROOT)
    are not walked, add no folder and never start a server. They go to the kind's running server, subject to
    Q1; the locations come from ruse's environment and match as canonical prefixes.
  - **Kill-switch:** `RUSE_LSP_ROOT=cwd` returns to today's behaviour except three fixes that stay: the
    canonical `rootUri` (#2313), the close and reopen of a document whose URI changed, and the server process in
    `LspCoordinator.cwd`. With no folder capability declared, `workspace/workspaceFolders` is answered `null` as today.
  - **Divergence from nvim, recorded:** lspconfig's per-root `root_dir` starts a client per root, and nvim adds
    folders only on an explicit `add_workspace_folder`. ruse adds them automatically to one server.
  - **#963:** its restart state stays per kind; this decision does not block it.
- **Decided by the maintainer (2026-12-13):** Q1 yes: a library file passes the #1933 trust filter, to the
  kind's running server only. Q2 yes: a file under another trusted root gets its root added as a folder.
  RFC-0045 accepted.
- **Amendment (#2363, 2026-12-14): adds for other kinds, and an adding rule per kind.**
  - *What R1 said:* adds for rust-analyzer only, another kind's adds waiting for a probe of its failing
    case; the adding rule for every kind with adds is "no announced folder equals the root", so a root inside
    the working directory's folder is added (rust-analyzer's case A); folders are never removed during the
    session.
  - *What changes:* pyright, lua-language-server and gopls get adds. For them the rule is "no folder
    announced or held holds the root": only a root outside every folder is added, at `initialize` (the
    spawning file's root) and by `didChangeWorkspaceFolders`. rust-analyzer keeps R1's rule unchanged.
    typescript-language-server and clangd stay without adds. In code: `roots::adds_folders` names the
    kinds, `roots::adds_nested` (rust-analyzer only) the kinds that keep R1's rule.
  - *An ancestor absorbs (review of #2363):* so the list never nests whatever the order files are opened
    in, an add for these three kinds that is an ancestor of folders already announced removes them in the
    same `didChangeWorkspaceFolders` (`added` and `removed` in one event). Before `initialize` it takes the
    place of the first descendant add still held, so it still precedes that add's `didOpen` (R1's order),
    and drops the others. The working directory's folder, the first, is never removed. This narrows
    R1's "never removed" for these kinds only; rust-analyzer's list still only grows.
  - *Evidence* (RFC-0045 § Evidence, "Other kinds"; one server, `rootUri` and the one folder = the
    working directory, a project under a second trusted root beside it): without the add, pyright 1.1.414
    leaves the project's imports unresolved, lua-language-server 3.19.4 its `require`, and gopls v0.25.0
    reports the module as not in the workspace and cannot import its own package; with the add, each
    serves diagnostics, hover and definition as with `rootUri` at the project. A nested add inside the
    working directory's folder broke pyright (`scripts/` with `requirements.txt`: the repository's imports
    and `extraPaths` lost) and lua-language-server (`sub/` with `.stylua.toml`: the `require` and
    `.luarc.json` globals lost), since both serve a file in the innermost folder holding it; for gopls it
    changed nothing (a nested module is served without it). typescript-language-server 6.1.0 (TypeScript
    5.9.3) declares no folder support and serves the outside project by finding `tsconfig.json` itself.
    The absorbing event, probed with `proj/scripts` added and its file open, then `proj` added with
    `proj/scripts` removed: pyright and lua-language-server move the open file to `proj` (hover and
    definition resolve through `proj`'s configuration). Known limit: pyright clears the moved file's
    diagnostics and publishes them again only at the file's next `didChange`; lua-language-server
    publishes them again at once.
- **Rollout:** slice 1 folders, the walk, rust-analyzer adds, the moved-document check and the kill-switch,
  #2006 (v0.2.14, shipped; #2006 stays open for the other kinds); slice 2 library routing, #2329
  (v0.2.14, shipped: locations read at startup, canonical prefix match, the running server only, a crash
  restart included). Two sets: the routing set drops whole each location holding the working directory or
  a trusted root (so `GOROOT=/` routes nothing; this only narrows R3); the protected set keeps every
  location minus only the working directory's and the trusted roots' subtrees inside one (a working
  directory or trusted root equal to a location opens that whole cache: Root, so servers start, folders
  are added and edits apply). Two behaviour
  changes from slice 1 that R3 authorises: (b) a file in the protected set is never given to a server
  unless it is routed, even under a trusted root that holds it (a trusted `~`): it starts no server and its
  crate is not added as a folder, since building a dependency crate as a workspace could run its build
  scripts and proc-macros; (c) a server edit (rename, code action, `applyEdit`) never touches a file in the
  protected set and counts it as outside the trusted workspace. Both stay on under `RUSE_LSP_ROOT=cwd`.
- **Re-evaluate if:** #1010 lands per-root trust and revoke (a per-root server may be needed); a server
  mishandles folder adds, or folder lists grow large (add removal or a per-server key); the config-driven
  server registry lands; C-AGENT brings remote LSP.
- Refs: [RFC-0045](../docs/rfc/accepted/RFC-0045-language-server-workspace-folders.md), D-058, D-039, D-085,
  D-034, RFC-0044, F-014, INV-TRUST-1, INV-FAIL-BOUNDED, INV-REMOTE-FIRST, XPLAT-002, TRUST-002, DEP-TOML,
  #2006, #2313, #963, #1010, #1933, #2005.

## D-087 — Language servers are supervised per kind: restart with backoff, fail after five crashes, `:lsp restart` · decided
- **Context:** #963. A crashed language server stays dead for the session: `lsp_tried` blocks a respawn and the
  ended client is retired but never dropped or reaped. RFC-0010 §6 promises a supervisor (restart policy, backoff,
  crash count, disable threshold); D-040 deferred it to the LSP slice, and its 2026-12-09 amendment re-scoped only
  `ErrorCode`. The stability design's §9 schedule is an example with the fourth step missing. RFC-0045 fixed a
  restart order and D-086 the per-kind key. nvim v0.12.7 restarts nothing on a crash, but its `vim.lsp.enable`
  FileType autocmd (`lsp.lua:520-568`, `:646`) starts a new server on the next file load of the filetype, for that
  buffer only, with no limit; `:lsp restart` restarts a running client. Eglot (emacs-31.1) reconnects after any
  unrequested shutdown if the server lasted more than 3 s (`eglot-autoreconnect`).
- **Proposal (RFC-0046 revision 3; policy and Q1-Q5 set by the lead 2026-12-13):**
  - **Scope:** the LSP supervisor only; the Health Registry, `SystemHealth`, the diagnostic bundle and trace
    propagation stay deferred (D-040); INV-STATUS stays not enforced.
  - **Crash:** #773's rule (non-zero code or a signal other than SIGTERM), including before `initialize` is
    answered; an error reply to `initialize` (the server is retired: that part of #2326 moves to v0.2.14); stdout
    at EOF with no exit within the 2 s exit grace (the group is ended). A clean exit or SIGTERM is `Stopped`:
    never restarted automatically, started again by the next user file load of its kind (nvim's FileType rule),
    not by focus. A spawn failure is never retried (`Failed { lsp.spawn_failed }`); N9's guard is "shown for this
    key", not "spawn tried".
  - **Schedule, per kind:** restart on the next pass, then after 1 s, 5 s, 15 s; the fifth crash is
    `Failed { lsp.server_disabled }` for the session, not restarted by a load. Fixed constants, no config key.
    Deadlines feed `wake_ms` (0 when due); the clock is injected.
  - **Decay:** the count drops by one per full 3 minutes Ready (`initialize` answered), applied when a crash is
    seen. Bound: at most 4 + Ready time / 3 min crashes before failing; a crash every 4 minutes still restarts for
    the session, each reported as a new run. No hard session cap.
  - **User and log:** `lsp.server_crashed` (and the `initialize` error) shown for the first crash of a run only;
    restarts logged as `lsp.restarted {attempt}`; a new Warning `lsp.server_disabled`, "language server <key>
    disabled after <n> crashes; :lsp restart <key> to retry", carried as `error_code` by the failing crash's
    event; these logs move from `check_exit` to the coordinator. A request with no answering client reports
    `lsp.request_failed` with a reason by state: "language server exited" (backoff), "language server stopped;
    :lsp restart <key>", "language server disabled; :lsp restart <key>".
  - **Restart mechanics:** the pass records the end (`begin_pass` after `check_exit`, or the ingest for an `initialize` error) only once its cause is known (exit seen, the EOF grace run
    out, or an `initialize` error; EOF alone only retires, as #2213), with an injected clock in `check_exit` and
    `exit_poll`; `end_pass` fails the requests, cancels the tasks, closes
    the lanes and only then drops and reaps the client, so no `pending`, `solicits` or task entry of the kind
    survives (debug-asserted; no generation keys) and the old lanes close before the new ones register under the
    same `LaneKey`. Diagnostics, in-flight diagnostics jobs and the pass's stashed publishes of the kind are
    cleared (as nvim, `client.lua:1398`). The new server gets `initialize` with the copied folder list (amending
    RFC-0045 § #963), then `didOpen` with the current text of every document that was open to it, unfocused ones
    included. `revoke_trust` also clears `solicits`.
  - **`:lsp restart [key]`:** the named kind or the focused buffer's; zeroes the count and restarts a running,
    recovering, stopped or failed kind (unlike nvim, which cannot restart an exited client); in-flight requests
    fail quietly ("language server restarted"). Errors in nvim v0.12.7's texts with codes `lsp.no_client` (nvim
    0.13's E5805 and E5806) and `lsp.bad_subcommand` (E5800); E471 with no argument. `:lsp stop`/`enable`/
    `disable` answer "Invalid subcommand" until their follow-up (a temporary divergence).
  - **State:** per kind `Starting | Ready | Recovering { attempt } | Stopped | Failed { code }`, named after the
    stability design §11.1 (no `Degraded`; the crash edge goes Ready to Recovering), one `:checkhealth` row per
    kind (with the session's crash total). `:untrust` clears it and cancels every deadline; re-trust starts fresh.
  - **Divergence from nvim, recorded:** an automatic restart of every buffer's server after a crash, bounded by
    backoff and a threshold, for the user: in nvim a crashed server returns only for a file the user loads again,
    other buffers of its kind stay without one until reloaded, and a crash loop is unbounded.
- **Decided by the maintainer (2026-12-13):** RFC-0046 accepted as proposed, except Q4: the Emacs profile gets
  `M-x eglot-reconnect` for R8 in slice 3, the first of the `eglot-*` family (#2339 adds the rest).
- **Rollout:** slice 1 retire, drop and reap in `end_pass`, the no-survivor invariant, cleared diagnostics, the
  state gate and N9 guard, crash logs in the coordinator; slice 2 the schedule, decay, the restart and reopen,
  the load rule, codes and `:checkhealth`; slice 3 `:lsp restart` (all #963, v0.2.14). Follow-ups in the next
  milestone: wake on a child's exit (SIGCHLD, `EVFILT_PROC`, pidfd); `:lsp stop`/`enable`/`disable`; the rest of
  the Emacs profile's `eglot-*` commands (#2339).
- **Amends:** D-040's deferral of the supervisor, for language servers only (an amendment line on
  D-040); RFC-0045's restart order (folders in `initialize`); D-082's 2026-12-12 amendment and RFC-0041's slice-2
  row (the `initialize`-error retirement moves from #2326 to #963). Code table: three `lsp.*` codes under D-082.
- **Re-evaluate if:** a user needs another schedule; a hang detector is needed; C-AGENT runs servers remotely; a
  second supervised component appears (lift the state into the Health Registry). The nvim pin moves to 0.13 in
  v0.2.14 (#2332): if it lands before slice 3, slice 3 uses nvim's E5800/E5805/E5806 in place of
  `lsp.bad_subcommand`/`lsp.no_client` (D-082's rule: the Vim number where nvim gives one). Slice 3 landed
  first, on the v0.12.7 pin, with the ruse codes; the switch to E5800/E5805/E5806 is #2344, done in v0.2.15
  (`lsp.no_client` and `lsp.bad_subcommand` removed under D-082's correction rule; nvim 0.13's texts).
- **Amended 2026-12-14 (#2395) — `:lsp stop`, `enable` and `disable`, the follow-up above.** Each takes any
  number of names (as nvim 0.13's `fargs`, `restart` too), gives nvim 0.13's E5801-E5806, one row per failing
  name (RFC-0041 `ErrorReport`), and nothing on success. `stop` retires the server as `restart` does and leaves
  the kind `Stopped` (R6c's load rule starts it again). `disable` adds a sixth state, `Disabled`: not spawned by
  a sync, a load or `restart` (E5806), kept across `:untrust`; `enable` restarts a kind with no live server,
  as nvim starts an enabled config for its buffers. Recorded deviations: `restart` refuses a disabled kind but
  still takes a recovering, stopped or failed one; `stop` takes a kind waiting out a backoff and cancels the
  restart; `enable` with no name reads the file extension for nvim's `'filetype'`.
- **Amended 2026-12-18 (#2460) — `restart` untrusted.** Untrusted, no server runs, nvim's case of no client:
  `restart` gives the untrusted notice (R8) and then nvim 0.13's E5805 or E5806 for each name, as the rows of
  one message, where it gave the notice alone. `stop` and `disable` start nothing and give their errors alone.
- **Amended 2026-12-19 (#2528, D-092) — the blocking cost.** No stop inside the session blocks the loop: a
  retired, stopped, restarted, disabled or untrusted server moves into a stop record the loop steps, and the
  reaper ends its process. The kind is held from starting until its old stop is done, so there is still never
  more than one live process per kind and *K*'s old lanes still close before its new ones register. A second
  `stop`, `disable` or `restart` of a stopping kind skips the rest of its shutdown grace. Only the quit still
  waits, after the terminal is restored (#2421).
- Refs: [RFC-0046](../docs/rfc/accepted/RFC-0046-language-server-supervision.md), RFC-0010, RFC-0041, RFC-0044,
  RFC-0045, D-040, D-082, D-086, D-077, D-058, F-014, INV-FAIL-BOUNDED, INV-TRUST-1, INV-STATUS, INV-ERR-CLASS,
  #963, #773, #2326, #2010, #2213, #2248, #2249.

## D-088 — The nvim oracle tracks the latest nvim release; behaviour changes are judged per change (#2332) · decided
- **Context:** #2208, #2332, #2333. The oracle was pinned to nvim v0.12.7 while the machines that run it moved
  to v0.13.0 (Homebrew), so the pinned release now runs side by side (`install_pin.py neovim --install`,
  #2208). A probe repin to v0.13.0 changed 168 of 5774 corpus expectations, nearly all by deliberate 0.13
  changes listed in its `news.txt`: undo restores the cursor to where it was before the change, Visual-repeat is
  semantic, Insert-repeat replays the whole Insert session, `"#` is no longer a yank target, `'wildmode'`
  gains `noinsert`, `'<` `'>` survive operators that make a Visual area, `gQ` stops being Ex mode, `zz`
  counts wrapped rows, and 'ignorecase' folds K (U+212A) and ſ into ASCII ranges. One more change was the
  harness's, not nvim's: under `-l` 0.13 sets `silent_mode` (`ex_docmd.c:2213`), so a backwards range failed
  with E493 instead of prompting; the oracle now runs its probe from `-c` and writes its answer to a file,
  and reproduces the v0.12.7 corpus byte-identically that way. At v0.13.0, 148 of 5808 expectations change
  (the probe's 168 less the 20 backwards-range fixtures); `parity_compare` goes from 5772/5808 verified (36
  divergent) to 5644/5808 (164 divergent): 131 new known divergences, and 3 listed entries now verify.
- **Decision:**
  - **The pin follows the latest nvim release.** Each new release is a repin: one reviewed change that moves
    `spec/parity/upstreams.yaml` (peeled tag commit, version label, every release URL and published sha256),
    regenerates the census, corpus, pattern oracle, Ex table and the case and char-class tables from the
    pinned release binary (#2333), and accounts for every changed expectation. The Vim, Emacs and Helix pins
    are not moved by it.
  - **nvim is evidence, not authority.** On each repin every changed behaviour group is judged: what nvim
    now does, what Vim did, and which ruse adopts and why (user benefit, consistency within ruse, cost and
    risk). An adopted group's changed fixtures become known divergences citing the judging issue until ruse
    is fixed; a group ruse declines is recorded as a deviation, not a divergence to fix.
  - **Maintainer decision of 2026-12-13 for v0.13.0: adopt every 0.13 change** (judgments on #2332), with
    one consequence the repin's review found and recorded as a deviation (below):

    | Group | Fixtures | Judgment |
    | --- | --- | --- |
    | Undo restores the cursor to where it was before the change (0.12 and ruse: the start of the change) | 53 | adopt (improvement); 52 new known divergences plus the already-listed `i1631_A_cr_bs_redo`, whose line was amended |
    | Visual-repeat is semantic, not fixed-size | 48 | adopt (improvement) |
    | Insert-repeat replays the whole Insert session, cursor moves included | 6 | adopt (improvement) |
    | `"#` cannot be yanked or deleted into (E353 / E488) | 8 | adopt (improvement) |
    | `'wildmode'` gains `noinsert`; `list:full` completion changed | 7 | adopt (improvement) |
    | `'<` `'>` unchanged by operators that make a Visual area (`cgn`, forced blockwise) | 3 | adopt (improvement); all 3 (`vb_forced_d_undo`, `vb_forced_d_redo`, `i1613_ygn_wide`) now verify, as ruse already behaves (closes #1632); the group's fourth fixture, `filter_gn`, is a deviation, below |
    | More specific `'vts'` errors (E487 / E475) | 2 | adopt (improvement) |
    | `gQ` no longer Ex mode; Ex mode is `1q:` / `:exmode` | 2 | adopt: Ex mode moves to `:exmode` and `1q:`, `gQ` a no-op until multicursor lands (reserves the key) |
    | `zz` top line (`scroll_cursor_halfway`) | 2 | adopt: on a 23-row window `20Gzz` leaves 11 rows above and 11 below, exactly centred, where 0.12 left 14 and 8 |
    | `']` after a filter that empties its range | 3 | adopt: 0.12 left `']` before `'[`, past the buffer, or unset; 0.13 sets valid marks (a bug fix) |
    | 'ignorecase' folds K and ſ into ASCII ranges | 5 pattern rows | adopt: 0.12.7 already matched `/k` against K but not `[a-z]`; 0.13 makes ranges agree with single characters |
    | Census: `[count]q:`, `<C-RightMouse>`, `<S-RightMouse>`, `al`/`il` | 5 items | classified `deferred`, `unsupported`, `unsupported` and `deferred` (`al`/`il` are not implemented yet; targeted when they land) |

  - **Recorded deviations (v0.13.0):**
    - **`!gn` filters the gn match, not the previous Visual area** (`filter_gn`, listed as an intentional
      deviation in `tests/parity/vim/known-divergences.txt`; `docs/parity/neovim.md`). In 0.13 `gn` no longer
      sets `'<` `'>`, but `!gn` still builds `:'<,'>!`, so the filter runs over whatever Visual area came
      before. Probe: lines `foo bar baz foo`, keys `ggVj<Esc>/baz<CR>gg!gntr a-z A-Z<CR>`: 0.12.7 gives
      `foo bar BAZ foo`, 0.13.0 gives `FOO BAR baz foo` (and E20 when there was no Visual area). ruse keeps
      0.12.7's behaviour: filtering text the user never selected is a data-loss risk.

- **Reason:** a pin that lags the nvim users run makes the oracle unrunnable on their machines and keeps ruse
  measuring against behaviour nvim has dropped; a pin that moves without judgment would let nvim decide
  ruse's semantics. Judging per group keeps both the evidence current and the decision ruse's.
- **Re-evaluate if:** a release changes so much that one repin cannot account for it in one reviewed change
  (stage it); nvim's direction diverges from Vim's editing language enough that most groups are declined
  (pin to the last adopted release instead); the side-by-side install stops being available for a platform.
- Refs: D-043, D-074, D-056, #2208, #2332, #2333,
  [testing-and-benchmarks.md](../docs/operations/testing-and-benchmarks.md) (repin procedure),
  [parity/upstreams.yaml](parity/upstreams.yaml).

## D-089 — Code hygiene in two report-only layers: clean as you code per PR, and an end-of-milestone audit that measures, triages and files · decided
- **Context:** #2400, [RFC-0047](../docs/rfc/accepted/RFC-0047-milestone-hygiene-pass.md). Review reports
  observe duplication, test organisation and size, and file the fixes forward; nothing measures duplicate logic
  or which test levels a behaviour has. A read-only pilot over v0.2.14 found 9 real duplicate candidates with
  `dupfind` (`--block 80`; 14 of 28 pairs false positives), a split candidate with three signals
  (`lsp_coordinator.rs`: hotspot, size, bools) and test-level gaps (PTY tests ignored in the release profile,
  no oracle fixture for #2176, 13 of 27 library-code PRs tested at unit level only). Triage: #2404-#2410,
  #2412, #2413 filed, #2411 as preparatory refactoring for v0.2.15, G1 into #2391, D7 accepted (three lines
  of incidental setup, not duplicated knowledge). Five of the nine candidates (D4, D6-D9) held no line the
  milestone changed; they surfaced only because their files were touched.
  A first draft's scheduled cleanup phase (20% of a milestone) was dropped as an anti-pattern.
- **Decision (accepted by the maintainer 2026-12-13):**
  - **Layer A, per PR (clean as you code).** New and changed code is held to the smell checklist (Fowler,
    *Refactoring* 2nd ed. 2018; RFC-0047's Smell catalog), as a report-only review axis (`MAINT`, P2, `llm`) that a reviewer reads; never a required
    checkbox or a failing check. Litter-pickup only
    inside functions the PR already changes, in a separate `refactor` commit (two hats). Preparatory
    refactoring of an area goes first in the milestone that will work there (Fowler, "Workflows of
    Refactoring" 2014).
  - **Layer B, end of milestone (an audit, not a cleanup phase).** After the last feature PR, before the
    review report, in order: tests (a U/H/P/O/Q/R test-level table per closed issue) → duplicate logic
    (`dupfind`) → single responsibility (clippy measurement lints, size, hotspots and change coupling) →
    signatures → patterns (a pattern only to answer a smell, to, towards or away from it; Kerievsky 2004).
    Scope: new and changed code strictly; old code only as a hotspot (Tornhill), never because its file was
    touched. Mysterious Name is out (#2401).
  - **Size cap, no budget.** The audit fixes only small (about 300 lines, one concern), behaviour-preserving,
    already-tested items, at most one PR per step; a pattern introduction or a split is always a filed issue.
  - **Outputs.** A Hygiene section in the review report: scope and commands; found = fixed + filed + accepted
    + false positive per step; the test-level table; hotspots; pattern candidates. Recurring ruse idioms with
    three or more uses go, after review, to a living catalog (`docs/contributing/patterns.md`, a later slice).
  - **Tools.** revue's `dupfind` is vendored as `tools/dupfind/`, a standalone crate outside the workspace, with
    one tooling dependency entry (`DEP-DUPFIND`: syn, proc-macro2, quote, walkdir; tier 0). cargo-mutants and
    cargo-llvm-cov run as external tools (#921, #924).
  - **Cost of layer A.** No new review step, CI job or agent run: a checklist inside the review every PR
    already gets, on new and changed code, with cheap signals only (clippy lints and hotspots are layer B's).
  - **Hotspot window.** The top 5 files by commits × non-test lines over the last three milestones.
  - **Report-only.** Nothing fails; no `gov ratchet` bucket (a bucket fails `gov check` when it rises, so it is
    a gate); any gate needs its own decision that answers D-076. Counts are reported, never targets.
- **Reason:** refactoring pays inside the work that needs it; a scheduled cleanup phase, refactoring without
  tests, premature abstraction, pattern-itis and metric targets are known anti-patterns (sources in RFC-0047).
  The audit gives the review report measured evidence and turns findings into filed, scheduled work.
- **Re-evaluate if:** layer A measurably slows PRs (review rounds or minutes per review, as recorded in the
  review report: cut it to the reviewer's judgment alone, or keep only the audit); two audits in a row find nothing new to file (audit less often); the audit keeps finding
  what layer A should have caught (add a per-PR dupfind report, its own decision); another tool, measured on
  the same scope, finds clearly more real duplicates.
- Refs: D-034, D-076, #921, #924, #2400, #2401, #2411, [development-model.md](../docs/operations/development-model.md),
  [review-axes.md](../docs/operations/review-axes.md).

## D-090 — LSP resource operations: the whole edit is checked first, then applied in order; destructive changes ask · decided
- **Context:** #2365, [RFC-0048](../docs/rfc/accepted/RFC-0048-lsp-resource-operations.md). A `WorkspaceEdit`
  with a create, rename or delete entry is declined whole (#1014) and `resourceOperations` is not advertised.
  Measured against rust-analyzer 1.99.0: without it, renaming a module and the "Create module" fix fail with
  JSON-RPC -32803. nvim v0.13.0 applies the three in order with no root check, no prompt and no rollback; it
  empties an existing file on a create with no option, writes unsaved text on a rename (`:saveas!`) and
  force-wipes a modified buffer on a delete. Eglot (emacs-31.1) asks once for any edit with a file operation by
  default, aborts on the first error and checks no root.
- **Decision (accepted by the maintainer 2026-12-13, Q1-Q6 as recommended):**
  - Applied only for an edit that answers a command the user ran (a rename reply, a picked code action, a
    solicited `applyEdit`); an unsolicited one stays declined.
  - **Preflight, whole edit:** every change is checked in order against a virtual view of the file system
    (the disk plus what earlier changes create, move or remove): a local URI; a canonical location (the
    nearest existing ancestor's canonical path plus plain names) strictly inside the working directory or a
    trusted root and never a root or its ancestor; outside the protected library set (RFC-0045 R3), with
    `Protected::holds` taking the same walked-up location (it fails open on a missing parent today, latent
    because every current caller also requires `file_in_roots`; fixed first); no symbolic-link endpoint; the
    option semantics of RFC-0048 R3 (an existing target with no option declines; `ignoreIfExists` is a
    no-op); no modified buffer deleted or overwritten, and no create or rename target held by a modified or
    unwritten buffer, with buffers dirtied by earlier text changes of the same edit tracked in the overlay.
    Any failure declines the whole edit, text included, with `lsp.edit_refused` and `applied: false`.
  - **Execution:** in order; each change's path and buffer checks run again on the live disk immediately
    before its syscall (the prompt and the server separate preflight from execution), and on Unix the
    syscalls never follow a symbolic link at any component (an `openat(O_NOFOLLOW)` walk from the canonical
    root, then `mkdirat`/`renameat`/`unlinkat` on the held parent); off Unix the residual race is stated.
    Stops at the first I/O failure with earlier changes kept and reported by index (`failedChange`, new code
    `lsp.file_op_failed`); no rollback, no copy fallback for `EXDEV`.
  - **Open buffers:** a renamed file's buffers are re-pointed (same document, views, undo, modified flag; the
    journal and the disk-seen record follow) and never written; a deleted or overwritten file's clean buffer
    is wiped. `u` undoes text changes only; file operations are not transactions.
  - **Confirmation:** none for a create or a rename; one `y/n` per edit for a delete or an overwrite.
  - **Capabilities:** each kind is advertised by the slice that applies it (create, then rename, then
    delete); `failureHandling` stays absent (unifying text-only edits under the preflight is a v0.2.16
    follow-up). *Amended by D-093 (2026-12-19): `failureHandling` is `"textOnlyTransactional"`.*
  - **Bounds:** a directory delete is refused past 10 000 entries (unmeasured default); `EXDEV` fails with a
    report; no undo command for file operations; `workspace.fileOperations` and `didChangeWatchedFiles` are
    out of scope.
  - **Remote:** not applicable until remote LSP (F-017); then the agent runs the changes and the planner.
- **Reason:** unblocks the measured rust-analyzer features without giving up the root check (#1937), the
  protected set (#2329) or unsaved text; a whole-edit decline never leaves the server's intended state half
  applied for a failure that can be known in advance.
- **Re-evaluate if:** a server needs a symbolic-link endpoint; `EXDEV` failures are reported; persistent undo
  (#639) lands (its files must follow a rename); remote LSP lands; users ask to undo file operations.
- Refs: D-058, D-080, D-082, D-086, #1014, #1927, #1936, #1937, #2256, #2329, #2365.

## D-091 — Reference invariants are enforced at one choke point each, proven the only path by a per-site gate (clippy by default); a correctness gate is not a count gate · decided
- **Context:** #2463, [RFC-0049](../docs/rfc/accepted/RFC-0049-invariant-choke-points.md) (revision 6, after
  four independent review rounds and a double-check review). A study of all 312 fix commits since 2026-11-01
  (`docs/reviews/2026-12-15-fix-root-causes.md`, added by #2462) traces 108 (35%) to invariants written in
  docs and enforced nowhere in code. Examples: #1045, #1823 → #1864, #1927, and the open #2288 (a lost wake)
  and #2446 (a missed repaint). Checked against `78a8a2d5`:
  - the registry marks 11 of its 30 invariants `NOT YET` or `PARTLY` (12 with `DEFERRED`), and 6 more do not
    hold as written;
  - gates exist in four mechanisms, but no rule says when an invariant gets one.
- **Decision (accepted by the maintainer 2026-12-15, Q1-Q5 decided as recommended):**
  - **Ladder.** Prefer a type (T), then one entry plus a gate proving it is the only path (C), then a debug
    assertion (A), then a test (X). An invariant carries no marker only at T or C with a planted-violation
    test.
  - **Gate.** The compiler first. Otherwise clippy `disallowed-methods`:
    - each exempt function carries `#[expect(clippy::disallowed_methods, reason = "INV-…: …")]`, so the
      exemption moves with the code and fails when stale. Calls inside the defining crate count too: for
      INV-TXN that means each delegating `Document` fn and each `EditorState` mutator;
    - unit tests are exempt by `#![cfg_attr(test, allow(…))]` after the crate-root deny;
    - integration tests that must spawn or mutate directly take a file-level allow.

    A check in `tools/rusekit/arch` requires an INV reason on every such exemption. It also rejects
    group-level `allow`/`expect` of `clippy::style` and `clippy::all`, which bypass the ban, and module-wide
    inner exemptions, and it accepts `cfg_attr(<os>, expect(…))`. One canary per banned path (an `#[expect]`
    over exactly that call) fails the build when a path stops resolving, which clippy otherwise reports only
    as a warning. Measured on the pinned 1.100.1. A source scan
    (`spec/architecture.yaml`) only for rules clippy cannot express ("no call of X from module Y"); its test
    blanking learns `cfg(all(test, …))`.
  - **Not a D-076 gate.** Yes/no per site; exemptions are attributes on functions with INV reasons and no number to stay under; a
    planted-violation test; false positives fixed in the gate; re-evaluated after two in a milestone. It fails
    only a PR that adds a path around the rule. A PR that only moves a sanctioned function passes under
    clippy.
  - **Order, by fixes the choke point would have stopped and open defects:**
    1. `INV-CHILD`, gate first: the clippy ban with `#[expect]`s on today's sites lands at size S, and each
       consolidation step deletes the expects it makes unfulfilled. Then `child::Spec`, which never exposes its
       `Command`, and `ChildHandle`, which never exposes
       its `Child`; `ChildHandle::end` / `child::end_all` through `reap`, whose pid functions are private to
       `child/`; a non-blocking, non-allocating group registry in `child/` for suspend and the watchdog (not for use
       from a signal handler); clippy also bans
       `libc::kill`, with named `#[expect]`s outside `child/` only for self-signals, the own-group stop and the
       journal-owner liveness probe; stdio by class; a `Trusted` token for workspace children. 11 fixes (6 without the teardown
       half).
    2. `INV-REPAINT`: a `Repaint` value the loop `match`es (#2446).
    3. `INV-WAKE`: #2288.
    4. `INV-CELL`: 7.
    5. `INV-KEY-ROUTE`: 6.
    6. INV-ASYNC-ORDER: `admit` as the one consuming accessor, keeping `Rebase`, `Latest` and the counters (1).

    Also cheap: INV-TXN by clippy on the `Document` mutators, with the reloads as sanctioned exceptions, and
    INV-ORIGIN. Close-on-exec stays at fd creation (no portable spawn-time sweep on macOS). Stamping
    diagnostics by publish version is not adopted.
  - **Process.** A fix whose root cause is an invariant names the `INV-*` and either enforces it (T or C) or
    files `fix(<scope>): enforce INV-… at <choke point>` in the same milestone. The reviewer brief asks for
    that line (builds on #2462). The milestone review reports RA-ARCH-037 as a count per rung; the count is
    not a target.
- **Reason:** the study's (b) fixes came after their rules were written, and review alone missed the other
  sites. A per-site correctness gate fails only the PR that reopens the bug class, and passing it is the fix.
  That is the opposite of a count ceiling that unrelated work moves.
- **Re-evaluate if:** a gate has two false positives in a milestone; a gate blocks a PR that adds no path
  around its rule; the next fix study finds (b) fixes at an invariant marked enforced; clippy gains
  caller-scoped bans; macOS gains `closefrom`.
- **Decided at acceptance (2026-12-15):**
  - Q1: clippy is the default gate.
  - Q2: INV-TEXT-TERMINATED is reworded to RFC-0024 §4's caret-on-char scope, with an erratum at RFC-0024 §1.
  - Q3: #2288 moved to v0.2.16.
  - Q4: separate new IDs.
  - Q5: the smaller v0.2.16 (0a, 0b, 1a, 2, 3, then 1b-1e if there is time; 0c, 0d, 1f and 4-6 in
    v0.2.17).
- **Rollout:** slice 0a (#2466): the registry's ladder and markers, INV-TEXT-TERMINATED at RFC-0024 §4's scope,
  INV-CHILD, INV-REPAINT and INV-WAKE. The other slices are filed (RFC-0049 § Slices).
- **Amended 2026-12-17 (#2501, after the blind re-investigation #2492) — the expected benefit, two rows, the
  brief; the rest is unchanged.** "108 (35%)" above is the first study's class label, not the share the choke
  points address: the accepted inventory's own total is about 44 fixes stopped (14%; ~44-47 with INV-WIDTH's
  3 on one rater's reading), and the second study puts all design causes at 20-30% (moderate confidence).
  Two recurring rules are proposed, with slices in v0.2.17: the frontend command path (`INV-CMD-PATH`: 46
  direct `ed.run` calls beside `dispatch_resolved`; #2176, #2271; slice 7, #2502) and one width model
  (`INV-WIDTH`: #2072, #2083, #2124; slice 8, #2503). Process: the brief states the rule and its scope, and
  a file fence never excludes a site of the rule (the author lists fenced sites; the lead resolves them).
  Re-evaluate also when the next fix study counts "fixes stopped" with two raters on a shared sample. The
  order is unchanged. RFC-0049 § Amendments.
- **Amended 2026-12-18 (#2468, slice 1a) — the INV-CHILD ban list and errata.** The ban adds
  `CommandExt::before_exec` and `libc::{system, popen, execv, execl, execle, execlp, wait, waitid, wait4}`,
  plus Linux-only `libc::{execvpe, fexecve, sigqueue, daemon}` and macOS-only `libc::execvP` (`vfork` is
  Linux-only too); `CommandExt::exec` is not banned (no child). Eleven test files take the allow, not nine.
  RFC-0049 § Amendments.
- Refs: D-022, D-041, D-065, D-076, D-077, D-079, D-080, D-081, D-089, #891, #983, #1045, #1927, #2204, #2288,
  #2415, #2446, #2462, #2468, #2492, #2501, #2502, #2503, RA-ARCH-037, SPEC-002, SCHED-002, DET-002, XPLAT-003.

## D-092 — Stop language servers without blocking the loop: the loop drives the protocol, the reaper ends the process · decided
- **Context:** #2528, [RFC-0050](../docs/rfc/accepted/RFC-0050-async-server-stop.md) (revision 4, after three
  independent review rounds). The rule comes from #2421: the user never stares at a frozen screen while the editor
  does slow work. Every in-session stop runs `lsp::client::stop` on the loop's thread, freezing an unpainted
  screen. The stops are `:lsp stop`, `:lsp restart`, `:lsp disable`, `M-x eglot-reconnect`, `:untrust`, and
  the retirement of an ended server. The freeze is 0.51 s and 0.71 s measured, and up to about 2.9-3.0 s.
- **Decision (accepted by the maintainer 2026-12-18, Q1-Q4 decided as recommended):**
  - The protocol half becomes a non-blocking `ServerStop` stepped by the loop. The `shutdown` reply arrives on
    the server's ingest lane, and each grace is a `wake_ms` timer.
  - The process half (watching for the exit, then `SIGTERM`, `SIGKILL` and the reap) is handed at `begin` to
    `reap`'s reaper thread, on an absolute schedule. It replaces `process::end_all`.
  - `stop_all` and `Drop` drive the same machine blocking, for quit, unwinding and tests.
  - A kind is held while its stop is in flight. The gate is at `Supervised::due`/`wake`, so a restart is
    neither lost nor timed. The records are stepped first in each pass, and a one-shot wake follows a `Done`
    seen elsewhere. This keeps D-087's one process per kind, with old lanes closing before new ones register.
  - `:untrust` cuts the server off in its own pass. Its process bound holds in wall time.
  - Quit finishes every in-flight stop after #2421's terminal restore.
- **nvim 0.13 and Eglot, judged per D-088:**
  - Adopted from nvim: the stop is async and silent; the restart waits for the old process's exit (without
    nvim's never-restart consequence); a second stop force-stops (Q3).
  - Rejected from nvim: a hung server left running (`exit_timeout=false`); a second process during a stop.
  - Eglot's synchronous shutdown is a recorded deviation.
- **Decided by the maintainer (2026-12-18):**
  - Q1: option A (the loop drives the protocol, the reaper ends the process).
  - Q2: `:untrust` keeps the 500 ms shutdown grace.
  - Q3: a second stop or restart of a stopping kind escalates at once (`ServerStop::hurry` in `stop_kinds`
    and `restart_kinds`).
  - Q4: v0.2.16, after #2421. Slice 2 lands as one PR, and if it is not ready at the cut, all of slice 2 moves
    to v0.2.17.
- **Rollout:** slice 1 is the `ServerStop` machine and the `reap::end_server` job (no site changes; #2546,
  v0.2.16, shipped). Slice 2 is the coordinator, the sites S1, S2 and S4, the gate and the tests (#2528,
  v0.2.16, shipped).
- **Amends:** RFC-0046's blocking-cost note (D-087, amended 2026-12-19 with slice 2).
- **Re-evaluate:** when `ChildHandle` lands (#2471/#2472), when a wake on a child's exit lands, or with
  remote language servers (RFC-0006).
- Refs: D-079, D-086, D-087, D-088, D-091, #1016, #1923, #2005, #2288, #2361, #2421, #2528, INV-WAKE,
  INV-REPAINT, INV-CHILD, INV-TRUST-1.

## D-093 — A text-only LSP workspace edit applies whole or not at all; `failureHandling` is `textOnlyTransactional` · decided
- **Context:** #2418, the follow-up of [RFC-0048](../docs/rfc/accepted/RFC-0048-lsp-resource-operations.md) Q1
  (D-090). A `WorkspaceEdit` with text only (a rename reply, a picked code action's inline edit, a solicited
  server `applyEdit`) skipped a failing entry and applied the rest; an edit with resource operations is
  declined whole by the RFC-0048 preflight. A partial apply was replied `applied: false`, which says nothing
  changed. Four bugs sat on the path: a file that could not be opened was skipped and replied `applied: true`
  (B1); `'nomodifiable'` held only on the focused buffer (B2); a malformed `TextEdit` was dropped and the rest
  of its entry applied (B3); `failedChange` could name the wrong entry, as entries were dropped before they
  were numbered (B4). Evidence (probed 2026-12-19): nvim v0.13.0 advertises no `failureHandling`, aborts on a
  thrown error (a `'nomodifiable'` buffer, a malformed edit) with earlier entries kept, checks the version of
  the first entry only, and applies to a `'readonly'` buffer with W10; Eglot (emacs-31.1) advertises `abort`
  and keeps earlier entries; vscode-languageclient advertises `textOnlyTransactional`.
- **Decision (option C, chosen by the maintainer 2026-12-19):**
  - A text-only edit is checked whole before any buffer changes: a local file, inside a trusted root and
    outside the protected set (through the `FsProbe` seam, so a remote agent can run them), the document
    version, a file that opens, a buffer that is `'modifiable'`, every `TextEdit`
    well-formed, and edits the core batch takes against the text they will meet (`ruse_core::batch_applies`,
    split out of `EditorState::apply_edits`; for a file named twice, the text the earlier entry leaves). Then
    it is applied whole. The apply phase cannot meet a check-phase failure, so nothing is rolled back.
  - The first entry that fails declines the edit: nothing changes, the status names the entry and its cause
    (`lsp.edit_refused`), a server `applyEdit` is replied `{applied: false, failureReason, failedChange}`, and
    a declined code action's command does not run. A file the check opened before the failing entry stays open
    as a buffer.
  - An edit with resource operations keeps D-090: the whole-edit preflight, then an in-order run that stops at
    the first I/O failure. With the text half, that is `textOnlyTransactional`, which is advertised.
    `failedChange` is the index the server sent (`documentChanges` order; the `changes` map's URIs sorted).
  - A `'readonly'` buffer (also by `ruse -R`, and a file the edit opens under it) does not decline the edit,
    as in nvim (the maintainer's ruling, 2026-12-19): it is edited, and W10 is given for each such buffer the
    edit changes that was itself unmodified and had not warned yet (the rule a key's change follows, judged
    per edited buffer), after the edit's own report so the status shows it. A key that picked the edit does
    not warn again. A formatting reply and a completion accept follow the same rule (#2563: `:fmt` into a
    `'readonly'` buffer applies with W10, as nvim v0.13.0's `vim.lsp.buf.format` does, probed).
  - `'nomodifiable'` is enforced in the core too: `EditorState::apply_edits` refuses a batch to a buffer that is
    not modifiable, whichever buffer it targets (B2).
  - A formatting reply with a malformed edit is refused whole (B3's rule); a completion's
    `additionalTextEdits` kept dropping a malformed edit (a follow-up; see the 2026-12-21 amendment).
  - `:untrust` answers each queued server `applyEdit` (declined) before it stops the server.
  - **Undo is unchanged:** each entry is one `Lsp`-origin undo step in its own buffer, no undo step spans
    buffers, and two entries for one file are two steps. *(The last clause is amended 2026-12-23, #2561:
    one step per buffer.)*
- **Reason:** every check that can fail is known before anything is mutated, so whole-or-nothing costs no
  rollback; it extends D-090's reason ("a whole-edit decline never leaves the server's intended state half
  applied") to text, makes `applied: false` mean nothing changed, and retires RFC-0048's recorded
  `failedChange` deviation. `abort` would promise less than ruse does; `transactional` would promise a rollback
  of file operations D-090 rejected.
- **Deviations from nvim v0.13.0 (D-088):** stricter: an edit nvim applies in part (an entry it aborts on,
  a stale first entry it skips) changes nothing here. A `'readonly'` buffer is edited with W10, as in nvim,
  but W10 is judged by the edited buffer: nvim's `change_warning` (`change.c`) tests `curbufIsChanged()`, the
  current buffer, so it gives no W10 for a non-current `'readonly'` buffer once the current one is modified,
  by the user or by an earlier entry of the same edit (probed: `[a, b(ro)]` with `a` current, no W10). That
  quirk is not followed. A completion item with a malformed `additionalTextEdits` entry: nvim inserts the
  word, then its `apply_text_edits` throws before applying any of the edits (probed); ruse refuses the accept
  whole, nothing inserted (#2560).
- **Amended 2026-12-21 (#2560) — a malformed additionalTextEdits refuses the accept; the rest is unchanged.**
  A completion accept whose `additionalTextEdits` (from the item or its resolve) has an entry that is not a
  well-formed `TextEdit` inserts nothing: the status says `completion refused: …` with `lsp.edit_refused`, as
  a formatting reply with one is refused. This closes the follow-up the decision left on completion.
- **Amended 2026-12-23 (#2561) — one workspace edit is one undo step per buffer.** Every entry of one
  `WorkspaceEdit` for one buffer joins one `Lsp`-origin undo step there (`apply_checked` syncs a buffer's
  undo before its first entry only), whatever the entries' order or form (`documentChanges` or `changes`,
  versioned or not, a file under two URIs) and whichever path applies it (rename, code action, a server
  `applyEdit`). Each entry is still a change of its own (a revision); no step spans buffers; the trace
  records one sync for the focused buffer, so a replay groups the same. Evidence: nvim v0.13.0
  (`vim.lsp.util.apply_workspace_edit`, headless) applies an edit in one main-loop wake, and two entries for
  one file, also interleaved with another file's, take one `undotree()` step (probed 2026-12-23).
- **Amends:** D-090's capability bullet; RFC-0048 R1, R7 and Q1, and its recorded deviation; RFC-0048's
  "Amendment: text-only edits apply whole" section, its undo bullet (#2561).
- **Re-evaluate if:** a server is seen to send an edit with an entry ruse must decline as a habit; a
  cross-buffer undo step for a workspace edit is wanted; remote LSP (F-017) lands (the checks run in the
  agent).
- Refs: D-058, D-080, D-088, D-090, #774, #1927, #1936, #1937, #2256, #2323, #2365, #2418, APIX-003, SPEC-003.

## D-094 — The document keeps the edits since a revision: a bounded ring, read by the diagnostics carry · decided
- **Context:** #2428, [RFC-0051](../docs/rfc/accepted/RFC-0051-edits-since-a-revision.md) (revision 4, after
  independent review rounds 1-3; round 3 READY). A
  diagnostics publish whose conversion comes back `Behind` is carried through one span, the two texts' common
  prefix and suffix (#2355). With edits far apart during one conversion, a diagnostic between them is mapped
  again by its published position and lands a line off. This was probed in three scenarios; nvim 0.13.0 moves
  each extmark through each edit and agrees with a per-edit replay in all three. The core keeps no list of the
  edits since a revision: the undo tree has no navigation revisions, and the journal's change log is drained
  per command.
- **Decision (accepted by the maintainer 2026-12-21 for v0.2.16, Q1-Q7 decided as recommended):**
  - Each `Document` keeps a ring of the edit lists it applied, one per revision bump. The revision and the
    ring live in one private type, `RevisionLog`, whose `advance` is the only way a log moves and always
    pushes. No constructor takes an arbitrary revision: `new()` starts at `Revision::ZERO` (in
    `Document::new`) and `successor(self)` consumes the old log (in `replacing`); it derives neither `Clone`
    nor `Default`, so no stale copy can step a revision backwards. The bump sites (`apply_inner`, both paths,
    after `keep_final_newline`; `reapply`, which serves undo, redo, `g-`/`g+`, `:earlier`/`:later` and `retract_tracked`) call `advance`.
  - The choke point is at rung C on D-091's ladder: a source-scan test (like `no_usize_coords.rs`) allows a
    new log only in `Document::new` and `Document::replacing` (it also flags `log.successor(`, any `&mut
    <expr>.log` and a `Clone`/`Default` on the type), with a planted fixture. Rung T is not claimed,
    because `Document` could replace its whole log; a `compile_fail` doctest was rejected (it fails on the
    `pub(crate)` path and plants nothing).
  - It is bounded at 256 entries and 1 MiB of `EditList::payload_bytes` (40 bytes per edit plus inserted
    bytes), checked before the clone; constants, always on (Q2). A `:%s` of more than ~26k edits clears it.
    `reread_undoable` restarts it, as it retires the anchors (D-081, Q6).
  - `Document::edits_since(base) -> Option<EditsSince>`: `None` below the floor (the start, or the last
    clear) or for a future base; `Some(empty)` at the current revision. `EditsSince::map` is the anchor
    store's byte rule with its invalidation flag, list after list.
  - The diagnostics carry keeps the span for what lies outside it (so a deletion undone during the conversion
    keeps its diagnostic, as today) and replays the kept edits for what lies inside. With `None` it falls back
    to the span, as today. The edits are read with the carry's target snapshot at each of the four target
    sites, held by the pool job beside it (never in its input), and checked against both snapshots'
    revisions. Over the loop budget, a carry with edits replays the whole set instead of mapping it again
    (Q7).
  - Remaining deviations from nvim: a deletion undone inside the span during the conversion is dropped, and
    text equal in both texts outside the span counts as unchanged.
  - Measured: about 62 ns per transaction (0.01-0.6% of an apply) and 2.3-3.1 ns per position per list.
  - Boundary: no View dependency, no new mutation path, never persisted or sent on a wire (D-081).
- **Rejected:** walking the undo tree (no navigation revisions; bound set by `'undolevels'`); per-consumer
  anchors at send time (diagnostics have no send time; planting at read time reverts #2246); a multi-hunk
  diff (not exact with repeated lines, `O(text)` per carry); leaving it as is (D0). Generalising the journal's
  change log into a multi-reader log is deferred (D-064).
- **Decided by the maintainer (2026-12-21):**
  - Q1: do it (option A), in v0.2.16.
  - Q2: always on, with constants (256 entries, 1 MiB).
  - Q3: an inside diagnostic the replay drops is dropped.
  - Q4: a clause of INV-TXN at rung C, through `RevisionLog::advance` plus the source-scan gate.
  - Q5: both copies filed on v0.2.17: `line_starts_before` reads the ring (#2568); the undo node shares its
    list with the ring (#2569).
  - Q6: `:e!` under `'undoreload'` clears the ring.
  - Q7: over the loop budget, a carry with edits replays the whole set.
- **Rollout:** slice 1, the core (`RevisionLog`, `edits_since`, the gate and the property tests), and slice 2,
  the diagnostics carry, in v0.2.16 (#2428); they may land as one PR. Slice 1 shipped (#2578); slice 2
  shipped, its target rule one helper (`DiagJobs::target`) at T1-T4. Follow-ups #2568 and #2569 in v0.2.17.
- **Note (2026-12-21, maintainer):** a whole-set replay that does not fit what is left of the loop budget
  falls through to remap by published range, rather than to the pool (#2253 no-hold-back); the decision
  itself is unchanged.
- **Re-evaluate:** when the bound is passed in real use; when a second reader lands (semantic tokens or inlay
  hints as `Lag::Rebase`, per-edit `didChange`, per-edit tree-sitter edits); when the journal moves to a
  multi-reader log; when the anchor store gains undo restore.
- Refs: D-001, D-064, D-067, D-080, D-081, D-085, D-091, #2246, #2253, #2355, #2357, #2428, #2475, #2568,
  #2569, INV-TXN, INV-ANCHOR, INV-FAIL-BOUNDED, INV-ASYNC-ORDER.

## D-095 — The screen differential oracle reads nvim's headless grid with `screenstring()`, and compares window rows and the caret · decided
- **Context:** #2103 item 1. Slice A (#2572) grounded each render golden in a hand-run nvim v0.13.0 capture
  (`screenstring()` per cell, the caret from `win_screenpos()` + `winline()`/`wincol()`). Slice B makes that
  comparison mechanical: for a fixture (lines, terminal size, options, keys, resize steps), ruse's frame
  (`Headless::screen()`) against pinned nvim's grid, under the known-divergence ratchet the parity corpora use.
- **Decided by the maintainer (2026-12-21):** confirmed as proposed after independent review round 1 (READY).
- **Note (2026-12-21):** headless nvim writes its messages to stdout, not to its grid, so the oracle cannot see a message line; a ruse message that grows over the windows shows as a divergence in the window rows (#2579, 'shortmess' T); the decision itself is unchanged.
- **Amended 2026-12-27 (#2576):** the normalisation's `'scrolloff'` follows ruse's default, now 5, not 3
  (a tools test ties `BASE_SET` to `spec/config-schema.yaml`). The corpus records nvim's `skipcol` too, and a
  fixture named for a smooth scroll is refused when it shows 0.
- **Decision:**
  - **Drive nvim headless and read `screenstring()`, not `nvim --embed` with `nvim_ui_attach`.** `--embed`
    needs a msgpack-RPC client, which Python's stdlib lacks (a hand-rolled decoder or a new dev dependency, D-034),
    and its redraw stream is asynchronous (wait for `flush`). The headless default grid is composited (splits
    included, `ext_multigrid` off), resizable through `'columns'`/`'lines'`, read synchronously after the keys,
    and gives a wide glyph's right half as `""`. One fresh `nvim -u NONE -i NONE -n` per fixture; the pin
    check, the binary choice and the feed contract (batch `nvim_feedkeys(.., 'xt')`, or `"feed": "typed"`,
    #1622) are `tools/parity/oracle.py`'s (imported, or its Lua copied as text). `--embed` is the upgrade path
    only if attribute comparison outgrows `nvim__inspect_cell`.
  - **The normalisation.** Compared: every screen row but the last two (ruse's bar and its message line;
    nvim's global status line and command line), trailing blanks trimmed, a wide glyph's right half left out;
    and the caret cell. nvim runs `'laststatus'` 3 (one bar, `─` dividers, as ruse), `'scrolloff'` 3 (ruse's
    default), `'splitright'`/`'splitbelow'` (the side ruse opens a split on) and a `'foldtext'` that paints
    ruse's summary `▸ N lines: text`, so a closed fold is compared by its row, width and fill, not its words
    (#637). Until #634, splits keep every window at least `'winwidth'` 20 columns wide, or the case would
    compare #634. A fixture with a tab sets `'tabstop'` (ruse ships 4, nvim 8). A fixture's `set` runs in both
    (nvim's `:set`; ruse's `Headless::set_options`, where a refused option is a divergence). Out of scope: the
    bar's text, colours and faces (text first; faces are #2574), menus, pickers, images, conceal, and every
    ruse-only feature.
  - **Evidence rules.** A fixture's keys must end in Normal mode with no error message in nvim, or the oracle
    refuses it; every fixture is captured under both feeds, and a batch frame that typed keys would not show is
    refused (#1622). `--selftest` reproduces frames known without the harness (identity, wrap, wide glyphs, the
    caret on a tab, a split, a resize, the fold summary) and is deterministic across runs and feeds.
  - **Layout.** Inputs in `tools/parity/fixtures/screen/i<issue>.jsonl`; the corpus in
    `tests/parity/screen/fixtures/corpus.yaml` (JSON-as-YAML, the pin recorded); the list in
    `tests/parity/screen/known-divergences.txt` (`name # #<issue>: what differs`, checked open by
    `divergence_issues.py`); the ratchet test `apps/tui/tests/screen_parity.rs` (no nvim in PR CI); the corpus's
    pin integrity in `gov parity_oracle`. The weekly recapture in `oracle.yml` is a merge-gate path (#2575).
- **Rejected:** `--embed` now (above); comparing the whole screen (the bar is ruse-only); nvim at its own
  `'foldtext'` (every fold row would be listed under #637 and hide its width and fill).
- **Re-evaluate:** when faces are compared (#2574); when #634 lands (drop `'splitright'`/`'splitbelow'` and the
  width rule) and #637 (drop the `'foldtext'`); on each nvim repin (D-088), as for the vim corpus.
- Refs: D-034, D-043, D-088, [RFC-0052](../docs/rfc/accepted/RFC-0052-screen-differential-oracle.md), #634, #637,
  #1622, #2092, #2103, #2572, #2573, #2574, #2575, #2576, #2579.

## D-096 — The workspace tests run under cargo-nextest; the doctests keep a `cargo test --doc` step · decided
- **Context:** #2791 (v0.2.18), [RFC-0053](../docs/rfc/accepted/RFC-0053-workspace-tests-under-nextest.md). `cargo test --workspace` runs its 129 test binaries in series, so the run is
  the sum of each binary's slowest wait. Measured on one warm tree (macOS, 12 cores): 343 s against nextest's
  152-154 s at 6 threads, 252 s against 84.5 s at 12; CI run 51812376367: 307 s (Linux) and 484 s (macOS, in
  a 15-min job) of test run. Measured in CI run 51910014558, on the same runners as cargo test: at 2× the
  cores nextest took 162 s against 361 s (Linux debug), 83 s against 213 s (Linux release) and 257 s against
  503 s (macOS); at the core count 254 s, 158 s and 410 s. No job got slower. These are single samples,
  taken on nextest's defaults (no `.config/nextest.toml`), so the leak and kill policy below did not run in
  CI; no leak showed even at the default 100 ms window.
- **Prerequisite (blocks the switch):** #2786 fixed at its root. Under nextest on Linux debug, at both `-j`,
  `resource_bounds::a_self_invoking_macro_whose_length_divides_the_cap_stops` took 10.28-10.30 s of thread
  CPU against its 10 s bound (SMT overlap). It passed under cargo test in the same job, and under nextest on
  macOS and Linux release. The fix lowers the macro path's debug CPU cost or derives the bound from a
  measured distribution; a test group, retry or skip is not used.
- **Accepted by the maintainer 2026-12-26**, every recommendation taken: Q1 `leak-timeout` 1 s, revisited
  after #2792; Q2 fuzz.yml `deep-properties` switches in the same PR, at the core count; Q3 verify fails
  when `RUST_TEST_THREADS` is set without `NEXTEST_TEST_THREADS`; Q4 pin `cargo-nextest@0.9.152` now, later
  bumps through Renovate (the switch adds a custom manager for the workflow pins and `nextest-version`);
  Q5 2× the cores in `rust`, `rust-macos` and `rust-release`; Q6 a weekly non-required `cargo test
  --workspace` job keeps the in-process model exercised; Q7 leak `result = "fail"` from the switch on.
  Still open, as a gate of slice 2: Q8, one `verify --full` from a real terminal by the maintainer before
  the switch PR.
- **Rollout:** slice 0 the out-of-repo harness sets `NEXTEST_TEST_THREADS`; slice 1 #2786 fixed at its
  root; slice 2 the switch (#2791; merge-gated, after Q8); slice 3 #2792; JUnit later with RFC-0029's 3B/3C.
- **Decision:**
  - `cargo nextest run --workspace` in the `cargo-test` step of `spec/verification.yaml` (`needs:
    cargo-nextest`) and in CI `rust`, `rust-macos`, `rust-release` (`--release`) and fuzz.yml
    `deep-properties` (`--profile deep`); a new `cargo-doctest` step, `cargo test --doc --workspace` (12
    doctests, 9 `compile_fail` type guards, 1.96 s).
  - `.config/nextest.toml`: `retries = 0` everywhere, no exception; `fail-fast = false`; `slow-timeout` 60 s
    with `terminate-after = 6` (360 s, past the 60 s hang guards and the 120 s escalation graces); `leak-timeout =
    { period = "1s", result = "fail" }` as a run-time net for "no test child outlives its test" (#2562,
    #2610, #2792), not its choke point; no test groups until a measured overlap failure names one;
    `nextest-version` required at the CI pin.
  - `rust`, `rust-macos` and `rust-release` run 2× the runner's cores: a one-line step writes
    `NEXTEST_TEST_THREADS` from `getconf _NPROCESSORS_ONLN` into `$GITHUB_ENV`, so the test command stays the
    registry's (RA-RUSE-006 matches commands, not thread counts); `deep-properties` keeps the core count.
    Locally the default is the core count, and the agents keep their ncpu/2 cap. A test beside the pin check
    fails a workflow that sets any other `NEXTEST_*` variable or passes `--retries`, or `--profile` outside
    `deep-properties`.
  - CI pins `cargo-nextest@0.9.152` through the SHA-pinned `taiki-e/install-action` (hash-checked assets);
    `test_ci_registry.py` checks that every CI pin equals `nextest-version`. A missing local nextest fails
    verify loudly; there is no fallback to `cargo test`. The agent load cap moves from `RUST_TEST_THREADS`
    to `NEXTEST_TEST_THREADS`, which alone joins `step_env.pass` (no `NEXTEST_*` prefix: it would let
    `NEXTEST_RETRIES` or `NEXTEST_PROFILE` override the policy); the out-of-repo push script is updated
    first.
  - Rollback is the registry step, the CI test lines and the docs. It stays cheap only while no test relies
    on a process per test, which the weekly non-required `cargo test --workspace` job (Q6) checks.
  - JUnit output (RFC-0029 3C) is out of scope; this decision is D-070's reopen trigger.
- **Rejected:** `cargo test` with more threads (27 % at double the threads; the series stays); merging the
  `apps/tui/tests` binaries (shared process state for every PTY test, 234 path references, ~6 s link saving
  estimated, and the two lib binaries stay in series); a parallel libtest driver (an in-repo scheduler with
  no per-test kill or leak report; kept as a rollback fallback); leaving the tests to CI only (breaks
  RA-RUSE-006); retries; a fallback runner.
- **Re-evaluate if:** the test build, not the run, dominates the `rust` job; libtest gains stable JSON and a
  cross-binary scheduler; a nextest release breaks the required check twice in a milestone.
- Refs: [RFC-0053](../docs/rfc/accepted/RFC-0053-workspace-tests-under-nextest.md), D-034, D-070, RA-RUSE-006,
  #2791, #2792, #2786, #2562, #2610, #2783.
- **Amended 2026-12-26 (RFC-0054 accepted, D-097).** Merging the integration-test binaries stays rejected as
  a speed measure, and is adopted for findability, one binary per area (`<crate>/tests/<area>/main.rs`,
  126 binaries to 19). The isolation ground no longer holds for the gate under nextest, which runs each test
  in its own process; RFC-0054 claims no run-time gain and measures the build and run before and after.
  Lands after slice 2 here (#2791), as RFC-0054 slice 1 (#2825).

## D-097 — The source and test layout is prescribed for findability: `mod.rs` without behaviour, two unit-test forms, one test binary per area, domain folders, scripted moves · decided
- **Context:** [RFC-0054](../docs/rfc/accepted/RFC-0054-findable-source-and-test-layout.md). Measured at
  `28e1a8f0`: 53 entries at the top of `apps/tui/src`, 42 at the top of `crates/core/src`, 126 integration-test
  targets (115 flat in `apps/tui/tests`, 49 of them named `pty_*` for the harness), 16 `x/mod.rs` against 71
  `x.rs` + `x/` directories, and unit tests in three forms (159 files inline, 38 `tests.rs`, 78 `*_tests.rs`).
  `docs/contributing/module-layout.md` describes this mix and forbids moves. The maintainer asked for a
  layout in which folders and code are found by name, accepted the breakage of the move, and delegated the
  RFC's questions (2026-12-26).
- **Accepted by the maintainer 2026-12-26**, on the delegated terms: RFC-0054's questions Q1-Q20 are resolved
  under the maintainer's delegation, with the maintainer's own calls on M2′, `highlight` and `syntax`, the
  test-support crate and the move method, after four independent review rounds (READY in round 4).
- **Rollout:** tracking issue #2819. Slice 0: (a) #2820, (b) #2821 (after #2817), (c) #2822, (d) #2823,
  (e) #2824 (touches `ci.yml`, merge-gated); slice 1 #2825 (after RFC-0053 slice 2); slice 2 #2826 (the
  checker); slice 3 #2827 (one PR per `apps/tui/src` folder); slice 3b #2828 (`syntax::tree`); slice 4 #2829
  (M2′); slice 5 #2830 (`crates/core/src`).
- **Decision:**
  - **Paths are code.** The path is the module path. Naming rules N1-N7: a folder is a domain noun with a
    charter; a file is named for one concept and reads as `parent::file`; no stutter; no generic names
    (`tests/support/` excepted); no two code files of a crate sharing `parent/file`; test files named for
    the behaviour; three siblings sharing a name token in the same position form a folder (N7, checked;
    it wins over the depth guidance). Name-content agreement is
    a review rule. Acceptance criterion: every file is found by a fuzzy finder with at most two segments.
  - **Module form:** a module with children is `foo/mod.rs`, owned by the path checker with per-file ratchet
    rows; clippy `self_named_module_files` is enabled per crate once it is clean, as a second guard. M2′:
    `mod.rs` and `lib.rs` hold declarations and data definitions, no behaviour (no `fn`, `impl`, macro,
    inline `mod`), checked by statement. A leaf is `foo.rs`.
  - **Unit tests:** inline in a leaf, whatever its size (over 300 lines is a split trigger, not a gate);
    `foo/tests.rs`, or a hub `foo/tests/mod.rs` + `<topic>.rs`, in a directory module. `*_tests.rs` and
    `unit_tests` are retired; test-only files live under `tests/` or are `tests.rs`.
  - **Integration tests:** `<crate>/tests/<area>.rs` over `<crate>/tests/<area>/` (amended below), areas named after the source
    folder where one exists: 14 in `apps/tui` (`cmdline`, `emacs`, `guards`, `lifecycle`, `lsp`,
    `messages`, `persist`, `remote`, `screen`, `session`, `terminal`, `trace`, `vim`, `vterm`), 5 in
    `crates/core`. `tests/support/` is each crate's one helper folder; helpers shared across crates
    (`proptest_cases`, `source_scan`) live in core's, the dependency root, reached from tui by one `#[path]`
    row (`ruse-test-support` waits for a consumer without that dependency). `proptest_cases::beside` persists
    integration seeds `WithSource`, checked by `gov proptest_seeds`. Tests that re-run themselves derive their name from
    `module_path!()` and assert the copy ran. After RFC-0053 slice 2. This amends D-096's "Rejected" line:
    merging the binaries stays rejected as a speed measure and is adopted for findability.
  - **Source top level:** `apps/tui/src` in 14 charted folders (`app`, `config`, `highlight`, `input`,
    `lsp`, `observe`, `persist`, `platform`, `remote`, `sched`, `screen`, `syntax`, `ui`, `vterm`) plus
    four files. `syntax` holds the parse tree and the features that read it, each taking `&Tree` from its
    caller (grammars, indent, and the tree after its extraction); `highlight` keeps its name and produces
    styled spans (captures, Markdown, Org, search). Second-level
    groups by N7 (`ui/picker`, `input/feed`, `input/ex`, `app/session/ex_line`; amended below). `crates/core/src` in
    `text` (the INV-DOC-VIEW scan becomes a glob), `chars`, `register`, `command`, `motion`, `editor`,
    `pattern`, `workspace` plus crate-wide files. The folders are domains, not a layering: the non-test
    folder graph has one 11-folder cycle, reported by a warn-only tally in `ruse arch deps`.
  - **Enforcement:** `tools/rusekit/docs/module_layout.py` evolved to place files (P1-P5, P7), with
    permanent rows (a reason each) and generated per-file ratchet rows (ceilings that fail on growth); the
    seed rule extends `gov proptest_seeds`. No other layout guard. A new rule kind amends this decision; a
    new folder, area or crate is a table row.
  - **Mechanics:** fix-the-rule PRs and a tested `tools/layout_move.py` first; the seed fix (slice 0 (b))
    needs #2817 merged, since it extends #2817's `proptest_cases.rs`; the intra-doc link check denies
    `rustdoc::broken_intra_doc_links` in each crate's `Cargo.toml` (the root is a virtual manifest). Each move PR is generated from
    one mapping (`tools/layout_moves/<slice>.tsv`) in a dedicated worktree: a `git mv` per row (an R100
    commit), then a derived rewrite of declarations, references and doc links (token-aware, not `sed`), the
    inline-test cut, and the residue `cargo check` reports; broken intra-doc links are denied. Every file mapped exactly once, an empty `--list` diff, a `.git-blame-ignore-revs` entry, a
    `rust-macos` wait. A move whose base moved is re-run, not rebased. Rollback is a revert.
- **Re-evaluate if:** the folder cycle tally falls, or a folder's blocking edges reach zero (then a layering
  gate or a crate split); permanent exception rows keep accumulating; a test needs its own process under
  `cargo test`; nextest is rolled back; a second crate consumes the test helpers.
- **Amended 2026-12-26:** test area roots are `tests/<area>.rs`, not `tests/<area>/main.rs`; the root is
  named for its area, with no repeated `main.rs`. It holds one inline `mod <area> { mod <file>; … }` whose
  children resolve under `tests/<area>/` (a crate root resolves `mod` relative to `tests/`, so without the
  wrapper each member would need a `#[path]`). Test names gain `<area>::<file>::`. Cargo discovers
  `<area>.rs` as the target `<area>` and nothing in `tests/<area>/` as a target. RFC-0054 R3, P3, P7 updated.
  Also: the app-side Ex code is one `app/session/ex_line/` (not `app/ex/` + `app/session/ex/`), because three
  folders named `ex` beside `input/ex/` broke two-segment findability; `ex_more` split by concern into
  `alt_file`, `dirs`, `filter`, `put` (N2). `term_grid_osc_bound` and `term_grid_scrollback_heap` stay their
  own binaries, `tests/vterm_osc_bound.rs` and `tests/vterm_scrollback_heap.rs`, because each installs a
  counting `#[global_allocator]` and must run alone (R3.5). `ref_picker` became `picker/refs` (`ref` is a
  keyword). RFC-0054 R0 (N4 row), R3.2 (`vterm`) and R4.2 updated.
- Refs: [RFC-0054](../docs/rfc/accepted/RFC-0054-findable-source-and-test-layout.md), D-076, D-096,
  [RFC-0053](../docs/rfc/accepted/RFC-0053-workspace-tests-under-nextest.md), #1689, #2807, #2813, #2815, #2817, #2819.

## D-098 — The terminal and the OS: a sans-IO protocol core, ports at the byte grain and where a peer can misbehave, contained functions elsewhere · decided
- **Context:** [RFC-0055](../docs/rfc/accepted/RFC-0055-terminal-and-os-boundary.md), #2844. Measured at `97947fae`
  (`7779f06a` + RFC-0054's layout moves; the cited lines re-pinned at `dd283720`): of 72 closed fix issues at the
  host terminal and the OS, 35 are IO plumbing (12 of them a hostile peer), 10 semantic, 7 races, 3 macOS-vs-Linux,
  3 terminal-family; the `:terminal` grid's 25 semantic bugs (9 found by replay) are evidence for pure state
  machines. 46 non-test files outside `apps/tui/src/platform/` hold 315 platform conditionals or OS calls; 127
  upper-behaviour and 63 persist tests run on a PTY, with ≥ 14 flake issues; Headless is a hand-built key fake
  (`headless.rs:778-905`); the remote agent forks the save semantics (#2845). The maintainer asked whether an
  adapter is the best choice and framed the answer as patterns combined per seam.
- **Accepted by the maintainer 2026-12-27** ("RFC-0055 권장안대로 승인", accepted as recommended): every recommendation of
  RFC-0055, Q1-Q10, is adopted as written, after three independent review rounds (READY in round 3).
- **Decision:**
  - **Protocol core (INV-PROTOCOL-PURE):** decode, caps negotiation and encode are sans-IO state machines in
    `platform/terminal/{decode,negotiate,encode}`; family facts that probes cannot learn are table rows, each
    citing a tty recording; one startup Factory picks the reader, the profile and the clipboard.
  - **Port rule:** an effect is an Adapter/Port when a second implementation exists or is planned, or when upper
    code must survive a hostile or faulty peer: `TtyBytes` (real, recorded, faulty), `Fs`, `ChildStreams`, `Pty`,
    `Clipboard`, and a session `Clock` (Q5). Signals and the waker are contained functions (Observer, Composition).
    No new port for the output sink; it stays a `Write` (already a port), with a stalled-tty lifecycle case
    (#2851).
  - **INV-PORT-CONFORM:** every port has one conformance suite run against its real adapter on macOS and Linux;
    every fake passes it with its faults off; its fault cases run on the real adapter where the OS can produce
    them.
  - **Headless** is fed bytes through the real decoder: `parse_keys` goes notation → bytes → `Decoder`, with
    `expire()` after each notation key's bytes and never a split inside one key; `feed_bytes` takes its boundaries
    from a recording's reads and timestamps.
  - **INV-PLATFORM-CONTAIN:** `arch deps` rule `platform_containment` with per-file ceilings from the census, only
    lowered.
  - **Matrix:** tty recordings (`apps/tui/tests/fixtures/tty/`, format version 1) from pinned terminals
    (`spec/tty-matrix.yaml`), recorded on demand and per minor release, replayed in every test run; no matrix gate.
    `DEP-CROSSTERM`'s exit strategy becomes "the `TtyBytes` port and the pure encoder".
  - XPLAT-003's "signal semantics abstracted" is met by one contained signals module with a conformance suite on
    both OSes, not by a trait.
- **Rollout:** tracking #2844; slices S0 #2870, S1 #2871, S2 #2872, S3 #2873, S4 #2874. S0 ratchet +
  DEP-CROSSTERM amendment (v0.2.23); S1 recordings, `TtyBytes`, byte-fed Headless (v0.2.23); S2 negotiation +
  profiles + Factory, after RFC-0030 slice 2b #2680 (merged in #2847) (v0.2.23); S3 encode and the stalled-tty case, after RFC-0031 (#1011), encode-only if RFC-0031 is rejected
  (v0.2.24); S4 OS containment, `Fs`/`ChildStreams`/`Pty`/`Clock` ports, fault fakes, conformance suites, upper
  tests off the PTY (v0.2.24-v0.2.25). Bundle PRs per wave; moves and merge-gated changes apart.
- **Rejected:** ports on every effect (A′: signals and waker buy no bug class; no new port for the output sink; it
  stays a `Write` (already a port), with a stalled-tty lifecycle case, #2851); hand-built fakes as terminal test
  input (#603, #681); cfg modules alone (no upper-layer test speed, no remote seam); a matrix gate per change; a
  `ruse-platform` crate now (RFC-0012); termwiz (RFC-0030); deterministic dispatch for races now (re-evaluated at >
  10 % races).
- **Re-evaluate if:** (a)/(c) bugs land where a signals or waker port would have isolated them; a GUI or Windows is
  scheduled; ceilings stop falling for two milestones; races pass 10 % of new H + O fixes.
- Refs: [RFC-0055](../docs/rfc/accepted/RFC-0055-terminal-and-os-boundary.md), D-097,
  [RFC-0030](../docs/rfc/accepted/RFC-0030-own-tty-input-reader.md), RFC-0031 (#1011), RFC-0049, #2844, #2845,
  #2851.
