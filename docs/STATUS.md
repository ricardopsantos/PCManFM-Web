# Migration status

The plan is the Tasks card "Create PCManFM 2.0 - Convert PCManFM to Rust" (board claude-code, 2026-11-24). Its
priorities, in order: the Rust filesystem and permission layer; race-resistant path resolution; an async server with
bounded workers; modular media and preview services; built-in authentication as an optional deployment feature.

## Phase 0: API inventory (done)

[API.md](API.md): the 76 method and route pairs of the Python edition's Flask url_map (77 since 2.0 added Disk
Report). `tests/compat.py` fails if the Python edition has a route that gets no answer here.

## Milestone 1 (done, 2026-11-25)

| Item | State | Where |
|---|---|---|
| Cargo project and modules | done | `src/` |
| Load the existing config and environment | done | `src/config.rs`: same file, same variables, same defaults |
| Serve the existing index.html | done | `src/api/pages.rs`: per-request script nonce and the same CSP |
| Health endpoint | done | `GET /health` |
| Secure folder resolution | done | `src/security/paths.rs`: allowlist, denylist, trash, then `open_checked` |
| Folder listing API | done | `GET /api/list`: Live Photos, type filter, truncation by sort order |
| File download API | done | `GET /api/raw`: ETag, 304/412, one byte range, sandbox CSP for active types |
| Connect the existing frontend | done | The page browses, bookmarks, shows free space; checked in headless Firefox |
| First compatibility tests | done | `tests/compat.py` (83 requests and the refusal log) and `cargo test` |

Also in: the host guard, the CSRF guard, the security headers, the fail2ban refusal log (byte-identical lines),
bounded filesystem workers, and the read-only state routes the page asks for at start.

## Milestone 2 (done, 2026-11-25): writes

mkdir, write, rename, move, copy, duplicate, upload, delete, exists, the trash (list, restore, purge) and the state
writers (favorites, pinned files, saved searches, Redact secrets), all through descriptors (`src/fsops.rs`,
`src/api/ops.rs`, `src/api/trash.rs`). `tests/compat_writes.py` runs 118 steps against both editions on two identical
trees and compares every answer and the files left on disk after each step: 0 differences.

## Milestones 3 to 9 (done, 2026-11-25)

| Milestone | Routes | Notes |
|---|---|---|
| M3 reads | read (Redact secrets), meta, archive, checksum, usage | meta of photos and videos still goes to Python (capture info) |
| M4 search | search-names, search, find (streamed), duplicates, recent, by-date, folder-types | Rust never reads through a link (Python's find does) |
| M5 previews without a renderer | sqlite-preview, the five cache clears | |
| M8 archives and crypto | zip, zip-save, extract (zip, tar, RAR/7z via unar), encrypt, decrypt (the .crypt.tar format v6, in-process; old age files decrypt), cleanup-junk | archives are written by descriptor |
| M6 photo tools | capture-dates, set-capture-date, rename-by-date, rename-batches, rename-undo, rotate-image (JPEG/TIFF) | exiftool works on checked folder descriptors |
| M9 WebMacDown bridge | ext/tokens, ext/ping, ext/read, ext/write | same token file and lock |
| M11 built-in login | /login, /logout, hash-password | optional, off by default; see documents/CONFIGURATION.md |
| M10 version | standalone /api/version reports what this edition does itself | behind Python, Python's list is the true one |

Tests: `tests/compat.py` (281 requests, same tree), `tests/compat_writes.py` (243 steps, two trees),
`tests/photos.sh` (the write suite inside the app's image, with exiftool and ffmpeg: 281 steps),
`tests/crypt_api.py` (encrypt and decrypt, Rust edition only), `cargo test`.
Each suite lists its expected differences and why.

## Answered by the Python edition until 2.0.0

While the two editions ran side by side (`PCMANFM_FALLBACK_PORT`, removed in 2.0.0) the renderer group stayed with Python: thumb, md-preview, html-preview, highlight, file-view (with its delete and rotate forms),
odf-preview, anydoc-preview; plus, inside ported routes, PNG/WebP/HEIC rotation, images the pixel check cannot decode,
and meta/by-date capture info for photos and videos. They need Pillow, LibreOffice, ffmpeg and pillow-heif, and none
of them can be byte-identical from Rust. 2.0.0 ported them all (libheif's tools replace pillow-heif); each suite lists
where their output differs and why.

## Done

Released as 2.0.0 (2026-11-26). Every route is Rust. Phase 8 covered browser smoke tests, the Pi, races and large
folders. Phase 9 retired Python: gunicorn and `server.py` are gone from `main`, and the tag `python-final` keeps them.
