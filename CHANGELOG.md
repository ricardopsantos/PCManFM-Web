# Changelog

## 2.0.2

A fix for installing on Debian 13.

### Fixed
- The installer asks for Rust 1.89, which the locked dependencies need, and points to rustup.rs. It used to accept 1.85 and suggest `apt install cargo`, whose build then failed on Debian 13.

## 2.0.1

- Uploads: several at once, five files at a time with the rest queued; a big file goes up in parts and goes on after a
  dropped connection, a page refresh or a server restart. The bar shows each file, its size, the speed and the time left.
- Preview converters run with memory and CPU ceilings, and without network access where the machine allows it
  (not inside Docker's default profile).
- The Docker compose template limits the container's memory and forbids gaining privileges.
- Partial files left by a move between disks that a crash interrupted are removed at the next start.
- Screen readers: every toolbar button has a name, messages are announced and dialogs are labelled.
- Old previews are cleaned up again. Since 2.0.0 the thumbnail, video, HEIC and office caches only grew; they are
  pruned by age and size at start-up and every `PCMANFM_SWEEP_HOURS` (6), and day-old temporary files left in a
  folder are removed again.
- Find Files (Advanced) searches inside PDFs in the Docker image too (it now includes `pdftotext`).
- Help > About names the WebMacDown port that is actually set; the passphrase meter follows the theme's colours.
- Help > Keyboard Shortcuts lists Ctrl+Alt+N (new empty file) and Menu / Shift+F10 (context menu).
- The documents describe 2.0: every setting, every route, every menu item, the built-in login.

## 2.0.0 — the Rust backend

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

## 0.21.0 — first public release

- Optional features are switched in `config/features.yml` (true, false, auto) and hide themselves when their
  dependency (an encryption service, WebMacDown, ffmpeg, LibreOffice, unar, exiftool, pillow-heif) is missing or down. The
  dependencies are re-checked in the background; Help > About lists what is on and why anything is off.
- Help > About shows credits and licences. MIT licence added.
- Earlier history (0.1 to 0.20) was developed privately: a full file manager with previews, photo tools, search,
  duplicates, sharing links and a phone layout.
