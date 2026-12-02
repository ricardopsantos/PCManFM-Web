# summary: the page-side checks of the Python edition's test_move_permission.py (tag python-final), restored for 2.0: they read only
# index.html. Its server-side checks went with the Python edition; tests/compat.py and tests/compat_writes.py now
# hold that behaviour by comparing the Rust binary with python-final.
import json
import os
import re
import stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "index.html").read_text()


def test_page_uses_the_move_permission_for_cut_and_move_to():
    from pathlib import Path
    html = (Path(__file__).resolve().parent.parent / "index.html").read_text()
    assert "const canMove = acts && sel.length && sel.every(i => can(i.path, 'move'));" in html
    assert "{label: 'Cut', key: 'Ctrl+X', disabled: !canMove" in html and "{label: 'Move to…', disabled: !canMove" in html
