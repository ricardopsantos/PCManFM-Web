# summary: tests for phase 3 — encrypt/decrypt via a fake Drop2Vault, RAR/7z extraction, office/HEIC/video previews; tool-dependent tests skip when the tool is missing (R63-R72).
import io
import json
import shutil
import subprocess
import threading
import zipfile
from pathlib import Path

import pytest

import server

FIX = Path(__file__).parent / "fixtures"
need_unar = pytest.mark.skipif(not (shutil.which("unar") and shutil.which("lsar")), reason="unar not installed")
need_soffice = pytest.mark.skipif(not shutil.which("soffice"), reason="LibreOffice not installed")
need_ffmpeg = pytest.mark.skipif(not (shutil.which("ffmpeg") and shutil.which("ffprobe")), reason="ffmpeg not installed")


# ------------------------------------------------------------ fake Drop2Vault

class FakeVault:
    """Stands in for Drop2Vault's /process: 'encrypts' by wrapping what it got
    in a zip, 'decrypts' by returning the single file or, for a folder, the
    zip-with-one-root shape the real service produces."""
    mode = "ok"

    @staticmethod
    def app(environ, start_response):
        from werkzeug.wrappers import Request, Response
        files = Request(environ).files.getlist("files")

        def reply(code, body, name):
            return Response(body, status=code, headers={"Content-Disposition": f'attachment; filename="{name}"'})(environ, start_response)
        if FakeVault.mode == "fail":
            return reply(500, b"vault exploded", "x")
        first = files[0]
        if first.filename.endswith(".crypt.tar"):
            data = first.read()
            names = zipfile.ZipFile(io.BytesIO(data)).namelist()
            if len(names) == 1 and "/" not in names[0]:
                return reply(200, zipfile.ZipFile(io.BytesIO(data)).read(names[0]), names[0])
            if FakeVault.mode == "evil":
                out = io.BytesIO()
                with zipfile.ZipFile(out, "w") as z:
                    z.writestr("root/../../outside/pwn.txt", "pwn")
                return reply(200, out.getvalue(), "root.zip")
            return reply(200, data, names[0].split("/")[0] + ".zip")
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w") as z:
            for f in files:
                z.writestr(f.filename, f.read())
        return reply(200, out.getvalue(), "whatever.crypt.tar")


@pytest.fixture
def vault(monkeypatch):
    from werkzeug.serving import make_server
    srv = make_server("127.0.0.1", 0, FakeVault.app, threaded=True)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    monkeypatch.setattr(server, "DROP2VAULT_URL", f"http://127.0.0.1:{srv.server_port}")
    FakeVault.mode = "ok"
    yield srv
    srv.shutdown()


def test_r63_encrypt_is_refused_when_not_configured(env):
    r = env.client.post("/api/encrypt", json={"path": str(env.rw / "a.txt")})
    assert r.status_code == 501 and not (env.rw / "a.crypt.tar").exists()
    assert env.client.get("/api/version").get_json()["features"]["encrypt"] is False


def test_r64_encrypt_file_folder_and_selection(env, vault):
    c = env.client
    r = c.post("/api/encrypt", json={"path": str(env.rw / "a.txt")})
    assert r.status_code == 200 and r.get_json()["name"] == "a.crypt.tar"
    assert zipfile.ZipFile(env.rw / "a.crypt.tar").namelist() == ["a.txt"]
    assert c.post("/api/encrypt", json={"path": str(env.rw / "a.txt")}).status_code == 409
    (env.rw / "sub" / ".env").write_text("SECRET")
    r = c.post("/api/encrypt", json={"path": str(env.rw / "sub")})
    assert r.get_json()["name"] == "sub.crypt.tar" and (env.rw / "sub.crypt.tar").exists()
    assert zipfile.ZipFile(env.rw / "sub.crypt.tar").namelist() == ["sub/b.txt"]      # denylisted file left out
    r = c.post("/api/encrypt", json={"path": str(env.rw), "names": ["a.txt", "sub"]})
    assert r.get_json()["name"] == "rw-selection.crypt.tar"
    assert sorted(zipfile.ZipFile(env.rw / "rw-selection.crypt.tar").namelist()) == ["rw/a.txt", "rw/sub/b.txt"]
    assert c.post("/api/encrypt", json={"path": str(env.ro / "r.txt")}).status_code == 403   # nowhere writable to put it
    assert c.post("/api/encrypt", json={"path": str(env.outside / "secret.txt")}).status_code == 403


