"""The screen oracle's pure parts (#2103, D-095): `tools/parity/screen_oracle.py` loads only well-formed screen
fixtures, refuses one whose keys err or do not settle in nvim, and keeps feed artifacts out of the corpus (#1622).
Nothing here runs nvim; `screen_oracle.py --selftest` covers the probe."""
import importlib.util
import json
import os
import re
import tempfile
import unittest
from pathlib import Path

from . import _support  # noqa: F401

PATH = os.path.join(_support.TOOLS, "parity", "screen_oracle.py")
SPEC = importlib.util.spec_from_file_location("screen_oracle", PATH)
screen = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(screen)
ORACLE_SPEC = importlib.util.spec_from_file_location(
    "oracle_for_drift", os.path.join(_support.TOOLS, "parity", "oracle.py"))
oracle = importlib.util.module_from_spec(ORACLE_SPEC)
ORACLE_SPEC.loader.exec_module(oracle)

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
            {**OK, "keys": "jd\x16"},          # #2556
            {**OK, "keys": "jd\x1bx"},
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

    def test_a_dotfile_is_skipped(self):
        d = self._dir({"i3.jsonl": json.dumps(OK) + "\n", ".DS_Store": "\x00Bud1"})
        self.assertEqual([f["name"] for f in screen.load_fixtures(d)], ["a"])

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
        entry = {"expect": {"text": ["a"], "caret": [0, 0], "skipcol": 0,
                            "resized": [{"size": [20, 5], "text": ["b"], "caret": [0, 1], "skipcol": 3}]}}
        self.assertEqual(screen.entry_frames(entry), [{"text": ["a"], "caret": [0, 0], "skipcol": 0},
                                                      {"text": ["b"], "caret": [0, 1], "skipcol": 3}])


    def test_a_set_may_not_change_the_normalised_options(self):
        for held in ("ls=2", "laststatus=0", "ch=2", "so=0", "scrolloff=5", "nospr", "nosplitbelow",
                     "nu sb!", "invspr", "so&", "lines=10", "columns=80", "co=80", "window=5", "stal=2",
                     "showtabline=2", "wbr=x", "winbar=x"):
            self.assertIsNotNone(screen.fixture_problem({**OK, "set": held}), held)
        for free in ("nu", "nonu", "nowrap", "siso=5", "sbr=>>", "nuw=6", "list lcs=space:."):
            self.assertIsNone(screen.fixture_problem({**OK, "set": free}), free)

    def test_a_smooth_scroll_fixture_must_skip_columns(self):
        frames = lambda skip: {"frames": [{"text": [], "caret": [0, 0], "skipcol": skip}]}  # noqa: E731
        self.assertIsNotNone(screen.scroll_problem({"name": "scr_smoothscroll_x"}, frames(0)))
        self.assertIsNone(screen.scroll_problem({"name": "scr_smoothscroll_x"}, frames(56)))
        self.assertIsNone(screen.scroll_problem({"name": "scr_plain"}, frames(0)))

    def test_the_committed_smooth_scrolls_scroll(self):
        # #2576: at 'scrolloff' 5 nvim cancelled three of these scrolls; the corpus records skipcol to show it.
        corpus = json.loads(screen.DEFAULT_CORPUS.read_text(encoding="utf-8"))
        tagged = [e for e in corpus["fixtures"] if screen.SCROLL_TAG in e["name"]]
        self.assertGreaterEqual(len(tagged), 3)
        for e in tagged:
            self.assertGreater(e["expect"].get("skipcol") or 0, 0, e["name"])

    def test_the_base_scrolloff_is_ruses_default(self):
        # nvim runs ruse's 'scrolloff' so a frame compares at the default users get (#2576).
        import yaml
        schema = yaml.safe_load(screen.REPO_ROOT.joinpath("spec", "config-schema.yaml").read_text())
        so = re.search(r"\bscrolloff=(\d+)", screen.BASE_SET).group(1)
        self.assertEqual(int(so), schema["settings"]["editor.scrolloff"]["default"])

    def test_keys_that_type_a_tab_name_their_tabstop(self):
        for keys in ("i<Tab><Esc>", "i<tab><Esc>", "i\t<Esc>"):
            self.assertIsNotNone(screen.fixture_problem({**OK, "keys": keys}), keys)
            self.assertIsNone(screen.fixture_problem({**OK, "keys": keys, "set": "ts=8"}), keys)


def _typed_feed_code(lua: str) -> list[str]:
    """The typed feed's code in a probe, `if input.typed then` through the batch `nvim_feedkeys`, without its
    comments and blank lines."""
    end = "vim.api.nvim_feedkeys(tc, 'xt', false)"
    block = lua[lua.index("if input.typed then"):lua.index(end) + len(end)]
    lines = (re.sub(r"\s+--\s.*$", "", ln).rstrip() for ln in block.split("\n"))
    return [ln for ln in lines if ln.strip() and not ln.strip().startswith("--")]


class TypedFeedDriftTest(unittest.TestCase):
    """The screen probe carries a copy of oracle.py's typed feed (#1622, D-095): the two must stay one contract."""

    def test_the_copied_typed_feed_matches_oracle_py(self):
        mine, theirs = _typed_feed_code(screen._LUA), _typed_feed_code(oracle._LUA)
        self.assertGreater(len(theirs), 50)
        self.assertEqual(mine, theirs)


if __name__ == "__main__":
    unittest.main()
