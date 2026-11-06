# summary: tests for phase 9 — archive contents without extracting (R106), folder size by child (R107), full photo and video metadata (R108), creation-date sorting and "recently created" (R109).
import gzip
import io
import os
import shutil
import subprocess
import tarfile
import time
import zipfile

import pytest
from PIL import Image
from PIL.TiffImagePlugin import IFDRational as Rational

import server


def get(env, url, **q):
    return env.client.get(url, query_string=q)


# ----------------------------------------------------------------- archives
def test_r106_zip_and_tar_contents_are_listed_without_extracting(env):
    z = env.rw / "bundle.zip"
    with zipfile.ZipFile(z, "w") as zf:
        zf.writestr("docs/", "")
        zf.writestr("docs/a.txt", "x" * 1000)
        zf.writestr("b.bin", "y" * 24)
    r = get(env, "/api/archive", path=str(z)).get_json()
    assert r["kind"] == "zip" and r["count"] == 3 and r["uncompressed"] == 1024 and r["truncated"] is False
    assert {"name": "docs", "size": None, "is_dir": True} in r["entries"] and {"name": "docs/a.txt", "size": 1000, "is_dir": False} in r["entries"]
    for name, mode in (("plain.tar", "w"), ("packed.tar.gz", "w:gz"), ("short.tgz", "w:gz")):
        t = env.rw / name
        with tarfile.open(t, mode) as tf:
            data = b"z" * 300
            info = tarfile.TarInfo("inner/c.txt")
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
        r = get(env, "/api/archive", path=str(t)).get_json()
        assert r["kind"] == "tar" and r["count"] == 1 and r["uncompressed"] == 300 and r["entries"][0]["name"] == "inner/c.txt"
    assert sorted(p.name for p in env.rw.iterdir() if p.is_dir()) == ["keep", "sub"]      # nothing was unpacked


def test_r106_a_bare_gz_is_named_but_never_inflated_to_learn_its_size(env):
    g = env.rw / "access.log.gz"
    with gzip.open(g, "wb") as fh:
        fh.write(b"0" * 5_000_000)
    r = get(env, "/api/archive", path=str(g)).get_json()
    assert r["kind"] == "compressed" and r["entries"] == [{"name": "access.log", "size": None, "is_dir": False}] and r["uncompressed"] is None


def test_r106_long_listings_are_cut_and_say_so_and_meta_carries_the_totals(env, monkeypatch):
    z = env.rw / "many.zip"
    with zipfile.ZipFile(z, "w") as zf:
        for i in range(50):
            zf.writestr(f"f{i}.txt", "ab")
    monkeypatch.setattr(server, "MAX_ARCHIVE_LIST", 10)
    r = get(env, "/api/archive", path=str(z)).get_json()
    assert len(r["entries"]) == 10 and r["count"] == 50 and r["uncompressed"] == 100 and r["truncated"] is True
    assert get(env, "/api/meta", path=str(z)).get_json()["archive"] == {"entries": 50, "uncompressed": 100}


def test_r106_not_an_archive_outside_and_denied_are_refused(env):
    (env.rw / "fake.zip").write_text("not a zip")
    (env.rw / "fake.tar.gz").write_text("not a tarball")
    assert get(env, "/api/archive", path=str(env.rw / "fake.zip")).status_code == 415
    assert get(env, "/api/archive", path=str(env.rw / "fake.tar.gz")).status_code == 415
    assert get(env, "/api/archive", path=str(env.rw / "a.txt")).status_code == 415
    assert get(env, "/api/archive", path=str(env.rw / "sub")).status_code == 400
    assert get(env, "/api/archive", path=str(env.outside / "secret.txt")).status_code == 403
    assert "archive" not in get(env, "/api/meta", path=str(env.rw / "fake.zip")).get_json()


@pytest.mark.skipif(not (shutil.which("lsar") and shutil.which("unar")), reason="needs unar")
def test_r106_7z_contents_are_listed_through_lsar(env):
    src = os.path.join(os.path.dirname(__file__), "fixtures", "plain.7z")
    shutil.copy(src, env.rw / "plain.7z")
    r = get(env, "/api/archive", path=str(env.rw / "plain.7z")).get_json()
    assert r["kind"] == "7z" and r["count"] >= 1 and r["uncompressed"] is not None


