#!/usr/bin/env python3
"""
layout_move — move Rust files by one mapping and derive every rewrite from it (RFC-0054 R6, #2823).

A mapping is `tools/layout_moves/<slice>.tsv`: one `old<TAB>new` row per file or directory, repo-relative.
A directory row maps every file below it; a more specific row (a file, or a deeper directory) overrides it.
Blank lines and `#` comments are ignored. Proptest seeds are derived, not listed: `<stem>.proptest-regressions`
beside a mapped source follows it, and `<pkg>/proptest-regressions/<path>.txt` follows its `src/<path>.rs`
(R3.4). An explicit row for a seed wins.

Usage:
  python3 tools/layout_move.py check   <map.tsv>   # validate; print the resolved list, its size and SHA-256
  python3 tools/layout_move.py move    <map.tsv>   # commit 1: `git mv` per row on a clean tree, R100-checked
  python3 tools/layout_move.py rewrite <map.tsv>   # commit 2's mechanical part, staged (HEAD must be commit 1)
  python3 tools/layout_move.py run     <map.tsv>   # move, then rewrite
  --no-commit (move, run): stage the R100 move without committing; rewrite then works on the staged move
  python3 tools/layout_move.py squash-check <map.tsv> --base origin/main   # R6.4: every row pairs at -M50%

`rewrite` stages its edits and never commits. Fix the compiler's residue in the work tree, save it with
`git diff > residue.patch`, then commit. After `main` moves, re-run on fresh `main` and `git apply` the patch.
Not wired into tools/ruse.py (merge-gated).
"""
from __future__ import annotations

import argparse
import hashlib
import os
import posixpath
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field

GIT_TIMEOUT_SECS = 300

# Dated records quote the tree as it was (tools/rusekit/docs/check.py SRC_PATH_SKIP), and mappings are history.
TEXT_SKIP = ("docs/reviews/", "docs/rfc/accepted/", "docs/rfc/rejected/", "spec/DECISIONS.md",
             "tools/layout_moves/", "tools/layout_move.py", "tools/tests/test_layout_move.py")
TEXT_EXT = {".md", ".yaml", ".yml", ".toml", ".py", ".txt", ".jsonl", ".json", ".sh", ".lua", ".el"}
LIB_DIRS = ("src",)
SHARED_TEST_DIRS = ("support", "common", "source_scan", "parity_ratchet", "fixtures")  # not area binaries
TARGET_DIRS = ("tests", "benches", "examples")
GUARD_HINTS = ("guards/", "source_scan", "debug_hook_guards", "lsp_raw_boundary", "no_process_ids",
               "no_stray_scratch_dirs", "no_unregistered_threads", "term_grid_cell_store", "test_children_end",
               "no_usize_coords", "revision_log_sites")

EXPECTED_RESIDUE = [
    "visibility aimed at a parent that changed (`pub(super)` reached by a former sibling)",
    "`macro_rules!` textual-scope order (a macro declared after the `mod` that uses it)",
    "a macro call site that moved away from the bare names its body uses",
    "`use super::*` glob imports that now see a different parent",
    "`use` trees the parser reported (below)",
    "paths built in strings or macros the pass cannot see",
    "a module file left with no declarations (delete it and its `mod`)",
]


RUST_KEYWORDS = {"as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if",
                 "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self",
                 "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
                 "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro", "override",
                 "priv", "typeof", "unsized", "virtual", "yield", "try", "gen"}


class Fail(Exception):
    pass


# ---------------------------------------------------------------- git

def git(repo: str, *args: str, check: bool = True) -> str:
    cmd = ["git", "-C", repo, *args]
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=GIT_TIMEOUT_SECS)
    except subprocess.TimeoutExpired:
        raise Fail(f"`{' '.join(cmd)}` timed out after {GIT_TIMEOUT_SECS:g}s — killed")
    if check and r.returncode != 0:
        raise Fail(f"`{' '.join(cmd)}` failed: {r.stderr.strip()}")
    return r.stdout


def ls_files(repo: str, rev: str | None = None) -> list[str]:
    if rev:
        out = git(repo, "ls-tree", "-r", "-z", "--name-only", rev)
    else:
        out = git(repo, "ls-files", "-z")
    return [p for p in out.split("\0") if p]


# ---------------------------------------------------------------- lexer

@dataclass
class Tok:
    kind: str  # ident, lifetime, str, char, num, punct, comment
    start: int
    end: int
    text: str
    sub: str = ""  # comment: doc_outer/doc_inner/plain; str: raw/plain


_IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_NUM = re.compile(r"[0-9][A-Za-z0-9_.]*")


def lex(src: str) -> list[Tok]:
    toks: list[Tok] = []
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        if c.isspace():
            i += 1
            continue
        two = src[i:i + 2]
        if two == "//":
            j = src.find("\n", i)
            j = n if j == -1 else j
            t = src[i:j]
            sub = "doc_inner" if t.startswith("//!") else (
                "doc_outer" if t.startswith("///") and not t.startswith("////") else "plain")
            toks.append(Tok("comment", i, j, t, sub))
            i = j
            continue
        if two == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src[j:j + 2] == "/*":
                    depth, j = depth + 1, j + 2
                elif src[j:j + 2] == "*/":
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            t = src[i:j]
            sub = "doc_inner" if t.startswith("/*!") else (
                "doc_outer" if t.startswith("/**") and not t.startswith("/***") and t != "/**/" else "plain")
            toks.append(Tok("comment", i, j, t, sub))
            i = j
            continue
        m = re.match(r"b?r(#*)\"", src[i:i + 300]) if c in "br" else None
        if m:
            close = '"' + m.group(1)
            j = src.find(close, i + m.end())
            j = n if j == -1 else j + len(close)
            toks.append(Tok("str", i, j, src[i:j], "raw"))
            i = j
            continue
        if c == '"' or (c == "b" and src[i + 1:i + 2] == '"'):
            j = i + (2 if c == "b" else 1)
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            toks.append(Tok("str", i, j, src[i:j], "plain"))
            i = j
            continue
        if c == "'" or (c == "b" and src[i + 1:i + 2] == "'"):
            k = i + (1 if c == "'" else 2)
            m = re.match(r"(\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^'\\\n])'", src[k:k + 12])
            if m:
                toks.append(Tok("char", i, k + m.end(), src[i:k + m.end()]))
                i = k + m.end()
                continue
            m = _IDENT.match(src, k)
            if m:
                toks.append(Tok("lifetime", i, m.end(), src[i:m.end()]))
                i = m.end()
                continue
        if src.startswith("r#", i) and _IDENT.match(src, i + 2):
            m = _IDENT.match(src, i + 2)
            toks.append(Tok("ident", i, m.end(), src[i:m.end()]))
            i = m.end()
            continue
        m = _IDENT.match(src, i)
        if m:
            toks.append(Tok("ident", i, m.end(), m.group(0)))
            i = m.end()
            continue
        m = _NUM.match(src, i)
        if m:
            toks.append(Tok("num", i, m.end(), m.group(0)))
            i = m.end()
            continue
        if two == "::":
            toks.append(Tok("punct", i, i + 2, "::"))
            i += 2
            continue
        toks.append(Tok("punct", i, i + 1, c))
        i += 1
    return toks


def str_value(tok: Tok) -> tuple[int, int] | None:
    """The (start, end) of a plain or raw string literal's content, or None for a byte string."""
    t = tok.text
    if t.startswith("b"):
        return None
    if tok.sub == "raw":
        h = len(t) - len(t.lstrip("r").lstrip("#")) - 1
        hashes = t[1:].index('"')
        return tok.start + 2 + hashes, tok.end - 1 - hashes
    return tok.start + 1, tok.end - 1


# ---------------------------------------------------------------- crates and modules

Crate = tuple  # (pkg_dir, kind)
Mod = tuple  # (crate, segs)


