"""The path-shaped layout rules of docs/contributing/module-layout.md (RFC-0054 R5, D-097).

`ruse docs check` runs `run()`. Each rule reads paths, or the source text where a path is not enough; an
error names the file and the rule:

  P1 (M1)        no `foo.rs` beside a `foo/` directory under `<crate>/src/`: a module with children is
                 `foo/mod.rs`.
  P1 undeclared  every `.rs` under `<crate>/src/` is declared by a `mod` (`exemptions._declarations`).
  P1 behaviour   (M2′) `mod.rs` and `lib.rs` under `src/` hold no behaviour: the count of `fn` bodies, `impl`
                 blocks, `macro_rules!` and inline `mod {}` in the file, comments and literals blanked.
  P2 (U4)        no `*_tests.rs`, `test.rs` or `unit_tests` under `<crate>/src/`: test-only files sit under a
                 `tests/` directory or are named `tests.rs`.
  P3 (R3)        `<crate>/tests/` holds only area roots `<area>.rs` with their folder `<area>/`, `support/`,
                 `fixtures/` and seed files, and no `main.rs` anywhere under it.
  P4 (R4)        each entry of `<crate>/src/` has a row in the doc's Source tables, and each charted folder
                 holds only the subfolders its row lists (`tests/` hubs aside).
  P5 N3          no stem that is, starts with `<parent>_` or ends with `_<parent>` (stutter).
  P5 N4          no generic stem (`GENERIC`).
  P5 N6          no two non-test code files of one crate share their module path's last two segments.
  P5 N7          no three siblings whose stems share a `_` token in the same position (`_pty`/`_tests` set
                 aside first; `tests` never counts).
  P7             `#[path]` (and `cfg_attr(…, path = …)`) only at a site the doc lists, keyed `<file> → <target>`.

N3, N4 and N7 read `src/`, `tests/` and `benches/`; P7 reads every `.rs` of the crate.

Exceptions are rows of the doc. A permanent row is `| `<path>` | <rule> | <reason> |`, outside the ratchet
block. A ratchet row is `| `<path>` | <rule> | <ceiling> |` inside it: the file's count may not exceed the
ceiling. A row that matches no violation fails, so neither table can go stale. `write=True` lowers each
ceiling to its count and removes the rows at 0; it never adds a row. `seed()` adds rows, for a new rule
kind's first landing only (a D-097 amendment).
"""
from __future__ import annotations

import os
import re

from rusekit.arch import exemptions, rust_attrs, source_scan
from rusekit.gov.rust_discipline import strip_comments_strings

DOC = "docs/contributing/module-layout.md"
CRATES = ("crates/core", "apps/tui")
TEST_DIRS = {"support", "fixtures"}
SEED = ".proptest-regressions"
GENERIC = frozenset({"util", "utils", "misc", "common", "helpers", "helper", "stuff", "impl", "base", "shared"})
NAMED_DIRS = ("src", "tests", "benches")
ROLE_STEMS = {"mod", "lib", "main", "tests"}
RATCHET_BEGIN = "<!-- module-layout ratchet: begin -->"
RATCHET_END = "<!-- module-layout ratchet: end -->"
_RULE = r"P\d(?: [A-Za-z0-9]+)?"
ROW = re.compile(rf"^\| `([^`]+)` \| ({_RULE}) \| (.*?) \|[ \t]*$", re.M)
CHART = re.compile(r"^\| `((?:crates|apps)/[a-z_]+/src/[^`\s]*)` \| (?!P\d)[^|\n]* \|[ \t]*([^|\n]*?)[ \t]*\|[ \t]*$", re.M)

_FN = re.compile(r"\bfn\s+[A-Za-z_]\w*")
_IMPL = re.compile(r"(?:\A|(?<=[;{}\]]))\s*(?:(?:pub(?:\s*\([^)]*\))?|unsafe|default)\s+)*impl\b")
_MACRO = re.compile(r"\bmacro_rules\s*!")
_INLINE_MOD = re.compile(r"\bmod\s+[A-Za-z_]\w*\s*\{")


def _walk(root: str, top: str):
    for d, dirs, files in os.walk(os.path.join(root, top)):
        dirs[:] = sorted(x for x in dirs if x != "target" and not x.startswith("."))
        rel = os.path.relpath(d, root).replace(os.sep, "/")
        yield rel, list(dirs), sorted(f for f in files if not f.startswith("."))


def _entries(root: str, rel: str) -> list[str]:
    return sorted(e for e in os.listdir(os.path.join(root, rel)) if not e.startswith("."))


