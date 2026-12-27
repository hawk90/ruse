#!/bin/sh
# Waits for the 1-minute load to drop below 8, then runs the replay probe in a scratch worktree.
# Usage: sh run_when_quiet.sh <worktree> <target-dir>
# The worktree must hold recordings.rs.txt copied to apps/tui/src/platform/terminal/decode/tests/recordings.rs,
# declared as `mod recordings;` in that folder's tests/mod.rs. Never commit that copy.
WT=$1; TARGET=$2; REC=$(cd "$(dirname "$0")/../recordings" && pwd)
for i in $(seq 1 120); do
  L=$(uptime | awk -F'load averages?: ' '{print $2}' | awk '{print int($1)}')
  [ "$L" -lt 8 ] && break
  sleep 30
done
[ "$L" -lt 8 ] || { echo "load stayed at $L; not run"; exit 1; }
echo "start load=$(uptime)"
cd "$WT" && CARGO_BUILD_JOBS=6 RUST_TEST_THREADS=6 CARGO_TARGET_DIR="$TARGET" RUSE_REC_DIR="$REC" \
  cargo test -p ruse-tui --lib -- platform::terminal::decode::tests::recordings --nocapture 2>&1 | tail -40
