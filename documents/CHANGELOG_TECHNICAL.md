# PCManFM-Web technical changelog

Newest first. Requirement numbers (R…) are the project's testable rules; each has a test named after it. The public
repository ships the code, the tests and the requirements ([REQUIREMENTS.md](../REQUIREMENTS.md)); a short map
is in [REQUIREMENTS_OVERVIEW.md](REQUIREMENTS_OVERVIEW.md).

## Unreleased

- **R148** Restored. The 2.0 port had dropped cache pruning: every preview cache grew without bound and
  `PCMANFM_SWEEP_HOURS` was read by nothing. `src/sweep.rs` prunes each cache by last use, then by size
  (`CACHE_LIMITS`), at start-up and every `PCMANFM_SWEEP_HOURS`; a listing of a writable folder removes `.pcmanfm-*`
  temporary files older than a day again. Tests: `src/review_tests.rs` `r148_…`.
- **R200** The passphrase strength meter used the removed `--danger` token and fixed colours; it uses `--bad`,
  `--warn` and `--ok`, and every inline margin in the page uses `--sp-half`.
- **R479** The About box said WebMacDown did not answer on port 9561 whatever port was set; it names the configured
  port.
- **R455** Credits list argon2, libwebp (`cwebp`) and Poppler (`pdftotext`); Help > Keyboard Shortcuts lists
  Ctrl+Alt+N and Menu / Shift+F10. The Docker image installs `poppler-utils`, so Find in PDF contents works there;
  `install.sh` checks for `lsar`, `heif-enc` and `pdftotext` too.
- **R454** Tests in Rust (`r454_…`): the switches, the built-in features, the example file. **R465**'s doc check is
  back in `tests/test_docs_structure.py`, which also checks the relative links of every document.
- 41 page checks of the Python edition are back under their old file names (`test_busy.py`,
  `test_design_language.py`, …); citations of the retired server tests read `python-final:tests/…`.
- Docs: `docs/API.md` lists the 77 routes of 2.0; `COMMANDS.md`, `CONFIGURATION.md` (every variable the server
  reads), `EXTENSIONS.md`, `ARCHITECTURE.md`, `KEYS.md`, `FEATURES.md`, the README, `docs/RUST.md` and `docs/STATUS.md`
  describe 2.0 instead of the Python edition. Rules that described two gunicorn workers or the encryption service
  (R65, R66, R141, R142, R149, R154, R169, R173, R174, R183, R187, R190, R212, R224, R478, R482) are reworded or
  marked superseded.

## 2.0.0

The backend is Rust (Axum on Tokio, one binary); the Python edition is the tag `python-final`. Every route of 0.21
answers the same, held by `tests/compat.py` and `tests/compat_writes.py` (both editions on one fixture tree) and
`cargo test`. Rules added on the way:

- **R469** The page's CSP has no `script-src 'unsafe-inline'`: its inline script carries a per-request nonce.
- **R470**, **R471**, **R473**, **R475**, **R476** Redact secrets (Preferences, `state/redact.json`, on by default):
  secret files show keys but not values in every preview and any byte window, the SQLite preview refuses them, and
  Zip, Duplicate and Encrypt refuse them as Copy does.
- **R472** The text editor: line numbers, Find and Replace, Go to line, Wrap, text size, tab width, line edits.
- **R474** A folder-limited editor token is checked against the path with symlinks followed.
- **R477** Restoring or purging one trash item reads only that item's slot.
- **R478** A thumbnail is shrunk before it is turned upright (an 8000×6000 PNG peaked at 415 MB, now 232 MB).
- **R479** The editor link uses `PCMANFM_WEBMACDOWN_PORT`, written into the page by the server.
- **R481**, **R496** Tools > Disk Report….
- **R482**, **R484** Encrypt and Decrypt in-process: the `.crypt.tar` format v6, streamed through spool files.
- **R485** JSON and form bodies are capped before they are read.
- **R486** `PCMANFM_EXT_ONLY_NETS`: peers that reach only the editor grant.
- **R488** The refusal log's `user` is the user the request was checked as.
- **R489** The app's own state and log folders are refused to every path, by device and inode.
- **R490** The sweeper: spool and staging leftovers at start-up and hourly, expired trash.
- **R491** Every outside tool has a time limit and an output cap.
- **R492** The cached file indexes hold no more than one walk's entries.
- **R493** Image decodes share one memory budget.
- **R494** A cap on open connections and an idle timeout.
- **R495** Login failures are counted per client address, not per connection.
- `PCMANFM_FALLBACK_PORT` (RUST-R7, the route fallback to the Python edition during the port) is gone.