@dataclass
class Layout:
    """Which crate and module each `.rs` path belongs to, read from the file list alone (`#[path]` aside)."""
    files: set[str]
    pkgs: dict[str, dict]  # pkg dir -> {"lib": lib crate name or None}

    def pkg_of(self, path: str) -> str | None:
        d = posixpath.dirname(path)
        while True:
            if d in self.pkgs:
                return d
            if not d:
                return None
            d = posixpath.dirname(d)

    def module(self, path: str) -> Mod | None:
        if not path.endswith(".rs"):
            return None
        pkg = self.pkg_of(path)
        if pkg is None:
            return (("file", path), ())
        rel = path[len(pkg) + 1:] if pkg else path
        parts = rel[:-3].split("/")
        top = parts[0]
        if top == "src":
            rest = parts[1:]
            has_lib = posixpath.join(pkg, "src/lib.rs") in self.files
            if rest == ["lib"]:
                return ((pkg, "lib"), ())
            if rest == ["main"]:
                return ((pkg, "bin:main"), ())
            if rest and rest[0] == "bin":
                return ((pkg, "bin:" + "/".join(rest[1:])), ())
            crate = (pkg, "lib" if has_lib else "bin:main")
            if rest and rest[-1] == "mod":
                rest = rest[:-1]
            return (crate, tuple(rest))
        if top in TARGET_DIRS:
            rest = parts[1:]
            if len(rest) == 1:
                return ((pkg, f"{top}:{rest[0]}"), ())
            area = rest[0]
            inner = rest[1:]
            if inner and inner[-1] == "mod":
                inner = inner[:-1]
            if posixpath.join(pkg, top, area, "main.rs") in self.files:
                return ((pkg, f"{top}:{area}"), tuple(i for i in inner if i != "main"))
            if top == "tests" and area not in SHARED_TEST_DIRS:
                # D-097 amended: the root `tests/<area>.rs` wraps its files in an inline `mod <area> {}`.
                return ((pkg, f"{top}:{area}"), (area, *inner))
            inner = rest[:-1] if rest[-1] == "mod" else rest
            return ((pkg, f"shared:{top}"), tuple(inner))
        return (("file", path), ())

    def module_file(self, mod: Mod) -> str | None:
        (pkg, kind), segs = mod
        if pkg == "file":
            return kind
        if kind == "lib" or kind == "bin:main":
            base = posixpath.join(pkg, "src") if pkg else "src"
            if not segs:
                return posixpath.join(base, "lib.rs" if kind == "lib" else "main.rs")
        elif kind.startswith(tuple(f"{t}:" for t in TARGET_DIRS)):
            top, area = kind.split(":", 1)
            single = posixpath.join(pkg, top, area + ".rs")
            main = posixpath.join(pkg, top, area, "main.rs")
            if not segs:
                return single if single in self.files or main not in self.files else main
            if main in self.files:
                base = posixpath.join(pkg, top, area)
            elif segs == (area,):
                return None
            else:
                base, segs = posixpath.join(pkg, top), segs
        else:
            return None
        stem = posixpath.join(base, *segs)
        for cand in (stem + ".rs", stem + "/mod.rs"):
            if cand in self.files:
                return cand
        return None

    def has_module(self, crate, seg: str) -> bool:
        """Whether `crate` has a top-level module `seg`: a module file, or a test area's inline wrapper."""
        if crate[1] == f"tests:{seg}":
            return posixpath.join(crate[0], "tests", seg + ".rs") in self.files
        return self.module_file((crate, (seg,))) is not None

    def grouping_file(self, mod: Mod) -> str:
        """Where a generated module file for `mod` goes: `<dir>/mod.rs`, or `main.rs` for an area root."""
        (pkg, kind), segs = mod
        if not segs or (kind.startswith("tests:") and segs == (kind[6:],)):
            top, area = kind.split(":", 1)
            return posixpath.join(pkg, top, area + ".rs")
        if kind in ("lib", "bin:main"):
            base = posixpath.join(pkg, "src")
        else:
            top, area = kind.split(":", 1)
            base = posixpath.join(pkg, top)
        return posixpath.join(base, *segs, "mod.rs")


def read_pkgs(repo: str, files: list[str]) -> dict[str, dict]:
    pkgs: dict[str, dict] = {}
    for f in files:
        if posixpath.basename(f) != "Cargo.toml":
            continue
        try:
            with open(os.path.join(repo, f), "rb") as fh:
                data = tomllib.load(fh)
        except (OSError, tomllib.TOMLDecodeError):
            continue
        if "package" not in data:
            continue
        d = posixpath.dirname(f)
        name = (data.get("lib") or {}).get("name") or data["package"].get("name", "")
        pkgs[d] = {"lib": name.replace("-", "_")}
    return pkgs


# ---------------------------------------------------------------- mapping

@dataclass
class Plan:
    rows: list[tuple[str, str]]  # resolved file rows, sorted by old
    roots: list[str]
    dir_map: dict[str, str] = field(default_factory=dict)  # old dir -> new dir, uniform moves only

    def text(self) -> str:
        return "".join(f"{o}\t{n}\n" for o, n in self.rows)

    def sha(self) -> str:
        return hashlib.sha256(self.text().encode()).hexdigest()


def parse_mapping(path: str) -> list[tuple[int, str, str]]:
    rows = []
    with open(path, encoding="utf-8") as fh:
        for no, line in enumerate(fh, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) != 2 or not parts[0] or not parts[1]:
                raise Fail(f"{path}:{no}: expected `old<TAB>new`, got {line!r}")
            for p in parts:
                if p.startswith("/") or ".." in p.split("/"):
                    raise Fail(f"{path}:{no}: path must be repo-relative: {p!r}")
            rows.append((no, parts[0].rstrip("/"), parts[1].rstrip("/")))
    return rows


def resolve(rows: list[tuple[int, str, str]], files: list[str], untracked: list[str] | None = None) -> Plan:
    """Resolve mapping rows against the tracked file list; raise Fail listing every validation error."""
    errs: list[str] = []
    fileset = set(files)
    seen: dict[str, int] = {}
    entries = []  # (old, new, is_dir, lineno)
    for no, old, new in rows:
        if old in seen:
            errs.append(f"line {no}: `{old}` is mapped twice (first on line {seen[old]})")
            continue
        seen[old] = no
        if old == new:
            errs.append(f"line {no}: `{old}` maps to itself")
            continue
        if old in fileset:
            entries.append((old, new, False, no))
        elif any(f.startswith(old + "/") for f in files):
            entries.append((old, new, True, no))
        else:
            errs.append(f"line {no}: `{old}` does not exist")
    resolved: dict[str, str] = {}
    by_spec: dict[str, int] = {}
    roots = [e[0] for e in entries]
    for f in files:
        best = None
        for old, new, is_dir, no in entries:
            if (not is_dir and f == old) or (is_dir and f.startswith(old + "/")):
                if best is None or len(old) > len(best[0]):
                    best = (old, new, is_dir, no)
        if best is None:
            continue
        old, new, is_dir, _ = best
        resolved[f] = new + f[len(old):] if is_dir else new
        by_spec[f] = len(old)
    # Seeds follow their sources (R3.4) unless a row names them.
    for src, dst in list(resolved.items()):
        if not src.endswith(".rs"):
            continue
        beside = src[:-3] + ".proptest-regressions"
        if beside in fileset and beside not in resolved:
            resolved[beside] = dst[:-3] + ".proptest-regressions"
        seed = _source_seed(src)
        if seed and seed in fileset and seed not in resolved:
            new_seed = _source_seed(dst)
            if new_seed:
                resolved[seed] = new_seed
    # Every file under a mapped root is resolved exactly once: the resolved multiset equals `git ls-files`.
    under = sorted(f for f in files if any(f == r or f.startswith(r + "/") for r in roots))
    if sorted(k for k in resolved if any(k == r or k.startswith(r + "/") for r in roots)) != under:
        errs.append("the resolved list differs from `git ls-files` under the mapped roots")
    for u in untracked or []:
        if any(u.startswith(r + "/") for r in roots if r not in fileset):
            errs.append(f"`{u}` is under a mapped directory but is not tracked: it would be left behind")
    targets: dict[str, str] = {}
    for src, dst in sorted(resolved.items()):
        if dst in targets:
            errs.append(f"target collision: `{targets[dst]}` and `{src}` both map to `{dst}`")
        targets[dst] = src
        if dst in fileset and dst not in resolved:
            errs.append(f"target `{dst}` (from `{src}`) already exists outside the mapping")
    final = (fileset - set(resolved)) | set(resolved.values())
    final_dirs = {posixpath.dirname(p) for p in final}
    for dst in sorted(set(resolved.values())):
        if not dst.endswith(".rs"):
            continue
        d, base = posixpath.split(dst)
        if base == "mod.rs" and d + ".rs" in final:
            errs.append(f"M1 clash: `{d}.rs` and `{dst}` would both exist")
        elif base != "mod.rs" and posixpath.join(dst[:-3], "mod.rs") in final:
            errs.append(f"M1 clash: `{dst}` and `{dst[:-3]}/mod.rs` would both exist")
        elif base != "mod.rs" and dst[:-3] in final_dirs and dst[:-3] + ".rs" == dst:
            pass  # `x.rs` beside `x/`: the self-named form, legal until the module-form phase
    for dst in sorted(set(resolved.values())):
        stem = posixpath.basename(dst)[:-3] if dst.endswith(".rs") else None
        if stem in RUST_KEYWORDS and stem != "mod":
            errs.append(f"`{dst}`: `{stem}` is a Rust keyword and cannot name a module")
    order = _move_order(resolved)
    if order is None:
        errs.append("the moves form a cycle (a target is also a source that is never freed)")
    if errs:
        raise Fail("mapping invalid:\n  " + "\n  ".join(errs))
    plan = Plan(rows=sorted(resolved.items()), roots=sorted(roots))
    plan.dir_map = _uniform_dirs(plan.rows, files)
    return plan


