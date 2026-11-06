# summary: pytest fixtures — a throwaway allowlist (rw, ro, nested no-delete, outside) and a Flask test client for server.py.
import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import server  # noqa: E402


@pytest.fixture
def env(tmp_path, monkeypatch):
    rw, ro, outside = tmp_path / "rw", tmp_path / "ro", tmp_path / "outside"
    keep = rw / "keep"
    for d in (rw, ro, outside, keep):
        d.mkdir()
    (rw / "a.txt").write_text("alpha\nbeta needle\n")
    (rw / "sub").mkdir()
    (rw / "sub" / "b.txt").write_text("bravo\n")
    (ro / "r.txt").write_text("read only\n")
    (keep / "k.txt").write_text("kept\n")
    (outside / "secret.txt").write_text("secret\n")
    cfg = tmp_path / "folders.json"
    cfg.write_text(json.dumps([
        {"path": str(rw), "label": "rw", "read": True, "write": True, "delete": True},
        {"path": str(ro), "label": "ro", "read": True, "write": False, "delete": False},
        {"path": str(keep), "label": "keep", "read": True, "write": True, "delete": False},
    ]))
    monkeypatch.setattr(server, "CONFIG_PATH", cfg)
    monkeypatch.setattr(server, "STATE_DIR", tmp_path / "state")
    monkeypatch.setattr(server, "_folders_cache", (None, ()))
    monkeypatch.setattr(server, "INDEX_SECONDS", 0)         # no shared file listing unless a test asks for it
    monkeypatch.setattr(server, "SWEEP_HOURS", 0)          # no background sweeper in tests
    monkeypatch.setattr(server, "_age", None)              # the Drop2Vault tests must not meet the local age fallback (R464)

    class Env:
        pass
    e = Env()
    e.rw, e.ro, e.outside, e.keep, e.tmp = rw, ro, outside, keep, tmp_path
    e.client = server.app.test_client()
    return e
