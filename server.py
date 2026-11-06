#!/usr/bin/env python3
# summary: PCManFM-Web backend — Flask file-manager API over an allowlist of folders (read/write/delete each); run via gunicorn or `python server.py` for dev.
"""PCManFM-Web backend.

Endpoints follow a simple REST shape (/api/list, /api/move, ...) so the
two apps stay interchangeable for a client, but this is an independent
implementation with no external dependency.
"""
import codecs
import datetime
import errno
import fcntl
import fnmatch
import functools
import hashlib
import hmac
import io
import ipaddress
import json
import mimetypes
import os
import re
import secrets
import shutil
import signal
import sqlite3
import stat as stat_mod
import subprocess
import tarfile
import tempfile
import threading
import time
import uuid
import zipfile
import zlib
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import quote, unquote, urlsplit

from flask import Flask, Request, Response, abort, g, jsonify, redirect, request, send_file, stream_with_context
from werkzeug.exceptions import HTTPException

VERSION = "0.21.0"
BASE_DIR = Path(__file__).resolve().parent


def _env_path(name, default):
    return Path(os.environ.get(name, default))


def _env_int(name, default):
    return int(os.environ.get(name, str(default)))


CONFIG_PATH = _env_path("PCMANFM_CONFIG", BASE_DIR / "config" / "folders.json")
STATE_DIR = _env_path("PCMANFM_STATE", BASE_DIR / "state")
MAX_LIST_ENTRIES = _env_int("PCMANFM_MAX_LIST_ENTRIES", 5000)
MAX_PREVIEW_BYTES = _env_int("PCMANFM_MAX_PREVIEW_BYTES", 2 * 1024 * 1024)
MAX_WRITE_BYTES = _env_int("PCMANFM_MAX_WRITE_BYTES", 8 * 1024 * 1024)
WEBMACDOWN_PORT = _env_int("PCMANFM_WEBMACDOWN_PORT", 9561)
# One file of 100 GB: a phone video or a model file. A host with a small disk can lower it.
MAX_UPLOAD_MB = _env_int("PCMANFM_MAX_UPLOAD_MB", 102400)
MAX_WALK_ENTRIES = _env_int("PCMANFM_MAX_WALK_ENTRIES", 50000)
MAX_WALK_SECONDS = float(os.environ.get("PCMANFM_MAX_WALK_SECONDS", "8"))
MAX_RESULTS = _env_int("PCMANFM_MAX_RESULTS", 500)
# Folders a search, Recent or Find by Date never descends into, though they
# stay browsable: absolute paths, or bare folder names matched anywhere.
SCAN_EXCLUDE = tuple(x.strip().rstrip("/") or "/" for x in os.environ.get("PCMANFM_SCAN_EXCLUDE", "").split(",") if x.strip())
SCAN_EXCLUDE_PATHS = frozenset(x for x in SCAN_EXCLUDE if x.startswith("/"))
SCAN_EXCLUDE_NAMES = frozenset(x.lower() for x in SCAN_EXCLUDE if "/" not in x)
# What tools rebuild on their own. They hide with the dot files, are left out
# of scans, and junk cleanup never touches them. Only ever as folders: a file
# called node_modules is somebody's file.
BUILD_ARTIFACT_DIRS = frozenset({"__pycache__", "node_modules", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox", ".ipynb_checkpoints"})
# A 7.9 GB folder failed at a 2 GB cap, so the default is 12 GB.
MAX_ZIP_MB = _env_int("PCMANFM_MAX_ZIP_MB", 12288)
MAX_ARCHIVE_ENTRIES = _env_int("PCMANFM_MAX_ARCHIVE_ENTRIES", 100000)
MAX_ARCHIVE_LIST = _env_int("PCMANFM_MAX_ARCHIVE_LIST", 2000)
ARCHIVE_LIST_SECONDS = 15
MAX_EXTRACT_BYTES = _env_int("PCMANFM_MAX_EXTRACT_MB", 4096) * 1024 * 1024
THUMB_WORKERS = _env_int("PCMANFM_THUMB_WORKERS", 2)
FOLDERS_TTL = 1.0
MAX_ODF_BYTES = _env_int("PCMANFM_MAX_ODF_MB", 200) * 1024 * 1024
MAX_TRANSCODE_BYTES = _env_int("PCMANFM_MAX_TRANSCODE_MB", 500) * 1024 * 1024
ODF_TIMEOUT = _env_int("PCMANFM_ODF_TIMEOUT", 90)
VIDEO_TIMEOUT = _env_int("PCMANFM_VIDEO_TIMEOUT", 300)
UNAR_TIMEOUT = _env_int("PCMANFM_UNAR_TIMEOUT", 600)
CONVERT_WORKERS = _env_int("PCMANFM_CONVERT_WORKERS", 2)
DROP2VAULT_URL = os.environ.get("PCMANFM_DROP2VAULT_URL", "").rstrip("/")
DROP2VAULT_TIMEOUT = float(os.environ.get("PCMANFM_DROP2VAULT_TIMEOUT", "120"))
ENC_SUFFIX = ".crypt.tar"
AGE_SUFFIX = ".tar.age"           # R464: local fallback, an age passphrase file wrapping a tar
MAX_AGE_MB = _env_int("PCMANFM_MAX_AGE_MB", 256)    # pyrage works on bytes in memory, so this is lower than MAX_ENCRYPT_MB
MIN_PASSPHRASE = 8
try:
    import pyrage.passphrase as _age
except ImportError:
    _age = None
MAX_ENCRYPT_MB = _env_int("PCMANFM_MAX_ENCRYPT_MB", 512)

try:
    import pillow_heif
    pillow_heif.register_heif_opener()
    HEIC_OK = True
except ImportError:
    HEIC_OK = False
MAX_SEARCH_FILE_BYTES = _env_int("PCMANFM_MAX_SEARCH_FILE_BYTES", 4 * 1024 * 1024)
# Colouring a 1.6 MB source file took 9 s and answered 8 MB; rendering a 1.4 MB Markdown file took 8 s. Beyond these
# sizes a file is shown as plain text.
HIGHLIGHT_MAX_BYTES = _env_int("PCMANFM_HIGHLIGHT_MAX_KB", 256) * 1024
RENDER_MAX_BYTES = _env_int("PCMANFM_RENDER_MAX_KB", 512) * 1024
TRASH_DIR_NAME = ".pcmanfm-web-trash"
TRASH_RETENTION_DAYS = float(os.environ.get("PCMANFM_TRASH_DAYS", "30"))

# Secrets a coarse allowlist entry (e.g. the whole home folder) would otherwise
# expose. Matched case-insensitively against every path component.
DEFAULT_DENY_GLOBS = (
    # credential folders
    ".ssh", ".gnupg", ".aws", ".kube", ".docker", "keyrings", "vaultwarden", "cloudflared", ".vnc", ".xauthority",
    # env and config secrets
    ".env", ".env.*", "*.env", ".netrc", ".pgpass", ".my.cnf", ".htpasswd", ".git-credentials", ".npmrc", ".pypirc",
    "credentials", "credentials.*", ".credentials.json", "auth.json", "secrets.json", "secrets.yml", "secrets.yaml",
    "users_database.yml", "rclone.conf", "*.ovpn", "*.token", "kuma.db*",
    # keys
    "id_rsa*", "id_dsa*", "id_ecdsa*", "id_ed25519*", "*.pem", "*.key", "*.p12", "*.pfx", "*.jks", "*.keystore", "*.kdbx",
    # shell and tool histories
    "*_history", ".lesshst", ".viminfo", ".claude.json",
    # tool and browser secret stores that match no pattern above
    "hosts.yml", "cookies", "cookies.sqlite", "login data", "login data-journal", "web data", "logins.json", "key3.db", "key4.db", "cert9.db",
    # app configuration that carries its secrets inline
    "app.ini", "config.php", "wp-config.php", "configuration.yml",
)
_deny_env = os.environ.get("PCMANFM_DENY_GLOBS")
if _deny_env is None or (_deny_env.strip() == "" and os.environ.get("PCMANFM_DENY_DISABLED") != "1"):
    # A blank variable alone must not switch the denylist off: that takes two
    # deliberate signals, not one a templating bug can produce.
    DENY_GLOBS = DEFAULT_DENY_GLOBS
else:
    DENY_GLOBS = tuple(g.strip().lower() for g in _deny_env.split(",") if g.strip())

SPOOL_MEMORY = 1024 * 1024


class SpoolFile:
    """An uploaded file as it arrives: in memory up to SPOOL_MEMORY, then in a named file in the state folder. The name
    is what lets the upload handler *move* the finished file into place when the folder is on the same disk, instead of
    copying every byte a second time."""

    def __init__(self, directory, limit=None):
        self._f, self._dir, self._limit = io.BytesIO(), directory, SPOOL_MEMORY if limit is None else limit
        self.path, self.moved = None, False

    def write(self, data):
        if self.path is None and self._f.tell() + len(data) > self._limit:
            held = self._f.getvalue()
            fd, name = tempfile.mkstemp(prefix="up-", dir=self._dir)
            self._f = os.fdopen(fd, "w+b")
            self._f.write(held)
            self.path = Path(name)
        return self._f.write(data)

    def close(self):
        self._f.close()
        if self.path is not None and not self.moved:
            self.path.unlink(missing_ok=True)

    def __getattr__(self, name):
        return getattr(self._f, name)


class SpoolRequest(Request):
    """Uploads larger than 1 MB spool to the state folder (real disk) instead
    of /tmp, which is a small RAM-backed tmpfs in the container: a file bigger
    than that tmpfs failed with "No space left on device"."""

    def _get_file_stream(self, total_content_length, content_type, filename=None, content_length=None):
        return SpoolFile(_spool_dir())


# Long requests (checksum, duplicates, archives, copies, encryption) each hold a server thread for minutes. Only this many
# run at once in a worker; another waits a moment and is then told to try again, so browsing always has threads left.
HEAVY_JOBS = _env_int("PCMANFM_HEAVY_JOBS", 3)
HEAVY_WAIT_SECONDS = float(os.environ.get("PCMANFM_HEAVY_WAIT_SECONDS", "2"))
_heavy_gate = threading.BoundedSemaphore(HEAVY_JOBS)


def _heavy_acquire():
    if not _heavy_gate.acquire(timeout=HEAVY_WAIT_SECONDS):
        busy = jsonify(error="busy with other long jobs, try again in a moment")
        busy.status_code = 503
        busy.headers["Retry-After"] = "5"
        abort(busy)


def heavy(fn):
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        _heavy_acquire()
        try:
            return fn(*args, **kwargs)
        finally:
            _heavy_gate.release()
    return wrapper


def _lock_busy(path):
    """True when another process holds this lock right now (looked at, not waited for)."""
    try:
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        with open(path, "a+") as fh:
            try:
                fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
    except OSError:
        pass
    return False


class _file_lock:
    """An exclusive lock on a file, shared by the worker processes (and threads) of the app: one of them does a slow job
    (a conversion, reading the capture dates of a folder) and the others wait for its result instead of repeating it."""

    def __init__(self, path):
        self.path = Path(path)

    def __enter__(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.fh = open(self.path, "a+")
        fcntl.flock(self.fh, fcntl.LOCK_EX)
        return self

    def __exit__(self, *exc):
        try:
            fcntl.flock(self.fh, fcntl.LOCK_UN)
        finally:
            self.fh.close()


def _lock_path(name):
    return STATE_DIR / "locks" / (name + ".lock")


def _spool_dir():
    spool = STATE_DIR / "upload-tmp"
    spool.mkdir(parents=True, exist_ok=True)
    return spool


app = Flask(__name__, static_folder=None)
app.request_class = SpoolRequest
app.config["MAX_CONTENT_LENGTH"] = MAX_UPLOAD_MB * 1024 * 1024


# ---------------------------------------------------------------- allowlist

@dataclass(frozen=True)
class Entry:
    path: Path
    label: str
    read: bool
    write: bool
    delete: bool
    move: bool = False   # R452: may items leave this folder (Move, Cut, drag) without being deletable here

    def to_dict(self):
        return {"path": str(self.path), "label": self.label, "read": self.read,
                "write": self.write, "delete": self.delete, "move": self.move}


_folders_cache = (None, ())
_folders_checked = 0.0


def get_folders():
    """The allowlist, re-read only when the config file changes.

    The file is stat'ed at most once per FOLDERS_TTL: this runs for every
    entry of a search or usage walk, and one stat per walked file doubled
    the cost of the walk.
    """
    global _folders_cache, _folders_checked
    now = time.monotonic()
    if _folders_cache[0] is not None and now - _folders_checked < FOLDERS_TTL:
        return _folders_cache[1]
    _folders_checked = now
    try:
        mtime = CONFIG_PATH.stat().st_mtime_ns
    except OSError:
        return ()
    if _folders_cache[0] != mtime:
        try:
            raw = json.loads(CONFIG_PATH.read_text())
            entries = []
            for item in raw:
                p = Path(item["path"])
                if not p.is_absolute():
                    continue
                # "move" defaults to "delete": where things can be deleted they can always be moved out.
                entries.append(Entry(p.resolve(), str(item.get("label") or p.name),
                                     bool(item.get("read")), bool(item.get("write")),
                                     bool(item.get("delete")), bool(item.get("move", item.get("delete")))))
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            # A config caught half-written (or a typo) must not take every request down: keep the last good allowlist,
            # and with none yet, grant nothing.
            app.logger.error("folders.json is unreadable; keeping the previous allowlist")
            return _folders_cache[1]
        _folders_cache = (mtime, tuple(entries))
    return _folders_cache[1]


_entry_index = (None, ())


def _entries_by_depth():
    """(path text, path text + "/", entry), deepest first. Matching on text:
    this runs for every folder of a whole-home scan, where comparing Path
    objects through `.parents` took most of the scan's time."""
    global _entry_index
    folders = get_folders()
    if _entry_index[0] is not folders:
        rows = sorted(folders, key=lambda e: -len(e.path.parts))
        _entry_index = (folders, tuple((str(e.path), str(e.path).rstrip("/") + "/", e) for e in rows))
    return _entry_index[1]


def match_entry(resolved):
    """Deepest allowlist entry containing `resolved`: its permissions win."""
    text = str(resolved)
    for exact, prefix, e in _entries_by_depth():
        if text == exact or text.startswith(prefix):
            return e
    return None


def outermost_root(resolved):
    text = str(resolved)
    for exact, prefix, e in reversed(_entries_by_depth()):
        if text == exact or text.startswith(prefix):
            return e
    return None


# One compiled alternation instead of a fnmatch call per glob: this check runs
# for every entry of every listing and walk, and was 40% of a large listing.
_deny_re = re.compile("|".join(fnmatch.translate(g) for g in DENY_GLOBS)) if DENY_GLOBS else None


def denied_name(name):
    return _deny_re is not None and _deny_re.match(name.lower()) is not None


def hidden_from_walk(name):
    return name == TRASH_DIR_NAME or denied_name(name)


def path_allowed(resolved, perm="read"):
    """Non-aborting form of resolve()'s checks, for an already-resolved path."""
    entry = match_entry(resolved)
    if entry is None or not getattr(entry, perm):
        return False
    rel = resolved.relative_to(outermost_root(resolved).path).parts
    return TRASH_DIR_NAME not in rel and not any(denied_name(part) for part in rel)


def resolve(raw, perm, link=False):
    """Map a client path to a real path inside the allowlist, or abort.

    link=True resolves only the parent, so the operation targets a symlink
    itself (delete/rename/move) instead of whatever it points at.
    """
    if not isinstance(raw, str) or not raw or "\x00" in raw:
        abort(400, "missing or invalid path")
    p = Path(raw)
    if not p.is_absolute():
        abort(400, "path must be absolute")
    try:
        if link:
            if p.name in ("", ".", ".."):
                abort(400, "invalid path")
            resolved = p.parent.resolve() / p.name
        else:
            resolved = p.resolve()
    except (OSError, RuntimeError):
        abort(400, "unresolvable path")
    entry = match_entry(resolved)
    if entry is None:
        abort(403, "outside the allowed folders")
    rel = resolved.relative_to(outermost_root(resolved).path).parts
    if TRASH_DIR_NAME in rel:
        abort(403, "the trash folder is not directly accessible")
    if any(denied_name(part) for part in rel):
        abort(403, "this path is blocked by the denylist")
    if not getattr(entry, perm):
        abort(403, f"{perm} is not permitted here")
    return resolved, entry


def is_root(resolved):
    return any(resolved == e.path for e in get_folders())


def require_tree_perm(resolved, perm):
    """A folder operation must also be allowed by every nested allowlist entry."""
    for e in get_folders():
        if resolved in e.path.parents and not getattr(e, perm):
            abort(403, f"{perm} is not permitted on nested folder {e.label}")


def refuse_if_holds_entry(resolved):
    """Renaming or moving a folder would silently detach any allowlist entry inside it."""
    for e in get_folders():
        if resolved in e.path.parents:
            abort(409, f"this folder contains the allowlisted folder {e.label} and cannot be renamed or moved")


def require_target_writable(target):
    """`target` (parent already resolved) is about to come into existence by
    a create, rename, move, copy, upload, extract or restore. The deepest
    entry covering that very path must grant write, and so must every entry
    beneath it. Without this a read-only entry that does not exist on disk
    yet (a shell rc file, a folder root runs scripts from) could be created
    from its writable parent, or arrive inside a folder moved into place."""
    entry = match_entry(target)
    if entry is None or not entry.write:
        abort(403, "write is not permitted here")
    require_tree_perm(target, "write")


def require_writable_parent(target, seen=None):
    """`target` is about to be created, possibly with missing parent folders.
    Its nearest existing ancestor must resolve inside the allowlist with write
    permission, so a symlinked folder or a read-only nested entry on the way
    cannot be written through."""
    require_target_writable(target)
    anc = target.parent
    while not anc.exists():
        anc = anc.parent
    if seen is not None:
        if anc in seen:
            return
        seen.add(anc)
    resolved, _ = resolve(str(anc), "write")
    if not resolved.is_dir():
        abort(400, "a parent of the destination is not a folder")


def valid_name(name):
    if (not isinstance(name, str) or not name or name in (".", "..") or "/" in name
            or any(ord(c) < 32 or ord(c) == 127 for c in name) or len(name.encode()) > 255):
        abort(400, "invalid name")
    if name == TRASH_DIR_NAME or denied_name(name):
        abort(403, "this name is blocked")
    return name


def body_json():
    data = request.get_json(silent=True)
    if not isinstance(data, dict):
        abort(400, "expected a JSON object body")
    return data


# ------------------------------------------------------------------ plumbing

@app.errorhandler(HTTPException)
def http_error(e):
    return jsonify(error=e.description), e.code


@app.errorhandler(OSError)
def os_error(e):
    code = 404 if isinstance(e, FileNotFoundError) else 403 if isinstance(e, PermissionError) else 500
    # A folder the container's user cannot read is the machine's rule, not somebody probing the allowlist:
    # it must not count towards a fail2ban ban (ten clicks in a folder like that would ban the device).
    g.oserror = True
    return jsonify(error=e.strerror or str(e)), code


@app.errorhandler(Exception)
def unexpected_error(e):
    app.logger.exception("unhandled error on %s %s", request.method, request.path)
    return jsonify(error="the server could not do that; the reason is in its log"), 500


# ------------------------------------------------------- refused requests
#
# The login is the reverse proxy's, so the failure worth watching here is a
# signed-in client asking for what it may not have. Every 403 is written as
# one JSON line, for a fail2ban jail to count.

MAX_LOG_BYTES = _env_int("PCMANFM_MAX_LOG_MB", 16) * 1024 * 1024
_log_lock = threading.Lock()


def deny_log_path():
    return Path(os.environ.get("PCMANFM_DENY_LOG") or STATE_DIR / "logs" / "denied.log")


def _is_private(addr):
    try:
        ip = ipaddress.ip_address(addr)
        return ip.is_private or ip.is_loopback
    except ValueError:
        return False


def client_ip():
    """The address to log and ban. A forwarding header is believed only when
    the direct peer is our own proxy (private or loopback), and then only its
    LAST hop: that is the one the proxy itself added, the earlier ones are
    whatever the caller sent."""
    remote = request.remote_addr or "unknown"
    if _is_private(remote):
        # No Cloudflare sits in front of this app and Caddy passes a CF-Connecting-IP header through
        # untouched, so it is whatever the caller wrote: only the proxy's own X-Forwarded-For hop counts.
        hops = [h.strip() for h in request.headers.get("X-Forwarded-For", "").split(",") if h.strip()]
        if hops:
            return hops[-1]
    return remote


def _refused_path():
    for source in (request.args, request.form):
        for key in ("path", "src", "dest_dir"):
            if source.get(key):
                return source.get(key)
    body = request.get_json(silent=True) if request.is_json else None
    if isinstance(body, dict):
        for key in ("path", "src", "dest_dir", "dest"):
            if isinstance(body.get(key), str) and body[key]:
                return body[key]
    return ""


def log_refusal(status):
    """One line per refused request. `action` is "csrf" or "host" for the two
    guards, whose refusals say nothing about the person at that address (a
    forged request runs in the victim's own browser), so the jail ignores them."""
    line = json.dumps({"ts": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "ip": client_ip(),
                       "user": request.headers.get("Remote-User", "-"),
                       "action": getattr(g, "refusal", None) or request.path.rsplit("/", 1)[-1] or "page",
                       "method": request.method, "path": _refused_path()[:500], "status": status})
    path = deny_log_path()
    try:
        with _log_lock:
            path.parent.mkdir(parents=True, exist_ok=True)
            if path.exists() and path.stat().st_size > MAX_LOG_BYTES:
                os.replace(path, path.with_name(path.name + ".1"))      # one older generation is kept
            with open(path, "a", encoding="utf-8") as fh:
                fh.write(line + "\n")
    except OSError:
        pass        # a log that cannot be written must not turn a refusal into an error


def _allowed_hosts():
    extra = os.environ.get("PCMANFM_ALLOWED_HOSTS", "")
    return {"127.0.0.1", "localhost", "::1"} | {x.strip().lower() for x in extra.split(",") if x.strip()}


@app.before_request
def host_guard():
    """Refuse unknown Host headers: with no app-level login, a DNS-rebinding
    page could otherwise read files through the visitor's own browser."""
    host = request.host.rsplit(":", 1)[0] if not request.host.endswith("]") else request.host
    if host.strip("[]").lower() not in _allowed_hosts():
        g.refusal = "host"
        abort(403, "unknown host: add it to PCMANFM_ALLOWED_HOSTS")


@app.before_request
def csrf_guard():
    """Auth is the reverse proxy's session cookie, so a cross-site page must
    not be able to trigger a mutation with it."""
    if request.method in ("GET", "HEAD", "OPTIONS"):
        return
    site = request.headers.get("Sec-Fetch-Site")
    if site is not None and site not in ("same-origin", "none"):
        g.refusal = "csrf"
        abort(403, "cross-site request refused")
    origin = request.headers.get("Origin")
    if origin and urlsplit(origin).netloc != request.host:
        g.refusal = "csrf"
        abort(403, "cross-origin request refused")


@app.after_request
def note_refusal(resp):
    if resp.status_code == 403 and not getattr(g, "oserror", False):
        log_refusal(403)
    return resp


@app.after_request
def security_headers(resp):
    resp.headers.setdefault("X-Content-Type-Options", "nosniff")
    resp.headers.setdefault("Referrer-Policy", "same-origin")
    if request.path.startswith("/api/"):
        resp.headers.setdefault("Cache-Control", "no-store")
    return resp


MEDIA_EXT = {
    "image": "jpg jpeg png gif webp bmp svg ico tif tiff heic heif avif",
    "document": "odt ott fodt ods ots fods odp otp fodp docx doc rtf xlsx xlsm xls pptx ppt",
    "video": "mp4 mov mkv webm avi m4v mpg mpeg",
    "audio": "mp3 flac ogg wav m4a aac opus",
    "pdf": "pdf",
    "archive": "zip tar gz tgz bz2 xz 7z rar",
    "sqlite": "sqlite sqlite3 db",
    "text": ("txt md log json yml yaml toml ini cfg conf csv tsv xml html htm css js ts py sh "
             "bash c h cpp hpp java kt swift go rs rb php pl lua sql service timer env tex "
             "rst ino gitignore dockerfile makefile"),
}
_EXT_KIND = {ext: kind for kind, exts in MEDIA_EXT.items() for ext in exts.split()}


def media_kind(path):
    name = path if isinstance(path, str) else path.name
    dot = name.rfind(".")
    return _EXT_KIND.get((name[dot + 1:] if dot > 0 else name).lower())


def link_leaves_allowlist(path):
    try:
        return not path_allowed(path.resolve())
    except (OSError, RuntimeError):
        return False


def entry_info(path, de=None):
    """`de` (an os.DirEntry) saves a syscall per entry on large listings."""
    is_link = de.is_symlink() if de is not None else path.is_symlink()
    broken = outside = False
    if is_link and path is None:
        path = Path(de.path)
    if is_link and link_leaves_allowlist(path):
        # Describe the link itself: its target's size and dates are not ours to show.
        st, outside = path.lstat(), True
    else:
        try:
            st = de.stat() if de is not None else path.stat()
        except OSError:
            st = de.stat(follow_symlinks=False) if de is not None else path.lstat()
            broken = True
    is_dir = stat_mod.S_ISDIR(st.st_mode)
    name = de.name if de is not None else path.name
    return {"name": name, "path": de.path if de is not None else str(path), "is_dir": is_dir, "size": st.st_size,
            "mtime": st.st_mtime, "ctime": st.st_ctime, "is_link": is_link, "broken": broken,
            "outside": outside, "media": None if is_dir else media_kind(name)}


def free_name(directory, name, style="copy"):
    """A name not yet used in `directory`: 'a copy.txt', 'a copy 2.txt', ..."""
    if not (directory / name).exists() and not (directory / name).is_symlink():
        return name
    stem, suffix = (name, "") if name.startswith(".") and name.count(".") == 1 else os.path.splitext(name)
    for n in range(1, 10000):
        tag = (" copy" if n == 1 else f" copy {n}") if style == "copy" else f" ({n + 1})"
        candidate = f"{stem}{tag}{suffix}"
        if not (directory / candidate).exists() and not (directory / candidate).is_symlink():
            return candidate
    abort(409, "could not find a free name")


def exists(path):
    return path.exists() or path.is_symlink()


def is_build_dir(name):
    return name.lower() in BUILD_ARTIFACT_DIRS


def scan_excluded_paths():
    """SCAN_EXCLUDE's paths plus the app's own state: on a whole-home mount the
    thumbnail cache and the trash would otherwise show up as recent files."""
    own = {str(STATE_DIR), str(trash_root().parent)}
    return SCAN_EXCLUDE_PATHS | own | {os.path.realpath(p) for p in own}


def _scan_skips(root):
    """The (paths, names) a scan of `root` leaves out. Scanning from inside an
    excluded folder is an explicit request, so nothing is left out there."""
    paths, names = scan_excluded_paths(), SCAN_EXCLUDE_NAMES | BUILD_ARTIFACT_DIRS
    lineage = [root, *root.parents]
    if any(str(p) in paths or p.name.lower() in names for p in lineage):
        return frozenset(), frozenset()
    return paths, names


def walk(root, deadline, budget, scan=False, skipped=None, prune=None):
    """Yield (path, DirEntry) under root, skipping the trash and denied names.
    `budget` is a one-item list so callers share the entry counter. Shallow
    entries come first, so a walk cut short has seen every top folder.
    With `scan`, excluded and build-artifact folders are left out whole. `prune(de, is_dir)` leaves out one more entry (and
    everything below it)."""
    skip_paths, skip_names = _scan_skips(Path(root)) if scan else (frozenset(), frozenset())
    queue = deque([root])
    while queue:
        current = queue.popleft()
        try:
            it = os.scandir(current)
        except OSError:
            continue
        with it:
            for de in it:
                if hidden_from_walk(de.name):
                    if skipped is not None:
                        skipped[0] += 1
                    continue
                is_dir = de.is_dir(follow_symlinks=False)
                if is_dir and (de.name.lower() in skip_names or de.path in skip_paths):
                    continue
                if prune is not None and prune(de, is_dir):
                    continue
                budget[0] -= 1
                if budget[0] < 0 or time.monotonic() > deadline:
                    return
                yield Path(de.path), de
                if is_dir:
                    queue.append(de.path)


def copy_ignore(directory, names, left_out=None):
    skip = [n for n in names if hidden_from_walk(n)]
    if any(not e.read for e in get_folders()):
        # A nested entry without read permission must not ride along in a copy of its parent.
        base = Path(directory)
        skip += [n for n in names if n not in skip and not path_allowed(base / n)]
    if left_out is not None:
        left_out.extend(skip)
    return skip


# ------------------------------------------------------------------- pages

@app.route("/")
def index():
    resp = send_file(BASE_DIR / "index.html", max_age=0)
    # R195: the page asks WebMacDown (same host, its own port) which files it can edit.
    wmd = f"https://{request.host.rsplit(':', 1)[0]}:{WEBMACDOWN_PORT}" if not request.host.endswith("]") else ""
    resp.headers["Content-Security-Policy"] = (
        f"default-src 'self'; connect-src 'self' {wmd}; img-src 'self' data: blob:; media-src 'self' blob:; "
        "style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; "
        "frame-src 'self'; frame-ancestors 'self'; base-uri 'none'; form-action 'self'")
    return resp


@app.route("/health")
def health():
    return jsonify(status="ok")


# ------------------------------------------------------------ optional features
# config/features.yml (or PCMANFM_FEATURES) switches optional features: true, false or auto (the default). A feature is
# offered only when it is switched on AND its dependency answers, so a server without Drop2Vault, WebMacDown, ffmpeg and
# so on simply does not show those menu items. Dependencies are re-probed in the background every HEALTH_SECONDS.
FEATURES_PATH = _env_path("PCMANFM_FEATURES", BASE_DIR / "config" / "features.yml")
FEATURE_NAMES = ("encrypt", "webmacdown", "office", "anydoc", "unar", "video", "heic", "exif")
HEALTH_SECONDS = float(os.environ.get("PCMANFM_HEALTH_SECONDS", "30"))
_health_lock = threading.Lock()


def load_feature_switches():
    """name -> True / False / None (auto). A missing or unreadable file means every feature is auto."""
    out = {n: None for n in FEATURE_NAMES}
    # R465: webmacdown is private: it is off unless features.yml says true, so a fresh checkout shows nothing of it.
    out["webmacdown"] = False
    try:
        import yaml
        data = yaml.safe_load(FEATURES_PATH.read_text()) or {}
    except Exception:
        return out
    for n in FEATURE_NAMES:
        v = data.get(n) if isinstance(data, dict) else None
        if isinstance(v, bool) or n != "webmacdown":
            out[n] = v if isinstance(v, bool) else None
    return out


_d2v = {"url": None, "at": 0.0, "res": (False, "not probed")}


def _probe_drop2vault(force=False):
    """The one network probe, cached per URL for HEALTH_SECONDS; any HTTP answer below 500 means the service is up."""
    if not DROP2VAULT_URL:
        return False, "PCMANFM_DROP2VAULT_URL is not set"
    with _health_lock:
        if not force and _d2v["url"] == DROP2VAULT_URL and time.time() - _d2v["at"] < HEALTH_SECONDS:
            return _d2v["res"]
    try:
        import requests
        r = requests.get(DROP2VAULT_URL, timeout=2)
        res = (r.status_code < 500, f"Drop2Vault answered HTTP {r.status_code}")
    except Exception as e:
        res = (False, f"Drop2Vault does not answer ({type(e).__name__})")
    with _health_lock:
        _d2v.update(url=DROP2VAULT_URL, at=time.time(), res=res)
    return res


def encrypt_mode():
    """'vault' when Drop2Vault answers, else 'age' when pyrage is installed (the visitor types a passphrase), else None."""
    if _probe_drop2vault()[0]:
        return "vault"
    return "age" if _age else None


def _probe_encrypt():
    if encrypt_mode():
        return True, ""
    return False, _probe_drop2vault()[1] + "; pyrage is not installed either"


def _probe_all():
    """Cheap probes run live on every call; only Drop2Vault goes over the network (cached)."""
    try:
        import anydoc  # noqa: F401
        anydoc_ok = True
    except ImportError:
        anydoc_ok = False
    return {
        "encrypt": _probe_encrypt(),
        "unar": (bool(shutil.which("unar") and shutil.which("lsar")), "unar/lsar not installed"),
        "office": (bool(shutil.which("soffice")), "soffice not installed"),
        "anydoc": (anydoc_ok, "anydoc not installed"),
        "video": (bool(shutil.which("ffmpeg") and shutil.which("ffprobe")), "ffmpeg/ffprobe not installed"),
        "heic": (bool(HEIC_OK), "pillow-heif not installed"),
        "exif": (bool(shutil.which("exiftool")), "exiftool not installed"),
        "webmacdown": (True, "probed by the browser"),   # the page asks WebMacDown itself (R195)
    }


def _health_loop():
    """Keeps the Drop2Vault answer fresh so a /api/version call never waits on the network."""
    while True:
        try:
            _probe_drop2vault(force=True)
        except Exception:
            pass
        time.sleep(max(HEALTH_SECONDS, 5))


def feature_status():
    """name -> {enabled, healthy, active, reason}: what the About box lists."""
    switches, health = load_feature_switches(), _probe_all()
    out = {}
    for n in FEATURE_NAMES:
        ok, why = health[n]
        enabled = switches[n] is not False
        out[n] = {"enabled": enabled, "healthy": ok, "active": enabled and ok,
                  "reason": "" if enabled and ok else ("switched off in features.yml" if not enabled else why)}
    return out


def features():
    """What this install can do, so the page can grey out the rest."""
    return {n: v["active"] for n, v in feature_status().items()}


_health_thread_started = False


def start_health_thread():
    global _health_thread_started
    if not _health_thread_started and not os.environ.get("PCMANFM_NO_HEALTH_THREAD"):
        _health_thread_started = True
        threading.Thread(target=_health_loop, name="health", daemon=True).start()


def build_id():
    """Changes whenever the page or the server code does, so an open tab can
    tell it is running an older copy."""
    try:
        return f"{VERSION}-{int((BASE_DIR / 'index.html').stat().st_mtime)}-{int(Path(__file__).stat().st_mtime)}"
    except OSError:
        return VERSION


@app.route("/api/version")
def api_version():
    return jsonify(version=VERSION, build=build_id(), features=features(), feature_status=feature_status(), encrypt_mode=encrypt_mode(), limits={"walk_seconds": MAX_WALK_SECONDS, "find_seconds": MAX_FIND_SECONDS})


ICON_FILES = {"icon-180.png", "icon-192.png", "icon-512.png", "icon-maskable-512.png"}


@app.route("/manifest.json")
def manifest():
    """Lets a phone add the app to its home screen with a real icon."""
    doc = {"name": "PCManFM-Web", "short_name": "Files", "start_url": "/", "scope": "/", "display": "standalone",
           "background_color": "#2b2d31", "theme_color": "#2b2d31",
           "icons": [{"src": "/icons/icon-192.png", "sizes": "192x192", "type": "image/png"},
                     {"src": "/icons/icon-512.png", "sizes": "512x512", "type": "image/png"},
                     {"src": "/icons/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"}]}
    return app.response_class(json.dumps(doc), mimetype="application/manifest+json")


@app.route("/icons/<name>")
def icon(name):
    if name not in ICON_FILES:
        abort(404, "not found")
    return send_file(BASE_DIR / "icons" / name, mimetype="image/png", max_age=86400)


@app.route("/api/folders")
def api_folders():
    out = []
    for e in get_folders():
        if not e.read:
            continue
        nested = [o.to_dict() for o in get_folders() if e.path in o.path.parents]
        out.append({**e.to_dict(), "descendant_permissions": nested, "exists": e.path.is_dir()})
    return jsonify(out)


def _raw_state_list(name):
    try:
        data = json.loads((STATE_DIR / name).read_text())
    except (OSError, ValueError):
        return []
    return [p for p in data if isinstance(p, str)] if isinstance(data, list) else []


def _state_list(name):
    """The saved list, without paths the allowlist no longer reaches."""
    return [p for p in _raw_state_list(name) if match_entry(Path(p)) is not None]


def _write_state_list(name, paths):
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    tmp = STATE_DIR / f".{name}.{uuid.uuid4().hex}.tmp"
    tmp.write_text(json.dumps(paths))
    os.replace(tmp, STATE_DIR / name)


def _put_state_list(name):
    """Either a whole list (the old way), or {"add": [...], "remove": [...]} applied to what is saved now, so two
    devices adding a bookmark each do not wipe out one another."""
    data = request.get_json(silent=True)
    with _file_lock(_lock_path(name)):
        current = _state_list(name)
        if isinstance(data, dict) and "move" in data:
            move = data["move"]
            if not isinstance(move, dict) or not isinstance(move.get("path"), str) or not (
                    move.get("by") in (-1, 1) or (isinstance(move.get("to"), int) and not isinstance(move.get("to"), bool))):
                abort(400, "move needs a path and either by of -1 or 1, or a position to")
            paths = list(current)
            if move["path"] in paths:
                i = paths.index(move["path"])
                j = i + move["by"] if "by" in move else max(0, min(len(paths) - 1, move["to"]))
                if 0 <= j < len(paths):
                    paths.insert(j, paths.pop(i))
        elif isinstance(data, dict):
            add, remove = data.get("add") or [], data.get("remove") or []
            if not all(isinstance(x, str) for x in [*add, *remove]) or len(add) > 500:
                abort(400, "add and remove must be lists of paths")
            gone = set(remove)
            for raw in remove:
                try:
                    gone.add(str(resolve(raw, "read", link=True)[0]))
                except HTTPException:
                    pass
            paths = [p for p in current if p not in gone]
            for raw in add:
                resolved, _ = resolve(raw, "read")
                if str(resolved) not in paths:
                    paths.append(str(resolved))
        else:
            if not isinstance(data, list) or len(data) > 500:
                abort(400, "expected a JSON list of paths")
            paths = []
            for raw in data:
                try:
                    resolved, _ = resolve(raw, "read")
                except HTTPException:
                    if raw in _raw_state_list(name) or not isinstance(raw, str):
                        continue          # a stale entry is dropped, it must not make every later save fail
                    raise
                if str(resolved) not in paths:
                    paths.append(str(resolved))
        _write_state_list(name, paths)
    return jsonify(paths)


def _state_paths_changed(old, new=None):
    """A bookmarked file or folder was renamed or moved (`new`), or deleted (None): the bookmark follows it or goes."""
    for name in ("favorites.json", "pinned-files.json"):
        try:
            if not (STATE_DIR / name).exists():
                continue
            with _file_lock(_lock_path(name)):
                out, changed = [], False
                for p in _state_list(name):
                    if p == old or p.startswith(old + "/"):
                        changed = True
                        if new is not None:
                            out.append(new + p[len(old):])
                    else:
                        out.append(p)
                if changed:
                    _write_state_list(name, out)
        except OSError:
            pass


@app.route("/api/favorites")
def api_favorites():
    return jsonify(_state_list("favorites.json"))


@app.route("/api/favorites", methods=["PUT"])
def api_favorites_put():
    return _put_state_list("favorites.json")


@app.route("/api/bookmarks-missing")
def api_bookmarks_missing():
    """Bookmarked folders and files whose target is gone (moved or deleted outside the app): the side pane greys them."""
    return jsonify([p for name in ("favorites.json", "pinned-files.json") for p in _state_list(name) if not os.path.lexists(p)])


@app.route("/api/pinned-files")
def api_pinned():
    return jsonify(_state_list("pinned-files.json"))


@app.route("/api/pinned-files", methods=["PUT"])
def api_pinned_put():
    return _put_state_list("pinned-files.json")


# ----------------------------------------------------------------- reading

def _list_sort_key(name, desc):
    """How a folder that has to be cut is ordered first: the page sorts what it gets, but a cut by name would
    drop the newest or biggest files before it ever saw them."""
    return {"mtime": lambda de: de.stat().st_mtime, "ctime": lambda de: de.stat().st_ctime,
            "size": lambda de: de.stat().st_size}.get(name, lambda de: de.name.lower())


@app.route("/api/list")
def api_list():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_dir():
        abort(400, "not a folder")
    type_filter = request.args.get("type", "").lower().lstrip(".")
    sort, desc = request.args.get("sort", "name"), request.args.get("desc") == "1"
    with os.scandir(resolved) as it:
        names = [de for de in it if not hidden_from_walk(de.name)]
    names.sort(key=lambda de: de.name.lower())
    _sweep_leftovers(names, resolved)
    # A Live Photo is one tile: its video is listed only when asked for by type.
    sizes = {de.name: _size_or_zero(de) for de in names if de.name.lower().endswith(".mov")}
    live = live_photo_videos([de.name for de in names], sizes) if type_filter != "mov" else {}
    paired = set(live.values())
    names = [de for de in names if de.name not in paired]
    if type_filter:
        def keep(de):
            try:
                return de.is_dir() or os.path.splitext(de.name)[1].lower().lstrip(".") == type_filter
            except OSError:
                return False
        names = [de for de in names if keep(de)]
    total = len(names)
    if total > MAX_LIST_ENTRIES:
        # Folders stay; the files that fit are the first in the order asked for.
        dirs = [de for de in names if _is_dir_entry(de)]
        files = [de for de in names if not _is_dir_entry(de)]
        try:
            files.sort(key=_list_sort_key(sort, desc), reverse=desc)
        except OSError:
            pass
        dirs = dirs[:MAX_LIST_ENTRIES]
        names = dirs + files[:max(0, MAX_LIST_ENTRIES - len(dirs))]
    items = []
    for de in names:
        info = entry_info(None, de)
        if de.name in live and not info["is_dir"]:
            info["live_photo"] = live[de.name]
        items.append(info)
    resp = jsonify(items)
    resp.headers["X-Total-Entries"] = str(total)
    resp.headers["X-Truncated"] = "1" if total > MAX_LIST_ENTRIES else "0"
    return resp


def _size_or_zero(de):
    try:
        return de.stat().st_size
    except OSError:
        return 0


def _is_dir_entry(de):
    try:
        return de.is_dir()
    except OSError:
        return False


def _sweep_leftovers(entries, folder):
    """A worker killed in the middle of a save, upload or rotate leaves a `.pcmanfm-*` temporary file behind; a day
    on, nothing can still be writing to it."""
    for de in entries:
        if de.name.startswith(".pcmanfm-"):
            try:
                if de.is_file(follow_symlinks=False) and time.time() - de.stat(follow_symlinks=False).st_mtime > 86400 and path_allowed(folder, "write"):
                    os.unlink(de.path)
            except OSError:
                pass


@app.route("/api/read")
def api_read():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    st = resolved.stat()
    size = st.st_size
    tail = request.args.get("tail") == "1"
    # A window into the file, for the log viewer: `start` is a byte offset,
    # `max` caps the window, `tail=1` means the last `max` bytes.
    try:
        limit = max(1, min(MAX_PREVIEW_BYTES, int(request.args.get("max", MAX_PREVIEW_BYTES))))
        start = request.args.get("start")
        start = max(0, min(size, int(start))) if start is not None else max(0, size - limit) if tail else 0
    except ValueError:
        abort(400, "start and max must be whole numbers")
    with open(resolved, "rb") as fh:
        # The byte order mark sits at the start of the file only; a window further in still has to be read as UTF-16.
        bom = fh.read(2)
        utf16 = bom in (b"\xff\xfe", b"\xfe\xff")
        little = bom == b"\xff\xfe"
        if utf16:
            start += start % 2 if tail else -(start % 2)         # two bytes to a character: never begin between them; a tail keeps the file's end
        fh.seek(start)
        data = fh.read(limit)
        if utf16 and len(data) % 2:
            data = data[:-1]
    end = start + len(data)
    if not utf16 and b"\x00" in data[:8192]:
        abort(415, "binary file")
    if start > 0 and request.args.get("lines") == "1":
        # Begin on a whole line (and so on a whole character): the cut-off
        # part belongs to the window before this one.
        nl, at = (b"\n\x00" if little else b"\x00\n") if utf16 else b"\n", data.find(b"\n\x00" if little else b"\x00\n") if utf16 else data.find(b"\n")
        while utf16 and at > 0 and at % 2:         # a newline's bytes found across two characters is not a newline
            at = data.find(nl, at + 1)
        cut = at + len(nl) if at >= 0 else 0
        if cut < len(data):         # one line longer than the window: keep it rather than answer nothing
            data, start = data[cut:], start + cut
    if utf16:
        codec = "utf-16" if start == 0 else "utf-16-le" if little else "utf-16-be"
        text, lossy, encoding = data.decode(codec, errors="replace"), False, "utf-16"
    else:
        text, encoding = data.decode("utf-8", errors="replace"), "utf-8"
        # Invalid bytes, not the replacement character itself (a valid file may hold one); a cut in the middle
        # of a character at the end of a window is not a defect of the file.
        try:
            codecs.getincrementaldecoder("utf-8")("strict").decode(data, final=False)
            lossy = False
        except UnicodeDecodeError:
            lossy = True
    return jsonify(path=str(resolved), content=text, size=size, truncated=size > end - start,
                   lossy=lossy, encoding=encoding, tail=tail, mtime=st.st_mtime, start=start, end=end)


@app.route("/api/raw")
def api_raw():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    download = request.args.get("download") == "1"
    if not download:
        # Download always returns the original bytes. Viewing gets a converted
        # stand-in for the two kinds no mainstream browser decodes itself.
        if resolved.suffix.lower() in HEIC_EXT:
            return send_file(heic_as_jpeg(resolved), mimetype="image/jpeg", conditional=True, max_age=0)
        if media_kind(resolved.name) == "video" and video_needs_transcode(resolved):
            state, value = video_preview_state(resolved)
            if state == "ready":
                return send_file(value, mimetype="video/mp4", conditional=True, max_age=0)
            if state == "failed":
                abort(415, value)
            # Converting takes minutes on a Pi: answer at once and let the page ask again, instead of holding a
            # request (and a worker thread) for the whole time for somebody who may already have moved on.
            waiting = jsonify(status="converting")
            waiting.status_code = 202
            waiting.headers["Retry-After"] = "3"
            return waiting
    mime = mimetypes.guess_type(resolved.name)[0] or "application/octet-stream"
    resp = send_file(resolved, mimetype=mime, as_attachment=download,
                     download_name=resolved.name, conditional=True, max_age=0)
    passive = (mime == "application/pdf" or mime == "text/plain"
               or (mime.split("/")[0] in ("image", "audio", "video") and mime != "image/svg+xml"))
    if not passive:
        # A user's own HTML/SVG is served from this origin: without the sandbox
        # it could script the file manager with the viewer's session. Passive
        # types are left alone because the sandbox stops the browser's built-in
        # PDF viewer from rendering at all.
        resp.headers["Content-Security-Policy"] = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'"
    return resp


# The tags people look for come first; every other tag follows by name.
PRIORITY_TAGS = ("Make", "Model", "LensModel", "DateTimeOriginal", "ExposureTime", "FNumber", "ISOSpeedRatings",
                 "FocalLength", "Orientation", "Software")


def _tag_text(value, name=""):
    """An EXIF value as text. Real files carry rationals, raw bytes and nested
    tuples; none of them survive JSON untouched."""
    if isinstance(value, bytes):
        text = value.rstrip(b"\x00")
        if text and len(text) <= 120 and all(32 <= b < 127 for b in text):
            return text.decode("ascii")
        return f"<{len(value)} bytes>"
    if isinstance(value, (tuple, list)):
        return ", ".join(_tag_text(v) for v in value[:16]) + (", …" if len(value) > 16 else "")
    if isinstance(value, str):
        return value.replace("\x00", "").strip()[:300]
    if isinstance(value, (int, bool)):
        return str(value)
    try:
        number = float(value)
    except (TypeError, ValueError, ZeroDivisionError):
        return str(value)[:300]
    if number != number or number in (float("inf"), float("-inf")):
        return "0"
    if name == "ExposureTime" and 0 < number < 1:
        return f"1/{round(1 / number)} s"
    return str(int(number)) if number == int(number) else f"{number:.4f}".rstrip("0")


def _gps_text(value, ref):
    try:
        d, m, sec = (float(x) for x in value)
    except (TypeError, ValueError, ZeroDivisionError):
        return _tag_text(value)
    return f"{int(d)}° {int(m)}′ {sec:.2f}″ {str(ref or '').strip()}".strip()


def exif_tags(im):
    """Every EXIF tag of an open image as [name, text] pairs: the main table,
    the camera settings (their own nested table) and the GPS table."""
    from PIL import ExifTags
    raw = im.getexif()
    found = {}
    for table in (raw, raw.get_ifd(0x8769)):
        for tag, value in table.items():
            if tag in (0x8769, 0x8825, 0xA005):         # pointers to the nested tables
                continue
            name = ExifTags.TAGS.get(tag, f"Tag 0x{tag:04X}")
            found[name] = _tag_text(value, name)
    gps = raw.get_ifd(0x8825)
    for tag, value in gps.items():
        name = ExifTags.GPSTAGS.get(tag, f"GPS 0x{tag:04X}")
        if name in ("GPSLatitude", "GPSLongitude"):
            found[name] = _gps_text(value, gps.get(tag - 1))
        elif not name.endswith("Ref") or name[:-3] not in ("GPSLatitude", "GPSLongitude"):
            found[name] = _tag_text(value, name)
    first = [n for n in PRIORITY_TAGS if n in found]
    return [[n, found[n]] for n in first + sorted(n for n in found if n not in first) if found[n] != ""]


def image_metadata(path):
    """Read from the header only: the pixels are never decoded. A damaged or
    misnamed image gives what could be read, never an error."""
    from PIL import Image
    out = {}
    try:
        with Image.open(path) as im:
            out.update(width=im.width, height=im.height, format=im.format, mode=im.mode)
            out["tags"] = exif_tags(im)
            # The short table earlier versions returned; kept for callers that read it.
            short = ("Make", "Model", "DateTime", "Orientation", "DateTimeOriginal", "ExposureTime", "FNumber", "ISOSpeedRatings", "FocalLength")
            out["exif"] = {n: v for n, v in out["tags"] if n in short}
    except Exception:
        pass
    return out


def video_details(path):
    """Duration, frame size as shown (a rotated phone video is reported the
    way it plays), codecs and bit rate, from the header. {} without ffprobe."""
    if shutil.which("ffprobe") is None:
        return {}
    try:
        probe = subprocess.run(["ffprobe", "-v", "error", "-show_entries",
                                "format=duration,bit_rate:stream=codec_type,codec_name,width,height,avg_frame_rate,channels:stream_tags=rotate:stream_side_data=rotation",
                                "-of", "json", str(path)], capture_output=True, text=True, timeout=15, stdin=subprocess.DEVNULL)
        data = json.loads(probe.stdout or "{}")
    except (subprocess.TimeoutExpired, OSError, ValueError):
        return {}
    out = {}
    fmt = data.get("format") or {}
    try:
        if float(fmt.get("duration") or 0) > 0:
            out["duration"] = round(float(fmt["duration"]), 2)
        if int(fmt.get("bit_rate") or 0) > 0:
            out["bitrate"] = int(fmt["bit_rate"])
    except ValueError:
        pass
    for st in data.get("streams") or []:
        if st.get("codec_type") == "video" and "codec" not in out and st.get("width"):
            turn = (st.get("tags") or {}).get("rotate") or next((d.get("rotation") for d in st.get("side_data_list") or [] if "rotation" in d), 0)
            try:
                sideways = abs(int(float(turn))) % 180 == 90
            except (TypeError, ValueError):
                sideways = False
            w, h = int(st["width"]), int(st.get("height") or 0)
            out.update(codec=st.get("codec_name"), width=h if sideways else w, height=w if sideways else h)
            try:
                num, den = (float(x) for x in str(st.get("avg_frame_rate") or "0/1").split("/"))
                if num > 0 and den > 0:
                    out["fps"] = round(num / den, 2)
            except ValueError:
                pass
        elif st.get("codec_type") == "audio" and "audio" not in out:
            out["audio"] = st.get("codec_name")
    return out


TAR_SUFFIXES = (".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz")


def archive_listing(path, limit=None, quick=False):
    """What an archive holds, from its index or headers alone: no member is
    ever unpacked, so listing cannot be used to inflate a zip bomb. None when
    the file is not an archive this can read. With `quick`, a compressed tar
    (which has no index and must be read through) is not attempted."""
    limit = MAX_ARCHIVE_LIST if limit is None else limit
    name = path.name.lower()
    entries, state = [], {"count": 0, "bytes": 0, "sized": True, "partial": False}

    def add(member, size, is_dir):
        state["count"] += 1
        if size is None:
            state["sized"] = False
        elif not is_dir:
            state["bytes"] += size
        if len(entries) < limit:
            entries.append({"name": member.rstrip("/"), "size": None if is_dir else size, "is_dir": bool(is_dir)})

    try:
        if name.endswith(".zip"):
            kind = "zip"
            with zipfile.ZipFile(path) as zf:
                for m in zf.infolist():
                    add(m.filename, m.file_size, m.is_dir())
        elif name.endswith(TAR_SUFFIXES):
            kind = "tar"
            if quick and not name.endswith(".tar"):
                return None
            deadline = time.monotonic() + ARCHIVE_LIST_SECONDS
            with tarfile.open(path) as tf:
                for m in tf:
                    add(m.name, m.size if m.isfile() else 0, m.isdir())
                    if time.monotonic() > deadline or state["count"] >= MAX_ARCHIVE_ENTRIES:
                        state["partial"] = True
                        break
        elif name.endswith((".gz", ".bz2", ".xz")):
            # One compressed file. It is named, not inflated just to learn its size.
            kind = "compressed"
            add(path.name[:path.name.rfind(".")], None, False)
        elif path.suffix.lower() in UNAR_EXT:
            kind = path.suffix.lower().lstrip(".")
            if shutil.which("lsar") is None:
                return None
            listing = subprocess.run(["lsar", "-json", str(path)], capture_output=True, timeout=60, stdin=subprocess.DEVNULL)
            if listing.returncode != 0:
                return None
            for e in json.loads(listing.stdout).get("lsarContents", []):
                add(str(e.get("XADFileName", "")), int(e.get("XADFileSize") or 0), bool(e.get("XADIsDirectory")))
        else:
            return None
    except Exception:
        return None
    return {"kind": kind, "entries": entries, "count": state["count"],
            "uncompressed": state["bytes"] if state["sized"] else None,
            "truncated": state["count"] > len(entries), "partial": state["partial"]}


def _gps_degrees(value, ref):
    d, m, s = (float(x) for x in value)
    deg = d + m / 60 + s / 3600
    return round(-deg if str(ref).upper() in ("S", "W") else deg, 6)


def capture_info(path, kind):
    """When and where a photo or video was taken, from the file's own
    metadata (read only). {} when it carries neither."""
    out = {}
    try:
        if kind == "image":
            from PIL import Image
            with Image.open(path) as im:
                raw = im.getexif()
                when = raw.get_ifd(0x8769).get(0x9003) or raw.get(0x0132)
                m = re.match(r"(\d{4}):(\d{2}):(\d{2})[ T](\d{2}):(\d{2}):(\d{2})", str(when or ""))
                if m and m.group(1) != "0000":
                    # EXIF stores wall-clock time with no zone: pass it on as such.
                    out["date"] = "{}-{}-{}T{}:{}:{}".format(*m.groups())
                gps = raw.get_ifd(0x8825)
                if 2 in gps and 4 in gps:
                    lat, lon = _gps_degrees(gps[2], gps.get(1, "N")), _gps_degrees(gps[4], gps.get(3, "E"))
                    if (lat, lon) != (0, 0) and abs(lat) <= 90 and abs(lon) <= 180:
                        out["gps"] = [lat, lon]
        elif kind == "video" and shutil.which("ffprobe"):
            probe = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format_tags", "-of", "json", str(path)],
                                   capture_output=True, text=True, timeout=15)
            tags = {k.lower(): v for k, v in (json.loads(probe.stdout or "{}").get("format", {}).get("tags") or {}).items()}
            when = tags.get("com.apple.quicktime.creationdate") or tags.get("creation_time")
            if when and not when.startswith("1970") and not when.startswith("1904"):
                # "+0100" is not a zone every browser parses: make it "+01:00".
                out["date"] = re.sub(r"([+-]\d{2})(\d{2})$", r"\1:\2", when)
            m = re.match(r"([+-]\d+(?:\.\d+)?)([+-]\d+(?:\.\d+)?)", tags.get("com.apple.quicktime.location.iso6709") or tags.get("location") or "")
            if m:
                out["gps"] = [round(float(m.group(1)), 6), round(float(m.group(2)), 6)]
    except Exception:
        return {}
    return out


@app.route("/api/meta")
def api_meta():
    resolved, entry = resolve(request.args.get("path", ""), "read", link=True)
    if not exists(resolved):
        abort(404, "not found")
    lst = resolved.lstat()
    info = entry_info(resolved)
    if request.args.get("capture") == "1":
        # The photo viewer's caption needs only when and where: no owner lookup, no whole-folder scan for a Live Photo video.
        ok = info["media"] in ("image", "video") and not info["broken"] and not info["outside"] and not info["is_dir"]
        return jsonify(path=info["path"], capture=capture_info(resolved, info["media"]) if ok else {})
    try:
        import grp
        import pwd
        owner, group = pwd.getpwuid(lst.st_uid).pw_name, grp.getgrgid(lst.st_gid).gr_name
    except (KeyError, ImportError):
        owner, group = str(lst.st_uid), str(lst.st_gid)
    info.update(atime=lst.st_atime, mode=stat_mod.filemode(lst.st_mode),
                octal=oct(stat_mod.S_IMODE(lst.st_mode))[2:], owner=owner, group=group,
                mimetype=None if info["is_dir"] else mimetypes.guess_type(resolved.name)[0],
                permissions={"read": entry.read, "write": entry.write, "delete": entry.delete},
                link_target=os.readlink(resolved) if info["is_link"] else None)
    readable = not info["broken"] and not info["outside"]
    if info["media"] in ("image", "video") and readable and not info["is_dir"]:
        info["capture"] = capture_info(resolved, info["media"])
    if info["media"] == "image" and readable:
        info["image"] = image_metadata(resolved)
        video = live_photo_video(resolved)
        if video is not None and path_allowed(video):
            # A Live Photo is one tile: its motion half is described with it.
            info["live_video"] = {"name": video.name, "size": video.stat().st_size, **video_details(video)}
    elif info["media"] == "video" and readable and not info["is_dir"]:
        info["video"] = video_details(resolved)
    elif info["media"] == "archive" and readable and not info["is_dir"]:
        listing = archive_listing(resolved, limit=0, quick=True)
        if listing:
            info["archive"] = {"entries": listing["count"], "uncompressed": listing["uncompressed"]}
    return jsonify(info)


@app.route("/api/exists", methods=["POST"])
def api_exists():
    """Which of these paths are still there (a POST only because the list can be long; nothing is changed). The page
    uses it to drop search results that were moved, renamed or deleted since the search ran."""
    paths = body_json().get("paths")
    if not isinstance(paths, list) or len(paths) > 5000 or not all(isinstance(p, str) for p in paths):
        abort(400, "paths must be a list of at most 5000 paths")
    out = []
    for p in paths:
        try:
            resolved, _ = resolve(p, "read", link=True)
            out.append(bool(exists(resolved)))
        except HTTPException:
            out.append(False)
    return jsonify(exists=out)


@app.route("/api/archive")
def api_archive():
    """The contents of an archive without extracting it."""
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    listing = archive_listing(resolved)
    if listing is None:
        abort(415, "not an archive this server can list")
    return jsonify(path=str(resolved), **listing)


MAX_CHECKSUM_BYTES = _env_int("PCMANFM_MAX_CHECKSUM_MB", 8192) * 1024 * 1024
CHECKSUM_SECONDS = float(os.environ.get("PCMANFM_CHECKSUM_SECONDS", "300"))


@app.route("/api/checksum")
@heavy
def api_checksum():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    size = resolved.stat().st_size
    if size > MAX_CHECKSUM_BYTES:
        abort(413, f"this file is larger than {MAX_CHECKSUM_BYTES // 2**30} GB: a checksum would hold a server thread for too long")
    digest, stop = hashlib.sha256(), time.monotonic() + CHECKSUM_SECONDS
    with open(resolved, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
            if time.monotonic() > stop:
                abort(504, "the checksum took too long (a slow disk?); try a smaller file")
    return jsonify(algorithm="sha256", sha256=digest.hexdigest(), size=size)


def _usage_by_child(folder, deadline):
    """Each immediate child sized, biggest first. Every child has its own
    entry budget and every child is reported: one cut short (its budget, or
    the shared deadline) carries `partial` and the size reached so far, so a
    large first child can neither hide nor starve the ones after it."""
    children = []
    try:
        listing = [de for de in os.scandir(folder) if not hidden_from_walk(de.name)]
    except OSError:
        listing = []
    for de in listing:
        path = Path(de.path)
        if not path_allowed(path):
            continue
        row = {"name": de.name, "path": de.path, "is_dir": False, "bytes": 0, "files": 0, "dirs": 0, "partial": False}
        try:
            if de.is_dir(follow_symlinks=False):
                row["is_dir"] = True
                budget = [MAX_WALK_ENTRIES]
                for _p, inner in walk(path, deadline, budget):
                    try:
                        if inner.is_dir(follow_symlinks=False):
                            row["dirs"] += 1
                        else:
                            row["files"] += 1
                            row["bytes"] += inner.stat(follow_symlinks=False).st_size
                    except OSError:
                        continue
                row["partial"] = budget[0] < 0 or time.monotonic() > deadline
            else:
                row["files"], row["bytes"] = 1, de.stat(follow_symlinks=False).st_size
        except OSError:
            continue
        children.append(row)
    children.sort(key=lambda r: (-r["bytes"], r["name"].lower()))
    disk = shutil.disk_usage(folder)
    return {"children": children, "bytes": sum(r["bytes"] for r in children),
            "files": sum(r["files"] for r in children), "dirs": sum(r["dirs"] + r["is_dir"] for r in children),
            "truncated": any(r["partial"] for r in children),
            "disk": {"total": disk.total, "free": disk.free, "used": disk.used}}


@app.route("/api/usage")
def api_usage():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_dir():
        abort(400, "not a folder")
    by_child = request.args.get("children") == "1"

    def build():
        deadline, budget = time.monotonic() + MAX_WALK_SECONDS, [MAX_WALK_ENTRIES]
        total = files = dirs = 0
        if by_child:
            return dict(path=str(resolved), **_usage_by_child(resolved, deadline))
        for _path, de in walk(resolved, deadline, budget):
            try:
                if de.is_dir(follow_symlinks=False):
                    dirs += 1
                else:
                    files += 1
                    total += de.stat(follow_symlinks=False).st_size
            except OSError:
                continue
        disk = shutil.disk_usage(resolved)
        return dict(path=str(resolved), bytes=total, files=files, dirs=dirs,
                    truncated=budget[0] < 0 or time.monotonic() > deadline,
                    disk={"total": disk.total, "free": disk.free, "used": disk.used})
    return jsonify(_cached(("usage", str(resolved), by_child), build))


@app.route("/api/disk")
def api_disk():
    """Free/total space for the status bar, without walking the folder."""
    resolved, _ = resolve(request.args.get("path", ""), "read")
    disk = shutil.disk_usage(resolved)
    return jsonify(total=disk.total, free=disk.free, used=disk.used)


THUMB_MAX_DIM = 2048
THUMB_CACHE_DAYS = 60
# Decoding a large photo is the heaviest thing this app does. Without a gate a
# folder of photos started one decode per request thread and starved browsing.
THUMB_WAIT_SECONDS = float(os.environ.get("PCMANFM_THUMB_WAIT_SECONDS", "2.5"))
_thumb_gate = threading.BoundedSemaphore(THUMB_WORKERS)
VIEW_PREVIEW_DIM = 1000
_view_gate = threading.BoundedSemaphore(THUMB_WORKERS)   # the photo viewer's screen-sized previews: a grid of thumbnails cannot starve them
# A video's poster frame (ffmpeg) is made before the thumbnail gate is taken, with a gate of its own, so a slow or
# broken video cannot hold the gate that every photo thumbnail needs. A poster that failed is not tried again at once.
_poster_gate = threading.BoundedSemaphore(THUMB_WORKERS)


def _fail_file(kind, key):
    return STATE_DIR / "failed" / f"{kind}-{hashlib.sha1(repr(key).encode()).hexdigest()}.json"


def _fail_get(kind, key, seconds):
    """A failure remembered on disk, so every worker knows of it, for `seconds`; None when there is none (or it ended)."""
    f = _fail_file(kind, key)
    try:
        if time.time() - f.stat().st_mtime >= seconds:
            f.unlink(missing_ok=True)
            return None
        return json.loads(f.read_text())["why"]
    except (OSError, ValueError, KeyError):
        return None


def _fail_set(kind, key, why):
    f = _fail_file(kind, key)
    try:
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(json.dumps({"why": why}))
    except OSError:
        pass


def _render_thumb(source, dim, cache_dir, key):
    from PIL import Image, ImageOps
    with Image.open(source) as im:
        icc = im.info.get("icc_profile") if im.mode in ("RGB", "RGBA", "L", "LA", "P") else None
        # JPEG can decode straight to 1/2, 1/4 or 1/8 scale: far cheaper than
        # decoding a 12 MP photo in full and shrinking it afterwards.
        im.draft("RGB", (dim, dim))
        # Orientation is applied to the thumbnail only; the original file is
        # opened read-only and never rewritten.
        im = ImageOps.exif_transpose(im)
        im.thumbnail((dim, dim))
        alpha = im.mode in ("RGBA", "LA", "PA") or (im.mode == "P" and "transparency" in im.info)
        ext, fmt, opts = ("png", "PNG", {}) if alpha else ("jpg", "JPEG", {"quality": 82})
        im = im.convert("RGBA" if alpha else "RGB")
        out = cache_dir / f"{key}.{ext}"
        tmp = cache_dir / f".{key}.{uuid.uuid4().hex}.tmp"
        try:
            im.save(tmp, fmt, **({"icc_profile": icc} if icc else {}), **opts)
            os.replace(tmp, out)
        finally:
            tmp.unlink(missing_ok=True)
    return out


def _cached_thumb(cache_dir, key):
    for ext in ("jpg", "png"):
        f = cache_dir / f"{key}.{ext}"
        if f.exists():
            return f
    return None


def _video_poster_ungated(resolved, st):
    key = (str(resolved), st.st_mtime_ns, st.st_size)
    if _fail_get("poster", key, VIDEO_FAIL_SECONDS) is not None:
        abort(415, "could not read a frame from this video")
    if not _poster_gate.acquire(timeout=THUMB_WAIT_SECONDS):
        busy = jsonify(error="busy making other video thumbnails, try again in a moment")
        busy.status_code = 503
        busy.headers["Retry-After"] = "1"
        abort(busy)
    try:
        return video_poster(resolved)
    except HTTPException as e:
        if e.code == 415:
            _fail_set("poster", key, "no frame")
        raise
    finally:
        _poster_gate.release()


@app.route("/api/thumb")
def api_thumb():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    kind = media_kind(resolved)
    if not resolved.is_file() or kind not in ("image", "video") or resolved.suffix.lower() == ".svg":
        abort(415, "no thumbnail for this file")
    try:
        dim = max(16, min(THUMB_MAX_DIM, int(request.args.get("dim", "128"))))
    except ValueError:
        abort(400, "invalid dim")
    st = resolved.stat()
    key = hashlib.sha1(f"{resolved}|{st.st_mtime_ns}|{st.st_size}|{dim}".encode()).hexdigest()
    cache_dir = STATE_DIR / "thumbs"
    cache = _cached_thumb(cache_dir, key)
    if cache is None:
        cache_dir.mkdir(parents=True, exist_ok=True)
        source = _video_poster_ungated(resolved, st) if kind == "video" else resolved
        # A request that has to queue holds a server thread while it does: after a moment it is sent away to ask
        # again (the page does), so a screenful of new thumbnails cannot take every thread from the rest of the app.
        gate = _view_gate if dim >= VIEW_PREVIEW_DIM else _thumb_gate
        if not gate.acquire(timeout=THUMB_WAIT_SECONDS):
            busy = jsonify(error="busy making other thumbnails, try again in a moment")
            busy.status_code = 503
            busy.headers["Retry-After"] = "1"
            return busy
        try:
            cache = _cached_thumb(cache_dir, key)   # another request may have made it while we waited
            if cache is None:
                try:
                    cache = _render_thumb(source, dim, cache_dir, key)
                except HTTPException:
                    raise
                except Exception:
                    abort(415, "could not render a thumbnail")
        finally:
            gate.release()
    else:
        _touch(cache)
    # The key changes whenever the file does, and the page adds the mtime to the URL.
    return send_file(cache, max_age=86400)


def _clear_cache(*names):
    cleared = 0
    for name in names:
        cache_dir = STATE_DIR / name
        if cache_dir.is_dir():
            for f in cache_dir.iterdir():
                if f.is_file():
                    f.unlink(missing_ok=True)
                    cleared += 1
    return jsonify(status="ok", cleared=cleared)


# Caches hold only converted copies: clearing one loses nothing, the next
# request rebuilds it.
@app.route("/api/thumb-cache", methods=["DELETE"])
def api_thumb_cache():
    return _clear_cache("thumbs", "video-poster")


@app.route("/api/odf-cache", methods=["DELETE"])
def api_odf_cache():
    return _clear_cache("odf-preview")


@app.route("/api/anydoc-cache", methods=["DELETE"])
def api_anydoc_cache():
    return _clear_cache("anydoc-preview")


@app.route("/api/heic-cache", methods=["DELETE"])
def api_heic_cache():
    return _clear_cache("heic-preview")


@app.route("/api/video-cache", methods=["DELETE"])
def api_video_cache():
    return _clear_cache("video-preview")


@app.route("/api/sqlite-preview")
def api_sqlite_preview():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    try:
        limit = max(1, min(500, int(request.args.get("limit", "100"))))
    except ValueError:
        abort(400, "invalid limit")
    table = request.args.get("table", "")
    try:
        # immutable=1: never create -wal/-shm siblings next to the user's file.
        con = sqlite3.connect(f"file:{quote(str(resolved))}?mode=ro&immutable=1", uri=True, timeout=2)
        try:
            tables = [r[0] for r in con.execute(
                "SELECT name FROM sqlite_master WHERE type IN ('table','view') ORDER BY name LIMIT 200")]
            if not table:
                return jsonify(tables=tables, columns=[], rows=[], truncated=False)
            if table not in tables:
                abort(404, "no such table")
            cur = con.execute(f'SELECT * FROM "{table.replace(chr(34), chr(34) * 2)}" LIMIT ?', (limit + 1,))
            rows = [[v if isinstance(v, (int, float, str, type(None))) else f"<{len(v)} bytes>" for v in r]
                    for r in cur.fetchall()]
            return jsonify(tables=tables, columns=[c[0] for c in cur.description],
                           rows=rows[:limit], truncated=len(rows) > limit)
        finally:
            con.close()
    except sqlite3.Error as e:
        abort(415, f"not a readable SQLite database: {e}")


# ---------------------------------------------------------------- searching

def _search_roots():
    raw = request.args.get("path", "")
    if raw:
        resolved, _ = resolve(raw, "read")
        if not resolved.is_dir():
            abort(400, "not a folder")
        return [resolved]
    roots = [e.path for e in get_folders() if e.read]
    return [r for r in roots if not any(o in r.parents for o in roots)]


def _readable(path):
    e = match_entry(path)
    return e is not None and e.read


def _mtime_matches(path, expected):
    try:
        return abs(path.stat().st_mtime - float(expected)) < 1e-6
    except (TypeError, ValueError):
        abort(400, "invalid expected_mtime")


def _search_cancel():
    """For a search typed letter by letter: each request carries the typing session (`sid`) and its number (`seq`).
    A request that finds a higher number already seen for its session has been superseded, and stops scanning."""
    sid = request.args.get("sid", "")
    if not re.fullmatch(r"[0-9a-f]{8,32}", sid):
        return None
    try:
        seq = int(request.args.get("seq", "0"))
    except ValueError:
        return None
    marker = STATE_DIR / "search-latest" / sid
    try:
        marker.parent.mkdir(parents=True, exist_ok=True)
        try:
            seen = int(marker.read_text() or 0)
        except (OSError, ValueError):
            seen = 0
        if seq > seen:
            tmp = marker.with_name(f".{sid}.{uuid.uuid4().hex}")
            tmp.write_text(str(seq))
            os.replace(tmp, marker)
    except OSError:
        return None

    def superseded():
        try:
            return int(marker.read_text()) > seq
        except (OSError, ValueError):
            return False
    return superseded


# A listing of every file under the search roots (path, mtime, ctime), kept for a short while and shared by Recent,
# Find by Date and the usage sums, so each does not walk the whole tree again. Any change made through the app (or an
# allowlist edit) drops it, in both workers, through a marker file; a change made outside the app shows within the time.
INDEX_SECONDS = float(os.environ.get("PCMANFM_INDEX_SECONDS", "60"))
_index_cache, _index_guard, _index_builds = {}, threading.Lock(), {}


def _index_marker():
    try:
        return (STATE_DIR / "index-gen").stat().st_mtime_ns
    except OSError:
        return 0


def _config_stamp():
    try:
        return CONFIG_PATH.stat().st_mtime_ns
    except OSError:
        return 0


# Writes that never touch a file the listing describes (bookmarks, editor tokens, cache clearing) leave the listing alone.
NO_INDEX_DROP = ("/api/favorites", "/api/pinned-files", "/api/ext/tokens", "/api/exists", "/api/saved-searches")


@app.after_request
def drop_index_after_change(resp):
    if (request.method in ("POST", "PUT", "DELETE", "PATCH") and request.path.startswith("/api/") and resp.status_code < 400
            and not request.path.startswith(NO_INDEX_DROP) and not request.path.endswith("-cache")):
        try:
            STATE_DIR.mkdir(parents=True, exist_ok=True)
            (STATE_DIR / "index-gen").write_text(uuid.uuid4().hex)
        except OSError:
            pass
    return resp


def _cached(key, build):
    """build() once per INDEX_SECONDS (and per change made through the app); concurrent callers share one build."""
    def fresh():
        hit = _index_cache.get(key)
        if hit and hit[0] == _index_marker() and time.monotonic() - hit[1] < INDEX_SECONDS:
            return hit[2]
    if INDEX_SECONDS <= 0:
        return build()
    with _index_guard:
        got = fresh()
    if got is not None:
        return got
    with _index_guard:
        build_lock = _index_builds.setdefault(key, threading.Lock())   # one build per key: a slow walk of one folder holds up nothing else
    with build_lock:
        with _index_guard:
            got = fresh()
        if got is not None:
            return got
        marker = _index_marker()
        value = build()
        with _index_guard:
            for old in [k for k, v in _index_cache.items() if v[0] != marker]:   # listings from before the last change are dead weight
                del _index_cache[old]
            if len(_index_cache) >= 4:
                _index_cache.pop(min(_index_cache, key=lambda k: _index_cache[k][1]), None)
            _index_cache[key] = (marker, time.monotonic(), value)
        return value


def _file_index():
    """([(path, mtime, ctime) of each file], scan state), from the cache when it is fresh."""
    roots = tuple(str(r) for r in _search_roots())

    def build():
        it, state = _walk_roots()
        files = []
        for path, de in it:
            try:
                if de.is_dir(follow_symlinks=False):
                    continue
                st = de.stat(follow_symlinks=False)
            except OSError:
                continue
            files.append((str(path), st.st_mtime, st.st_ctime))
        return files, state
    files, state = _cached(("files", roots, _config_stamp()), build)
    return files, dict(state)


def _walk_roots(cancel=None, seconds=None, entries=None, scan=True, prune=None):
    """Scan every search root. The entry budget is per root, so one large root
    cannot starve the ones after it; the deadline covers the whole scan."""
    deadline = time.monotonic() + (seconds or MAX_WALK_SECONDS)
    state = {"timed_out": False}
    # Only an allowlist entry's own folder can differ from its parent in what
    # it grants, so the answer is worked out once per folder, not per file.
    entry_paths = {str(e.path) for e in get_folders()}
    by_parent = {}

    def readable(path, de):
        if de.path in entry_paths:
            return _readable(path)
        parent = os.path.dirname(de.path)
        if parent not in by_parent:
            by_parent[parent] = _readable(Path(parent))
        return by_parent[parent]

    def gen():
        n = 0
        for root in _search_roots():
            budget = [entries or MAX_WALK_ENTRIES]
            for path, de in walk(root, deadline, budget, scan=scan, prune=prune):
                n += 1
                if cancel is not None and n % 1000 == 0 and cancel():
                    state["cancelled"] = True
                    return
                if readable(path, de):
                    yield path, de
            if budget[0] < 0:
                state["timed_out"] = True
        if time.monotonic() > deadline:
            state["timed_out"] = True
    return gen(), state


@app.route("/api/search-names")
def api_search_names():
    q = request.args.get("q", "").strip().lower()
    if not q:
        abort(400, "missing q")
    use_glob = any(c in q for c in "*?[")
    it, state = _walk_roots(_search_cancel())
    matches = []
    for path, _de in it:
        name = path.name.lower()
        if fnmatch.fnmatchcase(name, q) if use_glob else q in name:
            matches.append(entry_info(path))
            if len(matches) >= MAX_RESULTS:
                return jsonify(matches=matches, truncated=True, timed_out=state["timed_out"], cancelled=bool(state.get("cancelled")))
    return jsonify(matches=matches, truncated=False, timed_out=state["timed_out"], cancelled=bool(state.get("cancelled")))


MAX_SEARCH_TOTAL_BYTES = _env_int("PCMANFM_MAX_SEARCH_TOTAL_BYTES", 1024 * 1024 * 1024)


def _content_matches(needle, it, state, cancel):
    """Yield ("match", {...}) as lines are found, then one ("done", summary). A search reads at most
    MAX_SEARCH_TOTAL_BYTES in all, and stops when its caller does (cancel) or the client has gone."""
    matches, scanned, read = 0, 0, 0
    summary = {"truncated": False, "bytes_capped": False}
    for path, de in it:
        if cancel is not None and cancel():
            summary["cancelled"] = True
            break
        try:
            # follow_symlinks=False: a link must not let a search read outside the allowlist.
            if not de.is_file(follow_symlinks=False) or de.stat(follow_symlinks=False).st_size > MAX_SEARCH_FILE_BYTES:
                continue
            with open(path, "rb") as fh:
                data = fh.read()
        except OSError:
            continue
        read += len(data)
        if b"\x00" in data[:8192]:
            if read > MAX_SEARCH_TOTAL_BYTES:
                summary["bytes_capped"] = True
                break
            continue
        scanned += 1
        for n, line in enumerate(data.decode("utf-8", errors="replace").splitlines(), 1):
            if needle in line.lower():
                matches += 1
                yield "match", {"path": str(path), "line": n, "text": line.strip()[:300]}
                if matches >= MAX_RESULTS:
                    summary["truncated"] = True
                    break
        if summary["truncated"]:
            break
        if read > MAX_SEARCH_TOTAL_BYTES:
            summary["bytes_capped"] = True
            break
    summary.update(files_scanned=scanned, timed_out=state["timed_out"] or summary["bytes_capped"],
                   cancelled=bool(summary.get("cancelled") or state.get("cancelled")))
    yield "done", summary


@app.route("/api/search")
def api_search():
    """Content search. With `stream=1` the answer is one JSON object per line, matches as they are found and a last
    {"done": true, ...} line: the page shows them at once, and a closed connection stops the scan. Without it, one
    JSON object as before."""
    q = request.args.get("q", "")
    if not q.strip():
        abort(400, "missing q")
    needle = q.lower()
    it, state = _walk_roots(_search_cancel())
    events = _content_matches(needle, it, state, _search_cancel())
    if request.args.get("stream") == "1":
        def lines():
            try:
                for kind, item in events:
                    yield json.dumps(item if kind == "match" else {"done": True, **item}) + "\n"
            finally:
                events.close()
        return Response(stream_with_context(lines()), mimetype="application/x-ndjson", headers={"X-Accel-Buffering": "no", "Cache-Control": "no-store"})
    matches, summary = [], {}
    for kind, item in events:
        if kind == "match":
            matches.append(item)
        else:
            summary = item
    return jsonify(matches=matches, **summary)


# --------------------------------------------------- Find Files (Advanced)
MAX_FIND_RESULTS = _env_int("PCMANFM_MAX_FIND_RESULTS", 5000)
MAX_FIND_SECONDS = float(os.environ.get("PCMANFM_MAX_FIND_SECONDS", "60"))
MAX_FIND_ENTRIES = _env_int("PCMANFM_MAX_FIND_ENTRIES", 500000)
MAX_FIND_FILE_BYTES = _env_int("PCMANFM_MAX_FIND_FILE_BYTES", 32 * 1024 * 1024)
MAX_FIND_TOTAL_BYTES = _env_int("PCMANFM_MAX_FIND_TOTAL_BYTES", 4 * 1024 * 1024 * 1024)
FIND_DOC_ZIPS = {".docx": ("word/document.xml",), ".odt": ("content.xml",), ".ods": ("content.xml",), ".odp": ("content.xml",),
                 ".xlsx": ("xl/sharedStrings.xml",), ".pptx": ()}
MAX_SAVED_SEARCHES = 200


def _find_list(name, limit=200):
    """A comma- or space-separated query value as a list of lowercase words."""
    return [w for w in re.split(r"[,\s]+", request.args.get(name, "").lower()) if w][:limit]


def _find_flag(name, default=False):
    v = request.args.get(name)
    return default if v is None else v.lower() in ("1", "true", "yes", "on")


def _find_number(name):
    raw = request.args.get(name, "").strip()
    if not raw:
        return None
    try:
        return float(raw)
    except ValueError:
        abort(400, f"invalid {name}")


def _find_day(name, end=False):
    raw = request.args.get(name, "").strip()
    if not raw:
        return None
    try:
        t = datetime.datetime.fromisoformat(raw)
    except ValueError:
        abort(400, f"invalid {name}")
    return t.timestamp() + (86400 if end and len(raw) <= 10 else 0)


def _find_regex(text, regex, word, case):
    body = text if regex else re.escape(text)
    if word:
        body = rf"(?<!\w)(?:{body})(?!\w)"
    try:
        return re.compile(body, 0 if case else re.IGNORECASE)
    except re.error as e:
        abort(400, f"invalid pattern {text!r}: {e}")


def _gitignore_prune(root):
    """A prune() that leaves out what the .gitignore files from `root` down name. Plain patterns only: `*`, `?`, `[…]`;
    a `/` inside a pattern anchors it to that file's folder, a trailing `/` means folders only; `!` re-includes are not honoured."""
    cache = {}

    def rules(folder):
        if folder not in cache:
            out = []
            try:
                for line in Path(folder, ".gitignore").read_text(errors="replace").splitlines():
                    line = line.strip()
                    if not line or line.startswith(("#", "!")):
                        continue
                    out.append((line.endswith("/"), line.strip("/"), "/" in line.rstrip("/")))
            except OSError:
                pass
            cache[folder] = out
        return cache[folder]

    def prune(de, is_dir):
        folder = os.path.dirname(de.path)
        while True:
            for only_dir, pat, anchored in rules(folder):
                if only_dir and not is_dir:
                    continue
                if fnmatch.fnmatchcase(de.path[len(folder) + 1:], pat) if anchored else fnmatch.fnmatchcase(de.name, pat):
                    return True
            if folder == root or len(folder) <= 1:
                return False
            folder = os.path.dirname(folder)
    return prune


def _find_document_text(path, ext):
    """Plain text of a PDF or an office document, or None when it cannot be read (no pdftotext, a damaged file)."""
    try:
        if ext == ".pdf":
            exe = shutil.which("pdftotext")
            if not exe:
                return None
            r = subprocess.run([exe, "-q", "-enc", "UTF-8", str(path), "-"], capture_output=True, timeout=30)
            return r.stdout.decode("utf-8", errors="replace") if r.returncode == 0 else None
        with zipfile.ZipFile(path) as z:
            names = FIND_DOC_ZIPS[ext] or tuple(sorted(n for n in z.namelist() if re.fullmatch(r"ppt/slides/slide\d+\.xml", n)))
            parts = [z.read(n).decode("utf-8", errors="replace") for n in names if z.getinfo(n).file_size <= MAX_FIND_FILE_BYTES]
        xml = re.sub(r"</(?:w:p|text:p|text:h|a:p|si|row)>", "\n", "\n".join(parts))
        text = re.sub(r"<[^>]+>", "", xml)
        return text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", '"').replace("&apos;", "'").replace("&amp;", "&")
    except (OSError, subprocess.SubprocessError, zipfile.BadZipFile, KeyError, ValueError):
        return None


def _find_events(q, it, state):
    """Yield ("match", {...}) per file or folder that passes every filter, then one ("done", summary)."""
    matches, scanned, read = 0, 0, 0
    summary = {"truncated": False, "bytes_capped": False}
    for path, de in it:
        try:
            is_dir = de.is_dir(follow_symlinks=False)
            if (q["type"] == "file" and is_dir) or (q["type"] == "dir" and not is_dir) or (q["terms"] and is_dir):
                continue
            name = de.name if q["name_cs"] else de.name.lower()
            if q["name"] is not None and not q["name"](name):
                continue
            ext = path.suffix.lower().lstrip(".")
            if is_dir and q["ext"]:
                continue
            if not is_dir and ((q["ext"] and ext not in q["ext"]) or ext in q["xext"]):
                continue
            st = de.stat(follow_symlinks=False)
            if (q["min"] is not None or q["max"] is not None) and is_dir:
                continue
            if (q["min"] is not None and st.st_size < q["min"]) or (q["max"] is not None and st.st_size > q["max"]):
                continue
            if (q["after"] is not None and st.st_mtime < q["after"]) or (q["before"] is not None and st.st_mtime >= q["before"]):
                continue
        except OSError:
            continue
        hit = entry_info(path, de)
        if q["terms"]:
            doc = q["docs"] and ("." + ext) in (".pdf", *FIND_DOC_ZIPS)
            if st.st_size > MAX_FIND_FILE_BYTES:
                continue
            try:
                if doc:
                    text = _find_document_text(path, "." + ext)
                    if text is None:
                        continue
                    read += st.st_size
                else:
                    with open(path, "rb") as fh:
                        data = fh.read()
                    read += len(data)
                    if b"\x00" in data[:8192]:
                        if read > MAX_FIND_TOTAL_BYTES:
                            summary["bytes_capped"] = True
                            break
                        continue
                    text = data.decode("utf-8", errors="replace")
            except OSError:
                continue
            scanned += 1
            seen, first, count = set(), None, 0
            for n, line in enumerate(text.splitlines(), 1):
                for i, rx in enumerate(q["terms"]):
                    if rx.search(line):
                        seen.add(i)
                        count += 1
                        if first is None:
                            first = (n, line.strip()[:300])
            if not seen or (q["all"] and len(seen) < len(q["terms"])):
                if read > MAX_FIND_TOTAL_BYTES:
                    summary["bytes_capped"] = True
                    break
                continue
            hit.update(line=None if doc else first[0], text=first[1], hits=count)
        matches += 1
        yield "match", hit
        if matches >= MAX_FIND_RESULTS:
            summary["truncated"] = True
            break
        if read > MAX_FIND_TOTAL_BYTES:
            summary["bytes_capped"] = True
            break
    summary.update(files_scanned=scanned, timed_out=state["timed_out"] or summary["bytes_capped"], cancelled=bool(state.get("cancelled")))
    yield "done", summary


def _find_query():
    terms = [t for t in request.args.getlist("t") if t.strip()][:30]
    regex, word, case = _find_flag("regex"), _find_flag("word"), _find_flag("cs")
    name_text, name_mode = request.args.get("name", "").strip(), request.args.get("name_mode", "contains")
    name_cs = _find_flag("name_cs")
    name = None
    if name_text:
        needle = name_text if name_cs else name_text.lower()
        if name_mode == "glob":
            pats = [p for p in re.split(r"[,\s]+", needle) if p]
            name = lambda n: any(fnmatch.fnmatchcase(n, p) for p in pats)
        elif name_mode == "regex":
            rx = _find_regex(name_text, True, False, name_cs)
            name = lambda n: rx.search(n) is not None
        elif name_mode == "contains":
            name = lambda n: needle in n
        else:
            abort(400, "invalid name_mode")
    q = {"terms": [_find_regex(t, regex, word, case) for t in terms], "all": _find_flag("all"), "name": name, "name_cs": name_cs,
         "ext": {e.lstrip(".") for e in _find_list("ext")}, "xext": {e.lstrip(".") for e in _find_list("xext")},
         "type": request.args.get("type", "any"), "min": _find_number("min_kb"), "max": _find_number("max_kb"),
         "after": _find_day("after"), "before": _find_day("before", end=True), "docs": _find_flag("docs")}
    if q["type"] not in ("any", "file", "dir"):
        abort(400, "invalid type")
    for k in ("min", "max"):
        if q[k] is not None:
            q[k] *= 1024
    if not (q["terms"] or name or q["ext"] or q["xext"] or q["type"] != "any" or any(q[k] is not None for k in ("min", "max", "after", "before"))):
        abort(400, "give at least one filter")
    return q


@app.route("/api/find")
def api_find():
    """Find Files (Advanced). Streams one JSON object per line (a last {"done": true, ...}) when `stream=1`. Filters: name
    (`name`, `name_mode` contains|glob|regex, `name_cs`), content (repeated `t`, with `all`, `regex`, `word`, `cs`, and
    `docs` to read PDF/office documents too), `ext`, `xext`, `xdir`, `type`, `min_kb`, `max_kb`, `after`, `before`,
    `hidden` (default on), `gitignore`, `everything` (also build/vendor folders). A file or folder must pass all of them."""
    q = _find_query()
    xdir = set(_find_list("xdir"))
    hidden = _find_flag("hidden", True)
    roots = _search_roots()
    git = _gitignore_prune(str(roots[0])) if _find_flag("gitignore") and len(roots) == 1 else None

    def prune(de, is_dir):
        if is_dir and de.name.lower() in xdir:
            return True
        if not hidden and de.name.startswith("."):
            return True
        return git is not None and git(de, is_dir)
    _heavy_acquire()
    try:
        it, state = _walk_roots(_search_cancel(), seconds=MAX_FIND_SECONDS, entries=MAX_FIND_ENTRIES, scan=not _find_flag("everything"), prune=prune)
        events = _find_events(q, it, state)
    except BaseException:
        _heavy_gate.release()
        raise
    if request.args.get("stream") == "1":
        def lines():
            try:
                for kind, item in events:
                    yield json.dumps(item if kind == "match" else {"done": True, **item}) + "\n"
            finally:
                events.close()
                _heavy_gate.release()
        return Response(stream_with_context(lines()), mimetype="application/x-ndjson", headers={"X-Accel-Buffering": "no", "Cache-Control": "no-store"})
    try:
        matches, summary = [], {}
        for kind, item in events:
            if kind == "match":
                matches.append(item)
            else:
                summary = item
    finally:
        _heavy_gate.release()
    return jsonify(matches=matches, **summary)


def _saved_searches():
    try:
        data = json.loads((STATE_DIR / "saved-searches.json").read_text())
    except (OSError, ValueError):
        return []
    return [s for s in data if isinstance(s, dict) and isinstance(s.get("name"), str) and isinstance(s.get("params"), dict)] if isinstance(data, list) else []


@app.route("/api/saved-searches")
def api_saved_searches():
    return jsonify(_saved_searches())


@app.route("/api/saved-searches", methods=["PUT"])
def api_saved_searches_put():
    """{"add": {"name", "params"}} saves (replacing one of the same name); {"remove": "name"} forgets. Params are the
    /api/find query values, kept as the page sent them."""
    data = request.get_json(silent=True)
    if not isinstance(data, dict):
        abort(400, "expected an object")
    with _file_lock(_lock_path("saved-searches.json")):
        items = _saved_searches()
        add, remove = data.get("add"), data.get("remove")
        if isinstance(remove, str):
            items = [s for s in items if s["name"] != remove]
        if add is not None:
            ok = (isinstance(add, dict) and isinstance(add.get("name"), str) and 0 < len(add["name"].strip()) <= 80
                  and isinstance(add.get("params"), dict) and len(json.dumps(add["params"])) <= 8192)
            if not ok:
                abort(400, "add needs a name and params")
            items = [s for s in items if s["name"] != add["name"].strip()]
            items.append({"name": add["name"].strip(), "params": add["params"]})
        if len(items) > MAX_SAVED_SEARCHES:
            abort(400, "too many saved searches")
        STATE_DIR.mkdir(parents=True, exist_ok=True)
        tmp = STATE_DIR / f".saved-searches.{uuid.uuid4().hex}.tmp"
        tmp.write_text(json.dumps(items))
        os.replace(tmp, STATE_DIR / "saved-searches.json")
    return jsonify(items)


# ------------------------------------------------------------ duplicate files
MAX_DUP_SECONDS = float(os.environ.get("PCMANFM_MAX_DUP_SECONDS", "60"))
DUP_HEAD_BYTES = 64 * 1024


class _HashTimeout(Exception):
    pass


def _hash_file(path, limit=None, deadline=None):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        if limit is not None:
            digest.update(fh.read(limit))
        else:
            for chunk in iter(lambda: fh.read(1024 * 1024), b""):
                digest.update(chunk)
                if deadline is not None and time.monotonic() > deadline:
                    raise _HashTimeout()
    return digest.hexdigest()


@app.route("/api/duplicates")
@heavy
def api_duplicates():
    """Files in a folder (and below) with identical content: same size, then the same first 64 KB, then the same
    SHA-256. Hard links to one file are not copies and are left out. Biggest savings first; bounded by time."""
    raw = request.args.get("path", "")
    if not raw:
        abort(400, "missing path")
    try:
        min_bytes = max(1, int(request.args.get("min_bytes", "1024")))
    except ValueError:
        abort(400, "invalid min_bytes")
    it, state = _walk_roots(_search_cancel())
    deadline = time.monotonic() + MAX_DUP_SECONDS
    by_size, seen_inodes, scanned = {}, set(), 0
    for path, de in it:
        try:
            if not de.is_file(follow_symlinks=False):
                continue
            st = de.stat(follow_symlinks=False)
        except OSError:
            continue
        scanned += 1
        if st.st_size < min_bytes or (st.st_dev, st.st_ino) in seen_inodes:
            continue
        seen_inodes.add((st.st_dev, st.st_ino))
        by_size.setdefault(st.st_size, []).append((str(path), st.st_mtime))
    candidates = sorted(((size, files) for size, files in by_size.items() if len(files) > 1), key=lambda g: -g[0] * (len(g[1]) - 1))
    groups, hashed_out = [], False
    for size, files in candidates:
        if time.monotonic() > deadline:
            hashed_out = True
            break
        by_head = {}
        for path, mtime in files:
            try:
                by_head.setdefault(_hash_file(path, DUP_HEAD_BYTES), []).append((path, mtime))
            except OSError:
                continue
        for same_head in by_head.values():
            if len(same_head) < 2:
                continue
            by_full = {}
            for path, mtime in same_head:
                if time.monotonic() > deadline:
                    hashed_out = True
                    break
                try:
                    by_full.setdefault(_hash_file(path, deadline=deadline), []).append((path, mtime))
                except _HashTimeout:
                    hashed_out = True
                    break
                except OSError:
                    continue
            for digest, same in by_full.items():
                if len(same) > 1:
                    same.sort(key=lambda f: (f[1], f[0]))
                    groups.append({"sha256": digest, "size": size, "count": len(same), "wasted": size * (len(same) - 1),
                                   "files": [{"path": p, "name": os.path.basename(p), "mtime": m} for p, m in same]})
    groups.sort(key=lambda g: -g["wasted"])
    return jsonify(groups=groups[:MAX_RESULTS], group_count=len(groups), truncated=len(groups) > MAX_RESULTS,
                   wasted=sum(g["wasted"] for g in groups), files_scanned=scanned,
                   timed_out=state["timed_out"] or hashed_out, cancelled=bool(state.get("cancelled")))


def _time_window_entries(lo, hi, field="mtime"):
    """(the newest MAX_RESULTS entries in the window, how many matched, scan state). Only a time and a path are kept
    for each match; the rest of the description is made for the few that are shown."""
    files, state = _file_index()
    hits = [(c if field == "ctime" else m, path) for path, m, c in files if lo <= (c if field == "ctime" else m) <= hi]
    hits.sort(key=lambda h: h[0], reverse=True)
    entries = []
    for _stamp, path in hits[:MAX_RESULTS]:
        try:
            entries.append(entry_info(Path(path)))
        except OSError:
            continue
    return entries, len(hits), state


@app.route("/api/recent")
def api_recent():
    try:
        hours = max(0.1, min(24 * 365, float(request.args.get("hours", "24"))))
    except ValueError:
        abort(400, "invalid hours")
    field = "ctime" if request.args.get("field") == "ctime" else "mtime"
    now = time.time()
    entries, matched, state = _time_window_entries(now - hours * 3600, now + 60, field)
    return jsonify(entries=entries, matched=matched, truncated=matched > MAX_RESULTS, timed_out=state["timed_out"])


def _parse_when(value, end=False):
    try:
        return float(value)
    except ValueError:
        pass
    try:
        t = time.mktime(time.strptime(value, "%Y-%m-%d"))
    except ValueError:
        abort(400, "dates must be YYYY-MM-DD or epoch seconds")
    return t + 86399 if end else t


def _capture_window_entries(lo_day, hi_day):
    """Photos and videos whose own capture date (EXIF / QuickTime) falls on or
    between two days, newest first. The file system's date is no use here: it
    is usually when the file was copied onto this machine. Capture dates are
    read a folder at a time through the same cache as the capture-date sort."""
    lo, hi = lo_day + "T00:00:00", hi_day + "T23:59:59"
    files, state = _file_index()
    by_folder = {}
    for path, _m, _c in files:
        folder, name = os.path.split(path)
        if media_kind(name) in ("image", "video"):
            by_folder.setdefault(folder, []).append(name)
    deadline = time.monotonic() + MAX_WALK_SECONDS
    entries = []
    for folder, names in by_folder.items():
        if time.monotonic() > deadline:
            state["timed_out"] = True
            break
        try:
            dates = folder_capture_dates(Path(folder))
        except OSError:
            continue
        for name in names:
            taken = dates.get(name)
            if taken and lo <= taken <= hi:
                info = entry_info(Path(folder) / name)
                info["capture"] = taken
                entries.append(info)
    entries.sort(key=lambda e: e["capture"], reverse=True)
    return entries, state


def _day(value, what):
    try:
        time.strptime(value, "%Y-%m-%d")
    except ValueError:
        abort(400, f"{what} must be a day like 2019-07-31")
    return value


@app.route("/api/by-date")
def api_by_date():
    """Files by date. `field=capture` asks for photos and videos by the date
    they were taken (whole days, YYYY-MM-DD, both ends included); anything
    else is the file's modification time, as before."""
    if request.args.get("field") == "capture":
        lo = _day(request.args.get("from") or "1900-01-01", "from")
        hi = _day(request.args.get("to") or time.strftime("%Y-%m-%d"), "to")
        if hi < lo:
            abort(400, "to is before from")
        entries, state = _capture_window_entries(lo, hi)
        return jsonify(entries=entries[:MAX_RESULTS], matched=len(entries), truncated=len(entries) > MAX_RESULTS,
                       timed_out=state["timed_out"], field="capture")
    lo = _parse_when(request.args.get("from", "0"))
    hi = _parse_when(request.args.get("to", str(time.time() + 60)), end=True)
    entries, matched, state = _time_window_entries(lo, hi)
    return jsonify(entries=entries, matched=matched, truncated=matched > MAX_RESULTS, timed_out=state["timed_out"], field="mtime")


# What each subfolder of a folder holds somewhere beneath it, by kind: the
# file-type filter hides the folders that lead to nothing of that kind.
FOLDER_KINDS = frozenset({"image", "video", "audio", "document", "text", "archive"})
MAX_FOLDER_TYPES_ENTRIES = _env_int("PCMANFM_MAX_FOLDER_TYPES_ENTRIES", 20000)


def _kind_of_name(name):
    kind = media_kind(name)
    return "document" if kind == "pdf" else kind


@app.route("/api/folder-types")
def api_folder_types():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_dir():
        abort(400, "not a folder")
    skip_paths, skip_names = _scan_skips(resolved)
    deadline = time.monotonic() + MAX_WALK_SECONDS
    folders, truncated, timed_out = {}, False, False
    try:
        children = sorted(os.scandir(resolved), key=lambda d: d.name.lower())
    except OSError:
        children = []
    for child in children:
        if hidden_from_walk(child.name) or not child.is_dir(follow_symlinks=False):
            continue
        if child.name.lower() in skip_names or child.path in skip_paths or not path_allowed(Path(child.path)):
            continue
        found, budget = set(), [MAX_FOLDER_TYPES_ENTRIES]
        for _path, de in walk(Path(child.path), deadline, budget, scan=True):
            if de.is_file(follow_symlinks=False):
                kind = _kind_of_name(de.name)
                if kind in FOLDER_KINDS:
                    found.add(kind)
                    if found == FOLDER_KINDS:
                        break
        if budget[0] < 0:
            truncated = True
        if time.monotonic() > deadline:
            timed_out = True
        folders[child.name] = sorted(found)
        if timed_out:
            break
    return jsonify(path=str(resolved), folders=folders, truncated=truncated, timed_out=timed_out)


# ----------------------------------------------------------------- writing

def atomic_write(dest, data, mode=None):
    fd, tmp = tempfile.mkstemp(prefix=".pcmanfm-", dir=dest.parent)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
        if mode is not None:
            os.chmod(tmp, mode)
        os.replace(tmp, dest)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise


@app.route("/api/write", methods=["POST"])
def api_write():
    body = body_json()
    content = body.get("content")
    if not isinstance(content, str):
        abort(400, "content must be a string")
    data = content.encode("utf-8")
    if len(data) > MAX_WRITE_BYTES:
        abort(413, "content too large")
    resolved, _ = resolve(body.get("path", ""), "write")
    valid_name(resolved.name)
    if resolved.is_dir():
        abort(400, "path is a folder")
    if not resolved.parent.is_dir():
        abort(404, "parent folder does not exist")
    if body.get("create") and exists(resolved):
        abort(409, "a file with that name already exists")
    if body.get("expected_mtime") is not None and not body.get("create"):
        if not resolved.exists():
            abort(409, "the file was removed since it was opened")
        if not _mtime_matches(resolved, body["expected_mtime"]):
            abort(409, "the file changed on disk since it was opened")
    before = resolved.stat() if resolved.exists() else None
    mode = stat_mod.S_IMODE(before.st_mode) if before else 0o644
    atomic_write(resolved, data, mode)
    if before is not None:
        # Two saves inside one clock tick get the same timestamp, and the
        # "changed since you opened it" check (expected_mtime) would miss the
        # second. Make every save visibly newer than the file it replaced.
        after = resolved.stat()
        if after.st_mtime_ns <= before.st_mtime_ns:
            os.utime(resolved, ns=(after.st_atime_ns, before.st_mtime_ns + 1_000_000))
    return jsonify(status="ok", path=str(resolved), mtime=resolved.stat().st_mtime)


# ------------------------------------------------- edit grant for WebMacDown (R194)
# WebMacDown (another app, behind the same login) reads and saves text files here on the visitor's behalf. The visitor
# makes a token in Tools > Editor Tokens and pastes it into WebMacDown; only a hash is kept here, with an expiry and a
# revoked flag. Making, listing and cancelling tokens needs the login proxy's Remote-User header, which WebMacDown never
# sends, so it cannot make tokens for itself (the proxy is the only login this app has).

EXT_TOKENS_FILE = "ext-tokens.json"
EXT_TTLS = {"24h": 24 * 3600, "30d": 30 * 24 * 3600}
EXT_SCOPES = ("read", "write")


def _ext_load():
    try:
        data = json.loads((STATE_DIR / EXT_TOKENS_FILE).read_text())
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def _ext_store(tokens):
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    tmp = STATE_DIR / f".{EXT_TOKENS_FILE}.{uuid.uuid4().hex}.tmp"
    tmp.write_text(json.dumps(tokens))
    os.chmod(tmp, 0o600)
    os.replace(tmp, STATE_DIR / EXT_TOKENS_FILE)


def _ext_hash(token):
    return hashlib.sha256(token.encode()).hexdigest()


def _ext_login():
    if not request.headers.get("Remote-User"):
        abort(403, "token management needs a signed-in visitor")


def _ext_bearer(need="read"):
    """Abort unless the request carries a live token that allows `need`; fail closed on anything else."""
    auth = request.headers.get("Authorization", "")
    token = auth[7:].strip() if auth[:7].lower() == "bearer " else ""
    if not token:
        abort(401, "a token is required")
    digest, now = _ext_hash(token), time.time()
    for entry in _ext_load().values():
        if hmac.compare_digest(entry.get("hash", ""), digest):
            if entry.get("revoked") or entry.get("expires", 0) <= now:
                abort(401, "the token is expired or cancelled")
            if need == "write" and entry.get("scope") != "write":
                abort(403, "this token can only read")
            return entry
    abort(401, "unknown token")


def _ext_in_scope(entry, raw_path):
    """A token tied to a folder reaches only files at or below it."""
    folder = entry.get("folder")
    if not folder:
        return
    resolved, _ = resolve(raw_path, "read", link=True)
    if resolved != Path(folder) and Path(folder) not in resolved.parents:
        abort(403, "this token is limited to " + folder)


@app.route("/api/ext/tokens", methods=["GET", "POST"])
def api_ext_tokens():
    _ext_login()
    with _file_lock(_lock_path("ext-tokens")):
        tokens = _ext_load()
        if request.method == "POST":
            body = request.get_json(silent=True) or {}
            ttl = EXT_TTLS.get(body.get("ttl"))
            if ttl is None:
                abort(400, "ttl must be 24h or 30d")
            scope = body.get("scope")
            if scope not in EXT_SCOPES:
                abort(400, "scope must be read or write")
            folder = None
            if body.get("folder"):
                # A token tied to one folder: it can only reach files at or below it (the allowlist still applies on top).
                where, _ = resolve(body["folder"], "read")
                if not where.is_dir():
                    abort(400, "folder must be a folder")
                folder = str(where)
            token, now = uuid.uuid4().hex + uuid.uuid4().hex, time.time()
            # Ended and cancelled tokens are of no use; keep them a day (a late "cancelled" answer), then drop them.
            tokens = {k: e for k, e in tokens.items() if max(e.get("revoked_at", 0) if e.get("revoked") else 0, e["expires"]) > now - 86400}
            tid = uuid.uuid4().hex[:12]
            tokens[tid] = {"hash": _ext_hash(token), "created": now, "expires": now + ttl, "scope": scope, "revoked": False, **({"folder": folder} if folder else {})}
            _ext_store(tokens)
            return jsonify(id=tid, token=token, created=now, expires=now + ttl, scope=scope, folder=folder)
        now = time.time()
        return jsonify(tokens=[{"id": tid, "created": e["created"], "expires": e["expires"], "scope": e.get("scope", "read"), "folder": e.get("folder")}
                               for tid, e in sorted(tokens.items(), key=lambda kv: kv[1]["created"])
                               if not e.get("revoked") and e["expires"] > now])


@app.route("/api/ext/tokens/<tid>", methods=["DELETE"])
def api_ext_token_revoke(tid):
    _ext_login()
    with _file_lock(_lock_path("ext-tokens")):
        tokens = _ext_load()
        if tid not in tokens:
            abort(404, "no such token")
        tokens[tid]["revoked"] = True
        tokens[tid]["revoked_at"] = time.time()
        _ext_store(tokens)
    return jsonify(status="ok")


@app.route("/api/ext/ping")
def api_ext_ping():
    """Lets WebMacDown check a pasted token and learn when it ends."""
    entry = _ext_bearer()
    return jsonify(status="ok", expires=entry["expires"], scope=entry.get("scope", "read"), folder=entry.get("folder"))


@app.route("/api/ext/read")
def api_ext_read():
    _ext_in_scope(_ext_bearer(), request.args.get("path", ""))
    resp = api_read()
    data = resp.get_json()
    # Saving back a cut-off or lossily decoded file would damage it, so those are not offered for editing.
    if data["truncated"]:
        abort(413, "the file is too large to edit here")
    if data["lossy"] or data["encoding"] != "utf-8":
        abort(415, "only UTF-8 text can be edited here")
    return jsonify(path=data["path"], content=data["content"], mtime=data["mtime"])


@app.route("/api/ext/write", methods=["POST"])
def api_ext_write():
    entry = _ext_bearer("write")
    body = body_json()
    _ext_in_scope(entry, body.get("path", ""))
    if body.get("expected_mtime") is None:
        abort(400, "expected_mtime is required")
    if body.get("create"):
        abort(400, "creating files is not available here")
    resolved, _ = resolve(body.get("path", ""), "write")
    if not resolved.is_file():
        abort(404, "the file no longer exists")
    return api_write()


@app.route("/api/mkdir", methods=["POST"])
def api_mkdir():
    body = body_json()
    parent, _ = resolve(body.get("path", ""), "write")
    if not parent.is_dir():
        abort(400, "not a folder")
    target = parent / valid_name(body.get("name"))
    require_target_writable(target)
    if exists(target):
        abort(409, "a file or folder with that name already exists")
    target.mkdir()
    return jsonify(status="ok", path=str(target))


def _source(raw, perm):
    """A file/folder/link about to be moved, copied or removed."""
    resolved, entry = resolve(raw, perm, link=True)
    if not exists(resolved):
        abort(404, "not found")
    if is_root(resolved):
        abort(400, "an allowlisted root folder cannot be changed from here")
    return resolved, entry


def _dest_dir(raw):
    dest, _ = resolve(raw, "write")
    if not dest.is_dir():
        abort(400, "destination is not a folder")
    return dest


def _is_real_dir(path):
    return path.is_dir() and not path.is_symlink()


@app.route("/api/rename", methods=["POST"])
def api_rename():
    body = body_json()
    src, _ = _source(body.get("path", ""), "write")
    target = src.parent / valid_name(body.get("name"))
    if target == src:
        return jsonify(status="ok", path=str(src))
    if _is_real_dir(src):
        refuse_if_holds_entry(src)
    require_target_writable(target)
    if exists(target):
        abort(409, "a file or folder with that name already exists")
    os.rename(src, target)
    _state_paths_changed(str(src), str(target))
    return jsonify(status="ok", path=str(target), name=target.name)


def _settle_conflict(src, target, mode):
    """What to do when `target` already exists. Returns (target to write, or
    None to skip; a 409 response, or None). "replace" sends the existing file
    to the trash first, so it stays restorable; a folder is never replaced,
    on either side, because that would trade a whole tree for one name."""
    if mode not in ("error", "skip", "rename", "replace"):
        abort(400, "invalid on_conflict")
    if not exists(target):
        return target, None
    folder = _is_real_dir(target) or _is_real_dir(src)
    if mode == "skip":
        return None, None
    if mode == "rename":
        return target.parent / free_name(target.parent, target.name), None
    if mode == "replace" and not folder:
        resolve(str(target), "delete", link=True)
        move_to_trash(target)
        return target, None
    message = "a folder is never replaced: keep both or skip" if mode == "replace" else f"{target.name} already exists in the destination"
    return None, (jsonify(error=message, conflict=target.name, is_dir=folder), 409)


def _move_source(raw):
    """R452 — moving needs the folder's "move" permission (which defaults to "delete"), so a folder can let things
    leave without letting them be deleted (e.g. ~: move on, delete off)."""
    return _source(raw, "move")[0]


@app.route("/api/move", methods=["POST"])
def api_move():
    body = body_json()
    # Moving out of a folder removes it there: delete at the source, write at the destination.
    dest = _dest_dir(body.get("dest_dir", ""))
    src = _move_source(body.get("src", ""))
    if _is_real_dir(src):
        require_tree_perm(src, "move")
        refuse_if_holds_entry(src)
        if dest == src or src in dest.parents:
            abort(400, "cannot move a folder into itself")
    target = dest / valid_name(src.name)
    if target == src:
        return jsonify(status="ok", path=str(src))
    require_target_writable(target)
    target, refusal = _settle_conflict(src, target, body.get("on_conflict", "error"))
    if refusal:
        return refusal
    if target is None:
        return jsonify(status="skipped", path=str(src))
    require_target_writable(target)
    shutil.move(str(src), str(target))
    _state_paths_changed(str(src), str(target))
    return jsonify(status="ok", path=str(target), name=target.name)


def _copy_item(src, target):
    """Copy one item; returns how many protected entries (denylisted names, unreadable nested folders) were left out."""
    left_out = []
    if _is_real_dir(src):
        shutil.copytree(src, target, symlinks=True, ignore=lambda d, names: copy_ignore(d, names, left_out))
    else:
        shutil.copy2(src, target, follow_symlinks=False)
    return len(left_out)


@app.route("/api/copy", methods=["POST"])
@heavy
def api_copy():
    body = body_json()
    src, _ = _source(body.get("src", ""), "read")
    dest = _dest_dir(body.get("dest_dir", ""))
    if _is_real_dir(src) and (dest == src or src in dest.parents):
        abort(400, "cannot copy a folder into itself")
    target = dest / valid_name(src.name)
    mode = body.get("on_conflict") or ("rename" if body.get("rename") else "error")
    if target == src and mode == "replace":
        abort(400, "a file cannot replace itself")
    require_target_writable(target)
    target, refusal = _settle_conflict(src, target, mode)
    if refusal:
        return refusal
    if target is None:
        return jsonify(status="skipped", path=str(src))
    require_target_writable(target)
    left_out = _copy_item(src, target)
    return jsonify(status="ok", path=str(target), name=target.name, left_out=left_out)


@app.route("/api/duplicate", methods=["POST"])
def api_duplicate():
    body = body_json()
    src, _ = _source(body.get("path", ""), "read")
    resolve(str(src.parent), "write")
    name = free_name(src.parent, src.name)
    require_target_writable(src.parent / name)
    left_out = _copy_item(src, src.parent / name)
    return jsonify(status="ok", path=str(src.parent / name), name=name, left_out=left_out)


def _stamp(path, mtime):
    try:
        # Keep the file's own modification time instead of "now".
        stamp = float(mtime) / 1000.0
        os.utime(path, (stamp, stamp))
    except (ValueError, OverflowError, OSError):
        pass


def _move_upload(stream, target, mtime):
    """Put a finished upload in place by renaming its spool file, when it is on the same disk as the folder. False
    when there is nothing to rename (a small upload, kept in memory) or the disks differ: the caller copies then."""
    spool = getattr(stream, "path", None)
    if spool is None:
        return False
    try:
        stream.flush()
        if os.stat(spool).st_dev != os.stat(target.parent).st_dev:
            return False
        os.chmod(spool, 0o644)
        _stamp(spool, mtime)
        os.replace(spool, target)
    except OSError as e:
        if e.errno == errno.EXDEV:
            return False
        raise
    stream.moved = True
    return True


@app.route("/api/upload", methods=["POST"])
def api_upload():
    dest = _dest_dir(request.form.get("path", ""))
    on_conflict = request.form.get("on_conflict", "error")
    if on_conflict not in ("error", "skip", "replace", "rename"):
        abort(400, "invalid on_conflict")
    files = request.files.getlist("files")
    rels = request.form.getlist("paths")
    mtimes = request.form.getlist("mtimes")
    plan, checked = [], set()
    for i, fs in enumerate(files):
        rel = rels[i] if i < len(rels) and rels[i] else (fs.filename or "")
        parts = [p for p in rel.replace("\\", "/").split("/") if p]
        if not parts:
            abort(400, "a file has no name")
        for part in parts:
            valid_name(part)
        target = dest.joinpath(*parts)
        require_writable_parent(target, checked)
        plan.append((fs, target, mtimes[i] if i < len(mtimes) else ""))
    targets = [t for _, t, _ in plan]
    if len(set(targets)) != len(targets):
        return jsonify(error="the same name appears twice in this upload", conflicts=sorted({t.name for t in targets if targets.count(t) > 1})), 409
    conflicts = [t for _, t, _ in plan if exists(t)]
    if any(_is_real_dir(c) for c in conflicts):
        # A file never replaces (or gets renamed around) a whole folder.
        return jsonify(error="a folder with that name already exists",
                       conflicts=[c.name for c in conflicts if _is_real_dir(c)]), 409
    if conflicts and on_conflict == "error":
        # Refuse the whole batch so an upload never half-applies.
        return jsonify(error="some files already exist", conflicts=[c.name for c in conflicts]), 409
    if conflicts and on_conflict == "replace":
        for c in conflicts:
            resolve(str(c), "delete", link=True)
    saved, replaced, skipped, results = [], [], [], []   # results: one per file, in the order sent (names alone can repeat across folders)
    for fs, target, mtime in plan:
        outcome = "uploaded"
        if exists(target):
            if on_conflict == "skip":
                skipped.append(target.name)
                results.append({"state": "skipped", "name": target.name})
                continue
            if on_conflict == "rename":
                target = target.parent / free_name(target.parent, target.name, style="number")
                outcome = "renamed"
            else:
                move_to_trash(target)
                replaced.append(target.name)
                outcome = "replaced"
        target.parent.mkdir(parents=True, exist_ok=True)
        if _move_upload(fs.stream, target, mtime):
            saved.append(str(target))
            results.append({"state": outcome, "name": target.name})
            continue
        fd, tmp = tempfile.mkstemp(prefix=".pcmanfm-", dir=target.parent)
        try:
            with os.fdopen(fd, "wb") as fh:
                shutil.copyfileobj(fs.stream, fh, 1024 * 1024)
            os.chmod(tmp, 0o644)
            _stamp(tmp, mtime)
            os.replace(tmp, target)
        except BaseException:
            Path(tmp).unlink(missing_ok=True)
            raise
        saved.append(str(target))
        results.append({"state": outcome, "name": target.name})
    for rel in request.form.getlist("empty_dirs"):
        parts = [valid_name(p) for p in rel.replace("\\", "/").split("/") if p]
        if parts:
            require_writable_parent(dest.joinpath(*parts) / "x", checked)
            dest.joinpath(*parts).mkdir(parents=True, exist_ok=True)
    return jsonify(status="ok", saved=saved, replaced=replaced, skipped=skipped, results=results)


# ----------------------------------------------------------------- sweeping
#
# Nothing the app makes for its own convenience may grow without end: converted
# previews are pruned by how long ago they were used and by total size, leftovers of
# killed workers go, expired trash goes (not only when somebody opens the trash can).

SWEEP_HOURS = float(os.environ.get("PCMANFM_SWEEP_HOURS", "6"))
# cache folder in the state folder: (days unused, megabytes)
CACHE_LIMITS = {"thumbs": (60, 1024), "video-poster": (30, 256), "heic-preview": (14, 512), "odf-preview": (14, 512),
                "anydoc-preview": (14, 256), "video-preview": (14, 2048), "capture-dates": (365, 64), "search-latest": (1, 1)}
_sweeper = {"started": False}
_sweeper_guard = threading.Lock()


def prune_cache(folder, days, megabytes, now=None):
    """Delete files not used for `days`, then the least recently used ones until the folder fits in `megabytes`."""
    now = now or time.time()
    files = []
    try:
        for f in folder.iterdir():
            try:
                st = f.stat()
            except OSError:
                continue
            if f.is_file():
                files.append((max(st.st_mtime, st.st_atime), st.st_size, f))
    except OSError:
        return 0
    removed = 0
    for used, _size, f in sorted(files, key=lambda x: x[0]):
        if now - used > days * 86400:
            f.unlink(missing_ok=True)
            removed += 1
    left = sorted(((u, sz, f) for u, sz, f in files if f.exists()), key=lambda x: x[0])
    total = sum(sz for _u, sz, _f in left)
    for _u, sz, f in left:
        if total <= megabytes * 1024 * 1024:
            break
        f.unlink(missing_ok=True)
        total -= sz
        removed += 1
    return removed


def sweep_state(now=None):
    """One pass: caches, stray temporary files, old lock files, expired trash. Returns how many things went."""
    now = now or time.time()
    removed = 0
    for name, (days, mb) in CACHE_LIMITS.items():
        removed += prune_cache(STATE_DIR / name, days, mb, now)
    # Temporary folders and files of conversions and uploads that were killed part way (nothing runs for hours).
    for base, age in ((_spool_dir(), 3 * 3600), (STATE_DIR / "locks", 7 * 86400), (STATE_DIR / "failed", 86400), (staging_root(), 3 * 3600)):
        try:
            for f in base.iterdir():
                try:
                    # flock never changes a file's date, so a lock held for days still looks old: ask the lock itself.
                    if now - f.stat().st_mtime > age and not (base.name == "locks" and _lock_busy(f)):
                        shutil.rmtree(f, ignore_errors=True) if f.is_dir() else f.unlink(missing_ok=True)
                        removed += 1
                except OSError:
                    continue
        except OSError:
            pass
    try:
        removed += len(trash_items(prune=True)) * 0       # expired trash is dropped as a side effect of listing it
    except OSError:
        pass
    return removed


def _sweeper_loop():
    while True:
        try:
            # Both workers run this loop: the one that finds the other's sweep newer than half an interval leaves it be.
            marker, interval = STATE_DIR / "sweep-last", max(60.0, SWEEP_HOURS * 3600)
            try:
                recent = time.time() - marker.stat().st_mtime < interval / 2
            except OSError:
                recent = False
            if not recent:
                STATE_DIR.mkdir(parents=True, exist_ok=True)
                marker.write_text(str(time.time()))
                sweep_state()
        except Exception:                                  # a sweep that fails must never take the app down
            app.logger.exception("sweep failed")
        time.sleep(max(60.0, SWEEP_HOURS * 3600))


@app.before_request
def start_sweeper():
    if SWEEP_HOURS > 0 and not _sweeper["started"]:
        with _sweeper_guard:
            if not _sweeper["started"]:
                _sweeper["started"] = True
                threading.Thread(target=_sweeper_loop, name="sweeper", daemon=True).start()


# ------------------------------------------------------------------- trash

_TRASH_ID = re.compile(r"^[0-9]{14}-[0-9a-f]{8}$")


def trash_root():
    """One trash for the whole app, in its own state folder, so nothing is
    left behind inside the folders people browse, sync or keep in git.
    PCMANFM_TRASH_DIR names another parent folder for it: point it at the
    state folder as seen through the same mount as the browsed folders and a
    delete is a rename instead of a copy across mounts."""
    parent = os.environ.get("PCMANFM_TRASH_DIR")
    return (Path(parent) if parent else STATE_DIR) / TRASH_DIR_NAME


def _adopt_legacy_trash():
    """Earlier versions kept a trash folder inside each allowlisted folder.
    Move what they still hold into the app's trash and remove them."""
    root = trash_root()
    for e in get_folders():
        legacy = e.path / TRASH_DIR_NAME
        if legacy == root or not legacy.is_dir() or legacy.is_symlink():
            continue
        try:
            for slot in list(legacy.iterdir()):
                if _TRASH_ID.match(slot.name) and not exists(root / slot.name):
                    root.mkdir(parents=True, exist_ok=True)
                    shutil.move(str(slot), str(root / slot.name))
            legacy.rmdir()          # only when empty: anything unrecognised stays where it is
        except OSError:
            continue


TRASH_SIZE_SECONDS = 0.25   # a delete pays this at most per folder; the trash list shows a lower bound for a bigger one


def _tree_bytes(path, budget=20_000, seconds=1.0):
    """Size of an item for the trash can list: a folder is the sum of what is in it (a folder's own size is a few bytes).
    Informational, so a very big folder is counted for a second at most and the figure is then a lower bound."""
    if not _is_real_dir(path):
        return path.lstat().st_size
    total, seen, deadline = 0, 0, time.monotonic() + seconds
    for root, _dirs, files in os.walk(path):
        for f in files:
            try:
                total += os.lstat(os.path.join(root, f)).st_size
            except OSError:
                pass
            seen += 1
            if seen > budget or (seen % 256 == 0 and time.monotonic() > deadline):
                return total
        if time.monotonic() > deadline:
            break
    return total


def _move_into_slot(path, item):
    """Rename `path` to `item`; across two disks copy it beside `item` first and rename that, so a copy that fails
    midway leaves `item` absent and `path` untouched instead of a half-filled trash item next to a file that is still there."""
    try:
        os.rename(path, item)
        return
    except OSError as e:
        if e.errno != errno.EXDEV:
            raise
    part = item.with_name("item.partial")
    try:
        if _is_real_dir(path):
            shutil.copytree(path, part, symlinks=True)
        else:
            shutil.copy2(path, part, follow_symlinks=False)
        os.rename(part, item)
    except BaseException:
        if _is_real_dir(part):
            shutil.rmtree(part, ignore_errors=True)
        else:
            part.unlink(missing_ok=True)
        raise
    _remove(path)


def _keep_in_slot(path, item):
    """Give `item` the content of the file `path` while `path` stays in place: a hard link when the disk allows it
    (the old bytes outlive the name being replaced), else a copy."""
    try:
        os.link(path, item)
    except OSError:
        shutil.copy2(path, item, follow_symlinks=False)


def move_to_trash(path, backup=False, keep=False):
    """`keep`: the trash gets the file's current content and the file stays where it is (the caller is about to
    replace it, and the name must never be missing in between)."""
    tdir = trash_root()
    tid = time.strftime("%Y%m%d%H%M%S") + "-" + uuid.uuid4().hex[:8]
    slot = tdir / tid
    slot.mkdir(parents=True)
    meta = {"id": tid, "name": path.name, "original_path": str(path), "deleted_at": time.time(),
            "is_dir": _is_real_dir(path), "size": _tree_bytes(path, seconds=TRASH_SIZE_SECONDS), **({"backup": True} if backup else {})}
    try:
        (slot / "meta.json").write_text(json.dumps(meta))
        (_keep_in_slot if keep else _move_into_slot)(path, slot / "item")
    except BaseException:
        # `item` exists only when the whole item arrived; anything less is not a trash item.
        if not exists(slot / "item"):
            shutil.rmtree(slot, ignore_errors=True)
        raise
    return tid


def _remove(path):
    if _is_real_dir(path):
        shutil.rmtree(path)
    else:
        path.unlink()


def trash_items(prune=True):
    items = []
    cutoff = time.time() - TRASH_RETENTION_DAYS * 86400
    _adopt_legacy_trash()
    for tdir in (trash_root(),):
        if not tdir.is_dir():
            continue
        for slot in tdir.iterdir():
            try:
                meta = json.loads((slot / "meta.json").read_text())
            except (OSError, ValueError):
                continue
            if prune and meta.get("deleted_at", 0) < cutoff:
                shutil.rmtree(slot, ignore_errors=True)
                continue
            meta["slot"] = slot
            items.append(meta)
    items.sort(key=lambda m: m.get("deleted_at", 0), reverse=True)
    return items


def _public(meta):
    return {k: v for k, v in meta.items() if k != "slot"}


@app.route("/api/delete", methods=["DELETE"])
def api_delete():
    src, _ = _source(request.args.get("path", ""), "delete")
    if _is_real_dir(src):
        require_tree_perm(src, "delete")
    if request.args.get("permanent") == "1":
        _remove(src)
        _state_paths_changed(str(src))
        return jsonify(status="ok")
    trashed = move_to_trash(src)
    _state_paths_changed(str(src))
    return jsonify(status="ok", trashed=trashed)


@app.route("/api/trash")
def api_trash():
    items = [_public(m) for m in trash_items()]
    return jsonify(items=items, retention_days=TRASH_RETENTION_DAYS,
                   total_bytes=sum(m.get("size", 0) for m in items))


def _trash_item(tid):
    if not isinstance(tid, str) or not _TRASH_ID.match(tid):
        abort(400, "invalid trash id")
    for meta in trash_items(prune=False):
        if meta.get("id") == tid:
            return meta
    abort(404, "no such trash item")


@app.route("/api/trash/restore", methods=["POST"])
def api_trash_restore():
    body = body_json()
    meta = _trash_item(body.get("id"))
    if body.get("dest"):
        # "Restore to…": another folder, for an item whose own folder is gone (or that the user wants elsewhere).
        dest, _ = resolve(body["dest"], "write")
        if not dest.is_dir():
            abort(400, "not a folder")
        target = dest / free_name(dest, valid_name(meta["name"]), style="number")
        resolve(str(target), "write", link=True)
    else:
        target, _ = resolve(meta["original_path"], "write", link=True)
        if exists(target):
            if not meta.get("backup"):
                abort(409, "something already exists at the original location")
            # The original of a re-encoded photo: the rotated one has its name now, so this comes back beside it.
            target = target.parent / free_name(target.parent, target.name, style="number")
        if not target.parent.is_dir():
            abort(409, "the original folder no longer exists; use Restore to… to pick another")
    require_target_writable(target)
    shutil.move(str(meta["slot"] / "item"), str(target))
    shutil.rmtree(meta["slot"], ignore_errors=True)
    return jsonify(status="ok", path=str(target))


@app.route("/api/trash", methods=["DELETE"])
def api_trash_purge():
    tid = request.args.get("id")
    metas = [_trash_item(tid)] if tid else trash_items(prune=False)
    purged = 0
    for meta in metas:
        entry = match_entry(Path(meta["original_path"]))
        # Whoever may write there made the backup of a rotated photo and may clear it away: delete is not needed for that.
        if entry is None or not (entry.delete or (meta.get("backup") and entry.write)):
            if tid:
                abort(403, "delete is not permitted for this item")
            continue
        shutil.rmtree(meta["slot"], ignore_errors=True)
        purged += 1
    return jsonify(status="ok", purged=purged)


# ---------------------------------------------------------------- archives

def _top_names(sources):
    """The name each source gets at the top of an archive. Items picked from different folders (search results) can
    share a name; the later ones get " (2)", " (3)" so none replaces another."""
    used, out = set(), []
    for src in sources:
        name, n = src.name, 1
        while name.lower() in used:
            n += 1
            stem, dot, ext = src.name.rpartition(".") if (src.is_file() and "." in src.name.lstrip(".")) else (src.name, "", "")
            name = f"{stem} ({n}){dot}{ext}"
        used.add(name.lower())
        out.append(name)
    return out


def _zip_members(sources, skipped):
    """What goes into a zip: ([(path, name in the archive)], [empty folder names]). The size ceiling is checked here,
    before a byte is written, because a zip cut off half way is corrupt rather than incomplete. `skipped` counts
    the protected names (denylist, unreadable nested folders) that were left out."""
    members, empties, total = [], [], 0
    for src, top in zip(sources, _top_names(sources)):
        if src.is_file() or src.is_symlink():
            found = [(src, top)]
        else:
            budget = [MAX_ARCHIVE_ENTRIES]
            found = [(p, str(Path(top) / p.relative_to(src)))
                     for p, de in walk(src, time.monotonic() + 600, budget, skipped=skipped)
                     if de.is_file(follow_symlinks=False)]
            if budget[0] < 0:
                abort(413, "too many files to archive")
            if not found:
                empties.append(top + "/")
        for path, arc in found:
            if not _readable(path):
                skipped[0] += 1
                continue
            if path.is_symlink():
                continue
            total += path.stat().st_size
            if total > MAX_ZIP_MB * 1024 * 1024:
                abort(413, "selection is too large to archive")
            members.append((path, arc))
    return members, empties


def _packed(path):
    # Media and archives are already compressed: deflating them again costs seconds
    # of CPU per file on a Pi for no size gain.
    return media_kind(path) in ("image", "video", "audio", "archive", "pdf")


def _write_members(zf, members, empties):
    for name in empties:
        zf.writestr(name, "")
    for path, arc in members:
        zf.write(path, arc, compress_type=zipfile.ZIP_STORED if _packed(path) else None)


class _ZipSink:
    """A write-only, unseekable target for ZipFile: it hands back what has been written so far, so the archive can be
    sent while it is being made instead of after."""

    def __init__(self):
        self.buf, self.pos = bytearray(), 0

    def write(self, data):
        self.buf += data
        self.pos += len(data)
        return len(data)

    def tell(self):
        return self.pos

    def flush(self):
        pass

    def take(self):
        data = bytes(self.buf)
        self.buf.clear()
        return data


def _stream_zip(members, empties):
    sink = _ZipSink()
    with zipfile.ZipFile(sink, "w", zipfile.ZIP_DEFLATED, compresslevel=1, strict_timestamps=False) as zf:
        for name in empties:
            zf.writestr(name, "")
            yield sink.take()
        for path, arc in members:
            try:
                src = open(path, "rb")
            except OSError:
                continue
            with src:
                info = zipfile.ZipInfo.from_file(path, arc, strict_timestamps=False)
                info.compress_type = zipfile.ZIP_STORED if _packed(path) else zipfile.ZIP_DEFLATED
                with zf.open(info, "w") as out:
                    for chunk in iter(lambda: src.read(1024 * 1024), b""):
                        out.write(chunk)
                        data = sink.take()
                        if data:
                            yield data
            data = sink.take()
            if data:
                yield data
    yield sink.take()


def _zip_sources(base_raw, names, paths=None):
    if paths:
        # Items picked from several folders (search results): full paths; the archive sits beside the first.
        sources = [resolve(p, "read", link=True)[0] for p in paths]
        return sources[0].parent, sources
    base, _ = resolve(base_raw, "read")
    if not names:
        return base, [base]
    if not base.is_dir():
        abort(400, "not a folder")
    return base, [resolve(str(base / valid_name(n)), "read", link=True)[0] for n in names]


@app.route("/api/zip", methods=["GET", "POST"])
def api_zip():
    # POST (a plain form) exists because a selection of a few hundred names
    # does not fit in a URL; it changes nothing on disk. The archive is sent as
    # it is made, so the download starts at once.
    _heavy_acquire()
    try:
        base, sources = _zip_sources(request.values.get("path", ""), request.values.getlist("names"), request.values.getlist("paths"))
        skipped = [0]
        members, empties = _zip_members(sources, skipped)
    except BaseException:
        _heavy_gate.release()
        raise
    name = request.values.get("name") or (sources[0].name if len(sources) == 1 else base.name)
    name = re.sub(r'[\\/\x00-\x1f"]', "_", name) or "archive"

    held = [True]

    def release():
        if held[0]:
            held[0] = False
            _heavy_gate.release()

    def stream():
        try:
            yield from _stream_zip(members, empties)
        finally:
            release()                                  # the archive is out
    resp = Response(stream_with_context(stream()), mimetype="application/zip")
    resp.call_on_close(release)                        # or the client went away before reading it
    resp.headers.set("Content-Disposition", "attachment", filename=name if name.endswith(".zip") else name + ".zip")
    resp.headers["X-Left-Out"] = str(skipped[0])
    return resp


@app.route("/api/zip-save", methods=["POST"])
@heavy
def api_zip_save():
    body = body_json()
    names, paths = body.get("names") or [], body.get("paths") or []
    if not isinstance(names, list) or not isinstance(paths, list) or not (names or paths):
        abort(400, "names must be a non-empty list")
    base, sources = _zip_sources(body.get("path", ""), names, paths)
    resolve(str(base), "write")
    wanted = valid_name(body.get("name") or (sources[0].name if len(sources) == 1 else base.name) + ".zip")
    name = free_name(base, wanted if wanted.endswith(".zip") else wanted + ".zip", style="number")
    require_target_writable(base / name)
    skipped = [0]
    members, empties = _zip_members(sources, skipped)
    fd, tmp = tempfile.mkstemp(prefix=".pcmanfm-", dir=base)
    try:
        with os.fdopen(fd, "wb") as fh, zipfile.ZipFile(fh, "w", zipfile.ZIP_DEFLATED, compresslevel=1, strict_timestamps=False) as zf:
            _write_members(zf, members, empties)
        os.chmod(tmp, 0o644)
        os.replace(tmp, base / name)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise
    return jsonify(status="ok", name=name, path=str(base / name), left_out=skipped[0])


def _safe_member(dest, name):
    """Reject archive members that would land outside `dest`."""
    parts = [p for p in name.replace("\\", "/").split("/") if p not in ("", ".")]
    if not parts or name.startswith("/") or ".." in parts:
        abort(400, f"unsafe path in archive: {name[:80]}")
    for part in parts:
        if hidden_from_walk(part):
            abort(403, f"archive contains a blocked name: {part[:80]}")
    return dest.joinpath(*parts)


class _Made:
    """What one extraction has created, so that a failed one can take it all away again and nothing else."""

    def __init__(self):
        self.files, self.dirs = [], []

    def parents(self, target):
        missing = []
        p = target.parent
        while not p.exists():
            missing.append(p)
            p = p.parent
        self.dirs.extend(reversed(missing))
        target.parent.mkdir(parents=True, exist_ok=True)

    def create(self, target):
        out = open(target, "xb")
        self.files.append(target)
        return out

    def undo(self):
        for f in self.files:
            f.unlink(missing_ok=True)
        for d in reversed(self.dirs):
            try:
                d.rmdir()
            except OSError:
                pass


@app.route("/api/extract", methods=["POST"])
@heavy
def api_extract():
    body = body_json()
    archive, _ = resolve(body.get("path", ""), "read")
    if not archive.is_file():
        abort(400, "not a file")
    flatten = bool(body.get("flatten"))
    if body.get("dest"):
        dest = _dest_dir(body["dest"])
    else:
        resolve(str(archive.parent), "write")
        stem = re.sub(r"\.(tar\.(gz|bz2|xz)|tgz|zip|tar|rar|7z)$", "", archive.name, flags=re.I) or archive.name + "-extracted"
        dest = archive.parent / free_name(archive.parent, valid_name(stem), style="number")
    made_dest = not dest.exists()
    extracted = 0
    made = _Made()

    def plan(members, name_of, size_of):
        if len(members) > MAX_ARCHIVE_ENTRIES:
            abort(413, "archive has too many entries")
        if sum(size_of(m) for m in members) > MAX_EXTRACT_BYTES:
            abort(413, "archive unpacks to more than the allowed size")
        names = [name_of(m).replace("\\", "/") for m in members]
        tops = {n.split("/", 1)[0] for n in names}
        if flatten and len(tops) == 1 and "" not in tops and all("/" in n for n in names):
            # Every entry sits under one folder (what "Compress" makes of a
            # folder): leave that wrapper out. Anything else is left as it is.
            names = [n.split("/", 1)[1].lstrip("/") for n in names]
        targets = [(m, _safe_member(dest, n)) for m, n in zip(members, names)]
        checked = set()
        for _, target in targets:
            require_writable_parent(target, checked)
        if any(exists(t) for _, t in targets):
            abort(409, "extracting would overwrite existing files")
        return targets

    try:
      try:
        if zipfile.is_zipfile(archive):
            with zipfile.ZipFile(archive) as zf:
                members = [m for m in zf.infolist() if not m.is_dir()]
                if any(m.flag_bits & 0x1 for m in members):
                    abort(415, "password-protected archives are not supported")
                # A zip can carry symlinks in its mode bits; extracting those
                # as links would allow a later member to write through one.
                if any(stat_mod.S_ISLNK(m.external_attr >> 16) for m in members):
                    abort(400, "archives containing symlinks are not extracted")
                for m, target in plan(members, lambda m: m.filename, lambda m: m.file_size):
                    made.parents(target)
                    with zf.open(m) as src, made.create(target) as out:
                        shutil.copyfileobj(src, out, 1024 * 1024)
                    try:
                        stamp = time.mktime(m.date_time + (0, 0, -1))
                        os.utime(target, (stamp, stamp))
                    except (ValueError, OverflowError):
                        pass
                    extracted += 1
        elif tarfile.is_tarfile(archive):
            with tarfile.open(archive) as tf:
                members = [m for m in tf.getmembers() if m.isfile()]
                for m, target in plan(members, lambda m: m.name, lambda m: m.size):
                    made.parents(target)
                    with tf.extractfile(m) as src, made.create(target) as out:
                        shutil.copyfileobj(src, out, 1024 * 1024)
                    os.utime(target, (m.mtime, m.mtime))
                    extracted += 1
        elif archive.suffix.lower() in UNAR_EXT:
            extracted = extract_with_unar(archive, dest, flatten, plan, made)
        else:
            abort(415, "unsupported archive type (zip, tar, rar and 7z are supported)")
      except (zipfile.BadZipFile, tarfile.TarError, EOFError, zlib.error, NotImplementedError, RuntimeError):
        abort(415, "this archive is damaged, password-protected or uses something that is not supported")
    except BaseException:
        # Whatever this run created goes again: a half-unpacked archive is worse than none.
        if made_dest and dest.exists():
            shutil.rmtree(dest, ignore_errors=True)
        else:
            made.undo()
        raise
    return jsonify(status="ok", extracted=extracted, path=str(dest))


# ---------------------------------------------------------------- previews
#
# Every preview that renders a user's own markup is a separate HTML document
# served with a `sandbox` policy that has no allow-scripts token. That is what
# makes it safe to show the file's content at this origin: whatever <script>
# or event handler it carries cannot run, so it cannot use the viewer's login.

MARKDOWN_EXT = {".md", ".markdown", ".mdown", ".mkd"}
HTML_EXT = {".html", ".htm"}
PREVIEW_CSP = ("default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'; "
               "form-action 'none'; sandbox allow-popups allow-popups-to-escape-sandbox")
# The house tokens (Web App Design Language, flavour 1) the app's own page uses, so the pages the server builds look the same.
HOUSE_TOKENS = """
:root{color-scheme:light dark;--font-sans:system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans","DejaVu Sans",sans-serif;--font-mono:ui-monospace,"SF Mono",Menlo,Consolas,"DejaVu Sans Mono",monospace;--bg:#edeef0;--view:#fff;--fg:#1f2328;--dim:#5d6675;--line:#c9ccd1;--accent:#2c68a6;--accent-fg:#fff;--bad:#b3261e;--fs-body:13px;--fs-title:16px;--fs-mono:12px;--r-sm:3px;--r-md:4px;--r-lg:6px;--sp-half:8px;--sp:16px;--sp-2x:32px}
@media (prefers-color-scheme:dark){:root{--bg:#2b2d31;--view:#1f2124;--fg:#e4e6ea;--dim:#a6aebb;--line:#45484e;--accent:#6aa6e0;--accent-fg:#10151b;--bad:#ef8b84}}
@media (max-width:768px){:root{--fs-body:14px;--fs-mono:13px}}
"""
PREVIEW_STYLE = HOUSE_TOKENS + """
body{font:var(--fs-title)/1.55 var(--font-sans);color:var(--fg);background:var(--view);max-width:860px;margin:0 auto;padding:var(--sp) var(--sp) var(--sp-2x);overflow-wrap:anywhere}
img,video{max-width:100%;height:auto}
pre{background:rgba(127,127,127,.14);padding:var(--sp-half) var(--sp);border-radius:var(--r-lg);overflow:auto}
code{font:var(--fs-mono)/1.45 var(--font-mono);background:rgba(127,127,127,.14);padding:1px 4px;border-radius:var(--r-sm)}
pre code{background:none;padding:0}
table{border-collapse:collapse;display:block;overflow:auto}
th,td{border:1px solid var(--line);padding:4px var(--sp-half)}
blockquote{margin:0;padding-left:var(--sp);border-left:3px solid var(--line);color:var(--dim)}
a{color:var(--accent)}
"""


def read_text_file(raw_path, extensions=None, what="preview"):
    resolved, entry = resolve(raw_path, "read")
    if not resolved.is_file():
        abort(400, "not a file")
    if extensions is not None and resolved.suffix.lower() not in extensions:
        abort(400, f"this file type has no {what}")
    size = resolved.stat().st_size
    if size > MAX_PREVIEW_BYTES:
        abort(413, f"file too large to {what} ({size} bytes, limit {MAX_PREVIEW_BYTES})")
    data = resolved.read_bytes()
    if b"\x00" in data[:8192]:
        abort(415, "binary file")
    return resolved, entry, data.decode("utf-8", errors="replace")


def preview_response(doc):
    resp = app.response_class(doc, mimetype="text/html")
    resp.headers["Content-Security-Policy"] = PREVIEW_CSP
    return resp


_ATTR = re.compile(r"""(<(?:a|img|video|audio|source)\b[^>]*?\s)(href|src)=(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))""", re.I)


def _rewrite_links(html_text, source):
    """Make a rendered document's links work from inside the sandboxed frame:
    relative images load through /api/raw, relative links open the target in
    the file-view page (a folder in the file manager itself), and every link
    opens in a new tab. Quoted either way, or not at all."""
    from html import escape, unescape

    def fix(m):
        head, attr = m.group(1), m.group(2).lower()
        value = unescape(next(v for v in m.group(3, 4, 5) if v is not None))
        is_link = attr == "href"
        extra = ' target="_blank" rel="noopener noreferrer"' if is_link else ""
        if re.match(r"^(?:[a-z][a-z0-9+.-]*:|//|#)", value, re.I):
            if not re.match(r"^(?:https?:|mailto:|data:image/|#)", value, re.I):
                value = "#"          # javascript:, file:, ... have no business here
            if value.startswith("#"):
                extra = ""
            return f'{head}{attr}="{escape(value, quote=True)}"{extra}'
        rel, _, frag = value.partition("#")
        rel = unquote(rel.split("?", 1)[0])      # Markdown writes a space as %20: the name on disk has none
        try:
            target = (source.parent / rel).resolve()
        except (OSError, RuntimeError, ValueError):
            target = None
        if not rel or target is None or not path_allowed(target):
            return f'{head}{attr}="#"'
        if is_link and target.is_dir():
            url = "/?path=" + quote(str(target))
        elif target.is_dir():
            return f'{head}{attr}="#"'
        else:
            route = "/api/file-view" if is_link and target.is_file() and file_view_kind(target) else "/api/raw"
            url = f"{route}?path={quote(str(target))}"
        if frag:
            url += "#" + quote(frag)
        return f'{head}{attr}="{escape(url, quote=True)}"{extra}'
    return _ATTR.sub(fix, html_text)


def render_markdown(text, source):
    import markdown
    body = markdown.markdown(text, extensions=["extra", "sane_lists", "toc"])
    return _rewrite_links(body, source)


@app.route("/api/md-preview")
def api_md_preview():
    from html import escape
    resolved, _, text = read_text_file(request.args.get("path", ""), MARKDOWN_EXT)
    if len(text) > RENDER_MAX_BYTES:
        body = f"<p><em>This file is large, so it is shown as plain text.</em></p><pre>{escape(text)}</pre>"
    else:
        body = render_markdown(text, resolved)
    doc = (f'<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">'
           f"<title>{escape(resolved.name)}</title><style>{PREVIEW_STYLE}</style></head><body>{body}</body></html>")
    return preview_response(doc)


@app.route("/api/html-preview")
def api_html_preview():
    resolved, _, text = read_text_file(request.args.get("path", ""), HTML_EXT)
    # The file's own markup, links fixed up; safe only because of the sandbox.
    return preview_response(_rewrite_links(text, resolved))


def _token_class(ttype):
    from pygments.token import STANDARD_TYPES
    while ttype not in STANDARD_TYPES:
        ttype = ttype.parent
    return STANDARD_TYPES[ttype]


def _lexer_for(name, text):
    from pygments.lexers import get_lexer_for_filename
    from pygments.util import ClassNotFound
    if os.path.splitext(name)[1].lower() in (".txt", ".log", ".csv", ".tsv"):
        return None
    try:
        return get_lexer_for_filename(name, text, stripnl=False, ensurenl=False)
    except ClassNotFound:
        return None


@app.route("/api/highlight")
def api_highlight():
    """`{language, lines}`: lines[i] is [[css_class, text], ...] for line i of
    the file, split exactly like the client's text.split('\n'). language is
    null and lines empty when the type is not code."""
    resolved, _, text = read_text_file(request.args.get("path", ""), what="highlight")
    if len(text) > HIGHLIGHT_MAX_BYTES:
        return jsonify(language=None, lines=[], too_large=True)
    lexer = _lexer_for(resolved.name, text)
    if lexer is None:
        return jsonify(language=None, lines=[])
    lines = [[]]
    for ttype, value in lexer.get_tokens(text):
        cls = _token_class(ttype)
        for i, part in enumerate(value.split("\n")):
            if i:
                lines.append([])
            if not part:
                continue
            if lines[-1] and lines[-1][-1][0] == cls:
                lines[-1][-1][1] += part
            else:
                lines[-1].append([cls, part])
    if ["".join(p[1] for p in ln) for ln in lines] != text.split("\n"):
        # A lexer that normalises the text would put colours on the wrong
        # characters: plain text is better than misleading highlighting.
        return jsonify(language=None, lines=[])
    return jsonify(language=lexer.name, lines=lines)


def file_view_kind(path):
    ext = path.suffix.lower()
    if ext in MARKDOWN_EXT:
        return "markdown"
    if ext in HTML_EXT:
        return "html"
    kind = media_kind(path)
    if kind in ("image", "video", "audio", "pdf", "text", "document"):
        return kind
    return None


FILE_VIEW_CSP = ("default-src 'none'; img-src 'self' data:; media-src 'self'; frame-src 'self'; object-src 'self'; "
                 "style-src 'unsafe-inline'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'")
# The photo's fallback to the original needs one inline script; a per-response nonce lets only that one run (an
# onerror attribute is blocked by this policy, which has no script-src).
IMG_FALLBACK_JS = ("var i=document.querySelector('main img');function f(){if(!i.dataset.r){i.dataset.r=1;i.src=i.dataset.raw}}"
                   "i.addEventListener('error',f);if(i.complete&&!i.naturalWidth)f()")
FILE_VIEW_STYLE = HOUSE_TOKENS + """
html,body{height:100%;margin:0}
body{font:var(--fs-body)/1.4 var(--font-sans);color:var(--fg);background:var(--view);display:flex;flex-direction:column}
header{display:flex;gap:var(--sp-half);align-items:center;padding:var(--sp-half) var(--sp);background:var(--bg);border-bottom:1px solid var(--line);flex:none;flex-wrap:wrap}
header b{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0;flex:1 1 140px}
header small{color:var(--dim);white-space:nowrap}
header a{color:inherit;text-decoration:none;border:1px solid var(--line);border-radius:var(--r-md);padding:4px 12px;background:var(--view);white-space:nowrap}
header a:hover,header button:hover{border-color:var(--accent)}
header form{margin:0;display:flex}
header button{font:inherit;color:var(--accent-fg);border:1px solid var(--bad);border-radius:var(--r-md);padding:4px 12px;background:var(--bad);white-space:nowrap}
header a.off{opacity:.4;pointer-events:none}
header button.plain{color:inherit;border-color:var(--line);background:var(--view)}
main{flex:1;min-height:0;overflow:auto;display:flex}
main.media{align-items:center;justify-content:center;background:#111}
main img,main video{max-width:100%;max-height:100%;object-fit:contain}
main.full{align-items:flex-start;justify-content:flex-start}
main.full img{max-width:none;max-height:none;object-fit:none;flex:none}
main iframe,main object{flex:1;border:0;width:100%;height:100%;background:var(--view)}
main audio{width:min(92vw,520px)}
main p.note{padding:var(--sp)}
table.code{border-collapse:collapse;font:var(--fs-mono)/1.45 var(--font-mono);width:100%;align-self:flex-start}
table.code td{padding:0 var(--sp-half);vertical-align:top;white-space:pre-wrap;overflow-wrap:anywhere}
table.code td.ln{text-align:right;color:var(--dim);user-select:none;-webkit-user-select:none;white-space:nowrap;border-right:1px solid var(--line);width:1%}
"""


def _size_label(n):
    for unit in ("bytes", "KiB", "MiB", "GiB"):
        if n < 1024 or unit == "GiB":
            return f"{n:.1f} {unit}" if unit != "bytes" else f"{n} bytes"
        n /= 1024


def _code_table(name, text):
    """Server-rendered highlighted source, one table row per line. No script:
    the page's policy has no script-src at all."""
    from html import escape
    from pygments.formatters import HtmlFormatter
    lexer = _lexer_for(name, text) if len(text) <= HIGHLIGHT_MAX_BYTES else None
    rows = []
    if lexer is None:
        lines = [escape(line) for line in text.split("\n")]
        css = ""
    else:
        from pygments import highlight

        class Lines(HtmlFormatter):
            def wrap(self, source):
                return source          # bare lines: no <div><pre> wrapper
        lines = highlight(text, lexer, Lines(nowrap=True)).split("\n")
        light = HtmlFormatter(style="default").get_style_defs("table.code")
        dark = HtmlFormatter(style="monokai").get_style_defs("table.code")
        css = f"{light}\n@media (prefers-color-scheme:dark){{{dark}\ntable.code{{background:#1f2124}}}}"
    if lines and lines[-1] == "":
        lines.pop()
    for n, line in enumerate(lines, 1):
        rows.append(f'<tr><td class="ln">{n}</td><td>{line or " "}</td></tr>')
    return f'<style>{css}</style><table class="code">{"".join(rows)}</table>'


def _natural_key(name):
    return [int(p) if p.isdigit() else p for p in re.split(r"(\d+)", name.casefold())]


def file_view_neighbours(resolved):
    """(previous, next) among the files of the same folder that have a viewer
    page, in the app's default order (natural name order, dot files left out).
    Either is None at the ends: the page has no script, so no wrap-around state."""
    try:
        with os.scandir(resolved.parent) as it:
            names = [de.name for de in it if not de.name.startswith(".") and not hidden_from_walk(de.name)
                     and file_view_kind(Path(de.name)) and de.is_file()]
    except OSError:
        return None, None
    names.sort(key=_natural_key)
    if resolved.name not in names:
        return None, None
    i = names.index(resolved.name)
    return (resolved.parent / names[i - 1] if i > 0 else None,
            resolved.parent / names[i + 1] if i + 1 < len(names) else None)


def _view_url(path):
    return "/api/file-view?path=" + quote(str(path))


@app.route("/api/file-view/delete", methods=["POST"])
def api_file_view_delete():
    """The viewer page's Delete button: a plain form post, since that page
    runs no script. Always the trash, never a permanent delete; then on to the
    next file so a run of deletes needs no trip back to the folder."""
    src, _ = _source(request.form.get("path", ""), "delete")
    if _is_real_dir(src):
        abort(400, "not a file")
    prev, nxt = file_view_neighbours(src)
    move_to_trash(src)
    _state_paths_changed(str(src))
    target = nxt or prev
    return redirect(_view_url(target) if target else "/?path=" + quote(str(src.parent)), code=303)


@app.route("/api/file-view")
def api_file_view():
    """A standalone page for one file: name, size, Download and "Show in
    folder", with the content below. It exists because opening /api/raw in a
    tab gives a bare file with no way back and, for sandboxed types, no
    visible download control."""
    from html import escape
    resolved, entry = resolve(request.args.get("path", ""), "read")
    if not resolved.is_file():
        abort(400, "not a file")
    kind = file_view_kind(resolved)
    if kind is None:
        abort(400, "this file type has no viewer page")
    q = quote(str(resolved))
    prev, nxt = file_view_neighbours(resolved)
    # A photo is fitted to the screen; ?full=1 shows it at its own size, to scroll. The choice follows Previous / Next.
    full = kind == "image" and request.args.get("full") == "1"
    keep = "&amp;full=1" if full else ""

    def step(target, label, title):
        if target is None:
            return f'<a class="off" aria-disabled="true">{label}</a>'
        return f'<a href="{_view_url(target)}{keep}" title="{title}: {escape(target.name, quote=True)}">{label}</a>'
    nav = step(prev, "&#9664;", "Previous") + step(nxt, "&#9654;", "Next") if prev or nxt else ""
    delete = (f'<form method="post" action="/api/file-view/delete"><input type="hidden" name="path" value="{escape(str(resolved), quote=True)}">'
              f'<button type="submit" title="Move to the trash can">Delete</button></form>') if entry.delete else ""
    rotate = ""
    ext = resolved.suffix.lower()
    if kind == "image" and entry.write and ((ext in TAG_ROTATE_EXT and shutil.which("exiftool")) or (ext in PIXEL_ROTATE_EXT and (ext not in HEIC_EXT or HEIC_OK))):
        rotate = "".join(
            f'<form method="post" action="/api/file-view/rotate"><input type="hidden" name="path" value="{escape(str(resolved), quote=True)}">'
            f'<input type="hidden" name="direction" value="{d}"><button type="submit" class="plain" title="Rotate {d}">{sym}</button></form>'
            for d, sym in (("left", "&#8634;"), ("right", "&#8635;")))
    raw = f"/api/raw?path={q}"
    cls, size_toggle = "", ""
    if kind == "image":
        # Fit mode shows a screen-sized copy (cached) of a big photo, not the original, which can be tens of MB.
        small = full or resolved.stat().st_size < 1_500_000 or ext in (".gif", ".svg")
        shown = raw if small else f"/api/thumb?dim=1600&path={q}&v={int(resolved.stat().st_mtime)}"
        cls, body = "media full" if full else "media", f'<img src="{shown}" data-raw="{raw}" alt="">'
        size_toggle = (f'<a href="{_view_url(resolved)}{"" if full else "&amp;full=1"}" title="{"Fit the photo to the screen" if full else "Show the photo at its own size"}">'
                       f'{"Fit" if full else "Full size"}</a>')
    elif kind == "video":
        cls, body = "media", f'<video src="{raw}" controls></video>'
    elif kind == "audio":
        cls, body = "media", f'<audio src="{raw}" controls></audio>'
    elif kind == "pdf":
        body = f'<object data="{raw}" type="application/pdf"><p class="note">This browser cannot show PDFs inline. Use Download.</p></object>'
    elif kind == "document":
        body = f'<object data="/api/odf-preview?path={q}" type="application/pdf"><iframe src="/api/anydoc-preview?path={q}" title="Text preview"></iframe></object>'
    elif kind == "markdown":
        body = f'<iframe src="/api/md-preview?path={q}" title="Rendered Markdown"></iframe>'
    elif kind == "html":
        body = f'<iframe src="/api/html-preview?path={q}" title="HTML preview"></iframe>'
    else:
        try:
            _, _, text = read_text_file(str(resolved))
            body = _code_table(resolved.name, text)
        except HTTPException as e:       # too large or binary: the page still opens, with Download in its header
            body = f'<p class="note">{escape(str(e.description))}. Use Download.</p>'
    nonce = secrets.token_urlsafe(12) if kind == "image" and not small else ""
    script = f'<script nonce="{nonce}">{IMG_FALLBACK_JS}</script>' if nonce else ""
    name = escape(resolved.name)
    doc = (f'<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">'
           f"<title>{name}</title><style>{FILE_VIEW_STYLE}</style></head><body><header>{nav}<b title=\"{escape(str(resolved), quote=True)}\">{name}</b>"
           f"<small>{_size_label(resolved.stat().st_size)}</small>"
           f'<a href="/?path={quote(str(resolved.parent))}&amp;select={quote(resolved.name)}">Show in folder</a>'
           f'{size_toggle}<a href="{raw}&amp;download=1" download>Download</a>{rotate}{delete}</header>'
           f'<main class="{cls}">{body}</main>{script}</body></html>')
    resp = app.response_class(doc, mimetype="text/html")
    resp.headers["Content-Security-Policy"] = FILE_VIEW_CSP + (f"; script-src 'nonce-{nonce}'" if nonce else "")
    return resp


# ------------------------------------------------------- converted previews
#
# Office documents, HEIC photos and videos in codecs browsers cannot play are
# converted once and cached under the state folder, keyed by path + mtime +
# size. The original file is only ever read.

HEIC_EXT = {".heic", ".heif"}
UNAR_EXT = {".rar", ".7z"}
# Formats no browser plays whatever the codec inside.
VIDEO_CONTAINERS_TO_CONVERT = {".avi", ".mpg", ".mpeg", ".wmv", ".flv", ".3gp"}
BROWSER_VIDEO_CODECS = {"h264", "vp8", "vp9", "av1", "theora"}

_convert_gate = threading.BoundedSemaphore(CONVERT_WORKERS)
_key_locks = {}
_key_locks_guard = threading.Lock()


def _dir_bytes(path):
    total = 0
    for root, _dirs, names in os.walk(path):
        for n in names:
            try:
                total += os.lstat(os.path.join(root, n)).st_size
            except OSError:
                pass
    return total


def run_tool(cmd, timeout, what, gated=True, wait=5, watch=None):
    """Run an external converter. Returns True on success. The gate bounds how
    many soffice/ffmpeg/unar processes run at once (each is heavy on a Pi);
    it is released in `finally`, so a failed or timed-out run never leaks a slot.
    The tool runs in its own process group and the whole group is killed at the
    timeout: LibreOffice starts a second process that outlives its launcher."""
    if shutil.which(cmd[0]) is None:
        abort(501, f"{what} needs {cmd[0]}, which is not installed on this server")
    if gated and not _convert_gate.acquire(timeout=wait):
        abort(503, "other conversions are already running, try again shortly")
    try:
        proc = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        # `watch` = (folder, byte ceiling): the tool is killed as soon as what it has written there is over the ceiling.
        end = time.monotonic() + timeout
        while True:
            try:
                proc.communicate(timeout=1.0 if watch else timeout)
                return proc.returncode == 0
            except subprocess.TimeoutExpired:
                if watch and time.monotonic() < end and _dir_bytes(watch[0]) <= watch[1]:
                    continue
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass
                proc.communicate()
                return False
    except OSError:
        return False
    finally:
        if gated:
            _convert_gate.release()


def _touch(path):
    """Using a cached file keeps it young: the caches are pruned by when they were last used."""
    try:
        if time.time() - os.stat(path).st_mtime > 3600:      # to the hour: a cache hit is not a write every time
            os.utime(path, None)
    except OSError:
        pass


def derived(resolved, kind, ext, make):
    """Path of the cached conversion of `resolved`, building it with
    make(tmp_path) if missing. Concurrent requests for the same file wait for
    one conversion instead of each starting their own."""
    st = resolved.stat()
    key = hashlib.sha1(f"{resolved}|{st.st_mtime_ns}|{st.st_size}|{kind}".encode()).hexdigest()
    cache_dir = STATE_DIR / kind
    out = cache_dir / f"{key}.{ext}"
    if out.exists():
        _touch(out)
        return out
    cache_dir.mkdir(parents=True, exist_ok=True)
    with _key_locks_guard:
        entry = _key_locks.setdefault(str(out), [threading.Lock(), 0])
        entry[1] += 1
    try:
        with entry[0]:
            # The thread lock is for this process; the file lock is for the other worker, which has its own.
            with _file_lock(_lock_path(f"{kind}-{key}")):
                if not out.exists():
                    tmp = cache_dir / f".{key}.{uuid.uuid4().hex}.tmp.{ext}"
                    try:
                        make(tmp)
                        os.replace(tmp, out)
                    finally:
                        tmp.unlink(missing_ok=True)
    finally:
        with _key_locks_guard:
            entry[1] -= 1
            if entry[1] == 0:
                _key_locks.pop(str(out), None)      # nobody is using or waiting for it: it does not pile up
    return out


def heic_as_jpeg(resolved):
    def make(tmp):
        from PIL import Image, ImageOps
        if not HEIC_OK:
            abort(501, "HEIC preview needs the pillow-heif package, which is not installed on this server")
        try:
            with Image.open(resolved) as im:
                icc = im.info.get("icc_profile")
                ImageOps.exif_transpose(im).convert("RGB").save(tmp, "JPEG", quality=90, **({"icc_profile": icc} if icc else {}))
        except HTTPException:
            raise
        except Exception:
            abort(415, "could not convert this HEIC image for preview")
    return derived(resolved, "heic-preview", "jpg", make)


_probe_cache = {}


def video_needs_transcode(resolved):
    """True when a browser's own decoder cannot be trusted with this file:
    HEVC, 10-bit H.264, or a container browsers do not open. ffprobe reads
    only the header; the verdict is remembered per (path, mtime)."""
    if shutil.which("ffprobe") is None:
        return False
    try:
        key = (str(resolved), resolved.stat().st_mtime_ns)
    except OSError:
        return False
    if key in _probe_cache:
        return _probe_cache[key]
    needs = resolved.suffix.lower() in VIDEO_CONTAINERS_TO_CONVERT
    if not needs:
        try:
            out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                                  "stream=codec_name,pix_fmt", "-of", "json", str(resolved)],
                                 capture_output=True, timeout=15, stdin=subprocess.DEVNULL)
            stream = (json.loads(out.stdout or b"{}").get("streams") or [{}])[0]
            codec, pix = stream.get("codec_name", ""), stream.get("pix_fmt", "")
            needs = bool(codec) and (codec not in BROWSER_VIDEO_CODECS or (codec == "h264" and ("10" in pix or "12" in pix)))
        except (subprocess.TimeoutExpired, OSError, ValueError):
            needs = False
    if len(_probe_cache) > 2000:
        _probe_cache.clear()
    _probe_cache[key] = needs
    return needs


_video_jobs, _video_guard = {}, threading.Lock()
# A video that failed to convert is not tried again for this long: asking again would only repeat minutes of ffmpeg.
VIDEO_FAIL_SECONDS = float(os.environ.get("PCMANFM_VIDEO_FAIL_SECONDS", "600"))


def video_preview_state(resolved):
    """('ready', file) | ('converting', None) | ('failed', why): starts the conversion in the background the first time."""
    if resolved.stat().st_size > MAX_TRANSCODE_BYTES:
        abort(413, "this video is too large to convert for preview; use Download")
    st = resolved.stat()
    key = hashlib.sha1(f"{resolved}|{st.st_mtime_ns}|{st.st_size}|video-preview".encode()).hexdigest()
    out = STATE_DIR / "video-preview" / f"{key}.mp4"
    if out.exists():
        _touch(out)
        return "ready", out
    with _video_guard:
        failed = _fail_get("video", key, VIDEO_FAIL_SECONDS)
        if failed is not None:
            return "failed", failed
        job = _video_jobs.get(key)
        # The other worker may already be converting this video: it holds the lock, so a thread here would only wait on it.
        if (job is None or not job.is_alive()) and not _lock_busy(_lock_path(f"video-preview-{key}")):
            job = threading.Thread(target=_video_job, args=(resolved, key), name="video-convert", daemon=True)
            _video_jobs[key] = job
            job.start()
    return "converting", None


def _video_job(resolved, key):
    try:
        video_as_mp4(resolved, wait=1800)
    except HTTPException as e:
        _fail_set("video", key, e.description)
    except Exception:
        app.logger.exception("video conversion failed")
        _fail_set("video", key, "could not convert this video for preview; use Download to open it locally")
    finally:
        _video_jobs.pop(key, None)


def video_as_mp4(resolved, wait=5):
    if resolved.stat().st_size > MAX_TRANSCODE_BYTES:
        abort(413, "this video is too large to convert for preview; use Download")

    def make(tmp):
        # A preview, not an archive copy: 8-bit H.264 at most 1280 px wide is
        # what every browser plays and what a Pi can encode in reasonable time.
        ok = run_tool(["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-i", str(resolved),
                       "-map", "0:v:0", "-map", "0:a:0?", "-vf", "scale='min(1280,iw)':-2",
                       "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "high", "-crf", "24", "-preset", "veryfast",
                       "-c:a", "aac", "-movflags", "+faststart", "-f", "mp4", str(tmp)], VIDEO_TIMEOUT, "video preview", wait=wait)
        if not ok or not tmp.is_file() or tmp.stat().st_size == 0:
            abort(415, "could not convert this video for preview; use Download to open it locally")
    return derived(resolved, "video-preview", "mp4", make)


def video_poster(resolved):
    def make(tmp):
        # Not behind the conversion gate: a poster must not queue behind a minutes-long transcode.
        for seek in ("1", "0"):
            run_tool(["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-ss", seek, "-i", str(resolved),
                      "-frames:v", "1", "-vf", "scale='min(640,iw)':-2", "-f", "image2", str(tmp)], 30, "video thumbnails", gated=False)
            if tmp.is_file() and tmp.stat().st_size:
                return
        abort(415, "could not read a frame from this video")
    return derived(resolved, "video-poster", "jpg", make)


def _document(raw_path):
    resolved, _ = resolve(raw_path, "read")
    if not resolved.is_file():
        abort(400, "not a file")
    if media_kind(resolved.name) != "document":
        abort(400, "not a previewable document format")
    if resolved.stat().st_size > MAX_ODF_BYTES:
        abort(413, "this document is too large to preview; use Download")
    return resolved


@app.route("/api/odf-preview")
def api_odf_preview():
    """The document as a PDF, converted by headless LibreOffice."""
    resolved = _document(request.args.get("path", ""))

    def make(tmp):
        # Its own throwaway profile: soffice refuses to start a second
        # instance on a shared one, and nothing should persist between runs.
        profile = tempfile.mkdtemp(prefix="lo-profile-", dir=_spool_dir())
        outdir = tempfile.mkdtemp(prefix="lo-out-", dir=_spool_dir())
        try:
            ok = run_tool(["soffice", "--headless", "--norestore", f"-env:UserInstallation=file://{profile}",
                           "--convert-to", "pdf", "--outdir", outdir, str(resolved)], ODF_TIMEOUT, "document preview")
            produced = Path(outdir) / (resolved.stem + ".pdf")
            if not ok or not produced.is_file():
                abort(415, "could not convert this document to a preview")
            shutil.move(str(produced), str(tmp))
        finally:
            shutil.rmtree(profile, ignore_errors=True)
            shutil.rmtree(outdir, ignore_errors=True)
    return send_file(derived(resolved, "odf-preview", "pdf", make), mimetype="application/pdf", conditional=True, max_age=0)


@app.route("/api/anydoc-preview")
def api_anydoc_preview():
    """The document's text as HTML: lighter than the PDF, and readable on
    phones whose browsers cannot show a PDF inside a page."""
    from html import escape
    resolved = _document(request.args.get("path", ""))

    def make(tmp):
        try:
            import anydoc
        except ImportError:
            abort(501, "text preview needs the firecrawl-anydoc package, which is not installed on this server")
        import markdown
        try:
            text = anydoc.to_markdown(str(resolved))
        except Exception:
            abort(415, "could not convert this document to a text preview")
        body = markdown.markdown(text, extensions=["extra", "sane_lists", "toc"])
        tmp.write_text(f'<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">'
                       f"<title>{escape(resolved.name)}</title><style>{PREVIEW_STYLE}</style></head><body>{_rewrite_links(body, resolved)}</body></html>",
                       encoding="utf-8")
    resp = send_file(derived(resolved, "anydoc-preview", "html", make), mimetype="text/html", max_age=0)
    resp.headers["Content-Security-Policy"] = PREVIEW_CSP
    return resp


def staging_root():
    """Where archives are unpacked before their files are checked and moved into place."""
    parent = os.environ.get("PCMANFM_TRASH_DIR")
    return (Path(parent) if parent else STATE_DIR) / "extract-tmp"


def extract_with_unar(archive, dest, flatten, plan, made=None):
    """RAR / 7z through The Unarchiver's `lsar` + `unar`.

    The archive is unpacked into a private staging folder first; only regular
    files found there are then moved into `dest`, through the same checks as
    zip members. Nothing unar writes lands in the user's folder unchecked."""
    if shutil.which("lsar") is None or shutil.which("unar") is None:
        abort(501, "RAR and 7z extraction needs unar, which is not installed on this server")
    try:
        listing = subprocess.run(["lsar", "-json", str(archive)], capture_output=True, timeout=120, stdin=subprocess.DEVNULL)
        entries = json.loads(listing.stdout).get("lsarContents", []) if listing.returncode == 0 else None
    except (subprocess.TimeoutExpired, OSError, ValueError):
        entries = None
    if entries is None:
        abort(415, "unsupported or damaged archive")
    if any(e.get("XADIsEncrypted") for e in entries):
        abort(415, "password-protected archives are not supported")
    if any(e.get("XADIsLink") or e.get("XADIsHardLink") or e.get("XADLinkDestination") for e in entries):
        # A link followed by a file "inside" it would be written through the link.
        abort(400, "archives containing links are not extracted")
    files = [e for e in entries if not e.get("XADIsDirectory")]
    plan(files, lambda e: str(e.get("XADFileName", "")), lambda e: int(e.get("XADFileSize") or 0))
    # Staged in the app's own state folder, never in the folder being extracted into: that one may be synced, and a
    # run killed half way would leave the staging folder there for good. The sweeper clears this one.
    staging = staging_root()
    staging.mkdir(parents=True, exist_ok=True)
    stage = Path(tempfile.mkdtemp(prefix="unar-", dir=staging))
    try:
        if not run_tool(["unar", "-quiet", "-force-overwrite", "-no-directory", "-output-directory", str(stage), str(archive)],
                        UNAR_TIMEOUT, "RAR and 7z extraction", watch=(stage, MAX_EXTRACT_BYTES)):
            if _dir_bytes(stage) > MAX_EXTRACT_BYTES:
                abort(413, "archive unpacks to more than the allowed size")
            abort(415, "could not extract this archive")
        found = []
        for root, dirs, names in os.walk(stage):
            for n in names:
                f = Path(root) / n
                if f.is_symlink() or not f.is_file():
                    abort(400, "archives containing links are not extracted")
                found.append(f)
        # Checked again on what was really produced: unar may name things
        # differently from the listing.
        targets = plan(found, lambda f: str(f.relative_to(stage)), lambda f: f.stat().st_size)
        for f, target in targets:
            if made is not None:
                made.parents(target)
                made.files.append(target)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
            try:
                os.replace(f, target)
            except OSError as e:
                if e.errno != errno.EXDEV:
                    raise
                shutil.move(str(f), str(target))        # the staging folder is on another disk than the destination
        return len(targets)
    finally:
        shutil.rmtree(stage, ignore_errors=True)


# ---------------------------------------------------------- encrypt/decrypt
#
# The work is done by the Drop2Vault service
# (which holds the password); this app only sends files and stores the answer.

class _MultipartStream:
    """multipart/form-data body streamed from disk in chunks (known length),
    so an upload is never held in memory whole."""
    BOUNDARY = "pcmanfm" + "x" * 24

    def __init__(self, entries):
        q = lambda v: v.replace("\\", "\\\\").replace('"', '\\"').replace("\r", "").replace("\n", "")
        b = self.BOUNDARY
        self.parts = []
        for rel, path in entries:
            head = f'--{b}\r\nContent-Disposition: form-data; name="files"; filename="{q(rel)}"\r\nContent-Type: application/octet-stream\r\n\r\n'
            self.parts.append((head.encode(), path))
        for rel, _ in entries:
            self.parts.append((f'--{b}\r\nContent-Disposition: form-data; name="paths"\r\n\r\n{rel.replace(chr(13), "").replace(chr(10), "")}'.encode(), None))
        self.tail = f"--{b}--\r\n".encode()
        self.sizes = [p.stat().st_size if p else 0 for _h, p in self.parts]

    def __len__(self):
        return sum(len(h) + n + 2 for (h, _p), n in zip(self.parts, self.sizes)) + len(self.tail)

    def __iter__(self):
        for (head, path), n in zip(self.parts, self.sizes):
            yield head
            if path:
                left = n
                with open(path, "rb") as fh:
                    while left > 0:
                        chunk = fh.read(min(1024 * 1024, left))
                        if not chunk:
                            yield b"\0" * left  # file shrank: keep Content-Length true
                            break
                        left -= len(chunk)
                        yield chunk
            yield b"\r\n"
        yield self.tail


def vault_process(entries):
    """POST (relative name, file) pairs to Drop2Vault. Returns (suggested
    filename, temp file holding the response)."""
    if not DROP2VAULT_URL:
        abort(501, "encryption is not configured on this server (PCMANFM_DROP2VAULT_URL is not set)")
    # The request library reads every file whole to build the upload: bound what it may be asked to hold.
    if sum(p.stat().st_size for _rel, p in entries) > MAX_ENCRYPT_MB * 1024 * 1024:
        abort(413, f"too large to encrypt in one go (more than {MAX_ENCRYPT_MB} MB)")
    import requests
    try:
        resp = requests.post(f"{DROP2VAULT_URL}/process", data=_MultipartStream(entries), timeout=DROP2VAULT_TIMEOUT, stream=True,
                             headers={"Content-Type": f"multipart/form-data; boundary={_MultipartStream.BOUNDARY}"})
    except requests.RequestException:
        abort(502, "could not reach the encryption service")
    try:
        if resp.status_code != 200:
            abort(502, (resp.text or "").strip()[:300] or f"the encryption service answered {resp.status_code}")
        disposition = resp.headers.get("Content-Disposition", "")
        m = re.search(r"filename\*\s*=\s*[^']*''([^;]+)", disposition)
        if m:
            from urllib.parse import unquote
            filename = unquote(m.group(1).strip())
        else:
            m = re.search(r'filename="([^"]+)"|filename=([^;]+)', disposition)
            filename = (m.group(1) or m.group(2)).strip() if m else ""
        out = tempfile.NamedTemporaryFile(dir=_spool_dir(), prefix="vault-", delete=False)
        try:
            with out:
                for chunk in resp.iter_content(1024 * 1024):
                    out.write(chunk)
        except BaseException:
            Path(out.name).unlink(missing_ok=True)
            raise
        return os.path.basename(filename.replace("\\", "/")) or "result", Path(out.name)
    except requests.RequestException:
        abort(502, "the encryption service closed the connection")
    finally:
        resp.close()


def _store_new(tmp, dest):
    """Move a finished temp file to `dest`, never overwriting."""
    require_target_writable(dest)
    try:
        try:
            os.link(tmp, dest)  # same filesystem: no second copy; fails if dest exists
            return
        except FileExistsError:
            raise
        except OSError:
            pass
        with open(dest, "xb") as out, open(tmp, "rb") as src:
            shutil.copyfileobj(src, out, 1024 * 1024)
    except FileExistsError:
        abort(409, f"{dest.name} already exists")


def _tree_entries(src, prefix, skipped=None):
    """(archive name, path) for every readable regular file under src."""
    budget = [MAX_ARCHIVE_ENTRIES]
    out = [(str(Path(prefix) / p.relative_to(src)), p) for p, de in walk(src, time.monotonic() + 120, budget, skipped=skipped)
           if de.is_file(follow_symlinks=False) and _readable(p)]
    if budget[0] < 0:
        abort(413, "too many files to encrypt at once")
    return out


def _passphrase(body):
    pw = body.get("passphrase")
    if not isinstance(pw, str) or len(pw) < MIN_PASSPHRASE:
        abort(400, f"a passphrase of at least {MIN_PASSPHRASE} characters is needed")
    return pw


def age_encrypt(entries, passphrase):
    """tar the (archive name, file) pairs, encrypt with an age passphrase; returns a temp file."""
    if sum(p.stat().st_size for _rel, p in entries) > MAX_AGE_MB * 1024 * 1024:
        abort(413, f"too large to encrypt in one go (more than {MAX_AGE_MB} MB)")
    import io, tarfile
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        for rel, path in entries:
            tf.add(str(path), arcname=rel, recursive=False)
    out = tempfile.NamedTemporaryFile(dir=_spool_dir(), prefix="age-", delete=False)
    try:
        with out:
            out.write(_age.encrypt(buf.getvalue(), passphrase))
    except BaseException:
        Path(out.name).unlink(missing_ok=True)
        raise
    return Path(out.name)


def age_decrypt(src, dest_dir, passphrase):
    """Decrypt an age .tar.age beside itself into a new folder named after it; never overwrites."""
    import io, tarfile
    if src.stat().st_size > MAX_AGE_MB * 1024 * 1024:
        abort(413, f"too large to decrypt in one go (more than {MAX_AGE_MB} MB)")
    try:
        plain = _age.decrypt(src.read_bytes(), passphrase)
    except Exception:
        abort(403, "wrong passphrase, or not an age file")
    try:
        tf = tarfile.open(fileobj=io.BytesIO(plain), mode="r:")
    except tarfile.TarError:
        abort(400, "the decrypted data is not a tar archive")
    with tf:
        members = tf.getmembers()
        if any(not (m.isfile() or m.isdir()) for m in members):
            abort(400, "the decrypted archive contains links or special files and was not unpacked")
        if sum(m.size for m in members) > MAX_EXTRACT_BYTES or len(members) > MAX_ARCHIVE_ENTRIES:
            abort(413, "the decrypted folder is larger than the allowed size")
        tops = {m.name.strip("/").split("/")[0] for m in members}
        # One top-level name (what Encrypt writes) comes back as itself; several are gathered in a folder named after the file.
        root = dest_dir if len(tops) == 1 else dest_dir / valid_name(src.name[:-len(AGE_SUFFIX)])
        result = root / valid_name(next(iter(tops))) if len(tops) == 1 else root
        if exists(result):
            abort(409, f"{result.name} already exists")
        plan = [(m, _safe_member(root, m.name)) for m in members]
        require_writable_parent(result / "x")
        require_target_writable(result)
        made = []
        try:
            root.mkdir(exist_ok=True)
            for m, target in plan:
                if m.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                with tf.extractfile(m) as f, open(target, "xb") as out:
                    shutil.copyfileobj(f, out, 1024 * 1024)
        except BaseException:
            shutil.rmtree(result, ignore_errors=True) if result.is_dir() else result.unlink(missing_ok=True)
            raise
    return result


@app.route("/api/encrypt", methods=["POST"])
@heavy
def api_encrypt():
    """Encrypt a file, a folder, or the selection `names` inside folder
    `path`. The result `<name>.crypt.tar` is saved beside the source."""
    body = body_json()
    names, paths = body.get("names") or [], body.get("paths") or []
    if not isinstance(names, list) or not isinstance(paths, list):
        abort(400, "names must be a list")
    left_out = [0]
    if paths:
        items = [resolve(p, "read", link=True)[0] for p in paths]
        resolved = dest_dir = items[0].parent
        entries = []
        for item, top in zip(items, _top_names(items)):
            if item.is_symlink():
                continue
            entries += _tree_entries(item, top, left_out) if item.is_dir() else [(top, item)]
        stem = items[0].name if len(items) == 1 else f"{resolved.name}-selection"
    else:
        resolved, _ = resolve(body.get("path", ""), "read")
    if paths:
        pass
    elif names:
        if not resolved.is_dir():
            abort(400, "not a folder")
        dest_dir, entries = resolved, []
        for n in names:
            item, _ = resolve(str(resolved / valid_name(n)), "read", link=True)
            if item.is_symlink():
                continue
            entries += _tree_entries(item, Path(resolved.name) / item.name, left_out) if item.is_dir() else [(str(Path(resolved.name) / item.name), item)]
        stem = names[0] if len(names) == 1 else f"{resolved.name}-selection"
    elif resolved.is_dir():
        # Beside the folder, never inside it: a second encrypt would otherwise
        # swallow the first one's output. A root has no parent to sit beside.
        dest_dir = resolved if is_root(resolved) else resolved.parent
        entries, stem = _tree_entries(resolved, resolved.name, left_out), resolved.name
    elif resolved.is_file():
        dest_dir, entries, stem = resolved.parent, [(resolved.name, resolved)], resolved.stem or resolved.name
    else:
        abort(400, "not a file or folder")
    resolve(str(dest_dir), "write")
    if not entries:
        abort(400, "nothing to encrypt")
    dest = dest_dir / valid_name(stem + ENC_SUFFIX)
    if exists(dest):
        abort(409, f"{dest.name} already exists")
    if encrypt_mode() == "age":
        dest = dest_dir / valid_name(stem + AGE_SUFFIX)
        if exists(dest):
            abort(409, f"{dest.name} already exists")
        tmp = age_encrypt(entries, _passphrase(body))
    else:
        _, tmp = vault_process(entries)
    try:
        _store_new(tmp, dest)
    finally:
        tmp.unlink(missing_ok=True)
    return jsonify(status="ok", name=dest.name, path=str(dest), left_out=left_out[0])


@app.route("/api/decrypt", methods=["POST"])
@heavy
def api_decrypt():
    """Decrypt a `.crypt.tar` beside itself. A folder comes back from the
    service as a zip wrapping one top-level folder; it is unpacked into a
    real folder rather than left as a zip."""
    body = body_json()
    resolved, _ = resolve(body.get("path", ""), "read")
    if resolved.is_file() and resolved.name.endswith(AGE_SUFFIX):
        if not _age:
            abort(501, "local decryption needs pyrage, which is not installed")
        dest_dir, _ = resolve(str(resolved.parent), "write")
        out = age_decrypt(resolved, dest_dir, _passphrase(body))
        return jsonify(status="ok", name=out.name, path=str(out), is_dir=out.is_dir())
    if not resolved.is_file() or not resolved.name.endswith(ENC_SUFFIX):
        abort(400, f"not a {ENC_SUFFIX} or {AGE_SUFFIX} file")
    dest_dir, _ = resolve(str(resolved.parent), "write")
    filename, tmp = vault_process([(resolved.name, resolved)])
    try:
        members = None
        if filename.lower().endswith(".zip") and zipfile.is_zipfile(tmp):
            with zipfile.ZipFile(tmp) as zf:
                infos = [m for m in zf.infolist() if not m.is_dir()]
                parts = [[p for p in m.filename.replace("\\", "/").split("/") if p] for m in infos]
                # Only the service's own repackaging has this shape; a plain
                # file that happens to be a zip is stored as that file.
                if infos and all(len(p) > 1 for p in parts) and len({p[0] for p in parts}) == 1:
                    folder = dest_dir / valid_name(filename[:-4])
                    if exists(folder):
                        abort(409, f"{folder.name} already exists")
                    if any(stat_mod.S_ISLNK(m.external_attr >> 16) for m in infos):
                        abort(400, "the decrypted archive contains links and was not unpacked")
                    if sum(m.file_size for m in infos) > MAX_EXTRACT_BYTES or len(infos) > MAX_ARCHIVE_ENTRIES:
                        abort(413, "the decrypted folder is larger than the allowed size")
                    members = [(m, _safe_member(folder, "/".join(p[1:]))) for m, p in zip(infos, parts)]
                    require_writable_parent(folder / "x")
                    require_target_writable(folder)
                    try:
                        for m, target in members:
                            target.parent.mkdir(parents=True, exist_ok=True)
                            with zf.open(m) as src, open(target, "xb") as out:
                                shutil.copyfileobj(src, out, 1024 * 1024)
                    except BaseException:
                        shutil.rmtree(folder, ignore_errors=True)
                        raise
                    return jsonify(status="ok", name=folder.name, path=str(folder), is_dir=True)
        dest = dest_dir / valid_name(filename)
        _store_new(tmp, dest)
        return jsonify(status="ok", name=dest.name, path=str(dest), is_dir=False)
    finally:
        tmp.unlink(missing_ok=True)


# -------------------------------------------------------------- photo tools
#
# Nothing here re-encodes a picture. Rotation and capture dates are metadata
# edits made by exiftool on a private copy, which replaces the original only
# after its pixels have been checked to be identical.

LIVE_STILL_EXT = {".jpg", ".jpeg", ".heic", ".heif"}
TAG_ROTATE_EXT = {".jpg", ".jpeg", ".jpe", ".jfif", ".tif", ".tiff"}      # turned by their orientation tag alone
PIXEL_ROTATE_EXT = {".png", ".webp", ".heic", ".heif"}                      # no tag viewers honour: pixels are turned
ROTATE_EXT = TAG_ROTATE_EXT | PIXEL_ROTATE_EXT
QUICKTIME_EXT = {".mov", ".mp4", ".m4v"}
# EXIF orientation after one more quarter turn clockwise (mirrored values included).
_TURN_RIGHT = {1: 6, 6: 3, 3: 8, 8: 1, 2: 7, 7: 4, 4: 5, 5: 2}
_TURN_LEFT = {v: k for k, v in _TURN_RIGHT.items()}
MAX_RENAME_BY_DATE = _env_int("PCMANFM_MAX_RENAME_BY_DATE", 2000)
MAX_CLEANUP_JUNK = _env_int("PCMANFM_MAX_CLEANUP_JUNK", 5000)
RENAME_LOG_KEEP = 50
_DATE_PREFIX = re.compile(r"^\d{4}-\d{2}-\d{2}--")
_ISO_DATE = re.compile(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})$")
JUNK_FILES = {".ds_store", "thumbs.db", "ehthumbs.db", "desktop.ini", ".localized", ".apdisk", "icon\r"}
JUNK_DIRS = {"__macosx", ".spotlight-v100", ".trashes", ".fseventsd", ".temporaryitems", ".documentrevisions-v100"}


