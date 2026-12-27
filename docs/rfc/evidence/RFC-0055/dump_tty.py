#!/usr/bin/env python3
"""The probe side of a tty recorder: put the tty in raw mode, optionally write a request, and record every
read(2) as one line `<ms since start> <hex>` (read-chunk boundaries and timing kept) for a fixed time.
Usage: dump_tty.py <out> <seconds> [request-hex]"""
import os, sys, termios, tty, time, select
out, secs = sys.argv[1], float(sys.argv[2])
req = bytes.fromhex(sys.argv[3]) if len(sys.argv) > 3 else b""
fd = sys.stdin.fileno(); old = termios.tcgetattr(fd); tty.setraw(fd)
t0 = time.time(); lines = []
try:
    if req: os.write(1, req)
    while time.time() < t0 + secs:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            b = os.read(fd, 4096)
            lines.append(f"{int((time.time()-t0)*1000)} {b.hex(' ')}")
finally:
    if req: os.write(1, b"\x1b[>4;0m")
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
open(out, "w").write("\n".join(lines) + "\n")
