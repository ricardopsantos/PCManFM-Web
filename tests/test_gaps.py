# summary: tests for the gaps found in the 2026-10-12 review — find by the date taken (R126), upload and zip ceilings (R127), folder types (R128), deleting only a Live Photo's video (R129), swipe, PDFs in the viewer, phone field size and full size (R130-R133).
import re
from pathlib import Path

from PIL import Image

import server

PAGE = (Path(server.__file__).parent / "index.html").read_text()
ROOT = Path(server.__file__).parent


def photo(path, when):
    exif = Image.Exif()
    if when:
        exif.get_ifd(0x8769)[0x9003] = when
    Image.new("RGB", (8, 8), (10, 20, 30)).save(path, exif=exif)
    return path


# ------------------------------------------------- R126 by the date taken
def by_date(env, **q):
    r = env.client.get("/api/by-date", query_string=q)
    return r.status_code, r.get_json()


def test_r126_by_date_capture_uses_the_date_in_the_file_not_the_file_systems(env):
    photo(env.rw / "july.jpg", "2019:07:15 10:00:00")
    photo(env.rw / "sub" / "august.jpg", "2019:08:31 23:59:59")
    photo(env.rw / "later.jpg", "2020:01:02 08:00:00")
    photo(env.rw / "nodate.jpg", None)
    # Copied just now: the file system says "today" for every one of them.
    code, body = by_date(env, field="capture", **{"from": "2019-07-01", "to": "2019-08-31"})
    assert code == 200 and body["field"] == "capture"
    assert [e["name"] for e in body["entries"]] == ["august.jpg", "july.jpg"]        # newest first, last day included
    assert body["entries"][0]["capture"] == "2019-08-31T23:59:59" and body["matched"] == 2
    assert not body["truncated"] and not body["timed_out"]
    # the same days asked of the modification date find none of them
    code, body = by_date(env, **{"from": "2019-07-01", "to": "2019-08-31"})
    assert code == 200 and body["entries"] == [] and body["field"] == "mtime"


def test_r126_by_date_capture_ignores_files_without_a_camera_date_and_other_kinds(env):
    photo(env.rw / "dated.jpg", "2021:03:03 12:00:00")
    photo(env.rw / "nodate.jpg", None)
    (env.rw / "note.txt").write_text("2021-03-03")
    _, body = by_date(env, field="capture", **{"from": "2021-03-03", "to": "2021-03-03"})
    assert [e["name"] for e in body["entries"]] == ["dated.jpg"]


def test_r126_by_date_capture_can_be_limited_to_a_folder_and_respects_the_allowlist(env):
    photo(env.rw / "a.jpg", "2022:05:05 10:00:00")
    photo(env.rw / "sub" / "b.jpg", "2022:05:05 11:00:00")
    photo(env.outside / "c.jpg", "2022:05:05 12:00:00")
    _, body = by_date(env, field="capture", path=str(env.rw / "sub"), **{"from": "2022-05-05", "to": "2022-05-05"})
    assert [e["name"] for e in body["entries"]] == ["b.jpg"]
    _, body = by_date(env, field="capture", **{"from": "2022-05-05", "to": "2022-05-05"})
    assert sorted(e["name"] for e in body["entries"]) == ["a.jpg", "b.jpg"]            # not the one outside the allowlist
    assert by_date(env, field="capture", path=str(env.outside), **{"from": "2022-05-05"})[0] == 403


def test_r126_by_date_capture_checks_its_dates(env):
    assert by_date(env, field="capture", **{"from": "yesterday"})[0] == 400
    assert by_date(env, field="capture", **{"from": "2022-05-05", "to": "2022-05-01"})[0] == 400
    assert by_date(env, field="capture", **{"from": "2022-13-45"})[0] == 400


def test_r126_the_page_asks_for_the_date_taken_by_default():
    assert re.search(r"'/api/by-date', \{params: \{[^}]*field:", PAGE)
    assert "Date taken" in PAGE and "Date modified" in PAGE


# ------------------------------------------------------- R127 ceilings
def test_r127_defaults_match_explorers_and_the_flask_cap_follows():
    src = (ROOT / "server.py").read_text()
    assert re.search(r'"PCMANFM_MAX_UPLOAD_MB", 102400\)', src) and re.search(r'"PCMANFM_MAX_ZIP_MB", 12288\)', src)
    assert server.app.config["MAX_CONTENT_LENGTH"] == server.MAX_UPLOAD_MB * 1024 * 1024


def test_r127_a_zip_over_the_ceiling_is_refused_with_413(env, monkeypatch):
    monkeypatch.setattr(server, "MAX_ZIP_MB", 0)
    r = env.client.get("/api/zip", query_string={"path": str(env.rw)})
    assert r.status_code == 413


# ----------------------------------------------------- R128 folder types
def types(env, path, **q):
    r = env.client.get("/api/folder-types", query_string={"path": str(path), **q})
    return r.status_code, r.get_json()


def test_r128_folder_types_name_what_each_subfolder_holds_somewhere_beneath(env):
    for rel in ("pics/a.jpg", "pics/deep/er/v.mp4", "docs/n.txt", "docs/p.pdf", "mix/s.zip", "mix/m.mp3", "empty/.keep"):
        (env.rw / rel).parent.mkdir(parents=True, exist_ok=True)
        (env.rw / rel).write_text("x")
    (env.rw / "empty" / ".keep").unlink()
    code, body = types(env, env.rw)
    assert code == 200 and body["path"] == str(env.rw) and not body["truncated"] and not body["timed_out"]
    f = body["folders"]
    assert f["pics"] == ["image", "video"]
    assert f["docs"] == ["document", "text"]                  # a PDF counts as a document
    assert f["mix"] == ["archive", "audio"]
    assert f["empty"] == []
    assert f["sub"] == ["text"] and f["keep"] == ["text"]     # the folders the fixture already has
    assert "a.txt" not in f                                   # files are not folders


