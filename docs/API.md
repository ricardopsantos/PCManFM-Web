# API inventory (Phase 0)

Every route of the Python edition (v0.21.0), generated from its Flask url_map, and where the Rust edition stands on it.
`tests/compat.py` checks this list against the running Python edition: a route added there and not here fails the test.

**15 of 76 ported.** A route not ported answers `501 {"error": "not in PCManFM 2.0 yet: run the Python edition for this"}`, so the page shows an error instead of treating it as missing.

| Method | Route | Rust | Area | What it does (Python docstring) |
|---|---|---|---|---|
| GET | `/` | ported | core |  |
| DELETE | `/api/anydoc-cache` | 501 | caches |  |
| GET | `/api/anydoc-preview` | 501 | viewers and previews | The document's text as HTML: lighter than the PDF, and readable on |
| GET | `/api/archive` | 501 | viewers and previews | The contents of an archive without extracting it |
| GET | `/api/bookmarks-missing` | ported | core | Bookmarked folders and files whose target is gone (moved or deleted outside the app): the side pane  |
| GET | `/api/by-date` | 501 | search and reports | Files by date. `field=capture` asks for photos and videos by the date |
| GET | `/api/capture-dates` | 501 | photo tools |  |
| GET | `/api/checksum` | 501 | search and reports |  |
| POST | `/api/cleanup-junk` | 501 | photo tools | List (and with apply, move to the trash) the Mac/Windows droppings under |
| POST | `/api/copy` | 501 | file operations |  |
| POST | `/api/decrypt` | 501 | encryption | Decrypt a `.crypt.tar` beside itself. A folder comes back from the |
| DELETE | `/api/delete` | 501 | file operations |  |
| GET | `/api/disk` | ported | core | Free/total space for the status bar, without walking the folder |
| POST | `/api/duplicate` | 501 | file operations |  |
| GET | `/api/duplicates` | 501 | search and reports | Files in a folder (and below) with identical content: same size, then the same first 64 KB, then the |
| POST | `/api/encrypt` | 501 | encryption | Encrypt a file, a folder, or the selection `names` inside folder |
| POST | `/api/exists` | 501 | search and reports | Which of these paths are still there (a POST only because the list can be long; nothing is changed). |
| GET | `/api/ext/ping` | 501 | WebMacDown bridge | Lets WebMacDown check a pasted token and learn when it ends |
| GET | `/api/ext/read` | 501 | WebMacDown bridge |  |
| GET | `/api/ext/tokens` | 501 | WebMacDown bridge |  |
| POST | `/api/ext/tokens` | 501 | WebMacDown bridge |  |
| DELETE | `/api/ext/tokens/<tid>` | 501 | WebMacDown bridge |  |
| POST | `/api/ext/write` | 501 | WebMacDown bridge |  |
| POST | `/api/extract` | 501 | WebMacDown bridge |  |
| GET | `/api/favorites` | ported | core |  |
| PUT | `/api/favorites` | 501 | file operations |  |
| GET | `/api/file-view` | 501 | viewers and previews | A standalone page for one file: name, size, Download and "Show in |
| POST | `/api/file-view/delete` | 501 | viewers and previews | The viewer page's Delete button: a plain form post, since that page |
| POST | `/api/file-view/rotate` | 501 | viewers and previews | The viewer page's Rotate buttons: form posts, since that page runs no script |
| GET | `/api/find` | 501 | search and reports | Find Files (Advanced). Streams one JSON object per line (a last {"done": true, ...}) when `stream=1` |
| GET | `/api/folder-types` | 501 | search and reports |  |
| GET | `/api/folders` | ported | core |  |
| DELETE | `/api/heic-cache` | 501 | caches |  |
| GET | `/api/highlight` | 501 | viewers and previews | `{language, lines}`: lines[i] is [[css_class, text], ...] for line i of |
| GET | `/api/html-preview` | 501 | viewers and previews |  |
| GET | `/api/list` | ported (leftover `.pcmanfm-*` temp files are listed, not swept (no writes yet)) | core |  |
| GET | `/api/md-preview` | 501 | viewers and previews |  |
| GET | `/api/meta` | 501 | viewers and previews |  |
| POST | `/api/mkdir` | 501 | file operations |  |
| POST | `/api/move` | 501 | file operations |  |
| DELETE | `/api/odf-cache` | 501 | caches |  |
| GET | `/api/odf-preview` | 501 | viewers and previews | The document as a PDF, converted by headless LibreOffice |
| GET | `/api/pinned-files` | ported | core |  |
| PUT | `/api/pinned-files` | 501 | file operations |  |
| GET | `/api/raw` | ported (HEIC view answers 415; videos are served as they are (no transcode)) | core |  |
| GET | `/api/read` | 501 | viewers and previews |  |
| GET | `/api/recent` | 501 | search and reports |  |
| GET | `/api/redact` | ported | core |  |
| PUT | `/api/redact` | 501 | file operations |  |
| POST | `/api/rename` | 501 | file operations |  |
| GET | `/api/rename-batches` | 501 | photo tools |  |
| POST | `/api/rename-by-date` | 501 | search and reports | Propose (and with apply, perform) 'YYYY-MM-DD--<name>' from the date each |
| POST | `/api/rename-undo` | 501 | photo tools | Put a bulk rename back. Every move is checked again from scratch: files |
| POST | `/api/rotate-image` | 501 | photo tools |  |
| GET | `/api/saved-searches` | ported | search and reports |  |
| PUT | `/api/saved-searches` | 501 | search and reports | {"add": {"name", "params"}} saves (replacing one of the same name); {"remove": "name"} forgets. Para |
| GET | `/api/search` | 501 | search and reports | Content search. With `stream=1` the answer is one JSON object per line, matches as they are found an |
| GET | `/api/search-names` | 501 | search and reports |  |
| POST | `/api/set-capture-date` | 501 | photo tools | Write the capture date into the file's own metadata, at the UTC offset |
| GET | `/api/sqlite-preview` | 501 | viewers and previews |  |
| GET | `/api/thumb` | 501 | viewers and previews |  |
| DELETE | `/api/thumb-cache` | 501 | caches |  |
| DELETE | `/api/trash` | 501 | file operations |  |
| GET | `/api/trash` | ported (read-only: expired items are left out, not deleted) | core |  |
| POST | `/api/trash/restore` | 501 | file operations |  |
| POST | `/api/upload` | 501 | file operations |  |
| GET | `/api/usage` | 501 | search and reports |  |
| GET | `/api/version` | ported (every optional feature reported off, so the page hides it; adds `compat` and `edition`) | core |  |
| DELETE | `/api/video-cache` | 501 | caches |  |
| POST | `/api/write` | 501 | file operations |  |
| GET | `/api/zip` | 501 | file operations |  |
| POST | `/api/zip` | 501 | file operations |  |
| POST | `/api/zip-save` | 501 | file operations |  |
| GET | `/health` | ported | core |  |
| GET | `/icons/<name>` | ported | core |  |
| GET | `/manifest.json` | ported | core | Lets a phone add the app to its home screen with a real icon |
