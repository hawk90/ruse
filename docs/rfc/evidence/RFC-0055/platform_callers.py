#!/usr/bin/env python3
"""Which upper modules name platform::<sub> (use paths and call paths), non-test code. Usage: <apps/tui/src>"""
import os, re, sys, collections
root = sys.argv[1]; RX = re.compile(r"platform::(\w+)")
TEST = re.compile(r"#\[cfg\((?:all\()?\s*test\b")
m = collections.defaultdict(collections.Counter); files = collections.defaultdict(set)
for d, _, fs in os.walk(root):
    rel = os.path.relpath(d, root)
    if rel.startswith("platform") or "/tests" in "/" + rel: continue
    for f in fs:
        if not f.endswith(".rs") or f == "tests.rs": continue
        p = os.path.join(d, f); top = os.path.relpath(p, root).split("/")[0]; skip = False; depth = 0; opened = False
        for ln in open(p):
            s = ln.strip()
            if skip:
                depth += ln.count("{") - ln.count("}"); opened = opened or "{" in ln
                if (opened and depth <= 0) or (not opened and s.endswith(";")): skip = False
                continue
            if TEST.match(s): skip = True; depth = 0; opened = False; continue
            for sub in RX.findall(ln):
                m[top][sub] += 1; files[sub].add(os.path.relpath(p, root))
for top, c in sorted(m.items()): print(f"{top:12s} {dict(c.most_common())}")
print("files per platform submodule:", {k: len(v) for k, v in sorted(files.items())})
