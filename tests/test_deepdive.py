# summary: regression tests from the 2026-10-12 deep dive — symlink/zip-bomb/nested-entry holes, trash placement, raw sandbox scope, write conflicts, listing speed (R34-R47).
import io
import json
import os
import sqlite3
import time
import zipfile

import server


def add_entry(env, path, **perms):
    cfg = json.loads(server.CONFIG_PATH.read_text())
    cfg.append({"path": str(path), "label": path.name, "read": True, "write": True, "delete": True, **perms})
    server.CONFIG_PATH.write_text(json.dumps(cfg))
    server._folders_cache = (None, ())
    server._folders_checked = 0.0


def upload(env, dest, files, **form):
    data = {"path": str(dest), **form}
    data["files"] = [(io.BytesIO(body), name) for name, body in files]
    return env.client.post("/api/upload", data=data, content_type="multipart/form-data")


def test_r34_extract_and_upload_cannot_write_through_a_symlinked_folder(env):
    c = env.client
    dest = env.rw / "out"
    dest.mkdir()
    os.symlink(env.outside, dest / "esc")
    with zipfile.ZipFile(env.rw / "z.zip", "w") as zf:
        zf.writestr("esc/pwn.txt", "pwn")
    assert c.post("/api/extract", json={"path": str(env.rw / "z.zip"), "dest": str(dest)}).status_code == 403
    assert upload(env, dest, [("f.txt", b"x")], paths="esc/up.txt").status_code == 403
    assert sorted(p.name for p in env.outside.iterdir()) == ["secret.txt"]


def test_r34_extract_respects_nested_read_only_entries(env):
    locked = env.rw / "out" / "locked"
    locked.mkdir(parents=True)
    add_entry(env, locked, write=False)
    with zipfile.ZipFile(env.rw / "z.zip", "w") as zf:
        zf.writestr("locked/x.txt", "x")
    r = env.client.post("/api/extract", json={"path": str(env.rw / "z.zip"), "dest": str(env.rw / "out")})
    assert r.status_code == 403 and not (locked / "x.txt").exists()


