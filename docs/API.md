# API inventory

Every method and route the server answers, as `src/app.rs` registers them: the 76 of the Python edition (0.21.0,
kept as the git tag `python-final`), all of them in Rust since 2.0.0, plus `GET /api/disk-report` (2.0, R481).
`tests/compat.py` asks the running Python edition for its routes and fails when one has no answer from the Rust binary.
Every path parameter is checked against the allowlist on the server (`src/security/paths.rs`).

The optional built-in login (`PCMANFM_AUTH_FILE`, see `documents/CONFIGURATION.md`) adds `GET` / `POST /login` and
`POST /logout` in its middleware (`src/security/auth.rs`); without it they do not exist.

| Method | Route | Area | What it does |
|---|---|---|---|
| GET | `/` | core | The page, with a per-request script nonce in its CSP (R469) |
| GET | `/health` | core | `{"status": "ok"}` for the container's healthcheck |
| GET | `/manifest.json` | core | Lets a phone add the app to its home screen (R96) |
| GET | `/icons/<name>` | core | The four home-screen icons |
| GET | `/api/version` | core | Version, build stamp, `features` and `feature_status`, encrypt format, scan limits |
| GET | `/api/folders` | browse | The readable allowlist entries with their permissions |
| GET | `/api/list` | browse | One folder's entries (sort, type filter, Live Photos, the listing limit) |
| GET | `/api/raw` | browse | A file's bytes: ranges, ETag, the sandbox policy for active types, HEIC and video conversion |
| GET | `/api/disk` | browse | Free and total space, without walking the folder |
| GET | `/api/read` | browse | Text of a file, or a byte window of it, with Redact secrets applied |
| GET | `/api/meta` | browse | Size, dates, owner, permissions, EXIF, video details, archive counts, capture date |
| GET | `/api/archive` | browse | What an archive holds, without unpacking it |
| GET | `/api/checksum` | browse | SHA-256 of a file |
| GET | `/api/usage` | browse | Size and counts of a folder, or of each child (`children=1`) |
| GET | `/api/disk-report` | browse | Free space and the biggest folders and files under a folder (R481) |
| POST | `/api/exists` | browse | Which of these paths are still there (POST only because the list can be long) |
| GET | `/api/thumb` | previews | A thumbnail or a 1600 px preview, cached |
| GET | `/api/highlight` | previews | `{language, lines}`: a file coloured by its language |
| GET | `/api/md-preview` | previews | A Markdown file rendered, in a sandbox |
| GET | `/api/html-preview` | previews | An HTML file, links fixed up, in a sandbox |
| GET | `/api/odf-preview` | previews | An office document as a PDF, converted by LibreOffice |
| GET | `/api/anydoc-preview` | previews | An office document's text as HTML, converted in-process |
| GET | `/api/sqlite-preview` | previews | A SQLite file's tables, and the first rows of one, read-only |
| GET | `/api/file-view` | previews | A standalone page for one file, with no script |
| POST | `/api/file-view/delete` | previews | That page's Delete button (a form post, to the trash) |
| POST | `/api/file-view/rotate` | previews | That page's Rotate buttons (form posts) |
| POST | `/api/mkdir` | change | New folder |
| POST | `/api/write` | change | Save a text file (`expected_mtime` refuses a stale save) |
| POST | `/api/rename` | change | Rename |
| POST | `/api/move` | change | Move, with `on_conflict` |
| POST | `/api/copy` | change | Copy, with `on_conflict` |
| POST | `/api/duplicate` | change | Copy beside itself under a free name |
| POST | `/api/upload` | change | Upload (multipart), with conflict choices and folder paths |
| POST, DELETE | `/api/upload-part` | change | One part of a big file (`id`, `offset`, `size`, `path`), or drop its parts (R502) |
| DELETE | `/api/delete` | change | Move to the trash, or delete for good (`permanent=1`) |
| GET, POST | `/api/zip` | change | Download a selection as a zip, streamed |
| POST | `/api/zip-save` | change | Compress: save the zip in the folder |
| POST | `/api/extract` | change | Extract an archive (zip, tar, RAR/7z through `unar`) |
| POST | `/api/encrypt` | change | Encrypt into a `.crypt.tar` (R482) |
| POST | `/api/decrypt` | change | Decrypt a `.crypt.tar` or an old `.tar.age` |
| GET | `/api/trash` | trash | The trash can's items |
| POST | `/api/trash/restore` | trash | Restore an item, to its old place or to `dest` |
| DELETE | `/api/trash` | trash | Delete one item (`id`) for good, or empty the trash can |
| GET | `/api/search-names` | find | Name search (Find Files, Quick Open) |
| GET | `/api/search` | find | Content search, streamed with `stream=1` |
| GET | `/api/find` | find | Find Files (Advanced), streamed |
| GET | `/api/duplicates` | find | Files with identical content |
| GET | `/api/recent` | find | Recently modified or created files |
| GET | `/api/by-date` | find | Files by modification date or date taken |
| GET | `/api/folder-types` | find | Which kinds of file each subfolder holds |
| GET | `/api/capture-dates` | photos | The capture date of each photo and video in a folder |
| POST | `/api/set-capture-date` | photos | Write the capture date into the file |
| POST | `/api/rotate-image` | photos | Rotate, keeping the metadata |
| POST | `/api/rename-by-date` | photos | Propose (and with `apply`, perform) `YYYY-MM-DD--<name>` |
| GET | `/api/rename-batches` | photos | Applied renames that can still be undone |
| POST | `/api/rename-undo` | photos | Put a rename by date back |
| POST | `/api/cleanup-junk` | photos | List (and with `apply`, trash) Mac and Windows droppings |
| GET, PUT | `/api/favorites` | state | Bookmarked folders |
| GET, PUT | `/api/pinned-files` | state | Bookmarked files |
| GET | `/api/bookmarks-missing` | state | Bookmarks whose target is gone |
| GET, PUT | `/api/saved-searches` | state | Saved Find Files (Advanced) queries |
| GET, PUT | `/api/redact` | state | The Redact secrets switch |
| DELETE | `/api/thumb-cache` | caches | Clear thumbnails |
| DELETE | `/api/heic-cache` | caches | Clear HEIC previews |
| DELETE | `/api/odf-cache` | caches | Clear office PDF previews |
| DELETE | `/api/anydoc-cache` | caches | Clear office text previews |
| DELETE | `/api/video-cache` | caches | Clear converted videos and posters |
| GET, POST | `/api/ext/tokens` | editor grant | List or make editor tokens (needs the login's user) |
| DELETE | `/api/ext/tokens/<tid>` | editor grant | Cancel a token |
| GET | `/api/ext/ping` | editor grant | Lets WebMacDown check a token and learn when it ends |
| GET | `/api/ext/read` | editor grant | Read a text file with a bearer token |
| POST | `/api/ext/write` | editor grant | Save a text file with a bearer token |
