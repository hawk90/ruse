#!/usr/bin/env python3
"""Leak census: platform conditionals and OS calls in non-test source outside apps/tui/src/platform/.
Usage: python3 leak_census.py <repo-root>
Counts per file: cfg(unix|windows|target_os|not(unix)|any(...)) attributes/macros, libc::, nix::, std::os::unix
(and `use std::os::unix`). Test code is skipped: files named tests.rs / under tests/ dirs, and every item that follows a
`#[cfg(test)]` or `#[cfg(all(test, ...))]` attribute (brace-balanced; approximate for braces in strings)."""
import os, re, sys, collections
root = sys.argv[1]
PAT = {"cfg": re.compile(r"cfg!?\s*\(\s*(?:not\s*\(\s*)?(?:any\s*\(|all\s*\()?\s*(?:unix|windows|target_os|target_family)"),
       "libc": re.compile(r"\blibc::"), "nix": re.compile(r"\bnix::"), "os_unix": re.compile(r"std::os::(?:unix|fd)")}
def is_test_path(p):
    parts = p.split(os.sep)
    return "tests" in parts or parts[-1] in ("tests.rs",) or parts[-1].endswith("_tests.rs") or "benches" in parts or "fuzz" in parts
res = {}
for crate in ("apps/tui/src", "crates/core/src"):
    for d, _, fs in os.walk(os.path.join(root, crate)):
        for f in fs:
            if not f.endswith(".rs"): continue
            p = os.path.join(d, f); rel = os.path.relpath(p, root)
            if is_test_path(os.path.relpath(p, os.path.join(root, crate))): continue
            lines = open(p, encoding="utf-8", errors="replace").read().split("\n")
            c = collections.Counter(); skip = False; depth = 0; opened = False
            TESTATTR = re.compile(r"#\[cfg\((?:all\()?\s*test\b")
            for ln in lines:
                s = ln.strip()
                if skip:
                    depth += ln.count("{") - ln.count("}"); opened = opened or "{" in ln
                    if (opened and depth <= 0) or (not opened and s.endswith(";")): skip = False
                    continue
                if TESTATTR.match(s):
                    skip = True; depth = 0; opened = False; continue
                if s.startswith("//"): continue
                for k, rx in PAT.items(): c[k] += len(rx.findall(ln))
            if sum(c.values()): res[rel] = c
inside = {k: v for k, v in res.items() if k.startswith("apps/tui/src/platform/")}
outside = {k: v for k, v in res.items() if not k.startswith("apps/tui/src/platform/")}
def tot(m): t = collections.Counter(); [t.update(v) for v in m.values()]; return dict(t)
print(f"inside platform/: {len(inside)} files {tot(inside)}")
print(f"outside platform/: {len(outside)} files {tot(outside)}")
for k, v in sorted(outside.items(), key=lambda kv: -sum(kv[1].values())):
    print(f"  {sum(v.values()):3d}  {k}  {dict(v)}")
by_top = collections.Counter()
for k, v in outside.items():
    parts = k.split("/"); top = "/".join(parts[:4]) if parts[0] == "apps" else "/".join(parts[:3])
    by_top[top] += sum(v.values())
print("outside, by top folder:", dict(by_top.most_common()))
