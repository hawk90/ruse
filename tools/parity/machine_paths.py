"""Machine-neutral values for the generated parity inventories (#2838).

An extractor never writes a machine-specific value. Defaults that an upstream builds from the
environment (home, temp, XDG directories, PATH, the pinned-install cache) are rewritten to
placeholders before they reach `spec/parity/inventory/`, so an inventory publishes no one's paths
and regenerates to the same bytes on every machine.

Placeholders:
  $RUSE_PARITY_CACHE  the pinned-install / upstream-source cache (`${XDG_CACHE_HOME:-~/.cache}/ruse-dev/parity`)
  $XDG_<NAME>         a set $XDG_* directory (list entries of *_DIRS that are not the XDG defaults)
  $TMPDIR             the temp directory, as given and resolved (`/var/folders/...`, `/private/var/folders/...`)
  $HOME               the home directory
  $PATH               a run of PATH entries in a list value, collapsed to one token
  $SHELL              a value that is exactly the login shell
"""
from __future__ import annotations

import os
import re
import tempfile
from collections.abc import Mapping

# System temp directories are the same on every machine; they stay literal.
SYSTEM_TMP = frozenset({"/tmp", "/var/tmp", "/private/tmp", "/private/var/tmp"})
# XDG Base Directory defaults for the *_DIRS lists: not machine-specific.
XDG_DIR_DEFAULTS = frozenset({"/usr/local/share", "/usr/share", "/etc/xdg"})

# A path matches only up to a path boundary, so `/home/al` never rewrites `/home/alice`.
_END = r"(?![^/\"'\s,:;*)\\])"


def _norm(p: str) -> str:
    return p.rstrip("/") if len(p) > 1 else p


def _forms(p: str) -> list[str]:
    """The path as given and resolved: macOS reports `/var/folders/...` and `/private/var/folders/...`."""
    out = []
    for q in (p, os.path.realpath(p)):
        q = _norm(q)
        if q not in out:
            out.append(q)
        if q.startswith("/private/") and q[len("/private"):] not in out:
            out.append(q[len("/private"):])
    return out


def substitutions(env: Mapping[str, str] | None = None, cache: str | None = None) -> list[tuple[str, str]]:
    """(literal path, placeholder) pairs, longest first so a nested path wins over its parent."""
    env = os.environ if env is None else env
    pairs: list[tuple[str, str]] = []

    def add(path: str | None, placeholder: str) -> None:
        if not path or not os.path.isabs(path) or _norm(path) == "/":
            return
        for f in _forms(path):
            if f != "/" and all(f != p for p, _ in pairs):
                pairs.append((f, placeholder))

    home = env.get("HOME")
    if cache is None:
        xdg_cache = env.get("XDG_CACHE_HOME")
        base = xdg_cache if xdg_cache and os.path.isabs(xdg_cache) else (
            os.path.join(home, ".cache") if home else None)
        cache = os.path.join(base, "ruse-dev", "parity") if base else None
    add(cache, "$RUSE_PARITY_CACHE")
    for name in sorted(k for k in env if k.startswith("XDG_")):
        if name.endswith("_DIRS"):
            for entry in env[name].split(os.pathsep):
                if _norm(entry) not in XDG_DIR_DEFAULTS:
                    add(entry, f"${name}")
        else:
            add(env[name], f"${name}")
    for tmp in (env.get("TMPDIR"), env.get("TMP"), env.get("TEMP")):
        if tmp and _norm(os.path.realpath(tmp)) not in SYSTEM_TMP and _norm(tmp) not in SYSTEM_TMP:
            add(tmp, "$TMPDIR")
    add(home, "$HOME")
    return sorted(pairs, key=lambda pr: -len(pr[0]))


def _path_entries(env: Mapping[str, str]) -> list[str]:
    seen: list[str] = []
    for e in (env.get("PATH") or "").split(os.pathsep):
        if e and os.path.isabs(e) and e not in seen:
            seen.append(e)
    return sorted(seen, key=len, reverse=True)


def neutral_str(value: str, env: Mapping[str, str] | None = None, cache: str | None = None) -> str:
    env = os.environ if env is None else env
    shell = env.get("SHELL")
    if shell and value == shell:
        return "$SHELL"
    # PATH entries: only whole list tokens (a quoted Lisp string or a `,`/`:` list element), so a
    # constant like `/usr/bin/env` elsewhere is left alone. A run of them collapses to one `$PATH`.
    for entry in _path_entries(env):
        value = re.sub(r'(?<=")' + re.escape(entry) + r'/?(?=")', "$PATH", value)
        value = re.sub(r"(?:(?<=^)|(?<=[,:]))" + re.escape(entry) + r"/?(?=$|[,:])", "$PATH", value)
    value = re.sub(r'"\$PATH"(?:\s+"\$PATH")+', '"$PATH"', value)
    value = re.sub(r"\$PATH(?:[,:]\$PATH)+", "$PATH", value)
    for path, placeholder in substitutions(env, cache):
        value = re.sub(re.escape(path) + _END, lambda _m, p=placeholder: p, value)
    return value


def neutralize(value, env: Mapping[str, str] | None = None, cache: str | None = None):
    """`value` with every machine path in every string (nested lists/dicts included) replaced."""
    if isinstance(value, str):
        return neutral_str(value, env, cache)
    if isinstance(value, list):
        return [neutralize(v, env, cache) for v in value]
    if isinstance(value, dict):
        return {k: neutralize(v, env, cache) for k, v in value.items()}
    return value


def machine_needles(env: Mapping[str, str] | None = None) -> list[str]:
    """The literal home and temp paths of this machine; none may appear in an inventory."""
    env = os.environ if env is None else env
    out: list[str] = []
    home = env.get("HOME")
    if home and _norm(home) != "/":
        out += _forms(home)
    for tmp in (env.get("TMPDIR"), tempfile.gettempdir()):
        if tmp and _norm(os.path.realpath(tmp)) not in SYSTEM_TMP and _norm(tmp) not in SYSTEM_TMP:
            out += [f for f in _forms(tmp) if f not in out]
    return out
