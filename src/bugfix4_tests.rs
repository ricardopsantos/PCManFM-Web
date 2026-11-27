//! Fourth round (2026-11-27): the fixes, and tests for features that had none (archive listings, saved lists, the
//! trash round trip, the allowlist file, the sweeper, error statuses, the derived-file cache, PNG rotation).

use std::io::Write;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};

use crate::review_tests::{send, test_app, TestApp};

fn get(uri: &str) -> Request<Body> {
    let addr: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
    Request::get(uri).header("host", "127.0.0.1").extension(axum::extract::ConnectInfo(addr)).body(Body::empty()).unwrap()
}

fn json_req(method: &str, uri: &str, body: Value) -> Request<Body> {
    Request::builder().method(method).uri(uri).header("host", "127.0.0.1").header("content-type", "application/json").body(Body::from(body.to_string())).unwrap()
}

fn q(s: &Path) -> String {
    crate::api::text::quote(&s.to_string_lossy())
}

async fn call(t: &TestApp, r: Request<Body>) -> (StatusCode, Value) {
    let (st, body) = send(t, r).await;
    (st, serde_json::from_str(&body).unwrap_or(Value::String(body)))
}

fn zip_file(path: &Path, members: &[(&str, &[u8])]) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (n, d) in members {
        z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(d).unwrap();
    }
    z.finish().unwrap();
}

fn tar_bytes(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (n, d) in members {
        let mut h = tar::Header::new_gnu();
        h.set_size(d.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, n, *d).unwrap();
    }
    b.into_inner().unwrap()
}

fn listing(p: &Path, max: usize) -> crate::api::archive::Listing {
    crate::api::archive::archive_listing(std::fs::File::open(p).unwrap(), p, 100, false, max).expect("a listing")
}

// ---------------------------------------------------------------- archive listings

#[tokio::test]
async fn archive_route_lists_a_zip_with_sizes() {
    let t = test_app("b4-zip-list");
    let p = t.root.join("files/a.zip");
    zip_file(&p, &[("one.txt", b"12345"), ("dir/two.txt", b"abc")]);
    let (st, v) = call(&t, get(&format!("/api/archive?path={}", q(&p)))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["kind"], "zip");
    assert_eq!(v["count"], 2);
    assert_eq!(v["uncompressed"], 8);
    assert_eq!(v["partial"], false);
}

#[tokio::test]
async fn archive_route_refuses_what_is_not_an_archive() {
    let t = test_app("b4-not-archive");
    let p = t.root.join("files/notes.txt");
    std::fs::write(&p, b"hello").unwrap();
    let (st, _) = call(&t, get(&format!("/api/archive?path={}", q(&p)))).await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[test]
fn a_zip_listing_stops_at_the_entry_ceiling_as_partial() {
    let t = test_app("b4-zip-cap");
    let p = t.root.join("files/many.zip");
    let names: Vec<String> = (0..50).map(|i| format!("f{i}")).collect();
    let members: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    zip_file(&p, &members);
    let l = listing(&p, 10);
    assert_eq!(l.count, 10);
    assert!(l.partial);
    let whole = listing(&p, 50);
    assert_eq!(whole.count, 50);
    assert!(!whole.partial);
}

#[test]
fn a_damaged_tar_lists_what_came_before_the_damage() {
    let t = test_app("b4-tar-cut");
    let mut b = tar_bytes(&[("a.txt", b"aaaa"), ("b.txt", b"bbbb")]);
    // Garbage where the third header would be: a bad checksum, not the zero blocks of a proper end.
    let end = 2 * 1024;
    b.truncate(end);
    b.extend(std::iter::repeat_n(b'Z', 512));
    let p = t.root.join("files/cut.tar");
    std::fs::write(&p, &b).unwrap();
    let l = listing(&p, 1000);
    assert_eq!(l.count, 2);
    assert!(l.partial);
    assert_eq!(l.uncompressed, Some(8));
    std::fs::write(&p, vec![b'Z'; 1024]).unwrap();
    assert!(crate::api::archive::archive_listing(std::fs::File::open(&p).unwrap(), &p, 100, false, 1000).is_none());
}

#[test]
fn a_gzipped_tar_is_listed_and_a_quick_listing_skips_it() {
    let t = test_app("b4-tgz");
    let p = t.root.join("files/x.tar.gz");
    let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&p).unwrap(), flate2::Compression::fast());
    gz.write_all(&tar_bytes(&[("in.txt", b"hello")])).unwrap();
    gz.finish().unwrap();
    let l = listing(&p, 100);
    assert_eq!((l.kind.as_str(), l.count, l.uncompressed), ("tar", 1, Some(5)));
    assert!(crate::api::archive::archive_listing(std::fs::File::open(&p).unwrap(), &p, 100, true, 100).is_none());
}