LIVE_VIDEO_MAX_BYTES = _env_int("PCMANFM_LIVE_VIDEO_MAX_MB", 40) * 1024 * 1024


def live_photo_videos(names, sizes=None):
    """{still name: video name} for each photo with a same-stem .mov beside it,
    which is how an iPhone exports a Live Photo. Names only: reading the
    matching identifiers would cost a metadata parse per file per listing."""
    movs = {}
    for n in names:
        stem, ext = os.path.splitext(n)
        # A Live Photo's clip is a couple of seconds: a long video that happens to share the name is not one.
        if ext.lower() == ".mov" and (sizes is None or sizes.get(n, 0) <= LIVE_VIDEO_MAX_BYTES):
            movs.setdefault(stem.lower(), n)
    out, used = {}, set()
    for n in names:
        stem, ext = os.path.splitext(n)
        if ext.lower() in LIVE_STILL_EXT and stem.lower() in movs and stem.lower() not in used:
            out[n] = movs[stem.lower()]
            used.add(stem.lower())      # IMG_1.JPG and IMG_1.HEIC cannot both own IMG_1.MOV
    return out


def live_photo_video(path):
    """The video half of a Live Photo, or None."""
    if path.suffix.lower() not in LIVE_STILL_EXT:
        return None
    try:
        for de in os.scandir(path.parent):
            stem, ext = os.path.splitext(de.name)
            if ext.lower() == ".mov" and stem.lower() == path.stem.lower() and de.is_file() and de.stat().st_size <= LIVE_VIDEO_MAX_BYTES:
                return Path(de.path)
    except OSError:
        pass
    return None


