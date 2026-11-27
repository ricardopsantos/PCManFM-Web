#!/usr/bin/env python3
# summary: Runs the same write requests (mkdir, write, rename, copy, move, duplicate, delete, trash, upload, state) against the Python and Rust editions on two identical trees, then compares each answer and the files left on disk.
"""Write-route compatibility: the Python edition is the specification.

    python3 tests/compat_writes.py     # needs the python-final worktree (../PCManFM-Web-python with its .venv) and `cargo build --release`

Each edition gets its own copy of the same tree (a write changes it), so paths differ only by the root, which is
replaced by <R> in answers. After every step the two trees must be identical: names, kinds, contents, permissions.
"""
import hashlib
import http.client
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path
from urllib.parse import quote, urlencode as _urlencode


def urlencode(d):
    # {R} and {T} stay readable so they can be filled in per edition before the request is sent.
    return _urlencode(d, quote_via=quote, safe="{}/")

HERE = Path(__file__).resolve().parent.parent
# The Python edition is retired from main: compare against the python-final tag, checked out beside this repo
# (git worktree add ../PCManFM-Web-python python-final, plus a .venv there).
PY_REPO = Path(os.environ.get("PCMANFM_PY_REPO", HERE.parent / "PCManFM-Web-python"))
RUST_BIN = HERE / "target" / "release" / "pcmanfm-web"
# The Python edition's interpreter: its venv here, or the system one inside the app's image (tests/photos.sh).
PY_PYTHON = os.environ.get("PCMANFM_PY_PYTHON") or str(PY_REPO / ".venv/bin/python")
HAVE_EXIFTOOL = shutil.which("exiftool") is not None
PY_PORT, RS_PORT = 9702, 9703
JSON = {"Content-Type": "application/json"}


def build_tree(root: Path):
    """work: write+delete+move; shelf: write only; ro: read only. A trash and state folder per edition."""
    work, shelf, ro = root / "work", root / "shelf", root / "ro"
    for d in (work / "dir" / "inner", work / "empty", shelf, ro):
        d.mkdir(parents=True)
    (work / "a.txt").write_text("alpha\n")
    (work / "ext" / "sub").mkdir(parents=True)
    (work / "ext" / "e.txt").write_text("edit me\n")
    (work / "ext" / "sub" / "f.txt").write_text("in folder\n")
    (work / "ext" / "u16.txt").write_bytes(b"\xff\xfe" + "utf sixteen\n".encode("utf-16-le"))
    (work / "ext" / "big.txt").write_text("x" * (3 * 1024 * 1024))
    make_archives(work / "arc")
    if HAVE_EXIFTOOL:
        make_photos(work / "photos")
    junk = work / "junk"
    for d in ("sub/deeper", "__MACOSX/inner", "node_modules", ".ssh", "keep"):
        (junk / d).mkdir(parents=True)
    for f in (".DS_Store", "._photo.jpg", "Thumbs.db", "desktop.ini", "sub/.DS_Store", "sub/deeper/._x", "__MACOSX/inner/._y",
              "node_modules/.DS_Store", ".ssh/.DS_Store", "keep/real.txt", "keep/__MACOSX", "Icon\r"):
        (junk / f).write_text("junk " * 20)
    os.symlink(junk / "keep" / "real.txt", junk / "keep" / ".DS_Store")
    (work / "b.txt").write_text("bravo\n")
    (work / "é ü.txt").write_text("unicode\n")
    (work / "dir" / "c.txt").write_text("charlie\n")
    (work / "dir" / "inner" / "d.txt").write_text("delta\n")
    os.symlink(work / "a.txt", work / "link_a")
    os.symlink(root, work / "dir" / "up")
    (shelf / "s.txt").write_text("shelf\n")
    (ro / "r.txt").write_text("read only\n")
    os.chmod(work / "b.txt", 0o640)
    (work / "linked.txt").write_text("one text, two names\n")
    os.link(work / "linked.txt", work / "linked-too.txt")
    (work / "locked.txt").write_text("hands off\n")
    os.chmod(work / "locked.txt", 0o444)
    cfg = root / "folders.json"
    cfg.write_text(json.dumps([
        {"path": str(work), "label": "work", "read": True, "write": True, "delete": True},
        {"path": str(shelf), "label": "shelf", "read": True, "write": True},
        {"path": str(ro), "label": "ro", "read": True},
    ]))
    (root / "state").mkdir()
    return cfg


def _pixels(p):
    try:
        from PIL import Image
        try:
            import pillow_heif
            pillow_heif.register_heif_opener()
        except ImportError:
            pass
        with Image.open(p) as im:
            lossy = p.suffix.lower() == ".heic" or (p.suffix.lower() == ".webp" and b"VP8L" not in p.read_bytes()[:64])
            data = b"lossy" if lossy else im.tobytes()
            info = {k: v for k, v in im.info.items() if k in ("icc_profile", "xmp", "transparency", "dpi")}
            # EXIF as tags: two writers never lay the bytes out the same way.
            info["exif"] = sorted((k, repr(v)) for k, v in im.getexif().items())
            if os.environ.get("PXDEBUG"):
                return repr((im.format, im.mode, im.size, sorted(info.items()), hashlib.sha1(data).hexdigest()[:8]))
            return "px:" + hashlib.sha1(repr((im.format, im.mode, im.size, sorted(info.items()))).encode() + data).hexdigest()
    except Exception:
        return None


def snapshot(root: Path):
    out = {}
    for base, dirs, files in os.walk(root):
        for n in dirs + files:
            p = Path(base) / n
            rel = str(p.relative_to(root))
            if rel.startswith(("state", "denied", "server")) or rel == "folders.json":
                continue
            st = p.lstat()
            if p.is_symlink():
                out[rel] = ("link", os.readlink(p).replace(str(root), "<R>"))
            elif p.is_dir():
                out[rel] = ("dir", st.st_mode & 0o777)
            elif rel.lower().endswith((".png", ".webp", ".heic")) and (px := _pixels(p)):
                # Two encoders never write the same bytes: what must match is the picture (and its metadata).
                out[rel] = ("file", st.st_mode & 0o777, px)
            else:
                out[rel] = ("file", st.st_mode & 0o777, hashlib.sha1(p.read_bytes()).hexdigest())
    return out


def call(port, method, path, headers=None, body=None):
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    h = {"Host": f"127.0.0.1:{port}"}
    h.update(headers or {})
    c.request(method, path, body=body, headers=h)
    r = c.getresponse()
    return r.status, r.read()


def wait_up(port):
    for _ in range(100):
        try:
            if call(port, "GET", "/health")[0] == 200:
                return
        except OSError:
            time.sleep(0.1)
    raise SystemExit(f"server on {port} did not start")


