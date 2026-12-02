# summary: contract test for R453, the side pane slides away instead of vanishing. Restored for 2.0: it reads only index.html.
from pathlib import Path


PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_r453_side_pane_slides_and_is_hidden_once_gone():
    assert "#side.hide{display:none}" not in PAGE and "#side:not(.mob){display:none}" not in PAGE
    assert "#side.hide{margin-left:-201px;visibility:hidden;transition:margin-left .22s ease,visibility 0s .22s}" in PAGE
    assert "#side:not(.mob){transform:translateX(-105%);visibility:hidden;transition:transform .22s ease,visibility 0s .22s}" in PAGE
    assert "#side,#side.hide,#side:not(.mob){transition:none}" in PAGE      # reduced motion