# -------------------------------------------------------------- folder size
def test_r107_every_child_is_sized_biggest_first_with_a_total(env):
    (env.rw / "sub" / "deep").mkdir()
    (env.rw / "sub" / "deep" / "big.bin").write_bytes(b"0" * 5000)
    (env.rw / "mid.bin").write_bytes(b"0" * 2000)
    r = get(env, "/api/usage", path=str(env.rw), children="1").get_json()
    rows = [(c["name"], c["bytes"], c["is_dir"]) for c in r["children"]]
    assert rows[0] == ("sub", 5006, True) and rows[1] == ("mid.bin", 2000, False)
    assert [c["name"] for c in r["children"]] == ["sub", "mid.bin", "a.txt", "keep"]
    assert r["bytes"] == sum(c["bytes"] for c in r["children"]) == 5006 + 2000 + 18 + 5
    assert r["truncated"] is False and not any(c["partial"] for c in r["children"])
    # The plain total (Properties) still answers as before.
    assert get(env, "/api/usage", path=str(env.rw)).get_json()["bytes"] == r["bytes"]


def test_r107_a_child_cut_short_is_still_listed_as_partial_and_starves_no_other(env, monkeypatch):
    for i in range(30):
        (env.rw / "sub" / f"f{i}.bin").write_bytes(b"0" * 10)
    (env.rw / "zz").mkdir()
    (env.rw / "zz" / "one.bin").write_bytes(b"0" * 7)
    monkeypatch.setattr(server, "MAX_WALK_ENTRIES", 10)
    r = get(env, "/api/usage", path=str(env.rw), children="1").get_json()
    by = {c["name"]: c for c in r["children"]}
    assert set(by) == {"sub", "zz", "a.txt", "keep"}
    assert by["sub"]["partial"] is True and 0 < by["sub"]["bytes"] < 306
    assert by["zz"]["partial"] is False and by["zz"]["bytes"] == 7 and r["truncated"] is True


def test_r107_denied_names_and_unreadable_entries_are_not_listed(env):
    (env.rw / ".ssh").mkdir()
    (env.rw / ".ssh" / "id_rsa").write_text("k" * 100)
    names = [c["name"] for c in get(env, "/api/usage", path=str(env.rw), children="1").get_json()["children"]]
    assert ".ssh" not in names
    assert get(env, "/api/usage", path=str(env.outside), children="1").status_code == 403


# ------------------------------------------------------------ full metadata
def photo(path, **kw):
    im = Image.new("RGB", (64, 48), (200, 30, 30))
    exif = im.getexif()
    exif[0x010F], exif[0x0110], exif[0x0131], exif[0x013B] = "TestCam", "Model X", "Firmware 1.2", "Ana"
    sub = exif.get_ifd(0x8769)
    sub[0x9003], sub[0x829A], sub[0x829D], sub[0x8827], sub[0x920A] = "2024:05:01 14:22:10", Rational(1, 250), Rational(28, 10), 400, Rational(50, 1)
    sub[0x927C] = bytes(range(256)) * 4                                   # a MakerNote: opaque binary
    gps = exif.get_ifd(0x8825)
    gps[1], gps[2], gps[3], gps[4] = "N", (Rational(38, 1), Rational(43, 1), Rational(2028, 100)), "W", (Rational(9, 1), Rational(8, 1), Rational(2148, 100))
    im.save(path, exif=exif, **kw)


