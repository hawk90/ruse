"""`tools/parity/diff_fuzz.py` (#904): seeded cases are reproducible, the vocabulary agrees with the census, and the
minimiser reduces a planted divergence to its cause, never slipping to another. The minimiser runs against a fake
differ here; the smoke test runs a few real cases when the pinned nvim is present."""
import glob
import importlib.util
import json
import os
import stat
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from . import _support  # noqa: F401

sys.path.insert(0, os.path.join(_support.TOOLS, "parity"))
SPEC = importlib.util.spec_from_file_location("diff_fuzz", os.path.join(_support.TOOLS, "parity", "diff_fuzz.py"))
df = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(df)


def drive(gen, pred):
    """Run a ddmin generator to its end, answering each candidate with `pred`."""
    try:
        cands = next(gen)
        while True:
            cands = gen.send([pred(c) for c in cands])
    except StopIteration as stop:
        return stop.value


def planted(fx):
    """A fake differ with one planted divergence: `dd` on a buffer holding `qux` leaves the text differing.
    `x` anywhere differs on the cursor instead, a second divergence the minimiser must not slip onto."""
    toks = df.tokens(fx["keys"])
    diffs = []
    if any(a == "d" and b == "d" for a, b in zip(toks, toks[1:])) and any("qux" in ln for ln in fx["lines"]):
        diffs.append("text ['x'] != ['y']")
    if "x" in toks and not diffs:
        diffs.append("cursor [1,0] != [1,1]")
    return diffs


def fake_evaluate(batch):
    return [planted(fx) for fx in batch]


class GeneratorTest(unittest.TestCase):
    def test_a_seed_gives_the_same_cases(self):
        self.assertEqual(df.cases(904, 20, ("regs",)), df.cases(904, 20, ("regs",)))
        self.assertNotEqual(df.cases(904, 20, ()), df.cases(905, 20, ()))

    def test_a_case_does_not_depend_on_the_run_length(self):
        many = df.cases(7, 12, ())
        self.assertEqual(df.case(7, 11, ()), many[11])
        self.assertEqual(df.cases(7, 5, ()), many[:5])

    def test_every_case_aligns_the_options_and_ends_in_escape(self):
        for fx in df.cases(1, 50, ("regs",)):
            self.assertEqual(fx["setup"], df.SETUP)
            self.assertEqual(fx["disk"], df.DISK)
            self.assertTrue(fx["keys"].endswith("<Esc>"))
            self.assertIsNone(df.oracle.keys_problem(fx["keys"]), fx["keys"])

    def test_the_vocabulary_has_no_key_the_census_marks_unsupported(self):
        self.assertEqual(df.census_conflicts(), [])

    def test_a_census_unsupported_key_is_a_conflict(self):
        got = df.census_conflicts(vocab={"normal": {"<C-k>", "\\", "x", "<C-\\>n"}, "visual": {"<C-k>"}})
        self.assertEqual(got, ["normal: <C-\\>n", "normal: <C-k>", "normal: \\"])

    def test_the_census_is_checked_in_the_mode_a_key_is_typed_in(self):
        entries = [("normal", "gJ"), ("normal.g", "gU{motion}"), ("normal.g", "'[\"x]gP'"),
                   ("normal.g", "g CTRL-A"), ("operator_pending", "w"), ("cmdline", "<CR>"),
                   ("normal", "'{'"), ("text_object", "a{"), ("normal", "'`{'")]
        census = "".join(f"\n- id: k{i}\n  surface: mode_key.{s}\n  key: {k}\n  status: unsupported\n"
                         for i, (s, k) in enumerate(entries))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mode_key.yaml"
            path.write_text("entries:" + census, encoding="utf-8")
            got = df.census_conflicts(path)
        # `gJ` is typed as a `g` key, not a Normal one; `g CTRL-A` is `g<C-a>`, not every `g` key; a literal
        # `{` is a key, not an argument (`a{` is not every `a` object, `` `{ `` not every mark jump).
        self.assertEqual(got, ["cmdline: <CR>", "normal.g: gP", "normal.g: gU", "normal.g: gUU", "normal: {",
                               "operator_pending: w", "text_object: a{"])

    def test_a_combining_mark_is_one_key_with_its_base(self):
        self.assertEqual(df.tokens("ie\u0301x<Esc>\u0301"), ["i", "e\u0301", "x", "<Esc>", "\u0301"])
        self.assertIsNone(df.join_keys(["i", "\u0301"]))
        self.assertEqual(df.join_keys(["i", "e\u0301", "<Esc>"]), "ie\u0301<Esc>")

    def test_a_bracket_span_the_session_already_types_is_kept(self):
        self.assertEqual(df.literal_spans("j<2i>dd<Esc>"), {"<2i>"})
        self.assertIsNone(df.join_keys(list("<2i>")))
        self.assertEqual(df.join_keys(list("<2i>"), {"<2i>"}), "<2i>")
        self.assertIsNone(df.join_keys(list("<F1>"), {"<2i>"}))

    def test_keys_split_and_join_as_both_editors_read_them(self):
        self.assertEqual(df.tokens("d<C-v>j<<CR>i<tag><Esc>"),
                         ["d", "<C-v>", "j", "<", "<CR>", "i", "<", "t", "a", "g", ">", "<Esc>"])
        self.assertEqual(df.join_keys(["<", "<CR>"]), "<<CR>")
        # Dropping keys must not make a new key out of the rest.
        self.assertIsNone(df.join_keys(["<", "C", "-", "v", ">"]))

    def test_lt_is_one_key(self):
        self.assertEqual(df.tokens("a<lt>b"), ["a", "<lt>", "b"])
        self.assertEqual(df.join_keys(["a", "<lt>", "b"]), "a<lt>b")
        self.assertIsNone(df.join_keys(["<", "l", "t", ">"]))

    def test_a_join_never_makes_a_key_nvim_reads_as_one(self):
        # Names `tokens` does not know, but nvim does: each would type one key, not its letters.
        for name in ("<Undo>", "<F1>", "<D-x>", "<kPlus>", "<Cmd>", "<LF>"):
            self.assertIsNone(df.join_keys(list(name)), name)
            self.assertIsNone(df.join_keys(["i"] + list(name) + ["<Esc>"]), name)
        # A bracketed token kept whole is fine; a `<` and `>` around a blank are no name.
        self.assertEqual(df.join_keys(["<C-v>", "j"]), "<C-v>j")
        self.assertEqual(df.join_keys(["<", " ", ">"]), "< >")


