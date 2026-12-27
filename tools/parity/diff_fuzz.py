#!/usr/bin/env python3
"""Differential session fuzzing against the pinned Neovim (#904): generate, compare, minimise, in one bounded run.

    python3 tools/parity/diff_fuzz.py [--seed N] [--cases K] [--budget-s S] [--jobs J] [--observe regs,marks]

Each case is a seeded random key session over a small buffer, from the `gen_sessions.py` grammar (#2505): Normal,
Visual and Insert keys, operators over motions and text objects, counts, registers, `.`, `u`/`<C-r>`/`U`, marks,
search and short Ex lines. The case runs in the pinned nvim (`oracle.run_neovim`, the self-tested oracle, under
the feed a user's typing gives, #2558) and through ruse's real key path (the ignored
`parity_generated_corpus_report` test, which reads a scratch corpus through the same `fixture_diffs` as the
committed parity ratchet). A case diverges when that comparator reports a difference that the normalisation
below does not drop. Each divergence class (the fields that differ x the kind of the last command) is then
minimised by delta debugging (ddmin) over the session's commands, its buffer lines, its keys and the words of its
lines, repeated until a pass removes nothing, and printed as a fixture line for
`tools/parity/fixtures/nvim/i<issue>.jsonl`. Only a candidate that differs on the same fields is kept; triage
checks the cause.

The run is bounded: generation and comparison stop at `--cases` or half of `--budget-s`, minimisation at the
budget; what is left unminimised is reported as found. The budget is checked between rounds, so the last round
can overshoot it by one round's time. Building the ruse test binary (`cargo test --no-run`, a no-op when it is
fresh) is not counted in the budget; `--ruse-bin` skips it. A replay that hangs or crashes is bisected down to the
session that does it, which is reported as a `timeout` or `crash` divergence; the run goes on.

Both editors run under the same options: nvim is set to ruse's shipped defaults where they are recorded
deviations (`tabstop`, `shiftwidth`, `expandtab`, `scrolloff`; docs/parity/neovim.md, #2576), and the comparator
runs ruse with Vim's factory search case, as for every fixture. The generator's vocabulary is checked against the
parity census: a key the census marks `unsupported` in the mode it is typed in (Normal, its `g` keys, after an
operator, Visual, Insert, text objects, the command line) refuses the run (`census_conflicts`).

Stdlib only (D-034).
"""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import subprocess
import sys
import tempfile
import time
import unicodedata
from collections.abc import Callable, Generator, Iterable
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gen_sessions as gs  # noqa: E402
import oracle  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
CENSUS = REPO_ROOT / "spec" / "parity" / "inventory" / "neovim" / "mode_key.yaml"
# ruse's shipped values of the options it deliberately sets apart from nvim (docs/parity/neovim.md, "Deliberate
# divergences ... the shipped defaults"), applied to nvim; the comparator applies the same `:set` to ruse, where
# it changes nothing. 'ignorecase'/'smartcase' are the other way round: the comparator gives ruse Vim's factory
# search case (`vanilla_search_case`).
SETUP = "set tabstop=4 shiftwidth=4 expandtab scrolloff=5"
DISK = gs.DISK
# The observables beyond the core ones (text, cursor, `""`, `"0`, emsg, mode). Marks are not on by default: their
# divergences today are open issues (#1646, #1649, #1657, #1665, #1961) and batch-feed artifacts (#1622).
DEFAULT_OBSERVE = ("regs",)
REPLAY_TEST = "vim::parity::parity_generated_corpus_report"
# A ruse replay: the test cuts each session at 10 s, and runs `threads` at once, so a batch of n sessions takes at
# most 10 s x ceil(n / threads); the margin covers the binary's start.
PER_SESSION_S = 10.0
REPLAY_MARGIN_S = 30.0
BUILD_TIMEOUT_S = 1800


# --- Keys ----------------------------------------------------------------------------------------------

# A bracketed key name, as `nvim_replace_termcodes` and ruse's `parse_keys` read it: `<Esc>`, `<C-v>`, `<CR>`.
_KEY_NAME = re.compile(
    r"<(?:(?:[CcMmAaSs]-)+(?:[^<>]|[A-Za-z]{2,})"
    r"|(?i:esc|cr|enter|return|bs|tab|space|lt|del|nl|nul|up|down|left|right|home|end|insert|pageup|pagedown"
    r"|bar|bslash))>")