def is_junk_name(name, is_dir):
    low = name.lower()
    return low in JUNK_DIRS if is_dir else (low in JUNK_FILES or low.startswith("._"))


def _exiftool(args, timeout=60):
    """Run exiftool; (ok, stdout). 501 when it is not installed."""
    if shutil.which("exiftool") is None:
        abort(501, "this needs exiftool, which is not installed on this server")
    try:
        out = subprocess.run(["exiftool", *args], timeout=timeout, capture_output=True, stdin=subprocess.DEVNULL)
        return out.returncode == 0, out.stdout.decode("utf-8", "replace")
    except (subprocess.TimeoutExpired, OSError):
        return False, ""


def _pixel_digest(path):
    """Hash of the decoded pixels as stored, ignoring every metadata tag."""
    from PIL import Image
    with Image.open(path) as im:
        h = hashlib.sha256(f"{im.mode}|{im.size}".encode())
        im.load()
        width, height = im.size
        for top in range(0, height, 256):                    # strips: the whole picture is never held a second time
            h.update(im.crop((0, top, width, min(height, top + 256))).tobytes())
        return h.hexdigest()


def _orientation(path):
    from PIL import Image
    with Image.open(path) as im:
        value = im.getexif().get(0x0112, 1)
    return value if value in _TURN_RIGHT else 1


