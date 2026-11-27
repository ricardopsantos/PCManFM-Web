//! Tests for the second 2026-11-27 bug sweep.

use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};

use crate::review_tests::{post, send, test_app, TestApp};

fn get(uri: &str) -> Request<Body> {
    let addr: std::net::SocketAddr = "127.0.0.1:5555".parse().unwrap();
    Request::get(uri).header("host", "127.0.0.1").extension(axum::extract::ConnectInfo(addr)).body(Body::empty()).unwrap()
}

fn enc(p: &std::path::Path) -> String {
    percent_encoding::utf8_percent_encode(&p.to_string_lossy(), percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|_| panic!("not JSON: {body}"))
}

#[test]
fn file_times_before_1970_and_odd_nanoseconds() {
    use crate::api::files::system_time;
    assert_eq!(system_time(0, 0), UNIX_EPOCH);
    assert_eq!(system_time(10, 5), UNIX_EPOCH + Duration::new(10, 5));
    assert_eq!(system_time(-86400, 0), UNIX_EPOCH - Duration::from_secs(86400));
    assert_eq!(system_time(-1, 500_000_000), UNIX_EPOCH - Duration::from_millis(500));
    assert_eq!(system_time(1, 2_000_000_000), UNIX_EPOCH + Duration::new(1, 999_999_999));
    let _ = system_time(i64::MIN, 0); // no panic
    let _ = system_time(i64::MAX, 0);
}

