"""rusekit.docs.module_layout: the path-shaped layout rules P1-P3 (RFC-0054 R5, D-097)."""
import os
import shutil
import tempfile
import unittest

from . import _support  # noqa: F401
from rusekit import repo  # noqa: E402
from rusekit.docs import module_layout as ml  # noqa: E402

ROWS = "| Path | Rule | Reason |\n| --- | --- | --- |\n"


def _touch(root, rel, text=""):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w", encoding="utf-8") as fh:
        fh.write(text)


class CheckTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root)
        for rel in ("apps/tui/src/lib.rs", "apps/tui/src/ui/mod.rs", "apps/tui/src/ui/tests/mod.rs",
                    "apps/tui/src/ui/tests/render.rs", "apps/tui/src/ui/caret.rs",
                    "apps/tui/tests/lsp.rs", "apps/tui/tests/lsp/stop.rs",
                    "apps/tui/tests/lsp/stop.proptest-regressions", "apps/tui/tests/support/mod.rs",
                    "apps/tui/tests/fixtures/a.txt"):
            _touch(self.root, rel)

    def errors(self, rows=""):
        return ml.check(ROWS + rows, self.root)[0]

    def test_the_doc_on_main_is_current(self):
        self.assertEqual(ml.run(repo.ROOT), ([], []))

    def test_a_conforming_tree_passes(self):
        self.assertEqual(self.errors(), [])

    def test_p1_a_self_named_module_file_fails(self):
        _touch(self.root, "apps/tui/src/ui/caret/blink.rs")
        self.assertEqual([e[:3] for e in self.errors()], ["P1:"])

    def test_p2_a_suffixed_test_file_or_unit_tests_hub_fails(self):
        _touch(self.root, "apps/tui/src/ui/caret_tests.rs")
        _touch(self.root, "apps/tui/src/ui/unit_tests/a.rs")
        self.assertEqual(sorted(e[:3] for e in self.errors()), ["P2:", "P2:"])

    def test_p3_a_main_rs_or_a_stray_target_fails(self):
        _touch(self.root, "apps/tui/tests/vim/main.rs")
        _touch(self.root, "apps/tui/tests/loose.rs")
        errs = self.errors()
        self.assertTrue(any("vim/main.rs" in e for e in errs), errs)
        self.assertTrue(any("vim/` has no area root" in e for e in errs), errs)
        self.assertTrue(any("loose.rs` is a target" in e for e in errs), errs)

    def test_a_permanent_row_excuses_its_file_and_a_stale_row_fails(self):
        _touch(self.root, "apps/tui/tests/loose.rs")
        self.assertEqual(self.errors("| `apps/tui/tests/loose.rs` | P3 | runs alone |\n"), [])
        os.remove(os.path.join(self.root, "apps/tui/tests/loose.rs"))
        self.assertIn("matches no violation", self.errors("| `apps/tui/tests/loose.rs` | P3 | runs alone |\n")[0])


if __name__ == "__main__":
    unittest.main()
