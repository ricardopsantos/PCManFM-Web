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


| Variable | Default | Meaning |
|---|---|---|
| `PCMANFM_CONFIG` | `config/folders.json` | Allowlist file |
| `PCMANFM_STATE` | `state/` | Bookmarks and thumbnail cache |
| `PCMANFM_HOST` / `PCMANFM_PORT` | `127.0.0.1` / `9530` | Dev server bind |
| `PCMANFM_ALLOWED_HOSTS` | empty | Extra hostnames accepted in the `Host` header (the name the reverse proxy serves it under) |
| `PCMANFM_TRASH_DAYS` | `30` | Trash retention |
| `PCMANFM_TRASH_DIR` | the state folder | Folder that holds the trash. Set it to the state folder as seen through the same mount as the browsed folders and deleting is a rename; otherwise it is a copy across mounts |
| `PCMANFM_DENY_GLOBS` | built-in list | Comma-separated names never shown or served |
| `PCMANFM_SCAN_EXCLUDE` | empty | Comma-separated folders (absolute paths, or bare names matched anywhere) that Search, Recent and Find by Date skip; they stay browsable |
| `PCMANFM_MAX_WALK_ENTRIES` / `PCMANFM_MAX_WALK_SECONDS` | `50000` / `8` | Scan budget: entries per allowlist root, and seconds for the whole scan |
| `PCMANFM_MAX_RESULTS` | `500` | Most results a search, Recent or Find by Date returns |
| `PCMANFM_MAX_LIST_ENTRIES` | `5000` | Most entries one folder listing returns |
| `PCMANFM_MAX_UPLOAD_MB` | `102400` | Largest single upload request (100 GB) |
| `PCMANFM_MAX_ZIP_MB` | `12288` | Largest folder or selection a zip will be made of (12 GB) |
| `PCMANFM_MAX_ENCRYPT_MB` | `512` | Most Encrypt or Decrypt will take in one go (the request is built in memory) |
| `PCMANFM_SWEEP_HOURS` | `6` | How often old cache files, stray temporary files and expired trash are cleared (0 = never) |
| `PCMANFM_HIGHLIGHT_MAX_KB` / `PCMANFM_RENDER_MAX_KB` | `256` / `512` | Larger files are shown as plain text instead of being coloured or rendered as Markdown |
| `PCMANFM_LIVE_VIDEO_MAX_MB` | `40` | Longest video that pairs with a photo as a Live Photo |
| `PCMANFM_THUMB_WAIT_SECONDS` | `2.5` | How long a thumbnail request queues before it is sent away to ask again |
| `PCMANFM_MAX_FOLDER_TYPES_ENTRIES` | `20000` | Entries looked at inside each subfolder when the file-type filter asks what it holds |
| `PCMANFM_MAX_EXTRACT_MB` | `4096` | Largest total size an archive may unpack to |
| `PCMANFM_MAX_ARCHIVE_ENTRIES` | `100000` | Most files one zip, Compress or Encrypt will take |
| `PCMANFM_HEAVY_JOBS` / `PCMANFM_HEAVY_WAIT_SECONDS` | `3` / `2` | Long requests (checksum, duplicates, archives, copy, encrypt) running at once per worker; another waits this long, then gets 503 "busy" |
| `PCMANFM_MAX_ARCHIVE_LIST` | `2000` | Most entries shown when looking inside an archive |
| `PCMANFM_THUMB_WORKERS` | `2` | Thumbnails generated at once per worker process |
| `PCMANFM_CONVERT_WORKERS` | `2` | LibreOffice / ffmpeg / unar processes at once per worker process |
| `PCMANFM_MAX_ODF_MB` | `200` | Largest office document converted for preview |
| `PCMANFM_MAX_TRANSCODE_MB` | `500` | Largest video converted for preview |
| `PCMANFM_DENY_LOG` | `state/logs/denied.log` | Where refused requests are logged for fail2ban |
| `PCMANFM_MAX_AGE_MB` | 256 | largest selection Encrypt will take in one go |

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
