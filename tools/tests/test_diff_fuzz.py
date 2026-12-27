"""`tools/parity/diff_fuzz.py` (#904): seeded cases are reproducible, the vocabulary agrees with the census, and the
minimiser reduces a planted divergence to its cause, never slipping to another. The minimiser runs against a fake
differ here; the smoke test runs a few real cases when the pinned nvim is present."""
import glob
import importlib.util
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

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

    def test_keys_split_and_join_as_both_editors_read_them(self):
        self.assertEqual(df.tokens("d<C-v>j<<CR>i<tag><Esc>"),
                         ["d", "<C-v>", "j", "<", "<CR>", "i", "<", "t", "a", "g", ">", "<Esc>"])
        self.assertEqual(df.join_keys(["<", "<CR>"]), "<<CR>")
        # Dropping keys must not make a new key out of the rest.
        self.assertIsNone(df.join_keys(["<", "C", "-", "v", ">"]))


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

    def test_a_spent_budget_returns_the_progress_so_far(self):
        got = self.run_one(self.FX, deadline=time.monotonic() - 1)
        self.assertTrue(got["partial"])
        self.assertEqual(got["fixture"]["keys"], self.FX["keys"])

    def test_the_fixture_line_is_the_oracle_encoding(self):
        got = self.run_one(self.FX)
        line = df.fixture_line({**got["fixture"], "feed": "typed"}, "i1_x")
        self.assertEqual(df.json.loads(line), {"name": "i1_x", "lines": ["qux"], "keys": "dd<Esc>", "disk": "f.txt",
                                               "setup": df.SETUP, "observe": ["regs"], "feed": "typed"})


class FuzzTest(unittest.TestCase):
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
