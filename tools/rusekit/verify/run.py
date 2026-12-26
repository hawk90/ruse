"""verify — run only the checks the diff needs, and record real evidence.

`--changed` picks steps from the changed-file scope; `--full` runs everything applicable.
A model's "tests passed" claim is not evidence (ai-assisted-development.md) — so every step
here records its actual command, exit code and duration into $(git rev-parse --git-path ruse/work)/<id>/evidence.json,
which `pr check` and `pr render` consume.

A step that passed on the same inputs is not run again (#2783, `cache.py` defines the key): it prints
`cached (passed at <commit>, <age> ago)` and its evidence record says `"cached": true` with the duration of the
run that passed and its age (`cached_age_s`). A pass older than the registry's `cache_ttl_hours` is not reused. `--no-cache` runs every step; `--list` shows which would be cached. CI does not use the cache.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time

from rusekit import repo, render  # noqa: E402
from rusekit.verify import cache, stepenv

# Steps come from the ONE registry (spec/verification.yaml) so verify, lefthook and CI cannot drift.
#   scope: "spec_docs" | "rust"  · needs: tool that must exist · heavy: excluded from --changed
#   gate_on: a file that must exist or the step is skipped.  "python3" in cmd → this interpreter.
#   cache_exclude / cache_head / no_cache: the pass cache's inputs (cache.py).
#   env_extra: variables this step gets beyond the registry's `step_env` (stepenv.py).
REGISTRY = "spec/verification.yaml"


class RegistryError(Exception):
    """spec/verification.yaml is missing, unreadable or malformed. verify then FAILS: falling back to a
    subset would report a pass for steps it never ran (#888)."""


def _load_steps(path: str | None = None) -> list[dict]:
    py = sys.executable
    path = path or repo.path(REGISTRY)
    try:
        import yaml
    except ImportError as e:
        raise RegistryError(f"PyYAML is required to read {REGISTRY} (`pip install pyyaml`)") from e
    try:
        with open(path, encoding="utf-8") as fh:
            data = yaml.safe_load(fh) or {}
    except (OSError, yaml.YAMLError) as e:
        raise RegistryError(f"cannot read {REGISTRY}: {e}") from e
    raw = data.get("steps") if isinstance(data, dict) else None
    if not isinstance(raw, list) or not raw:
        raise RegistryError(f"{REGISTRY} has no `steps:` list")
    env_pass, env_unkeyed = _step_env(data.get("step_env"))
    ttl = data.get("cache_ttl_hours", cache.DEFAULT_TTL_HOURS)
    if isinstance(ttl, bool) or not isinstance(ttl, (int, float)) or not 0 < ttl <= cache.MAX_AGE_S / 3600:
        raise RegistryError(f"{REGISTRY} cache_ttl_hours must be a number of hours above 0 and at most "
                            f"{cache.MAX_AGE_S // 3600}")
    steps = []
    for i, s in enumerate(raw):
        if not isinstance(s, dict) or not s.get("name") or not isinstance(s.get("cmd"), list) or not s["cmd"]:
            raise RegistryError(f"{REGISTRY} step #{i + 1} needs a `name` and a non-empty `cmd` list: {s!r}")
        scope = s.get("scope", "spec_docs")
        if scope not in SCOPES:
            raise RegistryError(f"{REGISTRY} step {s['name']}: scope must be one of {sorted(SCOPES)}")
        _check_cache_fields(s)
        why = stepenv.check_entries(s.get("env_extra") or [], f"{REGISTRY} step {s['name']}: env_extra")
        if why:
            raise RegistryError(why)
        steps.append({"name": s["name"], "scope": scope,
                      "needs": s.get("needs", "python3"), "heavy": bool(s.get("heavy")),
                      "gate_on": s.get("gate_on"),
                      "cache_exclude": list(s.get("cache_exclude") or []),
                      "cache_head": s.get("cache_head"), "no_cache": s.get("no_cache"),
                      "env_pass": env_pass, "env_unkeyed": env_unkeyed, "cache_ttl_s": ttl * 3600,
                      "env_extra": list(s.get("env_extra") or []),
                      "cmd": [py if c == "python3" else c for c in s["cmd"]]})
    return steps


def _step_env(spec) -> tuple[list[str], list[str]]:
    """The registry's `step_env`: what every step gets, and what of that its key leaves out."""
    if not isinstance(spec, dict) or not spec.get("pass") or set(spec) - {"pass", "unkeyed"}:
        raise RegistryError(f"{REGISTRY} needs a `step_env:` with a `pass:` list (and optionally `unkeyed:`)")
    for field in ("pass", "unkeyed"):
        why = stepenv.check_entries(spec.get(field) or [], f"{REGISTRY} step_env.{field}")
        if why:
            raise RegistryError(why)
    stray = [e for e in spec.get("unkeyed") or [] if e not in spec["pass"]
             and not stepenv.matches(e.rstrip("*"), spec["pass"])]
    if stray:
        raise RegistryError(f"{REGISTRY} step_env.unkeyed names what `pass` does not: {stray}")
    return list(spec["pass"]), list(spec.get("unkeyed") or [])


def _check_cache_fields(s: dict) -> None:
    where = f"{REGISTRY} step {s['name']}"
    ex = s.get("cache_exclude")
    if ex is not None and (not isinstance(ex, list) or not all(
            isinstance(p, str) and p.strip() and not p.startswith(("/", "!")) for p in ex)):
        raise RegistryError(f"{where}: cache_exclude must be a list of repo-relative globs")
    for field in ("cache_head", "no_cache"):
        v = s.get(field)
        if v is not None and not (isinstance(v, str) and v.strip()):
            raise RegistryError(f"{where}: {field} must be a non-empty reason")
    if s.get("no_cache") and (ex or s.get("cache_head")):
        raise RegistryError(f"{where}: a no_cache step takes no other cache field")


SCOPES = {"spec_docs", "rust"}

# tools the change-kinds policy names but whose implementation is not built yet.
NOT_YET = {"public-api-diff", "protocol-compat"}

# Paths outside crates/apps/tools that still change what the Rust build, lint or tests do.
RUST_CONFIG = ("Cargo.toml", "Cargo.lock", "clippy.toml", "rustfmt.toml", ".rustfmt.toml",
               "rust-toolchain.toml", "rust-toolchain")
RUST_DIRS = ("crates/", "apps/", "tools/", "tests/", "fuzz/", ".cargo/")


def _scope(files: list[str], full: bool) -> set[str]:
    """The scopes a diff needs. Fail safe (#888): a file no rule recognises selects every scope."""
    if full:
        return set(SCOPES)
    s: set[str] = set()
    for f in files:
        hit = False
        # tools/ is in both scopes: the tools-tests step (spec_docs) tests the tools themselves.
        if f.startswith(("spec/", "docs/", "tools/")) or f.endswith((".md", ".yaml", ".yml")):
            s.add("spec_docs")
            hit = True
        if f.startswith(RUST_DIRS) or f.endswith(".rs") or f.rsplit("/", 1)[-1] in RUST_CONFIG:
            s.add("rust")
            hit = True
        if not hit:
            s |= SCOPES
    return s


def _select(steps: list[dict], scopes: set[str], heavy: bool) -> tuple[list[dict], list[str], list[str]]:
    """(selected, skipped by design, cannot run). A step the diff needs whose tool is missing cannot be
    verified, so it is a failure, not a skip (#888)."""
    selected, skipped, missing = [], [], []
    for st in steps:
        if st["scope"] not in scopes:
            continue
        if st.get("heavy") and not heavy:
            skipped.append(f"{st['name']} (heavy; use --heavy or --full)")
            continue
        if st.get("gate_on") and not os.path.isfile(repo.path(st["gate_on"])):
            skipped.append(f"{st['name']} (gate {st['gate_on']} absent)")
            continue
        if st.get("needs") and st["needs"] != "python3" and shutil.which(st["needs"]) is None:
            missing.append(f"{st['name']} (missing tool: {st['needs']})")
            continue
        selected.append(st)
    return selected, skipped, missing


TEST_REPORT_LINES = 120   # at most this much of cargo test's failure reports is printed
STDERR_HEAD_LINES = 40    # and of stderr's first diagnostic (a clippy or compile error)
STDERR_TAIL_LINES = 8


def failure_excerpt(out: str, err: str) -> list[str]:
    """What a failed step prints (#1225): enough to see WHY without re-running it.

    `cargo test` writes each failing test's captured output, panic message included, to STDOUT
    (`---- <name> stdout ----` blocks up to the closing `failures:` list) and only "error: test
    failed" to stderr, so a stderr tail alone loses the message. Clippy and rustc write the
    diagnostic first and a summary last, so stderr's first `error`/`warning` block is kept too.
    """
    lines: list[str] = []
    report: list[str] = []
    inside = False
    for ln in out.splitlines():
        if ln.startswith("---- ") and ln.endswith(" ----"):
            inside = True
        elif inside and ln == "failures:":
            inside = False
        if inside:
            report.append(ln)
    if report:
        lines += report[:TEST_REPORT_LINES]
        if len(report) > TEST_REPORT_LINES:
            lines.append(f"... ({len(report) - TEST_REPORT_LINES} more lines of test output)")
    err_lines = err.splitlines()
    first = next((i for i, ln in enumerate(err_lines)
                  if ln.startswith(("error", "warning"))), None)
    tail_from = max(0, len(err_lines) - STDERR_TAIL_LINES)
    if first is not None and first < tail_from:
        head_end = min(first + STDERR_HEAD_LINES, tail_from)
        lines += err_lines[first:head_end]
        if head_end < tail_from:
            lines.append("...")
    lines += err_lines[tail_from:]
    # Under `--no-fail-fast` (#2197) every failing binary is named on stderr by its "rerun pass" line; the
    # bounded excerpt above may cut some, so each name is kept.
    named = [ln for ln in _failed_targets(err_lines) if ln not in lines]
    if named:
        lines.append("failing test binaries:")
        lines += named
    return lines


def _failed_targets(err_lines: list[str]) -> list[str]:
    """Stderr lines that name a failing test binary. Cargo prints one "rerun pass" line per failing
    target, then repeats them as a closing "N targets failed:" list (probed on cargo 1.100), so the
    rerun lines alone name every binary."""
    return list(dict.fromkeys(ln for ln in err_lines if ln.startswith("error: test failed, to rerun pass")))


STEP_TIMEOUT_S = 600
STEP_TIMEOUT_MAX_SCALE = 4


def step_timeout(load1: float | None, ncpu: int | None) -> tuple[int, str]:
    """The per-step limit and, when it is raised, why. The limit catches a hung step; on an oversubscribed
    machine a healthy step is slower by about load/ncpu, so the limit scales by that, from 1x (idle or
    normally loaded) to a 4x cap (#2279). An unknown load or CPU count keeps the base limit."""
    if not load1 or not ncpu:
        return STEP_TIMEOUT_S, ""
    scale = min(max(load1 / ncpu, 1.0), STEP_TIMEOUT_MAX_SCALE)
    if scale <= 1.0:
        return STEP_TIMEOUT_S, ""
    return int(STEP_TIMEOUT_S * scale), f"load {load1:.1f} on {ncpu} CPUs"


def _current_load() -> tuple[float | None, int | None]:
    try:
        return os.getloadavg()[0], os.cpu_count()
    except OSError:
        return None, os.cpu_count()


def _run_step(st: dict, env: dict[str, str]) -> dict:
    t0 = time.time()
    limit, why = step_timeout(*_current_load())
    try:
        p = subprocess.run(st["cmd"], cwd=repo.ROOT, capture_output=True, text=True, env=env,
                           timeout=limit)
        code, out, errtxt = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        partial = e.stdout.decode(errors="replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        code, out, errtxt = 124, partial, f"timed out after {limit}s" + (f" ({why})" if why else "")
    except FileNotFoundError as e:
        code, out, errtxt = 127, "", str(e)
    dur = int((time.time() - t0) * 1000)
    rec = {"step": st["name"], "command": " ".join(st["cmd"]),
           "exit_code": code, "duration_ms": dur,
           "stderr_tail": "\n".join(errtxt.splitlines()[-STDERR_TAIL_LINES:]),
           "_excerpt": failure_excerpt(out, errtxt) if code != 0 else []}
    if why:
        rec["timeout_s"], rec["timeout_reason"] = limit, why
    return rec


def main(argv: list[str], run_step=None, keyer_factory=None) -> int:
    run_step = run_step or _run_step
    ap = argparse.ArgumentParser(prog="ruse verify")
    g = ap.add_mutually_exclusive_group()
    g.add_argument("--changed", action="store_true", help="only checks the diff needs (default)")
    g.add_argument("--full", action="store_true", help="run every applicable check")
    ap.add_argument("--files", nargs="*", help="explicit file list")
    ap.add_argument("--base", help="git ref to diff against")
    ap.add_argument("--heavy", action="store_true", help="include cargo clippy/test in --changed")
    ap.add_argument("--issue", help="record evidence into this workspace (default: active)")
    ap.add_argument("--no-record", action="store_true", help="do not write evidence.json")
    ap.add_argument("--list", action="store_true", help="show selected steps, do not run")
    ap.add_argument("--no-cache", action="store_true", help="run every step, even one that passed on these inputs")
    args = ap.parse_args(argv)

    try:
        steps = _load_steps()
    except RegistryError as e:
        render.fail(f"verify: {e}")
        return 2
    cs = repo.resolve_changeset(base=args.base, files=args.files)
    if args.full:
        scopes = {"spec_docs", "rust"}
    elif cs.source == "none" and not args.files:
        scopes = {"spec_docs"}   # no git: default to the always-safe spec check
        render.warn("no git/--files: defaulting to spec_docs scope. Use --full to force all.")
    else:
        scopes = _scope(cs.files, full=False)
        if not scopes:
            scopes = {"spec_docs"}

    heavy = args.heavy or args.full
    selected, skipped, missing = _select(steps, scopes, heavy)

    render.heading("verify")
    render.field("Mode", "full" if args.full else "changed")
    render.field("Scope", ", ".join(sorted(scopes)) or "(none)")
    render.field("Changed files", f"{len(cs.files)} (source: {cs.source})")

    environ = dict(os.environ)
    exec_path = stepenv.git_exec_path(environ) if selected else None

    def env_of(st: dict) -> dict[str, str]:
        return keyer.env(st) if keyer is not None else stepenv.build(st, environ, exec_path)

    cdir = cache.cache_dir()
    keyer = None
    if cdir and selected:
        t0 = time.time()
        keyer = (keyer_factory or (lambda: cache.Keyer(repo.ROOT, environ=environ, exec_path=lambda _: exec_path)))()
        note = "lookups off (--no-cache); passes are still stored" if args.no_cache else repo.show(cdir)
        render.field("Cache", f"{note} (tree hashed in {int((time.time() - t0) * 1000)}ms)")

    def hit(st: dict) -> tuple[str | None, dict | None]:
        if keyer is None:
            return None, None
        k = keyer.key(st)
        return k, (cache.lookup(cdir, k, st["cache_ttl_s"]) if k and not args.no_cache else None)

    if args.list:
        render.heading("\nWould run")
        for st in selected:
            _, rec = hit(st)
            state = (f"cached ({_passed(rec)})" if rec
                     else f"runs (never cached: {st['no_cache']})" if st.get("no_cache") else "runs")
            render.bullet(f"{st['name']}: {state}: {' '.join(st['cmd'])}")
        for s in skipped:
            render.warn(f"skip {s}")
        for s in missing:
            render.fail(f"cannot run {s}")
        for nm in sorted(NOT_YET):
            render.bullet(f"{nm}: not built yet (P1)", mark="·")
        return 0

    render.heading("\nRunning")
    results = []
    passed = True
    commit = _short_head()
    passed_at = f"{commit}+dirty" if commit and _dirty() else commit
    for st in selected:
        key, rec = hit(st)
        if rec:
            results.append({"step": st["name"], "command": " ".join(st["cmd"]), "exit_code": 0,
                            "duration_ms": rec.get("duration_ms"), "cached": True,
                            "cached_commit": rec.get("commit"), "cached_age_s": rec["age_s"]})
            render.ok(f"{st['name']:<16} cached ({_passed(rec)})")
            continue
        r = run_step(st, env_of(st))
        r["cached"] = False
        excerpt = r.pop("_excerpt")   # printed, not recorded: evidence keeps the short stderr tail
        results.append(r)
        good = r["exit_code"] == 0
        passed = passed and good
        if keyer is not None:
            keyer.invalidate()
            if good and key and keyer.key(st) == key:
                cache.store(cdir, key, {"step": st["name"], "command": r["command"], "exit_code": 0,
                                        "duration_ms": r["duration_ms"], "commit": passed_at})
        line = f"{st['name']:<16} exit={r['exit_code']} {r['duration_ms']}ms"
        if "timeout_s" in r:
            line += f" (limit {r['timeout_s']}s: {r['timeout_reason']})"
        (render.ok if good else render.fail)(line)
        for ln in excerpt:
            print("      " + render.c(ln, "dim"))
    for s in skipped:
        render.warn(f"skipped {s}")
    for s in missing:
        render.fail(f"not run {s} — install it; a step the change needs is never skipped silently")
        passed = False

    # record evidence
    issue = args.issue or repo.active_issue()
    if results and issue and not args.no_record:
        payload = {"commit": commit, "scope": sorted(scopes),
                   "mode": "full" if args.full else "changed", "commands": results}
        ep = os.path.join(repo.work_dir(issue), "evidence.json")
        os.makedirs(os.path.dirname(ep), exist_ok=True)
        with open(ep, "w", encoding="utf-8") as fh:
            json.dump(payload, fh, indent=2)
        render.field("\nEvidence", repo.show(ep))

    print()
    render.result(passed, "verify: all selected checks passed" if passed
                  else "verify: one or more checks failed")
    return 0 if passed else 1


def _age(seconds: int) -> str:
    for unit, size in (("d", 86400), ("h", 3600), ("min", 60)):
        if seconds >= size:
            return f"{seconds // size} {unit} ago"
    return f"{seconds} s ago"


def _passed(rec: dict) -> str:
    return f"passed at {rec.get('commit') or '?'}, {_age(rec['age_s'])}"


def _short_head() -> str | None:
    if not repo.is_git_repo():
        return None
    code, out = repo._git("rev-parse", "--short", "HEAD")
    return out.strip() if code == 0 and out.strip() else None


def _dirty() -> bool:
    code, out = repo._git("status", "--porcelain")
    return code != 0 or bool(out.strip())


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
