# summary: tests for phase 10 — move/copy conflict choices (R110), the flatten option of extract (R112), and the page contracts for the folder picker and uploads (R111, R113).
import io
import zipfile

import server


def post(env, url, **body):
    return env.client.post(url, json=body)


def trash_names(env):
    return sorted(i["name"] for i in env.client.get("/api/trash").get_json()["items"])


def clash(env):
    (env.rw / "sub" / "a.txt").write_text("the one already there\n")
    return env.rw / "a.txt", env.rw / "sub"


# ---------------------------------------------------------------- conflicts
def test_r110_a_clash_is_refused_by_default_and_named(env):
    src, dest = clash(env)
    for url in ("/api/move", "/api/copy"):
        r = post(env, url, src=str(src), dest_dir=str(dest))
        assert r.status_code == 409 and r.get_json()["conflict"] == "a.txt" and r.get_json()["is_dir"] is False
    assert src.read_text().startswith("alpha") and (dest / "a.txt").read_text() == "the one already there\n"


def test_r110_skip_leaves_both_files_alone(env):
    src, dest = clash(env)
    for url in ("/api/move", "/api/copy"):
        r = post(env, url, src=str(src), dest_dir=str(dest), on_conflict="skip")
        assert r.status_code == 200 and r.get_json()["status"] == "skipped"
    assert src.exists() and (dest / "a.txt").read_text() == "the one already there\n" and sorted(p.name for p in dest.iterdir()) == ["a.txt", "b.txt"]


def test_r110_keep_both_picks_a_free_name(env):
    src, dest = clash(env)
    r = post(env, "/api/copy", src=str(src), dest_dir=str(dest), on_conflict="rename").get_json()
    assert r["name"] == "a copy.txt" and (dest / "a copy.txt").read_text().startswith("alpha")
    r = post(env, "/api/move", src=str(src), dest_dir=str(dest), on_conflict="rename").get_json()
    assert r["name"] == "a copy 2.txt" and not src.exists() and (dest / "a.txt").read_text() == "the one already there\n"
    # the old spelling of Keep Both still works
    (env.rw / "a.txt").write_text("again")
    assert post(env, "/api/copy", src=str(env.rw / "a.txt"), dest_dir=str(dest), rename=True).get_json()["name"] == "a copy 3.txt"


def test_r110_replace_sends_the_old_file_to_the_trash_where_it_can_be_restored(env):
    src, dest = clash(env)
    r = post(env, "/api/copy", src=str(src), dest_dir=str(dest), on_conflict="replace")
    assert r.status_code == 200 and (dest / "a.txt").read_text().startswith("alpha") and src.exists()
    assert trash_names(env) == ["a.txt"]
    tid = env.client.get("/api/trash").get_json()["items"][0]["id"]
    (dest / "a.txt").unlink()
    assert env.client.post("/api/trash/restore", json={"id": tid}).status_code == 200
    assert (dest / "a.txt").read_text() == "the one already there\n"
    r = post(env, "/api/move", src=str(src), dest_dir=str(dest), on_conflict="replace")
    assert r.status_code == 200 and not src.exists() and (dest / "a.txt").read_text().startswith("alpha") and trash_names(env) == ["a.txt"]


def test_r110_a_folder_is_never_replaced_and_replace_needs_delete(env):
    (env.rw / "sub" / "keepme").mkdir()
    (env.rw / "sub" / "keepme" / "inside.txt").write_text("x")
    (env.rw / "keepme").mkdir()
    r = post(env, "/api/move", src=str(env.rw / "keepme"), dest_dir=str(env.rw / "sub"), on_conflict="replace")
    assert r.status_code == 409 and r.get_json()["is_dir"] is True and (env.rw / "sub" / "keepme" / "inside.txt").exists()
    (env.rw / "sub" / "name").mkdir()
    (env.rw / "name").write_text("a file with a folder's name")
    assert post(env, "/api/copy", src=str(env.rw / "name"), dest_dir=str(env.rw / "sub"), on_conflict="replace").status_code == 409
    assert post(env, "/api/copy", src=str(env.rw / "name"), dest_dir=str(env.rw / "sub"), on_conflict="rename").get_json()["name"] == "name copy"
    # `keep` grants write but not delete: nothing there may be replaced
    (env.rw / "k.txt").write_text("new")
    r = post(env, "/api/copy", src=str(env.rw / "k.txt"), dest_dir=str(env.keep), on_conflict="replace")
    assert r.status_code == 403 and (env.keep / "k.txt").read_text() == "kept\n" and trash_names(env) == []
    assert post(env, "/api/copy", src=str(env.rw / "a.txt"), dest_dir=str(env.rw), on_conflict="replace").status_code == 400
    assert post(env, "/api/copy", src=str(env.rw / "a.txt"), dest_dir=str(env.rw / "sub"), on_conflict="bogus").status_code == 400


def test_r110_read_only_targets_stay_refused_whatever_the_choice(env):
    for mode in ("skip", "rename", "replace"):
        assert post(env, "/api/copy", src=str(env.rw / "a.txt"), dest_dir=str(env.ro), on_conflict=mode).status_code == 403
    assert sorted(p.name for p in env.ro.iterdir()) == ["r.txt"]


# ------------------------------------------------------------------ flatten
def archive(path, names):
    with zipfile.ZipFile(path, "w") as zf:
        for n in names:
            zf.writestr(n, "data:" + n)


def test_r112_flatten_leaves_out_a_single_wrapping_folder_and_keeps_what_is_inside(env):
    z = env.rw / "trip.zip"
    archive(z, ["trip/a.txt", "trip/day1/b.txt", "trip/day1/deep/c.txt"])
    r = post(env, "/api/extract", path=str(z), flatten=True).get_json()
    out = env.rw / "trip"
    assert r["extracted"] == 3 and sorted(str(p.relative_to(out)) for p in out.rglob("*") if p.is_file()) == ["a.txt", "day1/b.txt", "day1/deep/c.txt"]
    plain = post(env, "/api/extract", path=str(z)).get_json()
    assert (env.rw / "trip (2)" / "trip" / "day1" / "b.txt").exists() and plain["path"].endswith("trip (2)")


def test_r112_flatten_changes_nothing_when_there_is_no_single_wrapper(env):
    for name, members in (("two.zip", ["a/x.txt", "b/y.txt"]), ("loose.zip", ["top.txt", "a/x.txt"]), ("flat.zip", ["x.txt", "y.txt"])):
        z = env.rw / name
        archive(z, members)
        out = env.rw / name[:-4]
        assert post(env, "/api/extract", path=str(z), flatten=True).status_code == 200
        assert sorted(str(p.relative_to(out)) for p in out.rglob("*") if p.is_file()) == sorted(members)


def test_r112_flatten_cannot_be_used_to_leave_the_destination(env):
    z = env.rw / "evil.zip"
    archive(z, ["w/../../escape.txt"])
    assert post(env, "/api/extract", path=str(z), flatten=True).status_code == 400
    archive(z, ["w//abs.txt"])
    assert post(env, "/api/extract", path=str(z), flatten=True).status_code == 200 and (env.rw / "evil" / "abs.txt").exists()
    assert not (env.tmp / "escape.txt").exists() and not (env.rw / "escape.txt").exists()
