//! Tests for the 2026-11-27 bug sweep: one or more per fix, named after what they guard.

use std::ffi::OsStr;
use std::os::fd::AsFd;

use axum::body::Body;
use axum::http::{Request, StatusCode};

use crate::fsops;
use crate::review_tests::{post, send, test_app};

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pcm-bugfix-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).header("host", "127.0.0.1").body(Body::empty()).unwrap()
}

#[test]
fn random_hex_has_the_length_asked_and_does_not_repeat() {
    let a = fsops::random_hex(6);
    assert_eq!(a.len(), 12);
    assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
    let names: std::collections::HashSet<_> = (0..500).map(|_| fsops::temp_name("t-")).collect();
    assert_eq!(names.len(), 500);
}

#[test]
fn atomic_create_never_replaces_and_leaves_no_temp_file() {
    let d = tmp("create");
    std::fs::write(d.join("taken"), "theirs").unwrap();
    let root = fsops::open_own_dir(&d).unwrap();
    let e = fsops::atomic_create(root.as_fd(), OsStr::new("taken"), b"mine", 0o644).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(d.join("taken")).unwrap(), "theirs");
    fsops::atomic_create(root.as_fd(), OsStr::new("new"), b"mine", 0o644).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("new")).unwrap(), "mine");
    // atomic_write still replaces
    fsops::atomic_write(root.as_fd(), OsStr::new("taken"), b"over", 0o600).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("taken")).unwrap(), "over");
    let mut left = fsops::names(&root).unwrap();
    left.sort();
    assert_eq!(left, ["new", "taken"]);
}

#[test]
fn sparse_copy_with_trailing_hole_and_no_data() {
    let d = tmp("sparse");
    // all hole: SEEK_DATA finds nothing, the copy is still the full size
    std::fs::File::create(d.join("empty")).unwrap().set_len(8 << 20).unwrap();
    // data first, then a long hole
    let f = std::fs::File::create(d.join("head")).unwrap();
    use std::os::unix::fs::FileExt;
    f.write_at(b"start", 0).unwrap();
    f.set_len(16 << 20).unwrap();
    drop(f);
    let dir = fsops::open_own_dir(&d).unwrap();
    for (a, b) in [("empty", "empty2"), ("head", "head2")] {
        let mut opts = fsops::CopyOptions { skip: &|_, _| false, left_out: 0 };
        fsops::copy_item(dir.as_fd(), OsStr::new(a), &d.join(a), dir.as_fd(), OsStr::new(b), &mut opts).unwrap();
        assert_eq!(std::fs::read(d.join(a)).unwrap(), std::fs::read(d.join(b)).unwrap(), "{a}");
    }
}

#[test]
fn trash_backup_copy_leaves_only_meta_and_item() {
    let t = test_app("keep");
    let files = t.root.join("files");
    std::fs::write(files.join("photo.jpg"), b"pixels").unwrap();
    let dir = fsops::open_own_dir(&files).unwrap();
    let tid = crate::api::trash::keep_in_trash(&t.app, dir.as_fd(), OsStr::new("photo.jpg"), &files.join("photo.jpg")).unwrap();
    let slot = crate::api::trash::trash_root(&t.app).join(&tid);
    let mut names: Vec<String> = std::fs::read_dir(&slot).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["item", "meta.json"]);
    assert_eq!(std::fs::read(slot.join("item")).unwrap(), b"pixels");
    assert!(files.join("photo.jpg").exists(), "the original stays");
}

#[test]
fn prune_expired_counts_what_it_removed() {
    let t = test_app("prune");
    let files = t.root.join("files");
    std::fs::write(files.join("old.txt"), "x").unwrap();
    let dir = fsops::open_own_dir(&files).unwrap();
    let tid = crate::api::trash::move_to_trash(&t.app, dir.as_fd(), OsStr::new("old.txt"), &files.join("old.txt"), false).unwrap();
    assert_eq!(crate::api::trash::prune_expired(&t.app), 0);
    let meta = crate::api::trash::trash_root(&t.app).join(&tid).join("meta.json");
    let text = std::fs::read_to_string(&meta).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["deleted_at"] = serde_json::json!(1.0);
    std::fs::write(&meta, v.to_string()).unwrap();
    assert_eq!(crate::api::trash::prune_expired(&t.app), 1);
    assert!(crate::api::trash::trash_items(&t.app, false).is_empty());
}

#[test]
fn sweep_clears_stale_search_markers_only() {
    let t = test_app("sweep");
    let dir = t.app.settings.state_dir.join("search-latest");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("aaaaaaaa"), "3").unwrap();
    std::fs::write(dir.join("bbbbbbbb"), "4").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86400);
    std::fs::File::options().write(true).open(dir.join("aaaaaaaa")).unwrap().set_modified(old).unwrap();
    crate::sweep::sweep(&t.app, std::time::Duration::from_secs(24 * 3600));
    assert!(!dir.join("aaaaaaaa").exists());
    assert!(dir.join("bbbbbbbb").exists());
}

