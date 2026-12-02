# summary: the page-side checks of the Python edition's test_phase8.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_r104_every_request_the_page_makes_carries_a_timeout():
    script = PAGE.split("<script>")[-1]
    calls = [line for line in script.splitlines() if re.search(r"\bfetch\(", line)]
    assert len(calls) == 7 and all("signal" in line or "init" in line for line in calls)
    assert "init.signal = limit.signal" in script
    assert "x.abort()" in script and "UPLOAD_STALL" in script
