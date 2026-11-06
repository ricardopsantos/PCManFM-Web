#!/usr/bin/env bash
# summary: One-line PCManFM-Web install: curl -fsSL <raw-url>/bootstrap-install.sh | bash — clones (or updates) the repo, then runs install.sh.
# Set PCMANFM_DIR to change where it is cloned (default ~/PCManFM-Web). Add --service after "bash -s --" to also install a systemd user service.
set -euo pipefail

REPO_URL="https://github.com/ricardopsantos/PCManFM-Web.git"
DIR="${PCMANFM_DIR:-$HOME/PCManFM-Web}"

command -v git >/dev/null 2>&1 || { echo "error: git is required" >&2; exit 1; }

if [ -d "$DIR/.git" ]; then
    echo "→ $DIR already exists, updating instead of cloning"
    git -C "$DIR" pull --ff-only
else
    echo "→ cloning into $DIR"
    git clone "$REPO_URL" "$DIR"
fi

cd "$DIR"
exec ./install.sh "$@"
