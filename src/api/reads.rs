//! Reading a file or a folder without changing it: `/api/read`, `/api/checksum`, `/api/usage`.

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use rustix::fs::FileType;
use serde_json::{json, Value};

use crate::api::files::mtime;
use crate::api::{imgmeta, ok};
use crate::app::{blocking, heavy, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::fsops;
use crate::security::paths::{open_checked, Want};
use crate::security::redact::{redact_text, redact_window, SECRET_WINDOW_PREFIX_MAX};

type Params = Query<HashMap<String, String>>;

fn pyint(s: &str) -> Option<i64> {
    s.trim().replace('_', "").parse().ok()
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

fn decode16(data: &[u8], little: bool) -> String {
    let units: Vec<u16> = data.chunks_exact(2).map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
    String::from_utf16_lossy(&units)
}

pub async fn read(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_file()) {
                return Err(ApiError::bad("not a file"));
            }
            let fd = open_checked(g.folders, &r.path, Want::File)?;
            let st = rustix::fs::fstat(&fd)?;
            if fsops::file_type(&st) != FileType::RegularFile {
                return Err(ApiError::new(StatusCode::CONFLICT, "the path changed while it was being opened; try again"));
            }
            let file = std::fs::File::from(fd);
            let size = st.st_size;
            let tail = q.get("tail").map(String::as_str) == Some("1");
            let bad = || ApiError::bad("start and max must be whole numbers");
            let limit = match q.get("max") {
                Some(m) => pyint(m).ok_or_else(bad)?,
                None => app.settings.max_preview_bytes,
            }
            .clamp(1, app.settings.max_preview_bytes.max(1));
            let mut start = match q.get("start") {
                Some(s) => pyint(s).ok_or_else(bad)?.clamp(0, size),
                None if tail => (size - limit).max(0),
                None => 0,
            };
            let mut bom = [0u8; 2];
            let n = file.read_at(&mut bom, 0)?;
            let bom = &bom[..n];
            let utf16 = bom == [0xff, 0xfe] || bom == [0xfe, 0xff];
            let little = bom == [0xff, 0xfe];
            if utf16 {
                // Two bytes to a character: never begin between them; a tail keeps the file's end.
                start += if tail { start % 2 } else { -(start % 2) };
            }
            // Room for what the file still holds from `start`, not the whole preview limit: a 200-byte file asked for
            // with the default max zero-filled megabytes on every open.
            let mut data = vec![0u8; limit.min((size - start).max(0)) as usize];
            let mut got = 0;
            while got < data.len() {
                let n = file.read_at(&mut data[got..], start as u64 + got as u64)?;
                if n == 0 {
                    break;
                }
                got += n;
            }
            data.truncate(got);
            if utf16 && data.len() % 2 == 1 {
                data.pop();
            }
            let end = start + data.len() as i64;
            if !utf16 && data[..data.len().min(8192)].contains(&0) {
                return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary file"));
            }
            if start > 0 && q.get("lines").map(String::as_str) == Some("1") {
                // Begin on a whole line: the cut-off part belongs to the window before this one.
                let nl: &[u8] = if utf16 { if little { b"\n\x00" } else { b"\x00\n" } } else { b"\n" };
                let mut at = find(&data, nl, 0);
                while utf16 && at.is_some_and(|a| a > 0 && a % 2 == 1) {
                    at = find(&data, nl, at.unwrap() + 1);
                }
                let cut = at.map_or(0, |a| a + nl.len());
                if cut < data.len() {
                    data.drain(..cut);
                    start += cut as i64;
                }
            }
            let (mut text, lossy, encoding) = if utf16 {
                let body = if start == 0 { &data[2.min(data.len())..] } else { &data[..] };
                // utf-16 at the start reads the byte order mark; further in the order is the file's.
                (decode16(body, little), false, "utf-16")
            } else {
                let lossy = matches!(std::str::from_utf8(&data), Err(e) if e.error_len().is_some());
                (String::from_utf8_lossy(&data).into_owned(), lossy, "utf-8")
            };
            let redacted = g.is_secret_file(&r.path);
            if redacted && start > 0 {
                if start as u64 > SECRET_WINDOW_PREFIX_MAX {
                    return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "a window this far into a secret file cannot be redacted safely"));
                }
                let mut before = vec![0u8; start as usize];
                let mut got = 0;
                while got < before.len() {
                    let n = file.read_at(&mut before[got..], got as u64)?;
                    if n == 0 {
                        break;
                    }
                    got += n;
                }
                before.truncate(got);
                let before = if utf16 { decode16(&before[2.min(before.len())..], little) } else { String::from_utf8_lossy(&before).into_owned() };
                text = redact_window(&text, &before);
            } else if redacted {
                text = redact_text(&text);
            }
            Ok(ok(json!({"path": r.path.to_string_lossy(), "content": text, "size": size, "truncated": size > end - start,
                "lossy": lossy, "encoding": encoding, "tail": tail, "mtime": mtime(&st), "start": start, "end": end, "redacted": redacted})))
        })
    })
    .await
}

