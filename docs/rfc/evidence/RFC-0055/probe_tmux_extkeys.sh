#!/bin/sh
# Probe: the bytes tmux sends an application for C-h C-i C-S-a M-x BTab C-Enter under each extended-keys-format,
# when the application asks for modifyOtherKeys 2 (CSI > 4 ; 2 m) as nvim does; and (#2627) the bytes of
# `A`, a lone `ESC [`, then `x`, `y`, `z` 200 ms apart, written raw with send-keys -H.
# Usage: probe_tmux_extkeys.sh <dir>   (writes <dir>/tmux-xterm.rec, tmux-csi-u.rec, tmux-partial.rec)
D=$1; L=ruse-rfc-probe; H=$(cd "$(dirname "$0")" && pwd)
run() { # $1 out, $2 request-hex, then the key script
  out=$1; req=$2; shift 2
  tmux -L $L kill-server 2>/dev/null
  tmux -L $L -f /dev/null new-session -d -x 80 -y 24 "python3 -I $H/dump_tty.py $out 3 $req"
  tmux -L $L set -g extended-keys on; tmux -L $L set -g extended-keys-format ${FMT:-xterm}
  sleep 0.7; eval "$@"; sleep 2.2; tmux -L $L kill-server 2>/dev/null
}
KEYS='for k in C-h C-i C-S-a M-x BTab C-Enter; do tmux -L $L send-keys $k; sleep 0.1; done'
FMT=xterm run $D/tmux-xterm.rec 1b5b3e343b326d "$KEYS"
FMT=csi-u run $D/tmux-csi-u.rec 1b5b3e343b326d "$KEYS"
PART='tmux -L $L send-keys -H 41; sleep 0.2; tmux -L $L send-keys -H 1b 5b; for c in 78 79 7a; do sleep 0.2; tmux -L $L send-keys -H $c; done'
run $D/tmux-partial.rec "" "$PART"
for f in tmux-xterm tmux-csi-u tmux-partial; do echo "== $f"; cat $D/$f.rec; done