def test_r65_decrypt_restores_a_file_or_a_real_folder(env, vault):
    c = env.client
    c.post("/api/encrypt", json={"path": str(env.rw / "a.txt")})
    c.post("/api/encrypt", json={"path": str(env.rw / "sub")})
    original = (env.rw / "a.txt").read_bytes()
    assert c.post("/api/decrypt", json={"path": str(env.rw / "a.crypt.tar")}).status_code == 409   # a.txt is still there
    (env.rw / "a.txt").unlink()
    r = c.post("/api/decrypt", json={"path": str(env.rw / "a.crypt.tar")})
    assert r.get_json() == {"status": "ok", "name": "a.txt", "path": str(env.rw / "a.txt"), "is_dir": False}
    assert (env.rw / "a.txt").read_bytes() == original
    shutil.rmtree(env.rw / "sub")
    r = c.post("/api/decrypt", json={"path": str(env.rw / "sub.crypt.tar")})
    assert r.get_json()["is_dir"] is True and (env.rw / "sub" / "b.txt").read_text() == "bravo\n"
    assert c.post("/api/decrypt", json={"path": str(env.rw / "a.txt")}).status_code == 400


def test_r66_vault_failures_are_clean_and_leave_nothing_behind(env, vault):
    c = env.client
    c.post("/api/encrypt", json={"path": str(env.rw / "sub")})
    shutil.rmtree(env.rw / "sub")
    FakeVault.mode = "evil"
    assert c.post("/api/decrypt", json={"path": str(env.rw / "sub.crypt.tar")}).status_code == 400
    assert not (env.outside / "pwn.txt").exists() and not (env.rw / "root").exists()
    FakeVault.mode = "fail"
    r = c.post("/api/encrypt", json={"path": str(env.rw / "a.txt")})
    assert r.status_code == 502 and "vault exploded" in r.get_json()["error"] and not (env.rw / "a.crypt.tar").exists()
    vault.shutdown()
    vault.server_close()
    assert c.post("/api/encrypt", json={"path": str(env.rw / "a.txt")}).status_code == 502
    spool = server.STATE_DIR / "upload-tmp"
    assert not spool.exists() or [p.name for p in spool.iterdir()] == []


# -------------------------------------------------------------------- RAR/7z

@need_unar
def test_r67_7z_extracts_like_a_zip(env):
    c = env.client
    shutil.copy(FIX / "plain.7z", env.rw / "plain.7z")
    r = c.post("/api/extract", json={"path": str(env.rw / "plain.7z")})
    assert r.status_code == 200 and r.get_json()["extracted"] == 2
    assert (env.rw / "plain" / "dir" / "x.txt").read_text() == "x\n" and (env.rw / "plain" / "y.txt").exists()
    assert c.post("/api/extract", json={"path": str(env.rw / "plain.7z"), "dest": str(env.rw / "plain")}).status_code == 409
    assert not [p for p in (env.rw / "plain").rglob(".pcmanfm-extract-*")]
    r = c.post("/api/extract", json={"path": str(env.rw / "plain.7z"), "dest": str(env.rw / "sub"), "flatten": True})
    assert r.status_code == 200 and (env.rw / "sub" / "dir" / "x.txt").exists()      # two top-level entries: flatten has no wrapper to drop (R112)
    assert c.post("/api/extract", json={"path": str(env.rw / "plain.7z"), "dest": str(env.ro)}).status_code == 403


