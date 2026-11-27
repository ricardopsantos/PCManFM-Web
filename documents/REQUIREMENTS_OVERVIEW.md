# PCManFM-Web requirements overview

PCManFM-Web is a web version of the PCManFM file manager: light, simple, and built to run on a Raspberry Pi and other
small Linux machines. Since 2.0 it is one Rust binary: it builds with `cargo` on Linux, and any browser can use it.

This page is a short map of the requirement groups. Each rule is testable and has a test named after its number in
`tests/`; the history is in [CHANGELOG_TECHNICAL.md](CHANGELOG_TECHNICAL.md) and the shape of the code in
[ARCHITECTURE.md](ARCHITECTURE.md).

| Group | What it guarantees |
|---|---|
| Security boundary | Only allowlisted folders exist; per-folder `read` / `write` / `delete` / `move`; a secrets denylist; `Host` and cross-site guards; sandboxed raw files; refusals logged for fail2ban; no login of its own, so loopback by default |
| Browsing and reading | Four views, sorting, tabs, windowed drawing for huge folders, scan budgets and timeouts, previews with size caps |
| File operations | Upload with retries and conflict choices, copy / move / rename / duplicate, zip streaming, safe extraction limits (size, entry count, path traversal) |
| Trash | Delete goes to trash first, restore, retention, purge, trash on the same mount so deleting is a rename |
| Interface | PCManFM layout, light and dark, keyboard shortcuts, a layout that works fully on a phone, nothing that waits without a progress bar and a Stop |
| Photos | Metadata is never lost, originals are never destroyed, orientation is applied exactly once, capture-date tools with undo |
| Search | Name, content, advanced filters, duplicates, by date, recent; saved searches |
| Optional features | Switched in `features.yml`, hidden when their dependency is missing or down, health re-checked in the background |
| Deployment | Container image with the converters, a compose template, loopback-only port, state kept outside the image |
| Release | A single-commit public export that fails on personal data, a one-line installer, a release playbook |

## Rules that never bend

- A path outside the allowlist is never read, written, listed or revealed to exist.
- Optional means optional: a missing program turns a feature off, it never breaks the app.
- Image and video operations keep metadata and keep the original recoverable.
- Heavy work is bounded so a Raspberry Pi stays responsive.
