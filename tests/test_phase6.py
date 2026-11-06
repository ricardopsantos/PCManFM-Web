# summary: tests for phase 6 — windowed /api/read for the log viewer, the build stamp behind the outdated-page notice, and the home-screen manifest and icons (R93, R95, R96).
import os

import server


def read(env, path, **q):
    return env.client.get("/api/read", query_string={"path": str(path), **q})


def test_r93_read_windows_tail_earlier_and_follow(env):
    log = env.rw / "app.log"
    lines = [f"line {i:04d} é" for i in range(1000)]
    log.write_bytes(("\n".join(lines) + "\n").encode())
    size = log.stat().st_size
    tail = read(env, log, tail=1, max=2000, lines=1).get_json()
    got = tail["content"].split("\n")
    assert tail["end"] == size and got[-1] == "" and got[-2] == lines[-1]
    assert got[0] in lines                                    # begins on a whole line, not mid-line or mid-character
    assert "�" not in tail["content"]
    # The window before it ends exactly where this one starts: nothing lost, nothing twice.
    s = max(0, tail["start"] - 2000)
    earlier = read(env, log, start=s, max=tail["start"] - s, lines=1).get_json()
    assert earlier["end"] == tail["start"]
    assert (earlier["content"] + tail["content"]).split("\n")[:-1] == lines[-len((earlier["content"] + tail["content"]).split("\n")) + 1:]
    # Follow: nothing new, then exactly the appended bytes.
    assert read(env, log, start=size, max=2000).get_json()["content"] == ""
    with open(log, "ab") as fh:
        fh.write(b"fresh\n")
    more = read(env, log, start=size, max=2000).get_json()
    assert more["content"] == "fresh\n" and more["start"] == size and more["end"] == size + 6
    assert read(env, log, start=10 ** 12).get_json()["content"] == ""      # past the end (a rotated log) is empty, not an error


def test_r93_read_window_limits_and_bad_input(env):
    f = env.rw / "big.txt"
    f.write_text("x" * 5000)
    d = read(env, f, max=100).get_json()
    assert len(d["content"]) == 100 and d["truncated"] is True and d["start"] == 0 and d["end"] == 100
    assert read(env, f, max=10 ** 12).status_code == 200                    # capped at the server's preview size
    assert read(env, f, start="abc").status_code == 400
    plain = read(env, env.rw / "a.txt").get_json()                          # the plain call still answers as before
    assert plain["content"] == "alpha\nbeta needle\n" and plain["truncated"] is False
    assert read(env, env.outside / "secret.txt", tail=1).status_code == 403


def test_r93_a_line_longer_than_the_window_is_returned_not_skipped(env):
    f = env.rw / "one-line.log"
    f.write_text("x" * 5000 + "\n")
    d = read(env, f, tail=1, max=200, lines=1).get_json()
    assert len(d["content"]) == 200 and d["start"] == 4801 and d["end"] == 5001


def test_r44_a_second_save_in_the_same_clock_tick_is_still_detected(env, monkeypatch):
    f = env.rw / "a.txt"
    real = server.atomic_write

    def same_tick(dest, data, mode=None):          # a clock too coarse to tell the two saves apart
        st = dest.stat()
        real(dest, data, mode)
        os.utime(dest, ns=(st.st_atime_ns, st.st_mtime_ns))
    monkeypatch.setattr(server, "atomic_write", same_tick)
    d = read(env, f).get_json()
    assert env.client.post("/api/write", json={"path": str(f), "content": "one", "expected_mtime": d["mtime"]}).status_code == 200
    r = env.client.post("/api/write", json={"path": str(f), "content": "two", "expected_mtime": d["mtime"]})
    assert r.status_code == 409 and f.read_text() == "one"


def test_r95_build_stamp_changes_when_the_page_does(env, tmp_path, monkeypatch):
    first = env.client.get("/api/version").get_json()
    assert first["build"].startswith(server.VERSION + "-")
    page = tmp_path / "index.html"
    page.write_text("x")
    monkeypatch.setattr(server, "BASE_DIR", tmp_path)
    os.utime(page, (1, 1))
    a = env.client.get("/api/version").get_json()["build"]
    os.utime(page, (99999, 99999))
    assert env.client.get("/api/version").get_json()["build"] != a


def test_r96_manifest_and_icons(env):
    r = env.client.get("/manifest.json")
    doc = r.get_json(force=True)
    assert r.mimetype == "application/manifest+json" and doc["display"] == "standalone" and doc["start_url"] == "/"
    assert any(i.get("purpose") == "maskable" for i in doc["icons"])
    for icon in doc["icons"] + [{"src": "/icons/icon-180.png"}]:
        got = env.client.get(icon["src"])
        assert got.status_code == 200 and got.data[:8] == b"\x89PNG\r\n\x1a\n", icon["src"]
    assert env.client.get("/icons/../server.py").status_code == 404
    assert env.client.get("/icons/make.py").status_code == 404
    page = (server.BASE_DIR / "index.html").read_text()
    assert 'rel="manifest" href="/manifest.json" crossorigin="use-credentials"' in page and "/icons/icon-180.png" in page
