# PCManFM-Web — Requirements: Previews, viewers and sharing

Markdown/code/office/HEIC/video previews, archives, encryption, links, the viewer and inspection tools.
Part of the index in [`../REQUIREMENTS.md`](../REQUIREMENTS.md); numbers are shared across all files.

## 8. Previews (phase 2)

- **R54** A Markdown file renders as HTML (headings, tables, fenced code) in a document served with a `sandbox` policy that has no `allow-scripts` and no `allow-same-origin`. *(tests/test_previews.py)*
- **R55** In a rendered document, relative images load through `/api/raw`, relative links open the target's viewer page in a new tab, and web links open in a new tab. A link that resolves outside the allowlist, or uses a scheme other than http, https, mailto or an image `data:` URL, is neutralised. *(tests/test_previews.py)*
- **R56** An HTML file can be previewed with the same sandbox. Previews refuse files over `PCMANFM_MAX_PREVIEW_BYTES` (413) and follow the allowlist like any read. *(tests/test_previews.py)*
- **R57** `/api/highlight` returns `{language, lines}` where joining the text of `lines[i]` gives line `i` of the file exactly. If the highlighter's output would not line up, it returns no highlighting instead. *(tests/test_previews.py)*
- **R58** `/api/file-view` is a standalone page for one file with its name, size, Download and "Show in folder". The page contains no script, its policy has no `script-src`, and file names and contents are HTML-escaped. *(tests/test_previews.py)*
- **R59** The viewer page embeds images, video, audio, PDF, Markdown, HTML and text (highlighted, with line numbers); other types get 400. *(tests/test_previews.py)*
- **R60** Opening a Markdown or HTML file shows the rendered preview, with Edit, Open in Tab and Download. Text files offer "View with Syntax Highlighting". *(ui_smoke)*
- **R61** A file can be bookmarked, like a folder (R124; until 0.12.0 this was "pinned to the side pane"): it sits in the side pane and opens with one click. *(ui_smoke)*
- **R62** "Find by Date" lists files modified between two dates (since 0.13 the page defaults to the date taken instead, R126), optionally only inside the current folder, as a folder view. *(ui_smoke)*


## 9. Encryption, more archives, converted previews (phase 3)

Tests are in `tests/test_phase3.py`. Those that need `unar`, LibreOffice or ffmpeg skip where the tool is missing and all run inside the container image.