# What nvim may read as one bracketed key (`<Undo>`, `<F1>`, `<D-x>`, `<kPlus>`, `<Cmd>`, `<LF>`), whether or not
# `tokens` knows the name.
_ANY_BRACKET = re.compile(r"<[^<>\s]+>")


def tokens(keys: str) -> list[str]:
    """`keys` as a list of keys: a bracketed name is one key, any other char is one, and a combining mark stays
    with the char before it (`e` + U+0301 is one key), so no candidate keeps a mark without its base."""
    out: list[str] = []
    i = 0
    while i < len(keys):
        m = _KEY_NAME.match(keys, i)
        if m:
            out.append(m.group(0))
            i = m.end()
        elif out and not _is_name(out[-1]) and unicodedata.category(keys[i]).startswith("M"):
            out[-1] += keys[i]
            i += 1
        else:
            out.append(keys[i])
            i += 1
    return out


def _is_name(tok: str) -> bool:
    return len(tok) > 1 and tok.startswith("<")


def literal_spans(keys: str) -> set[str]:
    """The bracketed spans of `keys` that `tokens` reads as plain chars, such as `<2i>` (the `<` operator, a
    count and `i>`)."""
    named, at = set(), 0
    for t in tokens(keys):
        if _is_name(t):
            named.add((at, at + len(t)))
        at += len(t)
    return {m.group(0) for m in _ANY_BRACKET.finditer(keys) if m.span() not in named}


def join_keys(toks: list[str], literal: Iterable[str] = ()) -> str | None:
    """The keys `toks` spell, or None when joining them makes other keys: a `<`, `C`, `-`, `v`, `>` that reads
    back as `<C-v>`, or a `<`, `l`, `t`, `>` that nvim reads as `<lt>`. Any bracketed name in the joined keys
    must be one of the bracketed tokens it was joined from, also one `tokens` does not know (`<F1>`, `<Undo>`,
    `<Cmd>`): nvim reads those as one key. Such a candidate does not type what it says. A span in `literal` (one
    the session being minimised already types as plain chars, `literal_spans`) reads as it read there."""
    keys = "".join(toks)
    if tokens(keys) != toks:
        return None
    if literal_spans(keys) - set(literal):
        return None
    return keys


# --- Census --------------------------------------------------------------------------------------------

# The generator's vocabulary by the census surface it is typed in.
def vocabulary() -> dict[str, set[str]]:
    normal = (set(gs.MOTIONS) | set(gs.OPERATORS) | set(gs.DOUBLED) | set(gs.SIMPLE) | set(gs.INSERT_START)
              | set(gs.FIND) | {"r", ".", "u", "<C-r>", "U", "m", "'", "`", "/", "?", "n", "N", "*", "#",
                                "<C-a>", "<C-x>", ":", "v", "V", "<C-v>", '"'})
    g = {k for k in normal if len(k) > 1 and k.startswith("g")}
    visual = set(gs.VISUAL_OPS) | set(gs.BLOCK_ONLY) | set(gs.MOTIONS) | set(gs.FIND)
    insert = set(gs.INSERT_EDIT) | {"<Esc>"}
    text_object = set(gs.TEXT_OBJECTS)
    operator_pending = set(gs.MOTIONS) | set(gs.FIND) | {"'", "`"}
    return {"normal": normal - g, "normal.g": g, "visual": visual, "insert": insert, "text_object": text_object,
            "operator_pending": operator_pending, "cmdline": cmdline_keys()}


def cmdline_keys(samples: int = 4000) -> set[str]:
    """The keys the grammar types on the command line: what follows `:`, `/` or `?` up to its `<CR>`. Read from
    a fixed sample of the grammar's Ex lines and searches, which covers every choice they make."""
    r = random.Random(0)
    out: set[str] = set()
    for _ in range(samples):
        keys = gs.ex(r)[0]
        out.update(tokens(keys[1:]))
    out.update(t for w in gs.SEARCH_WORDS for t in tokens(w))
    out.add("<CR>")
    return out


