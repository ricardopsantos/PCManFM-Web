# summary: tests for phase 5 photo tools — lossless rotate, capture dates, set capture date, rename by date + undo, Live Photo pairing, junk cleanup (R81-R88). exiftool tests skip where it is missing and all run inside the container image.
import hashlib
import json
import shutil
import subprocess

import pytest
from PIL import Image, ImageOps

import server

needs_exiftool = pytest.mark.skipif(shutil.which("exiftool") is None, reason="exiftool is not installed")


def photo(path, orientation=1, when="2024:05:01 14:22:10", make="TestCam"):
    im = Image.new("RGB", (16, 8))
    im.putdata([(x * 15, y * 30, 90) for y in range(8) for x in range(16)])
    exif = Image.Exif()
    exif[0x010F] = make
    if orientation != 1:
        exif[0x0112] = orientation
    if when:
        exif.get_ifd(0x8769)[0x9003] = when
    im.save(path, exif=exif, quality=95)
    return path


def upright(path):
    with Image.open(path) as im:
        return ImageOps.exif_transpose(im).copy()


def post(env, url, **body):
    return env.client.post(url, json=body)


def tag(path, name):
    out = subprocess.run(["exiftool", "-s3", "-" + name, str(path)], capture_output=True, text=True)
    return out.stdout.strip()


# ------------------------------------------------------------------ rotate
@needs_exiftool
@pytest.mark.parametrize("start", range(1, 9))
def test_r81_rotate_right_turns_the_upright_picture_and_keeps_every_pixel(env, start):
    p = photo(env.rw / "r.jpg", orientation=start)
    before_pixels, before_view = server._pixel_digest(p), upright(p)
    r = post(env, "/api/rotate-image", path=str(p), direction="right")
    assert r.status_code == 200, r.get_json()
    assert server._pixel_digest(p) == before_pixels                      # nothing re-encoded
    after = upright(p)
    want = before_view.transpose(Image.Transpose.ROTATE_270)             # a quarter turn clockwise
    assert after.size == want.size and after.tobytes() == want.tobytes()
    assert tag(p, "Make") == "TestCam" and tag(p, "DateTimeOriginal") == "2024:05:01 14:22:10"
    assert post(env, "/api/rotate-image", path=str(p), direction="left").status_code == 200
    assert upright(p).tobytes() == before_view.tobytes()


@needs_exiftool
def test_r81_rotate_refuses_what_it_cannot_do_losslessly_and_changes_nothing(env):
    png = env.rw / "shot.gif"
    Image.new("P", (4, 2)).save(png)
    digest = hashlib.sha256(png.read_bytes()).hexdigest()
    assert post(env, "/api/rotate-image", path=str(png)).status_code == 415
    assert hashlib.sha256(png.read_bytes()).hexdigest() == digest
    ro = photo(env.ro / "r.jpg")
    assert post(env, "/api/rotate-image", path=str(ro)).status_code == 403
    p = photo(env.rw / "r.jpg")
    assert post(env, "/api/rotate-image", path=str(p), direction="up").status_code == 400
    assert post(env, "/api/rotate-image", path=str(env.outside / "secret.txt")).status_code == 403
    assert [f.name for f in env.rw.iterdir() if f.name.startswith(".pcmanfm-")] == []     # no temp copy left behind


def test_r81_without_exiftool_rotate_says_so(env, monkeypatch):
    monkeypatch.setattr(server.shutil, "which", lambda name: None)
    p = photo(env.rw / "r.jpg")
    digest = hashlib.sha256(p.read_bytes()).hexdigest()
    assert post(env, "/api/rotate-image", path=str(p)).status_code == 501
    assert hashlib.sha256(p.read_bytes()).hexdigest() == digest
    assert env.client.get("/api/version").get_json()["features"]["exif"] is False


@needs_exiftool
def test_r87_viewer_page_rotate_buttons_post_and_come_back(env):
    p = photo(env.rw / "r.jpg")
    html = env.client.get("/api/file-view", query_string={"path": str(p)}).get_data(as_text=True)
    assert html.count('action="/api/file-view/rotate"') == 2 and "<script" not in html.lower()
    photo(env.ro / "r.jpg")
    assert "file-view/rotate" not in env.client.get("/api/file-view", query_string={"path": str(env.ro / "r.jpg")}).get_data(as_text=True)
    r = env.client.post("/api/file-view/rotate", data={"path": str(p), "direction": "right"})
    assert r.status_code == 303 and r.headers["Location"] == server._view_url(p)
    assert server._orientation(p) == 6
    assert env.client.post("/api/file-view/rotate", data={"path": str(p)}, headers={"Sec-Fetch-Site": "cross-site"}).status_code == 403


