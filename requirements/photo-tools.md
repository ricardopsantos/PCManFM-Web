# PCManFM-Web — Requirements: Photo tools

Rotate, capture-date sort and rename, Live Photos, junk cleanup.
Part of the index in [`../REQUIREMENTS.md`](../REQUIREMENTS.md); numbers are shared across all files.

## 11. Photo tools (phase 5)

Tests are in `tests/test_phase5.py`. Those that need `exiftool` skip where it is missing and all run inside the container image.

- **R81** Rotate left / right turns a JPEG or TIFF by a quarter turn without re-encoding it: only the EXIF orientation is changed, on a copy that replaces the original after its decoded pixels are checked to be identical. Every other tag is kept. PNG, WebP and HEIC are handled by R98; any other format is refused (415) and left byte-for-byte unchanged. Without `exiftool` the answer is 501 and `/api/version` reports `features.exif: false`. Needs `write`. No temp copy is left behind.
- **R82** `/api/capture-dates` returns the capture date of each photo and video in a folder that carries one of its own, read in one pass and remembered per file (name, modification time, size) so only new or changed files are read again. "By Capture Date" sorts by it; a file without one sorts by its modification time. *(also ui_smoke)*
- **R83** `/api/set-capture-date` writes the capture date into the file (photos: EXIF dates and offset; MOV/MP4: QuickTime dates) at the UTC offset the caller states, and sets the file's modification time to that moment. The picture's pixels are checked to be unchanged. Writing the same value twice changes nothing. A bad date or offset is a 400; a file that is not a photo or video is a 415. The page sends the offset in force on the date typed. *(also ui_smoke)*
- **R84** `/api/rename-by-date` proposes `YYYY-MM-DD--<name>` from each file's own capture date and renames only with `apply`. An existing date prefix is replaced, not stacked; a file already named by its date, without a capture date, that is not a photo or video, or whose new name is taken, is skipped with the reason. A Live Photo's video is renamed with its still. Needs `write`. The page always shows the preview first. *(also ui_smoke)*
- **R85** An applied rename by date can be undone (`/api/rename-undo`, listed by `/api/rename-batches`) for as long as the trash keeps items. Every move back is checked again; what cannot go back is named and stays on offer, and a fully undone rename is not offered again.
- **R86** A photo (`.jpg`, `.jpeg`, `.heic`, `.heif`) with a same-name `.mov` beside it is a Live Photo: `/api/list` returns one entry marked `live_photo` and leaves the video out (it is still listed for `type=mov`). One video belongs to one photo. The page shows a LIVE badge, plays the video from the viewer, and trashes, deletes, moves, copies, renames and zips the video together with its photo. *(also ui_smoke)*
- **R87** The viewer page offers Rotate left / right for a rotatable image where `write` is granted, as same-origin form posts that return to the page. Still no script (R58).
- **R88** `/api/cleanup-junk` lists the Mac/Windows droppings under a folder (`.DS_Store`, `._*`, `Thumbs.db`, `ehthumbs.db`, `desktop.ini`, `.localized`, `.apdisk`, `Icon\r`, and the folders `__MACOSX`, `.Spotlight-V100`, `.Trashes`, `.fseventsd`, `.TemporaryItems`, `.DocumentRevisions-V100`), matched by exact name, and with `apply` moves them to the trash, deepest first, a junk folder as one item. Needs `delete`; items under an entry without `delete` are left. Junk without a leading dot hides with the dot files; the page's name table matches the server's. *(also ui_smoke)*

