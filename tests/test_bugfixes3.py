# summary: tests for the third deep dive's bug fixes — a bad config keeps the allowlist (R168), trash never keeps a half-copied item (R169), failed video/capture work is not retried at once (R170-R171), unar staging, rotate and rename races (R172-R175).
import errno
import json
import os
import threading
import time

import pytest

import server


def post(env, url, **body):
    return env.client.post(url, json=body)


# ---------------------------------------------- R168 config
def test_r168_a_config_that_cannot_be_read_keeps_the_last_good_allowlist(env):
    assert env.client.get("/api/list", query_string={"path": str(env.rw)}).status_code == 200
    time.sleep(0.01)
    server.CONFIG_PATH.write_text('[{"path": "/tmp", "label": "x", "read": tru')       # caught half written
    server._folders_checked = 0.0
    r = env.client.get("/api/list", query_string={"path": str(env.rw)})
    assert r.status_code == 200
    server.CONFIG_PATH.write_text(json.dumps([{"path": str(env.rw), "label": "rw", "read": True, "write": True, "delete": True}]))
    server._folders_checked = 0.0
    assert env.client.get("/api/list", query_string={"path": str(env.ro)}).status_code == 403     # the fixed file applies again


def test_r168_with_no_good_config_yet_nothing_is_granted_and_nothing_crashes(env, monkeypatch):
    server.CONFIG_PATH.write_text("not json")
    monkeypatch.setattr(server, "_folders_cache", (None, ()))
    assert env.client.get("/api/list", query_string={"path": str(env.rw)}).status_code == 403


# ---------------------------------------------- R169 trash across disks
def test_r169_a_move_to_the_trash_that_fails_midway_leaves_no_trash_item_and_the_file(env, monkeypatch):
    d = env.rw / "folder"
    d.mkdir()
    (d / "f.txt").write_text("keep me")

    def other_disk(a, b):
        raise OSError(errno.EXDEV, "cross-device")

    def copy_fails(src, dst, **kw):
        dst = __import__("pathlib").Path(dst)
        dst.mkdir()
        (dst / "half").write_text("x")
        raise OSError(5, "I/O error")
    monkeypatch.setattr(server.os, "rename", other_disk)
    monkeypatch.setattr(server.shutil, "copytree", copy_fails)
    r = env.client.delete("/api/delete", query_string={"path": str(d)})
    assert r.status_code == 500
    assert (d / "f.txt").read_text() == "keep me"
    assert env.client.get("/api/trash").get_json()["items"] == []
    root = server.trash_root()
    assert not any(root.iterdir()) if root.exists() else True


def test_r169_across_disks_a_trashed_folder_arrives_whole_and_the_original_goes(env, monkeypatch):
    d = env.rw / "folder"
    d.mkdir()
    (d / "f.txt").write_text("hello")
    real = os.rename

    def rename(a, b):
        if str(b).endswith("/item") and not str(a).endswith("item.partial"):
            raise OSError(errno.EXDEV, "cross-device")
        return real(a, b)
    monkeypatch.setattr(server.os, "rename", rename)
    assert env.client.delete("/api/delete", query_string={"path": str(d)}).status_code == 200
    assert not d.exists()
    item = env.client.get("/api/trash").get_json()["items"][0]
    assert (server.trash_root() / item["id"] / "item" / "f.txt").read_text() == "hello"


# ---------------------------------------------- R170 video failures
def test_r170_a_failed_video_conversion_stays_failed_for_a_while(env, monkeypatch):
    v = env.rw / "bad.avi"
    v.write_bytes(b"not a video")
    calls = []

    def converting(resolved, wait=5):
        calls.append(1)
        server.abort(415, "could not convert this video for preview; use Download to open it locally")
    monkeypatch.setattr(server, "video_as_mp4", converting)
    state, _ = server.video_preview_state(v)
    assert state == "converting"
    for t in list(server._video_jobs.values()):
        t.join(5)
    assert server.video_preview_state(v)[0] == "failed"
    assert server.video_preview_state(v)[0] == "failed"                  # asked again: still the answer, no new job
    assert len(calls) == 1
    monkeypatch.setattr(server, "VIDEO_FAIL_SECONDS", 0.0)
    assert server.video_preview_state(v)[0] == "converting"              # after the wait it may try again
    for t in list(server._video_jobs.values()):
        t.join(5)


# ---------------------------------------------- R171 capture dates
def test_r171_files_exiftool_did_not_answer_for_are_not_asked_again_at_once(env, monkeypatch):
    (env.rw / "p.jpg").write_bytes(b"x")
    runs = []
    monkeypatch.setattr(server.shutil, "which", lambda n: "/usr/bin/exiftool")

    def timed_out(args, timeout=60):
        runs.append(1)
        return False, ""
    monkeypatch.setattr(server, "_exiftool", timed_out)
    server._capture_unanswered.clear()
    assert server.folder_capture_dates(env.rw) == {}
    assert server.folder_capture_dates(env.rw) == {}
    assert len(runs) == 1
    monkeypatch.setattr(server, "CAPTURE_RETRY_SECONDS", 0.0)
    server.folder_capture_dates(env.rw)
    assert len(runs) == 2