def multipart(fields, files):
    boundary = uuid.uuid4().hex
    parts = []
    for k, v in fields:
        parts.append(f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    for name, filename, data in files:
        parts.append((f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"; filename="{filename}"\r\n'
                      f"Content-Type: application/octet-stream\r\n\r\n").encode() + data + b"\r\n")
    parts.append(f"--{boundary}--\r\n".encode())
    return {"Content-Type": f"multipart/form-data; boundary={boundary}"}, b"".join(parts)


LOGIN = {"Remote-User": "tester"}


# Where the editions differ on purpose: label → (why, the files that stay different afterwards).
EXPECTED_DIFFERENCES = {
    "write hard link": ("2.0 writes a file with more than one name in place, so the other name sees the save too; Python "
                        "replaced it and left the other name with the old text", {"work/linked-too.txt"}),
    "write read-only": ("2.0 refuses to save over a file whose permissions allow no writing (403); Python replaced it",
                        {"work/locked.txt"}),
    "trash purge all": ("2.0 also answers 'kept', the items whose folder does not allow delete, so the page can say why they stay", set()),
    **{f"meta {n}": ("Python's mimetypes table in the image has no image/webp; Rust names it", set())
       for n in ("webp-rgb.webp", "webp-rgba.webp", "webp-la.webp", "rich.webp")},
    "capture dates link": ("Python follows a link in the folder and reads the date of whatever it points at (which may be outside "
                           "the allowlist); Rust reads only the files really in the folder", set()),
    "rotate px pal.png right": ("a quarter turn: Rust swaps the PNG's pixels-per-unit across and down with the picture; Python "
                                "keeps them as they were", {"work/photos/pal.png"}),
    "anydoc doc.docx": ("anydoc writes the text <world> as \\<world>: Python-Markdown does not take \\< as an escape and passes a backslash and a raw "
               "<world> tag through; Rust (CommonMark) shows the text", set()),
    "anydoc again": ("anydoc writes the text <world> as \\<world>: Python-Markdown does not take \\< as an escape and passes a backslash and a raw "
               "<world> tag through; Rust (CommonMark) shows the text", set()),
    "bydate capture all": ("Python dates the link to-a.jpg by its target; Rust reads only the files really in the folder", set()),
    "bydate capture 2021": ("Python dates the link to-a.jpg by its target; Rust reads only the files really in the folder", set()),
    "bydate capture day": ("Python dates the link to-a.jpg by its target; Rust reads only the files really in the folder", set()),
    "viewer delete last": ("Python steps onto to-a.jpg, a link; Rust does not follow links and goes back to the folder", set()),
    "rotate tif left": ("Python refuses every quarter turn of a TIFF: Pillow reports the size swapped for orientations 5-8 and its "
                        "pixel check hashes the size, so the untouched pixels look changed (500); Rust compares the pixels as stored",
                        {"work/photos/t.tif"}),
}


def _heic_bytes():
    """One HEIC for both trees: the encoder does not write the same bytes twice."""
    try:
        import io, pillow_heif
        from PIL import Image
        pillow_heif.register_heif_opener()
        b = io.BytesIO()
        Image.new("RGB", (120, 90), (90, 10, 10)).save(b, "HEIF")
        return b.getvalue()
    except Exception:
        return None


HEIC_BYTES = _heic_bytes() if HAVE_EXIFTOOL else None


def make_photos(d):
    """M6 fixtures: photos with and without a capture date, a Live Photo pair, a clash, a video, images to turn."""
    from PIL import Image
    d.mkdir()

    def jpg(name, date=None, fmt="JPEG"):
        im = Image.new("RGB", (32, 24), (200, 30, 30))
        im.putpixel((1, 1), (0, 0, 255))
        exif = Image.Exif()
        if date:
            exif.get_ifd(0x8769)[36867] = date
        im.save(d / name, fmt, exif=exif.tobytes())
    jpg("a.jpg", "2021:05:06 07:08:09")
    jpg("b.jpg")
    jpg("IMG_1.jpg", "2022:01:02 03:04:05")
    (d / "IMG_1.mov").write_bytes(b"\0\0\0\x14ftypqt  \0\0\0\0qt  ")
    jpg("clash.jpg", "2021:05:06 10:00:00")
    (d / "2021-05-06--clash.jpg").write_bytes(b"in the way")
    jpg("2021-05-06--already.jpg", "2021:05:06 11:00:00")
    jpg("r.jpg")
    jpg("t.tif", fmt="TIFF")
    (d / "x.avi").write_bytes(b"RIFF")
    (d / "anim.gif").write_bytes(b"GIF89a")
    (d / "notes.txt").write_text("not a photo\n")
    (d / "sub").mkdir()
    # Pixel rotation: a palette PNG with an orientation tag, 16-bit grey, lossless and lossy WebP (with EXIF).
    pal = Image.new("P", (5, 3))
    pal.putpalette([0, 0, 0, 255, 0, 0, 0, 255, 0] + [0] * 759)
    for i in range(15):
        pal.putpixel((i % 5, i // 5), i % 3)
    ex = Image.Exif()
    ex[0x0112] = 6
    ex[0x0110] = "Cam"
    pal.save(d / "pal.png", exif=ex.tobytes(), transparency=0, dpi=(72, 300))
    g16 = Image.new("I;16", (4, 7))
    for i in range(28):
        g16.putpixel((i % 4, i // 4), i * 2000)
    g16.save(d / "g16.png")
    w = Image.new("RGBA", (9, 4), (0, 0, 0, 0))
    for i in range(36):
        w.putpixel((i % 9, i // 9), (i * 7, 255 - i, i * 3, 128 + i))
    w.save(d / "ll.webp", "WEBP", lossless=True, exif=ex.tobytes())
    w.convert("RGB").save(d / "lossy.webp", "WEBP", quality=80, exif=ex.tobytes())
    (d / "anim.webp").write_bytes(b"RIFF\x1a\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0")
    big = Image.new("RGB", (300, 200), (10, 200, 90))
    big.save(d / "big.jpg", "JPEG")
    ex = Image.Exif(); ex[0x0112] = 6
    big.save(d / "turned.jpg", "JPEG", exif=ex.tobytes())
    Image.new("RGBA", (64, 40), (0, 0, 255, 100)).save(d / "alpha.png")
    Image.new("P", (50, 70)).save(d / "pal.gif")
    Image.new("L", (40, 30), 128).save(d / "grey.webp")
    Image.new("RGB", (20, 20)).save(d / "small.bmp")
    (d / "pic.svg").write_text("<svg xmlns='http://www.w3.org/2000/svg'/>")
    (d / "fake.png").write_bytes(b"not an image")
    # Office documents: a minimal .docx and .odt, a broken one, a secret one.
    import zipfile
    with zipfile.ZipFile(d / "doc.docx", "w") as z:
        z.writestr("[Content_Types].xml", '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
                   '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
                   '<Default Extension="xml" ContentType="application/xml"/>'
                   '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>')
        z.writestr("_rels/.rels", '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
        z.writestr("word/document.xml", '<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
                   '<w:p><w:r><w:t>Hello &lt;world&gt; &amp; [a link](other.md)</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:body></w:document>')
    with zipfile.ZipFile(d / "doc.odt", "w") as z:
        z.writestr("mimetype", "application/vnd.oasis.opendocument.text", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/manifest.xml", '<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">'
                   '<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/>'
                   '<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>')
        z.writestr("content.xml", '<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" '
                   'xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:text>'
                   '<text:h text:outline-level="1">Title</text:h><text:p>Body text</text:p></office:text></office:body></office:document-content>')
    import shutil, subprocess
    if shutil.which("ffmpeg"):
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=5:duration=1",
                        "-c:v", "mpeg4", str(d / "clip.avi")], check=True)
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=5:duration=1",
                        "-c:v", "libx264", "-pix_fmt", "yuv420p", str(d / "fine.mp4")], check=True)
    (d / "broken.docx").write_bytes(b"PK\x03\x04 not really")
    (d / "passwords.docx").write_bytes((d / "doc.docx").read_bytes())
    if HEIC_BYTES:
        (d / "pic.heic").write_bytes(HEIC_BYTES)
    (d / "links").mkdir()
    jpg("links/real.jpg", "2020:02:02 02:02:02")
    os.symlink(d / "a.jpg", d / "links" / "to-a.jpg")
    if shutil.which("ffmpeg"):
        subprocess.run(["ffmpeg", "-v", "quiet", "-f", "lavfi", "-i", "color=c=black:s=16x16:d=0.2", "-c:v", "mpeg4", str(d / "v.mp4")], check=True)
    make_meta(d / "m")


META_FILES = []


def make_meta(m):
    """/api/meta matrix: every format and mode Pillow names, rich and damaged EXIF, XMP orientation, videos."""
    from PIL import Image, TiffImagePlugin
    from fractions import Fraction
    import shutil, subprocess
    m.mkdir()
    META_FILES.clear()

    def save(name, im, *a, **kw):
        im.save(m / name, *a, **kw)
        META_FILES.append(name)
    for mode in ("1", "L", "P", "RGB", "RGBA", "LA", "I;16"):
        save(f"png-{mode.replace(';', '')}.png", Image.new(mode, (7, 5)))
    for mode in ("1", "L", "P", "RGB", "RGBA"):
        save(f"bmp-{mode}.bmp", Image.new(mode, (6, 4)))
    for mode in ("1", "L", "LA", "P", "RGB", "RGBA", "CMYK", "I;16", "I", "F"):
        save(f"tif-{mode.replace(';', '')}.tif", Image.new(mode, (3, 9)))
    for mode in ("L", "RGB", "CMYK"):
        save(f"jpg-{mode}.jpg", Image.new(mode, (10, 8)))
    grey = Image.new("L", (5, 5), 7)
    save("gif-grey.gif", grey)
    save("gif-col.gif", Image.new("RGB", (5, 5), (200, 10, 10)).convert("P"))
    save("webp-rgb.webp", Image.new("RGB", (11, 3)))
    save("webp-rgba.webp", Image.new("RGBA", (11, 3)), lossless=True)
    save("webp-la.webp", Image.new("LA", (11, 3)))
    save("ico.ico", Image.new("RGBA", (48, 48)), sizes=[(16, 16), (48, 48)])
    save("mpo.mpo", Image.new("RGB", (12, 9)), "MPO", save_all=True, append_images=[Image.new("RGB", (12, 9))])
    ex = Image.Exif()
    ex[0x010F] = "Canon"
    ex[0x0110] = "EOS  \x00"
    ex[0x0112] = 8
    ex[0x0131] = "x" * 400
    ex[0x011A] = TiffImagePlugin.IFDRational(72, 1)
    ex[0x9999] = 5
    e2 = ex.get_ifd(0x8769)
    e2[0x9003] = "2019:03:04 05:06:07"
    e2[0x829A] = TiffImagePlugin.IFDRational(1, 250)
    e2[0x829D] = TiffImagePlugin.IFDRational(28, 10)
    e2[0x920A] = TiffImagePlugin.IFDRational(0, 0)
    e2[0x8827] = 400
    e2[0x9286] = b"ASCII\0\0\0hello"
    e2[0x927C] = bytes(range(200))
    e2[0xA434] = "Lens 50mm"
    g = ex.get_ifd(0x8825)
    g[1] = "S"; g[2] = (TiffImagePlugin.IFDRational(33, 1), TiffImagePlugin.IFDRational(51, 1), TiffImagePlugin.IFDRational(3127, 100))
    g[3] = "E"; g[4] = (TiffImagePlugin.IFDRational(151, 1), TiffImagePlugin.IFDRational(12, 1), TiffImagePlugin.IFDRational(30, 1))
    g[6] = TiffImagePlugin.IFDRational(55, 2); g[0x1D] = "2019:03:04"
    for name, fmt in (("rich.jpg", "JPEG"), ("rich.png", "PNG"), ("rich.webp", "WEBP"), ("rich.tif", "TIFF")):
        save(name, Image.new("RGB", (20, 10)), fmt, exif=ex.tobytes())
    nogps = Image.Exif(); nogps.get_ifd(0x8825)[2] = (0, 0, 0); nogps.get_ifd(0x8825)[4] = (0, 0, 0)
    save("zero-gps.jpg", Image.new("RGB", (4, 4)), exif=nogps.tobytes())
    raw = ex.tobytes()
    save("trunc.jpg", Image.new("RGB", (4, 4)), exif=raw[: len(raw) * 2 // 3])
    save("badexif.jpg", Image.new("RGB", (4, 4)), exif=b"Exif\0\0garbage here")
    from PIL import PngImagePlugin
    pi = PngImagePlugin.PngInfo()
    pi.add_itxt("XML:com.adobe.xmp", '<x:xmpmeta><rdf:Description tiff:Orientation="6"/></x:xmpmeta>')
    save("xmp.png", Image.new("RGB", (8, 3)), pnginfo=pi)
    (m / "notimg.jpg").write_bytes(b"\xff\xd8\xff\xe0 short"); META_FILES.append("notimg.jpg")
    if shutil.which("ffmpeg"):
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=24000/1001:duration=1",
                        "-f", "lavfi", "-i", "sine=duration=1", "-shortest", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac",
                        "-metadata", "creation_time=2020-07-08T09:10:11.000000Z", "-metadata", "location=+48.8577+002.2950/",
                        "-metadata:s:v", "rotate=90", str(m / "phone.mov")], check=True)
        META_FILES.append("phone.mov")
        shutil.copy(m / "rich.jpg", m / "LIVE.JPG"); shutil.copy(m / "phone.mov", m / "live.mov"); META_FILES.append("LIVE.JPG")


def make_archives(d):
    """M8 extract fixtures: good ones, hostile ones and broken ones."""
    import io, stat, tarfile, zipfile
    d.mkdir()
    stamp = (2021, 3, 4, 5, 6, 8)

    def z(name, members, tweak=None):
        with zipfile.ZipFile(d / name, "w", zipfile.ZIP_DEFLATED) as zf:
            for m, data in members:
                zi = zipfile.ZipInfo(m, stamp)
                zi.compress_type = zipfile.ZIP_DEFLATED
                if tweak:
                    tweak(zi)
                zf.writestr(zi, data)

    z("plain.zip", [("one.txt", "1\n"), ("sub/two.txt", "2\n"), ("sub/deeper/three.txt", "3\n")])
    z("wrapped.zip", [("top/a.txt", "a\n"), ("top/b/c.txt", "c\n")])
    z("evil.zip", [("ok.txt", "x"), ("../escape.txt", "x")])
    z("abs.zip", [("/abs.txt", "x")])
    z("blocked.zip", [("fine.txt", "x"), ("deep/.ssh/id", "x")])
    z("backslash.zip", [("win\\path.txt", "x")])

    def link(zi):
        zi.external_attr = (stat.S_IFLNK | 0o777) << 16
    z("link.zip", [("l", "/etc/passwd")], link)

    z("locked.zip", [("s.txt", "x")])
    raw = bytearray((d / "locked.zip").read_bytes())
    raw[6] |= 1                                    # the local header's "encrypted" flag
    cd = raw.rindex(b"PK\x01\x02")
    raw[cd + 8] |= 1                               # and the central directory's
    (d / "locked.zip").write_bytes(bytes(raw))
    (d / "broken.zip").write_bytes((d / "plain.zip").read_bytes()[:60] + b"\0" * 40 + (d / "plain.zip").read_bytes()[-22:])
    for mode, name in (("w:gz", "t.tar.gz"), ("w:bz2", "t.tar.bz2"), ("w:xz", "t.tar.xz"), ("w", "t.tar")):
        with tarfile.open(d / name, mode) as tf:
            for m, data in (("r/x.txt", b"x\n"), ("r/y/z.txt", b"zz\n")):
                ti = tarfile.TarInfo(m)
                ti.size, ti.mtime = len(data), 1600000000
                tf.addfile(ti, io.BytesIO(data))
            ti = tarfile.TarInfo("r/link")
            ti.type, ti.linkname = tarfile.SYMTYPE, "/etc"
            tf.addfile(ti)
    # gzip stamps the time it ran: pin it, so both trees hold the same bytes even when built a second apart.
    raw = bytearray((d / "t.tar.gz").read_bytes())
    raw[4:8] = (1600000000).to_bytes(4, "little")
    (d / "t.tar.gz").write_bytes(bytes(raw))
    (d / "notarchive.zip").write_text("just text\n")
    (d / "song.rar").write_bytes(b"Rar!\x1a\x07\x00junk")
    (d / "out").mkdir()


def j(**kw):
    return json.dumps(kw)


def steps():
    """(label, method, path template, headers, body template or None). {R} is the root, {T} the last trash id."""
    W, S, RO = "{R}/work", "{R}/shelf", "{R}/ro"
    ups = lambda fields, files: (lambda: multipart(fields, files))
    return [
        ("exists", "POST", "/api/exists", JSON, j(paths=[f"{W}/a.txt", f"{W}/nope", f"{RO}/r.txt", "/etc/passwd"])),
        ("exists bad", "POST", "/api/exists", JSON, j(paths="x")),
        ("mkdir", "POST", "/api/mkdir", JSON, j(path=W, name="newdir")),
        ("mkdir exists", "POST", "/api/mkdir", JSON, j(path=W, name="newdir")),
        ("mkdir file exists", "POST", "/api/mkdir", JSON, j(path=W, name="a.txt")),
        ("mkdir slash", "POST", "/api/mkdir", JSON, j(path=W, name="a/b")),
        ("mkdir dotdot", "POST", "/api/mkdir", JSON, j(path=W, name="..")),
        ("mkdir empty", "POST", "/api/mkdir", JSON, j(path=W, name="")),
        ("mkdir denylisted", "POST", "/api/mkdir", JSON, j(path=W, name=".ssh")),
        ("mkdir trash name", "POST", "/api/mkdir", JSON, j(path=W, name=".pcmanfm-web-trash")),
        ("mkdir read-only", "POST", "/api/mkdir", JSON, j(path=RO, name="x")),
        ("mkdir outside", "POST", "/api/mkdir", JSON, j(path="/etc", name="x")),
        ("mkdir in file", "POST", "/api/mkdir", JSON, j(path=f"{W}/a.txt", name="x")),
        ("mkdir no name", "POST", "/api/mkdir", JSON, j(path=W)),
        ("mkdir not json", "POST", "/api/mkdir", JSON, "{nope"),
        ("mkdir json list", "POST", "/api/mkdir", JSON, "[1]"),
        ("write create", "POST", "/api/write", JSON, j(path=f"{W}/new.txt", content="héllo\n", create=True)),
        ("write create exists", "POST", "/api/write", JSON, j(path=f"{W}/new.txt", content="x", create=True)),
        ("write overwrite", "POST", "/api/write", JSON, j(path=f"{W}/b.txt", content="BRAVO\n")),
        ("write keeps mode", "POST", "/api/write", JSON, j(path=f"{W}/b.txt", content="again\n")),
        ("write hard link", "POST", "/api/write", JSON, j(path=f"{W}/linked.txt", content="saved once, seen twice\n")),
        ("write read-only", "POST", "/api/write", JSON, j(path=f"{W}/locked.txt", content="overwritten\n")),
        ("write stale mtime", "POST", "/api/write", JSON, j(path=f"{W}/b.txt", content="x", expected_mtime=1.5)),
        ("write bad mtime", "POST", "/api/write", JSON, j(path=f"{W}/b.txt", content="x", expected_mtime="soon")),
        ("write content number", "POST", "/api/write", JSON, j(path=f"{W}/b.txt", content=5)),
        ("write no content", "POST", "/api/write", JSON, j(path=f"{W}/b.txt")),
        ("write folder", "POST", "/api/write", JSON, j(path=f"{W}/dir", content="x")),
        ("write no parent", "POST", "/api/write", JSON, j(path=f"{W}/nodir/x.txt", content="x", create=True)),
        ("write read-only", "POST", "/api/write", JSON, j(path=f"{RO}/r.txt", content="x")),
        ("write shelf", "POST", "/api/write", JSON, j(path=f"{S}/s.txt", content="changed\n")),
        ("write secret name", "POST", "/api/write", JSON, j(path=f"{W}/api_token.txt", content="x", create=True)),
        ("write denylisted", "POST", "/api/write", JSON, j(path=f"{W}/.env", content="x", create=True)),
        ("write via link", "POST", "/api/write", JSON, j(path=f"{W}/link_a", content="via link\n")),
        ("write link out", "POST", "/api/write", JSON, j(path=f"{W}/dir/up/ro/r.txt", content="x")),
        ("rename", "POST", "/api/rename", JSON, j(path=f"{W}/a.txt", name="a2.txt")),
        ("rename same name", "POST", "/api/rename", JSON, j(path=f"{W}/a2.txt", name="a2.txt")),
        ("rename onto existing", "POST", "/api/rename", JSON, j(path=f"{W}/a2.txt", name="b.txt")),
        ("rename case only", "POST", "/api/rename", JSON, j(path=f"{W}/a2.txt", name="A2.txt")),
        ("rename bad name", "POST", "/api/rename", JSON, j(path=f"{W}/A2.txt", name="x/y")),
        ("rename denylisted", "POST", "/api/rename", JSON, j(path=f"{W}/A2.txt", name="id_rsa")),
        ("rename missing", "POST", "/api/rename", JSON, j(path=f"{W}/missing", name="x")),
        ("rename read-only", "POST", "/api/rename", JSON, j(path=f"{RO}/r.txt", name="x")),
        ("rename a link", "POST", "/api/rename", JSON, j(path=f"{W}/link_a", name="link_b")),
        ("rename folder", "POST", "/api/rename", JSON, j(path=f"{W}/newdir", name="renamed")),
        ("copy", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty")),
        ("copy exists error", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty")),
        ("copy exists rename", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty", rename=True)),
        ("copy on_conflict skip", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty", on_conflict="skip")),
        ("copy on_conflict replace", "POST", "/api/copy", JSON, j(src=f"{W}/a2.txt", dest_dir=f"{W}/empty", on_conflict="replace")),
        ("copy replace existing", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty", on_conflict="replace")),
        ("copy on_conflict bad", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/empty", on_conflict="boom")),
        ("copy self", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=W, on_conflict="replace")),
        ("copy folder", "POST", "/api/copy", JSON, j(src=f"{W}/dir", dest_dir=S)),
        ("copy folder into itself", "POST", "/api/copy", JSON, j(src=f"{W}/dir", dest_dir=f"{W}/dir/inner")),
        ("copy to read-only", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=RO)),
        ("copy from read-only", "POST", "/api/copy", JSON, j(src=f"{RO}/r.txt", dest_dir=S)),
        ("copy to file", "POST", "/api/copy", JSON, j(src=f"{W}/b.txt", dest_dir=f"{W}/b.txt")),
        ("copy missing", "POST", "/api/copy", JSON, j(src=f"{W}/missing", dest_dir=S)),
        ("duplicate", "POST", "/api/duplicate", JSON, j(path=f"{W}/b.txt")),
        ("duplicate again", "POST", "/api/duplicate", JSON, j(path=f"{W}/b.txt")),
        ("duplicate folder", "POST", "/api/duplicate", JSON, j(path=f"{W}/dir")),
        ("duplicate missing", "POST", "/api/duplicate", JSON, j(path=f"{W}/missing")),
        ("move", "POST", "/api/move", JSON, j(src=f"{W}/new.txt", dest_dir=f"{W}/empty")),
        ("move exists", "POST", "/api/move", JSON, j(src=f"{W}/empty/b.txt", dest_dir=W)),
        ("move to same dir", "POST", "/api/move", JSON, j(src=f"{W}/b.txt", dest_dir=W)),
        ("move folder into itself", "POST", "/api/move", JSON, j(src=f"{W}/dir", dest_dir=f"{W}/dir/inner")),
        ("move out of shelf (no move perm)", "POST", "/api/move", JSON, j(src=f"{S}/s.txt", dest_dir=W)),
        ("move into read-only", "POST", "/api/move", JSON, j(src=f"{W}/b.txt", dest_dir=RO)),
        ("move to shelf", "POST", "/api/move", JSON, j(src=f"{W}/empty/new.txt", dest_dir=S)),
        ("move a link", "POST", "/api/move", JSON, j(src=f"{W}/link_b", dest_dir=f"{W}/empty")),
        ("move missing", "POST", "/api/move", JSON, j(src=f"{W}/missing", dest_dir=S)),
        ("delete", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work/b.txt"}), {}, None),
        ("trash list", "GET", "/api/trash", {}, None),
        ("restore", "POST", "/api/trash/restore", JSON, j(id="{T}")),
        ("restore again", "POST", "/api/trash/restore", JSON, j(id="{T}")),
        ("restore unknown", "POST", "/api/trash/restore", JSON, j(id="nope")),
        ("delete folder", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work/dir"}), {}, None),
        ("restore to dest", "POST", "/api/trash/restore", JSON, j(id="{T}", dest=f"{W}/empty")),
        ("delete link", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work/link_a"}), {}, None),
        ("delete permanent", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work/empty/b.txt", "permanent": "1"}), {}, None),
        ("delete no permission", "DELETE", "/api/delete?" + urlencode({"path": "{R}/shelf/s.txt"}), {}, None),
        ("delete read-only", "DELETE", "/api/delete?" + urlencode({"path": "{R}/ro/r.txt"}), {}, None),
        ("delete missing", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work/missing"}), {}, None),
        ("delete root of entry", "DELETE", "/api/delete?" + urlencode({"path": "{R}/work"}), {}, None),
        ("delete no path", "DELETE", "/api/delete", {}, None),
        ("trash list 2", "GET", "/api/trash", {}, None),
        ("trash purge one", "DELETE", "/api/trash?" + urlencode({"id": "{T}"}), {}, None),
        ("trash purge unknown", "DELETE", "/api/trash?" + urlencode({"id": "nope"}), {}, None),
        ("trash purge all", "DELETE", "/api/trash", {}, None),
        ("upload", "POST", "/api/upload", ups([("path", "{R}/work/empty")], [("files", "up1.txt", b"one\n"), ("files", "up2.bin", bytes(range(256)))]), None),
        ("upload exists error", "POST", "/api/upload", ups([("path", "{R}/work/empty")], [("files", "up1.txt", b"again\n")]), None),
        ("upload exists skip", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("on_conflict", "skip")], [("files", "up1.txt", b"again\n")]), None),
        ("upload exists rename", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("on_conflict", "rename")], [("files", "up1.txt", b"again\n")]), None),
        ("upload exists replace", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("on_conflict", "replace")], [("files", "up1.txt", b"replaced\n")]), None),
        ("upload bad mode", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("on_conflict", "boom")], [("files", "x.txt", b"x")]), None),
        ("upload nested", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("paths", "folder/sub/deep.txt"), ("empty_dirs", "folder/none")], [("files", "deep.txt", b"deep\n")]), None),
        ("upload dotdot", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("paths", "../escape.txt")], [("files", "escape.txt", b"x")]), None),
        ("upload twice", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("paths", "t.txt"), ("paths", "t.txt")], [("files", "t.txt", b"1"), ("files", "t.txt", b"2")]), None),
        ("upload over folder", "POST", "/api/upload", ups([("path", "{R}/work"), ("on_conflict", "replace")], [("files", "empty", b"x")]), None),
        ("upload read-only", "POST", "/api/upload", ups([("path", "{R}/ro")], [("files", "x.txt", b"x")]), None),
        ("upload denylisted", "POST", "/api/upload", ups([("path", "{R}/work/empty")], [("files", ".env", b"x")]), None),
        ("upload replace no delete perm", "POST", "/api/upload", ups([("path", "{R}/shelf"), ("on_conflict", "replace")], [("files", "s.txt", b"x")]), None),
        ("upload no files", "POST", "/api/upload", ups([("path", "{R}/work/empty")], []), None),
        # Above axum's 2 MB default for a multipart body: 2.0 answered 400 to every upload this size until 2026-11-26.
        ("upload 3 MB", "POST", "/api/upload", ups([("path", "{R}/work/empty")], [("files", "three.bin", bytes(range(256)) * 12288)]), None),
        ("upload mtime", "POST", "/api/upload", ups([("path", "{R}/work/empty"), ("mtimes", "1700000000")], [("files", "old.txt", b"old")]), None),
        ("favorites put", "PUT", "/api/favorites", JSON, j(paths=["{R}/work", "{R}/ro", "/etc"])),
        ("favorites get", "GET", "/api/favorites", {}, None),
        ("favorites bad", "PUT", "/api/favorites", JSON, "{}"),
        ("pinned put", "PUT", "/api/pinned-files", JSON, j(paths=["{R}/work/a2.txt"])),
        ("pinned get", "GET", "/api/pinned-files", {}, None),
        ("redact off", "PUT", "/api/redact", JSON, j(on=False)),
        ("redact get", "GET", "/api/redact", {}, None),
        ("redact bad", "PUT", "/api/redact", JSON, j(on="maybe")),
        ("redact on", "PUT", "/api/redact", JSON, j(on=True)),
        ("saved put", "PUT", "/api/saved-searches", JSON, j(searches=[{"name": "s", "params": {"q": "x"}}])),
        ("saved get", "GET", "/api/saved-searches", {}, None),
        ("saved bad", "PUT", "/api/saved-searches", JSON, j(searches="no")),
        ("rename updates favorites", "POST", "/api/rename", JSON, j(path=f"{W}/a2.txt", name="a3.txt")),
        ("pinned after rename", "GET", "/api/pinned-files", {}, None),
        # M9 the WebMacDown bridge. {K:name} is the token that step "ext make <name>" made on this server, {I:name} its id,
        # {M} the mtime the last "ext read" returned.
        ("ext list no login", "GET", "/api/ext/tokens", {}, None),
        ("ext make bad ttl", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="1y", scope="read")),
        ("ext make bad scope", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="24h", scope="admin")),
        ("ext make no body", "POST", "/api/ext/tokens", LOGIN, None),
        ("ext make read", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="24h", scope="read")),
        ("ext make write", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="30d", scope="write")),
        ("ext make folder", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="24h", scope="write", folder=f"{W}/ext/sub")),
        ("ext make folder file", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="24h", scope="read", folder=f"{W}/ext/e.txt")),
        ("ext make folder outside", "POST", "/api/ext/tokens", {**JSON, **LOGIN}, j(ttl="24h", scope="read", folder="/etc")),
        ("ext make no login", "POST", "/api/ext/tokens", JSON, j(ttl="24h", scope="read")),
        ("ext list", "GET", "/api/ext/tokens", LOGIN, None),
        ("ext ping no token", "GET", "/api/ext/ping", {}, None),
        ("ext ping unknown", "GET", "/api/ext/ping", {"Authorization": "Bearer nope"}, None),
        ("ext ping read", "GET", "/api/ext/ping", {"Authorization": "Bearer {K:read}"}, None),
        ("ext ping lowercase", "GET", "/api/ext/ping", {"Authorization": "bearer   {K:write}  "}, None),
        ("ext ping folder", "GET", "/api/ext/ping", {"Authorization": "Bearer {K:folder}"}, None),
        ("ext read", "GET", f"/api/ext/read?path={W}/ext/e.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext read missing", "GET", f"/api/ext/read?path={W}/nope.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext read out of folder", "GET", f"/api/ext/read?path={W}/ext/e.txt", {"Authorization": "Bearer {K:folder}"}, None),
        ("ext read in folder", "GET", f"/api/ext/read?path={W}/ext/sub/f.txt", {"Authorization": "Bearer {K:folder}"}, None),
        ("ext read utf-16", "GET", f"/api/ext/read?path={W}/ext/u16.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext read too big", "GET", f"/api/ext/read?path={W}/ext/big.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext read again", "GET", f"/api/ext/read?path={W}/ext/e.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext read outside", "GET", "/api/ext/read?path=/etc/passwd", {"Authorization": "Bearer {K:read}"}, None),
        ("ext write read token", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:read}"}, j(path=f"{W}/ext/e.txt", content="x", expected_mtime=1)),
        ("ext write no mtime", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, j(path=f"{W}/ext/e.txt", content="x")),
        ("ext write create", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, j(path=f"{W}/new2.txt", content="x", expected_mtime=1, create=True)),
        ("ext write gone", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, j(path=f"{W}/nope.txt", content="x", expected_mtime=1)),
        ("ext write stale", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, j(path=f"{W}/ext/e.txt", content="x", expected_mtime=1.5)),
        ("ext write not json", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, "[1]"),
        ("ext write", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:write}"}, '{"path": "{R}/work/ext/e.txt", "content": "edited\\n", "expected_mtime": {M}}'),
        ("ext read after write", "GET", f"/api/ext/read?path={W}/ext/e.txt", {"Authorization": "Bearer {K:read}"}, None),
        ("ext write in folder", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:folder}"}, '{"path": "{R}/work/ext/sub/f.txt", "content": "x", "expected_mtime": 1}'),
        ("ext write out of folder", "POST", "/api/ext/write", {**JSON, "Authorization": "Bearer {K:folder}"}, j(path=f"{W}/ext/e.txt", content="x", expected_mtime=1)),
        ("ext revoke unknown", "DELETE", "/api/ext/tokens/nope", LOGIN, None),
        ("ext revoke no login", "DELETE", "/api/ext/tokens/{I:read}", {}, None),
        ("ext revoke", "DELETE", "/api/ext/tokens/{I:read}", LOGIN, None),
        ("ext ping revoked", "GET", "/api/ext/ping", {"Authorization": "Bearer {K:read}"}, None),
        ("ext list after revoke", "GET", "/api/ext/tokens", LOGIN, None),
        # M8 Save as zip: the saved archive is checked through /api/archive (its listing), not by its bytes.
        ("zip-save no names", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names=[])),
        ("zip-save names not list", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names="e.txt")),
        ("zip-save bad name", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names=["../x"])),
        ("zip-save one", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names=["e.txt"])),
        ("zip-save one again", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names=["e.txt"])),
        ("zip-save list one", "GET", f"/api/archive?path={W}/ext/e.txt.zip", {}, None),
        ("zip-save named", "POST", "/api/zip-save", JSON, j(path=f"{W}/ext", names=["e.txt", "sub"], name="both")),
        ("zip-save list named", "GET", f"/api/archive?path={W}/ext/both.zip", {}, None),
        ("zip-save paths", "POST", "/api/zip-save", JSON, j(paths=[f"{W}/ext/sub/f.txt", f"{W}/ext/e.txt"])),
        ("zip-save outside", "POST", "/api/zip-save", JSON, j(path="/etc", names=["passwd"])),
        ("zip-save not json", "POST", "/api/zip-save", JSON, "[1]"),
        # M8 extract, answers and what landed on disk (checked through /api/list-like folder sizes via /api/meta).
        ("extract plain", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip")),
        ("extract plain again", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip")),
        ("extract plain meta", "GET", f"/api/meta?path={W}/arc/plain/sub/deeper/three.txt", {}, None),
        ("extract plain meta 2", "GET", f"/api/meta?path={W}/arc/plain%20(2)/one.txt", {}, None),
        ("extract into dest", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip", dest=f"{W}/arc/out")),
        ("extract into dest clash", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip", dest=f"{W}/arc/out")),
        ("extract dest meta", "GET", f"/api/meta?path={W}/arc/out/sub/two.txt", {}, None),
        ("extract dest not folder", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip", dest=f"{W}/arc/plain.zip")),
        ("extract dest outside", "POST", "/api/extract", JSON, j(path=f"{W}/arc/plain.zip", dest="/tmp")),
        ("extract flatten", "POST", "/api/extract", JSON, j(path=f"{W}/arc/wrapped.zip", flatten=True)),
        ("extract flatten meta", "GET", f"/api/meta?path={W}/arc/wrapped/b/c.txt", {}, None),
        ("extract no flatten", "POST", "/api/extract", JSON, j(path=f"{W}/arc/wrapped.zip")),
        ("extract no flatten meta", "GET", f"/api/meta?path={W}/arc/wrapped%20(2)/top/a.txt", {}, None),
        ("extract evil", "POST", "/api/extract", JSON, j(path=f"{W}/arc/evil.zip")),
        ("extract evil left nothing", "GET", f"/api/meta?path={W}/arc/evil", {}, None),
        ("extract abs", "POST", "/api/extract", JSON, j(path=f"{W}/arc/abs.zip")),
        ("extract blocked", "POST", "/api/extract", JSON, j(path=f"{W}/arc/blocked.zip")),
        ("extract backslash", "POST", "/api/extract", JSON, j(path=f"{W}/arc/backslash.zip")),
        ("extract backslash meta", "GET", f"/api/meta?path={W}/arc/backslash/win/path.txt", {}, None),
        ("extract link", "POST", "/api/extract", JSON, j(path=f"{W}/arc/link.zip")),
        ("extract locked", "POST", "/api/extract", JSON, j(path=f"{W}/arc/locked.zip")),
        ("extract broken", "POST", "/api/extract", JSON, j(path=f"{W}/arc/broken.zip")),
        ("extract broken left nothing", "GET", f"/api/meta?path={W}/arc/broken", {}, None),
        ("extract tgz", "POST", "/api/extract", JSON, j(path=f"{W}/arc/t.tar.gz", flatten=True)),
        ("extract tgz meta", "GET", f"/api/meta?path={W}/arc/t/y/z.txt", {}, None),
        ("extract tgz no link", "GET", f"/api/meta?path={W}/arc/t/link", {}, None),
        ("extract tbz", "POST", "/api/extract", JSON, j(path=f"{W}/arc/t.tar.bz2")),
        ("extract txz", "POST", "/api/extract", JSON, j(path=f"{W}/arc/t.tar.xz")),
        ("extract tar", "POST", "/api/extract", JSON, j(path=f"{W}/arc/t.tar")),
        ("extract tar meta", "GET", f"/api/meta?path={W}/arc/t%20(4)/r/x.txt", {}, None),
        ("extract not archive", "POST", "/api/extract", JSON, j(path=f"{W}/arc/notarchive.zip")),
        ("extract rar", "POST", "/api/extract", JSON, j(path=f"{W}/arc/song.rar")),
        ("extract folder", "POST", "/api/extract", JSON, j(path=f"{W}/arc/out")),
        ("extract missing", "POST", "/api/extract", JSON, j(path=f"{W}/arc/nope.zip")),
        ("extract outside", "POST", "/api/extract", JSON, j(path="/etc/hostname")),
        ("extract not json", "POST", "/api/extract", JSON, "[1]"),
        # M8 encrypt/decrypt: not compared. Since 2026-11-26 (R482) the Rust edition writes .crypt.tar archives and the
        # frozen Python edition still writes .tar.age, so they differ on purpose; tests/crypt_api.py covers it.
        # M8 junk cleanup: a dry run lists, apply moves to the trash (deepest first); links, build and denylisted folders untouched.
        ("junk list", "POST", "/api/cleanup-junk", JSON, j(path=f"{W}/junk")),
        ("junk list apply not true", "POST", "/api/cleanup-junk", JSON, j(path=f"{W}/junk", apply=1)),
        ("junk file", "POST", "/api/cleanup-junk", JSON, j(path=f"{W}/junk/keep/real.txt")),
        ("junk outside", "POST", "/api/cleanup-junk", JSON, j(path="/etc")),
        ("junk missing path", "POST", "/api/cleanup-junk", JSON, j()),
        ("junk not json", "POST", "/api/cleanup-junk", JSON, "[1]"),
        ("junk apply", "POST", "/api/cleanup-junk", JSON, j(path=f"{W}/junk", apply=True)),
        ("junk list after", "POST", "/api/cleanup-junk", JSON, j(path=f"{W}/junk")),
        ("junk trash", "GET", "/api/trash", {}, None),
        # M6 photo tools (only where exiftool is installed: tests/photos.sh runs this inside the app's image).
        *(() if not HAVE_EXIFTOOL else (
        ("thumb big", "GET", f"/api/thumb?path={W}/photos/big.jpg", {}, None),
        ("thumb big again", "GET", f"/api/thumb?path={W}/photos/big.jpg", {}, None),
        ("thumb dim 64", "GET", f"/api/thumb?path={W}/photos/big.jpg&dim=64", {}, None),
        ("thumb dim tiny", "GET", f"/api/thumb?path={W}/photos/big.jpg&dim=3", {}, None),
        ("thumb dim view", "GET", f"/api/thumb?path={W}/photos/big.jpg&dim=1200", {}, None),
        ("thumb dim bad", "GET", f"/api/thumb?path={W}/photos/big.jpg&dim=x", {}, None),
        ("thumb turned", "GET", f"/api/thumb?path={W}/photos/turned.jpg", {}, None),
        ("anydoc doc.docx", "GET", f"/api/anydoc-preview?path={W}/photos/doc.docx", {}, None),
        ("odf doc.docx", "GET", f"/api/odf-preview?path={W}/photos/doc.docx", {}, None),
        ("anydoc doc.odt", "GET", f"/api/anydoc-preview?path={W}/photos/doc.odt", {}, None),
        ("odf doc.odt", "GET", f"/api/odf-preview?path={W}/photos/doc.odt", {}, None),
        ("anydoc broken.docx", "GET", f"/api/anydoc-preview?path={W}/photos/broken.docx", {}, None),
        ("odf broken.docx", "GET", f"/api/odf-preview?path={W}/photos/broken.docx", {}, None),
        ("anydoc passwords.docx", "GET", f"/api/anydoc-preview?path={W}/photos/passwords.docx", {}, None),
        ("odf passwords.docx", "GET", f"/api/odf-preview?path={W}/photos/passwords.docx", {}, None),
        ("anydoc notes.txt", "GET", f"/api/anydoc-preview?path={W}/photos/notes.txt", {}, None),
        ("odf notes.txt", "GET", f"/api/odf-preview?path={W}/photos/notes.txt", {}, None),
        ("anydoc nope.docx", "GET", f"/api/anydoc-preview?path={W}/photos/nope.docx", {}, None),
        ("odf nope.docx", "GET", f"/api/odf-preview?path={W}/photos/nope.docx", {}, None),
        ("anydoc again", "GET", f"/api/anydoc-preview?path={W}/photos/doc.docx", {}, None),
        ("odf outside", "GET", "/api/odf-preview?path=/etc/hostname", {}, None),
        *[(f"meta {n}", "GET", f"/api/meta?path={W}/photos/m/{n}", {}, None) for n in META_FILES],
        *[(f"meta capture {n}", "GET", f"/api/meta?path={W}/photos/m/{n}&capture=1", {}, None) for n in META_FILES],
        ("meta live pair", "GET", f"/api/meta?path={W}/photos/IMG_1.jpg", {}, None),
        ("meta avi", "GET", f"/api/meta?path={W}/photos/clip.avi", {}, None),
        ("meta fake avi", "GET", f"/api/meta?path={W}/photos/x.avi", {}, None),
        ("meta heic", "GET", f"/api/meta?path={W}/photos/pic.heic", {}, None),
        ("meta link", "GET", f"/api/meta?path={W}/photos/links/to-a.jpg", {}, None),
        ("meta fake png", "GET", f"/api/meta?path={W}/photos/fake.png", {}, None),
        ("meta pal.png", "GET", f"/api/meta?path={W}/photos/pal.png", {}, None),
        ("rawview heic", "GET", f"/api/raw?path={W}/photos/pic.heic", {}, None),
        ("rawview heic again", "GET", f"/api/raw?path={W}/photos/pic.heic", {}, None),
        ("rawview heic download", "GET", f"/api/raw?path={W}/photos/pic.heic&download=1", {}, None),
        ("rawview avi start", "GET", f"/api/raw?path={W}/photos/clip.avi", {}, None),
        ("rawview avi ready", "GET", f"/api/raw?path={W}/photos/clip.avi", lambda: (time.sleep(6), ({}, b""))[1], None),
        ("rawview avi download", "GET", f"/api/raw?path={W}/photos/clip.avi&download=1", {}, None),
        ("rawview mp4 as is", "GET", f"/api/raw?path={W}/photos/fine.mp4", {}, None),
        ("rawview fake avi start", "GET", f"/api/raw?path={W}/photos/x.avi", {}, None),
        ("rawview fake avi failed", "GET", f"/api/raw?path={W}/photos/x.avi", lambda: (time.sleep(6), ({}, b""))[1], None),
        ("bydate capture all", "GET", "/api/by-date?field=capture", {}, None),
        ("bydate capture 2021", "GET", "/api/by-date?field=capture&from=2021-01-01&to=2021-12-31", {}, None),
        ("bydate capture day", "GET", "/api/by-date?field=capture&from=2021-05-06&to=2021-05-06", {}, None),
        ("bydate capture empty", "GET", "/api/by-date?field=capture&from=1990-01-01&to=1990-01-02", {}, None),
        ("bydate capture bad from", "GET", "/api/by-date?field=capture&from=yesterday", {}, None),
        ("bydate capture bad to", "GET", "/api/by-date?field=capture&to=2021-13-01", {}, None),
        ("bydate capture reversed", "GET", "/api/by-date?field=capture&from=2022-01-01&to=2021-01-01", {}, None),
        ("bydate capture short day", "GET", "/api/by-date?field=capture&from=2021-5-6&to=2021-05-06", {}, None),
        ("thumb alpha", "GET", f"/api/thumb?path={W}/photos/alpha.png", {}, None),
        ("thumb gif", "GET", f"/api/thumb?path={W}/photos/pal.gif", {}, None),
        ("thumb webp", "GET", f"/api/thumb?path={W}/photos/grey.webp", {}, None),
        ("thumb bmp", "GET", f"/api/thumb?path={W}/photos/small.bmp", {}, None),
        *(() if not shutil.which("heif-dec") else (
        ("thumb heic", "GET", f"/api/thumb?path={W}/photos/pic.heic", {}, None),
        ("thumb heic view", "GET", f"/api/thumb?path={W}/photos/pic.heic&dim=1500", {}, None),)),
        ("thumb svg", "GET", f"/api/thumb?path={W}/photos/pic.svg", {}, None),
        ("thumb fake", "GET", f"/api/thumb?path={W}/photos/fake.png", {}, None),
        ("thumb text", "GET", f"/api/thumb?path={W}/photos/notes.txt", {}, None),
        ("thumb folder", "GET", f"/api/thumb?path={W}/photos/sub", {}, None),
        ("thumb link", "GET", f"/api/thumb?path={W}/photos/links/to-a.jpg", {}, None),
        ("thumb outside", "GET", "/api/thumb?path=/etc/passwd", {}, None),
        *(() if not shutil.which("ffmpeg") else (
        ("thumb video", "GET", f"/api/thumb?path={W}/photos/v.mp4", {}, None),
        ("thumb bad video", "GET", f"/api/thumb?path={W}/photos/IMG_1.mov", {}, None),
        ("thumb bad video again", "GET", f"/api/thumb?path={W}/photos/IMG_1.mov", {}, None),)),
        ("capture dates", "GET", f"/api/capture-dates?path={W}/photos", {}, None),
        ("capture dates cached", "GET", f"/api/capture-dates?path={W}/photos", {}, None),
        ("capture dates link", "GET", f"/api/capture-dates?path={W}/photos/links", {}, None),
        ("capture dates file", "GET", f"/api/capture-dates?path={W}/photos/a.jpg", {}, None),
        ("capture dates outside", "GET", "/api/capture-dates?path=/etc", {}, None),
        ("set date bad", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-01-02 03:04:05")),
        ("set date month 13", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-13-02T03:04:05")),
        ("set date year 0", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="0000-01-02T03:04:05")),
        ("set date offset bool", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-01-02T03:04:05", offset_minutes=True)),
        ("set date offset float", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-01-02T03:04:05", offset_minutes=60.0)),
        ("set date offset range", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-01-02T03:04:05", offset_minutes=900)),
        ("set date not media", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/notes.txt", date="2020-01-02T03:04:05")),
        ("set date avi", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/x.avi", date="2020-01-02T03:04:05")),
        ("set date folder", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/sub", date="2020-01-02T03:04:05")),
        ("set date image", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/a.jpg", date="2020-01-02T03:04:05", offset_minutes=60)),
        ("set date image west", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/b.jpg", date="2019-07-08T23:59:58", offset_minutes=-330)),
        *(() if not shutil.which("ffmpeg") else (
        ("set date video", "POST", "/api/set-capture-date", JSON, j(path=f"{W}/photos/v.mp4", date="2018-03-04T05:06:07", offset_minutes=120)),)),
        ("capture dates after", "GET", f"/api/capture-dates?path={W}/photos", {}, None),
        ("rename by date no paths", "POST", "/api/rename-by-date", JSON, j(paths=[])),
        ("rename by date not list", "POST", "/api/rename-by-date", JSON, j(paths=f"{W}/photos/a.jpg")),
        ("rename by date dry", "POST", "/api/rename-by-date", JSON, j(paths=[f"{W}/photos/{n}" for n in
            ("a.jpg", "b.jpg", "IMG_1.jpg", "clash.jpg", "2021-05-06--already.jpg", "r.jpg", "nope.jpg", "notes.txt", "sub")])),
        ("rename by date outside", "POST", "/api/rename-by-date", JSON, j(paths=["/etc/passwd"])),
        ("rename by date apply", "POST", "/api/rename-by-date", JSON, j(paths=[f"{W}/photos/{n}" for n in ("a.jpg", "b.jpg", "IMG_1.jpg", "clash.jpg")], apply=True)),
        ("rename batches", "GET", "/api/rename-batches", {}, None),
        ("rename undo bad id", "POST", "/api/rename-undo", JSON, j(id="../x")),
        ("rename undo unknown", "POST", "/api/rename-undo", JSON, j(id="20200101000000-abcdef12")),
        ("rename undo dry", "POST", "/api/rename-undo", JSON, '{"id": "{B}"}'),
        ("rename undo apply", "POST", "/api/rename-undo", JSON, '{"id": "{B}", "apply": true}'),
        ("rename undo again", "POST", "/api/rename-undo", JSON, '{"id": "{B}", "apply": true}'),
        ("rename batches after", "GET", "/api/rename-batches", {}, None),
        ("rotate bad direction", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/r.jpg", direction="up")),
        ("rotate folder", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/sub")),
        ("rotate gif", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/anim.gif")),
        ("rotate jpg right", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/r.jpg")),
        ("rotate jpg right again", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/r.jpg", direction="right")),
        ("rotate jpg left", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/r.jpg", direction="left")),
        ("rotate tif left", "POST", "/api/rotate-image", JSON, j(path=f"{W}/photos/t.tif", direction="left")),
        ("rotate px pal.png right", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/pal.png", "direction": "right"})),
        ("rotate px pal.png left", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/pal.png", "direction": "left"})),
        ("rotate px g16.png left", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/g16.png", "direction": "left"})),
        ("rotate px ll.webp right", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/ll.webp", "direction": "right"})),
        ("rotate px lossy.webp left", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/lossy.webp", "direction": "left"})),
        ("rotate px anim.webp right", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/anim.webp", "direction": "right"})),
        ("rotate px pic.heic right", "POST", "/api/rotate-image", {"Content-Type": "application/json"}, json.dumps({"path": f"{W}/photos/pic.heic", "direction": "right"})),
        ("viewer rotate jpg", "POST", "/api/file-view/rotate", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/big.jpg&direction=left"),
        ("viewer rotate default", "POST", "/api/file-view/rotate", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/big.jpg"),
        ("viewer rotate bad", "POST", "/api/file-view/rotate", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/big.jpg&direction=up"),
        ("viewer rotate png", "POST", "/api/file-view/rotate", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/alpha.png&direction=right"),
        ("viewer rotate outside", "POST", "/api/file-view/rotate", {"Content-Type": "application/x-www-form-urlencoded"}, "path=/etc/hostname"),
        ("viewer delete next", "POST", "/api/file-view/delete", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/b.jpg"),
        ("viewer delete folder", "POST", "/api/file-view/delete", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/sub"),
        ("viewer delete missing", "POST", "/api/file-view/delete", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/nope.jpg"),
        ("viewer delete outside", "POST", "/api/file-view/delete", {"Content-Type": "application/x-www-form-urlencoded"}, "path=/etc/hostname"),
        ("viewer delete last", "POST", "/api/file-view/delete", {"Content-Type": "application/x-www-form-urlencoded"}, f"path={W}/photos/links/real.jpg"),
        ("rotate outside", "POST", "/api/rotate-image", JSON, j(path="/etc/hostname")),
        )),
        ("csrf write", "POST", "/api/mkdir", {"Sec-Fetch-Site": "cross-site", **JSON}, j(path=W, name="evil")),
        ("wrong method on write", "GET", "/api/mkdir", {}, None),
    ]


def normalize(root: Path, body: bytes, keep_mtime=False) -> str:
    text = body.decode("utf-8", "replace").replace(str(root), "<R>")
    if keep_mtime:
        # The time an extracted file was given comes from the archive: it must match, not be masked.
        text = re.sub(r'"mtime":\s*([-0-9.e+]+)', r'"mtime_kept":\1', text)
    text = re.sub(r"\d{14}-[0-9a-f]{8}", "<ID>", text)
    text = re.sub(r'("(?:atime|ctime)":)\s*[-0-9.e+]+', r"\1<T>", text)
    text = re.sub(r'("at":)\s*[-0-9.e+]+', r"\1<T>", text)
    text = re.sub(r'("(?:mtime|deleted_at|expires|created)":)\s*[-0-9.e+]+', r"\1<T>", text)
    text = re.sub(r'"token":\s*"[0-9a-f]{64}"', '"token":"<K>"', text)
    text = re.sub(r'"id":\s*"[0-9a-f]{12}"', '"id":"<I>"', text)
    return text


def main():
    if not RUST_BIN.exists():
        raise SystemExit("build first: cargo build --release")
    tmp = Path(tempfile.mkdtemp(prefix="pcmanfm-compat-w-"))
    base = Path(os.path.realpath(tmp))
    roots = {PY_PORT: base / "py", RS_PORT: base / "rs"}
    procs = []
    try:
        for port, cmd in ((PY_PORT, [PY_PYTHON, str(PY_REPO / "server.py")]), (RS_PORT, [str(RUST_BIN)])):
            root = roots[port]
            root.mkdir()
            cfg = build_tree(root)
            env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(root / "state"), PCMANFM_PORT=str(port),
                       PCMANFM_HOST="127.0.0.1", PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0",
                       PCMANFM_FRONTEND_DIR=str(PY_REPO), PCMANFM_DENY_LOG=str(root / "denied.log"))
            procs.append(subprocess.Popen(cmd, env=env, cwd=str(PY_REPO if port == PY_PORT else HERE),
                                          stdout=subprocess.DEVNULL, stderr=open(root / "server.err", "w")))
        wait_up(PY_PORT)
        wait_up(RS_PORT)
        last_trash = {PY_PORT: "", RS_PORT: ""}
        made = {PY_PORT: {}, RS_PORT: {}}
        last_mtime = {PY_PORT: "0", RS_PORT: "0"}
        last_batch = {PY_PORT: "", RS_PORT: ""}
        failures = []
        expected, settled = [], set()
        for label, method, path, headers, body in steps():
            if method == "SWAP":
                # Each server is next handed the file the other one wrote: either edition opens the other's output.
                pa, pb = roots[PY_PORT] / path, roots[RS_PORT] / path
                da, db = pa.read_bytes(), pb.read_bytes()
                pa.write_bytes(db)
                pb.write_bytes(da)
                print(f"ok   --- ---  {label}")
                continue
            answers = {}
            for port, root in roots.items():
                def sub(t, port=port, root=root):
                    t = t.replace("{R}", str(root)).replace("{T}", last_trash[port]).replace("{M}", last_mtime[port]).replace("{B}", last_batch[port])
                    return re.sub(r"\{([KI]):(\w+)\}", lambda m: made[port].get(m.group(2), ("", ""))[m.group(1) == "I"], t)
                h, b = headers, body
                if isinstance(h, dict):
                    h = {k: sub(v) for k, v in h.items()}
                if callable(h):
                    h, b = h()
                    b = b.replace(b"{R}", str(root).encode())
                else:
                    b = sub(b).encode() if isinstance(b, str) else b
                status, data = call(port, method, sub(path), h, b)
                answers[port] = (status, normalize(root, data, label.startswith("extract") and label.endswith("meta")))
                if label.startswith("odf") and status == 200:
                    # soffice stamps every PDF with the time: a PDF of some pages is what must match.
                    answers[port] = (status, f"{data[:5]!r} pages={len(re.findall(rb'/Type\s*/Page[^s]', data))}")
                if label.startswith("rawview") and status == 200 and data[:3] == b"\xff\xd8\xff":
                    pass
                if (label.startswith("thumb") or (label.startswith("rawview") and data[:3] == b"\xff\xd8\xff")) and status == 200:
                    # Pillow and the image crate encode differently: what must match is the picture's shape.
                    from PIL import Image
                    import io
                    with Image.open(io.BytesIO(data)) as im:
                        answers[port] = (status, f"{im.format} {im.size} {im.mode}")
                try:
                    got = json.loads(data)
                except ValueError:
                    got = None
                if isinstance(got, dict) and label.startswith("ext make ") and "token" in got:
                    made[port][label.split()[-1]] = (got["token"], got["id"])
                if isinstance(got, dict) and got.get("batch"):
                    last_batch[port] = got["batch"]
                if isinstance(got, dict) and label.startswith("ext read") and "mtime" in got:
                    last_mtime[port] = repr(got["mtime"])
                m = re.search(r'"(?:trashed|id)":\s*"([^"]+)"', data.decode("utf-8", "replace"))
                if m and ("trashed" in data.decode("utf-8", "replace")):
                    last_trash[port] = re.search(r'"trashed":\s*"([^"]+)"', data.decode()).group(1)
            diffs = []
            a, b = answers[PY_PORT], answers[RS_PORT]
            if a[0] != b[0]:
                diffs.append(f"status {a[0]} != {b[0]}")
            if a[1] != b[1]:
                at = next((i for i, (x, y) in enumerate(zip(a[1], b[1])) if x != y), min(len(a[1]), len(b[1])))
                at = max(0, at - 80) if at > 300 else 0
                diffs.append(f"body{f' from {at}' if at else ''}: {a[1][at:at + 300]!r}\n        != {b[1][at:at + 300]!r}")
            if label in EXPECTED_DIFFERENCES:
                settled |= EXPECTED_DIFFERENCES[label][1]
            sa = {k: v for k, v in snapshot(roots[PY_PORT]).items() if k not in settled}
            sb = {k: v for k, v in snapshot(roots[RS_PORT]).items() if k not in settled}
            if sa != sb:
                only_a = sorted(set(sa) - set(sb))[:5]
                only_b = sorted(set(sb) - set(sa))[:5]
                changed = sorted(k for k in set(sa) & set(sb) if sa[k] != sb[k])[:5]
                diffs.append(f"tree differs: only python {only_a}, only rust {only_b}, changed {[(k, sa[k], sb[k]) for k in changed]}")
            if diffs and label in EXPECTED_DIFFERENCES:
                print(f"exp  {a[0]:>3} {b[0]:>3}  {label}")
                expected.append((label, diffs))
                continue
            print(f"{'ok  ' if not diffs else 'FAIL'} {a[0]:>3} {b[0]:>3}  {label}")
            if diffs:
                failures.append((label, diffs))
        for label, diffs in failures:
            print(f"\nFAIL {label}")
            for d in diffs:
                print("   ", d)
        for label, diffs in expected:
            print(f"\nexpected difference, {label}: {EXPECTED_DIFFERENCES[label][0]}")
            for d in diffs:
                print("   ", d[:300])
        print(f"\n{len(steps())} steps, {len(failures)} failures, {len(expected)} expected differences")
        return 1 if failures else 0
    finally:
        for p in procs:
            p.send_signal(signal.SIGINT)
        for p in procs:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
        if os.environ.get("KEEP"):
            print("kept", base)
        else:
            shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
