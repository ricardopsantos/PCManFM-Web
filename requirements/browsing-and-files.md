# PCManFM-Web — Requirements: Browsing, file operations and trash

Listing, reading, search, copy/move/rename, trash, whole-home scale limits and phone moves/uploads.
Part of the index in [`../REQUIREMENTS.md`](../REQUIREMENTS.md); numbers are shared across all files.

## 2. Browsing and reading

- **R10** `/api/folders` returns the readable allowlist entries; `/api/list` returns one entry per child with name, path, is_dir, size, mtime, ctime, is_link, broken and media kind.
- **R22** Name search matches substrings or glob patterns; content search returns path, line number and line text. Both stop at a time and entry budget and say so.
- **R23** `/api/meta` returns size, timestamps, owner, mode and effective permissions for files and folders; `/api/checksum` returns the SHA-256; `/api/usage` returns the total size and counts of a folder; `/api/recent` lists recently modified files.
- **R24** Bookmarks (`/api/favorites`) only accept paths inside the allowlist.
- **R25** Thumbnails apply EXIF orientation to the thumbnail only. Generating one never modifies the original file's bytes or timestamps.

## 3. File operations

- **R11** Saving a text file is atomic and keeps the file's permission bits. Binary files are refused by the text reader.
- **R12** Creating or renaming onto an existing name is refused with 409; nothing is overwritten.
- **R13** Move and copy refuse to place a folder inside itself and, unless told what to do with a taken name (R110), refuse to overwrite. Copy can instead pick a free name (`name copy.ext`).
- **R14** Copy and duplicate keep the source's modification time.
- **R15** An upload that would overwrite an existing name is rejected as a whole batch by default, so nothing half-applies.
- **R16** Upload supports skip, keep-both and replace on conflict; a replaced file goes to the trash; the client's file modification time is kept; relative folder paths are created and cannot escape the destination.
- **R20** A selection can be downloaded as a zip or saved as a zip in place; denylisted files are left out.
- **R21** Extracting an archive never writes outside the destination, never overwrites, and refuses archives carrying symlinks.

## 4. Trash

- **R17** Delete moves the item to the app's trash folder (R97), which is not listed and not directly addressable. Restore puts it back at its original path and refuses to overwrite.
- **R18** Permanent delete bypasses the trash. Emptying the trash removes only items whose original folder grants `delete`.
- **R19** Trash items older than `PCMANFM_TRASH_DAYS` (default 30) are pruned.


## 14. Trash location and more rotate formats (phase 7)

Tests were in `python-final:tests/test_phase7.py`.

- **R97** There is one trash, in the app's state folder (or under `PCMANFM_TRASH_DIR`), never inside a browsed folder, so nothing of it is synced, committed or backed up with the user's files. Wherever it sits it stays unlisted and unreachable through the allowlist. Items left in an older per-folder trash are moved into it the next time the trash is read and stay restorable; an old trash folder holding anything unrecognised is left alone.
- **R98** Rotate also works on PNG, WebP and HEIC. PNG and lossless WebP are rewritten with every pixel value unchanged (checked), keeping text chunks, colour profile, gamma, EXIF and DPI. Lossy WebP and HEIC are re-encoded at quality 95 with EXIF, colour profile and XMP carried over, and the original is moved to the trash can first, where it stays restorable. An orientation tag already in the file is applied once and removed. Animated and multi-image files are refused (415) and left unchanged, and a failed check leaves the file unchanged. The page says when a rotate was a re-encode. Needs `write`; no `exiftool`.


## 15. Whole-home scale: scans, huge folders, timeouts, history (phase 8)

Tests were in `python-final:tests/test_phase8.py` (its page check of R104 is back in `tests/test_phase8.py`), and the `phase8` checks of `tests/ui_smoke.py` (a 1220-item mock folder, at desktop and phone width).

