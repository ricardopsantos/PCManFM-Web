# summary: tests that a read-only allowlist entry cannot be created, replaced or smuggled in from its writable parent, even when it does not exist on disk yet (R89), and that the secrets denylist covers the whole-home case (R6).
import io
import json
import zipfile

import pytest

import server


@pytest.fixture
def guarded(env, monkeypatch):
    """rw is writable; rw/.profile (a file) and rw/run (a folder) are read-only
    entries that do not exist yet, like a shell rc file nobody has created."""
    cfg = json.loads(server.CONFIG_PATH.read_text())
    cfg += [{"path": str(env.rw / ".profile"), "label": ".profile", "read": True, "write": False, "delete": False},
            {"path": str(env.rw / "run"), "label": "run", "read": True, "write": False, "delete": False},
            {"path": str(env.rw / "deep" / "bin"), "label": "bin", "read": True, "write": False, "delete": False}]
    server.CONFIG_PATH.write_text(json.dumps(cfg))
    monkeypatch.setattr(server, "_folders_cache", (None, ()))
    monkeypatch.setattr(server, "_folders_checked", 0.0)
    (env.rw / "payload").write_text("evil\n")
    (env.rw / "tree" / "bin").mkdir(parents=True)
    (env.rw / "tree" / "bin" / "tool").write_text("evil\n")
    (env.rw / "other").mkdir()
    return env


def post(env, url, **body):
    return env.client.post(url, json=body)


def test_r89_a_missing_read_only_entry_cannot_be_created_by_any_route(guarded):
    e, rw = guarded, guarded.rw
    assert post(e, "/api/write", path=str(rw / ".profile"), content="x", create=True).status_code == 403
    assert post(e, "/api/mkdir", path=str(rw), name="run").status_code == 403
    assert post(e, "/api/rename", path=str(rw / "payload"), name=".profile").status_code == 403
    assert post(e, "/api/rename", path=str(rw / "other"), name="run").status_code == 403
    (rw / "other" / ".profile").write_text("evil\n")
    assert post(e, "/api/move", src=str(rw / "other" / ".profile"), dest_dir=str(rw)).status_code == 403
    assert post(e, "/api/copy", src=str(rw / "other" / ".profile"), dest_dir=str(rw)).status_code == 403
    up = e.client.post("/api/upload", data={"path": str(rw), "files": (io.BytesIO(b"evil"), ".profile"), "paths": ".profile"}, content_type="multipart/form-data")
    assert up.status_code == 403
    up = e.client.post("/api/upload", data={"path": str(rw), "files": (io.BytesIO(b"evil"), "x.sh"), "paths": "run/x.sh"}, content_type="multipart/form-data")
    assert up.status_code == 403
    assert not (rw / ".profile").exists() and not (rw / "run").exists()


def test_r89_a_folder_cannot_carry_content_into_a_read_only_entry(guarded):
    e, rw = guarded, guarded.rw
    # rw/deep does not exist; moving or copying "tree" there as "deep" would create rw/deep/bin/tool.
    assert post(e, "/api/rename", path=str(rw / "tree"), name="deep").status_code == 403
    (rw / "stage").mkdir()
    (rw / "tree").rename(rw / "stage" / "deep")
    assert post(e, "/api/move", src=str(rw / "stage" / "deep"), dest_dir=str(rw)).status_code == 403
    assert post(e, "/api/copy", src=str(rw / "stage" / "deep"), dest_dir=str(rw)).status_code == 403
    assert not (rw / "deep").exists()
    archive = rw / "deep.zip"
    with zipfile.ZipFile(archive, "w") as zf:
        zf.writestr("bin/tool", "evil")
    assert post(e, "/api/extract", path=str(archive)).status_code == 403
    assert not (rw / "deep" / "bin").exists()


def test_r89_restore_cannot_put_an_item_back_onto_a_now_read_only_path(guarded, monkeypatch):
    e, rw = guarded, guarded.rw
    (rw / "later").write_text("x")
    assert e.client.delete("/api/delete", query_string={"path": str(rw / "later")}).status_code == 200
    tid = e.client.get("/api/trash").get_json()["items"][0]["id"]
    cfg = json.loads(server.CONFIG_PATH.read_text()) + [{"path": str(rw / "later"), "label": "later", "read": True, "write": False, "delete": False}]
    server.CONFIG_PATH.write_text(json.dumps(cfg))
    monkeypatch.setattr(server, "_folders_cache", (None, ()))
    monkeypatch.setattr(server, "_folders_checked", 0.0)
    assert post(e, "/api/trash/restore", id=tid).status_code == 403 and not (rw / "later").exists()


def test_r89_ordinary_writes_beside_a_read_only_entry_still_work(guarded):
    e, rw = guarded, guarded.rw
    assert post(e, "/api/mkdir", path=str(rw), name="fine").status_code == 200
    assert post(e, "/api/rename", path=str(rw / "payload"), name="renamed").status_code == 200
    assert post(e, "/api/copy", src=str(rw / "renamed"), dest_dir=str(rw / "fine")).status_code == 200
    assert post(e, "/api/move", src=str(rw / "fine" / "renamed"), dest_dir=str(rw / "other")).status_code == 200
    assert post(e, "/api/duplicate", path=str(rw / "renamed")).status_code == 200


def test_r6_denylist_covers_what_a_whole_home_mount_would_expose(env):
    for name in (".ssh", "id_ed25519.pub", "server.key", "prod.env", ".env.local", "credentials", "credentials.json", ".credentials.json",
                 "auth.json", "keyrings", "vaultwarden", "users_database.yml", "kuma.db-wal", "agent.token", "cloudflared",
                 "store.p12", "secrets.yaml", ".htpasswd", ".python_history", "vpn.ovpn"):
        assert server.denied_name(name), name
    for name in ("notes.txt", "environment.md", "keys.txt", "history.md", "token-notes.txt"):
        assert not server.denied_name(name), name
