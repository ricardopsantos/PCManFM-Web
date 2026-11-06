# Contributing

Small, focused changes are easiest to review.

1. `python3 -m venv .venv && .venv/bin/pip install -r requirements-dev.txt`
2. Change the code, and add or extend a test in `tests/` (pytest; `conftest.py` gives you a throwaway allowlist and a
   Flask test client).
3. `.venv/bin/python -m pytest -q` must pass.

House rules: keep the single-file backend and the no-build frontend; comments say why, not what; every operation on
an image keeps its metadata and never overwrites the original; anything optional must hide itself when its dependency
is missing (see `features()` in `server.py`).