# ----------------------------------------------------------- capture dates
@needs_exiftool
def test_r82_capture_dates_only_for_files_that_carry_one_and_cached(env, monkeypatch):
    d = env.rw / "album"
    d.mkdir()
    photo(d / "dated.jpg")
    photo(d / "undated.jpg", when=None)
    (d / "note.txt").write_text("x")
    get = lambda: env.client.get("/api/capture-dates", query_string={"path": str(d)}).get_json()["dates"]  # noqa: E731
    assert get() == {"dated.jpg": "2024-05-01T14:22:10"}
    calls = []
    real = server._exiftool
    monkeypatch.setattr(server, "_exiftool", lambda *a, **k: calls.append(a) or real(*a, **k))
    assert get() == {"dated.jpg": "2024-05-01T14:22:10"} and calls == []          # answered from the cache
    photo(d / "undated.jpg", when="2020:01:02 03:04:05")
    assert get()["undated.jpg"] == "2020-01-02T03:04:05" and len(calls) == 1      # only the changed file is read
    assert env.client.get("/api/capture-dates", query_string={"path": str(env.outside)}).status_code == 403


def test_r82_capture_dates_fall_back_to_reading_photos_without_exiftool(env, monkeypatch):
    monkeypatch.setattr(server.shutil, "which", lambda name: None)
    photo(env.rw / "dated.jpg")
    assert env.client.get("/api/capture-dates", query_string={"path": str(env.rw)}).get_json()["dates"] == {"dated.jpg": "2024-05-01T14:22:10"}


@needs_exiftool
def test_r83_set_capture_date_writes_the_stated_offset_and_keeps_the_picture(env):
    p = photo(env.rw / "s.jpg")
    pixels = server._pixel_digest(p)
    r = post(env, "/api/set-capture-date", path=str(p), date="2021-07-04T08:09:10", offset_minutes=-300)
    assert r.status_code == 200, r.get_json()
    assert tag(p, "DateTimeOriginal") == "2021:07:04 08:09:10" and tag(p, "OffsetTimeOriginal") == "-05:00"
    assert tag(p, "Make") == "TestCam" and server._pixel_digest(p) == pixels
    assert int(p.stat().st_mtime) == 1625404150                            # 2021-07-04 13:09:10 UTC
    post(env, "/api/set-capture-date", path=str(p), date="2021-07-04T08:09:10", offset_minutes=-300)
    assert tag(p, "DateTimeOriginal") == "2021:07:04 08:09:10"            # the same value twice does not drift
    assert env.client.get("/api/meta", query_string={"path": str(p)}).get_json()["capture"]["date"] == "2021-07-04T08:09:10"


@needs_exiftool
def test_r83_set_capture_date_refuses_bad_input_without_touching_the_file(env):
    p = photo(env.rw / "s.jpg")
    digest = hashlib.sha256(p.read_bytes()).hexdigest()
    for body in ({"date": "yesterday"}, {"date": "2021-13-40T00:00:00"}, {"date": "2021-07-04T08:09:10", "offset_minutes": 900},
                 {"date": "2021-07-04T08:09:10", "offset_minutes": 1.5}, {"date": "2021-07-04T08:09:10", "offset_minutes": True}):
        assert post(env, "/api/set-capture-date", path=str(p), **body).status_code == 400, body
    assert post(env, "/api/set-capture-date", path=str(env.rw / "a.txt"), date="2021-07-04T08:09:10").status_code == 415
    photo(env.ro / "s.jpg")
    assert post(env, "/api/set-capture-date", path=str(env.ro / "s.jpg"), date="2021-07-04T08:09:10").status_code == 403
    assert hashlib.sha256(p.read_bytes()).hexdigest() == digest


# --------------------------------------------------- rename by date + undo
def dated_folder(env, monkeypatch):
    """A folder whose capture dates are given, so these run without exiftool."""
    d = env.rw / "trip"
    d.mkdir()
    for n in ("IMG_1.JPG", "IMG_1.MOV", "IMG_2.jpg", "2020-01-01--IMG_3.jpg", "2024-05-03--IMG_4.jpg", "nodate.jpg", "notes.txt"):
        (d / n).write_text(n)
    (d / "2024-05-02--IMG_2.jpg").write_text("in the way")
    (d / "sub").mkdir()
    dates = {"IMG_1.JPG": "2024-05-01T10:00:00", "IMG_2.jpg": "2024-05-02T11:00:00", "2020-01-01--IMG_3.jpg": "2024-05-03T12:00:00",
             "2024-05-03--IMG_4.jpg": "2024-05-03T13:00:00"}
    monkeypatch.setattr(server, "folder_capture_dates", lambda folder: dates if folder == d else {})
    return d


