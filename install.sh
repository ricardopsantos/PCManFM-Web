#!/usr/bin/env bash
# summary: Installs PCManFM-Web 2.0 from a clone: builds the Rust backend with cargo, starter config (read-only home folder), a `pcmanfm-web` launcher in ~/.local/bin, and optionally (--service) a systemd user service; reports which optional tools are missing.
set -euo pipefail
cd "$(dirname "$0")"
here="$(pwd)"

command -v cargo >/dev/null 2>&1 || { echo "error: cargo is required (install Rust 1.89 or newer from https://rustup.rs)" >&2; exit 1; }
rustv="$(rustc --version 2>/dev/null | awk '{print $2}')"
IFS=. read -r rmaj rmin _ <<<"${rustv:-0.0.0}"
if (( rmaj < 1 || (rmaj == 1 && rmin < 89) )); then
  echo "error: Rust 1.89 or newer is required (edition 2024 and the locked dependencies), found ${rustv:-none}. The cargo packaged by Debian is too old: install from https://rustup.rs" >&2
  exit 1
fi

echo "→ building the backend (cargo build --release, a few minutes the first time)"
cargo build --release --locked -q

mkdir -p config state logs
if [ ! -e config/folders.json ]; then
    mode="${PCMANFM_HOME_MODE:-}"          # r or w: skips the question (for scripts)
    if [ -z "$mode" ] && { : </dev/tty; } 2>/dev/null; then   # /dev/tty because stdin is the pipe under `curl | bash`
        cat >/dev/tty <<ASK

Your home folder ($HOME) is the first folder PCManFM-Web will show. Choose what the web page may do there:

  R  Read-only (recommended): browse, preview and download. Nothing can be changed, uploaded or deleted from the browser.
  W  Read and write: also upload, create, rename, edit, move and delete (deleted items go to a trash first).

This is only the starting point; you can change it later (see the end of this install).
ASK
        printf 'Home folder mode [R/w]: ' >/dev/tty
        read -r mode </dev/tty || mode=""
    fi
    case "${mode:-r}" in [Ww]*) w=true; label="read and write";; *) w=false; label="read-only";; esac
    printf '[\n  { "path": "%s", "label": "Home", "read": true, "write": %s, "delete": %s }\n]\n' "$HOME" "$w" "$w" > config/folders.json
    echo "→ wrote config/folders.json (home folder, $label)"
fi
[ -e config/features.yml ] || { cp config/features.yml.example config/features.yml; echo "→ wrote config/features.yml"; }

bin="$HOME/.local/bin"; mkdir -p "$bin"
cat > "$bin/pcmanfm-web" <<LAUNCH
#!/usr/bin/env bash
cd "$here"
export PCMANFM_STATE="\${PCMANFM_STATE:-$here/state}"
export PCMANFM_CONFIG="\${PCMANFM_CONFIG:-$here/config/folders.json}" PCMANFM_FRONTEND_DIR="\${PCMANFM_FRONTEND_DIR:-$here}"
exec "$here/target/release/pcmanfm-web"
LAUNCH
chmod +x "$bin/pcmanfm-web"
echo "→ launcher: $bin/pcmanfm-web"

if [ "${1:-}" = "--service" ]; then
    unit="$HOME/.config/systemd/user"; mkdir -p "$unit"
    cat > "$unit/pcmanfm-web.service" <<UNIT
[Unit]
Description=PCManFM-Web

[Service]
ExecStart=$bin/pcmanfm-web
Restart=on-failure

[Install]
WantedBy=default.target
UNIT
    systemctl --user daemon-reload && systemctl --user enable --now pcmanfm-web.service
    echo "→ systemd user service started (survive logout: loginctl enable-linger \$USER)"
fi

echo; echo "Optional tools (the matching features stay hidden without them):"
for t in ffmpeg ffprobe unar lsar exiftool soffice heif-dec heif-enc cwebp pdftotext; do
    if command -v "$t" >/dev/null 2>&1; then echo "  ok       $t"; else echo "  missing  $t"; fi
done
echo "  (Debian/Raspberry Pi OS: sudo apt install ffmpeg unar libimage-exiftool-perl libreoffice-writer-nogui libheif-examples webp poppler-utils)"
echo; echo "Permissions: edit $here/config/folders.json, one entry per folder you want to show. For each folder"
echo "  read = browse/preview/download, write = upload/create/edit/rename, delete = move to trash, move = move items out (defaults to delete)."
echo "  Set true or false, add more folders, then restart (pcmanfm-web or: systemctl --user restart pcmanfm-web). The deepest matching folder wins."
echo; echo "Start:  pcmanfm-web     then open http://127.0.0.1:9530"
echo "It has no login: keep it on loopback, or put an authenticating proxy in front (see README)."
case ":$PATH:" in *":$bin:"*) ;; *) echo "Note: add $bin to your PATH.";; esac
