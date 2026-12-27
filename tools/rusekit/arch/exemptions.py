"""INV exemption check (RFC-0049 R3 "The exemption rule", slice 0b, D-091).

An invariant gated by clippy (`disallowed-methods` / `disallowed-types` in `clippy.toml`) is held only if
its exemptions are few, visible and stale-proof. clippy itself cannot ask for that, so this check reads
every attribute of every `.rs` file in the repository, by content (not by a list of files), and rejects:

  - **reason**: an `allow` or `expect` naming `clippy::disallowed_methods` or `clippy::disallowed_types`
    without `reason = "INV-<id>: …"`, `<id>` in the registry (docs/invariants/reference-invariants.md);
  - **allow**: such an `allow` in production code, where it must be an `expect` (a stale `expect` fails
    under `-D warnings`). Test crates (`tests/`, `benches/`, `examples/`), test files (`tests.rs`,
    `*_tests.rs`), items under a test-only `cfg` and a `cfg_attr` whose predicate implies `test` are test code;
  - **group**: an `allow` or `expect` of `clippy::style`, `clippy::all` or `warnings` in production code:
    each silences the ban (probed on 1.100.1; `warnings` wherever the crate root does not deny the lint by
    name: test crates, the `ruse` binary, `tools/dupfind`);
  - **renamed**: `renamed_and_removed_lints` allowed in production code: with it, the old names
    `clippy::disallowed_method`/`disallowed_type` silence the ban without a warning (probed). The old names
    count as the ban for every other rule;
  - **scope**: a ban exemption on a `mod`, `impl` or `trait` in production code, which exempts every
    function in it; exempt the one function;
  - **macro**: in production code, an attribute that is a macro metavariable (`#[$m]`), or an `allow`,
    `expect` or `cfg_attr` with a `$` outside a string (`allow(clippy::$g)`, `cfg_attr(all(), $a)`): the
    lint it names is not in the text;
  - **inner**: a module-wide `#![allow|expect(clippy::disallowed_*)]` in production code, except the
    crate-root `#![cfg_attr(test, allow(…))]` (a test crate's file-level allow is test code);
  - **fuzz**: any such exemption under `fuzz/`, which is compiled but never linted, so it is never checked;
  - **test-name**: a `tests.rs`/`*_tests.rs` file under `src/` (trusted as test code by every scan) whose
    `mod` declaration is not test-only, and a production `#[path]` module into a test crate's tree.

`#[cfg_attr(<os>, expect(…))]` is accepted: an `expect` over a call that exists on one OS only is unfulfilled
on the others. Comments are not attributes; the scan blanks them first.

Outside Rust source, the same bypasses are rejected in configuration (`config_errors`): a `clippy.toml` or
`.clippy.toml` other than the root one (it replaces the bans for its crate), a `[lints]` or
`[workspace.lints]` table in a `Cargo.toml` that allows a ban, a group above or `renamed_and_removed_lints`,
`rustflags` in a `.cargo/config.toml` that allow one or cap lints, and `CLIPPY_CONF_DIR`/`CLIPPY_ARGS` in its
`[env]`. Lint names match with `-` and `_` alike.
"""
from __future__ import annotations

import os
import re

try:
    import tomllib
except ImportError:  # pragma: no cover - Python 3.10
    tomllib = None  # type: ignore[assignment]

from rusekit import repo
from rusekit.arch import rust_attrs, source_scan
from rusekit.gov.rust_discipline import strip_comments_strings

REGISTRY = "docs/invariants/reference-invariants.md"
# The bans' lint names, the renamed ones included: with `renamed_and_removed_lints` allowed, an old name
# still silences the ban (probed on 1.100.1).
BANS = {"clippy::disallowed_methods", "clippy::disallowed_types",
        "clippy::disallowed_method", "clippy::disallowed_type"}
