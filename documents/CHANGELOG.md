# PCManFM-Web changelog

Release notes for people. The version is `version` in `Cargo.toml` and shows in Help > About. The detail behind each
change, with its requirement number, is in [CHANGELOG_TECHNICAL.md](CHANGELOG_TECHNICAL.md).

## Unreleased

- Old previews are cleaned up again. Since 2.0.0 the thumbnail, video, HEIC and office caches only grew; they are
  pruned by age and size at start-up and every `PCMANFM_SWEEP_HOURS` (6), and day-old temporary files left in a
  folder are removed again.
- Find Files (Advanced) searches inside PDFs in the Docker image too (it now includes `pdftotext`).
- The passphrase meter follows the theme's colours.
- Help > Keyboard Shortcuts lists Ctrl+Alt+N (new empty file) and Menu / Shift+F10 (context menu).
- The documents describe 2.0: every setting, every route, every menu item, the built-in login.

## 2.0.0: the Rust backend

- The backend is rewritten in Rust (Axum on Tokio) and ships as one binary. The page, the API and the configuration
  (`config/folders.json`, `config/features.yml`, the state folder) are unchanged, so an upgrade needs no migration.
- Faster and lighter. On a Raspberry Pi with 50,000 files in one folder: listing 0.14 s (was 0.43 s), search 0.26 s
  (was 1.86 s), memory 34 MB (was 65 MB).
- Python is no longer needed. HEIC photos use libheif's `heif-dec`, and encryption is built in.
- Two "keep both" copies racing for the same free name now pick different names instead of failing.
- The Python edition is retired. Its last public release is 0.21.0; the development history keeps it as the
  tag `python-final`, for rollback and for the compatibility tests.
- Encrypt and Decrypt run inside PCManFM, with nothing sent to an outside service. New files use the `.crypt.tar`
  format v6 (AES-256-CBC, PBKDF2-HMAC-SHA256 600,000 rounds, HMAC-SHA256); archives in format v2 to v6 open here.
  Old `.tar.age` files still decrypt. Encrypting and decrypting stream through temporary files, so a large archive
  no longer has to fit in memory.
- The passphrase window explains the method, rates the passphrase, can show it, and its Cancel button works again.
- Disk Report (new): free space and the biggest folders and files under a folder, hidden ones included, with each
  row's share of the folder and of the disk.
- Hardening: limits on request sizes, image decoding memory, archive and PDF helpers, open connections and idle
  ones; login failures counted per client; the app's own state and log folders can't be reached through the API;
  leftover upload and spool files are cleaned up.
- Many fixes from four deep dives: copies land whole or not at all, sparse files stay sparse, saves keep hard links,
  read-only files are not overwritten, zips keep empty folders, Empty Trash says what it kept and why.

## 0.21.0: first public release

- **Optional features switch themselves.** A `features.yml` file turns Encrypt
  and the heavier previews on or off, and anything whose program or service is missing is hidden instead of failing.
  Help > About says what is on and why anything is off.
- **One-line install.** `curl … | bash` sets up a virtualenv, asks whether your home folder is read-only or
  read-write, and adds a `pcmanfm-web` command.
- **Credits and licences** in Help > About; MIT licence.
- **Documentation** for users and contributors: features, commands, architecture, keys and secrets, extensions.

## 0.20.0

Find Files (Advanced) (Shift+F3): name, content (any or all words, phrases, regex), extension, folder, hidden files,
size, date and type filters, optional text inside PDFs and office files, `.gitignore`, results grouped by folder, saved
searches.

## 0.19.0: third deep dive

Sixteen bugs fixed (photo page fallback, actions on items from several folders, UTF-16 windows and more), nine
performance fixes (a cap on heavy requests, per-key scan locks), keyboard-accessible menus, actions on search results,
Restore to…, an Undo toast, folder sizes in the list, a choice of which duplicate stays.

## 0.13 to 0.18

Find by Date by the date taken, 100 GB upload and 12 GB zip ceilings, a file-type filter that reaches into folders,
swipe between photos, PDFs in the viewer, a per-folder `move` permission, a Show Hidden button, a sliding side pane.

## 0.1 to 0.12

Built in phases: the file manager itself (views, tabs, side pane, trash, search); Markdown, HTML and code previews;
office, HEIC and video previews; RAR and 7z; encrypt and decrypt; shareable links; photo tools; CSV, contact cards and
the log viewer; scan budgets for huge folders; archive contents without extracting; phone-friendly moves and uploads;
Quick Open and the path bar.
