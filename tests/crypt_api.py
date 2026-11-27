#!/usr/bin/env python3
# summary: R482 - Encrypt and Decrypt against the Rust edition (the frozen Python edition writes .tar.age, so this is not in compat_writes.py): answers, round trips, refusals, nothing overwritten; run `python3 tests/crypt_api.py` after `cargo build --release`.
"""Not collected by pytest (needs the built binary). Exit 1 on any failed check."""
import http.client
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
BIN = HERE / "target" / "release" / "pcmanfm-web"
PORT = 9704
PW = "correct horse"
fails = []


def call(path, body):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60)
    c.request("POST", path, body=json.dumps(body), headers={"Content-Type": "application/json", "Remote-User": "tester"})
    r = c.getresponse()
    data = r.read()
    try:
        return r.status, json.loads(data)
    except ValueError:
        return r.status, data


def check(label, ok, detail=""):
    print(("ok   " if ok else "FAIL ") + label + ("" if ok else f"  {detail}"))
    if not ok:
        fails.append(label)


def expect(label, path, body, status):
    got, answer = call(path, body)
    check(label, got == status, f"{got} {answer}")
    return answer


def main():
    if not BIN.exists():
        raise SystemExit("build first: cargo build --release")
    base = Path(os.path.realpath(tempfile.mkdtemp(prefix="pcmanfm-crypt-")))
    w = base / "work"
    (w / "folder" / "inner").mkdir(parents=True)
    (w / "folder" / "inner" / "deep.txt").write_text("deep\n")
    (w / "folder" / "top.txt").write_text("top\n")
    (w / "folder" / ".env").write_text("SECRET=1\n")
    (w / "note.txt").write_text("a note\n")
    (w / ".env").write_text("SECRET=1\n")
    (w / "fake.crypt.tar").write_text("not an archive\n")
    cfg = base / "folders.json"
    cfg.write_text(json.dumps([{"path": str(w), "label": "Work", "read": True, "write": True, "delete": True}]))
    env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(base / "state"), PCMANFM_PORT=str(PORT), PCMANFM_HOST="127.0.0.1",
               PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0", PCMANFM_FRONTEND_DIR=str(HERE))
    proc = subprocess.Popen([str(BIN)], env=env, cwd=str(HERE), stdout=subprocess.DEVNULL, stderr=open(base / "server.err", "w"))
    try:
        for _ in range(100):
            try:
                http.client.HTTPConnection("127.0.0.1", PORT, timeout=1).request("GET", "/health")
                break
            except OSError:
                time.sleep(0.1)
        time.sleep(0.3)
        W = str(w)
        expect("encrypt no passphrase", "/api/encrypt", {"path": f"{W}/note.txt"}, 400)
        expect("encrypt short passphrase", "/api/encrypt", {"path": f"{W}/note.txt", "passphrase": "short"}, 400)
        expect("encrypt secret refused", "/api/encrypt", {"path": f"{W}/.env", "passphrase": PW}, 403)
        a = expect("encrypt file", "/api/encrypt", {"path": f"{W}/note.txt", "passphrase": PW}, 200)
        check("encrypt file name and format", a.get("name") == "note.crypt.tar" and a.get("format") == 6, a)
        check("encrypt file header", (w / "note.crypt.tar").read_bytes()[:5] == b"D2V6\x05", (w / "note.crypt.tar").read_bytes()[:5])
        expect("encrypt file again: no overwrite", "/api/encrypt", {"path": f"{W}/note.txt", "passphrase": PW}, 409)
        a = expect("encrypt folder", "/api/encrypt", {"path": f"{W}/folder", "passphrase": PW}, 200)
        check("encrypt folder leaves the secret out", a.get("left_out") == 1, a)
        expect("encrypt names", "/api/encrypt", {"path": W, "names": ["note.txt", "folder"], "passphrase": PW}, 200)
        expect("encrypt names not list", "/api/encrypt", {"path": W, "names": "note.txt", "passphrase": PW}, 400)
        expect("encrypt missing", "/api/encrypt", {"path": f"{W}/nope", "passphrase": PW}, 400)
        expect("encrypt outside", "/api/encrypt", {"path": "/etc/hostname", "passphrase": PW}, 403)

        expect("decrypt wrong passphrase", "/api/decrypt", {"path": f"{W}/note.crypt.tar", "passphrase": "wrong horse"}, 403)
        expect("decrypt no passphrase", "/api/decrypt", {"path": f"{W}/note.crypt.tar"}, 400)
        expect("decrypt not an archive", "/api/decrypt", {"path": f"{W}/fake.crypt.tar", "passphrase": PW}, 400)
        expect("decrypt clash: no overwrite", "/api/decrypt", {"path": f"{W}/note.crypt.tar", "passphrase": PW}, 409)
        expect("decrypt not a crypt file", "/api/decrypt", {"path": f"{W}/note.txt", "passphrase": PW}, 400)
        shutil.move(w / "note.txt", base / "note.orig")
        shutil.move(w / "folder", base / "folder.orig")
        a = expect("decrypt file", "/api/decrypt", {"path": f"{W}/note.crypt.tar", "passphrase": PW}, 200)
        check("decrypt file comes back bare", a.get("name") == "note.txt" and not a.get("is_dir") and (w / "note.txt").read_text() == "a note\n", a)
        a = expect("decrypt folder", "/api/decrypt", {"path": f"{W}/folder.crypt.tar", "passphrase": PW}, 200)
        check("decrypt folder contents", (w / "folder/inner/deep.txt").read_text() == "deep\n" and not (w / "folder/.env").exists(), a)
        damaged = bytearray((w / "folder.crypt.tar").read_bytes())
        damaged[40] ^= 1
        (w / "damaged.crypt.tar").write_bytes(bytes(damaged))
        expect("decrypt changed file refused", "/api/decrypt", {"path": f"{W}/damaged.crypt.tar", "passphrase": PW}, 403)
        check("decrypt changed file writes nothing", not (w / "damaged").exists())
    finally:
        proc.terminate()
        proc.wait()
        shutil.rmtree(base, ignore_errors=True)
    print(f"\n{len(fails)} failed" if fails else "\nall passed")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
