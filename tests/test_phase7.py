# summary: tests for phase 7 — one trash in the app's state folder with adoption of the old per-folder ones (R97), and Rotate for PNG, WebP and HEIC (R98).
import hashlib
import json

import pytest
from PIL import Image, PngImagePlugin

import server


def post(env, url, **body):
    return env.client.post(url, json=body)


def delete(env, path):
    return env.client.delete("/api/delete", query_string={"path": str(path)}).get_json()["trashed"]


# ------------------------------------------------------------------- trash
def test_r97_trash_is_in_the_state_folder_and_nothing_is_left_in_browsed_folders(env):
    (env.rw / "sub" / "deep").mkdir()
    (env.rw / "sub" / "deep" / "x.txt").write_text("x")
    ids = [delete(env, env.rw / "a.txt"), delete(env, env.rw / "sub")]
    root = server.trash_root()
    assert root == server.STATE_DIR / server.TRASH_DIR_NAME
    assert sorted(p.name for p in root.iterdir()) == sorted(ids)
    assert not list(env.tmp.glob("r*/**/" + server.TRASH_DIR_NAME))            # no trash folder inside any allowlisted folder
    assert env.client.post("/api/trash/restore", json={"id": ids[1]}).status_code == 200
    assert (env.rw / "sub" / "deep" / "x.txt").read_text() == "x" and (env.rw / "sub" / "b.txt").exists()


def test_r97_trash_parent_can_be_set_and_stays_unreachable_through_the_allowlist(env, monkeypatch):
    inside = env.rw / "appstate"
    inside.mkdir()
    monkeypatch.setenv("PCMANFM_TRASH_DIR", str(inside))
    tid = delete(env, env.rw / "a.txt")
    slot = inside / server.TRASH_DIR_NAME / tid
    assert (slot / "item").read_text().startswith("alpha")
    listing = [i["name"] for i in env.client.get("/api/list", query_string={"path": str(inside)}).get_json()]
    assert listing == []
    assert env.client.get("/api/read", query_string={"path": str(slot / "item")}).status_code == 403
    assert env.client.delete("/api/delete", query_string={"path": str(inside / server.TRASH_DIR_NAME), "permanent": "1"}).status_code == 403


def test_r97_items_in_an_old_per_folder_trash_are_adopted_not_lost(env):
    legacy = env.rw / server.TRASH_DIR_NAME
    slot = legacy / "20260101120000-0123abcd"
    slot.mkdir(parents=True)
    (slot / "item").write_text("old delete")
    (slot / "meta.json").write_text(json.dumps({"id": slot.name, "name": "old.txt", "original_path": str(env.rw / "old.txt"),
                                                "deleted_at": __import__("time").time(), "is_dir": False, "size": 10}))
    items = env.client.get("/api/trash").get_json()["items"]
    assert [i["id"] for i in items] == [slot.name]
    assert not legacy.exists() and (server.trash_root() / slot.name / "item").read_text() == "old delete"
    assert env.client.post("/api/trash/restore", json={"id": slot.name}).status_code == 200
    assert (env.rw / "old.txt").read_text() == "old delete"


def test_r97_an_old_trash_folder_holding_something_unrecognised_is_left_alone(env):
    legacy = env.rw / server.TRASH_DIR_NAME
    (legacy / "not-a-slot").mkdir(parents=True)
    (legacy / "not-a-slot" / "keep.txt").write_text("keep")
    env.client.get("/api/trash")
    assert (legacy / "not-a-slot" / "keep.txt").read_text() == "keep"


# ------------------------------------------------------------------ rotate
def gradient(mode, size=(6, 4)):
    im = Image.new("RGB", size)
    im.putdata([(x * 40, y * 60, (x + y) * 20) for y in range(size[1]) for x in range(size[0])])
    return im.convert(mode)


def turned(im, direction="right"):
    return im.transpose(Image.Transpose.ROTATE_270 if direction == "right" else Image.Transpose.ROTATE_90)


@pytest.mark.parametrize("mode", ["RGB", "RGBA", "L", "P"])
def test_r98_png_rotates_without_changing_a_pixel_and_keeps_its_metadata(env, mode):
    p = env.rw / "shot.png"
    src = gradient(mode)
    meta = PngImagePlugin.PngInfo()
    meta.add_text("Comment", "kept")
    meta.add_itxt("Título", "olá")
    exif = Image.Exif()
    exif[0x010F] = "TestCam"
    src.save(p, pnginfo=meta, dpi=(144, 144), icc_profile=b"fake-profile-bytes", exif=exif)
    with Image.open(p) as im:
        before = im.copy()
    r = post(env, "/api/rotate-image", path=str(p), direction="right").get_json()
    assert r["status"] == "ok" and r["reencoded"] is False and r["backup"] is None
    with Image.open(p) as im:
        assert im.mode == before.mode and im.tobytes() == turned(before).tobytes() and im.getpalette() == before.getpalette()
        assert im.text["Comment"] == "kept" and im.text["Título"] == "olá"
        assert im.info["icc_profile"] == b"fake-profile-bytes" and round(im.info["dpi"][0]) == 144
        assert im.getexif()[0x010F] == "TestCam"
    assert post(env, "/api/rotate-image", path=str(p), direction="left").status_code == 200
    with Image.open(p) as im:
        assert im.tobytes() == before.tobytes()
    assert env.client.get("/api/trash").get_json()["items"] == []            # a lossless rotate needs no backup
    assert [f.name for f in env.rw.iterdir() if f.name.startswith(".pcmanfm-")] == []