def test_r108_every_exif_tag_is_returned_wanted_ones_first_and_json_safe(env):
    img = env.rw / "shot.jpg"
    photo(img)
    before = (img.read_bytes(), img.stat().st_mtime_ns)
    m = get(env, "/api/meta", path=str(img)).get_json()["image"]
    tags = dict(m["tags"])
    order = [n for n, _ in m["tags"]]
    assert tags["Make"] == "TestCam" and tags["Model"] == "Model X" and tags["DateTimeOriginal"] == "2024:05:01 14:22:10"
    assert tags["ExposureTime"] == "1/250 s" and tags["FNumber"] == "2.8" and tags["ISOSpeedRatings"] == "400" and tags["FocalLength"] == "50"
    assert tags["Software"] == "Firmware 1.2" and tags["Artist"] == "Ana"                   # not in the old short list
    assert tags["MakerNote"] == "<1024 bytes>"
    assert tags["GPSLatitude"].startswith("38° 43′ 20.28″ N") and tags["GPSLongitude"].endswith("W")
    wanted = [n for n in server.PRIORITY_TAGS if n in tags]
    assert order[:len(wanted)] == wanted and order[len(wanted):] == sorted(order[len(wanted):])
    assert m["exif"]["Make"] == "TestCam" and (m["width"], m["height"]) == (64, 48)
    assert (img.read_bytes(), img.stat().st_mtime_ns) == before                              # reading never touches the file


def test_r108_a_damaged_image_gives_no_tags_and_no_error(env):
    (env.rw / "broken.jpg").write_bytes(b"\xff\xd8\xff not really")
    r = get(env, "/api/meta", path=str(env.rw / "broken.jpg"))
    assert r.status_code == 200 and r.get_json()["image"] == {}


needs_ffmpeg = pytest.mark.skipif(not (shutil.which("ffmpeg") and shutil.which("ffprobe")), reason="needs ffmpeg")


def clip(path, rotate=None):
    cmd = ["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=10:duration=2",
           "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"]
    if rotate:
        cmd += ["-metadata:s:v:0", f"rotate={rotate}"]
    subprocess.run(cmd + [str(path)], check=True)


@needs_ffmpeg
def test_r108_a_video_reports_duration_size_as_shown_and_codecs(env):
    clip(env.rw / "v.mp4")
    v = get(env, "/api/meta", path=str(env.rw / "v.mp4")).get_json()["video"]
    assert 1.8 <= v["duration"] <= 2.3 and (v["width"], v["height"]) == (320, 240)
    assert v["codec"] == "h264" and v["audio"] == "aac" and v["fps"] == 10 and v["bitrate"] > 0


@needs_ffmpeg
def test_r108_a_live_photo_also_describes_its_video(env):
    photo(env.rw / "IMG_7.JPG")
    clip(env.rw / "IMG_7.MOV")
    m = get(env, "/api/meta", path=str(env.rw / "IMG_7.JPG")).get_json()
    assert m["live_video"]["name"] == "IMG_7.MOV" and m["live_video"]["codec"] == "h264" and m["live_video"]["size"] > 0
    assert "live_video" not in get(env, "/api/meta", path=str(env.rw / "a.txt")).get_json()


def test_r108_without_ffprobe_a_video_still_has_its_file_details(env, monkeypatch):
    (env.rw / "v.mp4").write_bytes(b"\x00" * 64)
    monkeypatch.setattr(server.shutil, "which", lambda name: None)
    m = get(env, "/api/meta", path=str(env.rw / "v.mp4")).get_json()
    assert m["video"] == {} and m["size"] == 64


# ------------------------------------------------------------ creation date
def test_r109_listings_carry_ctime_and_recent_can_ask_for_recently_created(env):
    old = env.rw / "old-but-just-arrived.txt"
    old.write_text("x")
    os.utime(old, (time.time() - 90 * 86400,) * 2)                     # modified long ago, but it landed here just now
    row = next(i for i in get(env, "/api/list", path=str(env.rw)).get_json() if i["name"] == old.name)
    assert row["ctime"] > row["mtime"] + 80 * 86400
    modified = [e["name"] for e in get(env, "/api/recent", hours=24).get_json()["entries"]]
    created = get(env, "/api/recent", hours=24, field="ctime").get_json()["entries"]
    assert old.name not in modified and old.name in [e["name"] for e in created]
    assert [e["ctime"] for e in created] == sorted((e["ctime"] for e in created), reverse=True)
