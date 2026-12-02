#!/usr/bin/env python3
# summary: Frontend smoke test — drives headless Chromium over CDP against index.html with a mocked backend (or a live URL), at desktop and mobile width; run `python tests/ui_smoke.py [url] [screenshot-dir]`.
"""Not collected by pytest (needs Chromium).

With no URL it loads index.html from disk with tests/ui_mock_backend.js
injected in place of the server, so it also runs where the browser has no
network. Pass a URL to run the same checks against a live server whose
allowlist has a writable "Home Folder" root and a read-only "Logs" root.
Fails (exit 1) on any uncaught page error, console error, or failed check.
"""
import atexit
import base64
import json
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request

import websocket

from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
URL = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] else ""
OUT = sys.argv[2] if len(sys.argv) > 2 else tempfile.mkdtemp()
MOCKED = not URL
if MOCKED:
    harness = Path(tempfile.mkdtemp()) / "index.html"
    mock = (ROOT / "tests" / "ui_mock_backend.js").read_text()
    harness.write_text((ROOT / "index.html").read_text().replace("<script>\n'use strict';", "<script>\n" + mock + "</script>\n<script>\n'use strict';", 1))
    URL = harness.as_uri()
PORT = 9333


class Page:
    def __init__(self):
        self.profile = tempfile.mkdtemp(prefix="ui-smoke-profile-")      # about 125 MB a run: removed again in close()
        self.proc = subprocess.Popen(
            ["chromium", "--headless=new", f"--remote-debugging-port={PORT}", "--no-first-run",
             "--remote-allow-origins=*", f"--user-data-dir={self.profile}",
             # small-machine flags: the Pi runs this hook with swap full, and a killed browser fails the push
             "--disable-gpu", "--disable-dev-shm-usage", "--disable-extensions", "--disable-background-networking",
             "--disable-component-update", "--disable-sync", "--no-default-browser-check", "about:blank"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            try:
                tabs = json.load(urllib.request.urlopen(f"http://127.0.0.1:{PORT}/json"))
                target = [t for t in tabs if t["type"] == "page"][0]
                break
            except Exception:
                time.sleep(0.2)
        self.ws = websocket.create_connection(target["webSocketDebuggerUrl"], timeout=30)
        atexit.register(shutil.rmtree, self.profile, ignore_errors=True)   # a crashed run must not leave 125 MB in RAM-backed /tmp
        self.n, self.errors = 0, []
        for domain in ("Page", "Runtime", "Log"):
            self.cmd(domain + ".enable")

    def cmd(self, method, **params):
        self.n += 1
        self.ws.send(json.dumps({"id": self.n, "method": method, "params": params}))
        while True:
            msg = json.loads(self.ws.recv())
            if msg.get("method") == "Runtime.exceptionThrown":
                d = msg["params"]["exceptionDetails"]
                self.errors.append("exception: " + (d.get("exception", {}).get("description") or d.get("text", "")))
            elif msg.get("method") == "Runtime.consoleAPICalled" and msg["params"]["type"] == "error":
                self.errors.append("console.error: " + " ".join(str(a.get("value", a.get("description", ""))) for a in msg["params"]["args"]))
            elif msg.get("method") == "Log.entryAdded" and msg["params"]["entry"]["level"] == "error":
                self.errors.append("log: " + msg["params"]["entry"]["text"] + " " + msg["params"]["entry"].get("url", ""))
            if msg.get("id") == self.n:
                if "error" in msg:
                    raise RuntimeError(msg["error"])
                return msg["result"]

    def js(self, expr):
        r = self.cmd("Runtime.evaluate", expression=expr, awaitPromise=True, returnByValue=True, userGesture=True)
        if "exceptionDetails" in r:
            raise RuntimeError(r["exceptionDetails"].get("exception", {}).get("description", str(r["exceptionDetails"])))
        return r["result"].get("value")

    def size(self, w, h, mobile):
        self.cmd("Emulation.setDeviceMetricsOverride", width=w, height=h, deviceScaleFactor=1, mobile=mobile)
        self.cmd("Emulation.setTouchEmulationEnabled", enabled=mobile)

    def open(self, url):
        self.cmd("Page.navigate", url=url)
        for _ in range(100):
            time.sleep(0.1)
            if self.js("window.__ready === true"):
                return
        raise RuntimeError("page never became ready")

    def shot(self, name):
        time.sleep(0.4)
        data = self.cmd("Page.captureScreenshot", format="png")["data"]
        with open(f"{OUT}/{name}.png", "wb") as fh:
            fh.write(base64.b64decode(data))

    def close(self):
        self.ws.close()
        self.proc.terminate()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        shutil.rmtree(self.profile, ignore_errors=True)


WAIT = "await new Promise(r => setTimeout(r, 350));"
failures = []


def check(page, label, expr):
    try:
        ok = page.js(f"(async () => {{ {expr} }})()")
    except Exception as e:  # noqa: BLE001
        ok = f"threw {e}"
    print(("ok   " if ok is True else "FAIL ") + label + ("" if ok is True else f" -> {ok}"))
    if ok is not True:
        failures.append(label)


def mouse_drag(page, x0, y0, x1, y1):
    page.cmd("Input.dispatchMouseEvent", type="mouseMoved", x=x0, y=y0)
    page.cmd("Input.dispatchMouseEvent", type="mousePressed", x=x0, y=y0, button="left", buttons=1, clickCount=1)
    for i in range(1, 6):
        page.cmd("Input.dispatchMouseEvent", type="mouseMoved", x=x0 + (x1 - x0) * i / 5, y=y0 + (y1 - y0) * i / 5, button="left", buttons=1)
    page.cmd("Input.dispatchMouseEvent", type="mouseReleased", x=x1, y=y1, button="left", buttons=0, clickCount=1)


def phase17(page, tag, mobile):
    """R196: a dialog is dragged by its title bar and resized from the bottom-right corner on desktop; not on a phone."""
    page.js("(async () => { await go(folders[0].path + '/Documents'); openItem(tab().items.find(i => i.name === 'readme.md')); await new Promise(r => setTimeout(r, 400)); })()")
    geo = "(() => { const d = document.querySelector('dialog[open]'), r = d.getBoundingClientRect(), h = d.querySelector('.dh').getBoundingClientRect(), g = d.querySelector('.rz'); return {x: r.left, y: r.top, w: r.width, h: r.height, hx: h.left + 20, hy: h.top + h.height / 2, vw: innerWidth, vh: innerHeight, grip: !!g && getComputedStyle(g).display !== 'none'}; })()"
    a = page.js(geo)
    if mobile:
        mouse_drag(page, a["hx"], a["hy"], a["hx"] + 60, a["hy"] + 60)
        b = page.js(geo)
        ok = not a["grip"] and abs(b["x"] - a["x"]) < 1 and abs(b["y"] - a["y"]) < 1
        print(("ok   " if ok else "FAIL ") + f"{tag}: a dialog is neither dragged nor resized on a phone" + ("" if ok else f" -> {a} {b}"))
        if not ok:
            failures.append("phone dialog fixed")
    else:
        mouse_drag(page, a["hx"], a["hy"], a["hx"] + 80, a["hy"] + 50)
        b = page.js(geo)
        ok = abs(b["x"] - a["x"] - 80) < 2 and abs(b["y"] - a["y"] - 50) < 2 and abs(b["w"] - a["w"]) < 1
        print(("ok   " if ok else "FAIL ") + f"{tag}: dragging the title bar moves the dialog, size unchanged" + ("" if ok else f" -> {a} {b}"))
        if not ok:
            failures.append("dialog drag")
        mouse_drag(page, b["hx"], b["hy"], b["hx"] + 5000, b["hy"] + 5000)
        far = page.js(geo)
        ok = abs(far["x"] + far["w"] - far["vw"]) < 1.5 and abs(far["y"] + far["h"] - far["vh"]) < 1.5
        print(("ok   " if ok else "FAIL ") + f"{tag}: a dialog cannot be dragged out past the bottom-right of the window" + ("" if ok else f" -> {far}"))
        if not ok:
            failures.append("dialog out bottom-right")
        mouse_drag(page, far["hx"], far["hy"], far["hx"] - 5000, far["hy"] - 5000)
        far2 = page.js(geo)
        ok = -0.5 < far2["x"] < 1.5 and -0.5 < far2["y"] < 1.5
        print(("ok   " if ok else "FAIL ") + f"{tag}: a dialog cannot be dragged out past the top-left of the window" + ("" if ok else f" -> {far2}"))
        if not ok:
            failures.append("dialog out top-left")
        mouse_drag(page, far2["hx"], far2["hy"], b["hx"], b["hy"])
        gx, gy = b["x"] + b["w"] - 6, b["y"] + b["h"] - 6
        mouse_drag(page, gx, gy, gx - 120, gy - 80)
        c = page.js(geo)
        ok = abs(c["w"] - (b["w"] - 120)) < 2 and abs(c["h"] - (b["h"] - 80)) < 2 and abs(c["x"] - b["x"]) < 1 and abs(c["y"] - b["y"]) < 1
        print(("ok   " if ok else "FAIL ") + f"{tag}: dragging the corner resizes, top-left fixed" + ("" if ok else f" -> {b} {c}"))
        if not ok:
            failures.append("dialog resize")
        gx, gy = c["x"] + c["w"] - 6, c["y"] + c["h"] - 6
        mouse_drag(page, gx, gy, gx + 4000, gy + 4000)
        e = page.js(geo)
        ok = e["w"] <= e["vw"] * 0.9 + 1 and e["h"] <= e["vh"] * 0.9 + 1 and e["w"] > c["w"]
        print(("ok   " if ok else "FAIL ") + f"{tag}: resizing stops at 90% of the window" + ("" if ok else f" -> {e}"))
        if not ok:
            failures.append("dialog max size")
        gx, gy = e["x"] + e["w"] - 6, e["y"] + e["h"] - 6
        mouse_drag(page, gx, gy, gx - 4000, gy - 4000)
        f = page.js(geo)
        ok = f["w"] >= 319 and f["h"] >= 199 and f["w"] <= 321 and f["h"] <= 201
        print(("ok   " if ok else "FAIL ") + f"{tag}: resizing stops at a minimum size" + ("" if ok else f" -> {f}"))
        if not ok:
            failures.append("dialog min size")
        page.shot(f"{tag}-dialog-moved")
        # a drag or resize that ends outside the dialog must not close it
        still = page.js("!!document.querySelector('dialog[open]')")
        print(("ok   " if still else "FAIL ") + f"{tag}: a drag ending outside does not close the dialog")
        if not still:
            failures.append("dialog closed by drag")
        page.js("(async () => { const c = [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Close'); if (c) c.click(); await new Promise(r => setTimeout(r, 300)); })()")
        page.js("(async () => { openItem(tab().items.find(i => i.name === 'readme.md')); await new Promise(r => setTimeout(r, 400)); })()")
        g = page.js(geo)
        ok = abs((g["x"] + g["w"] / 2) - g["vw"] / 2) < 2 and abs(g["w"] - a["w"]) < 1
        print(("ok   " if ok else "FAIL ") + f"{tag}: a reopened dialog is centred at its normal size" + ("" if ok else f" -> {a} {g}"))
        if not ok:
            failures.append("dialog reopen centred")
    page.js("(async () => { const c = [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Close'); if (c) c.click(); await new Promise(r => setTimeout(r, 300)); })()")


def phase18(page, tag):
    """R197: the Recent files toolbar button lists the last files opened, newest first, and reopens one."""
    check(page, f"{tag}: Recent files button lists opened files newest first, at most 10, and reopens one", f"""
        prefs.recent = []; const home = folders[0].path, settle = () => new Promise(r => setTimeout(r, 400));
        const close = async () => {{ const c = [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Close'); if (c) c.click(); await settle(); }};
        await go(home + '/Documents'); await settle();
        const files = tab().items.filter(i => !i.is_dir);
        for (const f of files.slice(0, 3)) {{ openItem(f); await settle(); await close(); }}
        const names = () => [...document.querySelectorAll('.menu .mi span:nth-child(2)')].map(e => e.textContent);
        document.querySelector('#b-recent').click(); await settle();
        const got = names().slice(0, 3);
        const want = files.slice(0, 3).map(f => f.name).reverse();
        if (got.join() !== want.join()) return 'order ' + got + ' vs ' + want;
        closeMenus();
        for (let i = 0; i < 12; i++) noteRecent({{path: '/x/f' + i, name: 'f' + i, media: 'text'}});
        if (prefs.recent.length !== 10 || prefs.recent[0].name !== 'f11') return 'cap ' + prefs.recent.length;
        prefs.recent = [{{path: files[0].path, name: files[0].name, media: files[0].media}}];
        await go(home); await settle();
        document.querySelector('#b-recent').click(); await settle();
        document.querySelector('.menu .mi').click(); await settle();
        const ok = tab().path === home + '/Documents' && !!document.querySelector('dialog[open]');
        await close();
        return ok || 'did not reopen ' + tab().path;""")
    check(page, f"{tag}: a recent file that is gone is dropped with a message", """
        prefs.recent = [{path: folders[0].path + '/Documents/nothere.txt', name: 'nothere.txt', media: 'text'}];
        await openRecent(prefs.recent[0]); await new Promise(r => setTimeout(r, 300));
        return prefs.recent.length === 0 || prefs.recent.length;""")
    check(page, f"{tag}: Recent files with nothing opened says so, and Clear empties the list", """
        prefs.recent = []; document.querySelector('#b-recent').click(); await new Promise(r => setTimeout(r, 200));
        const t = document.querySelector('.menu .mi').textContent; closeMenus();
        prefs.recent = [{path: '/a/b', name: 'b', media: 'text'}]; document.querySelector('#b-recent').click(); await new Promise(r => setTimeout(r, 200));
        [...document.querySelectorAll('.menu .mi')].find(m => m.textContent.includes('Clear')).click(); await new Promise(r => setTimeout(r, 200));
        return (t.includes('No recent files') && prefs.recent.length === 0) || [t, prefs.recent.length];""")
    check(page, f"{tag}: the toolbar still fits the window with the new button", "const b = document.querySelector('#toolbar').getBoundingClientRect(); return (document.documentElement.scrollWidth <= innerWidth && b.right <= innerWidth + 1) || [b.right, innerWidth];")


def phase19(page, tag):
    """R198: every viewer of a file a browser tab can show has one Tab button (Open in a browser tab)."""
    check(page, f"{tag}: image and document viewers have exactly one Open in Browser Tab button that opens the file's tab page", f"""
        const home = folders[0].path, settle = () => new Promise(r => setTimeout(r, 400));
        const opened = []; const real = window.open; window.open = (u, t, f) => {{ opened.push(u); return null; }};
        const close = async () => {{ const c = [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Close'); if (c) c.click(); await settle(); }};
        const tabs = () => [...document.querySelectorAll('dialog[open] .df .btn')].filter(b => b.textContent === 'Open in Browser Tab');
        let bad = '';
        for (const [dir, name] of [['/Pictures', 'sea.jpg'], ['/Documents', 'readme.md']]) {{
          await go(home + dir); await settle();
          openItem(tab().items.find(i => i.name === name)); await settle();
          const b = tabs(); if (b.length !== 1) bad += name + ' has ' + b.length + ' Tab buttons; ';
          else {{ b[0].click(); await settle(); if (!document.querySelector('dialog[open]')) bad += name + ' viewer closed; '; }}
          await close();
        }}
        window.open = real;
        const want = ['/api/file-view?path=' + encodeURIComponent(home + '/Pictures/sea.jpg'), '/api/file-view?path=' + encodeURIComponent(home + '/Documents/readme.md')];
        return (!bad && opened.join() === want.join()) || bad + opened.join();""")


def phase20(page, tag):
    """R239: the menu bar and its menus work from the keyboard."""
    check(page, f"{tag}: menu bar opens with ArrowDown, arrows move between items and menus, Escape gives focus back", """
        const settle = () => new Promise(r => setTimeout(r, 250));
        const key = (el, k) => el.dispatchEvent(new KeyboardEvent('keydown', {key: k, bubbles: true, cancelable: true}));
        const bar = [...document.querySelectorAll('#menubar button')];
        bar[0].focus(); key(bar[0], 'ArrowDown'); await settle();
        const m = document.querySelector('.menu');
        if (!m || m.getAttribute('role') !== 'menu' || document.querySelector('#menubar').getAttribute('role') !== 'menubar') return 'no menu or roles';
        const items = [...m.querySelectorAll('.mi:not(.dis)')];
        if (!items.length || document.activeElement !== items[0]) return 'first item not focused';
        key(document.activeElement, 'ArrowDown'); await settle();
        if (document.activeElement !== items[1]) return 'ArrowDown did not move';
        key(document.activeElement, 'ArrowRight'); await settle();
        if (!bar[1].classList.contains('open') || bar[1].getAttribute('aria-expanded') !== 'true') return 'ArrowRight did not open the next menu';
        key(document.activeElement, 'Escape'); await settle();
        return (!document.querySelector('.menu') && document.activeElement === bar[1]) || 'Escape did not close the menu and return focus';""")


def phase21(page, tag):
    """R244: Find Files (Advanced) opens from Tools, with its filters, inside the window at both widths."""
    check(page, f"{tag}: Find Files (Advanced) opens with its filters and fits the window", """
        const settle = () => new Promise(r => setTimeout(r, 300));
        findAdvanced(); await settle();
        const d = document.querySelector('dialog[open]');
        if (!d || !/Find Files \\(Advanced\\)/.test(d.textContent)) return 'dialog missing';
        const need = ['Every term', 'Regex', 'Whole word', 'Extensions', 'Skip folders', 'Size (KB)', 'Modified', 'Save', 'PDF'];
        const miss = need.filter(n => !d.textContent.includes(n));
        const r = d.getBoundingClientRect();
        d.querySelector('.df .btn').click(); await settle();
        if (miss.length) return 'missing ' + miss;
        return (r.right <= innerWidth + 1 && r.left >= -1) || 'overflows the window';""")


def scenario(page, tag):
    names = "[...document.querySelectorAll('#view .it .nm')].map(e => e.textContent)"
    check(page, f"{tag}: places lists both roots", f"await go(''); {WAIT} const n = {names}; return n.join() === 'Home Folder,Logs' || n;")
    page.shot(f"{tag}-1-places")
    check(page, f"{tag}: open home, hidden files hidden", f"await go(folders[0].path); {WAIT} const n = {names}; return (n.includes('Documents') && !n.includes('.hiddenfile') && /hidden\\)/.test(document.querySelector('#st-l').textContent)) || n;")
    check(page, f"{tag}: folders sort first", f"const n = {names}; return n[0] === 'Documents' && n.indexOf('notes.txt') > n.indexOf('Pictures') || n;")
    page.shot(f"{tag}-2-icon")
    for v in ("list", "compact", "thumb"):
        check(page, f"{tag}: {v} view renders", f"prefs.view = '{v}'; render(); {WAIT} return document.querySelectorAll('#view .it').length === shown.length && shown.length > 3;")
        if v == "list":
            page.shot(f"{tag}-3-list")
    thumbs_ok = "im.every(i => i.src.includes('/api/thumb'))" if MOCKED else "im.every(i => i.naturalWidth > 0)"
    check(page, f"{tag}: thumbnails requested for images", f"await go(folders[0].path + '/Pictures'); const im = [...document.querySelectorAll('#view img')]; const ok = im.length === 3 && {thumbs_ok}; await new Promise(r => setTimeout(r, 900)); return ok || im.length;")
    page.shot(f"{tag}-4-thumbs")
    check(page, f"{tag}: side pane has no stray text", "return !/null|undefined/.test(document.querySelector('#sidelist').textContent) || document.querySelector('#sidelist').textContent;")
    check(page, f"{tag}: list sizes are not clipped", f"prefs.view = 'list'; await go(folders[0].path); {WAIT} const c = [...document.querySelectorAll('table.list td.r')].filter(e => e.textContent); const ok = c.length > 0 && c.every(e => e.scrollWidth <= e.clientWidth); prefs.view = 'thumb'; return ok || c.map(e => [e.scrollWidth, e.clientWidth]).join(';');")
    check(page, f"{tag}: no horizontal page overflow", "return document.documentElement.scrollWidth <= innerWidth || document.documentElement.scrollWidth;")
    check(page, f"{tag}: mkdir + rename + trash + restore", f"""
        const home = folders[0].path; prefs.view = 'icon'; prefs.confirmTrash = false; await go(home);
        await api('POST', '/api/mkdir', {{json: {{path: home, name: 'ui-{tag}'}}}});
        await api('POST', '/api/rename', {{json: {{path: home + '/ui-{tag}', name: 'ui-{tag}-2'}}}});
        await reload(); {WAIT}
        if (!{names}.includes('ui-{tag}-2')) return 'not listed';
        tab().sel = new Set([home + '/ui-{tag}-2']); await remove(false); {WAIT}
        if ({names}.includes('ui-{tag}-2')) return 'still listed';
        await go(TRASH); {WAIT}
        if (!{names}.includes('ui-{tag}-2')) return 'not in trash';
        await purgeQuiet(); return true;""".replace("await purgeQuiet();", "for (const i of shown) await api('DELETE', '/api/trash', {params: {id: i.trash.id}}); await reload();"))
    check(page, f"{tag}: context menu opens on an item", f"""
        await go(folders[0].path); {WAIT}
        const el = document.querySelector('#view .it');
        const r = el.getBoundingClientRect();
        el.dispatchEvent(new MouseEvent('contextmenu', {{bubbles: true, clientX: r.left + 5, clientY: r.top + 5}}));
        const m = document.querySelector('.menu'); if (!m) return 'no menu';
        const labels = [...m.querySelectorAll('.mi')].map(e => e.children[1].textContent);
        const box = m.getBoundingClientRect();
        const ok = labels.includes('Rename…') && labels.includes('Properties') && box.right <= innerWidth && box.bottom <= innerHeight && box.left >= 0;
        return ok || JSON.stringify([labels, box.right, innerWidth]);""")
    page.shot(f"{tag}-5-menu")
    check(page, f"{tag}: every menubar menu builds", "closeMenus(); for (const k of Object.keys(MENUS)) { const items = MENUS[k](); if (!items.length) return k; } return true;")
    check(page, f"{tag}: text editor opens and saves", f"""
        const it = tab().items.find(i => i.name === 'notes.txt'); editText(it); {WAIT}
        const ta = document.querySelector('#ed textarea'); if (!ta) return 'no editor';
        ta.value = 'edited by {tag}'; [...document.querySelectorAll('#ed .btn')].find(b => b.textContent === 'Save').click(); {WAIT}
        const d = await api('GET', '/api/read', {{params: {{path: it.path}}}});
        document.querySelector('#ed').close(); {WAIT}   // Save keeps the editor open: left there, the next check typed into it behind the new one
        return document.querySelector('#ed') ? 'editor still open' : d.content === 'edited by {tag}' || d.content;""")
    check(page, f"{tag}: editor tools (numbers, indent, undo, find, replace)", f"""
        const it = tab().items.find(i => i.name === 'notes.txt'); editText(it); {WAIT}
        const ta = document.querySelector('#ed textarea'), key = (k, o = {{}}) => ta.dispatchEvent(new KeyboardEvent('keydown', {{key: k, bubbles: true, cancelable: true, ...o}}));
        ta.focus(); ta.value = 'a\\nb\\nc'; ta.dispatchEvent(new Event('input', {{bubbles: true}}));
        if (document.querySelector('#ed .edgut').textContent !== '1\\n2\\n3') return 'line numbers';
        ta.setSelectionRange(0, 5); key('Tab'); if (ta.value !== '\\ta\\n\\tb\\n\\tc') return 'indent ' + JSON.stringify(ta.value);
        key('Tab', {{shiftKey: true}}); if (ta.value !== 'a\\nb\\nc') return 'outdent';
        document.execCommand('undo'); if (ta.value !== '\\ta\\n\\tb\\n\\tc') return 'undo ' + JSON.stringify(ta.value);
        ta.value = 'foo bar Foo'; ta.dispatchEvent(new Event('input', {{bubbles: true}})); ta.setSelectionRange(0, 0); key('f', {{ctrlKey: true}});
        const ins = document.querySelectorAll('#ed .edfind input'); ins[0].value = 'foo'; ins[0].dispatchEvent(new Event('input'));
        if (document.querySelector('#ed .edcount').textContent !== '2 found') return 'find count';
        ins[1].value = 'X'; [...document.querySelectorAll('#ed .edfind .btn')].find(b => b.textContent === 'Replace all').click();
        const ok = ta.value === 'X bar X'; document.querySelector('#ed').close(); {WAIT}
        return ok || 'replace all ' + ta.value;""")
    page.shot(f"{tag}-6-editor")
    check(page, f"{tag}: dialogs fit the viewport", "editText(tab().items.find(i => i.name === 'notes.txt')); await new Promise(r => setTimeout(r, 350)); const dl = document.querySelector('dialog[open]'); const b = dl.getBoundingClientRect(); const ok = b.width <= innerWidth && b.height <= innerHeight; document.querySelectorAll('dialog[open]').forEach(x => x.close()); return ok || [b.width, b.height];")
    check(page, f"{tag}: natural sort (report 2 before report 10)", f"prefs.view = 'icon'; prefs.sort = 'name'; prefs.desc = false; await go(folders[0].path + '/Documents'); const n = {names}; await go(folders[0].path); return n.indexOf('report 2.txt') < n.indexOf('report 10.txt') && n.indexOf('report 10.txt') < n.indexOf('report 20.txt') || n;")
    check(page, f"{tag}: truncated listing is announced", "await go(folders[0].path + '/Music'); const t = document.querySelector('#st-l').textContent; await go(folders[0].path); return /of 9000 entries/.test(t) || t;")
    check(page, f"{tag}: saving keeps CRLF line endings", f"""
        const it = tab().items.find(i => i.name === 'dos.txt'); editText(it); {WAIT}
        const ed = [...document.querySelectorAll('dialog[open]')].pop(), ta = ed.querySelector('textarea');
        ta.value = ta.value + 'three\\n'; [...ed.querySelectorAll('.btn')].find(b => b.textContent === 'Save').click(); {WAIT}
        const d = await api('GET', '/api/read', {{params: {{path: it.path}}}});
        ed.close();
        return d.content === 'one\\r\\ntwo\\r\\nthree\\r\\n' || JSON.stringify(d.content);""")
    check(page, f"{tag}: Escape in the editor asks before discarding", f"""
        const it = tab().items.find(i => i.name === 'data.json'); editText(it); {WAIT}
        const ed = [...document.querySelectorAll('dialog[open]')].pop(); ed.querySelector('textarea').value = 'changed';
        ed.dispatchEvent(new Event('cancel', {{cancelable: true}})); {WAIT}
        const open = [...document.querySelectorAll('dialog[open]')];
        const asked = open.length === 2 && /Discard/.test(open[1].textContent);
        if (asked) [...open[1].querySelectorAll('.btn')].find(b => b.textContent === 'Cancel').click(); {WAIT}
        const still = document.querySelectorAll('dialog[open]').length === 1;
        const d = await api('GET', '/api/read', {{params: {{path: it.path}}}});
        return (asked && still && d.content !== 'changed') || [asked, still];""")
    check(page, f"{tag}: a file changed on disk is not silently overwritten", f"""
        const ed = [...document.querySelectorAll('dialog[open]')].pop(), path = tab().items.find(i => i.name === 'data.json').path;
        window.__mockTouch(path);
        [...ed.querySelectorAll('.btn')].find(b => b.textContent === 'Save').click(); {WAIT}
        const open = [...document.querySelectorAll('dialog[open]')];
        const warned = open.length === 2 && /modified by something else/.test(open[1].textContent);
        if (warned) [...open[1].querySelectorAll('.btn')].find(b => b.textContent === 'Cancel').click(); {WAIT}
        const d = await api('GET', '/api/read', {{params: {{path}}}});
        return (warned && d.content !== 'changed') || [warned, d.content];""")
    check(page, f"{tag}: editor dialogs closed", "document.querySelectorAll('dialog[open]').forEach(x => x.close()); return true;")
    check(page, f"{tag}: markdown opens as a sandboxed preview", f"""
        await go(folders[0].path + '/Documents'); openItem(tab().items.find(i => i.name === 'readme.md')); {WAIT}
        const f = document.querySelector('dialog[open] iframe.doc'); if (!f) return 'no frame';
        const ok = f.src.includes('/api/md-preview?path=') && f.sandbox.length > 0 && !f.sandbox.contains('allow-scripts') && !f.sandbox.contains('allow-same-origin');
        const box = document.querySelector('dialog[open]').getBoundingClientRect();
        document.querySelector('dialog[open]').close(); await go(folders[0].path);
        return (ok && box.width <= innerWidth && box.height <= innerHeight) || [f.src, box.width];""")
    check(page, f"{tag}: syntax-highlight view shows numbered, coloured lines", f"""
        viewCode(tab().items.find(i => i.name === 'data.json')); {WAIT}
        const d = document.querySelector('dialog[open]'), rows = d.querySelectorAll('table.code tr');
        const span = d.querySelector('table.code .t-s2');
        const ok = rows.length === 1 && rows[0].querySelector('.ln').textContent === '1' && span && getComputedStyle(span).color !== getComputedStyle(d).color;
        const box = d.getBoundingClientRect(); d.close();
        return (ok && box.width <= innerWidth) || [rows.length, !!span];""")
    check(page, f"{tag}: a file can be bookmarked from the menus and from its viewer, and opens with one click", f"""
        const home = folders[0].path, p = home + '/notes.txt', side = () => document.querySelector('#sidelist').textContent;
        await go(home); {WAIT} pick(shown.find(i => i.name === 'notes.txt'));
        const add = MENUS.Bookmarks()[0]; if (!/Add "notes.txt" to Bookmarks/.test(add.label)) return add.label;
        await add.run(); {WAIT}
        if (!/Bookmarks/.test(side()) || !/notes\\.txt/.test(side()) || /Pinned Files/.test(side())) return side();
        if (!/Remove "notes.txt" from Bookmarks/.test(MENUS.Bookmarks()[0].label) || !MENUS.Bookmarks().some(i => i && i.label === 'notes.txt')) return 'menu did not follow';
        tab().sel.clear(); updateSel(); if (MENUS.Bookmarks()[0].label !== 'Add This Folder to Bookmarks') return 'no selection should offer the folder';
        await go(home + '/Pictures'); {WAIT}
        [...document.querySelectorAll('#sidelist .si')].find(e => e.textContent === 'notes.txt').click(); {WAIT}
        let d = document.querySelector('dialog[open]'); if (!d || !d.querySelector('textarea')) return 'the bookmark did not open the file';
        const star = d.querySelector('.df .btn[data-nav="bm"]'); if (star.textContent !== '★') return 'star not lit: ' + star.textContent;
        star.click(); {WAIT} const off = star.textContent === '☆' && !/notes\\.txt/.test(side());
        star.click(); {WAIT} const on = star.textContent === '★' && /notes\\.txt/.test(side()); d.close(); {WAIT}
        await setPinned([]); await go(home);
        return (off && on && !/Bookmarks/.test(side())) || [off, on, side()];""")
    check(page, f"{tag}: find by date shows results as a folder", f"""
        findByDate(); {WAIT}
        [...document.querySelectorAll('dialog[open] .btn')].find(b => b.textContent === 'Find').click(); {WAIT}
        const n = {names}; const ok = tab().path.startsWith('search:') && n.includes('readme.md') && !document.querySelector('dialog[open]');
        await go(folders[0].path); return ok || n;""")
    check(page, f"{tag}: office document opens the right preview", f"""
        await go(folders[0].path + '/Documents'); const it = tab().items.find(i => i.name === 'letter.docx');
        if (iconOf(it) !== 'doc') return 'icon ' + iconOf(it);
        openItem(it); {WAIT}
        const d = document.querySelector('dialog[open]'), f = d && d.querySelector('iframe.doc'); if (!f) return 'no frame';
        const want = isMobile() ? '/api/anydoc-preview' : '/api/odf-preview';
        const sandboxOk = isMobile() ? f.sandbox.length > 0 && !f.sandbox.contains('allow-scripts') : f.sandbox.length === 0;
        const first = f.src.includes(want) && sandboxOk;
        [...d.querySelectorAll('.df .btn')].find(b => /View$/.test(b.textContent)).click(); {WAIT}
        const f2 = d.querySelector('iframe.doc'), other = isMobile() ? '/api/odf-preview' : '/api/anydoc-preview';
        const box = d.getBoundingClientRect(); d.close(); await go(folders[0].path);
        return (first && f2.src.includes(other) && box.width <= innerWidth && box.height <= innerHeight) || [f.src, f2.src, sandboxOk];""")
    check(page, f"{tag}: encrypt then decrypt from the menu", f"""
        prefs.view = 'icon'; await go(folders[0].path); tab().sel = new Set([folders[0].path + '/notes.txt']);
        const btn = t => [...document.querySelectorAll('dialog[open] .btn')].find(b => b.textContent === t);
        const c = encrypt(); {WAIT}
        if (!/PBKDF2/.test(document.querySelector('dialog[open] details').textContent)) return 'no method explained';
        btn('Cancel').click(); await c; {WAIT}
        if (document.querySelector('dialog[open]')) return 'Cancel left the dialog open';
        const p = encrypt(); {WAIT}
        const pw = [...document.querySelectorAll('dialog[open] input[type=password]')];
        btn('Encrypt').click(); {WAIT}
        if (!document.querySelector('dialog[open]')) return 'an empty passphrase was taken';
        for (const x of pw) {{ x.value = 'correct horse 9'; x.dispatchEvent(new Event('input')); }}
        btn('Encrypt').click(); await p; {WAIT}
        const enc = tab().items.find(i => i.name === 'notes.crypt.tar'); if (!enc) return {names};
        if (iconOf(enc) !== 'lock' || typeOf(enc) !== 'encrypted archive') return [iconOf(enc), typeOf(enc)];
        const q = decrypt(enc); {WAIT}
        document.querySelector('dialog[open] input[type=password]').value = 'correct horse 9';
        btn('Decrypt').click(); await q; {WAIT}
        const ok = {names}.includes('notes.restored');
        for (const n of ['notes.crypt.tar', 'notes.restored']) await api('DELETE', '/api/delete', {{params: {{path: folders[0].path + '/' + n}}}});
        for (const i of (await api('GET', '/api/trash')).items) await api('DELETE', '/api/trash', {{params: {{id: i.id}}}});
        await reload(); return ok;""")
    check(page, f"{tag}: encrypt is greyed out when the server has no encryption service", f"""
        const saved = feat.encrypt; feat.encrypt = false;
        const el = document.querySelector('#view .it'), r = el.getBoundingClientRect();
        el.dispatchEvent(new MouseEvent('contextmenu', {{bubbles: true, clientX: r.left + 5, clientY: r.top + 5}}));
        const mi = [...document.querySelectorAll('.menu .mi')].find(e => /^Encrypt/.test(e.children[1].textContent));
        const ok = mi && mi.classList.contains('dis') && /not set up/.test(mi.textContent);
        closeMenus(); feat.encrypt = saved; return ok || (mi ? mi.textContent : 'no entry');""")
    # ---- phase 4: links, share, viewer (R74-R78, R80)
    check(page, f"{tag}: address bar names the folder, then the selected file", f"""
        const dir = folders[0].path + '/Pictures'; await go(dir); {WAIT}
        let q = new URLSearchParams(location.search);
        if (q.get('path') !== dir || q.get('file') || location.hash) return 'folder: ' + location.href;
        tab().sel = new Set([dir + '/sea.jpg']); updateSel();
        q = new URLSearchParams(location.search);
        if (q.get('path') !== dir || q.get('file') !== dir + '/sea.jpg') return 'file: ' + location.href;
        tab().sel.clear(); updateSel(); await go(''); {WAIT}
        return location.search === '' || 'places: ' + location.href;""")
    check(page, f"{tag}: Copy Link copies the file link, or the folder link with nothing selected", f"""
        let got = null; Object.defineProperty(navigator, 'clipboard', {{value: {{writeText: async t => {{ got = t; }}}}, configurable: true}});
        const dir = folders[0].path + '/Pictures'; await go(dir); {WAIT}
        const mi = editItems().find(i => i && i.label === 'Copy Link'); if (!mi || mi.disabled) return 'no menu entry';
        await mi.run(); const folderLink = got;
        tab().sel = new Set([dir + '/sea.jpg']); updateSel();
        await editItems().find(i => i && i.label === 'Copy Link').run();
        const u = new URL(got), f = new URL(folderLink);
        tab().sel.clear(); updateSel();
        return (f.searchParams.get('path') === dir && !f.searchParams.get('file') && u.searchParams.get('file') === dir + '/sea.jpg' && u.searchParams.get('path') === dir) || [folderLink, got];""")
    check(page, f"{tag}: Share is absent without the share API, sends small files as files and big ones as a link", f"""
        const dir = folders[0].path, it = tab().items.find(i => i.name === 'sea.jpg');
        const menuHas = () => {{ tab().sel = new Set([it.path]); render(); contextMenu(5, 5, it); const has = [...document.querySelectorAll('.menu .mi')].some(e => e.children[1].textContent === 'Share…'); closeMenus(); return has; }};
        const had = navigator.share; Object.defineProperty(navigator, 'share', {{value: undefined, configurable: true, writable: true}});
        if (menuHas()) return 'offered without the API';
        const calls = []; navigator.share = async d => {{ calls.push(d); }}; Object.defineProperty(navigator, 'canShare', {{value: () => true, configurable: true, writable: true}});
        if (!menuHas()) return 'not offered with the API';
        await share([it]);
        if (!(calls[0].files && calls[0].files[0].name === 'sea.jpg')) return 'small file not sent as a file';
        await share([{{...it, size: 500 * 1024 * 1024}}]);
        if (calls[1].files || !/file=/.test(calls[1].url)) return 'big file not sent as a link';
        navigator.share = async () => {{ const e = new Error('x'); e.name = 'AbortError'; throw e; }};
        await share([it]);                       // closing the sheet must stay silent
        if (document.querySelector('#toast').classList.contains('err')) return 'closing the sheet was reported';
        tab().sel.clear(); render(); navigator.share = had; void dir; return true;""")
    check(page, f"{tag}: viewer steps with the arrows and J/K, and the address bar follows", f"""
        const dir = folders[0].path + '/Pictures'; await go(dir); {WAIT}
        openItem(tab().items.find(i => i.name === 'forest.jpg')); {WAIT}
        const d = () => [...document.querySelectorAll('dialog[open]')], name = () => d()[0].querySelector('.dh span').textContent.trim().split('  ')[0];
        if (d().length !== 1 || name() !== 'forest.jpg') return 'opened ' + d().length;
        const cap = d()[0].querySelector('.cap');
        if (!/Capture date/.test(cap.textContent) || !cap.querySelector('a[href*="openstreetmap"]')) return 'capture line: ' + cap.textContent;
        const box = d()[0].getBoundingClientRect(); if (box.width > innerWidth || box.height > innerHeight) return 'viewer overflows ' + box.width + 'x' + box.height;
        const labels = [...d()[0].querySelectorAll('.df .btn')].map(b => b.textContent);
        for (const l of ['◀', '▶', 'Link', 'Download', 'Delete', 'Close']) if (!labels.includes(l)) return 'buttons ' + labels;
        d()[0].querySelector('.df [data-nav="1"]').click(); {WAIT}
        if (name() !== 'sea.jpg') return 'next -> ' + name();
        if (d()[0].querySelector('.cap').textContent) return 'stale capture line';
        const key = k => d()[0].dispatchEvent(new KeyboardEvent('keydown', {{key: k, bubbles: true}}));
        key('j'); {WAIT} if (name() !== 'sunset.jpg') return 'J -> ' + name();
        key('k'); {WAIT} if (name() !== 'sea.jpg') return 'K -> ' + name();
        key('ArrowLeft'); {WAIT} if (name() !== 'forest.jpg') return 'left -> ' + name();
        const file = new URLSearchParams(location.search).get('file');
        d()[0].close(); {WAIT}
        return file === dir + '/forest.jpg' || 'url ' + file;""")
    check(page, f"{tag}: Next walks every kind of file, one viewer at a time", f"""
        prefs.sort = 'name'; prefs.desc = false; await go(folders[0].path + '/Documents'); {WAIT}
        openItem(tab().items.find(i => i.name === 'report 1.txt')); {WAIT}
        const seen = [];
        for (let n = 0; n < 7; n++) {{
          const open = [...document.querySelectorAll('dialog[open]')]; if (open.length !== 1) return 'dialogs open: ' + open.length + ' after ' + seen;
          seen.push(open[0].querySelector('.dh span').textContent);
          open[0].querySelector('.df [data-nav="1"]').click(); {WAIT}
        }}
        document.querySelectorAll('dialog[open]').forEach(x => x.close()); {WAIT}
        return seen.join() === 'report 1.txt,report 2.txt,report 3.txt,report 10.txt,report 20.txt,letter.docx,readme.md' || seen;""")
    check(page, f"{tag}: Delete in a viewer trashes the file and shows the next one", f"""
        const dir = folders[0].path + '/delme';
        await api('POST', '/api/mkdir', {{json: {{path: folders[0].path, name: 'delme'}}}});
        for (const n of ['a.txt', 'b.txt']) await api('POST', '/api/write', {{json: {{path: dir + '/' + n, content: n, create: true}}}});
        await go(dir); {WAIT} openItem(tab().items.find(i => i.name === 'a.txt')); {WAIT}
        [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Delete').click(); {WAIT}
        const c = [...document.querySelectorAll('dialog[open] .btn')].find(b => b.textContent === 'Move to Trash'); if (c) c.click(); {WAIT} {WAIT}
        const open = [...document.querySelectorAll('dialog[open]')], n = {names};
        const ok = open.length === 1 && open[0].querySelector('.dh span').textContent === 'b.txt' && n.join() === 'b.txt' && !open[0].querySelector('.df [data-nav="1"]');   // no Previous / Next when one file is left
        open.forEach(x => x.close()); await go(folders[0].path);
        await api('DELETE', '/api/delete', {{params: {{path: dir, permanent: '1'}}}});
        for (const i of (await api('GET', '/api/trash')).items) await api('DELETE', '/api/trash', {{params: {{id: i.id}}}});
        await reload(); return ok || [open.length, n];""")
    # ---- phase 5: photo tools (R81-R88)
    check(page, f"{tag}: sort by capture date uses the photos' own dates", f"""
        const dir = folders[0].path + '/Pictures'; await go(dir); {WAIT}
        await sortItems().find(i => i && i.label === 'By Capture Date').run(); {WAIT}
        const byCapture = {names}.join();
        prefs.sort = 'name'; savePrefs(); render();
        return (byCapture === 'sea.jpg,sunset.jpg,forest.jpg' && {names}.join() === 'forest.jpg,sea.jpg,sunset.jpg') || byCapture;""")
    check(page, f"{tag}: the image viewer rotates through the server and refetches the picture", f"""
        openItem(tab().items.find(i => i.name === 'forest.jpg')); {WAIT}
        const d = document.querySelector('dialog[open]'), before = d.querySelector('.viewer img').src;
        const b = [...d.querySelectorAll('.df .btn')].find(x => x.title === 'Rotate right'); if (!b || b.hidden) return 'no rotate button';
        if (!d.querySelector('.df .btn[title="Play the Live Photo"]').hidden) return 'Live offered on a plain photo';
        b.click(); {WAIT} {WAIT}
        const call = window.__calls.find(c => c[0] === 'rotate'), after = d.querySelector('.viewer img').src;
        const box = d.getBoundingClientRect(); d.close(); {WAIT}
        return (call && call[2] === 'right' && /forest\\.jpg$/.test(call[1]) && after !== before && box.width <= innerWidth) || [call, before, after];""")
    check(page, f"{tag}: Set Capture Date sends the typed date with its own UTC offset", f"""
        const it = tab().items.find(i => i.name === 'forest.jpg'); const p = setCaptureDate(it); {WAIT}
        const d = document.querySelector('dialog[open]'), input = d.querySelector('input[type=datetime-local]');
        if (input.value !== '2024-05-01T14:22:10') return 'prefill ' + input.value;
        input.value = '2021-07-04T08:09:10'; d.querySelector('.btn.pri').click(); await p; {WAIT}
        const b = (window.__calls.find(c => c[0] === 'date') || [])[1];
        return (b && b.date === '2021-07-04T08:09:10' && Number.isInteger(b.offset_minutes) && b.offset_minutes === -new Date('2021-07-04T08:09:10').getTimezoneOffset()) || b;""")
    check(page, f"{tag}: Rename by Capture Date previews first, renames only on confirm", f"""
        await go(folders[0].path + '/Pictures'); {WAIT}
        tab().sel = new Set(tab().items.map(i => i.path)); render();
        const p = renameByDate(selected()); {WAIT}
        const d = document.querySelector('dialog[open]'), text = d.querySelector('.res').textContent;
        if (!/2022-07-15--sea\\.jpg/.test(text) || {names}.includes('2022-07-15--sea.jpg')) return 'preview: ' + text;
        if (d.getBoundingClientRect().width > innerWidth) return 'dialog too wide';
        d.querySelector('.btn.pri').click(); await p; {WAIT}
        const n = {names}; const ok = n.join() === '2022-07-15--sea.jpg,2023-01-20--sunset.jpg,2024-03-01--forest.jpg';
        for (const x of tab().items) await api('POST', '/api/rename', {{json: {{path: x.path, name: x.name.replace(/^.*--/, '')}}}});
        await reload(); return ok || n;""")
    check(page, f"{tag}: a Live Photo is one tile, junk is hidden, and trashing the photo takes its video", f"""
        prefs.view = 'icon'; prefs.confirmTrash = false; await go(folders[0].path + '/Live'); {WAIT}
        const n = {names}; if (n.join() !== 'clip.mov,IMG_1.JPG') return n;
        if (document.querySelectorAll('#view .it .lv').length !== 1) return 'badge count';
        openItem(tab().items.find(i => i.name === 'IMG_1.JPG')); {WAIT}
        const d = document.querySelector('dialog[open]'), lb = d.querySelector('.df .btn[title="Play the Live Photo"]');
        if (!lb || lb.hidden) return 'no Live button';
        lb.click(); const v = d.querySelector('.viewer video'); if (!v || !/IMG_1\\.MOV/.test(decodeURIComponent(v.src))) return 'live video not shown';
        d.close(); {WAIT}
        prefs.hidden = true; render(); const withHidden = {names}.includes('Thumbs.db'); prefs.hidden = false; render();
        const p = cleanupJunk(); {WAIT} document.querySelector('dialog[open] .btn.pri').click(); await p; {WAIT}
        prefs.hidden = true; render(); const cleaned = !{names}.includes('Thumbs.db'); prefs.hidden = false; render();
        tab().sel = new Set([folders[0].path + '/Live/IMG_1.JPG']); await remove(false); {WAIT}
        const left = (await api('GET', '/api/list', {{params: {{path: folders[0].path + '/Live'}}}})).map(i => i.name);
        prefs.confirmTrash = true; for (const i of (await api('GET', '/api/trash')).items) await api('DELETE', '/api/trash', {{params: {{id: i.id}}}});
        await go(folders[0].path);
        return (withHidden && cleaned && left.join() === 'clip.mov') || [withHidden, cleaned, left];""")
    # ---- phase 6: more viewers, filter, outdated notice (R91-R95)
    check(page, f"{tag}: CSV opens as a table with quoted cells intact, and Next reaches the other kinds", f"""
        prefs.sort = 'name'; prefs.desc = false; await go(folders[0].path + '/Tables'); {WAIT}
        openItem(tab().items.find(i => i.name === 'people.csv')); {WAIT}
        let d = document.querySelector('dialog[open]');
        const cells = [...d.querySelectorAll('table.sq tr')].map(r => [...r.children].map(c => c.textContent).join('|'));
        if (cells.join('/') !== 'name|city|note/Silva, Ana|Lisboa|said "hi"/Bo|Porto|') return cells;
        if (d.querySelectorAll('table.sq th').length !== 3 || !/2 rows × 3 columns/.test(d.querySelector('.dh').textContent)) return 'header';
        const box = d.getBoundingClientRect(); if (box.width > innerWidth || box.height > innerHeight) return 'overflow';
        d.close(); {WAIT}
        openItem(tab().items.find(i => i.name === 'semi.csv')); {WAIT}
        d = document.querySelector('dialog[open]'); const semi = d.querySelectorAll('table.sq th').length; d.close(); {WAIT}
        openItem(tab().items.find(i => i.name === 'blob.bin')); {WAIT}
        d = document.querySelector('dialog[open]'); const bin = /binary file/.test(d.textContent) && !!d.querySelector('.df [data-nav="1"]'); d.close(); {WAIT}
        return (semi === 2 && bin) || [semi, bin];""")
    check(page, f"{tag}: a contact file opens as contact cards", f"""
        openItem(tab().items.find(i => i.name === 'team.vcf')); {WAIT}
        const d = document.querySelector('dialog[open]'), cards = [...d.querySelectorAll('.vc')];
        if (cards.length !== 2) return 'cards ' + cards.length;
        const a = cards[0], names = cards.map(c => c.querySelector('h4').textContent);
        const ok = names.join() === 'Ana Silva,Rui João' && a.querySelector('.org').textContent === 'Acme, Lab'
          && a.querySelector('a[href="tel:+351900000001"]') && a.querySelector('a[href="mailto:ana@example.org"]') && /line one\\nline two/.test(a.textContent) && /Phone \\(cell\\)/.test(a.textContent);
        const box = d.getBoundingClientRect(); d.close(); {WAIT}
        return (!!ok && box.width <= innerWidth && box.height <= innerHeight) || [names, a.textContent];""")
    check(page, f"{tag}: the log viewer filters, loads earlier lines and follows new ones", f"""
        const p = folders[0].path + '/Tables/app.log';
        openItem(tab().items.find(i => i.name === 'app.log')); {WAIT}
        const d = document.querySelector('dialog[open]'), pre = d.querySelector('pre.log'), q = d.querySelector('.logq input'), btn = t => [...d.querySelectorAll('.df .btn')].find(b => b.textContent === t);
        const all = () => pre.textContent.split('\\n');
        if (all().pop() !== 'entry 399 ok' || all()[0] !== 'entry 0 ERROR boom') return 'tail: ' + all().length;
        if (!btn('Earlier').disabled) return 'Earlier offered at the start of the file';
        q.value = 'error'; q.dispatchEvent(new Event('input')); if (all().length !== 8) return 'filter ' + all().length;
        q.value = '/entry 39\\\\d /'; q.dispatchEvent(new Event('input')); if (all().length !== 10) return 'regex ' + all().length;
        q.value = ''; q.dispatchEvent(new Event('input'));
        btn('Follow').click(); {WAIT}
        if (!btn('Stop')) return 'follow did not start';
        window.__mockAppend(p, 'entry 400 new\\nhalf'); await new Promise(r => setTimeout(r, 2400));
        if (all().slice(-2).join('|') !== 'entry 400 new|half') return 'follow: ' + all().slice(-2);
        window.__mockAppend(p, ' done\\n'); await new Promise(r => setTimeout(r, 2400));
        const joined = all().pop() === 'half done';
        btn('Stop').click(); const box = d.getBoundingClientRect(); d.close(); {WAIT}
        return (joined && box.width <= innerWidth && box.height <= innerHeight) || 'partial line not joined';""")
    check(page, f"{tag}: the filter bar narrows the folder by name and kind and clears on leaving", f"""
        await go(folders[0].path + '/Documents'); {WAIT}
        showFilter(true); const q = document.querySelector('#fq');
        q.value = 'REPORT 1'; q.dispatchEvent(new Event('input')); {WAIT}
        if ({names}.join() !== 'report 1.txt,report 10.txt') return {names};
        if (!/more not matching the filter/.test(document.querySelector('#st-l').textContent)) return 'status';
        q.value = '*.md'; q.dispatchEvent(new Event('input')); {WAIT} if ({names}.join() !== 'readme.md') return {names};
        q.value = 'zzz'; q.dispatchEvent(new Event('input')); {WAIT} if (!/matches the filter/.test(document.querySelector('#empty').textContent)) return 'empty text';
        q.value = ''; q.dispatchEvent(new Event('input')); {WAIT}
        const k = document.querySelector('#fk'); k.value = 'document'; k.dispatchEvent(new Event('change')); {WAIT}
        if ({names}.join() !== 'letter.docx') return {names};
        if (document.documentElement.scrollWidth > innerWidth) return 'filter bar overflows';
        await go(folders[0].path); {WAIT}
        const cleared = {names}.includes('notes.txt') && q.value === '' && k.value === '';
        showFilter(false); return (cleared && document.querySelector('#filterbar').hidden) || 'not cleared';""")
    check(page, f"{tag}: an outdated page says so", f"""
        if (!document.querySelector('#stale').hidden) return 'shown too early';
        await checkBuild(); if (!document.querySelector('#stale').hidden) return 'shown with the same build';
        window.__build = 'mock-2'; await checkBuild();
        const el = document.querySelector('#stale'), ok = !el.hidden && el.getBoundingClientRect().width <= innerWidth && !!el.querySelector('button');
        window.__build = 'mock-1'; el.hidden = true; return ok;""")
    check(page, f"{tag}: properties dialog", f"properties([tab().items.find(i => i.name === 'Documents')]); await new Promise(r => setTimeout(r, 900)); const t = document.querySelector('dialog[open] .props').textContent; document.querySelector('dialog[open]').close(); return /files, /.test(t) && /Owner/.test(t) || t;")
    check(page, f"{tag}: read-only root disables write actions", f"await go(folders[1].path); {WAIT} const c = createItems(); return c[0].disabled === true && editItems()[2].disabled === true;")
    check(page, f"{tag}: new tab and close tab", f"await newTab(folders[0].path); {WAIT} if (tabs.length !== 2 || !document.querySelector('#tabs.show')) return 'no tab'; closeTab(1); return tabs.length === 1;")


def phase8(page, tag):
    """Windowed drawing with the jump rail, request timeouts, browser history, build folders (R101-R105)."""
    huge = "folders[0].path + '/Huge'"
    key = "k => document.dispatchEvent(new KeyboardEvent('keydown', {key: k, bubbles: true}))"
    # A drawn element must sit exactly where virtBox() says it does, or selection by rubber band and keyboard would drift.
    geometry = """(() => { const v = document.querySelector('#view'), r0 = v.getBoundingClientRect(); let worst = 0, n = 0;
        for (const el of v.querySelectorAll('.it')) { const r = el.getBoundingClientRect(), b = virtBox(+el.dataset.i); n++;
          worst = Math.max(worst, Math.abs(r.left - r0.left + v.scrollLeft - b.l), Math.abs(r.top - r0.top + v.scrollTop - b.t), Math.abs(r.bottom - r0.top + v.scrollTop - b.b)); }
        return n && worst <= 1.5 ? true : 'off by ' + worst + ' over ' + n; })()"""
    check(page, f"{tag}: build folders hide with the dot files", f"""
        prefs.view = 'icon'; prefs.sort = 'name'; prefs.desc = false; await go({huge}); {WAIT}
        const hid = !shown.some(i => /node_modules|__pycache__/.test(i.name)) && shown.length === 1220 && /2 hidden/.test(document.querySelector('#st-l').textContent);
        toggleHidden(); const back = shown.some(i => i.name === 'node_modules'); toggleHidden();
        return (hid && back) || [shown.length, document.querySelector('#st-l').textContent];""")
    for v in ("icon", "thumb", "compact", "list"):
        check(page, f"{tag}: a huge folder draws only a window of it ({v})", f"""
            prefs.view = '{v}'; render(); {WAIT}
            const view = document.querySelector('#view'), count = () => view.querySelectorAll('.it').length, first = count();
            if (!virt || first < 5 || first > 400) return 'drawn ' + first;
            const g1 = {geometry}; if (g1 !== true) return 'top: ' + g1;
            const k = {key}; view.focus(); k('End'); await new Promise(r => requestAnimationFrame(() => setTimeout(r, 60)));
            const sel = view.querySelector('.it.sel'), last = shown[shown.length - 1];
            if (!sel || sel.querySelector('.nm').textContent !== last.name) return 'End did not reach the last item';
            const r = sel.getBoundingClientRect(), vr = view.getBoundingClientRect();
            if (r.bottom > vr.bottom + 1 || r.right > vr.right + 1 || r.top < vr.top - 1) return 'last item not in view';
            const g2 = {geometry}; if (g2 !== true) return 'end: ' + g2;
            const n = perRow(), step = typeof n === 'object' ? 1 : n; k('ArrowUp');
            if (anchor !== shown.length - 1 - step) return 'ArrowUp moved to ' + anchor;
            k('Home'); await new Promise(r => requestAnimationFrame(() => setTimeout(r, 60)));
            if (!view.querySelector('.it[data-i="0"].sel') || count() > 400) return 'Home';
            selectAll(); if (!/1220 items selected/.test(document.querySelector('#st-l').textContent)) return 'select all';
            tab().sel.clear(); updateSel();
            return document.documentElement.scrollWidth <= innerWidth || 'page overflows';""")
    check(page, f"{tag}: the rubber band selects by position in a windowed folder", f"""
        prefs.view = 'icon'; render(); {WAIT}
        const view = document.querySelector('#view'), r0 = view.getBoundingClientRect(), a = virtBox(20), b = virtBox(20 + virt.per + 1);
        const ev = (t, x, y) => new MouseEvent(t, {{bubbles: true, button: 0, clientX: r0.left + x, clientY: r0.top + y}});
        const gap = document.querySelector('#view .win');
        // start in the gutter left of the first column, drag across two rows
        Object.defineProperty(MouseEvent.prototype, 'offsetX', {{configurable: true, get() {{ return 1; }}}});
        view.dispatchEvent(ev('mousedown', 2, a.t + 4)); document.dispatchEvent(ev('mousemove', b.r - 4, b.b - 4)); document.dispatchEvent(ev('mouseup', b.r - 4, b.b - 4));
        delete MouseEvent.prototype.offsetX;
        const want = (virt.per >= 2 ? 2 : 1) * 2, got = tab().sel.size; tab().sel.clear(); updateSel();
        return got >= 2 && got <= virt.per * 2 || 'selected ' + got;""")
    check(page, f"{tag}: the jump rail follows the sort and jumps", f"""
        prefs.view = 'list'; prefs.sort = 'name'; render(); {WAIT}
        const rail = document.querySelector('#rail'), labels = () => [...rail.children].map(e => e.textContent);
        if (rail.hidden || rail.getBoundingClientRect().right > innerWidth) return 'no rail';
        const l = labels(); if (!['DIR', '2022', '2023', '2024'].every(x => l.includes(x)) || l.includes('2021')) return l;   // 2021 starts 20 rows in: too close to DIR to fit
        const el = [...rail.children].find(e => e.textContent === '2023'), r = el.getBoundingClientRect();
        el.dispatchEvent(new PointerEvent('pointerdown', {{bubbles: true, pointerId: 7, clientX: r.left + 4, clientY: r.top + 4}}));
        const tip = document.querySelector('#railtip'), tipShown = !tip.hidden && tip.textContent === '2023';
        el.dispatchEvent(new PointerEvent('pointerup', {{bubbles: true, pointerId: 7}}));
        await new Promise(r => requestAnimationFrame(() => setTimeout(r, 60)));
        const top = shown[firstVisible()].name;
        if (!tipShown || !tip.hidden || !top.startsWith('2023-') || !el.classList.contains('cur')) return [tipShown, top];
        const by = k => {{ prefs.sort = k; const g = railGroups(sorted(tab().items)).map(x => x.label).join(); prefs.sort = 'name'; return g; }};
        if (by('size') !== 'DIR,<1K' || by('type') !== 'DIR,JPG' || !/^DIR,(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)/.test(by('mtime'))) return [by('size'), by('type'), by('mtime')];
        render();
        await go(folders[0].path); {WAIT}
        return (rail.hidden && !virt) || 'rail left on a small folder';""")
    check(page, f"{tag}: a request that never answers ends in a timeout message", """
        const t0 = Date.now();
        try { await api('GET', '/api/hang', {timeoutMs: 200}); return 'no error'; }
        catch (e) { return (e.timeout === true && /did not answer within/.test(e.message) && Date.now() - t0 < 3000) || e.message; }""")
    if not MOCKED:
        return
    check(page, f"{tag}: scans wait as long as the server's budget", "return scanTimeout === 28000 && timeoutFor('GET', '/api/recent') === 28000 && timeoutFor('POST', '/api/move') === LONG_TIMEOUT && timeoutFor('GET', '/api/list') === API_TIMEOUT && timeoutFor('GET', '/api/trash') === API_TIMEOUT;")
    check(page, f"{tag}: browser Back and Forward step through folders", f"""
        const home = folders[0].path, settle = () => new Promise(r => setTimeout(r, 400));
        await go(home); await go(home + '/Documents'); await go(home + '/Pictures');
        const n = history.state.n;
        history.back(); await settle(); if (tab().path !== home + '/Documents') return 'back -> ' + tab().path;
        if (document.querySelector('#b-fwd').disabled) return 'toolbar Forward not offered after a browser Back';
        history.forward(); await settle(); if (tab().path !== home + '/Pictures' || history.state.n !== n) return 'forward -> ' + tab().path;
        back(); await settle(); if (tab().path !== home + '/Documents' || history.state.n !== n - 1) return 'toolbar back -> ' + tab().path + ' n=' + history.state.n;
        fwd(); await settle(); if (tab().path !== home + '/Pictures' || history.state.n !== n) return 'toolbar forward -> ' + tab().path;
        // selecting files rewrites the entry, it does not add one
        for (const i of [0, 1, 2]) {{ tab().sel = new Set([shown[i].path]); updateSel(); }}
        if (history.state.n !== n || !/file=/.test(location.search)) return 'selection changed the history';
        await reload(); {WAIT}
        return history.state.n === n || 'reload added an entry';""")
    check(page, f"{tag}: Back closes an open viewer and stays in the folder", f"""
        const home = folders[0].path, settle = () => new Promise(r => setTimeout(r, 400));
        await go(home + '/Documents'); await go(home + '/Pictures'); const n = history.state.n;
        openItem(shown.find(i => i.name === 'sea.jpg')); await settle();
        if (!document.querySelector('dialog[open]') || history.state.n !== n + 1 || !history.state.view) return 'viewer added no entry';
        document.querySelector('dialog[open] .btn[data-nav="1"]').click(); await settle();
        if (history.state.n !== n + 1) return 'stepping added an entry';
        history.back(); await settle();
        if (document.querySelector('dialog[open]') || tab().path !== home + '/Pictures' || history.state.n !== n) return 'Back left the viewer open or left the folder';
        // closed with its own button, the viewer takes its entry with it
        openItem(shown.find(i => i.name === 'sea.jpg')); await settle();
        [...document.querySelectorAll('dialog[open] .df .btn')].find(b => b.textContent === 'Close').click(); await settle();
        if (history.state.n !== n || history.state.view) return 'closing left a viewer entry behind';
        history.back(); await settle();
        return (tab().path === home + '/Documents' && !document.querySelector('dialog[open]')) || 'Back after closing -> ' + tab().path;""")
    check(page, f"{tag}: Back out of an editor with unsaved text asks first", f"""
        const home = folders[0].path, settle = () => new Promise(r => setTimeout(r, 400));
        await go(home); const n = history.state.n;
        openItem(shown.find(i => i.name === 'notes.txt')); await settle();
        const ta = document.querySelector('#ed textarea'); ta.value += 'draft';
        history.back(); await settle();
        const ask = [...document.querySelectorAll('dialog[open]')].pop();
        if (!/Unsaved/.test(ask.textContent)) return 'no question';
        [...ask.querySelectorAll('.btn')].find(b => b.textContent === 'Cancel').click(); await settle();
        if (!document.querySelector('#ed') || history.state.n !== n + 1 || !history.state.view) return 'the editor or its entry was lost';
        history.back(); await settle();
        [...[...document.querySelectorAll('dialog[open]')].pop().querySelectorAll('.btn')].find(b => b.textContent === 'Discard').click(); await settle();
        return (!document.querySelector('dialog[open]') && history.state.n === n && tab().path === home) || 'n=' + history.state.n;""")


def phase9(page, tag):
    """Archive contents, contents by size, full metadata, creation-date sort (R106-R109). Mock only: needs its fixtures."""
    if not MOCKED:
        return
    close = "document.querySelector('dialog[open]').close();"
    fits = "(() => { const r = document.querySelector('dialog[open]').getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth + 1 && r.bottom <= innerHeight + 1; })()"
    check(page, f"{tag}: opening an archive lists what is inside, without extracting", rf"""
        prefs.view = 'icon'; prefs.sort = 'name'; await go(folders[0].path); {WAIT}
        const before = shown.length; openItem(shown.find(i => i.name === 'bundle.zip')); {WAIT}
        const d = document.querySelector('dialog[open]'), rows = [...d.querySelectorAll('.row2')].map(r => r.textContent);
        const ok = rows.length === 3 && rows[1].includes('docs/a.txt') && rows[1].includes('1000 bytes') && /3 items, 1\.0 KiB unpacked/.test(d.querySelector('.dh').textContent)
          && [...d.querySelectorAll('.df .btn')].filter(b => !b.hidden).map(b => b.textContent).join() === 'Extract Here,Download,Close' && {fits};
        {close} {WAIT}
        return (ok && shown.length === before) || rows;""")
    check(page, f"{tag}: a read-only folder offers no Extract", rf"""
        await viewArchiveProbe(); return true;""".replace("await viewArchiveProbe(); return true;", rf"""
        const it = {{name: 'x.zip', path: folders[1].path + '/x.zip', media: 'archive'}}; viewArchive(it); {WAIT}
        const b = [...document.querySelectorAll('dialog[open] .df .btn')].map(b => b.textContent).join(); {close}
        return b === 'Download,Close' || b;"""))
    check(page, f"{tag}: contents by size shows a loading state, then every child biggest first", rf"""
        folderSizes(folders[0].path);
        const d = document.querySelector('dialog[open]');
        if (!/Calculating/.test(d.querySelector('.res').textContent)) return 'no loading state';
        {WAIT}
        const rows = [...d.querySelectorAll('.row2')], sizes = rows.map(r => r.querySelector('.sz').textContent), names = rows.map(r => r.querySelector('.nm').textContent);
        if (/Calculating/.test(d.textContent) || rows.length !== tab().items.length) return 'rows ' + rows.length;
        if (!sizes[names.indexOf('Documents')].startsWith('≥ ') || !/^at least .* in \d+ files$/.test(d.querySelector('.dh small').textContent)) return 'partial not marked: ' + d.querySelector('.dh small').textContent;
        if (names.indexOf('notes.txt') < names.indexOf('Pictures') || !{fits}) return names;
        rows[names.indexOf('Pictures')].click(); {WAIT}
        return (!document.querySelector('dialog[open]') && tab().path === folders[0].path + '/Pictures') || tab().path;""")
    check(page, f"{tag}: contents by size draws the biggest hundred and the rest on request", rf"""
        folderSizes(folders[0].path + '/Huge'); {WAIT}
        const d = document.querySelector('dialog[open]'), n = () => d.querySelectorAll('.row2').length, btn = () => d.querySelector('.res .btn');
        if (n() !== 100 || !/Show 500 more \(1122 not shown\)/.test(btn().textContent)) return [n(), btn() && btn().textContent];
        btn().click(); if (n() !== 600) return n();
        btn().click(); btn().click(); const ok = n() === 1222 && !btn(); {close}
        return ok || n();""")
    check(page, f"{tag}: properties show every tag, video details and a Live Photo's video", rf"""
        const text = async p => {{ properties([await api('GET', '/api/meta', {{params: {{path: p}}}})]); {WAIT} const d = document.querySelector('dialog[open]'), t = d.querySelector('.props').textContent, ok = {fits}; d.close(); return ok ? t : 'does not fit'; }};
        const home = folders[0].path, photo = await text(home + '/Pictures/forest.jpg'), video = await text(home + '/Live/clip.mov');
        const live = await text(home + '/Pictures/sea.jpg');
        if (!/Photo details.*MakeTestCam.*LensModelWide 26mm.*ArtistAna.*GPSLatitude38°/.test(photo) || !/12\.2 MP/.test(photo) || !/Created or changed on disk/.test(photo)) return photo;
        if (!/Duration1:23/.test(video) || !/1920 × 1080 px/.test(video) || !/HEVC, 30 fps/.test(video) || !/AAC/.test(video) || !/12\.4 Mbit/.test(video)) return video;
        return /Live Photo video.*Namesea\.MOV.*Duration0:03.*1440 × 1920 px.*H264/.test(live) || live;""")
    check(page, f"{tag}: sort by creation date, with its own column and rail labels", rf"""
        prefs.view = 'list'; prefs.sort = 'name'; prefs.desc = false; await go(folders[0].path); {WAIT}
        const names = () => shown.map(i => i.name).join(), byName = names();
        const item = sortItems().find(i => i.label === 'By Creation Date'); if (!item) return 'no menu entry';
        await item.run(); {WAIT}
        const want = [...shown].sort((a, b) => (b.is_dir - a.is_dir) || a.ctime - b.ctime).map(i => i.name).join();
        const head = [...document.querySelectorAll('table.list th')].map(e => e.textContent).join('|');
        const ok = names() === want && want !== byName && /Created ▴/.test(head) && !/Modified/.test(head);
        prefs.sort = 'name'; render();
        return ok || [names(), head];""")
    check(page, f"{tag}: Recent can ask for recently created files", rf"""
        window.__calls.length = 0; const menu = MENUS.Tools();
        await menu.find(i => i && i.label === 'Recently Created…').run(); {WAIT}
        const a = tab().path; await menu.find(i => i && i.label === 'Recently Modified…').run(); {WAIT}
        const fields = window.__calls.filter(c => c[0] === 'recent').map(c => c[1]).join();
        const ok = fields === 'ctime,mtime' && a === 'search:recently created' && tab().path === 'search:recent' && shown.length > 0;
        await go(folders[0].path); return ok || [fields, a, tab().path];""")


def phase10(page, tag):
    """Move to / Copy to, conflict choices, uploads that survive a bad batch, Flatten (R110-R113). Mock only."""
    if not MOCKED:
        return
    btn = "(label, d) => [...(d || [...document.querySelectorAll('dialog[open]')].pop()).querySelectorAll('.df .btn')].find(b => b.textContent === label)"
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    fits = f"(() => {{ const r = {top}.getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth + 1 && r.bottom <= innerHeight + 1; }})()"
    check(page, f"{tag}: Move to… browses folders and moves the selection there", rf"""
        const home = folders[0].path, B = {btn}; prefs.view = 'icon'; prefs.sort = 'name';
        await api('POST', '/api/write', {{json: {{path: home + '/move-{tag}.txt', content: 'x', create: true}}}});
        await go(home); {WAIT} pick(shown.find(i => i.name === 'move-{tag}.txt'));
        const item = editItems().find(i => i.label === 'Move to…'); if (!item || item.disabled) return 'Move to… not offered';
        const done = item.run(); {WAIT}
        const d = {top}, rows = () => [...d.querySelectorAll('.res .row2 .nm')].map(e => e.textContent);
        if (!rows().includes('Documents') || rows().includes('notes.txt') || rows().includes('node_modules')) return rows();
        if (!B('Move Here').disabled || !/already in this folder/.test(d.textContent)) return 'the folder it is already in was offered';
        if (!{fits}) return 'picker does not fit';
        [...d.querySelectorAll('.res .row2')].find(r => r.textContent === 'Documents').click(); {WAIT}
        if (B('Move Here').disabled || !/\/Documents$/.test(d.querySelector('.pk span').textContent)) return 'Documents not open';
        d.querySelector('.pk .btn').click(); {WAIT} d.querySelector('.pk .btn').click(); {WAIT}
        if (!rows().includes('Home Folder') || !rows().includes('Logs') || !B('Move Here').disabled) return 'Places: ' + rows();
        [...d.querySelectorAll('.res .row2')].find(r => r.textContent === 'Logs').click(); {WAIT}
        if (!B('Move Here').disabled || !/read-only/.test(d.textContent)) return 'a read-only folder was offered';
        d.querySelector('.pk .btn').click(); {WAIT} [...d.querySelectorAll('.res .row2')].find(r => r.textContent === 'Home Folder').click(); {WAIT}
        [...d.querySelectorAll('.res .row2')].find(r => r.textContent === 'Documents').click(); {WAIT}
        B('Move Here').click(); await done; {WAIT}
        return (window.__mockFs.has(home + '/Documents/move-{tag}.txt') && !window.__mockFs.has(home + '/move-{tag}.txt') && !shown.some(i => i.name === 'move-{tag}.txt')) || 'not moved';""")
    check(page, f"{tag}: a folder cannot be picked as its own destination", rf"""
        const home = folders[0].path, B = {btn}; await go(home); {WAIT} pick(shown.find(i => i.name === 'Documents'));
        const done = sendTo('move'); {WAIT}
        const d = {top}, row = [...d.querySelectorAll('.res .row2')].find(r => r.textContent === 'Documents');
        const greyed = row.classList.contains('dis'); row.click(); {WAIT}
        const stayed = !/\/Documents$/.test(d.querySelector('.pk span').textContent); B('Cancel').click(); await done;
        return (greyed && stayed) || [greyed, stayed];""")
    check(page, f"{tag}: a taken name asks Skip / Keep Both / Replace, once for the rest if told to", rf"""
        const home = folders[0].path, B = {btn}, fs = window.__mockFs;
        for (const n of ['c1-{tag}.txt', 'c2-{tag}.txt', 'c3-{tag}.txt']) {{ await api('POST', '/api/write', {{json: {{path: home + '/' + n, content: 'new', create: true}}}}); await api('POST', '/api/write', {{json: {{path: home + '/Pictures/' + n, content: 'old', create: true}}}}); }}
        window.__calls.length = 0;
        const run = transfer(['c1-{tag}.txt', 'c2-{tag}.txt', 'c3-{tag}.txt'].map(n => home + '/' + n), home + '/Pictures', 'copy'); {WAIT}
        let d = {top};
        if (!/c1-{tag}\.txt" already exists in Pictures/.test(d.textContent) || !B('Skip') || !B('Keep Both') || !B('Replace') || !{fits}) return 'no question: ' + d.textContent;
        B('Skip').click(); {WAIT}
        d = {top}; if (!/c2-{tag}/.test(d.textContent)) return 'second not asked';
        d.querySelector('input[type=checkbox]').click(); B('Replace').click(); await run; {WAIT}
        if (document.querySelector('dialog[open]')) return 'asked again after "do the same"';
        const modes = window.__calls.filter(c => c[0] === 'copy').map(c => c[2]).join();
        const trashed = (await api('GET', '/api/trash')).items.filter(i => /c[23]-{tag}/.test(i.name)).length;
        const ok = modes === 'error,skip,error,replace,error,replace' && fs.get(home + '/Pictures/c1-{tag}.txt').content === 'old' && fs.get(home + '/Pictures/c2-{tag}.txt').content === 'new' && trashed === 2;
        // a folder in the way is never replaced
        const run2 = transfer([home + '/Documents'], home + '/Huge', 'copy'); await api('POST', '/api/mkdir', {{json: {{path: home + '/Huge', name: 'Documents'}}}}).catch(() => {{}});
        await run2; fs.set(home + '/Huge/Documents', {{is_dir: true, content: '', mtime: 1}});
        const run3 = transfer([home + '/Documents'], home + '/Huge', 'copy'); {WAIT}
        d = {top}; const noReplace = !B('Replace') && /never replaced/.test(d.textContent); B('Cancel').click(); await run3;
        // copying into the folder it is already in duplicates without asking
        window.__calls.length = 0; await transfer([home + '/c1-{tag}.txt'], home, 'copy');
        return (ok && noReplace && window.__calls[0][2] === 'rename' && !document.querySelector('dialog[open]')) || [modes, trashed, noReplace, window.__calls];""")
    check(page, f"{tag}: Extract Flattened is offered for an archive that wraps one folder", rf"""
        const home = folders[0].path, B = {btn}, real = window.fetch; await go(home); {WAIT}
        viewArchive(shown.find(i => i.name === 'bundle.zip')); {WAIT}
        const mixed = B('Extract Flattened').hidden; {top}.close(); {WAIT}
        // the same archive, now with everything under docs/
        window.fetch = async (u, i) => /\/api\/archive/.test(u) ? {{ok: true, status: 200, headers: {{get: () => null}}, json: async () => ({{kind: 'zip', entries: [{{name: 'docs', size: null, is_dir: true}}, {{name: 'docs/a.txt', size: 5, is_dir: false}}, {{name: 'docs/b/c.txt', size: 5, is_dir: false}}], count: 3, uncompressed: 10, truncated: false, partial: false}})}} : real(u, i);
        window.__calls.length = 0; viewArchive(shown.find(i => i.name === 'bundle.zip')); {WAIT}
        const b = B('Extract Flattened'), offered = !b.hidden && /"docs"/.test(b.title); b.click(); {WAIT} {WAIT}
        window.fetch = real;
        const call = window.__calls.find(c => c[0] === 'extract');
        return (mixed && offered && call && call[2] === true && !document.querySelector('dialog[open]')) || [mixed, offered, call];""")
    check(page, f"{tag}: uploads go several at a time, retry a bad batch, keep going, and report every file", rf"""
        const home = folders[0].path, B = {btn}; await go(home + '/Music'); {WAIT}
        const real = xhrUpload, log = []; let flying = 0, peak = 0, failB = 0;
        UPLOAD.files = 5; UPLOAD.retryMs = 20;
        // 32 files in 7 batches. One batch drops once and then goes through; one is refused for good; one hits names already there.
        window.xhrUpload = (form, onProgress) => new Promise((res, rej) => {{
          const names = form.getAll('paths'), mode = form.get('on_conflict'); flying++; peak = Math.max(peak, flying);
          setTimeout(() => {{
            flying--; log.push([names[0], mode]);
            const err = (status, msg, data) => {{ const e = new Error(msg); e.status = status; e.data = data; rej(e); }};
            if (names.includes('f07.jpg') && !failB++) return err(0, 'Upload failed: cannot reach the server');
            if (names.includes('f12.jpg')) return err(403, 'write is not permitted here');
            if (names.includes('f22.jpg') && mode === 'error') return err(409, 'some files already exist', {{error: 'some files already exist', conflicts: ['f22.jpg', 'f23.jpg']}});
            onProgress(1);
            res({{status: 'ok', saved: names.filter(n => !(mode === 'skip' && /f2[23]/.test(n))).map(n => home + '/Music/' + n), replaced: [], skipped: mode === 'skip' ? names.filter(n => /f2[23]/.test(n)) : []}});
          }}, 30);
        }});
        const files = Array.from({{length: 32}}, (x, i) => ({{file: new File(['data' + i], 'f' + String(i).padStart(2, '0') + '.jpg'), rel: 'f' + String(i).padStart(2, '0') + '.jpg'}}));
        const run = uploadFiles(home + '/Music', files); await new Promise(r => setTimeout(r, 15));
        const barShown = !document.querySelector('#upbar').hidden && /Uploading 32 files/.test(document.querySelector('.up-t').textContent);
        for (let i = 0; i < 60 && !document.querySelector('dialog[open]'); i++) await new Promise(r => setTimeout(r, 50));
        let d = {top}; if (!d || !/2 files already exist/.test(d.textContent)) return 'no conflict question: ' + (d && d.textContent);
        B('Skip').click();
        for (let i = 0; i < 60 && !/Upload result/.test(({top} || {{textContent: ''}}).textContent); i++) await new Promise(r => setTimeout(r, 50));
        d = {top}; const head = d.querySelector('.dh small').textContent, rows = [...d.querySelectorAll('.row2')].map(r => r.textContent);
        if (head !== '25 uploaded, 2 skipped, 5 not uploaded' || !{fits}) return head;
        if (!rows[0].includes('failed: write is not permitted here') || rows.length !== 32 || !rows.some(r => /f22\.jpgskipped: already there/.test(r)) || !rows.some(r => r === 'f07.jpguploaded')) return rows.slice(0, 8);
        if (peak < 2 || peak > 5 || !barShown || !document.querySelector('#upbar').hidden) return ['in flight at once: ' + peak, barShown];
        // Retry sends only the five that failed
        const before = log.length; window.xhrUpload = (form) => {{ log.push(form.getAll('paths').join()); return Promise.resolve({{status: 'ok', saved: form.getAll('paths').map(n => home + '/Music/' + n), replaced: [], skipped: []}}); }};
        B('Retry Failed (5)').click();
        for (let i = 0; i < 60 && (UPLOAD.runs.size || !document.querySelector('dialog[open]')); i++) await new Promise(r => setTimeout(r, 50));
        // two were skipped, so the result is shown again, now with nothing left to retry
        d = {top}; const after = d.querySelector('.dh small').textContent, noRetry = !B('Retry Failed (5)'); d.close(); await run; {WAIT}
        const resent = log.slice(before).join(), clean = after === '30 uploaded, 2 skipped' && noRetry && !document.querySelector('dialog[open]') && UPLOAD.last.entries.every(e => e.state === 'uploaded' || e.state === 'skipped');
        window.xhrUpload = real; UPLOAD.files = 1; UPLOAD.retryMs = 1500;
        const menu = MENUS.Tools().find(i => i && i.label === 'Last Upload Result…');
        return (resent === 'f10.jpg,f11.jpg,f12.jpg,f13.jpg,f14.jpg' && clean && !menu.disabled) || [resent, clean];""")
    check(page, f"{tag}: Cancel stops an upload and says what was not sent", rf"""
        const home = folders[0].path, real = xhrUpload; UPLOAD.files = 2;
        window.xhrUpload = (form, onProgress, register) => new Promise((res, rej) => {{ const x = {{abort() {{ const e = new Error('Upload failed: cannot reach the server'); e.status = 0; rej(e); }}}}; register(x); }});
        const files = Array.from({{length: 10}}, (x, i) => ({{file: new File(['d'], 'g' + i + '.jpg'), rel: 'g' + i + '.jpg'}}));
        const run = uploadFiles(home + '/Music', files); await new Promise(r => setTimeout(r, 60));
        document.querySelector('.up-x').click();
        for (let i = 0; i < 60 && !document.querySelector('dialog[open]'); i++) await new Promise(r => setTimeout(r, 50));
        const d = {top}, head = d.querySelector('.dh small').textContent, states = new Set(UPLOAD.last.entries.map(e => e.state));
        d.close(); await run; window.xhrUpload = real; UPLOAD.files = 1; await go(home);
        return (head === '0 uploaded, 10 not uploaded' && states.size === 1 && states.has('cancelled') && !UPLOAD.runs.size) || [head, [...states]];""")

    check(page, f"{tag}: a big file goes up in parts, goes on after a lost one, and a second upload runs beside it (R502, R503)", rf"""
        const home = folders[0].path, real = xhrUpload, offs = [], wait = ms => new Promise(r => setTimeout(r, ms));
        await go(home + '/Music'); {WAIT} UPLOAD.retryMs = 5; let lost = 0, staged = '', second = false;
        window.xhrUpload = async (form, onProgress, register, url) => {{
          await wait(40);
          if (url) {{
            const q = new URL(url, location).searchParams, off = +q.get('offset'); offs.push(off);
            if (off > 0 && !lost++) {{ const e = new Error('cannot reach the server'); e.status = 0; throw e; }}
            return {{received: off + form.size}};
          }}
          if (form.get('staged')) staged = form.get('staged'); else second = document.querySelectorAll('#upbar .up').length === 2;
          return {{status: 'ok', results: form.getAll('paths').map(n => ({{state: 'uploaded', name: n}}))}};
        }};
        const size = 20 * 1024 * 1024, a = uploadFiles(home + '/Music', [{{file: new File([new Uint8Array(size)], 'big.bin'), rel: 'big.bin'}}]);
        const b = uploadFiles(home + '/Music', [{{file: new File(['x'], 's.txt'), rel: 's.txt'}}]);
        await Promise.all([a, b]); window.xhrUpload = real; UPLOAD.retryMs = 1500;
        const M = 8 * 1024 * 1024, ok = offs.join() === [0, M, M, 2 * M].join() && staged.endsWith(':' + size) && second && !UPLOAD.runs.size && document.querySelector('#upbar').hidden;
        await go(home); return ok || [offs, staged, second];""")

    check(page, f"{tag}: a big file picked again after a refresh goes on where it stopped (R505)", rf"""
        const home = folders[0].path, real = xhrUpload, M = 8 * 1024 * 1024, offs = [], ids = new Set(); localStorage.removeItem(PARTS_KEY);
        const file = new File([new Uint8Array(20 * 1024 * 1024)], 'r.bin', {{lastModified: 5}}), one = () => [{{file, rel: 'r.bin'}}];
        window.xhrUpload = (form, p, reg, url) => {{
          if (!url) return Promise.resolve({{status: 'ok', results: [{{state: 'uploaded', name: 'r.bin'}}]}});
          const q = new URL(url, location).searchParams; offs.push(+q.get('offset')); ids.add(q.get('id'));
          return offs.length === 2 ? new Promise(() => {{}}) : Promise.resolve({{received: +q.get('offset') + form.size}});
        }};
        uploadFiles(home + '/Music', one()); await new Promise(r => setTimeout(r, 60));
        UPLOAD.runs.clear(); UPLOAD.busy = 0; document.querySelector('#upbar').replaceChildren();   // what a refresh forgets
        await uploadFiles(home + '/Music', one()); window.xhrUpload = real;
        return (offs.join() === [0, M, M, 2 * M].join() && ids.size === 1 && localStorage.getItem(PARTS_KEY) === '{{}}') || [offs, ids.size, localStorage.getItem(PARTS_KEY)];""")
    check(page, f"{tag}: the upload bar names each file being sent, with its size and progress (R506)", rf"""
        const home = folders[0].path, real = xhrUpload, go1 = [];
        window.xhrUpload = (form, p, reg, url) => new Promise(res => {{ p(0.5); go1.push(() => res(url ? {{received: 8 * 1024 * 1024}} : {{status: 'ok', results: [{{state: 'uploaded', name: form.get('paths')}}]}})); }});
        const a = uploadFiles(home + '/Music', [{{file: new File([new Uint8Array(4096)], 'one.txt'), rel: 'one.txt'}}, {{file: new File([new Uint8Array(2048)], 'two.txt'), rel: 'two.txt'}}]);
        await new Promise(r => setTimeout(r, 30));
        const rows = [...document.querySelectorAll('.upf')].map(e => [...e.children].map(c => c.textContent || c.value).join(' ')), head = document.querySelector('.up-t').textContent;
        const fit = document.querySelector('#upbar').scrollWidth <= innerWidth;
        go1.forEach(f => f()); await a; window.xhrUpload = real;
        return (rows.length === 2 && /^one\.txt .*\(50%\) 50$/.test(rows[0]) && /^two\.txt/.test(rows[1]) && head.includes(fmtSize(6144)) && fit && !document.querySelector('.upf')) || [rows, head, fit];""")
    check(page, f"{tag}: five files upload at once over all uploads, the rest queue and start as one ends (R504)", rf"""
        const home = folders[0].path, real = xhrUpload, wait = ms => new Promise(r => setTimeout(r, ms)), open = []; let peak = 0;
        window.xhrUpload = form => new Promise(res => {{ open.push(() => res({{status: 'ok', results: [{{state: 'uploaded', name: form.get('paths')}}]}})); peak = Math.max(peak, open.length); }});
        const some = (p, n) => Array.from({{length: n}}, (x, i) => ({{file: new File(['x'], p + i), rel: p + i}}));
        const a = uploadFiles(home + '/Music', some('a', 4)), b = uploadFiles(home + '/Music', some('b', 4)); await wait(30);
        const five = open.length, queued = [...document.querySelectorAll('.up-t')].map(e => e.textContent).join('|');
        open.shift()(); await wait(30); const refilled = open.length;
        while (open.length) {{ open.shift()(); await wait(10); }}
        await Promise.all([a, b]); window.xhrUpload = real;
        const ok = five === 5 && peak === 5 && refilled === 5 && /3 queued/.test(queued) && UPLOAD.busy === 0 && !UPLOAD.queue.length;
        return ok || [five, peak, refilled, queued, UPLOAD.busy];""")


def phase11(page, tag):
    """Quick open, path buttons, permission emblems, autoplay preferences (R114-R117). Mock only."""
    if not MOCKED:
        return
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    check(page, f"{tag}: folders that are read-only or keep-everything carry an emblem, only where the rule changes", rf"""
        const home = folders[0].path; prefs.view = 'icon'; prefs.sort = 'name';
        const em = n => {{ const el = [...document.querySelectorAll('#view .it')].find(e => e.querySelector('.nm').textContent === n), m = el && el.querySelector('.em'); return m ? m.querySelector('use').getAttribute('href') + '|' + m.title : null; }};
        await go(''); {WAIT} const places = [em('Home Folder'), em('Logs')];
        await go(home); {WAIT} const inHome = [em('Locked'), em('Keep'), em('Documents')];
        await go(home + '/Locked'); {WAIT} const inside = em('inner');
        prefs.view = 'list'; await go(home); {WAIT} const inList = em('Locked'); prefs.view = 'icon';
        const ok = places[0] === null && /^#i-ro\|Read-only/.test(places[1]) && /^#i-ro/.test(inHome[0]) && /^#i-keep\|Nothing can be deleted/.test(inHome[1]) && inHome[2] === null && inside === null && /^#i-ro/.test(inList);
        return ok || [places, inHome, inside, inList];""")
    check(page, f"{tag}: the path bar can be buttons, one per folder, with the text entry a tap away", rf"""
        const home = folders[0].path, bar = document.querySelector('#crumbs'), entry = document.querySelector('#path'), was = prefs.pathBar;
        const view = MENUS.View().find(i => i && i.label === 'Path Bar: Buttons'); if (!view) return 'no menu entry';
        view.run(); await go(home + '/Documents'); {WAIT}
        const labels = () => [...bar.querySelectorAll('button:not(.ed)')].map(b => b.textContent).join(' > ');
        if (bar.hidden || !entry.hidden || labels() !== 'Places > Home Folder > Documents') return labels();
        const r = bar.getBoundingClientRect(); if (r.right > innerWidth || document.documentElement.scrollWidth > innerWidth) return 'path bar overflows';
        if (!bar.querySelector('button.here') || bar.querySelector('button.here').textContent !== 'Documents') return 'current folder not marked';
        [...bar.querySelectorAll('button')].find(b => b.textContent === 'Home Folder').click(); {WAIT}
        if (tab().path !== home || labels() !== 'Places > Home Folder') return 'button did not navigate: ' + tab().path;
        // a long path stays inside the toolbar and shows its end
        await api('POST', '/api/mkdir', {{json: {{path: home + '/Documents', name: 'a rather long folder name for {tag}'}}}}).catch(() => {{}});
        await go(home + '/Documents/a rather long folder name for {tag}'); {WAIT}
        const here = bar.querySelector('button.here').getBoundingClientRect(), box = bar.getBoundingClientRect();
        if (box.right > innerWidth || here.right > box.right + 1 || here.left < box.left - 1) return 'the current folder is not in view';
        bar.querySelector('.ed').click(); {WAIT}
        if (entry.hidden || !bar.hidden || document.activeElement !== entry || entry.value !== tab().path) return 'pencil did not show the entry';
        entry.value = home + '/Pictures'; entry.dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', bubbles: true}})); {WAIT}
        const typed = tab().path === home + '/Pictures' && !bar.hidden && entry.hidden;
        await go('trash:'); {WAIT} const trash = labels();
        MENUS.View().find(i => i && i.label === 'Path Bar: Location').run(); {WAIT}
        const back = bar.hidden && !entry.hidden; prefs.pathBar = was; savePrefs(); refreshChrome(); await go(home);
        return (typed && trash === 'Trash Can' && back) || [typed, trash, back];""")
    check(page, f"{tag}: Ctrl+K opens bookmarks and pinned files at once, and finds anything by name", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        await setFavorites([home + '/Pictures']); await setPinned([home + '/notes.txt']);
        document.dispatchEvent(new KeyboardEvent('keydown', {{key: 'k', ctrlKey: true, bubbles: true}})); {WAIT}
        let d = {top}; if (!d || !/Quick Open/.test(d.textContent)) return 'Ctrl+K did nothing';
        const rows = () => [...d.querySelectorAll('.row2')].map(r => r.textContent.trim()), q = d.querySelector('input');
        const first = rows(); if (!/^Pictures\s+bookmark/.test(first[0]) || !/^notes\.txt\s+bookmarked file/.test(first[1]) || !first.some(r => /^Logs\s+place/.test(r))) return first;
        const r = d.getBoundingClientRect(); if (r.left < 0 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1) return 'does not fit';
        window.__calls.length = 0;
        q.value = 'r'; q.dispatchEvent(new Event('input')); await new Promise(r => setTimeout(r, 400));
        if (window.__calls.some(c => c[0] === 'search')) return 'searched on one letter';
        q.value = 'report'; q.dispatchEvent(new Event('input')); q.value = 'sunset'; q.dispatchEvent(new Event('input')); await new Promise(r => setTimeout(r, 500));
        const searched = window.__calls.filter(c => c[0] === 'search').map(c => c[1]).join();
        if (searched !== 'sunset' || !/^sunset\.jpg/.test(rows()[0])) return [searched, rows()];
        q.dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', bubbles: true}})); {WAIT} {WAIT}
        const viewer = {top}, opened = tab().path === home + '/Pictures' && viewer && /sunset\.jpg/.test(viewer.querySelector('.dh').textContent); if (viewer) viewer.close(); {WAIT}
        // arrow keys pick; a folder is opened as a folder
        quickOpen(); {WAIT} d = {top}; const q2 = d.querySelector('input');
        q2.dispatchEvent(new KeyboardEvent('keydown', {{key: 'ArrowDown', bubbles: true}})); q2.dispatchEvent(new KeyboardEvent('keydown', {{key: 'ArrowDown', bubbles: true}})); q2.dispatchEvent(new KeyboardEvent('keydown', {{key: 'ArrowUp', bubbles: true}}));
        const marked = d.querySelector('.row2.on').textContent.trim(); d.close(); {WAIT}
        quickOpen(); {WAIT} {top}.querySelector('input').dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', bubbles: true}})); {WAIT}
        const folder = tab().path === home + '/Pictures' && !document.querySelector('dialog[open]');
        await setFavorites([]); await setPinned([]); await go(home);
        return (opened && /^notes\.txt/.test(marked) && folder) || [opened, marked, folder];""")
    check(page, f"{tag}: opening a code file shows it coloured by language, plain text still opens the editor", rf"""
        const home = folders[0].path; prefs.codeView = true; await go(home); {WAIT}
        openItem(shown.find(i => i.name === 'data.json')); {WAIT}
        let d = {top}; const box = d.querySelector('.codebox');
        if (!box || d.querySelector('textarea')) return 'no coloured view';
        const coloured = box.querySelectorAll('span[class^="t-"]').length > 0 && box.textContent.includes('"a":1') && /JSON · 1 lines/.test(d.querySelector('.dh').textContent);
        const r = d.getBoundingClientRect(), fits = r.left >= 0 && r.right <= innerWidth + 1 && r.bottom <= innerHeight + 1;
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Edit').click(); {WAIT}
        const edits = !!document.querySelector('#ed textarea') && document.querySelector('#ed textarea').value === '{{"a":1}}'; {top}.close(); {WAIT}
        openItem(shown.find(i => i.name === 'notes.txt')); {WAIT}
        const plain = !!document.querySelector('#ed textarea'); {top}.close(); {WAIT}
        prefs.codeView = false; openItem(shown.find(i => i.name === 'data.json')); {WAIT}
        const off = !!document.querySelector('#ed textarea'); {top}.close(); {WAIT} prefs.codeView = true; savePrefs();
        return (coloured && fits && edits && plain && off) || [coloured, fits, edits, plain, off];""")
    check(page, f"{tag}: autoplay of videos and of Live Photos follows the preferences", rf"""
        const home = folders[0].path, was = [prefs.autoplay, prefs.liveAuto], vid = {{name: 'clip.mov', path: home + '/Live/clip.mov', media: 'video', size: 5, mtime: 1}};
        const labels = (preferences(), [...{top}.querySelectorAll('label')].map(l => l.textContent)); {top}.close(); {WAIT}
        if (!labels.some(l => /Start videos and audio/.test(l)) || !labels.some(l => /Live Photo by itself/.test(l))) return labels;
        const auto = async on => {{ prefs.autoplay = on; showFile(vid, playMedia); {WAIT} const v = {top}.querySelector('video'), a = v.autoplay; {top}.close(); {WAIT} return a; }};
        const a1 = await auto(true), a2 = await auto(false);
        const live = {{name: 'L.JPG', path: home + '/Live/L.JPG', media: 'image', size: 5, mtime: 1, live_photo: 'L.MOV'}};
        // the mock has no video to serve, so the player gives way to the still at once: watch for it being put up at all
        const plays = async on => {{ let seen = false; const mo = new MutationObserver(ms => {{ for (const m of ms) for (const n of m.addedNodes) if (n.tagName === 'VIDEO') seen = true; }}); mo.observe(document.body, {{childList: true, subtree: true}});
          prefs.liveAuto = on; showFile(live, viewImage); await new Promise(r => setTimeout(r, LIVE_DELAY + 400)); mo.disconnect(); {top}.close(); {WAIT} return seen; }};
        const l1 = await plays(false), l2 = await plays(true);
        [prefs.autoplay, prefs.liveAuto] = was; savePrefs();
        return (a1 === true && a2 === false && l1 === false && l2 === true) || [a1, a2, l1, l2];""")


def phase13(page, tag):
    """The gaps found in the 2026-10-12 review: find by the date taken, folder types, Live Photo video, swipe, PDFs, phone fields, full size (R126-R133). Mock only."""
    if not MOCKED:
        return
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    check(page, f"{tag}: Find by Date looks at the date taken unless told otherwise (R126)", rf"""
        await go(folders[0].path); {WAIT} window.__calls.length = 0;
        findByDate(); {WAIT}
        const d = {top}, sel = d.querySelector('select');
        if (!sel || sel.value !== 'capture' || ![...sel.options].some(o => o.value === 'mtime')) return 'no field choice';
        [...d.querySelectorAll('.btn')].find(b => b.textContent === 'Find').click(); {WAIT}
        const first = window.__calls.filter(c => c[0] === 'bydate').map(c => c[1]).join();
        await go(folders[0].path); {WAIT}
        findByDate(); {WAIT}
        const d2 = {top}; d2.querySelector('select').value = 'mtime';
        [...d2.querySelectorAll('.btn')].find(b => b.textContent === 'Find').click(); {WAIT}
        const both = window.__calls.filter(c => c[0] === 'bydate').map(c => c[1]).join();
        await go(folders[0].path); return (first === 'capture' && both === 'capture,mtime') || [first, both];""")
    check(page, f"{tag}: a file kind keeps only the folders that hold it somewhere beneath (R128)", rf"""
        const home = folders[0].path; prefs.hidden = false; await go(home); {WAIT} window.__calls.length = 0;
        const dirs = () => shown.filter(i => i.is_dir).map(i => i.name), k = document.querySelector('#fk');
        const all = dirs();
        k.value = 'image'; k.dispatchEvent(new Event('change')); {WAIT}{WAIT}
        const img = dirs(), asked = window.__calls.filter(c => c[0] === 'foldertypes').length;
        if (!img.includes('Pictures') || !img.includes('Huge') || !img.includes('Gaps') || img.includes('Documents') || img.includes('Music') || img.includes('Tables')) return ['image', img];
        k.value = 'text'; k.dispatchEvent(new Event('change')); {WAIT}
        const txt = dirs(), askedAgain = window.__calls.filter(c => c[0] === 'foldertypes').length;
        if (!txt.includes('Documents') || !txt.includes('Tables') || txt.includes('Music') || txt.includes('Live')) return ['text', txt, JSON.stringify(kindScan.data && kindScan.data.folders)];
        k.value = 'folder'; k.dispatchEvent(new Event('change')); {WAIT}
        const folderKind = dirs().length === all.length;
        k.value = ''; k.dispatchEvent(new Event('change')); {WAIT}
        const back = dirs().length === all.length;
        await go(home); return (asked === 1 && askedAgain === 1 && folderKind && back) || [asked, askedAgain, folderKind, back];""")
    check(page, f"{tag}: the video of a Live Photo can be deleted on its own (R129)", rf"""
        await go(folders[0].path + '/Gaps'); {WAIT}
        const it = shown.find(i => i.name === 'IMG_9.JPG'); if (!it || !it.live_photo) return 'not a Live Photo tile';
        tab().sel = new Set([it.path]); updateSel(); contextMenu(10, 10, it);
        const entry = [...document.querySelectorAll('.menu .mi')].find(e => /Delete Live Photo Video/.test(e.textContent)); if (!entry) return 'no menu entry';
        entry.click(); {WAIT}
        const d = {top}; if (!d || !/Delete Live Photo Video/.test(d.querySelector('.dh').textContent) || !/The photo stays/.test(d.textContent)) return 'no question';
        [...d.querySelectorAll('.btn')].find(b => b.textContent === 'Move to Trash').click(); {WAIT}{WAIT}
        const after = shown.find(i => i.name === 'IMG_9.JPG'), tr = await api('GET', '/api/trash');
        const ok = after && !after.live_photo && tr.items.some(t => t.name === 'IMG_9.MOV') && !tr.items.some(t => t.name === 'IMG_9.JPG');
        contextMenu(10, 10, after); const gone = ![...document.querySelectorAll('.menu .mi')].some(e => /Delete Live Photo Video/.test(e.textContent)); closeMenus();
        return (ok && gone) || [ok, gone, tr.items.map(t => t.name)];""")
    check(page, f"{tag}: a PDF opens in the viewer and Previous / Next reach it (R131)", rf"""
        await go(folders[0].path + '/Gaps'); {WAIT}
        let opened = 0; const wo = window.open; window.open = () => {{ opened++; return null; }};
        const it = shown.find(i => i.name === 'manual1.pdf'); pick(it); openItem(it); {WAIT}
        let d = {top}; window.open = wo;
        if (!d || opened || !d.querySelector('iframe.doc') || !d.querySelector('iframe.doc').src.includes('/api/raw')) return 'not in the viewer: ' + opened;
        const next = d.querySelector('.df .btn[data-nav="1"]'); if (!next) return 'no Next';
        next.click(); {WAIT}
        d = {top}; const second = /manual2\.pdf/.test(d.querySelector('.dh').textContent) && !!d.querySelector('iframe.doc');
        d.querySelector('.df .btn[data-nav="-1"]').click(); {WAIT}
        d = {top}; const back = /manual1\.pdf/.test(d.querySelector('.dh').textContent);
        d.close(); {WAIT} return (second && back) || [second, back];""")
    check(page, f"{tag}: a photo can be shown at its own size and fitted again (R133)", rf"""
        await go(folders[0].path + '/Pictures'); {WAIT}
        const it = shown.find(i => i.name === 'forest.jpg'); pick(it); openItem(it); {WAIT}
        let d = {top}; const box = () => d.querySelector('.viewer'), btn = () => [...d.querySelectorAll('.df .btn')].find(b => /^(Full Size|Fit)$/.test(b.textContent));
        if (!btn() || btn().textContent !== 'Full Size' || box().classList.contains('full')) return 'not fitted at first';
        btn().click(); {WAIT} const on = box().classList.contains('full') && btn().textContent === 'Fit' && d.querySelector('img').src.includes('/api/raw');
        btn().click(); {WAIT} const off = !box().classList.contains('full') && btn().textContent === 'Full Size';
        d.close(); {WAIT} return (on && off) || [on, off];""")
    check(page, f"{tag}: swiping a photo changes file, a short or sideways-wrong swipe does not (R130)", rf"""
        if (typeof Touch === 'undefined' || typeof TouchEvent === 'undefined') return true;
        await go(folders[0].path + '/Pictures'); {WAIT}
        const it = shown.find(i => i.name === 'forest.jpg'); pick(it); openItem(it); {WAIT}
        let d = {top}; const title = () => d.querySelector('.dh').textContent.replace(/\s*\(.*$/, ''), start = title();
        const fire = (type, x, y) => {{ const el = d.querySelector('.viewer img'), t = new Touch({{identifier: 1, target: el, clientX: x, clientY: y}});
          el.dispatchEvent(new TouchEvent(type, {{touches: type === 'touchend' ? [] : [t], changedTouches: [t], bubbles: true, cancelable: true}})); }};
        const swipe = async (x0, y0, x1, y1) => {{ fire('touchstart', x0, y0); fire('touchend', x1, y1); {WAIT} }};
        await swipe(200, 200, 190, 200); const short = title() === start;
        await swipe(200, 200, 100, 330); const diagonal = title() === start;
        await swipe(250, 200, 100, 205); const next = title();
        await swipe(100, 200, 250, 200); const back = title();
        const box = d.querySelector('.viewer'); box.classList.add('full'); await swipe(250, 200, 100, 205); const pinned = title() === start; box.classList.remove('full');
        d.close(); {WAIT}
        return (short && diagonal && next !== start && back === start && pinned) || [short, diagonal, start, next, back, pinned];""")
    if tag == "mobile":
        check(page, f"{tag}: fields are 16px on a phone so iOS does not zoom (R132)", rf"""
            await go(folders[0].path); {WAIT}
            const px = el => parseFloat(getComputedStyle(el).fontSize), bad = [];
            const test = (name, el) => {{ if (!el) bad.push(name + ': missing'); else if (px(el) < 16) bad.push(name + ' ' + px(el)); }};
            showFilter(true); test('filter', document.querySelector('#fq')); test('kind', document.querySelector('#fk')); showFilter(false);
            test('side mode', document.querySelector('#sidemode'));
            editingPath = true; drawCrumbs(); test('location', document.querySelector('#path')); editingPath = false; drawCrumbs();
            findFiles(); {WAIT} test('find', {top}.querySelector('input[type=text]')); test('find select', {top}.querySelector('select')); {top}.close(); {WAIT}
            ask('Name', 'Label', 'x'); {WAIT} test('prompt', {top}.querySelector('input')); {top}.querySelector('.btn').click(); {WAIT}
            editText(shown.find(i => i.name === 'notes.txt')); {WAIT}{WAIT} test('editor', document.querySelector('#ed textarea')); document.querySelector('#ed').close(); {WAIT}
            return bad.length ? bad : true;""")


def phase14(page, tag):
    """The second deep dive's page-side fixes (R144, R145, R147, R152, R155-R157, R159, R160, R142, R149). Mock only."""
    if not MOCKED:
        return
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    check(page, f"{tag}: a file with mixed line endings is saved only after asking, with the commoner ending (R144)", rf"""
        await go(folders[0].path); {WAIT}
        const it = shown.find(i => i.name === 'mixed.txt'); editText(it); {WAIT}{WAIT}
        let d = {top}; const ta = d.querySelector('textarea'); if (!ta || ta.readOnly) return 'not editable';
        if (!/Mixed line endings/.test(d.querySelector('.dh').textContent)) return 'no note: ' + d.querySelector('.dh').textContent;
        ta.value = ta.value + 'four'; const before = window.__mockFs.get(it.path).content;
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Save').click(); {WAIT}
        const q = {top}; if (!q || !/Line endings/.test(q.querySelector('.dh').textContent)) return 'no question';
        [...q.querySelectorAll('.btn')].find(b => b.textContent === 'Cancel').click(); {WAIT}
        const untouched = window.__mockFs.get(it.path).content === before;
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Save').click(); {WAIT}
        [...{top}.querySelectorAll('.btn')].find(b => b.textContent === 'Save').click(); {WAIT}{WAIT}
        const saved = window.__mockFs.get(it.path).content;
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Close').click(); {WAIT}
        return (untouched && saved === 'one\r\ntwo\r\nthree\r\nfour') || [untouched, JSON.stringify(saved)];""")
    check(page, f"{tag}: a UTF-16 file opens, read-only, with its encoding named (R140)", rf"""
        await go(folders[0].path); {WAIT}
        editText(shown.find(i => i.name === 'utf16.txt')); {WAIT}{WAIT}
        const d = {top}, ta = d.querySelector('textarea'), ok = ta && ta.readOnly && /UTF-16/.test(d.querySelector('.dh').textContent) && ta.value.startsWith('hi from');
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Close').click(); {WAIT}
        return ok || (ta ? [ta.readOnly, d.querySelector('.dh').textContent] : 'no editor');""")
    check(page, f"{tag}: bookmarks are saved as additions and removals, never a whole list (R145)", rf"""
        const home = folders[0].path; await go(home); {WAIT} window.__calls.length = 0;
        await setFavorites([home + '/Pictures']); await setFavorites([home + '/Pictures', home + '/Music']); await setFavorites([home + '/Music']);
        const sent = window.__calls.filter(c => c[0] === 'favorites').map(c => c[1]);
        await setFavorites([]);
        const want = [JSON.stringify({{add: [home + '/Pictures'], remove: []}}), JSON.stringify({{add: [home + '/Music'], remove: []}}), JSON.stringify({{add: [], remove: [home + '/Pictures']}})];
        return JSON.stringify(sent) === JSON.stringify(want) || sent;""")
    check(page, f"{tag}: a long folder is asked for in the order it is shown in (R147)", rf"""
        const home = folders[0].path; const was = [prefs.sort, prefs.desc];
        prefs.sort = 'mtime'; prefs.desc = true; window.__calls.length = 0; await go(home); {WAIT}
        const a = window.__calls.find(c => c[0] === 'list' && c[1] === home);
        prefs.sort = 'capture'; window.__calls.length = 0; await go(home); {WAIT}
        const b = window.__calls.find(c => c[0] === 'list' && c[1] === home);
        [prefs.sort, prefs.desc] = was; await go(home);
        return (a && a[2] === 'mtime' && a[3] === '1' && b && b[2] === '') || [a, b];""")
    check(page, f"{tag}: a file path typed in the location bar opens the file in its folder (R152)", rf"""
        const home = folders[0].path; await go(home + '/Pictures'); {WAIT}
        const entry = document.querySelector('#path'); editPath(); {WAIT}
        entry.value = home + '/notes.txt'; entry.dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', bubbles: true}})); {WAIT}{WAIT}
        const d = {top}, ok = tab().path === home && d && /notes\.txt/.test(d.querySelector('.dh').textContent);
        if (d) d.close(); {WAIT} await go(home); return ok || [tab().path, d && d.textContent.slice(0, 40)];""")
    check(page, f"{tag}: a very large text file opens as plain text, not as a table of every line (R156)", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        const it = shown.find(i => i.name === 'big.txt'); viewCode(it); {WAIT}{WAIT}
        const d = {top}; if (!d) return 'no viewer';
        const plain = !!d.querySelector('pre.log') && !d.querySelector('table.code') && /too large to colour/.test(d.querySelector('.dh').textContent) && d.querySelectorAll('*').length < 200;
        d.close(); {WAIT} return plain;""")
    check(page, f"{tag}: Quick Open numbers its searches within one session (R157)", rf"""
        const home = folders[0].path; await go(home); {WAIT} window.__calls.length = 0;
        quickOpen(); {WAIT}
        const q = {top}.querySelector('input');
        for (const t of ['re', 'rep', 'repo']) {{ q.value = t; q.dispatchEvent(new Event('input')); await new Promise(r => setTimeout(r, 450)); }}
        {top}.close(); {WAIT}
        const s = window.__calls.filter(c => c[0] === 'search');
        const n = s.map(c => +c[3]); return (s.length === 3 && new Set(s.map(c => c[2])).size === 1 && /^[0-9a-f]{{16}}$/.test(s[0][2]) && n[0] < n[1] && n[1] < n[2]) || s;""")
    check(page, f"{tag}: a thumbnail the server turned away is asked for again (R159)", rf"""
        const home = folders[0].path; prefs.thumbs = true; prefs.view = 'icon'; await go(home + '/Pictures'); {WAIT}
        const img = document.querySelector('#view .ic img'); if (!img) return 'no thumbnail image';
        await new Promise(r => setTimeout(r, 1700));
        const asked = /&r=1$/.test(img.src) || !img.isConnected;     // the file:// page cannot load it, so it errors: it must retry, then give up
        return asked || img.src;""")
    check(page, f"{tag}: a batch shows how far it is, can be stopped, and several run at once (R160)", rf"""
        let running = 0, peak = 0;
        const p = runBatch('Testing', Array.from({{length: 16}}, (x, i) => i), async n => {{ running++; peak = Math.max(peak, running); await new Promise(r => setTimeout(r, 600)); running--; }}, 4);
        await new Promise(r => setTimeout(r, 1000));
        const bar = document.querySelector('#opbar'), text = document.querySelector('#op-t').textContent;
        const shown = !bar.hidden && /^Testing \d+ of 16/.test(text);
        document.querySelector('#op-x').click();
        const op = await p;
        return (shown && peak === 4 && op.cancelled && op.done < 16 && bar.hidden && !OP.run) || [shown, text, peak, op.done, bar.hidden];""")
    check(page, f"{tag}: a folder sorted by the date taken is shown at once and put in order afterwards (R142)", rf"""
        const home = folders[0].path; const was = prefs.sort; prefs.sort = 'capture'; window.__slowCapture = 900;
        const t0 = performance.now(); await go(home + '/Pictures'); const quick = performance.now() - t0 < 500;
        const first = shown.map(i => i.name).join();
        await new Promise(r => setTimeout(r, 1300));
        const later = shown.map(i => i.name).join();
        window.__slowCapture = 0; prefs.sort = was; savePrefs(); await go(home);
        return (quick && first !== later && later.startsWith('sea.jpg')) || [quick, first, later];""")
    check(page, f"{tag}: a video that is still being converted is waited for, and played when it is ready (R149)", rf"""
        const home = folders[0].path, vid = {{name: 'clip.mov', path: home + '/Live/clip.mov', media: 'video', size: 5, mtime: 1}};
        window.__raw202 = 1; const seen = [];
        const wf = window.fetch; window.fetch = (u, o) => {{ if (/\/api\/raw/.test(String(u)) && o && o.headers && o.headers.Range) seen.push(1); return wf(u, o); }};
        showFile(vid, playMedia); {WAIT}
        const el = {top}.querySelector('video'); el.dispatchEvent(new Event('error'));
        await new Promise(r => setTimeout(r, 3600));
        window.fetch = wf; const reloaded = /&t=\d+$/.test(el.src); {top}.close(); {WAIT}
        return (seen.length >= 2 && reloaded) || [seen.length, el.src];""")
    if tag == "mobile":
        check(page, f"{tag}: buttons and rows are at least 44px on a phone (R155)", rf"""
            await go(folders[0].path); {WAIT}
            const bad = [], big = (name, el) => {{ if (!el) {{ bad.push(name + ' missing'); return; }} const r = el.getBoundingClientRect(); if (r.height < 43.5 || (name === 'toolbar' && r.width < 43.5)) bad.push(name + ' ' + Math.round(r.width) + 'x' + Math.round(r.height)); }};
            big('toolbar', document.querySelector('#b-up')); big('menu', document.querySelector('#menubar button'));
            toggleSide(); {WAIT} big('side', document.querySelector('#sidelist .si')); toggleSide();
            findFiles(); {WAIT} big('dialog button', {top}.querySelector('.df .btn')); {top}.close(); {WAIT}
            return bad.length ? bad : true;""")


def phase15(page, tag):
    """Loading indicators: the bar under the toolbar, the status-bar task, spinner and Stop in dialogs (R164-R166). Mock only."""
    if not MOCKED:
        return
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    check(page, f"{tag}: a wait over 300 ms moves a bar under the toolbar, a quick answer does not (R164)", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        const bar = document.querySelector('#busybar'), sleep2 = ms => new Promise(r => setTimeout(r, ms));
        window.__slow = 120; let flickered = false; const mo = setInterval(() => {{ if (!bar.hidden) flickered = true; }}, 20);
        await api('GET', '/api/recent', {{params: {{hours: 1}}}}); await sleep2(400); clearInterval(mo);
        window.__slow = 1100; const p = api('GET', '/api/recent', {{params: {{hours: 1}}}});
        await sleep2(150); const early = bar.hidden; await sleep2(450); const mid = !bar.hidden && document.body.getAttribute('aria-busy') === 'true';
        await p; await sleep2(100); const after = bar.hidden && !document.body.hasAttribute('aria-busy');
        window.__slow = 0;
        return (!flickered && early && mid && after) || [flickered, early, mid, after];""")
    check(page, f"{tag}: Find Files shows a spinner and Stop while it looks, and Stop ends it quietly (R166)", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        findFiles(); {WAIT}
        const d = {top}, q = d.querySelector('input[type=text]'); q.value = 'report';
        const find = [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Find'), folder = [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Show as Folder');
        window.__slow = 3000; find.click(); await new Promise(r => setTimeout(r, 500));
        const row = d.querySelector('.waitrow'); if (!row || !row.querySelector('.spin') || !/Searching/.test(row.textContent)) return 'no spinner row';
        const off = find.disabled && folder.disabled;
        row.querySelector('.btn').click(); await new Promise(r => setTimeout(r, 300));
        const stopped = /Stopped\./.test(d.textContent) && !d.querySelector('.waitrow') && !find.disabled && !folder.disabled;
        const quiet = getComputedStyle(document.querySelector('#toast')).display === 'none' || !document.querySelector('#toast').classList.contains('err');
        window.__slow = 0; find.click(); await new Promise(r => setTimeout(r, 600));
        const found = /found/.test(d.textContent); d.close(); {WAIT}
        return (off && stopped && quiet && found) || [off, stopped, quiet, found];""")
    check(page, f"{tag}: Find by Date and Recent show the wait, with Stop (R165, R166)", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        findByDate(); {WAIT}
        const d = {top}; window.__slow = 3000;
        [...d.querySelectorAll('.df .btn')].find(b => b.textContent === 'Find').click(); await new Promise(r => setTimeout(r, 500));
        const row = d.querySelector('.waitrow'), text = row && row.textContent; if (!row || !row.querySelector('.spin')) return 'no spinner';
        row.querySelector('.btn').click(); await new Promise(r => setTimeout(r, 300));
        const stopped = /Stopped\./.test(d.textContent) && tab().path === home; d.close(); {WAIT}
        const p = recentFiles('mtime'); await new Promise(r => setTimeout(r, 600));
        const chip = document.querySelector('#st-busy'), shown = !chip.hidden && chip.querySelector('.spin') && /recently modified/.test(chip.textContent);
        chip.querySelector('.btn').click(); await p.catch(() => {{}}); await new Promise(r => setTimeout(r, 200));
        const cleared = chip.hidden && !tab().path.startsWith('search:');
        window.__slow = 0;
        return (/Reading the dates/.test(text) && stopped && shown && cleared) || [text, stopped, shown, cleared];""")
    check(page, f"{tag}: Contents by Size shows a spinner with Stop until the sizes are in (R166)", rf"""
        const home = folders[0].path; await go(home); {WAIT} window.__slow = 1200;
        folderSizes(home); await new Promise(r => setTimeout(r, 500));
        const d = {top}, row = d.querySelector('.waitrow'), spinning = !!(row && row.querySelector('.spin') && row.querySelector('.btn'));
        await new Promise(r => setTimeout(r, 1300));
        const done = !d.querySelector('.waitrow') && d.querySelectorAll('.row2').length > 0; window.__slow = 0; d.close(); {WAIT}
        return (spinning && done) || [spinning, done];""")


def phase16(page, tag):
    """Tapping outside a preview or an info window closes it (R167). Mock only."""
    if not MOCKED:
        return
    top = "[...document.querySelectorAll('dialog[open]')].pop()"
    check(page, f"{tag}: tapping outside a preview closes it, tapping inside or dragging out of it does not (R167)", rf"""
        const home = folders[0].path; await go(home + '/Pictures'); {WAIT}
        const tapOutside = d => {{ d.dispatchEvent(new PointerEvent('pointerdown', {{bubbles: true, clientX: -5, clientY: -5}})); d.dispatchEvent(new MouseEvent('click', {{bubbles: true, clientX: -5, clientY: -5}})); }};
        const it = shown.find(i => i.name === 'forest.jpg'); pick(it); openItem(it); {WAIT}
        let d = {top}; if (!d) return 'no viewer';
        const inner = d.querySelector('.db'); inner.dispatchEvent(new PointerEvent('pointerdown', {{bubbles: true, clientX: 50, clientY: 50}})); inner.dispatchEvent(new MouseEvent('click', {{bubbles: true, clientX: 50, clientY: 50}})); {WAIT}
        const stays = !!{top};
        // pressed inside, released outside (dragging a selection out): click lands on the dialog element, but the press did not start there
        inner.dispatchEvent(new PointerEvent('pointerdown', {{bubbles: true, clientX: 50, clientY: 50}})); d.dispatchEvent(new MouseEvent('click', {{bubbles: true, clientX: -5, clientY: -5}})); {WAIT}
        const dragged = !!{top};
        tapOutside(d); {WAIT}
        const closed = !document.querySelector('dialog[open]');
        return (stays && dragged && closed) || [stays, dragged, closed];""")
    check(page, f"{tag}: the editor still asks before it is closed from outside, and forms are left alone (R167)", rf"""
        const home = folders[0].path; await go(home); {WAIT}
        const tapOutside = d => {{ d.dispatchEvent(new PointerEvent('pointerdown', {{bubbles: true, clientX: -5, clientY: -5}})); d.dispatchEvent(new MouseEvent('click', {{bubbles: true, clientX: -5, clientY: -5}})); }};
        editText(shown.find(i => i.name === 'notes.txt')); {WAIT}{WAIT}
        const ed = document.querySelector('#ed'); ed.querySelector('textarea').value += ' changed';
        tapOutside(ed); {WAIT}
        const q = {top}; const asked = !!q && q !== ed && /Unsaved changes/.test(q.querySelector('.dh').textContent);
        [...q.querySelectorAll('.btn')].find(b => b.textContent === 'Cancel').click(); {WAIT}
        const kept = document.body.contains(ed) && ed.open;
        tapOutside(ed); {WAIT}
        [...{top}.querySelectorAll('.btn')].find(b => b.textContent === 'Discard').click(); {WAIT}
        const closed = !document.querySelector('dialog[open]');
        findFiles(); {WAIT}
        const f = {top}; tapOutside(f); {WAIT}
        const formStays = !!document.querySelector('dialog[open]') && /Find Files/.test({top}.querySelector('.dh').textContent); {top}.close(); {WAIT}
        properties([shown.find(i => i.name === 'notes.txt')]); {WAIT}{WAIT}
        const p = {top}; tapOutside(p); {WAIT}
        const propsClosed = !document.querySelector('dialog[open]');
        return (asked && kept && closed && formStays && propsClosed) || [asked, kept, closed, formStays, propsClosed];""")


page = Page()
try:
    for tag, (w, h, mobile) in {"desktop": (1280, 800, False), "mobile": (390, 844, True)}.items():
        page.size(w, h, mobile)
        page.open(URL)
        scenario(page, tag)
        phase8(page, tag)
        phase9(page, tag)
        phase10(page, tag)
        phase11(page, tag)
        phase13(page, tag)
        phase14(page, tag)
        phase15(page, tag)
        phase16(page, tag)
        root = page.js("folders[0].path")
        page.open(URL + "?path=" + urllib.parse.quote(root + "/Pictures") + "&file=" + urllib.parse.quote(root + "/Pictures/sea.jpg"))
        check(page, f"{tag}: a file link opens the folder and the file's viewer", f"{WAIT} const d = document.querySelector('dialog[open]'); const ok = tab().path === folders[0].path + '/Pictures' && d && d.querySelector('.dh span').textContent.startsWith('sea.jpg'); if (d) d.close(); {WAIT} return ok || tab().path;")
        page.open(URL + "?path=" + urllib.parse.quote(root) + "&select=notes.txt")
        check(page, f"{tag}: select= highlights without opening", "return (!document.querySelector('dialog[open]') && [...tab().sel].join() === folders[0].path + '/notes.txt') || [...tab().sel];")
        page.open(URL + "#" + urllib.parse.quote(root + "/Documents"))
        check(page, f"{tag}: an old #/folder link still opens that folder", "return (tab().path === folders[0].path + '/Documents' && !location.hash) || location.href;")
        page.open(URL + "?path=/nowhere&file=/nowhere/x.txt")
        check(page, f"{tag}: a foreign link opens the normal start", "return !document.querySelector('dialog[open]') && tab().path !== '/nowhere' || tab().path;")
        page.open(URL)
        check(page, f"{tag}: R451 eye button is visible, in the toolbar, and toggles Show Hidden with its pressed state",
              f"const b = document.querySelector('#b-hidden'); const r = b.getBoundingClientRect(); if (!(r.width > 0 && r.right <= innerWidth)) return 'not visible ' + r.right; const was = prefs.hidden; b.click(); {WAIT} const flipped = prefs.hidden === !was && b.getAttribute('aria-pressed') === String(!was) && b.classList.contains('on') === !was; b.click(); {WAIT} return (flipped && prefs.hidden === was && b.getAttribute('aria-pressed') === String(was)) || 'flipped=' + flipped;")
        phase17(page, tag, mobile)
        phase18(page, tag)
        phase19(page, tag)
        phase20(page, tag)
        phase21(page, tag)
        if mobile:
            check(page, "mobile: side pane is a drawer", f"const s = document.querySelector('#side'); if (getComputedStyle(s).visibility !== 'hidden') return 'visible by default'; toggleSide(); {WAIT} const ok = getComputedStyle(s).visibility !== 'hidden' && s.getBoundingClientRect().width < innerWidth; return ok;")
            page.shot("mobile-7-drawer")
        else:
            check(page, "desktop: side pane shows places and trash", "const t = [...document.querySelectorAll('#sidelist .si')].map(e => e.textContent); return t.includes('Trash Can') && t.includes('Logs') || t;")
            check(page, "desktop: directory tree expands", f"setSideMode('tree'); document.querySelector('#sidelist .tw').click(); {WAIT} const t = [...document.querySelectorAll('#sidelist .si')].map(e => e.textContent); setSideMode('places'); return t.some(x => x.includes('Documents')) || t;")
finally:
    # The mock serves JSON only, so thumbnail <img> and preview <iframe> loads fail by design there.
    errors = [e for e in page.errors if not (MOCKED and any(x in e for x in ('/api/thumb', '/api/md-preview', '/api/odf-preview', '/api/anydoc-preview', '/api/raw', '/manifest.json')))]
    page.close()
for e in errors:
    print("PAGE ERROR", e)
print(f"\n{len(failures)} failed checks, {len(errors)} page errors; screenshots in {OUT}")
sys.exit(1 if failures or errors else 0)
