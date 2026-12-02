# summary: the page-side checks of the Python edition's test_gaps.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_r126_the_page_asks_for_the_date_taken_by_default():
    assert re.search(r"'/api/by-date', \{params: \{[^}]*field:", PAGE)
    assert "Date taken" in PAGE and "Date modified" in PAGE

def test_r128_the_page_filters_folders_by_what_they_hold():
    assert "/api/folder-types" in PAGE and "FILE_KINDS" in PAGE

def test_r129_the_page_offers_it_only_where_delete_is_granted():
    assert "Delete Live Photo Video" in PAGE and "deleteLiveVideo" in PAGE
    assert re.search(r"live_photo && can\(dirName\([^)]*\), 'delete'\)", PAGE)

def test_r130_swipe_changes_file_in_a_viewer_with_arrows():
    assert "touchend" in PAGE and "swipe" in PAGE.lower()
    assert re.search(r"data-nav=\"' \+ \(dx < 0 \? '1' : '-1'\)", PAGE)

def test_r131_a_pdf_opens_in_the_viewer_and_takes_part_in_previous_and_next():
    assert "function viewPdf" in PAGE
    assert re.search(r"it\.media === 'pdf'\) return showFile\(it, viewPdf\)", PAGE)
    viewable = re.search(r"const viewable = i => ([^\n]+)", PAGE).group(1)
    assert "'pdf'" not in viewable

def test_r132_phone_fields_are_16px_so_ios_does_not_zoom():
    media = PAGE[PAGE.index("@media (max-width:768px){\n  #sidebtn,#selbtn{display:flex}"):PAGE.index("</style>")]
    for sel in ("input,select,textarea", "#filterbar input", "#ed textarea"):
        assert re.search(re.escape(sel) + r"[^{}]*\{[^}]*font-size:16px", media), sel

def test_r133_the_in_app_viewer_has_a_full_size_button():
    assert "'Full Size'" in PAGE and "'Fit'" in PAGE