pub async fn checksum(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    let gate = app.clone();
    let _permit = heavy(&gate).await?;
    blocking(move || {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_file()) {
                return Err(ApiError::bad("not a file"));
            }
            let fd = open_checked(g.folders, &r.path, Want::File)?;
            let size = rustix::fs::fstat(&fd)?.st_size as u64;
            let max = app.settings.max_checksum_bytes;
            if size > max {
                return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("this file is larger than {} GB: a checksum would hold a server thread for too long", max / (1 << 30))));
            }
            let mut file = std::fs::File::from(fd);
            let stop = Instant::now() + Duration::from_secs_f64(app.settings.checksum_seconds);
            let mut digest = Sha256::new();
            let mut buf = vec![0u8; 1024 * 1024];
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                digest.update(&buf[..n]);
                if Instant::now() > stop {
                    return Err(ApiError::new(StatusCode::GATEWAY_TIMEOUT, "the checksum took too long (a slow disk?); try a smaller file"));
                }
            }
            let hex: String = digest.finalize().iter().map(|b| format!("{b:02x}")).collect();
            Ok(ok(json!({"algorithm": "sha256", "sha256": hex, "size": size})))
        })
    })
    .await
}

fn disk_json(path: &std::path::Path) -> ApiResult<Value> {
    let s = rustix::fs::statvfs(path)?;
    let f = s.f_frsize;
    Ok(json!({"total": s.f_blocks * f, "free": s.f_bavail * f, "used": (s.f_blocks - s.f_bfree) * f}))
}

