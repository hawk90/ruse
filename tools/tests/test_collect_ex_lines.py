"""`tools/parity/collect_ex_lines.py` (RFC-0033 slice 1b, DT-2): the committed Ex-line corpus holds every line
the repo's tests and oracle fixtures type, so a new test feeds the differential."""
import importlib.util
import os
import tempfile
import unittest

from . import _support  # noqa: F401

PATH = os.path.join(_support.TOOLS, "parity", "collect_ex_lines.py")
SPEC = importlib.util.spec_from_file_location("collect_ex_lines", PATH)
cel = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cel)


class TestCorpus(unittest.TestCase):
    def test_committed_corpus_is_complete(self):
        self.assertEqual(cel.missing(), [], "run: python3 tools/parity/collect_ex_lines.py")

    def test_collects_calls_test_keys_and_probes(self):
        with tempfile.TemporaryDirectory() as root:
            src = os.path.join(root, "apps", "tui", "src")
            tests = os.path.join(root, "apps", "tui", "tests")
            fixtures = os.path.join(root, "tools", "parity", "fixtures", "nvim")
            for d in (src, tests, fixtures):
                os.makedirs(d)
            with open(os.path.join(src, "a.rs"), "w") as fh:
                fh.write('let x = parse_ex("2d|3d");\nlet y = "not:ex<CR>";\n')
            with open(os.path.join(tests, "b.rs"), "w") as fh:
                fh.write('h.keys(":s/a/b/<CR>j:%d<CR>");\n')
            with open(os.path.join(fixtures, "i1.jsonl"), "w") as fh:
                fh.write('# comment\n{"name": "x", "lines": [], "keys": "x:normal x<CR>"}\n')
            got = cel.collect(root)
        for want in ["2d|3d", "s/a/b/", "%d", "normal x", "silent! foo|2d"]:
            self.assertIn(want, got)
        # A plain string in a non-test source is not a typed line.
        self.assertNotIn("ex", got)

    def test_lines_with_control_chars_are_skipped(self):
        self.assertFalse(cel._keep("a\x16b"))
        self.assertTrue(cel._keep("a\tb"))


if __name__ == "__main__":
    unittest.main()
