# summary: tests for browsing and file operations — list/read/write/mkdir/rename/move/copy/duplicate/upload/trash/zip/extract/search (R10-R24).
import io
import json
import os
import zipfile

import server


def names(env, path):
    return [e["name"] for e in env.client.get("/api/list", query_string={"path": str(path)}).get_json()]


def test_r10_folders_and_listing(env):
    folders = env.client.get("/api/folders").get_json()
    assert {f["label"] for f in folders} == {"rw", "ro", "keep"}
    listing = env.client.get("/api/list", query_string={"path": str(env.rw)}).get_json()
    by = {e["name"]: e for e in listing}
    assert by["sub"]["is_dir"] and not by["a.txt"]["is_dir"]
    assert by["a.txt"]["media"] == "text" and by["a.txt"]["size"] == 18


def test_r11_read_write_roundtrip_keeps_mode(env):
    c, f = env.client, env.rw / "a.txt"
    os.chmod(f, 0o600)
    assert c.get("/api/read", query_string={"path": str(f)}).get_json()["content"].startswith("alpha")
    assert c.post("/api/write", json={"path": str(f), "content": "new"}).status_code == 200
    assert f.read_text() == "new" and (f.stat().st_mode & 0o777) == 0o600
    assert c.post("/api/write", json={"path": str(f), "content": "x", "create": True}).status_code == 409
    (env.rw / "bin.dat").write_bytes(b"\x00\x01\x02")
    assert c.get("/api/read", query_string={"path": str(env.rw / "bin.dat")}).status_code == 415


def test_r12_mkdir_rename_conflicts(env):
    c = env.client
    assert c.post("/api/mkdir", json={"path": str(env.rw), "name": "new"}).status_code == 200
    assert c.post("/api/mkdir", json={"path": str(env.rw), "name": "new"}).status_code == 409
    assert c.post("/api/rename", json={"path": str(env.rw / "a.txt"), "name": "new"}).status_code == 409
    assert c.post("/api/rename", json={"path": str(env.rw / "a.txt"), "name": "z.txt"}).status_code == 200
    assert "z.txt" in names(env, env.rw) and "a.txt" not in names(env, env.rw)


def test_r13_move_and_copy(env):
    c = env.client
    assert c.post("/api/copy", json={"src": str(env.rw / "a.txt"), "dest_dir": str(env.rw / "sub")}).status_code == 200
    assert c.post("/api/copy", json={"src": str(env.rw / "a.txt"), "dest_dir": str(env.rw / "sub")}).status_code == 409
    r = c.post("/api/copy", json={"src": str(env.rw / "a.txt"), "dest_dir": str(env.rw / "sub"), "rename": True})
    assert r.get_json()["name"] == "a copy.txt"
    assert c.post("/api/move", json={"src": str(env.rw / "sub"), "dest_dir": str(env.rw / "sub")}).status_code == 400
    (env.rw / "d").mkdir()
    assert c.post("/api/move", json={"src": str(env.rw / "a.txt"), "dest_dir": str(env.rw / "d")}).status_code == 200
    assert (env.rw / "d" / "a.txt").exists() and not (env.rw / "a.txt").exists()


def test_r14_copy_keeps_mtime_and_duplicate_names(env):
    c, f = env.client, env.rw / "a.txt"
    os.utime(f, (1_600_000_000, 1_600_000_000))
    assert c.post("/api/duplicate", json={"path": str(f)}).get_json()["name"] == "a copy.txt"
    assert c.post("/api/duplicate", json={"path": str(f)}).get_json()["name"] == "a copy 2.txt"
    assert (env.rw / "a copy.txt").stat().st_mtime == 1_600_000_000


def upload(env, dest, files, **form):
    data = {"path": str(dest), **form}
    data["files"] = [(io.BytesIO(body), name) for name, body in files]
    return env.client.post("/api/upload", data=data, content_type="multipart/form-data")


