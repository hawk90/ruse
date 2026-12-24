#!/usr/bin/env python3
"""Generated Vim key sessions against the pinned Neovim (#2505, a spike: a measurement, not a gate).

Every parity check in `tools/parity/fixtures/nvim/` is a hand-chosen case. This tool writes SEEDED, random
sessions from a grammar of commands ruse implements, captures their expectations with the oracle
(`oracle.run_neovim`, the pinned nvim; each under the feed a user's typing gives, #2558, see `capture_one`),
replays them through ruse's real key path (the ignored
`parity_generated_corpus_report` test in `apps/tui/tests/parity_compare.rs`), shrinks every divergent session
to a minimal one and buckets the results by signature. Nothing here touches the committed corpus.

    python3 tools/parity/gen_sessions.py gen     --seed S --count N --out DIR/sessions.jsonl
    python3 tools/parity/gen_sessions.py capture DIR/sessions.jsonl DIR/corpus.json [--jobs 6]
    python3 tools/parity/gen_sessions.py replay  DIR/corpus.json DIR/report.json
    python3 tools/parity/gen_sessions.py shrink  DIR/corpus.json DIR/report.json DIR/shrunk.json
    python3 tools/parity/gen_sessions.py buckets DIR/shrunk.json

A session is a list of UNITS, each a self-contained command (`"a2dw`, `vjd`, `ifoo<Esc>`, `:2m0<CR>`), so a
shrinker can drop any unit and still type a well-formed session. Every session ends with `<Esc>`, and the
grammar never types a key that quits nvim, waits on a terminal or a shell, or opens a window (`ZZ`, `ZQ`,
`:q`, `Q`, `gQ`, `q:`, `!`, `K`, `<C-z>`, `<C-]>`), nor records or replays a macro.

Each session edits its lines as a file on disk (`disk`, #2187) on both sides, so `u` has nothing to undo
before the keys (no `nvim_buf_set_lines` undo entry, no setup that leaves `.` or `'^` behind) and the
undo history starts where ruse's does.

Stdlib only (D-034).
"""

from __future__ import annotations

import argparse
import json
import os
import random
import subprocess
import sys
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import oracle  # noqa: E402

GRAMMAR_VERSION = "g1"
REPO_ROOT = Path(__file__).resolve().parents[2]
DISK = "f.txt"
# nvim's factory tab options, applied to both sides (ruse ships ts=4 sw=4 et): a session compares the editing
# language, not the shipped defaults.
SETUP = "set tabstop=8 shiftwidth=8 noexpandtab"
# The observables recorded beyond the core ones (text, cursor, "", "0, emsg, mode).
OBSERVE = ["marks", "regs", "visual"]

# --- Buffers -------------------------------------------------------------------------------------------

WORDS = ["foo", "bar", "baz", "qux", "alpha", "x", "a1", "to", "Hello", "WORLD", "snake_case",
         "camelCase", "42", "3.14", "end"]
PUNCT = ["foo.bar", "(x)", "(a, b)", '"str"', "'q'", "{k: v}", "[1, 2]", "<tag>", "a-b", "x;", "!!",
         "...", "`t`", "f(g(h))", "a,b"]
WIDE = ["漢字", "日本語", "한글", "ｆｕｌｌ", "中x"]
COMBINING = ["e\u0301", "cafe\u0301", "n\u0303o", "a\u0308b"]


def gen_line(r: random.Random) -> str:
    roll = r.random()
    if roll < 0.12:
        return ""
    if roll < 0.17:
        return r.choice(["   ", " ", "\t"])
    indent = r.choice(["", "", "", "  ", "    ", "\t"])
    n = r.randint(1, 6)
    toks = []
    for _ in range(n):
        k = r.random()
        if k < 0.55:
            toks.append(r.choice(WORDS))
        elif k < 0.8:
            toks.append(r.choice(PUNCT))
        elif k < 0.92:
            toks.append(r.choice(WIDE))
        else:
            toks.append(r.choice(COMBINING))
    sep = "  " if r.random() < 0.1 else " "
    return indent + sep.join(toks)