def _read(root: str, rel: str) -> str:
    with open(os.path.join(root, rel), encoding="utf-8") as fh:
        return fh.read()


def behaviour(src: str) -> int:
    """The behaviour items of a source: `fn` with a body, `impl` blocks, `macro_rules!`, inline `mod {}`."""
    blank = strip_comments_strings(src)
    n = 0
    for m in _FN.finditer(blank):
        depth = 0
        for ch in blank[m.end():]:
            if ch in "([":
                depth += 1
            elif ch in ")]":
                depth -= 1
            elif depth <= 0 and ch in "{;":
                n += ch == "{"
                break
    return n + len(_IMPL.findall(blank)) + len(_MACRO.findall(blank)) + len(_INLINE_MOD.findall(blank))


def _tokens(stem: str) -> tuple[str, str]:
    for suffix in ("_pty", "_tests"):
        if stem.endswith(suffix):
            stem = stem[: -len(suffix)]
    parts = stem.split("_")
    return parts[0], parts[-1]


def _naming(root: str, crate: str) -> list[tuple[str, str, str]]:
    """P5 N3, N4 and N7 over the folders of one crate."""
    out = []
    for top in NAMED_DIRS:
        if not os.path.isdir(os.path.join(root, crate, top)):
            continue
        for d, dirs, files in _walk(root, f"{crate}/{top}"):
            parent = os.path.basename(d)
            stems = {f[:-3] for f in files if f.endswith(".rs")}
            names = {n: (f"{d}/{n}.rs" if n in stems else f"{d}/{n}/") for n in sorted(set(dirs) | stems)
                     if n not in ROLE_STEMS}
            groups: dict[tuple[str, str], list[str]] = {}
            for n, p in names.items():
                if n == parent or n.startswith(parent + "_") or n.endswith("_" + parent):
                    out.append((p, "P5 N3", f"`{p}` repeats its folder's name `{parent}` (N3)"))
                if n in GENERIC:
                    out.append((p, "P5 N4", f"`{p}` is a generic name; name it for what it holds (N4)"))
                first, last = _tokens(n)
                for pos, tok in (("first", first), ("last", last)):
                    if tok != "tests":
                        groups.setdefault((pos, tok), []).append(n)
            for (pos, tok), members in sorted(groups.items()):
                if len(members) >= 3:
                    for n in members:
                        out.append((names[n], "P5 N7", f"`{names[n]}`: {', '.join(members)} share `{tok}` "
                                    f"in {pos} position; group them in `{d}/{tok}/` (N7)"))
    return out


def _code_key(rel: str) -> str | None:
    if source_scan._TEST_FILE.search(rel):
        return None
    inner = rel.split("/src/", 1)[1]
    if inner in ("lib.rs", "main.rs"):
        return None
    segs = inner[:-3].split("/")
    if segs[-1] == "mod":
        segs = segs[:-1]
    return "/".join(segs[-2:])


def _paths(root: str, crate: str) -> list[tuple[str, str, str]]:
    """P7: every `#[path]` site of one crate, as `<file> → <target>`."""
    out = []
    for d, _, files in _walk(root, crate):
        for f in files:
            if not f.endswith(".rs"):
                continue
            rel = f"{d}/{f}"
            src = _read(root, rel)
            if "path" not in src:
                continue
            for a in rust_attrs.attributes(src, strip_comments_strings(src)):
                metas = a.meta.args[1:] if a.meta.path == "cfg_attr" and a.meta.args else [a.meta]
                for m in metas:
                    if m.path == "path" and m.value is not None:
                        target = os.path.normpath(os.path.join(d, m.value)).replace(os.sep, "/")
                        key = f"{rel} → {target}"
                        out.append((key, "P7", f"`#[path]` at `{key}` is not a listed site; declare the module "
                                    "where it lives, or add a row with its reason (P7)"))
    return out


def charts(text: str) -> dict[str, set[str]]:
    """`{top-level entry path: the subfolders its row lists}` from the doc's Source tables."""
    return {m.group(1): set(re.findall(r"`([^`]+)`", m.group(2))) for m in CHART.finditer(text)}