## 0.21.0

- **R454** `config/features.yml` (`PCMANFM_FEATURES`) with `true | false | auto` per feature: `encrypt`,
  `office`, `anydoc`, `unar`, `video`, `heic`, `exif`. `feature_status()` returns
  `{enabled, healthy, active, reason}`; `features()` returns the booleans the page uses; both are in `/api/version`.
  Optional services are probed over HTTP and cached `PCMANFM_HEALTH_SECONDS`, refreshed by a daemon thread; tools are probed
  live. PyYAML added. Tests: `tests/test_feature_switches.py`.
- **R455** Help > About lists the version, the goal, the licence, the feature table and the credits; optional
  services may use the browser's own probe. MIT `LICENSE`.
- **R456** The public release is a file sync to a separate clone (`scripts/github-deploy.sh`): private folders left
  out, tests that name private hosts left out, a scan that fails on personal strings or credential-like values, never
  commits or pushes. `CONTRIBUTING.md`, `SECURITY.md`.
- **R457** `bootstrap-install.sh` and `install.sh`: clone or update, venv, starter config, a home-folder question
  (read-only or read-write, asked on `/dev/tty`; `PCMANFM_HOME_MODE=r|w` skips it), launcher, optional systemd user
  service, a report of missing tools.
- `release/screenshots.py` takes the documentation screenshots from a running demo instance.
- **R468** `REQUIREMENTS.md` and `requirements/` ship with the public copy; host-specific rules keep a one-line
  stub and their text stays private. Tests: `tests/test_requirements_private.py` (work repository only).

## 0.20.0

- **R244-R247** Find Files (Advanced): content search with any / all / phrase / regex / whole word / case, extension,
  folder, hidden, size, date and type filters, optional PDF and office text, `.gitignore`, grouped results, saved
  searches (`/api/find`, `/api/saved-searches`).

## 0.19.0 (R209-R243)

- Fixes: photo-page fallback, actions on items from several folders, failures shared between workers, UTF-16 windows.
- Performance: a cap on heavy requests (`PCMANFM_HEAVY_JOBS`), per-key scan locks, a light capture-date call.
- New: keyboard-accessible menus, actions on search results, Restore to…, an Undo toast, folder sizes in the list,
  a choice of which duplicate stays.

## 0.13 to 0.18

- 0.18: per-folder `move` permission, defaulting to `delete` (R452); Show Hidden toolbar button (R451); sliding side
  pane (R453).
- 0.13: Find by Date by the date taken; 100 GB upload and 12 GB zip ceilings; the file-type filter keeps folders that
  hold the kind (`/api/folder-types`); delete only a Live Photo's video; swipe; PDFs in the viewer; 16 px phone fields.

## 0.1 to 0.12

Phases 1 to 12: the file manager and its allowlist model; Markdown, HTML and highlighted previews; office, HEIC and
video previews; RAR and 7z; encrypt and decrypt through an external service; shareable links; the photo tools; CSV,
contact cards and the log viewer; scan excludes and budgets, windowed drawing, request timeouts; archive contents,
folder sizes, EXIF and video details; Move to / Copy to, conflict choices and resilient uploads; Quick Open, path
buttons and permission emblems; deployment, fail2ban filter and jails.
