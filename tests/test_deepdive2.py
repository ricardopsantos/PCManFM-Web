# summary: tests for the 2026-10-22 deep-dive fixes (R209 onward), one section per requirement.
import os


# ---------------------------------------------- R209 photo page fallback
def test_r209_photo_fallback_runs_under_the_pages_policy(env):
    big = env.rw / "big.jpg"
    big.write_bytes(b"\xff\xd8" + os.urandom(2_000_000))
    r = env.client.get("/api/file-view", query_string={"path": str(big)})
    html, csp = r.get_data(as_text=True), r.headers["Content-Security-Policy"]
    assert "onerror" not in html and "data-raw=" in html
    nonce = csp.split("script-src 'nonce-")[1].split("'")[0]
    assert f'<script nonce="{nonce}">' in html
    small = env.rw / "small.jpg"
    small.write_bytes(b"\xff\xd8" + b"x" * 100)
    r = env.client.get("/api/file-view", query_string={"path": str(small)})
    assert "script-src" not in r.headers["Content-Security-Policy"] and "<script" not in r.get_data(as_text=True)


# ---------------------------------------------- R210 archives of items from several folders
def test_r210_zip_compress_encrypt_take_full_paths(env, monkeypatch):
    import io
    import zipfile

    import server
    a, b = env.rw / "sub" / "x.txt", env.rw / "keep" / "x.txt"
    a.write_text("one")
    b.write_text("two")
    r = env.client.post("/api/zip", data={"paths": [str(a), str(b)]})
    assert r.status_code == 200
    z = zipfile.ZipFile(io.BytesIO(r.data))
    assert sorted(z.namelist()) == ["x (2).txt", "x.txt"] and {z.read(n) for n in z.namelist()} == {b"one", b"two"}
    r = env.client.post("/api/zip-save", json={"paths": [str(a), str(b)], "name": "both"})
    assert r.status_code == 200 and (env.rw / "sub" / "both.zip").is_file()
    seen = {}
    monkeypatch.setattr(server, "vault_process", lambda entries: seen.setdefault("e", entries) and ("r", env.tmp / "out"))
    (env.tmp / "out").write_bytes(b"x")
    r = env.client.post("/api/encrypt", json={"paths": [str(a), str(b)]})
    assert r.status_code == 200 and sorted(n for n, _ in seen["e"]) == ["x (2).txt", "x.txt"]
    assert env.client.post("/api/zip", data={"paths": [str(env.outside / "secret.txt")]}).status_code in (403, 404)


# ---------------------------------------------- R211 archive entry ceiling
def test_r211_archive_entry_default_is_100000():
    import server
    assert server.MAX_ARCHIVE_ENTRIES == 100000


# ---------------------------------------------- R212 failures shared between workers
def test_r212_a_failed_conversion_is_known_to_every_worker(env, monkeypatch):
    import server
    v = env.rw / "clip.avi"
    v.write_bytes(b"not a video")
    st = v.stat()
    import hashlib
    key = hashlib.sha1(f"{v}|{st.st_mtime_ns}|{st.st_size}|video-preview".encode()).hexdigest()
    server._fail_set("video", key, "broken")          # what the other worker's job wrote
    started = []
    monkeypatch.setattr(server.threading, "Thread", lambda *a, **k: started.append(1))
    assert server.video_preview_state(v) == ("failed", "broken") and not started
    assert server._fail_get("video", key, 0) is None   # an ended failure is dropped
    assert server._fail_get("video", key, 600) is None


# ---------------------------------------------- R213-R215 page and listing
PAGE = (__import__("pathlib").Path(__file__).parent.parent / "index.html").read_text()


def test_r213_long_jobs_wait_an_hour():
    assert "LONG_TIMEOUT = 60 * 60000" in PAGE


def test_r214_rename_refetches_bookmarks():
    body = PAGE.split("async function rename()")[1].split("const leftOutNote")[0]
    assert "api('GET', '/api/favorites')" in body and "favorites.filter" not in body


def test_r215_a_cut_folder_is_listed_again_when_the_sort_changes(env, monkeypatch):
    import server
    assert PAGE.count("resortCut();") == 2 and "function resortCut()" in PAGE
    monkeypatch.setattr(server, "MAX_LIST_ENTRIES", 3)
    big = env.rw / "many"
    big.mkdir()
    for n in "abcde":
        (big / n).mkdir()
    r = env.client.get("/api/list", query_string={"path": str(big)})
    assert [i["name"] for i in r.get_json()] == ["a", "b", "c"] and r.headers["X-Total-Entries"] == "5"