def gen_lines(r: random.Random) -> list[str]:
    return [gen_line(r) for _ in range(r.randint(1, 6))]


# --- Units ---------------------------------------------------------------------------------------------
#
# The command surface (see the #2505 report for where each family comes from): Normal motions, operators
# over motions and text objects, the simple changes, Insert runs, `.`, `u`/`<C-r>`/`U`, marks, Visual
# char/line/block with their operators, search, `<C-a>`/`<C-x>`, and the Ex lines `:s :d :m :t :j :> :< :y
# :normal`.

MOTIONS = ["h", "j", "k", "l", "w", "b", "e", "W", "B", "E", "ge", "gE", "0", "^", "$", "_", "gg", "G",
           "+", "-", "{", "}", "(", ")", "%", "|", "H", "M", "L", "<CR>", "<BS>", "<Space>"]
FIND = ["f", "t", "F", "T"]
FIND_CHARS = ["a", "o", "x", ",", "(", ")", " ", ".", "字", "b"]
TEXT_OBJECTS = [p + o for p in "ia" for o in
                ["w", "W", "s", "p", "(", ")", "b", "{", "}", "B", "[", "]", "<", ">", '"', "'", "`", "t"]]
OPERATORS = ["d", "c", "y", "<", ">", "gu", "gU", "g~", "="]
DOUBLED = ["dd", "cc", "yy", ">>", "<<", "guu", "gUU", "g~~", "=="]
SIMPLE = ["x", "X", "D", "C", "S", "s", "~", "J", "gJ", "p", "P", "Y", "gp", "gP"]
REPLACE_CHARS = ["z", "Q", "漢", "1"]
REGISTERS = ['"a', '"b', '"A', '"_', '"0', '"1', '"-']
INSERT_START = ["i", "a", "I", "A", "o", "O", "gI"]
INSERT_TEXT = ["xy", "Z ", "漢", "a b", "foo(", "e\u0301", "1"]
INSERT_EDIT = ["<BS>", "<C-w>", "<CR>", "<C-u>"]
MARKS = "abc"
VISUAL_OPS = ["d", "x", "y", "c", "<", ">", "~", "u", "U", "J", "gJ", "r", "p", "P", "D", "X", "Y", "C",
              "S", "R", "o", "<Esc>"]
BLOCK_ONLY = ["I", "A", "$A"]
SEARCH_WORDS = ["foo", "bar", "x", "a", "漢字", "end"]
NORMAL_BODIES = ["x", "dw", "A;", "I# ", "~", ">>", "yyp", "$x", "wD"]


def count(r: random.Random, p: float = 0.25) -> str:
    return str(r.choice([2, 2, 3, 5])) if r.random() < p else ""


def insert_text(r: random.Random) -> str:
    parts = [r.choice(INSERT_TEXT)]
    if r.random() < 0.3:
        parts.append(r.choice(INSERT_EDIT))
        if r.random() < 0.5:
            parts.append(r.choice(INSERT_TEXT))
    return "".join(parts)


def motion(r: random.Random) -> str:
    if r.random() < 0.18:
        return r.choice(FIND) + r.choice(FIND_CHARS)
    return r.choice(MOTIONS)


