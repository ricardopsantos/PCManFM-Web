# PCManFM-Web

A web version of [PCManFM](https://pcmanfm.com), the file manager of the Raspberry Pi OS desktop. It
aims to be a light, simple file manager you reach from any browser, built to run on a Raspberry Pi and other small
Linux machines.

Same window layout as the desktop one: menu bar, toolbar, tabs, side pane, four folder views (icons, thumbnails,
compact, list) and a status bar. It works on a phone too. It is one Rust binary plus one HTML page: no frontend build step and
no database.

![PCManFM-Web showing a folder of photos](documents/images/02-photos-thumbnails.png)

## Contents

- [What it does](#what-it-does)
- [Screenshots](#screenshots)
- [Optional features](#optional-features)
- [Install](#install)
- [Run from a clone](#run-from-a-clone)
- [Allowlist](#allowlist)
- [Security](#security)
- [Configuration](#configuration)
- [Layout](#layout)
- [Tests](#tests)
- [Other documents](#other-documents)

## What it does

- Browse, upload, download, rename, copy, move, trash and restore, with undo.
- Previews: images (HEIC too), video, PDF, Markdown, syntax-coloured code, CSV, logs, office documents, archives
  (listed without unpacking; ZIP, tar, RAR, 7z), SQLite.
- Photo tools that never lose metadata: rotate, sort and rename by capture date, Live Photos as one tile.
- Search, Find Files (Advanced), duplicates, folder sizes, Disk Report, Quick Open (Ctrl+K), tabs and bookmarks.
- A text editor with Find and Replace, Go to line and a check against overwriting a file changed on disk.
- Shareable links, and an allowlist that decides what each folder may do (read, write, delete, move).

[documents/FEATURES.md](documents/FEATURES.md) has every feature in detail, with screenshots.

## Screenshots

Photos open in a viewer with Previous / Next, Full Size and the capture date. Videos play in place with the browser's
own controls, no plugin.

| | |
|---|---|
| ![Image viewer: a photo from a folder of six](documents/images/10-image-viewer.png) | ![Video player: a short clip with play controls](documents/images/12-video-player.png) |
| ![Thumbnails of a trip folder](documents/images/02-photos-thumbnails.png) | ![The same folder in list view, with sizes and dates](documents/images/13-photos-list.png) |
| ![Markdown preview](documents/images/04-markdown-preview.png) | ![Code preview with syntax colours](documents/images/05-code-preview.png) |
| ![Dark theme, image viewer](documents/images/14-dark-image-viewer.png) | ![A photo with its capture date](documents/images/11-image-viewer-wildlife.png) |
| ![PDF viewer](documents/images/22-pdf-viewer.png) | ![Directory tree in the side pane](documents/images/20-directory-tree.png) |
| ![Places: the allowed roots](documents/images/17-places-roots.png) | ![Right-click menu](documents/images/23-context-menu.png) |
| ![Several tabs](documents/images/21-tabs.png) | ![List view of the home folder](documents/images/18-home-list.png) |

On a phone: the home folder, a photo, and a video.

<img src="documents/images/08-phone-home.png" width="200" alt="PCManFM-Web on a phone, home folder"> <img src="documents/images/15-phone-image-viewer.png" width="200" alt="Image viewer on a phone"> <img src="documents/images/16-phone-video-player.png" width="200" alt="Video player on a phone">

The demo photos and video are public domain (NASA, the US National Park Service and the US Fish and Wildlife Service).

## Optional features

Some features need another program or service. Each one is shown only when it is switched on in
`config/features.yml` **and** its dependency answers; otherwise its menu items are hidden, and **Help > About** says
why.

| Feature | Needs |
|---|---|
| Office previews | LibreOffice (`soffice`) |
| Video posters and conversion | `ffmpeg`, `ffprobe` |
| RAR / 7z | `unar`, `lsar` |
| Photo metadata tools | `exiftool` |
| HEIC photos | `heif-dec`, `heif-enc` (libheif-examples) |
| Rotating a lossy WebP | `cwebp` (webp) |
| Text inside PDFs for Find Files (Advanced) | `pdftotext` (poppler-utils) |
| Encrypt / Decrypt | built in: the `.crypt.tar` format v6 (AES-256 + PBKDF2 + HMAC), passphrase typed each time; old `.tar.age` files still decrypt |

```yaml
# config/features.yml: true, false or auto (the default)
encrypt: auto
```

The Docker image installs all of these tools. Build without LibreOffice (about 1 GB smaller) with
`--build-arg WITH_OFFICE=0`.

## Install

One line (needs `git` and Rust 1.89 or newer with its `cargo`, from https://rustup.rs (the `cargo` packaged by Debian 13 is too old); installs into `~/PCManFM-Web`, change it with `PCMANFM_DIR`):

```bash
curl -fsSL https://raw.githubusercontent.com/ricardopsantos/PCManFM-Web/main/bootstrap-install.sh | bash
```

It builds the backend (a few minutes the first time), writes a starter config and adds a `pcmanfm-web` command. It asks one question first:

```
Home folder mode [R/w]:
```

Press Enter (or `R`) for **read-only**, the safe default: you can browse, preview and download, but nothing can be
changed, uploaded or deleted from the browser. Type `w` to make your home folder read and write. You can change it
later by editing `config/folders.json` (see [Allowlist](#allowlist)) and restarting. The installer also lists which
optional tools are missing. Then run `pcmanfm-web` and open http://127.0.0.1:9530. To start it at login, add
`-s -- --service` after `bash`.

## Run from a clone

```bash
cargo build --release                                  # needs Rust (https://rustup.rs)
cp config/folders.json.example config/folders.json     # then edit it
cp config/features.yml.example config/features.yml     # optional
./target/release/pcmanfm-web                            # http://127.0.0.1:9530
```

With Docker, add one bind mount per allowlisted folder to `docker-compose.yml` (same path inside and out), then
`docker compose up -d --build`.

## Allowlist

`config/folders.json` lists the only reachable folders:

```json
{ "path": "/home/you/Documents", "label": "Documents", "read": true, "write": true, "delete": true }
```

`read` browses, previews and downloads; `write` uploads, creates, edits and renames; `delete` trashes; `move`
(optional, defaults to `delete`) moves items out. The deepest matching entry wins and the first entry is the home
folder. The app never writes this file.

## Security

The app binds to `127.0.0.1` and is meant to sit behind a reverse proxy that authenticates (Caddy basic auth, an
SSO gateway, Tailscale and so on). Without one, switch on the optional built-in login (`PCMANFM_AUTH_FILE`, see
[documents/CONFIGURATION.md](documents/CONFIGURATION.md)). Do not expose it to the internet without either. On top of
the allowlist it has a secrets denylist, a cross-site request guard, a `Host` header guard and sandboxed raw file
serving; set `PCMANFM_ALLOWED_HOSTS` to the name your proxy serves it under. Every refused request is logged for
fail2ban (`PCMANFM_DENY_LOG`). Report problems as described in [SECURITY.md](SECURITY.md); secrets and tokens are in
[documents/KEYS.md](documents/KEYS.md).

## Configuration

Environment variables, all optional. The common ones:

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_CONFIG` | `config/folders.json` | Allowlist file |
| `PCMANFM_FEATURES` | `config/features.yml` | Feature switches |
| `PCMANFM_STATE` | `state/` | Bookmarks, caches and the trash |
| `PCMANFM_HOST` / `PCMANFM_PORT` | `127.0.0.1` / `9530` | Address and port the server listens on |
| `PCMANFM_ALLOWED_HOSTS` | empty | Extra hostnames accepted in the `Host` header |
| `PCMANFM_TRASH_DAYS` | `30` | Trash retention |
| `PCMANFM_MAX_UPLOAD_MB` / `PCMANFM_MAX_ZIP_MB` | `102400` / `12288` | Largest upload request / zip |
| `PCMANFM_SCAN_EXCLUDE` | empty | Folders that Search and Recent skip |
| `PCMANFM_AUTH_FILE` | unset | Users file for the optional built-in login |

The full table (scan budgets, load limits, size caps) and the allowlist rules are in
[documents/CONFIGURATION.md](documents/CONFIGURATION.md).

## Layout

- `src/`: the backend, one Rust binary (Axum on Tokio); `Cargo.toml` holds the version. See [docs/RUST.md](docs/RUST.md).
- `index.html`: the whole frontend, plain JavaScript, no build step.
- `config/`: the allowlist and feature switches (your copies are not in git). `state/`: bookmarks and caches.
- `icons/`: home-screen icons, drawn by `icons/make.py`. `tests/`: compatibility, race and browser tests, and repo checks.

How the pieces fit is in [documents/ARCHITECTURE.md](documents/ARCHITECTURE.md).

## Tests

```bash
cargo test --release                   # backend
python3 -m pytest -q                   # repo checks (docs, deploy config, requirements)
python3 tests/ui_smoke.py              # frontend, headless Chromium, desktop and phone width
python3 tests/race.py                  # 16 concurrent clients on the same names
python3 tests/disk_report.py           # R481 Disk Report on a scratch tree
```

The maintainer's clone runs these from git hooks before each commit and push (R119); the hooks are not in the
public repo.

## Other documents

Everything except this README is in [documents/](documents/), apart from the files at the repo root:

- [FEATURES.md](documents/FEATURES.md): every feature in detail, with screenshots.
- [COMMANDS.md](documents/COMMANDS.md): keyboard shortcuts, menus and the HTTP API.
- [CONFIGURATION.md](documents/CONFIGURATION.md): the allowlist and every `PCMANFM_*` variable.
- [EXTENSIONS.md](documents/EXTENSIONS.md): optional features, how each is switched on and what it needs.
- [KEYS.md](documents/KEYS.md): the secrets and tokens the app touches.
- [ARCHITECTURE.md](documents/ARCHITECTURE.md): how it is built, the boundaries and the mechanisms to know before changing it.
- [CHANGELOG.md](documents/CHANGELOG.md): release notes for people.
- [CHANGELOG_TECHNICAL.md](documents/CHANGELOG_TECHNICAL.md): the same changes with their requirement numbers.
- [REQUIREMENTS_OVERVIEW.md](documents/REQUIREMENTS_OVERVIEW.md): a short map of the requirement groups.
- [REQUIREMENTS.md](REQUIREMENTS.md): every numbered requirement, split by area under `requirements/`.
- [SECURITY.md](SECURITY.md), [CONTRIBUTING.md](CONTRIBUTING.md): reporting a problem and sending a change.

The README, the architecture page and the requirements must match the code. A change in behaviour ships with its doc
update in the same commit.

## AI disclosure

Parts of this project were written with the assistance of AI coding agents
(Claude Code). All changes are reviewed by the maintainer, who is responsible
for the code. This is the single place that fact is disclosed; it is
deliberately kept out of the commit history.

## Credits and licence

See [CREDITS.md](CREDITS.md) for the projects this builds on.

MIT, see [LICENSE](LICENSE). The same list is in **Help > About**. Modelled on PCManFM (GPL-2.0; no code taken).
Built on Axum, Tokio and Hyper (MIT), Serde, image, syntect and two-face, age, argon2, zip, tar and flate2 (MIT / Apache-2.0),
pulldown-cmark (MIT), rusqlite with SQLite (MIT / public domain) and anydoc (MIT). The container also uses FFmpeg (LGPL/GPL),
LibreOffice (MPL-2.0), unar (LGPL-2.1+), libheif (LGPL-3.0), libwebp (BSD-3-Clause), Poppler (GPL-2.0+) and ExifTool (Artistic/GPL) as separate programs.
