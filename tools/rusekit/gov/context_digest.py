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
  R3  an issue `#<n>` named after "not yet shipped" on a digest line MUST NOT have a commit on HEAD whose message
      closes it (`Closes #<n>`, `Fixes #<n>`, `Resolves #<n>` and their tenses): a slice that ships moves to
      "Shipped" in its own PR (#2107, #2108). Offline: it reads `git log` only. A shallow clone, or no git at
      all, skips R3 with a warning instead of passing a history it never saw as clean.

FAILS on any missing ID or shipped issue. Retire it when the generator lands (#982). Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import re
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


def shipped_but_unshipped(digest: str, log: str) -> list[tuple[int, str]]:
    closed = closed_in(log)
    return [(lineno, issue) for lineno, issue in unshipped_issues(digest) if issue in closed]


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


def main(argv=None, log_source=history) -> int:
    argparse.ArgumentParser(prog="gov context_digest").parse_args(argv or [])
    digest, decisions, invariants = _read(DIGEST), _read(DECISIONS), _read(INVARIANTS)
    miss_d, miss_i = missing(digest, decisions, invariants)
    log = log_source()
    shipped = shipped_but_unshipped(digest, log) if log is not None else []

    render.heading("gov context_digest (CONTEXT.md cites every decided D-* and INV-*, no closed issue unshipped)")
    render.field("Decided decisions", str(len(decided_decisions(decisions))))
    render.field("Invariants", str(len(defined_invariants(invariants))))
    for did in miss_d:
        render.bullet(f"{DIGEST}: {did} is decided in {DECISIONS} but the digest never cites it", mark="!")
    for iid in miss_i:
        render.bullet(f"{DIGEST}: {iid} is defined in {INVARIANTS} but the digest never cites it", mark="!")

    for lineno, issue in shipped:
        render.bullet(f"{DIGEST}:{lineno}: {issue} is listed as not yet shipped, but a commit on HEAD closes it; "
                      "move it to Shipped", mark="!")
    if log is None:
        render.warn("R3 skipped: no complete history here (shallow clone or no git); unshipped issues not checked")

    if miss_d or miss_i or shipped:
        render.fail(f"{len(miss_d)} decision(s) and {len(miss_i)} invariant(s) missing from {DIGEST}; "
                    f"{len(shipped)} closed issue(s) listed as not yet shipped")
        return 1
    render.ok(f"{DIGEST} cites every decided D-* and every INV-*, and lists no closed issue as unshipped")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