def test_r15_upload_conflict_rejects_whole_batch(env):
    r = upload(env, env.rw, [("new.txt", b"n"), ("a.txt", b"clobber")])
    assert r.status_code == 409 and r.get_json()["conflicts"] == ["a.txt"]
    assert not (env.rw / "new.txt").exists() and (env.rw / "a.txt").read_text().startswith("alpha")


def test_r16_upload_modes_and_mtime(env):
    r = upload(env, env.rw, [("p.txt", b"p")], mtimes="1600000000000")
    assert r.status_code == 200 and (env.rw / "p.txt").stat().st_mtime == 1_600_000_000
    assert upload(env, env.rw, [("a.txt", b"x")], on_conflict="skip").get_json()["skipped"] == ["a.txt"]
    upload(env, env.rw, [("a.txt", b"x")], on_conflict="rename")
    assert (env.rw / "a (2).txt").read_bytes() == b"x"
    r = upload(env, env.rw, [("a.txt", b"replaced")], on_conflict="replace")
    assert r.get_json()["replaced"] == ["a.txt"] and (env.rw / "a.txt").read_bytes() == b"replaced"
    # the replaced original went to the trash instead of being destroyed
    assert any(i["name"] == "a.txt" for i in env.client.get("/api/trash").get_json()["items"])
    r = upload(env, env.rw, [("f.txt", b"deep")], paths="up/inner/f.txt")
    assert (env.rw / "up" / "inner" / "f.txt").read_bytes() == b"deep"
    assert upload(env, env.rw, [("f.txt", b"x")], paths="../escape.txt").status_code == 400
    assert upload(env, env.ro, [("f.txt", b"x")]).status_code == 403


def test_r17_delete_goes_to_trash_and_restores(env):
    c = env.client
    tid = c.delete("/api/delete", query_string={"path": str(env.rw / "a.txt")}).get_json()["trashed"]
    assert "a.txt" not in names(env, env.rw) and server.TRASH_DIR_NAME not in names(env, env.rw)
    items = c.get("/api/trash").get_json()["items"]
    assert items[0]["id"] == tid and items[0]["original_path"] == str(env.rw / "a.txt")
    assert c.get("/api/list", query_string={"path": str(env.rw / server.TRASH_DIR_NAME)}).status_code == 403
    (env.rw / "a.txt").write_text("squatter")
    assert c.post("/api/trash/restore", json={"id": tid}).status_code == 409
    (env.rw / "a.txt").unlink()
    assert c.post("/api/trash/restore", json={"id": tid}).status_code == 200
    assert (env.rw / "a.txt").read_text().startswith("alpha")
    assert c.post("/api/trash/restore", json={"id": "../../x"}).status_code == 400


def test_r18_permanent_delete_and_purge(env):
    c = env.client
    assert c.delete("/api/delete", query_string={"path": str(env.rw / "sub"), "permanent": "1"}).status_code == 200
    assert not (env.rw / "sub").exists() and c.get("/api/trash").get_json()["items"] == []
    c.delete("/api/delete", query_string={"path": str(env.rw / "a.txt")})
    assert c.delete("/api/trash").get_json()["purged"] == 1
    assert c.get("/api/trash").get_json()["items"] == []


def test_r19_trash_retention_prunes_old_items(env, monkeypatch):
    c = env.client
    tid = c.delete("/api/delete", query_string={"path": str(env.rw / "a.txt")}).get_json()["trashed"]
    meta = server.trash_root() / tid / "meta.json"
    data = json.loads(meta.read_text())
    data["deleted_at"] -= 31 * 86400
    meta.write_text(json.dumps(data))
    assert c.get("/api/trash").get_json()["items"] == []
    assert not meta.parent.exists()


def test_r20_zip_download_and_save(env):
    c = env.client
    r = c.get("/api/zip", query_string={"path": str(env.rw), "names": ["a.txt", "sub"]})
    assert r.status_code == 200
    assert sorted(zipfile.ZipFile(io.BytesIO(r.data)).namelist()) == ["a.txt", "sub/b.txt"]
    r = c.post("/api/zip-save", json={"path": str(env.rw), "names": ["sub"]})
    assert r.get_json()["name"] == "sub.zip" and zipfile.is_zipfile(env.rw / "sub.zip")
    (env.rw / "sub" / ".env").write_text("x")
    r = c.get("/api/zip", query_string={"path": str(env.rw / "sub")})
    assert zipfile.ZipFile(io.BytesIO(r.data)).namelist() == ["sub/b.txt"]