# ---------------------------------------------- R172 search flags
def test_r172_a_name_search_cut_at_the_result_limit_still_reports_the_scan_state(env, monkeypatch):
    for i in range(5):
        (env.rw / f"hit{i}.txt").write_text("x")
    monkeypatch.setattr(server, "MAX_RESULTS", 2)
    body = env.client.get("/api/search-names", query_string={"q": "hit", "path": str(env.rw)}).get_json()
    assert body["truncated"] is True and "timed_out" in body and "cancelled" in body


# ---------------------------------------------- R173 unar staging
def test_r173_unar_stages_in_the_state_folder_and_the_sweeper_clears_it(env):
    stage = server.staging_root()
    assert env.tmp in stage.parents and not str(stage).startswith(str(env.rw))
    stage.mkdir(parents=True)
    old = stage / "unar-old"
    old.mkdir()
    (old / "big").write_text("x")
    past = time.time() - 4 * 3600
    os.utime(old, (past, past))
    server.sweep_state()
    assert not old.exists()


def test_r173_a_tool_writing_past_the_ceiling_is_killed(env, tmp_path):
    out = tmp_path / "stage"
    out.mkdir()
    ok = server.run_tool(["sh", "-c", f"head -c 3000000 /dev/zero > {out}/f; sleep 30"], 20, "test", gated=False, watch=(out, 1_000_000))
    assert ok is False
    t0 = time.monotonic()
    assert server._dir_bytes(out) >= 1_000_000 and time.monotonic() - t0 < 5


# ---------------------------------------------- R174 rotate
def test_r174_two_rotations_of_one_file_run_one_after_the_other(env, monkeypatch):
    f = env.rw / "p.png"
    f.write_bytes(b"x")
    running, overlap = [], []

    def slow(resolved, direction):
        running.append(1)
        if len(running) > 1:
            overlap.append(1)
        time.sleep(0.2)
        running.pop()
        return {"orientation": 1}
    monkeypatch.setattr(server, "_rotate_image", slow)
    ts = [threading.Thread(target=server.rotate_image, args=(f, "right")) for _ in range(2)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    assert not overlap


def test_r174_the_backup_of_a_re_encoded_photo_never_leaves_the_name_empty(env):
    f = env.rw / "p.webp"
    f.write_bytes(b"original")
    tid = server.move_to_trash(f, backup=True, keep=True)
    assert f.read_bytes() == b"original"                                       # still there while the new file is swapped in
    assert (server.trash_root() / tid / "item").read_bytes() == b"original"
    tmp = env.rw / ".new"
    tmp.write_bytes(b"rotated")
    os.replace(tmp, f)
    assert (server.trash_root() / tid / "item").read_bytes() == b"original"    # the backup kept the old bytes


# ---------------------------------------------- R175 rename never replaces
def test_r175_a_rename_by_date_does_not_overwrite_a_name_that_appeared_meanwhile(env, monkeypatch):
    (env.rw / "a.jpg").write_bytes(b"photo")
    monkeypatch.setattr(server, "folder_capture_dates", lambda folder: {"a.jpg": "2021-01-01T00:00:00"})
    real = server._can_rename

    def late_arrival(src, target):
        reason = real(src, target)
        target.write_bytes(b"someone else's")            # appears after the check, before the rename
        return reason
    monkeypatch.setattr(server, "_can_rename", late_arrival)
    r = post(env, "/api/rename-by-date", paths=[str(env.rw / "a.jpg")], apply=True)
    item = r.get_json()["items"][0]
    assert item["status"] == "skipped" and "already exists" in item["reason"]
    assert (env.rw / "2021-01-01--a.jpg").read_bytes() == b"someone else's"
    assert (env.rw / "a.jpg").read_bytes() == b"photo"


def test_r175_an_undo_does_not_overwrite_either(env, monkeypatch):
    (env.rw / "a.jpg").write_bytes(b"photo")
    monkeypatch.setattr(server, "folder_capture_dates", lambda folder: {"a.jpg": "2021-01-01T00:00:00"})
    batch = post(env, "/api/rename-by-date", paths=[str(env.rw / "a.jpg")], apply=True).get_json()["batch"]
    real = server._can_rename
    monkeypatch.setattr(server, "_can_rename", lambda s, t: (real(s, t), (env.rw / "a.jpg").write_bytes(b"new"))[0])
    r = post(env, "/api/rename-undo", id=batch, apply=True).get_json()
    assert r["items"][0]["status"] == "skipped"
    assert (env.rw / "a.jpg").read_bytes() == b"new" and (env.rw / "2021-01-01--a.jpg").read_bytes() == b"photo"


# ---------------------------------------------- R176 bookmark order
def test_r176_a_bookmark_moves_one_place_and_stops_at_the_ends(env):
    a, b, c = (env.rw / n for n in "abc")
    for d in (a, b, c):
        d.mkdir()
    env.client.put("/api/favorites", json={"add": [str(a), str(b), str(c)]})
    move = lambda p, by: env.client.put("/api/favorites", json={"move": {"path": str(p), "by": by}})
    assert move(c, -1).get_json() == [str(a), str(c), str(b)]
    assert move(a, -1).get_json() == [str(a), str(c), str(b)]           # already first
    assert move(b, 1).get_json() == [str(a), str(c), str(b)]            # already last
    assert move(a, 1).get_json() == [str(c), str(a), str(b)]
    assert env.client.get("/api/favorites").get_json() == [str(c), str(a), str(b)]
    assert move(a, 2).status_code == 400