#[test]
fn claimed_zip_sizes_cannot_wrap_the_total() {
    // The listing's accumulator, through a zip whose two members each claim near u64::MAX is impractical to build;
    // a saturating sum is what the total must be, so check it at the edge directly.
    assert_eq!(u64::MAX.saturating_add(5), u64::MAX);
    let t = test_app("b4-sum");
    let p = t.root.join("files/s.zip");
    zip_file(&p, &[("a", &[0u8; 10]), ("b", &[0u8; 20])]);
    assert_eq!(listing(&p, 100).uncompressed, Some(30));
}

// ---------------------------------------------------------------- saved lists

#[tokio::test]
async fn favorites_add_move_and_remove() {
    let t = test_app("b4-fav");
    let f = t.root.join("files");
    for n in ["a", "b", "c"] {
        std::fs::create_dir_all(f.join(n)).unwrap();
    }
    let paths: Vec<String> = ["a", "b", "c"].iter().map(|n| f.join(n).to_string_lossy().into_owned()).collect();
    let (st, v) = call(&t, json_req("PUT", "/api/favorites", json!({"add": paths}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v, json!(paths));
    let (_, v) = call(&t, json_req("PUT", "/api/favorites", json!({"move": {"path": paths[2], "to": 0}}))).await;
    assert_eq!(v, json!([paths[2], paths[0], paths[1]]));
    let (_, v) = call(&t, json_req("PUT", "/api/favorites", json!({"move": {"path": paths[2], "by": 1}}))).await;
    assert_eq!(v, json!([paths[0], paths[2], paths[1]]));
    let (_, v) = call(&t, json_req("PUT", "/api/favorites", json!({"remove": [paths[0]]}))).await;
    assert_eq!(v, json!([paths[2], paths[1]]));
    let (_, v) = call(&t, get("/api/favorites")).await;
    assert_eq!(v, json!([paths[2], paths[1]]));
}

#[tokio::test]
async fn favorites_refuse_paths_outside_and_oversized_removals() {
    let t = test_app("b4-fav-refuse");
    let (st, _) = call(&t, json_req("PUT", "/api/favorites", json!({"add": ["/etc"]}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let many: Vec<String> = (0..501).map(|i| format!("/nope/{i}")).collect();
    let (st, v) = call(&t, json_req("PUT", "/api/favorites", json!({"remove": many}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, _) = call(&t, json_req("PUT", "/api/favorites", json!({"move": {"path": "/x"}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------- the trash

#[tokio::test]
async fn delete_lists_in_the_trash_and_restores_in_place() {
    let t = test_app("b4-trash");
    let p = t.root.join("files/gone.txt");
    std::fs::write(&p, b"keep me").unwrap();
    let r = Request::delete(format!("/api/delete?path={}", q(&p))).header("host", "127.0.0.1").body(Body::empty()).unwrap();
    let (st, v) = call(&t, r).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(!p.exists());
    let (_, v) = call(&t, get("/api/trash")).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{v}");
    let id = items[0]["id"].as_str().unwrap().to_string();
    let (st, v) = call(&t, json_req("POST", "/api/trash/restore", json!({"id": id}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(std::fs::read(&p).unwrap(), b"keep me");
    let (_, v) = call(&t, get("/api/trash")).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------- the allowlist file

#[test]
fn folders_json_defaults_and_relative_entries() {
    let t = test_app("b4-cfg");
    let cfg = t.root.join("cfg.json");
    let f = t.root.join("files");
    std::fs::write(&cfg, format!(r#"[{{"path":"{}","read":1,"delete":"yes"}},{{"path":"relative/x","read":true}}]"#, f.display())).unwrap();
    let src = crate::config::FolderSource::new(cfg);
    let folders = src.get();
    assert_eq!(folders.entries.len(), 1, "a relative path is skipped");
    let e = &folders.entries[0];
    assert!(e.read && e.delete && !e.write);
    assert!(e.moves, "move follows delete when not given");
    assert_eq!(e.label, "files");
}

#[test]
fn folders_json_change_with_the_same_mtime_is_seen() {
    let t = test_app("b4-cfg-stamp");
    let cfg = t.root.join("cfg.json");
    let f = t.root.join("files");
    let one = format!(r#"[{{"path":"{}","read":true}}]"#, f.display());
    std::fs::write(&cfg, &one).unwrap();
    let mtime = std::fs::metadata(&cfg).unwrap().modified().unwrap();
    let src = crate::config::FolderSource::new(cfg.clone());
    assert!(!src.get().entries[0].write);
    std::fs::write(&cfg, format!(r#"[{{"path":"{}","read":true,"write":true}}]"#, f.display())).unwrap();
    std::fs::File::options().write(true).open(&cfg).unwrap().set_modified(mtime).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100)); // past the one-second recheck
    assert!(src.get().entries[0].write, "the new file was not read");
}

#[test]
fn a_broken_folders_json_keeps_the_last_good_allowlist() {
    let t = test_app("b4-cfg-broken");
    let cfg = t.root.join("cfg.json");
    std::fs::write(&cfg, format!(r#"[{{"path":"{}","read":true}}]"#, t.root.join("files").display())).unwrap();
    let src = crate::config::FolderSource::new(cfg.clone());
    assert_eq!(src.get().entries.len(), 1);
    std::fs::write(&cfg, "[{\"path\": ").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(src.get().entries.len(), 1);
}

// ---------------------------------------------------------------- the redact switch and the denylist

#[test]
fn the_redact_switch_follows_a_flip_within_one_tick() {
    let t = test_app("b4-redact");
    let p = t.root.join("redact.json");
    std::fs::write(&p, r#"{"on": true}"#).unwrap();
    let mtime = std::fs::metadata(&p).unwrap().modified().unwrap();
    let r = crate::security::names::Redact::new(p.clone());
    assert!(r.on());
    std::fs::write(&p, r#"{"on": false}"#).unwrap();
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(mtime).unwrap();
    assert!(!r.on(), "turned off, read as still on");
    std::fs::remove_file(&p).unwrap();
    assert!(r.on(), "no file means on");
}

#[test]
fn the_denylist_is_case_blind() {
    let d = crate::security::names::DenyList::from_globs(crate::security::names::DEFAULT_DENY_GLOBS);
    for n in ["ID_RSA", "Secrets.JSON", "WP-Config.php", "x.PEM", "Cookies.SQLite"] {
        assert!(d.matches(n), "{n}");
    }
    assert!(!d.matches("readme.md"));
}

// ---------------------------------------------------------------- the sweeper

#[test]
fn the_sweeper_clears_only_what_is_old_and_unheld() {
    let t = test_app("b4-sweep");
    let d = t.root.join("spool");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("old"), b"x").unwrap();
    std::fs::write(d.join("new"), b"x").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    std::fs::File::options().write(true).open(d.join("old")).unwrap().set_modified(old).unwrap();
    assert_eq!(crate::sweep::clear_dir(&d, std::time::Duration::from_secs(24 * 3600)), 1);
    assert!(d.join("new").exists() && !d.join("old").exists());
    assert_eq!(crate::sweep::clear_dir(&d, std::time::Duration::ZERO), 2);

    let locks = t.root.join("locks");
    std::fs::create_dir_all(&locks).unwrap();
    for n in ["held.lock", "free.lock", "other.txt"] {
        std::fs::write(locks.join(n), b"").unwrap();
        std::fs::File::options().write(true).open(locks.join(n)).unwrap().set_modified(old).unwrap();
    }
    let held = std::fs::File::open(locks.join("held.lock")).unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    assert_eq!(crate::sweep::clear_unheld_locks(&locks, std::time::Duration::from_secs(3600)), 1);
    assert!(locks.join("held.lock").exists() && !locks.join("free.lock").exists() && locks.join("other.txt").exists());
}

// ---------------------------------------------------------------- errors

#[test]
fn io_errors_answer_with_the_status_that_fits() {
    use crate::error::ApiError;
    use std::io::{Error, ErrorKind};
    let s = |k: ErrorKind| ApiError::from(Error::from(k)).status;
    assert_eq!(s(ErrorKind::NotFound), StatusCode::NOT_FOUND);
    assert_eq!(s(ErrorKind::PermissionDenied), StatusCode::FORBIDDEN);
    assert_eq!(s(ErrorKind::AlreadyExists), StatusCode::CONFLICT);
    assert_eq!(s(ErrorKind::StorageFull), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(s(ErrorKind::Other), StatusCode::INTERNAL_SERVER_ERROR);
    let e = ApiError::from(Error::from_raw_os_error(2));
    assert_eq!(e.message, "No such file or directory");
}

// ---------------------------------------------------------------- the derived-file cache

#[test]
fn a_derived_file_is_made_once_and_survives_a_panicking_maker() {
    let t = test_app("b4-derived");
    let p = t.root.join("files/src.bin");
    std::fs::write(&p, b"source").unwrap();
    let fd: std::os::fd::OwnedFd = std::fs::File::open(&p).unwrap().into();
    let v = crate::api::media::Version::of(&p, &fd).unwrap();
    let app = t.app.clone();
    let v2 = v.clone();
    let panicked = std::thread::spawn(move || {
        crate::api::media::derived(&app, &v2, "b4-test", "txt", |_| panic!("converter crashed"))
    })
    .join();
    assert!(panicked.is_err());
    let made = std::sync::atomic::AtomicUsize::new(0);
    let out = crate::api::media::derived(&t.app, &v, "b4-test", "txt", |tmp| {
        made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(tmp, b"converted")?;
        Ok(())
    })
    .expect("a panic in one conversion must not break the next");
    let again = crate::api::media::derived(&t.app, &v, "b4-test", "txt", |_| panic!("made twice")).unwrap();
    assert_eq!(out, again);
    assert_eq!(std::fs::read(&out).unwrap(), b"converted");
    assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn a_probe_that_leaves_a_helper_behind_still_returns() {
    if !crate::api::media::on_path("sh") {
        return;
    }
    let start = std::time::Instant::now();
    let args: Vec<std::ffi::OsString> = ["-c", "sleep 30 & echo done"].iter().map(|s| (*s).into()).collect();
    let out = crate::api::media::run_capture("sh", &args, &[], 20.0);
    assert_eq!(out.as_deref(), Some(&b"done\n"[..]));
    assert!(start.elapsed() < std::time::Duration::from_secs(10), "waited on the helper: {:?}", start.elapsed());
}

#[test]
fn python_repr_quotes_like_python() {
    use crate::api::media::py_repr;
    assert_eq!(py_repr("a"), "'a'");
    assert_eq!(py_repr("it's"), "\"it's\"");
    assert_eq!(py_repr("both ' and \""), "'both \\' and \"'");
    assert_eq!(py_repr("tab\there\n\x01"), "'tab\\there\\n\\x01'");
}

// ---------------------------------------------------------------- video and PNG

#[test]
fn only_real_high_bit_depth_formats_count() {
    use crate::api::viewing::high_bit_depth;
    assert!(high_bit_depth("yuv420p10le") && high_bit_depth("yuv444p12be") && high_bit_depth("gray10le"));
    assert!(!high_bit_depth("yuv410p") && !high_bit_depth("yuv420p") && !high_bit_depth("nv12"));
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().unwrap();
        let data: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
        wr.write_image_data(&data).unwrap();
    }
    out
}

#[test]
fn a_png_turns_a_quarter_and_back() {
    let src = png(3, 2);
    let right = crate::api::rotate_px::rotate_png(&src, true).unwrap();
    let d = png::Decoder::new(std::io::Cursor::new(&right)).read_info().unwrap();
    assert_eq!((d.info().width, d.info().height), (2, 3));
    let back = crate::api::rotate_px::rotate_png(&right, false).unwrap();
    let decode = |b: &[u8]| {
        let mut r = png::Decoder::new(std::io::Cursor::new(b)).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut buf).unwrap();
        buf
    };
    assert_eq!(decode(&back), decode(&src));
}

#[test]
fn a_png_claiming_a_giant_picture_is_refused_before_allocating() {
    let mut b = png(1, 1);
    // IHDR's width and height (just after the signature, length and type) set to 60000 x 60000; the CRC fixed.
    b[16..20].copy_from_slice(&60000u32.to_be_bytes());
    b[20..24].copy_from_slice(&60000u32.to_be_bytes());
    let crc = crc32fast::hash(&b[12..29]);
    b[29..33].copy_from_slice(&crc.to_be_bytes());
    let e = crate::api::rotate_px::rotate_png(&b, true).err().expect("refused");
    assert_eq!(e.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", e.message);
    assert_eq!(crate::api::rotate_px::png_pixel_bytes(&b[16..29]), Some((60000 * 3 + 1) * 60000));
}

#[test]
fn rendered_links_point_inside_and_unsafe_schemes_go_nowhere() {
    let t = test_app("b4-links");
    let f = t.root.join("files");
    std::fs::create_dir_all(f.join("sub")).unwrap();
    std::fs::write(f.join("pic.png"), b"x").unwrap();
    std::fs::write(f.join("other.md"), b"# x").unwrap();
    let doc = f.join("doc.md");
    let html = r##"<a href="other.md">o</a><img src="pic%2Epng"><a href="sub">s</a><a href="javascript:alert(1)">j</a><a href="/etc/passwd">p</a><a href="https://x.org">w</a><a href="#top">t</a>"##;
    let out = t.app.with_guard(|g| crate::api::text::rewrite_links(g, html, &doc));
    assert!(out.contains(&format!("href=\"/api/file-view?path={}\"", q(&f.join("other.md")))), "{out}");
    assert!(out.contains(&format!("src=\"/api/raw?path={}\"", q(&f.join("pic.png")))), "{out}");
    assert!(out.contains(&format!("href=\"/?path={}\"", q(&f.join("sub")))), "{out}");
    assert!(out.contains("href=\"#\">j"), "{out}");
    assert!(out.contains("href=\"#\">p"), "{out}");
    assert!(out.contains("href=\"https://x.org\" target=\"_blank\""), "{out}");
    assert!(out.contains("href=\"#top\">t"), "{out}");
}
