# summary: R461 - the README files link every document of their audience, every relative link in the docs resolves, and REQUIREMENTS.md indexes every requirement exactly once; R465 - the public docs do not name the private integrations.
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

if not (ROOT / "requirements").exists():
    pytest.skip("requirements missing", allow_module_level=True)
LINK = re.compile(r"\]\(([^)#\s]+)")


def links(path):
    return [l for l in LINK.findall(path.read_text()) if not l.startswith(("http", "mailto"))]


def test_relative_links_resolve():
    docs = [ROOT / n for n in ("README.md", "REQUIREMENTS.md", "CONTRIBUTING.md", "SECURITY.md", "CHANGELOG.md")]
    docs += [*(ROOT / "documents").glob("*.md"), *(ROOT / "docs").glob("*.md"), *(ROOT / "requirements").glob("*.md")]
    for md in (d for d in docs if d.exists()):
        for l in links(md):
            assert (md.parent / l).exists(), f"{md.relative_to(ROOT)}: broken link {l}"


def test_r465_the_public_docs_do_not_name_the_private_integrations():
    # The code stays (and docs/ describes it for developers); README, documents/ and the example switches do not.
    for f in [ROOT / "README.md", ROOT / "config" / "features.yml.example", *(ROOT / "documents").glob("*.md")]:
        if f.name.startswith("CHANGELOG"):
            continue
        t = f.read_text().lower()
        assert "webmacdown" not in t and "editor token" not in t, f.name


def test_readme_screenshots_exist_and_show_the_viewers():
    text = (ROOT / "README.md").read_text()
    shots = re.findall(r'(?:src="|\()(documents/images/[\w.-]+\.png)', text)
    assert shots and all((ROOT / s).exists() for s in shots), shots
    names = " ".join(shots)
    assert "image-viewer" in names and "video-player" in names, "the README must show the image viewer and the video player"


def test_public_readme_links_every_shipped_doc():
    shipped = {d.name for d in (ROOT / "documents").glob("*.md")}
    got = {Path(l).name for l in links(ROOT / "README.md") if l.startswith("documents/")}
    assert shipped and shipped <= got, shipped - got


def test_requirements_index_is_complete():
    idx = (ROOT / "REQUIREMENTS.md").read_text()
    seen = []
    for f in sorted((ROOT / "requirements").glob("*.md")):
        assert f"requirements/{f.name}" in idx, f.name
        seen += re.findall(r"^- \*\*R(\d+[a-z]*)\*\*", f.read_text(), re.M)
    assert len(seen) == len(set(seen)), "duplicate requirement number"
    mapped = idx.split("## Number → file")[1]
    for n in seen:
        pat = re.compile(r"R(\d+)(?:–R(\d+))?")
        ok = any(
            (m.group(2) is None and m.group(1) == n) or (m.group(2) and n.isdigit() and int(m.group(1)) <= int(n) <= int(m.group(2)))
            for m in pat.finditer(mapped)
        ) or f"R{n}" in mapped
        assert ok, f"R{n} missing from the index"