def test_r98_png_colour_chunks_survive(env):
    p = env.rw / "g.png"
    extra = PngImagePlugin.PngInfo()
    extra.add(b"gAMA", (45455).to_bytes(4, "big"))
    extra.add(b"sRGB", b"\x00")
    gradient("RGB").save(p, pnginfo=extra)
    assert post(env, "/api/rotate-image", path=str(p)).status_code == 200
    with Image.open(p) as im:
        assert abs(im.info["gamma"] - 0.45455) < 1e-6 and im.info["srgb"] == 0


def test_r98_lossless_webp_is_exact_and_lossy_webp_keeps_the_original_in_the_trash(env):
    exif = Image.Exif()
    exif[0x010F] = "TestCam"
    exact = env.rw / "exact.webp"
    gradient("RGBA").save(exact, lossless=True, exif=exif)
    with Image.open(exact) as im:
        before = im.copy()
    r = post(env, "/api/rotate-image", path=str(exact)).get_json()
    assert r["reencoded"] is False and r["backup"] is None
    with Image.open(exact) as im:
        assert im.tobytes() == turned(before).tobytes() and im.getexif()[0x010F] == "TestCam"

    lossy = env.rw / "photo.webp"
    gradient("RGB", (64, 32)).save(lossy, quality=80, exif=exif)
    original = hashlib.sha256(lossy.read_bytes()).hexdigest()
    r = post(env, "/api/rotate-image", path=str(lossy)).get_json()
    assert r["reencoded"] is True and r["backup"]
    with Image.open(lossy) as im:
        assert im.size == (32, 64) and im.getexif()[0x010F] == "TestCam"
    kept = server.trash_root() / r["backup"] / "item"
    assert hashlib.sha256(kept.read_bytes()).hexdigest() == original       # the untouched original is restorable
    item = env.client.get("/api/trash").get_json()["items"][0]
    assert item["original_path"] == str(lossy)


def test_r98_animated_images_and_read_only_folders_are_refused_unchanged(env):
    anim = env.rw / "anim.webp"
    gradient("RGB").save(anim, save_all=True, append_images=[gradient("RGB").rotate(180)], duration=100)
    digest = hashlib.sha256(anim.read_bytes()).hexdigest()
    assert post(env, "/api/rotate-image", path=str(anim)).status_code == 415
    assert hashlib.sha256(anim.read_bytes()).hexdigest() == digest
    gradient("RGB").save(env.ro / "r.png")
    assert post(env, "/api/rotate-image", path=str(env.ro / "r.png")).status_code == 403
    (env.rw / "broken.png").write_bytes(b"not a png")
    assert post(env, "/api/rotate-image", path=str(env.rw / "broken.png")).status_code == 415
    assert (env.rw / "broken.png").read_bytes() == b"not a png"
    assert [f.name for f in env.rw.iterdir() if f.name.startswith(".pcmanfm-")] == []


@pytest.mark.skipif(not server.HEIC_OK, reason="pillow-heif is not installed")
def test_r98_heic_rotates_keeps_its_metadata_and_the_original(env):
    p = env.rw / "IMG_1.heic"
    exif = Image.Exif()
    exif[0x010F] = "TestCam"
    exif.get_ifd(0x8769)[0x9003] = "2024:05:01 14:22:10"
    gradient("RGB", (64, 32)).save(p, format="HEIF", quality=90, exif=exif.tobytes())
    original = hashlib.sha256(p.read_bytes()).hexdigest()
    r = post(env, "/api/rotate-image", path=str(p), direction="left").get_json()
    assert r.get("reencoded") is True and r["backup"], r
    with Image.open(p) as im:
        assert im.size == (32, 64) and im.getexif()[0x010F] == "TestCam"
        assert im.getexif().get_ifd(0x8769)[0x9003] == "2024:05:01 14:22:10"
    assert hashlib.sha256((server.trash_root() / r["backup"] / "item").read_bytes()).hexdigest() == original
    assert env.client.get("/api/meta", query_string={"path": str(p)}).get_json()["capture"]["date"] == "2024-05-01T14:22:10"


def test_r98_viewer_page_offers_rotate_for_the_new_formats(env):
    gradient("RGB").save(env.rw / "shot.png")
    html = env.client.get("/api/file-view", query_string={"path": str(env.rw / "shot.png")}).get_data(as_text=True)
    assert html.count('action="/api/file-view/rotate"') == 2
    r = env.client.post("/api/file-view/rotate", data={"path": str(env.rw / "shot.png"), "direction": "right"})
    assert r.status_code == 303
    with Image.open(env.rw / "shot.png") as im:
        assert im.size == (4, 6)
