#!/usr/bin/env python3
"""Phase 8 browser smoke test: the real page (index.html) against the Rust binary on a scratch tree, in headless
Chromium at desktop and phone sizes. Fails on any console error, page error, or /api answer of 5xx or 501.

    python tests/smoke_browser.py            (needs: pip install playwright; a Chromium; cargo build --release)
    PW_CHROME=/path/to/chrome to choose the browser.
"""
import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
FRONTEND = HERE
BIN = HERE / "target/release/pcmanfm-web"
PORT = 9577
BASE = f"http://127.0.0.1:{PORT}"
# The page probes WebMacDown (an optional companion app) on its own port; refused when it is not running.
WMD = ":9566"
SIZES = {"desktop": (1280, 800), "phone": (390, 844)}


def chrome():
    if os.environ.get("PW_CHROME"):
        return os.environ["PW_CHROME"]
    found = sorted(glob.glob(os.path.expanduser("~/.cache/ms-playwright/chromium-*/chrome-linux64/chrome")))
    return found[-1] if found else None


def tree(root: Path):
    from PIL import Image
    w = root / "work"
    (w / "sub").mkdir(parents=True)
    (w / "note.txt").write_text("hello\n")
    (w / "readme.md").write_text("# Title\n\nSome *text* and a [link](note.txt).\n")
    (w / "code.py").write_text("def f(x):\n    return x * 2\n")
    Image.new("RGB", (120, 80), (30, 120, 200)).save(w / "pic.jpg")
    Image.new("RGBA", (40, 40), (200, 0, 0, 128)).save(w / "pic.png")
    if shutil.which("ffmpeg"):
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=5:duration=1",
                        "-c:v", "libx264", "-pix_fmt", "yuv420p", str(w / "clip.mp4")], check=True)
    big = root / "big"
    big.mkdir()
    for i in range(3000):
        (big / f"file-{i:05d}.txt").write_text(str(i))
    cfg = root / "folders.json"
    cfg.write_text(json.dumps([{"path": str(w), "label": "work", "read": True, "write": True, "delete": True},
                               {"path": str(big), "label": "big", "read": True}]))
    return w, big, cfg


def main():
    from playwright.sync_api import sync_playwright
    if not BIN.exists():
        raise SystemExit("build first: cargo build --release")
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix="pcmanfm-smoke-")))
    w, big, cfg = tree(root)
    env = dict(os.environ, PCMANFM_CONFIG=str(cfg), PCMANFM_STATE=str(root / "state"), PCMANFM_PORT=str(PORT),
               PCMANFM_HOST="127.0.0.1", PCMANFM_FRONTEND_DIR=str(FRONTEND), PCMANFM_INDEX_SECONDS="0", PCMANFM_SWEEP_HOURS="0", PCMANFM_WEBMACDOWN_PORT="9566")
    proc = subprocess.Popen([str(BIN)], env=env, stdout=subprocess.DEVNULL, stderr=open(root / "server.log", "w"))
    failures, timings = [], {}
    try:
        for _ in range(100):
            try:
                urllib.request.urlopen(BASE + "/health", timeout=1)
                break
            except OSError:
                time.sleep(0.1)
        with sync_playwright() as p:
            b = p.chromium.launch(executable_path=chrome())
            for size, (vw, vh) in SIZES.items():
                ctx = b.new_context(bypass_csp=True, viewport={"width": vw, "height": vh}, is_mobile=size == "phone", has_touch=size == "phone")
                page = ctx.new_page()
                problems = []
                page.on("console", lambda m: m.type == "error" and not (WMD in m.text or WMD in (m.location or {}).get("url", "") or m.text.startswith("Failed to load resource: net::ERR_CONNECTION_REFUSED"))
                        and problems.append(f"console: {m.text} {(m.location or {}).get('url', '')}"))
                page.on("pageerror", lambda e: problems.append(f"page error: {e}"))
                page.on("response", lambda r: "/api/" in r.url and (r.status >= 500 or r.status == 501)
                        and problems.append(f"{r.status} {r.url}"))

                def visit(label, query, expect_items=None):
                    problems.clear()
                    t = time.time()
                    page.goto(f"{BASE}/?{query}")
                    page.wait_for_function("() => window.__ready === true", timeout=30000)
                    page.wait_for_load_state("networkidle")
                    took = time.time() - t
                    n = page.locator("#view .it").count()
                    if expect_items is not None and n != expect_items:
                        problems.append(f"{n} items shown, expected {expect_items}")
                    timings[f"{size} {label}"] = round(took, 2)
                    status = "ok  " if not problems else "FAIL"
                    print(f"{status} {size:7} {label:18} {took:5.2f}s {n} items")
                    failures.extend(f"{size} {label}: {x}" for x in problems)

                from urllib.parse import urlencode
                entries = len(list(w.iterdir()))
                visit("folder", urlencode({"path": str(w)}), entries)
                for f in ("note.txt", "readme.md", "code.py", "pic.jpg", "pic.png", "clip.mp4"):
                    if (w / f).exists():
                        visit(f"open {f}", urlencode({"path": str(w), "file": str(w / f)}))
                visit("big folder", urlencode({"path": str(big)}))
                # A write through the page's own origin (the CSRF checks see a real browser's headers).
                problems.clear()
                name = f"made-{size}"
                r = page.evaluate("""async ([p, n]) => { const r = await fetch('/api/mkdir', {method: 'POST',
                    headers: {'Content-Type': 'application/json'}, body: JSON.stringify({path: p, name: n})}); return r.status; }""",
                                  [str(w), name])
                visit("after mkdir", urlencode({"path": str(w)}), entries + 1)
                if r != 200 or not (w / name).is_dir():
                    failures.append(f"{size} mkdir: status {r}")
                ctx.close()
            b.close()
    finally:
        proc.terminate()
        proc.wait(5)
        if not failures:
            shutil.rmtree(root, ignore_errors=True)
    print()
    for f in failures:
        print("FAIL", f)
    print(f"{len(SIZES)} sizes, {len(failures)} failures")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