def _source_seed(path: str) -> str | None:
    m = re.match(r"^(.*?)/?src/(.+)\.rs$", path)
    if not m:
        return None
    pkg = m.group(1)
    return posixpath.join(pkg, "proptest-regressions", m.group(2) + ".txt")


def _move_order(resolved: dict[str, str]) -> list[tuple[str, str]] | None:
    pending = dict(resolved)
    out = []
    while pending:
        ready = [s for s, d in pending.items() if d not in pending]
        if not ready:
            return None
        for s in sorted(ready):
            out.append((s, pending.pop(s)))
    return out


def _uniform_dirs(rows: list[tuple[str, str]], files: list[str]) -> dict[str, str]:
    moved = dict(rows)
    dirs: dict[str, str] = {}
    cands = set()
    for o, _ in rows:
        d = posixpath.dirname(o)
        while d:
            cands.add(d)
            d = posixpath.dirname(d)
    for d in sorted(cands):
        under = [f for f in files if f.startswith(d + "/")]
        new_dirs = set()
        ok = True
        for f in under:
            if f not in moved:
                ok = False
                break
            n = moved[f]
            suffix = f[len(d):]
            if not n.endswith(suffix):
                ok = False
                break
            new_dirs.add(n[:-len(suffix)])
        if ok and len(new_dirs) == 1:
            nd = new_dirs.pop()
            if nd != d:
                dirs[d] = nd
    return dirs


def map_file(plan_map: dict[str, str], dir_map: dict[str, str], p: str) -> str:
    if p in plan_map:
        return plan_map[p]
    q = p.rstrip("/")
    if q in dir_map:
        return dir_map[q] + ("/" if p.endswith("/") else "")
    d = posixpath.dirname(q)
    while d and d != "/":
        if d in dir_map:
            return dir_map[d] + q[len(d):] + ("/" if p.endswith("/") else "")
        d = posixpath.dirname(d)
    return p


# ---------------------------------------------------------------- commit 1

def cmd_check(repo: str, mapping: str, quiet: bool = False) -> Plan:
    files = ls_files(repo)
    untracked = [p for p in git(repo, "ls-files", "-z", "--others", "--exclude-standard").split("\0") if p]
    plan = resolve(parse_mapping(mapping), files, untracked)
    if not quiet:
        sys.stdout.write(plan.text())
    print(f"resolved {len(plan.rows)} rows, sha256 {plan.sha()}")
    return plan


def cmd_move(repo: str, mapping: str, message: str | None, commit: bool = True) -> Plan:
    if git(repo, "status", "--porcelain"):
        raise Fail("the work tree is not clean")
    plan = cmd_check(repo, mapping, quiet=True)
    before = ls_files(repo)
    for src, dst in _move_order(dict(plan.rows)):
        os.makedirs(os.path.join(repo, posixpath.dirname(dst)), exist_ok=True)
        git(repo, "mv", "--", src, dst)
    for src, _ in plan.rows:
        d = os.path.dirname(os.path.join(repo, src))
        while d != repo and os.path.isdir(d) and not os.listdir(d):
            os.rmdir(d)
            d = os.path.dirname(d)
    after = ls_files(repo)
    moved_src = [s for s, _ in plan.rows]
    moved_dst = [d for _, d in plan.rows]
    expect = sorted([f for f in before if f not in set(moved_src)] + moved_dst)
    if sorted(after) != expect:
        raise Fail("after `git mv`, `git ls-files` does not equal the expected multiset")
    for r in plan.roots:
        if any(f.startswith(r + "/") for f in after):
            raise Fail(f"files are left under the mapped directory `{r}`")
    _check_r100(repo, plan, "--cached")
    if not commit:
        print(f"staged: {len(plan.rows)} renames, all R100 (not committed)")
        return plan
    msg = message or f"refactor(layout): move {posixpath.basename(mapping)[:-4]} (pure rename)"
    git(repo, "commit", "-q", "-m", msg)
    _check_r100(repo, plan, "HEAD~1", "HEAD")
    print(f"commit 1: {len(plan.rows)} renames, all R100")
    return plan


def _check_r100(repo: str, plan: Plan, *rev: str) -> None:
    out = git(repo, "diff", *rev, "--name-status", "-M100%", "-z")
    parts = [p for p in out.split("\0") if p]
    lines, i = [], 0
    while i < len(parts):
        st = parts[i]
        if st.startswith(("R", "C")):
            lines.append((st, parts[i + 1], parts[i + 2]))
            i += 3
        else:
            lines.append((st, parts[i + 1], ""))
            i += 2
    bad = [ln for ln in lines if ln[0] != "R100"]
    if bad:
        raise Fail("not a pure move: " + ", ".join(f"{s} {a} {b}".strip() for s, a, b in bad[:10]))
    if len(lines) != len(plan.rows):
        raise Fail(f"R100 count {len(lines)} != mapping {len(plan.rows)}")
    if {a for _, a, _ in lines} != {s for s, _ in plan.rows} or {b for *_, b in lines} != {d for _, d in plan.rows}:
        raise Fail("the R100 renames are not the mapped rows")


def cmd_squash_check(repo: str, mapping: str, base: str) -> int:
    rows = parse_mapping(mapping)
    mb = git(repo, "merge-base", base, "HEAD").strip()
    plan = resolve(rows, ls_files(repo, mb))
    out = git(repo, "diff", "-M", "--name-status", "-z", f"{mb}", "HEAD")
    parts = [p for p in out.split("\0") if p]
    renames, i = {}, 0
    while i < len(parts):
        st = parts[i]
        if st.startswith("R"):
            renames[(parts[i + 1], parts[i + 2])] = int(st[1:])
            i += 3
        else:
            i += 2
    rc = 0
    for s, d in plan.rows:
        score = renames.get((s, d))
        if score is None:
            print(f"FAIL: {s} -> {d} does not pair as a rename")
            rc = 1
        elif score < 90:
            print(f"note: {s} -> {d} pairs at {score}%")
    print("squash-check: " + ("ok" if rc == 0 else "FAILED"))
    return rc


# ---------------------------------------------------------------- commit 2: model

@dataclass
class Decl:
    file: str  # the parent file (new location), whose text holds the declaration
    start: int
    end: int  # through the line end
    text: str  # attrs + docs + vis + `mod name;`, dedented
    vis: str
    cfgs: list[str]
    name: str


VIS_RANK = {"": 0, "pub(self)": 0, "pub(super)": 1, "pub(in)": 2, "pub(crate)": 3, "pub": 4}


def vis_rank(v: str) -> int:
    v = re.sub(r"\s+", "", v)
    if v.startswith("pub(in"):
        return 2
    return VIS_RANK.get(v, 0)


