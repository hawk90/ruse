#!/usr/bin/env python3
"""Print the pinned oracle binary of one editor as shell `KEY=value` lines (#904), or install it (#2208).

The scheduled recapture (.github/workflows/oracle.yml) installs exactly what spec/parity/upstreams.yaml pins:
`oracles.<editor>.install_url` and `install_sha256`, plus the editor's `upstreams.<editor>.version_label`.
The URL must name that version, so a bumped label with a stale URL (or the reverse) fails here, not after a
download.

`neovim --install` puts the pinned nvim release beside whatever `nvim` is on PATH, so an nvim upgrade on a
developer's machine does not block the oracle (#2208): the platform's release tarball
(`install_url[_<platform>]`), checked against its sha256, unpacked into
${XDG_CACHE_HOME:-~/.cache}/ruse-dev/parity/nvim-<version_label>/. `oracle.nvim_binary()` looks there before
PATH; `RUSE_NVIM` overrides both.

Stdlib only, like the oracles (D-034): the file is read by indentation, as oracle.py's `read_pin` does.

Usage:
    python3 tools/parity/install_pin.py neovim > pin.env && . ./pin.env   # ORACLE_URL, _SHA256, _VERSION
    python3 tools/parity/install_pin.py neovim --install                  # the side-by-side pinned nvim
"""

from __future__ import annotations

import hashlib
import os
import platform
import re
import shutil
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

UPSTREAMS = Path(__file__).resolve().parents[2] / "spec" / "parity" / "upstreams.yaml"


def block(lines: list[str], section: str, name: str) -> dict[str, str]:
    """The scalar `key: value` fields of `<section>.<name>` (two-space key, four-space fields)."""
    try:
        start = lines.index(f"{section}:")
        at = lines.index(f"  {name}:", start + 1)
    except ValueError as exc:
        raise SystemExit(f"no {section}.{name} in {UPSTREAMS}") from exc
    out: dict[str, str] = {}
    for ln in lines[at + 1 :]:
        if re.match(r"^ {0,2}\S", ln):
            break
        m = re.match(r"^    ([a-z0-9_]+): *([^#]*?) *(?:#.*)?$", ln)
        if m and m.group(2):
            out[m.group(1)] = m.group(2).strip('"')
    return out


def pin(editor: str, suffix: str = "") -> dict[str, str]:
    """The pinned release: `install_url`/`install_sha256` (CI's linux-x86_64), or the `_<suffix>` pair of
    another platform (`macos_arm64`)."""
    lines = UPSTREAMS.read_text(encoding="utf-8").splitlines()
    oracle = block(lines, "oracles", editor)
    label = block(lines, "upstreams", editor).get("version_label", "")
    tail = f"_{suffix}" if suffix else ""
    url, sha = oracle.get(f"install_url{tail}", ""), oracle.get(f"install_sha256{tail}", "")
    if not (url and re.fullmatch(r"[0-9a-f]{64}", sha) and label):
        raise SystemExit(
            f"oracles.{editor} needs install_url{tail} and a sha256, upstreams.{editor} a version_label"
        )
    version = label.removeprefix("emacs-")
    if f"{version}/" not in url and f"-{version}." not in url:
        raise SystemExit(f"oracles.{editor}.install_url{tail} {url} does not name version_label {label}")
    return {"ORACLE_URL": url, "ORACLE_SHA256": sha, "ORACLE_VERSION": version}


def platform_suffix() -> str:
    """This machine's `install_url_<suffix>`; "" for linux-x86_64, which `install_url` itself names."""
    system, machine = platform.system(), platform.machine().lower()
    if system == "Darwin":
        return "macos_arm64" if machine in ("arm64", "aarch64") else "macos_x86_64"
    if system == "Linux" and machine in ("x86_64", "amd64"):
        return ""
    raise SystemExit(f"no pinned nvim release for {system} {machine}")


def install_dir(version: str) -> Path:
    """Where `--install` puts the pinned nvim: beside the upstream sources `fetch.py` caches."""
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = xdg if xdg and os.path.isabs(xdg) else os.path.join(os.path.expanduser("~"), ".cache")
    return Path(base) / "ruse-dev" / "parity" / f"nvim-{version}"


def installed_nvim(version: str) -> Path | None:
    """The `bin/nvim` of an `--install`ed release of `version`, or None."""
    found = sorted(install_dir(version).glob("nvim-*/bin/nvim"))
    return found[0] if found else None


def install_neovim() -> Path:
    """Download the pinned nvim release for this platform, check its sha256, unpack it; return its binary.
    An existing install of the pinned version is kept."""
    p = pin("neovim", platform_suffix())
    have = installed_nvim(p["ORACLE_VERSION"])
    if have is not None:
        return have
    target = install_dir(p["ORACLE_VERSION"])
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        tarball = Path(tmp) / "nvim.tar.gz"
        with urllib.request.urlopen(p["ORACLE_URL"], timeout=60) as resp, open(tarball, "wb") as out:
            shutil.copyfileobj(resp, out)
        digest = hashlib.sha256(tarball.read_bytes()).hexdigest()
        if digest != p["ORACLE_SHA256"]:
            raise SystemExit(f"sha256 mismatch for {p['ORACLE_URL']}: got {digest}, pinned {p['ORACLE_SHA256']}")
        unpacked = Path(tmp) / "unpacked"
        with tarfile.open(tarball) as tf:
            tf.extractall(unpacked, filter="data")
        shutil.rmtree(target, ignore_errors=True)
        os.replace(unpacked, target)
    have = installed_nvim(p["ORACLE_VERSION"])
    if have is None:
        raise SystemExit(f"{p['ORACLE_URL']} unpacked into {target} without a nvim-*/bin/nvim")
    return have


def main(argv: list[str]) -> int:
    if argv[1:] == ["neovim", "--install"]:
        print(install_neovim())
        return 0
    if len(argv) != 2:
        print(__doc__)
        return 2
    for key, value in pin(argv[1]).items():
        print(f"{key}={value}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
