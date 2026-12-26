"""The verify pass cache (#2783): a step that passed on the same inputs is not run again.

A step's key hashes everything that can change its result:

- the worktree: every tracked and untracked-not-ignored file (`git ls-files -co --exclude-standard`), plus every
  ignored `.rs` file that a Rust test walking the repo root sees (`ignored_rust_files`), by its bytes on disk
  (uncommitted edits count, no git filters applied), its file kind and executable bit, and whether git tracks
  it, minus the step's `cache_exclude` globs. A `.rs` file is never excluded. The default is the whole tree,
  so a missing exclusion means a rerun, never a skip;
- the step's command line;
- the versions of the tools it runs: for a cargo step `rustc -vV`, `cargo -vV` (under the toolchain the
  command names) and `python3 --version` (the PTY tests run Python fixtures); `cargo deny --version`;
  `actionlint -version`; this interpreter and PyYAML for a step it runs; and, for a cargo step, cargo's
  config files (`$CARGO_HOME/config{,.toml}` and `.cargo/config{,.toml}` in the root and every directory
  above it);
- the environment `verify` builds for the step (`stepenv.py`): the registry's `step_env` allowlist and the
  step's `env_extra`, minus `step_env.unkeyed`. The step sees nothing else, and the tool probes run in it;
- HEAD's commit id, for a step whose registry entry says `cache_head` (it also reads the git history).

The machine's own state is not keyed: tools behind PATH other than the probed toolchain, git's, the shell's
and the SDK's config, and whatever else a test reads at run time (an open set). It is bounded by the registry's
`cache_ttl_hours` instead: an entry that old is a miss. `--no-cache` covers a machine changed within the TTL.

A step marked `no_cache` (its inputs reach past the tree, e.g. the network) always runs. Only a pass is
stored, and only when the step's key is the same after the run as before it; an edit made and reverted
while one step runs is not seen. Entries live in `$(git rev-parse --git-common-dir)/ruse/verify-cache/`,
shared by every worktree of the clone.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time

from rusekit import repo
from rusekit.verify import stepenv

KEY_VERSION = "ruse-verify-cache/3"
MAX_AGE_S = 30 * 24 * 3600
DEFAULT_TTL_HOURS = 24


def now() -> float:
    return time.time()


def _glob_re(pattern: str) -> str:
    out, i = [], 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return "".join(out)


def matcher(patterns: list[str]):
    """A path predicate for repo-relative globs: `*` and `?` stay inside one path segment, `**` spans any."""
    if not patterns:
        return lambda _p: False
    rx = re.compile("(?:" + "|".join(_glob_re(p) for p in patterns) + r")\Z")
    return lambda p: rx.match(p) is not None


def _ls(root: str, *args: str) -> list[str] | None:
    try:
        p = subprocess.run(["git", "ls-files", "-z", *args], cwd=root, capture_output=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    if p.returncode != 0:
        return None
    return [x for x in p.stdout.decode("utf-8", "surrogateescape").split("\0") if x]


def ignored_rust_files(root: str, known: set[str]) -> list[str]:
    """`.rs` files outside `known` that apps/tui/tests/no_stray_scratch_dirs.rs reads: its walk starts at
    the root, skips every directory named `target` or starting with `.`, follows no link and reads every
    regular `.rs` file, ignored ones (dist/, diagnostic-bundle/) included."""
    out = []
    for d, dirs, files in os.walk(root):
        dirs[:] = [x for x in dirs if x != "target" and not x.startswith(".")
                   and not os.path.islink(os.path.join(d, x))]
        for f in files:
            p = os.path.join(d, f)
            rel = os.path.relpath(p, root).replace(os.sep, "/")
            if f.endswith(".rs") and rel not in known and not os.path.islink(p):
                out.append(rel)
    return out


def tree_entries(root: str) -> list[tuple[str, str]] | None:
    """(path, state) for every tracked and untracked-not-ignored file and every ignored `.rs` file a root
    walker reads, sorted; None outside a git checkout. The state names whether git tracks or ignores it,
    its kind, its executable bit and a hash of its bytes."""
    listed = _ls(root, "-t", "-c", "-o", "--exclude-standard")
    if listed is None:
        return None
    entries = {}
    for item in listed:
        tag, _, rel = item.partition(" ")
        entries[rel] = f"{'u' if tag == '?' else 't'} {_file_state(os.path.join(root, rel))}"
    for rel in ignored_rust_files(root, set(entries)):
        entries[rel] = f"i {_file_state(os.path.join(root, rel))}"
    return sorted(entries.items())


def _file_state(path: str) -> str:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return "deleted"
    if os.path.islink(path):
        return "link " + hashlib.sha256(os.readlink(path).encode("utf-8", "surrogateescape")).hexdigest()
    if not os.path.isfile(path):
        return "other"
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return ("exec " if st.st_mode & 0o111 else "file ") + h.hexdigest()


def tree_digest(entries: list[tuple[str, str]], exclude: list[str]) -> str:
    skip = matcher(exclude)
    h = hashlib.sha256()
    for rel, state in entries:
        if rel.endswith(".rs") or not skip(rel):
            h.update(f"{rel}\0{state}\n".encode("utf-8", "surrogateescape"))
    return h.hexdigest()


def probe(argv: list[str], cwd: str, env: dict[str, str]) -> str | None:
    """A tool's version output in the step's environment, None when it cannot be read (the step is then
    not cached)."""
    try:
        p = subprocess.run(argv, cwd=cwd, capture_output=True, text=True, env=env, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    return p.stdout.strip() if p.returncode == 0 and p.stdout.strip() else None


TOOL_PROBES = {"actionlint": [["actionlint", "-version"]], "cargo-deny": [["cargo", "deny", "--version"]]}


def _rust_probes(cmd: list[str]) -> list[list[str]]:
    tc = [cmd[1]] if cmd[0] == "cargo" and len(cmd) > 1 and cmd[1].startswith("+") else []
    return [["rustc", *tc, "-vV"], ["cargo", *tc, "-vV"], ["python3", "--version"]]


def _cargo_configs(root: str, env: dict[str, str]) -> list[str]:
    home = env.get("CARGO_HOME") or os.path.join(env.get("HOME") or os.path.expanduser("~"), ".cargo")
    dirs = [home]
    cur = os.path.abspath(root)
    while True:
        dirs.append(os.path.join(cur, ".cargo"))
        parent = os.path.dirname(cur)
        if parent == cur:
            break
        cur = parent
    out = []
    for d in dirs:
        for name in ("config", "config.toml"):
            p = os.path.join(d, name)
            if os.path.isfile(p):
                with open(p, "rb") as fh:
                    out.append(f"{p} {hashlib.sha256(fh.read()).hexdigest()}")
    return out


def python_version() -> str:
    try:
        import yaml
        return f"python {sys.version} pyyaml {yaml.__version__}"
    except ImportError:
        return f"python {sys.version} pyyaml absent"


def tool_versions(step: dict, root: str, run_probe, env: dict[str, str]) -> list[str] | None:
    """The versions of every tool the step runs, as `run_probe(argv, cwd)` reads them in the step's
    environment `env`; None if one cannot be read or the tool is unknown here."""
    cmd, needs = step["cmd"], step.get("needs", "python3")
    probes: list[list[str]] = []
    rust = cmd[0] == "cargo" or needs in ("cargo", "cargo-deny")
    if rust:
        probes += _rust_probes(cmd)
    if needs in TOOL_PROBES:
        probes += TOOL_PROBES[needs]
    elif needs not in ("python3", "cargo"):
        return None
    out = []
    for argv in probes:
        v = run_probe(argv, root)
        if v is None:
            return None
        out.append(f"{' '.join(argv)}: {v}")
    if cmd[0] == sys.executable:
        out.append(python_version())
    if rust:
        out += _cargo_configs(root, env)
    return out


class Keyer:
    """Computes step keys over one snapshot of the tree; a tool probe runs once per argv and environment."""

    def __init__(self, root: str, run_probe=probe, environ: dict[str, str] | None = None, head=None,
                 exec_path=stepenv.git_exec_path):
        self.root = root
        self._probe_cache: dict[tuple, str | None] = {}
        self._run_probe = run_probe
        self.environ = dict(os.environ if environ is None else environ)
        self.exec_path = exec_path(self.environ)
        self._head = head
        self.entries = tree_entries(root)
        self._stale = False

    def env(self, step: dict) -> dict[str, str]:
        """The environment the step runs in, and the only one its key sees."""
        return stepenv.build(step, self.environ, self.exec_path)

    def invalidate(self) -> None:
        """The tree may have changed (a step ran): the next key re-reads it."""
        self._stale = True

    def _cached_probe(self, argv: list[str], cwd: str, env: dict[str, str]) -> str | None:
        k = (tuple(argv), tuple(sorted(env.items())))
        if k not in self._probe_cache:
            self._probe_cache[k] = self._run_probe(argv, cwd, env)
        return self._probe_cache[k]

    def head(self) -> str | None:
        if self._head is None:
            code, out = repo._git("rev-parse", "HEAD")
            self._head = out.strip() if code == 0 and out.strip() else ""
        return self._head or None

    def key(self, step: dict) -> str | None:
        """The step's key, or None when it must run uncached."""
        if step.get("no_cache"):
            return None
        if self._stale:
            self.entries, self._stale = tree_entries(self.root), False
        if self.entries is None:
            return None
        env = self.env(step)
        tools = tool_versions(step, self.root, lambda argv, cwd: self._cached_probe(argv, cwd, env), env)
        if tools is None:
            return None
        parts = [KEY_VERSION, "cmd " + json.dumps(step["cmd"]),
                 "tree " + tree_digest(self.entries, list(step.get("cache_exclude") or [])),
                 *(f"tool {t}" for t in tools), *(f"env {e}" for e in stepenv.keyed(step, env))]
        if step.get("cache_head"):
            head = self.head()
            if head is None:
                return None
            parts.append(f"head {head}")
        return hashlib.sha256("\n".join(parts).encode("utf-8", "surrogateescape")).hexdigest()