# Lint groups an `allow` or `expect` of which silences the ban (probed on 1.100.1).
GROUPS = {"clippy::style", "clippy::all", "warnings"}
RENAMED = "renamed_and_removed_lints"
SCOPES = {"mod", "impl", "trait"}
_COVERED = re.compile(r"(?:pub\s*(?:\([^)]*\))?\s*)?(?:(?:unsafe|default|auto)\s+)*([A-Za-z_]\w*)")
_REASON = re.compile(r"(INV-[A-Z0-9]+(?:-[A-Z0-9]+)*):\s*\S")
_SKIP_DIRS = {"target", "node_modules"}


def registry_ids(root: str = repo.ROOT) -> set[str]:
    try:
        with open(os.path.join(root, REGISTRY), encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return set()
    return set(re.findall(r"\*\*(INV-[A-Z0-9-]+)\*\*", text))


def rust_files(root: str) -> list[str]:
    """Every `.rs` file under `root` (relative, `/`-separated), skipping build output and dot directories
    (`.git`, agent worktrees)."""
    out = []
    for d, dirs, files in os.walk(root):
        dirs[:] = sorted(x for x in dirs if not x.startswith(".") and x not in _SKIP_DIRS)
        for f in sorted(files):
            if f.endswith(".rs"):
                out.append(os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/"))
    return out


def _kind(rel: str) -> str:
    """`fuzz`, `test` (a test crate: the first of `src`/`tests`/`benches`/`examples` is not `src`), or
    `prod` (a crate's `src`, a build script, `tools/dupfind`)."""
    parts = rel.split("/")
    if parts[0] == "fuzz":
        return "fuzz"
    for p in parts[:-1]:
        if p == "src":
            return "prod"
        if p in ("tests", "benches", "examples"):
            return "test"
    return "prod"


def _crate_root(rel: str) -> bool:
    """`src/lib.rs`, `src/main.rs` and a binary's root under `src/bin/` (`src/bin/x.rs`, `src/bin/x/main.rs`)."""
    parts = rel.split("/")
    return ((len(parts) >= 2 and parts[-2] == "src" and parts[-1] in ("lib.rs", "main.rs"))
            or (len(parts) >= 3 and parts[-3] == "src" and parts[-2] == "bin")
            or (len(parts) >= 4 and parts[-4] == "src" and parts[-3] == "bin" and parts[-1] == "main.rs"))


def _lint_attrs(meta: rust_attrs.Meta, preds: list[rust_attrs.Meta]):
    """`(level, meta, cfg_attr predicates)` for each `allow`/`expect` in an attribute, `cfg_attr` unwrapped."""
    if meta.path == "cfg_attr" and meta.args and len(meta.args) >= 2:
        for m in meta.args[1:]:
            yield from _lint_attrs(m, preds + [meta.args[0]])
    elif meta.path in ("allow", "expect") and meta.args is not None:
        yield meta.path, meta, preds


def check_source(rel: str, src: str, ids: set[str]) -> list[str]:
    """The violations in one file: `path:line: rule: message`."""
    kind = _kind(rel)
    blank = strip_comments_strings(src)
    tests_blanked = source_scan.blank_test_items(blank)
    test_file = bool(source_scan._TEST_FILE.search(rel))
    errors = []
    for a in rust_attrs.attributes(src, blank):
        line = blank.count("\n", 0, a.start) + 1
        in_test_item = tests_blanked[a.start] != blank[a.start]
        prod_code = kind == "prod" and not test_file and not in_test_item
        # `$` outside a string: a macro metavariable builds the attribute or a lint in it (`#[$m]`,
        # `allow($l)`, `allow(clippy::$g)`, `allow($($l)*)`, `cfg_attr(all(), $a)`).
        if prod_code and (a.meta.path.startswith("$")
                          or (a.meta.path in ("allow", "expect", "cfg_attr") and "$" in blank[a.start:a.end])):
            errors.append(f"{rel}:{line}: macro: an attribute built from a macro metavariable in production code "
                          "names lints the check cannot read; write the attribute where the macro is used "
                          "(RFC-0049 R3)")
        for level, meta, preds in _lint_attrs(a.meta, []):
            lints = {m.path for m in meta.args or [] if m.args is None and m.value is None}
            reason = next((m.value for m in meta.args or [] if m.path == "reason"), None)
            test_code = (kind == "test" or test_file or in_test_item
                         or any(rust_attrs.implies_test(p) for p in preds))
            root_test_attr = a.inner and _crate_root(rel) and any(rust_attrs.implies_test(p) for p in preds)
            where = f"{rel}:{line}"
            bans = sorted(lints & BANS)
            if bans:
                named = ", ".join(bans)
                m = _REASON.match(reason or "")
                if kind == "fuzz":
                    errors.append(f"{where}: fuzz: `{level}({named})` under fuzz/, which is compiled but never "
                                  "linted, so the exemption is never checked; fuzz gets none (RFC-0049 R3)")
                elif not m or m.group(1) not in ids:
                    got = f'reason = "{reason}"' if reason is not None else "no reason"
                    errors.append(f'{where}: reason: `{level}({named})` has {got}; it needs '
                                  f'reason = "INV-<id>: why", <id> in {REGISTRY} (RFC-0049 R3)')
                if kind == "prod" and a.inner and not root_test_attr:
                    errors.append(f"{where}: inner: module-wide `#![{level}({named})]`; exempt the one "
                                  "function with `#[expect(…)]` instead (only the crate-root "
                                  "`#![cfg_attr(test, allow(…))]` is module-wide, RFC-0049 R3)")
                elif kind == "prod" and level == "allow" and not test_code and not root_test_attr:
                    errors.append(f"{where}: allow: `allow({named})` in production code; use "
                                  "`#[expect(…)]`, so a stale exemption fails (RFC-0049 R3)")
                covered = _COVERED.match(blank, rust_attrs.item_start(blank, a.end))
                if (kind == "prod" and not a.inner and not test_code and covered
                        and covered.group(1) in SCOPES):
                    errors.append(f"{where}: scope: `{level}({named})` on a `{covered.group(1)}` exempts "
                                  "everything in it; put it on the one function (RFC-0049 R3)")
            if kind != "prod" or test_code:
                continue
            groups = sorted(lints & GROUPS)
            if groups:
                errors.append(f"{where}: group: `{level}({', '.join(groups)})` in production code silences "
                              "the INV bans in clippy.toml; name the lints it means (RFC-0049 R3)")
            if RENAMED in lints:
                errors.append(f"{where}: renamed: `{level}({RENAMED})` in production code lets an old lint "
                              "name (`clippy::disallowed_method`) silence an INV ban unseen (RFC-0049 R3)")
    return errors


# An out-of-line module, from its visibility (where its attributes end) to its `;`.
_MOD_DECL = re.compile(r"(?:\bpub\s*(?:\([^)]*\))?\s*)?\bmod\s+([A-Za-z_]\w*)\s*;")
_MOD_BLOCK = re.compile(r"\bmod\s+([A-Za-z_]\w*)\s*\{")


def _declarations(rel: str, src: str, blank: str | None = None) -> list[tuple[str, int, bool]]:
    """`(target file, line, test-only)` for each out-of-line `mod name;` in a file: the target resolved as
    rustc does (`#[path]`, inline parent modules, `mod.rs`/`lib.rs`/`main.rs` versus a named file), and
    whether the declaration is test-only (under a test `cfg`, `rust_attrs.test_spans`). A
    `cfg_attr(…, path = …)` gives both its path and the default, since either may be compiled. `blank` is
    `src` already blanked, when the caller has it."""
    blank = strip_comments_strings(src) if blank is None else blank
    spans = rust_attrs.test_spans(blank)
    attrs = rust_attrs.attributes(src, blank)
    blocks = []
    for m in _MOD_BLOCK.finditer(blank):
        close = rust_attrs._close(blank, m.end() - 1, "{", "}")
        blocks.append((m.start(), len(blank) if close == -1 else close, m.group(1)))
    here, name = os.path.dirname(rel), os.path.basename(rel)
    base = here if name in ("mod.rs", "lib.rs", "main.rs") or _crate_root(rel) else f"{here}/{name[:-3]}"
    out = []
    for m in _MOD_DECL.finditer(blank):
        at = m.start()
        line = blank.count("\n", 0, at) + 1
        test_only = any(a <= at < b for a, b in spans)
        inline = [n for a, b, n in sorted(blocks) if a < at < b]
        here_attrs = [a for a in attrs if rust_attrs.item_start(blank, a.end) == at]
        path = next((a.meta.value for a in here_attrs if a.meta.path == "path"), None)
        cfg_paths = [m.value for a in here_attrs if a.meta.path == "cfg_attr" and a.meta.args
                     for m in a.meta.args[1:] if m.path == "path" and m.value is not None]
        for alt in cfg_paths:
            target = os.path.normpath(os.path.join(base if inline else here, *inline, alt)).replace(os.sep, "/")
            out.append((target, line, test_only))
        if path is not None:
            # Outside an inline module `#[path]` is relative to the file's directory; inside one, to the
            # inline module's directory, which for `a/b.rs` is `a/b/<inline>/`.
            target = os.path.normpath(os.path.join(base if inline else here, *inline, path)).replace(os.sep, "/")
            out.append((target, line, test_only))
            continue
        d = "/".join([base, *inline])
        out.append((f"{d}/{m.group(1)}.rs", line, test_only))
        out.append((f"{d}/{m.group(1)}/mod.rs", line, test_only))
    return out


def test_name_errors(sources: dict[str, str]) -> list[str]:
    """Production files the scans skip as test code by name (`tests.rs`, `*_tests.rs`) must be test code:
    declared by a test-only `mod`, or by a file that is itself test code. A production `#[path]` into a
    test crate's tree (`tests/`, `benches/`, `examples/`) is rejected: that file would pass as a test."""
    decls = {rel: _declarations(rel, src) for rel, src in sources.items() if _kind(rel) == "prod"}
    declared_by: dict[str, list[tuple[str, int, bool]]] = {}
    errors = []
    for rel, items in decls.items():
        for target, line, test_only in items:
            declared_by.setdefault(target, []).append((rel, line, test_only))
            if target in sources and _kind(target) == "test" and not test_only:
                errors.append(f"{rel}:{line}: test-name: a production `#[path]` module into {target}, which "
                              "the scans read as a test crate; move the file under src/ (RFC-0049 R3)")
    trusted: set[str] = set()
    changed = True
    while changed:
        changed = False
        for target, by in declared_by.items():
            if target not in trusted and any(t or f in trusted for f, _, t in by):
                trusted.add(target)
                changed = True
    for rel in sorted(decls):
        if source_scan._TEST_FILE.search(rel) and rel not in trusted:
            by = declared_by.get(rel)
            where = ", ".join(f"{f}:{ln}" for f, ln, _ in by) if by else "no `mod` declaration found"
            errors.append(f"{rel}: test-name: skipped as a test file by its name, but its `mod` ({where}) "
                          "has no test `cfg`; gate it with `#[cfg(test)]` or rename the file (RFC-0049 R3)")
    return errors


# Lint names are matched with `-` and `_` alike: rustc and Cargo accept `disallowed-methods`.
_FLAG = re.compile(r"--cap-lints|(?:-A|--allow)\s*=?\s*(?:warnings|clippy::(?:all|style|disallowed[_-][\w-]+)|"
                   + RENAMED.replace("_", "[_-]") + ")")
# Environment that points clippy elsewhere or passes it flags, set for rustc by `.cargo/config.toml [env]`.
CLIPPY_ENV = {"CLIPPY_CONF_DIR", "CLIPPY_ARGS"}
_CONFIG_SKIP = {".git", ".claude"} | _SKIP_DIRS


def _toml(path: str) -> dict | None:
    if tomllib is None:
        raise RuntimeError("the INV config check reads TOML with tomllib (Python 3.11+)")
    try:
        with open(path, "rb") as fh:
            return tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError):
        return None


def _lint_table_errors(rel: str, where: str, table: dict) -> list[str]:
    errors = []
    for tool, lints in (table or {}).items():
        if not isinstance(lints, dict):
            continue
        for name, val in lints.items():
            level = val.get("level") if isinstance(val, dict) else val
            full = (name if tool == "rust" else f"{tool}::{name}").replace("-", "_")
            if level in ("allow", "expect") and (full in BANS or full in GROUPS or full == RENAMED):
                errors.append(f"{rel}: config: `{where}.{tool}.{name} = \"{level}\"` silences the INV bans "
                              "for the whole package (RFC-0049 R3)")
    return errors


def config_errors(root: str = repo.ROOT) -> list[str]:
    """The bypasses outside Rust source: a clippy config besides the root one (dot directories included,
    `.git` and `.claude` aside), a Cargo `[lints]` table, `rustflags`, and `[env]` clippy variables."""
    errors = []
    for d, dirs, files in os.walk(root):
        dirs[:] = sorted(x for x in dirs if x not in _CONFIG_SKIP)
        rel_dir = os.path.relpath(d, root).replace(os.sep, "/")
        for f in sorted(files):
            rel = f if rel_dir == "." else f"{rel_dir}/{f}"
            path = os.path.join(d, f)
            if f in ("clippy.toml", ".clippy.toml") and rel != "clippy.toml":
                errors.append(f"{rel}: config: a clippy config besides the root one replaces the INV bans for "
                              "its crate; there is one, `clippy.toml` (RFC-0049 R3)")
            elif f == "Cargo.toml" and (data := _toml(path)) is not None:
                errors += _lint_table_errors(rel, "lints", data.get("lints"))
                errors += _lint_table_errors(rel, "workspace.lints", (data.get("workspace") or {}).get("lints"))
            elif os.path.basename(d) == ".cargo" and f in ("config.toml", "config"):
                data = _toml(path) or {}
                sections = [data.get("build") or {}] + list((data.get("target") or {}).values())
                for sec in sections:
                    flags = sec.get("rustflags") if isinstance(sec, dict) else None
                    text = " ".join(flags) if isinstance(flags, list) else str(flags or "")
                    if _FLAG.search(text):
                        errors.append(f"{rel}: config: rustflags `{text}` allow or cap the INV bans (RFC-0049 R3)")
                for key in sorted(CLIPPY_ENV & set(data.get("env") or {})):
                    errors.append(f"{rel}: config: `[env] {key}` points clippy at another config or passes it "
                                  "flags, around the INV bans in clippy.toml (RFC-0049 R3)")
    return errors


def check(root: str = repo.ROOT) -> tuple[list[str], int]:
    """`(violations, files scanned)` over every `.rs` file under `root`."""
    ids = registry_ids(root)
    errors: list[str] = []
    files = rust_files(root)
    sources: dict[str, str] = {}
    for rel in files:
        try:
            with open(os.path.join(root, rel), encoding="utf-8") as fh:
                src = fh.read()
        except (OSError, UnicodeDecodeError) as e:
            errors.append(f"{rel}: unreadable ({e})")
            continue
        sources[rel] = src
        errors.extend(check_source(rel, src, ids))
    errors.extend(test_name_errors(sources))
    try:
        errors.extend(config_errors(root))
    except RuntimeError as e:  # fail safe (#888): a check that cannot run does not pass
        errors.append(f"config: {e}")
    return errors, len(files)
