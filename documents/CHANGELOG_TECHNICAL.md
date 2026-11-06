# PCManFM-Web technical changelog

Newest first. Requirement numbers (R…) are the project's testable rules; each has a test named after it. The public
repository ships the code, the tests and the requirements ([REQUIREMENTS.md](../REQUIREMENTS.md)); a short map
is in [REQUIREMENTS_OVERVIEW.md](REQUIREMENTS_OVERVIEW.md).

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
