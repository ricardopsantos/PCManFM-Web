# PCManFM-Web configuration

The full detail behind the short table in the [README](../README.md). Everything is an environment variable and all of
them are optional. Feature switches (Encrypt, office previews and so on) are not here: they live in
`config/features.yml`, see [EXTENSIONS.md](EXTENSIONS.md).

## Allowlist

`config/folders.json` (not in git) lists the reachable folders:

```json
{ "path": "/home/you/Documents", "label": "Documents", "read": true, "write": true, "delete": true }
```

- `read`: browse, preview, download.
- `write`: upload, create, edit, rename, receive moved or copied items.
- `delete`: move to trash, delete.
- `move`: move out of the folder (Move to…, Cut, drag). Optional; it defaults to `delete`, so set it alone to let
  things leave a folder that keeps `delete` off.

The deepest matching entry wins. The app never writes this file. The first
entry is shown as the home folder.

## Environment variables

Sizes ending in `_MB` are mebibytes, `_BYTES` bytes, `_SECONDS` seconds. The server is one process, so every "at
once" limit is for the whole server.

### Where things are

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_CONFIG` | `config/folders.json` | Allowlist file |
| `PCMANFM_STATE` | `state/` | Bookmarks, caches, locks, the trash (unless `PCMANFM_TRASH_DIR`) and the refusal log |
| `PCMANFM_FRONTEND_DIR` | the clone the binary was built from | Where `index.html`, `icons/` and `config/features.yml` are |
| `PCMANFM_FEATURES` | `config/features.yml` | The feature switches file ([EXTENSIONS.md](EXTENSIONS.md)) |
| `PCMANFM_HOST` / `PCMANFM_PORT` | `127.0.0.1` / `9530` | Address and port the server listens on |
| `PCMANFM_ALLOWED_HOSTS` | empty | Extra hostnames accepted in the `Host` header (the name the reverse proxy serves it under) |
| `PCMANFM_TRASH_DAYS` | `30` | Trash retention |
| `PCMANFM_TRASH_DIR` | the state folder | Folder that holds the trash. Set it to the state folder as seen through the same mount as the browsed folders and deleting is a rename; otherwise it is a copy across mounts |
| `PCMANFM_DENY_LOG` / `PCMANFM_MAX_LOG_MB` | `state/logs/denied.log` / `16` | Where refused requests are logged for fail2ban; past the size it is renamed to `.1` (one older copy kept) |
| `PCMANFM_SWEEP_HOURS` | `6` | How often the preview caches are pruned by age and size (0 = never); spool leftovers and expired trash are cleared hourly regardless (R148, R490) |
| `PCMANFM_TOOL_MEMORY_MB` | 8192 + 512 per core | Address space one preview converter may use (0 = no limit) (R497) |
| `PCMANFM_TOOL_NETWORK` | unset | `1` lets the converters keep network access; by default they get none where the machine allows it; Docker's default profile does not, so in a container they keep it (R497) |

### What is hidden

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_DENY_GLOBS` | built-in list | Comma-separated names never shown or served. A blank value keeps the built-in list |
| `PCMANFM_DENY_DISABLED` | unset | `1` together with a blank `PCMANFM_DENY_GLOBS` turns the denylist off (two deliberate signals) |
| `PCMANFM_SCAN_EXCLUDE` | empty | Comma-separated folders (absolute paths, or bare names matched anywhere) that Search, Recent and Find by Date skip; they stay browsable |