def unit(r: random.Random) -> tuple[str, str]:
    """One command as (keys, kind). The kind is coarse: what a divergence is bucketed by."""
    k = r.random()
    reg = r.choice(REGISTERS) if r.random() < 0.15 else ""
    if k < 0.14:
        m = motion(r)
        return count(r) + m, "motion"
    if k < 0.36:
        op = r.choice(OPERATORS)
        tail = r.random()
        if tail < 0.45:
            obj, fam = count(r, 0.15) + motion(r), "motion"
        elif tail < 0.9:
            obj, fam = count(r, 0.1) + r.choice(TEXT_OBJECTS), "tobj"
        else:
            m = r.choice(MARKS)
            obj, fam = r.choice(["'", "`"]) + m, "mark"
        keys = reg + count(r) + op + obj
        if op == "c":
            keys += insert_text(r) + "<Esc>"
        return keys, f"op:{op}:{fam}"
    if k < 0.42:
        op = r.choice(DOUBLED)
        keys = reg + count(r) + op
        if op == "cc":
            keys += insert_text(r) + "<Esc>"
        return keys, f"op:{op}"
    if k < 0.53:
        s = r.choice(SIMPLE + ["r"])
        keys = reg + count(r) + s
        if s == "r":
            keys += r.choice(REPLACE_CHARS)
        if s in ("C", "S", "s"):
            keys += insert_text(r) + "<Esc>"
        return keys, f"simple:{s}"
    if k < 0.62:
        s = r.choice(INSERT_START)
        return count(r, 0.1) + s + insert_text(r) + "<Esc>", f"insert:{s}"
    if k < 0.67:
        return count(r, 0.2) + ".", "dot"
    if k < 0.73:
        u = r.choice(["u", "u", "<C-r>", "U"])
        return count(r, 0.15) + u, f"undo:{u}"
    if k < 0.78:
        m = r.choice(MARKS)
        if r.random() < 0.5:
            return "m" + m, "mark:set"
        return r.choice(["'", "`"]) + m, "mark:jump"
    if k < 0.9:
        return visual(r)
    if k < 0.94:
        s = r.random()
        if s < 0.5:
            return r.choice(["/", "?"]) + r.choice(SEARCH_WORDS) + "<CR>", "search:/"
        return count(r, 0.1) + r.choice(["n", "N", "*", "#"]), "search:n"
    if k < 0.96:
        return count(r, 0.3) + r.choice(["<C-a>", "<C-x>"]), "incr"
    return ex(r)


def visual(r: random.Random) -> tuple[str, str]:
    start = r.choice(["v", "v", "V", "<C-v>"])
    keys = start
    if start == "v" and r.random() < 0.3:
        keys += r.choice(TEXT_OBJECTS)
    else:
        for _ in range(r.randint(1, 3)):
            keys += count(r, 0.1) + motion(r)
    ops = VISUAL_OPS + (BLOCK_ONLY if start == "<C-v>" else [])
    op = r.choice(ops)
    reg = r.choice(REGISTERS) if op in ("d", "y", "p", "P", "x") and r.random() < 0.2 else ""
    keys += reg + op
    if op == "r":
        keys += r.choice(REPLACE_CHARS)
    elif op in ("c", "C", "S", "R", "I", "A", "$A"):
        keys += insert_text(r) + "<Esc>"
    elif op == "o":
        keys += motion(r) + r.choice(["d", "y", "<Esc>"])
    name = {"v": "v", "V": "V", "<C-v>": "vb"}[start]
    return keys, f"visual:{name}:{op}"


def ex(r: random.Random) -> tuple[str, str]:
    n = lambda: str(r.randint(1, 4))  # noqa: E731 - a line number, sometimes past the buffer's end
    rng = r.choice(["", "", n(), n() + "," + n(), "%", ".,+1", "$"])
    kind = r.choice(["s", "s", "d", "m", "t", "j", "normal", ">", "<", "y"])
    if kind == "s":
        pat = r.choice(["foo", "a", "o", " ", "x\\+", "^", "$", "\\w\\+", "漢"])
        rep = r.choice(["X", "", "&&", "-", "\\U&"])
        flags = r.choice(["", "g", "", "g"])
        body = f"{rng}s/{pat}/{rep}/{flags}"
    elif kind == "d":
        body = f"{rng}d" + r.choice(["", "", " a", " 2"])
    elif kind in ("m", "t"):
        body = f"{rng}{kind}" + r.choice(["0", "$", "1", "2", "."])
    elif kind == "normal":
        body = f"{rng}norm" + r.choice(["", "!"]) + " " + r.choice(NORMAL_BODIES)
    elif kind == "y":
        body = f"{rng}y" + r.choice(["", " a"])
    else:
        body = f"{rng}{kind}"
    return ":" + body + "<CR>", f"ex:{kind}"


def session(r: random.Random) -> list[list[str]]:
    return [list(unit(r)) for _ in range(r.randint(2, 8))]


