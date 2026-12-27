#!/usr/bin/env python3
"""Collect the Ex lines the repo's tests and oracle fixtures type, for the DT-2 differential of RFC-0033
(§ 7.1, slice 1b): `apps/tui/src/input/ex/dt2_lines.txt`, one line per line, read by
`input/ex/bar_split_tests.rs`, which splits each line the old way and the new way and compares the parses.

Sources:
- the string arguments of `parse_ex("…")` and `split_bar("…")` / `next_command("…")` calls in apps/tui;
- every `:…<CR>` run in a string literal of apps/tui's tests (the keys `Headless::keys` types);
- every `:…<CR>` run in the nvim oracle fixture inputs (tools/parity/fixtures/nvim/*.jsonl);
- the probe lines of RFC-0033 § 1 and § 1.2.

  python3 tools/parity/collect_ex_lines.py           # rewrite the corpus file
  python3 tools/parity/collect_ex_lines.py --check   # exit 1 when a collected line is missing from it
"""
from __future__ import annotations

import argparse
import glob
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from rusekit import live_paths, render, repo  # noqa: E402

CORPUS = "apps/tui/src/input/ex/dt2_lines.txt"
SOURCES = "apps/tui/**/*.rs"

# RFC-0033 § 1 / § 1.2 probe lines (the divergences slice 1b fixes and the ones it must not change).
RFC_PROBES = [
    "wr", "clos", "ju", "bu 2", "su/a/b/", "sig", "sign", "sig list", "sign list", "ca", "d a 2", "y a 2",
    "j 3", "> 2", "2put!", "s/a/b/ 2", "s/a/b/r", "s/x/b/e", "s/a/b/p", "s/a/b/#", "s/a/b/&", "sort x",
    "!!", "3", "$", "2p", "2nu", "2l", "2#", "=", "z", "retab", "terminal echo a|cat", "sort /a|b/",
    "\"x", "2d|\"x", "2y \"|put", "2d|", "2|", "|", "2|d", "silent! foo|2d", "foo|2d", "2foo",
    "keepj", "keepj|d", "d\\|d", "d|d", "s/a/b/|d", "s/a/b/ | s/b/c/", "s/a/n/|normal x", "g/b/d|$d",
    "normal x|x", "sort|d", "2,3y|put", "s/b/x/|", "=|d", "sor!|d", "mark a|'ad", "2ka|'ad",
    "2,3co0|d", "j|j", "%s/./&&/|%s/^/-/", "%d|put", "filt /b/ %p|d", "noh|2d", "2d \"x",
    "2,3!sort|uniq", "r !ls|wc", "w !cat|x", "&&|d", "~|d", "smagic/a/b/|d", "sil normal x|y",
    "put =\\\"a\\\"", "put \"a", "s/a/b/c|$d", "2,1d|3d", "g/x/s/x/y/|s/y/z/", "2d|normal x|3d",
    "set ts=8|set sw=4|:set noet", "@\"", "trace save|d", "fmt|d",
]

STRING = re.compile(r'"((?:[^"\\\n]|\\.)*)"')
CALL = re.compile(r'\b(?:parse_ex|split_bar|next_command)\("((?:[^"\\\n]|\\.)*)"')
EX_RUN = re.compile(r":([^:<]*(?:<(?!CR>)[^:<]*)*)<CR>")


def _unescape(s: str) -> str:
    out, i = [], 0
    while i < len(s):
        c = s[i]
        if c == "\\" and i + 1 < len(s):
            n = s[i + 1]
            out.append({"n": "\n", "t": "\t", "\\": "\\", '"': '"', "'": "'", "0": "\0"}.get(n, n))
            i += 2
        else:
            out.append(c)
            i += 1
    return "".join(out)


def _keep(line: str) -> bool:
    return bool(line.strip()) and not any(ord(c) < 32 and c != "\t" for c in line)


def collect(root: str | None = None) -> list[str]:
    """Every Ex line the sources above type, sorted and unique."""
    root = root or repo.path()
    lines: set[str] = set()
    for path in glob.glob(os.path.join(root, SOURCES), recursive=True):
        src = open(path, encoding="utf-8").read()
        for m in CALL.finditer(src):
            lines.add(_unescape(m.group(1)))
        if "/tests/" in path or path.endswith("_tests.rs") or path.endswith("/tests.rs"):
            for m in STRING.finditer(src):
                for run in EX_RUN.finditer(_unescape(m.group(1))):
                    lines.add(run.group(1))
    for path in glob.glob(os.path.join(root, "tools/parity/fixtures/nvim/*.jsonl")):
        for raw in open(path, encoding="utf-8"):
            raw = raw.strip()
            if not raw or raw.startswith("#"):
                continue
            keys = json.loads(raw).get("keys") or ""
            for run in EX_RUN.finditer(keys):
                lines.add(run.group(1))
    lines.update(RFC_PROBES)
    return sorted(line for line in lines if _keep(line))


def missing(root: str | None = None) -> list[str]:
    """Collected lines that the committed corpus does not hold."""
    path = os.path.join(root or repo.path(), CORPUS)
    have = set(open(path, encoding="utf-8").read().split("\n")) if os.path.isfile(path) else set()
    return [line for line in collect(root) if line not in have]


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="parity collect_ex_lines")
    ap.add_argument("--check", action="store_true", help="exit 1 if a collected line is missing")
    args = ap.parse_args(argv if argv is not None else sys.argv[1:])
    if args.check:
        gone = missing()
        if gone:
            render.fail(f"{len(gone)} Ex line(s) missing from {CORPUS} — run: "
                        f"python3 tools/parity/collect_ex_lines.py")
            return 1
        render.ok(f"{CORPUS} holds every collected Ex line")
        return 0
    lines = collect()
    with open(live_paths.committed_output(repo.path(CORPUS), "collect_ex_lines"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")
    render.ok(f"wrote {CORPUS} ({len(lines)} lines)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
