#!/usr/bin/env python3
"""gov stale_paths — every repo path a tool keys on names something that exists (RFC-0054 R7, #2822).

A path table whose entry stops resolving passes silently: a scan reads fewer files, an exemption stops
exempting, a gated step is skipped, a generator writes a stray file on its next run. This checker reads each
such table and FAILS on an entry that matches nothing (`rusekit.live_paths`: a literal path must exist, a glob
must match a file):

  - `spec/verification.yaml`: each step's `gate_on` and `cache_exclude`;
  - `tools/rusekit/arch/size_scan.py` `EXEMPT_FILES` and `EXEMPT_FNS`, and the files of
    `tools/rusekit/docs/check.py` `SRC_REF_ALLOW`;
  - each generator's committed output (`GENERATORS`), which the generator also checks before it writes;
  - the path constants of the checkers that skip a missing path (`KEYED`): an oracle corpus, a bench manifest,
    a seed exemption and the `:set` option sources;
  - the `generator:` header of each generated file under `spec/`.

`spec/architecture.yaml`'s scan paths are checked by `ruse arch deps` (`source_scan`), and the context-profile
includes by spec-validate. Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import glob
import importlib
import os
import re
import sys

import yaml

from rusekit import live_paths, render, repo  # noqa: E402

# (module under tools/, constant, "file" | "dir"): every generator that writes a committed path.
GENERATORS = [
    ("parity.char_classes", "OUT", "file"),
    ("parity.case_tables", "OUT", "file"),
    ("parity.pattern_oracle", "TABLE", "file"),
    ("parity.gen_ex_table", "TABLE", "file"),
    ("parity.collect_ex_lines", "CORPUS", "file"),
    ("parity.coverage", "OUT", "file"),
    ("parity.oracle", "DEFAULT_CORPUS", "file"),
    ("parity.emacs_oracle", "DEFAULT_CORPUS", "file"),
    ("parity.screen_oracle", "DEFAULT_CORPUS", "file"),
    ("parity.vttest_record", "DEFAULT_OUT", "file"),
    ("parity.extract_helix", "OUT_DIR", "dir"),
    ("parity.extract_emacs", "OUT_DIR", "dir"),
    ("parity.extract_neovim", "OUT_DIR", "dir"),
    ("gen_roadmap", "ROADMAP", "file"),
    ("rusekit.docs.module_layout", "DOC", "file"),
]
# (module under tools/, constant): a path, a collection of paths, or AXES-style dicts (their path values).
KEYED = [
    ("rusekit.gov.parity_oracle", "AXES"),
    ("rusekit.gov.perf", "MANIFESTS"),
    ("rusekit.gov.proptest_seeds", "EXEMPT"),
    ("rusekit.gov.parity_discovery", "OPT_TABLE"),
    ("rusekit.gov.parity_discovery", "OPT_KEYS"),
    ("rusekit.gov.parity_discovery", "OPT_CONSTS"),
    ("parity.collect_ex_lines", "SOURCES"),
]
GENERATOR_HEADER = re.compile(r"^#?\s*generator:\s*(\S+)", re.M)


def _rel(root: str, p) -> str:
    p = os.path.normpath(os.path.join(root, str(p)))
    return os.path.relpath(p, root).replace(os.sep, "/")


def verification(root: str, doc: dict) -> list[str]:
    out = []
    for st in doc.get("steps") or []:
        name = st.get("name")
        if st.get("gate_on") and not live_paths.matches(root, st["gate_on"]):
            out.append(f"spec/verification.yaml step {name}: gate_on `{st['gate_on']}`: path does not exist "
                       f"(the step would be skipped)")
        for g in live_paths.dead(root, st.get("cache_exclude") or []):
            out.append(f"spec/verification.yaml step {name}: cache_exclude `{g}`: {live_paths.describe(g)}")
    return out


def tables(root: str, exempt_files, exempt_fns, src_ref_allow) -> list[str]:
    out = []
    for rel in exempt_files:
        if not live_paths.matches(root, rel):
            out.append(f"tools/rusekit/arch/size_scan.py EXEMPT_FILES `{rel}`: path does not exist")
    for rel, fn in exempt_fns:
        if not live_paths.matches(root, rel):
            out.append(f"tools/rusekit/arch/size_scan.py EXEMPT_FNS `{rel}` ({fn}): path does not exist")
    for rel, ref in src_ref_allow:
        if not live_paths.matches(root, rel):
            out.append(f"tools/rusekit/docs/check.py SRC_REF_ALLOW `{rel}` (for {ref}): path does not exist")
    return out


def generators(root: str, table=GENERATORS) -> list[str]:
    out = []
    for mod, const, kind in table:
        path = getattr(importlib.import_module(mod), const)
        full = os.path.join(root, str(path))
        ok = os.path.isfile(full) if kind == "file" else os.path.isdir(full)
        if not ok:
            out.append(f"{mod.replace('.', '/')}.py {const} `{_rel(root, path)}`: the committed output "
                       f"{'file' if kind == 'file' else 'directory'} does not exist")
    return out


def _paths(value) -> list[str]:
    if isinstance(value, str):
        return [value]
    if isinstance(value, dict):
        return [v for v in value.values() if isinstance(v, str) and "/" in v]
    return [p for v in value for p in _paths(v)]


def keyed(root: str, table=KEYED) -> list[str]:
    out = []
    for mod, const in table:
        for p in _paths(getattr(importlib.import_module(mod), const)):
            if not live_paths.matches(root, p):
                out.append(f"{mod.replace('.', '/')}.py {const} `{p}`: {live_paths.describe(p)}")
    return out


def generator_headers(root: str) -> list[str]:
    out = []
    for path in sorted(glob.glob(os.path.join(root, "spec", "**", "*.yaml"), recursive=True)):
        with open(path, encoding="utf-8") as fh:
            head = fh.read(2048)
        m = GENERATOR_HEADER.search(head)
        if m and m.group(1).startswith("tools/") and not live_paths.matches(root, m.group(1)):
            out.append(f"{_rel(root, path)}: generator `{m.group(1)}`: path does not exist")
    return out


def run(root: str) -> list[str]:
    from rusekit.arch import size_scan
    from rusekit.docs import check as docs_check
    with open(os.path.join(root, "spec", "verification.yaml"), encoding="utf-8") as fh:
        doc = yaml.safe_load(fh) or {}
    return (verification(root, doc)
            + tables(root, size_scan.EXEMPT_FILES, size_scan.EXEMPT_FNS, docs_check.SRC_REF_ALLOW)
            + generators(root) + keyed(root) + generator_headers(root))


def main(argv: list[str]) -> int:
    argparse.ArgumentParser(prog="ruse gov stale_paths").parse_args(argv)
    tools = os.path.join(repo.ROOT, "tools")
    if tools not in sys.path:
        sys.path.append(tools)
    errors = run(repo.ROOT)
    render.heading("gov stale_paths (RFC-0054 R7)")
    for e in errors:
        render.fail(e)
    print()
    if errors:
        render.fail(f"gov stale_paths: FAIL ({len(errors)} path(s) that match nothing)")
        return 1
    render.ok("gov stale_paths: PASS (every keyed path and generator output exists)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
