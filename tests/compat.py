#!/usr/bin/env python3
"""Compatibility test: the Python edition and the Rust edition, side by side, on the same folders and state.

Starts both servers on one fixture tree (Python on 9700, Rust on 9701), sends every request below to each, and
compares status, body and the headers the page or a browser acts on. Differences the Rust edition makes on purpose
(features not ported yet) are listed in EXPECTED_DIFFERENCES and reported, not failed.

    python3 tests/compat.py            # needs the python-final worktree (../PCManFM-Web-python with its .venv) and `cargo build --release`
"""

from urllib.parse import urlencode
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
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
# The Python edition is retired from main: compare against the python-final tag, checked out beside this repo
# (git worktree add ../PCManFM-Web-python python-final, plus a .venv there).
PY_REPO = Path(os.environ.get("PCMANFM_PY_REPO", HERE.parent / "PCManFM-Web-python"))
RUST_BIN = HERE / "target" / "release" / "pcmanfm-web"
PY_PORT, RS_PORT = 9700, 9701

# Headers compared byte for byte. Date, Expires and the page's CSP nonce change per request; Server differs by design.
COMPARED = ["content-type", "content-disposition", "content-length", "content-range", "accept-ranges", "etag",
            "last-modified", "cache-control", "content-security-policy", "x-content-type-options", "referrer-policy",
            "x-total-entries", "x-truncated", "retry-after"]