def test_r84_rename_by_date_previews_then_renames_and_explains_every_skip(env, monkeypatch):
    d = dated_folder(env, monkeypatch)
    paths = [str(d / n) for n in ("IMG_1.JPG", "IMG_2.jpg", "2020-01-01--IMG_3.jpg", "2024-05-03--IMG_4.jpg", "nodate.jpg", "notes.txt", "sub")]
    before = sorted(f.name for f in d.iterdir())
    r = post(env, "/api/rename-by-date", paths=paths).get_json()
    assert sorted(f.name for f in d.iterdir()) == before and r["renamed"] == 0 and r["batch"] is None      # a preview changes nothing
    by = {i["name"]: i for i in r["items"]}
    assert by["IMG_1.JPG"]["status"] == "ready" and by["IMG_1.JPG"]["new_name"] == "2024-05-01--IMG_1.JPG"
    assert by["2020-01-01--IMG_3.jpg"]["new_name"] == "2024-05-03--IMG_3.jpg"                              # prefix replaced, not stacked
    assert by["2024-05-03--IMG_4.jpg"]["status"] == "already"
    assert by["IMG_2.jpg"]["status"] == "skipped" and "already exists" in by["IMG_2.jpg"]["reason"]
    assert by["nodate.jpg"]["reason"] == "no capture date in the file"
    assert by["notes.txt"]["reason"] == "not a photo or video" and by["sub"]["reason"] == "not a file"
    r = post(env, "/api/rename-by-date", paths=paths, apply=True).get_json()
    names = {f.name for f in d.iterdir()}
    assert r["renamed"] == 2 and r["batch"]
    assert {"2024-05-01--IMG_1.JPG", "2024-05-01--IMG_1.MOV", "2024-05-03--IMG_3.jpg", "IMG_2.jpg", "nodate.jpg"} <= names     # the Live video followed
    assert "IMG_1.MOV" not in names and (d / "2024-05-02--IMG_2.jpg").read_text() == "in the way"


def test_r84_rename_by_date_needs_write_and_stays_inside_the_allowlist(env, monkeypatch):
    (env.ro / "IMG_9.jpg").write_text("x")
    monkeypatch.setattr(server, "folder_capture_dates", lambda folder: {"IMG_9.jpg": "2024-05-01T10:00:00"})
    r = post(env, "/api/rename-by-date", paths=[str(env.ro / "IMG_9.jpg")], apply=True).get_json()
    assert r["items"][0]["status"] == "skipped" and "write" in r["items"][0]["reason"] and (env.ro / "IMG_9.jpg").exists()
    assert post(env, "/api/rename-by-date", paths=[str(env.outside / "secret.txt")]).status_code == 403
    assert post(env, "/api/rename-by-date", paths=[]).status_code == 400


def test_r85_a_bulk_rename_can_be_undone_and_says_what_cannot_go_back(env, monkeypatch):
    d = dated_folder(env, monkeypatch)
    r = post(env, "/api/rename-by-date", paths=[str(d / "IMG_1.JPG"), str(d / "2020-01-01--IMG_3.jpg")], apply=True).get_json()
    batches = env.client.get("/api/rename-batches").get_json()["batches"]
    assert [b["id"] for b in batches] == [r["batch"]] and batches[0]["count"] == 3
    (d / "2024-05-03--IMG_3.jpg").rename(d / "moved-on.jpg")               # the world moved on for one of them
    preview = post(env, "/api/rename-undo", id=r["batch"]).get_json()
    assert (d / "2024-05-01--IMG_1.JPG").exists() and preview["restored"] == 0
    done = post(env, "/api/rename-undo", id=r["batch"], apply=True).get_json()
    assert done["restored"] == 2 and (d / "IMG_1.JPG").exists() and (d / "IMG_1.MOV").exists()
    skipped = [i for i in done["items"] if i["status"] == "skipped"]
    assert len(skipped) == 1 and skipped[0]["reason"] == "no longer there"
    left = env.client.get("/api/rename-batches").get_json()["batches"]
    assert left[0]["count"] == 1                                             # only what could not go back is still offered
    (d / "moved-on.jpg").rename(d / "2024-05-03--IMG_3.jpg")
    assert post(env, "/api/rename-undo", id=r["batch"], apply=True).get_json()["restored"] == 1
    assert env.client.get("/api/rename-batches").get_json()["batches"] == []   # fully undone: not offered twice
    assert post(env, "/api/rename-undo", id=r["batch"]).status_code == 404
    assert post(env, "/api/rename-undo", id="../../etc").status_code == 400


