"""rusekit.base: the base `gov ratchet` and the layout ratchet compare with (#884)."""
import os
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import base  # noqa: E402


class BaseTest(unittest.TestCase):
    def test_the_ref_follows_the_ci_base_branch(self):
        with mock.patch.dict(os.environ, {"GITHUB_BASE_REF": "release"}):
            self.assertEqual(base.base_ref(), "origin/release")
            self.assertTrue(base.missing_base_is_error())
        with mock.patch.dict(os.environ, {"GITHUB_BASE_REF": ""}):
            self.assertEqual(base.base_ref(), "origin/main")
            self.assertEqual(base.base_ref("origin/x"), "origin/x")
            self.assertFalse(base.missing_base_is_error())
            self.assertTrue(base.missing_base_is_error("origin/x"))

    def test_no_repository_gives_no_base(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(base.file_at_merge_base("a.md", "origin/main", d)[0], None)


if __name__ == "__main__":
    unittest.main()
