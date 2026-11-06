# summary: tests for phase 4 — the viewer page's Previous/Next/Delete without script, and capture date/location read from photo metadata (R79, R80).
import hashlib

from PIL import Image

import server


def view(env, path):
    return env.client.get("/api/file-view", query_string={"path": str(path)})


def album(env):
    d = env.rw / "album"
    d.mkdir()
    for n in ("p 10.txt", "p 2.txt", "p 1.txt", ".hidden.txt", "blob.bin"):
        (d / n).write_text("x\n")
    return d


def test_r79_viewer_page_steps_in_natural_order_without_script(env):
    d = album(env)
    html = view(env, d / "p 2.txt").get_data(as_text=True)
    prev, nxt = server._view_url(d / "p 1.txt"), server._view_url(d / "p 10.txt")
    assert f'href="{prev}" title="Previous' in html and f'href="{nxt}" title="Next' in html
    first = view(env, d / "p 1.txt").get_data(as_text=True)
    assert 'class="off"' in first and ".hidden.txt" not in first and "blob.bin" not in first
    last = view(env, d / "p 10.txt")
    assert server._view_url(d / "p 2.txt") in last.get_data(as_text=True)
    assert "<script" not in html.lower() and "script-src" not in last.headers["Content-Security-Policy"]
    assert f'href="/?path={server.quote(str(d))}&amp;select={server.quote("p 2.txt")}"' in html


def test_r79_viewer_page_delete_goes_to_trash_then_next_file(env):
    d = album(env)
    assert 'action="/api/file-view/delete"' in view(env, d / "p 1.txt").get_data(as_text=True)
    r = env.client.post("/api/file-view/delete", data={"path": str(d / "p 1.txt")})
    assert r.status_code == 303 and r.headers["Location"] == server._view_url(d / "p 2.txt")
    assert not (d / "p 1.txt").exists()
    trashed = env.client.get("/api/trash").get_json()["items"]
    assert [t["original_path"] for t in trashed] == [str(d / "p 1.txt")]
    env.client.post("/api/file-view/delete", data={"path": str(d / "p 2.txt")})
    r = env.client.post("/api/file-view/delete", data={"path": str(d / "p 10.txt")})
    assert r.headers["Location"] == "/?path=" + server.quote(str(d))      # nothing left to view


def test_r79_viewer_page_delete_respects_permissions_and_origin(env):
    assert "file-view/delete" not in view(env, env.ro / "r.txt").get_data(as_text=True)
    assert env.client.post("/api/file-view/delete", data={"path": str(env.ro / "r.txt")}).status_code == 403
    assert env.client.post("/api/file-view/delete", data={"path": str(env.keep / "k.txt")}).status_code == 403
    r = env.client.post("/api/file-view/delete", data={"path": str(env.rw / "a.txt")}, headers={"Sec-Fetch-Site": "cross-site"})
    assert r.status_code == 403 and (env.rw / "a.txt").exists()
    assert env.client.post("/api/file-view/delete", data={"path": str(env.rw / "sub")}).status_code == 400
    assert env.client.post("/api/file-view/delete", data={"path": str(env.outside / "secret.txt")}).status_code == 403


def photo(path, when="2024:05:01 14:22:10", gps=True):
    im = Image.new("RGB", (8, 8), "red")
    exif = Image.Exif()
    if when:
        exif.get_ifd(0x8769)[0x9003] = when
    if gps:
        exif.get_ifd(0x8825).update({1: "N", 2: (38.0, 43.0, 20.28), 3: "W", 4: (9.0, 8.0, 21.48)})
    im.save(path, exif=exif)


def test_r80_capture_date_and_place_come_from_the_photo_and_leave_it_untouched(env):
    p = env.rw / "shot.jpg"
    photo(p)
    before = hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns
    cap = env.client.get("/api/meta", query_string={"path": str(p)}).get_json()["capture"]
    assert cap["date"] == "2024-05-01T14:22:10"
    assert abs(cap["gps"][0] - 38.7223) < 1e-4 and abs(cap["gps"][1] + 9.1393) < 1e-4
    assert (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns) == before


def test_r80_no_capture_data_is_an_empty_answer_not_an_error(env):
    p = env.rw / "plain.jpg"
    photo(p, when=None, gps=False)
    assert env.client.get("/api/meta", query_string={"path": str(p)}).get_json()["capture"] == {}
    (env.rw / "broken.jpg").write_bytes(b"not a jpeg")
    assert env.client.get("/api/meta", query_string={"path": str(env.rw / "broken.jpg")}).get_json()["capture"] == {}
    assert "capture" not in env.client.get("/api/meta", query_string={"path": str(env.rw / "a.txt")}).get_json()
