# PCManFM-Web changelog

Release notes for people. The version is `VERSION` in `server.py` and shows in Help > About. The detail behind each
change, with its requirement number, is in [CHANGELOG_TECHNICAL.md](CHANGELOG_TECHNICAL.md).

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