def keys_of(units: list[list[str]]) -> str:
    return "".join(k for k, _ in units) + "<Esc>"


def fixture(name: str, lines: list[str], units: list[list[str]]) -> dict:
    return {"name": name, "lines": lines, "keys": keys_of(units), "disk": DISK, "setup": SETUP,
            "observe": OBSERVE,
            "units": units}


def cmd_gen(args: argparse.Namespace) -> int:
    r = random.Random(args.seed)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8") as f:
        for i in range(args.count):
            fx = fixture(f"{GRAMMAR_VERSION}-{args.seed}-{i}", gen_lines(r), session(r))
            f.write(json.dumps(fx, ensure_ascii=False) + "\n")
    print(f"wrote {args.count} sessions (grammar {GRAMMAR_VERSION}, seed {args.seed}) to {out}")
    return 0


# --- Capture -------------------------------------------------------------------------------------------

_VERSION: list[str] = []


def _patch_oracle() -> None:
    """Two shortcuts for speed, neither of which changes an observable the comparator reads: the
    `nvim --version` line is read once, not once per fixture, and the second process that observes
    `failed` (captured, never compared: ruse has no bell, #901) is skipped."""
    if _VERSION:
        return
    pin = oracle.read_pin()
    line = oracle.nvim_version()
    oracle.assert_pin(line, pin)
    _VERSION.append(line)
    oracle.nvim_version = lambda: _VERSION[0]
    real = oracle._nvim

    def fast(payload: dict) -> dict:
        if payload.get("probe_failed"):
            return {"failed": None}
        return real(payload)

    oracle._nvim = fast


def expect_of(spec: dict, typed: bool) -> dict:
    """The session's `expect` from the oracle, its keys fed in one batch or `typed` one per event-loop turn
    (#1622). Raises `oracle.OracleError` (`oracle.Unsettled` for typed keys that end inside a command)."""
    st = oracle.run_neovim(spec["lines"], spec["keys"], spec.get("setup", ""), "", False, False,
                           spec.get("disk", ""), typed)
    expect = {k: st[k] for k in ("text", "cursor", "reg_unnamed", "reg0", "emsg", "failed", "mode")}
    if "marks" in spec.get("observe", []):
        expect["marks"], expect["vmode"] = st["marks"], st["vmode"]
    if "regs" in spec.get("observe", []):
        expect["regs"] = st["regs"]
    if "visual" in spec.get("observe", []):
        expect["visual"] = st["visual"]
    return expect


def capture_one(spec: dict) -> dict:
    """The session with its `expect`, under the feed that records what a user's typing does (#2558): fed in
    one batch, nvim sees the keys after the current one as typeahead, which gives answers no user who types
    sees (an Insert taken as one run, a mode left stale). Every session is checked as #1622's `feed_problems`
    checks a listed fixture: when its typed run ends settled with another answer, the batch answer is an
    oracle artifact and the session is recorded typed (`"feed": "typed"`); else it keeps the batch answer,
    which is then the same, or one a typed run cannot give (it ends unsettled)."""
    spec = {k: v for k, v in spec.items() if k not in ("expect", "feed", "oracle_error")}
    try:
        batch = expect_of(spec, False)
    except oracle.OracleError as exc:
        return {**spec, "oracle_error": str(exc)}
    seen: dict[str, dict] = {}

    def typed_run(s: dict, typed: bool) -> dict:
        seen["typed"] = expect_of(s, typed)
        return seen["typed"]

    try:
        artifact = oracle.feed_problems([spec], {spec["name"]: batch}, {spec["name"]}, run=typed_run)
    except oracle.OracleError as exc:
        return {**spec, "oracle_error": f"typed: {exc}"}
    if artifact:
        return {**spec, "feed": "typed", "expect": seen["typed"]}
    return {**spec, "expect": batch}


def capture(specs: list[dict], jobs: int) -> list[dict]:
    _patch_oracle()
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        return list(pool.map(capture_one, specs))