def _key_spelling(part: str) -> str:
    m = re.fullmatch(r"CTRL-(.)", part)
    return f"<C-{m.group(1).lower()}>" if m else part


def _census_spellings(key: str) -> tuple[set[str], set[str]]:
    """The Vim-notation spellings of a census `key`, as (whole keys, prefixes). `CTRL-K` is `<C-k>`; `CTRL-[
    <Esc>` names one key twice, so it is both; `g CTRL-A` is the one key `g<C-a>`; a register before the key
    (`["x]gP`) is dropped; a key with an argument (`gU{motion}`, `g'{mark}`) is unsupported as a prefix (`gU`),
    as is a sequence such as `CTRL-\\ a - z` (`<C-\\>`)."""
    key = key.removeprefix('["x]')
    parts = key.split(" ")
    name = r"CTRL-.|<[^<>]+>"
    if len(parts) > 1 and len(parts[0]) == 1 and all(re.fullmatch(name, p) for p in parts[1:]):
        return {parts[0] + "".join(_key_spelling(p) for p in parts[1:])}, set()
    arg = re.search(r"\{[^{}]+\}", key)
    if len(parts) == 1 and arg:
        head = key[: arg.start()]
        return set(), {_key_spelling(head)} if head else set()
    if len(parts) == 1 or all(re.fullmatch(name, p) for p in parts):
        return {_key_spelling(p) for p in parts}, set()
    return set(), {_key_spelling(parts[0])}


def census_unsupported(path: Path = CENSUS) -> dict[str, tuple[set[str], set[str]]]:
    """The keys the census marks `status: unsupported`, by surface (`normal`, `visual`, ...), as (whole keys,
    prefixes) in Vim notation."""
    out: dict[str, tuple[set[str], set[str]]] = {}
    text = path.read_text(encoding="utf-8")
    for block in text.split("\n- id: ")[1:]:
        if not re.search(r"^  status: unsupported$", block, re.M):
            continue
        surface = re.search(r"^  surface: mode_key\.(\S+)$", block, re.M)
        key = re.search(r"^  key: (.*)$", block, re.M)
        if surface and key:
            whole, prefixes = _census_spellings(key.group(1).strip("'\""))
            have = out.setdefault(surface.group(1), (set(), set()))
            have[0].update(whole)
            have[1].update(prefixes)
    return out


def census_conflicts(path: Path = CENSUS, vocab: dict[str, set[str]] | None = None) -> list[str]:
    """Each vocabulary key the census marks unsupported in the mode the generator types it in. (`<Esc>` in
    Normal mode is census `CTRL-[ <Esc>`, "not used": the generator types `<Esc>` only to end Insert, Visual or
    a pending command, so it is Insert vocabulary only.)"""
    bad = census_unsupported(path)
    vocab = vocabulary() if vocab is None else vocab
    out = []
    for surface, keys in vocab.items():
        whole, prefixes = bad.get(surface, (set(), set()))
        out += [f"{surface}: {k}" for k in keys if k in whole or any(k.startswith(p) for p in prefixes)]
    return sorted(out)


# --- Cases ---------------------------------------------------------------------------------------------


def case(seed: int, i: int, observe: tuple[str, ...]) -> dict:
    """Case `i` of `seed`: the i-th session of the seed's stream, so a case is the same in any run length."""
    r = random.Random(seed)
    for _ in range(i):
        gs.gen_lines(r)
        gs.session(r)
    return make_fixture(f"df{seed}-{i}", gs.gen_lines(r), gs.session(r), observe)


def cases(seed: int, count: int, observe: tuple[str, ...]) -> list[dict]:
    """The first `count` cases of `seed` (one pass over the stream)."""
    r = random.Random(seed)
    return [make_fixture(f"df{seed}-{i}", gs.gen_lines(r), gs.session(r), observe) for i in range(count)]


def make_fixture(name: str, lines: list[str], units: list[list[str]], observe: Iterable[str]) -> dict:
    return {"name": name, "lines": lines, "keys": gs.keys_of(units), "disk": DISK, "setup": SETUP,
            "observe": list(observe), "units": units}


# --- Comparison ----------------------------------------------------------------------------------------