# ---------------------------------------------- R216 UTF-16 windows
def test_r216_a_window_into_a_utf16_log_is_read_as_utf16(env):
    text = "".join(f"line {i} ünï\n" for i in range(400))
    for enc, name in (("utf-16", "le.log"), ("utf-16-be", "be.log")):
        f = env.rw / name
        f.write_bytes((b"\xfe\xff" if enc.endswith("be") else b"") + text.encode(enc) if enc.endswith("be") else text.encode(enc))
        size = f.stat().st_size
        tail = env.client.get("/api/read", query_string={"path": str(f), "tail": "1", "max": "501", "lines": "1"})
        assert tail.status_code == 200, name
        d = tail.get_json()
        assert d["encoding"] == "utf-16" and not d["lossy"] and d["content"].endswith("line 399 ünï\n") and d["content"].startswith("line ")
        assert d["end"] <= size
        mid = env.client.get("/api/read", query_string={"path": str(f), "start": "1001", "max": "400"}).get_json()
        assert "�" not in mid["content"] and mid["start"] % 2 == 0


# ---------------------------------------------- R217-R222 low-severity fixes
def test_r218_saving_a_file_removed_meanwhile_is_a_conflict(env):
    f = env.rw / "gone.txt"
    r = env.client.post("/api/write", json={"path": str(f), "content": "x", "expected_mtime": 123.0})
    assert r.status_code == 409 and not f.exists()
    assert env.client.post("/api/write", json={"path": str(f), "content": "x", "create": True}).status_code == 200


def test_r219_a_large_text_file_still_opens_the_viewer_page(env, monkeypatch):
    import server
    monkeypatch.setattr(server, "MAX_PREVIEW_BYTES", 10)
    f = env.rw / "big.txt"
    f.write_text("x" * 100)
    r = env.client.get("/api/file-view", query_string={"path": str(f)})
    assert r.status_code == 200 and "Use Download" in r.get_data(as_text=True) and "/api/raw?path=" in r.get_data(as_text=True)


def test_r220_find_by_date_defaults_to_the_local_day():
    assert "getTimezoneOffset() * 60000).toISOString().slice(0, 10)" in PAGE


def test_r221_vault_body_has_no_line_break_in_a_name(env):
    import server
    f = env.rw / "a.txt"
    body = b"".join(server._MultipartStream([("d/a\r\nb.txt", f)]))
    assert b'name="paths"\r\n\r\nd/ab.txt\r\n--' in body and b"a\r\nb" not in body


def test_r222_upload_answers_one_result_per_file_in_order(env):
    import io
    (env.rw / "p").mkdir()
    (env.rw / "p" / "same.txt").write_text("old")
    (env.rw / "q").mkdir()
    r = env.client.post("/api/upload", data={"path": str(env.rw), "on_conflict": "skip", "paths": ["p/same.txt", "q/same.txt"],
                                              "files": [(io.BytesIO(b"1"), "same.txt"), (io.BytesIO(b"2"), "same.txt")]},
                        content_type="multipart/form-data")
    assert [x["state"] for x in r.get_json()["results"]] == ["skipped", "uploaded"]
    assert (env.rw / "q" / "same.txt").read_text() == "2"


def test_r223_the_sweeper_keeps_a_lock_that_is_held(env):
    import os
    import time

    import server
    held, idle = server._lock_path("held"), server._lock_path("idle")
    with server._file_lock(held), server._file_lock(idle):
        pass
    old = time.time() - 30 * 86400
    for p in (held, idle):
        os.utime(p, (old, old))
    with server._file_lock(held):
        server.sweep_state()
        assert held.exists() and not idle.exists()


# ---------------------------------------------- R224-R232 performance
def test_r224_heavy_requests_are_limited_and_a_busy_one_gets_503(env, monkeypatch):
    import threading

    import server
    monkeypatch.setattr(server, "_heavy_gate", threading.BoundedSemaphore(1))
    monkeypatch.setattr(server, "HEAVY_WAIT_SECONDS", 0.05)
    f = env.rw / "a.txt"
    assert env.client.get("/api/checksum", query_string={"path": str(f)}).status_code == 200
    server._heavy_gate.acquire()
    r = env.client.get("/api/checksum", query_string={"path": str(f)})
    assert r.status_code == 503 and r.headers["Retry-After"]
    assert env.client.get("/api/list", query_string={"path": str(env.rw)}).status_code == 200   # browsing is untouched
    server._heavy_gate.release()
    r = env.client.get("/api/zip", query_string={"path": str(env.rw), "names": "a.txt"})
    r.get_data()
    r.close()
    assert server._heavy_gate.acquire(timeout=0.5)       # the zip gave its slot back
    server._heavy_gate.release()


def test_r225_duplicates_stop_inside_one_big_file(env, monkeypatch):
    import server
    big = env.rw / "big"
    big.write_bytes(b"x" * 5_000_000)
    monkeypatch.setattr(server.time, "monotonic", lambda: 10**9)
    try:
        server._hash_file(big, deadline=1)
        raise AssertionError("no timeout")
    except server._HashTimeout:
        pass


