"""The environment `verify` builds for each step (#2789).

A step sees only this environment, and the pass cache keys exactly it, so no environment variable outside the
key reaches a step (the machine's own state, which the key does not cover, is bounded by the registry's
`cache_ttl_hours`; see cache.py). It is `os.environ` filtered by the registry's `step_env.pass` allowlist
plus the step's `env_extra`:

- an entry is a name (`PATH`) or a prefix ending in `*` (`RUST*`);
- `GIT_*` never passes, whatever the lists say: git finds the repository from the working directory, and a
  hook's GIT_DIR, GIT_PREFIX or GIT_CONFIG_PARAMETERS would otherwise reach the step;
- PATH loses its leading entries equal to `git --exec-path`, which git prepends for its hooks;
- `step_env.unkeyed` names variables that pass but stay out of the key (speed and output only).
"""
from __future__ import annotations

import os
import re
import subprocess

NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\*?\Z")


def check_entries(entries, where: str) -> str | None:
    """Why a `step_env` or `env_extra` list is malformed, None when it is fine."""
    if not isinstance(entries, list) or not all(isinstance(e, str) and NAME.match(e) for e in entries):
        return f"{where} must be a list of variable names or prefixes ending in `*`"
    if any(e.startswith("GIT_") or (e.endswith("*") and "GIT_".startswith(e[:-1])) for e in entries):
        return f"{where}: GIT_* never reaches a step"
    return None


def matches(name: str, entries: list[str]) -> bool:
    return any(name.startswith(e[:-1]) if e.endswith("*") else name == e for e in entries)


def git_exec_path(environ: dict[str, str]) -> str | None:
    """The exec path of the git on PATH, read without any GIT_* (git echoes GIT_EXEC_PATH otherwise)."""
    env = {k: v for k, v in environ.items() if not k.startswith("GIT_")}
    try:
        p = subprocess.run(["git", "--exec-path"], capture_output=True, text=True, env=env, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    return p.stdout.strip() if p.returncode == 0 and p.stdout.strip() else None


def _path(value: str, exec_path: str | None) -> str:
    parts = value.split(os.pathsep)
    if exec_path:
        while parts and parts[0].rstrip("/") == exec_path.rstrip("/"):
            parts.pop(0)
    return os.pathsep.join(parts)


def build(step: dict, environ: dict[str, str], exec_path: str | None) -> dict[str, str]:
    allowed = list(step.get("env_pass") or []) + list(step.get("env_extra") or [])
    env = {}
    for k, v in environ.items():
        if k.startswith("GIT_") or not matches(k, allowed):
            continue
        env[k] = _path(v, exec_path) if k == "PATH" else v
    return env


def keyed(step: dict, env: dict[str, str]) -> list[str]:
    """The part of a built environment the cache keys: all of it but `step_env.unkeyed`."""
    unkeyed = list(step.get("env_unkeyed") or [])
    return [f"{k}={env[k]}" for k in sorted(env) if not matches(k, unkeyed)]
