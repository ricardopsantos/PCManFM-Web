//! Router-level tests for the 2026-11-26 engineering review (R485 onward): limits and the trust boundary, checked
//! through the real middleware stack.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use crate::app::{router, App};
use crate::config::Settings;

pub struct TestApp {
    pub root: PathBuf,
    pub app: Arc<App>,
}

/// An app with one read-write-delete folder, its state beside it.
pub fn test_app(name: &str) -> TestApp {
    let root = std::env::temp_dir().join(format!("pcm-review-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("files")).unwrap();
    let root = crate::security::paths::realpath(&root).unwrap();
    let cfg = root.join("folders.json");
    std::fs::write(&cfg, format!(r#"[{{"path":"{}","read":true,"write":true,"delete":true}}]"#, root.join("files").display())).unwrap();
    let mut s = Settings::from_env();
    s.config_path = cfg;
    s.state_dir = root.join("state");
    s.trash_parent = root.join("state");
    s.deny_log = root.join("state/denied.log");
    TestApp { app: App::new(s), root }
}

pub async fn send(t: &TestApp, req: Request<Body>) -> (StatusCode, String) {
    let r = router(t.app.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&b).into_owned())
}

pub fn post(uri: &str, ct: &str) -> axum::http::request::Builder {
    Request::post(uri).header("host", "127.0.0.1").header("content-type", ct)
}

#[tokio::test]
async fn r485_json_body_is_capped_near_the_save_limit() {
    let t = test_app("json");
    let cap = *crate::api::MAX_JSON_BODY;
    assert!(cap < 20 * 1024 * 1024, "{cap}");
    let big = vec![b' '; cap + 1];
    let req = post("/api/mkdir", "application/json").header("content-length", big.len()).body(Body::from(big)).unwrap();
    assert_eq!(send(&t, req).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    // Chunked (no length) is cut at the cap too.
    let big = vec![b' '; cap + 1];
    let req = post("/api/mkdir", "application/json").body(Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from(big))]))).unwrap();
    assert_eq!(send(&t, req).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn r485_upload_text_field_is_capped() {
    let t = test_app("form");
    let mut body = b"--BB\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n".to_vec();
    body.extend(std::iter::repeat_n(b'a', 200 * 1024));
    body.extend_from_slice(b"\r\n--BB--\r\n");
    let req = post("/api/upload", "multipart/form-data; boundary=BB").body(Body::from(body)).unwrap();
    assert_eq!(send(&t, req).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

fn from_peer(req: axum::http::request::Builder, ip: &str) -> axum::http::request::Builder {
    let addr: std::net::SocketAddr = format!("{ip}:5555").parse().unwrap();
    req.extension(axum::extract::ConnectInfo(addr))
}

fn ext_only_app(name: &str) -> TestApp {
    let t = test_app(name);
    let mut s = Settings::from_env();
    s.config_path = t.app.settings.config_path.clone();
    s.state_dir = t.app.settings.state_dir.clone();
    s.trash_parent = t.app.settings.trash_parent.clone();
    s.deny_log = t.app.settings.deny_log.clone();
    s.ext_only_nets = crate::security::guards::parse_ext_only("10.201.2.0/24, !10.201.2.1");
    TestApp { app: App::new(s), root: t.root }
}

#[tokio::test]
async fn r486_ext_only_peer_reaches_only_the_editor_grant() {
    let t = ext_only_app("extonly");
    let files = t.root.join("files");
    std::fs::write(files.join("a.txt"), "x").unwrap();
    let list = format!("/api/list?path={}", files.display());
    // Through the proxy (another address): the full API.
    let r = from_peer(Request::get(&list).header("host", "127.0.0.1"), "192.168.16.1").body(Body::empty()).unwrap();
    assert_eq!(send(&t, r).await.0, StatusCode::OK);
    // The shared network's gateway is how the host's published port (the login proxy) arrives: excluded with `!`.
    let r = from_peer(Request::get(&list).header("host", "127.0.0.1"), "10.201.2.1").body(Body::empty()).unwrap();
    assert_eq!(send(&t, r).await.0, StatusCode::OK);
    // From the shared network: refused, Remote-User or not; the editor grant and /health still answer.
    for (uri, want) in [(list.as_str(), StatusCode::FORBIDDEN), ("/api/ext/tokens", StatusCode::FORBIDDEN),
                        ("/api/folders", StatusCode::FORBIDDEN), ("/health", StatusCode::OK),
                        ("/api/ext/ping", StatusCode::UNAUTHORIZED)] {
        let r = from_peer(Request::get(uri).header("host", "127.0.0.1").header("remote-user", "alice"), "10.201.2.2")
            .body(Body::empty()).unwrap();
        assert_eq!(send(&t, r).await.0, want, "{uri}");
    }
    // R488: the refusal log does not take the client's Remote-User.
    let log = std::fs::read_to_string(t.root.join("state/denied.log")).unwrap();
    assert!(!log.contains("alice"), "{log}");
    assert!(log.contains("\"user\": \"-\""), "{log}");
}

#[test]
fn r486_networks() {
    use crate::security::guards::Net;
    let n = Net::parse("10.201.2.0/24").unwrap();
    assert!(n.contains("10.201.2.200".parse().unwrap()));
    assert!(n.contains("::ffff:10.201.2.3".parse().unwrap()));
    assert!(!n.contains("10.201.3.1".parse().unwrap()));
    assert!(Net::parse("fd00::/8").unwrap().contains("fd12::1".parse().unwrap()));
    assert!(Net::parse("10.0.0.0/33").is_none() && Net::parse("nonsense").is_none());
    assert!(Net::parse("10.1.2.3").unwrap().contains("10.1.2.3".parse().unwrap()));
}

/// An app whose state folder sits inside its own read-write folder, as on a host that mounts the home folder.
fn state_inside_app(name: &str) -> TestApp {
    let t = test_app(name);
    let mut s = Settings::from_env();
    s.config_path = t.app.settings.config_path.clone();
    s.state_dir = t.root.join("files/data/state");
    s.trash_parent = s.state_dir.clone();
    s.deny_log = t.root.join("files/data/logs/denied.log");
    TestApp { app: App::new(s), root: t.root }
}

#[tokio::test]
async fn r489_the_apps_own_folders_are_not_reachable() {
    let t = state_inside_app("own");
    let files = t.root.join("files");
    std::fs::write(files.join("data/state/ext-tokens.json"), "{}").unwrap();
    let get = |uri: String| Request::get(uri).header("host", "127.0.0.1").body(Body::empty()).unwrap();
    for uri in [format!("/api/list?path={}/data/state", files.display()),
                format!("/api/read?path={}/data/state/ext-tokens.json", files.display()),
                format!("/api/list?path={}/data/logs", files.display())] {
        assert_eq!(send(&t, get(uri.clone())).await.0, StatusCode::FORBIDDEN, "{uri}");
    }
    let w = post("/api/write", "application/json")
        .body(Body::from(format!(r#"{{"path":"{}/data/state/redact.json","content":"{{\"on\":false}}"}}"#, files.display()))).unwrap();
    assert_eq!(send(&t, w).await.0, StatusCode::FORBIDDEN);
    // The folder around them is still a normal folder.
    assert_eq!(send(&t, get(format!("/api/list?path={}/data", files.display()))).await.0, StatusCode::OK);
}

#[test]
fn r490_sweeper_clears_leftovers_by_age() {
    let t = test_app("sweep");
    let up = t.app.settings.state_dir.join("upload-tmp");
    std::fs::create_dir_all(up.join("unar-x")).unwrap();
    std::fs::write(up.join("upload-1"), "partial").unwrap();
    // Fresh entries survive the hourly pass; everything goes at start-up.
    assert_eq!(crate::sweep::clear_dir(&up, std::time::Duration::from_secs(3600)), 0);
    crate::sweep::sweep(&t.app, std::time::Duration::ZERO);
    assert_eq!(std::fs::read_dir(&up).unwrap().count(), 0);
    assert!(t.app.settings.state_dir.join("sweep-last").exists());
}

#[test]
fn r491_tools_are_killed_past_their_time_or_output_cap() {
    use crate::api::media::run_capture_with;
    use std::time::Instant;
    assert_eq!(run_capture_with("echo", &["hi".into()], &[], None, 5.0, 1024).as_deref(), Some(&b"hi\n"[..]));
    let t = Instant::now();
    assert!(run_capture_with("yes", &[], &[], None, 30.0, 1024 * 1024).is_none(), "endless output is cut at the cap");
    assert!(t.elapsed().as_secs() < 5);
    let t = Instant::now();
    assert!(run_capture_with("sleep", &["30".into()], &[], None, 0.3, 1024).is_none(), "killed at the timeout");
    assert!(t.elapsed().as_secs() < 5);
}

#[test]
fn r492_cached_file_indexes_stay_within_one_walk() {
    let t = test_app("index");
    let files = t.root.join("files");
    for d in ["a", "b", "c"] {
        std::fs::create_dir_all(files.join(d)).unwrap();
        for i in 0..40 {
            std::fs::write(files.join(d).join(format!("f{i}")), "x").unwrap();
        }
    }
    let mut s = Settings::from_env();
    s.config_path = t.app.settings.config_path.clone();
    s.state_dir = t.app.settings.state_dir.clone();
    s.max_walk_entries = 100;
    let app = App::new(s);
    app.with_guard(|g| {
        for d in ["a", "b", "c"] {
            assert_eq!(crate::api::nav::file_index(&app, g, &[files.join(d)]).files.len(), 40);
        }
    });
    assert!(crate::api::nav::cached_entries() <= 100, "{}", crate::api::nav::cached_entries());
}

#[test]
fn r493_decodes_share_one_byte_budget() {
    use crate::api::thumb::Budget;
    use std::time::Duration;
    let b = Budget::new(100);
    let a = b.take(60, Duration::ZERO).unwrap();
    assert!(b.take(60, Duration::from_millis(50)).is_none(), "no room: waits, then gives up");
    drop(a);
    assert!(b.take(60, Duration::ZERO).is_some());
    // A picture over the per-decode cap is refused before any pixel is allocated.
    let mut png = Vec::new();
    image::DynamicImage::new_rgba8(9000, 9000).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    assert!(crate::api::thumb::decode(std::io::Cursor::new(png), Some(64)).is_err(), "324 MB of pixels > 256 MB");
}

#[tokio::test]
async fn r494_idle_connections_are_closed() {
    use axum::serve::Listener;
    use tokio::io::AsyncReadExt;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let mut l = crate::conn::Limited::new(tcp, 1, std::time::Duration::from_millis(300));
    let client = tokio::spawn(async move {
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut b = [0u8; 1];
        let t = std::time::Instant::now();
        let n = c.read(&mut b).await.unwrap_or(0);
        (n, t.elapsed())
    });
    let (mut conn, _) = l.accept().await;
    let mut b = [0u8; 1];
    let err = conn.read(&mut b).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    drop(conn);
    let (n, took) = client.await.unwrap();
    assert_eq!(n, 0);
    assert!(took < std::time::Duration::from_secs(3), "{took:?}");
}

/// Set a file's modification and access time `secs` seconds into the past.
fn age(p: &std::path::Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    let f = std::fs::File::options().append(true).open(p).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(t).set_accessed(t)).unwrap();
}

#[test]
fn r148_caches_are_pruned_by_last_use_then_by_size() {
    let t = test_app("cache");
    let thumbs = t.app.settings.state_dir.join("thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    for (name, days) in [("stale.jpg", 61), ("old.jpg", 3), ("mid.jpg", 2), ("new.jpg", 1)] {
        std::fs::write(thumbs.join(name), vec![0u8; 600 * 1024]).unwrap();
        age(&thumbs.join(name), days * 86400);
    }
    // Unused past 60 days goes; then the least recently used go until 1 MB fits.
    assert_eq!(crate::sweep::prune_cache(&thumbs, 60, 1, std::time::SystemTime::now()), 3);
    let left: Vec<_> = std::fs::read_dir(&thumbs).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["new.jpg"]);
    // Every cache folder the app writes is on the list.
    for kind in ["thumbs", "video-poster", "video-preview", "heic-preview", "odf-preview", "anydoc-preview", "capture-dates"] {
        assert!(crate::sweep::CACHE_LIMITS.iter().any(|(n, _, _)| *n == kind), "{kind}");
    }
}

#[tokio::test]
async fn r148_a_listing_removes_day_old_temp_files() {
    let t = test_app("leftover");
    let files = t.root.join("files");
    for name in [".pcmanfm-old", ".pcmanfm-new", "keep.txt"] {
        std::fs::write(files.join(name), "x").unwrap();
    }
    age(&files.join(".pcmanfm-old"), 2 * 86400);
    age(&files.join("keep.txt"), 2 * 86400);
    let req = Request::get(format!("/api/list?path={}", files.display())).header("host", "127.0.0.1").body(Body::empty()).unwrap();
    let (status, body) = send(&t, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!files.join(".pcmanfm-old").exists() && !body.contains(".pcmanfm-old"));
    assert!(files.join(".pcmanfm-new").exists() && files.join("keep.txt").exists());
}

/// GET /api/version of an app whose `config/features.yml` holds `yml` (None: no file).
async fn version_with(name: &str, yml: Option<&str>) -> serde_json::Value {
    let root = test_app(name).root;
    let front = root.join("front");
    std::fs::create_dir_all(front.join("config")).unwrap();
    if let Some(y) = yml {
        std::fs::write(front.join("config/features.yml"), y).unwrap();
    }
    let mut s = Settings::from_env();
    s.config_path = root.join("folders.json");
    s.state_dir = root.join("state");
    s.trash_parent = root.join("state");
    s.deny_log = root.join("state/denied.log");
    s.frontend_dir = front;
    let t = TestApp { app: App::new(s), root };
    let (st, body) = send(&t, Request::get("/api/version").header("host", "127.0.0.1").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn r454_no_file_means_auto_and_webmacdown_off() {
    let v = version_with("r454-auto", None).await;
    for n in crate::api::pages::FEATURE_NAMES {
        let st = &v["feature_status"][n];
        assert_eq!(st["enabled"], *n != "webmacdown", "{n}");
        assert_eq!(v["features"][n], st["active"], "{n}");
    }
    // Built in, so on with no file and no tools.
    assert_eq!(v["features"]["encrypt"], true);
    assert_eq!(v["features"]["anydoc"], true);
}

#[tokio::test]
async fn r454_a_switch_hides_a_healthy_feature_and_says_why() {
    let v = version_with("r454-off", Some("encrypt: false   # off here\nanydoc: auto\nwebmacdown: true\n")).await;
    let st = &v["feature_status"]["encrypt"];
    assert_eq!((st["healthy"].as_bool(), st["active"].as_bool()), (Some(true), Some(false)));
    assert!(st["reason"].as_str().unwrap().contains("features.yml"));
    assert_eq!(v["features"]["encrypt"], false);
    assert_eq!(v["features"]["anydoc"], true);
    assert_eq!(v["feature_status"]["webmacdown"]["enabled"], true);
}

#[test]
fn r454_the_example_file_names_every_public_feature() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/features.yml.example")).unwrap();
    let mut got: Vec<&str> =
        text.lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_once(':')).map(|(k, _)| k.trim()).collect();
    got.sort();
    let mut want: Vec<&str> = crate::api::pages::FEATURE_NAMES.iter().copied().filter(|n| *n != "webmacdown").collect();
    want.sort();
    assert_eq!(got, want, "R465 keeps webmacdown out of the public example");
}

#[tokio::test]
async fn r502_a_file_sent_in_parts_resumes_and_survives_a_conflict() {
    let t = test_app("parts");
    let files = t.root.join("files");
    let id = "0123456789abcdef0123456789abcdef";
    let part = |id: &str, off: usize, size: u64, path: &std::path::Path, data: &'static str| {
        post(&format!("/api/upload-part?id={id}&offset={off}&size={size}&path={}", path.display()), "application/octet-stream").body(Body::from(data)).unwrap()
    };
    assert_eq!(send(&t, part(id, 0, 6, &files, "abc")).await.0, StatusCode::OK);
    // Sent twice (the answer was lost): refused, with where to go on.
    let (st, b) = send(&t, part(id, 0, 6, &files, "abc")).await;
    assert!(st == StatusCode::CONFLICT && b.contains("\"received\":3"), "{st} {b}");
    let finish = |mode: &str| {
        let f = |k: &str, v: &str| format!("--BB\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n");
        let body = f("path", &files.display().to_string()) + &f("on_conflict", mode) + &f("staged", &format!("{id}:6")) + &f("paths", "a.txt") + "--BB--\r\n";
        post("/api/upload", "multipart/form-data; boundary=BB").body(Body::from(body)).unwrap()
    };
    assert_eq!(send(&t, finish("error")).await.0, StatusCode::BAD_REQUEST, "not complete");
    // A restart keeps the parts, and drops what cannot go on.
    let spool = t.root.join("state/upload-tmp");
    std::fs::write(spool.join("upload-old"), "x").unwrap();
    crate::sweep::sweep(&t.app, std::time::Duration::ZERO);
    assert!(!spool.join("upload-old").exists());
    assert_eq!(send(&t, part(id, 3, 6, &files, "def")).await.0, StatusCode::OK);
    std::fs::write(files.join("a.txt"), "old").unwrap();
    assert_eq!(send(&t, finish("error")).await.0, StatusCode::CONFLICT);
    assert_eq!(send(&t, finish("rename")).await.0, StatusCode::OK, "the parts outlive the conflict");
    assert_eq!(std::fs::read_to_string(files.join("a (2).txt")).unwrap(), "abcdef");
    assert_eq!(std::fs::read_dir(&spool).unwrap().count(), 0);
    assert_eq!(send(&t, finish("error")).await.0, StatusCode::GONE);
    // Refusals: a bad id, a folder outside the allowlist, over the limit, past the end, no such upload.
    assert_eq!(send(&t, part("../x", 0, 6, &files, "abc")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&t, part(id, 0, 6, std::path::Path::new("/etc"), "abc")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&t, part(id, 0, u64::MAX, &files, "abc")).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(send(&t, part(id, 0, 2, &files, "abc")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&t, part(id, 9, 99, &files, "abc")).await.0, StatusCode::GONE);
}
