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
- the environment variables that can change a result (`result_env`), PATH included;
- HEAD's commit id, for a step whose registry entry says `cache_head` (it also reads the git history).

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

KEY_VERSION = "ruse-verify-cache/2"
MAX_AGE_S = 30 * 24 * 3600

# Variables that change only how fast or how verbosely a step runs, never whether it passes.
ENV_IGNORED = {"CARGO_BUILD_JOBS"}
# git exports these to every hook (captured from a real pre-push, in a main checkout and a linked worktree:
# GIT_PREFIX= and GIT_EXEC_PATH=<git --exec-path>, plus GIT_DIR in a worktree; a commit hook adds
# GIT_INDEX_FILE). The locators only find the repository, whose tree and tracked flags the key already reads;
# GIT_PREFIX is the hook's cwd prefix. GIT_EDITOR (an agent harness sets it to `true`) answers an
# interactive prompt no step opens. Keying them would split one tree's key between a hook run and a manual run.
# git also prepends its exec path to a hook's PATH and hands it `-c` settings in GIT_CONFIG_PARAMETERS; those
# are normalised, not dropped (`_normalised`).
ENV_HOOK = {"GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_EDITOR"}
ENV_IGNORED_PREFIXES = ("CARGO_TERM_",)
ENV_PREFIXES = ("RUST", "CARGO_", "CLIPPY_", "PROPTEST_", "RUSE_", "PYTHON", "LC_", "GIT_", "XDG_",
                "CC_", "CXX_", "AR_", "CFLAGS_", "CXXFLAGS_", "TARGET_", "HOST_", "PKG_CONFIG", "DYLD_")