class DdminTest(unittest.TestCase):
    def test_finds_the_failure_inducing_pair(self):
        got = drive(df.ddmin(list(range(20))), lambda c: {3, 17} <= set(c))
        self.assertEqual(got, [3, 17])

    def test_result_is_one_minimal(self):
        pred = lambda c: sum(c) >= 30 and 5 in c  # noqa: E731
        got = drive(df.ddmin(list(range(12))), pred)
        self.assertTrue(pred(got))
        for i in range(len(got)):
            self.assertFalse(pred(got[:i] + got[i + 1:]), got)

    def test_keep_one_false_tries_the_empty_list(self):
        self.assertEqual(drive(df.ddmin([1, 2, 3], keep_one=False), lambda c: True), [])
        self.assertEqual(drive(df.ddmin([1, 2, 3], keep_one=True), lambda c: True), [1])


class MinimiserTest(unittest.TestCase):
    FX = df.make_fixture(
        "t", ["alpha beta", "foo qux bar", "end"],
        [["w", "motion"], ["3l", "motion"], ["ixy<Esc>", "insert:i"], ["2wjdd", "op:dd"], ["P", "simple:P"],
         ["gg", "motion"]], ("regs",))

    def run_one(self, fx, deadline=None):
        diffs = planted(fx)
        sig = df.gs.signature(diffs)
        state = {}
        jobs = {"k": (df.minimise(fx, sig, diffs, state), state)}
        return df.run_minimisers(jobs, fake_evaluate, deadline or time.monotonic() + 60)["k"]

    def test_a_planted_divergence_minimises_to_its_cause(self):
        # Every stage has work: commands, lines, the keys inside a command (`2wj` before `dd`), words.
        got = self.run_one(self.FX)
        self.assertEqual(got["fixture"]["keys"], "dd<Esc>")
        self.assertEqual(got["fixture"]["lines"], ["qux"])
        self.assertEqual(got["diffs"], ["text ['x'] != ['y']"])
        self.assertNotIn("partial", got)

    def test_the_minimiser_keeps_the_signature(self):
        # Dropping `dd` would leave only the cursor divergence of `x`: that is another finding, not this one.
        fx = df.make_fixture("t", ["qux"], [["x", "simple:x"], ["dd", "op:dd"]], ())
        got = self.run_one(fx)
        self.assertEqual(df.gs.signature(got["diffs"]), ("text",))
        self.assertIn("dd", got["fixture"]["keys"])

    def test_the_stages_repeat_until_nothing_is_removed(self):
        # A `zap` word needs a `j` key: the keys stage can drop `j` only after the words stage dropped `zap`.
        def ev(batch):
            out = []
            for fx in batch:
                toks, words = df.tokens(fx["keys"]), " ".join(fx["lines"]).split()
                hit = "qux" in words and ["d", "d"] == toks[-3:-1] and ("j" in toks or "zap" not in words)
                out.append(["text a != b"] if hit else [])
            return out
        fx = df.make_fixture("t", ["foo qux zap"], [["jdd", "op:dd"]], ())
        state = {}
        got = df.run_minimisers({"k": (df.minimise(fx, ("text",), ["text a != b"], state), state)}, ev,
                                time.monotonic() + 60)["k"]
        self.assertEqual((got["fixture"]["keys"], got["fixture"]["lines"]), ("dd<Esc>", ["qux"]))
        self.assertEqual(got["passes"], 3)
        self.assertNotIn("partial", got)

    def test_a_bracket_span_the_session_types_survives_the_keys_stage(self):
        ev = lambda batch: [["text a != b"] if "<2i>" in fx["keys"] else [] for fx in batch]  # noqa: E731
        fx = df.make_fixture("t", ["a"], [["j<2i>", "op:<:tobj"]], ())
        state = {}
        got = df.run_minimisers({"k": (df.minimise(fx, ("text",), ["text a != b"], state), state)}, ev,
                                time.monotonic() + 60)["k"]
        self.assertEqual(got["fixture"]["keys"], "<2i><Esc>")

    def test_a_spent_budget_returns_the_progress_so_far(self):
        got = self.run_one(self.FX, deadline=time.monotonic() - 1)
        self.assertTrue(got["partial"])
        self.assertEqual(got["fixture"]["keys"], self.FX["keys"])

    def test_a_fixture_line_refuses_what_the_oracle_refuses(self):
        fx = df.make_fixture("t", ["a"], [["x", "simple:x"]], ())
        with self.assertRaisesRegex(ValueError, "raw"):
            df.fixture_line({**fx, "keys": "x\x1b"}, "i1_x")
        with self.assertRaisesRegex(ValueError, "plain file name"):
            df.fixture_line({**fx, "disk": "a/b"}, "i1_x")

    def test_the_fixture_line_is_the_oracle_encoding(self):
        got = self.run_one(self.FX)
        line = df.fixture_line({**got["fixture"], "feed": "typed"}, "i1_x")
        self.assertEqual(df.json.loads(line), {"name": "i1_x", "lines": ["qux"], "keys": "dd<Esc>", "disk": "f.txt",
                                               "setup": df.SETUP, "observe": ["regs"], "feed": "typed"})


