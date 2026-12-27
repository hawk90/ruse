#!/usr/bin/env python3
"""Root-cause classification of closed fix( issues in the terminal and OS areas (RFC-0055 evidence).
Usage: python3 classify.py closed_fix_raw.json   (raw from: gh issue list --state closed --search 'fix in:title'
       --limit 1000 --json number,title,body,closedAt)
Classes: a IO/lifecycle plumbing (fd, pipe, syscall, blocking call on the loop, signal disposition, restore path)
         b semantic decode/encode (one byte format read or written as another; decoder state, bounds)
         c platform difference (macOS vs Linux)
         d terminal-family difference (xterm/kitty/tmux/VTE/Apple Terminal/legacy)
         e race/timing
         f other (domain logic, policy/parity choice, cache, perf) filed under a platform-area scope
Areas:   H host terminal (input decode, output encode, caps/probe, restore)
         G the :terminal emulator (term_grid VT parser, key encoding to the child)
         O OS effects (process, signals, pty fd, fs, clipboard, waker, remote transport)
         D domain logic under a platform-area scope
'?' after a class marks an ambiguous call; the second class is the runner-up."""
import json, sys, collections
T = """
545 O f a? ssh option injection + LSP trust + frame bound + file mode: a security bundle
600 H f b? bracketed paste enabled, the loop kept only Key events (routing, not decoding)
603 H b d legacy encoding decodes C-\\ (0x1c) as Ctrl+4; consumer compares to '\\'
681 H b d crossterm reports Q with SHIFT; is_bare wants no modifiers
755 O f - "+p overwrites the OS clipboard (register semantics)
770 O a - PTY drain unbounded on the loop: starvation and RSS growth
771 O a c wait4 in UnixPty::drop blocks forever when the shell ignores SIGHUP (Linux sub-case differs)
772 H b d modifyOtherKeys CSI 27 requested, decoder drops it
775 G b - pending-wrap semantics
776 G b - private/intermediate CSI run as plain
777 H e f probe window 50 ms total; replies after it are lost (SSH RTT)
779 G b - colon SGR subparameters
780 G b - combining marks placement, unbounded
781 G b - CSI 3 J clears visible screen
782 G b - wide-glyph half overwrite
784 G b d encode_key wrong bytes to the child for several chords
786 H a - TermGuard::enter error path skips restore
830 H d b width model vs terminals for ZWSP, VS16, flags
838 H f - kitty image cache never invalidated
844 D f - torn journal tail
845 D f - zero-filled journal tail decodes
846 D f - recovery prompt key semantics
849 D f - mixed-EOL rewrite
854 O a - :{range}! pipe deadlock above 128 KiB (write stdin before reading stdout)
855 O a - :! uncancellable (raw mode, no SIGINT) and inherited stderr fd
856 D f - panic rescues only focused buffer
857 O a - SIGTERM/SIGHUP: no restore, no final journal
858 D f - journal grows while idle
861 O f - failing filter empties range (stderr capture policy vs Vim)
862 D f - stale journals after clean exit
863 D f - recovered buffer not modified
864 O a - atomic rename breaks hard links, replaces special files, ignores 0444
865 O a - no directory fsync for a bare relative path
866 H a - panic text printed before leaving the alt screen
867 O c - non-UTF-8 argv (valid on Linux) panics
868 O e - shared temp name: concurrent saves fail
869 O a - FIFO argument blocks startup
873 D f - journal frame length u32
874 O c a wl-copy chosen without Wayland; get has no timeout
935 O a c save drops xattrs, ACLs, ownership (not implemented)
936 O a - a failed directory fsync is discarded and the save reports written
1004 H d - Sixel reply outranks Kitty (ledger ranking by source not ladder)
1006 H d b kitty diacritics table diverges from upstream
1013 H b - keys typed during the probe dropped (probe decoder separate from key decoder)
1016 O f - LSP shutdown without waiting for the reply
1107 D f - new file without final newline
1150 G b - key encode/decode not a fixpoint (Ctrl+Super+Hyper space)
1192 D f - unnamed journal path relative to cwd follows :cd
1193 D f - two sessions share one journal
1194 D f - non-UTF-8 recovery undo
1196 O a - journal name exceeds NAME_MAX
1197 D f - temp files of a crashed save never removed
1202 D f - journal sync before LSP edit batch
1203 D f - SHA-256 of a 32 MiB file on the loop
1210 D f - crashed second session journal hidden
1221 D f - deleted file E211; :w >> % 
1286 D f - journal lacks endoffile/fileformat/binary
1307 D f - :normal Visual after a failed key
1734 G b - erase/insert/delete split a wide glyph
1735 O a - clipboard set: no timeout, leaked reader thread
1736 O b - non-UTF-8 register text altered at the clipboard seam (&str)
1738 O f - exited child counted running until output drains
1742 G b - SGR 58 semicolon form
1745 H b - paste during the probe replayed as keys (typeahead decoder ignores 200~)
1748 O f - :! cancel SIGKILL at once (policy)
1750 G b - lone C1 byte vanishes
1754 O a - error after forkpty leaves child unreaped
1765 G b e grid differs when output is split mid-sequence (streaming decode)
1775 O a - bounded reap on the loop thread
1779 G b - unterminated OSC grows memory (vte std feature)
1781 D f - Terminal-Normal resets counts every key
1785 G b - resize leaves half a wide glyph
1787 O a - grandchild ignoring SIGTERM survives :! cancel (group signalling)
1788 O f - closing a terminal skips SIGTERM (nvim policy)
1789 H b e paste that outlasts the probe is split or cut
1792 G b - ESC intermediates
1793 O a - external SIGTSTP: no restore
1796 O a - SIGPIPE ignored survives execve in the pty child
1799 G b - IND/NEL
1800 G b - DECAWM
1801 G b - CUU/CUD margins
1803 G b - DECSC/DECRC
1804 G f d child inherits outer TERM (env policy; mechanism is a family mismatch)
1805 O a - blocking write_all to a pty that never reads
1808 H b - crossterm NO_COLOR writes SGR 0 for each colour, cancelling reverse
1816 D f - exited terminal cannot be quit
1817 D f - keys misroute after hit-enter in a terminal buffer
1818 D f - exit notice status
1819 O a - ignored signals inherited by :! and clipboard tools
1821 G b - CNL/CPL
1822 G b - combining mark after last-column overwrite
1830 G b - combining mark after cursor move
1831 D f - CTRL-C in a one-shot
1832 D f - :terminal name, paste after exit
1837 O a - :! child keeps the controlling tty, SIGTTIN on /dev/tty read
1850 G b - DECSTR
1851 G b - scroll region feeds no scrollback
1905 O a e SIGCHLD disposition not reset; signal sent before checking unreaped (pid reuse)
1910 O f - SIGHUP exit wait bound (policy)
1914 O c - macOS waitid WNOWAIT reports a stopped child as exited
1919 O a - remote agent call blocks with no deadline
1923 O a - LSP drop blocks when a server child keeps stdout open (no process group)
1926 O a - pty master not close-on-exec
1928 O a - RUSE_LOG created with umask mode, follows symlinks
1930 O a - synchronous write_all to a server that stopped reading
1931 O a - agent read_file on special/large files
1997 H f - idle redraw writes cursor bytes every 100 ms
2007 O e - cloexec window between forkpty and fcntl (another thread's spawn)
2101 H f - kitty images at an old size never deleted
2220 O e a keys starve under the self-sent SIGWINCH waker
2237 O f - key-to-paint p99 above the trigger (perf)
2288 O e c self-sent SIGWINCH swallows tty readiness (edge-triggered mio; found on macOS)
2361 O a - LSP writer thread ignores its lane cancel
2421 H f a LSP shutdown wait before leaving the alt screen (drop order)
2474 O a - remote agent end: SIGTERM, SIGKILL, bounded reap
2507 O e - 100 ms drain loses output under load
2525 H a b lone partial blocks the loop inside crossterm's blocking read
2527 H a - abort leaves terminal raw (no restore path)
2528 O a - LSP stop blocks the loop
2533 G e - unexplained extra scrollback drop under load
2548 O e - image rewritten within its mtime tick (racy stat)
2609 G b - wide-cell half after alt-screen resize and VS16
2627 H b e key after a lone partial lost in the parser
2633 H a - probe reads stdin, not the tty fd
2703 H b - owned tty decoder memory unbounded under fuzzing
"""
EXCLUDED = {1927: "LSP revision logic, matched 'rename' only", 750: "core undo, matched 'child'",
            2468: "an enforcement slice (RFC-0049 1a), not a defect report",
            2794: "test-harness fix, not a product bug", 2786: "test CPU bound"}
