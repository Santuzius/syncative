#!/usr/bin/env bash
# Launch a fully isolated Syncative instance for testing with throwaway/mock accounts.
#
# Isolation: own HOME and XDG_* dirs under $SYNCATIVE_TEST_DIR (default /tmp/syncative-test), own D-Bus session bus with its own unlocked gnome-keyring (aborts if anything else owns org.freedesktop.secrets), no Wayland socket. It never reads or writes ~/.local/share/syncative, ~/.config/syncative, the real keyring or $XDG_RUNTIME_DIR/syncative of the real instance.
#
# Usage (from the repo root):
#   scripts/test-instance.sh [xvfb|desktop] [--release]
#     xvfb     headless X server on :99 (screenshots via scripts/test-screenshot.sh)
#     desktop  window on the real desktop via XWayland (e.g. to log in throwaway accounts)
#   SYNCATIVE_TEST_RESET=1 wipes the test state first.
#   SYNCATIVE_TEST_BIN=/path/to/syncative runs another build (e.g. an older version for comparisons).
#   SYNCATIVE_TEST_SHOW=0 starts hidden (tray mode) with --hidden instead of passing --show (builds without --hidden start hidden without arguments).
#   SYNCATIVE_COLOR_SCHEME=light|dark forces the window theme (e.g. for README screenshots); passed through to Syncative.
#   SYNCATIVE_TEST_PORTAL=1 adds a fake desktop portal network monitor (scripts/fake-network-portal.py): online, and metered while $SYNCATIVE_TEST_DIR/metered exists.
#   SYNCATIVE_TEST_LOGIND=1 adds a fake logind (scripts/fake-logind.py): the computer goes to sleep when $SYNCATIVE_TEST_DIR/asleep appears and wakes when it is gone.
#   SYNCATIVE_TEST_NETNS=1 runs the instance in a network namespace of its own (pasta), so scripts/test-monitor.py counts only its traffic.
#   SYNCATIVE_TEST_SLEEP=1 prepares Android's sleep for scripts/test-sleep.sh: Android's screen-off power rules, the clock shim (scripts/monotonic-shift.rs) and the wake lock file $SYNCATIVE_TEST_DIR/wakelock.
set -euo pipefail

MODE="${1:-xvfb}"
PROFILE=debug
[ "${2:-}" = "--release" ] && PROFILE=release
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="${SYNCATIVE_TEST_DIR:-/tmp/syncative-test}"
BIN="${SYNCATIVE_TEST_BIN:-$REPO/target/$PROFILE/syncative}"
SHOW_ARG=--show
[ "${SYNCATIVE_TEST_SHOW:-1}" = 0 ] && SHOW_ARG=--hidden

if [ -z "${IN_NIX_SHELL:-}" ]; then
  exec nix-shell "$REPO/shell.nix" --run "$(printf '%q ' "$0" "$@")"
fi

[ -x "$BIN" ] || { echo "missing $BIN — build first"; exit 1; }
pkg() { nix-build '<nixpkgs>' -A "$1" --no-out-link 2>/dev/null; }
GKR="$(pkg gnome-keyring)/bin/gnome-keyring-daemon"

# A previous run's processes (Syncative itself, services D-Bus-activated on its private bus) can outlive it; stop the ones whose HOME is our test home — never anything of the real session — and wait until they are gone.
test_pids() {
  for pid in $(pgrep -u "$USER"); do
    if { tr '\0' '\n' < "/proc/$pid/environ"; } 2>/dev/null | grep -qx "HOME=$T/home"; then echo "$pid"; fi
  done
}
pids="$(test_pids)"
if [ -n "$pids" ]; then
  kill $pids 2>/dev/null || true
  for _ in $(seq 1 50); do [ -z "$(test_pids)" ] && break; sleep 0.1; done
fi
# The X server is started with the caller's environment so the cleanup above never takes it down; it is reused across runs.
if [ "$MODE" = xvfb ]; then
  DISPLAY_TO_USE=:99
  xvfb_running() { for p in $(pgrep -x Xvfb); do grep -qa ":99" "/proc/$p/cmdline" && return 0; done; return 1; }
  if ! xvfb_running; then
    rm -f /tmp/.X11-unix/X99 /tmp/.X99-lock
    "$(pkg xorg.xvfb)/bin/Xvfb" :99 -screen 0 1280x860x24 -nolisten tcp >/tmp/syncative-test-xvfb.log 2>&1 &
    sleep 1
  fi
else
  DISPLAY_TO_USE="${REAL_DISPLAY:-:0}"
fi

[ "${SYNCATIVE_TEST_RESET:-0}" = 1 ] && rm -rf "$T"
mkdir -p "$T/home/.local/share" "$T/home/.config" "$T/home/.cache" "$T/run"
chmod 700 "$T/run"