def build_tree(root: Path):
    ro, nested, many, outside = root / "ro", root / "ro" / "nested", root / "many", root / "outside"
    for d in (ro, nested, many, outside, ro / "sub", ro / ".ssh", ro / ".pcmanfm-web-trash"):
        d.mkdir(parents=True)
    (ro / "a.txt").write_text("alpha\nbeta needle\n")
    (ro / "é ü.txt").write_text("0123456789")
    (ro / "quote\"d.txt").write_text("q")
    (ro / "p.html").write_text("<b>x</b><script>alert(1)</script>")
    (ro / "x.svg").write_text("<svg xmlns='http://www.w3.org/2000/svg'/>")
    (ro / "empty.txt").write_text("")
    (ro / "doc.pdf").write_bytes(b"%PDF-1.4\n%%EOF\n")
    (ro / "notes.md").write_text("# hi\n")
    (ro / "Makefile").write_text("all:\n")
    (ro / "x.tar.gz").write_bytes(b"\x1f\x8b" + b"\0" * 20)
    (ro / "blob.bin").write_bytes(bytes(range(256)) * 40)
    for n in ("IMG_1.JPG", "IMG_1.HEIC", "IMG_2.jpeg"):
        (ro / n).write_bytes(b"\xff\xd8\xff" + b"\0" * 10)
    (ro / "IMG_1.MOV").write_bytes(b"\0" * 100)
    (ro / "IMG_2.mov").write_bytes(b"\0" * 100)
    (ro / ".env").write_text("KEY=1\n")
    (ro / "id_rsa").write_text("-----BEGIN OPENSSH PRIVATE KEY-----\n")
    (ro / "api_token.txt").write_text("token=abc\n")
    (ro / ".ssh" / "config").write_text("Host x\n")
    (ro / ".pcmanfm-web-trash" / "t.txt").write_text("t")
    (ro / "sub" / "b.txt").write_text("bravo\n")
    (nested / "n.txt").write_text("nested\n")
    (outside / "secret.txt").write_text("secret\n")
    # M3 reads: text in other encodings, a long log to window into, a secret file with a key block
    (ro / "u16.txt").write_bytes(b"\xff\xfe" + "héllo\nwörld\nthird line\n".encode("utf-16-le"))
    (ro / "bad.txt").write_bytes(b"ok \xff\xfe bad \xc3\n tail \xe2\x82")
    (ro / "long.log").write_text("".join(f"line {i:04} some text\n" for i in range(400)))
    (ro / "conf.env").write_text("# c\nUSER=bob\nPASS=hunter2\n-----BEGIN PRIVATE KEY-----\nabcd\n-----END PRIVATE KEY-----\nafter: x\n")  # secret-ok
    (ro / "sub" / "deep").mkdir()
    (ro / "sub" / "deep" / "d.bin").write_bytes(b"d" * 1000)
    import tarfile, zipfile, gzip, bz2, lzma, io
    with zipfile.ZipFile(ro / "t.zip", "w") as z:
        z.writestr("a/", ""); z.writestr("a/x.txt", "hello" * 10); z.writestr("b.txt", "bee")
    for suffix, mode in ((".tar", "w"), (".tar.gz", "w:gz"), (".tar.bz2", "w:bz2"), (".tar.xz", "w:xz")):
        with tarfile.open(ro / f"t{suffix}", mode) as t:
            for n, data in (("d/x.txt", b"xx" * 5), ("y.txt", b"y")):
                ti = tarfile.TarInfo(n); ti.size = len(data); t.addfile(ti, io.BytesIO(data))
            di = tarfile.TarInfo("d"); di.type = tarfile.DIRTYPE; t.addfile(di)
    (ro / "one.txt.gz").write_bytes(gzip.compress(b"abc"))
    (ro / "bad.zip").write_bytes(b"not a zip")
    # M4 find: a project with a .gitignore, office documents and a PDF
    hl = ro / "hl"
    hl.mkdir()
    for name, src in {
        "a.py": "import os\n\n@dec\nclass A(B):\n    def f(self, x=1.5):\n        \"\"\"doc\"\"\"\n        return x and not None  # c\n",
        "a.rs": "use std::io;\n/// doc\nfn main() { let x: u32 = 0x1f; println!(\"{x}\\n\"); }\n",
        "a.js": "const a = 1; // c\nfunction f(b) { return `t${b}` + 'q'; }\n",
        "a.ts": "interface I { a: number }\nexport const f = (x: string): I => ({ a: 1 });\n",
        "a.toml": "[package]\nname = \"x\" # c\nv = 1\n",
        "a.sh": "#!/bin/sh\nfor f in *; do echo \"$f\"; done\n",
        "Dockerfile": "FROM debian\nRUN apt-get update\n",
        "a.json": "{\"a\": [1, true, null]}\n",
        "a.yaml": "a: 1\nb: [x, 'y']\n",
        "a.c": "#include <stdio.h>\nint main(void) { return 0; }\n",
        "a.go": "package main\nfunc main() { var s = \"x\" }\n",
        "a.css": "body { color: #fff; }\n",
        "a.sql": "SELECT a FROM t WHERE b = 'x';\n",
        "a.html": "<!DOCTYPE html>\n<p class=\"x\">hi</p>\n",
        "a.md": "# T\n\n*em* `code`\n",
        "crlf.py": "x = 1\r\ny = 2\r\n",
        "noeol.py": "x = 1",
        "empty.py": "",
        "uni.py": "s = 'é ü 日本'  # ✓\n",
        "a.unknownext": "zzz\n",
        "a.csv": "a,b\n1,2\n",
    }.items():
        (hl / name).write_bytes(src.encode())
    (hl / "bin.py").write_bytes(b"x = 1\n\0\0")
    (hl / "bad.py").write_bytes(b"s = '\xff\xfe'\n")
    (hl / "big.py").write_text("x = 1\n" * 50000)
    md = ro / "md"
    (md / "sub dir").mkdir(parents=True)
    (md / "sub dir" / "pic one.png").write_bytes(b"\x89PNG")
    (md / "other.md").write_text("# o\n")
    (md / "data.bin").write_bytes(b"\0")
    (md / "page.html").write_text("<p>x</p>")
    links = ("[file](other.md) [frag](other.md#part-2) [dir](sub%20dir) [bin](data.bin) [html](page.html)\n"
             "[up](../a.txt) [secret](../.env) [trash](../.pcmanfm-web-trash/t.txt) [out](/etc/passwd) [abs](" + str(ro / "a.txt") + ")\n"
             "[js](javascript:alert(1)) [mail](mailto:a@b.c) [web](https://example.com/x?y=1&z=2) [anchor](#top) "
             "[proto](//evil.example/x) [file](file:///etc/passwd) [query](other.md?x=1) [missing](nope.md)\n\n"
             "![img](sub%20dir/pic%20one.png) ![data](data:image/png;base64,AAAA) ![svg](data:text/html,x)\n")
    (md / "links.md").write_text(links)
    (md / "doc.md").write_text("# Título é\n\n## Same\n\n## Same\n\nText *em* **b** `code`.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n"
                               "```py\nx = 1\n```\n\nNote[^1].\n\n[^1]: The foot.\n\n> quote\n\n- one\n- two\n\n1. a\n2. b\n\n<div>raw <b>html</b></div>\n")
    (md / "big.md").write_text("# big\n" + "x <y> & z\n" * 60000)
    (md / "secret.md").write_text("password = hunter2\n")  # secret-ok
    (md / "t.html").write_text("<a href=\"other.md\">a</a> <a href='sub%20dir'>b</a> <img src=sub%20dir/pic%20one.png> <a href=\"javascript:x\">j</a>\n"
                               "<A HREF=\"page.html#x y\">c</A> <video src=\"data.bin\"></video> <source src='../.env'> <a title=x href=\"&#47;etc&#47;passwd\">d</a>\n"
                               "<a href=\"other.md?q=1#f\">e</a> <audio src=\"//x.y/z\"></audio> <a href=#top>t</a> <link href=\"x.css\">\n")
    fv = ro / "fv"
    fv.mkdir()
    for n in ["a1.png", "a10.png", "a2.png", "B.mp4", "c.mp3", "d.pdf", "e.docx", "f.md", "g.html", "h.py", "i.txt", "j.unknown", ".hidden.png"]:
        (fv / n).write_bytes(b"x = 1\n# <c> & 'q'\n" if n.endswith((".py", ".txt")) else b"\x89PNG")
    (fv / "big.jpg").write_bytes(os.urandom(1_600_000))
    (fv / "bin.txt").write_bytes(b"\0\0")
    (fv / "huge.txt").write_bytes(b"y\n" * 1_100_000)
    (fv / "sub").mkdir()
    os.symlink(fv / "a1.png", fv / "a3.png")
    proj = ro / "proj"
    (proj / "build").mkdir(parents=True)
    (proj / "src").mkdir()
    (proj / "node_modules").mkdir()
    (proj / ".gitignore").write_text("# rules\nbuild/\n*.log\nsrc/gen.py\n!keep.log\n")
    (proj / "build" / "out.txt").write_text("Needle in build\n")
    (proj / "src" / "main.py").write_text("import os\nneedle = 1\nprint(needle, 'Needle')\nwordy needles\n")
    (proj / "src" / "gen.py").write_text("needle generated\n")
    (proj / "run.log").write_text("needle log\n")
    (proj / "node_modules" / "m.js").write_text("needle module\n")
    (proj / ".hidden.txt").write_text("needle hidden\n")
    with zipfile.ZipFile(proj / "doc.docx", "w") as z:
        z.writestr("word/document.xml", "<w:document><w:body><w:p><w:r><w:t>First para &amp; more</w:t></w:r></w:p><w:p><w:t>The needle is here</w:t></w:p></w:body></w:document>")
    with zipfile.ZipFile(proj / "deck.pptx", "w") as z:
        z.writestr("ppt/slides/slide2.xml", "<p:sld><a:p><a:t>slide two needle</a:t></a:p></p:sld>")
        z.writestr("ppt/slides/slide1.xml", "<p:sld><a:p><a:t>slide one</a:t></a:p></p:sld>")
    with zipfile.ZipFile(proj / "broken.docx", "w") as z:
        z.writestr("other.xml", "<x/>")
    stream = b"BT /F1 12 Tf 72 712 Td (Hello PDF needle) Tj ET"
    objs = [b"<< /Type /Catalog /Pages 2 0 R >>", b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream", b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    pdf, offs = b"%PDF-1.4\n", []
    for i, o in enumerate(objs, 1):
        offs.append(len(pdf)); pdf += b"%d 0 obj\n" % i + o + b"\nendobj\n"
    xref = len(pdf)
    pdf += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + b"".join(b"%010d 00000 n \n" % x for x in offs)
    pdf += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    (proj / "paper.pdf").write_bytes(pdf)
    for i, f in enumerate(sorted(proj.rglob("*"))):
        if f.is_file():
            os.utime(f, (1_750_000_000 + i * 86400, 1_750_000_000 + i * 86400))
    # M4 duplicates: copies, a hard link (not a copy), same head but a different tail, small files
    dups = ro / "dups"
    (dups / "deep").mkdir(parents=True)
    big = b"A" * 70000
    (dups / "one.bin").write_bytes(big); (dups / "two.bin").write_bytes(big); (dups / "deep" / "three.bin").write_bytes(big)
    os.link(dups / "one.bin", dups / "hard.bin")
    (dups / "tail.bin").write_bytes(big[:-1] + b"B")
    (dups / "s1.txt").write_bytes(b"small" * 300); (dups / "s2.txt").write_bytes(b"small" * 300)
    (dups / "tiny1").write_bytes(b"t"); (dups / "tiny2").write_bytes(b"t")
    for i, f in enumerate(sorted(dups.rglob("*"))):
        if f.is_file():
            os.utime(f, (1_760_000_000 + (i % 3) * 1000, 1_760_000_000 + (i % 3) * 1000))
    # M5 sqlite preview: tables and a view, every value type, a quoted table name, a secret-named database, a non-database
    import sqlite3
    con = sqlite3.connect(ro / "data.db")
    con.execute("CREATE TABLE t (i INTEGER, f REAL, s TEXT, b BLOB, n)")
    con.executemany("INSERT INTO t VALUES (?, ?, ?, ?, ?)", [(i, i / 4, f"r\u00e9{i}", bytes(i), None) for i in range(7)])
    con.execute('CREATE TABLE "we""ird" (x)'); con.execute('INSERT INTO "we""ird" VALUES (2.0)')
    con.execute("CREATE VIEW v AS SELECT i, s FROM t WHERE i > 3")
    con.commit(); con.close()
    con = sqlite3.connect(ro / "cookies.sqlite"); con.execute("CREATE TABLE c (v)"); con.commit(); con.close()
    os.symlink(ro / "a.txt", ro / "link_in")
    os.symlink(outside / "secret.txt", ro / "link_out")
    os.symlink(outside, ro / "dir_out")
    os.symlink(ro / "missing", ro / "broken")
    os.symlink(ro / "loop2", ro / "loop1")
    os.symlink(ro / "loop1", ro / "loop2")
    for i in range(14):
        (many / f"f{i:02}.txt").write_text("x" * (i * 7 % 13))
        os.utime(many / f"f{i:02}.txt", (1_700_000_000 + i * 977 % 50, 1_700_000_000 + i * 977 % 50))
    for i in range(3):
        (many / f"d{i}").mkdir()
    cfg = root / "folders.json"
    cfg.write_text(json.dumps([
        {"path": str(ro), "label": "ro", "read": True, "write": False},
        {"path": str(nested), "label": "nested", "read": True, "write": True, "delete": True},
        {"path": str(many), "read": True},
        {"path": str(root / "gone"), "label": "gone", "read": True},
        {"path": "relative/skipped", "read": True},
    ]))
    state = root / "state"
    state.mkdir()
    (state / "favorites.json").write_text(json.dumps([str(ro), str(ro / "sub"), str(outside), str(ro / "vanished"), 7]))
    (state / "pinned-files.json").write_text(json.dumps([str(ro / "a.txt")]))
    (state / "saved-searches.json").write_text(json.dumps([{"name": "s", "params": {"q": "x"}}, {"name": 1}]))
    trash = state / ".pcmanfm-web-trash"
    for tid, at, size in (("20261120000000-0000000a", time.time() - 3600, 5), ("20261121000000-0000000b", time.time() - 60, 7),
                          ("20200101000000-0000000c", 1_000, 9)):
        (trash / tid).mkdir(parents=True)
        (trash / tid / "meta.json").write_text(json.dumps({"id": tid, "deleted_at": at, "size": size, "name": f"{tid}.txt",
                                                           "original": str(ro / f"{tid}.txt")}))
    return ro, nested, many, outside, cfg, state


def wait_up(port):
    for _ in range(100):
        try:
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
            c.request("GET", "/health")
            if c.getresponse().status == 200:
                return
        except OSError:
            time.sleep(0.1)
    raise SystemExit(f"server on {port} did not start")


def call(port, method, path, headers=None, body=None):
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    h = {"Host": f"127.0.0.1:{port}"}
    h.update(headers or {})
    c.request(method, path, body=body, headers=h)
    r = c.getresponse()
    data = r.read()
    return r.status, {k.lower(): v for k, v in r.getheaders()}, data


def q(route, **kw):
    from urllib.parse import urlencode
    return route + ("?" + urlencode(kw, doseq=True) if kw else "")


ROUTE_DUMP = """
import server
for r in server.app.url_map.iter_rules():
    if r.endpoint != "static":
        for m in sorted(r.methods - {"HEAD", "OPTIONS"}):
            print(m, r.rule)
"""

# Known, intended differences: (request label, what) -> why.
EXPECTED_DIFFERENCES = {
    "zip secret inside": "2.0 keeps empty folders in a zip (fv/sub/); Python left them out",
    "version": "features and build differ by design; keys compared",
    "find term docs": "2.0 counts a document with no text part (broken.docx) as scanned, empty; Python skipped it",
    "find term docs ext": "2.0 counts a document with no text part (broken.docx) as scanned, empty; Python skipped it",
    "find link not followed": "Python reads a link to a file outside the allowlist; Rust does not follow links",
    "find bad regex": "the error names the regex engine's own message",
    "mdpreview secret.md": "Python-Markdown reads the ******** that masks a secret as emphasis markers; Rust shows the mask",
    "fileview a2.png": "Previous / Next: Python steps onto a3.png, a link; Rust does not follow links",
    "fileview a10.png": "Previous / Next: Python steps onto a3.png, a link; Rust does not follow links",
    "highlight crlf.py": "Pygments turns CRLF into LF, so its lines no longer match the file and Python shows plain text; "
                         "Rust keeps every character and colours the file",
}
if not shutil.which("heif-dec"):
    EXPECTED_DIFFERENCES["raw heic view"] = "this machine has pillow-heif but not heif-dec: Rust says 501 (needs heif-dec), Python tries and gets 415"


def main():
    if not RUST_BIN.exists():
        raise SystemExit("build first: cargo build --release")
    tmp = Path(tempfile.mkdtemp(prefix="pcmanfm-compat-"))
    root = Path(os.path.realpath(tmp))
    ro, nested, many, outside, cfg, state = build_tree(root)
    procs = []
    try:
        for port, cmd, st in ((PY_PORT, [str(PY_REPO / ".venv/bin/python"), str(PY_REPO / "server.py")], state),
                              (RS_PORT, [str(RUST_BIN)], state)):
            env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(st), PCMANFM_PORT=str(port),
                       PCMANFM_HOST="127.0.0.1", PCMANFM_MAX_LIST_ENTRIES="10", PCMANFM_INDEX_SECONDS="0",
                       PCMANFM_SWEEP_HOURS="0", PCMANFM_FRONTEND_DIR=str(PY_REPO), PCMANFM_WEBMACDOWN_PORT="9566",
                       PCMANFM_DENY_LOG=str(root / f"denied-{port}.log"))
            procs.append(subprocess.Popen(cmd, env=env, cwd=str(PY_REPO if port == PY_PORT else HERE),
                                          stdout=subprocess.DEVNULL, stderr=open(root / f"server-{port}.err", "w")))
        wait_up(PY_PORT)
        wait_up(RS_PORT)

        etag_probe = call(PY_PORT, "GET", q("/api/raw", path=str(ro / "a.txt")))[1]
        cases = [
            ("health", "GET", "/health", {}),
            ("index", "GET", "/", {}),
            ("manifest", "GET", "/manifest.json", {}),
            ("icon", "GET", "/icons/icon-192.png", {}),
            ("icon unknown", "GET", "/icons/x.png", {}),
            ("version", "GET", "/api/version", {}),
            ("folders", "GET", "/api/folders", {}),
            ("read", "GET", q("/api/read", path=str(ro / "a.txt")), {}),
            ("read empty", "GET", q("/api/read", path=str(ro / "empty.txt")), {}),
            ("read utf16", "GET", q("/api/read", path=str(ro / "u16.txt")), {}),
            ("read utf16 window", "GET", q("/api/read", path=str(ro / "u16.txt"), start="7", max="12"), {}),
            ("read utf16 lines", "GET", q("/api/read", path=str(ro / "u16.txt"), start="9", lines="1"), {}),
            ("read utf16 tail", "GET", q("/api/read", path=str(ro / "u16.txt"), tail="1", max="11"), {}),
            ("read bad utf8", "GET", q("/api/read", path=str(ro / "bad.txt")), {}),
            ("read binary", "GET", q("/api/read", path=str(ro / "blob.bin")), {}),
            ("read window", "GET", q("/api/read", path=str(ro / "long.log"), start="100", max="50"), {}),
            ("read window lines", "GET", q("/api/read", path=str(ro / "long.log"), start="100", max="50", lines="1"), {}),
            ("read tail", "GET", q("/api/read", path=str(ro / "long.log"), tail="1", max="60"), {}),
            ("read start past end", "GET", q("/api/read", path=str(ro / "long.log"), start="99999"), {}),
            ("read max zero", "GET", q("/api/read", path=str(ro / "long.log"), max="0"), {}),
            ("read bad number", "GET", q("/api/read", path=str(ro / "long.log"), start="x"), {}),
            ("read folder", "GET", q("/api/read", path=str(ro / "sub")), {}),
            ("read missing", "GET", q("/api/read", path=str(ro / "nope")), {}),
            ("read secret redacted", "GET", q("/api/read", path=str(ro / "conf.env")), {}),
            ("read secret window", "GET", q("/api/read", path=str(ro / "conf.env"), start="12"), {}),
            ("read secret in key block", "GET", q("/api/read", path=str(ro / "conf.env"), start="50"), {}),
            ("read token file", "GET", q("/api/read", path=str(ro / "api_token.txt")), {}),
            ("read hostile out", "GET", q("/api/read", path=str(ro / "link_out")), {}),
            ("archive t.zip", "GET", q("/api/archive", path=str(ro / "t.zip")), {}),
            ("archive t.tar", "GET", q("/api/archive", path=str(ro / "t.tar")), {}),
            ("archive t.tar.gz", "GET", q("/api/archive", path=str(ro / "t.tar.gz")), {}),
            ("archive t.tar.bz2", "GET", q("/api/archive", path=str(ro / "t.tar.bz2")), {}),
            ("archive t.tar.xz", "GET", q("/api/archive", path=str(ro / "t.tar.xz")), {}),
            ("archive one.txt.gz", "GET", q("/api/archive", path=str(ro / "one.txt.gz")), {}),
            ("archive bad.zip", "GET", q("/api/archive", path=str(ro / "bad.zip")), {}),
            ("archive a.txt", "GET", q("/api/archive", path=str(ro / "a.txt")), {}),
            ("archive sub", "GET", q("/api/archive", path=str(ro / "sub")), {}),
            ("archive secret", "GET", q("/api/archive", path=str(ro / "api_token.txt")), {}),
            ("meta a.txt", "GET", q("/api/meta", path=str(ro / "a.txt")), {}),
            ("meta sub", "GET", q("/api/meta", path=str(ro / "sub")), {}),
            ("meta link_in", "GET", q("/api/meta", path=str(ro / "link_in")), {}),
            ("meta link_out", "GET", q("/api/meta", path=str(ro / "link_out")), {}),
            ("meta dir_out", "GET", q("/api/meta", path=str(ro / "dir_out")), {}),
            ("meta broken", "GET", q("/api/meta", path=str(ro / "broken")), {}),
            ("meta empty.txt", "GET", q("/api/meta", path=str(ro / "empty.txt")), {}),
            ("meta blob.bin", "GET", q("/api/meta", path=str(ro / "blob.bin")), {}),
            ("meta t.zip", "GET", q("/api/meta", path=str(ro / "t.zip")), {}),
            ("meta t.tar", "GET", q("/api/meta", path=str(ro / "t.tar")), {}),
            ("meta t.tar.gz", "GET", q("/api/meta", path=str(ro / "t.tar.gz")), {}),
            ("meta one.txt.gz", "GET", q("/api/meta", path=str(ro / "one.txt.gz")), {}),
            ("meta bad.zip", "GET", q("/api/meta", path=str(ro / "bad.zip")), {}),
            ("meta api_token.txt", "GET", q("/api/meta", path=str(ro / "api_token.txt")), {}),
            ("meta nope", "GET", q("/api/meta", path=str(ro / "nope")), {}),
            ("meta capture", "GET", q("/api/meta", path=str(ro / "a.txt"), capture="1"), {}),
            ("meta no path", "GET", "/api/meta", {}),
            ("search names 'a'", "GET", q("/api/search-names", path=str(ro), q='a'), {}),
            ("search names 'A.TXT'", "GET", q("/api/search-names", path=str(ro), q='A.TXT'), {}),
            ("search names '*.txt'", "GET", q("/api/search-names", path=str(ro), q='*.txt'), {}),
            ("search names '[ab]*'", "GET", q("/api/search-names", path=str(ro), q='[ab]*'), {}),
            ("search names '[!a]*'", "GET", q("/api/search-names", path=str(ro), q='[!a]*'), {}),
            ("search names 't.?ar*'", "GET", q("/api/search-names", path=str(ro), q='t.?ar*'), {}),
            ("search names 'sub'", "GET", q("/api/search-names", path=str(ro), q='sub'), {}),
            ("search names 'secret'", "GET", q("/api/search-names", path=str(ro), q='secret'), {}),
            ("search names 'token'", "GET", q("/api/search-names", path=str(ro), q='token'), {}),
            ("search names 'zzz-none'", "GET", q("/api/search-names", path=str(ro), q='zzz-none'), {}),
            ("search names '  a  '", "GET", q("/api/search-names", path=str(ro), q='  a  '), {}),
            ("search names all roots", "GET", q("/api/search-names", q="a"), {}),
            ("search names missing q", "GET", q("/api/search-names", path=str(ro)), {}),
            ("search names blank q", "GET", q("/api/search-names", path=str(ro), q="  "), {}),
            ("search names file root", "GET", q("/api/search-names", path=str(ro / "a.txt"), q="a"), {}),
            ("search names outside", "GET", q("/api/search-names", path=str(outside), q="a"), {}),
            ("search 'line'", "GET", q("/api/search", path=str(ro), q='line'), {}),
            ("search 'LINE 03'", "GET", q("/api/search", path=str(ro), q='LINE 03'), {}),
            ("search 'bad'", "GET", q("/api/search", path=str(ro), q='bad'), {}),
            ("search 'ok'", "GET", q("/api/search", path=str(ro), q='ok'), {}),
            ("search 'x'", "GET", q("/api/search", path=str(ro), q='x'), {}),
            ("search 'secret'", "GET", q("/api/search", path=str(ro), q='secret'), {}),
            ("search 'hunter2'", "GET", q("/api/search", path=str(ro), q='hunter2'), {}),
            ("search 'PRIVATE'", "GET", q("/api/search", path=str(ro), q='PRIVATE'), {}),
            ("search 'é'", "GET", q("/api/search", path=str(ro), q='é'), {}),
            ("search 'zzz-none'", "GET", q("/api/search", path=str(ro), q='zzz-none'), {}),
            ("search ' line '", "GET", q("/api/search", path=str(ro), q=' line '), {}),
            ("search stream 'line'", "GET", q("/api/search", path=str(ro), q='line', stream="1"), {}),
            ("search stream 'bad'", "GET", q("/api/search", path=str(ro), q='bad', stream="1"), {}),
            ("search stream 'zzz-none'", "GET", q("/api/search", path=str(ro), q='zzz-none', stream="1"), {}),
            ("search all roots", "GET", q("/api/search", q="line"), {}),
            ("search missing q", "GET", q("/api/search", path=str(ro)), {}),
            ("search blank q", "GET", q("/api/search", path=str(ro), q="   "), {}),
            ("search outside", "GET", q("/api/search", path=str(outside), q="secret"), {}),
            ("search file root", "GET", q("/api/search", path=str(ro / "a.txt"), q="a"), {}),
            ("find name contains", "GET", q("/api/find", path=str(ro / "proj"), name="needle"), {}),
            ("find name glob", "GET", q("/api/find", path=str(ro / "proj"), name="*.py, *.TXT", name_mode="glob"), {}),
            ("find name regex", "GET", q("/api/find", path=str(ro / "proj"), name="^m.*\\.py$", name_mode="regex"), {}),
            ("find name cs", "GET", q("/api/find", path=str(ro / "proj"), name="Main", name_cs="1"), {}),
            ("find name bad mode", "GET", q("/api/find", path=str(ro / "proj"), name="x", name_mode="nope"), {}),
            ("find term", "GET", q("/api/find", path=str(ro / "proj"), t="needle"), {}),
            ("find term cs", "GET", q("/api/find", path=str(ro / "proj"), t="Needle", cs="1"), {}),
            ("find term word", "GET", q("/api/find", path=str(ro / "proj"), t="needle", word="1"), {}),
            ("find term regex", "GET", q("/api/find", path=str(ro / "proj"), t="need(le)?s?\\b", regex="1"), {}),
            ("find two terms any", "GET", q("/api/find", path=str(ro / "proj"), t=["import", "needle"]), {}),
            ("find two terms all", "GET", q("/api/find", path=str(ro / "proj"), t=["import", "needle"], all="1"), {}),
            ("find term docs", "GET", q("/api/find", path=str(ro / "proj"), t="needle", docs="1"), {}),
            ("find term docs ext", "GET", q("/api/find", path=str(ro / "proj"), t="needle", docs="1", ext="docx,pptx,pdf"), {}),
            ("find ext", "GET", q("/api/find", path=str(ro / "proj"), ext="py txt"), {}),
            ("find xext", "GET", q("/api/find", path=str(ro / "proj"), xext=".py", type="file"), {}),
            ("find type dir", "GET", q("/api/find", path=str(ro / "proj"), type="dir"), {}),
            ("find type file", "GET", q("/api/find", path=str(ro / "proj"), type="file"), {}),
            ("find type bad", "GET", q("/api/find", path=str(ro / "proj"), type="x"), {}),
            ("find min/max", "GET", q("/api/find", path=str(ro / "proj"), min_kb="0.01", max_kb="0.5"), {}),
            ("find min bad", "GET", q("/api/find", path=str(ro / "proj"), min_kb="abc"), {}),
            ("find after", "GET", q("/api/find", path=str(ro / "proj"), after="2025-06-20"), {}),
            ("find before", "GET", q("/api/find", path=str(ro / "proj"), before="2025-06-18"), {}),
            ("find after time", "GET", q("/api/find", path=str(ro / "proj"), after="2025-06-20T10:00"), {}),
            ("find after hour", "GET", q("/api/find", path=str(ro / "proj"), after="2025-06-20T10"), {}),
            ("find before zone", "GET", q("/api/find", path=str(ro / "proj"), before="2025-06-20T10:00:00+02:00"), {}),
            ("find after basic", "GET", q("/api/find", path=str(ro / "proj"), after="20250620"), {}),
            ("find date bad 2", "GET", q("/api/find", path=str(ro / "proj"), after="2025-6-20"), {}),
            ("find date bad", "GET", q("/api/find", path=str(ro / "proj"), after="20-1-1"), {}),
            ("find no hidden", "GET", q("/api/find", path=str(ro / "proj"), name="needle", hidden="0"), {}),
            ("find hidden name", "GET", q("/api/find", path=str(ro / "proj"), name="hidden"), {}),
            ("find xdir", "GET", q("/api/find", path=str(ro / "proj"), t="needle", xdir="src build"), {}),
            ("find gitignore", "GET", q("/api/find", path=str(ro / "proj"), t="needle", gitignore="1"), {}),
            ("find everything", "GET", q("/api/find", path=str(ro / "proj"), t="needle", everything="1"), {}),
            ("find no filter", "GET", q("/api/find", path=str(ro / "proj")), {}),
            ("find blank term", "GET", q("/api/find", path=str(ro / "proj"), t="  "), {}),
            ("find stream", "GET", q("/api/find", path=str(ro / "proj"), t="needle", stream="1"), {}),
            ("find stream names", "GET", q("/api/find", path=str(ro / "proj"), name="a", stream="1"), {}),
            ("find all roots", "GET", q("/api/find", name="needle"), {}),
            ("find outside", "GET", q("/api/find", path=str(outside), name="s"), {}),
            ("find file root", "GET", q("/api/find", path=str(ro / "a.txt"), name="a"), {}),
            ("find link not followed", "GET", q("/api/find", path=str(ro), t="secret"), {}),
            ("find bad regex", "GET", q("/api/find", path=str(ro / "proj"), t="(", regex="1"), {}),
            ("dups", "GET", q("/api/duplicates", path=str(ro / "dups")), {}),
            ("dups min 1", "GET", q("/api/duplicates", path=str(ro / "dups"), min_bytes="1"), {}),
            ("dups min big", "GET", q("/api/duplicates", path=str(ro / "dups"), min_bytes="100000"), {}),
            ("dups min bad", "GET", q("/api/duplicates", path=str(ro / "dups"), min_bytes="x"), {}),
            ("dups min 0", "GET", q("/api/duplicates", path=str(ro / "dups"), min_bytes="0"), {}),
            ("dups no path", "GET", q("/api/duplicates"), {}),
            ("dups ro", "GET", q("/api/duplicates", path=str(ro)), {}),
            ("dups outside", "GET", q("/api/duplicates", path=str(outside)), {}),
            ("dups file", "GET", q("/api/duplicates", path=str(ro / "a.txt")), {}),
            ("recent", "GET", q("/api/recent", path=str(ro)), {}),
            ("recent ctime", "GET", q("/api/recent", path=str(ro), field="ctime"), {}),
            ("recent hours", "GET", q("/api/recent", path=str(ro), hours="0.5"), {}),
            ("recent hours bad", "GET", q("/api/recent", path=str(ro), hours="x"), {}),
            ("recent all roots", "GET", q("/api/recent"), {}),
            ("recent outside", "GET", q("/api/recent", path=str(outside)), {}),
            ("recent many", "GET", q("/api/recent", path=str(many), hours="1e9"), {}),
            ("by-date many", "GET", q("/api/by-date", path=str(many), **{"from": "1700000010", "to": "1700000030"}), {}),
            ("by-date days", "GET", q("/api/by-date", path=str(ro), **{"from": "2025-06-17", "to": "2025-06-20"}), {}),
            ("by-date day short", "GET", q("/api/by-date", path=str(ro), **{"from": "2025-6-17"}), {}),
            ("by-date bad", "GET", q("/api/by-date", path=str(ro), **{"from": "17/06/2025"}), {}),
            ("by-date open", "GET", q("/api/by-date", path=str(many)), {}),
            ("by-date all roots", "GET", q("/api/by-date", **{"from": "0"}), {}),
            ("folder-types ro", "GET", q("/api/folder-types", path=str(ro)), {}),
            ("folder-types proj", "GET", q("/api/folder-types", path=str(ro / "proj")), {}),
            ("folder-types file", "GET", q("/api/folder-types", path=str(ro / "a.txt")), {}),
            ("folder-types outside", "GET", q("/api/folder-types", path=str(outside)), {}),
            ("folder-types missing", "GET", q("/api/folder-types"), {}),
            ("highlight a.py", "GET", q("/api/highlight", path=str(ro / "hl" / "a.py")), {}),
            ("highlight a.rs", "GET", q("/api/highlight", path=str(ro / "hl" / "a.rs")), {}),
            ("highlight a.js", "GET", q("/api/highlight", path=str(ro / "hl" / "a.js")), {}),
            ("highlight a.ts", "GET", q("/api/highlight", path=str(ro / "hl" / "a.ts")), {}),
            ("highlight a.toml", "GET", q("/api/highlight", path=str(ro / "hl" / "a.toml")), {}),
            ("highlight a.sh", "GET", q("/api/highlight", path=str(ro / "hl" / "a.sh")), {}),
            ("highlight Dockerfile", "GET", q("/api/highlight", path=str(ro / "hl" / "Dockerfile")), {}),
            ("highlight a.json", "GET", q("/api/highlight", path=str(ro / "hl" / "a.json")), {}),
            ("highlight a.yaml", "GET", q("/api/highlight", path=str(ro / "hl" / "a.yaml")), {}),
            ("highlight a.c", "GET", q("/api/highlight", path=str(ro / "hl" / "a.c")), {}),
            ("highlight a.go", "GET", q("/api/highlight", path=str(ro / "hl" / "a.go")), {}),
            ("highlight a.css", "GET", q("/api/highlight", path=str(ro / "hl" / "a.css")), {}),
            ("highlight a.sql", "GET", q("/api/highlight", path=str(ro / "hl" / "a.sql")), {}),
            ("highlight a.html", "GET", q("/api/highlight", path=str(ro / "hl" / "a.html")), {}),
            ("highlight a.md", "GET", q("/api/highlight", path=str(ro / "hl" / "a.md")), {}),
            ("highlight crlf.py", "GET", q("/api/highlight", path=str(ro / "hl" / "crlf.py")), {}),
            ("highlight noeol.py", "GET", q("/api/highlight", path=str(ro / "hl" / "noeol.py")), {}),
            ("highlight empty.py", "GET", q("/api/highlight", path=str(ro / "hl" / "empty.py")), {}),
            ("highlight uni.py", "GET", q("/api/highlight", path=str(ro / "hl" / "uni.py")), {}),
            ("highlight a.unknownext", "GET", q("/api/highlight", path=str(ro / "hl" / "a.unknownext")), {}),
            ("highlight a.csv", "GET", q("/api/highlight", path=str(ro / "hl" / "a.csv")), {}),
            ("highlight bin.py", "GET", q("/api/highlight", path=str(ro / "hl" / "bin.py")), {}),
            ("highlight bad.py", "GET", q("/api/highlight", path=str(ro / "hl" / "bad.py")), {}),
            ("highlight big.py", "GET", q("/api/highlight", path=str(ro / "hl" / "big.py")), {}),
            ("highlight secret", "GET", q("/api/highlight", path=str(ro / "conf.env")), {}),
            ("highlight folder", "GET", q("/api/highlight", path=str(ro / "hl")), {}),
            ("highlight outside", "GET", q("/api/highlight", path="/etc/passwd"), {}),
            ("highlight missing", "GET", q("/api/highlight", path=str(ro / "nope.py")), {}),
            ("mdpreview links.md", "GET", q("/api/md-preview", path=str(ro / "md" / "links.md")), {}),
            ("mdpreview doc.md", "GET", q("/api/md-preview", path=str(ro / "md" / "doc.md")), {}),
            ("mdpreview big.md", "GET", q("/api/md-preview", path=str(ro / "md" / "big.md")), {}),
            ("mdpreview secret.md", "GET", q("/api/md-preview", path=str(ro / "md" / "secret.md")), {}),
            ("htmlpreview t.html", "GET", q("/api/html-preview", path=str(ro / "md" / "t.html")), {}),
            ("mdpreview other.md", "GET", q("/api/md-preview", path=str(ro / "md" / "other.md")), {}),
            ("mdpreview wrong type", "GET", q("/api/md-preview", path=str(ro / "md" / "t.html")), {}),
            ("htmlpreview wrong type", "GET", q("/api/html-preview", path=str(ro / "md" / "doc.md")), {}),
            ("htmlpreview p.html", "GET", q("/api/html-preview", path=str(ro / "p.html")), {}),
            ("mdpreview notes", "GET", q("/api/md-preview", path=str(ro / "notes.md")), {}),
            ("mdpreview outside", "GET", q("/api/md-preview", path="/etc/x.md"), {}),
            ("mdpreview folder", "GET", q("/api/md-preview", path=str(ro / "md")), {}),
            ("fileview a1.png", "GET", q("/api/file-view", path=str(ro / "fv" / "a1.png")), {}),
            ("fileview a2.png", "GET", q("/api/file-view", path=str(ro / "fv" / "a2.png")), {}),
            ("fileview a10.png", "GET", q("/api/file-view", path=str(ro / "fv" / "a10.png")), {}),
            ("fileview big.jpg", "GET", q("/api/file-view", path=str(ro / "fv" / "big.jpg")), {}),
            ("fileview B.mp4", "GET", q("/api/file-view", path=str(ro / "fv" / "B.mp4")), {}),
            ("fileview c.mp3", "GET", q("/api/file-view", path=str(ro / "fv" / "c.mp3")), {}),
            ("fileview d.pdf", "GET", q("/api/file-view", path=str(ro / "fv" / "d.pdf")), {}),
            ("fileview e.docx", "GET", q("/api/file-view", path=str(ro / "fv" / "e.docx")), {}),
            ("fileview f.md", "GET", q("/api/file-view", path=str(ro / "fv" / "f.md")), {}),
            ("fileview g.html", "GET", q("/api/file-view", path=str(ro / "fv" / "g.html")), {}),
            ("fileview h.py", "GET", q("/api/file-view", path=str(ro / "fv" / "h.py")), {}),
            ("fileview i.txt", "GET", q("/api/file-view", path=str(ro / "fv" / "i.txt")), {}),
            ("fileview bin.txt", "GET", q("/api/file-view", path=str(ro / "fv" / "bin.txt")), {}),
            ("fileview huge.txt", "GET", q("/api/file-view", path=str(ro / "fv" / "huge.txt")), {}),
            ("fileview .hidden.png", "GET", q("/api/file-view", path=str(ro / "fv" / ".hidden.png")), {}),
            ("fileview big full", "GET", q("/api/file-view", path=str(ro / "fv" / "big.jpg"), full="1"), {}),
            ("fileview a1 full", "GET", q("/api/file-view", path=str(ro / "fv" / "a1.png"), full="1"), {}),
            ("fileview video full", "GET", q("/api/file-view", path=str(ro / "fv" / "B.mp4"), full="1"), {}),
            ("fileview unknown", "GET", q("/api/file-view", path=str(ro / "fv" / "j.unknown")), {}),
            ("fileview folder", "GET", q("/api/file-view", path=str(ro / "fv" / "sub")), {}),
            ("fileview missing", "GET", q("/api/file-view", path=str(ro / "fv" / "nope.png")), {}),
            ("fileview outside", "GET", q("/api/file-view", path="/etc/hostname"), {}),
            ("fileview secret", "GET", q("/api/file-view", path=str(ro / "conf.env")), {}),
            ("fileview shelf", "GET", q("/api/file-view", path=str(ro / "a.txt")), {}),
            # M8 zip downloads: compared by what the archive holds, not its bytes (the two zip writers lay headers out differently).
            ("zip folder", "GET", q("/api/zip", path=str(ro / "proj")), {}),
            ("zip file", "GET", q("/api/zip", path=str(ro / "a.txt")), {}),
            ("zip names", "GET", q("/api/zip", path=str(ro), names=["a.txt", "proj", "dups"]), {}),
            ("zip names named", "GET", q("/api/zip", path=str(ro), names=["a.txt"], name='we/ird"name'), {}),
            ("zip paths", "GET", q("/api/zip", paths=[str(ro / "a.txt"), str(ro / "proj" / "src")]), {}),
            ("zip paths same name", "GET", q("/api/zip", paths=[str(ro / "dups" / "a.txt"), str(ro / "a.txt")]), {}),
            ("zip secret", "GET", q("/api/zip", path=str(ro / "conf.env")), {}),
            ("zip secret inside", "GET", q("/api/zip", path=str(ro)), {}),
            ("zip outside", "GET", q("/api/zip", path=str(outside)), {}),
            ("zip link out", "GET", q("/api/zip", path=str(ro / "link_out")), {}),
            ("zip bad name", "GET", q("/api/zip", path=str(ro), names=["../x"]), {}),
            ("zip names not folder", "GET", q("/api/zip", path=str(ro / "a.txt"), names=["x"]), {}),
            ("zip missing", "GET", q("/api/zip"), {}),
            ("zip post form", "POST", "/api/zip", {"Content-Type": "application/x-www-form-urlencoded"},
             urlencode({"path": str(ro), "names": ["a.txt", "proj"]}, doseq=True)),
            ("sqlite tables", "GET", q("/api/sqlite-preview", path=str(ro / "data.db")), {}),
            ("sqlite t", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="t"), {}),
            ("sqlite t limit", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="t", limit="3"), {}),
            ("sqlite t limit 0", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="t", limit="0"), {}),
            ("sqlite t limit bad", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="t", limit="x"), {}),
            ("sqlite view", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="v"), {}),
            ("sqlite weird", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table='we"ird'), {}),
            ("sqlite no table", "GET", q("/api/sqlite-preview", path=str(ro / "data.db"), table="nope"), {}),
            ("sqlite secret", "GET", q("/api/sqlite-preview", path=str(ro / "cookies.sqlite")), {}),
            ("sqlite not db", "GET", q("/api/sqlite-preview", path=str(ro / "a.txt")), {}),
            ("sqlite folder", "GET", q("/api/sqlite-preview", path=str(ro / "sub")), {}),
            ("sqlite outside", "GET", q("/api/sqlite-preview", path=str(outside)), {}),
            ("sqlite missing", "GET", q("/api/sqlite-preview"), {}),
            ("cache thumb", "DELETE", "/api/thumb-cache", {}),
            ("cache odf", "DELETE", "/api/odf-cache", {}),
            ("cache anydoc", "DELETE", "/api/anydoc-cache", {}),
            ("cache heic", "DELETE", "/api/heic-cache", {}),
            ("cache video", "DELETE", "/api/video-cache", {}),
            ("cache wrong method", "GET", "/api/thumb-cache", {}),
            ("search names sid", "GET", q("/api/search-names", path=str(ro), q="a", sid="abcdef12", seq="3"), {}),
            ("proxied keeps the guard", "GET", q("/api/meta", path=str(ro / "a.txt")), {"Host": "evil.example"}),
            ("checksum", "GET", q("/api/checksum", path=str(ro / "a.txt")), {}),
            ("checksum empty", "GET", q("/api/checksum", path=str(ro / "empty.txt")), {}),
            ("checksum blob", "GET", q("/api/checksum", path=str(ro / "blob.bin")), {}),
            ("checksum folder", "GET", q("/api/checksum", path=str(ro / "sub")), {}),
            ("checksum hostile", "GET", q("/api/checksum", path=str(ro / "link_out")), {}),
            ("usage ro", "GET", q("/api/usage", path=str(ro)), {}),
            ("usage sub", "GET", q("/api/usage", path=str(ro / "sub")), {}),
            ("usage children", "GET", q("/api/usage", path=str(ro), children="1"), {}),
            ("usage many", "GET", q("/api/usage", path=str(many)), {}),
            ("usage file", "GET", q("/api/usage", path=str(ro / "a.txt")), {}),
            ("usage hostile", "GET", q("/api/usage", path=str(outside)), {}),
            ("list ro", "GET", q("/api/list", path=str(ro)), {}),
            ("list ro trailing slash", "GET", q("/api/list", path=str(ro) + "/"), {}),
            ("list via dotdot", "GET", q("/api/list", path=str(ro / "sub" / "..")), {}),
            ("list type mov", "GET", q("/api/list", path=str(ro), type="mov"), {}),
            ("list type .TXT", "GET", q("/api/list", path=str(ro), type=".TXT"), {}),
            ("list nested", "GET", q("/api/list", path=str(nested)), {}),
            ("list truncated by name", "GET", q("/api/list", path=str(many)), {}),
            ("list truncated by size desc", "GET", q("/api/list", path=str(many), sort="size", desc="1"), {}),
            ("list truncated by mtime", "GET", q("/api/list", path=str(many), sort="mtime"), {}),
            ("list truncated name desc", "GET", q("/api/list", path=str(many), sort="name", desc="1"), {}),
            ("list a file", "GET", q("/api/list", path=str(ro / "a.txt")), {}),
            ("list missing", "GET", q("/api/list", path=str(ro / "nope")), {}),
            ("list missing entry", "GET", q("/api/list", path=str(root / "gone")), {}),
            ("list no path", "GET", "/api/list", {}),
            ("list relative", "GET", q("/api/list", path="ro"), {}),
            ("list nul", "GET", "/api/list?path=" + str(ro) + "%00x", {}),
            # hostile paths: each is refused, and (for the allowlist rules) logged for fail2ban
            ("hostile outside", "GET", q("/api/list", path=str(outside)), {}),
            ("hostile etc", "GET", q("/api/list", path="/etc"), {}),
            ("hostile dotdot escape", "GET", q("/api/list", path=str(ro / ".." / "outside")), {}),
            ("hostile dir symlink out", "GET", q("/api/list", path=str(ro / "dir_out")), {}),
            ("hostile raw link out", "GET", q("/api/raw", path=str(ro / "link_out")), {}),
            ("hostile denylisted dir", "GET", q("/api/list", path=str(ro / ".ssh")), {}),
            ("hostile denylisted file", "GET", q("/api/raw", path=str(ro / ".ssh" / "config")), {}),
            ("hostile key file", "GET", q("/api/raw", path=str(ro / "id_rsa")), {}),
            ("hostile env", "GET", q("/api/raw", path=str(ro / ".env")), {}),
            ("hostile trash", "GET", q("/api/raw", path=str(ro / ".pcmanfm-web-trash" / "t.txt")), {}),
            ("hostile secret raw", "GET", q("/api/raw", path=str(ro / "api_token.txt")), {}),
            ("hostile loop", "GET", q("/api/raw", path=str(ro / "loop1")), {}),
            ("hostile host header", "GET", "/api/folders", {"Host": "evil.example"}),
            ("hostile csrf", "POST", "/api/mkdir", {"Sec-Fetch-Site": "cross-site", "Content-Type": "application/json"}),
            ("hostile origin", "POST", "/api/mkdir", {"Origin": "https://evil.example", "Content-Type": "application/json"}),
            ("forwarded ip", "GET", q("/api/list", path="/root"), {"X-Forwarded-For": "1.2.3.4, 100.64.1.2"}),
            ("raw", "GET", q("/api/raw", path=str(ro / "a.txt")), {}),
            ("raw head", "HEAD", q("/api/raw", path=str(ro / "a.txt")), {}),
            ("raw link in", "GET", q("/api/raw", path=str(ro / "link_in")), {}),
            ("raw unicode download", "GET", q("/api/raw", path=str(ro / "é ü.txt"), download="1"), {}),
            ("raw quoted name", "GET", q("/api/raw", path=str(ro / "quote\"d.txt"), download="1"), {}),
            ("raw html sandboxed", "GET", q("/api/raw", path=str(ro / "p.html")), {}),
            ("raw svg sandboxed", "GET", q("/api/raw", path=str(ro / "x.svg")), {}),
            ("raw pdf", "GET", q("/api/raw", path=str(ro / "doc.pdf")), {}),
            ("raw md", "GET", q("/api/raw", path=str(ro / "notes.md")), {}),
            ("raw makefile", "GET", q("/api/raw", path=str(ro / "Makefile")), {}),
            ("raw tar.gz", "GET", q("/api/raw", path=str(ro / "x.tar.gz")), {}),
            ("raw binary", "GET", q("/api/raw", path=str(ro / "blob.bin")), {}),
            ("raw empty", "GET", q("/api/raw", path=str(ro / "empty.txt")), {}),
            ("raw empty ranged", "GET", q("/api/raw", path=str(ro / "empty.txt")), {"Range": "bytes=0-1"}),
            ("raw heic download", "GET", q("/api/raw", path=str(ro / "IMG_1.HEIC"), download="1"), {}),
            ("raw heic view", "GET", q("/api/raw", path=str(ro / "IMG_1.HEIC")), {}),
            ("raw folder", "GET", q("/api/raw", path=str(ro / "sub")), {}),
            ("raw missing", "GET", q("/api/raw", path=str(ro / "nope")), {}),
            ("raw broken link", "GET", q("/api/raw", path=str(ro / "broken")), {}),
            ("range", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=100-199"}),
            ("range open", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=10000-"}),
            ("range suffix", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=-5"}),
            ("range past end", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=5-999999"}),
            ("range multi", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=0-1,5-6"}),
            ("range unsatisfiable", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "bytes=999999-"}),
            ("range garbage", "GET", q("/api/raw", path=str(ro / "blob.bin")), {"Range": "garbage"}),
            ("if-none-match", "GET", q("/api/raw", path=str(ro / "a.txt")), {"If-None-Match": etag_probe["etag"]}),
            ("if-none-match weak", "GET", q("/api/raw", path=str(ro / "a.txt")), {"If-None-Match": "W/" + etag_probe["etag"]}),
            ("if-none-match other", "GET", q("/api/raw", path=str(ro / "a.txt")), {"If-None-Match": '"nope"'}),
            ("if-modified-since", "GET", q("/api/raw", path=str(ro / "a.txt")), {"If-Modified-Since": etag_probe["last-modified"]}),
            ("if-modified-since old", "GET", q("/api/raw", path=str(ro / "a.txt")), {"If-Modified-Since": "Mon, 01 Jan 2001 00:00:00 GMT"}),
            ("if-range match", "GET", q("/api/raw", path=str(ro / "a.txt")), {"Range": "bytes=0-1", "If-Range": etag_probe["etag"]}),
            ("if-range stale", "GET", q("/api/raw", path=str(ro / "a.txt")), {"Range": "bytes=0-1", "If-Range": '"old"'}),
            ("disk", "GET", q("/api/disk", path=str(ro)), {}),
            ("disk outside", "GET", q("/api/disk", path=str(outside)), {}),
            ("redact", "GET", "/api/redact", {}),
            ("favorites", "GET", "/api/favorites", {}),
            ("pinned", "GET", "/api/pinned-files", {}),
            ("bookmarks missing", "GET", "/api/bookmarks-missing", {}),
            ("saved searches", "GET", "/api/saved-searches", {}),
            ("trash", "GET", "/api/trash", {}),
            ("unknown page", "GET", "/nope", {}),
            ("unknown api", "GET", "/api/nope", {}),
            ("wrong method", "POST", "/api/list", {"Content-Type": "application/json"}),
        ]
        failures, expected = [], []
        def fill_caches():
            # The two servers share one state folder: each cache case refills it, so both clear the same files.
            for name in ("thumbs", "video-poster", "odf-preview", "anydoc-preview", "heic-preview", "video-preview"):
                (state / name).mkdir(exist_ok=True)
                for i in range(3):
                    (state / name / f"k{i}.jpg").write_bytes(b"x")
            (state / "thumbs" / "sub").mkdir(exist_ok=True)
        for label, method, path, headers, *body in cases:
            body = body[0] if body else None
            if label.startswith("cache"):
                fill_caches()
            a = call(PY_PORT, method, path, headers, body)
            if label.startswith("cache"):
                fill_caches()
            b = call(RS_PORT, method, path, headers, body)
            diffs = compare(label, a, b)
            if diffs:
                (expected if label in EXPECTED_DIFFERENCES else failures).append((label, diffs))
            print(f"{'ok  ' if not diffs else 'diff' if label in EXPECTED_DIFFERENCES else 'FAIL'} {a[0]:>3} {b[0]:>3}  {label}")

        # The refusal logs as the cases left them: the route probe below asks only this edition, so its refusals
        # (token routes without a login, for one) would be in one log only.
        logs = []
        for port in (PY_PORT, RS_PORT):
            f = root / f"denied-{port}.log"
            lines = f.read_text().splitlines() if f.exists() else []
            logs.append([re.sub(r'^\{"ts": "[^"]*", ', "{", line) for line in lines])

        # Every route of the Python edition has an answer here: its own, or 501 "not in PCManFM 2.0 yet" (never the
        # 404 or 405 that would make the page think a file or a feature is missing).
        dump = subprocess.run([str(PY_REPO / ".venv/bin/python"), "-c", ROUTE_DUMP], capture_output=True, text=True,
                              cwd=str(PY_REPO), env=dict(os.environ, PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0"))
        routes = [line.split(" ", 1) for line in dump.stdout.split("\n") if line]
        missing = []
        for method, rule in routes:
            path = re.sub(r"<[^>]+>", "x", rule)
            st = call(RS_PORT, method, path, {"Content-Type": "application/json"} if method != "GET" else {}, b"{}" if method != "GET" else None)[0]
            if st in (404, 405) and not (rule == "/icons/<name>" and st == 404):
                missing.append(f"{method} {rule}: {st}")
        ported = sum(1 for m, r in routes if call(RS_PORT, m, re.sub(r"<[^>]+>", "x", r), {}, b"{}" if m != "GET" else None)[0] != 501)
        print(f"{'ok  ' if not missing and routes else 'FAIL'} routes: {len(routes)} in the Python edition, {ported} answered here, the rest 501")
        if missing or not routes:
            failures.append(("routes", missing or ["could not list the Python edition's routes: " + dump.stderr[-300:]]))

        # The refusal log: the same lines (less the time) for fail2ban's regex, in the same order.
        if logs[0] != logs[1]:
            failures.append(("deny log", [f"python: {l}" for l in logs[0]] + [f"rust:   {l}" for l in logs[1]]))
        print(f"{'ok  ' if logs[0] == logs[1] else 'FAIL'} deny log: {len(logs[0])} lines")
        ts = (root / f"denied-{RS_PORT}.log").read_text().splitlines()[:1]
        if ts and not re.match(r'^\{"ts": "\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d{4}", "ip": "[^"]+", .*"status": 403\}$', ts[0]):
            failures.append(("deny log format", ts))
        # fail2ban's own filter, as the Python repo's jail defines it
        f2b = re.compile(r'"ip": "(?P<host>[^"]+)", .*"status": 403')
        ign = re.compile(r'"action": "(csrf|host)"')
        hits = [m.group("host") for line in logs[1] if (m := f2b.search(line)) and not ign.search(line)]
        print(f"     fail2ban would count {len(hits)} refusals from {sorted(set(hits))}")

        for label, diffs in expected:
            print(f"\nexpected difference, {label}: {EXPECTED_DIFFERENCES[label]}")
            for d in diffs:
                print("   ", d)
        for label, diffs in failures:
            print(f"\nFAIL {label}")
            for d in diffs:
                print("   ", d)
        print(f"\n{len(cases)} requests, {len(failures)} failures, {len(expected)} expected differences")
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
            print("kept", root)
        else:
            shutil.rmtree(root, ignore_errors=True)


def normalize(label, status, headers, body):
    if label == "index":
        body = re.sub(rb'nonce="[^"]+"', b'nonce="N"', body)
    if label == "version" and status == 200:
        v = json.loads(body)
        body = json.dumps(sorted(v)).encode()
    if label == "disk" and status == 200:
        # free and used move between the two calls (anything else writing to the disk): compare the total and the shape.
        v = json.loads(body)
        body = json.dumps({"total": v["total"], "free": type(v["free"]).__name__, "used": type(v["used"]).__name__}).encode()
    if label.startswith("usage") and status == 200:
        # free and used move between the two calls: compare the total and the shape.
        v = json.loads(body)
        v["disk"] = {"total": v["disk"]["total"], "free": type(v["disk"]["free"]).__name__, "used": type(v["disk"]["used"]).__name__}
        body = json.dumps(v, sort_keys=True).encode()
    if label.startswith("zip") and status == 200 and body[:2] == b"PK":
        import io, zipfile
        with zipfile.ZipFile(io.BytesIO(body)) as zf:
            body = json.dumps([[i.filename, i.file_size, i.CRC, i.date_time, i.compress_type, zf.read(i).hex()[:64]]
                               for i in zf.infolist()]).encode()
    if label.startswith("highlight") and status == 200:
        # Pygments and syntect cut tokens differently: what must match is whether the file is coloured and that the
        # lines put together are exactly the file's text (so colours sit on the right characters).
        v = json.loads(body)
        lines = ["".join(p[1] for p in ln) for ln in v["lines"]]
        body = json.dumps({"coloured": v["language"] is not None, "too_large": v.get("too_large", False), "lines": lines}).encode()
    if label.startswith("fileview") and status == 200:
        # The nonce is random; a code table's colours are Pygments' or syntect's: its lines' text must match.
        body = re.sub(rb'nonce-[A-Za-z0-9_-]+|nonce="[A-Za-z0-9_-]+"', b"nonce=N", body)

        def table(m):
            css = b"styled" if m.group(1) else b"plain"
            rows = re.findall(rb'<tr><td class="ln">\d+</td><td>(.*?)</td></tr>', m.group(2))
            from html import unescape
            return css + b"|" + b"\n".join(unescape(re.sub(r"<[^>]+>", "", r.decode())).encode() for r in rows)
        body = re.sub(rb'<style>(.*?)</style><table class="code">(.*?)</table>', table, body, flags=re.S)
    if label.startswith("mdpreview") and status == 200:
        # Python-Markdown and pulldown-cmark lay HTML out differently: compared are the links and images (which must be
        # rewritten the same), the heading ids, and the words on the page.
        from html.parser import HTMLParser

        class P(HTMLParser):
            def __init__(self):
                super().__init__(convert_charrefs=True)
                self.urls, self.ids, self.words, self.skip = [], [], [], False

            def handle_starttag(self, tag, attrs):
                a = dict(attrs)
                self.skip = tag in ("style", "title")
                for k in ("href", "src", "target", "rel"):
                    if k in a:
                        self.urls.append(f"{tag} {k}={a[k]}")
                if tag[:1] == "h" and tag[1:].isdigit() and "id" in a:
                    self.ids.append(a["id"])

            def handle_endtag(self, tag):
                self.skip = False

            def handle_data(self, d):
                if not self.skip:
                    self.words.extend(d.split())
        p = P()
        p.feed(body.decode())
        body = json.dumps({"urls": p.urls, "ids": p.ids, "words": p.words}).encode()
    if label.startswith("meta") and status == 200:
        # Reading a file (the first server's archive listing) moves its access time before the second server looks.
        v = json.loads(body)
        if "atime" in v:
            v["atime"] = type(v["atime"]).__name__
        body = json.dumps(v, sort_keys=True).encode()
    return body


def compare(label, a, b):
    out = []
    if a[0] != b[0]:
        out.append(f"status {a[0]} != {b[0]}")
    for h in COMPARED:
        va, vb = a[1].get(h), b[1].get(h)
        if (label == "index" or label.startswith("fileview")) and h == "content-security-policy" and va and vb:
            va, vb = re.sub(r"nonce-[^']+", "nonce-N", va), re.sub(r"nonce-[^']+", "nonce-N", vb)
        if (label in ("version", "disk") or label.startswith(("usage", "meta", "zip", "highlight", "mdpreview", "fileview"))) and h == "content-length":
            continue
        if va != vb:
            out.append(f"{h}: {va!r} != {vb!r}")
    ba, bb = normalize(label, *a), normalize(label, *b)
    if ba != bb:
        # From a little before the first difference: long pages differ deep inside.
        at = next((i for i, (x, y) in enumerate(zip(ba, bb)) if x != y), min(len(ba), len(bb)))
        at = max(0, at - 80) if at > 300 else 0
        out.append(f"body{f' from {at}' if at else ''}: {ba[at:at + 300]!r}\n        != {bb[at:at + 300]!r}")
    return out


if __name__ == "__main__":
    sys.exit(main())