def test_r226_one_slow_scan_does_not_hold_up_another_key(monkeypatch):
    import threading

    import server
    monkeypatch.setattr(server, "INDEX_SECONDS", 60)
    server._index_cache.clear()
    started, release, out = threading.Event(), threading.Event(), []

    def slow():
        started.set()
        release.wait(5)
        return "slow"
    t = threading.Thread(target=lambda: out.append(server._cached(("k", 1), slow)))
    t.start()
    assert started.wait(2)
    assert server._cached(("k", 2), lambda: "quick") == "quick"      # not blocked by the other key's build
    release.set()
    t.join()
    assert out == ["slow"]


def test_r227_meta_capture_is_light(env, monkeypatch):
    import server
    monkeypatch.setattr(server, "live_photo_video", lambda p: (_ for _ in ()).throw(AssertionError("scanned the folder")))
    f = env.rw / "p.jpg"
    f.write_bytes(b"\xff\xd8" + b"x" * 50)
    r = env.client.get("/api/meta", query_string={"path": str(f), "capture": "1"})
    assert r.status_code == 200 and r.get_json()["capture"] == {} and "image" not in r.get_json() and "owner" not in r.get_json()
    assert "capture: '1'" in PAGE


def test_r228_trash_size_is_counted_for_a_quarter_second():
    import server
    assert server.TRASH_SIZE_SECONDS <= 0.25


def test_r229_viewer_previews_have_their_own_gate():
    import server
    assert server._view_gate is not server._thumb_gate and server.VIEW_PREVIEW_DIM <= 1600


def test_r230_thumbnails_are_retried_only_when_busy():
    assert "r.status === 503 || r.ok" in PAGE


def test_r231_bookmarks_do_not_drop_the_shared_listing(env):
    import server
    marker = server.STATE_DIR / "index-gen"
    env.client.put("/api/favorites", json={"add": [str(env.rw / "sub")]})
    assert not marker.exists()
    env.client.post("/api/mkdir", json={"path": str(env.rw), "name": "newdir"})
    assert marker.exists()


# ---------------------------------------------- R233 pages follow the Design Language
def test_r233_server_built_pages_use_the_house_tokens():
    import re

    import server
    for css in (server.PREVIEW_STYLE, server.FILE_VIEW_STYLE):
        assert "--accent:#2c68a6" in css and "var(--font-sans)" in css and "Noto Sans" in css.split("--font-sans:")[1].split(";")[0]
        assert not re.search(r"#2f6fb5|#3d7fc1|#6aa6e0;--dim|#c0392b", css) and "padding:20px" not in css
        assert not re.search(r"\b(6|10|18|20)px", css.replace(server.HOUSE_TOKENS, ""))


# ---------------------------------------------- R234-R235 downloads and long jobs
def test_r234_zip_download_goes_to_a_hidden_frame():
    assert "target: 'dl-frame'" in PAGE and "target: '_blank', style: 'display:none'},\n    sel.length" not in PAGE


def test_r235_long_job_chips_say_they_take_a_while():
    assert PAGE.count("takes a while', false)") == 4


# ---------------------------------------------- R236 Restore to…
def test_r236_a_trashed_item_can_be_restored_to_another_folder(env):
    import shutil
    c = env.client
    d = env.rw / "gonedir"
    d.mkdir()
    (d / "f.txt").write_text("f")
    tid = c.delete("/api/delete", query_string={"path": str(d / "f.txt")}).get_json()["trashed"]
    shutil.rmtree(d)
    r = c.post("/api/trash/restore", json={"id": tid})
    assert r.status_code == 409 and "Restore to" in r.get_json()["error"]
    (env.rw / "sub" / "f.txt").write_text("squatter")             # a name taken there: the item comes back numbered
    r = c.post("/api/trash/restore", json={"id": tid, "dest": str(env.rw / "sub")})
    assert r.status_code == 200 and r.get_json()["path"] != str(env.rw / "sub" / "f.txt")
    assert (env.rw / "sub" / "f.txt").read_text() == "squatter" and open(r.get_json()["path"]).read() == "f"
    assert c.get("/api/trash").get_json()["items"] == []
    assert "Restore to…" in PAGE


# ---------------------------------------------- R238 actions on search results
def test_r238_search_results_can_be_acted_on(env):
    gone = env.rw / "gone.txt"
    r = env.client.post("/api/exists", json={"paths": [str(env.rw / "a.txt"), str(gone), str(env.outside / "secret.txt")]})
    assert r.get_json()["exists"] == [True, False, False]       # outside the allowlist counts as not there
    assert env.client.post("/api/exists", json={"paths": "x"}).status_code == 400
    assert "const acts = p !== PLACES && p !== TRASH" in PAGE
    assert "{label: 'Rename…', key: 'F2', disabled: !one || !acts" in PAGE and "t.path === PLACES) return;" in PAGE
    assert "api('POST', '/api/exists'" in PAGE and "tab().searchStale = true" in PAGE


