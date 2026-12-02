# summary: test that on a phone every dialog is sized to the visible height (dvh) so its buttons stay reachable (R450). Restored for 2.0: it reads only index.html.
from pathlib import Path


PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_r450_phone_dialogs_use_the_visible_height():
    block = PAGE[PAGE.index("100vh includes the browser bars"):]
    block = block[:block.index("\n}\n")]
    assert "dialog{max-height:calc(100dvh - 16px)" in block
    assert "dialog .df{flex:0 0 auto}" in block.replace("dialog .dh,", "")
    for sel in (".codebox", "iframe.doc", ".viewer img", "#ed textarea"):
        assert sel in block
    assert "100dvh - 240px" in block
