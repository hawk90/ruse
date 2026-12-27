"""The nvim oracle's fixture inputs are data files (#1590): `tools/parity/oracle.py` loads
tools/parity/fixtures/nvim/*.jsonl in a fixed order and refuses a file it would not know where to place."""
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path

from . import _support  # noqa: F401

PATH = os.path.join(_support.TOOLS, "parity", "oracle.py")
SPEC = importlib.util.spec_from_file_location("oracle", PATH)
oracle = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(oracle)


class OracleFixturesTest(unittest.TestCase):
    def _dir(self, files: dict[str, str]) -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for name, text in files.items():
            (Path(tmp.name) / name).write_text(text, encoding="utf-8")
        return Path(tmp.name)

    def test_load_order_is_legacy_by_name_then_issues_by_number(self):
        d = self._dir({
            "i1600.jsonl": '{"name": "c", "lines": [""], "keys": "x"}\n',
            "01-legacy.jsonl": '{"name": "b", "lines": [""], "keys": "x"}\n',
            "i999.jsonl": '{"name": "z", "lines": [""], "keys": "x"}\n',
            "00-legacy.jsonl": '# a comment\n\n{"name": "a", "lines": [""], "keys": "x"}\n',
        })
        names = [f["name"] for f in oracle.load_fixtures(d)]
        self.assertEqual(names, ["a", "b", "z", "c"])

    def test_a_dotfile_is_skipped(self):
        d = self._dir({"i1.jsonl": '{"name": "a", "lines": [""], "keys": "x"}\n', ".DS_Store": "\x00Bud1"})
        self.assertEqual([f["name"] for f in oracle.load_fixtures(d)], ["a"])

    def test_strings_round_trip_exactly(self):
        spec = {"name": "t", "lines": ["a\t \u0085  ", "\xff"], "keys": "\tj\x7f", "bytes": True}
        d = self._dir({"i1.jsonl": json.dumps(spec) + "\n"})
        self.assertEqual(oracle.load_fixtures(d), [spec])

    def test_keys_with_a_raw_c0_byte_are_refused(self):
        """#2556: a raw C0 byte but the tab, anywhere in the keys, is refused, naming the spelling to use."""
        for raw, spelling in (("\x16", "<C-v>"), ("\x00", "<Nul>"), ("\x1b", "<Esc>"), ("\r", "<CR>"),
                              ("\x01", "<C-a>"), ("\x08", "<BS>"), ("\x17", "<C-w>")):
            for keys in (f"{raw}jjcX", f"jj{raw}x", f"jjcX{raw}"):
                spec = {"name": "t", "lines": ["abc"], "keys": keys}
                d = self._dir({"i1.jsonl": json.dumps(spec) + "\n"})
                with self.assertRaisesRegex(oracle.OracleError, rf"i1\.jsonl:1: .*spell it {spelling}"):
                    oracle.load_fixtures(d)
        for b in range(0, 0x20):
            self.assertEqual(oracle.keys_problem(f"j{chr(b)}j") is None, b == 0x09, hex(b))
        for b in range(0x20, 0x100):
            self.assertIsNone(oracle.keys_problem(f"j{chr(b)}j"), hex(b))
        self.assertIsNone(oracle.keys_problem("<C-v>jjcX<Esc>"))

    def test_unknown_file_name_is_refused(self):
        d = self._dir({"fixtures.json": "{}\n"})
        with self.assertRaises(oracle.OracleError):
            oracle.load_fixtures(d)

    def test_bad_line_names_file_and_line(self):
        d = self._dir({"i7.jsonl": '# ok\n{"name": "x", "lines": []}\n'})
        with self.assertRaisesRegex(oracle.OracleError, r"i7\.jsonl:2"):
            oracle.load_fixtures(d)

    def test_disk_is_a_plain_file_name_without_bytes_or_file(self):
        base = {"name": "d", "lines": ["a"], "keys": "x"}
        ok = self._dir({"i1.jsonl": json.dumps({**base, "disk": "f.txt"}) + "\n"})
        self.assertEqual(oracle.load_fixtures(ok)[0]["disk"], "f.txt")
        for bad in ({"disk": "../f.txt"}, {"disk": "a/b"}, {"disk": ".."}, {"disk": ""},
                    {"disk": "f.txt", "bytes": True}, {"disk": "f.txt", "file": "g.py"}):
            d = self._dir({"i1.jsonl": json.dumps({**base, **bad}) + "\n"})
            with self.assertRaisesRegex(oracle.OracleError, r"i1\.jsonl:1"):
                oracle.load_fixtures(d)

    def test_feed_is_typed_or_absent(self):
        base = {"name": "f", "lines": ["a"], "keys": "x"}
        ok = self._dir({"i1.jsonl": json.dumps({**base, "feed": "typed"}) + "\n"})
        self.assertTrue(oracle.feeds_typed(oracle.load_fixtures(ok)[0]))
        self.assertFalse(oracle.feeds_typed(base))
        d = self._dir({"i1.jsonl": json.dumps({**base, "feed": "batch"}) + "\n"})
        with self.assertRaisesRegex(oracle.OracleError, r"i1\.jsonl:1"):
            oracle.load_fixtures(d)

    def test_feed_problems_keep_artifacts_out_of_the_divergence_list(self):
        """#1622, offline: `run` stands in for nvim, giving each fixture's answer under the other feed. The
        answers differ in what real artifacts differ in (a mark, the mode), not in the text."""
        settled = {"mode": "n", "text": ["a"], "marks": {".": [1, 1]}}
        other_mark = {"mode": "n", "text": ["a"], "marks": {".": [1, 3]}}
        other_mode = {"mode": "v", "text": ["a"], "marks": {".": [1, 1]}}
        insert_same_text = {"mode": "i", "text": ["a"], "marks": {".": [1, 3]}}
        insert_other_text = {"mode": "i", "text": ["b"], "marks": {".": [1, 1]}}
        cases = {  # name: (feed, its recorded expect, its answer under the other feed, problem expected)
            "listed_mark_artifact": (None, settled, other_mark, True),
            "listed_mode_artifact": (None, settled, other_mode, True),
            "listed_real": (None, settled, settled, False),
            # The end-of-keys contract: ending Insert can change the text too (`3ix`, an abbreviation).
            "listed_ends_in_insert": (None, settled, insert_same_text, False),
            "listed_insert_other_text": (None, settled, insert_other_text, False),
            "listed_unsettled": (None, settled, oracle.Unsettled("waits"), False),
            "unlisted_artifact": (None, settled, other_mark, False),  # not listed: the comparator decides
            "typed_artifact": ("typed", settled, other_mark, False),
            "typed_for_nothing": ("typed", settled, settled, True),
            "typed_unsettled": ("typed", {"mode": "i"}, insert_same_text, True),
        }
        specs = [{"name": n, **({"feed": f} if f else {})} for n, (f, _, _, _) in cases.items()]
        expects = {n: c[1] for n, c in cases.items()}
        listed = {n for n in cases if n.startswith("listed_")}

        def run(spec, typed):
            self.assertEqual(typed, not oracle.feeds_typed(spec))
            got = cases[spec["name"]][2]
            if isinstance(got, Exception):
                raise got
            return got

        problems = oracle.feed_problems(specs, expects, listed, run=run)
        named = sorted(p.split("`")[1] for p in problems)
        self.assertEqual(named, sorted(n for n, c in cases.items() if c[3]), problems)
        self.assertIn("oracle artifact", next(p for p in problems if "listed_mark_artifact" in p))

    def test_committed_known_divergences_parse(self):
        listed = oracle.listed_divergences()
        self.assertGreater(len(listed), 100)
        self.assertNotIn("cm_insert_typed_run", listed)

    def test_committed_fixtures_load_with_unique_names(self):
        names = [f["name"] for f in oracle.FIXTURES]
        self.assertGreater(len(names), 5000)
        self.assertEqual(len(names), len(set(names)))


if __name__ == "__main__":
    unittest.main()
