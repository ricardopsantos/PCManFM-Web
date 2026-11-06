# summary: R191 static checks that Space opens the selection like Enter in the file manager's keyboard handler.
"""R191: Space opens the selection like Enter."""
from pathlib import Path

HTML = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_space_is_handled_next_to_enter_with_guards():
    line = next(l for l in HTML.splitlines() if "k === 'Enter' || (k === ' '" in l)
    assert "selected().length" in line, "with nothing selected Space must still scroll"
    assert "'BUTTON', 'A', 'SUMMARY'" in line, "Space must not hijack a focused control"
    assert "openItem(i, n > 0)" in line, "same action as Enter"


def test_shortcut_list_names_space():
    assert "['Enter / Space', 'Open']" in HTML
