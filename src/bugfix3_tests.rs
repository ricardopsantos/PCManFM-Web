//! Tests for the third round of fixes (2026-11-27): archives that fail loudly, walks that hold few descriptors,
//! searches that stop reading binaries early, and a token file never readable by others.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;

use axum::body::Body;
use axum::http::{Request, StatusCode};

use crate::review_tests::{send, test_app};

fn get(uri: &str) -> Request<Body> {
    let addr: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
    Request::get(uri).header("host", "127.0.0.1").extension(axum::extract::ConnectInfo(addr)).body(Body::empty()).unwrap()
}

fn q(s: &str) -> String {
    crate::api::text::quote(s)
}

async fn zip_bytes(t: &crate::review_tests::TestApp, path: &std::path::Path) -> (StatusCode, Vec<u8>) {
    use tower::ServiceExt;
    let r = crate::app::router(t.app.clone()).oneshot(get(&format!("/api/zip?paths={}", q(&path.to_string_lossy())))).await.unwrap();
    let status = r.status();
    (status, axum::body::to_bytes(r.into_body(), usize::MAX).await.map(|b| b.to_vec()).unwrap_or_default())
}

fn zip_names(bytes: &[u8]) -> Vec<String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).expect("a whole zip");
    let mut names: Vec<String> = (0..z.len()).map(|i| z.by_index(i).unwrap().name().unwrap().to_string()).collect();
    names.sort();
    names
}

#[test]
fn junk_names_match_without_regard_to_ascii_case() {
    use crate::api::junk::is_junk_name;
    assert!(is_junk_name(".DS_Store", false));
    assert!(is_junk_name("THUMBS.DB", false));
    assert!(is_junk_name("__MACOSX", true));
    assert!(is_junk_name("._photo.jpg", false));
    assert!(!is_junk_name("._folder", true));
    assert!(!is_junk_name("__MACOSX", false));
    assert!(!is_junk_name("notes.txt", false));
}

#[test]
fn tree_bytes_sums_a_wide_tree_whole() {
    let t = test_app("b3-treebytes");
    let top = t.root.join("files/wide");
    for i in 0..400 {
        let d = top.join(format!("d{i}/inner"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("f"), b"12345").unwrap();
    }
    let dir = rustix::fs::open(t.root.join("files"), rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY, rustix::fs::Mode::empty()).unwrap();
    assert_eq!(crate::fsops::tree_bytes(std::os::fd::AsFd::as_fd(&dir), std::ffi::OsStr::new("wide"), 30.0), 400 * 5);
}

#[tokio::test]
async fn cleanup_finds_junk_deep_in_a_wide_tree() {
    let t = test_app("b3-junk");
    let top = t.root.join("files");
    for i in 0..300 {
        std::fs::create_dir_all(top.join(format!("a{i}/b"))).unwrap();
    }
    std::fs::write(top.join("a7/b/.DS_Store"), b"x").unwrap();
    std::fs::create_dir_all(top.join("a250/b/__MACOSX")).unwrap();
    std::fs::write(top.join("a250/b/__MACOSX/._f"), b"abc").unwrap();
    let body = format!(r#"{{"path":"{}"}}"#, top.display());
    let (st, out) = send(&t, crate::review_tests::post("/api/cleanup-junk", "application/json").body(Body::from(body)).unwrap()).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["count"], 2, "{out}");
    assert_eq!(v["bytes"], 4, "{out}");
}

#[test]
fn top_names_still_number_clashing_files_before_the_extension() {
    let t = test_app("b3-top");
    let (a, b) = (t.root.join("files/a"), t.root.join("files/b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("x.txt"), b"1").unwrap();
    std::fs::write(b.join("x.txt"), b"2").unwrap();
    std::fs::create_dir_all(a.join("d.e")).unwrap();
    std::fs::create_dir_all(b.join("d.e")).unwrap();
    let names = crate::api::zipping::top_names(&[a.join("x.txt"), b.join("x.txt"), a.join("d.e"), b.join("d.e")]);
    assert_eq!(names, ["x.txt", "x (2).txt", "d.e", "d.e (2)"]);
}

#[tokio::test]
async fn a_zipped_folder_holds_every_file_and_empty_folder() {
    let t = test_app("b3-zip");
    let src = t.root.join("files/pack");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    std::fs::create_dir_all(src.join("empty")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/deep/b.txt"), b"beta").unwrap();
    let (st, bytes) = zip_bytes(&t, &src).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(zip_names(&bytes), ["pack/a.txt", "pack/empty/", "pack/sub/deep/b.txt"]);
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut s = String::new();
    z.by_name("pack/sub/deep/b.txt").unwrap().read_to_string(&mut s).unwrap();
    assert_eq!(s, "beta");
}

#[tokio::test]
async fn an_unreadable_file_is_left_out_up_front_and_the_zip_stays_whole() {
    let t = test_app("b3-zip-unreadable");
    let src = t.root.join("files/pack");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("ok.txt"), b"fine").unwrap();
    std::fs::write(src.join("locked.txt"), b"no").unwrap();
    std::fs::set_permissions(src.join("locked.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(src.join("locked.txt")).is_ok() {
        return; // running as root: nothing is unreadable
    }
    let (st, bytes) = zip_bytes(&t, &src).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(zip_names(&bytes), ["pack/ok.txt"]);
}

#[tokio::test]
async fn content_search_reads_past_the_first_8k_of_text_but_skips_binaries() {
    let t = test_app("b3-find");
    let dir = t.root.join("files");
    let mut text = "filler line\n".repeat(1000).into_bytes();
    text.extend_from_slice(b"needle-zq9 here\n");
    std::fs::write(dir.join("long.txt"), &text).unwrap();
    let mut bin = vec![0u8; 100];
    bin.extend_from_slice(b"needle-zq9");
    std::fs::write(dir.join("blob.bin"), &bin).unwrap();
    let (st, out) = send(&t, get(&format!("/api/find?path={}&t=needle-zq9", q(&dir.to_string_lossy())))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let names: Vec<&str> = v["matches"].as_array().unwrap().iter().filter_map(|m| m["name"].as_str()).collect();
    assert_eq!(names, ["long.txt"], "{out}");
    assert_eq!(v["matches"][0]["line"], 1001, "{out}");
}

#[test]
fn the_token_file_is_private_from_its_first_byte() {
    let t = test_app("b3-tokens");
    std::fs::create_dir_all(&t.app.settings.state_dir).unwrap();
    let mut m = serde_json::Map::new();
    m.insert("abc".into(), serde_json::json!({"x": 1}));
    crate::api::ext::store(&t.app, &m).unwrap();
    let p = t.app.settings.state_dir.join("ext-tokens.json");
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(std::fs::read_to_string(&p).unwrap().contains("abc"));
}

#[tokio::test]
async fn clearing_a_cache_removes_files_and_leaves_links_alone() {
    let t = test_app("b3-cache");
    let thumbs = t.app.settings.state_dir.join("thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::write(thumbs.join("one.jpg"), b"x").unwrap();
    std::fs::write(t.root.join("files/keep.txt"), b"keep").unwrap();
    std::os::unix::fs::symlink(t.root.join("files/keep.txt"), thumbs.join("link")).unwrap();
    let req = Request::delete("/api/thumb-cache").header("host", "127.0.0.1").header("content-type", "application/json").body(Body::empty()).unwrap();
    let (st, out) = send(&t, req).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["cleared"], 1, "{out}");
    assert!(t.root.join("files/keep.txt").exists());
}
