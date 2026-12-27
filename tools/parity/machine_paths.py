"""Machine-neutral values for the generated parity inventories (#2838).

An extractor never writes a machine-specific value. Two layers keep it so:

1. `probe_env()` — the upstream binary runs under a fixed environment (a scratch HOME and TMPDIR, no
   `XDG_*`, `SHELL=/bin/sh`, a minimal PATH, `LANG=C.UTF-8` and no caller `LC_*`), so a default or
   a loaded feature the upstream derives from the environment does not depend on who ran the
   extractor, in which language environment, or from which terminal.
2. `Neutralizer` — the safety net: every literal machine path left in a value (the scratch dirs, the
   binary's install prefix, the pin cache, PATH entries, any set XDG dir) becomes a placeholder.

Placeholders:
  $NVIM_PREFIX / $EMACS_PREFIX  the probed binary's install prefix (`dirname(dirname(realpath(binary)))`)
  $RUSE_PARITY_CACHE            the pin / upstream-source cache (`${XDG_CACHE_HOME:-~/.cache}/ruse-dev/parity`)
  $XDG_<NAME>                   a set $XDG_* directory (list entries of *_DIRS that are not the XDG defaults)
  $TMPDIR                       the temp directory, as given and resolved (`/var/folders/...`, `/private/var/...`)
  $HOME                         the home directory
  $PATH                         a run of PATH entries in a list value, collapsed to one token
  $SHELL                        a shell option's default that is exactly the shell (SHELL_OPTIONS only)
"""
from __future__ import annotations

import contextlib
import os
import re
import shutil
import tempfile
from collections.abc import Mapping, Sequence

# System temp directories are the same on every machine; they stay literal.
SYSTEM_TMP = frozenset({"/tmp", "/var/tmp", "/private/tmp", "/private/var/tmp"})
# XDG Base Directory defaults for the *_DIRS lists: not machine-specific.
XDG_DIR_DEFAULTS = frozenset({"/usr/local/share", "/usr/share", "/etc/xdg"})
PROBE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
PROBE_SHELL = "/bin/sh"
# The probe's locale is fixed, never the caller's: Emacs loads language support (korea-util under a
# Korean locale) and renders curved quotes (not under `C`) by it. C.UTF-8 exists on macOS and glibc.
PROBE_LANG = "C.UTF-8"
# The options whose default an upstream takes from $SHELL; only these are rewritten to `$SHELL`.
SHELL_OPTIONS = frozenset({"shell", "shell-file-name", "explicit-shell-file-name"})

# A path matches only between path boundaries: `/home/al` never rewrites `/home/alice` or `/mnt/home/al`.
LEFT = r"(?<![^\s\"',:;=(\[{<|])"
RIGHT = r"(?![^/\s\"',:;*)\]}|>\\])"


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


def _is_system_tmp(p: str) -> bool:
    return _norm(p) in SYSTEM_TMP or _norm(os.path.realpath(p)) in SYSTEM_TMP


def install_prefix(binary: str) -> str | None:
    """`dirname(dirname(realpath(binary)))`, the binary looked up on PATH when it is a bare name."""
    found = binary if os.path.isabs(binary) else shutil.which(binary)
    if not found:
        return None
    prefix = os.path.dirname(os.path.dirname(os.path.realpath(found)))
    # A system prefix (`/usr`, `/`) is shared by every machine and would rewrite unrelated paths.
    return prefix if prefix not in ("/", "/usr", "/usr/local") else None


def default_cache(env: Mapping[str, str] | None = None) -> str | None:
    env = os.environ if env is None else env
    xdg = env.get("XDG_CACHE_HOME")
    home = env.get("HOME")
    base = xdg if xdg and os.path.isabs(xdg) else (os.path.join(home, ".cache") if home else None)
    return os.path.join(base, "ruse-dev", "parity") if base else None


def probe_env(scratch: str, env: Mapping[str, str] | None = None) -> dict[str, str]:
    """The fixed environment an upstream probe runs under; `scratch` is a fresh directory."""
    env = os.environ if env is None else env
    home, tmp = os.path.join(scratch, "home"), os.path.join(scratch, "tmp")
    os.makedirs(home, exist_ok=True)
    os.makedirs(tmp, exist_ok=True)
    return {"HOME": home, "TMPDIR": tmp + "/", "PATH": PROBE_PATH, "SHELL": PROBE_SHELL, "LANG": PROBE_LANG,
            "USER": "ruse", "LOGNAME": "ruse"}