def find_mod_decls(text: str, toks: list[Tok]) -> list[Decl]:
    """Top-level bodyless `mod name;` items with their attributes, doc comments and visibility."""
    decls = []
    depth = 0
    code = [t for t in toks if t.kind != "comment"]
    idx = {id(t): k for k, t in enumerate(toks)}
    for k, t in enumerate(code):
        if t.text == "{":
            depth += 1
        elif t.text == "}":
            depth -= 1
        if depth != 0 or t.kind != "ident" or t.text != "mod":
            continue
        if k + 2 >= len(code) or code[k + 1].kind != "ident" or code[k + 2].text != ";":
            continue
        name = code[k + 1].text
        # visibility before `mod`
        j = k - 1
        vis_start = t.start
        if j >= 0 and code[j].text == ")":
            m = j
            while m >= 0 and code[m].text != "(":
                m -= 1
            if m >= 1 and code[m - 1].text == "pub":
                vis_start, j = code[m - 1].start, m - 2
        elif j >= 0 and code[j].text == "pub":
            vis_start, j = code[j].start, j - 1
        vis = re.sub(r"\s+", "", text[vis_start:t.start])
        # outer attributes and doc comments before the visibility
        start = vis_start
        ti = idx[id(code[k])]
        # walk back over full token list from the visibility token
        while ti > 0 and toks[ti].start >= vis_start:
            ti -= 1
        while ti >= 0:
            tk = toks[ti]
            if tk.kind == "comment" and tk.text.startswith("//") and text[tk.end:start].count("\n") <= 1 \
                    and (tk.sub == "doc_outer" or tk.sub == "plain") and not text[text.rfind("\n", 0, tk.start) + 1:tk.start].strip():
                start = tk.start
                ti -= 1
                continue
            if tk.text == "]":
                depth_b, m = 0, ti
                while m >= 0:
                    if toks[m].text == "]":
                        depth_b += 1
                    elif toks[m].text == "[":
                        depth_b -= 1
                        if depth_b == 0:
                            break
                    m -= 1
                if m >= 1 and toks[m - 1].text == "#":
                    start = toks[m - 1].start
                    ti = m - 2
                    continue
            break
        line_start = text.rfind("\n", 0, start) + 1
        if text[line_start:start].strip():
            line_start = start
        end = code[k + 2].end
        nl = text.find("\n", end)
        end = len(text) if nl == -1 else nl + 1
        raw = text[line_start:code[k + 2].end]
        ind = len(raw) - len(raw.lstrip(" "))
        body = "\n".join(ln[ind:] if ln[:ind].strip() == "" else ln for ln in raw.split("\n"))
        cfgs = [re.sub(r"\s+", "", m.group(0)) for m in re.finditer(r"#\[\s*cfg\s*\((?:[^()]|\([^()]*\))*\)\s*\]",
                                                                     text[start:vis_start])]
        decls.append(Decl("", line_start, end, body, vis, cfgs, name))
    return decls


def inner_cfgs(text: str) -> list[str]:
    out = []
    for m in re.finditer(r"#!\[\s*cfg\s*\(((?:[^()]|\([^()]*\))*)\)\s*\]", text):
        out.append("#[cfg(" + re.sub(r"\s+", "", m.group(1)) + ")]")
    return out


@dataclass
class Scope:
    segs: tuple  # module path relative to the crate root
    start: int
    end: int
    parent: "Scope | None"
    mods: set = field(default_factory=set)
    binds: dict = field(default_factory=dict)  # name -> (abs Mod, leaf name, aliased)
    globs: list = field(default_factory=list)  # abs Mods of glob imports


@dataclass
class UseLeaf:
    segs: list[str]  # full segment texts ("" for a leading `::`)
    alias: str | None
    glob: bool


@dataclass
class UseStmt:
    start: int  # offset of `use`
    end: int  # offset of `;` (exclusive of it)
    leaves: list[UseLeaf]
    ok: bool


def parse_use(code: list[Tok], k: int) -> tuple[UseStmt, int]:
    """Parse the use tree starting after `use` at code[k]; return the statement and the index of `;`."""
    start = code[k].start
    j = k + 1
    leaves: list[UseLeaf] = []
    ok = True

    def tree(prefix: list[str]) -> None:
        nonlocal j, ok
        segs = list(prefix)
        if code[j].text == "::":
            segs.append("")
            j += 1
        while True:
            t = code[j]
            if t.kind == "ident" and t.text != "as":
                segs.append(t.text)
                j += 1
                if code[j].text == "::":
                    j += 1
                    continue
                if code[j].kind == "ident" and code[j].text == "as":
                    leaves.append(UseLeaf(segs, code[j + 1].text, False))
                    j += 2
                else:
                    leaves.append(UseLeaf(segs, None, False))
                return
            if t.text == "*":
                leaves.append(UseLeaf(segs, None, True))
                j += 1
                return
            if t.text == "{":
                j += 1
                while code[j].text != "}":
                    tree(segs)
                    if code[j].text == ",":
                        j += 1
                    elif code[j].text != "}":
                        ok = False
                        raise ValueError
                j += 1
                return
            ok = False
            raise ValueError

    try:
        tree([])
        if code[j].text != ";":
            raise ValueError
    except (ValueError, IndexError):
        ok = False
        while j < len(code) and code[j].text != ";":
            j += 1
    end = code[j].start if j < len(code) else code[-1].end
    for lf in leaves:
        if lf.segs and lf.segs[-1] == "self":
            lf.segs = lf.segs[:-1]
            if lf.alias is None and lf.segs:
                lf.alias = None
    return UseStmt(start, end, leaves, ok), j


def render_use(paths: list[tuple[list[str], str | None, bool]]) -> str:
    """Render leaves as one use tree: `a::b::{c, d as e}`; several roots become `{x::y, z}`."""
    trie: dict = {}
    for segs, alias, glob in paths:
        node = trie
        for s in segs:
            node = node.setdefault(s, {})
        node.setdefault("\0leaf", set()).add(("*" if glob else (alias or "")))

    def render(node: dict) -> list[str]:
        out = []
        for key in sorted(k for k in node if k != "\0leaf"):
            child = node[key]
            leafs = child.get("\0leaf", set())
            subs = [k for k in child if k != "\0leaf"]
            items = []
            for lf in sorted(leafs):
                if lf == "*":
                    items.append("*")
                elif lf:
                    items.append(f"self as {lf}")
                else:
                    items.append("self")
            items += render({k: child[k] for k in subs})
            if len(items) == 1 and items[0] in ("self",):
                out.append(key)
            elif len(items) == 1 and items[0].startswith("self as "):
                out.append(f"{key} as {items[0][8:]}")
            elif len(items) == 1:
                out.append(f"{key}::{items[0]}")
            else:
                inner = ", ".join(i for i in items)
                out.append(f"{key}::{{{inner}}}")
        return out

    items = render(trie)
    return items[0] if len(items) == 1 else "{" + ", ".join(items) + "}"


# ---------------------------------------------------------------- commit 2: rewrite

@dataclass
class Report:
    use_unparsed: list[str] = field(default_factory=list)
    unexpressible: list[str] = field(default_factory=list)
    guard_strings: list[str] = field(default_factory=list)
    strings: list[str] = field(default_factory=list)
    includes: list[str] = field(default_factory=list)
    residue: list[str] = field(default_factory=list)
    texts: dict = field(default_factory=dict)
    paths: int = 0
    visibility: int = 0
    files: set = field(default_factory=set)
    generated: list[str] = field(default_factory=list)