# ------------------------------------------------------------- Live Photos
def test_r86_a_live_photo_is_one_entry_and_its_video_is_still_reachable_by_type(env):
    d = env.rw / "live"
    d.mkdir()
    for n in ("IMG_1.HEIC", "IMG_1.MOV", "IMG_2.jpg", "img_2.mov", "holiday.mov", "IMG_3.png", "IMG_3.mov", "IMG_4.JPG", "IMG_4.HEIC", "IMG_4.MOV"):
        (d / n).write_text(n)
    items = {i["name"]: i for i in env.client.get("/api/list", query_string={"path": str(d)}).get_json()}
    assert items["IMG_1.HEIC"]["live_photo"] == "IMG_1.MOV" and items["IMG_2.jpg"]["live_photo"] == "img_2.mov"
    assert "IMG_1.MOV" not in items and "img_2.mov" not in items
    assert "holiday.mov" in items and "IMG_3.mov" in items and "live_photo" not in items["IMG_3.png"]      # a PNG is not a Live still
    assert sum(1 for i in items.values() if i.get("live_photo") == "IMG_4.MOV") == 1                         # one video, one owner
    movs = [i["name"] for i in env.client.get("/api/list", query_string={"path": str(d), "type": "mov"}).get_json()]
    assert "IMG_1.MOV" in movs
    assert server.live_photo_video(d / "IMG_1.HEIC") == d / "IMG_1.MOV" and server.live_photo_video(d / "IMG_3.png") is None


# -------------------------------------------------------------------- junk
def test_r88_junk_is_listed_then_trashed_deepest_first_and_nothing_else(env):
    d = env.rw / "mac"
    (d / "__MACOSX" / "inner").mkdir(parents=True)
    (d / "__MACOSX" / "inner" / "._a").write_text("12345")
    (d / "deep" / "er").mkdir(parents=True)
    for rel in (".DS_Store", "deep/._photo.jpg", "deep/er/Thumbs.db", "deep/er/desktop.ini", "notes.DS_Store.txt", "deep/Icon", "__macosx.txt"):
        (d / rel).write_text("junk")
    r = post(env, "/api/cleanup-junk", path=str(d)).get_json()
    assert sorted(i["name"] for i in r["items"]) == [".DS_Store", "._photo.jpg", "Thumbs.db", "__MACOSX", "desktop.ini"]
    assert r["removed"] == 0 and (d / ".DS_Store").exists()                # a preview removes nothing
    assert next(i for i in r["items"] if i["name"] == "__MACOSX")["size"] == 5
    r = post(env, "/api/cleanup-junk", path=str(d), apply=True).get_json()
    assert r["removed"] == 5
    left = sorted(str(f.relative_to(d)) for f in d.rglob("*") if server.TRASH_DIR_NAME not in f.parts)
    assert left == ["__macosx.txt", "deep", "deep/Icon", "deep/er", "notes.DS_Store.txt"]
    trashed = {t["name"] for t in env.client.get("/api/trash").get_json()["items"]}
    assert trashed == {".DS_Store", "._photo.jpg", "Thumbs.db", "__MACOSX", "desktop.ini"}                 # restorable, not gone
    assert post(env, "/api/cleanup-junk", path=str(d)).get_json()["count"] == 0


def test_r88_junk_cleanup_needs_delete_and_a_folder(env):
    (env.ro / ".DS_Store").write_text("x")
    assert post(env, "/api/cleanup-junk", path=str(env.ro), apply=True).status_code == 403 and (env.ro / ".DS_Store").exists()
    assert post(env, "/api/cleanup-junk", path=str(env.rw / "a.txt")).status_code == 400
    (env.keep / "Thumbs.db").write_text("x")                              # nested entry without delete, under a root that has it
    r = post(env, "/api/cleanup-junk", path=str(env.rw), apply=True).get_json()
    assert (env.keep / "Thumbs.db").exists() and r["removed"] == 0


def test_r88_the_page_and_the_server_agree_on_what_junk_is():
    page = (server.BASE_DIR / "index.html").read_text()
    files = json.loads(page.split("const JUNK_FILES = ")[1].split(", JUNK_DIRS")[0].replace("'", '"').replace("\\\\r", "\\r"))
    dirs = json.loads(page.split("JUNK_DIRS = ")[1].split(";")[0].replace("'", '"'))
    # The page lists only the names that do not start with a dot: dot files are hidden already.
    assert set(files) == {n for n in server.JUNK_FILES if not n.startswith(".")}
    assert set(dirs) == {n for n in server.JUNK_DIRS if not n.startswith(".")}
