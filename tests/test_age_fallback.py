# summary: R464 — with no Drop2Vault, encrypt/decrypt falls back to a local age passphrase file (.tar.age).
import pytest

import server

pyrage_passphrase = pytest.importorskip("pyrage.passphrase")


@pytest.fixture
def age(env, monkeypatch):
    monkeypatch.setattr(server, "FEATURES_PATH", env.tmp / "missing.yml")
    monkeypatch.setattr(server, "DROP2VAULT_URL", "")
    monkeypatch.setattr(server, "_age", pyrage_passphrase)
    return env


def test_r464_age_mode_is_reported_without_drop2vault(age):
    v = age.client.get("/api/version").get_json()
    assert v["encrypt_mode"] == "age" and v["features"]["encrypt"] is True


def test_r464_roundtrip_with_passphrase(age):
    c, rw = age.client, age.rw
    r = c.post("/api/encrypt", json={"path": str(rw / "sub"), "passphrase": "correct horse"})
    assert r.status_code == 200 and r.get_json()["name"] == "sub.tar.age"
    assert b"bravo" not in (rw / "sub.tar.age").read_bytes()
    (rw / "sub").rename(rw / "sub-orig")
    r = c.post("/api/decrypt", json={"path": str(rw / "sub.tar.age"), "passphrase": "correct horse"})
    assert r.status_code == 200
    assert (rw / "sub" / "b.txt").read_text() == "bravo\n"


def test_r464_wrong_or_short_passphrase_is_refused(age):
    c, rw = age.client, age.rw
    assert c.post("/api/encrypt", json={"path": str(rw / "a.txt"), "passphrase": "short"}).status_code == 400
    assert c.post("/api/encrypt", json={"path": str(rw / "a.txt")}).status_code == 400
    assert c.post("/api/encrypt", json={"path": str(rw / "a.txt"), "passphrase": "correct horse"}).status_code == 200
    r = c.post("/api/decrypt", json={"path": str(rw / "a.tar.age"), "passphrase": "wrong horse!"})
    assert r.status_code == 403 and not (rw / "a").exists()
