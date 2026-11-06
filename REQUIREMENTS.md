# PCManFM-Web — Requirements

Testable behavioral rules, one per numbered entry. Numbers are global and never
renumbered or reused; code, tests and commits cite them. Each rule names the test
that holds it (a `tests/test_*.py` file, or a check in `tests/ui_smoke.py`).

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
| [`requirements/security-and-deployment.md`](requirements/security-and-deployment.md) | Security boundary, denylist, request guards, deployments. | 14 |
| [`requirements/platform.md`](requirements/platform.md) | Cross-cutting later-phase behaviour: install, feature switches, limits, logging, hooks, deep dives 3 and 4. | 141 |
| [`requirements/browsing-and-files.md`](requirements/browsing-and-files.md) | Listing, reading, search, file operations, trash, whole-home scale, phone moves and uploads. | 29 |
| [`requirements/interface-and-navigation.md`](requirements/interface-and-navigation.md) | Menus, toolbar, views, filter bar, Quick Open, path bar, emblems. | 15 |
| [`requirements/previews-and-viewers.md`](requirements/previews-and-viewers.md) | Previews, archives, encryption, links and sharing, the viewer, inspection tools. | 32 |
| [`requirements/photo-tools.md`](requirements/photo-tools.md) | Rotate, capture-date sort and rename, Live Photos, junk cleanup. | 8 |
| [`requirements/deep-dive-fixes.md`](requirements/deep-dive-fixes.md) | Bugs fixed by the 2026-10-12 review. | 20 |

## Number → file

- `security-and-deployment.md`: R1–R9, R26, R32–R33, R89–R90
- `platform.md`: R118–R247, R448–R463, R465–R468
- `browsing-and-files.md`: R10–R25, R97–R105, R110–R113
- `interface-and-navigation.md`: R27–R31, R91–R96, R114–R117
- `previews-and-viewers.md`: R54–R80, R106–R109, R464
- `photo-tools.md`: R81–R88
- `deep-dive-fixes.md`: R34–R53
