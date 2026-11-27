#!/bin/sh
# The write suite inside the app's own image, where exiftool and ffmpeg are installed, so the M6 photo steps run:
#   tests/photos.sh [image]      (default pcmanfm-web:python-final, the last Python image, which has both editions' tools; build first: cargo build --release)
set -e
HERE=$(cd "$(dirname "$0")/.." && pwd)
PY=$(cd "$HERE/../PCManFM-Web-python" && pwd)   # the python-final worktree
exec docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e PCMANFM_PY_REPO=/py -e PCMANFM_PY_PYTHON=python3 \
    -v "$HERE:/rs:ro" -v "$PY:/py:ro" --entrypoint python3 "${1:-pcmanfm-web:python-final}" /rs/tests/compat_writes.py
