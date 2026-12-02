# PCManFM-Web features

The full detail behind the feature summary in the [README](../README.md).

![Folder view](images/01-home-icons.png)

## Browsing

Several roots, each with its own permissions, show up as Places; a locked icon means read-only.

| Places (the roots) | Directory tree |
|---|---|
| ![Places: Home and a read-only Backup drive](images/17-places-roots.png) | ![Directory tree in the side pane](images/20-directory-tree.png) |

| Compact view | List view | Tabs |
|---|---|---|
| ![Compact view](images/19-documents-compact.png) | ![List view of the home folder](images/18-home-list.png) | ![Three tabs open](images/21-tabs.png) |


- **Four views:** icons, thumbnails, compact and list. Sort by name, size, type, modified, created or date taken.
- **Tabs, side pane and path bar** as in PCManFM: Places or a directory tree on the left, a location field or a row
  of path buttons on top, back / forward / up, and the browser's own Back and Forward work too.
- **Bookmarks and pinned files** survive restarts. Quick Open (Ctrl+K) jumps to any folder by typing part of its name.
- **Big folders are fine:** a folder of tens of thousands of files is drawn a window at a time with a jump rail, and
  scans have a time and entry budget so one huge tree cannot stall the server.
- **Phone layout:** the same app on a phone, with a folder picker for Move to / Copy to, swipe, 16 px fields (no
  zoom on focus) and a side pane that slides over the list.

## Previews

![Markdown preview](images/04-markdown-preview.png)

PDFs open in the browser's own PDF viewer, with thumbnails, zoom and print:

![PDF viewer](images/22-pdf-viewer.png)

| Kind | How |
|---|---|
| Images | thumbnails and a full-size viewer; HEIC / HEIF too (`heif-dec`, libheif-examples) |
| Video | poster frames; videos a browser cannot play are converted (`ffmpeg`) |
| PDF, Markdown, HTML | in the viewer; Markdown is rendered, HTML is sandboxed |
| Code, logs, CSV | syntax colouring (syntect with two-face's languages), a log viewer, a sortable CSV table |
| Office documents | converted to PDF with LibreOffice, or a built-in text view without it |
| Archives | ZIP and tar (gz, bz2, xz) are listed without unpacking and extracted on demand; RAR and 7z too through `unar` / `lsar` |
| Contacts, SQLite | a contact card for `.vcf`; a SQLite file's tables and the first rows of each, read-only |

Next / previous / delete work inside every viewer (J / K on the keyboard).

### Photos and videos

Opening an image shows it in a viewer with its position in the folder (`1/6`), Previous and Next, Full Size, Open in
Browser Tab, a star for bookmarks, Link, Download and Delete. The capture date shows under the photo when the file
carries one. Videos open the same way and play in place with the browser's controls (play, seek, volume, full screen);
a format the browser cannot play is converted with `ffmpeg` first. Both work at phone width and in the dark theme.

![Image viewer](images/10-image-viewer.png)

![Video player](images/12-video-player.png)

| Dark theme | Phone |
|---|---|
| ![Image viewer, dark](images/14-dark-image-viewer.png) | <img src="images/15-phone-image-viewer.png" width="220" alt="Image viewer on a phone"> <img src="images/16-phone-video-player.png" width="220" alt="Video player on a phone"> |

## File operations

![Right-click menu: open, cut, copy, trash, rename, move to, compress, checksum, properties](images/23-context-menu.png)


- Upload (many files at once, retried on a bad connection), download, zip a selection as a stream, copy, cut, paste,
  drag to move (Ctrl to copy), rename, duplicate and new folder.
- **Collisions** ask: Skip, Keep Both or Replace.
- **Trash:** deleting moves to a trash first (30 days by default); restore to the old place or to another folder.
  Shift+Del deletes for good. **Undo** shows after rename, move and delete.
- **Checksums**, **Properties** (every EXIF tag, video details, permissions), **folder sizes** and *Contents by Size*.
- **Disk Report** (Tools): free space on the disk, then the biggest folders and files under the open folder, hidden
  ones included; a row opens its folder.

## Editing text

**Edit** opens a text file in the built-in editor: line numbers, Undo and Redo, Find and Replace (Ctrl+F / Ctrl+H,
regular expressions), Go to line (Ctrl+G), Wrap, text size, tab width, indenting and line moves, and a status bar.
Saving refuses to overwrite a file that changed on disk without asking, and Escape asks before throwing edits away.

## Photo tools

![Thumbnails](images/02-photos-thumbnails.png)

Properties shows every tag the photo carries (artist, description, resolution) next to the permissions and size:

![Properties of a photo](images/24-properties.png)

Rotate, sort and filter by the date taken, set the capture date, rename a whole batch by capture date (with undo),
show a Live Photo and its video as one tile, and clean up junk files. Every operation **keeps the file's metadata**
and never overwrites the original in a way you cannot undo.

## Search

![Find Files (Advanced)](images/25-find-files-advanced.png)


- **Find Files** (F3): by name in the current folder tree.
- **Find Files (Advanced)** (Shift+F3): name, content (any / all words, phrases, regex, whole word, case), extension,
  folder, hidden files, size, date, type, `.gitignore`, optional text inside PDFs (`pdftotext`) and office files; results are
  grouped by folder; searches can be saved.
- **Find Duplicate Files** (choose which copy stays), **Find by Date**, **Recently Modified / Created**.

## Sharing and access control

- *Copy Link* gives a URL that opens the folder or file in the viewer (the link only works for someone who can already
  reach the server).
- **The allowlist** (`config/folders.json`) names the only folders that exist for the app and what each may do:
  `read`, `write`, `delete`, `move`. A secrets denylist (`.ssh`, `.gnupg`, key files, `.env`) is never listed or
  served, and every refused request is logged for fail2ban. See [ARCHITECTURE.md](ARCHITECTURE.md).

## Optional features

Encrypt / Decrypt and the heavier previews depend on other programs. They are
switched in `config/features.yml` and hide themselves when the dependency is missing. See
[EXTENSIONS.md](EXTENSIONS.md).

## Themes

Light and dark follow the system setting.

![Dark theme](images/07-dark-thumbnails.png)