class Clock:
    """A fake `time.monotonic` that moves only when the evaluator runs."""

    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now


class FuzzTest(unittest.TestCase):
    def test_comparison_stops_at_half_the_budget(self):
        clock = Clock()

        def slow(batch):
            clock.now += 1.0
            return [[] for _ in batch]

        with mock.patch.object(df.time, "monotonic", clock):
            rec = df.fuzz(3, 100, 10, slow, (), batch=1, max_minimise=0, log=lambda _: None)
        self.assertEqual(rec["cases"], 5)

    def test_each_class_minimises_its_smallest_session(self):
        always = lambda batch: [["text a != b"] for _ in batch]  # noqa: E731
        seen = []
        real = df.minimise

        def spy(fx, sig, diffs, state=None):
            seen.append(fx)
            return real(fx, sig, diffs, state)

        with mock.patch.object(df, "minimise", spy):
            df.fuzz(5, 80, 30, always, (), batch=20, max_minimise=50, log=lambda _: None)
        classes = {}
        for fx in df.cases(5, 80, ()):
            classes.setdefault(df.bucket(fx, ["text a != b"]), []).append(fx)
        self.assertTrue(any(len(m) > 1 for m in classes.values()))
        self.assertEqual(len(seen), len(classes))
        for fx in seen:
            members = classes[df.bucket(fx, ["text a != b"])]
            self.assertEqual(df.gs.size(fx), min(df.gs.size(m) for m in members))

    def test_core_classes_are_minimised_first_then_the_largest(self):
        # Every case diverges; one case in five on the text (core), the rest on a mark (extended).
        def ev(batch):
            return [["text a != b"] if int(fx["name"].rsplit("-", 1)[1]) % 5 == 0 else ["mark 'a [1,0] != [2,0]"]
                    for fx in batch]
        rec = df.fuzz(5, 120, 30, ev, (), batch=40, max_minimise=3, log=lambda _: None)
        classes = {}
        for i, fx in enumerate(df.cases(5, 120, ())):
            d = ev([{**fx, "name": f"x-{i}"}])[0]
            classes.setdefault(df.bucket(fx, d), 0)
            classes[df.bucket(fx, d)] += 1
        core = sorted((k for k in classes if k.startswith("text")), key=lambda k: -classes[k])
        self.assertGreater(len(classes), 3)
        self.assertGreaterEqual(len(core), 3)
        self.assertLess(classes[core[2]], max(classes.values()))
        got = [f["bucket"] for f in rec["findings"]]
        self.assertEqual([classes[k] for k in got], [classes[k] for k in core[:3]])
        self.assertTrue(all(k.startswith("text") for k in got), got)
        self.assertFalse(any(f["partial"] for f in rec["findings"]))

    def test_a_run_reports_minimised_classes(self):
        logs = []
        rec = df.fuzz(3, 60, 30, fake_evaluate, (), batch=16, max_minimise=4, log=logs.append)
        self.assertEqual(rec["cases"], 60)
        self.assertGreater(rec["divergent"], 0)
        self.assertLessEqual(len(rec["findings"]), 4)
        for f in rec["findings"]:
            self.assertTrue(planted({"keys": f["keys"], "lines": f["lines"]}))
            self.assertLessEqual(len(f["keys"]), len(f["original"]["keys"]))
            df.json.loads(f["fixture"])


