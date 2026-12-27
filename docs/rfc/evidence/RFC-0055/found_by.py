#!/usr/bin/env python3
"""How each classified issue was found, by keywords in its body (first match wins, order matters)."""
import json, sys, re, collections, importlib.util
spec = importlib.util.spec_from_file_location("c", sys.argv[2]); 
src = open(sys.argv[2]).read()
T = src.split('T = """')[1].split('"""')[0]
rows = {int(l.split()[0]): l.split()[1:3] for l in T.strip().splitlines()}
raw = {x['number']: x for x in json.load(open(sys.argv[1]))}
KEYS = [("vttest/oracle replay", r"vttest|oracle case|libvterm \(nvim"), ("fuzz", r"fuzz"), ("proptest", r"proptest|property"),
        ("load/latency harness", r"latency harness|load average|under load|flake"),
        ("audit/code review", r"code review|audit|review of|review\b|reading the code|reasoned"),
        ("PTY/manual probe", r"PTY|probe|reproduced|kill -")]
c = collections.Counter(); per = collections.defaultdict(collections.Counter)
for n, (area, cls) in rows.items():
    b = raw[n]['body'] or ''
    k = next((name for name, rx in KEYS if re.search(rx, b, re.I)), "unstated")
    c[k] += 1; per[area][k] += 1
print(dict(c.most_common()))
for a in "HGOD": print(a, dict(per[a].most_common()))
