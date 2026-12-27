"""Stale repo paths fail loudly (RFC-0054 R7, #2822).

Two rules, shared by every site that keys on a repo path:

  - A scan path that matches nothing is an error. A literal path (no glob character) must name an existing
    file or directory; a glob must match at least one, unless the site marks it optional.
  - A generator writes only its committed output: before writing, the output's parent directory exists and
    the output is an existing file (`committed_output`), or a generator that adds files into a committed
    directory checks the directory (`committed_dir`). Neither creates a directory.
"""
from __future__ import annotations

import glob
import os
from pathlib import Path

GLOB_CHARS = frozenset("*?[")


class StaleOutput(SystemExit):
    """A generator's output path no longer names its committed file. Exits non-zero with the message."""


def is_glob(pattern: str) -> bool:
    return any(c in GLOB_CHARS for c in pattern)


def matches(root: str, pattern: str) -> bool:
    if not is_glob(pattern):
        return os.path.exists(os.path.join(root, pattern))
    return any(True for _ in glob.iglob(os.path.join(root, pattern), recursive=True))


def dead(root: str, patterns, optional=()) -> list[str]:
    """The patterns of `patterns` that match nothing under `root`; a glob in `optional` may."""
    opt = set(optional)
    return [p for p in patterns if not (is_glob(p) and p in opt) and not matches(root, p)]


def describe(pattern: str) -> str:
    return "glob matches no file" if is_glob(pattern) else "path does not exist"


def committed_output(path, generator: str) -> Path:
    """`path`, after checking it is the existing file the generator regenerates."""
    p = Path(path)
    if not p.parent.is_dir():
        raise StaleOutput(f"{generator}: output directory {p.parent} does not exist; the output path is stale "
                          f"(fix the generator's output constant, RFC-0054 R7)")
    if not p.is_file():
        raise StaleOutput(f"{generator}: output {p} is not a committed file; the output path is stale "
                          f"(fix the generator's output constant, RFC-0054 R7)")
    return p


def committed_dir(path, generator: str) -> Path:
    """`path`, after checking it is an existing directory the generator writes into."""
    p = Path(path)
    if not p.is_dir():
        raise StaleOutput(f"{generator}: output directory {p} does not exist; the output path is stale "
                          f"(fix the generator's output constant, RFC-0054 R7)")
    return p


def output(path, default, generator: str) -> Path:
    """`path`, checked as an output a caller may override: the default must be the committed file, and any
    other path needs an existing directory."""
    p = Path(path)
    if p.resolve() == Path(default).resolve():
        return committed_output(p, generator)
    committed_dir(p.parent, generator)
    return p
