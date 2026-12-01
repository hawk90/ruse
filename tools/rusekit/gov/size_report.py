#!/usr/bin/env python3
"""gov size_report — list long functions and large files as refactor candidates (RA-STRUCT-005). ADVISORY.

Lists every non-test function over 150 lines and every file over 1,000 non-test lines, measured by
rusekit/arch/size_scan.py, as warnings (`path:line name size`). It never fails the build: size is guidance
and a refactor trigger, not a merge gate (D-076, which retired the `gov ratchet` size buckets of #1512). A
listed function or file is split through its own refactor issue, along a responsibility, not to fit a number.
Guidance: docs/contributing/size-guidance.md.

Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import sys

from rusekit import render, repo  # noqa: E402
from rusekit.arch import size_scan  # noqa: E402

LABELS = {
    "long_fns": f"functions over {size_scan.FN_LIMIT} lines",
    "big_files": f"files over {size_scan.FILE_LIMIT} non-test lines",
}


def main(argv=None) -> int:
    argparse.ArgumentParser(prog="gov size_report").parse_args(argv or [])
    size = size_scan.scan(repo.ROOT)

    render.heading("gov size_report (refactor candidates; advisory)")
    for key, label in LABELS.items():
        render.field(label, str(len(size.get(key, []))))
    for key in LABELS:
        for row in size.get(key, []):
            render.warn(size_scan.describe(row))
    render.bullet("ADVISORY (not enforced): size never blocks the build — split a listed function or file "
                  "through a refactor issue (docs/contributing/size-guidance.md)", mark="·")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
