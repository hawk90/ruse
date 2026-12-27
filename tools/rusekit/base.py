"""The base a change is compared with (#884): the merge base of HEAD with `origin/$GITHUB_BASE_REF`, else
`origin/main`. Shared by `gov ratchet` and the layout ratchet of `docs check`, so both read one base."""
from __future__ import annotations

import os
import subprocess

from rusekit import repo


def base_ref(explicit: str | None = None) -> str:
    if explicit:
        return explicit
    env = (os.environ.get("GITHUB_BASE_REF") or "").strip()
    return f"origin/{env}" if env else "origin/main"


def missing_base_is_error(explicit: str | None = None) -> bool:
    """On a CI pull request (`GITHUB_BASE_REF` set), or with a base asked for, a base that does not resolve
    fails; locally it is a warning."""
    return bool((os.environ.get("GITHUB_BASE_REF") or "").strip() or explicit)


def _git(root: str, *args: str) -> tuple[int, str]:
    try:
        p = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return 127, ""
    return p.returncode, p.stdout or ""


def file_at_merge_base(path: str, ref: str, root: str = repo.ROOT) -> tuple[str | None, str]:
    """(the text of `path` at the merge base of HEAD with `ref`, how). The text is "" when the file does not
    exist there, and None when there is no merge base or the file cannot be read."""
    code, mb = _git(root, "merge-base", "HEAD", ref)
    if code != 0 or not mb.strip():
        return None, f"no merge base with {ref}"
    rev = mb.strip()
    code, _ = _git(root, "cat-file", "-e", f"{rev}:{path}")
    if code != 0:
        return "", f"{path} absent at {rev[:10]}"
    code, text = _git(root, "show", f"{rev}:{path}")
    if code != 0:
        return None, f"cannot read {path} at {rev[:10]}"
    return text, f"merge base {rev[:10]} with {ref}"