def test_r21_extract_is_safe(env):
    c = env.client
    good, evil = env.rw / "good.zip", env.rw / "evil.zip"
    with zipfile.ZipFile(good, "w") as zf:
        zf.writestr("x/y.txt", "y")
    with zipfile.ZipFile(evil, "w") as zf:
        zf.writestr("../../outside/pwn.txt", "pwn")
    r = c.post("/api/extract", json={"path": str(good)})
    assert r.get_json()["extracted"] == 1 and (env.rw / "good" / "x" / "y.txt").read_text() == "y"
    assert c.post("/api/extract", json={"path": str(evil)}).status_code == 400
    assert not (env.outside / "pwn.txt").exists() and not (env.rw / "evil").exists()
    assert c.post("/api/extract", json={"path": str(good), "dest": str(env.ro)}).status_code == 403


def test_r22_search_names_and_content(env):
    c = env.client
    assert [m["name"] for m in c.get("/api/search-names", query_string={"q": "b.tx"}).get_json()["matches"]] == ["b.txt"]
    assert [m["name"] for m in c.get("/api/search-names", query_string={"q": "*.txt", "path": str(env.ro)}).get_json()["matches"]] == ["r.txt"]
    m = c.get("/api/search", query_string={"path": str(env.rw), "q": "NEEDLE"}).get_json()["matches"]
    assert m == [{"path": str(env.rw / "a.txt"), "line": 2, "text": "beta needle"}]


def test_r23_meta_checksum_usage_recent(env):
    c, f = env.client, env.rw / "a.txt"
    meta = c.get("/api/meta", query_string={"path": str(f)}).get_json()
    assert meta["size"] == 18 and meta["mode"].startswith("-rw") and meta["permissions"]["delete"] is True
    assert c.get("/api/meta", query_string={"path": str(env.rw / "sub")}).get_json()["is_dir"] is True
    import hashlib
    assert c.get("/api/checksum", query_string={"path": str(f)}).get_json()["sha256"] == hashlib.sha256(f.read_bytes()).hexdigest()
    usage = c.get("/api/usage", query_string={"path": str(env.rw)}).get_json()
    assert usage["files"] == 3 and usage["dirs"] == 2 and usage["disk"]["total"] > 0
    assert any(e["name"] == "a.txt" for e in c.get("/api/recent", query_string={"hours": "1"}).get_json()["entries"])


def test_r24_favorites_only_accept_allowed_paths(env):
    c = env.client
    assert c.put("/api/favorites", json=[str(env.rw / "sub")]).get_json() == [str(env.rw / "sub")]
    assert c.get("/api/favorites").get_json() == [str(env.rw / "sub")]
    assert c.put("/api/favorites", json=[str(env.outside)]).status_code == 403


def test_r25_thumbnail_does_not_touch_the_original(env):
    from PIL import Image
    img = env.rw / "p.jpg"
    exif = Image.Exif()
    exif[0x0112] = 6
    exif[0x010F] = "TestCam"
    Image.new("RGB", (40, 20), "red").save(img, exif=exif)
    before = (img.read_bytes(), img.stat().st_mtime_ns)
    r = env.client.get("/api/thumb", query_string={"path": str(img), "dim": "16"})
    assert r.status_code == 200 and r.mimetype == "image/jpeg"
    assert Image.open(io.BytesIO(r.data)).size == (8, 16)   # orientation 6 applied to the thumbnail
    assert (img.read_bytes(), img.stat().st_mtime_ns) == before
    assert env.client.get("/api/meta", query_string={"path": str(img)}).get_json()["image"]["exif"]["Make"] == "TestCam"
