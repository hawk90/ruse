"""The screen oracle's pure parts (#2103, D-095): `tools/parity/screen_oracle.py` loads only well-formed screen
fixtures, refuses one whose keys err or do not settle in nvim, and keeps feed artifacts out of the corpus (#1622).
Nothing here runs nvim; `screen_oracle.py --selftest` covers the probe."""
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path

from . import _support  # noqa: F401

PATH = os.path.join(_support.TOOLS, "parity", "screen_oracle.py")
SPEC = importlib.util.spec_from_file_location("screen_oracle", PATH)
screen = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(screen)

OK = {"name": "a", "lines": ["x"], "size": [20, 5], "keys": ""}


class ScreenFixturesTest(unittest.TestCase):
    def _dir(self, files: dict[str, str]) -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for name, text in files.items():
            (Path(tmp.name) / name).write_text(text, encoding="utf-8")
        return Path(tmp.name)

    def test_a_well_formed_fixture_passes(self):
        self.assertIsNone(screen.fixture_problem(OK))
        self.assertIsNone(screen.fixture_problem({**OK, "set": "nu", "feed": "typed", "resize": [[30, 8]]}))

    def test_malformed_fixtures_are_refused(self):
        for bad in (
            {k: v for k, v in OK.items() if k != "size"},
            {**OK, "size": [11, 5]},           # under nvim's 12 columns (E594)
            {**OK, "size": [20, 2]},           # no window row
            {**OK, "resize": [[20]]},
            {**OK, "feed": "batch"},
            {**OK, "set": "nu | set list"},
            {**OK, "lines": "x"},
            {**OK, "colour": True},
        ):
            self.assertIsNotNone(screen.fixture_problem(bad), bad)

    def test_a_fixture_with_a_tab_names_its_tabstop(self):
        tab = {**OK, "lines": ["\tx"]}
        self.assertIsNotNone(screen.fixture_problem(tab))
        self.assertIsNotNone(screen.fixture_problem({**tab, "set": "list"}))
        self.assertIsNone(screen.fixture_problem({**tab, "set": "ts=8"}))
        self.assertIsNone(screen.fixture_problem({**tab, "set": "list tabstop=4"}))

    def test_load_order_and_names(self):
        d = self._dir({
            "i20.jsonl": json.dumps({**OK, "name": "b"}) + "\n",
            "i3.jsonl": "# comment\n\n" + json.dumps(OK) + "\n",
        })
        self.assertEqual([f["name"] for f in screen.load_fixtures(d)], ["a", "b"])

    def test_bad_files_and_duplicate_names_are_refused(self):
        with self.assertRaises(screen.OracleError):
            screen.load_fixtures(self._dir({"01-legacy.jsonl": json.dumps(OK) + "\n"}))
        with self.assertRaisesRegex(screen.OracleError, r"i7\.jsonl:2"):
            screen.load_fixtures(self._dir({"i7.jsonl": "# ok\n" + json.dumps({**OK, "size": [5, 5]}) + "\n"}))
        with self.assertRaisesRegex(screen.OracleError, "duplicate"):
            screen.load_fixtures(self._dir({"i1.jsonl": json.dumps(OK) + "\n" + json.dumps(OK) + "\n"}))

    def test_the_committed_fixtures_load(self):
        names = [f["name"] for f in screen.load_fixtures()]
        self.assertTrue(names)
        self.assertTrue(all(n.startswith("scr_") for n in names), names)

    def test_keys_that_err_or_do_not_settle_are_refused(self):
        frames = [{"text": ["x"], "caret": [0, 0]}]
        self.assertIsNone(screen.settled_problem(OK, {"mode": "n", "emsg": "", "frames": frames}))
        self.assertIsNotNone(screen.settled_problem(OK, {"mode": "i", "emsg": "", "frames": frames}))
        self.assertIsNotNone(screen.settled_problem(OK, {"mode": "n", "emsg": "E492: x", "frames": frames}))

    def test_feed_artifacts_are_refused_both_ways_round(self):
        one = [{"text": ["x"], "caret": [0, 0]}]
        other = [{"text": ["y"], "caret": [0, 0]}]
        batch, typed = {**OK, "name": "b"}, {**OK, "name": "t", "feed": "typed"}
        recorded = {"b": one, "t": one}
        same = lambda spec, typed_: one  # noqa: E731
        differs = lambda spec, typed_: other  # noqa: E731
        self.assertEqual(screen.feed_problems([batch], recorded, same), [])
        self.assertEqual(len(screen.feed_problems([batch], recorded, differs)), 1)
        self.assertEqual(screen.feed_problems([typed], recorded, differs), [])
        self.assertEqual(len(screen.feed_problems([typed], recorded, same)), 1)

    def test_the_other_feed_is_the_one_run(self):
        seen = []

        def run(spec, typed_):
            seen.append((spec["name"], typed_))
            return [{"text": [], "caret": [0, 0]}]

        screen.feed_problems([{**OK, "name": "b"}, {**OK, "name": "t", "feed": "typed"}],
                             {"b": [], "t": []}, run)
        self.assertEqual(seen, [("b", True), ("t", False)])

    def test_entry_frames_reads_resizes_in_order(self):
        entry = {"expect": {"text": ["a"], "caret": [0, 0],
                            "resized": [{"size": [20, 5], "text": ["b"], "caret": [0, 1]}]}}
        self.assertEqual(screen.entry_frames(entry), [{"text": ["a"], "caret": [0, 0]},
                                                      {"text": ["b"], "caret": [0, 1]}])


if __name__ == "__main__":
    unittest.main()