def write_corpus(path: Path, fixtures: list[dict]) -> None:
    good = [fx for fx in fixtures if "expect" in fx]
    doc = {"version": 1, "generator": "tools/parity/gen_sessions.py", "grammar": GRAMMAR_VERSION,
           "oracle": {"nvim_version": _VERSION[0] if _VERSION else "?"}, "fixtures": good,
           "typed": [fx["name"] for fx in good if fx.get("feed") == "typed"],
           "oracle_errors": [fx for fx in fixtures if "oracle_error" in fx]}
    path.write_text(json.dumps(doc, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


def cmd_capture(args: argparse.Namespace) -> int:
    specs = [json.loads(ln) for ln in Path(args.sessions).read_text(encoding="utf-8").splitlines() if ln]
    t0 = time.monotonic()
    got = capture(specs, args.jobs)
    dt = time.monotonic() - t0
    write_corpus(Path(args.corpus), got)
    errs = sum("oracle_error" in fx for fx in got)
    typed = sum(fx.get("feed") == "typed" for fx in got)
    print(f"captured {len(got) - errs}/{len(got)} in {dt:.1f}s ({1000 * dt / max(1, len(got)):.1f}s per 1,000;"
          f" {errs} oracle errors, {typed} typed: the batch answer was an oracle artifact; jobs {args.jobs})")
    return 0


# --- Replay --------------------------------------------------------------------------------------------


def replay(corpus: Path, report: Path) -> list[dict]:
    env = {**os.environ, "RUSE_PARITY_CORPUS": str(corpus), "RUSE_PARITY_REPORT": str(report)}
    env.setdefault("CARGO_BUILD_JOBS", "6")
    env.setdefault("RUST_TEST_THREADS", "6")
    proc = subprocess.run(
        ["cargo", "test", "-q", "-p", "ruse-tui", "--test", "parity_compare", "--",
         "--ignored", "--exact", "parity_generated_corpus_report", "--nocapture"],
        cwd=REPO_ROOT, env=env, capture_output=True, text=True)
    if proc.returncode != 0:
        raise SystemExit(f"replay failed:\n{proc.stdout[-3000:]}\n{proc.stderr[-3000:]}")
    rows = json.loads(report.read_text(encoding="utf-8"))
    lines = {fx["name"]: fx["lines"] for fx in json.loads(corpus.read_text(encoding="utf-8"))["fixtures"]}
    for row in rows:
        row["raw_diffs"] = row["diffs"]
        row["diffs"] = normalize(row["diffs"], lines[row["name"]])
    report.write_text(json.dumps(rows, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    return rows


def cmd_replay(args: argparse.Namespace) -> int:
    t0 = time.monotonic()
    rows = replay(Path(args.corpus).resolve(), Path(args.report).resolve())
    div = sum(bool(r["diffs"]) for r in rows)
    only_read = sum(bool(r["raw_diffs"]) and not r["diffs"] for r in rows)
    core = sum(any(field(d) in CORE + ("panic", "timeout") for d in r["diffs"]) for r in rows)
    print(f"{only_read} diverge only on the read marks (dropped); {core} on a core observable")
    print(f"{div}/{len(rows)} divergent ({1000 * div / max(1, len(rows)):.0f} per 1,000) in "
          f"{time.monotonic() - t0:.1f}s")
    return 0


# --- Signatures, shrinking, buckets --------------------------------------------------------------------

CORE = ("text", "cursor", "reg", "reg0", "emsg", "mode")


def field(diff: str) -> str:
    """The observable a comparator line names: `text`, `cursor`, `reg` (`""`), `reg0`, `emsg`, `mode`,
    `mark'x`, `visualmode`, `reg1`..`reg9`/`reg-`, `visual`, or `panic`/`timeout`."""
    head = diff.split(" ", 1)[0]
    if head == "mark":
        return "mark" + diff.split(" ", 2)[1]
    return head


def read_marks(diffs: list[str], lines: list[str]) -> list[str]:
    """The comparator lines that only say nvim's `:edit` set `'[` and `']` over the lines it read and ruse's
    visit did not (a disk-session artifact of this harness; probed in the #2505 report)."""
    want = {"mark '[ unset != [1,0]", f"mark '] unset != [{max(1, len(lines))},0]"}
    return [d for d in diffs if d in want]


def normalize(diffs: list[str], lines: list[str]) -> list[str]:
    drop = set(read_marks(diffs, lines))
    return [d for d in diffs if d not in drop]


def signature(diffs: list[str]) -> tuple[str, ...]:
    """The fields that differ: the core ones when any differs, else the extended ones (marks, numbered
    registers, the Visual area)."""
    fields = sorted({field(d) for d in diffs})
    core = [f for f in fields if f in CORE or f in ("panic", "timeout")]
    return tuple(core or fields)


def candidates(fx: dict, fine: bool = False) -> list[dict]:
    """Every session one step smaller: one unit dropped, one line dropped, or a count dropped; when `fine`,
    one word of a line dropped instead."""
    out = []
    units, lines = fx["units"], fx["lines"]
    for i in range(len(units) if not fine else 0):
        if len(units) > 1:
            out.append({**fx, "units": units[:i] + units[i + 1:]})
    for i in range(len(lines) if not fine else 0):
        if len(lines) > 1:
            out.append({**fx, "lines": lines[:i] + lines[i + 1:]})
    for i, (k, kind) in enumerate(units if not fine else []):
        if k[:1].isdigit() and k[:1] != "0":
            j = 0
            while j < len(k) and k[j].isdigit():
                j += 1
            out.append({**fx, "units": units[:i] + [[k[j:], kind]] + units[i + 1:]})
    for i, line in enumerate(lines if fine else []):
        words = line.split(" ")
        if len(words) > 1:
            for w in range(len(words)):
                out.append({**fx, "lines": lines[:i] + [" ".join(words[:w] + words[w + 1:])] + lines[i + 1:]})
    for c in out:
        c["keys"] = keys_of(c["units"])
    return out


def size(fx: dict) -> int:
    return len(fx["keys"]) + sum(len(ln) + 1 for ln in fx["lines"])


def cmd_shrink(args: argparse.Namespace) -> int:
    corpus = json.loads(Path(args.corpus).read_text(encoding="utf-8"))
    rows = json.loads(Path(args.report).read_text(encoding="utf-8"))
    by_name = {fx["name"]: fx for fx in corpus["fixtures"]}
    work = Path(args.out).resolve().parent / "shrink-work"
    work.mkdir(exist_ok=True)
    active = {}
    for row in rows:
        if row["diffs"]:
            fx = by_name[row["name"]]
            active[row["name"]] = {"fx": fx, "sig": signature(row["diffs"]), "diffs": row["diffs"],
                                   "orig": {"lines": fx["lines"], "keys": fx["keys"]}}
    done: dict[str, dict] = {}
    rnd = 0
    t0 = time.monotonic()
    # Round 0: the shortest prefix of units that still diverges on a field the whole session did, so the
    # last unit is the one that first diverged.
    cands = []
    for name, st in active.items():
        units = st["fx"]["units"]
        for k in range(1, len(units)):
            c = {**st["fx"], "units": units[:k], "name": f"{name}~0.{k}"}
            c["keys"] = keys_of(c["units"])
            cands.append(c)
    if cands:
        got = capture(cands, args.jobs)
        cp = work / "round0.json"
        write_corpus(cp, got)
        rep = {r["name"]: r["diffs"] for r in replay(cp, work / "round0-report.json")}
        for c in sorted((c for c in got if "expect" in c), key=lambda c: len(c["units"]), reverse=True):
            base = c["name"].split("~", 1)[0]
            d = rep.get(c["name"])
            if not d:
                continue
            sig, orig = signature(d), active[base]["sig"]
            core = lambda t: any(f in CORE for f in t)  # noqa: E731
            if core(sig) == core(orig) and set(sig) & set(orig):
                active[base].update(fx=c, diffs=d, sig=sig)
        print(f"round 0: {len(cands)} prefixes, {time.monotonic() - t0:.0f}s")
    while active and rnd < args.rounds:
        rnd += 1
        cands = []
        for name, st in active.items():
            for j, c in enumerate(candidates(st["fx"], st.get("fine", False))):
                cands.append({**c, "name": f"{name}~{rnd}.{j}"})
        if not cands and all(st.get("fine") for st in active.values()):
            break
        got = capture(cands, args.jobs)
        cp = work / f"round{rnd}.json"
        write_corpus(cp, got)
        rep = {r["name"]: r["diffs"] for r in replay(cp, work / f"round{rnd}-report.json")}
        best: dict[str, dict] = {}
        for c in got:
            if "expect" not in c:
                continue
            base = c["name"].split("~", 1)[0]
            d = rep.get(c["name"])
            if d and signature(d) == active[base]["sig"]:
                if base not in best or size(c) < size(best[base]["fx"]):
                    best[base] = {"fx": c, "diffs": d}
        progressed = {}
        for name, st in active.items():
            if name in best:
                st["fx"], st["diffs"] = best[name]["fx"], best[name]["diffs"]
                st["fine"] = False
                progressed[name] = st
            elif not st.get("fine"):
                st["fine"] = True  # no coarser step left: try the words of its lines next
                progressed[name] = st
            else:
                done[name] = st
        print(f"round {rnd}: {len(cands)} candidates, {len(progressed)} sessions shrank, "
              f"{time.monotonic() - t0:.0f}s")
        active = progressed
    done.update(active)
    out = []
    for name, st in sorted(done.items()):
        fx = st["fx"]
        last = fx["units"][-1][1] if fx["units"] else "-"
        out.append({"name": name, "orig": st["orig"], "lines": fx["lines"], "keys": fx["keys"],
                    "units": fx["units"], "sig": list(st["sig"]), "last": last, "diffs": st["diffs"],
                    "expect": fx.get("expect")})
    Path(args.out).write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(f"shrank {len(out)} divergent sessions in {rnd} rounds, {time.monotonic() - t0:.0f}s")
    return 0


def bucket_key(row: dict) -> str:
    return " + ".join(row["sig"]) + " | " + row["last"]


def cmd_buckets(args: argparse.Namespace) -> int:
    rows = json.loads(Path(args.shrunk).read_text(encoding="utf-8"))
    groups: dict[str, list[dict]] = defaultdict(list)
    for row in rows:
        groups[bucket_key(row)].append(row)
    print(f"{len(rows)} divergent sessions, {len(groups)} buckets")
    for key, members in sorted(groups.items(), key=lambda kv: -len(kv[1])):
        members.sort(key=size)
        print(f"\n[{len(members)}] {key}")
        for m in members[: args.examples]:
            print(f"    lines={json.dumps(m['lines'], ensure_ascii=False)} keys={json.dumps(m['keys'], ensure_ascii=False)}")
            for d in m["diffs"][:4]:
                print(f"        - {d}")
    sigs = Counter(" + ".join(r["sig"]) for r in rows)
    print("\nby field set:", dict(sigs.most_common()))
    return 0


def main(argv: list[str]) -> int:
    sys.stdout.reconfigure(line_buffering=True)  # progress reaches a redirected log as it happens
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    g = sub.add_parser("gen")
    g.add_argument("--seed", type=int, required=True)
    g.add_argument("--count", type=int, default=1000)
    g.add_argument("--out", required=True)
    c = sub.add_parser("capture")
    c.add_argument("sessions")
    c.add_argument("corpus")
    c.add_argument("--jobs", type=int, default=6)
    r = sub.add_parser("replay")
    r.add_argument("corpus")
    r.add_argument("report")
    s = sub.add_parser("shrink")
    s.add_argument("corpus")
    s.add_argument("report")
    s.add_argument("out")
    s.add_argument("--jobs", type=int, default=6)
    s.add_argument("--rounds", type=int, default=24)
    b = sub.add_parser("buckets")
    b.add_argument("shrunk")
    b.add_argument("--examples", type=int, default=2)
    args = p.parse_args(argv[1:])
    return {"gen": cmd_gen, "capture": cmd_capture, "replay": cmd_replay, "shrink": cmd_shrink,
            "buckets": cmd_buckets}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