def test_r128_folder_types_leave_out_excluded_hidden_and_build_folders_and_keep_the_budget(env, monkeypatch):
    for rel in ("cache/x.jpg", "node_modules/y.jpg", "real/z.jpg"):
        (env.rw / rel).parent.mkdir(parents=True, exist_ok=True)
        (env.rw / rel).write_text("x")
    monkeypatch.setattr(server, "SCAN_EXCLUDE_NAMES", frozenset({"cache"}))
    f = types(env, env.rw)[1]["folders"]
    assert "cache" not in f and "node_modules" not in f and f["real"] == ["image"]
    for i in range(5):
        (env.rw / "real" / f"{i}.txt").write_text("x")
    monkeypatch.setattr(server, "MAX_FOLDER_TYPES_ENTRIES", 2)
    body = types(env, env.rw)[1]
    assert body["truncated"] is True


def test_r128_folder_types_obey_the_allowlist(env):
    assert types(env, env.outside)[0] == 403
    assert types(env, env.rw / "a.txt")[0] == 400
    (env.rw / "keep" / "inner").mkdir()
    (env.rw / "keep" / "inner" / "p.png").write_text("x")
    assert types(env, env.rw / "keep")[1]["folders"] == {"inner": ["image"]}


def test_r128_the_page_filters_folders_by_what_they_hold():
    assert "/api/folder-types" in PAGE and "FILE_KINDS" in PAGE


# --------------------------------------------- R129 delete only the video
def test_r129_deleting_the_video_of_a_live_photo_keeps_the_photo_and_is_restorable(env):
    (env.rw / "IMG_1.JPG").write_text("still")
    (env.rw / "IMG_1.MOV").write_text("motion")
    listing = env.client.get("/api/list", query_string={"path": str(env.rw)}).get_json()
    still = next(i for i in listing if i["name"] == "IMG_1.JPG")
    assert still["live_photo"] == "IMG_1.MOV" and not any(i["name"] == "IMG_1.MOV" for i in listing)
    r = env.client.delete("/api/delete", query_string={"path": str(env.rw / "IMG_1.MOV")})
    assert r.status_code == 200 and r.get_json()["trashed"]
    listing = env.client.get("/api/list", query_string={"path": str(env.rw)}).get_json()
    still = next(i for i in listing if i["name"] == "IMG_1.JPG")
    assert "live_photo" not in still and (env.rw / "IMG_1.JPG").exists()
    tid = r.get_json()["trashed"]
    assert env.client.post("/api/trash/restore", json={"id": tid}).status_code == 200
    assert next(i for i in env.client.get("/api/list", query_string={"path": str(env.rw)}).get_json() if i["name"] == "IMG_1.JPG")["live_photo"] == "IMG_1.MOV"


def test_r129_the_page_offers_it_only_where_delete_is_granted():
    assert "Delete Live Photo Video" in PAGE and "deleteLiveVideo" in PAGE
    assert re.search(r"live_photo && can\(dirName\([^)]*\), 'delete'\)", PAGE)


# ------------------------------------------------------ R130 swipe / R131
def test_r130_swipe_changes_file_in_a_viewer_with_arrows():
    assert "touchend" in PAGE and "swipe" in PAGE.lower()
    assert re.search(r"data-nav=\"' \+ \(dx < 0 \? '1' : '-1'\)", PAGE)


def test_r131_a_pdf_opens_in_the_viewer_and_takes_part_in_previous_and_next():
    assert "function viewPdf" in PAGE
    assert re.search(r"it\.media === 'pdf'\) return showFile\(it, viewPdf\)", PAGE)
    viewable = re.search(r"const viewable = i => ([^\n]+)", PAGE).group(1)
    assert "'pdf'" not in viewable


# ----------------------------------------------------------- R132 phone
def test_r132_phone_fields_are_16px_so_ios_does_not_zoom():
    media = PAGE[PAGE.index("@media (max-width:768px){\n  #sidebtn,#selbtn{display:flex}"):PAGE.index("</style>")]
    for sel in ("input,select,textarea", "#filterbar input", "#ed textarea"):
        assert re.search(re.escape(sel) + r"[^{}]*\{[^}]*font-size:16px", media), sel


# ---------------------------------------------------------- R133 full size
def make_image(env, name="p.png"):
    Image.new("RGB", (40, 30)).save(env.rw / name)
    return env.rw / name


def view(env, path, **q):
    return env.client.get("/api/file-view", query_string={"path": str(path), **q}).get_data(as_text=True)


def test_r133_the_viewer_page_fits_a_photo_and_can_show_it_at_its_own_size(env):
    p = make_image(env)
    fitted = view(env, p)
    assert '<main class="media">' in fitted and ">Full size</a>" in fitted and "full=1" in fitted
    full = view(env, p, full="1")
    assert '<main class="media full">' in full and ">Fit</a>" in full
    assert "main.full img{max-width:none;max-height:none" in full


def test_r133_the_choice_follows_previous_and_next_and_only_photos_have_it(env):
    a = make_image(env, "a.png")
    full = view(env, a, full="1")
    assert re.search(r'href="/api/file-view\?path=[^"]+&amp;full=1" title="Next', full)
    assert "&amp;full=1" not in view(env, a).split("</header>")[0].split("Next")[0]
    text = view(env, env.rw / "a.txt", full="1")
    assert "Full size" not in text and ">Fit<" not in text and "&amp;full=1" not in text


def test_r133_the_in_app_viewer_has_a_full_size_button():
    assert "'Full Size'" in PAGE and "'Fit'" in PAGE
