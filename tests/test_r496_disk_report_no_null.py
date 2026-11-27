from pathlib import Path

HTML = (Path(__file__).resolve().parents[1] / "index.html").read_text()


def test_r496_disk_report_drops_absent_notes_before_rendering():
    body = HTML[HTML.index("async function diskReport("):HTML.index("async function diskReport(") + 6000]
    assert "box.replaceChildren(...[" in body and ".filter(x => x != null && x !== false));" in body
    assert "% of the disk" in body and "const share = b =>" in body