def edit_copy(resolved, edit, mtime=None):
    """edit(src, dst) writes the changed copy to `dst` (which does not exist yet) and leaves `src` alone, then the copy
    is swapped in. The original is untouched until edit() returns, so a failed or refused edit changes nothing. The
    tool writes the copy itself (exiftool -o), so a large video is written once, not copied and then rewritten."""
    dst = resolved.with_name(f".pcmanfm-{uuid.uuid4().hex}{resolved.suffix}")
    try:
        edit(resolved, dst)
        shutil.copymode(resolved, dst)
        if mtime is not None:
            os.utime(dst, (mtime, mtime))
        os.replace(dst, resolved)
    finally:
        dst.unlink(missing_ok=True)


def rotate_image(resolved, direction):
    """One rotation of a file at a time, across both workers: a second click waits for the first and then turns the
    result, instead of both starting from the same original and one turn being lost."""
    if direction not in ("left", "right"):
        abort(400, "direction must be left or right")
    with _file_lock(_lock_path("rotate-" + hashlib.sha1(str(resolved).encode()).hexdigest())):
        return _rotate_image(resolved, direction)


def _rotate_image(resolved, direction):
    if direction not in ("left", "right"):
        abort(400, "direction must be left or right")
    if not resolved.is_file():
        abort(400, "not a file")
    if resolved.suffix.lower() in PIXEL_ROTATE_EXT:
        return rotate_pixels(resolved, direction)
    if resolved.suffix.lower() not in ROTATE_EXT:
        abort(415, "this kind of image cannot be rotated here; it is left as it is")
    try:
        new = (_TURN_RIGHT if direction == "right" else _TURN_LEFT)[_orientation(resolved)]
        before = _pixel_digest(resolved)
    except HTTPException:
        raise
    except Exception:
        abort(415, "this image could not be read")

    def edit(src, tmp):
        ok, _ = _exiftool(["-n", "-q", "-o", str(tmp), f"-IFD0:Orientation={new}", str(src)])
        if not ok or not tmp.exists():
            abort(415, "the orientation of this image could not be written")
        if _pixel_digest(tmp) != before or _orientation(tmp) != new:
            abort(500, "the rotated copy did not check out; the file was left unchanged")
    edit_copy(resolved, edit)
    return {"orientation": new, "mtime": resolved.stat().st_mtime, "reencoded": False, "backup": None}