def cache_dir() -> str | None:
    code, out = repo._git("rev-parse", "--git-common-dir")
    if code != 0 or not out.strip():
        return None
    p = out.strip()
    return os.path.join(os.path.normpath(p if os.path.isabs(p) else os.path.join(repo.ROOT, p)),
                        "ruse", "verify-cache")


def lookup(directory: str, key: str, ttl_s: float) -> dict | None:
    """The stored pass for `key`, or None. An entry `ttl_s` or more seconds old is a miss: what the key does not
    see (the machine's state) is trusted only that long. Its age is returned as `age_s`."""
    try:
        with open(os.path.join(directory, key + ".json"), encoding="utf-8") as fh:
            rec = json.load(fh)
    except (OSError, ValueError):
        return None
    if not isinstance(rec, dict) or rec.get("key") != key or rec.get("exit_code") != 0:
        return None
    stored = rec.get("stored_at")
    if not isinstance(stored, (int, float)) or isinstance(stored, bool):
        return None
    age = now() - stored
    if not 0 <= age < ttl_s:
        return None
    return dict(rec, age_s=int(age))


def store(directory: str, key: str, rec: dict) -> None:
    """Write one pass atomically (temp file + rename in the same directory), then drop stale entries."""
    if rec.get("exit_code") != 0:
        return
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix=".tmp-", suffix=".json")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(dict(rec, key=key, stored_at=int(now())), fh)
        os.replace(tmp, os.path.join(directory, key + ".json"))
    except BaseException:
        if os.path.exists(tmp):
            os.remove(tmp)
        raise
    _prune(directory)


def _prune(directory: str) -> None:
    """Drop entries past MAX_AGE_S, not past the TTL: the directory is shared by every worktree of the clone, and
    another worktree's registry may set a longer TTL; lookup enforces each one's own."""
    cutoff = now() - MAX_AGE_S
    for name in os.listdir(directory):
        p = os.path.join(directory, name)
        try:
            if os.path.getmtime(p) < cutoff:
                os.remove(p)
        except OSError:
            pass
