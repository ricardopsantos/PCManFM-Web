# summary: R194 tests for the WebMacDown edit grant: token create/list/revoke, expiry, and token-gated read/write.
"""R194: bearer-token read and write for WebMacDown."""
import json
import time

import pytest

import server

LOGIN = {"Remote-User": "demo"}


@pytest.fixture
def ext(env):
    return env


def make(c, ttl="24h", scope="write"):
    r = c.post("/api/ext/tokens", json={"ttl": ttl, "scope": scope}, headers=LOGIN)
    assert r.status_code == 200, r.get_data(as_text=True)
    return r.get_json()


def bearer(t):
    return {"Authorization": "Bearer " + t}


def test_token_management_needs_the_login_header(ext):
    c = ext.client
    assert c.post("/api/ext/tokens", json={"ttl": "24h"}).status_code == 403
    assert c.get("/api/ext/tokens").status_code == 403
    assert c.delete("/api/ext/tokens/abc").status_code == 403
    assert c.post("/api/ext/tokens", json={"ttl": "24h", "scope": "write"}, headers=LOGIN).status_code == 200


def test_ttl_is_24h_or_30d_only(ext):
    assert ext.client.post("/api/ext/tokens", json={"ttl": "1y", "scope": "write"}, headers=LOGIN).status_code == 400
    t = make(ext.client, "30d")
    assert abs((t["expires"] - t["created"]) - 30 * 86400) < 5


def test_token_is_stored_hashed_only(ext):
    t = make(ext.client)
    raw = (server.STATE_DIR / server.EXT_TOKENS_FILE).read_text()
    assert t["token"] not in raw and server._ext_hash(t["token"]) in raw


def test_read_and_write_with_token(ext):
    t = make(ext.client)
    p = str(ext.rw / "a.txt")
    r = ext.client.get("/api/ext/read", query_string={"path": p}, headers=bearer(t["token"]))
    assert r.status_code == 200
    d = r.get_json()
    assert d["content"].startswith("alpha")
    w = ext.client.post("/api/ext/write", json={"path": p, "content": "new\n", "expected_mtime": d["mtime"]}, headers=bearer(t["token"]))
    assert w.status_code == 200 and (ext.rw / "a.txt").read_text() == "new\n"


def test_no_token_or_bad_token_is_refused(ext):
    p = str(ext.rw / "a.txt")
    assert ext.client.get("/api/ext/read", query_string={"path": p}).status_code == 401
    assert ext.client.get("/api/ext/read", query_string={"path": p}, headers=bearer("nope")).status_code == 401
    assert ext.client.post("/api/ext/write", json={"path": p, "content": "x", "expected_mtime": 1}, headers=bearer("nope")).status_code == 401
    assert (ext.rw / "a.txt").read_text().startswith("alpha")


def test_expired_and_cancelled_tokens_are_refused(ext):
    p = str(ext.rw / "a.txt")
    t = make(ext.client)
    tokens = server._ext_load()
    tokens[t["id"]]["expires"] = time.time() - 1
    server._ext_store(tokens)
    assert ext.client.get("/api/ext/read", query_string={"path": p}, headers=bearer(t["token"])).status_code == 401
    t2 = make(ext.client)
    assert ext.client.delete("/api/ext/tokens/" + t2["id"], headers=LOGIN).status_code == 200
    assert ext.client.get("/api/ext/read", query_string={"path": p}, headers=bearer(t2["token"])).status_code == 401
    listed = ext.client.get("/api/ext/tokens", headers=LOGIN).get_json()["tokens"]
    assert t["id"] not in [x["id"] for x in listed] and t2["id"] not in [x["id"] for x in listed], "only live tokens are listed"


def test_old_ended_tokens_are_dropped_on_the_next_create(ext):
    old, fresh = make(ext.client), make(ext.client)
    tokens = server._ext_load()
    tokens[old["id"]]["expires"] = time.time() - 2 * 86400
    server._ext_store(tokens)
    make(ext.client)
    kept = server._ext_load()
    assert old["id"] not in kept and fresh["id"] in kept


def test_write_needs_expected_mtime_and_refuses_a_changed_file(ext):
    t = make(ext.client)
    p = str(ext.rw / "a.txt")
    h = bearer(t["token"])
    assert ext.client.post("/api/ext/write", json={"path": p, "content": "x"}, headers=h).status_code == 400
    r = ext.client.post("/api/ext/write", json={"path": p, "content": "x", "expected_mtime": 1.0}, headers=h)
    assert r.status_code == 409 and (ext.rw / "a.txt").read_text().startswith("alpha")