def _png_extras(info, text):
    """The PNG chunks Pillow reads but does not write back on its own."""
    import struct
    from PIL import PngImagePlugin
    extra = PngImagePlugin.PngInfo()
    for key, value in text.items():
        try:
            str(value).encode("latin-1")
            extra.add_text(key, str(value))
        except UnicodeEncodeError:
            extra.add_itxt(key, str(value))
    if "srgb" in info:
        extra.add(b"sRGB", bytes([int(info["srgb"])]))
    if "gamma" in info:
        extra.add(b"gAMA", struct.pack(">I", round(float(info["gamma"]) * 100000)))
    if "chromaticity" in info and len(info["chromaticity"]) == 8:
        extra.add(b"cHRM", struct.pack(">8I", *[round(float(v) * 100000) for v in info["chromaticity"]]))
    return extra


def rotate_pixels(resolved, direction):
    """Rotate a format that has no orientation tag viewers honour. PNG and
    lossless WebP are rewritten without changing a single pixel value, which
    is checked. Lossy WebP and HEIC have to be re-encoded, so the original is
    kept in the trash can instead of being destroyed. EXIF, the colour
    profile and XMP are carried over in every case."""
    from PIL import Image, ImageOps
    ext = resolved.suffix.lower()
    if ext in HEIC_EXT and not HEIC_OK:
        abort(501, "rotating HEIC needs the pillow-heif package, which is not installed on this server")
    turn = Image.Transpose.ROTATE_270 if direction == "right" else Image.Transpose.ROTATE_90
    back = Image.Transpose.ROTATE_90 if direction == "right" else Image.Transpose.ROTATE_270
    fd, name = tempfile.mkstemp(prefix=".pcmanfm-", suffix=resolved.suffix, dir=resolved.parent)
    os.close(fd)
    tmp = Path(name)
    try:
        try:
            with Image.open(resolved) as im:
                if getattr(im, "n_frames", 1) > 1:
                    abort(415, "an animated or multi-image file cannot be rotated here; it is left as it is")
                im.load()
                info, text = dict(im.info), dict(getattr(im, "text", None) or {})
                upright = ImageOps.exif_transpose(im)        # bake in any orientation tag first, exactly once
                exif = upright.getexif()                     # read after: the tag it just applied is gone
                exif.pop(0x0112, None)
                out = upright.transpose(turn)
                keep = {k: info[k] for k in ("icc_profile", "xmp", "dpi", "transparency") if info.get(k) is not None}
                exif_bytes = exif.tobytes() if len(exif) else None
                lossless = True
                if ext == ".png":
                    opts = {"format": "PNG", "pnginfo": _png_extras(info, text), **{k: keep[k] for k in ("icc_profile", "dpi", "transparency") if k in keep}}
                elif ext == ".webp":
                    with open(resolved, "rb") as fh:
                        lossless = b"VP8L" in fh.read(64)
                    opts = {"format": "WEBP", "method": 4, **({"lossless": True} if lossless else {"quality": 95}),
                            **{k: keep[k] for k in ("icc_profile", "xmp") if k in keep}}
                else:
                    lossless = False
                    out.info = {k: info[k] for k in ("icc_profile", "xmp", "nclx_profile") if info.get(k) is not None}
                    opts = {"format": "HEIF", "quality": 95}
                if exif_bytes:
                    opts["exif"] = exif_bytes
                out.save(tmp, **opts)
                with Image.open(tmp) as check:
                    check.load()
                    if check.size != out.size:
                        abort(500, "the rotated copy did not check out; the file was left unchanged")
                    if lossless and (check.mode != upright.mode or check.transpose(back).tobytes() != upright.tobytes()
                                     or check.getpalette() != upright.getpalette()):
                        abort(500, "the rotated copy did not check out; the file was left unchanged")
                    kept = check.getexif()
                    if any(kept.get(tag) != value for tag, value in exif.items()):
                        abort(500, "the rotated copy lost metadata; the file was left unchanged")
        except HTTPException:
            raise
        except Exception:
            abort(415, "this image could not be rotated; it is left as it is")
        shutil.copymode(resolved, tmp)
        # A re-encode is not the original any more: keep the original restorable.
        # The original goes to the trash as a second name for the same bytes, then the new file takes the name:
        # the file is never missing in between, and a failed swap takes the backup away again.
        backup = None if lossless else move_to_trash(resolved, backup=True, keep=True)
        try:
            os.replace(tmp, resolved)
        except BaseException:
            if backup:
                shutil.rmtree(trash_root() / backup, ignore_errors=True)
            raise
    finally:
        tmp.unlink(missing_ok=True)
    return {"orientation": 1, "mtime": resolved.stat().st_mtime, "reencoded": not lossless, "backup": backup}