def _placement(root: str, crate: str, chart: dict[str, set[str]]) -> tuple[list, list[str]]:
    """P4 for one crate: (violations, stale-row errors)."""
    src = f"{crate}/src"
    out, stale = [], []
    present = {f"{src}/{e}/" if os.path.isdir(os.path.join(root, src, e)) else f"{src}/{e}"
               for e in _entries(root, src)}
    for p in sorted(present):
        if p not in chart:
            out.append((p, "P4", f"`{p}` has no row in the Source tables of {DOC}: place it in a charted "
                        "folder, or chart it (R4.3)"))
            continue
        if p.endswith("/"):
            subs = {e for e in _entries(root, p) if os.path.isdir(os.path.join(root, p, e))}
            for s in sorted(subs - chart[p] - {"tests"}):
                out.append((f"{p}{s}/", "P4", f"`{p}{s}/` is not a subfolder its row `{p}` lists in {DOC} (R4)"))
            for s in sorted(chart[p] - subs):
                stale.append(f"{DOC}: the Source row `{p}` lists `{s}`, which is not a subfolder; remove it")
    for p in sorted(k for k in chart if k.startswith(src + "/") and k not in present):
        stale.append(f"{DOC}: the Source row `{p}` is not an entry of `{src}/`; remove it")
    return out, stale


Violation = tuple[str, str, str, int]


def violations(root: str, chart: dict[str, set[str]] | None = None) -> tuple[list[Violation], list[str]]:
    """((path, rule, message, count) for each violation of P1-P5 and P7, stale Source-row errors). P4 runs
    only when `chart` is given."""
    out: list[Violation] = []
    stale: list[str] = []

    def one(items):
        out.extend((p, r, m, 1) for p, r, m in items)

    for crate in CRATES:
        src = f"{crate}/src"
        if os.path.isdir(os.path.join(root, src)):
            rs: list[str] = []
            for d, dirs, files in _walk(root, src):
                for f in files:
                    p = f"{d}/{f}"
                    if f.endswith(".rs"):
                        rs.append(p)
                    if f.endswith(".rs") and f[:-3] in dirs:
                        one([(p, "P1", f"`{p}` beside `{d}/{f[:-3]}/`: make it `{d}/{f[:-3]}/mod.rs` (M1)")])
                    if f.endswith("_tests.rs") or f in ("test.rs", "unit_tests.rs"):
                        one([(p, "P2", f"`{p}`: a test-only file goes under `tests/` or is `tests.rs` (U4)")])
                if os.path.basename(d) == "unit_tests":
                    one([(d + "/", "P2", f"`{d}/`: a test hub is `tests/` (U3)")])
            sources = {p: _read(root, p) for p in rs}
            declared = {t for p, s in sources.items() for t, _, _ in exemptions._declarations(p, s)}
            keys: dict[str, list[str]] = {}
            for p in rs:
                if p not in declared and p not in (f"{src}/lib.rs", f"{src}/main.rs"):
                    one([(p, "P1 undeclared", f"`{p}` is declared by no `mod`; declare it or delete it (P1)")])
                if os.path.basename(p) in ("mod.rs", "lib.rs"):
                    n = behaviour(sources[p])
                    if n:
                        out.append((p, "P1 behaviour", f"`{p}` holds {n} behaviour items (`fn`, `impl`, macro, "
                                    "inline `mod`); a `mod.rs` or `lib.rs` holds declarations and data (M2′)", n))
                k = _code_key(p)
                if k is not None:
                    keys.setdefault(k, []).append(p)
            for k, ps in sorted(keys.items()):
                if len(ps) > 1:
                    one([(p, "P5 N6", f"`{p}`: {', '.join(ps)} share the last two segments `{k}` (N6)")
                         for p in ps])
            if chart is not None:
                v, s = _placement(root, crate, chart)
                one(v)
                stale.extend(s)
        one(_naming(root, crate))
        if os.path.isdir(os.path.join(root, crate)):
            one(_paths(root, crate))
        tests = f"{crate}/tests"
        if not os.path.isdir(os.path.join(root, tests)):
            continue
        entries = _entries(root, tests)
        dirs = {e for e in entries if os.path.isdir(os.path.join(root, tests, e))}
        for e in entries:
            p = f"{tests}/{e}"
            if e in dirs:
                if e not in TEST_DIRS and f"{e}.rs" not in entries:
                    one([(p + "/", "P3", f"`{p}/` has no area root `{p}.rs`")])
            elif e.endswith(".rs"):
                if e[:-3] not in dirs:
                    one([(p, "P3", f"`{p}` is a target with no area folder `{p[:-3]}/`")])
            elif not e.endswith(SEED):
                one([(p, "P3", f"`{p}` is not an area root, `support/`, `fixtures/` or a seed file")])
        for d, _, files in _walk(root, tests):
            if "main.rs" in files:
                one([(f"{d}/main.rs", "P3", f"`{d}/main.rs`: an area root is `tests/<area>.rs`")])
    return out, stale


