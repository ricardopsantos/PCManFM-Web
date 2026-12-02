# summary: the page-side checks of the Python edition's test_fixes.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_r142_the_page_shows_a_capture_sorted_folder_before_the_dates_arrive():
    assert re.search(r"if \(prefs\.sort === 'capture'\) ensureCapture\(t, path\)\.then\(", PAGE)
    assert "await ensureCapture(t, path)" not in PAGE

def test_r155_phone_buttons_and_rows_are_44px():
    media = PAGE[PAGE.index("@media (max-width:768px){\n  #sidebtn,#selbtn{display:flex}"):PAGE.index("</style>")]
    for sel in (".tb{min-width:44px;min-height:44px", "#menubar button{min-height:44px", ".si{min-height:44px", ".df .btn{min-height:44px"):
        assert sel in media, sel

def test_r157_quick_open_numbers_its_requests_and_drops_the_old_one():
    assert "sid, seq: mine" in PAGE and "aborter.abort()" in PAGE

def test_r160_the_page_runs_bulk_actions_as_a_batch_with_progress():
    for fn in ("async function remove(", "async function restore(", "async function purge(", "async function rotate("):
        body = PAGE[PAGE.index(fn):PAGE.index(fn) + 900]
        assert "runBatch(" in body, fn
    assert 'id="opbar"' in PAGE and 'id="op-x"' in PAGE
