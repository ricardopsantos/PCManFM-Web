# Contributing

Small, focused changes are easiest to review.

1. `cargo build --release`, and for the repo checks `python3 -m venv .venv && .venv/bin/pip install -r requirements-dev.txt`
2. Change the code, and add or extend a test: a Rust test beside the code in `src/` for the server (`test_app()` in
   `src/review_tests.rs` gives you a throwaway allowlist and the real router), a pytest file in `tests/` for the page
   and the repo, or a check in `tests/ui_smoke.py` for behaviour in the browser.
3. `cargo test --release` and `.venv/bin/python -m pytest -q` must pass.

House rules: keep the single-binary backend and the no-build frontend; comments say why, not what; every operation on
an image keeps its metadata and never overwrites the original; anything optional must hide itself when its dependency
is missing (see `FEATURE_NAMES` and the health list in `src/api/pages.rs`).
