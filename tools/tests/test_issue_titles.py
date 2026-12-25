import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest

from . import _support  # noqa: F401
from rusekit import repo  # noqa: E402

_spec = importlib.util.spec_from_file_location(
    "lint_issue_titles", os.path.join(repo.ROOT, "tools", "lint-issue-titles.py"))
lit = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(lit)


def _issue(number, title, login="someone", is_bot=False):
    return {"number": number, "title": title, "author": {"login": login, "is_bot": is_bot}}


def _run(issues) -> int:
    with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as fh:
        json.dump(issues, fh)
        path = fh.name
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            return lit.main([path])
    finally:
        os.remove(path)


class TestIssueTitles(unittest.TestCase):
    def test_conforming_titles_pass_without_the_length_cap(self):
        long = "fix(vim): " + "a counted insert replays the typed keys " * 3
        self.assertGreater(len(long), 72)
        self.assertEqual(_run([_issue(1, "feat(lsp): inlay hints"), _issue(2, long)]), 0)

    def test_type_outside_the_commit_types_fails(self):
        for title in ("parity(terminal): HPA is ignored", "perf(core): one edit costs 36 ms",
                      "design(core): plans declare the change record", "Dependency Dashboard"):
            self.assertEqual(_run([_issue(1, title)]), 1, title)

    def test_template_scope_placeholder_fails(self):
        self.assertEqual(_run([_issue(1, "fix(<scope>): the cursor jumps")]), 1)

    def test_bot_issues_are_skipped(self):
        self.assertEqual(_run([_issue(540, "Dependency Dashboard", "app/renovate", is_bot=True)]), 0)
        self.assertEqual(_run([_issue(540, "Dependency Dashboard", "renovate[bot]")]), 0)

    def test_failures_name_each_issue_in_number_order(self):
        bad = lit.failures([_issue(9, "parity(x): b"), _issue(3, "fix(y): ok"), _issue(2, "design: a")])
        self.assertEqual([n for n, _, _ in bad], [2, 9])
