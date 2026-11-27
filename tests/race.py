#!/usr/bin/env python3
"""Phase 8 race test: many clients at once on the same names, against the Rust binary on a scratch tree.

Each round fires its requests together from threads. Pass: no 5xx, every answer is JSON, the server stays up, and
the tree afterwards is consistent (no file lost or doubled, no temp files left behind).

    python tests/race.py        (cargo build --release first)
"""
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
BIN = HERE / "target/release/pcmanfm-web"
PORT = 9578
BASE = f"http://127.0.0.1:{PORT}"
THREADS = 16


def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Content-Type": "application/json", "Host": f"127.0.0.1:{PORT}"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def burst(fns):
    out = [None] * len(fns)
    start = threading.Barrier(len(fns))

    def run(i, f):
        start.wait()
        out[i] = f()
    ts = [threading.Thread(target=run, args=(i, f)) for i, f in enumerate(fns)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    return out


def main():
    if not BIN.exists():
        raise SystemExit("build first: cargo build --release")
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix="pcmanfm-race-")))
    w = root / "w"
    w.mkdir()
    cfg = root / "folders.json"
    cfg.write_text(json.dumps([{"path": str(w), "read": True, "write": True, "delete": True}]))
    env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(root / "state"), PCMANFM_PORT=str(PORT),
               PCMANFM_HOST="127.0.0.1", PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0")
    proc = subprocess.Popen([str(BIN)], env=env, stdout=subprocess.DEVNULL, stderr=open(root / "server.log", "w"))
    failures = []

    def check(label, answers, allowed=(200, 400, 404, 409)):
        for st, body in answers:
            if st not in allowed:
                failures.append(f"{label}: {st} {body[:200]!r}")
            try:
                json.loads(body)
            except ValueError:
                failures.append(f"{label}: not JSON: {body[:120]!r}")
        if proc.poll() is not None:
            failures.append(f"{label}: server exited")
        print(f"{'ok  ' if not failures else 'FAIL'} {label:34} " + " ".join(sorted({str(a[0]) for a in answers})))

    try:
        for _ in range(100):
            try:
                urllib.request.urlopen(BASE + "/health", timeout=1)
                break
            except OSError:
                time.sleep(0.1)
        W = str(w)
        # 1. The same folder made by everyone: exactly one wins.
        a = burst([lambda: call("POST", "/api/mkdir", {"path": W, "name": "same"})] * THREADS)
        check("mkdir same name", a)
        if sum(st == 200 for st, _ in a) != 1:
            failures.append(f"mkdir same name: {sum(st == 200 for st, _ in a)} winners")
        # 2. The same file written by everyone: it ends whole, as one writer's content.
        bodies = [f"writer {i}\n" * 2000 for i in range(THREADS)]
        a = burst([lambda b=b: call("POST", "/api/write", {"path": f"{W}/note.txt", "content": b}) for b in bodies])
        check("write same file", a)
        if (w / "note.txt").exists() and (w / "note.txt").read_text() not in bodies:
            failures.append("write same file: content is a mix of writers")
        # 3. One file renamed to many names at once: exactly one rename wins, the file exists once.
        (w / "r.txt").write_text("r")
        a = burst([lambda i=i: call("POST", "/api/rename", {"path": f"{W}/r.txt", "name": f"r{i}.txt"}) for i in range(THREADS)])
        check("rename one file many ways", a)
        got = [p for p in w.iterdir() if p.name.startswith("r") and p.suffix == ".txt"]
        if len(got) != 1:
            failures.append(f"rename: {len(got)} copies: {[p.name for p in got]}")
        # 4. Many files renamed to one name: one wins, the others refuse, nothing overwritten.
        for i in range(THREADS):
            (w / f"m{i}.txt").write_text(str(i))
        a = burst([lambda i=i: call("POST", "/api/rename", {"path": f"{W}/m{i}.txt", "name": "target.txt"}) for i in range(THREADS)])
        check("rename many to one name", a)
        left = len([p for p in w.iterdir() if p.name.startswith("m") and p.suffix == ".txt"])
        if left + (w / "target.txt").exists() != THREADS:
            failures.append(f"rename many to one: {left} left + target: a file was overwritten")
        # 5. Moves crossing each other, and deletes of what is being moved.
        (w / "a").mkdir()
        (w / "b").mkdir()
        for i in range(40):
            (w / "a" / f"x{i}").write_text(str(i))
        fns = []
        for i in range(40):
            fns.append(lambda i=i: call("POST", "/api/move", {"src": f"{W}/a/x{i}", "dest_dir": f"{W}/b"}))
            if i % 4 == 0:
                fns.append(lambda i=i: call("DELETE", "/api/delete?" + urllib.parse.urlencode({"path": f"{W}/a/x{i}"})))
        random.shuffle(fns)
        a = burst(fns)
        check("move vs delete", a, (200, 207, 400, 404, 409))
        state = root / "state"
        trash = state / ".pcmanfm-web-trash"
        in_trash = len([d for d in trash.iterdir() if d.is_dir()]) if trash.exists() else 0
        seen = len(list((w / "a").iterdir())) + len(list((w / "b").iterdir()))
        if seen + in_trash != 40:
            failures.append(f"move vs delete: {seen} in place + {in_trash} in trash != 40")
        # 6. Copy into one folder from everyone: names never collide silently.
        (w / "src.txt").write_text("s")
        a = burst([lambda: call("POST", "/api/copy", {"src": f"{W}/src.txt", "dest_dir": f"{W}/b", "rename": True})] * THREADS)
        check("copy same file at once", a, (200, 207, 409))
        copies = [p for p in (w / "b").iterdir() if p.name.startswith("src")]
        if len(copies) != sum(st == 200 for st, _ in a):
            failures.append(f"copy: {len(copies)} copies for {sum(st == 200 for st, _ in a)} successes")
        # 7. Duplicate of one file from everyone at once: every copy lands under its own name.
        (w / "dup.txt").write_text("d")
        a = burst([lambda: call("POST", "/api/duplicate", {"path": f"{W}/dup.txt"})] * THREADS)
        check("duplicate at once", a, (200,))
        if len([p for p in w.iterdir() if p.name.startswith("dup")]) != THREADS + 1:
            failures.append("duplicate: copies missing")
        # 8. Keep-both moves of same-named files from many folders into one.
        for i in range(THREADS):
            (w / f"f{i}").mkdir()
            (w / f"f{i}" / "same.txt").write_text(str(i))
        (w / "into").mkdir()
        a = burst([lambda i=i: call("POST", "/api/move", {"src": f"{W}/f{i}/same.txt", "dest_dir": f"{W}/into", "on_conflict": "rename"})
                   for i in range(THREADS)])
        check("keep-both moves at once", a, (200,))
        if sorted(p.read_text() for p in (w / "into").iterdir()) != sorted(str(i) for i in range(THREADS)):
            failures.append("keep-both moves: a file was lost or overwritten")
        # Nothing half-written left behind.
        tmp = [str(p) for p in w.rglob("*") if ".tmp" in p.name or p.name.startswith(".pcmanfm")]
        if tmp:
            failures.append(f"temp files left: {tmp[:5]}")
        st, _ = call("GET", "/health")
        if st != 200:
            failures.append("health after the races")
    finally:
        proc.terminate()
        proc.wait(5)
    for f in failures:
        print("FAIL", f)
    print(f"{len(failures)} failures")
    if not failures:
        shutil.rmtree(root, ignore_errors=True)
    else:
        print("kept", root)
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