@app.route("/api/rotate-image", methods=["POST"])
def api_rotate_image():
    body = body_json()
    resolved, _ = resolve(body.get("path", ""), "write")
    return jsonify(status="ok", **rotate_image(resolved, body.get("direction", "right")))


@app.route("/api/file-view/rotate", methods=["POST"])
def api_file_view_rotate():
    """The viewer page's Rotate buttons: form posts, since that page runs no script."""
    resolved, _ = resolve(request.form.get("path", ""), "write")
    rotate_image(resolved, request.form.get("direction", "right"))
    return redirect(_view_url(resolved), code=303)


def _capture_cache_file(folder):
    return STATE_DIR / "capture-dates" / (hashlib.sha1(str(folder).encode()).hexdigest() + ".json")


def _clean_date(value):
    """'YYYY-MM-DDTHH:MM:SS' or None; exiftool prints unset dates as zeros."""
    value = str(value or "")[:19]
    m = _ISO_DATE.match(value)
    return value if m and int(m.group(1)) > 1904 and 1 <= int(m.group(2)) <= 12 else None


MAX_CAPTURE_FILES = _env_int("PCMANFM_MAX_CAPTURE_FILES", 50000)
# Files exiftool did not answer for (a timeout) are not asked again for a while, in this process:
# {(cache file, name, mtime_ns, size): when}. The answer on disk stays "unknown", never "no date".
CAPTURE_RETRY_SECONDS = float(os.environ.get("PCMANFM_CAPTURE_RETRY_SECONDS", "600"))
_capture_unanswered = {}
CAPTURE_SAVE_SECONDS = float(os.environ.get("PCMANFM_CAPTURE_SAVE_SECONDS", "5"))