ENV_NAMES = ("PATH", "HOME", "SHELL", "TERM", "LANG", "TMPDIR", "NO_COLOR", "COLORTERM", "TERM_PROGRAM",
             "DISPLAY", "WAYLAND_DISPLAY", "SSH_TTY", "SSH_CONNECTION",
             # What a C toolchain reads, through rustc's linker call or a cc-built dependency. macOS's
             # /usr/bin/git (an xcrun shim) hands its hooks SDKROOT, CPATH and LIBRARY_PATH; SDKROOT moves
             # rustc's link from the SDK `xcrun --sdk macosx` names to the shim's, so they stay keyed.
             "SDKROOT", "DEVELOPER_DIR", "MACOSX_DEPLOYMENT_TARGET", "CPATH", "C_INCLUDE_PATH",
             "CPLUS_INCLUDE_PATH", "OBJC_INCLUDE_PATH", "LIBRARY_PATH", "LD_LIBRARY_PATH", "CC", "CXX", "AR",
             "LD", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS")
# GIT_CONFIG_PARAMETERS entries a `git -c k=v push` hands its hook that change how git reaches a remote,
# never what a step computes (git keys: section and name are case-insensitive).
CONFIG_IGNORED = re.compile(r"(?i)(credential\..*|remote\..*\.(url|pushurl)|core\.hookspath|push\..*)\Z")
# Set per session (socket path and pid): only whether it is set reaches the code that reads it.
ENV_PRESENCE = ("TMUX",)


def git_exec_path() -> str | None:
    """The PATH git's own exec path, read with GIT_EXEC_PATH unset (git echoes that variable otherwise)."""
    env = {k: v for k, v in os.environ.items() if k != "GIT_EXEC_PATH"}
    try:
        p = subprocess.run(["git", "--exec-path"], capture_output=True, text=True, env=env, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    return p.stdout.strip() if p.returncode == 0 else None


def config_parameters(value: str) -> list[tuple[str, str]] | None:
    """GIT_CONFIG_PARAMETERS as (key, value) pairs, None when it does not parse. git writes each entry
    sq-quoted: `'key'='value'` (or the older `'key=value'`), `'` inside as `'\\''` and `!` as `'\\!'`,
    entries separated by spaces."""
    entries, cur, sep, quoted, i = [], [], None, False, 0
    while i < len(value):
        c = value[i]
        if quoted:
            if c == "'":
                quoted = False
            else:
                cur.append(c)
        elif c == "'":
            quoted = True
        elif c == "\\" and i + 1 < len(value):
            i += 1
            cur.append(value[i])
        elif c == "=" and sep is None:
            sep = len(cur)
        elif c == " ":
            if cur or sep is not None:
                entries.append(("".join(cur), sep))
            cur, sep = [], None
        else:
            return None
        i += 1
    if quoted:
        return None
    if cur or sep is not None:
        entries.append(("".join(cur), sep))
    out = []
    for text, at in entries:
        if at is None:
            key, eq, val = text.partition("=")
            if not eq:
                return None
        else:
            key, val = text[:at], text[at:]
        out.append((key, val))
    return out


def _normalised(k: str, v: str, exec_path: str | None) -> str | None:
    """The value keyed for `k`, None to leave it out. A hook's PATH starts with `exec_path`, and its
    GIT_EXEC_PATH is `exec_path`; neither changes which tools a step runs."""
    if k == "GIT_EXEC_PATH" and exec_path is not None and v == exec_path:
        return None
    if k == "PATH" and exec_path:
        parts = v.split(os.pathsep)
        while parts and parts[0].rstrip("/") == exec_path.rstrip("/"):
            parts.pop(0)
        return os.pathsep.join(parts)
    if k == "GIT_CONFIG_PARAMETERS":
        pairs = config_parameters(v)
        if pairs is None:
            return v
        kept = [p for p in pairs if not CONFIG_IGNORED.match(p[0])]
        return json.dumps(kept) if kept else None
    return v


def result_env(environ: dict[str, str] | None = None, exec_path: str | None = None) -> list[str]:
    """The result-changing variables, each normalised so a hook's env keys like a manual one; `exec_path`
    is the exec path of the git on PATH."""
    env = os.environ if environ is None else environ
    out = []
    for k in sorted(env):
        if k in ENV_IGNORED or k in ENV_HOOK or k.startswith(ENV_IGNORED_PREFIXES):
            continue
        if k in ENV_NAMES or k.startswith(ENV_PREFIXES):
            v = _normalised(k, env[k], exec_path)
            if v is not None:
                out.append(f"{k}={v}")
        elif k in ENV_PRESENCE:
            out.append(f"{k} set")
    return out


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


def probe(argv: list[str], cwd: str) -> str | None:
    """A tool's version output, None when it cannot be read (the step is then not cached)."""
    try:
        p = subprocess.run(argv, cwd=cwd, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    return p.stdout.strip() if p.returncode == 0 and p.stdout.strip() else None


TOOL_PROBES = {"actionlint": [["actionlint", "-version"]], "cargo-deny": [["cargo", "deny", "--version"]]}


def _rust_probes(cmd: list[str]) -> list[list[str]]:
    tc = [cmd[1]] if cmd[0] == "cargo" and len(cmd) > 1 and cmd[1].startswith("+") else []
    return [["rustc", *tc, "-vV"], ["cargo", *tc, "-vV"], ["python3", "--version"]]


def _cargo_configs(root: str, environ: dict[str, str]) -> list[str]:
    home = environ.get("CARGO_HOME") or os.path.join(environ.get("HOME") or os.path.expanduser("~"), ".cargo")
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


def tool_versions(step: dict, root: str, run_probe=probe, environ: dict[str, str] | None = None) -> list[str] | None:
    """The versions of every tool the step runs, None if one cannot be read or the tool is unknown here."""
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
        out += _cargo_configs(root, os.environ if environ is None else environ)
    return out


class Keyer:
    """Computes step keys over one snapshot of the tree; tool probes are run once per argv."""

    def __init__(self, root: str, run_probe=probe, environ: dict[str, str] | None = None, head=None,
                 exec_path=git_exec_path):
        self.root = root
        self._probe_cache: dict[tuple[str, ...], str | None] = {}
        self._run_probe = run_probe
        self.environ = dict(os.environ if environ is None else environ)
        self.env = result_env(self.environ, exec_path())
        self._head = head
        self.entries = tree_entries(root)
        self._stale = False

    def invalidate(self) -> None:
        """The tree may have changed (a step ran): the next key re-reads it."""
        self._stale = True

    def _cached_probe(self, argv: list[str], cwd: str) -> str | None:
        k = tuple(argv)
        if k not in self._probe_cache:
            self._probe_cache[k] = self._run_probe(argv, cwd)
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
        tools = tool_versions(step, self.root, self._cached_probe, self.environ)
        if tools is None:
            return None
        parts = [KEY_VERSION, "cmd " + json.dumps(step["cmd"]),
                 "tree " + tree_digest(self.entries, list(step.get("cache_exclude") or [])),
                 *(f"tool {t}" for t in tools), *(f"env {e}" for e in self.env)]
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


def lookup(directory: str, key: str) -> dict | None:
    try:
        with open(os.path.join(directory, key + ".json"), encoding="utf-8") as fh:
            rec = json.load(fh)
    except (OSError, ValueError):
        return None
    if not isinstance(rec, dict) or rec.get("key") != key or rec.get("exit_code") != 0:
        return None
    return rec


def store(directory: str, key: str, rec: dict) -> None:
    """Write one pass atomically (temp file + rename in the same directory), then drop stale entries."""
    if rec.get("exit_code") != 0:
        return
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix=".tmp-", suffix=".json")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(dict(rec, key=key, stored_at=int(time.time())), fh)
        os.replace(tmp, os.path.join(directory, key + ".json"))
    except BaseException:
        if os.path.exists(tmp):
            os.remove(tmp)
        raise
    _prune(directory)


def _prune(directory: str) -> None:
    cutoff = time.time() - MAX_AGE_S
    for name in os.listdir(directory):
        p = os.path.join(directory, name)
        try:
            if os.path.getmtime(p) < cutoff:
                os.remove(p)
        except OSError:
            pass
