""".github/labels.yml: colors survive the sync's YAML 1.2 parse, and every label names its reader
(docs/operations/github-workflow.md §1)."""
import os
import re
import unittest

import yaml

from . import _support  # noqa: F401  (sys.path side effect)
from rusekit import repo  # noqa: E402

PATH = os.path.join(repo.ROOT, ".github", "labels.yml")


def label_lines():
    with open(PATH, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            if line.startswith("- {"):
                yield n, line


class TestLabelsFile(unittest.TestCase):
    def test_every_color_is_a_quoted_string(self):
        # EndBug/label-sync parses YAML 1.2, where an unquoted `5319e7` is a number;
        # PyYAML (YAML 1.1) reads it as a string, so loading the file cannot catch it.
        for n, line in label_lines():
            m = re.search(r"\bcolor:\s*([^,}\s]+)", line)
            self.assertIsNotNone(m, f"labels.yml:{n} has no color")
            self.assertRegex(m.group(1), r'^"[0-9a-fA-F]{6}"$', f"labels.yml:{n} color must be a quoted hex string")

    def test_every_label_is_one_flow_style_line(self):
        # The two checks here read lines; a block-style entry would slip past both.
        with open(PATH, encoding="utf-8") as f:
            labels = yaml.safe_load(f)
        self.assertEqual(len(labels), len(list(label_lines())), "write each label as one `- { ... }` line")

    def test_every_label_names_its_reader(self):
        for n, line in label_lines():
            m = re.search(r"\}\s*#\s*(\S.*)$", line)
            self.assertIsNotNone(m, f"labels.yml:{n}: name the label's reader in a trailing comment (§1)")


if __name__ == "__main__":
    unittest.main()
