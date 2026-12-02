# PCManFM-Web — Requirements

Testable behavioral rules, one per numbered entry. Numbers are global and never
renumbered or reused; code, tests and commits cite them. Each rule names the test
that holds it: a `tests/test_*.py` file, a check in `tests/ui_smoke.py`, or a Rust
test (`cargo test`, in `src/`).

**Citations of the Python edition.** A test written `python-final:tests/test_*.py`
was a pytest file of the Python edition. It was retired with the Python server in
2.0.0 and is kept at the git tag `python-final`. In 2.0 the server side of those
rules is held by `tests/compat.py` and `tests/compat_writes.py`, which run the Rust
binary and `python-final` on the same fixtures and compare every answer and the files
left on disk, and by `cargo test`. The checks that only read `index.html` are back
under their old file names in `tests/`, and a rule cites them plainly.

**Before adding one**, take the next number from the commit log, not from this
file: `git log --format=%s | grep -oE '^R[0-9]+' | sort -t R -k2 -n | tail -1`.

## Where each requirement lives

This file is the index. The rules are split by area into `requirements/`. A new
requirement takes the next free number and goes into the file whose area matches
its main behaviour; add its number to the list below so the index stays complete.

These files are public (R468). A rule about one of the maintainer's own hosts keeps a
one-line stub here; its text goes in the private deploy files, not shipped.

| File | Area | Entries |
|---|---|---|
| [`requirements/security-and-deployment.md`](requirements/security-and-deployment.md) | Security boundary, denylist, request guards, deployments. | 21 |
| [`requirements/platform.md`](requirements/platform.md) | Cross-cutting later-phase behaviour: install, feature switches, limits, logging, hooks, deep dives 3 and 4, the 2026-11-26 engineering review. | 160 |
| [`requirements/browsing-and-files.md`](requirements/browsing-and-files.md) | Listing, reading, search, file operations, trash, whole-home scale, phone moves and uploads, Disk Report. | 32 |
| [`requirements/interface-and-navigation.md`](requirements/interface-and-navigation.md) | Menus, toolbar, views, filter bar, Quick Open, path bar, emblems. | 15 |
| [`requirements/previews-and-viewers.md`](requirements/previews-and-viewers.md) | Previews, archives, encryption, links and sharing, the viewer, inspection tools. | 36 |
| [`requirements/photo-tools.md`](requirements/photo-tools.md) | Rotate, capture-date sort and rename, Live Photos, junk cleanup. | 8 |
| [`requirements/deep-dive-fixes.md`](requirements/deep-dive-fixes.md) | Bugs fixed by the 2026-10-12 review. | 20 |

## Number → file

- `security-and-deployment.md`: R1–R9, R26, R32–R33, R89–R90, R469–R471, R473–R476, R498
- `platform.md`: R118–R247, R448–R463, R465–R468, R479–R480, R484–R495, R497, R499–R506
- `browsing-and-files.md`: R10–R25, R97–R105, R110–R113, R477, R481, R496
- `interface-and-navigation.md`: R27–R31, R91–R96, R114–R117
- `previews-and-viewers.md`: R54–R80, R106–R109, R464, R472, R478, R482, R483
- `photo-tools.md`: R81–R88
- `deep-dive-fixes.md`: R34–R53

## Dev run script (2026-11-09)

- **buildAndRun.sh.** The repo root has `buildAndRun.sh`: it installs what is missing and runs the app from the repo in the foreground on the shared dev/test port **9700**, bound to 127.0.0.1. Port 9700 is reserved for tests and development on every machine and no deployed app may use it. It keeps its venv and dev data (a throw-away folder list and files) in `~/.cache/buildAndRun/<app>`, never live data and never the repo, refuses to start if the port is taken, and `stop` / `reset` / `--help` exist. Verified by starting the script and getting an HTTP answer on :9700.