pub async fn usage(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(ApiError::bad("not a folder"));
            }
            let root = open_checked(g.folders, &r.path, Want::Dir)?;
            let by_child = q.get("children").map(String::as_str) == Some("1");
            let deadline = Instant::now() + Duration::from_secs_f64(app.settings.max_walk_seconds);
            let hidden = |n: &str| g.hidden_from_walk(n);
            let path = r.path.to_string_lossy().into_owned();
            if !by_child {
                let mut budget = app.settings.max_walk_entries;
                let (mut total, mut files, mut dirs) = (0u64, 0u64, 0u64);
                fsops::walk(root.as_fd(), deadline, &mut budget, &hidden, |w| {
                    if w.is_dir() {
                        dirs += 1;
                    } else {
                        files += 1;
                        total += w.st.st_size as u64;
                    }
                });
                return Ok(ok(json!({"path": path, "bytes": total, "files": files, "dirs": dirs,
                    "truncated": budget < 0 || Instant::now() > deadline, "disk": disk_json(&r.path)?})));
            }
            let mut children: Vec<Value> = Vec::new();
            for name in fsops::names(&root).unwrap_or_default() {
                let sname = name.to_string_lossy().into_owned();
                if g.hidden_from_walk(&sname) {
                    continue;
                }
                let child = r.path.join(&name);
                if !g.path_allowed(&child, Perm::Read) {
                    continue;
                }
                let Ok(st) = fsops::lstat(&root, &name) else { continue };
                let (mut is_dir, mut bytes, mut files, mut dirs, mut partial) = (false, 0u64, 0u64, 0u64, false);
                if fsops::file_type(&st) == FileType::Directory {
                    is_dir = true;
                    let mut budget = app.settings.max_walk_entries;
                    if let Ok(sub) = fsops::open_dir(&root, &name) {
                        fsops::walk(sub.as_fd(), deadline, &mut budget, &hidden, |w| {
                            if w.is_dir() {
                                dirs += 1;
                            } else {
                                files += 1;
                                bytes += w.st.st_size as u64;
                            }
                        });
                    }
                    partial = budget < 0 || Instant::now() > deadline;
                } else {
                    files = 1;
                    bytes = st.st_size as u64;
                }
                children.push(json!({"name": sname, "path": child.to_string_lossy(), "is_dir": is_dir, "bytes": bytes,
                    "files": files, "dirs": dirs, "partial": partial}));
            }
            let key = |v: &Value| (std::cmp::Reverse(v["bytes"].as_u64().unwrap_or(0)), v["name"].as_str().unwrap_or("").to_lowercase());
            children.sort_by_cached_key(key); // the lower-cased name once per child, not once per comparison
            let sum = |k: &str| children.iter().map(|c| c[k].as_u64().unwrap_or(0)).sum::<u64>();
            let total_dirs: u64 = children.iter().map(|c| c["dirs"].as_u64().unwrap_or(0) + c["is_dir"].as_bool().unwrap_or(false) as u64).sum();
            let truncated = children.iter().any(|c| c["partial"].as_bool() == Some(true));
            Ok(ok(json!({"path": path, "children": children, "bytes": sum("bytes"), "files": sum("files"), "dirs": total_dirs,
                "truncated": truncated, "disk": disk_json(&r.path)?})))
        })
    })
    .await
}

// ---- /api/meta ---------------------------------------------------------------------------------------------------

fn id_name(file: &str, id: u32) -> String {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                let mut f = l.split(':');
                let (name, _, num) = (f.next()?, f.next()?, f.next()?);
                (num.parse::<u32>().ok()? == id).then(|| name.to_string())
            })
        })
        .unwrap_or_else(|| id.to_string())
}

/// stat.filemode(): "-rw-r--r--", "drwxr-xr-x", "lrwxrwxrwx", with the setuid, setgid and sticky letters.
fn filemode(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o140000 => 's',
        0o120000 => 'l',
        0o100000 => '-',
        0o060000 => 'b',
        0o040000 => 'd',
        0o020000 => 'c',
        0o010000 => 'p',
        _ => '?',
    };
    let bit = |m: u32, c: char| if mode & m != 0 { c } else { '-' };
    let x = |m: u32, special: u32, lower: char, upper: char| match (mode & m != 0, mode & special != 0) {
        (true, true) => lower,
        (false, true) => upper,
        (true, false) => 'x',
        _ => '-',
    };
    format!("{kind}{}{}{}{}{}{}{}{}{}", bit(0o400, 'r'), bit(0o200, 'w'), x(0o100, 0o4000, 's', 'S'),
            bit(0o040, 'r'), bit(0o020, 'w'), x(0o010, 0o2000, 's', 'S'),
            bit(0o004, 'r'), bit(0o002, 'w'), x(0o001, 0o1000, 't', 'T'))
}

enum Meta {
    Done(Response),
}

/// The video half of a Live Photo (same name, .mov, at most PCMANFM_LIVE_VIDEO_MAX_MB), or None. Links are not followed.
fn live_photo_video(still: &std::path::Path) -> Option<(String, std::path::PathBuf)> {
    static MAX: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        std::env::var("PCMANFM_LIVE_VIDEO_MAX_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(40u64) * 1024 * 1024
    });
    let name = still.file_name()?.to_string_lossy().into_owned();
    let (stem, ext) = name.rsplit_once('.').filter(|(s, _)| !s.is_empty())?;
    if !["jpg", "jpeg", "heic", "heif"].contains(&ext.to_lowercase().as_str()) {
        return None;
    }
    for de in std::fs::read_dir(still.parent()?).ok()?.flatten() {
        let n = de.file_name().to_string_lossy().into_owned();
        let Some((s, e)) = n.rsplit_once('.').filter(|(s, _)| !s.is_empty()) else { continue };
        if e.to_lowercase() == "mov" && s.to_lowercase() == stem.to_lowercase() {
            if let Ok(m) = de.metadata() {
                if m.is_file() && m.len() <= *MAX {
                    return Some((n, de.path()));
                }
            }
        }
    }
    None
}