def test_write_never_creates_and_respects_the_allowlist(ext):
    t = make(ext.client)
    h = bearer(t["token"])
    assert ext.client.post("/api/ext/write", json={"path": str(ext.rw / "new.txt"), "content": "x", "expected_mtime": 1}, headers=h).status_code == 404
    assert not (ext.rw / "new.txt").exists()
    assert ext.client.post("/api/ext/write", json={"path": str(ext.ro / "r.txt"), "content": "x", "expected_mtime": 1}, headers=h).status_code == 403
    assert ext.client.get("/api/ext/read", query_string={"path": str(ext.outside / "secret.txt")}, headers=h).status_code == 403


def test_read_refuses_truncated_and_non_utf8_files(ext, monkeypatch):
    t = make(ext.client)
    h = bearer(t["token"])
    (ext.rw / "bad.txt").write_bytes(b"ok \xff\xfe broken\n")
    assert ext.client.get("/api/ext/read", query_string={"path": str(ext.rw / "bad.txt")}, headers=h).status_code == 415
    monkeypatch.setattr(server, "MAX_PREVIEW_BYTES", 4)
    assert ext.client.get("/api/ext/read", query_string={"path": str(ext.rw / "a.txt")}, headers=h).status_code == 413


def test_edit_button_opens_webmacdown_only_when_probed_and_supported():
    from pathlib import Path
    html = (Path(server.__file__).parent / "index.html").read_text()
    assert html.count("run: editRun(it)") == 4 and "showFile(it, editText); }}" not in html
    assert "wmd.exts.has(" in html and "can(it.path, 'write')" in html
    assert "else showFile(it, editText)" in html, "the built-in editor stays the fallback"
    assert "'/?file=' + encodeURIComponent(it.path)" in html and "token" not in html.split("const wmd")[1].split("probeWmd();")[0].lower()


def test_page_csp_allows_only_the_webmacdown_origin(env):
    r = env.client.get("/", headers={"Host": "127.0.0.1:9530"})
    assert "connect-src 'self' https://127.0.0.1:9561;" in r.headers["Content-Security-Policy"]


def test_tools_menu_has_editor_tokens_that_create_list_and_cancel():
    from pathlib import Path
    html = (Path(server.__file__).parent / "index.html").read_text()
    assert "{label: 'Editor Tokens…', run: editorTokens}" in html
    body = html.split("async function editorTokens()")[1].split("// R195")[0]
    assert "'/api/ext/tokens', {json: {ttl, scope: scope.value, folder: where.value || null}}" in body and "'DELETE', '/api/ext/tokens/'" in body
    assert "No active tokens." in body and "shown only once" in body and "'30d'" in body and "'24h'" in body


def test_ping_says_when_a_live_token_ends_and_refuses_others(ext):
    t = make(ext.client)
    r = ext.client.get("/api/ext/ping", headers=bearer(t["token"]))
    assert r.status_code == 200 and abs(r.get_json()["expires"] - t["expires"]) < 1
    assert ext.client.get("/api/ext/ping").status_code == 401
    assert ext.client.get("/api/ext/ping", headers=bearer("nope")).status_code == 401


def test_a_read_token_reads_but_cannot_save_and_scope_is_required(ext):
    r = make(ext.client, scope="read")
    p = str(ext.rw / "a.txt")
    h = bearer(r["token"])
    d = ext.client.get("/api/ext/read", query_string={"path": p}, headers=h)
    assert d.status_code == 200
    w = ext.client.post("/api/ext/write", json={"path": p, "content": "x", "expected_mtime": d.get_json()["mtime"]}, headers=h)
    assert w.status_code == 403 and (ext.rw / "a.txt").read_text().startswith("alpha")
    assert ext.client.get("/api/ext/ping", headers=h).get_json()["scope"] == "read"
    assert make(ext.client, scope="write") and ext.client.post("/api/ext/tokens", json={"ttl": "24h"}, headers=LOGIN).status_code == 400
    assert ext.client.post("/api/ext/tokens", json={"ttl": "24h", "scope": "admin"}, headers=LOGIN).status_code == 400
    listed = ext.client.get("/api/ext/tokens", headers=LOGIN).get_json()["tokens"]
    assert {x["scope"] for x in listed} == {"read", "write"}