def _split(text: str) -> tuple[str, str, str]:
    """(before, ratchet block, after); the block is empty when the markers are absent."""
    a, b = text.find(RATCHET_BEGIN), text.find(RATCHET_END)
    if a == -1 or b < a:
        return text, "", ""
    a += len(RATCHET_BEGIN)
    return text[:a], text[a:b], text[b:]


def _rows(text: str) -> tuple[set[tuple[str, str]], dict[tuple[str, str], int], list[str]]:
    before, block, after = _split(text)
    permanent = {(m.group(1), m.group(2)) for m in ROW.finditer(before + after)}
    ratchet: dict[tuple[str, str], int] = {}
    errors = []
    for m in ROW.finditer(block):
        if m.group(3).strip().isdigit():
            ratchet[(m.group(1), m.group(2))] = int(m.group(3))
        else:
            errors.append(f"{DOC}: the ratchet row `{m.group(1)}` | {m.group(2)} has no integer ceiling")
    return permanent, ratchet, errors


def render_ratchet(rows: dict[tuple[str, str], int]) -> str:
    lines = ["| Path | Rule | Ceiling |", "| --- | --- | --- |"]
    lines += [f"| `{p}` | {r} | {n} |" for (p, r), n in sorted(rows.items())]
    return "\n" + "\n".join(lines) + "\n"


def _counts(text: str, root: str) -> tuple[dict[tuple[str, str], tuple[str, int]], list[str]]:
    found, stale = violations(root, charts(text))
    counts: dict[tuple[str, str], tuple[str, int]] = {}
    for p, r, msg, n in found:
        prev = counts.get((p, r))
        counts[(p, r)] = (msg, n + (prev[1] if prev else 0))
    return counts, stale


def rewrite(text: str, root: str) -> str:
    """Lower each ratchet ceiling to its count and drop the rows at 0; never add a row."""
    before, block, after = _split(text)
    if not block:
        return text
    _, ratchet, _ = _rows(text)
    counts, _ = _counts(text, root)
    return before + render_ratchet({k: min(c, counts[k][1]) for k, c in ratchet.items() if k in counts}) + after


def seed(text: str, root: str) -> str:
    """The doc with a ratchet row for each violation no row covers: a new rule kind's first landing only."""
    before, block, after = _split(text)
    if not block and RATCHET_BEGIN not in text:
        raise ValueError(f"{DOC} has no ratchet block ({RATCHET_BEGIN} … {RATCHET_END})")
    permanent, ratchet, _ = _rows(text)
    counts, _ = _counts(text, root)
    rows = dict(ratchet)
    rows.update({k: n for k, (_, n) in counts.items() if k not in permanent and k not in rows})
    return before + render_ratchet(rows) + after


def check(text: str, root: str) -> tuple[list[str], list[str]]:
    permanent, ratchet, errors = _rows(text)
    counts, stale = _counts(text, root)
    errors.extend(stale)
    warns = []
    for (path, rule), (msg, n) in sorted(counts.items()):
        if (path, rule) in permanent:
            continue
        ceiling = ratchet.get((path, rule))
        if ceiling is None:
            errors.append(f"{rule}: {msg} (or add a permanent row to {DOC})")
        elif n > ceiling:
            errors.append(f"{rule}: {msg}; {n} is above its ratchet ceiling {ceiling} in {DOC}")
        elif n < ceiling:
            warns.append(f"{DOC}: the ratchet row `{path}` | {rule} can fall from {ceiling} to {n} "
                         "(`ruse docs check --write`)")
    for path, rule in sorted(permanent - counts.keys()):
        errors.append(f"{DOC}: the exception row `{path}` | {rule} matches no violation; remove it")
    for path, rule in sorted(ratchet.keys() - counts.keys()):
        errors.append(f"{DOC}: the ratchet row `{path}` | {rule} matches no violation; remove it "
                      "(`ruse docs check --write`)")
    for path, rule in sorted(ratchet.keys() & permanent):
        errors.append(f"{DOC}: `{path}` | {rule} is both a permanent and a ratchet row; keep one")
    return errors, warns


def run(root: str, write: bool = False) -> tuple[list[str], list[str]]:
    """The (errors, warnings) of the layout rules under `root`. `write` lowers the ratchet first."""
    path = os.path.join(root, DOC)
    with open(path, encoding="utf-8") as fh:
        text = fh.read()
    if write:
        new = rewrite(text, root)
        if new != text:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(new)
            text = new
    return check(text, root)
