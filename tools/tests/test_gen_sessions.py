"""`tools/parity/gen_sessions.py` records each generated session under the feed a user's typing gives (#2558):
the batch answer, unless #1622's `feed_problems` finds it an oracle artifact. Offline: `oracle.run_neovim`
stands in for nvim."""
import importlib.util
import os
import sys
import unittest
from unittest import mock

from . import _support  # noqa: F401

sys.path.insert(0, os.path.join(_support.TOOLS, "parity"))
SPEC = importlib.util.spec_from_file_location(
    "gen_sessions", os.path.join(_support.TOOLS, "parity", "gen_sessions.py"))
gen = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gen)


def state(text, mode="n", mark=None):
    """A `run_neovim` answer: the fields `expect_of` reads."""
    return {"text": text, "cursor": [1, 0], "reg_unnamed": {}, "reg0": {}, "emsg": "", "failed": None,
            "mode": mode, "marks": {".": mark} if mark else {}, "vmode": "", "regs": {}, "visual": None}


SESSION = {"name": "g1-0-0", "lines": ["abc"], "keys": "ixy<Esc>", "disk": "f.txt", "setup": "",
           "observe": ["marks"], "units": [["ixy<Esc>", "insert:i"]]}


class CaptureFeedTest(unittest.TestCase):
    def capture(self, batch, typed, spec=SESSION):
        def run(lines, keys, setup, file, raw, undo, disk, typed_=False):
            got = typed if typed_ else batch
            if isinstance(got, Exception):
                raise got
            return got

        with mock.patch.object(gen.oracle, "run_neovim", side_effect=run):
            return gen.capture_one(spec)

    def test_a_batch_artifact_is_recorded_typed(self):
        got = self.capture(state(["xyabc"], mark=[1, 0]), state(["xyabc"], mark=[1, 1]))
        self.assertEqual(got["feed"], "typed")
        self.assertEqual(got["expect"]["marks"], {".": [1, 1]})

    def test_the_same_answer_keeps_the_batch_feed(self):
        got = self.capture(state(["xyabc"]), state(["xyabc"]))
        self.assertNotIn("feed", got)
        self.assertEqual(got["expect"]["text"], ["xyabc"])

    def test_a_typed_run_that_does_not_settle_keeps_the_batch_answer(self):
        for typed in (gen.oracle.Unsettled("waits"), state(["xyabc"], mode="i", mark=[1, 1])):
            got = self.capture(state(["xyabc"], mark=[1, 0]), typed)
            self.assertNotIn("feed", got, typed)
            self.assertEqual(got["expect"]["marks"], {".": [1, 0]})

    def test_oracle_errors_are_recorded_and_a_recapture_drops_the_old_feed(self):
        got = self.capture(gen.oracle.OracleError("nvim failed"), state(["x"]))
        self.assertIn("nvim failed", got["oracle_error"])
        got = self.capture(state(["x"]), gen.oracle.OracleError("timed out"))
        self.assertIn("typed: timed out", got["oracle_error"])
        # A shrink candidate carries its parent's capture; it is captured afresh.
        stale = {**SESSION, "feed": "typed", "expect": {"text": ["old"]}}
        got = self.capture(state(["x"]), state(["x"]), spec=stale)
        self.assertNotIn("feed", got)
        self.assertEqual(got["expect"]["text"], ["x"])


if __name__ == "__main__":
    unittest.main()