Diffs = list[str]
# A batch of fixtures -> per fixture its divergences, or None when the oracle could not observe it.
Evaluator = Callable[[list[dict]], list["Diffs | None"]]


def interesting(diffs: Diffs | None, sig: tuple[str, ...]) -> bool:
    """Whether a candidate still shows the divergence being minimised. Only a candidate that differs on the same
    fields is kept; triage checks the cause."""
    return bool(diffs) and gs.signature(diffs) == sig


def bucket(fx: dict, diffs: Diffs) -> str:
    """A divergence class: the fields that differ and the kind of the session's last command."""
    last = fx["units"][-1][1] if fx.get("units") else "-"
    return " + ".join(gs.signature(diffs)) + " | " + last


class ReplayFailed(Exception):
    """A ruse replay that hung (`kind` "timeout") or exited non-zero ("crash"); `detail` is its output's tail."""

    def __init__(self, kind: str, detail: str):
        super().__init__(f"{kind}: {detail}")
        self.kind, self.detail = kind, detail


def build_jobs(jobs: int) -> int:
    """Cargo's build jobs for `--jobs`: at most half the CPUs (AGENTS.md)."""
    return max(1, min(jobs, (os.cpu_count() or 2) // 2))


class RuseReplay:
    """Replays a corpus through ruse's key path by running the parity test binary directly (no cargo per
    batch). The binary is `--ruse-bin`, or the one `cargo test --no-run` builds."""

    def __init__(self, binary: str | None = None, threads: int = 6, per_session_s: float = PER_SESSION_S,
                 margin_s: float = REPLAY_MARGIN_S):
        # Absolute: the replay runs from apps/tui, as cargo runs the package's tests.
        self.binary = str(Path(binary).resolve()) if binary else self.build(threads)
        self.threads = threads
        self.per_session_s, self.margin_s = per_session_s, margin_s

    @staticmethod
    def build(jobs: int = 6) -> str:
        env = {**os.environ}
        env.setdefault("CARGO_BUILD_JOBS", str(build_jobs(jobs)))
        proc = subprocess.run(
            ["cargo", "test", "-q", "-p", "ruse-tui", "--test", "vim", "--no-run", "--message-format=json"],
            cwd=REPO_ROOT, env=env, capture_output=True, text=True, timeout=BUILD_TIMEOUT_S)
        if proc.returncode != 0:
            raise SystemExit(f"building the ruse parity test failed:\n{proc.stderr[-3000:]}")
        for line in proc.stdout.splitlines():
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("reason") == "compiler-artifact" and msg.get("target", {}).get("name") == "vim" \
                    and msg.get("executable"):
                return msg["executable"]
        raise SystemExit("cargo built no `vim` test executable")

    def timeout_s(self, sessions: int) -> float:
        return self.per_session_s * -(-sessions // max(1, self.threads)) + self.margin_s

    def run(self, corpus: Path, report: Path, sessions: int) -> dict[str, Diffs]:
        """The diffs of each session of `corpus` (`sessions` of them). Raises `ReplayFailed` when the binary
        hangs past `timeout_s` or exits non-zero, with the scratch directory's path cut from the message."""
        env = {**os.environ, "RUSE_PARITY_CORPUS": str(corpus), "RUSE_PARITY_REPORT": str(report),
               "RUST_TEST_THREADS": str(self.threads)}
        scrub = lambda text: (text or "").replace(str(corpus.parent), "<scratch>")[-2000:]  # noqa: E731
        try:
            proc = subprocess.run(
                [self.binary, "--ignored", "--exact", REPLAY_TEST, "--nocapture"],
                cwd=REPO_ROOT / "apps" / "tui", env=env, capture_output=True, text=True,
                timeout=self.timeout_s(sessions))
        except subprocess.TimeoutExpired as exc:
            raise ReplayFailed("timeout", f"no answer in {exc.timeout:.0f}s") from exc
        if proc.returncode != 0:
            raise ReplayFailed("crash", f"exit {proc.returncode}: {scrub(proc.stdout)}\n{scrub(proc.stderr)}")
        try:
            rows = json.loads(report.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise ReplayFailed("crash", f"no readable report: {type(exc).__name__}") from exc
        return {row["name"]: row["diffs"] for row in rows}


def replay_rows(replay: RuseReplay, fixtures: list[dict], path: Callable[[str], Path], stats: dict
                ) -> dict[str, Diffs]:
    """The ruse diffs of every captured fixture. A batch whose replay fails is bisected, so the sessions that
    replay are compared and the one that hangs or crashes alone is reported as a `timeout` or `crash` divergence."""
    if not fixtures:
        return {}
    tag = f"{len(stats.setdefault('replays', []))}"
    corpus, report = path(f"replay{tag}.json"), path(f"replay{tag}-report.json")
    stats["replays"].append(len(fixtures))
    gs.write_corpus(corpus, fixtures)
    try:
        return replay.run(corpus, report, len(fixtures))
    except ReplayFailed as exc:
        if len(fixtures) == 1:
            stats.setdefault("replay_failures", []).append(f"{fixtures[0]['name']}: {exc}")
            return {fixtures[0]["name"]: [exc.kind]}
        half = len(fixtures) // 2
        return {**replay_rows(replay, fixtures[:half], path, stats),
                **replay_rows(replay, fixtures[half:], path, stats)}


def real_evaluator(replay: RuseReplay, jobs: int, work: Path, stats: dict) -> Evaluator:
    """The evaluator over the pinned nvim and ruse: capture every fixture of a batch with the oracle, in
    `jobs` processes, replay the captured ones through ruse in one run, and normalise the diffs."""
    counter = [0]

    def evaluate(batch: list[dict]) -> list[Diffs | None]:
        if not batch:
            return []
        counter[0] += 1
        named = [{**fx, "name": f"{fx['name']}~b{counter[0]}.{j}"} for j, fx in enumerate(batch)]
        t0 = time.monotonic()
        got = gs.capture(named, jobs)
        t1 = time.monotonic()
        rows = replay_rows(replay, [c for c in got if "expect" in c], lambda name: work / name, stats)
        stats["nvim_s"] = stats.get("nvim_s", 0.0) + (t1 - t0)
        stats["ruse_s"] = stats.get("ruse_s", 0.0) + (time.monotonic() - t1)
        stats["evaluated"] = stats.get("evaluated", 0) + len(batch)
        stats["oracle_errors"] = stats.get("oracle_errors", 0) + sum("oracle_error" in c for c in got)
        out: list[Diffs | None] = []
        for fx, c in zip(batch, got):
            if "expect" not in c:
                out.append(None)
                continue
            fx["expect"] = c["expect"]
            if c.get("feed") == "typed":
                fx["feed"] = "typed"
            else:
                fx.pop("feed", None)
            if c["name"] not in rows:
                # The replay answered without this session: nothing was compared.
                stats["missing_rows"] = stats.get("missing_rows", 0) + 1
                out.append(None)
                continue
            out.append(gs.normalize(rows[c["name"]], fx["lines"]))
        return out

    return evaluate


# --- Delta debugging -----------------------------------------------------------------------------------

DD = Generator[list[list], list[bool], list]


def _chunks(items: list, n: int) -> list[list]:
    size, extra = divmod(len(items), n)
    out, start = [], 0
    for i in range(n):
        end = start + size + (1 if i < extra else 0)
        out.append(items[start:end])
        start = end
    return [c for c in out if c]


def ddmin(items: list, keep_one: bool = True) -> DD:
    """Zeller's ddmin over `items`, as a generator: it yields each round's candidates (the subsets, then the
    complements, at the current granularity) and is sent back which still fail. Every candidate of a round
    is evaluated in one batch (the parallel variant), and the first failing one in ddmin's order is taken, so
    the result is the sequential algorithm's. Returns a 1-minimal list: removing any one item makes it pass.
    `keep_one` stops at one item; otherwise the empty list is tried too."""
    n = 2
    while len(items) >= 2:
        chunks = _chunks(items, n)
        subsets = chunks if len(chunks) > 1 else []
        complements = [sum(chunks[:i] + chunks[i + 1:], []) for i in range(len(chunks))] if len(chunks) > 2 \
            else []
        cands = subsets + complements
        ok = yield cands
        hit = next((i for i, good in enumerate(ok) if good), None)
        if hit is not None and hit < len(subsets):
            items, n = subsets[hit], 2
        elif hit is not None:
            items, n = complements[hit - len(subsets)], max(n - 1, 2)
        elif n >= len(items):
            break
        else:
            n = min(2 * n, len(items))
    if not keep_one and len(items) == 1:
        ok = yield [[]]
        if ok[0]:
            items = []
    return items


# A stage: (name, how a fixture reads as items, how items make a fixture or None, whether one item must stay).
def _stage_units(_origin: dict) -> tuple:
    def get(fx):
        return list(fx["units"])

    def put(fx, units):
        return {**fx, "units": units, "keys": gs.keys_of(units)}
    return ("units", get, put, True)


def _stage_lines(_origin: dict) -> tuple:
    def get(fx):
        return list(fx["lines"])

    def put(fx, lines):
        return {**fx, "lines": lines}
    return ("lines", get, put, True)


def _stage_keys(origin: dict) -> tuple:
    """The keys before the session's final `<Esc>`, one by one. A minimised session no longer has units. A
    bracketed span is kept only as `origin`, the session being minimised, already typed it (`join_keys`)."""
    literal = literal_spans(origin["keys"])

    def get(fx):
        toks = tokens(fx["keys"])
        return toks[:-1] if toks and toks[-1] == "<Esc>" else toks

    def put(fx, toks):
        keys = join_keys(toks + ["<Esc>"], literal)
        if keys is None:
            return None
        kind = fx["units"][-1][1] if fx["units"] else "-"
        return {**fx, "keys": keys, "units": [[keys[: -len("<Esc>")], kind]]}
    return ("keys", get, put, False)


def _stage_words(_origin: dict) -> tuple:
    """The words of the lines (split at a space), each line kept, perhaps emptied."""
    def get(fx):
        return [(i, w, word) for i, line in enumerate(fx["lines"]) for w, word in enumerate(line.split(" "))]

    def put(fx, items):
        lines: list[list[str]] = [[] for _ in fx["lines"]]
        for i, _, word in items:
            lines[i].append(word)
        return {**fx, "lines": [" ".join(ws) for ws in lines]}
    return ("words", get, put, False)


STAGES = (_stage_units, _stage_lines, _stage_keys, _stage_words)


def minimise(fx: dict, sig: tuple[str, ...], diffs: Diffs, state: dict | None = None
             ) -> Generator[list[dict], list["Diffs | None"], dict]:
    """Minimise `fx`, which diverges with signature `sig`, stage by stage (`STAGES`), the stages repeated until
    a pass of all of them removes nothing. A generator: yields batches of candidate fixtures, is sent their
    diffs, and returns `state`: the smallest fixture found (`fixture`), its `diffs`, the `rounds` taken and the
    `passes`. `state` is kept current, so a caller that stops early reads how far it got."""
    state = state if state is not None else {}
    state.update(fixture=fx, diffs=diffs, rounds=0, passes=0)
    seen = None
    # A pass that changed the session made it smaller (`gs.size`), so this ends.
    while seen != (state["fixture"]["keys"], state["fixture"]["lines"]):
        seen = (state["fixture"]["keys"], state["fixture"]["lines"])
        state["passes"] += 1
        for make in STAGES:
            _, get, put, keep_one = make(fx)
            base = state["fixture"]
            dd = ddmin(get(base), keep_one)
            try:
                cands = next(dd)
                while True:
                    fixtures = [put(base, c) for c in cands]
                    live = [f for f in fixtures if f is not None]
                    state["rounds"] += 1
                    got_live = iter((yield live) if live else [])
                    got = [next(got_live) if f is not None else None for f in fixtures]
                    ok = [interesting(d, sig) for d in got]
                    hit = next((i for i, good in enumerate(ok) if good), None)
                    if hit is not None:
                        state.update(fixture=fixtures[hit], diffs=got[hit])
                    cands = dd.send(ok)
            except StopIteration:
                pass  # ddmin settled on the last candidate taken, which `state` holds
    return state


def run_minimisers(jobs: dict[str, tuple[Generator, dict]], evaluate: Evaluator, deadline: float
                   ) -> dict[str, dict]:
    """Drive several minimisations (`name -> (minimise generator, its state)`) at once: each round, every
    active one's candidates go to `evaluate` in one batch. One still running at `deadline` is returned as far
    as it got, marked `partial`."""
    done: dict[str, dict] = {}
    pending: dict[str, list[dict]] = {}
    for name, (gen, _) in jobs.items():
        try:
            pending[name] = next(gen)
        except StopIteration as stop:
            done[name] = stop.value
    while pending:
        if time.monotonic() >= deadline:
            for name in pending:
                done[name] = {**jobs[name][1], "partial": True}
            break
        batch, owners = [], []
        for name, cands in pending.items():
            batch.extend(cands)
            owners.extend([name] * len(cands))
        results = evaluate(batch)
        by_owner: dict[str, list] = {name: [] for name in pending}
        for name, r in zip(owners, results):
            by_owner[name].append(r)
        nxt = {}
        for name in pending:
            try:
                nxt[name] = jobs[name][0].send(by_owner[name])
            except StopIteration as stop:
                done[name] = stop.value
        pending = nxt
    return done


# --- Output --------------------------------------------------------------------------------------------


def fixture_line(fx: dict, name: str) -> str:
    """The minimised session as one line of `tools/parity/fixtures/nvim/i<issue>.jsonl`."""
    out = {"name": name, "lines": fx["lines"], "keys": fx["keys"], "disk": fx.get("disk", DISK),
           "setup": fx.get("setup", SETUP)}
    if fx.get("observe"):
        out["observe"] = list(fx["observe"])
    if fx.get("feed") == "typed":
        out["feed"] = "typed"
    problem = oracle.disk_problem(out) or oracle.keys_problem(out["keys"])
    if problem:
        raise ValueError(f"{name}: {problem}")
    return json.dumps(out, ensure_ascii=False)


# --- Run -----------------------------------------------------------------------------------------------


def fuzz(seed: int, count: int, budget_s: float, evaluate: Evaluator, observe: tuple[str, ...],
         batch: int, max_minimise: int, log=print) -> dict:
    """Generate and compare up to `count` cases in batches until half of `budget_s` is spent, then minimise one
    divergence per class until the budget is spent. Returns the run's record."""
    t0 = time.monotonic()
    compare_deadline = t0 + budget_s / 2
    all_cases = cases(seed, count, observe)
    ran: list[dict] = []
    found: list[dict] = []
    while len(ran) < count and time.monotonic() < compare_deadline:
        chunk = all_cases[len(ran): len(ran) + batch]
        for fx, d in zip(chunk, evaluate(chunk)):
            ran.append(fx)
            if d:
                found.append({"fixture": fx, "diffs": d, "bucket": bucket(fx, d)})
        log(f"compared {len(ran)}/{count} cases, {len(found)} divergent, {time.monotonic() - t0:.1f}s")
    t_compare = time.monotonic() - t0
    classes: dict[str, list[dict]] = {}
    for f in found:
        classes.setdefault(f["bucket"], []).append(f)
    # The smallest session of each class, core classes first, largest classes first.
    def rank(item: tuple[str, list[dict]]) -> tuple[bool, int]:
        fields = item[0].split(" | ")[0].split(" + ")
        return (not any(f in gs.CORE for f in fields), -len(item[1]))
    order = sorted(classes.items(), key=rank)
    chosen = {key: min(members, key=lambda f: gs.size(f["fixture"])) for key, members in order[:max_minimise]}
    jobs = {}
    for key, f in chosen.items():
        state: dict = {}
        jobs[key] = (minimise(f["fixture"], gs.signature(f["diffs"]), f["diffs"], state), state)
    results = run_minimisers(jobs, evaluate, t0 + budget_s)
    findings = []
    for k, (key, f) in enumerate(chosen.items()):
        r = results.get(key) or {}
        fx = r.get("fixture") or f["fixture"]
        findings.append({"bucket": key, "sessions": len(classes[key]), "partial": bool(r.get("partial")),
                         "rounds": r.get("rounds"), "original": {"lines": f["fixture"]["lines"],
                                                                 "keys": f["fixture"]["keys"]},
                         "lines": fx["lines"], "keys": fx["keys"], "diffs": r.get("diffs") or f["diffs"],
                         "expect": fx.get("expect"),
                         "fixture": fixture_line(fx, f"fuzz_s{seed}_{k}")})
    elapsed = time.monotonic() - t0
    return {"seed": seed, "grammar": gs.GRAMMAR_VERSION, "setup": SETUP, "observe": list(observe),
            "cases": len(ran), "divergent": len(found), "classes": len(classes),
            "unminimised_classes": sorted(set(classes) - set(chosen)),
            "compare_s": round(t_compare, 1), "elapsed_s": round(elapsed, 1),
            "s_per_case": round(t_compare / max(1, len(ran)), 3), "findings": findings}


def print_report(rec: dict, log=print) -> None:
    log(f"\nseed {rec['seed']} (grammar {rec['grammar']}): {rec['cases']} cases in {rec['compare_s']}s "
        f"({rec['s_per_case']}s per case), {rec['divergent']} divergent in {rec['classes']} classes; "
        f"{rec['elapsed_s']}s in all")
    for f in rec["findings"]:
        tag = " (partial: the budget ran out)" if f["partial"] else ""
        log(f"\n[{f['sessions']}] {f['bucket']}{tag}")
        for d in f["diffs"][:6]:
            log(f"    - {d}")
        log(f"    {f['fixture']}")
    if rec["unminimised_classes"]:
        log(f"\nnot minimised (raise --max-minimise or --budget-s): {', '.join(rec['unminimised_classes'])}")


def main(argv: list[str]) -> int:
    sys.stdout.reconfigure(line_buffering=True)
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--seed", type=int, default=None, help="the case stream (default: from the clock, printed)")
    p.add_argument("--cases", type=int, default=200)
    p.add_argument("--budget-s", type=float, default=60.0)
    p.add_argument("--jobs", type=int, default=max(1, min(6, (os.cpu_count() or 2) // 2)),
                   help="nvim processes and ruse replay threads at once; cargo builds with at most ncpu/2")
    p.add_argument("--batch", type=int, default=48, help="cases per comparison batch")
    p.add_argument("--max-minimise", type=int, default=8, help="divergence classes to minimise")
    p.add_argument("--observe", default=",".join(DEFAULT_OBSERVE),
                   help="observables beyond the core ones: any of regs, marks, visual")
    p.add_argument("--ruse-bin", default=None, help="the built `vim` parity test binary (skips cargo)")
    p.add_argument("--json", default=None, help="write the run's record here")
    args = p.parse_args(argv[1:])
    observe = tuple(o for o in args.observe.split(",") if o)
    if bad := [o for o in observe if o not in ("regs", "marks", "visual")]:
        p.error(f"--observe: unknown {', '.join(bad)}")
    if conflicts := census_conflicts():
        raise SystemExit("the grammar types keys the census marks unsupported: " + "; ".join(conflicts))
    if args.ruse_bin and not (os.path.isfile(args.ruse_bin) and os.access(args.ruse_bin, os.X_OK)):
        p.error(f"--ruse-bin {args.ruse_bin}: not an executable file")
    seed = args.seed if args.seed is not None else int(time.time()) % 100_000
    print(f"seed {seed}")
    replay = RuseReplay(args.ruse_bin, threads=args.jobs)
    stats: dict = {}
    with tempfile.TemporaryDirectory(prefix="ruse-diff-fuzz-") as tmp:
        rec = fuzz(seed, args.cases, args.budget_s, real_evaluator(replay, args.jobs, Path(tmp), stats),
                   observe, args.batch, args.max_minimise)
    rec["stats"] = {k: round(v, 1) if isinstance(v, float) else v for k, v in stats.items()}
    print_report(rec)
    print(f"\nnvim {rec['stats'].get('nvim_s')}s, ruse {rec['stats'].get('ruse_s')}s over "
          f"{rec['stats'].get('evaluated')} evaluations ({rec['stats'].get('oracle_errors')} oracle errors)")
    for failure in rec["stats"].get("replay_failures", []):
        print(f"replay failed: {failure}")
    if args.json:
        Path(args.json).write_text(json.dumps(rec, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
