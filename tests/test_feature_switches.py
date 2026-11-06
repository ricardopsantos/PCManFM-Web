# summary: tests that features.yml switches and dependency health decide which optional features are offered (R454).
import server


def _yml(env, monkeypatch, text):
    f = env.tmp / "features.yml"
    f.write_text(text)
    monkeypatch.setattr(server, "FEATURES_PATH", f)


def test_r454_no_file_means_auto(env, monkeypatch):
    monkeypatch.setattr(server, "FEATURES_PATH", env.tmp / "missing.yml")
    assert all(v is None for k, v in server.load_feature_switches().items() if k != "webmacdown")   # R465: that one defaults off


def test_r454_switched_off_hides_a_feature_that_is_healthy(env, monkeypatch):
    _yml(env, monkeypatch, "webmacdown: false\n")
    st = server.feature_status()
    assert st["webmacdown"]["healthy"] and not st["webmacdown"]["active"]
    assert "features.yml" in st["webmacdown"]["reason"]
    assert env.client.get("/api/version").get_json()["features"]["webmacdown"] is False


def test_r454_a_down_dependency_hides_encrypt_and_says_why(env, monkeypatch):
    monkeypatch.setattr(server, "FEATURES_PATH", env.tmp / "missing.yml")
    monkeypatch.setattr(server, "DROP2VAULT_URL", "http://127.0.0.1:9")   # nothing listens
    monkeypatch.setattr(server, "_d2v", {"url": None, "at": 0.0, "res": (False, "")})
    st = server.feature_status()["encrypt"]
    assert not st["active"] and "does not answer" in st["reason"]
    assert env.client.get("/api/version").get_json()["feature_status"]["encrypt"]["active"] is False



def test_r454_the_example_file_parses_and_names_every_feature():
    import yaml
    data = yaml.safe_load((server.BASE_DIR / "config" / "features.yml.example").read_text())
    assert set(data) == set(server.FEATURE_NAMES) - {"webmacdown"}   # R465: kept out of the public example


def test_r465_webmacdown_is_off_by_default_and_not_named_in_public_docs(env, monkeypatch):
    monkeypatch.setattr(server, "FEATURES_PATH", env.tmp / "missing.yml")
    assert server.load_feature_switches()["webmacdown"] is False
    root = server.BASE_DIR
    for f in [root / "README.md", root / "config" / "features.yml.example", *(root / "documents").glob("*.md")]:
        if f.name.startswith("CHANGELOG"):
            continue
        t = f.read_text().lower()
        assert "drop2vault" not in t and "webmacdown" not in t and "editor token" not in t, f.name


def test_r467_a_live_drop2vault_is_probed_as_up_and_wins_over_age(env, monkeypatch):
    import http.server, threading

    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200); self.end_headers()

        def log_message(self, *a):
            pass
    srv = http.server.HTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    monkeypatch.setattr(server, "FEATURES_PATH", env.tmp / "missing.yml")
    monkeypatch.setattr(server, "DROP2VAULT_URL", f"http://127.0.0.1:{srv.server_port}")
    monkeypatch.setattr(server, "_d2v", {"url": None, "at": 0.0, "res": (False, "")})
    monkeypatch.setattr(server, "_age", object())          # age is installed too: the service must still win
    try:
        assert server.encrypt_mode() == "vault"
    finally:
        srv.shutdown()