@need_unar
def test_r68_7z_with_links_or_a_password_is_refused(env, monkeypatch):
    c = env.client
    for name, code in (("link.7z", 400), ("locked.7z", 415), ("locked-names-visible.7z", 415)):
        shutil.copy(FIX / name, env.rw / name)
        r = c.post("/api/extract", json={"path": str(env.rw / name)})
        assert r.status_code == code, (name, r.get_json())
        assert not (env.rw / name[:-3]).exists()
    shutil.copy(FIX / "plain.7z", env.rw / "p.7z")
    monkeypatch.setattr(server, "MAX_EXTRACT_BYTES", 1)
    assert c.post("/api/extract", json={"path": str(env.rw / "p.7z")}).status_code == 413


def test_r67_rar_and_7z_say_so_when_unar_is_missing(env, monkeypatch):
    monkeypatch.setattr(server.shutil, "which", lambda name: None)
    shutil.copy(FIX / "plain.7z", env.rw / "plain.7z")
    r = env.client.post("/api/extract", json={"path": str(env.rw / "plain.7z")})
    assert r.status_code == 501 and "unar" in r.get_json()["error"] and not (env.rw / "plain").exists()


# ------------------------------------------------------------------- office

def minimal_docx(path, text):
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("[Content_Types].xml", '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
                   '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>'
                   '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>')
        z.writestr("_rels/.rels", '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
        z.writestr("word/document.xml", '<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
                   f"<w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>")


@need_soffice
def test_r69_office_document_previews_as_pdf_and_is_cached(env):
    c = env.client
    doc = env.rw / "report.docx"
    minimal_docx(doc, "Quarterly numbers")
    before = doc.read_bytes()
    r = c.get("/api/odf-preview", query_string={"path": str(doc)})
    assert r.status_code == 200 and r.mimetype == "application/pdf" and r.data[:5] == b"%PDF-"
    assert "Content-Security-Policy" not in r.headers          # the browser's PDF viewer must be allowed to run
    cache = server.STATE_DIR / "odf-preview"
    made = sorted(p.name for p in cache.iterdir())
    assert len(made) == 1
    c.get("/api/odf-preview", query_string={"path": str(doc)})
    assert sorted(p.name for p in cache.iterdir()) == made and doc.read_bytes() == before
    assert c.delete("/api/odf-cache").get_json()["cleared"] == 1
    assert c.get("/api/odf-preview", query_string={"path": str(env.rw / "a.txt")}).status_code == 400


@need_soffice
def test_r70_a_failed_conversion_does_not_leak_capacity(env, monkeypatch):
    monkeypatch.setattr(server, "_convert_gate", server.threading.BoundedSemaphore(1))
    bad = env.rw / "broken.docx"
    bad.write_bytes(b"this is not a document")
    for _ in range(3):      # with a leaked slot the second request would be 503
        r = env.client.get("/api/odf-preview", query_string={"path": str(bad)})
        assert r.status_code in (200, 415), r.get_json()
    assert server._convert_gate.acquire(blocking=False)
    spool = server.STATE_DIR / "upload-tmp"
    assert [p.name for p in spool.iterdir()] == []


def test_r69_office_document_previews_as_text(env):
    pytest.importorskip("anydoc")
    doc = env.rw / "report.docx"
    minimal_docx(doc, "Quarterly numbers")
    r = env.client.get("/api/anydoc-preview", query_string={"path": str(doc)})
    assert r.status_code == 200 and "Quarterly numbers" in r.get_data(as_text=True)
    assert "sandbox" in r.headers["Content-Security-Policy"] and "allow-scripts" not in r.headers["Content-Security-Policy"]
    (env.rw / "junk.docx").write_bytes(b"nope")
    assert env.client.get("/api/anydoc-preview", query_string={"path": str(env.rw / "junk.docx")}).status_code == 415


# --------------------------------------------------------------------- HEIC

def test_r71_heic_views_as_jpeg_and_downloads_as_the_original(env):
    if not server.HEIC_OK:
        pytest.skip("pillow-heif not installed")
    from PIL import Image
    heic = env.rw / "photo.heic"
    try:
        Image.new("RGB", (320, 200), "teal").save(heic, format="HEIF")
    except Exception as e:           # a build without an HEVC encoder cannot make the fixture
        pytest.skip(f"cannot encode HEIC here: {e}")
    original = heic.read_bytes()
    c = env.client
    r = c.get("/api/raw", query_string={"path": str(heic)})
    assert r.status_code == 200 and r.mimetype == "image/jpeg" and Image.open(io.BytesIO(r.data)).size == (320, 200)
    assert c.get("/api/raw", query_string={"path": str(heic), "download": "1"}).data == original
    t = c.get("/api/thumb", query_string={"path": str(heic), "dim": "64"})
    assert t.status_code == 200 and max(Image.open(io.BytesIO(t.data)).size) == 64
    assert heic.read_bytes() == original
    assert c.delete("/api/heic-cache").get_json()["cleared"] == 1


# -------------------------------------------------------------------- video

def make_video(path, codec):
    subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=1920x1080:rate=10:duration=1",
                    "-c:v", codec, "-pix_fmt", "yuv420p", str(path)], check=True, timeout=120)


