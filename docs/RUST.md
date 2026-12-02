# PCManFM-Web 2.0 (Rust edition)

The backend of PCManFM-Web rewritten in Rust (Axum on Tokio). The page is `index.html` at the
repository root, and the HTTP API keeps 0.21's contract: same routes, same JSON, same status codes, same headers. It
reads the same `config/folders.json` and the same state folder.

**State: released as 2.0.0.** All 76 routes of 0.21 are Rust, and 2.0 adds `/api/disk-report`. See [API.md](API.md)
for each route and [STATUS.md](STATUS.md) for the phases. The Python edition is the git tag `python-final`.

## Run

```sh
cargo build --release
PCMANFM_CONFIG=config/folders.json ./target/release/pcmanfm-web
```

The same environment variables as 0.21 (all of them are in `documents/CONFIGURATION.md`). Relative defaults
(`config/folders.json`, `state/`, `index.html`) are taken from the clone the binary was built in (`CARGO_MANIFEST_DIR`),
not from the current folder, so a binary copied elsewhere needs them set. New in 2.0:

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_FRONTEND_DIR` | the clone the binary was built from | Where `index.html`, `icons/` and `config/features.yml` are |
| `PCMANFM_WORKERS` | 32 | Threads for filesystem work: requests queue beyond that (the Python edition's gunicorn ran 2 x 16) |
| `PCMANFM_MAX_CONNECTIONS` / `PCMANFM_IDLE_SECONDS` | 512 / 330 | Open connections from other addresses, and how long one may stay idle (R494) |
| `PCMANFM_DECODE_BUDGET_MB` / `PCMANFM_MAX_DECODE_MB` | 512 / 256 | Memory all image decodes share, and the most one may take (R493) |
| `PCMANFM_EXT_ONLY_NETS` | empty | Peers that reach only the editor grant (R486) |
| `PCMANFM_AUTH_FILE` | unset | The optional built-in login (M11) |

## What is different from the Python edition

**On purpose, for safety:** a path is checked, then opened from its allowlist folder down one component at a time
with `O_NOFOLLOW` (`src/security/paths.rs`). A folder or file replaced by a symlink between the check and the open
makes the request fail with `409` instead of reading through the link. The Python edition checked the path, then
opened it by name again, so a link swapped in at that moment was followed.

**One process:** the server is one process with a bounded thread pool, so the locks that kept the Python edition's two
gunicorn workers apart are in-process locks here; the file locks in `state/locks/` stay, so state written by both
editions on one folder is still safe.

**Built in, no longer outside:** encryption (the `.crypt.tar` format, `src/api/cryptfmt.rs`) and the document text
view (`anydoc`). HEIC uses libheif's `heif-dec` / `heif-enc` instead of pillow-heif, and the thumbnail decoder has
no reduced-size JPEG decode (R47; R493 bounds the memory instead).

## Tests

```sh
cargo test --release        # unit and router tests: paths, the symlink-swap race, globs, ranges, headers, limits
python3 tests/compat.py     # both editions side by side (Python on port 9700, Rust on 9701)
python3 tests/compat_writes.py
```

The compatibility suites need the Python edition beside this clone:
`git worktree add ../PCManFM-Web-python python-final`, with a `.venv` there (or `PCMANFM_PY_REPO`).
`tests/compat.py` builds a fixture tree (symlinks in and out, loops, denylisted names, secrets, the trash folder,
Live Photos, odd names), starts both servers on it and sends the same requests to each. It compares status, body and
headers byte for byte, compares the refusal log the fail2ban jail reads, and checks that every Python route has an
answer here. Each suite lists its expected differences and why.

Measured on a small Linux server during the port (5,000-entry folder, 16 concurrent clients, Python under gunicorn
2 x 16 as deployed then):

| | list req/s | list p50 | list p95 | 50 MB download x 8 | memory |
|---|---|---|---|---|---|
| Python | 15.6 | 998 ms | 1483 ms | 1051 MB/s | 175 MB |
| Rust | 188.8 | 81 ms | 114 ms | 1097 MB/s | 106 MB |

## Layout

| File | What |
|---|---|
| `src/main.rs` | Start-up, the `hash-password` command, the loopback warning |
| `src/app.rs` | Shared state and the router (every route is listed there) |
| `src/config.rs` | Settings from the environment; `folders.json` (reloaded when it changes, the last good copy kept if it breaks) |
| `src/conn.rs` | The listener: connection cap and idle timeout |
| `src/error.rs` | `{"error": ...}` answers and the refusal kinds |
| `src/fsops.rs` | Every change to the filesystem, through directory descriptors |
| `src/sweep.rs` | The sweeper: spool and staging leftovers, expired trash, cache pruning |
| `src/mime_table.rs` | Python's `mimetypes` table, so `Content-Type` is the same (with `/etc/mime.types` over it) |
| `src/security/paths.rs` | `realpath` (Python's, step for step), the allowlist checks, `open_checked` |
| `src/security/names.rs` | The secrets denylist (fnmatch globs), Redact-secrets names, media kinds |
| `src/security/redact.rs` | Masking of secret values in previews |
| `src/security/guards.rs` | Host guard, CSRF guard, security headers, the refusal log for fail2ban |
| `src/security/auth.rs` | The optional built-in login |
| `src/api/pages.rs` | The page, icons, `/api/version` (features), folders |
| `src/api/files.rs`, `reads.rs` | List, raw, disk; read, checksum, usage, Disk Report |
| `src/api/ops.rs`, `trash.rs` | The routes that change files; the trash |
| `src/api/search.rs`, `find.rs`, `nav.rs` | Name and content search; Find Files (Advanced); recent, by date, duplicates, folder types |
| `src/api/thumb.rs`, `viewing.rs`, `media.rs` | Thumbnails; HEIC and video for viewing; the shared converter gates and cache |
| `src/api/text.rs`, `docs.rs`, `previews.rs`, `fileview.rs` | Highlight, Markdown, HTML; office; SQLite and cache clears; the standalone viewer page |
| `src/api/archive.rs`, `extract.rs`, `zipping.rs` | Archive listing, extraction, zips |
| `src/api/crypt.rs`, `cryptfmt.rs` | Encrypt and Decrypt; the `.crypt.tar` format |
| `src/api/photos.rs`, `rotate_px.rs`, `imgmeta.rs`, `junk.rs` | Photo tools; pixel rotation; EXIF and video details; junk cleanup |
| `src/api/ext.rs`, `state.rs` | The WebMacDown editor grant; bookmarks, pinned files, saved searches, Redact secrets |
