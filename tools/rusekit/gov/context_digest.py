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
  R3  an issue `#<n>` named after "not yet shipped" on a digest line: a slice that ships moves to "Shipped" in
      its own PR (#2107, #2108). R3 FAILS when
        - a commit message on HEAD closes it (`Closes #<n>`, `Fixes #<n>`, `Resolves #<n>` and their tenses), or
        - the current branch's open PR closes it (`closingIssuesReferences`, read with `gh pr view`; no PR for
          the branch is skipped quietly). This catches the PR's own pushes after the first.
      R3 WARNS, naming the line and the issue, when GitHub records the issue as closed: by a change on HEAD
      (another PR shipped it and left the line; whoever sees it fixes the line), by a change this clone does
      not have (cannot tell whether HEAD holds it), or by no change on HEAD (by hand, or on another branch).
      A closer is not a failure: it exists only after its PR merged, so failing on it would turn every later
      push red for a line its own PR should have fixed (#2582). The deterministic fix is for `pr check` to
      read the PR body's `Closes #<n>` before the first push (a merge-gate path, for the maintainer, #2777).
      The GitHub lookups run locally only (CI has no token, #2776), and their verdicts depend on GitHub's
      state at run time. Without `gh` (not installed, no token, no network), or when its answer has errors or
      lacks a named issue, R3 warns and reads the commit messages alone; a shallow clone, or no git at all,
      skips the message read with a warning instead of passing a history it never saw as clean.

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


GH_TIMEOUT = 10

_ITEM = ("i{n}: issueOrPullRequest(number: {n}) {{ __typename "
         "... on Issue {{ state timelineItems(itemTypes: [CLOSED_EVENT], last: 1) {{ nodes {{ ... on ClosedEvent "
         "{{ closer {{ ... on PullRequest {{ mergeCommit {{ oid }} }} ... on Commit {{ oid }} }} }} }} }} }} "
         "... on PullRequest {{ state mergeCommit {{ oid }} }} }}")


def _gh(args: list[str], run) -> subprocess.CompletedProcess:
    if shutil.which("gh") is None:
        raise Unavailable("gh is not installed")
    try:
        return run(["gh", *args], capture_output=True, text=True, timeout=GH_TIMEOUT, cwd=repo.ROOT)
    except subprocess.TimeoutExpired as e:
        raise Unavailable(f"gh: {type(e).__name__} after {GH_TIMEOUT:g}s") from e
    except (OSError, subprocess.SubprocessError) as e:
        raise Unavailable(f"gh: {type(e).__name__}") from e


def _closer(node: dict) -> tuple[bool, str | None]:
    if node.get("__typename") == "PullRequest":
        merged = node.get("state") == "MERGED"
        return node.get("state") != "OPEN", (node.get("mergeCommit") or {}).get("oid") if merged else None
    if node.get("state") != "CLOSED":
        return False, None
    events = (node.get("timelineItems") or {}).get("nodes") or []
    closer = (events[-1].get("closer") if events else None) or {}
    return True, (closer.get("mergeCommit") or {}).get("oid") or closer.get("oid")


def gh_closers(issues: list[str], run=subprocess.run) -> tuple[dict[str, tuple[bool, str | None]], list[str]]:
    """({`#<n>`: (closed, the oid of the commit that closed it or None)}, what GitHub could not answer).

    Raises Unavailable when there is no answer at all."""
    if not issues:
        return {}, []
    numbers = sorted({int(i.lstrip("#")) for i in issues})
    query = ("query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { "
             + " ".join(_ITEM.format(n=n) for n in numbers) + " } }")
    proc = _gh(["api", "graphql", "-F", "owner={owner}", "-F", "name={repo}", "-f", f"query={query}"], run)
    try:
        reply = json.loads(proc.stdout or "null") or {}
        found = reply.get("data", {}).get("repository")
    except (ValueError, AttributeError):
        reply, found = {}, None
    if found is None:
        raise Unavailable(f"gh api graphql exited {proc.returncode}: {(proc.stderr or '').strip()[:200]}")
    gaps = [f"GitHub reported an error: {(e or {}).get('message', e)}" for e in reply.get("errors") or []]
    gaps += [f"#{n} is not an issue or PR of this repository on GitHub" for n in numbers if not found.get(f"i{n}")]
    return {f"#{n}": _closer(found[f"i{n}"]) for n in numbers if found.get(f"i{n}")}, gaps


def gh_own_pr(run=subprocess.run) -> set[str]:
    """Issues the current branch's open PR closes, as `#<n>`; empty when the branch has no open PR."""
    proc = _gh(["pr", "view", "--json", "state,url,closingIssuesReferences"], run)
    if proc.returncode != 0:
        if "no pull requests found" in (proc.stderr or "").lower():
            return set()
        raise Unavailable(f"gh pr view exited {proc.returncode}: {(proc.stderr or '').strip()[:200]}")
    try:
        pr = json.loads(proc.stdout)
    except ValueError as e:
        raise Unavailable("gh pr view: not JSON") from e
    if pr.get("state") != "OPEN":
        return set()
    base = pr.get("url", "").rsplit("/pull/", 1)[0] + "/issues/"
    return {f"#{ref['number']}" for ref in pr.get("closingIssuesReferences") or []
            if ref.get("url", "").startswith(base)}


def on_head(oid: str) -> bool | None:
    """Whether the commit is an ancestor of HEAD; None when this clone does not have it."""
    code, _ = repo._git("merge-base", "--is-ancestor", oid, "HEAD")
    return True if code == 0 else False if code == 1 else None


def judge(unshipped: list[tuple[int, str]], log: str | None, own_pr: set[str],
          closers: dict[str, tuple[bool, str | None]], ancestor=on_head
          ) -> tuple[list[tuple[int, str, str]], list[tuple[int, str, str]]]:
    """(failures, warnings) among the unshipped (line, issue) pairs, each as (line, issue, why)."""
    by_message = closed_in(log) if log is not None else set()
    fails, warns = [], []
    for lineno, issue in unshipped:
        if issue in by_message:
            fails.append((lineno, issue, "a commit message on HEAD closes it"))
            continue
        if issue in own_pr:
            fails.append((lineno, issue, "this branch's open PR closes it"))
            continue
        closed, oid = closers.get(issue, (False, None))
        if not closed:
            continue
        held = ancestor(oid) if oid is not None else False
        if held:
            why = f"GitHub records it closed by {oid[:12]}, a change on HEAD that left this line; fix the line"
        elif held is None:
            why = f"GitHub records it closed by {oid[:12]}, which this clone does not have (shallow?)"
        else:
            why = "GitHub records it closed, by no change on HEAD"
        warns.append((lineno, issue, why))
    return fails, warns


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


def main(argv=None, log_source=history, closer_source=gh_closers, own_pr_source=gh_own_pr,
         ancestor=on_head) -> int:
    argparse.ArgumentParser(prog="gov context_digest").parse_args(argv or [])
    digest, decisions, invariants = _read(DIGEST), _read(DECISIONS), _read(INVARIANTS)
    miss_d, miss_i = missing(digest, decisions, invariants)
    log = log_source()
    unshipped = unshipped_issues(digest)
    closers, own_pr, gaps = {}, set(), []
    if unshipped:
        timed_out = False
        try:
            closers, gaps = closer_source([issue for _, issue in unshipped])
        except Unavailable as e:
            gaps.append(f"GitHub not asked for issue closers ({e})")
            timed_out = "TimeoutExpired" in str(e)
        if timed_out:
            gaps.append("GitHub not asked for this branch's PR (the closer lookup timed out)")
        else:
            try:
                own_pr = own_pr_source()
            except Unavailable as e:
                gaps.append(f"GitHub not asked for this branch's PR ({e})")
    fails, warns = judge(unshipped, log, own_pr, closers, ancestor)

    render.heading("gov context_digest (CONTEXT.md cites every decided D-* and INV-*, no closed issue unshipped)")
    render.field("Decided decisions", str(len(decided_decisions(decisions))))
    render.field("Invariants", str(len(defined_invariants(invariants))))
    for did in miss_d:
        render.bullet(f"{DIGEST}: {did} is decided in {DECISIONS} but the digest never cites it", mark="!")
    for iid in miss_i:
        render.bullet(f"{DIGEST}: {iid} is defined in {INVARIANTS} but the digest never cites it", mark="!")

    for lineno, issue, why in fails:
        render.bullet(f"{DIGEST}:{lineno}: {issue} is listed as not yet shipped, but {why}; move it to Shipped",
                      mark="!")
    for lineno, issue, why in warns:
        render.warn(f"{DIGEST}:{lineno}: {issue} is listed as not yet shipped, but {why}")
    if log is None:
        render.warn("R3: no complete history here (shallow clone or no git); commit messages not read")
    for gap in gaps:
        render.warn(f"R3: {gap}; only commit messages checked for what it would have answered")

    if miss_d or miss_i or fails:
        render.fail(f"{len(miss_d)} decision(s) and {len(miss_i)} invariant(s) missing from {DIGEST}; "
                    f"{len(fails)} closed issue(s) listed as not yet shipped")
        return 1
    render.ok(f"{DIGEST} cites every decided D-* and every INV-*, and lists no closed issue as unshipped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