rows = []
for line in T.strip().splitlines():
    n, area, cls, alt, *desc = line.split(" ")
    rows.append(dict(n=int(n), area=area, cls=cls, alt=alt.rstrip('?'), amb=alt.endswith('?'), desc=" ".join(desc)))
raw = {x['number']: x for x in json.load(open(sys.argv[1]))} if len(sys.argv) > 1 else {}
for r in rows:
    if raw: assert r['n'] in raw and raw[r['n']]['title'].startswith('fix('), r['n']
print(f"issues classified: {len(rows)}  (excluded: {sorted(EXCLUDED)})")
c = collections.Counter(r['cls'] for r in rows)
print("by primary class:", dict(sorted(c.items())))
ca = collections.Counter((r['area'], r['cls']) for r in rows)
for a in "HGOD":
    print(a, {k[1]: v for k, v in sorted(ca.items()) if k[0] == a}, "total", sum(v for k, v in ca.items() if k[0] == a))
sec = collections.Counter(r['alt'] for r in rows if r['alt'] != '-')
print("secondary class mentions:", dict(sorted(sec.items())))
print("any-class (primary or secondary):", {k: sum(1 for r in rows if r['cls'] == k or r['alt'] == k) for k in "abcdef"})
print("platform-boundary only (H+G+O, D excluded):", dict(sorted(collections.Counter(r['cls'] for r in rows if r['area'] != 'D').items())))
ho = [r for r in rows if r['area'] in 'HO']
print(f"HEADLINE host terminal + OS (H+O): {len(ho)}", dict(sorted(collections.Counter(r['cls'] for r in ho).items())))
print("H+O primary or runner-up:", {k: sum(1 for r in ho if r['cls'] == k or r['alt'] == k) for k in "abcdef"})
if '--table' in sys.argv:
    for r in rows: print(f"| #{r['n']} | {r['area']} | {r['cls']} | {r['alt']}{'?' if r['amb'] else ''} | {r['desc']} |")
