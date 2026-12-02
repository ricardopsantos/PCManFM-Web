# PCManFM-Web — Requirements: Security and deployment

The allowlist boundary, denylist, request guards, and how each host is deployed.
Part of the index in [`../REQUIREMENTS.md`](../REQUIREMENTS.md); numbers are shared across all files.

## 1. Security boundary

- **R1** Only paths that resolve inside an allowlisted folder are reachable. Relative paths, `..` traversal and sibling folders sharing a name prefix are refused.
- **R2** A symlink never widens access: reading, listing or searching through a link whose target is outside the allowlist is refused. Delete, rename and move act on the link itself, never on its target.
- **R3** Each allowlist entry carries independent `read`, `write` and `delete` permissions, enforced server-side on every request. Moving a file out of a folder needs `delete` there and `write` at the destination.
- **R4** Where entries nest, the deepest entry's permissions win. A folder operation that needs `delete` is refused if any nested entry below it lacks `delete`.
- **R5** An allowlisted root itself cannot be deleted, renamed or moved through the app.
- **R6** Denylisted names (`.ssh`, `.env`, `*.env`, `*.pem`, `*.key`, `*.token`, `credentials*`, `auth.json`, `keyrings`, `vaultwarden`, `kuma.db*`, `*_history`, …; the full list is `DEFAULT_DENY_GLOBS`) are hidden from listings and searches and refused for read and write. An empty `PCMANFM_DENY_GLOBS` does not disable the denylist unless `PCMANFM_DENY_DISABLED=1` is also set.
- **R7** A file or folder name supplied by the client can never contain a path separator, be `.`/`..`, or be empty.
- **R8** A mutating request arriving cross-site (`Sec-Fetch-Site`) or from another origin (`Origin`) is refused.
- **R9** Files served by `/api/raw` carry a sandboxing Content-Security-Policy and `nosniff`, so a user's HTML or SVG cannot script the app.
- **R26** A request whose `Host` header is not `localhost`, `127.0.0.1` or listed in `PCMANFM_ALLOWED_HOSTS` is refused (DNS-rebinding guard).


## 6. Deployment

- **R32** A deployment publishes the container on loopback only, sets `no-new-privileges`, pins its base image by digest, and is reached through a reverse proxy that authenticates the user before proxying. *(tests/test_deploy_config.py)*
- **R33** Deployment-specific (one of the maintainer's own hosts); the text is kept with the private deploy files.


## 12. Whole-home deployment

- **R89** The path something is about to be created at must itself be writable: create, mkdir, rename, move, copy, duplicate, upload, extract, compress, decrypt, restore and rename-by-date are refused (403) when the deepest allowlist entry covering the new path denies `write`, or when a folder landing there would bring content under an entry that denies it. So a read-only entry that does not exist on disk yet cannot be created from its writable parent. *(python-final:tests/test_write_targets.py)*
- **R90** Deployment-specific (one of the maintainer's own hosts); the text is kept with the private deploy files.


- **R469** The main page's CSP has no `script-src 'unsafe-inline'` (card `20261112-185835`, PCManFM-Web comment 10, 2026-11-13). The page's one inline script gets a per-request nonce (`<script nonce="...">`, `script-src 'self' 'nonce-...'`), so an HTML injection cannot run script. The page is sent with `Cache-Control: no-cache`. Test: `python-final:tests/test_deep_dive_2026_11_13.py`.
- **R470** Redact secrets (card `20261114-190024`, 2026-11-14). A Preferences switch, kept server-side in `state/redact.json` (`{"on": bool}`, default **on**, per machine; `GET/PUT /api/redact`). While on, for secret files (`/etc/environment`, anything under `.config/`, `.env`/`*.env`, names containing token, secret, credential or passw): the viewer gets keys but `********` for values and private-key blocks are replaced; raw/download, archive listing, copy and save (so also the extension write) are refused with 403; content search skips them. Key material (`.ssh`, `id_*`, `*.pem`, `*.key`, `*.ppk`, `*.p12`, `*.pfx`, `*.kdbx`) is denied like the denylist: not listed, not readable. Masking happens before any byte leaves the server, never in the browser. Tests: `python-final:tests/test_redact_secrets.py`.
- **R471** The SQLite preview is blocked for secret files while Redact secrets is on (it returned every row of browser login and cookie databases that `/api/raw` refused). A redacted file opens read-only in the editor, with a note, instead of an editable box whose save is refused. *(python-final:tests/test_redact_secrets.py)*
- **R473** Redaction holds for any byte window (deep dive 2026-11-24). `/api/read` with a `start` inside a secret file judged the cut-off first line on its own, so `start` just past the `=` of `API_KEY=value` (the log viewer's follow asks for `start=end`, usually mid-line) returned the value, and a window opening inside a private key block returned the key. Now the text before the window is read: the partial first line is shown as `********` when the whole line would be masked, and a window that opens inside a key block is masked to its END line. A secret file is not windowed past 32 MiB (413). Tests: `python-final:tests/test_redact_secrets.py`.
- **R474** A folder-limited editor token (R194) is checked against the path with symlinks followed, the same path the read and write act on (deep dive 2026-11-24). The check resolved only the parent, so a symlink inside the token's folder let `/api/ext/read` and `/api/ext/write` read and overwrite any allowlisted file outside it. Test: `python-final:tests/test_ext_grant.py`.
- **R475** Every text preview is redacted, not only `/api/read` (deep dive 2026-11-24). `read_text_file()`, which feeds `/api/highlight` (asked for on every code file the viewer opens), `/api/md-preview` and the file-view page, returned a secret file's values in full. It now masks them with the same `redact_text()`, so the colours still line up with the viewer's text. Previews that cannot be masked line by line refuse a secret file with 403: the HTML preview and the office previews (`/api/odf-preview`, `/api/anydoc-preview`; `passwords.xlsx` matched the secret names). Test: `python-final:tests/test_redact_secrets.py`.
- **R476** A secret file does not leave by another door while Redact secrets is on (deep dive 2026-11-24). `/api/copy` refused it, but Zip (download and save), Duplicate and Encrypt (whose `.crypt.tar` / `.tar.age` is not a secret name and downloads freely) took it raw. Picked on its own it is refused with 403; inside a picked folder it is left out and counted in `left_out` / `X-Left-Out`, as denylisted names are. Folder copies leave it behind the same way, and `/api/thumb` refuses a secret image (it rendered up to 2048 px of `passwords.png`, which `/api/raw` refuses). Test: `python-final:tests/test_redact_secrets.py`.

- **R498** The root `docker-compose.yml` caps the container's memory (`PCMANFM_MEM_LIMIT`, 3g) and sets
  `no-new-privileges`, as the host compose files do. *(tests/test_deploy_config.py)*
