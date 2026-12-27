"""dependency-check — crate dependency direction & inventory placement (ENG-ARCH-001).

Two things it can check today without inventing new policy:
  1. spec/dependencies.yaml `allowed_layers` must name real crates (or `any-dev`) — a typo
     there silently disables the placement rule for a DEP.
  2. The actual internal crate graph (from `cargo metadata`) must be ACYCLIC. ARCH forbids
     crate cycles regardless of any declared layering, so cycle detection is always correct.

If spec/dependencies.yaml grows an explicit `crate_layers:` map (crate -> allowed crate
deps), this also enforces direction against it; until then that check reports "not declared"
rather than guessing a layering from prose.

  3. The module-level rules of spec/architecture.yaml read from the source (`source_scan`, #983):
     each `forbidden_module_edges[*].scan`, and `txn_only_mutation` (CON-TXN-ONLY-MUTATION).
  4. The INV exemption rule (`exemptions`, RFC-0049 R3, D-091): every exemption from a clippy INV ban
     carries an INV reason, is an `expect` in production code and is never module-wide; no group-level
     `clippy::style`/`clippy::all` exemption in production code.
  5. A warn-only tally of the folder cycle in each crate's `src/` (`source_scan.folder_tally`, RFC-0054
     R4.1): a measurement and the trigger for a layering or a crate split, never a failure.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys

from rusekit import repo, render  # noqa: E402
from rusekit.arch import exemptions, source_scan  # noqa: E402

try:
    import yaml
except ImportError:  # pragma: no cover
    yaml = None


def _cargo_metadata() -> dict | None:
    try:
        p = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "-q"],
            cwd=repo.ROOT, capture_output=True, text=True, timeout=120)
    except (FileNotFoundError, subprocess.SubprocessError):
        return None
    if p.returncode != 0:
        return None
    try:
        return json.loads(p.stdout)
    except json.JSONDecodeError:
        return None


def _internal_graph(meta: dict) -> dict[str, list[str]]:
    # Normalize cargo package names (`ruse-core`) to the short crate names architecture.yaml uses (`core`),
    # so the direction check compares like-for-like.
    members = {pkg["name"] for pkg in meta.get("packages", [])}

    def short(n: str) -> str:
        return n[len("ruse-"):] if n.startswith("ruse-") else n

    graph: dict[str, list[str]] = {}
    for pkg in meta.get("packages", []):
        deps = [short(d["name"]) for d in pkg.get("dependencies", []) if d["name"] in members]
        graph[short(pkg["name"])] = sorted(set(deps))
    return graph


def _closure(crates: dict) -> dict:
    """crate -> set of all TRANSITIVELY allowed crate deps, from architecture.yaml may_depend_on."""
    direct = {c: set((v or {}).get("may_depend_on") or []) for c, v in crates.items()}
    out: dict = {}
    for c in direct:
        seen: set = set()
        stack = list(direct[c])
        while stack:
            n = stack.pop()
            if n in seen:
                continue
            seen.add(n)
            stack.extend(direct.get(n, set()))
        out[c] = seen
    return out


def _find_cycle(graph: dict[str, list[str]]) -> list[str] | None:
    WHITE, GRAY, BLACK = 0, 1, 2
    color = {n: WHITE for n in graph}
    stack: list[str] = []

    def dfs(n: str) -> list[str] | None:
        color[n] = GRAY
        stack.append(n)
        for m in graph.get(n, []):
            if color.get(m, WHITE) == GRAY:
                return stack[stack.index(m):] + [m]
            if color.get(m, WHITE) == WHITE:
                r = dfs(m)
                if r:
                    return r
        color[n] = BLACK
        stack.pop()
        return None

    for n in graph:
        if color[n] == WHITE:
            r = dfs(n)
            if r:
                return r
    return None


def main(argv: list[str]) -> int:
    argparse.ArgumentParser(prog="ruse arch deps").parse_args(argv)
    render.heading("dependency-check")
    errors: list[str] = []
    warns: list[str] = []

    # Every input this check needs is required: a missing PyYAML, policy file or cargo graph is a FAIL,
    # never a PASS with the check skipped (#888).
    if yaml is None:
        render.fail("dependency-check: PyYAML is required (`pip install pyyaml`) — nothing was checked")
        return 1

    # 1. allowed_layers reference real crates
    if os.path.isfile(repo.path("spec/dependencies.yaml")):
        deps = yaml.safe_load(open(repo.path("spec/dependencies.yaml"))) or {}
        valid = set(repo.CRATES) | {"any-dev"}
        for did, d in (deps.get("dependencies") or {}).items():
            for layer in d.get("allowed_layers") or []:
                if layer not in valid:
                    errors.append(f"{did}: allowed_layers '{layer}' is not a real crate "
                                  f"(known: {sorted(valid)})")
    else:
        errors.append("spec/dependencies.yaml not found — allowed_layers cannot be checked")

    # 1b. Architecture-as-Code: the crate dependency contract (spec/architecture.yaml, ARCH-LAYER-001).
    arch: dict = {}
    if os.path.isfile(repo.path("spec/architecture.yaml")):
        arch = yaml.safe_load(open(repo.path("spec/architecture.yaml"))) or {}
        for c in (arch.get("crates") or {}):
            if c not in repo.CRATES:
                errors.append(f"architecture.yaml: crate '{c}' is not a real crate {sorted(repo.CRATES)}")
    else:
        errors.append("spec/architecture.yaml not found — no crate dependency contract (ARCH-LAYER-001)")
    allowed_closure = _closure(arch.get("crates") or {})

    # 2. internal crate graph: cycles + optional direction
    meta = _cargo_metadata()
    if meta is None:
        errors.append("cargo metadata unavailable — the crate graph (cycles, direction) was not checked")
    else:
        graph = _internal_graph(meta)
        edges = sum(len(v) for v in graph.values())
        render.field("Crates", str(len(graph)))
        render.field("Internal edges", str(edges))
        for src in sorted(graph):
            if graph[src]:
                render.bullet(f"{src} → {', '.join(graph[src])}")
        cyc = _find_cycle(graph)
        if cyc:
            errors.append("crate dependency cycle: " + " → ".join(cyc))
        # crate dependency contract: cargo edges ⊆ transitive may_depend_on (ARCH-LAYER-001)
        if allowed_closure:
            for src in sorted(graph):
                # Frontends (apps/*: the TUI/GUI binaries) are CLIENTS of the kernel, not part of the crate
                # contract (architecture.yaml: "frontends are clients, not crates"). They may consume core;
                # only crates IN the contract have their dependency direction enforced.
                if src not in allowed_closure:
                    continue
                for dst in graph.get(src, []):
                    if dst not in allowed_closure.get(src, set()):
                        allowed = sorted(allowed_closure.get(src, set())) or ["nothing"]
                        errors.append(f"forbidden crate dep: {src} → {dst} "
                                      f"(architecture.yaml allows {src} → {allowed})")
            render.bullet(f"crate contract: {len(allowed_closure)} crates, direction enforced "
                          "(ARCH-LAYER-001)", mark="·")
        else:
            render.bullet("no architecture.yaml crate contract — cycles enforced, direction skipped",
                          mark="·")
    # 3. module-level rules read from the source (#983): forbidden edges inside a crate and direct mutation.
    if arch:
        src_errors, notes = source_scan.check(arch)
        for n in notes:
            render.bullet(n, mark="·")
        errors.extend(src_errors)
    # 4. INV exemptions (RFC-0049 R3): read by content from every `.rs` file, not from a list of files.
    exempt_errors, scanned = exemptions.check()
    render.bullet(f"INV exemptions: {scanned} files scanned (RFC-0049 R3)", mark="·")
    errors.extend(exempt_errors)
    # 5. The folder cycle tally (RFC-0054 R4.1): warn-only.
    warns.extend(f"folder tally (RFC-0054 R4.1, not a gate): {line}" for line in source_scan.folder_tally())

    print()
    for w in warns:
        render.warn(w)
    for e in errors:
        render.fail(e)
    if errors:
        render.fail("dependency-check: FAIL")
        return 1
    render.ok("dependency-check: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
