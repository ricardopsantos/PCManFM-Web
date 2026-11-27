# PCManFM-Web 2.0 (Rust edition)

The backend of PCManFM-Web rewritten in Rust (Axum on Tokio). The page is `index.html` at the
repository root, and the HTTP API keeps 0.21's contract: same routes, same JSON, same status codes, same headers. It
reads the same `config/folders.json` and the same state folder.

**State: released as 2.0.0.** All 76 routes are Rust. See [API.md](API.md) for each route and [STATUS.md](STATUS.md) for
the phases. The Python edition is the git tag `python-final`.

## Run

```sh
cargo build --release
PCMANFM_CONFIG=config/folders.json PCMANFM_FRONTEND_DIR=. ./target/release/pcmanfm-web
```

The same environment variables as 0.21: `PCMANFM_HOST` and `PCMANFM_PORT` (default 127.0.0.1:9530),
`PCMANFM_CONFIG`, `PCMANFM_STATE`, `PCMANFM_ALLOWED_HOSTS`, `PCMANFM_DENY_GLOBS`, `PCMANFM_DENY_LOG`,
`PCMANFM_MAX_LIST_ENTRIES`, `PCMANFM_TRASH_DIR`, `PCMANFM_TRASH_DAYS`, `PCMANFM_LIVE_VIDEO_MAX_MB`. New ones:

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_FRONTEND_DIR` | `.` (the repository root) | Where `index.html` and `icons/` are |
| `PCMANFM_WORKERS` | 32 | Threads for filesystem work: requests queue beyond that (the Python edition's gunicorn runs 2 x 16) |

## What is different from the Python edition

**On purpose, for safety:** a path is checked, then opened from its allowlist folder down one component at a time
with `O_NOFOLLOW` (`src/security/paths.rs`). A folder or file replaced by a symlink between the check and the open
makes the request fail with `409` instead of reading through the link. The Python edition checks the path, then
opens it by name again, so a link swapped in at that moment is followed.

**Not ported yet:** HEIC viewing (`415`; downloading a HEIC works), video transcoding (videos are served as they
are), thumbnails, previews, search, every write. `/api/version` reports each optional feature off, so the page hides
those menu items. `/api/trash` and `/api/list` only read: they do not prune the trash or sweep leftover temp files.

## Tests

```sh
cargo test                  # unit tests: path resolution, the symlink-swap race, globs, ranges, headers
python3 tests/compat.py     # both editions side by side (Python on port 9700, Rust on 9701)
```

`tests/compat.py` builds a fixture tree (symlinks in and out, loops, denylisted names, secrets, the trash folder,
Live Photos, odd names), starts both servers on it and sends 83 requests to each. It compares status, body and headers
byte for byte, compares the refusal log the fail2ban jail reads, and checks that every Python route has an answer here.

Measured on a small Linux server (5,000-entry folder, 16 concurrent clients, Python under gunicorn 2 x 16 as deployed):

| | list req/s | list p50 | list p95 | 50 MB download x 8 | memory |
|---|---|---|---|---|---|
| Python | 15.6 | 998 ms | 1483 ms | 1051 MB/s | 175 MB |
| Rust | 188.8 | 81 ms | 114 ms | 1097 MB/s | 106 MB |

## Layout

| File | What |
|---|---|
| `src/config.rs` | Settings from the environment; `folders.json` (reloaded when it changes, the last good copy kept if it breaks) |
| `src/security/paths.rs` | `realpath` (Python's, step for step), the allowlist checks, `open_checked` |
| `src/security/names.rs` | The secrets denylist (fnmatch globs), Redact-secrets names, media kinds |
| `src/security/guards.rs` | Host guard, CSRF guard, security headers, the refusal log for fail2ban |
| `src/api/` | The routes: `pages.rs` (page, icons, version, folders), `files.rs` (list, raw, disk), `state.rs` |
| `src/mime_table.rs` | Python's `mimetypes` table, so `Content-Type` is the same (with `/etc/mime.types` over it) |
