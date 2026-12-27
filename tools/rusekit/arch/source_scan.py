"""Source scan for the module-level rules of spec/architecture.yaml (ARCH-FORBID-001, CON-TXN-ONLY-MUTATION).

The crate graph (`cargo metadata`) cannot see edges inside a crate, so these rules read the Rust source:

  - `forbidden_module_edges[*].scan` — files matching `paths` must not name anything matching a `forbid`
    pattern (an import of the forbidden module, or one of its types).
  - `txn_only_mutation` — the Document mutators (building a `Transaction`, the `*_tracked` apply/undo
    family) appear only in the files `allow` lists, so every edit goes through the transaction path that
    carries the view's marks and records the change (#691: Ex mutators that bypassed it corrupted files).

Comments and string/char literals are blanked first (prose that names a pattern is not a use), and test
code is skipped: files named `tests.rs` or `*_tests.rs`, files under a `src/**/tests/` hub (RFC-0054 U4), and every item under a `cfg` that implies `test`
(`#[cfg(test)]`, `#[cfg(all(test, unix))]`, a test-only field or statement; RFC-0049 slice 0b). The scan is a
direct-use check, line-based after blanking; it does not follow a use through another module.

`folder_tally` is a measurement, not a rule (RFC-0054 R4.1): the strongly connected components of the graph
of non-test `crate::<folder>` edges between the top-level folders of each crate's `src/`.
"""
from __future__ import annotations

import fnmatch
import glob
import os
import re
import tomllib

from rusekit import live_paths, repo
from rusekit.arch import rust_attrs
from rusekit.gov.rust_discipline import strip_comments_strings

_TEST_FILE = re.compile(r"(^|/)(tests|[a-z_]+_tests)\.rs$|(^|/)src/(?:[^/]+/)*tests/")


def blank_test_items(code: str) -> str:
    """Blank all test-only code (`rust_attrs.test_spans`: an item, field, variant or statement under
    `#[cfg(test)]`, `#[cfg(all(test, unix))]` and the like, or an inner `#![cfg(test)]`'s scope), keeping
    line numbers. `code` has its comments and literals blanked already."""
    out = list(code)
    for start, end in rust_attrs.test_spans(code):
        for k in range(start, min(end, len(code))):
            if out[k] != "\n":
                out[k] = " "
    return "".join(out)


def _files(patterns: list[str]) -> list[str]:
    found: set[str] = set()
    for p in patterns:
        for path in glob.glob(os.path.join(repo.ROOT, p), recursive=True):
            if os.path.isfile(path):
                found.add(os.path.relpath(path, repo.ROOT).replace(os.sep, "/"))
    return sorted(f for f in found if not _TEST_FILE.search(f))


def _code(rel: str) -> str:
    src = open(os.path.join(repo.ROOT, rel), encoding="utf-8").read()
    return blank_test_items(strip_comments_strings(src))


def scan(paths: list[str], forbid: list[str], allow: list[str] | None = None) -> list[tuple[str, int, str]]:
    """`(file, line, pattern)` for every use of a `forbid` pattern in non-test code of `paths`, outside
    the files `allow` matches."""
    pats = [re.compile(p) for p in forbid]
    hits: list[tuple[str, int, str]] = []
    for rel in _files(paths):
        if any(fnmatch.fnmatch(rel, a) for a in (allow or [])):
            continue
        for ln, line in enumerate(_code(rel).splitlines(), 1):
            for p in pats:
                if p.search(line):
                    hits.append((rel, ln, p.pattern))
    return hits


def dead_paths(entry: str, block: dict) -> list[str]:
    """An error per `paths` or `allow` pattern of `block` that matches no file, naming `entry`. A glob
    listed in `block["optional"]` may match nothing (RFC-0054 R7)."""
    out = []
    for key in ("paths", "allow"):
        for p in live_paths.dead(repo.ROOT, block.get(key) or [], block.get("optional") or []):
            out.append(f"{entry}: {key} entry `{p}`: {live_paths.describe(p)} (spec/architecture.yaml)")
    return out


def check(arch: dict) -> tuple[list[str], list[str]]:
    """Run every source rule `arch` (spec/architecture.yaml) declares. Returns `(errors, notes)`; a rule
    with no `scan` block is reported as not source-checked rather than passing silently, and a scan or
    allow path that matches nothing is an error."""
    errors: list[str] = []
    notes: list[str] = []
    for e in arch.get("forbidden_module_edges") or []:
        name = f"{e.get('from')} → {e.get('to')}"
        sc = e.get("scan")
        if not sc:
            notes.append(f"forbidden edge {name}: no scan declared (not source-checked)")
            continue
        errors += dead_paths(f"forbidden edge {name}", sc)
        hits = scan(sc.get("paths") or [], sc.get("forbid") or [], sc.get("allow"))
        for rel, ln, pat in hits:
            errors.append(f"forbidden edge {name}: {rel}:{ln} matches `{pat}` ({e.get('reason', '')})")
        notes.append(f"forbidden edge {name}: {len(_files(sc.get('paths') or []))} files scanned")
    t = arch.get("txn_only_mutation")
    if t:
        errors += dead_paths("txn_only_mutation", t)
        hits = scan(t.get("paths") or [], t.get("forbid") or [], t.get("allow"))
        for rel, ln, pat in hits:
            errors.append(f"direct document mutation: {rel}:{ln} matches `{pat}` — edits go through "
                          f"{', '.join(t.get('allow') or [])} (CON-TXN-ONLY-MUTATION, #691)")
        notes.append(f"txn-only mutation: {len(_files(t.get('paths') or []))} files scanned")
    return errors, notes