### Scans and searches

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_MAX_WALK_ENTRIES` / `PCMANFM_MAX_WALK_SECONDS` | `50000` / `8` | Scan budget: entries per allowlist root, and seconds for the whole scan |
| `PCMANFM_MAX_RESULTS` | `500` | Most results a search, Recent or Find by Date returns |
| `PCMANFM_INDEX_SECONDS` | `60` | How long a scan's index is reused by the next Recent or Find by Date (0 = never) |
| `PCMANFM_MAX_SEARCH_FILE_BYTES` / `PCMANFM_MAX_SEARCH_TOTAL_BYTES` | 4 MiB / 1 GiB | Content search: largest file read, and bytes read in one search |
| `PCMANFM_MAX_FIND_RESULTS` / `PCMANFM_MAX_FIND_SECONDS` / `PCMANFM_MAX_FIND_ENTRIES` | `5000` / `60` / `500000` | Find Files (Advanced): results, time and entries looked at |
| `PCMANFM_MAX_FIND_FILE_BYTES` / `PCMANFM_MAX_FIND_TOTAL_BYTES` | 32 MiB / 4 GiB | Find Files (Advanced) content filter: largest file read, and bytes read in one search |
| `PCMANFM_MAX_DUP_SECONDS` | `60` | Longest a Find Duplicates scan runs |
| `PCMANFM_MAX_FOLDER_TYPES_ENTRIES` | `20000` | Entries looked at inside each subfolder when the file-type filter asks what it holds |
| `PCMANFM_REPORT_ENTRIES` / `PCMANFM_REPORT_SECONDS` | `5000000` / `120` | Disk Report: entries and time for one report |

### Sizes

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_MAX_LIST_ENTRIES` | `5000` | Most entries one folder listing returns |
| `PCMANFM_MAX_UPLOAD_MB` | `102400` | Largest single upload request (100 GB) |
| `PCMANFM_MAX_WRITE_BYTES` | 8 MiB | Largest text file the editor saves |
| `PCMANFM_MAX_PREVIEW_BYTES` | 2 MiB | Most of a file one text preview reads |
| `PCMANFM_HIGHLIGHT_MAX_KB` / `PCMANFM_RENDER_MAX_KB` | `256` / `512` | Larger files are shown as plain text instead of being coloured or rendered as Markdown |
| `PCMANFM_MAX_ZIP_MB` | `12288` | Largest folder or selection a zip will be made of (12 GB) |
| `PCMANFM_MAX_EXTRACT_MB` | `4096` | Largest total size an archive may unpack to |
| `PCMANFM_MAX_ARCHIVE_ENTRIES` | `100000` | Most files one zip, Compress or Encrypt will take |
| `PCMANFM_MAX_ARCHIVE_LIST` | `2000` | Most entries shown when looking inside an archive |
| `PCMANFM_MAX_CRYPT_MB` | `512` | Most Encrypt or Decrypt will take in one go; the work streams through spool files, so this bounds disk use (the older `PCMANFM_MAX_AGE_MB` is still read when this is unset) |
| `PCMANFM_MAX_CHECKSUM_MB` / `PCMANFM_CHECKSUM_SECONDS` | `8192` / `300` | Largest file, and longest time, for a SHA-256 checksum |
| `PCMANFM_MAX_ODF_MB` | `200` | Largest office document converted for preview |
| `PCMANFM_MAX_TRANSCODE_MB` | `500` | Largest video converted for preview |
| `PCMANFM_LIVE_VIDEO_MAX_MB` | `40` | Longest video that pairs with a photo as a Live Photo |

### Photo tools

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_MAX_CAPTURE_FILES` | `50000` | Most files a folder's capture dates are read for |
| `PCMANFM_CAPTURE_RETRY_SECONDS` / `PCMANFM_CAPTURE_SAVE_SECONDS` | `600` / `5` | How long a file whose date could not be read waits before it is tried again; how often the date cache is saved while it fills |
| `PCMANFM_MAX_RENAME_BY_DATE` | `2000` | Most files one Rename by Capture Date takes |
| `PCMANFM_MAX_CLEANUP_JUNK` | `5000` | Most items one Clean Up Junk lists |

### Load

| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_WORKERS` | `32` | Threads for filesystem work; requests queue beyond that |
| `PCMANFM_MAX_CONNECTIONS` / `PCMANFM_IDLE_SECONDS` | `512` / `330` | Open connections from other addresses, and how long one may stay idle (R494) |
| `PCMANFM_HEAVY_JOBS` / `PCMANFM_HEAVY_WAIT_SECONDS` | `3` / `2` | Long requests (checksum, duplicates, archives, copy, encrypt) running at once; another waits this long, then gets 503 "busy" |
| `PCMANFM_THUMB_WORKERS` / `PCMANFM_THUMB_WAIT_SECONDS` | `2` / `2.5` | Thumbnails made at once; how long a thumbnail request queues before it is sent away to ask again |
| `PCMANFM_DECODE_BUDGET_MB` / `PCMANFM_MAX_DECODE_MB` | `512` / `256` | Memory all image decodes share, and the most one may take (R493) |
| `PCMANFM_CONVERT_WORKERS` | `2` | LibreOffice / ffmpeg / unar processes at once |
| `PCMANFM_VIDEO_TIMEOUT` / `PCMANFM_ODF_TIMEOUT` / `PCMANFM_UNAR_TIMEOUT` | `300` / `90` / `600` | Seconds before a video conversion, an office conversion or an extraction is stopped |
| `PCMANFM_VIDEO_FAIL_SECONDS` | `600` | How long a video or poster that failed to convert is answered "failed" at once |

## Optional built-in login

For a deployment without a reverse proxy that signs people in. Off unless `PCMANFM_AUTH_FILE` is set.

    echo -n 'a long password' | pcmanfm-web hash-password      # prints $argon2id$...
    echo "alice:\$argon2id\$..." > /etc/pcmanfm/users              # one user:hash per line; # comments allowed

| Variable | Default | |
|---|---|---|
| `PCMANFM_AUTH_FILE` | unset (off) | the users file; set but unreadable or empty means nobody gets in |
| `PCMANFM_AUTH_SESSION_HOURS` | 12 | session length; sessions are in memory, a restart signs everyone out |
| `PCMANFM_AUTH_MAX_FAILURES` | 5 | failed logins per address in 15 minutes before it gets 429 |
| `PCMANFM_AUTH_SECURE_COOKIE` | 1 | set 0 only for plain-HTTP testing |

With it on, a client's own `Remote-User` header is dropped and replaced by the signed-in user. A failed login answers
403 and is written to the refusal log (action `login`, no password), so the existing fail2ban filter bans it.
Sign out with `POST /logout`.
