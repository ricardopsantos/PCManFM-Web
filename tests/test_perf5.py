# summary: tests for the remaining performance items — conversion locks that do not pile up (R183), capture cache saves (R184), checksum limits (R185), bounded folder sizes (R186), one sweeper at a time and fewer cache writes (R187), strip-wise pixel digest (R188).
import hashlib
import os
import time

import pytest

import server


def test_r183_a_conversion_lock_goes_away_when_the_work_is_done(env):
    src = env.rw / "doc.bin"
    src.write_bytes(b"data")
    server._key_locks.clear()
    out = server.derived(src, "test-kind", "txt", lambda tmp: tmp.write_text("done"))
    assert out.read_text() == "done" and server._key_locks == {}
    with pytest.raises(RuntimeError):
        server.derived(env.rw / "doc.bin", "test-kind2", "txt", lambda tmp: (_ for _ in ()).throw(RuntimeError("x")))
    assert server._key_locks == {}


def test_r183_a_lock_held_by_the_other_worker_is_seen_without_waiting(env):
    path = server._lock_path("video-preview-abc")
    assert server._lock_busy(path) is False
    with server._file_lock(path):
        import fcntl
        with open(path, "a+") as other:                      # a second open file description, as the other worker has
            with pytest.raises(BlockingIOError):
                fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
            assert server._lock_busy(path) is True
    assert server._lock_busy(path) is False


def test_r184_a_long_capture_read_saves_the_cache_only_now_and_then(env, monkeypatch):
    folder = env.rw / "photos"
    folder.mkdir()
    for i in range(900):
        (folder / f"p{i}.jpg").write_bytes(b"x")
    monkeypatch.setattr(server.shutil, "which", lambda name: "/bin/exiftool" if name == "exiftool" else None)
    monkeypatch.setattr(server, "_exiftool", lambda args, timeout=0: (True, "[]"))
    writes = []
    real = os.replace
    monkeypatch.setattr(server.os, "replace", lambda a, b: (writes.append(b), real(a, b))[1])
    server.folder_capture_dates(folder)
    saves = [w for w in writes if str(w).endswith(".json")]
    assert len(saves) <= 2                                   # three chunks, written first and last at most


def test_r185_checksum_has_a_size_cap_and_a_time_limit(env, monkeypatch):
    f = env.rw / "f.bin"
    f.write_bytes(b"a" * 3000)
    assert env.client.get("/api/checksum", query_string={"path": str(f)}).get_json()["sha256"] == hashlib.sha256(b"a" * 3000).hexdigest()
    monkeypatch.setattr(server, "MAX_CHECKSUM_BYTES", 1000)
    assert env.client.get("/api/checksum", query_string={"path": str(f)}).status_code == 413
    monkeypatch.setattr(server, "MAX_CHECKSUM_BYTES", 10**9)
    monkeypatch.setattr(server, "CHECKSUM_SECONDS", -1)
    assert env.client.get("/api/checksum", query_string={"path": str(f)}).status_code == 504


def test_r186_a_trashed_folder_is_sized_within_a_budget(env):
    d = env.rw / "many"
    d.mkdir()
    for i in range(50):
        (d / f"{i}.txt").write_text("xx")
    assert server._tree_bytes(d) == 100
    assert server._tree_bytes(d, budget=5) < 100            # cut short: a lower bound, not a long walk
    assert "rglob" not in open(server.__file__).read().split("def api_cleanup_junk")[1]


def test_r187_a_second_sweeper_skips_and_cache_hits_are_not_writes_every_time(env, monkeypatch):
    calls = []
    monkeypatch.setattr(server, "sweep_state", lambda: calls.append(1))
    monkeypatch.setattr(server, "SWEEP_HOURS", 1)
    with monkeypatch.context() as m:
        m.setattr(server.time, "sleep", lambda s: (_ for _ in ()).throw(KeyboardInterrupt))
        for _ in range(2):
            with pytest.raises(KeyboardInterrupt):
                server._sweeper_loop()
    assert calls == [1]
    f = env.rw / "c.bin"
    f.write_bytes(b"x")
    before = f.stat().st_mtime
    time.sleep(0.01)
    server._touch(f)
    assert f.stat().st_mtime == before                      # young: left alone
    os.utime(f, (before - 7200, before - 7200))
    server._touch(f)
    assert f.stat().st_mtime > before - 7200 + 3600


def test_r188_the_pixel_digest_is_stable_and_sees_a_pixel_change(env):
    from PIL import Image
    a, b = env.rw / "a.png", env.rw / "b.png"
    Image.new("RGB", (40, 700), (10, 20, 30)).save(a)
    im = Image.new("RGB", (40, 700), (10, 20, 30))
    im.putpixel((5, 650), (11, 20, 30))
    im.save(b)
    assert server._pixel_digest(a) == server._pixel_digest(a)
    assert server._pixel_digest(a) != server._pixel_digest(b)


def test_r190_the_encrypt_upload_is_streamed_with_a_true_length(env):
    a, b = env.rw / "a.bin", env.rw / "b.bin"
    a.write_bytes(b"A" * 3000)
    b.write_bytes(b"B" * 10)
    body = server._MultipartStream([("d/a.bin", a), ("d/b.bin", b)])
    data = b"".join(body)
    assert len(data) == len(body)
    assert data.count(b'name="files"') == 2 and data.count(b'name="paths"') == 2
    assert data.endswith(f"--{body.BOUNDARY}--\r\n".encode())


def test_r190_a_stored_result_is_linked_not_copied_and_never_overwrites(env):
    tmp, dest = env.rw / "tmp.bin", env.rw / "out.bin"
    tmp.write_bytes(b"x")
    server._store_new(tmp, dest)
    assert dest.read_bytes() == b"x" and os.stat(tmp).st_ino == os.stat(dest).st_ino
    with pytest.raises(Exception):
        server._store_new(tmp, dest)
