"""Stale repo paths fail loudly (RFC-0054 R7, #2822).

Two rules, shared by every site that keys on a repo path:

  - A scan path that matches nothing is an error. A literal path (no glob character) must name an existing
    file or directory; a glob must match at least one, unless the site marks it optional.
  - A generator writes only its committed output: before writing, the output's parent directory exists and
    the output is an existing file (`committed_output`), or a generator that adds files into a committed
    directory checks the directory (`committed_dir`). Neither creates a directory.
"""
from __future__ import annotations

import functools
import glob
import os
from pathlib import Path

GLOB_CHARS = frozenset("*?[")


class StalePath(Exception):
    """A path a tool keys on matches nothing. A checker's `main` under `reports_stale` fails with it."""


class StaleOutput(SystemExit):
    """A generator's output path no longer names its committed file. Exits non-zero with the message."""


def require(path: str, owner: str) -> str:
    """`path`, after checking it exists: a loader reads it rather than treating it as empty."""
    if not os.path.exists(path):
        raise StalePath(f"{owner}: {path} does not exist; the path constant is stale (RFC-0054 R7)")
    return path


def reports_stale(main):
    """Wrap a checker's `main` so a `StalePath` fails that checker (exit 1) rather than aborting `gov check`."""
    @functools.wraps(main)
    def run(*args, **kwargs):
        try:
            return main(*args, **kwargs)
        except StalePath as e:
            from rusekit import render
            render.fail(str(e))
            return 1
    return run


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
    if not p.parent.is_dir():
        raise StaleOutput(f"{generator}: output directory {p.parent} does not exist; create the directory or "
                          f"pick another path")
    return p


def context_profile_paths(prof: dict, root: str, known) -> tuple[list[str], list[str]]:
    """(errors, warnings) for spec/context-profiles.yaml: an `always_include`, or an `include` that names a
    path, that does not exist is an error; an `include` that is neither a known ID (`known`) nor a file warns."""
    def exists(inc: str) -> bool:
        base = inc.split("#")[0]
        return (os.path.exists(os.path.normpath(os.path.join(root, "spec", base)))
                or os.path.exists(os.path.join(root, base)))
    errors, warns = [], []
    for inc in prof.get("always_include") or []:
        if not exists(inc):
            errors.append(f"context-profiles always_include '{inc}' names a path that does not exist (RFC-0054 R7)")
    for name, p in (prof.get("profiles") or {}).items():
        for inc in (p or {}).get("include") or []:
            if known(inc) or exists(inc):
                continue
            if "/" in inc or inc.split("#")[0].endswith(".md"):
                errors.append(f"context-profiles {name}: include '{inc}' names a path that does not exist "
                              f"(RFC-0054 R7)")
            else:
                warns.append(f"context-profiles {name}: include '{inc}' does not resolve to a known ID or file")
    return errors, warns
