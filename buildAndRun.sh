#!/usr/bin/env bash
# summary: Builds and runs PCManFM-Web from this repo on the shared dev/test port 9700, in the foreground (Ctrl-C stops it); own dev data, never live data.
#
# ============================================================================
# buildAndRun.sh - PCManFM-Web
# ============================================================================
# WHAT IT DOES
#   Builds the Rust backend (cargo build --release) and runs it with one allowed folder, a throw-away folder under the dev data.
#
# USAGE
#   ./buildAndRun.sh            build (install what is missing) and run, in the foreground; Ctrl-C stops it
#   ./buildAndRun.sh run        same as above
#   ./buildAndRun.sh stop       stop a copy left running elsewhere, but only if it was started from this folder
#   ./buildAndRun.sh reset      delete this app's dev data + venv (~/.cache/buildAndRun/PCManFM-Web); nothing else
#   ./buildAndRun.sh --help     print this header
#
# THE PORT
#   Port 9700 is reserved for tests and development on every machine. No deployed app
#   uses it, so this never collides with a live service. It listens on 127.0.0.1 only (not the LAN,
#   not the tailnet). BR_PORT=NNNN overrides it for a one-off; do not make that permanent.
#   Only one buildAndRun.sh can run at a time per machine (they share the port); the script refuses
#   to start and names the holder if 9700 is taken.
#
# WHERE THINGS LIVE
#   Code     : this repo, used as-is (nothing is copied or modified inside it).
#   Dev data : ~/.cache/buildAndRun/PCManFM-Web/data   (throw-away; a folder list (folders.json), the files it manages, state and trash)
#   Venv     : ~/.cache/buildAndRun/PCManFM-Web/venv   (only where Python packages are needed)
#   Live data and deployed copies are never read or written by this script.
#
# NEEDS
#   cargo (rustup.rs); the build goes to ./target as usual
#
# NOTES
#   It can only see the dev folder (data/files); your real folders and the live folders.json are not used. Copy files in there to try things.
#
# Part of the "build and run file on a fixed port for all the apps" card (2026-11-09).
# Same file, same behaviour, on every machine. Edit it in the repo and push; never by hand on a machine.
set -euo pipefail

# --- settings ---------------------------------------------------------------
APP="PCManFM-Web"
PORT="${BR_PORT:-9700}"                                    # the shared dev/test port
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"       # the repo root, wherever it is cloned
WORK="${XDG_CACHE_HOME:-$HOME/.cache}/buildAndRun/$APP"    # everything this script creates goes here
DATA="$WORK/data"
VENV="$WORK/venv"
cd "$HERE"

# pid listening on $PORT (empty when free)
holder() { ss -H -ltnp "sport = :$PORT" 2>/dev/null | sed -n 's/.*pid=\([0-9]*\).*/\1/p' | head -1; }

# --- sub-commands -----------------------------------------------------------
case "${1:-run}" in
  -h|--help) sed -n '4,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; exit 0 ;;
  run) ;;
  stop)
    pid="$(holder)"
    [ -n "$pid" ] || { echo "nothing is listening on :$PORT"; exit 0; }
    cwd="$(readlink -f "/proc/$pid/cwd" 2>/dev/null || true)"
    # only stop what this folder started; never somebody else's process
    case "$cwd/" in
      "$HERE"/*|"$WORK"/*) kill "$pid"; echo "stopped pid $pid"; exit 0 ;;
      *) echo "pid $pid on :$PORT was not started from $HERE (cwd: $cwd); not touching it" >&2; exit 1 ;;
    esac ;;
  reset)
    # removes only the cache folder this script created
    [ -n "$APP" ] && [ -d "$WORK" ] && rm -rf -- "$WORK" && echo "removed $WORK" || echo "nothing to remove"
    exit 0 ;;
  *) echo "unknown option: $1 (try --help)" >&2; exit 2 ;;
esac

# --- preflight --------------------------------------------------------------
if [ -n "$(holder)" ]; then
  echo "port $PORT is already in use (pid $(holder)); run './buildAndRun.sh stop' or free it" >&2
  exit 1
fi
mkdir -p "$DATA"

# --- helpers ----------------------------------------------------------------
# py_venv FILE... | pkg:NAME...  : create the venv and install requirement files or loose packages.
# Reinstalls only when the requirement files change (a checksum is kept in the venv).
py_venv() {
  command -v python3 >/dev/null || { echo "python3 is missing" >&2; exit 1; }
  [ -x "$VENV/bin/python" ] || python3 -m venv "$VENV"
  local stamp="$VENV/.reqs-stamp" sum args=()
  sum="$(for a in "$@"; do case "$a" in pkg:*) echo "$a" ;; *) cat "$HERE/$a" ;; esac; done | sha256sum | cut -d' ' -f1)"
  if [ "$(cat "$stamp" 2>/dev/null || true)" != "$sum" ]; then
    for a in "$@"; do case "$a" in pkg:*) args+=("${a#pkg:}") ;; *) args+=(-r "$HERE/$a") ;; esac; done
    echo "installing dependencies into $VENV ..."
    "$VENV/bin/pip" install --quiet --disable-pip-version-check "${args[@]}"
    echo "$sum" > "$stamp"
  fi
}
# rand : a fresh 16-character dev password/token (never a real secret)
rand() { head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 16; }

# --- build and run ----------------------------------------------------------
echo "[$APP] http://127.0.0.1:$PORT  (dev data: $DATA)"
# (everything above is the same in every repo; the lines below are specific to PCManFM-Web)
# build: cargo rebuilds only what changed
cargo build --release --locked -q
mkdir -p "$DATA/files" "$DATA/state" "$DATA/trash"
[ -e "$DATA/files/README.txt" ] || echo "PCManFM-Web dev folder" > "$DATA/files/README.txt"
printf '[{"path": "%s", "label": "Dev files", "read": true, "write": true, "delete": true}]\n' "$DATA/files" > "$DATA/folders.json"
# configuration: every path points at the dev data above, every port at $PORT, every bind at 127.0.0.1
export PCMANFM_FRONTEND_DIR="$HERE" PCMANFM_CONFIG="$DATA/folders.json" PCMANFM_STATE="$DATA/state" PCMANFM_TRASH_DIR="$DATA/trash" PCMANFM_HOST=127.0.0.1 PCMANFM_PORT="$PORT"
# start in the foreground; exec so Ctrl-C and 'stop' reach the app itself
exec "$HERE/target/release/pcmanfm-web"
