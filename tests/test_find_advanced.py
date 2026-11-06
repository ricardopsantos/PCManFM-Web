# summary: tests for Find Files (Advanced), /api/find and /api/saved-searches (R244-R247).
import json
import os
import time
import zipfile


def _find(env, **params):
    params.setdefault("path", str(env.rw))
    r = env.client.get("/api/find", query_string=params)
    assert r.status_code == 200, r.get_data(as_text=True)
    return {m["name"]: m for m in r.get_json()["matches"]}


def _tree(env):
    (env.rw / "docs").mkdir()
    (env.rw / "docs" / "Notes.MD").write_text("Func hello world\nsecond line\n")
    (env.rw / "docs" / "code.py").write_text("def hello():\n    return parse_document()\n")
    (env.rw / "docs" / "big.log").write_text("x" * 5000)
    (env.rw / ".hid").mkdir()
    (env.rw / ".hid" / "h.txt").write_text("hello hidden\n")
    (env.rw / "node_modules_x").mkdir()
    (env.rw / "vendor").mkdir()
    (env.rw / "vendor" / "v.txt").write_text("hello vendor\n")


# ---------------------------------------------- R244 name and content filters
def test_r244_name_modes_and_content_terms(env):
    _tree(env)
    assert set(_find(env, name="NOTES")) == {"Notes.MD"}
    assert set(_find(env, name="*.py", name_mode="glob")) == {"code.py"}
    assert set(_find(env, name=r"^c.*\.py$", name_mode="regex")) == {"code.py"}
    assert _find(env, name="NOTES", name_cs="1") == {}
    hit = _find(env, t="hello")
    assert {"Notes.MD", "code.py", "h.txt", "v.txt"} <= set(hit) and hit["code.py"]["line"] == 1 and hit["code.py"]["text"] == "def hello():"
    assert set(_find(env, t=["hello", "second"], all="1")) == {"Notes.MD"}
    assert "code.py" not in _find(env, t="parse", word="1") and "code.py" in _find(env, t="parse")   # parse_document is not the word
    assert set(_find(env, t="parse_document", word="1")) == {"code.py"}
    assert set(_find(env, t=r"def\s+\w+", regex="1")) == {"code.py"}
    assert _find(env, t="FUNC", cs="1") == {} and set(_find(env, t="Func", cs="1")) == {"Notes.MD"}
    assert env.client.get("/api/find", query_string={"path": str(env.rw), "t": "(", "regex": "1"}).status_code == 400
    assert env.client.get("/api/find", query_string={"path": str(env.rw)}).status_code == 400   # no filter at all


# ---------------------------------------------- R245 extension, folder, hidden, size, date, type filters
def test_r245_attribute_filters(env):
    _tree(env)
    assert set(_find(env, ext=".PY, md")) == {"code.py", "Notes.MD"}
    assert "code.py" not in _find(env, t="hello", xext="py")
    assert "v.txt" not in _find(env, t="hello", xdir="vendor")
    assert "h.txt" not in _find(env, t="hello", hidden="0") and "h.txt" in _find(env, t="hello")
    assert set(_find(env, min_kb="4")) == {"big.log"} and "big.log" not in _find(env, ext="log", max_kb="1")
    old = env.rw / "docs" / "code.py"
    os.utime(old, (time.time() - 86400 * 400,) * 2)
    assert set(_find(env, ext="py,md", before="2020-01-01")) == set() and set(_find(env, ext="py", before="2999-01-01")) == {"code.py"}
    assert "code.py" not in _find(env, ext="py,md", after=time.strftime("%Y-%m-%d", time.localtime(time.time() - 86400)))
    dirs = _find(env, type="dir", name="doc")
    assert set(dirs) == {"docs"} and dirs["docs"]["is_dir"]
    assert "docs" not in _find(env, name="doc", type="file")
    assert env.client.get("/api/find", query_string={"path": str(env.rw), "after": "nope"}).status_code == 400


def test_r245_gitignore_and_build_folders(env):
    _tree(env)
    (env.rw / ".gitignore").write_text("*.log\nvendor/\n")
    got = _find(env, t="hello", gitignore="1")
    assert "v.txt" not in got and "Notes.MD" in got and "big.log" not in _find(env, ext="log", gitignore="1")
    assert "big.log" in _find(env, ext="log")
    (env.rw / "node_modules").mkdir()
    (env.rw / "node_modules" / "b.txt").write_text("hello build\n")
    assert "b.txt" not in _find(env, t="hello") and "b.txt" in _find(env, t="hello", everything="1")


# ---------------------------------------------- R246 documents (opt-in) and limits
def test_r246_documents_only_when_asked_and_stream(env):
    d = env.rw / "report.docx"
    with zipfile.ZipFile(d, "w") as z:
        z.writestr("word/document.xml", "<w:document><w:p><w:t>Quarterly &amp; budget</w:t></w:p></w:document>")
    assert _find(env, t="budget") == {}
    got = _find(env, t="quarterly & budget", docs="1")
    assert set(got) == {"report.docx"} and got["report.docx"]["line"] is None
    r = env.client.get("/api/find", query_string={"path": str(env.rw), "t": "needle", "stream": "1"})
    lines = [json.loads(x) for x in r.get_data(as_text=True).splitlines()]
    assert lines[-1]["done"] is True and any(m.get("name") == "a.txt" and m["hits"] == 1 for m in lines[:-1])


def test_r246_limits_and_allowlist(env, monkeypatch):
    import server
    for i in range(5):
        (env.rw / f"n{i}.txt").write_text("hit\n")
    monkeypatch.setattr(server, "MAX_FIND_RESULTS", 2)
    r = env.client.get("/api/find", query_string={"path": str(env.rw), "t": "hit"}).get_json()
    assert len(r["matches"]) == 2 and r["truncated"] is True
    assert env.client.get("/api/find", query_string={"path": str(env.outside), "t": "secret"}).status_code in (403, 404)
    r = env.client.get("/api/find", query_string={"t": "secret"}).get_json()
    assert all(not m["path"].startswith(str(env.outside)) for m in r["matches"])


# ---------------------------------------------- R247 saved searches
def test_r247_saved_searches(env):
    c = env.client
    assert c.get("/api/saved-searches").get_json() == []
    p = {"t": ["hello"], "ext": "py"}
    assert c.put("/api/saved-searches", json={"add": {"name": "py hello", "params": p}}).status_code == 200
    assert c.put("/api/saved-searches", json={"add": {"name": "py hello", "params": {"ext": "md"}}}).status_code == 200
    assert c.get("/api/saved-searches").get_json() == [{"name": "py hello", "params": {"ext": "md"}}]
    assert c.put("/api/saved-searches", json={"add": {"name": "", "params": {}}}).status_code == 400
    assert c.put("/api/saved-searches", json={"remove": "py hello"}).get_json() == []
