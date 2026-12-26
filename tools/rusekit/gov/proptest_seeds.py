#!/usr/bin/env python3
"""gov proptest_seeds — every committed proptest regression seed file must map to an existing source file.

proptest replays a seed file only for the test source file that maps onto it, so a seed file whose source was
moved or deleted never runs again, and nothing reports it (#1585: apps/tui/proptest-regressions/input.txt
outlived src/input.rs). The mapping is proptest's default `FileFailurePersistence::SourceParallel`:

  R1  `<D>/proptest-regressions/<P>.txt` maps to `<D>/<C>/<P>.rs`, where `<C>` is a child directory of `<D>`
      that holds a `lib.rs` or `main.rs` (normally `src`, so `src/foo/bar.rs` -> `proptest-regressions/foo/bar.txt`).
  R2  a source with no `lib.rs`/`main.rs` above it (an integration test under `tests/`) falls back to
      `WithSource`: `<dir>/<name>.rs` -> `<dir>/<name>.proptest-regressions`, next to the source.

Integration tests take `proptest_cases::beside(n)`, which pins `WithSource` (RFC-0054 R3.4, #2821): an area
binary root named `main.rs` (an earlier draft of `tests/<area>.rs`) would turn R2 into R1 and pool every file's seeds under
`tests/proptest-regressions/`. So a seed proptest would never read also FAILS:

  S1  a seed under `<crate>/tests/proptest-regressions/`;
  S2  a `*.proptest-regressions` file under `src/` (unit tests keep `SourceParallel`, R1);
  S3  a `proptest!` block under `<crate>/tests/` whose config is not `beside(..)` (EXEMPT lists the exceptions);
  S4  a `beside` that does not persist with `WithSource("proptest-regressions")`.

FAILS on any seed file whose source does not exist. Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import os
import re
import sys

from rusekit import render, repo  # noqa: E402

SIBLING = "proptest-regressions"
SUFFIX = ".proptest-regressions"
PRUNE = {".git", "target", ".claude", ".ruse", "node_modules"}
HELPER = "proptest_cases.rs"
# Integration proptests that persist no seeds on purpose (`failure_persistence: None`).
EXEMPT = {"apps/tui/tests/trace/replay/ex.rs"}
BLOCK = re.compile(r"\bproptest!\s*\{")
BESIDE_CONFIG = re.compile(r"#!\[proptest_config\(\s*(?:proptest_cases::)?beside\(")
BESIDE_FN = re.compile(r"pub fn beside\(.*?\n\}", re.S)
WITH_SOURCE = re.compile(r'FileFailurePersistence::WithSource\(\s*"' + re.escape(SIBLING) + r'"\s*,?\s*\)')


def seed_files(root: str) -> list[str]:
    """Repo-relative paths (`/`-separated) of every proptest seed file under root."""
    found: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in PRUNE)
        in_sibling = SIBLING in os.path.relpath(dirpath, root).split(os.sep)
        for name in sorted(filenames):
            if (in_sibling and name.endswith(".txt")) or name.endswith(SUFFIX):
                found.append(os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/"))
    return found


def source_candidates(root: str, seed: str) -> list[str]:
    """Repo-relative source paths that proptest would map onto `seed`; empty if the name fits neither rule."""
    if seed.endswith(SUFFIX):
        return [seed[: -len(SUFFIX)] + ".rs"]
    parts = seed.split("/")
    if SIBLING not in parts:
        return []
    i = len(parts) - 1 - parts[::-1].index(SIBLING)
    base, tail = parts[:i], parts[i + 1:]
    if not tail or not tail[-1].endswith(".txt"):
        return []
    tail = tail[:-1] + [tail[-1][: -len(".txt")] + ".rs"]
    base_abs = os.path.join(root, *base)
    out: list[str] = []
    for child in sorted(os.listdir(base_abs)) if os.path.isdir(base_abs) else []:
        cdir = os.path.join(base_abs, child)
        if child != SIBLING and os.path.isdir(cdir) and (
                os.path.isfile(os.path.join(cdir, "lib.rs")) or os.path.isfile(os.path.join(cdir, "main.rs"))):
            out.append("/".join(base + [child] + tail))
    return out


def orphans(root: str) -> list[tuple[str, list[str]]]:
    """(seed, candidates) for each seed file none of whose candidate sources exists."""
    bad = []
    for seed in seed_files(root):
        cands = source_candidates(root, seed)
        if not any(os.path.isfile(os.path.join(root, *c.split("/"))) for c in cands):
            bad.append((seed, cands))
    return bad


def _walk_rs(root: str):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in PRUNE)
        for name in sorted(filenames):
            if name.endswith(".rs"):
                yield os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/")


def _read(root: str, rel: str) -> str:
    with open(os.path.join(root, *rel.split("/")), encoding="utf-8") as fh:
        return fh.read()


def _integration(rel: str) -> bool:
    parts = rel.split("/")
    return len(parts) > 3 and parts[0] in ("apps", "crates") and parts[2] == "tests"


def unread(root: str) -> list[tuple[str, str]]:
    """(path, reason) for each seed or config whose seeds proptest would never read (S1-S4)."""
    bad = []
    for seed in seed_files(root):
        parts = seed.split("/")
        if seed.endswith(SUFFIX) and "src" in parts:
            bad.append((seed, "S2: a seed beside a src/ file; unit tests read <crate>/proptest-regressions/"))
        elif SIBLING in parts and parts[parts.index(SIBLING) - 1:][:1] == ["tests"]:
            bad.append((seed, "S1: integration tests persist beside the test file, never here"))
    for rel in _walk_rs(root):
        text = _read(root, rel)
        if os.path.basename(rel) == HELPER and "fn beside(" in text:
            m = BESIDE_FN.search(text)
            if not m or not WITH_SOURCE.search(m.group(0)):
                bad.append((rel, f'S4: beside must persist with FileFailurePersistence::WithSource("{SIBLING}")'))
        if not _integration(rel) or rel in EXEMPT:
            continue
        blocks, beside = len(BLOCK.findall(text)), len(BESIDE_CONFIG.findall(text))
        if blocks > beside:
            bad.append((rel, f"S3: {blocks - beside} of {blocks} proptest! block(s) not configured by beside(n)"))
    return bad


def main(argv=None) -> int:
    argparse.ArgumentParser(prog="gov proptest_seeds").parse_args(argv or [])
    root = repo.path()
    seeds = seed_files(root)
    bad = orphans(root)
    never = unread(root)

    render.heading("gov proptest_seeds (every proptest seed file maps to an existing source and is read)")
    render.field("Seed files", str(len(seeds)))
    for seed, cands in bad:
        want = " or ".join(cands) if cands else "no source (path fits no proptest mapping)"
        render.bullet(f"{seed}: orphaned, expected {want}", mark="!")

    for path, why in never:
        render.bullet(f"{path}: never read, {why}", mark="!")

    if bad:
        render.fail(f"{len(bad)} orphaned proptest seed file(s): move the seeds to the test's new file or drop them")
    if never:
        render.fail(f"{len(never)} proptest seed rule violation(s): seeds proptest would never read")
    if bad or never:
        return 1
    render.ok("every proptest seed file maps to an existing source")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
