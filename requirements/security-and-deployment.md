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

- **R89** The path something is about to be created at must itself be writable: create, mkdir, rename, move, copy, duplicate, upload, extract, compress, decrypt, restore and rename-by-date are refused (403) when the deepest allowlist entry covering the new path denies `write`, or when a folder landing there would bring content under an entry that denies it. So a read-only entry that does not exist on disk yet cannot be created from its writable parent. *(tests/test_write_targets.py)*
- **R90** Deployment-specific (one of the maintainer's own hosts); the text is kept with the private deploy files.