class Neutralizer:
    """Rewrites machine paths to placeholders. The substitutions are computed once, at construction."""

    def __init__(self, env: Mapping[str, str] | None = None, cache: str | None = None,
                 prefixes: Sequence[tuple[str | None, str]] = (), then: "Neutralizer | None" = None):
        env = os.environ if env is None else env
        self.then = then
        self.shell = env.get("SHELL")
        pairs: list[tuple[str | None, str]] = []

        def add(path: str | None, placeholder: str) -> None:
            pairs.append((path, placeholder))

        for path, placeholder in prefixes:
            add(path, placeholder)
        add(cache if cache is not None else default_cache(env), "$RUSE_PARITY_CACHE")
        for name in sorted(k for k in env if k.startswith("XDG_")):
            if name.endswith("_DIRS"):
                for entry in env[name].split(os.pathsep):
                    if _norm(entry) not in XDG_DIR_DEFAULTS:
                        add(entry, f"${name}")
            else:
                add(env[name], f"${name}")
        for tmp in (env.get("TMPDIR"), env.get("TMP"), env.get("TEMP")):
            if tmp and not _is_system_tmp(tmp):
                add(tmp, "$TMPDIR")
        add(env.get("HOME"), "$HOME")
        self.pairs: list[tuple[str, str]] = []
        self.extend(pairs)

        entries: list[str] = []
        for e in (env.get("PATH") or "").split(os.pathsep):
            if e and os.path.isabs(e) and e not in entries:
                entries.append(e)
        # PATH entries: only whole list tokens (a quoted Lisp string or a `,`/`:` list element), so a
        # constant like `/usr/bin/env` is left alone. A run of them collapses to one `$PATH`.
        self._path_tokens = []
        for e in sorted(entries, key=len, reverse=True):
            self._path_tokens.append(re.compile(r'(?<=")' + re.escape(e) + r'/?(?=")'))
            self._path_tokens.append(re.compile(r"(?:(?<=^)|(?<=[,:]))" + re.escape(e) + r"/?(?=$|[,:])"))

    def extend(self, pairs: Sequence[tuple[str | None, str]]) -> None:
        """Add (path, placeholder) pairs, e.g. a directory only the probe itself reports."""
        for path, placeholder in pairs:
            if not path or not os.path.isabs(path) or _norm(path) == "/":
                continue
            for f in _forms(path):
                if f != "/" and all(f != p for p, _ in self.pairs):
                    self.pairs.append((f, placeholder))
        self.pairs.sort(key=lambda pr: -len(pr[0]))
        self._paths = [(re.compile(LEFT + re.escape(p) + RIGHT), ph) for p, ph in self.pairs]

    def text(self, value: str) -> str:
        for rx in self._path_tokens:
            value = rx.sub("$PATH", value)
        value = re.sub(r'"\$PATH"(?:\s+"\$PATH")+', '"$PATH"', value)
        value = re.sub(r"\$PATH(?:[,:]\$PATH)+", "$PATH", value)
        for rx, placeholder in self._paths:
            value = rx.sub(lambda _m, p=placeholder: p, value)
        return self.then.text(value) if self.then is not None else value

    def __call__(self, value):
        """`value` with every machine path in every string (nested lists/dicts included) replaced."""
        if isinstance(value, str):
            return self.text(value)
        if isinstance(value, list):
            return [self(v) for v in value]
        if isinstance(value, dict):
            out = {k: self(v) for k, v in value.items()}
            if (value.get("option") in SHELL_OPTIONS or value.get("name") in SHELL_OPTIONS) \
                    and value.get("default") in self._shells():
                out["default"] = "$SHELL"
            return out
        return value

    def _shells(self) -> set[str]:
        own = {self.shell} if self.shell else set()
        return own | (self.then._shells() if self.then is not None else set())


def neutralize(value, env: Mapping[str, str] | None = None, cache: str | None = None,
               prefixes: Sequence[tuple[str | None, str]] = ()):
    return Neutralizer(env, cache, prefixes)(value)


@contextlib.contextmanager
def fixed_probe(binary: str, placeholder: str):
    """`(argv0, env, neutralizer)` for one upstream probe: the binary resolved on the caller's PATH, the
    fixed `probe_env()` in a scratch directory, and a Neutralizer that rewrites the scratch dirs, the
    binary's install prefix (to `placeholder`) and the pin cache, then this machine's own paths."""
    argv0 = shutil.which(binary) or binary
    prefix = install_prefix(argv0)
    with tempfile.TemporaryDirectory(prefix="ruse-probe-") as scratch:
        env = probe_env(scratch)
        yield argv0, env, Neutralizer(env, cache=default_cache(), prefixes=[(prefix, placeholder)],
                                      then=Neutralizer())


def machine_needles(env: Mapping[str, str] | None = None) -> list[str]:
    """The literal home and temp paths of this machine; none may appear in an inventory."""
    env = os.environ if env is None else env
    out: list[str] = []
    home = env.get("HOME")
    if home and _norm(home) != "/":
        out += _forms(home)
    for tmp in (env.get("TMPDIR"), tempfile.gettempdir()):
        if tmp and not _is_system_tmp(tmp):
            out += [f for f in _forms(tmp) if f not in out]
    return out


def contains_path(line: str, needle: str) -> bool:
    """`needle` occurs in `line` between path boundaries (the same rule the Neutralizer applies)."""
    return re.search(LEFT + re.escape(needle) + RIGHT, line) is not None
