#!/usr/bin/env python3
"""R481 Disk Report, against the Rust binary on a scratch tree: free space, folder totals that include hidden folders
and folders kept out of searches, sizes as space on disk (a sparse file counts for what it uses), the biggest files,
secret files kept out of the file list, the trash and folders outside the allowlist never counted.

Run: cargo build --release && python3 tests/disk_report.py
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
BIN = HERE / "target/release/pcmanfm-web"
PORT = 9579
MB = 1 << 20


def get(url_path, **q):
    url = f"http://127.0.0.1:{PORT}{url_path}?{urllib.parse.urlencode(q)}"
    req = urllib.request.Request(url, headers={"Host": f"127.0.0.1:{PORT}"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"{}")


def blob(p, size):
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(os.urandom(size))


def main():
    if not BIN.exists():
        raise SystemExit("build first: cargo build --release")
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix="pcmanfm-report-")))
    w = root / "w"
    blob(w / "big" / "a.bin", 6 * MB)
    blob(w / "big" / "deep" / "b.bin", 3 * MB)
    blob(w / ".cache" / "x" / "c.bin", 4 * MB)          # hidden folder: counted
    blob(w / "skipme" / "d.bin", 2 * MB)                # in PCMANFM_SCAN_EXCLUDE: still counted (R99 keeps sizes)
    blob(w / "small" / "e.txt", 1000)
    blob(w / ".env", 2 * MB)                            # a secret file: counted, not named in the file list
    with open(w / "sparse.img", "wb") as f:              # 1 GB long, almost nothing on disk
        f.truncate(1 << 30)
    blob(root / "outside" / "f.bin", 5 * MB)            # not in the allowlist
    blob(w / "locked" / "g.bin", 2 * MB)                # a folder the app may not open: reported, not counted
    os.chmod(w / "locked", 0)
    cfg = root / "folders.json"
    cfg.write_text(json.dumps([{"path": str(w), "read": True, "write": True, "delete": True}]))
    env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(root / "state"), PCMANFM_PORT=str(PORT),
               PCMANFM_HOST="127.0.0.1", PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0",
               PCMANFM_SCAN_EXCLUDE=str(w / "skipme"))
    proc = subprocess.Popen([str(BIN)], env=env, stdout=subprocess.DEVNULL, stderr=open(root / "server.log", "w"))
    failures = []

    def expect(label, cond):
        print(("ok   " if cond else "FAIL ") + label)
        if not cond:
            failures.append(label)
    try:
        for _ in range(50):
            try:
                if get("/health")[0] == 200:
                    break
            except OSError:
                time.sleep(0.1)
        # Something in the trash: it takes no part in the report.
        blob(w / "gone.bin", 3 * MB)
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/api/delete?" + urllib.parse.urlencode({"path": str(w / "gone.bin")}),
                                     method="DELETE", headers={"Host": f"127.0.0.1:{PORT}"})
        urllib.request.urlopen(req, timeout=30).read()

        code, d = get("/api/disk-report", path=str(w))
        expect("answers 200", code == 200)
        disk = d.get("disk", {})
        expect("free space of the disk", 0 < disk.get("free", 0) <= disk.get("total", 0))
        kids = {c["name"]: c["bytes"] for c in d.get("children", [])}
        near = lambda got, want: want <= got < want + 256 * 1024
        expect("folder total includes its subfolders", near(kids.get("big", 0), 9 * MB))
        expect("hidden folders are counted", near(kids.get(".cache", 0), 4 * MB))
        expect("search-excluded folders are counted", near(kids.get("skipme", 0), 2 * MB))
        expect("biggest folder first", d["children"][0]["name"] == "big")
        expect("the trash is not counted", "state" not in kids and not any("gone" in f["path"] for f in d["largest_files"]))
        paths = [f["path"] for f in d.get("largest_files", [])]
        expect("biggest files, biggest first", paths[:2] == [str(w / "big" / "a.bin"), str(w / ".cache" / "x" / "c.bin")])
        expect("a sparse file counts for its space on disk", str(w / "sparse.img") not in paths and d["bytes"] < 30 * MB)
        expect("secret files are not named", str(w / ".env") not in paths)
        deeper = {f["path"] for f in d.get("largest_folders", []) if f["depth"] > 1}
        expect("folders further down are listed", str(w / ".cache" / "x") in deeper and str(w / "big" / "deep") in deeper)
        expect("not cut short", d.get("truncated") is False)
        expect("an unreadable folder is reported", d.get("unreadable_count") == 1 and d.get("unreadable") == [str(w / "locked")])
        expect("outside the allowlist is refused", get("/api/disk-report", path=str(root / "outside"))[0] in (403, 404))
        expect("a file is refused", get("/api/disk-report", path=str(w / "big" / "a.bin"))[0] == 400)
    finally:
        proc.terminate()
        proc.wait()
        os.chmod(w / "locked", 0o755)
        shutil.rmtree(root, ignore_errors=True)
    print(f"{len(failures)} failures")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