_CRATE_PATH = re.compile(r"\bcrate::([a-z_][a-z0-9_]*)")
_CRATE_GROUP = re.compile(r"\bcrate::\{")


def _crate_names(code: str) -> set[str]:
    """The first segments of every `crate::` path, grouped `crate::{a, b::c}` lists included."""
    names = set(_CRATE_PATH.findall(code))
    for m in _CRATE_GROUP.finditer(code):
        close = rust_attrs._close(code, m.end() - 1, "{", "}")
        depth = 0
        for t in re.finditer(r"[{}]|[A-Za-z_]\w*(?=\s*(?:::|,|\}|$|\s+as\b))", code[m.end():close]):
            if t.group(0) == "{":
                depth += 1
            elif t.group(0) == "}":
                depth -= 1
            elif depth == 0:
                names.add(t.group(0))
    return names


def folder_graph(src: str, root: str = repo.ROOT) -> tuple[set[str], dict[str, set[str]]]:
    """(the top-level folders of `src`, folder -> the folders its non-test code names by `crate::`)."""
    base = os.path.join(root, src)
    folders = {e for e in os.listdir(base) if os.path.isdir(os.path.join(base, e))}
    edges: dict[str, set[str]] = {f: set() for f in folders}
    for d, _, files in os.walk(base):
        for f in files:
            rel = os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/")
            top = os.path.relpath(os.path.join(d, f), base).replace(os.sep, "/").split("/")[0]
            if not f.endswith(".rs") or top not in folders or _TEST_FILE.search(rel):
                continue
            with open(os.path.join(d, f), encoding="utf-8") as fh:
                code = blank_test_items(strip_comments_strings(fh.read()))
            edges[top] |= (_crate_names(code) & folders) - {top}
    return folders, edges


def sccs(nodes: set[str], edges: dict[str, set[str]]) -> list[list[str]]:
    """The strongly connected components of a graph (Tarjan), each sorted, largest first."""
    index: dict[str, int] = {}
    low: dict[str, int] = {}
    stack: list[str] = []
    out: list[list[str]] = []

    def visit(v: str) -> None:
        index[v] = low[v] = len(index)
        stack.append(v)
        for w in sorted(edges.get(v, ())):
            if w not in index:
                visit(w)
                low[v] = min(low[v], low[w])
            elif w in stack:
                low[v] = min(low[v], index[w])
        if low[v] == index[v]:
            comp = []
            while True:
                w = stack.pop()
                comp.append(w)
                if w == v:
                    break
            out.append(sorted(comp))

    for v in sorted(nodes):
        if v not in index:
            visit(v)
    return sorted(out, key=lambda c: (-len(c), c))


def workspace_crates(root: str = repo.ROOT) -> tuple[str, ...]:
    """The member crates of the root `Cargo.toml` workspace (its `members` globs, less `exclude`), sorted."""
    path = os.path.join(root, "Cargo.toml")
    if not os.path.isfile(path):
        return ()
    with open(path, "rb") as fh:
        ws = tomllib.load(fh).get("workspace") or {}
    excluded = {e.rstrip("/") for e in ws.get("exclude") or []}
    found = set()
    for pattern in ws.get("members") or []:
        for d in glob.glob(os.path.join(root, pattern)):
            rel = os.path.relpath(d, root).replace(os.sep, "/")
            if rel not in excluded and os.path.isfile(os.path.join(d, "Cargo.toml")):
                found.add(rel)
    return tuple(sorted(found))


def folder_tally(root: str = repo.ROOT) -> list[str]:
    """One line per crate: its largest folder cycle, with its size and edge count, and the folders outside."""
    lines = []
    for crate in workspace_crates(root):
        src = f"{crate}/src"
        if not os.path.isdir(os.path.join(root, src)):
            continue
        folders, edges = folder_graph(src, root)
        comps = [c for c in sccs(folders, edges) if len(c) > 1]
        if not comps:
            lines.append(f"{src}: no folder cycle among {len(folders)} folders")
            continue
        big = set(comps[0])
        n = sum(len(edges[f] & big) for f in big)
        rest = sorted(folders - big)
        lines.append(f"{src}: folder cycle of {len(big)} of {len(folders)} folders, {n} edges "
                     f"({', '.join(sorted(big))}); outside it: {', '.join(rest) or 'none'}")
    return lines
