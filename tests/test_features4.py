# summary: tests for the fourth batch — bookmark drag order and missing marks (R177), the shared file listing (R178), video posters outside the thumbnail gate (R179), streaming content search (R180), the photo page preview (R181) and duplicate files (R182).
import json
import os

import pytest

import server


# ---------------------------------------------- R177 bookmarks
def test_r177_a_bookmark_moves_to_a_position_and_missing_ones_are_reported(env):
    dirs = [env.rw / n for n in "abc"]
    for d in dirs:
        d.mkdir()
    env.client.put("/api/favorites", json={"add": [str(d) for d in dirs]})
    r = env.client.put("/api/favorites", json={"move": {"path": str(dirs[2]), "to": 0}})
    assert r.get_json() == [str(dirs[2]), str(dirs[0]), str(dirs[1])]
    assert env.client.put("/api/favorites", json={"move": {"path": str(dirs[2]), "to": 99}}).get_json() == [str(dirs[0]), str(dirs[1]), str(dirs[2])]
    assert env.client.put("/api/favorites", json={"move": {"path": str(dirs[0]), "to": True}}).status_code == 400
    assert env.client.get("/api/bookmarks-missing").get_json() == []
    dirs[1].rmdir()
    assert env.client.get("/api/bookmarks-missing").get_json() == [str(dirs[1])]


# ---------------------------------------------- R178 shared listing
@pytest.fixture
def counted_walk(monkeypatch):
    calls = []
    real = server.walk

    def counting(*a, **k):
        calls.append(a[0])
        return real(*a, **k)
    monkeypatch.setattr(server, "walk", counting)
    monkeypatch.setattr(server, "INDEX_SECONDS", 60)
    server._index_cache.clear()
    return calls


def test_r178_recent_and_by_date_share_one_walk_until_something_changes(env, counted_walk):
    assert env.client.get("/api/recent", query_string={"hours": 1}).status_code == 200
    first = len(counted_walk)
    assert first >= 1
    env.client.get("/api/recent", query_string={"hours": 2})
    env.client.get("/api/by-date", query_string={"field": "mtime"})
    assert len(counted_walk) == first                                      # answered from the listing
    assert env.client.post("/api/mkdir", json={"path": str(env.rw), "name": "new"}).status_code in (200, 201)
    env.client.get("/api/recent", query_string={"hours": 1})
    assert len(counted_walk) > first                                       # a change made here drops it


def test_r178_usage_is_kept_and_dropped_the_same_way(env, counted_walk):
    env.client.get("/api/usage", query_string={"path": str(env.rw)})
    n = len(counted_walk)
    env.client.get("/api/usage", query_string={"path": str(env.rw)})
    assert len(counted_walk) == n
    server._index_cache.clear()
    env.client.get("/api/usage", query_string={"path": str(env.rw)})
    assert len(counted_walk) > n


# ---------------------------------------------- R179 video posters
def test_r179_a_failing_poster_is_not_retried_and_does_not_need_the_thumbnail_gate(env, monkeypatch):
    (env.rw / "bad.mp4").write_bytes(b"not a video")
    calls = []

    def failing(resolved):
        calls.append(1)
        server.abort(415, "could not read a frame from this video")
    monkeypatch.setattr(server, "video_poster", failing)
    taken = [server._thumb_gate.acquire() for _ in range(server.THUMB_WORKERS)]       # every photo thumbnail slot busy
    try:
        for _ in range(3):
            assert env.client.get("/api/thumb", query_string={"path": str(env.rw / "bad.mp4")}).status_code == 415
    finally:
        for _ in taken:
            server._thumb_gate.release()
    assert len(calls) == 1


# ---------------------------------------------- R180 content search
def test_r180_content_search_streams_matches_and_a_last_done_line(env):
    r = env.client.get("/api/search", query_string={"q": "needle", "path": str(env.rw), "stream": "1"})
    assert r.mimetype == "application/x-ndjson"
    lines = [json.loads(x) for x in r.get_data(as_text=True).splitlines()]
    assert lines[0]["line"] == 2 and lines[0]["path"].endswith("a.txt")
    assert lines[-1]["done"] is True and lines[-1]["files_scanned"] >= 1 and lines[-1]["bytes_capped"] is False
    plain = env.client.get("/api/search", query_string={"q": "needle", "path": str(env.rw)}).get_json()
    assert [m["line"] for m in plain["matches"]] == [2] and plain["truncated"] is False


def test_r180_a_search_stops_after_reading_its_byte_allowance(env, monkeypatch):
    for i in range(5):
        (env.rw / f"f{i}.txt").write_text("needle\n" * 10)
    monkeypatch.setattr(server, "MAX_SEARCH_TOTAL_BYTES", 100)
    d = env.client.get("/api/search", query_string={"q": "needle", "path": str(env.rw)}).get_json()
    assert d["bytes_capped"] is True and d["timed_out"] is True and d["files_scanned"] < 7


# ---------------------------------------------- R181 photo page
def test_r181_fit_mode_uses_a_screen_sized_preview_for_a_big_photo(env):
    big = env.rw / "big.jpg"
    big.write_bytes(b"\xff\xd8" + os.urandom(2_000_000))
    small = env.rw / "small.jpg"
    small.write_bytes(b"\xff\xd8" + b"x" * 100)
    fit = env.client.get("/api/file-view", query_string={"path": str(big)}).get_data(as_text=True)
    assert "/api/thumb?dim=1600" in fit
    assert "/api/thumb?dim=1600" not in env.client.get("/api/file-view", query_string={"path": str(big), "full": "1"}).get_data(as_text=True)
    assert "/api/thumb?dim=1600" not in env.client.get("/api/file-view", query_string={"path": str(small)}).get_data(as_text=True)


# ---------------------------------------------- R182 duplicates
def test_r182_identical_files_are_grouped_and_hard_links_and_look_alikes_are_not(env):
    d = env.rw / "dups"
    d.mkdir()
    (d / "one.bin").write_bytes(b"A" * 5000)
    (d / "two.bin").write_bytes(b"A" * 5000)
    (d / "same_size_other.bin").write_bytes(b"A" * 4999 + b"B")
    (d / "tiny1.txt").write_text("x")
    (d / "tiny2.txt").write_text("x")
    os.link(d / "one.bin", d / "link_of_one.bin")
    got = env.client.get("/api/duplicates", query_string={"path": str(d), "min_bytes": 1024}).get_json()
    assert got["group_count"] == 1
    g = got["groups"][0]
    assert sorted(f["name"] for f in g["files"]) in (["link_of_one.bin", "two.bin"], ["one.bin", "two.bin"])
    assert g["size"] == 5000 and g["wasted"] == 5000 and got["wasted"] == 5000
    assert env.client.get("/api/duplicates", query_string={"path": str(env.outside)}).status_code == 403
    assert env.client.get("/api/duplicates").status_code == 400