- **R63** Encrypt and decrypt are done by the Drop2Vault service at `PCMANFM_DROP2VAULT_URL`. With no URL set both answer 501, `/api/version` reports `features.encrypt: false`, and the menu entries are greyed out with the reason.
- **R64** Encrypting a file, a folder or a selection saves `<name>.crypt.tar` beside the source (a folder's result sits next to the folder, not inside it). It needs `read` on the source and `write` on the destination, never overwrites (409), and leaves denylisted and unreadable files out.
- **R65** Decrypting a `.crypt.tar` restores the file beside it, or a real folder when the service returns a folder. It never overwrites (409).
- **R66** A failing or unreachable encryption service gives 502 with its message and leaves no partial output or temp file. A decrypted folder cannot write outside its own new folder.
- **R67** RAR and 7z archives extract through `unar` into a private staging folder; only regular files are then moved into place through the same checks as zip members (no overwrite, size and entry limits, writable destination). Without `unar` the answer is 501.
- **R68** RAR/7z archives that contain links or are password-protected are refused, with nothing extracted.
- **R69** An office document (ODF, Word, Excel, PowerPoint, RTF) previews as a PDF converted by headless LibreOffice, and as text converted in-process. Both are cached per file version; the original is never modified.
- **R70** A failed or timed-out conversion releases its concurrency slot and removes its temp files. At most `PCMANFM_CONVERT_WORKERS` (default 2) converters run at once; further requests get 503.
- **R71** A HEIC/HEIF image is viewed and thumbnailed as JPEG; Download returns the original bytes.
- **R72** A video browsers cannot play (HEVC, 10-bit H.264, AVI/MPEG/WMV/FLV/3GP containers) is served for viewing as 8-bit H.264 MP4 at most 1280px wide, with range requests working; a playable video is served untouched; Download always returns the original. Videos get poster-frame thumbnails.
- **R73** Office documents open in a preview dialog: page view (PDF) on desktop, text view on phones, with a button to switch. Encrypted files show a lock icon and decrypt on open. The media player says when a video is being converted. *(ui_smoke, except the player message)*


## 10. Links, sharing and the viewer (phase 4)

- **R74** The address bar always names what is open: `?path=<folder>`, plus `&file=<path>` while exactly one file is selected or shown in a viewer. Selecting rewrites the current history entry; what adds one is R105. Opening `?path=…&file=…` opens the folder and that file's viewer; `&select=<name>` only highlights the file; an old `#/folder` link still opens its folder; a link outside the allowlist opens the normal start. *(ui_smoke)*
- **R75** "Copy Link" (Edit menu, context menu, and "Link" in every viewer) copies the link of each selected item, or of the open folder when nothing is selected. Where the clipboard is unavailable the link is shown to copy by hand. *(ui_smoke)*
- **R76** "Share" is offered only where the browser has a share sheet, and only for files. Up to 100 MB in total goes as the files themselves; anything larger, or a browser that cannot share files, shares the link and says it only opens on this network. Closing the share sheet is not an error. *(ui_smoke)*
- **R77** Every file viewer has Previous / Next (also J / K, and the arrow keys on images) that step through all the files of the folder a viewer can show, in the order on screen, with one viewer open at a time; the selection and the address bar follow. A binary file gets a viewer saying it cannot be shown, not a dead end. An editor with unsaved changes asks first. *(ui_smoke)*
- **R78** "Delete" in a viewer (only where the folder grants `delete`) moves the file to the trash and shows the file that followed it. *(ui_smoke)*
- **R79** The viewer page (`/api/file-view`) has Previous / Next links to the neighbouring files that have a viewer page (natural name order, dot files left out, no wrap-around) and, where `delete` is granted, a Delete button. Delete is a same-origin form post that always goes to the trash and then shows the next file, or the folder when none is left. The page still has no script (R58). *(tests/test_phase4.py)*
- **R80** `/api/meta` returns `capture` for photos and videos: the capture date (EXIF `DateTimeOriginal`, or the video's creation tag) and the GPS position when the file carries them, `{}` when it does not. Reading them never changes the file. Viewers show it as "Capture date: …" with the position as a map link. *(tests/test_phase4.py, ui_smoke)*


## 16. Looking inside things (phase 9)

Tests are in `tests/test_phase9.py` and the `phase9` checks of `tests/ui_smoke.py`.

- **R106** `/api/archive` lists what an archive holds without extracting it: each entry's name, size and whether it is a folder, the total count and the unpacked size. Zip is read from its index, tar (plain, gzip, bzip2, xz) from its headers, RAR and 7z through `lsar`; no member is ever unpacked. A bare `.gz`/`.bz2`/`.xz` is named but not inflated, so its size is not reported. At most `PCMANFM_MAX_ARCHIVE_LIST` (2000) entries are returned and a cut listing says so; a compressed tar that cannot be read through in 15 s is reported as partial. A file that is not a readable archive is a 415. Opening an archive in the page shows this list, with Extract Here where the folder grants `write`. `/api/meta` carries the count and unpacked size for zip, plain tar, RAR and 7z.
- **R107** `/api/usage?children=1` sizes each immediate child of a folder (a subfolder as one number), biggest first, with a grand total. Every child has its own entry budget and every child is listed: one cut short carries `partial` and the size reached, shown as `≥`. Denied names and entries without `read` are left out. "Contents by Size" (Tools menu, a folder's context menu) shows a loading line until the answer arrives, then the biggest 100 rows with a button for the next 500; clicking a folder opens it.
- **R108** `/api/meta` returns every EXIF tag of an image (main table, camera settings and GPS) as text, the commonly wanted ones first and the rest by name: rationals as numbers, exposure as a fraction, GPS as degrees, minutes and seconds, binary as `<N bytes>`. For a video it returns duration, frame size as displayed (a rotated recording is not reported sideways), video and audio codec, frame rate and bit rate; for a Live Photo also its video's name, size and details. Reading never changes the file; a damaged file or a missing `ffprobe` gives fewer details, not an error. Properties shows all of it.
- **R109** "By Creation Date" sorts by the time the file landed in its folder (the inode change time: Linux keeps no true creation time), and Detailed List view then shows that date in a "Created" column. "Recently Created" lists files by the same date (`/api/recent?field=ctime`); "Recently Modified" is unchanged.

- **R464** With no Drop2Vault service configured or answering, Encrypt and Decrypt fall back to a local age passphrase file `<name>.tar.age` (pyrage, no key kept on the server). The page asks for the passphrase (8+ characters, typed twice to encrypt); a wrong passphrase gives 403 and leaves nothing behind; decrypting unpacks into a new folder and never overwrites. `/api/version` reports `encrypt_mode` (`vault`, `age` or null). Size is capped by `PCMANFM_MAX_AGE_MB` (256) because pyrage works in memory (owner, 2026-11-06: "use age as the fallback ... passphrase prompt"). Test: `tests/test_age_fallback.py`.