class Rewriter:
    def __init__(self, repo: str, plan: Plan, old_files: list[str], new_files: list[str]):
        self.repo = repo
        self.plan = plan
        self.fwd = dict(plan.rows)
        self.back = {d: s for s, d in plan.rows}
        self.old = Layout(set(old_files), read_pkgs(repo, new_files))
        self.new = Layout(set(new_files), self.old.pkgs)
        self.old_pkgs = read_pkgs(repo, new_files)
        self.libs = {}  # lib name -> crate
        for pkg, info in self.old.pkgs.items():
            if info["lib"] and (posixpath.join(pkg, "src/lib.rs") in self.old.files):
                self.libs[info["lib"]] = (pkg, "lib")
        self.lib_names = {c: n for n, c in self.libs.items()}
        self.report = Report()
        self.texts: dict[str, str] = {}
        self.modmap: dict[Mod, Mod] = {}
        self._build_modmap()

    # -- module map
    def _build_modmap(self) -> None:
        self.generated: dict[str, Mod] = {}
        # A test root moved under `<pkg>/tests/<area>/` joins the area binary, whose root `<area>.rs` is generated.
        for s, d in self.plan.rows:
            mo = self.old.module(s)
            pkg = self.old.pkg_of(d)
            if not mo or not mo[1] == () or pkg is None or not mo[0][1].startswith(TARGET_DIRS):
                continue
            rest = d[len(pkg) + 1:].split("/") if pkg else d.split("/")
            if len(rest) >= 3 and rest[0] in TARGET_DIRS:
                root = posixpath.join(pkg, rest[0], rest[1] + ".rs")
                if root not in self.old.files:
                    self.new.files.add(root)
                    self.generated[root] = ((pkg, f"{rest[0]}:{rest[1]}"), (rest[1],))
        for s, d in self.plan.rows:
            mo, mn = self.old.module(s), self.new.module(d)
            if mo and mn and mo != mn and mo[0][0] != "file":
                self.modmap[mo] = mn

    def map_mod(self, m: Mod) -> Mod:
        crate, segs = m
        for k in range(len(segs), -1, -1):
            key = (crate, segs[:k])
            if key in self.modmap:
                c2, s2 = self.modmap[key]
                return (c2, s2 + segs[k:])
        return m

    def read(self, path: str) -> str:
        if path not in self.texts:
            with open(os.path.join(self.repo, path), encoding="utf-8", errors="surrogateescape") as fh:
                self.texts[path] = fh.read()
        return self.texts[path]

    # -- declarations
    def plan_decls(self):
        """Return (removals: file -> [Decl], inserts: file -> [text], generated: path -> [decl texts])."""
        removals: dict[str, list] = {}
        inserts: dict[str, list] = {}
        gen: dict[str, list] = {}
        children: dict[Mod, list] = {}  # new parent -> [(name, vis, cfgs, text)]
        for s, d in self.plan.rows:
            mo, mn = self.old.module(s), self.new.module(d)
            if not mo or not mn or mo == mn or mo[0][0] == "file":
                continue
            old_parent = (mo[0], mo[1][:-1]) if mo[1] else None
            new_parent = (mn[0], mn[1][:-1]) if mn[1] else None
            if old_parent and new_parent and self.map_mod(old_parent) == new_parent and mo[1][-1] == mn[1][-1]:
                continue
            decl = None
            if old_parent:
                pf_old = self.old.module_file(old_parent)
                if pf_old is None:
                    self.report.residue.append(f"{s}: no parent module file for {self._fmt(old_parent)}")
                    continue
                pf = self.fwd.get(pf_old, pf_old)
                text = self.read(pf)
                for dc in find_mod_decls(text, lex(text)):
                    if dc.name == mo[1][-1]:
                        dc.file = pf
                        decl = dc
                        break
                if decl is None:
                    self.report.residue.append(f"{pf}: no `mod {mo[1][-1]};` declaration for {s}")
                    continue
                if "#[path" in decl.text.replace(" ", ""):
                    self.report.residue.append(f"{pf}: `mod {decl.name}` carries `#[path]`; moved as is")
                removals.setdefault(pf, []).append(decl)
            if not new_parent:
                continue
            name = mn[1][-1]
            if decl:
                text = re.sub(r"\bmod\s+" + re.escape(decl.name) + r"\s*;", f"mod {name};", decl.text)
                vis = decl.vis
                # Keep the declaration's reach: private at P is visible in P, which `pub(super)` gives one
                # level below P; anything else widens to `pub(crate)`.
                mp = self.map_mod(old_parent)
                want = vis
                if vis in ("", "pub(self)") and new_parent != mp:
                    want = "pub(super)" if new_parent[0] == mp[0] and new_parent[1][:-1] == mp[1] else "pub(crate)"
                elif vis == "pub(super)" and new_parent != mp:
                    want = "pub(crate)"
                elif vis.startswith("pub(in"):
                    self.report.residue.append(f"{d}: declared `{vis}`; its reach changed with the move")
                if want != vis:
                    text = re.sub(r"(^|\n)(?:pub\s*\([^)]*\)\s*)?mod " + name + ";",
                                  lambda m: m.group(1) + want + " mod " + name + ";", text)
                    vis = want
                cfgs = list(decl.cfgs)
            else:
                text, vis, cfgs = f"mod {name};", "", []
            try:
                cfgs += [c for c in inner_cfgs(self.read(d)) if c not in cfgs]
            except OSError:
                pass
            children.setdefault(new_parent, []).append((name, vis, cfgs, text))
        # Place each child in its new parent, generating grouping modules bottom-up.
        pending = sorted(children, key=lambda m: -len(m[1]))
        done = set()
        while pending:
            parent = pending.pop(0)
            if parent in done:
                continue
            done.add(parent)
            kids = sorted(children[parent], key=lambda c: c[0])
            pfile = self.new.module_file(parent)
            if pfile is not None and pfile not in self.generated:
                inserts.setdefault(pfile, []).extend(k[3] for k in kids)
                continue
            gfile = self.new.grouping_file(parent)
            self.generated[gfile] = parent
            self.new.files.add(gfile)
            if parent[0][1].startswith("tests:") and parent[1] == (parent[0][1][6:],):
                if gfile in self.old.files:
                    self.report.residue.append(f"{gfile}: add {', '.join(k[0] for k in kids)} to `mod {parent[1][0]} {{}}`")
                    continue
                common = set.intersection(*(set(k[2]) for k in kids)) if kids else set()
                hdr = "".join(c.replace("#[", "#![", 1) + "\n" for c in sorted(common))
                body = "".join("".join("    " + ln + "\n" for ln in k[3].split("\n")) for k in kids)
                gen.setdefault(gfile, []).append(hdr + f"mod {parent[1][0]} {{\n" + body + "}")
                continue
            gen.setdefault(gfile, []).extend(k[3] for k in kids)
            if not parent[1]:
                common = set.intersection(*(set(k[2]) for k in kids)) if kids else set()
                hdr = "".join(c.replace("#[", "#![", 1) + "\n" for c in sorted(common))
                gen[gfile].insert(0, hdr.rstrip("\n")) if hdr else None
                continue
            gp = (parent[0], parent[1][:-1])
            # The group is declared in gp: a child's `pub(super)` (visible in gp) needs no more than private.
            vis = max((("" if k[1] == "pub(super)" else ("pub(crate)" if k[1].startswith("pub(in") else k[1]))
                       for k in kids), key=vis_rank) if kids else ""
            common = set.intersection(*(set(k[2]) for k in kids)) if kids else set()
            text = "".join(c + "\n" for c in sorted(common)) + (vis + " " if vis else "") + f"mod {parent[1][-1]};"
            children.setdefault(gp, []).append((parent[1][-1], vis, sorted(common), text))
            if gp in done:
                done.discard(gp)
            pending.append(gp)
            pending.sort(key=lambda m: -len(m[1]))
        return removals, inserts, gen

    # -- scopes
    def scopes(self, text: str, toks: list[Tok], file_mod: Mod | None, layout: Layout) -> list[Scope]:
        segs = file_mod[1] if file_mod else ()
        root = Scope(segs, 0, len(text), None)
        out = [root]
        stack = [(root, 0)]
        depth = 0
        code = [t for t in toks if t.kind != "comment"]
        k = 0
        while k < len(code):
            t = code[k]
            if t.kind == "ident" and t.text == "macro_rules" and k + 1 < len(code) and code[k + 1].text == "!":
                k = self._skip_group(code, k + 2) if code[k + 2].kind != "ident" else self._skip_group(code, k + 3)
                continue
            if t.text == "{":
                depth += 1
            elif t.text == "}":
                depth -= 1
                if len(stack) > 1 and stack[-1][1] == depth:
                    sc, _ = stack.pop()
                    sc.end = t.end
            elif t.kind == "ident" and t.text == "mod" and k + 2 < len(code) and code[k + 1].kind == "ident":
                name = code[k + 1].text
                stack[-1][0].mods.add(name)
                if code[k + 2].text == "{":
                    sc = Scope(stack[-1][0].segs + (name,), code[k + 2].start, len(text), stack[-1][0])
                    out.append(sc)
                    stack.append((sc, depth))
                    depth += 1
                    k += 3
                    continue
            k += 1
        return out

    @staticmethod
    def _skip_group(code: list[Tok], k: int) -> int:
        if k >= len(code) or code[k].text not in "([{":
            return k
        opn = code[k].text
        cls = {"(": ")", "[": "]", "{": "}"}[opn]
        depth = 0
        while k < len(code):
            if code[k].text == opn:
                depth += 1
            elif code[k].text == cls:
                depth -= 1
                if depth == 0:
                    return k + 1
            k += 1
        return k

    @staticmethod
    def scope_at(scopes: list[Scope], pos: int) -> Scope:
        best = scopes[0]
        for sc in scopes[1:]:
            if sc.start <= pos < sc.end and len(sc.segs) >= len(best.segs):
                best = sc
        return best

    def resolve_segs(self, segs: list[str], scope: Scope, crate) -> tuple[str, Mod | None, int]:
        """(kind, absolute module path, number of leading segments consumed by the root)."""
        first = segs[0]
        if first == "" and len(segs) > 1 and segs[1] in self.libs:
            return "lib", (self.libs[segs[1]], tuple(segs[2:])), 2
        if crate is None:
            if first in self.libs:
                return "lib", (self.libs[first], tuple(segs[1:])), 1
            return "none", None, 0
        if first == "crate":
            return "crate", (crate, tuple(segs[1:])), 1
        if first == "self":
            return "self", (crate, scope.segs + tuple(segs[1:])), 1
        if first == "super":
            n = 0
            while n < len(segs) and segs[n] == "super":
                n += 1
            if n > len(scope.segs):
                return "none", None, 0
            return "super", (crate, scope.segs[:len(scope.segs) - n] + tuple(segs[n:])), n
        sc = scope
        if first in sc.mods:
            return "bare", (crate, sc.segs + tuple(segs)), 0
        if first in sc.binds:
            m, _, _ = sc.binds[first]
            return "bind", (m[0], m[1] + tuple(segs[1:])), 1
        for g in sc.globs:
            if g == (crate, sc.segs[:-1]) and sc.parent and first in sc.parent.mods:
                return "bare", (crate, sc.parent.segs + tuple(segs)), 0
        if first in self.libs and crate != self.libs[first]:
            return "lib", (self.libs[first], tuple(segs[1:])), 1
        return "none", None, 0

    def express(self, kind: str, old_abs: Mod, new_abs: Mod, segs: list[str], new_crate, scope_new: tuple,
                scope: Scope) -> str | None:
        """The text for `new_abs`, or None when the original text still denotes it."""
        crate2, s2 = new_abs
        if kind in ("lib",):
            lead = "::" if segs[0] == "" else ""
            if crate2 == new_crate:
                return "::".join(("crate",) + s2)
            text = lead + "::".join((self.lib_names.get(crate2, "?"),) + s2)
            return None if text == "::".join(segs) else text
        # Would the original text denote new_abs from the new location?
        denote = None
        if crate2 == new_crate:
            if kind == "crate":
                denote = (new_crate, tuple(segs[1:]))
            elif kind == "self":
                denote = (new_crate, scope_new + tuple(segs[1:]))
            elif kind == "super":
                n = sum(1 for s in segs if s == "super")
                if n <= len(scope_new):
                    denote = (new_crate, scope_new[:len(scope_new) - n] + tuple(segs[n:]))
            elif kind == "bare":
                if segs[0] in scope.mods and segs[0] not in self._lost.get(id(scope), set()):
                    denote = (new_crate, scope_new + tuple(segs))
        if kind == "bind":
            # The binding keeps its name (pass 2 aliases a renamed module), so it denotes its new target.
            newb = self.map_mod(scope.binds[segs[0]][0])
            denote = (newb[0], newb[1] + tuple(segs[1:]))
        if denote == new_abs:
            return None
        if crate2 == new_crate:
            return "::".join(("crate",) + s2)
        if crate2 in self.lib_names:
            return "::".join((self.lib_names[crate2],) + s2)
        return False  # type: ignore[return-value]

    def rewrite_rs(self, path_new: str, text: str, removals: list[Decl], inserts: list[str]) -> str:
        path_old = self.back.get(path_new, path_new)
        if path_new in self.generated:
            return text
        mod_old = self.old.module(path_old)
        mod_new = self.new.module(path_new)
        crate_old = mod_old[0] if mod_old and mod_old[0][0] != "file" else None
        crate_new = mod_new[0] if mod_new and mod_new[0][0] != "file" else None
        if crate_old is None and mod_old:
            crate_old = mod_old[0]
            crate_new = mod_new[0] if mod_new else None
        toks = lex(text)
        scopes = self.scopes(text, toks, mod_old, self.old)
        self._lost = {}
        removed_names = {d.name for d in removals}
        self._lost[id(scopes[0])] = removed_names
        code = [t for t in toks if t.kind != "comment"]
        edits: list[tuple[int, int, str]] = []
        uses: list[tuple[UseStmt, Scope]] = []
        use_spans: list[tuple[int, int]] = []
        # pass 1: use statements, bindings
        k = 0
        macro_spans = []
        while k < len(code):
            t = code[k]
            if t.kind == "ident" and t.text == "macro_rules" and k + 1 < len(code) and code[k + 1].text == "!":
                e = self._skip_group(code, k + 3 if k + 2 < len(code) and code[k + 2].kind == "ident" else k + 2)
                macro_spans.append((t.start, code[e - 1].end if e - 1 < len(code) else len(text)))
                k = e
                continue
            if t.kind == "ident" and t.text == "use" and (k == 0 or code[k - 1].text != "::"):
                stmt, j = parse_use(code, k)
                sc = self.scope_at(scopes, t.start)
                uses.append((stmt, sc))
                use_spans.append((stmt.start, stmt.end))
                for lf in stmt.leaves:
                    if lf.glob or not lf.segs:
                        if lf.glob and lf.segs:
                            kind, ab, _ = self.resolve_segs(lf.segs, sc, crate_old)
                            if ab:
                                sc.globs.append(ab)
                        continue
                    name = lf.alias or lf.segs[-1]
                    if name == "_":
                        continue
                    kind, ab, _ = self.resolve_segs(lf.segs, sc, crate_old) if lf.segs[0] != name or \
                        lf.segs[0] in ("crate", "self", "super") or len(lf.segs) > 1 else ("none", None, 0)
                    if ab and self.map_mod(ab) != ab and self._is_module(ab):
                        sc.binds[name] = (ab, lf.segs[-1], True)  # pass 2 keeps the name with an alias
                k = j + 1
                continue
            k += 1
        # pass 2: rewrite use statements
        for stmt, sc in uses:
            if any(a <= stmt.start < b for a, b in macro_spans):
                continue
            if not stmt.ok:
                if self._mentions_moved(text[stmt.start:stmt.end]):
                    self.report.use_unparsed.append(f"{path_new}:{text.count(chr(10), 0, stmt.start) + 1}")
                continue
            scope_new = (mod_new[1] if mod_new else ()) + sc.segs[len(mod_old[1]) if mod_old else 0:]
            changed = False
            out = []
            for lf in stmt.leaves:
                segs = lf.segs
                if not segs:
                    out.append((segs, lf.alias, lf.glob))
                    continue
                kind, ab, _ = self.resolve_segs(segs, sc, crate_old)
                if not ab:
                    out.append((segs, lf.alias, lf.glob))
                    continue
                nab = self.map_mod(ab)
                txt = self.express(kind, ab, nab, segs, crate_new, scope_new, sc)
                if txt is False:
                    self.report.unexpressible.append(f"{path_new}: {'::'.join(segs)}")
                    out.append((segs, lf.alias, lf.glob))
                elif txt is None:
                    out.append((segs, lf.alias, lf.glob))
                else:
                    changed = True
                    newsegs = txt.split("::") if not txt.startswith("::") else [""] + txt[2:].split("::")
                    alias = lf.alias
                    # A renamed module keeps its old binding name, so every use of it in scope still resolves.
                    if alias is None and not lf.glob and newsegs[-1] != segs[-1]:
                        alias = segs[-1]
                    out.append((newsegs, alias, lf.glob))
            if changed:
                edits.append((stmt.start, stmt.end, "use " + render_use(out)))
                self.report.paths += 1
        # pass 3: paths in code, doc comments and comments
        k = 0
        while k < len(toks):
            t = toks[k]
            if t.kind == "comment":
                new = self._rewrite_comment(t, scopes, crate_old, crate_new, mod_old, mod_new)
                if new is not None:
                    edits.append((t.start, t.end, new))
                k += 1
                continue
            if t.kind != "ident" and not (t.text == "::" and k + 1 < len(toks) and toks[k + 1].kind == "ident"):
                k += 1
                continue
            prev = toks[k - 1] if k else None
            if prev is not None and prev.text == "::":
                k += 1
                continue
            if any(a <= t.start < b for a, b in use_spans) or any(a <= t.start < b for a, b in macro_spans):
                k += 1
                continue
            segs, spans, j = [], [], k
            if t.text == "::":
                segs.append("")
                spans.append(t)
                j += 1
            while j < len(toks) and toks[j].kind == "ident":
                segs.append(toks[j].text)
                spans.append(toks[j])
                if j + 2 < len(toks) and toks[j + 1].text == "::" and toks[j + 2].kind == "ident":
                    j += 2
                    continue
                j += 1
                break
            if len([s for s in segs if s]) < 2:
                k = max(j, k + 1)
                continue
            sc = self.scope_at(scopes, t.start)
            kind, ab, _ = self.resolve_segs(segs, sc, crate_old)
            if ab and kind != "none":
                nab = self.map_mod(ab)
                scope_new = (mod_new[1] if mod_new else ()) + sc.segs[len(mod_old[1]) if mod_old else 0:]
                if nab != ab or kind in ("self", "super", "bare", "bind") or crate_old != crate_new:
                    # Resolve the deepest module prefix only: an item path keeps its tail.
                    txt = self.express(kind, ab, nab, segs, crate_new, scope_new, sc)
                    if txt is False:
                        self.report.unexpressible.append(f"{path_new}: {'::'.join(segs)}")
                    elif txt is not None:
                        edits.append((spans[0].start, spans[-1].end, txt))
                        self.report.paths += 1
            k = max(j, k + 1)
        # pass 3b: `pub(super)` at a moved file's top level aims at its old parent; keep that reach.
        if mod_old and mod_new and mod_old[1] and mod_new[1] and path_new in self.back:
            mp = self.map_mod((mod_old[0], mod_old[1][:-1]))
            if mp != (mod_new[0], mod_new[1][:-1]) and mp[0] == mod_new[0]:
                # `pub(in P)` needs P to be an ancestor of the new module; otherwise widen to the crate.
                inside = mod_new[1][:len(mp[1])] == mp[1]
                vis = "pub(crate)" if not mp[1] or not inside else "pub(in " + "::".join(("crate",) + mp[1]) + ")"
                for k in range(len(code) - 3):
                    if code[k].text == "pub" and code[k + 1].text == "(" and code[k + 2].text == "super" \
                            and code[k + 3].text == ")" and self.scope_at(scopes, code[k].start) is scopes[0]:
                        edits.append((code[k].start, code[k + 3].end, vis))
                        self.report.visibility += 1
        # pass 4: #[path] and include_*! arguments, strings in tests
        self._rewrite_strings(path_old, path_new, toks, edits)
        # declarations
        for d in removals:
            edits.append((d.start, d.end, ""))
        if inserts:
            pos = self._insert_pos(text, toks, inserts)
            for p, block in pos:
                edits.append((p, p, block))
        return apply_edits(text, edits)

    def _is_module(self, ab: Mod) -> bool:
        crate, segs = ab
        for k in range(len(segs), -1, -1):
            if (crate, segs[:k]) in self.modmap:
                return k == len(segs)
        return False

    def _mentions_moved(self, s: str) -> bool:
        names = {m[1][-1] for m in self.modmap if m[1]}
        return any(re.search(r"\b" + re.escape(n) + r"\b", s) for n in names)

    def _insert_pos(self, text: str, toks: list[Tok], inserts: list[str]) -> list[tuple[int, str]]:
        decls = find_mod_decls(text, toks)
        out = []
        for ins in sorted(inserts, key=lambda s: re.search(r"mod (\w+);", s).group(1)):
            name = re.search(r"mod (\w+);", ins).group(1)
            live = [d for d in decls if not any("test" in c for c in d.cfgs)] or decls
            before = [d for d in live if d.name < name]
            if before:
                p = max(before, key=lambda d: d.name).end
            elif live:
                p = min(d.start for d in live)
            else:
                p = self._header_end(text, toks)
            out.append((p, ins + "\n"))
        return out

    @staticmethod
    def _header_end(text: str, toks: list[Tok]) -> int:
        """The line end after the leading inner attributes and comments."""
        p, k = 0, 0
        while k < len(toks):
            t = toks[k]
            if t.kind == "comment":
                p, k = t.end, k + 1
                continue
            if t.text == "#" and k + 2 < len(toks) and toks[k + 1].text == "!" and toks[k + 2].text == "[":
                depth, j = 0, k + 2
                while j < len(toks):
                    depth += toks[j].text == "["
                    depth -= toks[j].text == "]"
                    if depth == 0:
                        break
                    j += 1
                p, k = toks[j].end, j + 1
                continue
            break
        nl = text.find("\n", p)
        return len(text) if nl == -1 else nl + 1

    _CMT_PATH = re.compile(r"(?<![\w:])((?:::)?[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+)")

    def _rewrite_comment(self, t: Tok, scopes, crate_old, crate_new, mod_old, mod_new) -> str | None:
        body = t.text
        changed = False

        def sub(m: re.Match) -> str:
            nonlocal changed
            p = m.group(1)
            segs = p.split("::") if not p.startswith("::") else [""] + p[2:].split("::")
            sc = self.scope_at(scopes, t.start)
            kind, ab, _ = self.resolve_segs(segs, sc, crate_old)
            if not ab or kind == "none" or (t.sub == "plain" and kind not in ("crate", "lib")):
                return p
            # A test binary's comment may name the library's module as `crate::x` (prose about `src/`):
            # rewrite it only when `x` is a module of the test crate itself.
            if (segs[0] == "crate" and len(segs) > 1 and crate_old and crate_old[1] not in ("lib", "bin:main")
                    and not self.old.has_module(crate_old, segs[1])):
                return p
            nab = self.map_mod(ab)
            scope_new = (mod_new[1] if mod_new else ()) + sc.segs[len(mod_old[1]) if mod_old else 0:]
            txt = self.express(kind, ab, nab, segs, crate_new, scope_new, sc)
            if not txt:
                return p
            changed = True
            return txt

        new = self._CMT_PATH.sub(sub, body)
        new = self._cite(new)
        if new != body:
            self.report.paths += 1
            return new
        return None

    _CITE = re.compile(r"(?:(?<=\.\./)|(?<![\w./-]))((?:apps|crates|fuzz|tools)/[A-Za-z0-9_./-]*[A-Za-z0-9_/])")

    def _cite(self, s: str) -> str:
        def sub(m: re.Match) -> str:
            p = m.group(1)
            q = map_file(self.fwd, self.plan.dir_map, p)
            return q

        return self._CITE.sub(sub, s)

    def _rewrite_strings(self, path_old: str, path_new: str, toks: list[Tok], edits: list) -> None:
        pkg = self.old.pkg_of(path_old) or ""
        in_tests = "/tests/" in "/" + path_new[len(pkg):] + "/" if pkg is not None else False
        guard = any(h in path_old for h in GUARD_HINTS)
        code = [t for t in toks if t.kind != "comment"]
        for k, t in enumerate(code):
            if t.kind != "str":
                continue
            span = str_value(t)
            if span is None:
                continue
            a, b = span
            val = t.text[a - t.start:len(t.text) - (t.end - b)]
            prev = code[k - 1].text if k else ""
            prev2 = code[k - 2].text if k > 1 else ""
            is_include = prev == "(" and prev2 == "!" and k > 2 and code[k - 3].text in (
                "include_str", "include_bytes", "include")
            is_path_attr = prev == "=" and prev2 == "path" and k > 2 and code[k - 3].text == "["
            if is_include or is_path_attr:
                od = posixpath.dirname(path_old)
                tgt = posixpath.normpath(posixpath.join(od, val))
                ntgt = map_file(self.fwd, self.plan.dir_map, tgt)
                nval = posixpath.relpath(ntgt, posixpath.dirname(path_new))
                if not nval.startswith("."):
                    nval = nval
                if posixpath.normpath(posixpath.join(posixpath.dirname(path_new), val)) != ntgt:
                    edits.append((a, b, nval))
                    self.report.includes.append(f"{path_new}: {val} -> {nval}")
                continue
            if " " in val or "/" not in val:
                continue
            nval = None
            for base in ((pkg + "/") if pkg else "", ""):
                cand = base + val
                # Outside `tests/`, only a string naming a mapped file exactly (a source-scan unit test's table).
                q = map_file(self.fwd, self.plan.dir_map, cand) if in_tests else self.fwd.get(cand, cand)
                if q != cand:
                    nval = q[len(base):] if q.startswith(base) else None
                    break
            if nval and nval != val:
                edits.append((a, b, nval))
                line = f"{path_new}: \"{val}\" -> \"{nval}\""
                (self.report.guard_strings if guard else self.report.strings).append(line)

    # -- text files
    def rewrite_text(self, path: str, text: str) -> str:
        new = self._cite(text)
        if posixpath.basename(path) == "clippy.toml":
            def sub(m: re.Match) -> str:
                segs = m.group(0).split("::")
                if segs[0] not in self.libs:
                    return m.group(0)
                ab = (self.libs[segs[0]], tuple(segs[1:]))
                nab = self.map_mod(ab)
                return "::".join((segs[0],) + nab[1]) if nab != ab else m.group(0)
            new = re.sub(r"\b[a-z_][a-z0-9_]*(?:::[A-Za-z_*][A-Za-z0-9_*]*)+", sub, new)
        if new != text:
            self.report.texts[path] = sum(1 for a, b in zip(text.splitlines(), new.splitlines()) if a != b)
        return new


