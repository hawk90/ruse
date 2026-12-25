#!/usr/bin/env python3
"""lint-issue-titles — open issue titles follow the commit-subject rule (github-workflow.md §1, §8).

The title's `type(scope):` is the issue's type and area; no label repeats it (§1). This checks every open issue
against tools/lint-commit-msg.py's subject rule, without its 72-character cap, so the title stays a reliable
home for that fact. Bot-owned issues (Renovate's Dependency Dashboard) are skipped.

  tools/lint-issue-titles.py              read open issues with `gh issue list`
  tools/lint-issue-titles.py FILE.json    read `gh issue list --json number,title,author` output from FILE

Exit 1 when a title does not conform. It reads GitHub state, not the diff, so it is not a verify step.
"""
from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("lint_commit_msg", os.path.join(HERE, "lint-commit-msg.py"))
lcm = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(lcm)


def is_bot(issue: dict) -> bool:
    author = issue.get("author") or {}
    return bool(author.get("is_bot")) or str(author.get("login", "")).endswith("[bot]")


def failures(issues: list[dict]) -> list[tuple[int, str, list[str]]]:
    out = []
    for issue in sorted(issues, key=lambda i: i["number"]):
        if is_bot(issue):
            continue
        errors = lcm.subject_errors(issue["title"], max_len=None)
        if errors:
            out.append((issue["number"], issue["title"], errors))
    return out


def load(argv: list[str]) -> list[dict]:
    if argv:
        with open(argv[0], encoding="utf-8") as fh:
            return json.load(fh)
    out = subprocess.run(["gh", "issue", "list", "--state", "open", "--limit", "5000",
                          "--json", "number,title,author"],
                         check=True, capture_output=True, text=True, timeout=120).stdout
    return json.loads(out)


def main(argv: list[str]) -> int:
    bad = failures(load(argv))
    for number, title, errors in bad:
        print(f"#{number}: {title}")
        for e in errors:
            print(f"  - {e}")
    if bad:
        print(f"\n✗ {len(bad)} open issue title(s) break the rule (docs/operations/github-workflow.md §1, §8)")
        return 1
    print("✓ every open issue title is `type(scope): description`")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
