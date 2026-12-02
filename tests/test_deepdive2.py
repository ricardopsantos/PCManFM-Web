# summary: the page-side checks of the Python edition's test_deepdive2.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_r213_long_jobs_wait_an_hour():
    assert "LONG_TIMEOUT = 60 * 60000" in PAGE

def test_r214_rename_refetches_bookmarks():
    body = PAGE.split("async function rename()")[1].split("const leftOutNote")[0]
    assert "api('GET', '/api/favorites')" in body and "favorites.filter" not in body

def test_r220_find_by_date_defaults_to_the_local_day():
    assert "getTimezoneOffset() * 60000).toISOString().slice(0, 10)" in PAGE

def test_r230_thumbnails_are_retried_only_when_busy():
    assert "r.status === 503 || r.ok" in PAGE

def test_r234_zip_download_goes_to_a_hidden_frame():
    assert "target: 'dl-frame'" in PAGE and "target: '_blank', style: 'display:none'},\n    sel.length" not in PAGE

def test_r235_long_job_chips_say_they_take_a_while():
    assert PAGE.count("takes a while', false)") == 4

def test_r239_menus_are_keyboard_accessible():
    for needle in ("role: 'menu'", "'menuitemradio'", "function menuKeys(e, m, owner)", "'aria-haspopup': 'menu'", "k === 'ContextMenu'", ".mi:focus"):
        assert needle in PAGE, needle

def test_r241_find_duplicates_can_keep_the_newest_or_the_copy_in_a_folder():
    body = PAGE.split("async function findDuplicates()")[1].split("async function editText")[0]
    for needle in ("'the oldest'", "'the newest'", "'the one in the folder…'", "const keeperOf = g =>", "'Tick all but'"):
        assert needle in body, needle