def _fake_bin(directory, body):
    """An executable `vim` test binary stand-in running the Python `body` (it reads RUSE_PARITY_CORPUS)."""
    path = os.path.join(directory, "fake-vim")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(f"#!{sys.executable}\nimport json, os, sys, time\n{body}\n")
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
    return path


# Answers every session with no diffs, except: a session whose keys hold `HANG` sleeps, one with `BOOM` exits 1.
_FAKE = """
fx = json.load(open(os.environ["RUSE_PARITY_CORPUS"]))["fixtures"]
if any("HANG" in f["keys"] for f in fx):
    time.sleep(30)
if any("BOOM" in f["keys"] for f in fx):
    print("panicked reading", os.environ["RUSE_PARITY_CORPUS"], file=sys.stderr)
    sys.exit(1)
json.dump([{"name": f["name"], "diffs": []} for f in fx], open(os.environ["RUSE_PARITY_REPORT"], "w"))
"""


def _captured(specs, jobs):
    """`gen_sessions.capture` without nvim: every session observed, none typed (a recapture drops an old
    `feed`, as `capture_one` does)."""
    return [{**{k: v for k, v in s.items() if k != "feed"}, "expect": {"text": s["lines"]}} for s in specs]


class ReplayFailureTest(unittest.TestCase):
    def evaluate(self, keys, extra=None):
        with tempfile.TemporaryDirectory() as tmp:
            replay = df.RuseReplay(_fake_bin(tmp, _FAKE), threads=2, per_session_s=0.2, margin_s=0.3)
            stats = {}
            ev = df.real_evaluator(replay, 1, Path(tmp), stats)
            batch = [{**df.make_fixture(f"c{i}", ["a"], [[k, "x"]], ()), **(extra or {})}
                     for i, k in enumerate(keys)]
            with mock.patch.object(df.gs, "capture", _captured):
                t0 = time.monotonic()
                got = ev(batch)
            return got, stats, batch, time.monotonic() - t0

    def test_a_hang_is_bisected_to_its_session_and_the_rest_compared(self):
        got, stats, _, took = self.evaluate(["x", "HANG", "y", "z"])
        self.assertEqual(got, [[], ["timeout"], [], []])
        self.assertLess(took, 15)
        self.assertEqual(len(stats["replay_failures"]), 1)

    def test_a_crash_is_bisected_to_its_session(self):
        got, stats, _, _ = self.evaluate(["x", "y", "BOOM"])
        self.assertEqual(got, [[], [], ["crash"]])
        # The scratch directory is gone after the run: the message names it as `<scratch>`.
        self.assertIn("panicked reading <scratch>/", stats["replay_failures"][0])

    def test_a_missing_report_row_is_not_compared(self):
        with tempfile.TemporaryDirectory() as tmp:
            replay = df.RuseReplay(_fake_bin(tmp, _FAKE), threads=2)
            ev = df.real_evaluator(replay, 1, Path(tmp), {})
            with mock.patch.object(replay, "run", lambda corpus, report, n: {}), \
                    mock.patch.object(df.gs, "capture", _captured):
                self.assertEqual(ev([df.make_fixture("c", ["a"], [["x", "x"]], ())]), [None])

    def test_a_recapture_drops_a_stale_typed_feed(self):
        got, _, batch, _ = self.evaluate(["x"], extra={"feed": "typed"})
        self.assertEqual(got, [[]])
        self.assertNotIn("feed", batch[0])

    def test_the_timeout_scales_with_the_batch(self):
        replay = df.RuseReplay("/bin/true", threads=3)
        self.assertEqual(replay.timeout_s(1), df.PER_SESSION_S + df.REPLAY_MARGIN_S)
        self.assertEqual(replay.timeout_s(7), 3 * df.PER_SESSION_S + df.REPLAY_MARGIN_S)

    def test_build_jobs_are_capped_at_half_the_cpus(self):
        with mock.patch.object(df.os, "cpu_count", lambda: 8):
            self.assertEqual(df.build_jobs(6), 4)
            self.assertEqual(df.build_jobs(2), 2)


