#!/usr/bin/env python3
"""Why each platform cfg outside platform/ exists: the 3 lines after it are matched to a reason.
Usage: python3 cfg_reasons.py <apps/tui/src>"""
import os, re, sys, collections
root = sys.argv[1]
CFG = re.compile(r"cfg!?\s*\(\s*(?:not\s*\(\s*)?(?:any\s*\(|all\s*\()?\s*(?:unix|windows|target_os|target_family)")
TEST = re.compile(r"#\[cfg\((?:all\()?\s*test\b")
R = [("pty/:terminal availability", r"terminal|pty|term_|Terminal|vterm|grid|Grid|TermView|register_pty"),
     ("signals/waker", r"signal|SIGWINCH|raise|kill|poll"),
     ("fs (xattr, fsync, mode, owner, rename)", r"xattr|fsync|sync_all|mode|Permissions|uid|gid|rename|metadata|MetadataExt|PermissionsExt|fs::|O_|open|link|dev|ino|flock|pid"),
     ("child process (exit status, group, env)", r"ExitStatus|process|Command|child|job|spawn|reap|group"),
     ("other", r".")]
c = collections.Counter(); per = collections.defaultdict(collections.Counter)
for d, _, fs in os.walk(root):
    if "/platform" in d.replace(root, "") or os.path.basename(d) == "tests": continue
    for f in fs:
        if not f.endswith(".rs") or f == "tests.rs": continue
        p = os.path.join(d, f); L = open(p).read().split("\n")
        for i, ln in enumerate(L):
            if TEST.search(ln) or not CFG.search(ln) or ln.strip().startswith("//"): continue
            ctx = " ".join(L[i:i+4])
            r = next(n for n, rx in R if re.search(rx, ctx))
            c[r] += 1; per[os.path.relpath(p, root).split("/")[0]][r] += 1
print(dict(c.most_common())); [print(" ", k, dict(v)) for k, v in sorted(per.items())]
