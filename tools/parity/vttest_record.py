#!/usr/bin/env python3
"""Record the vttest transcript the terminal-grid replay test checks (#1752).

    python3 tools/parity/vttest_record.py [--out apps/tui/tests/fixtures/vttest/menus-1-2.json]

Needs `vttest` (Homebrew: `brew install vttest`; the fixture pins the version below) and `nvim` (the
version in spec/parity/upstreams.yaml). Three steps:

1. Run `vttest 24x80.80` with TERM=vt100 on a 24x80 PTY and type the keys of menus 1 and 2: the menu
   number and RETURN, then RETURN at every "Push <RETURN>" until the main menu is back, then `0` RETURN.
   vttest's output is cut into one piece per key: each piece ends where vttest waits (no output for
   0.6 s). DA (`CSI 0 c`), which vttest sends at start, gets no answer, so vttest takes a plain VT100.
2. For each piece, replay every piece up to it in nvim `:terminal` (libvterm), in a 24x80 window whose
   child sets its TTY raw (`stty raw -echo`, so the bytes reach libvterm as recorded) and `cat`s them,
   and keep the screen text.
3. Write the pieces, the screens (trailing blanks trimmed) and their names as the fixture.

After regenerating, run `RUSE_VTTEST_DUMP=1 cargo test -p ruse-tui --test vterm vttest -- --nocapture`
and review every changed screen, and the KNOWN_DIVERGENT list in that test, before committing.
"""

import argparse
import fcntl
import json
import os
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from oracle import OracleError, assert_pin, nvim_binary, nvim_version, read_pin  # noqa: E402
sys.path.append(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from rusekit import live_paths  # noqa: E402

ROWS, COLS = 24, 80
VTTEST_VERSION = "2.7 (20251205)"
HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_OUT = os.path.join(HERE, "..", "..", "apps", "tui", "tests", "fixtures", "vttest", "menus-1-2.json")

# One name per recorded piece, in order (vttest 2.7, 80 columns at most).
NAMES = [
    "0 main menu",
    "1.1 DECALN and a border of * and +",
    "1.2 the same after DECCOLM set (no 132 columns: 80 max)",
    "1.3 autowrap mixing control and print characters",
    "1.4 autowrap after DECCOLM set",
    "1.5 cursor-control characters inside ESC sequences",
    "1.6 leading zeros in ESC sequences",
    "0 main menu",
    "2.1 wrap around (DECAWM)",
    "2.2 tab setting and resetting",
    "2.3 DECCOLM set, light background (DECSCNM)",
    "2.4 80 columns, light background",
    "2.5 DECCOLM set, dark background",
    "2.6 80 columns, dark background",
    "2.7 soft scroll in region 12..13",
    "2.8 soft scroll in the whole screen",
    "2.9 jump scroll in region 12..13",
    "2.10 jump scroll in the whole screen",
    "2.11 origin mode in region 23..24",
    "2.12 origin mode off",
    "2.13 graphic rendition, dark background",
    "2.14 graphic rendition, light background",
    "2.15 save and restore cursor, DEC line drawing",
    "0 main menu",
    "exit",
]


def read_until_idle(fd, idle=0.6, cap=20.0):
    out, start = b"", time.time()
    while time.time() - start < cap:
        ready, _, _ = select.select([fd], [], [], idle)
        if not ready:
            break
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if not chunk:
            break
        out += chunk
    return out


def record():
    """[(key, output bytes)] for menus 1 and 2."""
    version = subprocess.run(["vttest", "-V"], capture_output=True, text=True).stdout
    if VTTEST_VERSION not in version:
        sys.exit(f"vttest {VTTEST_VERSION} expected, found: {version.strip()}")
    pid, fd = pty.fork()
    if pid == 0:
        os.environ["TERM"] = "vt100"
        os.execvp("vttest", ["vttest", f"{ROWS}x{COLS}.{COLS}"])
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    pieces = [(None, read_until_idle(fd, idle=1.0))]
    for menu in ("1", "2"):
        key = menu + "\r"
        for _ in range(60):
            os.write(fd, key.encode())
            out = read_until_idle(fd)
            pieces.append((key, out))
            if b"Enter choice number" in out:
                break
            key = "\r"
    os.write(fd, b"0\r")
    pieces.append(("0\r", read_until_idle(fd)))
    os.waitpid(pid, 0)
    return pieces


def libvterm_screen(path):
    out = subprocess.run(
        [nvim_binary(), "--clean", "--headless", "-l", os.path.join(HERE, "vttest_screen.lua"), str(ROWS), str(COLS), path],
        capture_output=True, text=True, check=True,
    ).stdout
    lines = out.split("\n")[:-1]
    return [""] * (ROWS - len(lines)) + [line.rstrip() for line in lines]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--out", default=DEFAULT_OUT)
    args = ap.parse_args()
    out = live_paths.output(args.out, DEFAULT_OUT, "vttest_record")
    # The screens are nvim's libvterm answers: refuse a binary off the pin, as the oracle does. The script
    # still runs under `-l`: it parses no Ex range, so `-l`'s `silent_mode` (#2332) does not reach it.
    try:
        assert_pin(nvim_version(), read_pin())
    except OracleError as exc:
        sys.exit(f"vttest_record: {exc}")
    pieces = record()
    if len(pieces) != len(NAMES):
        sys.exit(f"{len(pieces)} pieces recorded, {len(NAMES)} names: update NAMES for this vttest")
    screens, acc = [], b""
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "replay.bin")
        for (key, out), name in zip(pieces, NAMES):
            acc += out
            with open(path, "wb") as f:
                f.write(acc)
            screens.append({"name": name, "key": key, "output": out.decode("latin-1"),
                            "screen": libvterm_screen(path)})
            print(name, file=sys.stderr)
    nvim = subprocess.run([nvim_binary(), "--version"], capture_output=True, text=True).stdout.split("\n")[0]
    fixture = {
        "vttest": VTTEST_VERSION,
        "command": f"TERM=vt100 vttest {ROWS}x{COLS}.{COLS}; keys: 1 RET, RET until the menu, 2 RET, "
                   "RET until the menu, 0 RET",
        "rows": ROWS,
        "cols": COLS,
        "expected": f"{nvim} :terminal (libvterm), screen text with trailing blanks trimmed",
        "regenerate": "python3 tools/parity/vttest_record.py",
        "screens": screens,
    }
    with open(out, "w", encoding="utf-8") as f:
        json.dump(fixture, f, indent=1, ensure_ascii=False)
        f.write("\n")


if __name__ == "__main__":
    main()
