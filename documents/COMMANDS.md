# PCManFM-Web commands and daily use

The full command reference behind the quick list in the [README](../README.md). Help > Keyboard Shortcuts shows the
shortcut table in the app.

## Keyboard

| Keys | Action |
|---|---|
| Enter / Space | Open |
| Backspace / Alt+Up | Parent folder |
| Alt+Left / Alt+Right | Back / forward |
| Alt+Home | Home folder |
| Ctrl+L | Edit the location |
| Ctrl+K | Quick Open: jump to a folder by name |
| Ctrl+F | Filter this folder |
| F5 | Reload |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Del / Shift+Del | Trash / delete permanently |
| F2 | Rename |
| Ctrl+A / Ctrl+I | Select all / invert the selection |
| Ctrl+H | Show hidden files |
| Ctrl+Shift+N | New folder |
| Ctrl+Alt+N | New empty file |
| Alt+T / Alt+W | New tab / close tab |
| F3 / Shift+F3 | Find Files / Find Files (Advanced) |
| F9 | Side pane |
| Alt+Enter | Properties |
| Menu / Shift+F10 | Context menu of the selection |
| J / K | Next / previous file in a viewer |
| Drag | Move (hold Ctrl to copy) |

## Menus

| Menu | Entries |
|---|---|
| File | New Window, New Tab, New Folder…, New Empty File…, Upload Files…, Upload Folder…, Folder Properties, Close Tab |
| Edit | Open, Cut, Copy, Paste, Move to Trash, Delete Permanently, Copy Path(s), Copy Link, Rename…, Duplicate, Move to…, Copy to…, Select All, Invert Selection, Preferences |
| View | Reload Folder, Show Hidden, Filter Bar, Icon / Thumbnail / Compact / Detailed List View, Show Thumbnails, Show Folder Sizes, Side Pane, Status Bar, Path Bar (Location or Buttons), Places or Directory Tree in the side pane |
| Sort | by name, modification time, creation date, capture date, size or file type; ascending or descending; folders first |
| Bookmarks | Add This Folder (or the selected file) to Bookmarks, then your list |
| Go | Previous Folder, Next Folder, Parent Folder, Home Folder, Places, Trash Can, each allowlist folder, Quick Open…, Go to Location… |
| Tools | Find Files…, Find Files (Advanced)…, Find by Date…, Find Duplicate Files…, Recently Modified… / Created…, Rename by Capture Date…, Undo Rename by Date…, Clean Up Junk Files…, Contents by Size…, Disk Report…, Last Upload Result…, Empty Trash Can, Clear Thumbnail Cache |
| Help | Keyboard Shortcuts, About |

Right-click (long press on a phone) opens the context menu for the selection: open, copy, cut, paste, rename, duplicate,
compress, extract, encrypt, copy link, share, properties, and the photo tools for images.

## On a phone

The side pane opens from the first toolbar button; the check-box button turns on selection mode (tap to select);
Move to / Copy to open a folder picker instead of drag and drop.

## Starting the server

| Command | What it does |
|---|---|
| `pcmanfm-web` | start the server (the Rust binary, `127.0.0.1:9530`; `PCMANFM_HOST`, `PCMANFM_PORT`) |
| `./buildAndRun.sh` | build and run a development copy on :9700 |
| `install.sh [--service]` | (re)install; `--service` adds a systemd user service |
| `release/screenshots.py <url> <dir>` | take the documentation screenshots of a running instance |

## HTTP API

The page talks to the server over a small JSON API, handy for scripts. Every call is checked against the allowlist.
[docs/API.md](../docs/API.md) has every route with what it does.

| Area | Endpoints |
|---|---|
| Browse | `GET /api/folders`, `/api/list`, `/api/meta`, `/api/read`, `/api/raw`, `/api/archive`, `/api/disk`, `/api/usage`, `/api/checksum`, `/api/disk-report`; `POST /api/exists` |
| Previews | `GET /api/thumb`, `/api/highlight`, `/api/md-preview`, `/api/html-preview`, `/api/odf-preview`, `/api/anydoc-preview`, `/api/sqlite-preview`, `/api/file-view` (`POST /api/file-view/delete`, `/api/file-view/rotate`) |
| Change | `POST /api/mkdir`, `/api/rename`, `/api/move`, `/api/copy`, `/api/duplicate`, `/api/write`, `/api/upload`, `/api/upload-part`, `/api/extract`, `/api/zip-save`; `GET` or `POST /api/zip`; `DELETE /api/delete` |
| Trash | `GET /api/trash`, `POST /api/trash/restore`, `DELETE /api/trash` |
| Find | `GET /api/search`, `/api/search-names`, `/api/find`, `/api/duplicates`, `/api/recent`, `/api/by-date`, `/api/folder-types` |
| Photos | `GET /api/capture-dates`, `/api/rename-batches`; `POST /api/rotate-image`, `/api/set-capture-date`, `/api/rename-by-date`, `/api/rename-undo`, `/api/cleanup-junk` |
| Saved state | `GET` / `PUT /api/favorites`, `/api/pinned-files`, `/api/saved-searches`, `/api/redact`; `GET /api/bookmarks-missing` |
| Caches | `DELETE /api/thumb-cache`, `/api/heic-cache`, `/api/odf-cache`, `/api/anydoc-cache`, `/api/video-cache` |
| Encrypt | `POST /api/encrypt`, `/api/decrypt` |
| Server | `GET /api/version` (features and their status), `GET /health`; with the built-in login, `/login` and `POST /logout` |