def probe(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,width,pix_fmt",
                          "-of", "json", str(path)], capture_output=True, check=True)
    return json.loads(out.stdout)["streams"][0]


def raw_when_ready(client, path, seconds=60):
    import time
    end = time.time() + seconds
    while True:
        r = client.get("/api/raw", query_string={"path": str(path)})
        if r.status_code != 202 or time.time() > end:
            return r
        time.sleep(0.2)


@need_ffmpeg
def test_r72_unplayable_video_is_converted_for_viewing_only(env, tmp_path):
    c = env.client
    hevc, h264 = env.rw / "clip-hevc.mp4", env.rw / "clip-h264.mp4"
    try:
        make_video(hevc, "libx265")
    except subprocess.CalledProcessError:
        pytest.skip("this ffmpeg has no HEVC encoder to build the fixture")
    make_video(h264, "libx264")
    original = hevc.read_bytes()
    assert server.video_needs_transcode(hevc) is True and server.video_needs_transcode(h264) is False
    r = raw_when_ready(c, hevc)                       # converted in the background (R142): 202 until it is ready
    assert r.status_code == 200 and r.mimetype == "video/mp4"
    out = tmp_path / "served.mp4"
    out.write_bytes(r.data)
    info = probe(out)
    assert info["codec_name"] == "h264" and info["pix_fmt"] == "yuv420p" and info["width"] == 1280
    assert c.get("/api/raw", query_string={"path": str(hevc), "download": "1"}).data == original
    assert c.get("/api/raw", query_string={"path": str(h264)}).data == h264.read_bytes()      # playable: served untouched
    part = c.get("/api/raw", query_string={"path": str(hevc)}, headers={"Range": "bytes=0-99"})
    assert part.status_code == 206 and len(part.data) == 100                                  # seeking works on the converted copy
    t = c.get("/api/thumb", query_string={"path": str(hevc), "dim": "96"})
    assert t.status_code == 200 and t.mimetype == "image/jpeg"
    assert hevc.read_bytes() == original
    assert c.delete("/api/video-cache").get_json()["cleared"] == 1


@need_ffmpeg
def test_r72_a_file_that_is_not_really_a_video_fails_cleanly(env, monkeypatch):
    monkeypatch.setattr(server, "_convert_gate", server.threading.BoundedSemaphore(1))
    fake = env.rw / "fake.avi"
    fake.write_bytes(b"not a video at all")
    assert env.client.get("/api/raw", query_string={"path": str(fake)}).status_code in (202, 415)
    assert raw_when_ready(env.client, fake).status_code == 415
    assert env.client.get("/api/raw", query_string={"path": str(fake), "download": "1"}).data == b"not a video at all"
    assert env.client.get("/api/thumb", query_string={"path": str(fake)}).status_code == 415
