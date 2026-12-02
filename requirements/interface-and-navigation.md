# PCManFM-Web — Requirements: Interface and navigation

Menus, toolbar, views, filter, install, Quick Open, path bar and emblems.
Part of the index in [`../REQUIREMENTS.md`](../REQUIREMENTS.md); numbers are shared across all files.

## 5. Interface

- **R27** The window follows PCManFM's layout: menu bar (File, Edit, View, Sort, Bookmarks, Go, Tools, Help), toolbar with location entry, optional tabs, side pane (Places or Directory Tree), folder view (Icon, Thumbnail, Compact, Detailed List) and status bar with item count, hidden count and free space. *(ui_smoke)*
- **R28** Hidden (dot) files are not shown unless "Show Hidden" is on; folders sort before files unless turned off. *(ui_smoke)*
- **R29** Actions the current folder's permissions do not allow are disabled in menus. *(ui_smoke)*
- **R30** The interface works at phone width (≤768px) and desktop width: no horizontal page scroll, the side pane becomes a drawer, menus and dialogs stay inside the viewport, list sizes are not clipped. Every UI change is checked at both widths. *(ui_smoke)*
- **R31** On touch devices a long press opens the context menu and a selection-mode toggle allows multi-select. *(not automated)*


## 13. More viewers, filter and install (phase 6)

- **R91** A `.csv` or `.tsv` file opens as a table: the first row is the header, quoted cells keep their commas, quotes and line breaks, and the separator (comma, semicolon or tab) is taken from the first line. At most 2000 rows are drawn and the header says so. Edit opens the text editor. *(ui_smoke)*
- **R92** A `.vcf` file opens as contact cards (name, organisation, phones, emails, addresses, web, birthday, note, photo), one per contact, with phone and email as links. Folded lines, quoted-printable values and vCard 2.1 type flags are understood. *(ui_smoke)*
- **R93** `/api/read` accepts `start` and `max` (a byte window) and `tail=1` (the last `max` bytes), returns the window's `start` and `end`, and with `lines=1` begins a window on a whole line. A `.log` file opens in a log viewer built on it: the end of the file first, Earlier loads the window before without losing or repeating a line, Follow appends what is written every two seconds (joining a line written in two parts, and starting over if the file was rotated), and a filter shows only matching lines (text, or `/regex/`). *(python-final:tests/test_phase6.py, ui_smoke)*
- **R94** The filter bar (toolbar button, View menu, Ctrl+F) narrows the open folder as you type, by name (substring, or `*`/`?` pattern) and by kind; the status bar says how many items it hides; it is cleared by leaving the folder or closing the bar. *(ui_smoke)*
- **R95** `/api/version` returns a `build` stamp that changes whenever the page or server code does. A page left open across a redeploy notices (when it becomes visible again, and every ten minutes) and offers Reload. *(python-final:tests/test_phase6.py, ui_smoke)*
- **R96** The app can be added to a phone's home screen: `/manifest.json` (fetched with credentials, since the login proxy is in front) and PNG icons under `/icons/`, of which only the four known files are served. *(python-final:tests/test_phase6.py)*


## 18. Navigation (phase 11)

All four are held by the `phase11` checks of `tests/ui_smoke.py`, at desktop and phone width.

- **R114** Quick Open (Ctrl+K, Go menu) lists the bookmarks, the pinned files and the places at once. Typing narrows them, and from two letters on also searches every reachable folder and file by name: folders first, then names that begin with what was typed, then the shallowest. Only the answer to what is typed now is shown. Up / Down move the highlight, Enter opens it: a folder as a folder, a file in its folder with its viewer.
- **R115** The path bar can be buttons instead of the location entry (View menu; the default on touch screens): one button per folder from the place down, the current one marked and scrolled into view, each a click away. The pencil button, or Ctrl+L, swaps in the location entry for one edit; Enter, Escape or leaving it brings the buttons back. The bar never widens the toolbar.
- **R116** A folder carries an emblem where its permissions stop short of its surroundings: a lock where nothing can be written, a shield where things can be added but not deleted or moved out. It is drawn on a place, and on a folder stricter than the folder being looked at, not on every folder of a read-only tree. The emblem says what it means on hover.
- **R117** Two preferences: "Start videos and audio as soon as they open" (on by default) and "Play a Live Photo by itself after a moment" (off by default; plays once, about a second after the photo is shown, and not if another file was stepped to meanwhile).

