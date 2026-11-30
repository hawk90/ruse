"""The Ex command table (RFC-0033 slice 1a, D-074): `extract_neovim.py`'s table facts (`_ex_slug`,
`ex_min_abbrevs`), `gen_ex_table.py`'s rendering, and `gov ex_table_sync` on the checked-in files."""
import copy
import importlib.util
import os
import tempfile
import unittest
from collections import Counter

from . import _support  # noqa: F401


def _load(name):
    path = os.path.join(_support.TOOLS, "parity", f"{name}.py")
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


xn = _load("extract_neovim")
gen = _load("gen_ex_table")


class TestSlug(unittest.TestCase):
    def test_lt_and_gt_get_distinct_ids(self):
        # #1964: `_slug` strips `<`/`>`, so both were `empty`.
        self.assertEqual(xn._ex_slug("<"), "x3c")
        self.assertEqual(xn._ex_slug(">"), "x3e")
        self.assertEqual(xn._ex_slug("!"), "x21")
        self.assertEqual(xn._ex_slug("write"), "write")

    def test_key_slugs_are_unchanged(self):
        # The fix is scoped to Ex names: key notation keeps its ids.
        self.assertEqual(xn._slug("<C-a>"), "C-a")
        self.assertEqual(xn._slug("<"), "empty")


class TestMinAbbrevs(unittest.TestCase):
    def test_first_match_in_table_order(self):
        names = ["append", "abbreviate", "delete", "delcommand", "k", "keepmarks", "keepjumps",
                 "substitute", "sign", "silent", "Next", "!"]
        got = dict(zip(names, xn.ex_min_abbrevs(names)))
        self.assertEqual(got["append"], 1)
        self.assertEqual(got["abbreviate"], 2)
        self.assertEqual(got["delete"], 1)
        self.assertEqual(got["delcommand"], 4)
        self.assertEqual(got["keepmarks"], 3)  # `:ke` is `:k e`
        self.assertEqual(got["keepjumps"], 5)
        self.assertEqual(got["sign"], 3)  # `:si` is `:s` with the `i` flag
        self.assertEqual(got["silent"], 3)
        self.assertEqual(got["Next"], 1)
        self.assertEqual(got["!"], 1)


class TestInventory(unittest.TestCase):
    def test_ids_unique_and_order_complete(self):
        doc = gen.load_inventory()
        items = doc["items"]
        dup = [i for i, n in Counter(it["id"] for it in items).items() if n > 1]
        self.assertEqual(dup, [])
        self.assertEqual(sorted(i["order"] for i in items), list(range(len(items))))

    def test_minimums_match_the_table_rule(self):
        items = sorted(gen.load_inventory()["items"], key=lambda i: i["order"])
        names = [i["command"] for i in items]
        self.assertEqual([i["min_abbrev"] for i in items], xn.ex_min_abbrevs(names))


class TestGenerator(unittest.TestCase):
    def test_checked_in_table_is_current(self):
        self.assertFalse(gen.stale())

    def test_a_changed_inventory_makes_the_table_stale(self):
        doc = copy.deepcopy(gen.load_inventory())
        doc["items"][0]["min_abbrev"] += 1
        self.assertTrue(gen.stale(doc))

    def test_missing_table_is_stale(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertTrue(gen.stale(table_path=os.path.join(d, "ex_table.rs")))

    def test_rows_in_order_with_flags(self):
        src = gen.render_table(gen.load_inventory())
        self.assertIn('ExDef { name: "append", min: 1, addr: Addr::Lines,', src)
        self.assertIn('name: "sign", min: 3', src)
        self.assertLess(src.index('"append"'), src.index('"abbreviate"'))

    def test_gov_check_passes(self):
        from rusekit.gov import ex_table_sync
        self.assertEqual(ex_table_sync.main([]), 0)


if __name__ == "__main__":
    unittest.main()