def folder_capture_dates(folder):
    """{name: 'YYYY-MM-DDTHH:MM:SS'} for the photos and videos in `folder`
    that carry a capture date of their own. One exiftool run per 400 files,
    remembered per file (name, mtime, size) so only new or changed files are
    read again. The answer is saved after every run, so one that is cut short
    carries on from there; a run that fails (a timeout) is not remembered as
    "has no date"; and two requests for one folder share the work."""
    files = {}
    with os.scandir(folder) as it:
        for de in it:
            if hidden_from_walk(de.name) or media_kind(de.name) not in ("image", "video"):
                continue
            try:
                if de.is_file():
                    st = de.stat()
                    files[de.name] = [st.st_mtime_ns, st.st_size]
            except OSError:
                continue
            if len(files) >= MAX_CAPTURE_FILES:
                break
    cache_file = _capture_cache_file(folder)

    def load():
        try:
            cache = json.loads(cache_file.read_text())
        except (OSError, ValueError):
            cache = {}
        return {n: cache[n][2] for n, sig in files.items() if n in cache and cache[n][:2] == sig}
    known = load()
    if any(n not in known for n in files):
        with _file_lock(_lock_path("capture-" + cache_file.stem)):
            known = load()                      # another request may have done it while this one waited
            now = time.monotonic()
            for k in [k for k, t in _capture_unanswered.items() if now - t > CAPTURE_RETRY_SECONDS]:
                _capture_unanswered.pop(k, None)
            missing = [n for n in files if n not in known and (cache_file.stem, n, *files[n]) not in _capture_unanswered]
            have_exiftool = bool(shutil.which("exiftool"))
            saved = 0.0
            for i in range(0, len(missing), 400):
                chunk = missing[i:i + 400]
                found, answered = {}, set()
                if have_exiftool:
                    # QuickTimeUTC: video dates are stored in UTC and are turned into
                    # the server's local time, like the wall-clock dates of photos.
                    ok, out = _exiftool(["-json", "-fast2", "-api", "QuickTimeUTC=1", "-d", "%Y-%m-%dT%H:%M:%S",
                                         "-DateTimeOriginal", "-CreationDate", "-CreateDate",
                                         *[str(folder / n) for n in chunk]], timeout=180)
                    try:
                        rows = json.loads(out or "[]") if ok or out else []
                    except ValueError:
                        rows = []
                    for row in rows:
                        name = os.path.basename(row.get("SourceFile", ""))
                        answered.add(name)
                        found[name] = (_clean_date(row.get("DateTimeOriginal")) or _clean_date(row.get("CreationDate"))
                                       or _clean_date(row.get("CreateDate")))
                else:
                    for n in chunk:
                        if media_kind(n) == "image":
                            answered.add(n)
                            found[n] = _clean_date(capture_info(folder / n, "image").get("date"))
                # A file the tool never answered for is read again next time, not remembered as undated.
                for n in chunk:
                    if n in answered:
                        known[n] = found.get(n)
                    else:
                        _capture_unanswered[(cache_file.stem, n, *files[n])] = time.monotonic()
                # The whole cache is rewritten, so on a big folder it is not rewritten after every chunk: at most every few
                # seconds, and at the end. A run cut short loses at most those seconds of work.
                if time.monotonic() - saved < CAPTURE_SAVE_SECONDS and i + 400 < len(missing):
                    continue
                saved = time.monotonic()
                try:
                    cache_file.parent.mkdir(parents=True, exist_ok=True)
                    tmp = cache_file.with_name(f".{cache_file.name}.{uuid.uuid4().hex}.tmp")
                    tmp.write_text(json.dumps({n: [*files[n], known[n]] for n in files if n in known}))
                    os.replace(tmp, cache_file)
                except OSError:
                    pass          # a cache that cannot be written only costs the next read
    return {n: d for n, d in known.items() if d}


