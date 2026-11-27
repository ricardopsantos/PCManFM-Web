# PCManFM-Web architecture

How the pieces fit together: the shape of the code, the data flow, the boundaries, and the mechanisms worth
understanding before you change them. What each change was and why is in `CHANGELOG_TECHNICAL.md`; the groups of
rules are mapped in `REQUIREMENTS_OVERVIEW.md`. Update this file whenever a change alters one of these shapes.

## 1. One binary, one page, no frontend build

- `src/`: the backend, one Rust binary (Axum on Tokio; `cargo build --release`). Security and filesystem access sit
  below the routes in `src/api/`, so a new route cannot skip the allowlist checks. Module map in `docs/RUST.md`.
  Until 2.0 this was `server.py`, one Flask app; it is kept as the git tag `python-final` in the development
  history (its last public release is 0.21.0).
- `index.html`: the whole frontend, plain JavaScript with no framework and no build step. It talks to the server only
  through the JSON API listed in `COMMANDS.md`.
- No database. State is files under `PCMANFM_STATE` (bookmarks, pinned files, saved searches, thumbnail and
  conversion caches, the trash and editor-token hashes).

The server never trusts the page: every path arrives as an absolute string and is checked again on the server.

## 2. The allowlist is the boundary

```
request path ──► resolve(raw, perm) ──► real path (symlinks resolved) ──► deepest matching allowlist entry
                                                                      └─► entry grants perm? ──► act, else 403
```

- `config/folders.json` is the only list of reachable folders. Entries carry `read`, `write`, `delete` and `move`;
  the deepest matching entry wins, so a folder can be locked inside an open parent. The app never writes the file.
- `resolve()` rejects relative paths, NUL bytes and anything that resolves outside every entry. `link=True` resolves
  only the parent so that delete / rename / move act on a symlink itself instead of its target.
- A **denylist** of names (`.ssh`, `.gnupg`, `.env`, key files and so on) is applied after the allowlist: those items
  are neither listed nor served, even inside an allowed folder.
- Raw files are served with a sandboxing CSP, so an HTML file cannot run script against the app's origin.

## 3. Request guards

Because the app has no login, three guards run before any handler:

| Guard | Stops |
|---|---|
| `host_guard` | a DNS-rebinding page reading files through the visitor's browser: unknown `Host` names get 403 (`PCMANFM_ALLOWED_HOSTS`) |
| `csrf_guard` | a cross-site page triggering a change with the proxy's session cookie |
| `security_headers` | framing, sniffing and script injection (CSP, `X-Content-Type-Options`, no-referrer) |

Every 403 is written as one JSON line to `PCMANFM_DENY_LOG` (capped, one older file kept) so fail2ban can ban a
prober. Forged cross-site requests and unknown hosts are logged but not counted against the visitor.

## 4. Keeping a small machine alive

The target is a Raspberry Pi, so heavy work is bounded rather than fast:

- **Budgets:** scans (search, Recent, Find by Date, duplicates) have an entry count and a time limit per allowlist
  root, with per-key scan locks so two tabs do not run the same scan twice.
- **Heavy-request cap:** checksums, duplicates, archives, copies and encryption run at most `PCMANFM_HEAVY_JOBS` at a
  time per worker; another waits `PCMANFM_HEAVY_WAIT_SECONDS`, then gets `503 busy`.
- **Converters** (LibreOffice, ffmpeg, unar) share `PCMANFM_CONVERT_WORKERS` slots, each with a throwaway profile,
  and results are cached in the state folder so a second view is instant; a sweeper clears old caches and expired
  trash every `PCMANFM_SWEEP_HOURS`.
- **Big folders:** a listing returns at most `PCMANFM_MAX_LIST_ENTRIES`; the page draws a window at a time.
- **Streaming:** zips are streamed, uploads are written once to a temporary file and renamed, and range requests work
  for video and audio.

## 5. Optional features and their health

Features that depend on something outside the app are decided in one place, `features()` / `feature_status()`:

```
config/features.yml (true | false | auto) ─┐
                                           ├─► active = enabled AND healthy ──► /api/version ──► page hides or greys the item
dependency probe (which(), HTTP, folder) ──┘
```

Tools are looked up live (cheap). Optional services are probed over HTTP and cached for `PCMANFM_HEALTH_SECONDS`, refreshed by
a daemon thread so a request never waits on a dead service. See `EXTENSIONS.md`.

## 6. Metadata is never lost

Image and video operations keep EXIF and never destroy the source (see the rotate rules in the README): JPEG and TIFF
rotate by changing only the orientation tag, on a copy whose pixels are verified before it replaces the file;
re-encoding formats send the original to the trash first. `exiftool` edits tags without re-encoding.

## 7. Tests

- `cargo test` holds the backend's unit tests. `tests/compat.py` and `tests/compat_writes.py` run the Rust binary and
  the `python-final` edition side by side on the same fixtures and compare every answer; `tests/race.py` runs 16
  clients at once; `tests/smoke_browser.py` loads the real page against the binary. pytest keeps the repo checks
  (docs, deploy config, requirements). `tests/ui_smoke.py` drives headless Chromium against `index.html` with a mocked backend, at desktop and phone
  width.
- Every new rule gets a test named after its requirement number (`test_r454_…`).