def test_r35_extract_refuses_archives_that_unpack_too_large(env, monkeypatch):
    monkeypatch.setattr(server, "MAX_EXTRACT_BYTES", 1024)
    with zipfile.ZipFile(env.rw / "bomb.zip", "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("big.bin", b"\0" * 200_000)
    r = env.client.post("/api/extract", json={"path": str(env.rw / "bomb.zip")})
    assert r.status_code == 413 and not (env.rw / "bomb").exists()


def test_r36_links_to_outside_reveal_nothing_about_their_target(env):
    from PIL import Image
    exif = Image.Exif()
    exif[0x010F] = "SecretCam"
    Image.new("RGB", (30, 20)).save(env.outside / "p.jpg", exif=exif)
    os.symlink(env.outside / "p.jpg", env.rw / "p.jpg")
    c = env.client
    meta = c.get("/api/meta", query_string={"path": str(env.rw / "p.jpg")}).get_json()
    assert "image" not in meta and meta["size"] != (env.outside / "p.jpg").stat().st_size
    listed = {e["name"]: e for e in c.get("/api/list", query_string={"path": str(env.rw)}).get_json()}
    assert listed["p.jpg"]["outside"] is True and listed["p.jpg"]["size"] != (env.outside / "p.jpg").stat().st_size
    assert c.get("/api/thumb", query_string={"path": str(env.rw / "p.jpg")}).status_code == 403


def test_r37_copy_leaves_out_nested_folders_that_are_not_readable(env):
    private = env.rw / "sub" / "private"
    private.mkdir()
    (private / "s.txt").write_text("s")
    add_entry(env, private, read=False)
    (env.rw / "dst").mkdir()
    r = env.client.post("/api/copy", json={"src": str(env.rw / "sub"), "dest_dir": str(env.rw / "dst")})
    assert r.status_code == 200 and (env.rw / "dst" / "sub" / "b.txt").exists()
    assert not (env.rw / "dst" / "sub" / "private").exists()


def test_r38_a_folder_holding_an_allowlist_entry_cannot_be_renamed_or_moved(env):
    c = env.client
    inner = env.rw / "box" / "inner"
    inner.mkdir(parents=True)
    add_entry(env, inner)
    assert c.post("/api/rename", json={"path": str(env.rw / "box"), "name": "box2"}).status_code == 409
    assert c.post("/api/move", json={"src": str(env.rw / "box"), "dest_dir": str(env.rw / "sub")}).status_code == 409
    assert inner.is_dir()


def test_r39_deleting_works_inside_a_read_only_root_and_leaves_no_trash_there(env):
    # `box` is delete-enabled but sits inside a root that may be mounted read-only.
    c = env.client
    box = env.ro / "box"
    box.mkdir()
    (box / "f.txt").write_text("f")
    add_entry(env, box)
    tid = c.delete("/api/delete", query_string={"path": str(box / "f.txt")}).get_json()["trashed"]
    assert (server.trash_root() / tid / "item").exists()
    assert not (env.ro / server.TRASH_DIR_NAME).exists() and not (box / server.TRASH_DIR_NAME).exists()
    assert [i["id"] for i in c.get("/api/trash").get_json()["items"]] == [tid]
    assert c.post("/api/trash/restore", json={"id": tid}).status_code == 200 and (box / "f.txt").read_text() == "f"


def test_r40_only_scriptable_types_are_sandboxed(env):
    c = env.client
    (env.rw / "d.pdf").write_bytes(b"%PDF-1.4\n")
    (env.rw / "i.svg").write_text("<svg xmlns='http://www.w3.org/2000/svg'/>")
    assert "Content-Security-Policy" not in c.get("/api/raw", query_string={"path": str(env.rw / "d.pdf")}).headers
    for name in ("i.svg",):
        assert "sandbox" in c.get("/api/raw", query_string={"path": str(env.rw / name)}).headers["Content-Security-Policy"]
    (env.rw / "x.xhtml").write_text("<html/>")
    assert "sandbox" in c.get("/api/raw", query_string={"path": str(env.rw / "x.xhtml")}).headers["Content-Security-Policy"]


def test_r41_sqlite_preview_handles_special_characters_in_the_path(env):
    odd = env.rw / "odd #1 50%?"
    odd.mkdir()
    con = sqlite3.connect(odd / "d.sqlite")
    con.execute("create table t(a)")
    con.execute("insert into t values (1)")
    con.commit()
    con.close()
    r = env.client.get("/api/sqlite-preview", query_string={"path": str(odd / "d.sqlite"), "table": "t"})
    assert r.status_code == 200 and r.get_json()["rows"] == [[1]]


def test_r42_upload_never_replaces_a_folder_and_survives_bad_mtime(env):
    assert upload(env, env.rw, [("sub", b"x")], on_conflict="replace").status_code == 409
    assert (env.rw / "sub" / "b.txt").exists()
    assert upload(env, env.rw, [("m.txt", b"x")], mtimes="1e400").status_code == 200
    assert (env.rw / "m.txt").read_bytes() == b"x"


def test_r43_zip_accepts_a_long_selection_by_post(env):
    names = []
    for i in range(300):
        n = f"file-with-a-rather-long-name-{i:04d}.txt"
        (env.rw / "sub" / n).write_text("x")
        names.append(n)
    r = env.client.post("/api/zip", data={"path": str(env.rw / "sub"), "names": names})
    assert r.status_code == 200 and len(zipfile.ZipFile(io.BytesIO(r.data)).namelist()) == 300


def test_r44_write_refuses_to_overwrite_a_file_changed_since_it_was_read(env):
    c, f = env.client, env.rw / "a.txt"
    d = c.get("/api/read", query_string={"path": str(f)}).get_json()
    assert c.post("/api/write", json={"path": str(f), "content": "one", "expected_mtime": d["mtime"]}).status_code == 200
    r = c.post("/api/write", json={"path": str(f), "content": "two", "expected_mtime": d["mtime"]})
    assert r.status_code == 409 and f.read_text() == "one"


def test_r45_unexpected_errors_come_back_as_json(env, monkeypatch):
    monkeypatch.setattr(server, "trash_items", lambda *a, **k: 1 / 0)
    r = env.client.get("/api/trash")
    assert r.status_code == 500 and "error" in r.get_json()


def test_r46_listing_a_large_folder_is_cheap(env, monkeypatch):
    big = env.rw / "big"
    big.mkdir()
    for i in range(3000):
        (big / f"f{i:05d}.txt").touch()
    calls = {"n": 0}
    real = server.CONFIG_PATH.stat

    class Counting(type(server.CONFIG_PATH)):
        def stat(self, *a, **k):
            calls["n"] += 1
            return real(*a, **k)
    monkeypatch.setattr(server, "CONFIG_PATH", Counting(server.CONFIG_PATH))
    start = time.perf_counter()
    r = env.client.get("/api/list", query_string={"path": str(big)})
    elapsed = time.perf_counter() - start
    assert len(r.get_json()) == 3000
    assert calls["n"] <= 2, f"allowlist file stat'ed {calls['n']} times for one request"
    assert elapsed < 1.0
    r = env.client.get("/api/search-names", query_string={"q": "f0299", "path": str(big)})
    assert len(r.get_json()["matches"]) == 10 and calls["n"] <= 4


def test_r47_thumbnails_are_jpeg_for_photos_and_bounded(env):
    from PIL import Image
    Image.new("RGB", (4000, 3000), "navy").save(env.rw / "big.jpg", quality=90)
    Image.new("RGBA", (64, 64), (0, 0, 0, 0)).save(env.rw / "alpha.png")
    c = env.client
    r = c.get("/api/thumb", query_string={"path": str(env.rw / "big.jpg"), "dim": "1600"})
    assert r.mimetype == "image/jpeg" and max(Image.open(io.BytesIO(r.data)).size) == 1600
    assert c.get("/api/thumb", query_string={"path": str(env.rw / "alpha.png")}).mimetype == "image/png"
    assert c.get("/api/thumb", query_string={"path": str(env.rw / "big.jpg"), "dim": "99999"}).status_code == 200