def apply_edits(text: str, edits: list[tuple[int, int, str]]) -> str:
    seen: set = set()
    uniq = [e for e in edits if not (e in seen or seen.add(e))]
    # Stable: edits at one offset keep the order they were made in (sorted declarations stay sorted).
    edits = sorted(uniq, key=lambda e: (e[0], -(e[1] - e[0])))
    kept: list[tuple[int, int, str]] = []
    for e in edits:
        if kept and e[0] < kept[-1][1] and e[1] > e[0]:
            continue  # inside a wider edit (a removed declaration)
        if kept and e[0] < kept[-1][1] and e[1] == e[0] and e[0] > kept[-1][0]:
            continue
        kept.append(e)
    out = []
    pos = 0
    for a, b, t in sorted(kept, key=lambda e: (e[0], e[1] - e[0] > 0)):
        if a < pos:
            continue
        out.append(text[pos:a])
        out.append(t)
        pos = b
    out.append(text[pos:])
    return "".join(out)


def cmd_rewrite(repo: str, mapping: str) -> Report:
    if git(repo, "diff", "--name-only") or git(repo, "ls-files", "--others", "--exclude-standard"):
        raise Fail("the work tree is not clean")
    # The move is either commit 1 (HEAD) or staged on HEAD (`move --no-commit`, when hooks refuse commit 1).
    staged = bool(git(repo, "diff", "--cached", "--name-only"))
    base = "HEAD" if staged else "HEAD~1"
    old_files = ls_files(repo, base)
    plan = resolve(parse_mapping(mapping), old_files)
    _check_r100(repo, plan, *(("--cached",) if staged else ("HEAD~1", "HEAD")))
    new_files = ls_files(repo)
    rw = Rewriter(repo, plan, old_files, new_files)
    removals, inserts, gen = rw.plan_decls()
    print(f"module-path map: {len(rw.modmap)} modules")
    for mo, mn in sorted(rw.modmap.items()):
        print(f"  {rw._fmt(mo)} -> {rw._fmt(mn)}")
    changed: dict[str, str] = {}
    for f in new_files:
        if f.endswith(".rs"):
            try:
                text = rw.read(f)
            except (OSError, UnicodeDecodeError):
                continue
            new = rw.rewrite_rs(f, text, removals.get(f, []), inserts.get(f, []))
            if new != text:
                changed[f] = new
        elif _is_text(f):
            try:
                text = rw.read(f)
            except (OSError, UnicodeDecodeError):
                continue
            new = rw.rewrite_text(f, text)
            if new != text:
                changed[f] = new
    for gfile, items in sorted(gen.items()):
        body = "\n".join(i for i in items if i) + "\n"
        changed[gfile] = body
        rw.report.generated.append(gfile)
    for f, t in changed.items():
        full = os.path.join(repo, f)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "w", encoding="utf-8", errors="surrogateescape") as fh:
            fh.write(t)
        if f.endswith(".rs") and f not in rw.generated:
            stripped = re.sub(r"//[^\n]*|/\*.*?\*/|#!\[[^\]]*\]", "", t, flags=re.S).strip()
            if not stripped:
                rw.report.residue.append(f"{f}: no items left (delete it and its `mod`)")
    if changed:
        git(repo, "add", "--", *sorted(changed))
    _print_report(rw.report, changed)
    return rw.report


