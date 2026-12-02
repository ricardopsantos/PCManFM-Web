# summary: the page-side checks of the Python edition's test_phase12.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_r119_the_hooks_exist_are_executable_and_fail_closed():
    if not (ROOT / ".githooks").is_dir():          # the hooks are not published
        pytest.skip("work repository only")
    for name in ("pre-commit", "pre-push"):
        hook = ROOT / ".githooks" / name
        text = hook.read_text()
        assert hook.stat().st_mode & stat.S_IXUSR, f"{name} is not executable"
        assert "-m pytest" in text and "exit 1" in text and "set -e" in text
        assert "cargo test" in text                                         # 2.0: the backend suite is Rust
        assert "core.hooksPath .githooks" in text                           # each hook says how to switch it on
    assert "tests/ui_smoke.py" in (ROOT / ".githooks" / "pre-push").read_text()