# ---------------------------------------------- R239 keyboard menus (browser check in ui_smoke phase20)
def test_r239_menus_are_keyboard_accessible():
    for needle in ("role: 'menu'", "'menuitemradio'", "function menuKeys(e, m, owner)", "'aria-haspopup': 'menu'", "k === 'ContextMenu'", ".mi:focus"):
        assert needle in PAGE, needle


# ---------------------------------------------- R240 editor tokens tied to a folder
def test_r240_a_token_can_be_tied_to_one_folder(env):
    login = {"Remote-User": "demo"}
    sub = env.rw / "sub"
    r = env.client.post("/api/ext/tokens", json={"ttl": "24h", "scope": "write", "folder": str(sub)}, headers=login)
    assert r.status_code == 200 and r.get_json()["folder"] == str(sub)
    auth = {"Authorization": "Bearer " + r.get_json()["token"]}
    inside, outside = sub / "b.txt", env.rw / "a.txt"
    ok = env.client.get("/api/ext/read", query_string={"path": str(inside)}, headers=auth)
    assert ok.status_code == 200
    assert env.client.get("/api/ext/read", query_string={"path": str(outside)}, headers=auth).status_code == 403
    body = {"path": str(outside), "content": "x", "expected_mtime": outside.stat().st_mtime}
    assert env.client.post("/api/ext/write", json=body, headers=auth).status_code == 403
    assert outside.read_text() != "x"
    body = {"path": str(inside), "content": "new\n", "expected_mtime": ok.get_json()["mtime"]}
    assert env.client.post("/api/ext/write", json=body, headers=auth).status_code == 200 and inside.read_text() == "new\n"
    assert env.client.get("/api/ext/tokens", headers=login).get_json()["tokens"][0]["folder"] == str(sub)
    assert env.client.post("/api/ext/tokens", json={"ttl": "24h", "scope": "write", "folder": str(env.outside)}, headers=login).status_code == 403
    free = env.client.post("/api/ext/tokens", json={"ttl": "24h", "scope": "write"}, headers=login).get_json()
    assert env.client.get("/api/ext/read", query_string={"path": str(outside)}, headers={"Authorization": "Bearer " + free["token"]}).status_code == 200


# ---------------------------------------------- R241 which duplicate stays
def test_r241_find_duplicates_can_keep_the_newest_or_the_copy_in_a_folder():
    body = PAGE.split("async function findDuplicates()")[1].split("async function editText")[0]
    for needle in ("'the oldest'", "'the newest'", "'the one in the folder…'", "const keeperOf = g =>", "'Tick all but'"):
        assert needle in body, needle


# ---------------------------------------------- R242 folder sizes in the list
def test_r242_folder_sizes_in_the_list_on_request(env):
    (env.rw / "sub" / "big.bin").write_bytes(b"x" * 5000)
    d = env.client.get("/api/usage", query_string={"path": str(env.rw), "children": "1"}).get_json()
    sub = next(c for c in d["children"] if c["name"] == "sub")
    assert sub["is_dir"] and sub["bytes"] >= 5000 and sub["partial"] is False
    assert "{label: 'Show Folder Sizes'" in PAGE and "it.is_dir ? dirSizeText(it) : fmtSize(it.size)" in PAGE


# ---------------------------------------------- R243 undo toast
def test_r243_undo_after_trash_rename_and_move(env):
    for needle in ("function toast(msg, err, undo)", "class: 'toast-undo'", "undoTrash(ids)", "'moved back'", "name: it.name}});", "moved.push({from: src, to: r.path})"):
        assert needle in PAGE.replace("' moved back'", "'moved back'") or needle in PAGE, needle
    # what the undos call already exists and works: delete -> trash id -> restore, rename back, move back
    c = env.client
    tid = c.delete("/api/delete", query_string={"path": str(env.rw / "a.txt")}).get_json()["trashed"]
    assert c.post("/api/trash/restore", json={"id": tid}).status_code == 200 and (env.rw / "a.txt").exists()
    assert c.post("/api/rename", json={"path": str(env.rw / "a.txt"), "name": "z.txt"}).status_code == 200
    assert c.post("/api/rename", json={"path": str(env.rw / "z.txt"), "name": "a.txt"}).status_code == 200
    moved = c.post("/api/move", json={"src": str(env.rw / "a.txt"), "dest_dir": str(env.rw / "sub"), "on_conflict": "error"}).get_json()["path"]
    assert c.post("/api/move", json={"src": moved, "dest_dir": str(env.rw), "on_conflict": "error"}).status_code == 200 and (env.rw / "a.txt").exists()
