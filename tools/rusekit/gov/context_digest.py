#!/usr/bin/env python3
"""gov context_digest — the hand-maintained digest must cite every decided D-* and every INV-*, and must not call
a closed issue unshipped.

spec/CONTEXT.md is a hand-written digest until the generator (D-022, #982) replaces it, and it went stale twice
in one milestone (#1332, #1360): decisions and invariants landed in their registries and the digest never named
them. This gate holds only the narrowest fact that would have caught that — the digest stays a summary, not a
copy:

  R1  every `## D-<n>` heading in spec/DECISIONS.md whose status begins with `decided` MUST appear in
      spec/CONTEXT.md as the token `D-<n>`. Open and superseded decisions are not required.
  R2  every invariant the registry defines (`- **INV-...**` in docs/invariants/reference-invariants.md) MUST
      appear in spec/CONTEXT.md as that exact token. A glob such as `INV-PLUGIN-*` does not cite an ID.
  R3  an issue `#<n>` named after "not yet shipped" on a digest line MUST NOT have been closed by a change on
      HEAD: a slice that ships moves to "Shipped" in its own PR (#2107, #2108). The closing change is either a
      commit whose message closes it (`Closes #<n>`, `Fixes #<n>`, `Resolves #<n>` and their tenses), or the
      change GitHub records as the issue's closer (a PR's squash commit, read with `gh`), when that commit is
      an ancestor of HEAD. A squash commit's message is the PR title, so a PR whose body alone says `Closes`
      is seen only by the second (#2582). Both fail only on a change HEAD contains; an issue closed by nothing
      on HEAD (by hand, or by a change this branch lacks) is outside the diff and only warned about. Without
      `gh` (not installed, no token, no network) R3 reads the commit messages alone and warns; a shallow
      clone, or no git at all, skips the message read with a warning instead of passing a history it never
      saw as clean.

FAILS on any missing ID or shipped issue. Retire it when the generator lands (#982). Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys

from rusekit import render, repo  # noqa: E402

DIGEST = "spec/CONTEXT.md"
DECISIONS = "spec/DECISIONS.md"
INVARIANTS = "docs/invariants/reference-invariants.md"

# `## D-065 — title · decided (design)`: the status is the segment after the title's first ` · `.
DHEAD = re.compile(r"^## (D-\d+) — .*? · (.*)$", re.M)
IDEF = re.compile(r"^- \*\*(INV-[A-Z0-9]+(?:-[A-Z0-9]+)*)\*\*", re.M)
# R3: the phrase that opens a line's unshipped list, the issue tokens after it, and a closing keyword in a commit.
UNSHIPPED = re.compile(r"not yet shipped", re.I)
ISSUE = re.compile(r"(?<![\w&])#(\d+)\b")
CLOSES = re.compile(r"\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\s*:?\s+#(\d+)\b", re.I)
TOKEN = re.compile(r"(?<![A-Za-z0-9-])((?:D|INV)-[A-Z0-9]+(?:-[A-Z0-9]+)*)(?![A-Za-z0-9-])")


def decided_decisions(text: str) -> list[str]:
    return [did for did, status in DHEAD.findall(text) if status.strip().startswith("decided")]


def defined_invariants(text: str) -> list[str]:
    return IDEF.findall(text)


def cited(text: str) -> set[str]:
    return set(TOKEN.findall(text))


def missing(digest: str, decisions: str, invariants: str) -> tuple[list[str], list[str]]:
    have = cited(digest)
    return ([d for d in decided_decisions(decisions) if d not in have],
            [i for i in defined_invariants(invariants) if i not in have])


def unshipped_issues(digest: str) -> list[tuple[int, str]]:
    """(line number, issue) for every `#<n>` after "not yet shipped" on a digest line, in order."""
    out = []
    for lineno, line in enumerate(digest.splitlines(), start=1):
        m = UNSHIPPED.search(line)
        if m:
            out.extend((lineno, f"#{n}") for n in ISSUE.findall(line, m.end()))
    return out


def closed_in(log: str) -> set[str]:
    """Issues a commit message in `log` closes, as `#<n>`."""
    return {f"#{n}" for n in CLOSES.findall(log)}


class Unavailable(Exception):
    """GitHub cannot be asked: no `gh`, no token, no network."""


_ITEM = ("i{n}: issueOrPullRequest(number: {n}) {{ __typename "
         "... on Issue {{ state timelineItems(itemTypes: [CLOSED_EVENT], last: 1) {{ nodes {{ ... on ClosedEvent "
         "{{ closer {{ ... on PullRequest {{ mergeCommit {{ oid }} }} ... on Commit {{ oid }} }} }} }} }} }} "
         "... on PullRequest {{ state mergeCommit {{ oid }} }} }}")


def _closer(node: dict) -> tuple[bool, str | None]:
    if node.get("__typename") == "PullRequest":
        merged = node.get("state") == "MERGED"
        return node.get("state") != "OPEN", (node.get("mergeCommit") or {}).get("oid") if merged else None
    if node.get("state") != "CLOSED":
        return False, None
    events = (node.get("timelineItems") or {}).get("nodes") or []
    closer = (events[-1].get("closer") if events else None) or {}
    return True, (closer.get("mergeCommit") or {}).get("oid") or closer.get("oid")


def gh_closers(issues: list[str], run=subprocess.run) -> dict[str, tuple[bool, str | None]]:
    """For each `#<n>`: (closed, the oid of the commit that closed it or None). Raises Unavailable."""
    if not issues:
        return {}
    if shutil.which("gh") is None:
        raise Unavailable("gh is not installed")
    numbers = sorted({int(i.lstrip("#")) for i in issues})
    query = ("query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { "
             + " ".join(_ITEM.format(n=n) for n in numbers) + " } }")
    try:
        proc = run(["gh", "api", "graphql", "-F", "owner={owner}", "-F", "name={repo}", "-f", f"query={query}"],
                   capture_output=True, text=True, timeout=30, cwd=repo.ROOT)
    except (OSError, subprocess.SubprocessError) as e:
        raise Unavailable(f"gh failed: {e}") from e
    try:
        found = (json.loads(proc.stdout or "null") or {}).get("data", {}).get("repository")
    except (ValueError, AttributeError):
        found = None
    if found is None:
        raise Unavailable(f"gh api graphql: {(proc.stderr or '').strip() or proc.returncode}")
    return {f"#{n}": _closer(found[f"i{n}"]) for n in numbers if found.get(f"i{n}")}


def on_head(oid: str) -> bool:
    code, _ = repo._git("merge-base", "--is-ancestor", oid, "HEAD")
    return code == 0


def judge(unshipped: list[tuple[int, str]], log: str | None, closers: dict[str, tuple[bool, str | None]],
          ancestor=on_head) -> tuple[list[tuple[int, str]], list[tuple[int, str]]]:
    """(closed by a change on HEAD, closed by nothing on HEAD) among the unshipped (line, issue) pairs."""
    by_message = closed_in(log) if log is not None else set()
    shipped, elsewhere = [], []
    for lineno, issue in unshipped:
        closed, oid = closers.get(issue, (False, None))
        if issue in by_message or (closed and oid is not None and ancestor(oid)):
            shipped.append((lineno, issue))
        elif closed:
            elsewhere.append((lineno, issue))
    return shipped, elsewhere


def history() -> str | None:
    """Every commit message on HEAD, or None when the history is not all here (no git, shallow clone)."""
    code, shallow = repo._git("rev-parse", "--is-shallow-repository")
    if code != 0 or shallow.strip() != "false":
        return None
    code, log = repo._git("log", "--format=%B", "HEAD")
    return log if code == 0 else None


def _read(rel: str) -> str:
    with open(repo.path(rel), encoding="utf-8") as fh:
        return fh.read()


def main(argv=None, log_source=history, closer_source=gh_closers, ancestor=on_head) -> int:
    argparse.ArgumentParser(prog="gov context_digest").parse_args(argv or [])
    digest, decisions, invariants = _read(DIGEST), _read(DECISIONS), _read(INVARIANTS)
    miss_d, miss_i = missing(digest, decisions, invariants)
    log = log_source()
    unshipped = unshipped_issues(digest)
    try:
        closers, offline = closer_source([issue for _, issue in unshipped]), None
    except Unavailable as e:
        closers, offline = {}, str(e)
    shipped, elsewhere = judge(unshipped, log, closers, ancestor)

    render.heading("gov context_digest (CONTEXT.md cites every decided D-* and INV-*, no closed issue unshipped)")
    render.field("Decided decisions", str(len(decided_decisions(decisions))))
    render.field("Invariants", str(len(defined_invariants(invariants))))
    for did in miss_d:
        render.bullet(f"{DIGEST}: {did} is decided in {DECISIONS} but the digest never cites it", mark="!")
    for iid in miss_i:
        render.bullet(f"{DIGEST}: {iid} is defined in {INVARIANTS} but the digest never cites it", mark="!")

    for lineno, issue in shipped:
        render.bullet(f"{DIGEST}:{lineno}: {issue} is listed as not yet shipped, but a change on HEAD closed it; "
                      "move it to Shipped", mark="!")
    for lineno, issue in elsewhere:
        render.warn(f"{DIGEST}:{lineno}: {issue} is listed as not yet shipped but is closed, by no change on HEAD")
    if log is None:
        render.warn("R3: no complete history here (shallow clone or no git); commit messages not read")
    if offline is not None:
        render.warn(f"R3: GitHub not asked ({offline}); only commit messages checked, not squashed PR bodies")

    if miss_d or miss_i or shipped:
        render.fail(f"{len(miss_d)} decision(s) and {len(miss_i)} invariant(s) missing from {DIGEST}; "
                    f"{len(shipped)} closed issue(s) listed as not yet shipped")
        return 1
    render.ok(f"{DIGEST} cites every decided D-* and every INV-*, and lists no closed issue as unshipped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