fn meta_blocking(app: &App, q: &HashMap<String, String>) -> ApiResult<Meta> {
    app.with_guard(|g| {
        let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, true)?;
        let lst = rustix::fs::lstat(&r.path).map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "not found"))?;
        let is_link = FileType::from_raw_mode(lst.st_mode as _) == FileType::Symlink;
        let (mut broken, mut outside) = (false, false);
        let st = if is_link && crate::security::paths::realpath(&r.path).is_ok_and(|t| !g.path_allowed(&t, Perm::Read)) {
            outside = true;
            lst
        } else if is_link {
            rustix::fs::stat(&r.path).unwrap_or_else(|_| {
                broken = true;
                lst
            })
        } else {
            lst
        };
        let is_dir = FileType::from_raw_mode(st.st_mode as _) == FileType::Directory;
        let name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let media = if is_dir { None } else { crate::security::names::media_kind(&name) };
        let readable = !broken && !outside;
        let heavy_media = matches!(media, Some("image") | Some("video")) && readable && !is_dir;
        let path = r.path.to_string_lossy().into_owned();
        // An allowed link is read at its target, through the same checks as any read.
        let target = if is_link { crate::security::paths::realpath(&r.path).unwrap_or_else(|_| r.path.clone()) } else { r.path.clone() };
        let fd = if heavy_media { open_checked(g.folders, &target, Want::File).ok() } else { None };
        let capture = |fd: &std::os::fd::OwnedFd| if media == Some("image") { imgmeta::image_capture(fd) } else { imgmeta::video_capture(fd) };
        if q.get("capture").map(String::as_str) == Some("1") {
            let c = fd.as_ref().map_or(json!({}), capture);
            return Ok(Meta::Done(ok(json!({"path": path, "capture": c}))));
        }
        let entry = g.folders.match_entry(&r.path);
        let grant = |p| entry.is_some_and(|e| e.grants(p));
        let mut v = json!({"name": name, "path": path, "is_dir": is_dir, "size": st.st_size, "mtime": mtime(&st),
            "ctime": crate::api::files::ctime(&st), "is_link": is_link, "broken": broken, "outside": outside, "media": media,
            "atime": crate::api::files::py_time(st.st_atime as i64, st.st_atime_nsec as i64),
            "mode": filemode(lst.st_mode as u32), "octal": format!("{:o}", lst.st_mode as u32 & 0o7777),
            "owner": id_name("/etc/passwd", lst.st_uid), "group": id_name("/etc/group", lst.st_gid),
            "mimetype": if is_dir { None } else { crate::api::files::guess_type(&name) },
            "permissions": {"read": grant(Perm::Read), "write": grant(Perm::Write), "delete": grant(Perm::Delete)},
            "link_target": if is_link { std::fs::read_link(&r.path).ok().map(|t| t.to_string_lossy().into_owned()) } else { None }});
        if let Some(fd) = &fd {
            v["capture"] = capture(fd);
            if media == Some("image") {
                v["image"] = imgmeta::image_metadata(fd);
                if let Some((vname, vpath)) = live_photo_video(&target) {
                    if g.path_allowed(&vpath, Perm::Read) {
                        if let Ok(vfd) = open_checked(g.folders, &vpath, Want::File) {
                            let size = rustix::fs::fstat(&vfd).map(|s| s.st_size).unwrap_or(0);
                            let mut lv = json!({"name": vname, "size": size});
                            if let Value::Object(d) = imgmeta::video_details(&vfd) {
                                lv.as_object_mut().unwrap().extend(d);
                            }
                            v["live_video"] = lv;
                        }
                    }
                }
            } else {
                v["video"] = imgmeta::video_details(fd);
            }
        } else if heavy_media {
            v["capture"] = json!({});
            if media == Some("image") { v["image"] = json!({}); } else { v["video"] = json!({}); }
        }
        if media == Some("archive") && readable && !is_dir {
            if let Ok(fd) = open_checked(g.folders, &r.path, Want::File) {
                if let Some(l) = crate::api::archive::archive_listing(std::fs::File::from(fd), &r.path, 0, true, app.settings.max_archive_entries) {
                    v["archive"] = json!({"entries": l.count, "uncompressed": l.uncompressed});
                }
            }
        }
        Ok(Meta::Done(ok(v)))
    })
}