- **R99** Search by name, search by content, Recent and Find by Date never descend into a folder listed in `PCMANFM_SCAN_EXCLUDE` (comma-separated absolute paths, or bare folder names matched anywhere), nor into the app's own state folder and trash. Those folders stay browsable and count in a folder's size. A scan started inside an excluded folder is an explicit request and leaves nothing out. A deployment typically excludes caches, upstream clones and every `.git`.
- **R100** The entry budget of a scan (`PCMANFM_MAX_WALK_ENTRIES`) is per allowlist root, so one large root cannot starve the next; the time budget (`PCMANFM_MAX_WALK_SECONDS`) covers the whole scan. A scan visits shallow entries first, so one cut short has still seen the top of every tree. A cut-short scan says so (`timed_out`). Nested entries without `read` are still left out. `/api/version` reports `limits.walk_seconds`. A large home folder may need 2,000,000 entries, 20 s and 3000 results.
- **R101** `__pycache__`, `node_modules`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` and `.ipynb_checkpoints`, as folders only, hide with the dot files, are left out of scans (R99), and junk cleanup neither removes them nor looks inside them. A file with one of those names is an ordinary file. The page's table matches the server's.
- **R102** A folder of 300 or more shown items is drawn a window at a time in all four views: only the rows near the viewport exist as elements, and the count drawn does not grow with the folder. Cells there have one fixed size per view, and a drawn element sits exactly where the page computes it to be. Select All, Shift and Ctrl selection, the arrow keys, Home / End, type-ahead, the rubber band, drag and drop and the context menu work on the whole folder, drawn or not. Smaller folders are drawn as before. *(ui_smoke)*
- **R103** A windowed folder has a jump rail on its right edge. Its labels follow the sort: first letters by name (years, or months within one year, when at least 60% of the file names start with a date); years or months by modification or capture date; size bands by size; extensions by type; folders sorted first are one group, `DIR`. A label sits where its group starts in the list, and labels that would overlap are left out. Clicking a label goes to its group; dragging along the rail scrubs through the folder with the current label shown beside it. The label of the rows in view is highlighted. *(ui_smoke)*
- **R104** Every request the page makes has a time limit and ends in a message that says the server did not answer: 30 s by default, 10 minutes for the calls that move, convert or delete, and the server's scan budget plus 20 s for scans. An upload has no total limit but is aborted after 60 s with no bytes moving (10 minutes once all bytes are sent). *(ui_smoke, tests/test_phase8.py)*
- **R105** Opening a folder adds one browser-history entry, and so does opening a file viewer; the browser's Back and Forward step through them, and the toolbar's Back and Forward are the same steps wherever the two histories agree. Back with a viewer open closes it and stays in the folder (on a phone, the Back gesture no longer leaves the app). A viewer closed by its own buttons takes its entry with it. An editor with unsaved text asks before Back closes it, and stays open if the answer is no. Selecting files, stepping between files inside a viewer and reloading add no entry. *(ui_smoke)*


## 17. Phone moves and uploads (phase 10)

Tests were in `python-final:tests/test_phase10.py`, and the `phase10` checks of `tests/ui_smoke.py`.

- **R110** `/api/move` and `/api/copy` take `on_conflict` for a name already taken at the destination: `error` (the default: 409, naming the file and saying whether a folder is involved), `skip` (nothing changes), `rename` (keep both, under a free name) or `replace`. Replace moves the file that is there to the trash can first, where it stays restorable, and needs `delete` on it. A folder is never replaced, in either direction (409). The page asks Skip / Keep Both / Replace for each taken name, with "do the same for the others"; Replace is offered only for files and only where `delete` is granted; Cancel stops the run. Copying an item into the folder it is already in duplicates it without asking.
- **R111** "Move to…" and "Copy to…" (Edit menu and context menu) open a folder browser: Places and bookmarks at the top, subfolders below, a parent button, and New Folder. The action button is enabled only for a folder that grants `write`, is not inside an item being sent, and (for a move) is not where the items already are; the reason is shown otherwise. *(ui_smoke)*
- **R112** `flatten` on `/api/extract` leaves out the one folder that wraps every entry of an archive, keeping the structure inside it; an archive without a single wrapping folder is extracted unchanged. It cannot be used to write outside the destination. The archive dialog offers "Extract Flattened" only for such an archive. *(Until 0.10.0 `flatten` dropped every folder level; nothing in the page used it.)*
- **R113** An upload is sent one file per request, five at a time (R504; it was batches of 16 MB or 100 files). A batch (one file) whose request fails (no answer, or a server error) is retried twice; a refusal is not retried. A batch that fails does not stop the others. Names already taken are collected and asked about once (Skip / Keep Both / Replace). A progress bar shows the run and Cancel stops it. The run ends with what happened to every file (uploaded, replaced, kept both under which name, skipped, failed and why, cancelled) whenever anything other than a plain upload happened, with "Retry Failed" to send only those again; "Last Upload Result" in the Tools menu shows it again. The screen is kept awake during an upload where the browser allows it. *(ui_smoke; not tried on a real phone)*

- **R477** Restoring or purging one trash item reads only that item's slot (deep dive 2026-11-24). The id (already held to `^[0-9]{14}-[0-9a-f]{8}$`) names its slot, so `trash/<id>/meta.json` is read directly. Finding it by reading every `meta.json` in the trash made Undo or Restore of a big delete quadratic, since the page sends one request per item: with 3,000 items in the trash a restore took 92 ms, about 4.6 minutes for all of them, and now takes 0.7 ms. An id that is not found falls back to the full listing, which still adopts a legacy per-folder trash. Tests: `python-final:tests/test_deep_dive_2026_11_24.py`.

## 18. Disk Report

Tests are in `tests/disk_report.py` (the Rust binary on a scratch tree) and the `report_tests` cargo test.

- **R481** Tools > Disk Report… shows the free space of the disk that holds the open folder, then where the space under that folder goes: its biggest folders, the biggest folders further down, and the biggest files (1 MB or more), each row opening its folder. Every folder below is counted, hidden (dot) folders and folders in `PCMANFM_SCAN_EXCLUDE` included; the app's trash, denied names and other disks mounted below are not. Sizes are space taken on disk, so a sparse file counts for what it uses. Secret files count in the totals but are not named. The walk has its own budget (`PCMANFM_REPORT_ENTRIES` 5,000,000 entries, `PCMANFM_REPORT_SECONDS` 120) and a report cut short says so. Folders the app may not open (owned by root, for example) are listed as not counted, never left out silently. *(requested 2026-11-26)*
- **R496** The Disk Report never shows stray text: absent notes (cut short, other disks, unreadable folders) are left out, not printed as "null". It also says what share of the disk the open folder takes (and flags a disk 90 % or more full), gives each row its share of the measured folder next to its size, and says when the folder is empty. *(requested 2026-11-27)*
