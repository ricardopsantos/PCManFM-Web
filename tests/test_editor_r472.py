"""R472 — the text editor's tools are present in the page (the behaviour is driven in tests/ui_smoke.py)."""
from pathlib import Path

PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_r472_editor_has_its_tools():
    body = PAGE.split("function editorKit")[1].split("async function editText")[0]
    for needle in ("edgut", "execCommand('insertText'", "'Find'", "'Go to line'", "'Replace all'", "'Wrap'", "'A−'", "'A+'",
                   "Unsaved changes", "altKey", "ArrowUp", "k === 'd'", "k === '/'", "k === 'g'", "F3"):
        assert needle in body, needle


def test_r472_editor_keeps_the_selector_and_warns_on_leaving():
    assert "#ed textarea" in PAGE
    assert "addEventListener('beforeunload', leaving)" in PAGE and "removeEventListener('beforeunload', leaving)" in PAGE
    assert "kit.root" in PAGE.split("async function editText")[1][:6000]