#[test]
fn guess_type_ignores_case_of_suffix_and_encoding() {
    use crate::api::files::guess_type;
    assert_eq!(guess_type("a.TXT").as_deref(), Some("text/plain"));
    assert_eq!(guess_type("a.txt").as_deref(), Some("text/plain"));
    assert_eq!(guess_type("a.TGZ"), guess_type("a.tar"));
    assert_eq!(guess_type("noext"), None);
}

fn zip_with(path: &std::path::Path, members: &[(&str, &str)]) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (n, body) in members {
        z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut z, body.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}

#[test]
fn document_text_reads_every_slide() {
    let d = tmp("doc");
    let p = d.join("deck.pptx");
    zip_with(&p, &[("ppt/slides/slide1.xml", "<a:p>first</a:p>"), ("ppt/slides/slide2.xml", "<a:p>second &amp; last</a:p>")]);
    let fd: std::os::fd::OwnedFd = std::fs::File::open(&p).unwrap().into();
    let text = crate::api::find::document_text(fd, ".pptx").unwrap();
    assert!(text.contains("first") && text.contains("second & last"), "{text}");
}

#[test]
fn document_text_without_its_part_is_empty_not_unreadable() {
    let d = tmp("doc2");
    let p = d.join("x.docx");
    zip_with(&p, &[("other.xml", "<w:p>x</w:p>")]);
    let fd: std::os::fd::OwnedFd = std::fs::File::open(&p).unwrap().into();
    assert_eq!(crate::api::find::document_text(fd, ".docx").as_deref(), Some(""));
}

#[test]
fn page_text_notices_an_edit() {
    let d = tmp("page");
    let f = d.join("index.html");
    std::fs::write(&f, "<p>one</p>").unwrap();
    assert_eq!(crate::api::pages::page_text(&f).unwrap(), "<p>one</p>");
    assert_eq!(crate::api::pages::page_text(&f).unwrap(), "<p>one</p>");
    std::fs::write(&f, "<p>two, longer</p>").unwrap();
    assert_eq!(crate::api::pages::page_text(&f).unwrap(), "<p>two, longer</p>");
    std::fs::remove_file(&f).unwrap();
    assert!(crate::api::pages::page_text(&f).is_err());
}

#[tokio::test]
async fn capture_window_accepts_unpadded_days() {
    let t = test_app("capture");
    // "2025-6-1" sorted after "2025-12-01" as text, so this was refused as "to is before from".
    let (status, body) = send(&t, get("/api/by-date?field=capture&from=2025-6-1&to=2025-12-01")).await;
    assert_ne!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = send(&t, get("/api/by-date?field=capture&from=2025-12-01&to=2025-6-1")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_folder_listed_twice_is_searched_once() {
    let first = test_app("twice");
    let files = first.root.join("files");
    std::fs::write(files.join("note.txt"), "x").unwrap();
    let entry = format!(r#"{{"path":"{}","read":true,"write":true,"delete":true}}"#, files.display());
    let cfg = first.root.join("folders-twice.json");
    std::fs::write(&cfg, format!("[{entry},{entry}]")).unwrap();
    let mut s = crate::config::Settings::from_env();
    s.config_path = cfg;
    s.state_dir = first.root.join("state");
    s.trash_parent = first.root.join("state");
    s.deny_log = first.root.join("state/denied.log");
    let t = crate::review_tests::TestApp { app: crate::app::App::new(s), root: first.root.clone() };
    let (status, body) = send(&t, get("/api/recent?hours=1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["matched"], 1, "{body}");
}

#[tokio::test]
async fn file_index_build_locks_do_not_pile_up() {
    let t = test_app("locks");
    for i in 0..6 {
        let sub = t.root.join("files").join(format!("d{i}"));
        std::fs::create_dir_all(&sub).unwrap();
        let (status, _) = send(&t, get(&format!("/api/recent?path={}", sub.display()))).await;
        assert_eq!(status, StatusCode::OK);
    }
    // other tests may be building at this moment; six builds of our own must not have left six locks
    assert!(crate::api::nav::build_locks() < 6, "{}", crate::api::nav::build_locks());
}

#[tokio::test]
async fn write_create_refuses_a_taken_name() {
    let t = test_app("wcreate");
    let f = t.root.join("files/a.txt");
    std::fs::write(&f, "keep").unwrap();
    let body = serde_json::json!({"path": f, "content": "new", "create": true}).to_string();
    let (status, _) = send(&t, post("/api/write", "application/json").body(Body::from(body)).unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "keep");
    let g = t.root.join("files/b.txt");
    let body = serde_json::json!({"path": g, "content": "new", "create": true}).to_string();
    let (status, body) = send(&t, post("/api/write", "application/json").body(Body::from(body)).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(std::fs::read_to_string(&g).unwrap(), "new");
}