pub async fn meta(State(app): State<Arc<App>>, req: axum::extract::Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    let q: HashMap<String, String> = req.uri().query().map(|s| url_pairs(s)).unwrap_or_default();
    let (a2, q2) = (app.clone(), q);
    match crate::app::blocking(move || meta_blocking(&a2, &q2)).await {
        Ok(Meta::Done(r)) => r,
        Err(e) => e.into_response(),
    }
}

fn url_pairs(s: &str) -> HashMap<String, String> {
    s.split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let d = |x: &str| percent_encoding::percent_decode_str(&x.replace('+', " ")).decode_utf8_lossy().into_owned();
            Some((d(k), d(v)))
        })
        .collect()
}

/// R481 Disk Report: the disk's free space, and where the space under a folder goes. Every folder below it counts,
/// hidden (dot) folders and folders kept out of searches included; only the app's trash and denied names stay out,
/// and other disks mounted below are not crossed. Sizes are the space taken on disk (allocated blocks), so a sparse
/// file counts for what it really uses.
pub async fn disk_report(State(app): State<Arc<App>>, Query(q): Params) -> ApiResult<Response> {
    let gate = app.clone();
    let _permit = heavy(&gate).await?;
    blocking(move || {
        app.with_guard(|g| {
            let r = g.resolve(q.get("path").map(String::as_str), Perm::Read, false)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(ApiError::bad("not a folder"));
            }
            let root = open_checked(g.folders, &r.path, Want::Dir)?;
            let dev = rustix::fs::fstat(&root)?.st_dev;
            let started = Instant::now();
            let deadline = started + Duration::from_secs_f64(app.settings.report_seconds);
            let mut budget = app.settings.report_entries;
            let hidden = |n: &str| g.hidden_from_walk(n);
            let mut own: HashMap<Vec<std::ffi::OsString>, (u64, u64)> = HashMap::new();
            let mut files: Vec<(u64, Vec<std::ffi::OsString>)> = Vec::new();
            let (mut nfiles, mut ndirs, mut other_disk) = (0u64, 0u64, 0u64);
            let mut unreadable: Vec<Vec<std::ffi::OsString>> = Vec::new();
            fsops::walk_noting(root.as_fd(), deadline, &mut budget, &hidden, |w| {
                if w.st.st_dev != dev {
                    other_disk += 1;
                    return;
                }
                if w.is_dir() {
                    ndirs += 1;
                    own.entry(w.rel.iter().cloned().chain(std::iter::once(w.name.clone())).collect()).or_default();
                    return;
                }
                nfiles += 1;
                let used = w.st.st_blocks as u64 * 512;
                let e = own.entry(w.rel.to_vec()).or_default();
                e.0 += used;
                e.1 += 1;
                if fsops::file_type(&w.st) == FileType::RegularFile && used >= 1 << 20 {
                    files.push((used, w.rel.iter().cloned().chain(std::iter::once(w.name.clone())).collect()));
                    if files.len() > 400 {
                        files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                        files.truncate(REPORT_TOP);
                    }
                }
            }, |rel| unreadable.push(rel.to_vec()));
            let truncated = budget < 0 || Instant::now() > deadline;
            let totals = roll_up(own);
            let total = totals.get(&Vec::new()).map(|t| t.0).unwrap_or(0);
            let join = |rel: &[std::ffi::OsString]| s_path(&r.path.join(rel.iter().collect::<std::path::PathBuf>()));
            let row = |rel: &Vec<std::ffi::OsString>, t: &(u64, u64)| json!({"path": join(rel), "name": rel.last().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                "bytes": t.0, "files": t.1, "depth": rel.len()});
            let mut children: Vec<_> = totals.iter().filter(|(k, _)| k.len() == 1).collect();
            children.sort_unstable_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.0.cmp(b.0)));
            let mut largest: Vec<_> = totals.iter().filter(|(k, _)| !k.is_empty()).collect();
            largest.sort_unstable_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.0.cmp(b.0)));
            files.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let files: Vec<Value> = files.iter().filter(|(_, rel)| !g.is_secret_file(&r.path.join(rel.iter().collect::<std::path::PathBuf>())))
                .take(REPORT_TOP).map(|(b, rel)| json!({"path": join(rel), "name": rel.last().map(|n| n.to_string_lossy().into_owned()), "bytes": b})).collect();
            // Folders the app may not open (owned by root, mode 700 for someone else): their space is not counted.
            unreadable.sort();
            let unreadable_paths: Vec<String> = unreadable.iter().take(REPORT_TOP).map(|rel| join(rel)).collect();
            Ok(ok(json!({
                "path": s_path(&r.path), "disk": disk_json(&r.path)?, "bytes": total, "files": nfiles, "dirs": ndirs,
                "other_disk_entries": other_disk, "truncated": truncated, "seconds": started.elapsed().as_secs_f64(),
                "children": children.iter().take(REPORT_TOP).map(|(k, t)| row(k, t)).collect::<Vec<_>>(),
                "largest_folders": largest.iter().take(REPORT_TOP).map(|(k, t)| row(k, t)).collect::<Vec<_>>(),
                "largest_files": files,
                "unreadable_count": unreadable.len(), "unreadable": unreadable_paths,
            })))
        })
    })
    .await
}

