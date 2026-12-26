"""The path-shaped layout rules of docs/contributing/module-layout.md (RFC-0054 R5, D-097).

`ruse docs check` runs `run()`. Each rule is checked by path alone; an error names the file and the rule:

  P1 (M1)  no `foo.rs` beside a `foo/` directory under `<crate>/src/`: a module with children is `foo/mod.rs`.
  P2 (U4)  no `*_tests.rs`, `test.rs` or `unit_tests` under `<crate>/src/`: test-only files sit under a
           `tests/` directory or are named `tests.rs`.
  P3 (R3)  `<crate>/tests/` holds only area roots `<area>.rs` with their folder `<area>/`, `support/`,
           `fixtures/` and seed files, and no `main.rs` anywhere under it.

A permanent exception is a row `| `<path>` | P<n> | <reason> |` of the doc's Exceptions table. A row that
no longer matches a violation is an error too, so the table cannot go stale. P4-P7 are not checked yet.
"""
from __future__ import annotations

import os
import re

DOC = "docs/contributing/module-layout.md"
CRATES = ("crates/core", "apps/tui")
TEST_DIRS = {"support", "fixtures"}
SEED = ".proptest-regressions"
ROW = re.compile(r"^\| `([^`]+)` \| (P\d) \|", re.M)


def _walk(root: str, top: str):
    for d, dirs, files in os.walk(os.path.join(root, top)):
        dirs.sort()
        yield os.path.relpath(d, root).replace(os.sep, "/"), sorted(dirs), sorted(files)


def violations(root: str) -> list[tuple[str, str, str]]:
    """(path, rule, message) for every file that breaks P1-P3."""
    out: list[tuple[str, str, str]] = []
    for crate in CRATES:
        src = f"{crate}/src"
        if os.path.isdir(os.path.join(root, src)):
            for d, dirs, files in _walk(root, src):
                for f in files:
                    p = f"{d}/{f}"
                    if f.endswith(".rs") and f[:-3] in dirs:
                        out.append((p, "P1", f"`{p}` beside `{d}/{f[:-3]}/`: make it `{d}/{f[:-3]}/mod.rs` (M1)"))
                    if f.endswith("_tests.rs") or f in ("test.rs", "unit_tests.rs"):
                        out.append((p, "P2", f"`{p}`: a test-only file goes under `tests/` or is `tests.rs` (U4)"))
                if os.path.basename(d) == "unit_tests":
                    out.append((d + "/", "P2", f"`{d}/`: a test hub is `tests/` (U3)"))
        tests = f"{crate}/tests"
        if not os.path.isdir(os.path.join(root, tests)):
            continue
        entries = sorted(os.listdir(os.path.join(root, tests)))
        dirs = {e for e in entries if os.path.isdir(os.path.join(root, tests, e))}
        for e in entries:
            p = f"{tests}/{e}"
            if e in dirs:
                if e not in TEST_DIRS and f"{e}.rs" not in entries:
                    out.append((p + "/", "P3", f"`{p}/` has no area root `{p}.rs`"))
            elif e.endswith(".rs"):
                if e[:-3] not in dirs:
                    out.append((p, "P3", f"`{p}` is a target with no area folder `{p[:-3]}/`"))
            elif not e.endswith(SEED):
                out.append((p, "P3", f"`{p}` is not an area root, `support/`, `fixtures/` or a seed file"))
        for d, _, files in _walk(root, tests):
            if "main.rs" in files:
                out.append((f"{d}/main.rs", "P3", f"`{d}/main.rs`: an area root is `tests/<area>.rs`"))
    return out


def check(text: str, root: str) -> tuple[list[str], list[str]]:
    rows = {(m.group(1), m.group(2)) for m in ROW.finditer(text)}
    errors = []
    found = set()
    for path, rule, msg in violations(root):
        if (path, rule) in rows:
            found.add((path, rule))
        else:
            errors.append(f"{rule}: {msg} (or add a permanent row to {DOC})")
    for path, rule in sorted(rows - found):
        errors.append(f"{DOC}: the exception row `{path}` | {rule} matches no violation; remove it")
    return errors, []


def run(root: str, write: bool = False) -> tuple[list[str], list[str]]:
    """The (errors, warnings) of the layout rules under `root`. `write` has nothing to rewrite."""
    del write
    with open(os.path.join(root, DOC), encoding="utf-8") as fh:
        return check(fh.read(), root)