#[tokio::test]
async fn a_file_dated_before_1970_downloads() {
    let t = test_app("old");
    let f = t.root.join("files/old.txt");
    std::fs::write(&f, "from the past").unwrap();
    std::fs::File::options().write(true).open(&f).unwrap().set_modified(UNIX_EPOCH - Duration::from_secs(86400 * 400)).unwrap();
    let (status, body) = send(&t, get(&format!("/api/raw?path={}", enc(&f)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, "from the past");
}

#[tokio::test]
async fn a_folder_named_like_a_live_photo_video_is_listed() {
    let t = test_app("livedir");
    let files = t.root.join("files");
    std::fs::write(files.join("IMG_1.jpg"), "jpg").unwrap();
    std::fs::create_dir(files.join("IMG_1.mov")).unwrap();
    std::fs::write(files.join("IMG_2.jpg"), "jpg").unwrap();
    std::fs::write(files.join("IMG_2.mov"), "mov").unwrap();
    let (status, body) = send(&t, get(&format!("/api/list?path={}", enc(&files)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<String> = json(&body).as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect();
    assert!(names.contains(&"IMG_1.mov".to_string()), "{names:?}");
    // a real Live Photo still pairs
    assert!(!names.contains(&"IMG_2.mov".to_string()), "{names:?}");
}

#[tokio::test]
async fn a_missing_bookmark_that_is_also_pinned_is_named_once() {
    let t = test_app("marks");
    let gone = t.root.join("files/gone.txt").to_string_lossy().into_owned();
    let list = serde_json::json!([gone]).to_string();
    std::fs::write(t.app.settings.state_dir.join("favorites.json"), &list).unwrap();
    std::fs::write(t.app.settings.state_dir.join("pinned-files.json"), &list).unwrap();
    let (status, body) = send(&t, get("/api/bookmarks-missing")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&body), serde_json::json!([gone]));
}

#[test]
fn state_files_are_written_whole_without_leftovers() {
    let t = test_app("statew");
    crate::api::state::write_state_file(&t.app, "favorites.json", "[1]").unwrap();
    crate::api::state::write_state_file(&t.app, "favorites.json", "[2]").unwrap();
    let dir = &t.app.settings.state_dir;
    assert_eq!(std::fs::read_to_string(dir.join("favorites.json")).unwrap(), "[2]");
    let stray: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().starts_with('.')).collect();
    assert!(stray.is_empty(), "{stray:?}");
}

#[tokio::test]
async fn read_of_a_small_file_and_its_tail() {
    let t = test_app("read");
    let f = t.root.join("files/a.txt");
    std::fs::write(&f, "line one\nline two\n").unwrap();
    let (status, body) = send(&t, get(&format!("/api/read?path={}", enc(&f)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["content"], "line one\nline two\n");
    assert_eq!(v["truncated"], false);
    let (_, body) = send(&t, get(&format!("/api/read?path={}&tail=1&max=9", enc(&f)))).await;
    let v = json(&body);
    assert_eq!(v["content"], "line two\n");
    assert_eq!(v["start"], 9);
    // past the end: empty, not an error
    let (status, body) = send(&t, get(&format!("/api/read?path={}&start=1000", enc(&f)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["content"], "");
}

#[tokio::test]
async fn usage_children_biggest_first_then_by_name() {
    let t = test_app("usage");
    let files = t.root.join("files");
    std::fs::write(files.join("b.bin"), vec![0u8; 10]).unwrap();
    std::fs::write(files.join("A.bin"), vec![0u8; 10]).unwrap();
    std::fs::create_dir(files.join("big")).unwrap();
    std::fs::write(files.join("big/x"), vec![0u8; 100]).unwrap();
    let (status, body) = send(&t, get(&format!("/api/usage?children=1&path={}", enc(&files)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<String> = json(&body)["children"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["big", "A.bin", "b.bin"]);
}

fn tar_with(path: &std::path::Path, members: &[&str]) {
    let mut b = tar::Builder::new(std::fs::File::create(path).unwrap());
    for m in members {
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, m, &b"x"[..]).unwrap();
    }
    b.finish().unwrap();
}

async fn extract(t: &TestApp, archive: &std::path::Path) -> (StatusCode, String) {
    let body = serde_json::json!({"path": archive, "dest": t.root.join("files/out")}).to_string();
    std::fs::create_dir_all(t.root.join("files/out")).unwrap();
    send(t, post("/api/extract", "application/json").body(Body::from(body)).unwrap()).await
}

#[tokio::test]
async fn an_archive_with_a_path_twice_is_refused_before_writing() {
    let t = test_app("dupe");
    let a = t.root.join("files/d.tar");
    tar_with(&a, &["first.txt", "same.txt", "same.txt"]);
    let (status, body) = extract(&t, &a).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(std::fs::read_dir(t.root.join("files/out")).unwrap().count(), 0, "nothing written");
}

#[tokio::test]
async fn an_archive_with_a_file_that_is_also_a_folder_is_refused() {
    let t = test_app("fileisdir");
    let a = t.root.join("files/f.tar");
    tar_with(&a, &["a", "a/b"]);
    let (status, body) = extract(&t, &a).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(std::fs::read_dir(t.root.join("files/out")).unwrap().count(), 0);
    // a plain archive still extracts
    let ok = t.root.join("files/ok.tar");
    tar_with(&ok, &["a/b", "a/c", "d"]);
    let (status, body) = extract(&t, &ok).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(t.root.join("files/out/a/c").is_file());
}

fn gif(transparent: bool) -> Vec<u8> {
    let mut img = image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 10, 10, 255]));
    if transparent {
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
    }
    let mut out = Vec::new();
    image::codecs::gif::GifEncoder::new(&mut out).encode_frame(image::Frame::new(img)).unwrap();
    out
}

#[test]
fn a_gif_has_alpha_only_when_it_is_transparent() {
    use crate::api::thumb::decode;
    let (img, _) = decode(std::io::Cursor::new(gif(false)), None).unwrap();
    assert!(!img.color().has_alpha());
    let (img, _) = decode(std::io::Cursor::new(gif(true)), None).unwrap();
    assert!(img.color().has_alpha());
}

#[test]
fn thumbnails_encode_to_readable_files() {
    let d = std::env::temp_dir().join(format!("pcm-bf2-enc-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3])));
    assert_eq!(crate::api::thumb::encode(&img, None, &d.join("t.jpg"), 82, true), Ok("jpg"));
    assert_eq!(image::open(d.join("t.jpg")).unwrap().width(), 8);
    let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 4])));
    assert_eq!(crate::api::thumb::encode(&img, None, &d.join("t.png"), 82, true), Ok("png"));
    assert_eq!(image::open(d.join("t.png")).unwrap().height(), 8);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pixel_room_is_refused_past_one_picture_s_limit() {
    use crate::api::thumb::reserve_pixels;
    assert!(reserve_pixels(14 * 1024 * 1024 * 1024).is_none());
    assert!(reserve_pixels(1024).is_some());
}

#[test]
fn media_hex_has_the_length_asked() {
    for n in [1, 5, 32] {
        let h = crate::api::media::hex(n);
        assert_eq!(h.len(), n);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    assert_ne!(crate::api::media::hex(32), crate::api::media::hex(32));
}

#[test]
fn sweep_removes_stale_lock_files_nobody_holds() {
    let t = test_app("locks2");
    let locks = t.app.settings.state_dir.join("locks");
    std::fs::create_dir_all(&locks).unwrap();
    let old = SystemTime::now() - Duration::from_secs(3 * 86400);
    for n in ["stale.lock", "held.lock", "fresh.lock", "other.txt"] {
        std::fs::write(locks.join(n), "").unwrap();
        if n != "fresh.lock" {
            std::fs::File::options().write(true).open(locks.join(n)).unwrap().set_modified(old).unwrap();
        }
    }
    let held = std::fs::File::open(locks.join("held.lock")).unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let n = crate::sweep::clear_unheld_locks(&locks, Duration::from_secs(86400));
    assert_eq!(n, 1);
    assert!(!locks.join("stale.lock").exists());
    for kept in ["held.lock", "fresh.lock", "other.txt"] {
        assert!(locks.join(kept).exists(), "{kept}");
    }
}

#[test]
fn network_entries_parse_strictly() {
    use crate::security::guards::Net;
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    assert!(Net::parse("10.0.0.0/abc").is_none());
    assert!(Net::parse("10.0.0.0/").is_none());
    assert!(Net::parse("10.0.0.0/33").is_none());
    assert!(Net::parse("10.0.0.0/8").unwrap().contains(ip("10.9.9.9")));
    assert!(!Net::parse("10.0.0.0/8").unwrap().contains(ip("11.0.0.1")));
    assert!(Net::parse("10.1.2.3").unwrap().contains(ip("10.1.2.3")));
    let mapped = Net::parse("::ffff:10.0.0.0/104").unwrap();
    assert!(mapped.contains(ip("10.1.2.3")));
    assert!(mapped.contains(ip("::ffff:10.1.2.3")));
    assert!(!mapped.contains(ip("11.1.2.3")));
    assert!(Net::parse("fd00::/8").unwrap().contains(ip("fd12::1")));
}