# The private D-Bus session starts the fake portal and the fake logind on Syncative's first call to them.
SERVICES="$T/home/.local/share/dbus-1/services"
rm -f "$SERVICES/org.freedesktop.portal.Desktop.service" "$SERVICES/org.freedesktop.login1.service"
if [ "${SYNCATIVE_TEST_PORTAL:-0}" = 1 ] || [ "${SYNCATIVE_TEST_LOGIND:-0}" = 1 ]; then
  PYTHON="$(nix-build -E 'with import <nixpkgs> {}; python3.withPackages (p: [ p.dbus-python p.pygobject3 ])' --no-out-link 2>/dev/null)/bin/python3"
  mkdir -p "$SERVICES"
fi
if [ "${SYNCATIVE_TEST_LOGIND:-0}" = 1 ]; then
  rm -f "$T/asleep"
  printf '[D-BUS Service]\nName=org.freedesktop.login1\nExec=%s %s/scripts/fake-logind.py %s/asleep\n' "$PYTHON" "$REPO" "$T" > "$SERVICES/org.freedesktop.login1.service"
fi
if [ "${SYNCATIVE_TEST_PORTAL:-0}" = 1 ]; then
  printf '[D-BUS Service]\nName=org.freedesktop.portal.Desktop\nExec=%s %s/scripts/fake-network-portal.py %s/metered\n' "$PYTHON" "$REPO" "$T" > "$SERVICES/org.freedesktop.portal.Desktop.service"
fi

if [ "$MODE" = xvfb ]; then
  # Never start a real browser on the invisible display: links (OAuth, human verification) are only logged.
  mkdir -p "$T/bin"
  printf '#!/bin/sh\necho "$@" >> "%s/xdg-open.log"\n' "$T" > "$T/bin/xdg-open"
  chmod +x "$T/bin/xdg-open"
  export PATH="$T/bin:$PATH"
elif [ -f "$HOME/.config/mimeapps.list" ]; then
  # Keep the default browser (OAuth, human verification). It then runs with a fresh profile under the test home, not the real one.
  install -m 644 "$HOME/.config/mimeapps.list" "$T/home/.config/mimeapps.list"
fi

export HOME="$T/home"
export XDG_DATA_HOME="$T/home/.local/share"
export XDG_CONFIG_HOME="$T/home/.config"
export XDG_CACHE_HOME="$T/home/.cache"
export XDG_RUNTIME_DIR="$T/run"
unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
export DISPLAY="$DISPLAY_TO_USE"

PRELOAD=""
if [ "${SYNCATIVE_TEST_SLEEP:-0}" = 1 ]; then
  rustc --edition 2024 --crate-type cdylib -O -o "$T/monotonic-shift.so" "$REPO/scripts/monotonic-shift.rs"
  printf '%020d\n' 0 > "$T/slept"
  rm -f "$T/wakelock"
  PRELOAD="$T/monotonic-shift.so"
  export SYNCATIVE_TEST_SLEPT="$T/slept" SYNCATIVE_TEST_WAKELOCK="$T/wakelock" SYNCATIVE_TEST_SCREEN_OFF=1
fi
# Only Syncative goes into the namespace (gnome-keyring refuses to run in its user namespace); the D-Bus session listens on a path socket, which other network namespaces reach. pasta copies the host's addresses and routes into it and forwards ports opened in it (an OAuth callback) from the host. Its user namespace makes Syncative root, which the D-Bus login then claims and the bus refuses; a nested one maps the user back.
PASTA=""
[ "${SYNCATIVE_TEST_NETNS:-0}" = 1 ] && PASTA="$(pkg passt)/bin/pasta"

export GKR BIN T SHOW_ARG PRELOAD PASTA
exec dbus-run-session -- bash -c '
  set -e
  printf test | "$GKR" --unlock --components=secrets >/dev/null
  sleep 0.5
  pid=$(dbus-send --session --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.GetConnectionUnixProcessID string:org.freedesktop.secrets | awk "/uint32/{print \$2}")
  exe=$(readlink /proc/$pid/exe)
  case "$exe" in /nix/store/*gnome-keyring*) echo "isolated secret service: $exe";; *) echo "ABORT: org.freedesktop.secrets is owned by $exe"; exit 1;; esac
  echo "data dir: $XDG_DATA_HOME/syncative"
  # Syncative looks for logind on the system bus; the fake one sits on the private session bus, which stands in for it.
  [ "${SYNCATIVE_TEST_LOGIND:-0}" = 1 ] && export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
  if [ -n "$PASTA" ]; then
    exec "$PASTA" --config-net -q -T auto -U auto -- unshare --user --map-user="$(id -u)" --map-group="$(id -g)" env LD_PRELOAD="$PRELOAD" "$BIN" $SHOW_ARG
  fi
  LD_PRELOAD="$PRELOAD" exec "$BIN" $SHOW_ARG
'
