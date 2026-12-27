#!/bin/sh
# Waits for the 1-minute load to drop below 8, then builds and runs the dyn-vs-static probe twice, fd 0 = /dev/null.
S=$(dirname "$0"); cd "$S" || exit 1
for i in $(seq 1 120); do
  l=$(sysctl -n vm.loadavg | awk '{print $2}')
  if awk "BEGIN{exit !($l < 8)}"; then break; fi
  sleep 15
done
awk "BEGIN{exit !($l < 8)}" || { echo "load stayed at $l; not measured"; exit 1; }
echo "load at start: $l  $(date +%H:%M)"
cp dyn_vs_static.rs.txt dvs.rs && rustc -O --edition 2021 dvs.rs -o dvs && ./dvs </dev/null && ./dvs </dev/null
echo "load at end: $(sysctl -n vm.loadavg)"
rm -f dvs.rs dvs
