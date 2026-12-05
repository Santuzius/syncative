#!/usr/bin/env bash
# Simulates Android's sleep on the test instance started with SYNCATIVE_TEST_SLEEP=1 scripts/test-instance.sh: lets it run for AWAKE seconds, then freezes it (SIGSTOP) for ASLEEP seconds, over and over, as a phone with its screen off wakes now and then for other apps. It never freezes while the instance would hold Android's wake lock (a pass or a transfer runs), and it adds each frozen span to the file the clock shim reads (scripts/monotonic-shift.rs), so the engine's timers count only awake time, as Android's monotonic clock does. Ctrl-C thaws the instance and stops.
#
# Usage: scripts/test-sleep.sh [AWAKE] [ASLEEP]   (seconds, default 10 and 60)
set -euo pipefail

AWAKE="${1:-10}"
ASLEEP="${2:-60}"
T="${SYNCATIVE_TEST_DIR:-/tmp/syncative-test}"
SLEPT="$T/slept"
WAKELOCK="$T/wakelock"

# Only the Syncative process of the test instance, found by its HOME; never the real one.
pid=""
for p in $(pgrep -u "$USER" -x syncative); do
  if { tr '\0' '\n' < "/proc/$p/environ"; } 2>/dev/null | grep -qx "HOME=$T/home"; then pid="$p"; fi
done
[ -n "$pid" ] || { echo "no test instance running"; exit 1; }
tr '\0' '\n' < "/proc/$pid/environ" | grep -q '^SYNCATIVE_TEST_SLEPT=' || { echo "the test instance runs without the clock shim: start it with SYNCATIVE_TEST_SLEEP=1"; exit 1; }

slept=$((10#$(tr -dc 0-9 < "$SLEPT")))
trap 'kill -CONT "$pid" 2>/dev/null; echo; echo "thawed, $((slept / 1000000000)) s asleep in total"; exit 0' INT TERM

echo "pid $pid: awake ${AWAKE} s, asleep ${ASLEEP} s"
while kill -0 "$pid" 2>/dev/null; do
  sleep "$AWAKE"
  waited=0
  while [ -e "$WAKELOCK" ]; do sleep 0.2; waited=1; done
  [ "$waited" = 1 ] && echo "$(date +%T) wake lock released"
  kill -STOP "$pid"
  start=$(date +%s%N)
  echo "$(date +%T) asleep"
  sleep "$ASLEEP"
  slept=$((slept + $(date +%s%N) - start))
  # Rewritten in place: the shim maps this file. Fixed width, so the mapped bytes are never past its end.
  printf '%020d\n' "$slept" > "$SLEPT"
  kill -CONT "$pid"
  echo "$(date +%T) awake"
done