const REPORT_TOP: usize = 25;

fn s_path(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Each folder's own (bytes, files) summed into every folder above it, deepest first.
fn roll_up(own: HashMap<Vec<std::ffi::OsString>, (u64, u64)>) -> HashMap<Vec<std::ffi::OsString>, (u64, u64)> {
    let mut tot = own;
    tot.entry(Vec::new()).or_default();
    // One depth at a time, deepest first: a parent made on the way (a folder holding only folders) is summed in turn.
    let deepest = tot.keys().map(Vec::len).max().unwrap_or(0);
    for depth in (1..=deepest).rev() {
        let level: Vec<_> = tot.iter().filter(|(k, _)| k.len() == depth).map(|(k, v)| (k.clone(), *v)).collect();
        for (k, v) in level {
            let parent = tot.entry(k[..depth - 1].to_vec()).or_default();
            parent.0 += v.0;
            parent.1 += v.1;
        }
    }
    tot
}

#[cfg(test)]
mod report_tests {
    use super::roll_up;
    use std::collections::HashMap;
    use std::ffi::OsString;

    #[test]
    fn folder_totals_include_everything_below_them() {
        let k = |p: &[&str]| p.iter().map(OsString::from).collect::<Vec<_>>();
        let own = HashMap::from([(k(&[]), (1, 1)), (k(&["a"]), (10, 1)), (k(&["a", ".cache"]), (100, 2)), (k(&["a", ".cache", "x"]), (1000, 3)),
                                 (k(&["b"]), (5, 1)), (k(&["c", "d"]), (7, 1))]);
        let t = roll_up(own);
        assert_eq!(t[&k(&[])], (1123, 9));
        assert_eq!(t[&k(&["a"])], (1110, 6));
        assert_eq!(t[&k(&["a", ".cache"])], (1100, 5));
        assert_eq!(t[&k(&["c"])], (7, 1)); // a folder with only a subfolder still gets its total
    }
}
