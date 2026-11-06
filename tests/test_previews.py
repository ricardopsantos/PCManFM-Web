# summary: tests for phase 2 previews — Markdown/HTML rendering in a script-less sandbox, link rewriting, syntax highlight shape, the file-view page (R54-R59).
import os

import server


def get(env, route, path):
    return env.client.get(route, query_string={"path": str(path)})


def test_r54_markdown_renders_in_a_scriptless_sandbox(env):
    f = env.rw / "doc.md"
    f.write_text("# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<script>alert(1)</script>\n")
    r = get(env, "/api/md-preview", f)
    html = r.get_data(as_text=True)
    assert r.status_code == 200 and '<h1 id="title">Title</h1>' in html and "<table>" in html
    csp = r.headers["Content-Security-Policy"]
    assert "sandbox" in csp and "allow-scripts" not in csp and "allow-same-origin" not in csp
    assert "default-src 'none'" in csp
    assert get(env, "/api/md-preview", env.rw / "a.txt").status_code == 400


def test_r55_markdown_links_are_rewritten_and_cannot_leave_the_allowlist(env):
    (env.rw / "pic.png").write_bytes(b"\x89PNG")
    (env.rw / "other.md").write_text("x")
    f = env.rw / "doc.md"
    f.write_text("![p](pic.png) [o](other.md#sec) [w](https://example.com/?a=1&b=2) "
                 "[up](../outside/secret.txt) [js](javascript:alert(1)) ![e](../outside/secret.txt) [in](#title)\n")
    html = get(env, "/api/md-preview", f).get_data(as_text=True)
    assert f'src="/api/raw?path={server.quote(str(env.rw / "pic.png"))}"' in html
    assert f'href="/api/file-view?path={server.quote(str(env.rw / "other.md"))}#sec" target="_blank"' in html     # the section is kept (R134)
    assert 'href="https://example.com/?a=1&amp;b=2" target="_blank" rel="noopener noreferrer"' in html
    assert "outside" not in html and "javascript:" not in html
    assert 'href="#title"' in html


def test_r56_html_preview_is_sandboxed_and_limited(env, monkeypatch):
    f = env.rw / "p.html"
    f.write_text('<h1>Hi</h1><script>alert(1)</script><img src="../outside/secret.txt">')
    r = get(env, "/api/html-preview", f)
    assert r.status_code == 200 and "<h1>Hi</h1>" in r.get_data(as_text=True)
    assert "outside" not in r.get_data(as_text=True)
    assert "allow-scripts" not in r.headers["Content-Security-Policy"]
    monkeypatch.setattr(server, "MAX_PREVIEW_BYTES", 10)
    assert get(env, "/api/html-preview", f).status_code == 413
    os.symlink(env.outside / "secret.txt", env.rw / "l.html")
    assert get(env, "/api/html-preview", env.rw / "l.html").status_code == 403


def test_r57_highlight_lines_rebuild_the_file_exactly(env):
    src = 'import os\n\ndef f(x):\n    return "a\\tb"  # note\n'
    f = env.rw / "m.py"
    f.write_text(src)
    d = get(env, "/api/highlight", f).get_json()
    assert d["language"] == "Python"
    assert ["".join(p[1] for p in line) for line in d["lines"]] == src.split("\n")
    classes = {p[0] for line in d["lines"] for p in line}
    assert {"k", "s2", "c1"} <= classes
    assert get(env, "/api/highlight", env.rw / "a.txt").get_json() == {"language": None, "lines": []}
    crlf = env.rw / "w.py"
    crlf.write_bytes(b"x = 1\r\ny = 2\r\n")
    d = get(env, "/api/highlight", crlf).get_json()
    assert d["language"] is None or ["".join(p[1] for p in line) for line in d["lines"]] == "x = 1\r\ny = 2\r\n".split("\n")


def test_r58_file_view_page_has_no_script_and_escapes_names(env):
    evil = env.rw / '<img src=x onerror=alert(1)>.py'
    evil.write_text("print('<b>hi</b>')\n")
    r = get(env, "/api/file-view", evil)
    html = r.get_data(as_text=True)
    assert r.status_code == 200 and "<img src=x" not in html and "<b>hi</b>" not in html
    assert "&lt;b&gt;hi&lt;/b&gt;" in html
    csp = r.headers["Content-Security-Policy"]
    assert "script-src" not in csp and "default-src 'none'" in csp
    assert "<script" not in html.lower()
    assert "download=1" in html and "Show in folder" in html


def test_r59_file_view_embeds_each_kind(env):
    for name, needle in (("a.md", "/api/md-preview?path="), ("a.html", "/api/html-preview?path="), ("a.png", "<img src=\"/api/raw?path="),
                         ("a.mp4", "<video"), ("a.mp3", "<audio"), ("a.pdf", "<object data=\"/api/raw?path="), ("a.json", 'class="code"')):
        (env.rw / name).write_text("{}")
        r = get(env, "/api/file-view", env.rw / name)
        assert r.status_code == 200 and needle in r.get_data(as_text=True), name
    (env.rw / "a.bin").write_bytes(b"\0")
    assert get(env, "/api/file-view", env.rw / "a.bin").status_code == 400
    assert get(env, "/api/file-view", env.outside / "secret.txt").status_code == 403
    lines = get(env, "/api/file-view", env.rw / "a.txt").get_data(as_text=True)
    assert lines.count('<td class="ln">') == 2