def _is_text(f: str) -> bool:
    if f.startswith(TEXT_SKIP) or "proptest-regressions" in f:
        return False
    if "/tests/fixtures/" in f and not f.endswith(".py"):
        return False
    base = posixpath.basename(f)
    return posixpath.splitext(f)[1] in TEXT_EXT or base in ("AGENTS.md", "CONTRIBUTING.md", "CODEOWNERS")


def _fmt_mod(self, m: Mod) -> str:
    (pkg, kind), segs = m
    return f"{pkg}[{kind}]::" + "::".join(segs) if segs else f"{pkg}[{kind}]"


Rewriter._fmt = _fmt_mod


def _print_report(r: Report, changed: dict) -> None:
    print(f"rewrite: {len(changed)} files changed, {r.paths} path edits, {r.visibility} `pub(super)` re-aimed, "
          f"{len(r.generated)} generated")
    for g in r.generated:
        print(f"  generated {g}")
    sections = [
        ("strings rewritten inside guard files (review each)", r.guard_strings),
        ("strings rewritten in tests", r.strings),
        ("#[path] / include_*! re-relativized", r.includes),
        ("use trees the parser could not handle (residue)", r.use_unparsed),
        ("paths with no expressible new form (residue)", r.unexpressible),
        ("declarations to check by hand (residue)", r.residue),
    ]
    for title, items in sections:
        if items:
            print(f"{title}: {len(items)}")
            for i in items:
                print(f"  {i}")
    if r.texts:
        print(f"text files with rewritten citations: {len(r.texts)}")
        for f, n in sorted(r.texts.items()):
            print(f"  {f} ({n} lines)")
    print("expected residue kinds (fix what `cargo check --workspace --all-targets` reports):")
    for k in EXPECTED_RESIDUE:
        print(f"  - {k}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="layout_move", description=__doc__.split("\n")[1])
    ap.add_argument("cmd", choices=["check", "move", "rewrite", "run", "squash-check"])
    ap.add_argument("mapping")
    ap.add_argument("--repo", default=None, help="the repository root (default: the current one)")
    ap.add_argument("-m", "--message", default=None, help="commit 1's message")
    ap.add_argument("--base", default="origin/main", help="squash-check's base")
    ap.add_argument("--no-commit", action="store_true", help="stage the R100 move without committing it")
    a = ap.parse_args(argv)
    repo = a.repo or git(os.getcwd(), "rev-parse", "--show-toplevel").strip()
    mapping = a.mapping if os.path.isabs(a.mapping) or os.path.exists(a.mapping) else os.path.join(repo, a.mapping)
    try:
        if a.cmd == "check":
            cmd_check(repo, mapping)
        elif a.cmd == "move":
            cmd_move(repo, mapping, a.message, not a.no_commit)
        elif a.cmd == "rewrite":
            cmd_rewrite(repo, mapping)
        elif a.cmd == "run":
            cmd_move(repo, mapping, a.message, not a.no_commit)
            cmd_rewrite(repo, mapping)
        else:
            return cmd_squash_check(repo, mapping, a.base)
    except Fail as e:
        print(f"FAIL: {e}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