def _pinned_nvim():
    try:
        df.oracle.assert_pin(df.oracle.nvim_version(), df.oracle.read_pin())
        return True
    except df.oracle.OracleError:
        return False


def _ruse_test_binary():
    """The newest built `vim` parity test binary, if any (never built here: a test does not run cargo)."""
    target = os.environ.get("CARGO_TARGET_DIR") or os.path.join(df.REPO_ROOT, "target")
    # `deps/` in cargo's classic layout; `build/<pkg>/<hash>/out/` in the per-package build-dir layout.
    found = glob.glob(os.path.join(target, "debug", "deps", "vim-*")) + \
        glob.glob(os.path.join(target, "debug", "build", "ruse-tui", "*", "out", "vim-*"))
    bins = [p for p in found if os.path.isfile(p) and os.access(p, os.X_OK) and not os.path.splitext(p)[1]]
    return max(bins, key=os.path.getmtime) if bins else None


@unittest.skipUnless(_pinned_nvim(), "the pinned nvim is not installed (tools/parity/install_pin.py neovim --install)")
class SmokeTest(unittest.TestCase):
    def test_the_oracle_observes_generated_cases(self):
        got = df.gs.capture(df.cases(904, 3, ("regs",)), 2)
        self.assertEqual([("expect" in c) or c.get("oracle_error") for c in got], [True, True, True])

    def test_a_few_cases_run_through_both_editors(self):
        binary = _ruse_test_binary()
        if binary is None:
            self.skipTest("no built `vim` parity test binary (cargo test -p ruse-tui --test vim --no-run)")
        with tempfile.TemporaryDirectory() as tmp:
            stats = {}
            ev = df.real_evaluator(df.RuseReplay(binary, threads=2), 2, Path(tmp), stats)
            rec = df.fuzz(904, 4, 40, ev, ("regs",), batch=4, max_minimise=0, log=lambda _: None)
        self.assertEqual(rec["cases"], 4)
        self.assertEqual(stats["evaluated"], 4)


if __name__ == "__main__":
    unittest.main()