@app.route("/api/capture-dates")
def api_capture_dates():
    resolved, _ = resolve(request.args.get("path", ""), "read")
    if not resolved.is_dir():
        abort(400, "not a folder")
    return jsonify(path=str(resolved), dates=folder_capture_dates(resolved))


def _offset_text(minutes):
    sign = "-" if minutes < 0 else "+"
    return f"{sign}{abs(minutes) // 60:02d}:{abs(minutes) % 60:02d}"


@app.route("/api/set-capture-date", methods=["POST"])
def api_set_capture_date():
    """Write the capture date into the file's own metadata, at the UTC offset
    the caller states: the server's timezone is not the photographer's."""
    body = body_json()
    resolved, _ = resolve(body.get("path", ""), "write")
    if not resolved.is_file():
        abort(400, "not a file")
    kind = media_kind(resolved.name)
    if kind not in ("image", "video"):
        abort(415, "only photos and videos have a capture date")
    date = str(body.get("date", ""))
    m = _ISO_DATE.match(date)
    if not m:
        abort(400, "date must look like 2024-05-01T14:22:10")
    from datetime import datetime, timedelta, timezone
    try:
        naive = datetime(*[int(x) for x in m.groups()])
        offset = body.get("offset_minutes")
        if offset is None:
            # A script calling by hand has no offset to give: the server's zone is the only guess.
            offset = int(naive.astimezone().utcoffset().total_seconds() // 60)
        elif isinstance(offset, bool) or not isinstance(offset, int) or not -720 <= offset <= 840:
            raise ValueError
        epoch = naive.replace(tzinfo=timezone(timedelta(minutes=offset))).timestamp()
    except (ValueError, OverflowError):
        abort(400, "invalid date or offset_minutes (whole minutes east of UTC, -720 to 840)")
    stamp, off = date.replace("-", ":").replace("T", " "), _offset_text(offset)
    if kind == "video":
        if resolved.suffix.lower() not in QUICKTIME_EXT:
            abort(415, "a capture date can only be written into MOV and MP4 videos")
        args = ["-api", "QuickTimeUTC=1", f"-QuickTime:CreateDate={stamp}{off}", f"-QuickTime:ModifyDate={stamp}{off}", f"-Keys:CreationDate={stamp}{off}"]
        before = None
    else:
        args = [f"-DateTimeOriginal={stamp}", f"-CreateDate={stamp}", f"-OffsetTimeOriginal={off}", f"-OffsetTimeDigitized={off}"]
        try:
            before = _pixel_digest(resolved)
        except Exception:
            abort(415, "this image could not be read, so it was left unchanged")

    def edit(src, tmp):
        ok, _ = _exiftool(["-q", "-o", str(tmp), *args, str(src)], timeout=300)
        if not ok or not tmp.exists():
            abort(415, "the capture date could not be written into this file")
        if before is not None and _pixel_digest(tmp) != before:
            abort(500, "the edited copy did not check out; the file was left unchanged")
    edit_copy(resolved, edit, mtime=epoch)
    return jsonify(status="ok", date=date, offset_minutes=offset, mtime=resolved.stat().st_mtime)


def _rename_log_dir():
    return STATE_DIR / "rename-log"


def _rename_batches():
    """Undoable bulk renames, newest first; expired ones are dropped."""
    out, cutoff = [], time.time() - TRASH_RETENTION_DAYS * 86400
    try:
        files = sorted(_rename_log_dir().glob("*.json"), reverse=True)
    except OSError:
        return out
    for n, f in enumerate(files):
        try:
            data = json.loads(f.read_text())
        except (OSError, ValueError):
            continue
        if data.get("at", 0) < cutoff or n >= RENAME_LOG_KEEP:
            f.unlink(missing_ok=True)
            continue
        out.append(data)
    return out


def _date_name(name, date):
    return date[:10] + "--" + _DATE_PREFIX.sub("", name)


def _rename_noreplace(src, target):
    """Rename that never replaces: os.rename would silently overwrite a file that appeared after the check. A hard
    link fails if the name is taken; where links are not possible the plain rename (and its small race) remains."""
    try:
        os.link(src, target)
    except FileExistsError:
        raise
    except OSError:
        os.rename(src, target)
        return
    try:
        os.unlink(src)
    except OSError:
        os.unlink(target)
        raise


def _can_rename(src, target):
    """None when src may be renamed to target (same folder), else the reason."""
    if denied_name(target.name) or denied_name(src.name):
        return "blocked by the denylist"
    entry = match_entry(target)
    if not path_allowed(src.parent, "write") or entry is None or not entry.write:
        return "write is not permitted here"
    if exists(target):
        return f"'{target.name}' already exists"
    return None


@app.route("/api/rename-by-date", methods=["POST"])
def api_rename_by_date():
    """Propose (and with apply, perform) 'YYYY-MM-DD--<name>' from the date each
    file was taken. Only a date stored in the file counts: the filesystem's is
    often just when the file was copied here."""
    body = body_json()
    paths, apply = body.get("paths"), body.get("apply") is True
    if not isinstance(paths, list) or not paths or len(paths) > MAX_RENAME_BY_DATE:
        abort(400, f"paths must list 1 to {MAX_RENAME_BY_DATE} files")
    items, pairs, dates = [], [], {}
    batch = None
    try:
        for raw in paths:
            resolved, _ = resolve(raw, "read", link=True)
            item = {"path": str(resolved), "name": resolved.name, "new_name": None, "capture_time": None, "status": "skipped", "reason": None}
            items.append(item)
            if not exists(resolved):
                item["reason"] = "not found"
            elif resolved.is_symlink() or not resolved.is_file():
                item["reason"] = "not a file"
            elif media_kind(resolved.name) not in ("image", "video"):
                item["reason"] = "not a photo or video"
            else:
                if resolved.parent not in dates:
                    dates[resolved.parent] = folder_capture_dates(resolved.parent)
                date = dates[resolved.parent].get(resolved.name)
                if not date:
                    item["reason"] = "no capture date in the file"
                    continue
                item["capture_time"], item["new_name"] = date, _date_name(resolved.name, date)
                target = resolved.parent / item["new_name"]
                if target == resolved:
                    item["status"] = "already"
                    continue
                moves = [(resolved, target)]
                video = live_photo_video(resolved)
                if video is not None:        # the two halves of a Live Photo stay a pair
                    moves.append((video, video.parent / (os.path.splitext(item["new_name"])[0] + video.suffix)))
                reason = next((r for r in (_can_rename(a, b) for a, b in moves) if r), None)
                if reason:
                    item["reason"] = reason
                    continue
                item["status"] = "ready"
                if apply:
                    done = []
                    try:
                        for a, b in moves:
                            _rename_noreplace(a, b)
                            done.append((a, b))
                    except FileExistsError as e:
                        for a, b in reversed(done):         # a Live Photo is renamed whole or not at all
                            os.rename(b, a)
                        item["status"], item["reason"] = "skipped", f"'{os.path.basename(e.filename2 or str(target))}' already exists"
                        continue
                    pairs.extend([str(a), str(b)] for a, b in done)
                    item["status"] = "renamed"
    finally:
        # Written even when a rename fails half way: what was renamed can still be put back.
        if pairs:
            batch = time.strftime("%Y%m%d%H%M%S") + "-" + uuid.uuid4().hex[:8]
            try:        # failing to record it leaves the rename done and simply offers no undo
                _rename_log_dir().mkdir(parents=True, exist_ok=True)
                tmp = _rename_log_dir() / f".{batch}.{uuid.uuid4().hex}.tmp"
                tmp.write_text(json.dumps({"id": batch, "at": time.time(), "pairs": pairs}))
                os.replace(tmp, _rename_log_dir() / f"{batch}.json")
            except OSError:
                batch = None
    return jsonify(items=items, renamed=sum(1 for i in items if i["status"] == "renamed"), applied=apply, batch=batch)


@app.route("/api/rename-batches")
def api_rename_batches():
    return jsonify(batches=[{"id": b["id"], "at": b["at"], "count": len(b["pairs"]),
                             "folder": os.path.dirname(b["pairs"][0][0])} for b in _rename_batches() if b.get("pairs")])


@app.route("/api/rename-undo", methods=["POST"])
def api_rename_undo():
    """Put a bulk rename back. Every move is checked again from scratch: files
    may have been renamed again, deleted, or their folder made read-only since."""
    body = body_json()
    bid, apply = str(body.get("id", "")), body.get("apply") is True
    if not _TRASH_ID.match(bid):
        abort(400, "invalid batch id")
    batch = next((b for b in _rename_batches() if b.get("id") == bid), None)
    if batch is None:
        abort(404, "this rename can no longer be undone")
    items, left = [], []
    for old, new in batch["pairs"]:
        item = {"name": os.path.basename(new), "new_name": os.path.basename(old), "status": "skipped", "reason": None}
        items.append(item)
        try:
            src, _ = resolve(new, "write", link=True)
            dst, _ = resolve(old, "write", link=True)
        except HTTPException as e:
            item["reason"] = e.description
            left.append([old, new])
            continue
        if not exists(src):
            item["reason"] = "no longer there"
        elif src.parent != dst.parent:
            item["reason"] = "moved since"
        else:
            item["reason"] = _can_rename(src, dst)
        if item["reason"]:
            left.append([old, new])
            continue
        item["status"] = "ready"
        if apply:
            try:
                _rename_noreplace(src, dst)
            except FileExistsError:
                item["status"], item["reason"] = "skipped", f"'{dst.name}' already exists"
                left.append([old, new])
                continue
            item["status"] = "restored"
    if apply:
        log = _rename_log_dir() / f"{bid}.json"
        if left:
            atomic_write(log, json.dumps({**batch, "pairs": left}).encode())
        else:
            log.unlink(missing_ok=True)      # fully undone: never offered twice
    return jsonify(items=items, restored=sum(1 for i in items if i["status"] == "restored"), applied=apply)


@app.route("/api/cleanup-junk", methods=["POST"])
def api_cleanup_junk():
    """List (and with apply, move to the trash) the Mac/Windows droppings under
    a folder: .DS_Store, ._* sidecars, Thumbs.db, __MACOSX and the like."""
    body = body_json()
    resolved, _ = resolve(body.get("path", ""), "delete")
    apply = body.get("apply") is True
    if not resolved.is_dir():
        abort(400, "not a folder")
    found, stack, deadline, truncated = [], [(resolved, 0)], time.monotonic() + MAX_WALK_SECONDS, False
    while stack and not truncated:
        current, depth = stack.pop()
        try:
            entries = list(os.scandir(current))
        except OSError:
            continue
        for de in entries:
            if de.name == TRASH_DIR_NAME:
                continue
            try:
                is_dir = de.is_dir(follow_symlinks=False)
            except OSError:
                continue
            if is_junk_name(de.name, is_dir) and not de.is_symlink():
                path = Path(de.path)
                if not path_allowed(path, "delete"):
                    continue
                size = _tree_bytes(path) if is_dir else de.stat(follow_symlinks=False).st_size
                found.append({"path": de.path, "name": de.name, "is_dir": is_dir, "size": size, "depth": depth})
            elif is_dir and not denied_name(de.name) and not is_build_dir(de.name):
                # Build folders are not junk, and nothing inside one is ours to tidy.
                stack.append((Path(de.path), depth + 1))
            if len(found) >= MAX_CLEANUP_JUNK or time.monotonic() > deadline:
                truncated = True
                break
    removed = 0
    if apply:
        # Deepest first, so nothing is orphaned by its parent going first.
        for item in sorted(found, key=lambda i: -i["depth"]):
            try:
                move_to_trash(Path(item["path"]))
                removed += 1
            except OSError:
                item["error"] = "could not be moved to the trash"
    return jsonify(items=found, count=len(found), bytes=sum(i["size"] for i in found), removed=removed, applied=apply, truncated=truncated)


start_health_thread()

if __name__ == "__main__":
    app.run(host=os.environ.get("PCMANFM_HOST", "127.0.0.1"), port=_env_int("PCMANFM_PORT", 9530))
