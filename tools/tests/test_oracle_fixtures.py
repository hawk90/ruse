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

    def test_strings_round_trip_exactly(self):
        spec = {"name": "t", "lines": ["a\t \u0085  ", "\xff"], "keys": "\x16j\x1b", "bytes": True}
        d = self._dir({"i1.jsonl": json.dumps(spec) + "\n"})
        self.assertEqual(oracle.load_fixtures(d), [spec])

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
        """#1622, offline: `run` stands in for nvim, giving each fixture's answer under the other feed."""
        settled, other, insert = {"mode": "n", "text": ["a"]}, {"mode": "n", "text": ["b"]}, {"mode": "i"}
        specs = [
            {"name": "listed_artifact"},                     # listed; typed, nvim answers otherwise
            {"name": "listed_real"},                         # listed; the same answer either way
            {"name": "listed_ends_in_insert"},               # listed; typed, the keys end in Insert
            {"name": "unlisted_artifact"},                   # not listed: the comparator decides
            {"name": "typed_artifact", "feed": "typed"},     # typed; the batch answer differs
            {"name": "typed_for_nothing", "feed": "typed"},  # typed; the batch answer is the same
            {"name": "typed_unsettled", "feed": "typed"},    # typed; the keys end in Insert
        ]
        expects = {s["name"]: settled for s in specs}
        expects["typed_unsettled"] = insert
        under_other_feed = {"listed_artifact": other, "listed_real": settled, "listed_ends_in_insert": insert,
                            "unlisted_artifact": other, "typed_artifact": other,
                            "typed_for_nothing": settled, "typed_unsettled": insert}
        listed = {"listed_artifact", "listed_real", "listed_ends_in_insert"}
        problems = oracle.feed_problems(specs, expects, listed, run=lambda spec, typed: under_other_feed[spec["name"]])
        named = sorted(p.split("`")[1] for p in problems)
        self.assertEqual(named, ["listed_artifact", "typed_for_nothing", "typed_unsettled"], problems)
        self.assertIn("oracle artifact", next(p for p in problems if "listed_artifact" in p))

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
