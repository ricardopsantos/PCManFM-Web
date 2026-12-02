# summary: test that the toolbar has a Show Hidden toggle button wired to toggleHidden and kept in step with prefs.hidden (R451). Restored for 2.0: it reads only index.html.
from pathlib import Path


PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_r451_toolbar_hidden_toggle():
    assert 'id="b-hidden"' in PAGE and 'aria-pressed="false"' in PAGE
    assert "$('#b-hidden').addEventListener('click', toggleHidden)" in PAGE
    assert "hb.classList.toggle('on', prefs.hidden)" in PAGE
    assert "hb.setAttribute('aria-pressed', String(prefs.hidden))" in PAGE
    assert "function toggleHidden() {" in PAGE and "refreshChrome(); }" in PAGE.split("function toggleHidden()")[1].split("\n")[0]
    assert "#b-hidden.on" in PAGE
    assert PAGE.index('id="b-hidden"') > PAGE.index('id="b-filter"')
    assert "#b-newtab,#b-fwd,#b-home,#b-reload{display:none}" in PAGE
